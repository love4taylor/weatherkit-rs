# 协议兼容和验收

## 基线与资源

上游基线为 NSRingo/WeatherKit 的 `v4.0.0`。按[逐项核对](parity-audit.md)中的命令从官方仓库临时检出目标标签，按该标签的锁文件安装依赖，再从本仓库运行维护命令。

| 资源 | 来源、版本和生成方式 |
| --- | --- |
| 网页、客户端图标和模块 | 直接在本仓库的 `assets/` 维护。保留原仓库 Apache-2.0 声明及资源内的归属信息。客户端名称、图标和商标由对应权利人持有 |
| 供应商图标 | 彩云天气、WAQI 和气象在线的图标取自上游标签，规范副本位于 `vendor/weatherkit/icons/`，嵌入服务并通过 `/assets/providers/` 提供 |
| `vendor/weatherkit/` | 上游协议描述、默认设置、量表、供应商映射、供应商图标和和风地区网格快照。来源与许可状态见 [SOURCES.md](../vendor/weatherkit/SOURCES.md) |
| `vendor/weatherkit/wk3-schema.json` | 从参考锁文件所固定的 `@nsringo/weatherkit@2.2.0` 导出数据描述。安装包未附许可证声明，对外分发这些协议描述前仍需确认授权 |
| `vendor/weatherkit/wk2-schema.json` | 从同一锁定版本的生成读取器探测槽、宽度、枚举和默认值，并参考原 WK2 适配器。权限范围同 WK3 描述 |
| 原 FlatBuffer 根处理器 | 参考 `@nsnanocat/flatbuffer-root@1.1.0` 的 Apache-2.0 包及旧适配器。Rust 在自己的读写器中实现保留原 arena 的选择性回写 |
| 协议夹具 | 合成输入，使用锁定的 Node 编码器独立生成。AQ 夹具来自原仓库相同测试夹具 |

```sh
node scripts/import-baseline.mjs "$upstream"
node scripts/generate-test-fixtures.mjs "$upstream"
```

导入脚本根据上游 `package-lock.json` 校验安装的协议包和根处理器，随后生成当前实现覆盖的 `vendor/weatherkit/` 快照和供应商图标。和风地区网格按 [SOURCES.md](../vendor/weatherkit/SOURCES.md) 中的独立提交更新。上游增加、删除或重组快照时，需要同步调整导入脚本、Rust 消费方、来源记录和测试结果。夹具脚本单独生成 WK2、WK3 合成样本。日常 CI 和发布构建只使用本仓库源文件与 Cargo 锁文件。

## 验收覆盖

| 场景 | 证据 |
| --- | --- |
| 协议回源 | 本地模拟验证有前缀和无前缀路由、二进制请求正文、Apple 认证、重复查询、配置剥离、代理地址重建、逐跳头清理、可用性去重及顺序 |
| WK2、WK3 FlatBuffer | 同时验证数值坐标、单槽更新、未知根偏移保持、目标内未知枚举及未知布局回退、不改正文时的字节相同、单供应商失败下的独立回写 |
| WK3 JSON | 客户端省略 `Accept-Encoding` 且服务自动解压时，GET 和 HEAD 均移除压缩版本的强 ETag，保留弱 ETag。原样透传 gzip 或未压缩响应时保留上游 ETag。改写 JSON 后移除 ETag 和 `Last-Modified`，并发送 `Cache-Control: no-store` |
| 天气 | 模拟和风实况、逐日、逐小时、下一小时降水均完成 WK3 编码，检查数值坐标顺序、时间轴和降水强度。两代 FlatBuffer 和 WK3 JSON 均覆盖彩云图标地址的生成 |
| 空气质量与预警 | 覆盖浓度换算、别名、内置网格查询和风昨日空气质量、预警网页解析和完整标题。模拟和风失败、空结果和正常结果，验证 WK2、WK3 与 JSON 仍返回 Apple 详情页链接 |
| 网站 | Chromium 验证四个视图、深链接刷新、浏览器返回、剪贴板、窄屏键盘操作及减少动画偏好。通过独立 QR 解码验证五种二维码并实测对应模块与索引、Markdown 链接 |
| 服务与限制 | 发布二进制脱离仓库且在 `PATH=/nonexistent` 下运行，经过 HTTP/1.1、TLS HTTP/2、Unix socket、分块 413、并发 503、回源超时、压缩展开上限、SIGINT 在途排空和 SIGTERM 验证 |
| 发布 | 在临时发布目录模拟公网探针失败，核对版本链接恢复和服务重启 |

Rust 禁用回源跳转，和风 API 仅允许 `api.qweather.com` 和 `qweatherapi.com` 的子域名。差分时保留官方默认主机，本站默认使用 `api.qweather.com`。主机名无效时仅跳过对应的和风 API 调用。供应商请求失败时保留原天气数据。彩云实况返回成功却缺少 `wind` 或 `precipitation.local` 时，WK2 按上游行为返回 HTTP 500，JSON 和 WK3 FlatBuffer 保留 Apple 实况。和风网页预警的详情链接单独根据地区 ID 构建，预警正文由 Apple 页面另行请求。连接可复用，认证信息限制在适用的请求和目的地。写入变更后的 FlatBuffer 时，Rust 保留原 arena 以维持未知偏移；示例真实响应约 95 KB，而 Node 对应响应约 35 KB。该差异包含原始 arena 和新编码产品。

复验网页可使用装有 Puppeteer、pngjs 和 jsQR 1.4.0 的独立测试目录，以及使用不同访问地址或 `PUBLIC_ORIGIN` 的回环服务器。

```sh
node scripts/verify-browser.mjs http://127.0.0.1:18792 /path/to/test-tools /path/to/test-tools/node_modules/jsqr
```

## 历史部署性能

以下是迁移时原 Node 部署与 Rust 的测量记录。两端使用同一 Fedora Linux x86_64 主机（Intel N100）、回环 HTTP/1.1 和 keep-alive。启动时间为五次独立启动到首个有效本地响应的中位数，空闲 RSS 在第五次启动后读取 `/proc`。短测试按运行顺序独占测试客户端，数值包含客户端和网络路径的耗时。

| 场景 | 负载 | Node | Rust |
| --- | --- | ---: | ---: |
| 启动到首个响应 | 本地返回 `[]` | 230.30 ms | 18.15 ms |
| 空闲 RSS | 本地首个请求后 300 ms | 107.60 MiB | 9.54 MiB |
| 本地响应吞吐 / p95 | 16 并发，2,000 请求，相同 2 B 回包；两端均为发布二进制 | 1,977.77/s / 13.41 ms | 7,911.46/s / 4.68 ms |
| 本地模拟 Apple 吞吐 / p95 | 8 并发，600 请求，相同 392 B WK3 样本；Node 工作树与 Rust 优化测试入口连接同一个模拟上游 | 182.38/s / 47.40 ms | 195.00/s / 42.00 ms |
| 真实 Apple 回源吞吐 / p95 | 3 并发，各 15 请求，使用相同 Apple 数据集和认证，两端均为发布二进制 | 11.86/s / 457.37 ms | 20.41/s / 154.02 ms |

真实回源包含 Apple 网络波动，两个测量窗口中的响应分别为 32,672 B 与 32,624 B。启动和 RSS 对比取自请求覆盖解析加固前的首个候选版本。
