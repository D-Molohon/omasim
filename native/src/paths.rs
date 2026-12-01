//! Places only this user can reach, for the control socket and for files passed to
//! ffmpeg and the daemon. Kept apart from the daemon so the picture readers (and their
//! fuzz targets) don't need it.

use std::path::{Path, PathBuf};

/// Somewhere only this user can reach, for the control socket and passing files to
/// ffmpeg and the daemon: $XDG_RUNTIME_DIR (the session's own, mode 0700), else
/// /tmp/omasim-UID, made 0700 if it isn't there.
pub fn private_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let uid = std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(u32::MAX);
    let d = std::env::temp_dir().join(format!("omasim-{}", uid));
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&d);
    d
}

/// Whether `dir` is this user's alone: a real folder (not a link to one), theirs, that
/// nobody else can enter. A /tmp/omasim-UID made first by someone else isn't.
pub fn is_private(dir: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let uid = std::fs::metadata("/proc/self").map(|m| m.uid()).ok();
    std::fs::symlink_metadata(dir).is_ok_and(|m| {
        m.is_dir() && Some(m.uid()) == uid && m.permissions().mode() & 0o077 == 0
    })
}
