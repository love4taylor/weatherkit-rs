<div align="center">

<img src="assets/favicon.svg" alt="WeatherKit" width="72" />

# WeatherKit Rust

Apple WeatherKit 代理、天气数据替换和客户端模块服务

</div>

WeatherKit Rust 在同一个 Linux 服务中提供 Apple WeatherKit API 代理、第三方天气数据替换、天气预警处理和模块安装页面。站点与五种客户端模块已经嵌入 Rust 二进制，运行时不需要 Node.js 或其他项目目录。

> [!NOTE]
> Node.js 脚本只用于维护兼容快照和测试夹具。服务的构建、启动和运行使用本仓库中的 Rust 文件。

## 功能

- 转发 Apple WeatherKit v1、v2 和 v3 请求
- 支持 WK2、WK3 FlatBuffer 与 JSON 响应
- 使用和风天气、彩云天气或 WAQI 替换天气和空气质量数据
- 保留 Apple 风格的天气预警详情页
- 提供 Shadowrocket、Loon、Surge、Egern 和 Stash 模块
- 根据访问地址生成首页、模块链接和二维码，也支持 `PUBLIC_ORIGIN` 固定公开地址
- 支持 HTTP/1.1、TLS HTTP/2、Unix socket、可信代理和请求限制
- 按请求编号追踪回源与数据处理，首页和模块说明显示服务端日志脱敏状态

## 快速开始

需要稳定版 Rust 和 Linux 环境。

```sh
cargo build --locked --release
HOST=127.0.0.1 PORT=8787 target/release/weatherkit
```

启动后打开 `http://127.0.0.1:8787/`。首页包含模块下载、安装链接和服务端公开设置。

## 配置供应商

彩云天气和和风天气都可以使用上游内置的默认令牌。模块模式下，服务依次读取模块参数、环境变量（`COLORFUL_CLOUDS_TOKEN` 或 `QWEATHER_TOKEN`）和设置文件（`API.ColorfulClouds.Token` 或 `API.QWeather.Token`）。留空时继续查找，全部留空时使用对应的内置令牌。

同一服务实例的所有用户共用一份内存 Cookie，服务重启后清空。回源时按目标域名、路径和安全属性匹配。**若已保存匹配的 Apple Cookie，它会覆盖本次请求携带的 Cookie**，否则透传客户端的值。Apple 返回的 `Set-Cookie` 也会传给客户端。

可以使用部署设置文件，也可以使用环境变量提供凭据。设置文件格式见 [`deploy/settings.example.json`](deploy/settings.example.json)，环境变量示例见 [`deploy/weatherkit.env.example`](deploy/weatherkit.env.example)。

服务启动时默认在可执行文件所在目录查找 `settings.json`。本地运行 `target/release/weatherkit` 时，默认路径为 `target/release/settings.json`。按仓库提供的 [systemd 部署方式](docs/deployment.md#systemd-与原子切换) 安装后，可通过 `/opt/weatherkit/releases/current/settings.json` 查看当前版本的配置。以下示例用 `WEATHERKIT_CONFIG` 指定其他路径。

```sh
WEATHERKIT_CONFIG=/etc/weatherkit/settings.json \
QWEATHER_TOKEN=your-qweather-token \
COLORFUL_CLOUDS_TOKEN=your-colorful-clouds-token \
WAQI_TOKEN=your-waqi-token \
HOST=0.0.0.0 PORT=8787 \
target/release/weatherkit
```

常用配置如下。

| 配置 | 作用 |
| --- | --- |
| `ARGUMENT_MODE` | 默认 `module`，应用客户端模块参数。选择 `hono` 可复现官方 v4.0.0 原生 Hono 的参数行为，所有请求使用服务端配置 |
| `WEATHERKIT_CONFIG` | 读取 JSON 设置文件。未指定时查找二进制旁的 `settings.json` |
| `QWEATHER_TOKEN` | 和风天气 API 凭据 |
| `QWEATHER_HOST` | 默认 `api.qweather.com`，也可填写和风分配的 `qweatherapi.com` 子域名。主机名无效时仅跳过和风 API 调用。详见[主机迁移说明](docs/deployment.md#请求设置) |
| `COLORFUL_CLOUDS_TOKEN` | 彩云天气 API 凭据 |
| `WAQI_TOKEN` | WAQI API 凭据 |
| `PUBLIC_ORIGIN` | 固定首页、模块、二维码和内置供应商图标使用的公开地址 |
| `HTTP2`、`TLS_CERT_FILE`、`TLS_KEY_FILE` | 启用 TLS HTTP/2 |
| `TRUST_PROXY`、`TRUSTED_PROXY_IPS` | 用 `TRUST_PROXY=true` 启用转发头。代理地址可写入 [`Server.TrustedProxyIPs`](docs/deployment.md#可信代理)，环境变量 `TRUSTED_PROXY_IPS` 优先 |
| `LOG_LEVEL` | 默认 `WARN`，支持 `OFF`、`ERROR`、`WARN`、`INFO`、`DEBUG` |
| `LOG_REDACT` | 日志脱敏，默认 `true`。设为 `false` 可在 `DEBUG` 下记录原始数据 |

未设置 `PUBLIC_ORIGIN` 时，首页、模块链接、二维码和内置供应商图标地址会根据当前请求的 Host、端口和协议生成。完整配置说明见 [`docs/deployment.md`](docs/deployment.md)。

## 安装客户端模块

服务启动后，直接访问首页即可使用一键安装链接。也可以在客户端中打开对应地址。

| 客户端 | 模块地址 | 要求 |
| --- | --- | --- |
| Shadowrocket | `/modules/WeatherKit.srmodule` | HTTPS 解密 |
| Loon | `/modules/WeatherKit.lpx` | 重写与 MitM |
| Surge | `/modules/WeatherKit.sgmodule` | HTTP 重写与 MitM |
| Egern | `/modules/WeatherKit.yaml` | 启用模块 |
| Stash | `/modules/WeatherKit.stoverride` | 覆写与 MitM |

例如服务地址为 `https://weather.example.com` 时，Surge 模块地址为 `https://weather.example.com/modules/WeatherKit.sgmodule`。

默认的 `module` 模式下，Shadowrocket、Loon、Surge 和 Egern 可按请求调整设置，Stash 使用服务端默认设置。

设置 `ARGUMENT_MODE=hono` 后，所有客户端统一使用服务端配置。首页只提供总览、安装和默认设置，五种模块均省去可配置参数。切换模式后，在客户端更新模块即可同步设置界面。

## API 路径

服务会根据请求路径识别 Apple WeatherKit API。

```text
/api/v1/availability/{language}/{latitude}/{longitude}
/api/v1/airQualityScale/{language}/{scale}
/api/v1/weatherAlerts
/api/v2/weather/{language}/{latitude}/{longitude}
/api/v3/weather/{language}/{latitude}/{longitude}
```

Apple 回源固定使用 `https://weatherkit.apple.com:443`。两种模式都会保留 Apple 请求中的数据集、语言和时区。

## 日志与隐私

服务默认记录警告和错误，开启脱敏。首页、安装页和模块说明会显示当前脱敏状态。已安装的模块显示上次下载时的状态，刷新网页可查看服务端的最新设置。

| 级别 | 记录内容，逐级增加 |
| --- | --- |
| `OFF` | 关闭请求日志 |
| `ERROR` | 服务端错误、HTTP 5xx |
| `WARN` | HTTP 4xx、参数校验失败、供应商异常和解析回退 |
| `INFO` | 服务启停、访问摘要、回源耗时、协议、数据集选择和改写结果 |
| `DEBUG` | 配置摘要、请求与响应大小、字段统计、预警匹配和数据保留原因 |

排查数据问题时，先开启脱敏调试日志，按 `request_id` 查看同一次请求的处理过程。

```sh
LOG_LEVEL=DEBUG LOG_REDACT=true HOST=127.0.0.1 PORT=8787 target/release/weatherkit
```

只有同时设置 `LOG_LEVEL=DEBUG` 和 `LOG_REDACT=false`，天气接口才会记录完整 URL、请求与响应头、正文和生效配置，其中可能包含精确位置、Token、Cookie 和 IP 地址。日志开关由服务端控制。旧配置 `ALL` 按 `DEBUG` 处理。详见[日志与故障排查](docs/deployment.md#日志与故障排查)。

## 构建与验证

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
python3 scripts/verify-release.py target/release/weatherkit
```

发布和回滚流程见 [`docs/deployment.md`](docs/deployment.md)。协议兼容范围、测试夹具和供应商快照见 [`docs/compatibility.md`](docs/compatibility.md)。

## 许可证

本项目采用 [Apache License 2.0](LICENSE)。上游资源与第三方依赖的许可和归属见 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)。
