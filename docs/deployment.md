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
| `LOG_LEVEL` | 详细日志级别，默认 `OFF`。可选 `ERROR`、`WARN`、`INFO`、`DEBUG`、`ALL` |
| `TRUST_PROXY` | 默认关闭。启用后接受可信代理的 `X-Forwarded-Host` 和 `X-Forwarded-Proto`，访客 IP 按合法 Cloudflare 连接 IP、转发链首项、连接对端顺序解析 |
| `TRUSTED_PROXY_IPS` | 逗号分隔的连接对端 IP，优先于部署 JSON 的 `Server.TrustedProxyIPs`。显式空列表关闭所有代理信任。开启 `TRUST_PROXY` 且两处均未设置列表时会信任所有对端 |
| `MAX_REQUEST_BYTES`、`MAX_RESPONSE_BYTES` | 10 MiB 与 25 MiB。回源上限检查网络正文和可解码的压缩正文 |
| `MAX_CONCURRENT_REQUESTS`、`MAX_CONCURRENT_UPSTREAM_REQUESTS` | 128 与 512。值为 `0` 时关闭对应限额 |
| `UPSTREAM_TIMEOUT_MS` | 默认 5000 ms，覆盖等待响应头和读取正文 |
| `QWEATHER_ALLOWED_HOSTS` | 额外和风主机的逗号分隔允许列表。内置 `devapi.qweather.com`、`api.qweather.com`。每个值均为完整 DNS 主机名 |
| `QWEATHER_HOST`、`QWEATHER_TOKEN`、`COLORFUL_CLOUDS_TOKEN`、`WAQI_TOKEN` | 运行时和风主机及供应商凭据 |

本地调试可运行 `LOG_LEVEL=DEBUG HOST=127.0.0.1 target/release/weatherkit`。使用 systemd 时，在 `/etc/weatherkit/weatherkit.env` 中设置 `LOG_LEVEL=DEBUG` 并重启服务，再用 `journalctl -u weatherkit.service -f` 查看。`[#请求编号]` 串联天气 API 入站请求、Apple 回源、供应商请求、数据集处理与预警解析。

`DEBUG` 和 `ALL` 记录完整 URL、请求头、响应头、已读取的正文和生效设置，包含令牌、Cookie、精确坐标等原始值。文本正文用引号及转义字符显示，非 UTF-8 正文用 Base64 显示，压缩的回源响应会另外记录成功解压后的正文。`ALL` 额外记录候选数据集的字段和条目数量。普通访问日志一直输出。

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

