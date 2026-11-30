//! The battery's charge, for switching to performance mode when it runs low.

/// The charge (0 to 100, averaged over the batteries) and whether the machine is running
/// on it (no charger).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    pub percent: f64,
    pub discharging: bool,
}

/// None on a machine without a battery.
pub fn read() -> Option<Reading> {
    let dir = std::fs::read_dir("/sys/class/power_supply").ok()?;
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
