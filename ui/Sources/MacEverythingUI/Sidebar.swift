import SwiftUI
import MacEverythingKit

/// 主窗口左侧栏：两个分组 LOCATIONS / KINDS。
/// 行点击分别绑定 `model.scope` / `model.kindFilter`；选中行用品牌色玻璃底高亮。
struct Sidebar: View {
    @Bindable var model: SearchModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                section("LOCATIONS") {
                    ForEach(Self.locations, id: \.scope) { loc in
                        SidebarRow(
                            label: loc.label,
                            systemImage: loc.icon,
                            selected: model.scope == loc.scope
                        ) { model.scope = loc.scope }
                    }
                }
                section("KINDS") {
                    ForEach(Self.kinds, id: \.kind) { k in
                        SidebarRow(
                            label: k.label,
                            systemImage: k.icon,
                            selected: model.kindFilter == k.kind
                        ) { model.kindFilter = k.kind }
                    }
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 14)
        }
    }

    @ViewBuilder
    private func section(_ title: String, @ViewBuilder _ rows: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
                .font(.system(size: 10, weight: .semibold))
                .foregroundStyle(.tertiary)
                .padding(.horizontal, 8)
                .padding(.bottom, 2)
            rows()
        }
    }

    // 静态表：标签 / SF Symbol / 绑定值
    static let locations: [(label: String, icon: String, scope: Scope)] = [
        ("Everywhere", "globe", .everywhere),
        ("This Mac", "macbook", .thisMac),
        ("iCloud", "icloud", .iCloud),
        ("Documents", "doc", .documents),
        ("Downloads", "arrow.down.circle", .downloads),
        ("Desktop", "menubar.dock.rectangle", .desktop),
    ]

    static let kinds: [(label: String, icon: String, kind: Kind)] = [
        ("All", "square.grid.2x2", .all),
        ("Documents", "doc.text", .documents),
        ("Images", "photo", .images),
        ("Folders", "folder", .folders),
        ("Code", "chevron.left.forwardslash.chevron.right", .code),
        ("Apps", "app", .apps),
    ]
}

/// 侧边栏单行：图标 + 标签，选中态品牌色玻璃底。
private struct SidebarRow: View {
    let label: String
    let systemImage: String
    let selected: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: systemImage)
                    .frame(width: 18)
                    .foregroundStyle(selected ? AnyShapeStyle(.tint) : AnyShapeStyle(.secondary))
                Text(label)
                    .font(.system(size: 13))
                    .foregroundStyle(selected ? .primary : .secondary)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 8)
            .frame(height: 28)
            .contentShape(Rectangle())
            .background {
                if selected {
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .fill(.tint.opacity(0.18))
                }
            }
        }
        .buttonStyle(.plain)
    }
}
