# mac-everything SwiftUI 客户端 P0+P1 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在现有 `ui/` 客户端与 Rust daemon 上实现前端交接包的 P0（结果元数据 + Spotlight 浮窗 + Liquid Glass + 客户端动作）与 P1（indexStatus + 主窗口三栏 + 本地过滤/排序）。

**Architecture:** daemon 廉价返回带元数据的结果集（`FileItem`）与索引状态（`StatusResponse`）；Swift app 承担表现层与逐文件富化（图标/缩略图/Quick Look 仅对选中项）。过滤/排序/分类全部在客户端纯函数完成并自检。

**Tech Stack:** Rust（workspace: core/ipc/daemon/cli）、Swift 6 / SwiftUI（SwiftPM，macOS 26）、Carbon 全局热键、AppKit（NSPanel/NSWorkspace/QuickLook）。

## Global Constraints

- 语言：所有文档、注释说明性文字、提交说明用中文；技术名词与标识符保留英文。
- 最低系统：macOS 26+，使用原生 Liquid Glass。
- 打包：保留 SwiftPM；新增 `ui/scripts/make-app.sh` 产出 `MacEverythingUI.app`（`LSUIElement = true`）。
- 强调色固定品牌紫 `#bf5af2`；外观跟随系统；本期无 Settings 窗口、无改色链路。
- 排序仅 Name / Date / Size（默认 Name），无 "Relevance"。
- Swift 测试用 `MacEverythingChecks` 断言式自检，**不转 XCTest**。
- 线协议：Unix socket + u32 大端长度前缀 + JSON body（沿用现有 `ipc::write_msg`/`read_msg`）。
- 凡能放进 `MacEverythingKit` 的纯逻辑都放进去并自检；Views 只做装配。
- 提交节奏：每个 task 末尾提交一次。

---

# Phase P0 — 结果元数据 + Spotlight + 视觉系统

### Task 1: ipc 结果带元数据（`FileItem` / `SearchResponse`）

**Files:**
- Modify: `crates/ipc/src/lib.rs`

**Interfaces:**
- Produces: `ipc::FileItem { path: String, size: u64, mtime: i64, is_dir: bool }`；`ipc::SearchResponse { items: Vec<FileItem>, done: bool }`。`Request` 本阶段不变。

- [ ] **Step 1: 写失败测试**（追加到 `crates/ipc/src/lib.rs` 的 `#[cfg(test)] mod tests`，无则新建）

```rust
#[cfg(test)]
mod search_response_tests {
    use super::*;

    #[test]
    fn search_response_roundtrips_through_frame() {
        let resp = SearchResponse {
            items: vec![
                FileItem { path: "/a/b.txt".into(), size: 12, mtime: 100, is_dir: false },
                FileItem { path: "/a".into(), size: 0, mtime: 50, is_dir: true },
            ],
            done: true,
        };
        let mut buf: Vec<u8> = Vec::new();
        write_msg(&mut buf, &resp).unwrap();
        let mut cur = std::io::Cursor::new(buf);
        let back: SearchResponse = read_msg(&mut cur).unwrap();
        assert_eq!(back.items.len(), 2);
        assert_eq!(back.items[0].path, "/a/b.txt");
        assert_eq!(back.items[0].size, 12);
        assert_eq!(back.items[0].mtime, 100);
        assert!(!back.items[0].is_dir);
        assert!(back.items[1].is_dir);
        assert!(back.done);
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p ipc search_response_roundtrips_through_frame`
Expected: 编译失败（`SearchResponse` / `FileItem` 未定义）。

- [ ] **Step 3: 实现**（在 `crates/ipc/src/lib.rs` 中，删除旧 `Response`，新增以下类型）

```rust
/// 单条命中结果：daemon -> cli/app。path 已 NFC 归一。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileItem {
    pub path:   String,
    pub size:   u64,
    pub mtime:  i64,  // Unix 秒
    pub is_dir: bool,
}

/// 流式响应批：daemon -> cli/app。done == true 标记最后一批（可为空）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub items: Vec<FileItem>,
    pub done:  bool,
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p ipc`
Expected: PASS（注意此时 daemon/cli 仍引用旧 `Response`，会编译失败——下一 task 修复；本 task 只验证 ipc crate 自身测试）。
若 workspace 级编译卡住，用 `cargo test -p ipc --lib`。

- [ ] **Step 5: 提交**

```bash
git add crates/ipc/src/lib.rs
git commit -m "feat(ipc): 用 FileItem/SearchResponse 携带结果元数据"
```

---

### Task 2: core 返回 per-hit 元数据（`search_hits`）

**Files:**
- Modify: `crates/core/src/lib.rs:222-265`（在 `search` 后新增方法）

**Interfaces:**
- Consumes: 现有 `Entry { size, mtime, flags }`、`Flags::DIR`、`reconstruct_path`、`name_of`、`substr_match`、`glob_match`、`nfc_only`、`nfc_lower`。
- Produces: `core::Hit { path: PathBuf, size: u64, mtime: i64, is_dir: bool }`；`Index::search_hits(&self, query, mode, case_sensitive, limit) -> Vec<Hit>`。

- [ ] **Step 1: 写失败测试**（追加到 `crates/core/src/lib.rs` 测试模块；复用现有 `fixture()`）

```rust
#[test]
fn search_hits_carry_size_mtime_and_dir_flag() {
    let idx = fixture();
    let hits = idx.search_hits("", Mode::Substr, false, 1000); // 空串匹配全部
    assert!(!hits.is_empty());
    // 每个 hit 的 path 与 search 的路径一致，且字段来自对应 Entry。
    let paths_from_search = idx.search("", Mode::Substr, false, 1000);
    let hit_paths: Vec<_> = hits.iter().map(|h| h.path.clone()).collect();
    assert_eq!(hit_paths, paths_from_search);
    // 至少有一个目录、一个文件，dir flag 正确。
    assert!(hits.iter().any(|h| h.is_dir));
    assert!(hits.iter().any(|h| !h.is_dir));
}
```

> 说明：若 `fixture()` 的空串匹配行为不符（如 `substr_match("", "")` 不命中），改用 `fixture()` 中已知存在的子串（参考同模块现有 `search_*` 测试用的 query），并相应断言。先读 `fixture()` 定义（约 `crates/core/src/lib.rs:702`）确认可用 query。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p core search_hits_carry_size_mtime_and_dir_flag`
Expected: 编译失败（`search_hits` / `Hit` 未定义）。

- [ ] **Step 3: 实现**（在 `crates/core/src/lib.rs` 的 `impl Index` 内，`search` 方法之后新增；逻辑逐行镜像 `search`，仅输出不同）

```rust
/// 一条命中：路径 + 来自其 Entry 的元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path:   PathBuf,
    pub size:   u64,
    pub mtime:  i64,
    pub is_dir: bool,
}

/// 与 `search` 相同的匹配语义，但每条命中携带 size/mtime/is_dir。
pub fn search_hits(
    &self,
    query: &str,
    mode: Mode,
    case_sensitive: bool,
    limit: usize,
) -> Vec<Hit> {
    let mut out: Vec<Hit> = Vec::new();
    if limit == 0 {
        return out;
    }
    let query_norm = if case_sensitive {
        nfc_only(query)
    } else {
        nfc_lower(query)
    };
    for i in 0..self.entries.len() {
        let i = i as u32;
        if self.tombstoned[i as usize] {
            continue;
        }
        let name = self.name_of(i);
        let hit = match mode {
            Mode::Substr => substr_match(name, &query_norm, case_sensitive),
            Mode::Glob => {
                let name_norm = if case_sensitive {
                    nfc_only(name)
                } else {
                    nfc_lower(name)
                };
                glob_match(&query_norm, &name_norm)
            }
        };
        if hit {
            let e = &self.entries[i as usize];
            out.push(Hit {
                path: self.reconstruct_path(i),
                size: e.size,
                mtime: e.mtime,
                is_dir: e.flags & Flags::DIR.bits() != 0,
            });
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p core`
Expected: PASS（全部 core 测试，含新测试）。

- [ ] **Step 5: 提交**

```bash
git add crates/core/src/lib.rs
git commit -m "feat(core): 新增 search_hits 返回带元数据的命中"
```

---

### Task 3: daemon server 流式返回 `SearchResponse`

**Files:**
- Modify: `crates/daemon/src/server.rs`

**Interfaces:**
- Consumes: `core::Index::search_hits`、`ipc::FileItem`、`ipc::SearchResponse`、`crate::BATCH_SIZE`。
- Produces: `serve_request` 行为不变（一请求多批 done 收尾），但批载荷改为 `FileItem`。

- [ ] **Step 1: 改实现**（替换 `serve_request` 中构造结果与分批的部分）

```rust
pub fn serve_request<S: Read + Write>(
    stream: &mut S,
    index: &Arc<RwLock<core::Index>>,
) -> std::io::Result<()> {
    let req: ipc::Request = ipc::read_msg(stream)?;

    let items: Vec<ipc::FileItem> = {
        let guard = index.read().expect("index RwLock poisoned");
        guard
            .search_hits(&req.query, req.mode, req.case_sensitive, req.limit)
            .into_iter()
            .map(|h| ipc::FileItem {
                path: h.path.to_string_lossy().into_owned(),
                size: h.size,
                mtime: h.mtime,
                is_dir: h.is_dir,
            })
            .collect()
    };

    if items.is_empty() {
        return ipc::write_msg(stream, &ipc::SearchResponse { items: Vec::new(), done: true });
    }

    let mut chunks = items.chunks(BATCH_SIZE).peekable();
    while let Some(chunk) = chunks.next() {
        let is_last = chunks.peek().is_none();
        ipc::write_msg(stream, &ipc::SearchResponse { items: chunk.to_vec(), done: is_last })?;
    }
    Ok(())
}
```

> 若 `server.rs` 顶部原来 `use ipc::{Request, Response};`，改为 `use ipc::Request;`（`FileItem`/`SearchResponse` 用全名引用，或一并 `use`）。

- [ ] **Step 2: 更新该文件内现有测试**

把 `server.rs` 中断言 `Response`/`paths` 的测试改为断言 `SearchResponse`/`items`（读出每批后比较 `items.len()` 与 `items[i].path`）。保持原测试覆盖：空结果、单批、多批 done 标记。

- [ ] **Step 3: 跑测试确认通过**

Run: `cargo test -p daemon`
Expected: PASS。

- [ ] **Step 4: 提交**

```bash
git add crates/daemon/src/server.rs
git commit -m "feat(daemon): server 返回 SearchResponse(FileItem 批)"
```

---

### Task 4: cli 读取 `SearchResponse` 打印路径

**Files:**
- Modify: `crates/cli/src/lib.rs:run_with_writer`

**Interfaces:**
- Consumes: `ipc::SearchResponse`。用户可见行为不变（一行一个绝对路径）。

- [ ] **Step 1: 改实现**（替换 `run_with_writer` 的读循环）

```rust
    let request = request_from_args(&args);
    ipc::write_msg(&mut stream, &request)?;

    loop {
        let batch: ipc::SearchResponse = ipc::read_msg(&mut stream)?;
        for item in &batch.items {
            writeln!(out, "{}", item.path)?;
        }
        if batch.done {
            break;
        }
    }
    out.flush()?;
    Ok(())
```

- [ ] **Step 2: 跑测试确认通过**

Run: `cargo test --workspace`
Expected: PASS（整个 workspace 现在应一致编译通过）。

- [ ] **Step 3: 手验端到端（可选但建议）**

```bash
cargo build --release
./target/release/mac-everything-daemon &   # 等首扫完成
./target/release/everything Cargo.toml      # 应打印若干路径
kill %1
```

- [ ] **Step 4: 提交**

```bash
git add crates/cli/src/lib.rs
git commit -m "feat(cli): 适配 SearchResponse(items)，打印 item.path"
```

---

### Task 5: Swift Kit 线类型与 SearchModel 改为 `[FileItem]`

**Files:**
- Modify: `ui/Sources/MacEverythingKit/WireTypes.swift`
- Modify: `ui/Sources/MacEverythingKit/SearchModel.swift`
- Modify: `ui/Sources/MacEverythingKit/DaemonClient.swift`
- Modify: `ui/Sources/MacEverythingChecks/`（相关 stub/checks）

**Interfaces:**
- Produces: `public struct FileItem: Decodable, Sendable { path; size; mtime; isDir }`（注意 JSON key 是 `is_dir`，用 `CodingKeys` 映射）；`SearchResponse { items: [FileItem]; done }`；`FileQuerying.query` 回调改 `onBatch: ([FileItem]) -> Void`；`SearchModel.results: [FileItem]`。

- [ ] **Step 1: 写失败自检**（在 `MacEverythingChecks` 的 `WireChecks.swift` 追加；沿用现有 `check(...)` 风格）

```swift
func checkFileItemDecodesSnakeCaseIsDir() {
    let json = """
    {"items":[{"path":"/a/b.txt","size":12,"mtime":100,"is_dir":false},
              {"path":"/a","size":0,"mtime":50,"is_dir":true}],"done":true}
    """.data(using: .utf8)!
    let resp = try! JSONDecoder().decode(SearchResponse.self, from: json)
    check(resp.items.count == 2, "items count")
    check(resp.items[0].path == "/a/b.txt", "path")
    check(resp.items[0].size == 12, "size")
    check(resp.items[0].isDir == false, "isDir false")
    check(resp.items[1].isDir == true, "isDir true")
    check(resp.done == true, "done")
}
```

并在 `MacEverythingChecks/main.swift` 注册调用该函数（仿现有注册方式）。

- [ ] **Step 2: 跑自检确认失败**

Run: `cd ui && swift run MacEverythingChecks`
Expected: 编译失败（`FileItem`/`SearchResponse` 形状不符）。

- [ ] **Step 3: 实现 WireTypes**（替换 `WireTypes.swift` 中旧 `SearchResponse`，新增 `FileItem`；`SearchRequest` 暂不动）

```swift
/// 一条命中。JSON key `is_dir` 映射到 isDir。
public struct FileItem: Decodable, Sendable, Identifiable, Hashable {
    public let path: String
    public let size: UInt64
    public let mtime: Int64
    public let isDir: Bool
    public var id: String { path }

    enum CodingKeys: String, CodingKey {
        case path, size, mtime
        case isDir = "is_dir"
    }
}

/// 一批响应。读到 done == true 为止。
public struct SearchResponse: Decodable, Sendable {
    public let items: [FileItem]
    public let done: Bool
}
```

- [ ] **Step 4: 更新 `FileQuerying` 协议与 `DaemonClient`**

`WireTypes.swift` 中协议改为：

```swift
public protocol FileQuerying: Sendable {
    func query(_ req: SearchRequest,
               isCancelled: () -> Bool,
               onBatch: ([FileItem]) -> Void) throws
}
```

`DaemonClient.swift` 中解码每批改为 `SearchResponse`，回调 `onBatch(resp.items)`（把原先 decode `paths` 的地方换成 `items`）。

- [ ] **Step 5: 更新 SearchModel**

`SearchModel.swift`：`public var results: [FileItem] = []`；`runSearch` 中累积器 `var acc: [FileItem] = []`，`client.query(...) { acc.append(contentsOf: $0) }`，成功分支 `results = items`。**删除所有 `FileHandle.standardError.write("DBG ...")` 调试输出。**

- [ ] **Step 6: 更新 Checks 里的 Stub/Fake**

`StubClient.swift` / `FakeDaemon.swift` / `SearchModelChecks.swift` / `DaemonClientChecks.swift` 中所有产出/断言 `[String]` 的地方改为 `[FileItem]`（构造测试用 `FileItem(path:size:mtime:isDir:)`——为此给 `FileItem` 加一个 `public init`，或在 Checks 用一个工厂）。`SearchModel` 断言 `results.map(\.path)` 比对期望路径。

> 为可在 Checks 里构造 `FileItem`，在 `WireTypes.swift` 给它加：
> ```swift
> public init(path: String, size: UInt64, mtime: Int64, isDir: Bool) {
>     self.path = path; self.size = size; self.mtime = mtime; self.isDir = isDir
> }
> ```

- [ ] **Step 7: 跑自检确认通过**

Run: `cd ui && swift run MacEverythingChecks`
Expected: 退出码 0，全部 check 通过。

- [ ] **Step 8: 提交**

```bash
git add ui/Sources
git commit -m "feat(ui-kit): 线类型与 SearchModel 改用 FileItem；清理 DBG 输出"
```

---

### Task 6: `.app` 打包脚本（`make-app.sh` + Info.plist）

**Files:**
- Create: `ui/scripts/make-app.sh`
- Create: `ui/Resources/Info.plist`
- Modify: `ui/README.md`（补打包说明，中文）

**Interfaces:**
- Produces: `ui/build/MacEverythingUI.app`（`LSUIElement=true` 后台应用）。

- [ ] **Step 1: 写 Info.plist**

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>MacEverythingUI</string>
    <key>CFBundleDisplayName</key><string>Everything</string>
    <key>CFBundleIdentifier</key><string>com.mac-everything.ui</string>
    <key>CFBundleExecutable</key><string>MacEverythingUI</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>0.1.0</string>
    <key>CFBundleVersion</key><string>1</string>
    <key>LSMinimumSystemVersion</key><string>26.0</string>
    <key>LSUIElement</key><true/>
    <key>NSHumanReadableCopyright</key><string>MIT</string>
</dict>
</plist>
```

- [ ] **Step 2: 写 make-app.sh**

```bash
#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."           # ui/
swift build -c release
APP="build/MacEverythingUI.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp Resources/Info.plist "$APP/Contents/Info.plist"
cp ".build/release/MacEverythingUI" "$APP/Contents/MacOS/MacEverythingUI"
# 若已生成 AppIcon.icns 则拷入（Task 见 README 图标说明，此处可选）
[ -f Resources/AppIcon.icns ] && cp Resources/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns" || true
echo "Built $APP"
```

- [ ] **Step 3: 赋可执行 + 跑（先确保 MacEverythingUI 可编译——本 task 阶段它仍是现有占位 app，能 build 即可）**

Run:
```bash
chmod +x ui/scripts/make-app.sh
cd ui && bash scripts/make-app.sh
```
Expected: 打印 `Built build/MacEverythingUI.app`，目录结构生成。

- [ ] **Step 4: 提交**

```bash
git add ui/scripts/make-app.sh ui/Resources/Info.plist ui/README.md
git commit -m "build(ui): 新增 .app 打包脚本与 Info.plist(LSUIElement)"
```

---

### Task 7: 全局热键 ⌥⌘Space（Carbon `RegisterEventHotKey`）

**Files:**
- Create: `ui/Sources/MacEverythingUI/GlobalHotKey.swift`

**Interfaces:**
- Produces: `final class GlobalHotKey`，`init(keyCode: UInt32, modifiers: UInt32, handler: @escaping () -> Void)`；析构时注销。提供常量 `GlobalHotKey.optionCommandSpace`（keyCode 49 = Space，modifiers = `optionKey | cmdKey`）。

- [ ] **Step 1: 实现**

```swift
import AppKit
import Carbon.HIToolbox

/// 进程级全局热键。基于 Carbon RegisterEventHotKey，无需辅助功能授权。
final class GlobalHotKey {
    private var ref: EventHotKeyRef?
    private var handlerRef: EventHandlerRef?
    private let handler: () -> Void
    private static var shared: GlobalHotKey?

    init(keyCode: UInt32, modifiers: UInt32, handler: @escaping () -> Void) {
        self.handler = handler
        GlobalHotKey.shared = self

        var eventType = EventTypeSpec(eventClass: OSType(kEventClassKeyboard),
                                      eventKind: UInt32(kEventHotKeyPressed))
        InstallEventHandler(GetApplicationEventTarget(), { _, _, _ in
            GlobalHotKey.shared?.handler()
            return noErr
        }, 1, &eventType, nil, &handlerRef)

        let hotKeyID = EventHotKeyID(signature: OSType(0x4d455654 /* 'MEVT' */), id: 1)
        RegisterEventHotKey(keyCode, modifiers, hotKeyID,
                            GetApplicationEventTarget(), 0, &ref)
    }

    deinit {
        if let ref { UnregisterEventHotKey(ref) }
        if let handlerRef { RemoveEventHandler(handlerRef) }
    }

    static let optionCommandSpace = (keyCode: UInt32(kVK_Space),
                                     modifiers: UInt32(optionKey | cmdKey))
}
```

- [ ] **Step 2: 手验（与 Task 8 一起验，热键暂接一个 `NSLog`/打印桩）**

本 task 仅保证编译。Run: `cd ui && swift build`。Expected: 编译通过。

- [ ] **Step 3: 提交**

```bash
git add ui/Sources/MacEverythingUI/GlobalHotKey.swift
git commit -m "feat(ui): Carbon 全局热键封装(⌥⌘Space)"
```

---

### Task 8: Spotlight 浮窗（NSPanel + SwiftUI 视图 + 接热键）

**Files:**
- Create: `ui/Sources/MacEverythingUI/SpotlightPanel.swift`（NSPanel 宿主）
- Create: `ui/Sources/MacEverythingUI/SpotlightView.swift`（SwiftUI 视图）
- Create: `ui/Sources/MacEverythingUI/GlassBackground.swift`（共享玻璃材质）
- Create: `ui/Sources/MacEverythingKit/FileActions.swift`（open/reveal/copy）
- Modify: `ui/Sources/MacEverythingUI/MacEverythingUIApp.swift`（App 入口：后台应用 + 热键 + 唤起浮窗）

**Interfaces:**
- Consumes: `SearchModel`、`FileItem`、`GlobalHotKey`。
- Produces: `enum FileActions { static func open(_:); static func reveal(_:); static func copyPath(_:); static func copyFile(_:) }`（入参 `FileItem` 或 path）；`final class SpotlightPanel`（`toggle()` 唤起/隐藏，居中、floating、入场动画）。

- [ ] **Step 1: FileActions（Kit）**

```swift
import AppKit

public enum FileActions {
    public static func open(_ item: FileItem) {
        NSWorkspace.shared.open(URL(fileURLWithPath: item.path))
    }
    public static func reveal(_ item: FileItem) {
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: item.path)])
    }
    public static func copyPath(_ item: FileItem) {
        let pb = NSPasteboard.general; pb.clearContents(); pb.setString(item.path, forType: .string)
    }
    public static func copyFile(_ item: FileItem) {
        let pb = NSPasteboard.general; pb.clearContents()
        pb.writeObjects([URL(fileURLWithPath: item.path) as NSURL])
    }
}
```

- [ ] **Step 2: GlassBackground（真 Liquid Glass）**

```swift
import SwiftUI

/// macOS 26 原生 Liquid Glass 背景。圆角 continuous。
struct GlassBackground: View {
    var cornerRadius: CGFloat = 22
    var body: some View {
        RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
            .fill(.clear)
            .glassEffect(.regular, in: .rect(cornerRadius: cornerRadius))
            .overlay(
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .strokeBorder(.white.opacity(0.14), lineWidth: 0.5)
            )
    }
}
```

> 若该机 SDK 的 Liquid Glass API 名与 `.glassEffect(_:in:)` 不符，按 macOS 26 SDK 实际签名调整（语义：regular glass material + 0.5px 高光描边）。

- [ ] **Step 3: SpotlightView（搜索行 + 结果列表 + 预览 + 底栏 + 键盘导航）**

```swift
import SwiftUI
import MacEverythingKit

struct SpotlightView: View {
    @State private var model = SearchModel(debounceMs: 40)
    @State private var selected: Int = 0
    @FocusState private var focused: Bool
    var onClose: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            // 搜索行(62)
            HStack(spacing: 10) {
                Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                TextField("Search", text: $model.query)
                    .textFieldStyle(.plain).font(.system(size: 22))
                    .focused($focused)
                    .onSubmit { openSelected() }
                Text("\(model.results.count)").font(.system(.body, design: .monospaced)).foregroundStyle(.secondary)
                Text("esc").font(.system(size: 11)).foregroundStyle(.tertiary)
            }
            .padding(.horizontal, 16).frame(height: 62)

            Divider()

            HStack(spacing: 0) {
                resultList
                Divider()
                preview.frame(width: 316)
            }.frame(height: 452)

            Divider()
            footer.frame(height: 38)
        }
        .frame(width: 780)
        .background(GlassBackground(cornerRadius: 22))
        .clipShape(RoundedRectangle(cornerRadius: 22, style: .continuous))
        .tint(Color(hex: 0xbf5af2))
        .onKeyPress(.downArrow) { move(1); return .handled }
        .onKeyPress(.upArrow) { move(-1); return .handled }
        .onKeyPress(.escape) { onClose(); return .handled }
        .onAppear { focused = true }
        .onChange(of: model.results.count) { selected = 0 }
    }

    private var resultList: some View {
        ScrollViewReader { proxy in
            List(Array(model.results.enumerated()), id: \.offset, selection: Binding(
                get: { selected }, set: { selected = $0 ?? 0 })) { i, item in
                SpotlightRow(item: item, selected: i == selected)
                    .id(i)
                    .contentShape(Rectangle())
                    .onTapGesture(count: 2) { FileActions.open(item) }
                    .onTapGesture { selected = i }
            }
            .listStyle(.plain)
            .onChange(of: selected) { proxy.scrollTo(selected, anchor: .center) }
        }
    }

    private var preview: some View {
        Group {
            if model.results.indices.contains(selected) {
                PreviewPane(item: model.results[selected])
            } else {
                ContentUnavailableView("No selection", systemImage: "doc")
            }
        }
    }

    private var footer: some View {
        HStack {
            Circle().fill(Color(hex: 0x30d158)).frame(width: 7, height: 7)
            Text("\(model.results.count) items").font(.system(size: 11)).foregroundStyle(.secondary)
            Spacer()
            Text("↑↓ Navigate   ↩ Open   ⌘R Reveal").font(.system(size: 11)).foregroundStyle(.tertiary)
        }.padding(.horizontal, 16)
    }

    private func move(_ d: Int) {
        guard !model.results.isEmpty else { return }
        selected = max(0, min(model.results.count - 1, selected + d))
    }
    private func openSelected() {
        if model.results.indices.contains(selected) { FileActions.open(model.results[selected]) }
    }
}
```

> 配套小视图 `SpotlightRow`（文件名上/路径下两行 + 右侧 kind）、`PreviewPane`（缩略图 + 名 + 类型·大小 + 操作按钮）、`Color(hex:)` 扩展，在同文件或 `GlassBackground.swift` 内补齐。`PreviewPane` 的缩略图/元信息在 Task 17 之后可接 `ThumbnailProvider`；本 task 先用 `Image(nsImage: NSWorkspace.shared.icon(forFile: item.path))` 占位。

- [ ] **Step 4: SpotlightPanel（NSPanel 宿主 + 入场动画）**

```swift
import AppKit
import SwiftUI

final class SpotlightPanel {
    private var panel: NSPanel?

    func toggle() {
        if let p = panel, p.isVisible { hide(); return }
        show()
    }
    private func show() {
        let hosting = NSHostingView(rootView: SpotlightView(onClose: { [weak self] in self?.hide() }))
        let p = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 780, height: 552),
                        styleMask: [.nonactivatingPanel, .titled, .fullSizeContentView],
                        backing: .buffered, defer: false)
        p.titleVisibility = .hidden; p.titlebarAppearsTransparent = true
        p.isOpaque = false; p.backgroundColor = .clear; p.hasShadow = true
        p.level = .floating; p.isMovableByWindowBackground = true
        p.contentView = hosting
        p.center()
        p.alphaValue = 0
        p.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        // 入场: fade + 上移 ~0.42s
        p.setFrameOrigin(NSPoint(x: p.frame.origin.x, y: p.frame.origin.y - 12))
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.42; ctx.timingFunction = CAMediaTimingFunction(controlPoints: 0.2, 0.8, 0.25, 1)
            p.animator().alphaValue = 1
            p.animator().setFrameOrigin(NSPoint(x: p.frame.origin.x, y: p.frame.origin.y + 12))
        }
        panel = p
    }
    private func hide() { panel?.orderOut(nil); panel = nil }
}
```

- [ ] **Step 5: App 入口接线**

`MacEverythingUIApp.swift` 改为后台应用：用 `NSApplicationDelegateAdaptor` 持有 `SpotlightPanel` 与 `GlobalHotKey`，热键回调 `panel.toggle()`。

```swift
import SwiftUI

@main
struct MacEverythingUIApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) var delegate
    var body: some Scene { Settings { EmptyView() } } // 无主 Scene；窗口由 panel 管理
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    let spotlight = SpotlightPanel()
    var hotKey: GlobalHotKey?
    func applicationDidFinishLaunching(_ n: Notification) {
        let hk = GlobalHotKey.optionCommandSpace
        hotKey = GlobalHotKey(keyCode: hk.keyCode, modifiers: hk.modifiers) { [weak self] in
            self?.spotlight.toggle()
        }
    }
}
```

- [ ] **Step 6: 手验**

```bash
cd ui && bash scripts/make-app.sh
open build/MacEverythingUI.app        # 后台启动(无 Dock 图标)
# 确保 mac-everything-daemon 在跑；按 ⌥⌘Space 唤起浮窗
```
Expected: ⌥⌘Space 弹出居中玻璃浮窗，输入即出结果，↑↓ 移动选中，↩ 打开，esc 关闭，双击打开。daemon 未跑时显示空态/未运行。

- [ ] **Step 7: 提交**

```bash
git add ui/Sources
git commit -m "feat(ui): Spotlight 浮窗(Liquid Glass)+ 全局热键唤起 + 文件动作"
```

---

# Phase P1 — indexStatus + 主窗口 + 本地过滤/排序

### Task 9: ipc `Request` 改 enum + `StatusResponse`

**Files:**
- Modify: `crates/ipc/src/lib.rs`

**Interfaces:**
- Produces: `pub enum Request { Search { query, mode, case_sensitive, limit }, Status }`（serde 默认外部标签：`{"Search":{...}}` / `"Status"`）；`pub struct StatusResponse { item_count: u64, last_event_id: u64, last_modified: i64 }`。
- 破坏性：旧 `struct Request` 字段访问处（cli/daemon）需改。

- [ ] **Step 1: 写失败测试**

```rust
#[cfg(test)]
mod request_enum_tests {
    use super::*;
    #[test]
    fn search_and_status_roundtrip() {
        for req in [
            Request::Search { query: "x".into(), mode: Mode::Substr, case_sensitive: false, limit: 10 },
            Request::Status,
        ] {
            let mut buf = Vec::new();
            write_msg(&mut buf, &req).unwrap();
            let mut cur = std::io::Cursor::new(buf);
            let back: Request = read_msg(&mut cur).unwrap();
            match (&req, &back) {
                (Request::Status, Request::Status) => {}
                (Request::Search { query: a, .. }, Request::Search { query: b, .. }) => assert_eq!(a, b),
                _ => panic!("variant mismatch"),
            }
        }
    }
    #[test]
    fn status_response_roundtrips() {
        let s = StatusResponse { item_count: 1234, last_event_id: 99, last_modified: 1700 };
        let mut buf = Vec::new(); write_msg(&mut buf, &s).unwrap();
        let mut cur = std::io::Cursor::new(buf);
        let back: StatusResponse = read_msg(&mut cur).unwrap();
        assert_eq!(back.item_count, 1234);
        assert_eq!(back.last_event_id, 99);
        assert_eq!(back.last_modified, 1700);
    }
}
```

- [ ] **Step 2: 跑确认失败**

Run: `cargo test -p ipc search_and_status_roundtrip`
Expected: 编译失败。

- [ ] **Step 3: 实现**（把旧 `struct Request` 替换为 enum，新增 `StatusResponse`）

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Search { query: String, mode: Mode, case_sensitive: bool, limit: usize },
    Status,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    pub item_count:    u64,
    pub last_event_id: u64,
    pub last_modified: i64,
}
```

- [ ] **Step 4: 跑 ipc 测试确认通过**

Run: `cargo test -p ipc`
Expected: PASS（daemon/cli 暂编译失败，下一 task 修）。

- [ ] **Step 5: 提交**

```bash
git add crates/ipc/src/lib.rs
git commit -m "feat(ipc): Request 改 enum(Search/Status) + StatusResponse"
```

---

### Task 10: daemon 处理 `Status` + 维护 `last_modified`

**Files:**
- Modify: `crates/daemon/src/run.rs`（watcher 回调更新时间戳；把时间戳传入 server）
- Modify: `crates/daemon/src/server.rs`（match Request 分流）

**Interfaces:**
- Consumes: `ipc::Request::{Search,Status}`、`ipc::StatusResponse`、`core::Index`（条目数）、`SaveState`/共享 `last_event_id`。
- Produces: server 对 `Status` 回 `StatusResponse`，对 `Search` 行为同 P0。

- [ ] **Step 1: 在 run.rs 增加共享 `last_modified`**

在 `SaveState` 旁新增一个 `Arc<AtomicI64>`（或扩展 `SaveState` 加 `last_modified`），watcher 回调里在 `mark_dirty()` 处同时 `store(now_unix_secs)`。`now_unix_secs` 用 `std::time::SystemTime::now().duration_since(UNIX_EPOCH)`。把该 `Arc` 与 index 一并传给 server 监听循环。

- [ ] **Step 2: 改 serve_request 分流**

```rust
pub fn serve_request<S: Read + Write>(
    stream: &mut S,
    index: &Arc<RwLock<core::Index>>,
    last_event_id: &Arc<std::sync::atomic::AtomicU64>,
    last_modified: &Arc<std::sync::atomic::AtomicI64>,
) -> std::io::Result<()> {
    match ipc::read_msg::<_, ipc::Request>(stream)? {
        ipc::Request::Search { query, mode, case_sensitive, limit } => {
            // ……同 P0：search_hits → FileItem → 分批 SearchResponse……
        }
        ipc::Request::Status => {
            let count = {
                let g = index.read().expect("index RwLock poisoned");
                g.live_count() as u64
            };
            let resp = ipc::StatusResponse {
                item_count: count,
                last_event_id: last_event_id.load(std::sync::atomic::Ordering::SeqCst),
                last_modified: last_modified.load(std::sync::atomic::Ordering::SeqCst),
            };
            ipc::write_msg(stream, &resp)?;
        }
    }
    Ok(())
}
```

> 需要 `core::Index::live_count()`：返回 `entries.len() - (tombstoned 为 true 的个数)`。在 core 加该方法并加一个单测（tombstone 后计数下降）。`serve_request` 的调用点（run.rs 监听循环）相应传入两个 `Arc`。

- [ ] **Step 3: 测试**

- core：`live_count_excludes_tombstoned`（建几个 entry，remove_subtree 后断言计数）。
- daemon：构造内存 stream（仿现有 server 测试），写 `Request::Status`，读回 `StatusResponse`，断言 `item_count` 等于 `live_count()`。

Run: `cargo test -p core live_count_excludes_tombstoned && cargo test -p daemon`
Expected: PASS。

- [ ] **Step 4: 提交**

```bash
git add crates/core/src/lib.rs crates/daemon/src
git commit -m "feat(daemon): 处理 Status 请求并维护 last_modified"
```

---

### Task 11: cli 适配 `Request::Search`

**Files:**
- Modify: `crates/cli/src/lib.rs:request_from_args`

- [ ] **Step 1: 改实现**

```rust
pub fn request_from_args(args: &Args) -> ipc::Request {
    ipc::Request::Search {
        query: args.query.clone(),
        mode: args.mode,
        case_sensitive: args.case_sensitive,
        limit: args.limit,
    }
}
```

更新 `request_mapping_tests` 两个测试：构造后用 `match` 解 `Request::Search { .. }` 断言字段。

- [ ] **Step 2: 跑确认通过**

Run: `cargo test --workspace`
Expected: PASS。

- [ ] **Step 3: 提交**

```bash
git add crates/cli/src/lib.rs
git commit -m "feat(cli): 适配 Request::Search 枚举变体"
```

---

### Task 12: Swift Kit 适配 Request enum + `status()` + `StatusModel`

**Files:**
- Modify: `ui/Sources/MacEverythingKit/WireTypes.swift`（请求编码改外部标签 + `StatusResponse`）
- Modify: `ui/Sources/MacEverythingKit/DaemonClient.swift`（新增 `status()`）
- Create: `ui/Sources/MacEverythingKit/StatusModel.swift`
- Modify: `ui/Sources/MacEverythingChecks/`（编码自检 + StatusModel 自检）

**Interfaces:**
- Produces: 请求编码为 `{"Search":{query,mode,case_sensitive,limit}}`；`struct StatusResponse: Decodable { itemCount; lastEventId; lastModified }`（CodingKeys 映射 `item_count`/`last_event_id`/`last_modified`）；`FileQuerying.status() throws -> StatusResponse`；`@MainActor @Observable StatusModel`（`itemCount: UInt64`、`lastModified: Date?`、`reachable: Bool`，`start()`/`stop()` 轮询）。

- [ ] **Step 1: 写失败自检（请求编码）**

```swift
func checkSearchRequestEncodesExternallyTagged() {
    let req = SearchRequest(query: "x", mode: "Substr", case_sensitive: false, limit: 10)
    let data = try! JSONEncoder().encode(WireRequest.search(req))
    let obj = try! JSONSerialization.jsonObject(with: data) as! [String: Any]
    check(obj["Search"] != nil, "externally tagged Search key")
}
func checkStatusResponseDecodes() {
    let json = #"{"item_count":1234,"last_event_id":9,"last_modified":1700}"#.data(using: .utf8)!
    let s = try! JSONDecoder().decode(StatusResponse.self, from: json)
    check(s.itemCount == 1234 && s.lastModified == 1700, "status fields")
}
```

- [ ] **Step 2: 实现 WireTypes 增补**

```swift
/// 与 Rust `ipc::Request` 外部标签编码对齐。
public enum WireRequest: Encodable {
    case search(SearchRequest)
    case status
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: DynamicKey.self)
        switch self {
        case .search(let r): try c.encode(r, forKey: DynamicKey("Search"))
        case .status:        // 单元变体序列化为字符串 "Status"
            var s = encoder.singleValueContainer(); try s.encode("Status")
        }
    }
    struct DynamicKey: CodingKey {
        var stringValue: String; init(_ s: String) { stringValue = s }
        init?(stringValue: String) { self.stringValue = stringValue }
        var intValue: Int? { nil }; init?(intValue: Int) { nil }
    }
}

public struct StatusResponse: Decodable, Sendable {
    public let itemCount: UInt64
    public let lastEventId: UInt64
    public let lastModified: Int64
    enum CodingKeys: String, CodingKey {
        case itemCount = "item_count", lastEventId = "last_event_id", lastModified = "last_modified"
    }
}
```

> 注意 Rust serde 对**单元变体** `Status` 默认序列化为字符串 `"Status"`，对**结构体变体** `Search{...}` 序列化为 `{"Search":{...}}`。上面的 `encode` 已分别处理。`DaemonClient` 发送搜索时改用 `WireRequest.search(...)`，状态用 `WireRequest.status`。

- [ ] **Step 3: DaemonClient.status()**

新增方法：连接 socket → `write_msg(WireRequest.status)` → 读一帧 `StatusResponse` → 返回；连接失败抛 `DaemonError.notRunning`。`FileQuerying` 协议补 `func status() throws -> StatusResponse`，`StubClient` 给可配置返回值。

- [ ] **Step 4: StatusModel**

```swift
import Foundation
import Observation

@MainActor @Observable
public final class StatusModel {
    public var itemCount: UInt64 = 0
    public var lastModified: Date?
    public var reachable: Bool = false
    private let client: any FileQuerying
    private var timer: Task<Void, Never>?
    public init(client: any FileQuerying) { self.client = client }

    public func start(intervalMs: Int = 2000) {
        stop()
        timer = Task { [weak self] in
            while !Task.isCancelled {
                await self?.poll()
                try? await Task.sleep(for: .milliseconds(intervalMs))
            }
        }
    }
    public func stop() { timer?.cancel(); timer = nil }

    func poll() async {
        let client = self.client
        let result: StatusResponse? = await Task.detached { try? client.status() }.value
        if let s = result {
            itemCount = s.itemCount
            lastModified = Date(timeIntervalSince1970: TimeInterval(s.lastModified))
            reachable = true
        } else {
            reachable = false
        }
    }
}
```

StatusModel 自检：用 `StubClient` 返回固定 `StatusResponse`，调用 `await poll()`，断言 `itemCount`/`reachable`；再让 stub 抛错，断言 `reachable == false`。

- [ ] **Step 5: 跑自检确认通过**

Run: `cd ui && swift run MacEverythingChecks`
Expected: 退出码 0。

- [ ] **Step 6: 提交**

```bash
git add ui/Sources
git commit -m "feat(ui-kit): 适配 Request enum 编码 + status() + StatusModel"
```

---

### Task 13: Kit 纯逻辑——`KindClassifier` / `SortComparator` / `ScopePrefix`

**Files:**
- Create: `ui/Sources/MacEverythingKit/Filters.swift`
- Modify: `ui/Sources/MacEverythingChecks/`（三组自检）

**Interfaces:**
- Produces:
  - `enum Kind { case all, documents, images, folders, code, apps }`；`func KindClassifier.kind(of: FileItem) -> Kind` 与 `func matches(_ item: FileItem, _ filter: Kind) -> Bool`。
  - `enum SortOrder { case name, date, size }`；`func SortComparator.sorted(_ items: [FileItem], by: SortOrder) -> [FileItem]`。
  - `enum Scope { case everywhere, thisMac, iCloud, documents, downloads, desktop }`；`func ScopePrefix.matches(_ item: FileItem, _ scope: Scope, home: String) -> Bool`。

- [ ] **Step 1: 写失败自检**

```swift
func checkKindClassifier() {
    check(KindClassifier.kind(of: fi("/a/x.png")) == .images, "png→images")
    check(KindClassifier.kind(of: fi("/a/x.rs")) == .code, "rs→code")
    check(KindClassifier.kind(of: fi("/a/App.app", dir: true)) == .apps, "app bundle")
    check(KindClassifier.kind(of: fi("/a/dir", dir: true)) == .folders, "dir→folders")
    check(KindClassifier.kind(of: fi("/a/x.pdf")) == .documents, "pdf→documents")
    check(KindClassifier.matches(fi("/a/x.png"), .all), "all matches everything")
}
func checkSortComparator() {
    let items = [fi("/b", size: 1, mtime: 30), fi("/a", size: 3, mtime: 10), fi("/c", size: 2, mtime: 20)]
    check(SortComparator.sorted(items, by: .name).map(\.path) == ["/a","/b","/c"], "by name")
    check(SortComparator.sorted(items, by: .size).map(\.size) == [3,2,1], "by size desc")
    check(SortComparator.sorted(items, by: .date).map(\.mtime) == [30,20,10], "by date desc")
}
func checkScopePrefix() {
    let home = "/Users/me"
    check(ScopePrefix.matches(fi("/Users/me/Documents/a.txt"), .documents, home: home), "documents prefix")
    check(!ScopePrefix.matches(fi("/Users/me/Downloads/a.txt"), .documents, home: home), "not documents")
    check(ScopePrefix.matches(fi("/anything"), .everywhere, home: home), "everywhere always")
}
// 工厂： func fi(_ p: String, size: UInt64 = 0, mtime: Int64 = 0, dir: Bool = false) -> FileItem
```

- [ ] **Step 2: 实现 Filters.swift**

```swift
import Foundation

public enum Kind: Equatable { case all, documents, images, folders, code, apps }

public enum KindClassifier {
    static let imageExt: Set<String> = ["png","jpg","jpeg","gif","heic","tiff","bmp","webp","svg"]
    static let codeExt:  Set<String> = ["rs","swift","py","js","ts","c","cpp","h","hpp","go","rb","java","sh","toml","json","yaml","yml"]
    static let docExt:   Set<String> = ["pdf","txt","md","doc","docx","pages","rtf","key","ppt","pptx","xls","xlsx","csv"]

    public static func kind(of item: FileItem) -> Kind {
        let name = (item.path as NSString).lastPathComponent
        let ext = (name as NSString).pathExtension.lowercased()
        if item.isDir { return ext == "app" ? .apps : .folders }
        if ext == "app" { return .apps }
        if imageExt.contains(ext) { return .images }
        if codeExt.contains(ext) { return .code }
        if docExt.contains(ext) { return .documents }
        return .documents // 其它归 Documents 兜底
    }
    public static func matches(_ item: FileItem, _ filter: Kind) -> Bool {
        filter == .all || kind(of: item) == filter
    }
}

public enum SortOrder: Equatable { case name, date, size }

public enum SortComparator {
    public static func sorted(_ items: [FileItem], by order: SortOrder) -> [FileItem] {
        switch order {
        case .name: return items.sorted {
            ($0.path as NSString).lastPathComponent.localizedCaseInsensitiveCompare(
                ($1.path as NSString).lastPathComponent) == .orderedAscending }
        case .date: return items.sorted { $0.mtime > $1.mtime }   // 新→旧
        case .size: return items.sorted { $0.size > $1.size }     // 大→小
        }
    }
}

public enum Scope: Equatable { case everywhere, thisMac, iCloud, documents, downloads, desktop }

public enum ScopePrefix {
    public static func prefix(_ scope: Scope, home: String) -> String? {
        switch scope {
        case .everywhere: return nil
        case .thisMac:    return "/"
        case .iCloud:     return home + "/Library/Mobile Documents"
        case .documents:  return home + "/Documents"
        case .downloads:  return home + "/Downloads"
        case .desktop:    return home + "/Desktop"
        }
    }
    public static func matches(_ item: FileItem, _ scope: Scope, home: String) -> Bool {
        guard let p = prefix(scope, home: home) else { return true }
        // 与 daemon 一致按 NFC 比较；路径已是 NFC，直接前缀比对。
        return item.path == p || item.path.hasPrefix(p.hasSuffix("/") ? p : p + "/")
    }
}
```

- [ ] **Step 3: 跑自检确认通过**

Run: `cd ui && swift run MacEverythingChecks`
Expected: 退出码 0。

- [ ] **Step 4: 提交**

```bash
git add ui/Sources
git commit -m "feat(ui-kit): KindClassifier/SortComparator/ScopePrefix 纯逻辑 + 自检"
```

---

### Task 14: SearchModel 接入 scope/kind/sort

**Files:**
- Modify: `ui/Sources/MacEverythingKit/SearchModel.swift`
- Modify: `ui/Sources/MacEverythingChecks/SearchModelChecks.swift`

**Interfaces:**
- Produces: `SearchModel` 新增 `scope: Scope = .everywhere`、`kindFilter: Kind = .all`、`sortOrder: SortOrder = .name`；新增只读派生 `var filteredResults: [FileItem]`（对 `results` 依次 scope→kind→sort）。`home` 由 `FileManager.default.homeDirectoryForCurrentUser.path` 注入（可在 init 传参以便自检）。

- [ ] **Step 1: 写失败自检**

```swift
func checkFilteredResultsAppliesScopeKindSort() async {
    let stub = StubClient(items: [
        fi("/Users/me/Documents/b.txt", size: 1, mtime: 10),
        fi("/Users/me/Documents/a.png", size: 2, mtime: 20),
        fi("/Users/me/Downloads/c.txt", size: 3, mtime: 30),
    ])
    let m = SearchModel(client: stub, debounceMs: 0, home: "/Users/me")
    m.query = "x"; await m.awaitCurrentSearch()
    m.scope = .documents; m.kindFilter = .documents; m.sortOrder = .name
    check(m.filteredResults.map(\.path) == ["/Users/me/Documents/b.txt"], "scope+kind+sort")
}
```

- [ ] **Step 2: 实现**

`SearchModel` 加属性与 `home`（init 默认 `FileManager.default.homeDirectoryForCurrentUser.path`），并：

```swift
public var scope: Scope = .everywhere
public var kindFilter: Kind = .all
public var sortOrder: SortOrder = .name

public var filteredResults: [FileItem] {
    let scoped = results.filter { ScopePrefix.matches($0, scope, home: home) }
    let kinded = scoped.filter { KindClassifier.matches($0, kindFilter) }
    return SortComparator.sorted(kinded, by: sortOrder)
}
```

- [ ] **Step 3: 跑自检确认通过**

Run: `cd ui && swift run MacEverythingChecks`
Expected: 退出码 0。

- [ ] **Step 4: 提交**

```bash
git add ui/Sources
git commit -m "feat(ui-kit): SearchModel 接入 scope/kind/sort 派生过滤"
```

---

### Task 15: 主窗口三栏（侧边栏 + 结果表 + 预览 + 状态栏）

**Files:**
- Create: `ui/Sources/MacEverythingUI/MainWindow.swift`
- Create: `ui/Sources/MacEverythingUI/Sidebar.swift`
- Create: `ui/Sources/MacEverythingUI/ResultTable.swift`
- Create: `ui/Sources/MacEverythingUI/PreviewPane.swift`（若 Task 8 已建则在此完善缩略图/元信息）
- Modify: `ui/Sources/MacEverythingUI/AppDelegate`（菜单/快捷键打开主窗口）

**Interfaces:**
- Consumes: `SearchModel`（`filteredResults`、`scope`、`kindFilter`、`sortOrder`）、`StatusModel`、`FileActions`、`KindClassifier`、`IconProvider`/`ThumbnailProvider`。

- [ ] **Step 1: 实现主窗口骨架**

```swift
import SwiftUI
import MacEverythingKit

struct MainWindow: View {
    @State private var model = SearchModel()
    @State private var status: StatusModel
    @State private var selected: FileItem.ID?
    init() { _status = State(initialValue: StatusModel(client: DaemonClient(socketPath: DaemonClient.defaultSocketPath()))) }

    var body: some View {
        VStack(spacing: 0) {
            toolbar.frame(height: 52)
            Divider()
            HStack(spacing: 0) {
                Sidebar(model: model).frame(width: 224)
                Divider()
                ResultTable(model: model, selected: $selected)
                Divider()
                PreviewPane(item: current).frame(width: 332)
            }
            Divider()
            statusBar.frame(height: 28)
        }
        .frame(minWidth: 1000, minHeight: 640)
        .background(GlassBackground(cornerRadius: 18))
        .tint(Color(hex: 0xbf5af2))
        .onAppear { status.start() }
        .onDisappear { status.stop() }
    }
    private var current: FileItem? { model.filteredResults.first { $0.id == selected } }
    private var toolbar: some View {
        HStack {
            TextField("Search", text: $model.query).textFieldStyle(.roundedBorder).frame(maxWidth: 360)
            Spacer()
            Picker("Sort", selection: $model.sortOrder) {
                Text("Name").tag(SortOrder.name); Text("Date").tag(SortOrder.date); Text("Size").tag(SortOrder.size)
            }.pickerStyle(.menu).frame(width: 160)
        }.padding(.horizontal, 14)
    }
    private var statusBar: some View {
        HStack {
            Circle().fill(status.reachable ? Color(hex: 0x30d158) : .gray).frame(width: 7, height: 7)
            Text(status.reachable ? "Index up to date · \(status.itemCount) items" : "守护进程未运行")
                .font(.system(size: 11)).foregroundStyle(.secondary)
            Spacer()
            Text("↩ Open   ⌘R Reveal   Space Quick Look   ⌘C Copy").font(.system(size: 11)).foregroundStyle(.tertiary)
        }.padding(.horizontal, 14)
    }
}
```

- [ ] **Step 2: Sidebar（LOCATIONS/KINDS 绑定 model.scope/kindFilter）**

用两个分组 `List`：LOCATIONS 行点击设 `model.scope`，KINDS 行点击设 `model.kindFilter`；选中行用 `.tint` 玻璃底高亮。（纯绑定，无新逻辑。）

- [ ] **Step 3: ResultTable（5 列 + 选中驱动预览 + 动作快捷键）**

用 `Table(model.filteredResults, selection: $selected)`，列 Name/Path/Size/Modified/Kind（Size 用 `ByteCountFormatter`，Modified 用 `Date(timeIntervalSince1970:)` + `.formatted`，Kind 用 `KindClassifier.kind(of:)`）。键位：↩ open、⌘R reveal、Space Quick Look、⌘C copyPath，全部走 `FileActions`/`QLPreviewPanel`。

- [ ] **Step 4: PreviewPane 完善**

`ThumbnailProvider`（Kit，新增）：`QLThumbnailGenerator` 异步取 16:10 缩略图，失败回退 `NSWorkspace.icon`。元信息（Where/Size/Created/Modified/Last opened/Dimensions）对选中项用 `URL.resourceValues(forKeys:)` 取（`.creationDateKey`、`.contentModificationDateKey`、`.fileSizeKey` 等）；Dimensions 对图片用缩略图/`NSImage` 尺寸。操作按钮：Open（`.borderedProminent`.tint 染色玻璃）+ Reveal + Quick Look/Copy Path/Copy。

- [ ] **Step 5: 打开主窗口的入口**

在 `AppDelegate` 加一个菜单项或 `⌘N`/Dock 菜单打开 `MainWindow`（用 `NSWindow` 承载 `NSHostingView(rootView: MainWindow())`）。

- [ ] **Step 6: 手验**

```bash
cd ui && bash scripts/make-app.sh && open build/MacEverythingUI.app
# daemon 在跑：打开主窗口 → 搜索 → 侧边栏切 LOCATIONS/KINDS → 切 Sort → 选中看预览 → ↩/⌘R/Space/⌘C
```
Expected: 三栏布局玻璃材质;过滤/排序即时生效;选中即预览;状态栏显示 "Index up to date · N items" 且绿点脉冲;daemon 未跑时状态栏提示未运行。

- [ ] **Step 7: 提交**

```bash
git add ui/Sources
git commit -m "feat(ui): 主窗口三栏 + 侧边栏过滤 + 结果表 + 预览 + 状态栏"
```

---

## Self-Review 记录（写计划者自查）

- **Spec 覆盖**：§3.1 结果元数据→Task 1-5；§3.2 Status→Task 9-10,12;§3.3 进度降级→Task 10(仅 count+time,无进度条),计划未承诺进度条 ✓;§4 打包→Task 6;§4.1 Kit→Task 5,12,13,14;§4.2 UI 外壳/热键/Spotlight/主窗口→Task 7,8,15;§4.3 Checks→各 Kit task 内;§5.1 Spotlight→Task 8;§5.2 主窗口→Task 15;§5.3 过滤链路→Task 14;§5.4 tokens→Task 8(GlassBackground/tint)+15;§6 测试→各 task TDD/Checks;§7 不在范围→未出现 Settings/Fuzzy/Regex 等 task ✓。
- **占位符**：UI task 因不可单测,采用「具体代码 + 手验」而非假单测,符合 spec「Views 只装配,逻辑沉 Kit」;无 TBD/TODO。Liquid Glass API 名标注「按 macOS 26 SDK 实际签名调整」是真实环境依赖,非占位。
- **类型一致**：`FileItem`(path/size/mtime/isDir)贯穿 Task 1/5/13/14;`Request::Search` 变体在 ipc(Task 9)/cli(Task 11)/daemon(Task 10)/Swift WireRequest(Task 12)一致;`live_count` 在 core(Task 10) 定义并被 daemon 使用;`filteredResults` Task 14 定义、Task 15 消费 ✓。
- **依赖顺序**：P0(1→5 后端先行→Swift)→P1(9→12→13→14→15);每 task 结束可独立测试/手验。
