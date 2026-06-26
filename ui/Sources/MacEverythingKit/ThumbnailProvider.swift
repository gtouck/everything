import AppKit
import QuickLookThumbnailing

/// 异步缩略图提供者。优先用 QLThumbnailGenerator 生成 16:10 缩略图，
/// 失败（无 QL 表示、生成出错）则回退到 NSWorkspace 的系统大图标。
/// 放在 Kit：纯 AppKit/QuickLook 依赖，无 SwiftUI；纯逻辑部分（目标尺寸计算）可自检。
public enum ThumbnailProvider {
    /// 16:10 的目标缩略图像素尺寸：给定宽度算出高度。
    /// 纯函数，便于自检。
    public static func targetSize(width: CGFloat) -> CGSize {
        CGSize(width: width, height: (width * 10.0 / 16.0).rounded())
    }

    /// 异步取缩略图。先尝试 QuickLook（low-quality→high-quality 表示），
    /// 全部失败时回退系统图标。返回的 NSImage 一定非 nil（最差也是图标）。
    /// - Parameters:
    ///   - path: 文件路径
    ///   - width: 期望宽度（point），高度按 16:10 推导
    ///   - scale: 屏幕缩放（点→像素），默认取主屏
    public static func thumbnail(forPath path: String,
                                 width: CGFloat,
                                 scale: CGFloat = NSScreen.main?.backingScaleFactor ?? 2.0) async -> NSImage {
        let size = targetSize(width: width)
        let url = URL(fileURLWithPath: path)

        let request = QLThumbnailGenerator.Request(
            fileAt: url,
            size: size,
            scale: scale,
            representationTypes: .all
        )

        let generator = QLThumbnailGenerator.shared
        if let rep = try? await generator.generateBestRepresentation(for: request) {
            return rep.nsImage
        }

        // 回退：系统大图标
        let icon = NSWorkspace.shared.icon(forFile: path)
        icon.size = NSSize(width: width, height: width)
        return icon
    }
}
