use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use hyper::{HeaderMap, header};
use std::{
    fmt,
    future::Future,
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Off,
    Error,
    Warn,
    Info,
    Debug,
    All,
}

impl Level {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "off" | "0" => Self::Off,
            "error" | "1" => Self::Error,
            "warn" | "warning" | "2" => Self::Warn,
            "info" | "3" => Self::Info,
            "debug" | "4" => Self::Debug,
            "all" | "5" => Self::All,
            _ => return None,
        })
    }

    fn symbol(self) -> &'static str {
        match self {
            Self::Off => "",
            Self::Error => "❌",
            Self::Warn => "⚠️",
            Self::Info => "ℹ️",
            Self::Debug | Self::All => "🅱️",
        }
    }
}

tokio::task_local! {
    static REQUEST: (u64, Level);
}

pub async fn request<T>(level: Level, process: impl Future<Output = T>) -> T {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    if level == Level::Off {
        return process.await;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    REQUEST.scope((id, level), process).await
}

pub fn spawn(process: impl Future<Output = ()> + Send + 'static) {
    let request = REQUEST.try_with(|&request| request).ok();
    tokio::spawn(async move {
        if let Some(request) = request {
            REQUEST.scope(request, process).await;
        } else {
            process.await;
        }
    });
}

pub fn enabled(level: Level) -> bool {
    REQUEST
        .try_with(|&(_, limit)| level <= limit)
        .unwrap_or(false)
}

pub fn event(level: Level, message: fmt::Arguments<'_>) {
    let _ = REQUEST.try_with(|&(id, limit)| {
        if level <= limit {
            eprintln!("{} [#{id}] {message}", level.symbol());
        }
    });
}

pub fn headers(stage: &str, headers: &HeaderMap) {
    if !enabled(Level::Debug) {
        return;
    }
    for (name, value) in headers {
        let mut value = value.clone();
        value.set_sensitive(false);
        event(
            Level::Debug,
            format_args!("{stage} header {name}: {value:?}"),
        );
    }
}

pub fn body(stage: &str, bytes: &[u8]) {
    if !enabled(Level::Debug) {
        return;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => event(Level::Debug, format_args!("{stage} body: {text:?}")),
        Err(_) => event(
            Level::Debug,
            format_args!(
                "{stage} body (base64): {}",
                Base64Display::new(bytes, &STANDARD)
            ),
        ),
    }
}

pub fn format(headers: &HeaderMap) -> &'static str {
    let mime = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next());
    let Some(mime) = mime else { return "undefined" };
    [
        "application/vnd.apple.flatbuffer",
        "application/json",
        "text/json",
        "text/html",
        "text/plain",
        "application/protobuf",
        "application/x-protobuf",
        "application/vnd.google.protobuf",
        "application/grpc",
        "application/grpc+proto",
        "application/octet-stream",
        "application/x-www-form-urlencoded",
    ]
    .into_iter()
    .find(|known| mime.trim().eq_ignore_ascii_case(known))
    .unwrap_or("other")
}

pub fn provider(value: &str) -> &'static str {
    match value {
        "WeatherKit" => "WeatherKit",
        "QWeather" => "QWeather",
        "QWeatherWeb" => "QWeatherWeb",
        "ColorfulClouds" => "ColorfulClouds",
        "ColorfulCloudsCN" => "ColorfulCloudsCN",
        "ColorfulCloudsUS" => "ColorfulCloudsUS",
        "WAQI" => "WAQI",
        "Calculate" => "Calculate",
        _ => "other",
    }
}
