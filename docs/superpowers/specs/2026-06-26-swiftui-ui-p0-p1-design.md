# mac-everything SwiftUI 客户端 P0+P1 设计

> 日期：2026-06-26
> 范围：在现有 `ui/` SwiftUI 客户端基础上，实现前端设计交接包的 P0（Spotlight 浮窗 + 视觉系统 + 客户端动作 + 结果元数据）与 P1（indexStatus + 主窗口三栏）。**本期不做 Settings 窗口。**

## 1. 已拍板的决策

- **打包形态**：真 `.app` bundle + 全局热键 ⌥⌘Space。保留 SwiftPM，新增一步 bundling 脚本。
- **最低系统**：macOS 26+，使用原生 Liquid Glass。
- **过滤/排序**：主窗口 LOCATIONS / KINDS 过滤 + 排序全部在客户端做；**排序选项为 Name / Date / Size（默认 Name），不提供 "Relevance"**（后端无打分）。
- **Settings 窗口**：本期删除，不出现。
- **强调色 / 外观**：因 Settings 被砍，accent 固定为品牌紫 `#bf5af2`，外观跟随系统；不建 `@AppStorage` 改色链路。

## 2. 架构与职责切分

核心原则：**daemon 廉价地返回结果集，app 承担表现层与逐文件富化**。daemon 已在 `Entry` 中持有 name/size/mtime/dir-flag，可零成本随结果返回；图标、缩略图、Created/Last opened、Quick Look 等昂贵的逐文件操作只对**当前选中项**做，绝不对全部 N 条结果做。

```
daemon (Rust)                         app (Swift)
  core.Index ──search_hits──┐
                            │ FileItem(path,size,mtime,is_dir)
  ipc (Unix socket, JSON) ──┴──────────► SearchModel ──scope/kind/sort──► Views
  status() ─────────────────────────────► StatusModel ─────────────────► 状态栏
                                          (选中项)──► Icon/Thumbnail/QL/URLResourceValues
```

## 3. 后端协议改动（契约）

当前协议：一连接一查询，客户端发 `Request`，服务端流式回 `Response{paths, done}`。

### 3.1 P0：结果带元数据

```rust
// crates/ipc
pub struct FileItem {
    pub path:   String,  // 绝对路径，已 NFC 归一
    pub size:   u64,
    pub mtime:  i64,     // Unix 秒
    pub is_dir: bool,
}
pub struct SearchResponse { pub items: Vec<FileItem>, pub done: bool }  // 仍分批，done 标尾批
```

- `core` 新增返回 per-hit 元数据的搜索方法（path + size + mtime + is_dir）。
- `daemon::server` 把命中映射成 `FileItem`。
- `cli` 改为读 `items` 并打印 `item.path`，用户行为不变。
- **破坏性变更**：`Response.paths: Vec<String>` → `SearchResponse.items: Vec<FileItem>`。两个客户端都在仓库内、同版本演进，可接受。

### 3.2 P1：状态查询

`Request` 改为带标签 enum，一连接按变体分流：

```rust
pub enum Request {
    Search { query: String, mode: Mode, case_sensitive: bool, limit: usize },
    Status,
}
pub struct StatusResponse {
    pub item_count:    u64,  // entries 去掉 tombstoned 后的数量
    pub last_event_id: u64,  // 当前 FSEvents 位点
    pub last_modified: i64,  // 索引最后变更的 Unix 秒；watcher 回调里更新
}
```

- daemon 在 watcher 回调里维护一个 `last_modified` 时间戳（与现有 `SaveState` 并列的共享原子/锁）。
- 状态固定为 Ready：见下方限制。

### 3.3 诚实交代的限制：无初次扫描进度

设计稿画了"首次建索引进度条"。当前 `build_index` 在**服务端开始监听之前**同步跑完全盘扫描——socket 未起来时客户端连不上，故"初次扫描进度 %"**无法经 socket 观测**。本期 `Status` 只如实报告条目数 + 最后更新时间，UI 据此点亮"Index up to date · N items"和绿点脉冲；连不上即视为 daemon 未运行（沿用现有 daemon-down 态）。进度条若要做，需另立项重构启动流程（先起 server 再后台扫描）。

## 4. Swift 应用结构

保留 Swift Package（不转 Xcode，保住命令行构建与 `MacEverythingChecks` 自检）。新增 `ui/scripts/make-app.sh`：把 `swift build -c release` 的产物包成 `MacEverythingUI.app`，写 `Info.plist`（`LSUIElement = true` 做无 Dock 图标后台应用、bundle id、最低 macOS 26、AppIcon）。开发期 `swift run` 照常；脚本出可双击、可注册全局热键的真身。

### 4.1 MacEverythingKit（纯逻辑，全部可自检）
- 线类型：`FileItem` / `SearchResponse` / `Request`（enum 编码逐字对齐 Rust）/ `StatusResponse`。
- `DaemonClient`：`query(...)` 改为产出 `[FileItem]`；新增 `status() -> StatusResponse`。
- `SearchModel`：`results: [FileItem]`，沿用现有 debounce + 取消令牌 + daemon-down 态；新增 `scope` / `kindFilter` / `sortOrder`，对 `results` 本地过滤+排序。清理现有 `DBG` stderr 打印。
- `StatusModel`：约 2s 一次轮询 `status()`，驱动条目数 / 绿点 / 最后更新。
- 纯 helper：`KindClassifier`（扩展名/UTType → Documents/Images/Folders/Code/Apps）、`SortComparator`（Name/Date/Size）、`ScopePrefix`（Everywhere/This Mac/iCloud/Documents/Downloads/Desktop → 路径前缀，NFC 归一后 `hasPrefix`）。
- `FileActions`：open（`NSWorkspace.open`）、reveal（`activateFileViewerSelecting`）、Quick Look（`QLPreviewPanel`）、copy path / copy file（`NSPasteboard`）。
- `IconProvider` / `ThumbnailProvider`：`NSWorkspace.icon(forFile:)`、`QLThumbnailGenerator`；仅对选中项取大图与富元数据（Created/Last opened/Dimensions 走 `URLResourceValues`，不向 daemon 要）。

### 4.2 MacEverythingUI（`.app` 外壳 + 视图）
- 后台应用入口 + 全局热键 ⌥⌘Space：Carbon `RegisterEventHotKey`（无需辅助功能授权，依赖最少）。
- Spotlight 浮窗：无边框 floating `NSPanel`，居中、入场动画、真 Liquid Glass。
- 主窗口：三栏（侧边栏 / 结果表 / 预览）。
- 共享视觉层：`GlassBackground`（macOS 26 原生 glass）、`.tint(品牌紫 #bf5af2)` 全局注入、SF Pro / SF Mono、系统真实文件图标。

### 4.3 MacEverythingChecks（断言式自检，不转 XCTest）
扩展：`Request` enum / `FileItem` / `StatusResponse` 编解码 round-trip（对齐 Rust JSON fixture）；`KindClassifier` 分类表；`SortComparator`；`ScopePrefix` 过滤；`StatusModel` 轮询逻辑（`StubClient`/`FakeDaemon`）。UI 视图不强测，逻辑沉到 Kit。

原则：凡能放进 Kit 的纯逻辑都放进去并自检，Views 只做装配。

## 5. 界面细节规格

### 5.1 Spotlight 浮窗（主入口）
- `NSPanel`（`.nonactivatingPanel` + floating level），无边框，宽 780、圆角 22，居中；入场 fade + 上移 + 轻微 scale ~0.42s（`cubic-bezier(.2,.8,.25,1)`）。⌥⌘Space 唤起并自动聚焦输入，`esc` 关闭。
- 顶部搜索行(62)：放大镜 + 22px 输入框 + 右侧实时计数 + `esc` 提示。
- 主体两栏：左结果列表（文件名上 / 路径下两行 + 右侧 kind，选中行强调色玻璃底）+ 右预览(316，选中即预览)。
- 底栏(38)：绿点 + "N items · 0.00X s" + 键位提示（↑↓ / ↩ / ⌘R）。
- 交互：输入实时查询（复用 `SearchModel` debounce）；↑↓ 移动选中且不离开输入框；↩ 打开；单击选中、双击打开；动作走 `FileActions`。
- 空态："No matches" / daemon 未运行提示。
- 耗时显示：client 侧计 query 往返耗时，不依赖后端返回时间。

### 5.2 主窗口（深度浏览）
- 1200×780，圆角 18，玻璃材质；纵向 工具栏(52)/主体/状态栏(28)。
- 侧边栏 224：LOCATIONS（Everywhere/This Mac/iCloud/Documents/Downloads/Desktop → `ScopePrefix` 本地过滤）、KINDS（All/Documents/Images/Folders/Code/Apps → `KindClassifier` 本地过滤）。
- 结果区：顶部 "N results · 0.00X s" + 右侧 `Sort: Name ⌄`（Name / Date / Size，默认 Name）。列头 5 列（Name/Path/Size/Modified/Kind）；结果行紧凑单行，Size/Modified 来自 `FileItem`，Kind 由 `KindClassifier` 给。
- 预览面板 332：16:10 缩略图（`QLThumbnail`，非图片回退系统大图标）+ 文件名 + "类型·大小" + 元信息卡（Where/Dimensions/Size/Created/Modified/Last opened，后三者及 Dimensions 由 UI 对选中项 stat）+ 操作按钮（Open 染色玻璃 + Reveal + Quick Look/Copy Path/Copy）。
- 状态栏：`StatusModel` 驱动的绿点脉冲 + "Index up to date · N items" + 右侧键位提示。

### 5.3 过滤/排序链路
daemon 返回原始 `[FileItem]` → `SearchModel` 依次应用 `scope` → `kindFilter` → `sortOrder` → 视图。全部本地、纯函数、可自检。

### 5.4 视觉 tokens
按交接包 README §4：强调色固定品紫 `#bf5af2`；文本分层用 `.primary/.secondary` 或语义色；材质用 macOS 26 原生 glass；圆角（窗口 18 / 浮窗 22 / 卡片 11–12 / 按钮 8–9）；字体 SF Pro，数字 `.monospacedDigit()`，技术信息 SF Mono；文件图标运行时取系统图标。Open 主按钮用染色玻璃（`.buttonStyle(.borderedProminent).tint(accent)` 或等效）。

## 6. 测试策略
- **Rust**：`cargo test`。新增——`Request` enum / `FileItem` / `StatusResponse` serde round-trip；`core` 新搜索方法返回的 size/mtime/is_dir 正确；`server` 正确分流 `Status`。watcher 实时测仍 `#[ignore]`。
- **Swift**：`swift run MacEverythingChecks`（断言式）——线编解码对齐 Rust JSON fixture；`KindClassifier` 表；`SortComparator`；`ScopePrefix` 过滤；`StatusModel` 轮询。
- **端到端手验**：`make-app.sh` 出 `.app`，真 daemon 在跑，验 ⌥⌘Space 唤起、搜索、↑↓↩、Reveal、Quick Look、主窗口过滤/排序/预览。

## 7. 不在本期范围
- Settings 窗口（六个分区全部）。
- 后端 Fuzzy / Regex / 搜索语法（`ext:` `size:` `date:` `in:`）、全文索引、内容搜索 scope、相关性排序。
- 实时 rebuild / addLocation / removeLocation / CPU 优先级 / 内存上限等控制信道。
- 初次扫描进度条（需重构启动流程）。
- `subscribe(query)` 实时增量订阅。
- accent 换色 / 外观切换 / 行密度 / 字号等设置项（随 Settings 一并延后）。
