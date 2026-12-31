# 部署和回滚

首次部署按以下顺序操作。已有实例升级时，先记下 `current` 指向的目录，再执行[发布与验收](#发布与验收)。

| 步骤 | 需要确认 |
| --- | --- |
| [构建与并行验证](#构建与并行验证) | 目标机能运行二进制，候选版通过回环检查 |
| [运行配置](#运行配置) | 命令行、JSON 文件、监听地址和反向代理 |
| [请求设置](#请求设置) | 服务端配置、和风主机和[可信代理](#可信代理) |
| [systemd 与原子切换](#systemd-与原子切换) | 服务账号、发布权限、验收和[回滚](#回滚) |
| [日志与故障排查](#日志与故障排查) | 按请求编号定位失败阶段，确认脱敏状态 |

## 构建与并行验证

在目标 Linux 主机上构建，或先确认构建机的 glibc ABI 与目标机兼容。从仓库根目录运行以下命令。验证脚本使用模拟上游，依赖和检查范围见[发布二进制验收](compatibility.md#发布二进制)。

```sh
cargo build --locked --release
python3 scripts/verify-release.py target/release/weatherkit
```

并行验证时，给候选版指定一个空闲端口，配置文件放在独立测试目录中。

```sh
candidate=$(mktemp)
printf '%s\n' '{"Server":{"Port":18792}}' > "$candidate"
target/release/weatherkit -c "$candidate"
```

在另一个终端检查首页和模块，再用获准的天气请求核对 Apple 响应和供应商来源。

```sh
curl --fail --silent --show-error --output /dev/null http://127.0.0.1:18792/
curl --fail --silent --show-error --output /dev/null http://127.0.0.1:18792/modules/WeatherKit.sgmodule
```

也可使用独立的 Unix socket。重放命令和响应存放在权限为 `0700` 的本地临时目录。

## 运行配置

### 配置文件位置

服务只在启动时读取 [JSON 配置](../deploy/settings.example.json)。`weatherkit --help` 显示用法，`weatherkit --version` 显示构建时的 Git 短提交 ID。后缀 `-dirty` 表示构建时有未提交的改动，`unknown` 表示构建时无法读取 Git 信息。

| 启动命令 | 配置位置 | 发布和回滚 |
| --- | --- | --- |
| `weatherkit` | 可执行文件旁的 `settings.json`，文件缺失时使用内置默认值 | 随版本目录切换 |
| `weatherkit -c 文件` 或 `weatherkit --config 文件` | 使用指定文件，路径相对于工作目录。文件不可读或 JSON 无效时启动失败 | 外部固定文件由不同版本共用 |

本地构建默认查找 `target/release/settings.json`。按下文安装后，默认路径为 `/opt/weatherkit/releases/current/settings.json`。若文件存在，可以查看其实际位置。

```sh
readlink -e /opt/weatherkit/releases/current/settings.json
```

仓库提供的 systemd 单元使用默认查找路径。`WEATHERKIT_DEPLOY_CONFIG` 是发布脚本复制 JSON 时使用的源文件路径。升级旧实例时，先把运行参数、日志设置和凭据迁入 JSON，再更新单元并重载 systemd。旧环境文件中的值不会自动迁移。

### 监听与公开地址

Rust 接受 HTTP/1.1。公网 HTTPS 由 Nginx、Caddy 或 Cloudflare Tunnel 等前置服务提供。以下为同机反代通过 IPv4 回环连接的最小配置。

```json
{
  "Server": {
    "Host": "127.0.0.1",
    "Port": 8787,
    "TrustedProxyIPs": ["127.0.0.1"]
  }
}
```

| `Server` 字段 | 默认值 | 用途 |
| --- | --- | --- |
| `Host`、`Port` | `127.0.0.1`、`8787` | TCP 监听地址和端口 |
| `SocketPath` | `null` | 非空时只监听 Unix socket，权限 `0660` |
| `TrustedProxyIPs` | `[]` | 允许传递转发头的 TCP 对端 IP 数组 |
| `ClientIPHeader` | `x-forwarded-for` | 可改为 `cf-connecting-ip` |
| `LogLevel` | `WARN` | 见[日志级别](#日志级别) |
| `LogRedact` | `true` | 布尔值，见[数据脱敏](#数据脱敏) |

安装链接、二维码、模块规则和托管图标使用访问地址。直连时取 HTTP 和请求主机。受信代理可用 `X-Forwarded-Host` 和 `X-Forwarded-Proto` 指明外部主机、端口和协议。请让前端校验公开主机、覆盖这些头并保留原始路径和查询参数。

回环监听下，未受信连接访问无前缀 API 时，主机须为本机、`weatherkit.*` 或 `dev.weatherkit.*`。使用其他站点域名时，按[可信代理](#可信代理)填写实际代理地址。显式 `/weatherkit.apple.com/` 前缀可直接选择 Apple 入口。

### 请求与回源

Apple 与供应商单次 Fetch 的固定时限为 5 秒，包含读取响应正文。请求大小、连接数、并发和频率策略可在前置代理设置。响应编码处理见[兼容性审计](parity-audit.md#响应编码与缓存)。

### 预警详情

Apple 详情页通过 `/api/v1/weatherAlerts` 查询供应商数据。前置代理应保留 `ids`、`lang` 及其他 Apple 参数。详情响应使用 `Access-Control-Allow-Origin: *` 和 `Cache-Control: max-age=0`。

## 请求设置

### 配置优先级

`settings.json` 的根对象包含两个可选区块。`Server` 设置监听、可信代理和日志，`Database` 设置天气产品与供应商。可以省略整个文件、使用 `{}`，也可以只写一个区块。

```json
{
  "Server": { "TrustedProxyIPs": ["127.0.0.1"] },
  "Database": {
    "Weather": { "Provider": "QWeather" },
    "WeatherAlerts": { "Provider": "QWeatherWeb" }
  }
}
```

1. 程序先加载内置默认值，再按字段递归合并对象。只修改 `Database.Weather.Provider` 时，`Database.Weather.Replace` 仍沿用默认地区。
2. 数组整体替换。用 `[]` 清空 `Database.DataSets`、地区列表或空气质量替换列表。
3. 旧配置省略 `Database` 时，程序从根对象读取平铺的天气字段。迁移时将这些字段一起移入 `Database`，保留同级的 `Server`。存在 `Database` 时，根对象中的旧天气字段会被忽略。

客户端模块只转发请求，五种客户端共用服务端设置。

### 供应商配置

| JSON 字段 | 用途 |
| --- | --- |
| `Database.API.QWeather.Host` | 和风 API 主机，默认 `api.qweather.com` |
| `Database.API.QWeather.Token`、`Database.API.ColorfulClouds.Token`、`Database.API.WAQI.Token` | 各供应商的凭据 |

彩云和和风在配置缺少令牌或留空时使用官方内置值。公开设置和样本保留空凭据。验证方式见[兼容性审计](parity-audit.md#供应商主机与凭据)。

### 和风主机迁移

按[和风公告](https://blog.qweather.com/changelog/250615-api-host/)，公共主机 `api.qweather.com` 将于 **2027 年 3 月 31 日**停止服务。请提前按[和风 API Host 文档](https://dev.qweather.com/docs/configuration/api-host/)从控制台复制专属主机名，并配置对应令牌。

1. 在 `Database.API.QWeather.Host` 填写完整主机名，例如 `h2a9cf3mhs.xy.qweatherapi.com`，省略协议、端口和路径。
2. 设置 `Database.API.QWeather.Token`，重启服务。
3. 若日志出现 `invalid-host` 或 `host-not-allowed`，检查主机格式和允许范围。域名忽略大小写，仅允许 `api.qweather.com` 和 `qweatherapi.com` 的一级或多级子域名，不接受裸域或通配符。

服务在调用和风 API 前才校验主机。主机为空、格式错误或不在允许范围时，仅跳过该次调用，按供应商不可用处理。服务仍能启动。彩云、和风网页和 Apple 回源照常处理。

### 可信代理

TCP 只信任 `Server.TrustedProxyIPs` 列出的直连对端。UDS 通过 socket 文件和父目录权限控制访问，所有能连接的进程均可传入转发头。

| `Server.ClientIPHeader` | 读取规则 |
| --- | --- |
| `x-forwarded-for` | 从右向左跳过受信地址，取第一个未受信地址。全部受信时取最左地址 |
| `cf-connecting-ip` | 只接受一个 IP。确保前置代理只从可信来源接收该头，并清除其他来源的同名头 |

例如，连接来自 `127.0.0.1`，转发链是 `203.0.113.8, 192.168.1.2`。只信任回环地址时取 `192.168.1.2`。两跳均由你控制且都列入可信列表时，取 `203.0.113.8`。

单层反代应覆盖客户端传来的地址头。头缺失、读取失败或 TCP 对端不在名单中时，TCP 使用直连地址，UDS 省略地址。回源时按解析结果重建 `X-Forwarded-For` 和 `X-Real-IP`。

### Cloudflare Tunnel

1. 将 Tunnel 的源服务设为 `http://127.0.0.1:8787`，HTTP Host 设为公开域名。跨主机时用隧道进程可连接的内网地址，并让 `Server.Host` 监听该地址。
2. 在 `Server.TrustedProxyIPs` 填入服务端实际看到的隧道连接来源，`Server.ClientIPHeader` 设为 `cf-connecting-ip`。经容器网络或地址转换后，直连来源可能是网关地址。
3. 从公网打开首页，检查模块下载地址是否为公开域名和 HTTPS。遇到 502 时，从隧道所在主机用 HTTP 请求源服务，核对监听地址、端口和协议。

## systemd 与原子切换

### 首次准备

1. 创建 `weatherkit` 系统用户和同名组。准备 `/opt/weatherkit/releases`，确保发布账号可写、服务账号可遍历。
2. 复制 [JSON 示例](../deploy/settings.example.json)，按需修改并限制文件读取权限。使用内置默认值时可跳过这一步。
3. 安装 [weatherkit.service](../deploy/weatherkit.service)，运行 `systemctl daemon-reload`。服务从 `/opt/weatherkit/releases/current/weatherkit` 启动，状态目录为 `/var/lib/weatherkit`，运行目录 `/run/weatherkit` 由 systemd 创建。
4. 用非 root 发布账号运行脚本。准备 `flock`、`setfacl` 和 `curl`。账号需要 `sudo -n /usr/bin/systemctl restart weatherkit.service` 权限，首次发布失败时还需 `sudo -n /usr/bin/systemctl stop weatherkit.service` 权限。

| 监听方式 | 服务端准备 | 发布脚本设置 |
| --- | --- | --- |
| TCP | 使用 `Server.Host` 和 `Server.Port` | 默认检查 `http://127.0.0.1:8787`，监听其他地址或端口时，将 `WEATHERKIT_LOCAL_ORIGIN` 设为实际可达的 HTTP 地址 |
| Unix socket | 设置 `Server.SocketPath` 为 `/run/weatherkit/weatherkit.sock`，确保反代与发布账号有连接权限 | `WEATHERKIT_LOCAL_SOCKET` 填相同路径 |

### 发布脚本参数

以下变量只供 [scripts/deploy.sh](../scripts/deploy.sh) 使用，控制文件安装和本机验收。

| 变量 | 脚本行为 |
| --- | --- |
| `WEATHERKIT_RELEASES` | 默认 `/opt/weatherkit/releases`，必须与单元的 `ExecStart` 匹配 |
| `WEATHERKIT_DEPLOY_CONFIG` | 安装时将指定文件复制到新版本目录，命名为 `settings.json` |
| `WEATHERKIT_LOCAL_ORIGIN` | 本机验收地址，默认 `http://127.0.0.1:8787` |
| `WEATHERKIT_LOCAL_SOCKET` | 通过指定 Unix socket 执行本机检查 |
| `WEATHERKIT_POST_DEPLOY_CHECK` | 可选的可执行验收脚本，可用于核对获准的天气回源。退出码须为零 |

省略 `WEATHERKIT_DEPLOY_CONFIG` 时，脚本沿用上一版的 `settings.json`。首次发布或上一版没有该文件时跳过复制。要清空随版本发布的设置，传入内容为 `{}` 的 JSON 文件。

### 发布与验收

使用默认目录升级前，先在当前终端记录上一版目录名。首次部署跳过这一步。

```sh
previous=$(readlink /opt/weatherkit/releases/current)
```

按需替换文件路径，使用默认配置或无需额外验收时可省略对应变量。

```sh
WEATHERKIT_DEPLOY_CONFIG=/secure/path/settings.json \
  WEATHERKIT_POST_DEPLOY_CHECK=/secure/path/check-weatherkit \
  scripts/deploy.sh install target/release/weatherkit
```

发布脚本依次执行以下操作。

1. 持锁创建独立的 `release.XXXXXXXX` 目录。同一标签重复发布也会生成新目录。通过 ACL 赋予 `weatherkit` 组目录和二进制的读取、执行权限，以及设置文件的读取权限。
2. 原子切换 `current` 符号链接并重启服务。检查本机 HTTP/1.1 首页、模块和服务状态。
3. 执行已配置的验收钩子。通过后保留上一版目录。首次成功发布后可运行 `systemctl enable weatherkit.service` 设置开机启动。

### 回滚

切换后验收失败时，脚本会尝试恢复原链接并重启旧版本。首次发布没有旧版本可用，脚本会尝试停止服务，移除新建的链接和发布目录。

手动回滚时传入升级前记录的目录名。在同一终端使用以下命令，按需带上与发布时一致的本机地址、socket 和验收钩子。

```sh
scripts/deploy.sh rollback "$previous"
```

回滚同样执行验收。跨版本回滚前确认目标程序能使用当前监听协议、配置和 systemd 单元。版本目录中的 `settings.json` 会一起切换，使用 `--config` 指定的外部文件由各版本共用。

## 日志与故障排查

在 JSON 文件的 `Server` 中调整 `LogLevel` 和 `LogRedact` 后重启服务。

### 按请求定位

标准错误输出单行键值对。`time` 使用 UTC，`request_id` 在进程内串联请求、并发回源、数据处理和响应。实时查看日志，或将示例 PID 和请求编号替换为实际值。

```sh
journalctl -u weatherkit.service -o cat -f
journalctl -u weatherkit.service -o cat _PID=1234 | grep -F ' request_id=42 '
```

| 日志字段 | 如何判断 |
| --- | --- |
| `event=request` | 请求已完成。查看最终 HTTP 状态、服务耗时 `duration_ms` 和响应正文字节数 `bytes` |
| `failed=upstream-timeout` | Apple 回源超过 5 秒，返回 500。供应商回源超时按对应产品的规则回退 |
| `event=provider` | 单个供应商的处理结果。查找同一编号的 `event=request` 确认整次请求的状态 |

例如，下面这条日志表示因主机不在允许范围内，服务跳过了和风实况请求。

```text
time=2026-01-01T00:00:00.000Z level=WARN request_id=42 event=provider target=QWeather.WeatherNow field=API.QWeather.Host reason=host-not-allowed
```

### 常见原因

| `reason` | 排查方向 |
| --- | --- |
| `invalid-host` | 和风主机必须为完整域名，省略协议、端口和路径 |
| `host-not-allowed` | 按[和风主机迁移](#和风主机迁移)检查允许范围 |

### 日志级别

`Server.LogLevel` 默认为 `WARN`。需要逐条访问摘要时使用 `INFO`。

| 级别 | 在上一级基础上增加的事件 |
| --- | --- |
| `OFF` | 关闭运行日志及访问摘要。启动或关闭失败时，进程退出前仍向标准错误报告原因 |
| `ERROR` | 请求最终返回 5xx、Apple 回源返回 5xx |
| `WARN` | 请求返回 4xx、回源超时、供应商失败、协议解析或编码异常 |
| `INFO` | 服务启停、每次请求的完成摘要、回源结果、天气协议、选中的数据集、改写结果、预警来源与条数 |
| `DEBUG` | 天气请求开始、配置摘要、头部数量、正文大小、数据集处理分支、候选字段与条目数、预警匹配过程 |

旧值 `ALL` 和数字 `5` 均映射到 `DEBUG`。数字 `0` 至 `4` 依次对应表中的五档。

### 数据脱敏

默认 `Server.LogRedact` 为 `true`。日志使用固定路由标签，省略客户端地址、原始 URL、请求与响应头值、正文和完整配置。`Server.LogRedact` 只接受 `true` 或 `false`，其他值会导致启动失败。

**当 `Server.LogLevel` 为 `DEBUG` 且 `Server.LogRedact` 为 `false` 时，天气请求会记录原始数据。** 入站、Apple 和供应商请求的 URL、头部、已读取的正文和生效配置可能包含精确坐标、IP、Token、Cookie 和认证信息。文本转义为单行，非 UTF-8 正文使用 Base64，成功解压的正文另行记录。站点资源只记录访问摘要。

首页、安装页、默认设置页、`/index.md`、`/llms.txt` 和五种模块说明会显示实例的脱敏状态。已导入客户端的模块需要更新后才能同步说明。
