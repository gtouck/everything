import AppKit
import SwiftUI

/// 承载 MainWindow 的普通可激活 NSWindow（区别于 Spotlight 的 nonactivating panel）。
/// 单例式持有窗口；`show()` 时把 app 临时切到 regular 激活策略以便窗口能成为 key、接收键盘输入，
/// 窗口关闭后恢复 accessory（后台应用、无 Dock 图标）。
@MainActor
final class MainWindowController: NSObject, NSWindowDelegate {
    private var window: NSWindow?

    func show() {
        if let w = window {
            NSApp.setActivationPolicy(.regular)
            NSApp.activate(ignoringOtherApps: true)
            w.makeKeyAndOrderFront(nil)
            return
        }

        let hosting = NSHostingView(rootView: MainWindow())
        let w = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1080, height: 700),
            styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        w.title = "mac-everything"
        w.titlebarAppearsTransparent = true
        w.titleVisibility = .hidden
        w.isOpaque = false
        w.backgroundColor = .clear
        w.isMovableByWindowBackground = true
        w.contentView = hosting
        w.center()
        w.delegate = self
        w.isReleasedWhenClosed = false

        // 普通可激活窗口：切 regular 策略 + 激活，确保能成为 key window 接受输入
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        w.makeKeyAndOrderFront(nil)
        window = w
    }

    func windowWillClose(_ notification: Notification) {
        window = nil
        // 窗口关闭后回到后台应用策略（保留 Spotlight 热键体验）
        NSApp.setActivationPolicy(.accessory)
    }
}
