# 协议兼容和验收

WeatherKit Rust 对照 NSRingo/WeatherKit 的官方 Worker 入口，检查同一请求在两端得到的响应和实际发出的回源请求。当前基线为 `v4.1.1`。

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

三种格式均要按[差分规则](parity-audit.md#判读结果)核对完整正文。改写 FlatBuffer 时另检查输出长度、解码结果和未知根字段的偏移。遇到未知枚举或布局时，核对其他数据集能否独立更新。具体样本见[协议与天气](parity-audit.md#协议与天气)。

### 按改动选择检查项

| 改动范围 | 检查内容 |
| --- | --- |
| 请求入口 | 有无路径前缀时的主机校验、二进制正文、Apple 认证与代理认证隔离、重复查询、配置剥离、代理地址、逐跳头、可用性去重和顺序 |
| 天气和降水 | 和风实况、逐日、逐小时和分钟降水的 WK3 编码。三种格式的时间轴、降水强度、彩云图标地址及供应商失败回退 |
| 空气质量 | 浓度换算、污染物别名、昨日比较、网格下载失败重试和缓存命中 |
| 预警 | 网页解析、完整标题、列表 ID 与详情匹配。和风正常、失败或结果为空时均检查 Apple 详情链接 |
| HTTP 缓存 | 原样透传、自动解压和改写后分别检查编码、ETag 和缓存策略，见[响应编码与缓存](parity-audit.md#响应编码与缓存) |
| 站点和模块 | 直连和可信反代下的导航、直达链接、复制、键盘操作、二维码和实际下载地址 |
| 发布 | 独立二进制、CLI 和 JSON 配置、分块上传与并行请求、信号处理。修改发布流程时模拟检查失败，核对链接恢复和服务重启 |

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

准备 Python 3 和 `curl`，运行[发布验证脚本](../scripts/verify-release.py)。

```sh
cargo build --locked --release
python3 scripts/verify-release.py target/release/weatherkit
```

脚本将二进制复制到临时目录，以 `PATH=/nonexistent` 启动。检查 CLI 参数、默认与指定路径的配置、HTTP/1.1 TCP 和 Unix socket、代理信任、预警入口、日志分级与脱敏。分块上传时其他请求应能完成，收到 SIGINT 后应等待正在读取的请求结束。

Rust 测试另行检查固定 5 秒回源时限、供应商回退、不同 HTTP 方法的正文处理和大体积上传与解压。Worker 的传输行为用 [workerd 差分](parity-audit.md#运行差分)复核。

### 浏览器验收

在独立测试目录准备 Puppeteer、pngjs 和 jsQR 1.4.0。在一个终端启动候选版。

```sh
config=$(mktemp)
printf '%s\n' '{"Server":{"Port":18792}}' > "$config"
target/release/weatherkit -c "$config"
```

在另一个终端运行[浏览器验证脚本](../scripts/verify-browser.mjs)，将 `tools` 改为实际测试目录。

```sh
tools=/path/to/test-tools
node scripts/verify-browser.mjs http://127.0.0.1:18792 "$tools" "$tools/node_modules/jsqr"
```

再按[可信代理](deployment.md#可信代理)配置直连代理地址，重启候选版，把脚本第一个参数换成代理入口。核对概览、安装、默认设置、旧 `#docs` 回到概览、深链接刷新、历史返回、剪贴板、窄屏键盘和减少动画偏好。脚本会独立解码五种二维码，确认模块下载地址使用浏览器访问的主机和协议。

## 基线与资源

[快照来源](../vendor/weatherkit/SOURCES.md) 记录官方标签、提交、锁定依赖和本地转换。[第三方归属说明](../THIRD_PARTY_NOTICES.md) 列出许可证与署名。

| 资源 | 来源与维护方式 |
| --- | --- |
| `assets/` | 首页、客户端图标和模块由本仓库维护。保留上游 Apache-2.0 声明和资源署名，商标归各权利人 |
| [`wk2-schema.json`](../vendor/weatherkit/wk2-schema.json) | 从 `@nsringo/weatherkit@3.0.0` 的 `WK2.Schema` 导出 |
| [`wk3-schema.json`](../vendor/weatherkit/wk3-schema.json) | 从同一协议包的 `WK3.Schema` 导出 |
| FlatBuffer 根表处理 | 参考 Apache-2.0 的 `@nsnanocat/flatbuffer-root@1.1.0` 和官方适配器，由 Rust 实现选择性回写 |
| 供应商快照 | `vendor/weatherkit/` 保存默认配置、量表、空气质量数据和映射。和风地区网格测试样本来自单独固定的提交 |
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
4. 将审查后的变更应用到工作区，运行受影响的[本地测试](#本地验收)，再从本仓库根目录[运行双端差分](parity-audit.md#运行差分)。分开记录 `PASS`、`WORKER` 与 `LOCAL`，注明哪些资源有变化、哪些经核对后沿用。
