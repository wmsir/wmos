//! WMOS v25.0.0 Pluggable Media Codec Plugin Manager (`codec`).
//!
//! Manages built-in core decoders (`h264-baseline`) and installable Ring-3 ELF64
//! codec plugins (`/disk/plugins/wmos_ffdec.elf` & `/disk/lib/codecs/*.elf`) with
//! ELF64 + SHA-256 verification and persistent `/disk/codecs.cfg` state.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::crypto::sha256;
use crate::fs;
use crate::net::{self, tcp, tls};
use crate::serial_println;

const CODECS_CFG_PATH: &str = "/disk/codecs.cfg";

#[derive(Clone, Copy)]
pub struct CodecSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub name_zh: &'static str,
    pub version: &'static str,
    pub builtin: bool,
    pub elf_paths: &'static [&'static str],
    pub summary: &'static str,
    pub summary_zh: &'static str,
    pub formats: &'static str,
}

pub const CODEC_CATALOG: [CodecSpec; 4] = [
    CodecSpec {
        id: "h264-baseline",
        name: "Core Media Pack",
        name_zh: "内置基础影音包",
        version: "25.0.0",
        builtin: true,
        elf_paths: &["disk/bin/h264dec.elf", "bin/h264dec.elf"],
        summary: "Built-in H.264 Baseline MP4, Native MP3 (minimp3+ID3), MJPEG AVI/MP4, Animated GIF, WAV & 4K Photos",
        summary_zh: "内置 H.264 Baseline MP4、原生 MP3(minimp3+ID3)、MJPEG、动态 GIF、WAV 与 7 格式 4K 照片",
        formats: "mp4(base),mov,avi,mp3,wav,gif,jpg,png,bmp,tga,ppm",
    },
    CodecSpec {
        id: "ffmpeg-universal",
        name: "FFmpeg Universal Codec Pack",
        name_zh: "FFmpeg 全能影音解码插件",
        version: "7.1-wmos",
        builtin: false,
        elf_paths: &[
            "disk/lib/codecs/wmos_ffdec.elf",
            "disk/plugins/wmos_ffdec.elf",
            "lib/codecs/wmos_ffdec.elf",
            "disk/bin/wmos_ffdec.elf",
        ],
        summary: "Universal H.264 Main/High, H.265/HEVC, VP8/VP9, MPEG-4, MKV/WebM/FLV/TS, AAC/MP3/Opus/FLAC & WebP/Prog-JPEG",
        summary_zh: "全能解码 H.264 High/HEVC/VP9/MPEG-4、MKV/WebM/FLV/TS、AAC/MP3/Opus/FLAC 及 WebP/渐进 JPEG",
        formats: "mp4,mkv,webm,mov,avi,flv,ts,mpg,ogv,3gp,m4v,mp3,m4a,aac,ogg,opus,flac,webp,jpg(prog)",
    },
    CodecSpec {
        id: "codec-audio-hd",
        name: "HD Audio Codec Pack",
        name_zh: "无损与压缩音频解码插件",
        version: "7.1-wmos",
        builtin: false,
        elf_paths: &[
            "disk/lib/codecs/wmos_ffdec.elf",
            "disk/plugins/wmos_ffdec.elf",
            "lib/codecs/wmos_ffdec.elf",
            "disk/bin/wmos_ffdec.elf",
        ],
        summary: "M4A, AAC, Opus, Vorbis (OGG), FLAC & AC-3 hardware Intel HDA 48kHz playback",
        summary_zh: "M4A / AAC / Opus / OGG / FLAC / AC-3 硬件声卡解码播放",
        formats: "m4a,aac,ogg,opus,flac,ac3",
    },
    CodecSpec {
        id: "codec-webp-pro",
        name: "WebP & Pro Photo Pack",
        name_zh: "WebP 与渐进式照片插件",
        version: "7.1-wmos",
        builtin: false,
        elf_paths: &[
            "disk/lib/codecs/wmos_ffdec.elf",
            "disk/plugins/wmos_ffdec.elf",
            "lib/codecs/wmos_ffdec.elf",
            "disk/bin/wmos_ffdec.elf",
        ],
        summary: "WebP, Progressive JPEG (SOF2), 16-bit PNG & TIFF photo decoding",
        summary_zh: "WebP、渐进式 JPEG (SOF2)、16-bit PNG 与 TIFF 高清照片解码",
        formats: "webp,jpg(SOF2),tif,tiff",
    },
];

#[derive(Clone)]
pub struct InstalledCodec {
    pub id: String,
    pub name: String,
    pub name_zh: String,
    pub version: String,
    pub builtin: bool,
    pub elf_path: String,
    pub sha256_prefix: String,
    pub size_bytes: usize,
}

struct CodecState {
    list: Vec<InstalledCodec>,
    elf_cache: Option<(String, Arc<Vec<u8>>)>,
}

struct CodecLock {
    locked: AtomicBool,
    inner: UnsafeCell<CodecState>,
}

unsafe impl Sync for CodecLock {}

static CODECS: CodecLock = CodecLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(CodecState {
        list: Vec::new(),
        elf_cache: None,
    }),
};

struct IrqGuard<'a> {
    lock: &'a CodecLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a CodecLock) -> Self {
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

    fn state_mut(&mut self) -> &mut CodecState {
        unsafe { &mut *self.lock.inner.get() }
    }

    fn list_mut(&mut self) -> &mut Vec<InstalledCodec> {
        &mut self.state_mut().list
    }
}

impl Drop for IrqGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

pub fn catalog() -> &'static [CodecSpec] {
    &CODEC_CATALOG
}

pub fn installed() -> Vec<InstalledCodec> {
    let mut g = IrqGuard::acquire(&CODECS);
    g.list_mut().clone()
}

pub fn find_spec(query: &str) -> Option<&'static CodecSpec> {
    let low = query.trim().to_ascii_lowercase();
    match low.as_str() {
        "h264-baseline" | "core" | "baseline" | "h264" => {
            return CODEC_CATALOG.iter().find(|s| s.id == "h264-baseline");
        }
        "ffmpeg-universal"
        | "ffmpeg"
        | "universal"
        | "all"
        | "video"
        | "hevc"
        | "h265"
        | "h264-high"
        | "vp9"
        | "vp8"
        | "mkv"
        | "webm"
        | "flv"
        | "wmos-codec-ffmpeg"
        | "codec-ffmpeg" => {
            return CODEC_CATALOG.iter().find(|s| s.id == "ffmpeg-universal");
        }
        "codec-audio-hd" | "audio" | "audio-hd" | "aac" | "mp3" | "opus" | "flac" | "ogg" => {
            return CODEC_CATALOG.iter().find(|s| s.id == "codec-audio-hd");
        }
        "codec-webp-pro" | "webp" | "photo" | "prog-jpeg" | "sof2" => {
            return CODEC_CATALOG.iter().find(|s| s.id == "codec-webp-pro");
        }
        _ => CODEC_CATALOG.iter().find(|s| s.id.eq_ignore_ascii_case(&low)),
    }
}

pub fn is_installed(id: &str) -> bool {
    let canonical = find_spec(id).map(|s| s.id).unwrap_or(id);
    let mut g = IrqGuard::acquire(&CODECS);
    g.list_mut()
        .iter()
        .any(|c| c.id.eq_ignore_ascii_case(id) || c.id.eq_ignore_ascii_case(canonical))
}

pub fn has_universal_video() -> bool {
    let mut g = IrqGuard::acquire(&CODECS);
    g.list_mut()
        .iter()
        .any(|c| c.id == "ffmpeg-universal" || (!c.builtin && c.id != "codec-audio-hd" && c.id != "codec-webp-pro"))
}

pub fn has_audio_pack() -> bool {
    is_installed("ffmpeg-universal") || is_installed("codec-audio-hd")
}

pub fn has_photo_pack() -> bool {
    is_installed("ffmpeg-universal") || is_installed("codec-webp-pro")
}

fn validate_elf64_x86_64(bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.len() < 64 {
        return Err("Codec plugin ELF truncated");
    }
    if &bytes[0..4] != b"\x7FELF" || bytes[4] != 2 || bytes[5] != 1 {
        return Err("Invalid codec plugin (expected ELF64 LSB)");
    }
    let e_type = u16::from_le_bytes([bytes[16], bytes[17]]);
    let e_machine = u16::from_le_bytes([bytes[18], bytes[19]]);
    if e_type != 2 || e_machine != 62 {
        return Err("Invalid codec plugin (expected static x86_64 ET_EXEC)");
    }
    Ok(())
}

fn locate_spec_elf(spec: &CodecSpec) -> Option<(String, Vec<u8>)> {
    for &p in spec.elf_paths {
        if let Some(bytes) = fs::read(p) {
            if validate_elf64_x86_64(&bytes).is_ok() {
                return Some((String::from(p), bytes));
            }
        }
    }
    None
}

fn cache_universal_elf(path: &str, bytes: Vec<u8>) -> Arc<Vec<u8>> {
    let arc = Arc::new(bytes);
    let mut g = IrqGuard::acquire(&CODECS);
    g.state_mut().elf_cache = Some((String::from(path), Arc::clone(&arc)));
    arc
}

/// Returns the active universal FFmpeg codec plugin ELF bytes (zero-copy `Arc` RAM cache after first load).
pub fn universal_elf_bytes() -> Option<(String, Arc<Vec<u8>>)> {
    let elf_paths: Vec<String> = {
        let mut g = IrqGuard::acquire(&CODECS);
        let st = g.state_mut();
        let paths: Vec<String> = st
            .list
            .iter()
            .filter(|c| !c.builtin)
            .map(|c| c.elf_path.clone())
            .collect();
        if let Some((ref cached_path, ref cached_arc)) = st.elf_cache {
            if paths.iter().any(|p| p.eq_ignore_ascii_case(cached_path)) {
                return Some((cached_path.clone(), Arc::clone(cached_arc)));
            }
        }
        paths
    };
    for p in elf_paths {
        if let Some(bytes) = fs::read(&p) {
            if validate_elf64_x86_64(&bytes).is_ok() {
                let arc = cache_universal_elf(&p, bytes);
                return Some((p, arc));
            }
        }
    }
    None
}

/// Returns `true` if the universal FFmpeg plugin binary exists in storage metadata (zero disk I/O).
pub fn universal_plugin_available_in_repo() -> bool {
    let Some(spec) = find_spec("ffmpeg-universal") else {
        return false;
    };
    let disk_files = fs::list_disk();
    let ram_files = fs::list();
    for &p in spec.elf_paths {
        if disk_files.iter().any(|f| f.name.eq_ignore_ascii_case(p))
            || ram_files.iter().any(|f| f.name.eq_ignore_ascii_case(p))
        {
            return true;
        }
    }
    false
}

fn save_cfg() {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let lines: Vec<String> = {
        let mut g = IrqGuard::acquire(&CODECS);
        g.list_mut()
            .iter()
            .filter(|c| !c.builtin)
            .map(|c| format!("{}|{}", c.id, c.elf_path))
            .collect()
    };
    let mut payload = lines.join("\n");
    if !payload.is_empty() {
        payload.push('\n');
    }
    let _ = fs::write(CODECS_CFG_PATH, payload.as_bytes());
}

fn make_entry_for_spec(spec: &CodecSpec, elf_path: String, bytes: &[u8]) -> InstalledCodec {
    let hex = sha256::hex(bytes);
    let prefix = String::from(&hex[..16.min(hex.len())]);
    InstalledCodec {
        id: String::from(spec.id),
        name: String::from(spec.name),
        name_zh: String::from(spec.name_zh),
        version: String::from(spec.version),
        builtin: spec.builtin,
        elf_path,
        sha256_prefix: prefix,
        size_bytes: bytes.len(),
    }
}

/// Initializes the codec plugin registry and restores persisted plugins from `/disk/codecs.cfg`.
pub fn init() {
    {
        let mut g = IrqGuard::acquire(&CODECS);
        let st = g.state_mut();
        st.list.clear();
        st.elf_cache = None;
    }

    // 1. Always register built-in core media pack
    if let Some(core_spec) = find_spec("h264-baseline") {
        let (path, sz, sha) = match locate_spec_elf(core_spec) {
            Some((p, b)) => {
                let h = sha256::hex(&b);
                (p, b.len(), String::from(&h[..16.min(h.len())]))
            }
            None => (String::from("builtin://kernel"), 0, String::from("builtin")),
        };
        let mut g = IrqGuard::acquire(&CODECS);
        g.list_mut().push(InstalledCodec {
            id: String::from(core_spec.id),
            name: String::from(core_spec.name),
            name_zh: String::from(core_spec.name_zh),
            version: String::from(core_spec.version),
            builtin: true,
            elf_path: path,
            sha256_prefix: sha,
            size_bytes: sz,
        });
    }

    // 2. Restore user-installed plugins from /disk/codecs.cfg
    if let Some(cfg) = fs::read_to_string(CODECS_CFG_PATH) {
        for raw in cfg.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (id_s, path_opt) = match line.split_once('|') {
                Some((a, b)) => (a.trim(), Some(b.trim())),
                None => (line, None),
            };
            if is_installed(id_s) {
                continue;
            }
            if let Some(spec) = find_spec(id_s) {
                if let Some((elf_path, bytes)) = locate_spec_elf(spec) {
                    let entry = make_entry_for_spec(spec, elf_path, &bytes);
                    let arc = Arc::new(bytes);
                    let mut g = IrqGuard::acquire(&CODECS);
                    let st = g.state_mut();
                    if !spec.builtin && st.elf_cache.is_none() {
                        st.elf_cache = Some((entry.elf_path.clone(), arc));
                    }
                    st.list.push(entry);
                }
            } else if let Some(p) = path_opt {
                let norm = p.trim_start_matches('/');
                if let Some(bytes) = fs::read(norm) {
                    if validate_elf64_x86_64(&bytes).is_ok() {
                        let hex = sha256::hex(&bytes);
                        let entry = InstalledCodec {
                            id: String::from(id_s),
                            name: format!("Custom Codec ({})", id_s),
                            name_zh: format!("自定义解码插件 ({})", id_s),
                            version: String::from("custom"),
                            builtin: false,
                            elf_path: String::from(norm),
                            sha256_prefix: String::from(&hex[..16.min(hex.len())]),
                            size_bytes: bytes.len(),
                        };
                        let arc = Arc::new(bytes);
                        let mut g = IrqGuard::acquire(&CODECS);
                        let st = g.state_mut();
                        if st.elf_cache.is_none() {
                            st.elf_cache = Some((entry.elf_path.clone(), arc));
                        }
                        st.list.push(entry);
                    }
                }
            }
        }
    }

    let count = installed().len();
    serial_println!(
        "[wmos] codec ok catalog={} installed={}",
        CODEC_CATALOG.len(),
        count
    );
}

/// Installs and activates a catalog codec plugin pack (persisted in `/disk/codecs.cfg`).
pub fn install(id_or_alias: &str) -> Result<InstalledCodec, &'static str> {
    let spec = find_spec(id_or_alias).ok_or("Unknown codec plugin id (try: codec list)")?;
    if is_installed(spec.id) {
        let mut g = IrqGuard::acquire(&CODECS);
        if let Some(existing) = g.list_mut().iter().find(|c| c.id == spec.id) {
            return Ok(existing.clone());
        }
    }

    let (elf_path, bytes) = locate_spec_elf(spec)
        .ok_or("Plugin ELF binary not found on /disk/plugins/wmos_ffdec.elf")?;
    let entry = make_entry_for_spec(spec, elf_path, &bytes);

    let manifest = format!(
        "id={}\nname={}\nversion={}\nelf=/{}\nsha256={}\nsize={}\nformats={}\n",
        entry.id, entry.name, entry.version, entry.elf_path, entry.sha256_prefix, entry.size_bytes, spec.formats
    );
    let _ = fs::mkdir("lib/codecs");
    let _ = fs::write(
        &format!("lib/codecs/{}.manifest", entry.id),
        manifest.as_bytes(),
    );

    {
        let arc = Arc::new(bytes);
        let mut g = IrqGuard::acquire(&CODECS);
        let st = g.state_mut();
        if !spec.builtin {
            st.elf_cache = Some((entry.elf_path.clone(), arc));
        }
        st.list.push(entry.clone());
    }
    save_cfg();
    serial_println!(
        "[wmos] codec install {} ok sha256={} bytes={}",
        entry.id,
        entry.sha256_prefix,
        entry.size_bytes
    );
    Ok(entry)
}

/// Installs an external Ring-3 x86_64 ELF64 codec plugin binary from local storage.
pub fn install_from_file(path: &str, custom_id: &str) -> Result<InstalledCodec, &'static str> {
    let norm = path.trim().trim_start_matches('/');
    let bytes = fs::read(norm).ok_or("Codec plugin file not found")?;
    validate_elf64_x86_64(&bytes)?;

    let clean_id = custom_id.trim();
    if clean_id.is_empty() || clean_id.contains('/') || clean_id.contains('|') {
        return Err("Invalid codec plugin id");
    }

    let hex = sha256::hex(&bytes);
    let entry = InstalledCodec {
        id: String::from(clean_id),
        name: format!("External Codec ({})", clean_id),
        name_zh: format!("外部解码插件 ({})", clean_id),
        version: String::from("external"),
        builtin: false,
        elf_path: String::from(norm),
        sha256_prefix: String::from(&hex[..16.min(hex.len())]),
        size_bytes: bytes.len(),
    };
    {
        let arc = Arc::new(bytes);
        let mut g = IrqGuard::acquire(&CODECS);
        let st = g.state_mut();
        st.list.retain(|c| c.id != clean_id);
        st.elf_cache = Some((entry.elf_path.clone(), arc));
        st.list.push(entry.clone());
    }
    save_cfg();
    serial_println!(
        "[wmos] codec install {} ok file={} sha256={}",
        entry.id,
        norm,
        entry.sha256_prefix
    );
    Ok(entry)
}

/// Downloads and installs a Ring-3 ELF64 codec plugin over HTTP or HTTPS.
pub fn pull_from_url(url: &str, id: &str) -> Result<InstalledCodec, &'static str> {
    let clean_id = id.trim();
    if clean_id.is_empty() || clean_id.contains('/') || clean_id.contains('|') {
        return Err("Invalid codec plugin id");
    }
    let bytes = if let Some(rest) = url.strip_prefix("https://") {
        let (host_port, req_path) = match rest.find('/') {
            Some(pos) => (&rest[..pos], &rest[pos..]),
            None => (rest, "/"),
        };
        let (host, port) = match host_port.rsplit_once(':') {
            Some((h, ps)) => (h, ps.parse::<u16>().unwrap_or(443)),
            None => (host_port, 443),
        };
        let resp = tls::https_get_with_meta(host, port, req_path)?;
        if resp.status != 200 {
            return Err("HTTPS codec download returned non-200 status");
        }
        resp.body
    } else if let Some(rest) = url.strip_prefix("http://") {
        let (host_port, req_path) = match rest.find('/') {
            Some(pos) => (&rest[..pos], &rest[pos..]),
            None => (rest, "/"),
        };
        let (host, port) = match host_port.rsplit_once(':') {
            Some((h, ps)) => (h, ps.parse::<u16>().unwrap_or(80)),
            None => (host_port, 80),
        };
        let (_canon, ip, _dns) = net::resolve_host(host)?;
        tcp::http_get_body_host(ip, port, host, req_path)?
    } else {
        return Err("URL must start with http:// or https://");
    };

    validate_elf64_x86_64(&bytes)?;
    let _ = fs::mkdir("lib/codecs");
    let dst = format!("lib/codecs/{}.elf", clean_id);
    fs::write(&dst, &bytes)?;
    install_from_file(&dst, clean_id)
}

/// Removes an installed codec plugin (built-in `h264-baseline` cannot be removed).
pub fn remove(id_or_alias: &str) -> Result<String, &'static str> {
    let canonical = find_spec(id_or_alias)
        .map(|s| s.id)
        .unwrap_or(id_or_alias.trim());
    if canonical == "h264-baseline" {
        return Err("Built-in core media pack cannot be removed");
    }
    let removed = {
        let mut g = IrqGuard::acquire(&CODECS);
        let st = g.state_mut();
        let before = st.list.len();
        st.list.retain(|c| !c.id.eq_ignore_ascii_case(canonical));
        let did_remove = before != st.list.len();
        if did_remove {
            st.elf_cache = None;
        }
        did_remove
    };
    if !removed {
        return Err("Codec plugin is not installed");
    }
    save_cfg();
    serial_println!("[wmos] codec remove {} ok", canonical);
    Ok(String::from(canonical))
}
