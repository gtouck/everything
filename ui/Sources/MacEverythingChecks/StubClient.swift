import Foundation
import MacEverythingKit

/// 可控查询 stub：要么抛 error，要么按 batches 回调。
/// statusResult 控制 status() 的返回：nil 表示抛 notRunning，否则返回给定值。
final class StubClient: FileQuerying, @unchecked Sendable {
    private let error: DaemonError?
    private let batches: [[FileItem]]
    private let statusResult: StatusResponse?

    init(error: DaemonError? = nil, batches: [[FileItem]] = [], statusResult: StatusResponse? = nil) {
        self.error = error
        self.batches = batches
        self.statusResult = statusResult
    }

    /// 便捷初始化：所有结果放一个 batch
    convenience init(items: [FileItem]) {
        self.init(batches: [items])
    }

    func query(_ req: SearchRequest, isCancelled: () -> Bool, onBatch: ([FileItem]) -> Void) throws {
        if let error { throw error }
        for b in batches {
            if isCancelled() { return }
            if !b.isEmpty { onBatch(b) }
        }
    }

    func status() throws -> StatusResponse {
        guard let s = statusResult else { throw DaemonError.notRunning }
        return s
    }
}
