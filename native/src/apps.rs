//! Auto performance mode: which running programs turn it on.
//!
//! The list lives in omasim.toml as one string, in order, with `!` marking an app that is
//! listed but switched off: `performance_apps = "Steam, Battle.net, !Minecraft, Lutris"`.
//! Programs are found by scanning /proc every couple of seconds: a few hundred small
//! reads, a millisecond or two.

/// Listed out of the box.
pub const DEFAULT: &str = "Steam, Battle.net, Minecraft";

#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub name: String,
    pub on: bool,
}

pub fn parse(s: &str) -> Vec<App> {
    let mut out: Vec<App> = vec![];
    for part in s.split(',') {
        let part = part.trim();
        let (on, name) = match part.strip_prefix('!') {
            Some(n) => (false, n.trim()),
            None => (true, part),
        };
        if !name.is_empty() && !out.iter().any(|a| a.name.eq_ignore_ascii_case(name)) {
            out.push(App {
                name: name.to_string(),
                on,
            });
        }
    }
    out
}

pub fn format(apps: &[App]) -> String {
    apps.iter()
        .map(|a| {
            if a.on {
                a.name.clone()
            } else {
                format!("!{}", a.name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The longest program name, and the most programs, listed.
pub const MAX_NAME: usize = 64;
pub const MAX_APPS: usize = 64;

/// A name someone typed, or why it can't be one.
pub fn valid_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("type the program's name".into());
    }
    // It's written into config.toml inside a quoted string: no quote, backslash or
    // control character can end that string early or break the file.
    if name.starts_with('!') || name.contains([',', '"', '#', '\\']) || name.chars().any(char::is_control) {
        return Err("a program name can't contain , \" # \\ or control characters, or start with !".into());
    }
    if name.chars().count() > MAX_NAME {
        return Err(format!("a program name is at most {} characters", MAX_NAME));
    }
    Ok(name.to_string())
}

/// One running process, as much of it as matching needs (all lowercase).
pub struct Proc {
    comm: String,
    /// The program's name: argv[0], and any argument naming a Windows program (Wine and
    /// Proton run `Battle.net.exe` as an argument), without folders or `.exe`.
    exes: Vec<String>,
    /// Whether its command line names Minecraft's main class (kept as a bool, not the
    /// command line: any process's can be megabytes).
    minecraft: bool,
}

fn program(path: &str) -> String {
    let base = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_lowercase();
    base.strip_suffix(".exe").map(String::from).unwrap_or(base)
}

impl Proc {
    pub fn new(comm: &str, argv: &[&str]) -> Proc {
        let mut exes = vec![];
        if let Some(a0) = argv.first() {
            exes.push(program(a0));
        }
        exes.extend(
            argv.iter()
                .skip(1)
                .filter(|a| a.to_lowercase().ends_with(".exe"))
                .take(16)
                .map(|a| program(a)),
        );
        Proc {
            comm: program(comm.trim()),
            exes,
            minecraft: argv.iter().any(|a| a.to_lowercase().contains("net.minecraft")),
        }
    }
}

/// Every process but Omasim's own: the processes running, kept between scans: only new ones are read (their name and
/// command line, two files each in /proc), which is most of a scan's cost with a few
/// hundred processes. A process that starts another program in its place (exec) keeps
/// its number: a new process is read again at the next scan (a launcher's child is
/// often caught between fork and exec, still under its parent's name), and everything
/// every `REFRESH` scans.
#[derive(Default)]
pub struct Processes {
    /// What each process was found to be, and whether it has been read at two scans.
    by_pid: std::collections::HashMap<u32, (Option<Proc>, bool)>,
    scans: u32,
}

impl Processes {
    /// Scans between full rereads: a minute at the daemon's two seconds.
    pub const REFRESH: u32 = 30;

    /// Looks again: new processes are read, ended ones dropped.
    pub fn scan(&mut self) {
        self.scans += 1;
        if self.scans >= Self::REFRESH {
            self.scans = 0;
            self.by_pid.clear();
        }
        let me = std::process::id();
        // Our own user, as /proc shows it (its folders belong to their process's user).
        let Ok(uid) = std::fs::metadata("/proc/self").map(|m| std::os::unix::fs::MetadataExt::uid(&m)) else {
            self.by_pid.clear();
            return;
        };
        let Ok(rd) = std::fs::read_dir("/proc") else {
            self.by_pid.clear();
            return;
        };
        let mut live = std::collections::HashSet::new();
        for e in rd.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            live.insert(pid);
            if pid == me || self.by_pid.get(&pid).is_some_and(|(_, settled)| *settled) {
                continue;
            }
            let settled = self.by_pid.contains_key(&pid);
            // Only the user's own processes: another user's program has no say in this
            // session's performance mode.
            let ours = std::os::unix::fs::MetadataExt::uid(&match e.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            }) == uid;
            let p = std::fs::read_to_string(e.path().join("comm")).ok().filter(|c| ours && c.trim() != "omasim").map(|comm| {
                // At most 1 MB of a command line (a Java classpath can be long; a hostile
                // one could be far longer).
                let mut raw = vec![];
                if let Ok(f) = std::fs::File::open(e.path().join("cmdline")) {
                    let _ = std::io::Read::read_to_end(&mut std::io::Read::take(f, 1 << 20), &mut raw);
                }
                let text = String::from_utf8_lossy(&raw);
                let argv: Vec<&str> = text.split('\0').filter(|s| !s.is_empty()).collect();
                Proc::new(&comm, &argv)
            });
            self.by_pid.insert(pid, (p, settled));
        }
        self.by_pid.retain(|pid, _| live.contains(pid));
    }

    /// The processes found by the last scan.
    pub fn list(&self) -> impl Iterator<Item = &Proc> + Clone {
        self.by_pid.values().filter_map(|(p, _)| p.as_ref())
    }
}

/// Whether a process is this app: its program is named that, or starts with the name
/// and a separator ("Battle.net Launcher", "minecraft-launcher"). The kernel cuts
/// process names to 15 characters, so a long name matches its first 15 too.
pub fn matches(name: &str, p: &Proc) -> bool {
    let n = name.trim().to_lowercase();
    let n = n.strip_suffix(".exe").unwrap_or(&n);
    if n.is_empty() {
        return false;
    }
    let named = |prog: &str| {
        prog == n
            || prog
                .strip_prefix(n)
                .is_some_and(|rest| rest.starts_with([' ', '-', '_', '.']))
    };
    let cut: String = n.chars().take(15).collect();
    if named(&p.comm) || (n.len() > 15 && p.comm == cut) || p.exes.iter().any(|e| named(e)) {
        return true;
    }
    // Minecraft is a Java program: the game itself, and the popular launchers.
    if n == "minecraft" {
        return p.minecraft
            || ["prismlauncher", "multimc", "atlauncher"]
                .iter()
                .any(|l| named_as(l, p));
    }
    false
}

fn named_as(prog: &str, p: &Proc) -> bool {
    p.comm == prog || p.exes.iter().any(|e| e == prog)
}

/// The switched-on apps that are running now.
pub fn running<'a>(apps: &[App], procs: impl Iterator<Item = &'a Proc> + Clone) -> Vec<String> {
    apps.iter()
        .filter(|a| a.on && procs.clone().any(|p| matches(&a.name, p)))
        .map(|a| a.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processes_are_kept_between_scans() {
        // A program started after a scan is found by the next one, and gone once it ends.
        let mut seen = Processes::default();
        seen.scan();
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let sleeping = |s: &Processes| s.by_pid.get(&child.id()).is_some_and(|(p, _)| p.as_ref().is_some_and(|p| p.comm == "sleep"));
        assert!(!sleeping(&seen));
        // It may be caught before its exec, under the test's own name: the scan after reads
        // it again, by when it's surely `sleep`.
        seen.scan();
        std::thread::sleep(std::time::Duration::from_millis(200));
        seen.scan();
        assert!(sleeping(&seen));
        assert!(running(&[App { name: "sleep".into(), on: true }], seen.list()) == vec!["sleep".to_string()]);
        child.kill().unwrap();
        child.wait().unwrap();
        seen.scan();
        assert!(!seen.by_pid.contains_key(&child.id()));
        // Every REFRESH scans, everything is read again (a process can exec another program).
        for _ in 0..Processes::REFRESH {
            seen.scan();
        }
        assert!(seen.scans < Processes::REFRESH);
    }

    #[test]
    fn list_round_trips() {
        let a = parse("Steam, Battle.net, !Minecraft, steam,  Lutris ");
        assert_eq!(a.len(), 4);
        assert!(!a[2].on);
        assert_eq!(format(&a), "Steam, Battle.net, !Minecraft, Lutris");
        assert!(valid_name("Hollow Knight").is_ok());
        assert!(valid_name("a,b").is_err());
    }

    #[test]
    fn finds_programs() {
        let steam = Proc::new(
            "steam",
            &[
                "/home/u/.local/share/Steam/ubuntu12_32/steam",
                "-srt-logger-opened",
            ],
        );
        let helper = Proc::new("steamwebhelper", &["./steamwebhelper", "--type=gpu"]);
        let bnet = Proc::new(
            "Battle.net.exe",
            &["C:\\Program Files (x86)\\Battle.net\\Battle.net.exe"],
        );
        let launcher = Proc::new(
            "wine64-preload",
            &[
                "/usr/bin/wine64",
                "C:\\Program Files (x86)\\Battle.net\\Battle.net Launcher.exe",
            ],
        );
        let mc = Proc::new(
            "java",
            &[
                "/usr/lib/jvm/java-21/bin/java",
                "-Xmx2G",
                "net.minecraft.client.main.Main",
            ],
        );
        let editor = Proc::new("nvim", &["nvim", "steam", "notes-minecraft.txt"]);
        assert!(matches("Steam", &steam));
        assert!(!matches("Steam", &helper));
        assert!(matches("Battle.net", &bnet));
        assert!(matches("Battle.net", &launcher));
        assert!(matches("Minecraft", &mc));
        assert!(!matches("Steam", &editor) && !matches("Minecraft", &editor));
        let apps = parse("Steam, !Minecraft");
        assert_eq!(running(&apps, [steam, mc].iter()), vec!["Steam".to_string()]);
    }
}
