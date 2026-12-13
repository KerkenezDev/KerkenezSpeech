use std::sync::mpsc as std_mpsc;
use std::thread::{self, JoinHandle};

use crossbeam_channel::Sender;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    DEVICE_STATE_ACTIVE, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eConsole,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ};
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE,
};

use crate::audio::resampler::StreamingResampler;
use crate::audio::{AudioDeviceItem, AudioEvent};
use crate::lazy_win;
use crate::win_util::{from_wide_ptr, to_wide};
use crate::{log_error, log_info, log_warn};

const WAVE_FORMAT_PCM_TAG: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const KSDATAFORMAT_SUBTYPE_PCM_GUID: windows::core::GUID =
    windows::core::GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID: windows::core::GUID =
    windows::core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SampleEncoding {
    Float32,
    Pcm16,
    Pcm24,
    Pcm32,
}

struct ComGuard;
impl ComGuard {
    fn init_mta() -> Result<Self, String> {
        lazy_win::co_initialize_ex(COINIT_MULTITHREADED.0 as u32)?;
        Ok(Self)
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        lazy_win::co_uninitialize();
    }
}

struct EventHandle(HANDLE);
unsafe impl Send for EventHandle {}
unsafe impl Sync for EventHandle {}
impl EventHandle {
    fn new_auto_reset() -> Result<Self, String> {
        let h = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|e| format!("CreateEventW failed: {e}"))?;
        Ok(Self(h))
    }

    fn new_manual_reset() -> Result<Self, String> {
        let h = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|e| format!("CreateEventW failed: {e}"))?;
        Ok(Self(h))
    }

    fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}
impl Drop for EventHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn device_id_and_name(dev: &IMMDevice) -> (String, String) {
    let id = unsafe {
        dev.GetId()
            .ok()
            .map(|pw| {
                let s = from_wide_ptr(pw.0);
                lazy_win::co_task_mem_free(pw.0 as *const _);
                s
            })
            .unwrap_or_default()
    };

    let name = unsafe {
        dev.OpenPropertyStore(STGM_READ)
            .ok()
            .and_then(|props| props.GetValue(&PKEY_Device_FriendlyName).ok())
            .and_then(|pv| {
                let s = lazy_win::prop_variant_to_string_alloc(&pv as *const _ as *const _).map(
                    |ptr| {
                        let text = from_wide_ptr(ptr);
                        lazy_win::co_task_mem_free(ptr as *const _);
                        text
                    },
                );
                let mut pv_mut = pv;
                lazy_win::prop_variant_clear(&mut pv_mut as *mut _ as *mut _);
                std::mem::forget(pv_mut);
                s
            })
            .unwrap_or_else(|| "Microphone".to_string())
    };

    (id, name)
}

pub fn enumerate_input_devices() -> Vec<AudioDeviceItem> {
    let mut result = vec![AudioDeviceItem {
        index: -1,
        id: String::new(),
        name: "Default System Microphone (WASAPI)".to_string(),
    }];

    let _com = match ComGuard::init_mta() {
        Ok(g) => g,
        Err(_) => return result,
    };

    unsafe {
        let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
            lazy_win::co_create_instance(&MMDeviceEnumerator, CLSCTX_ALL.0)
        else {
            return result;
        };

        let Ok(collection) = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else {
            return result;
        };

        let count = collection.GetCount().unwrap_or(0);
        for i in 0..count {
            if let Ok(dev) = collection.Item(i) {
                let (id, name) = device_id_and_name(&dev);
                result.push(AudioDeviceItem {
                    index: i as i32,
                    id,
                    name,
                });
            }
        }
    }

    result
}

pub struct WasapiCaptureHandle {
    stop_event: EventHandle,
    join_handle: Option<JoinHandle<()>>,
}

impl WasapiCaptureHandle {
    pub fn start(
        device_id: String,
        device_index: i32,
        audio_tx: Sender<AudioEvent>,
    ) -> Result<Self, String> {
        let stop_event = EventHandle::new_manual_reset()?;
        let stop_handle_raw = stop_event.0 .0 as usize;

        let (init_tx, init_rx) = std_mpsc::sync_channel::<Result<(), String>>(1);

        let join_handle = thread::Builder::new()
            .name("wasapi-capture".to_string())
            .spawn(move || {
                let stop_h = HANDLE(stop_handle_raw as *mut _);
                capture_thread(device_id, device_index, stop_h, audio_tx, init_tx);
            })
            .map_err(|e| format!("Failed to spawn WASAPI thread: {e}"))?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop_event,
                join_handle: Some(join_handle),
            }),
            Ok(Err(e)) => {
                stop_event.signal();
                let _ = join_handle.join();
                Err(e)
            }
            Err(_) => {
                stop_event.signal();
                let _ = join_handle.join();
                Err("WASAPI thread terminated before initialization completed".to_string())
            }
        }
    }

    pub fn stop(mut self) {
        self.stop_internal();
    }

    fn stop_internal(&mut self) {
        self.stop_event.signal();
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.join();
        }
    }
}

impl Drop for WasapiCaptureHandle {
    fn drop(&mut self) {
        self.stop_internal();
    }
}

fn capture_thread(
    device_id: String,
    device_index: i32,
    stop_event: HANDLE,
    audio_tx: Sender<AudioEvent>,
    init_tx: std_mpsc::SyncSender<Result<(), String>>,
) {
    let _com = match ComGuard::init_mta() {
        Ok(g) => g,
        Err(e) => {
            let _ = init_tx.send(Err(e));
            return;
        }
    };

    let setup_res = unsafe { init_wasapi_client(&device_id, device_index) };
    let (audio_client, capture_client, audio_event, sample_rate, channels, encoding, frame_bytes) =
        match setup_res {
            Ok(v) => v,
            Err(e) => {
                let _ = init_tx.send(Err(e));
                return;
            }
        };

    if let Err(e) = unsafe { audio_client.Start() } {
        let msg = format!("IAudioClient::Start failed: {e}");
        let _ = init_tx.send(Err(msg));
        return;
    }

    log_info!(
        "WASAPI capture started: {} Hz, {} ch, {:?}",
        sample_rate,
        channels,
        encoding
    );
    let _ = init_tx.send(Ok(()));

    let mut resampler = StreamingResampler::new(sample_rate, channels);
    let mut float_buf: Vec<f32> = Vec::with_capacity(4096);
    let mut out_16k: Vec<f32> = Vec::with_capacity(2048);
    let mut unexpected_err: Option<String> = None;

    let handles = [audio_event.0, stop_event];

    loop {
        let wait_rc = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if wait_rc == WAIT_OBJECT_0 {
            match drain_capture_packets(
                &capture_client,
                encoding,
                channels as usize,
                frame_bytes,
                &mut float_buf,
                &mut resampler,
                &mut out_16k,
                &audio_tx,
            ) {
                Ok(()) => {}
                Err(e) => {
                    log_error!("WASAPI capture packet error: {e}");
                    unexpected_err = Some(e);
                    break;
                }
            }
        } else {
            // stop_event signaled (WAIT_OBJECT_0 + 1) or wait failure
            break;
        }
    }

    unsafe {
        let _ = audio_client.Stop();
    }

    if let Some(err) = unexpected_err {
        let _ = audio_tx.send(AudioEvent::Stopped(Some(err)));
    } else {
        let _ = audio_tx.send(AudioEvent::Stopped(None));
    }
}

unsafe fn init_wasapi_client(
    device_id: &str,
    device_index: i32,
) -> Result<
    (
        IAudioClient,
        IAudioCaptureClient,
        EventHandle,
        u32,
        u16,
        SampleEncoding,
        usize,
    ),
    String,
> {
    let enumerator: IMMDeviceEnumerator =
        lazy_win::co_create_instance(&MMDeviceEnumerator, CLSCTX_ALL.0)?;

    let mut device: Option<IMMDevice> = None;

    if !device_id.trim().is_empty() {
        let wid = to_wide(device_id);
        if let Ok(d) = unsafe { enumerator.GetDevice(windows::core::PCWSTR(wid.as_ptr())) } {
            device = Some(d);
        } else {
            log_warn!("Configured audio device ID not found; falling back");
        }
    }

    if device.is_none() && device_index >= 0 {
        if let Ok(coll) = unsafe { enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) } {
            if let Ok(d) = unsafe { coll.Item(device_index as u32) } {
                device = Some(d);
            }
        }
    }

    let device = match device {
        Some(d) => d,
        None => unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
            .map_err(|e| format!("No default capture microphone available: {e}"))?,
    };

    let audio_client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|e| format!("Failed to activate microphone audio client: {e}"))?;

    let mix_fmt_ptr = unsafe { audio_client.GetMixFormat() }
        .map_err(|e| format!("GetMixFormat failed: {e}"))?;

    let parsed = unsafe { parse_wave_format(mix_fmt_ptr) };
    let (sample_rate, channels, encoding, frame_bytes) = match parsed {
        Ok(v) => v,
        Err(e) => {
            unsafe { lazy_win::co_task_mem_free(mix_fmt_ptr as *const _) };
            return Err(e);
        }
    };

    // 100 ms buffer in 100-ns units (1_000_000)
    let init_res = unsafe {
        audio_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            1_000_000,
            0,
            mix_fmt_ptr,
            None,
        )
    };
    unsafe { lazy_win::co_task_mem_free(mix_fmt_ptr as *const _) };
    init_res.map_err(|e| format!("IAudioClient::Initialize failed: {e}"))?;

    let audio_event = EventHandle::new_auto_reset()?;
    unsafe { audio_client.SetEventHandle(audio_event.0) }
        .map_err(|e| format!("IAudioClient::SetEventHandle failed: {e}"))?;

    let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }
        .map_err(|e| format!("GetService<IAudioCaptureClient> failed: {e}"))?;

    Ok((
        audio_client,
        capture_client,
        audio_event,
        sample_rate,
        channels,
        encoding,
        frame_bytes,
    ))
}

unsafe fn parse_wave_format(
    ptr: *const WAVEFORMATEX,
) -> Result<(u32, u16, SampleEncoding, usize), String> {
    if ptr.is_null() {
        return Err("GetMixFormat returned null".to_string());
    }
    let wf = unsafe { *ptr };
    let format_tag = wf.wFormatTag;
    let sample_rate = wf.nSamplesPerSec;
    let channels = wf.nChannels;
    let bits = wf.wBitsPerSample;
    let frame_bytes = wf.nBlockAlign as usize;

    let encoding = if format_tag == WAVE_FORMAT_IEEE_FLOAT && bits == 32 {
        SampleEncoding::Float32
    } else if format_tag == WAVE_FORMAT_PCM_TAG {
        match bits {
            16 => SampleEncoding::Pcm16,
            24 => SampleEncoding::Pcm24,
            32 => SampleEncoding::Pcm32,
            _ => return Err(format!("Unsupported PCM bit depth: {bits}")),
        }
    } else if format_tag == WAVE_FORMAT_EXTENSIBLE as u16 {
        let ext = unsafe { std::ptr::read_unaligned(ptr as *const WAVEFORMATEXTENSIBLE) };
        let sub = ext.SubFormat;
        if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID && bits == 32 {
            SampleEncoding::Float32
        } else if sub == KSDATAFORMAT_SUBTYPE_PCM_GUID {
            match bits {
                16 => SampleEncoding::Pcm16,
                24 => SampleEncoding::Pcm24,
                32 => SampleEncoding::Pcm32,
                _ => return Err(format!("Unsupported extensible PCM bit depth: {bits}")),
            }
        } else {
            return Err(format!("Unsupported WASAPI extensible SubFormat: {sub:?}"));
        }
    } else {
        return Err(format!(
            "Unsupported WASAPI format tag={format_tag} bits={bits}"
        ));
    };

    Ok((sample_rate, channels, encoding, frame_bytes))
}

#[allow(clippy::too_many_arguments)]
fn drain_capture_packets(
    capture_client: &IAudioCaptureClient,
    encoding: SampleEncoding,
    channels: usize,
    frame_bytes: usize,
    float_buf: &mut Vec<f32>,
    resampler: &mut StreamingResampler,
    out_16k: &mut Vec<f32>,
    audio_tx: &Sender<AudioEvent>,
) -> Result<(), String> {
    loop {
        let packet_len = unsafe { capture_client.GetNextPacketSize() }
            .map_err(|e| format!("GetNextPacketSize failed: {e}"))?;
        if packet_len == 0 {
            break;
        }

        let mut data_ptr: *mut u8 = std::ptr::null_mut();
        let mut frames_available: u32 = 0;
        let mut flags: u32 = 0;

        unsafe {
            capture_client
                .GetBuffer(&mut data_ptr, &mut frames_available, &mut flags, None, None)
                .map_err(|e| format!("GetBuffer failed: {e}"))?;
        }

        let sample_count = (frames_available as usize) * channels;
        float_buf.clear();

        if frames_available > 0 {
            if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
                float_buf.resize(sample_count, 0.0);
            } else {
                let byte_len = (frames_available as usize) * frame_bytes;
                let raw = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                decode_to_f32(raw, encoding, float_buf);
            }
        }

        let rel_res = unsafe { capture_client.ReleaseBuffer(frames_available) };
        rel_res.map_err(|e| format!("ReleaseBuffer failed: {e}"))?;

        if !float_buf.is_empty() {
            resampler.process_interleaved(float_buf, out_16k);
            if !out_16k.is_empty() {
                // Non-blocking send so capture thread never stalls if worker is slow
                if let Err(crossbeam_channel::TrySendError::Disconnected(_)) =
                    audio_tx.try_send(AudioEvent::Chunk(out_16k.clone()))
                {
                    return Err("Audio consumer disconnected".to_string());
                }
            }
        }
    }
    Ok(())
}

fn decode_to_f32(raw: &[u8], encoding: SampleEncoding, out: &mut Vec<f32>) {
    match encoding {
        SampleEncoding::Float32 => {
            out.reserve(raw.len() / 4);
            for c in raw.chunks_exact(4) {
                out.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
            }
        }
        SampleEncoding::Pcm16 => {
            out.reserve(raw.len() / 2);
            for c in raw.chunks_exact(2) {
                let v = i16::from_le_bytes([c[0], c[1]]);
                out.push((v as f32) / 32768.0);
            }
        }
        SampleEncoding::Pcm24 => {
            out.reserve(raw.len() / 3);
            for c in raw.chunks_exact(3) {
                let mut v = ((c[2] as i32) << 16) | ((c[1] as i32) << 8) | (c[0] as i32);
                if (v & 0x0080_0000) != 0 {
                    v |= !0x00FF_FFFF;
                }
                out.push((v as f32) / 8_388_608.0);
            }
        }
        SampleEncoding::Pcm32 => {
            out.reserve(raw.len() / 4);
            for c in raw.chunks_exact(4) {
                let v = i32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                out.push((v as f32) / 2_147_483_648.0);
            }
        }
    }
}
