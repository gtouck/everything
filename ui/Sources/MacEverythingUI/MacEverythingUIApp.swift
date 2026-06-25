import SwiftUI
import AppKit

/// 从裸 SPM 可执行文件（非 .app bundle）启动时，进程默认不是常规前台 GUI app，
/// 窗口拿不到 key 状态 → TextField 无法获得键盘焦点、打不了字。
/// 这里把激活策略设为 .regular 并主动激活，使窗口可成为 key 接收输入。
final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }
}

@main
struct MacEverythingUIApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate

    var body: some Scene {
        WindowGroup {
            SearchView()
        }
        .defaultSize(width: 720, height: 480)
    }
}
