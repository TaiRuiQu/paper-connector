# 与 Paper Center 的交互协议

本文档描述 Paper Local Connector（Windows 与 Linux 客户端）与 Paper Center 服务端之间的公开交互协议，供客户端实现、联调与审计参考。内容只覆盖连接器所依赖的外部接口与线上消息，不涉及服务端内部实现。两个平台使用完全相同的线上协议，差异仅在本地实现（见第 9 节）。

## 1. 常量与约定

| 名称 | 值 |
| --- | --- |
| 协议版本（`protocol`） | `2` |
| OAuth `client_id` | `paper-local-connector` |
| OAuth `scope` | `connector` |
| OAuth 回调地址 | `http://127.0.0.1:<随机端口>/callback`（原生客户端，允许任意回环端口） |
| WebSocket 路径 | `/chat/api/connectors/local/ws` |
| 消息编码 | WebSocket 文本帧，单个 UTF-8 JSON 对象，以 `type` 区分 |
| 客户端版本字段 | `connector_version`，取自 `Cargo.toml` 的包版本 |

服务器地址会先被规范化：必须为 HTTPS origin（本机测试允许 `http://localhost`、`http://127.0.0.1`、`http://[::1]`），不能包含路径、账号、查询参数或片段，并去掉末尾斜杠。所有接口都基于该地址拼接。

## 2. 登录与令牌（OAuth 2.0 授权码 + PKCE）

### 2.1 授权请求

1. 客户端监听 `127.0.0.1:0` 取得临时端口，生成随机 `code_verifier`（32 字节随机数，base64url 无填充）和同样格式的 `state`；`code_challenge = base64url(SHA-256(code_verifier))`（无填充）。
2. 客户端用系统默认浏览器打开：

```text
GET {server}/oauth/authorize
  ?client_id=paper-local-connector
  &redirect_uri={percent_encode("http://127.0.0.1:<port>/callback")}
  &response_type=code
  &code_challenge={code_challenge}
  &code_challenge_method=S256
  &scope=connector
  &state={state}
```

3. 用户在浏览器完成授权确认后，服务端重定向到 `redirect_uri`：成功时携带 `code` 与 `state`；用户拒绝时携带 `error`（例如 `access_denied`）与 `state`。
4. 客户端在 180 秒内等待回调。只处理路径以 `/callback?` 开头的请求，其他请求返回 `404` 后继续等待；收到回调后先校验 `state`，不一致则登录失败。客户端向浏览器返回一个简单结果页。

### 2.2 兑换访问令牌

```text
POST {server}/api/v1/oauth-provider/token
Content-Type: application/x-www-form-urlencoded

grant_type=authorization_code
&client_id=paper-local-connector
&redirect_uri={与授权请求相同的 redirect_uri}
&code={code}
&code_verifier={code_verifier}
```

- 客户端不跟随 HTTP 重定向，超时 20 秒。
- 成功（2xx）响应为 JSON，至少包含 `access_token`（字符串）；其他字段忽略。
- 失败（非 2xx）响应若为 JSON，可包含 `message` 或 `error` 字符串，客户端用于显示错误；解析失败时显示通用错误。

### 2.3 撤销令牌

```text
POST {server}/api/v1/oauth-provider/revoke
Content-Type: application/json

{"token":"<access_token>","client_id":"paper-local-connector"}
```

客户端不跟随重定向、超时 5 秒、忽略响应结果。用于用户退出登录以及替换旧令牌时。

### 2.4 本地令牌保存

- Windows：`%LOCALAPPDATA%\PaperConnector\token.bin`，内容为 JSON 数组 `[server_origin, access_token]` 经 Windows DPAPI（`CryptProtectData`，`CRYPTPROTECT_UI_FORBIDDEN`）加密后的数据。
- Linux：`$XDG_CONFIG_HOME/paper-connector/token.bin`（默认 `~/.config/paper-connector/token.bin`），内容为明文 JSON 数组 `[server_origin, access_token]`，文件权限 `0600`（仅当前用户可读，不接入系统密钥环）。

只有保存的 `server_origin` 与当前配置的服务器地址一致时才会加载令牌；握手返回 401 时客户端会删除本地令牌。

## 3. WebSocket 连接

### 3.1 握手

- URL：把服务器地址开头的 `https://` 替换为 `wss://`（或 `http://` → `ws://`），再拼接 `/chat/api/connectors/local/ws`。
- 请求头：`Authorization: Bearer <access_token>`。
- 连接超时 15 秒。
- HTTP 升级被拒绝时的客户端行为：

| HTTP 状态 | 客户端行为 |
| --- | --- |
| `401` | 显示错误、停止重连、清除本地令牌 |
| `403` | 显示错误、停止重连、保留本地令牌（等待用户在网页端确认账号状态后重新连接） |
| 其他失败 | 进入重连退避 |

重连退避：第 n 次失败后等待 `2^min(n, 4)` 秒，即 1、2、4、8、16、16… 秒（上限 16 秒）；重连等待期间可由本地命令（登录、退出、重连、修改配置等）提前结束。收到 `welcome` 后失败计数清零。

### 3.2 启动握手（`hello` → `welcome`）

1. 连接建立后，客户端必须在 10 秒内发送 `hello`，否则服务端以 `4002` 关闭连接。
2. 服务端检查 `protocol` 是否等于 `2`。不匹配时先发送 `error` 消息，再以 `4001` 关闭。
3. 校验通过后服务端返回 `welcome`。同一账号同时只允许一个活动连接：新连接建立时服务端向旧连接发送 `disconnect`，并以 `4003` 关闭旧连接。
4. 客户端在收到 `welcome` 之前只接受 `welcome`、`error`、`disconnect` 三种消息。收到 `welcome` 后标记为已连接，并记录当前账号。
5. 客户端在 `hello.mode` 中固定填写 `approve`；如果本地为该「服务器 + 账号」保存的模式是 `full_access`，收到 `welcome` 后会紧接着发送 `mode_changed` 恢复权限。

示例：

```json
{
  "type": "hello",
  "protocol": 2,
  "supports_auto": true,
  "device_id": "8f14e45fceea167a5a36dedd4bea2543",
  "hostname": "DESKTOP-TEST",
  "username": "alice",
  "os_version": "Windows 11 Pro",
  "arch": "x86_64",
  "cwd": "C:\\Users\\alice",
  "connector_version": "1.0.1",
  "mode": "approve",
  "telemetry": {
    "cpu_percent": 12.5,
    "memory_used_bytes": 4000000000,
    "memory_total_bytes": 16000000000,
    "disk_free_bytes": 100000000000,
    "disk_total_bytes": 500000000000,
    "uptime_seconds": 3600,
    "active_calls": 0
  }
}
```

```json
{"type":"welcome","user":{"id":"user-1","name":"Alice"},"server_time":1765000000000}
```

### 3.3 心跳与保活

- 客户端每 5 秒发送一条 `telemetry` 消息；每次发送前检查距离上次收到服务端消息是否超过 45 秒，超过则主动断开并重连。
- 服务端每 15 秒发送 WebSocket `ping` 控制帧，客户端必须回复 `pong`（标准 WebSocket 库会自动回复；客户端代码也会处理 `Ping` 消息）；长时间无 `pong` 时服务端会终止该连接。
- 客户端收到 `Ping` 时回复相同负载的 `Pong`。

### 3.4 断开与重连

- 收到 `disconnect`：记录原因、停止自动重连，等待用户操作。
- 收到 `error`：显示错误、停止自动重连。
- 其他关闭（网络错误、服务端关闭等）：清理待审批与运行中调用，按 3.1 的退避策略重连。
- 用户退出登录、主动重连或重新登录时，客户端关闭当前连接并清理状态。

## 4. 客户端 → 服务端消息

所有消息均为 JSON 对象，`type` 为消息类型。服务端会忽略无法解析或不满足字段约束的消息。

### 4.1 `hello`

| 字段 | 类型 | 约束 |
| --- | --- | --- |
| `protocol` | number | 固定为 `2` |
| `device_id` | string | 1–128 字符，本机随机生成并持久化 |
| `hostname` | string | 1–256 |
| `username` | string | 1–256 |
| `os_version` | string | 1–256 |
| `arch` | string | 1–64 |
| `cwd` | string | 1–1024，当前工作目录配置 |
| `connector_version` | string | 1–64 |
| `supports_auto` | boolean | 可选，仅支持本次连接模型审批的客户端发送 `true` |
| `mode` | string | `approve` 或 `full_access`；客户端初次握手固定发送 `approve` |
| `telemetry` | object | 可省略；见 4.2，客户端总会携带 |

### 4.2 `telemetry`

```json
{"type":"telemetry","telemetry":{"cpu_percent":12.5,"memory_used_bytes":4000000000,"memory_total_bytes":16000000000,"disk_free_bytes":100000000000,"disk_total_bytes":500000000000,"uptime_seconds":3600,"active_calls":0}}
```

`telemetry` 字段约束：`cpu_percent` 为 0–100 的数字；`memory_used_bytes`、`memory_total_bytes`、`disk_free_bytes`、`disk_total_bytes`、`uptime_seconds` 为非负数；`active_calls` 为 0–256 的整数（客户端本地正在执行的操作数）。

### 4.3 `mode_changed`

```json
{"type":"mode_changed","mode":"full_access"}
```

在本地切换权限模式，或收到服务端 `set_mode` / 在 `welcome` 后恢复已保存权限时发送。

Auto Mode 需原样回传 `set_mode` 中的 `review_id`，例如 `{"type":"mode_changed","mode":"auto","review_id":"r1"}`。切换到其他模式后立即清除该标识。

以下字段由平台提供且必须为非空：`hostname`、`username`、`os_version`、`arch`。Windows 取自 Win32 API 与注册表；Linux 取自 `/proc/sys/kernel/hostname`、`USER`/`LOGNAME`、`/etc/os-release`（回退 `/proc/sys/kernel/osrelease`）与编译目标架构。

### 4.4 `approval_decision`

```json
{"type":"approval_decision","call_id":"c1","decision":"approve"}
```

`call_id` 1–128 字符；`decision` 为 `approve` 或 `deny`。用于在本机响应当前待审批请求（Windows 为客户端窗口按钮，Linux 为终端命令 `y <call_id>` / `n <call_id>`）。

### 4.5 `tool_result`

```json
{
  "type": "tool_result",
  "call_id": "c1",
  "success": true,
  "text": "connector_ok",
  "exit_code": 0,
  "image": {"data": "<base64>", "mime": "image/png"}
}
```

| 字段 | 类型 | 约束 / 说明 |
| --- | --- | --- |
| `call_id` | string | 1–128 |
| `success` | boolean | 操作是否成功 |
| `text` | string | 文本结果；服务端接收上限 1,000,000 字符，返回给模型前截断到 64,000 字符 |
| `exit_code` | number \| null | 可省略；主要为 `exec` 的进程退出码 |
| `image` | object | 可省略；`{data, mime}`，`data` 为 base64（≤11,000,000 字符），`mime` ≤100 字符 |

服务端只接受 `image/png`、`image/jpeg`、`image/webp`、`image/gif` 四种图片 MIME，其余图片会被丢弃。服务端接受的最大 WebSocket 负载为 16 MiB。

## 5. 服务端 → 客户端消息

### 5.1 `welcome`

```json
{"type":"welcome","user":{"id":"user-1","name":"Alice"},"server_time":1765000000000}
```

`user.id` 用于按账号隔离保存的权限模式，`user.name` 用于界面显示；`server_time` 为 Unix 毫秒时间戳（客户端当前不使用）。

### 5.2 `error`

```json
{"type":"error","message":"协议版本不匹配：客户端为 1，服务端为 2。请下载最新版客户端。"}
```

客户端显示 `message` 并停止重连。

### 5.3 `set_mode`

```json
{"type":"set_mode","mode":"approve"}
```

请求切换权限模式。客户端把模式保存到配置并回复 `mode_changed`，同时在界面提示。

启用 Auto Mode 时，服务端要求客户端已在 `hello` 声明 `supports_auto`，然后发送：

```json
{"type":"set_mode","mode":"auto","review_model":"sdk:provider:model","review_id":"r1"}
```

两个附加字段均须非空。客户端显示审批模型，并在本次连接内保存标识。服务端收到匹配的回执后才启用审批。重选模型会更换标识，重连后恢复逐步审批。

### 5.4 `approval_request`

```json
{
  "type": "approval_request",
  "call_id": "c1",
  "action": "exec",
  "input": {"command": "dir", "shell": "powershell"},
  "summary": "PowerShell: dir"
}
```

仅在 `approve` 模式下由服务端发送。客户端将请求加入待审批列表并在界面展示 `summary`；用户点击允许/拒绝后发送 `approval_decision`，**不会**在本地直接执行操作，而是等待服务端返回 `approval_resolved`，以避免与网页端拒绝、取消或超时竞争。

审批请求在 180 秒内未处理时，服务端会下发 `approval_resolved`（`decision: "deny"`）。网页端也可能直接拒绝并下发同样的消息。

### 5.5 `approval_resolved`

```json
{"type":"approval_resolved","call_id":"c1","decision":"approve","by":"web"}
```

服务端对审批请求的最终裁定：

- `decision` 为 `approve`：如果该 `call_id` 仍在客户端的待审批列表中，客户端开始执行该操作并返回 `tool_result`。
- `decision` 为 `deny`：客户端丢弃该待审批请求，不执行任何操作。
- `by` 为 `web` 或 `desktop`，仅作参考；未知或已处理的 `call_id` 被忽略。

### 5.6 `tool_request`

```json
{
  "type": "tool_request",
  "call_id": "c2",
  "action": "read_file",
  "input": {"path": "notes.txt"},
  "summary": "读取文件 notes.txt"
}
```

`full_access` 只执行不带 `review_id` 的请求。`auto` 只执行额外携带当前 `review_id` 的请求。标识绑定本次模式选择，用于避免过期授权；它并非模型判定的密码学证明，客户端仍信任服务端。模式或标识不匹配时（包括 `approve`），客户端拒绝执行并返回：

```json
{"type":"tool_result","call_id":"c2","success":false,"text":"Approval required. Retry in approve mode."}
```

### 5.7 `cancel_call`

```json
{"type":"cancel_call","call_id":"c2"}
```

要求中止正在运行的操作。对于 `exec`，客户端会终止整个进程树（Windows 使用 `taskkill /F /T /PID`；Linux 向其进程组发送 `SIGKILL`）并返回失败的 `tool_result`；文件类等同步操作无法中途打断，会继续返回结果。待审批阶段的取消改由 `approval_resolved`（`deny`）表达。

### 5.8 `disconnect`

```json
{"type":"disconnect","reason":"该账号已在另一台设备上建立新的本地连接。"}
```

客户端显示 `reason`，停止自动重连。

## 6. 操作（`action`）与参数

服务端下发的 `action` 取值与 `input` 结构如下。每个 `input` 都是严格 JSON 对象，服务端在发送前已按此校验并拒绝未知字段；连接器对缺失或类型错误的字段返回失败结果。

路径约定：绝对路径直接使用；相对路径以连接器配置的工作目录（`cwd`）为基准解析。工作目录只影响相对路径解析，不限制可访问的文件范围。

### 6.1 `sysinfo`

无参数（`{}`）。返回 JSON 字符串：

```json
{"hostname":"…","username":"…","os_version":"…","arch":"…","cwd":"…","telemetry":{"cpu_percent":0,"memory_used_bytes":0,"memory_total_bytes":0,"disk_free_bytes":0,"disk_total_bytes":0,"uptime_seconds":0,"active_calls":0}}
```

### 6.2 `exec`

| 字段 | 约束 | 默认值 |
| --- | --- | --- |
| `command` | string，1–32,000 字符，必填 | — |
| `shell` | `powershell` 或 `cmd` | `powershell` |
| `cwd` | string，1–1024 字符；必须为已存在目录 | 配置的工作目录 |
| `timeout_ms` | 整数，1,000–300,000 | 60,000 |

- Windows：默认使用 PowerShell（`powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command`，并在命令前拼接 UTF-8 输出编码设置）；`shell: "cmd"` 时使用 `cmd.exe /d /s /c <command>`。子进程不显示窗口。
- Linux：无论 `shell` 字段为何值，均通过 `/bin/sh -c <command>` 执行（协议 v2 的服务端校验仍只会发送 `powershell` 或 `cmd`；Linux 客户端将其统一映射为 POSIX sh）。
- 返回文本为 stdout；有 stderr 时追加 `[stderr]` 段。stdout 与 stderr 各自最多保留 60,000 字节，超出部分追加 `...[output truncated]`。
- 正常结束时 `exit_code` 为进程退出码，`success` 是否为零退出码；无输出时为 `(exit code N, no output)`。
- 超时或被取消时终止整个进程树（Windows 使用 `taskkill /F /T /PID`；Linux 向独立进程组发送 `SIGKILL`），`success: false`，不返回 `exit_code`，文本附带已有输出。

### 6.3 `read_file`

| 字段 | 约束 | 默认值 |
| --- | --- | --- |
| `path` | string，1–1024，必填 | — |
| `offset` | 整数 ≥0，字符偏移 | 0 |
| `limit` | 整数，1–50,000，最多返回字符数 | 20,000 |

只读取 ≤16 MiB 的普通 UTF-8 文本文件。结果按字符切片；若后面仍有内容，末尾追加 `[More available at offset {next} of {total} chars]`。

### 6.4 `write_file`

| 字段 | 约束 |
| --- | --- |
| `path` | string，1–1024，必填 |
| `content` | string，≤512,000 字符，必填 |

自动创建父目录并覆盖写入 UTF-8 文本；成功文本为 `Wrote {bytes} bytes to {path}`。

### 6.5 `edit_file`

| 字段 | 约束 | 默认值 |
| --- | --- | --- |
| `path` | string，1–1024，必填 | — |
| `old_text` | string，1–200,000 字符，必填 | — |
| `new_text` | string，≤200,000 字符，必填 | — |
| `replace_all` | boolean | `false` |

不允许空 `old_text`。`old_text` 未找到时报错；未设置 `replace_all` 且匹配多次时报错并提示匹配次数；结果文件不得超过 16 MiB。成功文本为 `Updated {path} ({count} replacement(s))`。

### 6.6 `list_dir`

| 字段 | 约束 | 默认值 |
| --- | --- | --- |
| `path` | string，1–1024 | 配置的工作目录 |
| `depth` | 整数，1–4 | 1 |

按名称排序输出，目录显示为 `[dir] name/`，文件显示为 `name (size B)`，按层级缩进两空格；最多 400 行，超出时追加 `... (truncated)`。空目录返回 `(empty directory: {path})`。

### 6.7 `search_files`

| 字段 | 约束 | 默认值 |
| --- | --- | --- |
| `pattern` | string，1–500，必填，按字面子串匹配 | — |
| `path` | string，1–1024 | 配置的工作目录 |
| `glob` | string，1–200，文件名过滤 | 空（全部） |
| `max_results` | 整数，1–200 | 50 |

递归搜索最多 8 层，跳过 `.git`、`node_modules`、`target`，仅检查 ≤2 MiB 的可读 UTF-8 文件；命中行截断到 240 字符，格式为 `path:line: text`。无结果返回 `No matches found.`。`glob` 为 `*.ext` 时按扩展名匹配，否则按文件名包含关系匹配。

### 6.8 `read_image`

| 字段 | 约束 |
| --- | --- |
| `path` | string，1–1024，必填 |

读取 ≤25 MiB 的图片文件，支持 png、jpg、jpeg、webp、gif、bmp。宽或高超过 1600 时按比例缩小（Triangle 滤镜）。原扩展名为 png/webp/gif 且 PNG 编码后不超过 4 MiB 时返回 `image/png`，否则编码为 JPEG 返回 `image/jpeg`。`text` 为 `Read image {path} ({width}x{height}).`（原始尺寸），图片放在 `image` 字段。

### 6.9 `screenshot`

- Windows：用 GDI 截取主屏幕。
- Linux：通过 X11 的 `GetImage`（`ZPixmap`）截取根窗口，要求可用的 `DISPLAY`（或 Wayland 会话中的 XWayland），并假定根窗口位深为 32bpp；无 X11 显示或位深不支持时返回失败结果，不影响其他功能。

两平台都会在宽或高超过 1600 时按比例缩小，再编码为 JPEG 放入 `image` 字段；`text` 为 `Captured primary screen ({width}x{height}).`。

### 6.10 `status`

`status` 不会下发给连接器：它由服务端直接根据当前连接状态、设备信息与待审批数量返回。WebSocket 上不会出现 `action` 为 `status` 的 `approval_request` 或 `tool_request`。

## 7. 调用流程

### 7.1 `approve` 模式

```text
服务端                              连接器
  | -- approval_request(call_id) ----> | 加入待审批列表，界面提示
  |                                    | 用户点击允许/拒绝
  | <------- approval_decision ------- |   （或用户在网页端操作）
  |                                    |
  | -- approval_resolved(decision) --> | 以服务端裁定为准
  | <---------- tool_result ---------- | decision=approve 时执行并返回
```

审批超时 180 秒，服务端发送 `approval_resolved`（`deny`）。同一时刻可有多个待审批调用；每个 `call_id` 唯一。服务端对每个连接最多允许 8 个并发进行中的调用。

### 7.2 `full_access` 模式

```text
服务端                              连接器
  | -- tool_request(call_id) --------> | 直接执行
  | <---------- tool_result ---------- |
```

运行中的调用若收到 `cancel_call`，`exec` 会终止进程树并返回失败结果；服务端也会在操作超时（请求的 `timeout_ms` 加 15 秒宽限）后发送 `cancel_call`。

### 7.3 `auto` 模式

网页端选择审批模型后，服务端逐项审查 `status` 以外的操作。只有风险低或用户明确授权时才发送带 `review_id` 的 `tool_request`。拒绝、超时或异常时，服务端将失败原因返回给执行模型，不下发本机操作或人工审批请求。用户仍可从客户端切换回其他模式。

## 8. 关闭码与限制

### 8.1 WebSocket 关闭码

| 关闭码 | 含义 |
| --- | --- |
| `4001` | 协议版本不匹配（之前会收到 `error` 消息） |
| `4002` | 连接后 10 秒内未收到 `hello` |
| `4003` | 连接被同一账号的新连接替换，或账号授权已失效（之前可能收到 `disconnect` 消息） |

### 8.2 限制汇总

| 项目 | 值 |
| --- | --- |
| 单账号活动连接数 | 1（新连接替换旧连接） |
| 服务端 WebSocket 负载上限 | 16 MiB |
| 连接后发送 `hello` 的时限 | 10 秒 |
| 心跳 | 服务端每 15 秒 `ping`；客户端每 5 秒 `telemetry`，45 秒无入站消息则重连 |
| 审批超时 | 180 秒 |
| 单连接并发调用上限 | 8 |
| 工具结果文本长度 | 服务端接收 ≤1,000,000 字符，下发前截断到 64,000 字符 |
| 工具结果图片 | base64 ≤11,000,000 字符；MIME 仅 png/jpeg/webp/gif |
| `exec` 输出 | stdout 与 stderr 各 60,000 字节 |
| 文件读写 | 文本文件 ≤16 MiB；`write_file` 内容 ≤512,000 字符 |
| 图片读取 | 文件 ≤25 MiB；输出最长边 1600 像素 |

## 9. 平台差异

线上协议与消息格式在 Windows 与 Linux 上完全一致，差异仅在本地实现：

| 项目 | Windows | Linux |
| --- | --- | --- |
| 交互界面 | Win32 窗口、托盘、审批对话框 | 终端命令（`y <call_id>` / `n <call_id>` 审批） |
| 可执行文件 | 单文件绿色版（静态 CRT） | 单可执行文件（`x86_64-unknown-linux-gnu`） |
| TLS | Schannel（`native-tls`） | rustls + 内置 Mozilla 根证书 |
| 令牌保存 | `%LOCALAPPDATA%\PaperConnector\token.bin`，DPAPI 加密 | `$XDG_CONFIG_HOME/paper-connector/token.bin`（默认 `~/.config/paper-connector/token.bin`），明文 JSON，`0600` 权限 |
| 配置保存 | `%LOCALAPPDATA%\PaperConnector\config.json` | `$XDG_CONFIG_HOME/paper-connector/config.json`（默认 `~/.config/paper-connector/config.json`） |
| 浏览器打开 | `ShellExecuteW` | 依次尝试 `xdg-open`、`gio open`，并始终把授权 URL 打印到终端 |
| `exec` Shell | PowerShell（默认）或 `cmd` | `/bin/sh -c` |
| 截屏 | GDI 主屏幕 | X11 根窗口（需要 `DISPLAY` 或 XWayland，32bpp） |
| 遥测与系统信息 | Win32 API、注册表 | `/proc/stat`、`/proc/meminfo`、`/proc/uptime`、`statvfs`、`/etc/os-release` |
| 单实例限制 | 单实例互斥量 | 无（同一账号多开时由服务端「新连接替换旧连接」处理） |

## 10. 范围说明

本协议只定义连接器与服务端之间的认证、连接与工具调用契约。服务端如何校验账号状态、授权策略以及其他内部实现不属于本文档范围；连接器仅依据 HTTP `401`/`403`、`error`/`disconnect` 消息与关闭码处理结果。
