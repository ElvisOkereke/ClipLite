//! Pure parts of clip file handling: title sanitizing, collision names,
//! error wording and the CF_HDROP block layout.
use super::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[test]
fn sanitize_title_strips_illegal_characters() {
    assert_eq!(sanitize_title("a<b>:c?"), "abc");
    assert_eq!(sanitize_title(r#"x"y/z\w|v*u"#), "xyzwvu");
    assert_eq!(sanitize_title("tab\there\nnew\u{7f}"), "tabherenew");
}

#[test]
fn sanitize_title_reserved_names_get_underscore() {
    assert_eq!(sanitize_title("CON"), "CON_");
    assert_eq!(sanitize_title("con"), "con_");
    assert_eq!(sanitize_title("Lpt9"), "Lpt9_");
    assert_eq!(sanitize_title("COM1"), "COM1_");
    // With an extension-looking suffix the base name is still reserved.
    assert_eq!(sanitize_title("nul.txt"), "nul_.txt");
    // Not reserved.
    assert_eq!(sanitize_title("CONSOLE"), "CONSOLE");
    assert_eq!(sanitize_title("COM10"), "COM10");
    assert_eq!(sanitize_title("COM0"), "COM0");
}

#[test]
fn sanitize_title_trims_trailing_dots_and_spaces() {
    assert_eq!(sanitize_title("name. "), "name");
    assert_eq!(sanitize_title("name..."), "name");
    assert_eq!(sanitize_title("  padded  "), "padded");
}

#[test]
fn sanitize_title_empty_is_clip() {
    assert_eq!(sanitize_title(""), "clip");
    assert_eq!(sanitize_title("   "), "clip");
    assert_eq!(sanitize_title("???"), "clip");
    assert_eq!(sanitize_title(". ."), "clip");
}

#[test]
fn sanitize_title_caps_at_120_chars() {
    let long = "a".repeat(200);
    assert_eq!(sanitize_title(&long).chars().count(), 120);
    // Counts characters, not bytes.
    let wide = "é".repeat(200);
    assert_eq!(sanitize_title(&wide).chars().count(), 120);
    // A cut that lands on a space does not leave a trailing space.
    let spaced = format!("{} b", "a".repeat(119));
    assert_eq!(sanitize_title(&spaced), "a".repeat(119));
}

#[test]
fn unique_path_suffixes() {
    let dir = Path::new(r"C:\clips");
    let taken: HashSet<PathBuf> = [dir.join("x.mp4"), dir.join("x (2).mp4")].into_iter().collect();
    let p = unique_path(dir, "x", "mp4", |p| taken.contains(p));
    assert_eq!(p, dir.join("x (3).mp4"));
}

#[test]
fn unique_path_free_name_is_used_as_is() {
    let dir = Path::new(r"C:\clips");
    assert_eq!(unique_path(dir, "x", "mp4", |_| false), dir.join("x.mp4"));
    assert_eq!(unique_path(dir, "x", "", |_| false), dir.join("x"));
}

#[test]
fn rename_reports_in_use() {
    let e = std::io::Error::from_raw_os_error(32);
    assert_eq!(friendly_io_error(&e), IN_USE_MESSAGE);
    assert_eq!(IN_USE_MESSAGE, "The file is open in another program. Close it and try again.");
}

#[test]
fn friendly_io_error_permission_denied_needs_existing_file() {
    let e = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    let here = std::env::current_exe().unwrap();
    assert_eq!(io_error_at(&e, &here), IN_USE_MESSAGE);
    let gone = Path::new(r"Z:\definitely\not\here.mp4");
    assert_ne!(io_error_at(&e, gone), IN_USE_MESSAGE);
    // Other errors keep their own text.
    let nf = std::io::Error::from(std::io::ErrorKind::NotFound);
    assert_ne!(friendly_io_error(&nf), IN_USE_MESSAGE);
}

#[test]
fn dropfiles_block_layout() {
    let block = dropfiles_block(&[r"C:\a.mp4".to_string(), r"D:\b c.mp4".to_string()]);
    // DROPFILES header: pFiles(u32) + POINT(2×i32) + fNC(i32) + fWide(i32) = 20 bytes.
    assert_eq!(u32::from_le_bytes(block[0..4].try_into().unwrap()), 20);
    assert_eq!(i32::from_le_bytes(block[16..20].try_into().unwrap()), 1, "fWide");
    let wide: Vec<u16> = block[20..]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let expected: Vec<u16> = "C:\\a.mp4\0D:\\b c.mp4\0\0".encode_utf16().collect();
    assert_eq!(wide, expected);
}

#[test]
fn in_use_hresults_are_recognised() {
    assert!(is_in_use_hresult(0x8007_0020_u32 as i32)); // HRESULT_FROM_WIN32(ERROR_SHARING_VIOLATION)
    assert!(is_in_use_hresult(0x8027_0027_u32 as i32)); // COPYENGINE_E_SHARING_VIOLATION_SRC
    assert!(!is_in_use_hresult(0x8007_0005_u32 as i32)); // E_ACCESSDENIED
    assert!(!is_in_use_hresult(0));
}
