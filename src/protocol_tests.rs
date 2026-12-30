use crate::{
    app::App,
    config::Config,
    flat::WeatherBuffer,
    providers::DEFAULT_CAIYUN_TOKEN,
    reply::{Reply, body, plain},
};
use bytes::Bytes;
use chrono::{Duration as ChronoDuration, Local, TimeZone};
use flate2::{Compression, write::GzEncoder};
use http_body_util::BodyExt;
use hyper::{
    Request, StatusCode, body::Incoming, header, server::conn::http1, service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    future::Future,
    io::{Read, Write},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};
use url::Url;

const WK2: &[u8] = include_bytes!("../tests/fixtures/wk2-weather.synthetic.bin");
const WK3: &[u8] = include_bytes!("../tests/fixtures/wk3-weather.synthetic.bin");
const WEATHER: &str = "/api/v3/weather/zh-Hans-CN/32.125/119.5";
const FIELDS: &str = "currentWeather,forecastDaily,forecastHourly,forecastNextHour";
const FLAT: &str = "application/vnd.apple.flatbuffer;messageType=WK3.Weather";
const APPLE_ALERT_PAGE: &str = "https://weatherkit.apple.com/alertDetails/index.html";

struct Listener {
    origin: Url,
    task: JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn listen<F, Fut>(handler: F) -> Listener
where
    F: Fn(Request<Incoming>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Reply> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let handler = handler.clone();
            tokio::spawn(async move {
                let service = service_fn(move |request| {
                    let handler = handler.clone();
                    async move { Ok::<_, Infallible>(handler(request).await) }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Listener {
        origin: Url::parse(&format!("http://{address}")).unwrap(),
        task,
    }
}

fn json_fixture(data: Value) -> Reply {
    body(StatusCode::OK, "application/json", data.to_string().into())
}

async fn stub(request: Request<Incoming>) -> Reply {
    let (parts, payload) = request.into_parts();
    let domain = parts.headers["x-fixture-host"].to_str().unwrap();
    let query = parts.uri.query().unwrap_or_default();
    let path = parts.uri.path();
    if domain == "weatherkit.apple.com" {
        if query.contains("fixture=partial") {
            return json_fixture(json!({
                "airQuality":{"metadata":{"providerName":"Apple"},"pollutants":[],
                    "previousDayComparison":"UNCHANGED","scale":"EPA_NowCast.1"},
                "forecastHourly":{"metadata":{"providerName":"Apple"},"hours":[
                    {"forecastStart":1784160000,"temperature":15,"precipitationChance":90,"precipitationAmount":10},
                    {"forecastStart":1784163600,"temperature":16,"precipitationChance":80}
                ]}
            }));
        }
        if path.starts_with("/api/v3/") && query.contains("fixture=local-day") {
            // The checked-in fixture starts at UTC midnight. QWeather matches
            // daily entries at local midnight, independently of the hourly data.
            let start = Local.with_ymd_and_hms(2026, 7, 16, 0, 0, 0).unwrap();
            let weather = WeatherBuffer::new(WK3, 3).unwrap();
            let mut daily = weather.get("forecastDaily").unwrap().unwrap();
            daily["days"][0]["forecastStart"] = json!(start.timestamp());
            daily["days"][0]["moonPhase"] = json!("FULL");
            let updates = json!({"forecastDaily": daily});
            let bytes = weather
                .overlay(updates.as_object().unwrap(), 100_000)
                .unwrap();
            return body(StatusCode::OK, FLAT, bytes.into());
        }
        if query.contains("fixture=air-history") {
            return json_fixture(json!({"airQuality":{
                "metadata":{"providerName":"和风天气"}, "scale":"HJ6332012.1",
                "index":72, "categoryIndex":2, "previousDayComparison":"UNKNOWN",
            }}));
        }
        if let Some(fixture) = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("alertFixture="))
        {
            let version = if path.starts_with("/api/v2/") { 2 } else { 3 };
            let id = match fixture {
                "outage" => "outage-101010100",
                "empty" => "empty-101010100",
                _ => "test-101010100",
            };
            let alerts = json!({
                "metadata":{"language":"zh-CN","providerName":"National Early Warning Center"},
                "detailsUrl":format!("https://www.qweather.com/severe-weather/{id}.html?from=AppleWeatherService"),
                "alerts": if fixture == "no-summary" { json!([]) } else { json!([{"description":"暴雨"}]) },
            });
            let document = json!({"weatherAlerts":alerts});
            if fixture == "json" {
                return json_fixture(document);
            }
            let bytes = WeatherBuffer::new(if version == 2 { WK2 } else { WK3 }, version)
                .unwrap()
                .overlay(document.as_object().unwrap(), 100_000)
                .unwrap();
            return body(
                StatusCode::OK,
                "application/vnd.apple.flatbuffer",
                bytes.into(),
            );
        }
        if path == "/slow" {
            tokio::time::sleep(Duration::from_millis(400)).await;
            return plain(StatusCode::OK, "slow");
        }
        if path == "/health" {
            return plain(StatusCode::OK, "healthy");
        }
        if path == "/oversized-zstd" {
            let mut reply = body(
                StatusCode::OK,
                "application/octet-stream",
                zstd::bulk::compress(&[0; 4096], 1).unwrap().into(),
            );
            reply
                .headers_mut()
                .insert(header::CONTENT_ENCODING, "zstd".parse().unwrap());
            return reply;
        }
        if path == "/oversized" {
            let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
            gzip.write_all(&[0; 4096]).unwrap();
            let mut reply = body(
                StatusCode::OK,
                "application/octet-stream",
                gzip.finish().unwrap().into(),
            );
            reply
                .headers_mut()
                .insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
            return reply;
        }
        if path.starts_with("/api/v1/availability/") {
            return json_fixture(json!(["old", "currentWeather", "old", {"version":7}]));
        }
        if path == "/echo" {
            assert_eq!(query, "timezone=Asia%2FShanghai&a=1&a=2");
            assert_eq!(parts.headers[header::AUTHORIZATION], "Bearer fixture-only");
            assert_eq!(parts.headers[header::COOKIE], "fixture=1");
            assert_eq!(parts.headers["x-forwarded-for"], "192.0.2.3");
            assert_eq!(parts.headers["x-real-ip"], "192.0.2.3");
            assert!(!parts.headers.contains_key("$argument"));
            assert!(!parts.headers.contains_key("cf-connecting-ip"));
            let mut reply = body(
                StatusCode::OK,
                "application/octet-stream",
                payload.collect().await.unwrap().to_bytes(),
            );
            reply
                .headers_mut()
                .insert(header::CONNECTION, "x-hop".parse().unwrap());
            reply
                .headers_mut()
                .insert("x-hop", "remove".parse().unwrap());
            return reply;
        }
        if query.contains("fixture=json") {
            let document = json!({"currentWeather":{"metadata":{"providerName":"Fixture Apple"},"temperature":11,"futureField": [3,4]},"opaqueRoot":{"test":123}});
            if query.contains("fixture=json-zstd") {
                let mut reply = body(
                    StatusCode::OK,
                    "application/json",
                    zstd::bulk::compress(document.to_string().as_bytes(), 1)
                        .unwrap()
                        .into(),
                );
                reply
                    .headers_mut()
                    .insert(header::CONTENT_ENCODING, "zstd".parse().unwrap());
                return reply;
            }
            let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
            gzip.write_all(document.to_string().as_bytes()).unwrap();
            let mut reply = body(
                StatusCode::OK,
                "application/json",
                gzip.finish().unwrap().into(),
            );
            reply
                .headers_mut()
                .insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
            reply
                .headers_mut()
                .insert(header::ETAG, "\"fixture\"".parse().unwrap());
            reply.headers_mut().insert(
                header::LAST_MODIFIED,
                "Thu, 16 Jul 2026 00:00:00 GMT".parse().unwrap(),
            );
            return reply;
        }
        let (content_type, fixture) = if path.starts_with("/api/v2/") {
            (
                "application/vnd.apple.flatbuffer;messageType=WK2.Weather",
                WK2,
            )
        } else {
            (FLAT, WK3)
        };
        return body(StatusCode::OK, content_type, Bytes::from_static(fixture));
    }

    if domain == "www.qweather.com" {
        assert_eq!(query, "from=AppleWeatherService");
        assert!(parts.headers.get(header::AUTHORIZATION).is_none());
        return match path {
            "/severe-weather/outage-101010100.html" => {
                plain(StatusCode::SERVICE_UNAVAILABLE, "fixture outage")
            }
            "/severe-weather/empty-101010100.html" => {
                body(StatusCode::OK, "text/html", "<title>无预警</title>".into())
            }
            "/severe-weather/test-101010100.html" => body(
                StatusCode::OK,
                "text/html",
                r#"
                <h1 class="c-submenu__location">测试市</h1>
                <div class="c-city-warning-events warning--orange">
                <h3>测试市气象台发布暴雨橙色预警信号</h3>
                <p>发布日期：2026-01-01T14:30+08:00</p>
                <p class="warning-events__txt">请远离河道。</p></div>"#
                    .into(),
            ),
            _ => plain(StatusCode::NOT_FOUND, "fixture path"),
        };
    }

    if domain == "api.caiyunapp.com" {
        if path == format!("/v2.6/{DEFAULT_CAIYUN_TOKEN}/119.5,32.125/hourly") {
            return plain(
                StatusCode::SERVICE_UNAVAILABLE,
                "fixture history unavailable",
            );
        }
        if let Some(product) = path.strip_prefix("/v2.6/partial/119.5,32.125/") {
            let data = match product {
                "minutely" => json!({"status":"ok", "probability":[0.5],
                    "precipitation_2h":vec![1; 120], "description":"小雨"}),
                "realtime" => json!({"status":"ok","air_quality":{
                    "aqi":{"usa":87}, "pm25":null, "co":-1, "obs_time":1784160000
                }}),
                "hourly" => json!({"status":"ok",
                    "skycon":[{"datetime":"2026-07-16T08:00:00+08:00","value":"MODERATE_RAIN"}],
                    "cloudrate":[{"value":0.5}],"humidity":[{"value":0.8}],"pressure":[{"value":100000}],
                    "temperature":[{"value":26}],"apparent_temperature":[{"value":27}],
                    "visibility":[{"value":10}],"wind":[{"direction":180,"speed":3}],"precipitation":[{}]
                }),
                _ => panic!("unexpected product {product}"),
            };
            return json_fixture(
                json!({"status":"ok","server_time":1784160000,"location":[32.125,119.5],
                "result":{"server_time":1784160000,(product):data}}),
            );
        }
        if path == "/v2.6/incomplete/119.5,32.125/minutely" {
            return json_fixture(json!({
                "status":"ok","server_time":1784160000,"result":{
                    "minutely":{"status":"ok","precipitation_2h":[0,2,1],"description":"小雨"}
                }
            }));
        }
        if path == "/v2.6/incomplete/119.5,32.125/realtime" {
            return json_fixture(json!({
                "status":"ok","result":{"realtime":{
                    "status":"ok","temperature":24,"precipitation":{"local":{"intensity":0}}
                }}
            }));
        }
        let temperature = if path == format!("/v2.6/{DEFAULT_CAIYUN_TOKEN}/119.5,32.125/realtime") {
            25
        } else {
            assert_eq!(path, "/v2.6/fixture-only/119.5,32.125/realtime");
            24
        };
        return json_fixture(json!({
            "status":"ok", "location":[32.125,119.5], "result":{
                "server_time":1784160000, "realtime":{
                    "status":"ok","temperature":temperature,"skycon":"CLEAR_DAY","humidity":0.6,
                    "cloudrate":0.25,"visibility":10,"pressure":101300,"apparent_temperature":25,
                    "precipitation":{"local":{"intensity":0}},"wind":{"direction":90,"speed":3}
                },
            },
        }));
    }
    if domain == "singer.caiyunhub.com" {
        assert_eq!(path, "/v3/cap_alert/location");
        let parameters: std::collections::HashMap<_, _> =
            url::form_urlencoded::parse(query.as_bytes()).collect();
        assert_eq!(parameters["token"], "fixture-only");
        assert_eq!(parameters["longitude"], "119.5");
        assert_eq!(parameters["latitude"], "32.125");
        return json_fixture(json!({"alerts":[{
            "id":"cap-fixture",
            "sent_time":1735689600,
            "effective_time":1735689660,
            "onset_time":1735689720,
            "expires_time":1735693200,
            "sender_name":"Caiyun CAP",
            "headline":"寒潮蓝色预警",
            "description":"请注意防寒保暖",
            "instruction":"1. 减少外出\n2. 做好防护",
            "event_name":"寒潮",
            "severity":4,
            "certainty":2,
            "urgency":2,
            "categories":[2],
            "areas":[{"area_desc":"南京市","geocodes":[{"value":"101190101"}]}]
        }]}));
    }
    assert_eq!(domain, "devapi.qweather.com");
    assert!(parts.headers.get(header::AUTHORIZATION).is_none());
    assert!(parts.headers.get(header::COOKIE).is_none());
    let token = &parts.headers["x-qw-api-key"];
    assert!(matches!(
        token.to_str().unwrap(),
        "fixture-only" | "incomplete" | "missing-rain" | "boundary" | "outage-hourly"
    ));
    let client = parts.headers["x-real-ip"].to_str().unwrap();
    assert!(matches!(client, "127.0.0.1" | "192.0.2.9"));
    if path == "/weatheralert/v1/current/32.125/119.5" {
        assert_eq!(query, "lang=zh-hans");
        return json_fixture(json!({"alerts":[{
            "id":"fixture", "headline":"测试市气象台发布暴雨橙色预警",
            "issuedTime":"2026-01-01T06:30:00Z", "severity":"severe",
            "eventType":{"name":"暴雨", "code":"1003"},
        }]}));
    }
    if path == "/v7/historical/air" {
        let parameters: std::collections::HashMap<_, _> =
            url::form_urlencoded::parse(query.as_bytes()).collect();
        assert_eq!(parameters["location"], "101190305");
        assert_eq!(parameters["date"].len(), 8);
        return json_fixture(json!({"code":"200", "airHourly":vec![json!({"level":"1"}); 24]}));
    }
    if path == "/airquality/v1/current/32.125/119.5" {
        return json_fixture(json!({
            "indexes": [{"code":"cn-mee", "aqi":45}],
            "pollutants": [{"code":"pm2p5", "concentration":{"value":31, "unit":"μg/m3"}}]
        }));
    }
    assert!(query.contains("location=119.5%2C32.125"));
    match path {
        "/v7/weather/now" => {
            json_fixture(json!({"code":"200","updateTime":"2026-07-16T00:00Z","now":{
                "temp":"24","feelsLike":"25","text":"晴","cloud":"25","humidity":"60","dew":if token == "incomplete" { "" } else { "16" },
                "pressure":"1013","wind360":"90","windSpeed":"3","precip":"0","vis":"10"
            }}))
        }
        "/v7/weather/10d" if client == "192.0.2.9" => {
            tokio::time::sleep(Duration::from_millis(500)).await;
            plain(StatusCode::SERVICE_UNAVAILABLE, "fixture outage")
        }
        "/v7/weather/10d" => json_fixture(
            json!({"code":"200","updateTime":"2026-07-16T00:00Z","daily":[{
                "fxDate":"2026-07-16","tempMax":"31","tempMin":"20","textDay":"晴","textNight":"多云",
                "uvIndex":"5","wind360Day":"90","wind360Night":"120","windSpeedDay":"3","windSpeedNight":"2"
            }]}),
        ),
        "/v7/weather/168h" if token == "outage-hourly" => {
            plain(StatusCode::SERVICE_UNAVAILABLE, "fixture outage")
        }
        "/v7/weather/168h" => json_fixture(
            json!({"code":"200","updateTime":"2026-07-16T00:00Z","hourly":[{
                "fxTime":"2026-07-16T08:00+08:00","temp":"28","pop":"12","precip":"0.75","text":"晴",
                "cloud":"25","humidity":"60","dew":"16","pressure":"1013","wind360":"90","windSpeed":"3"
            }]}),
        ),
        "/v7/minutely/5m" if token == "boundary" => {
            let start = chrono::DateTime::parse_from_rfc3339("2026-07-16T23:55:00+08:00").unwrap();
            let minutes: Vec<_> = (0..18)
                .map(|i| {
                    json!({
                        "fxTime": (start + ChronoDuration::minutes(i * 5)).to_rfc3339(),
                        "precip": if i < 14 { "0.25" } else { "0.5" },
                    })
                })
                .collect();
            json_fixture(json!({
                "code":"200", "updateTime":"2026-07-16T15:50:37Z", "summary":"小雨",
                "minutely":minutes
            }))
        }
        "/v7/minutely/5m" if token == "missing-rain" => json_fixture(json!({
            "code":"200","updateTime":"2026-07-16T08:00+08:00","summary":"雨","minutely":[
                {"fxTime":"2026-07-16T08:05+08:00","precip":null},
                {"fxTime":"2026-07-16T08:10+08:00","precip":"1.0"}
            ]
        })),
        "/v7/minutely/5m" => json_fixture(
            json!({"code":"200","updateTime":"2026-07-16T08:00+08:00","summary":"Fixture forecast","minutely":[{"fxTime":"2026-07-16T08:05+08:00","precip":"0.20"}]}),
        ),
        _ => plain(StatusCode::NOT_FOUND, "fixture path"),
    }
}

async fn server(config: Config) -> (Listener, Listener) {
    let mock = listen(stub).await;
    let app = Arc::new(
        App::new(config)
            .unwrap()
            .with_fixture_origin(mock.origin.clone()),
    );
    let local = listen(move |request| {
        let app = app.clone();
        async move {
            app.handle(request, Some("127.0.0.1".parse().unwrap()), false)
                .await
        }
    })
    .await;
    (mock, local)
}

fn config() -> Config {
    Config::load().unwrap().with_fixture_settings(json!({
        "API":{"QWeather":{"Token":"fixture-only"},"ColorfulClouds":{"Token":null}},
        "Weather":{"Replace":["CN"]},
        "NextHour":{"Provider":"QWeather"},
    }))
}

async fn fixture_json(mut reply: reqwest::Response) -> Value {
    const MAX_JSON_BYTES: usize = 1024 * 1024;
    assert_eq!(reply.status(), StatusCode::OK);
    let mut bytes = Vec::new();
    while let Some(chunk) = reply.chunk().await.unwrap() {
        assert!(
            chunk.len() <= MAX_JSON_BYTES - bytes.len(),
            "fixture JSON exceeds 1 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).expect("invalid fixture JSON")
}

fn endpoint(server: &Listener, path: &str) -> Url {
    server.origin.join(path).unwrap()
}

#[tokio::test]
async fn site_negotiates_compression_and_preserves_head_and_vary() {
    let (_mock, local) = server(config()).await;
    let client = reqwest::Client::new();
    let url = endpoint(&local, "/modules/WeatherKit.sgmodule");
    let plain = client.get(url.clone()).send().await.unwrap();
    assert!(!plain.headers().contains_key(header::CONTENT_ENCODING));
    assert!(
        plain
            .headers()
            .get_all(header::VARY)
            .iter()
            .any(|v| v == "Accept-Encoding")
    );
    let expected = plain.bytes().await.unwrap();
    for (accept, coding) in [
        ("gzip, br, zstd", "zstd"),
        ("gzip;q=0.5, Br;q=0.75, zstd;q=0", "br"),
        ("*;q=0.2, zstd;q=0, gzip;q=1", "gzip"),
    ] {
        let response = client
            .get(url.clone())
            .header(header::ACCEPT_ENCODING, accept)
            .send()
            .await
            .unwrap();
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_ENCODING], coding);
        let vary = headers.get_all(header::VARY);
        assert!(
            vary.iter()
                .any(|v| v == "X-Forwarded-Host, X-Forwarded-Proto")
        );
        assert!(vary.iter().any(|v| v == "Accept-Encoding"));
        let head = client
            .head(url.clone())
            .header(header::ACCEPT_ENCODING, accept)
            .send()
            .await
            .unwrap();
        assert_eq!(head.headers()[header::CONTENT_ENCODING], coding);
        assert_eq!(
            head.headers()[header::CONTENT_LENGTH],
            headers[header::CONTENT_LENGTH]
        );
        assert!(head.bytes().await.unwrap().is_empty());
        let encoded = response.bytes().await.unwrap();
        assert!(encoded.len() < expected.len());
        let mut decoder: Box<dyn Read> = match coding {
            "zstd" => Box::new(zstd::Decoder::with_buffer(encoded.as_ref()).unwrap()),
            "br" => Box::new(brotli::Decompressor::new(encoded.as_ref(), 4096)),
            _ => Box::new(flate2::read::GzDecoder::new(encoded.as_ref())),
        };
        let mut decoded = Vec::new();
        decoder.read_to_end(&mut decoded).unwrap();
        assert_eq!(decoded, expected);
    }
    for accept in [
        "gzip;q=0, br;q=0, zstd;q=0",
        "identity;q=1, br;q=0.9",
        "deflate",
    ] {
        let response = client
            .get(url.clone())
            .header(header::ACCEPT_ENCODING, accept)
            .send()
            .await
            .unwrap();
        assert_eq!(response.bytes().await.unwrap(), expected);
    }
    let rejected = client
        .get(url)
        .header(header::ACCEPT_ENCODING, "*;q=0")
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::NOT_ACCEPTABLE);
}

#[tokio::test]
async fn compressed_apple_response_is_reencoded_only_after_rewrite() {
    let (_mock, local) = server(config()).await;
    let client = reqwest::Client::new();
    for (provider, encoding) in [("WeatherKit", "zstd"), ("QWeather", "gzip")] {
        let path = format!(
            "{WEATHER}?fixture=json-zstd&dataSets=currentWeather&Weather.Provider={provider}"
        );
        let response = client
            .get(endpoint(&local, &path))
            .header(header::ACCEPT_ENCODING, "gzip, identity;q=0")
            .header(header::ACCEPT_ENCODING, "zstd;q=0.5")
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers()[header::CONTENT_ENCODING], encoding);
        let bytes = response.bytes().await.unwrap();
        let data: Value = if encoding == "gzip" {
            serde_json::from_reader(flate2::read::GzDecoder::new(bytes.as_ref())).unwrap()
        } else {
            serde_json::from_reader(zstd::Decoder::with_buffer(bytes.as_ref()).unwrap()).unwrap()
        };
        let expected = if provider == "WeatherKit" {
            "Fixture Apple"
        } else {
            "和风天气"
        };
        assert_eq!(data["currentWeather"]["metadata"]["providerName"], expected);
    }
}

#[tokio::test]
async fn qweather_integer_index_is_written_to_both_flatbuffers() {
    let (_mock, local) = server(config()).await;
    for version in [2, 3] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets=airQuality&AirQuality.Current.Index.Provider=QWeather&AirQuality.Current.Pollutants.Provider=QWeather"
        );
        let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let bytes = reply.bytes().await.unwrap();
        let weather = WeatherBuffer::new(&bytes, version).unwrap();
        let air = weather.get("airQuality").unwrap().unwrap();
        assert_eq!(air["index"], 45);
    }
}

#[tokio::test]
async fn matched_unit_scale_fails_wk2_but_preserves_only_wk3_air() {
    let (_mock, local) = server(config()).await;
    for version in [2, 3] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets=airQuality,forecastNextHour&AirQuality.Current.Index.Provider=QWeather&AirQuality.Current.Pollutants.Provider=QWeather&AirQuality.Current.Pollutants.Units.Replace=HJ6332012"
        );
        let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
        if version == 2 {
            assert_eq!(reply.status(), StatusCode::INTERNAL_SERVER_ERROR);
            continue;
        }
        assert_eq!(reply.status(), StatusCode::OK);
        let bytes = reply.bytes().await.unwrap();
        let result = WeatherBuffer::new(&bytes, 3).unwrap();
        assert_eq!(
            result.get("airQuality"),
            WeatherBuffer::new(WK3, 3).unwrap().get("airQuality")
        );
        assert!(result.get("forecastNextHour").unwrap().is_some());
    }
}

#[tokio::test]
async fn missing_qweather_amount_preserves_time_slots_or_falls_back_by_protocol() {
    let (_mock, local) = server(config()).await;
    let path = format!("{WEATHER}?dataSets=forecastNextHour&API.QWeather.Token=missing-rain");
    let reply = reqwest::get(endpoint(&local, &format!("{path}&fixture=json")))
        .await
        .unwrap();
    let json = fixture_json(reply).await;
    let forecast = &json["forecastNextHour"];
    assert_eq!(forecast["minutes"].as_array().unwrap().len(), 10);
    assert_eq!(
        forecast["minutes"][0].get("precipitationIntensity"),
        Some(&Value::Null)
    );
    assert_eq!(forecast["minutes"][5]["precipitationIntensity"], 12.0);
    assert_eq!(forecast["condition"][0]["forecastToken"], "START");
    for version in [2, 3] {
        let path = path.replace("/v3/", &format!("/v{version}/"));
        let bytes = reqwest::get(endpoint(&local, &path))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let forecast = WeatherBuffer::new(&bytes, version)
            .unwrap()
            .get("forecastNextHour")
            .unwrap();
        if version == 3 {
            assert!(forecast.is_none());
        } else {
            let forecast = forecast.unwrap();
            assert_eq!(forecast["minutes"].as_array().unwrap().len(), 10);
            assert_eq!(
                forecast["minutes"][0]["precipitationIntensity"],
                crate::flat::NAN_FIELD
            );
            assert_eq!(forecast["minutes"][5]["precipitationIntensity"], 12.0);
        }
    }
}

#[tokio::test]
async fn qweather_minutes_cross_midnight_and_cap_the_timeline_and_summary() {
    let (_mock, local) = server(config()).await;
    let midnight = chrono::DateTime::parse_from_rfc3339("2026-07-17T00:00:00+08:00")
        .unwrap()
        .timestamp();
    for (version, fixture) in [(2, ""), (3, ""), (3, "&fixture=json")] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets=forecastNextHour&API.QWeather.Token=boundary{fixture}"
        );
        let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let forecast = if fixture.is_empty() {
            let bytes = reply.bytes().await.unwrap();
            WeatherBuffer::new(&bytes, version)
                .unwrap()
                .get("forecastNextHour")
                .unwrap()
                .unwrap()
        } else {
            fixture_json(reply).await["forecastNextHour"].take()
        };
        // The forecast starts at the update time, five minutes before the first sample.
        assert_eq!(forecast["forecastStart"], midnight - 600);
        assert_eq!(forecast["forecastEnd"], midnight - 600 + 85 * 60);
        let minutes = forecast["minutes"].as_array().unwrap();
        assert_eq!(minutes.len(), 85);
        for (index, minute) in minutes.iter().enumerate() {
            assert_eq!(minute["startTime"], midnight - 300 + index as i64 * 60);
        }
        assert_eq!(minutes[70]["precipitationIntensity"].as_f64(), Some(6.0));
        assert_eq!(
            forecast["summary"][0]["precipitationIntensity"].as_f64(),
            Some(3.0)
        );
    }
}

#[tokio::test]
async fn hourly_outage_preserves_apple_json_while_other_products_update() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?fixture=partial&dataSets=currentWeather,forecastHourly,forecastNextHour&Weather.Provider=QWeather"
    );
    for (token, provider, temperature) in [
        ("fixture-only", "和风天气", 28.0),
        ("outage-hourly", "Apple", 15.0),
    ] {
        let url = endpoint(&local, &format!("{path}&API.QWeather.Token={token}"));
        let reply = reqwest::get(url).await.unwrap();
        let weather = fixture_json(reply).await;
        let hourly = &weather["forecastHourly"];
        assert_eq!(hourly["metadata"]["providerName"], provider);
        assert_eq!(
            hourly["hours"][0]["temperature"].as_f64(),
            Some(temperature)
        );
        assert_eq!(hourly["hours"][1]["temperature"], 16);
        assert_eq!(
            weather["currentWeather"]["temperature"].as_f64(),
            Some(24.0)
        );
        assert_eq!(
            weather["forecastNextHour"]["minutes"]
                .as_array()
                .unwrap()
                .len(),
            5
        );
    }
}

#[tokio::test]
async fn qweather_history_without_conversion_callback_preserves_wk3_air() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?fixture=air-history&dataSets=airQuality&AirQuality.Current.Index.Provider=WeatherKit&AirQuality.Current.Pollutants.Provider=WeatherKit&AirQuality.Comparison.Yesterday.IndexProvider=QWeather"
    );
    let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
    let document = fixture_json(reply).await;
    assert_eq!(document["airQuality"]["previousDayComparison"], "UNKNOWN");
    assert_eq!(document["airQuality"]["index"], 72);
}

#[tokio::test]
async fn qweather_alerts_open_apple_details_even_when_enrichment_is_unavailable() {
    let (_mock, local) = server(config()).await;
    let client = reqwest::Client::new();
    for (version, fixture, id) in [
        (2, "outage", "outage-101010100"),
        (3, "empty", "empty-101010100"),
        (3, "no-summary", "test-101010100"),
        (3, "json", "test-101010100"),
    ] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets=weatherAlerts&alertFixture={fixture}"
        );
        let reply = client.get(endpoint(&local, &path)).send().await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let alerts: Value = if fixture == "json" {
            fixture_json(reply).await["weatherAlerts"].take()
        } else {
            let bytes = reply.bytes().await.unwrap();
            WeatherBuffer::new(&bytes, version)
                .unwrap()
                .get("weatherAlerts")
                .unwrap()
                .unwrap()
        };
        assert_eq!(
            alerts["detailsUrl"],
            format!("{APPLE_ALERT_PAGE}?ids={id}&lang=zh-CN&party=qweather"),
            "{fixture}"
        );
        assert_eq!(
            alerts["metadata"]["attributionUrl"],
            format!("https://www.qweather.com/severe-weather/{id}.html?from=AppleWeatherService")
        );
        match fixture {
            "no-summary" => assert_eq!(alerts["alerts"], json!([])),
            "json" => assert_eq!(alerts["alerts"][0]["description"], "暴雨橙色预警"),
            _ => assert_eq!(alerts["alerts"][0]["description"], "暴雨"),
        }

        let path = format!("/api/v1/weatherAlerts?lang=zh-CN&ids={id}");
        let reply = client.get(endpoint(&local, &path)).send().await.unwrap();
        assert_eq!(reply.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        let details = fixture_json(reply).await;
        if id == "test-101010100" {
            assert_eq!(details[0]["description"], "暴雨橙色预警");
            assert_eq!(details[0]["issuedTime"], "2026-01-01T06:30:00.000Z");
            assert_eq!(details[0]["messages"][0]["text"], "请远离河道。");
        } else {
            assert_eq!(details, json!([]));
        }
    }
}

#[tokio::test]
async fn caiyun_token_precedence_is_request_then_server_then_upstream_default() {
    for (server_token, request_token, expected) in [
        (Some("server-only"), "fixture-only", 24.0),
        (Some("fixture-only"), "", 24.0),
        (Some(""), "", 25.0),
        (None, "", 25.0),
    ] {
        let settings = config().with_fixture_settings(json!({
            "API": {"ColorfulClouds": {"Token": server_token}}
        }));
        let (_mock, local) = server(settings).await;
        let path = format!(
            "{WEATHER}?fixture=json&dataSets=currentWeather&country=CN&API.ColorfulClouds.Token={request_token}"
        );
        let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
        let data = fixture_json(reply).await;
        assert_eq!(
            data["currentWeather"]["temperature"].as_f64(),
            Some(expected)
        );
    }
}

#[tokio::test]
async fn caiyun_v3_cap_alerts_are_converted_and_keep_apple_details() {
    let config =
        config().with_fixture_settings(json!({"WeatherAlerts":{"Provider":"ColorfulCloudsV3CAP"}}));
    let (_mock, local) = server(config).await;
    let path = format!(
        "{WEATHER}?dataSets=weatherAlerts&alertFixture=json&WeatherAlerts.Provider=ColorfulCloudsV3CAP&API.ColorfulClouds.Token=fixture-only"
    );
    let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
    let data = fixture_json(reply).await;
    let alerts = &data["weatherAlerts"];
    assert_eq!(
        alerts["detailsUrl"],
        format!("{APPLE_ALERT_PAGE}?ids=32.125,119.5&lang=zh-CN&party=ColorfulClouds")
    );
    assert_eq!(alerts["alerts"][0]["areaName"], "南京市");
    assert_eq!(alerts["alerts"][0]["areaId"], "101190101");
    assert_eq!(alerts["alerts"][0]["severity"], "MINOR");
    assert_eq!(alerts["alerts"][0]["certainty"], "LIKELY");
    assert_eq!(alerts["alerts"][0]["urgency"], "EXPECTED");
    assert_eq!(alerts["alerts"][0]["phenomenon"], "Met");
}

#[tokio::test]
async fn site_modules_and_provider_logos_use_the_same_public_origin() {
    let clients = [
        ("shadowrocket", "srmodule"),
        ("loon", "lpx"),
        ("surge", "sgmodule"),
        ("egern", "yaml"),
        ("stash", "stoverride"),
    ];
    let mut direct = config();
    direct.public_origin = None;
    direct.trust_proxy = false;
    let proxied_config = || {
        let mut settings = config();
        settings.public_origin = None;
        settings.trust_proxy = true;
        settings.trusted_proxy_ips = Some(["127.0.0.1".parse().unwrap()].into());
        settings
    };
    let mut pinned = proxied_config();
    pinned.public_origin = Some(Url::parse("https://configured.example:9443").unwrap());
    let (_mock, local) = server(direct).await;
    let (_mock_proxy, proxy) = server(proxied_config()).await;
    let (_mock_pinned, configured) = server(pinned).await;
    let client = reqwest::Client::new();
    let mut previous_qr = Bytes::new();
    for (instance, host, forwarded, origin) in [
        (
            &local,
            "module.example:8080",
            "public.example:8443",
            "http://module.example:8080",
        ),
        (
            &local,
            "[::1]:9000",
            "public.example:8443",
            "http://[::1]:9000",
        ),
        (
            &proxy,
            "module.example:8080",
            "public.example:8443, ignored.example",
            "https://public.example:8443",
        ),
        (
            &proxy,
            "module.example:8080",
            "user@ignored.example",
            "https://module.example:8080",
        ),
        (
            &configured,
            "module.example:8080",
            "public.example:8443",
            "https://configured.example:9443",
        ),
    ] {
        let request = |path: &str| {
            client
                .get(endpoint(instance, path))
                .header(header::HOST, host)
                .header("x-forwarded-host", forwarded)
                .header("x-forwarded-proto", "https")
        };
        let get = |path: &str| {
            let request = request(path);
            async move {
                let reply = request.send().await.unwrap();
                assert_eq!(reply.status(), StatusCode::OK);
                assert_eq!(
                    reply.headers()[header::VARY],
                    "X-Forwarded-Host, X-Forwarded-Proto"
                );
                reply
            }
        };
        let home = get("/").await.text().await.unwrap();
        let markdown = get("/index.md").await.text().await.unwrap();
        let llms = get("/llms.txt").await.text().await.unwrap();
        assert!(llms.contains(&format!("{origin}/index.md")));
        let mut images = home.split("data:image/png;base64,").skip(1);
        for (id, extension) in clients {
            let path = format!("/modules/WeatherKit.{extension}");
            let link = format!("{origin}{path}");
            let encoded = url::form_urlencoded::byte_serialize(link.as_bytes()).collect::<String>();
            for page in [&home, &markdown] {
                assert!(page.contains(&link));
                assert!(page.contains(&encoded));
                assert!(!page.contains("@@origin@@"));
                assert!(!page.contains("@@encodedOrigin@@"));
            }
            assert!(llms.contains(&link));
            let module = get(&path).await.text().await.unwrap();
            assert!(module.contains(&format!("{origin}/api/")));
            assert!(!module.contains("@@origin@@"));
            let qr = get(&format!("/assets/qr/{id}.png")).await;
            assert_eq!(qr.headers()[header::CONTENT_TYPE], "image/png");
            let qr = qr.bytes().await.unwrap();
            let inline = images.next().unwrap().split('"').next().unwrap();
            let encoded_qr =
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &qr);
            assert_eq!(inline, encoded_qr);
            if id == "surge" {
                assert_ne!(qr, previous_qr);
                previous_qr = qr;
            }
        }
        assert!(images.next().is_none());

        for (version, fixture, logo_version) in [(2, "", 2), (3, "", 3), (3, "&fixture=json", 2)] {
            let path = format!(
                "/weatherkit.apple.com/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets=currentWeather&Weather.Provider=ColorfulClouds&API.ColorfulClouds.Token=fixture-only{fixture}"
            );
            let reply = request(&path).send().await.unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            let current = if fixture.is_empty() {
                let bytes = reply.bytes().await.unwrap();
                WeatherBuffer::new(&bytes, version)
                    .unwrap()
                    .get("currentWeather")
                    .unwrap()
                    .unwrap()
            } else {
                fixture_json(reply).await["currentWeather"].take()
            };
            assert_eq!(
                current["metadata"]["providerLogo"],
                format!("{origin}/assets/providers/v{logo_version}/ColorfulClouds.png")
            );
        }
    }
    for version in [2, 3] {
        for name in ["ColorfulClouds", "WAQI", "WeatherOL"] {
            let path = format!("/assets/providers/v{version}/{name}.png");
            let reply = client.get(endpoint(&local, &path)).send().await.unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            assert_eq!(reply.headers()[header::CONTENT_TYPE], "image/png");
            assert!(
                reply
                    .bytes()
                    .await
                    .unwrap()
                    .starts_with(b"\x89PNG\r\n\x1a\n")
            );
        }
    }
    let api = client
        .get(endpoint(
            &local,
            "/api/v1/availability/en-US/32.125/119.5?dataSets=currentWeather",
        ))
        .header(reqwest::header::HOST, "module.example:8080")
        .send()
        .await
        .unwrap();
    assert_eq!(api.status(), StatusCode::OK);
    let missing = client
        .get(endpoint(&local, "/"))
        .header(header::HOST, "user@invalid.example")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn coordinate_alert_details_support_plain_and_encoded_commas() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?dataSets=weatherAlerts&alertFixture=json&WeatherAlerts.Provider=QWeather"
    );
    let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
    let data = fixture_json(reply).await;
    assert_eq!(
        data["weatherAlerts"]["detailsUrl"],
        format!("{APPLE_ALERT_PAGE}?ids=32.125,119.5&lang=zh-CN&party=QWeather"),
    );
    for id in ["32.125,119.5", "32.125%2C119.5", "32.125%2c119.5"] {
        let path =
            format!("/api/v1/weatherAlerts?ids={id}&lang=zh-CN&WeatherAlerts.Provider=QWeather");
        let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
        let data = fixture_json(reply).await;
        assert_eq!(data[0]["description"], "暴雨橙色预警");
    }
}

#[tokio::test]
async fn incomplete_caiyun_products_follow_the_protocol_fallbacks() {
    let (_mock, local) = server(config()).await;
    for (version, original) in [(2, WK2), (3, WK3)] {
        for product in ["currentWeather", "forecastNextHour"] {
            let path = format!(
                "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets={product}&Weather.Provider=ColorfulClouds&NextHour.Provider=ColorfulClouds&API.ColorfulClouds.Token=incomplete"
            );
            let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
            if version == 2 && product == "currentWeather" {
                assert_eq!(reply.status(), StatusCode::INTERNAL_SERVER_ERROR);
                assert_eq!(reply.text().await.unwrap(), "Internal Server Error");
            } else {
                assert_eq!(reply.status(), StatusCode::OK);
                assert_eq!(reply.bytes().await.unwrap(), original);
            }
        }
    }
}

#[tokio::test]
async fn partial_caiyun_values_clear_matching_fields_and_keep_missing_concentrations() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?fixture=partial&dataSets=forecastHourly,forecastNextHour,airQuality&country=CN&NextHour.Provider=ColorfulClouds&API.ColorfulClouds.Token=partial"
    );
    let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
    let doc = fixture_json(reply).await;
    let hours = &doc["forecastHourly"]["hours"];
    assert_eq!(hours[0]["temperature"], 26);
    assert!(hours[0].get("precipitationChance").is_none());
    assert!(hours[0].get("precipitationAmount").is_none());
    assert_eq!(hours[1]["precipitationChance"], 80);
    let forecast = &doc["forecastNextHour"];
    assert_eq!(forecast["minutes"].as_array().unwrap().len(), 85);
    assert_eq!(forecast["forecastEnd"], 1784160000 - 60 + 85 * 60);
    assert_eq!(forecast["minutes"][29]["precipitationChance"], 50);
    assert!(forecast["minutes"][30].get("precipitationChance").is_none());
    assert_eq!(
        forecast["summary"][0].get("precipitationChance"),
        Some(&Value::Null)
    );
    let air = &doc["airQuality"];
    assert_eq!(air["scale"], "EU.EAQI");
    assert_eq!(air["categoryIndex"], 1);
    let pollutants = air["pollutants"].as_array().unwrap();
    assert_eq!(pollutants.len(), 2);
    assert!(
        pollutants
            .iter()
            .all(|p| p["amount"].as_f64() == Some(-1.0))
    );
}

#[tokio::test]
async fn short_caiyun_probabilities_encode_zero_in_wk2_and_skip_only_minutes_in_wk3() {
    let (_mock, local) = server(config()).await;
    for version in [2, 3] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets=forecastNextHour,airQuality&country=CN&NextHour.Provider=ColorfulClouds&API.ColorfulClouds.Token=partial"
        );
        let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
        let bytes = reply.bytes().await.unwrap();
        let weather = WeatherBuffer::new(&bytes, version).unwrap();
        assert_eq!(
            weather.get("airQuality").unwrap().unwrap()["scale"],
            "EU.EAQI"
        );
        let forecast = weather.get("forecastNextHour").unwrap();
        if version == 2 {
            let forecast = forecast.unwrap();
            assert_eq!(forecast["minutes"][29]["precipitationChance"], 50);
            assert_eq!(forecast["summary"][0]["precipitationChance"], 0);
        } else {
            assert!(forecast.is_none());
        }
    }
}

#[tokio::test]
async fn blank_qweather_dew_point_is_null_in_json_and_preserves_only_wk3_current_weather() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?dataSets=currentWeather&Weather.Provider=QWeather&API.QWeather.Token=incomplete"
    );
    let reply = reqwest::get(endpoint(&local, &format!("{path}&fixture=json")))
        .await
        .unwrap();
    let doc = fixture_json(reply).await;
    assert_eq!(doc["currentWeather"]["temperature"].as_f64(), Some(24.0));
    assert_eq!(
        doc["currentWeather"].get("temperatureDewPoint"),
        Some(&Value::Null)
    );
    let path = path.replace("currentWeather", "currentWeather,forecastNextHour");
    let reply = reqwest::get(endpoint(&local, &path)).await.unwrap();
    let bytes = reply.bytes().await.unwrap();
    let result = WeatherBuffer::new(&bytes, 3).unwrap();
    let original = WeatherBuffer::new(WK3, 3).unwrap();
    assert_eq!(result.get("currentWeather"), original.get("currentWeather"));
    assert!(result.get("forecastNextHour").unwrap().is_some());
}

#[tokio::test]
async fn wk2_wk3_and_json_replace_independently_with_numeric_coordinates() {
    let (_mock, local) = server(config()).await;
    let client = reqwest::Client::new();
    for version in [2, 3] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?fixture=local-day&dataSets={FIELDS}&Weather.Provider=QWeather"
        );
        let path = if version == 2 {
            let reply = client
                .get(endpoint(&local, &path))
                .header(header::AUTHORIZATION, "Bearer fixture-only")
                .header(header::COOKIE, "fixture=1")
                .send()
                .await
                .unwrap();
            assert_eq!(reply.status(), StatusCode::INTERNAL_SERVER_ERROR);
            path.replace(FIELDS, "currentWeather,forecastNextHour")
        } else {
            path
        };
        let reply = client
            .get(endpoint(&local, &path))
            .header(header::AUTHORIZATION, "Bearer fixture-only")
            .header(header::COOKIE, "fixture=1")
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let bytes = reply.bytes().await.unwrap();
        let buffer = WeatherBuffer::new(&bytes, version).unwrap();
        let get = |name| buffer.get(name).unwrap().unwrap();
        let current = get("currentWeather");
        assert_eq!(current["temperature"].as_f64(), Some(24.0));
        for name in if version == 3 {
            FIELDS
        } else {
            "currentWeather,forecastNextHour"
        }
        .split(',')
        {
            let metadata = &get(name)["metadata"];
            assert_eq!(metadata["providerName"], "和风天气", "{name}");
            assert_eq!(metadata["latitude"].as_f64(), Some(32.125));
            assert_eq!(metadata["longitude"].as_f64(), Some(119.5));
        }
        let minutes = get("forecastNextHour");
        assert_eq!(minutes["minutes"].as_array().unwrap().len(), 5);
        assert!(
            (minutes["minutes"][0]["precipitationIntensity"]
                .as_f64()
                .unwrap()
                - 2.4)
                .abs()
                < 1e-5
        );
        if version == 3 {
            assert_eq!(get("forecastDaily")["days"][0]["moonPhase"], "UNKNOWN");
            assert_eq!(
                get("forecastDaily")["days"][0]["temperatureMax"].as_f64(),
                Some(31.0)
            );
            assert_eq!(
                get("forecastHourly")["hours"][0]["temperature"].as_f64(),
                Some(28.0)
            );
            assert_eq!(
                get("forecastHourly")["hours"][0]["precipitationAmount"]["expected"].as_f64(),
                Some(0.75)
            );
        }
    }
    let path = format!("{WEATHER}?fixture=json&dataSets=currentWeather&Weather.Provider=QWeather");
    let reply = client.get(endpoint(&local, &path)).send().await.unwrap();
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
    for key in [
        header::ETAG,
        header::LAST_MODIFIED,
        header::CONTENT_ENCODING,
    ] {
        assert!(!reply.headers().contains_key(key));
    }
    let data = fixture_json(reply).await;
    assert_eq!(
        data["currentWeather"]["metadata"]["providerName"],
        "和风天气"
    );
    assert_eq!(data["currentWeather"]["futureField"], json!([3, 4]));
    assert_eq!(data["opaqueRoot"]["test"], 123);
    let path =
        format!("{WEATHER}?fixture=json&dataSets=currentWeather&Weather.Provider=WeatherKit");
    let reply = client.get(endpoint(&local, &path)).send().await.unwrap();
    assert_eq!(reply.headers()[header::CONTENT_ENCODING], "gzip");
    assert_eq!(reply.headers()[header::ETAG], "\"fixture\"");
}

#[tokio::test]
async fn forwards_binary_and_apple_auth_without_config_or_hop_headers() {
    let mut config = config();
    config.trust_proxy = true;
    let (_mock, local) = server(config).await;
    let client = reqwest::Client::new();
    let path = "/weatherkit.apple.com/echo?timezone=Asia%2FShanghai&a=1&Weather.Provider=QWeather&a=2&endpoint=other";
    let data = [0, 255, 10, 14, 127];
    let reply = client
        .post(endpoint(&local, path))
        .header(header::AUTHORIZATION, "Bearer fixture-only")
        .header(header::COOKIE, "fixture=1")
        .header("cf-connecting-ip", "::ffff:192.0.2.3")
        .header("x-forwarded-for", "192.0.2.4, 192.0.2.5")
        .header("$argument", "Weather.Provider=WeatherKit")
        .body(data.to_vec())
        .send()
        .await
        .unwrap();
    assert!(!reply.headers().contains_key("x-hop"));
    assert_eq!(reply.bytes().await.unwrap().as_ref(), &data);

    let path =
        format!("{WEATHER}?dataSets=currentWeather&Weather.Provider=WeatherKit&endpoint=127.0.0.1");
    let reply = client.get(endpoint(&local, &path)).send().await.unwrap();
    assert_eq!(reply.bytes().await.unwrap().as_ref(), WK3);
    let path = format!("{WEATHER}?API.QWeather.Host=unlisted.example");
    assert_eq!(
        client
            .get(endpoint(&local, &path))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let reply = client
        .get(endpoint(&local, "/api/v1/availability/en-US/32.125/119.5"))
        .send()
        .await
        .unwrap();
    let data = fixture_json(reply).await;
    let values = data.as_array().unwrap();
    assert_eq!(
        &values[..4],
        &json!(["old","currentWeather",{"version":7},"airQuality"])
            .as_array()
            .unwrap()[..]
    );
}

#[tokio::test]
async fn concurrency_and_timeout_release_permit() {
    let mut config = config();
    config.concurrent_requests = 16;
    config.concurrent_upstreams = 1;
    config.upstream_timeout = Duration::from_millis(200);
    let (_mock, local) = server(config).await;
    let client = reqwest::Client::new();
    let slow = client.get(endpoint(&local, "/weatherkit.apple.com/slow"));
    let request = tokio::spawn(async move { slow.send().await.unwrap() });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let probe = || client.get(endpoint(&local, "/weatherkit.apple.com/health"));
    let rejected = probe().send().await.unwrap();
    assert_eq!(rejected.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        request.await.unwrap().status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(probe().send().await.unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn keeps_an_unavailable_product_while_rewriting_other_products() {
    let mut config = config();
    config.trust_proxy = true;
    config.upstream_timeout = Duration::from_millis(250);
    let (_mock, local) = server(config).await;
    let path = format!("{WEATHER}?timezone=UTC&dataSets={FIELDS}&Weather.Provider=QWeather");
    let bytes = reqwest::Client::new()
        .get(endpoint(&local, &path))
        .header("cf-connecting-ip", "192.0.2.9")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let original = WeatherBuffer::new(WK3, 3).unwrap();
    let result = WeatherBuffer::new(&bytes, 3).unwrap();
    assert_eq!(result.get("forecastDaily"), original.get("forecastDaily"));
    assert_eq!(
        result.get("currentWeather").unwrap().unwrap()["metadata"]["providerName"],
        "和风天气"
    );
    assert_eq!(
        result.get("forecastHourly").unwrap().unwrap()["hours"][0]["temperature"].as_f64(),
        Some(28.0)
    );
    assert!(result.get("forecastNextHour").unwrap().is_some());
}

#[tokio::test]
async fn limit_applies_to_decoded_upstream_payload() {
    let mut config = config();
    config.max_response = 256;
    let (_mock, local) = server(config).await;
    for path in [
        "/weatherkit.apple.com/oversized",
        "/weatherkit.apple.com/oversized-zstd",
    ] {
        let reply = reqwest::get(endpoint(&local, path)).await.unwrap();
        assert_eq!(reply.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}

#[tokio::test]
#[ignore = "optional optimized benchmark bridge to a loopback fixture"]
async fn benchmark_proxy_listener() {
    let bind = |name: &str| std::env::var(name).unwrap().parse::<u16>().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", bind("WEATHERKIT_BENCH_PORT")))
        .await
        .unwrap();
    eprintln!(
        "WeatherKit listening on http://{}",
        listener.local_addr().unwrap()
    );
    let origin = Url::parse(&format!(
        "http://127.0.0.1:{}",
        bind("WEATHERKIT_BENCH_UPSTREAM_PORT")
    ))
    .unwrap();
    let application = Arc::new(
        App::new(Config::load().unwrap())
            .unwrap()
            .with_fixture_origin(origin),
    );
    loop {
        let (stream, peer) = listener.accept().await.unwrap();
        let app = application.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let app = app.clone();
                async move { Ok::<_, Infallible>(app.handle(request, Some(peer.ip()), false).await) }
            });
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}
