//! Places only this user can reach, for the control socket and for files passed to
//! ffmpeg and the daemon. Kept apart from the daemon so the picture readers (and their
//! fuzz targets) don't need it.

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// The session's runtime folder, $XDG_RUNTIME_DIR (mode 0700), else /tmp/omasim-UID,
/// made 0700 if it isn't there. Not checked: `private_dir` is, and the control socket's
/// users check it themselves.
pub fn runtime_dir() -> PathBuf {
    // Only an absolute one: a relative path would depend on where a command was run.
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| Path::new(d).is_absolute()) {
        return PathBuf::from(d);
    }
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let uid = std::fs::metadata("/proc/self")
        .map(|m| m.uid())
        .unwrap_or(u32::MAX);
    // The session's own runtime folder, where logind made one (another user can't
    // pre-make it, as they can a name in /tmp); /tmp itself, never $TMPDIR, otherwise.
    let run = PathBuf::from(format!("/run/user/{}", uid));
    if is_private(&run) {
        return run;
    }
    let d = Path::new("/tmp").join(format!("omasim-{}", uid));
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&d);
    d
}

/// Somewhere only this user can reach, for passing files to ffmpeg and the daemon: the
/// runtime folder, if it is this user's alone. A /tmp/omasim-UID that another user made
/// first (or a link there) is refused, never used: they could read what goes in, or swap
/// it for something else between its writing and its reading.
pub fn private_dir() -> Result<PathBuf, String> {
    // Its own folder in it, so the daemon's sandbox (`confine_daemon`) can let it write
    // there without letting it touch the rest of the runtime folder (other programs'
    // sockets and files).
    let run = runtime_dir();
    let d = run.join("omasim");
    if is_private(&run) {
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&d);
    }
    if is_private(&run) && is_private(&d) {
        static SWEPT: std::sync::Once = std::sync::Once::new();
        SWEPT.call_once(|| sweep(&d));
        Ok(d)
    } else {
        Err(format!(
            "{} isn't a private folder of yours (yours, mode 0700, not a link), so Omasim won't put files there",
            d.display()
        ))
    }
}

/// What Omasim leaves in the private folder while it works, each name followed by the
/// process's id: a video's copy for ffmpeg, an import handed to the daemon, a still being
/// made. Normally removed when done.
const LEFT_BEHIND: [&str; 5] = ["omasim-video-", "omasim-import-", "omasim-image-", "omasim-still-", "omasim-broker-"];

/// Removes what Omasim processes that are no longer running left behind (one stopped
/// with Ctrl-C, or killed, mid-import). Once a process, the first time it needs the folder.
fn sweep(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten().take(10_000) {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = LEFT_BEHIND.iter().find_map(|p| name.strip_prefix(p)) else {
            continue;
        };
        let pid: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if pid.is_empty() || pid == std::process::id().to_string() {
            continue;
        }
        // Still running (an omasim by that id): its file is in use.
        let comm = std::fs::read_to_string(format!("/proc/{}/comm", pid)).unwrap_or_default();
        if comm.trim_end() == "omasim" {
            continue;
        }
        let path = e.path();
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => {
                let _ = std::fs::remove_dir_all(&path);
            }
            Ok(_) => {
                let _ = std::fs::remove_file(&path);
            }
            Err(_) => {}
        }
    }
}

/// Makes a file that wasn't there (never one already there, or a link left at its name)
/// readable only by this user, and writes `data` into it.
pub fn write_new(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(data)
}

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn prctl(option: i32, arg2: u64, arg3: u64, arg4: u64, arg5: u64) -> i32;
    fn getppid() -> i32;
    fn syscall(n: i64, ...) -> i64;
    fn open(path: *const std::ffi::c_char, flags: i32, ...) -> i32;
}
const SIGKILL: i32 = 9;
const PR_SET_PDEATHSIG: i32 = 1;

/// Starts a program in a process group of its own (see `kill_group`), and has the kernel
/// kill it if Omasim goes first, so no helper outlives the daemon.
pub fn own_group(c: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::unix::process::CommandExt;
    c.process_group(0);
    let parent = std::process::id() as i32;
    // SAFETY: prctl and getppid are async-signal-safe and touch only the new process.
    unsafe {
        c.pre_exec(move || {
            prctl(PR_SET_PDEATHSIG, SIGKILL as u64, 0, 0, 0);
            // If Omasim went before the line above took hold, the child was handed to
            // another parent already (systemd --user, init) and the signal will never
            // come: don't start at all.
            if getppid() != parent {
                // ESRCH, made without allocating (between fork and exec, with other threads about).
                return Err(std::io::Error::from_raw_os_error(3));
            }
            Ok(())
        })
    }
}

/// Confines a program that reads untrusted files (ffmpeg and ffprobe, the C code a
/// crafted video meets) to what it needs, with Linux's Landlock and a seccomp filter: it
/// may read the system's own folders and the files in `read`, write no file, make no TCP
/// connection or socket of any kind, and signal nothing outside itself. So a flaw in a
/// decoder can't read the user's files or reach the network. Where the kernel has no
/// Landlock the program runs as before (it is still limited to `file:` input).
pub fn confined<'a>(c: &'a mut std::process::Command, read: &[&Path]) -> &'a mut std::process::Command {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    let abi = landlock_abi();
    if abi < 1 {
        // No Landlock: the seccomp filter still keeps it from making any socket.
        // SAFETY: only prctl in the child.
        unsafe {
            c.pre_exec(|| {
                if prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                no_sockets()
            });
        }
        return c;
    }
    const EXECUTE: u64 = 1 << 0;
    const WRITE_FILE: u64 = 1 << 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    let mut fs = (1u64 << 13) - 1;
    if abi >= 2 {
        fs |= 1 << 13; // REFER
    }
    if abi >= 3 {
        fs |= 1 << 14; // TRUNCATE
    }
    if abi >= 5 {
        fs |= 1 << 15; // IOCTL_DEV
    }
    let net: u64 = if abi >= 4 { 0b11 } else { 0 }; // BIND_TCP | CONNECT_TCP
    let scoped: u64 = if abi >= 6 { 0b11 } else { 0 }; // abstract sockets, signals
    let attr_size: usize = if abi >= 6 { 24 } else if abi >= 4 { 16 } else { 8 };
    // Opened here (O_PATH | O_CLOEXEC), so the child only makes syscalls.
    let open = |p: &Path| -> Option<OwnedFd> {
        let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).ok()?;
        // SAFETY: a plain open of a NUL-terminated path; the fd is owned from here.
        let fd = unsafe { open(c.as_ptr(), 0o10000000 | 0o2000000) };
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    };
    let mut rules: Vec<(OwnedFd, u64)> = Vec::new();
    for d in ["/usr", "/etc", "/proc", "/sys/devices/system/cpu", "/sys/fs/cgroup"] {
        if let Some(fd) = open(Path::new(d)) {
            rules.push((fd, EXECUTE | READ_FILE | READ_DIR));
        }
    }
    for f in ["/dev/null", "/dev/urandom"] {
        if let Some(fd) = open(Path::new(f)) {
            let write = if f == "/dev/null" { WRITE_FILE } else { 0 };
            rules.push((fd, READ_FILE | write));
        }
    }
    for p in read {
        if let Some(fd) = open(p) {
            rules.push((fd, READ_FILE));
        }
    }
    // SAFETY: only syscalls (landlock_*, prctl) on memory made before the fork.
    unsafe {
        c.pre_exec(move || {
            let attr = [fs, net, scoped];
            let ruleset = syscall(SYS_LANDLOCK_CREATE_RULESET, attr.as_ptr() as u64, attr_size as u64, 0u64);
            if ruleset < 0 {
                return Err(std::io::Error::last_os_error());
            }
            for (fd, access) in &rules {
                // struct landlock_path_beneath_attr: u64 allowed_access, s32 parent_fd (packed).
                let mut beneath = [0u8; 12];
                beneath[..8].copy_from_slice(&access.to_ne_bytes());
                beneath[8..].copy_from_slice(&fd.as_raw_fd().to_ne_bytes());
                if syscall(SYS_LANDLOCK_ADD_RULE, ruleset as u64, 1u64, beneath.as_ptr() as u64, 0u64) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset as u64, 0u64) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            no_sockets()
        })
    }
}

/// Confines the daemon itself, for good, before it reads any theme: from here on it (every
/// thread, and every program it starts) may write files only beneath `write`, connect
/// only to Unix sockets beneath `connect` (and those it already has open: Wayland,
/// Hyprland's events), make no socket file, and signal nothing outside itself. What it
/// needs beyond that (border colours, the shell, the session bus, theme files) it asks
/// the broker for (broker.rs), which does only those things. So a flaw that took over
/// the daemon couldn't use Hyprland's or the shell's socket or the session bus to start
/// a program outside the sandbox, or plant code in a theme (a theme's hyprland.lua or
/// neovim.lua runs when the theme is used).
///
/// Socket connections need Landlock 9, file writes 1; with less, as much as the kernel
/// has. Returns the Landlock version used.
/// The Landlock version the daemon confined itself with (`confine_daemon`), 0 if not.
pub static CONFINED: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

pub fn confine_daemon(write: &[&Path], write_files: &[&Path], connect: &[&Path]) -> Result<i64, String> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let abi = landlock_abi();
    if abi < 1 {
        return Err("this kernel has no Landlock".into());
    }
    const WRITE_FILE: u64 = 1 << 1;
    const REMOVE_DIR: u64 = 1 << 4;
    const REMOVE_FILE: u64 = 1 << 5;
    const MAKE_DIR: u64 = 1 << 7;
    const MAKE_REG: u64 = 1 << 8;
    const MAKE_FIFO: u64 = 1 << 10;
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;
    const RESOLVE_UNIX: u64 = 1 << 16;
    // Every way to change the file system: writing, making and removing files, folders,
    // devices, sockets, pipes and links, moving between folders, truncating.
    let mut handled = WRITE_FILE | (((1u64 << 13) - 1) & !0b1101); // not EXECUTE, READ_FILE, READ_DIR
    let mut file_rights = WRITE_FILE;
    let mut dir_rights = WRITE_FILE | REMOVE_DIR | REMOVE_FILE | MAKE_DIR | MAKE_REG | MAKE_FIFO;
    if abi >= 2 {
        handled |= REFER;
        dir_rights |= REFER;
    }
    if abi >= 3 {
        handled |= TRUNCATE;
        file_rights |= TRUNCATE;
        dir_rights |= TRUNCATE;
    }
    if abi >= 9 {
        handled |= RESOLVE_UNIX;
    }
    let scoped: u64 = if abi >= 6 { 0b11 } else { 0 }; // abstract sockets, signals
    let attr_size: usize = if abi >= 6 { 24 } else { 8 };
    let open = |p: &Path| -> Option<OwnedFd> {
        let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).ok()?;
        // SAFETY: a plain open of a NUL-terminated path (O_PATH | O_CLOEXEC); owned from here.
        let fd = unsafe { open(c.as_ptr(), 0o10000000 | 0o2000000) };
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    };
    let mut rules: Vec<(OwnedFd, u64)> = Vec::new();
    for p in write {
        if let Some(fd) = open(p) {
            rules.push((fd, dir_rights));
        }
    }
    for p in write_files {
        if let Some(fd) = open(p) {
            rules.push((fd, file_rights));
        }
    }
    if abi >= 9 {
        for p in connect {
            if let Some(fd) = open(p) {
                rules.push((fd, RESOLVE_UNIX));
            }
        }
    }
    let attr = [handled, 0u64, scoped];
    // SAFETY: landlock syscalls on memory that outlives them; the fds are owned above.
    unsafe {
        let ruleset = syscall(SYS_LANDLOCK_CREATE_RULESET, attr.as_ptr() as u64, attr_size as u64, 0u64);
        if ruleset < 0 {
            return Err(format!("landlock: {}", std::io::Error::last_os_error()));
        }
        let ruleset = OwnedFd::from_raw_fd(ruleset as i32);
        for (fd, access) in &rules {
            let mut beneath = [0u8; 12];
            beneath[..8].copy_from_slice(&access.to_ne_bytes());
            beneath[8..].copy_from_slice(&fd.as_raw_fd().to_ne_bytes());
            if syscall(SYS_LANDLOCK_ADD_RULE, ruleset.as_raw_fd() as u64, 1u64, beneath.as_ptr() as u64, 0u64) < 0 {
                return Err(format!("landlock rule: {}", std::io::Error::last_os_error()));
            }
        }
        if prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err(format!("no_new_privs: {}", std::io::Error::last_os_error()));
        }
        // Every thread at once where the kernel can (TSYNC, Landlock 8): a driver's
        // threads started earlier are confined too.
        const TSYNC: u64 = 1 << 3;
        let flags = if abi >= 8 { TSYNC } else { 0 };
        if syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset.as_raw_fd() as u64, flags) < 0 {
            return Err(format!("landlock: {}", std::io::Error::last_os_error()));
        }
    }
    CONFINED.store(abi, std::sync::atomic::Ordering::Relaxed);
    Ok(abi)
}

/// The kernel's Landlock version, 0 where it has none (or it's turned off).
fn landlock_abi() -> i64 {
    // SAFETY: LANDLOCK_CREATE_RULESET_VERSION reads nothing and makes nothing.
    unsafe { syscall(SYS_LANDLOCK_CREATE_RULESET, 0u64, 0u64, 1u64) }.max(0)
}

/// A seccomp filter refusing (EACCES) every way to a socket, which Landlock doesn't cover
/// (UDP, and Unix sockets by path such as Hyprland's or the session bus): socket(2),
/// socketpair(2), connect(2), and io_uring, whose own socket and connect operations
/// seccomp never sees. Any other architecture's syscalls kill the process.
unsafe fn no_sockets() -> std::io::Result<()> {
    #[repr(C)]
    struct Filter {
        code: u16,
        jt: u8,
        jf: u8,
        k: u32,
    }
    #[repr(C)]
    struct Prog {
        len: u16,
        filter: *const Filter,
    }
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xC000_003E;
    // socket, connect, socketpair, io_uring_setup, io_uring_enter, io_uring_register.
    #[cfg(target_arch = "x86_64")]
    const REFUSED: [u32; 6] = [41, 42, 53, 425, 426, 427];
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xC000_00B7;
    #[cfg(target_arch = "aarch64")]
    const REFUSED: [u32; 6] = [198, 203, 199, 425, 426, 427];
    const LD_ABS: u16 = 0x20;
    const JEQ: u16 = 0x15;
    const JGE: u16 = 0x35;
    const RET: u16 = 0x06;
    let n = REFUSED.len() as u8;
    let mut prog = vec![
        Filter { code: LD_ABS, jt: 0, jf: 0, k: 4 },         // arch
        Filter { code: JEQ, jt: 0, jf: 4 + n, k: ARCH },     // else kill
        Filter { code: LD_ABS, jt: 0, jf: 0, k: 0 },         // syscall number
        Filter { code: JGE, jt: 1 + n, jf: 0, k: 0x4000_0000 }, // x32: refused
    ];
    for (i, nr) in REFUSED.iter().enumerate() {
        prog.push(Filter { code: JEQ, jt: n - i as u8, jf: 0, k: *nr });
    }
    prog.push(Filter { code: RET, jt: 0, jf: 0, k: 0x7fff_0000 }); // allow
    prog.push(Filter { code: RET, jt: 0, jf: 0, k: 0x0005_0000 | 13 }); // EACCES
    prog.push(Filter { code: RET, jt: 0, jf: 0, k: 0x8000_0000 }); // kill
    let p = Prog { len: prog.len() as u16, filter: prog.as_ptr() };
    // SAFETY: the filter outlives the call (the kernel copies it); NO_NEW_PRIVS is set.
    if unsafe { prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &p as *const Prog as u64, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

const SYS_LANDLOCK_CREATE_RULESET: i64 = 444;
const SYS_LANDLOCK_ADD_RULE: i64 = 445;
const SYS_LANDLOCK_RESTRICT_SELF: i64 = 446;
const PR_SET_NO_NEW_PRIVS: i32 = 38;
const PR_SET_SECCOMP: i32 = 22;
const SECCOMP_MODE_FILTER: u64 = 2;

/// Kills a program started with `own_group`, and anything it started: a child left
/// holding its output can't keep Omasim waiting.
pub fn kill_group(pid: u32) {
    if let Ok(pid) = i32::try_from(pid)
        && pid > 0
    {
        // SAFETY: plain syscall; a negative pid names the group `own_group` made.
        unsafe {
            kill(-pid, SIGKILL);
        }
    }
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
    // The old file's permissions, if it was a plain one (a config.toml made private stays
    // private); 0644 for a new one. Created no wider than that, whatever the umask.
    let mode = std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777)
        .unwrap_or(0o644);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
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

/// Moves files to the user's trash, as the freedesktop.org trash spec lays it out
/// ($XDG_DATA_HOME/Trash: the file under files/, where it came from under info/), so a
/// file manager can put them back. By renaming where the trash is on the same mount, else
/// by copying; never a link (it's refused), never over anything already in the trash.
pub fn trash(paths: &[PathBuf]) -> Result<(), String> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .ok_or("HOME isn't set")?;
    let bin = data.join("Trash");
    for d in [bin.join("files"), bin.join("info")] {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&d)
            .map_err(|e| format!("{}: {}", d.display(), e))?;
    }
    for p in paths {
        let m = std::fs::symlink_metadata(p).map_err(|e| format!("{}: {}", p.display(), e))?;
        if !m.is_file() {
            return Err(format!("{}: not a plain file, so it isn't moved to the trash", p.display()));
        }
        let abs = std::path::absolute(p).map_err(|e| e.to_string())?;
        let name = p.file_name().ok_or("no file name")?.to_string_lossy().into_owned();
        // The info file is made first, with create_new: it holds the name in the trash.
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{}", e)),
            _ => (name.clone(), String::new()),
        };
        let info_text = format!(
            "[Trash Info]\nPath={}\nDeletionDate={}\n",
            percent_encode(&abs.to_string_lossy()),
            local_time_now()
        );
        let mut reserved = None;
        for n in 1..1000 {
            let base = if n == 1 { name.clone() } else { format!("{}.{}{}", stem, n, ext) };
            let info = bin.join("info").join(format!("{}.trashinfo", base));
            match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&info) {
                Ok(mut f) => {
                    use std::io::Write;
                    f.write_all(info_text.as_bytes()).map_err(|e| format!("{}: {}", info.display(), e))?;
                    reserved = Some((base, info));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {}", info.display(), e)),
            }
        }
        let (base, info) = reserved.ok_or("the trash has too many files by that name")?;
        let to = bin.join("files").join(&base);
        let moved = match std::fs::rename(p, &to) {
            Ok(()) => Ok(()),
            // Another mount (or a sandbox's bind mount): copied, then the file removed.
            Err(e) if e.raw_os_error() == Some(18) => copy_plain(p, &to).and_then(|_| std::fs::remove_file(p)),
            Err(e) => Err(e),
        };
        if let Err(e) = moved {
            let _ = std::fs::remove_file(&info);
            return Err(format!("{}: {}", p.display(), e));
        }
    }
    Ok(())
}

/// Copies a plain file, never following a link at `from` or overwriting at `to`.
fn copy_plain(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut src = std::fs::OpenOptions::new().read(true).custom_flags(0o400000 | 0o4000).open(from)?;
    if !src.metadata()?.is_file() {
        return Err(std::io::Error::other("not a plain file"));
    }
    let mut dst = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(to)?;
    let copied = std::io::copy(&mut src, &mut dst).and_then(|_| dst.sync_all());
    if copied.is_err() {
        let _ = std::fs::remove_file(to);
    }
    copied
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{:02X}", b)
            }
        })
        .collect()
}

/// Now in local time, as the trash spec writes it: 2026-12-02T14:05:09.
fn local_time_now() -> String {
    #[repr(C)]
    struct Tm {
        sec: i32,
        min: i32,
        hour: i32,
        mday: i32,
        mon: i32,
        year: i32,
        wday: i32,
        yday: i32,
        isdst: i32,
        gmtoff: i64,
        zone: *const u8,
    }
    unsafe extern "C" {
        fn time(t: *mut i64) -> i64;
        fn localtime_r(t: *const i64, tm: *mut Tm) -> *mut Tm;
    }
    let mut tm = Tm { sec: 0, min: 0, hour: 0, mday: 1, mon: 0, year: 70, wday: 0, yday: 0, isdst: 0, gmtoff: 0, zone: std::ptr::null() };
    unsafe {
        let now = time(std::ptr::null_mut());
        localtime_r(&now, &mut tm);
    }
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", tm.year + 1900, tm.mon + 1, tm.mday, tm.hour, tm.min, tm.sec)
}

#[cfg(test)]
mod tests {
    /// The confined daemon (`confine_daemon`) in a process of its own: this test binary
    /// again, running `confine_probe` alone.
    #[test]
    fn the_confined_daemon_writes_and_connects_only_where_it_may() {
        use std::os::unix::net::UnixListener;
        if super::landlock_abi() < 9 {
            eprintln!("no Landlock 9 (socket rules) here; skipped");
            return;
        }
        let d = std::env::temp_dir().join(format!("omasim-confine-daemon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for s in ["ok", "no"] {
            std::fs::create_dir_all(d.join(s)).unwrap();
        }
        // Servers made outside the confined process, as Hyprland's and the broker's are.
        let _a = UnixListener::bind(d.join("ok/broker.sock")).unwrap();
        let _b = UnixListener::bind(d.join("no/hypr.sock")).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "paths::tests::confine_probe", "--ignored", "--nocapture", "--test-threads", "1"])
            .env("OMASIM_CONFINE_PROBE", &d)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        let _ = std::fs::remove_dir_all(&d);
        assert!(text.contains("probe: all as expected"), "{text}");
    }

    #[test]
    #[ignore = "run by the_confined_daemon_writes_and_connects_only_where_it_may"]
    fn confine_probe() {
        use std::os::unix::net::UnixStream;
        let Some(d) = std::env::var_os("OMASIM_CONFINE_PROBE").map(std::path::PathBuf::from) else { return };
        let ok = d.join("ok");
        super::confine_daemon(&[&ok], &[std::path::Path::new("/dev")], &[&ok]).unwrap();
        // Writes: its own folder only; /dev's files, nothing new there.
        std::fs::write(ok.join("f"), "x").unwrap();
        std::fs::rename(ok.join("f"), ok.join("g")).unwrap();
        std::fs::remove_file(ok.join("g")).unwrap();
        assert!(std::fs::write(d.join("no/f"), "x").is_err(), "wrote outside");
        assert!(std::fs::write(d.join("f"), "x").is_err(), "wrote beside");
        assert!(std::fs::remove_dir(d.join("no")).is_err(), "removed outside");
        assert!(std::os::unix::fs::symlink("/", ok.join("l")).is_err(), "made a link");
        std::fs::OpenOptions::new().write(true).open("/dev/null").unwrap();
        // Sockets: the broker's, not Hyprland's; and no socket file of its own.
        UnixStream::connect(ok.join("broker.sock")).unwrap();
        let e = UnixStream::connect(d.join("no/hypr.sock")).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(13), "{e}");
        assert!(std::os::unix::net::UnixListener::bind(ok.join("own.sock")).is_err(), "made a socket file");
        // A thread started after: confined the same.
        std::thread::spawn(move || assert!(std::fs::write(d.join("no/t"), "x").is_err())).join().unwrap();
        println!("probe: all as expected");
    }

    #[test]
    fn a_confined_program_reads_only_what_it_was_given_and_reaches_no_network() {
        if landlock_abi() < 4 {
            eprintln!("no Landlock with network rules here; skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("omasim-confine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (given, secret) = (dir.join("given"), dir.join("secret"));
        std::fs::write(&given, "GIVEN").unwrap();
        std::fs::write(&secret, "SECRET").unwrap();
        let run = |script: &str| {
            let mut c = std::process::Command::new("/bin/sh");
            confined(&mut c, &[&given]).args(["-c", script]).output().unwrap()
        };
        let o = run(&format!("cat {}", given.display()));
        assert_eq!(o.stdout, b"GIVEN");
        let o = run(&format!("cat {}", secret.display()));
        assert!(o.stdout.is_empty() && !o.status.success());
        let o = run(&format!("echo x > {}/new", dir.display()));
        assert!(!o.status.success() && !dir.join("new").exists());
        // A TCP connection (to a listener of the test's own) and a Unix socket: refused.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let o = run(&format!("exec 3<>/dev/tcp/127.0.0.1/{}", port));
        assert!(!o.status.success(), "{:?}", o);
        let mut free = std::process::Command::new("/bin/sh");
        assert!(free.args(["-c", &format!("exec 3<>/dev/tcp/127.0.0.1/{}", port)]).status().unwrap().success());
        let o = run("exec 3<>/dev/udp/127.0.0.1/9");
        assert!(!o.status.success(), "{:?}", o);
        // io_uring, whose socket and connect operations seccomp never sees: refused at
        // io_uring_setup (EACCES), where unconfined it gives a ring.
        if std::path::Path::new("/usr/bin/python3").exists() {
            let probe = "import ctypes; l = ctypes.CDLL(None, use_errno=True); p = ctypes.create_string_buffer(120); r = l.syscall(425, 4, p); print(r, ctypes.get_errno())";
            let o = std::process::Command::new("/usr/bin/python3").args(["-I", "-c", probe]).output().unwrap();
            let free = String::from_utf8_lossy(&o.stdout).into_owned();
            let mut c = std::process::Command::new("/usr/bin/python3");
            let o = confined(&mut c, &[]).args(["-I", "-c", probe]).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "-1 13", "unconfined: {free}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trashed_files_can_be_put_back_and_links_are_refused() {
        let dir = std::env::temp_dir().join(format!("omasim-trash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: the test sets XDG_DATA_HOME only for itself (no other test reads it).
        unsafe { std::env::set_var("XDG_DATA_HOME", dir.join("data")) };
        let bin = dir.join("data/Trash");
        for (i, body) in ["one", "two"].iter().enumerate() {
            let f = dir.join("my formation.formation.js");
            std::fs::write(&f, body).unwrap();
            trash(std::slice::from_ref(&f)).unwrap();
            assert!(!f.exists());
            let name = if i == 0 { "my formation.formation.js".to_string() } else { "my formation.formation.2.js".to_string() };
            assert_eq!(std::fs::read_to_string(bin.join("files").join(&name)).unwrap(), *body);
            let info = std::fs::read_to_string(bin.join("info").join(format!("{}.trashinfo", name))).unwrap();
            assert!(info.starts_with("[Trash Info]\nPath=/") && info.contains("my%20formation.formation.js\nDeletionDate=20"), "{}", info);
        }
        let secret = dir.join("secret");
        std::fs::write(&secret, "x").unwrap();
        std::os::unix::fs::symlink(&secret, dir.join("link.png")).unwrap();
        assert!(trash(&[dir.join("link.png")]).is_err());
        assert!(secret.exists() && dir.join("link.png").exists());
        unsafe { std::env::remove_var("XDG_DATA_HOME") };
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    #[test]
    fn what_stopped_imports_left_is_swept_up() {
        let dir = std::env::temp_dir().join(format!("omasim-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        // pid 1 is never omasim; this process is (as far as sweep cares) the caller.
        let gone = ["omasim-video-1-123", "omasim-import-1.txt", "omasim-still-1-x.png"];
        let kept = [format!("omasim-video-{}-5", std::process::id()), "omasim-stuck".into(), "other-1".into()];
        for f in gone.iter().map(|s| s.to_string()).chain(kept.iter().cloned()) {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        std::fs::create_dir(dir.join("omasim-image-1")).unwrap();
        std::fs::write(dir.join("omasim-image-1/pic.png"), b"x").unwrap();
        sweep(&dir);
        for f in gone.iter().map(|s| s.to_string()).chain(["omasim-image-1".into()]) {
            assert!(!dir.join(&f).exists(), "{}", f);
        }
        for f in &kept {
            assert!(dir.join(f).exists(), "{}", f);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_new_never_writes_through_a_link() {
        let dir = std::env::temp_dir().join(format!("omasim-writenew-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let path = dir.join("planted");
        std::os::unix::fs::symlink(&victim, &path).unwrap();
        assert!(write_new(&path, b"new").is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        let fresh = dir.join("fresh");
        write_new(&fresh, b"new").unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
