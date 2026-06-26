import SwiftUI
import AppKit
import MacEverythingKit

/// 主窗口结果表：`Table(model.filteredResults, selection:)`，5 列
/// Name / Path / Size / Modified / Kind。选中即驱动右侧预览。
///
/// 键位语义：↩ open、⌘R reveal、Space Quick Look、⌘C copyPath。
/// macOS 26 + NSWindow 宿主下 Table 自身不直接暴露这些键，故用 local keyDown
/// monitor 拦截（仅当本窗口为 key 时生效，避免影响 Spotlight）。普通字符放行。
struct ResultTable: View {
    @Bindable var model: SearchModel
    @Binding var selected: FileItem.ID?

    @State private var keyMonitor: Any?

    private var rows: [FileItem] { model.filteredResults }

    var body: some View {
        Table(rows, selection: $selected) {
            TableColumn("Name") { item in
                HStack(spacing: 6) {
                    Image(nsImage: NSWorkspace.shared.icon(forFile: item.path))
                        .resizable().frame(width: 16, height: 16)
                    Text((item.path as NSString).lastPathComponent)
                        .lineLimit(1).truncationMode(.middle)
                }
            }
            .width(min: 160, ideal: 240)

            TableColumn("Path") { item in
                Text((item.path as NSString).deletingLastPathComponent)
                    .foregroundStyle(.secondary)
                    .lineLimit(1).truncationMode(.middle)
            }
            .width(min: 140, ideal: 260)

            TableColumn("Size") { item in
                Text(item.isDir ? "—"
                     : ByteCountFormatter.string(fromByteCount: Int64(item.size), countStyle: .file))
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            }
            .width(min: 60, ideal: 84)

            TableColumn("Modified") { item in
                Text(Date(timeIntervalSince1970: TimeInterval(item.mtime))
                    .formatted(date: .abbreviated, time: .shortened))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            .width(min: 110, ideal: 150)

            TableColumn("Kind") { item in
                Text(Self.kindLabel(KindClassifier.kind(of: item)))
                    .foregroundStyle(.tertiary)
            }
            .width(min: 70, ideal: 96)
        }
        .tableStyle(.inset)
        .onAppear { installKeyMonitor() }
        .onDisappear { removeKeyMonitor() }
        .onChange(of: rows.map(\.id)) {
            // 过滤/排序变动后若选中项已不在表内，清空选中
            if let sel = selected, !rows.contains(where: { $0.id == sel }) { selected = nil }
        }
    }

    private var selectedItem: FileItem? {
        guard let sel = selected else { return nil }
        return rows.first { $0.id == sel }
    }

    // MARK: 键盘动作

    private func installKeyMonitor() {
        guard keyMonitor == nil else { return }
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            // monitor 整窗生效：文本编辑控件聚焦时（如工具栏 TextField 的 field editor，
            // 实为 NSTextView/NSText 子类）不拦截任何键，原样交给系统，
            // 避免吞掉搜索框里的空格 / ⌘C 选中复制等输入。
            if let responder = event.window?.firstResponder,
               responder is NSText || responder is NSTextView {
                return event
            }
            guard let item = selectedItem else { return event }
            switch event.keyCode {
            case 36, 76:      // return / keypad enter
                FileActions.open(item); return nil
            case 49:          // space → Quick Look
                QuickLook.shared.preview(paths: [item.path]); return nil
            default:
                break
            }
            if event.modifierFlags.contains(.command),
               let chars = event.charactersIgnoringModifiers?.lowercased() {
                switch chars {
                case "r": FileActions.reveal(item); return nil
                case "c": FileActions.copyPath(item); return nil
                default: break
                }
            }
            return event
        }
    }

    private func removeKeyMonitor() {
        if let m = keyMonitor { NSEvent.removeMonitor(m); keyMonitor = nil }
    }

    static func kindLabel(_ k: Kind) -> String {
        switch k {
        case .all:       return "Item"
        case .documents: return "Document"
        case .images:    return "Image"
        case .folders:   return "Folder"
        case .code:      return "Code"
        case .apps:      return "Application"
        }
    }
}
