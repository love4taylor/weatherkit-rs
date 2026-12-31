// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted settings list normalization for Rust from NSRingo/WeatherKit's
// src/function/setENV.mjs by VirgilClyne.

use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, env, fs, io, net::IpAddr, path::PathBuf};
use url::{Host, Url};

use crate::diagnostics::{Level, Logging};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Settings {
    pub data_sets: Vec<String>,
    pub weather: Weather,
    pub weather_alerts: Provider,
    pub next_hour: Provider,
    pub air_quality: AirQuality,
    #[serde(rename = "API")]
    pub api: Api,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Weather {
    pub replace: Vec<String>,
    pub provider: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Provider {
    pub provider: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AirQuality {
    pub current: Current,
    pub comparison: Comparison,
    pub calculate: Calculate,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Current {
    pub pollutants: Pollutants,
    pub index: Index,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Pollutants {
    pub provider: String,
    pub units: Units,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Units {
    pub replace: Vec<String>,
    pub mode: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Index {
    pub replace: Vec<String>,
    pub provider: String,
    #[serde(rename = "ForceCNPrimaryPollutants")]
    pub force_cn_primary_pollutants: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Comparison {
    pub replace_when_current_change: bool,
    pub yesterday: Yesterday,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Yesterday {
    pub pollutants_provider: String,
    pub index_provider: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Calculate {
    pub algorithm: String,
    pub allow_over_range: bool,
}

#[derive(Clone, Deserialize)]
pub struct Api {
    #[serde(rename = "QWeather")]
    pub qweather: QWeather,
    #[serde(rename = "ColorfulClouds")]
    pub colorful_clouds: Credential,
    #[serde(rename = "WAQI")]
    pub waqi: Credential,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct QWeather {
    host: String,
    pub token: Option<String>,
}

impl QWeather {
    pub fn api_host(&self) -> Result<String, &'static str> {
        qweather_host(&self.host)
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Credential {
    pub token: Option<String>,
}

#[derive(Clone, Copy)]
pub enum ClientIpHeader {
    ForwardedFor,
    Cloudflare,
}

pub struct Config {
    pub host: String,
    pub port: u16,
    pub socket: Option<PathBuf>,
    pub logging: Logging,
    pub trusted_proxy_ips: HashSet<IpAddr>,
    pub client_ip_header: ClientIpHeader,
    pub settings: Settings,
    pub base: Value,
}

fn defaults() -> Value {
    serde_json::from_str(include_str!("../vendor/weatherkit/defaults.json"))
        .expect("valid bundled defaults")
}

fn invalid(stage: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, stage)
}

fn settings_file(explicit: Option<PathBuf>) -> io::Result<Value> {
    let required = explicit.is_some();
    let path = match explicit {
        Some(path) => path,
        None => env::current_exe()?.with_file_name("settings.json"),
    };
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if !required && error.kind() == io::ErrorKind::NotFound => return Ok(json!({})),
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!("{}: {error}", path.display()),
            ));
        }
    };
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}: invalid JSON at {}:{}",
                path.display(),
                error.line(),
                error.column()
            ),
        )
    })?;
    Ok(value)
}

#[derive(Deserialize)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
struct Server {
    host: String,
    port: u16,
    socket_path: Option<PathBuf>,
    #[serde(rename = "TrustedProxyIPs")]
    trusted_proxy_ips: Vec<IpAddr>,
    #[serde(rename = "ClientIPHeader")]
    client_ip_header: String,
    log_level: String,
    log_redact: bool,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 8787,
            socket_path: None,
            trusted_proxy_ips: Vec::new(),
            client_ip_header: "x-forwarded-for".into(),
            log_level: "WARN".into(),
            log_redact: true,
        }
    }
}

fn merge(target: &mut Value, source: Value) {
    match (target, source) {
        (Value::Object(target), Value::Object(source)) => {
            for (key, value) in source {
                merge(target.entry(key).or_insert(Value::Null), value);
            }
        }
        (target, source) => *target = source,
    }
}

fn normalize(settings: &mut Value) {
    for path in [
        "/DataSets",
        "/Weather/Replace",
        "/AirQuality/Current/Index/Replace",
        "/AirQuality/Current/Pollutants/Units/Replace",
    ] {
        if let Some(value) = settings.pointer_mut(path) {
            if let Some(text) = value.as_str() {
                *value = if text.is_empty() || text == "[]" {
                    json!([])
                } else {
                    json!(text.split(',').collect::<Vec<_>>())
                };
            } else if value.is_null() {
                *value = json!([]);
            } else if let Some(items) = value.as_array_mut() {
                items.retain(|item| !item.is_null());
            }
        }
    }
    for path in [
        "/AirQuality/Current/Index/ForceCNPrimaryPollutants",
        "/AirQuality/Comparison/ReplaceWhenCurrentChange",
        "/AirQuality/Calculate/AllowOverRange",
    ] {
        if let Some(value) = settings.pointer_mut(path) {
            // getStorage converts unsigned decimal strings to JS numbers first.
            let flag = match &*value {
                Value::String(text) if text.bytes().all(|c| c.is_ascii_digit()) => {
                    text.bytes().any(|c| c != b'0')
                }
                Value::String(text) => text != "false",
                Value::Number(number) => number.as_f64() != Some(0.0),
                _ => continue,
            };
            *value = Value::Bool(flag);
        }
    }
}

fn hostname(input: &str) -> Option<String> {
    let canonical = input.to_ascii_lowercase();
    if canonical.len() > 253
        || canonical.parse::<std::net::IpAddr>().is_ok()
        || !canonical.contains('.')
    {
        return None;
    }
    canonical
        .split('.')
        .all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        .then_some(canonical)
}

fn qweather_host(input: &str) -> Result<String, &'static str> {
    let host = hostname(input).ok_or("invalid-host")?;
    if host == "api.qweather.com" || host.ends_with(".qweatherapi.com") {
        Ok(host)
    } else {
        Err("host-not-allowed")
    }
}

pub fn parse_origin(input: &str) -> Option<Url> {
    let (_, authority) = input.split_once("://")?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.contains('@') || authority.parse::<hyper::http::uri::Authority>().is_err() {
        return None;
    }
    let url = Url::parse(input).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    match url.host()? {
        Host::Domain(host)
            if host.len() > 253
                || !host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte)) =>
        {
            None
        }
        _ => Some(url),
    }
}

impl Config {
    #[cfg(test)]
    pub fn with_fixture_settings(mut self, settings: Value) -> Self {
        merge(&mut self.base, settings);
        self.settings = Self::resolve(&self.base).unwrap();
        self
    }

    pub fn load(path: Option<PathBuf>) -> io::Result<Self> {
        Self::from_json(settings_file(path)?)
    }

    fn from_json(mut overlay: Value) -> io::Result<Self> {
        let mut base = defaults();
        let fields = overlay
            .as_object_mut()
            .ok_or_else(|| invalid("settings.json must contain an object"))?;
        let server: Server = match fields.remove("Server") {
            Some(value) => {
                serde_json::from_value(value).map_err(|_| invalid("invalid Server settings"))?
            }
            None => Server::default(),
        };
        // Files created before the Server/Database split stored weather fields at the root.
        let weather = fields.remove("Database").unwrap_or(overlay);
        if !weather.is_object() {
            return Err(invalid("Database must contain an object"));
        }
        merge(&mut base, weather);
        let settings = Self::resolve(&base).map_err(|_| invalid("weather settings"))?;
        let client_ip_header = match server.client_ip_header.as_str() {
            "x-forwarded-for" => ClientIpHeader::ForwardedFor,
            "cf-connecting-ip" => ClientIpHeader::Cloudflare,
            _ => return Err(invalid("Server.ClientIPHeader")),
        };
        let level = Level::parse(&server.log_level).ok_or_else(|| invalid("Server.LogLevel"))?;
        Ok(Self {
            host: server.host,
            port: server.port,
            socket: server
                .socket_path
                .filter(|path| !path.as_os_str().is_empty()),
            logging: Logging {
                level,
                redact: server.log_redact,
            },
            trusted_proxy_ips: server
                .trusted_proxy_ips
                .into_iter()
                .map(|ip| ip.to_canonical())
                .collect(),
            client_ip_header,
            settings,
            base,
        })
    }

    fn resolve(base: &Value) -> serde_json::Result<Settings> {
        let mut effective = base.clone();
        normalize(&mut effective);
        serde_json::from_value(effective)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qweather_api_hosts() {
        assert_eq!(defaults()["API"]["QWeather"]["Host"], "api.qweather.com");
        for host in [
            "API.QWeather.com",
            "account.qweatherapi.com",
            "H2A9CF3MHS.XY.QWeatherAPI.com",
        ] {
            assert_eq!(qweather_host(host).unwrap(), host.to_ascii_lowercase());
        }
        for host in [
            "geoapi.qweather.com",
            "sub.api.qweather.com",
            "qweatherapi.com",
            "notqweatherapi.com",
            "account.qweatherapi.com.example",
        ] {
            assert_eq!(qweather_host(host), Err("host-not-allowed"), "{host}");
        }
        for host in [
            "",
            "+.qweatherapi.com",
            "a..qweatherapi.com",
            "-a.qweatherapi.com",
            "https://api.qweather.com",
            "api.qweather.com:443",
            "api.qweather.com/path",
        ] {
            assert_eq!(qweather_host(host), Err("invalid-host"), "{host}");
        }
    }

    #[test]
    fn optional_server_and_database_sections_merge_independently() {
        let default = Config::from_json(json!({})).unwrap();
        assert_eq!(default.port, 8787);
        let server = Config::from_json(json!({"Server": {"Port": 9090}})).unwrap();
        assert_eq!(server.port, 9090);
        assert_eq!(server.base, default.base);
        let patch = json!({"Weather": {"Provider": "WeatherKit"}, "DataSets": []});
        let current = Config::from_json(json!({"Database": patch})).unwrap();
        assert_eq!(current.port, default.port);
        assert_eq!(current.settings.weather.provider, "WeatherKit");
        assert_eq!(
            current.settings.weather.replace,
            default.settings.weather.replace
        );
        assert_eq!(
            current.settings.air_quality.calculate.algorithm,
            default.settings.air_quality.calculate.algorithm
        );
        assert!(current.settings.data_sets.is_empty());
        assert_eq!(Config::from_json(patch).unwrap().base, current.base);
        for invalid in [
            json!([]),
            json!({"Database": null}),
            json!({"Server": "invalid"}),
        ] {
            assert!(Config::from_json(invalid).is_err());
        }
    }

    #[test]
    fn empty_arrays_clear_inherited_lists_without_changing_sibling_settings() {
        let mut base = defaults();
        base["AirQuality"]["Current"]["Pollutants"]["Units"]["Replace"] = json!(["ppm"]);
        merge(
            &mut base,
            json!({
                "DataSets": [],
                "Weather": {"Replace": []},
                "AirQuality": {"Current": {
                    "Index": {"Replace": []},
                    "Pollutants": {"Units": {"Replace": []}}
                }}
            }),
        );
        let settings = Config::resolve(&base).unwrap();
        assert!(settings.data_sets.is_empty());
        assert!(settings.weather.replace.is_empty());
        assert_eq!(settings.weather.provider, "ColorfulClouds");
        let current = settings.air_quality.current;
        assert!(current.index.replace.is_empty());
        assert!(current.pollutants.units.replace.is_empty());
    }
}
