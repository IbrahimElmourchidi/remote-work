//! Streams the computer's sound (what plays on its speakers) to the phone.
//!
//! * Linux: records the monitor of the default output with `parec`
//!   (PipeWire / PulseAudio). The computer keeps playing sound normally.
//! * Windows / macOS: not yet (WASAPI loopback / ScreenCaptureKit next).

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;

pub use imp::{availability, DesktopAudio};

#[cfg(target_os = "linux")]
mod imp {
    use std::io::Read;
    use std::process::{Child, Command, Stdio};

    use protocol::BinKind;
    use tokio::sync::mpsc;

    use super::{CHANNELS, SAMPLE_RATE};

    /// 20 ms of audio per message.
    const CHUNK_BYTES: usize = (SAMPLE_RATE as usize / 50) * CHANNELS as usize * 2;
    /// Silence is sent for this many chunks (200 ms), so the phone plays the
    /// end of a sound, and then not at all: it would cost 0.7 GB per hour.
    const SILENT_CHUNKS: u32 = 10;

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
                        if silent > SILENT_CHUNKS {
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
    use tokio::sync::mpsc;

    pub fn availability() -> Result<(), String> {
        Err("Coming soon on this OS.".into())
    }

    pub struct DesktopAudio;

    impl DesktopAudio {
        pub fn start(_out: mpsc::Sender<Vec<u8>>) -> Result<Self, String> {
            Err(availability().unwrap_err())
        }
    }
}
