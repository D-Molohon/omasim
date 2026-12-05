import QtQuick
import qs.Ui
import qs.Commons
import qs.Commons as Commons

// One labelled slider row on a single line: the label, the slider, then the value.
// The value is also a text field: click it, type a number and press Enter (Esc cancels).
// `moved` fires while dragging (throttled by the panel) and `released` on let-go or
// when a typed value is entered.
Item {
  id: row
  property QtObject bar: null
  property string label: ""
  property real value: 0
  property real minimum: 0
  property real maximum: 1
  property real step: 0.05
  // Typed values may go past the slider's ends when the setting allows it.
  property real typedMinimum: minimum
  property real typedMaximum: maximum
  // Formats the shown value; receives the live value while dragging.
  property var format: function(v) { return Number(v).toFixed(2) }
  // Turns typed text into a slider value, or NaN when it isn't one. The default reads
  // the first number in the text, so "×1.5", "200" and "1.5x" all work.
  property var parse: function(text) {
    var m = String(text).match(/-?\d*\.?\d+/)
    return m ? parseFloat(m[0]) : NaN
  }
  // Drawn in the accent colour: the setting performance mode is using right now.
  property bool highlighted: false
  // A − button left of the slider and a + right of it, each moving it one step (held,
  // they repeat).
  property bool stepButtons: false
  // The value the buttons last set, until the setting comes back with it, so quick
  // clicks add up instead of each starting from the value before.
  property real stepped: NaN
  function stepBy(n) {
    var from = isNaN(row.stepped) ? row.value : row.stepped
    var v = Math.round((from + n * row.step) / row.step) * row.step
    v = Math.max(row.minimum, Math.min(row.maximum, v))
    row.stepped = v
    steppedTimer.restart()
    row.released(v)
  }
  Timer { id: steppedTimer; interval: 1500; onTriggered: row.stepped = NaN }
  // Which of the panel's groups the row is in ("camera" for the Move and Camera rows),
  // for the Reset and Randomize buttons.
  property string group: ""
  // Sets it to a random place on its slider, on its own steps.
  // Randomize stays below this: experimental reaches (density and trails to 500%, jitter
  // 10) are for choosing, not rolling into.
  property real randomMaximum: maximum
  function randomize() {
    var n = Math.round((Math.min(row.maximum, row.randomMaximum) - row.minimum) / row.step)
    var v = row.minimum + Math.floor(Math.random() * (n + 1)) * row.step
    row.stepped = v
    steppedTimer.restart()
    row.released(v)
  }
  function setTo(v) {
    row.stepped = v
    steppedTimer.restart()
    row.released(v)
  }
  signal moved(real value)
  signal released(real value)

  readonly property color fg: row.bar ? row.bar.foreground : Commons.Color.foreground
  // The panel passes its own (a screen's formation colours); the theme's otherwise.
  property color accent: Commons.Color.accent
  readonly property color tint: row.highlighted ? row.accent : row.fg
  readonly property real current: isNaN(row.stepped) ? row.value : row.stepped
  readonly property string shown: row.format(slider.dragging ? slider.liveValue : row.current)

  // Every row's label takes the same width, so the sliders line up.
  property real labelWidth: Math.round(width * 0.36)

  width: parent ? parent.width : 0
  implicitHeight: Math.max(header.implicitHeight, valueBox.height, slider.implicitHeight)

  function commit() {
    var v = row.parse(valueField.text)
    if (!isNaN(v)) {
      v = Math.max(row.typedMinimum, Math.min(row.typedMaximum, v))
      row.released(v)
    }
    valueField.text = Qt.binding(function() { return row.shown })
  }

    PanelSectionHeader {
      id: header
      text: row.label
      foreground: row.tint
      fontFamily: row.bar ? row.bar.fontFamily : Style.font.family
      width: row.labelWidth
      elide: Text.ElideRight
      anchors.left: parent.left
      anchors.verticalCenter: parent.verticalCenter
    }

    // A faint box appears on hover and while typing, so the number reads as editable.
    Rectangle {
      id: valueBox
      anchors.right: parent.right
      anchors.verticalCenter: parent.verticalCenter
      // A fixed width (unless the value is longer), so every row's slider ends in line.
      width: Math.max(valueField.contentWidth + Style.space(12), Style.space(64))
      height: valueField.implicitHeight + Style.space(6)
      radius: Math.min(4, Style.cornerRadius)
      color: valueField.activeFocus ? Qt.rgba(row.fg.r, row.fg.g, row.fg.b, 0.08) : "transparent"
      border.width: 1
      border.color: valueField.activeFocus ? Qt.rgba(row.fg.r, row.fg.g, row.fg.b, 0.5)
        : valueHover.hovered ? Qt.rgba(row.fg.r, row.fg.g, row.fg.b, 0.25) : "transparent"

      HoverHandler { id: valueHover; cursorShape: Qt.IBeamCursor }

      TextInput {
        id: valueField
        anchors.fill: parent
        anchors.leftMargin: Style.space(6)
        anchors.rightMargin: Style.space(6)
        verticalAlignment: TextInput.AlignVCenter
        horizontalAlignment: TextInput.AlignRight
        text: row.shown
        color: activeFocus ? row.fg : row.highlighted ? row.tint : Qt.darker(row.fg, 1.4)
        selectionColor: Qt.rgba(row.fg.r, row.fg.g, row.fg.b, 0.3)
        selectedTextColor: row.fg
        font.family: row.bar ? row.bar.fontFamily : Style.font.family
        font.pixelSize: Style.font.caption
        font.bold: true
        selectByMouse: true
        clip: true
        property bool cancelled: false
        onActiveFocusChanged: {
          if (activeFocus) {
            cancelled = false
            selectAll()
          } else if (cancelled) {
            text = Qt.binding(function() { return row.shown })
          } else {
            row.commit()
          }
        }
        onAccepted: focus = false
        // Esc leaves the field without closing the panel.
        Keys.onEscapePressed: function(event) { cancelled = true; focus = false; event.accepted = true }
        // Arrow keys stay in the field rather than switching formations.
        Keys.onLeftPressed: function(event) { cursorPosition = Math.max(0, cursorPosition - 1); event.accepted = true }
        Keys.onRightPressed: function(event) { cursorPosition = Math.min(length, cursorPosition + 1); event.accepted = true }
      }
    }

  component StepButton: Rectangle {
    id: stepButton
    property string glyph: ""
    property int direction: 1
    visible: row.stepButtons
    width: row.stepButtons ? Style.space(18) : 0
    height: width
    radius: Math.min(4, Style.cornerRadius)
    anchors.verticalCenter: parent.verticalCenter
    color: stepArea.pressed ? Qt.rgba(row.fg.r, row.fg.g, row.fg.b, 0.18)
      : stepArea.containsMouse ? Qt.rgba(row.fg.r, row.fg.g, row.fg.b, 0.08) : "transparent"
    border.width: 1
    border.color: Qt.rgba(row.fg.r, row.fg.g, row.fg.b, stepArea.containsMouse ? 0.4 : 0.2)
    Text {
      anchors.centerIn: parent
      text: stepButton.glyph
      color: row.tint
      font.family: row.bar ? row.bar.fontFamily : Style.font.family
      font.pixelSize: Style.font.caption
      font.bold: true
    }
    MouseArea {
      id: stepArea
      anchors.fill: parent
      hoverEnabled: true
      cursorShape: Qt.PointingHandCursor
      onPressed: { if (valueField.activeFocus) valueField.focus = false; row.stepBy(stepButton.direction); repeatTimer.interval = 400; repeatTimer.start() }
      onReleased: repeatTimer.stop()
      onCanceled: repeatTimer.stop()
    }
    Timer {
      id: repeatTimer
      repeat: true
      onTriggered: { interval = 70; row.stepBy(stepButton.direction) }
    }
  }

  StepButton {
    id: minusButton
    glyph: "−"
    direction: -1
    anchors.left: header.right
    anchors.leftMargin: Style.space(8)
  }

  StepButton {
    id: plusButton
    glyph: "+"
    direction: 1
    anchors.right: valueBox.left
    anchors.rightMargin: Style.space(6)
  }

  PanelSlider {
    id: slider
    bar: row.bar
    anchors.left: row.stepButtons ? minusButton.right : header.right
    anchors.leftMargin: row.stepButtons ? Style.space(6) : Style.space(8)
    anchors.right: row.stepButtons ? plusButton.left : valueBox.left
    anchors.rightMargin: Style.space(6)
    anchors.verticalCenter: parent.verticalCenter
    minimum: row.minimum
    maximum: row.maximum
    step: row.step
    value: Math.max(row.minimum, Math.min(row.maximum, row.current))
    onMoved: function(v) { if (valueField.activeFocus) valueField.focus = false; row.stepped = NaN; row.moved(v) }
    // Held at the released value until the daemon's answer comes (a formation reloading
    // for it can take a moment), rather than jumping back to the old one meanwhile.
    onReleased: function(v) { row.stepped = v; steppedTimer.restart(); row.released(v) }
    // A drag always ends when the button goes up, wherever the pointer is. The shell's
    // slider ends one only on its release event: when the panel's scrolling took the
    // drag (a cancel), or the release was lost, it kept following the pointer. Its mouse
    // area is told not to give the drag away, and a cancel, or the pointer moving with
    // the button up, ends it as a release would.
    function endDrag() {
      if (!slider.dragging) return
      slider.dragging = false
      slider.released(slider.liveValue)
      slider.liveValue = slider.value
    }
    Component.onCompleted: {
      for (var i = 0; i < slider.children.length; i++) {
        var a = slider.children[i]
        if (a.preventStealing === undefined || a.canceled === undefined) continue
        a.preventStealing = true
        a.canceled.connect(slider.endDrag)
        a.positionChanged.connect(function(mouse) { if (!(mouse.buttons & Qt.LeftButton)) slider.endDrag() })
      }
    }
  }

  // The wheel scrolls the panel, not the setting under the pointer: the shell's slider
  // steps its value on the wheel, so scrolling a tall panel used to change whatever
  // sliders passed under it. Takes no buttons, so clicks and drags still reach it.
  MouseArea {
    anchors.fill: slider
    z: 1
    acceptedButtons: Qt.NoButton
    onWheel: function(wheel) {
      var f = row.parent
      while (f && (f.contentY === undefined || f.contentHeight === undefined)) f = f.parent
      if (!f) return
      var most = Math.max(0, f.contentHeight - f.height)
      f.contentY = Math.max(0, Math.min(most, f.contentY - wheel.angleDelta.y))
    }
  }
}
