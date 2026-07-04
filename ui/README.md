# MacEverythingUI

mac-everything 的原生 macOS 图形客户端（SwiftUI），作为 `mac-everything-daemon` 的 Unix socket 客户端。
提供两个入口：全局热键唤起的 **Spotlight 浮窗**，以及三栏布局的 **主窗口**。

## 构建 / 自检 / 打包

```bash
cd ui
swift build                      # 构建
swift run MacEverythingChecks    # 跑自检（进程内 FakeDaemon / StubClient，无需真实 daemon）
bash scripts/make-app.sh         # 打包 .app 到 build/MacEverythingUI.app
```

> **工具链要求**：编译含 SwiftUI 的 target 需要**完整 Xcode（或 Xcode-beta）**，
> 命令行工具（CommandLineTools）缺 SwiftUI 宏插件会报 `SwiftUIMacros ... not found`。
> 若 `xcode-select -p` 指向 CommandLineTools，用以下任一方式切换：
> ```bash
> sudo xcode-select -s /Applications/Xcode.app          # 永久
> # 或临时：DEVELOPER_DIR=/Applications/Xcode-beta.app/Contents/Developer swift build
> ```
> 纯逻辑的 `MacEverythingKit` / `MacEverythingChecks` 不用 SwiftUI 宏，无此要求。

## 运行

应用是**后台应用**（`LSUIElement=true`，无 Dock 图标），靠全局热键驱动，需打包成 `.app` 后启动
（全局热键要求进程被登记为正规 GUI app，`swift run` 裸跑热键不生效）：

```bash
open build/MacEverythingUI.app
```

先在另一个终端启动守护进程：

```bash
mac-everything-daemon
```

（首次需授予「完全磁盘访问权限」，否则索引不含受保护目录；见仓库根 `README.md`。）

## 用法

**Spotlight 浮窗**（主入口）：按 **⌥⌘Space** 唤起。

- 输入文件名片段即出结果（逐字即查，无防抖）。
- **↑↓** 移动选中，**↩** 打开，**⌘R** 在 Finder 定位，**空格** Quick Look，**⌘C** 拷路径。
- **esc** 或点窗外失焦即关闭；再次唤起会恢复上次的查询词与结果。

**主窗口**（深度浏览）：浮窗唤起后按 **⌘N** 打开。

- 左侧 Locations / Kinds 侧边栏过滤，顶部按 名称/日期/大小 排序。
- 右侧预览面板（缩略图 + 元信息 + Open/Reveal/Quick Look/Copy 操作）。

daemon 未运行时提示「守护进程未运行」；启动 daemon 后再改查询即恢复，无需重启 app。

## 说明

- 工程形态为 Swift Package（非 Xcode 工程），便于命令行构建与自检。
- 测试不用 XCTest/Testing，而用 `MacEverythingChecks` 断言式可执行 target：`swift run MacEverythingChecks` 跑全部自检，失败时退出码非 0。
- 线协议与 Rust `ipc` crate 严格一致，见 `docs/superpowers/specs/2026-06-25-swiftui-search-window-design.md`。
- `make-app.sh` 仅打包未签名/未公证的 `.app`，自用直接 `open` 即可；分发需自行签名公证。

## 结构

```
Sources/
├── MacEverythingKit/      库：WireTypes / DaemonClient / SearchModel / Filters / StatusModel（纯逻辑，可自检）
├── MacEverythingUI/       可执行：SwiftUI 视图 + @main
│   ├── Spotlight*.swift       浮窗：Panel / View / Session（状态保活）
│   ├── MainWindow*.swift      主窗口：三栏 + Sidebar / ResultTable / PreviewPane
│   └── GlobalHotKey.swift     ⌥⌘Space 全局热键（Carbon）
└── MacEverythingChecks/   可执行：断言式自检 + FakeDaemon / StubClient
```
