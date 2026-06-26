import Foundation
import MacEverythingKit

@MainActor
func runDaemonClientChecks(_ h: Harness) {
    // happy-path 多批流式（末批空 + done）
    do {
        let fake = try FakeDaemon(batches: [["/a", "/b"], ["/c"], []])
        defer { fake.stop() }
        let client = DaemonClient(socketPath: fake.path)
        var got: [FileItem] = []
        try client.query(SearchRequest(query: "x", mode: "Substr", case_sensitive: false, limit: 100),
                         isCancelled: { false }) { got.append(contentsOf: $0) }
        h.check(got.map(\.path) == ["/a", "/b", "/c"], "streams all batches in order")
    } catch {
        h.check(false, "happy-path threw: \(error)")
    }

    // 默认 socket 路径后缀
    h.check(DaemonClient.defaultSocketPath()
        .hasSuffix("Library/Application Support/mac-everything/mac-everything.sock"),
        "defaultSocketPath has expected suffix")

    // notRunning：连不存在的 socket
    do {
        let client = DaemonClient(socketPath: "/tmp/me-test-missing-\(UUID().uuidString).sock")
        try client.query(SearchRequest(query: "x", mode: "Substr", case_sensitive: false, limit: 10),
                         isCancelled: { false }) { _ in }
        h.check(false, "missing socket should throw")
    } catch {
        h.check((error as? DaemonError) == .notRunning, "missing socket -> notRunning")
    }

    // closed：server 写一半就关
    do {
        let fake = try FakeDaemon(batches: [["/a"], ["/b"]], truncateAfterFirstFrame: true)
        defer { fake.stop() }
        let client = DaemonClient(socketPath: fake.path)
        try client.query(SearchRequest(query: "x", mode: "Substr", case_sensitive: false, limit: 10),
                         isCancelled: { false }) { _ in }
        h.check(false, "truncated stream should throw")
    } catch {
        h.check((error as? DaemonError) == .closed, "truncated stream -> closed")
    }

    // 取消：isCancelled 一开始就 true → 不读任何批
    do {
        let fake = try FakeDaemon(batches: [["/a"], ["/b"], []])
        defer { fake.stop() }
        let client = DaemonClient(socketPath: fake.path)
        var got: [FileItem] = []
        try client.query(SearchRequest(query: "x", mode: "Substr", case_sensitive: false, limit: 10),
                         isCancelled: { true }) { got.append(contentsOf: $0) }
        h.check(got.isEmpty, "cancelled before read -> no batches")
    } catch {
        h.check(false, "cancel path threw: \(error)")
    }
}
