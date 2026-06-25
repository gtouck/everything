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

    // 响应解码
    let json = #"{"paths":["/a/b.txt","/c/d"],"done":true}"#.data(using: .utf8)!
    let resp = try! JSONDecoder().decode(SearchResponse.self, from: json)
    h.check(resp.paths == ["/a/b.txt", "/c/d"], "response decodes paths")
    h.check(resp.done == true, "response decodes done")

    // 取消令牌
    let t = CancellationToken()
    h.check(t.isCancelled == false, "token starts uncancelled")
    t.cancel()
    h.check(t.isCancelled == true, "token flips after cancel")
}
