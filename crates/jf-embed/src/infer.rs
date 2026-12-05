//! Running the model with OpenVINO, on the Arc GPU when there is one.

use std::path::Path;

use openvino::{Core, DeviceType, ElementType, Shape, Tensor};

use crate::frontend::{BANDS, PATCH_FRAMES};

/// Why the model can't run.
#[derive(Debug, thiserror::Error)]
pub enum InferError {
    #[error("OpenVINO runtime not available: {0}")]
    Runtime(String),
    #[error("model: {0}")]
    Model(String),
}

fn err(e: impl std::fmt::Display) -> InferError {
    InferError::Model(e.to_string())
}

/// What the model says about a batch of patches, averaged over them.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// The embedding (1280 numbers for Discogs-EffNet).
    pub embedding: Vec<f32>,
    /// Style activations (400 Discogs styles), when the model has them.
    pub styles: Option<Vec<f32>>,
}

/// Anything that turns patches into an [`Output`]; tests use a fake.
pub trait Embedder: Send {
    /// `patches` is `n × PATCH_FRAMES × BANDS`, row-major.
    fn embed(&mut self, patches: &[f32]) -> Result<Output, InferError>;
    /// Names the model and device, stored with each embedding.
    fn describe(&self) -> String;
}

/// Discogs-EffNet (or any model with the same input) through OpenVINO.
pub struct OpenVinoEmbedder {
    core: Core,
    path: String,
    compiled: Option<(usize, openvino::CompiledModel)>,
    device: String,
    name: String,
}

impl OpenVinoEmbedder {
    /// Load the model from `path` (ONNX or OpenVINO IR) for `device`
    /// (`GPU`, `CPU` or `AUTO`); falls back to the CPU if the device isn't
    /// there.
    pub fn load(path: &Path, device: &str) -> Result<Self, InferError> {
        let mut core = Core::new().map_err(|e| InferError::Runtime(e.to_string()))?;
        let devices: Vec<String> = core
            .available_devices()
            .map_err(err)?
            .iter()
            .map(ToString::to_string)
            .collect();
        let device = if devices.iter().any(|d| d.starts_with(device)) {
            device.to_owned()
        } else {
            tracing::info!(
                ?devices,
                wanted = device,
                "audio analysis falls back to the CPU"
            );
            "CPU".to_owned()
        };
        let path_str = path.to_string_lossy().into_owned();
        // Fail now, not on the first track, if the file isn't a model.
        core.read_model_from_file(&path_str, "").map_err(err)?;
        let name = path
            .file_stem()
            .map_or_else(|| "model".into(), |s| s.to_string_lossy().into_owned());
        Ok(Self {
            core,
            path: path_str,
            compiled: None,
            device,
            name,
        })
    }

    /// The device in use.
    #[must_use]
    pub fn device(&self) -> &str {
        &self.device
    }

    fn compiled_for(&mut self, n: usize) -> Result<&openvino::CompiledModel, InferError> {
        // A fixed batch size compiles faster on the GPU than a dynamic one;
        // tracks mostly need the same number of patches.
        if self.compiled.as_ref().is_none_or(|(b, _)| *b != n) {
            let shape = openvino::PartialShape::new_static(
                3,
                &[n as i64, PATCH_FRAMES as i64, BANDS as i64],
            )
            .map_err(err)?;
            let mut model = self
                .core
                .read_model_from_file(&self.path, "")
                .map_err(err)?;
            model.reshape_single_input(&shape).map_err(err)?;
            let device = DeviceType::from(self.device.as_str());
            let compiled = self.core.compile_model(&model, device).map_err(err)?;
            self.compiled = Some((n, compiled));
        }
        Ok(&self.compiled.as_ref().expect("just set").1)
    }
}

impl Embedder for OpenVinoEmbedder {
    fn embed(&mut self, patches: &[f32]) -> Result<Output, InferError> {
        let per = PATCH_FRAMES * BANDS;
        let n = patches.len() / per;
        if n == 0 {
            return Err(InferError::Model("no audio".into()));
        }
        let compiled = self.compiled_for(n)?;
        let mut request = compiled.create_infer_request().map_err(err)?;
        let shape = Shape::new(&[n as i64, PATCH_FRAMES as i64, BANDS as i64]).map_err(err)?;
        let mut input = Tensor::new(ElementType::F32, &shape).map_err(err)?;
        input
            .get_data_mut::<f32>()
            .map_err(err)?
            .copy_from_slice(&patches[..n * per]);
        request.set_input_tensor(&input).map_err(err)?;
        request.infer().map_err(err)?;
        let outputs = compiled.get_output_size().map_err(err)?;
        let mut embedding = None;
        let mut styles = None;
        for i in 0..outputs {
            let t = request.get_output_tensor_by_index(i).map_err(err)?;
            let data = t.get_data::<f32>().map_err(err)?;
            let width = data.len() / n;
            let mean: Vec<f32> = (0..width)
                .map(|j| (0..n).map(|r| data[r * width + j]).sum::<f32>() / n as f32)
                .collect();
            // Discogs-EffNet: activations over 400 styles, and the
            // 1280-wide embedding. Told apart by width.
            match width {
                400 => styles = Some(mean),
                w if w >= 128 && embedding.as_ref().is_none_or(|e: &Vec<f32>| w > e.len()) => {
                    embedding = Some(mean);
                }
                _ => {}
            }
        }
        Ok(Output {
            embedding: embedding.ok_or_else(|| InferError::Model("no embedding output".into()))?,
            styles,
        })
    }

    fn describe(&self) -> String {
        format!("{}@{}", self.name, self.device)
    }
}
