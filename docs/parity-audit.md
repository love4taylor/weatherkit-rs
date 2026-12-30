# WeatherKit 与原版逐项核对

隔离差分以 NSRingo/WeatherKit 官方 `v4.0.0`（`f0bd44f889aa0bce43b6f39f73446bd0f1781bba`）及其锁文件为基准。协议行为与官方入口配对验证，自托管站点、模块和部署入口按本项目的约定验收。

验证包括隔离差分、浏览器验收和独立发布二进制检查。部署复验步骤见[部署文档](deployment.md)。

| 范围 | 已验证 | 剩余项 |
| --- | --- | --- |
| 静态站点与模块 | 核对五种模块、两个 favicon、两个页面脚本、五个客户端图标、首页、Markdown、llms.txt、缓存头和模块目录入口。五种模块已有 `v1/airQualityScale`、`v2/weather`、`v3/weather` 转发。Chromium 验证四个视图、上游版本链接、深链接、剪贴板、返回历史、窄屏键盘、五个模块和五个二维码 | 真机各客户端仍待验证 |
| 可用性与空气质量量表 | 可用性能力顺序和去重配对一致，HTTP 503 数组仍补齐能力，非法 JSON 返回 500。中港量表语言映射、版本后缀、未支持语言和 Apple 回源配对一致 |
| 天气预警 | 五种模块的预警详情匹配表达式与官方 `v4.0.0` 逐条一致。列表和详情均支持分钟精度的 `Z`、`+08:00` 和紧凑偏移 `+0800`，遇到无效偏移跳过该条预警。和风 API、彩云的 JSON 摘要在缺少确定性和紧迫性时补入 `UNKNOWN`，保留 Apple 已有的有效值。覆盖带撇号的地区 ID、和风网页默认、和风 API、彩云及 Apple 模式。和风 API、彩云不可用时仍生成 Apple 详情链接。官方仅提供 CAP v3 转换方法。默认配置下，客户端传入 `ColorfulCloudsV3CAP` 时列表走网页预警，坐标详情为空。显式在服务端启用的 CAP 转换由本地测试覆盖。网页多预警、语言及带毫秒和紧凑偏移的时间格式已有夹具覆盖 | 真机各客户端仍待验证 |
| WK3 JSON 天气 | 按数值坐标对比和风与彩云的实况、逐日、逐小时及分钟降水，核对未匹配时次的来源元数据。在 `Asia/Shanghai` 时区验证连续两天的最高温、23 点和次日零点的气温，以及跨零点的分钟降水。北京时间 7 月 17 日零点对应 UTC 7 月 16 日 16 点 | |
| WK3 JSON 供应商失败 | 分别模拟和风与彩云的四个接口单独返回 HTTP 503 或 HTTP 200 携带业务错误（和风 `code: "429"`、彩云 `status: "failed"`）。16 组差分均与官方一致。失败的实况、逐日或逐小时预报保留 Apple 原值，分钟降水失败时维持原字段缺失，其余三项正常更新 | |
| 分钟降水数组上限 | WK2、WK3 FlatBuffer 和 WK3 JSON 均对照和风 14 至 18 个五分钟时段，以及彩云 70、71、72、84、85、86 个分钟样本。33 组差分均与官方一致。最多输出 85 条，`forecastEnd` 从预报起点按实际输出条数计算。摘要最多读取前 71 条，最后一条结束摘要，不计入峰值 | |
| 彩云缺失字段 | 缺少 `wind` 或 `precipitation.local` 时，JSON 和 WK3 FlatBuffer 保留 Apple 实况并继续更新逐小时预报。WK2 与官方均返回 HTTP 500，本项目沿用通用错误正文。缺少 `probability` 数组时，三种格式均不注入分钟降水。另核对了逐日风速、温度和逐小时温度值缺失时的合并行为 | |
| 分钟降水时间轴 | 和风单条降水量为 `null`、空字符串或缺失时仍占五分钟。JSON 保留时间槽并写入 `null`，WK2 写入 `NaN`，WK3 FlatBuffer 放弃该产品。和风或彩云返回空降水数组时，三种格式均生成起止时间相同的空预报 | |
| 彩云分钟降水 | 对照空数组、短数组、完整概率和显式 `null`。缺少时段概率时，JSON 省略该分钟的概率。缺失值参与摘要最大值计算时，JSON 摘要为 `null`，WK2 写入零，WK3 FlatBuffer 跳过该产品。另验证 31 和 32 分钟的摘要边界 | |
| 彩云预报合并 | 在 Apple 逐小时、逐日、白天和夜间预报预填非零概率，逐小时另预填降水量。三种格式分别核对缺字段、`null`、零和数字字符串。匹配时次会清除缺失字段的旧值，WK2 缺失的逐小时降水量解码为 `NaN` | |
| 彩云污染物 | 对照计算指数、彩云美标和彩云国标。三种格式分别覆盖部分或全部浓度缺失、仅 CO、`null`、负值和零。缺少键时省略该项，显式 `null` 保留为 `-1`。仅 CO 时 EU_EAQI 的负指数在 WK2 和 JSON 保留，WK3 FlatBuffer 回退到 Apple 空气质量。另对照 11 种算法的 JSON 污染物子指数 | |
| 已有 Apple 字段 | WK2 逐小时预报含 `NaN` 时仍可替换匹配时次，保留未匹配时次的 `NaN`。和风月相缺失或无法识别时清除已有的满月值，分别对照 WK2、WK3 FlatBuffer 和 JSON 的结果 | |
| 无效数值 | 和风实况露点为空、能见度为 `null`、逐小时露点缺失，或彩云逐日湿度、能见度缺失时，JSON 对相应计算字段写入 `null`，WK3 FlatBuffer 保留受影响的 Apple 产品。WK2 实况露点为空时，官方 SDK 解码得到 `NaN` | |
| 预报时间与回退 | 在 `Asia/Shanghai` 时区，和风分钟精度的更新时间能正确匹配 JSON 和 WK3 FlatBuffer 的本地零点。彩云缺少体感温度数组或风数据提前结束时保留 Apple 整份逐小时预报。WK3 FlatBuffer 接受整数降水概率，遇到小数时仅保留受影响的 Apple 预报，其他产品仍可更新 |
| WK2、WK3 FlatBuffer | WK2 和 WK3 和风实况，以及 WK3 逐日、逐小时、分钟降水、预警和空气质量均独立解码并对比。WK3 数值坐标一致，改写天气预报时保留新增的 `weatherEvents`。无更新时保留原始字节，未知槽、未知枚举、局部失败和不可编码产品由协议测试覆盖 |
| 污染物单位与子指数 | 官方 `v4.0.0` 的 `AirQuality.ConvertPollutants` 在命中单位替换量表并进入 `getScale` 时读取缺失的 `CN_AQHI`。WK2 返回 HTTP 500，WK3 FlatBuffer 和 JSON 保留 Apple 空气质量并继续更新其他产品。未命中量表时正常处理。成功计算指数且模式为 `Scale` 时直接使用计算出的污染物，按上游每步 15 位小数的运算顺序核对子指数 | 升级上游时复核 `getScale` 是否已修复 |
| 空气质量 | 覆盖彩云缺少描述时的 AQI、无 AQI 时利用污染物计算 EU_EAQI、无浓度及不支持地区的回退、单位换算、缺失子指数、首要污染物回退、WAQI Token 路径、WAQI 站点回退和彩云昨日比较。和风与彩云的整数 AQI 均可写入两代 FlatBuffer，小数 AQI 在 WK2 截断，在 WK3 FlatBuffer 保留 Apple 产品。WK2 还核对彩云污染物枚举和 ISO 报告时间编码为零。WK3 JSON 保留彩云报告时间原值，WK3 FlatBuffer 接受整数时间戳，遇到字符串时保留 Apple 产品。昨日比较对照 72 组供应商组合，和风网格采用同一份快照。和风历史成功且昨日指数选择 QWeather 时，官方调用缺失的转换函数，WK2 返回 500，WK3 保留原空气质量。历史接口不可用时沿用本次实况。Calculate 的历史 v7 污染物读取 pm25，忽略 pm2p5 |
| HTTP、配置与代理 | Rust 对 Apple 固定回源、并发、代理头、鉴权隔离、参数剥离、重复参数、和风允许列表、分块上限、超时、TLS、Unix socket 和信号排空均有协议或发布二进制验证 |
| 日志与隐私 | 参考官方 `v4.0.0` 的默认 `WARN` 和请求、回源、数据集处理阶段。验证两种模式下的网页、模块提示及发布版日志分级。本站采用服务端分级和独立的 `LOG_REDACT`，默认脱敏。`ALL` 沿用 `DEBUG` 行为，客户端无法修改日志策略 | |
| 自托管部署与发布 | 验证 Rust 二进制脱离仓库独立启动及模拟发布失败时的回滚 | |

## 复现

```sh
upstream=$(mktemp -d)
git clone --depth 1 --branch v4.0.0 https://github.com/NSRingo/WeatherKit.git "$upstream"
npm ci --ignore-scripts --prefix "$upstream"
node scripts/verify-parity.mjs "$upstream"
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
python3 scripts/verify-release.py target/release/weatherkit
```

每个差分用例在独立的 Node worker 运行。原生模式直接加载官方 Hono.js，复现参数解析器先于请求执行的行为。模块模式用官方适配器先准备参数，再加载客户端的 Request 和 Response，交给锁定依赖在导入时解析。两种模式分别对照配置对应 ARGUMENT_MODE 的 Rust 实例。PASS 记录双端差分，LOCAL 记录本站独立检查。官方入口与 Rust 回环测试入口共用模拟 Apple 和供应商服务，地理位置和响应来自合成夹具。

和风 API 主机是本站与官方 v4.0.0 的一处差异。模拟服务分别按官方数据库中的默认主机和本站的 `api.qweather.com` 接收请求。模块指定 `example.xy.qweatherapi.com` 时，两端各向该主机请求一次实况，使用相同的合成令牌，返回的温度均为 26°C。本站只允许 `api.qweather.com` 和 `qweatherapi.com` 的一级或多级子域名。主机名校验移到和风 API 调用前。旧模块附带失效主机名时，彩云实况仍可更新。协议测试核对了非法主机收到零次请求，WK2、WK3 FlatBuffer 保留 Apple 原始字节，WK3 JSON 中的彩云实况与 Apple 扩展字段均保留，坐标预警详情返回空数组。和风网页预警仍使用独立的固定地址。

彩云、和风的默认令牌用例从官方 `src/function/database.mjs` 读取期望值，模拟服务分别匹配彩云请求路径和和风 `X-QW-Api-Key` 请求头。Rust 测试服务使用空凭据启动。模块省略令牌和显式传入空字符串时，双方都把 Apple 夹具的 20°C 替换为彩云的 27°C 或和风的 26°C，和风坐标预警详情均返回一条。自定义令牌用例使用合成值。

回源对照官方 v4.0.0 的 Hono 入口和 Node.js 26.15.1 Fetch。Apple 保留传入的 `User-Agent`（包括空值），和风网页预警详情只透传非空值。缺省时官方 Node 发送 `node`，本站按项目名发送 `weatherkit`。本站移除传入的 `Forwarded`，按可信代理设置解析客户端地址，重建 `X-Forwarded-For` 和 `X-Real-IP`。

HTTPS 回环核对了默认的 `Accept: */*`、`Accept-Language: *`、`Sec-Fetch-Mode: cors` 和 `Accept-Encoding: br, gzip, deflate, zstd`。重复的 Cookie 请求头用分号和空格合并，其他重复请求头用逗号和空格合并。带 Range 时追加 `identity`，带 If-Range 时补齐缺失的 Pragma 和 Cache-Control 为 `no-cache`。

Apple 回源请求含 `Keep-Alive`、`Upgrade`、`Transfer-Encoding` 或 `Expect` 时，官方 Node Fetch 在发出请求前报错，本站按差分入口返回 HTTP 500。另用普通资源和 WK3 JSON 核对了客户端省略 `Accept-Encoding`、回源自动协商 gzip 时，两端均返回解压后的正文和 `Content-Encoding: identity`。

上游返回 `Content-Encoding: deflate` 时，按 Node Fetch 的首字节判断区分 zlib 包装和裸 DEFLATE。回环验证裸流在两端均返回 HTTP 200 和相同的解压正文。本站协议测试覆盖两种格式解压后恰好达到上限与超出一字节的情况。

和风网页请求指定 HTML 类型、语言和和风首页 Referer。模拟服务返回 HTTP 403 和 HTTP 200 JSON 时，预警详情接口均返回 HTTP 200 和空数组，日志分别记录 `upstream-status` 和 `unexpected-content-type`。WAQI 请求指定 `Accept: application/json`，POST 使用 `Content-Type: text/plain;charset=UTF-8`。

官方 Hono 在 Node.js ESM 下使用锁定的 `@nsnanocat/util@2.7.5`。其 `polyfill/fetch.node.mjs` 默认通过 `fetch-cookie@3.2.0` 包装全局 Fetch，同一运行环境内复用 `tough-cookie@6.0.2` 的内存 Cookie Jar。合成请求验证了同一 Hono 实例会在后续匹配路径上发送已保存的 Cookie。和风网页预警详情传入的 `auto-cookie: false` 只跳过包装步骤，已有的全局包装仍然生效。通用 `polyfill/fetch.mjs` 使用宿主 Fetch。

本站在同一服务实例内为 Apple、彩云、和风和 WAQI 共用一份内存 Cookie Jar，跨用户、跨请求复用，重启清空。首次和风网页请求若早于其他回源，既不初始化 Cookie Jar，也不保存 Cookie。其他回源初始化后，和风网页也参与读写。按原始目标 URL 匹配到已保存的 Cookie 时，替换本次请求的整个 Cookie 头，否则保留请求原值。回环测试还核对了域名、默认路径、Secure、更新、过期删除及 Apple 的 Set-Cookie 透传。

单独对照官方锁定的 `fetch-cookie` 默认 Cookie Jar 和 Rust Cookie Jar，28 组合成输入的下一次请求 Cookie 一致。覆盖单数字日期、两位年份、时区后缀、重复和无效的 `Expires`、`Max-Age` 优先级以及 `__Host-` 和 `__Secure-` 前缀。前缀按大小写匹配，`__Host-` 使用补齐默认路径后的值校验。无效的前缀属性组合会被忽略，已有 Cookie 继续生效。

另用 `Max-Age=2` 验证连续访问。两端每隔 1.2 秒访问匹配路径时均续期，随后闲置 2.2 秒再访问时均已过期。仅设置 `Expires` 的 Cookie 按固定时间过期。

写入 Cookie Jar 时按官方锁定的 `set-cookie-parser@2.7.2` 规则拆分合并的 `Set-Cookie`，保留 `Expires` 日期中的逗号。用五次连续回环请求对照官方 Hono 和 Rust，覆盖单行多条、多行混用、更新、过期删除及路径排序，每次发往模拟 Apple 的 `Cookie` 均一致。Rust 协议测试另核对了传给客户端的原始响应头保持不变。

共享 Cookie Jar 按域名、路径长度和路径索引，按到期时间清理。匹配时先按路径长度降序排列，同长度按创建顺序排列，更新已有 Cookie 保留原顺序。用 3,000 次连续合成请求对照索引改动前后和官方锁定的 `tough-cookie`，覆盖父域、同名 Cookie、路径边界、Secure 和替换，三者生成的请求 Cookie 均一致。

本次 v4.0.0 复核通过 438 组双端差分和 24 项本站检查。WK3 FlatBuffer 额外核对全部预报保留 Apple 时的逐字节透传，以及保留 Apple 实况、逐日和逐小时预报时独立更新和风分钟降水。另用临时脚本核对 322 组响应和请求记录，覆盖协议、数据集、参数入口、语言、坐标、供应商与异常输入。

Cargo 构建时压缩首页、样式和脚本。首页通过 `/` 提供，引用 `.min.css` 和 `.min.js` 资源，旧脚本地址也返回压缩后的内容。Chromium 分别验证了 `module` 和 `hono` 模式。对比压缩前后在 375、960、1366 像素宽度下的 21 组视图，可见元素的位置、尺寸和主要样式一致。

本站在发送站点、模块、本地 API 和已改写的天气响应时，按 `Accept-Encoding` 的权重协商压缩，同权重依次优先 `zstd`、`br`、`gzip`。允许原文传输时，跳过小于 256 字节的正文、PNG、ICO 和压缩后未缩小的内容。两种运行模式均通过本地 HTTP/1.1 和 HTTP/2 验证，三种编码解压后与原文逐字节一致。

客户端显式发送 `Accept-Encoding` 时，本站为未改写的 Apple 响应保留上游编码和 ETag，官方 Hono 在显式接受 gzip 时也会解压。本站用 `Vary: Accept-Encoding` 区分缓存版本。自动解压时，GET 和 HEAD 均移除压缩版本的强 ETag，保留弱 ETag。上游直接返回原文时保留原有 ETag。

WK2 缺少预报根对象时，官方 `Promise.all` 会在其他请求结束前返回 500。差分脚本暂缓彩云实况响应，等两端各自返回 500 后再放行，确认空气质量查询仍会发起昨日数据请求。统计请求次数时需让并发请求完成，立即终止官方 worker 会漏记部分请求。

官方 `v4.0.0` 修正了和风 WK3 的坐标类型和相关 FlatBuffer 回写，差分直接对比 JSON 中的数值坐标和解码后的 FlatBuffer。WK2 保留请求路径的坐标文本，缺少预报根时若供应商返回元数据则返回 500，缺少实况原始向量时跳过回写。WK3 JSON 对照空预报对象、带 BOM 的正文与媒体类型大小写。脚本归一化供应商图标地址和服务采样时间，直接比较空气质量来源名称和供应商报告时间。彩云不可用时核对报告时间与同一侧的读取时间相等。备用 Host 的无前缀入口均返回 404。上游失败响应按各自的部署行为验证。首页、文档和模块按本站约定验证，未设置 `PUBLIC_ORIGIN` 时使用当前请求的 Host 及可信代理头。

上游锁文件中的 `@nsringo/weatherkit` 由 GitHub Packages 提供。安装依赖时使用具备读取权限的 npm 配置。Rust 构建与运行使用本仓库的快照和样本。
