//! The battery's charge, for switching to performance mode when it runs low.

/// The charge (0 to 100, averaged over the batteries) and whether the machine is running
/// on it (no charger).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    pub percent: f64,
    pub discharging: bool,
}

/// None on a machine without a battery: a desktop, where the only power supplies are
/// the mains and perhaps a wireless mouse or keyboard (scope "Device"), which aren't the
/// machine's own.
pub fn read() -> Option<Reading> {
    read_in(std::path::Path::new("/sys/class/power_supply"))
}

fn read_in(root: &std::path::Path) -> Option<Reading> {
    let dir = std::fs::read_dir(root).ok()?;
    let (mut sum, mut n, mut discharging, mut mains) = (0.0, 0, false, false);
    for e in dir.flatten() {
        let p = e.path();
        let get = |f: &str| {
            std::fs::read_to_string(p.join(f))
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        match get("type").as_str() {
            "Battery" if get("scope") != "Device" => {
                if let Ok(c) = get("capacity").parse::<f64>() {
                    sum += c;
                    n += 1;
                }
                discharging |= get("status") == "Discharging";
            }
            "Mains" => mains |= get("online") == "1",
            _ => {}
        }
    }
    (n > 0).then(|| Reading {
        percent: sum / n as f64,
        discharging: discharging && !mains,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supply(root: &std::path::Path, name: &str, files: &[(&str, &str)]) {
        let d = root.join(name);
        std::fs::create_dir_all(&d).unwrap();
        for (f, v) in files {
            std::fs::write(d.join(f), format!("{}\n", v)).unwrap();
        }
    }

    #[test]
    fn desktop_has_no_battery() {
        let root = std::env::temp_dir().join(format!("omasim-battery-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // The mains and a wireless mouse's battery: no reading.
        supply(&root, "AC", &[("type", "Mains"), ("online", "1")]);
        supply(
            &root,
            "hidpp_battery_0",
            &[
                ("type", "Battery"),
                ("scope", "Device"),
                ("capacity", "5"),
                ("status", "Discharging"),
            ],
        );
        assert_eq!(read_in(&root), None);
        // No power_supply folder at all (a VM, a container): no reading either.
        assert_eq!(read_in(&root.join("missing")), None);
        // A laptop's own battery, unplugged: a reading.
        supply(&root, "AC", &[("type", "Mains"), ("online", "0")]);
        supply(
            &root,
            "BAT0",
            &[
                ("type", "Battery"),
                ("capacity", "40"),
                ("status", "Discharging"),
            ],
        );
        assert_eq!(
            read_in(&root),
            Some(Reading {
                percent: 40.0,
                discharging: true
            })
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
