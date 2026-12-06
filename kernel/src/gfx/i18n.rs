use core::sync::atomic::{AtomicU8, Ordering};

use crate::fs;
use crate::serial_println;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Locale {
    ZhCn = 0,
    EnUs = 1,
}

static LOCALE: AtomicU8 = AtomicU8::new(Locale::ZhCn as u8);

impl Locale {
    #[inline]
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::EnUs,
            _ => Self::ZhCn,
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        let low = s.trim().to_ascii_lowercase();
        match low.as_str() {
            "zh" | "zh_cn" | "zh-cn" | "zh_cn.utf-8" | "cn" | "chinese" => Some(Self::ZhCn),
            "en" | "en_us" | "en-us" | "en_us.utf-8" | "us" | "english" => Some(Self::EnUs),
            _ => None,
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh_CN.UTF-8",
            Self::EnUs => "en_US.UTF-8",
        }
    }

    pub const fn short_tag(self) -> &'static str {
        match self {
            Self::ZhCn => "中",
            Self::EnUs => "EN",
        }
    }
}

/// Initializes the active UI locale from `/disk/lang.cfg` (defaults to `zh_CN.UTF-8`).
pub fn init() {
    let loc = if let Some(cfg) = fs::read_to_string("/disk/lang.cfg") {
        Locale::from_str(&cfg).unwrap_or(Locale::ZhCn)
    } else {
        Locale::ZhCn
    };
    LOCALE.store(loc as u8, Ordering::Release);
    serial_println!("[wmos] locale ok lang={}", loc.code());
}

#[inline]
pub fn current() -> Locale {
    Locale::from_u8(LOCALE.load(Ordering::Acquire))
}

#[inline]
pub fn is_zh() -> bool {
    current() == Locale::ZhCn
}

/// Sets the active locale and persists `/disk/lang.cfg` if the SATA disk is writable.
pub fn set(loc: Locale) {
    LOCALE.store(loc as u8, Ordering::Release);
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        let mut payload = alloc::string::String::from(loc.code());
        payload.push('\n');
        let _ = fs::write("/disk/lang.cfg", payload.as_bytes());
    }
    serial_println!("[wmos] locale set {}", loc.code());
}

/// Toggles between Simplified Chinese (`zh_CN.UTF-8`) and English (`en_US.UTF-8`).
pub fn toggle() -> Locale {
    let next = match current() {
        Locale::ZhCn => Locale::EnUs,
        Locale::EnUs => Locale::ZhCn,
    };
    set(next);
    next
}

/// Translates UI strings dynamically according to the active locale.
#[inline]
pub fn tr(en: &'static str, zh: &'static str) -> &'static str {
    if is_zh() {
        zh
    } else {
        en
    }
}
