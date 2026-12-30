// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted product selection and merging for Rust from NSRingo/WeatherKit's
// src/process/Response.mjs, src/function/parseWeatherKitURL.mjs and mergeWeatherKitAvailability.mjs.

use crate::{
    config::Settings,
    diagnostics::{self, Level, event},
    flat::WeatherBuffer,
    providers::{Format, Location, Providers, alerts, weather::Product},
    upstream::{Payload, Upstream, decoded},
};
use bytes::Bytes;
use hyper::{HeaderMap, header};
use serde_json::{Map, Value, json};
use std::{future::Future, net::IpAddr};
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

pub fn availability(payload: &Payload, limit: usize) -> Result<Option<Bytes>, &'static str> {
    if !is_json(&payload.headers) {
        return Ok(None);
    }
    let Some(body) = decoded(payload, limit) else {
        return Ok(None);
    };
    let Value::Array(original) =
        serde_json::from_slice(&body).map_err(|_| "invalid availability JSON")?
    else {
        return Ok(None);
    };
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
    if capabilities == original {
        return Ok(None);
    }
    Ok(encode(&capabilities, limit))
}

fn encode(value: &impl serde::Serialize, limit: usize) -> Option<Bytes> {
    let bytes = serde_json::to_vec(value).ok()?;
    (bytes.len() <= limit).then(|| bytes.into())
}

fn params(url: &Url) -> Option<(Location, Vec<String>)> {
    let mut path = url.path_segments()?.skip(3);
    let locale = path.next()?;
    if locale.is_empty()
        || !locale
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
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
    // parseWeatherKitURL keeps the original spelling for v1 and v2 only.
    if url.path().starts_with("/api/v3/") {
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
    on_error: impl Fn(&'static str) + Sync,
) -> Result<[Option<Value>; 6], &'static str> {
    let (air, current, daily, hourly, minutely, alerts) = tokio::join!(
        inject(&on_error, &original[0], "InjectAirQuality", |value| {
            providers.replace_air(value)
        }),
        inject(&on_error, &original[1], "InjectCurrentWeather", |value| {
            providers.replace_weather(Product::Current, value)
        }),
        inject(&on_error, &original[2], "InjectForecastDaily", |value| {
            providers.replace_weather(Product::Daily, value)
        }),
        inject(&on_error, &original[3], "InjectForecastHourly", |value| {
            providers.replace_weather(Product::Hourly, value)
        }),
        inject(&on_error, &original[4], "InjectForecastNextHour", |value| {
            providers.replace_weather(Product::Minutely, value)
        }),
        inject(
            &on_error,
            &original[5],
            "InjectWeatherAlerts",
            |value| async { Ok(providers.replace_alerts(value).await) }
        ),
    );
    Ok([air?, current?, daily?, hourly?, minutely?, alerts?])
}

async fn inject<F>(
    on_error: &impl Fn(&'static str),
    original: &Option<Option<Value>>,
    operation: &'static str,
    process: impl FnOnce(Option<Value>) -> F,
) -> Result<Option<Value>, &'static str>
where
    F: Future<Output = Result<Option<Value>, &'static str>>,
{
    let Some(original) = original else {
        return Ok(None);
    };
    let result = process(original.clone())
        .await
        .inspect_err(|&error| on_error(error))?;
    let outcome = if result.is_some() {
        "candidate"
    } else {
        "preserved"
    };
    event(
        Level::Debug,
        format_args!("inject operation={operation} result={outcome}"),
    );
    Ok(result)
}

pub async fn weather(
    context: RequestContext<'_>,
    payload: &Payload,
    version: u8,
    limit: usize,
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
    let skip_unchanged = format == Format::Wk3 && !diagnostics::enabled(Level::Debug);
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

    let Some(body) = decoded(payload, limit) else {
        return Ok(None);
    };
    let mut document = None;
    let mut buffer = None;
    if format == Format::Json {
        let Ok(text) = std::str::from_utf8(&body) else {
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
        let Ok(parsed) = WeatherBuffer::new(&body, version) else {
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
    let (original, updates) = if format == Format::Wk2 && original.iter().flatten().count() > 1 {
        // Promise.all rejects as soon as one product fails, but its siblings
        // continue (e.g. the history request after current air quality).
        let upstream = context.upstream.clone();
        let settings = context.settings.clone();
        let origin = context.public_origin.cloned();
        let ip = context.ip;
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        diagnostics::spawn(async move {
            let providers =
                Providers::new(&upstream, &settings, location, format, ip, origin.as_ref());
            let updates = inject_products(&providers, &original, |error| {
                let _ = sender.try_send(Err(error));
            })
            .await;
            if let Ok(updates) = updates {
                let _ = sender.try_send(Ok((original, updates)));
            }
        });
        receiver.recv().await.ok_or("WK2 product task stopped")??
    } else {
        let providers = Providers::new(
            context.upstream,
            context.settings,
            location,
            format,
            context.ip,
            context.public_origin,
        );
        let updates = inject_products(&providers, &original, |_| {}).await?;
        (original, updates)
    };
    let changes: Map<String, Value> = names
        .into_iter()
        .zip(updates)
        .zip(original)
        .filter_map(|((name, new), old)| {
            let new = new?;
            if format != Format::Wk2
                && (!new["metadata"].is_object()
                    || new["metadata"]["temporarilyUnavailable"] == true)
            {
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
        buffer.overlay(&changes, limit).map(Bytes::from)
    } else {
        let Some(mut document) = document else {
            return Ok(None);
        };
        document.extend(changes);
        encode(&document, limit)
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
    fn bcp47_scripts_and_country_override() {
        let url = Url::parse("https://weatherkit.apple.com/api/v3/weather/zh-Hans-HK/30.2/120.8?country=cn&dataSets=weatherAlerts,currentWeather&timezone=Asia%2FShanghai").unwrap();
        let (loc, sets) = params(&url).unwrap();
        assert_eq!((loc.latitude, loc.longitude), (30.2, 120.8));
        assert_eq!(loc.language, "zh-Hans");
        assert_eq!(loc.country, "CN");
        assert_eq!(sets, ["weatherAlerts", "currentWeather"]);
    }
}
