//! A voice message played faster, without its pitch rising and without an echo: its sound is stretched here (WSOLA,
//! the waveform-similarity overlap-add that suits speech), into a WAV the player then plays at its own rate.
//!
//! Browsers keep a voice's pitch at a faster rate themselves, but Safari (every browser on an iPhone) does it with a
//! method made for music, which smears speech into an echo that grows with the speed, and changing the rate while it
//! plays makes a glitch. So the player never asks the browser for a rate: at 1× it plays the file, at any other speed
//! the file stretched here (`player.rs`).
//!
//! How: the sound is cut into overlapping frames (30 ms, Hann-windowed, laid down every 15 ms); each next frame is
//! taken from where the speed puts it in the recording, moved by up to 10 ms to where it best continues the frame
//! before (their waveforms most alike), so the pieces join without a seam or a doubled sound.

#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]

/// A frame, in seconds.
const FRAME: f64 = 0.030;
/// How far a frame may move from where the speed puts it to join the one before best, in seconds.
const TOLERANCE: f64 = 0.010;
/// The rough search's step, in samples (then refined around the best, sample by sample).
const COARSE: usize = 4;

/// The sound `input` (mono, at `rate` samples a second) played `speed` times faster, its pitch kept: about
/// `input.len() / speed` samples. At 1× (or a speed that is not one), the sound as it is.
pub fn stretch(input: &[f32], rate: u32, speed: f64) -> Vec<f32> {
    if !speed.is_finite() || speed <= 0.0 || (speed - 1.0).abs() < 1e-6 || input.is_empty() {
        return input.to_vec();
    }
    let rate = f64::from(rate.max(1));
    // (Even, so that two windows half a frame apart sum to exactly one.)
    let frame = (((FRAME * rate) as usize).max(16) / 2) * 2;
    let hop = frame / 2;
    let tolerance = ((TOLERANCE * rate) as usize).max(1);
    let window: Vec<f32> =
        (0..frame).map(|n| (0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / frame as f64).cos()) as f32).collect();

    let wanted = (input.len() as f64 / speed).round() as usize;
    let mut output = vec![0.0_f32; wanted + frame];
    // The recording with silence around it, so a frame may reach past either end.
    let pad = tolerance + frame;
    let mut padded = vec![0.0_f32; pad];
    padded.extend_from_slice(input);
    padded.resize(padded.len() + pad + frame * 2 + (hop as f64 * speed) as usize + 1, 0.0);
    let at = |position: usize| &padded[position..position + frame];

    // Where the frame laid down last was taken from (in `padded`).
    let mut previous = pad;
    let mut out = 0;
    while out < wanted {
        let taken = if out == 0 {
            pad
        } else {
            // Where the speed puts this frame, and the sound that would follow the frame before naturally.
            let nominal = pad as f64 + out as f64 * speed;
            let nominal = nominal.round() as usize;
            let natural = at(previous + hop);
            let low = nominal.saturating_sub(tolerance).max(1);
            let high = (nominal + tolerance).min(padded.len() - frame - 1);
            best_join(&padded, natural, low, high, frame)
        };
        for (n, (sample, weight)) in at(taken).iter().zip(&window).enumerate() {
            if let Some(slot) = output.get_mut(out + n) {
                *slot += sample * weight;
            }
        }
        previous = taken;
        out += hop;
    }
    // (The first half frame had no frame before it to complete its window: it fades in, as the recording starts.)
    output.truncate(wanted);
    output
}

/// Where, between `low` and `high` in `sound`, a frame of `length` samples is most like `natural` (normalised
/// cross-correlation over its first half, where it overlaps the frame before): roughly, every `COARSE` samples, then
/// sample by sample around the best.
fn best_join(sound: &[f32], natural: &[f32], low: usize, high: usize, length: usize) -> usize {
    let overlap = length / 2;
    let likeness = |start: usize, step: usize| -> f32 {
        let candidate = &sound[start..start + overlap];
        let (mut dot, mut energy) = (0.0_f32, 0.0_f32);
        for i in (0..overlap).step_by(step) {
            dot += candidate[i] * natural[i];
            energy += candidate[i] * candidate[i];
        }
        if energy <= f32::EPSILON { 0.0 } else { dot / energy.sqrt() }
    };
    if high <= low {
        return low;
    }
    let mut best = low;
    let mut best_score = f32::NEG_INFINITY;
    for start in (low..=high).step_by(COARSE) {
        let score = likeness(start, 2);
        if score > best_score {
            best_score = score;
            best = start;
        }
    }
    let (from, to) = (best.saturating_sub(COARSE).max(low), (best + COARSE).min(high));
    best_score = f32::NEG_INFINITY;
    for start in from..=to {
        let score = likeness(start, 1);
        if score > best_score {
            best_score = score;
            best = start;
        }
    }
    best
}

/// A WAV file of the sound (mono, 16-bit PCM, at `rate` samples a second).
pub fn wav(samples: &[f32], rate: u32) -> Vec<u8> {
    let data = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX - 36);
    let mut file = Vec::with_capacity(44 + samples.len() * 2);
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(36 + data).to_le_bytes());
    file.extend_from_slice(b"WAVEfmt ");
    file.extend_from_slice(&16_u32.to_le_bytes());
    file.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    file.extend_from_slice(&1_u16.to_le_bytes()); // mono
    file.extend_from_slice(&rate.to_le_bytes());
    file.extend_from_slice(&(rate * 2).to_le_bytes());
    file.extend_from_slice(&2_u16.to_le_bytes());
    file.extend_from_slice(&16_u16.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&data.to_le_bytes());
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
        file.extend_from_slice(&value.to_le_bytes());
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 24_000;

    fn tone(hz: f64, seconds: f64) -> Vec<f32> {
        (0..(seconds * f64::from(RATE)) as usize)
            .map(|n| (0.5 * (std::f64::consts::TAU * hz * n as f64 / f64::from(RATE)).sin()) as f32)
            .collect()
    }

    /// The frequency of a sound, by its upward zero crossings (away from its ends).
    fn frequency(sound: &[f32]) -> f64 {
        let middle = &sound[sound.len() / 10..sound.len() * 9 / 10];
        let crossings = middle.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        crossings as f64 / (middle.len() as f64 / f64::from(RATE))
    }

    fn rms(sound: &[f32]) -> f64 {
        (sound.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / sound.len() as f64).sqrt()
    }

    #[test]
    fn it_is_as_much_shorter_as_the_speed_asks() {
        let sound = tone(220.0, 3.0);
        for speed in [1.5, 2.0, 2.5, 3.0] {
            let out = stretch(&sound, RATE, speed);
            let expected = (sound.len() as f64 / speed).round() as usize;
            assert_eq!(out.len(), expected, "{speed}×");
        }
        assert_eq!(stretch(&sound, RATE, 1.0), sound);
        assert_eq!(stretch(&sound, RATE, f64::NAN), sound);
        assert!(stretch(&[], RATE, 2.0).is_empty());
    }

    #[test]
    fn its_pitch_and_loudness_stay() {
        for hz in [130.0, 220.0, 440.0, 1000.0] {
            let sound = tone(hz, 2.0);
            for speed in [1.5, 2.0, 3.0] {
                let out = stretch(&sound, RATE, speed);
                let heard = frequency(&out);
                assert!((heard - hz).abs() / hz < 0.02, "{hz} Hz at {speed}×: heard {heard:.1} Hz");
                let middle = &out[out.len() / 10..out.len() * 9 / 10];
                let ratio = rms(middle) / rms(&sound);
                assert!((0.9..1.1).contains(&ratio), "{hz} Hz at {speed}×: loudness × {ratio:.3}");
            }
        }
    }

    #[test]
    fn a_short_sound_is_heard_once_with_no_echo() {
        // Silence, a 40 ms burst at 300 Hz, silence: sped up, the burst comes once, and nothing sounds after it.
        let mut sound = vec![0.0_f32; RATE as usize];
        sound.extend(tone(300.0, 0.04));
        sound.extend(vec![0.0_f32; RATE as usize]);
        for speed in [1.5, 2.0, 2.5, 3.0] {
            let out = stretch(&sound, RATE, speed);
            // Where it sounds (10 ms blocks above a whisper).
            let block = RATE as usize / 100;
            let loud: Vec<usize> = out.chunks(block).enumerate().filter(|(_, b)| rms(b) > 0.02).map(|(i, _)| i).collect();
            assert!(!loud.is_empty(), "{speed}×: the burst is gone");
            let span = loud.last().unwrap() - loud.first().unwrap() + 1;
            assert_eq!(span, loud.len(), "{speed}×: the burst comes in pieces (an echo): {loud:?}");
            // Never longer than the burst itself plus a frame's fade on each side.
            assert!(span <= 4 + 6, "{speed}×: the burst lasts {span} blocks: {loud:?}");
        }
    }

    #[test]
    fn a_wav_file_is_well_formed() {
        let file = wav(&[0.0, 1.0, -1.0, 2.0], 24_000);
        assert_eq!(&file[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(file[4..8].try_into().unwrap()), 36 + 8);
        assert_eq!(&file[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(file[24..28].try_into().unwrap()), 24_000);
        assert_eq!(&file[36..40], b"data");
        assert_eq!(u32::from_le_bytes(file[40..44].try_into().unwrap()), 8);
        let samples: Vec<i16> = file[44..].chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(samples, vec![0, i16::MAX, -i16::MAX, i16::MAX]);
    }
}
