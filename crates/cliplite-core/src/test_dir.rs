//! Scratch folders for tests that delete themselves.
//!
//! Only built with the `test-util` feature, which crates enable from their
//! `[dev-dependencies]`, so it never ships in the app or the recorder.

use std::ops::Deref;
use std::path::{Path, PathBuf};

/// Set to `1` to keep the folders of failing tests for diagnosis.
pub const KEEP_ENV: &str = "CLIPLITE_KEEP_TEST_DIRS";

/// A folder under the system temp directory, removed when dropped (also when
/// the test panics, unless [`KEEP_ENV`] is `1`).
///
/// It derefs to [`PathBuf`], so `dir.join(..)` and `&dir` work as before.
#[derive(Debug)]
pub struct TestDir(PathBuf);

impl TestDir {
    /// `temp/<name> <pid>`, emptied and created. The pid keeps concurrent test
    /// processes apart; the name keeps tests in one process apart.
    pub fn new(name: &str) -> Self {
        let dir = Self::uncreated(name);
        std::fs::create_dir_all(&dir.0).expect("create test dir");
        dir
    }

    /// Like [`TestDir::new`], but the folder does not exist yet, for code
    /// under test that must create it. Anything left over is removed first.
    pub fn uncreated(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{name} {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        TestDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Deref for TestDir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if std::thread::panicking() && std::env::var(KEEP_ENV).as_deref() == Ok("1") {
            eprintln!("kept test dir for diagnosis: {}", self.0.display());
            return;
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_on_drop() {
        let dir = TestDir::new("cliplite testdir drop");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("f.txt"), b"x").unwrap();
        let path = dir.to_path_buf();
        drop(dir);
        assert!(!path.exists());
    }

    #[test]
    fn removed_when_the_test_panics() {
        let path = std::env::temp_dir().join(format!("cliplite testdir panic {}", std::process::id()));
        let p = path.clone();
        let r = std::thread::spawn(move || {
            let dir = TestDir::new("cliplite testdir panic");
            assert_eq!(dir.path(), p);
            panic!("test failure");
        })
        .join();
        assert!(r.is_err());
        if std::env::var(KEEP_ENV).as_deref() != Ok("1") {
            assert!(!path.exists());
        }
    }

    #[test]
    fn uncreated_starts_absent_and_is_still_removed() {
        let dir = TestDir::uncreated("cliplite testdir uncreated");
        assert!(!dir.exists());
        std::fs::create_dir_all(dir.join("a")).unwrap();
        let path = dir.to_path_buf();
        drop(dir);
        assert!(!path.exists());
    }
}
