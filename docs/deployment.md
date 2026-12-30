# 部署和回滚

## 构建与并行验证

```sh
cargo build --locked --release
python3 scripts/verify-release.py target/release/weatherkit
```

在目标 Linux 主机上构建，或确认构建机的 glibc ABI 能在目标机使用。用回环端口或 Unix socket 启动候选版，确认首页、模块，随后使用获准的天气请求核对 Apple 响应和供应商来源。TLS 回环使用独立证书，或者用具有访问权限的部署流程传入证书和密钥。重放命令和响应放在权限为 `0700` 的本地临时目录。

## 运行配置

| 配置 | 默认与语义 |
| --- | --- |
| `ARGUMENT_MODE` | 默认 `module`，应用客户端模块参数。选择 `hono` 可复现官方 v4.0.0 原生 Hono 的参数行为，所有请求使用服务端配置 |
| `WEATHERKIT_CONFIG` | 可选。指定的 JSON 文件必须存在且可读。未设置时，服务在可执行文件所在目录查找可选的 `settings.json`。按默认 systemd 方式部署时，路径为 `/opt/weatherkit/releases/current/settings.json`。服务仅在启动时读取，修改后需重启 |
| `HOST`、`PORT` | `0.0.0.0:8787` |
| `SOCKET_PATH` | 设置时只使用 Unix socket，socket 权限为 `0660` |
| `HTTP2`、`TLS_CERT_FILE`、`TLS_KEY_FILE` | 默认 HTTP/1.1 明文。设置 `HTTP2=true` 后启用 TLS，ALPN 支持 h2 和 HTTP/1.1。systemd 凭据目录可提供 `tls-cert.pem` 和 `tls-key.pem` |
| `PUBLIC_ORIGIN` | 可选。设置后固定首页、安装链接、二维码、文档、模块和内置供应商图标使用的地址。缺省时使用当前请求的 Host 或 HTTP/2 `:authority`、端口和协议，也可接受可信代理头 |
| `LOG_LEVEL` | 默认 `WARN`。可选 `OFF`、`ERROR`、`WARN`、`INFO`、`DEBUG` |
| `LOG_REDACT` | 默认为 `true`，设置 `false` 后允许 `DEBUG` 输出原始数据。其他值会导致启动失败 |
| `TRUST_PROXY` | 默认关闭。启用后接受可信代理的 `X-Forwarded-Host` 和 `X-Forwarded-Proto`，访客 IP 按合法 Cloudflare 连接 IP、转发链首项、连接对端顺序解析 |
| `TRUSTED_PROXY_IPS` | 逗号分隔的连接对端 IP，优先于部署 JSON 的 `Server.TrustedProxyIPs`。显式空列表关闭所有代理信任。开启 `TRUST_PROXY` 且两处均未设置列表时会信任所有对端 |
| `MAX_REQUEST_BYTES`、`MAX_RESPONSE_BYTES` | 10 MiB 与 25 MiB。回源上限检查网络正文和可解码的压缩正文 |
| `MAX_CONCURRENT_REQUESTS`、`MAX_CONCURRENT_UPSTREAM_REQUESTS` | 128 与 512。值为 `0` 时关闭对应限额 |
| `UPSTREAM_TIMEOUT_MS` | 默认 5000 ms，覆盖等待响应头和读取正文 |
| `QWEATHER_HOST` | 默认 `api.qweather.com`，也可填写和风分配的 `qweatherapi.com` 子域名 |
| `QWEATHER_TOKEN`、`COLORFUL_CLOUDS_TOKEN`、`WAQI_TOKEN` | 运行时供应商凭据 |

## 日志与故障排查

在 `/etc/weatherkit/weatherkit.env` 中设置 `LOG_LEVEL` 和 `LOG_REDACT`，重启服务后生效。两项均由服务进程读取，模块和查询参数无法覆盖。首页、安装页、默认设置页、`/index.md`、`/llms.txt` 和五种模块说明会显示该实例的脱敏状态。已导入客户端的模块需要更新后才能同步说明。

| 级别 | 在上一级基础上增加的事件 |
| --- | --- |
| `OFF` | 关闭运行日志。启动或关闭失败时，进程退出前仍会向标准错误报告原因 |
| `ERROR` | 请求最终返回 5xx、Apple 回源返回 5xx |
| `WARN` | 请求返回 4xx、配置校验失败、回源超时、供应商失败、协议解析和编码异常 |
| `INFO` | 服务启停、每次请求的完成摘要、回源结果、天气协议与选中的数据集、改写结果、预警来源与条数 |
| `DEBUG` | 天气请求开始、配置摘要、头部数量和正文大小、数据集处理分支、候选字段及条目数、预警匹配过程 |

升级时，显式的 `OFF` 会同时关闭访问摘要。原有 `ALL` 和数字 `5` 都映射到 `DEBUG`，数字 `0` 至 `4` 依次对应表里的五档。需要逐条访问记录时选用 `INFO`。

默认 `LOG_REDACT=true`。日志使用固定路由标签，省略客户端地址、原始 URL、请求与响应头值、正文和完整配置。设置 `LOG_LEVEL=DEBUG` 和 `LOG_REDACT=false` 后，天气接口的入站、Apple 和供应商请求将输出原始 URL、头部、已读取的正文和生效配置，可能包含精确坐标、IP、Token、Cookie 和认证信息。文本转义为单行，非 UTF-8 正文使用 Base64，压缩响应会另外记录成功解压后的正文。站点资源只记录访问摘要。

标准错误按单行键值对输出，`time` 使用 UTC，`request_id` 在进程内串联入站、并发回源、数据处理与最终响应。每条 `event=request` 表示一次请求完成，`duration_ms` 是服务处理耗时，`bytes` 是响应正文的字节数。下面的日志表示跳过了一次和风实况请求。

```text
time=2026-01-01T00:00:00.000Z level=WARN request_id=42 event=provider target=QWeather.WeatherNow field=API.QWeather.Host reason=host-not-allowed
```

查看日志时可以隐藏 journal 自带的时间前缀，或按进程和请求编号筛选。

```sh
journalctl -u weatherkit.service -o cat -f
journalctl -u weatherkit.service -o cat _PID=1234 | grep -F ' request_id=42 '
```

`failed=settings` 表示请求在配置校验阶段返回 HTTP 400。查看同一行的 `source`（`header` 为 `$argument`，`query` 为查询参数，`server` 为服务端配置）、`field` 和 `reason` 即可定位。和风主机校验失败会记录 `event=provider`。用同一 `request_id` 查找 `event=request` 可确认最终 HTTP 状态。

| `reason` | 排查方向 |
| --- | --- |
| `invalid-header-encoding` | 检查 `$argument` 中的非 ASCII 字符或控制字符 |
| `reserved-key`、`path-too-deep` | 参数名含保留键或路径超过 32 层。日志只显示可识别的字段前缀，无法识别时记为 `unknown` |
| `index-out-of-range` | 数组下标须为 0 至 127 |
| `invalid-type` | 检查指定字段的类型，例如将字符串字段写成了数组 |
| `invalid-host` | 和风主机应填写完整域名，省略协议、端口和路径 |
| `host-not-allowed` | 只允许 `api.qweather.com` 或 `qweatherapi.com` 的一级或多级子域名 |

## 请求设置

和风 API 主机由 `API.QWeather.Host` 或 `QWEATHER_HOST` 指定。请按[和风 API Host 文档](https://dev.qweather.com/docs/configuration/api-host/)从控制台复制完整主机名，例如 `h2a9cf3mhs.xy.qweatherapi.com`。域名忽略大小写，不接受裸域 `qweatherapi.com`、通配符或其他主机。服务仅在调用和风 API 前校验主机。主机名为空、格式错误或不在允许范围内时，跳过该次调用，沿用供应商不可用时的回退逻辑。服务可正常启动，旧模块携带的失效主机名不会导致整个请求返回 HTTP 400。彩云、和风网页和 Apple 回源照常处理。

升级时请检查设置文件、环境变量和客户端已保存的主机名，更新旧模块。`module` 模式的公开文档会显示服务端默认主机，支持参数的模块会用客户端设置覆盖它。模块内置的 `api.qweather.com` 将按[和风公告](https://blog.qweather.com/changelog/250615-api-host/)于 2027 年 3 月 31 日停止服务，建议提前填入自己的专属主机和对应令牌。

| 请求设置 | 覆盖顺序，从低到高 |
| --- | --- |
| `module` | 内置默认值 → JSON 设置文件 → 供应商环境变量 → 本次请求 |
| `hono` | 内置默认值 → JSON 设置文件 → 供应商环境变量 |

`module` 模式下，`$argument` 非空时优先于大写查询配置，空头使用查询参数。参数值中的等号写作 %3D，裸等号之后的内容按上游规则截断。支持点分隔字段、逗号分隔列表、数字下标、0／1 和 `true`／`false`。显式清空既有列表时用字符串 `"[]"`，沿用参考服务忽略覆盖层空数组的合并语义。请求中的 Token 留空时沿用服务端设置。

`hono` 模式下，首页、`/index.md` 和 `/llms.txt` 只提供安装入口和服务端公开设置等信息。模块省去自定义参数，转发时保留 Apple 原始查询串。修改 `ARGUMENT_MODE` 后重启服务并在客户端更新模块。

官方 v4.0.0 的模块路径将未知预警供应商按和风网页处理。若需要本站扩展的彩云 CAP v3 转换，可在服务端设置文件中将 `WeatherAlerts.Provider` 设为 `ColorfulCloudsV3CAP`，客户端沿用服务端配置。

### 可信代理

使用反向代理或 Tunnel 的转发头时，在环境文件中设置 `TRUST_PROXY=true`。将直接连接 WeatherKit 的代理 IP 填入 [settings.json 示例](../deploy/settings.example.json) 顶层的 `Server.TrustedProxyIPs` 数组。以下示例适用于代理通过本机回环地址连接服务的情况。

```json
{
  "Server": {
    "TrustedProxyIPs": ["127.0.0.1", "::1"]
  }
}
```

每项填写一个 IPv4 或 IPv6 地址。代理运行在其他主机或容器中时，改用服务实际看到的连接对端 IP。若同时设置了环境变量 `TRUSTED_PROXY_IPS`，服务会用它替换整个 JSON 列表。可用防火墙或监听地址将源站端口限制为代理连接和本机运维访问。

## systemd 与原子切换

首次部署需要准备 `weatherkit` 系统用户和同名组，以及发布账号可写、服务账号可遍历的 `/opt/weatherkit/releases` 目录。安装 [weatherkit.service](../deploy/weatherkit.service) 后运行 `systemctl daemon-reload`。持久状态目录为 `/var/lib/weatherkit`。

启动服务前，将 [weatherkit.env.example](../deploy/weatherkit.env.example) 复制为 `/etc/weatherkit/weatherkit.env` 并修改。systemd 要求此文件可读。监听地址、端口、HTTP/2 和代理信任均从该文件配置。将 TLS 证书和密钥放在服务单元的 `LoadCredential=` 路径。使用服务明文监听时，在环境文件中设置 `HTTP2=false`，按部署需要调整单元的 TLS 凭据设置，并为发布脚本指定对应的 `WEATHERKIT_LOCAL_ORIGIN`。

systemd 会在启动时创建 `/run/weatherkit`。使用示例中的 `SOCKET_PATH=/run/weatherkit/weatherkit.sock` 时，将同一路径传给发布脚本的 `WEATHERKIT_LOCAL_SOCKET`，并确保发布账号有权连接该 socket。

发布账号需要 `sudo -n /usr/bin/systemctl restart weatherkit.service` 权限，首次发布失败时还需要 `sudo -n /usr/bin/systemctl stop weatherkit.service` 清理。首次成功发布后，可运行 `systemctl enable weatherkit.service` 设置开机启动。

```sh
PUBLIC_ORIGIN=https://weather.example.com \
  WEATHERKIT_DEPLOY_CONFIG=/secure/path/settings.json \
  WEATHERKIT_POST_DEPLOY_CHECK=/secure/path/check-weatherkit \
  scripts/deploy.sh install target/release/weatherkit
```

默认发布目录下，`current` 是指向当前版本目录的符号链接。未设置 `WEATHERKIT_CONFIG` 时，可通过 `/opt/weatherkit/releases/current/settings.json` 访问随版本发布的配置。运行 `readlink -e /opt/weatherkit/releases/current/settings.json` 可查看文件的实际路径。

发布时，`WEATHERKIT_DEPLOY_CONFIG` 指定要复制到新版本目录的源文件，副本名为 `settings.json`。省略时，脚本从上一版本复制该文件。首次发布或上一版本没有该文件时，脚本跳过复制。要清空随版本发布的设置，可指定一个内容为 `{}` 的 JSON 文件。回滚时，随版本发布的配置会一起切换。若在 `/etc/weatherkit/weatherkit.env` 中用 `WEATHERKIT_CONFIG` 指定了固定的外部文件，服务在发布和回滚后都会读取该文件。

发布脚本为二进制和目录添加 `weatherkit` 组读取执行权限，为发布的设置文件添加组读取权限。它持锁原子设置 `current` 后重启，检查服务状态、本机 HTTP/1.1 和模块，HTTPS 监听也会检查 HTTP/2。向发布脚本传入 `PUBLIC_ORIGIN` 时，公网首页必须直接返回 HTTP 200。指定可选验收钩子时，钩子也需要成功，适合核验获准的天气回源。首发失败会停止服务并移除新建的链接和发布目录。已有版本时，验收失败会切回上一版并重启。连续发布相同上游标签会使用独立目录。

```sh
scripts/deploy.sh rollback release.A1B2C3D4
```

