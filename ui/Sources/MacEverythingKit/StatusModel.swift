import Foundation
import Observation

/// daemon 状态轮询模型。定期调用 status()，更新 itemCount / lastModified / reachable。
@MainActor @Observable
public final class StatusModel {
    public var itemCount: UInt64 = 0
    public var lastModified: Date?
    public var reachable: Bool = false

    private let client: any FileQuerying
    private var timer: Task<Void, Never>?

    public init(client: any FileQuerying) {
        self.client = client
    }

    /// 开始周期轮询。intervalMs 为两次 poll 之间的休眠毫秒数（默认 2000ms）。
    public func start(intervalMs: Int = 2000) {
        stop()
        timer = Task { [weak self] in
            while !Task.isCancelled {
                await self?.poll()
                try? await Task.sleep(for: .milliseconds(intervalMs))
            }
        }
    }

    /// 停止轮询。
    public func stop() {
        timer?.cancel()
        timer = nil
    }

    /// 单次轮询：成功时更新 itemCount/lastModified/reachable=true；失败时 reachable=false。
    public func poll() async {
        let client = self.client
        let result: StatusResponse? = await Task.detached { try? client.status() }.value
        if let s = result {
            itemCount = s.itemCount
            lastModified = Date(timeIntervalSince1970: TimeInterval(s.lastModified))
            reachable = true
        } else {
            reachable = false
        }
    }
}
