//! The one way the app writes a file of its own state that must never be read half written: the
//! editor's hot exit backups (FR-L31.6a) and the record of open windows (FR-P8 (3)).

use std::path::{Path, PathBuf};

/// Writes `bytes` to a temporary file beside `path` and renames it over `path`. On Unix the file
/// is readable by its owner only (0600): a backup holds unsaved source text, and the window
/// record names this user's projects and folders.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        // The mode above applies to a new file only; a temporary file left by a killed write keeps its own.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}
