import AppKit
import SwiftUI

/// 无边框 floating NSPanel，宿主 SpotlightView。
/// `toggle()` 唤起/隐藏，居中，入场 fade + 上移 ~0.42s。
///
/// 焦点要点：`.nonactivatingPanel` 不会把整个 app 切到前台，
/// 但默认的 NSPanel 在该样式下 `canBecomeKey` 为 false，TextField 拿不到键盘焦点、打不了字。
/// 故用 `KeyablePanel` 覆写 `canBecomeKey = true`，并在 show 时 `NSApp.activate` + `makeKey`，
/// 保证唤起后输入框立刻可输入。
@MainActor
final class SpotlightPanel {
    private var panel: NSPanel?

    func toggle() {
        if let p = panel, p.isVisible { hide(); return }
        show()
    }

    private func show() {
        let hosting = NSHostingView(rootView: SpotlightView(onClose: { [weak self] in self?.hide() }))
        let p = KeyablePanel(
            contentRect: NSRect(x: 0, y: 0, width: 780, height: 552),
            styleMask: [.nonactivatingPanel, .titled, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        p.titleVisibility = .hidden
        p.titlebarAppearsTransparent = true
        p.isOpaque = false
        p.backgroundColor = .clear
        p.hasShadow = true
        p.level = .floating
        p.isMovableByWindowBackground = true
        // 切空间时跟随，避免热键唤起到错误空间
        p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        p.contentView = hosting
        p.center()
        p.alphaValue = 0

        NSApp.activate(ignoringOtherApps: true)
        p.makeKeyAndOrderFront(nil)

        // 入场：先把窗口下移 12pt，再动画回到中心并淡入
        let target = p.frame.origin
        p.setFrameOrigin(NSPoint(x: target.x, y: target.y - 12))
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.42
            ctx.timingFunction = CAMediaTimingFunction(controlPoints: 0.2, 0.8, 0.25, 1)
            p.animator().alphaValue = 1
            p.animator().setFrameOrigin(target)
        }
        panel = p
    }

    private func hide() {
        panel?.orderOut(nil)
        panel = nil
    }
}

/// 无边框/nonactivating 面板默认 canBecomeKey == false，导致 TextField 无法接收键盘。
/// 覆写为 true，使浮窗可成为 key window、输入框可立即打字。
private final class KeyablePanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}
