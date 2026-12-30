# WeatherKit Rust 维护指南

本项目将 [NSRingo/WeatherKit](https://github.com/NSRingo/WeatherKit) 的 WeatherKit 代理行为移植到 Rust。以当前基线的官方入口为准，保持 **bug-for-bug 兼容**。先用相同输入复现，再修改 Rust。保留上游的异常、字段丢弃和回退行为，官方修复后同步跟进。

[构建和测试](#构建和测试) · [跟进上游](#跟进上游) · [请求处理和日志](#修改请求处理和日志) · [站点和模块](#修改站点和安装模块) · [文档维护](#文档维护约定)

| 目录 | 维护范围 |
| --- | --- |
| `src/` | 请求处理、协议读写、供应商适配和 HTTP 服务。优先复用已有数据结构与转换逻辑 |
| `assets/` | 站点、客户端图标和五种模块。首页脚本、favicon 和客户端图标由本站维护 |
| `vendor/weatherkit/` | 运行时使用的上游快照和供应商图标。基线、独立来源与许可见 [SOURCES.md](vendor/weatherkit/SOURCES.md) |
| `tests/fixtures/` | [协议测试样本](tests/fixtures/README.md)，与 [src/protocol_tests.rs](src/protocol_tests.rs) 配合使用 |
| `scripts/`、`deploy/` | 差分、导入、验收和发布脚本，以及运行配置和 systemd 示例 |

## 构建和测试

在仓库根目录使用稳定版 Rust 和 `Cargo.lock`。构建与运行只依赖本仓库纳入版本控制的资源，Node 和临时上游检出仅用于维护与验证。

```sh
cargo build --locked --release
HOST=127.0.0.1 PORT=8787 target/release/weatherkit
```

代码检查与 CI 保持一致。修改协议行为时，优先扩展已有测试和夹具，覆盖受影响的入口、响应和回退分支。

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

验收发布二进制时，构建后运行 `python3 scripts/verify-release.py target/release/weatherkit`。脚本使用本地模拟上游，需要 Python 3、支持 HTTP/2 的 `curl` 和 `openssl`。其他检查见[协议兼容和验收](docs/compatibility.md)，部署按[部署和回滚](docs/deployment.md)执行。

## 行为兼容原则

### 按入口配对

| Rust 模式 | 官方对照入口 | 参数行为 |
| --- | --- | --- |
| `module`（默认） | 客户端适配器及 Request、Response | 非空 `$argument` 优先于查询配置，空头回退到查询配置 |
| `hono` | 原生 Hono | 仅使用服务端配置 |

同时核对响应和实际发出的上游请求。统计次数前等待并发请求结束。说明脚本归一化了哪些字段，分开报告双端差分（`PASS`）和本站检查（`LOCAL`）。用户指定的差异和本站扩展记录在[本站差异](docs/parity-audit.md#本站差异)。

### 按协议验证

- 分别核对 WK2、WK3 FlatBuffer 和 WK3 JSON 的坐标类型、数据集选择和字段读写。WK2 和 WK3 均检查数值坐标，包含尾零和负零。
- 按改动覆盖字段缺失、`null`、空字符串、零、数字字符串、`NaN`、数组边界及跨日时间。
- 供应商失败时，核对 HTTP 状态、Apple 原值的去留和其他产品能否继续更新。升级时复测[已知上游异常](docs/parity-audit.md#上游异常)。

## 跟进上游

### 选择基线

1. 从 [SOURCES.md](vendor/weatherkit/SOURCES.md) 确认现有基线。默认按版本号选择最新稳定版，用户指定预发布版或提交时以指定版本为准。已有基线包含目标更新时，保留现有基线并记录核对结果。
2. 行为对照、差分、快照和样本统一使用官方 `NSRingo/WeatherKit` 的干净检出及其锁文件。不得访问本地修改版或依赖相邻项目目录。参考[复现步骤](docs/parity-audit.md#复现)，将检出目标换成本次版本。
3. 尽量对照目标版本的官方 CHANGELOG 和 GitHub Release 查漏，结合 Rust 重构的实际范围判断哪些改动适用。说明缺失或与实现有出入时，以官方入口的行为和差分结果为准。
4. 比较基线和目标的差异，沿实际入口检查协议转换、供应商回退、默认值、请求参数、站点、模块和使用文档。在现有 Rust 实现及仓库资源上移植适用改动，保留本站部署方式、模块标识和安装域名规则。

### 核对快照和样本

**每次跟进都审查 `vendor/weatherkit/`。** 以上游当次提供的资源为准，不固定文件数量或名称。

- 逐项核对 WK2、WK3 schema、空气质量数据、量表、供应商映射、默认设置和供应商图标。检查字段、枚举、索引、默认值及其语义。和风地区网格按 `SOURCES.md` 的独立来源核对。
- 上游增加、删除或重组资源时，同步调整导入脚本、Rust 读取逻辑、来源记录和受影响的测试。按目标版本和锁定依赖增删快照，逐项审查生成差异。提交的默认配置保持空凭据。
- 更新 `SOURCES.md` 中的标签、提交、来源、适用依赖版本和许可证信息，说明本地转换及沿用的快照。直接移植代码时保留版权和署名，在对应 Rust 文件头注明来源文件和移植范围，按需同步[第三方归属说明](THIRD_PARTY_NOTICES.md)。

### 更新与验收

**每次跟进上游版本或指定提交，都要用同一个官方检出目录 `$upstream` 依次执行以下三项。** 即使更新说明未提及资源变化，也要重新生成快照和样本。前两项会写入仓库，按[刷新快照和样本](docs/compatibility.md#刷新快照和样本)审查全部生成差异、保留本地资源优化并单独核对和风地区网格，再运行双端差分。

| 任务 | 命令 |
| --- | --- |
| 导入快照和供应商图标 | `node scripts/import-baseline.mjs "$upstream"` |
| 生成 WK2、WK3 样本 | `node scripts/generate-test-fixtures.mjs "$upstream"` |
| 对相同输入运行双端差分 | `node scripts/verify-parity.mjs "$upstream"` |

更新站点和模块资源中的上游版本标签，同步文档和样本来源。版本标签属于发布内容，禁止用运行时环境变量覆盖。复验受影响的入口，重点检查两代协议的数值坐标、供应商回退和预警详情。将目标版本、实际差异和结果写入[兼容性审计](docs/parity-audit.md)。

## 修改请求处理和日志

### 配置和凭据

- 修改参数解析时按[入口配对规则](#按入口配对)验证两种模式。启动配置要覆盖两种情况，可执行文件旁没有 `settings.json` 时仍能默认启动，显式指定的 `WEATHERKIT_CONFIG` 不可读时启动失败。
- 同步核对 [JSON 示例](deploy/settings.example.json) 的 `Server` 等设置、[环境变量示例](deploy/weatherkit.env.example)和[运行配置](docs/deployment.md#运行配置)。
- 分别验证快照中的空 Token 和运行时回退。对照官方数据库、请求及响应处理代码，用模拟供应商检查省略、留空、服务端配置和客户端覆盖。全部留空时仍使用官方内置值。检查彩云请求路径和和风 `X-QW-Api-Key` 头，公开页面与样本保持空凭据。

### 回源、预警和日志

- **回源**。按可信代理设置解析客户端 IP，供应商需要时用解析结果生成转发头。每个供应商只使用适用的认证。保持 Apple 认证头和 [Cookie 的转发边界](docs/parity-audit.md#cookie-作用域)。
- **预警**。保留 Apple 详情页样式，由 `/api/v1/weatherAlerts` 提供供应商数据。同时核对列表生成的 ID 和详情按 ID 查询的结果。
- **日志**。默认 `LOG_LEVEL=WARN`、`LOG_REDACT=true`，旧值 `ALL` 是 `DEBUG` 的别名。用 `request_id` 串联单行键值事件。仅在 `diagnostics::raw_debug()` 允许时记录原始 URL、头部、正文与完整配置。
- **脱敏**。用合成凭据验证脱敏和完整输出。核对首页、安装页、默认设置、`/index.md`、`/llms.txt` 及五种模块说明中的脱敏状态。

## 修改站点和安装模块

| 范围 | 保留的行为 |
| --- | --- |
| 模块标识 | 保留 WeatherKit 命名、作者署名和 `Enhancement` 分类。省略 iRingo、BoxJS、客户端自定义 endpoint 及 `openUrl`、`homepage`、`date` |
| 公开地址 | 安装链接、模块规则、相关请求头和内置供应商图标优先使用 `PUBLIC_ORIGIN`，缺省时按请求和可信代理设置推导。用实际 Host 验证模块和图标下载 |
| `module` | 提供使用文档，只暴露对应客户端支持的设置 |
| `hono` | 保留安装入口和只读公开设置，移除使用文档、参数说明和模块自定义参数。旧 `#docs` 链接回到概览 |
| 两种模式 | 保留 Apple 原始查询参数，特别是预警详情的 `ids` 和 `lang` |

继续使用原生 HTML、CSS 和 JavaScript。修改脚本时检查 HTML 引用的缓存版本。调整导航或表单后，验证 `#overview`、`#install`、`#defaults`、`#docs` 直达和相关查询参数，检查手机端、键盘、复制及二维码。

设置项、安装步骤或模块行为有变时，同步核对首页、`assets/index.md`、`assets/llms.txt`、`README.md` 和五种模块。按[浏览器验收](docs/compatibility.md#浏览器验收)分别运行 `scripts/verify-browser.mjs`，末尾模式参数须与服务的 `ARGUMENT_MODE` 一致。

## 文档维护约定

今后新增或修改文档时，按读者要完成的任务组织内容。先更新对应主题的主文档，其他页面保留必要摘要并链接到具体章节。

| 文件 | 读者和内容 |
| --- | --- |
| [README.md](README.md) | 面向用户。开头说明用途、对 NSRingo/WeatherKit 官方实现的 bug-for-bug 重构目标和安装入口，再写最小启动步骤、常用设置、隐私影响和常见问题 |
| [docs/deployment.md](docs/deployment.md) | 面向部署者。按准备、配置、发布、验收、回滚和排障排列，明确区分程序默认值、systemd 示例和脚本参数 |
| [docs/compatibility.md](docs/compatibility.md) | 面向验证者。按改动选择检查项，写清依赖、命令、预期结果、快照和样本来源 |
| [docs/parity-audit.md](docs/parity-audit.md) | 面向核对上游行为的维护者。开头列当前基线、验证结果和待验项，按主题记录差异与回退。复现步骤和升级历史分开 |
| `AGENTS.md` | 面向后续维护任务。保留长期约定、操作入口和验收要求，具体版本数据归入来源记录和审计文档 |

### 更新后检查

1. **便于查找**。长文开头给出导航。操作用有序步骤，配置和行为对照用短表格。单元格需要解释多个场景时，拆成小节或分行说明。
2. **区分当前与历史**。更新现有章节，避免在文末反复追加同一主题。历史测量注明版本或环境，分清双端差分、本站检查和未验证项。
3. **核对示例**。对照实际代码、脚本和示例文件检查默认值、命令、路径和参数。使用通用占位符，避免写入真实凭据、主机发布目录编号或临时状态。
4. **检查引用**。预览 Markdown，核对表格、代码块、相对链接和标题锚点。改名或移动章节时同步更新引用方。运行 `git diff --check`，如实说明实际执行的验证和未覆盖范围。
