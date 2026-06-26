import SwiftUI

/// macOS 26 原生 Liquid Glass 背景。
/// 语义：regular glass material + 0.5px 白色高光描边 + continuous 圆角。
/// glassEffect(_:in:) 自 macOS 26.0 起在 SwiftUI(Core) 提供，签名见 SDK：
///   func glassEffect(_ glass: Glass = .regular, in shape: some Shape = DefaultGlassEffectShape())
struct GlassBackground: View {
    var cornerRadius: CGFloat = 22

    var body: some View {
        RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
            .fill(.clear)
            .glassEffect(.regular, in: .rect(cornerRadius: cornerRadius))
            .overlay(
                // 0.5px 白色高光描边，勾出玻璃边缘
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .strokeBorder(.white.opacity(0.14), lineWidth: 0.5)
            )
    }
}

extension Color {
    /// 从 0xRRGGBB 形式的整型构造颜色（不含 alpha，固定不透明）。
    init(hex: UInt32) {
        let r = Double((hex >> 16) & 0xFF) / 255
        let g = Double((hex >> 8) & 0xFF) / 255
        let b = Double(hex & 0xFF) / 255
        self.init(.sRGB, red: r, green: g, blue: b, opacity: 1)
    }
}
