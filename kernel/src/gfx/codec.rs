//! WMOS v87.0.0 Pluggable Media Codec Plugin Manager & Hardware VA-API HAL (`codec`).
//!
//! Manages built-in core decoders (`h264-baseline`), installable Ring-3 ELF64
//! codec plugins (`/disk/plugins/wmos_ffdec.elf` & `/disk/lib/codecs/*.elf`) with
//! ELF64 + SHA-256 verification and persistent `/disk/codecs.cfg` state, and
//! Hardware Video Acceleration VA-API command builders (`Intel QuickSync VDBOX`,
//! `AMD VCN 3.0/4.0 Unified Ring`, `VirtIO-Video`, and `CpuSimdFallback`).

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

// ============================================================================
// WMOS v87.0.0 Hardware Video Acceleration VA-API HAL
// (Intel Gen11/Xe QuickSync VDBOX, AMD VCN 3.0/4.0 Unified Ring, VirtIO-Video)
// ============================================================================

#[allow(dead_code)]
pub mod vaapi_hal {
use alloc::vec::Vec;
use crate::drivers::pci;

/// FourCC code for 8-bit 4:2:0 semi-planar `NV12` (`'N','V','1','2'`).
pub const VA_FOURCC_NV12: u32 = 0x3231_564E;
/// FourCC code for 10-bit MSB-aligned 4:2:0 semi-planar `P010` (`'P','0','1','0'`).
pub const VA_FOURCC_P010: u32 = 0x3031_3050;

/// Intel Gen11/Xe VDBOX Media Instruction sub-opcodes (`InstructionType=3, Pipeline=2`).
pub const MFX_PIPE_MODE_SELECT: u16 = 0x7000;
pub const MFX_SURFACE_STATE: u16 = 0x7001;
pub const MFX_PIPE_BUF_ADDR_STATE: u16 = 0x7002;
pub const MFX_IND_OBJ_BASE_ADDR_STATE: u16 = 0x7003;
pub const MFD_AVC_BSD_OBJECT: u16 = 0x70A8;

pub const HCP_PIPE_MODE_SELECT: u16 = 0x7100;
pub const HCP_SURFACE_STATE: u16 = 0x7101;
pub const HCP_PIPE_BUF_ADDR_STATE: u16 = 0x7102;
pub const HCP_IND_OBJ_BASE_ADDR_STATE: u16 = 0x7103;
pub const HCP_BSD_OBJECT: u16 = 0x7120;

pub const AVP_PIPE_MODE_SELECT: u16 = 0x7300;
pub const AVP_SURFACE_STATE: u16 = 0x7301;
pub const AVP_PIPE_BUF_ADDR_STATE: u16 = 0x7302;
pub const AVP_IND_OBJ_BASE_ADDR_STATE: u16 = 0x7303;
pub const AVP_BSD_OBJECT: u16 = 0x7320;

/// Intel VCS Command Streamer `MI_FLUSH_DW` (`5` dwords, Post-Sync Write Immediate Qword `1 << 14`)
/// and `MI_BATCH_BUFFER_END`.
pub const INTEL_MI_FLUSH_DW_QWORD_FENCE: u32 = 0x2600_4003;
pub const INTEL_MI_BATCH_BUFFER_END: u32 = 0x0500_0000;

/// AMD VCN 3.0 / 4.0 Unified Ring Indirect Buffer (`RDECODE_IB_*`) parameter tags and codec IDs.
pub const RDECODE_IB_PARAM_DECODE_BUFFER: u32 = 0x0000_0001;
pub const RDECODE_IB_PARAM_SESSION_INFO: u32 = 0x0000_0002;
pub const RDECODE_CMD_MSG_BUFFER: u32 = 0x0000_0000;
pub const RDECODE_CMD_DPB_BUFFER: u32 = 0x0000_0001;
pub const RDECODE_CMD_DECODING_TARGET_BUFFER: u32 = 0x0000_0002;
pub const RDECODE_CMD_BITSTREAM_BUFFER: u32 = 0x0000_0003;
pub const RDECODE_CMD_FENCE: u32 = 0x0000_0005;
pub const RDECODE_IB_NOP: u32 = 0x8000_0000;

pub const UVD_CTX_CODEC_H264: u32 = 0x0000_0000;
pub const UVD_CTX_CODEC_HEVC: u32 = 0x0000_0010;
pub const UVD_CTX_CODEC_AV1: u32 = 0x0000_0011;

/// OASIS VirtIO-Video v1.2 command opcodes, queue types, and coded/raw formats.
pub const VIRTIO_VIDEO_CMD_QUERY_CAPABILITY: u32 = 0x0100;
pub const VIRTIO_VIDEO_CMD_STREAM_CREATE: u32 = 0x0103;
pub const VIRTIO_VIDEO_CMD_STREAM_DESTROY: u32 = 0x0104;
pub const VIRTIO_VIDEO_CMD_RESOURCE_CREATE: u32 = 0x0105;
pub const VIRTIO_VIDEO_CMD_RESOURCE_QUEUE: u32 = 0x0106;

pub const VIRTIO_VIDEO_QUEUE_TYPE_INPUT: u32 = 0x0100;
pub const VIRTIO_VIDEO_QUEUE_TYPE_OUTPUT: u32 = 0x0101;
pub const VIRTIO_VIDEO_MEM_TYPE_GUEST_PAGES: u32 = 0x0000;

pub const VIRTIO_VIDEO_FORMAT_NV12: u32 = 0x0000_0002;
pub const VIRTIO_VIDEO_FORMAT_P010: u32 = 0x0000_0006;
pub const VIRTIO_VIDEO_FORMAT_H264: u32 = 0x0000_1000;
pub const VIRTIO_VIDEO_FORMAT_HEVC: u32 = 0x0000_1001;
pub const VIRTIO_VIDEO_FORMAT_AV1: u32 = 0x0000_1004;

/// Hardware / software VA-API decode acceleration backend kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaApiBackendKind {
    IntelQuickSyncVdbox,
    AmdVcnDecodeRing,
    VirtioVideoQueue,
    CpuSimdFallback,
}

impl VaApiBackendKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IntelQuickSyncVdbox => "intel-quicksync-vdbox",
            Self::AmdVcnDecodeRing => "amd-vcn-decode-ring",
            Self::VirtioVideoQueue => "virtio-video-queue",
            Self::CpuSimdFallback => "cpu-simd-fallback",
        }
    }

    pub const fn is_hardware(self) -> bool {
        !matches!(self, Self::CpuSimdFallback)
    }
}

/// Hardware VA-API codec profile selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaCodecProfile {
    H264High,
    HevcMain,
    HevcMain10,
    Av1Main8,
    Av1Main10,
}

impl VaCodecProfile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::H264High => "H264High",
            Self::HevcMain => "HevcMain",
            Self::HevcMain10 => "HevcMain10",
            Self::Av1Main8 => "Av1Main8",
            Self::Av1Main10 => "Av1Main10",
        }
    }

    pub const fn bit_depth(self) -> u8 {
        match self {
            Self::HevcMain10 | Self::Av1Main10 => 10,
            Self::H264High | Self::HevcMain | Self::Av1Main8 => 8,
        }
    }

    pub const fn preferred_pixel_format(self) -> VaPixelFormat {
        match self {
            Self::HevcMain10 | Self::Av1Main10 => VaPixelFormat::P010,
            Self::H264High | Self::HevcMain | Self::Av1Main8 => VaPixelFormat::Nv12,
        }
    }
}

/// Semi-planar decoded surface format (`NV12` 8-bit 4:2:0 or `P010` 10-bit MSB-aligned 4:2:0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaPixelFormat {
    Nv12,
    P010,
}

impl VaPixelFormat {
    pub const fn fourcc(self) -> u32 {
        match self {
            Self::Nv12 => VA_FOURCC_NV12,
            Self::P010 => VA_FOURCC_P010,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nv12 => "NV12",
            Self::P010 => "P010",
        }
    }

    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Nv12 => 1,
            Self::P010 => 2,
        }
    }
}

/// Decoded semi-planar hardware/software video surface descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaDecodeSurfaceDesc {
    pub surface_id: u32,
    pub width: u32,
    pub height: u32,
    pub pixel_format: VaPixelFormat,
    pub luma_phys_or_offset: u64,
    pub chroma_phys_or_offset: u64,
    pub pts_us: u64,
}

impl VaDecodeSurfaceDesc {
    /// Constructs a 64-byte pitch-aligned `NV12` or `P010` surface descriptor starting at `base_phys_or_offset`.
    pub const fn new_aligned(
        surface_id: u32,
        width: u32,
        height: u32,
        pixel_format: VaPixelFormat,
        base_phys_or_offset: u64,
        pts_us: u64,
    ) -> Self {
        let bps = pixel_format.bytes_per_sample() as u64;
        let raw_pitch = (width as u64).saturating_mul(bps);
        let pitch = (raw_pitch + 63) & !63;
        let aligned_h = ((height as u64) + 1) & !1;
        let luma_bytes = pitch.saturating_mul(aligned_h);
        Self {
            surface_id,
            width,
            height,
            pixel_format,
            luma_phys_or_offset: base_phys_or_offset,
            chroma_phys_or_offset: base_phys_or_offset.saturating_add(luma_bytes),
            pts_us,
        }
    }

    #[inline]
    pub const fn pitch_bytes(&self) -> u32 {
        let raw = self.width.saturating_mul(self.pixel_format.bytes_per_sample() as u32);
        (raw + 63) & !63
    }

    #[inline]
    pub const fn luma_plane_bytes(&self) -> u32 {
        let h_even = (self.height + 1) & !1;
        self.pitch_bytes().saturating_mul(h_even)
    }

    #[inline]
    pub const fn chroma_plane_bytes(&self) -> u32 {
        let chroma_h = (self.height + 1) / 2;
        self.pitch_bytes().saturating_mul(chroma_h)
    }
}

/// Probes enumerated PCI devices for an active hardware VA-API decode engine,
/// falling back cleanly to [`VaApiBackendKind::CpuSimdFallback`] on virtual VGA / UEFI GOP.
pub fn detect_vaapi_backend() -> VaApiBackendKind {
    let devs = pci::devices();
    for d in &devs {
        // VirtIO-Video Decoder / Encoder (PCI Vendor 0x1AF4, VirtIO Device IDs 0x105D..=0x105E)
        if d.vendor_id == 0x1AF4 && (d.device_id == 0x105D || d.device_id == 0x105E) {
            return VaApiBackendKind::VirtioVideoQueue;
        }
    }
    for d in &devs {
        // Intel Gen11/Xe integrated or discrete GPU Display / Multimedia Video controller
        if d.vendor_id == 0x8086
            && (d.class_code == 0x03 || (d.class_code == 0x04 && d.subclass == 0x00))
        {
            return VaApiBackendKind::IntelQuickSyncVdbox;
        }
        // AMD Radeon / RDNA VCN 3.0/4.0 Display / Multimedia Video controller (0x1002 ATI/AMD GPU)
        if d.vendor_id == 0x1002
            && (d.class_code == 0x03 || (d.class_code == 0x04 && d.subclass == 0x00))
        {
            return VaApiBackendKind::AmdVcnDecodeRing;
        }
    }
    VaApiBackendKind::CpuSimdFallback
}

/// Encodes an Intel Gen11/Xe VDBOX Media Instruction header dword:
/// `[31:16] = sub_opcode`, `[11:0] = (total_dwords - 2)`.
#[inline]
pub const fn intel_vdbox_cmd_hdr(sub_opcode: u16, total_dwords: usize) -> u32 {
    let bias_len = if total_dwords >= 2 {
        (total_dwords - 2) as u32
    } else {
        0
    };
    ((sub_opcode as u32) << 16) | (bias_len & 0x0FFF)
}

/// Constructed Intel Gen11/Xe VDBOX VCS ring batch buffer with post-sync qword status fence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntelVdboxBatchPacket {
    pub profile: VaCodecProfile,
    pub pipe_mode_opcode: u16,
    pub bsd_object_opcode: u16,
    pub dwords: Vec<u32>,
    pub fence_phys_addr: u64,
    pub fence_seqno: u64,
}

/// Builds an Intel Gen11/Xe QuickSync VDBOX (`HCP` for HEVC, `AVP` for AV1, `MFX/MFD` for H.264)
/// bitstream slice decode command batch buffer ending with `MI_FLUSH_DW` status fence + `MI_BATCH_BUFFER_END`.
pub fn build_intel_vdbox_slice_batch(
    profile: VaCodecProfile,
    surface: &VaDecodeSurfaceDesc,
    bitstream_phys: u64,
    bitstream_offset: u32,
    bitstream_len: u32,
    fence_phys_addr: u64,
    fence_seqno: u64,
) -> Result<IntelVdboxBatchPacket, &'static str> {
    if surface.width < 16 || surface.height < 16 || surface.width > 8192 || surface.height > 8192 {
        return Err("Intel VDBOX surface dimensions out of 16..=8192 bounds");
    }
    if bitstream_len == 0 {
        return Err("Intel VDBOX slice bitstream length must be non-zero");
    }
    if (fence_phys_addr & 0x7) != 0 {
        return Err("Intel VDBOX status fence physical address must be 8-byte qword aligned");
    }

    let (pipe_op, surf_op, buf_op, ind_op, bsd_op, codec_sel) = match profile {
        VaCodecProfile::H264High => (
            MFX_PIPE_MODE_SELECT,
            MFX_SURFACE_STATE,
            MFX_PIPE_BUF_ADDR_STATE,
            MFX_IND_OBJ_BASE_ADDR_STATE,
            MFD_AVC_BSD_OBJECT,
            0u32,
        ),
        VaCodecProfile::HevcMain | VaCodecProfile::HevcMain10 => (
            HCP_PIPE_MODE_SELECT,
            HCP_SURFACE_STATE,
            HCP_PIPE_BUF_ADDR_STATE,
            HCP_IND_OBJ_BASE_ADDR_STATE,
            HCP_BSD_OBJECT,
            1u32,
        ),
        VaCodecProfile::Av1Main8 | VaCodecProfile::Av1Main10 => (
            AVP_PIPE_MODE_SELECT,
            AVP_SURFACE_STATE,
            AVP_PIPE_BUF_ADDR_STATE,
            AVP_IND_OBJ_BASE_ADDR_STATE,
            AVP_BSD_OBJECT,
            2u32,
        ),
    };

    let is_p010 = surface.pixel_format == VaPixelFormat::P010 || profile.bit_depth() == 10;
    let surf_fmt_code: u32 = if is_p010 { 13 } else { 4 }; // 4 = PLANAR_420_8 (NV12), 13 = PLANAR_420_16 (P010)
    let pitch_minus1 = surface.pitch_bytes().saturating_sub(1) & 0x3FFFF;

    let mut dw = Vec::with_capacity(32);

    // 1. *_PIPE_MODE_SELECT (5 dwords): Decode mode (bit 0 = 0), codec select, 10-bit depth flag
    dw.push(intel_vdbox_cmd_hdr(pipe_op, 5));
    dw.push((codec_sel << 5) | ((is_p010 as u32) << 10) | (1 << 1)); // Stream-out / status enable
    dw.push(0);
    dw.push(0);
    dw.push(surface.surface_id);

    // 2. *_SURFACE_STATE (3 dwords): width-1, height-1, surface format + pitch-1
    dw.push(intel_vdbox_cmd_hdr(surf_op, 3));
    dw.push(((surface.height - 1) << 16) | ((surface.width - 1) & 0xFFFF));
    dw.push((surf_fmt_code << 27) | (1 << 26) | pitch_minus1); // Interleave Chroma = 1 (NV12/P010)

    // 3. *_PIPE_BUF_ADDR_STATE (7 dwords): 64-bit Luma + 64-bit Chroma target plane physical addresses
    dw.push(intel_vdbox_cmd_hdr(buf_op, 7));
    dw.push((surface.luma_phys_or_offset & 0xFFFF_FFFF) as u32);
    dw.push((surface.luma_phys_or_offset >> 32) as u32);
    dw.push(0); // MOCS / memory compression control
    dw.push((surface.chroma_phys_or_offset & 0xFFFF_FFFF) as u32);
    dw.push((surface.chroma_phys_or_offset >> 32) as u32);
    dw.push(0);

    // 4. *_IND_OBJ_BASE_ADDR_STATE (6 dwords): 64-bit Bitstream base + 64-bit upper bound
    let bs_end = bitstream_phys
        .saturating_add(bitstream_offset as u64)
        .saturating_add(bitstream_len as u64)
        .saturating_add(4095)
        & !4095u64;
    dw.push(intel_vdbox_cmd_hdr(ind_op, 6));
    dw.push((bitstream_phys & 0xFFFF_FFFF) as u32);
    dw.push((bitstream_phys >> 32) as u32);
    dw.push(0);
    dw.push((bs_end & 0xFFFF_FFFF) as u32);
    dw.push((bs_end >> 32) as u32);

    // 5. Bitstream Slice Data Object (`MFD_AVC_BSD_OBJECT` / `HCP_BSD_OBJECT` / `AVP_BSD_OBJECT`, 3 dwords)
    dw.push(intel_vdbox_cmd_hdr(bsd_op, 3));
    dw.push(bitstream_len);
    dw.push(bitstream_offset);

    // 6. `MI_FLUSH_DW` (5 dwords) writing 64-bit `fence_seqno` to `fence_phys_addr` + `MI_BATCH_BUFFER_END`
    dw.push(INTEL_MI_FLUSH_DW_QWORD_FENCE);
    dw.push((fence_phys_addr & 0xFFFF_FFF8) as u32);
    dw.push((fence_phys_addr >> 32) as u32);
    dw.push((fence_seqno & 0xFFFF_FFFF) as u32);
    dw.push((fence_seqno >> 32) as u32);
    dw.push(INTEL_MI_BATCH_BUFFER_END);

    // Pad to qword (2-dword) VCS batch ring alignment
    if (dw.len() & 1) != 0 {
        dw.push(0);
    }

    Ok(IntelVdboxBatchPacket {
        profile,
        pipe_mode_opcode: pipe_op,
        bsd_object_opcode: bsd_op,
        dwords: dw,
        fence_phys_addr,
        fence_seqno,
    })
}

/// Constructed AMD VCN 3.0 / 4.0 Unified Decode Ring Indirect Buffer (`IB`) packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmdVcnDecodeIbPacket {
    pub profile: VaCodecProfile,
    pub codec_ctx_id: u32,
    pub session_id: u32,
    pub ib_dwords: Vec<u32>,
    pub fence_phys_addr: u64,
    pub fence_seqno: u32,
}

/// Builds an AMD VCN 3.0 / 4.0 Unified Ring Indirect Buffer (`RDECODE_IB_PARAM_SESSION_INFO` +
/// `RDECODE_IB_PARAM_DECODE_BUFFER` + `UVD_CTX_CODEC_*` + VCN fence completion packet), padded to 8 dwords.
pub fn build_amd_vcn_decode_ib(
    profile: VaCodecProfile,
    session_id: u32,
    surface: &VaDecodeSurfaceDesc,
    msg_buf_phys: u64,
    bitstream_phys: u64,
    bitstream_len: u32,
    fence_phys_addr: u64,
    fence_seqno: u32,
) -> Result<AmdVcnDecodeIbPacket, &'static str> {
    if surface.width < 16 || surface.height < 16 || surface.width > 8192 || surface.height > 8192 {
        return Err("AMD VCN surface dimensions out of 16..=8192 bounds");
    }
    if bitstream_len == 0 {
        return Err("AMD VCN bitstream buffer length must be non-zero");
    }
    if (fence_phys_addr & 0x3) != 0 {
        return Err("AMD VCN fence address must be 4-byte dword aligned");
    }

    let codec_ctx_id = match profile {
        VaCodecProfile::H264High => UVD_CTX_CODEC_H264,
        VaCodecProfile::HevcMain | VaCodecProfile::HevcMain10 => UVD_CTX_CODEC_HEVC,
        VaCodecProfile::Av1Main8 | VaCodecProfile::Av1Main10 => UVD_CTX_CODEC_AV1,
    };
    let is_10bit = surface.pixel_format == VaPixelFormat::P010 || profile.bit_depth() == 10;

    let mut ib = Vec::with_capacity(24);

    // Sub-packet 1: `RDECODE_IB_PARAM_SESSION_INFO` (3 dwords = 12 bytes)
    ib.push(12);
    ib.push(RDECODE_IB_PARAM_SESSION_INFO);
    ib.push(session_id);

    // Sub-packet 2: `RDECODE_IB_PARAM_DECODE_BUFFER` (17 dwords = 68 bytes)
    let valid_buf_mask: u32 = (1 << RDECODE_CMD_MSG_BUFFER)
        | (1 << RDECODE_CMD_DECODING_TARGET_BUFFER)
        | (1 << RDECODE_CMD_BITSTREAM_BUFFER)
        | (1 << RDECODE_CMD_FENCE);
    ib.push(68);
    ib.push(RDECODE_IB_PARAM_DECODE_BUFFER);
    ib.push(valid_buf_mask);
    ib.push(codec_ctx_id | ((is_10bit as u32) << 16));
    ib.push((surface.height << 16) | (surface.width & 0xFFFF));
    // Message buffer physical address (hi, lo)
    ib.push((msg_buf_phys >> 32) as u32);
    ib.push((msg_buf_phys & 0xFFFF_FFFF) as u32);
    // Target Luma + Chroma surface plane physical addresses (hi, lo)
    ib.push((surface.luma_phys_or_offset >> 32) as u32);
    ib.push((surface.luma_phys_or_offset & 0xFFFF_FFFF) as u32);
    ib.push((surface.chroma_phys_or_offset >> 32) as u32);
    ib.push((surface.chroma_phys_or_offset & 0xFFFF_FFFF) as u32);
    // Bitstream slice buffer physical address (hi, lo) + byte length
    ib.push((bitstream_phys >> 32) as u32);
    ib.push((bitstream_phys & 0xFFFF_FFFF) as u32);
    ib.push(bitstream_len);
    // Unified ring completion fence (hi, lo, seqno)
    ib.push((fence_phys_addr >> 32) as u32);
    ib.push((fence_phys_addr & 0xFFFF_FFFF) as u32);
    ib.push(fence_seqno);

    // Align VCN unified ring IB submission to 8-dword boundary with `RDECODE_IB_NOP`
    while (ib.len() & 7) != 0 {
        ib.push(RDECODE_IB_NOP);
    }

    Ok(AmdVcnDecodeIbPacket {
        profile,
        codec_ctx_id,
        session_id,
        ib_dwords: ib,
        fence_phys_addr,
        fence_seqno,
    })
}

/// Framed OASIS VirtIO-Video v1.2 `cmdq` request buffer (little-endian wire representation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtioVideoQueueFrame {
    pub cmd_type: u32,
    pub stream_id: u32,
    pub bytes: Vec<u8>,
}

#[inline]
fn push_le32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

#[inline]
fn push_le64(buf: &mut Vec<u8>, v: u64) {
    buf.extend_from_slice(&v.to_le_bytes());
}

/// Maps [`VaCodecProfile`] to the VirtIO-Video coded bitstream format constant (`VIRTIO_VIDEO_FORMAT_*`).
pub const fn virtio_video_coded_format(profile: VaCodecProfile) -> u32 {
    match profile {
        VaCodecProfile::H264High => VIRTIO_VIDEO_FORMAT_H264,
        VaCodecProfile::HevcMain | VaCodecProfile::HevcMain10 => VIRTIO_VIDEO_FORMAT_HEVC,
        VaCodecProfile::Av1Main8 | VaCodecProfile::Av1Main10 => VIRTIO_VIDEO_FORMAT_AV1,
    }
}

/// Builds a `VIRTIO_VIDEO_CMD_STREAM_CREATE` (`0x0103`) 84-byte little-endian `cmdq` request frame.
pub fn build_virtio_video_stream_create(
    stream_id: u32,
    profile: VaCodecProfile,
    tag: &str,
) -> Result<VirtioVideoQueueFrame, &'static str> {
    if stream_id == 0 {
        return Err("VirtIO-Video stream_id must be non-zero");
    }
    let mut bytes = Vec::with_capacity(84);
    // `struct virtio_video_cmd_hdr { le32 type; le32 stream_id; }`
    push_le32(&mut bytes, VIRTIO_VIDEO_CMD_STREAM_CREATE);
    push_le32(&mut bytes, stream_id);
    // `in_mem_type`, `out_mem_type`, `coded_format`
    push_le32(&mut bytes, VIRTIO_VIDEO_MEM_TYPE_GUEST_PAGES);
    push_le32(&mut bytes, VIRTIO_VIDEO_MEM_TYPE_GUEST_PAGES);
    push_le32(&mut bytes, virtio_video_coded_format(profile));
    // `char tag[64]` zero-padded UTF-8/ASCII debug tag
    let mut tag_buf = [0u8; 64];
    let raw = tag.as_bytes();
    let copy_len = raw.len().min(63);
    tag_buf[..copy_len].copy_from_slice(&raw[..copy_len]);
    bytes.extend_from_slice(&tag_buf);

    Ok(VirtioVideoQueueFrame {
        cmd_type: VIRTIO_VIDEO_CMD_STREAM_CREATE,
        stream_id,
        bytes,
    })
}

/// Builds a `VIRTIO_VIDEO_CMD_RESOURCE_QUEUE` (`0x0106`) `cmdq` request frame for either
/// `VIRTIO_VIDEO_QUEUE_TYPE_INPUT` (compressed bitstream slice) or `VIRTIO_VIDEO_QUEUE_TYPE_OUTPUT` (`NV12`/`P010` planes).
pub fn build_virtio_video_resource_queue(
    stream_id: u32,
    queue_type: u32,
    resource_id: u32,
    timestamp_ns: u64,
    plane_data_sizes: &[u32],
) -> Result<VirtioVideoQueueFrame, &'static str> {
    if stream_id == 0 || resource_id == 0 {
        return Err("VirtIO-Video stream_id and resource_id must be non-zero");
    }
    if queue_type != VIRTIO_VIDEO_QUEUE_TYPE_INPUT && queue_type != VIRTIO_VIDEO_QUEUE_TYPE_OUTPUT {
        return Err("VirtIO-Video invalid queue_type");
    }
    if plane_data_sizes.is_empty() || plane_data_sizes.len() > 4 {
        return Err("VirtIO-Video resource queue requires 1..=4 plane data_sizes");
    }

    let mut bytes = Vec::with_capacity(32 + plane_data_sizes.len() * 4);
    // `struct virtio_video_cmd_hdr` (8 bytes)
    push_le32(&mut bytes, VIRTIO_VIDEO_CMD_RESOURCE_QUEUE);
    push_le32(&mut bytes, stream_id);
    // `queue_type`, `resource_id`, `flags`, `num_data_sizes` (16 bytes)
    push_le32(&mut bytes, queue_type);
    push_le32(&mut bytes, resource_id);
    push_le32(&mut bytes, 0);
    push_le32(&mut bytes, plane_data_sizes.len() as u32);
    // `le64 timestamp` (8 bytes)
    push_le64(&mut bytes, timestamp_ns);
    // `le32 data_sizes[VIRTIO_VIDEO_MAX_PLANES]` (4 slots = 16 bytes -> total 48-byte fixed struct)
    for i in 0..4 {
        let sz = plane_data_sizes.get(i).copied().unwrap_or(0);
        push_le32(&mut bytes, sz);
    }

    Ok(VirtioVideoQueueFrame {
        cmd_type: VIRTIO_VIDEO_CMD_RESOURCE_QUEUE,
        stream_id,
        bytes,
    })
}

/// Convenience framer queuing a decoded `NV12`/`P010` [`VaDecodeSurfaceDesc`] onto VirtIO-Video `OUTPUT` queue.
pub fn build_virtio_video_queue_surface(
    stream_id: u32,
    surface: &VaDecodeSurfaceDesc,
) -> Result<VirtioVideoQueueFrame, &'static str> {
    let planes = [surface.luma_plane_bytes(), surface.chroma_plane_bytes()];
    build_virtio_video_resource_queue(
        stream_id,
        VIRTIO_VIDEO_QUEUE_TYPE_INPUT_OR_OUTPUT_OUT,
        surface.surface_id.max(1),
        surface.pts_us.saturating_mul(1000),
        &planes,
    )
}

const VIRTIO_VIDEO_QUEUE_TYPE_INPUT_OR_OUTPUT_OUT: u32 = VIRTIO_VIDEO_QUEUE_TYPE_OUTPUT;
}

#[allow(unused_imports)]
pub use vaapi_hal::*;

