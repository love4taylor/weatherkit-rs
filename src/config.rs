// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted settings list normalization for Rust from NSRingo/WeatherKit's
// src/function/setENV.mjs by VirgilClyne.

use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, env, fs, io, net::IpAddr, path::PathBuf};
use url::{Host, Url};

use crate::diagnostics::{self, Level, Logging, event};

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
    pub tls: Option<(PathBuf, PathBuf)>,
    pub public_origin: Option<Url>,
    pub module_arguments: bool,
    pub logging: Logging,
    pub trust_proxy: bool,
    pub trusted_proxy_ips: Option<HashSet<IpAddr>>,
    pub client_ip_header: ClientIpHeader,
    pub max_connections: usize,
    pub idle_timeout: std::time::Duration,
    pub max_request: usize,
    pub max_response: usize,
    pub concurrent_requests: usize,
    pub alert_requests_per_minute: usize,
    pub alert_requests_per_minute_per_ip: usize,
    pub concurrent_upstreams: usize,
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

#[derive(Debug)]
pub struct SettingsError {
    pub field: String,
    pub reason: &'static str,
}

impl SettingsError {
    fn argument(parts: &[&str], reason: &'static str) -> Self {
        // Only log the known prefix, never arbitrary client-supplied key text.
        let schema = defaults();
        let mut current = &schema;
        let mut known = 0;
        for part in parts {
            let Some(child) = current.get(*part) else {
                break;
            };
            known += 1;
            current = child;
        }
        let field = if known == 0 {
            "unknown".into()
        } else {
            parts[..known].join(".")
        };
        Self { field, reason }
    }
}

const ARGUMENT_BUDGET: usize = 1024;

pub fn override_object(
    pairs: impl IntoIterator<Item = (String, String)>,
) -> Result<Value, SettingsError> {
    let mut result = json!({});
    let mut remaining = ARGUMENT_BUDGET;
    for (key, value) in pairs {
        let path = key.replace('"', "").replace('[', ".").replace(']', "");
        let parts: Vec<_> = path
            .split('.')
            .filter(|part| !part.is_empty())
            .take(33)
            .collect();
        if parts
            .iter()
            .any(|part| matches!(*part, "__proto__" | "prototype" | "constructor"))
        {
            return Err(SettingsError::argument(&parts, "reserved-key"));
        }
        if parts.len() > 32 {
            return Err(SettingsError::argument(&parts, "path-too-deep"));
        }
        // An empty bracket suffix is a literal key in the reference parser.
        if !parts.is_empty() && !key.ends_with("[]") {
            set_argument(
                &mut result,
                &parts,
                Value::String(value.replace('"', "")),
                &mut remaining,
            )
            .map_err(|reason| SettingsError::argument(&parts, reason))?;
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

fn set_argument(
    target: &mut Value,
    path: &[&str],
    value: Value,
    remaining: &mut usize,
) -> Result<(), &'static str> {
    let Some((key, tail)) = path.split_first() else {
        *target = value;
        return Ok(());
    };
    // Charge each visited key and every sparse slot before allocating it.
    // Replacing a subtree does not refund work already done for this request.
    *remaining = remaining.checked_sub(1).ok_or("argument-budget")?;
    if key.bytes().all(|byte| byte.is_ascii_digit()) {
        let index = key
            .parse::<usize>()
            .ok()
            .filter(|index| *index < 128)
            .ok_or("index-out-of-range")?;
        if !target.is_array() {
            *target = json!([]);
        }
        let items = target.as_array_mut().unwrap();
        if items.len() <= index {
            *remaining = remaining
                .checked_sub(index - items.len())
                .ok_or("argument-budget")?;
            items.resize(index + 1, Value::Null);
        }
        set_argument(&mut items[index], tail, value, remaining)
    } else {
        if !target.is_object() {
            *target = json!({});
        }
        set_argument(&mut target[*key], tail, value, remaining)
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
        let settings = Self::resolve(&base, json!({})).map_err(|_| invalid("weather settings"))?;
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
        let client_ip_header = match env::var("CLIENT_IP_HEADER").as_deref() {
            Ok("x-forwarded-for") | Err(env::VarError::NotPresent) => ClientIpHeader::ForwardedFor,
            Ok("cf-connecting-ip") => ClientIpHeader::Cloudflare,
            _ => return Err(invalid("CLIENT_IP_HEADER")),
        };
        let log_level = match env::var("LOG_LEVEL") {
            Ok(value) => Level::parse(&value).ok_or_else(|| invalid("LOG_LEVEL"))?,
            Err(env::VarError::NotPresent) => Level::Warn,
            Err(_) => return Err(invalid("LOG_LEVEL")),
        };
        let redact = match env::var("LOG_REDACT").as_deref() {
            Ok("true") | Err(env::VarError::NotPresent) => true,
            Ok("false") => false,
            _ => return Err(invalid("LOG_REDACT")),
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
            host: env::var("HOST").unwrap_or_else(|_| "127.0.0.1".into()),
            port: number("PORT", 8787, true)?
                .try_into()
                .map_err(|_| invalid("PORT"))?,
            socket: env::var_os("SOCKET_PATH")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
            tls,
            public_origin,
            module_arguments,
            logging: Logging {
                level: log_level,
                redact,
            },
            trust_proxy: env::var("TRUST_PROXY").as_deref() == Ok("true"),
            trusted_proxy_ips,
            client_ip_header,
            max_connections: number("MAX_CONNECTIONS", 1024, false)?,
            idle_timeout: std::time::Duration::from_millis(number(
                "CONNECTION_IDLE_TIMEOUT_MS",
                60000,
                false,
            )? as u64),
            max_request: number("MAX_REQUEST_BYTES", 10 * 1024 * 1024, false)?,
            max_response: number("MAX_RESPONSE_BYTES", 25 * 1024 * 1024, false)?,
            concurrent_requests: number("MAX_CONCURRENT_REQUESTS", 128, true)?,
            alert_requests_per_minute: number("ALERT_REQUESTS_PER_MINUTE", 300, false)?,
            alert_requests_per_minute_per_ip: number(
                "ALERT_REQUESTS_PER_MINUTE_PER_IP",
                30,
                false,
            )?,
            concurrent_upstreams: number("MAX_CONCURRENT_UPSTREAM_REQUESTS", 512, true)?,
            upstream_timeout: std::time::Duration::from_millis(number(
                "UPSTREAM_TIMEOUT_MS",
                5000,
                false,
            )? as u64),
            settings,
            base,
        })
    }

    fn resolve(base: &Value, argument: Value) -> Result<Settings, SettingsError> {
        let mut effective = base.clone();
        merge(&mut effective, argument);
        normalize(&mut effective);
        if diagnostics::raw_debug() {
            event(
                Level::Debug,
                format_args!("settings data={:?}", effective.to_string()),
            );
        }
        // The underlying serde error may contain the rejected value.
        serde_path_to_error::deserialize(effective).map_err(|error| SettingsError {
            field: error.path().to_string(),
            reason: "invalid-type",
        })
    }

    pub fn for_request(&self, argument: Value) -> Result<Settings, SettingsError> {
        let mut settings = Self::resolve(&self.base, argument)?;
        // CAP exists in the upstream client library but is absent from both
        // provider switches. Only a local server configuration opts into it.
        if settings.weather_alerts.provider == "ColorfulCloudsV3CAP"
            && self.settings.weather_alerts.provider != "ColorfulCloudsV3CAP"
        {
            settings.weather_alerts.provider.clear();
        }
        Ok(settings)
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
    fn argument_budget_counts_sparse_slots_and_overwrites_across_pairs() {
        let mut remaining = 129;
        let mut result = json!({});
        set_argument(
            &mut result,
            &["DataSets", "127"],
            json!("x"),
            &mut remaining,
        )
        .unwrap();
        assert_eq!(remaining, 0);
        let mut remaining = 128;
        let mut result = json!({});
        assert_eq!(
            set_argument(
                &mut result,
                &["DataSets", "127"],
                json!("x"),
                &mut remaining
            ),
            Err("argument-budget")
        );
        assert_eq!(result["DataSets"], json!([]));
        let pairs = || std::iter::repeat_n(("DataSets".into(), "a".into()), ARGUMENT_BUDGET);
        assert!(override_object(pairs()).is_ok());
        let extra = ("Other".into(), "b".into());
        let error = override_object(pairs().chain([extra])).unwrap_err();
        assert_eq!(error.reason, "argument-budget");
        assert_eq!(error.field, "unknown");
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
        let settings = Config::resolve(&base, json!({})).unwrap();
        assert!(settings.data_sets.is_empty());
        assert!(settings.weather.replace.is_empty());
        assert_eq!(settings.weather.provider, "ColorfulClouds");
        let current = settings.air_quality.current;
        assert!(current.index.replace.is_empty());
        assert!(current.pollutants.units.replace.is_empty());

        let request = Config::resolve(&base, json!({"DataSets": "currentWeather"})).unwrap();
        assert_eq!(request.data_sets, ["currentWeather"]);
        assert!(request.weather.replace.is_empty());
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
