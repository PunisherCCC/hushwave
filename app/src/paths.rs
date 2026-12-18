//! Where the app keeps its settings and logs.
//!
//! Installed: `%APPDATA%\Hushwave` and `%LOCALAPPDATA%\Hushwave\logs`.
//!
//! Portable: a file named `portable.txt` next to `hushwave.exe` keeps
//! everything in the `data` folder beside it, so the folder can be moved or
//! deleted and leaves nothing behind. If that folder cannot be written (a
//! read-only drive), the installed locations are used.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// File that marks a portable copy.
pub const PORTABLE_MARKER: &str = "portable.txt";
const DATA_FOLDER: &str = "data";

/// Data folder of a portable copy in `app_dir`, created if needed.
fn portable_data(app_dir: &Path) -> Option<PathBuf> {
    if !app_dir.join(PORTABLE_MARKER).is_file() {
        return None;
    }
    let data = app_dir.join(DATA_FOLDER);
    std::fs::create_dir_all(&data).ok()?;
    let probe = data.join(".write-test");
    std::fs::write(&probe, b"").ok()?;
    let _ = std::fs::remove_file(&probe);
    Some(data)
}

/// The portable data folder of this process; `None` when installed.
pub fn portable() -> Option<&'static Path> {
    static DATA: OnceLock<Option<PathBuf>> = OnceLock::new();
    DATA.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        portable_data(exe.parent()?)
    })
    .as_deref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_decides() {
        let dir = std::env::temp_dir().join(format!("hushwave-paths-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        assert_eq!(portable_data(&dir), None);
        assert!(!dir.join(DATA_FOLDER).exists(), "nothing created");
        std::fs::write(dir.join(PORTABLE_MARKER), "x").expect("write");
        assert_eq!(portable_data(&dir), Some(dir.join(DATA_FOLDER)));
        let left = std::fs::read_dir(dir.join(DATA_FOLDER))
            .expect("data")
            .count();
        assert_eq!(left, 0, "the write test cleans up");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
