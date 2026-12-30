# WeatherKit — 天气数据接入

> 本站是自托管的 WeatherKit 服务，通过客户端模块为 Apple 天气补充天气、空气质量、分钟级降水与天气预警数据。不是 Apple 官方服务，也不是客户端本地脚本版。

服务地址：@@origin@@。已同步上游稳定版本：v4.0.1。

@@logPrivacy@@。

本文列出安装步骤和服务端当前的公开设置，无需执行 JavaScript。
@@module@@支持参数的客户端可以按请求覆盖部分选项。未传入或留空的选项使用服务端默认配置。@@else@@所有客户端都使用本站的服务端设置。@@end@@

## 本站页面

- [总览](@@origin@@/#overview)：服务用途与已同步版本。
- [安装](@@origin@@/#install)：官方客户端图标、模块地址、一键安装链接与安装二维码。
- [默认设置](@@origin@@/#defaults)：服务端公开的数据源与处理规则。
@@module@@- [使用文档](@@origin@@/#docs)：本站模块的可配置选项。
@@end@@
## 客户端模块

下载模块后在对应客户端导入并启用，按客户端提示配置重写、HTTPS 解密或 MitM。模块文件是配置，不是天气数据 API。/modules/ 不提供目录浏览。

- [Shadowrocket 模块](@@origin@@/modules/WeatherKit.srmodule)：@@module@@支持请求级参数，@@end@@需要 HTTPS 解密。
  - 手动导入位置：配置 › 模块 › 右上角加号。
  - [一键安装](shadowrocket://install?module=@@encodedOrigin@@%2Fmodules%2FWeatherKit.srmodule)：由已安装的客户端处理此协议链接。
- [Loon 模块](@@origin@@/modules/WeatherKit.lpx)：@@module@@支持请求级参数，@@end@@需要重写与 MitM。
  - 手动导入位置：配置 › 插件 › 插件。
  - [一键安装](loon://import?plugin=@@encodedOrigin@@%2Fmodules%2FWeatherKit.lpx)：由已安装的客户端处理此协议链接。
- [Surge 模块](@@origin@@/modules/WeatherKit.sgmodule)：@@module@@支持请求级参数，@@end@@需要 HTTP 重写与 MitM。
  - 手动导入位置：首页 › 修改 › 模块 › 安装新模块。
  - [一键安装](surge:///install-module?url=@@encodedOrigin@@%2Fmodules%2FWeatherKit.sgmodule)：由已安装的客户端处理此协议链接。
- [Egern 模块](@@origin@@/modules/WeatherKit.yaml)：@@module@@支持请求级参数，@@end@@需要模块已启用。
  - 手动导入位置：工具 › 模块。
  - [一键安装](egern:///modules/new?url=@@encodedOrigin@@%2Fmodules%2FWeatherKit.yaml)：由已安装的客户端处理此协议链接。
- [Stash 模块](@@origin@@/modules/WeatherKit.stoverride)：@@module@@使用服务端默认设置，@@end@@需要覆写与 MitM。
  - 手动导入位置：首页 › 覆写 › 安装覆写。
  - [一键安装](stash://install-override?url=@@encodedOrigin@@%2Fmodules%2FWeatherKit.stoverride)：由已安装的客户端处理此协议链接。

## 服务端默认设置

### 处理的数据集

这些数据集参与处理。具体替换或补全方式取决于下面各项设置；其余 Apple 数据集保持透传。

- 处理的数据集：@@datasetMarkdown@@。

### 天气与降水

天气数据的替换范围与各类预报的数据源。

- 天气数据源：@@Weather.Provider@@。用于替换指定地区的天气数据。
- 天气替换地区：@@Weather.Replace@@。CN 表示中国大陆。
- 未来一小时降水：@@NextHour.Provider@@。分钟级降水的数据源。
- 天气预警：@@WeatherAlerts.Provider@@。天气预警的数据源。

### 今日空气质量

污染物来源、空气质量指数，以及需要替换的指数标准。

- 污染物数据源：@@AirQuality.Current.Pollutants.Provider@@。原始污染物数据缺失时用于补全。
- 空气指数数据源：@@AirQuality.Current.Index.Provider@@。Calculate 表示根据污染物计算指数。
- 计算算法：@@AirQuality.Calculate.Algorithm@@。EU_EAQI 表示欧洲空气质量指数。
- 指数替换目标：@@AirQuality.Current.Index.Replace@@。匹配 Apple 原始指数标准后执行替换。

### 昨日对比

为昨日空气质量对比提供指数与污染物来源。

- 昨日空气指数：@@AirQuality.Comparison.Yesterday.IndexProvider@@。对比结果需要补全时使用。
- 昨日污染物：@@AirQuality.Comparison.Yesterday.PollutantsProvider@@。昨日指数采用 Calculate 时参与计算。
- 当前指数变化时重算：@@comparison@@。控制当前指数变化是否触发对比重算。

### 计算与单位

污染物单位转换，以及指数计算的边界行为。

- 单位转换目标：@@AirQuality.Current.Pollutants.Units.Replace@@。无目标时保留原始单位。
- 单位转换模式：@@AirQuality.Current.Pollutants.Units.Mode@@。仅在启用单位转换时生效。
- 强制中国标准主要污染物：@@forcePrimary@@。按 IAQI 最大值确定主要污染物。
- 允许指数超范围：@@overRange@@。允许支持此行为的算法返回超范围指数。

@@module@@## 模块参数

Shadowrocket、Loon、Surge、Egern 在模块设置中填写参数后，保存并重新发起天气请求即可生效。Stash 当前不带参数。

### 数据集

哪些 Apple 数据集交给模块处理。

- DataSets（处理的数据集）：未选中的数据槽不会被修改，会原样透传。 默认：@@DataSets@@。
  - 可选值：airQuality（空气质量）、currentWeather（当前天气）、forecastDaily（逐日预报）、forecastHourly（逐小时预报）、forecastNextHour（未来一小时降水）、weatherAlerts（天气预警）。

### 天气数据源

为不同天气产品选择数据来源；选择 WeatherKit 表示保留 Apple 原始数据。

- Weather.Provider（天气数据源）：替换当前天气、逐日预报和逐小时预报中的天气数据。 默认：@@Weather.Provider@@。
  - 可选值：ColorfulClouds（彩云天气）、WeatherKit（WeatherKit（不替换））、QWeather（和风天气）。
- WeatherAlerts.Provider（天气预警数据源）：处理天气预警；网页数据源适合没有 API 令牌的情况。 默认：@@WeatherAlerts.Provider@@。
  - 可选值：QWeatherWeb（和风天气网页）、WeatherKit（WeatherKit（不修改））、QWeather（和风天气 API）、ColorfulClouds（彩云天气 API）。
- NextHour.Provider（未来一小时降水）：填充未来一小时的分钟级降水强度。 默认：@@NextHour.Provider@@。
  - 可选值：ColorfulClouds（彩云天气）、WeatherKit（WeatherKit（不添加））、QWeather（和风天气）。

### 空气质量

选择污染物来源和本地空气质量指数算法。

- AirQuality.Current.Pollutants.Provider（今日污染物数据源）：补全当前空气质量中缺失的污染物数据。 默认：@@AirQuality.Current.Pollutants.Provider@@。
  - 可选值：ColorfulClouds（彩云天气）、QWeather（和风天气）。
- AirQuality.Calculate.Algorithm（空气质量计算算法）：使用本地污染物数据计算空气质量指数；None 表示不转换。 默认：@@AirQuality.Calculate.Algorithm@@。
  - 可选值：EU\_EAQI（欧盟 EAQI）、None（不转换）、UBA（德国 LQI）、WAQI\_InstantCast\_US（美标 InstantCast）、WAQI\_InstantCast\_CN（国标 InstantCast）、WAQI\_InstantCast\_CN\_25\_DRAFT（国标 2025 草案）、CA\_AQHI（加拿大 AQHI）、HK\_AQHI（香港 AQHI）、AQHI\_Multi\_CN（AQHI-Multi（中国））、AQHI\_Multi\_CN\_HK（AQHI-Multi（中国+香港））、CN\_DEATH\_AQHI（中国致死风险 AQHI）、CN\_DEATH\_HK\_AQHI（中国致死风险与香港 AQHI）。

### API 令牌

令牌作为模块参数随请求传入；留空时使用服务端默认配置，不会在本页显示真实令牌。

- API.ColorfulClouds.Token（彩云天气令牌）：留空时使用服务端配置的彩云令牌。服务端也未配置时，使用上游内置的公开令牌。
- API.QWeather.Host（和风天气主机）：填写 `api.qweather.com` 或和风控制台分配的 `qweatherapi.com` 子域名，省略协议、端口和路径。默认值为 `@@API.QWeather.Host@@`。
- API.QWeather.Token（和风天气令牌）：留空时使用服务端配置的和风令牌。服务端也未配置时，使用上游内置的默认令牌。
- API.WAQI.Token（WAQI 令牌）：填写后会使用 WAQI 高级 API；留空则不启用。 默认：未启用。

@@end@@## 使用边界与隐私

- 未选择的数据集保持 Apple 原始内容透传；是否替换或补全还取决于地区、数据源与服务端处理规则。选择 WeatherKit 表示保留对应的 Apple 数据。
- 本站转发 WeatherKit 请求，不是免认证的通用天气查询 API，也不允许将任意主机指定为回源目标。
- API Token 不会在本文中显示。@@module@@客户端提供的 Token 会随请求传到本站，不应分享含 Token 的 URL、配置或二维码。@@end@@
- 服务会通过转发头向 Apple 和内置天气供应商传递请求所属客户端的 IP；代理或 VPN 用户的 IP 可能是出口地址，不改变服务回源连接的网络源 IP。
- 服务重启后，刷新页面可查看最新日志脱敏状态。已安装的模块在更新时同步说明。
