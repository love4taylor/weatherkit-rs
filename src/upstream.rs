mod cookies;

use crate::diagnostics::{self, Level, enabled, event};
use bytes::{Bytes, BytesMut};
use cookies::CookieJar;
use http_body_util::{BodyExt, Full};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode,
    body::{Body, Incoming},
    header,
};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{self, Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioTimer},
};
use std::{
    error::Error,
    io::{self, Read},
    net::IpAddr,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use tokio_rustls::rustls;
use url::Url;

#[derive(Clone, Copy)]
pub enum Target {
    Apple(&'static str),
    ColorfulClouds(&'static str),
    QWeather(&'static str),
    QWeatherWeb,
    Waqi(&'static str),
}

impl Target {
    pub fn name(self) -> &'static str {
        match self {
            Self::QWeatherWeb => "QWeather.FetchWeatherAlertPage",
            Self::Apple(name)
            | Self::ColorfulClouds(name)
            | Self::QWeather(name)
            | Self::Waqi(name) => name,
        }
    }
}

#[derive(Clone)]
pub struct Upstream {
    http: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    cookies: Arc<OnceLock<CookieJar>>,
    permits: Option<Arc<Semaphore>>,
    limit: usize,
    timeout: Duration,
    #[cfg(test)]
    pub fixture_origin: Option<Url>,
}

pub struct Payload {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
    decoded: Option<Bytes>,
}

#[derive(Clone, Copy)]
pub enum Failure {
    Busy,
    Timeout,
    Request,
    Limit,
}

impl Failure {
    fn from_request(error: legacy::Error) -> Self {
        let mut cause = error.source();
        while let Some(err) = cause {
            if err
                .downcast_ref::<hyper::Error>()
                .is_some_and(hyper::Error::is_timeout)
                || err
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::TimedOut)
            {
                return Self::Timeout;
            }
            cause = err.source();
        }
        Self::Request
    }

    pub fn stage(self) -> &'static str {
        match self {
            Self::Busy => "upstream-concurrency",
            Self::Timeout => "upstream-timeout",
            Self::Request => "upstream-io",
            Self::Limit => "upstream-size",
        }
    }
}

pub fn permits(limit: usize) -> io::Result<Option<Arc<Semaphore>>> {
    if limit > Semaphore::MAX_PERMITS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "concurrency exceeds semaphore capacity",
        ));
    }
    Ok((limit != 0).then(|| Arc::new(Semaphore::new(limit))))
}

pub fn strip_hop_headers(headers: &mut HeaderMap) {
    let nominated: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| header::HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in nominated {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

pub fn ip_headers(headers: &mut HeaderMap, ip: Option<IpAddr>) {
    headers.remove(header::FORWARDED);
    for name in ["x-forwarded-for", "x-real-ip"] {
        headers.remove(name);
        if let Some(ip) = ip {
            headers.insert(name, ip.to_string().parse().unwrap());
        }
    }
}

// Hono reads Fetch Headers, which exposes a single value for each request field.
pub fn combine_request_headers(headers: &mut HeaderMap) {
    if headers.len() == headers.keys_len() {
        return;
    }
    let repeated: Vec<_> = headers
        .keys()
        .filter(|name| headers.get_all(*name).iter().nth(1).is_some())
        .cloned()
        .collect();
    for name in repeated {
        let separator = if name == header::COOKIE { b"; " } else { b", " };
        let values = headers.get_all(&name);
        let mut iter = values.iter();
        let mut joined = iter.next().unwrap().as_bytes().to_vec();
        for value in iter {
            joined.extend_from_slice(separator);
            joined.extend_from_slice(value.as_bytes());
        }
        let mut value = header::HeaderValue::from_bytes(&joined).unwrap();
        value.set_sensitive(values.iter().any(header::HeaderValue::is_sensitive));
        headers.insert(name, value);
    }
}

// Apply the defaults of the official Node Fetch adapter before logging and
// before tests substitute a loopback HTTP URL for the original HTTPS target.
fn fetch_headers(headers: &mut HeaderMap, url: &Url) {
    use header::HeaderValue;
    for (name, default) in [
        (header::ACCEPT, "*/*"),
        (header::ACCEPT_LANGUAGE, "*"),
        (header::USER_AGENT, env!("CARGO_PKG_NAME")),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(default));
    }
    headers.insert("sec-fetch-mode", HeaderValue::from_static("cors"));
    if headers.contains_key(header::RANGE) {
        headers.append(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        combine_request_headers(headers);
    } else {
        let encodings = if url.scheme() == "https" {
            "br, gzip, deflate, zstd"
        } else {
            "gzip, deflate"
        };
        headers
            .entry(header::ACCEPT_ENCODING)
            .or_insert(HeaderValue::from_static(encodings));
    }
    if [
        header::IF_MODIFIED_SINCE,
        header::IF_UNMODIFIED_SINCE,
        header::IF_MATCH,
        header::IF_RANGE,
    ]
    .iter()
    .any(|name| headers.contains_key(name))
    {
        for name in [header::PRAGMA, header::CACHE_CONTROL] {
            headers
                .entry(name)
                .or_insert(HeaderValue::from_static("no-cache"));
        }
    }
}

// Retry only when the HTTP/2 peer indicates it did not process the request.
fn refused_stream(error: &legacy::Error) -> bool {
    let Some(err) = error
        .source()
        .and_then(Error::source)
        .and_then(|e| e.downcast_ref::<h2::Error>())
    else {
        return false;
    };
    err.is_remote()
        && ((err.is_go_away() && err.reason() == Some(h2::Reason::NO_ERROR))
            || (err.is_reset() && err.reason() == Some(h2::Reason::REFUSED_STREAM)))
}

impl Upstream {
    pub fn new(concurrency: usize, limit: usize, timeout: Duration) -> io::Result<Self> {
        let mut tcp = HttpConnector::new();
        tcp.enforce_http(false);
        tcp.set_nodelay(true);
        tcp.set_keepalive(Some(Duration::from_secs(15)));
        tcp.set_keepalive_interval(Some(Duration::from_secs(15)));
        tcp.set_keepalive_retries(Some(3));
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let connector = HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(provider)
            .map_err(io::Error::other)?
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .wrap_connector(tcp);
        let http = Client::builder(TokioExecutor::new())
            .timer(TokioTimer::new())
            .pool_timer(TokioTimer::new())
            .build(connector);
        Ok(Self {
            http,
            cookies: Arc::default(),
            permits: permits(concurrency)?,
            limit,
            timeout,
            #[cfg(test)]
            fixture_origin: None,
        })
    }

    pub async fn send(
        &self,
        destination: Target,
        method: Method,
        url: Url,
        mut headers: HeaderMap,
        body: Bytes,
        timeout: Option<Duration>,
    ) -> Result<Payload, Failure> {
        let started = enabled(Level::Error).then(Instant::now);
        let target = destination.name();
        // @nsnanocat/util's auto-cookie: false skips installing fetch-cookie
        // but an already wrapped global fetch still uses its shared jar.
        let jar = if matches!(destination, Target::QWeatherWeb) {
            self.cookies.get()
        } else {
            Some(self.cookies.get_or_init(CookieJar::default))
        };
        if let Some(jar) = jar {
            jar.apply(&url, &mut headers);
        }
        fetch_headers(&mut headers, &url);
        if enabled(Level::Debug) {
            let stage = format!("{target}.request");
            if diagnostics::raw_debug() {
                event(
                    Level::Debug,
                    format_args!("url stage={stage} method={method} url={:?}", url.as_str()),
                );
            }
            diagnostics::headers(&stage, &headers);
            diagnostics::body(&stage, &body);
        }
        let result = self
            .fetch((target, jar), method, url, headers, body, timeout)
            .await;
        if let Some(started) = started {
            let elapsed = started.elapsed().as_millis();
            match &result {
                Ok(payload) => {
                    let status = payload.status.as_u16();
                    let level = if !payload.status.is_success()
                        && !matches!(destination, Target::Apple(_))
                    {
                        Level::Warn
                    } else {
                        Level::for_status(payload.status)
                    };
                    event(
                        level,
                        format_args!(
                            "upstream target={target} status={status} duration_ms={elapsed} bytes={} content_type={}",
                            payload.body.len(),
                            diagnostics::format(&payload.headers)
                        ),
                    );
                    if payload.decoded.is_none() {
                        event(
                            Level::Warn,
                            format_args!("upstream target={target} reason=decode-unavailable"),
                        );
                    }
                    if enabled(Level::Debug)
                        && let Some(decoded) = &payload.decoded
                        && decoded.as_ptr() != payload.body.as_ptr()
                    {
                        diagnostics::body(&format!("{target}.decoded"), decoded);
                    }
                }
                Err(failure) => event(
                    Level::Warn,
                    format_args!(
                        "upstream target={target} failed={} duration_ms={elapsed}",
                        failure.stage()
                    ),
                ),
            }
        }
        result
    }

    async fn request(
        &self,
        method: Method,
        url: &Url,
        headers: HeaderMap,
        body: Bytes,
    ) -> Result<Response<Incoming>, Failure> {
        // Node Fetch rejects these fields before dispatching the request.
        if ["keep-alive", "upgrade", "transfer-encoding", "expect"]
            .iter()
            .any(|name| headers.contains_key(*name))
        {
            return Err(Failure::Request);
        }
        #[cfg(test)]
        let (url, headers) = if let Some(origin) = &self.fixture_origin {
            let mut headers = headers;
            headers.insert("x-fixture-host", url.host_str().unwrap().parse().unwrap());
            let mut local = origin.clone();
            local.set_path(url.path());
            local.set_query(url.query());
            (local, headers)
        } else {
            (url.clone(), headers)
        };
        let mut request = Request::builder()
            .method(method)
            .uri(url.as_str())
            .body(Full::new(body))
            .map_err(|_| Failure::Request)?;
        *request.headers_mut() = headers;
        for _ in 0..2 {
            match self.http.request(request.clone()).await {
                Err(error) if refused_stream(&error) => continue,
                result => return result.map_err(Failure::from_request),
            }
        }
        self.http
            .request(request)
            .await
            .map_err(Failure::from_request)
    }

    async fn fetch(
        &self,
        (target, jar): (&str, Option<&CookieJar>),
        method: Method,
        url: Url,
        headers: HeaderMap,
        body: Bytes,
        timeout: Option<Duration>,
    ) -> Result<Payload, Failure> {
        let _permit = self
            .permits
            .as_ref()
            .map(|pool| pool.try_acquire())
            .transpose()
            .map_err(|_| Failure::Busy)?;
        let is_head = method == Method::HEAD;
        let fetch = async {
            let response = self.request(method, &url, headers, body).await?;
            if let Some(jar) = jar {
                jar.store(&url, response.headers());
            }
            let response_stage = enabled(Level::Debug).then(|| format!("{target}.response"));
            if let Some(stage) = &response_stage {
                diagnostics::headers(stage, response.headers());
            }
            if !is_head
                && response
                    .body()
                    .size_hint()
                    .exact()
                    .is_some_and(|length| length > self.limit as u64)
            {
                return Err(Failure::Limit);
            }
            let (parts, mut stream) = response.into_parts();
            let status = parts.status;
            let mut headers = parts.headers;
            let mut bytes = BytesMut::new();
            while let Some(frame) = stream.frame().await {
                let Ok(chunk) = frame.map_err(|_| Failure::Request)?.into_data() else {
                    continue;
                };
                if chunk.len() > self.limit.saturating_sub(bytes.len()) {
                    return Err(Failure::Limit);
                }
                bytes.extend_from_slice(&chunk);
            }
            strip_hop_headers(&mut headers);
            let body = bytes.freeze();
            if let Some(stage) = &response_stage {
                diagnostics::body(stage, &body);
            }
            let encodings: Vec<_> = headers
                .get_all(header::CONTENT_ENCODING)
                .iter()
                .cloned()
                .collect();
            let decoded = if encodings.is_empty() || body.is_empty() {
                Some(body.clone())
            } else {
                let encoded = body.clone();
                let limit = self.limit;
                tokio::task::spawn_blocking(move || decode_body(encoded, &encodings, limit))
                    .await
                    .map_err(|_| Failure::Request)??
            };
            Ok(Payload {
                status,
                headers,
                body,
                decoded,
            })
        };
        tokio::time::timeout(timeout.unwrap_or(self.timeout), fetch)
            .await
            .map_err(|_| Failure::Timeout)?
    }

    pub async fn provider(
        &self,
        target: Target,
        url: Url,
        mut headers: HeaderMap,
        ip: Option<IpAddr>,
        timeout: Option<Duration>,
    ) -> Option<Bytes> {
        // Each caller constructs a URL with an approved destination before
        // entering this method. Redirects are disabled on the shared client.
        ip_headers(&mut headers, ip);
        let payload = self
            .send(target, Method::GET, url, headers, Bytes::new(), timeout)
            .await
            .ok()?;
        if !payload.status.is_success() {
            return None;
        }
        payload.decoded
    }
}

pub fn decoded(payload: &Payload, limit: usize) -> Option<Bytes> {
    payload
        .decoded
        .as_ref()
        .filter(|body| body.len() <= limit)
        .cloned()
}

fn decode_body(
    mut data: Bytes,
    encodings: &[hyper::header::HeaderValue],
    limit: usize,
) -> Result<Option<Bytes>, Failure> {
    let Ok(encodings) = encodings
        .iter()
        .map(|header| header.to_str())
        .collect::<Result<Vec<_>, _>>()
    else {
        return Ok(None);
    };
    for coding in encodings
        .into_iter()
        .rev()
        .flat_map(|value| value.rsplit(','))
        .map(str::trim)
    {
        let raw = data.as_ref();
        let reader: Box<dyn Read> = match coding.to_ascii_lowercase().as_str() {
            "identity" => continue,
            "gzip" | "x-gzip" => Box::new(flate2::read::MultiGzDecoder::new(raw)),
            // Node Fetch checks the compression method nibble for a zlib wrapper.
            "deflate" if raw.first().is_some_and(|byte| byte & 0x0f == 8) => {
                Box::new(flate2::read::ZlibDecoder::new(raw))
            }
            "deflate" => Box::new(flate2::read::DeflateDecoder::new(raw)),
            "br" => Box::new(brotli::Decompressor::new(raw, 4096)),
            "zstd" => {
                let Ok(mut decoder) = zstd::Decoder::with_buffer(raw) else {
                    return Ok(None);
                };
                // HTTP zstd frames have an 8 MiB window limit.
                if decoder.window_log_max(23).is_err() {
                    return Ok(None);
                }
                Box::new(decoder)
            }
            _ => return Ok(None),
        };
        let mut output = Vec::new();
        let result = reader
            .take(limit.saturating_add(1) as u64)
            .read_to_end(&mut output);
        if output.len() > limit {
            return Err(Failure::Limit);
        }
        if result.is_err() {
            return Ok(None);
        }
        data = output.into();
    }
    Ok(Some(data))
}
