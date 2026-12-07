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

/// What the foreground window is, as far as attributing a clip goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fg {
    /// ClipLite itself (or its DevTools): the last real app is the answer.
    Own,
    App(AppInfo),
    /// Desktop, taskbar or a shell surface: no app.
    Desktop,
    /// A window whose exe cannot be read (protected or elevated game): no app,
    /// and never a stale one.
    Unknown,
}

/// `App`, `Desktop` and `Unknown` answer for themselves; `Own` uses the last non-self app.
pub fn choose(current: Fg, last_non_self: Option<AppInfo>) -> Option<AppInfo> {
    match current {
        Fg::App(a) => Some(a),
        Fg::Desktop | Fg::Unknown => None,
        Fg::Own => last_non_self,
    }
}

/// Coarse kind of a foreground window; see [`classify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Own,
    Desktop,
    /// Shell UI exe (lock screen, search, start menu...): never an app, never remembered.
    Denied,
    Unknown,
    App,
}

const DESKTOP_CLASSES: [&str; 4] = ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];
const DENIED_EXES: [&str; 5] = [
    "lockapp.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "textinputhost.exe",
];

/// Pure classifier from the window's process/class/exe path.
pub fn classify(own: bool, class: &str, exe_path: Option<&str>) -> Kind {
    let exe = exe_path.map(|p| p.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase());
    if own || exe.as_deref() == Some("msedgewebview2.exe") {
        return Kind::Own;
    }
    if DESKTOP_CLASSES.contains(&class) {
        return Kind::Desktop;
    }
    match exe {
        None => Kind::Unknown,
        Some(e) if e.is_empty() => Kind::Unknown,
        Some(e) if DENIED_EXES.contains(&e.as_str()) => Kind::Denied,
        Some(_) => Kind::App,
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
    let fg = match crate::elevation::foreground_now() {
        None => Fg::Desktop,
        Some((own, class, path)) => match classify(own, &class, path.as_deref()) {
            Kind::Own => Fg::Own,
            Kind::Desktop | Kind::Denied => Fg::Desktop,
            Kind::Unknown => Fg::Unknown,
            Kind::App => Fg::App(app_info(path.as_deref().unwrap_or_default())),
        },
    };
    let last = app.state::<LastApp>().0.lock().unwrap().clone();
    choose(fg, last).map(|a| a.display)
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};

    /// `\StringFileInfo\<lang><cp>\FileDescription`: the first translation,
    /// then US English Unicode (040904B0).
    pub fn file_description(path: &Path) -> Option<String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        unsafe {
            let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None);
            if size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            GetFileVersionInfoW(PCWSTR(wide.as_ptr()), 0, size, buf.as_mut_ptr() as *mut c_void).ok()?;
            let mut candidates: Vec<(u16, u16)> = Vec::new();
            let mut ptr: *mut c_void = std::ptr::null_mut();
            let mut len = 0u32;
            if VerQueryValueW(buf.as_ptr() as *const c_void, w!("\\VarFileInfo\\Translation"), &mut ptr, &mut len).as_bool()
                && len >= 4
                && !ptr.is_null()
            {
                let p = ptr as *const u16;
                candidates.push((p.read_unaligned(), p.add(1).read_unaligned()));
            }
            candidates.push((0x0409, 0x04B0));
            for (lang, cp) in candidates {
                if let Some(d) = query(&buf, lang, cp).filter(|d| !d.trim().is_empty()) {
                    return Some(d);
                }
            }
            None
        }
    }

    unsafe fn query(buf: &[u8], lang: u16, cp: u16) -> Option<String> {
        let sub: Vec<u16> = format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription")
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
        // The string sits at an arbitrary offset in a byte buffer: copy, never view as &[u16].
        let p = vptr as *const u16;
        let mut chars = Vec::with_capacity(vlen as usize);
        for i in 0..vlen as usize {
            let c = p.add(i).read_unaligned();
            if c == 0 {
                break;
            }
            chars.push(c);
        }
        Some(String::from_utf16_lossy(&chars))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(n: &str) -> AppInfo {
        AppInfo { exe: format!(r"C:\{n}.exe"), display: n.into() }
    }

    #[test]
    fn choose_app_wins_over_last() {
        assert_eq!(choose(Fg::App(app("a")), Some(app("b"))), Some(app("a")));
    }

    #[test]
    fn choose_own_uses_last() {
        assert_eq!(choose(Fg::Own, Some(app("b"))), Some(app("b")));
        assert_eq!(choose(Fg::Own, None), None);
    }

    #[test]
    fn choose_desktop_and_unknown_are_none() {
        assert_eq!(choose(Fg::Desktop, Some(app("b"))), None);
        assert_eq!(choose(Fg::Unknown, Some(app("b"))), None);
    }

    #[test]
    fn classify_branches() {
        let g = Some(r"C:\Games\Game.exe");
        assert_eq!(classify(true, "x", g), Kind::Own);
        assert_eq!(classify(false, "x", Some(r"C:\a\MsEdgeWebView2.exe")), Kind::Own);
        for c in ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
            assert_eq!(classify(false, c, Some(r"C:\Windows\explorer.exe")), Kind::Desktop, "{c}");
        }
        for e in ["LockApp.exe", "SearchHost.exe", "StartMenuExperienceHost.exe", "ShellExperienceHost.exe", "TextInputHost.exe"] {
            assert_eq!(classify(false, "Windows.UI.Core.CoreWindow", Some(&format!(r"C:\Windows\{e}"))), Kind::Denied, "{e}");
        }
        assert_eq!(classify(false, "x", None), Kind::Unknown);
        assert_eq!(classify(false, "x", Some("")), Kind::Unknown);
        assert_eq!(classify(false, "CabinetWClass", Some(r"C:\Windows\explorer.exe")), Kind::App);
        assert_eq!(classify(false, "x", g), Kind::App);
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
