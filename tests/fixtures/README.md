# WK2 和 WK3 协议测试样本

本目录保存合成的 FlatBuffer 样本，坐标和观测值均为虚构数据，未使用 Apple 的真实响应。日常测试直接读取仓库中的文件，无需重新生成。

| 样本 | 内容 | 验证重点 |
| --- | --- | --- |
| [wk2-weather.synthetic.bin](wk2-weather.synthetic.bin) | 实况气温和来源信息 | WK2 实况读写 |
| [wk3-weather.synthetic.bin](wk3-weather.synthetic.bin) | 实况、逐日和逐小时预报 | 按时次改写、遇到未知枚举时独立更新其他产品 |
| [wk3-aq.synthetic.bin](wk3-aq.synthetic.bin) | 空气质量和其他不透明表 | 核对二进制字段值，验证回写后原始缓冲区完整保留 |

## 样本来源

### 天气

[生成脚本](../../scripts/generate-test-fixtures.mjs)使用 NSRingo/WeatherKit 锁定的 SDK 编码两份天气样本。跟进 `v4.0.1` 时已重新生成，两份文件均与原有样本逐字节一致。依赖版本见[快照来源](../../vendor/weatherkit/SOURCES.md#当前基线)。

- [FlatBuffer 测试](../../src/flat.rs)在 WK3 天气样本的副本中写入未知天气状况枚举，保留原文件。
- [差分脚本](../../scripts/verify-parity.mjs)另行构造包含 `weatherEvents` 的 WK3 样本，用于检查该字段能否原样透传。

### 空气质量

`wk3-aq.synthetic.bin` 来自 NSRingo/WeatherKit PR #108 在提交 `a1defe6465ca5098bfce32d1574c1e2ddf2af4e2` 中的独立空气质量编码器。

根表槽位 `0` 保存空气质量。槽位 `1`、`2`、`3`、`4`、`5`、`9`、`14` 和 `17` 刻意放入不透明表，只验证这些数据能否保留。不能据此推断服务支持解析这些槽位对应的天气产品。

## 更新天气样本

[准备官方检出](../../docs/parity-audit.md#准备官方检出)并安装锁定依赖后，在同一个终端从本仓库根目录运行以下命令。**脚本会覆盖两份天气样本，空气质量样本保持不变。**

```sh
node scripts/generate-test-fixtures.mjs "$upstream"
git diff --stat -- tests/fixtures
cargo test --locked
```

若二进制内容变化，对照上游编码器和[协议快照](../../vendor/weatherkit/SOURCES.md#文件)检查字段、枚举和默认值，更新对应的[协议测试](../../src/protocol_tests.rs)及本页的来源记录。
