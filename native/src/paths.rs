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
    let uid = std::fs::metadata("/proc/self")
        .map(|m| m.uid())
        .unwrap_or(u32::MAX);
    let d = std::env::temp_dir().join(format!("omasim-{}", uid));
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&d);
    d
}

/// Writes `data` to `path` through a fresh file beside it, then renamed over it. The
/// fresh file is made new (`create_new`), so a link left at its name (a theme cloned
/// from anywhere can hold links) is refused rather than written through, and the rename
/// replaces a link at `path` itself rather than following it: nothing outside the folder
/// is ever written. Readers see the old file or the new one, never half of it.
pub fn replace(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("no file name"))?;
    let tmp = path.with_file_name(format!(
        ".{}.{}.omasim-tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    // One left by a run that died (or planted): the entry goes, never what it points to.
    let _ = std::fs::remove_file(&tmp);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&tmp)
        .and_then(|mut f| f.write_all(data).and_then(|_| f.sync_all()))
        .and_then(|_| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Whether `dir` is this user's alone: a real folder (not a link to one), theirs, that
/// nobody else can enter. A /tmp/omasim-UID made first by someone else isn't.
pub fn is_private(dir: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let uid = std::fs::metadata("/proc/self").map(|m| m.uid()).ok();
    std::fs::symlink_metadata(dir)
        .is_ok_and(|m| m.is_dir() && Some(m.uid()) == uid && m.permissions().mode() & 0o077 == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_never_writes_through_a_link() {
        let dir = std::env::temp_dir().join(format!("omasim-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        // A link where the file goes: replaced, not followed.
        let path = dir.join("omasim.toml");
        std::os::unix::fs::symlink(&victim, &path).unwrap();
        replace(&path, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert!(std::fs::symlink_metadata(&path).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        // A link where the temporary file goes: removed, not followed.
        let tmp = dir.join(format!(".omasim.toml.{}.omasim-tmp", std::process::id()));
        std::os::unix::fs::symlink(&victim, &tmp).unwrap();
        replace(&path, b"newer").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "newer");
        assert!(
            !tmp.exists() && std::fs::symlink_metadata(&tmp).is_err(),
            "nothing left behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
