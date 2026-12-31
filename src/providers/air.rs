// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted air quality calculations for Rust from NSRingo/WeatherKit's
// src/class/AirQuality.mjs (Virgil Clyne & Wordless Echo), SimplePrecisionMath.mjs and QWeather.mjs.
// Upstream credits Claude for precision math and Horatio (PR #107) for the rounding and CO fixes.

use super::{
    Providers, Target, coerced_number, merge, num, number_or_nan, qweather_number, timestamp,
    truthy,
};
use crate::diagnostics::{self, Level, event};
use chrono::{Duration, Timelike};
use hyper::{HeaderMap, Method, header};
use serde_json::{Value, json};
use std::sync::LazyLock;
use url::Url;

static TABLE: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../vendor/weatherkit/air-quality.json")).unwrap()
});
const UG: &str = "MICROGRAMS_PER_CUBIC_METER";
const MG: &str = "MILLIGRAMS_PER_CUBIC_METER";
const PPB: &str = "PARTS_PER_BILLION";
const PPM: &str = "PARTS_PER_MILLION";

// QWeather.#Metadata keeps Date.now() / 1000 unrounded for air quality.
// A non-integer timestamp prevents FlatBuffer backfill unless Apple supplied metadata.
fn qweather_air_times(metadata: &mut Value, millis: i64) {
    let seconds = |delta: i64| {
        if millis % 1000 == 0 {
            json!(millis / 1000 + delta)
        } else {
            json!(millis as f64 / 1000.0 + delta as f64)
        }
    };
    metadata["readTime"] = seconds(0);
    metadata["reportedTime"] = seconds(0);
    metadata["expireTime"] = seconds(3600);
}

fn scale(key: &str) -> &'static Value {
    &TABLE["Scales"][key]
}

// Providers build different object literals. Only newly introduced keys take
// their order from the selected provider; Apple keys keep their original slots.
fn order_air_fields(air: &mut Value, original_len: usize, index: &Value, provider: &str) {
    let order: &[&str] = match provider {
        "QWeather" if index["index"] == -1 => &[
            "metadata",
            "pollutants",
            "previousDayComparison",
            "index",
            "isSignificant",
            "categoryIndex",
        ],
        "QWeather" => &[
            "metadata",
            "categoryIndex",
            "index",
            "isSignificant",
            "pollutants",
            "previousDayComparison",
        ],
        "WAQI" => &["metadata", "categoryIndex", "index", "isSignificant"],
        "ColorfulCloudsUS" | "ColorfulCloudsCN" => &[
            "metadata",
            "pollutants",
            "previousDayComparison",
            "categoryIndex",
            "index",
            "isSignificant",
        ],
        _ => &[
            "index",
            "isSignificant",
            "categoryIndex",
            "pollutants",
            "metadata",
        ],
    };
    if let Some(fields) = air.as_object_mut() {
        let appended = fields
            .keys()
            .skip(original_len)
            .cloned()
            .collect::<Vec<_>>();
        let trailing = [
            "primaryPollutant",
            "scale",
            "pollutants",
            "previousDayComparison",
        ];
        for key in order
            .iter()
            .copied()
            .chain(trailing.into_iter().filter(|key| !order.contains(key)))
        {
            if appended.iter().any(|item| item == key)
                && let Some((name, value)) = fields.shift_remove_entry(key)
            {
                fields.insert(name, value);
            }
        }
    }
}

fn scale_name(key: &str) -> Option<String> {
    let scale = &scale(key)["weatherKitScale"];
    let name = scale["name"].as_str()?;
    Some(if let Some(version) = num(&scale["version"]) {
        format!("{name}.{version}")
    } else {
        name.into()
    })
}

fn scale_matches(name: &str, template: &str) -> bool {
    name == template
        || name
            .strip_prefix(template)
            .and_then(|suffix| suffix.strip_prefix('.'))
            .is_some_and(|version| {
                !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
            })
}

// InjectComparison checks truthiness before CompareCategoryIndexes calls Number().
// Only a falsy value requests today's data. An invalid rank compares as UNKNOWN.
fn comparison_rank(value: &Value) -> Option<f64> {
    truthy(value).then(|| coerced_number(value).unwrap_or(-1.0))
}

fn decimal_factor(value: f64) -> f64 {
    if value.fract() == 0.0 {
        return 1.0;
    }
    let digits = if value.abs() < 1e-6 {
        format!("{value:e}")
    } else {
        value.to_string()
    };
    let precision = digits
        .split_once('.')
        .map_or(0, |(_, decimals)| decimals.len());
    10_f64.powi(precision as i32)
}

fn ceil_precision(value: f64, boundary: f64) -> f64 {
    let scale = decimal_factor(boundary);
    let scaled = value * scale;
    (scaled - f64::EPSILON * scaled.abs().max(1.0) * 8.0).ceil() / scale
}

fn includes(range: &Value, value: f64) -> bool {
    let Some(lower) = num(&range[0]) else {
        return false;
    };
    let upper = num(&range[1]).unwrap_or(f64::INFINITY);
    ceil_precision(value, lower) >= lower
        && (upper.is_infinite() || ceil_precision(value, upper) <= upper)
}

fn category(key: &str, index: f64) -> Option<i64> {
    scale(key)["categories"]["ranges"]
        .as_array()?
        .iter()
        .find(|range| includes(&range["indexes"], index))?["categoryIndex"]
        .as_i64()
}

fn caiyun_history_rank(source: &Value, usa: bool) -> Result<Option<i64>, &'static str> {
    let hourly = &source["result"]["hourly"];
    if hourly["status"] != "ok" {
        return Ok(None);
    }
    // YesterdayAirQuality destructures value before building metadata. A missing
    // scale within value is allowed and yields an unknown rank.
    let aqi = &hourly["air_quality"]["aqi"];
    let value = aqi
        .get(0)
        .or_else(|| aqi.get("0"))
        .and_then(|row| row.get("value"))
        .filter(|value| !value.is_null())
        .ok_or("missing ColorfulClouds historical AQI value")?;
    super::weather::caiyun_location(source)?;
    let (key, code) = if usa {
        ("EPA_NowCast", "usa")
    } else {
        ("HJ6332012", "chn")
    };
    let rank = value
        .get(code)
        .and_then(coerced_number)
        .and_then(|index| category(key, index))
        .unwrap_or(-1);
    Ok(Some(rank))
}

fn conversion(
    amount: f64,
    from: &str,
    to: &str,
    source_factor: f64,
    target_factor: f64,
) -> Option<f64> {
    if amount < 0.0 || !amount.is_finite() {
        return None;
    }
    let prefix = |unit| match unit {
        UG | PPB => Some(1.0),
        MG | PPM => Some(1000.0),
        _ => None,
    };
    let gas = |unit| matches!(unit, PPB | PPM);
    let base = amount * prefix(from)?;
    if gas(from) && gas(to) && source_factor == target_factor || !gas(from) && !gas(to) {
        return Some(base / prefix(to)?);
    }
    let in_micrograms = if gas(from) {
        if source_factor <= 0.0 {
            return None;
        }
        base * source_factor
    } else {
        base
    };
    let normalized = if gas(to) {
        if target_factor <= 0.0 {
            return None;
        }
        in_micrograms / target_factor
    } else {
        in_micrograms
    };
    Some(normalized / prefix(to)?)
}

fn pollutant_name(code: &str) -> Option<&'static str> {
    match code {
        "co" => Some("CO"),
        "no" => Some("NO"),
        "no2" => Some("NO2"),
        "so2" => Some("SO2"),
        "o3" => Some("OZONE"),
        "nox" => Some("NOX"),
        "pm25" | "pm2p5" => Some("PM2_5"),
        "pm10" => Some("PM10"),
        _ => None,
    }
}

fn convert_pollutant(pollutant: &mut Value, unit: &str, factor: f64) -> bool {
    let kind = pollutant["pollutantType"].as_str().unwrap_or_default();
    let from = pollutant["units"].as_str().unwrap_or_default();
    let factor_from = num(&TABLE["STP_ConversionFactors"]["US"][kind]).unwrap_or(-1.0);
    if let Some(amount) = num(&pollutant["amount"])
        .and_then(|amount| conversion(amount, from, unit, factor_from, factor))
    {
        pollutant["units"] = json!(unit);
        pollutant["amount"] = json!(amount);
        true
    } else {
        false
    }
}

// SimplePrecisionMath rounds each intermediate result to 15 decimal
// places. The order matters for JSON sub-indexes and category boundaries.
fn fixed15(value: f64) -> f64 {
    if value.fract() == 0.0 {
        value
    } else {
        format!("{value:.15}").parse().unwrap_or(value)
    }
}

fn decimal_sum(a: f64, b: f64) -> f64 {
    let (a, b) = (fixed15(a), fixed15(b));
    let factor = decimal_factor(a).max(decimal_factor(b));
    fixed15(((a * factor).round() + (b * factor).round()) / factor)
}

fn scaled_integer(value: f64) -> (f64, f64) {
    let factor = decimal_factor(value);
    ((value * factor).round(), factor)
}

fn decimal_ratio(a: f64, b: f64) -> f64 {
    let (numerator, a_scale) = scaled_integer(a);
    let (denominator, b_scale) = scaled_integer(b);
    fixed15((numerator / denominator) * (b_scale / a_scale))
}

fn decimal_product(a: f64, b: f64) -> f64 {
    let (left, a_scale) = scaled_integer(a);
    let (right, b_scale) = scaled_integer(b);
    fixed15((left * right) / (a_scale * b_scale))
}

fn pollutant_index(pollutant: &Value, definition: &Value) -> Option<f64> {
    let amount = num(&pollutant["amount"])?;
    let ranges = &definition["ranges"];
    if amount < num(&ranges["min"]["amounts"][0])? {
        return num(&ranges["min"]["indexes"][0]);
    }
    if pollutant["units"] != definition["units"] {
        return None;
    }
    let max = num(&ranges["max"]["amounts"][1])?;
    let range = if amount > max {
        &ranges["max"]
    } else {
        ranges["value"]
            .as_array()?
            .iter()
            .find(|range| includes(&range["amounts"], amount))?
    };
    let (min_amount, max_amount) = (num(&range["amounts"][0])?, num(&range["amounts"][1])?);
    let (min_index, max_index) = (num(&range["indexes"][0])?, num(&range["indexes"][1])?);
    let base = if amount > max_amount {
        max_index
    } else {
        min_index
    };
    let slope = decimal_ratio(
        decimal_sum(max_index, -min_index),
        decimal_sum(max_amount, -min_amount),
    );
    let offset = decimal_product(slope, decimal_sum(amount, -min_amount));
    let value = decimal_sum(offset, base);
    value.is_finite().then_some(value)
}

fn index_fields(
    key: &str,
    index: impl Into<Value>,
    category: i64,
    primary: impl Into<Value>,
) -> Option<Value> {
    let significant = scale(key)["categories"]["significantIndex"].as_i64()?;
    Some(
        json!({"index": index.into(), "categoryIndex": category, "primaryPollutant": primary.into(),
        "isSignificant": category >= significant, "scale": scale_name(key)?}),
    )
}

fn risk_index(pollutants: &mut [Value], key: &str, multi: bool) -> Option<(i64, String)> {
    let definition = scale(key);
    let concentration = |kind: &str| {
        pollutants
            .iter()
            .find(|item| item["pollutantType"] == kind && item["units"] == UG)
            .and_then(|pollutant| num(&pollutant["amount"]))
            .unwrap_or(0.0)
            .max(0.0)
    };
    let risk = |kind, factor| {
        let amount = concentration(kind);
        if multi {
            num(&definition["weights"][factor]).unwrap_or(0.0) * amount
        } else {
            ((num(&definition["betas"][factor]).unwrap_or(0.0) * amount).exp() - 1.0) * 100.0
        }
    };
    let contributions = [
        ("NO2", risk("NO2", "NO2")),
        ("SO2", risk("SO2", "SO2")),
        ("OZONE", risk("OZONE", "O3")),
        ("PM10", risk("PM10", "PM10")),
        ("PM2_5", risk("PM2_5", "PM2_5")),
    ];
    let pm = if multi {
        let [(_, pm10), (_, pm25)] = [contributions[3], contributions[4]];
        if pm10 > pm25 * 1.2 { pm10 } else { pm25 }
    } else {
        contributions[3].1.max(contributions[4].1)
    };
    let total = (contributions[0..3]
        .iter()
        .map(|(_, value)| value)
        .sum::<f64>()
        + pm)
        * if multi {
            num(&definition["beta"])?
        } else {
            1.0
        };
    let mut primary = "NOT_AVAILABLE";
    let mut max_risk = -1.0;
    for pollutant in pollutants {
        let kind = pollutant["pollutantType"].as_str().unwrap_or_default();
        let risk = contributions
            .iter()
            .find(|(name, _)| *name == kind)
            .map_or(-1.0, |(_, value)| *value);
        if risk > max_risk {
            primary = contributions.iter().find(|(name, _)| *name == kind)?.0;
            max_risk = risk;
        }
        pollutant["index"] = json!(risk);
    }
    Some((category(key, total)?, primary.into()))
}

fn primary<'a>(pollutants: &'a [Value], key: &str) -> Option<(f64, i64, &'a Value)> {
    let mut winner: Option<(f64, i64, &Value)> = None;
    for pollutant in pollutants {
        // PrimaryPollutant uses Number.isFinite, so string sub-indexes do not compete.
        let Some(index) = pollutant["index"].as_f64() else {
            continue;
        };
        let category = category(key, index).unwrap_or(-1);
        if winner.is_none_or(|(old, rank, _)| category > rank || category == rank && index > old) {
            winner = Some((index, category, &pollutant["pollutantType"]));
        }
    }
    winner
}

fn calculation_scale(configured: &str) -> &str {
    if scale(configured).is_null() {
        "UBA"
    } else {
        configured
    }
}

fn calculate(
    source: &mut Value,
    configured: &str,
    allow_over_range: bool,
    force_primary: bool,
) -> Option<Value> {
    if configured == "None" {
        return None;
    }
    let key = calculation_scale(configured);
    let mut pollutants = source["pollutants"].as_array()?.clone();
    if pollutants.is_empty() {
        return None;
    }
    let definition = scale(key);
    // Upstream ConvertUnits creates a copy only on successful conversion.
    // Otherwise the original pollutant also receives the computed sub-index.
    let mut unconverted = Vec::new();
    for (i, pollutant) in pollutants.iter_mut().enumerate() {
        let name = pollutant["pollutantType"].as_str().unwrap_or_default();
        let fields = &definition["pollutants"][name];
        let factor = num(&fields["stpConversionFactor"]).unwrap_or(-1.0);
        if !fields["units"]
            .as_str()
            .is_some_and(|unit| convert_pollutant(pollutant, unit, factor))
        {
            unconverted.push(i);
        }
    }
    let (index, category_index, mut main) = if definition["betas"].is_object()
        || definition["weights"].is_object()
    {
        let (index, main) = risk_index(&mut pollutants, key, definition["weights"].is_object())?;
        (index, index, main)
    } else {
        for pollutant in &mut pollutants {
            let fields =
                &definition["pollutants"][pollutant["pollutantType"].as_str().unwrap_or_default()];
            pollutant["index"] = json!(pollutant_index(pollutant, fields).unwrap_or(-1.0));
        }
        let (candidate, category, main) = primary(&pollutants, key)?;
        // A nonempty list can contain only unscored pollutants (e.g. CO
        // under EU_EAQI). Keep -1 for JSON and let both FlatBuffer encoders reject it.
        let mut index = if key == "UBA" {
            category
        } else {
            candidate.round() as i64
        };
        if (key == "EU_EAQI" || !allow_over_range)
            && let Some(max) = definition["weatherKitScale"]["maxIndex"].as_i64()
        {
            index = index.min(max);
        }
        (
            index,
            category,
            main.as_str().unwrap_or("NOT_AVAILABLE").to_owned(),
        )
    };
    if key.starts_with("WAQI_InstantCast_CN") && !force_primary && index <= 50 {
        main = "NOT_AVAILABLE".into();
    }
    let mut result = index_fields(key, index, category_index, main)?;
    for i in unconverted {
        source["pollutants"][i]["index"] = pollutants[i]["index"].clone();
    }
    result["pollutants"] = Value::Array(pollutants);
    result["metadata"] = json!({"providerName": "iRingo", "temporarilyUnavailable": false});
    Some(result)
}

fn scale_provider(value: &Value, algorithm: &str) -> String {
    let provider = value["metadata"]["providerName"]
        .as_str()
        .unwrap_or_default();
    let suffix = match provider {
        "和风天气" => "（国标，12年2月版）",
        "彩云天气" if value["scale"] == "EPA_NowCast" => "（美标，18年9月版）",
        "彩云天气" => "（国标，12年2月版）",
        "iRingo" => match algorithm {
            "EU_EAQI" => " (ETC HE Report 2024/17)",
            "WAQI_InstantCast_US" => " (WAQI InstantCast with EPA-454/B-24-002)",
            "WAQI_InstantCast_CN" => " (InstantCast with HJ 633—2012)",
            "WAQI_InstantCast_CN_25_DRAFT" => " (InstantCast with HJ 633 2025 DRAFT)",
            "CN_DEATH_AQHI" => " (China CDC Death Risk AQHI)",
            "CA_AQHI" => " (InstantCast with CA AQHI)",
            "HK_AQHI" => " (InstantCast with HK AQHI)",
            "CN_DEATH_HK_AQHI" => " (China CDC Death Risk + HK AQHI)",
            "AQHI_Multi_CN" => " (AQHI-Multi for CN)",
            "AQHI_Multi_CN_HK" => " (AQHI-Multi for CN+HK)",
            _ => " (FB001846)",
        },
        _ => "",
    };
    format!("{provider}{suffix}")
}

fn normalize_pollutant(pollutant: &str, amount: f64) -> Value {
    let amount = if pollutant == "CO" {
        conversion(amount, MG, UG, -1.0, -1.0).unwrap_or(-1.0)
    } else {
        amount
    };
    json!({"amount": amount, "pollutantType": pollutant, "units": UG})
}

fn qweather_history_index(
    row: &Value,
    settings: &crate::config::AirQuality,
) -> Result<Value, &'static str> {
    let algorithm = settings.calculate.algorithm.as_str();
    if algorithm == "None" {
        return Ok(json!({
            "categoryIndex": qweather_number(&row["level"], true),
            "metadata": {"providerName": "和风天气"}
        }));
    }
    let definition = scale(calculation_scale(algorithm));
    let unknown = || json!({"metadata":{"providerName":"iRingo"}});
    let mut pollutants = Vec::new();
    for (code, raw) in row.as_object().into_iter().flatten() {
        let Some(kind) = pollutant_name(code) else {
            continue;
        };
        if code == "pm2p5" {
            continue;
        }
        // CreatePollutantsV7 retains NaN. A range lookup then throws only for
        // pollutants scored by the selected scale. Risk models use arithmetic.
        let amount = match qweather_number(raw, false) {
            Some(amount) => amount,
            None if definition["weights"].is_object() => 0.0,
            None if definition["betas"].is_object() => {
                if !matches!(code.as_str(), "co" | "no" | "nox") {
                    return Ok(unknown());
                }
                0.0
            }
            None if definition["pollutants"][kind].is_null() => continue,
            None => return Err("invalid QWeather historical concentration"),
        };
        pollutants.push(normalize_pollutant(kind, amount));
    }
    // An empty hour still participates in comparison and can trigger a current fetch.
    Ok(calculate(
        &mut json!({"pollutants": pollutants}),
        algorithm,
        settings.calculate.allow_over_range,
        settings.current.index.force_cn_primary_pollutants,
    )
    .unwrap_or_else(unknown))
}

fn qweather_pollutants(rows: &[Value], code: Option<&Value>) -> Result<Vec<Value>, &'static str> {
    let mut pollutants = Vec::with_capacity(rows.len());
    for item in rows {
        let concentration = &item["concentration"];
        if concentration.is_null() {
            return Err("missing QWeather concentration");
        }
        let raw_unit = concentration["unit"].as_str().unwrap_or_default();
        if raw_unit == "ppmC" {
            continue;
        }
        let value = &concentration["value"];
        let (amount, unit) = match raw_unit {
            "mg/m3" | "ppm" => {
                // ConvertUnit calls toFixed on non-negative concentrations.
                let amount = if num(value).is_some_and(|n| n < 0.0) {
                    -1.0
                } else {
                    decimal_product(
                        value.as_f64().ok_or("invalid QWeather concentration")?,
                        1000.0,
                    )
                };
                (
                    Some(json!(amount)),
                    Some(if raw_unit == "ppm" { PPB } else { UG }),
                )
            }
            _ => {
                let unit = match raw_unit {
                    "μg/m3" => Some(UG),
                    "ppb" => Some(PPB),
                    _ => None,
                };
                (concentration.get("value").cloned(), unit)
            }
        };
        let name = match &item["code"] {
            Value::Null => Some("NOT_AVAILABLE"),
            Value::String(code)
                if matches!(code.as_str(), "other" | "na" | "undefined" | "null") =>
            {
                Some("NOT_AVAILABLE")
            }
            code => code.as_str().and_then(pollutant_name),
        };
        let mut pollutant = json!({});
        if let Some(name) = name {
            pollutant["pollutantType"] = json!(name);
        }
        if let Some(amount) = amount {
            pollutant["amount"] = amount;
        }
        if let Some(unit) = unit {
            pollutant["units"] = json!(unit);
        }
        let mut sub_index = None;
        if let Some(subs) = item.get("subIndexes") {
            for sub in subs.as_array().ok_or("invalid QWeather subIndexes")? {
                if sub.is_null() {
                    return Err("null QWeather subIndex");
                }
                if sub.get("code") == code {
                    sub_index = sub.get("aqi");
                    break;
                }
            }
        }
        if code.is_some() {
            pollutant["index"] = sub_index
                .filter(|n| !n.is_null())
                .cloned()
                .unwrap_or_else(|| json!(-1));
        }
        pollutants.push(pollutant);
    }
    Ok(pollutants)
}

impl Providers<'_> {
    async fn air_caiyun(
        &self,
        usa: bool,
        force_primary: bool,
    ) -> Result<Option<Value>, &'static str> {
        if !self.available("ColorfulClouds", "AirQuality") {
            return Ok(None);
        }
        let Some(source) = self.caiyun_realtime().await else {
            return Ok(None);
        };
        let data = &source["result"]["realtime"]["air_quality"];
        if data.is_null() || data["description"]["usa"] == "" {
            return Ok(None);
        }
        let metadata = self.caiyun_metadata(&source, &data["obs_time"])?;
        Ok(self.caiyun_measurements(data, usa, force_primary, metadata))
    }

    fn caiyun_measurements(
        &self,
        data: &Value,
        usa: bool,
        force_primary: bool,
        metadata: Value,
    ) -> Option<Value> {
        let pollutants: Vec<_> = data
            .as_object()?
            .iter()
            .filter_map(|(code, value)| {
                // An explicit null is a reported but unavailable concentration.
                let amount = if value.is_null() { -1.0 } else { num(value)? };
                let mut pollutant = normalize_pollutant(pollutant_name(code)?, amount);
                if !usa && let Some(index) = data[format!("{code}_iaqi_chn")].as_f64() {
                    pollutant["index"] = json!(index);
                }
                Some(pollutant)
            })
            .collect();
        let (source_scale, code) = if usa {
            ("EPA_NowCast", "usa")
        } else {
            ("HJ6332012", "chn")
        };
        let raw_index = &data["aqi"][code];
        let mut output = if raw_index.is_null() {
            if pollutants.is_empty() {
                return None;
            }
            json!({})
        } else {
            // The raw AQI is passed through. Only range comparisons coerce it.
            let rank = coerced_number(raw_index)
                .and_then(|index| category(source_scale, index))
                .unwrap_or(-1);
            let pollutant = if usa {
                "NOT_AVAILABLE"
            } else {
                primary(&pollutants, source_scale)
                    .filter(|(index, _, _)| force_primary || *index > 50.0)
                    .and_then(|(_, _, name)| name.as_str())
                    .unwrap_or("NOT_AVAILABLE")
            };
            let value = self.format.integer_field(raw_index.clone());
            index_fields(source_scale, value, rank, pollutant)?
        };
        output["metadata"] = metadata;
        output["pollutants"] = json!(pollutants);
        Some(output)
    }

    async fn air_qweather(&self, force_primary: bool) -> Result<Option<Value>, &'static str> {
        if !self.available("QWeather", "AirQuality") {
            return Ok(None);
        }
        let Some(source) = self.qweather_air().await else {
            return Ok(None);
        };
        // CurrentAirQuality returns unavailable metadata before findSupportedIndex.
        // Once pollutants are present, malformed rows abort the entire air product.
        let Some(rows) = source["pollutants"].as_array() else {
            return Ok(None);
        };
        let indexes = source["indexes"]
            .as_array()
            .ok_or("invalid QWeather indexes")?;
        let mut selected = None;
        for row in indexes {
            let key = match row["code"].as_str() {
                Some("cn-mee" | "cn-mee-1h") => "HJ6332012",
                Some("us-epa" | "us-epa-nc") => "EPA_NowCast",
                Some("eu-eea") => "EU_EAQI",
                _ if row.is_null() => return Err("null QWeather index"),
                _ => continue,
            };
            selected = Some((key, row));
            break;
        }
        let pollutants = qweather_pollutants(rows, selected.map(|(_, row)| &row["code"]))?;
        let mut output = if let Some((key, selected)) = selected {
            let index = selected.get("aqi").and_then(coerced_number);
            let level = qweather_number(&selected["level"], true)
                .map(|value| value as i64)
                .filter(|value| *value > 0)
                .or_else(|| index.and_then(|n| category(key, n)))
                .unwrap_or(-1);
            let main = selected["primaryPollutant"]["code"]
                .as_str()
                .and_then(pollutant_name)
                .map(|name| json!(name))
                .or_else(|| {
                    primary(&pollutants, key)
                        .filter(|(index, _, _)| force_primary || *index > 50.0)
                        .map(|(_, _, name)| name.clone())
                })
                .unwrap_or_else(|| json!("NOT_AVAILABLE"));
            index_fields(
                key,
                self.format.integer_field(number_or_nan(self.format, index)),
                level,
                main,
            )
        } else {
            index_fields("HJ6332012", -1, -1, "NOT_AVAILABLE")
        }
        .ok_or("missing QWeather scale")?;
        let attribution = format!(
            "https://www.qweather.com/air/a/{},{}?from=AppleWeatherService",
            self.location.latitude_text, self.location.longitude_text
        );
        output["metadata"] = json!({
            "longitude": self.location.longitude, "providerName": "和风天气",
            "providerLogo": self.logo("和风天气"), "reportedTime": null,
            "latitude": self.location.latitude, "expireTime": null,
            "attributionUrl": attribution, "temporarilyUnavailable": false,
            "readTime": null, "sourceType": "MODELED",
        });
        qweather_air_times(&mut output["metadata"], super::now().timestamp_millis());
        output["pollutants"] = json!(pollutants);
        Ok(Some(output))
    }

    async fn air_waqi(&self) -> Option<Value> {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/json"),
        );
        let token = self
            .settings
            .api
            .waqi
            .token
            .as_deref()
            .filter(|token| !token.is_empty());
        let source;
        let station;
        let item = if let Some(token) = token {
            let mut url = Url::parse("https://api2.waqi.info").unwrap();
            url.set_path(&format!(
                "/feed/geo:{};{}/",
                self.location.latitude_text, self.location.longitude_text
            ));
            url.set_query(Some(&format!("token={token}")));
            source = self.json(Target::Waqi("WAQI.AQI2"), url, headers).await?;
            if source["status"] != "ok" {
                return None;
            }
            &source["data"]
        } else {
            let mut url = Url::parse("https://api.waqi.info/mapq/nearest").unwrap();
            url.set_query(Some(&format!(
                "n=1&geo=1/{}/{}",
                self.location.latitude_text, self.location.longitude_text
            )));
            station = self
                .json(Target::Waqi("WAQI.Nearest"), url, headers.clone())
                .await?;
            let id = num(&station["d"][0]["x"])? as i64;
            let url = Url::parse(&format!("https://api.waqi.info/api/token/{id}")).ok()?;
            let token = self
                .json(Target::Waqi("WAQI.Token"), url, headers.clone())
                .await?;
            let token = token["rxs"]["obs"][0]["msg"]["token"].as_str()?;
            let form = format!("token={token}&id={id}");
            let url = Url::parse(&format!("https://api.waqi.info/api/feed/@{id}/aqi.json")).ok()?;
            headers.insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("text/plain;charset=UTF-8"),
            );
            super::super::upstream::ip_headers(&mut headers, self.ip);
            let mut payload = self
                .upstream
                .send(
                    Target::Waqi("WAQI.AQI"),
                    Method::POST,
                    url,
                    headers,
                    form.into(),
                )
                .await
                .ok()?;
            payload.decode_text();
            source = serde_json::from_slice(&payload.body).ok()?;
            &source["rxs"]["obs"][0]["msg"]
        };
        let index = num(&item["aqi"])?.trunc();
        let scale = "WAQI_InstantCast_US";
        let category = category(scale, index).unwrap_or(-1);
        let mut output = index_fields(
            scale,
            index as i64,
            category,
            item["dominentpol"]
                .as_str()
                .and_then(|name| pollutant_name(&name.to_ascii_lowercase()))
                .unwrap_or("NOT_AVAILABLE"),
        )?;
        let station = item["city"]["name"].as_str().unwrap_or_default();
        let mut metadata = self.metadata(
            &format!("World Air Quality Index Project\n监测站：{station}"),
            item["city"]["url"].as_str().unwrap_or("https://waqi.info/"),
            timestamp(&item["time"]["v"]),
            "STATION",
            3600,
        );
        if let (Some(lat), Some(lon)) = (num(&item["city"]["geo"][0]), num(&item["city"]["geo"][1]))
            && (-90.0..=90.0).contains(&lat)
            && (-180.0..=180.0).contains(&lon)
        {
            metadata["latitude"] = json!(lat);
            metadata["longitude"] = json!(lon);
        }
        metadata["language"] = json!(format!(
            "{}-{}",
            self.location.language, self.location.country
        ));
        output["metadata"] = metadata;
        Some(output)
    }

    async fn comparison(
        &self,
        today: &Value,
        current_provider: &str,
    ) -> Option<Result<(String, String), &'static str>> {
        let setting = &self.settings.air_quality;
        let yesterday_provider = setting.comparison.yesterday.index_provider.as_str();
        let current_scale = today["scale"].as_str().unwrap_or_default();
        let algorithm = setting.calculate.algorithm.as_str();
        let china = matches!(current_provider, "QWeather" | "ColorfulCloudsCN")
            || (current_provider == "Calculate" && algorithm == "WAQI_InstantCast_CN")
            || (current_provider == "WeatherKit" && scale_matches(current_scale, "HJ6332012"));
        let usa = matches!(current_provider, "WAQI" | "ColorfulCloudsUS");
        let current_rank = comparison_rank(&today["categoryIndex"]);
        let today_rank;
        let yesterday_rank;
        let source;
        match yesterday_provider {
            "QWeather" | "Calculate" => {
                let grid = match self.upstream.locations.load(self.upstream).await {
                    Some(grid) => grid,
                    None => return Some(Err("unavailable QWeather location grid")),
                };
                if !self.available("QWeather", "AirQuality") {
                    return None;
                }
                let id = grid.station(self.location.latitude, self.location.longitude)?;
                let yesterday = (super::now() - Duration::days(1))
                    .format("%Y%m%d")
                    .to_string();
                let history = self
                    .qweather(
                        "/v7/historical/air",
                        &[("location", id), ("date", &yesterday)],
                    )
                    .await?;
                let hours = &history["airHourly"];
                if !truthy(hours) {
                    return None;
                }
                // qweatherComparison invokes pollutantsToAirQuality even
                // when IndexProvider=QWeather did not supply that callback.
                if yesterday_provider == "QWeather" {
                    return Some(Err("missing QWeather history conversion callback"));
                }
                let hour = super::now().hour() as usize;
                let historical = match hours {
                    Value::Array(rows) => rows.get(hour),
                    Value::Object(rows) => rows.get(&hour.to_string()),
                    // A JS string has indexed characters but no pollutant fields.
                    Value::String(text) if text.encode_utf16().nth(hour).is_some() => Some(hours),
                    _ => None,
                };
                let Some(historical) = historical.filter(|row| !row.is_null()) else {
                    return Some(Err("missing QWeather historical hour"));
                };
                let computed = match qweather_history_index(historical, setting) {
                    Ok(index) => index,
                    Err(reason) => return Some(Err(reason)),
                };
                today_rank = if let Some(rank) = current_rank {
                    rank
                } else {
                    let current = match self.air_qweather(true).await {
                        Ok(value) => value?,
                        Err(reason) => return Some(Err(reason)),
                    };
                    num(&current["categoryIndex"]).unwrap_or(-1.0)
                };
                yesterday_rank = num(&computed["categoryIndex"]).unwrap_or(-1.0);
                source = format!(
                    "污染物：和风天气，指数：{}",
                    scale_provider(&computed, algorithm)
                );
            }
            _ => {
                let yesterday_usa = yesterday_provider != "ColorfulCloudsCN";
                yesterday_rank =
                    match caiyun_history_rank(self.caiyun_yesterday().await?, yesterday_usa) {
                        Ok(rank) => rank? as f64,
                        Err(reason) => return Some(Err(reason)),
                    };
                let same_scale = if yesterday_usa { usa } else { china };
                today_rank = if let Some(rank) = current_rank.filter(|_| same_scale) {
                    rank
                } else {
                    let current = match self
                        .air_caiyun(
                            yesterday_usa,
                            setting.current.index.force_cn_primary_pollutants,
                        )
                        .await
                    {
                        Ok(value) => value?,
                        Err(reason) => return Some(Err(reason)),
                    };
                    num(&current["categoryIndex"]).unwrap_or(-1.0)
                };
                source = if yesterday_usa {
                    "指数：彩云天气（美标，18年9月版）".into()
                } else {
                    "指数：彩云天气（国标，12年2月版）".into()
                };
            }
        }
        let trend = if today_rank <= 0.0 || yesterday_rank <= 0.0 {
            "UNKNOWN"
        } else if today_rank == yesterday_rank {
            "SAME"
        } else if today_rank > yesterday_rank {
            "WORSE"
        } else {
            "BETTER"
        };
        Some(Ok((trend.into(), source)))
    }

    pub async fn replace_air(
        &self,
        original: Option<Value>,
    ) -> Result<Option<Value>, &'static str> {
        let setting = &self.settings.air_quality;
        let mut air = original.unwrap_or(Value::Null);
        // Response.mjs spreads the original first, then the selected index product.
        let original_len = air.as_object().map_or(0, |fields| fields.len());
        let old_scale = air["scale"].as_str().unwrap_or_default();
        let replace_index = setting
            .current
            .index
            .replace
            .iter()
            .any(|candidate| scale_matches(old_scale, candidate));
        let old_provider = air["metadata"]["providerName"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let mut names = Vec::new();
        if !old_provider.is_empty() && air["metadata"]["temporarilyUnavailable"] != true {
            names.push(old_provider.clone());
        }
        if matches!(old_provider.as_str(), "和风天气" | "QWeather")
            && let Some(pollutants) = air["pollutants"].as_array_mut()
        {
            for pollutant in pollutants {
                if pollutant["pollutantType"] == "CO"
                    && matches!(pollutant["units"].as_str(), Some(MG | UG))
                    && let Some(value) = num(&pollutant["amount"])
                {
                    pollutant["units"] = json!(UG);
                    pollutant["amount"] = json!(value * 1000.0);
                }
            }
        }
        let (pollutants, pollutant_provider) =
            if air["pollutants"].as_array().is_none_or(Vec::is_empty) {
                let provider = diagnostics::provider(&setting.current.pollutants.provider);
                event(Level::Debug, format_args!("pollutants provider={provider}"));
                match setting.current.pollutants.provider.as_str() {
                    "QWeather" => (self.air_qweather(true).await?, Some("和风天气")),
                    _ => (self.air_caiyun(true, true).await?, Some("彩云天气")),
                }
            } else {
                (None, None)
            };
        if let Some(source) = &pollutants {
            event(
                Level::Debug,
                format_args!(
                    "pollutants count={}",
                    source["pollutants"].as_array().map_or(0, Vec::len)
                ),
            );
            let provider = source["metadata"]["providerName"]
                .as_str()
                .unwrap_or_default();
            names.push(format!("污染物：{provider}"));
            if air["metadata"].is_null() {
                air["metadata"] = source["metadata"].clone();
            }
            air["pollutants"] = source["pollutants"].clone();
        }
        let request_index = pollutants.is_some() || replace_index;
        let mut calculated = None;
        let mut unavailable_index_provider = None;
        if request_index {
            let provider = &setting.current.index.provider;
            let provider_label = diagnostics::provider(provider);
            event(
                Level::Debug,
                format_args!("air_index provider={provider_label}"),
            );
            let force = setting.current.index.force_cn_primary_pollutants;
            if diagnostics::enabled(Level::Debug) && provider_label == "Calculate" {
                let algorithm = TABLE["Scales"]
                    .as_object()
                    .and_then(|scales| scales.get_key_value(&setting.calculate.algorithm))
                    .map(|(name, _)| name.as_str())
                    .unwrap_or(if setting.calculate.algorithm == "None" {
                        "None"
                    } else {
                        "UBA-fallback"
                    });
                event(
                    Level::Debug,
                    format_args!(
                        "air_index algorithm={algorithm:?} allow_over_range={} force_cn_primary_pollutants={force}",
                        setting.calculate.allow_over_range
                    ),
                );
            }
            let index = match provider.as_str() {
                "QWeather" => self.air_qweather(force).await?,
                "ColorfulCloudsUS" => self.air_caiyun(true, force).await?,
                "ColorfulCloudsCN" => self.air_caiyun(false, force).await?,
                "WAQI" => self.air_waqi().await,
                _ if setting.calculate.algorithm == "None" => {
                    Some(pollutants.clone().unwrap_or_else(|| air.clone()))
                }
                _ => calculate(
                    &mut air,
                    &setting.calculate.algorithm,
                    setting.calculate.allow_over_range,
                    force,
                ),
            };
            if let Some(index) = index
                && index["metadata"].is_object()
                && index["metadata"]["temporarilyUnavailable"] != true
            {
                event(
                    Level::Debug,
                    format_args!(
                        "air_index value={} category_index={}",
                        index["index"]
                            .as_number()
                            .map_or(&Value::Null, |_| &index["index"]),
                        index["categoryIndex"]
                            .as_number()
                            .map_or(&Value::Null, |_| &index["categoryIndex"])
                    ),
                );
                names.push(format!(
                    "指数：{}",
                    scale_provider(&index, &setting.calculate.algorithm)
                ));
                for key in [
                    "index",
                    "categoryIndex",
                    "scale",
                    "isSignificant",
                    "primaryPollutant",
                ] {
                    if key == "primaryPollutant" && index.get(key).is_some_and(Value::is_null) {
                        // An unrecognized winning sub-index overrides the old type with undefined.
                        if let Some(fields) = air.as_object_mut() {
                            fields.shift_remove(key);
                        }
                    } else if let Some(value) = index.get(key) {
                        air[key] = value.clone();
                    }
                }
                calculated = Some(index);
            } else {
                // Both CurrentAirQuality adapters return named, unavailable metadata.
                unavailable_index_provider = match provider.as_str() {
                    "QWeather" => Some("和风天气"),
                    "ColorfulCloudsUS" | "ColorfulCloudsCN" => Some("彩云天气"),
                    _ => None,
                };
                event(
                    Level::Warn,
                    format_args!("air_index provider={provider_label} reason=no-usable-index"),
                );
            }
        }

        let recompare = request_index && setting.comparison.replace_when_current_change;
        if recompare && air["previousDayComparison"] != "UNKNOWN" {
            air["previousDayComparison"] = json!("UNKNOWN");
        }
        // InjectComparison receives the index stage result before the Apple merge.
        let (today, current_provider) = if request_index {
            (
                calculated.as_ref().unwrap_or(&Value::Null),
                setting.current.index.provider.as_str(),
            )
        } else if pollutant_provider.is_some() {
            (&Value::Null, "WeatherKit")
        } else {
            (&air, "WeatherKit")
        };
        let mut comparison_provider = None;
        if (air["previousDayComparison"].is_null() || air["previousDayComparison"] == "UNKNOWN")
            && let Some(result) = self.comparison(today, current_provider).await
        {
            let (comparison, source) = result?;
            air["previousDayComparison"] = json!(comparison);
            names.push(format!("对比昨日：\n{source}"));
            comparison_provider = Some(source);
        }
        let units = &setting.current.pollutants.units;
        if units
            .replace
            .iter()
            .any(|candidate| scale_matches(air["scale"].as_str().unwrap_or_default(), candidate))
        {
            if matches!(units.mode.as_str(), "" | "Scale")
                && setting.current.index.provider == "Calculate"
                && let Some(computed) = &calculated
            {
                air["pollutants"] = computed["pollutants"].clone();
            } else {
                // getScale reads the absent CN_AQHI before matching any scale.
                return Err("unavailable pollutant unit scale");
            }
        }
        // An unavailable pollutant source still supplies a logo, but without Apple
        // metadata its temporarilyUnavailable flag prevents the entire write.
        if pollutant_provider.is_some() && pollutants.is_none() && air["metadata"].is_null() {
            return Ok(None);
        }
        let logo = [
            Some(old_provider.as_str()),
            pollutant_provider,
            calculated
                .as_ref()
                .and_then(|v| v["metadata"]["providerName"].as_str()),
            unavailable_index_provider,
            comparison_provider.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find(|name| !name.is_empty())
        .and_then(|name| self.logo(name));
        // The caller compares the fully assembled product with the Apple original.
        if air["pollutants"].is_null() {
            air["pollutants"] = json!([]);
        }
        if air["previousDayComparison"].is_null() {
            air["previousDayComparison"] = json!("UNKNOWN");
        }
        merge(
            &mut air["metadata"],
            json!({"providerName": names.join("\n")}),
        );
        if let Some(url) = logo {
            air["metadata"]["providerLogo"] = json!(url);
        }
        if self.format == super::Format::Json
            && let Some(index) = calculated
        {
            order_air_fields(
                &mut air,
                original_len,
                &index,
                &setting.current.index.provider,
            );
        }
        Ok(Some(air))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qweather_history_distinguishes_missing_unscored_and_invalid_concentrations() {
        let defaults: crate::config::Settings =
            serde_json::from_str(include_str!("../../vendor/weatherkit/defaults.json")).unwrap();
        let mut settings = defaults.air_quality;
        settings.calculate.algorithm = "EU_EAQI".into();
        for row in [
            json!({"pm25":null}),
            json!({"pm25":"N/A"}),
            json!({"pm25":44,"pm10":null}),
        ] {
            assert!(qweather_history_index(&row, &settings).is_err());
        }
        for row in [json!({}), json!({"co":null}), json!({"pm2p5":null})] {
            assert!(qweather_history_index(&row, &settings).is_ok());
        }
        let numeric = qweather_history_index(&json!({"pm25":45.2}), &settings).unwrap();
        assert!(numeric["categoryIndex"].as_i64().unwrap() > 0);
        assert_eq!(
            qweather_history_index(&json!({"pm25":"45.2 ppm"}), &settings).unwrap(),
            numeric
        );
        settings.calculate.algorithm = "WAQI_InstantCast_CN".into();
        assert!(qweather_history_index(&json!({"co":null}), &settings).is_err());
    }

    #[test]
    fn primary_pollutant_requires_a_numeric_sub_index() {
        let rows = [
            json!({"pollutantType":"PM2_5", "index":"150"}),
            json!({"pollutantType":"NO2", "index":60}),
        ];
        assert_eq!(primary(&rows, "HJ6332012").unwrap().2, "NO2");
        assert!(primary(&rows[..1], "HJ6332012").is_none());
    }

    #[test]
    fn caiyun_history_checks_status_before_aqi_and_location() {
        for hourly in [json!({}), json!({"status":"error"}), json!({"status":null})] {
            let source = json!({"location":null,"result":{"hourly":hourly}});
            assert_eq!(caiyun_history_rank(&source, true), Ok(None));
        }
        for air in [
            json!(null),
            json!({"aqi":[]}),
            json!({"aqi":[{}]}),
            json!({"aqi":[{"value":null}]}),
        ] {
            let source = json!({"result":{"hourly":{"status":"ok","air_quality":air}}});
            assert!(caiyun_history_rank(&source, true).is_err());
        }
    }

    #[test]
    fn caiyun_history_distinguishes_absent_and_null_scale_indexes() {
        let rank = |value: Value, usa| {
            let air = json!({"aqi":[{"value":value}]});
            let source = json!({"result":{"hourly":{"status":"ok","air_quality":air}}});
            caiyun_history_rank(&source, usa)
        };
        assert_eq!(rank(json!({"chn":60}), true), Ok(Some(-1)));
        assert_eq!(rank(json!({"usa":-1}), true), Ok(Some(-1)));
        assert_eq!(rank(json!({"usa":null}), true), Ok(Some(1)));
        assert_eq!(rank(json!({"usa":35,"chn":"60"}), false), Ok(Some(2)));
    }

    #[test]
    fn comparison_checks_truthiness_before_converting_the_rank() {
        for value in [json!(null), json!(false), json!(0), json!(-0.0), json!("")] {
            assert_eq!(comparison_rank(&value), None);
        }
        for value in [json!("0"), json!(" "), json!("bad"), json!(-1)] {
            assert!(comparison_rank(&value).is_some_and(|rank| rank <= 0.0));
        }
        assert_eq!(comparison_rank(&json!("2")), Some(2.0));
        assert_eq!(comparison_rank(&json!(true)), Some(1.0));
    }

    #[test]
    fn qweather_air_backfill_requires_whole_seconds_in_flatbuffers() {
        for (version, fixture) in [
            (
                2,
                &include_bytes!("../../tests/fixtures/wk2-weather.synthetic.bin")[..],
            ),
            (
                3,
                &include_bytes!("../../tests/fixtures/wk3-weather.synthetic.bin")[..],
            ),
        ] {
            let buffer = crate::flat::WeatherBuffer::new(fixture, version).unwrap();
            let mut updates = json!({"airQuality": {"index": 45, "metadata": {}}});
            qweather_air_times(&mut updates["airQuality"]["metadata"], 1784160000123);
            assert_eq!(
                updates["airQuality"]["metadata"]["readTime"],
                1784160000.123
            );
            assert!(buffer.overlay(updates.as_object().unwrap()).is_none());
            qweather_air_times(&mut updates["airQuality"]["metadata"], 1784160000000);
            let bytes = buffer.overlay(updates.as_object().unwrap()).unwrap();
            let updated = crate::flat::WeatherBuffer::new(&bytes, version).unwrap();
            let air = updated.get("airQuality").unwrap().unwrap();
            assert_eq!(air["index"], 45);
            assert_eq!(air["metadata"]["expireTime"], 1784163600);
        }
    }

    #[test]
    fn calculated_sub_indexes_match_upstream_decimal_operations() {
        for (kind, amount, expected) in [
            ("NO2", 20.0, 15.785714285714288),
            ("OZONE", 98.0948245849405, 18.56034413498628),
        ] {
            let pollutant = json!({"amount": amount, "units": UG});
            let definition = &scale("EU_EAQI")["pollutants"][kind];
            assert_eq!(pollutant_index(&pollutant, definition), Some(expected));
        }
    }

    #[test]
    fn converts_concentrations_and_resolves_scale_aliases() {
        assert_eq!(conversion(0.7, MG, UG, -1.0, -1.0), Some(700.0));
        assert_eq!(conversion(1.0, PPM, PPB, 1.3, 1.3), Some(1000.0));
        assert_eq!(conversion(4.0, PPB, PPB, 1.5, 2.0), Some(3.0));
        assert!(scale_matches("HJ6332012.4", "HJ6332012"));
        assert!(!scale_matches("HJ6332012.other", "HJ6332012"));
        let sample = json!({"pollutants": [
            {"pollutantType": "PM2_5", "amount": 20, "units": UG},
            {"pollutantType": "OZONE", "amount": 50, "units": UG},
            {"pollutantType": "NO2", "amount": 12, "units": UG}
        ]});
        for key in [
            "EU_EAQI",
            "WAQI_InstantCast_CN",
            "WAQI_InstantCast_US",
            "UBA",
            "HK_AQHI",
            "AQHI_Multi_CN",
        ] {
            let result = calculate(&mut sample.clone(), key, false, true).unwrap();
            assert_eq!(result["scale"].as_str(), scale_name(key).as_deref());
            assert!(result["index"].as_i64().unwrap() >= 0);
        }
    }
}
