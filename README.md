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
3. 通过 Nginx、Caddy 或 [Cloudflare Tunnel](docs/deployment.md#cloudflare-tunnel) 提供 HTTPS 入口，按[可信代理](docs/deployment.md#可信代理)配置转发头，再用手机打开公开地址。

`weatherkit --help` 显示用法。所有运行设置均从 JSON 文件读取。

`weatherkit --version` 显示构建时的 Git 短提交 ID。工作区有已暂存、未暂存的改动或未被 Git 忽略的新文件时，版本末尾会加上 `-dirty`。构建时无法读取 Git 信息则显示 `unknown`。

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

五种模块共用服务端配置。更新旧模块后，可在首页「默认设置」查看当前数据源。Apple 仍通过原请求指定数据集、语言和时区。

## 配置供应商

默认使用彩云天气替换中国大陆的天气预报，分钟降水和空气污染物也来自彩云。空气质量指数按 `EU_EAQI` 计算，预警来自和风网页。可以在首页查看当前实例实际使用的设置。

| 供应商 | `settings.json` 字段 |
| --- | --- |
| 彩云天气 | `Database.API.ColorfulClouds.Token` |
| 和风天气 | `Database.API.QWeather.Token`、`Database.API.QWeather.Host` |
| WAQI | `Database.API.WAQI.Token` |

彩云和和风的令牌留空或省略时使用官方内置值。

和风 API 默认使用 `api.qweather.com`。如有专属主机，填入和风分配的 `qweatherapi.com` 子域名和对应令牌。主机无效时只跳过和风 API 调用。详见[和风主机迁移](docs/deployment.md#和风主机迁移)。

### 设置文件放在哪里

| 启动方式 | 默认查找位置 |
| --- | --- |
| 本地构建 | `target/release/settings.json` |
| [仓库提供的 systemd 单元](docs/deployment.md#systemd-与原子切换) | `/opt/weatherkit/releases/current/settings.json` |

默认读取可执行文件旁的 `settings.json`。也可以复制 [JSON 示例](deploy/settings.example.json)，用 `-c` 或 `--config` 指定文件。显式指定的文件必须可读，修改后重启服务。

`Server` 和 `Database` 是同级的可选对象。只需填写要调整的字段。例如，以下设置将监听端口改为 8080，并将天气预报切换到和风。

```json
{
  "Server": { "Port": 8080 },
  "Database": { "Weather": { "Provider": "QWeather" } }
}
```

对象按字段合并，数组整体替换。省略列表时沿用默认值，`[]` 会清空列表。旧版平铺配置的迁移方式见[配置优先级](docs/deployment.md#配置优先级)。

用指定的配置文件启动服务。

```sh
target/release/weatherkit --config /path/to/settings.json
```

### 常用运行配置

| 需求 | 设置 |
| --- | --- |
| 调整监听 | `Server.Host` 和 `Server.Port` 默认是 `127.0.0.1:8787`。如需 Unix socket，填写 `Server.SocketPath` |
| 使用反向代理 | 将直连代理地址写入 `Server.TrustedProxyIPs`，由代理转发外部主机和协议。见[监听与公开地址](docs/deployment.md#监听与公开地址) |
| 选择客户端地址头 | `Server.ClientIPHeader` 默认使用 `x-forwarded-for`，也可选 `cf-connecting-ip`。见[可信代理](docs/deployment.md#可信代理) |
| 调整服务日志 | `Server.LogLevel` 默认 `WARN`，`Server.LogRedact` 默认 `true`。见[日志级别](docs/deployment.md#日志级别) |

从旧版升级时，把原环境文件中的有效设置迁入 [JSON 配置](docs/deployment.md#运行配置)，并将 HTTPS 交给前置代理处理。

## 常见问题

| 现象 | 先检查 |
| --- | --- |
| 电脑能打开，手机无法安装 | 用手机打开服务的 HTTPS 地址，确认安装链接没有指向 `127.0.0.1` 或内部端口 |
| 首页正常，天气接口返回 404 | 核对反向代理的连接地址、外部主机和协议，见[部署说明](docs/deployment.md#监听与公开地址) |
| 模块里找不到参数 | 在服务器上编辑 JSON 文件并重启实例 |
| 和风设置未生效 | 核对当前加载的配置文件、主机名和令牌，见[和风主机迁移](docs/deployment.md#和风主机迁移) |

## 日志与隐私

Apple 回源使用当次请求的 Cookie，并将 Apple 返回的 `Set-Cookie` 传回客户端。服务端不跨请求保存 Cookie。

服务默认记录警告和错误，开启脱敏。首页和安装页显示当前状态，已安装的模块说明显示上次下载时的状态。排查时可先启用脱敏调试，按 `request_id` 查看同一次请求的处理过程。

```json
{"Server": {"LogLevel": "DEBUG", "LogRedact": true}}
```

当 `Server.LogLevel` 为 `DEBUG` 且 `Server.LogRedact` 为 `false` 时，天气接口会记录原始 URL、头部、正文和生效配置，其中可能包含精确位置、Token、Cookie 和 IP 地址。日志策略由服务端控制。详见[日志与故障排查](docs/deployment.md#日志与故障排查)。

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
