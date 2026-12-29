// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted settings list normalization for Rust from NSRingo/WeatherKit's
// src/function/setENV.mjs by VirgilClyne.

use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, env, fs, io, net::IpAddr, path::PathBuf};
use url::{Host, Url};

use crate::diagnostics::{Level, event};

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
    pub host: String,
    pub token: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Credential {
    pub token: Option<String>,
}

pub struct Config {
    pub host: String,
    pub port: u16,
    pub socket: Option<PathBuf>,
    pub tls: Option<(PathBuf, PathBuf)>,
    pub public_origin: Option<Url>,
    pub module_arguments: bool,
    pub log_level: Level,
    pub trust_proxy: bool,
    pub trusted_proxy_ips: Option<HashSet<IpAddr>>,
    pub max_request: usize,
    pub max_response: usize,
    pub concurrent_requests: usize,
    pub concurrent_upstreams: usize,
    pub qweather_hosts: HashSet<String>,
    pub upstream_timeout: std::time::Duration,
    pub settings: Settings,
    base: Value,
}

fn defaults() -> Value {
    serde_json::from_str(include_str!("../vendor/weatherkit/defaults.json"))
        .expect("valid bundled defaults")
}

fn invalid(stage: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, stage)
}

fn parse_proxy_ip(value: &str) -> io::Result<IpAddr> {
    value
        .trim()
        .parse::<IpAddr>()
        .map(|ip| ip.to_canonical())
        .map_err(|_| invalid("trusted proxy IP"))
}

fn number(name: &'static str, default: usize, allow_zero: bool) -> io::Result<usize> {
    match env::var(name) {
        Ok(value) => value
            .parse()
            .ok()
            .filter(|value| allow_zero || *value > 0)
            .ok_or_else(|| invalid(name)),
        Err(_) => Ok(default),
    }
}

fn optional_json(path: PathBuf, required: bool, stage: &'static str) -> io::Result<Value> {
    match fs::read(path) {
        Ok(body) => serde_json::from_slice(&body).map_err(|_| invalid(stage)),
        Err(error) if !required && error.kind() == io::ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(io::Error::new(error.kind(), stage)),
    }
}

// The reference merge ignores an empty array over an existing setting.
fn merge(target: &mut Value, source: Value) {
    match (target, source) {
        (Value::Object(target), Value::Object(source)) => {
            for (key, value) in source {
                merge(target.entry(key).or_insert(Value::Null), value);
            }
        }
        (target, Value::Array(source)) if source.is_empty() && !target.is_null() => {}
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

pub fn override_object(pairs: impl IntoIterator<Item = (String, String)>) -> Result<Value, ()> {
    let mut result = json!({});
    for (key, value) in pairs {
        let path = key.replace('"', "").replace('[', ".").replace(']', "");
        let parts: Vec<_> = path.split('.').filter(|part| !part.is_empty()).collect();
        if parts
            .iter()
            .any(|part| matches!(*part, "__proto__" | "prototype" | "constructor"))
            || parts.len() > 32
        {
            return Err(());
        }
        // An empty bracket suffix is a literal key in the reference parser.
        if !parts.is_empty() && !key.ends_with("[]") {
            set_argument(&mut result, &parts, Value::String(value.replace('"', "")))?;
        }
    }
    for provider in ["ColorfulClouds", "QWeather", "WAQI"] {
        if let Some(config) = result
            .get_mut("API")
            .and_then(|api| api.get_mut(provider))
            .and_then(Value::as_object_mut)
            && config.get("Token").and_then(Value::as_str) == Some("")
        {
            config.remove("Token");
        }
    }
    Ok(result)
}

fn set_argument(target: &mut Value, path: &[&str], value: Value) -> Result<(), ()> {
    let Some((key, tail)) = path.split_first() else {
        *target = value;
        return Ok(());
    };
    if key.bytes().all(|byte| byte.is_ascii_digit()) {
        let index = key
            .parse::<usize>()
            .ok()
            .filter(|index| *index < 128)
            .ok_or(())?;
        if !target.is_array() {
            *target = json!([]);
        }
        let items = target.as_array_mut().unwrap();
        if items.len() <= index {
            items.resize(index + 1, Value::Null);
        }
        set_argument(&mut items[index], tail, value)
    } else {
        if !target.is_object() {
            *target = json!({});
        }
        set_argument(&mut target[*key], tail, value)
    }
}

pub fn hostname(input: &str) -> Option<String> {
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
        self.settings = Self::resolve(&self.base, json!({})).unwrap();
        self
    }

    pub fn load() -> io::Result<Self> {
        let mut base = defaults();
        let explicit = env::var_os("WEATHERKIT_CONFIG").map(PathBuf::from);
        let colocated = env::current_exe().ok().map(|mut path| {
            path.set_file_name("settings.json");
            path
        });
        let required = explicit.is_some();
        let mut trusted_proxy_ips = None;
        if let Some(path) = explicit.or(colocated) {
            let settings = optional_json(path, required, "WeatherKit settings file")?;
            if !settings.is_object() {
                return Err(invalid("WEATHERKIT_CONFIG"));
            }
            if let Some(ips) = settings["Server"].get("TrustedProxyIPs") {
                trusted_proxy_ips = Some(
                    ips.as_array()
                        .ok_or_else(|| invalid("Server.TrustedProxyIPs"))?
                        .iter()
                        .map(|ip| parse_proxy_ip(ip.as_str().unwrap_or_default()))
                        .collect::<io::Result<_>>()?,
                );
            }
            merge(&mut base, settings);
        }
        if let Ok(ips) = env::var("TRUSTED_PROXY_IPS") {
            trusted_proxy_ips = Some(
                ips.split(',')
                    .filter(|ip| !ip.trim().is_empty())
                    .map(parse_proxy_ip)
                    .collect::<io::Result<_>>()?,
            );
        }

        let mut runtime_credentials = json!({});
        for (name, provider) in [
            ("QWEATHER_TOKEN", "QWeather"),
            ("COLORFUL_CLOUDS_TOKEN", "ColorfulClouds"),
            ("WAQI_TOKEN", "WAQI"),
        ] {
            if let Ok(token) = env::var(name)
                && !token.is_empty()
            {
                runtime_credentials["API"][provider]["Token"] = json!(token);
            }
        }
        if let Ok(host) = env::var("QWEATHER_HOST") {
            runtime_credentials["API"]["QWeather"]["Host"] = json!(host);
        }
        merge(&mut base, runtime_credentials.clone());
        let mut qweather_hosts =
            HashSet::from(["devapi.qweather.com".into(), "api.qweather.com".into()]);
        if let Ok(hosts) = env::var("QWEATHER_ALLOWED_HOSTS") {
            for host in hosts
                .split(',')
                .map(str::trim)
                .filter(|host| !host.is_empty())
            {
                qweather_hosts
                    .insert(hostname(host).ok_or_else(|| invalid("QWEATHER_ALLOWED_HOSTS"))?);
            }
        }
        let settings = Self::resolve(&base, json!({})).map_err(|_| invalid("weather settings"))?;
        if !hostname(&settings.api.qweather.host).is_some_and(|host| qweather_hosts.contains(&host))
        {
            return Err(invalid("QWeather default host is outside the allowlist"));
        }
        let public_origin = match env::var("PUBLIC_ORIGIN") {
            Ok(value) => Some(parse_origin(&value).ok_or_else(|| invalid("PUBLIC_ORIGIN"))?),
            Err(env::VarError::NotPresent) => None,
            Err(_) => return Err(invalid("PUBLIC_ORIGIN")),
        };
        let module_arguments = match env::var("ARGUMENT_MODE").as_deref() {
            Ok("module") | Err(env::VarError::NotPresent) => true,
            Ok("hono") => false,
            _ => return Err(invalid("ARGUMENT_MODE")),
        };
        let log_level = match env::var("LOG_LEVEL") {
            Ok(value) => Level::parse(&value).ok_or_else(|| invalid("LOG_LEVEL"))?,
            Err(env::VarError::NotPresent) => Level::Off,
            Err(_) => return Err(invalid("LOG_LEVEL")),
        };
        let tls = if env::var("HTTP2").as_deref() == Ok("true") {
            let path = |var, fallback| {
                env::var_os(var)
                    .map(PathBuf::from)
                    .or_else(|| {
                        env::var_os("CREDENTIALS_DIRECTORY")
                            .map(|dir| PathBuf::from(dir).join(fallback))
                    })
                    .ok_or_else(|| invalid(var))
            };
            Some((
                path("TLS_CERT_FILE", "tls-cert.pem")?,
                path("TLS_KEY_FILE", "tls-key.pem")?,
            ))
        } else {
            None
        };
        Ok(Self {
            host: env::var("HOST").unwrap_or_else(|_| "0.0.0.0".into()),
            port: number("PORT", 8787, true)?
                .try_into()
                .map_err(|_| invalid("PORT"))?,
            socket: env::var_os("SOCKET_PATH")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
            tls,
            public_origin,
            module_arguments,
            log_level,
            trust_proxy: env::var("TRUST_PROXY").as_deref() == Ok("true"),
            trusted_proxy_ips,
            max_request: number("MAX_REQUEST_BYTES", 10 * 1024 * 1024, false)?,
            max_response: number("MAX_RESPONSE_BYTES", 25 * 1024 * 1024, false)?,
            concurrent_requests: number("MAX_CONCURRENT_REQUESTS", 128, true)?,
            concurrent_upstreams: number("MAX_CONCURRENT_UPSTREAM_REQUESTS", 512, true)?,
            upstream_timeout: std::time::Duration::from_millis(number(
                "UPSTREAM_TIMEOUT_MS",
                5000,
                false,
            )? as u64),
            qweather_hosts,
            settings,
            base,
        })
    }

    fn resolve(base: &Value, argument: Value) -> Result<Settings, serde_json::Error> {
        let mut effective = base.clone();
        merge(&mut effective, argument);
        normalize(&mut effective);
        event(Level::Debug, format_args!("Settings: {effective}"));
        serde_json::from_value(effective)
    }

    pub fn for_request(&self, argument: Value) -> Result<Settings, ()> {
        let mut settings = Self::resolve(&self.base, argument).map_err(|_| ())?;
        // CAP exists in the upstream client library but is absent from both
        // provider switches. Only a local server configuration opts into it.
        if settings.weather_alerts.provider == "ColorfulCloudsV3CAP"
            && self.settings.weather_alerts.provider != "ColorfulCloudsV3CAP"
        {
            settings.weather_alerts.provider.clear();
        }
        // An empty host makes only the QWeather calls unavailable.
        if settings.api.qweather.host.is_empty() {
            return Ok(settings);
        }
        settings.api.qweather.host = hostname(&settings.api.qweather.host)
            .filter(|host| self.qweather_hosts.contains(host))
            .ok_or(())?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_overrides_and_empty_token() {
        let input = [
            ("Weather.Provider", "QWeather"),
            ("API.QWeather.Token", ""),
            ("DataSets", "airQuality,currentWeather"),
        ];
        let arguments =
            || override_object(input.map(|(key, value)| (key.into(), value.into()))).unwrap();
        let mut base = defaults();
        merge(
            &mut base,
            json!({"Weather": {"Provider": "WeatherKit"}, "API": {"QWeather": {"Token": "example"}}}),
        );
        let settings = Config::resolve(&base, arguments()).unwrap();
        assert_eq!(settings.weather.provider, "QWeather");
        assert_eq!(settings.api.qweather.token.as_deref(), Some("example"));
        assert_eq!(settings.data_sets, ["airQuality", "currentWeather"]);
        assert!(override_object([("API[constructor]".into(), "invalid".into())]).is_err());
    }

    #[test]
    fn request_lists_brackets_and_last_duplicate_match_reference() {
        let pairs = url::form_urlencoded::parse(
            b"Weather.Provider=WeatherKit&Weather%5BProvider%5D=%22QWeather%22&DataSets%5B2%5D=airQuality&DataSets%5B0%5D=currentWeather&API%5BQWeather%5D%5BToken%5D=",
        );
        let arguments = override_object(pairs.into_owned()).unwrap();
        let base = defaults();
        let settings = Config::resolve(&base, arguments).unwrap();
        assert_eq!(settings.weather.provider, "QWeather");
        assert_eq!(settings.data_sets, ["currentWeather", "airQuality"]);
        assert_eq!(settings.api.qweather.token, None);
    }
}
