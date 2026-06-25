# mac-everything 设计文档

- 日期：2026-06-25
- 状态：已确认设计，待编写实现计划
- 类型：自用 / 练手项目（macOS 上类 Windows "Everything" 的快速文件名搜索引擎）

## 1. 目标与定位

在 macOS 上实现一款类似 Windows "Everything" 的极速文件名搜索工具。

- **形态**：先做 CLI 引擎，核心稳固后再考虑套 GUI 前端。
- **索引策略**：完全自建——从全盘遍历到 FSEvents 增量更新，整条链路自己实现，不依赖 Spotlight。
- **语言**：Rust（练系统级性能编程；FSEvents / getattrlistbulk 走 FFI）。
- **优先级**：核心引擎（紧凑内存索引 + 快速搜索 + 可靠增量）是重点；分发、App Store 沙盒、权限引导 UX 等不在本项目范围（自用，手动授权一次 Full Disk Access 即可）。

### 非目标（YAGNI / 留待后续）

- 正则搜索、按整路径匹配、按大小/时间过滤（数据结构预留扩展空间，但首版不做）
- 文件**内容**搜索（只索引文件名/路径）
- GUI（首版只做 CLI；架构上 GUI 只是另一个连 socket 的前端）
- App Store 分发、签名/公证流程、权限引导向导

## 2. 背景：macOS 上的核心挑战

Windows 版 Everything 之所以极快，依赖两个 NTFS 专有机制，二者在 macOS 上都无直接对应物：

1. **无 MFT 等价物** —— APFS 不公开可批量读取的目录表，只能靠遍历建索引。用 `getattrlistbulk`（批量返回目录内所有条目属性）将初次全盘扫描压到几十秒级。
2. **无 USN 变更日志** —— macOS 只有 **FSEvents**：持久化、可按 event id 重放，但**仅精确到目录级**，且不区分具体动作（新增/删除/改名需自行 diff 推断）。
3. **权限墙（TCC）** —— 索引整盘需 Full Disk Access；本项目接受手动一次性授权。
4. **APFS 坑** —— firmlink（系统卷/数据卷分离会导致重复计数）、文件名 NFD 规范化（匹配前需统一规范化）。

## 3. 总体架构

Rust workspace；常驻 daemon + 瘦客户端 CLI，经 Unix domain socket 通信。

```
初次:   scanner (getattrlistbulk 全盘遍历) ─→ index (内存)
增量:   watcher (FSEvents) ─→ 重扫变动目录 ─→ diff ─→ 更新 index
持久:   index ──(定期 / 退出时)──→ snapshot.bin + last_event_id
查询:   cli ──unix socket──→ daemon ──search(index)──→ 结果流
```

### Crate 划分（职责单一、可独立测试）

| Crate     | 职责                                                     | 依赖         |
| --------- | -------------------------------------------------------- | ------------ |
| `core`    | 索引数据结构 + 搜索引擎（纯逻辑，无 IO）                  | 无           |
| `scanner` | `getattrlistbulk` FFI 全盘遍历，产出条目喂给 `core`       | `core`, libc |
| `watcher` | FSEvents FFI + 变动目录重扫 + diff                        | `core`, `scanner` |
| `persist` | 快照序列化/反序列化 + `last_event_id`                     | `core`       |
| `ipc`     | socket 协议定义（daemon 与 cli 共享）                     | serde        |
| `daemon`  | 编排上述模块，跑 socket 服务循环                          | 全部         |
| `cli`     | 解析命令、连 socket、打印结果                             | `ipc`        |

## 4. 模块设计

### 4.1 core —— 索引数据结构与搜索

仿 Everything 的紧凑设计：

- `Vec<Entry>`，`Entry { name_offset: u32, name_len: u16, parent_idx: u32, flags: u8 (dir/file), size: u64, mtime: i64 }`
- 所有文件名拼入连续的 `name_arena: Vec<u8>`（UTF-8，缓存友好、内存紧凑）
- **不存全路径**：靠 `parent_idx` 向上回溯目录链按需重建（百万级文件显著省内存）
- **搜索 = 对 name_arena 线性扫描**：
  - 子串：`memchr` 加速的大小写不敏感匹配（匹配前 NFC 规范化）
  - glob：编译成简单匹配器（`*`、`?`）
  - 默认仅匹配文件名段；路径过滤为后续扩展（parent 链已为其铺好路）
- 性能预期：百万条目单线程毫秒级；不足再按 arena 分片多线程。

### 4.2 scanner —— 初次全盘遍历

- `getattrlistbulk` 批量获取目录内所有条目的 name/type/size/mtime（比 `readdir`+`stat` 快约一个量级）
- 手写 FFI，先封装安全 wrapper
- 多线程：目录工作队列 + worker 池并行遍历
- 一次取全属性，避免逐文件 `stat`
- 遵守排除清单（见 4.6）

### 4.3 watcher —— FSEvents 增量

- 用 `fsevent-sys` + `core-foundation` 起 FSEvent stream 监听根目录
- FSEvents 仅到目录级：收到"某目录变更"→ 对该目录重跑 `getattrlistbulk` → 与索引中该目录现有条目做 **diff**，由 diff 推断新增/删除/改名（FSEvents 不提供具体动作）
- 持续记录 `last_event_id`，随快照一起持久化
- **重放**：daemon 启动加载快照后，用存下的 `last_event_id` 建 stream，FSEvents 补发离线期间变动目录，逐个重扫补差 → 几乎瞬间追平

### 4.4 persist —— 快照

- `bincode` 序列化 `Vec<Entry>` + `name_arena` + `last_event_id`
- 路径：`~/Library/Application Support/mac-everything/snapshot.bin`
- 时机：定时（如每 60s 有变动则写）+ daemon 优雅退出时
- 启动顺序：加载快照 → 起 watcher 从 `last_event_id` 重放；快照损坏/缺失则退化为全盘重扫

### 4.5 daemon + ipc

- Unix domain socket：`~/Library/Application Support/mac-everything/mac-everything.sock`
- 协议：**长度前缀 + JSON**（简单、易调试）
  - 请求：`{ query, mode: substr|glob, case_sensitive, limit }`
  - 响应：分批流式返回路径
- 并发：std 线程即可——watcher 线程 + socket accept 循环 + 共享 `RwLock<Index>`，不引入 async 运行时

### 4.6 cli

- `clap` 解析：`everything <query> [-g glob] [-i 大小写敏感] [-n limit]`
- 连不上 socket 时友好提示"daemon 未启动"（后续可加 `everything daemon start`）
- 输出纯路径列表，便于管道接 `xargs` 等

### 4.7 配置与排除清单

- TOML 配置：`~/Library/Application Support/mac-everything/config.toml`
- 默认排除：`/System`（避免 firmlink 重复）、`/dev`、`/.Spotlight-V100`、`/.fseventsd`、`/private/var/folders`（缓存）、`.Trashes`
- 支持用户自定义排除

## 5. macOS 专属坑的处理

- **Unicode**：存入与查询均规范化到 **NFC** 再比较，解决 APFS 的 NFD"看着一样搜不到"
- **firmlink**：排除 `/System` + 记录已访问 inode 防重复计数
- **权限**：缺 Full Disk Access 时遍历会静默跳过受保护目录 → daemon 启动时检测并提示前往"系统设置 > 隐私与安全性 > 完全磁盘访问权限"授权

## 6. 测试策略

- `core`（索引/搜索）：纯逻辑，单元测试全覆盖——TDD 主战场
- `scanner` / `watcher`：临时目录集成测试（建文件→扫→断言；改文件→等 FSEvents→断言 diff）
- `persist`：round-trip 测试（存→读→相等）

## 7. 开发顺序（每步可独立验证）

1. `core`：索引结构 + 子串/glob 搜索（纯内存，造假数据测）
2. `scanner`：getattrlistbulk 全盘遍历 → 喂进 core
3. `cli` + `daemon` + `ipc`：先做"一次性扫描后常驻查询"，打通端到端
4. `persist`：快照存取
5. `watcher`：FSEvents 增量 + diff
6. 重放 + 排除清单 + Unicode/权限打磨
7.（之后）正则、路径过滤、GUI 前端

## 8. 已确认的关键决策

| 决策点         | 选择                                       |
| -------------- | ------------------------------------------ |
| 项目性质       | 自用 / 练手                                |
| 交互形态       | 先 CLI 引擎，后续套 GUI                     |
| 索引来源       | 完全自建（遍历 + FSEvents 增量）           |
| 语言           | Rust                                       |
| 搜索语义       | 子串 + glob + 大小写开关，默认匹配文件名   |
| 进程模型       | 常驻 daemon + Unix socket                  |
| 重启恢复       | 快照持久化 + FSEvents 重放                 |
| 索引范围       | 全盘 + 默认排除清单                        |
