// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted air quality calculations for Rust from NSRingo/WeatherKit's
// src/class/AirQuality.mjs (Virgil Clyne & Wordless Echo) and SimplePrecisionMath.mjs.
// Upstream credits Claude for precision math and Horatio (PR #107) for the rounding and CO fixes.

use super::{Format, Providers, Target, merge, num, timestamp};
use crate::diagnostics::{self, Level, event};
use chrono::{Duration, Local, Timelike};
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

fn scale(key: &str) -> &'static Value {
    &TABLE["Scales"][key]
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
    match code.to_ascii_lowercase().as_str() {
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

fn index_fields(key: &str, index: impl Into<Value>, category: i64, primary: &str) -> Option<Value> {
    let significant = scale(key)["categories"]["significantIndex"].as_i64()?;
    Some(
        json!({"index": index.into(), "categoryIndex": category, "primaryPollutant": primary,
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

fn primary<'a>(pollutants: &'a [Value], key: &str) -> Option<(f64, i64, &'a str)> {
    let mut winner: Option<(f64, i64, &str)> = None;
    for pollutant in pollutants {
        let Some(index) = num(&pollutant["index"]) else {
            continue;
        };
        let category = category(key, index).unwrap_or(-1);
        if winner.is_none_or(|(old, rank, _)| category > rank || category == rank && index > old) {
            winner = Some((
                index,
                category,
                pollutant["pollutantType"]
                    .as_str()
                    .unwrap_or("NOT_AVAILABLE"),
            ));
        }
    }
    winner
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
    let key = if scale(configured).is_null() {
        "UBA"
    } else {
        configured
    };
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
        // under EU_EAQI). Keep -1 for WK2/JSON and let WK3 reject it.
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
        (index, category, main.to_owned())
    };
    if key.starts_with("WAQI_InstantCast_CN") && !force_primary && index <= 50 {
        main = "NOT_AVAILABLE".into();
    }
    let mut result = index_fields(key, index, category_index, &main)?;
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

fn normalize_pollutant(code: &str, amount: f64, unit: &str) -> Option<Value> {
    let pollutant = pollutant_name(code)?;
    let (amount, unit) = if pollutant == "CO" && unit == MG {
        (conversion(amount, MG, UG, -1.0, -1.0).unwrap_or(-1.0), UG)
    } else {
        (amount, unit)
    };
    Some(json!({"pollutantType": pollutant, "amount": amount, "units": unit}))
}

impl Providers<'_> {
    async fn air_caiyun(&self, usa: bool, force_primary: bool) -> Option<Value> {
        if !self.available("ColorfulClouds", "AirQuality") {
            return None;
        }
        let source = self.caiyun_realtime().await?;
        let data = &source["result"]["realtime"]["air_quality"];
        if data["description"]["usa"] == "" {
            return None;
        }
        let pollutants: Vec<_> = data
            .as_object()?
            .iter()
            .filter_map(|(code, value)| {
                // An explicit null is a reported but unavailable concentration.
                let amount = if value.is_null() { -1.0 } else { num(value)? };
                let mut pollutant =
                    normalize_pollutant(code, amount, if code == "co" { MG } else { UG })?;
                if !usa && let Some(index) = num(&data[format!("{code}_iaqi_chn")]) {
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
            let index = num(raw_index)?;
            let rank = category(source_scale, index).unwrap_or(-1);
            let pollutant = if usa {
                "NOT_AVAILABLE"
            } else {
                primary(&pollutants, source_scale)
                    .filter(|(index, _, _)| force_primary || *index > 50.0)
                    .map_or("NOT_AVAILABLE", |(_, _, name)| name)
            };
            let value = self.format.integer_field(raw_index.clone());
            index_fields(source_scale, value, rank, pollutant)?
        };
        let observed = &data["obs_time"];
        let mut metadata = self.caiyun_metadata(&source, None, 3600);
        if !observed.is_null() {
            metadata["reportedTime"] = self.format.integer_field(observed.clone());
        }
        output["metadata"] = metadata;
        output["pollutants"] = json!(pollutants);
        Some(output)
    }

    async fn air_qweather(&self, force_primary: bool) -> Option<Value> {
        if !self.available("QWeather", "AirQuality") {
            return None;
        }
        let source = self.qweather_air().await?;
        let selected = source["indexes"].as_array()?.iter().find_map(|row| {
            let key = match row["code"].as_str()? {
                "cn-mee" | "cn-mee-1h" => "HJ6332012",
                "us-epa" | "us-epa-nc" => "EPA_NowCast",
                "eu-eea" => "EU_EAQI",
                _ => return None,
            };
            Some((key, row))
        });
        let pollutants: Vec<_> = source["pollutants"]
            .as_array()?
            .iter()
            .filter_map(|item| {
                let concentration = &item["concentration"];
                let raw_unit = concentration["unit"].as_str().unwrap_or_default();
                if raw_unit == "ppmC" {
                    return None;
                }
                let amount = concentration["value"].clone();
                let (amount, unit) = match raw_unit {
                    "mg/m3" => (json!(num(&amount)? * 1000.0), Some(UG)),
                    "ppm" => (json!(num(&amount)? * 1000.0), Some(PPB)),
                    "μg/m3" => (amount, Some(UG)),
                    "ppb" => (amount, Some(PPB)),
                    _ => (amount, None),
                };
                let name = match item["code"].as_str() {
                    None | Some("other" | "na") => Some("NOT_AVAILABLE"),
                    Some(code) => pollutant_name(code),
                };
                let mut pollutant = json!({"amount": amount});
                if let Some(name) = name {
                    pollutant["pollutantType"] = json!(name);
                }
                if let Some(unit) = unit {
                    pollutant["units"] = json!(unit);
                }
                if let Some((_, selected)) = selected {
                    pollutant["index"] = item["subIndexes"]
                        .as_array()
                        .and_then(|indexes| {
                            indexes
                                .iter()
                                .find(|index| index["code"] == selected["code"])
                        })
                        .and_then(|index| index.get("aqi"))
                        .filter(|index| !index.is_null())
                        .cloned()
                        .unwrap_or_else(|| json!(-1));
                }
                Some(pollutant)
            })
            .collect();
        let mut output = if let Some((key, selected)) = selected {
            let index = num(&selected["aqi"])?;
            let level = num(&selected["level"])
                .map(|value| value as i64)
                .filter(|value| *value > 0)
                .or_else(|| category(key, index))
                .unwrap_or(-1);
            let main = selected["primaryPollutant"]["code"]
                .as_str()
                .and_then(pollutant_name)
                .or_else(|| {
                    let (index, _, main) = primary(&pollutants, key)?;
                    (force_primary || index > 50.0).then_some(main)
                })
                .unwrap_or("NOT_AVAILABLE");
            index_fields(key, self.format.integer_field(json!(index)), level, main)?
        } else {
            index_fields("HJ6332012", -1, -1, "NOT_AVAILABLE")?
        };
        let attribution = format!(
            "https://www.qweather.com/air/a/{},{}?from=AppleWeatherService",
            self.location.latitude_text, self.location.longitude_text
        );
        output["metadata"] = self.metadata("和风天气", &attribution, None, "MODELED", 3600);
        output["pollutants"] = json!(pollutants);
        Some(output)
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
            url.query_pairs_mut().append_pair("token", token);
            source = self.json(Target::Waqi("WAQI.AQI2"), url, headers).await?;
            if source["status"] != "ok" {
                return None;
            }
            &source["data"]
        } else {
            let mut url = Url::parse("https://api.waqi.info/mapq/nearest").unwrap();
            url.query_pairs_mut().append_pair("n", "1").append_pair(
                "geo",
                &format!(
                    "1/{}/{}",
                    self.location.latitude_text, self.location.longitude_text
                ),
            );
            station = self
                .json(Target::Waqi("WAQI.Nearest"), url, headers.clone())
                .await?;
            let id = num(&station["d"][0]["x"])? as i64;
            let url = Url::parse(&format!("https://api.waqi.info/api/token/{id}")).ok()?;
            let token = self
                .json(Target::Waqi("WAQI.Token"), url, headers.clone())
                .await?;
            let token = token["rxs"]["obs"][0]["msg"]["token"].as_str()?;
            let form: String = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("token", token)
                .append_pair("id", &id.to_string())
                .finish();
            let url = Url::parse(&format!("https://api.waqi.info/api/feed/@{id}/aqi.json")).ok()?;
            headers.insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("text/plain;charset=UTF-8"),
            );
            super::super::upstream::ip_headers(&mut headers, self.ip);
            let payload = self
                .upstream
                .send(
                    Target::Waqi("WAQI.AQI"),
                    Method::POST,
                    url,
                    headers,
                    form.into(),
                    None,
                )
                .await
                .ok()?;
            if !payload.status.is_success() {
                return None;
            }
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
                .and_then(pollutant_name)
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
        let today_rank;
        let yesterday_rank;
        let source;
        match yesterday_provider {
            "QWeather" | "Calculate" => {
                if !self.available("QWeather", "AirQuality") || self.location.country == "TW" {
                    return None;
                }
                let id = super::grid::station(self.location.latitude, self.location.longitude)?;
                let yesterday = (Local::now() - Duration::days(1))
                    .format("%Y%m%d")
                    .to_string();
                let history = self
                    .qweather(
                        "/v7/historical/air",
                        &[("location", id), ("date", &yesterday)],
                    )
                    .await?;
                let hours = history["airHourly"].as_array()?;
                // v4.0.0 qweatherComparison invokes pollutantsToAirQuality even
                // when IndexProvider=QWeather did not supply that callback.
                if yesterday_provider == "QWeather" {
                    return Some(Err("missing QWeather history conversion callback"));
                }
                let Some(historical) = hours
                    .get(Local::now().hour() as usize)
                    .and_then(Value::as_object)
                else {
                    return Some(Err("missing QWeather historical hour"));
                };
                let pollutants: Vec<_> = historical
                    .iter()
                    .filter(|(name, _)| {
                        matches!(
                            name.as_str(),
                            "co" | "no" | "no2" | "so2" | "o3" | "nox" | "pm25" | "pm10"
                        )
                    })
                    .filter_map(|(name, amount)| {
                        normalize_pollutant(name, num(amount)?, if name == "co" { MG } else { UG })
                    })
                    .collect();
                let computed = calculate(
                    &mut json!({"pollutants": pollutants}),
                    algorithm,
                    setting.calculate.allow_over_range,
                    setting.current.index.force_cn_primary_pollutants,
                )?;
                today_rank = num(&today["categoryIndex"])?;
                yesterday_rank = num(&computed["categoryIndex"])?;
                source = format!(
                    "污染物：和风天气，指数：{}",
                    scale_provider(&computed, algorithm)
                );
            }
            _ => {
                let yesterday_usa = yesterday_provider != "ColorfulCloudsCN";
                let (key, code) = if yesterday_usa {
                    ("EPA_NowCast", "usa")
                } else {
                    ("HJ6332012", "chn")
                };
                let source_data = self.caiyun_yesterday().await?;
                let index =
                    num(&source_data["result"]["hourly"]["air_quality"]["aqi"][0]["value"][code])?;
                yesterday_rank = category(key, index)? as f64;
                today_rank = if (yesterday_usa && usa) || (!yesterday_usa && china) {
                    num(&today["categoryIndex"])?
                } else {
                    num(&self
                        .air_caiyun(
                            yesterday_usa,
                            setting.current.index.force_cn_primary_pollutants,
                        )
                        .await?["categoryIndex"])?
                };
                source = if yesterday_usa {
                    "指数：彩云天气（美标，18年9月版）".into()
                } else {
                    "指数：彩云天气（国标，12年2月版）".into()
                };
            }
        }
        if today_rank <= 0.0 || yesterday_rank <= 0.0 {
            return None;
        }
        let trend = if today_rank == yesterday_rank {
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
        let mut changed = false;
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
                    changed = true;
                }
            }
        }
        let pollutants = if air["pollutants"].as_array().is_none_or(Vec::is_empty) {
            let provider = diagnostics::provider(&setting.current.pollutants.provider);
            event(Level::Debug, format_args!("pollutants provider={provider}"));
            match setting.current.pollutants.provider.as_str() {
                "QWeather" => self.air_qweather(true).await,
                _ => self.air_caiyun(true, true).await,
            }
        } else {
            None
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
            changed = true;
        }
        let request_index = pollutants.is_some() || replace_index;
        let mut calculated = None;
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
                "QWeather" => self.air_qweather(force).await,
                "ColorfulCloudsUS" => self.air_caiyun(true, force).await,
                "ColorfulCloudsCN" => self.air_caiyun(false, force).await,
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
                    if let Some(value) = index.get(key) {
                        air[key] = value.clone();
                    }
                }
                calculated = Some(index);
                changed = true;
            } else {
                event(
                    Level::Warn,
                    format_args!("air_index provider={provider_label} reason=no-usable-index"),
                );
            }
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
                // v4.0.0 getScale reads the absent CN_AQHI before matching any
                // scale. WK2 fails the request, while WK3 isolates this product.
                event(
                    Level::Warn,
                    format_args!("pollutants reason=scale-unavailable scale=CN_AQHI"),
                );
                return if self.format == Format::Wk2 {
                    Err("unavailable pollutant unit scale")
                } else {
                    Ok(None)
                };
            }
        }
        let recompare = request_index && setting.comparison.replace_when_current_change;
        if recompare && air["previousDayComparison"] != "UNKNOWN" {
            air["previousDayComparison"] = json!("UNKNOWN");
            changed = true;
        }
        let current_provider = if request_index {
            setting.current.index.provider.as_str()
        } else {
            "WeatherKit"
        };
        if matches!(
            air["previousDayComparison"].as_str(),
            None | Some("UNKNOWN")
        ) && let Some(result) = self.comparison(&air, current_provider).await
        {
            let (comparison, source) = match result {
                Ok(value) => value,
                Err(reason) if self.format == Format::Wk2 => return Err(reason),
                Err(_) => return Ok(None),
            };
            air["previousDayComparison"] = json!(comparison);
            names.push(format!("对比昨日：\n{source}"));
            changed = true;
        }
        if !changed {
            return Ok(None);
        }
        if air["previousDayComparison"].is_null() {
            air["previousDayComparison"] = json!("UNKNOWN");
        }
        let first = air["metadata"]["providerName"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if !names.is_empty() {
            merge(
                &mut air["metadata"],
                json!({"providerName": names.join("\n")}),
            );
        }
        if let Some(url) = self.logo(&first, Format::Wk2) {
            air["metadata"]["providerLogo"] = json!(url);
        }
        Ok(Some(air))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
