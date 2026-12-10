//! System information for reports: OS build, CPU, RAM, GPUs (DXGI) with
//! driver versions, displays with refresh rate and DPI scale, and the
//! hybrid-GPU flag. The hardware part is cached for [`CACHE_FOR`]; encoder and
//! capture source are filled in from the caller's current state on every call.
use std::sync::Mutex;
use std::time::{Duration, Instant};

use cliplite_diag::{DisplayInfo, GpuInfo, GpuVendor, SystemInfo};

/// How long a hardware probe is reused.
pub const CACHE_FOR: Duration = Duration::from_secs(10 * 60);

/// GPU vendor from its PCI vendor id.
pub fn vendor_from_pci_id(id: u32) -> GpuVendor {
    match id {
        0x10DE => GpuVendor::Nvidia,
        0x1002 => GpuVendor::Amd,
        0x8086 => GpuVendor::Intel,
        _ => GpuVendor::Other,
    }
}

/// The GPU vendor an FFmpeg hardware encoder runs on; `None` for software encoders.
pub fn encoder_vendor(encoder: &str) -> Option<GpuVendor> {
    let e = encoder.to_ascii_lowercase();
    if e.contains("nvenc") {
        Some(GpuVendor::Nvidia)
    } else if e.contains("amf") {
        Some(GpuVendor::Amd)
    } else if e.contains("qsv") {
        Some(GpuVendor::Intel)
    } else {
        None
    }
}

/// Index into `gpus` of the adapter `encoder` runs on (the first of its vendor).
pub fn encoder_adapter(gpus: &[GpuInfo], encoder: &str) -> Option<usize> {
    let v = encoder_vendor(encoder)?;
    gpus.iter().position(|g| g.vendor == v)
}

/// Hybrid: more than one adapter, and the primary display is not driven by
/// the adapter used for encoding (frames cross adapters). False when either
/// is unknown (no primary display, software encoder).
pub fn hybrid_flag(gpus: &[GpuInfo], displays: &[DisplayInfo], encoder: &str) -> bool {
    if gpus.len() <= 1 {
        return false;
    }
    let primary = displays.iter().find(|d| d.primary).map(|d| d.adapter_index);
    match (primary, encoder_adapter(gpus, encoder)) {
        (Some(p), Some(e)) => p != e,
        _ => false,
    }
}

/// A DXGI user-mode driver version (`CheckInterfaceSupport`, four 16-bit words).
pub fn umd_version_string(v: i64) -> String {
    let v = v as u64;
    format!("{}.{}.{}.{}", (v >> 48) & 0xFFFF, (v >> 32) & 0xFFFF, (v >> 16) & 0xFFFF, v & 0xFFFF)
}

/// The hardware part of [`SystemInfo`].
#[derive(Debug, Clone, Default)]
pub struct Hardware {
    pub os_build: String,
    pub cpu: String,
    pub ram_mb: u64,
    pub gpus: Vec<GpuInfo>,
    pub displays: Vec<DisplayInfo>,
}

static CACHE: Mutex<Option<(Instant, Hardware)>> = Mutex::new(None);

/// System info with the hardware part cached for 10 min. Blocking (DXGI and
/// registry calls): call off the UI thread.
pub fn probe(encoder_detected: &str, encoder_used: &str, capture_source: &str) -> SystemInfo {
    let hw = {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        match &*cache {
            Some((at, hw)) if at.elapsed() < CACHE_FOR => hw.clone(),
            _ => {
                let hw = probe_hardware();
                *cache = Some((Instant::now(), hw.clone()));
                hw
            }
        }
    };
    let hybrid = hybrid_flag(&hw.gpus, &hw.displays, encoder_used);
    SystemInfo {
        os_build: hw.os_build,
        cpu: hw.cpu,
        ram_mb: hw.ram_mb,
        gpus: hw.gpus,
        displays: hw.displays,
        hybrid,
        encoder_detected: encoder_detected.to_string(),
        encoder_used: encoder_used.to_string(),
        capture_source: capture_source.to_string(),
    }
}

#[cfg(not(windows))]
fn probe_hardware() -> Hardware {
    Hardware::default()
}

#[cfg(windows)]
fn probe_hardware() -> Hardware {
    let (gpus, displays) = win::adapters();
    Hardware { os_build: win::os_build(), cpu: win::cpu_name(), ram_mb: win::ram_mb(), gpus, displays }
}

#[cfg(windows)]
mod win {
    use super::{umd_version_string, vendor_from_pci_id};
    use cliplite_diag::{DisplayInfo, GpuInfo};
    use windows::core::{w, Interface, PCWSTR};
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplaySettingsW, GetMonitorInfoW, DEVMODEW, ENUM_CURRENT_SETTINGS, MONITORINFO,
    };
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX, OSVERSIONINFOW};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    /// `MONITORINFOF_PRIMARY`.
    const PRIMARY: u32 = 1;

    fn wide_to_string(w: &[u16]) -> String {
        let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
        String::from_utf16_lossy(&w[..end]).trim().to_string()
    }

    pub fn os_build() -> String {
        let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
        if unsafe { RtlGetVersion(&mut v) }.is_ok() {
            format!("{}.{}.{}", v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber)
        } else {
            String::new()
        }
    }

    pub fn cpu_name() -> String {
        let mut buf = [0u16; 256];
        let mut len = std::mem::size_of_val(&buf) as u32;
        let err = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"),
                w!("ProcessorNameString"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
        };
        if err.is_ok() { wide_to_string(&buf) } else { String::new() }
    }

    pub fn ram_mb() -> u64 {
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        match unsafe { GlobalMemoryStatusEx(&mut m) } {
            Ok(()) => m.ullTotalPhys / (1024 * 1024),
            Err(_) => 0,
        }
    }

    /// Hardware adapters (software ones skipped) and the outputs each drives.
    pub fn adapters() -> (Vec<GpuInfo>, Vec<DisplayInfo>) {
        let (mut gpus, mut displays) = (Vec::new(), Vec::new());
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return (gpus, displays);
        };
        for i in 0.. {
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let driver_version = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }
                .map(umd_version_string)
                .unwrap_or_default();
            let adapter_index = gpus.len();
            let mut drives = false;
            for j in 0.. {
                let Ok(output) = (unsafe { adapter.EnumOutputs(j) }) else { break };
                let Ok(od) = (unsafe { output.GetDesc() }) else { continue };
                if !od.AttachedToDesktop.as_bool() {
                    continue;
                }
                drives = true;
                let r = od.DesktopCoordinates;
                let (mut width, mut height) = ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32);
                let mut refresh_hz = 0.0;
                let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
                if unsafe { EnumDisplaySettingsW(PCWSTR(od.DeviceName.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() {
                    refresh_hz = f64::from(dm.dmDisplayFrequency);
                    width = dm.dmPelsWidth;
                    height = dm.dmPelsHeight;
                }
                let (mut dx, mut dy) = (96u32, 96u32);
                let scale = match unsafe { GetDpiForMonitor(od.Monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) } {
                    Ok(()) => f64::from(dx) / 96.0,
                    Err(_) => 1.0,
                };
                let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                let primary = unsafe { GetMonitorInfoW(od.Monitor, &mut mi) }.as_bool() && mi.dwFlags & PRIMARY != 0;
                displays.push(DisplayInfo { width, height, refresh_hz, scale, adapter_index, primary });
            }
            gpus.push(GpuInfo {
                vendor: vendor_from_pci_id(desc.VendorId),
                name: wide_to_string(&desc.Description),
                driver_version,
                drives_display: drives,
            });
        }
        (gpus, displays)
    }

    /// The 8.3 form of `long` (`C:\Users\JANEQD~1`), or empty if there is none.
    pub fn short_path(long: &str) -> String {
        let wide: Vec<u16> = long.encode_utf16().chain(std::iter::once(0)).collect();
        let needed = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), None) };
        if needed == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; needed as usize];
        let n = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf)) };
        if n == 0 || n as usize >= buf.len() {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
}

/// The 8.3 form of a path (empty when 8.3 names are off or unknown).
pub fn short_path(long: &str) -> String {
    #[cfg(windows)]
    {
        win::short_path(long)
    }
    #[cfg(not(windows))]
    {
        let _ = long;
        String::new()
    }
}

#[cfg(test)]
#[path = "sysinfo_tests.rs"]
mod tests;
