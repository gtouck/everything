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

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    let spotlight = SpotlightPanel()
    let mainWindow = MainWindowController()
    var hotKey: GlobalHotKey?

    func applicationDidFinishLaunching(_ notification: Notification) {
        // 后台应用：不在 Dock 显示，由热键驱动浮窗。
        NSApp.setActivationPolicy(.accessory)

        let hk = GlobalHotKey.optionCommandSpace
        hotKey = GlobalHotKey(keyCode: hk.keyCode, modifiers: hk.modifiers) { [weak self] in
            self?.spotlight.toggle()
        }

        setupMenu()
    }

    /// 打开主窗口入口：⌘N 菜单项（也是 Dock 菜单项）。
    @MainActor @objc func openMainWindow(_ sender: Any?) {
        mainWindow.show()
    }

    /// Dock 图标菜单（仅在主窗口把策略切到 regular 后才有 Dock 图标可右键）。
    @MainActor func applicationDockMenu(_ sender: NSApplication) -> NSMenu? {
        let menu = NSMenu()
        menu.addItem(withTitle: "New Window", action: #selector(openMainWindow(_:)), keyEquivalent: "")
        return menu
    }

    /// 构建主菜单：File ▸ New Window (⌘N) + 标准 Edit（复制/粘贴等系统快捷键）。
    @MainActor private func setupMenu() {
        let main = NSMenu()

        // App 菜单
        let appItem = NSMenuItem()
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "Quit mac-everything",
                        action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu
        main.addItem(appItem)

        // File 菜单
        let fileItem = NSMenuItem()
        let fileMenu = NSMenu(title: "File")
        let newItem = NSMenuItem(title: "New Window",
                                 action: #selector(openMainWindow(_:)), keyEquivalent: "n")
        newItem.target = self
        fileMenu.addItem(newItem)
        fileMenu.addItem(NSMenuItem(title: "Close",
                                    action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w"))
        fileItem.submenu = fileMenu
        main.addItem(fileItem)

        // Edit 菜单（提供 ⌘C/⌘V/⌘A 等系统响应链动作）
        let editItem = NSMenuItem()
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = editMenu
        main.addItem(editItem)

        NSApp.mainMenu = main
    }
}
