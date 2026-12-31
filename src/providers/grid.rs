// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted the nearest station search for Rust from GetLocationInfo
// in NSRingo/WeatherKit's src/class/QWeather.mjs.

use crate::upstream::{Target, Upstream};
use hyper::{HeaderMap, Method, StatusCode, body::Bytes};
use serde::Deserialize;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use url::Url;

const GRID_URL: &str = "https://raw.githubusercontent.com/NSRingo/QWeather-Location-Grid/refs/heads/main/data/qweather-china-city-list-grid.json";
const GRID_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Default, Clone)]
pub(crate) struct LocationCache(Arc<Mutex<Option<CachedGrid>>>);

struct CachedGrid {
    updated: i64,
    data: Option<Arc<Grid>>,
}

impl LocationCache {
    pub(super) async fn load(&self, upstream: &Upstream) -> Option<Arc<Grid>> {
        if let Some(cached) = self.0.lock().unwrap().as_ref()
            && cached.updated + GRID_TTL_MS > super::now().timestamp_millis()
        {
            return cached.data.clone();
        }
        // Worker Fetch exposes lower-case headers. GetLocationsGrid reads ETag
        // with mixed case, so normal refreshes have no If-None-Match header.
        let mut response = upstream
            .send(
                Target::QWeather("QWeather.GetLocationsGrid"),
                Method::GET,
                Url::parse(GRID_URL).unwrap(),
                HeaderMap::new(),
                Bytes::new(),
            )
            .await
            .ok()?;
        let data = if response.status == StatusCode::NOT_MODIFIED {
            self.0.lock().unwrap().as_ref()?.data.clone()
        } else {
            response.decode_text();
            // GetLocationsGrid caches any parsed JSON before GetLocationInfo
            // looks up a station. Retry syntax errors, cache unusable objects.
            match serde_json::from_slice(&response.body) {
                Ok(grid) => Some(Arc::new(grid)),
                Err(error) if error.is_data() => {
                    serde_json::from_slice::<serde::de::IgnoredAny>(&response.body).ok()?;
                    None
                }
                Err(_) => return None,
            }
        };
        *self.0.lock().unwrap() = Some(CachedGrid {
            updated: super::now().timestamp_millis(),
            data: data.clone(),
        });
        data
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Grid {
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

    pub(super) fn station(&self, latitude: f64, longitude: f64) -> Option<&str> {
        let station = self.nearest(latitude, longitude)?;
        (station.iso != "TW" && station.id.encode_utf16().count() == 9)
            .then_some(station.id.as_str())
    }
}
