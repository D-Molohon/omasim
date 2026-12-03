//! Records what this binary was built with, for `omasim version`: the Rust compiler, and
//! the exact version of each crate it uses directly (from Cargo.lock, which pins them).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=Cargo.lock");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let v = std::process::Command::new(rustc)
        .arg("-V")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_default();
    println!("cargo:rustc-env=OMASIM_RUSTC={}", v.trim());

    let toml = std::fs::read_to_string("Cargo.toml").unwrap_or_default();
    let lock = std::fs::read_to_string("Cargo.lock").unwrap_or_default();
    let mut direct = Vec::new();
    let mut inside = false;
    for line in toml.lines() {
        if line.starts_with('[') {
            inside = line.trim() == "[dependencies]";
        } else if inside && let Some((name, _)) = line.split_once(" = ") {
            direct.push(name.trim().to_string());
        }
    }
    let mut crates = Vec::new();
    let mut lines = lock.lines();
    while let Some(line) = lines.next() {
        if let Some(name) = line.strip_prefix("name = \"").and_then(|n| n.strip_suffix('"'))
            && direct.iter().any(|d| d == name)
            && let Some(v) = lines.next().and_then(|l| l.strip_prefix("version = \"")).and_then(|v| v.strip_suffix('"'))
        {
            crates.push(format!("{} {}", name, v));
        }
    }
    println!("cargo:rustc-env=OMASIM_CRATES={}", crates.join(", "));
}
