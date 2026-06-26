import SwiftUI
import AppKit
import MacEverythingKit

/// 后台应用入口：无主窗口（窗口由 SpotlightPanel 管理），靠全局热键唤起浮窗。
/// Info.plist 已设 LSUIElement=true，进程无 Dock 图标。
@main
struct MacEverythingUIApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) var delegate

    var body: some Scene {
        // 无主 Scene；提供一个空 Settings 以满足 App 协议，窗口全权交给 panel。
        Settings { EmptyView() }
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    let spotlight = SpotlightPanel()
    var hotKey: GlobalHotKey?

    func applicationDidFinishLaunching(_ notification: Notification) {
        // 后台应用：不在 Dock 显示，由热键驱动浮窗。
        NSApp.setActivationPolicy(.accessory)

        let hk = GlobalHotKey.optionCommandSpace
        hotKey = GlobalHotKey(keyCode: hk.keyCode, modifiers: hk.modifiers) { [weak self] in
            self?.spotlight.toggle()
        }
    }
}
