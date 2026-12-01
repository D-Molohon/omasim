//! Where windows are, so the wallpaper can be darkened behind them.
//!
//! Omarchy's glass makes terminals see-through. With Hyprland's blur off while the
//! wallpaper moves (see blur.rs), moving particles behind text make it hard to read, and a
//! terminal's own opacity can't be raised at runtime (foot reads it once, and Hyprland can
//! only lower opacity). So Omasim darkens its own drawing under each window on screen,
//! which reads like a more opaque window.

use crate::colors::{hyprland_socket, request};
use serde_json::Value;
use std::collections::HashMap;

/// Each monitor's visible windows, as (x0, y0, x1, y1) in its logical coordinates, and
/// Hyprland's corner rounding.
#[derive(Clone, Default, PartialEq)]
pub struct Windows {
    pub by_monitor: HashMap<String, Vec<[f32; 4]>>,
    pub rounding: f32,
}

fn query(what: &str) -> Option<Value> {
    let reply = request(
        &hyprland_socket(".socket.sock")?,
        format!("j/{}", what).as_bytes(),
    )?;
    serde_json::from_slice(&reply).ok()
}

thread_local! {
    /// Hyprland's corner rounding, asked once and again after each config reload (see
    /// `forget_rounding`), rather than on every look at the windows (twice a second).
    static ROUNDING: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) };
}

/// Hyprland's config was reloaded: its rounding may have changed.
pub fn forget_rounding() {
    ROUNDING.with(|r| r.set(None));
}

pub fn visible() -> Option<Windows> {
    let monitors = query("monitors")?;
    let clients = query("clients")?;
    let rounding = ROUNDING.with(|r| r.get()).unwrap_or_else(|| {
        let v = query("getoption decoration:rounding")
            .and_then(|v| v.get("int")?.as_f64())
            .unwrap_or(0.0) as f32;
        ROUNDING.with(|r| r.set(Some(v)));
        v
    });
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let ws = |v: &Value, k: &str| {
        v.get(k)
            .and_then(|w| w.get("id"))
            .and_then(Value::as_i64)
            .unwrap_or(0)
    };
    let mut by_monitor = HashMap::new();
    for m in monitors.as_array()? {
        let Some(name) = m.get("name").and_then(Value::as_str) else {
            continue;
        };
        let (mx, my) = (num(m, "x"), num(m, "y"));
        let (active, special) = (ws(m, "activeWorkspace"), ws(m, "specialWorkspace"));
        let mut rects = vec![];
        for c in clients.as_array()? {
            let shown = c.get("mapped").and_then(Value::as_bool).unwrap_or(false)
                && !c.get("hidden").and_then(Value::as_bool).unwrap_or(false);
            let w = ws(c, "workspace");
            if !shown || (w != active && (special == 0 || w != special)) {
                continue;
            }
            let (Some(at), Some(size)) = (
                c.get("at").and_then(Value::as_array),
                c.get("size").and_then(Value::as_array),
            ) else {
                continue;
            };
            let (x, y) = (
                at.first().and_then(Value::as_f64).unwrap_or(0.0) - mx,
                at.get(1).and_then(Value::as_f64).unwrap_or(0.0) - my,
            );
            let (w, h) = (
                size.first().and_then(Value::as_f64).unwrap_or(0.0),
                size.get(1).and_then(Value::as_f64).unwrap_or(0.0),
            );
            if w > 0.0 && h > 0.0 {
                rects.push([x as f32, y as f32, (x + w) as f32, (y + h) as f32]);
            }
        }
        by_monitor.insert(name.to_string(), rects);
    }
    Some(Windows {
        by_monitor,
        rounding,
    })
}
