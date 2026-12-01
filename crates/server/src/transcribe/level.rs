//! Levelled loudness: a recording is brought to an even loudness before it is heard, a tenth of a second at a time, so
//! that a quiet voice (the far side of a phone call recorded on one side, someone away from the microphone) reaches
//! the model as loud as a near one. Each tenth of a second gets the gain that brings it to `TARGET`, `MOST` at most and
//! never so much that it clips; a tenth of a second barely above the recording's own background (its quietest tenth)
//! is raised as if it were `ABOVE_FLOOR` times it, so the background between words stays well under the speech. The
//! gains are the least of each half second around (a sudden loud word is not overshot), smoothed, and passed from one
//! tenth of a second to the next gradually.

/// A tenth of a second, at the model's 16 kHz.
const FRAME: usize = 1_600;
/// The loudness each tenth of a second is brought to (its root mean square): about -20 dB of full scale.
const TARGET: f32 = 0.1;
/// The most a tenth of a second is raised: 30 dB.
const MOST: f32 = 31.6;
/// How far above the background a tenth of a second counts as speech, at least, for its gain.
const ABOVE_FLOOR: f32 = 4.0;
/// The tenths of a second on each side whose least gain a tenth of a second takes, and over which it is smoothed.
const SPAN: usize = 5;

/// Brings `audio` (mono, at 16 kHz, samples from -1 to 1) to an even loudness, in place.
#[allow(clippy::cast_precision_loss)]
pub fn level(audio: &mut [f32]) {
    if audio.is_empty() {
        return;
    }
    let rms: Vec<f32> =
        audio.chunks(FRAME).map(|c| (c.iter().map(|x| x * x).sum::<f32>() / c.len() as f32).sqrt()).collect();
    let peak: Vec<f32> = audio.chunks(FRAME).map(|c| c.iter().fold(0_f32, |m, x| m.max(x.abs()))).collect();
    let frames = rms.len();
    // (The background: the quietest tenth of the recording's tenths of a second.)
    let mut sorted = rms.clone();
    sorted.sort_by(f32::total_cmp);
    let floor = sorted[frames / 10].max(1e-4);
    let wanted: Vec<f32> = rms
        .iter()
        .zip(&peak)
        .map(|(rms, peak)| (TARGET / rms.max(floor * ABOVE_FLOOR)).min(MOST).min(0.99 / peak.max(1e-6)))
        .collect();
    let around = |i: usize| i.saturating_sub(SPAN)..(i + SPAN + 1).min(frames);
    let least: Vec<f32> = (0..frames).map(|i| wanted[around(i)].iter().copied().fold(f32::MAX, f32::min)).collect();
    // (A Gaussian over the span, its deviation half of it.)
    let sigma = SPAN as f32 / 2.0;
    let gains: Vec<f32> = (0..frames)
        .map(|i| {
            let (mut sum, mut weights) = (0.0, 0.0);
            for j in around(i) {
                let d = j as f32 - i as f32;
                let w = (-(d * d) / (2.0 * sigma * sigma)).exp();
                sum += least[j] * w;
                weights += w;
            }
            sum / weights
        })
        .collect();
    // Each sample: the gains of the two tenths of a second whose middles it lies between, weighed by how near.
    for (n, sample) in audio.iter_mut().enumerate() {
        let at = ((n as f32 + 0.5) / FRAME as f32 - 0.5).max(0.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let i = (at as usize).min(frames - 1);
        let next = (i + 1).min(frames - 1);
        let f = at - i as f32;
        *sample = (*sample * (gains[i] * (1.0 - f) + gains[next] * f)).clamp(-1.0, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The loudness (root mean square) of `audio` between `from` and `to` seconds.
    fn loudness(audio: &[f32], from: f64, to: f64) -> f32 {
        let part = &audio[(from * 16_000.0) as usize..(to * 16_000.0) as usize];
        (part.iter().map(|x| x * x).sum::<f32>() / part.len() as f32).sqrt()
    }

    /// A tone of `amplitude` for `seconds`.
    fn tone(amplitude: f32, seconds: f64) -> Vec<f32> {
        (0..(seconds * 16_000.0) as usize).map(|i| amplitude * (i as f32 * 0.2).sin()).collect()
    }

    #[test]
    fn a_quiet_voice_is_brought_up_to_a_near_one() {
        // A near voice, a quiet one 26 dB under it, a near one again, and a faint background between.
        let mut audio = tone(0.3, 3.0);
        audio.extend(tone(0.015, 3.0));
        audio.extend(tone(0.3, 3.0));
        audio.extend(tone(0.0005, 2.0));
        level(&mut audio);
        let (near, quiet) = (loudness(&audio, 1.0, 2.0), loudness(&audio, 4.0, 5.0));
        assert!((near - TARGET).abs() < 0.01, "{near}");
        assert!((quiet - TARGET).abs() < 0.01, "{quiet}");
        // The background stays well under the speech.
        let background = loudness(&audio, 9.8, 10.8);
        assert!(background < TARGET / 3.0, "{background}");
        assert!(audio.iter().all(|x| x.abs() <= 1.0));
    }

    #[test]
    fn silence_stays_silent_and_nothing_clips() {
        let mut silent = vec![0.0; 32_000];
        level(&mut silent);
        assert!(silent.iter().all(|x| *x == 0.0));
        // A loud click in a quiet stretch is not raised past full scale.
        let mut audio = tone(0.01, 2.0);
        audio[16_000] = 0.9;
        level(&mut audio);
        assert!(audio.iter().all(|x| x.abs() <= 1.0));
        level(&mut []);
    }
}
