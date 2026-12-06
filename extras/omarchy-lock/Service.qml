import QtQuick
import Quickshell
import Quickshell.Wayland
import qs.Commons

// Omasim's live lock screen: Omarchy's own lock, loaded unchanged from the shell's
// folder, with Omasim's layers beside it. Omasim draws its wallpaper over the lock
// (Hyprland's above_lock layer rule) and these layers put a password field above that.
//
// The lock does everything a lock does (the session lock, authentication, the
// fingerprint reader, blanking, its own password field, which keeps the keyboard).
// This file only reads the lock's public state (lockRequested, enteredPassword,
// failureMessage, ...), so an Omarchy update to its lock needs no Omasim update. Two
// extras call into it when they're there and are skipped when they aren't: a longer
// run-up before the displays blank while Omasim draws (armBlankTimer), and the blanked
// state (fingerprintPaused). If the lock lacks any of the state the field needs
// (`compatible`), Omasim's part stays off and the lock is Omarchy's as it is: the
// omasim.lock `alive` call says so, and `omasim lock-screen check` puts Omarchy's own
// lock back.
//
// Only QtQuick, Quickshell and the shell's own IPC type are used here directly; the lock
// and the field are loaded at run time, so a lock or a field that doesn't load can't
// keep this file from loading.
Item {
  id: root

  // Set by the shell on its lock service, handed on to Omarchy's lock.
  property var shell: null
  property var publishSessionLocked: null
  property string omarchyPath: ""

  // Omarchy's lock: the stock plugin's Service.qml, from the shell's own folder.
  readonly property url stockUrl: "file://" + Quickshell.shellDir + "/plugins/lock/Service.qml"
  readonly property var lock: lockLoader.status === Loader.Ready ? lockLoader.item : null

  Loader {
    id: lockLoader
    source: root.stockUrl
    // Built as the lock service is: at once, before the shell hands it anything.
    asynchronous: false
    onStatusChanged: if (status === Loader.Error) console.warn("omasim.lock: Omarchy's lock didn't load from " + root.stockUrl)
    onLoaded: {
      root.handOn()
      root.sessionLock = root.findSessionLock()
      root.wakeProcess = root.findWakeProcess()
    }
  }
  // A function can't go through a Binding, so all three are handed on as they're set.
  function handOn() {
    if (!lock) return
    lock.omarchyPath = omarchyPath
    lock.shell = shell
    lock.publishSessionLocked = publishSessionLocked
  }
  onShellChanged: handOn()
  onPublishSessionLockedChanged: handOn()
  onOmarchyPathChanged: handOn()

  // What the shell reads of a lock service that has no publishSessionLocked.
  readonly property bool locked: !!lock && !!lock.locked
  readonly property bool strandedLock: !!lock && !!lock.strandedLock

  // The lock's session lock (its WlSessionLock): whether the lock surface is up
  // (secure), which the lock keeps to itself. Found among the lock's own objects once
  // it has loaded.
  property var sessionLock: null
  function findSessionLock() {
    if (!lock) return null
    var d = lock.data
    for (var i = 0; i < d.length; i++) {
      var o = d[i]
      if (o && ("secure" in o) && ("surface" in o) && ("locked" in o)) return o
    }
    return null
  }
  readonly property bool secure: !!sessionLock && sessionLock.secure

  // Everything the field reads of the lock is there.
  readonly property bool compatible: !!lock && !!sessionLock
    && ["lockRequested", "enteredPassword", "failureMessage", "failedAttempts",
        "authenticatingPassword", "fingerprintConfigured", "fingerprintUnavailable"]
      .every(function(p) { return p in root.lock })
  readonly property bool canStretchBlank: !!lock && typeof lock.armBlankTimer === "function"
  readonly property bool canSeeBlank: !!lock && ("fingerprintPaused" in lock)

  readonly property bool lockRequested: compatible && lock.lockRequested
  readonly property bool sessionLocked: !!sessionLock && sessionLock.locked
  readonly property string enteredPassword: compatible ? lock.enteredPassword : ""
  readonly property string failureMessage: compatible ? lock.failureMessage : ""
  readonly property int failedAttempts: compatible ? lock.failedAttempts : 0
  readonly property bool authenticatingPassword: compatible && lock.authenticatingPassword
  readonly property bool fingerprintConfigured: compatible && (lock.fingerprintConfigured || lock.fingerprintUnavailable)
  readonly property bool fingerprintUnavailable: compatible && lock.fingerprintUnavailable
  // The lock blanked the displays (and they haven't woken since): the field's layers
  // close meanwhile, which tells Omasim to stop drawing, and open again as they wake.
  readonly property bool displayBlanked: canSeeBlank && lockRequested && lock.fingerprintPaused

  // Omasim says it draws the lock screen (omasimDrawingAs, every 5 s). Lapses 15 s
  // after the last call (three missed calls), so a stopped Omasim leaves the lock as it is.
  property bool omasimDrawing: false
  // Omasim's layer id (omasimDrawingAs), a random UUID new each time Omasim starts: the
  // layers below carry it in their names, and Omasim's layer rules match only layers
  // so named, so another program can't open one that shows over the lock.
  property string omasimLayerId: ""
  // Omasim lifted its wallpaper over the lock (the `lifted` call), so the still layers
  // can go: the wallpaper itself is there now.
  property bool omasimLifted: false
  readonly property bool drawing: compatible && omasimDrawing && omasimLayerId !== ""

  Timer {
    id: omasimDrawingTimer
    interval: 15000
    onTriggered: root.omasimDrawing = false
  }

  // ------------------------------------------------------------------ the field's wake
  //
  // The field above the live wallpaper shows once a key or the pointer wakes the lock,
  // and hides after 10 s of quiet with nothing typed. Input is seen two ways:
  // - The lock's own: every key press and pointer move the lock surface gets runs its wake
  //   (omarchy-system-wake, as its wakeProcess), which this watches start. That sees
  //   keys pressed without a break from before the lock until after it's up.
  // - Hyprland's idle notifications: input after a pause of 0.15 s. They see input the
  //   lock surface never gets (a key bound to something else), and stand in if the lock
  //   no longer has that process.
  // Not in the lock's first 0.3 s, which only the lock key and the pointer the lock
  // appears under reach. Typing shows it anyway (enteredPassword).
  property bool fieldAwake: false
  property double fieldLockedAt: 0
  readonly property bool fieldPanelOpen: drawing && (lockRequested || sessionLocked) && !displayBlanked
  readonly property bool fieldShown: fieldAwake || enteredPassword.length > 0
    || authenticatingPassword || failureMessage.length > 0

  onSecureChanged: {
    if (!secure) return
    fieldAwake = false
    fieldLockedAt = Date.now()
    stretchBlank()
  }
  onLockRequestedChanged: {
    if (lockRequested) {
      omasimLifted = false
      Qt.callLater(stretchBlank)
    } else {
      fieldAwake = false
      omasimLifted = false
      // Omasim's stills go at unlock; the next lock gets fresh ones.
      omasimStillWants = ({})
      omasimStills = ({})
    }
  }

  // While Omasim draws, the displays blank after a minute of quiet rather than Omarchy's
  // 5 s, so the live wallpaper on the lock is there to see. The lock's own run-up timer,
  // made longer: anything that would blank sooner waits for it, and every wake asks again.
  function stretchBlank() {
    if (drawing && lockRequested && canStretchBlank) lock.armBlankTimer(60000)
  }
  // A wake the lock makes itself (after a sleep, a display arriving, its wake call) sets
  // its own run-up as it wakes: made longer just after.
  onDisplayBlankedChanged: if (!displayBlanked) Qt.callLater(stretchBlank)

  function inputSeen() {
    if (!secure || !lockRequested) return
    if (Date.now() - fieldLockedAt < 300) return
    fieldAwake = true
    stretchBlank()
  }

  // The lock's wake process: a Process among its objects that runs omarchy-system-wake.
  property var wakeProcess: null
  function findWakeProcess() {
    if (!lock) return null
    var d = lock.data
    for (var i = 0; i < d.length; i++) {
      var o = d[i]
      if (o && ("running" in o) && ("command" in o) && o.command && String(o.command).indexOf("omarchy-system-wake") !== -1) return o
    }
    return null
  }
  Connections {
    target: root.wakeProcess
    enabled: root.wakeProcess !== null
    function onRunningChanged() { if (root.wakeProcess.running) root.inputSeen() }
  }

  // Input still going on as those first 0.3 s end (within the last 0.15 s) is a wake then.
  Timer {
    interval: 310
    running: root.secure && root.lockRequested
    onTriggered: if (!wakeMonitor.isIdle) root.inputSeen()
  }

  IdleMonitor {
    id: wakeMonitor
    enabled: root.compatible && root.lockRequested
    timeout: 0.15
    respectInhibitors: false
    onIsIdleChanged: if (!isIdle) root.inputSeen()
  }
  Timer {
    // 10 s from the last input: the monitor goes idle 0.15 s after it.
    interval: 9850
    running: root.fieldAwake && wakeMonitor.isIdle
    onTriggered: root.fieldAwake = false
  }

  // ------------------------------------------------------------- the field's border
  //
  // The field's border takes the colours of the formation behind it, which Omasim sends
  // about once a second while it draws over the lock (omasimBorderOn). Any program of
  // the user's could make that call, so only the exact form Omasim sends is taken: 2 to
  // 4 "#rrggbb" stops, each light enough to stand out on the dark plate, and one of four
  // angles, in at most 64 characters. Anything else, no lock, or no call for 4 s: the
  // theme's border. A failed attempt shows the theme's error border whatever this holds.
  property var liveBorder: null
  property real liveBorderAt: 0
  property var liveBorders: ({})
  property var liveBordersAt: ({})

  function parseLiveBorder(text) {
    if (typeof text !== "string" || text.length > 64) return null
    var m = /^((?:#[0-9a-f]{6} ){2,4})(0|45|90|135)deg$/.exec(text)
    if (!m) return null
    var colors = m[1].trim().split(" ")
    for (var i = 0; i < colors.length; i++) {
      if (Qt.color(colors[i]).hslLightness < 0.4) return null
    }
    return { colors: colors, angle: Number(m[2]) }
  }
  function takeLiveBorder(text) {
    liveBorder = fieldPanelOpen ? parseLiveBorder(text) : null
    liveBorderAt = liveBorder ? Date.now() : 0
    return liveBorder ? "ok" : "theme"
  }
  function takeLiveBorderOn(screen, text) {
    var gradient = fieldPanelOpen ? parseLiveBorder(text) : null
    var next = Object.assign({}, liveBorders)
    var at = Object.assign({}, liveBordersAt)
    if (gradient) { next[screen] = gradient; at[screen] = Date.now() }
    else { delete next[screen]; delete at[screen] }
    liveBordersAt = at
    liveBorders = next
    return gradient ? "ok" : "theme"
  }
  onFieldPanelOpenChanged: if (!fieldPanelOpen) { liveBorder = null; liveBorders = ({}) }
  Timer {
    interval: 1000
    repeat: true
    running: Object.keys(root.liveBorders).length > 0 || root.liveBorder !== null
    onTriggered: {
      var now = Date.now()
      var next = {}
      for (var k in root.liveBorders)
        if (now - (root.liveBordersAt[k] || 0) <= 4000) next[k] = root.liveBorders[k]
      if (Object.keys(next).length !== Object.keys(root.liveBorders).length) root.liveBorders = next
      if (root.liveBorder !== null && now - root.liveBorderAt > 4000) root.liveBorder = null
    }
  }

  // ------------------------------------------------------------------------ stills
  //
  // Each screen's still of Omasim's wallpaper, made as the lock starts, shown on a layer
  // above the lock from the lock's first frame (Omasim's still rule) until Omasim has
  // lifted the wallpaper itself over the lock, so the lock's own picture never shows in
  // between. Decoded in the background, into the image cache, and shown only once
  // ready. Omasim sends a fresh one every 100 ms while the lock takes hold: one at a time
  // is decoded, the newest asked for next.
  property var omasimStills: ({})
  property var omasimStillWants: ({})

  Variants {
    model: Quickshell.screens

    Item {
      id: stillSlot
      required property var modelData
      readonly property string screenName: modelData.name
      readonly property string wanted: root.omasimStillWants[screenName] || ""
      property string shown: ""
      // A still that didn't load within 2 s (a file that never ends, like a pipe left
      // at its name) is given up and never asked for again, so the slot isn't held.
      property string stuck: ""

      function next() {
        if (loader.status !== Image.Loading && String(loader.source) !== wanted && wanted !== stuck) loader.source = wanted
      }
      onWantedChanged: { if (wanted === "") shown = ""; next() }

      Timer {
        interval: 2000
        running: loader.status === Image.Loading
        onTriggered: { stillSlot.stuck = String(loader.source); loader.source = ""; stillSlot.next() }
      }
      // The one shown stays held here, so the cache keeps it until a newer one is ready.
      Image {
        visible: false
        source: stillSlot.shown
        asynchronous: true
        cache: true
      }
      Image {
        id: loader
        visible: false
        asynchronous: true
        cache: true
        onStatusChanged: {
          if (status === Image.Ready && String(source) !== "") {
            stillSlot.shown = String(source)
            var next = Object.assign({}, root.omasimStills)
            next[stillSlot.screenName] = stillSlot.shown
            root.omasimStills = next
          }
          if (status !== Image.Loading) stillSlot.next()
        }
      }
    }
  }

  // The still layers stop covering the lock this long after it's up even if Omasim never
  // says it lifted the wallpaper, so they can never hide the lock's own field for long.
  property bool stillTimedOut: false
  Timer {
    interval: 1500
    running: root.secure && root.lockRequested
    onTriggered: root.stillTimedOut = true
    onRunningChanged: if (running) root.stillTimedOut = false
  }
  readonly property bool stillsShown: drawing && lockRequested && !displayBlanked && !omasimLifted && !stillTimedOut

  // ----------------------------------------------------------------------- layers
  //
  // All named with Omasim's layer id, and none before Omasim has said it: a layer's name
  // is fixed when it opens, so each set is remade when the id changes (a restarted Omasim).
  Variants {
    model: root.drawing ? [root.omasimLayerId] : []

    Scope {
      id: layers
      required property string modelData

      // The still, from the moment a lock is asked for: on the background layer, so over
      // the desktop it sits with the wallpaper under the windows, and Omasim's still rule
      // (above_lock) shows it over the lock from the lock's first frame.
      Variants {
        model: Quickshell.screens

        PanelWindow {
          id: stillWindow
          required property var modelData
          readonly property string still: root.omasimStills[modelData.name] || ""
          screen: modelData
          visible: root.stillsShown && still !== ""
          anchors { top: true; bottom: true; left: true; right: true }
          color: "transparent"
          WlrLayershell.namespace: "omasim-lock-still-" + layers.modelData
          WlrLayershell.layer: WlrLayer.Background
          WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
          exclusionMode: ExclusionMode.Ignore
          mask: Region {}

          Image {
            anchors.fill: parent
            source: stillWindow.still
            asynchronous: false
            cache: true
            fillMode: Image.PreserveAspectCrop
          }
        }
      }

      // The backdrop between the live wallpaper and the field: it darkens the wallpaper
      // while the field shows, so the field stands out even over the brightest formation,
      // coming and going with it at once (a fade's first frame, waking from a blank
      // screen, flashed the undimmed wallpaper). Lifted over the lock with the wallpaper.
      Variants {
        model: Quickshell.screens

        PanelWindow {
          required property var modelData
          screen: modelData
          visible: root.fieldPanelOpen
          anchors { top: true; bottom: true; left: true; right: true }
          color: "transparent"
          WlrLayershell.namespace: "omasim-lock-focus-" + layers.modelData
          WlrLayershell.layer: WlrLayer.Top
          WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
          exclusionMode: ExclusionMode.Ignore
          mask: Region {}

          // Only once locked: until then this layer is over the desktop.
          Rectangle {
            anchors.fill: parent
            color: "black"
            opacity: root.fieldShown && root.secure ? 0.85 : 0
          }
        }
      }

      // The password field, a mirror of the lock's own (which keeps the keyboard and does
      // the authentication). Open from the moment a lock is asked for (empty until the lock
      // is up), so Omasim hears of the lock through Hyprland before it takes hold.
      Variants {
        model: Quickshell.screens

        PanelWindow {
          id: fieldWindow
          required property var modelData
          screen: modelData
          visible: root.fieldPanelOpen
          implicitWidth: 381 + 40
          implicitHeight: 67 + 80
          color: "transparent"
          WlrLayershell.namespace: "omasim-lock-field-" + layers.modelData
          WlrLayershell.layer: WlrLayer.Overlay
          WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
          exclusionMode: ExclusionMode.Ignore
          mask: Region {}

          Loader {
            anchors.fill: parent
            source: Qt.resolvedUrl("FieldView.qml")
            onLoaded: {
              item.shown = Qt.binding(function() { return root.fieldShown && root.secure })
              item.liveBorderGradient = Qt.binding(function() { return root.liveBorders[fieldWindow.modelData.name] || root.liveBorder })
              item.fingerprintConfigured = Qt.binding(function() { return root.fingerprintConfigured })
              item.fingerprintUnavailable = Qt.binding(function() { return root.fingerprintUnavailable })
              item.authenticatingPassword = Qt.binding(function() { return root.authenticatingPassword })
              item.failureMessage = Qt.binding(function() { return root.failureMessage })
              item.failedAttempts = Qt.binding(function() { return root.failedAttempts })
              item.passwordLength = Qt.binding(function() { return root.enteredPassword.length })
            }
          }
        }
      }

      // Says the lock surface is up, by opening (an invisible layer, below the lock, that
      // Omasim hears of through Hyprland): only then does Omasim lift the wallpaper over
      // the lock. Lifted earlier, Hyprland left it out of the desktop it draws until the
      // lock's first frame, and the wallpaper went missing for that frame.
      PanelWindow {
        visible: root.secure && root.drawing
        implicitWidth: 1
        implicitHeight: 1
        color: "transparent"
        WlrLayershell.namespace: "omasim-lock-ready-" + layers.modelData
        WlrLayershell.layer: WlrLayer.Background
        WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
        exclusionMode: ExclusionMode.Ignore
        mask: Region {}
      }
    }
  }

  // --------------------------------------------------------------------------- IPC
  //
  // Omasim's calls, on its own target: `omarchy-shell omasim.lock <call> ...`.
  ShellIpc {
    target: "omasim.lock"

    // Omarchy's lock loaded here and has what Omasim's field reads: "ok"; loaded without
    // it: "stock" (the lock works, Omasim's part is off); not loaded: "no-lock".
    function alive(): string {
      if (!root.lock) return "no-lock"
      return root.compatible ? "ok" : "stock"
    }

    // The field border's live colours, for every screen (see liveBorder).
    function border(spec: string): string {
      return root.takeLiveBorder(spec)
    }

    // One screen's field border colours (see liveBorders).
    function borderOn(screen: string, spec: string): string {
      return root.takeLiveBorderOn(screen, spec)
    }

    // A screen's still for the lock (see omasimStills). Only Omasim's own stills, in the
    // session's runtime folder, are taken.
    function still(screen: string, url: string): string {
      if (!/^file:\/\/\/run\/user\/[0-9]+\/omasim\/lock-[A-Za-z0-9_-]{1,64}\.bmp\?v=[0-9]{1,20}$/.test(url)) return "refused"
      // Only screens there are, and only theirs kept: the map stays one entry a screen.
      var screens = Quickshell.screens || []
      var next = {}
      var known = false
      for (var i = 0; i < screens.length; i++) {
        var name = screens[i] ? screens[i].name : ""
        if (name === screen) known = true
        if (name && root.omasimStillWants[name]) next[name] = root.omasimStillWants[name]
      }
      if (!known) return "refused"
      next[screen] = url
      root.omasimStillWants = next
      return "ok"
    }

    // Omasim draws the lock screen ("1") or not ("0"), and the id in the names of the
    // layers its rules match (see omasimLayerId). Refused when Omasim's part is off.
    function drawingAs(on: string, id: string): string {
      if (!root.compatible) return "refused"
      if (!/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(id)) return "refused"
      root.omasimLayerId = id
      root.omasimDrawing = on === "1"
      if (root.omasimDrawing) omasimDrawingTimer.restart()
      else omasimDrawingTimer.stop()
      return "ok"
    }

    // Omasim no longer draws the lock screen. That it draws comes only with its id.
    function stopDrawing(): string {
      root.omasimDrawing = false
      omasimDrawingTimer.stop()
      return "ok"
    }

    // Omasim's wallpaper is over the lock now: the still layers go.
    function lifted(): string {
      if (!root.lockRequested) return "unlocked"
      root.omasimLifted = true
      return "ok"
    }
  }
}
