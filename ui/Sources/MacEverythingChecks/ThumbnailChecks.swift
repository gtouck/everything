import Foundation
import MacEverythingKit

/// ThumbnailProvider 纯逻辑自检：仅校验 16:10 目标尺寸计算（不触发 QuickLook 异步生成）。
@MainActor
func runThumbnailChecks(_ h: Harness) {
    let s1 = ThumbnailProvider.targetSize(width: 160)
    h.check(s1.width == 160 && s1.height == 100, "targetSize(160) 为 16:10 → 160x100")

    let s2 = ThumbnailProvider.targetSize(width: 196)
    // 196 * 10 / 16 = 122.5 → 四舍五入 123（这里保留 .rounded() 行为）
    h.check(s2.width == 196 && s2.height == (196.0 * 10 / 16).rounded(),
            "targetSize(196) 宽 196、高按 16:10 四舍五入")

    let s3 = ThumbnailProvider.targetSize(width: 320)
    h.check(s3.height == 200, "targetSize(320) → 高 200")
}
