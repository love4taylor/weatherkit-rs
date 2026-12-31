// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted forecast conversion and merging for Rust from NSRingo/WeatherKit's
// src/class/Weather.mjs (Virgil Clyne & 001), QWeather.mjs and ColorfulClouds.mjs.

use super::{
    Format, MAPS, Providers, amount, coerced_number, condition, num, number_or_nan, put,
    qweather_number, timestamp, truthy,
};
use crate::diagnostics::{Level, event};
use chrono::{NaiveDate, NaiveTime};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
enum Conversion {
    Direct,
    ParseFloat(f64),
    ParseInt,
    Scale(f64),
    Round(f64),
}
use Conversion::{Direct, ParseFloat, ParseInt, Round, Scale};

// An absent direct property overwrites the previous field with undefined
// during Object.assign. Remove it at merge time, including in nested parts.
const UNDEFINED: &str = "\0undefined";

fn numeric_fields(
    format: Format,
    output: &mut Value,
    source: &Value,
    fields: &[(&str, &str, Conversion)],
) {
    for &(dest, name, conversion) in fields {
        let field = source.get(name);
        let number =
            || field.and_then(|value| qweather_number(value, matches!(conversion, ParseInt)));
        let value = match conversion {
            Direct => field.cloned().unwrap_or_else(|| json!(UNDEFINED)),
            ParseInt => number()
                .map(|n| json!(n as i64))
                .unwrap_or_else(|| number_or_nan(format, None)),
            ParseFloat(multiplier) => number_or_nan(format, number().map(|n| n * multiplier)),
            Scale(multiplier) | Round(multiplier) => {
                let scaled = field.and_then(coerced_number).map(|n| n * multiplier);
                match scaled {
                    Some(n) if n.is_finite() && matches!(conversion, Round(_)) => {
                        json!(n.round() as i64)
                    }
                    _ => number_or_nan(format, scaled),
                }
            }
        };
        output[dest] = value;
    }
}

const QW_PRESSURE_TEMP: &[(&str, &str, Conversion)] = &[
    ("pressure", "pressure", ParseFloat(1.0)),
    ("temperature", "temp", ParseFloat(1.0)),
];
const QW_DEW_POINT: (&str, &str, Conversion) = ("temperatureDewPoint", "dew", ParseFloat(1.0));
const QW_WIND: &[(&str, &str, Conversion)] = &[
    ("windDirection", "wind360", ParseInt),
    ("windSpeed", "windSpeed", ParseFloat(1.0)),
];

#[derive(Clone, Copy)]
pub enum Product {
    Current,
    Daily,
    Hourly,
    Minutely,
}

impl Product {
    fn vector(self) -> Option<&'static str> {
        match self {
            Self::Daily => Some("days"),
            Self::Hourly => Some("hours"),
            _ => None,
        }
    }
}

impl Providers<'_> {
    async fn qweather_weather(&self, product: Product) -> Option<Value> {
        if matches!(product, Product::Minutely) && !self.available("QWeather", "Minutely") {
            return None;
        }
        let location = format!(
            "{},{}",
            self.location.longitude_text, self.location.latitude_text
        );
        let path = match product {
            Product::Current => "/v7/weather/now",
            Product::Daily => "/v7/weather/10d",
            Product::Hourly => "/v7/weather/168h",
            Product::Minutely => "/v7/minutely/5m",
        };
        let source = self.qweather(path, &[("location", &location)]).await?;
        qweather_product(self, product, &source)
    }

    async fn caiyun_current(&self) -> Result<Option<Value>, &'static str> {
        let Some(source) = self.caiyun_realtime().await else {
            return Ok(None);
        };
        let realtime = &source["result"]["realtime"];
        if realtime["wind"].is_null() || realtime["precipitation"]["local"].is_null() {
            return Err("incomplete ColorfulClouds current weather");
        }
        let mut output = json!({
            "metadata": self.caiyun_metadata(&source, &source["result"]["server_time"])?
        });
        numeric_fields(
            self.format,
            &mut output,
            realtime,
            &[("cloudCover", "cloudrate", Round(100.0))],
        );
        put(
            &mut output,
            "conditionCode",
            condition(&realtime["skycon"], self.format),
        );
        numeric_fields(
            self.format,
            &mut output,
            realtime,
            &[("humidity", "humidity", Round(100.0))],
        );
        numeric_fields(
            self.format,
            &mut output,
            &realtime["precipitation"]["local"],
            &[("perceivedPrecipitationIntensity", "intensity", Direct)],
        );
        numeric_fields(
            self.format,
            &mut output,
            realtime,
            &[
                ("pressure", "pressure", Scale(0.01)),
                ("temperature", "temperature", Direct),
                ("temperatureApparent", "apparent_temperature", Direct),
                ("visibility", "visibility", Scale(1000.0)),
            ],
        );
        numeric_fields(
            self.format,
            &mut output,
            &realtime["wind"],
            &[
                ("windDirection", "direction", Round(1.0)),
                ("windSpeed", "speed", Direct),
            ],
        );
        Ok(Some(output))
    }

    async fn caiyun_weather(&self, product: Product, original: &Value) -> Option<Value> {
        if matches!(product, Product::Minutely) {
            if !self.available("ColorfulClouds", "Minutely") {
                return None;
            }
            let query = format!("unit=metric:v2&lang={}", self.location.caiyun_language());
            let source = self.caiyun("minutely", &query).await?;
            let block = &source["result"]["minutely"];
            if block["status"] != "ok" {
                return None;
            }
            let reported = timestamp(&source["server_time"])?;
            let start = reported.div_euclid(60) * 60 - 60;
            let probabilities = block["probability"].as_array()?;
            let minutes: Vec<_> = block["precipitation_2h"]
                .as_array()?
                .iter()
                .take(85)
                .enumerate()
                .map(|(index, value)| {
                    let chance = probabilities
                        .get(index / 30)
                        .map(|value| coerced_number(value).unwrap_or(f64::NAN) * 100.0);
                    (start + index as i64 * 60, num(value).unwrap_or(0.0), chance)
                })
                .collect();
            let metadata = self.caiyun_forecast_metadata(&source, "MODELED", 600);
            return Some(super::forecast::build(
                metadata,
                start,
                &minutes,
                block["description"].as_str().unwrap_or(""),
                self.format,
            ));
        }
        let key = product.vector()?;
        let original_items = original[key]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let daily = matches!(product, Product::Daily);
        let path = if daily { "daily" } else { "hourly" };
        let step_key = if daily { "dailysteps" } else { "hourlysteps" };
        let steps = if original_items.is_empty() {
            if daily { 11 } else { 273 }
        } else {
            original_items.len()
        };
        let begin = original_items.first().and_then(|item| {
            let start = &item["forecastStart"];
            match start {
                Value::String(value) if !value.is_empty() => Some(value.clone()),
                Value::Number(value) if value.as_f64() != Some(0.0) => Some(value.to_string()),
                _ => None,
            }
        });
        let mut query = format!(
            "{step_key}={steps}&lang={}",
            self.location.caiyun_language()
        );
        if let Some(begin) = begin {
            query.push_str("&begin=");
            query.push_str(&begin);
        }
        let source = self.caiyun(path, &query).await;
        let source = source.filter(|value| value["result"][path]["status"] == "ok")?;
        let record = &source["result"][path];
        let skies = record["skycon"].as_array()?.iter().enumerate();
        let items: Vec<_> = if daily {
            skies
                .filter_map(|(i, sky)| caiyun_day(record, sky, i, self.format))
                .collect()
        } else {
            // The upstream hourly adapter indexes all series together. A missing
            // entry invalidates the product, including already converted hours.
            skies
                .map(|(i, sky)| caiyun_hour(record, sky, i, self.format))
                .collect::<Option<_>>()?
        };
        if items.is_empty() {
            return None;
        }
        let metadata = if daily {
            self.caiyun_forecast_metadata(&source, "STATION", 3600)
        } else {
            self.caiyun_metadata(&source, &source["result"]["server_time"])
                .ok()?
        };
        Some(json!({"metadata": metadata, (key): items}))
    }

    pub(super) fn caiyun_metadata(
        &self,
        source: &Value,
        reported: &Value,
    ) -> Result<Value, &'static str> {
        let now = super::now().timestamp();
        let mut result = json!({
            "longitude": self.location.longitude, "providerName": "彩云天气",
            "reportedTime": now, "latitude": self.location.latitude,
            "expireTime": now + 3600, "attributionUrl": "https://www.caiyunapp.com/h5",
            "providerLogo": self.logo("彩云天气"), "temporarilyUnavailable": false,
            "readTime": now, "sourceType": "MODELED",
        });
        if !reported.is_null() {
            result["reportedTime"] = self.format.integer_field(reported.clone());
        }
        if let Some(location) = caiyun_location(source)? {
            set_caiyun_coordinates(&mut result, location);
        }
        Ok(result)
    }

    // Daily and Minutely use location?.[i] and server_time directly.
    fn caiyun_forecast_metadata(&self, source: &Value, kind: &str, ttl: i64) -> Value {
        let mut result = self.metadata("彩云天气", "https://www.caiyunapp.com/h5", None, kind, ttl);
        result["reportedTime"] = source
            .get("server_time")
            .cloned()
            .map(|value| self.format.integer_field(value))
            .unwrap_or_else(|| json!(UNDEFINED));
        set_caiyun_coordinates(&mut result, &source["location"]);
        result
    }

    pub async fn replace_weather(
        &self,
        product: Product,
        original: Option<Value>,
    ) -> Result<Option<Value>, &'static str> {
        let minutely = matches!(product, Product::Minutely);
        if minutely && original.as_ref().is_some_and(truthy) {
            event(
                Level::Debug,
                format_args!("preserve dataset=forecastNextHour reason=apple-forecast-present"),
            );
            return Ok(None);
        }
        if !minutely
            && !self
                .settings
                .weather
                .replace
                .contains(&self.location.country)
        {
            event(
                Level::Debug,
                format_args!("preserve dataset=weather reason=country-excluded"),
            );
            return Ok(None);
        }
        let provider = if minutely {
            &self.settings.next_hour.provider
        } else {
            &self.settings.weather.provider
        };
        let update = match provider.as_str() {
            "QWeather" => self.qweather_weather(product).await,
            "ColorfulClouds" if matches!(product, Product::Current) => {
                self.caiyun_current().await?
            }
            "ColorfulClouds" => {
                self.caiyun_weather(product, original.as_ref().unwrap_or(&Value::Null))
                    .await
            }
            "WeatherKit" => None,
            _ if minutely => self.caiyun_weather(product, &Value::Null).await,
            _ => None,
        };
        let Some(update) = update else {
            return Ok(None);
        };
        if product.vector().is_some() && !original.as_ref().is_some_and(Value::is_object) {
            // Assigning metadata to an absent forecast throws in Response.mjs.
            return Err("missing Apple forecast root");
        }
        Ok(merge_product(product, original, update))
    }
}

// ColorfulClouds.#Metadata destructures location, defaulting only when omitted.
pub(super) fn caiyun_location(source: &Value) -> Result<Option<&Value>, &'static str> {
    match source.get("location") {
        None => Ok(None),
        Some(location @ (Value::Array(_) | Value::String(_))) => Ok(Some(location)),
        Some(_) => Err("non-iterable ColorfulClouds location"),
    }
}

// Leave strings and nulls intact. The FlatBuffer codec validates the final product.
fn set_caiyun_coordinates(metadata: &mut Value, location: &Value) {
    for (index, key) in ["latitude", "longitude"].into_iter().enumerate() {
        let coordinate = match location {
            Value::String(text) => text.chars().nth(index).map(|c| json!(c)),
            Value::Object(fields) => fields.get(&index.to_string()).cloned(),
            _ => location.get(index).cloned(),
        };
        if let Some(value) = coordinate {
            metadata[key] = value;
        } else if let Some(fields) = metadata.as_object_mut() {
            fields.shift_remove(key);
        }
    }
}

fn merge_product(product: Product, original: Option<Value>, mut update: Value) -> Option<Value> {
    let mut result = original.unwrap_or(Value::Null);
    if let Some(vector) = product.vector() {
        // mergeForecast defaults only undefined to []; reading null.length throws.
        if result.get(vector).is_some_and(Value::is_null) {
            return None;
        }
        let candidates = update.as_object_mut()?.shift_remove(vector);
        // Only InjectForecastHourly assigns the default array, after metadata.
        if matches!(product, Product::Hourly) && result.get(vector).is_none() {
            update[vector] = json!([]);
        }
        let mut candidates = candidates
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .peekable();
        for entry in result
            .get_mut(vector)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            // Accessing forecastStart on a null row discards this product's patch.
            if entry.is_null() {
                return None;
            }
            let time = &entry["forecastStart"];
            while let Some(candidate) = candidates.peek() {
                let next = &candidate["forecastStart"];
                if (time == next || (time.is_number() && time.as_f64() == next.as_f64()))
                    && !time.is_null()
                {
                    let mut update = candidates.next()?.as_object()?.clone();
                    for field in ["daytimeForecast", "overnightForecast", "restOfDayForecast"] {
                        if let Some(value) = update.get_mut(field) {
                            *value = overlay(&entry[field], std::mem::take(value))?;
                        }
                    }
                    *entry = overlay(entry, Value::Object(update))?;
                    break;
                }
                if !num(next)
                    .zip(num(time))
                    .is_some_and(|(next, time)| next < time)
                {
                    break;
                }
                candidates.next();
            }
        }
    }
    // An undefined coordinate in a provider spread clears the corresponding Apple field.
    for key in ["latitude", "longitude"] {
        if update["metadata"].get(key).is_none() {
            update["metadata"][key] = json!(UNDEFINED);
        }
    }
    update["metadata"] = overlay(&result["metadata"], std::mem::take(&mut update["metadata"]))?;
    overlay(&result, update)
}

fn overlay(original: &Value, update: Value) -> Option<Value> {
    let mut fields = original.as_object().cloned().unwrap_or_default();
    let Value::Object(update) = update else {
        return None;
    };
    for (key, value) in update {
        if value == UNDEFINED {
            fields.shift_remove(&key);
        } else {
            fields.insert(key, value);
        }
    }
    Some(Value::Object(fields))
}

fn qweather_sky(output: &mut Value, row: &Value, format: Format) {
    numeric_fields(format, output, row, &[("cloudCover", "cloud", ParseInt)]);
    put(output, "conditionCode", condition(&row["text"], format));
    numeric_fields(format, output, row, &[("humidity", "humidity", ParseInt)]);
}

fn qweather_product(providers: &Providers<'_>, product: Product, source: &Value) -> Option<Value> {
    let format = providers.format;
    let reported = if matches!(product, Product::Current) {
        Some(timestamp(&source["now"]["pubTime"]).unwrap_or(0))
    } else {
        timestamp(&source["updateTime"])
    };
    let minutely = matches!(product, Product::Minutely);
    let metadata = providers.metadata(
        "和风天气",
        source["fxLink"]
            .as_str()
            .unwrap_or("https://www.qweather.com/"),
        reported,
        if minutely { "MODELED" } else { "STATION" },
        if minutely { 600 } else { 3600 },
    );
    let mut output = json!({"metadata": metadata});
    match product {
        Product::Current => {
            let now = &source["now"];
            qweather_sky(&mut output, now, format);
            numeric_fields(
                format,
                &mut output,
                now,
                &[("perceivedPrecipitationIntensity", "precip", ParseFloat(1.0))],
            );
            numeric_fields(format, &mut output, now, QW_PRESSURE_TEMP);
            numeric_fields(
                format,
                &mut output,
                now,
                &[
                    ("temperatureApparent", "feelsLike", ParseFloat(1.0)),
                    QW_DEW_POINT,
                    ("visibility", "vis", ParseFloat(1000.0)),
                ],
            );
            numeric_fields(format, &mut output, now, QW_WIND);
        }
        Product::Daily => {
            // workerd runs in UTC, regardless of the self-hosted server timezone.
            let days: Vec<_> = source["daily"]
                .as_array()?
                .iter()
                .filter_map(|row| qweather_day(row, format))
                .collect();
            if days.is_empty() {
                return None;
            }
            output["days"] = json!(days);
        }
        Product::Hourly => {
            let hours: Vec<_> = source["hourly"]
                .as_array()?
                .iter()
                .filter_map(|row| {
                    let start = timestamp(&row["fxTime"])?;
                    let mut hour = json!({"forecastStart": start});
                    qweather_sky(&mut hour, row, format);
                    let precip = qweather_number(&row["precip"], false);
                    hour["precipitationAmount"] = precip
                        .map(|n| amount(n, format))
                        .unwrap_or_else(|| number_or_nan(format, None));
                    numeric_fields(
                        format,
                        &mut hour,
                        row,
                        &[("precipitationChance", "pop", ParseInt)],
                    );
                    hour["precipitationIntensity"] =
                        number_or_nan(format, qweather_number(&row["precip"], true));
                    numeric_fields(format, &mut hour, row, QW_PRESSURE_TEMP);
                    numeric_fields(format, &mut hour, row, &[QW_DEW_POINT]);
                    numeric_fields(format, &mut hour, row, QW_WIND);
                    Some(hour)
                })
                .collect();
            if hours.is_empty() {
                return None;
            }
            output["hours"] = json!(hours);
        }
        Product::Minutely => {
            let start = reported?.div_euclid(60) * 60;
            let mut minutes = Vec::new();
            for row in source["minutely"].as_array()? {
                let Some(time) = timestamp(&row["fxTime"]) else {
                    continue;
                };
                // A missing amount still occupies the full five-minute interval.
                let intensity = qweather_number(&row["precip"], false).unwrap_or(f64::NAN);
                for minute in 0..5 {
                    minutes.push((time + minute * 60, intensity * 12.0, Some(0.0)));
                }
                if minutes.len() >= 85 {
                    break;
                }
            }
            return Some(super::forecast::build(
                output["metadata"].clone(),
                start,
                &minutes,
                source["summary"].as_str().unwrap_or(""),
                format,
            ));
        }
    }
    Some(output)
}

fn qweather_day(row: &Value, format: Format) -> Option<Value> {
    let date = NaiveDate::parse_from_str(row["fxDate"].as_str()?, "%Y-%m-%d").ok()?;
    let start = date.and_hms_opt(0, 0, 0)?.and_utc().timestamp();
    let mut day = json!({"forecastStart": start, "forecastEnd": start + 86400});
    numeric_fields(
        format,
        &mut day,
        row,
        &[("maxUvIndex", "uvIndex", ParseInt)],
    );
    day["moonPhase"] = row["moonPhase"]
        .as_str()
        .map_or(Value::Null, |phase| MAPS["moons"][phase].clone());
    for key in ["moonrise", "moonset", "sunrise", "sunset"] {
        let time = row[key]
            .as_str()
            .and_then(|text| NaiveTime::parse_from_str(text, "%H:%M").ok())
            .map_or(0, |time| {
                date.and_time(time).and_utc().timestamp() - 8 * 3600
            });
        day[key] = json!(time);
    }
    numeric_fields(
        format,
        &mut day,
        row,
        &[
            ("temperatureMax", "tempMax", ParseFloat(1.0)),
            ("temperatureMin", "tempMin", ParseFloat(1.0)),
        ],
    );
    let speed = qweather_number(&row["windSpeedDay"], false)
        .zip(qweather_number(&row["windSpeedNight"], false));
    day["windSpeedAvg"] = number_or_nan(format, speed.map(|(a, b)| (a * 7.0 + b * 17.0) / 24.0));
    for (key, text, direction, speed, hour) in [
        (
            "daytimeForecast",
            "textDay",
            "wind360Day",
            "windSpeedDay",
            7,
        ),
        (
            "overnightForecast",
            "textNight",
            "wind360Night",
            "windSpeedNight",
            19,
        ),
    ] {
        let start = start + hour * 3600;
        let mut part = json!({"forecastStart": start, "forecastEnd": start + 12 * 3600});
        put(&mut part, "conditionCode", condition(&row[text], format));
        numeric_fields(
            format,
            &mut part,
            row,
            &[
                ("windDirection", direction, ParseInt),
                ("windSpeed", speed, ParseFloat(1.0)),
            ],
        );
        day[key] = part;
    }
    Some(day)
}

fn caiyun_hour(record: &Value, sky: &Value, index: usize, format: Format) -> Option<Value> {
    let entry = |key: &str| record[key].get(index).filter(|row| row.is_object());
    let start = timestamp(&sky["datetime"])?;
    let mut hour = json!({"forecastStart": start});
    numeric_fields(
        format,
        &mut hour,
        entry("cloudrate")?,
        &[("cloudCover", "value", Round(100.0))],
    );
    put(&mut hour, "conditionCode", condition(&sky["value"], format));
    numeric_fields(
        format,
        &mut hour,
        entry("humidity")?,
        &[("humidity", "value", Round(100.0))],
    );
    let precipitation = entry("precipitation")?;
    let value = precipitation.get("value");
    hour["precipitationAmount"] = if let Some(n) = value.and_then(Value::as_f64) {
        amount(n, format)
    } else {
        value.cloned().unwrap_or_else(|| json!(UNDEFINED))
    };
    hour["precipitationChance"] = caiyun_chance(precipitation, format);
    for (key, source, conversion) in [
        ("pressure", "pressure", Scale(0.01)),
        ("temperature", "temperature", Direct),
        ("temperatureApparent", "apparent_temperature", Direct),
        ("visibility", "visibility", Scale(1000.0)),
    ] {
        numeric_fields(
            format,
            &mut hour,
            entry(source)?,
            &[(key, "value", conversion)],
        );
    }
    numeric_fields(
        format,
        &mut hour,
        entry("wind")?,
        &[
            ("windDirection", "direction", Round(1.0)),
            ("windSpeed", "speed", Direct),
        ],
    );
    Some(hour)
}

fn caiyun_day(record: &Value, sky: &Value, index: usize, format: Format) -> Option<Value> {
    let start = timestamp(&sky["date"])?;
    let mut day = json!({"forecastStart": start, "forecastEnd": start + 86400});
    put(&mut day, "conditionCode", condition(&sky["value"], format));
    for (key, source, field, conversion) in [
        ("humidityMax", "humidity", "max", Round(100.0)),
        ("humidityMin", "humidity", "min", Round(100.0)),
    ] {
        numeric_fields(
            format,
            &mut day,
            &record[source][index],
            &[(key, field, conversion)],
        );
    }
    day["precipitationChance"] = caiyun_chance(&record["precipitation"][index], format);
    for (key, source, field, conversion) in [
        ("temperatureMax", "temperature", "max", Direct),
        ("temperatureMin", "temperature", "min", Direct),
        ("visibilityMax", "visibility", "max", Scale(1000.0)),
        ("visibilityMin", "visibility", "min", Scale(1000.0)),
    ] {
        numeric_fields(
            format,
            &mut day,
            &record[source][index],
            &[(key, field, conversion)],
        );
    }
    numeric_fields(
        format,
        &mut day,
        &record["wind"][index]["avg"],
        &[("windSpeedAvg", "speed", Direct)],
    );
    numeric_fields(
        format,
        &mut day,
        &record["wind"][index]["max"],
        &[("windSpeedMax", "speed", Direct)],
    );
    for (key, suffix, hour) in [
        ("daytimeForecast", "08h_20h", 8),
        ("overnightForecast", "20h_32h", 20),
    ] {
        let start = start + hour * 3600;
        let mut part = json!({"forecastStart": start, "forecastEnd": start + 12 * 3600});
        let field = |name: &str| &record[format!("{name}_{suffix}")][index];
        numeric_fields(
            format,
            &mut part,
            &record["cloudrate"][index],
            &[("cloudCover", "avg", Round(100.0))],
        );
        put(
            &mut part,
            "conditionCode",
            condition(&field("skycon")["value"], format),
        );
        part["precipitationChance"] = caiyun_chance(field("precipitation"), format);
        numeric_fields(
            format,
            &mut part,
            field("temperature"),
            &[
                ("temperatureMax", "max", Direct),
                ("temperatureMin", "min", Direct),
            ],
        );
        numeric_fields(
            format,
            &mut part,
            &field("wind")["avg"],
            &[
                ("windDirection", "direction", Round(1.0)),
                ("windSpeed", "speed", Direct),
            ],
        );
        numeric_fields(
            format,
            &mut part,
            &field("wind")["max"],
            &[("windSpeedMax", "speed", Direct)],
        );
        day[key] = part;
    }
    Some(day)
}

fn caiyun_chance(precipitation: &Value, format: Format) -> Value {
    precipitation.get("probability").map_or_else(
        || json!(UNDEFINED),
        |value| format.integer_field(value.clone()),
    )
}
