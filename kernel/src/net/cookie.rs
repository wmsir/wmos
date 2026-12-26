//! Persistent RFC 6265 HTTP/HTTPS Cookie Jar (`/disk/cookies.cfg`) supporting
//! `Domain`, `Path`, `Secure`, `HttpOnly`, `Max-Age`, and `SameSite` attributes.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{cpu, pit};
use crate::fs;
use crate::serial_println;

const COOKIES_DISK_PATH: &str = "disk/cookies.cfg";
const MAX_COOKIES: usize = 64;

/// RFC 6265bis `SameSite` cookie attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

impl SameSite {
    fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "Strict",
            Self::Lax => "Lax",
            Self::None => "None",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        let low = raw.trim().to_ascii_lowercase();
        match low.as_str() {
            "strict" => Some(Self::Strict),
            "lax" => Some(Self::Lax),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// A single RFC 6265 cookie record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookieEntry {
    pub host: String,
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub name: String,
    pub value: String,
    pub secure: bool,
    pub http_only: bool,
    pub max_age_secs: Option<i64>,
    pub expires_tick: Option<u64>,
    pub same_site: SameSite,
}

/// Standalone RFC 6265 cookie jar suitable for both the global browser jar and isolated self-tests.
#[derive(Clone, Debug, Default)]
pub struct CookieJar {
    items: Vec<CookieEntry>,
}

impl CookieJar {
    /// Creates an empty cookie jar.
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self { items: Vec::new() }
    }

    /// Returns the number of cookies currently stored.
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Returns `true` when no cookies are stored.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Clears all cookies from this jar.
    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// Returns a cloned snapshot of all stored cookies.
    pub fn list(&self) -> Vec<CookieEntry> {
        self.items.clone()
    }

    /// Serializes cookies using the extended v2 format (`v2|domain|host_only|path|name|value|flags|max_age|same_site`).
    pub fn serialize(&self) -> String {
        let mut out = String::from("# WMOS Browser Cookie Jar v2 (RFC 6265)\n");
        for c in &self.items {
            let mut flags = String::new();
            if c.secure {
                flags.push('S');
            }
            if c.http_only {
                flags.push('H');
            }
            let max_age_str = match c.max_age_secs {
                Some(v) => format!("{}", v),
                None => String::new(),
            };
            out.push_str(&format!(
                "v2|{}|{}|{}|{}|{}|{}|{}|{}\n",
                c.domain,
                if c.host_only { '1' } else { '0' },
                c.path,
                c.name,
                c.value,
                flags,
                max_age_str,
                c.same_site.as_str()
            ));
        }
        out
    }

    /// Loads cookies from serialized text, supporting both legacy 3-field (`host|name|value`)
    /// and extended v2 9-field RFC 6265 lines.
    pub fn load_from_str(&mut self, txt: &str) {
        self.items.clear();
        for line in txt.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            if self.items.len() >= MAX_COOKIES {
                break;
            }
            if let Some(rest) = t.strip_prefix("v2|") {
                let mut parts = rest.splitn(8, '|');
                let (
                    Some(dom),
                    Some(host_only_s),
                    Some(path_s),
                    Some(name_s),
                    Some(val_s),
                    Some(flags_s),
                    Some(max_age_s),
                    Some(ss_s),
                ) = (
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                )
                else {
                    continue;
                };
                let norm_dom = normalize_domain(dom);
                let cname = name_s.trim();
                if norm_dom.is_empty() || cname.is_empty() {
                    continue;
                }
                let path = if path_s.trim().starts_with('/') {
                    String::from(path_s.trim())
                } else {
                    String::from("/")
                };
                let max_age_secs = if max_age_s.trim().is_empty() {
                    None
                } else {
                    max_age_s.trim().parse::<i64>().ok()
                };
                if let Some(secs) = max_age_secs {
                    if secs <= 0 {
                        continue;
                    }
                }
                let same_site = SameSite::parse(ss_s).unwrap_or(SameSite::Lax);
                self.items.push(CookieEntry {
                    host: norm_dom.clone(),
                    domain: norm_dom,
                    host_only: host_only_s.trim() != "0",
                    path,
                    name: String::from(cname),
                    value: String::from(val_s.trim()),
                    secure: flags_s.contains('S'),
                    http_only: flags_s.contains('H'),
                    max_age_secs,
                    expires_tick: None,
                    same_site,
                });
            } else {
                let mut parts = t.splitn(3, '|');
                let (Some(h), Some(n), Some(v)) = (parts.next(), parts.next(), parts.next()) else {
                    continue;
                };
                let norm = normalize_host(h);
                let cname = n.trim();
                if !norm.is_empty() && !cname.is_empty() {
                    self.items.push(CookieEntry {
                        host: norm.clone(),
                        domain: norm,
                        host_only: true,
                        path: String::from("/"),
                        name: String::from(cname),
                        value: String::from(v.trim()),
                        secure: false,
                        http_only: false,
                        max_age_secs: None,
                        expires_tick: None,
                        same_site: SameSite::Lax,
                    });
                }
            }
        }
    }

    /// Removes all cookies whose monotonic expiry tick has been reached.
    pub fn prune_expired(&mut self, now_tick: u64) {
        self.items.retain(|c| match c.expires_tick {
            Some(exp) => now_tick < exp,
            None => true,
        });
    }

    /// Parses all `Set-Cookie:` lines from `headers` for origin `(host, path)` under RFC 6265 rules.
    /// Returns `(stored_or_deleted_count, touched_names)`.
    pub fn store_from_headers_for_url(
        &mut self,
        host: &str,
        req_path: &str,
        headers: &str,
        now_tick: u64,
        ticks_per_sec: u64,
    ) -> (usize, Vec<String>) {
        let origin_host = normalize_host(host);
        if origin_host.is_empty() {
            return (0, Vec::new());
        }
        let mut changed = 0usize;
        let mut names = Vec::new();

        for line in headers.lines() {
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            if !k.trim().eq_ignore_ascii_case("set-cookie") {
                continue;
            }
            let Some((entry, is_delete)) =
                parse_set_cookie_value(&origin_host, req_path, v.trim(), now_tick, ticks_per_sec)
            else {
                continue;
            };
            let cname = entry.name.clone();
            if is_delete {
                self.items.retain(|c| {
                    !(c.name == entry.name && c.domain == entry.domain && c.path == entry.path)
                });
            } else if let Some(ex) = self.items.iter_mut().find(|c| {
                c.name == entry.name && c.domain == entry.domain && c.path == entry.path
            }) {
                *ex = entry;
            } else {
                if self.items.len() >= MAX_COOKIES {
                    self.items.remove(0);
                }
                self.items.push(entry);
            }
            names.push(cname);
            changed += 1;
        }
        (changed, names)
    }

    /// Builds an RFC 6265 `Cookie` request header for `(host, req_path)`.
    /// Longest matching `Path` entries are emitted first per RFC 6265 section 5.4.
    pub fn header_for_url(
        &mut self,
        host: &str,
        req_path: &str,
        is_https: bool,
        is_cross_site: bool,
        include_http_only: bool,
        now_tick: u64,
    ) -> Option<String> {
        let norm_host = normalize_host(host);
        if norm_host.is_empty() {
            return None;
        }
        self.prune_expired(now_tick);

        let bare_path = strip_query_and_fragment(req_path);
        let mut matches: Vec<&CookieEntry> = self
            .items
            .iter()
            .filter(|c| {
                if c.secure && !is_https {
                    return false;
                }
                if c.http_only && !include_http_only {
                    return false;
                }
                if is_cross_site && c.same_site == SameSite::Strict {
                    return false;
                }
                if is_cross_site && c.same_site == SameSite::None && !is_https {
                    return false;
                }
                domain_matches(&norm_host, &c.domain, c.host_only)
                    && path_matches(bare_path, &c.path)
            })
            .collect();

        if matches.is_empty() {
            return None;
        }

        // RFC 6265 section 5.4: longer paths come first.
        matches.sort_by(|a, b| b.path.len().cmp(&a.path.len()));

        let mut out = String::new();
        for c in matches {
            if !out.is_empty() {
                out.push_str("; ");
            }
            out.push_str(&c.name);
            out.push('=');
            out.push_str(&c.value);
        }
        Some(out)
    }
}

struct CookieLock {
    locked: AtomicBool,
    jar: UnsafeCell<CookieJar>,
}

unsafe impl Sync for CookieLock {}

static JAR: CookieLock = CookieLock {
    locked: AtomicBool::new(false),
    jar: UnsafeCell::new(CookieJar::new()),
};

struct Guard<'a> {
    lock: &'a CookieLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a CookieLock) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    fn jar_mut(&mut self) -> &mut CookieJar {
        unsafe { &mut *self.lock.jar.get() }
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

fn normalize_host(host: &str) -> String {
    let trimmed = host.trim();
    let bare = trimmed.split(':').next().unwrap_or(trimmed);
    bare.trim_end_matches('.').to_ascii_lowercase()
}

fn normalize_domain(domain: &str) -> String {
    let d = normalize_host(domain);
    d.trim_start_matches('.').to_ascii_lowercase()
}

fn strip_query_and_fragment(path: &str) -> &str {
    let p = path.split('#').next().unwrap_or(path);
    let p = p.split('?').next().unwrap_or(p);
    if p.is_empty() { "/" } else { p }
}

/// Computes the RFC 6265 section 5.1.4 default-path for a request URI path.
pub fn default_path(req_path: &str) -> String {
    let uri_path = strip_query_and_fragment(req_path);
    if !uri_path.starts_with('/') {
        return String::from("/");
    }
    let Some(last_slash) = uri_path.rfind('/') else {
        return String::from("/");
    };
    if last_slash == 0 {
        return String::from("/");
    }
    String::from(&uri_path[..last_slash])
}

/// Checks RFC 6265 section 5.1.3 domain-matching.
pub fn domain_matches(req_host: &str, cookie_domain: &str, host_only: bool) -> bool {
    let h = normalize_host(req_host);
    let d = normalize_domain(cookie_domain);
    if h.is_empty() || d.is_empty() {
        return false;
    }
    if host_only {
        return h == d;
    }
    if h == d {
        return true;
    }
    // Suffix match must fall on a dot boundary and not match bare IPv4 literals.
    if is_ipv4_literal(&h) {
        return false;
    }
    h.len() > d.len()
        && h.ends_with(&d)
        && h.as_bytes().get(h.len() - d.len() - 1) == Some(&b'.')
}

/// Checks RFC 6265 section 5.1.4 path-matching.
pub fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    let rp = strip_query_and_fragment(req_path);
    let cp = if cookie_path.is_empty() {
        "/"
    } else {
        cookie_path
    };
    if rp == cp {
        return true;
    }
    if let Some(rest) = rp.strip_prefix(cp) {
        if cp.ends_with('/') {
            return true;
        }
        return rest.starts_with('/');
    }
    false
}

fn is_ipv4_literal(s: &str) -> bool {
    let mut parts = 0usize;
    for seg in s.split('.') {
        if seg.is_empty() || seg.len() > 3 || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if seg.parse::<u16>().map_or(true, |v| v > 255) {
            return false;
        }
        parts += 1;
    }
    parts == 4
}

fn parse_set_cookie_value(
    origin_host: &str,
    req_path: &str,
    raw: &str,
    now_tick: u64,
    ticks_per_sec: u64,
) -> Option<(CookieEntry, bool)> {
    let mut segs = raw.split(';');
    let pair = segs.next()?.trim();
    let (name, val) = pair.split_once('=')?;
    let cname = name.trim();
    let cval = val.trim();
    if cname.is_empty() || cname.contains('|') || cval.contains('|') {
        return None;
    }

    let mut domain = String::from(origin_host);
    let mut host_only = true;
    let mut path = default_path(req_path);
    let mut secure = false;
    let mut http_only = false;
    let mut max_age_secs: Option<i64> = None;
    let mut expires_tick: Option<u64> = None;
    let mut same_site = SameSite::Lax;
    let mut is_delete = false;

    for attr in segs {
        let a = attr.trim();
        if a.is_empty() {
            continue;
        }
        if let Some((ak, av)) = a.split_once('=') {
            let key = ak.trim().to_ascii_lowercase();
            let v = av.trim();
            match key.as_str() {
                "domain" => {
                    let norm_d = normalize_domain(v);
                    if norm_d.is_empty() || norm_d.contains('|') {
                        continue;
                    }
                    // RFC 6265 section 5.3 step 6: origin host must domain-match the attribute value.
                    if !domain_matches(origin_host, &norm_d, false) {
                        return None;
                    }
                    domain = norm_d;
                    host_only = false;
                }
                "path" => {
                    if v.starts_with('/') && !v.contains('|') {
                        path = String::from(v);
                    } else {
                        path = default_path(req_path);
                    }
                }
                "max-age" => {
                    if let Ok(secs) = v.parse::<i64>() {
                        max_age_secs = Some(secs);
                        if secs <= 0 {
                            is_delete = true;
                            expires_tick = Some(now_tick);
                        } else if ticks_per_sec > 0 {
                            let delta = (secs as u64).saturating_mul(ticks_per_sec);
                            expires_tick = Some(now_tick.saturating_add(delta));
                        }
                    }
                }
                "samesite" => {
                    if let Some(ss) = SameSite::parse(v) {
                        same_site = ss;
                    }
                }
                _ => {}
            }
        } else {
            let flag = a.to_ascii_lowercase();
            match flag.as_str() {
                "secure" => secure = true,
                "httponly" => http_only = true,
                _ => {}
            }
        }
    }

    let entry = CookieEntry {
        host: domain.clone(),
        domain,
        host_only,
        path,
        name: String::from(cname),
        value: String::from(cval),
        secure,
        http_only,
        max_age_secs,
        expires_tick,
        same_site,
    };
    Some((entry, is_delete))
}

fn save_to_disk(jar: &CookieJar) {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let out = jar.serialize();
    let _ = fs::write(COOKIES_DISK_PATH, out.as_bytes());
}

/// Loads persisted cookies from `/disk/cookies.cfg` (legacy 3-field and RFC 6265 v2 formats).
pub fn load_from_disk() {
    let Some(txt) = fs::read_to_string(COOKIES_DISK_PATH) else {
        return;
    };
    let mut g = Guard::acquire(&JAR);
    g.jar_mut().load_from_str(&txt);
}

/// Parses all `Set-Cookie:` lines from HTTP response headers and stores them for `host` (`/`).
pub fn store_from_headers(host: &str, headers: &str) -> usize {
    store_from_headers_for_url(host, "/", headers)
}

/// Parses all `Set-Cookie:` lines from HTTP/HTTPS response headers for `(host, path)` with RFC 6265 rules.
pub fn store_from_headers_for_url(host: &str, path: &str, headers: &str) -> usize {
    let h = normalize_host(host);
    if h.is_empty() {
        return 0;
    }
    let now = pit::ticks();
    let (added, names, snap) = {
        let mut g = Guard::acquire(&JAR);
        let (cnt, touched) =
            g.jar_mut()
                .store_from_headers_for_url(&h, path, headers, now, pit::HZ);
        let snap = if cnt > 0 {
            Some(g.jar_mut().clone())
        } else {
            None
        };
        (cnt, touched, snap)
    };
    for cname in names {
        serial_println!("[wmos] cookie set host={} name={}", h, cname);
    }
    if let Some(s) = snap {
        save_to_disk(&s);
    }
    added
}

/// Builds the `Cookie` request header value (e.g. `session=abc; theme=dark`) for `host`.
/// Kept permissive for existing `tcp.rs` / `tls.rs` callers that pass only `host`.
pub fn header_for_host(host: &str) -> Option<String> {
    header_for_url(host, "/", true, false, true)
}

/// Builds the RFC 6265 `Cookie` request header enforcing `Domain`, `Path`, `Secure`, `HttpOnly`,
/// `Max-Age`, and `SameSite`.
pub fn header_for_url(
    host: &str,
    path: &str,
    is_https: bool,
    is_cross_site: bool,
    include_http_only: bool,
) -> Option<String> {
    let now = pit::ticks();
    let mut g = Guard::acquire(&JAR);
    g.jar_mut()
        .header_for_url(host, path, is_https, is_cross_site, include_http_only, now)
}

/// Returns all currently stored cookies.
pub fn list() -> Vec<CookieEntry> {
    let mut g = Guard::acquire(&JAR);
    g.jar_mut().list()
}

/// Clears all stored cookies.
pub fn clear() {
    let snap = {
        let mut g = Guard::acquire(&JAR);
        g.jar_mut().clear();
        g.jar_mut().clone()
    };
    save_to_disk(&snap);
    serial_println!("[wmos] cookie clear ok");
}
