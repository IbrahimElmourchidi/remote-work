//! Makes the phone's microphone a real input device of this computer, so any
//! app (VS Code, browsers, Zoom…) can use it.
//!
//! * Linux: a PipeWire / PulseAudio `module-pipe-source` fed through a FIFO.
//!   While the phone mic is on it is the default input; the previous default
//!   is restored afterwards.
//! * Windows / macOS: only a driver can add a microphone, so the sound is
//!   played into a free virtual cable (VB-Cable / BlackHole), and apps use the
//!   other end of that cable as their microphone.

#[cfg(target_os = "linux")]
pub const SOURCE_PREFIX: &str = "remote_work_phone_mic";
/// Name of the microphone to choose in other apps.
#[cfg(target_os = "linux")]
pub const DESCRIPTION: &str = "Phone microphone (Remote Work)";
#[cfg(windows)]
pub const DESCRIPTION: &str = "CABLE Output (VB-Audio Virtual Cable)";
#[cfg(target_os = "macos")]
pub const DESCRIPTION: &str = "BlackHole 2ch";

/// Whether apps use the phone without choosing it as their microphone.
pub const BECOMES_DEFAULT: bool = cfg!(target_os = "linux");

/// Where to get the virtual cable, on systems that need one.
pub const DRIVER_URL: Option<&str> = if cfg!(windows) {
    Some("https://vb-audio.com/Cable/")
} else if cfg!(target_os = "macos") {
    Some("https://existential.audio/blackhole/")
} else {
    None
};

pub use imp::{cleanup_stale, VirtualMic};

/// Whether this OS can provide the virtual microphone right now.
pub fn availability() -> Result<(), String> {
    imp::availability()
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::VecDeque;
    use std::fs::File;
    use std::io::{ErrorKind, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::path::PathBuf;
    use std::process::Command;

    use super::{DESCRIPTION, SOURCE_PREFIX};

    /// Small FIFO = low latency: stale audio never piles up (≈85 ms at 48 kHz mono).
    const PIPE_BYTES: i32 = 8192;
    /// Pipe writes up to PIPE_BUF (4096) are atomic, so samples never split.
    const WRITE_CHUNK: usize = 4096;
    /// Network audio arrives in bursts; up to this much is buffered to absorb them.
    const MAX_BACKLOG_MS: usize = 400;
    /// If the backlog never drops below this for a whole second, it's standing
    /// latency rather than a burst, and is trimmed down to `TRIM_TO_MS`.
    const STANDING_LATENCY_MS: usize = 80;
    const TRIM_TO_MS: usize = 30;

    fn pactl(args: &[&str]) -> Result<String, String> {
        let out = Command::new("pactl").args(args).output().map_err(|e| format!("pactl: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    pub fn availability() -> Result<(), String> {
        pactl(&["info"]).map(|_| ()).map_err(|_| {
            "PipeWire/PulseAudio is not reachable (install pipewire-pulse or pulseaudio-utils).".into()
        })
    }

    /// Removes virtual mics left behind by a crash.
    pub fn cleanup_stale() {
        let Ok(list) = pactl(&["list", "short", "modules"]) else { return };
        for line in list.lines().filter(|l| l.contains("module-pipe-source") && l.contains(SOURCE_PREFIX)) {
            if let Some(id) = line.split_whitespace().next() {
                let _ = pactl(&["unload-module", id]);
            }
        }
    }

    /// Audio waiting to enter the FIFO, shared with the feeder thread.
    struct Feed {
        buf: Mutex<VecDeque<u8>>,
        ready: Condvar,
        stop: AtomicBool,
    }

    pub struct VirtualMic {
        module_id: String,
        source_name: String,
        fifo: PathBuf,
        previous_default: Option<String>,
        feed: Arc<Feed>,
        feeder: Option<std::thread::JoinHandle<()>>,
        /// Max bytes kept waiting; older audio is dropped beyond this.
        max_backlog: usize,
    }

    impl VirtualMic {
        pub fn create(tag: u64, sample_rate: u32, channels: u16) -> Result<Self, String> {
            let source_name = format!("{SOURCE_PREFIX}_{tag}");
            let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
            let fifo = dir.join(format!("{source_name}.fifo"));
            let _ = std::fs::remove_file(&fifo);

            let previous_default = pactl(&["get-default-source"]).ok().filter(|s| !s.is_empty());
            let module_id = pactl(&[
                "load-module",
                "module-pipe-source",
                &format!("source_name={source_name}"),
                &format!("file={}", fifo.display()),
                "format=s16le",
                &format!("rate={sample_rate}"),
                &format!("channels={channels}"),
                &format!("source_properties=\"device.description=\\\"{DESCRIPTION}\\\"\""),
            ])?;
            if let Err(e) = pactl(&["set-default-source", &source_name]) {
                tracing::warn!("could not make the phone the default microphone: {e}");
            }

            let feed = Arc::new(Feed { buf: Mutex::new(VecDeque::new()), ready: Condvar::new(), stop: AtomicBool::new(false) });
            let feeder = {
                let (feed, fifo) = (feed.clone(), fifo.clone());
                let bps = sample_rate as usize * channels as usize * 2;
                std::thread::Builder::new()
                    .name("virtual-mic".into())
                    .spawn(move || feeder(feed, fifo, bps))
                    .map_err(|e| e.to_string())?
            };
            let bytes_per_sec = sample_rate as usize * channels as usize * 2;
            tracing::info!("virtual microphone \"{DESCRIPTION}\" ready ({source_name})");
            Ok(Self {
                module_id,
                source_name,
                fifo,
                previous_default,
                feed,
                feeder: Some(feeder),
                max_backlog: (bytes_per_sec * MAX_BACKLOG_MS / 1000) & !1,
            })
        }

        /// `pcm` is s16le in the format given to `create`.
        pub fn write(&mut self, pcm: &[u8]) {
            let mut buf = self.feed.buf.lock().unwrap();
            buf.extend(pcm);
            if buf.len() > self.max_backlog {
                // Keep latency bounded: drop the oldest audio (whole samples).
                let excess = (buf.len() - self.max_backlog + 1) & !1;
                buf.drain(..excess);
            }
            drop(buf);
            self.feed.ready.notify_one();
        }
    }

    /// Moves audio from the backlog into the FIFO as PipeWire consumes it.
    fn feeder(feed: Arc<Feed>, fifo: PathBuf, bytes_per_sec: usize) {
        let mut out: Option<File> = None;
        let mut chunk = Vec::with_capacity(WRITE_CHUNK);
        let standing = bytes_per_sec * STANDING_LATENCY_MS / 1000;
        let trim_to = (bytes_per_sec * TRIM_TO_MS / 1000) & !1;
        let mut window_start = std::time::Instant::now();
        let mut window_min = usize::MAX;
        while !feed.stop.load(Ordering::Relaxed) {
            {
                let mut buf = feed.buf.lock().unwrap();
                window_min = window_min.min(buf.len());
                if window_start.elapsed() >= Duration::from_secs(1) {
                    if window_min != usize::MAX && window_min > standing && buf.len() > trim_to {
                        let drop = (buf.len() - trim_to) & !1;
                        buf.drain(..drop);
                        tracing::debug!("virtual mic: trimmed {} ms of standing latency", drop * 1000 / bytes_per_sec);
                    }
                    window_start = std::time::Instant::now();
                    window_min = usize::MAX;
                }
            }
            if out.is_none() {
                // Non-blocking open/writes: never stall if nothing consumes audio.
                match std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo) {
                    Ok(f) => {
                        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETPIPE_SZ, PIPE_BYTES) };
                        out = Some(f);
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                }
            }
            {
                let mut buf = feed.buf.lock().unwrap();
                if buf.len() < 2 {
                    buf = feed.ready.wait_timeout(buf, Duration::from_millis(50)).unwrap().0;
                }
                let n = buf.len().min(WRITE_CHUNK) & !1;
                chunk.clear();
                chunk.extend(buf.iter().take(n));
            }
            if chunk.is_empty() {
                continue;
            }
            match out.as_mut().unwrap().write(&chunk) {
                Ok(k) => {
                    feed.buf.lock().unwrap().drain(..k.min(chunk.len()));
                }
                // Pipe full: PipeWire reads it at the audio clock; try again shortly.
                Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(4)),
                Err(e) => {
                    tracing::warn!("virtual mic write failed: {e}");
                    out = None;
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }

    impl Drop for VirtualMic {
        fn drop(&mut self) {
            self.feed.stop.store(true, Ordering::Relaxed);
            self.feed.ready.notify_one();
            if let Some(t) = self.feeder.take() {
                let _ = t.join();
            }
            let is_default = pactl(&["get-default-source"]).is_ok_and(|d| d == self.source_name);
            if is_default {
                if let Some(prev) = &self.previous_default {
                    let _ = pactl(&["set-default-source", prev]);
                }
            }
            let _ = pactl(&["unload-module", &self.module_id]);
            let _ = std::fs::remove_file(&self.fifo);
            tracing::info!("virtual microphone removed");
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::sync::{mpsc, Arc, Mutex};

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    use crate::pcm::MicQueue;

    /// The playback end of the virtual cable.
    const CABLE: &str = if cfg!(windows) { "CABLE Input" } else { "BlackHole" };

    fn cable() -> Result<cpal::Device, String> {
        cpal::default_host()
            .output_devices()
            .map_err(|e| e.to_string())?
            .find(|d| d.description().is_ok_and(|d| d.name().contains(CABLE)))
            .ok_or_else(|| {
                if cfg!(windows) {
                    "Install the free VB-Cable driver to use the phone as a microphone.".into()
                } else {
                    "Install the free BlackHole 2ch driver to use the phone as a microphone.".into()
                }
            })
    }

    pub fn availability() -> Result<(), String> {
        cable().map(|_| ())
    }

    pub fn cleanup_stale() {}

    pub struct VirtualMic {
        queue: Arc<Mutex<MicQueue>>,
        /// Dropping it ends the playback thread.
        _stop: mpsc::Sender<()>,
    }

    impl VirtualMic {
        pub fn create(_tag: u64, sample_rate: u32, channels: u16) -> Result<Self, String> {
            let queue = Arc::new(Mutex::new(MicQueue::new(sample_rate, channels)));
            let (stop, stopped) = mpsc::channel::<()>();
            let (ready, started) = mpsc::channel();
            let source = queue.clone();
            // Audio streams must stay on the thread that made them.
            std::thread::Builder::new()
                .name("virtual-mic".into())
                .spawn(move || match play(source, sample_rate) {
                    Ok(stream) => {
                        let _ = ready.send(Ok(()));
                        let _ = stopped.recv(); // until `stop` is dropped
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = ready.send(Err(e));
                    }
                })
                .map_err(|e| e.to_string())?;
            started.recv().map_err(|_| "Could not open the virtual cable.".to_string())??;
            tracing::info!("phone microphone plays into {CABLE}");
            Ok(Self { queue, _stop: stop })
        }

        /// `pcm` is s16le in the format given to `create`.
        pub fn write(&mut self, pcm: &[u8]) {
            self.queue.lock().unwrap().push(pcm);
        }
    }

    fn play(queue: Arc<Mutex<MicQueue>>, sample_rate: u32) -> Result<cpal::Stream, String> {
        let config = cpal::StreamConfig { channels: 2, sample_rate, buffer_size: cpal::BufferSize::Default };
        let stream = cable()?
            .build_output_stream::<f32, _, _>(
                config,
                move |out, _| queue.lock().unwrap().fill_stereo(out),
                |e| tracing::warn!("virtual microphone: {e}"),
                None,
            )
            .map_err(|e| format!("Could not open the virtual cable: {e}"))?;
        stream.play().map_err(|e| format!("Could not open the virtual cable: {e}"))?;
        Ok(stream)
    }
}
