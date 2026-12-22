//! Saves the phone's microphone stream to a WAV file, so you can listen to
//! exactly what arrived (debugging before it becomes a virtual microphone).

use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;

pub fn recordings_dir() -> PathBuf {
    dirs::audio_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("Remote Work recordings")
}

pub struct MicRecorder {
    writer: hound::WavWriter<BufWriter<File>>,
    pub path: PathBuf,
}

impl MicRecorder {
    pub fn start(client: &str, sample_rate: u32, channels: u16) -> anyhow::Result<Self> {
        let dir = recordings_dir();
        std::fs::create_dir_all(&dir)?;
        let safe: String = client
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let stamp = chrono_like_stamp();
        let path = dir.join(format!("mic-{stamp}-{safe}.wav"));
        let spec = hound::WavSpec {
            channels,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let writer = hound::WavWriter::create(&path, spec)?;
        Ok(Self { writer, path })
    }

    /// `pcm` is little-endian signed 16-bit samples.
    pub fn write(&mut self, pcm: &[u8]) -> anyhow::Result<()> {
        for s in pcm.chunks_exact(2) {
            self.writer.write_sample(i16::from_le_bytes([s[0], s[1]]))?;
        }
        Ok(())
    }

    pub fn finish(self) -> anyhow::Result<PathBuf> {
        let path = self.path.clone();
        self.writer.finalize()?;
        Ok(path)
    }
}

/// Peak level of a chunk of s16le samples, 0.0–1.0.
pub fn peak(pcm: &[u8]) -> f32 {
    pcm.chunks_exact(2)
        .map(|s| (i16::from_le_bytes([s[0], s[1]]) as i32).unsigned_abs())
        .max()
        .map(|p| p as f32 / 32768.0)
        .unwrap_or(0.0)
}

/// Local time as YYYYMMDD-HHMMSS without pulling in a date crate.
fn chrono_like_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // UTC is fine for file names; days-from-civil algorithm (Howard Hinnant).
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", tod / 3600, tod % 3600 / 60, tod % 60)
}
