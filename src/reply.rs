use bytes::Bytes;
use http_body_util::Full;
use hyper::{Response, StatusCode, header::CONTENT_TYPE};

pub type Reply = Response<Full<Bytes>>;

pub fn body(status: StatusCode, mime: &'static str, bytes: Bytes) -> Reply {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, mime)
        .body(Full::new(bytes))
        .unwrap()
}

pub fn plain(status: StatusCode, message: &'static str) -> Reply {
    body(
        status,
        "text/plain; charset=utf-8",
        Bytes::from_static(message.as_bytes()),
    )
}
