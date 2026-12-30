use chrono::{Month, NaiveDate};
use cookie_store::{Cookie, CookieDomain, CookieExpiration};
use hyper::{HeaderMap, header};
use regex::Regex;
use std::{
    cmp::Reverse,
    sync::{LazyLock, Mutex},
    time::SystemTime,
};
use url::Url;

// Some provider paths vary by location. Bound the number of distinct default paths.
const MAX_COOKIES: usize = 64;
const MAX_COOKIE_BYTES: usize = 4096;

// RFC 6265 §5.1.1 uses date tokens, not a fixed HTTP date format. Like
// tough-cookie, interpret the clock as UTC regardless of any zone suffix.
fn cookie_date(value: &str) -> Option<CookieExpiration> {
    static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([0-9]{1,2}):([0-9]{1,2}):([0-9]{1,2})(?:[^0-9]|$)").unwrap()
    });
    let mut day = None;
    let mut month = None;
    let mut year = None;
    let mut clock = None;
    for token in value.split(|c: char| c != ':' && !c.is_ascii_alphanumeric()) {
        if clock.is_none()
            && let Some(parts) = CLOCK.captures(token)
        {
            clock = Some((
                parts[1].parse().ok()?,
                parts[2].parse().ok()?,
                parts[3].parse().ok()?,
            ));
            continue;
        }
        let digits = token.bytes().take_while(u8::is_ascii_digit).count();
        if day.is_none() && (1..=2).contains(&digits) {
            day = token[..digits].parse().ok();
        } else if year.is_none() && (2..=4).contains(&digits) {
            year = token[..digits].parse().ok();
        } else if month.is_none() {
            month = token.get(..3).and_then(|name| name.parse::<Month>().ok());
        }
    }
    let year = match year? {
        n @ 0..=69 => 2000 + n,
        n @ 70..=99 => 1900 + n,
        n @ 1601.. => n,
        _ => return None,
    };
    let (hour, minute, second) = clock?;
    let date = NaiveDate::from_ymd_opt(year, month?.number_from_month(), day?)?;
    let utc = date.and_hms_opt(hour, minute, second)?.and_utc();
    Some(CookieExpiration::AtUtc(SystemTime::from(utc).into()))
}

fn parse_cookie<'a>(raw: &'a str, url: &Url) -> Option<Cookie<'a>> {
    let mut cookie = Cookie::parse(raw, url).ok()?;
    if let CookieDomain::Suffix(domain) = &cookie.domain
        && psl::domain_str(domain).is_none()
    {
        return None;
    }
    // tough-cookie checks prefixes after resolving the default path.
    let host_prefix = cookie.name().starts_with("__Host-");
    if (host_prefix || cookie.name().starts_with("__Secure-")) && cookie.secure() != Some(true) {
        return None;
    }
    if host_prefix
        && (!matches!(cookie.domain, CookieDomain::HostOnly(_)) || cookie.path.as_ref() != "/")
    {
        return None;
    }
    if cookie.max_age().is_none()
        && let Some((_, attributes)) = raw.split_once(';')
    {
        // The last valid Expires wins, including when an invalid one follows it.
        cookie.expires = attributes
            .rsplit(';')
            .find_map(|attribute| {
                let (name, value) = attribute.split_once('=')?;
                if name.trim().eq_ignore_ascii_case("expires") {
                    cookie_date(value)
                } else {
                    None
                }
            })
            .unwrap_or(CookieExpiration::SessionEnd);
    }
    Some(cookie)
}

#[derive(Default)]
pub(super) struct CookieJar(Mutex<Vec<Cookie<'static>>>);

impl CookieJar {
    pub(super) fn apply(&self, url: &Url, headers: &mut HeaderMap) {
        headers.remove(header::COOKIE);
        let mut jar = self.0.lock().unwrap();
        jar.retain(|cookie| !cookie.is_expired());
        let mut matches: Vec<_> = jar.iter().filter(|cookie| cookie.matches(url)).collect();
        // Send more specific paths first, retaining creation order for ties.
        matches.sort_by_key(|cookie| Reverse(cookie.path.len()));
        let mut value = String::new();
        for cookie in matches {
            if !value.is_empty() {
                value.push_str("; ");
            }
            value.push_str(cookie.name());
            value.push('=');
            value.push_str(cookie.value());
        }
        if !value.is_empty()
            && let Ok(mut value) = header::HeaderValue::from_str(&value)
        {
            value.set_sensitive(true);
            headers.insert(header::COOKIE, value);
        }
    }

    pub(super) fn store(&self, url: &Url, headers: &HeaderMap) {
        if !headers.contains_key(header::SET_COOKIE) {
            return;
        }
        let mut jar = self.0.lock().unwrap();
        jar.retain(|cookie| !cookie.is_expired());
        for value in headers.get_all(header::SET_COOKIE) {
            let Ok(raw) = value.to_str() else { continue };
            if raw.len() > MAX_COOKIE_BYTES {
                continue;
            }
            let Some(cookie) = parse_cookie(raw, url) else {
                continue;
            };
            let existing = jar.iter().position(|old| {
                old.name() == cookie.name()
                    && old.domain.as_cow() == cookie.domain.as_cow()
                    && old.path.as_ref() == cookie.path.as_ref()
            });
            if let Some(index) = existing {
                if cookie.is_expired() {
                    jar.remove(index);
                } else {
                    jar[index] = cookie.into_owned();
                }
            } else if !cookie.is_expired() {
                if jar.len() == MAX_COOKIES {
                    jar.remove(0);
                }
                jar.push(cookie.into_owned());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(path: &str, values: &[&str]) -> Option<String> {
        let url = Url::parse(&format!("https://api.example.com{path}")).unwrap();
        let jar = CookieJar::default();
        let mut headers = HeaderMap::new();
        for value in values {
            headers.insert(header::SET_COOKIE, value.parse().unwrap());
            jar.store(&url, &headers);
        }
        jar.apply(&url, &mut headers);
        headers
            .get(header::COOKIE)
            .map(|v| v.to_str().unwrap().to_owned())
    }

    #[test]
    fn expires_deletes_existing_cookies_but_max_age_takes_precedence() {
        for date in [
            "Thu, 1 Jan 1970 00:00:00 GMT",
            "Thu, 01 Jan 1970 00:00:00 UTC",
            "Thu, 01 Jan 1970 00:00:00 +0000",
            "01-JAN-70 0:0:0 gmt",
        ] {
            let expired = format!("sid=old; Expires={date}");
            assert_eq!(round_trip("/", &["sid=one", &expired]), None, "{date}");
            let renewed = format!("{expired}; Max-Age=3600");
            assert_eq!(round_trip("/", &[&renewed]).as_deref(), Some("sid=old"));
        }
        assert_eq!(
            round_trip("/", &["sid=one; Max-Age=0; Expires=1 Jan 2069 0:0:0"]),
            None
        );
        assert_eq!(
            round_trip("/", &["sid=one; Expires=31 Feb 1970 00:00:00 GMT"]).as_deref(),
            Some("sid=one")
        );
    }

    #[test]
    fn last_valid_expires_sets_an_absolute_deadline() {
        let url = Url::parse("https://api.example.com/").unwrap();
        let cookie = parse_cookie(
            "sid=one; Expires=1 Jan 1970 00:00:00 GMT; expires=1 JAN 69 0:0:0 UTC; Expires=invalid",
            &url,
        )
        .unwrap();
        let CookieExpiration::AtUtc(deadline) = cookie.expires else {
            panic!("expected a persistent cookie");
        };
        assert_eq!(deadline.unix_timestamp(), 3_124_224_000); // 2069-01-01 UTC
    }

    #[test]
    fn cookie_prefixes_are_checked_before_replacement_and_deletion() {
        let host = "__Host-id=one; Secure; Path=/";
        for invalid in [
            "__Host-id=two; Path=/",
            "__Host-id=two; Secure; Path=/; Domain=api.example.com; Max-Age=0",
            "__Host-id=two; Secure; Path=/; Domain=example.com",
            "__Host-id=two; Secure; Path=/weather",
            "__Host-id=two; Secure",
        ] {
            assert_eq!(
                round_trip("/weather/now", &[host, invalid]).as_deref(),
                Some("__Host-id=one"),
                "{invalid}"
            );
        }
        assert_eq!(
            round_trip("/now", &["__Host-id=one; Secure"]).as_deref(),
            Some("__Host-id=one")
        );
        assert_eq!(
            round_trip("/", &["__Secure-id=one; Secure", "__Secure-id=two"]).as_deref(),
            Some("__Secure-id=one")
        );
        assert_eq!(
            round_trip("/", &["__secure-id=one"]).as_deref(),
            Some("__secure-id=one")
        );
    }
}
