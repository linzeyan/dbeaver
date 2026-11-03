//! What is kept between runs: the saved-connections file the Swift app also reads and
//! writes, the passwords that live in the platform's credential store instead, and the
//! Query view's history and favorites.

pub mod connections;
pub mod favorites;
pub mod history;
pub mod paths;
pub mod secrets;
pub mod session;
pub mod settings;

use std::io::{self, Write};
use std::path::Path;

/// Writes `bytes` to a temporary file next to `path` and renames it over `path`, so a reader
/// (or a crash) sees the old file or the new one, never half of either.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut handle = std::fs::File::create(&temporary)?;
        handle.write_all(bytes)?;
        handle.sync_all()?;
        drop(handle);
        std::fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// Moves an unreadable data file aside (`<name>.corrupt`) so that the next save does not
/// destroy what somebody might still want to read.
pub fn set_aside(path: &Path) {
    let mut aside = path.as_os_str().to_owned();
    aside.push(".corrupt");
    let _ = std::fs::rename(path, aside);
}
