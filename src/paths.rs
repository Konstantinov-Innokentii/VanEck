//! Where VanEck keeps its files.

use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// The app's private folder.
pub fn support(home: &Path) -> PathBuf {
    home.join("Library/Application Support/VanEck")
}

pub fn socket(home: &Path) -> PathBuf {
    support(home).join("vaneck.sock")
}

pub fn calibration(home: &Path) -> PathBuf {
    support(home).join("calibration.json")
}

/// Creates the private folder, readable by this user only.
pub fn create_support(home: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(support(home))
}
