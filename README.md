<div align="center">

<img src="assets/favicon.svg" alt="WeatherKit" width="72" />

# WeatherKit Rust

为 Apple 天气接入第三方预报、分钟级降水、空气质量和天气预警。

[快速开始](#快速开始) · [安装模块](#安装客户端模块) · [配置供应商](#配置供应商) · [部署和回滚](docs/deployment.md) · [常见问题](#常见问题)

</div>

本项目使用 Rust 对 [NSRingo/WeatherKit](https://github.com/NSRingo/WeatherKit) 的官方实现进行 **bug-for-bug 重构**。为保持兼容，服务沿用对应上游版本的字段丢弃、异常处理和回退逻辑。当前基线、[已知上游异常](docs/parity-audit.md#上游异常)和[本站差异](docs/parity-audit.md#本站差异)均记录在兼容性审计中。

服务部署在 Linux 上。将模块安装到代理客户端后，你仍在 Apple 天气 App 中查看天气和预警详情。服务按设置替换指定数据，其余数据继续使用 Apple 原值。

**已有服务地址？** 直接在手机上打开服务首页，进入「安装」选择客户端。自行部署请从下面开始。

## 快速开始

在 Linux 上准备稳定版 Rust 和 C 编译工具链。部分平台构建 AWS-LC 还需要 CMake。从仓库根目录运行以下命令。站点、五种客户端模块和供应商资源都嵌入二进制，构建和运行无需 Node.js。

```sh
cargo build --locked --release
target/release/weatherkit
```

1. 服务默认只监听本机回环地址。在同一台机器上打开 `http://127.0.0.1:8787/`，确认首页可以加载。
2. 进入「默认设置」查看数据源。首次启动无需创建 `settings.json`。
3. 要在手机上使用，请先按[部署指南](docs/deployment.md)配置手机可访问的 HTTPS 地址。上面的回环地址仅供本机验证。

> [!IMPORTANT]
> 同一实例的所有用户共享内存 Cookie，服务重启后清空。请只向可信用户开放服务，部署前了解 [Apple Cookie 的转发规则](#日志与隐私)。

## 安装客户端模块

在手机上打开服务首页的「安装」页，选择一键安装，也可以扫描页面上的二维码。导入后启用模块，并按客户端提示完成下表中的设置。

| 客户端 | 手动安装路径 | 需要启用 |
| --- | --- | --- |
| Shadowrocket | `/modules/WeatherKit.srmodule` | HTTPS 解密 |
| Loon | `/modules/WeatherKit.lpx` | 重写与 MitM |
| Surge | `/modules/WeatherKit.sgmodule` | HTTP 重写与 MitM |
| Egern | `/modules/WeatherKit.yaml` | 模块 |
| Stash | `/modules/WeatherKit.stoverride` | 覆写与 MitM |

手动导入时，在路径前加上服务地址。例如，Surge 的完整地址为 `https://weather.example.com/modules/WeatherKit.sgmodule`。

### 选择配置方式

| `ARGUMENT_MODE` | 客户端可以修改什么 |
| --- | --- |
| `module`（默认） | Shadowrocket、Loon、Surge 和 Egern 可按请求覆盖部分设置。Stash 使用服务端默认设置 |
| `hono` | 沿用官方 v4.1.1 原生 Hono 入口的行为。所有客户端共用服务端设置，模块不提供自定义参数，首页只显示总览、安装和默认设置 |

要让所有客户端使用统一设置，在服务端设置 `ARGUMENT_MODE=hono`，重启服务并在客户端更新模块。两种模式都保留 Apple 的数据集、语言、时区等查询参数。

## 配置供应商

默认使用彩云天气替换中国大陆的天气预报，分钟降水和空气污染物也来自彩云。空气质量指数按 `EU_EAQI` 计算，预警来自和风网页。可以在首页查看当前实例实际使用的设置。

| 供应商 | 环境变量 | JSON 设置 |
| --- | --- | --- |
| 彩云天气 | `COLORFUL_CLOUDS_TOKEN` | `API.ColorfulClouds.Token` |
| 和风天气 | `QWEATHER_TOKEN`、`QWEATHER_HOST` | `API.QWeather.Token`、`API.QWeather.Host` |
| WAQI | `WAQI_TOKEN` | `API.WAQI.Token` |

彩云和和风的令牌优先使用客户端提供的非空值（仅 `module`），其次使用环境变量，再读取 JSON 设置。全部留空时使用上游内置令牌。

和风 API 默认使用 `api.qweather.com`。如有专属主机，填入和风分配的 `qweatherapi.com` 子域名和对应令牌。主机无效时只跳过和风 API 调用。详见[和风主机迁移](docs/deployment.md#和风主机迁移)。

### 设置文件放在哪里

| 启动方式 | 默认查找位置 |
| --- | --- |
| 本地构建 | `target/release/settings.json` |
| [仓库提供的 systemd 单元](docs/deployment.md#systemd-与原子切换) | `/opt/weatherkit/releases/current/settings.json` |

默认查找可执行文件旁的 `settings.json`。也可以参考 [JSON 示例](deploy/settings.example.json)，用 `WEATHERKIT_CONFIG` 指向已有文件。显式指定的文件必须可读，修改后需重启服务。

从 v4.1.1 起，JSON 中的空数组 `[]` 会清空对应列表。升级时若希望沿用默认值，请省略该字段。详见[配置优先级](docs/deployment.md#模式与覆盖顺序)。

```sh
WEATHERKIT_CONFIG=/etc/weatherkit/settings.json \
  HOST=127.0.0.1 PORT=8787 target/release/weatherkit
```

### 常用运行配置

| 需求 | 设置 |
| --- | --- |
| 固定安装链接和二维码的域名 | 设置 `PUBLIC_ORIGIN`。默认根据请求的 Host、端口和协议生成链接及内置供应商图标地址 |
| 启用 TLS 和 HTTP/2 | 设置 `HTTP2=true`，通过 `TLS_CERT_FILE` 和 `TLS_KEY_FILE` 或 systemd 凭据提供证书与私钥 |
| 使用反向代理 | TCP 需同时设置 `TRUST_PROXY=true` 和可信代理 IP 列表。默认从右向左解析 `X-Forwarded-For`。使用 Cloudflare 专用头时请先核对[可信代理](docs/deployment.md#可信代理) |
| 调整服务日志 | 默认 `LOG_LEVEL=WARN`、`LOG_REDACT=true`。按需调整[日志级别](docs/deployment.md#日志级别) |

完整选项见[环境变量示例](deploy/weatherkit.env.example)和[运行配置](docs/deployment.md#运行配置)，包括 Unix socket、请求大小、并发和超时限制。

## 常见问题

| 现象 | 先检查 |
| --- | --- |
| 电脑能打开，手机无法安装 | 用手机打开服务的 HTTPS 地址，确认安装链接没有指向 `127.0.0.1` 或内部端口 |
| 预警详情返回 429 | 按 `Retry-After` 提示的秒数等待后重试。默认每分钟每个 IP 可查询 30 次，每个实例共 300 次，见[资源上限](docs/deployment.md#资源上限) |
| 模块里看不到参数 | 检查服务是否为 `hono` 模式、客户端是否为 Stash，并确认已更新模块 |
| 和风设置未生效 | 检查客户端是否保存了旧主机名，再核对[请求设置的优先级](docs/deployment.md#请求设置) |
| 请求返回 400，日志含 `failed=settings` | 根据同一条日志中的 `source`、`field` 和 `reason` 定位错误，见[常见原因](docs/deployment.md#常见原因) |

## 日志与隐私

**Cookie 跨用户共享。** 回源时按目标域名、路径和安全属性匹配。已保存的 Apple Cookie 命中时会覆盖本次请求的整个 Cookie 头，否则透传客户端的值。Apple 返回的 `Set-Cookie` 也会传给客户端。

服务默认记录警告和错误，开启脱敏。首页和安装页显示当前状态，已安装的模块说明显示上次下载时的状态。排查时可先启用脱敏调试，按 `request_id` 查看同一次请求的处理过程。

```sh
LOG_LEVEL=DEBUG LOG_REDACT=true HOST=127.0.0.1 PORT=8787 target/release/weatherkit
```

仅同时设置 `LOG_LEVEL=DEBUG` 和 `LOG_REDACT=false` 时，天气接口才会记录原始 URL、头部、正文和生效配置，其中可能包含精确位置、Token、Cookie 和 IP 地址。日志策略由服务端控制。详见[日志与故障排查](docs/deployment.md#日志与故障排查)。

## API 路径

服务固定向 `https://weatherkit.apple.com:443` 回源，支持 WK2 FlatBuffer、WK3 FlatBuffer 和 WK3 JSON。

```text
/api/v1/availability/{language}/{latitude}/{longitude}
/api/v1/airQualityScale/{language}/{scale}
/api/v1/weatherAlerts
/api/v2/weather/{language}/{latitude}/{longitude}
/api/v3/weather/{language}/{latitude}/{longitude}
```

## 更多文档

- [部署和回滚](docs/deployment.md)涵盖 systemd、运行配置、发布验收和故障排查。
- [协议兼容和验收](docs/compatibility.md)提供构建检查、浏览器验证和样本更新步骤。
- [兼容性审计](docs/parity-audit.md)记录与上游的差异、已知异常和各版本验证结果。

本项目采用 [Apache License 2.0](LICENSE)。上游资源与依赖的许可和署名见[第三方归属说明](THIRD_PARTY_NOTICES.md)。
