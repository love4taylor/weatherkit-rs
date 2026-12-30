# WeatherKit Rust 维护指南

本项目将 [NSRingo/WeatherKit](https://github.com/NSRingo/WeatherKit) 的 WeatherKit 代理行为移植到 Rust。`src/` 实现请求处理和供应商适配，`assets/` 保存站点与客户端模块，`vendor/weatherkit/` 保存运行时使用的上游数据快照，`tests/fixtures/` 保存协议测试样本。

## 行为兼容原则

- 以当前基线的官方入口实际行为为准，做到 bug-for-bug 兼容。修复前先用相同输入复现，保留上游的异常、字段丢弃和回退行为。升级时复测已知缺陷，官方修复后同步跟进。用户指定的差异和本站扩展单独记录在 [兼容性审计](docs/parity-audit.md)。
- 分别验证 WK2、WK3 FlatBuffer 和 WK3 JSON 的坐标类型、数据集选择和字段读写。按改动覆盖字段缺失、`null`、空字符串、零、数字字符串、`NaN`、数组边界和跨日时间。供应商失败时核对 HTTP 状态、Apple 原值的去留和其他产品能否继续更新。
- 差分按入口配对。默认 `ARGUMENT_MODE=module` 对照官方客户端适配器及 Request、Response，`hono` 对照官方原生 Hono 入口。核对响应和实际发出的上游请求，统计次数前等并发请求结束。记录差分脚本归一化的字段，分别报告双端差分（`PASS`）和本站检查（`LOCAL`）。

## 跟进上游

1. 上游行为、差分基准、vendor 快照和测试样本统一以 `NSRingo/WeatherKit` 官方仓库的干净检出为准。使用官方标签及其锁文件，维护流程不得访问本地修改版或依赖相邻的项目目录。用 [vendor/weatherkit/SOURCES.md](vendor/weatherkit/SOURCES.md) 确认当前基线。默认按版本号选择最新稳定版，用户指定预发布版或提交时按指定版本核对。基线已包含目标更新时，记录核对结果即可。
2. 对照基线和目标版本的差异，沿请求入口核对实际行为。关注 WK2、WK3、JSON 的数据转换与回退，天气、空气质量和预警供应商，默认值与请求参数，以及站点、安装模块与使用文档。把适用改动移植到 `src/` 和仓库内的资源，在本仓库现有的 Rust 实现上保持兼容。保留本项目约定的部署方式、模块标识和安装域名规则。
3. 每次都审查 `vendor/weatherkit/`。逐项核对当前上游提供的所有快照，不把文件数量或现有文件名当成固定接口。当前文件包括 WK2、WK3 schema、空气质量数据、量表、供应商映射和默认配置。按目标标签及其锁定的依赖版本新增、修改或移除对应快照，同时调整 Rust 消费方和受影响的测试样本。检查字段、枚举、索引、默认值及其语义。更新 `SOURCES.md` 中的标签、提交、来源、适用的依赖版本和许可证信息，交代本地转换与快照沿用情况。提交的默认配置保留空凭据。
4. 使用 `node scripts/verify-parity.mjs /path/to/upstream` 对同一组输入运行差分。需要时用 `node scripts/import-baseline.mjs /path/to/upstream` 更新当前导入脚本覆盖的 vendor 快照和供应商图标，用 `node scripts/generate-test-fixtures.mjs /path/to/upstream` 生成 WK2、WK3 样本。和风地区网格的独立来源见 `SOURCES.md`。若上游增加、删除或重组快照，先调整导入脚本、Rust 消费方和来源记录，再逐项审查生成差异。首页脚本、favicon 和客户端图标直接在本仓库的 `assets/` 维护。临时检出和 Node 仅用于维护比对，Rust 构建和运行使用本仓库已纳入版本控制的文件。
5. 更新站点和模块资源中的上游版本标签，按需同步文档和样本来源。版本标签属于发布内容，不通过运行时环境变量覆盖。使用相同的测试输入验证受影响的入口，特别是 WK3 数值坐标、供应商回退和预警详情。用 [docs/compatibility.md](docs/compatibility.md) 中的核对步骤补充验证，在 [docs/parity-audit.md](docs/parity-audit.md) 记录目标版本、实际差异和验证结果。

直接移植上游代码时，保留已有的版权和署名，在对应 Rust 文件头注明来源文件及移植范围，按需同步 [第三方归属说明](THIRD_PARTY_NOTICES.md)。

## 构建和测试

使用稳定版 Rust 工具链和仓库的 `Cargo.lock`。本地构建并运行服务的命令如下。

```sh
cargo build --locked --release
HOST=127.0.0.1 PORT=8787 target/release/weatherkit
```

本地代码检查与 CI 使用以下命令。修改协议行为时，优先复用 `src/protocol_tests.rs` 和 [测试样本](tests/fixtures/README.md)，覆盖受影响的入口、响应和回退分支。

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

需要验证发布二进制时，构建后运行 `python3 scripts/verify-release.py target/release/weatherkit`。脚本使用本地模拟上游，需要 Python 3、`curl` 和 `openssl`。部署按 [docs/deployment.md](docs/deployment.md) 执行。

## 修改请求处理和日志

- 优先复用 Rust 已有的数据结构、转换和供应商适配逻辑。修改参数解析时，核对 `module` 下非空 `$argument` 优先于查询配置、空头回退到查询配置，以及 `hono` 下仅使用服务端配置的行为。
- 默认配置快照中的空 Token 与运行时回退分别核对。跟进彩云和和风时，对照官方数据库及请求、响应处理代码，用模拟供应商验证省略、留空、服务端配置和客户端覆盖。全部留空时仍应使用官方内置值。检查彩云请求路径和和风 `X-QW-Api-Key` 头，公开页面和样本保持凭据为空。
- 修改启动配置时，验证可执行文件旁缺少可选 `settings.json` 时能按默认设置启动，显式指定的 `WEATHERKIT_CONFIG` 文件不可读时启动失败。同步检查 [JSON 示例](deploy/settings.example.json) 的 `Server` 等设置、[环境变量示例](deploy/weatherkit.env.example) 和[部署文档](docs/deployment.md)。
- 按可信代理设置确定客户端 IP。供应商需要客户端 IP 时，基于已解析的地址生成对应转发头。供应商请求使用该供应商需要的认证，保留 Apple 认证头和 Cookie 的原有转发边界。
- 预警详情保留 Apple 页面样式，由项目的 `/api/v1/weatherAlerts` 提供供应商预警数据。修改预警入口时同时核对列表生成的 ID 与详情接口按 ID 查询的结果。
- 日志默认 `LOG_LEVEL=WARN`、`LOG_REDACT=true`，旧值 `ALL` 是 `DEBUG` 的别名。用 `request_id` 串联单行键值事件。只有 `diagnostics::raw_debug()` 允许记录原始 URL、头部、正文和完整配置。用合成凭据验证脱敏与完整输出，核对首页、安装页、默认设置、Markdown、llms.txt 和五种模块说明的脱敏状态。

## 修改站点和安装模块

- 同步上游模板时保留本站的 WeatherKit 命名、作者署名和 `Enhancement` 分类。继续省略 iRingo 标识、BoxJS、客户端自定义 endpoint 以及 `openUrl`、`homepage`、`date` 字段。
- 继续用原生 HTML、CSS 和 JavaScript 维护站点。改动导航或表单时，核对 `#overview`、`#install`、`#defaults`、`#docs` 的直达行为和相关查询参数，检查手机端、键盘操作及复制和二维码。修改站点脚本时，同步检查 HTML 引用的缓存版本。
- 安装链接、模块规则、相关请求头和内置供应商图标统一使用服务确定的公开地址。配置 `PUBLIC_ORIGIN` 时优先使用它，否则根据访问请求和可信代理设置推导。用实际请求 Host 验证模块和图标下载。
- 设置项、安装步骤或模块行为发生变化时，同步核对首页、`assets/index.md`、`assets/llms.txt`、`README.md` 和五种模块。用 `scripts/verify-browser.mjs` 分别检查两种模式，末尾参数与服务的 `ARGUMENT_MODE` 一致。
- `module` 提供使用文档，模块只暴露对应客户端支持的设置。`hono` 保留安装入口和只读的公开设置，移除使用文档、参数说明和模块自定义参数，旧 `#docs` 链接回到概览。两种模式都要保留 Apple 原始查询参数，特别是预警详情的 `ids` 和 `lang`。
