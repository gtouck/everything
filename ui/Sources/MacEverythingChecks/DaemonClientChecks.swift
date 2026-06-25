import Foundation
import MacEverythingKit

@MainActor
func runDaemonClientChecks(_ h: Harness) {
    // happy-path 多批流式（末批空 + done）
    do {
        let fake = try FakeDaemon(batches: [["/a", "/b"], ["/c"], []])
        defer { fake.stop() }
        let client = DaemonClient(socketPath: fake.path)
        var got: [String] = []
        try client.query(SearchRequest(query: "x", mode: "Substr", case_sensitive: false, limit: 100),
                         isCancelled: { false }) { got.append(contentsOf: $0) }
        h.check(got == ["/a", "/b", "/c"], "streams all batches in order")
    } catch {
        h.check(false, "happy-path threw: \(error)")
    }

    // 默认 socket 路径后缀
    h.check(DaemonClient.defaultSocketPath()
        .hasSuffix("Library/Application Support/mac-everything/mac-everything.sock"),
        "defaultSocketPath has expected suffix")
}
