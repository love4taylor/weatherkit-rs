use crate::{
    app::App,
    config::{ClientIpHeader, Config},
    flat::WeatherBuffer,
    providers::DEFAULT_CAIYUN_TOKEN,
    reply::{Reply, body, plain},
    upstream::{Target, Upstream},
};
use bytes::Bytes;
use chrono::{Duration as ChronoDuration, Local, TimeZone};
use flate2::{Compression, write::GzEncoder};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Request, Response, StatusCode, Uri, body::Incoming, header, http::request::Builder,
    server::conn::http1, service::service_fn,
};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioIo},
};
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
// Root offset, empty vtable and a table with no weather products.
const EMPTY_WEATHER: &[u8] = &[8, 0, 0, 0, 4, 0, 4, 0, 4, 0, 0, 0];
const WEATHER: &str = "/api/v3/weather/zh-Hans-CN/32.125/119.5";
const FIELDS: &str = "currentWeather,forecastDaily,forecastHourly,forecastNextHour";
const FLAT: &str = "application/vnd.apple.flatbuffer;messageType=WK3.Weather";
const APPLE_ALERT_PAGE: &str = "https://weatherkit.apple.com/alertDetails/index.html";

#[test]
fn listener_and_upstream_prefer_hybrid_tls_with_classical_fallback() {
    use tokio_rustls::rustls::NamedGroup;

    let provider = crate::tls_provider();
    assert_eq!(provider.kx_groups[0].name(), NamedGroup::X25519MLKEM768);
    assert!(
        provider
            .kx_groups
            .iter()
            .any(|group| group.name() == NamedGroup::X25519)
    );
}

struct Listener {
    origin: Url,
    client: Client<HttpConnector, Full<Bytes>>,
    task: JoinHandle<()>,
}

impl Listener {
    fn uri(&self, path: &str) -> Uri {
        self.origin.join(path).unwrap().as_str().parse().unwrap()
    }

    async fn get(&self, path: &str) -> Response<Incoming> {
        self.client.get(self.uri(path)).await.unwrap()
    }

    async fn send(&self, request: Builder) -> Response<Incoming> {
        self.client
            .request(request.body(Full::default()).unwrap())
            .await
            .unwrap()
    }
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
        client: Client::builder(TokioExecutor::new()).build_http(),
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
    assert_eq!(parts.headers["sec-fetch-mode"], "cors");
    if domain == "weatherkit.apple.com" {
        if query.contains("fixture=apple-index") {
            return json_fixture(json!({"airQuality":{
                "metadata":{}, "scale":"HJ6332012.1", "categoryIndex":4, "index":120,
                "pollutants":[{"pollutantType":"PM2_5","units":"MICROGRAMS_PER_CUBIC_METER","amount":25}]
            }}));
        }
        if query.contains("fixture=unnamed-air") {
            return json_fixture(json!({"airQuality":{
                "metadata":{}, "scale":"HJ6332012.1", "previousDayComparison":"SAME"
            }}));
        }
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
        if query.contains("fixture=air-metadata") {
            let (version, original) = if path.starts_with("/api/v2/") {
                (2, WK2)
            } else {
                (3, WK3)
            };
            let updates =
                json!({"airQuality": {"metadata": {"providerName": "Apple"}, "pollutants": []}});
            let bytes = WeatherBuffer::new(original, version)
                .unwrap()
                .overlay(updates.as_object().unwrap(), 100_000)
                .unwrap();
            return body(
                StatusCode::OK,
                "application/vnd.apple.flatbuffer",
                bytes.into(),
            );
        }
        if query.contains("fixture=logos") {
            return json_fixture(json!({
                "airQuality": {
                    "metadata": {"providerName": "QWeather", "providerLogo": "https://weatherkit.apple.com/assets/v2/QWeather.png"},
                    "pollutants": [{"pollutantType": "PM2_5", "amount": 25, "units": "MICROGRAMS_PER_CUBIC_METER"}],
                    "scale": "EPA_NowCast.1", "previousDayComparison": "SAME"
                },
                "weatherAlerts": {
                    "metadata": {"providerName": "ColorfulClouds"},
                    "detailsUrl": "https://www.qweather.com/severe-weather/test-101010100.html?from=AppleWeatherService",
                    "alerts": []
                }
            }));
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
        if path == "/redirect" {
            assert_eq!(parts.headers[header::ACCEPT], "*/*");
            assert_eq!(parts.headers[header::ACCEPT_LANGUAGE], "*");
            assert_eq!(parts.headers[header::USER_AGENT], env!("CARGO_PKG_NAME"));
            assert_eq!(
                parts.headers[header::ACCEPT_ENCODING],
                "br, gzip, deflate, zstd"
            );
            let mut reply = plain(StatusCode::TEMPORARY_REDIRECT, "redirect");
            reply
                .headers_mut()
                .insert(header::LOCATION, "/health".parse().unwrap());
            return reply;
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
            assert_eq!(parts.headers[header::ACCEPT], "application/octet-stream");
            assert_eq!(parts.headers[header::ACCEPT_LANGUAGE], "zh-CN, en;q=0.5");
            assert_eq!(parts.headers[header::ACCEPT_ENCODING], "gzip, identity");
            assert_eq!(parts.headers[header::PRAGMA], "no-cache");
            assert_eq!(parts.headers[header::CACHE_CONTROL], "no-cache");
            assert_eq!(parts.headers[header::USER_AGENT], "fixture-client");
            assert_eq!(parts.headers[header::AUTHORIZATION], "Bearer fixture-only");
            assert_eq!(parts.headers[header::COOKIE], "fixture=1; second=2");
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
        let fixture = if query.contains("fixture=empty-weather") {
            EMPTY_WEATHER
        } else {
            fixture
        };
        return body(StatusCode::OK, content_type, Bytes::from_static(fixture));
    }

    if domain == "www.qweather.com" {
        assert_eq!(query, "from=AppleWeatherService");
        assert!(parts.headers.get(header::AUTHORIZATION).is_none());
        assert!(!parts.headers.contains_key(header::COOKIE));
        assert_eq!(
            parts.headers[header::ACCEPT],
            "text/html,application/xhtml+xml"
        );
        assert_eq!(parts.headers[header::REFERER], "https://www.qweather.com/");
        assert_eq!(parts.headers["x-forwarded-for"], "127.0.0.1");
        assert_eq!(parts.headers["x-real-ip"], "127.0.0.1");
        if path == "/severe-weather/ua-101010100.html" {
            assert_eq!(parts.headers[header::USER_AGENT], "fixture-client");
            assert_eq!(parts.headers[header::ACCEPT_LANGUAGE], "zh-Hans");
        } else {
            assert_eq!(parts.headers[header::USER_AGENT], env!("CARGO_PKG_NAME"));
            assert_eq!(parts.headers[header::ACCEPT_LANGUAGE], "zh-CN");
        }
        return match path {
            "/severe-weather/outage-101010100.html" => {
                plain(StatusCode::SERVICE_UNAVAILABLE, "fixture outage")
            }
            "/severe-weather/empty-101010100.html" => {
                body(StatusCode::OK, "text/html", "<title>无预警</title>".into())
            }
            "/severe-weather/test-101010100.html" | "/severe-weather/ua-101010100.html" => body(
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

    assert_eq!(parts.headers[header::USER_AGENT], env!("CARGO_PKG_NAME"));
    if domain == "api.caiyunapp.com" {
        if path == format!("/v2.6/{DEFAULT_CAIYUN_TOKEN}/119.5,32.125/hourly") {
            return plain(
                StatusCode::SERVICE_UNAVAILABLE,
                "fixture history unavailable",
            );
        }
        if let Some((token @ ("partial" | "empty-history"), product)) = path
            .strip_prefix("/v2.6/")
            .and_then(|path| path.split_once("/119.5,32.125/"))
        {
            if product == "hourly" && query.split('&').any(|part| part == "hourlysteps=1") {
                let hourly = if token == "empty-history" {
                    json!({"status":"ok","air_quality":{"aqi":[]}})
                } else {
                    json!({"status":"error"})
                };
                return json_fixture(json!({"status":"ok","result":{"hourly":hourly}}));
            }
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
        if let Some((token @ ("no-today" | "invalid-history"), product)) = path
            .strip_prefix("/v2.6/")
            .and_then(|path| path.split_once("/119.5,32.125/"))
        {
            if product == "realtime" {
                return json_fixture(json!({"status":"failed"}));
            }
            assert_eq!(product, "hourly");
            let mut history = json!({"status":"ok","result":{"hourly":{
                "status":"ok","air_quality":{"aqi":[{"value":{"usa":35,"chn":20}}]}
            }}});
            if token == "invalid-history" {
                history["location"] = Value::Null;
            }
            return json_fixture(history);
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
        let mut location = json!([32.125, 119.5]);
        let (temperature, reported) =
            if path == format!("/v2.6/{DEFAULT_CAIYUN_TOKEN}/119.5,32.125/realtime") {
                (25, json!(1784160000))
            } else if path == "/v2.6/fractional-time/119.5,32.125/realtime" {
                (26, json!(1784160000.125))
            } else if path == "/v2.6/string-location/119.5,32.125/realtime" {
                location = json!(["31", "118"]);
                (26, json!(1784160000))
            } else {
                assert_eq!(path, "/v2.6/fixture-only/119.5,32.125/realtime");
                (24, json!(1784160000))
            };
        return json_fixture(json!({
            "status":"ok", "location":location, "result":{
                "server_time":reported, "realtime":{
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
    assert_eq!(domain, "api.qweather.com");
    assert!(parts.headers.get(header::AUTHORIZATION).is_none());
    assert!(parts.headers.get(header::COOKIE).is_none());
    let token = &parts.headers["x-qw-api-key"];
    assert!(matches!(
        token.to_str().unwrap(),
        "fixture-only"
            | "incomplete"
            | "missing-rain"
            | "boundary"
            | "outage-hourly"
            | "missing-indexes"
            | "numeric-code"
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
        if token == "missing-indexes" {
            return json_fixture(json!({"pollutants":[]}));
        }
        return json_fixture(json!({
            "indexes": [{"code":"cn-mee", "aqi":45}],
            "pollutants": [{"code":"pm2p5", "concentration":{"value":31, "unit":"μg/m3"}}]
        }));
    }
    assert!(query.contains("location=119.5%2C32.125"));
    match path {
        "/v7/weather/now" => {
            let code = if token == "numeric-code" {
                json!(200)
            } else {
                json!("200")
            };
            json_fixture(json!({"code":code,"updateTime":"2026-07-16T00:00Z","now":{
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
    let local = app_listener(config, &mock).await;
    (mock, local)
}

async fn app_listener(config: Config, mock: &Listener) -> Listener {
    let app = Arc::new(
        App::new(config)
            .unwrap()
            .with_fixture_origin(mock.origin.clone()),
    );
    listen(move |request| {
        let app = app.clone();
        async move {
            app.handle(request, Some("127.0.0.1".parse().unwrap()), false)
                .await
        }
    })
    .await
}

fn config() -> Config {
    Config::load().unwrap().with_fixture_settings(json!({
        "API":{"QWeather":{"Token":"fixture-only"},"ColorfulClouds":{"Token":null}},
        "Weather":{"Replace":["CN"]},
        "NextHour":{"Provider":"QWeather"},
    }))
}

async fn fixture_bytes(reply: Response<Incoming>) -> Bytes {
    reply.into_body().collect().await.unwrap().to_bytes()
}

async fn fixture_text(reply: Response<Incoming>) -> String {
    String::from_utf8(fixture_bytes(reply).await.to_vec()).unwrap()
}

async fn fixture_json(reply: Response<Incoming>) -> Value {
    const MAX_JSON_BYTES: usize = 1024 * 1024;
    assert_eq!(reply.status(), StatusCode::OK);
    let bytes = Limited::new(reply.into_body(), MAX_JSON_BYTES)
        .collect()
        .await
        .expect("invalid or oversized fixture JSON")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("invalid fixture JSON")
}

#[tokio::test]
async fn site_negotiates_compression_and_preserves_head_and_vary() {
    let (_mock, local) = server(config()).await;
    let url = local.uri("/modules/WeatherKit.sgmodule");
    let plain = local.send(Request::get(url.clone())).await;
    assert!(!plain.headers().contains_key(header::CONTENT_ENCODING));
    assert!(
        plain
            .headers()
            .get_all(header::VARY)
            .iter()
            .any(|v| v == "Accept-Encoding")
    );
    let expected = fixture_bytes(plain).await;
    for (accept, coding) in [
        ("gzip, br, zstd", "zstd"),
        ("gzip;q=0.5, Br;q=0.75, zstd;q=0", "br"),
        ("*;q=0.2, zstd;q=0, gzip;q=1", "gzip"),
    ] {
        let response = local
            .send(Request::get(url.clone()).header(header::ACCEPT_ENCODING, accept))
            .await;
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_ENCODING], coding);
        let vary = headers.get_all(header::VARY);
        assert!(
            vary.iter()
                .any(|v| v == "X-Forwarded-Host, X-Forwarded-Proto")
        );
        assert!(vary.iter().any(|v| v == "Accept-Encoding"));
        let head = local
            .send(Request::head(url.clone()).header(header::ACCEPT_ENCODING, accept))
            .await;
        assert_eq!(head.headers()[header::CONTENT_ENCODING], coding);
        assert_eq!(
            head.headers()[header::CONTENT_LENGTH],
            headers[header::CONTENT_LENGTH]
        );
        assert!(fixture_bytes(head).await.is_empty());
        let encoded = fixture_bytes(response).await;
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
        let response = local
            .send(Request::get(url.clone()).header(header::ACCEPT_ENCODING, accept))
            .await;
        assert_eq!(fixture_bytes(response).await, expected);
    }
    let rejected = local
        .send(Request::get(url).header(header::ACCEPT_ENCODING, "*;q=0"))
        .await;
    assert_eq!(rejected.status(), StatusCode::NOT_ACCEPTABLE);
}

#[tokio::test]
async fn compressed_apple_response_is_reencoded_only_after_rewrite() {
    let (_mock, local) = server(config()).await;
    for (provider, encoding) in [("WeatherKit", "zstd"), ("QWeather", "gzip")] {
        let path = format!(
            "{WEATHER}?fixture=json-zstd&dataSets=currentWeather&Weather.Provider={provider}"
        );
        let response = local
            .send(
                Request::get(local.uri(&path))
                    .header(header::ACCEPT_ENCODING, "gzip, identity;q=0")
                    .header(header::ACCEPT_ENCODING, "zstd;q=0.5"),
            )
            .await;
        assert_eq!(response.headers()[header::CONTENT_ENCODING], encoding);
        let bytes = fixture_bytes(response).await;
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
async fn wk3_updates_only_the_recognized_provider_logo() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?fixture=logos&dataSets=airQuality,weatherAlerts&WeatherAlerts.Provider=QWeatherWeb"
    );
    let weather = fixture_json(local.get(&path).await).await;
    assert_eq!(
        weather["airQuality"]["metadata"]["providerLogo"],
        "https://weatherkit.apple.com/assets/v3/QWeather.png"
    );
    assert!(
        weather["weatherAlerts"]["detailsUrl"]
            .as_str()
            .unwrap()
            .starts_with(APPLE_ALERT_PAGE)
    );
    assert!(
        weather["weatherAlerts"]["metadata"]
            .get("providerLogo")
            .is_none()
    );
}

#[tokio::test]
async fn unavailable_pollutant_provider_keeps_logo_priority_over_valid_index() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?fixture=unnamed-air&dataSets=airQuality&AirQuality.Current.Pollutants.Provider=ColorfulClouds&AirQuality.Current.Index.Provider=QWeather&API.ColorfulClouds.Token=incomplete"
    );
    let doc = fixture_json(local.get(&path).await).await;
    let air = &doc["airQuality"];
    assert_eq!(air["index"], 45.0);
    assert_eq!(
        air["metadata"]["providerLogo"],
        format!("{}assets/providers/v3/ColorfulClouds.png", local.origin)
    );
    assert_eq!(air["pollutants"], json!([]));
    assert!(
        air["metadata"]["providerName"]
            .as_str()
            .unwrap()
            .starts_with("指数：和风天气")
    );
}

#[tokio::test]
async fn malformed_qweather_indexes_preserve_only_air_quality() {
    let (_mock, local) = server(config()).await;
    for fixture in ["unnamed-air", "apple-index"] {
        let path = format!("{WEATHER}?fixture={fixture}");
        let original = fixture_json(local.get(&format!("{path}&dataSets=news")).await).await;
        let doc = fixture_json(local.get(&format!(
            "{path}&dataSets=airQuality,currentWeather&Weather.Provider=QWeather&AirQuality.Current.Pollutants.Provider=QWeather&AirQuality.Current.Index.Provider=QWeather&API.QWeather.Token=missing-indexes"
        )).await).await;
        assert_eq!(doc["airQuality"], original["airQuality"]);
        assert_eq!(doc["currentWeather"]["temperature"], 24.0);
    }
}

#[tokio::test]
async fn numeric_qweather_code_cannot_backfill_missing_current_weather() {
    let (_mock, local) = server(config()).await;
    for version in [2, 3] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?fixture=empty-weather&dataSets=currentWeather&Weather.Provider=QWeather&API.QWeather.Token=numeric-code"
        );
        let control = path.replace("numeric-code", "fixture-only");
        let bytes = fixture_bytes(local.get(&control).await).await;
        let weather = WeatherBuffer::new(&bytes, version).unwrap();
        assert_eq!(
            weather.get("currentWeather").unwrap().unwrap()["temperature"],
            24.0
        );
        assert_eq!(fixture_bytes(local.get(&path).await).await, EMPTY_WEATHER);
    }
}

#[tokio::test]
async fn failed_caiyun_index_does_not_compare_the_old_apple_category() {
    let (_mock, local) = server(config()).await;
    for provider in ["ColorfulCloudsCN", "ColorfulCloudsUS"] {
        let path = format!(
            "{WEATHER}?fixture=apple-index&dataSets=airQuality&AirQuality.Current.Index.Provider={provider}&AirQuality.Comparison.Yesterday.IndexProvider={provider}&API.ColorfulClouds.Token=no-today"
        );
        let doc = fixture_json(local.get(&path).await).await;
        let air = &doc["airQuality"];
        assert_eq!(air["index"], 120);
        assert_eq!(air["categoryIndex"], 4);
        assert_eq!(air["previousDayComparison"], "UNKNOWN");
        assert_eq!(air["metadata"]["providerName"], "");
    }
}

#[tokio::test]
async fn caiyun_history_outage_keeps_today_but_malformed_success_preserves_apple() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?fixture=apple-index&dataSets=airQuality&AirQuality.Current.Index.Provider=ColorfulCloudsUS&API.ColorfulClouds.Token="
    );
    let outage = fixture_json(local.get(&format!("{path}partial")).await).await;
    assert_eq!(outage["airQuality"]["index"], 87);
    assert_eq!(outage["airQuality"]["previousDayComparison"], "UNKNOWN");

    let malformed = fixture_json(local.get(&format!("{path}empty-history")).await).await;
    let air = &malformed["airQuality"];
    assert_eq!(air["index"], 120);
    assert_eq!(air["metadata"], json!({}));
    assert!(air.get("previousDayComparison").is_none());
}

#[tokio::test]
async fn invalid_caiyun_history_location_preserves_apple_air_quality() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?fixture=apple-index&dataSets=airQuality&AirQuality.Current.Index.Provider=ColorfulCloudsUS&API.ColorfulClouds.Token=invalid-history"
    );
    let doc = fixture_json(local.get(&path).await).await;
    let air = &doc["airQuality"];
    assert_eq!(air["metadata"], json!({}));
    assert_eq!(air["categoryIndex"], 4);
    assert!(air.get("previousDayComparison").is_none());
}

#[tokio::test]
async fn qweather_integer_index_is_written_to_both_flatbuffers() {
    let (_mock, local) = server(config()).await;
    for version in [2, 3] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?fixture=air-metadata&dataSets=airQuality&AirQuality.Current.Index.Provider=QWeather&AirQuality.Current.Pollutants.Provider=QWeather"
        );
        let reply = local.get(&path).await;
        assert_eq!(reply.status(), StatusCode::OK);
        let bytes = fixture_bytes(reply).await;
        let weather = WeatherBuffer::new(&bytes, version).unwrap();
        let air = weather.get("airQuality").unwrap().unwrap();
        assert_eq!(air["index"], 45);
    }
}

#[tokio::test]
async fn matched_unit_scale_preserves_only_the_affected_air_product() {
    let (_mock, local) = server(config()).await;
    for (version, original) in [(2, WK2), (3, WK3)] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets=airQuality,forecastNextHour&AirQuality.Current.Index.Provider=QWeather&AirQuality.Current.Pollutants.Provider=QWeather&AirQuality.Current.Pollutants.Units.Replace=HJ6332012"
        );
        let reply = local.get(&path).await;
        assert_eq!(reply.status(), StatusCode::OK);
        let bytes = fixture_bytes(reply).await;
        let result = WeatherBuffer::new(&bytes, version).unwrap();
        assert_eq!(
            result.get("airQuality"),
            WeatherBuffer::new(original, version)
                .unwrap()
                .get("airQuality")
        );
        assert!(result.get("forecastNextHour").unwrap().is_some());
    }
}

#[tokio::test]
async fn missing_qweather_amount_preserves_time_slots_or_falls_back_by_protocol() {
    let (_mock, local) = server(config()).await;
    let path = format!("{WEATHER}?dataSets=forecastNextHour&API.QWeather.Token=missing-rain");
    let reply = local.get(&format!("{path}&fixture=json")).await;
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
        let bytes = fixture_bytes(local.get(&path).await).await;
        let forecast = WeatherBuffer::new(&bytes, version)
            .unwrap()
            .get("forecastNextHour")
            .unwrap();
        assert!(forecast.is_none());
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
        let reply = local.get(&path).await;
        assert_eq!(reply.status(), StatusCode::OK);
        let forecast = if fixture.is_empty() {
            let bytes = fixture_bytes(reply).await;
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
        for key in ["summary", "condition"] {
            let periods = forecast[key].as_array().unwrap();
            assert_eq!(periods.len(), 1);
            assert!(periods[0].get("endTime").is_none());
        }
        assert_eq!(
            forecast["summary"][0]["precipitationIntensity"].as_f64(),
            Some(3.0)
        );
    }
}

#[tokio::test]
async fn alert_limits_share_both_paths_and_stop_before_provider_calls() {
    for module_arguments in [true, false] {
        let (sent, mut calls) = tokio::sync::mpsc::unbounded_channel();
        let mock = listen(move |_| {
            sent.send(()).unwrap();
            async { plain(StatusCode::SERVICE_UNAVAILABLE, "fixture") }
        })
        .await;
        let mut config = config();
        config.module_arguments = module_arguments;
        config.trust_proxy = true;
        config.trusted_proxy_ips = Some(["127.0.0.1".parse().unwrap()].into());
        config.client_ip_header = ClientIpHeader::ForwardedFor;
        config.alert_requests_per_minute = 2;
        config.alert_requests_per_minute_per_ip = 1;
        let local = app_listener(config, &mock).await;
        let page = "/api/v1/weatherAlerts?lang=zh-CN&ids=test-101010100";
        let prefixed = "/weatherkit.apple.com/api/v1/weatherAlerts?ids=32.125,119.5&lang=zh-CN&WeatherAlerts.Provider=QWeather";
        let request = |path: &str, ip: &str| {
            local.send(Request::get(local.uri(path)).header("x-forwarded-for", ip))
        };
        assert_eq!(request(page, "192.0.2.1").await.status(), StatusCode::OK);
        calls.try_recv().unwrap();
        let limited = request(prefixed, "::ffff:192.0.2.1").await;
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        let retry = limited.headers()[header::RETRY_AFTER]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap();
        assert!((1..=60).contains(&retry));
        assert_eq!(limited.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(limited.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        assert!(calls.is_empty());
        assert_eq!(
            request(prefixed, "192.0.2.2").await.status(),
            StatusCode::OK
        );
        calls.try_recv().unwrap();
        assert_eq!(
            request(page, "192.0.2.3").await.status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert!(calls.is_empty());
        assert_eq!(local.get("/index.md").await.status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn rejected_qweather_host_skips_only_api_calls() {
    let (sent, mut calls) = tokio::sync::mpsc::unbounded_channel();
    let mock = listen(move |request| {
        sent.send(request.headers()["x-fixture-host"].clone())
            .unwrap();
        stub(request)
    })
    .await;
    let local = app_listener(config(), &mock).await;
    let path = format!(
        "{WEATHER}?fixture=json&dataSets=currentWeather,forecastNextHour&country=CN&Weather.Provider=ColorfulClouds&NextHour.Provider=QWeather&API.QWeather.Host=unlisted.example"
    );
    let weather = fixture_json(local.get(&path).await).await;
    assert_eq!(
        weather["currentWeather"]["temperature"].as_f64(),
        Some(25.0)
    );
    assert_eq!(weather["currentWeather"]["futureField"], json!([3, 4]));
    assert!(weather.get("forecastNextHour").is_none());
    assert_eq!(calls.try_recv().unwrap(), "weatherkit.apple.com");
    assert_eq!(calls.try_recv().unwrap(), "api.caiyunapp.com");

    for (version, original) in [(2, WK2), (3, WK3)] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets=currentWeather&country=CN"
        );
        let reply = local
            .send(Request::get(local.uri(&path)).header(
                "$argument",
                "Weather.Provider=QWeather&API.QWeather.Host=https://private.example",
            ))
            .await;
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(fixture_bytes(reply).await.as_ref(), original);
        assert_eq!(calls.try_recv().unwrap(), "weatherkit.apple.com");
    }

    let alerts = "/api/v1/weatherAlerts?ids=32.125,119.5&lang=zh-CN&WeatherAlerts.Provider=QWeather&API.QWeather.Host=private.example";
    assert_eq!(fixture_json(local.get(alerts).await).await, json!([]));
    assert!(calls.is_empty());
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
        let reply = local
            .get(&format!("{path}&API.QWeather.Token={token}"))
            .await;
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
    let reply = local.get(&path).await;
    let document = fixture_json(reply).await;
    assert_eq!(document["airQuality"]["previousDayComparison"], "UNKNOWN");
    assert_eq!(document["airQuality"]["index"], 72);
}

#[tokio::test]
async fn qweather_alerts_open_apple_details_even_when_enrichment_is_unavailable() {
    let (_mock, local) = server(config()).await;
    for (version, fixture, id) in [
        (2, "outage", "outage-101010100"),
        (3, "empty", "empty-101010100"),
        (3, "no-summary", "test-101010100"),
        (3, "json", "test-101010100"),
    ] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets=weatherAlerts&alertFixture={fixture}"
        );
        let reply = local
            .send(Request::get(local.uri(&path)).header(header::USER_AGENT, "fixture-client"))
            .await;
        assert_eq!(reply.status(), StatusCode::OK);
        let alerts: Value = if fixture == "json" {
            fixture_json(reply).await["weatherAlerts"].take()
        } else {
            let bytes = fixture_bytes(reply).await;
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
        let reply = local.get(&path).await;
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
async fn qweather_web_details_forward_language_and_nonempty_user_agents() {
    let (_mock, local) = server(config()).await;
    for (id, ua) in [("test-101010100", ""), ("ua-101010100", "fixture-client")] {
        let path = format!("/api/v1/weatherAlerts?lang=zh-CN&ids={id}");
        let mut request = Request::get(local.uri(&path))
            .header(header::USER_AGENT, ua)
            .header(header::COOKIE, "client=private")
            .header(header::AUTHORIZATION, "Bearer fixture-only")
            .header("x-forwarded-for", "192.0.2.4")
            .header("x-real-ip", "192.0.2.5");
        if !ua.is_empty() {
            request = request.header(header::ACCEPT_LANGUAGE, "zh-Hans");
        }
        let reply = local.send(request).await;
        assert_eq!(fixture_json(reply).await[0]["description"], "暴雨橙色预警");
    }
}

#[tokio::test]
async fn matching_stored_cookies_replace_client_cookies_and_stay_scoped_to_the_url() {
    const APPLE_COOKIES: [&str; 2] = [
        "apple=one; Path=/, extra=three; Path=/",
        "other=two; Secure",
    ];
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let mock = listen(move |request| {
        let host = request.headers()["x-fixture-host"].clone();
        let cookie = request.headers().get(header::COOKIE).cloned();
        sent.send((host.clone(), cookie)).unwrap();
        async move {
            let mut response = stub(request).await;
            let cookies: &[&str] = if host == "weatherkit.apple.com" {
                &APPLE_COOKIES
            } else {
                &["provider=caiyun; Secure; HttpOnly; Path=/"]
            };
            for cookie in cookies {
                response
                    .headers_mut()
                    .append(header::SET_COOKIE, cookie.parse().unwrap());
            }
            response
        }
    })
    .await;
    let local = app_listener(config(), &mock).await;
    let path = format!(
        "{WEATHER}?fixture=json&dataSets=currentWeather&country=CN&Weather.Provider=ColorfulClouds&API.ColorfulClouds.Token=fixture-only"
    );
    for (client, apple, provider) in [
        (Some("a=1"), "a=1", None),
        (
            Some("b=2"),
            "other=two; apple=one; extra=three",
            Some("provider=caiyun"),
        ),
        (
            None,
            "other=two; apple=one; extra=three",
            Some("provider=caiyun"),
        ),
    ] {
        let mut request = Request::get(local.uri(&path));
        if let Some(client) = client {
            request = request.header(header::COOKIE, client);
        }
        let response = local.send(request).await;
        let cookies: Vec<_> = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .collect();
        assert_eq!(cookies, APPLE_COOKIES);
        assert_eq!(
            fixture_json(response).await["currentWeather"]["temperature"].as_f64(),
            Some(24.0)
        );
        for (domain, expected) in [
            ("weatherkit.apple.com", Some(apple)),
            ("api.caiyunapp.com", provider),
        ] {
            let (host, cookie) = received.try_recv().unwrap();
            assert_eq!(host, domain);
            assert_eq!(cookie.as_ref().map(|v| v.to_str().unwrap()), expected);
        }
    }
}

#[tokio::test]
async fn shared_cookie_jar_follows_original_urls_and_qweather_web_initialization() {
    let mock = listen(|request| async move {
        let mut reply = json_fixture(json!(
            request
                .headers()
                .get(header::COOKIE)
                .map(|c| c.to_str().unwrap())
        ));
        let cookies: &[&str] = match request.uri().path() {
            "/api/start" => &[
                "host=only; HttpOnly",
                "bad cookie",
                "foreign=value; Domain=other.com; Path=/",
                "suffix=value; Domain=com; Path=/",
                "shared=one; Domain=example.com; Path=/; Secure",
            ],
            "/update" => &["shared=two; Domain=.example.com; Path=/; Secure"],
            "/clear" => &["shared=; Domain=example.com; Path=/; Max-Age=0"],
            _ => &[],
        };
        for cookie in cookies {
            reply
                .headers_mut()
                .append(header::SET_COOKIE, cookie.parse().unwrap());
        }
        reply
    })
    .await;
    let mut upstream = Upstream::new(0, 1024, Duration::from_secs(2)).unwrap();
    upstream.fixture_origin = Some(mock.origin.clone());
    let call = async |target, method, url: &str| {
        let response = upstream
            .clone()
            .send(
                target,
                method,
                Url::parse(url).unwrap(),
                hyper::HeaderMap::new(),
                Bytes::new(),
                None,
            )
            .await
            .ok()
            .unwrap();
        serde_json::from_slice::<Value>(&response.body).unwrap()
    };
    use hyper::Method;
    let api = Target::QWeather("api");
    let web = Target::QWeatherWeb;
    let start = "https://api.example.com/api/start";
    let next = "https://api.example.com/api/next";
    // A web-only request does not initialize the upstream cookie store.
    assert_eq!(call(web, Method::GET, start).await, Value::Null);
    assert_eq!(call(web, Method::GET, next).await, Value::Null);
    assert_eq!(call(api, Method::GET, start).await, Value::Null);
    assert_eq!(call(api, Method::GET, next).await, "host=only; shared=one");
    assert_eq!(
        call(api, Method::GET, "https://api.example.com/api2").await,
        "shared=one"
    );
    assert_eq!(
        call(web, Method::GET, "https://www.example.com/api/next").await,
        "shared=one"
    );
    assert_eq!(
        call(web, Method::GET, "http://www.example.com/").await,
        Value::Null
    );
    assert_eq!(
        call(web, Method::GET, "https://other.com/").await,
        Value::Null
    );
    assert_eq!(
        call(Target::ColorfulClouds("api"), Method::GET, next).await,
        "host=only; shared=one"
    );
    assert_eq!(
        call(Target::Waqi("api"), Method::GET, "https://api.waqi.info/").await,
        Value::Null
    );
    assert_eq!(
        call(Target::Waqi("feed"), Method::POST, next).await,
        "host=only; shared=one"
    );
    call(web, Method::GET, "https://www.example.com/update").await;
    assert_eq!(call(api, Method::GET, next).await, "host=only; shared=two");
    call(web, Method::GET, "https://www.example.com/clear").await;
    assert_eq!(call(api, Method::GET, next).await, "host=only");
    assert_eq!(
        call(Target::Waqi("feed"), Method::POST, next).await,
        "host=only"
    );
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
        let reply = local
            .send(Request::get(local.uri(&path)).header(header::USER_AGENT, "fixture-client"))
            .await;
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
    let reply = local.get(&path).await;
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
            Request::get(instance.uri(path))
                .header(header::HOST, host)
                .header("x-forwarded-host", forwarded)
                .header("x-forwarded-proto", "https")
        };
        let get = |path: &str| {
            let request = request(path);
            async move {
                let reply = instance.send(request).await;
                assert_eq!(reply.status(), StatusCode::OK);
                assert_eq!(
                    reply.headers()[header::VARY],
                    "X-Forwarded-Host, X-Forwarded-Proto"
                );
                reply
            }
        };
        let home = fixture_text(get("/").await).await;
        let markdown = fixture_text(get("/index.md").await).await;
        let llms = fixture_text(get("/llms.txt").await).await;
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
            let module = fixture_text(get(&path).await).await;
            assert!(module.contains(&format!("{origin}/api/")));
            assert!(!module.contains("@@origin@@"));
            let qr = get(&format!("/assets/qr/{id}.png")).await;
            assert_eq!(qr.headers()[header::CONTENT_TYPE], "image/png");
            let qr = fixture_bytes(qr).await;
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

        for (version, fixture) in [(2, ""), (3, ""), (3, "&fixture=json")] {
            let path = format!(
                "/weatherkit.apple.com/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets=currentWeather&Weather.Provider=ColorfulClouds&API.ColorfulClouds.Token=fixture-only{fixture}"
            );
            let reply = instance.send(request(&path)).await;
            assert_eq!(reply.status(), StatusCode::OK);
            let current = if fixture.is_empty() {
                let bytes = fixture_bytes(reply).await;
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
                format!("{origin}/assets/providers/v{version}/ColorfulClouds.png")
            );
        }
    }
    for version in [2, 3] {
        for name in ["ColorfulClouds", "WAQI", "WeatherOL"] {
            let path = format!("/assets/providers/v{version}/{name}.png");
            let reply = local.get(&path).await;
            assert_eq!(reply.status(), StatusCode::OK);
            assert_eq!(reply.headers()[header::CONTENT_TYPE], "image/png");
            assert!(fixture_bytes(reply).await.starts_with(b"\x89PNG\r\n\x1a\n"));
        }
    }
    let api = local
        .send(
            Request::get(
                local.uri("/api/v1/availability/en-US/32.125/119.5?dataSets=currentWeather"),
            )
            .header(header::HOST, "module.example:8080"),
        )
        .await;
    assert_eq!(api.status(), StatusCode::OK);
    let missing = local
        .send(Request::get(local.uri("/")).header(header::HOST, "user@invalid.example"))
        .await;
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn coordinate_alert_details_support_plain_and_encoded_commas() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?dataSets=weatherAlerts&alertFixture=json&WeatherAlerts.Provider=QWeather"
    );
    let reply = local.get(&path).await;
    let data = fixture_json(reply).await;
    assert_eq!(
        data["weatherAlerts"]["detailsUrl"],
        format!("{APPLE_ALERT_PAGE}?ids=32.125,119.5&lang=zh-CN&party=QWeather"),
    );
    for id in ["32.125,119.5", "32.125%2C119.5", "32.125%2c119.5"] {
        let path =
            format!("/api/v1/weatherAlerts?ids={id}&lang=zh-CN&WeatherAlerts.Provider=QWeather");
        let reply = local.get(&path).await;
        let data = fixture_json(reply).await;
        assert_eq!(data[0]["description"], "暴雨橙色预警");
    }
}

#[tokio::test]
async fn string_coordinates_prevent_flatbuffer_backfill_but_survive_json() {
    let (_mock, local) = server(config()).await;
    let params = "dataSets=currentWeather&country=CN&Weather.Provider=ColorfulClouds&API.ColorfulClouds.Token=string-location";
    for version in [2, 3] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?fixture=empty-weather&{params}"
        );
        let control = path.replace("string-location", "fixture-only");
        let bytes = fixture_bytes(local.get(&control).await).await;
        let weather = WeatherBuffer::new(&bytes, version).unwrap();
        assert_eq!(
            weather.get("currentWeather").unwrap().unwrap()["temperature"],
            24.0
        );
        assert_eq!(fixture_bytes(local.get(&path).await).await, EMPTY_WEATHER);
    }
    let json = fixture_json(local.get(&format!("{WEATHER}?fixture=json&{params}")).await).await;
    let metadata = &json["currentWeather"]["metadata"];
    assert_eq!(metadata["latitude"], "31");
    assert_eq!(metadata["longitude"], "118");
}

#[tokio::test]
async fn fractional_caiyun_report_time_survives_json_but_preserves_flatbuffers() {
    let (_mock, local) = server(config()).await;
    let params = "dataSets=currentWeather&Weather.Provider=ColorfulClouds&API.ColorfulClouds.Token=fractional-time";
    for (version, original) in [(2, WK2), (3, WK3)] {
        let path = format!("/api/v{version}/weather/zh-Hans-CN/32.125/119.5?{params}");
        assert_eq!(fixture_bytes(local.get(&path).await).await, original);
    }
    let json = fixture_json(local.get(&format!("{WEATHER}?fixture=json&{params}")).await).await;
    assert_eq!(
        json["currentWeather"]["metadata"]["reportedTime"],
        1784160000.125
    );
}

#[tokio::test]
async fn incomplete_caiyun_products_follow_the_protocol_fallbacks() {
    let (_mock, local) = server(config()).await;
    for (version, original) in [(2, WK2), (3, WK3)] {
        for product in ["currentWeather", "forecastNextHour"] {
            let path = format!(
                "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets={product}&Weather.Provider=ColorfulClouds&NextHour.Provider=ColorfulClouds&API.ColorfulClouds.Token=incomplete"
            );
            let reply = local.get(&path).await;
            assert_eq!(reply.status(), StatusCode::OK);
            assert_eq!(fixture_bytes(reply).await, original);
        }
    }
}

#[tokio::test]
async fn partial_caiyun_values_clear_matching_fields_and_keep_missing_concentrations() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?fixture=partial&dataSets=forecastHourly,forecastNextHour,airQuality&country=CN&NextHour.Provider=ColorfulClouds&API.ColorfulClouds.Token=partial"
    );
    let reply = local.get(&path).await;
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
async fn short_caiyun_probabilities_preserve_only_the_minute_forecast() {
    let (_mock, local) = server(config()).await;
    for version in [2, 3] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?dataSets=forecastNextHour,airQuality&country=CN&NextHour.Provider=ColorfulClouds&API.ColorfulClouds.Token=partial"
        );
        let reply = local.get(&path).await;
        let bytes = fixture_bytes(reply).await;
        let weather = WeatherBuffer::new(&bytes, version).unwrap();
        assert_eq!(
            weather.get("airQuality").unwrap().unwrap()["scale"],
            "EU.EAQI"
        );
        let forecast = weather.get("forecastNextHour").unwrap();
        assert!(forecast.is_none());
    }
}

#[tokio::test]
async fn blank_qweather_dew_point_is_null_in_json_and_preserves_only_flatbuffer_current_weather() {
    let (_mock, local) = server(config()).await;
    let path = format!(
        "{WEATHER}?dataSets=currentWeather&Weather.Provider=QWeather&API.QWeather.Token=incomplete"
    );
    let reply = local.get(&format!("{path}&fixture=json")).await;
    let doc = fixture_json(reply).await;
    assert_eq!(doc["currentWeather"]["temperature"].as_f64(), Some(24.0));
    assert_eq!(
        doc["currentWeather"].get("temperatureDewPoint"),
        Some(&Value::Null)
    );
    let path = path.replace("currentWeather", "currentWeather,forecastNextHour");
    for (version, original) in [(2, WK2), (3, WK3)] {
        let path = path.replace("/v3/", &format!("/v{version}/"));
        let bytes = fixture_bytes(local.get(&path).await).await;
        let result = WeatherBuffer::new(&bytes, version).unwrap();
        let original = WeatherBuffer::new(original, version).unwrap();
        assert_eq!(result.get("currentWeather"), original.get("currentWeather"));
        assert!(result.get("forecastNextHour").unwrap().is_some());
    }
}

#[tokio::test]
async fn wk2_wk3_and_json_replace_independently_with_numeric_coordinates() {
    let (_mock, local) = server(config()).await;
    for version in [2, 3] {
        let path = format!(
            "/api/v{version}/weather/zh-Hans-CN/32.125/119.5?fixture=local-day&dataSets={FIELDS}&Weather.Provider=QWeather"
        );
        let reply = local
            .send(
                Request::get(local.uri(&path))
                    .header(header::USER_AGENT, "fixture-client")
                    .header(header::AUTHORIZATION, "Bearer fixture-only")
                    .header(header::COOKIE, "fixture=1"),
            )
            .await;
        assert_eq!(reply.status(), StatusCode::OK);
        let bytes = fixture_bytes(reply).await;
        let buffer = WeatherBuffer::new(&bytes, version).unwrap();
        let get = |name| buffer.get(name).unwrap().unwrap();
        let current = get("currentWeather");
        assert_eq!(current["temperature"].as_f64(), Some(24.0));
        for name in FIELDS.split(',') {
            if version == 2 && matches!(name, "forecastDaily" | "forecastHourly") {
                assert!(buffer.get(name).unwrap().is_none());
                continue;
            }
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
    let reply = local.get(&path).await;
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
}

#[tokio::test]
async fn apple_proxy_etags_follow_the_response_encoding() {
    let (_mock, local) = server(config()).await;
    let path =
        format!("{WEATHER}?fixture=json&dataSets=currentWeather&Weather.Provider=WeatherKit");
    let reply = local.get(&path).await;
    assert_eq!(reply.headers()[header::CONTENT_ENCODING], "identity");
    assert_eq!(reply.headers()[header::VARY], "Accept-Encoding");
    assert!(!reply.headers().contains_key(header::ETAG));
    let length = reply.headers()[header::CONTENT_LENGTH].clone();
    let decoded = fixture_bytes(reply).await;
    assert_eq!(length, decoded.len().to_string());
    let data: Value = serde_json::from_slice(&decoded).unwrap();
    assert_eq!(
        data["currentWeather"]["metadata"]["providerName"],
        "Fixture Apple"
    );
    let reply = local
        .send(Request::get(local.uri(&path)).header(header::ACCEPT_ENCODING, "gzip"))
        .await;
    assert_eq!(reply.headers()[header::CONTENT_ENCODING], "gzip");
    assert_eq!(reply.headers()[header::VARY], "Accept-Encoding");
    assert_eq!(reply.headers()[header::ETAG], "\"fixture\"");
    let head = local.send(Request::head(local.uri(&path))).await;
    assert_eq!(head.headers()[header::CONTENT_ENCODING], "identity");
    assert!(!head.headers().contains_key(header::ETAG));
    let head = local
        .send(Request::head(local.uri(&path)).header(header::ACCEPT_ENCODING, "gzip"))
        .await;
    assert_eq!(head.headers()[header::CONTENT_ENCODING], "gzip");
    assert_eq!(head.headers()[header::ETAG], "\"fixture\"");
}

#[tokio::test]
async fn apple_proxy_preserves_weak_etags_and_identity_validators() {
    let mock = listen(|request| async move {
        if request.uri().path() == "/weak" {
            let mut reply = stub(request).await;
            reply
                .headers_mut()
                .insert(header::ETAG, "W/\"fixture\"".parse().unwrap());
            return reply;
        }
        let mut reply = plain(StatusCode::OK, "unchanged");
        reply
            .headers_mut()
            .insert(header::ETAG, "\"original\"".parse().unwrap());
        if request.uri().path() == "/identity" {
            reply
                .headers_mut()
                .insert(header::CONTENT_ENCODING, "identity".parse().unwrap());
        }
        reply
    })
    .await;
    let local = app_listener(config(), &mock).await;
    for (path, tag) in [
        ("/weak?fixture=json", "W/\"fixture\""),
        ("/identity", "\"original\""),
        ("/plain", "\"original\""),
    ] {
        let reply = local.get(&format!("/weatherkit.apple.com{path}")).await;
        assert_eq!(reply.headers()[header::ETAG], tag);
    }
}

#[tokio::test]
async fn apple_proxy_rejects_headers_refused_by_node_fetch() {
    let (_mock, local) = server(config()).await;
    let url = local.uri("/weatherkit.apple.com/health");
    for (name, value) in [
        ("keep-alive", "timeout=5"),
        ("upgrade", "websocket"),
        ("expect", "100-continue"),
        ("transfer-encoding", "chunked"),
    ] {
        let request = Request::post(url.clone())
            .header(name, value)
            .body(Full::new(Bytes::from_static(b"test")))
            .unwrap();
        let reply = local.client.request(request).await.unwrap();
        assert_eq!(reply.status(), StatusCode::INTERNAL_SERVER_ERROR, "{name}");
    }
}

#[tokio::test]
async fn forwards_binary_and_apple_auth_without_config_or_hop_headers() {
    let mut config = config();
    config.trust_proxy = true;
    config.trusted_proxy_ips = Some(["127.0.0.1".parse().unwrap()].into());
    config.client_ip_header = ClientIpHeader::Cloudflare;
    let (_mock, local) = server(config).await;
    let path = "/weatherkit.apple.com/echo?timezone=Asia%2FShanghai&a=1&Weather.Provider=QWeather&a=2&endpoint=other";
    let data = [0, 255, 10, 14, 127];
    let request = Request::post(local.uri(path))
        .header(header::ACCEPT, "application/octet-stream")
        .header(header::ACCEPT_LANGUAGE, "zh-CN")
        .header(header::ACCEPT_LANGUAGE, "en;q=0.5")
        .header(header::RANGE, "bytes=1-3")
        .header(header::IF_RANGE, "\"fixture\"")
        .header(header::ACCEPT_ENCODING, "gzip")
        .header(header::USER_AGENT, "fixture-client")
        .header(header::AUTHORIZATION, "Bearer fixture-only")
        .header(header::COOKIE, "fixture=1")
        .header(header::COOKIE, "second=2")
        .header("cf-connecting-ip", "::ffff:192.0.2.3")
        .header("x-forwarded-for", "192.0.2.4, 192.0.2.5")
        .header("$argument", "Weather.Provider=WeatherKit")
        .body(Full::new(Bytes::copy_from_slice(&data)))
        .unwrap();
    let reply = local.client.request(request).await.unwrap();
    assert!(!reply.headers().contains_key("x-hop"));
    assert_eq!(fixture_bytes(reply).await.as_ref(), &data);

    let redirect = local.get("/weatherkit.apple.com/redirect").await;
    assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(redirect.headers()[header::LOCATION], "/health");

    let path =
        format!("{WEATHER}?dataSets=currentWeather&Weather.Provider=WeatherKit&endpoint=127.0.0.1");
    let reply = local.get(&path).await;
    assert_eq!(fixture_bytes(reply).await.as_ref(), WK3);
    let reply = local.get("/api/v1/availability/en-US/32.125/119.5").await;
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
async fn processing_limit_applies_while_waiting_for_an_upstream() {
    let (started, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let resume = Arc::new(tokio::sync::Notify::new());
    let worker = resume.clone();
    let mock = listen(move |_| {
        let worker = worker.clone();
        started.send(()).unwrap();
        async move {
            worker.notified().await;
            plain(StatusCode::OK, "done")
        }
    })
    .await;
    let mut config = config();
    config.concurrent_requests = 1;
    let local = app_listener(config, &mock).await;
    let active = tokio::spawn(local.client.get(local.uri("/weatherkit.apple.com/slow")));
    tokio::time::timeout(Duration::from_secs(2), seen.recv())
        .await
        .unwrap()
        .unwrap();
    let busy = local.get("/index.md").await;
    assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(busy.headers()[header::RETRY_AFTER], "1");
    resume.notify_one();
    assert_eq!(active.await.unwrap().unwrap().status(), StatusCode::OK);
    assert_eq!(local.get("/index.md").await.status(), StatusCode::OK);
}

#[tokio::test]
async fn concurrency_and_timeout_release_permit() {
    let mut config = config();
    config.concurrent_requests = 16;
    config.concurrent_upstreams = 1;
    config.upstream_timeout = Duration::from_millis(200);
    let (_mock, local) = server(config).await;
    let slow = local.client.get(local.uri("/weatherkit.apple.com/slow"));
    let request = tokio::spawn(slow);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let probe = || local.get("/weatherkit.apple.com/health");
    let rejected = probe().await;
    assert_eq!(rejected.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        request.await.unwrap().unwrap().status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(probe().await.status(), StatusCode::OK);
}

#[tokio::test]
async fn keeps_an_unavailable_product_while_rewriting_other_products() {
    let mut config = config();
    config.trust_proxy = true;
    config.trusted_proxy_ips =
        Some(["127.0.0.1".parse().unwrap(), "192.0.2.10".parse().unwrap()].into());
    config.client_ip_header = ClientIpHeader::ForwardedFor;
    config.upstream_timeout = Duration::from_millis(250);
    let (_mock, local) = server(config).await;
    let path = format!("{WEATHER}?timezone=UTC&dataSets={FIELDS}&Weather.Provider=QWeather");
    let bytes = fixture_bytes(
        local
            .send(
                Request::get(local.uri(&path))
                    .header("cf-connecting-ip", "192.0.2.1")
                    .header("x-forwarded-for", "192.0.2.2, 192.0.2.9, 192.0.2.10"),
            )
            .await,
    )
    .await;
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
async fn automatic_deflate_handles_raw_and_zlib_with_the_same_limit() {
    let mock = listen(|request| async move {
        let bytes = if request.uri().path() == "/raw" {
            let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(&[42; 1024]).unwrap();
            encoder.finish().unwrap()
        } else {
            let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(&[42; 1024]).unwrap();
            encoder.finish().unwrap()
        };
        let mut reply = body(StatusCode::OK, "application/octet-stream", bytes.into());
        reply
            .headers_mut()
            .insert(header::CONTENT_ENCODING, "deflate".parse().unwrap());
        reply
    })
    .await;
    for limit in [1024, 1023] {
        let mut config = config();
        config.max_response = limit;
        let local = app_listener(config, &mock).await;
        for path in ["/weatherkit.apple.com/raw", "/weatherkit.apple.com/zlib"] {
            let reply = local.get(path).await;
            if limit == 1024 {
                assert_eq!(reply.status(), StatusCode::OK);
                assert_eq!(reply.headers()[header::CONTENT_ENCODING], "identity");
                assert_eq!(fixture_bytes(reply).await.as_ref(), &[42; 1024]);
            } else {
                assert_eq!(reply.status(), StatusCode::INTERNAL_SERVER_ERROR);
            }
        }
    }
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
        let reply = local.get(path).await;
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
