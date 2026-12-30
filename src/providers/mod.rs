// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted provider requests and logo selection for Rust from NSRingo/WeatherKit's
// src/class/QWeather.mjs, ColorfulClouds.mjs and src/function/providerNameToLogo.mjs.

pub mod air;
pub mod alerts;
mod forecast;
mod grid;
pub mod weather;

use crate::{
    config::Settings,
    diagnostics::{Level, event},
    upstream::{Target, Upstream},
};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use hyper::{HeaderMap, header};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    net::IpAddr,
    sync::{Arc, LazyLock, Mutex},
};
use tokio::sync::OnceCell;
use url::Url;

// Provider defaults from NSRingo/WeatherKit v4.0.0 src/process/{Request,Response}.mjs.
const DEFAULT_QWEATHER_TOKEN: &str = "bdd98ec1d87747f3a2e8b1741a5af796";
pub(crate) const DEFAULT_CAIYUN_TOKEN: &str = "Y2FpeXVuX25vdGlmeQ==";

static MAPS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../vendor/weatherkit/provider-maps.json")).unwrap()
});

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Wk2,
    Wk3,
    Json,
}

impl Format {
    fn version(self) -> &'static str {
        if self == Self::Wk2 { "v2" } else { "v3" }
    }

    // FlatBuffer integers accept whole numbers such as 45.0 but reject fractions.
    fn integer_field(self, value: Value) -> Value {
        match self {
            Self::Wk2 | Self::Wk3 => match value.as_f64() {
                Some(n) if n.fract() == 0.0 && n.abs() < i64::MAX as f64 => json!(n as i64),
                _ => value,
            },
            Self::Json => value,
        }
    }
}

#[derive(Clone)]
pub struct Location {
    pub latitude: f64,
    pub longitude: f64,
    pub latitude_text: String,
    pub longitude_text: String,
    pub language: String,
    pub country: String,
}

impl Location {
    pub fn new(lat: &str, lon: &str, language: String, country: String) -> Option<Self> {
        let latitude = lat.parse::<f64>().ok()?;
        let longitude = lon.parse::<f64>().ok()?;
        if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
            return None;
        }
        Some(Self {
            latitude,
            longitude,
            latitude_text: lat.into(),
            longitude_text: lon.into(),
            language,
            country,
        })
    }

    fn qweather_language(&self) -> &str {
        match self.language.to_ascii_lowercase().as_str() {
            "" | "zh" => "zh",
            "zh-cn" | "zh-sg" | "zh-hans" | "zh-hans-cn" => "zh-hans",
            "zh-hant" | "zh-hant-hk" | "zh-hant-mo" | "zh-hant-tw" | "zh-hk" | "zh-mo"
            | "zh-tw" => "zh-hant",
            "ja" | "ja-jp" => "ja",
            "en" | "en-au" | "en-ca" | "en-gb" | "en-us" => "en",
            _ => &self.language,
        }
    }

    fn caiyun_language(&self) -> &str {
        match self.language.to_ascii_lowercase().as_str() {
            "en" | "en-au" | "en-ca" | "en-gb" | "en-us" => "en_US",
            "ja" | "ja-jp" => "ja_JP",
            "zh-hant" | "zh-hant-hk" | "zh-hant-mo" | "zh-hant-tw" | "zh-hk" | "zh-mo"
            | "zh-tw" => "zh_TW",
            _ => "zh_CN",
        }
    }
}

pub struct Providers<'a> {
    upstream: &'a Upstream,
    pub settings: &'a Settings,
    pub location: Location,
    pub format: Format,
    ip: Option<IpAddr>,
    public_origin: Option<&'a Url>,
    realtime: Mutex<Option<Arc<Value>>>,
    qweather_air: OnceCell<Value>,
    caiyun_yesterday: OnceCell<Option<Value>>,
}

impl<'a> Providers<'a> {
    pub fn new(
        upstream: &'a Upstream,
        settings: &'a Settings,
        location: Location,
        format: Format,
        ip: Option<IpAddr>,
        public_origin: Option<&'a Url>,
    ) -> Self {
        Self {
            upstream,
            settings,
            location,
            format,
            ip,
            public_origin,
            realtime: Mutex::default(),
            qweather_air: OnceCell::new(),
            caiyun_yesterday: OnceCell::new(),
        }
    }

    pub fn available(&self, provider: &str, product: &str) -> bool {
        MAPS["availability"][provider][product]
            .as_array()
            .is_some_and(|countries| {
                countries
                    .iter()
                    .any(|country| country.as_str() == Some(&self.location.country))
            })
    }

    async fn json(&self, target: Target, url: Url, headers: HeaderMap) -> Option<Value> {
        let body = self
            .upstream
            .provider(target, url, headers, self.ip, None)
            .await?;
        serde_json::from_slice(&body)
            .map_err(|_| {
                event(
                    Level::Warn,
                    format_args!("provider target={} reason=invalid-json", target.name()),
                );
            })
            .ok()
    }

    async fn qweather(&self, path: &str, options: &[(&str, &str)]) -> Option<Value> {
        let target = match path {
            "/v7/weather/now" => "QWeather.WeatherNow",
            "/v7/weather/10d" => "QWeather.Daily",
            "/v7/weather/168h" => "QWeather.Hourly",
            "/v7/minutely/5m" => "QWeather.Minutely",
            _ if path.starts_with("/airquality/v1/current/") => "QWeather.CurrentAirQuality",
            _ if path.starts_with("/weatheralert/v1/current/") => "QWeather.WeatherAlert",
            _ => "QWeather.API",
        };
        // Legacy modules send a host even when no product uses the QWeather API.
        let api = &self.settings.api.qweather;
        let host = api
            .api_host()
            .inspect_err(|reason| {
                event(
                    Level::Warn,
                    format_args!(
                        "provider target={target} field=API.QWeather.Host reason={reason}"
                    ),
                );
            })
            .ok()?;
        let mut url = Url::parse(&format!("https://{host}")).ok()?;
        let token = api
            .token
            .as_deref()
            .filter(|token| !token.is_empty())
            .unwrap_or(DEFAULT_QWEATHER_TOKEN);
        let mut headers = HeaderMap::new();
        headers.insert("x-qw-api-key", token.parse().ok()?);
        if path.starts_with("/weatheralert/") {
            headers.insert(header::ACCEPT, "application/json".parse().unwrap());
        }
        url.set_path(path);
        if !options.is_empty() {
            url.query_pairs_mut().extend_pairs(options.iter().copied());
        }
        let body = self.json(Target::QWeather(target), url, headers).await?;
        // QWeather v7 switches on the string "200", including historical air.
        if (path.starts_with("/v7/") && body["code"] != "200")
            || (path.starts_with("/airquality/") && body.get("error").is_some())
        {
            event(
                Level::Warn,
                format_args!("provider target={target} reason=api-error"),
            );
            return None;
        }
        Some(body)
    }

    fn caiyun_token(&self) -> &str {
        self.settings
            .api
            .colorful_clouds
            .token
            .as_deref()
            .filter(|token| !token.is_empty())
            .unwrap_or(DEFAULT_CAIYUN_TOKEN)
    }

    async fn caiyun(&self, product: &str, options: &[(&str, &str)]) -> Option<Value> {
        let target = match product {
            "realtime" => "ColorfulClouds.Realtime",
            "daily" => "ColorfulClouds.Daily",
            "hourly" => "ColorfulClouds.Hourly",
            "minutely" => "ColorfulClouds.Minutely",
            _ => "ColorfulClouds.API",
        };
        let mut url = Url::parse("https://api.caiyunapp.com").unwrap();
        let location = format!(
            "{},{}",
            self.location.longitude_text, self.location.latitude_text
        );
        url.path_segments_mut()
            .ok()?
            .extend(["v2.6", self.caiyun_token(), &location, product]);
        url.query_pairs_mut()
            .extend_pairs(options.iter().copied())
            .append_pair("lang", self.location.caiyun_language());
        let mut headers = HeaderMap::new();
        headers.insert(
            header::REFERER,
            hyper::header::HeaderValue::from_static("https://caiyunapp.com/"),
        );
        let body = self
            .json(Target::ColorfulClouds(target), url, headers)
            .await?;
        if body["status"] != "ok" {
            event(
                Level::Warn,
                format_args!("provider target={target} reason=api-error"),
            );
        }
        (body["status"] == "ok").then_some(body)
    }

    async fn caiyun_v3_cap(&self) -> Option<Value> {
        let target = "ColorfulClouds.AlertV3CAP";
        let mut url = Url::parse("https://singer.caiyunhub.com/v3/cap_alert/location").unwrap();
        url.query_pairs_mut()
            .append_pair("token", self.caiyun_token())
            .append_pair("longitude", &self.location.longitude_text)
            .append_pair("latitude", &self.location.latitude_text)
            .append_pair("language", &self.location.language);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::REFERER,
            hyper::header::HeaderValue::from_static("https://caiyunapp.com/"),
        );
        let body = self
            .json(Target::ColorfulClouds(target), url, headers)
            .await?;
        body["alerts"].as_array()?;
        Some(body)
    }

    async fn caiyun_realtime(&self) -> Option<Arc<Value>> {
        // v4 caches completed successes. Concurrent products each start their own fetch.
        if let Some(data) = self.realtime.lock().unwrap().clone() {
            return Some(data);
        }
        let data = Arc::new(self.caiyun("realtime", &[("alert", "true")]).await?);
        if data["result"]["realtime"]["status"] != "ok" {
            return None;
        }
        *self.realtime.lock().unwrap() = Some(data.clone());
        Some(data)
    }

    async fn qweather_air(&self) -> Option<Value> {
        if let Some(data) = self.qweather_air.get() {
            return Some(data.clone());
        }
        let path = format!(
            "/airquality/v1/current/{}/{}",
            self.location.latitude_text, self.location.longitude_text
        );
        let data = self.qweather(&path, &[]).await?;
        if truthy(&data["metadata"]["tag"]) {
            let _ = self.qweather_air.set(data.clone());
        }
        Some(data)
    }

    async fn caiyun_yesterday(&self) -> Option<&Value> {
        self.caiyun_yesterday
            .get_or_init(|| async {
                let begin = (Utc::now().timestamp() - 86_400).to_string();
                self.caiyun("hourly", &[("hourlysteps", "1"), ("begin", &begin)])
                    .await
            })
            .await
            .as_ref()
    }

    fn metadata(
        &self,
        name: &str,
        attribution: &str,
        reported: Option<i64>,
        source: &str,
        ttl: i64,
    ) -> Value {
        let now = Utc::now().timestamp();
        let mut value = json!({
            "attributionUrl": attribution, "expireTime": now + ttl,
            "latitude": self.location.latitude, "longitude": self.location.longitude,
            "providerName": name, "readTime": now, "reportedTime": reported.unwrap_or(now),
            "temporarilyUnavailable": false, "sourceType": source,
        });
        if let Some(logo) = self.logo(name) {
            value["providerLogo"] = json!(logo);
        }
        value
    }

    fn logo(&self, name: &str) -> Option<String> {
        let version = self.format.version();
        let file = match name.lines().next()?.trim() {
            "和风天气" | "QWeather" => "QWeather",
            "The Weather Channel" => "TWC",
            "BreezoMeter" => "BreezoMeter",
            // providerNameToLogo recognizes only this spelling of the English alias.
            "彩云天气" | "ColofulClouds" => "ColorfulClouds",
            "WAQI" | "World Air Quality Index Project" => "WAQI",
            "气象在线" | "WeatherOL" => "WeatherOL",
            _ => return None,
        };
        match file {
            "QWeather" | "TWC" | "BreezoMeter" => Some(format!(
                "https://weatherkit.apple.com/assets/{version}/{file}.png"
            )),
            _ => Some(format!(
                "{}/assets/providers/{version}/{file}.png",
                self.public_origin?.origin().ascii_serialization()
            )),
        }
    }
}

// Missing direct reads are optional. Parsing or doing arithmetic on an
// absent field instead produces NaN, which survives until serialization.
fn number_or_nan(format: Format, number: Option<f64>) -> Value {
    match number.filter(|n| n.is_finite()) {
        Some(n) => json!(n),
        None if format == Format::Json => Value::Null,
        None => json!(crate::flat::NAN_FIELD),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

// Multiplication coerces explicit null to zero.
// A missing property never reaches this conversion.
fn coerced_number(value: &Value) -> Option<f64> {
    match value {
        Value::Null => Some(0.0),
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                return Some(0.0);
            }
            // Number accepts integer literals in other bases, unlike parseFloat.
            let radix = match s.as_bytes() {
                [b'0', b'x' | b'X', ..] => 16,
                [b'0', b'o' | b'O', ..] => 8,
                [b'0', b'b' | b'B', ..] => 2,
                _ => return num(value),
            };
            u64::from_str_radix(&s[2..], radix).ok().map(|n| n as f64)
        }
        Value::Array(items) if items.is_empty() => Some(0.0),
        Value::Array(items) if items.len() == 1 && !items[0].is_boolean() => {
            coerced_number(&items[0])
        }
        Value::Bool(b) => Some(f64::from(*b)),
        _ => num(value),
    }
}

// QWeather parses a numeric prefix, unlike arithmetic on ColorfulClouds fields.
fn qweather_number(value: &Value, integer: bool) -> Option<f64> {
    static INT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[+-]?[0-9]+").unwrap());
    static FLOAT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[+-]?(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?").unwrap()
    });
    if let Some(n) = value.as_f64() {
        // parseInt first stringifies a number. Scientific notation stops at
        // the decimal point or exponent after its leading digit.
        if integer && n != 0.0 && !(1e-6..1e21).contains(&n.abs()) {
            return qweather_number(&Value::String(format!("{n:e}")), true);
        }
        return Some(if integer { n.trunc() } else { n });
    }
    if let Some(items) = value.as_array() {
        return qweather_number(items.first()?, integer);
    }
    let text = value.as_str()?.trim_start();
    let pattern = if integer { &INT } else { &FLOAT };
    pattern
        .find(text)?
        .as_str()
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
}

fn num(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
}

fn zoned_timestamp(text: &str) -> Option<i64> {
    if let Ok(date) = DateTime::parse_from_rfc3339(text) {
        return Some(date.timestamp());
    }
    if text.as_bytes().get(10) == Some(&b'T')
        && matches!(text.as_bytes().get(16), Some(b'Z' | b'+' | b'-'))
        && let Some((minutes, zone)) = text.split_at_checked(16)
        && let Ok(date) = DateTime::parse_from_rfc3339(&format!("{minutes}:00{zone}"))
    {
        return Some(date.timestamp());
    }
    None
}

fn timestamp(value: &Value) -> Option<i64> {
    if let Some(seconds) = num(value) {
        return Some(seconds.trunc() as i64);
    }
    let text = value.as_str()?;
    if let Some(seconds) = zoned_timestamp(text) {
        return Some(seconds);
    }
    for pattern in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(date) = NaiveDateTime::parse_from_str(text, pattern) {
            return Some(date.and_utc().timestamp());
        }
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()?
        .and_hms_opt(0, 0, 0)
        .map(|date| date.and_utc().timestamp())
}

fn condition(value: &Value, format: Format) -> Option<Value> {
    let code = MAPS["conditions"][value.as_str()?].as_str()?;
    Some(if format == Format::Wk3 {
        json!([code])
    } else {
        json!(code)
    })
}

fn amount(amount: f64, format: Format) -> Value {
    if format == Format::Wk3 {
        json!({"expected": amount, "minimum": amount, "maximum": amount})
    } else {
        json!(amount)
    }
}

fn put(target: &mut Value, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        target[key] = value;
    }
}

pub fn merge(target: &mut Value, source: Value) {
    if let Value::Object(fields) = source {
        if !target.is_object() {
            *target = Value::Object(Map::new());
        }
        let object = target.as_object_mut().unwrap();
        for (key, value) in fields {
            if value.is_object() && object.get(&key).is_some_and(Value::is_object) {
                merge(object.get_mut(&key).unwrap(), value);
            } else if !value.is_null() {
                object.insert(key, value);
            }
        }
    }
}
