import Foundation
import MacEverythingKit

@MainActor
func runSearchModelChecks(_ h: Harness) async {
    // 成功查询：结果落地、daemonDown=false
    do {
        let m = SearchModel(client: StubClient(batches: [["/a", "/b"], ["/c"]]), debounceMs: 0)
        m.query = "report"
        await m.awaitCurrentSearch()
        h.check(m.results == ["/a", "/b", "/c"], "successful query populates results")
        h.check(m.daemonDown == false, "successful query clears daemonDown")
    }

    // 空查询：清空、不置 daemonDown
    do {
        let m = SearchModel(client: StubClient(batches: [["/x"]]), debounceMs: 0)
        m.query = "abc"
        await m.awaitCurrentSearch()
        h.check(m.results == ["/x"], "non-empty query has results before clearing")
        m.query = ""
        await m.awaitCurrentSearch()
        h.check(m.results.isEmpty, "empty query clears results")
        h.check(m.daemonDown == false, "empty query keeps daemonDown false")
    }

    // notRunning → daemonDown
    do {
        let m = SearchModel(client: StubClient(error: .notRunning), debounceMs: 0)
        m.query = "x"
        await m.awaitCurrentSearch()
        h.check(m.daemonDown == true, "notRunning sets daemonDown")
        h.check(m.results.isEmpty, "notRunning clears results")
    }

    // 切 Glob 会重查
    do {
        let m = SearchModel(client: StubClient(batches: [["/hit"]]), debounceMs: 0)
        m.query = "q"
        await m.awaitCurrentSearch()
        m.results = []
        m.isGlob = true
        await m.awaitCurrentSearch()
        h.check(m.results == ["/hit"], "toggling Glob retriggers search")
    }
}
