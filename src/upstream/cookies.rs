use chrono::{Month, NaiveDate};
use cookie_store::{Cookie, CookieDomain, CookieExpiration};
use hyper::{HeaderMap, header};
use regex::Regex;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{LazyLock, Mutex},
    time::SystemTime,
};
use url::Url;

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

// Match fetch-cookie's set-cookie-parser 2.7.2 boundary rule. A comma starts
// another cookie only if '=' comes before the next ';' or ',' (unlike Expires).
fn split_set_cookie(mut raw: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if raw.is_empty() {
            return None;
        }
        for (index, _) in raw.match_indices(',') {
            let rest = &raw[index + 1..];
            let delimiter = rest.bytes().find(|b| matches!(b, b'=' | b';' | b','));
            if delimiter == Some(b'=') {
                let cookie = &raw[..index];
                raw = rest.trim_start();
                return Some(cookie);
            }
        }
        Some(std::mem::take(&mut raw))
    })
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

// IDs also record creation order across host-only and parent-domain buckets.
type Id = u64;
// Probe only prefix lengths actually stored for the domain, even on deep URLs.
type Paths = BTreeMap<usize, HashMap<String, Vec<Id>>>;

#[derive(Default)]
struct Store {
    next_id: Id,
    domains: HashMap<String, Paths>,
    cookies: HashMap<Id, Cookie<'static>>,
    deadlines: BTreeSet<(SystemTime, Id)>,
}

fn domain(domain: &CookieDomain) -> &str {
    match domain {
        CookieDomain::HostOnly(host) | CookieDomain::Suffix(host) => host,
        _ => unreachable!("parsed cookies have an effective domain"),
    }
}

impl Store {
    fn set_expiration(&mut self, id: Id, expiration: CookieExpiration) {
        let cookie = self.cookies.get_mut(&id).unwrap();
        if let CookieExpiration::AtUtc(old) = cookie.expires {
            self.deadlines.remove(&(old.into(), id));
        }
        if let CookieExpiration::AtUtc(new) = expiration {
            self.deadlines.insert((new.into(), id));
        }
        cookie.expires = expiration;
    }

    fn remove(&mut self, id: Id) {
        let cookie = self.cookies.remove(&id).unwrap();
        if let CookieExpiration::AtUtc(time) = cookie.expires {
            self.deadlines.remove(&(time.into(), id));
        }
        let host = domain(&cookie.domain);
        let lengths = self.domains.get_mut(host).unwrap();
        let paths = lengths.get_mut(&cookie.path.len()).unwrap();
        let ids = paths.get_mut(cookie.path.as_ref()).unwrap();
        ids.retain(|&other| other != id);
        if ids.is_empty() {
            paths.remove(cookie.path.as_ref());
        }
        if paths.is_empty() {
            lengths.remove(&cookie.path.len());
        }
        if lengths.is_empty() {
            self.domains.remove(host);
        }
    }

    fn expire_due(&mut self) {
        let now = SystemTime::now();
        while let Some(&(time, id)) = self.deadlines.first()
            && time <= now
        {
            self.remove(id);
        }
    }

    fn store(&mut self, cookie: Cookie<'_>) {
        let host = domain(&cookie.domain);
        let path = cookie.path.as_ref();
        let existing = self
            .domains
            .get(host)
            .and_then(|lengths| lengths.get(&path.len()))
            .and_then(|paths| paths.get(path))
            .and_then(|ids| {
                ids.iter()
                    .copied()
                    .find(|id| self.cookies[id].name() == cookie.name())
            });
        if cookie.is_expired() {
            if let Some(id) = existing {
                self.remove(id);
            }
            return;
        }
        let id = existing.unwrap_or_else(|| {
            let id = self.next_id;
            self.next_id += 1;
            self.domains
                .entry(host.to_owned())
                .or_default()
                .entry(path.len())
                .or_default()
                .entry(path.to_owned())
                .or_default()
                .push(id);
            id
        });
        if let Some(old) = self.cookies.insert(id, cookie.into_owned())
            && let CookieExpiration::AtUtc(time) = old.expires
        {
            self.deadlines.remove(&(time.into(), id));
        }
        if let CookieExpiration::AtUtc(time) = self.cookies[&id].expires {
            self.deadlines.insert((time.into(), id));
        }
    }

    fn matching(&self, url: &Url) -> Vec<Id> {
        let mut matches = Vec::new();
        let path = url.path();
        for host in std::iter::successors(url.host_str(), |host| {
            host.split_once('.').map(|(_, tail)| tail)
        }) {
            let Some(lengths) = self.domains.get(host) else {
                continue;
            };
            for (&len, paths) in lengths.range(..=path.len()) {
                let Some(ids) = path.get(..len).and_then(|prefix| paths.get(prefix)) else {
                    continue;
                };
                // Let cookie_store enforce slash boundaries, HostOnly and Secure.
                matches.extend(
                    ids.iter()
                        .copied()
                        .filter(|id| self.cookies[id].matches(url)),
                );
            }
        }
        matches.sort_unstable_by_key(|id| (Reverse(self.cookies[id].path.len()), *id));
        matches
    }
}

#[derive(Default)]
pub(super) struct CookieJar(Mutex<Store>);

impl CookieJar {
    pub(super) fn apply(&self, url: &Url, headers: &mut HeaderMap) {
        // fetch-cookie preserves the request header when no stored cookie matches.
        let mut jar = self.0.lock().unwrap();
        jar.expire_due();
        let mut value = String::new();
        for id in jar.matching(url) {
            // tough-cookie measures Max-Age from the most recent matching access.
            if let Some(max_age) = jar.cookies[&id].max_age() {
                jar.set_expiration(id, max_age.into());
            }
            let cookie = &jar.cookies[&id];
            if !value.is_empty() {
                value.push_str("; ");
            }
            value.push_str(cookie.name());
            value.push('=');
            value.push_str(cookie.value());
        }
        drop(jar);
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
        let cookies: Vec<_> = headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(split_set_cookie)
            .filter_map(|raw| parse_cookie(raw, url))
            .collect();
        let mut jar = self.0.lock().unwrap();
        jar.expire_due();
        for cookie in cookies {
            jar.store(cookie);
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
    fn combined_set_cookie_preserves_dates_values_and_update_order() {
        assert_eq!(
            round_trip("/", &["a=1; Path=/, b=2; Path=/"]).as_deref(),
            Some("a=1; b=2")
        );
        assert_eq!(
            round_trip(
                "/",
                &[
                    "a=1, b=2",
                    "a=gone; Expires=Thu, 01 Jan 1970 00:00:00 GMT,b=3",
                    "c=4; Expires=Tue, 01 Jan 2069 00:00:00 GMT, d=5",
                    "b=; Max-Age=0, c=new==",
                ],
            )
            .as_deref(),
            Some("c=new==; d=5")
        );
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
    fn indexed_lookup_preserves_path_specificity_and_creation_order_across_domains() {
        let url = Url::parse("https://api.example.com/a/b").unwrap();
        let jar = CookieJar::default();
        let mut headers = HeaderMap::new();
        for value in [
            "root=1; Path=/; Domain=example.com",
            "host=2; Path=/",
            "parent=3; Path=/a; Domain=example.com",
            "sub=4; Path=/a/",
            "exact=5; Path=/a/b",
            "host=6; Path=/",
            "local=7; Path=/a",
            "deep=8; Path=/a//",
            "root=9; Path=/",
        ] {
            headers.append(header::SET_COOKIE, value.parse().unwrap());
        }
        jar.store(&url, &headers);
        for (path, expected) in [
            ("/", "root=1; host=6; root=9"),
            ("/a", "parent=3; local=7; root=1; host=6; root=9"),
            ("/a/", "sub=4; parent=3; local=7; root=1; host=6; root=9"),
            (
                "/a/b",
                "exact=5; sub=4; parent=3; local=7; root=1; host=6; root=9",
            ),
            ("/a/bb", "sub=4; parent=3; local=7; root=1; host=6; root=9"),
            (
                "/a//b",
                "deep=8; sub=4; parent=3; local=7; root=1; host=6; root=9",
            ),
            ("/ab", "root=1; host=6; root=9"),
            ("https://other.example.com/a/b", "parent=3; root=1"),
        ] {
            let mut request = HeaderMap::new();
            jar.apply(&url.join(path).unwrap(), &mut request);
            assert_eq!(request[header::COOKIE], expected, "{path}");
        }
    }

    #[test]
    fn replaced_and_expired_entries_leave_no_stale_indexes() {
        let url = Url::parse("https://api.example.com/a/b").unwrap();
        let mut store = Store::default();
        for value in ["a=1; Max-Age=30", "b=2; Max-Age=60", "a=3; Path=/a"] {
            store.store(parse_cookie(value, &url).unwrap());
        }
        assert_eq!(store.deadlines.len(), 1);
        assert_eq!(store.matching(&url), [0, 1]);
        store.set_expiration(1, CookieExpiration::from(0_u64));
        store.expire_due();
        assert_eq!(store.matching(&url), [0]);
        assert!(store.deadlines.is_empty());
        store.store(parse_cookie("a=; Max-Age=0", &url).unwrap());
        assert!(store.domains.is_empty());
        assert!(store.cookies.is_empty());
        assert!(store.deadlines.is_empty());
    }

    #[test]
    fn only_matching_live_max_age_cookies_are_renewed() {
        let url = Url::parse("https://api.example.com/weather").unwrap();
        let jar = CookieJar::default();
        let mut headers = HeaderMap::new();
        for value in [
            "active=1; Max-Age=3600; Path=/weather",
            "other=1; Max-Age=3600; Path=/other",
            "fixed=1; Expires=1 Jan 2069 00:00:00 GMT; Path=/",
        ] {
            headers.append(header::SET_COOKIE, value.parse().unwrap());
        }
        jar.store(&url, &headers);
        // Simulate the last minute of the idle timeout without sleeping.
        let soon = CookieExpiration::from(60_u64);
        let fixed = {
            let mut store = jar.0.lock().unwrap();
            store.set_expiration(0, soon.clone());
            store.set_expiration(1, soon.clone());
            store.cookies[&2].expires.clone()
        };
        let mut request = HeaderMap::new();
        jar.apply(&url, &mut request);
        assert_eq!(request[header::COOKIE], "active=1; fixed=1");
        {
            let mut store = jar.0.lock().unwrap();
            assert_ne!(store.cookies[&0].expires, soon);
            assert_eq!(store.cookies[&1].expires, soon);
            assert_eq!(store.cookies[&2].expires, fixed);
            assert_eq!(store.deadlines.len(), 3);
            store.set_expiration(0, CookieExpiration::from(0_u64));
        }
        jar.apply(&url, &mut request);
        assert_eq!(request[header::COOKIE], "fixed=1");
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
