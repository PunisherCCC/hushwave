//! Event-driven WASAPI capture stream.

use super::device::Direction;
use super::stream::SharedClient;
use super::{AudioError, Context};
use crate::dsp::convert::DeviceLayout;
use windows::Win32::Media::Audio::{
    IAudioCaptureClient, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
};

/// One packet handed to the caller by [`CaptureStream::drain`].
pub struct Packet<'a> {
    /// Raw interleaved device data, or `None` if the OS marked it silent.
    pub data: Option<&'a [u8]>,
    pub frames: usize,
    /// The OS dropped audio before this packet (glitch).
    pub discontinuity: bool,
    /// Capture time of the packet's first frame, in 100 ns units of the
    /// performance counter (0 if the driver does not report it).
    pub qpc_100ns: u64,
}

/// A started or stopped capture stream.
pub struct CaptureStream {
    capture: IAudioCaptureClient,
    shared: SharedClient,
}

impl CaptureStream {
    /// Open a microphone (default if `device_id` is `None`).
    pub fn open(device_id: Option<&str>, low_latency: bool) -> Result<Self, AudioError> {
        let shared = SharedClient::open(Direction::Capture, device_id, low_latency)?;
        // SAFETY: initialised client.
        let capture = unsafe { shared.client.GetService::<IAudioCaptureClient>() }
            .ctx("IAudioClient::GetService(IAudioCaptureClient)")?;
        Ok(Self { capture, shared })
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

    /// Wait up to `ms` for the next period. Returns true if signalled.
    #[inline]
    pub fn wait(&self, ms: u32) -> bool {
        self.shared.event.wait(ms)
    }

    /// Hand every queued packet to `on_packet`. Real-time safe.
    pub fn drain(&self, mut on_packet: impl FnMut(Packet<'_>)) -> windows::core::Result<()> {
        let frame_bytes = self.shared.layout.frame_bytes();
        loop {
            // SAFETY: COM calls on an initialised, started capture client.
            // The buffer is valid between GetBuffer and ReleaseBuffer.
            unsafe {
                let next = self.capture.GetNextPacketSize()?;
                if next == 0 {
                    return Ok(());
                }
                let mut data: *mut u8 = core::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                let mut qpc = 0u64;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let disc = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
                let slice = if silent || data.is_null() || frames == 0 {
                    None
                } else {
                    Some(core::slice::from_raw_parts(
                        data as *const u8,
                        frames as usize * frame_bytes,
                    ))
                };
                on_packet(Packet {
                    data: slice,
                    frames: frames as usize,
                    discontinuity: disc,
                    qpc_100ns: qpc,
                });
                self.capture.ReleaseBuffer(frames)?;
            }
        }
    }
}

impl Drop for CaptureStream {
    fn drop(&mut self) {
        self.shared.stop();
    }
}
