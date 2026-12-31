# 部署和回滚

首次部署按以下顺序操作。已有实例升级时，先记下 `current` 指向的目录，再执行[发布与验收](#发布与验收)。

| 步骤 | 需要确认 |
| --- | --- |
| [构建与并行验证](#构建与并行验证) | 目标机能运行二进制，候选版通过回环检查 |
| [运行配置](#运行配置) | 监听地址、TLS、公开地址、配置文件和资源上限 |
| [请求设置](#请求设置) | 客户端能否覆盖配置、和风主机和[可信代理](#可信代理) |
| [systemd 与原子切换](#systemd-与原子切换) | 服务账号、发布权限、验收和[回滚](#回滚) |
| [日志与故障排查](#日志与故障排查) | 按请求编号定位失败阶段，确认脱敏状态 |

## 构建与并行验证

在目标 Linux 主机上构建，或先确认构建机的 glibc ABI 与目标机兼容。从仓库根目录运行以下命令。验证脚本使用模拟上游，依赖和检查范围见[发布二进制验收](compatibility.md#发布二进制)。

```sh
cargo build --locked --release
python3 scripts/verify-release.py target/release/weatherkit
```

要与现有服务并行验证，可在空闲的回环端口启动候选版。以下示例使用明文 HTTP，运行前确认环境中未设置 `SOCKET_PATH`。

```sh
HOST=127.0.0.1 PORT=18792 HTTP2=false target/release/weatherkit
```

在另一个终端检查首页和模块，再用获准的天气请求核对 Apple 响应和供应商来源。

```sh
curl --fail --silent --show-error --output /dev/null http://127.0.0.1:18792/
curl --fail --silent --show-error --output /dev/null http://127.0.0.1:18792/modules/WeatherKit.sgmodule
```

也可改用独立的 Unix socket。验证 TLS 时使用独立证书，或由有权访问证书和密钥的部署流程传入。重放命令和响应存放在权限为 `0700` 的本地临时目录。

## 运行配置

### 配置文件位置

服务只在启动时读取配置。使用附带的 systemd 单元时，必须准备 [`/etc/weatherkit/weatherkit.env`](../deploy/weatherkit.env.example)。[JSON 设置文件](../deploy/settings.example.json)可选。

| 选择 | 服务读取的位置 | 发布和回滚时的行为 |
| --- | --- | --- |
| 未设置 `WEATHERKIT_CONFIG` | 可执行文件旁的 `settings.json`。缺少文件时使用内置默认值和环境变量 | 随版本目录切换 |
| 设置 `WEATHERKIT_CONFIG` | 指定的 JSON 文件。文件不存在或不可读时启动失败 | 指向固定外部文件时，各版本共用该文件 |

本地构建默认查找 `target/release/settings.json`。按下文安装后，默认路径为 `/opt/weatherkit/releases/current/settings.json`。若文件存在，可以查看其实际位置。

```sh
readlink -e /opt/weatherkit/releases/current/settings.json
```

`WEATHERKIT_DEPLOY_CONFIG` 由[发布脚本](#发布脚本参数)读取，用来复制文件。服务启动时使用哪个文件由 `WEATHERKIT_CONFIG` 决定。

### 监听与公开地址

**程序默认只在本机回环地址提供明文 HTTP/1.1，示例环境文件启用了 TLS。** 请按实际监听方式设置本机验收地址。

升级前若依赖默认的全网卡监听，请显式设置 `HOST`。同机反向代理可沿用回环地址。手机直连时指定服务所在网卡的 IP 并启用 TLS。容器需要监听所有 IPv4 网卡时设置 `HOST=0.0.0.0`，并限制可访问该端口的来源。

| 环境变量 | 程序默认值与行为 |
| --- | --- |
| `HOST`、`PORT` | `127.0.0.1:8787` |
| `SOCKET_PATH` | 未设置。指定后只监听 Unix socket，权限为 `0660` |
| `HTTP2` | `false`。设为 `true` 后启用 TLS，通过 ALPN 支持 h2 和 HTTP/1.1 |
| `TLS_CERT_FILE`、`TLS_KEY_FILE` | 证书和私钥路径。也可用 systemd 凭据目录中的 `tls-cert.pem`、`tls-key.pem` |
| `PUBLIC_ORIGIN` | 未设置时按请求 Host 或 HTTP/2 `:authority`、端口和协议生成地址。反向代理见[可信代理](#可信代理) |

服务端设置 `PUBLIC_ORIGIN` 后，首页、安装链接、二维码、文档、模块和内置供应商图标统一使用该地址。

入站 TLS 和 HTTPS 回源统一使用 rustls 的 AWS-LC 后端。TLS 1.3 优先支持混合密钥交换 `X25519MLKEM768`，并保留传统密钥交换及 TLS 1.2 兼容性。实际协商结果取决于双方支持的算法。

### 资源上限

| 环境变量 | 默认值 | 作用 |
| --- | ---: | --- |
| `MAX_REQUEST_BYTES` | 10 MiB | 入站请求正文大小 |
| `MAX_RESPONSE_BYTES` | 25 MiB | 回源网络正文及可解码的压缩正文展开后的大小 |
| `MAX_CONNECTIONS` | 1024 | 同时处理的入站连接数，包含 TLS 握手。满额时暂停接受新连接，直到已有连接释放名额 |
| `CONNECTION_IDLE_TIMEOUT_MS` | 60000 ms | 连接建立或 TLS 握手完成后开始计时。处理请求时暂停，最后一个请求处理完成或成功向连接写入数据时重新计时。HTTP/2 的所有流共用一个计时器 |
| `MAX_CONCURRENT_REQUESTS` | 128 | 读完正文后同时处理的请求数，`0` 关闭此阶段的限额 |
| `MAX_CONCURRENT_UPSTREAM_REQUESTS` | 512 | 同时进行的回源请求数，`0` 关闭限额 |
| `ALERT_REQUESTS_PER_MINUTE` | 300 | 单个进程每 60 秒允许的预警详情请求总数，须为正整数 |
| `ALERT_REQUESTS_PER_MINUTE_PER_IP` | 30 | 同一进程内每个客户端 IP 在同一时段的预警详情请求数，须为正整数 |
| `UPSTREAM_TIMEOUT_MS` | 5000 ms | 等待响应头和读取正文的超时 |

连接数和空闲超时必须为正整数。TLS 握手和 HTTP/1.1 请求头读取各有独立的 10 秒超时。连接上限与请求数上限分别生效，单条 HTTP/2 连接可以同时处理多个请求。

- **请求正文**。最多同时读取 16 份正文，每份限时 15 秒。`MAX_CONCURRENT_REQUESTS` 为 1 至 15 时，读取上限随之降低。读取和处理分别计数，无正文的请求直接进入处理阶段。任一阶段满额时，该阶段的新请求返回 503。
- **响应压缩**。排队和执行中的压缩任务占用 `MAX_CONCURRENT_REQUESTS` 的处理名额。客户端中途断开时，任务结束后再释放名额。设为 `0` 会同时关闭这项限制。
- **二维码**。首页与二维码图片共享生成名额，每个进程最多同时排队或执行 5 个任务。客户端取消请求后，任务完成才释放名额。满额时仍可使用缓存，需要新生成的请求返回 503 和 `Retry-After: 1`。
- **预警详情**。`/api/v1/weatherAlerts` 和带 `/weatherkit.apple.com` 前缀的入口共用两个限额，适用于 `module` 和 `hono`。每个固定的 60 秒窗口内，任一限额用尽即在回源前返回 429。`Retry-After` 表示距窗口重置的秒数。重启进程会清空计数。

客户端 IP 按[可信代理](#可信代理)规则确定。多个用户共用同一出口 IP 时共享该 IP 的限额。通过 Unix socket 连接且无法确定客户端 IP 时，所有此类请求共享一个 IP 限额。

## 请求设置

### 模式与覆盖顺序

`ARGUMENT_MODE` 默认为 `module`。下表从左到右依次覆盖。切换模式后需重启服务并在客户端更新模块。

| 模式 | 配置优先级，从低到高 |
| --- | --- |
| `module` | 内置默认值 → JSON 文件 → 供应商环境变量 → 本次请求 |
| `hono` | 内置默认值 → JSON 文件 → 供应商环境变量 |

从上游 v4.1.1 起，两种模式下的 JSON 数组都会整体替换原列表，**空数组也会生效**。省略字段可继承默认值。旧配置若用空数组占位，升级时请检查以下设置。

| `settings.json` 中的字段 | 设为 `[]` 的效果 |
| --- | --- |
| `DataSets` | 清空参与处理的天气数据集 |
| `Weather.Replace` | 清空替换天气的地区列表 |
| `AirQuality.Current.Index.Replace` | 清空触发指数替换的量表列表 |
| `AirQuality.Current.Pollutants.Units.Replace` | 清空污染物单位转换目标 |

**module 模式**允许客户端覆盖设置。非空 `$argument` 请求头优先于大写开头的查询配置，空头回退到查询参数。Token 留空时沿用服务端设置。

- 支持点分隔字段、逗号分隔列表、数字下标、`0`、`1`、`true` 和 `false`。
- 值中的等号写作 `%3D`。按上游规则，未经编码的等号之后的内容会被截断。
- 请求参数用字符串 `[]` 清空列表，例如 `DataSets=[]`。客户端也可传入 `DataSets=currentWeather` 覆盖服务端的空列表。
- 每次请求对生效的配置参数累计计算 1024 个路径段的预算。每访问一层消耗 1，数组跳过的空位逐个计入。重复赋值也计入。超出时返回 HTTP 400。

**hono 模式**沿用官方原生 Hono 入口的参数行为。首页、`/index.md` 和 `/llms.txt` 提供安装入口和只读的公开设置，省略使用文档。模块移除自定义参数，转发时保留 Apple 原始查询串。

### 供应商配置

| 环境变量 | 用途 |
| --- | --- |
| `QWEATHER_HOST` | 和风 API 主机，默认 `api.qweather.com`，对应 `API.QWeather.Host` |
| `QWEATHER_TOKEN`、`COLORFUL_CLOUDS_TOKEN`、`WAQI_TOKEN` | 和风、彩云、WAQI 的运行时凭据 |

彩云和和风在服务端与客户端均未提供令牌时使用官方内置值。公开设置和样本保留空凭据。默认令牌的验证方式见[兼容性审计](parity-audit.md#供应商主机与凭据)。

官方 `v4.1.1` 模块入口把未知预警供应商按和风网页处理。启用本站的彩云 CAP v3 转换时，在服务端 JSON 文件中将 `WeatherAlerts.Provider` 设为 `ColorfulCloudsV3CAP`，客户端沿用服务端配置。

### 和风主机迁移

按[和风公告](https://blog.qweather.com/changelog/250615-api-host/)，公共主机 `api.qweather.com` 将于 **2027 年 3 月 31 日**停止服务。请提前按[和风 API Host 文档](https://dev.qweather.com/docs/configuration/api-host/)从控制台复制专属主机名，并配置对应令牌。

1. 检查设置文件和环境变量。填写完整主机名，例如 `h2a9cf3mhs.xy.qweatherapi.com`。省略协议、端口和路径。
2. 检查客户端保存的主机名并更新旧模块。`module` 的公开文档显示服务端默认主机，支持参数的模块可用客户端设置覆盖它。
3. 若日志出现 `invalid-host` 或 `host-not-allowed`，检查主机格式和允许范围。域名忽略大小写，仅允许 `api.qweather.com` 和 `qweatherapi.com` 的一级或多级子域名，不接受裸域或通配符。

服务在调用和风 API 前才校验主机。主机为空、格式错误或不在允许范围时，仅跳过该次调用，按供应商不可用处理。服务仍能启动，旧模块的失效主机也不会导致整个请求返回 400。彩云、和风网页和 Apple 回源照常处理。

### 可信代理

`TRUST_PROXY` 默认关闭。**升级前请检查仅设置了 `TRUST_PROXY=true` 的实例。** TCP 连接还需显式指定可信代理地址。此前依赖 `CF-Connecting-IP` 的实例需要同时选择该头。

1. 在环境文件设置 `TRUST_PROXY=true`。将直接连接服务的代理地址写入 `Server.TrustedProxyIPs`，或用逗号分隔的 `TRUSTED_PROXY_IPS` 替换整个 JSON 列表。每项填写一个 IPv4 或 IPv6 地址。列表缺失或为空时，TCP 只使用连接对端地址和原始 Host、协议。
2. 在边缘代理覆盖外部传入的访客地址头、`X-Forwarded-Host` 和 `X-Forwarded-Proto`。后续可信代理按顺序追加实际对端地址。需要跨越多层代理时，把这些可信节点的地址都列入清单，并限制哪些节点可以直连源站。
3. 选择一个访客地址来源，重启服务。只有可信对端的转发头才生效。地址头缺失或解析失败时回退到直连对端。

| `CLIENT_IP_HEADER` | 配置要求与解析顺序 |
| --- | --- |
| `x-forwarded-for`（默认） | 从最右侧开始，跳过清单中的代理，取首个不受信任的地址。遇到无效地址即停止并回退。全链都可信时使用最左侧地址 |
| `cf-connecting-ip` | 仅当所有可信入口都能保证该头由 Cloudflare 或受控代理重写时启用。只接受单个有效地址，缺失或重复时直接回退 |

Unix socket 没有对端 IP。使用 `TRUST_PROXY=true` 且省略 IP 列表时，服务信任有权连接该 socket 的进程。请限制 socket 访问权限，让本机代理写入已核实的单个访客 IP。显式提供 IP 列表（含空列表）时，Unix socket 忽略转发头。

代理从本机回环地址连接时，可在 [settings.json](../deploy/settings.example.json) 顶层加入以下配置。

```json
{
  "Server": {
    "TrustedProxyIPs": ["127.0.0.1", "::1"]
  }
}
```

## systemd 与原子切换

### 首次准备

1. 创建 `weatherkit` 系统用户和同名组。准备 `/opt/weatherkit/releases`，确保发布账号可写、服务账号可遍历。
2. 将[环境文件示例](../deploy/weatherkit.env.example)复制到 `/etc/weatherkit/weatherkit.env` 并修改。按下表选择监听方式。
3. 安装 [weatherkit.service](../deploy/weatherkit.service)，运行 `systemctl daemon-reload`。服务从 `/opt/weatherkit/releases/current/weatherkit` 启动，状态目录为 `/var/lib/weatherkit`，运行目录 `/run/weatherkit` 由 systemd 创建。
4. 用非 root 发布账号运行脚本。准备 `flock`、`setfacl` 和 `curl`，HTTPS 检查需要 curl 支持 HTTP/2。账号需要 `sudo -n /usr/bin/systemctl restart weatherkit.service` 权限，首次发布失败时还需 `sudo -n /usr/bin/systemctl stop weatherkit.service` 权限。

| 监听方式 | 服务端准备 | 发布脚本设置 |
| --- | --- | --- |
| 示例 TLS | `HTTP2=true`。按单元的 `LoadCredential` 将证书和私钥放到 `/etc/weatherkit/tls/cert.pem` 和 `/etc/weatherkit/tls/key.pem` | 默认检查 `https://127.0.0.1:8787` |
| 明文 HTTP | `HTTP2=false`。若无 TLS 文件，移除单元对应的 `LoadCredential` 行并重载单元 | `WEATHERKIT_LOCAL_ORIGIN=http://127.0.0.1:8787` |
| Unix socket | 设置 `SOCKET_PATH=/run/weatherkit/weatherkit.sock`，确保发布账号有连接权限 | `WEATHERKIT_LOCAL_SOCKET` 填相同路径，本机 URL 的协议仍需匹配服务 |

### 发布脚本参数

以下变量传给 [scripts/deploy.sh](../scripts/deploy.sh)。脚本和 systemd 服务分别读取各自的环境，尤其要区分两处 `PUBLIC_ORIGIN` 的用途。

| 变量 | 脚本行为 |
| --- | --- |
| `WEATHERKIT_RELEASES` | 默认 `/opt/weatherkit/releases`，必须与单元的 `ExecStart` 匹配 |
| `WEATHERKIT_DEPLOY_CONFIG` | 安装时将指定文件复制到新版本目录，命名为 `settings.json` |
| `WEATHERKIT_LOCAL_ORIGIN` | 本机验收地址，默认 `https://127.0.0.1:8787` |
| `WEATHERKIT_LOCAL_CA` | 为本机 TLS 检查指定 CA 文件。未指定时本机探测跳过证书校验 |
| `WEATHERKIT_LOCAL_SOCKET` | 通过指定 Unix socket 执行本机检查 |
| `PUBLIC_ORIGIN` | 设置后额外检查公网首页，要求直接返回 HTTP 200 |
| `WEATHERKIT_POST_DEPLOY_CHECK` | 可选的可执行验收脚本，可用于核对获准的天气回源。退出码须为零 |

省略 `WEATHERKIT_DEPLOY_CONFIG` 时，脚本沿用上一版的 `settings.json`。首次发布或上一版没有该文件时跳过复制。要清空随版本发布的设置，传入内容为 `{}` 的 JSON 文件。

### 发布与验收

使用默认目录升级前，先在当前终端记录上一版目录名。首次部署跳过这一步。

```sh
previous=$(readlink /opt/weatherkit/releases/current)
```

按需替换示例域名和文件路径。无需公网检查、独立配置或验收钩子时，可去掉对应变量。

```sh
PUBLIC_ORIGIN=https://weather.example.com \
  WEATHERKIT_DEPLOY_CONFIG=/secure/path/settings.json \
  WEATHERKIT_POST_DEPLOY_CHECK=/secure/path/check-weatherkit \
  scripts/deploy.sh install target/release/weatherkit
```

发布脚本依次执行以下操作。

1. 持锁创建独立的 `release.XXXXXXXX` 目录。同一标签重复发布也会生成新目录。通过 ACL 赋予 `weatherkit` 组目录和二进制的读取、执行权限，以及设置文件的读取权限。
2. 原子切换 `current` 符号链接并重启服务。检查本机 HTTP/1.1 首页、模块和服务状态。HTTPS 监听还会核对 HTTP/2 协商结果。
3. 执行已配置的公网检查和验收钩子。通过后保留上一版目录。首次成功发布后可运行 `systemctl enable weatherkit.service` 设置开机启动。

### 回滚

切换后验收失败时，脚本会尝试恢复原链接并重启旧版本。首次发布没有旧版本可用，脚本会尝试停止服务，移除新建的链接和发布目录。

手动回滚时传入升级前记录的目录名。在同一终端使用以下命令，按需带上与发布时一致的本机地址、socket、公网检查和验收钩子。

```sh
scripts/deploy.sh rollback "$previous"
```

回滚同样执行验收。版本目录中的 `settings.json` 会一起切换，固定外部配置和 systemd 环境文件保持不变。

## 日志与故障排查

在 `/etc/weatherkit/weatherkit.env` 调整 `LOG_LEVEL` 和 `LOG_REDACT` 后重启服务。两项仅由服务端控制，模块和查询参数无法覆盖。

### 按请求定位

标准错误输出单行键值对。`time` 使用 UTC，`request_id` 在进程内串联请求、并发回源、数据处理和响应。实时查看日志，或将示例 PID 和请求编号替换为实际值。

```sh
journalctl -u weatherkit.service -o cat -f
journalctl -u weatherkit.service -o cat _PID=1234 | grep -F ' request_id=42 '
```

| 日志字段 | 如何判断 |
| --- | --- |
| `event=request` | 请求已完成。查看最终 HTTP 状态、服务耗时 `duration_ms` 和响应正文字节数 `bytes` |
| `failed=settings` | 配置校验阶段返回 400。结合 `source`、`field` 和 `reason` 定位 |
| `failed=inbound-body-concurrency`、`failed=inbound-concurrency` | 读取正文或处理请求的名额已满，返回 503 |
| `failed=alert-rate-limit` | 预警详情达到进程或客户端 IP 限额，返回 429。若多个用户同时受限，检查代理转发的客户端 IP |
| `source` | `header` 来自 `$argument`，`query` 来自查询参数，`server` 来自服务端配置 |
| `event=provider` | 单个供应商的处理结果。查找同一编号的 `event=request` 确认整次请求的状态 |

例如，下面这条日志表示因主机不在允许范围内，服务跳过了和风实况请求。

```text
time=2026-01-01T00:00:00.000Z level=WARN request_id=42 event=provider target=QWeather.WeatherNow field=API.QWeather.Host reason=host-not-allowed
```

### 常见原因

| `reason` | 排查方向 |
| --- | --- |
| `invalid-header-encoding` | 检查 `$argument` 中的非 ASCII 字符或控制字符 |
| `reserved-key`、`path-too-deep` | 参数名含保留键或路径超过 32 层。日志只显示可识别的字段前缀，无法识别时记为 `unknown` |
| `index-out-of-range` | 数组下标须为 0 至 127 |
| `argument-budget` | 生效的配置参数累计超过 1024 个路径段及数组空位，检查重复参数和跳号下标 |
| `invalid-type` | 检查指定字段的类型，例如字符串字段被写成了数组 |
| `invalid-host` | 和风主机必须为完整域名，省略协议、端口和路径 |
| `host-not-allowed` | 按[和风主机迁移](#和风主机迁移)检查允许范围 |

### 日志级别

默认 `LOG_LEVEL=WARN`。需要逐条访问摘要时使用 `INFO`。

| 级别 | 在上一级基础上增加的事件 |
| --- | --- |
| `OFF` | 关闭运行日志及访问摘要。启动或关闭失败时，进程退出前仍向标准错误报告原因 |
| `ERROR` | 请求最终返回 5xx、Apple 回源返回 5xx |
| `WARN` | 请求返回 4xx、配置校验失败、回源超时、供应商失败、协议解析或编码异常 |
| `INFO` | 服务启停、每次请求的完成摘要、回源结果、天气协议、选中的数据集、改写结果、预警来源与条数 |
| `DEBUG` | 天气请求开始、配置摘要、头部数量、正文大小、数据集处理分支、候选字段与条目数、预警匹配过程 |

旧值 `ALL` 和数字 `5` 均映射到 `DEBUG`。数字 `0` 至 `4` 依次对应表中的五档。

### 数据脱敏

默认 `LOG_REDACT=true`。日志使用固定路由标签，省略客户端地址、原始 URL、请求与响应头值、正文和完整配置。`LOG_REDACT` 只接受 `true` 或 `false`，其他值会导致启动失败。

**仅同时设置 `LOG_LEVEL=DEBUG` 和 `LOG_REDACT=false` 时，天气请求才会记录原始数据。** 入站、Apple 和供应商请求的 URL、头部、已读取的正文和生效配置可能包含精确坐标、IP、Token、Cookie 和认证信息。文本转义为单行，非 UTF-8 正文使用 Base64，成功解压的正文另行记录。站点资源只记录访问摘要。

首页、安装页、默认设置页、`/index.md`、`/llms.txt` 和五种模块说明会显示实例的脱敏状态。已导入客户端的模块需要更新后才能同步说明。
