use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use chrono::{SecondsFormat, Utc};
use hyper::{HeaderMap, StatusCode, header};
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
}

impl Level {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "off" | "0" => Self::Off,
            "error" | "1" => Self::Error,
            "warn" | "warning" | "2" => Self::Warn,
            "info" | "3" => Self::Info,
            "debug" | "4" | "all" | "5" => Self::Debug,
            _ => return None,
        })
    }

    pub fn for_status(status: StatusCode) -> Self {
        if status.is_server_error() {
            Self::Error
        } else if status.is_client_error() {
            Self::Warn
        } else {
            Self::Info
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Logging {
    pub level: Level,
    pub redact: bool,
}

impl Logging {
    pub fn privacy_notice(self) -> &'static str {
        match (self.level, self.redact) {
            (Level::Off, true) => "服务端日志脱敏已开启，当前不记录请求",
            (Level::Off, false) => "服务端日志脱敏已关闭，当前不记录请求",
            (_, true) => "服务端日志脱敏已开启",
            (Level::Debug, false) => "服务端日志脱敏已关闭，调试日志会记录精确位置、凭据和正文",
            (_, false) => "服务端日志脱敏已关闭，当前仅记录摘要",
        }
    }

    pub fn lifecycle(self, state: &str) {
        if self.level >= Level::Info {
            write_event(
                Level::Info,
                None,
                format_args!(
                    "server state={state} log_level={} redact={}",
                    self.level.label(),
                    self.redact
                ),
            );
        }
    }
}

pub fn fatal(error: &std::io::Error) {
    write_event(
        Level::Error,
        None,
        format_args!("server state=failed reason={:?}", error.to_string()),
    );
}

fn write_event(level: Level, id: Option<u64>, message: fmt::Arguments<'_>) {
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let level = level.label();
    match id {
        Some(id) => eprintln!("time={now} level={level} request_id={id} event={message}"),
        None => eprintln!("time={now} level={level} event={message}"),
    }
}

tokio::task_local! {
    static REQUEST: (u64, Logging);
}

pub async fn request<T>(logging: Logging, process: impl Future<Output = T>) -> T {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    if logging.level == Level::Off {
        return process.await;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    REQUEST.scope((id, logging), process).await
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
        .try_with(|&(_, logging)| level <= logging.level)
        .unwrap_or(false)
}

pub fn raw_debug() -> bool {
    REQUEST
        .try_with(|&(_, logging)| logging.level == Level::Debug && !logging.redact)
        .unwrap_or(false)
}

pub fn event(level: Level, message: fmt::Arguments<'_>) {
    let _ = REQUEST.try_with(|&(id, logging)| {
        if level <= logging.level {
            write_event(level, Some(id), message);
        }
    });
}

pub fn headers(stage: &str, headers: &HeaderMap) {
    if !enabled(Level::Debug) {
        return;
    }
    event(
        Level::Debug,
        format_args!(
            "headers stage={stage} count={} content_type={}",
            headers.len(),
            format(headers)
        ),
    );
    if raw_debug() {
        for (name, value) in headers {
            let bytes = value.as_bytes();
            if let Ok(text) = std::str::from_utf8(bytes) {
                event(
                    Level::Debug,
                    format_args!("header stage={stage} name={name} value={text:?}"),
                );
                continue;
            }
            event(
                Level::Debug,
                format_args!(
                    "header stage={stage} name={name} encoding=base64 value=\"{}\"",
                    Base64Display::new(bytes, &STANDARD)
                ),
            );
        }
    }
}

pub fn body(stage: &str, bytes: &[u8]) {
    if !enabled(Level::Debug) {
        return;
    }
    let size = bytes.len();
    if !raw_debug() || bytes.is_empty() {
        event(
            Level::Debug,
            format_args!("body stage={stage} bytes={size}"),
        );
        return;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => event(
            Level::Debug,
            format_args!("body stage={stage} bytes={size} encoding=utf8 data={text:?}"),
        ),
        Err(_) => event(
            Level::Debug,
            format_args!(
                "body stage={stage} bytes={size} encoding=base64 data=\"{}\"",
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
    let Some(mime) = mime else { return "none" };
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
        "ColorfulCloudsV3CAP" => "ColorfulCloudsV3CAP",
        "ColorfulClouds" => "ColorfulClouds",
        "ColorfulCloudsCN" => "ColorfulCloudsCN",
        "ColorfulCloudsUS" => "ColorfulCloudsUS",
        "WAQI" => "WAQI",
        "Calculate" => "Calculate",
        _ => "other",
    }
}
