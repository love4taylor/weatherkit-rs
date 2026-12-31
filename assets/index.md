# WeatherKit — 天气数据接入

> 本站是自托管的 WeatherKit 服务，通过客户端模块为 Apple 天气补充天气、空气质量、分钟级降水与天气预警数据。不是 Apple 官方服务，也不是客户端本地脚本版。

服务地址：@@origin@@。已同步上游稳定版本：v4.1.1。

@@logPrivacy@@。

本文列出安装步骤和服务端当前的公开设置，无需执行 JavaScript。
所有客户端都使用本站的服务端设置。

## 本站页面

- [总览](@@origin@@/#overview)：服务用途与已同步版本。
- [安装](@@origin@@/#install)：官方客户端图标、模块地址、一键安装链接与安装二维码。
- [默认设置](@@origin@@/#defaults)：服务端公开的数据源与处理规则。

## 客户端模块

下载模块后在对应客户端导入并启用，按客户端提示配置重写、HTTPS 解密或 MitM。模块文件是配置，不是天气数据 API。/modules/ 不提供目录浏览。

- [Shadowrocket 模块](@@origin@@/modules/WeatherKit.srmodule)：需要 HTTPS 解密。
  - 手动导入位置：配置 › 模块 › 右上角加号。
  - [一键安装](shadowrocket://install?module=@@encodedOrigin@@%2Fmodules%2FWeatherKit.srmodule)：由已安装的客户端处理此协议链接。
- [Loon 模块](@@origin@@/modules/WeatherKit.lpx)：需要重写与 MitM。
  - 手动导入位置：配置 › 插件 › 插件。
  - [一键安装](loon://import?plugin=@@encodedOrigin@@%2Fmodules%2FWeatherKit.lpx)：由已安装的客户端处理此协议链接。
- [Surge 模块](@@origin@@/modules/WeatherKit.sgmodule)：需要 HTTP 重写与 MitM。
  - 手动导入位置：首页 › 修改 › 模块 › 安装新模块。
  - [一键安装](surge:///install-module?url=@@encodedOrigin@@%2Fmodules%2FWeatherKit.sgmodule)：由已安装的客户端处理此协议链接。
- [Egern 模块](@@origin@@/modules/WeatherKit.yaml)：需要模块已启用。
  - 手动导入位置：工具 › 模块。
  - [一键安装](egern:///modules/new?url=@@encodedOrigin@@%2Fmodules%2FWeatherKit.yaml)：由已安装的客户端处理此协议链接。
- [Stash 模块](@@origin@@/modules/WeatherKit.stoverride)：需要覆写与 MitM。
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

## 使用边界与隐私

- 未选择的数据集保持 Apple 原始内容透传；是否替换或补全还取决于地区、数据源与服务端处理规则。选择 WeatherKit 表示保留对应的 Apple 数据。
- 本站转发 WeatherKit 请求，不是免认证的通用天气查询 API，也不允许将任意主机指定为回源目标。
- API Token 不会在本文中显示。
- 服务会通过转发头向 Apple 和内置天气供应商传递请求所属客户端的 IP；代理或 VPN 用户的 IP 可能是出口地址，不改变服务回源连接的网络源 IP。
- 服务重启后，刷新页面可查看最新日志脱敏状态。已安装的模块在更新时同步说明。
