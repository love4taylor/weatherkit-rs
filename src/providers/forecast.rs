// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted minute forecasts for Rust from NSRingo/WeatherKit's
// src/class/ForecastNextHour.mjs by iRingo.

use super::{Format, number_or_nan};
use serde_json::{Value, json};

struct Minute {
    start: i64,
    intensity: f64,
    chance: Option<f64>,
    perceived: f64,
    kind: &'static str,
    condition: &'static str,
}

struct Period {
    start: i64,
    end: Option<i64>,
    kind: &'static str,
    condition: &'static str,
    chance: Option<f64>,
    intensity: f64,
    clear: bool,
}

impl Period {
    fn with_times(&self, mut row: Value) -> Value {
        row["startTime"] = json!(self.start);
        // An open interval must have no endTime slot, even in WK2.
        if let Some(end) = self.end {
            row["endTime"] = json!(end);
        }
        row
    }
}

fn perceived(value: f64) -> f64 {
    let result = if !value.is_finite() || value <= 0.08 {
        0.0
    } else if value <= 3.44 {
        (value - 0.08) / (3.44 - 0.08)
    } else if value <= 11.33 {
        1.0 + (value - 3.44) / (11.33 - 3.44)
    } else {
        2.0 + ((value - 11.33) / (51.3 - 11.33)).min(1.0)
    };
    (result * 1000.0).trunc() / 1000.0
}

fn condition(kind: &'static str, perceived: f64) -> &'static str {
    match kind {
        "RAIN" if perceived > 2.0 => "HEAVY_RAIN",
        "RAIN" if perceived > 1.0 => "RAIN",
        "RAIN" if perceived > 0.1 => "DRIZZLE",
        "RAIN" => "POSSIBLE_DRIZZLE",
        "SNOW" if perceived > 2.0 => "HEAVY_SNOW",
        "SNOW" if perceived > 1.0 => "SNOW",
        "SNOW" if perceived > 0.1 => "FLURRIES",
        "SNOW" => "POSSIBLE_FLURRIES",
        "SLEET" if perceived <= 0.1 => "POSSIBLE_SLEET",
        "HAIL" if perceived <= 0.1 => "POSSIBLE_HAIL",
        "CLEAR" if (0.0..=0.1).contains(&perceived) && perceived > 0.0 => "POSSIBLE_CLEAR",
        _ => kind,
    }
}

fn conditions(periods: &[Period], format: Format) -> Vec<Value> {
    // Upstream only defines prompts for the eight alternating patterns of 1–4 periods.
    if periods.len() > 4
        || periods
            .windows(2)
            .any(|pair| pair[0].clear == pair[1].clear)
    {
        return Vec::new();
    }
    // The REST JSON adapter uses the WK2 provider contract.
    let supported = |name| crate::flat::supports_condition(format == Format::Wk3, name);
    periods.iter().enumerate().filter_map(|(i, current)| {
        let next = periods.get(i + 1);
        let after = periods.get(i + 2);
        let (begin, end, token, parameters) = match (current.clear, next, after) {
            (true, None, _) => (current.condition, current.condition, "CLEAR", json!([])),
            (true, Some(next), Some(_)) => (next.condition, next.condition, "START_STOP",
                json!([{"date": next.start, "type": "FIRST_AT"}, {"date": next.end, "type": "SECOND_AT"}])),
            (true, Some(next), None) => (next.condition, next.condition, "START",
                json!([{"date": next.start, "type": "FIRST_AT"}])),
            (false, None, _) => (current.condition, current.condition, "CONSTANT", json!([])),
            (false, _, Some(after)) => (current.condition, after.condition, "STOP_START",
                json!([{"date": current.end, "type": "FIRST_AT"}, {"date": after.start, "type": "SECOND_AT"}])),
            (false, _, None) => (current.condition, current.condition, "STOP",
                json!([{"date": current.end, "type": "FIRST_AT"}])),
        };
        if !supported(begin) || !supported(end) { return None; }
        Some(current.with_times(json!({"beginCondition": begin, "endCondition": end,
            "forecastToken": token, "parameters": parameters})))
    }).collect()
}

fn summaries(minutes: &[Minute]) -> Vec<Period> {
    let mut iter = minutes.iter().take(71);
    let Some(first) = iter.next() else {
        return Vec::new();
    };
    let period = |minute: &Minute| Period {
        start: minute.start,
        end: None,
        kind: minute.kind,
        condition: minute.condition,
        chance: minute.chance,
        intensity: minute.intensity,
        clear: minute.perceived == 0.0,
    };
    let mut current = period(first);
    let mut output = Vec::new();
    let mut iter = iter.peekable();
    while let Some(minute) = iter.next() {
        if iter.peek().is_none() {
            current.clear = minute.perceived == 0.0;
            output.push(current);
            break;
        }
        if minute.kind != current.kind {
            current.end = Some(minute.start);
            output.push(current);
            current = period(minute);
        } else {
            // Math.max(undefined, n) is NaN. A single missing sample, on
            // the other hand, stays undefined until the period is merged.
            current.chance = Some(match (current.chance, minute.chance) {
                (Some(a), Some(b)) if a.is_finite() && b.is_finite() => a.max(b),
                _ => f64::NAN,
            });
            // Math.max propagates NaN even when the missing interval comes later.
            if minute.intensity.is_nan() {
                current.intensity = f64::NAN;
            } else if minute.intensity >= current.intensity {
                current.intensity = minute.intensity;
                current.condition = minute.condition;
            }
        }
    }
    output
}

fn set_chance(row: &mut Value, chance: Option<f64>, format: Format) {
    if let Some(value) = chance {
        row["precipitationChance"] = if value.is_finite() {
            json!(value as i64)
        } else {
            number_or_nan(format, None)
        };
    }
}

pub fn build(
    metadata: Value,
    start: i64,
    samples: &[(i64, f64, Option<f64>)],
    description: &str,
    format: Format,
) -> Value {
    let kind = ["晴朗", "雨夹雪", "rain", "雨", "snow", "雪", "冰雹"]
        .iter()
        .zip(["CLEAR", "SLEET", "RAIN", "RAIN", "SNOW", "SNOW", "HAIL"])
        .find(|(needle, _)| description.contains(**needle))
        .map_or("CLEAR", |(_, key)| key);
    let minutes: Vec<_> = samples
        .iter()
        .take(85)
        .map(|&(start, intensity, chance)| {
            let intensity = (intensity * 1_000_000.0).trunc() / 1_000_000.0;
            let perceived = perceived(intensity);
            let kind = if perceived > 0.0 { kind } else { "CLEAR" };
            Minute {
                start,
                intensity,
                chance: chance.map(f64::round),
                perceived,
                kind,
                condition: condition(kind, perceived),
            }
        })
        .collect();
    let periods = summaries(&minutes);
    let summary: Vec<_> = periods
        .iter()
        .map(|period| {
            let kind = if format == Format::Wk3 {
                json!([period.kind])
            } else {
                json!(period.kind)
            };
            let mut row = json!({
                "condition": kind,
                "precipitationIntensity": number_or_nan(format, Some(period.intensity)), "maxCondition": period.condition,
                "clear": period.clear,
            });
            set_chance(&mut row, period.chance, format);
            period.with_times(row)
        })
        .collect();
    let rows: Vec<_> = minutes
        .iter()
        .map(|minute| {
            let mut row = json!({
                "startTime": minute.start, "precipitationIntensity": number_or_nan(format, Some(minute.intensity)),
                "perceivedPrecipitationIntensity": minute.perceived, "condition": minute.condition,
                "summaryCondition": minute.kind, "clear": minute.perceived == 0.0,
            });
            set_chance(&mut row, minute.chance, format);
            row
        })
        .collect();
    json!({
        "metadata": metadata, "forecastStart": start, "forecastEnd": start + minutes.len() as i64 * 60,
        "minutes": rows, "summary": summary, "condition": conditions(&periods, format)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forecast(intensities: &[f64], description: &str, format: Format) -> Value {
        let samples: Vec<_> = intensities
            .iter()
            .enumerate()
            .map(|(i, &intensity)| (60 + i as i64 * 60, intensity, Some(90.0)))
            .collect();
        build(json!({}), 60, &samples, description, format)
    }

    #[test]
    fn intermittent_rain_keeps_bounded_times_and_leaves_the_last_period_open() {
        for format in [Format::Wk2, Format::Wk3, Format::Json] {
            let data = forecast(&[1., 0., 12., 0., 0.], "雨", format);
            let prompts = &data["condition"];
            assert_eq!(prompts[0]["forecastToken"], "STOP_START");
            assert_eq!(prompts[0]["beginCondition"], "DRIZZLE");
            assert_eq!(prompts[0]["endCondition"], "HEAVY_RAIN");
            assert_eq!(
                prompts[0]["parameters"],
                json!([
                    {"date": 120, "type": "FIRST_AT"}, {"date": 180, "type": "SECOND_AT"}
                ])
            );
            for key in ["summary", "condition"] {
                let periods = data[key].as_array().unwrap();
                assert_eq!(periods.len(), 4);
                for pair in periods.windows(2) {
                    assert_eq!(pair[0]["endTime"], pair[1]["startTime"]);
                }
                assert!(periods[3].get("endTime").is_none());
            }
        }
    }

    #[test]
    fn unmatched_patterns_keep_minutes_and_summaries_only() {
        for (samples, count) in [
            (&[0., 1., 0., 1., 0., 0.][..], 5),
            (&[1., 0., 1., 0., 1., 0., 0.][..], 6),
            // The final sample updates clear without starting a new period.
            (&[1., 0., 1.][..], 2),
        ] {
            let data = forecast(samples, "雨", Format::Wk3);
            assert_eq!(data["minutes"].as_array().unwrap().len(), samples.len());
            assert_eq!(data["summary"].as_array().unwrap().len(), count);
            assert_eq!(data["condition"], json!([]));
        }
    }

    #[test]
    fn only_wk3_flatbuffer_accepts_flurries_and_hail_prompts() {
        for (description, kind) in [("小雪", "FLURRIES"), ("冰雹", "HAIL")] {
            for format in [Format::Wk2, Format::Wk3, Format::Json] {
                let data = forecast(&[1., 0., 0.], description, format);
                let prompts = data["condition"].as_array().unwrap();
                if format == Format::Wk3 {
                    assert_eq!(prompts.len(), 2);
                    assert_eq!(prompts[0]["beginCondition"], kind);
                    assert_eq!(prompts[0]["endCondition"], kind);
                } else {
                    assert_eq!(prompts.len(), 1);
                }
                assert_eq!(prompts.last().unwrap()["forecastToken"], "CLEAR");
            }
        }
    }

    #[test]
    fn empty_samples_keep_the_forecast_and_its_time_range() {
        for format in [Format::Wk2, Format::Wk3, Format::Json] {
            let forecast = build(json!({"providerName": "test"}), 60, &[], "雨", format);
            assert_eq!(forecast["forecastStart"], 60);
            assert_eq!(forecast["forecastEnd"], 60);
            assert_eq!(forecast["metadata"]["providerName"], "test");
            for key in ["minutes", "summary", "condition"] {
                assert_eq!(forecast[key], json!([]));
            }
        }
    }
}
