import QtQuick
import QtQuick.Controls
import Quickshell
import Quickshell.Io
import Quickshell.Hyprland
import qs.Ui
import qs.Commons
import qs.Commons as Commons

// Bar widget for Omasim, the live particle wallpaper. The panel shows the running
// formation and adjusts it while it renders through `omasim set`; nothing reaches the
// theme's omasim.toml until Save. Scroll on the icon to switch formations. Clicking the
// formation's name swaps the sliders for the formation list (order, on/off, import).
Panel {
  id: root
  moduleName: "omasim.panel"
  ipcTarget: "omasim.panel"

  // The panel's text in the language picked under Setup > Language, from i18n/<code>.json;
  // a string with no translation stays in English (the key is the English text).
  property var strings: Commons.Translations { directory: Qt.resolvedUrl("i18n") }
  property var status: ({})
  property bool available: false
  property real wheelAccumulator: 0
  // The monitor the panel is set to (independent screens), with what it shows and its
  // settings, from the status's screens.
  readonly property var targetScreen: root.screenTarget !== "" ? root.screenShows(root.screenTarget) : null
  // Independent screens: each monitor has its own settings, and the sliders show and
  // change the targeted one's. Shared (mirrored): one set, for every monitor.
  readonly property bool perScreen: root.independent && !!root.targetScreen
  readonly property var screenOpts: root.perScreen ? root.targetScreen : root.status
  readonly property var opts: root.perScreen && root.targetScreen.options ? root.targetScreen.options : (status.options || ({}))
  readonly property bool live: available && !!status.active
  readonly property bool performance: available && !!status.performance
  // A desktop reports no battery (null): its low-battery controls stay hidden.
  // Performance mode holding the wallpaper still (not "Keep it moving"): no rotation, no
  // drawing, so what only matters while it draws waits.
  readonly property bool frozen: performance && !status.performance_keep_moving
  readonly property bool hasBattery: status.battery !== null && status.battery !== undefined
  readonly property color fg: root.bar ? root.bar.foreground : Commons.Color.foreground
  readonly property color dim: Qt.darker(fg, 1.4)

  // Slider moves arrive far faster than a process per move is worth; send the latest
  // value for each key every 60 ms while dragging.
  property var pending: ({})
  // The last import's outcome, shown under the Import button.
  property string importMessage: ""
  property bool importFailed: false
  // "main" (sliders) or "formations" (the list). Each fits without scrolling.
  property string view: "main"

  function send(key, value) {
    var p = root.pending
    p[key] = value
    root.pending = p
    if (!sendTimer.running) sendTimer.start()
  }

  function flush() {
    var p = root.pending
    root.pending = ({})
    for (var key in p) root.setting(key, String(p[key]))
  }

  // One setting: the targeted monitor's own while screens are independent (machine-wide
  // ones are everyone's either way), else the shared one.
  function setting(key, value) {
    root.run(root.perScreen ? ["set", key, value, "--screen", root.screenTarget] : ["set", key, value])
  }

  // The formation whose delete button has been clicked once (a second click deletes).
  property string armedDelete: ""
  // The formation whose name is being edited in the formations list.
  property string renaming: ""
  // Experimental mode, turned on and off by clicking the bar icon or the panel's
  // background six times quickly (six, so the icon's clicks, which open and close the
  // panel, leave it as it was). Kept by the daemon in config.toml. It lets the camera's
  // moves reach 255 each way instead of 100.
  readonly property bool experimental: status.experimental === true
  readonly property int moveReach: experimental ? 255 : 100
  // Every slider row showing under `from` (or with `all` false, only the Move and
  // Camera rows), each passed to `act`.
  // Every setting of the whole theme back (`reset all`: as saved; `defaults`), dropping
  // what any slider was just stepped to so it shows the change at once. `from` is the
  // settings column (its id isn't seen from here).
  function wholeTheme(from, args) {
    root.eachSlider(from, true, function(s) { s.stepped = NaN })
    root.run(args)
  }

  function eachSlider(from, all, act, group) {
    var only = group || "camera"
    function walk(item) {
      var kids = item.children || []
      for (var i = 0; i < kids.length; i++) {
        var k = kids[i]
        if (k.randomize !== undefined && k.setTo !== undefined) {
          if (k.visible && (all || k.group === only)) act(k)
        } else {
          walk(k)
        }
      }
    }
    walk(from)
  }
  // A switch as tall as a line of its row's label (a section header: caption size, bold),
  // so a row with one is no taller than its text; the shell's own is sized for a row of
  // controls. It takes up just its track, and its hover ring spills a little past it.
  FontMetrics {
    id: labelMetrics
    font.family: root.bar ? root.bar.fontFamily : Style.font.family
    font.pixelSize: Style.font.caption
    font.bold: true
  }
  component RowSwitch: Item {
    id: slimSwitch
    property alias checked: knob.checked
    property alias foreground: knob.foreground
    property alias interactive: knob.interactive
    signal toggled()
    implicitWidth: knob.trackWidth
    implicitHeight: knob.trackHeight
    ToggleSwitch {
      id: knob
      anchors.centerIn: parent
      trackHeight: Math.max(10, Math.round(labelMetrics.height))
      cursorPad: Style.space(3)
      onToggled: slimSwitch.toggled()
    }
  }

  // Which groups of settings are open; kept while the shell runs. Camera starts shut.
  property bool openSimulation: true
  property bool openCamera: false
  property bool openSystem: true
  property bool openColor: false
  // Performance mode's own group, at the top while it's on.
  property bool openPerformance: true

  // A titled group of settings that opens and shuts when its title is clicked. Shut, it
  // folds to nothing (its rows stay, so Shift+Randomize still reaches them).
  component SettingsGroup: Column {
    id: grp
    property string title: ""
    property bool open: true
    signal toggled()
    default property alias content: body.data
    visible: root.live
    width: parent ? parent.width : 0
    // The gap below the title is the body's own (top padding), so it folds away too.
    spacing: 0

    PanelSeparator { foreground: root.fg }
    Item { width: 1; height: Style.space(8) }
    Item {
      width: parent.width
      implicitHeight: groupTitle.implicitHeight + Style.space(4)
      Text {
        id: chevron
        anchors.left: parent.left
        anchors.verticalCenter: parent.verticalCenter
        text: grp.open ? "󰅀" : "󰅂"
        color: Qt.darker(root.fg, 1.4)
        font.family: root.bar ? root.bar.fontFamily : Style.font.family
        font.pixelSize: Style.font.caption
      }
      PanelSectionHeader {
        id: groupTitle
        anchors.left: chevron.right
        anchors.leftMargin: Style.space(6)
        anchors.verticalCenter: parent.verticalCenter
        text: grp.title
        foreground: titleHover.hovered ? Qt.lighter(root.fg, 1.4) : root.fg
        fontFamily: root.bar ? root.bar.fontFamily : Style.font.family
      }
      HoverHandler { id: titleHover; cursorShape: Qt.PointingHandCursor }
      MouseArea { anchors.fill: parent; onClicked: grp.toggled() }
    }
    Item {
      width: parent.width
      height: grp.open ? body.implicitHeight : 0
      clip: true
      // Folded rows don't take clicks or keyboard focus (Shift+Randomize still sets them).
      enabled: grp.open
      Behavior on height { NumberAnimation { duration: 120; easing.type: Easing.OutCubic } }
      Column {
        id: body
        width: parent.width
        topPadding: Style.space(8)
        spacing: Style.space(8)
      }
    }
  }

  property int taps: 0
  Timer { id: tapTimer; interval: 600; onTriggered: root.taps = 0 }
  function tap() {
    root.taps += 1
    tapTimer.restart()
    if (root.taps < 6) return
    root.taps = 0
    var on = !root.experimental
    root.run(["set", "experimental", on ? "true" : "false"])
    if (!root.opened) root.open()
    root.view = "main"
    root.showError(on ? strings.t("Experimental mode on: zoom, Move and Camera reach 255 each way, jitter 10, density and trails 500%, unfocused borders 100%, and the Uncapped switch shows")
                      : strings.t("Experimental mode off: zoom, Move and Camera reach 100 each way, jitter 1, density and trails 200%, unfocused borders 75%, Uncapped off. Values set past these come back when it's on again"))
  }
  readonly property var picture: (root.perScreen ? root.targetScreen.picture : status.picture) || null
  // The formation shown has trails of its own (Star Tunnel's streaks): the Trails
  // slider starts at 100% for it, and at OFF for the rest.
  // Live colours colour each window's border: Match window colours and Live colours on,
  // not locked off by performance mode or by a formation's own colours.
  readonly property bool liveColorsAtWork: !!status.match_window_colors && !!status.live_colors
                                           && !status.live_colors_locked && !status.colors_fixed
  readonly property bool hasTrails: !!(root.perScreen ? root.targetScreen.trails : status.trails)
  // The formation's own orbit (its @spin; 0 when it doesn't spin): Orbit's default.
  readonly property real ownOrbit: Number((root.perScreen ? root.targetScreen.orbit_own : status.orbit_own) || 0)
  Timer { id: disarmTimer; interval: 3000; onTriggered: root.armedDelete = "" }

  // Commands run one at a time, so each one's answer can be read: the daemon replies
  // with its status, or with what went wrong, which the panel shows for a few seconds.
  // A newer `set` of the same setting replaces one still waiting.
  // Independent screens: the monitor that clicking a formation gives it to ("" = the
  // rotation, every screen that follows it).
  property string screenTarget: ""
  readonly property var screenList: root.status.screens || []
  readonly property bool manyScreens: screenList.length > 1
  readonly property bool independent: root.status.screens_mode === "independent"
  // The monitor this panel's bar is on: independent, the panel starts out acting on it
  // (the formation clicked, previous and next), not on the rotation, until another target
  // is picked.
  // `bar` is the shell's one bar, drawn on every monitor, so the monitor is the one whose
  // bar window this widget is in (as the shell's Workspaces widget finds it). Read when the
  // panel opens: the widget is in the bar that was clicked then.
  property string barScreen: ""
  function myScreen() {
    var w = root.QsWindow.window
    return w && w.screen ? w.screen : null
  }
  property bool targetPicked: false
  // Opened on a screen showing a formation of its own, the panel wears that formation's
  // colours (its border and accents), as that screen's windows do; the shell's theme,
  // shared by every screen, follows the rotation's.
  readonly property var ownPalette: {
    var s = root.screenShows(root.barScreen)
    return s && s.own && s.palette && s.palette.border && s.palette.border.length ? s.palette : null
  }
  readonly property color accent: root.ownPalette ? root.ownPalette.accent : Commons.Color.accent
  // Tooltips' borders: the panel's own border colour (a screen's formation's, or the
  // theme's popup border), its first if a gradient. Not the theme's tooltip colour, which
  // a theme may set apart from its popups' and which then didn't match the panel around it.
  readonly property color tipBorder: root.panelBorder().color
  // A button's tooltip is a child of its own, drawn with the theme's tooltip border (its
  // colour, and a width of its own, thinner than the panel's): it's found and given the
  // panel's whole border, colour and width.
  function tintTip(button) {
    for (var i = 0; i < button.data.length; i++) {
      var c = button.data[i]
      if (c.panelBorder !== undefined) c.panelBorder = Qt.binding(function() { return root.tipBorder })
      if (c.background && c.background.borderSpec !== undefined)
        c.background.borderSpec = Qt.binding(function() { return root.panelBorder() })
    }
  }
  function shellBorder() {
    return Border.surfaceSpec("popups", "border", Commons.Color.popups.border, Math.max(1, Style.space(2)))
  }
  function panelBorder() {
    var base = root.shellBorder()
    if (!root.ownPalette) return base
    var g = Border.resolvedGradient(root.ownPalette.border.join(" ") + " 45deg", base.color, 1)
    return { color: g.colors[0], widths: base.widths, gradient: g }
  }
  function homeTarget() {
    return root.independent && root.screenShows(root.barScreen) ? root.barScreen : ""
  }
  function pickTarget(name) {
    root.targetPicked = true
    root.screenTarget = name
  }
  // Status arrives after the panel opens, and the mode or the monitors can change while
  // it's open: until a target is picked, it follows this monitor.
  // Back to one simulation for every monitor (from the command line, say): a monitor
  // picked before is no target any more.
  onIndependentChanged: {
    if (!root.independent) { root.targetPicked = false; root.screenTarget = "" }
    if (!root.targetPicked) root.screenTarget = root.homeTarget()
  }
  onScreenListChanged: {
    // A screen that's been unplugged can't be picked any more.
    if (root.screenTarget !== "" && !root.screenShows(root.screenTarget)) { root.targetPicked = false; root.screenTarget = "" }
    if (!root.targetPicked) root.screenTarget = root.homeTarget()
  }
  // The formation on the target screen, or the rotation's.
  function shownName() {
    var s = root.screenTarget !== "" ? root.screenShows(root.screenTarget) : null
    return s && s.formation ? s.formation : root.status.current
  }
  // The formations the rotation steps through, in its order.
  function rotationNames() {
    return (root.status.formations || []).filter(function(f) { return f.enabled && f.supported }).map(function(f) { return f.name })
  }
  // Previous or next: the target screen's formation, else the rotation.
  function step(by) {
    if (root.screenTarget === "") { root.run([by > 0 ? "next" : "prev"]); return }
    var names = root.rotationNames()
    if (!names.length) return
    var at = names.indexOf(root.shownName())
    var to = at < 0 ? (by > 0 ? 0 : names.length - 1) : (at + by + names.length) % names.length
    root.run(["screen", root.screenTarget, names[to]])
  }
  // The GPUs Omasim can draw with, and the one it does.
  readonly property var gpuList: root.status.gpus || []
  readonly property var gpuInUse: {
    for (var i = 0; i < gpuList.length; i++) if (gpuList[i].current) return gpuList[i]
    return null
  }
  // "Intel(R) UHD Graphics 770 (RPL-S)" reads as "Intel UHD Graphics 770".
  function gpuLabel(g) {
    return String(g.name || g.id).replace(/\((R|TM)\)/gi, "").replace(/\s*\([^)]*\)\s*$/, "").replace(/\s+/g, " ").trim()
  }

  function screenShows(name) {
    for (var i = 0; i < root.screenList.length; i++) if (root.screenList[i].name === name) return root.screenList[i]
    return null
  }

  property var runQueue: []
  property string errorMessage: ""
  Timer { id: errorTimer; interval: 6000; onTriggered: root.errorMessage = "" }

  function showError(message) {
    var m = String(message || "").trim().replace(/^omasim: /, "")
    if (!m) return
    root.errorMessage = m.charAt(0).toUpperCase() + m.slice(1)
    errorTimer.restart()
  }

  // Commands go through the running daemon's own program (it knows every command that
  // daemon does; `omasim` on the PATH may be another version). Status, which every
  // version answers, finds it.
  readonly property string client: root.status.client || "omasim"

  function run(args) {
    // A newer value for the same setting (of the same formation) replaces one still waiting.
    var q = root.runQueue.filter(function(a) { return !(args[0] === "set" && a[0] === "set" && a[1] === args[1] && a.slice(3).join(" ") === args.slice(3).join(" ")) })
    root.runQueue = q.concat([args])
    if (!runProc.running) runNext()
  }

  function runNext() {
    if (!root.runQueue.length) { refreshSoon.restart(); return }
    runProc.command = [root.client].concat(root.runQueue[0])
    root.runQueue = root.runQueue.slice(1)
    runProc.answered = false
    runProc.running = true
  }

  Process {
    id: runProc
    property bool answered: false
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: {
        var line = String(text || "").trim().split("\n").pop()
        if (!line) return
        try {
          var r = JSON.parse(line)
          runProc.answered = true
          if (r.error) root.showError(r.error)
          else if (r.theme !== undefined) { root.status = r; root.available = true }
        } catch (e) {}
      }
    }
    stderr: StdioCollector { id: runErr; waitForEnd: true }
    onExited: function(code) {
      if (code !== 0 && !runProc.answered) root.showError(runErr.text || strings.t("Omasim couldn't do that"))
      root.runNext()
    }
  }

  // The refresh rate the frame-rate slider works to, rounded (59.95 Hz counts as 60):
  // the targeted monitor's while screens are independent (each draws at its own rate);
  // shared, the slowest monitor's, since every monitor shows the frames it gets.
  function frameRefresh() {
    var slowest = 0
    var ms = Hyprland.monitors.values
    for (var i = 0; i < ms.length; i++) {
      var hz = ms[i].lastIpcObject && ms[i].lastIpcObject.refreshRate ? Math.round(ms[i].lastIpcObject.refreshRate) : 0
      if (hz <= 0) continue
      if (root.perScreen && ms[i].name === root.screenTarget) return hz
      if (!slowest || hz < slowest) slowest = hz
    }
    return slowest || 60
  }

  // A share typed into a percentage box: a whole number is a percentage ("1" 1%, "80"
  // 80%, as is anything with "%"), a decimal up to `most` a share ("0.5" 50%), and a
  // larger one a percentage ("12.5" 12.5%).
  function percent(t, most) {
    var n = root.number(t)
    if (isNaN(n)) return NaN
    return /%/.test(t) || !/\./.test(t) || n > most ? n / 100 : n
  }

  // The first number in typed text ("×1.5" -> 1.5), or NaN.
  function number(text) {
    var m = String(text).match(/-?\d*\.?\d+/)
    return m ? parseFloat(m[0]) : NaN
  }

  function refresh() {
    if (!statusProc.running) statusProc.running = true
  }

  // A formation's name as written in its file (`// @name`: "Star Tunnel_1"), else made
  // from its file name.
  function titleFor(name) {
    var list = root.status.formations || []
    for (var i = 0; i < list.length; i++) if (list[i].name === name && list[i].title) return list[i].title
    return root.prettyName(name)
  }

  function prettyName(name) {
    // "0-ocean-grid" -> "Ocean Grid"
    var s = String(name || "").replace(/^\d+[-_]/, "").replace(/[-_]+/g, " ")
    return s.replace(/\b\w/g, function(c) { return c.toUpperCase() })
  }

  function subtitle() {
    if (!root.available) return strings.t("OMASIM ISN'T RUNNING")
    if (!root.status.active) return strings.t("THIS THEME ISN'T LIVE")
    var at = root.screenTarget !== "" ? root.rotationNames().indexOf(root.shownName()) : -1
    var parts = [(root.screenTarget !== "" && at >= 0 ? (at + 1) + " / " + root.rotationNames().length : (root.status.index + 1) + " / " + root.status.count)
                 + (root.screenTarget !== "" ? " · " + root.screenTarget : "")]
    if (root.view === "apps") {
      if (root.status.performance_battery) return strings.t("ON · LOW BATTERY")
      if (!root.status.auto_performance) return strings.t("OFF")
      var on = (root.status.performance_apps || []).filter(function(a) { return a.on && a.running })
      return on.length ? strings.t("%1 RUNNING").arg(on.map(function(a) { return a.name }).join(", ").toUpperCase()) : strings.t("WATCHING · NOTHING RUNNING")
    }
    // One word, so it fits beside the hold and the buttons; the auto button's colour says
    // whether an app turned it on.
    if (root.performance) parts.push(root.status.performance_battery ? strings.t("LOW BATTERY") : root.status.performance_keep_moving ? strings.t("PERFORMANCE") : strings.t("FROZEN"))
    else if (root.status.paused) parts.push(strings.t("PAUSED · %1").arg(strings.t(String(root.status.pause_reason)).toUpperCase()))
    return parts.join(" · ")
  }

  // The rotation countdown, which holds and resumes the rotation when clicked. A hold
  // shows whatever else is going on, so it's never forgotten.
  function timerText() {
    if (!root.available || !root.status.active || root.view === "apps") return ""
    if (root.status.held) return "󰏤 " + strings.t("HELD")
    if (root.frozen || root.status.paused || root.status.next_in_s < 0) return ""
    var s = root.status.next_in_s
    return strings.t("NEXT IN %1").arg(root.clock(s))
  }

  // The countdown in fewer letters, for when the subtitle doesn't fit beside the buttons.
  function shortTimer(t) {
    var s = root.status.next_in_s
    return s >= 0 && t === strings.t("NEXT IN %1").arg(root.clock(s)) ? strings.t("NEXT %1").arg(root.clock(s)) : t
  }

  // Seconds as m:ss.
  function clock(s) {
    return Math.floor(s / 60) + ":" + ("0" + (s % 60)).slice(-2)
  }

  function subtitleTail() {
    return root.available && root.status.active && root.view !== "apps" && root.status.unsaved ? strings.t("UNSAVED") : ""
  }

  implicitWidth: button.implicitWidth
  implicitHeight: button.implicitHeight

  Component.onCompleted: refresh()
  onOpenedChanged: if (opened) { view = "main"; renaming = ""; barScreen = myScreen() ? myScreen().name : ""; targetPicked = false; screenTarget = homeTarget(); refresh() }

  Timer {
    interval: 1000
    running: root.opened
    repeat: true
    onTriggered: root.refresh()
  }
  Timer { id: sendTimer; interval: 60; onTriggered: root.flush() }
  Timer { id: refreshSoon; interval: 150; onTriggered: root.refresh() }

  // Import from the clipboard: a formation file or formation code (exports from
  // particles.casberry.in are read too, for the user's own use), or a picture or GIF (a
  // copied image, or a copied image file). Omasim checks it can draw it, adds it to the
  // theme and shows it. A copied image is taken as the image, not any text offered with it.
  Process {
    id: importProc
    command: ["sh", "-c", "t=$(wl-paste --list-types 2>/dev/null | grep -m1 -xE '(image/(png|apng|jpeg|gif|webp|svg\\+xml|bmp|tiff|qoi|x-icon|vnd\\.microsoft\\.icon|x-tga|x-portable-[a-z]+)|video/(mp4|quicktime|webm|x-matroska|x-msvideo))'); if [ -n \"$t\" ]; then wl-paste --type \"$t\"; else wl-paste --no-newline; fi 2>/dev/null | omasim import - 2>&1"]
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: root.importFinished(text)
    }
  }

  // Import a picture or GIF chosen in the desktop's file picker (the XDG portal's, as
  // Omarchy's apps open it). It lives with the bar widget, not the popup, so it carries
  // on if the popup closes while the picker has focus; the outcome shows on reopening.
  Process {
    id: pickProc
    command: ["sh", "-c", "omasim pick 2>&1"]
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: root.importFinished(text)
    }
  }

  // An import's last line is the daemon's answer (or {"cancelled":true} from the picker);
  // anything before it is a note, or the error when there's no answer.
  function importFinished(text) {
    var out = String(text || "").trim()
    try {
      var r = JSON.parse(out.split("\n").pop())
      if (r.cancelled) {
        root.importMessage = ""
        return
      }
      root.importFailed = !!r.error
      root.importMessage = r.error ? r.error : strings.t("Added %1").arg(root.titleFor(r.imported))
    } catch (e) {
      root.importFailed = true
      root.importMessage = out.split("\n").pop().replace(/^omasim: /, "") || strings.t("Import failed")
    }
    root.refresh()
  }

  Process {
    id: statusProc
    command: ["omasim", "status"]
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: {
        try {
          root.status = JSON.parse(String(text || "").trim())
          root.available = true
        } catch (e) {
          root.available = false
        }
      }
    }
    onExited: function(code) { if (code !== 0) root.available = false }
  }

  // Clicking the icon twice quickly makes a double-click, which the icon doesn't take, so
  // it would fall through to the bar's strip, where a double-click steps the bar's
  // background (clear, glassy, opaque). This takes it first, under the icon only. Taken,
  // a double-click's second click isn't a click any more, so it does what that click
  // would have.
  MouseArea {
    anchors.fill: parent
    z: -1
    acceptedButtons: Qt.LeftButton
    onPressed: function(mouse) { mouse.accepted = false }
    onDoubleClicked: function(mouse) { mouse.accepted = true; root.toggle(); root.tap() }
  }

  BarIconButton {
    id: button
    anchors.fill: parent
    bar: root.bar
    // A speedometer while performance mode is on.
    text: root.performance ? "󰓅" : "󰙴"
    onPressed: function(b) { root.toggle(); root.tap() }
    onWheelMoved: function(delta) {
      var wheel = Util.wheelSteps(root.wheelAccumulator, delta)
      root.wheelAccumulator = wheel.remainder
      if (wheel.steps !== 0) root.run([wheel.steps > 0 ? "prev" : "next"])
    }
  }

  KeyboardPanel {
    id: panel
    anchorItem: button
    owner: root
    bar: root.bar
    borderSpec: root.panelBorder()
    open: root.opened
    focusTarget: panel.loadedContent
    contentWidth: panel.fittedContentWidth(Style.space(360))
    contentHeight: panel.fittedContentHeight(panel.loadedContentHeight, Style.space(720))

    content: PanelKeyCatcher {
      implicitHeight: column.implicitHeight
      anchors.fill: parent
      onCloseRequested: root.close()
      onTabRequested: function(direction) { root.switchPanel(direction) }
      // Left/Right do what the arrow buttons do: the targeted screen's formation, and
      // nothing while performance mode holds the wallpaper still.
      onMoveRequested: function(dx, dy) { if (dx !== 0 && root.live && !root.frozen && root.view !== "apps") root.step(dx > 0 ? 1 : -1) }

      // Scrolls when the content is taller than the panel can be (performance mode shows
      // its settings above the sliders), instead of spilling past the panel's edge.
      Flickable {
        id: panelFlick
        anchors.fill: parent
        contentWidth: width
        contentHeight: column.implicitHeight
        clip: true
        boundsBehavior: Flickable.StopAtBounds
        flickableDirection: Flickable.VerticalFlick
        interactive: contentHeight > height
        ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }

        // Clicks on the panel's background count towards experimental mode's six.
        MouseArea {
          width: panelFlick.width
          height: Math.max(column.implicitHeight, panelFlick.height)
          z: -1
          onClicked: root.tap()
        }

        Column {
          id: column
          width: panelFlick.width
          spacing: Style.space(12)

          // ---------- Hero: formation · position, and prev/next over the mode buttons ----------
          Item {
            width: parent.width
            implicitHeight: Math.max(heroIcon.implicitHeight, heroLabels.implicitHeight, navButtons.visible ? navButtons.implicitHeight : 0)

            Text {
              id: heroIcon
              textFormat: Text.PlainText
              text: root.view === "formations" ? "󰁍" : root.view === "apps" ? "󰓅" : "󰙴"
              color: root.fg
              font.family: root.bar.fontFamily
              font.pixelSize: Style.font.display
              width: Style.font.display * 1.2
              horizontalAlignment: Text.AlignHCenter
              anchors.left: parent.left
              anchors.verticalCenter: parent.verticalCenter
            }

            // The icon, name and "1 / 7" all switch between the sliders and the list.
            MouseArea {
              id: heroHit
              enabled: root.live
              hoverEnabled: true
              cursorShape: enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
              anchors.left: parent.left
              anchors.right: heroLabels.right
              anchors.top: parent.top
              anchors.bottom: parent.bottom
              onClicked: root.view = root.view === "main" ? "formations" : "main"
            }

            Column {
              id: heroLabels
              anchors.left: heroIcon.right
              anchors.leftMargin: Style.space(14)
              anchors.right: navButtons.left
              anchors.rightMargin: Style.space(8)
              anchors.verticalCenter: parent.verticalCenter
              spacing: Style.space(2)

              Row {
                width: parent.width
                spacing: Style.space(6)
                Text {
                  id: heroName
                  text: root.view === "apps" ? strings.t("Auto performance") : root.live ? root.titleFor(root.shownName()) : "Omasim"
                  textFormat: Text.PlainText
                  color: root.fg
                  font.family: root.bar.fontFamily
                  font.pixelSize: Style.font.title
                  font.bold: true
                  font.underline: heroHit.containsMouse
                  elide: Text.ElideRight
                  width: Math.min(implicitWidth, parent.width - heroChevron.width - parent.spacing)
                }
                Text {
                  id: heroChevron
                  visible: root.live
                  text: root.view !== "main" ? "󰅃" : "󰅀"
                  textFormat: Text.PlainText
                  color: root.dim
                  font.family: root.bar.fontFamily
                  font.pixelSize: Style.font.body
                  anchors.verticalCenter: heroName.verticalCenter
                }
              }
              Row {
                id: subtitleRow
                width: parent.width
                clip: true
                property string head: root.subtitle()
                property string fullTimer: root.timerText()
                property string tail: root.subtitleTail()
                // The parts share the width: the countdown shortens first, then the head
                // and the tail cut off with an ellipsis, so nothing runs under the buttons.
                readonly property string headText: head + (fullTimer || tail ? " · " : "")
                readonly property string tailText: (fullTimer ? " · " : "") + tail
                readonly property bool roomy: allMetrics.advanceWidth <= width
                property string timer: roomy ? fullTimer : root.shortTimer(fullTimer)
                readonly property real timerWidth: timer ? timerMetrics.advanceWidth : 0
                TextMetrics {
                  id: allMetrics
                  text: subtitleRow.headText + subtitleRow.fullTimer + (subtitleRow.tail ? subtitleRow.tailText : "")
                  font: subtitleHead.font
                }
                TextMetrics {
                  id: timerMetrics
                  text: subtitleRow.timer
                  font: subtitleHead.font
                }
                Text {
                  id: subtitleHead
                  text: subtitleRow.headText
                  textFormat: Text.PlainText
                  color: root.dim
                  font.family: root.bar.fontFamily
                  font.pixelSize: Style.font.caption
                  font.bold: true
                  font.letterSpacing: 1.2
                  elide: Text.ElideRight
                  width: Math.max(0, Math.min(implicitWidth, subtitleRow.width - subtitleRow.timerWidth))
                }
                Text {
                  id: timerLabel
                  visible: subtitleRow.timer !== ""
                  text: subtitleRow.timer
                  textFormat: Text.PlainText
                  color: timerMouse.containsMouse || root.status.held ? root.fg : root.dim
                  font.family: root.bar.fontFamily
                  font.pixelSize: Style.font.caption
                  font.bold: true
                  font.letterSpacing: 1.2
                  font.underline: timerMouse.containsMouse
                  MouseArea {
                    id: timerMouse
                    anchors.fill: parent
                    anchors.margins: -4
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: {
                      // Show it straight away; the next refresh confirms it.
                      root.status = Object.assign({}, root.status, { held: !root.status.held })
                      root.run(["hold", "toggle"])
                    }
                  }
                }
                Text {
                  visible: subtitleRow.tail !== ""
                  text: subtitleRow.tailText
                  elide: Text.ElideRight
                  width: Math.max(0, Math.min(implicitWidth, subtitleRow.width - subtitleRow.timerWidth - subtitleHead.width))
                  textFormat: Text.PlainText
                  color: root.dim
                  font.family: root.bar.fontFamily
                  font.pixelSize: Style.font.caption
                  font.bold: true
                  font.letterSpacing: 1.2
                }
              }
              Text {
                visible: root.errorMessage !== ""
                width: parent.width
                text: "󰀦 " + root.errorMessage
                textFormat: Text.PlainText
                wrapMode: Text.Wrap
                color: Commons.Color.urgent
                font.family: root.bar.fontFamily
                font.pixelSize: Style.font.caption
                MouseArea { anchors.fill: parent; onClicked: root.errorMessage = "" }
              }
            }

            // A 2x2 grid: previous and next above, auto performance and performance mode
            // below them. When performance mode hides the arrows their cells keep their
            // space, so the buttons under them never move.
            Grid {
              id: navButtons
              visible: root.live
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              columns: 2
              columnSpacing: Style.space(4)
              rowSpacing: 0
              readonly property bool arrows: root.view !== "apps" && !root.frozen && root.status.count > 1
              PanelActionButton {
                iconText: "󰒮"
                Component.onCompleted: root.tintTip(this)
                tooltipText: root.screenTarget !== "" ? strings.t("Previous formation on %1").arg(root.screenTarget) : strings.t("Previous formation")
                foreground: root.dim
                hoverColor: root.fg
                opacity: navButtons.arrows ? 1 : 0
                enabled: navButtons.arrows
                onClicked: root.step(-1)
              }
              PanelActionButton {
                iconText: "󰒭"
                Component.onCompleted: root.tintTip(this)
                tooltipText: root.screenTarget !== "" ? strings.t("Next formation on %1").arg(root.screenTarget) : strings.t("Next formation")
                foreground: root.dim
                hoverColor: root.fg
                opacity: navButtons.arrows ? 1 : 0
                enabled: navButtons.arrows
                onClicked: root.step(1)
              }
              // Which apps turn performance mode on by themselves.
              PanelActionButton {
                iconText: "󰁨"
                Component.onCompleted: root.tintTip(this)
                tooltipText: strings.t("Auto performance mode: the apps and the low battery that turn it on")
                foreground: root.view === "apps" || root.status.performance_auto ? root.accent : root.dim
                hoverColor: root.view === "apps" ? root.accent : root.fg
                onClicked: root.view = root.view === "apps" ? "main" : "apps"
              }
              // Performance mode: a lighter (or frozen) wallpaper while gaming.
              PanelActionButton {
                iconText: "󰓅"
                Component.onCompleted: root.tintTip(this)
                tooltipText: (root.performance ? strings.t("Leave performance mode: back to the full wallpaper") : strings.t("Performance mode: a lighter or frozen wallpaper, to stay out of a game's way"))
                  + (root.hasBattery ? "\n" + (root.performance ? strings.t("Shift-click: also stop a low battery turning it on") : strings.t("Shift-click: also let a low battery turn it on")) : "")
                foreground: root.performance ? root.accent : root.dim
                hoverColor: root.performance ? root.accent : root.fg
                onClicked: root.run(["performance", "toggle"])
                // Shift-click makes the choice stick for low battery too (--always). The
                // button's own click carries no modifiers, so this reads them.
                MouseArea {
                  anchors.fill: parent
                  acceptedButtons: Qt.LeftButton
                  cursorShape: Qt.PointingHandCursor
                  onClicked: function(mouse) {
                    var to = root.performance ? "off" : "on"
                    root.run((mouse.modifiers & Qt.ShiftModifier) ? ["performance", to, "--always"] : ["performance", to])
                  }
                }
              }
            }
          }

          // ---------- Not live yet: offer Omasim's own formations ----------
          Column {
            visible: root.available && !root.live
            width: parent.width
            spacing: Style.space(12)
            PanelSeparator { foreground: root.fg }
            Text {
              width: parent.width
              wrapMode: Text.Wrap
              textFormat: Text.PlainText
              text: strings.t("This theme has no live wallpaper yet. Start it with Omasim's own eight formations (a wave grid, a magnetic field, a star tunnel and more), then import your own from the formations list.")
              color: root.dim
              font.family: root.bar.fontFamily
              font.pixelSize: Style.font.body
            }
            Button {
              anchors.right: parent.right
              text: strings.t("Make this theme live")
              iconText: "󰐊"
              foreground: root.fg
              fontFamily: root.bar.fontFamily
              bordered: true
              onClicked: root.run(["init"])
            }
          }

          // ---------- Apps view: what turns performance mode on by itself ----------
          Column {
            visible: root.live && root.view === "apps"
            width: parent.width
            spacing: Style.space(8)

            PanelSeparator { foreground: root.fg }

            Item {
              width: parent.width
              implicitHeight: Math.max(autoLabel.implicitHeight, autoSwitch.implicitHeight)
              Column {
                id: autoLabel
                anchors.left: parent.left
                anchors.right: autoSwitch.left
                anchors.rightMargin: Style.space(8)
                anchors.verticalCenter: parent.verticalCenter
                PanelSectionHeader {
                  text: strings.t("Turn on automatically")
                  foreground: root.fg
                  fontFamily: root.bar.fontFamily
                }
                Text {
                  width: parent.width
                  wrapMode: Text.Wrap
                  text: root.status.auto_performance
                    ? strings.t("While a switched-on app below runs; off again once the apps that turned it on have closed")
                    : strings.t("Off: the apps below no longer turn performance mode on")
                  color: root.dim
                  font.family: root.bar.fontFamily
                  font.pixelSize: Style.font.caption
                }
              }
              RowSwitch {
                id: autoSwitch
                checked: !!root.status.auto_performance
                foreground: root.fg
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                onToggled: root.run(["set", "auto_performance", checked ? "false" : "true"])
              }
            }

            // Low battery: on by itself at the level, off again on the charger.
            Item {
              visible: root.hasBattery
              width: parent.width
              implicitHeight: Math.max(batteryLabel.implicitHeight, batterySwitch.implicitHeight)
              Column {
                id: batteryLabel
                anchors.left: parent.left
                anchors.right: batterySwitch.left
                anchors.rightMargin: Style.space(8)
                anchors.verticalCenter: parent.verticalCenter
                PanelSectionHeader {
                  text: strings.t("On low battery")
                  foreground: root.fg
                  fontFamily: root.bar.fontFamily
                }
                Text {
                  width: parent.width
                  wrapMode: Text.Wrap
                  text: (root.status.low_battery
                    ? strings.t("At %1% or less on battery; off again on the charger. Shift-clicking the speedometer also turns this on or off").arg(Math.round(root.status.low_battery_level || 20))
                    : strings.t("Off: a low battery leaves the wallpaper as it is"))
                    + " · " + (root.status.on_battery ? strings.t("now %1%") : strings.t("now %1%, plugged in")).arg(Math.round(root.status.battery || 0))
                  color: root.dim
                  font.family: root.bar.fontFamily
                  font.pixelSize: Style.font.caption
                }
              }
              RowSwitch {
                id: batterySwitch
                checked: !!root.status.low_battery
                foreground: root.fg
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                onToggled: root.run(["set", "low_battery", checked ? "false" : "true"])
              }
            }

            // The battery level that turns it on; written once the slider is let go.
            OmasimSlider {
              visible: !!root.status.low_battery && root.hasBattery
              bar: root.bar
              accent: root.accent
              label: strings.t("Level")
              minimum: 5; maximum: 50; step: 1
              typedMinimum: 1; typedMaximum: 99
              value: root.status.low_battery_level || 20
              format: function(v) { return Math.round(v) + "%" }
              onReleased: function(v) { root.run(["set", "low_battery_level", String(Math.round(v))]) }
            }

            PanelSeparator { foreground: root.fg }

            Repeater {
              model: root.status.performance_apps || []
              delegate: Item {
                required property var modelData
                width: column.width
                implicitHeight: Math.max(appName.implicitHeight, appSwitch.implicitHeight)
                opacity: root.status.auto_performance ? 1 : 0.5

                Column {
                  anchors.left: parent.left
                  anchors.right: appRemove.left
                  anchors.rightMargin: Style.space(8)
                  anchors.verticalCenter: parent.verticalCenter
                  Text {
                    id: appName
                    text: modelData.name
                    textFormat: Text.PlainText
                    color: modelData.on ? root.fg : root.dim
                    font.family: root.bar.fontFamily
                    font.pixelSize: Style.font.body
                    elide: Text.ElideRight
                    width: parent.width
                  }
                  Text {
                    visible: !!modelData.running
                    text: modelData.on ? "● " + strings.t("Running") : strings.t("Running, ignored")
                    textFormat: Text.PlainText
                    color: modelData.on ? root.accent : root.dim
                    font.family: root.bar.fontFamily
                    font.pixelSize: Style.font.caption
                  }
                }
                PanelActionButton {
                  id: appRemove
                  readonly property bool armed: root.armedDelete === "app:" + modelData.name
                  anchors.right: appSwitch.left
                  anchors.rightMargin: Style.space(6)
                  anchors.verticalCenter: parent.verticalCenter
                  iconText: armed ? "󰗨" : "󰆴"
                  Component.onCompleted: root.tintTip(this)
                  tooltipText: armed ? strings.t("Click again to remove %1").arg(modelData.name) : strings.t("Remove from the list")
                  foreground: armed ? Commons.Color.urgent : root.dim
                  hoverColor: armed ? Commons.Color.urgent : root.fg
                  onClicked: {
                    if (armed) {
                      root.armedDelete = ""
                      root.run(["app", "remove", modelData.name])
                    } else {
                      root.armedDelete = "app:" + modelData.name
                      disarmTimer.restart()
                    }
                  }
                }
                RowSwitch {
                  id: appSwitch
                  checked: !!modelData.on
                  foreground: root.fg
                  anchors.right: parent.right
                  anchors.verticalCenter: parent.verticalCenter
                  onToggled: root.run(["app", checked ? "disable" : "enable", modelData.name])
                }
              }
            }

            // Add a program: its name as it runs (what `ps` or the window's app shows).
            Item {
              width: parent.width
              implicitHeight: Math.max(addBox.height, addButton.implicitHeight)
              Rectangle {
                id: addBox
                anchors.left: parent.left
                anchors.right: addButton.left
                anchors.rightMargin: Style.space(8)
                anchors.verticalCenter: parent.verticalCenter
                height: addField.implicitHeight + Style.space(12)
                radius: Math.min(4, Style.cornerRadius)
                color: addField.activeFocus ? Qt.rgba(root.fg.r, root.fg.g, root.fg.b, 0.08) : "transparent"
                border.width: 1
                border.color: Qt.rgba(root.fg.r, root.fg.g, root.fg.b, addField.activeFocus ? 0.5 : 0.25)
                TextInput {
                  id: addField
                  anchors.fill: parent
                  anchors.leftMargin: Style.space(8)
                  anchors.rightMargin: Style.space(8)
                  verticalAlignment: TextInput.AlignVCenter
                  color: root.fg
                  selectionColor: Qt.rgba(root.fg.r, root.fg.g, root.fg.b, 0.3)
                  font.family: root.bar.fontFamily
                  font.pixelSize: Style.font.body
                  clip: true
                  selectByMouse: true
                  function add() {
                    var n = text.trim()
                    if (n.length) { root.run(["app", "add"].concat(n.split(/\s+/))); text = "" }
                  }
                  onAccepted: add()
                  Keys.onEscapePressed: function(event) { text = ""; focus = false; event.accepted = true }
                  Keys.onLeftPressed: function(event) { cursorPosition = Math.max(0, cursorPosition - 1); event.accepted = true }
                  Keys.onRightPressed: function(event) { cursorPosition = Math.min(length, cursorPosition + 1); event.accepted = true }
                  Text {
                    visible: !addField.text && !addField.activeFocus
                    anchors.verticalCenter: parent.verticalCenter
                    text: strings.t("Program name, e.g. lutris")
                    color: root.dim
                    font: addField.font
                  }
                }
              }
              Button {
                id: addButton
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                text: strings.t("Add")
                iconText: "󰐕"
                foreground: root.fg
                fontFamily: root.bar.fontFamily
                bordered: true
                onClicked: addField.add()
              }
            }
          }

          // ---------- Formations view: which ones rotate, in what order; import ----------
          Column {
            visible: root.live && root.view === "formations"
            width: parent.width
            spacing: Style.space(8)

            PanelSeparator { visible: root.available && !!root.status.theme; foreground: root.fg }

            // Several monitors: one simulation on all of them, or one each with a
            // formation of its own.
            Item {
              // Also with one monitor left while screens are independent: the way back.
              visible: root.manyScreens || root.independent
              width: parent.width
              implicitHeight: Math.max(screensLabel.implicitHeight, screensSwitch.implicitHeight)
              Column {
                id: screensLabel
                anchors.left: parent.left
                anchors.right: screensSwitch.left
                anchors.rightMargin: Style.space(8)
                anchors.verticalCenter: parent.verticalCenter
                Text {
                  text: strings.t("Same on every screen")
                  textFormat: Text.PlainText
                  color: root.fg
                  font.family: root.bar.fontFamily
                  font.pixelSize: Style.font.body
                }
                Text {
                  width: parent.width
                  wrapMode: Text.Wrap
                  text: root.independent ? strings.t("Each screen runs its own; pick a screen below to give it a formation") : strings.t("One simulation, shown on all %1 screens").arg(root.screenList.length)
                  textFormat: Text.PlainText
                  color: root.dim
                  font.family: root.bar.fontFamily
                  font.pixelSize: Style.font.caption
                }
              }
              RowSwitch {
                id: screensSwitch
                checked: !root.independent
                foreground: root.fg
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                onToggled: { root.targetPicked = false; root.screenTarget = checked && root.screenShows(root.barScreen) ? root.barScreen : ""; root.run(["screens", checked ? "independent" : "mirror"]) }
              }
            }
            Flow {
              visible: root.independent
              width: parent.width
              spacing: Style.space(6)
              Button {
                text: strings.t("Rotation")
                foreground: root.screenTarget === "" ? root.accent : root.dim
                fontFamily: root.bar.fontFamily
                bordered: root.screenTarget === ""
                onClicked: root.pickTarget("")
              }
              Repeater {
                model: root.independent ? root.screenList : []
                delegate: Button {
                  required property var modelData
                  text: modelData.name + (modelData.own ? " · " + strings.t("own") : "")
                  foreground: root.screenTarget === modelData.name ? root.accent : root.dim
                  fontFamily: root.bar.fontFamily
                  bordered: root.screenTarget === modelData.name
                  onClicked: root.pickTarget(modelData.name)
                }
              }
              Button {
                visible: root.screenTarget !== "" && !!(root.screenShows(root.screenTarget) || {}).own
                text: strings.t("Back to the rotation")
                iconText: "󰑐"
                foreground: root.fg
                fontFamily: root.bar.fontFamily
                onClicked: root.run(["screen", root.screenTarget, "follow"])
              }
            }

            PanelSectionHeader {
              visible: root.available && !!root.status.theme
              text: root.screenTarget !== "" ? strings.t("Formations · click one to show it on %1").arg(root.screenTarget) : strings.t("Formations · click a name to show it")
              foreground: root.fg
              fontFamily: root.bar.fontFamily
            }

            Repeater {
              model: root.available ? (root.status.formations || []) : []
              delegate: Item {
                required property var modelData
                required property int index
                width: column.width
                implicitHeight: Math.max(nameColumn.implicitHeight, rowSwitch.implicitHeight)

                Column {
                  id: nameColumn
                  anchors.left: parent.left
                  anchors.right: orderButtons.left
                  anchors.rightMargin: Style.space(8)
                  anchors.verticalCenter: parent.verticalCenter
                  // Renaming: the name becomes a box (Enter renames, Esc or leaving it
                  // cancels), at most 20 characters so it fits this list.
                  Rectangle {
                    visible: root.renaming === modelData.name
                    width: parent.width
                    height: renameField.implicitHeight + Style.space(8)
                    radius: Math.min(4, Style.cornerRadius)
                    color: Qt.rgba(root.fg.r, root.fg.g, root.fg.b, 0.08)
                    border.width: 1
                    border.color: Qt.rgba(root.fg.r, root.fg.g, root.fg.b, 0.5)
                    TextInput {
                      id: renameField
                      anchors.fill: parent
                      anchors.leftMargin: Style.space(6)
                      anchors.rightMargin: Style.space(6)
                      verticalAlignment: TextInput.AlignVCenter
                      color: root.fg
                      selectionColor: Qt.rgba(root.fg.r, root.fg.g, root.fg.b, 0.3)
                      font.family: root.bar.fontFamily
                      font.pixelSize: Style.font.body
                      maximumLength: 20
                      clip: true
                      selectByMouse: true
                      onVisibleChanged: if (visible) { text = root.titleFor(modelData.name); selectAll(); forceActiveFocus() }
                      onActiveFocusChanged: if (!activeFocus && root.renaming === modelData.name) root.renaming = ""
                      onAccepted: {
                        var n = text.trim()
                        root.renaming = ""
                        if (n.length && n !== root.titleFor(modelData.name)) root.run(["rename", modelData.name].concat(n.split(/\s+/)))
                      }
                      Keys.onEscapePressed: function(event) { root.renaming = ""; event.accepted = true }
                      Keys.onLeftPressed: function(event) { cursorPosition = Math.max(0, cursorPosition - 1); event.accepted = true }
                      Keys.onRightPressed: function(event) { cursorPosition = Math.min(length, cursorPosition + 1); event.accepted = true }
                    }
                  }
                  Text {
                    visible: root.renaming !== modelData.name
                    // With a screen picked, the dot marks what that screen shows.
                    readonly property bool shown: root.screenTarget !== "" ? (root.screenShows(root.screenTarget) || {}).formation === modelData.name : !!modelData.current
                    text: (shown ? "● " : "") + root.titleFor(modelData.name)
                    textFormat: Text.PlainText
                    color: modelData.enabled && modelData.supported ? root.fg : root.dim
                    font.family: root.bar.fontFamily
                    font.pixelSize: Style.font.body
                    font.bold: shown
                    elide: Text.ElideRight
                    width: parent.width
                    MouseArea {
                      anchors.fill: parent
                      enabled: !!(modelData.supported && !parent.shown && (root.screenTarget !== "" || modelData.enabled))
                      cursorShape: enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
                      onClicked: root.screenTarget !== "" ? root.run(["screen", root.screenTarget, modelData.name]) : root.run(["goto", modelData.name])
                    }
                  }
                  Text {
                    visible: !modelData.supported
                    text: strings.t("Can't be drawn: %1").arg(modelData.reason || "")
                    textFormat: Text.PlainText
                    color: root.dim
                    font.family: root.bar.fontFamily
                    font.pixelSize: Style.font.caption
                    wrapMode: Text.Wrap
                    width: parent.width
                  }
                }
                // Rotation order: one place earlier or later, and delete (click twice:
                // the first click arms it for three seconds).
                Row {
                  id: orderButtons
                  anchors.right: rowSwitch.left
                  anchors.rightMargin: Style.space(6)
                  anchors.verticalCenter: parent.verticalCenter
                  spacing: Style.space(2)
                  PanelActionButton {
                    iconText: "󰏫"
                    Component.onCompleted: root.tintTip(this)
                    tooltipText: strings.t("Rename")
                    foreground: root.renaming === modelData.name ? root.fg : root.dim
                    hoverColor: root.fg
                    onClicked: root.renaming = root.renaming === modelData.name ? "" : modelData.name
                  }
                  PanelActionButton {
                    iconText: "󰆏"
                    Component.onCompleted: root.tintTip(this)
                    tooltipText: strings.t("Duplicate")
                    foreground: root.dim
                    hoverColor: root.fg
                    onClicked: root.run(["duplicate", modelData.name])
                  }
                  PanelActionButton {
                    iconText: "󰁝"
                    Component.onCompleted: root.tintTip(this)
                    tooltipText: strings.t("Earlier in the rotation")
                    foreground: root.fg
                    hoverColor: root.fg
                    opacity: index > 0 ? 1 : 0.3
                    onClicked: if (index > 0) root.run(["move", modelData.name, "up"])
                  }
                  PanelActionButton {
                    iconText: "󰁅"
                    Component.onCompleted: root.tintTip(this)
                    tooltipText: strings.t("Later in the rotation")
                    foreground: root.fg
                    hoverColor: root.fg
                    opacity: index < (root.status.formations || []).length - 1 ? 1 : 0.3
                    onClicked: if (index < (root.status.formations || []).length - 1) root.run(["move", modelData.name, "down"])
                  }
                  PanelActionButton {
                    readonly property bool armed: root.armedDelete === modelData.name
                    iconText: armed ? "󰗨" : "󰆴"
                    Component.onCompleted: root.tintTip(this)
                    tooltipText: armed ? strings.t("Click again to delete %1 (it goes to the trash)").arg(root.titleFor(modelData.name)) : strings.t("Delete this formation")
                    foreground: armed ? Commons.Color.urgent : root.dim
                    hoverColor: armed ? Commons.Color.urgent : root.fg
                    opacity: (root.status.formations || []).length > 1 ? 1 : 0.3
                    onClicked: {
                      if ((root.status.formations || []).length <= 1) return
                      if (armed) {
                        root.armedDelete = ""
                        root.run(["delete", modelData.name])
                      } else {
                        root.armedDelete = modelData.name
                        disarmTimer.restart()
                      }
                    }
                  }
                }
                RowSwitch {
                  id: rowSwitch
                  interactive: !!modelData.supported
                  opacity: modelData.supported ? 1 : 0.3
                  checked: !!modelData.enabled
                  foreground: root.fg
                  anchors.right: parent.right
                  anchors.verticalCenter: parent.verticalCenter
                  onToggled: root.run([checked ? "disable" : "enable", modelData.name])
                }
              }
            }

            Item {
              visible: root.available && !!root.status.theme
              width: parent.width
              implicitHeight: importButton.implicitHeight + (importNote.visible ? importNote.implicitHeight + Style.space(6) : 0)
              readonly property bool busy: importProc.running || pickProc.running
              // The last import's outcome, under both buttons.
              Text {
                id: importNote
                visible: root.importMessage !== ""
                text: root.importMessage
                textFormat: Text.PlainText
                color: root.importFailed ? Commons.Color.urgent : root.dim
                font.family: root.bar.fontFamily
                font.pixelSize: Style.font.caption
                wrapMode: Text.Wrap
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.top: importButton.bottom
                anchors.topMargin: Style.space(6)
              }
              Button {
                id: pickButton
                anchors.left: parent.left
                text: pickProc.running ? strings.t("Choosing…") : strings.t("Open image…")
                iconText: "󰋩"
                foreground: root.fg
                fontFamily: root.bar.fontFamily
                bordered: true
                tooltipBorder: root.tipBorder
                Component.onCompleted: root.tintTip(this)
                tooltipText: strings.t("Choose a picture or GIF to turn into a formation")
                onClicked: if (!parent.busy) { root.importMessage = ""; pickProc.running = true }
              }
              Button {
                id: importButton
                anchors.right: parent.right
                text: importProc.running ? strings.t("Importing…") : strings.t("Import from clipboard")
                iconText: "󰆒"
                foreground: root.fg
                fontFamily: root.bar.fontFamily
                bordered: true
                tooltipBorder: root.tipBorder
                Component.onCompleted: root.tintTip(this)
                tooltipText: strings.t("Copy formation code, a .formation.js file, or a picture or GIF, then click here")
                onClicked: if (!parent.busy) { root.importMessage = ""; importProc.running = true }
              }
            }

          }

          // ---------- Main view: the settings ----------
          // One list. In performance mode its own settings (keep it moving, and moving: the
          // particles, sharpness and frame rate it holds to) come first, in their own group.
          Column {
            id: settingsColumn
            visible: root.live && root.view === "main"
            width: parent.width
            spacing: Style.space(8)
            readonly property bool lightened: root.performance && !!root.status.performance_keep_moving
            // Frozen performance mode: the still shows, nothing is drawn, so the drawing
            // settings below wait (dimmed) until it ends.
            readonly property bool frozen: root.frozen
  
          // ---------- Performance mode: first, and only while it's on ----------
          // Moving or frozen, and (moving) how much it draws: the particles, the share of
          // the resolution and the frame rate it holds to, in place of the usual ones. They
          // are the machine's, whichever monitor the panel is set to.
          SettingsGroup {
            title: root.perScreen && root.manyScreens ? strings.t("Performance mode · all screens") : strings.t("Performance mode")
            visible: root.live && root.performance
            open: root.openPerformance
            onToggled: root.openPerformance = !root.openPerformance

            Item {
              width: parent.width
              implicitHeight: Math.max(motionLabel.implicitHeight, motionSwitch.implicitHeight)
              Column {
                id: motionLabel
                anchors.left: parent.left
                anchors.right: motionSwitch.left
                anchors.verticalCenter: parent.verticalCenter
                PanelSectionHeader {
                  text: strings.t("Keep it moving")
                  foreground: root.fg
                  fontFamily: root.bar.fontFamily
                }
                HoverHandler { id: motionHover }
                PanelToolTip {
                  visible: motionHover.hovered
                  text: strings.t("On, the formation keeps moving with the settings below; off, it holds still")
                  fontFamily: root.bar.fontFamily
                }
                Component.onCompleted: root.tintTip(this)
              }
              RowSwitch {
                id: motionSwitch
                checked: !!root.status.performance_keep_moving
                foreground: root.fg
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                onToggled: root.run(["set", "performance_keep_moving", checked ? "false" : "true"])
              }
            }
            Text {
              visible: settingsColumn.frozen
              width: parent.width
              wrapMode: Text.Wrap
              text: strings.t("Held still: the settings below change the wallpaper once performance mode ends")
              textFormat: Text.PlainText
              color: root.dim
              font.family: root.bar.fontFamily
              font.pixelSize: Style.font.caption
            }

            // How much of each formation is drawn: fewer particles, less GPU work. In
            // performance mode, its own (smaller) share instead.
            OmasimSlider {
              visible: root.live && settingsColumn.lightened
              highlighted: true
              bar: root.bar
              accent: root.accent
              label: strings.t("Particles")
              minimum: 0.05; maximum: 1; step: 0.05
              typedMinimum: 0.02
              value: root.status.performance_particles || 0.25
              format: function(v) { return Math.round(v * 100) + "%" }
              parse: function(t) { return root.percent(t, 1) }
              onMoved: function(v) { root.send("performance_particles", v.toFixed(2)) }
              onReleased: function(v) { root.send("performance_particles", v.toFixed(2)) }
            }
            OmasimSlider {
              visible: root.live && settingsColumn.lightened
              highlighted: true
              bar: root.bar
              accent: root.accent
              // The share of the screen's resolution drawn (performance mode), not the
              // formation's Density under Motion.
              label: strings.t("Sharpness")
              minimum: 0.25; maximum: 1; step: 0.05
              value: root.status.performance_sharpness || 0.5
              format: function(v) { return Math.round(v * 100) + "%" }
              parse: function(t) { return root.percent(t, 1) }
              onMoved: function(v) { root.send("performance_sharpness", v.toFixed(2)) }
              onReleased: function(v) { root.send("performance_sharpness", v.toFixed(2)) }
            }

            OmasimSlider {
              visible: root.live && settingsColumn.lightened
              highlighted: true
              bar: root.bar
              accent: root.accent
              label: strings.t("Frame rate")
              // Performance mode only ever lowers the frame rate: past the usual one (the
              // System group's, hidden meanwhile) it would change nothing, so it stops there.
              // The targeted monitor's own rate, which caps performance mode's there.
              readonly property real usual: root.screenOpts.fps || root.status.fps || 30
              minimum: Math.min(5, usual); maximum: Math.max(Math.min(5, usual), Math.min(30, usual)); step: 1
              typedMinimum: 1; typedMaximum: maximum
              value: Math.min(root.status.performance_fps || 15, usual)
              format: function(v) { return strings.t("%1 FPS").arg(Math.round(v)) }
              onMoved: function(v) { root.send("performance_fps", Math.round(v)) }
              onReleased: function(v) { root.send("performance_fps", Math.round(v)) }
            }
          }

          // ---------- Simulation ----------
          SettingsGroup {
            title: strings.t("Simulation")
            opacity: settingsColumn.frozen ? 0.5 : 1
            open: root.openSimulation
            onToggled: root.openSimulation = !root.openSimulation

          // A picture or GIF turns once round every 24 s; off keeps it face-on
          // (`const.turning = 0` in omasim.toml, saved with the formation's settings).
          Item {
            visible: root.live && !!root.picture
            width: parent.width
            implicitHeight: Math.max(turnLabel.implicitHeight, turnSwitch.implicitHeight)
            Column {
              id: turnLabel
              anchors.left: parent.left
              anchors.right: turnSwitch.left
              anchors.verticalCenter: parent.verticalCenter
              PanelSectionHeader {
                text: strings.t("Turn")
                foreground: root.fg
                fontFamily: root.bar.fontFamily
              }
              HoverHandler { id: turnHover }
              PanelToolTip {
                visible: turnHover.hovered
                text: strings.t("Turns the picture round now and then; off holds it where it is")
                fontFamily: root.bar.fontFamily
              }
              Component.onCompleted: root.tintTip(this)
            }
            RowSwitch {
              id: turnSwitch
              checked: !(root.opts.consts && root.opts.consts.turning === 0)
              foreground: root.fg
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              onToggled: root.send("const.turning", checked ? "0" : "1")
            }
          }

          // The formation showing, drawn with more or fewer particles and shaken, both as
          // the sliders move (the renderer grows its room for more as it needs it).
          OmasimSlider {
            // A picture goes as far as its frames hold; a tiny one is all there already.
            visible: root.live && !(root.picture && root.picture.full <= 25)
            bar: root.bar
            accent: root.accent
            // The formation's density (`density`): its dots each way.
            label: strings.t("Density")
            randomMaximum: Math.min(maximum, 200)
            minimum: 25
            // 200%, or 500% in experimental mode (a picture: as far as its frames go).
            maximum: root.picture ? Math.max(30, Math.min(root.experimental ? 500 : 200, Math.ceil(root.picture.full / 5) * 5)) : (root.experimental ? 500 : 200)
            step: 5
            value: root.opts.density !== undefined ? root.opts.density : 100
            format: function(v) { return Math.round(v / 5) * 5 + "%" }
            // In steps of 5%, as the slider shows them.
            onMoved: function(v) { root.send("density", Math.round(v / 5) * 5) }
            onReleased: function(v) { root.send("density", Math.round(v / 5) * 5) }
          }
          // Less drawn than the density set: a picture's frames, the frame's GPU work, 2
          // million particles, or the GPU's room held it back.
          Text {
            readonly property real drawn: Number((root.perScreen ? root.targetScreen.drawn_density : root.status.drawn_density) || 0)
            readonly property real wanted: root.opts.density !== undefined ? root.opts.density : 100
            // Only while frames are drawn: held still or paused, the last reading is stale.
            visible: root.live && !root.frozen && !root.status.paused && !(root.picture && root.picture.full <= 25) && drawn > 0 && drawn < wanted - 2
            width: parent.width
            wrapMode: Text.Wrap
            text: strings.t("Drawn at %1%: the most this formation and GPU allow").arg(Math.round(drawn))
            textFormat: Text.PlainText
            color: root.dim
            font.family: root.bar.fontFamily
            font.pixelSize: Style.font.caption
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            label: strings.t("Jitter")
            randomMaximum: Math.min(maximum, 1)
            // 0 to 1, or in experimental mode, 0 to 10.
            minimum: 0; maximum: root.experimental ? 10 : 1; step: root.experimental ? 0.1 : 0.05
            value: root.opts.jitter !== undefined ? root.opts.jitter : 0
            format: function(v) { return v <= 0.001 ? strings.t("STILL") : Number(v).toFixed(2) }
            parse: function(t) { return /still|off/i.test(t) ? 0 : root.number(t) }
            onMoved: function(v) { root.send("jitter", v.toFixed(2)) }
            onReleased: function(v) { root.send("jitter", v.toFixed(2)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            // How long the formation's trails last against its own: 0% none, 100% as
            // drawn, up to 200% (500% in experimental mode). A formation without trails
            // starts at OFF, and 100% is Star Tunnel's. Turning them on or off there
            // reloads it once.
            label: strings.t("Trails")
            randomMaximum: Math.min(maximum, 200)
            minimum: 0; maximum: root.experimental ? 500 : 200; step: 5
            value: root.opts.trails !== undefined && root.opts.trails >= 0 ? root.opts.trails : (root.hasTrails ? 100 : 0)
            format: function(v) { return v <= 0.001 ? strings.t("OFF") : Math.round(v / 5) * 5 + "%" }
            parse: function(t) { return /off|none/i.test(t) ? 0 : root.number(t) }
            onMoved: function(v) { root.send("trails", Math.round(v / 5) * 5) }
            onReleased: function(v) { root.send("trails", Math.round(v / 5) * 5) }
          }

          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            label: strings.t("Speed")
            minimum: 0; maximum: 3; step: 0.05
            value: root.opts.speed !== undefined ? root.opts.speed : 1
            typedMaximum: 5
            format: function(v) { return v <= 0.001 ? strings.t("FROZEN") : "×" + Number(v).toFixed(2) }
            parse: function(t) { return /froz|stop/i.test(t) ? 0 : root.number(t) }
            onMoved: function(v) { root.send("speed", v.toFixed(2)) }
            onReleased: function(v) { root.send("speed", v.toFixed(2)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            label: strings.t("Orbit")
            minimum: 0; maximum: 10; step: 0.1
            // Below 0, the formation's own (its @spin, or still).
            value: root.opts.orbit >= 0 ? root.opts.orbit : root.ownOrbit
            typedMaximum: 30
            format: function(v) { return v <= 0.001 ? strings.t("STILL") : Number(v).toFixed(1) }
            parse: function(t) { return /still|off/i.test(t) ? 0 : root.number(t) }
            onMoved: function(v) { root.send("orbit", v.toFixed(1)) }
            onReleased: function(v) { root.send("orbit", v.toFixed(1)) }
          }

          }

          // ---------- Camera ----------
          SettingsGroup {
            title: strings.t("Camera")
            opacity: settingsColumn.frozen ? 0.5 : 1
            open: root.openCamera
            onToggled: root.openCamera = !root.openCamera

          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            // From the formation's own framing (0): in to 100 (a quarter of the distance),
            // out to -100 (four times it); in experimental mode, 255 each way.
            label: strings.t("Zoom")
            minimum: -root.moveReach; maximum: root.moveReach; step: 1
            stepButtons: true
            group: "camera"
            value: root.opts.zoom || 0
            format: function(v) { return Math.round(v) }
            onMoved: function(v) { root.send("zoom", Math.round(v)) }
            onReleased: function(v) { root.send("zoom", Math.round(v)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            // Degrees round the formation: 0 level, 90 from straight above, on over the top
            // to 180 (or -180) from the far side, upside down.
            label: strings.t("Tilt")
            minimum: -180; maximum: 180; step: 1
            stepButtons: true
            group: "camera"
            value: root.opts.tilt || 0
            format: function(v) { return Math.round(v) + "°" }
            onMoved: function(v) { root.send("tilt", Math.round(v)) }
            onReleased: function(v) { root.send("tilt", Math.round(v)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            // Degrees the picture turns about the line of sight.
            label: strings.t("Roll")
            minimum: -180; maximum: 180; step: 1
            stepButtons: true
            group: "camera"
            value: root.opts.roll || 0
            format: function(v) { return Math.round(v) + "°" }
            onMoved: function(v) { root.send("roll", Math.round(v)) }
            onReleased: function(v) { root.send("roll", Math.round(v)) }
          }
          // The formation slid across the screen (right, up), and the camera moved round it
          // (right, up, back: below 0 it flies on forward), along the camera's own directions.
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            label: strings.t("Move X")
            minimum: -root.moveReach; maximum: root.moveReach; step: 1
            stepButtons: true
            group: "camera"
            value: root.opts.move_x || 0
            format: function(v) { return Math.round(v) }
            onMoved: function(v) { root.send("move_x", Math.round(v)) }
            onReleased: function(v) { root.send("move_x", Math.round(v)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            label: strings.t("Move Y")
            minimum: -root.moveReach; maximum: root.moveReach; step: 1
            stepButtons: true
            group: "camera"
            value: root.opts.move_y || 0
            format: function(v) { return Math.round(v) }
            onMoved: function(v) { root.send("move_y", Math.round(v)) }
            onReleased: function(v) { root.send("move_y", Math.round(v)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            label: strings.t("Camera X")
            minimum: -root.moveReach; maximum: root.moveReach; step: 1
            stepButtons: true
            group: "camera"
            value: root.opts.camera_x || 0
            format: function(v) { return Math.round(v) }
            onMoved: function(v) { root.send("camera_x", Math.round(v)) }
            onReleased: function(v) { root.send("camera_x", Math.round(v)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            label: strings.t("Camera Y")
            minimum: -root.moveReach; maximum: root.moveReach; step: 1
            stepButtons: true
            group: "camera"
            value: root.opts.camera_y || 0
            format: function(v) { return Math.round(v) }
            onMoved: function(v) { root.send("camera_y", Math.round(v)) }
            onReleased: function(v) { root.send("camera_y", Math.round(v)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            label: strings.t("Camera Z")
            minimum: -root.moveReach; maximum: root.moveReach; step: 1
            stepButtons: true
            group: "camera"
            value: root.opts.camera_z || 0
            format: function(v) { return Math.round(v) }
            onMoved: function(v) { root.send("camera_z", Math.round(v)) }
            onReleased: function(v) { root.send("camera_z", Math.round(v)) }
          }
          // Randomize sets each camera row to a random
          // place. (With Shift held, either Shift, Randomize does every slider in the panel:
          // left unsaid, like experimental mode.)
          Item {
            visible: root.live
            width: parent.width
            implicitHeight: randomButton.implicitHeight
            Row {
              anchors.left: parent.left
              spacing: Style.space(8)
              Item {
                width: randomButton.implicitWidth
                height: randomButton.implicitHeight
                Button {
                  id: randomButton
                  anchors.fill: parent
                  text: strings.t("Randomise")
                  iconText: "󰒝"
                  foreground: root.fg
                  fontFamily: root.bar.fontFamily
                  bordered: true
                  onClicked: root.eachSlider(column, randomShift.held, function(s) { s.randomize() })
                }
                // Over the button: notes whether Shift is held as a click starts (the
                // modifier is the same for both Shift keys), then lets the press through.
                MouseArea {
                  id: randomShift
                  property bool held: false
                  anchors.fill: parent
                  acceptedButtons: Qt.LeftButton
                  onPressed: function(mouse) { held = (mouse.modifiers & Qt.ShiftModifier) !== 0; mouse.accepted = false }
                }
              }
            }
          }

          }

          // ---------- Color: the simulation's saturation and its red, green and blue ----------
          // The particles' and bloom's light; the theme's background keeps its colour. Like
          // the other settings, the formation's own (the targeted monitor's, independent).
          SettingsGroup {
            id: colorGroup
            title: strings.t("Colour")
            opacity: settingsColumn.frozen ? 0.5 : 1
            open: root.openColor
            onToggled: root.openColor = !root.openColor

          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            // 0%: grey, 100%: as drawn, 200%: twice as vivid.
            label: strings.t("Saturation")
            minimum: 0; maximum: 2; step: 0.05
            group: "color"
            value: root.opts.saturation !== undefined ? root.opts.saturation : 1
            format: function(v) { return Math.round(v * 100) + "%" }
            // Typed as a percentage ("80" or "80%"); a decimal of 2 or less reads as a share.
            parse: function(t) { return root.percent(t, 2) }
            onMoved: function(v) { root.send("saturation", v.toFixed(2)) }
            onReleased: function(v) { root.send("saturation", v.toFixed(2)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            // How much of each colour's light shows: 100% as drawn.
            label: strings.t("Red")
            minimum: 0; maximum: 2; step: 0.05
            group: "color"
            value: root.opts.red !== undefined ? root.opts.red : 1
            format: function(v) { return Math.round(v * 100) + "%" }
            // Typed as a percentage ("80" or "80%"); a decimal of 2 or less reads as a share.
            parse: function(t) { return root.percent(t, 2) }
            onMoved: function(v) { root.send("red", v.toFixed(2)) }
            onReleased: function(v) { root.send("red", v.toFixed(2)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            // 
            label: strings.t("Green")
            minimum: 0; maximum: 2; step: 0.05
            group: "color"
            value: root.opts.green !== undefined ? root.opts.green : 1
            format: function(v) { return Math.round(v * 100) + "%" }
            // Typed as a percentage ("80" or "80%"); a decimal of 2 or less reads as a share.
            parse: function(t) { return root.percent(t, 2) }
            onMoved: function(v) { root.send("green", v.toFixed(2)) }
            onReleased: function(v) { root.send("green", v.toFixed(2)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            // 
            label: strings.t("Blue")
            minimum: 0; maximum: 2; step: 0.05
            group: "color"
            value: root.opts.blue !== undefined ? root.opts.blue : 1
            format: function(v) { return Math.round(v * 100) + "%" }
            // Typed as a percentage ("80" or "80%"); a decimal of 2 or less reads as a share.
            parse: function(t) { return root.percent(t, 2) }
            onMoved: function(v) { root.send("blue", v.toFixed(2)) }
            onReleased: function(v) { root.send("blue", v.toFixed(2)) }
          }
          Item {
            visible: root.live
            width: parent.width
            implicitHeight: colorRandom.implicitHeight
            Row {
              anchors.left: parent.left
              spacing: Style.space(8)
              Button {
                id: colorRandom
                text: strings.t("Randomise")
                iconText: "󰒝"
                foreground: root.fg
                fontFamily: root.bar.fontFamily
                bordered: true
                onClicked: root.eachSlider(colorGroup, false, function(s) { s.randomize() }, "color")
              }
              Button {
                text: strings.t("Reset colours")
                iconText: "󰑓"
                foreground: root.fg
                fontFamily: root.bar.fontFamily
                bordered: true
                onClicked: root.eachSlider(colorGroup, false, function(s) { s.setTo(1) }, "color")
              }
            }
          }
          }

          // ---------- System: light, the window colours, frame rate ----------
          SettingsGroup {
            title: strings.t("System")
            open: root.openSystem
            onToggled: root.openSystem = !root.openSystem

          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            label: strings.t("Brightness")
            // Drawing settings: they wait while performance mode holds the wallpaper still.
            opacity: settingsColumn.frozen ? 0.5 : 1
            minimum: 0.05; maximum: 2; step: 0.05
            value: root.opts.brightness !== undefined ? root.opts.brightness : 1
            format: function(v) { return Math.round(v * 100) + "%" }
            // Typed as a percentage ("80" or "80%"); a decimal of 2 or less reads as a gain.
            parse: function(t) { return root.percent(t, 2) }
            onMoved: function(v) { root.send("brightness", v.toFixed(2)) }
            onReleased: function(v) { root.send("brightness", v.toFixed(2)) }
          }
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            label: strings.t("Soften highlights")
            // Drawing settings: they wait while performance mode holds the wallpaper still.
            opacity: settingsColumn.frozen ? 0.5 : 1
            minimum: 0; maximum: 2; step: 0.05
            value: root.opts.soften_highlights || 0
            typedMaximum: 4
            format: function(v) { return v <= 0.001 ? strings.t("OFF") : Number(v).toFixed(2) }
            parse: function(t) { return /off/i.test(t) ? 0 : root.number(t) }
            onMoved: function(v) { root.send("soften_highlights", v.toFixed(2)) }
            onReleased: function(v) { root.send("soften_highlights", v.toFixed(2)) }
          }
          // How much of the wallpaper is hidden behind windows, so see-through terminals
          // stay readable over moving particles (0: as the glass leaves them, 100%: solid).
          OmasimSlider {
            visible: root.live
            bar: root.bar
            accent: root.accent
            label: strings.t("Window opacity")
            // Drawing settings: they wait while performance mode holds the wallpaper still.
            opacity: settingsColumn.frozen ? 0.5 : 1
            minimum: 0; maximum: 1; step: 0.05
            value: root.screenOpts.window_opacity !== undefined ? root.screenOpts.window_opacity : 0.5
            format: function(v) { return v <= 0.001 ? strings.t("GLASS") : v >= 0.999 ? strings.t("SOLID") : "+" + Math.round(v * 100) + "%" }
            parse: function(t) { if (/glass|off/i.test(t)) return 0; if (/solid/i.test(t)) return 1; return root.percent(t, 1) }
            onMoved: function(v) { root.send("window_opacity", v.toFixed(2)) }
            onReleased: function(v) { root.send("window_opacity", v.toFixed(2)) }
          }
          // Discs or squares.
          Item {
            visible: root.live
            width: parent.width
            implicitHeight: Math.max(shapeLabel.implicitHeight, shapeSwitch.implicitHeight)
            // Drawing settings: they wait while performance mode holds the wallpaper still.
            opacity: settingsColumn.frozen ? 0.5 : 1
            PanelSectionHeader {
              id: shapeLabel
              text: strings.t("Square particles")
              foreground: root.fg
              fontFamily: root.bar.fontFamily
              anchors.left: parent.left
              anchors.verticalCenter: parent.verticalCenter
            }
            RowSwitch {
              id: shapeSwitch
              checked: root.screenOpts.particle_shape === "square"
              foreground: root.fg
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              onToggled: root.setting("particle_shape", checked ? "circle" : "square")
            }
          }

          // Only with a backlight to follow (a laptop's screen): without one it does nothing.
          Item {
            visible: root.live && root.status.has_backlight !== false
            width: parent.width
            implicitHeight: Math.max(followLabel.implicitHeight, followSwitch.implicitHeight)
            // Drawing settings: they wait while performance mode holds the wallpaper still.
            opacity: settingsColumn.frozen ? 0.5 : 1
            Column {
              id: followLabel
              anchors.left: parent.left
              anchors.right: followSwitch.left
              anchors.verticalCenter: parent.verticalCenter
              PanelSectionHeader {
                text: strings.t("Dim with screen brightness")
                foreground: root.fg
                fontFamily: root.bar.fontFamily
              }
            }
            RowSwitch {
              id: followSwitch
              checked: !!root.status.dim_with_brightness
              foreground: root.fg
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              onToggled: root.run(["set", "dim_with_brightness", checked ? "false" : "true"])
            }
          }

          // A video or music playing (any media player, a browser's included) keeps the
          // session awake: no screensaver and no idle lock until it stops or pauses.
          Item {
            visible: root.live
            width: parent.width
            implicitHeight: Math.max(awakeLabel.implicitHeight, awakeSwitch.implicitHeight)
            Column {
              id: awakeLabel
              anchors.left: parent.left
              anchors.right: awakeSwitch.left
              anchors.verticalCenter: parent.verticalCenter
              PanelSectionHeader {
                text: strings.t("Video Force Wake")
                foreground: root.fg
                fontFamily: root.bar.fontFamily
              }
              HoverHandler { id: awakeHover }
              PanelToolTip {
                visible: awakeHover.hovered
                text: strings.t("No screensaver or idle lock while a video or music plays")
                fontFamily: root.bar.fontFamily
              }
              Component.onCompleted: root.tintTip(this)
            }
            RowSwitch {
              id: awakeSwitch
              checked: root.status.video_force_wake !== false
              foreground: root.fg
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              onToggled: root.run(["set", "video_force_wake", checked ? "false" : "true"])
            }
          }

          // Experimental mode's Uncapped switch: density past 200% isn't held to 2 million
          // particles or the frame's work limit. Shown only in experimental mode.
          Item {
            visible: root.live && root.experimental
            width: parent.width
            implicitHeight: Math.max(uncappedLabel.implicitHeight, uncappedSwitch.implicitHeight)
            Column {
              id: uncappedLabel
              anchors.left: parent.left
              anchors.right: uncappedSwitch.left
              anchors.verticalCenter: parent.verticalCenter
              PanelSectionHeader {
                text: strings.t("Uncapped")
                foreground: root.fg
                fontFamily: root.bar.fontFamily
              }
              HoverHandler { id: uncappedHover }
              PanelToolTip {
                visible: uncappedHover.hovered
                text: strings.t("Lets density past 200% go beyond 2 million particles (up to 50 million) with no GPU work limit. Unstable: frames can stall, the formation can leave the rotation, or the GPU driver can reset")
                fontFamily: root.bar.fontFamily
              }
              Component.onCompleted: root.tintTip(this)
            }
            RowSwitch {
              id: uncappedSwitch
              checked: !!root.status.uncapped
              foreground: root.fg
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              onToggled: root.run(["set", "uncapped", checked ? "false" : "true"])
            }
          }

          // The live lock screen (opt-in): the simulation keeps running behind the password
          // field. The switch runs the whole of omasim lock-screen on/off (Omasim's copy of
          // Omarchy's lock, its hooks and the guard), not only the setting, so off puts
          // Omarchy's own lock back. Both restart the shell (and so this panel), so it runs
          // in the background (--detach); a failure comes up as a notification.
          Item {
            visible: root.live
            width: parent.width
            implicitHeight: Math.max(lockLabel.implicitHeight, lockSwitch.implicitHeight)
            Column {
              id: lockLabel
              anchors.left: parent.left
              anchors.right: lockSwitch.left
              anchors.verticalCenter: parent.verticalCenter
              PanelSectionHeader {
                text: strings.t("Live lock screen")
                foreground: root.fg
                fontFamily: root.bar.fontFamily
              }
              // On in the settings, but Omarchy's lock came back (an update replaced it).
              Text {
                visible: !!root.status.lock_screen && !root.status.lock_plugin
                width: parent.width
                wrapMode: Text.Wrap
                text: strings.t("Omarchy's lock replaced Omasim's: switch on to put it back")
                color: root.dim
                font.family: root.bar.fontFamily
                font.pixelSize: Style.font.caption
              }
              HoverHandler { id: lockHover }
              PanelToolTip {
                visible: lockHover.hovered
                text: strings.t("The simulation keeps running on the lock screen, behind the password field. Off: Omarchy's own lock. Switching takes a few seconds and restarts the bar")
                fontFamily: root.bar.fontFamily
              }
              Component.onCompleted: root.tintTip(this)
            }
            RowSwitch {
              id: lockSwitch
              checked: !!root.status.lock_screen && !!root.status.lock_plugin
              foreground: root.fg
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              onToggled: {
                root.run(["lock-screen", checked ? "off" : "on", "--detach"])
                root.showError(strings.t("Switching the lock screen: the bar restarts in a few seconds"))
              }
            }
          }

          Item {
            visible: root.live
            width: parent.width
            implicitHeight: Math.max(colorsLabel.implicitHeight, colorsSwitch.implicitHeight)
            Column {
              id: colorsLabel
              anchors.left: parent.left
              anchors.right: colorsSwitch.left
              anchors.verticalCenter: parent.verticalCenter
              PanelSectionHeader {
                text: strings.t("Match window colours")
                foreground: root.fg
                fontFamily: root.bar.fontFamily
              }
            }
            RowSwitch {
              id: colorsSwitch
              checked: !!root.status.match_window_colors
              foreground: root.fg
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              onToggled: root.run(["set", "match_window_colors", checked ? "false" : "true"])
            }
          }
          // Live: each window's border follows the wallpaper moving behind it, every few
          // seconds. Off: the colours of the formation on its monitor, as it starts.
          // Performance mode turns it off (the heaviest thing Omasim does besides drawing)
          // and locks it until performance mode ends, when the setting comes back.
          Item {
            id: liveColorsRow
            // Locked off in performance mode, and for a formation with colours of its own
            // in omasim.toml (live colours leave those be).
            readonly property bool fixed: !!root.status.colors_fixed
            readonly property bool locked: !!root.status.live_colors_locked || fixed
            visible: root.live && !!root.status.match_window_colors
            width: parent.width
            implicitHeight: Math.max(liveColorsLabel.implicitHeight, liveColorsSwitch.implicitHeight)
            Column {
              id: liveColorsLabel
              anchors.left: parent.left
              anchors.right: liveColorsSwitch.left
              anchors.verticalCenter: parent.verticalCenter
              PanelSectionHeader {
                text: strings.t("Live window colours")
                foreground: liveColorsRow.locked ? root.dim : root.fg
                fontFamily: root.bar.fontFamily
              }
              Text {
                visible: liveColorsRow.locked
                width: parent.width
                wrapMode: Text.Wrap
                text: liveColorsRow.fixed ? strings.t("This formation has colours of its own") : strings.t("Off in performance mode")
                textFormat: Text.PlainText
                color: root.dim
                font.family: root.bar.fontFamily
                font.pixelSize: Style.font.caption
              }
            }
            RowSwitch {
              id: liveColorsSwitch
              checked: !!root.status.live_colors && !liveColorsRow.locked
              interactive: !liveColorsRow.locked
              opacity: liveColorsRow.locked ? 0.4 : 1
              foreground: root.fg
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              onToggled: if (!liveColorsRow.locked) root.run(["set", "live_colors", checked ? "false" : "true"])
            }
          }

          // The focused window's border stands out from the live colours (`focus_borders`):
          // never darker than a mid grey, leaning on the formation's accent. Shown while
          // live colours are at work.
          Item {
            visible: root.live && root.liveColorsAtWork
            width: parent.width
            implicitHeight: Math.max(focusLabel.implicitHeight, focusSwitch.implicitHeight)
            Column {
              id: focusLabel
              anchors.left: parent.left
              anchors.right: focusSwitch.left
              anchors.verticalCenter: parent.verticalCenter
              PanelSectionHeader {
                text: strings.t("Focus borders")
                foreground: root.fg
                fontFamily: root.bar.fontFamily
              }
              HoverHandler { id: focusHover }
              PanelToolTip {
                visible: focusHover.hovered
                text: strings.t("The focused window's border always shows, even over black; off, every border follows what's behind it alike")
                fontFamily: root.bar.fontFamily
              }
              Component.onCompleted: root.tintTip(this)
            }
            RowSwitch {
              id: focusSwitch
              checked: !!root.status.focus_borders
              foreground: root.fg
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              onToggled: root.run(["set", "focus_borders", checked ? "false" : "true"])
            }
          }
          // How bright the other windows' borders stay, next to the focused one's, while
          // live colours colour each window: 0 to 75%, or in experimental mode 0 to 100%.
          // One setting for every monitor. Shown only while live colours are at work: they
          // need Match window colours (which hides their switch when off) and stop in
          // performance mode (their switch shows off and locked).
          OmasimSlider {
            visible: root.live && root.liveColorsAtWork && !!root.status.focus_borders
            bar: root.bar
            accent: root.accent
            label: strings.t("Unfocused borders")
            minimum: 0; maximum: root.experimental ? 1 : 0.75; step: 0.05
            // The share in use (held to 75% outside experimental mode), not only as set.
            value: root.status.unfocused_brightness !== undefined ? root.status.unfocused_brightness : 0.75
            format: function(v) { return Math.round(v * 100) + "%" }
            parse: function(t) { return root.percent(t, 1) }
            onMoved: function(v) { root.run(["set", "unfocused_brightness", v.toFixed(2)]) }
            onReleased: function(v) { root.run(["set", "unfocused_brightness", v.toFixed(2)]) }
          }

          // Which GPU draws, with more than one to choose from. Automatic picks the one the
          // monitors are plugged into (integrated first among those); choosing one switches
          // at once (the wallpaper fades back in) and is kept in config.toml.
          Column {
            visible: root.live && root.gpuList.length > 1
            width: parent.width
            spacing: Style.space(4)
            PanelSectionHeader {
              text: strings.t("GPU")
              foreground: root.fg
              fontFamily: root.bar.fontFamily
            }
            Text {
              width: parent.width
              wrapMode: Text.Wrap
              text: root.gpuInUse ? (root.status.gpu === "auto" ? strings.t("Drawing with %1, chosen automatically").arg(root.gpuLabel(root.gpuInUse)) : strings.t("Drawing with %1").arg(root.gpuLabel(root.gpuInUse))) : strings.t("No GPU in use: one opens when the wallpaper draws again")
              textFormat: Text.PlainText
              color: root.dim
              font.family: root.bar.fontFamily
              font.pixelSize: Style.font.caption
            }
            Flow {
              width: parent.width
              spacing: Style.space(6)
              Button {
                readonly property bool chosen: !root.status.gpu || root.status.gpu === "auto"
                text: strings.t("Automatic")
                foreground: chosen ? root.accent : root.dim
                fontFamily: root.bar.fontFamily
                bordered: chosen
                tooltipBorder: root.tipBorder
                Component.onCompleted: root.tintTip(this)
                tooltipText: strings.t("The GPU your monitors are plugged into; an integrated one first, to save power")
                onClicked: if (!chosen) root.run(["gpu", "auto"])
              }
              Repeater {
                model: root.gpuList
                delegate: Button {
                  required property var modelData
                  readonly property bool chosen: root.status.gpu === modelData.id
                  text: root.gpuLabel(modelData)
                  foreground: chosen ? root.accent : root.dim
                  fontFamily: root.bar.fontFamily
                  bordered: chosen
                  tooltipBorder: root.tipBorder
                  tooltipText: strings.t("%1 · %2").arg(modelData.type).arg(modelData.id) + (modelData.displays ? " · " + strings.t("monitors plugged in") : "")
                  onClicked: if (!chosen) root.run(["gpu", modelData.id])
                }
              }
            }
          }


          // The usual frame rates, up to the display's refresh (a monitor never draws more
          // than once a refresh), and the refresh itself: 15 to 165 on a 165 Hz monitor, 15,
          // 30 and 60 on a 60 Hz one. Independent, it's the targeted monitor's; shared, the
          // slowest one's. A rate that doesn't divide the refresh alternates intervals that
          // average to it (60 on 165 Hz: every 3rd, 3rd, 3rd, 2nd refresh). Below 15 the
          // camera's motion visibly strobes; above 240 is past what Omasim takes.
          OmasimSlider {
            readonly property int refresh: root.frameRefresh()
            readonly property var rates: {
              var top = Math.min(240, refresh)
              var out = [15, 30, 60, 75, 90, 120, 144, 165, 240].filter(function(r) { return r <= top })
              if (out.indexOf(top) < 0) out.push(top)
              return out
            }
            function nearest(v) {
              var best = 0
              for (var i = 1; i < rates.length; i++) if (Math.abs(rates[i] - v) < Math.abs(rates[best] - v)) best = i
              return best
            }
            // Hidden in performance mode: moving, its own Frame rate stands in; frozen,
            // nothing is drawn.
            visible: root.live && !root.performance
            bar: root.bar
            accent: root.accent
            label: strings.t("Frame rate")
            minimum: 0; maximum: rates.length - 1; step: 1
            value: nearest(root.screenOpts.fps || 30)
            format: function(v) { return strings.t("%1 FPS").arg(rates[Math.round(v)]) }
            // A typed rate snaps to the nearest step (100 becomes 90 or 120).
            parse: function(t) { var n = root.number(t); return isNaN(n) ? NaN : nearest(n) }
            onMoved: function(v) { root.send("fps", rates[Math.round(v)]) }
            onReleased: function(v) { root.send("fps", rates[Math.round(v)]) }
          }

          }

          // ---------- Save / reset ----------
          PanelSeparator { visible: root.live; foreground: root.fg }
          // Right-aligned, wrapping onto a second line when the buttons don't fit (four,
          // in performance mode, are wider than the panel).
          Flow {
            visible: root.live
            width: parent.width
            layoutDirection: Qt.RightToLeft
            // Right to left: Save first, at the right edge.
            spacing: Style.space(8)
            Button {
              text: strings.t("Save to theme")
              iconText: "󰆓"
              foreground: root.fg
              fontFamily: root.bar.fontFamily
              bordered: true
              active: !!root.status.unsaved
              opacity: root.status.unsaved ? 1 : 0.4
              tooltipBorder: root.tipBorder
              tooltipText: strings.t("Keep these settings: each formation's in the theme's live/omasim.toml, the rest in ~/.config/omasim/config.toml")
              onClicked: if (root.status.unsaved) root.run(["save"])
            }
            Button {
              text: strings.t("Default")
              iconText: "󰋜"
              foreground: root.fg
              fontFamily: root.bar.fontFamily
              bordered: true
              tooltipBorder: root.tipBorder
              tooltipText: strings.t("Every formation and most settings at Omasim's defaults (until you save); window colours, borders, Video Force Wake, the lock screen and the GPU stay")
              onClicked: root.wholeTheme(column, ["defaults"])
            }
            // The whole theme, every formation and setting: back as saved, or at defaults
            // (until saved).
            Button {
              text: strings.t("Reset")
              iconText: "󰑓"
              foreground: root.fg
              fontFamily: root.bar.fontFamily
              bordered: true
              opacity: root.status.unsaved ? 1 : 0.4
              tooltipBorder: root.tipBorder
              tooltipText: strings.t("Drop every unsaved change: the whole theme as saved")
              onClicked: if (root.status.unsaved) root.wholeTheme(column, ["reset", "all"])
            }
            Button {
              visible: root.performance
              text: strings.t("Leave")
              iconText: "󰐊"
              foreground: root.accent
              fontFamily: root.bar.fontFamily
              bordered: true
              tooltipBorder: root.tipBorder
              tooltipText: strings.t("Leave performance mode: back to the full wallpaper")
              onClicked: root.run(["performance", "off"])
            }
          }
          }
        }
      }
    }
  }
}
