# Omasim

![Star Tunnel, one of Omasim's formations, as a live wallpaper](readme/star-tunnel.webp)

Live particle formations as your Omarchy wallpaper and screensaver, drawn natively with
Vulkan. A formation is a few lines of JavaScript saying where each particle goes; Omasim
translates it into a GPU shader and runs it for tens of thousands of particles, so the
wallpaper is the real simulation, not a recording, at a few percent of one core and GPU.

Omasim comes with eight formations of its own (Star Tunnel, Ocean Grid, Dipole Field,
Breathing Lattice, Fibonacci Pulse, Hypernova, Conduits and Omarchy) and reads formations you write as
`.formation.js` files (the ones in `formations/` show the format). It also turns your own
pictures and GIFs into formations (see [Pictures and GIFs](#pictures-and-gifs)), and can import formations exported from
[particles.casberry.in](https://particles.casberry.in) for your own use; Omasim ships none.

The eight formations, recorded live at 1080p:

<table>
<tr>
<td align="center"><img src="readme/formations/star-tunnel.webp" width="210" alt="Star Tunnel, running live"><br>Star Tunnel</td>
<td align="center"><img src="readme/formations/ocean-grid.webp" width="210" alt="Ocean Grid, running live"><br>Ocean Grid</td>
<td align="center"><img src="readme/formations/dipole-field.webp" width="210" alt="Dipole Field, running live"><br>Dipole Field</td>
<td align="center"><img src="readme/formations/breathing-lattice.webp" width="210" alt="Breathing Lattice, running live"><br>Breathing Lattice</td>
</tr>
<tr>
<td align="center"><img src="readme/formations/fibonacci-pulse.webp" width="210" alt="Fibonacci Pulse, running live"><br>Fibonacci Pulse</td>
<td align="center"><img src="readme/formations/hypernova.webp" width="210" alt="Hypernova, running live"><br>Hypernova</td>
<td align="center"><img src="readme/formations/conduits.webp" width="210" alt="Conduits, running live"><br>Conduits</td>
<td align="center"><img src="readme/formations/omarchy.webp" width="210" alt="Omarchy, running live"><br>Omarchy</td>
</tr>
</table>

```text
~/.config/omarchy/themes/<theme>/
  backgrounds/         stills; owe shows these whenever omasim is paused
    intros/            optional: a short video Omarchy plays once on theme switch and login
  live/
    0-star-tunnel.formation.js  formations, in rotation order
    1-ocean-grid.formation.js
    omasim.toml         optional: rotation, frame rate, camera, brightness, order
```

## How it works

- `omasim daemon` (the `omasim` user service) watches the active Omarchy theme. When the
  theme has formations in `live/` (`*.formation.js`, or imported `*.html` exports), it draws on a click-through layer-shell surface on the
  **bottom** layer of each monitor: above owe's wallpaper, below every window and the bar's
  popups. Themes without `live/` leave the desktop untouched.
- No browser is involved. Omasim translates each formation's per-particle JavaScript into
  a GPU compute shader, moves the particles with its own spring physics (each step solved
  exactly, so it stays steady at any frame rate), adds bloom, trails and vignette, and
  draws with Vulkan. Each frame's GPU commands
  are recorded once and replayed, so a frame costs the CPU about 0.1 ms. The formation
  code never runs as JavaScript, so it can't reach the network or your files. Its loops
  share a budget per particle per frame (4096 steps at most, fewer for code that costs
  more per step), so a formation someone shares can't hang the GPU, and code too big or
  too deeply nested to run safely is refused.
  Formations in a theme that use something the translator doesn't cover (classes,
  `switch`, custom shaders or post passes) are listed with the reason and left out of the
  rotation; importing one is refused with the reason. A formation that still keeps the
  GPU busy for over 2 s a frame on your machine is left out too, until its file changes,
  and if the GPU gets stuck on one (or the driver resets it after a slow frame) the
  service restarts without it. If the GPU stops responding three times in 10 minutes,
  Omasim stops for good, as the trouble is then the GPU: `systemctl --user restart omasim`
  tries again.
- Frames follow the display: Omasim draws on every Nth refresh (N = refresh / fps) and
  sleeps between them. Each frame goes to Hyprland with the time it may be shown from
  (Vulkan present timing), so Hyprland composites the screen once per frame, and it's
  drawn just before Hyprland takes it, so the GPU and CPU wake once per frame. Without
  present timing in the driver, and while other windows are busy animating, frame
  callbacks pace instead. Omasim asks `owe status` every 2 s and stops drawing entirely when
  owe would pause: screen locked, displays off, a fullscreen window, and on battery if
  `pause_on_battery = true`. owe's still shows instead.
- Formations rotate every `interval` seconds, in the theme's order, skipping any you've
  turned off. When the rotation moves on, the particles fly from one formation into the
  next. Changes to `omasim.toml` or `live/` apply within a second, whether made in the
  installed theme (`~/.config/omarchy/themes/<theme>/live`, copied over to the active copy)
  or the active copy itself, and a theme switch takes effect immediately. A theme looks at
  its first 500 formation files.
- `omasim-screensaver` fades the wallpaper's formation in over everything: an overlay
  above the windows and the bar on each screen, drawn from the same simulation as the
  wallpaper, so it starts from exactly what's on screen and fades in over 2.5 s. Any key,
  click or mouse movement fades it out in 0.2 s; there's nothing to catch up, so you're
  straight back to what you were doing. It exits 1 when the theme isn't live, so it chains
  with the stock screensaver: `omasim-screensaver || omarchy-launch-screensaver`.
- Omarchy's own idle service starts it, unchanged, so its timeouts, the apps holding idle
  off (a video playing), stay-awake and the idle lock all stay Omarchy's. While the
  wallpaper is live, Omasim holds Omarchy's screensaver switch
  (`~/.local/state/omarchy/toggles/screensaver-off`, with `omasim` written in it), so
  Omarchy's screensaver draws nothing and can never show first; when the idle starts it,
  Omasim starts its own. The switch is let go whenever the wallpaper isn't live, the idle's
  status can't be read, or the wallpaper stops (crashes too), and Omarchy's screensaver is
  back. While it's held, Omarchy's toggle menu offers **Screensaver On**: choosing it
  gives you Omarchy's screensaver until the wallpaper restarts. Turned off with Omarchy's
  toggle before that (an empty file), there's no screensaver at all, Omasim's included.
  `omasim status` says which (`screensaver_takeover`).

## Pictures and GIFs

![A picture, and the formation Omasim made of it](readme/images.webp)

Any picture can be a formation: a photo, a drawing, a logo, or an animated GIF, which keeps
playing. Omasim lays out one dot per pixel of a shrunken copy (20,000 dots by default),
coloured like the picture, four layers deep so it has a solid edge, and turns it round once
every 24 seconds, resting face-on in between. See-through parts stay see-through, so a
cut-out keeps its shape. The **Turn** switch under **Simulation** holds it where it is
instead (`const.turning = 0`).

- Copy a picture (from a browser, a screenshot, or the file in your file manager) and click
  **Import from clipboard** in the bar widget's formations view, or click **Open image…**
  to choose one in the desktop's file picker.
- Or from a terminal: `omasim image FILE` (`--name NAME`, `--dots N` up to 250,000,
  `--layers 1-4`, `--force`), or `omasim import FILE`, which takes pictures too.
- It's named after the file, cut to 20 characters; the pencil in the formations view (or
  `omasim rename`) gives it a better one.
- For pictures and every other formation, under **Simulation**: **Density** (its resolution, 25% to 200%
  of the usual dots each way: a sixteenth of them, chunky, to four times as many, sharp
  but about three times the GPU time) and **Jitter** (0, still, to 1: the particles
  shake, equally hard on screen whatever the formation, resolution or zoom). They change the
  formation showing as you move them (particles join or leave as resolution moves, each
  keeping its pace), and **Save to theme** keeps them for it. A formation keeps GPU memory for its
  own resolution, growing it only when drawn higher. From a terminal: `omasim set
  density N` and `omasim set jitter N` (then `omasim save`), or `--density` and
  `--jitter` to start a new picture at them. A picture keeps its dots at up to 200%, so
  its resolution can change while it shows; one imported before 1.1 only goes down from
  100% (import it again for more).

PNG (still or animated), JPEG, GIF, WebP (still or animated), SVG, BMP, ICO, TGA, TIFF, QOI
and PNM all work, and so do short videos (MP4, MOV, WebM, MKV, AVI), through the system's
ffmpeg (9.0 or newer, which the package installs): shrunk to 640 dots across at most, up to 30 frames a second,
without sound. A video that ends early (cut off, or damaged partway) is refused rather than
added short. An SVG is drawn large whatever size it says, so even an icon has detail to
spare; it may not reach outside itself, so pictures it links to by path aren't read
(embedded ones are, but not SVGs inside SVGs), and it may hold up to 10,000 characters of
text (more takes minutes to lay out: convert long text to outlines). An icon gives its largest picture, and a TIFF its first full-size
page, whatever's inside: strips or tiles, any bit depth (floating point too), palette,
CMYK, YCbCr or L\*a\*b\* colour, with alpha, compressed with LZW, Deflate, PackBits, JPEG,
WebP or fax (ZSTD, LZMA and JPEG XL inside a TIFF aren't read). Omasim reads BMP, ICO,
TGA, QOI, PNM and TIFF itself.

The result is an ordinary `.formation.js` you can read and edit, with the picture beside it
as a `.frames.png` (named after the picture; a second picture of the same name becomes
`Name_1`, as a copy does); both go into the theme's `live/` folder, and **Delete** in the
formations view moves both to the trash. An animation is stored at up to 256 colours a
frame, up to 7,200 frames (two minutes at 60 fps, four at 30), video included. One over
about 6,300 frames gets slightly fewer dots so it fits the GPU's memory, and Omasim says so.
`--force` goes past 7,200 frames (to 100,000) at your own peril: the formation is bloated,
slow to load and may be unstable, the longer the fewer dots it gets, and Omasim warns you. With fewer particles (a lower
resolution, performance mode) the whole picture still shows, with fewer, bigger
dots, and small pictures (4,096 dots or fewer) always keep every dot.

## Window colours

![Window borders following Hypernova (pink and gold), then Breathing Lattice (blue and green)](readme/window-colours.webp)

With `match_window_colors` on (the default), window borders and the bar's accent take the
colours of the formation on screen, and change with it. Hyprland gets the new border
gradient as an `eval` request (the same `hl.config` call a theme's hyprland.lua makes)
and the shell recolours in place through its `applyTheme` IPC call. Both go straight to
their sockets, with no `hyprctl` or `omarchy-shell` process started: nothing reloads, the
borders change within about 10 ms of a switch, and the shell starts its own colour fade
10 to 15 ms after that. A formation's colours come
from its table in omasim.toml:

```toml
[3-breathing-lattice]
border = "#3ee8b0 #2fb4f5"   # active-border gradient stops
accent = "#2fb4f5"           # the bar's accent (defaults to the first border colour)
```

Formations without them lend their own, worked out ahead of time: in the background,
`omasim palette` renders each formation in the rotation offscreen, four seconds in (about
100 ms each), and takes its strongest hues, so the colours are ready the moment the
formation switches. Panel and notification borders follow the gradient too, since the
theme points them at it.

The colours also keep up as a formation changes on its own (`live_colors`, on by
default). Every 3 s the wallpaper point-samples its last frame: one blit to a 320-pixel
copy, read back, well under a millisecond and no measurable CPU. The new colours apply
only when the accent's hue has moved 24° or more, or a border colour has been replaced,
in two readings in a row, so a passing flicker never recolours the desktop. A formation
with `border`/`accent` in its table keeps those. Turning `match_window_colors` off, switching
theme, or stopping the service (`omasim restore-colors` runs as it stops) puts the theme's
own colours back.

With `live_colors` on, each window's border also shows what's right behind it. While
windows are open, the wallpaper's final picture (brightness, trails, bloom and all) is
copied at 320 pixels wide every 50 ms, riding on a frame the GPU draws anyway. Each window's
frame is read at 96 points and fitted with a gradient of up to 10 colours (Hyprland's
most) at whichever of 12 angles matches best. Borders never light up with nothing behind
them: over empty space they go black, and a point is never brighter than the particles
right behind it or close by.

The focused window still stands out (`focus_borders`, on by default): its border is never
darker than a mid grey, leaning on the formation's accent where nothing behind lights it,
so it shows even over black (as in the Omarchy formation), while every other window's
border keeps the live colours at 75% of their brightness (same hue and saturation), a
step behind the focused one where a busy formation such as Star Tunnel lights both. The
panel's **Unfocused borders** slider (in **System**) sets that share from 0 to 75%, or
0 to 100% in experimental mode (`unfocused_brightness`). With `focus_borders = false` (the **Focus borders** switch above it; the slider shows only while it's on), every border follows
what's behind it alike, the unfocused ones a little quieter. In a sparse
field of dots (rain, stars), the border takes a soft glow along the whole stretch inside
the field, so it doesn't flicker on and off between dots. Changes go to Hyprland as
per-window colours, only when they've moved enough to see, and its border animation fades
them in. With two windows open it costs about 0.3% of a core for Omasim, 1.3% for
Hyprland (which redraws the borders) and about 1.3 W on an Intel laptop; it skips the
bar's reserved area, and stops (giving every window the theme's border back) when
`live_colors` or `match_window_colors` goes off, a formation sets its own colours, or
performance mode is on (see [Performance mode](#performance-mode)).

## Several monitors

Every monitor shows the same simulation by default. It runs once, at the largest
monitor's resolution, and each other monitor gets one extra full-screen pass, showing the
middle of the scene cropped to its own shape (nothing is stretched; a 16:10 screen beside
a 16:9 one loses a sliver at the sides). Frames are drawn no faster than the slowest of
them refreshes.

With `screens = "independent"` (or **Same on every screen** off in the widget's
formations view, or `omasim screens independent`), each monitor runs its own simulation,
and can be given a formation of its own: pick the screen in the formations view, then
click a formation, or `omasim screen HDMI-A-1 hypernova`. A screen without one follows the
rotation; **Back to the rotation** (or `omasim screen HDMI-A-1 follow`) puts it back.
Each monitor's windows take the colours of the formation on it. Monitors can be plugged
in and out at any time; in mirror mode the simulation moves to whichever monitor is now
the largest, without restarting.

Independent monitors also keep settings of their own. The widget opens on the monitor it
was clicked on, and its sliders change that monitor only: the formation's view (density,
jitter, trails, speed, orbit, zoom, tilt, roll, move, camera, brightness, soften highlights,
colour, a picture's Turn), the particle shape, window opacity and frame rate. The same formation on
two monitors can look different on each. **Save to theme** keeps them in `config.toml`, in a table
per monitor and per formation on it:

```toml
[screen.DP-3]                # this monitor's drawing settings
particle_shape = "square"
fps = 165

[screen.DP-3.1-ocean-grid]   # Ocean Grid's view on this monitor, over its own
zoom = 40
```

`omasim set KEY VALUE --screen DP-3` and `omasim reset --screen DP-3` do the same from a
script. Mirrored (one shared simulation), every monitor uses the shared settings and
these tables wait unused; **Default**, saved, clears them. Settings about the machine
rather than a monitor (performance mode and its sliders, low battery, dimming with the
backlight, window colours, the GPU) are shared either way.

## The lock screen (opt-in)

`omasim lock-screen on` keeps the simulation running on the lock screen, with the
password field over it, on every monitor (or set it up along with everything else:
`omasim init omasim --lock-screen`, or the **Live lock screen** switch in the panel's
**System** group). It's off until you turn it on, because it changes
the lock that guards your session: `omasim init` ends by saying which lock screen is in
use. It puts a plugin of its own (`omasim.lock`, from `/usr/share/omasim/omarchy-lock`)
in place of Omarchy's lock, the way `omarchy plugin clone` does, but the plugin holds no
copy of the lock: it loads Omarchy's lock unchanged from the shell's own folder and adds
Omasim's layers beside it. The lock still takes the keyboard and checks the password; the
plugin adds a mirror of its field on a layer of its own, which Omasim lifts above the
lock along with the wallpaper. So an Omarchy update changes the lock as it would
Omarchy's own, with nothing for Omasim to rebuild. Before the displays blank the lock
waits a minute instead of 5 s, so the wallpaper is there to see, and the field shows on a
key press or mouse move, in its own screen's live colours.
`omasim lock-screen off` puts Omarchy's own lock back; `status` says what's installed.

Locking shows no flash: as the lock is asked for, the wallpaper covers the windows (a
10 ms cut), each screen saves a still of its current frame every 100 ms until the lock
is up (in `$XDG_RUNTIME_DIR/omasim`, readable only by you), a layer of the plugin's shows
it over the lock from the lock's first frame, and the live wallpaper goes over the lock as
soon as the lock is up. (Lifted any earlier, Hyprland leaves it out of the frames before
the lock's first, and the plain background showed for a moment.)

It fails safe:

- A plugin that doesn't load, or an Omarchy lock that no longer has what Omasim's field
  reads (the plugin checks as it loads, and then leaves the lock as Omarchy made it),
  leaves (or puts back) Omarchy's own lock, with `lock_screen` off.
- After every Omarchy update and at boot (Omarchy's `post-update` and `post-boot` hooks),
  `omasim lock-screen check` makes sure the plugin loaded and still fits, makes it again
  after an Omasim update, or falls back to Omarchy's own and tells you.
- Omasim lifts the wallpaper over the lock only once the plugin says the lock is up (or
  its field's layer has been open 1.5 s), so a lock without it (Omarchy's own, or one
  broken some other way) always keeps its own password field visible. The still over the
  lock goes as soon as the wallpaper is lifted, and 1.5 s after the lock is up whatever
  happens. If Omasim stops, the lock is Omarchy's as it is again within 15 s.
- `on`, `off` and `check` never change the lock screen while the session is locked, or
  when Hyprland or the shell can't say whether it is (swapping it then would take the
  lock away): they say so, and you run them again once unlocked. Hooks that run `check`
  while locked leave it for the next boot or update.

A clone of Omarchy's lock you made yourself is left alone: `on` refuses until it's
removed or disabled.

### The lock guard

Hyprland 0.56 has a bug: if a monitor disconnects and reconnects while the screen is
locked, it can close the lock screen's app (Omarchy's shell). The session stays locked
behind Hyprland's "lockscreen app died" screen, with nowhere to type a password. Omarchy's
own lock is affected the same way. Many DisplayPort monitors disconnect when their
screens turn off, so a lock that blanks the displays can trigger it when they wake.

Omarchy usually recovers by itself: it restarts the shell, and the new shell takes the
lock over. But it stops trying after five restarts in a minute, or if Hyprland is slow to
answer while it sets the displays up again. `omasim lock-screen on` therefore also turns
on `omasim-lock-guard`, a small user service. When the session is locked with no lock
screen for 12 s, it does what Omarchy does (`omarchy restart shell`, which locks again).
It keeps retrying after failures. It never unlocks anything, and it leaves a working lock
alone, whether that's the shell's lock or hyprlock. `off` turns the guard off. To use it
with Omarchy's own lock, run `systemctl --user enable --now omasim-lock-guard`. It logs to
the journal: `journalctl --user -u omasim-lock-guard`.

If it happens anyway:

1. Switch to a text console with Ctrl+Alt+F3 and log in there.
2. Run `hyprctl --instance 0 eval 'hl.clear_crashed_lockscreen()'`. `--instance 0` is the
   first running Hyprland, which is yours (`hyprctl instances` lists them). This clears
   Hyprland's failsafe screen and leaves the session unlocked, which is why it's done
   from a console you logged in to.
3. Log out of the console (Ctrl+D) and go back to your session with Ctrl+Alt+F1 (or the
   number in the failsafe screen's top-left corner).
4. Run `omarchy restart shell` in a terminal to bring the bar and the lock screen back.

A lasting fix on the monitor side is to turn off DisplayPort deep sleep in its on-screen menu. The monitor then stays connected while its
screen is off.

## Choosing a GPU

With more than one GPU (a desktop with a graphics card beside the processor's own, a
laptop with two), Omasim draws with the one your monitors are plugged into. A frame drawn
on one GPU and shown by another is copied between them every frame, and on some pairs (an
Intel iGPU drawing for screens on an NVIDIA card) it arrives black. Among GPUs with
monitors, or when that can't be told, it takes an integrated one first, for the power.

To choose one yourself, open **System** in the panel and click a GPU under **GPU**
(**Automatic** goes back), or from a terminal:

```
$ omasim gpu
  0000:01:00.0  NVIDIA GeForce RTX 5080  (discrete, monitors)   <- drawing
  0000:00:02.0  Intel(R) UHD Graphics 770 (RPL-S)  (integrated)
gpu = "auto"   (omasim gpu ID to choose one, omasim gpu auto to let Omasim)
$ omasim gpu 0000:01:00.0
```

The change applies at once: the wallpaper closes on one GPU and fades back in on the
other. It's kept in `config.toml` as `gpu = "0000:01:00.0"`, the GPU's PCI address (or
its vendor and device, `"10de:2c02"`, where the driver doesn't give one); a GPU that
isn't there any more falls back to automatic. The panel shows the choice only with more
than one GPU to choose from.

## Particles

Omasim draws 75% of each formation's particles (outside performance mode; **Density**
sets how many a formation has to begin with). Formations spread their particles over the
shape, so fewer keeps it evenly filled, just a little sparser, and costs the GPU less: on
an Iris Xe at 1920x1200, 75% saves 8 to 13% of each frame's GPU time and 50% saves 11 to
27%. The bloom and the other full-screen passes cost the same whatever the count, so the
saving is less than the share dropped.

Each particle is a small disc facing the camera, or a square with **Square particles** in
the panel (`particle_shape = "square"`). The two cover the same area, so a formation
looks as bright either way.

## Low battery

At 20% or less on battery (`low_battery_level`), performance mode comes on by itself, and
it goes off again on the charger (or once the battery is 5 points above the level). The
subtitle says LOW BATTERY while it's on for that reason.

- Turning it off by hand while the battery is low keeps it off until the battery recovers.
- **Shift-click** the speedometer (or add `--always`: `omasim performance off --always`) to
  make the choice stick: leaving performance mode that way turns the low-battery switch
  off for good, and entering it that way turns the switch back on. It's remembered in
  `~/.config/omasim/config.toml`.
- The panel's auto performance view (the 󰁨 button) has an **On low battery** switch, and
  `omasim set low_battery false` does the same.

## Blur

Hyprland blurs what's behind see-through surfaces (with Omarchy's Glassy windows, or
blur you turned on yourself; Omarchy's opaque mode, which `omasim init` sets, has it off),
and caches that blur while the wallpaper is still. A moving
wallpaper invalidates it on every frame, and re-blurring the screen costs far more than
Omasim's own drawing: on an Intel Iris Xe, about 30% of the GPU against Omasim's 5%. So
while the wallpaper moves, Omasim turns Hyprland's blur off, and turns it back on when the
wallpaper stops (paused, frozen in performance mode, locked, or Omasim stopped). It's a
runtime change only: your Hyprland config is never written, and a config reload is
picked up. See-through surfaces show the particles unblurred meanwhile. To keep the blur
and pay for it, set `pause_blur = false`.

Without the blur, moving particles behind see-through terminals make text harder to
read, and a terminal's own opacity can't be raised while it runs. So Omasim darkens its
own drawing behind each window on screen (rounded like Hyprland's corners), which reads
like a more opaque window: the panel's **Window opacity** slider, or `window_opacity`, from
0 (as the window's own see-through leaves it) to 1 (solid). Behind an 85% terminal, the
default 0.5 looks like about 92%.

## Video Force Wake: staying awake while media plays

Watching a video without touching the mouse shouldn't count as idle. Firefox and Chromium
ask the desktop to stay awake while they play, but on Hyprland that request usually goes
to the desktop portal, which accepts it and does nothing, so Omarchy's screensaver and
idle lock came on mid-video. So while any media player says it's playing (over MPRIS: a
browser playing a video, mpv, a music player), Omasim keeps the session awake itself,
with a Wayland idle inhibitor that Omarchy's idle service honours. Pausing or stopping
lets the idle timers run again. It looks every 3 s and never once the screen is locked
(a video left playing behind the lock doesn't keep the screens on). Music playing counts
too: turn it off with "Video Force Wake" under System in the panel, or
`video_force_wake = false`.

## Performance mode

<img src="readme/panel-performance.webp" align="right" width="278" alt="The panel in performance mode, its changed settings in the accent colour">

The speedometer button in the panel (or `omasim performance`) gets the wallpaper out of a game's
way. The bar icon turns into a speedometer while it's on. While it's on, its settings open
as their own group at the top of the panel's list: keep it moving (hover it for what it
does) and, while moving, its particles, sharpness and frame rate in the accent colour, in
place of the usual frame rate. They're the machine's, for every monitor, even with the
panel set to one. They apply live and are kept with Save, like the rest:

```toml
performance_keep_moving = true # keep it moving (false: the formation's still image)
performance_fps = 15           # moving: frame-rate cap
performance_particles = 0.25   # moving: share of each formation's particles drawn
performance_sharpness = 0.5    # moving: share of the screen's resolution rendered
```

**Moving** (the default) keeps the formation going at up to 15 fps, with an evenly spread
quarter of the formation's particles (dropped and brought back in place, without restarting it) drawn larger so the shape still reads, rendered at half
resolution and scaled up by the compositor. In Omasim's benchmark on the i7-1185G7 (`omasim
bench`), a frame of omasim's own formations takes 0.3 to 0.9 ms of GPU time this way,
against 0.8 to 1.3 ms for the full wallpaper, at half the frame rate. The screensaver keeps the same frame rate, particles
and resolution (performance mode may be on for a low battery rather than a game).

**Frozen** shows the formation's own still from the theme's `backgrounds/` (the one
owe shows whenever Omasim isn't drawing; Omasim renders one for any formation without it,
such as a newly imported one, as `<formation>.png`), then drops the surfaces, renderer and Vulkan
device: 0% CPU, 0% GPU, no GPU memory, waking every 2 s only to answer the bar. No screensaver starts on top of it.

Either way, live window colours go off while it's on: reading the screen behind every
window is the heaviest thing Omasim does besides drawing, so every window gets the theme's
border back. The setting is kept but can't be changed until performance mode ends (the
panel shows it off and locked; `omasim set live_colors` says why), and comes back with it.

Leaving performance mode brings the full wallpaper back at once, with the
particles that sat out already in the formation rather than flying back into it. Fullscreen games
already pause Omasim without it (owe reports them); performance mode is for windowed and
borderless ones.

### Auto performance mode

<img src="readme/panel-apps.webp" align="right" width="278" alt="The auto performance view: low battery and the app list">

Performance mode turns itself on while a listed program runs, and back off once the
programs that turned it on have all closed. Out of the box the list is Steam, Battle.net
and Minecraft (its launchers and the game itself); the panel's 󰁨 button opens it, where
each app has its own switch, apps can be added by program name or removed, and the whole
thing can be turned off. In omasim.toml:

```toml
auto_performance = true
performance_apps = "Steam, Battle.net, !Minecraft, lutris"   # ! = listed but off
```

Omasim looks at the running processes every two seconds. A program matches by its name
(or the start of it: "Battle.net" finds `Battle.net Launcher.exe` under Wine). Turning
performance mode on by hand keeps it on until you turn it off; turning it off while a
listed app runs keeps it off until those apps close.

## Install

```sh
curl -LO https://github.com/D-Molohon/omasim/releases/download/v1.2.8/omasim-1.2.8-1-x86_64.pkg.tar.zst
sudo pacman -U omasim-1.2.8-1-x86_64.pkg.tar.zst
omasim init omasim
```

The package is downloaded first because pacman only installs unsigned packages from a
local file, not straight from a URL.

To upgrade, download the new release the same way and `sudo pacman -U` it, then as your
user:

```bash
systemctl --user daemon-reload && systemctl --user restart omasim
omarchy restart shell
omasim init     # once: renames an older bar widget's link to omasim.panel
```

`omasim init omasim` installs the [Omasim theme](https://github.com/D-Molohon/omarchy-omasim-theme)
(a palette made from the formations) if it isn't installed yet, gives it its
formations, puts the bar widget in the bar, makes Omasim the screensaver, and starts the
wallpaper (the `omasim` user service, which then starts with every session). Running it
again changes only what's missing. Already installed the theme from the theme store? The
same command makes it live. Add `--lock-screen` to have the simulation keep running on
the lock screen too (see [The lock screen](#the-lock-screen-opt-in)).

To build from source instead, clone this repository and run `bin/install` (it needs a Rust
toolchain, from mise or rustup).

Or make any theme live, from the bar widget's **Make this theme live** button or:

```sh
omasim init            # the current theme; or omasim init THEME
```

This puts Omasim's eight formations into `~/.config/omarchy/themes/<theme>/live/` (for a
built-in theme, Omarchy lays that folder over it) and they start straight away, each with
a still image rendered for it. Add more with **Import from clipboard** in the formations
list or `omasim import FILE`.

The package needs Vulkan, Wayland, `owe` (part of Omarchy), `jq`, `wl-clipboard` and
ffmpeg 9.0 or newer (for videos).

It's the screensaver while a live theme is on, started by Omarchy's own idle service (see
above); nothing of Omarchy's is copied. The menu's Screensaver item (Super+Escape)
launches Omarchy's screensaver past its switch, so `omasim init` points it at
`omasim-screensaver || omarchy-launch-screensaver force` through an override in
`~/.config/omarchy/extensions/omarchy-menu.jsonc`; an override of that item you wrote
yourself is left alone. Versions before 1.2.8 copied Omarchy's idle plugin instead
(`$USER.idle`): `omasim init` removes that copy if it's unchanged, so Omarchy's current
idle runs again.

It also sets Omarchy's window mode to opaque (`omarchy hyprland window transparency
opaque`), so windows are solid whenever the wallpaper isn't live, and notes the mode it
found for `omasim uninstall` to put back. While the wallpaper is live, Omasim's own
Hyprland rule makes the windows Omarchy opts in to transparency see-through, at
`window_alpha` (default 0.85; `omasim set window_alpha 1` turns it off). Those are the
windows Omarchy tags `transparent-window`: terminals, Omawrite, 1Password, Nautilus,
Folio, LocalSend, the transparency hotkey's, and your own `o.transparent_window` lines in
`~/.config/hypr/looknfeel.lua`. Browsers and other apps stay solid. Omasim follows the tag
rather than copying the list, so Omarchy's changes to it apply by themselves. The whole
window fades, text included, as with Glassy.

### Uninstall

```sh
omasim uninstall
```

It undoes everything `omasim init` set up, then removes the package (`sudo pacman -R
omasim`, so it asks for your password): the bar widget comes off the bar, Omarchy's own
screensaver, menu entry and window style come back, the live lock screen (if you turned
it on) is switched off, and the wallpaper stops, putting your theme's border and bar
colours and Hyprland's blur back. Something you changed yourself, such as an edited copy
of an idle plugin an older Omasim made, or a menu line of your own, is left as you made it.

Your settings (`~/.config/omasim`) and the formations in your themes' `live/` folders
stay, in case you come back. `omasim uninstall --purge` removes those too, and the Omasim
theme unless it's the current one. `--keep-package` undoes the setup but leaves the
package installed.

Removed the package straight away with `sudo pacman -R omasim`? It runs the same undo for
everyone signed in. For an account that wasn't, by hand as that user:

```sh
omarchy plugin disable omasim.panel; rm -f ~/.config/omarchy/plugins/omasim{,.panel}
omarchy plugin remove "$USER.idle" --yes 2>/dev/null  # a copy of the idle plugin from before 1.2.8
grep -qx omasim ~/.local/state/omarchy/toggles/screensaver-off 2>/dev/null && rm ~/.local/state/omarchy/toggles/screensaver-off
omarchy plugin remove omasim.lock --yes 2>/dev/null; rm -f ~/.config/omarchy/hooks/post-{update,boot}.d/omasim-lock
omarchy hyprland window transparency transparent  # Omarchy's default (or the mode you had)
systemctl --user disable omasim 2>/dev/null
```

and delete the Omasim `system.screensaver` lines in
`~/.config/omarchy/extensions/omarchy-menu.jsonc`.

### What it needs, and what it doesn't do

- Omarchy on Hyprland. The wallpaper itself only needs a Wayland compositor with
  layer-shell, but theme following, window colours, the blur pause and the darkening behind
  windows talk to Omarchy and Hyprland.
- A Vulkan 1.3 GPU and driver (Mesa's Intel or AMD drivers, or NVIDIA's). There is no
  OpenGL or software fallback. Present timing (`VK_EXT_present_timing`, in Mesa's Intel
  driver) makes it lighter on power, but isn't required. So far it has been tested on
  Intel Iris Xe and an NVIDIA RTX 5080 (beside an Intel iGPU; see
  [Choosing a GPU](#choosing-a-gpu)); reports from AMD machines are welcome.
- Not X11, and not other desktops' wallpaper systems.
- Formations are a subset of JavaScript:
  no strings, objects, classes, `switch`, or code that runs once rather than per particle.
  A formation's code may be up to 256 KB, and only as long as the GPU's shader compiler
  takes well under a second over (big tables of numbers count extra); the more work each
  particle does, the fewer loop turns and then particles it gets, so a frame's work stays
  bounded. Files in `live/` must be the files themselves (a link there isn't followed,
  in any theme), named with letters, digits, `-` and `_` (others are listed with the
  reason).
  Imported formations with custom shaders or extra render passes can't be drawn; Omasim
  lists them with the reason.
- No audio reactivity, mouse interaction, or text.

### Tested versions

Each release is built and tested with exact versions, and `omasim version` prints what the
installed one was built with and which ffmpeg it finds:

| What | Tested | How it's held there |
|---|---|---|
| Rust | 1.100.1 (releases), 1.99.1 (oldest) | `native/rust-toolchain.toml`; `rust-version` in Cargo.toml |
| Crates: WebP (`image-webp` 0.2.4), PNG, GIF, JPEG, SVG (`resvg`), TIFF codecs, Vulkan, Wayland | the exact versions in `native/Cargo.lock` | `=` versions in Cargo.toml, and `--locked` builds; they're compiled in, so nothing else is installed for them |
| ffmpeg (videos) | 9.0.2 | the package depends on `ffmpeg>=2:9.0`; Omasim runs `/usr/bin/ffmpeg` and `/usr/bin/ffprobe` only, and refuses an older one |

ffmpeg's version is a floor, not an exact pin: it's shared with the rest of the system, and
pinning it would hold back every other upgrade. A newer ffmpeg is used, and `omasim version`
says it's untested.

### Least privilege

- **The service runs in a sandbox** (`omasim.service`).
  - It can write only its settings, the themes, their active copy, the trash and the GPU
    drivers' shader caches (Mesa's and NVIDIA's); the daemon itself, less (see below).
  - The rest of your home folder isn't visible to it, not even to read. The system is
    read-only.
  - It has no network at all (Unix sockets only), no privilege gain (`sudo` can't work
    from it), no new namespaces, no ptrace, and a system-call filter.
  - Its memory and task counts are capped.
  - `systemd-analyze --user security omasim` rates it 1.7 ("OK"); the points left are the
    GPU itself, the session's sockets, and options a user's own service manager doesn't
    offer.
- **ffmpeg runs confined.** Videos are the untrusted files parsed by C code, so each
  ffmpeg and ffprobe run is confined with Landlock and a seccomp filter. It may read the
  system's folders and the one video, write no file, and open no socket of any kind (no
  network), whatever the video holds. A kernel without Landlock runs it as before, still
  limited to plain file input.
- **The daemon confines itself, and a broker does the rest.** Hyprland's socket, the
  Omarchy shell's and the session bus can each start programs, and some of a theme's files
  (its `hyprland.lua`, `neovim.lua`) are code other programs run. So before the daemon
  reads any theme, it starts a small broker (a second `omasim` process) and confines
  itself with Landlock, for good, every thread and every program it starts:
  - it can't connect to any socket but the broker's (and the Wayland and Hyprland event
    connections it already has), make socket files, or signal anything outside itself;
  - it can write only its settings, its private runtime folder, temporary files and the
    shader caches; not a theme's files, not the trash.
  The broker answers only the daemon that started it, and does only what Omasim needs,
  checked: border colours and the blur (it writes the Lua itself), the rule lifting
  Omasim's layers over the lock, Hyprland's read-only queries, the lock screen's calls,
  whether media is playing, owe's status and the background, and writing, renaming or
  trashing files in a theme's `live/` and `backgrounds/` folders only. A fault that took
  over the daemon could recolour your borders, but not start a program or plant code.
  The socket rules need a kernel with Landlock 9 (`omasim status` and the daemon's log
  say when it's older): an older kernel confines file writes only.
- **Only Omasim's own layers go over the lock.** Hyprland's `above_lock` rule matches
  layer names carrying a random id the daemon makes at each start and tells only its
  lock plugin, so an app with a Wayland connection (a sandboxed one included) can't open
  a layer that shows over the lock screen.

### Supply chain

- **Builds use only what's pinned.** `bin/build` fetches exactly what `native/Cargo.lock`
  pins, each crate checked against its recorded checksum, and then builds offline
  (`--frozen`) with the pinned toolchain.
- **Builds are reproducible.** The same source gives the same binary in any folder, so a
  release can be rebuilt and compared.
- **Installed binaries can be audited.** With `cargo-auditable` installed, the binary
  carries its dependency list, so `cargo audit bin /usr/bin/omasim` checks an installed
  copy against advisories published later.
- **One script checks it all.** `bin/supply-chain` runs the checks before a release (needs
  `cargo-deny` and `cargo-audit`):
  - the toolchain is the pinned one, and the lock is complete;
  - `cargo deny` (`native/deny.toml`): RustSec advisories, yanked versions, permissive
    licences only, crates.io only, no git dependencies;
  - `cargo audit`;
  - with `--rebuild`, two builds in two folders compared byte for byte.

## Bar widget

`extras/omarchy-plugin/omasim` is an Omarchy shell bar widget for the wallpaper.

![The bar icon, and the speedometer it turns into in performance mode](readme/bar-icons.png)

<table><tr>
<td><img src="readme/panel.webp" width="278" alt="The panel's main view: sliders for the running formation"></td>
<td><img src="readme/panel-formations.webp" width="278" alt="The formations view: rotation order, switches and import"></td>
</tr><tr><td align="center">Sliders</td><td align="center">Formations</td></tr></table>

- **Sliders** (the main view) change the running formation live, in groups that open and
  shut from their titles:
  - **Simulation**: density, jitter, trails (0% none, 100% the formation's own, up to
    200%; a formation without trails starts at off, with Star Tunnel's as its 100%), speed
    (down to frozen) and orbit.
  - **Camera** (shut at first): **Zoom** (0 is the formation's own framing; 100 is a
    quarter of the distance, -100 four times it), **Tilt** (degrees round the formation:
    90 looks straight down, and on over the top to ±180, upside down from the far side),
    **Roll** (turns the picture about the line of sight), **Move X/Y** (slides the
    formation across the screen) and **Camera X/Y/Z** (moves the camera right, up and back
    while it stays aimed at the formation; below 0, Z flies on forward through it). Each
    has − and + buttons (hold to repeat), and **Randomise** puts the camera somewhere new
    (Shift: every slider, kept within the usual reach).
  - **Colour** (shut at first): saturation, red, green and blue, with **Randomise** and
    **Reset colours**.
  - **System**: brightness, soften highlights, window opacity, square particles, dim with
    screen brightness, Video Force Wake, Live lock screen, Match window colours (with Live
    window colours, Focus borders and Unfocused borders), the GPU (with more than one),
    Uncapped (experimental mode only) and the frame rate.
  - **Performance mode** (while it's on): Keep it moving, and its particles, sharpness and
    frame rate.

  Click a slider's number to type a value instead (Enter sets it, Esc cancels); typed
  values can go past the slider's ends where Omasim allows, such as a speed of 5. Changes
  stay in memory, marked **unsaved**, until **Save to theme** writes each formation's into
  `live/omasim.toml` (keeping its comments) and the rest into `~/.config/omasim/config.toml`. **Reset** drops every unsaved change, in
  every formation; **Default** puts every formation and most settings at Omasim's
  defaults (and the formation's own suggestions) until you save, or Reset brings the saved ones back
  (window colours' live and focus borders, Video Force Wake, the lock screen and the GPU stay as
  they are).
  The frame-rate slider offers the usual rates up to the screen's refresh rate (15, 30 and
  60 at 60 Hz; 15 to 165 at 165 Hz), and a typed rate snaps to the nearest of those.
- **Formations** (click the formation's name or "1 / 8"; the arrow goes back): every
  formation in rotation order. The switch puts one in or out of the rotation, the arrows
  move it earlier or later, and clicking a name shows it now. These save to the theme
  straight away. The pencil renames one (up to 20 characters, so it fits the list; Enter
  saves, Esc cancels): its files, still and settings are renamed with it. The copy button
  duplicates one, with its frames, still and settings (unsaved ones too), as `Name_1`
  (`Name_2` for a copy of that, cut to fit 20 characters), right after the original.
  Formations Omasim can't draw show why.
- **Import from clipboard** (in the Formations view): copy a `.formation.js` file's text
  or formation code (an export from particles.casberry.in works too), or a picture, then
  click. Omasim checks it can draw it, names it from its title, adds it to the theme and
  shows it. **Open image…** beside it chooses a picture or GIF in the file picker instead
  (see [Pictures and GIFs](#pictures-and-gifs)).
- The **speedometer** button turns performance mode on and off; the previous and next
  arrows above the auto performance and speedometer buttons switch formations (hidden while
  performance mode holds the wallpaper still, without the buttons below them moving).
- **Experimental mode**: click the bar icon or the panel's background six times quickly
  (again to leave). Zoom, Move and Camera then reach 255 each way, jitter 10, density and
  trails 500%, unfocused borders 100%, and the **Uncapped** switch shows. It's kept at once
  in `config.toml`.
- Scroll on the icon, or press ←/→ in the panel, to switch formations (the targeted
  screen's, with independent screens). Scrolling over the panel's sliders scrolls the panel;
  it doesn't change them.
- Click **NEXT IN m:ss** under the formation's name to hold the rotation on the current
  formation; it shows **HELD** until clicked again, then the countdown carries on from
  where it stopped.
- When something can't be done (an app that's already listed, a formation that can't be
  deleted, a value Omasim refuses), the panel says why under the formation's name for a
  few seconds.

`omasim init` adds the widget to the bar. To add it by hand instead:

```sh
ln -s /usr/share/omasim/omarchy-plugin/omasim ~/.config/omarchy/plugins/omasim.panel
omarchy-shell shell rescanPlugins
omarchy plugin enable omasim.panel --section right
```

The shell keeps the panel files it loaded at startup, so after upgrading Omasim run
`omarchy restart shell` to pick up the new panel; `rescanPlugins` alone isn't enough.

## Settings

Global settings live in `~/.config/omasim/config.toml`; the bar widget's **Save to theme** and the
app list write there. Top-level settings in a theme's `omasim.toml` still count, but
config.toml overrides them. A theme can't set the machine-wide switches (`experimental`,
`uncapped`, `lock_screen`, `gpu`, `video_force_wake`, `screens`, `screen_formations`,
`hold`, the app list, low battery and `pause_on_battery`): themes come from anywhere, so
those come from `config.toml` only.

```toml
interval = 900          # seconds per formation (0 = never rotate)
fps = 30                # frame-rate cap, 1 to 240 (a rate that doesn't divide the refresh is averaged)
pause_on_battery = false
dim_with_brightness = true # dim with the display backlight (the shell's brightness slider)
match_window_colors = true # window borders and the bar accent follow the formation
live_colors = true        # ...and keep following it as it changes
pause_blur = true         # turn Hyprland's blur off while the wallpaper moves
focus_borders = true      # with live colours, the focused window's border always shows
unfocused_brightness = 0.75 # ...and the others' at this share of the live colours (0-0.75, 0-1 in experimental mode)
experimental = false      # experimental mode: six quick clicks on the bar icon or panel background
uncapped = false          # experimental mode only: Density past 200% isn't held to 2 million particles (unstable)
lock_screen = false       # set by `omasim lock-screen on|off`, not by hand
video_force_wake = true    # no screensaver or idle lock while media plays
particle_shape = "circle" # or "square"
window_opacity = 0.5      # how much of the wallpaper is hidden behind windows, 0 to 1
low_battery = true        # performance mode on by itself when the battery runs low...
low_battery_level = 20    # ...at this percentage or less, on battery
screens = "mirror"        # "independent": one simulation per monitor
screen_formations = ""    # independent: "HDMI-A-1=3-breathing-lattice, DP-1=0-star-tunnel"
gpu = "auto"              # or an id from `omasim gpu`: the GPU that draws (see Choosing a GPU)
brightness_floor = 0.3    # gain at 0% backlight; 1 at 100%
hold = false              # the rotation is held (omasim hold); saved with hold_left, its seconds left
auto_performance = true
performance_apps = "Steam, Battle.net, Minecraft"   # ! before a name switches it off
performance_keep_moving = true # performance mode: lighter (true) or a frozen still (false)
performance_fps = 15
performance_particles = 0.25
performance_sharpness = 0.5
```

### Formation settings: omasim.toml

Each theme's `live/omasim.toml` has a table per formation:

```toml
[defaults]              # put first: seeds every table below it
brightness = 1.0

[0-star-tunnel]         # file name without .formation.js or .html
enabled = true          # false leaves it out of the rotation
order = 0               # rotation order (default: by file name)
distance = 150          # the formation's own camera distance, its framing (default 100)
height = 30             # camera height, which sets the tilt when `tilt` isn't given
zoom = 0                # from that framing: 100 is a quarter of the distance, -100 four times it
tilt = 20               # degrees round the formation, -180 to 180 (90 looks straight down)
roll = 0                # degrees the picture turns, -180 to 180
move_x = 0              # the formation slid right (and move_y up), -100 to 100
camera_x = 0            # the camera moved right, up, back (camera_y, camera_z), -100 to 100
orbit = 0.5             # auto-rotate speed (2 = a turn every 2 min; 0 = still)
speed = 0.5             # animation speed (0 freezes the formation's motion)
brightness = 0.9        # gain; < 1 dims for dark themes
soften_highlights = 0.3 # compresses bright particles (0 = off)
saturation = 1.2        # colour: 0 grey, 1 as drawn, 2 twice as vivid (the panel's Colour)
red = 1                 # how much red, green and blue light shows: 0 to 2, 1 as drawn
green = 0.9
blue = 1.1
density = 100           # dots each way, percent: 25 to 200, 500 in experimental mode (the panel's Density)
jitter = 0              # how much the particles shake: 0 (still) to 1 (10 in experimental mode)
trails = 100            # how long its trails last, percent of its own: 0 to 200 (500 in experimental mode); one without trails: Star Tunnel's are 100
border = "#f2337f #9b4dff"  # window border gradient while this one shows (optional)
accent = "#9b4dff"      # the bar's accent while this one shows (optional)
const.SPREAD = 16       # overrides `const SPREAD = <number>;` in the formation code
```

`brightness` and `soften_highlights` add a hue-preserving tone pass as the last post-processing
step: `out = brightness · x / (1 + highlights · x)` on the brightest channel. Bright,
dense formations (spheres, planets) can look harsh on a dark desktop; `brightness = 0.3`
to `0.8` with `soften_highlights` around `0.5` tames them without losing the glow.

`saturation`, `red`, `green` and `blue` (the widget's **Colour** group, with its own
**Randomise** and **Reset colours**) recolour the simulation's light, the particles and their bloom,
before the theme's background shows through, so the background keeps its colour.

With `dim_with_brightness` on, Omasim reads the backlight that the Omarchy shell's brightness
slider and keys set (the device `omarchy-hw-display` picks) twice a second while the
wallpaper is visible, and multiplies each formation's `brightness` by
`brightness_floor + (1 − brightness_floor) × backlight`. The screensaver follows it too.

`const.NAME` overrides a numeric `const` in the formation code. Many site formations
expose knobs like `SCALE` or `SPREAD` at the top.

## Commands

At a terminal, a command says in a line what's showing afterwards (or what went wrong);
when its output goes to a script or the panel, it's the daemon's JSON status, as
`omasim status` always gives. A formation is named by its file (`6-conduits`, `conduits`)
or the name the panel shows (`"Ocean Grid"`). `man omasim` has every command, option
and setting.

| Command | Does |
|---|---|
| `omasim` / `omasim daemon` | run the wallpaper (the user service does this) |
| `omasim next` / `omasim prev` | switch formation now; restarts the rotation countdown |
| `omasim screens mirror\|independent` | one simulation on every monitor (the default), or one each |
| `omasim screen MONITOR FORMATION` / `omasim screen MONITOR follow` | give a monitor its own formation (independent screens), or put it back on the rotation |
| `omasim gpu` / `omasim gpu ID\|auto` | list the GPUs Omasim can draw with (and the one it does), or choose one; kept at once in `config.toml` |
| `omasim hold [on\|off\|toggle]` | hold the rotation on the current formation, or resume the countdown where it stopped (also: click NEXT IN in the bar widget). Kept across restarts |
| `omasim goto NAME` | show a formation now (`6-conduits` or just `conduits`) |
| `omasim enable NAME` / `omasim disable NAME` | put a formation in or out of the rotation (saved to the theme) |
| `omasim move NAME up\|down\|first\|last` | change the rotation order (saved to the theme) |
| `omasim init [THEME] [--lock-screen]` | make a theme live with Omasim's own formations (`--lock-screen`: the live lock screen too) |
| `omasim lock-screen [on\|off\|check\|status]` | the live lock screen (see [The lock screen](#the-lock-screen-opt-in)) |
| `omasim uninstall [--purge] [--keep-package]` | undo what init set up, then remove the package (see [Uninstall](#uninstall)) |
| `omasim version` | what it was built and tested with, and the ffmpeg it finds |
| `omasim help` | the command list |
| `omasim import FILE` / `omasim import -` | add a formation: a `.formation.js` file, a Casberry export (HTML page or Three.js module), just formation code, or a picture (`-` reads stdin, e.g. `wl-paste \| omasim import -`) |
| `omasim image FILE` | a picture, GIF or video as a formation (`--name NAME`, `--dots N`, `--layers 1-4`, `--force`); see [Pictures and GIFs](#pictures-and-gifs) |
| `omasim pick` | choose a picture, GIF or video in the desktop's file picker and add it |
| `omasim performance [on\|off\|toggle] [--always]` | performance mode: a lighter wallpaper, or a frozen frame with the GPU released; `--always` makes the low-battery switch follow the choice for good |
| `omasim palette FILE` | a formation's border and accent colours, as JSON |
| `omasim still FILE OUT.png` | renders a formation's still image (`--size WxH`, `--distance`, `--zoom`, `--tilt`, `--roll`, …) |
| `omasim app add\|remove\|enable\|disable NAME` | the programs that turn performance mode on |
| `omasim rename FORMATION NEW NAME` | rename a formation (up to 20 characters): its files, frames, still, settings and any screen showing it follow |
| `omasim delete FORMATION` | moves a formation's page, frames and still to the trash and drops its settings |
| `omasim duplicate FORMATION` | copies a formation, its frames, still and settings, as `Name_1`, right after it (and its earlier copies) |
| `omasim restore-colors` | put the theme's own border and accent colours back (the service runs it as it stops) |
| `omasim status` | JSON: theme, formations, current one, paused and why, next switch |
| `omasim reload` | re-read `live/`, `omasim.toml` and `config.toml` |
| `omasim set KEY VALUE [FORMATION \| --screen MONITOR]` | adjust the running formation now: `density`, `jitter`, `trails`, `brightness`, `soften_highlights`, `saturation`, `red`, `green`, `blue`, `zoom`, `tilt`, `roll`, `move_x`, `move_y`, `camera_x`, `camera_y`, `camera_z`, `distance`, `height`, `orbit`, `speed`, `const.NAME`, and globally `fps`, `interval`, `particle_shape`, `window_opacity`, `dim_with_brightness`, `brightness_floor`, `match_window_colors`, `live_colors`, `focus_borders`, `unfocused_brightness`, `pause_blur`, `video_force_wake`, `experimental`, `uncapped`, `low_battery`, `low_battery_level`, `auto_performance`, `performance_keep_moving`, `performance_fps`, `performance_particles`, `performance_sharpness` (`man omasim` lists them all; `experimental`, `uncapped`, `low_battery*` and `auto_performance` are kept at once, without `omasim save`; `omasim lock-screen on\|off` switches the lock screen) |
| `omasim save` | write the adjustments: formation ones to the theme's `live/omasim.toml`, global ones to `~/.config/omasim/config.toml` |
| `omasim reset` / `omasim reset all` | drop the current formation's unsaved adjustments / every formation's |
| `omasim defaults` | every formation, the panel's settings (frame rate, window opacity, particle shape, brightness and colour following, performance settings) and the interval at Omasim's defaults (and each formation's own suggestions), until `omasim save`; the lock screen, blur, live and focus borders, unfocused brightness, Video Force Wake, the GPU, experimental mode, low battery, the app list and brightness floor stay as they are |
| `omasim screensaver` | start the screensaver; `omasim-screensaver` is the idle-service wrapper |
| `omasim shot FILE PNG` / `omasim bench FILE` | render a formation offscreen / measure its cost |
| `omasim clip FILE OUTDIR` | frames ending on the still, for a theme's intro video |

Imports, order and on/off go into both the installed theme
(`~/.config/omarchy/themes/<theme>/live`) and the active copy, so they survive the next
`omarchy theme set`.

## Cost

Omasim's own drawing, measured with `omasim bench` on an Intel i7-1185G7 (Iris Xe) at
1920×1200 over Omasim's own formations, at the default 75% of the particles:

| fps | GPU time |
|---|---|
| 15 | 1.2–1.4% |
| 30 (the default) | 2.4–2.8% |
| 60 | 4.9–5.7% |
| Performance mode (15 fps, 25% of the particles, half resolution) | 0.4–0.5% |

The daemon itself takes about 1.2% of one CPU core at 30 fps. Hyprland compositing a moving
wallpaper adds a little less GPU time than Omasim's own drawing, and far more with blur (see
[Blur](#blur)), so the frame rate is the biggest lever. With present timing Hyprland
composites once per frame rather than twice. On that laptop with a quiet desktop, the
whole chip draws 1.2 W with a still wallpaper, 3.9 W with Omasim at 30 fps and 2.5 W at
15 fps, on the performance power profile; the balanced profile takes about a third less.

Memory is about 20 MB resident. While paused (covered by a fullscreen window, locked,
displays off) Omasim draws nothing and uses no measurable CPU.

The frame rate only changes how smoothly it's drawn, never how fast anything moves. Each
frame advances the simulation by exactly the refreshes it covers (four at 15 fps on a
60 Hz screen), not by the wall clock, which wobbles by a few ms and made particles
stutter. Physics steps once per refresh on 60 Hz screens (every other one at 120 Hz),
so every frame takes the same number of steps; at other rates (75, 144 Hz) it steps at
60 Hz. The formation's clock and the camera orbit run in seconds, and trails fade by
time rather than per frame. `OMASIM_TRACE_FRAMES=1 omasim daemon` logs each frame's step. `orbit = 2` is
one revolution every two minutes at any fps.

## Development

```sh
bin/build && native/target/release/omasim daemon
native/target/release/omasim shot formations/hypernova.formation.js out.png --time 8
OMASIM_GPU_PROFILE=1 native/target/release/omasim bench formations/conduits.formation.js   # GPU ms per pass
```

`native/fuzz` holds cargo-fuzz targets for the picture decoders (`picture`) and the
formation compiler (`formation`), with seed files: `cd native/fuzz && cargo +nightly fuzz run picture`.

## Credits

Omasim started as a native player for [particles.casberry.in](https://particles.casberry.in)
exports. It has since been rewritten with its own physics, renderer, formation language
and formations, and still imports Casberry exports for personal use.

Omasim is an independent project by [D-Molohon](https://github.com/D-Molohon), not part of
Omarchy.

Omasim's own formations (`formations/`) are part of Omasim and share its MIT licence.
Formations imported from particles.casberry.in belong to their authors there and are for
your own use; Omasim doesn't ship any, and none of that site's code is in Omasim: Omasim
reads an export's formation code and settings and runs them on its own physics and
renderer. Formation code uses Omasim's own names (`param`, `size`, header settings); an
imported formation keeps its original names under `// @compat casberry`. The bloom,
trails and colour conversion are ported from three.js (MIT); see
[THIRD-PARTY.md](THIRD-PARTY.md).
