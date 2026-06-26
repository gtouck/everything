import AppKit
import Carbon.HIToolbox

/// 进程级全局热键。基于 Carbon RegisterEventHotKey，无需辅助功能授权。
///
/// Carbon 的 InstallEventHandler 回调（函数指针）无法捕获 Swift 闭包上下文，
/// 因此借助 `static var shared` 让 C 回调访问当前实例。
/// Carbon 热键事件始终在主运行循环（kCFRunLoopDefaultMode）上派发，
/// 故对 `shared` 的读写只在主线程发生，不存在数据竞争。
/// 用 `nonisolated(unsafe)` 告知 Swift 6 并发检查器：
/// 我们已手工保证线程安全，无需编译器级别的隔离。
final class GlobalHotKey {
    private var ref: EventHotKeyRef?
    private var handlerRef: EventHandlerRef?
    private let handler: () -> Void

    // nonisolated(unsafe)：C 回调无法访问 actor 隔离的存储；
    // 安全前提：Carbon 热键事件仅在主运行循环触发，读写 shared 始终在主线程。
    nonisolated(unsafe) private static var shared: GlobalHotKey?

    init(keyCode: UInt32, modifiers: UInt32, handler: @escaping () -> Void) {
        self.handler = handler
        GlobalHotKey.shared = self

        var eventType = EventTypeSpec(
            eventClass: OSType(kEventClassKeyboard),
            eventKind: UInt32(kEventHotKeyPressed)
        )

        // InstallEventHandler 的回调必须是 C 函数指针（不能捕获上下文），
        // 故通过 static shared 访问当前实例的 handler。
        InstallEventHandler(
            GetApplicationEventTarget(),
            { (_: EventHandlerCallRef?, _: EventRef?, _: UnsafeMutableRawPointer?) -> OSStatus in
                GlobalHotKey.shared?.handler()
                return noErr
            },
            1,
            &eventType,
            nil,
            &handlerRef
        )

        let hotKeyID = EventHotKeyID(signature: OSType(0x4d455654 /* 'MEVT' */), id: 1)
        RegisterEventHotKey(
            keyCode,
            modifiers,
            hotKeyID,
            GetApplicationEventTarget(),
            0,
            &ref
        )
    }

    deinit {
        if let ref { UnregisterEventHotKey(ref) }
        if let handlerRef { RemoveEventHandler(handlerRef) }
        // 清除 shared 引用以避免悬空指针（如进程中只有一个实例则 nil 即可）
        GlobalHotKey.shared = nil
    }

    /// ⌥⌘Space：keyCode 49（kVK_Space），modifiers = optionKey | cmdKey
    static let optionCommandSpace = (
        keyCode: UInt32(kVK_Space),
        modifiers: UInt32(optionKey | cmdKey)
    )
}
