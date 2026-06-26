import SwiftUI
import AppKit
import MacEverythingKit

/// 预览面板：异步 16:10 缩略图（失败回退系统大图标）+ 文件名 + 元信息表
/// （Where/Kind/Size/Created/Modified/Last opened/Dimensions）+ 操作按钮
/// （Open 染色玻璃突出 / Reveal / Quick Look / Copy Path / Copy）。
///
/// 缩略图用 `.task(id:)` 异步取，随选中项变化重取，绝不阻塞主线程；
/// 元信息用 `URL.resourceValues(forKeys:)` 取（creationDate/contentModificationDate 等）。
struct PreviewPane: View {
    let item: FileItem

    @State private var thumbnail: NSImage?
    @State private var meta: PreviewMeta = .init()

    private var fileName: String { (item.path as NSString).lastPathComponent }
    private var dirPath: String { (item.path as NSString).deletingLastPathComponent }
    private var kind: Kind { KindClassifier.kind(of: item) }
    private var kindText: String {
        switch kind {
        case .all:       return "Item"
        case .documents: return "Document"
        case .images:    return "Image"
        case .folders:   return "Folder"
        case .code:      return "Code"
        case .apps:      return "Application"
        }
    }
    private var sizeText: String {
        item.isDir ? "—" : ByteCountFormatter.string(fromByteCount: Int64(item.size), countStyle: .file)
    }

    var body: some View {
        VStack(spacing: 14) {
            thumbnailView
                .padding(.top, 20)

            Text(fileName)
                .font(.system(size: 15, weight: .medium))
                .multilineTextAlignment(.center)
                .lineLimit(2)
                .truncationMode(.middle)
                .padding(.horizontal, 16)

            Text("\(kindText) · \(sizeText)")
                .font(.system(size: 12))
                .foregroundStyle(.secondary)

            metaTable
                .padding(.horizontal, 18)

            actions

            Spacer()
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        // 选中项变化时：先清旧缩略图与元信息，再异步重取
        .task(id: item.id) {
            thumbnail = nil
            meta = PreviewMeta(from: item)
            thumbnail = await ThumbnailProvider.thumbnail(forPath: item.path, width: 196)
        }
    }

    // MARK: 缩略图

    private var thumbnailView: some View {
        Group {
            if let img = thumbnail {
                Image(nsImage: img)
                    .resizable()
                    .aspectRatio(contentMode: .fit)
            } else {
                // 取图期间用系统图标占位，避免空白
                Image(nsImage: NSWorkspace.shared.icon(forFile: item.path))
                    .resizable()
                    .aspectRatio(contentMode: .fit)
            }
        }
        .frame(width: 196, height: 122)            // 16:10
        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(.white.opacity(0.10), lineWidth: 0.5)
        )
    }

    // MARK: 元信息表

    private var metaTable: some View {
        VStack(alignment: .leading, spacing: 5) {
            metaRow("Where", dirPath, truncate: true)
            if let d = meta.dimensions { metaRow("Dimensions", d) }
            if let c = meta.created { metaRow("Created", c) }
            if let m = meta.modified { metaRow("Modified", m) }
            if let o = meta.lastOpened { metaRow("Last opened", o) }
        }
        .font(.system(size: 11))
    }

    private func metaRow(_ label: String, _ value: String, truncate: Bool = false) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Text(label)
                .foregroundStyle(.tertiary)
                .frame(width: 78, alignment: .trailing)
            Text(value)
                .foregroundStyle(.secondary)
                .lineLimit(truncate ? 1 : 2)
                .truncationMode(.middle)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    // MARK: 操作按钮

    private var actions: some View {
        VStack(spacing: 8) {
            Button { FileActions.open(item) } label: {
                Label("Open", systemImage: "arrow.up.forward.app")
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)     // 染色玻璃突出
            .controlSize(.large)

            HStack(spacing: 8) {
                Button { FileActions.reveal(item) } label: {
                    Label("Reveal", systemImage: "folder")
                }
                Button { QuickLook.shared.preview(paths: [item.path]) } label: {
                    Label("Quick Look", systemImage: "eye")
                }
            }
            .buttonStyle(.bordered)

            HStack(spacing: 8) {
                Button { FileActions.copyPath(item) } label: {
                    Label("Copy Path", systemImage: "doc.on.clipboard")
                }
                Button { FileActions.copyFile(item) } label: {
                    Label("Copy", systemImage: "doc.on.doc")
                }
            }
            .buttonStyle(.bordered)
        }
        .controlSize(.small)
        .padding(.horizontal, 18)
    }
}

// MARK: - 元信息抽取

/// 选中项的展示用元信息。从 URL.resourceValues 读取并格式化。
struct PreviewMeta {
    var created: String?
    var modified: String?
    var lastOpened: String?
    var dimensions: String?

    init() {}

    init(from item: FileItem) {
        let url = URL(fileURLWithPath: item.path)
        let keys: Set<URLResourceKey> = [
            .creationDateKey, .contentModificationDateKey, .contentAccessDateKey
        ]
        if let v = try? url.resourceValues(forKeys: keys) {
            created = v.creationDate.map(Self.fmt)
            modified = v.contentModificationDate.map(Self.fmt)
            lastOpened = v.contentAccessDate.map(Self.fmt)
        } else {
            // 回退到 FileItem 自带 mtime
            modified = Self.fmt(Date(timeIntervalSince1970: TimeInterval(item.mtime)))
        }
        // 图片尺寸：仅对图片类型读取像素宽高（轻量，CGImageSource header）
        if KindClassifier.kind(of: item) == .images,
           let src = CGImageSourceCreateWithURL(url as CFURL, nil),
           let props = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any],
           let w = props[kCGImagePropertyPixelWidth] as? Int,
           let hgt = props[kCGImagePropertyPixelHeight] as? Int {
            dimensions = "\(w) × \(hgt)"
        }
    }

    private static let dateFormatter: DateFormatter = {
        let f = DateFormatter()
        f.dateStyle = .medium
        f.timeStyle = .short
        return f
    }()

    static func fmt(_ d: Date) -> String { dateFormatter.string(from: d) }
}
