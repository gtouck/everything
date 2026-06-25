# mac-everything 最小 SwiftUI 搜索窗口 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用 Swift Package 实现一个原生 macOS 搜索窗口，作为现有 `mac-everything-daemon` 的图形客户端：边打字边搜、Glob/大小写开关、双击在 Finder 中显示。

**Architecture:** 三 target 的 Swift Package（置于仓库 `ui/` 子目录）。库 target `MacEverythingKit` 承载可自检的纯逻辑（线协议类型、socket 桥接 `DaemonClient`、ViewModel `SearchModel`）；可执行 target `MacEverythingUI` 只放 SwiftUI 视图与 `@main`；可执行 target `MacEverythingChecks` 跑断言式自检。Rust 引擎与 daemon **完全不改**，Swift 侧自己实现一遍 Unix socket 帧协议。

**Tech Stack:** Swift 6（工具链 6.3+），SwiftPM，`platforms: [.macOS(.v14)]`，`Foundation` + `Observation` + `SwiftUI` + `AppKit`。无第三方依赖。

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
- **`MacEverythingKit` 不得 import SwiftUI 或 AppKit**（保持 headless 可检）。SwiftUI/AppKit 只在 `MacEverythingUI`。
- **测试用 `MacEverythingChecks` 可执行 target**（断言式，`swift run MacEverythingChecks`，失败 `exit(1)`），不用 XCTest/Testing（本机仅 Command Line Tools）。`MacEverythingChecks` 以普通 `import MacEverythingKit` 访问，故被检 API 必须 `public`。
- **不依赖真实 daemon**：自检用进程内 `FakeDaemon` / `StubClient`。
- YAGNI / 频繁提交：每个 task 以独立可检的交付物结束并提交。
- `swift-tools-version: 6.0`；部署目标固定 `macOS 14`。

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
│   ├── MacEverythingUI/
│   │   ├── MacEverythingUIApp.swift
│   │   └── SearchView.swift
│   └── MacEverythingChecks/
│       ├── Harness.swift          // CheckRunner
│       ├── FakeDaemon.swift       // 进程内假 Unix socket server
│       ├── StubClient.swift       // FileQuerying stub
│       └── main.swift             // 依次跑各组 check，汇总后 exit
└── (README.md 于 Task 7 加)
```

---

## Phase A — Package 与协议核心

### Task 1: Package 脚手架 + 自检骨架

建立可构建、可跑自检的三 target 骨架。

**Files:**
- Create: `ui/Package.swift`
- Create: `ui/Sources/MacEverythingKit/Placeholder.swift`（临时占位，Task 2 删除）
- Create: `ui/Sources/MacEverythingUI/MacEverythingUIApp.swift`（临时最小 `@main`，Task 6 替换）
- Create: `ui/Sources/MacEverythingChecks/Harness.swift`
- Create: `ui/Sources/MacEverythingChecks/main.swift`

**Interfaces:**
- Produces: 库 module `MacEverythingKit`、可执行 `MacEverythingUI`、可执行 `MacEverythingChecks`；`MacEverythingChecks` 内 `@MainActor final class Harness`，方法 `check(_ cond: Bool, _ msg: String)`、属性 `failures: Int`、`finish() -> Never`（按失败数 exit）。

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
        .executableTarget(
            name: "MacEverythingChecks",
            dependencies: ["MacEverythingKit"]
        ),
    ]
)
```

- [ ] **Step 2: 写占位与最小入口**

`ui/Sources/MacEverythingKit/Placeholder.swift`：

```swift
// 临时占位，确保 MacEverythingKit module 非空可编译。Task 2 删除。
enum MacEverythingKitPlaceholder {}
```

`ui/Sources/MacEverythingUI/MacEverythingUIApp.swift`（临时，Task 6 替换）：

```swift
import SwiftUI

@main
struct MacEverythingUIApp: App {
    var body: some Scene {
        WindowGroup { Text("mac-everything") }
    }
}
```

- [ ] **Step 3: 写自检 Harness**

`ui/Sources/MacEverythingChecks/Harness.swift`：

```swift
import Foundation

@MainActor
final class Harness {
    private(set) var failures = 0
    private var total = 0

    func check(_ cond: Bool, _ msg: String) {
        total += 1
        if cond {
            print("ok   - \(msg)")
        } else {
            print("FAIL - \(msg)")
            failures += 1
        }
    }

    func finish() -> Never {
        print("---")
        if failures > 0 {
            print("\(failures)/\(total) FAILED")
            exit(1)
        }
        print("ALL PASS (\(total) checks)")
        exit(0)
    }
}
```

- [ ] **Step 4: 写 main.swift（暂只汇总）**

`ui/Sources/MacEverythingChecks/main.swift`：

```swift
import Foundation
import MacEverythingKit

let h = Harness()

// 各组 check 在后续 task 接入这里。

h.finish()
```

- [ ] **Step 5: 构建并跑自检**

Run: `cd ui && swift build && swift run MacEverythingChecks`
Expected: 构建成功；输出 `ALL PASS (0 checks)`，退出码 0。

- [ ] **Step 6: 提交**

```bash
git add ui/Package.swift ui/Sources
git commit -m "feat(ui): scaffold MacEverythingUI swift package (kit + exe + checks)"
```

---

### Task 2: 线协议类型与 FileQuerying 抽象

定义请求/响应/错误/查询协议/取消令牌，并用自检钉死 JSON 线格式。

**Files:**
- Create: `ui/Sources/MacEverythingKit/WireTypes.swift`
- Delete: `ui/Sources/MacEverythingKit/Placeholder.swift`
- Create: `ui/Sources/MacEverythingChecks/WireChecks.swift`
- Modify: `ui/Sources/MacEverythingChecks/main.swift`

**Interfaces:**
- Produces（全部 `public`）：
  - `struct SearchRequest: Encodable, Sendable`，成员 `query: String`、`mode: String`、`case_sensitive: Bool`、`limit: Int`，逐字同名 `init`。
  - `struct SearchResponse: Decodable, Sendable`，成员 `paths: [String]`、`done: Bool`。
  - `enum DaemonError: Error, Equatable, Sendable { case notRunning, io, closed }`。
  - `protocol FileQuerying: Sendable { func query(_ req: SearchRequest, isCancelled: () -> Bool, onBatch: ([String]) -> Void) throws }`。
  - `final class CancellationToken: @unchecked Sendable`，`cancel()`、`isCancelled: Bool`（锁保护）。

- [ ] **Step 1: 写实现（删占位）**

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

/// 查询能力抽象。DaemonClient 是生产实现；自检用 stub。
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

- [ ] **Step 2: 写 wire 自检**

`ui/Sources/MacEverythingChecks/WireChecks.swift`：

```swift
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
```

- [ ] **Step 3: 接入 main.swift**

把 `ui/Sources/MacEverythingChecks/main.swift` 改为：

```swift
import Foundation
import MacEverythingKit

let h = Harness()

runWireChecks(h)

h.finish()
```

- [ ] **Step 4: 跑自检**

Run: `cd ui && swift run MacEverythingChecks`
Expected: 全部 `ok`，结尾 `ALL PASS`，退出码 0。

- [ ] **Step 5: 提交**

```bash
git add -A ui
git commit -m "feat(ui): wire protocol types, FileQuerying, CancellationToken with JSON contract checks"
```

---

### Task 3: DaemonClient 帧协议与流式查询（happy path）

实现 socket 桥接正常路径，用进程内 `FakeDaemon` 端到端自检。

**Files:**
- Create: `ui/Sources/MacEverythingKit/DaemonClient.swift`
- Create: `ui/Sources/MacEverythingChecks/FakeDaemon.swift`
- Create: `ui/Sources/MacEverythingChecks/DaemonClientChecks.swift`
- Modify: `ui/Sources/MacEverythingChecks/main.swift`

**Interfaces:**
- Consumes: `SearchRequest`、`DaemonError`、`FileQuerying`（Task 2）。
- Produces:
  - `public final class DaemonClient: FileQuerying, Sendable`，`public init(socketPath: String)`，实现 `query(...)`，`public static func defaultSocketPath() -> String`。
  - 自检辅助 `final class FakeDaemon`：`init(batches: [[String]], truncateAfterFirstFrame: Bool = false) throws`、`let path: String`、`func stop()`。bind+listen 在 init 内同步完成，accept 在后台线程。

- [ ] **Step 1: 写 DaemonClient 实现**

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

- [ ] **Step 2: 写 FakeDaemon**

`ui/Sources/MacEverythingChecks/FakeDaemon.swift`：

```swift
import Foundation
import MacEverythingKit

/// 进程内假 daemon：bind 一个临时 Unix socket，accept 一条连接，读掉请求帧，
/// 按 batches 回多批响应（末批 done=true）。
/// truncateAfterFirstFrame=true 时写完第一批就关连接，用于测 EOF。
final class FakeDaemon {
    let path: String
    private let listenFd: Int32
    private let batches: [[String]]
    private let truncate: Bool

    init(batches: [[String]], truncateAfterFirstFrame: Bool = false) throws {
        self.batches = batches
        self.truncate = truncateAfterFirstFrame
        self.path = "/tmp/me-test-\(UUID().uuidString).sock"   // 短路径，远低于 104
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

        let cfd = fd, cbatches = batches, ctrunc = truncate
        DispatchQueue.global().async { FakeDaemon.serve(cfd, cbatches, ctrunc) }
    }

    func stop() {
        close(listenFd)
        unlink(path)
    }

    private struct WireResponse: Encodable { let paths: [String]; let done: Bool }

    private static func serve(_ listenFd: Int32, _ batches: [[String]], _ truncate: Bool) {
        let conn = accept(listenFd, nil, nil)
        guard conn >= 0 else { return }
        defer { close(conn) }

        // 读请求帧：4 字节大端长度 + body（读掉即可）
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
            if truncate && i == 0 { return }   // 提前关连接，制造 EOF
        }
    }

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

- [ ] **Step 3: 写 happy-path 自检**

`ui/Sources/MacEverythingChecks/DaemonClientChecks.swift`：

```swift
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
```

- [ ] **Step 4: 接入 main.swift**

在 `h.finish()` 前插入：

```swift
runDaemonClientChecks(h)
```

（main.swift 变为：`runWireChecks(h)` → `runDaemonClientChecks(h)` → `h.finish()`。）

- [ ] **Step 5: 构建并跑自检**

Run: `cd ui && swift build && swift run MacEverythingChecks`
Expected: 新增 `streams all batches in order`、`defaultSocketPath has expected suffix` 为 `ok`；`ALL PASS`。

- [ ] **Step 6: 提交**

```bash
git add -A ui
git commit -m "feat(ui): DaemonClient unix-socket frame bridge with FakeDaemon streaming check"
```

---

### Task 4: DaemonClient 错误与取消语义

覆盖 daemon 未运行、流中途 EOF、取消三种路径。

**Files:**
- Modify: `ui/Sources/MacEverythingChecks/DaemonClientChecks.swift`（追加 check）

**Interfaces:**
- Consumes: `DaemonClient`、`FakeDaemon`、`DaemonError`（已具备）。本 task 不应新增生产代码；若 check 暴露缺陷再回 `DaemonClient.swift` 修。

- [ ] **Step 1: 追加三组 check**

在 `runDaemonClientChecks` 末尾追加：

```swift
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
        var got: [String] = []
        try client.query(SearchRequest(query: "x", mode: "Substr", case_sensitive: false, limit: 10),
                         isCancelled: { true }) { got.append(contentsOf: $0) }
        h.check(got.isEmpty, "cancelled before read -> no batches")
    } catch {
        h.check(false, "cancel path threw: \(error)")
    }
```

- [ ] **Step 2: 跑自检**

Run: `cd ui && swift run MacEverythingChecks`
Expected: `missing socket -> notRunning`、`truncated stream -> closed`、`cancelled before read -> no batches` 均 `ok`。

- [ ] **Step 3: 提交**

```bash
git add -A ui
git commit -m "test(ui): cover DaemonClient notRunning / closed / cancelled paths"
```

---

## Phase B — UI 层

### Task 5: SearchModel（防抖 + 取消 + 状态映射）

ViewModel：把 UI 输入防抖、取消被取代查询、后台执行、状态映射，且可用 stub 自检。

**Files:**
- Create: `ui/Sources/MacEverythingKit/SearchModel.swift`
- Create: `ui/Sources/MacEverythingChecks/StubClient.swift`
- Create: `ui/Sources/MacEverythingChecks/SearchModelChecks.swift`
- Modify: `ui/Sources/MacEverythingChecks/main.swift`

**Interfaces:**
- Consumes: `FileQuerying`、`SearchRequest`、`DaemonError`、`CancellationToken`（Task 2）。
- Produces:
  - `@MainActor @Observable public final class SearchModel`，公开 `query: String`、`isGlob: Bool`、`caseSensitive: Bool`、`results: [String]`、`daemonDown: Bool`。
  - `public init(client: any FileQuerying = DaemonClient(socketPath: DaemonClient.defaultSocketPath()), debounceMs: Int = 150)`。
  - `public func awaitCurrentSearch() async`（等待在途查询完成，供自检/视图用）。
  - 改 `query`/`isGlob`/`caseSensitive` 触发查询。

- [ ] **Step 1: 写 SearchModel 实现**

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

    /// 等待当前在途查询完成（自检与视图均可用）。
    public func awaitCurrentSearch() async {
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

- [ ] **Step 2: 写 StubClient**

`ui/Sources/MacEverythingChecks/StubClient.swift`：

```swift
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
```

- [ ] **Step 3: 写 SearchModel 自检**

`ui/Sources/MacEverythingChecks/SearchModelChecks.swift`：

```swift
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
```

- [ ] **Step 4: 接入 main.swift**

把 main.swift 改为（注意 `runSearchModelChecks` 是 async）：

```swift
import Foundation
import MacEverythingKit

let h = Harness()

runWireChecks(h)
runDaemonClientChecks(h)
await runSearchModelChecks(h)

h.finish()
```

- [ ] **Step 5: 构建并跑自检**

Run: `cd ui && swift build && swift run MacEverythingChecks`
Expected: SearchModel 各 check 为 `ok`；`ALL PASS`。

- [ ] **Step 6: 提交**

```bash
git add -A ui
git commit -m "feat(ui): SearchModel viewmodel with debounce, cancellation, stub-driven checks"
```

---

### Task 6: SwiftUI 视图与 App 入口

把可执行 target 换成真正的搜索窗口。GUI 不自检，以构建通过 + 手动联调验收。

**Files:**
- Create: `ui/Sources/MacEverythingUI/SearchView.swift`
- Modify: `ui/Sources/MacEverythingUI/MacEverythingUIApp.swift`（替换 Task 1 占位）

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

- [ ] **Step 3: 构建**

Run: `cd ui && swift build`
Expected: 构建成功，产出 `.build/debug/MacEverythingUI`。

- [ ] **Step 4: 回归自检**

Run: `cd ui && swift run MacEverythingChecks`
Expected: 仍 `ALL PASS`（视图改动不影响 Kit/Checks）。

- [ ] **Step 5: 提交**

```bash
git add -A ui
git commit -m "feat(ui): SwiftUI SearchView and app entry point"
```

---

## Phase C — 联调与文档

### Task 7: 端到端验证与文档

确认整体可构建可检，记录运行方式，并把 GUI 客户端写进 README。

**Files:**
- Create: `ui/README.md`
- Modify: `README.md`（仓库根，新增「图形客户端」一节）

**Interfaces:**
- Consumes: 全部前述 target。

- [ ] **Step 1: 全量构建 + 自检**

Run: `cd ui && swift build && swift run MacEverythingChecks`
Expected: 构建成功；`ALL PASS`。记录 check 数量。

- [ ] **Step 2: 写 ui/README.md**

`ui/README.md`：

````markdown
# MacEverythingUI

mac-everything 的原生 macOS 图形客户端（SwiftUI），作为 `mac-everything-daemon` 的 Unix socket 客户端。

## 构建 / 自检 / 运行

```bash
cd ui
swift build                      # 构建
swift run MacEverythingChecks    # 跑自检（进程内 FakeDaemon / StubClient，无需真实 daemon、无需 Xcode）
swift run MacEverythingUI        # 启动搜索窗口（需 daemon 已在跑）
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

- 工程形态为 Swift Package（非 Xcode 工程），便于命令行构建与自检。
- 测试不用 XCTest/Testing，而用 `MacEverythingChecks` 断言式可执行 target（本机仅装 Command Line Tools）。
- 线协议与 Rust `ipc` crate 严格一致，见 `docs/superpowers/specs/2026-06-25-swiftui-search-window-design.md`。
- 本期未做 `.app` 打包 / 签名 / 公证；`swift run` 直接启动即可自用。
````

- [ ] **Step 3: 给根 README 加「图形客户端」一节**

在 `README.md` 的「## 命令」一节之后、「## 配置文件」之前插入：

```markdown
---

## 图形客户端（可选）

除 CLI 外，仓库 `ui/` 下提供一个最小的原生 macOS 搜索窗口（SwiftUI），作为 daemon 的另一个客户端。

\`\`\`bash
cd ui
swift run MacEverythingUI   # 需 mac-everything-daemon 已在运行
\`\`\`

边打字边搜、`Glob`/`Aa` 开关、双击在 Finder 中显示。详见 `ui/README.md`。
```

- [ ] **Step 4: 提交**

```bash
git add README.md ui/README.md
git commit -m "docs(ui): document GUI client build/run and link from root README"
```

---

## 验收标准（整体）

- `cd ui && swift build` 成功；`cd ui && swift run MacEverythingChecks` 打印 `ALL PASS`、退出码 0（协议/客户端/ViewModel 自检，均不依赖真实 daemon、不依赖 Xcode）。
- 线协议与 Rust `ipc` 完全一致（WireChecks 守住）。
- `swift run MacEverythingUI` 在 daemon 运行时弹出窗口，边打字边搜，Glob/大小写正确，双击在 Finder 定位。
- daemon 未运行有清晰提示，恢复后无需重启。
- 主线程不被 socket IO 阻塞（查询都在 `Task.detached` 后台执行）。

## 风险 / 注意

- **协议漂移**：JSON 字段名 / `mode` 取值 / 字节序必须与 Rust `ipc` 严格一致；WireChecks 是第一道防线。
- **SwiftUI 可执行 target 窗口激活**：从裸 SPM 可执行文件 `swift run` 启动时，进程不是常规前台 app，窗口拿不到 key → TextField 打不了字。修法：`AppDelegate.applicationDidFinishLaunching` 里 `NSApp.setActivationPolicy(.regular)` + `NSApp.activate(ignoringOtherApps:)`，搜索框加 `@FocusState` 自动聚焦。正式分发再做 `.app` bundling（非目标）。
- **FakeDaemon 临时 socket 路径**：用 `/tmp/me-test-<uuid>.sock`，远低于 `sun_path` 104 上限；自检结束 `stop()` 清理。

## 后续迭代方向（不在本计划内）

图标/大小/时间列（透传 `Entry` 已有字段）→ 点列排序 → 引擎侧正则/路径/大小过滤 → 全局热键浮窗 → 由 app 监管 daemon（`SMAppService`）→ 签名公证 + `.app` 分发。
