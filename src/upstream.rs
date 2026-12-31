use crate::diagnostics::{self, Level, enabled, event};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{HeaderMap, Method, Request, Response, StatusCode, body::Incoming, header};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{self, Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioTimer},
};
use std::{
    error::Error,
    io::{self, Read},
    net::IpAddr,
    time::{Duration, Instant},
};
use url::Url;

// The Worker uses the default timeout from @nsnanocat/util/polyfill/fetch.
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub enum Target {
    Apple(&'static str),
    ColorfulClouds(&'static str),
    QWeather(&'static str),
    QWeatherAlert,
    QWeatherWeb,
    Waqi(&'static str),
}

impl Target {
    pub fn name(self) -> &'static str {
        match self {
            Self::QWeatherAlert => "QWeather.WeatherAlert",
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
    pub(crate) locations: crate::providers::grid::LocationCache,
    http: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    #[cfg(test)]
    pub fixture_origin: Option<Url>,
}

pub struct Payload {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Payload {
    // Fetch uses TextDecoder for response.body, keeping bodyBytes for binary formats.
    pub fn decode_text(&mut self) {
        if self.body.starts_with(b"\xef\xbb\xbf") {
            self.body = self.body.slice(3..);
        }
        if let std::borrow::Cow::Owned(text) = String::from_utf8_lossy(&self.body) {
            self.body = Bytes::from(text);
        }
    }
}

#[derive(Clone, Copy)]
pub enum Failure {
    Timeout,
    Request,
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
            Self::Timeout => "upstream-timeout",
            Self::Request => "upstream-io",
        }
    }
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
    pub fn new() -> io::Result<Self> {
        let mut tcp = HttpConnector::new();
        tcp.enforce_http(false);
        tcp.set_nodelay(true);
        tcp.set_keepalive(Some(Duration::from_secs(15)));
        tcp.set_keepalive_interval(Some(Duration::from_secs(15)));
        tcp.set_keepalive_retries(Some(3));
        let connector = HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(crate::tls_provider())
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
            locations: Default::default(),
            http,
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
    ) -> Result<Payload, Failure> {
        let started = enabled(Level::Error).then(Instant::now);
        let target = destination.name();
        // workerd advertises the encodings it decodes, including for provider fetches.
        headers.insert(
            header::ACCEPT_ENCODING,
            header::HeaderValue::from_static("gzip, br"),
        );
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
        let result = self.fetch(target, method, url, headers, body).await;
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
        target: &str,
        method: Method,
        url: Url,
        headers: HeaderMap,
        body: Bytes,
    ) -> Result<Payload, Failure> {
        let fetch = async {
            let response = self.request(method, &url, headers, body).await?;
            let response_stage = enabled(Level::Debug).then(|| format!("{target}.response"));
            if let Some(stage) = &response_stage {
                diagnostics::headers(stage, response.headers());
            }
            let (parts, stream) = response.into_parts();
            let status = parts.status;
            let mut headers = parts.headers;
            strip_hop_headers(&mut headers);
            let body = stream
                .collect()
                .await
                .map_err(|_| Failure::Request)?
                .to_bytes();
            if let Some(stage) = &response_stage {
                diagnostics::body(stage, &body);
            }
            let body = match headers
                .get(header::CONTENT_ENCODING)
                .map(|value| value.as_bytes())
            {
                Some(encoding @ (b"gzip" | b"br")) if !body.is_empty() => {
                    let gzip = encoding == b"gzip";
                    let decoded = tokio::task::spawn_blocking(move || decode_body(body, gzip))
                        .await
                        .map_err(|_| Failure::Request)?
                        .map_err(|_| Failure::Request)?;
                    if response_stage.is_some() {
                        diagnostics::body(&format!("{target}.decoded"), &decoded);
                    }
                    decoded
                }
                _ => body,
            };
            Ok(Payload {
                status,
                headers,
                body,
            })
        };
        tokio::time::timeout(FETCH_TIMEOUT, fetch)
            .await
            .map_err(|_| Failure::Timeout)?
    }

    pub async fn provider(
        &self,
        target: Target,
        url: Url,
        mut headers: HeaderMap,
        ip: Option<IpAddr>,
    ) -> Option<Bytes> {
        // Each caller constructs a URL with an approved destination before
        // entering this method. Redirects are disabled on the shared client.
        ip_headers(&mut headers, ip);
        // QWeather checks HTTP success for alerts. Its other JSON APIs, Caiyun
        // and WAQI dispatch on the response body's business status instead.
        let alert = matches!(target, Target::QWeatherAlert);
        let mut payload = self
            .send(target, Method::GET, url, headers, Bytes::new())
            .await
            .ok()?;
        if alert && !payload.status.is_success() {
            return None;
        }
        payload.decode_text();
        Some(payload.body)
    }
}

fn decode_body(data: Bytes, gzip: bool) -> io::Result<Bytes> {
    let mut output = Vec::new();
    if gzip {
        flate2::read::MultiGzDecoder::new(data.as_ref()).read_to_end(&mut output)?;
    } else {
        brotli_decompressor::Decompressor::new(data.as_ref(), 4096).read_to_end(&mut output)?;
    }
    Ok(output.into())
}
