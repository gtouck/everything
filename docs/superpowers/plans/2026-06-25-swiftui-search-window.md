# mac-everything 最小 SwiftUI 搜索窗口 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用 Swift Package 实现一个原生 macOS 搜索窗口，作为现有 `mac-everything-daemon` 的图形客户端：边打字边搜、Glob/大小写开关、双击在 Finder 中显示。

**Architecture:** 三 target 的 Swift Package（置于仓库 `ui/` 子目录）。库 target `MacEverythingKit` 承载可单测的纯逻辑（线协议类型、socket 桥接 `DaemonClient`、ViewModel `SearchModel`）；可执行 target `MacEverythingUI` 只放 SwiftUI 视图与 `@main`。Rust 引擎与 daemon **完全不改**，Swift 侧自己实现一遍 Unix socket 帧协议。

**Tech Stack:** Swift 6（工具链 6.3+），SwiftPM，`platforms: [.macOS(.v14)]`，`Foundation` + `Observation` + `SwiftUI` + `AppKit`，XCTest。无第三方依赖。

设计规格见 `docs/superpowers/specs/2026-06-25-swiftui-search-window-design.md`。

## Global Constraints

适用于每个 task 的项目级硬约束（逐字遵守）：

- **线协议必须与 Rust `ipc` crate 完全一致**，任一处不符会静默查不出东西：
  - 帧 = `u32 大端长度前缀` + JSON 体（双向）。
  - 请求 JSON 字段：`query`（String）、`mode`（裸字符串 `"Substr"` 或 `"Glob"`）、`case_sensitive`（snake_case Bool）、`limit`（Int）。
  - 响应 JSON 字段：`paths`（[String]）、`done`（Bool）；服务端可分多批，读到 `done=true` 为止。
  - Socket 路径：`<home>/Library/Application Support/mac-everything/mac-everything.sock`，`home = FileManager.default.homeDirectoryForCurrentUser`。
- **`sockaddr_un.sun_path` 上限 104 字节**：写入前必须校验长度，超限按错误处理，不得溢出。
- **主线程绝不被 socket IO 阻塞**：所有阻塞式 socket 读写在后台执行；结果回主线程更新 `@Observable` 状态。
- **`MacEverythingKit` 不得 import SwiftUI 或 AppKit**（保持 headless 可测）。SwiftUI/AppKit 只在 `MacEverythingUI` 可执行 target。
- **YAGNI / TDD / 频繁提交**：每个 task 以独立可测的交付物结束；Kit 内逻辑先写失败测试再实现。
- 部署目标固定 `macOS 14`；Swift 工具链版本声明 `swift-tools-version: 6.0`。
- 所有自动化测试**不得依赖真实 daemon**：用进程内 `FakeDaemon` / `StubClient`。

---

## 文件结构

```
ui/
├── Package.swift
├── Sources/
│   ├── MacEverythingKit/
│   │   ├── WireTypes.swift        // SearchRequest / SearchResponse / DaemonError / FileQuerying / CancellationToken
│   │   ├── DaemonClient.swift     // socket 帧协议桥接 + query() + defaultSocketPath()
│   │   └── SearchModel.swift      // @MainActor @Observable ViewModel
│   └── MacEverythingUI/
│       ├── MacEverythingUIApp.swift
│       └── SearchView.swift
└── Tests/
    └── MacEverythingKitTests/
        ├── FakeDaemon.swift       // 进程内假 Unix socket server
        ├── StubClient.swift       // FileQuerying stub
        ├── WireTypesTests.swift
        ├── DaemonClientTests.swift
        └── SearchModelTests.swift
```

---

## Phase A — Package 与协议核心（MacEverythingKit）

### Task 1: Package 脚手架

建立可构建、可测试的三 target 空骨架。

**Files:**
- Create: `ui/Package.swift`
- Create: `ui/Sources/MacEverythingKit/Placeholder.swift`（临时占位，Task 2 删除）
- Create: `ui/Sources/MacEverythingUI/MacEverythingUIApp.swift`（临时最小 `@main`）
- Test: `ui/Tests/MacEverythingKitTests/ScaffoldTests.swift`

**Interfaces:**
- Produces: 一个名为 `MacEverythingKit` 的库 module、`MacEverythingUI` 可执行 module、`MacEverythingKitTests` 测试 target。后续 task 全部建立在此结构上。

- [ ] **Step 1: 写 Package.swift**

`ui/Package.swift`：

```swift
// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "MacEverythingUI",
    platforms: [.macOS(.v14)],
    targets: [
        .target(name: "MacEverythingKit"),
        .executableTarget(
            name: "MacEverythingUI",
            dependencies: ["MacEverythingKit"]
        ),
        .testTarget(
            name: "MacEverythingKitTests",
            dependencies: ["MacEverythingKit"]
        ),
    ]
)
```

- [ ] **Step 2: 写占位源文件**

`ui/Sources/MacEverythingKit/Placeholder.swift`：

```swift
// 临时占位，确保 MacEverythingKit module 非空可编译。Task 2 删除。
enum MacEverythingKitPlaceholder {}
```

`ui/Sources/MacEverythingUI/MacEverythingUIApp.swift`（临时最小可执行入口，Task 6 替换为真正的 App）：

```swift
import SwiftUI

@main
struct MacEverythingUIApp: App {
    var body: some Scene {
        WindowGroup { Text("mac-everything") }
    }
}
```

- [ ] **Step 3: 写脚手架测试**

`ui/Tests/MacEverythingKitTests/ScaffoldTests.swift`：

```swift
import XCTest
@testable import MacEverythingKit

final class ScaffoldTests: XCTestCase {
    func testPackageBuildsAndTestsRun() {
        XCTAssertTrue(true)
    }
}
```

- [ ] **Step 4: 构建并测试**

Run: `cd ui && swift build && swift test`
Expected: 构建成功；测试 `ScaffoldTests.testPackageBuildsAndTestsRun` PASS。

- [ ] **Step 5: 提交**

```bash
git add ui/Package.swift ui/Sources ui/Tests
git commit -m "feat(ui): scaffold MacEverythingUI swift package (kit + exe + tests)"
```

---

### Task 2: 线协议类型与 FileQuerying 抽象

定义请求/响应/错误类型、查询协议、取消令牌，并用测试钉死 JSON 线格式。

**Files:**
- Create: `ui/Sources/MacEverythingKit/WireTypes.swift`
- Delete: `ui/Sources/MacEverythingKit/Placeholder.swift`
- Test: `ui/Tests/MacEverythingKitTests/WireTypesTests.swift`

**Interfaces:**
- Produces:
  - `public struct SearchRequest: Encodable, Sendable`，成员 `query: String`、`mode: String`、`case_sensitive: Bool`、`limit: Int`，公开逐字同名 init。
  - `public struct SearchResponse: Decodable, Sendable`，成员 `paths: [String]`、`done: Bool`。
  - `public enum DaemonError: Error, Equatable, Sendable { case notRunning, io, closed }`。
  - `public protocol FileQuerying: Sendable { func query(_ req: SearchRequest, isCancelled: () -> Bool, onBatch: ([String]) -> Void) throws }`。
  - `public final class CancellationToken: @unchecked Sendable`，方法 `cancel()` 与属性 `isCancelled: Bool`（线程安全）。

- [ ] **Step 1: 写失败测试**

`ui/Tests/MacEverythingKitTests/WireTypesTests.swift`：

```swift
import XCTest
@testable import MacEverythingKit

final class WireTypesTests: XCTestCase {
    func testRequestEncodesExactWireFormat() throws {
        let req = SearchRequest(query: "report", mode: "Substr", case_sensitive: false, limit: 1000)
        let data = try JSONEncoder().encode(req)
        let obj = try JSONSerialization.jsonObject(with: data) as! [String: Any]
        XCTAssertEqual(obj["query"] as? String, "report")
        XCTAssertEqual(obj["mode"] as? String, "Substr")           // 裸字符串，非包裹
        XCTAssertEqual(obj["case_sensitive"] as? Bool, false)       // snake_case
        XCTAssertEqual(obj["limit"] as? Int, 1000)
    }

    func testGlobModeEncodesAsBareString() throws {
        let data = try JSONEncoder().encode(
            SearchRequest(query: "*.pdf", mode: "Glob", case_sensitive: true, limit: 50))
        let obj = try JSONSerialization.jsonObject(with: data) as! [String: Any]
        XCTAssertEqual(obj["mode"] as? String, "Glob")
        XCTAssertEqual(obj["case_sensitive"] as? Bool, true)
    }

    func testResponseDecodesPathsAndDone() throws {
        let json = #"{"paths":["/a/b.txt","/c/d"],"done":true}"#.data(using: .utf8)!
        let resp = try JSONDecoder().decode(SearchResponse.self, from: json)
        XCTAssertEqual(resp.paths, ["/a/b.txt", "/c/d"])
        XCTAssertTrue(resp.done)
    }

    func testCancellationTokenFlips() {
        let t = CancellationToken()
        XCTAssertFalse(t.isCancelled)
        t.cancel()
        XCTAssertTrue(t.isCancelled)
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd ui && swift test`
Expected: 编译失败（`SearchRequest` 等未定义）。

- [ ] **Step 3: 删除占位、写实现**

删除 `ui/Sources/MacEverythingKit/Placeholder.swift`。

`ui/Sources/MacEverythingKit/WireTypes.swift`：

```swift
import Foundation

/// 查询请求。字段名 / mode 取值必须与 Rust `ipc::Request` 逐字一致。
public struct SearchRequest: Encodable, Sendable {
    public let query: String
    public let mode: String          // "Substr" | "Glob"
    public let case_sensitive: Bool
    public let limit: Int

    public init(query: String, mode: String, case_sensitive: Bool, limit: Int) {
        self.query = query
        self.mode = mode
        self.case_sensitive = case_sensitive
        self.limit = limit
    }
}

/// 一批响应。服务端可分多批，读到 done=true 为止。
public struct SearchResponse: Decodable, Sendable {
    public let paths: [String]
    public let done: Bool
}

public enum DaemonError: Error, Equatable, Sendable {
    case notRunning   // connect 失败：daemon 未运行
    case io           // 其它 socket IO 错误
    case closed       // 读流中途 EOF
}

/// 查询能力抽象。DaemonClient 是生产实现；测试用 stub。
public protocol FileQuerying: Sendable {
    /// 阻塞式查询；每读到一批结果回调 onBatch；isCancelled 为 true 时尽快中止。
    func query(_ req: SearchRequest,
               isCancelled: () -> Bool,
               onBatch: ([String]) -> Void) throws
}

/// 跨线程取消信号。Task 取消不会自动停止后台阻塞 IO，故用显式令牌轮询。
public final class CancellationToken: @unchecked Sendable {
    private let lock = NSLock()
    private var cancelled = false

    public init() {}

    public func cancel() {
        lock.lock(); cancelled = true; lock.unlock()
    }

    public var isCancelled: Bool {
        lock.lock(); defer { lock.unlock() }
        return cancelled
    }
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd ui && swift test`
Expected: `WireTypesTests` 全部 PASS。

- [ ] **Step 5: 提交**

```bash
git add -A ui
git commit -m "feat(ui): wire protocol types, FileQuerying, CancellationToken with JSON contract tests"
```

---

### Task 3: DaemonClient 帧协议与流式查询（happy path）

实现 socket 桥接的正常路径，并用进程内 `FakeDaemon` 做端到端单测。

**Files:**
- Create: `ui/Sources/MacEverythingKit/DaemonClient.swift`
- Create: `ui/Tests/MacEverythingKitTests/FakeDaemon.swift`
- Test: `ui/Tests/MacEverythingKitTests/DaemonClientTests.swift`

**Interfaces:**
- Consumes: `SearchRequest`、`DaemonError`、`FileQuerying`（Task 2）。
- Produces:
  - `public final class DaemonClient: FileQuerying, Sendable`，`public init(socketPath: String)`，实现 `query(...)`，以及 `public static func defaultSocketPath() -> String`。
  - 测试辅助 `final class FakeDaemon`：`init(batches: [[String]], truncateAfterFirstFrame: Bool = false) throws`、属性 `path: String`、方法 `stop()`。bind+listen 在 init 内同步完成，accept 在后台。

- [ ] **Step 1: 写 FakeDaemon 测试辅助**

`ui/Tests/MacEverythingKitTests/FakeDaemon.swift`：

```swift
import Foundation
import XCTest

/// 进程内假 daemon：bind 一个临时 Unix socket，accept 一条连接，
/// 读掉请求帧，按 batches 回多批响应（末批 done=true）。
/// truncateAfterFirstFrame=true 时：写完第一批就关连接，用于测 EOF。
final class FakeDaemon {
    let path: String
    private let listenFd: Int32
    private let batches: [[String]]
    private let truncateAfterFirstFrame: Bool

    init(batches: [[String]], truncateAfterFirstFrame: Bool = false) throws {
        self.batches = batches
        self.truncateAfterFirstFrame = truncateAfterFirstFrame
        // 短路径，远低于 sun_path 104 上限
        self.path = "/tmp/me-test-\(UUID().uuidString).sock"
        unlink(path)

        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw DaemonError.io }
        self.listenFd = fd

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        _ = path.withCString { src in
            withUnsafeMutablePointer(to: &addr.sun_path) { dst in
                dst.withMemoryRebound(to: CChar.self, capacity: 104) { strcpy($0, src) }
            }
        }
        let size = socklen_t(MemoryLayout<sockaddr_un>.size)
        let bound = withUnsafePointer(to: &addr) { p in
            p.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, size) }
        }
        guard bound == 0 else { close(fd); throw DaemonError.io }
        guard listen(fd, 4) == 0 else { close(fd); throw DaemonError.io }

        let captured = (listenFd, batches, truncateAfterFirstFrame)
        DispatchQueue.global().async {
            FakeDaemon.serve(captured.0, captured.1, captured.2)
        }
    }

    func stop() {
        close(listenFd)
        unlink(path)
    }

    private static func serve(_ listenFd: Int32, _ batches: [[String]], _ truncate: Bool) {
        let conn = accept(listenFd, nil, nil)
        guard conn >= 0 else { return }
        defer { close(conn) }

        // 读请求帧：4 字节大端长度 + body（读掉即可，不解析）
        guard let lenData = readN(conn, 4) else { return }
        let n = lenData.withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) }.bigEndian
        _ = readN(conn, Int(n))

        for (i, paths) in batches.enumerated() {
            let done = (i == batches.count - 1)
            let body = try! JSONEncoder().encode(WireResponse(paths: paths, done: done))
            var prefix = UInt32(body.count).bigEndian
            let prefixData = withUnsafeBytes(of: &prefix) { Data($0) }
            _ = writeAll(conn, prefixData)
            _ = writeAll(conn, body)
            if truncate && i == 0 { return }   // 提前关连接：制造 EOF
        }
    }

    // 本地编码用的镜像类型（避免依赖 Kit 的内部 Encodable 细节）
    private struct WireResponse: Encodable { let paths: [String]; let done: Bool }

    private static func readN(_ fd: Int32, _ count: Int) -> Data? {
        var buf = Data(count: count)
        let ok = buf.withUnsafeMutableBytes { (raw: UnsafeMutableRawBufferPointer) -> Bool in
            var got = 0
            let base = raw.baseAddress!
            while got < count {
                let r = read(fd, base + got, count - got)
                if r > 0 { got += r; continue }
                if r == 0 { return false }
                if errno == EINTR { continue }
                return false
            }
            return true
        }
        return ok ? buf : nil
    }

    @discardableResult
    private static func writeAll(_ fd: Int32, _ data: Data) -> Bool {
        data.withUnsafeBytes { (raw: UnsafeRawBufferPointer) -> Bool in
            var sent = 0
            let base = raw.baseAddress!
            while sent < data.count {
                let w = write(fd, base + sent, data.count - sent)
                if w > 0 { sent += w; continue }
                if w < 0 && errno == EINTR { continue }
                return false
            }
            return true
        }
    }
}
```

- [ ] **Step 2: 写 happy-path 失败测试**

`ui/Tests/MacEverythingKitTests/DaemonClientTests.swift`：

```swift
import XCTest
@testable import MacEverythingKit

final class DaemonClientTests: XCTestCase {
    func testStreamsAllBatchesInOrder() throws {
        let fake = try FakeDaemon(batches: [["/a", "/b"], ["/c"], []])  // 末批空 + done
        defer { fake.stop() }

        let client = DaemonClient(socketPath: fake.path)
        var got: [String] = []
        try client.query(SearchRequest(query: "x", mode: "Substr", case_sensitive: false, limit: 100),
                         isCancelled: { false }) { got.append(contentsOf: $0) }
        XCTAssertEqual(got, ["/a", "/b", "/c"])
    }

    func testDefaultSocketPathEndsWithExpectedSuffix() {
        let p = DaemonClient.defaultSocketPath()
        XCTAssertTrue(p.hasSuffix("Library/Application Support/mac-everything/mac-everything.sock"), p)
    }
}
```

- [ ] **Step 3: 运行确认失败**

Run: `cd ui && swift test`
Expected: 编译失败（`DaemonClient` 未定义）。

- [ ] **Step 4: 写 DaemonClient 实现**

`ui/Sources/MacEverythingKit/DaemonClient.swift`：

```swift
import Foundation

public final class DaemonClient: FileQuerying, Sendable {
    public let socketPath: String

    public init(socketPath: String) {
        self.socketPath = socketPath
    }

    public func query(_ req: SearchRequest,
                      isCancelled: () -> Bool,
                      onBatch: ([String]) -> Void) throws {
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw DaemonError.io }
        defer { close(fd) }

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let pathOK: Bool = socketPath.withCString { src in
            withUnsafeMutablePointer(to: &addr.sun_path) { dst in
                dst.withMemoryRebound(to: CChar.self, capacity: 104) { buf -> Bool in
                    if strlen(src) >= 104 { return false }   // sun_path 上限校验
                    strcpy(buf, src)
                    return true
                }
            }
        }
        guard pathOK else { throw DaemonError.io }

        let size = socklen_t(MemoryLayout<sockaddr_un>.size)
        let connected = withUnsafePointer(to: &addr) { p in
            p.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(fd, $0, size) }
        }
        guard connected == 0 else { throw DaemonError.notRunning }   // 连不上 = daemon 没起

        // 发请求：u32 大端长度 + JSON 体
        let body = try JSONEncoder().encode(req)
        var prefix = UInt32(body.count).bigEndian
        let prefixData = withUnsafeBytes(of: &prefix) { Data($0) }
        try writeAll(fd, prefixData)
        try writeAll(fd, body)

        // 流式读响应直到 done=true
        while true {
            if isCancelled() { return }
            let lenData = try readExact(fd, 4)
            let n = lenData.withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) }.bigEndian
            let payload = try readExact(fd, Int(n))
            let resp = try JSONDecoder().decode(SearchResponse.self, from: payload)
            if !resp.paths.isEmpty { onBatch(resp.paths) }
            if resp.done { break }
        }
    }

    private func writeAll(_ fd: Int32, _ data: Data) throws {
        try data.withUnsafeBytes { (raw: UnsafeRawBufferPointer) in
            var sent = 0
            let base = raw.baseAddress!
            while sent < data.count {
                let w = write(fd, base + sent, data.count - sent)
                if w > 0 { sent += w; continue }
                if w < 0 && errno == EINTR { continue }
                throw DaemonError.io
            }
        }
    }

    private func readExact(_ fd: Int32, _ count: Int) throws -> Data {
        var buf = Data(count: count)
        try buf.withUnsafeMutableBytes { (raw: UnsafeMutableRawBufferPointer) in
            var got = 0
            let base = raw.baseAddress!
            while got < count {
                let r = read(fd, base + got, count - got)
                if r > 0 { got += r; continue }
                if r == 0 { throw DaemonError.closed }   // EOF：连接提前关闭
                if errno == EINTR { continue }
                throw DaemonError.io
            }
        }
        return buf
    }

    /// 默认 socket 路径，与 daemon config.rs 拼法一致。
    public static func defaultSocketPath() -> String {
        let home = FileManager.default.homeDirectoryForCurrentUser
        return home
            .appendingPathComponent("Library/Application Support/mac-everything/mac-everything.sock")
            .path
    }
}
```

- [ ] **Step 5: 运行确认通过**

Run: `cd ui && swift test`
Expected: `DaemonClientTests.testStreamsAllBatchesInOrder` 与 `testDefaultSocketPathEndsWithExpectedSuffix` PASS（连同 Task 2 测试全绿）。

- [ ] **Step 6: 提交**

```bash
git add -A ui
git commit -m "feat(ui): DaemonClient unix-socket frame bridge with FakeDaemon streaming test"
```

---

### Task 4: DaemonClient 错误与取消语义

覆盖 daemon 未运行、流中途 EOF、取消三种路径。

**Files:**
- Modify: `ui/Tests/MacEverythingKitTests/DaemonClientTests.swift`（追加测试）

**Interfaces:**
- Consumes: `DaemonClient`、`FakeDaemon`、`DaemonError`、`CancellationToken`（已具备，无新增生产代码——本 task 验证 Task 3 实现已满足这些语义；若测试暴露缺陷则回到 `DaemonClient.swift` 修正）。

- [ ] **Step 1: 追加三个测试**

在 `DaemonClientTests` 类中追加：

```swift
    func testNotRunningWhenSocketMissing() {
        let client = DaemonClient(socketPath: "/tmp/me-test-nonexistent-\(UUID().uuidString).sock")
        XCTAssertThrowsError(try client.query(
            SearchRequest(query: "x", mode: "Substr", case_sensitive: false, limit: 10),
            isCancelled: { false }) { _ in }
        ) { error in
            XCTAssertEqual(error as? DaemonError, .notRunning)
        }
    }

    func testClosedWhenStreamTruncated() throws {
        // server 写完第一批就关连接；客户端读下一帧时遇 EOF
        let fake = try FakeDaemon(batches: [["/a"], ["/b"]], truncateAfterFirstFrame: true)
        defer { fake.stop() }
        let client = DaemonClient(socketPath: fake.path)
        XCTAssertThrowsError(try client.query(
            SearchRequest(query: "x", mode: "Substr", case_sensitive: false, limit: 10),
            isCancelled: { false }) { _ in }
        ) { error in
            XCTAssertEqual(error as? DaemonError, .closed)
        }
    }

    func testStopsWhenCancelledBeforeRead() throws {
        let fake = try FakeDaemon(batches: [["/a"], ["/b"], []])
        defer { fake.stop() }
        let client = DaemonClient(socketPath: fake.path)
        var got: [String] = []
        // isCancelled 一开始就为 true：循环顶部即返回，不读取任何批次
        try client.query(
            SearchRequest(query: "x", mode: "Substr", case_sensitive: false, limit: 10),
            isCancelled: { true }) { got.append(contentsOf: $0) }
        XCTAssertTrue(got.isEmpty)
    }
```

- [ ] **Step 2: 运行测试**

Run: `cd ui && swift test`
Expected: 三个新测试 PASS。若 `testClosedWhenStreamTruncated` 暴露未按 `.closed` 处理的缺陷，回到 `DaemonClient.readExact` 修正后再跑。

- [ ] **Step 3: 提交**

```bash
git add -A ui
git commit -m "test(ui): cover DaemonClient notRunning / closed / cancelled paths"
```

---

## Phase B — UI 层

### Task 5: SearchModel（防抖 + 取消 + 状态映射）

ViewModel：把 UI 输入防抖、取消被取代查询、后台执行、状态映射，且可用 stub 单测。

**Files:**
- Create: `ui/Sources/MacEverythingKit/SearchModel.swift`
- Create: `ui/Tests/MacEverythingKitTests/StubClient.swift`
- Test: `ui/Tests/MacEverythingKitTests/SearchModelTests.swift`

**Interfaces:**
- Consumes: `FileQuerying`、`SearchRequest`、`DaemonError`、`CancellationToken`（Task 2）。
- Produces:
  - `@MainActor @Observable public final class SearchModel`，公开属性 `query: String`、`isGlob: Bool`、`caseSensitive: Bool`、`results: [String]`、`daemonDown: Bool`。
  - `public init(client: any FileQuerying = DaemonClient(socketPath: DaemonClient.defaultSocketPath()), debounceMs: Int = 150)`。
  - 内部 `func awaitCurrentSearch() async`（供测试等待在途查询完成）。
  - 改 `query` / `isGlob` / `caseSensitive` 触发 `scheduleSearch()`。

- [ ] **Step 1: 写 StubClient**

`ui/Tests/MacEverythingKitTests/StubClient.swift`：

```swift
import Foundation
@testable import MacEverythingKit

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
```

- [ ] **Step 2: 写失败测试**

`ui/Tests/MacEverythingKitTests/SearchModelTests.swift`：

```swift
import XCTest
@testable import MacEverythingKit

@MainActor
final class SearchModelTests: XCTestCase {
    func testEmptyQueryClearsResults() async {
        let model = SearchModel(client: StubClient(batches: [["/x"]]), debounceMs: 0)
        model.query = "abc"
        await model.awaitCurrentSearch()
        XCTAssertEqual(model.results, ["/x"])

        model.query = ""
        await model.awaitCurrentSearch()
        XCTAssertEqual(model.results, [])
        XCTAssertFalse(model.daemonDown)
    }

    func testSuccessfulQueryPopulatesResults() async {
        let model = SearchModel(client: StubClient(batches: [["/a", "/b"], ["/c"]]), debounceMs: 0)
        model.query = "report"
        await model.awaitCurrentSearch()
        XCTAssertEqual(model.results, ["/a", "/b", "/c"])
        XCTAssertFalse(model.daemonDown)
    }

    func testNotRunningSetsDaemonDown() async {
        let model = SearchModel(client: StubClient(error: .notRunning), debounceMs: 0)
        model.query = "x"
        await model.awaitCurrentSearch()
        XCTAssertTrue(model.daemonDown)
        XCTAssertEqual(model.results, [])
    }

    func testGlobAndCaseTogglesRetrigger() async {
        let model = SearchModel(client: StubClient(batches: [["/hit"]]), debounceMs: 0)
        model.query = "q"
        await model.awaitCurrentSearch()
        model.results = []            // 清掉，验证切换会重查
        model.isGlob = true
        await model.awaitCurrentSearch()
        XCTAssertEqual(model.results, ["/hit"])
    }
}
```

- [ ] **Step 3: 运行确认失败**

Run: `cd ui && swift test`
Expected: 编译失败（`SearchModel` 未定义）。

- [ ] **Step 4: 写 SearchModel 实现**

`ui/Sources/MacEverythingKit/SearchModel.swift`：

```swift
import Foundation
import Observation

@MainActor
@Observable
public final class SearchModel {
    public var query: String = "" { didSet { scheduleSearch() } }
    public var isGlob: Bool = false { didSet { scheduleSearch() } }
    public var caseSensitive: Bool = false { didSet { scheduleSearch() } }
    public var results: [String] = []
    public var daemonDown: Bool = false

    private let client: any FileQuerying
    private let debounceMs: Int
    private let limit = 1000
    private var task: Task<Void, Never>?
    private var currentToken: CancellationToken?

    public init(client: any FileQuerying = DaemonClient(socketPath: DaemonClient.defaultSocketPath()),
                debounceMs: Int = 150) {
        self.client = client
        self.debounceMs = debounceMs
    }

    /// 供测试等待在途查询完成。
    func awaitCurrentSearch() async {
        await task?.value
    }

    private func scheduleSearch() {
        task?.cancel()
        currentToken?.cancel()          // 取消上一次后台查询，避免旧结果覆盖新结果
        let token = CancellationToken()
        currentToken = token
        let q = query, glob = isGlob, cs = caseSensitive
        let debounce = debounceMs
        task = Task { [weak self] in
            if debounce > 0 {
                try? await Task.sleep(for: .milliseconds(debounce))
            }
            if Task.isCancelled { return }
            await self?.runSearch(q, glob, cs, token)
        }
    }

    private func runSearch(_ q: String, _ glob: Bool, _ cs: Bool, _ token: CancellationToken) async {
        if q.isEmpty {
            results = []
            daemonDown = false
            return
        }
        let req = SearchRequest(query: q,
                                mode: glob ? "Glob" : "Substr",
                                case_sensitive: cs,
                                limit: limit)
        let client = self.client
        // 阻塞式 socket IO 放后台，绝不阻塞主线程
        let outcome: Result<[String], DaemonError> = await Task.detached(priority: .userInitiated) {
            var acc: [String] = []
            do {
                try client.query(req, isCancelled: { token.isCancelled }) { acc.append(contentsOf: $0) }
                return .success(acc)
            } catch let e as DaemonError {
                return .failure(e)
            } catch {
                return .failure(.io)
            }
        }.value

        if token.isCancelled { return }   // 已被更新的查询取代，丢弃结果
        switch outcome {
        case .success(let paths):
            results = paths
            daemonDown = false
        case .failure(let e):
            results = []
            daemonDown = (e == .notRunning)
        }
    }
}
```

- [ ] **Step 5: 运行确认通过**

Run: `cd ui && swift test`
Expected: `SearchModelTests` 四个测试 PASS（全套测试全绿）。

- [ ] **Step 6: 提交**

```bash
git add -A ui
git commit -m "feat(ui): SearchModel viewmodel with debounce, cancellation, stub-driven tests"
```

---

### Task 6: SwiftUI 视图与 App 入口

把可执行 target 换成真正的搜索窗口。GUI 不单测，以构建通过 + 手动联调验收。

**Files:**
- Create: `ui/Sources/MacEverythingUI/SearchView.swift`
- Modify: `ui/Sources/MacEverythingUI/MacEverythingUIApp.swift`（替换 Task 1 的占位）

**Interfaces:**
- Consumes: `SearchModel`（来自 `MacEverythingKit`）。
- Produces: `struct SearchView: View`、`@main struct MacEverythingUIApp: App`。

- [ ] **Step 1: 写 SearchView**

`ui/Sources/MacEverythingUI/SearchView.swift`：

```swift
import SwiftUI
import AppKit
import MacEverythingKit

struct SearchView: View {
    @State private var model = SearchModel()

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                TextField("搜索文件名…", text: $model.query)
                    .textFieldStyle(.plain)
                    .font(.title3)
                Toggle("Glob", isOn: $model.isGlob).toggleStyle(.button)
                Toggle("Aa", isOn: $model.caseSensitive).toggleStyle(.button)
                    .help("大小写敏感")
            }
            .padding(12)
            Divider()

            if model.daemonDown {
                ContentUnavailableView("守护进程未运行",
                    systemImage: "bolt.slash",
                    description: Text("请先启动 mac-everything-daemon"))
            } else if model.results.isEmpty {
                ContentUnavailableView("无结果", systemImage: "doc.text.magnifyingglass")
            } else {
                List(model.results, id: \.self) { path in
                    Text(path)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .contentShape(Rectangle())
                        .onTapGesture(count: 2) { revealInFinder(path) }
                }
                .listStyle(.inset)
            }
        }
        .frame(minWidth: 640, minHeight: 420)
    }

    private func revealInFinder(_ path: String) {
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
    }
}
```

- [ ] **Step 2: 替换 App 入口**

`ui/Sources/MacEverythingUI/MacEverythingUIApp.swift`（整文件替换）：

```swift
import SwiftUI

@main
struct MacEverythingUIApp: App {
    var body: some Scene {
        WindowGroup {
            SearchView()
        }
        .defaultSize(width: 720, height: 480)
    }
}
```

- [ ] **Step 3: 构建可执行 target**

Run: `cd ui && swift build`
Expected: 构建成功，产出可执行文件 `MacEverythingUI`（`.build/debug/MacEverythingUI`）。

- [ ] **Step 4: 回归测试**

Run: `cd ui && swift test`
Expected: 全套 Kit 测试仍全绿（视图改动不影响 Kit）。

- [ ] **Step 5: 提交**

```bash
git add -A ui
git commit -m "feat(ui): SwiftUI SearchView and app entry point"
```

---

## Phase C — 联调与文档

### Task 7: 端到端验证与文档

确认整体可构建可测，记录运行方式，并把 GUI 客户端写进 README。

**Files:**
- Modify: `README.md`（新增「图形客户端」一节）
- Create: `ui/README.md`（如何 build/test/run 该 package）

**Interfaces:**
- Consumes: 全部前述 target。

- [ ] **Step 1: 全量构建 + 测试**

Run: `cd ui && swift build && swift test`
Expected: 构建成功；所有测试 PASS。记录测试数量与结果。

- [ ] **Step 2: 写 ui/README.md**

`ui/README.md`：

````markdown
# MacEverythingUI

mac-everything 的原生 macOS 图形客户端（SwiftUI），作为 `mac-everything-daemon` 的 Unix socket 客户端。

## 构建 / 测试 / 运行

```bash
cd ui
swift build            # 构建
swift test             # 运行单元测试（用进程内 FakeDaemon / StubClient，无需真实 daemon）
swift run MacEverythingUI   # 启动搜索窗口（需 daemon 已在跑）
```

## 运行前提

先在另一个终端启动守护进程：

```bash
mac-everything-daemon
```

（首次需授予「完全磁盘访问权限」，见仓库根 `README.md`。）

## 用法

- 在搜索框输入文件名片段即出结果。
- `Glob` 开关：用 `*` / `?` 通配；`Aa` 开关：大小写敏感。
- 双击某条结果可在 Finder 中定位该文件。
- daemon 未运行时窗口提示「守护进程未运行」；启动 daemon 后再改查询即恢复，无需重启 app。

## 说明

- 工程形态为 Swift Package（非 Xcode 工程），便于命令行构建与测试。
- 线协议与 Rust `ipc` crate 严格一致，见 `docs/superpowers/specs/2026-06-25-swiftui-search-window-design.md`。
- 本期未做 `.app` 打包 / 签名 / 公证；`swift run` 直接启动即可自用。
````

- [ ] **Step 3: 给根 README 加「图形客户端」一节**

在 `README.md` 的「## 命令」一节之后、「## 配置文件」之前插入：

```markdown
---

## 图形客户端（可选）

除 CLI 外，仓库 `ui/` 下提供一个最小的原生 macOS 搜索窗口（SwiftUI），作为 daemon 的另一个客户端。

```bash
cd ui
swift run MacEverythingUI   # 需 mac-everything-daemon 已在运行
```

边打字边搜、`Glob`/`Aa` 开关、双击在 Finder 中显示。详见 `ui/README.md`。
```

- [ ] **Step 4: 提交**

```bash
git add README.md ui/README.md
git commit -m "docs(ui): document GUI client build/run and link from root README"
```

---

## 验收标准（整体）

- `cd ui && swift build` 成功；`cd ui && swift test` 全绿（Kit 协议/客户端/ViewModel 测试，均不依赖真实 daemon）。
- 线协议与 Rust `ipc` 完全一致（WireTypes 测试守住）。
- `swift run MacEverythingUI` 在 daemon 运行时弹出窗口，边打字边搜，Glob/大小写正确，双击在 Finder 定位。
- daemon 未运行有清晰提示，恢复后无需重启。
- 主线程不被 socket IO 阻塞（查询都在 `Task.detached` 后台执行）。

## 风险 / 注意

- **协议漂移**：JSON 字段名 / `mode` 取值 / 字节序必须与 Rust `ipc` 严格一致；WireTypes 测试是第一道防线。
- **SwiftUI 可执行 target 窗口激活**：从裸 SPM 可执行文件 `swift run` 启动，个别 macOS 版本窗口可能不自动抢焦点，手动点一下即可；正式分发再做 `.app` bundling（非目标）。
- **FakeDaemon 临时 socket 路径**：用 `/tmp/me-test-<uuid>.sock`，远低于 `sun_path` 104 上限；测试结束 `stop()` 清理。

## 后续迭代方向（不在本计划内）

图标/大小/时间列（透传 `Entry` 已有字段）→ 点列排序 → 引擎侧正则/路径/大小过滤 → 全局热键浮窗 → 由 app 监管 daemon（`SMAppService`）→ 签名公证 + `.app` 分发。
