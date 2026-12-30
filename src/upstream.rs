use crate::diagnostics::{self, Level, enabled, event};
use bytes::{Bytes, BytesMut};
use hyper::{HeaderMap, Method, StatusCode, header};
use std::{
    io::{self, Read},
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use url::Url;

#[derive(Clone)]
pub struct Upstream {
    http: reqwest::Client,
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
    for name in ["x-forwarded-for", "x-real-ip"] {
        headers.remove(name);
        if let Some(ip) = ip {
            headers.insert(name, ip.to_string().parse().unwrap());
        }
    }
}

impl Upstream {
    pub fn new(concurrency: usize, limit: usize, timeout: Duration) -> io::Result<Self> {
        // Match fetch's default while keeping an explicit request language.
        let mut defaults = HeaderMap::new();
        defaults.insert(header::ACCEPT_LANGUAGE, "*".parse().unwrap());
        let http = reqwest::Client::builder()
            .default_headers(defaults)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .user_agent("weatherkit-rs")
            .build()
            .map_err(|_| io::Error::other("initialize upstream HTTP client"))?;
        Ok(Self {
            http,
            permits: permits(concurrency)?,
            limit,
            timeout,
            #[cfg(test)]
            fixture_origin: None,
        })
    }

    pub async fn send(
        &self,
        target: &'static str,
        method: Method,
        url: Url,
        headers: HeaderMap,
        body: Bytes,
        timeout: Option<Duration>,
    ) -> Result<Payload, Failure> {
        let started = enabled(Level::Warn).then(Instant::now);
        event(Level::Info, format_args!("☑️ {target} fetch"));
        if enabled(Level::Debug) {
            event(
                Level::Debug,
                format_args!("{target} request {method} URL: {url}"),
            );
            let stage = format!("{target} request");
            diagnostics::headers(&stage, &headers);
            diagnostics::body(&stage, &body);
        }
        let result = self
            .fetch(target, method, url, headers, body, timeout)
            .await;
        if let Some(started) = started {
            let elapsed = started.elapsed().as_millis();
            match &result {
                Ok(payload) => {
                    let status = payload.status.as_u16();
                    if payload.status.is_client_error() || payload.status.is_server_error() {
                        event(
                            Level::Warn,
                            format_args!("{target} fetch status={status} {elapsed}ms"),
                        );
                    } else {
                        event(
                            Level::Info,
                            format_args!("✅ {target} fetch status={status} {elapsed}ms"),
                        );
                    }
                    event(
                        Level::Debug,
                        format_args!(
                            "{target} bodyBytes={} decodedBytes={:?}",
                            payload.body.len(),
                            payload.decoded.as_ref().map(Bytes::len)
                        ),
                    );
                    if enabled(Level::Debug)
                        && let Some(decoded) = &payload.decoded
                        && decoded.as_ptr() != payload.body.as_ptr()
                    {
                        diagnostics::body(&format!("{target} response decoded"), decoded);
                    }
                }
                Err(failure) => event(
                    Level::Warn,
                    format_args!("{target} fetch failed={} {elapsed}ms", failure.stage()),
                ),
            }
        }
        result
    }

    async fn fetch(
        &self,
        target: &str,
        method: Method,
        url: Url,
        headers: HeaderMap,
        body: Bytes,
        timeout: Option<Duration>,
    ) -> Result<Payload, Failure> {
        #[cfg(test)]
        let (url, headers) = if let Some(origin) = &self.fixture_origin {
            let mut headers = headers;
            headers.insert("x-fixture-host", url.host_str().unwrap().parse().unwrap());
            let mut local = origin.clone();
            local.set_path(url.path());
            local.set_query(url.query());
            (local, headers)
        } else {
            (url, headers)
        };
        let _permit = self
            .permits
            .as_ref()
            .map(|pool| pool.try_acquire())
            .transpose()
            .map_err(|_| Failure::Busy)?;
        let is_head = method == Method::HEAD;
        let fetch = async {
            let mut response = self
                .http
                .request(method, url)
                .headers(headers)
                .body(body)
                .send()
                .await
                .map_err(|error| {
                    if error.is_timeout() {
                        Failure::Timeout
                    } else {
                        Failure::Request
                    }
                })?;
            let response_stage = enabled(Level::Debug).then(|| format!("{target} response"));
            if let Some(stage) = &response_stage {
                event(
                    Level::Debug,
                    format_args!("{stage} status={}", response.status().as_u16()),
                );
                diagnostics::headers(stage, response.headers());
            }
            if !is_head
                && response
                    .content_length()
                    .is_some_and(|length| length > self.limit as u64)
            {
                return Err(Failure::Limit);
            }
            let status = response.status();
            let mut headers = response.headers().clone();
            let mut bytes = BytesMut::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Request)? {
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
        target: &'static str,
        url: Url,
        mut headers: HeaderMap,
        ip: Option<IpAddr>,
        timeout: Option<Duration>,
    ) -> Option<Bytes> {
        // Each caller constructs a URL with an approved destination before
        // entering this method. Redirects are disabled on the shared client.
        headers.insert(
            header::ACCEPT_ENCODING,
            "gzip, br, deflate".parse().unwrap(),
        );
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
            "deflate" => Box::new(flate2::read::ZlibDecoder::new(raw)),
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
