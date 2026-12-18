//! Audio endpoint enumeration and stream format handling.

use super::{AudioError, Context};
use crate::dsp::convert::{DeviceLayout, SampleFormat};
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, EDataFlow, IAudioClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};

const WAVE_FORMAT_PCM: u16 = 1;

/// Capture (microphone) or render (speakers / headphones).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Capture,
    Render,
}

impl Direction {
    fn flow(self) -> EDataFlow {
        match self {
            Direction::Capture => eCapture,
            Direction::Render => eRender,
        }
    }
}

/// An active audio endpoint.
#[derive(Clone, Debug)]
pub struct DeviceInfo {
    /// Stable endpoint ID (survives reboots and re-plugging).
    pub id: String,
    /// Friendly name shown in Windows Sound settings.
    pub name: String,
    /// True for the current default device of the console role.
    pub is_default: bool,
}

pub(crate) fn enumerator() -> Result<IMMDeviceEnumerator, AudioError> {
    // SAFETY: standard COM activation; COM is initialised by the caller.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .ctx("create device enumerator")
}

fn take_pwstr(p: PWSTR) -> String {
    // SAFETY: `p` was allocated by COM (CoTaskMemAlloc) and is a valid,
    // null-terminated string; we free it exactly once.
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

pub(crate) fn device_id(dev: &IMMDevice) -> Result<String, AudioError> {
    // SAFETY: COM call on a valid interface.
    let p = unsafe { dev.GetId() }.ctx("IMMDevice::GetId")?;
    Ok(take_pwstr(p))
}

pub(crate) fn friendly_name(dev: &IMMDevice) -> String {
    // SAFETY: COM calls on valid interfaces; the PROPVARIANT owns its data.
    unsafe {
        let Ok(store) = dev.OpenPropertyStore(STGM_READ) else {
            return "Unknown device".into();
        };
        match store.GetValue(&PKEY_Device_FriendlyName) {
            Ok(v) => {
                let s = v.to_string();
                if s.is_empty() {
                    "Unknown device".into()
                } else {
                    s
                }
            }
            Err(_) => "Unknown device".into(),
        }
    }
}

/// List active endpoints for `dir`.
pub fn list_devices(dir: Direction) -> Result<Vec<DeviceInfo>, AudioError> {
    let en = enumerator()?;
    // SAFETY: COM calls on valid interfaces.
    unsafe {
        let default_id = en
            .GetDefaultAudioEndpoint(dir.flow(), eConsole)
            .ok()
            .and_then(|d| device_id(&d).ok());
        let coll = en
            .EnumAudioEndpoints(dir.flow(), DEVICE_STATE_ACTIVE)
            .ctx("EnumAudioEndpoints")?;
        let count = coll.GetCount().ctx("IMMDeviceCollection::GetCount")?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(dev) = coll.Item(i) else { continue };
            let Ok(id) = device_id(&dev) else { continue };
            let name = friendly_name(&dev);
            let is_default = default_id.as_deref() == Some(id.as_str());
            out.push(DeviceInfo {
                id,
                name,
                is_default,
            });
        }
        Ok(out)
    }
}

/// Open an endpoint by ID, or the default one when `id` is `None`.
pub(crate) fn open_device(
    dir: Direction,
    id: Option<&str>,
) -> Result<(IMMDevice, String), AudioError> {
    let en = enumerator()?;
    // SAFETY: COM calls on valid interfaces.
    let dev = unsafe {
        match id {
            Some(id) => en.GetDevice(&HSTRING::from(id)).map_err(|_| {
                AudioError::NoDevice(
                    "The selected audio device is not available. Reconnect it or pick another."
                        .into(),
                )
            })?,
            None => en
                .GetDefaultAudioEndpoint(dir.flow(), eConsole)
                .map_err(|_| {
                    AudioError::NoDevice(match dir {
                        Direction::Capture => {
                            "No microphone found. Connect one and try again.".into()
                        }
                        Direction::Render => {
                            "No playback device found. Connect headphones and try again.".into()
                        }
                    })
                })?,
        }
    };
    let name = friendly_name(&dev);
    Ok((dev, name))
}

/// Shared-mode mix format of a client, owned and freed on drop.
pub(crate) struct MixFormat {
    ptr: *mut WAVEFORMATEX,
}

impl MixFormat {
    pub fn of(client: &IAudioClient) -> Result<Self, AudioError> {
        // SAFETY: COM call on a valid interface; result freed in Drop.
        let ptr = unsafe { client.GetMixFormat() }.ctx("IAudioClient::GetMixFormat")?;
        if ptr.is_null() {
            return Err(AudioError::UnsupportedFormat(
                "device returned no mix format".into(),
            ));
        }
        Ok(Self { ptr })
    }

    pub fn as_ptr(&self) -> *const WAVEFORMATEX {
        self.ptr
    }

    pub fn sample_rate(&self) -> u32 {
        // SAFETY: valid pointer for our lifetime; WAVEFORMATEX is packed so
        // read unaligned.
        unsafe { core::ptr::addr_of!((*self.ptr).nSamplesPerSec).read_unaligned() }
    }

    /// Decode the format into our sample layout.
    pub fn layout(&self) -> Result<DeviceLayout, AudioError> {
        // SAFETY: valid pointer; all reads are unaligned-safe. The
        // extensible fields are read only when the tag and cbSize say the
        // structure is a WAVEFORMATEXTENSIBLE.
        unsafe {
            let p = self.ptr;
            let tag = core::ptr::addr_of!((*p).wFormatTag).read_unaligned();
            let channels = core::ptr::addr_of!((*p).nChannels).read_unaligned() as usize;
            let bits = core::ptr::addr_of!((*p).wBitsPerSample).read_unaligned();
            let cb = core::ptr::addr_of!((*p).cbSize).read_unaligned();
            if channels == 0 {
                return Err(AudioError::UnsupportedFormat("zero channels".into()));
            }
            let (is_float, is_pcm, valid_bits) = if tag as u32 == WAVE_FORMAT_EXTENSIBLE && cb >= 22
            {
                let ext = p as *const WAVEFORMATEXTENSIBLE;
                let sub = core::ptr::addr_of!((*ext).SubFormat).read_unaligned();
                let valid = core::ptr::addr_of!((*ext).Samples)
                    .read_unaligned()
                    .wValidBitsPerSample;
                (
                    sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
                    sub == KSDATAFORMAT_SUBTYPE_PCM,
                    if valid == 0 { bits } else { valid },
                )
            } else {
                (
                    tag as u32 == WAVE_FORMAT_IEEE_FLOAT,
                    tag == WAVE_FORMAT_PCM,
                    bits,
                )
            };
            let format = match (is_float, is_pcm, bits) {
                (true, _, 32) => SampleFormat::F32,
                (_, true, 16) => SampleFormat::I16,
                (_, true, 24) => SampleFormat::I24,
                (_, true, 32) => SampleFormat::I32,
                _ => {
                    return Err(AudioError::UnsupportedFormat(format!(
                        "tag {tag:#x}, {bits} bits ({valid_bits} valid), float={is_float}"
                    )))
                }
            };
            Ok(DeviceLayout { format, channels })
        }
    }
}

impl Drop for MixFormat {
    fn drop(&mut self) {
        // SAFETY: allocated by GetMixFormat with CoTaskMemAlloc.
        unsafe { CoTaskMemFree(Some(self.ptr as *const _)) };
    }
}
