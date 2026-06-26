import Foundation
import MacEverythingKit

@MainActor
func runStatusModelChecks(_ h: Harness) async {
    // 成功路径：StubClient 返回固定 StatusResponse → itemCount/reachable 正确
    do {
        let stub = StubClient(
            statusResult: StatusResponse(
                itemCount: 42,
                lastEventId: 7,
                lastModified: 1700000000
            )
        )
        let model = StatusModel(client: stub)
        await model.poll()
        h.check(model.itemCount == 42, "StatusModel.poll sets itemCount from StatusResponse")
        h.check(model.reachable == true, "StatusModel.poll sets reachable=true on success")
        h.check(model.lastModified != nil, "StatusModel.poll sets lastModified on success")
        // 验证时间戳转换（lastModified=1700000000 → Date(timeIntervalSince1970:1700000000)）
        let expected = Date(timeIntervalSince1970: 1700000000)
        h.check(model.lastModified == expected, "StatusModel.poll converts lastModified to Date correctly")
    }

    // 失败路径：statusResult=nil → status() 抛 notRunning → reachable=false
    do {
        let stub = StubClient(statusResult: nil)
        let model = StatusModel(client: stub)
        // 先设置一些初始值，确认失败后 reachable 变 false
        await model.poll()
        h.check(model.reachable == false, "StatusModel.poll sets reachable=false on error")
    }
}
