import Foundation
import MacEverythingKit

/// 可控查询 stub：要么抛 error，要么按 batches 回调。
final class StubClient: FileQuerying, @unchecked Sendable {
    private let error: DaemonError?
    private let batches: [[String]]

    init(error: DaemonError? = nil, batches: [[String]] = []) {
        self.error = error
        self.batches = batches
    }

    func query(_ req: SearchRequest, isCancelled: () -> Bool, onBatch: ([String]) -> Void) throws {
        if let error { throw error }
        for b in batches {
            if isCancelled() { return }
            if !b.isEmpty { onBatch(b) }
        }
    }
}
