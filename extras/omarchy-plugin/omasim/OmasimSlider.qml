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
  signal moved(real value)
  signal released(real value)

  readonly property color fg: row.bar ? row.bar.foreground : Commons.Color.foreground
  readonly property color tint: row.highlighted ? Commons.Color.accent : row.fg
  readonly property string shown: row.format(slider.dragging ? slider.liveValue : row.value)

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

  PanelSlider {
    id: slider
    bar: row.bar
    anchors.left: header.right
    anchors.leftMargin: Style.space(8)
    anchors.right: valueBox.left
    anchors.rightMargin: Style.space(6)
    anchors.verticalCenter: parent.verticalCenter
    minimum: row.minimum
    maximum: row.maximum
    step: row.step
    value: Math.max(row.minimum, Math.min(row.maximum, row.value))
    onMoved: function(v) { if (valueField.activeFocus) valueField.focus = false; row.moved(v) }
    onReleased: function(v) { row.released(v) }
  }
}
