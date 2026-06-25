# mac-everything — 最小 SwiftUI 搜索窗口实现计划

- 日期：2026-06-25
- 状态：设计已定，待实现
- 关系：本计划是 mac-everything（Rust 引擎，见 `docs/superpowers/specs/2026-06-25-mac-everything-design.md`）的一个**新增前端**。引擎与守护进程**完全不改动**；Swift app 只作为现有 Unix socket 协议的客户端。

## 1. 目标与范围（「最小可用」）

做一个原生 macOS app：一个窗口，顶部搜索框 + 下方结果列表，边打字边搜，结果是匹配的绝对路径列表。它连接已运行的 `mac-everything-daemon`，复用现有 `ipc` 协议查询。

**本期做：**
- 单窗口：搜索框 + 结果列表（每行一条路径）。
- 边打字边搜（防抖 + 取消被取代的查询）。
- 两个开关：Glob 通配、大小写敏感。
- 每次查询新开一条 socket 连接（契合守护进程「一请求一连接」模型）。
- 双击结果「在 Finder 中显示」。
- 守护进程未运行时，结果区显示友好提示。

## 2. 非目标（留待后续迭代，本期不做）

- 图标 / 大小 / 修改时间等额外列（先只显示路径）。
- 结果虚拟化优化（先靠 `limit` 截断，`List` 直接渲染）。
- 排序、正则、按整路径/大小/时间过滤（这些需要先扩展 Rust 侧 `core::search` + `ipc::Request`）。
- 全局快捷键浮窗、菜单栏图标、偏好设置窗口。
- 拉起 / 监管 daemon、签名、公证、`.app` 打包分发。

## 3. 前置条件

- Xcode（macOS App，SwiftUI 生命周期）。
- 无第三方依赖：仅用 `Foundation`（POSIX socket）+ `SwiftUI` + `AppKit`（`NSWorkspace`）。
- 运行时需要 `mac-everything-daemon` 已在跑。

## 4. 架构

Swift app = 现有 Unix socket 的另一个客户端，与 `everything` CLI 平级。无需 Swift↔Rust FFI——直接在 Swift 里实现一遍 socket 帧协议即可。数据流：

```
SwiftUI TextField ──(防抖)──> SearchModel ──> DaemonClient ──unix socket──> mac-everything-daemon
                                   ^                                              │
                                   └──────────── 流式 paths 批次 ──────────────────┘
```

## 5. 线协议契约（必须与 Rust `ipc` crate 完全一致）

- **Socket 路径**：`<home>/Library/Application Support/mac-everything/mac-everything.sock`
  （与 daemon `config.rs` 的拼法一致；`home` = `FileManager.default.homeDirectoryForCurrentUser`。注意 `sockaddr_un.sun_path` 在 macOS 上限 104 字节，正常家目录路径远小于此。）
- **帧格式**：`u32 大端长度前缀` + JSON 体（双向都是）。读：先 `read_exact` 4 字节得到长度 N，再 `read_exact` N 字节得到 JSON。
- **请求 JSON**（字段名/取值需逐字一致）：
  ```json
  { "query": "report", "mode": "Substr", "case_sensitive": false, "limit": 1000 }
  ```
  - `mode` 是裸字符串 `"Substr"` 或 `"Glob"`（对应 Rust `core::Mode` 的 serde 编码）。
  - 字段名是 snake_case：`case_sensitive`。
- **响应 JSON**（每批最多 256 条，循环读到 `done=true`）：
  ```json
  { "paths": ["/a/b.txt", "..."], "done": false }
  ```
- **连接语义**：连上后发一个请求，服务端流式回若干批 `Response`，最后一批 `done=true`；之后连接关闭。客户端每次查询都新开连接。
- **守护进程未运行**：`connect()` 失败（`ENOENT`/`ECONNREFUSED`）→ 视为「daemon 未运行」。

## 6. 文件结构

```
MacEverythingUI/
├── MacEverythingUIApp.swift     // @main，WindowGroup { SearchView() }
├── DaemonClient.swift           // socket 桥接：帧读写 + query()    ← 唯一有技术含量的部分
├── SearchModel.swift            // @Observable ViewModel：防抖 + 取消 + 状态
└── SearchView.swift             // SwiftUI：搜索框 + 列表 + 提示
```

## 7. 实现步骤

### 步骤 0：建工程
Xcode 新建 macOS App，名 `MacEverythingUI`，SwiftUI 生命周期。最低部署目标 macOS 14（用 `@Observable` 与 `ContentUnavailableView`）。无需 capabilities/sandbox（本期不打包分发）。

### 步骤 1：协议桥接层 `DaemonClient.swift`（关键）

在后台线程做阻塞式「连接→发请求→流式读→关闭」。完整代码（含 `writeAll`/`readExact` 的 partial-IO 处理）：

```swift
import Foundation

struct SearchRequest: Encodable {
    let query: String
    let mode: String          // "Substr" | "Glob"
    let case_sensitive: Bool
    let limit: Int
}

struct SearchResponse: Decodable {
    let paths: [String]
    let done: Bool
}

enum DaemonError: Error { case notRunning, io, closed }

final class DaemonClient {
    let socketPath: String
    init(socketPath: String) { self.socketPath = socketPath }

    /// 阻塞式查询。每读到一批结果就回调 onBatch；isCancelled 返回 true 时尽快中止。
    func query(_ req: SearchRequest,
               isCancelled: () -> Bool,
               onBatch: ([String]) -> Void) throws {
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw DaemonError.io }
        defer { close(fd) }

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let pathOK: Bool = socketPath.withCString { src -> Bool in
            withUnsafeMutablePointer(to: &addr.sun_path) { dst -> Bool in
                dst.withMemoryRebound(to: CChar.self, capacity: 104) { buf in
                    if strlen(src) >= 104 { return false }
                    strcpy(buf, src)
                    return true
                }
            }
        }
        guard pathOK else { throw DaemonError.io }

        let size = socklen_t(MemoryLayout<sockaddr_un>.size)
        let connected = withUnsafePointer(to: &addr) { p -> Int32 in
            p.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(fd, $0, size) }
        }
        guard connected == 0 else { throw DaemonError.notRunning }  // 连不上 = daemon 没起

        // ── 发请求：u32 大端长度 + JSON 体 ──
        let body = try JSONEncoder().encode(req)
        var prefix = UInt32(body.count).bigEndian
        try writeAll(fd, Data(bytes: &prefix, count: 4))
        try writeAll(fd, body)

        // ── 流式读响应，直到 done=true ──
        while true {
            if isCancelled() { return }
            let lenData = try readExact(fd, 4)
            let n = lenData.withUnsafeBytes { $0.load(as: UInt32.self) }.bigEndian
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
                let n = write(fd, base + sent, data.count - sent)
                if n > 0 { sent += n; continue }
                if n < 0 && errno == EINTR { continue }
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
                let n = read(fd, base + got, count - got)
                if n > 0 { got += n; continue }
                if n == 0 { throw DaemonError.closed }          // EOF：连接提前关闭
                if errno == EINTR { continue }
                throw DaemonError.io
            }
        }
        return buf
    }

    /// 默认 socket 路径解析。
    static func defaultSocketPath() -> String {
        let home = FileManager.default.homeDirectoryForCurrentUser
        return home
            .appendingPathComponent("Library/Application Support/mac-everything/mac-everything.sock")
            .path
    }
}
```

**步骤 1 验收**：写一个临时单元/手动测试——daemon 在跑时，`DaemonClient(...).query(.init(query:"a", mode:"Substr", case_sensitive:false, limit:50), isCancelled:{false}) { print($0) }` 能打印出路径；daemon 停掉时抛 `.notRunning`。

### 步骤 2：ViewModel `SearchModel.swift`（防抖 + 取消 + 状态）

```swift
import Foundation
import Observation

@MainActor @Observable
final class SearchModel {
    var query = "" { didSet { scheduleSearch() } }
    var isGlob = false { didSet { scheduleSearch() } }
    var caseSensitive = false { didSet { scheduleSearch() } }
    var results: [String] = []
    var daemonDown = false

    private let client = DaemonClient(socketPath: DaemonClient.defaultSocketPath())
    private var task: Task<Void, Never>?
    private let limit = 1000

    private func scheduleSearch() {
        task?.cancel()                                    // 取消上一次（防抖 + 防结果错位）
        let q = query, glob = isGlob, cs = caseSensitive
        task = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(150)) // 防抖
            if Task.isCancelled { return }
            await self?.runSearch(q, glob, cs)
        }
    }

    private func runSearch(_ q: String, _ glob: Bool, _ cs: Bool) async {
        if q.isEmpty { results = []; daemonDown = false; return }
        let req = SearchRequest(query: q,
                                mode: glob ? "Glob" : "Substr",
                                case_sensitive: cs,
                                limit: limit)
        let cancelled = { Task.isCancelled }
        let outcome: Result<[String], Error> = await Task.detached(priority: .userInitiated) {
            var acc: [String] = []
            do {
                try self.client.query(req, isCancelled: cancelled) { batch in
                    acc.append(contentsOf: batch)
                }
                return .success(acc)
            } catch { return .failure(error) }
        }.value
        if Task.isCancelled { return }                    // 已被更新的查询取代
        switch outcome {
        case .success(let paths): results = paths; daemonDown = false
        case .failure(let e):
            results = []
            daemonDown = (e as? DaemonError) == .notRunning
        }
    }
}
```

**步骤 2 验收**：连续快速改 `query`，只有最后一次的结果落地（不闪烁、不被旧结果覆盖）。

### 步骤 3：视图 `SearchView.swift`

```swift
import SwiftUI
import AppKit

struct SearchView: View {
    @State private var model = SearchModel()

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                TextField("搜索文件名…", text: $model.query)
                    .textFieldStyle(.plain).font(.title3)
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
                        .lineLimit(1).truncationMode(.middle)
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

`MacEverythingUIApp.swift`：

```swift
import SwiftUI

@main
struct MacEverythingUIApp: App {
    var body: some Scene {
        WindowGroup { SearchView() }
            .defaultSize(width: 720, height: 480)
    }
}
```

**步骤 3 验收**：app 启动出现窗口；输入即出结果；双击在 Finder 中高亮该文件。

### 步骤 4：联调（端到端）
1. 终端 `mac-everything-daemon`（必要时先授予完全磁盘访问权限）。
2. Xcode 运行 app；打字应秒回结果；切换 Glob / Aa 立即重查。
3. 停掉 daemon、再改查询 → 显示「守护进程未运行」；重启 daemon、再改查询 → 恢复。

## 8. 整体验收标准

- 边打字边搜，子串/Glob/大小写三种组合都正确（与 `everything` CLI 同款结果）。
- 快速连打不闪烁、不串结果（取消机制生效）。
- daemon 未运行有清晰提示，恢复后无需重启 app。
- 双击结果能在 Finder 中定位。
- 主线程不被 socket IO 阻塞（查询都在 `Task.detached` 后台执行）。

## 9. 风险 / 注意

- **协议漂移**：JSON 字段名/`mode` 取值必须与 Rust `ipc` 严格一致；任一处不符会静默查不出东西。若日后 Rust 侧扩展 `Response`（如带 size/mtime），Swift 的 `SearchResponse` 要同步加可选字段。
- **大结果集**：本期用 `List` 直接渲染至多 `limit`(1000) 行，够用；要展示更多/更顺滑时换 `Table` + 懒加载。
- **socket 路径长度**：`sun_path` 限 104 字节，已在桥接层校验；正常家目录无虞。
- **每次查询新连接**：开销极小（本地 socket），但若以后要「持续连接 + 取消在途查询」，需扩展协议加请求 ID/取消帧。

## 10. 后续迭代方向（不在本计划内）

图标/大小/时间列（透传 `Entry` 已有字段）→ 点列排序 → 引擎侧正则/路径/大小过滤 → 全局热键浮窗 → 由 app 监管 daemon（`SMAppService`）→ 签名公证 + `.app` 分发。
