import SwiftUI
import MacEverythingKit

/// 主窗口（深度浏览）：工具栏(52) / 三栏主体(Sidebar 224 + ResultTable + PreviewPane 332) / 状态栏(28)。
/// 整窗 Liquid Glass 背景(圆角 18) + 品牌紫 tint；onAppear/onDisappear 启停 StatusModel 轮询。
struct MainWindow: View {
    @State private var model = SearchModel()
    @State private var status: StatusModel
    @State private var selected: FileItem.ID?

    init() {
        _status = State(initialValue: StatusModel(
            client: DaemonClient(socketPath: DaemonClient.defaultSocketPath())))
    }

    var body: some View {
        VStack(spacing: 0) {
            toolbar.frame(height: 52)
            Divider()
            HStack(spacing: 0) {
                Sidebar(model: model).frame(width: 224)
                Divider()
                ResultTable(model: model, selected: $selected)
                    .frame(maxWidth: .infinity)
                Divider()
                previewPane.frame(width: 332)
            }
            Divider()
            statusBar.frame(height: 28)
        }
        .frame(minWidth: 1000, minHeight: 640)
        .background(GlassBackground(cornerRadius: 18))
        .tint(Color(hex: 0xbf5af2))
        .onAppear { status.start() }
        .onDisappear { status.stop() }
    }

    private var current: FileItem? { model.filteredResults.first { $0.id == selected } }

    @ViewBuilder
    private var previewPane: some View {
        if let item = current {
            PreviewPane(item: item)
        } else if model.daemonDown {
            ContentUnavailableView("Daemon not running",
                                   systemImage: "bolt.slash",
                                   description: Text("Start mac-everything-daemon"))
        } else {
            ContentUnavailableView("No selection", systemImage: "doc")
        }
    }

    // MARK: 工具栏

    private var toolbar: some View {
        HStack {
            Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
            TextField("Search", text: $model.query)
                .textFieldStyle(.roundedBorder)
                .frame(maxWidth: 360)
            Spacer()
            Picker("Sort", selection: $model.sortOrder) {
                Text("Name").tag(SortOrder.name)
                Text("Date").tag(SortOrder.date)
                Text("Size").tag(SortOrder.size)
            }
            .pickerStyle(.menu)
            .frame(width: 160)
        }
        .padding(.horizontal, 14)
    }

    // MARK: 状态栏

    private var statusBar: some View {
        HStack {
            Circle()
                .fill(status.reachable ? Color(hex: 0x30d158) : .gray)
                .frame(width: 7, height: 7)
            Text(status.reachable
                 ? "Index up to date · \(status.itemCount) items"
                 : "守护进程未运行")
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
            Spacer()
            Text("↩ Open   ⌘R Reveal   Space Quick Look   ⌘C Copy")
                .font(.system(size: 11))
                .foregroundStyle(.tertiary)
        }
        .padding(.horizontal, 14)
    }
}
