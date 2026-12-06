import QtQuick
import qs.Commons
import qs.Commons as Commons
import qs.Ui

// Omasim's mirror of the lock's password field, drawn above the live wallpaper: the
// field alone, on a dark plate, over nothing. It takes no input; the lock's own field,
// under the wallpaper, keeps the keyboard and does the authentication. Drawn as
// Omarchy's lock draws its field (the same sizes, colours, words and shake), with the
// border in the colours of the formation behind it when Omasim sends them.
Item {
  id: root

  property bool shown: false
  property var liveBorderGradient: null
  property bool fingerprintConfigured: false
  property bool fingerprintUnavailable: false
  property bool authenticatingPassword: false
  property string failureMessage: ""
  property int failedAttempts: 0
  property int passwordLength: 0
  property bool viewReady: false

  readonly property int fieldWidth: 381
  readonly property int fieldHeight: 67
  readonly property int outlineThickness: 3
  readonly property int fieldFontSize: Math.round(Style.font.heading * 1.125)
  readonly property int passwordDotFontSize: Math.round(Style.font.heading * 1.33)
  readonly property int passwordDotLetterSpacing: Math.round(Style.font.heading * 0.19)
  readonly property real fingerprintReserve: fingerprintConfigured ? Math.round(fingerprintIcon.implicitWidth + 12) : 0
  readonly property real passwordDotScale: dotMetrics.advanceWidth > 0
    ? Math.min(1, (dots.width - 4) / dotMetrics.advanceWidth)
    : 1
  readonly property bool errorState: failureMessage.length > 0
  readonly property var themeBorderSpec: Border.surfaceSpec("lock", "border-active", Commons.Color.lock.borderActive, root.outlineThickness, "border-alpha")
  readonly property var inputBorderSpec: errorState
    ? Border.surfaceSpec("lock", "border-error", Commons.Color.lock.borderError, root.outlineThickness, "border-alpha")
    : (liveBorderGradient
      ? ({
          color: liveBorderGradient.colors[0],
          widths: themeBorderSpec.widths,
          gradient: { colors: liveBorderGradient.colors, angle: liveBorderGradient.angle, enabled: true },
        })
      : themeBorderSpec)

  // Shown or not at once: a fade's first frame, waking from a blank screen, would show
  // the wallpaper undimmed for a moment.
  opacity: shown ? 1 : 0

  // Shake on a wrong password, as the lock's own field does.
  onFailedAttemptsChanged: {
    if (!viewReady) return
    if (failedAttempts > 0 && !Style.reduceMotion) {
      shakeAnimation.restart()
    } else {
      shakeAnimation.stop()
      shakeTransform.x = 0
    }
  }
  Component.onCompleted: viewReady = true

  TextMetrics {
    id: dotMetrics
    font.family: Style.font.family
    font.pixelSize: root.passwordDotFontSize
    font.letterSpacing: root.passwordDotLetterSpacing
    text: "●".repeat(root.passwordLength)
  }

  // A dark plate just around the field, so it reads over the wallpaper at any brightness.
  // It shakes with the field.
  Item {
    anchors.fill: parent
    transform: Translate { id: shakeTransform }

    Rectangle {
      anchors.centerIn: inputField
      width: inputField.width + 28
      height: inputField.height + 28
      radius: Style.cornerRadius + 14
      color: Commons.Color.lock.background
      opacity: 0.85
    }

    BorderSurface {
      id: inputField
      width: root.fieldWidth
      height: root.fieldHeight
      anchors.centerIn: parent
      color: Commons.Color.lock.background
      borderSpec: root.inputBorderSpec
      radius: Style.cornerRadius
      clip: true

      Text {
        id: dots
        textFormat: Text.PlainText
        anchors.fill: parent
        anchors.topMargin: inputField.borderTop
        anchors.rightMargin: inputField.borderRight + 18 + root.fingerprintReserve
        anchors.bottomMargin: inputField.borderBottom
        anchors.leftMargin: inputField.borderLeft + 18 + root.fingerprintReserve
        verticalAlignment: Text.AlignVCenter
        horizontalAlignment: Text.AlignHCenter
        clip: true
        visible: root.passwordLength > 0
        text: "●".repeat(root.passwordLength)
        color: Commons.Color.lock.text
        font.family: Style.font.family
        font.pixelSize: Math.max(1, Math.floor(root.passwordDotFontSize * root.passwordDotScale))
        font.letterSpacing: root.passwordDotLetterSpacing * root.passwordDotScale
      }

      Text {
        textFormat: Text.PlainText
        anchors.fill: dots
        text: root.authenticatingPassword ? Commons.I18n.t("lock.checking") : (root.failureMessage.length > 0 ? root.failureMessage : Commons.I18n.t("lock.enterPassword"))
        visible: root.passwordLength === 0
        color: root.authenticatingPassword ? Commons.Color.lock.text : (root.failureMessage.length > 0 ? Commons.Color.lock.textError : Commons.Color.lock.placeholder)
        font.family: Style.font.family
        font.pixelSize: root.fieldFontSize
        font.italic: !root.authenticatingPassword && root.failureMessage.length > 0
        horizontalAlignment: Text.AlignHCenter
        verticalAlignment: Text.AlignVCenter
        elide: Text.ElideRight
      }

      Text {
        id: fingerprintIcon
        textFormat: Text.PlainText
        anchors.right: parent.right
        anchors.rightMargin: inputField.borderRight + 18
        anchors.verticalCenter: parent.verticalCenter
        visible: root.fingerprintConfigured
        text: root.fingerprintUnavailable ? "󰺱" : "󰈷"
        color: root.fingerprintUnavailable ? Commons.Color.lock.textError : Commons.Color.lock.placeholder
        font.family: Style.font.family
        font.pixelSize: Math.round(root.fieldFontSize * 1.1)
        horizontalAlignment: Text.AlignHCenter
        verticalAlignment: Text.AlignVCenter
      }
    }
  }

  // A head shaking no: four swings that die down, 250 ms in all (Omarchy's lock's).
  SequentialAnimation {
    id: shakeAnimation
    NumberAnimation { target: shakeTransform; property: "x"; to: -14; duration: Style.duration(45); easing.type: Easing.OutQuad }
    NumberAnimation { target: shakeTransform; property: "x"; to: 12; duration: Style.duration(65); easing.type: Easing.InOutSine }
    NumberAnimation { target: shakeTransform; property: "x"; to: -8; duration: Style.duration(55); easing.type: Easing.InOutSine }
    NumberAnimation { target: shakeTransform; property: "x"; to: 4; duration: Style.duration(45); easing.type: Easing.InOutSine }
    NumberAnimation { target: shakeTransform; property: "x"; to: 0; duration: Style.duration(40); easing.type: Easing.OutQuad }
  }
}
