import Foundation
import MacEverythingKit

@MainActor
func runWireChecks(_ h: Harness) {
    // 请求编码：mode 裸字符串、case_sensitive snake_case
    let reqData = try! JSONEncoder().encode(
        SearchRequest(query: "report", mode: "Substr", case_sensitive: false, limit: 1000))
    let obj = (try! JSONSerialization.jsonObject(with: reqData)) as! [String: Any]
    h.check(obj["query"] as? String == "report", "request encodes query")
    h.check(obj["mode"] as? String == "Substr", "mode is bare string Substr")
    h.check(obj["case_sensitive"] as? Bool == false, "case_sensitive is snake_case bool")
    h.check(obj["limit"] as? Int == 1000, "limit encodes")

    let globData = try! JSONEncoder().encode(
        SearchRequest(query: "*.pdf", mode: "Glob", case_sensitive: true, limit: 50))
    let globObj = (try! JSONSerialization.jsonObject(with: globData)) as! [String: Any]
    h.check(globObj["mode"] as? String == "Glob", "mode is bare string Glob")
    h.check(globObj["case_sensitive"] as? Bool == true, "case_sensitive true encodes")

    // 取消令牌
    let t = CancellationToken()
    h.check(t.isCancelled == false, "token starts uncancelled")
    t.cancel()
    h.check(t.isCancelled == true, "token flips after cancel")

    checkFileItemDecodesSnakeCaseIsDir(h)
}

@MainActor
func checkFileItemDecodesSnakeCaseIsDir(_ h: Harness) {
    let json = """
    {"items":[{"path":"/a/b.txt","size":12,"mtime":100,"is_dir":false},
              {"path":"/a","size":0,"mtime":50,"is_dir":true}],"done":true}
    """.data(using: .utf8)!
    let resp = try! JSONDecoder().decode(SearchResponse.self, from: json)
    h.check(resp.items.count == 2, "items count")
    h.check(resp.items[0].path == "/a/b.txt", "path")
    h.check(resp.items[0].size == 12, "size")
    h.check(resp.items[0].isDir == false, "isDir false")
    h.check(resp.items[1].isDir == true, "isDir true")
    h.check(resp.done == true, "done")
}
