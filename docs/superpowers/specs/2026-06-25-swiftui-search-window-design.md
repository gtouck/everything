# mac-everything 最小 SwiftUI 搜索窗口 — 设计规格（Spec）

- 日期：2026-06-25
- 状态：设计已定（由 `docs/superpowers/plans/2026-06-25-swiftui-search-window.md` 提炼并定稿）
- 关系：本规格描述 mac-everything（Rust 引擎，见 `docs/superpowers/specs/2026-06-25-mac-everything-design.md`）的一个**新增原生前端**。Rust 引擎与守护进程**完全不改动**；Swift app 仅作为现有 Unix socket 协议的又一个客户端，与 `everything` CLI 平级。

---

## 1. 目标

提供一个原生 macOS 图形客户端：一个窗口，顶部搜索框 + 下方结果列表，边打字边搜，结果是匹配的绝对路径列表。它连接已运行的 `mac-everything-daemon`，复用现有 `ipc` 协议查询，毫秒级返回。

## 2. 范围

### 本期做（最小可用）
- 单窗口：搜索框 + 结果列表（每行一条绝对路径）。
- 边打字边搜：防抖 + 取消被取代的查询，保证「只有最后一次输入的结果落地」。
- 两个开关：Glob 通配、大小写敏感。
- 每次查询新开一条 socket 连接（契合守护进程「一请求一连接、流式回包」模型）。
- 双击某条结果「在 Finder 中显示」。
- 守护进程未运行时，结果区显示清晰、可恢复的提示（无需重启 app）。

### 非目标（留待后续迭代，本期不做）
- 图标 / 大小 / 修改时间等额外列（先只显示路径）。
- 结果虚拟化优化（先靠 `limit` 截断，`List` 直接渲染）。
- 排序、正则、按整路径/大小/时间过滤（这些需先扩展 Rust 侧 `core::search` + `ipc::Request`，超出本期）。
- 全局快捷键浮窗、菜单栏图标、偏好设置窗口。
- 拉起 / 监管 daemon、代码签名、公证、`.app` 打包分发。

## 3. 技术栈与工程形态

- **Swift Package Manager**（非 Xcode 工程），以便全程 `swift build` / `swift test` 自动化。
- 语言：Swift 6（工具链 6.3+），平台 `.macOS(.v14)`（需要 `@Observable` 与 `ContentUnavailableView`）。
- 依赖：仅 `Foundation`（POSIX socket）+ `SwiftUI` + `AppKit`（`NSWorkspace`）。无第三方依赖。
- 测试：用一个**无依赖的断言式 check 可执行 target**（`MacEverythingChecks`），`swift run MacEverythingChecks` 运行、失败时退出码非 0。原因：本机仅装了 Command Line Tools（无完整 Xcode），`XCTest` / `Testing` 模块均不可用，`swift test` 跑不起来；check 可执行 target 只依赖 Swift 工具链，任何环境都能 headless 验证（装了 Xcode 也照跑）。
- 运行时前置：`mac-everything-daemon` 已在运行。

### 包结构（决定可测试边界）

```
ui/                                  (Swift package 根，置于仓库 ui/ 子目录)
├── Package.swift                    // 3 个 target，platforms: .macOS(.v14)
├── Sources/
│   ├── MacEverythingKit/            // 库 target：纯逻辑，可单测（Foundation + Observation）
│   │   ├── WireTypes.swift          //   SearchRequest / SearchResponse / DaemonError / FileQuerying
│   │   ├── DaemonClient.swift       //   socket 帧协议桥接 + query()  ← 唯一有技术含量处
│   │   └── SearchModel.swift        //   @MainActor @Observable ViewModel：防抖+取消+状态
│   ├── MacEverythingUI/             // 可执行 target：仅 SwiftUI 视图 + @main（不可单测部分）
│   │   ├── MacEverythingUIApp.swift //   @main App { WindowGroup { SearchView() } }
│   │   └── SearchView.swift         //   SwiftUI 视图
│   └── MacEverythingChecks/         // 可执行 target：断言式自检（替代 XCTest）
│       ├── Harness.swift            //   CheckRunner：check(cond, msg) + 计数 + 退出码
│       ├── FakeDaemon.swift         //   进程内假 Unix socket server，说同款帧协议
│       ├── StubClient.swift         //   FileQuerying 的可控 stub（驱动 SearchModel 自检）
│       └── main.swift               //   依次跑 wire / daemon-client / search-model 各组 check
```

**职责边界**：
- `MacEverythingKit` 不依赖 SwiftUI/AppKit，仅 `Foundation` + `Observation`，其公开 API 可被 `MacEverythingChecks` 完整自检，无需真实 daemon、无需 GUI。`SearchModel` 用 `@Observable`（来自 `Observation`，非 SwiftUI），故可放入库 target。
- `MacEverythingUI` 依赖 `MacEverythingKit`，只承载 SwiftUI 视图与 `@main`；GUI 视图不做自动化检查，靠 `swift build` 通过 + 手动联调验收。
- `MacEverythingChecks` 依赖 `MacEverythingKit`（普通 `import`，故被检 API 必须 `public`），`swift run MacEverythingChecks` 全跑、有失败则 `exit(1)`。
- `SearchModel` 通过协议 `FileQuerying`（`DaemonClient` 遵从）注入查询能力，使其映射逻辑（空查询清空、`.notRunning` → `daemonDown`）可用 stub 单测，不必起真 daemon。

## 4. 架构与数据流

Swift app = 现有 Unix socket 的另一个客户端。无需 Swift↔Rust FFI——直接在 Swift 里实现一遍 socket 帧协议。

```
SwiftUI TextField ──(150ms 防抖)──> SearchModel ──(FileQuerying)──> DaemonClient ──unix socket──> mac-everything-daemon
                                        ^                                                              │
                                        └───────────────── 流式 paths 批次（直到 done=true）─────────────┘
```

- UI 事件（改 query / 切 Glob / 切 Aa）→ `SearchModel.scheduleSearch()`：取消上一个 `Task`，起新 `Task`，`sleep(150ms)` 防抖后执行。
- 实际 socket IO 在 `Task.detached(.userInitiated)` 后台执行，**绝不阻塞主线程**。
- 结果回到主线程赋值给 `@Observable` 的 `results`，SwiftUI 自动刷新。

## 5. 线协议契约（必须与 Rust `ipc` crate 完全一致）

> 任一字段名 / 取值 / 字节序不符都会**静默查不出东西**。这是本前端唯一的硬约束来源。

- **Socket 路径**：`<home>/Library/Application Support/mac-everything/mac-everything.sock`
  - `home` = `FileManager.default.homeDirectoryForCurrentUser`，与 daemon `config.rs` 的拼法一致。
  - `sockaddr_un.sun_path` 在 macOS 上限 **104 字节**，桥接层须校验后再 `strcpy`；正常家目录路径远小于此。
- **帧格式**：`u32 大端长度前缀` + JSON 体（双向都是）。读：先 `readExact(4)` 得到长度 N（大端解码），再 `readExact(N)` 得到 JSON 体。
- **请求 JSON**（字段名/取值逐字一致）：
  ```json
  { "query": "report", "mode": "Substr", "case_sensitive": false, "limit": 1000 }
  ```
  - `mode` 是裸字符串 `"Substr"` 或 `"Glob"`（对应 Rust `core::Mode` 的 serde 编码，无包裹）。
  - 字段名 snake_case：`case_sensitive`（不是 `caseSensitive`）。
  - `limit` 默认 1000。
- **响应 JSON**（每批最多 256 条，循环读到 `done=true` 为止）：
  ```json
  { "paths": ["/a/b.txt", "..."], "done": false }
  ```
- **连接语义**：连上 → 发一个请求 → 服务端流式回若干批 `Response` → 最后一批 `done=true` → 连接关闭。客户端**每次查询都新开连接**。
- **守护进程未运行**：`connect()` 失败（`ENOENT`/`ECONNREFUSED` 等）→ 归类为 `DaemonError.notRunning`。

## 6. 错误处理

| 情形 | 行为 |
|---|---|
| `connect()` 失败（daemon 未运行 / socket 不存在） | 抛 `DaemonError.notRunning` → ViewModel 置 `daemonDown=true`，结果区显示「守护进程未运行」提示 |
| 读流中途 EOF（`read` 返回 0） | 抛 `DaemonError.closed`；ViewModel 当作一次失败，清空结果（不崩溃） |
| 其它 socket IO 错误 | 抛 `DaemonError.io`；同上 |
| 查询被更新的输入取代 | `Task` 被 `cancel()`，桥接层 `isCancelled()` 尽快返回；旧结果**不得**覆盖新结果 |
| 空查询 | 直接清空结果、`daemonDown=false`，不发请求 |
| `write`/`read` 被信号打断（`EINTR`） | 循环重试，不算错误 |
| `write`/`read` 部分完成（partial IO） | `writeAll`/`readExact` 循环直到写满/读满 |

daemon 恢复后：用户再次改查询即重试，成功则 `daemonDown=false`，**无需重启 app**。

## 7. 测试策略

所有自动化检查放在 `MacEverythingChecks` 可执行 target，`swift run MacEverythingChecks` 运行，任一断言失败则进程 `exit(1)`。不依赖 XCTest/Testing（本机无 Xcode），不依赖真实 daemon。

- **WireTypes**：编码一个 `SearchRequest`，断言 JSON 含 `"mode":"Substr"`（及 `"Glob"`）、`"case_sensitive"`（snake_case）；解码 `{"paths":[...],"done":...}` 得到正确结构。把「协议漂移」风险钉死在自检里。
- **DaemonClient**：用 `FakeDaemon`（进程内 Unix socket server，bind 到 `/tmp` 短临时路径，后台 accept，读 4 字节长度+JSON、回多批响应、末批 `done=true`）跑：
  1. happy-path 多批流式：`onBatch` 累计得到全部路径，按序、无遗漏。
  2. `notRunning`：连一个不存在的 socket 路径 → 抛 `.notRunning`。
  3. `closed`：server 发一半就关连接 → 抛 `.closed`，不崩溃。
  4. 取消：`isCancelled` 返回 true 时尽快停止，不再回调。
- **SearchModel**（用 stub `FileQuerying` + `debounceMs: 0` + `awaitCurrentSearch()`）：空查询清空结果；stub 抛 `.notRunning` → `daemonDown=true`；stub 返回路径 → `results` 落地；切 Glob/Aa 会重查。
- **SwiftUI 视图**：不做自动检查；以 `swift build` 通过 + 手动联调（步骤见计划）验收。

## 8. 整体验收标准

- 边打字边搜，子串 / Glob / 大小写三种组合都正确（与 `everything` CLI 同款结果）。
- 快速连打不闪烁、不串结果（取消机制生效）。
- daemon 未运行有清晰提示，恢复后无需重启 app。
- 双击结果能在 Finder 中定位该文件。
- 主线程不被 socket IO 阻塞（查询都在后台执行）。
- `swift build` 与 `swift run MacEverythingChecks` 在仓库 `ui/` 目录下均通过（后者打印 `ALL PASS`、退出码 0）。

## 9. 风险 / 注意

- **协议漂移**：JSON 字段名 / `mode` 取值 / 字节序必须与 Rust `ipc` 严格一致；用 WireTypes 测试守住。若日后 Rust 侧扩展 `Response`（如带 size/mtime），Swift 的 `SearchResponse` 需同步加可选字段。
- **SwiftUI 可执行 target 的窗口激活**：从裸 SPM 可执行文件（非 `.app` bundle）`swift run` 启动时，进程默认不是常规前台 GUI app，窗口拿不到 key 状态 → **TextField 无法获得键盘焦点、打不了字**。解决：用 `NSApplicationDelegateAdaptor` 在 `applicationDidFinishLaunching` 里 `NSApp.setActivationPolicy(.regular)` + `NSApp.activate(ignoringOtherApps:)`，并给搜索框加 `@FocusState` 自动聚焦。正式分发再做 `.app` bundling（非目标）。
- **大结果集**：本期 `List` 直接渲染至多 `limit`(1000) 行，够用；更大量级再换 `Table` + 懒加载。
- **每次查询新连接**：本地 socket 开销极小；若以后要「持续连接 + 取消在途查询」，需扩展协议加请求 ID / 取消帧。

## 10. 后续迭代方向（不在本规格内）

图标/大小/时间列（透传 `Entry` 已有字段）→ 点列排序 → 引擎侧正则/路径/大小过滤 → 全局热键浮窗 → 由 app 监管 daemon（`SMAppService`）→ 签名公证 + `.app` 分发。
