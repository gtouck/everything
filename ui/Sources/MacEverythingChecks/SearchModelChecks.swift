import Foundation
import MacEverythingKit

private func fi(_ path: String, size: UInt64 = 0, mtime: Int64 = 0) -> FileItem {
    FileItem(path: path, size: size, mtime: mtime, isDir: false)
}

@MainActor
func runSearchModelChecks(_ h: Harness) async {
    // 成功查询：结果落地、daemonDown=false
    do {
        let m = SearchModel(
            client: StubClient(batches: [[fi("/a"), fi("/b")], [fi("/c")]]),
            debounceMs: 0)
        m.query = "report"
        await m.awaitCurrentSearch()
        h.check(m.results.map(\.path) == ["/a", "/b", "/c"], "successful query populates results")
        h.check(m.daemonDown == false, "successful query clears daemonDown")
    }

    // 空查询：清空、不置 daemonDown
    do {
        let m = SearchModel(client: StubClient(batches: [[fi("/x")]]), debounceMs: 0)
        m.query = "abc"
        await m.awaitCurrentSearch()
        h.check(m.results.map(\.path) == ["/x"], "non-empty query has results before clearing")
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
        let m = SearchModel(client: StubClient(batches: [[fi("/hit")]]), debounceMs: 0)
        m.query = "q"
        await m.awaitCurrentSearch()
        m.results = []
        m.isGlob = true
        await m.awaitCurrentSearch()
        h.check(m.results.map(\.path) == ["/hit"], "toggling Glob retriggers search")
    }

    // filteredResults 组合 scope+kind+sort
    await checkFilteredResultsAppliesScopeKindSort(h)
}

@MainActor
private func checkFilteredResultsAppliesScopeKindSort(_ h: Harness) async {
    let stub = StubClient(items: [
        fi("/Users/me/Documents/b.txt", size: 1, mtime: 10),
        fi("/Users/me/Documents/a.png", size: 2, mtime: 20),
        fi("/Users/me/Downloads/c.txt", size: 3, mtime: 30),
    ])
    let m = SearchModel(client: stub, debounceMs: 0, home: "/Users/me")
    m.query = "x"; await m.awaitCurrentSearch()
    m.scope = .documents; m.kindFilter = .documents; m.sortOrder = .name
    // scope=.documents → 仅 /Users/me/Documents/* (b.txt, a.png)
    // kindFilter=.documents → txt 归 documents，png 归 images → 仅 b.txt
    // sortOrder=.name → 单项无歧义，仍为 [b.txt]
    h.check(m.filteredResults.map(\.path) == ["/Users/me/Documents/b.txt"], "scope+kind+sort")
}
