# 协议兼容和验收

WeatherKit Rust 对照 NSRingo/WeatherKit 的官方入口，检查同一请求在两端得到的响应和实际发出的回源请求。当前基线为 `v4.1.1`。

| 要做的事 | 从这里开始 |
| --- | --- |
| 查看哪些行为与官方不同 | [兼容性审计](parity-audit.md#本站差异) |
| 运行本地测试或检查发布包 | [本地验收](#本地验收) |
| 与官方实现逐项比较 | [复现差分](parity-audit.md#复现) |
| 跟进协议包或刷新样本 | [基线与资源](#基线与资源) |
| 发布或回滚服务 | [部署和回滚](deployment.md) |

## 验收覆盖

### 三种天气响应

| 入口 | 坐标 | 改写时重点核对 |
| --- | --- | --- |
| WK2 FlatBuffer | 数值 | 逐小时降雪字段、预警新旧布局、缺失的根对象和 `NaN` |
| WK3 FlatBuffer | 数值 | 坐标顺序、未知字段、不可编码时的局部回退 |
| WK3 JSON | 数值 | 字段缺失与 `null`、标量形态、空对象和带 BOM 的正文 |

两代 FlatBuffer 都要检查未改写时正文逐字节相同。改写时，Rust 保留原始缓冲区，让未知根字段的偏移仍然有效。遇到未知枚举或布局时，核对其他数据集能否独立更新。具体异常和回退见[协议与天气](parity-audit.md#协议与天气)。

### 按改动选择检查项

| 改动范围 | 检查内容 |
| --- | --- |
| 请求入口 | 有无路径前缀、二进制正文、Apple 认证、重复查询、配置剥离、代理地址、逐跳头、可用性去重和顺序 |
| 天气和降水 | 和风实况、逐日、逐小时和分钟降水的 WK3 编码。三种格式的时间轴、降水强度、彩云图标地址及供应商失败回退 |
| 空气质量 | 浓度换算、污染物别名、昨日比较和内置网格查找 |
| 预警 | 网页解析、完整标题、列表 ID 与详情匹配。和风正常、失败或结果为空时均检查 Apple 详情链接 |
| HTTP 缓存 | 原样透传、自动解压和改写后分别检查编码、ETag 和缓存策略，见[响应编码与缓存](parity-audit.md#响应编码与缓存) |
| 站点和模块 | 两种运行模式、导航、直达链接、复制、键盘操作、二维码和实际下载地址 |
| 发布 | 独立二进制、请求与并发限制、信号处理。在临时发布目录模拟公网检查失败，核对链接恢复和服务重启 |

## 本地验收

以下命令均从仓库根目录运行。日常构建和 Rust 测试只使用本仓库的快照、样本和 `Cargo.lock`。

### Rust 检查

使用稳定版 Rust 工具链。协议用例集中在 [src/protocol_tests.rs](../src/protocol_tests.rs)。

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

### 发布二进制

准备 Python 3、支持 HTTP/2 的 `curl` 和 `openssl`。[发布验证脚本](../scripts/verify-release.py) 使用本地模拟上游。

```sh
cargo build --locked --release
python3 scripts/verify-release.py target/release/weatherkit
```

验证时程序脱离仓库运行，`PATH=/nonexistent`。检查默认回环监听、HTTP/1.1、TLS HTTP/2、Unix socket、日志脱敏和信号排空。分块正文超限应返回 413，读取名额用尽时新的上传应返回 503，普通无正文请求仍能成功。两种运行模式下预警详情超额均应返回 429。

Rust 测试另行核对回源超时、解压上限、请求处理名额的释放、预警限流窗口重置和二维码生成任务取消后的并发限制。

- **连接与 TLS**。验证单连接上限、HTTP/2 空闲释放、在途请求保护和 TLS 1.2 兼容性。限制 HTTP/2 流量控制窗口，让下载耗时超过空闲超时，逐字节比对慢速和正常下载的首页。若本机 OpenSSL 列出 `X25519MLKEM768`，额外验证仅指定该组的 TLS 1.3 握手。脚本会报告执行或跳过的结果。
- **代理与参数**。核对可信地址列表缺省、JSON 配置和环境变量覆盖时模块生成的公开地址。查询参数和 `$argument` 超过解析预算时均应返回 400 并记录 `argument-budget`。

### 浏览器验收

在独立测试目录准备 Puppeteer、pngjs 和 jsQR 1.4.0。先在一个终端启动本地候选版。若已配置 `PUBLIC_ORIGIN`，请确保它与测试访问地址一致，或在测试进程中取消该设置。

```sh
ARGUMENT_MODE=module HOST=127.0.0.1 PORT=18792 target/release/weatherkit
```

在另一个终端运行[浏览器验证脚本](../scripts/verify-browser.mjs)，将 `tools` 改为实际测试目录。

```sh
tools=/path/to/test-tools
node scripts/verify-browser.mjs http://127.0.0.1:18792 "$tools" "$tools/node_modules/jsqr" module
```

完成后停止候选版，把启动命令和脚本末尾的 `module` 都改为 `hono`，再跑一次。脚本检查四个视图、深链接刷新、历史返回、剪贴板、窄屏键盘、减少动画偏好和文档入口，并独立解码五种二维码、核对模块内容。

## 基线与资源

[快照来源](../vendor/weatherkit/SOURCES.md) 记录官方标签、提交、锁定依赖和本地转换。[第三方归属说明](../THIRD_PARTY_NOTICES.md) 列出许可证与署名。

| 资源 | 来源与维护方式 |
| --- | --- |
| `assets/` | 首页、客户端图标和模块由本仓库维护。保留上游 Apache-2.0 声明和资源署名，商标归各权利人 |
| [`wk2-schema.json`](../vendor/weatherkit/wk2-schema.json) | 从 `@nsringo/weatherkit@3.0.0` 的 `WK2.Schema` 导出 |
| [`wk3-schema.json`](../vendor/weatherkit/wk3-schema.json) | 从同一协议包的 `WK3.Schema` 导出 |
| FlatBuffer 根表处理 | 参考 Apache-2.0 的 `@nsnanocat/flatbuffer-root@1.1.0` 和官方适配器，由 Rust 实现选择性回写 |
| 供应商快照 | `vendor/weatherkit/` 保存默认配置、量表、空气质量数据和映射。和风地区网格来自单独固定的提交 |
| 供应商图标 | 彩云、WAQI、气象在线的图标保存在 `vendor/weatherkit/icons/`，嵌入二进制并经 `/assets/providers/` 提供 |
| [协议样本](../tests/fixtures/README.md) | WK2、WK3 天气样本由锁定的 Node 编码器生成。WK3 空气质量样本沿用官方合成夹具 |

协议描述包未随安装包附带独立许可声明。对外分发 WK2、WK3 快照前需确认授权。

### 刷新快照和样本

**每次跟进上游版本或指定提交，都要重新导入快照、生成样本并运行双端差分。** 日常构建或仅复验现有基线时可跳过重新生成。

按[准备官方检出](parity-audit.md#准备官方检出)安装目标版本的锁定依赖，全程使用同一个 `$upstream`。以下两个脚本会覆盖仓库中的文件。可先在本项目的临时副本中生成，再与工作区逐项比较。

```sh
node scripts/import-baseline.mjs "$upstream"
node scripts/generate-test-fixtures.mjs "$upstream"
git status --short -- vendor/weatherkit tests/fixtures
git diff --stat -- vendor/weatherkit tests/fixtures
```

1. 对照上游资源清单审查全部生成差异，包括新增、删除和重组的文件。核对默认配置中的空凭据和 WK2、WK3 天气样本。资源结构有变时同步调整导入脚本、Rust 读取逻辑及来源记录，重新生成并复核。
2. 导入脚本会覆盖[供应商图标](../vendor/weatherkit/SOURCES.md#供应商图标)。若仅 PNG 编码不同，解码后的可见像素和透明度均一致，保留本地优化版本。
3. 每次单独对照[和风地区网格](../vendor/weatherkit/SOURCES.md#和风地区网格)的固定提交核对本地文件。导入脚本不更新该网格。
4. 将审查后的变更应用到工作区，运行受影响的[本地测试](#本地验收)，再从本仓库根目录[运行双端差分](parity-audit.md#运行差分)。分开记录 `PASS` 与 `LOCAL`，注明哪些资源有变化、哪些经核对后沿用。

## 历史部署性能

以下为首次迁移时的测量，仅供追溯。两端使用同一台 Fedora Linux x86_64 主机（Intel N100）、回环 HTTP/1.1 和 keep-alive。每轮独占测试客户端，耗时包含客户端和网络路径。

| 指标 | Node | Rust |
| --- | ---: | ---: |
| 启动至本地首次返回 `[]`，五次中位数 | 230.30 ms | 18.15 ms |
| 第五次启动后，首个请求结束 300 ms 时的空闲 RSS | 107.60 MiB | 9.54 MiB |

| 场景 | 并发 / 请求数 | Node 吞吐 / p95 | Rust 吞吐 / p95 |
| --- | ---: | ---: | ---: |
| 本地响应，2 B | 16 / 2,000 | 1,977.77/s / 13.41 ms | 7,911.46/s / 4.68 ms |
| 模拟 Apple，392 B WK3 样本 | 8 / 600 | 182.38/s / 47.40 ms | 195.00/s / 42.00 ms |
| 真实 Apple 回源 | 3 / 15 | 11.86/s / 457.37 ms | 20.41/s / 154.02 ms |

- 启动与 RSS 数据来自请求参数解析加固前的首个候选版，RSS 由 `/proc` 读取。
- 本地响应和真实回源使用发布二进制。模拟 Apple 时，Node 工作树和 Rust 优化测试入口连接同一模拟服务。
- 真实回源使用相同的数据集和认证，每端 15 次请求。两次测量的响应分别为 32,672 B 和 32,624 B，结果受网络波动影响。
