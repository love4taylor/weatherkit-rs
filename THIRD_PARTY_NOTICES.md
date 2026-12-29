# 第三方归属与许可证说明

## 本项目自有内容

Copyright (c) 2026 love4taylor

本项目自有的 Rust 实现、维护脚本、部署配置和项目文档采用 [Apache License 2.0](LICENSE)。上游和第三方内容的许可及归属见下文。

## 上游 WeatherKit 内容

love4taylor 将 [NSRingo/WeatherKit](https://github.com/NSRingo/WeatherKit) 的部分请求处理、数据转换和供应商逻辑移植到 Rust。上游采用 [Apache License 2.0](LICENSE)。相关 Rust 文件头注明了移植范围、主要来源文件和上游已有的署名。上游版本与提交见 [SOURCES.md](vendor/weatherkit/SOURCES.md)。

上游 `package.json` 列出的贡献者为 VirgilClyne、WordlessEcho、001 和 hhh2210。空气质量计算还沿用了 Horatio 在 [PR #107](https://github.com/NSRingo/WeatherKit/pull/107) 中贡献的指数边界和一氧化碳单位换算修复。

## 数据与资源

- `vendor/weatherkit/` 的来源、版本和许可状态记录在 [vendor/weatherkit/SOURCES.md](vendor/weatherkit/SOURCES.md)。
- `@nsnanocat/flatbuffer-root@1.1.0` 的来源记录为 Apache-2.0。`@nsringo/weatherkit@2.2.0` 的协议描述包没有随当前安装包附带独立许可证声明，分发相关快照前需要取得或确认授权。
- `assets/` 中沿用本地参考项目的网页、favicon、客户端图标和模块模板时，保留原始归属、商标和对应许可证。客户端名称、图标和商标不因本文件改变权利归属。
- `vendor/weatherkit/icons/` 中的供应商图标来自 NSRingo/WeatherKit，保留各供应商的图标和商标归属。服务通过 `/assets/providers/` 公开这些文件。
- 和风地区网格来自 Apache-2.0 的 NSRingo/QWeather-Location-Grid 仓库，原始地区数据来自和风天气。固定提交和更新方法见 [SOURCES.md](vendor/weatherkit/SOURCES.md)。

## 测试夹具

`tests/fixtures/` 中的二进制文件是合成协议样本。其生成器和来源记录见 [tests/fixtures/README.md](tests/fixtures/README.md)。夹具使用的上游编码器和协议描述仍按上游或依赖的许可证处理。

## Rust 依赖

`Cargo.toml` 和 `Cargo.lock` 中的 crates 各自适用其许可证。发布包含依赖代码的源码或二进制时，应保留依赖许可证和版权归属信息。

## 分发要求

分发本仓库时，保留 `LICENSE`、本文件、`vendor/weatherkit/SOURCES.md` 以及上游文件中已有的版权和归属信息。
