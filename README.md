# mac-everything

macOS 上类似 Windows「Everything」的极速文件名搜索工具。

由一个常驻**守护进程**（`mac-everything-daemon`）维护一份全盘文件名内存索引，并通过 FSEvents 实时增量更新；一个瘦客户端 **CLI**（`everything`）通过本地 Unix socket 向它发起查询、毫秒级返回结果。

---

## 功能

- **极速文件名搜索**：在内存索引上做子串/通配匹配，查询毫秒级返回。
- **实时索引**：守护进程用 macOS FSEvents 监听文件系统变化，增量更新索引（无需重新全盘扫描）。
- **快照持久化**：索引定期（默认每 60s）和退出时序列化到磁盘；重启时加载快照 + FSEvents 重放离线期间的变化，快速就绪。快照损坏时自动退化为全盘重扫，不会崩溃。
- **匹配语义**：
  - 默认对**文件名**（不含路径）做**大小写不敏感的子串匹配**。
  - `-g` 开启 **glob 通配**（`*` 任意串、`?` 单字符）。
  - `-i` 切换为**大小写敏感**。
  - Unicode 文件名统一按 NFC 规范化匹配（解决 APFS 的 NFD「看着一样搜不到」问题）。
- **可配置索引范围**：通过 `config.toml` 自定义要索引的根目录与排除规则。
- **权限检测**：守护进程启动时检测是否缺少「完全磁盘访问权限」，缺失则在 stderr 给出指引（不会中止）。
- **优雅退出**：收到 `SIGINT`/`SIGTERM` 时先落盘快照再退出。

> 暂不支持：文件**内容**搜索、正则、按整路径/大小/时间过滤（这些是后续扩展方向）。

---

## 安装部署

### 前置条件
- macOS
- Rust 工具链（`rustc` / `cargo` 1.95+，edition 2021）

### 编译

```bash
cd /Users/gtouck/project/everything
cargo build --release
```

产物：
- 守护进程：`target/release/mac-everything-daemon`
- CLI：`target/release/everything`

可选：把两个二进制拷到 PATH 目录，方便直接调用：

```bash
cp target/release/mac-everything-daemon target/release/everything /usr/local/bin/
```

### 授予「完全磁盘访问权限」（索引全盘所需）

打开 **系统设置 > 隐私与安全性 > 完全磁盘访问权限**，添加 `mac-everything-daemon` 二进制（或运行它的终端 App）。
否则受 TCC 保护的目录（桌面、文稿、下载、邮件等）会被静默跳过，索引不完整。

### 启动守护进程

前台运行（占用当前终端，`Ctrl-C` 优雅退出）：

```bash
mac-everything-daemon
```

首次启动会做一次全盘扫描（数十秒级，取决于文件数量），之后转入实时增量。

可选——用 launchd 让它登录时自动后台启动。新建 `~/Library/LaunchAgents/com.mac-everything.daemon.plist`：

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>com.mac-everything.daemon</string>
    <key>ProgramArguments</key>
    <array><string>/usr/local/bin/mac-everything-daemon</string></array>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
</dict>
</plist>
```

加载：

```bash
launchctl load ~/Library/LaunchAgents/com.mac-everything.daemon.plist
```

### 查询

守护进程在运行时，用 CLI 查询：

```bash
everything "report"
```

---

## 命令

### 守护进程 `mac-everything-daemon`

无参数。运行后持续维护索引并在 socket 上服务，直到收到 `SIGINT`/`SIGTERM`（退出前自动落盘）。

### CLI `everything`

```
everything <query> [-g] [-i] [-n <N>]
```

| 参数 | 说明 | 默认 |
|---|---|---|
| `<query>` | 查询串（位置参数，对文件名匹配） | 必填 |
| `-g`, `--glob` | 使用 glob 通配（`*`、`?`）而非子串 | 关（子串匹配） |
| `-i`, `--case-sensitive` | 大小写敏感 | 关（大小写不敏感） |
| `-n`, `--limit <N>` | 最多输出多少条结果 | `1000` |

结果按每行一个绝对路径输出到 stdout，方便管道处理。
连不上守护进程时，在 stderr 提示「daemon not running」并以非零状态码退出。

**示例：**

```bash
everything "main.rs"                 # 文件名含 main.rs（大小写不敏感）
everything "*.pdf" -g                # glob：所有 .pdf
everything "Report" -i               # 大小写敏感
everything "todo" -n 50              # 最多 50 条
everything ".log" -g | xargs ls -lh  # 配合管道使用（注意 glob 写法见下）
```

> 提示：`-g` 下 `report*` 表示「以 report 开头」，`*.pdf` 表示「以 .pdf 结尾」。匹配的是**文件名段**，不是整条路径。

---

## 图形客户端（可选）

除 CLI 外，仓库 `ui/` 下提供一个最小的原生 macOS 搜索窗口（SwiftUI），作为 daemon 的另一个客户端。

```bash
cd ui
swift run MacEverythingUI   # 需 mac-everything-daemon 已在运行
```

边打字边搜、`Glob`/`Aa` 开关、双击在 Finder 中显示。详见 `ui/README.md`。

---

## 配置文件

路径：`~/Library/Application Support/mac-everything/config.toml`

- **文件不存在 → 使用默认配置**（不是错误）。
- **文件格式错误 → 守护进程启动报错退出**（请修正后重启）。
- 覆盖语义为**整体替换**：你在 config 里给出某项，就用你的值**完全替换**该项默认值（不是追加合并）。未给出的项保留默认。

同一目录下另有两个由守护进程管理的文件（**无需手动编辑**）：
- `snapshot.bin` —— 索引快照
- `mac-everything.sock` —— CLI 与守护进程通信的 Unix socket

### 可配置项

| 键 | 类型 | 含义 | 默认值 |
|---|---|---|---|
| `roots` | 路径数组 | 要索引的根目录 | `["/"]` |
| `exclude_prefixes` | 路径数组 | 排除的路径前缀（按路径分量边界匹配，`/dev` 排除 `/dev/null` 但不排除 `/development`） | `["/System", "/dev", "/.Spotlight-V100", "/.fseventsd", "/private/var/folders"]` |
| `exclude_names` | 字符串数组 | 排除的目录/文件**基名** | `[".Trashes"]` |

### 示例 `config.toml`

只索引家目录和某个挂载盘，并增加排除项（注意：写了 `roots` 就完全替换默认的 `["/"]`，写了 `exclude_*` 同理完全替换默认排除清单）：

```toml
roots = ["/Users/gtouck", "/Volumes/Data"]

exclude_prefixes = [
    "/System",
    "/dev",
    "/.Spotlight-V100",
    "/.fseventsd",
    "/private/var/folders",
    "/Users/gtouck/Library/Caches",
]

exclude_names = [".Trashes", "node_modules", ".git"]
```

改完配置后**重启守护进程**生效。

---

## 故障排查

- **`everything` 报 "daemon not running"**：守护进程没启动，或它崩溃了。先 `mac-everything-daemon` 起一个。
- **搜不到某些文件**：很可能是缺「完全磁盘访问权限」导致受保护目录被跳过，或被 `exclude_*` 排除。检查授权与配置。
- **索引不全 / 刚建的目录里的文件搜不到**：FSEvents 是目录级的增量；极少数情况下新建目录的内容要到该目录再次发生变化时才补全，重启守护进程做一次全盘扫描即可修复。
- **首次启动慢**：首次是全盘扫描；之后靠快照 + 增量，启动很快。
