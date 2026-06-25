import SwiftUI
import AppKit
import MacEverythingKit

struct SearchView: View {
    @State private var model = SearchModel()
    @FocusState private var searchFocused: Bool

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                TextField("搜索文件名…", text: $model.query)
                    .textFieldStyle(.plain)
                    .font(.title3)
                    .focused($searchFocused)
                Toggle("Glob", isOn: $model.isGlob).toggleStyle(.button)
                Toggle("Aa", isOn: $model.caseSensitive).toggleStyle(.button)
                    .help("大小写敏感")
            }
            .padding(12)
            Divider()

            if model.daemonDown {
                ContentUnavailableView("守护进程未运行",
                    systemImage: "bolt.slash",
                    description: Text("请先启动 mac-everything-daemon"))
            } else if model.results.isEmpty {
                ContentUnavailableView("无结果", systemImage: "doc.text.magnifyingglass")
            } else {
                List(model.results, id: \.self) { path in
                    Text(path)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .contentShape(Rectangle())
                        .onTapGesture(count: 2) { revealInFinder(path) }
                }
                .listStyle(.inset)
            }
        }
        .frame(minWidth: 640, minHeight: 420)
        .onAppear { searchFocused = true }
    }

    private func revealInFinder(_ path: String) {
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
    }
}
