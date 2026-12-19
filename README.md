# Paper Local Connector

轻量本地连接器：把用户的个人电脑作为 Paper Chat 云端 Harness 的本地工具节点（`paper local`）。支持 **Windows**（单文件绿色版，窗口 + 系统托盘）与 **Linux**（终端交互式命令行，单可执行文件）。

## 平台特性

| | Windows | Linux |
| --- | --- | --- |
| 界面 | 原生 Win32 窗口、系统托盘、审批对话框 | 终端交互命令（无 GUI/托盘） |
| 可执行文件 | 单文件绿色版，静态 CRT，无需运行库或 WebView2 | 单可执行文件（`x86_64-unknown-linux-gnu`） |
| TLS | Windows Schannel（`native-tls`） | rustls + 内置 Mozilla 根证书（无 OpenSSL 依赖） |
| 令牌保存 | Windows DPAPI 加密的 `token.bin` | `token.bin`（JSON，`0600` 权限，仅当前用户可读） |
| 配置目录 | `%LOCALAPPDATA%\PaperConnector\` | `$XDG_CONFIG_HOME/paper-connector/`（默认 `~/.config/paper-connector/`） |
| 命令执行 | PowerShell（默认）或 `cmd` | `/bin/sh -c`（协议 `shell` 字段在 Linux 上统一映射到 POSIX sh） |
| 截屏 | GDI 截取主屏幕 | X11 `GetImage`（需要 `DISPLAY` 或 XWayland；原生 Wayland 不支持） |
| 遥测 | Win32 API | `/proc`、`/etc/os-release`、`statvfs` |
| 系统信息 | 注册表与 Win32 API | `/etc/os-release`、`/proc/sys/kernel/hostname` 等 |

## 功能特性

- **OAuth PKCE 登录**：打开浏览器授权后回传本地 `127.0.0.1` 回调；访问令牌与服务器地址绑定，切换服务器或退出登录时撤销旧令牌。Linux 上会同时把授权地址打印到终端，无桌面环境时可手动在浏览器打开。
- **三种权限模式**：
  - `approve`（Approve）：每一步本机操作都需在网页端或本机手动允许。
  - `auto`（Auto Mode）：在网页端的「本地电脑 → 权限模式」中选择审批模型并确认。模型结合本轮用户原文、操作系统、工作目录和完整操作参数进行判断，低风险或用户明确授权的操作可以执行。拒绝时直接把理由返回给执行模型调整方案，必要时由它停下来询问用户。审批按所选模型计费，模型可能误判。
  - `full_access`（Full Access）：不经确认直接执行服务端下发的本地命令、文件读写、图片读取与截屏。
- **权限延续**：Auto Mode 仅本次连接有效，断开后恢复逐步审批。其余模式按「服务器地址 + 账号」保存；每次启动、重连或重新登录后沿用上次的权限，首次连接或切换账号默认逐步审批。工作目录只用于解析相对路径，不限制可访问的文件。
- **实时遥测**：客户端每 5 秒上报 CPU、内存、磁盘与运行状态。
- **本地工具**：支持 `sysinfo`、`exec`、`read_file`、`write_file`、`edit_file`、`list_dir`、`search_files`、`read_image`、`screenshot`（接口见 [docs/PROTOCOL.md](docs/PROTOCOL.md)）。

## 构建

要求 Rust 稳定版工具链。Windows 需 `x86_64-pc-windows-msvc`；Linux 构建需要 C 编译器（`ring` 使用，无需 OpenSSL 开发包）。

Windows（在仓库根目录）：

```powershell
cargo test --locked
cargo rustc --locked --release -- -C target-feature=+crt-static
```

生成文件：`target\release\paper-connector.exe`（静态链接 CRT 的单文件绿色版）。

Linux：

```bash
cargo test --locked
cargo build --locked --release
```

生成文件：`target/release/paper-connector`。

## 使用

### Windows

1. 双击运行 `paper-connector.exe`（同一会话只允许单个实例）。
2. 确认服务器地址：默认 `https://paperagent.work`；本机测试可使用 `http://127.0.0.1:<port>`（也允许 `localhost`、`[::1]`），其他地址必须为 HTTPS，且不含路径、账号、查询参数或片段。
3. 点击登录，在浏览器中完成 OAuth 授权；客户端收到本地回调后自动保存令牌并连接服务端。
4. 在客户端窗口或网页端切换权限模式，并可设置解析相对路径所用的工作目录。关闭窗口后最小化到托盘驻留。

### Linux

```bash
./paper-connector
```

启动后在终端输入命令操作（不提供单实例限制）：

| 命令 | 说明 |
| --- | --- |
| `login` | 打开浏览器完成 OAuth 登录（同时打印授权地址） |
| `logout` | 退出登录、撤销令牌并删除本地令牌 |
| `reconnect` | 立即重连 |
| `mode approve` / `mode full` | 切换权限模式 |
| `y <call_id>` / `n <call_id>` | 允许 / 拒绝待审批请求（仅一个待审批时可省略 `call_id`） |
| `cancel` | 中止正在运行的本地操作 |
| `cwd <path>` | 修改工作目录 |
| `server <url>` | 修改服务器地址（需先 `logout`） |
| `status` | 打印状态、遥测与待审批请求 |
| `help` | 显示帮助 |
| `quit` | 退出程序 |

若标准输入被关闭（例如作为后台服务运行），程序会继续运行直到收到终止信号。截屏需要可用的 X11 显示（`DISPLAY`，或 Wayland 会话中的 XWayland）；否则截图操作返回错误，其余功能不受影响。

### 本地文件

| 文件 | 内容 |
| --- | --- |
| `config.json` | 服务器地址、权限模式及归属账号、工作目录、随机生成的设备 ID |
| `token.bin` | `[服务器地址, access_token]`：Windows 为 DPAPI 加密数据；Linux 为纯 JSON（`0600` 权限）；服务器地址不匹配时不会使用 |

退出登录会调用令牌撤销接口并删除本地令牌；切换服务器或重新登录前，旧令牌同样会被撤销。

## 与 Paper Center 的交互协议

连接器先用 OAuth 2.0（授权码 + PKCE）换取访问令牌，再通过携带 `Authorization: Bearer <token>` 的 WebSocket 与服务端双向通信。当前协议版本为 `2`，OAuth 客户端 ID 为 `paper-local-connector`，scope 为 `connector`。

| 用途 | 方法与地址 | 说明 |
| --- | --- | --- |
| 浏览器授权 | `GET {server}/oauth/authorize` | 授权码 + PKCE（S256），回调到临时 `http://127.0.0.1:<port>/callback` |
| 兑换令牌 | `POST {server}/api/v1/oauth-provider/token` | `application/x-www-form-urlencoded`，返回 JSON（含 `access_token`） |
| 撤销令牌 | `POST {server}/api/v1/oauth-provider/revoke` | JSON `{"token":"…","client_id":"paper-local-connector"}` |
| 实时连接 | `{ws(s)://server}/chat/api/connectors/local/ws` | WebSocket 升级请求，请求头携带 Bearer 令牌 |

消息类型、字段约束、本地工具参数、关闭码、超时/重连行为以及两平台的差异见 [docs/PROTOCOL.md](docs/PROTOCOL.md)。

## 自动化发布（GitHub Actions）

`.github/workflows/release.yml` 在推送任意 tag 时触发：

1. 在 `windows-latest` 与 `ubuntu-latest` 上分别运行 `cargo test --locked --target <target>`。
2. 构建 `x86_64-pc-windows-msvc`（`RUSTFLAGS=-C target-feature=+crt-static`，静态 CRT）与 `x86_64-unknown-linux-gnu` 发布版。
3. 生成以下发布文件并上传为 artifact，同时创建/更新对应的 GitHub Release 并附带 `SHA256SUMS.txt`：
   - `paper-connector-<tag>-windows-x86_64.exe`
   - `paper-connector-<tag>-linux-x86_64`

`<tag>` 中的 `/` 会被替换为 `-`。

## 安全说明

- `approve` 模式下每一步本机操作都需要网页端或本机确认；只有用户将模式切换为 `full_access` 后才会自动执行。
- `full_access` 模式允许服务端无需二次确认执行任意命令与读写文件，请仅在信任的服务端与账号上使用。
- 访问令牌与服务器地址绑定；Windows 使用 DPAPI 加密，Linux 使用仅当前用户可读的 `0600` 文件（未接入系统密钥环）。除本机回环地址测试外，连接只使用 HTTPS/WSS。
- 遥测仅上报 CPU、内存、磁盘、开机时长与当前活动调用数；`hello` 上报主机名、用户名、系统版本、架构与工作目录。
- 连接器不保存对话、命令输出或文件内容；输出文本与图片仅通过当前 WebSocket 返回服务端。

## 项目结构

```text
src/main.rs            程序入口与 Windows 单实例控制
src/ui.rs              Windows Win32 窗口、托盘与审批界面
src/ui_linux.rs        Linux 终端交互界面
src/ws.rs              WebSocket 连接、重连与消息分发
src/protocol.rs        协议常量与消息结构
src/oauth.rs           OAuth PKCE 登录与令牌撤销（跨平台）
src/tools.rs           本地工具实现（exec / 文件 / 图片 / 截屏）
src/sysinfo.rs         平台信息接口转发
src/sysinfo_windows.rs Windows 系统信息与遥测
src/sysinfo_linux.rs   Linux 系统信息与遥测（/proc、statvfs、os-release）
src/procfs.rs          Linux 文本解析与 X11 像素转换（跨平台单元测试）
src/config.rs          配置与令牌存储（DPAPI / 0600 文件）
src/state.rs           界面共享状态
docs/PROTOCOL.md       与 Paper Center 的交互协议
.github/workflows/release.yml  tag 触发的双平台发布工作流
```
