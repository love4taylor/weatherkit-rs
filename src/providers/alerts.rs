// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted alert parsing and conversion for Rust from NSRingo/WeatherKit's
// src/class/WeatherAlerts.mjs, QWeather.mjs and ColorfulClouds.mjs.

use super::{MAPS, Providers, num, timestamp};
use crate::{
    diagnostics::{self, Level, event},
    upstream::{Target, Upstream},
};
use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use hyper::{HeaderMap, Method, header};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::HashSet, net::IpAddr, sync::LazyLock};
use url::Url;

#[derive(Default)]
struct Alert {
    description: String,
    event: String,
    source: String,
    area: String,
    area_id: String,
    severity: String,
    certainty: String,
    urgency: String,
    importance: String,
    significance: String,
    phenomenon: String,
    token: String,
    identifier: String,
    message: String,
    standard: String,
    guidelines: Vec<String>,
    responses: Vec<String>,
    issued: i64,
    effective: Option<i64>,
    expire: Option<i64>,
    onset: Option<i64>,
    end: Option<i64>,
}

pub struct Collection {
    rows: Vec<Alert>,
    attribution: String,
}

fn text(value: &Value) -> String {
    match value {
        Value::String(value) => value.trim().to_owned(),
        Value::Number(value) => value.to_string(),
        _ => String::new(),
    }
}

fn first<'a>(values: &[&'a str]) -> &'a str {
    values
        .iter()
        .copied()
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

fn first_time(value: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| timestamp(&value[*key]))
        .filter(|time| *time > 0)
}

static LIST_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*\d+[.、]\s*").unwrap());
fn guidelines(text: &str) -> Vec<String> {
    text.lines()
        .map(|entry| LIST_PREFIX.replace(entry.trim(), "").into_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

pub fn page_id(value: &str) -> bool {
    let Some((prefix, digits)) = value.rsplit_once('-') else {
        return false;
    };
    !prefix.is_empty()
        && value.len() <= 192
        && digits.len() == 9
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !prefix
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | '&' | '#' | '?'))
}

fn page_url(identifier: &str, language: &str, apple: bool) -> Url {
    let mut url = Url::parse("https://www.qweather.com").unwrap();
    let mut segments = url.path_segments_mut().unwrap();
    segments.pop_if_empty();
    if language.to_ascii_lowercase().starts_with("en") {
        segments.push("en");
    }
    segments
        .push("severe-weather")
        .push(&format!("{identifier}.html"));
    drop(segments);
    if apple {
        url.query_pairs_mut()
            .append_pair("from", "AppleWeatherService");
    }
    url
}

fn parse_page_url(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("www.qweather.com")
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query() != Some("from=AppleWeatherService")
    {
        return None;
    }
    let path = url.path().trim_start_matches('/');
    let path = path.strip_prefix("en/").unwrap_or(path);
    let identifier = path
        .strip_prefix("severe-weather/")?
        .strip_suffix(".html")?;
    let encoded = format!("id={}", identifier.replace('+', "%2B").replace('&', "%26"));
    let value = url::form_urlencoded::parse(encoded.as_bytes())
        .next()?
        .1
        .into_owned();
    page_id(&value).then_some(value)
}

fn encode_uri_component(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
        .replace("%21", "!")
        .replace("%27", "'")
        .replace("%28", "(")
        .replace("%29", ")")
        .replace("%7E", "~")
}

fn apple_details_url(id: &str, language: &str, party: &str) -> String {
    let language = encode_uri_component(language);
    format!(
        "https://weatherkit.apple.com/alertDetails/index.html?ids={id}&lang={language}&party={party}"
    )
}

static BR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<br\s*/?\s*>").unwrap());
static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
static ENTITY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)&(#(?:x[0-9a-f]+|[0-9]+)|nbsp|apos|amp|lt|gt|quot);").unwrap()
});

fn clean_html(html: &str) -> String {
    let html = BR.replace_all(html, "\n");
    let html = TAG.replace_all(&html, "");
    let html = ENTITY.replace_all(&html, |captures: &regex::Captures<'_>| {
        let entity = captures[1].to_ascii_lowercase();
        let translated = match entity.as_str() {
            "nbsp" => Some(' '),
            "apos" => Some('\''),
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            value if value.starts_with("#x") => u32::from_str_radix(&value[2..], 16)
                .ok()
                .and_then(char::from_u32),
            value if value.starts_with('#') => value[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        translated.map_or_else(|| captures[0].into(), |character| character.to_string())
    });
    html.lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .into()
}

fn match_html(pattern: &Regex, html: &str) -> String {
    pattern
        .captures(html)
        .and_then(|capture| capture.get(1))
        .map_or_else(String::new, |m| clean_html(m.as_str()))
}

static CITY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<h1[^>]*class=["'][^"']*c-submenu__location[^"']*["'][^>]*>(.*?)</h1>"#)
        .unwrap()
});
static PAGE_TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<title>(.*?)</title>").unwrap());
static SUBTITLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s*(?:severe weather warning|灾害预警|天气预警).*$").unwrap()
});
static ADMIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?is)<span[^>]*class=["'][^"']*c-submenu__location-adm[^"']*["'][^>]*>(.*?)</span>"#,
    )
    .unwrap()
});
static SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<a[^>]*class=["'][^"']*data-source__txt[^"']*["'][^>]*>(.*?)</a>"#).unwrap()
});
static SOURCE_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:预警数据来源|Warning data source)\s*[:：]\s*").unwrap());
static START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<div[^>]*class=["']([^"']*\bc-city-warning-events\b[^"']*)["'][^>]*>"#)
        .unwrap()
});
static HEADLINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<h3[^>]*>(.*?)</h3>").unwrap());
static ISSUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<p[^>]*>\s*(?:Issue\s+date|发布\s*日期)\s*[:：]\s*(.*?)</p>").unwrap()
});
static COMPACT_UTC_OFFSET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([+-][0-9]{2})([0-9]{2})$").unwrap());
static MESSAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<p[^>]*class=["'][^"']*warning-events__txt[^"']*["'][^>]*>(.*?)</p>"#)
        .unwrap()
});
static STANDARD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<div[^>]*class=["'][^"']*warning-explain[^"']*["'][^>]*>\s*<h4[^>]*>.*?</h4>\s*<p[^>]*>(.*?)</p>"#).unwrap()
});
static GUIDANCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<div[^>]*class=["'][^"']*warning-defense__txt[^"']*["'][^>]*>(.*?)</div>"#)
        .unwrap()
});
static PARAGRAPH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<p[^>]*>(.*?)</p>").unwrap());
static CHINESE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.+?)(?:发布|更新|变更)\s*[:：]?\s*(.+)$").unwrap());
static CAP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)^(.+?)\s+issued\b.*\s+by\s+(.+)$").unwrap());
static ISSUED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(.+?)\s+issued\b\s*[:：]?\s*(.+)$").unwrap());
static ISSUES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(.+?)\s+issues?\b\s*[:：]?\s*(.+)$").unwrap());
static CONTEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:for\b|\d{1,2}[/:.-]|\p{L}+\s+(?:\d{1,2}\b|at\b|until\b))").unwrap()
});
static SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*[\[【][^\]】]+[\]】]\s*$").unwrap());
static ARTICLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:a|an|the)\s+").unwrap());
static NUMBERED_SEVERITY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)warning--(?:red|orange|yellow|blue)|红色|橙色|黄色|蓝色|\b(?:red|orange|yellow|blue)\b").unwrap()
});

fn headline_parts(headline: &str) -> (&str, &str) {
    for (pattern, swapped) in [(&*CHINESE, true), (&*CAP, false), (&*ISSUES, true)] {
        if let Some(capture) = pattern.captures(headline) {
            let a = capture.get(1).unwrap().as_str().trim();
            let b = capture.get(2).unwrap().as_str().trim();
            return if swapped { (b, a) } else { (a, b) };
        }
    }
    if let Some(capture) = ISSUED.captures(headline) {
        let a = capture.get(1).unwrap().as_str().trim();
        let b = capture.get(2).unwrap().as_str().trim();
        return if CONTEXT.is_match(b) { (a, "") } else { (b, a) };
    }
    (headline, "")
}

fn trim_title(title: &str) -> String {
    let title = SUFFIX.replace(title.trim(), "");
    let title = title.trim_end_matches(['。', '．', '.', ' ']);
    if let Some(title) = title.strip_suffix("预警信号") {
        format!("{title}预警")
    } else if let Some(title) = title.strip_suffix("預警信號") {
        format!("{title}預警")
    } else {
        title.into()
    }
}

fn title(row: &Alert) -> String {
    let title = row.description.trim();
    if let Some(capture) = CHINESE.captures(title) {
        return trim_title(&capture[2]);
    }
    if let Some(capture) = ISSUED.captures(title) {
        if !row.event.is_empty() && compact(&row.event) == compact(&trim_title(&capture[1])) {
            return trim_title(&row.event);
        }
        return translated_title(&capture[2]);
    }
    if let Some(capture) = ISSUES.captures(title) {
        return translated_title(&capture[2]);
    }
    trim_title(first(&[title, &row.event]))
}

fn translated_title(text: &str) -> String {
    let trimmed = trim_title(text);
    let mut boundary = true;
    ARTICLE
        .replace(&trimmed, "")
        .chars()
        .flat_map(|letter| {
            let uppercase = boundary && letter.is_alphabetic();
            boundary = !letter.is_alphanumeric();
            if uppercase {
                letter.to_uppercase().collect::<Vec<_>>()
            } else {
                vec![letter]
            }
        })
        .collect()
}

fn parse_issue(value: &str) -> Option<i64> {
    let normalized = value.replace(' ', "T");
    // QWeather web timestamps can omit seconds or the colon in the UTC offset.
    let normalized = COMPACT_UTC_OFFSET.replace(&normalized, "$1:$2");
    if let Some(seconds) = super::zoned_timestamp(&normalized) {
        return Some(seconds);
    }
    for format in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(date) = NaiveDateTime::parse_from_str(&normalized, format) {
            return Some(date.and_utc().timestamp() - 8 * 3600);
        }
    }
    None
}

fn extract(source_html: &str, identifier: &str) -> Vec<Alert> {
    let city = match_html(&CITY, source_html);
    let title = match_html(&PAGE_TITLE, source_html);
    let admin = match_html(&ADMIN, source_html);
    let title = SUBTITLE.replace(&title, "");
    let area = first(&[&city, title.trim(), &admin]);
    let source = match_html(&SOURCE, source_html);
    let source = SOURCE_PREFIX.replace(&source, "");
    let area_id = identifier
        .rsplit_once('-')
        .map(|(_, id)| id)
        .unwrap_or_default();
    let starts: Vec<_> = START.captures_iter(source_html).take(128).collect();
    starts
        .iter()
        .enumerate()
        .filter_map(|(index, capture)| {
            let begin = capture.get(0)?.end();
            let end = starts
                .get(index + 1)
                .and_then(|next| next.get(0))
                .map_or(source_html.len(), |next| next.start());
            let block = &source_html[begin..end];
            let block = block
                .split("<div class=\"c-city-warning-around\">")
                .next()
                .unwrap_or(block);
            let issued = parse_issue(&match_html(&ISSUE, block))?;
            let description = match_html(&HEADLINE, block);
            let message = match_html(&MESSAGE, block);
            if description.is_empty() && message.is_empty() {
                return None;
            }
            let headline = first(&[&description, &message]);
            let (event, issuer) = headline_parts(headline);
            let severity_text = format!("{} {headline}", &capture[1]);
            let mut severity = "unknown";
            let normalized = severity_text.to_ascii_lowercase();
            for (words, level) in [
                (["warning--red", "红色", "red"], "extreme"),
                (["warning--orange", "橙色", "orange"], "severe"),
                (["warning--yellow", "黄色", "yellow"], "moderate"),
                (["warning--blue", "蓝色", "blue"], "minor"),
            ] {
                if NUMBERED_SEVERITY
                    .find_iter(&normalized)
                    .any(|found| words.contains(&found.as_str()))
                {
                    severity = level;
                    break;
                }
            }
            let guidance = GUIDANCE
                .captures(block)
                .and_then(|capture| capture.get(1))
                .map_or("", |found| found.as_str());
            let guidelines = PARAGRAPH
                .captures_iter(guidance)
                .flat_map(|item| guidelines(&clean_html(&item[1])))
                .collect();
            Some(Alert {
                description: headline.into(),
                event: event.into(),
                source: first(&[issuer, source.trim(), "QWeather"]).into(),
                area: area.into(),
                area_id: area_id.into(),
                severity: severity.into(),
                message,
                standard: match_html(&STANDARD, block),
                guidelines,
                issued,
                ..Alert::default()
            })
        })
        .collect()
}

pub async fn fetch_page(
    upstream: &Upstream,
    id: &str,
    language: &str,
    request: &HeaderMap,
    ip: Option<IpAddr>,
) -> Option<Collection> {
    if !page_id(id) {
        return None;
    }
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ACCEPT,
        "text/html,application/xhtml+xml".parse().unwrap(),
    );
    headers.insert(
        header::REFERER,
        "https://www.qweather.com/".parse().unwrap(),
    );
    if let Some(value) = request.get(header::USER_AGENT).filter(|ua| !ua.is_empty()) {
        headers.insert(header::USER_AGENT, value.clone());
    }
    if let Some(value) = request
        .get(header::ACCEPT_LANGUAGE)
        .cloned()
        .or_else(|| language.parse().ok())
    {
        headers.insert(header::ACCEPT_LANGUAGE, value);
    }
    crate::upstream::ip_headers(&mut headers, ip);
    let url = page_url(id, language, true);
    let response = upstream
        .send(
            Target::QWeatherWeb,
            Method::GET,
            url,
            headers,
            bytes::Bytes::new(),
            None,
        )
        .await
        .ok()?;
    if !response.status.is_success() {
        event(
            Level::Warn,
            format_args!(
                "alert_page reason=upstream-status status={}",
                response.status.as_u16()
            ),
        );
        return None;
    }
    if !response
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|mime| mime.to_ascii_lowercase().contains("text/html"))
    {
        event(
            Level::Warn,
            format_args!(
                "alert_page reason=unexpected-content-type content_type={}",
                diagnostics::format(&response.headers)
            ),
        );
        return None;
    }
    let Some(payload) = crate::upstream::decoded(&response, 2 * 1024 * 1024) else {
        event(
            Level::Warn,
            format_args!("alert_page reason=missing-or-oversized"),
        );
        return None;
    };
    let html = std::str::from_utf8(&payload)
        .map_err(|_| {
            event(Level::Warn, format_args!("alert_page reason=invalid-utf8"));
        })
        .ok()?;
    let rows = extract(html, id);
    event(
        Level::Debug,
        format_args!("alert_page bytes={} alerts={}", payload.len(), rows.len()),
    );
    Some(Collection {
        rows,
        attribution: page_url(id, language, false).into(),
    })
}

fn convert_qweather(row: &Value, fallback: &str) -> Option<Alert> {
    let issued = first_time(row, &["issuedTime", "effectiveTime"])?;
    let description = text(&row["headline"]);
    let message = text(&row["description"]);
    let mut message = first(&[&message, &description]).chars();
    let message = message
        .next()
        .map(|first| first.to_uppercase().chain(message).collect())
        .unwrap_or_default();
    let event = text(&row["eventType"]["name"]);
    let category = num(&row["eventType"]["code"]).and_then(qweather_category);
    let sender = text(&row["senderName"]);
    Some(Alert {
        description,
        phenomenon: first(&[category.unwrap_or(&event), "Other"]).into(),
        event,
        source: first(&[&sender, fallback]).into(),
        area: text(&row["areaName"]),
        area_id: first(&[&text(&row["areaId"]), &text(&row["areaCode"])]).into(),
        severity: text(&row["severity"]),
        certainty: row["certainty"].as_str().unwrap_or("unknown").trim().into(),
        urgency: row["urgency"].as_str().unwrap_or("unknown").trim().into(),
        importance: text(&row["importance"]),
        significance: text(&row["significance"]),
        token: first(&[
            &text(&row["token"]),
            &text(&row["eventType"]["code"]),
            &text(&row["icon"]),
        ])
        .into(),
        identifier: text(&row["id"]),
        message,
        guidelines: guidelines(first(&[
            &text(&row["instruction"]),
            &text(&row["instructions"]),
        ])),
        responses: row["responseTypes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .filter(|value| !value.is_empty())
            .collect(),
        issued,
        effective: first_time(row, &["effectiveTime"]),
        expire: first_time(row, &["expiresTime", "expireTime"]),
        onset: first_time(row, &["eventOnsetTime", "onsetTime", "effectiveTime"]),
        end: first_time(
            row,
            &["eventEndTime", "endTime", "expiresTime", "expireTime"],
        ),
        ..Alert::default()
    })
}

fn qweather_category(code: f64) -> Option<&'static str> {
    MAPS["alerts"]["qweatherCategories"]
        .as_array()?
        .iter()
        .find(|entry| {
            entry[1].as_array().is_some_and(|ranges| {
                ranges.iter().any(|pair| {
                    matches!((num(&pair[0]), num(&pair[1])), (Some(start), Some(end)) if (start..=end).contains(&code))
                })
            })
        })?[0]
        .as_str()
}

fn convert_caiyun(row: &Value) -> Option<Alert> {
    let issued = first_time(row, &["pubtimestamp"])?;
    let code = text(&row["code"]);
    let severity = match code.get(2..4) {
        Some("01") => "minor",
        Some("02") => "moderate",
        Some("03") => "severe",
        Some("04") => "extreme",
        _ => "unknown",
    };
    let description = text(&row["title"]);
    let message = first(&[&text(&row["description"]), &description]).into();
    let event = code
        .get(..2)
        .and_then(|prefix| MAPS["alerts"]["caiyunEvents"][prefix].as_str())
        .unwrap_or_default();
    Some(Alert {
        description,
        event: event.into(),
        message,
        source: first(&[&text(&row["source"]), "彩云天气"]).into(),
        area: text(&row["location"]),
        area_id: text(&row["adcode"]),
        severity: severity.into(),
        certainty: "unknown".into(),
        urgency: "unknown".into(),
        identifier: text(&row["alertId"]),
        token: code,
        issued,
        phenomenon: first(&[event, "Other"]).into(),
        ..Alert::default()
    })
}

fn cap_enum(value: &Value, values: &[&str]) -> String {
    num(value)
        .and_then(|value| values.get(value as usize).copied())
        .unwrap_or("unknown")
        .into()
}

fn convert_caiyun_v3_cap(row: &Value) -> Option<Alert> {
    let issued = first_time(row, &["sent_time"])?;
    let effective = first_time(row, &["effective_time"]).or(Some(issued));
    let expire = first_time(row, &["expires_time"]);
    let onset = first_time(row, &["onset_time"]).or(effective);
    let area = row["areas"]
        .as_array()?
        .iter()
        .find(|value| value.is_object());
    let geocode = area
        .and_then(|area| area["geocodes"].as_array())
        .into_iter()
        .flatten()
        .find(|geocode| !text(&geocode["value"]).is_empty());
    let sender_name = text(&row["sender_name"]);
    let source = first(&[
        &sender_name,
        match num(&row["source"]) {
            Some(1.0) => "US National Weather Service",
            Some(2.0) => "Environment and Climate Change Canada",
            _ => "",
        },
    ])
    .to_owned();
    let event = text(&row["event_name"]);
    let category = row["categories"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|value| match num(value) {
            Some(1.0) => Some("Geo"),
            Some(2.0) => Some("Met"),
            Some(3.0) => Some("Safety"),
            Some(4.0) => Some("Security"),
            Some(5.0) => Some("Rescue"),
            Some(6.0) => Some("Fire"),
            Some(7.0) => Some("Health"),
            Some(8.0) => Some("Env"),
            Some(9.0) => Some("Transport"),
            Some(10.0) => Some("Infra"),
            Some(11.0) => Some("CBRNE"),
            Some(12.0) => Some("Other"),
            _ => None,
        })
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if event.is_empty() {
                "Other".into()
            } else {
                event.clone()
            }
        });
    Some(Alert {
        description: text(&row["headline"]),
        event,
        source,
        area: area.map_or_else(String::new, |area| text(&area["area_desc"])),
        area_id: geocode.map_or_else(String::new, |value| text(&value["value"])),
        severity: match num(&row["severity"]) {
            Some(1.0) => "extreme",
            Some(2.0) => "severe",
            Some(3.0) => "moderate",
            Some(4.0) => "minor",
            _ => "unknown",
        }
        .into(),
        certainty: cap_enum(
            &row["certainty"],
            &[
                "unknown", "observed", "likely", "possible", "unlikely", "unknown",
            ],
        ),
        urgency: cap_enum(
            &row["urgency"],
            &[
                "unknown",
                "immediate",
                "expected",
                "future",
                "past",
                "unknown",
            ],
        ),
        phenomenon: category,
        identifier: text(&row["id"]),
        message: first(&[&text(&row["description"]), &text(&row["headline"])]).into(),
        guidelines: guidelines(&text(&row["instruction"])),
        issued,
        effective,
        expire,
        onset,
        end: expire,
        ..Alert::default()
    })
}

impl Providers<'_> {
    pub async fn alert_source(&self, provider: &str) -> Option<Collection> {
        match provider {
            "ColorfulCloudsV3CAP" => {
                let source = self.caiyun_v3_cap().await?;
                let rows = source["alerts"]
                    .as_array()?
                    .iter()
                    .filter_map(convert_caiyun_v3_cap)
                    .collect();
                Some(Collection {
                    rows,
                    attribution: "https://www.caiyunapp.com/h5".into(),
                })
            }
            "ColorfulClouds" => {
                let source = self.caiyun_realtime().await?;
                let rows = source["result"]["alert"]["content"]
                    .as_array()?
                    .iter()
                    .filter_map(convert_caiyun)
                    .collect();
                Some(Collection {
                    rows,
                    attribution: "https://www.caiyunapp.com/h5".into(),
                })
            }
            "QWeatherWeb" | "QWeather" => {
                let source = self
                    .qweather(
                        &format!(
                            "/weatheralert/v1/current/{}/{}",
                            self.location.latitude_text, self.location.longitude_text
                        ),
                        &[("lang", self.location.qweather_language())],
                    )
                    .await?;
                let attribution = source["metadata"]["attributions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .find(|value| {
                        !value.is_empty()
                            && !["延迟", "过时", "disclaimer", "delayed", "outdated"]
                                .iter()
                                .any(|term| value.to_ascii_lowercase().contains(term))
                    });
                let rows = source["alerts"]
                    .as_array()?
                    .iter()
                    .filter_map(|row| {
                        convert_qweather(row, attribution.unwrap_or("国家预警信息发布中心"))
                    })
                    .collect();
                Some(Collection {
                    rows,
                    attribution: "https://www.12379.cn/".into(),
                })
            }
            _ => None,
        }
    }

    pub async fn replace_alerts(&self, original: Option<Value>) -> Option<Value> {
        let mut current = original?;
        if self.settings.weather_alerts.provider == "WeatherKit" {
            return None;
        }
        let language = current["metadata"]["language"]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(&self.location.language)
            .to_owned();
        let language = if language.is_empty() {
            "zh-CN"
        } else {
            &language
        };
        let provider = self.settings.weather_alerts.provider.as_str();
        if !matches!(
            provider,
            "QWeather" | "ColorfulClouds" | "ColorfulCloudsV3CAP"
        ) {
            let attribution = current["detailsUrl"].clone();
            let identifier = parse_page_url(attribution.as_str()?)?;
            let encoded_id = encode_uri_component(&identifier);
            current["detailsUrl"] = json!(apple_details_url(&encoded_id, language, "qweather"));
            if current["metadata"].is_null() {
                current["metadata"] = json!({});
            }
            if let Some(metadata) = current["metadata"].as_object_mut() {
                metadata.insert("attributionUrl".into(), attribution);
                if metadata
                    .get("providerLogo")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                    && let Some(logo) = metadata
                        .get("providerName")
                        .and_then(Value::as_str)
                        .and_then(|name| self.logo(name))
                {
                    metadata.insert("providerLogo".into(), json!(logo));
                }
            }
            if current.get("alerts").is_none() {
                current["alerts"] = json!([]);
            }
            event(
                Level::Debug,
                format_args!("alert_link target=Apple id_kind=page"),
            );
            // The Apple page requests details separately. Keep its link usable
            // even if the provider cannot enrich the existing summaries now.
            if let Some(collection) = fetch_page(
                self.upstream,
                &identifier,
                language,
                &HeaderMap::new(),
                self.ip,
            )
            .await
                && let Some(alerts) = current["alerts"].as_array_mut()
            {
                fill_existing(alerts, &collection.rows);
            }
            return Some(current);
        }
        if !matches!(
            current["metadata"]["providerName"].as_str(),
            Some("国家预警信息发布中心" | "國家預警信息發布中心" | "National Early Warning Center")
        ) {
            return None;
        }
        if current.get("alerts").is_none() {
            current["alerts"] = json!([]);
        }
        if let Some(collection) = self.alert_source(provider).await
            && let Some(alerts) = current["alerts"].as_array_mut()
        {
            fill_existing(alerts, &collection.rows);
        }
        // The modules match coordinate IDs with a literal comma.
        let coordinates = format!(
            "{},{}",
            self.location.latitude_text, self.location.longitude_text
        );
        let party = if provider == "ColorfulCloudsV3CAP" {
            "ColorfulClouds"
        } else {
            provider
        };
        current["detailsUrl"] = json!(apple_details_url(&coordinates, language, party));
        event(
            Level::Debug,
            format_args!("alert_link target=Apple id_kind=coordinates"),
        );
        current["metadata"]["attributionUrl"] = json!(if provider == "QWeather" {
            "https://developer.qweather.com/attribution.html"
        } else {
            "https://www.caiyunapp.com/h5"
        });
        Some(current)
    }
}

fn compact(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .replace("预警信号", "")
        .replace("预警", "")
        .replace("警报", "")
        .replace("报告", "")
}

fn score(item: &Value, source: &Alert) -> u32 {
    let equals = |key: &str, source: &str, weight| {
        let apple = compact(item[key].as_str().unwrap_or_default());
        if !apple.is_empty() && apple == compact(source) {
            weight
        } else {
            0
        }
    };
    let contains = |key: &str, source: &str, weight| {
        let apple = compact(item[key].as_str().unwrap_or_default());
        if !apple.is_empty() && compact(source).contains(&apple) {
            weight
        } else {
            0
        }
    };
    equals("areaId", &source.area_id, 60)
        + equals("areaName", &source.area, 40)
        + equals("token", &source.token, 50)
        + equals("description", &source.event, 50)
        + equals("description", &source.phenomenon, 50)
        + contains("description", &source.description, 40)
        + contains("description", &source.message, 30)
        + contains("phenomenon", &source.phenomenon, 30)
        + if source.severity.eq_ignore_ascii_case("unknown") {
            0
        } else {
            equals("severity", &source.severity, 10)
        }
}

fn summary_enum(value: &str, allowed: &[&str]) -> Option<String> {
    let normalized = value.replace(['_', '-'], "");
    let normalized: String = normalized
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    allowed
        .iter()
        .find(|variant| variant.replace('_', "").eq_ignore_ascii_case(&normalized))
        .map(|variant| (*variant).to_owned())
}

fn fill_existing(apple: &mut [Value], source: &[Alert]) {
    let mut used = HashSet::new();
    for (index, alert) in apple.iter_mut().enumerate() {
        if !alert.is_object() {
            continue;
        }
        let best = source
            .iter()
            .enumerate()
            .filter(|(index, _)| !used.contains(index))
            .map(|(index, row)| (score(alert, row), std::cmp::Reverse(index)))
            .max();
        let selected = match best {
            Some((points, std::cmp::Reverse(index))) if points >= 30 => index,
            _ if index < source.len() && !used.contains(&index) => index,
            _ => {
                event(
                    Level::Debug,
                    format_args!("alert_merge apple_index={index} result=unmatched"),
                );
                continue;
            }
        };
        event(
            Level::Debug,
            format_args!("alert_merge apple_index={index} source_index={selected}"),
        );
        used.insert(selected);
        let row = &source[selected];
        for (key, value) in [
            ("areaId", &row.area_id),
            ("areaName", &row.area),
            ("source", &row.source),
            ("token", &row.token),
        ] {
            if !value.is_empty() && text(&alert[key]).is_empty() {
                alert[key] = json!(value);
            }
        }
        let phenomenon = text(&alert["phenomenon"]);
        if !row.phenomenon.is_empty()
            && (phenomenon.is_empty()
                || phenomenon.eq_ignore_ascii_case("other")
                || phenomenon.eq_ignore_ascii_case("unknown"))
        {
            alert["phenomenon"] = json!(row.phenomenon);
        }
        let headline = title(row);
        let existing = text(&alert["description"]);
        if !headline.is_empty()
            && (!row.description.is_empty()
                || existing.is_empty()
                || existing.eq_ignore_ascii_case("other")
                || existing.eq_ignore_ascii_case("unknown"))
        {
            alert["description"] = json!(headline);
        }
        for (key, value) in [
            ("effectiveTime", row.effective.or(Some(row.issued))),
            ("issuedTime", Some(row.issued)),
            (
                "eventOnsetTime",
                row.onset.or(row.effective).or(Some(row.issued)),
            ),
            (
                "eventEndTime",
                row.end
                    .or(row.expire)
                    .or_else(|| timestamp(&alert["expireTime"])),
            ),
            ("expireTime", row.expire.or(row.end)),
        ] {
            if let Some(value) = value.filter(|value| *value > 0)
                && timestamp(&alert[key]).is_none_or(|time| time == 0)
            {
                alert[key] = json!(value);
            }
        }
        for (key, value, allowed) in [
            (
                "certainty",
                row.certainty.as_str(),
                &["OBSERVED", "LIKELY", "POSSIBLE", "UNLIKELY", "UNKNOWN"][..],
            ),
            (
                "severity",
                row.severity.as_str(),
                &["UNKNOWN", "EXTREME", "SEVERE", "MODERATE", "MINOR"],
            ),
            (
                "urgency",
                row.urgency.as_str(),
                &["IMMEDIATE", "EXPECTED", "FUTURE", "PAST", "UNKNOWN"],
            ),
            (
                "significance",
                row.significance.as_str(),
                &[
                    "ADVISORY",
                    "WATCH",
                    "WARNING",
                    "STATEMENT",
                    "EMERGENCY",
                    "UNKNOWN",
                ],
            ),
            (
                "importance",
                first(&[&row.importance, importance(&row.severity)]),
                &["HIGH", "NORMAL", "LOW"],
            ),
        ] {
            let existing = text(&alert[key]);
            if (existing.is_empty() || existing.eq_ignore_ascii_case("unknown"))
                && let Some(value) = summary_enum(value, allowed)
            {
                alert[key] = json!(value);
            }
        }
        if alert["responses"].as_array().is_none_or(Vec::is_empty) {
            let mut responses = Vec::new();
            for value in action_responses(row) {
                if let Some(value) = summary_enum(
                    &value,
                    &[
                        "EVACUATE",
                        "SHELTER",
                        "EXECUTE",
                        "PREPARE",
                        "AVOID",
                        "MONITOR",
                        "ASSESS",
                        "ALL_CLEAR",
                        "NONE",
                    ],
                ) && !responses.contains(&value)
                {
                    responses.push(value);
                }
            }
            if !responses.is_empty() {
                alert["responses"] = json!(responses);
            }
        }
    }
}

fn action_responses(row: &Alert) -> Vec<String> {
    let mut responses = Vec::new();
    if !row.responses.is_empty() {
        for value in &row.responses {
            if !responses.contains(value) {
                responses.push(value.clone());
            }
        }
        return responses;
    }
    for line in &row.guidelines {
        let line: String = line
            .to_lowercase()
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        for (response, words) in [
            ("evacuate", &["撤离", "疏散", "转移", "离开", "evacuat"][..]),
            (
                "shelter",
                &[
                    "就地",
                    "躲避",
                    "避难",
                    "避险",
                    "避风",
                    "室内",
                    "躲到",
                    "takeshelter",
                    "seekshelter",
                ],
            ),
            (
                "execute",
                &[
                    "执行",
                    "实施",
                    "预案",
                    "计划",
                    "execute",
                    "carryout",
                    "implement",
                ],
            ),
            (
                "prepare",
                &["准备", "防范", "防护", "备好", "prepare", "preparations"],
            ),
            (
                "avoid",
                &[
                    "远离", "避免", "不要", "切勿", "勿", "别", "avoid", "stayaway", "keepaway",
                    "donot", "dont",
                ],
            ),
            (
                "monitor",
                &[
                    "关注", "留意", "监测", "观察", "跟踪", "monitor", "watch", "followup",
                ],
            ),
            ("assess", &["评估", "检查", "assess", "inspect"]),
            ("allClear", &["解除", "恢复正常", "allclear"]),
            ("none", &["无需", "不需", "无须", "none"]),
        ] {
            if words.iter().any(|word| line.contains(word)) {
                if !responses.iter().any(|value| value == response) {
                    responses.push(response.into());
                }
                break;
            }
        }
    }
    if responses.is_empty() && !row.guidelines.is_empty() {
        responses.push("monitor".into());
    }
    responses
}

fn importance(severity: &str) -> &'static str {
    match severity.to_ascii_lowercase().as_str() {
        "extreme" | "severe" => "high",
        "minor" => "low",
        _ => "normal",
    }
}

fn iso(seconds: i64) -> String {
    DateTime::<Utc>::from_timestamp(seconds, 0).map_or_else(String::new, |date| {
        date.to_rfc3339_opts(SecondsFormat::Millis, true)
    })
}

fn stable_id(text: &str) -> String {
    let mut bytes = [0; 16];
    for (index, value) in [0x811c9dc5_u32, 0x9e3779b9, 0x85ebca6b, 0xc2b2ae35]
        .into_iter()
        .enumerate()
    {
        let value = text.encode_utf16().fold(value, |word, character| {
            (word ^ (u32::from(character) + index as u32)).wrapping_mul(0x01000193)
        });
        bytes[index * 4..index * 4 + 4].copy_from_slice(&value.to_be_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

impl Collection {
    pub fn details(&self, identifier: &str, language: &str, country: &str) -> Value {
        let mut rows = Vec::new();
        for (precedence, row) in self.rows.iter().enumerate() {
            let uid = stable_id(&format!(
                "{identifier}:{}",
                first(&[&row.identifier, &precedence.to_string()])
            ));
            let instructions = row.guidelines.join("\n");
            let messages: Vec<_> = [&row.message, &row.standard, &instructions]
                .into_iter()
                .filter(|value| !value.is_empty())
                .map(|value| json!({"language": language, "text": value}))
                .collect();
            let messages = if messages.is_empty() && !row.description.is_empty() {
                vec![json!({"language": language, "text": row.description})]
            } else {
                messages
            };
            let effective = row.effective.unwrap_or(row.issued);
            let mut value = json!({
                "id": uid, "attributionURL": self.attribution, "countryCode": country, "eventSource": country,
                "description": title(row), "detailsUrl": format!("#{uid}"),
                "effectiveTime": iso(effective), "eventOnsetTime": iso(row.onset.unwrap_or(effective)),
                "expireTime": row.expire.map_or_else(|| "9999-12-31T23:59:59Z".into(), iso),
                "issuedTime": iso(row.issued), "reportedAt": iso(row.issued),
                "certainty": first(&[&row.certainty, "unknown"]), "urgency": first(&[&row.urgency, "unknown"]),
                "importance": first(&[&row.importance, importance(&row.severity)]),
                "severity": first(&[&row.severity, "unknown"]), "source": row.source,
                "messages": messages, "responses": action_responses(row), "name": "WeatherAlert", "precedence": precedence,
            });
            if let Some(end) = row.end.or(row.expire) {
                value["eventEndTime"] = json!(iso(end));
            }
            for (key, field) in [
                ("areaId", &row.area_id),
                ("areaName", &row.area),
                ("phenomenon", &row.phenomenon),
                ("significance", &row.significance),
                ("token", &row.token),
            ] {
                if !field.is_empty() {
                    value[key] = json!(field);
                }
            }
            rows.push(value);
        }
        json!(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_alerts_default_missing_enums_without_overwriting_existing_values() {
        let qweather = convert_qweather(&json!({"issuedTime": 60}), "test").unwrap();
        let caiyun = convert_caiyun(&json!({"pubtimestamp": 60, "code": "0501"})).unwrap();
        for alert in [qweather, caiyun] {
            let mut apple = [json!({})];
            fill_existing(&mut apple, std::slice::from_ref(&alert));
            assert_eq!(apple[0]["certainty"], "UNKNOWN");
            assert_eq!(apple[0]["urgency"], "UNKNOWN");
            let mut apple = [json!({"certainty": "LIKELY", "urgency": "IMMEDIATE"})];
            fill_existing(&mut apple, &[alert]);
            assert_eq!(apple[0]["certainty"], "LIKELY");
            assert_eq!(apple[0]["urgency"], "IMMEDIATE");
        }
    }

    #[test]
    fn caiyun_v3_cap_alerts_convert_to_apple_fields() {
        let alert = convert_caiyun_v3_cap(&json!({
            "id": "cap-1",
            "sent_time": 1_735_689_600,
            "effective_time": 1_735_689_660,
            "onset_time": 1_735_689_720,
            "expires_time": 1_735_693_200,
            "sender_name": "Caiyun CAP",
            "headline": "寒潮蓝色预警",
            "description": "请注意防寒保暖",
            "instruction": "1. 减少外出\n2. 做好防护",
            "event_name": "寒潮",
            "severity": 4,
            "certainty": 2,
            "urgency": 2,
            "categories": [2],
            "areas": [{
                "area_desc": "南京市",
                "geocodes": [{"value": "101190101"}]
            }]
        }))
        .unwrap();
        assert_eq!(alert.identifier, "cap-1");
        assert_eq!(alert.area, "南京市");
        assert_eq!(alert.area_id, "101190101");
        assert_eq!(alert.severity, "minor");
        assert_eq!(alert.certainty, "likely");
        assert_eq!(alert.urgency, "expected");
        assert_eq!(alert.phenomenon, "Met");
        assert_eq!(alert.guidelines, ["减少外出", "做好防护"]);
        assert_eq!(alert.effective, Some(1_735_689_660));
        assert_eq!(alert.onset, Some(1_735_689_720));
        assert_eq!(alert.expire, Some(1_735_693_200));
    }

    #[test]
    fn page_parser_keeps_full_title_and_independent_action_texts() {
        let html = r#"<h1 class="c-submenu__location">测试市</h1>
        <div class="c-city-warning-events warning--orange">
        <h3>测试市气象台发布暴雨橙色预警信号</h3>
        <p>发布日期：2026-01-01 14:30</p>
        <p class="warning-events__txt">请远离河道<br>注意安全。</p>
        <div class="warning-defense__txt"><p>1. 转移人员</p><p>2. 持续关注</p></div></div>"#;
        for instant in [
            "2026-01-01T06:30Z",
            "2026-01-01T14:30+0800",
            "2026-01-01T14:30+08:00",
        ] {
            assert_eq!(parse_issue(instant), parse_issue("2026-01-01T06:30:00Z"));
        }
        assert_eq!(parse_issue("2026-01-01T14:30+2460"), None);
        let identifier = "test-101010100";
        let rows = extract(html, identifier);
        let details = Collection {
            rows,
            attribution: page_url(identifier, "zh-CN", false).into(),
        }
        .details(identifier, "zh-CN", "CN");
        assert_eq!(details[0]["description"], "暴雨橙色预警");
        assert_eq!(details[0]["issuedTime"], "2026-01-01T06:30:00.000Z");
        assert_eq!(details[0]["source"], "测试市气象台");
        assert_eq!(details[0]["responses"], json!(["evacuate", "monitor"]));
        assert_eq!(details[0]["messages"][0]["text"], "请远离河道\n注意安全。");
        let traditional = Collection {
            rows: extract(html, identifier),
            attribution: page_url(identifier, "zh-Hant", false).into(),
        }
        .details(identifier, "zh-Hant", "TW");
        assert_eq!(traditional[0]["messages"][0]["language"], "zh-Hant");
        assert_eq!(
            parse_page_url(page_url(identifier, "en", true).as_str()).as_deref(),
            Some(identifier)
        );
        assert!(parse_page_url("https://www.qweather.com:8443/severe-weather/test-101010100.html?from=AppleWeatherService").is_none());
    }

    #[test]
    fn page_parser_handles_multiple_alerts_and_fractional_timestamps() {
        let html = r#"<h1 class="c-submenu__location">测试市</h1>
        <div class="c-city-warning-events warning--orange">
        <h3>测试市气象台发布暴雨橙色预警信号</h3>
        <p>发布日期：2026-01-01T14:30:45.123+0800</p>
        <p class="warning-events__txt">请远离河道。</p></div>
        <div class="c-city-warning-events warning--yellow">
        <h3>测试市气象台发布大雾黄色预警信号</h3>
        <p>发布日期：2026-01-01T06:30:00.500Z</p>
        <p class="warning-events__txt">注意能见度。</p></div>"#;
        let rows = extract(html, "test-101010100");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].severity, "severe");
        assert_eq!(rows[1].severity, "moderate");
        assert_eq!(rows[0].issued, 1_767_249_045);
        assert_eq!(rows[1].issued, 1_767_249_000);
    }
}
