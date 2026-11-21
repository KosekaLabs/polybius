//! Whisper's network, as `transcribe` runs it: the audio encoder, and a text decoder that keeps what it worked out for
//! the tokens before (each layer's keys and values), so each next token costs one token's work rather than all the
//! text's again. Its weights are those of a model's `model.safetensors` (Hugging Face's names), as candle's own Whisper
//! reads them; that one's decoder starts over from the first token at every step, which makes a long recording's
//! transcript many times slower with the larger models.

use candle_core::{D, DType, Device, IndexOp, Module, Result, Tensor};
use candle_nn::{Conv1d, Conv1dConfig, Embedding, LayerNorm, Linear, VarBuilder};
use candle_transformers::models::whisper::Config;

/// How many of the encoder's heads attend at once.
const HEADS_AT_ONCE: usize = 4;

/// One attention of a layer: its projections, its heads, and in the decoder what it keeps of the tokens before (its
/// own attention) or of the audio (its attention to the encoder's output).
struct Attention {
    query: Linear,
    key: Linear,
    value: Linear,
    out: Linear,
    heads: usize,
    kept: Option<(Tensor, Tensor)>,
}

impl Attention {
    fn load(state: usize, heads: usize, vb: VarBuilder) -> Result<Self> {
        Ok(Self {
            query: candle_nn::linear(state, state, vb.pp("q_proj"))?,
            key: candle_nn::linear_no_bias(state, state, vb.pp("k_proj"))?,
            value: candle_nn::linear(state, state, vb.pp("v_proj"))?,
            out: candle_nn::linear(state, state, vb.pp("out_proj"))?,
            heads,
            kept: None,
        })
    }

    /// `x` split into its heads: (batch, heads, positions, size of a head).
    fn split(&self, x: &Tensor) -> Result<Tensor> {
        let (batch, positions, state) = x.dims3()?;
        x.reshape((batch, positions, self.heads, state / self.heads))?.transpose(1, 2)
    }

    /// Attention over all of `x` (the encoder's), a few heads at a time (`HEADS_AT_ONCE`): a window's 1,500 positions
    /// give each head 1,500 × 1,500 weights, and all twenty of large v3's at once would take more of the card's memory
    /// than the rest of a window's work.
    fn over(&self, x: &Tensor) -> Result<Tensor> {
        let (_, _, state) = x.dims3()?;
        #[allow(clippy::cast_precision_loss)]
        let scale = ((state / self.heads) as f64).powf(-0.25);
        let query = (self.split(&self.query.forward(x)?)? * scale)?;
        let key = (self.split(&self.key.forward(x)?)?.transpose(2, 3)? * scale)?;
        let value = self.split(&self.value.forward(x)?)?;
        let mut heard = Vec::new();
        let mut first = 0;
        while first < self.heads {
            let count = HEADS_AT_ONCE.min(self.heads - first);
            let (query, key) = (query.narrow(1, first, count)?.contiguous()?, key.narrow(1, first, count)?.contiguous()?);
            let weights = candle_nn::ops::softmax_last_dim(&query.matmul(&key)?)?;
            heard.push(weights.matmul(&value.narrow(1, first, count)?.contiguous()?)?);
            first += count;
        }
        self.out.forward(&Tensor::cat(&heard, 1)?.transpose(1, 2)?.flatten_from(2)?)
    }

    /// The decoder's attention to its own tokens: the new ones (`x`) after those kept, as `mask` lets them see.
    fn after_kept(&mut self, x: &Tensor, mask: Option<&Tensor>) -> Result<Tensor> {
        let (mut key, mut value) = (self.key.forward(x)?, self.value.forward(x)?);
        if let Some((key_before, value_before)) = &self.kept {
            key = Tensor::cat(&[key_before, &key], 1)?;
            value = Tensor::cat(&[value_before, &value], 1)?;
        }
        self.kept = Some((key.clone(), value.clone()));
        self.attend(&self.query.forward(x)?, &key, &value, mask)
    }

    /// The decoder's attention to the audio (`audio`, the encoder's output), whose keys and values it works out once.
    fn over_audio(&mut self, x: &Tensor, audio: &Tensor) -> Result<Tensor> {
        let (key, value) = match &self.kept {
            Some(kept) => kept.clone(),
            None => {
                let kept = (self.key.forward(audio)?, self.value.forward(audio)?);
                self.kept = Some(kept.clone());
                kept
            }
        };
        self.attend(&self.query.forward(x)?, &key, &value, None)
    }

    fn attend(&self, query: &Tensor, key: &Tensor, value: &Tensor, mask: Option<&Tensor>) -> Result<Tensor> {
        let (_, _, state) = query.dims3()?;
        #[allow(clippy::cast_precision_loss)]
        let scale = ((state / self.heads) as f64).powf(-0.25);
        let query = (self.split(query)? * scale)?.contiguous()?;
        let key = (self.split(key)?.transpose(2, 3)? * scale)?.contiguous()?;
        let value = self.split(value)?.contiguous()?;
        let mut weights = query.matmul(&key)?;
        if let Some(mask) = mask {
            weights = weights.broadcast_add(mask)?;
        }
        let weights = candle_nn::ops::softmax_last_dim(&weights)?;
        self.out.forward(&weights.matmul(&value)?.transpose(1, 2)?.flatten_from(2)?)
    }
}

/// A layer's norm, as Whisper's (its weight and bias, ε 10⁻⁵).
fn norm(size: usize, vb: VarBuilder) -> Result<LayerNorm> {
    Ok(LayerNorm::new(vb.get(size, "weight")?, vb.get(size, "bias")?, 1e-5))
}

/// A layer's feed-forward part.
struct Mlp {
    norm: LayerNorm,
    up: Linear,
    down: Linear,
}

impl Mlp {
    fn load(state: usize, vb: &VarBuilder) -> Result<Self> {
        Ok(Self {
            norm: norm(state, vb.pp("final_layer_norm"))?,
            up: candle_nn::linear(state, state * 4, vb.pp("fc1"))?,
            down: candle_nn::linear(state * 4, state, vb.pp("fc2"))?,
        })
    }

    /// `x` with what it adds.
    fn after(&self, x: &Tensor) -> Result<Tensor> {
        x + self.down.forward(&self.up.forward(&self.norm.forward(x)?)?.gelu()?)?
    }
}

/// The audio encoder: a 30-second window's mel spectrogram to what the decoder attends to.
pub struct Encoder {
    first: Conv1d,
    second: Conv1d,
    positions: Tensor,
    layers: Vec<(Attention, LayerNorm, Mlp)>,
    norm: LayerNorm,
}

/// One of the encoder's two convolutions (a kernel of 3, padded by 1).
fn convolution(inputs: usize, outputs: usize, stride: usize, vb: VarBuilder) -> Result<Conv1d> {
    let config = Conv1dConfig { padding: 1, stride, groups: 1, dilation: 1, cudnn_fwd_algo: None };
    Ok(Conv1d::new(vb.get((outputs, inputs, 3), "weight")?, Some(vb.get(outputs, "bias")?), config))
}

/// The encoder's positions: Whisper's sinusoids, in the model's numbers (`dtype`).
fn sinusoids(length: usize, channels: usize, device: &Device, dtype: DType) -> Result<Tensor> {
    #[allow(clippy::cast_precision_loss)]
    let step = 10_000_f32.ln() / (channels / 2 - 1) as f32;
    #[allow(clippy::cast_precision_loss)]
    let inverse: Vec<f32> = (0..channels / 2).map(|i| (i as f32 * -step).exp()).collect();
    let inverse = Tensor::new(inverse.as_slice(), device)?.unsqueeze(0)?;
    #[allow(clippy::cast_possible_truncation)]
    let at = Tensor::arange(0, length as u32, device)?.to_dtype(DType::F32)?.unsqueeze(1)?;
    let shape = (length, channels / 2);
    let scaled = (at.broadcast_as(shape)? * inverse.broadcast_as(shape)?)?;
    Tensor::cat(&[scaled.sin()?, scaled.cos()?], 1)?.to_dtype(dtype)
}

impl Encoder {
    pub fn load(vb: VarBuilder, config: &Config) -> Result<Self> {
        let (state, heads) = (config.d_model, config.encoder_attention_heads);
        let layers = (0..config.encoder_layers)
            .map(|i| {
                let vb = vb.pp(format!("layers.{i}"));
                let attention = Attention::load(state, heads, vb.pp("self_attn"))?;
                Ok((attention, norm(state, vb.pp("self_attn_layer_norm"))?, Mlp::load(state, &vb)?))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            first: convolution(config.num_mel_bins, state, 1, vb.pp("conv1"))?,
            second: convolution(state, state, 2, vb.pp("conv2"))?,
            positions: sinusoids(config.max_source_positions, state, vb.device(), vb.dtype())?,
            layers,
            norm: norm(state, vb.pp("layer_norm"))?,
        })
    }

    /// What a window's mel spectrogram (1, mel bands, 3000 frames) gives the decoder to attend to.
    pub fn forward(&self, mel: &Tensor) -> Result<Tensor> {
        let x = self.first.forward(mel)?.gelu()?;
        let x = self.second.forward(&x)?.gelu()?.transpose(1, 2)?;
        let mut x = x.broadcast_add(&self.positions.narrow(0, 0, x.dim(1)?)?)?;
        for (attention, attention_norm, mlp) in &self.layers {
            x = (&x + attention.over(&attention_norm.forward(&x)?)?)?;
            x = mlp.after(&x)?;
        }
        self.norm.forward(&x)
    }
}

/// One of the decoder's layers.
struct DecoderLayer {
    own: Attention,
    own_norm: LayerNorm,
    audio: Attention,
    audio_norm: LayerNorm,
    mlp: Mlp,
}

/// The text decoder, which keeps what it worked out of the tokens given since `start`.
pub struct Decoder {
    embedding: Embedding,
    vocabulary: Linear,
    positions: Tensor,
    layers: Vec<DecoderLayer>,
    norm: LayerNorm,
    /// How many tokens it was given since it started over.
    given: usize,
}

impl Decoder {
    pub fn load(vb: VarBuilder, config: &Config) -> Result<Self> {
        let (state, heads) = (config.d_model, config.decoder_attention_heads);
        let layers = (0..config.decoder_layers)
            .map(|i| {
                let vb = vb.pp(format!("layers.{i}"));
                Ok(DecoderLayer {
                    own: Attention::load(state, heads, vb.pp("self_attn"))?,
                    own_norm: norm(state, vb.pp("self_attn_layer_norm"))?,
                    audio: Attention::load(state, heads, vb.pp("encoder_attn"))?,
                    audio_norm: norm(state, vb.pp("encoder_attn_layer_norm"))?,
                    mlp: Mlp::load(state, &vb)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let embedding = candle_nn::embedding(config.vocab_size, state, vb.pp("embed_tokens"))?;
        Ok(Self {
            // (The tokens' likelihoods: each token's embedding against the last position's state.)
            vocabulary: Linear::new(embedding.embeddings().clone(), None),
            embedding,
            positions: vb.get((config.max_target_positions, state), "embed_positions.weight")?,
            layers,
            norm: norm(state, vb.pp("layer_norm"))?,
            given: 0,
        })
    }

    /// Starts over, for a new window (its audio, its first tokens).
    pub fn start(&mut self) {
        self.given = 0;
        for layer in &mut self.layers {
            layer.own.kept = None;
            layer.audio.kept = None;
        }
    }

    /// The logits of the token after `tokens` (which follow those given since it started), for the window whose audio
    /// the encoder gave (`audio`): a vector of the vocabulary's size.
    pub fn next(&mut self, tokens: &[u32], audio: &Tensor) -> Result<Tensor> {
        let device = audio.device();
        let (before, count) = (self.given, tokens.len());
        let x = self.embedding.forward(&Tensor::new(tokens, device)?.unsqueeze(0)?)?;
        let mut x = x.broadcast_add(&self.positions.narrow(0, before, count)?)?;
        // Each new token sees those before it, never those after.
        let mask = if count > 1 {
            let mask: Vec<f32> = (0..count)
                .flat_map(|i| (0..before + count).map(move |j| if j > before + i { f32::NEG_INFINITY } else { 0.0 }))
                .collect();
            Some(Tensor::from_vec(mask, (count, before + count), device)?.to_dtype(audio.dtype())?)
        } else {
            None
        };
        for layer in &mut self.layers {
            x = (&x + layer.own.after_kept(&layer.own_norm.forward(&x)?, mask.as_ref())?)?;
            x = (&x + layer.audio.over_audio(&layer.audio_norm.forward(&x)?, audio)?)?;
            x = layer.mlp.after(&x)?;
        }
        self.given += count;
        let last = self.norm.forward(&x.i((.., count - 1..))?)?;
        self.vocabulary.forward(&last)?.i(0)?.i(0)?.to_dtype(DType::F32)
    }
}

/// The likeliest token of `logits`.
pub fn likeliest(logits: &Tensor) -> Result<u32> {
    logits.argmax(D::Minus1)?.to_scalar::<u32>()
}
