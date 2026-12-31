use crate::reply::Reply;
use bytes::Bytes;
use flate2::write::GzEncoder;
use http_body_util::{BodyExt, Full};
use hyper::{
    HeaderMap, StatusCode,
    body::Body,
    header::{self, HeaderValue},
};
use std::io::{self, Write};
use tokio::sync::OwnedSemaphorePermit;

#[derive(Clone, Copy)]
enum Coding {
    Zstd,
    Brotli,
    Gzip,
}

impl Coding {
    fn name(self) -> &'static str {
        match self {
            Self::Zstd => "zstd",
            Self::Brotli => "br",
            Self::Gzip => "gzip",
        }
    }

    fn encode(self, mut input: &[u8]) -> io::Result<Vec<u8>> {
        match self {
            Self::Zstd => zstd::bulk::compress(input, 3),
            Self::Brotli => {
                let params = brotli::enc::BrotliEncoderParams {
                    quality: 4,
                    ..Default::default()
                };
                let mut output = Vec::new();
                brotli::BrotliCompress(&mut input, &mut output, &params)?;
                Ok(output)
            }
            Self::Gzip => {
                let mut encoder = GzEncoder::new(Vec::new(), flate2::Compression::fast());
                encoder.write_all(input)?;
                encoder.finish()
            }
        }
    }
}

fn quality(parameter: &str) -> Option<u16> {
    let (name, value) = parameter.split_once('=')?;
    if !name.trim().eq_ignore_ascii_case("q") {
        return None;
    }
    let value = value.trim();
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = fraction.parse::<u16>().unwrap_or(0);
    match whole {
        "0" => Some(digits * 10u16.pow(3 - fraction.len() as u32)),
        "1" if digits == 0 => Some(1000),
        _ => None,
    }
}

fn tokens(headers: &HeaderMap, name: header::HeaderName) -> impl Iterator<Item = &str> {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
}

pub struct Compression {
    coding: Option<Coding>,
    identity_allowed: bool,
}

impl Compression {
    pub fn mark_decoded(headers: &mut HeaderMap) {
        // A strong validator identifies the encoded bytes, including on HEAD.
        if headers
            .get(header::ETAG)
            .is_some_and(|tag| !tag.as_bytes().starts_with(b"W/"))
            && tokens(headers, header::CONTENT_ENCODING)
                .any(|coding| !coding.eq_ignore_ascii_case("identity"))
        {
            headers.remove(header::ETAG);
        }
        headers.insert(
            header::CONTENT_ENCODING,
            HeaderValue::from_static("identity"),
        );
    }

    pub fn vary(headers: &mut HeaderMap) {
        if !tokens(headers, header::VARY)
            .any(|v| v == "*" || v.eq_ignore_ascii_case("accept-encoding"))
        {
            headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        }
    }

    pub fn negotiate(headers: &HeaderMap) -> Self {
        let mut choices = [
            (Coding::Zstd, None),
            (Coding::Brotli, None),
            (Coding::Gzip, None),
        ];
        let mut wildcard = None;
        let mut identity = None;
        for item in tokens(headers, header::ACCEPT_ENCODING) {
            let (name, weight) = match item.split_once(';') {
                Some((name, parameter)) => (name.trim(), quality(parameter).unwrap_or(0)),
                None => (item, 1000),
            };
            if name == "*" {
                wildcard = Some(weight);
            } else if name.eq_ignore_ascii_case("identity") {
                identity = Some(weight);
            } else if let Some((_, slot)) = choices
                .iter_mut()
                .find(|(coding, _)| name.eq_ignore_ascii_case(coding.name()))
            {
                *slot = Some(weight);
            }
        }
        // Explicit entries override '*', including q=0. Serve identity by default.
        let mut best = 0;
        let mut coding = None;
        for (candidate, weight) in choices {
            let weight = weight.or(wildcard).unwrap_or(0);
            if weight > best && weight >= identity.unwrap_or(0) {
                best = weight;
                coding = Some(candidate);
            }
        }
        Self {
            coding,
            identity_allowed: identity.or(wildcard) != Some(0),
        }
    }

    pub async fn apply(self, mut reply: Reply, permit: Option<OwnedSemaphorePermit>) -> Reply {
        let headers = reply.headers();
        if reply.status() != StatusCode::OK
            || headers.contains_key(header::CONTENT_ENCODING)
            || headers.contains_key(header::CONTENT_RANGE)
            || tokens(headers, header::CACHE_CONTROL)
                .any(|v| v.eq_ignore_ascii_case("no-transform"))
        {
            return reply;
        }
        Self::vary(reply.headers_mut());
        let Some(coding) = self.coding else {
            if !self.identity_allowed {
                return hyper::Response::builder()
                    .status(StatusCode::NOT_ACCEPTABLE)
                    .header(header::VARY, "Accept-Encoding")
                    .body(Full::new(Bytes::new()))
                    .unwrap();
            }
            return reply;
        };
        let len = reply.body().size_hint().exact().unwrap_or(0);
        let image = reply
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| v == "image/png" || v == "image/x-icon");
        if self.identity_allowed && (len < 256 || image) {
            return reply;
        }
        let input = reply.body().clone().collect().await.unwrap().to_bytes();
        // A cancelled response drops its JoinHandle, but the encoder can still run.
        // Return the slot with the output so it also covers normal response assembly.
        let Ok((Ok(output), _permit)) =
            tokio::task::spawn_blocking(move || (coding.encode(&input), permit)).await
        else {
            if self.identity_allowed {
                return reply;
            }
            return crate::reply::plain(StatusCode::INTERNAL_SERVER_ERROR, "");
        };
        if self.identity_allowed && output.len() as u64 >= len {
            return reply;
        }
        reply.headers_mut().insert(
            header::CONTENT_ENCODING,
            HeaderValue::from_static(coding.name()),
        );
        reply
            .headers_mut()
            .insert(header::CONTENT_LENGTH, output.len().into());
        *reply.body_mut() = Full::new(output.into());
        reply
    }
}

#[test]
fn cancelled_compression_keeps_the_request_slot_until_encoding_finishes() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let slots = crate::upstream::permits(1).unwrap().unwrap();
        let permit = slots.clone().try_acquire_owned().unwrap();
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        // Keep the encoder queued until its caller has dropped the response future.
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = wait.blocking_recv();
        });
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
        let compression = Compression::negotiate(&headers);
        let reply = crate::reply::body(StatusCode::OK, "text/plain", vec![0; 1024].into());
        tokio::select! {
            biased;
            _ = compression.apply(reply, Some(permit)) => panic!("expected queued compression"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(slots.available_permits(), 0);
        release.send(()).unwrap();
        blocker.await.unwrap();
        let _slot = tokio::time::timeout(std::time::Duration::from_secs(2), slots.acquire())
            .await
            .unwrap()
            .unwrap();
    });
}
