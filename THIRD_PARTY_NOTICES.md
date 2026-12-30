# 第三方归属与许可证说明

Copyright (c) 2026 love4taylor

本项目自有的 Rust 实现、维护脚本、部署配置和项目文档采用 [Apache License 2.0](LICENSE)。上游代码、数据、图标及依赖各自适用其来源的许可条件。

## 上游 WeatherKit

love4taylor 将 [NSRingo/WeatherKit](https://github.com/NSRingo/WeatherKit) 的部分请求处理、数据转换和供应商逻辑移植到 Rust。上游采用 Apache License 2.0。相关 Rust 文件头保留原有署名，并注明主要来源文件和移植范围。对应的版本和提交见[上游基线](vendor/weatherkit/SOURCES.md#当前基线)。

- 上游 `package.json` 列出的贡献者为 VirgilClyne、WordlessEcho、001 和 hhh2210。
- 空气质量计算沿用了 Horatio 在 [PR #107](https://github.com/NSRingo/WeatherKit/pull/107) 中贡献的指数边界和一氧化碳单位换算修复。

## 协议与依赖

| 组件 | 许可与归属 |
| --- | --- |
| `@nsnanocat/flatbuffer-root@1.1.0` | FlatBuffer 根表处理器，来源记录为 Apache-2.0 |
| `@nsringo/weatherkit@2.2.1` | WK2、WK3 协议描述的来源。当前安装包未附独立许可证声明，分发相关快照前需取得或确认授权 |
| [协议测试样本](tests/fixtures/README.md) | 二进制样本由合成数据生成。使用的上游编码器和协议描述仍适用各自的许可证 |
| Rust 依赖 | [Cargo.toml](Cargo.toml) 和 [Cargo.lock](Cargo.lock) 中的各个 crate 适用各自的许可证 |

## 数据与资源

| 资源 | 来源与归属 |
| --- | --- |
| [协议、配置和数据快照](vendor/weatherkit/SOURCES.md#文件) | 各文件的来源、版本及本地转换见快照记录 |
| [和风地区网格](vendor/weatherkit/SOURCES.md#和风地区网格) | 来自采用 Apache-2.0 的 NSRingo/QWeather-Location-Grid，原始地区数据由和风天气提供 |
| [站点与客户端模块](assets/) | 沿用本地参考项目的网页、favicon、客户端图标和模块模板，保留原始归属及对应许可证。客户端名称、图标和商标归各权利人所有 |
| [供应商图标](vendor/weatherkit/icons/) | 来自 NSRingo/WeatherKit，通过 `/assets/providers/` 提供。图标和商标归各供应商所有 |

## 分发要求

- 分发本仓库时，保留 [LICENSE](LICENSE)、本文件、[快照来源记录](vendor/weatherkit/SOURCES.md)和上游文件中已有的版权及归属信息。
- 发布包含依赖代码的源码或二进制时，保留依赖的许可证和版权归属信息。
