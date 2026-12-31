use crate::{
    config::{Config, Settings},
    reply::{Reply, plain},
};
use bytes::Bytes;
use hyper::{StatusCode, header};
use qrcode::QrCode;
use regex::Regex;
use std::{
    collections::HashMap,
    io,
    sync::{Arc, LazyLock, Mutex},
};
use tokio::sync::{OnceCell, Semaphore};
use url::Url;

const HTML: &str = include_str!(concat!(env!("OUT_DIR"), "/home.min.html"));
const MARKDOWN: &str = include_str!("../assets/index.md");
const INDEX: &str = include_str!("../assets/llms.txt");
const MAX_ORIGINS: usize = 8;
// Allow one cold set of installation codes to render in parallel.
const MAX_QR_JOBS: usize = CLIENTS.len();
const PREFIX: &str = "WeatherKit";
const CSP: &str = "default-src 'none'; img-src 'self' data:; script-src 'self'; style-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

struct Client {
    id: &'static str,
    ext: &'static str,
    install: &'static str,
    module: &'static str,
    icon: &'static [u8],
}

const CLIENTS: &[Client] = &[
    Client {
        id: "shadowrocket",
        ext: "srmodule",
        install: "shadowrocket://install?module=",
        module: include_str!("../assets/modules/WeatherKit.srmodule"),
        icon: include_bytes!("../assets/icons/shadowrocket.png"),
    },
    Client {
        id: "loon",
        ext: "lpx",
        install: "loon://import?plugin=",
        module: include_str!("../assets/modules/WeatherKit.lpx"),
        icon: include_bytes!("../assets/icons/loon.png"),
    },
    Client {
        id: "surge",
        ext: "sgmodule",
        install: "surge:///install-module?url=",
        module: include_str!("../assets/modules/WeatherKit.sgmodule"),
        icon: include_bytes!("../assets/icons/surge.png"),
    },
    Client {
        id: "egern",
        ext: "yaml",
        install: "egern:///modules/new?url=",
        module: include_str!("../assets/modules/WeatherKit.yaml"),
        icon: include_bytes!("../assets/icons/egern.png"),
    },
    Client {
        id: "stash",
        ext: "stoverride",
        install: "stash://install-override?url=",
        module: include_str!("../assets/modules/WeatherKit.stoverride"),
        icon: include_bytes!("../assets/icons/stash.png"),
    },
];

type Resource = (&'static str, &'static str, Bytes);

enum Template {
    Page(String),
    Home(String),
    Qr(usize),
}

pub struct Site {
    files: HashMap<String, Resource>,
    templates: HashMap<String, (&'static str, &'static str, Template)>,
    installs: Mutex<Vec<Arc<InstallAssets>>>,
    qr_jobs: Arc<Semaphore>,
}

struct InstallAssets {
    origin: String,
    qr_jobs: Arc<Semaphore>,
    home: OnceCell<Bytes>,
    codes: [OnceCell<Bytes>; CLIENTS.len()],
}

fn html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn markdown(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .flat_map(|c| {
            let escape = matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>');
            escape.then_some('\\').into_iter().chain(std::iter::once(c))
        })
        .collect()
}

fn join(values: &[String], separator: &str, empty: &str) -> String {
    if values.is_empty() {
        empty.into()
    } else {
        values.join(separator)
    }
}

fn flag(value: bool) -> &'static str {
    if value { "开启" } else { "关闭" }
}

fn dataset_name(key: &str) -> &str {
    match key {
        "airQuality" => "空气质量",
        "currentWeather" => "当前天气",
        "forecastDaily" => "逐日预报",
        "forecastHourly" => "逐小时预报",
        "forecastNextHour" => "未来一小时降水",
        "weatherAlerts" => "天气预警",
        _ => key,
    }
}

// Select non-nested blocks once at startup, before inserting settings or request data.
fn render_mode(mut template: &str, module_arguments: bool) -> String {
    let mut rendered = String::new();
    while let Some((prefix, rest)) = template.split_once("@@module@@") {
        let (block, suffix) = rest.split_once("@@end@@").expect("unclosed module block");
        let (module, hono) = block.split_once("@@else@@").unwrap_or((block, ""));
        rendered.push_str(prefix);
        rendered.push_str(if module_arguments { module } else { hono });
        template = suffix;
    }
    rendered.push_str(template);
    rendered
}

fn render_settings(template: &str, settings: &Settings, is_html: bool) -> String {
    static MARKERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@@([A-Za-z.]+)@@").unwrap());
    let quality = &settings.air_quality;
    let escape = if is_html { html } else { markdown };
    MARKERS.replace_all(template, |match_: &regex::Captures<'_>| {
        let text = match &match_[1] {
            "datasetHtml" => {
                if settings.data_sets.is_empty() {
                    return "<p>未配置参与处理的数据集，Apple 原始数据保持透传。</p>".into();
                }
                let mut output = String::from("<ul class=\"dataset-register\">");
                for key in &settings.data_sets {
                    output.push_str(&format!("<li><span class=\"dataset-indicator\" aria-hidden=\"true\"></span><div><strong>{}</strong><code translate=\"no\">{}</code></div><span class=\"dataset-state\">参与处理</span></li>", html(dataset_name(key)), html(key)));
                }
                output.push_str("</ul>");
                return output;
            }
            "datasetMarkdown" => {
                let items = settings.data_sets.iter().map(|key| format!("{} ({})", markdown(dataset_name(key)), markdown(key))).collect::<Vec<_>>();
                return join(&items, "、", "无");
            }
            "DataSets" => return escape(&join(&settings.data_sets, ", ", "无")),
            "Weather.Replace" => return escape(&join(&settings.weather.replace, "、", "无")),
            "AirQuality.Current.Index.Replace" => return escape(&join(&quality.current.index.replace, "、", "无")),
            "AirQuality.Current.Pollutants.Units.Replace" => return escape(&join(&quality.current.pollutants.units.replace, "、", "不转换")),
            "Weather.Provider" => &settings.weather.provider,
            "NextHour.Provider" => &settings.next_hour.provider,
            "WeatherAlerts.Provider" => &settings.weather_alerts.provider,
            "AirQuality.Current.Pollutants.Provider" => &quality.current.pollutants.provider,
            "AirQuality.Current.Index.Provider" => &quality.current.index.provider,
            "AirQuality.Calculate.Algorithm" => &quality.calculate.algorithm,
            "AirQuality.Comparison.Yesterday.IndexProvider" => &quality.comparison.yesterday.index_provider,
            "AirQuality.Comparison.Yesterday.PollutantsProvider" => &quality.comparison.yesterday.pollutants_provider,
            "AirQuality.Current.Pollutants.Units.Mode" => &quality.current.pollutants.units.mode,
            "API.QWeather.Host" => {
                return settings.api.qweather.api_host().unwrap_or_else(|_| "不可用".into());
            }
            "comparison" => flag(quality.comparison.replace_when_current_change),
            "forcePrimary" => flag(quality.current.index.force_cn_primary_pollutants),
            "overRange" => flag(quality.calculate.allow_over_range),
            _ => return match_[0].into(),
        };
        escape(text)
    }).into_owned()
}

fn qr_png(link: &str) -> io::Result<Bytes> {
    let qr =
        QrCode::new(link).map_err(|_| io::Error::other("installation URL exceeds QR capacity"))?;
    let offset = 4;
    let width = qr.width() + offset * 2;
    let scale = 320 / width;
    let side = width * scale;
    let mut pixels = vec![255; side * side * 3];
    for y in 0..qr.width() {
        for x in 0..qr.width() {
            if qr[(x, y)] == qrcode::Color::Light {
                continue;
            }
            for dy in 0..scale {
                for dx in 0..scale {
                    let at = (((y + offset) * scale + dy) * side + (x + offset) * scale + dx) * 3;
                    pixels[at..at + 3].copy_from_slice(&[18, 50, 74]);
                }
            }
        }
    }
    let mut data = Vec::new();
    let mut encoder = png::Encoder::new(&mut data, side as u32, side as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.write_header()?.write_image_data(&pixels)?;
    Ok(data.into())
}

fn encode_url(url: &str) -> String {
    url::form_urlencoded::byte_serialize(url.as_bytes()).collect()
}

fn render_origin(source: &str, origin: &str) -> String {
    source
        .replace("@@origin@@", origin)
        .replace("@@encodedOrigin@@", &encode_url(origin))
}

impl Client {
    fn module_path(&self) -> String {
        format!("/modules/{PREFIX}.{}", self.ext)
    }

    fn qr_path(&self) -> String {
        format!("/assets/qr/{}.png", self.id)
    }

    fn qr(&self, origin: &str) -> io::Result<Bytes> {
        let module = format!("{origin}{}", self.module_path());
        qr_png(&format!("{}{}", self.install, encode_url(&module)))
    }
}

impl InstallAssets {
    async fn qr(&self, index: usize) -> io::Result<Bytes> {
        self.codes[index]
            .get_or_try_init(|| async {
                let permit = self
                    .qr_jobs
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| io::ErrorKind::WouldBlock)?;
                let origin = self.origin.clone();
                // Canceling the HTTP request cannot stop an already submitted job.
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    CLIENTS[index].qr(&origin)
                })
                .await?
            })
            .await
            .cloned()
    }

    async fn home(&self, source: &str) -> io::Result<Bytes> {
        self.home
            .get_or_try_init(|| async {
                let mut page = render_origin(source, &self.origin);
                for (index, client) in CLIENTS.iter().enumerate() {
                    let png = self.qr(index).await?;
                    let encoded =
                        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png);
                    page = page.replace(
                        &format!("src=\"{}\"", client.qr_path()),
                        &format!("src=\"data:image/png;base64,{encoded}\""),
                    );
                }
                Ok(page.into())
            })
            .await
            .cloned()
    }
}

impl Site {
    pub fn new(config: &Config) -> Self {
        let mut files = HashMap::new();
        let for_mode = |template| {
            render_mode(template, config.module_arguments)
                .replace("@@logPrivacy@@", config.logging.privacy_notice())
        };
        let mut templates = HashMap::from([
            (
                "/".into(),
                (
                    "text/html; charset=utf-8",
                    "no-cache",
                    Template::Home(render_settings(&for_mode(HTML), &config.settings, true)),
                ),
            ),
            (
                "/index.md".into(),
                (
                    "text/markdown; charset=utf-8",
                    "no-cache",
                    Template::Page(render_settings(
                        &for_mode(MARKDOWN),
                        &config.settings,
                        false,
                    )),
                ),
            ),
            (
                "/llms.txt".into(),
                (
                    "text/plain; charset=utf-8",
                    "no-cache",
                    Template::Page(for_mode(INDEX)),
                ),
            ),
        ]);
        let mut add = |path: &str, mime, cache, bytes| {
            files.insert(path.to_owned(), (mime, cache, bytes));
        };
        for (path, mime, bytes) in [
            (
                "/favicon.ico",
                "image/x-icon",
                include_bytes!("../assets/favicon.ico").as_slice(),
            ),
            (
                "/favicon.svg",
                "image/svg+xml",
                include_bytes!("../assets/favicon.svg").as_slice(),
            ),
            (
                "/assets/home.min.css",
                "text/css; charset=utf-8",
                include_bytes!(concat!(env!("OUT_DIR"), "/home.min.css")).as_slice(),
            ),
            (
                "/assets/docs.min.css",
                "text/css; charset=utf-8",
                include_bytes!(concat!(env!("OUT_DIR"), "/docs.min.css")).as_slice(),
            ),
            (
                "/assets/home.min.js",
                "text/javascript; charset=utf-8",
                include_bytes!(concat!(env!("OUT_DIR"), "/home.min.js")).as_slice(),
            ),
            (
                "/assets/route-bootstrap.min.js",
                "text/javascript; charset=utf-8",
                include_bytes!(concat!(env!("OUT_DIR"), "/route-bootstrap.min.js")).as_slice(),
            ),
        ] {
            add(
                path,
                mime,
                "public, max-age=86400",
                Bytes::from_static(bytes),
            );
        }
        for (path, bytes) in [
            (
                "/assets/providers/v2/ColorfulClouds.png",
                include_bytes!("../vendor/weatherkit/icons/v2/ColorfulClouds.png").as_slice(),
            ),
            (
                "/assets/providers/v2/WAQI.png",
                include_bytes!("../vendor/weatherkit/icons/v2/WAQI.png").as_slice(),
            ),
            (
                "/assets/providers/v2/WeatherOL.png",
                include_bytes!("../vendor/weatherkit/icons/v2/WeatherOL.png").as_slice(),
            ),
            (
                "/assets/providers/v3/ColorfulClouds.png",
                include_bytes!("../vendor/weatherkit/icons/v3/ColorfulClouds.png").as_slice(),
            ),
            (
                "/assets/providers/v3/WAQI.png",
                include_bytes!("../vendor/weatherkit/icons/v3/WAQI.png").as_slice(),
            ),
            (
                "/assets/providers/v3/WeatherOL.png",
                include_bytes!("../vendor/weatherkit/icons/v3/WeatherOL.png").as_slice(),
            ),
        ] {
            add(
                path,
                "image/png",
                "public, max-age=86400",
                Bytes::from_static(bytes),
            );
        }
        for (index, client) in CLIENTS.iter().enumerate() {
            templates.insert(
                client.module_path(),
                (
                    "text/plain; charset=utf-8",
                    "no-cache",
                    Template::Page(for_mode(client.module)),
                ),
            );
            templates.insert(
                client.qr_path(),
                ("image/png", "public, max-age=300", Template::Qr(index)),
            );
            add(
                &format!("/assets/icons/{}.png", client.id),
                "image/png",
                "public, max-age=604800, immutable",
                Bytes::from_static(client.icon),
            );
        }
        Self {
            files,
            templates,
            installs: Mutex::default(),
            qr_jobs: Arc::new(Semaphore::new(MAX_QR_JOBS)),
        }
    }

    fn install_assets(&self, origin: String) -> Arc<InstallAssets> {
        // Host can come from the request. Bound retained origins and keep the
        // most recently used at the end. Rendering never holds this lock.
        let mut entries = self.installs.lock().unwrap();
        let assets = if let Some(i) = entries.iter().position(|entry| entry.origin == origin) {
            entries.remove(i)
        } else {
            if entries.len() == MAX_ORIGINS {
                entries.remove(0);
            }
            Arc::new(InstallAssets {
                origin,
                qr_jobs: self.qr_jobs.clone(),
                home: OnceCell::new(),
                codes: Default::default(),
            })
        };
        entries.push(assets.clone());
        assets
    }

    pub async fn handle(&self, path: &str, origin: Option<&Url>) -> Option<Reply> {
        let path = match path {
            // Cached pages may still request the original script names.
            "/assets/home.js" => "/assets/home.min.js",
            "/assets/route-bootstrap.js" => "/assets/route-bootstrap.min.js",
            _ => path,
        };
        if matches!(path, "/modules" | "/modules/") {
            let mut reply = plain(StatusCode::FOUND, "");
            reply
                .headers_mut()
                .insert(header::LOCATION, "/#install".parse().unwrap());
            return Some(reply);
        }
        let template = self.templates.get(path);
        let (mime, cache, bytes) = if let Some((mime, cache, template)) = template {
            let Some(origin) = origin else {
                return Some(plain(StatusCode::BAD_REQUEST, "Missing or invalid host"));
            };
            let origin = origin.origin().ascii_serialization();
            let rendered = match template {
                Template::Page(source) => Ok(render_origin(source, &origin).into()),
                Template::Home(source) => self.install_assets(origin).home(source).await,
                Template::Qr(index) => self.install_assets(origin).qr(*index).await,
            };
            let bytes = match rendered {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let mut reply = plain(StatusCode::SERVICE_UNAVAILABLE, "QR generation busy");
                    reply
                        .headers_mut()
                        .insert(header::RETRY_AFTER, "1".parse().unwrap());
                    return Some(reply);
                }
                Err(_) => {
                    return Some(plain(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Unable to render site resource",
                    ));
                }
            };
            (*mime, *cache, bytes)
        } else {
            let (mime, cache, bytes) = self.files.get(path)?;
            (*mime, *cache, bytes.clone())
        };
        let mut reply = crate::reply::body(StatusCode::OK, mime, bytes);
        let headers = reply.headers_mut();
        headers.insert(header::CACHE_CONTROL, cache.parse().unwrap());
        if template.is_some() {
            headers.insert(
                header::VARY,
                "X-Forwarded-Host, X-Forwarded-Proto".parse().unwrap(),
            );
        }
        headers.insert("x-content-type-options", "nosniff".parse().unwrap());
        if path == "/" {
            headers.insert("content-security-policy", CSP.parse().unwrap());
            headers.insert(
                "referrer-policy",
                "strict-origin-when-cross-origin".parse().unwrap(),
            );
            headers.insert(header::LINK, "</index.md>; rel=\"alternate\"; type=\"text/markdown\", </llms.txt>; rel=\"describedby\"".parse().unwrap());
        } else if path == "/index.md" {
            headers.insert(
                header::LINK,
                "</llms.txt>; rel=\"describedby\"".parse().unwrap(),
            );
        }
        Some(reply)
    }
}

#[test]
fn cancelled_qr_requests_keep_their_slots_until_the_worker_finishes() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let site = Site::new(&Config::load().unwrap());
        let assets = site.install_assets("https://install.example".into());
        let cached = assets.qr(1).await.unwrap();
        // Hold the only worker so every submitted job stays queued during cancellation.
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let worker = tokio::task::spawn_blocking(move || {
            let _ = wait.blocking_recv();
        });
        for _ in 0..MAX_QR_JOBS {
            tokio::select! {
                biased;
                _ = assets.qr(0) => panic!("QR job completed while the worker was busy"),
                _ = std::future::ready(()) => {}
            }
        }
        assert_eq!(site.qr_jobs.available_permits(), 0);
        assert_eq!(assets.qr(1).await.unwrap().as_ptr(), cached.as_ptr());
        let other = Url::parse("https://other.example").unwrap();
        for path in ["/", &CLIENTS[0].qr_path()] {
            let reply = site.handle(path, Some(&other)).await.unwrap();
            assert_eq!(reply.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(reply.headers()[header::RETRY_AFTER], "1");
        }
        release.send(()).unwrap();
        worker.await.unwrap();
        drop(site.qr_jobs.acquire_many(MAX_QR_JOBS as u32).await.unwrap());
        assert!(assets.qr(0).await.is_ok());
    });
}

#[tokio::test]
async fn concurrent_installs_share_rendered_bytes_until_eviction() {
    let site = Site::new(&Config::load().unwrap());
    let origin = "https://install.example";
    let first = site.install_assets(origin.into());
    let second = site.install_assets(origin.into());
    let (home, other, png) = tokio::join!(first.home(HTML), second.home(HTML), second.qr(0));
    assert_eq!(home.unwrap().as_ptr(), other.unwrap().as_ptr());
    assert_eq!(png.unwrap().as_ptr(), first.qr(0).await.unwrap().as_ptr());

    for i in 0..MAX_ORIGINS {
        site.install_assets(format!("https://install.example:{}", 9000 + i));
    }
    assert!(!Arc::ptr_eq(&first, &site.install_assets(origin.into())));
}
