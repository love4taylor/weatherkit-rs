// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted product selection and merging for Rust from NSRingo/WeatherKit's
// src/process/Response.mjs, src/function/parseWeatherKitURL.mjs and mergeWeatherKitAvailability.mjs.

use crate::{
    config::Settings,
    diagnostics::{self, Level, event},
    flat::WeatherBuffer,
    providers::{Format, Location, Providers, alerts, weather::Product},
    upstream::{Payload, Upstream},
};
use bytes::Bytes;
use hyper::{HeaderMap, header};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{future::Future, io, net::IpAddr};
use url::Url;

const AVAILABILITY: &[&str] = &[
    "airQuality",
    "currentWeather",
    "forecastDaily",
    "forecastHourly",
    "forecastPeriodic",
    "historicalComparisons",
    "weatherChanges",
    "forecastNextHour",
    "weatherAlerts",
    "weatherAlertNotifications",
    "news",
];

fn content_type(headers: &HeaderMap) -> &str {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or_default()
}

pub fn is_json(headers: &HeaderMap) -> bool {
    matches!(content_type(headers), "application/json" | "text/json")
}

// The Worker uses Fetch's decoded text unless Response.mjs selects bodyBytes.
pub fn worker_text(payload: &mut Payload) {
    if matches!(
        content_type(&payload.headers),
        "application/vnd.apple.flatbuffer"
            | "application/protobuf"
            | "application/x-protobuf"
            | "application/vnd.google.protobuf"
            | "application/grpc"
            | "application/grpc+proto"
            | "application/octet-stream"
    ) {
        return;
    }
    payload.decode_text();
}

// JSON.stringify serializes JavaScript Numbers, including integer inputs.
struct WorkerNumbers;

impl serde_json::ser::Formatter for WorkerNumbers {
    fn write_u64<W: ?Sized + io::Write>(&mut self, out: &mut W, value: u64) -> io::Result<()> {
        if value > (1 << 53) {
            return self.write_f64(out, value as f64);
        }
        serde_json::ser::CompactFormatter.write_u64(out, value)
    }

    fn write_i64<W: ?Sized + io::Write>(&mut self, out: &mut W, value: i64) -> io::Result<()> {
        if value.unsigned_abs() > (1 << 53) {
            return self.write_f64(out, value as f64);
        }
        serde_json::ser::CompactFormatter.write_i64(out, value)
    }

    fn write_f64<W: ?Sized + io::Write>(&mut self, out: &mut W, value: f64) -> io::Result<()> {
        if value == 0.0 {
            out.write_all(b"0")
        } else if (1e-6..1e21).contains(&value.abs()) {
            write!(out, "{value}")
        } else {
            serde_json::ser::CompactFormatter.write_f64(out, value)
        }
    }
}

pub fn stringify(value: &impl Serialize) -> Bytes {
    let mut bytes = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut bytes, WorkerNumbers);
    value
        .serialize(&mut serializer)
        .expect("JSON value serializes to memory");
    bytes.into()
}

// Serde reports EOF inside an object for both a missing colon and a missing
// closing brace. Look behind the last complete string, skipping escaped quotes.
fn ends_with_property_name(prefix: &str) -> bool {
    let Some(before_end) = prefix.trim_end().strip_suffix('"') else {
        return false;
    };
    for (quote, _) in before_end.rmatch_indices('"') {
        let preceding = &before_end[..quote];
        let escapes = preceding.bytes().rev().take_while(|&b| b == b'\\').count();
        if escapes % 2 == 0 {
            return preceding.trim_end().ends_with(['{', ',']);
        }
    }
    false
}

// Hono returns the JSON.parse message to the caller. Keep the input excerpt out of logs.
fn json_error(input: &[u8], error: serde_json::Error) -> String {
    let text = String::from_utf8_lossy(input);
    if matches!(&*text, "undefined" | "NaN" | "Infinity" | "[object Object]") {
        return format!("\"{text}\" is not valid JSON");
    }
    let line = text
        .split_inclusive('\n')
        .take(error.line().saturating_sub(1))
        .map(str::len)
        .sum::<usize>();
    let offset = line + error.column().saturating_sub(1);
    let offset = if error.is_eof() {
        text.len()
    } else {
        text.floor_char_boundary(offset)
    };
    let prefix = text.get(..offset).unwrap_or(&text);
    let position = prefix.encode_utf16().count();
    let previous = prefix.trim_end().chars().next_back();
    let reason = error.to_string();
    let kind = reason.split(" at line ").next().unwrap_or_default();
    let message = match kind {
        "invalid escape" => Some("Bad escaped character in JSON"),
        "invalid number" | "EOF while parsing a value" if prefix.ends_with('.') => {
            Some("Unterminated fractional number in JSON")
        }
        "invalid number" | "EOF while parsing a value"
            if prefix.trim_end_matches(['-', '+']).ends_with(['e', 'E']) =>
        {
            Some("Exponent part is missing a number in JSON")
        }
        "invalid number" | "EOF while parsing a value" if prefix.ends_with('-') => {
            Some("No number after minus sign in JSON")
        }
        "invalid number" if prefix.ends_with('0') => Some("Unexpected number in JSON"),
        "EOF while parsing an object" if ends_with_property_name(prefix) => {
            Some("Expected ':' after property name in JSON")
        }
        "EOF while parsing a string" => Some("Unterminated string in JSON"),
        "expected `:`" => Some("Expected ':' after property name in JSON"),
        "trailing characters" => Some("Unexpected non-whitespace character after JSON"),
        "EOF while parsing a list" | "expected `,` or `]`"
            if !matches!(previous, Some('[' | ',')) =>
        {
            Some("Expected ',' or ']' after array element in JSON")
        }
        "EOF while parsing an object" | "key must be a string" | "trailing comma"
            if previous == Some('{') =>
        {
            Some("Expected property name or '}' in JSON")
        }
        "EOF while parsing an object" | "key must be a string" | "trailing comma"
            if previous == Some(',') && !text[offset..].starts_with(']') =>
        {
            Some("Expected double-quoted property name in JSON")
        }
        "EOF while parsing an object" | "expected `,` or `}`" => {
            Some("Expected ',' or '}' after property value in JSON")
        }
        _ => None,
    };
    if let Some(message) = message {
        let line = prefix.replace("\r\n", "\n").replace('\r', "\n");
        let column = line
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .encode_utf16()
            .count()
            + 1;
        let line = line.matches('\n').count() + 1;
        return format!("{message} at position {position} (line {line} column {column})");
    }
    let Some(token) = text.get(offset..).and_then(|tail| tail.chars().next()) else {
        return "Unexpected end of JSON input".into();
    };
    // V8 shows at most ten UTF-16 units on either side of a token in long input.
    let short = text.encode_utf16().take(21).count() <= 20;
    let start = if short {
        0
    } else {
        position.saturating_sub(10)
    };
    let end = if short { 20 } else { position + 10 };
    let mut units = text.encode_utf16().skip(start);
    let excerpt: Vec<_> = units.by_ref().take(end - start).collect();
    let prefix = if start == 0 { "" } else { "..." };
    let suffix = if units.next().is_some() { "..." } else { "" };
    let excerpt = String::from_utf16_lossy(&excerpt);
    format!("Unexpected token '{token}', {prefix}\"{excerpt}\"{suffix} is not valid JSON")
}

// JavaScript enumerates canonical array-index keys before other properties.
// Keep insertion order for ordinary weather objects without rebuilding them.
fn order_json_keys(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(order_json_keys),
        Value::Object(fields) => {
            fields.values_mut().for_each(order_json_keys);
            let index = |key: &str| {
                if key.len() > 1 && key.starts_with('0')
                    || !key.as_bytes().first().is_some_and(u8::is_ascii_digit)
                {
                    return u32::MAX;
                }
                key.parse::<u32>().unwrap_or(u32::MAX)
            };
            if fields.keys().map(|key| index(key)).is_sorted() {
                return;
            }
            let mut items = std::mem::take(fields).into_iter().collect::<Vec<_>>();
            items.sort_by_key(|(key, _)| index(key));
            fields.extend(items);
        }
        _ => {}
    }
}

pub fn worker_json(payload: &Payload, availability: bool) -> Result<Bytes, String> {
    let mut value: Value =
        serde_json::from_slice(&payload.body).map_err(|error| json_error(&payload.body, error))?;
    if availability && let Value::Array(original) = &mut value {
        merge_availability(original);
    }
    order_json_keys(&mut value);
    Ok(stringify(&value))
}

fn merge_availability(original: &mut Vec<Value>) {
    let mut capabilities = Vec::new();
    for item in original
        .iter()
        .cloned()
        .chain(AVAILABILITY.iter().map(|value| json!(value)))
    {
        // JavaScript Set deduplicates scalars, but each object in Apple JSON
        // has independent identity.
        if item.is_object() || item.is_array() || !capabilities.contains(&item) {
            capabilities.push(item);
        }
    }
    event(
        Level::Debug,
        format_args!(
            "availability original={} merged={}",
            original.len(),
            capabilities.len()
        ),
    );
    *original = capabilities;
}

pub fn valid_locale(locale: &str) -> bool {
    locale
        .split('-')
        .all(|tag| !tag.is_empty() && tag.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

fn params(url: &Url) -> Option<(Location, Vec<String>)> {
    let mut path = url.path_segments()?.skip(3);
    let locale = path.next()?;
    if !valid_locale(locale) {
        return None;
    }
    let lat = path.next()?;
    let lon = path.next()?;
    if path.next().is_some() {
        return None;
    }
    let (language, region) = match locale.rsplit_once('-') {
        Some((language, region))
            if region.len() == 2 && region.bytes().all(|byte| byte.is_ascii_alphabetic()) =>
        {
            (language, region)
        }
        _ => (locale, ""),
    };
    let query_first = |field: &str| {
        url.query_pairs()
            .find(|(key, _)| key == field)
            .map(|(_, value)| value.into_owned())
    };
    let country = query_first("country")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| region.into())
        .to_ascii_uppercase();
    let datasets = query_first("dataSets")
        .unwrap_or_default()
        .split(',')
        .map(str::to_owned)
        .collect();
    let mut location = Location::new(lat, lon, language.into(), country)?;
    // parseWeatherKitURL keeps the original spelling only for v1.
    if !url.path().starts_with("/api/v1/") {
        let coordinate = |number: f64| {
            if number == 0.0 {
                "0".to_owned()
            } else if number.abs() < 1e-6 {
                format!("{number:e}")
            } else {
                number.to_string()
            }
        };
        location.latitude_text = coordinate(location.latitude);
        location.longitude_text = coordinate(location.longitude);
    }
    Some((location, datasets))
}

pub struct RequestContext<'a> {
    pub upstream: &'a Upstream,
    pub url: &'a Url,
    pub settings: &'a Settings,
    pub ip: Option<IpAddr>,
    pub public_origin: Option<&'a Url>,
}

async fn inject_products(
    providers: &Providers<'_>,
    original: &[Option<Option<Value>>; 6],
) -> [Option<Value>; 6] {
    let (air, current, daily, hourly, minutely, alerts) = tokio::join!(
        inject(&original[0], "InjectAirQuality", |value| {
            providers.replace_air(value)
        }),
        inject(&original[1], "InjectCurrentWeather", |value| {
            providers.replace_weather(Product::Current, value)
        }),
        inject(&original[2], "InjectForecastDaily", |value| {
            providers.replace_weather(Product::Daily, value)
        }),
        inject(&original[3], "InjectForecastHourly", |value| {
            providers.replace_weather(Product::Hourly, value)
        }),
        inject(&original[4], "InjectForecastNextHour", |value| {
            providers.replace_weather(Product::Minutely, value)
        }),
        inject(&original[5], "InjectWeatherAlerts", |value| async {
            Ok(providers.replace_alerts(value).await)
        }),
    );
    [air, current, daily, hourly, minutely, alerts]
}

async fn inject<F>(
    original: &Option<Option<Value>>,
    operation: &'static str,
    process: impl FnOnce(Option<Value>) -> F,
) -> Option<Value>
where
    F: Future<Output = Result<Option<Value>, &'static str>>,
{
    let original = original.as_ref()?;
    let result = process(original.clone()).await.unwrap_or_else(|reason| {
        event(
            Level::Warn,
            format_args!("inject operation={operation} result=preserved reason={reason:?}"),
        );
        None
    });
    let outcome = if result.is_some() {
        "candidate"
    } else {
        "preserved"
    };
    event(
        Level::Debug,
        format_args!("inject operation={operation} result={outcome}"),
    );
    result
}

pub async fn weather(
    context: RequestContext<'_>,
    payload: &Payload,
    version: u8,
) -> Result<Option<Bytes>, &'static str> {
    let Some((location, requested)) = params(context.url) else {
        event(
            Level::Warn,
            format_args!("weather version={version} reason=invalid-parameters"),
        );
        return Ok(None);
    };
    let format = if content_type(&payload.headers) == "application/vnd.apple.flatbuffer" {
        if version == 3 {
            Format::Wk3
        } else {
            Format::Wk2
        }
    } else if version == 3 && payload.status == hyper::StatusCode::OK && is_json(&payload.headers) {
        Format::Json
    } else {
        event(
            Level::Warn,
            format_args!("weather version={version} reason=unsupported-format"),
        );
        return Ok(None);
    };
    let protocol = match format {
        Format::Wk2 => "wk2",
        Format::Wk3 => "wk3",
        Format::Json => "wk3-json",
    };
    // Only DEBUG inspects Apple-only fields for per-product diagnostics.
    let skip_unchanged = format != Format::Json && !diagnostics::enabled(Level::Debug);
    let weather = &context.settings.weather;
    let keep_forecasts =
        weather.provider == "WeatherKit" || !weather.replace.contains(&location.country);
    let selected = |name: &str| {
        requested.iter().any(|field| field == name)
            && context.settings.data_sets.iter().any(|field| field == name)
    };
    let should_decode = |name: &str| {
        let unchanged = match name {
            "currentWeather" | "forecastDaily" | "forecastHourly" => keep_forecasts,
            "forecastNextHour" => context.settings.next_hour.provider == "WeatherKit",
            _ => false,
        };
        selected(name) && !(skip_unchanged && unchanged)
    };
    let names = [
        "airQuality",
        "currentWeather",
        "forecastDaily",
        "forecastHourly",
        "forecastNextHour",
        "weatherAlerts",
    ];
    if diagnostics::enabled(Level::Info) {
        let selected = names
            .iter()
            .copied()
            .filter(|name| selected(name))
            .collect::<Vec<_>>();
        event(
            Level::Info,
            format_args!(
                "weather protocol={protocol} selected={:?}",
                selected.join(",")
            ),
        );
    }
    if !names.iter().any(|name| should_decode(name)) {
        return Ok(None);
    }

    let body = payload.body.as_ref();
    let mut document = None;
    let mut buffer = None;
    if format == Format::Json {
        let Ok(text) = std::str::from_utf8(body) else {
            event(
                Level::Warn,
                format_args!("preserve protocol={protocol} reason=invalid-utf8"),
            );
            return Ok(None);
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let threshold = 4 * 1024 * 1024;
        if text.len() > threshold && text.encode_utf16().take(threshold + 1).count() > threshold {
            event(
                Level::Warn,
                format_args!("preserve protocol={protocol} reason=json-limit"),
            );
            return Ok(None);
        }
        let Ok(parsed) = serde_json::from_str::<Map<String, Value>>(text) else {
            event(
                Level::Warn,
                format_args!("preserve protocol={protocol} reason=invalid-json"),
            );
            return Ok(None);
        };
        document = Some(parsed);
    } else {
        let Ok(parsed) = WeatherBuffer::new(body, version) else {
            event(
                Level::Warn,
                format_args!("preserve protocol={protocol} reason=invalid-flatbuffer"),
            );
            return Ok(None);
        };
        buffer = Some(parsed);
    }

    // Outer None represents an untouched product. Inner None represents a
    // physically absent slot that can be backfilled by its provider.
    let existing = |name: &str| -> Option<Option<Value>> {
        if !should_decode(name) {
            return None;
        }
        if let Some(buffer) = &buffer {
            buffer
                .get(name)
                .map_err(|_| {
                    event(
                        Level::Warn,
                        format_args!(
                            "preserve protocol={protocol} reason=decode-failed dataset={name}"
                        ),
                    );
                })
                .ok()
        } else {
            Some(
                document
                    .as_ref()?
                    .get(name)
                    .filter(|value| !value.is_null())
                    .cloned(),
            )
        }
    };
    let original = names.map(existing);
    let providers = Providers::new(
        context.upstream,
        context.settings,
        location,
        format,
        context.ip,
        context.public_origin,
    );
    let updates = inject_products(&providers, &original).await;
    let changes: Map<String, Value> = names
        .into_iter()
        .zip(updates)
        .zip(original)
        .filter_map(|((name, new), old)| {
            let new = new?;
            if !new["metadata"].is_object() || new["metadata"]["temporarilyUnavailable"] == true {
                event(
                    Level::Debug,
                    format_args!("preserve dataset={name} reason=metadata-unavailable"),
                );
                return None;
            }
            if old.flatten().as_ref() == Some(&new) {
                event(
                    Level::Debug,
                    format_args!("preserve dataset={name} reason=unchanged"),
                );
                return None;
            }
            if name == "forecastNextHour" {
                event(
                    Level::Debug,
                    format_args!(
                        "next_hour minutes={} summary={} conditions={}",
                        new["minutes"].as_array().map_or(0, Vec::len),
                        new["summary"].as_array().map_or(0, Vec::len),
                        new["condition"].as_array().map_or(0, Vec::len)
                    ),
                );
            }
            if diagnostics::enabled(Level::Debug) {
                let fields = new.as_object().map_or(0, Map::len);
                let rows = ["pollutants", "days", "hours", "minutes", "alerts"]
                    .iter()
                    .find_map(|key| new[*key].as_array().map(Vec::len));
                event(
                    Level::Debug,
                    format_args!(
                        "candidate dataset={name} fields={fields} rows={}",
                        rows.unwrap_or_default()
                    ),
                );
            }
            Some((name.to_owned(), new))
        })
        .collect();
    if changes.is_empty() {
        return Ok(None);
    }
    if diagnostics::enabled(Level::Debug) {
        event(
            Level::Debug,
            format_args!(
                "patch protocol={protocol} datasets={}",
                changes
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        );
    }
    let response = if let Some(buffer) = buffer {
        buffer.overlay(&changes).map(Bytes::from)
    } else {
        let Some(mut document) = document else {
            return Ok(None);
        };
        document.extend(changes);
        let mut document = Value::Object(document);
        order_json_keys(&mut document);
        Some(stringify(&document))
    };
    if response.is_none() {
        event(
            Level::Warn,
            format_args!("preserve protocol={protocol} reason=encode-failed"),
        );
    }
    Ok(response)
}

pub async fn alert_details(
    upstream: &Upstream,
    url: &Url,
    settings: &Settings,
    headers: &HeaderMap,
    ip: Option<IpAddr>,
) -> Value {
    let parameter = |field: &str| {
        url.query_pairs()
            .find(|(key, _)| key == field)
            .map(|(_, value)| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let identifier = parameter("ids").unwrap_or_default();
    let language = parameter("lang").unwrap_or_else(|| "zh-CN".into());
    if alerts::page_id(&identifier) {
        event(
            Level::Info,
            format_args!("alert_lookup source=QWeatherWeb id_kind=page"),
        );
        let country = if identifier
            .rsplit_once('-')
            .is_some_and(|(_, id)| id.starts_with("101"))
        {
            "CN"
        } else {
            ""
        };
        if let Some(collection) =
            alerts::fetch_page(upstream, &identifier, &language, headers, ip).await
        {
            return collection.details(&identifier, &language, country);
        }
    } else if let Some((lat, lon)) = identifier.split_once(',') {
        static NUMBER: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"^-?[0-9]+(?:\.[0-9]+)?$").unwrap());
        let country = parameter("country")
            .map(|value| value.to_ascii_uppercase())
            .unwrap_or_else(|| "CN".into());
        if NUMBER.is_match(lat)
            && NUMBER.is_match(lon)
            && let Some(location) = Location::new(lat, lon, language.clone(), country.clone())
        {
            let provider = diagnostics::provider(&settings.weather_alerts.provider);
            event(
                Level::Info,
                format_args!("alert_lookup source={provider} id_kind=coordinates"),
            );
            let providers = Providers::new(upstream, settings, location, Format::Json, ip, None);
            if let Some(collection) = providers
                .alert_source(&settings.weather_alerts.provider)
                .await
            {
                return collection.details(&identifier, &language, &country);
            }
        } else {
            event(
                Level::Warn,
                format_args!("alert_lookup reason=invalid-coordinates"),
            );
        }
    } else {
        event(
            Level::Warn,
            format_args!("alert_lookup reason=unsupported-identifier"),
        );
    }
    json!([])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_json_sorts_only_canonical_array_indices_in_nested_objects() {
        let mut value =
            serde_json::json!([{"x":0,"4294967295":1,"4294967294":2,"001":3,"1":4,"-0":5}]);
        order_json_keys(&mut value);
        assert_eq!(
            stringify(&value),
            r#"[{"1":4,"4294967294":2,"x":0,"4294967295":1,"001":3,"-0":5}]"#
        );
    }

    #[test]
    fn json_syntax_errors_report_utf16_offsets_and_columns() {
        for (input, expected) in [
            (
                "{\r\n\"☁🌧\" 1}",
                "Expected ':' after property name in JSON at position 9 (line 2 column 7)",
            ),
            (
                r#"{"data":2"#,
                "Expected ',' or '}' after property value in JSON at position 9 (line 1 column 10)",
            ),
        ] {
            let error = serde_json::from_str::<Value>(input).unwrap_err();
            assert_eq!(json_error(input.as_bytes(), error), expected);
        }
    }

    #[test]
    fn bcp47_scripts_and_country_override() {
        let url = Url::parse("https://weatherkit.apple.com/api/v3/weather/zh-Hans-HK/30.2/120.8?country=cn&dataSets=weatherAlerts,currentWeather&timezone=Asia%2FShanghai").unwrap();
        let (loc, sets) = params(&url).unwrap();
        assert_eq!((loc.latitude, loc.longitude), (30.2, 120.8));
        assert_eq!(loc.language, "zh-Hans");
        assert_eq!(loc.country, "CN");
        assert_eq!(sets, ["weatherAlerts", "currentWeather"]);
    }
}
