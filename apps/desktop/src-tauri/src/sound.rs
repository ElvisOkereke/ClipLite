//! Sound cue for pop-up notices: a short sine beep built in memory and played
//! asynchronously with `PlaySoundW`. Works even when pop-ups are off.
use crate::overlay::Notice;
use std::f64::consts::TAU;

/// Which cue a notice plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    Saved,
    Started,
    Stopped,
}

impl Cue {
    /// Only a saved clip, a recording start and a recording stop have a cue.
    pub fn of(n: &Notice) -> Option<Cue> {
        match n {
            Notice::ClipSaved { .. } => Some(Cue::Saved),
            Notice::RecordingStarted { .. } => Some(Cue::Started),
            Notice::RecordingStopped { .. } => Some(Cue::Stopped),
            _ => None,
        }
    }

    /// (frequency Hz, length ms)
    fn tone(self) -> (u32, u32) {
        match self {
            Cue::Saved => (880, 90),
            Cue::Started => (660, 90),
            Cue::Stopped => (440, 120),
        }
    }
}

const SAMPLE_RATE: u32 = 44_100;
const FADE_MS: u32 = 5;
const AMPLITUDE: f64 = 0.35 * i16::MAX as f64;

/// A 16-bit mono PCM WAV of a sine tone with a `FADE_MS` linear fade in and out.
pub fn tone_wav(freq_hz: u32, ms: u32, sample_rate: u32) -> Vec<u8> {
    let n = (sample_rate as u64 * ms as u64 / 1000) as usize;
    let fade = ((sample_rate as u64 * FADE_MS as u64 / 1000) as usize).min(n / 2).max(1);
    let data_len = (n * 2) as u32;
    let mut w = Vec::with_capacity(44 + n * 2);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&sample_rate.to_le_bytes());
    w.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..n {
        let gain = (i.min(n - 1 - i) as f64 / fade as f64).min(1.0);
        let x = (TAU * freq_hz as f64 * i as f64 / sample_rate as f64).sin();
        w.extend_from_slice(&((x * gain * AMPLITUDE) as i16).to_le_bytes());
    }
    w
}

/// Play the cue for `n` (if it has one) without blocking.
pub fn cue(n: &Notice) {
    if let Some(c) = Cue::of(n) {
        play(c);
    }
}

#[cfg(windows)]
fn play(c: Cue) {
    use std::sync::OnceLock;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

    // SND_ASYNC returns before the sound has played, so the data must outlive
    // the call: one static buffer per cue.
    static SAVED: OnceLock<Vec<u8>> = OnceLock::new();
    static STARTED: OnceLock<Vec<u8>> = OnceLock::new();
    static STOPPED: OnceLock<Vec<u8>> = OnceLock::new();
    let cell = match c {
        Cue::Saved => &SAVED,
        Cue::Started => &STARTED,
        Cue::Stopped => &STOPPED,
    };
    let wav = cell.get_or_init(|| {
        let (hz, ms) = c.tone();
        tone_wav(hz, ms, SAMPLE_RATE)
    });
    // SAFETY: with SND_MEMORY the first argument points at a WAV image, which
    // is `'static` here.
    let _ = unsafe { PlaySoundW(PCWSTR(wav.as_ptr().cast()), HMODULE::default(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT) };
}

#[cfg(not(windows))]
fn play(_: Cue) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(b: &[u8], o: usize) -> u32 { u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) }
    fn i16_at(b: &[u8], o: usize) -> i16 { i16::from_le_bytes(b[o..o + 2].try_into().unwrap()) }

    #[test]
    fn tone_wav_header_and_length() {
        let w = tone_wav(880, 90, 44_100);
        let data_len = (44_100u32 * 90 / 1000 * 2) as usize;
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..12], b"WAVE");
        assert_eq!(&w[12..16], b"fmt ");
        assert_eq!(u32_at(&w, 16), 16);
        assert_eq!(i16_at(&w, 20), 1); // PCM
        assert_eq!(i16_at(&w, 22), 1); // mono
        assert_eq!(u32_at(&w, 24), 44_100);
        assert_eq!(u32_at(&w, 28), 44_100 * 2); // byte rate
        assert_eq!(i16_at(&w, 32), 2); // block align
        assert_eq!(i16_at(&w, 34), 16); // bits
        assert_eq!(&w[36..40], b"data");
        assert_eq!(u32_at(&w, 40) as usize, data_len);
        assert_eq!(w.len(), 44 + data_len);
        assert_eq!(u32_at(&w, 4) as usize, w.len() - 8);
    }

    #[test]
    fn tone_wav_fades() {
        let w = tone_wav(660, 90, 44_100);
        let n = (w.len() - 44) / 2;
        let s = |i: usize| i16_at(&w, 44 + i * 2).unsigned_abs() as i32;
        let peak = (0..n).map(s).max().unwrap();
        assert!(peak > 11_000, "tone reaches full level: {peak}");
        assert_eq!((s(0), s(n - 1)), (0, 0), "silent at both ends");
        // The fade is a ramp: the first/last 1 ms stay well below full level,
        // and full level is reached within the 5 ms fade.
        let (ms1, fade) = (44_100 / 1000, 44_100 * 5 / 1000);
        let max_in = |r: std::ops::Range<usize>| r.map(s).max().unwrap();
        assert!(max_in(0..ms1) < peak / 4, "fade in is gradual");
        assert!(max_in(n - ms1..n) < peak / 4, "fade out is gradual");
        assert!(max_in(0..fade + 50) > peak * 9 / 10, "full level after the fade in");
        assert!(max_in(n - fade - 50..n) > peak * 9 / 10, "full level before the fade out");
    }
}
