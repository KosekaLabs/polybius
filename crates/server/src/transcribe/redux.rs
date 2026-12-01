//! Parakeet Redux on the processor: the ternary Parakeet TDT 0.6B v3 (a FastConformer encoder, an LSTM prediction net
//! and a TDT joint), run by Polybius itself. Its ternary weights stay packed as they come (five base-3 digits a byte, a
//! scale per row and 128 inputs), about 120 MB, and are multiplied as they are by each frame's inputs rounded to eight
//! bits (`super::kernel`); the rest (the front end, the subsampling, the projections, the LSTM, the joint) is small and
//! kept as 32-bit numbers. A long recording is cut where its own voice detector hears no speech, into pieces of
//! `PIECE` seconds at most, each heard whole (the model hears worse over a whole long file).

use std::{collections::HashMap, path::Path};

use candle_core::{D, DType, Device, Result, Tensor};

/// The rate the model hears at, in samples a second.
pub const RATE: usize = 16_000;
const N_FFT: usize = 512;
const HOP: usize = 160;
const WINDOW: usize = 400;
const MELS: usize = 128;
const D_MODEL: usize = 1024;
const HEADS: usize = 8;
const LAYERS: usize = 24;
use super::{
    boost::{Boost, Boosting, Mark},
    kernel::GROUP,
};
/// The longest piece heard at once, in seconds.
const PIECE: f64 = 25.0;
/// A frame of the encoder, in seconds.
const FRAME: f64 = 0.08;
/// The voice detector's probability past which a frame holds speech.
const SPEECH: f32 = 0.5;
/// What is kept on each side of a piece's speech, in seconds.
const PADDING: f64 = 0.2;

/// A ternary matrix as stored: `out` rows of `ceil(inputs / 5)` bytes, and a scale per row and 128 inputs.
struct Ternary {
    packed: Vec<u8>,
    scales: Vec<f32>,
    out: usize,
    inputs: usize,
}

/// The cores it works on: two, the server's other work first.
fn threads() -> usize {
    2
}

/// The model: its weights, its words.
pub struct Redux {
    ternary: HashMap<String, Ternary>,
    dense: HashMap<String, Tensor>,
    vocabulary: Vec<String>,
    blank: usize,
    durations: Vec<usize>,
    max_symbols: usize,
    device: Device,
    mel: Tensor,
    dft: Tensor,
}

fn err(e: impl std::fmt::Display) -> candle_core::Error {
    candle_core::Error::Msg(e.to_string())
}

/// The tokens' pieces, by id, from the model's `tokenizer.json` (and one more, empty, for the blank after them; an id
/// with no piece is empty too).
pub fn vocabulary(tokenizer: &serde_json::Value) -> Result<Vec<String>> {
    let vocab = tokenizer["model"]["vocab"].as_object().ok_or_else(|| err("no vocabulary"))?;
    let mut vocabulary = vec![String::new(); vocab.len() + 1];
    for (piece, id) in vocab {
        let id = id.as_u64().unwrap_or(0) as usize;
        if id < vocabulary.len() {
            vocabulary[id] = piece.clone();
        }
    }
    Ok(vocabulary)
}

impl Redux {
    /// Loads `model.safetensors`, `ternary.json`, `config.json` and `tokenizer.json` from `folder`.
    pub fn load(folder: &Path) -> Result<Self> {
        let device = Device::Cpu;
        let read_json = |name: &str| -> Result<serde_json::Value> {
            let text = std::fs::read_to_string(folder.join(name)).map_err(err)?;
            serde_json::from_str(&text).map_err(err)
        };
        let ternary_info = read_json("ternary.json")?;
        let config = read_json("config.json")?;
        let tokenizer = read_json("tokenizer.json")?;
        let tensors = unsafe { candle_core::safetensors::MmapedSafetensors::new(folder.join("model.safetensors"))? };
        let mut ternary = HashMap::new();
        let mut taken = std::collections::HashSet::new();
        for module in ternary_info["quantized_modules"].as_array().ok_or_else(|| err("no quantized_modules"))? {
            let name = module["name"].as_str().unwrap_or_default().to_owned();
            let out = module["out_features"].as_u64().unwrap_or(0) as usize;
            let inputs = module["in_features"].as_u64().unwrap_or(0) as usize;
            if module["group_size"].as_u64() != Some(GROUP as u64) || !inputs.is_multiple_of(GROUP) {
                return Err(err(format!("{name}: groups other than {GROUP} inputs")));
            }
            let q = tensors.load(&format!("{name}.qweight"), &device)?;
            let s = tensors.load(&format!("{name}.scales"), &device)?;
            let packed = q.flatten_all()?.to_vec1::<u8>()?;
            let scales = s.to_dtype(DType::F32)?.flatten_all()?.to_vec1::<f32>()?;
            if packed.len() != out * inputs.div_ceil(5) || scales.len() != out * inputs / GROUP {
                return Err(err(format!("{name}: shapes")));
            }
            taken.insert(format!("{name}.qweight"));
            taken.insert(format!("{name}.scales"));
            ternary.insert(name, Ternary { packed, scales, out, inputs });
        }
        let mut dense = HashMap::new();
        for (name, _) in tensors.tensors() {
            if taken.contains(&name) || name.ends_with("num_batches_tracked") {
                continue;
            }
            let t = tensors.load(&name, &device)?.to_dtype(DType::F32)?;
            dense.insert(name, t);
        }
        let vocabulary = vocabulary(&tokenizer)?;
        let blank = config["blank_token_id"].as_u64().unwrap_or(8192) as usize;
        let durations =
            config["durations"].as_array().map(|d| d.iter().filter_map(|x| x.as_u64()).map(|x| x as usize).collect()).unwrap_or_default();
        let max_symbols = config["max_symbols_per_step"].as_u64().unwrap_or(10) as usize;
        let (mel, dft) = (Tensor::from_vec(mel_filters(), (MELS, N_FFT / 2 + 1), &device)?, dft_matrix(&device)?);
        Ok(Self {
            ternary,
            dense,
            vocabulary,
            blank,
            durations,
            max_symbols,
            device,
            mel: mel.t()?.contiguous()?,
            dft,
        })
    }

    fn w(&self, name: &str) -> Result<&Tensor> {
        self.dense.get(name).ok_or_else(|| err(format!("no weight {name}")))
    }

    /// `x` `[T, in]` times the ternary matrix `name`, transposed: `[T, out]`.
    fn tlinear(&self, x: &Tensor, name: &str) -> Result<Tensor> {
        let m = self.ternary.get(name).ok_or_else(|| err(format!("no ternary {name}")))?;
        let (frames, inputs) = x.dims2()?;
        if inputs != m.inputs {
            return Err(err(format!("{name}: {inputs} inputs, the matrix takes {}", m.inputs)));
        }
        let q = super::kernel::quantize(&x.flatten_all()?.to_vec1::<f32>()?, inputs);
        let y = super::kernel::product(&q, &m.packed, &m.scales, m.out, threads());
        Tensor::from_vec(y, (frames, m.out), &self.device)
    }

    fn linear(&self, x: &Tensor, name: &str) -> Result<Tensor> {
        x.matmul(&self.w(&format!("{name}.weight"))?.t()?)?.broadcast_add(self.w(&format!("{name}.bias"))?)
    }

    fn layer_norm(&self, x: &Tensor, name: &str) -> Result<Tensor> {
        let mean = x.mean_keepdim(D::Minus1)?;
        let centred = x.broadcast_sub(&mean)?;
        let var = centred.sqr()?.mean_keepdim(D::Minus1)?;
        let normed = centred.broadcast_div(&(var + 1e-5)?.sqrt()?)?;
        normed.broadcast_mul(self.w(&format!("{name}.weight"))?)?.broadcast_add(self.w(&format!("{name}.bias"))?)
    }

    /// Mono samples at 16 kHz -> normalised log-mel features `[L, 128]`, `L = n / 160`.
    pub fn features(&self, audio: &[f32]) -> Result<Tensor> {
        let n = audio.len();
        let frames_total = 1 + n / HOP;
        let frames = n / HOP;
        if frames < 2 {
            return Err(err("too short"));
        }
        let mut emphasised = Vec::with_capacity(n);
        emphasised.push(audio[0]);
        for t in 1..n {
            emphasised.push(audio[t] - 0.97 * audio[t - 1]);
        }
        let window: Vec<f32> =
            (0..WINDOW).map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (WINDOW - 1) as f64).cos()) as f32).collect();
        let offset = (N_FFT - WINDOW) / 2;
        let mut framed = vec![0.0_f32; frames * N_FFT];
        for f in 0..frames.min(frames_total) {
            let start = (f * HOP) as isize - (N_FFT / 2) as isize;
            for (i, w) in window.iter().enumerate() {
                let at = start + (offset + i) as isize;
                if at >= 0 && (at as usize) < n {
                    framed[f * N_FFT + offset + i] = emphasised[at as usize] * w;
                }
            }
        }
        let framed = Tensor::from_vec(framed, (frames, N_FFT), &self.device)?;
        let spectrum = framed.matmul(&self.dft)?; // [L, 2 * 257]: real parts, then imaginary
        let bins = N_FFT / 2 + 1;
        let power = (spectrum.narrow(1, 0, bins)?.sqr()? + spectrum.narrow(1, bins, bins)?.sqr()?)?;
        let mel = (power.matmul(&self.mel)? + 2f64.powi(-24))?.log()?; // [L, 128]
        let mean = mel.mean_keepdim(0)?;
        let centred = mel.broadcast_sub(&mean)?;
        let var = (centred.sqr()?.sum_keepdim(0)? / (frames - 1) as f64)?;
        centred.broadcast_div(&(var.sqrt()? + 1e-5)?)
    }

    fn subsampling(&self, features: &Tensor) -> Result<Tensor> {
        let p = "encoder.subsampling.layers";
        let conv = |h: &Tensor, i: usize, stride: usize, padding: usize, groups: usize| -> Result<Tensor> {
            let bias = self.w(&format!("{p}.{i}.bias"))?;
            h.conv2d(self.w(&format!("{p}.{i}.weight"))?, padding, stride, 1, groups)?
                .broadcast_add(&bias.reshape((1, bias.dim(0)?, 1, 1))?)
        };
        let h = features.unsqueeze(0)?.unsqueeze(0)?;
        let h = conv(&h, 0, 2, 1, 1)?.relu()?;
        let h = conv(&h, 2, 2, 1, 256)?;
        let h = conv(&h, 3, 1, 0, 1)?.relu()?;
        let h = conv(&h, 5, 2, 1, 256)?;
        let h = conv(&h, 6, 1, 0, 1)?.relu()?; // [1, 256, T, 16]
        let t = h.dim(2)?;
        let h = h.squeeze(0)?.permute((1, 0, 2))?.contiguous()?.reshape((t, 256 * 16))?;
        self.linear(&h, "encoder.subsampling.linear")
    }

    fn attention(&self, p: &str, x: &Tensor, pos: &Tensor) -> Result<Tensor> {
        let (t, d) = x.dims2()?;
        let dh = d / HEADS;
        let heads = |y: Tensor, rows: usize| -> Result<Tensor> { y.reshape((rows, HEADS, dh))?.transpose(0, 1)?.contiguous() };
        let q = heads(self.tlinear(x, &format!("{p}q_proj"))?, t)?;
        let k = heads(self.tlinear(x, &format!("{p}k_proj"))?, t)?;
        let v = heads(self.tlinear(x, &format!("{p}v_proj"))?, t)?;
        let r = heads(self.tlinear(pos, &format!("{p}relative_k_proj"))?, 2 * t - 1)?; // [H, 2T-1, D]
        let qu = q.broadcast_add(&self.w(&format!("{p}bias_u"))?.unsqueeze(1)?)?;
        let qv = q.broadcast_add(&self.w(&format!("{p}bias_v"))?.unsqueeze(1)?)?;
        let scale = (dh as f64).powf(-0.5);
        let mut outs = Vec::with_capacity(HEADS);
        for h in 0..HEADS {
            let raw = qv.get(h)?.matmul(&r.get(h)?.t()?)?.flatten_all()?.to_vec1::<f32>()?; // [T, 2T-1]
            let width = 2 * t - 1;
            let mut shifted = vec![0.0_f32; t * t];
            for i in 0..t {
                let from = i * width + (t - 1 - i);
                shifted[i * t..(i + 1) * t].copy_from_slice(&raw[from..from + t]);
            }
            let bd = Tensor::from_vec(shifted, (t, t), &self.device)?;
            let ac = qu.get(h)?.matmul(&k.get(h)?.t()?)?;
            let scores = ((ac + bd)? * scale)?;
            let weights = candle_nn::ops::softmax_last_dim(&scores)?;
            outs.push(weights.matmul(&v.get(h)?)?);
        }
        let out = Tensor::stack(&outs, 1)?.reshape((t, d))?; // [T, H, D] -> [T, d]
        self.tlinear(&out, &format!("{p}o_proj"))
    }

    fn conv_module(&self, p: &str, x: &Tensor) -> Result<Tensor> {
        let h = self.tlinear(x, &format!("{p}pointwise_conv1"))?; // [T, 2048]
        let h = (h.narrow(1, 0, D_MODEL)? * candle_nn::ops::sigmoid(&h.narrow(1, D_MODEL, D_MODEL)?)?)?;
        // Each channel its own filter along time (the weights `[1024, 1, K]`, zeros past the ends), in the frames'
        // own layout `[T, 1024]`, by hand: as one convolution per channel, the library's was the slowest part.
        let (frames, channels) = h.dims2()?;
        let x = h.flatten_all()?.to_vec1::<f32>()?;
        let w = self.w(&format!("{p}depthwise_conv.weight"))?;
        let taps = w.dim(2)?;
        // (Tap by tap, each a row over the channels, so that the innermost loop runs along memory.)
        let w = w.squeeze(1)?.t()?.contiguous()?.flatten_all()?.to_vec1::<f32>()?;
        let reach = taps / 2;
        let mut y = vec![0.0_f32; frames * channels];
        for t in 0..frames {
            let row = &mut y[t * channels..(t + 1) * channels];
            for k in 0..taps {
                let Some(from) = (t + k).checked_sub(reach).filter(|f| *f < frames) else { continue };
                let source = &x[from * channels..(from + 1) * channels];
                for ((out, v), g) in row.iter_mut().zip(source).zip(&w[k * channels..(k + 1) * channels]) {
                    *out += g * v;
                }
            }
        }
        let h = Tensor::from_vec(y, (frames, channels), &self.device)?;
        let mean = self.w(&format!("{p}norm.running_mean"))?;
        let var = self.w(&format!("{p}norm.running_var"))?;
        let gain = self.w(&format!("{p}norm.weight"))?.div(&(var + 1e-5)?.sqrt()?)?;
        let shift = (self.w(&format!("{p}norm.bias"))? - mean.mul(&gain)?)?;
        let h = h.broadcast_mul(&gain.unsqueeze(0)?)?.broadcast_add(&shift.unsqueeze(0)?)?;
        let h = candle_nn::ops::silu(&h)?;
        self.tlinear(&h, &format!("{p}pointwise_conv2"))
    }

    fn feed_forward(&self, p: &str, x: &Tensor) -> Result<Tensor> {
        let h = candle_nn::ops::silu(&self.tlinear(x, &format!("{p}linear1"))?)?;
        self.tlinear(&h, &format!("{p}linear2"))
    }

    fn layer(&self, i: usize, x: &Tensor, pos: &Tensor) -> Result<Tensor> {
        let p = format!("encoder.layers.{i}.");
        let x = (x + (self.feed_forward(&format!("{p}feed_forward1."), &self.layer_norm(x, &format!("{p}norm_feed_forward1"))?)? * 0.5)?)?;
        let x = (&x + self.attention(&format!("{p}self_attn."), &self.layer_norm(&x, &format!("{p}norm_self_att"))?, pos)?)?;
        let x = (&x + self.conv_module(&format!("{p}conv."), &self.layer_norm(&x, &format!("{p}norm_conv"))?)?)?;
        let x = (&x + (self.feed_forward(&format!("{p}feed_forward2."), &self.layer_norm(&x, &format!("{p}norm_feed_forward2"))?)? * 0.5)?)?;
        self.layer_norm(&x, &format!("{p}norm_out"))
    }

    /// The encoder's output `[T, 1024]`, and the subsampling's (what the voice detector reads), with each layer's output
    /// given to `seen` (for checks).
    pub fn encode(&self, features: &Tensor, seen: &mut dyn FnMut(&str, &Tensor)) -> Result<(Tensor, Tensor)> {
        let sub = self.subsampling(features)?;
        seen("subsampling", &sub);
        let t = sub.dim(0)?;
        let pos = Tensor::from_vec(relative_positions(t), (2 * t - 1, D_MODEL), &self.device)?;
        let mut x = sub.clone();
        for i in 0..LAYERS {
            x = self.layer(i, &x, &pos)?;
            seen(&format!("layer{i:02}"), &x);
        }
        Ok((x, sub))
    }

    /// The admins' hints, made ready for this model's decoder (see `boost`).
    pub fn boost(&self, hints: &[String]) -> Boost {
        Boost::new(hints, &self.vocabulary, super::boost::BONUS)
    }

    /// Greedy TDT decoding of the encoder's output, the hints weighed in (`boost`): the tokens, each with the frame it
    /// was heard at and the frames it lasts (its duration, a frame at least).
    pub fn decode(&self, encoded: &Tensor, boost: &Boost) -> Result<Vec<(usize, usize, usize)>> {
        let projected = self.linear(encoded, "encoder_projector")?; // [T, 640]
        let (frames, width) = projected.dims2()?;
        let head = Dense::of(self.w("joint.head.weight")?, self.w("joint.head.bias")?)?;
        let mut joint = Joint {
            projected: projected.flatten_all()?.to_vec1::<f32>()?,
            logits: vec![0.0_f32; head.rows],
            head,
            predictor: Predictor::of(self)?,
            state: vec![vec![0.0_f32; width]; 4], // h0, h1, c0, c1
            g: Vec::new(),
            hidden: vec![0.0_f32; width],
        };
        joint.g = joint.predictor.step(self.blank, &mut joint.state);
        let rule = Rule { blank: self.blank, durations: &self.durations, max_symbols: self.max_symbols };
        Ok(greedy(frames, &rule, &mut Boosting::new(boost, self.blank), &mut joint))
    }

    /// The words the tokens say, each with when it was said: a token whose piece starts with the word mark (`▁`)
    /// starts a word, the others go on the one before. `offset`: where the tokens' first frame is, in seconds.
    #[allow(clippy::cast_precision_loss)]
    pub fn words(&self, tokens: &[(usize, usize, usize)], offset: f64) -> Vec<Word> {
        let mut words: Vec<Word> = Vec::new();
        for &(id, frame, frames) in tokens {
            // (The control tokens and language tags come first in the vocabulary; never text.)
            let Some(piece) = self.vocabulary.get(id).filter(|p| !(p.starts_with('<') && p.ends_with('>'))) else {
                continue;
            };
            let to = offset + (frame + frames) as f64 * FRAME;
            match words.last_mut() {
                Some(word) if !piece.starts_with('\u{2581}') => {
                    word.text.push_str(piece);
                    word.to = to;
                }
                _ => words.push(Word {
                    from: offset + frame as f64 * FRAME,
                    to,
                    text: piece.trim_start_matches('\u{2581}').to_owned(),
                }),
            }
        }
        words.retain(|w| !w.text.trim().is_empty());
        words
    }

    /// What a recording (mono, 16 kHz) says, word by word with their times, the hints weighed in (`boost`): a short one
    /// heard whole, a long one piece by piece (`pieces`); and how much of it the voice detector holds for speech.
    /// Nothing for one too short to hear.
    pub fn transcribe(&self, audio: &[f32], boost: &Boost) -> Result<Said> {
        #[allow(clippy::cast_precision_loss)]
        let seconds = audio.len() as f64 / RATE as f64;
        if audio.len() < RATE / 4 {
            return Ok(Said { to: seconds, ..Said::default() });
        }
        if seconds <= PIECE {
            return self.heard(audio, 0.0, boost);
        }
        let sub = self.subsampling(&self.features(audio)?)?;
        let speech = self.speech(&sub)?;
        let mut said = Said { words: Vec::new(), speech: spoken(&speech), from: 0.0, to: seconds };
        for (from, to) in pieces(&speech, seconds) {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let at = |s: f64| ((s * RATE as f64) as usize).min(audio.len());
            said.words.extend(self.heard(&audio[at(from)..at(to)], from, boost)?.words);
        }
        Ok(said)
    }

    /// What a piece says, heard whole, its words' times from `offset` seconds.
    fn heard(&self, audio: &[f32], offset: f64, boost: &Boost) -> Result<Said> {
        #[allow(clippy::cast_precision_loss)]
        let (from, to) = (offset, offset + audio.len() as f64 / RATE as f64);
        if audio.len() < RATE / 4 {
            return Ok(Said { from, to, ..Said::default() });
        }
        let features = self.features(audio)?;
        let (encoded, sub) = self.encode(&features, &mut |_, _| {})?;
        let words = self.words(&self.decode(&encoded, boost)?, offset);
        Ok(Said { words, speech: spoken(&self.speech(&sub)?), from, to })
    }

    /// A speech probability per 80 ms frame, from the subsampling's output.
    pub fn speech(&self, sub: &Tensor) -> Result<Vec<f32>> {
        let conv = |h: &Tensor, name: &str, padding: usize| -> Result<Tensor> {
            let bias = self.w(&format!("vad_head.{name}.bias"))?;
            h.conv1d(self.w(&format!("vad_head.{name}.weight"))?, padding, 1, 1, 1)?.broadcast_add(&bias.reshape((1, bias.dim(0)?, 1))?)
        };
        let h = sub.t()?.unsqueeze(0)?.contiguous()?;
        let h = conv(&h, "proj", 0)?.relu()?;
        let h = conv(&h, "ctx", 2)?.relu()?;
        candle_nn::ops::sigmoid(&conv(&h, "out", 0)?)?.flatten_all()?.to_vec1::<f32>()
    }
}

/// A word heard, with when it was said, in seconds from the start of what was heard.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Word {
    pub from: f64,
    pub to: f64,
    pub text: String,
}

/// What a recording says: its words, how many seconds of it the voice detector holds for speech, and the stretch heard.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Said {
    pub words: Vec<Word>,
    pub speech: f64,
    /// Where the stretch heard starts and ends, in seconds, as its words' times count them (a whole recording: from 0
    /// to its length), silence included: the timed blocks show the quiet at either end (see `blocks`).
    #[serde(default)]
    pub from: f64,
    #[serde(default)]
    pub to: f64,
}

impl Said {
    /// What was said, as one text.
    pub fn text(&self) -> String {
        text_of(&self.words)
    }
}

/// The words as one text, a space between two.
pub fn text_of(words: &[Word]) -> String {
    words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// The seconds of speech the voice detector's probabilities hold (one per frame).
#[allow(clippy::cast_precision_loss)]
fn spoken(speech: &[f32]) -> f64 {
    speech.iter().filter(|p| **p > SPEECH).count() as f64 * FRAME
}

/// Where a recording of `seconds` is heard, given its voice detector's probability per frame (`speech`): its runs of
/// speech, packed into pieces of `PIECE` seconds at most, each cut only where no one speaks (a run longer than that
/// alone is cut at its quietest frame), with `PADDING` on each side. From and to, in seconds.
fn pieces(speech: &[f32], seconds: f64) -> Vec<(f64, f64)> {
    // (The runs of speech, as frames.)
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while at < speech.len() {
        if speech[at] > SPEECH {
            let start = at;
            while at < speech.len() && speech[at] > SPEECH {
                at += 1;
            }
            runs.push((start, at));
        } else {
            at += 1;
        }
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let most = (PIECE / FRAME) as usize;
    // (A run too long alone is cut at its least likely frame, again and again.)
    let mut cut = Vec::new();
    for (mut start, end) in runs {
        while end - start > most {
            let within = start + most / 2..start + most;
            let quietest = within.clone().min_by(|a, b| speech[*a].total_cmp(&speech[*b])).unwrap_or(start + most);
            cut.push((start, quietest));
            start = quietest;
        }
        cut.push((start, end));
    }
    let mut packed: Vec<(usize, usize)> = Vec::new();
    for (start, end) in cut {
        match packed.last_mut() {
            Some(last) if end - last.0 <= most => last.1 = end,
            _ => packed.push((start, end)),
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let time = |frame: usize| frame as f64 * FRAME;
    packed.into_iter().map(|(start, end)| ((time(start) - PADDING).max(0.0), (time(end) + PADDING).min(seconds))).collect()
}

pub(super) fn argmax(v: &[f32]) -> usize {
    let mut best = 0;
    for (i, x) in v.iter().enumerate() {
        if *x > v[best] {
            best = i;
        }
    }
    best
}

/// The joint as the decoder sees it: the logits of a frame, the tokens' then the durations', as the prediction net
/// stands; and the prediction net stepped by each token taken.
trait Heads {
    /// What the prediction net holds, to go back to.
    type Saved;
    fn logits(&mut self, frame: usize) -> &[f32];
    fn took(&mut self, token: usize);
    fn save(&self) -> Self::Saved;
    fn restore(&mut self, saved: Self::Saved);
}

/// The TDT decoding's rule: the blank, the durations the joint chooses among, and how many tokens a frame may hold.
struct Rule<'a> {
    blank: usize,
    durations: &'a [usize],
    max_symbols: usize,
}

/// Greedy TDT decoding over `frames` frames: at each step, the likeliest token (the hints weighed in, `boosting`) and
/// the likeliest duration; a token stays on its frame unless its duration moves on, the blank moves on a frame at
/// least, and `max_symbols` tokens on one frame move on too. A token taken for a hint (not the model's own best) is on
/// trial until the word of the hint it began is whole: if the model writes something else first, or the decoding
/// ends mid-word, the decoding goes back to it and takes the next best, passing it over. The tokens, each with its
/// frame and its duration.
fn greedy<H: Heads>(frames: usize, rule: &Rule, boosting: &mut Boosting, heads: &mut H) -> Vec<(usize, usize, usize)> {
    /// Where the decoding stood as it took a token for a hint, to go back to, and the token.
    struct Trial<S> {
        t: usize,
        on_frame: usize,
        tokens: usize,
        boosting: Mark,
        heads: S,
        token: usize,
    }
    let vocab = rule.blank + 1;
    let (mut t, mut on_frame, mut tokens) = (0, 0, Vec::new());
    let (mut trial, mut passed): (Option<Trial<H::Saved>>, Vec<usize>) = (None, Vec::new());
    loop {
        let broken = if t < frames {
            let logits = heads.logits(t);
            let (k, hinted) = boosting.choose(&logits[..vocab], if trial.is_some() { &[] } else { &passed });
            let mut d = rule.durations[argmax(&logits[vocab..])];
            if hinted && trial.is_none() {
                let (boosting, heads) = (boosting.mark(), heads.save());
                trial = Some(Trial { t, on_frame, tokens: tokens.len(), boosting, heads, token: k });
            }
            let mut broken = false;
            if k == rule.blank {
                d = d.max(1);
            } else if boosting.took(k, hinted) {
                tokens.push((k, t, d.max(1)));
                heads.took(k);
                on_frame += 1;
            } else {
                broken = true;
            }
            if d > 0 {
                on_frame = 0;
            } else if on_frame >= rule.max_symbols {
                d = 1;
                on_frame = 0;
            }
            t += d;
            broken
        } else if boosting.whole_at_end() || trial.is_none() {
            break;
        } else {
            true
        };
        if let Some(back) = trial.take_if(|_| broken) {
            (t, on_frame) = (back.t, back.on_frame);
            tokens.truncate(back.tokens);
            boosting.back(back.boosting);
            heads.restore(back.heads);
            passed.push(back.token);
        } else if !boosting.trying() {
            trial = None;
            passed.clear();
        }
    }
    tokens
}

/// The model's joint and prediction net, for `greedy`.
struct Joint {
    /// The encoder's output, projected: `[T, width]`.
    projected: Vec<f32>,
    head: Dense,
    predictor: Predictor,
    state: Vec<Vec<f32>>,
    /// The prediction net's output.
    g: Vec<f32>,
    hidden: Vec<f32>,
    logits: Vec<f32>,
}

impl Heads for Joint {
    type Saved = (Vec<Vec<f32>>, Vec<f32>);

    fn logits(&mut self, frame: usize) -> &[f32] {
        let width = self.hidden.len();
        for (h, (e, p)) in self.hidden.iter_mut().zip(self.projected[frame * width..(frame + 1) * width].iter().zip(&self.g)) {
            *h = (e + p).max(0.0);
        }
        self.head.apply(&self.hidden, &mut self.logits);
        &self.logits
    }

    fn took(&mut self, token: usize) {
        self.g = self.predictor.step(token, &mut self.state);
    }

    fn save(&self) -> Self::Saved {
        (self.state.clone(), self.g.clone())
    }

    fn restore(&mut self, (state, g): Self::Saved) {
        (self.state, self.g) = (state, g);
    }
}

/// A small dense layer kept as plain rows, for the decoder's one-vector steps.
struct Dense {
    weight: Vec<f32>,
    bias: Vec<f32>,
    rows: usize,
    cols: usize,
}

impl Dense {
    fn of(weight: &Tensor, bias: &Tensor) -> Result<Self> {
        let (rows, cols) = weight.dims2()?;
        Ok(Self { weight: weight.flatten_all()?.to_vec1()?, bias: bias.to_vec1()?, rows, cols })
    }

    fn apply(&self, x: &[f32], out: &mut [f32]) {
        for (r, o) in out.iter_mut().enumerate().take(self.rows) {
            *o = self.bias[r] + dot(&self.weight[r * self.cols..(r + 1) * self.cols], x);
        }
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0.0_f32; 8];
    let ((ca, ra), (cb, rb)) = (a.as_chunks::<8>(), b.as_chunks::<8>());
    for (x, y) in ca.iter().zip(cb) {
        for i in 0..8 {
            acc[i] += x[i] * y[i];
        }
    }
    acc.iter().sum::<f32>() + ra.iter().zip(rb).map(|(x, y)| x * y).sum::<f32>()
}

/// The prediction net: an embedding, a two-layer LSTM (gates i, f, g, o) and a projection.
struct Predictor {
    embedding: Vec<f32>,
    width: usize,
    ih: [Dense; 2],
    hh: [Dense; 2],
    out: Dense,
}

impl Predictor {
    fn of(m: &Redux) -> Result<Self> {
        let embedding = m.w("decoder.embedding.weight")?;
        let width = embedding.dim(1)?;
        let lstm = |kind: &str, l: usize| Dense::of(m.w(&format!("decoder.lstm.weight_{kind}_l{l}"))?, m.w(&format!("decoder.lstm.bias_{kind}_l{l}"))?);
        Ok(Self {
            embedding: embedding.flatten_all()?.to_vec1()?,
            width,
            ih: [lstm("ih", 0)?, lstm("ih", 1)?],
            hh: [lstm("hh", 0)?, lstm("hh", 1)?],
            out: Dense::of(m.w("decoder.decoder_projector.weight")?, m.w("decoder.decoder_projector.bias")?)?,
        })
    }

    /// One token in; `state` is h0, h1, c0, c1; answers the projected output.
    fn step(&self, token: usize, state: &mut [Vec<f32>]) -> Vec<f32> {
        let w = self.width;
        let sigmoid = |x: f32| 1.0 / (1.0 + (-x).exp());
        let mut x = self.embedding[token * w..(token + 1) * w].to_vec();
        let (mut a, mut b) = (vec![0.0; 4 * w], vec![0.0; 4 * w]);
        for l in 0..2 {
            self.ih[l].apply(&x, &mut a);
            self.hh[l].apply(&state[l], &mut b);
            let mut h = vec![0.0; w];
            for j in 0..w {
                let (i, f, g, o) = (a[j] + b[j], a[w + j] + b[w + j], a[2 * w + j] + b[2 * w + j], a[3 * w + j] + b[3 * w + j]);
                let c = sigmoid(f) * state[2 + l][j] + sigmoid(i) * g.tanh();
                state[2 + l][j] = c;
                h[j] = sigmoid(o) * c.tanh();
            }
            state[l].clone_from(&h);
            x = h;
        }
        let mut out = vec![0.0; self.out.rows];
        self.out.apply(&x, &mut out);
        out
    }
}

/// `[2T-1, 1024]`: row r is position T-1-r; sin and cos interleaved.
fn relative_positions(t: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity((2 * t - 1) * D_MODEL);
    for r in 0..2 * t - 1 {
        let p = (t as f32 - 1.0) - r as f32;
        for k in 0..D_MODEL / 2 {
            let inv = 1.0 / 10000_f32.powf((2 * k) as f32 / D_MODEL as f32);
            let a = p * inv;
            out.push(a.sin());
            out.push(a.cos());
        }
    }
    out
}

/// `[512, 2 * 257]`: the real parts' columns (cos), then the imaginary parts' (-sin).
fn dft_matrix(device: &Device) -> Result<Tensor> {
    let bins = N_FFT / 2 + 1;
    let mut m = vec![0.0_f32; N_FFT * 2 * bins];
    for n in 0..N_FFT {
        for k in 0..bins {
            let a = 2.0 * std::f64::consts::PI * ((n * k) % N_FFT) as f64 / N_FFT as f64;
            m[n * 2 * bins + k] = a.cos() as f32;
            m[n * 2 * bins + bins + k] = -a.sin() as f32;
        }
    }
    Tensor::from_vec(m, (N_FFT, 2 * bins), device)
}

/// `[128, 257]`: Slaney's mel scale and area norm, 0 to 8 kHz, worked out in f64.
fn mel_filters() -> Vec<f32> {
    let bins = N_FFT / 2 + 1;
    let (f_sp, min_log_hz, min_log_mel, step) = (200.0 / 3.0, 1000.0, 15.0, (6.4_f64).ln() / 27.0);
    let to_mel = |f: f64| if f >= min_log_hz { min_log_mel + (f.max(1e-10) / min_log_hz).ln() / step } else { f / f_sp };
    let to_hz = |m: f64| if m >= min_log_mel { min_log_hz * (step * (m - min_log_mel)).exp() } else { m * f_sp };
    let (lo, hi) = (to_mel(0.0), to_mel(RATE as f64 / 2.0));
    let points: Vec<f64> = (0..MELS + 2).map(|i| to_hz(lo + (hi - lo) * i as f64 / (MELS + 1) as f64)).collect();
    let mut out = vec![0.0_f32; MELS * bins];
    for m in 0..MELS {
        let norm = 2.0 / (points[m + 2] - points[m]);
        for b in 0..bins {
            let f = (RATE / 2) as f64 * b as f64 / (bins - 1) as f64;
            let down = (f - points[m]) / (points[m + 1] - points[m]);
            let up = (points[m + 2] - f) / (points[m + 2] - points[m + 1]);
            out[m * bins + b] = (down.min(up).max(0.0) * norm) as f32;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_recording_is_cut_only_where_no_one_speaks() {
        // (Frames of 80 ms: speech is 1, a pause 0.)
        let frames = |runs: &[(usize, bool)]| -> Vec<f32> {
            runs.iter().flat_map(|(n, speech)| std::iter::repeat_n(if *speech { 0.9 } else { 0.1 }, *n)).collect()
        };
        // Three runs of 10 s with pauses of 2 s between: two fit in 25 s, the third starts a piece of its own.
        let speech = frames(&[(25, false), (125, true), (25, false), (125, true), (25, false), (125, true), (25, false)]);
        let seconds = speech.len() as f64 * FRAME;
        let got = pieces(&speech, seconds);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!((got[0].0 - (2.0 - PADDING)).abs() < 1e-9 && (got[0].1 - (24.0 + PADDING)).abs() < 1e-9, "{got:?}");
        assert!((got[1].0 - (26.0 - PADDING)).abs() < 1e-9 && (got[1].1 - (36.0 + PADDING)).abs() < 1e-9, "{got:?}");
        // A run of speech of a minute, with no pause: cut at its quietest frames, each piece 25 s at most.
        let mut long = frames(&[(750, true)]);
        long[300] = 0.6;
        let got = pieces(&long, 60.0);
        assert!(got.iter().all(|(from, to)| to - from <= PIECE + 2.0 * PADDING + 1e-9), "{got:?}");
        assert!((got[0].1 - (300.0 * FRAME + PADDING)).abs() < 1e-9, "cut at the quietest frame: {got:?}");
        // Silence alone: nothing to hear.
        assert!(pieces(&frames(&[(500, false)]), 40.0).is_empty());
    }

    /// A joint that hears, frame after frame, a token likeliest and another a margin behind it, and moves on a frame
    /// after each (durations 0 and 1).
    struct Scripted {
        frames: Vec<(usize, usize, f32)>,
        vocab: usize,
        logits: Vec<f32>,
    }

    impl Heads for Scripted {
        type Saved = ();

        fn logits(&mut self, frame: usize) -> &[f32] {
            let (best, second, margin) = self.frames[frame];
            self.logits = vec![-10.0; self.vocab + 2];
            self.logits[best] = 0.0;
            self.logits[second] = -margin;
            self.logits[self.vocab + 1] = 0.0;
            &self.logits
        }

        fn took(&mut self, _: usize) {}

        fn save(&self) {}

        fn restore(&mut self, (): ()) {}
    }

    #[test]
    fn a_hint_tips_a_close_call_in_decoding_and_no_hints_change_nothing() {
        let vocabulary: Vec<String> = ["<unk>", "▁", "1", "0", "▁ans", "▁et", ""].iter().map(|p| (*p).to_owned()).collect();
        let (blank, rule) = (6, Rule { blank: 6, durations: &[0, 1], max_symbols: 10 });
        let id = |piece: &str| vocabulary.iter().position(|p| p == piece).unwrap();
        let sure = |piece: &str| (id(piece), 0, 5.0);
        // "▁100", a pause, then "▁ans" only just likelier than "▁" (on to "000"), then "000".
        let heard = |margin: f32| {
            let mut frames: Vec<_> = ["▁", "1", "0", "0"].iter().map(|p| sure(p)).collect();
            frames.push((blank, id("▁ans"), 2.0));
            frames.push((id("▁ans"), id("▁"), margin));
            frames.extend(["0", "0", "0"].iter().map(|p| sure(p)));
            frames
        };
        let decode = |hints: &[&str], margin: f32| -> String {
            let boost = Boost::new(&hints.iter().map(|h| (*h).to_owned()).collect::<Vec<_>>(), &vocabulary, 1.0);
            let mut heads = Scripted { frames: heard(margin), vocab: blank + 1, logits: Vec::new() };
            let tokens = greedy(heads.frames.len(), &rule, &mut Boosting::new(&boost, blank), &mut heads);
            assert!(tokens.iter().enumerate().all(|(i, (_, frame, d))| *d == 1 && *frame == i + usize::from(i >= 4)));
            tokens.iter().map(|(k, _, _)| vocabulary[*k].as_str()).collect()
        };
        // No hints, or none that matches: the likeliest token at each frame.
        assert_eq!(decode(&[], 0.5), "▁100▁ans000");
        assert_eq!(decode(&["et", "10 et"], 0.5), "▁100▁ans000");
        // The hint tips the close call, across the pause, by two letters (the most a token counts: the one `▁` adds and
        // one of the three before it); not one the model is surer of.
        assert_eq!(decode(&["100 000"], 0.5), "▁100▁000");
        assert_eq!(decode(&["100 000"], 1.5), "▁100▁000");
        assert_eq!(decode(&["100 000"], 2.5), "▁100▁ans000");
        assert_eq!(decode(&["100 000"], 8.0), "▁100▁ans000");
    }

    #[test]
    fn a_token_taken_for_a_hint_is_gone_back_on_unless_its_word_is_written_whole() {
        let vocabulary: Vec<String> =
            ["<unk>", "▁par", "▁pas", "ak", "eet", "▁x", ""].iter().map(|p| (*p).to_owned()).collect();
        let (blank, rule) = (6, Rule { blank: 6, durations: &[0, 1], max_symbols: 10 });
        let id = |piece: &str| vocabulary.iter().position(|p| p == piece).unwrap();
        let boost = Boost::new(&["Parakeet".to_owned()], &vocabulary, 1.0);
        // `▁pas` heard only just better than `▁par`, which the hint begins, then what comes after.
        let decode = |after: &[&str]| -> String {
            let mut frames = vec![(id("▁pas"), id("▁par"), 0.5)];
            frames.extend(after.iter().map(|p| (id(p), 0, 5.0)));
            let mut heads = Scripted { frames, vocab: blank + 1, logits: Vec::new() };
            let tokens = greedy(heads.frames.len(), &rule, &mut Boosting::new(&boost, blank), &mut heads);
            assert!(tokens.iter().enumerate().all(|(i, (_, frame, d))| *d == 1 && *frame == i));
            tokens.iter().map(|(k, _, _)| vocabulary[*k].as_str()).collect()
        };
        // The hint's word written whole: it stands. Another word after `▁par`, or the end mid-word: the model's own.
        assert_eq!(decode(&["ak", "eet"]), "▁parakeet");
        assert_eq!(decode(&["ak", "eet", "▁x"]), "▁parakeet▁x");
        assert_eq!(decode(&["▁x"]), "▁pas▁x");
        assert_eq!(decode(&["ak", "▁x"]), "▁pasak▁x");
        assert_eq!(decode(&["ak"]), "▁pasak");
    }
}
