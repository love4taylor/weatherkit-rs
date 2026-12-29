// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted the nearest station search for Rust from GetLocationInfo
// in NSRingo/WeatherKit's src/class/QWeather.mjs.

use serde::Deserialize;
use std::{collections::HashMap, sync::LazyLock};

static GRID: LazyLock<Grid> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../vendor/weatherkit/qweather-china-city-list-grid.json"
    ))
    .expect("valid embedded QWeather location grid")
});

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Grid {
    grid_size: f64,
    grid: HashMap<String, Vec<Station>>,
}

#[derive(Deserialize)]
struct Station {
    id: String,
    iso: String,
    latitude: f64,
    longitude: f64,
}

impl Grid {
    fn nearest(&self, latitude: f64, longitude: f64) -> Option<&Station> {
        if !self.grid_size.is_finite() || self.grid_size <= 0.0 {
            return None;
        }
        let x = (longitude / self.grid_size).floor() as i64;
        let y = (latitude / self.grid_size).floor() as i64;
        let rank = |station: &Station| {
            let d_lat = (station.latitude - latitude).to_radians();
            let d_lon = (station.longitude - longitude).to_radians();
            (d_lat / 2.0).sin().powi(2)
                + latitude.to_radians().cos()
                    * station.latitude.to_radians().cos()
                    * (d_lon / 2.0).sin().powi(2)
        };
        (-2..=2)
            .flat_map(|dx| (-2..=2).map(move |dy| (dx, dy)))
            .filter_map(|(dx, dy)| {
                self.grid.get(&format!(
                    "{},{}",
                    x.saturating_add(dx),
                    y.saturating_add(dy)
                ))
            })
            .flatten()
            .min_by(|left, right| rank(left).total_cmp(&rank(right)))
    }
}

pub fn station(latitude: f64, longitude: f64) -> Option<&'static str> {
    let station = GRID.nearest(latitude, longitude)?;
    (station.iso != "TW"
        && station.id.len() == 9
        && station.id.bytes().all(|byte| byte.is_ascii_digit()))
    .then_some(station.id.as_str())
}
