import AppKit
import QuickLookUI

/// Quick Look 预览的轻量封装。维护一份待预览路径列表，作为
/// QLPreviewPanel 的 data source / delegate，调 `preview(paths:)` 即弹出共享面板。
/// 单例避免每次新建 data source 被释放导致面板空白/崩溃。
@MainActor
final class QuickLook: NSObject {
    static let shared = QuickLook()

    fileprivate var urls: [URL] = []

    /// 预览给定路径（通常单选）。若面板已开则刷新内容。
    func preview(paths: [String]) {
        urls = paths.map { URL(fileURLWithPath: $0) }
        guard let panel = QLPreviewPanel.shared() else { return }
        panel.dataSource = self
        panel.delegate = self
        if QLPreviewPanel.sharedPreviewPanelExists() && panel.isVisible {
            panel.reloadData()
        } else {
            panel.makeKeyAndOrderFront(nil)
        }
    }
}

// QLPreviewPanel 的 data source 回调在主线程触发；协议要求 nonisolated，
// 故用 nonisolated + MainActor.assumeIsolated 安全访问主线程状态。
extension QuickLook: QLPreviewPanelDataSource {
    nonisolated func numberOfPreviewItems(in panel: QLPreviewPanel) -> Int {
        MainActor.assumeIsolated { urls.count }
    }

    nonisolated func previewPanel(_ panel: QLPreviewPanel, previewItemAt index: Int) -> any QLPreviewItem {
        MainActor.assumeIsolated { urls[index] as NSURL }
    }
}

extension QuickLook: QLPreviewPanelDelegate {}
