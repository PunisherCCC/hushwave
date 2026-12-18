//! Shared-mode, event-driven `IAudioClient` initialisation common to
//! capture and render.

use super::com::Event;
use super::device::{open_device, Direction, MixFormat};
use super::{AudioError, Context};
use crate::dsp::convert::DeviceLayout;
use windows::core::Interface;
use windows::Win32::Media::Audio::{
    IAudioClient, IAudioClient3, IMMDevice, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
};
use windows::Win32::System::Com::CLSCTX_ALL;

/// An initialised (not yet started) shared-mode client.
pub(crate) struct SharedClient {
    pub client: IAudioClient,
    pub event: Event,
    pub layout: DeviceLayout,
    pub rate: u32,
    /// Size of the endpoint buffer in frames.
    pub buffer_frames: u32,
    /// Engine processing period in frames.
    pub period_frames: u32,
    /// True if a low-latency period (IAudioClient3) is in use.
    pub low_latency: bool,
    pub device_name: String,
    // Keep the format alive for the lifetime of the client.
    _format: MixFormat,
}

fn activate(dev: &IMMDevice) -> Result<IAudioClient, AudioError> {
    // SAFETY: COM activation on a valid device.
    unsafe { dev.Activate::<IAudioClient>(CLSCTX_ALL, None) }
        .ctx("IMMDevice::Activate(IAudioClient)")
}

/// Try the smallest shared-mode period the driver offers. Returns the
/// period in frames on success.
fn try_low_latency(client: &IAudioClient, format: &MixFormat) -> Option<u32> {
    let c3: IAudioClient3 = client.cast().ok()?;
    let (mut def, mut fund, mut min, mut max) = (0u32, 0u32, 0u32, 0u32);
    // SAFETY: valid format pointer and out-pointers.
    unsafe {
        c3.GetSharedModeEnginePeriod(format.as_ptr(), &mut def, &mut fund, &mut min, &mut max)
            .ok()?;
        if min == 0 || min >= def {
            return None;
        }
        c3.InitializeSharedAudioStream(
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            min,
            format.as_ptr(),
            None,
        )
        .ok()?;
    }
    Some(min)
}

impl SharedClient {
    pub fn open(
        dir: Direction,
        device_id: Option<&str>,
        want_low_latency: bool,
    ) -> Result<Self, AudioError> {
        let (dev, device_name) = open_device(dir, device_id)?;
        let mut client = activate(&dev)?;
        let mut format = MixFormat::of(&client)?;
        let layout = format.layout()?;
        let rate = format.sample_rate();
        if !(8_000..=768_000).contains(&rate) {
            return Err(AudioError::UnsupportedFormat(format!(
                "sample rate {rate} Hz"
            )));
        }

        let mut low = None;
        if want_low_latency {
            low = try_low_latency(&client, &format);
            if low.is_none() {
                // A failed attempt may leave the client half-initialised:
                // start over with a fresh one.
                client = activate(&dev)?;
                format = MixFormat::of(&client)?;
            }
        }
        let period_frames = match low {
            Some(p) => p,
            None => {
                // SAFETY: valid format pointer; 0 buffer duration lets the
                // engine choose the minimum for event-driven mode.
                unsafe {
                    client
                        .Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            0,
                            0,
                            format.as_ptr(),
                            None,
                        )
                        .ctx("IAudioClient::Initialize")?;
                }
                let mut default_period = 0i64;
                // SAFETY: valid out-pointer.
                unsafe { client.GetDevicePeriod(Some(&mut default_period), None) }
                    .ctx("IAudioClient::GetDevicePeriod")?;
                ((default_period as u64 * rate as u64) / 10_000_000).max(1) as u32
            }
        };

        let event = Event::new()?;
        // SAFETY: valid event handle. Struct fields drop in declaration
        // order, so `client` is released before `event` is closed.
        unsafe { client.SetEventHandle(event.handle()) }.ctx("IAudioClient::SetEventHandle")?;
        // SAFETY: initialised client.
        let buffer_frames = unsafe { client.GetBufferSize() }.ctx("IAudioClient::GetBufferSize")?;

        Ok(Self {
            client,
            event,
            layout,
            rate,
            buffer_frames,
            period_frames: period_frames.min(buffer_frames).max(1),
            low_latency: low.is_some(),
            device_name,
            _format: format,
        })
    }

    pub fn period_ms(&self) -> f32 {
        self.period_frames as f32 * 1000.0 / self.rate as f32
    }

    pub fn start(&self) -> Result<(), AudioError> {
        // SAFETY: initialised client.
        unsafe { self.client.Start() }.ctx("IAudioClient::Start")
    }

    pub fn stop(&self) {
        // SAFETY: initialised client; stopping a stopped stream is harmless.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
