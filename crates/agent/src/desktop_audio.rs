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

pub use imp::{availability, DesktopAudio};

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
