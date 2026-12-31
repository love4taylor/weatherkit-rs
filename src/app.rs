// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted request routing and air quality scale handling from NSRingo/WeatherKit
// (src/process/Request.mjs and src/class/AirQualityScale.mjs) for this Rust service.
// Upstream AirQualityScale authors: Virgil Clyne & Wordless Echo.

use crate::{
    compression::Compression,
    config::{ClientIpHeader, Config, SettingsError, override_object, parse_origin},
    diagnostics::{self, Level, event},
    products,
    reply::{Reply, body, plain},
    site::Site,
    upstream::{self, Upstream},
};
use bytes::{Bytes, BytesMut};
use http_body_util::{BodyExt, Full};
use hyper::{
    HeaderMap, Method, Request, StatusCode,
    body::{Body, Incoming},
    header,
    http::uri::Authority,
};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::HashMap,
    io,
    net::IpAddr,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use url::Url;

const APPLE: &str = "https://weatherkit.apple.com";
const PREFIX: &str = "/weatherkit.apple.com";
const MAX_BODY_READS: usize = 16;
const ALERT_WINDOW: Duration = Duration::from_secs(60);

pub struct App {
    config: Config,
    site: Site,
    upstream: Upstream,
    requests: Option<Arc<Semaphore>>,
    body_reads: Semaphore,
    alert_window: Mutex<AlertWindow>,
    apple: Url,
}

struct AlertWindow {
    started: Instant,
    total: usize,
    by_ip: HashMap<Option<IpAddr>, usize>,
}

impl AlertWindow {
    fn new(started: Instant) -> Self {
        Self {
            started,
            total: 0,
            by_ip: HashMap::new(),
        }
    }

    fn admit(&mut self, now: Instant, ip: Option<IpAddr>, config: &Config) -> Result<(), u64> {
        if now.duration_since(self.started) >= ALERT_WINDOW {
            *self = Self::new(now);
        }
        // Only admitted clients occupy entries, bounded by the instance quota.
        if self.total >= config.alert_requests_per_minute
            || self.by_ip.get(&ip).copied().unwrap_or(0) >= config.alert_requests_per_minute_per_ip
        {
            return Err(ALERT_WINDOW.as_secs() - now.duration_since(self.started).as_secs());
        }
        self.total += 1;
        *self.by_ip.entry(ip).or_default() += 1;
        Ok(())
    }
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
        let apple = explicit || public_host;
        if apple && path.starts_with("/api/v1/availability/") {
            Self::Availability
        } else if apple && path.starts_with("/api/v1/airQualityScale/") {
            Self::Scale
        } else if apple && path == "/api/v1/weatherAlerts" {
            Self::Alerts
        } else if apple && path.starts_with("/api/v2/weather/") {
            Self::Weather2
        } else if apple && path.starts_with("/api/v3/weather/") {
            Self::Weather3
        } else if !explicit
            && (matches!(
                path,
                "/" | "/llms.txt" | "/index.md" | "/favicon.ico" | "/favicon.svg" | "/modules"
            ) || path.starts_with("/assets/")
                || path.starts_with("/modules/"))
        {
            Self::Site
        } else if explicit || public_host {
            Self::Apple
        } else {
            Self::Invalid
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
    config.trust_proxy
        && match peer {
            Some(ip) => config
                .trusted_proxy_ips
                .as_ref()
                .is_some_and(|ips| ips.contains(&ip.to_canonical())),
            // Unix sockets have no peer IP. Access is controlled by socket permissions.
            None => config.socket.is_some() && config.trusted_proxy_ips.is_none(),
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

fn forwarded_scheme(headers: &HeaderMap, proxy: bool, encrypted: bool) -> &'static str {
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
    if encrypted { "https" } else { "http" }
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

fn query(
    raw: Option<&str>,
    argument: Option<&str>,
    module_arguments: bool,
) -> Result<(Option<String>, Value), SettingsError> {
    fn module_pair(pair: &str) -> Option<(String, String)> {
        // qs.parse discards everything from the second literal '=' before decoding.
        let end = pair
            .match_indices('=')
            .nth(1)
            .map_or(pair.len(), |(i, _)| i);
        url::form_urlencoded::parse(&pair.as_bytes()[..end])
            .into_owned()
            .next()
    }
    let options = |key: &str| key.as_bytes().first().is_some_and(u8::is_ascii_uppercase);
    let mut overrides = Vec::new();
    let mut forwarded = Vec::new();
    for pair in raw
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
    {
        if let Some((key, value)) = module_pair(pair) {
            if options(&key) {
                overrides.push((key, value));
            } else if key != "endpoint" {
                forwarded.push(pair);
            }
        }
    }
    // Hono v4.0.0 assigns the raw string after the one-time argument parser ran.
    let args = if !module_arguments {
        serde_json::json!({})
    } else if let Some(argument) = argument {
        override_object(
            argument
                .trim_start_matches('?')
                .split('&')
                .filter_map(module_pair),
        )?
    } else {
        override_object(overrides)?
    };
    Ok(((!forwarded.is_empty()).then(|| forwarded.join("&")), args))
}

async fn request_body(mut stream: Incoming, limit: usize) -> Result<Bytes, StatusCode> {
    if stream
        .size_hint()
        .upper()
        .is_some_and(|known| known > limit as u64)
    {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let collect = async {
        let mut result = BytesMut::new();
        while let Some(frame) = stream.frame().await {
            if let Ok(bytes) = frame.map_err(|_| StatusCode::BAD_REQUEST)?.into_data() {
                if bytes.len() > limit.saturating_sub(result.len()) {
                    return Err(StatusCode::PAYLOAD_TOO_LARGE);
                }
                result.extend_from_slice(&bytes);
            }
        }
        Ok(result.freeze())
    };
    tokio::time::timeout(Duration::from_secs(15), collect)
        .await
        .unwrap_or(Err(StatusCode::REQUEST_TIMEOUT))
}

fn rejected(status: StatusCode, stage: impl Into<Cow<'static, str>>) -> (Reply, Cow<'static, str>) {
    let mut response = plain(
        status,
        status.canonical_reason().unwrap_or("Request failed"),
    );
    if status == StatusCode::SERVICE_UNAVAILABLE {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, "1".parse().unwrap());
    }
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
        "host",
        "content-length",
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
    LazyLock::new(|| regex::Regex::new(r"\.\d+$").unwrap());

impl App {
    #[cfg(test)]
    pub fn with_fixture_origin(mut self, origin: Url) -> Self {
        self.upstream.fixture_origin = Some(origin);
        self
    }

    pub fn new(config: Config) -> io::Result<Self> {
        let site = Site::new(&config);
        let requests = upstream::permits(config.concurrent_requests)?;
        let body_limit = match config.concurrent_requests {
            0 => MAX_BODY_READS,
            limit => limit.min(MAX_BODY_READS),
        };
        let upstream = Upstream::new(
            config.concurrent_upstreams,
            config.max_response,
            config.upstream_timeout,
        )?;
        Ok(Self {
            config,
            site,
            upstream,
            requests,
            body_reads: Semaphore::new(body_limit),
            alert_window: Mutex::new(AlertWindow::new(Instant::now())),
            apple: Url::parse(APPLE).unwrap(),
        })
    }

    pub async fn handle(
        &self,
        request: Request<Incoming>,
        peer: Option<IpAddr>,
        encrypted: bool,
    ) -> Reply {
        let started = Instant::now();
        let trust_proxy = trusted_proxy(&self.config, peer);
        let ip = trust_proxy
            .then(|| forwarded_ip(request.headers(), &self.config))
            .flatten()
            .or_else(|| peer.map(|ip| ip.to_canonical()));
        let scheme = forwarded_scheme(request.headers(), trust_proxy, encrypted);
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
        let forwarded_host = trust_proxy
            .then(|| {
                request
                    .headers()
                    .get("x-forwarded-host")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.split(',').next())
                    .and_then(|value| value.trim().parse::<Authority>().ok())
            })
            .flatten();
        let request_origin = self
            .config
            .public_origin
            .is_none()
            .then(|| {
                forwarded_host
                    .iter()
                    .chain(&host)
                    .find_map(|authority| parse_origin(&format!("{scheme}://{authority}")))
            })
            .flatten();
        let origin = self
            .config
            .public_origin
            .as_ref()
            .or(request_origin.as_ref());
        let public_host = if let Some(configured) = &self.config.public_origin {
            let is_configured = |authority: &Authority| {
                configured
                    .host_str()
                    .is_some_and(|host| host.eq_ignore_ascii_case(authority.host()))
            };
            forwarded_host.as_ref().is_some_and(is_configured)
                || host.as_ref().is_some_and(|authority| {
                    let host = authority.host().to_ascii_lowercase();
                    host.trim_matches(['[', ']'])
                        .parse::<IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
                        || host == "localhost"
                        || host.starts_with("weatherkit.")
                        || host.starts_with("dev.weatherkit.")
                        || is_configured(authority)
                })
        } else {
            origin.is_some()
        };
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
            let (mut reply, stage) = self.dispatch(request, route, apple_path, ip, origin).await;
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
    ) -> (Reply, Cow<'static, str>) {
        let (mut parts, stream) = request.into_parts();
        // Slow uploads have a separate budget. Bodyless requests skip it entirely.
        let request_bytes = if stream.is_end_stream() {
            Bytes::new()
        } else {
            let Ok(_reader) = self.body_reads.try_acquire() else {
                return rejected(StatusCode::SERVICE_UNAVAILABLE, "inbound-body-concurrency");
            };
            match request_body(stream, self.config.max_request).await {
                Ok(bytes) => bytes,
                Err(status) => return rejected(status, "inbound-body"),
            }
        };
        let Ok(permit) = self
            .requests
            .as_ref()
            .map(|pool| pool.clone().try_acquire_owned())
            .transpose()
        else {
            return rejected(StatusCode::SERVICE_UNAVAILABLE, "inbound-concurrency");
        };
        let compression = Compression::negotiate(&parts.headers);
        if route == Route::Site {
            if !matches!(parts.method, Method::GET | Method::HEAD) {
                return rejected(StatusCode::METHOD_NOT_ALLOWED, "route");
            }
            let reply = self
                .site
                .handle(path, origin)
                .await
                .unwrap_or_else(|| plain(StatusCode::NOT_FOUND, "Not Found"));
            return (compression.apply(reply, permit).await, Cow::Borrowed(""));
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
        let argument = parts.headers.get("$argument").map(|value| value.to_str());
        let argument = match argument.transpose() {
            Ok(argument) => argument.filter(|value| !value.is_empty()),
            Err(_) => {
                return rejected(
                    StatusCode::BAD_REQUEST,
                    "settings source=header field=$argument reason=invalid-header-encoding",
                );
            }
        };
        let settings_rejected = |error: SettingsError| {
            let source = if !self.config.module_arguments {
                "server"
            } else if argument.is_some() {
                "header"
            } else {
                "query"
            };
            rejected(
                StatusCode::BAD_REQUEST,
                format!(
                    "settings source={source} field={} reason={}",
                    error.field, error.reason
                ),
            )
        };
        let (forwarded, argument) =
            match query(parts.uri.query(), argument, self.config.module_arguments) {
                Ok(parsed) => parsed,
                Err(error) => return settings_rejected(error),
            };
        let settings = match self.config.for_request(argument) {
            Ok(settings) => settings,
            Err(error) => return settings_rejected(error),
        };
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
        destination.set_query(forwarded.as_deref());
        match route {
            Route::Alerts => {
                if let Err(seconds) =
                    self.alert_window
                        .lock()
                        .unwrap()
                        .admit(Instant::now(), ip, &self.config)
                {
                    let (mut reply, stage) =
                        rejected(StatusCode::TOO_MANY_REQUESTS, "alert-rate-limit");
                    let headers = reply.headers_mut();
                    headers.insert(header::RETRY_AFTER, seconds.into());
                    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
                    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
                    return (reply, stage);
                }
                let alerts = products::alert_details(
                    &self.upstream,
                    &destination,
                    &settings,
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
                    serde_json::to_vec(&alerts).unwrap().into(),
                );
                reply
                    .headers_mut()
                    .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
                reply
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, "max-age=0".parse().unwrap());
                return (compression.apply(reply, permit).await, Cow::Borrowed(""));
            }
            Route::Scale => {
                if let Some((language, name)) = path
                    .strip_prefix("/api/v1/airQualityScale/")
                    .and_then(|rest| rest.split_once('/'))
                    && !name.contains('/')
                    && language
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                {
                    let name = SCALE_VERSION.replace(name, "");
                    let localized = &SCALES[name.as_ref()][language.to_ascii_lowercase()];
                    if !localized.is_null() {
                        event(Level::Info, format_args!("air_quality_scale source=local"));
                        let mut reply = body(
                            StatusCode::OK,
                            "application/json",
                            serde_json::to_vec(localized).unwrap().into(),
                        );
                        reply.headers_mut().insert(
                            header::CACHE_CONTROL,
                            "max-age=31536000, public, s-maxage=31536000"
                                .parse()
                                .unwrap(),
                        );
                        return (compression.apply(reply, permit).await, Cow::Borrowed(""));
                    }
                    destination.set_path(&format!("/api/v1/airQualityScale/{language}/{name}"));
                }
            }
            _ => {}
        }

        let head = parts.method == Method::HEAD;
        let auto_encoding = !parts.headers.contains_key(header::ACCEPT_ENCODING);
        let response = self
            .upstream
            .send(
                upstream::Target::Apple("Apple"),
                parts.method,
                destination.clone(),
                apple_headers(parts.headers, ip),
                request_bytes,
                None,
            )
            .await;
        let mut payload = match response {
            Ok(payload) => payload,
            Err(failure) => return rejected(StatusCode::INTERNAL_SERVER_ERROR, failure.stage()),
        };
        let mut modified = false;
        if !head {
            let result = match route {
                Route::Availability => products::availability(&payload, self.config.max_response),
                Route::Weather2 | Route::Weather3 => {
                    products::weather(
                        products::RequestContext {
                            upstream: &self.upstream,
                            url: &destination,
                            settings: &settings,
                            ip,
                            public_origin: origin,
                        },
                        &payload,
                        if route == Route::Weather3 { 3 } else { 2 },
                        self.config.max_response,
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
            if let Some(bytes) = rewritten {
                modified = true;
                payload.body = bytes;
                for name in ["content-encoding", "etag", "last-modified"] {
                    payload.headers.remove(name);
                }
                if route == Route::Weather3 && products::is_json(&payload.headers) {
                    payload
                        .headers
                        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
                } else if matches!(route, Route::Weather2 | Route::Weather3)
                    && self.config.public_origin.is_none()
                    && self.config.trust_proxy
                {
                    payload.headers.append(
                        header::VARY,
                        header::HeaderValue::from_static("X-Forwarded-Host, X-Forwarded-Proto"),
                    );
                }
            }
        }
        // Fetch negotiates compression even when the downstream client didn't.
        let encoded = payload.headers.contains_key(header::CONTENT_ENCODING);
        if encoded {
            Compression::vary(&mut payload.headers);
        }
        let decode_response = auto_encoding && encoded;
        if decode_response {
            let Some(bytes) = upstream::decoded(&payload, self.config.max_response) else {
                return rejected(StatusCode::INTERNAL_SERVER_ERROR, "upstream-decode");
            };
            payload.body = bytes;
            Compression::mark_decoded(&mut payload.headers);
        }
        if modified || decode_response {
            for name in ["content-md5", "digest", "content-digest", "repr-digest"] {
                payload.headers.remove(name);
            }
        }
        if !head || decode_response {
            payload.headers.remove(header::CONTENT_LENGTH);
        }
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
        if modified {
            reply = compression.apply(reply, permit).await;
        }
        (reply, Cow::Borrowed(""))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_quotas_reset_together_and_round_up_retry_delay() {
        let mut config = Config::load().unwrap();
        config.alert_requests_per_minute = 2;
        config.alert_requests_per_minute_per_ip = 1;
        let now = Instant::now();
        let mut window = AlertWindow::new(now);
        let first = Some("192.0.2.1".parse().unwrap());
        let second = Some("192.0.2.2".parse().unwrap());
        assert_eq!(window.admit(now, None, &config), Ok(()));
        assert_eq!(window.admit(now, None, &config), Err(60));
        assert_eq!(window.admit(now, first, &config), Ok(()));
        let reset = now + ALERT_WINDOW;
        assert_eq!(
            window.admit(reset - Duration::from_millis(1), second, &config),
            Err(1)
        );
        assert_eq!(window.by_ip.len(), 2);
        assert_eq!(window.admit(reset, first, &config), Ok(()));
        assert_eq!(window.admit(reset, None, &config), Ok(()));
    }

    #[test]
    fn request_parameters_preserve_repeated_encoded_apple_values() {
        let (forwarded, options) = query(
            Some("x=a%2Bb&Weather.Provider=QWeather&x=a+b&endpoint=evil.example&key="),
            Some("Weather.Provider=WeatherKit"),
            true,
        )
        .unwrap();
        assert_eq!(forwarded.as_deref(), Some("x=a%2Bb&x=a+b&key="));
        assert_eq!(options["Weather"]["Provider"], "WeatherKit");
    }

    #[test]
    fn forwarding_requires_an_explicit_tcp_peer_and_one_address_source() {
        let mut config = Config::load().unwrap();
        let peer = Some("::ffff:192.0.2.2".parse().unwrap());
        config.trust_proxy = true;
        config.trusted_proxy_ips = None;
        assert!(!trusted_proxy(&config, peer));
        config.socket = Some("test.sock".into());
        assert!(trusted_proxy(&config, None));
        config.trusted_proxy_ips = Some(Default::default());
        assert!(!trusted_proxy(&config, None));
        assert!(!trusted_proxy(&config, peer));
        config.trusted_proxy_ips = Some(["192.0.2.2".parse().unwrap()].into());
        assert!(trusted_proxy(&config, peer));
        assert!(!trusted_proxy(&config, Some("192.0.2.3".parse().unwrap())));
        config.trust_proxy = false;
        assert!(!trusted_proxy(&config, peer));

        config.trust_proxy = true;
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
        let mut config = Config::load().unwrap();
        config.trust_proxy = true;
        config.client_ip_header = ClientIpHeader::ForwardedFor;
        config.trusted_proxy_ips = Some(["192.0.2.2".parse().unwrap()].into());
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
