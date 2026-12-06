//! The daemon's Wayland side. One wallpaper surface per monitor on the layer-shell bottom
//! layer (click-through), and while the screensaver runs, one overlay surface per monitor
//! above everything plus a hidden 1x1 window carrying Omarchy's screensaver app id (older
//! Omarchy idle services tracked the screensaver by that window; 4.6.0's doesn't, and Omasim
//! is started by it another way: saver.rs).
//!
//! The wallpaper and the screensaver share a simulation: each frame is simulated once and
//! drawn to whichever surfaces are showing, at their own opacity. That's why the
//! screensaver can fade in over exactly what the wallpaper shows, and why waking from it
//! is a 0.2 s fade with nothing to catch up.
//!
//! Several monitors mirror one simulation by default. The largest one leads: its
//! renderer simulates, draws the scene and bloom at its resolution, and paces the frames;
//! every other monitor gets just the final pass, showing the middle of the scene cropped
//! to its own shape. With `screens = "independent"` each monitor runs its own simulation
//! and can show a formation of its own. Monitors come and go at any time: the renderer
//! moves to whichever monitor leads.
//!
//! Frames are drawn on every Nth display refresh (N = refresh / fps, rounded). Each frame
//! asks, with its own commit, to be told the refresh it was shown on (presentation
//! feedback). The next is drawn a quarter of a refresh after that and presented with the
//! time it may be shown from (VK_EXT_present_timing, in FIFO mode, which Mesa passes on
//! as a commit timestamp), so the compositor shows it exactly N refreshes after the
//! last. One commit per frame: asking for a frame callback with an empty commit of its
//! own made Hyprland composite the whole screen for it too, twice per frame. A surface
//! that isn't shown (a fullscreen window over it) gets no feedback and draws nothing.
//!
//! Frame callbacks pace instead (a frame drawn when the compositor asks, with an empty
//! commit in between at 30 fps): without present timing, when drawing on every refresh,
//! while the screensaver fades in, and for a while after a frame came a refresh late.
//! Hyprland holds a timed commit until the time, then composites: another window's
//! composite just before can take that refresh. That happens while other windows
//! animate, which composite every refresh anyway, so the empty commits cost little then;
//! on a quiet desktop, where they'd double the composites, timed frames come on time.
//! When the compositor stops sending callbacks (the surface is hidden) or Omasim is
//! paused, nothing runs at all.

use crate::camera::Camera;
use crate::daemon::{self, State};
use crate::gpu::{FrameParams, Renderer};
use crate::vk::{Gpu, Swapchain};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData},
    delegate_registry,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{
            EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        calloop_wayland_source::WaylandSource,
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{Capability, SeatHandler, SeatState},
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use std::ffi::c_void;
use std::io::Write;
use std::os::unix::net::UnixListener;
use std::rc::Rc;
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, Proxy, QueueHandle, WEnum,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_region, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::WpPresentation, wp_presentation_feedback::WpPresentationFeedback,
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

/// Refreshes per frame for a frame-rate cap: at least one (a monitor never draws more often
/// than it refreshes), and a whole number when it's within 2% of one, so a rate meant to
/// divide the refresh (55 on a 164.999 Hz monitor) keeps perfectly even frames.
fn frame_rate(hz: f64, fps: f64) -> f64 {
    let r = (hz / fps.max(1.0)).max(1.0);
    if (r - r.round()).abs() < 0.02 * r { r.round() } else { r }
}

/// The next frame's interval in whole refreshes for `rate` refreshes a frame, carrying the
/// remainder in `phase`: 2.75 gives 3, 3, 3, 2, ... (averaging 2.75), 3.0 gives 3 always.
fn next_interval(rate: f64, phase: &mut f64) -> u32 {
    *phase += rate;
    let n = phase.floor().max(1.0);
    *phase -= n;
    n as u32
}


struct Surf {
    // Declared first so it's dropped before the Wayland surface it draws to.
    swap: Swapchain,
    layer: LayerSurface,
    size: (u32, u32), // logical
    configured: bool,
    /// Lets the buffer be the monitor's real resolution under fractional scaling (a
    /// 1.5x display otherwise gets a 2x buffer the compositor shrinks: 78% more pixels).
    viewport: Option<WpViewport>,
    /// Fading in from black (a wallpaper surface that just appeared), and since its
    /// first frame.
    fade: bool,
    shown: Option<Instant>,
    /// An overlay that takes neither the keyboard nor the pointer: the lock's fade, which
    /// must never stand between the lock and its input.
    quiet: bool,
}

impl Surf {
    /// This frame's opacity: 0 on the first frame (black, covering the still the
    /// moment the surface shows), then up to 1 over the fade.
    fn opacity(&mut self, now: Instant) -> f32 {
        if !self.fade {
            return 1.0;
        }
        let since = *self.shown.get_or_insert(now);
        let t = (now - since).as_secs_f64();
        if t >= daemon::WALL_FADE_IN {
            self.fade = false;
            return 1.0;
        }
        daemon::wall_fade(t) as f32
    }
}

impl Drop for Surf {
    fn drop(&mut self) {
        if let Some(v) = self.viewport.take() {
            v.destroy();
        }
    }
}

struct Head {
    output: wl_output::WlOutput,
    /// The connector name ("eDP-1", "HDMI-A-1"), for per-screen formations.
    name: String,
    wall: Option<Surf>,
    over: Option<Surf>,
    renderer: Option<Renderer>,
    /// What the probe on its way was asked for: the bar's palette, the window borders.
    probe_for: (bool, bool),
    /// The lock still this screen last made (`State::lock_still_wanted`).
    still_seq: u64,
    loaded_gen: u64,
    /// The formation showing (its name), so reloading it (a setting changed) keeps the
    /// camera where it had turned to and the formation's clock.
    loaded_name: Option<String>,
    camera: Camera,
    cam_opts: (f64, f64, Option<f64>, f64),
    last: Option<Instant>,
    anim: f64,
    /// Refreshes until this frame: whole, each frame's own (see `rate`).
    every: u32,
    /// Refreshes per frame wanted (refresh / fps, at least 1). A rate that doesn't divide
    /// the refresh (60 fps on 165 Hz: 2.75) alternates whole intervals (3, 3, 3, 2) that
    /// average to it; `phase` carries the remainder from frame to frame.
    rate: f64,
    phase: f64,
    refresh_mhz: i32,
    /// Share of the screen's resolution rendered (performance mode lowers it).
    render_scale: f64,
    scale: i32,
    /// The monitor's mode size and logical size, for the real pixel size of a surface.
    mode: (i32, i32),
    logical: (i32, i32),
    /// A frame callback or presentation feedback is on its way.
    cb_pending: bool,
    /// When the last frame was shown (CLOCK_MONOTONIC ns) and the refresh period (ns).
    shown_at: Option<(u64, f64)>,
    /// The refresh the last frame was presented for.
    intended: Option<u64>,
    timer: Option<RegistrationToken>,
    /// Frame callbacks pace until then, after a timed frame came late; the wait doubles
    /// (5 s to 2 min) each time, and resets after a minute of timed frames on time.
    untimed: Option<(Instant, u64)>,
    timed_since: Option<Instant>,
}

impl Head {
    fn driver(&self) -> Option<&Surf> {
        match &self.over {
            Some(o) if o.configured => Some(o),
            _ => self.wall.as_ref().filter(|w| w.configured),
        }
    }
    fn physical(&self, s: &Surf) -> (u32, u32) {
        if s.viewport.is_some() && self.logical.0 > 0 && self.logical.1 > 0 && self.mode.0 > 0 {
            // The viewport stretches whatever size this is over the screen, so performance
            // mode's reduced resolution is just a smaller buffer.
            let k = self.render_scale;
            let w = (s.size.0 as f64 * self.mode.0 as f64 / self.logical.0 as f64 * k) as u32;
            let h = (s.size.1 as f64 * self.mode.1 as f64 / self.logical.1 as f64 * k) as u32;
            return (w.max(1), h.max(1));
        }
        (s.size.0 * self.scale as u32, s.size.1 * self.scale as u32)
    }
    /// Something will call us back for this head: a frame callback or the pacing timer.
    fn alive(&self) -> bool {
        self.cb_pending || self.timer.is_some()
    }
}

struct App {
    /// When the daemon started (renderers made after the first few seconds start settled).
    started: Instant,
    /// Performance mode's still went up in place of the wallpaper (see `sync`).
    after_still: bool,
    conn: Connection,
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    xdg: XdgShell,
    shm: Shm,
    viewporter: Option<WpViewporter>,
    /// Keeps the session awake while media plays (`State::stay_awake`): an idle inhibitor
    /// on one wallpaper surface, which Hyprland honours while that surface is shown.
    idle_inhibit: Option<ZwpIdleInhibitManagerV1>,
    inhibitor: Option<(ZwpIdleInhibitorV1, wayland_client::protocol::wl_surface::WlSurface)>,
    /// A one-pixel transparent surface that holds the inhibitor when no wallpaper surface
    /// is up (performance mode's still, a theme that isn't live), and whether it's mapped.
    wake: Option<(LayerSurface, bool)>,
    /// When frames reach the screen, for pacing (see the module notes); with the GPU's
    /// present timing, or else frame callbacks pace.
    presentation: Option<WpPresentation>,
    handle: LoopHandle<'static, App>,
    /// The Vulkan device: closed whenever nothing is drawn (performance mode, a theme that
    /// isn't live) so it holds no GPU memory, and opened again when drawing starts.
    gpu: Option<Rc<Gpu>>,
    /// The `gpu` setting `gpu` was opened for: when the setting changes, the device is
    /// closed and opened again on the GPU it now names.
    gpu_for: String,
    heads: Vec<Head>,
    tracker: Option<(Window, bool)>,
    pool: Option<SlotPool>,
    keyboards: Vec<wl_keyboard::WlKeyboard>,
    pointers: Vec<wl_pointer::WlPointer>,
    state: State,
    ticks: u64,
    /// Windows on screen, for darkening the wallpaper behind them (see windows.rs).
    windows: crate::windows::Windows,
    windows_stale: bool,
}

/// The longest command line read from the control socket (the longest real one is a
/// path, so this is far more than any needs).
const CONTROL_LINE_MAX: usize = 64 << 10;
/// The answer to a line past `CONTROL_LINE_MAX`, which is never run.
const TOO_LONG: &[u8] = b"{\"error\":\"that command is too long (64 KiB at most): not run\"}\n";
/// How long a control client has to send its line before it's dropped.
const CONTROL_WAIT: Duration = Duration::from_secs(2);

/// Writers still handing over a long reply to a client that reads slowly, and the most
/// there may be at once.
/// Replies up to this size are written at once (a Unix socket buffers far more).
const SMALL_REPLY: usize = 16 << 10;
static SLOW_WRITERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const MAX_SLOW_WRITERS: usize = 16;
/// How long a slow client gets for the rest of its reply.
const SLOW_WRITE: Duration = Duration::from_secs(5);

/// Sends a reply without ever making the frame loop wait: as much as the socket takes
/// now, and the rest from a short-lived thread with a deadline (a client that never reads
/// can't stall the wallpaper). Past `MAX_SLOW_WRITERS` such clients, the rest is dropped.
fn answer(stream: &std::os::unix::net::UnixStream, mut reply: Vec<u8>) {
    use std::sync::atomic::Ordering;
    // A reply this small always fits the socket's buffer and is written at once. A larger
    // one may need a writer, so it gets one before a byte goes out, or a short "busy"
    // instead: never the start of a reply cut off.
    let small = reply.len() <= SMALL_REPLY;
    let reserved = !small && SLOW_WRITERS.fetch_add(1, Ordering::SeqCst) < MAX_SLOW_WRITERS;
    if !small && !reserved {
        SLOW_WRITERS.fetch_sub(1, Ordering::SeqCst);
        reply = b"{\"error\":\"omasim is busy answering other clients; try again\"}\n".to_vec();
    }
    let release = || {
        if reserved {
            SLOW_WRITERS.fetch_sub(1, Ordering::SeqCst);
        }
    };
    let mut sent = 0;
    while sent < reply.len() {
        match (&*stream).write(&reply[sent..]) {
            Ok(0) => break,
            Ok(n) => sent += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => break,
        }
    }
    if sent == reply.len() || !reserved {
        release();
        return;
    }
    let Ok(stream) = stream.try_clone() else {
        release();
        return;
    };
    // A thread that can't be made drops the rest of the reply, never the daemon.
    let spawned = std::thread::Builder::new().spawn(move || {
        let end = std::time::Instant::now() + SLOW_WRITE;
        let _ = stream.set_nonblocking(false);
        let mut rest = &reply[sent..];
        while !rest.is_empty() {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() || stream.set_write_timeout(Some(left)).is_err() {
                break;
            }
            match (&stream).write(rest) {
                Ok(0) | Err(_) => break,
                Ok(n) => rest = &rest[n..],
            }
        }
        SLOW_WRITERS.fetch_sub(1, Ordering::SeqCst);
    });
    if spawned.is_err() {
        release();
    }
}

/// Reads one command from a control socket client without blocking the frame loop: the
/// bytes are gathered as they arrive, the command runs once its line is complete, and a
/// client that sends nothing, or too much, is dropped without ever holding up a frame.
fn control_client(handle: &LoopHandle<'static, App>, stream: std::os::unix::net::UnixStream) {
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let mut line: Vec<u8> = Vec::new();
    let token = handle.insert_source(
        Generic::new(stream, Interest::READ, Mode::Level),
        move |_, stream, app: &mut App| {
            let mut buf = [0u8; 4096];
            loop {
                match std::io::Read::read(&mut &**stream, &mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        line.extend_from_slice(&buf[..n]);
                        if line.contains(&b'\n') {
                            break;
                        }
                        if line.len() > CONTROL_LINE_MAX {
                            answer(stream, TOO_LONG.to_vec());
                            return Ok(PostAction::Remove);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        return Ok(PostAction::Continue);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return Ok(PostAction::Remove),
                }
            }
            // The whole line (or the client closed its end): run it and answer. A line
            // past the cap is refused whole, never run cut short.
            let end = line.iter().position(|&b| b == b'\n').unwrap_or(line.len());
            if end > CONTROL_LINE_MAX {
                answer(stream, TOO_LONG.to_vec());
                return Ok(PostAction::Remove);
            }
            let cmd = String::from_utf8_lossy(&line[..end]).trim().to_string();
            if !cmd.is_empty() {
                let reply = app.state.command(&cmd) + "\n";
                answer(stream, reply.into_bytes());
            }
            Ok(PostAction::Remove)
        },
    );
    if let Ok(token) = token {
        let h = handle.clone();
        // Removing a source that already finished does nothing (tokens are versioned).
        let _ = handle.insert_source(Timer::from_duration(CONTROL_WAIT), move |_, _, _| {
            h.remove(token);
            TimeoutAction::Drop
        });
    }
}

/// Starts the broker and confines the daemon (see `run_daemon`).
fn confine() {
    use std::path::{Path, PathBuf};
    let broker = match crate::broker::start() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("omasim: {e}; the daemon runs unconfined");
            return;
        }
    };
    let Some(private) = broker.parent().map(Path::to_path_buf) else { return };
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let config = crate::daemon::config_dir();
    // Made now, as it can't be later (`write_global` writes config.toml in it).
    let _ = std::fs::create_dir_all(&config);
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".cache"));
    // Its settings, its private runtime folder, temporary files, shared memory, and the
    // GPU drivers' compiled shaders.
    let write: Vec<PathBuf> = [config, private.clone(), "/tmp".into(), "/dev/shm".into()]
        .into_iter()
        .chain(["mesa_shader_cache", "mesa_shader_cache_db", "nvidia", "radv_builtin_shaders"].map(|d| cache.join(d)))
        .collect();
    // Files that are there: the GPU and /dev/null, and the process's own /proc files.
    let files = [Path::new("/dev"), Path::new("/proc")];
    let write: Vec<&Path> = write.iter().map(PathBuf::as_path).collect();
    match crate::paths::confine_daemon(&write, &files, &[&private]) {
        Ok(abi) if abi >= 9 => {}
        Ok(abi) => eprintln!(
            "omasim: confined to its own files, but this kernel's Landlock ({abi}) can't keep it from other programs' sockets (that takes Landlock 9)"
        ),
        Err(e) => eprintln!("omasim: couldn't confine the daemon ({e}); it goes through the broker anyway"),
    }
}

pub fn run_daemon(state_dir: std::path::PathBuf) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("wayland: {}", e))?;
    let (globals, queue) = registry_queue_init::<App>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<'static, App> =
        EventLoop::try_new().map_err(|e| e.to_string())?;
    WaylandSource::new(conn.clone(), queue)
        .insert(event_loop.handle())
        .map_err(|e| e.error.to_string())?;

    let gpu_for = daemon::configured_gpu();
    let gpu = Gpu::with_choice(Some(conn.backend().display_ptr() as *mut c_void), &gpu_for)?;
    crate::daemon::install_stuck_handler();

    // The control socket. A second daemon refuses to start rather than steal it.
    // It lives in a folder only this user can enter, and is itself 0600.
    let path = daemon::socket_path();
    let dir = path.parent().unwrap_or(std::path::Path::new("/"));
    if !daemon::is_private(dir) {
        return Err(format!(
            "{} isn't a private folder of yours (mode 0700), so the control socket can't go there",
            dir.display()
        ));
    }
    if std::os::unix::net::UnixStream::connect(&path).is_ok() {
        return Err("another omasim daemon is already running".into());
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(|e| format!("{}: {}", path.display(), e))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("{}: {}", path.display(), e))?;
    }
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let handle = event_loop.handle();
    event_loop
        .handle()
        .insert_source(
            Generic::new(listener, Interest::READ, Mode::Level),
            move |_, listener, _app: &mut App| {
                while let Ok((stream, _)) = listener.accept() {
                    control_client(&handle, stream);
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| e.to_string())?;
    // Hyprland's events: a config reload resets the blur that Omasim turns off while the
    // wallpaper moves (see blur.rs) and the border colours it sets.
    if let Some(stream) = crate::colors::hyprland_socket(".socket2.sock")
        .and_then(|p| std::os::unix::net::UnixStream::connect(p).ok())
    {
        let _ = stream.set_nonblocking(true);
        let mut pending = String::new();
        let events_qh = qh.clone();
        event_loop
            .handle()
            .insert_source(
                Generic::new(stream, Interest::READ, Mode::Level),
                move |_, stream, app: &mut App| {
                    let mut buf = [0u8; 4096];
                    loop {
                        match std::io::Read::read(&mut &**stream, &mut buf) {
                            Ok(0) => return Ok(PostAction::Remove),
                            Ok(n) => pending.push_str(&String::from_utf8_lossy(&buf[..n])),
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(_) => return Ok(PostAction::Remove),
                        }
                    }
                    let mut reloaded = false;
                    // The lock's layers, each event in order: two screens' fields can
                    // arrive in one read, and the lock's ready layer with the first field.
                    let mut lock_events: Vec<Option<bool>> = vec![];
                    let id = crate::daemon::layer_id();
                    let (field, ready) = (format!("omasim-lock-field-{id}"), format!("omasim-lock-ready-{id}"));
                    while let Some(end) = pending.find('\n') {
                        let line = &pending[..end];
                        // The lock screen plugin's field panel (see daemon.rs), named
                        // with this daemon's layer id.
                        match line.split_once(">>") {
                            Some(("openlayer", ns)) if ns == field => lock_events.push(Some(true)),
                            Some(("closelayer", ns)) if ns == field => lock_events.push(Some(false)),
                            Some(("openlayer", ns)) if ns == ready => lock_events.push(None),
                            _ => {}
                        }
                        let event = line.split(">>").next().unwrap_or("");
                        reloaded |= event == "configreloaded";
                        // Windows opening, closing, moving or changing workspace.
                        if event.contains("window")
                            || event.contains("workspace")
                            || matches!(
                                event,
                                "focusedmon" | "fullscreen" | "activespecial" | "configreloaded"
                            )
                        {
                            app.windows_stale = true;
                            crate::behind::layout_changed();
                            app.state.windows_changed();
                        }
                        pending.drain(..=end);
                    }
                    if reloaded {
                        crate::windows::forget_rounding();
                        app.state.hyprland_reloaded();
                    }
                    // Any lock event: the lock's fade over the windows starts or ends with them.
                    let fields_changed = !lock_events.is_empty();
                    for e in lock_events {
                        match e {
                            Some(open) => app.state.lock_panel_changed(open),
                            None => app.state.lock_surface_up(),
                        }
                    }
                    if fields_changed {
                        app.windows_stale = true;
                        app.sync(&events_qh);
                        let _ = app.conn.flush();
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| e.to_string())?;
    }
    // From here on the daemon reads what themes bring: first it confines itself, asking the
    // broker for what it then can't do itself (broker.rs, paths::confine_daemon). Without a
    // broker (it didn't start) it goes on unconfined, as before, and says so.
    confine();
    // Housekeeping every half second: backlight, theme changes, rotation, owe.
    let tick_qh = qh.clone();
    event_loop
        .handle()
        .insert_source(
            Timer::from_duration(Duration::from_millis(500)),
            move |_, _, app: &mut App| {
                app.ticks += 1;
                app.state.tick(app.ticks);
                app.sync_inhibitor(&tick_qh);
                // Floating windows move without an event: look again every tick.
                app.windows_stale = true;
                // Performance mode's still wakes a quarter as often.
                TimeoutAction::ToDuration(Duration::from_millis(if app.state.performance_still() {
                    2000
                } else {
                    500
                }))
            },
        )
        .map_err(|e| e.to_string())?;

    let mut app = App {
        started: Instant::now(),
        after_still: false,
        conn: conn.clone(),
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh).map_err(|e| e.to_string())?,
        layer_shell: LayerShell::bind(&globals, &qh).map_err(|e| e.to_string())?,
        xdg: XdgShell::bind(&globals, &qh).map_err(|e| e.to_string())?,
        shm: Shm::bind(&globals, &qh).map_err(|e| e.to_string())?,
        viewporter: globals
            .bind::<WpViewporter, _, _>(&qh, 1..=1, NoEvents)
            .ok(),
        idle_inhibit: globals
            .bind::<ZwpIdleInhibitManagerV1, _, _>(&qh, 1..=1, NoEvents)
            .ok(),
        inhibitor: None,
        wake: None,
        // Used only for timed frames, so only with a device that has present timing
        // (see `timed` in frame()); bound regardless, since another GPU may be chosen.
        presentation: globals
            .bind::<WpPresentation, _, _>(&qh, 1..=2, NoEvents)
            .ok(),

        handle: event_loop.handle(),
        gpu: Some(gpu),
        gpu_for,
        heads: vec![],
        tracker: None,
        pool: None,
        keyboards: vec![],
        pointers: vec![],
        state: State::new(state_dir),
        ticks: 0,
        windows: Default::default(),
        windows_stale: true,
    };
    app.note_gpu();
    loop {
        event_loop
            .dispatch(None, &mut app)
            .map_err(|e| e.to_string())?;
        app.sync(&qh);
        let _ = app.conn.flush();
    }
}

impl App {
    /// Tells the daemon's state which GPU is open, and which others there are.
    fn note_gpu(&mut self) {
        if let Some(g) = &self.gpu {
            self.state.gpus = g.all.clone();
            self.state.gpu_in_use = Some(g.info.id.clone());
            eprintln!("omasim: drawing with {} ({}, {})", g.info.name, g.info.kind, g.info.id);
        }
    }

    fn make_surf(
        &self,
        qh: &QueueHandle<Self>,
        output: &wl_output::WlOutput,
        overlay: bool,
    ) -> Option<Surf> {
        let gpu = self.gpu.clone()?;
        let surface = self.compositor.create_surface(qh);
        // The wallpaper's name carries the daemon's layer id (daemon::lock_rule lifts it
        // over the lock by that name).
        let (kind, ns) = if overlay {
            (Layer::Overlay, "omasim-screensaver".to_string())
        } else {
            (Layer::Bottom, format!("omasim-{}", crate::daemon::layer_id()))
        };
        let layer =
            self.layer_shell
                .create_layer_surface(qh, surface, kind, Some(ns), Some(output));
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_exclusive_zone(-1);
        // The screensaver takes the keyboard (a key ends it); the lock's fade takes nothing,
        // so it never stands between the lock and its keyboard.
        let lock_fade = self.state.saver.is_some_and(|s| !s.is_screensaver());
        layer.set_keyboard_interactivity(if overlay && !lock_fade {
            KeyboardInteractivity::Exclusive
        } else {
            KeyboardInteractivity::None
        });
        if !overlay || lock_fade {
            // Click-through: an empty input region.
            let region = self.compositor.wl_compositor().create_region(qh, NoEvents);
            layer.wl_surface().set_input_region(Some(&region));
            region.destroy();
        }
        layer.commit();
        let swap = Swapchain::new(
            &gpu,
            self.conn.backend().display_ptr() as *mut c_void,
            layer.wl_surface().id().as_ptr() as *mut c_void,
            overlay,
        )
        .inspect_err(|e| eprintln!("omasim: {}", e))
        .ok()?;
        let viewport = self
            .viewporter
            .as_ref()
            .map(|v| v.get_viewport(layer.wl_surface(), qh, NoEvents));
        Some(Surf {
            swap,
            layer,
            size: (0, 0),
            configured: false,
            viewport,
            fade: false,
            shown: None,
            quiet: !overlay || lock_fade,
        })
    }

    fn configure_surf(s: &mut Surf, scale: i32, physical: (u32, u32)) {
        match &s.viewport {
            Some(v) => {
                s.layer.wl_surface().set_buffer_scale(1);
                v.set_destination(s.size.0 as i32, s.size.1 as i32);
            }
            None => s.layer.wl_surface().set_buffer_scale(scale),
        }
        if let Err(e) = s.swap.configure(physical) {
            eprintln!("omasim: {}", e);
        }
    }

    /// A renderer for a screen. The first ones the daemon makes fly into the formation;
    /// later ones (after performance mode's still, a new monitor) start
    /// already in it, so nothing has to catch up.
    fn new_renderer(&self, size: (u32, u32), screen: &str) -> Option<Renderer> {
        let (_, ex, _) = self.state.view(screen)?;
        let mut r = Renderer::new(self.gpu.clone()?, ex.clone(), size.0, size.1)
            .inspect_err(|e| eprintln!("omasim: {}", e))
            .ok()?;
        if self.started.elapsed() > std::time::Duration::from_secs(5) {
            r.settle();
        }
        Some(r)
    }

    /// In mirror mode, the head running the one simulation: the one with the largest
    /// wallpaper (its resolution is the scene's). None when each monitor runs its own.
    fn leader(&self) -> Option<usize> {
        if !self.state.mirrored() || self.heads.is_empty() {
            return None;
        }
        let area = |h: &Head| {
            h.wall
                .as_ref()
                .filter(|w| w.configured)
                .map(|w| h.physical(w))
                .map(|(w, h)| w as u64 * h as u64)
                .unwrap_or(0)
        };
        let mut best = 0;
        for i in 1..self.heads.len() {
            if area(&self.heads[i]) > area(&self.heads[best]) {
                best = i;
            }
        }
        Some(best)
    }

    /// A monitor that only shows the leader's frames.
    fn follower(&self, i: usize) -> bool {
        self.leader().is_some_and(|l| l != i)
    }

    /// Brings surfaces and renderers in line with the daemon state after every event.
    /// Holds an idle inhibitor while the session should stay awake (media playing), on the
    /// first shown wallpaper surface; moves it if that surface goes (a monitor unplugged,
    /// the wallpaper dropped), and lets it go otherwise.
    fn sync_inhibitor(&mut self, qh: &QueueHandle<Self>) {
        let want = self.state.stay_awake(crate::daemon::MediaWatch::get().playing());
        let wall = self
            .heads
            .iter()
            .find_map(|h| h.wall.as_ref().filter(|w| w.configured))
            .map(|w| w.layer.wl_surface().clone());
        // No wallpaper up: a surface of its own, only while it's needed.
        if want && wall.is_none() {
            if self.wake.is_none() {
                let surface = self.compositor.create_surface(qh);
                let layer = self.layer_shell.create_layer_surface(qh, surface, Layer::Background, Some("omasim-wake"), None);
                layer.set_anchor(Anchor::TOP | Anchor::LEFT);
                layer.set_size(1, 1);
                layer.set_exclusive_zone(-1);
                layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                let region = self.compositor.wl_compositor().create_region(qh, NoEvents);
                layer.wl_surface().set_input_region(Some(&region));
                region.destroy();
                layer.commit();
                self.wake = Some((layer, false));
            }
        } else {
            self.wake = None;
        }
        let surface = wall.or_else(|| {
            self.wake
                .as_ref()
                .filter(|(_, mapped)| *mapped)
                .map(|(l, _)| l.wl_surface().clone())
        });
        let keep = want
            && self
                .inhibitor
                .as_ref()
                .is_some_and(|(_, on)| surface.as_ref() == Some(on));
        if keep {
            return;
        }
        if let Some((i, _)) = self.inhibitor.take() {
            i.destroy();
        }
        if want
            && let (Some(m), Some(s)) = (&self.idle_inhibit, surface)
        {
            self.inhibitor = Some((m.create_inhibitor(&s, qh, NoEvents), s));
        }
    }

    /// Maps the wake surface with one transparent pixel (see `sync_inhibitor`).
    fn map_wake(&mut self, layer: &LayerSurface) -> bool {
        let Some((l, mapped)) = self.wake.as_mut() else {
            return false;
        };
        if l != layer {
            return false;
        }
        if !*mapped {
            if self.pool.is_none() {
                self.pool = SlotPool::new(4, &self.shm).ok();
            }
            if let Some(pool) = self.pool.as_mut()
                && let Ok((buffer, canvas)) = pool.create_buffer(1, 1, 4, wl_shm::Format::Argb8888)
            {
                canvas.fill(0);
                let _ = buffer.attach_to(l.wl_surface());
                l.wl_surface().damage_buffer(0, 0, 1, 1);
                l.commit();
                *mapped = true;
            }
        }
        true
    }

    fn sync(&mut self, qh: &QueueHandle<Self>) {
        // Performance mode's still: the formation's own still goes up, then the surfaces,
        // swapchains, renderer and device are dropped outright (no GPU memory held).
        if self.state.wants_performance_still() {
            self.state.show_performance_still();
        }
        let active =
            self.state.active() && self.state.export().is_some() && !self.state.performance_still();
        let outputs: Vec<_> = self.output_state.outputs().collect();
        self.heads.retain(|h| outputs.contains(&h.output));
        for o in outputs {
            if !self.heads.iter().any(|h| h.output == o) {
                self.heads.push(Head {
                    output: o,
                    name: String::new(),
                    wall: None,
                    over: None,
                    renderer: None,
                    loaded_gen: 0,
                    loaded_name: None,
                    camera: Camera::new(100.0, 0.0, 1.6),
                    cam_opts: (f64::NAN, f64::NAN, None, 0.0),
                    last: None,
                    anim: 0.0,
                    every: 2,
                    rate: 2.0,
                    phase: 0.0,
                    refresh_mhz: 60000,
                    render_scale: 1.0,
                    scale: 1,
                    mode: (0, 0),
                    logical: (0, 0),
                    cb_pending: false,
                    probe_for: (false, false),
                    still_seq: 0,
                    shown_at: None,
                    intended: None,
                    timer: None,
                    untimed: None,
                    timed_since: None,
                });
            }
        }
        // Another GPU chosen: everything drawn with this one goes (surfaces, swapchains,
        // renderers), then the device; it opens below on the new one, and the wallpaper
        // fades back in.
        if self.gpu.is_some() && self.state.config.gpu != self.gpu_for {
            for h in self.heads.iter_mut() {
                h.over = None;
                h.wall = None;
                h.renderer = None;
                h.cb_pending = false;
                h.shown_at = None;
                h.intended = None;
                h.untimed = None;
                h.timed_since = None;
                if let Some(t) = h.timer.take() {
                    self.handle.remove(t);
                }
            }
            self.gpu = None;
        }
        if active && self.gpu.is_none() {
            let choice = self.state.config.gpu.clone();
            match Gpu::with_choice(Some(self.conn.backend().display_ptr() as *mut c_void), &choice) {
                Ok(g) => {
                    self.gpu = Some(g);
                    self.note_gpu();
                }
                Err(e) => eprintln!("omasim: {}", e),
            }
            self.gpu_for = choice;
        }
        let saver = self.state.saver.is_some();
        let fps = self.state.fps();
        let grow = self.state.sparseness();
        let render_scale = self.state.render_scale();
        for h in self.heads.iter_mut() {
            if let Some(r) = h.renderer.as_mut() {
                let g = crate::gpu::particle_grow_for(&r.export, grow, render_scale);
                r.set_thinning(1, g);
                // Each monitor's own shape while screens are independent.
                r.set_square(self.state.square_for(&h.name));
            }
            // A new resolution: reconfigure the swapchain and the renderer's targets, as a
            // monitor resize would.
            if h.render_scale != render_scale {
                h.render_scale = render_scale;
                // Reconfiguring takes a moment; don't count it as time the simulation
                // owes (it would jump ahead).
                h.last = None;
                let scale = h.scale;
                if let Some(size) = h
                    .wall
                    .as_ref()
                    .filter(|w| w.configured)
                    .map(|w| h.physical(w))
                {
                    if let Some(w) = h.wall.as_mut() {
                        Self::configure_surf(w, scale, size);
                    }
                    if let Some(r) = h.renderer.as_mut() {
                        r.resize(size.0, size.1);
                    }
                }
            }
        }
        for i in 0..self.heads.len() {
            if let Some(info) = self.output_state.info(&self.heads[i].output) {
                if let Some(m) = info.modes.iter().find(|m| m.current) {
                    self.heads[i].refresh_mhz = m.refresh_rate;
                    self.heads[i].mode = m.dimensions;
                }
                self.heads[i].logical = info.logical_size.unwrap_or((0, 0));
                self.heads[i].scale = info.scale_factor.max(1);
                self.heads[i].name = info
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("screen-{}", info.id));
            }
        }
        self.state.outputs = self.heads.iter().map(|h| h.name.clone()).collect();
        self.state.prepare_views();
        let leader = self.leader();
        // Mirrored monitors show every frame the leader draws, so it draws no faster than
        // the slowest of them refreshes.
        let fps = match leader {
            Some(_) => self
                .heads
                .iter()
                .map(|h| h.refresh_mhz as f64 / 1000.0)
                .filter(|&hz| hz >= 1.0)
                .fold(fps, f64::min),
            None => fps,
        };
        // A new leader (a bigger monitor plugged in, the old one gone) takes over the
        // running simulation rather than starting a new one.
        if let Some(l) = leader
            && self.heads[l].renderer.is_none()
            && let Some(j) = self.heads.iter().position(|h| h.renderer.is_some())
        {
            let r = self.heads[j].renderer.take();
            let name = self.heads[j].loaded_name.clone();
            let (generation, anim, camera, cam_opts) = (
                self.heads[j].loaded_gen,
                self.heads[j].anim,
                self.heads[j].camera,
                self.heads[j].cam_opts,
            );
            let h = &mut self.heads[l];
            h.renderer = r;
            (h.loaded_gen, h.anim, h.camera, h.cam_opts) = (generation, anim, camera, cam_opts);
            h.loaded_name = name;
            h.last = None;
            if let Some(size) = h
                .wall
                .as_ref()
                .filter(|w| w.configured)
                .map(|w| h.physical(w))
            {
                h.camera.aspect = size.0 as f64 / size.1 as f64;
                if let Some(r) = h.renderer.as_mut() {
                    r.resize(size.0, size.1);
                }
            }
        }
        for i in 0..self.heads.len() {
            let follower = leader.is_some_and(|l| l != i);
            let h = &mut self.heads[i];
            let hz = h.refresh_mhz as f64 / 1000.0;
            // Independent screens each draw at their own rate; mirrored ones at the leader's.
            let fps = if leader.is_some() { fps } else { self.state.fps_for(&h.name) };
            h.rate = frame_rate(hz, fps);
            h.every = (h.rate.round() as u32).max(1);
            // The screensaver's fades run smoother than the wallpaper: at least 30 fps
            // fading in (unless performance mode caps it), and the display's own rate for
            // the 0.2 s fade back to work and the lock's (see `State::saver_at_full_rate`).
            let capped = self.state.performance_lite();
            match self.state.saver {
                Some(daemon::Saver::In { .. }) if !capped => {
                    h.rate = h.rate.min(frame_rate(hz, 30.0));
                    h.every = h.every.min((h.rate.round() as u32).max(1))
                }
                _ if self.state.saver_at_full_rate() => {
                    h.rate = 1.0;
                    h.every = 1
                }
                _ => {}
            }
            // Fading in from black: a frame on every display refresh, paced by the
            // compositor's frame callbacks (vsync), like the screensaver's fade back. It lasts
            // 1.5 s, so even performance mode can afford it.
            if h.wall.as_ref().is_some_and(|w| w.fade) {
                h.rate = 1.0;
                h.every = 1;
            }
            if !active {
                h.over = None;
                h.wall = None;
                h.renderer = None;
                h.cb_pending = false;
                self.after_still = self.state.performance_still();
                continue;
            }
            if h.wall.is_none() {
                let out = h.output.clone();
                let mut s = self.make_surf(qh, &out, false);
                // Back from performance mode's still, the formation's own still is showing:
                // the moving formation takes over at once. Otherwise it fades in from black.
                if let Some(s) = s.as_mut() {
                    s.fade = !self.after_still;
                }
                self.heads[i].wall = s;
            }
            if follower {
                // Shows the leader's frames: no simulation, no pacing of its own.
                let h = &mut self.heads[i];
                h.renderer = None;
                if let Some(t) = h.timer.take() {
                    self.handle.remove(t);
                }
            } else {
                let name = self.heads[i].name.clone();
                let Some((generation, ex, opts)) =
                    self.state.view(&name).map(|(g, e, o)| (g, e.clone(), o))
                else {
                    continue;
                };
                let h = &mut self.heads[i];
                // The new formation's shader compiles on another thread while the last one
                // keeps drawing; this runs again each frame until it's done. The particles
                // stay where they are and fly into the new formation.
                let switch = (h.loaded_gen != generation)
                    .then(|| h.renderer.as_mut().map(|r| r.switch_export(generation, &ex)))
                    .flatten();
                let compiling = matches!(switch, Some(crate::gpu::Switch::Compiling));
                if h.loaded_gen != generation && !compiling {
                    let same =
                        !ex.stem.is_empty() && h.loaded_name.as_deref() == Some(ex.stem.as_str());
                    h.loaded_name = Some(ex.stem.clone());
                    if let Some(crate::gpu::Switch::Done(ok)) = switch {
                        if !ok {
                            h.renderer = None;
                        }
                        // The old formation's frames are gone: give their memory back.
                        trim_heap();
                    }
                    h.loaded_gen = generation;
                    if !same {
                        h.anim = self.state.anim_ms / 1000.0;
                        h.cam_opts = (f64::NAN, f64::NAN, None, 0.0);
                    }
                }
                if h.renderer.is_none()
                    && let Some(w) = h.wall.as_ref().filter(|w| w.configured)
                {
                    let size = h.physical(w);
                    let r = self.new_renderer(size, &name);
                    let h = &mut self.heads[i];
                    if r.is_some() {
                        h.loaded_gen = generation;
                        h.last = None;
                        h.camera.aspect = size.0 as f64 / size.1 as f64;
                    }
                    h.renderer = r;
                }
                let h = &mut self.heads[i];
                // The camera moves with the formation, not before it's drawn.
                if !compiling {
                    if (opts.distance, opts.height, opts.tilt, opts.zoom) != h.cam_opts {
                        if h.cam_opts.0.is_nan() {
                            h.camera = Camera::new(opts.distance, opts.height, h.camera.aspect);
                        }
                        let (d, ht) = opts.zoomed();
                        h.camera.set_view(d, ht, opts.tilt);
                        h.cam_opts = (opts.distance, opts.height, opts.tilt, opts.zoom);
                    }
                    (h.camera.shift, h.camera.eye) = (opts.shift, opts.eye);
                    h.camera.roll = opts.roll.to_radians();
                }
            }
            let h = &mut self.heads[i];
            if saver && h.over.is_none() {
                let out = h.output.clone();
                let s = self.make_surf(qh, &out, true);
                self.heads[i].over = s;
            } else if !saver && h.over.is_some() {
                h.over = None;
                // The wallpaper drives frames again.
                h.cb_pending = false;
            }
        }
        // Nothing to draw: close the device once every surface and renderer is gone.
        if !active
            && self.gpu.is_some()
            && self
                .heads
                .iter()
                .all(|h| h.wall.is_none() && h.over.is_none() && h.renderer.is_none())
        {
            self.gpu = None;
        }
        // The tracker window lives exactly as long as the screensaver (not the lock's fade).
        let screensaver = self.state.saver.is_some_and(|s| s.is_screensaver());
        if screensaver && self.tracker.is_none() {
            let surface = self.compositor.create_surface(qh);
            let w = self
                .xdg
                .create_window(surface, WindowDecorations::RequestServer, qh);
            w.set_app_id("org.omarchy.screensaver");
            w.set_title("omasim screensaver");
            w.commit();
            self.tracker = Some((w, false));
        } else if !screensaver {
            self.tracker = None;
        }
        // A screensaver that became the lock's fade keeps its overlays, made to take the
        // keyboard and the pointer (a key or a click ended it): they let both go, so
        // nothing of Omasim's stands between the lock and its input.
        if self.state.saver.is_some_and(|s| !s.is_screensaver()) {
            for h in &mut self.heads {
                if let Some(o) = h.over.as_mut().filter(|o| !o.quiet) {
                    o.layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                    let region = self.compositor.wl_compositor().create_region(qh, NoEvents);
                    o.layer.wl_surface().set_input_region(Some(&region));
                    region.destroy();
                    o.layer.commit();
                    o.quiet = true;
                }
            }
        }
        if active {
            self.after_still = false;
        }
        // Start (or restart after a pause) any head that isn't waiting for a frame.
        if !self.state.paused() {
            for i in 0..self.heads.len() {
                if !self.heads[i].alive()
                    && self.heads[i].renderer.is_some()
                    && self.heads[i].driver().is_some()
                {
                    self.heads[i].last = None;
                    self.request_frame(qh, i);
                }
            }
        }
        if let Some(h) = leader
            .and_then(|l| self.heads.get(l))
            .or(self.heads.first())
        {
            if h.mode.0 > 0 && h.mode.1 > 0 {
                self.state.screen = (h.mode.0 as u32, h.mode.1 as u32);
            }
            self.state.cadence = daemon::Cadence {
                refresh: h.refresh_mhz as f64 / 1000.0,
                every: h.every,
                rate: h.rate,
            };
            self.state.anim_ms = h.anim * 1000.0;
        }
        for h in &self.heads {
            self.state.screen_anim.insert(h.name.clone(), h.anim);
        }
    }

    fn request_frame(&mut self, qh: &QueueHandle<Self>, i: usize) {
        let h = &mut self.heads[i];
        if h.cb_pending {
            return;
        }
        if let Some(d) = h.driver() {
            let s = d.layer.wl_surface();
            s.frame(qh, FrameCallbackData(s.clone()));
            s.commit();
            h.cb_pending = true;
        }
    }

    /// Without presentation feedback: sleeps until half a refresh before the one the next
    /// frame is drawn on, then asks for that refresh's callback.
    fn schedule(&mut self, qh: &QueueHandle<Self>, i: usize) {
        let h = &self.heads[i];
        let period = 1000.0 / (h.refresh_mhz.max(1000) as f64);
        let wait = Duration::from_secs_f64(period * (h.every as f64 - 0.5));
        let output = h.output.clone();
        let qh = qh.clone();
        let token =
            self.handle
                .insert_source(Timer::from_duration(wait), move |_, _, app: &mut App| {
                    if let Some(i) = app.heads.iter().position(|h| h.output == output) {
                        app.heads[i].timer = None;
                        if !app.state.paused() {
                            app.request_frame(&qh, i);
                        }
                        let _ = app.conn.flush();
                    }
                    TimeoutAction::Drop
                });
        self.heads[i].timer = token.ok();
    }

    /// A frame was shown at `at` (CLOCK_MONOTONIC ns), with refreshes `refresh_ns` apart, or
    /// not shown at all (None: hidden, or replaced). Draws the next one soon after (see
    /// the module notes); `draw` gives it the time it may be shown from.
    fn presented(
        &mut self,
        qh: &QueueHandle<Self>,
        output: &wl_output::WlOutput,
        surface: &wl_surface::WlSurface,
        shown: Option<(u64, u64)>,
    ) {
        let Some(i) = self.heads.iter().position(|h| &h.output == output) else {
            return;
        };
        self.heads[i].cb_pending = false;
        self.heads[i].shown_at = None;
        if self.state.paused() {
            return;
        }
        let h = &self.heads[i];
        let driving = h.driver().is_some_and(|d| d.layer.wl_surface() == surface);
        let Some((at, refresh_ns)) = shown.filter(|_| driving && h.every > 1) else {
            // Not shown, or the surface stopped driving (the screensaver took over): a
            // frame callback carries on, and stops while the surface is hidden.
            if h.timer.is_none() {
                self.request_frame(qh, i);
            }
            return;
        };
        let nominal = 1e9 / h.refresh_mhz.max(1000) as f64 * 1000.0;
        let period = if refresh_ns > 0 {
            refresh_ns as f64
        } else {
            nominal
        };
        // Shown before the refresh it was for (a compositor without real refreshes, such
        // as a nested one, shows it at its present time): keep to the intended refreshes,
        // or each frame would come half a refresh early.
        let late = h
            .intended
            .is_some_and(|want| at as f64 > want as f64 + period * 0.6);
        if crate::gpu::trace_frames()
            && h.intended
                .is_some_and(|want| (at as f64) < want as f64 - period * 0.6)
        {
            eprintln!("omasim: a timed frame was shown a refresh early");
        }
        let at = match h.intended {
            Some(want) if at < want && want - at < period as u64 => want,
            _ => at,
        };
        let h = &mut self.heads[i];
        h.shown_at = Some((at, period));
        let now = Instant::now();
        if late {
            let wait = match h.untimed {
                Some((_, w)) => (w * 2).min(120),
                None => 5,
            };
            if crate::gpu::trace_frames() {
                eprintln!(
                    "omasim: a timed frame came a refresh late; frame callbacks for {} s",
                    wait
                );
            }
            h.untimed = Some((now + Duration::from_secs(wait), wait));
            h.timed_since = None;
        } else if h
            .timed_since
            .is_some_and(|t| now - t > Duration::from_secs(60))
        {
            h.untimed = None;
        }
        let h = &self.heads[i];
        // Drawn shortly before the compositor may take it (see `draw`: 1.1 refreshes
        // before the frame's own), so the GPU draws the frame and then composites it in
        // one wake-up rather than two: 0.4 W less on a quiet desktop than drawing at once.
        // The next frame untimed (the first after frame callbacks, or the first of them
        // after a late one): a quarter of a refresh in, as before.
        let lead = if h.intended.is_some() && !late {
            h.every as f64 - 1.4
        } else {
            0.25
        };
        let target = at as f64 + period * lead.max(0.25);
        // A compositor on another clock, or a stall: never longer than a frame's worth.
        let wait = (target - monotonic_ns() as f64).clamp(0.0, period * h.every as f64);
        let output = output.clone();
        let qh = qh.clone();
        let token = self.handle.insert_source(
            Timer::from_duration(Duration::from_nanos(wait as u64)),
            move |_, _, app: &mut App| {
                if let Some(i) = app.heads.iter().position(|h| h.output == output) {
                    app.heads[i].timer = None;
                    if !app.state.paused() {
                        app.draw(&qh, i);
                    }
                    let _ = app.conn.flush();
                }
                TimeoutAction::Drop
            },
        );
        self.heads[i].timer = token.ok();
    }

    fn draw(&mut self, qh: &QueueHandle<Self>, i: usize) {
        // A mirrored monitor's frames come from the leader's draw.
        if self.follower(i) {
            return;
        }
        // A formation finished compiling: switch to it before this frame.
        if self.heads[i].renderer.as_ref().is_some_and(|r| r.compiled()) {
            self.sync(qh);
        }
        let now = Instant::now();
        // Screensaver opacity, and ending it once faded out.
        let mut saver_alpha = None;
        if let Some(s) = self.state.saver {
            let (a, done) = s.opacity(now);
            if done {
                self.state.end_screensaver();
                self.sync(qh);
            } else {
                saver_alpha = Some(a);
            }
        }
        self.state.lock_frame();
        // The lock's fade: the wallpaper under it keeps drawing even once it's opaque, as
        // it's lifted over the lock ahead of the lock (and frozen there, the lock came up on
        // a frame from when the fade finished).
        let lock_fade = self.state.saver.is_some_and(|s| !s.is_screensaver());
        if self.state.view(&self.heads[i].name).is_none() {
            return;
        }
        // The settings of the formation this renderer draws (while the next one's shader
        // compiles, that's still the last one), as this monitor has them: its own while
        // screens are independent.
        let name = &self.heads[i].name;
        let Some(opts) = self.heads[i].renderer.as_ref().map(|r| self.state.options_on(name, &r.export.stem)) else {
            return;
        };
        let gain = self.state.gain_of(&opts) as f32;
        let share = self.state.particle_share();
        let h = &mut self.heads[i];
        let Some(ex) = h
            .renderer
            .as_ref()
            .map(|r| (r.export.speed, r.export.spins, r.export.spin_rate))
        else {
            return;
        };
        // This frame's interval: the whole refreshes that keep the average on `rate`.
        h.every = next_interval(h.rate, &mut h.phase);
        // Frames are drawn every Nth refresh, so each one advances the simulation by exactly
        // N refresh periods. The wall clock between draws wobbles by several ms (frame
        // callbacks don't land exactly on the refresh), and following it made some frames
        // take a physics step more than the next: visible jitter. Measured time is used only
        // after a real stall (resume, a long-blocked frame), so motion never jumps.
        let period = 1000.0 / h.refresh_mhz.max(1000) as f64;
        let nominal = h.every as f64 * period;
        let dt = match h.last.map(|t| (now - t).as_secs_f64()) {
            Some(m) if m > nominal + 2.5 * period => ((m / period).round() * period).min(0.25),
            _ => nominal,
        };
        let step_hz = crate::gpu::physics_rate(1.0 / period);
        if crate::gpu::trace_frames() {
            eprint!(
                "raw={:.5} ",
                h.last.map(|t| (now - t).as_secs_f64()).unwrap_or(0.0)
            );
        }
        h.last = Some(now);
        h.anim += dt * opts.speed * ex.0;
        let orbit = if opts.orbit >= 0.0 {
            opts.orbit
        } else if ex.1 {
            ex.2
        } else {
            0.0
        };
        h.camera.rotate(Camera::orbit_rate(orbit) * dt);
        if let Some(r) = h.renderer.as_mut() {
            r.set_jitter(opts.jitter, opts.framing());
            // Its own trails below 0: as drawn, or none for trails it was only given for
            // another monitor's setting.
            let own = if r.export.trails_added { 0.0 } else { 1.0 };
            r.set_trail_length(if opts.trails < 0.0 { own } else { opts.trails / 100.0 });
            r.set_tint(opts.saturation, opts.rgb);
            // Density and the particle share (performance mode's) are live too: the
            // renderer draws that many, growing its room when it needs more.
            r.export.uncapped = self.state.config.uncapped_now();
            let n = r.export.count_for(opts.density, share);
            r.set_active(n);
            // What that came to, for the panel to say when it's less than the density set.
            let drawn = r.export.density_of(r.active(), share);
            self.state.drawn_density.insert(h.name.clone(), drawn);
        }

        let p = FrameParams {
            time: h.anim as f32,
            dt: dt as f32,
            step_hz,
            view_proj: h.camera.view_proj(),
            gain,
            k: opts.highlights as f32,
        };
        let h = &mut self.heads[i];
        // Ask for the next callback (or, between refreshes, the presentation feedback)
        // before presenting, since presenting commits the surface.
        let surface = (!h.alive())
            .then(|| h.driver().map(|d| d.layer.wl_surface().clone()))
            .flatten();
        // Not while the screensaver fades in over the wallpaper: with two surfaces
        // committed on one monitor, the feedback comes from the later composite and the
        // fade ran at 20 fps. Frame callbacks pace those frames.
        let fading = saver_alpha.is_some_and(|a| a < 0.999) || lock_fade;
        let timed = h.driver().is_some_and(|d| d.swap.timing_domain.is_some());
        let now = Instant::now();
        let held = h.untimed.is_some_and(|(until, _)| now < until);
        let presentation = self
            .presentation
            .clone()
            .filter(|_| h.every > 1 && !fading && timed && !held);
        if presentation.is_none() {
            // Frame callbacks don't say when frames were shown: back to timed frames, the
            // first is untimed, or it would be measured against a refresh long past.
            h.timed_since = None;
            h.shown_at = None;
        } else if h.timed_since.is_none() {
            h.timed_since = Some(now);
        }
        let every_refresh = h.every == 1;
        // Not before the refresh this frame is for: `every` after the last one shown.
        let target = h
            .shown_at
            .filter(|_| presentation.is_some())
            .map(|(at, period)| (at as f64 + period * h.every as f64, period));
        h.intended = target.map(|t| t.0 as u64);
        // Hyprland holds the commit until this time, or until the refresh before it
        // (another window's composite then), and composites at once: a tenth of a
        // refresh before the one in between, so it composites as that passes and the
        // frame is shown on the next. Held later, any composite in between took that next
        // flip; much earlier, it made the refresh in between.
        let not_before = target.map(|(t, period)| (t - period * 1.1) as u64);

        let output = h.output.clone();
        let Some(mut r) = h.renderer.take() else {
            return;
        };
        // The window colours follow what's on screen: each window's border what's behind
        // it, and the bar's accent the formation, every few seconds. The picture is read
        // with this frame and handed over after a later one, so nothing waits for it.
        let (mut asked, mut no_probe) = (None, (false, false));
        if !r.probe_busy() {
            let ask = (
                self.state.want_probe(),
                self.state.want_behind(&self.heads[i].name),
            );
            if ask.0 || ask.1 {
                if r.probe_next() {
                    asked = Some(ask);
                } else {
                    no_probe = ask;
                }
            }
        }
        // This monitor's surfaces first (the scene is its size, and the first output also
        // writes the trails frame), then, mirroring, every other monitor's.
        // Windows on screen, looked up again after a Hyprland event or every tick.
        // Each monitor darkens behind its windows by its own amount (independent screens);
        // windows are looked up if any of them does.
        let shade_any = self
            .heads
            .iter()
            .map(|h| self.state.window_shade_for(&h.name))
            .fold(0.0, f64::max) as f32;
        let shade = shade_any;
        if self.windows_stale {
            self.windows_stale = false;
            self.windows = if shade > 0.0 {
                crate::windows::visible().unwrap_or_default()
            } else {
                Default::default()
            };
        }
        let windows = &self.windows;
        let mirror = self.state.mirrored();
        let mut group: Vec<(usize, &mut Head)> = self
            .heads
            .iter_mut()
            .enumerate()
            .filter(|(k, _)| mirror || *k == i)
            .collect();
        group.sort_by_key(|(k, _)| *k != i);
        let mut outs: Vec<(&mut Swapchain, f32)> = Vec::new();
        for (_, head) in group {
            let Head {
                wall, over, name, ..
            } = head;
            let wall = wall.as_mut().filter(|w| w.configured);
            let shade = self.state.window_shade_for(name) as f32;
            // The windows on this monitor, for darkening the wallpaper behind them.
            let mut wall = wall;
            if let Some(w) = wall
                .as_mut()
                .filter(|w| shade > 0.0 || !w.swap.shade.rects.is_empty())
            {
                let rects = if shade > 0.0 {
                    windows
                        .by_monitor
                        .get(name.as_str())
                        .cloned()
                        .unwrap_or_default()
                } else {
                    vec![]
                };
                w.swap.shade = crate::vk::Shade {
                    amount: shade,
                    radius: windows.rounding,
                    logical: (w.size.0 as f32, w.size.1 as f32),
                    rects,
                };
            }
            match (saver_alpha, over.as_mut().filter(|o| o.configured)) {
                (Some(a), Some(o)) => {
                    outs.push((&mut o.swap, a as f32));
                    // Until the screensaver is opaque, the wallpaper shows through it.
                    if (a < 0.999 || lock_fade)
                        && let Some(w) = wall
                    {
                        let wa = w.opacity(now);
                        outs.push((&mut w.swap, wa));
                    }
                }
                _ => {
                    if let Some(w) = wall {
                        let wa = w.opacity(now);
                        outs.push((&mut w.swap, wa));
                    }
                }
            }
        }
        // More monitors than one frame can draw to go without (eight surfaces: four
        // monitors during the screensaver's fade).
        outs.truncate(crate::gpu::MAX_OUTPUTS);
        let mut requested = false;
        // Without feedback, a callback rides on the frame only when drawing on every
        // refresh; otherwise `schedule` asks for one just before the next frame's refresh.
        // Slow waits are counted against the formation this screen draws (not the
        // rotation's, nor waits from elsewhere: a renderer dropped, an upload).
        self.state.drawing(&r.export.stem);
        let stem = r.export.stem.clone();
        crate::vk::SLOW.store(0, std::sync::atomic::Ordering::Relaxed);
        let started = Instant::now();
        let drawn = r.frame(&mut outs, &p, not_before, || {
            if let Some(s) = &surface {
                if let Some(pr) = &presentation {
                    pr.feedback(
                        s,
                        qh,
                        Shown {
                            output,
                            surface: s.clone(),
                        },
                    );
                    requested = true;
                } else if every_refresh {
                    s.frame(qh, FrameCallbackData(s.clone()));
                    requested = true;
                }
            }
        });
        // A frame that held the loop over `SLOW_WAIT`, wherever it waited (the fence, or a
        // driver that finishes the work in present, as software Vulkan does), counts as a
        // slow one (see `State::gpu_waits`).
        // Once a frame: a slow fence wait inside it has counted already.
        let mut slow = crate::vk::SLOW.swap(0, std::sync::atomic::Ordering::Relaxed);
        if slow == 0 && started.elapsed() >= crate::vk::SLOW_WAIT {
            slow = 1;
        }
        // A still of this frame for the lock to show as it takes hold (see
        // `State::lock_still_wanted`): drawn again offscreen without moving the simulation
        // on, and written out on a thread so no frame waits for the encoding. One screen's
        // per frame (the other's waits a frame), so two never land on the same one.
        static LAST_STILL: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
        let name = self.heads[i].name.clone();
        let stills_free = LAST_STILL
            .lock()
            .is_ok_and(|t| t.is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(12)));
        if let Some(seq) = self.state.lock_still_wanted(&name, self.heads[i].still_seq).filter(|_| stills_free) {
            self.heads[i].still_seq = seq;
            if let Ok(mut t) = LAST_STILL.lock() {
                *t = Some(Instant::now());
            }
            let q = FrameParams { time: p.time, dt: 0.0, step_hz: p.step_hz, view_proj: p.view_proj, gain: p.gain, k: p.k };
            match r.still(&q) {
                Ok(px) => {
                    let (w, hgt) = r.size();
                    std::thread::spawn(move || {
                        crate::daemon::send_lock_still(&name, seq, &px, w, hgt);
                        crate::gpu::Renderer::recycle_still(px);
                    });
                }
                Err(e) => eprintln!("omasim: lock still for {}: {}", name, e),
            }
        }
        let px = r.take_probe();
        self.heads[i].renderer = Some(r);
        // A formation too heavy for this GPU (frames over 2 s) is taken out of the rotation.
        if self.state.gpu_waits(&stem, slow) {
            self.sync(qh);
            return;
        }
        if let Some(ask) = asked {
            self.heads[i].probe_for = ask;
        }
        let (palette, behind) = match px {
            Some(_) => std::mem::take(&mut self.heads[i].probe_for),
            None => no_probe,
        };
        if palette {
            self.state.probed(px.as_ref().map(|(p, _, _)| p.clone()));
        }
        if behind {
            let name = self.heads[i].name.clone();
            self.state.behind(&name, px);
        }
        let h = &mut self.heads[i];
        h.cb_pending |= requested;
        if drawn && !h.alive() {
            self.schedule(qh, i);
        }
    }

    fn input(&mut self, strong: bool) {
        if matches!(self.state.saver, Some(daemon::Saver::In { .. }))
            && (strong || self.state.saver_armed())
        {
            self.state.dismiss_screensaver();
        }
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        // Only the head's current driving surface draws. A callback from a surface that
        // has stopped driving (the wallpaper's, asked for just before the screensaver took
        // over) hands the loop to the driver: it was the callback the head was waiting
        // on, and dropping it would leave the head waiting forever.
        let Some(i) = self.heads.iter().position(|h| {
            h.wall
                .as_ref()
                .is_some_and(|w| w.layer.wl_surface() == surface)
                || h.over
                    .as_ref()
                    .is_some_and(|o| o.layer.wl_surface() == surface)
        }) else {
            return;
        };
        self.heads[i].cb_pending = false;
        if !self.heads[i]
            .driver()
            .is_some_and(|d| d.layer.wl_surface() == surface)
        {
            if !self.state.paused() && self.heads[i].timer.is_none() {
                self.request_frame(qh, i);
            }
            return;
        }
        if self.state.paused() {
            return;
        }
        self.draw(qh, i);
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.wake.as_ref().is_some_and(|(l, _)| l == layer) {
            self.wake = None;
        }
        for h in &mut self.heads {
            if h.wall.as_ref().is_some_and(|w| &w.layer == layer) {
                h.wall = None;
                h.cb_pending = false;
            }
            if h.over.as_ref().is_some_and(|o| &o.layer == layer) {
                h.over = None;
            }
        }
    }
    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        cfg: LayerSurfaceConfigure,
        _: u32,
    ) {
        if self.map_wake(layer) {
            return;
        }
        let Some(i) = self.heads.iter().position(|h| {
            h.wall.as_ref().is_some_and(|w| &w.layer == layer)
                || h.over.as_ref().is_some_and(|o| &o.layer == layer)
        }) else {
            return;
        };
        let size = (cfg.new_size.0.max(1), cfg.new_size.1.max(1));
        let scale = self.heads[i].scale;
        let is_wall = self.heads[i]
            .wall
            .as_ref()
            .is_some_and(|w| &w.layer == layer);
        {
            let h = &mut self.heads[i];
            let s = if is_wall {
                h.wall.as_mut().unwrap()
            } else {
                h.over.as_mut().unwrap()
            };
            s.size = size;
            s.configured = true;
        }
        if is_wall {
            // The wallpaper covers everything below it: saying so lets the compositor skip
            // drawing the desktop's own background under it on every frame.
            let region = self.compositor.wl_compositor().create_region(qh, NoEvents);
            region.add(0, 0, size.0 as i32, size.1 as i32);
            layer.wl_surface().set_opaque_region(Some(&region));
            region.destroy();
        }
        let h = &mut self.heads[i];
        let (pw, ph) = h.physical(if is_wall {
            h.wall.as_ref().unwrap()
        } else {
            h.over.as_ref().unwrap()
        });
        Self::configure_surf(
            if is_wall {
                h.wall.as_mut().unwrap()
            } else {
                h.over.as_mut().unwrap()
            },
            scale,
            (pw, ph),
        );
        if is_wall {
            h.camera.aspect = pw as f64 / ph as f64;
            if let Some(r) = h.renderer.as_mut() {
                r.resize(pw, ph);
            }
        }
        // A renderer for a newly configured wallpaper, or the move to a new leader, comes
        // from sync, which runs right after this.
        self.sync(qh);
        // A newly configured surface (the wallpaper at start, the overlay when the
        // screensaver begins) becomes the driver: draw now.
        let i = self.leader().unwrap_or(i);
        if !self.state.paused() && self.heads.get(i).is_some_and(|h| h.renderer.is_some()) {
            self.draw(qh, i);
        }
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.state.dismiss_screensaver();
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &Window,
        _: WindowConfigure,
        _: u32,
    ) {
        // Map the tracker with a single transparent pixel.
        if self.pool.is_none() {
            self.pool = SlotPool::new(4, &self.shm).ok();
        }
        let Some((w, mapped)) = self.tracker.as_mut() else {
            return;
        };
        if w != window || *mapped {
            return;
        }
        let Some(pool) = self.pool.as_mut() else {
            return;
        };
        if let Ok((buffer, canvas)) = pool.create_buffer(1, 1, 4, wl_shm::Format::Argb8888) {
            canvas.fill(0);
            let _ = buffer.attach_to(w.wl_surface());
            w.wl_surface().damage_buffer(0, 0, 1, 1);
            w.commit();
            *mapped = true;
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        match cap {
            Capability::Keyboard => self.keyboards.push(seat.get_keyboard(qh, Input)),
            Capability::Pointer => self.pointers.push(seat.get_pointer(qh, Input)),
            _ => {}
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        cap: Capability,
    ) {
        match cap {
            Capability::Keyboard => self.keyboards.drain(..).for_each(|k| k.release()),
            Capability::Pointer => self.pointers.drain(..).for_each(|p| p.release()),
            _ => {}
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

/// User data for the raw keyboard and pointer: dismissal only needs "something happened",
/// so there's no keymap handling.
struct Input;

impl smithay_client_toolkit::dispatch2::Dispatch2<wl_keyboard::WlKeyboard, App> for Input {
    fn event(
        &self,
        app: &mut App,
        _: &wl_keyboard::WlKeyboard,
        ev: wl_keyboard::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wl_keyboard::Event::Key {
            state: WEnum::Value(wl_keyboard::KeyState::Pressed),
            ..
        } = ev
        {
            app.input(true);
        }
    }
}

impl smithay_client_toolkit::dispatch2::Dispatch2<wl_pointer::WlPointer, App> for Input {
    fn event(
        &self,
        app: &mut App,
        ptr: &wl_pointer::WlPointer,
        ev: wl_pointer::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        match ev {
            wl_pointer::Event::Enter { serial, .. } => {
                // No cursor over the screensaver.
                if app.state.saver.is_some() {
                    ptr.set_cursor(serial, None, 0, 0);
                }
            }
            wl_pointer::Event::Motion { .. } => app.input(false),
            wl_pointer::Event::Button {
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => app.input(true),
            wl_pointer::Event::Axis { .. } => app.input(true),
            _ => {}
        }
    }
}

/// User data for objects with no events we care about (the input region).
struct NoEvents;
impl smithay_client_toolkit::dispatch2::Dispatch2<wl_region::WlRegion, App> for NoEvents {
    fn event(
        &self,
        _: &mut App,
        _: &wl_region::WlRegion,
        _: wl_region::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}
impl smithay_client_toolkit::dispatch2::Dispatch2<ZwpIdleInhibitManagerV1, App> for NoEvents {
    fn event(
        &self,
        _: &mut App,
        _: &ZwpIdleInhibitManagerV1,
        _: wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibit_manager_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}
impl smithay_client_toolkit::dispatch2::Dispatch2<ZwpIdleInhibitorV1, App> for NoEvents {
    fn event(
        &self,
        _: &mut App,
        _: &ZwpIdleInhibitorV1,
        _: wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}
impl smithay_client_toolkit::dispatch2::Dispatch2<WpViewporter, App> for NoEvents {
    fn event(
        &self,
        _: &mut App,
        _: &WpViewporter,
        _: wayland_protocols::wp::viewporter::client::wp_viewporter::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}
impl smithay_client_toolkit::dispatch2::Dispatch2<WpViewport, App> for NoEvents {
    fn event(
        &self,
        _: &mut App,
        _: &WpViewport,
        _: wayland_protocols::wp::viewporter::client::wp_viewport::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

impl smithay_client_toolkit::dispatch2::Dispatch2<WpPresentation, App> for NoEvents {
    fn event(
        &self,
        _: &mut App,
        _: &WpPresentation,
        _: wayland_protocols::wp::presentation_time::client::wp_presentation::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        // clock_id: Hyprland's is CLOCK_MONOTONIC, which `presented` assumes (and clamps).
    }
}

/// User data for a frame's presentation feedback: which monitor and surface it was for.
struct Shown {
    output: wl_output::WlOutput,
    surface: wl_surface::WlSurface,
}
impl smithay_client_toolkit::dispatch2::Dispatch2<WpPresentationFeedback, App> for Shown {
    fn event(
        &self,
        app: &mut App,
        _: &WpPresentationFeedback,
        event: wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::Event,
        _: &Connection,
        qh: &QueueHandle<App>,
    ) {
        use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::Event;
        match event {
            Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                ..
            } => {
                let secs = ((tv_sec_hi as u64) << 32) | tv_sec_lo as u64;
                let at = secs * 1_000_000_000 + tv_nsec as u64;
                app.presented(qh, &self.output, &self.surface, Some((at, refresh as u64)));
            }
            Event::Discarded => app.presented(qh, &self.output, &self.surface, None),
            _ => {}
        }
    }
}

/// CLOCK_MONOTONIC in nanoseconds (the presentation clock).
fn monotonic_ns() -> u64 {
    #[repr(C)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }
    unsafe extern "C" {
        fn clock_gettime(clock: i32, ts: *mut Timespec) -> i32;
    }
    let mut ts = Timespec { sec: 0, nsec: 0 };
    // SAFETY: CLOCK_MONOTONIC (1) always exists; ts is a valid timespec to write.
    unsafe { clock_gettime(1, &mut ts) };
    ts.sec as u64 * 1_000_000_000 + ts.nsec as u64
}

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

/// Returns freed heap to the system. A picture formation's frames and an import's
/// decoding are tens of megabytes, freed in pieces glibc otherwise keeps for reuse.
fn trim_heap() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    // SAFETY: glibc's malloc_trim only releases free memory; any pad is valid.
    unsafe { malloc_trim(0) };
}

#[cfg(test)]
mod pacing_tests {
    use super::*;

    /// Frames over `secs` seconds at `hz` for an fps cap, and the intervals used.
    fn run(hz: f64, fps: f64, secs: f64) -> (f64, Vec<u32>) {
        let rate = frame_rate(hz, fps);
        let mut phase = 0.0;
        let (mut refreshes, mut frames, mut seen) = (0u64, 0u64, vec![]);
        while (refreshes as f64) < hz * secs {
            let n = next_interval(rate, &mut phase);
            refreshes += n as u64;
            frames += 1;
            if !seen.contains(&n) {
                seen.push(n);
            }
        }
        seen.sort();
        (frames as f64 / (refreshes as f64 / hz), seen)
    }

    #[test]
    fn any_rate_averages_out_on_any_refresh() {
        // The panel's steps on a 165 Hz monitor, as measured from 1 minute of frames.
        for fps in [15.0, 30.0, 60.0, 75.0, 90.0, 120.0, 144.0, 165.0] {
            let (got, intervals) = run(164.999, fps, 60.0);
            assert!((got - fps).abs() < 0.2, "{} fps on 165 Hz drew {:.2}", fps, got);
            assert!(intervals.len() <= 2, "{} fps: intervals {:?}", fps, intervals);
        }
        // Rates that divide the refresh stay perfectly even, even off by a hair.
        assert_eq!(run(164.999, 55.0, 10.0).1, vec![3]);
        assert_eq!(run(60.0, 30.0, 10.0).1, vec![2]);
        assert_eq!(run(59.95, 60.0, 10.0).1, vec![1]);
        // Never more often than the monitor refreshes.
        assert_eq!(run(60.0, 165.0, 10.0).1, vec![1]);
    }
}
