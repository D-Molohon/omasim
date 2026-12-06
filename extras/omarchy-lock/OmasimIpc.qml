import QtQuick
import Quickshell
import qs.Commons

// Omasim's calls to its lock plugin, on the plugin's own target: `omarchy-shell
// omasim.lock <call> ...`. Loaded at run time by Service.qml, so the shell's IPC type
// (ShellIpc, from qs.Commons) can't keep the lock plugin itself from loading. The calls
// act on the plugin through `service`. Kept off the IPC handler itself: a property of its
// own would add a change signal, which Quickshell warns about on one.
Item {
  id: root

  property var service: null

  ShellIpc {
    target: "omasim.lock"

    // Omarchy's lock loaded here and has what Omasim's field reads: "ok"; loaded without
    // it: "stock" (the lock works, Omasim's part is off); not loaded: "no-lock".
    function alive(): string {
      if (!root.service) return "loading"
      if (!root.service.lock) return "no-lock"
      return root.service.compatible ? "ok" : "stock"
    }

    // The field border's live colours, for every screen (see liveBorder).
    function border(spec: string): string {
      return root.service.takeLiveBorder(spec)
    }

    // One screen's field border colours (see liveBorders).
    function borderOn(screen: string, spec: string): string {
      return root.service.takeLiveBorderOn(screen, spec)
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
        if (name && root.service.omasimStillWants[name]) next[name] = root.service.omasimStillWants[name]
      }
      if (!known) return "refused"
      next[screen] = url
      root.service.omasimStillWants = next
      return "ok"
    }

    // Omasim draws the lock screen ("1") or not ("0"), and the id in the names of the
    // layers its rules match (see omasimLayerId). Refused when Omasim's part is off.
    function drawingAs(on: string, id: string): string {
      if (!root.service.compatible) return "refused"
      if (!/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(id)) return "refused"
      root.service.setDrawing(on === "1", id)
      return "ok"
    }

    // Omasim no longer draws the lock screen. That it draws comes only with its id.
    function stopDrawing(): string {
      root.service.setDrawing(false, root.service.omasimLayerId)
      return "ok"
    }

    // Omasim's wallpaper is over the lock now: the still layers go.
    function lifted(): string {
      if (!root.service.lockRequested) return "unlocked"
      root.service.omasimLifted = true
      return "ok"
    }
  }
}
