//! Sound sample conversions shared by the Windows and macOS audio code.
//! Kept free of any OS API, so it is tested on every platform.
#![cfg_attr(target_os = "linux", allow(dead_code))]

use std::collections::VecDeque;

/// Interleaved float samples with any number of channels → s16le stereo.
pub fn to_stereo_s16(input: &[f32], channels: usize, out: &mut Vec<u8>) {
    for frame in input.chunks_exact(channels.max(1)) {
        // Mono plays on both sides; beyond stereo only the front pair is kept.
        for v in [frame[0], frame[1.min(channels - 1)]] {
            out.extend_from_slice(&((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
    }
}

/// Microphone audio waiting to be played: s16le in, float frames out.
pub struct MicQueue {
    samples: VecDeque<f32>,
    /// Channels of the incoming audio.
    channels: usize,
    /// Start playing only after this many samples, to ride out network bursts.
    preroll: usize,
    /// Beyond this, the oldest audio is dropped, so the delay stays bounded.
    max: usize,
    playing: bool,
}

impl MicQueue {
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        let per_ms = sample_rate as usize * channels as usize / 1000;
        Self {
            samples: VecDeque::new(),
            channels: channels as usize,
            preroll: per_ms * 40,
            max: per_ms * 250,
            playing: false,
        }
    }

    pub fn push(&mut self, pcm: &[u8]) {
        self.samples.extend(pcm.chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0));
        if self.samples.len() > self.max {
            // Whole frames only, or left and right would swap.
            let excess = (self.samples.len() - self.preroll).next_multiple_of(self.channels);
            self.samples.drain(..excess.min(self.samples.len()));
        }
    }

    /// Fills a stereo output buffer; silence when there is nothing to play.
    pub fn fill_stereo(&mut self, out: &mut [f32]) {
        if !self.playing && self.samples.len() >= self.preroll {
            self.playing = true;
        }
        for frame in out.chunks_exact_mut(2) {
            if self.playing && self.samples.len() < self.channels {
                self.playing = false;
            }
            let (l, r) = if !self.playing {
                (0.0, 0.0)
            } else {
                let l = self.samples.pop_front().unwrap_or(0.0);
                (l, if self.channels == 2 { self.samples.pop_front().unwrap_or(0.0) } else { l })
            };
            frame[0] = l;
            frame[1] = r;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s16(v: &[u8]) -> Vec<i16> {
        v.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
    }

    #[test]
    fn converts_any_channel_count_to_stereo() {
        let mut out = Vec::new();
        to_stereo_s16(&[0.5, -2.0], 1, &mut out);
        assert_eq!(s16(&out), [16383, 16383, -32767, -32767]);
        out.clear();
        to_stereo_s16(&[1.0, 0.0, 0.3, 0.3, 0.3, 0.3], 6, &mut out);
        assert_eq!(s16(&out), [32767, 0]);
    }

    #[test]
    fn microphone_waits_for_a_little_audio_then_plays_on_both_sides() {
        let mut q = MicQueue::new(1000, 1); // 1 sample per ms
        let mut out = [9.0; 4];
        q.push(&16384i16.to_le_bytes().repeat(39));
        q.fill_stereo(&mut out);
        assert_eq!(out, [0.0; 4]);
        q.push(&16384i16.to_le_bytes());
        q.fill_stereo(&mut out);
        assert_eq!(out, [0.5; 4]);
        // Runs dry: silence, and it waits again before going on.
        let mut rest = [9.0; 200];
        q.fill_stereo(&mut rest);
        assert_eq!((rest[75], rest[76]), (0.5, 0.0));
        q.push(&16384i16.to_le_bytes());
        q.fill_stereo(&mut out);
        assert_eq!(out, [0.0; 4]);
    }

    #[test]
    fn microphone_delay_stays_bounded_and_sides_stay_in_place() {
        let mut q = MicQueue::new(1000, 2);
        let frame = [8192i16.to_le_bytes(), 16384i16.to_le_bytes()].concat();
        q.push(&frame.repeat(1000));
        assert!(q.samples.len() <= q.max);
        let mut out = [0.0; 2];
        q.fill_stereo(&mut out);
        assert_eq!(out, [0.25, 0.5]);
    }
}
