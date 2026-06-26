# MacEverythingUI

mac-everything 的原生 macOS 图形客户端（SwiftUI），作为 `mac-everything-daemon` 的 Unix socket 客户端。

## 构建 / 自检 / 运行

```bash
cd ui
swift build                      # 构建
swift run MacEverythingChecks    # 跑自检（进程内 FakeDaemon / StubClient，无需真实 daemon、无需 Xcode）
swift run MacEverythingUI        # 启动搜索窗口（需 daemon 已在跑）
```

## 打包 .app

打包出后台应用 `.app` 包（LSUIElement=true，即无 Dock 图标）：

```bash
cd ui
bash scripts/make-app.sh
```

脚本将 release 二进制与 `Info.plist` 打包到 `build/MacEverythingUI.app`，可直接分发或装入 `/Applications`。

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
- 测试不用 XCTest/Testing，而用 `MacEverythingChecks` 断言式可执行 target：`swift run MacEverythingChecks` 跑全部自检，失败时退出码非 0。
- 线协议与 Rust `ipc` crate 严格一致，见 `docs/superpowers/specs/2026-06-25-swiftui-search-window-design.md`。
- 本期未做 `.app` 打包 / 签名 / 公证；`swift run` 直接启动即可自用。

## 结构

```
Sources/
├── MacEverythingKit/      库：WireTypes / DaemonClient / SearchModel（纯逻辑，可自检）
├── MacEverythingUI/       可执行：SwiftUI 视图 + @main
└── MacEverythingChecks/   可执行：断言式自检 + FakeDaemon + StubClient
```
