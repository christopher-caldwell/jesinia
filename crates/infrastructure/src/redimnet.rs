use parakeet_application::CapabilityError;
use parakeet_rs::ort::{self, session::Session, value::TensorRef};
use std::path::Path;

pub const DIMENSIONS: usize = 192;
pub const RUNTIME: &str = "onnx-cpu:waveform16k-v1";

pub struct RedimNet(Session);

impl RedimNet {
    pub fn load(path: &Path) -> Result<Self, CapabilityError> {
        let environment = ort::init().build().map_err(CapabilityError::new)?;
        let mut builder = Session::builder(&environment)
            .map_err(CapabilityError::new)?
            .with_intra_threads(2)
            .map_err(|error| CapabilityError::new(ort::Error::<()>::from(error)))?;
        let session = builder
            .commit_from_file(path)
            .map_err(CapabilityError::new)?;
        Ok(Self(session))
    }

    pub fn embed(&mut self, samples: &[f32]) -> Result<Vec<f32>, CapabilityError> {
        let waveform = TensorRef::from_array_view(([1, samples.len()], samples))
            .map_err(CapabilityError::new)?;
        let outputs = self
            .0
            .run(ort::inputs!["waveform" => waveform])
            .map_err(CapabilityError::new)?;
        let output = outputs
            .get("embedding")
            .ok_or_else(|| CapabilityError::message("ReDimNet2 returned no speaker embedding"))?;
        let (shape, values) = output
            .try_extract_tensor::<f32>()
            .map_err(CapabilityError::new)?;
        if shape.as_ref() != [1, DIMENSIONS as i64] {
            return Err(CapabilityError::message(
                "Unexpected ReDimNet2 embedding shape",
            ));
        }
        Ok(values.to_vec())
    }
}
