//! Event-driven WASAPI render stream.

use super::device::Direction;
use super::stream::SharedClient;
use super::{AudioError, Context};
use crate::dsp::convert::DeviceLayout;
use windows::Win32::Media::Audio::{IAudioRenderClient, AUDCLNT_BUFFERFLAGS_SILENT};

/// A started or stopped render stream.
pub struct RenderStream {
    render: IAudioRenderClient,
    shared: SharedClient,
}

impl RenderStream {
    /// Open an output device (default if `device_id` is `None`).
    pub fn open(device_id: Option<&str>, low_latency: bool) -> Result<Self, AudioError> {
        let shared = SharedClient::open(Direction::Render, device_id, low_latency)?;
        // SAFETY: initialised client.
        let render = unsafe { shared.client.GetService::<IAudioRenderClient>() }
            .ctx("IAudioClient::GetService(IAudioRenderClient)")?;
        Ok(Self { render, shared })
    }

    pub fn layout(&self) -> DeviceLayout {
        self.shared.layout
    }
    pub fn sample_rate(&self) -> u32 {
        self.shared.rate
    }
    pub fn buffer_frames(&self) -> u32 {
        self.shared.buffer_frames
    }
    pub fn period_frames(&self) -> u32 {
        self.shared.period_frames
    }
    pub fn period_ms(&self) -> f32 {
        self.shared.period_ms()
    }
    pub fn low_latency(&self) -> bool {
        self.shared.low_latency
    }
    pub fn device_name(&self) -> &str {
        &self.shared.device_name
    }

    pub fn start(&self) -> Result<(), AudioError> {
        self.shared.start()
    }

    pub fn stop(&self) {
        self.shared.stop()
    }

    #[inline]
    pub fn wait(&self, ms: u32) -> bool {
        self.shared.event.wait(ms)
    }

    /// Frames queued in the device buffer that have not been played yet.
    #[inline]
    pub fn padding(&self) -> windows::core::Result<u32> {
        // SAFETY: initialised client.
        unsafe { self.shared.client.GetCurrentPadding() }
    }

    /// Queue `frames` frames, letting `fill` write the interleaved bytes.
    #[inline]
    pub fn write(&self, frames: u32, fill: impl FnOnce(&mut [u8])) -> windows::core::Result<()> {
        if frames == 0 {
            return Ok(());
        }
        let bytes = frames as usize * self.shared.layout.frame_bytes();
        // SAFETY: GetBuffer returns a writable region of exactly `frames`
        // frames that stays valid until ReleaseBuffer.
        unsafe {
            let p = self.render.GetBuffer(frames)?;
            let slice = core::slice::from_raw_parts_mut(p, bytes);
            fill(slice);
            self.render.ReleaseBuffer(frames, 0)
        }
    }

    /// Queue `frames` frames of silence.
    #[inline]
    pub fn write_silence(&self, frames: u32) -> windows::core::Result<()> {
        if frames == 0 {
            return Ok(());
        }
        // SAFETY: as in `write`; the SILENT flag tells the engine to ignore
        // the buffer contents.
        unsafe {
            self.render.GetBuffer(frames)?;
            self.render
                .ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
        }
    }
}

impl Drop for RenderStream {
    fn drop(&mut self) {
        self.shared.stop();
    }
}
