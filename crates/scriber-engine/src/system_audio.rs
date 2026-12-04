//! System audio for a meeting: what the Mac plays through its default
//! output device, read through cpal's Core Audio loopback (a process tap on
//! that device and a private aggregate device, macOS 14.6 or later). macOS
//! asks once for the "System Audio Recording" permission
//! (`NSAudioCaptureUsageDescription` in the app's Info.plist); while it is
//! denied the tap delivers silence. Each block goes through the core's
//! [`Tap`] and [`feeder`], so the silence split and the level meter behave as
//! they do for the microphone. Excluded from coverage and mutation testing:
//! it needs a Mac's audio server, which the gate never has; the engine's
//! tests inject a fake [`Recorder`] instead.

use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use scriber_core::level::{Tap, feeder};
use scriber_core::model::InputDevices;
use scriber_core::ports::{Captured, PortError, Recorder, fail};
use scriber_core::sync::lock;

/// The name the system audio source answers with.
pub const SYSTEM_AUDIO: &str = "System audio";

/// The Mac's system audio as a [`Recorder`]: `start` opens the loopback of
/// the default output device, `stop` closes it. Every block is metered and
/// the level handed to the sink given to [`SystemAudio::new`], on the audio
/// thread.
pub struct SystemAudio {
    level: Arc<dyn Fn(f64) + Send + Sync>,
    capture: Mutex<Option<(cpal::Stream, Arc<Mutex<Tap>>)>>,
    split: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl SystemAudio {
    /// A source that reports its level to `level`. Opens nothing: only
    /// [`Recorder::start`] does.
    #[must_use]
    pub fn new(level: Arc<dyn Fn(f64) + Send + Sync>) -> Self {
        Self {
            level,
            capture: Mutex::default(),
            split: Mutex::default(),
        }
    }
}

impl Recorder for SystemAudio {
    /// Ignores `device`: it is always the default output device. An output
    /// device that is also an input (some USB headsets) is refused, because
    /// cpal would then record its microphone instead of what it plays.
    fn start(&self, _device: &str, split_ms: u64) -> Result<String, PortError> {
        let output = cpal::default_host()
            .default_output_device()
            .ok_or(fail("there is no output device"))?;
        let name = output.description().map_or_else(
            |_| "the output device".to_string(),
            |d| d.name().to_string(),
        );
        if output
            .supported_input_configs()
            .is_ok_and(|mut configs| configs.next().is_some())
        {
            return Err(fail(format!(
                "{name} is also a microphone, so Scriber cannot hear other apps through it"
            )));
        }
        let config = output.default_output_config().map_err(fail)?;
        let (channels, rate) = (config.channels(), config.sample_rate());
        let tap = Arc::new(Mutex::new(Tap::new(channels, rate, split_ms)));
        let level = Arc::clone(&self.level);
        let notify = lock(&self.split).clone();
        let split = move || {
            if let Some(notify) = &notify {
                notify();
            }
        };
        let deliver = feeder(Arc::clone(&tap), move |l| level(l), split);
        // Building an input stream on an output device is cpal's loopback.
        let stream = output.build_input_stream(config.into(), deliver, |_| {}, None);
        let stream = stream.map_err(fail)?;
        stream.play().map_err(fail)?;
        *lock(&self.capture) = Some((stream, tap));
        Ok(SYSTEM_AUDIO.to_string())
    }

    fn inputs(&self) -> Result<InputDevices, PortError> {
        Ok(InputDevices::new(Some(SYSTEM_AUDIO.to_string()), []))
    }

    fn stop(&self) -> Result<Captured, PortError> {
        let (stream, tap) = lock(&self.capture).take().ok_or(fail("not recording"))?;
        drop(stream);
        Ok(lock(&tap).take())
    }

    fn take_closed(&self) -> Vec<Captured> {
        lock(&self.capture)
            .as_ref()
            .map(|(_, tap)| lock(tap).take_closed())
            .unwrap_or_default()
    }

    fn on_split(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.split) = Some(notify);
    }
}
