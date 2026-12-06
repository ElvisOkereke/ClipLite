//! Clip files on disk: title → file name rules, collision-free names, error
//! wording, and the OS actions behind the library's context menu (rename,
//! Recycle Bin, reveal in Explorer, copy to clipboard, free space).
use std::io;
use std::path::{Path, PathBuf};

/// Shown when Windows refuses because another program holds the file.
pub const IN_USE_MESSAGE: &str = "The file is open in another program. Close it and try again.";

const MAX_TITLE_CHARS: usize = 120;
/// Longest title stored in the library (the file name is capped at 120).
const MAX_STORED_TITLE_CHARS: usize = 200;
const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_LOCK_VIOLATION: i32 = 33;

/// A file name stem from a user-typed title: drops `<>:"/\|?*` and control
/// characters, trims surrounding spaces and trailing dots, caps the length at
/// 120 characters and adds `_` to reserved device names (`CON`, `COM1`…,
/// also when followed by an extension, as in `nul.txt` → `nul_.txt`).
/// Never empty: falls back to `"clip"`.
pub fn sanitize_title(t: &str) -> String {
    let cleaned: String = t
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect();
    let capped: String = cleaned.trim_start().chars().take(MAX_TITLE_CHARS).collect();
    let mut s = capped.trim_end_matches(['.', ' ']).to_string();
    if s.is_empty() {
        return "clip".into();
    }
    let base_len = s.find('.').unwrap_or(s.len());
    if is_reserved(&s[..base_len]) {
        s.insert(base_len, '_');
        // Stay within the cap when the underscore pushes past it.
        if s.chars().count() > MAX_TITLE_CHARS {
            s = s.chars().take(MAX_TITLE_CHARS).collect();
        }
    }
    s
}

fn is_reserved(base: &str) -> bool {
    let b = base.trim_end().to_ascii_uppercase();
    match b.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => b
            .strip_prefix("COM")
            .or_else(|| b.strip_prefix("LPT"))
            .is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9'])),
    }
}

/// `dir/stem.ext`, or the first of `stem (2).ext`, `stem (3).ext`, … that
/// `exists` says is free. An empty `ext` means no extension.
pub fn unique_path(dir: &Path, stem: &str, ext: &str, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let name = |suffix: &str| {
        if ext.is_empty() { format!("{stem}{suffix}") } else { format!("{stem}{suffix}.{ext}") }
    };
    let first = dir.join(name(""));
    if !exists(&first) {
        return first;
    }
    (2u32..)
        .map(|n| dir.join(name(&format!(" ({n})"))))
        .find(|p| !exists(p))
        .expect("an unused name exists")
}

/// User-facing text for an I/O error: a sharing or lock violation becomes
/// [`IN_USE_MESSAGE`], anything else keeps its own text.
pub fn friendly_io_error(e: &io::Error) -> String {
    if matches!(e.raw_os_error(), Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)) {
        IN_USE_MESSAGE.into()
    } else {
        e.to_string()
    }
}

/// Like [`friendly_io_error`], and also treats "access denied" on a file that
/// exists as in use (Windows reports a file mapped by a player that way).
pub fn io_error_at(e: &io::Error, path: &Path) -> String {
    if e.kind() == io::ErrorKind::PermissionDenied && path.exists() {
        IN_USE_MESSAGE.into()
    } else {
        friendly_io_error(e)
    }
}

/// An HRESULT from the shell (Recycle Bin) that means "in use".
pub fn is_in_use_hresult(code: i32) -> bool {
    matches!(
        code as u32,
        0x8007_0020 // HRESULT_FROM_WIN32(ERROR_SHARING_VIOLATION)
        | 0x8007_0021 // HRESULT_FROM_WIN32(ERROR_LOCK_VIOLATION)
        | 0x8027_0027 // COPYENGINE_E_SHARING_VIOLATION_SRC
    )
}

/// Rename `from` to `to` (same folder). Never overwrites.
pub fn rename_file(from: &Path, to: &Path) -> Result<(), String> {
    let same_file = from.as_os_str().eq_ignore_ascii_case(to.as_os_str());
    if !same_file && to.exists() {
        return Err(format!("{} already exists.", to.display()));
    }
    std::fs::rename(from, to).map_err(|e| io_error_at(&e, from))
}

/// Rename a library clip to the user-typed `title`: the file becomes the
/// sanitized title plus the original extension, with ` (2)`… when another
/// file or another library row (compared without case) already has that
/// name; the row gets the new file name, path and title (capped at 200
/// characters). A title that maps to the current name only sets the title.
/// `rename` moves the file (injected for tests). If the DB update fails, the
/// file is moved back.
pub fn rename_clip_in(
    conn: &rusqlite::Connection,
    clip_id: i64,
    title: &str,
    rename: impl Fn(&Path, &Path) -> Result<(), String>,
) -> Result<crate::library::Clip, String> {
    use crate::library;
    let typed = title.trim();
    if typed.is_empty() {
        return Err("Enter a name.".into());
    }
    let stored: String = typed.chars().take(MAX_STORED_TITLE_CHARS).collect();
    let clip = library::get_clip(conn, clip_id).map_err(|e| e.to_string())?;
    let from = PathBuf::from(&clip.filepath);
    let dir = from.parent().ok_or("The clip has no folder.")?;
    let ext = from.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    // The clip's own file is not "taken", so a case-only change is a rename.
    let is_self = |p: &Path| p.as_os_str().eq_ignore_ascii_case(from.as_os_str());
    let taken = |p: &Path| {
        !is_self(p) && (p.exists() || library::path_taken(conn, p, Some(clip_id)).unwrap_or(false))
    };
    let to = unique_path(dir, &sanitize_title(typed), &ext, taken);

    if to == from {
        library::update_name(conn, clip_id, &clip.filename, &clip.filepath, Some(&stored))
            .map_err(|e| e.to_string())?;
    } else {
        if !from.exists() {
            return Err("The file is missing, so it can't be renamed.".into());
        }
        rename(&from, &to)?;
        let filename = to.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let filepath = to.to_string_lossy().into_owned();
        if let Err(e) = library::update_name(conn, clip_id, &filename, &filepath, Some(&stored)) {
            // Keep the file and the library in step.
            if let Err(re) = rename(&to, &from) {
                log::error!(
                    "rename_clip: DB update failed ({e}) and moving {} back to {} failed: {re}",
                    to.display(), from.display()
                );
            }
            return Err(format!("Could not save the new name: {e}"));
        }
    }
    library::get_clip(conn, clip_id).map_err(|e| e.to_string())
}

/// Send a file to the Recycle Bin. A file that is already gone is fine.
pub fn recycle(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    trash::delete(path).map_err(|e| match e {
        trash::Error::Os { code, .. } if is_in_use_hresult(code) => IN_USE_MESSAGE.to_string(),
        other => format!("Could not move the file to the Recycle Bin: {other}"),
    })
}

/// Open Explorer with `path` selected (or its folder, if the file is gone).
pub fn reveal_in_explorer(path: &str) -> Result<(), String> {
    let p = PathBuf::from(path.replace('/', "\\"));
    if path.is_empty() || path.contains('"') {
        return Err("Invalid path.".into());
    }
    let mut cmd = std::process::Command::new("explorer.exe");
    if p.exists() {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.raw_arg(format!("/select,\"{}\"", p.display()));
        }
        #[cfg(not(windows))]
        cmd.arg(&p);
    } else if let Some(dir) = p.parent().filter(|d| d.is_dir()) {
        cmd.arg(dir);
    } else {
        return Err("The file and its folder no longer exist.".into());
    }
    cmd.spawn().map(|_| ()).map_err(|e| format!("Could not open Explorer: {e}"))
}

/// The CF_HDROP payload: a `DROPFILES` header (wide strings) followed by
/// each path, NUL-terminated, then a final NUL.
pub fn dropfiles_block(paths: &[String]) -> Vec<u8> {
    const HEADER: u32 = 20; // pFiles u32, POINT (2 × i32), fNC i32, fWide i32
    let mut out = Vec::new();
    out.extend_from_slice(&HEADER.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0i32.to_le_bytes()); // fNC
    out.extend_from_slice(&1i32.to_le_bytes()); // fWide
    for p in paths {
        for u in p.encode_utf16().chain(std::iter::once(0)) {
            out.extend_from_slice(&u.to_le_bytes());
        }
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Put files on the clipboard as CF_HDROP, so they paste into Explorer,
/// Discord and other apps as attachments. `owner` is the HWND (as `isize`)
/// of one of our windows: with a null owner `EmptyClipboard` leaves the
/// clipboard ownerless and `SetClipboardData` can fail, so pass the main
/// window when there is one.
#[cfg(windows)]
pub fn copy_files_to_clipboard(paths: &[String], owner: Option<isize>) -> Result<(), String> {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_HDROP: u32 = 15;

    if paths.is_empty() {
        return Err("Nothing to copy.".into());
    }
    let paths: Vec<String> = paths.iter().map(|p| p.replace('/', "\\")).collect();
    if let Some(bad) = paths.iter().find(|p| !Path::new(p).is_absolute()) {
        return Err(format!("Not a full path: {bad}"));
    }
    if let Some(gone) = paths.iter().find(|p| !Path::new(p).exists()) {
        return Err(format!("File not found: {gone}"));
    }
    let block = dropfiles_block(&paths);

    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, block.len()).map_err(|e| e.to_string())?;
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return Err("Could not prepare the clipboard data.".into());
        }
        std::ptr::copy_nonoverlapping(block.as_ptr(), ptr, block.len());
        // Returns an "error" when the lock count reaches zero, which is the goal.
        let _ = GlobalUnlock(hmem);

        let owner_hwnd = HWND(owner.unwrap_or(0) as *mut core::ffi::c_void);
        // Another app may hold the clipboard for a moment.
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(owner_hwnd).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !opened {
            let _ = GlobalFree(hmem);
            return Err("The clipboard is busy. Try again.".into());
        }
        let result = EmptyClipboard().and_then(|_| SetClipboardData(CF_HDROP, HANDLE(hmem.0)));
        let _ = CloseClipboard();
        match result {
            // The clipboard owns the memory now.
            Ok(_) => Ok(()),
            Err(e) => {
                let _ = GlobalFree(hmem);
                Err(format!("Could not copy to the clipboard: {e}"))
            }
        }
    }
}

#[cfg(not(windows))]
pub fn copy_files_to_clipboard(_paths: &[String], _owner: Option<isize>) -> Result<(), String> {
    Err("Copying files is only supported on Windows.".into())
}

/// Free space available to this user on the drive holding `dir`.
#[cfg(windows)]
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

#[cfg(not(windows))]
pub fn free_space(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
#[path = "clip_files_tests.rs"]
mod tests;
