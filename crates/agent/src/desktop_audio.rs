//! Streams the computer's sound (what plays on its speakers) to the phone.
//!
//! * Linux: records the monitor of the default output with `parec`
//!   (PipeWire / PulseAudio). The computer keeps playing sound normally.
//! * Windows: WASAPI loopback of the default output.
//! * macOS 14.6+: a Core Audio tap of the default output; macOS asks the user
//!   to allow recording system audio the first time.

/// Silence is sent for this long, so the phone plays the end of a sound, and
/// then not at all: it would cost 0.7 GB per hour.
const SILENCE_MS: u32 = 200;

use std::sync::Mutex;
use std::time::{Duration, Instant};

pub use imp::{availability, DesktopAudio};

/// macOS asks at the computer whether its sound may be recorded, and starting
/// takes until somebody answers. Whoever is on the phone is not there, so neither
/// they nor the rest of the program may wait for it.
const PATIENCE: Duration = Duration::from_secs(4);
const NOT_YET: &str = if cfg!(target_os = "macos") {
    "The Mac asks on its screen whether Remote Work may record its sound. Allow it there, then turn the sound on again."
} else {
    "The computer's sound did not start. Try again."
};

pub async fn start(out: tokio::sync::mpsc::Sender<Vec<u8>>) -> Result<DesktopAudio, String> {
    static SINCE: Mutex<Option<Instant>> = Mutex::new(None);
    in_time(&SINCE, PATIENCE, move || DesktopAudio::start(out)).await
}

/// Runs `work` on a thread of its own and gives up on it after `patience`; what
/// it returns later is dropped. `since`: when the work that still runs began.
async fn in_time<T: Send + 'static>(
    since: &'static Mutex<Option<Instant>>,
    patience: Duration,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    // It still hangs: more threads would hang too.
    if since.lock().unwrap().get_or_insert_with(Instant::now).elapsed() >= patience {
        return Err(NOT_YET.into());
    }
    let work = tokio::task::spawn_blocking(move || {
        let result = work();
        *since.lock().unwrap() = None;
        result
    });
    match tokio::time::timeout(patience, work).await {
        Ok(result) => result.map_err(|e| e.to_string())?,
        Err(_) => Err(NOT_YET.into()),
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::io::Read;
    use std::process::{Child, Command, Stdio};

    use protocol::BinKind;
    use tokio::sync::mpsc;

    use super::SILENCE_MS;

    const SAMPLE_RATE: u32 = 48_000;
    const CHANNELS: u16 = 2;
    /// 20 ms of audio per message.
    const CHUNK_BYTES: usize = (SAMPLE_RATE as usize / 50) * CHANNELS as usize * 2;

    pub fn availability() -> Result<(), String> {
        Command::new("parec")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|_| ())
            .map_err(|_| "Install pulseaudio-utils (parec) to send the computer's sound.".into())
    }

    pub struct DesktopAudio {
        child: Child,
    }

    impl DesktopAudio {
        /// Starts capturing; each chunk is sent as a ready binary message.
        /// When `out` is full (slow network) chunks are dropped, not queued.
        pub fn start(out: mpsc::Sender<Vec<u8>>) -> Result<Self, String> {
            let mut child = Command::new("parec")
                .args([
                    "--device=@DEFAULT_MONITOR@",
                    "--format=s16le",
                    &format!("--rate={SAMPLE_RATE}"),
                    &format!("--channels={CHANNELS}"),
                    "--latency-msec=20",
                    "--client-name=Remote Work",
                    "--stream-name=Computer sound to phone",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("could not start parec: {e}"))?;
            let mut stdout = child.stdout.take().ok_or("no parec output")?;

            std::thread::Builder::new()
                .name("desktop-audio".into())
                .spawn(move || {
                    let mut buf = vec![0u8; CHUNK_BYTES];
                    let mut silent = 0;
                    while stdout.read_exact(&mut buf).is_ok() {
                        silent = if buf.iter().all(|b| *b == 0) { silent + 1 } else { 0 };
                        if silent > SILENCE_MS / 20 {
                            if out.is_closed() {
                                break;
                            }
                            continue;
                        }
                        let mut msg = Vec::with_capacity(1 + CHUNK_BYTES);
                        msg.push(BinKind::DesktopAudio as u8);
                        msg.extend_from_slice(&buf);
                        match out.try_send(msg) {
                            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                            Err(mpsc::error::TrySendError::Closed(_)) => break,
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            tracing::info!("streaming computer sound to the phone");
            Ok(Self { child })
        }

        /// (sample rate, channels) of the chunks.
        pub fn format(&self) -> (u32, u16) {
            (SAMPLE_RATE, CHANNELS)
        }
    }

    impl Drop for DesktopAudio {
        fn drop(&mut self) {
            // Killing parec closes its stdout, which ends the reader thread.
            let _ = self.child.kill();
            let _ = self.child.wait();
            tracing::info!("stopped computer sound");
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use protocol::BinKind;
    use std::sync::mpsc as std_mpsc;
    use tokio::sync::mpsc;

    use super::SILENCE_MS;

    /// The device whose sound is captured, and its format.
    fn output() -> Result<(cpal::Device, cpal::SupportedStreamConfig), String> {
        let device = cpal::default_host().default_output_device().ok_or("This computer has no sound output.")?;
        // An input stream on such a device records its microphone, not what it plays.
        #[cfg(target_os = "macos")]
        if device.supports_input() {
            return Err("The sound output is a headset with a microphone, which can't be captured. \
                        Choose another output in the sound settings."
                .into());
        }
        let config = device.default_output_config().map_err(|e| e.to_string())?;
        if config.sample_format() != cpal::SampleFormat::F32 {
            return Err(format!("Unsupported sound format ({:?}).", config.sample_format()));
        }
        Ok((device, config))
    }

    pub fn availability() -> Result<(), String> {
        output().map(|_| ())
    }

    pub struct DesktopAudio {
        format: (u32, u16),
        /// Dropping it ends the capture thread.
        _stop: std_mpsc::Sender<()>,
    }

    impl DesktopAudio {
        /// Starts capturing; each chunk is sent as a ready binary message.
        /// When `out` is full (slow network) chunks are dropped, not queued.
        pub fn start(out: mpsc::Sender<Vec<u8>>) -> Result<Self, String> {
            let (stop, stopped) = std_mpsc::channel::<()>();
            let (ready, started) = std_mpsc::channel();
            // Audio streams must stay on the thread that made them.
            std::thread::Builder::new()
                .name("desktop-audio".into())
                .spawn(move || match capture(out) {
                    Ok((stream, rate)) => {
                        let _ = ready.send(Ok(rate));
                        let _ = stopped.recv(); // until `stop` is dropped
                        drop(stream);
                        tracing::info!("stopped computer sound");
                    }
                    Err(e) => {
                        let _ = ready.send(Err(e));
                    }
                })
                .map_err(|e| e.to_string())?;
            let rate = started.recv().map_err(|_| "Could not capture the sound.".to_string())??;
            tracing::info!("streaming computer sound to the phone");
            Ok(Self { format: (rate, 2), _stop: stop })
        }

        /// (sample rate, channels) of the chunks.
        pub fn format(&self) -> (u32, u16) {
            self.format
        }
    }

    fn capture(out: mpsc::Sender<Vec<u8>>) -> Result<(cpal::Stream, u32), String> {
        let (device, config) = output()?;
        let (rate, channels) = (config.sample_rate(), config.channels() as usize);
        // 20 ms of s16le stereo per message, like on Linux.
        let chunk = rate as usize / 50 * 4;
        let mut msg = vec![BinKind::DesktopAudio as u8];
        let mut silent_ms = 0;
        let stream = device
            .build_input_stream::<f32, _, _>(
                config.config(),
                move |data, _| {
                    for part in data.chunks(rate as usize / 50 * channels) {
                        crate::pcm::to_stereo_s16(part, channels, &mut msg);
                        if msg.len() <= chunk {
                            continue;
                        }
                        silent_ms = if msg[1..].iter().all(|b| *b == 0) { silent_ms + 20 } else { 0 };
                        let full = std::mem::replace(&mut msg, vec![BinKind::DesktopAudio as u8]);
                        if silent_ms <= SILENCE_MS {
                            let _ = out.try_send(full);
                        }
                    }
                },
                |e| tracing::warn!("computer sound: {e}"),
                None,
            )
            .map_err(|e| format!("Could not capture the sound: {e}"))?;
        stream.play().map_err(|e| format!("Could not capture the sound: {e}"))?;
        Ok((stream, rate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn nobody_waits_for_a_question_at_the_computer() {
        static SINCE: Mutex<Option<Instant>> = Mutex::new(None);
        let patience = Duration::from_millis(100);
        assert_eq!(in_time(&SINCE, patience, || Ok(1)).await, Ok(1));
        assert_eq!(in_time(&SINCE, patience, || Err::<(), _>("no sound".into())).await, Err("no sound".into()));

        let (answer, asked) = std::sync::mpsc::channel::<()>();
        let hangs = in_time(&SINCE, patience, move || {
            let _ = asked.recv();
            Ok(2)
        });
        assert_eq!(hangs.await, Err(NOT_YET.into()));
        // Asked again meanwhile: told at once, without another thread.
        let started = Instant::now();
        assert_eq!(in_time(&SINCE, patience, || Ok(3)).await, Err(NOT_YET.into()));
        assert!(started.elapsed() < patience);

        answer.send(()).unwrap();
        while SINCE.lock().unwrap().is_some() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(in_time(&SINCE, patience, || Ok(4)).await, Ok(4));
    }
}
