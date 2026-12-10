//! Optional speech detection with Silero VAD (MIT, ~1.2 MB), run through the same downloaded
//! ONNX Runtime as the voice-removal models.
//!
//! We use the "sequence" export from silero-vad 6.3: each row of the input is one 32 ms frame
//! (512 samples at 16 kHz) with the previous frame's last 64 samples in front, and the LSTM
//! state is carried between calls. This gives the same per-frame probabilities as the
//! streaming model with a few hundred frames per call, so a minute of audio takes well
//! under a second on the CPU.

use crate::models::{ModelInfo, Store};
use crate::separate::{init_runtime, SepError};
use std::sync::atomic::{AtomicBool, Ordering};

pub const RATE: u32 = 16_000;
pub const FRAME: usize = 512;
pub const CONTEXT: usize = 64;
/// One probability per this many seconds.
pub const FRAME_SECS: f64 = FRAME as f64 / RATE as f64;
const BLOCK: usize = 512;

pub struct Vad {
    session: ort::session::Session,
}

impl Vad {
    pub fn load(store: &Store, info: &ModelInfo) -> Result<Self, SepError> {
        let rt = store.runtime_path().ok_or(SepError::NoRuntime)?;
        let env = init_runtime(&rt)?;
        let path = store.model_path(info);
        if !path.is_file() {
            return Err(SepError::NotDownloaded(info.name.clone()));
        }
        // A tiny LSTM: more threads only add overhead.
        let session = ort::session::Session::builder(env)?
            .with_intra_threads(1)
            .map_err(|e| -> ort::Error { e.into() })?
            .commit_from_file(&path)?;
        Ok(Self { session })
    }

    /// Speech probability for every 32 ms frame of 16 kHz mono audio.
    pub fn probabilities(
        &mut self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<Vec<f32>, SepError> {
        let frames = samples.len().div_ceil(FRAME);
        let mut out = Vec::with_capacity(frames);
        let mut h = vec![0f32; 128];
        let mut c = vec![0f32; 128];
        let mut context = [0f32; CONTEXT];
        let width = CONTEXT + FRAME;
        for first in (0..frames).step_by(BLOCK) {
            if cancel.load(Ordering::Relaxed) {
                return Err(SepError::Cancelled);
            }
            let n = BLOCK.min(frames - first);
            let mut block = vec![0f32; n * width];
            for f in 0..n {
                let row = &mut block[f * width..(f + 1) * width];
                row[..CONTEXT].copy_from_slice(&context);
                let a = (first + f) * FRAME;
                let b = (a + FRAME).min(samples.len());
                row[CONTEXT..CONTEXT + (b - a)].copy_from_slice(&samples[a..b]);
                context.copy_from_slice(&row[width - CONTEXT..]);
            }
            let input = ort::value::Tensor::from_array(([n, width], block))?;
            let hi = ort::value::Tensor::from_array(([1usize, 1, 128], h.clone()))?;
            let ci = ort::value::Tensor::from_array(([1usize, 1, 128], c.clone()))?;
            let res = self
                .session
                .run(ort::inputs!["input" => input, "h" => hi, "c" => ci])?;
            let (_, p) = res["speech_probs"].try_extract_tensor::<f32>()?;
            out.extend_from_slice(p);
            let (_, hn) = res["hn"].try_extract_tensor::<f32>()?;
            h.copy_from_slice(hn);
            let (_, cn) = res["cn"].try_extract_tensor::<f32>()?;
            c.copy_from_slice(cn);
        }
        out.truncate(frames);
        Ok(out)
    }
}
