//! WASAPI audio: device enumeration (used by the UI) and loopback + mic
//! capture mixed into a named pipe for FFmpeg (used by the recorder).
use serde::{Deserialize, Serialize};
use anyhow::Result;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDevice {
    pub id:   String,   // WASAPI endpoint ID
    pub name: String,
    pub kind: String,   // "input" | "output"
}

// ── Public API ────────────────────────────────────────────────────────────────

pub fn list_input_devices() -> Vec<AudioDevice> {
    #[cfg(windows)] { wasapi_enum(false, false).unwrap_or_default() }
    #[cfg(not(windows))] { vec![] }
}

pub fn list_output_devices() -> Vec<AudioDevice> {
    #[cfg(windows)] { wasapi_enum(true, false).unwrap_or_default() }
    #[cfg(not(windows))] { vec![] }
}

/// Every input and output endpoint that is active, unplugged or disabled
/// (not just the active ones): diagnostics scrubs all their names, so a
/// device that disconnected still never leaks.
pub fn list_all_devices() -> Vec<AudioDevice> {
    #[cfg(windows)]
    {
        let mut v = wasapi_enum(false, true).unwrap_or_default();
        v.extend(wasapi_enum(true, true).unwrap_or_default());
        v
    }
    #[cfg(not(windows))] { vec![] }
}

// ── Windows WASAPI enumeration ────────────────────────────────────────────────

#[cfg(windows)]
fn wasapi_enum(render: bool, any_state: bool) -> Result<Vec<AudioDevice>> {
    use windows::{
        core::{BSTR, PWSTR},
        Win32::{
            Media::Audio::{
                IMMDeviceEnumerator, MMDeviceEnumerator,
                eCapture, eRender, DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_DISABLED, DEVICE_STATE_UNPLUGGED,
            },
            Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
            System::Com::{
                CoInitializeEx, CoCreateInstance,
                CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
            },
            UI::Shell::PropertiesSystem::IPropertyStore,
        },
    };

    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() && hr.0 != RPC_E_CHANGED_MODE { hr.ok()?; }
    // Balanced: only an init that succeeded (S_OK / S_FALSE) is undone. After
    // RPC_E_CHANGED_MODE the thread keeps its other apartment (for example the UI
    // thread's STA), which this call must not tear down.
    let _com = should_uninit(hr.0).then_some(ComUninitGuard);

    let flow = if render { eRender } else { eCapture };
    let enumerator: IMMDeviceEnumerator = unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?
    };
    let collection = unsafe {
        let mask = if any_state {
            DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0 | DEVICE_STATE_DISABLED.0)
        } else {
            DEVICE_STATE_ACTIVE
        };
        enumerator.EnumAudioEndpoints(flow, mask)?
    };
    let count = unsafe { collection.GetCount()? };
    let mut out = Vec::with_capacity(count as usize);

    for i in 0..count {
        let Ok(device) = (unsafe { collection.Item(i) }) else { continue };

        // Endpoint ID
        let id_pwstr: PWSTR = match unsafe { device.GetId() } {
            Ok(p) => p, Err(_) => continue,
        };
        let id = unsafe { id_pwstr.to_string().unwrap_or_default() };
        unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(id_pwstr.as_ptr() as _)) };

        // Friendly name via IPropertyStore
        let name = unsafe {
            device.OpenPropertyStore(STGM_READ)
                .ok()
                .and_then(|store: IPropertyStore| {
                    store.GetValue(&PKEY_Device_FriendlyName).ok()
                        .and_then(|pv| BSTR::try_from(&pv).ok())
                        .map(|b| b.to_string())
                })
                .unwrap_or_else(|| "Unknown".into())
        };

        out.push(AudioDevice {
            id,
            name,
            kind: if render { "output".into() } else { "input".into() },
        });
    }

    Ok(out)
}

/// `CoInitializeEx`'s `RPC_E_CHANGED_MODE`: the thread is already in another apartment.
#[cfg_attr(not(windows), allow(dead_code))]
const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;

/// Must a `CoInitializeEx` that returned `hr` be balanced by `CoUninitialize`?
/// Only S_OK (0) and S_FALSE (1); never after a failure such as `RPC_E_CHANGED_MODE`.
#[cfg_attr(not(windows), allow(dead_code))]
fn should_uninit(hr: i32) -> bool {
    hr == 0 || hr == 1
}

#[cfg(windows)]
struct ComUninitGuard;
#[cfg(windows)]
impl Drop for ComUninitGuard {
    fn drop(&mut self) { unsafe { windows::Win32::System::Com::CoUninitialize(); } }
}

// ── Capture (recorder process) ───────────────────────────────────────────────
/// WASAPI audio capture for the standalone recorder binary.
///
/// Captures BOTH system audio loopback and microphone entirely in Rust/WASAPI.
/// NO dshow. NO DirectX Audio Session from FFmpeg.
///
/// Both streams are mixed in Rust and written as f32le PCM (48000Hz, 2ch)
/// to the named pipe that FFmpeg reads as its single audio input.

/// Fixed output format for the named pipe.
/// We always request/convert to this regardless of device native format.
const PIPE_SAMPLE_RATE: u32 = 48000;
const PIPE_CHANNELS:    u16 = 2;

#[derive(Debug, Clone)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels:    u16,
}

#[cfg(windows)]
pub struct SysAudioCapture {
    stop:    std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread:  Option<std::thread::JoinHandle<()>>,
    pub format: AudioFormat,
}

#[cfg(windows)]
impl SysAudioCapture {
    /// Returns Ok(Some(capture)) if audio started successfully, Ok(None) if the audio
    /// devices failed to open (caller should then build an audio-free FFmpeg command).
    pub fn start_with_pipe(sys_device_id: Option<String>, mic_device_id: Option<String>, pipe_name: String) -> Result<Option<Self>> {
        use std::sync::{Arc, Mutex, atomic::AtomicBool};

        let stop   = Arc::new(AtomicBool::new(false));
        let stop2  = Arc::clone(&stop);

        // None = not ready yet, Some(Ok(fmt)) = pipe ready, Some(Err(msg)) = failed
        let ready: Arc<Mutex<Option<Result<AudioFormat, String>>>> = Arc::new(Mutex::new(None));
        let ready2 = Arc::clone(&ready);

        let thread = std::thread::Builder::new()
            .name("sys-audio".into())
            .spawn(move || {
                match capture_loop(sys_device_id.as_deref(), mic_device_id.as_deref(), &pipe_name, &stop2, &ready2) {
                    Ok(()) => {}
                    Err(e) => {
                        tracing::warn!("audio capture failed: {e}");
                        // Signal failure so the caller can disable audio in FFmpeg
                        let mut g = ready2.lock().unwrap();
                        if g.is_none() {
                            *g = Some(Err(e.to_string()));
                        }
                    }
                }
            })?;

        let t0 = std::time::Instant::now();
        let result = loop {
            {
                let g = ready.lock().unwrap();
                if let Some(ref r) = *g { break r.clone(); }
            }
            if t0.elapsed().as_secs() >= 5 {
                break Err("Audio pipe timed out".to_string());
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };

        match result {
            Ok(format) => Ok(Some(SysAudioCapture { stop, thread: Some(thread), format })),
            Err(e) => {
                // Audio failed — stop the thread and tell the caller so they can
                // build an audio-free FFmpeg command rather than pointing at a
                // pipe that doesn't exist.
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                drop(thread); // don't join — it may be blocked on device open
                tracing::warn!("audio disabled: {e}");
                Ok(None)
            }
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() { let _ = t.join(); }
    }
}

/// Build an explicit IEEE float32 WAVEFORMATEX at our target rate/channels.
/// This avoids all ambiguity about what GetMixFormat returns.
#[cfg(windows)]
unsafe fn make_float_format(rate: u32, channels: u16) -> windows::Win32::Media::Audio::WAVEFORMATEX {
    windows::Win32::Media::Audio::WAVEFORMATEX {
        wFormatTag:      3,   // WAVE_FORMAT_IEEE_FLOAT
        nChannels:       channels,
        nSamplesPerSec:  rate,
        wBitsPerSample:  32,
        nBlockAlign:     channels * 4,
        nAvgBytesPerSec: rate * channels as u32 * 4,
        cbSize:          0,
    }
}

/// Open a WASAPI capture or loopback client.
/// Always initialises with our fixed float32 format (48000 Hz, 2ch).
/// WASAPI will resample/convert from the device's native format.
/// Returns (IAudioClient, IAudioCaptureClient, event_handle).
#[cfg(windows)]
unsafe fn open_wasapi(
    enumerator:  &windows::Win32::Media::Audio::IMMDeviceEnumerator,
    device_id:   &str,
    is_loopback: bool,
) -> Result<(
    windows::Win32::Media::Audio::IAudioClient,
    windows::Win32::Media::Audio::IAudioCaptureClient,
    windows::Win32::Foundation::HANDLE,
)> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::{
        Media::Audio::{
            IAudioClient, IAudioCaptureClient,
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        },
        System::{Com::CLSCTX_ALL, Threading::CreateEventW},
    };

    let wide: Vec<u16> = OsStr::new(device_id).encode_wide().chain([0]).collect();
    let device = enumerator.GetDevice(windows::core::PCWSTR(wide.as_ptr()))?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

    // Request our fixed float32 format.
    // AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM + SRC_DEFAULT_QUALITY tells WASAPI
    // to resample/convert from the device's native format to ours automatically.
    let fmt = make_float_format(PIPE_SAMPLE_RATE, PIPE_CHANNELS);

    let mut flags =
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK |
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM |
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

    if is_loopback {
        flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }

    client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        flags,
        10_000_000, // 1-second buffer
        0,
        &fmt,
        None,
    )?;

    let event = CreateEventW(None, false, false, None)?;
    client.SetEventHandle(event)?;
    let capture: IAudioCaptureClient = client.GetService()?;

    Ok((client, capture, event))
}

/// Drain all available frames from a WASAPI capture client into a f32 buffer.
/// Since we always use float32 format, no conversion needed.
#[cfg(windows)]
unsafe fn drain_wasapi(
    capture: &windows::Win32::Media::Audio::IAudioCaptureClient,
    out:     &mut Vec<f32>,
) -> bool {
    out.clear();
    loop {
        let _frames = match capture.GetNextPacketSize() {
            Ok(0)  => break,
            Ok(n)  => n,
            Err(_) => return false,
        };
        let mut ptr    = std::ptr::null_mut();
        let mut frames = 0u32;
        let mut flags  = 0u32;
        if capture.GetBuffer(&mut ptr, &mut frames, &mut flags, None, None).is_err() {
            return false;
        }
        if frames > 0 && !ptr.is_null() {
            // Data is always float32 (we requested that format explicitly)
            let n = frames as usize * PIPE_CHANNELS as usize;
            out.extend_from_slice(std::slice::from_raw_parts(ptr as *const f32, n));
        }
        capture.ReleaseBuffer(frames).ok();
    }
    true
}

#[cfg(windows)]
fn capture_loop(
    sys_device_id: Option<&str>,
    mic_device_id: Option<&str>,
    pipe_name_str: &str,
    stop:  &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ready: &std::sync::Arc<std::sync::Mutex<Option<Result<AudioFormat, String>>>>,
) -> Result<()> {
    use std::sync::atomic::Ordering;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::{
        Foundation::CloseHandle,
        Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator},
        System::{
            Com::{CoInitializeEx, CoCreateInstance, CLSCTX_ALL, COINIT_MULTITHREADED},
            Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT},
            Threading::WaitForSingleObject,
        },
        Storage::FileSystem::{WriteFile, FILE_FLAGS_AND_ATTRIBUTES},
    };

    unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED).ok(); }

    let enumerator: IMMDeviceEnumerator = unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?
    };

    // Open requested devices
    let sys = sys_device_id.and_then(|id| unsafe { open_wasapi(&enumerator, id, true)  }.ok());
    let mic = mic_device_id.and_then(|id| unsafe { open_wasapi(&enumerator, id, false) }.ok());

    if sys.is_none() && mic.is_none() {
        return Err(anyhow::anyhow!("No audio devices available"));
    }

    // The primary timing event — prefer sys audio; fall back to mic
    let primary_event = sys.as_ref().map(|(_, _, ev)| *ev)
        .or_else(|| mic.as_ref().map(|(_, _, ev)| *ev))
        .unwrap();

    // Create named pipe (name is passed in so recording and replay can use separate pipes)
    let pipe_name: Vec<u16> = OsStr::new(pipe_name_str)
        .encode_wide().chain([0]).collect();
    let pipe = unsafe {
        let h = CreateNamedPipeW(
            windows::core::PCWSTR(pipe_name.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(2), // PIPE_ACCESS_OUTBOUND
            PIPE_TYPE_BYTE | PIPE_WAIT,
            1, 1 << 20, 65536, 0, None,
        );
        if h == windows::Win32::Foundation::INVALID_HANDLE_VALUE {
            return Err(anyhow::anyhow!("CreateNamedPipeW failed"));
        }
        h
    };

    // Signal ready — pipe exists, FFmpeg can now open it as a client
    *ready.lock().unwrap() = Some(Ok(AudioFormat {
        sample_rate: PIPE_SAMPLE_RATE,
        channels:    PIPE_CHANNELS,
    }));

    // Start WASAPI clients BEFORE connecting the pipe so the kernel buffer
    // begins filling immediately. This avoids a silent gap at the start.
    if let Some((ref sc, _, _)) = sys { unsafe { sc.Start().ok(); } }
    if let Some((ref mc, _, _)) = mic { unsafe { mc.Start().ok(); } }

    // Block until FFmpeg opens the pipe as a client.
    unsafe { windows::Win32::System::Pipes::ConnectNamedPipe(pipe, None).ok(); }

    // Pre-roll discard: drain and discard the first 50ms of WASAPI data that
    // accumulated in the kernel buffer while FFmpeg was starting up.
    // This burst is what causes the choppy/accelerated audio at the start of
    // recordings — it arrives all at once faster than real-time.
    {
        let discard_until = std::time::Instant::now() + std::time::Duration::from_millis(50);
        let mut discard_buf: Vec<f32> = Vec::new();
        while std::time::Instant::now() < discard_until {
            if let Some((_, ref sc, _)) = sys { unsafe { drain_wasapi(sc, &mut discard_buf) }; }
            if let Some((_, ref mc, _)) = mic { unsafe { drain_wasapi(mc, &mut discard_buf) }; }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    let mut sys_buf:   Vec<f32> = Vec::new();
    let mut mic_buf:   Vec<f32> = Vec::new();
    // mic_window: sliding buffer that accumulates mic samples between sys wake-ups.
    // Sys audio is the timing master — output is always clocked to sys_buf.len().
    // Mic excess is kept here and consumed first next cycle; mic shortfall is zero-padded.
    let mut mic_window: Vec<f32> = Vec::new();
    let mut mixed:     Vec<f32> = Vec::new();

    'outer: while !stop.load(Ordering::Relaxed) {
        use windows::Win32::Foundation::WAIT_EVENT;
        const WAIT_TIMEOUT: WAIT_EVENT = WAIT_EVENT(0x00000102);

        let wait = unsafe { WaitForSingleObject(primary_event, 100) };
        if wait == WAIT_TIMEOUT { continue; }

        // Drain whatever is available this cycle
        if let Some((_, ref sc, _)) = sys {
            if !unsafe { drain_wasapi(sc, &mut sys_buf) } { break 'outer; }
        }
        if let Some((_, ref mc, _)) = mic {
            unsafe { drain_wasapi(mc, &mut mic_buf) };
            mic_window.extend_from_slice(&mic_buf);
        }

        // Mix or pass through
        let out_slice: &[f32] = match (!sys_buf.is_empty(), !mic_window.is_empty()) {
            (true, true) => {
                // Output exactly as many samples as sys produced this cycle.
                // mic_window supplies the mic signal; any excess carries to next cycle.
                let out_len = sys_buf.len();
                mixed.resize(out_len, 0.0f32);
                for i in 0..out_len {
                    let s = sys_buf[i];
                    let m = mic_window.get(i).copied().unwrap_or(0.0);
                    mixed[i] = (s + m).clamp(-1.0, 1.0);
                }
                // Keep only the excess mic samples for next cycle
                if mic_window.len() > out_len {
                    mic_window.drain(..out_len);
                } else {
                    mic_window.clear();
                }
                &mixed
            }
            (true, false)  => &sys_buf,
            (false, true)  => {
                // Mic only — no sys clock, pass mic_window straight through
                let len = mic_window.len();
                mixed.resize(len, 0.0f32);
                mixed.copy_from_slice(&mic_window);
                mic_window.clear();
                &mixed
            }
            (false, false) => continue,
        };

        let bytes = unsafe {
            std::slice::from_raw_parts(out_slice.as_ptr() as *const u8, out_slice.len() * 4)
        };
        let mut written = 0u32;
        if unsafe { WriteFile(pipe, Some(bytes), Some(&mut written), None) }.is_err() {
            break 'outer;
        }
    }

    // Clean up
    if let Some((ref sc, _, ev)) = sys { unsafe { sc.Stop().ok(); CloseHandle(ev).ok(); } }
    if let Some((ref mc, _, ev)) = mic { unsafe { mc.Stop().ok(); CloseHandle(ev).ok(); } }
    unsafe { CloseHandle(pipe).ok(); }
    Ok(())
}

#[cfg(not(windows))]
pub struct SysAudioCapture;
#[cfg(not(windows))]
impl SysAudioCapture {
    pub fn start(_: Option<String>, _: Option<String>) -> Result<Self> { Ok(SysAudioCapture) }
    pub fn stop(&mut self) {}
}

#[cfg(test)]
mod com_tests {
    use super::*;

    #[test]
    fn uninit_only_after_a_successful_init() {
        assert!(should_uninit(0), "S_OK");
        assert!(should_uninit(1), "S_FALSE: already initialized in this mode, still counted");
        assert!(!should_uninit(RPC_E_CHANGED_MODE), "the thread kept its other mode: nothing to undo");
        assert!(!should_uninit(0x8007_000Eu32 as i32), "E_OUTOFMEMORY");
    }
}
