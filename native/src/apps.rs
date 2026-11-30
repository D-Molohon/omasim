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

/// A name someone typed, or why it can't be one.
pub fn valid_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("type the program's name".into());
    }
    if name.starts_with('!') || name.contains([',', '"', '#', '\n']) {
        return Err("a program name can't contain , \" # or start with !".into());
    }
    Ok(name.to_string())
}

/// One running process, as much of it as matching needs (all lowercase).
pub struct Proc {
    comm: String,
    /// The program's name: argv[0], and any argument naming a Windows program (Wine and
    /// Proton run `Battle.net.exe` as an argument), without folders or `.exe`.
    exes: Vec<String>,
    cmdline: String,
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
                .map(|a| program(a)),
        );
        Proc {
            comm: program(comm.trim()),
            exes,
            cmdline: argv.join(" ").to_lowercase(),
        }
    }
}

/// Every process but Omasim's own.
pub fn processes() -> Vec<Proc> {
    let me = std::process::id();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return vec![];
    };
    rd.flatten()
        .filter_map(|e| {
            let pid: u32 = e.file_name().to_str()?.parse().ok()?;
            if pid == me {
                return None;
            }
            let comm = std::fs::read_to_string(e.path().join("comm")).ok()?;
            if comm.trim() == "omasim" {
                return None;
            }
            let raw = std::fs::read(e.path().join("cmdline")).unwrap_or_default();
            let text = String::from_utf8_lossy(&raw);
            let argv: Vec<&str> = text.split('\0').filter(|s| !s.is_empty()).collect();
            Some(Proc::new(&comm, &argv))
        })
        .collect()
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
        return p.cmdline.contains("net.minecraft")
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
pub fn running(apps: &[App], procs: &[Proc]) -> Vec<String> {
    apps.iter()
        .filter(|a| a.on && procs.iter().any(|p| matches(&a.name, p)))
        .map(|a| a.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(running(&apps, &[steam, mc]), vec!["Steam".to_string()]);
    }
}
