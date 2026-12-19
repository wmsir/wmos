//! Persistent HTTP/HTTPS Cookie Jar (`/disk/cookies.cfg`) supporting `Set-Cookie` and `Cookie` headers.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::fs;
use crate::serial_println;

const COOKIES_DISK_PATH: &str = "disk/cookies.cfg";
const MAX_COOKIES: usize = 64;

#[derive(Clone)]
pub struct CookieEntry {
    pub host: String,
    pub name: String,
    pub value: String,
}

struct CookieLock {
    locked: AtomicBool,
    items: UnsafeCell<Option<Vec<CookieEntry>>>,
}

unsafe impl Sync for CookieLock {}

static JAR: CookieLock = CookieLock {
    locked: AtomicBool::new(false),
    items: UnsafeCell::new(None),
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

    fn items_mut(&mut self) -> &mut Vec<CookieEntry> {
        let slot = unsafe { &mut *self.lock.items.get() };
        slot.get_or_insert_with(Vec::new)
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
    let bare = host.trim().split(':').next().unwrap_or(host);
    bare.to_ascii_lowercase()
}

fn save_to_disk(items: &[CookieEntry]) {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let mut out = String::from("# WMOS Browser Cookie Jar (host|name|value)\n");
    for c in items {
        out.push_str(&format!("{}|{}|{}\n", c.host, c.name, c.value));
    }
    let _ = fs::write(COOKIES_DISK_PATH, out.as_bytes());
}

/// Loads persisted cookies from `/disk/cookies.cfg`.
pub fn load_from_disk() {
    let Some(txt) = fs::read_to_string(COOKIES_DISK_PATH) else {
        return;
    };
    let mut g = Guard::acquire(&JAR);
    let list = g.items_mut();
    list.clear();
    for line in txt.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let mut parts = t.splitn(3, '|');
        let (Some(h), Some(n), Some(v)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if !h.is_empty() && !n.is_empty() && list.len() < MAX_COOKIES {
            list.push(CookieEntry {
                host: normalize_host(h),
                name: String::from(n.trim()),
                value: String::from(v.trim()),
            });
        }
    }
}

/// Parses all `Set-Cookie:` lines from HTTP response headers and stores them for `host`.
pub fn store_from_headers(host: &str, headers: &str) -> usize {
    let h = normalize_host(host);
    if h.is_empty() {
        return 0;
    }
    let mut added = 0usize;
    let mut snapshot: Option<Vec<CookieEntry>> = None;

    for line in headers.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if !k.trim().eq_ignore_ascii_case("set-cookie") {
            continue;
        }
        let pair = v.trim().split(';').next().unwrap_or("").trim();
        let Some((name, val)) = pair.split_once('=') else {
            continue;
        };
        let cname = name.trim();
        let cval = val.trim();
        if cname.is_empty() || cname.contains('|') || cval.contains('|') {
            continue;
        }
        {
            let mut g = Guard::acquire(&JAR);
            let list = g.items_mut();
            if let Some(ex) = list
                .iter_mut()
                .find(|c| c.host == h && c.name == cname)
            {
                ex.value = String::from(cval);
            } else {
                if list.len() >= MAX_COOKIES {
                    list.remove(0);
                }
                list.push(CookieEntry {
                    host: h.clone(),
                    name: String::from(cname),
                    value: String::from(cval),
                });
            }
            snapshot = Some(list.clone());
        }
        serial_println!("[wmos] cookie set host={} name={}", h, cname);
        added += 1;
    }

    if let Some(snap) = snapshot {
        save_to_disk(&snap);
    }
    added
}

/// Builds the `Cookie` request header value (e.g. `session=abc; theme=dark`) for `host`.
pub fn header_for_host(host: &str) -> Option<String> {
    let h = normalize_host(host);
    let mut g = Guard::acquire(&JAR);
    let list = g.items_mut();
    let mut out = String::new();
    for c in list.iter() {
        let domain_match = h == c.host || (h.ends_with(&c.host) && h.as_bytes().get(h.len().saturating_sub(c.host.len() + 1)) == Some(&b'.'));
        if domain_match {
            if !out.is_empty() {
                out.push_str("; ");
            }
            out.push_str(&c.name);
            out.push('=');
            out.push_str(&c.value);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Returns all currently stored cookies.
pub fn list() -> Vec<CookieEntry> {
    let mut g = Guard::acquire(&JAR);
    g.items_mut().clone()
}

/// Clears all stored cookies.
pub fn clear() {
    let snapshot = {
        let mut g = Guard::acquire(&JAR);
        let list = g.items_mut();
        list.clear();
        list.clone()
    };
    save_to_disk(&snapshot);
    serial_println!("[wmos] cookie clear ok");
}
