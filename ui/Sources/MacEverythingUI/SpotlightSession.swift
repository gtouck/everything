import Observation
import MacEverythingKit

/// Spotlight 浮窗的长期存活会话状态。由 `SpotlightPanel` 持有（整个进程存活），
/// 使浮窗被隐藏后再次唤起仍能恢复上次的查询词、结果与选中项。
///
/// `model` 用 `debounceMs: 0`：结果全来自本地索引、查询极快，无需防抖，逐字即查。
@MainActor @Observable
public final class SpotlightSession {
    public let model: SearchModel
    public var selected: Int = 0

    public init() {
        model = SearchModel(debounceMs: 0)
    }
}
