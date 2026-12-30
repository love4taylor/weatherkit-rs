# WeatherKit vendor snapshots

本目录保存构建所需的上游兼容快照。Rust 构建直接从这些文件读取并在编译期嵌入。运行时从二进制读取快照。

## 文件

| 文件 | 用途 |
| --- | --- |
| `wk2-schema.json` | WK2 FlatBuffer 字段、类型、枚举和默认值描述 |
| `wk3-schema.json` | WK3 FlatBuffer 字段、类型、枚举和默认值描述 |
| `air-quality.json` | 空气质量量表与污染物换算数据 |
| `scales.json` | 空气质量指数分类和量表数据 |
| `provider-maps.json` | 供应商天气描述到 Apple 条件的映射 |
| `defaults.json` | 默认天气处理设置，供应商 Token 已清空 |
| `qweather-china-city-list-grid.json` | 按坐标查找和风昨日空气质量接口的地区 ID |
| `icons/` | 上游供应商图标，按上游目录结构保存 |

## 来源

协议和设置快照可由 NSRingo/WeatherKit 官方 `v4.0.0`（`f0bd44f889aa0bce43b6f39f73446bd0f1781bba`）逐字节复现。WK2 和 WK3 schema 使用官方锁文件固定的 `@nsringo/weatherkit@2.2.0`，并结合 WK2 适配器生成。WK2 的 `Pollutant.pollutantType` 根据适配器的读写逻辑标为 `PollutantType` 枚举，保留原有的无符号字节类型。WK3 新增 `weatherEvents` 根表、降水事件字段和枚举，以及天气要点陈述的三个字段。空气质量、量表及供应商映射与上一基线逐字节一致。

导入脚本将 `defaults.json` 的供应商令牌设为 `null`，并按[和风公共域名迁移公告](https://blog.qweather.com/changelog/250615-api-host/)将已停用的默认主机替换为 `api.qweather.com`。[Rust 供应商适配器](../../src/providers/mod.rs) 在请求时按上游 `src/process/Request.mjs` 和 `src/process/Response.mjs` 的逻辑回退到彩云和和风各自的内置默认令牌。跟进上游时一并核对这两个入口与 `src/function/database.mjs`。

和风地区网格原样保存自 [NSRingo/QWeather-Location-Grid 的固定提交](https://github.com/NSRingo/QWeather-Location-Grid/blob/8a4f1aab8c887fad0fd2b837e773dd025b0d456b/data/qweather-china-city-list-grid.json)。与 WeatherKit `v4.0.0` 发布时网格的最近一次文件提交 `4b34c1d5ad78ebb882ae5fd6c578a450cb9a8eae` 逐字节一致。该仓库声明 Apache-2.0，网格由和风天气的 [China City List](https://github.com/qwd/LocationList) 生成。更新时从该项目选定的提交复制 `data/qweather-china-city-list-grid.json`，记录新提交并运行和风历史空气质量协议测试。

供应商图标从 WeatherKit `v4.0.0` 的 `images/icon/v2/` 和 `images/icon/v3/` 原样导入到 [icons](icons)。维护时运行 `node scripts/import-baseline.mjs /path/to/upstream` 同步这些图标和脚本覆盖的协议快照。服务仍通过 `/assets/providers/` 公开这些图标，以保持客户端模块地址不变。

这些文件保留在仓库中作为固定输入。刷新任何文件时，应同时更新本说明、兼容性文档和对应的测试结果。

## 许可状态

仓库自有 Rust 代码采用 [Apache License 2.0](../../LICENSE)。本目录的上游兼容快照按各自来源的授权条件分发。部分协议描述包没有随安装包附带独立许可证声明，对外分发相关快照前需要确认相应授权。保留文件中的原始归属信息。
