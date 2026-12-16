//! Asset- and backend-dependent `transcribe-cpp` FFI boundary.
//!
//! Kept intentionally thin and isolated so coverage and mutation testing
//! measure all model-free runtime, device-matching, hint-mapping, output-mapping
//! and verification logic in the parent `speech_runtime` module.

use std::path::Path;
use std::sync::Once;

use scriber_core::ports::PortError;
use transcribe_cpp::{
    Backend, Device, DeviceType, Model, ModelOptions, RunOptions, Session, Transcript, VadInfo,
    VadResult, VadSession,
};

use super::{
    ComputeDevice, ComputeDeviceType, DeviceSelection, LoadedSession, LoadedVadSession,
    NativeLoader, NativeVadLoader, resolve_device_index, vad_options_for, vad_segments_to_seconds,
};
use crate::extract::VadSettings;

static SILENCE_LOGS: Once = Once::new();

fn silence_native_logs() {
    SILENCE_LOGS.call_once(transcribe_cpp::disable_logging);
}

fn map_device_type(kind: DeviceType) -> ComputeDeviceType {
    match kind {
        DeviceType::Cpu => ComputeDeviceType::Cpu,
        DeviceType::Gpu => ComputeDeviceType::Gpu,
        DeviceType::Igpu => ComputeDeviceType::Igpu,
        DeviceType::Accel => ComputeDeviceType::Accel,
        DeviceType::Unknown => ComputeDeviceType::Unknown,
    }
}

fn map_device(dev: &Device) -> ComputeDevice {
    ComputeDevice {
        name: dev.name.clone(),
        description: dev.description.clone(),
        kind: dev.kind.clone(),
        device_type: map_device_type(dev.device_type),
        device_id: dev.device_id.clone(),
        device_uuid: dev.device_uuid.clone(),
        memory_total: dev.memory_total,
        memory_free: dev.memory_free,
        index: dev.index,
    }
}

/// Live compute devices registered with `transcribe-cpp`.
#[must_use]
pub fn compute_devices() -> Vec<ComputeDevice> {
    silence_native_logs();
    transcribe_cpp::devices().iter().map(map_device).collect()
}

struct NativeModel {
    _model: Model,
    session: Session,
    backend: String,
}

impl LoadedSession for NativeModel {
    fn run(&mut self, samples: &[f32], options: &RunOptions) -> Result<Transcript, PortError> {
        self.session
            .run(samples, options)
            .map_err(|e| PortError(format!("could not transcribe audio: {e}")))
    }

    fn backend(&self) -> &str {
        &self.backend
    }
}

pub(super) struct RealLoader;

impl NativeLoader for RealLoader {
    fn load(
        &self,
        path: &Path,
        selection: Option<&DeviceSelection>,
    ) -> Result<Box<dyn LoadedSession>, PortError> {
        silence_native_logs();
        let options = match selection {
            Some(sel) => {
                let live = transcribe_cpp::devices();
                let mapped: Vec<ComputeDevice> = live.iter().map(map_device).collect();
                let matched_idx = resolve_device_index(sel, &mapped)?;
                let device = live
                    .into_iter()
                    .nth(matched_idx)
                    .ok_or_else(|| PortError("matched compute device disappeared".to_string()))?;
                ModelOptions {
                    backend: sel.backend.to_transcribe_backend(),
                    device: Some(device),
                    ..ModelOptions::default()
                }
            }
            None => ModelOptions {
                backend: Backend::Auto,
                ..ModelOptions::default()
            },
        };
        let model = Model::load_with(path, &options)
            .map_err(|e| PortError(format!("could not load {}: {e}", path.display())))?;
        let backend = model.backend();
        let session = model.session().map_err(|e| {
            PortError(format!(
                "could not open session for {}: {e}",
                path.display()
            ))
        })?;
        Ok(Box::new(NativeModel {
            _model: model,
            session,
            backend,
        }))
    }
}

pub(super) struct RealVadLoader;

impl NativeVadLoader for RealVadLoader {
    fn load(&self, path: &Path) -> Result<(VadInfo, Box<dyn LoadedVadSession>), PortError> {
        silence_native_logs();
        let model = Model::load(path)
            .map_err(|e| PortError(format!("could not load VAD model {}: {e}", path.display())))?;
        let info = model
            .vad_info()
            .map_err(|e| PortError(format!("could not read VAD model metadata: {e}")))?;
        let session = model
            .vad_session()
            .map_err(|e| PortError(format!("could not open VAD session: {e}")))?;
        Ok((info, Box::new(session)))
    }
}

impl LoadedVadSession for VadSession {
    fn feed(&mut self, samples: &[f32]) -> Result<VadResult, PortError> {
        self.stream_feed(samples)
            .map_err(|e| PortError(format!("could not feed VAD stream: {e}")))
    }

    fn flush(&mut self) -> Result<VadResult, PortError> {
        self.stream_flush()
            .map_err(|e| PortError(format!("could not flush VAD stream: {e}")))
    }

    fn reset(&mut self) {
        self.stream_reset();
    }
}

/// Runs Silero VAD at `model` on 16 kHz mono `samples` with `settings`,
/// returning speech spans as `(start_s, end_s)` in seconds.
///
/// # Errors
///
/// [`PortError`] if the Silero model cannot be loaded, a VAD session cannot be
/// opened, VAD inference fails, or native sample offsets cannot be represented.
pub fn vad_spans(
    model: &Path,
    samples: &[f32],
    settings: &VadSettings,
) -> Result<Vec<(f64, f64)>, PortError> {
    silence_native_logs();
    let loaded = Model::load(model)
        .map_err(|e| PortError(format!("could not load VAD model {}: {e}", model.display())))?;
    let mut session = loaded
        .vad_session()
        .map_err(|e| PortError(format!("could not open VAD session: {e}")))?;
    let options = vad_options_for(settings);
    let result = session
        .run(samples, &options)
        .map_err(|e| PortError(format!("could not run VAD: {e}")))?;
    vad_segments_to_seconds(&result.segments)
}
