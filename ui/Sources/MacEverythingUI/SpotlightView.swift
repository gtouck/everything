import SwiftUI
import AppKit
import MacEverythingKit

/// Spotlight 浮窗主视图：搜索行 + 结果列表 + 预览 + 底栏，含键盘导航。
///
/// 键盘语义说明：浮窗里 TextField 始终持有焦点以便随时打字，
/// 但 ↑↓ 会被聚焦的 TextField 吞掉、↩/esc 也不一定冒泡到外层 `.onKeyPress`。
/// 因此用 NSEvent **local keyDown monitor** 拦截 ↑↓↩esc（及 ⌘R/⌘C），
/// 命中则返回 nil 吞掉事件、不命中（普通字符）则放行给 TextField。
/// 这样既能边打字边用方向键移动选中，语义稳定不依赖 SwiftUI 焦点冒泡。
struct SpotlightView: View {
    @State private var model = SearchModel(debounceMs: 40)
    @State private var selected: Int = 0
    @State private var keyMonitor: Any?
    @FocusState private var focused: Bool
    var onClose: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            searchRow
            Divider()
            HStack(spacing: 0) {
                resultList
                Divider()
                preview.frame(width: 316)
            }
            .frame(height: 452)
            Divider()
            footer.frame(height: 38)
        }
        .frame(width: 780)
        .background(GlassBackground(cornerRadius: 22))
        .clipShape(RoundedRectangle(cornerRadius: 22, style: .continuous))
        .tint(Color(hex: 0xbf5af2))
        .onAppear {
            focused = true
            installKeyMonitor()
        }
        .onDisappear { removeKeyMonitor() }
        .onChange(of: model.results.count) { selected = 0 }
    }

    // MARK: 搜索行

    private var searchRow: some View {
        HStack(spacing: 10) {
            Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
            TextField("Search", text: $model.query)
                .textFieldStyle(.plain)
                .font(.system(size: 22))
                .focused($focused)
                .onSubmit { openSelected() }
            Text("\(model.results.count)")
                .font(.system(.body, design: .monospaced))
                .foregroundStyle(.secondary)
            Text("esc")
                .font(.system(size: 11))
                .foregroundStyle(.tertiary)
        }
        .padding(.horizontal, 16)
        .frame(height: 62)
    }

    // MARK: 结果列表

    private var resultList: some View {
        ScrollViewReader { proxy in
            List(Array(model.results.enumerated()), id: \.offset,
                 selection: Binding(get: { selected }, set: { selected = $0 ?? 0 })) { i, item in
                SpotlightRow(item: item, selected: i == selected)
                    .id(i)
                    .contentShape(Rectangle())
                    .onTapGesture(count: 2) { FileActions.open(item) }
                    .onTapGesture { selected = i }
            }
            .listStyle(.plain)
            .onChange(of: selected) { proxy.scrollTo(selected, anchor: .center) }
        }
    }

    // MARK: 预览

    private var preview: some View {
        Group {
            if model.results.indices.contains(selected) {
                PreviewPane(item: model.results[selected])
            } else if model.daemonDown {
                ContentUnavailableView("Daemon not running",
                                       systemImage: "bolt.slash",
                                       description: Text("Start mac-everything-daemon"))
            } else {
                ContentUnavailableView("No selection", systemImage: "doc")
            }
        }
    }

    // MARK: 底栏

    private var footer: some View {
        HStack {
            Circle()
                .fill(Color(hex: model.daemonDown ? 0xff453a : 0x30d158))
                .frame(width: 7, height: 7)
            Text("\(model.results.count) items")
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
            Spacer()
            Text("↑↓ Navigate   ↩ Open   ⌘R Reveal")
                .font(.system(size: 11))
                .foregroundStyle(.tertiary)
        }
        .padding(.horizontal, 16)
    }

    // MARK: 键盘导航

    /// 安装 local keyDown 监视器。返回 nil 即吞掉事件、阻止其继续传播。
    private func installKeyMonitor() {
        guard keyMonitor == nil else { return }
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            switch event.keyCode {
            case 125: // ↓
                move(1); return nil
            case 126: // ↑
                move(-1); return nil
            case 53: // esc
                onClose(); return nil
            case 36, 76: // return / keypad enter
                openSelected(); return nil
            default:
                break
            }
            // ⌘R 在 Finder 中显示；⌘C 拷路径
            if event.modifierFlags.contains(.command), let chars = event.charactersIgnoringModifiers {
                switch chars.lowercased() {
                case "r": revealSelected(); return nil
                case "c": copyPathSelected(); return nil
                default: break
                }
            }
            return event   // 普通字符放行给 TextField
        }
    }

    private func removeKeyMonitor() {
        if let m = keyMonitor { NSEvent.removeMonitor(m); keyMonitor = nil }
    }

    private func move(_ d: Int) {
        guard !model.results.isEmpty else { return }
        selected = max(0, min(model.results.count - 1, selected + d))
    }

    private func openSelected() {
        if model.results.indices.contains(selected) { FileActions.open(model.results[selected]) }
    }

    private func revealSelected() {
        if model.results.indices.contains(selected) { FileActions.reveal(model.results[selected]) }
    }

    private func copyPathSelected() {
        if model.results.indices.contains(selected) { FileActions.copyPath(model.results[selected]) }
    }
}

// MARK: - 结果行

/// 单条结果：左侧文件图标，中间文件名(上)/路径(下)两行，右侧 kind。
struct SpotlightRow: View {
    let item: FileItem
    let selected: Bool

    private var fileName: String { (item.path as NSString).lastPathComponent }
    private var dirPath: String { (item.path as NSString).deletingLastPathComponent }
    private var kind: String {
        if item.isDir { return "Folder" }
        let ext = (item.path as NSString).pathExtension
        return ext.isEmpty ? "File" : ext.uppercased()
    }

    var body: some View {
        HStack(spacing: 10) {
            Image(nsImage: NSWorkspace.shared.icon(forFile: item.path))
                .resizable()
                .frame(width: 22, height: 22)
            VStack(alignment: .leading, spacing: 1) {
                Text(fileName)
                    .font(.system(size: 13))
                    .lineLimit(1)
                    .truncationMode(.middle)
                Text(dirPath)
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            Spacer(minLength: 8)
            Text(kind)
                .font(.system(size: 11))
                .foregroundStyle(.tertiary)
        }
        .padding(.vertical, 2)
    }
}

// MARK: - 预览面板

/// 预览：大缩略图(本期用系统图标占位) + 文件名 + 类型·大小 + 操作按钮。
/// 缩略图/元信息在 Task 17 后可接 ThumbnailProvider。
struct PreviewPane: View {
    let item: FileItem

    private var fileName: String { (item.path as NSString).lastPathComponent }
    private var kind: String {
        if item.isDir { return "Folder" }
        let ext = (item.path as NSString).pathExtension
        return ext.isEmpty ? "File" : ext.uppercased()
    }
    private var sizeText: String {
        item.isDir ? "—" : ByteCountFormatter.string(fromByteCount: Int64(item.size), countStyle: .file)
    }

    var body: some View {
        VStack(spacing: 14) {
            Image(nsImage: NSWorkspace.shared.icon(forFile: item.path))
                .resizable()
                .aspectRatio(contentMode: .fit)
                .frame(width: 128, height: 128)
                .padding(.top, 20)

            Text(fileName)
                .font(.system(size: 15, weight: .medium))
                .multilineTextAlignment(.center)
                .lineLimit(2)
                .truncationMode(.middle)
                .padding(.horizontal, 16)

            Text("\(kind) · \(sizeText)")
                .font(.system(size: 12))
                .foregroundStyle(.secondary)

            HStack(spacing: 10) {
                Button { FileActions.open(item) } label: {
                    Label("Open", systemImage: "arrow.up.forward.app")
                }
                Button { FileActions.reveal(item) } label: {
                    Label("Reveal", systemImage: "folder")
                }
            }
            .buttonStyle(.bordered)
            .controlSize(.small)

            Spacer()
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
