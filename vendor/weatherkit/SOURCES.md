# WeatherKit 快照来源

Rust 在编译时将本目录的协议描述、配置、数据和供应商图标嵌入二进制。运行时直接读取内嵌资源。修改快照后需重新构建服务。

## 当前基线

| 来源 | 固定版本或提交 |
| --- | --- |
| NSRingo/WeatherKit [v4.0.1](https://github.com/NSRingo/WeatherKit/releases/tag/v4.0.1) | `026a1d40a6f126ac63485120cd4c5cc1d18a9c19` |
| 紧随该标签的[分钟降水修复](https://github.com/NSRingo/WeatherKit/commit/5792516dad27728c0a259a8049deed2fbbc24e68) | `5792516dad27728c0a259a8049deed2fbbc24e68` |
| 上游 `package-lock.json` | `@nsringo/weatherkit@2.2.1`、`@nsnanocat/flatbuffer-root@1.1.0` |
| [和风地区网格](#和风地区网格) | `8a4f1aab8c887fad0fd2b837e773dd025b0d456b`，独立于 WeatherKit 版本 |

`v4.0.1` 与 `5792516` 的锁文件相同，两次导出的协议和设置快照逐字节一致。后续提交调整了分钟降水逻辑，行为变化见[兼容性审计](../../docs/parity-audit.md#升级记录)。

## 文件

以下清单对应当前基线。升级时按上游实际提供的资源核对新增、变更和移除项。

| 本地文件 | 上游来源 | 用途 |
| --- | --- | --- |
| [wk2-schema.json](wk2-schema.json) | SDK 的 WK2、Common 读取器及 `WeatherKit2.mjs` | WK2 字段槽位、类型、枚举和默认值 |
| [wk3-schema.json](wk3-schema.json) | SDK 的 `WK3.Schema` | WK3 字段、类型、枚举和默认值 |
| [air-quality.json](air-quality.json) | `AirQuality.mjs` 的 `AirQuality.Config` | 空气质量量表与污染物换算 |
| [scales.json](scales.json) | `AirQualityScale.mjs` | `HK.AQHI` 和 `CN.AQHI` 的多语言量表 |
| [provider-maps.json](provider-maps.json) | `Weather.mjs`、`ColorfulClouds.mjs`、`QWeather.mjs` | 天气状况、月相、地区可用性和预警映射 |
| [defaults.json](defaults.json) | `src/function/database.mjs` 的 `WeatherKit.Settings` | 天气处理默认设置，导入时清空令牌 |
| [qweather-china-city-list-grid.json](qweather-china-city-list-grid.json) | NSRingo/QWeather-Location-Grid | 按坐标查找和风昨日空气质量接口的地区 ID |
| [icons/](icons/) | `images/icon/v2/` 和 `images/icon/v3/` | 彩云、WAQI 和气象在线的供应商图标 |

## 导入与本地处理

### 协议描述

[导入脚本](../../scripts/import-baseline.mjs)先对照上游锁文件检查协议包和根表处理器的安装版本，再生成快照。WK2 结合官方适配器识别枚举。`Pollutant.pollutantType` 标为 `PollutantType`，底层仍使用无符号字节。

从 `v4.0.0` 升至 `v4.0.1` 时，WK2 的 `Condition.endTime` 和 `ForecastPeriodSummary.endTime` 改为可选的 `uint`。WK3 协议描述、空气质量数据、量表、供应商映射和默认配置均逐字节沿用。

### 默认配置

| 阶段 | 处理方式 |
| --- | --- |
| 导入 | 将所有供应商的 `Token` 设为 `null`。按[和风公共域名迁移公告](https://blog.qweather.com/changelog/250615-api-host/)将上游已停用的默认主机替换为 `api.qweather.com` |
| 运行 | 客户端和服务端均未提供非空令牌时，[Rust 供应商适配器](../../src/providers/mod.rs)按官方逻辑回退到彩云和和风各自的内置令牌 |

升级时同时核对官方的 `src/function/database.mjs`、`src/process/Request.mjs` 和 `src/process/Response.mjs`。用模拟服务检查[主机和令牌的实际使用情况](../../docs/parity-audit.md#供应商主机与凭据)。

### 和风地区网格

网格来自 [NSRingo/QWeather-Location-Grid 的固定提交](https://github.com/NSRingo/QWeather-Location-Grid/blob/8a4f1aab8c887fad0fd2b837e773dd025b0d456b/data/qweather-china-city-list-grid.json)，由和风天气的 [China City List](https://github.com/qwd/LocationList) 生成。该网格仓库声明采用 Apache-2.0。跟进 `v4.0.1` 和 `5792516` 时已复核，本地文件与固定提交逐字节一致。

网格需单独更新。选定网格仓库的提交后，原样复制 `data/qweather-china-city-list-grid.json`，同步修改本页的提交号和来源链接，再运行和风历史空气质量协议测试。

### 供应商图标

跟进本次基线时，上游图标未变。本地沿用灰度透明 PNG，六张图标与上游原图解码后的可见像素和透明度均相同。服务通过 `/assets/providers/` 提供这些文件，保持客户端模块地址不变。

**导入脚本会用上游 RGBA 原图覆盖本地图标。** 审查差异时分别核对 PNG 编码、可见像素和透明度。首页脚本、favicon 和客户端图标在 [assets/](../../assets/) 单独维护。

## 更新步骤

1. 按[复现步骤](../../docs/parity-audit.md#准备官方检出)准备官方干净检出和锁定依赖。跟进新版本时使用目标标签或提交。
2. 按[刷新快照和样本](../../docs/compatibility.md#刷新快照和样本)执行导入。若上游重组资源，先同步调整导入脚本、Rust 读取逻辑和本页清单。
3. 检查生成差异，单独核对网格与图标。协议变化时检查[测试样本](../../tests/fixtures/README.md)和受影响的字段、枚举、索引及默认值。
4. 同步本页、兼容性文档及对应的测试结果。注明哪些文件重新生成、哪些沿用，以及如何验证。

## 许可状态

本项目自有 Rust 代码采用 [Apache License 2.0](../../LICENSE)。快照按各自来源的授权条件分发，保留原始归属信息。当前 `@nsringo/weatherkit` 安装包未附独立许可证声明，分发相关协议快照前需确认授权。详见[第三方归属说明](../../THIRD_PARTY_NOTICES.md#协议与依赖)。
