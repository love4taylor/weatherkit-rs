// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted request routing and air quality scale handling from NSRingo/WeatherKit
// (src/process/Request.mjs and src/class/AirQualityScale.mjs) for this Rust service.
// Upstream AirQualityScale authors: Virgil Clyne & Wordless Echo.

use crate::{
    config::{ClientIpHeader, Config, parse_origin},
    diagnostics::{self, Level, event},
    products,
    reply::{Reply, body, plain},
    site::Site,
    upstream::{self, Upstream},
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{
    HeaderMap, Method, Request, StatusCode,
    body::{Body, Incoming},
    header,
    http::uri::Authority,
};
use serde_json::Value;
use std::{borrow::Cow, io, net::IpAddr, sync::LazyLock, time::Instant};
use url::Url;

const APPLE: &str = "https://weatherkit.apple.com";
const PREFIX: &str = "/weatherkit.apple.com";

pub struct App {
    config: Config,
    site: Site,
    upstream: Upstream,
    apple: Url,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Availability,
    Scale,
    Alerts,
    Weather2,
    Weather3,
    Apple,
    Site,
    Invalid,
}

impl Route {
    fn from(path: &str, explicit: bool, public_host: bool) -> Self {
        if !explicit
            && (matches!(
                path,
                "/" | "/llms.txt" | "/index.md" | "/favicon.ico" | "/favicon.svg" | "/modules"
            ) || path.starts_with("/assets/")
                || path.starts_with("/modules/"))
        {
            Self::Site
        } else if !explicit && !public_host {
            Self::Invalid
        } else if path.starts_with("/api/v1/availability/") {
            Self::Availability
        } else if path.starts_with("/api/v1/airQualityScale/") {
            Self::Scale
        } else if path == "/api/v1/weatherAlerts" {
            Self::Alerts
        } else if path.starts_with("/api/v2/weather/") {
            Self::Weather2
        } else if path.starts_with("/api/v3/weather/") {
            Self::Weather3
        } else {
            Self::Apple
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Availability => "/api/v1/availability/*",
            Self::Scale => "/api/v1/airQualityScale/*",
            Self::Alerts => "/api/v1/weatherAlerts",
            Self::Weather2 => "/api/v2/weather/*",
            Self::Weather3 => "/api/v3/weather/*",
            Self::Apple => "apple",
            Self::Site => "site",
            Self::Invalid => "other",
        }
    }
}

fn trusted_proxy(config: &Config, peer: Option<IpAddr>) -> bool {
    match peer {
        Some(ip) => config.trusted_proxy_ips.contains(&ip.to_canonical()),
        // Unix sockets have no peer IP. Access is controlled by socket permissions.
        None => config.socket.is_some(),
    }
}

fn forwarded_ip(headers: &HeaderMap, config: &Config) -> Option<IpAddr> {
    if matches!(config.client_ip_header, ClientIpHeader::Cloudflare) {
        let mut values = headers.get_all("cf-connecting-ip").iter();
        let ip = values
            .next()?
            .to_str()
            .ok()?
            .trim()
            .parse::<IpAddr>()
            .ok()?;
        return values.next().is_none().then_some(ip.to_canonical());
    }
    // Proxies append on the right. Stop at the first untrusted hop, including
    // across repeated fields. A malformed hop invalidates the chain.
    let mut client = None;
    for value in headers.get_all("x-forwarded-for").iter().rev() {
        for hop in value.to_str().ok()?.rsplit(',') {
            let ip = hop.trim().parse::<IpAddr>().ok()?.to_canonical();
            client = Some(ip);
            if !trusted_proxy(config, Some(ip)) {
                return client;
            }
        }
    }
    client
}

fn forwarded_scheme(headers: &HeaderMap, proxy: bool) -> &'static str {
    if proxy
        && let Some(scheme) = headers
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
    {
        if scheme.eq_ignore_ascii_case("https") {
            return "https";
        }
        if scheme.eq_ignore_ascii_case("http") {
            return "http";
        }
    }
    "http"
}

fn loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

fn safe_method(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::OPTIONS => "OPTIONS",
        _ => "OTHER",
    }
}

// HonoWorkerAdapter consumes a nonempty $argument without editing the URL.
// In its absence, deleting uppercase keys reserializes URLSearchParams.
fn filter_query(url: &mut Url, headers: &HeaderMap) {
    if headers
        .get("$argument")
        .is_some_and(|value| !value.is_empty())
    {
        return;
    }
    let is_option = |key: &str| key.as_bytes().first().is_some_and(u8::is_ascii_uppercase);
    if url.query_pairs().any(|(key, _)| is_option(&key)) {
        let pairs: Vec<_> = url
            .query_pairs()
            .filter(|(key, _)| !is_option(key))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        url.set_query(None);
        if !pairs.is_empty() {
            url.query_pairs_mut().extend_pairs(pairs);
        }
    }
}

fn rejected(status: StatusCode, stage: impl Into<Cow<'static, str>>) -> (Reply, Cow<'static, str>) {
    let response = plain(
        status,
        status.canonical_reason().unwrap_or("Request failed"),
    );
    (response, stage.into())
}

fn apple_headers(mut headers: HeaderMap, ip: Option<IpAddr>) -> HeaderMap {
    // Hono consumes a nonempty argument, leaving an explicitly empty one intact.
    if headers
        .get("$argument")
        .is_some_and(|value| !value.is_empty())
    {
        headers.remove("$argument");
    }
    let remove: Vec<_> = headers
        .keys()
        .filter(|name| name.as_str().starts_with("cf-"))
        .cloned()
        .collect();
    for name in remove {
        headers.remove(name);
    }
    for name in [
        "connection",
        "proxy-authorization",
        "host",
        "content-length",
        "transfer-encoding",
        "x-forwarded-proto",
        "if-none-match",
    ] {
        headers.remove(name);
    }
    upstream::ip_headers(&mut headers, ip);
    headers
}

static SCALES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../vendor/weatherkit/scales.json")).unwrap()
});
static SCALE_VERSION: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\.[0-9]+$").unwrap());

impl App {
    #[cfg(test)]
    pub fn with_fixture_origin(mut self, origin: Url) -> Self {
        self.upstream.fixture_origin = Some(origin);
        self
    }

    pub fn new(config: Config) -> io::Result<Self> {
        let site = Site::new(&config);
        let upstream = Upstream::new()?;
        Ok(Self {
            config,
            site,
            upstream,
            apple: Url::parse(APPLE).unwrap(),
        })
    }

    pub async fn handle(&self, request: Request<Incoming>, peer: Option<IpAddr>) -> Reply {
        let started = Instant::now();
        let trusted_peer = trusted_proxy(&self.config, peer);
        let ip = trusted_peer
            .then(|| forwarded_ip(request.headers(), &self.config))
            .flatten()
            .or_else(|| peer.map(|ip| ip.to_canonical()));
        let scheme = forwarded_scheme(request.headers(), trusted_peer);
        let method = request.method().clone();
        let path = request.uri().path().to_owned();
        let explicit = path
            .strip_prefix(PREFIX)
            .filter(|rest| rest.starts_with('/'));
        let apple_path = explicit.unwrap_or(&path);
        let host = request.uri().authority().cloned().or_else(|| {
            request
                .headers()
                .get(header::HOST)?
                .to_str()
                .ok()?
                .parse::<Authority>()
                .ok()
        });
        let forwarded_host = trusted_peer
            .then(|| request.headers().get("x-forwarded-host"))
            .flatten();
        let as_origin = |authority: &Authority| parse_origin(&format!("{scheme}://{authority}"));
        let forwarded_origin = forwarded_host
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .and_then(|value| value.trim().parse::<Authority>().ok())
            .as_ref()
            .and_then(as_origin);
        let request_origin = forwarded_origin.or_else(|| host.as_ref().and_then(as_origin));
        let origin = request_origin.as_ref();
        let public_host = origin.and_then(Url::host_str).is_some_and(|host| {
            trusted_peer
                || self.config.socket.is_some()
                || !loopback_host(&self.config.host)
                || loopback_host(host)
                || host.starts_with("weatherkit.")
                || host.starts_with("dev.weatherkit.")
        });
        let route = Route::from(apple_path, explicit.is_some(), public_host);
        let handle = async {
            let debug_api = route != Route::Site && diagnostics::enabled(Level::Debug);
            if debug_api {
                event(
                    Level::Debug,
                    format_args!(
                        "request_start method={} route={} scheme={scheme}",
                        safe_method(&method),
                        route.label()
                    ),
                );
                if diagnostics::raw_debug() {
                    let uri = request.uri();
                    let authority = host.as_ref().map_or("", Authority::as_str);
                    let url = if uri.scheme().is_some() || authority.is_empty() {
                        uri.to_string()
                    } else {
                        format!("{scheme}://{authority}{uri}")
                    };
                    event(Level::Debug, format_args!("url stage=request url={url:?}"));
                }
                diagnostics::headers("request", request.headers());
            }
            let (mut reply, stage) = self
                .dispatch(request, route, apple_path, ip, origin, trusted_peer)
                .await;
            if method == Method::HEAD {
                let length = reply.body().size_hint().exact().unwrap_or(0);
                if length > 0 {
                    reply
                        .headers_mut()
                        .insert(header::CONTENT_LENGTH, length.to_string().parse().unwrap());
                }
                *reply.body_mut() = Full::new(Bytes::new());
            }
            let status = reply.status();
            if debug_api {
                diagnostics::headers("response", reply.headers());
                let body = reply.body().clone().collect().await.unwrap().to_bytes();
                diagnostics::body("response", &body);
            }
            let level = Level::for_status(status);
            if diagnostics::enabled(level) {
                let failure = if stage.is_empty() {
                    String::new()
                } else {
                    format!(" failed={stage}")
                };
                let bytes = reply.body().size_hint().exact().unwrap_or(0);
                event(
                    level,
                    format_args!(
                        "request method={} route={} status={} duration_ms={} bytes={bytes}{failure}",
                        safe_method(&method),
                        route.label(),
                        status.as_u16(),
                        started.elapsed().as_millis()
                    ),
                );
            }
            reply
        };
        diagnostics::request(self.config.logging, handle).await
    }

    async fn dispatch(
        &self,
        request: Request<Incoming>,
        route: Route,
        path: &str,
        ip: Option<IpAddr>,
        origin: Option<&Url>,
        trusted_peer: bool,
    ) -> (Reply, Cow<'static, str>) {
        let (mut parts, stream) = request.into_parts();
        // Match HonoWorkerAdapter.buildRequest, including its empty-body fallback.
        let request_bytes = if matches!(parts.method, Method::GET | Method::HEAD | Method::OPTIONS)
        {
            Bytes::new()
        } else {
            stream
                .collect()
                .await
                .map(|body| body.to_bytes())
                .unwrap_or_default()
        };
        if route == Route::Site {
            if !matches!(parts.method, Method::GET | Method::HEAD) {
                return rejected(StatusCode::METHOD_NOT_ALLOWED, "route");
            }
            let reply = self
                .site
                .handle(path, origin)
                .await
                .unwrap_or_else(|| plain(StatusCode::NOT_FOUND, "Not Found"));
            return (reply, Cow::Borrowed(""));
        }
        if route == Route::Invalid {
            return rejected(StatusCode::NOT_FOUND, "route");
        }
        if matches!(parts.method, Method::CONNECT | Method::TRACE)
            || path.starts_with("//")
            || path
                .split('/')
                .any(|segment| segment == ".." || segment == ".")
        {
            return rejected(StatusCode::BAD_REQUEST, "route");
        }
        diagnostics::body("request", &request_bytes);
        upstream::combine_request_headers(&mut parts.headers);
        let settings = &self.config.settings;
        if diagnostics::raw_debug() {
            event(
                Level::Debug,
                format_args!("settings data={:?}", self.config.base.to_string()),
            );
        }
        if diagnostics::enabled(Level::Debug) {
            event(
                Level::Debug,
                format_args!(
                    "settings_resolved datasets={} weather={} next_hour={} alerts={} pollutants={} index={}",
                    settings.data_sets.len(),
                    diagnostics::provider(&settings.weather.provider),
                    diagnostics::provider(&settings.next_hour.provider),
                    diagnostics::provider(&settings.weather_alerts.provider),
                    diagnostics::provider(&settings.air_quality.current.pollutants.provider),
                    diagnostics::provider(&settings.air_quality.current.index.provider)
                ),
            );
        }
        let mut destination = self.apple.clone();
        destination.set_path(path);
        destination.set_query(parts.uri.query());
        filter_query(&mut destination, &parts.headers);
        match route {
            Route::Alerts => {
                let alerts = products::alert_details(
                    &self.upstream,
                    &destination,
                    settings,
                    &parts.headers,
                    ip,
                )
                .await;
                event(
                    Level::Info,
                    format_args!("alerts count={}", alerts.as_array().map_or(0, Vec::len)),
                );
                let mut reply = body(
                    StatusCode::OK,
                    "application/json",
                    products::stringify(&alerts),
                );
                let headers = reply.headers_mut();
                headers.insert(
                    header::ACCESS_CONTROL_ALLOW_ORIGIN,
                    header::HeaderValue::from_static("*"),
                );
                headers.insert(header::CACHE_CONTROL, "max-age=0".parse().unwrap());
                return (reply, Cow::Borrowed(""));
            }
            Route::Scale => {
                if let Some((language, name)) = path
                    .strip_prefix("/api/v1/airQualityScale/")
                    .and_then(|rest| rest.split_once('/'))
                    && !name.contains('/')
                    && products::valid_locale(language)
                {
                    let name = SCALE_VERSION.replace(name, "");
                    let localized = &SCALES[name.as_ref()][language.to_ascii_lowercase()];
                    if !localized.is_null() {
                        event(Level::Info, format_args!("air_quality_scale source=local"));
                        let mut reply = body(
                            StatusCode::OK,
                            "application/json",
                            products::stringify(localized),
                        );
                        reply.headers_mut().insert(
                            header::CACHE_CONTROL,
                            "max-age=31536000, public, s-maxage=31536000"
                                .parse()
                                .unwrap(),
                        );
                        return (reply, Cow::Borrowed(""));
                    }
                    if !name.is_empty() {
                        destination.set_path(&format!("/api/v1/airQualityScale/{language}/{name}"));
                    }
                }
            }
            _ => {}
        }

        let head = parts.method == Method::HEAD;
        let response = self
            .upstream
            .send(
                upstream::Target::Apple("Apple"),
                parts.method,
                destination.clone(),
                apple_headers(parts.headers, ip),
                request_bytes,
            )
            .await;
        let mut payload = match response {
            Ok(payload) => payload,
            Err(upstream::Failure::Timeout) => {
                let response = body(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "text/plain;charset=UTF-8",
                    "Function: 请求超时, 请检查网络后重试".into(),
                );
                return (response, Cow::Borrowed(upstream::Failure::Timeout.stage()));
            }
            Err(failure) => return rejected(StatusCode::INTERNAL_SERVER_ERROR, failure.stage()),
        };
        if !head {
            // WK3 JSON validates the original bytes before falling back to Fetch text.
            let wk3_json = route == Route::Weather3 && products::is_json(&payload.headers);
            if !wk3_json {
                products::worker_text(&mut payload);
            }
            let result = match route {
                _ if products::is_json(&payload.headers) && route != Route::Weather3 => {
                    match products::worker_json(&payload, route == Route::Availability) {
                        Ok(bytes) => Ok(Some(bytes)),
                        Err(message) => {
                            let response = body(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                "text/plain;charset=UTF-8",
                                message.into(),
                            );
                            return (response, Cow::Borrowed("invalid-JSON"));
                        }
                    }
                }
                Route::Weather2 | Route::Weather3 => {
                    products::weather(
                        products::RequestContext {
                            upstream: &self.upstream,
                            url: &destination,
                            settings,
                            ip,
                            public_origin: origin,
                        },
                        &payload,
                        if route == Route::Weather3 { 3 } else { 2 },
                    )
                    .await
                }
                _ => Ok(None),
            };
            let rewritten = match result {
                Ok(rewrite) => rewrite,
                Err(stage) => {
                    return rejected(StatusCode::INTERNAL_SERVER_ERROR, stage.replace(' ', "-"));
                }
            };
            if matches!(
                route,
                Route::Availability | Route::Weather2 | Route::Weather3
            ) {
                event(
                    Level::Info,
                    format_args!(
                        "transform route={} input_bytes={} rewritten={}",
                        route.label(),
                        payload.body.len(),
                        rewritten.is_some()
                    ),
                );
            }
            if wk3_json && rewritten.is_none() {
                products::worker_text(&mut payload);
            }
            if let Some(bytes) = rewritten {
                payload.body = bytes;
                if wk3_json {
                    for name in [
                        "content-encoding",
                        "etag",
                        "last-modified",
                        "content-md5",
                        "digest",
                    ] {
                        payload.headers.remove(name);
                    }
                    payload
                        .headers
                        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
                } else if matches!(route, Route::Weather2 | Route::Weather3) && trusted_peer {
                    payload.headers.append(
                        header::VARY,
                        header::HeaderValue::from_static("X-Forwarded-Host, X-Forwarded-Proto"),
                    );
                }
            }
        }
        // HonoWorkerAdapter.cleanupResponseHeaders marks Fetch's decoded body as identity.
        if let Some(encoding) = payload.headers.get_mut(header::CONTENT_ENCODING)
            && !encoding.is_empty()
        {
            *encoding = header::HeaderValue::from_static("identity");
        }
        payload.headers.remove(header::CONTENT_LENGTH);
        if !head
            && !matches!(
                payload.status,
                StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED
            )
        {
            payload.headers.insert(
                header::CONTENT_LENGTH,
                payload.body.len().to_string().parse().unwrap(),
            );
        }
        let mut reply = Reply::new(Full::new(payload.body));
        *reply.status_mut() = payload.status;
        *reply.headers_mut() = payload.headers;
        (reply, Cow::Borrowed(""))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_parameters_preserve_repeated_encoded_apple_values() {
        let mut url = Url::parse(
            "https://weatherkit.apple.com/?x=a%2Bb&Weather.Provider=QWeather&x=a+b&key=",
        )
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("$argument", "Weather.Provider=WeatherKit".parse().unwrap());
        filter_query(&mut url, &headers);
        assert!(url.query().unwrap().contains("Weather.Provider="));
        headers.clear();
        filter_query(&mut url, &headers);
        assert_eq!(url.query(), Some("x=a%2Bb&x=a+b&key="));
    }

    #[test]
    fn forwarding_requires_an_explicit_tcp_peer_and_one_address_source() {
        let mut config = Config::load(None).unwrap();
        let peer = Some("::ffff:192.0.2.2".parse().unwrap());
        config.trusted_proxy_ips.clear();
        assert!(!trusted_proxy(&config, peer));
        config.socket = Some("test.sock".into());
        assert!(trusted_proxy(&config, None));
        config.trusted_proxy_ips = ["192.0.2.2".parse().unwrap()].into();
        assert!(trusted_proxy(&config, peer));
        assert!(!trusted_proxy(&config, Some("192.0.2.3".parse().unwrap())));
        assert!(trusted_proxy(&config, None));
        config.client_ip_header = ClientIpHeader::ForwardedFor;
        let mut headers = HeaderMap::new();
        headers.append("x-forwarded-for", "192.0.2.1".parse().unwrap());
        headers.append(
            "x-forwarded-for",
            "2001:db8::1, ::ffff:192.0.2.2".parse().unwrap(),
        );
        assert_eq!(
            forwarded_ip(&headers, &config),
            Some("2001:db8::1".parse().unwrap())
        );
        headers.append("x-forwarded-for", "invalid".parse().unwrap());
        assert_eq!(forwarded_ip(&headers, &config), None);

        config.client_ip_header = ClientIpHeader::Cloudflare;
        headers.insert("x-forwarded-for", "192.0.2.3".parse().unwrap());
        assert_eq!(forwarded_ip(&headers, &config), None);
        headers.append("cf-connecting-ip", "192.0.2.1".parse().unwrap());
        headers.append("cf-connecting-ip", "192.0.2.2".parse().unwrap());
        assert_eq!(forwarded_ip(&headers, &config), None);
    }

    #[test]
    fn apple_headers_follow_hono_and_rebuild_client_ip() {
        let mut headers = HeaderMap::new();
        headers.insert("cf-connecting-ip", "invalid".parse().unwrap());
        headers.insert(
            "x-forwarded-for",
            "::ffff:192.0.2.1, 192.0.2.2".parse().unwrap(),
        );
        headers.insert("connection", "foo, Upgrade".parse().unwrap());
        headers.insert("foo", "bar".parse().unwrap());
        headers.insert("forwarded", "for=192.0.2.45".parse().unwrap());
        headers.insert("x-forwarded-host", "weather.example".parse().unwrap());
        headers.insert("x-forwarded-proto", "https".parse().unwrap());
        headers.insert("if-none-match", "test".parse().unwrap());
        headers.insert("$argument", "".parse().unwrap());
        headers.insert("authorization", "Bearer example".parse().unwrap());
        let mut config = Config::load(None).unwrap();
        config.client_ip_header = ClientIpHeader::ForwardedFor;
        config.trusted_proxy_ips = ["192.0.2.2".parse().unwrap()].into();
        let ip = forwarded_ip(&headers, &config);
        assert_eq!(ip.unwrap().to_string(), "192.0.2.1");
        let result = apple_headers(headers, ip);
        assert_eq!(result["x-forwarded-for"], "192.0.2.1");
        assert!(!result.contains_key("forwarded"));
        assert_eq!(result["foo"], "bar");
        assert_eq!(result["x-forwarded-host"], "weather.example");
        assert_eq!(result["$argument"], "");
        assert!(!result.contains_key("connection"));
        assert!(!result.contains_key("x-forwarded-proto"));
        assert!(!result.contains_key("if-none-match"));
        assert!(result.get("cf-connecting-ip").is_none());
        assert_eq!(result["authorization"], "Bearer example");
    }
}
