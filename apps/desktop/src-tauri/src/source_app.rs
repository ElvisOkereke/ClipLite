//! The app a clip came from: the foreground app when a recording starts or a
//! replay is saved, falling back to the last app that was not ClipLite itself.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

/// A foreground app: `exe` is the full image path, `display` the name people know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    pub exe: String,
    pub display: String,
}

/// The last foreground app that was not ClipLite; kept by the foreground watcher.
#[derive(Default)]
pub struct LastApp(pub Mutex<Option<AppInfo>>);

/// If the current app is not ClipLite use it; otherwise the last non-self app; otherwise none.
pub fn choose(current: Option<AppInfo>, current_is_self: bool, last_non_self: Option<AppInfo>) -> Option<AppInfo> {
    if current_is_self {
        last_non_self
    } else {
        current.or(last_non_self)
    }
}

/// Version-info FileDescription of `exe_path`, else the file stem. Trimmed, never empty.
pub fn display_name(exe_path: &Path) -> String {
    #[cfg(windows)]
    if let Some(d) = win::file_description(exe_path) {
        let d = d.trim();
        if !d.is_empty() {
            return d.to_string();
        }
    }
    let stem = exe_path.file_stem().map(|s| s.to_string_lossy().trim().to_string()).unwrap_or_default();
    if stem.is_empty() { "App".into() } else { stem }
}

/// `AppInfo` for an exe path; display names are cached per path.
pub fn app_info(exe_path: &str) -> AppInfo {
    static CACHE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
    let cached = CACHE.lock().unwrap().as_ref().and_then(|m| m.get(exe_path).cloned());
    let display = cached.unwrap_or_else(|| {
        let d = display_name(Path::new(exe_path));
        CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(exe_path.to_string(), d.clone());
        d
    });
    AppInfo { exe: exe_path.to_string(), display }
}

/// Display name of the app a clip made right now belongs to.
pub fn current(app: &tauri::AppHandle) -> Option<String> {
    use tauri::Manager;
    let (cur, is_self) = match crate::elevation::foreground_exe() {
        Some((true, _)) => (None, true),
        Some((false, Some(p))) => (Some(app_info(&p)), false),
        _ => (None, false),
    };
    let last = app.state::<LastApp>().0.lock().unwrap().clone();
    choose(cur, is_self, last).map(|a| a.display)
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};

    /// `\StringFileInfo\<lang><cp>\FileDescription` using the first translation.
    pub fn file_description(path: &Path) -> Option<String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        unsafe {
            let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None);
            if size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            GetFileVersionInfoW(PCWSTR(wide.as_ptr()), 0, size, buf.as_mut_ptr() as *mut c_void).ok()?;
            let mut ptr: *mut c_void = std::ptr::null_mut();
            let mut len = 0u32;
            if !VerQueryValueW(buf.as_ptr() as *const c_void, w!("\\VarFileInfo\\Translation"), &mut ptr, &mut len).as_bool()
                || len < 4
                || ptr.is_null()
            {
                return None;
            }
            let t = std::slice::from_raw_parts(ptr as *const u16, 2);
            let sub: Vec<u16> = format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", t[0], t[1])
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut vptr: *mut c_void = std::ptr::null_mut();
            let mut vlen = 0u32;
            if !VerQueryValueW(buf.as_ptr() as *const c_void, PCWSTR(sub.as_ptr()), &mut vptr, &mut vlen).as_bool()
                || vlen == 0
                || vptr.is_null()
            {
                return None;
            }
            let chars = std::slice::from_raw_parts(vptr as *const u16, vlen as usize);
            let end = chars.iter().position(|&c| c == 0).unwrap_or(chars.len());
            Some(String::from_utf16_lossy(&chars[..end]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(n: &str) -> AppInfo {
        AppInfo { exe: format!(r"C:\{n}.exe"), display: n.into() }
    }

    #[test]
    fn choose_prefers_current_non_self() {
        assert_eq!(choose(Some(app("a")), false, Some(app("b"))), Some(app("a")));
    }

    #[test]
    fn choose_falls_back_to_last_when_self() {
        assert_eq!(choose(None, true, Some(app("b"))), Some(app("b")));
        assert_eq!(choose(Some(app("a")), true, Some(app("b"))), Some(app("b")));
    }

    #[test]
    fn choose_none_when_nothing() {
        assert_eq!(choose(None, false, None), None);
        assert_eq!(choose(None, true, None), None);
    }

    #[test]
    fn display_name_falls_back_to_stem() {
        assert_eq!(display_name(Path::new(r"C:\no\such\dir\Valorant.exe")), "Valorant");
        assert_eq!(display_name(Path::new("")), "App");
    }

    #[cfg(windows)]
    #[test]
    fn display_name_reads_file_description() {
        let cmd = Path::new(&std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())).join(r"System32\cmd.exe");
        let d = display_name(&cmd);
        assert!(!d.is_empty());
        assert_ne!(d.to_lowercase(), "cmd", "expected the version-info description, got the stem");
    }
}
