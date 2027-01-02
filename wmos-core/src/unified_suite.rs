//! Cross-architecture 24-application commercial suite model and Liquid Glass scene emitter.
//!
//! Shared between `x86_64` and `aarch64` kernels in 100% safe `#![no_std]` + `alloc` Rust
//! using pure-integer arithmetic and clipped, concentric-radius `UnifiedDrawCmd` output.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Total number of unified commercial applications shared across `x86_64` and `aarch64`.
pub const UNIFIED_APP_COUNT: usize = 24;

/// High-level grouping for the 24 commercial applications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnifiedAppCategory {
    SystemCore,
    Productivity,
    Communication,
    MediaCreative,
    ConnectedLife,
    AdminUtilities,
}

impl UnifiedAppCategory {
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::SystemCore => "System Core",
            Self::Productivity => "Productivity",
            Self::Communication => "Communication",
            Self::MediaCreative => "Media & Studio",
            Self::ConnectedLife => "Connected Life",
            Self::AdminUtilities => "Admin Utilities",
        }
    }
}

/// Static metadata descriptor for each unified application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnifiedAppDescriptor {
    pub slug: &'static str,
    pub title_en: &'static str,
    pub title_zh: &'static str,
    pub category: UnifiedAppCategory,
    pub accent_rgb: u32,
    pub dock_pinned_default: bool,
}

/// Canonical identifier for all 24 Apple-parity commercial applications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnifiedAppId {
    Finder,
    Terminal,
    Browser,
    TextEdit,
    Calculator,
    Calendar,
    Notes,
    Settings,
    AppStore,
    MediaPlayer,
    Photos,
    PreviewPdf,
    Mail,
    Contacts,
    Weather,
    Maps,
    MessagesChat,
    VoiceMemos,
    HomeIot,
    ActivityMonitor,
    DiskUtility,
    ArchiveUtility,
    TimeMachine,
    PaintStudio,
}

impl UnifiedAppId {
    /// Complete ordered catalog of all 24 unified applications.
    pub const ALL: [UnifiedAppId; UNIFIED_APP_COUNT] = [
        Self::Finder,
        Self::Terminal,
        Self::Browser,
        Self::TextEdit,
        Self::Calculator,
        Self::Calendar,
        Self::Notes,
        Self::Settings,
        Self::AppStore,
        Self::MediaPlayer,
        Self::Photos,
        Self::PreviewPdf,
        Self::Mail,
        Self::Contacts,
        Self::Weather,
        Self::Maps,
        Self::MessagesChat,
        Self::VoiceMemos,
        Self::HomeIot,
        Self::ActivityMonitor,
        Self::DiskUtility,
        Self::ArchiveUtility,
        Self::TimeMachine,
        Self::PaintStudio,
    ];

    /// Zero-based index in [`UnifiedAppId::ALL`].
    pub const fn index(self) -> usize {
        match self {
            Self::Finder => 0,
            Self::Terminal => 1,
            Self::Browser => 2,
            Self::TextEdit => 3,
            Self::Calculator => 4,
            Self::Calendar => 5,
            Self::Notes => 6,
            Self::Settings => 7,
            Self::AppStore => 8,
            Self::MediaPlayer => 9,
            Self::Photos => 10,
            Self::PreviewPdf => 11,
            Self::Mail => 12,
            Self::Contacts => 13,
            Self::Weather => 14,
            Self::Maps => 15,
            Self::MessagesChat => 16,
            Self::VoiceMemos => 17,
            Self::HomeIot => 18,
            Self::ActivityMonitor => 19,
            Self::DiskUtility => 20,
            Self::ArchiveUtility => 21,
            Self::TimeMachine => 22,
            Self::PaintStudio => 23,
        }
    }

    /// Resolves a canonical slug or common CLI alias into a [`UnifiedAppId`].
    pub fn from_slug(s: &str) -> Option<UnifiedAppId> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        for app in Self::ALL {
            if trimmed.eq_ignore_ascii_case(app.descriptor().slug) {
                return Some(app);
            }
        }
        if trimmed.eq_ignore_ascii_case("files") {
            Some(Self::Finder)
        } else if trimmed.eq_ignore_ascii_case("term") || trimmed.eq_ignore_ascii_case("shell") {
            Some(Self::Terminal)
        } else if trimmed.eq_ignore_ascii_case("safari") || trimmed.eq_ignore_ascii_case("web") {
            Some(Self::Browser)
        } else if trimmed.eq_ignore_ascii_case("editor")
            || trimmed.eq_ignore_ascii_case("textedit")
            || trimmed.eq_ignore_ascii_case("edit")
        {
            Some(Self::TextEdit)
        } else if trimmed.eq_ignore_ascii_case("calc") {
            Some(Self::Calculator)
        } else if trimmed.eq_ignore_ascii_case("cal") {
            Some(Self::Calendar)
        } else if trimmed.eq_ignore_ascii_case("note") {
            Some(Self::Notes)
        } else if trimmed.eq_ignore_ascii_case("prefs") || trimmed.eq_ignore_ascii_case("preferences")
        {
            Some(Self::Settings)
        } else if trimmed.eq_ignore_ascii_case("store") || trimmed.eq_ignore_ascii_case("appstore") {
            Some(Self::AppStore)
        } else if trimmed.eq_ignore_ascii_case("music")
            || trimmed.eq_ignore_ascii_case("media")
            || trimmed.eq_ignore_ascii_case("mediaplayer")
        {
            Some(Self::MediaPlayer)
        } else if trimmed.eq_ignore_ascii_case("photo") {
            Some(Self::Photos)
        } else if trimmed.eq_ignore_ascii_case("pdf")
            || trimmed.eq_ignore_ascii_case("preview")
            || trimmed.eq_ignore_ascii_case("previewpdf")
        {
            Some(Self::PreviewPdf)
        } else if trimmed.eq_ignore_ascii_case("email") {
            Some(Self::Mail)
        } else if trimmed.eq_ignore_ascii_case("people") || trimmed.eq_ignore_ascii_case("addressbook")
        {
            Some(Self::Contacts)
        } else if trimmed.eq_ignore_ascii_case("forecast") {
            Some(Self::Weather)
        } else if trimmed.eq_ignore_ascii_case("map") {
            Some(Self::Maps)
        } else if trimmed.eq_ignore_ascii_case("chat")
            || trimmed.eq_ignore_ascii_case("messages")
            || trimmed.eq_ignore_ascii_case("messageschat")
        {
            Some(Self::MessagesChat)
        } else if trimmed.eq_ignore_ascii_case("memo")
            || trimmed.eq_ignore_ascii_case("memos")
            || trimmed.eq_ignore_ascii_case("voicememos")
        {
            Some(Self::VoiceMemos)
        } else if trimmed.eq_ignore_ascii_case("home")
            || trimmed.eq_ignore_ascii_case("iot")
            || trimmed.eq_ignore_ascii_case("homeiot")
        {
            Some(Self::HomeIot)
        } else if trimmed.eq_ignore_ascii_case("activity")
            || trimmed.eq_ignore_ascii_case("sysmon")
            || trimmed.eq_ignore_ascii_case("activitymonitor")
        {
            Some(Self::ActivityMonitor)
        } else if trimmed.eq_ignore_ascii_case("disk") || trimmed.eq_ignore_ascii_case("diskutility") {
            Some(Self::DiskUtility)
        } else if trimmed.eq_ignore_ascii_case("archive")
            || trimmed.eq_ignore_ascii_case("archiveutility")
        {
            Some(Self::ArchiveUtility)
        } else if trimmed.eq_ignore_ascii_case("backup")
            || trimmed.eq_ignore_ascii_case("timemachine")
        {
            Some(Self::TimeMachine)
        } else if trimmed.eq_ignore_ascii_case("paint")
            || trimmed.eq_ignore_ascii_case("paintstudio")
        {
            Some(Self::PaintStudio)
        } else {
            None
        }
    }

    /// Returns static presentation and Dock metadata for this application.
    pub const fn descriptor(self) -> UnifiedAppDescriptor {
        match self {
            Self::Finder => UnifiedAppDescriptor {
                slug: "finder",
                title_en: "Finder",
                title_zh: "访达",
                category: UnifiedAppCategory::SystemCore,
                accent_rgb: 0x38BDF8,
                dock_pinned_default: true,
            },
            Self::Terminal => UnifiedAppDescriptor {
                slug: "terminal",
                title_en: "Terminal",
                title_zh: "终端",
                category: UnifiedAppCategory::SystemCore,
                accent_rgb: 0x34D399,
                dock_pinned_default: true,
            },
            Self::Browser => UnifiedAppDescriptor {
                slug: "browser",
                title_en: "Safari",
                title_zh: "浏览器",
                category: UnifiedAppCategory::SystemCore,
                accent_rgb: 0x2563EB,
                dock_pinned_default: true,
            },
            Self::TextEdit => UnifiedAppDescriptor {
                slug: "text-edit",
                title_en: "TextEdit",
                title_zh: "文本编辑",
                category: UnifiedAppCategory::Productivity,
                accent_rgb: 0x0EA5E9,
                dock_pinned_default: true,
            },
            Self::Calculator => UnifiedAppDescriptor {
                slug: "calculator",
                title_en: "Calculator",
                title_zh: "计算器",
                category: UnifiedAppCategory::Productivity,
                accent_rgb: 0xFF9F0A,
                dock_pinned_default: false,
            },
            Self::Calendar => UnifiedAppDescriptor {
                slug: "calendar",
                title_en: "Calendar",
                title_zh: "日历",
                category: UnifiedAppCategory::Productivity,
                accent_rgb: 0xEF4444,
                dock_pinned_default: true,
            },
            Self::Notes => UnifiedAppDescriptor {
                slug: "notes",
                title_en: "Notes",
                title_zh: "备忘录",
                category: UnifiedAppCategory::Productivity,
                accent_rgb: 0xF59E0B,
                dock_pinned_default: false,
            },
            Self::Settings => UnifiedAppDescriptor {
                slug: "settings",
                title_en: "Settings",
                title_zh: "系统设置",
                category: UnifiedAppCategory::SystemCore,
                accent_rgb: 0x8B5CF6,
                dock_pinned_default: true,
            },
            Self::AppStore => UnifiedAppDescriptor {
                slug: "app-store",
                title_en: "App Store",
                title_zh: "应用商店",
                category: UnifiedAppCategory::SystemCore,
                accent_rgb: 0x3B82F6,
                dock_pinned_default: true,
            },
            Self::MediaPlayer => UnifiedAppDescriptor {
                slug: "media-player",
                title_en: "Music",
                title_zh: "音乐播放",
                category: UnifiedAppCategory::MediaCreative,
                accent_rgb: 0xFA233B,
                dock_pinned_default: true,
            },
            Self::Photos => UnifiedAppDescriptor {
                slug: "photos",
                title_en: "Photos",
                title_zh: "照片图库",
                category: UnifiedAppCategory::MediaCreative,
                accent_rgb: 0xEC4899,
                dock_pinned_default: true,
            },
            Self::PreviewPdf => UnifiedAppDescriptor {
                slug: "preview-pdf",
                title_en: "Preview PDF",
                title_zh: "PDF预览",
                category: UnifiedAppCategory::Productivity,
                accent_rgb: 0x06B6D4,
                dock_pinned_default: false,
            },
            Self::Mail => UnifiedAppDescriptor {
                slug: "mail",
                title_en: "Mail",
                title_zh: "邮件",
                category: UnifiedAppCategory::Communication,
                accent_rgb: 0x0284C7,
                dock_pinned_default: true,
            },
            Self::Contacts => UnifiedAppDescriptor {
                slug: "contacts",
                title_en: "Contacts",
                title_zh: "通讯录",
                category: UnifiedAppCategory::Communication,
                accent_rgb: 0xD97706,
                dock_pinned_default: false,
            },
            Self::Weather => UnifiedAppDescriptor {
                slug: "weather",
                title_en: "Weather",
                title_zh: "天气预报",
                category: UnifiedAppCategory::ConnectedLife,
                accent_rgb: 0x38BDF8,
                dock_pinned_default: false,
            },
            Self::Maps => UnifiedAppDescriptor {
                slug: "maps",
                title_en: "Maps",
                title_zh: "地图导航",
                category: UnifiedAppCategory::ConnectedLife,
                accent_rgb: 0x10B981,
                dock_pinned_default: false,
            },
            Self::MessagesChat => UnifiedAppDescriptor {
                slug: "messages-chat",
                title_en: "Messages",
                title_zh: "信息聊天",
                category: UnifiedAppCategory::Communication,
                accent_rgb: 0x22C55E,
                dock_pinned_default: true,
            },
            Self::VoiceMemos => UnifiedAppDescriptor {
                slug: "voice-memos",
                title_en: "Voice Memos",
                title_zh: "语音备忘",
                category: UnifiedAppCategory::MediaCreative,
                accent_rgb: 0xF43F5E,
                dock_pinned_default: false,
            },
            Self::HomeIot => UnifiedAppDescriptor {
                slug: "home-iot",
                title_en: "Home IoT",
                title_zh: "家庭物联",
                category: UnifiedAppCategory::ConnectedLife,
                accent_rgb: 0xFBBF24,
                dock_pinned_default: false,
            },
            Self::ActivityMonitor => UnifiedAppDescriptor {
                slug: "activity-monitor",
                title_en: "Activity Monitor",
                title_zh: "活动监视",
                category: UnifiedAppCategory::AdminUtilities,
                accent_rgb: 0x14B8A6,
                dock_pinned_default: false,
            },
            Self::DiskUtility => UnifiedAppDescriptor {
                slug: "disk-utility",
                title_en: "Disk Utility",
                title_zh: "磁盘工具",
                category: UnifiedAppCategory::AdminUtilities,
                accent_rgb: 0x6366F1,
                dock_pinned_default: false,
            },
            Self::ArchiveUtility => UnifiedAppDescriptor {
                slug: "archive-utility",
                title_en: "Archive Utility",
                title_zh: "归档工具",
                category: UnifiedAppCategory::AdminUtilities,
                accent_rgb: 0xA855F7,
                dock_pinned_default: false,
            },
            Self::TimeMachine => UnifiedAppDescriptor {
                slug: "time-machine",
                title_en: "Time Machine",
                title_zh: "时间机器",
                category: UnifiedAppCategory::AdminUtilities,
                accent_rgb: 0x059669,
                dock_pinned_default: false,
            },
            Self::PaintStudio => UnifiedAppDescriptor {
                slug: "paint-studio",
                title_en: "Paint Studio",
                title_zh: "画布工坊",
                category: UnifiedAppCategory::MediaCreative,
                accent_rgb: 0xE11D48,
                dock_pinned_default: false,
            },
        }
    }
}

/// Adaptive viewport form factor across macOS Desktop, iPadOS Split View, and iOS Phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnifiedFormFactor {
    Desktop,
    Tablet,
    Phone,
}

impl UnifiedFormFactor {
    pub const ALL: [UnifiedFormFactor; 3] = [Self::Desktop, Self::Tablet, Self::Phone];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Tablet => "tablet",
            Self::Phone => "phone",
        }
    }
}

/// Integer pixel rectangle `(x, y, w, h)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnifiedRect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl UnifiedRect {
    pub const fn new(x: usize, y: usize, w: usize, h: usize) -> Self {
        Self { x, y, w, h }
    }

    pub const fn is_empty(self) -> bool {
        self.w == 0 || self.h == 0
    }

    pub fn right(self) -> usize {
        self.x.saturating_add(self.w)
    }

    pub fn bottom(self) -> usize {
        self.y.saturating_add(self.h)
    }

    pub fn inset(self, pad: usize) -> Self {
        let double = pad.saturating_mul(2);
        if self.w <= double || self.h <= double {
            return Self::new(self.x.saturating_add(pad), self.y.saturating_add(pad), 0, 0);
        }
        Self {
            x: self.x.saturating_add(pad),
            y: self.y.saturating_add(pad),
            w: self.w - double,
            h: self.h - double,
        }
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x0 < x1 && y0 < y1 {
            Some(Self::new(x0, y0, x1 - x0, y1 - y0))
        } else {
            None
        }
    }

    pub fn contains_rect(self, inner: Self) -> bool {
        !inner.is_empty()
            && inner.x >= self.x
            && inner.y >= self.y
            && inner.right() <= self.right()
            && inner.bottom() <= self.bottom()
    }
}

/// Architecture-neutral Apple Liquid Glass scene draw primitives (`0xAARRGGBB` colors).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnifiedDrawCmd {
    RoundedPanel {
        rect: UnifiedRect,
        radius: usize,
        fill_argb: u32,
        border_argb: u32,
    },
    AccentPill {
        rect: UnifiedRect,
        fill_argb: u32,
        label: String,
    },
    TextRun {
        x: usize,
        y: usize,
        color_argb: u32,
        bold: bool,
        text: String,
    },
    MetricBar {
        rect: UnifiedRect,
        ratio_permille: u16,
        fill_argb: u32,
        track_argb: u32,
    },
    Divider {
        x: usize,
        y: usize,
        len: usize,
        horizontal: bool,
        color_argb: u32,
    },
    ColorSwatch {
        rect: UnifiedRect,
        color_argb: u32,
    },
}

// ============================================================================
// Rich Domain Models for All 24 Applications
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinderEntry {
    pub name: String,
    pub kind: &'static str,
    pub size_kib: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalEventItem {
    pub day: u8,
    pub time: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteDocument {
    pub title: String,
    pub body: String,
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorePackage {
    pub id: String,
    pub title: String,
    pub version: String,
    pub size_mib: u16,
    pub installed: bool,
    pub rating_permille: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaTrack {
    pub title: String,
    pub artist: String,
    pub duration_sec: u16,
    pub bpm: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhotoAsset {
    pub title: String,
    pub resolution: &'static str,
    pub iso: u16,
    pub color_rgb: u32,
    pub favorite: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailEntry {
    pub peer: String,
    pub subject: String,
    pub snippet: String,
    pub unread: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContactCard {
    pub name: String,
    pub role: String,
    pub email: String,
    pub vip: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeatherDay {
    pub day_label: &'static str,
    pub low_c: i16,
    pub high_c: i16,
    pub condition: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapWaypoint {
    pub label: String,
    pub grid_x: u8,
    pub grid_y: u8,
    pub color_rgb: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatMessage {
    pub outbound: bool,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatThread {
    pub peer: String,
    pub status: &'static str,
    pub messages: Vec<ChatMessage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceMemoClip {
    pub title: String,
    pub duration_sec: u16,
    pub db_bars: [u8; 12],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IotRoomDevice {
    pub room: String,
    pub device: String,
    pub protocol: &'static str,
    pub active: bool,
    pub level_permille: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcEntry {
    pub pid: u32,
    pub name: String,
    pub cpu_permille: u16,
    pub mem_mib: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskVolume {
    pub device: String,
    pub mount: String,
    pub fs_type: &'static str,
    pub used_mib: u32,
    pub total_mib: u32,
    pub verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveMember {
    pub path: String,
    pub raw_bytes: u32,
    pub packed_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CowSnapshot {
    pub tag: String,
    pub timestamp: String,
    pub delta_mib: u16,
    pub verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaintLayer {
    pub name: String,
    pub opacity_permille: u16,
    pub strokes: u32,
    pub visible: bool,
}

/// Complete cross-architecture stateful workspace for all 24 commercial applications.
#[derive(Clone, Debug)]
pub struct UnifiedSuiteState {
    pub active_app: UnifiedAppId,
    pub open_mru: Vec<UnifiedAppId>,
    pub form_factor: UnifiedFormFactor,
    pub dark_mode: bool,

    // 1..8 Core desktop & productivity state
    pub finder_cwd: String,
    pub finder_entries: Vec<FinderEntry>,
    pub finder_selected: usize,
    pub terminal_lines: Vec<String>,
    pub browser_url: String,
    pub browser_title: String,
    pub browser_status: u16,
    pub editor_path: String,
    pub editor_lines: Vec<String>,
    pub editor_dirty: bool,
    pub calc_expr: String,
    pub calc_result: String,
    pub calc_tape: Vec<(String, String)>,
    pub calendar_year: u16,
    pub calendar_month: u8,
    pub calendar_day: u8,
    pub calendar_events: Vec<CalEventItem>,
    pub notes_list: Vec<NoteDocument>,
    pub notes_selected: usize,
    pub settings_wifi: bool,
    pub settings_bt: bool,
    pub settings_stage_mgr: bool,
    pub settings_volume_permille: u16,
    pub settings_brightness_permille: u16,

    // 9..24 Full commercial suite parity state
    pub store_catalog: Vec<StorePackage>,
    pub media_tracks: Vec<MediaTrack>,
    pub media_active: usize,
    pub media_playing: bool,
    pub media_eq_bars: [u8; 8],
    pub photos_gallery: Vec<PhotoAsset>,
    pub photos_selected: usize,
    pub pdf_title: String,
    pub pdf_page: usize,
    pub pdf_total_pages: usize,
    pub pdf_zoom_pct: u16,
    pub pdf_annotations: Vec<(usize, String)>,
    pub mail_inbox: Vec<MailEntry>,
    pub mail_sent: Vec<MailEntry>,
    pub contacts_dir: Vec<ContactCard>,
    pub weather_city: String,
    pub weather_temp_c: i16,
    pub weather_humidity_pct: u8,
    pub weather_aqi: u16,
    pub weather_condition: &'static str,
    pub weather_forecast: [WeatherDay; 7],
    pub maps_region: String,
    pub maps_zoom: u8,
    pub maps_waypoints: Vec<MapWaypoint>,
    pub chat_threads: Vec<ChatThread>,
    pub chat_active_thread: usize,
    pub voice_memos: Vec<VoiceMemoClip>,
    pub voice_recording: bool,
    pub home_devices: Vec<IotRoomDevice>,
    pub activity_cpu_permille: u16,
    pub activity_mem_used_mib: u32,
    pub activity_mem_total_mib: u32,
    pub activity_procs: Vec<ProcEntry>,
    pub disk_volumes: Vec<DiskVolume>,
    pub archive_name: String,
    pub archive_format: &'static str,
    pub archive_members: Vec<ArchiveMember>,
    pub archive_extracted_runs: u32,
    pub timemachine_target: String,
    pub timemachine_snapshots: Vec<CowSnapshot>,
    pub paint_tool: String,
    pub paint_color_rgb: u32,
    pub paint_brush_px: u8,
    pub paint_palette: [u32; 6],
    pub paint_layers: Vec<PaintLayer>,
}

impl Default for UnifiedSuiteState {
    fn default() -> Self {
        Self::new()
    }
}

impl UnifiedSuiteState {
    /// Constructs a seeded, commercial-grade initial state across all 24 applications.
    pub fn new() -> Self {
        Self {
            active_app: UnifiedAppId::Finder,
            open_mru: vec![
                UnifiedAppId::Finder,
                UnifiedAppId::Terminal,
                UnifiedAppId::Browser,
                UnifiedAppId::Mail,
                UnifiedAppId::MessagesChat,
                UnifiedAppId::ActivityMonitor,
            ],
            form_factor: UnifiedFormFactor::Desktop,
            dark_mode: true,

            finder_cwd: String::from("/Users/wmos/Projects"),
            finder_entries: vec![
                FinderEntry {
                    name: String::from("wmos-core"),
                    kind: "Folder",
                    size_kib: 128,
                },
                FinderEntry {
                    name: String::from("BOOTX64.EFI"),
                    kind: "PE32+ EFI",
                    size_kib: 256,
                },
                FinderEntry {
                    name: String::from("BOOTAA64.EFI"),
                    kind: "ARM64 EFI",
                    size_kib: 248,
                },
                FinderEntry {
                    name: String::from("ReleaseNotes.pdf"),
                    kind: "PDF Doc",
                    size_kib: 512,
                },
            ],
            finder_selected: 0,

            terminal_lines: vec![
                String::from("wmos-dual-arch v92.0.0 [x86_64 + aarch64]"),
                String::from("$ coretest --suite unified24"),
                String::from("[ok] 24 apps active, W^X enforced, SBAT v1"),
            ],

            browser_url: String::from("https://wmos.local/portal"),
            browser_title: String::from("WMOS Dual-Arch Cloud Portal"),
            browser_status: 200,

            editor_path: String::from("/etc/wmos-release.toml"),
            editor_lines: vec![
                String::from("[release]"),
                String::from("version = \"92.0.0\""),
                String::from("arch = [\"x86_64\", \"aarch64\"]"),
                String::from("uefi_ca = \"Microsoft Third-Party UEFI CA\""),
            ],
            editor_dirty: false,

            calc_expr: String::from("(128 + 128) * 4"),
            calc_result: String::from("1024"),
            calc_tape: vec![
                (String::from("64 * 16"), String::from("1024")),
                (String::from("4096 / 8"), String::from("512")),
                (String::from("(128 + 128) * 4"), String::from("1024")),
            ],

            calendar_year: 2026,
            calendar_month: 5,
            calendar_day: 15,
            calendar_events: vec![
                CalEventItem {
                    day: 15,
                    time: String::from("09:30"),
                    title: String::from("UEFI CA Signing Review"),
                },
                CalEventItem {
                    day: 15,
                    time: String::from("14:00"),
                    title: String::from("ARM64 24-App Parity Demo"),
                },
                CalEventItem {
                    day: 18,
                    time: String::from("11:00"),
                    title: String::from("TPM2 PCR7 Policy Audit"),
                },
            ],

            notes_list: vec![
                NoteDocument {
                    title: String::from("v83 Architecture Plan"),
                    body: String::from("Unify 24 Liquid Glass apps in wmos-core for x86_64 and ARM64."),
                    pinned: true,
                },
                NoteDocument {
                    title: String::from("SBAT Generation Policy"),
                    body: String::from("Maintain sbat,1 and wmos,1 metadata inside PE32+ .sbat section."),
                    pinned: false,
                },
            ],
            notes_selected: 0,

            settings_wifi: true,
            settings_bt: true,
            settings_stage_mgr: true,
            settings_volume_permille: 780,
            settings_brightness_permille: 840,

            store_catalog: vec![
                StorePackage {
                    id: String::from("org.wmos.logicpro"),
                    title: String::from("Logic Audio Studio"),
                    version: String::from("4.2.0"),
                    size_mib: 84,
                    installed: true,
                    rating_permille: 980,
                },
                StorePackage {
                    id: String::from("org.wmos.xcode"),
                    title: String::from("WMOS Rust SDK"),
                    version: String::from("1.86.0"),
                    size_mib: 142,
                    installed: false,
                    rating_permille: 990,
                },
                StorePackage {
                    id: String::from("org.wmos.pixelpro"),
                    title: String::from("Pixel Vector Pro"),
                    version: String::from("2.4.1"),
                    size_mib: 62,
                    installed: false,
                    rating_permille: 950,
                },
            ],

            media_tracks: vec![
                MediaTrack {
                    title: String::from("Sequoia Twilight"),
                    artist: String::from("WMOS Acoustic Lab"),
                    duration_sec: 218,
                    bpm: 118,
                },
                MediaTrack {
                    title: String::from("Silicon Horizon"),
                    artist: String::from("AArch64 Ensemble"),
                    duration_sec: 194,
                    bpm: 126,
                },
                MediaTrack {
                    title: String::from("Liquid Refraction"),
                    artist: String::from("Tahoe Synth"),
                    duration_sec: 245,
                    bpm: 104,
                },
            ],
            media_active: 0,
            media_playing: true,
            media_eq_bars: [62, 84, 96, 74, 88, 68, 92, 54],

            photos_gallery: vec![
                PhotoAsset {
                    title: String::from("Yosemite Dawn"),
                    resolution: "3840x2160",
                    iso: 100,
                    color_rgb: 0x38BDF8,
                    favorite: true,
                },
                PhotoAsset {
                    title: String::from("Tahoe Alpine"),
                    resolution: "4032x3024",
                    iso: 64,
                    color_rgb: 0x6366F1,
                    favorite: true,
                },
                PhotoAsset {
                    title: String::from("Golden Gate Fog"),
                    resolution: "3840x2160",
                    iso: 200,
                    color_rgb: 0xFB7185,
                    favorite: false,
                },
                PhotoAsset {
                    title: String::from("Redwood Canopy"),
                    resolution: "4032x3024",
                    iso: 125,
                    color_rgb: 0x10B981,
                    favorite: false,
                },
                PhotoAsset {
                    title: String::from("Big Sur Coast"),
                    resolution: "3840x2160",
                    iso: 80,
                    color_rgb: 0x0EA5E9,
                    favorite: true,
                },
                PhotoAsset {
                    title: String::from("Mojave Dusk"),
                    resolution: "3840x2160",
                    iso: 160,
                    color_rgb: 0xF59E0B,
                    favorite: false,
                },
            ],
            photos_selected: 0,

            pdf_title: String::from("WMOS_v83_UEFI_Architecture.pdf"),
            pdf_page: 1,
            pdf_total_pages: 18,
            pdf_zoom_pct: 125,
            pdf_annotations: vec![
                (1, String::from("Verified PE32+ Authenticode SHA-256 layout")),
                (4, String::from("TPM2 PCR0..7 Secure Boot chain validated")),
            ],

            mail_inbox: vec![
                MailEntry {
                    peer: String::from("uefi-ca@microsoft.com"),
                    subject: String::from("SHIM/UEFI Submission Dossier Accepted"),
                    snippet: String::from("SBAT generation 1 and W^X section audit passed."),
                    unread: true,
                },
                MailEntry {
                    peer: String::from("kernel-team@wmos.io"),
                    subject: String::from("ARM64 24-App Liquid Glass Unification"),
                    snippet: String::from("All 72 app x form-factor scenes render cleanly."),
                    unread: false,
                },
            ],
            mail_sent: vec![MailEntry {
                peer: String::from("release@wmos.io"),
                subject: String::from("v92.0.0 Candidate Ready"),
                snippet: String::from("Dual-arch coretest green."),
                unread: false,
            }],

            contacts_dir: vec![
                ContactCard {
                    name: String::from("Lin Mei"),
                    role: String::from("Principal Kernel Architect"),
                    email: String::from("lin.mei@wmos.io"),
                    vip: true,
                },
                ContactCard {
                    name: String::from("Alex Chen"),
                    role: String::from("UEFI Security Lead"),
                    email: String::from("alex.chen@wmos.io"),
                    vip: true,
                },
                ContactCard {
                    name: String::from("Sara Park"),
                    role: String::from("Human Interface Designer"),
                    email: String::from("sara.park@wmos.io"),
                    vip: false,
                },
            ],

            weather_city: String::from("Cupertino"),
            weather_temp_c: 22,
            weather_humidity_pct: 54,
            weather_aqi: 28,
            weather_condition: "Clear Sky",
            weather_forecast: build_city_forecast(22),

            maps_region: String::from("Silicon Valley Bay Grid"),
            maps_zoom: 13,
            maps_waypoints: vec![
                MapWaypoint {
                    label: String::from("Infinite Loop"),
                    grid_x: 3,
                    grid_y: 2,
                    color_rgb: 0x10B981,
                },
                MapWaypoint {
                    label: String::from("ARM64 Silicon Lab"),
                    grid_x: 6,
                    grid_y: 4,
                    color_rgb: 0x38BDF8,
                },
            ],

            chat_threads: vec![
                ChatThread {
                    peer: String::from("Core Build Bot"),
                    status: "Online",
                    messages: vec![
                        ChatMessage {
                            outbound: false,
                            text: String::from("aarch64 + x86_64 rmeta checks passed."),
                        },
                        ChatMessage {
                            outbound: true,
                            text: String::from("Deploying 24-app Liquid Glass bundle."),
                        },
                    ],
                },
                ChatThread {
                    peer: String::from("Security Ops"),
                    status: "Verified",
                    messages: vec![ChatMessage {
                        outbound: false,
                        text: String::from("PCR7 db + sbat policy active."),
                    }],
                },
            ],
            chat_active_thread: 0,

            voice_memos: vec![
                VoiceMemoClip {
                    title: String::from("Kernel Standup Notes"),
                    duration_sec: 84,
                    db_bars: [35, 62, 78, 91, 64, 52, 86, 94, 70, 58, 76, 44],
                },
                VoiceMemoClip {
                    title: String::from("UI Design Critique"),
                    duration_sec: 126,
                    db_bars: [28, 48, 72, 66, 84, 90, 60, 42, 78, 82, 54, 38],
                },
            ],
            voice_recording: false,

            home_devices: vec![
                IotRoomDevice {
                    room: String::from("Studio"),
                    device: String::from("Key Light"),
                    protocol: "Matter 1.3",
                    active: true,
                    level_permille: 850,
                },
                IotRoomDevice {
                    room: String::from("Living Room"),
                    device: String::from("Climate HVAC"),
                    protocol: "Thread",
                    active: true,
                    level_permille: 680,
                },
                IotRoomDevice {
                    room: String::from("Entry"),
                    device: String::from("Smart Deadbolt"),
                    protocol: "HomeKit",
                    active: true,
                    level_permille: 1000,
                },
                IotRoomDevice {
                    room: String::from("Server Rack"),
                    device: String::from("UPS Telemetry"),
                    protocol: "Matter 1.3",
                    active: false,
                    level_permille: 420,
                },
            ],

            activity_cpu_permille: 185,
            activity_mem_used_mib: 312,
            activity_mem_total_mib: 2048,
            activity_procs: vec![
                ProcEntry {
                    pid: 1,
                    name: String::from("wmos-init"),
                    cpu_permille: 12,
                    mem_mib: 24,
                },
                ProcEntry {
                    pid: 14,
                    name: String::from("liquid-compositor"),
                    cpu_permille: 94,
                    mem_mib: 128,
                },
                ProcEntry {
                    pid: 27,
                    name: String::from("virtio-netd"),
                    cpu_permille: 38,
                    mem_mib: 42,
                },
                ProcEntry {
                    pid: 41,
                    name: String::from("pinyin-imed"),
                    cpu_permille: 21,
                    mem_mib: 36,
                },
            ],

            disk_volumes: vec![
                DiskVolume {
                    device: String::from("nvme0n1p1"),
                    mount: String::from("/boot/efi"),
                    fs_type: "FAT32 ESP",
                    used_mib: 68,
                    total_mib: 512,
                    verified: true,
                },
                DiskVolume {
                    device: String::from("nvme0n1p2"),
                    mount: String::from("/"),
                    fs_type: "ext4 CoW",
                    used_mib: 6144,
                    total_mib: 16384,
                    verified: true,
                },
                DiskVolume {
                    device: String::from("vda1"),
                    mount: String::from("/data"),
                    fs_type: "exFAT",
                    used_mib: 2048,
                    total_mib: 8192,
                    verified: true,
                },
            ],

            archive_name: String::from("wmos-v83-sdk.tar"),
            archive_format: "POSIX USTAR",
            archive_members: vec![
                ArchiveMember {
                    path: String::from("include/wmos_syscall.h"),
                    raw_bytes: 14_336,
                    packed_bytes: 4_820,
                },
                ArchiveMember {
                    path: String::from("lib/libwmos_core.rlib"),
                    raw_bytes: 196_608,
                    packed_bytes: 78_400,
                },
                ArchiveMember {
                    path: String::from("efi/BOOTAA64.EFI"),
                    raw_bytes: 253_952,
                    packed_bytes: 112_640,
                },
            ],
            archive_extracted_runs: 1,

            timemachine_target: String::from("nvme0n1p3:/Backups.backupdb"),
            timemachine_snapshots: vec![
                CowSnapshot {
                    tag: String::from("snap-v82-gold"),
                    timestamp: String::from("2026-05-14 22:00"),
                    delta_mib: 148,
                    verified: true,
                },
                CowSnapshot {
                    tag: String::from("snap-v83-pre"),
                    timestamp: String::from("2026-05-15 08:30"),
                    delta_mib: 64,
                    verified: true,
                },
            ],

            paint_tool: String::from("VectorBrush"),
            paint_color_rgb: 0x38BDF8,
            paint_brush_px: 8,
            paint_palette: [0x38BDF8, 0xFA233B, 0x34D399, 0xFBBF24, 0xA855F7, 0xF8FAFC],
            paint_layers: vec![
                PaintLayer {
                    name: String::from("Background Glass"),
                    opacity_permille: 1000,
                    strokes: 14,
                    visible: true,
                },
                PaintLayer {
                    name: String::from("Icon Vector Ink"),
                    opacity_permille: 920,
                    strokes: 38,
                    visible: true,
                },
            ],
        }
    }

    /// Focuses `app` and moves it to index `0` of the MRU open-window list.
    pub fn open_app(&mut self, app: UnifiedAppId) {
        self.active_app = app;
        if let Some(pos) = self.open_mru.iter().position(|&x| x == app) {
            self.open_mru.remove(pos);
        }
        self.open_mru.insert(0, app);
    }

    /// Closes `app` from the MRU list while preserving at least one active window.
    pub fn close_app(&mut self, app: UnifiedAppId) {
        if self.open_mru.len() > 1 {
            if let Some(pos) = self.open_mru.iter().position(|&x| x == app) {
                self.open_mru.remove(pos);
            }
        }
        if self.active_app == app {
            self.active_app = self.open_mru.first().copied().unwrap_or(UnifiedAppId::Finder);
        }
    }

    /// Executes an interactive domain command across any of the 24 applications.
    pub fn dispatch_command(&mut self, cmd: &str) -> Result<String, &'static str> {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return Err("empty command");
        }
        let (head, rest) = split_first_word(trimmed);

        if head.eq_ignore_ascii_case("open") || head.eq_ignore_ascii_case("app") {
            let (sub, arg) = split_first_word(rest);
            let target = if head.eq_ignore_ascii_case("app") && sub.eq_ignore_ascii_case("open") {
                arg
            } else if head.eq_ignore_ascii_case("app") && sub.eq_ignore_ascii_case("close") {
                let id = UnifiedAppId::from_slug(arg).ok_or("unknown app slug")?;
                self.close_app(id);
                return Ok(format!("closed {}", id.descriptor().slug));
            } else {
                rest
            };
            let id = UnifiedAppId::from_slug(target).ok_or("unknown app slug")?;
            self.open_app(id);
            return Ok(format!("opened {} ({})", id.descriptor().title_en, id.descriptor().slug));
        }

        if head.eq_ignore_ascii_case("form") {
            if rest.eq_ignore_ascii_case("desktop") {
                self.form_factor = UnifiedFormFactor::Desktop;
            } else if rest.eq_ignore_ascii_case("tablet") {
                self.form_factor = UnifiedFormFactor::Tablet;
            } else if rest.eq_ignore_ascii_case("phone") {
                self.form_factor = UnifiedFormFactor::Phone;
            } else {
                return Err("unknown form factor");
            }
            return Ok(format!("form={}", self.form_factor.as_str()));
        }

        if head.eq_ignore_ascii_case("finder") {
            let (sub, arg) = split_first_word(rest);
            if sub.eq_ignore_ascii_case("cd") && !arg.is_empty() {
                self.finder_cwd = String::from(arg);
                self.open_app(UnifiedAppId::Finder);
                return Ok(format!("finder cwd={}", self.finder_cwd));
            } else if sub.eq_ignore_ascii_case("touch") && !arg.is_empty() {
                self.finder_entries.push(FinderEntry {
                    name: String::from(arg),
                    kind: "File",
                    size_kib: 4,
                });
                self.open_app(UnifiedAppId::Finder);
                return Ok(format!("finder entries={}", self.finder_entries.len()));
            }
            return Err("usage: finder cd <path> | finder touch <name>");
        }

        if head.eq_ignore_ascii_case("term") || head.eq_ignore_ascii_case("terminal") {
            let (sub, arg) = split_first_word(rest);
            if sub.eq_ignore_ascii_case("clear") {
                self.terminal_lines.clear();
                self.terminal_lines.push(String::from("$ clear [ok]"));
                return Ok(String::from("terminal cleared"));
            }
            let line = if sub.eq_ignore_ascii_case("exec") { arg } else { rest };
            if line.is_empty() {
                return Err("usage: term exec <cmd>");
            }
            self.terminal_lines.push(format!("$ {}", line));
            self.open_app(UnifiedAppId::Terminal);
            return Ok(format!("term lines={}", self.terminal_lines.len()));
        }

        if head.eq_ignore_ascii_case("browser") {
            let (sub, arg) = split_first_word(rest);
            let url = if sub.eq_ignore_ascii_case("open") { arg } else { rest };
            if url.is_empty() {
                return Err("usage: browser open <url>");
            }
            self.browser_url = String::from(url);
            self.browser_title = format!("WMOS Safari - {}", url);
            self.browser_status = 200;
            self.open_app(UnifiedAppId::Browser);
            return Ok(format!("browser 200 {}", self.browser_url));
        }

        if head.eq_ignore_ascii_case("edit") || head.eq_ignore_ascii_case("textedit") {
            let (sub, arg) = split_first_word(rest);
            if sub.eq_ignore_ascii_case("append") && !arg.is_empty() {
                self.editor_lines.push(String::from(arg));
                self.editor_dirty = true;
                self.open_app(UnifiedAppId::TextEdit);
                return Ok(format!("editor lines={} dirty=true", self.editor_lines.len()));
            } else if sub.eq_ignore_ascii_case("save") {
                self.editor_dirty = false;
                return Ok(format!("editor saved {}", self.editor_path));
            }
            return Err("usage: edit append <line> | edit save");
        }

        if head.eq_ignore_ascii_case("calc") {
            let (sub, arg) = split_first_word(rest);
            let expr = if sub.eq_ignore_ascii_case("eval") { arg } else { rest };
            if expr.is_empty() {
                return Err("usage: calc eval <expr>");
            }
            let val = eval_simple_int_expr(expr)?;
            let val_s = format!("{}", val);
            self.calc_expr = String::from(expr);
            self.calc_result = val_s.clone();
            self.calc_tape.push((String::from(expr), val_s.clone()));
            self.open_app(UnifiedAppId::Calculator);
            return Ok(val_s);
        }

        if head.eq_ignore_ascii_case("calendar") {
            let (sub, arg) = split_first_word(rest);
            if sub.eq_ignore_ascii_case("add") && !arg.is_empty() {
                let (day_tok, title_rest) = split_first_word(arg);
                let (day, title) = match parse_u32_ascii(day_tok) {
                    Some(d) if (1..=31).contains(&d) && !title_rest.is_empty() => {
                        (d as u8, title_rest)
                    }
                    _ => (self.calendar_day, arg),
                };
                self.calendar_events.push(CalEventItem {
                    day,
                    time: String::from("16:00"),
                    title: String::from(title),
                });
                self.open_app(UnifiedAppId::Calendar);
                return Ok(format!("calendar events={}", self.calendar_events.len()));
            }
            return Err("usage: calendar add [day] <title>");
        }

        if head.eq_ignore_ascii_case("notes") {
            let (sub, arg) = split_first_word(rest);
            if sub.eq_ignore_ascii_case("add") && !arg.is_empty() {
                self.notes_list.push(NoteDocument {
                    title: String::from(arg),
                    body: format!("Note captured via unified suite: {}", arg),
                    pinned: false,
                });
                self.notes_selected = self.notes_list.len() - 1;
                self.open_app(UnifiedAppId::Notes);
                return Ok(format!("notes count={}", self.notes_list.len()));
            }
            return Err("usage: notes add <title>");
        }

        if head.eq_ignore_ascii_case("settings") {
            let (sub, arg) = split_first_word(rest);
            if sub.eq_ignore_ascii_case("toggle") {
                if arg.eq_ignore_ascii_case("wifi") {
                    self.settings_wifi = !self.settings_wifi;
                    return Ok(format!("wifi={}", self.settings_wifi));
                } else if arg.eq_ignore_ascii_case("bt") {
                    self.settings_bt = !self.settings_bt;
                    return Ok(format!("bt={}", self.settings_bt));
                } else if arg.eq_ignore_ascii_case("dark") {
                    self.dark_mode = !self.dark_mode;
                    return Ok(format!("dark_mode={}", self.dark_mode));
                } else if arg.eq_ignore_ascii_case("stage") {
                    self.settings_stage_mgr = !self.settings_stage_mgr;
                    return Ok(format!("stage_manager={}", self.settings_stage_mgr));
                }
            } else if sub.eq_ignore_ascii_case("volume") {
                let pct = parse_u32_ascii(arg).ok_or("invalid volume")?.min(100) as u16;
                self.settings_volume_permille = pct * 10;
                return Ok(format!("volume={}%", pct));
            }
            return Err("usage: settings toggle <wifi|bt|dark|stage> | settings volume <0..100>");
        }

        if head.eq_ignore_ascii_case("store") {
            let (sub, arg) = split_first_word(rest);
            if sub.eq_ignore_ascii_case("install") && !arg.is_empty() {
                self.open_app(UnifiedAppId::AppStore);
                for pkg in &mut self.store_catalog {
                    if pkg.id.eq_ignore_ascii_case(arg) || pkg.title.eq_ignore_ascii_case(arg) {
                        pkg.installed = true;
                        return Ok(format!("installed {}", pkg.id));
                    }
                }
                self.store_catalog.push(StorePackage {
                    id: String::from(arg),
                    title: String::from(arg),
                    version: String::from("1.0.0"),
                    size_mib: 48,
                    installed: true,
                    rating_permille: 960,
                });
                return Ok(format!("installed {}", arg));
            } else if sub.eq_ignore_ascii_case("remove") && !arg.is_empty() {
                for pkg in &mut self.store_catalog {
                    if pkg.id.eq_ignore_ascii_case(arg) {
                        pkg.installed = false;
                        return Ok(format!("removed {}", pkg.id));
                    }
                }
                return Err("package not found");
            }
            return Err("usage: store install <pkg_id> | store remove <pkg_id>");
        }

        if head.eq_ignore_ascii_case("media") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::MediaPlayer);
            if sub.eq_ignore_ascii_case("play") {
                if !arg.is_empty() {
                    if let Some(idx) = parse_u32_ascii(arg) {
                        if !self.media_tracks.is_empty() {
                            self.media_active = (idx as usize) % self.media_tracks.len();
                        }
                    }
                }
                self.media_playing = true;
                return Ok(format!(
                    "playing {}",
                    self.media_tracks[self.media_active].title
                ));
            } else if sub.eq_ignore_ascii_case("pause") {
                self.media_playing = false;
                return Ok(String::from("media paused"));
            } else if sub.eq_ignore_ascii_case("next") {
                if !self.media_tracks.is_empty() {
                    self.media_active = (self.media_active + 1) % self.media_tracks.len();
                }
                return Ok(format!(
                    "track {}",
                    self.media_tracks[self.media_active].title
                ));
            }
            return Err("usage: media play [idx] | media pause | media next");
        }

        if head.eq_ignore_ascii_case("photos") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::Photos);
            if sub.eq_ignore_ascii_case("select") {
                let idx = parse_u32_ascii(arg).ok_or("invalid photo index")? as usize;
                if self.photos_gallery.is_empty() {
                    return Err("empty gallery");
                }
                self.photos_selected = idx % self.photos_gallery.len();
                return Ok(format!(
                    "photo selected {}",
                    self.photos_gallery[self.photos_selected].title
                ));
            } else if sub.eq_ignore_ascii_case("fav") {
                if let Some(item) = self.photos_gallery.get_mut(self.photos_selected) {
                    item.favorite = !item.favorite;
                    return Ok(format!("photo {} fav={}", item.title, item.favorite));
                }
            }
            return Err("usage: photos select <idx> | photos fav");
        }

        if head.eq_ignore_ascii_case("pdf") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::PreviewPdf);
            if sub.eq_ignore_ascii_case("page") {
                let pg = parse_u32_ascii(arg).ok_or("invalid pdf page")? as usize;
                self.pdf_page = pg.clamp(1, self.pdf_total_pages.max(1));
                return Ok(format!("pdf page {}/{}", self.pdf_page, self.pdf_total_pages));
            } else if sub.eq_ignore_ascii_case("zoom") {
                let z = parse_u32_ascii(arg).ok_or("invalid zoom")?.clamp(50, 400) as u16;
                self.pdf_zoom_pct = z;
                return Ok(format!("pdf zoom {}%", self.pdf_zoom_pct));
            } else if sub.eq_ignore_ascii_case("annotate") && !arg.is_empty() {
                self.pdf_annotations.push((self.pdf_page, String::from(arg)));
                return Ok(format!("pdf annotations={}", self.pdf_annotations.len()));
            }
            return Err("usage: pdf page <n> | pdf zoom <pct> | pdf annotate <text>");
        }

        if head.eq_ignore_ascii_case("mail") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::Mail);
            if sub.eq_ignore_ascii_case("send") && !arg.is_empty() {
                let (to_addr, subj_raw) = split_first_word(arg);
                let subject = if subj_raw.is_empty() {
                    "WMOS Notification"
                } else {
                    subj_raw
                };
                self.mail_sent.push(MailEntry {
                    peer: String::from(to_addr),
                    subject: String::from(subject),
                    snippet: format!("Queued via Unified Mail to {}", to_addr),
                    unread: false,
                });
                return Ok(format!("mail queued to={} sent={}", to_addr, self.mail_sent.len()));
            } else if sub.eq_ignore_ascii_case("read") {
                let idx = parse_u32_ascii(arg).unwrap_or(0) as usize;
                if let Some(msg) = self.mail_inbox.get_mut(idx) {
                    msg.unread = false;
                    return Ok(format!("mail read {}", msg.subject));
                }
            }
            return Err("usage: mail send <to> <subject> | mail read <idx>");
        }

        if head.eq_ignore_ascii_case("contacts") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::Contacts);
            if sub.eq_ignore_ascii_case("add") && !arg.is_empty() {
                let (name, email_raw) = split_first_word(arg);
                let email = if email_raw.is_empty() {
                    format!("{}@wmos.io", name.to_ascii_lowercase())
                } else {
                    String::from(email_raw)
                };
                self.contacts_dir.push(ContactCard {
                    name: String::from(name),
                    role: String::from("Partner Engineer"),
                    email,
                    vip: false,
                });
                return Ok(format!("contacts total={}", self.contacts_dir.len()));
            }
            return Err("usage: contacts add <name> [email]");
        }

        if head.eq_ignore_ascii_case("weather") {
            let (sub, arg) = split_first_word(rest);
            let city = if sub.eq_ignore_ascii_case("city") { arg } else { rest };
            if city.is_empty() {
                return Err("usage: weather city <name>");
            }
            let hash = deterministic_str_hash(city);
            let base_temp = 12i16 + ((hash % 18) as i16);
            self.weather_city = String::from(city);
            self.weather_temp_c = base_temp;
            self.weather_humidity_pct = (38 + (hash % 45)) as u8;
            self.weather_aqi = (18 + (hash % 50)) as u16;
            self.weather_condition = match hash % 4 {
                0 => "Clear Sky",
                1 => "Partly Sunny",
                2 => "Coastal Breeze",
                _ => "Light Showers",
            };
            self.weather_forecast = build_city_forecast(base_temp);
            self.open_app(UnifiedAppId::Weather);
            return Ok(format!(
                "weather city={} temp={}C",
                self.weather_city, self.weather_temp_c
            ));
        }

        if head.eq_ignore_ascii_case("maps") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::Maps);
            if sub.eq_ignore_ascii_case("pin") && !arg.is_empty() {
                let h = deterministic_str_hash(arg);
                self.maps_waypoints.push(MapWaypoint {
                    label: String::from(arg),
                    grid_x: ((h % 8) + 1) as u8,
                    grid_y: (((h >> 4) % 5) + 1) as u8,
                    color_rgb: 0xF43F5E,
                });
                return Ok(format!("maps pins={}", self.maps_waypoints.len()));
            } else if sub.eq_ignore_ascii_case("zoom") {
                let z = parse_u32_ascii(arg).ok_or("invalid zoom")?.clamp(1, 20) as u8;
                self.maps_zoom = z;
                return Ok(format!("maps zoom={}", self.maps_zoom));
            }
            return Err("usage: maps pin <label> | maps zoom <1..20>");
        }

        if head.eq_ignore_ascii_case("chat") || head.eq_ignore_ascii_case("messages") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::MessagesChat);
            if sub.eq_ignore_ascii_case("send") && !arg.is_empty() {
                if self.chat_threads.is_empty() {
                    self.chat_threads.push(ChatThread {
                        peer: String::from("General"),
                        status: "Online",
                        messages: Vec::new(),
                    });
                }
                let idx = self.chat_active_thread.min(self.chat_threads.len() - 1);
                self.chat_threads[idx].messages.push(ChatMessage {
                    outbound: true,
                    text: String::from(arg),
                });
                return Ok(format!(
                    "chat sent msgs={}",
                    self.chat_threads[idx].messages.len()
                ));
            }
            return Err("usage: chat send <message>");
        }

        if head.eq_ignore_ascii_case("memo") || head.eq_ignore_ascii_case("voicememos") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::VoiceMemos);
            if sub.eq_ignore_ascii_case("record") && !arg.is_empty() {
                let h = deterministic_str_hash(arg);
                let mut bars = [0u8; 12];
                let mut idx = 0usize;
                while idx < 12 {
                    bars[idx] = (30 + ((h.wrapping_shr((idx * 2) as u32) ^ (idx as u32 * 19)) % 68))
                        as u8;
                    idx += 1;
                }
                self.voice_memos.push(VoiceMemoClip {
                    title: String::from(arg),
                    duration_sec: (45 + (h % 95)) as u16,
                    db_bars: bars,
                });
                self.voice_recording = true;
                return Ok(format!("memo recorded count={}", self.voice_memos.len()));
            } else if sub.eq_ignore_ascii_case("stop") {
                self.voice_recording = false;
                return Ok(String::from("memo recording stopped"));
            }
            return Err("usage: memo record <title> | memo stop");
        }

        if head.eq_ignore_ascii_case("home") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::HomeIot);
            if sub.eq_ignore_ascii_case("toggle") && !arg.is_empty() {
                if let Some(idx) = parse_u32_ascii(arg) {
                    if let Some(dev) = self.home_devices.get_mut(idx as usize) {
                        dev.active = !dev.active;
                        return Ok(format!("home {} active={}", dev.device, dev.active));
                    }
                }
                for dev in &mut self.home_devices {
                    if dev.device.eq_ignore_ascii_case(arg) || dev.room.eq_ignore_ascii_case(arg) {
                        dev.active = !dev.active;
                        return Ok(format!("home {} active={}", dev.device, dev.active));
                    }
                }
                return Err("iot device not found");
            }
            return Err("usage: home toggle <index_or_room>");
        }

        if head.eq_ignore_ascii_case("activity") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::ActivityMonitor);
            if sub.eq_ignore_ascii_case("sample") {
                let load = parse_u32_ascii(arg).unwrap_or(240).min(1000) as u16;
                self.activity_cpu_permille = load;
                return Ok(format!("activity cpu_permille={}", load));
            }
            return Err("usage: activity sample <0..1000>");
        }

        if head.eq_ignore_ascii_case("disk") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::DiskUtility);
            if sub.eq_ignore_ascii_case("verify") {
                let idx = parse_u32_ascii(arg).unwrap_or(0) as usize;
                if let Some(vol) = self.disk_volumes.get_mut(idx) {
                    vol.verified = true;
                    return Ok(format!("disk verified {}", vol.device));
                }
                return Err("volume index out of range");
            }
            return Err("usage: disk verify [idx]");
        }

        if head.eq_ignore_ascii_case("archive") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::ArchiveUtility);
            if sub.eq_ignore_ascii_case("extract") {
                self.archive_extracted_runs = self.archive_extracted_runs.saturating_add(1);
                return Ok(format!(
                    "extracted {} files={}",
                    self.archive_name,
                    self.archive_members.len()
                ));
            } else if sub.eq_ignore_ascii_case("add") && !arg.is_empty() {
                self.archive_members.push(ArchiveMember {
                    path: String::from(arg),
                    raw_bytes: 8_192,
                    packed_bytes: 3_200,
                });
                return Ok(format!("archive members={}", self.archive_members.len()));
            }
            return Err("usage: archive extract | archive add <path>");
        }

        if head.eq_ignore_ascii_case("timemachine") || head.eq_ignore_ascii_case("backup") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::TimeMachine);
            if sub.eq_ignore_ascii_case("snapshot") {
                let tag = if arg.is_empty() { "snap-manual" } else { arg };
                self.timemachine_snapshots.push(CowSnapshot {
                    tag: String::from(tag),
                    timestamp: String::from("2026-05-15 12:00"),
                    delta_mib: 32,
                    verified: true,
                });
                return Ok(format!(
                    "timemachine snapshots={}",
                    self.timemachine_snapshots.len()
                ));
            }
            return Err("usage: timemachine snapshot <tag>");
        }

        if head.eq_ignore_ascii_case("paint") {
            let (sub, arg) = split_first_word(rest);
            self.open_app(UnifiedAppId::PaintStudio);
            if sub.eq_ignore_ascii_case("tool") && !arg.is_empty() {
                self.paint_tool = String::from(arg);
                return Ok(format!("paint tool={}", self.paint_tool));
            } else if sub.eq_ignore_ascii_case("stroke") {
                if let Some(layer) = self.paint_layers.last_mut() {
                    layer.strokes = layer.strokes.saturating_add(1);
                    return Ok(format!("paint strokes={}", layer.strokes));
                }
            } else if sub.eq_ignore_ascii_case("layer") && !arg.is_empty() {
                self.paint_layers.push(PaintLayer {
                    name: String::from(arg),
                    opacity_permille: 1000,
                    strokes: 1,
                    visible: true,
                });
                return Ok(format!("paint layers={}", self.paint_layers.len()));
            }
            return Err("usage: paint tool <name> | paint stroke | paint layer <name>");
        }

        Err("unrecognized unified suite command")
    }

    /// Emits a bounds-checked, concentric-radius Apple Liquid Glass draw command list
    /// tailored to `app` and `form` inside `viewport`.
    pub fn emit_app_scene(
        &self,
        app: UnifiedAppId,
        form: UnifiedFormFactor,
        viewport: UnifiedRect,
        dark_mode: bool,
    ) -> Vec<UnifiedDrawCmd> {
        if viewport.w < 12 || viewport.h < 12 {
            return Vec::new();
        }
        let theme = SceneTheme::for_mode(dark_mode, app.descriptor().accent_rgb);
        let mut sb = SceneBuilder::new(viewport);

        match form {
            UnifiedFormFactor::Desktop => self.emit_desktop_frame(&mut sb, app, &theme),
            UnifiedFormFactor::Tablet => self.emit_tablet_frame(&mut sb, app, &theme),
            UnifiedFormFactor::Phone => self.emit_phone_frame(&mut sb, app, &theme),
        }

        sb.finish()
    }

    fn emit_desktop_frame(&self, sb: &mut SceneBuilder, app: UnifiedAppId, theme: &SceneTheme) {
        let vp = sb.viewport;
        let desc = app.descriptor();
        let outer_r = 14usize.min(vp.w / 6).min(vp.h / 6).max(3);
        sb.panel(vp, outer_r, theme.window_fill, theme.window_border);

        let tb_h = 26usize.min(vp.h / 4).max(16);
        let tb_rect = UnifiedRect::new(vp.x + 2, vp.y + 2, vp.w.saturating_sub(4), tb_h);
        sb.panel(
            tb_rect,
            outer_r.saturating_sub(2).max(2),
            theme.header_fill,
            0x0000_0000,
        );
        sb.divider(
            vp.x + 2,
            vp.y + 2 + tb_h,
            vp.w.saturating_sub(4),
            true,
            theme.divider,
        );

        // Traffic light swatches + app title + category accent pill
        if vp.w >= 120 && tb_h >= 16 {
            let cy = vp.y + 2 + tb_h.saturating_sub(8) / 2;
            sb.swatch(UnifiedRect::new(vp.x + 10, cy, 7, 7), 0xFFFF_5F57);
            sb.swatch(UnifiedRect::new(vp.x + 21, cy, 7, 7), 0xFFFE_BC2E);
            sb.swatch(UnifiedRect::new(vp.x + 32, cy, 7, 7), 0xFF28_C840);
            sb.text(
                vp.x + 48,
                cy,
                theme.fg_primary,
                true,
                format!("{}  {}", desc.title_en, desc.title_zh),
            );
        }
        if vp.w >= 230 && tb_h >= 18 {
            let pill_w = 82usize.min(vp.w / 3);
            let pill_rect = UnifiedRect::new(
                vp.right().saturating_sub(pill_w + 10),
                vp.y + 5,
                pill_w,
                tb_h.saturating_sub(6).max(12),
            );
            sb.pill(pill_rect, theme.accent_fill, String::from(desc.slug));
        }

        let body_y = vp.y + tb_h + 5;
        let body_h = vp.bottom().saturating_sub(body_y + 4);
        if body_h < 16 || vp.w < 24 {
            return;
        }

        if vp.w >= 210 {
            let sb_w = (vp.w * 27 / 100).clamp(64, 148);
            let sb_rect = UnifiedRect::new(vp.x + 4, body_y, sb_w, body_h);
            let inner_r = outer_r.saturating_sub(4).max(3);
            sb.panel(sb_rect, inner_r, theme.sidebar_fill, theme.card_border);
            sb.divider(
                sb_rect.right() + 2,
                body_y,
                body_h,
                false,
                theme.divider,
            );
            self.emit_sidebar_items(sb, app, sb_rect, theme);

            let content_x = sb_rect.right() + 6;
            let content_w = vp.right().saturating_sub(content_x + 4);
            let content_rect = UnifiedRect::new(content_x, body_y, content_w, body_h);
            self.emit_app_body(sb, app, UnifiedFormFactor::Desktop, content_rect, outer_r, theme);
        } else {
            let content_rect = UnifiedRect::new(vp.x + 4, body_y, vp.w.saturating_sub(8), body_h);
            self.emit_app_body(sb, app, UnifiedFormFactor::Desktop, content_rect, outer_r, theme);
        }
    }

    fn emit_tablet_frame(&self, sb: &mut SceneBuilder, app: UnifiedAppId, theme: &SceneTheme) {
        let vp = sb.viewport;
        let desc = app.descriptor();
        let outer_r = 12usize.min(vp.w / 6).min(vp.h / 6).max(3);
        sb.panel(vp, outer_r, theme.window_fill, theme.window_border);

        // iPadOS Split View top multitasking bar
        let hdr_h = 22usize.min(vp.h / 4).max(14);
        let hdr = UnifiedRect::new(vp.x + 3, vp.y + 3, vp.w.saturating_sub(6), hdr_h);
        sb.panel(hdr, outer_r.saturating_sub(3).max(2), theme.header_fill, 0);
        sb.text(
            hdr.x + 8,
            hdr.y + hdr_h.saturating_sub(8) / 2,
            theme.fg_primary,
            true,
            format!("iPadOS Split  {}", desc.title_en),
        );
        if hdr.w >= 150 {
            let pw = 64usize;
            sb.pill(
                UnifiedRect::new(hdr.right().saturating_sub(pw + 6), hdr.y + 3, pw, hdr_h.saturating_sub(6).max(10)),
                theme.accent_fill,
                String::from(desc.title_zh),
            );
        }

        let split_y = hdr.bottom() + 4;
        let split_h = vp.bottom().saturating_sub(split_y + 4);
        if split_h < 16 || vp.w < 32 {
            return;
        }
        let inner_w = vp.w.saturating_sub(14);
        let left_w = (inner_w * 36 / 100).max(12);
        let right_w = inner_w.saturating_sub(left_w + 6);
        let left_rect = UnifiedRect::new(vp.x + 4, split_y, left_w, split_h);
        let pane_r = outer_r.saturating_sub(4).max(3);
        sb.panel(left_rect, pane_r, theme.sidebar_fill, theme.card_border);
        self.emit_sidebar_items(sb, app, left_rect, theme);

        // Split View grabber divider
        sb.divider(
            left_rect.right() + 3,
            split_y + 4,
            split_h.saturating_sub(8),
            false,
            theme.accent_solid,
        );

        if right_w >= 16 {
            let right_rect = UnifiedRect::new(left_rect.right() + 6, split_y, right_w, split_h);
            self.emit_app_body(sb, app, UnifiedFormFactor::Tablet, right_rect, outer_r, theme);
        }
    }

    fn emit_phone_frame(&self, sb: &mut SceneBuilder, app: UnifiedAppId, theme: &SceneTheme) {
        let vp = sb.viewport;
        let desc = app.descriptor();
        let outer_r = 12usize.min(vp.w / 6).min(vp.h / 6).max(3);
        sb.panel(vp, outer_r, theme.window_fill, theme.window_border);

        // Compact iOS navigation card header + Dynamic accent pill
        let nav_h = 24usize.min(vp.h / 4).max(14);
        let nav = UnifiedRect::new(vp.x + 3, vp.y + 3, vp.w.saturating_sub(6), nav_h);
        sb.panel(nav, outer_r.saturating_sub(3).max(2), theme.header_fill, 0);
        sb.text(
            nav.x + 8,
            nav.y + nav_h.saturating_sub(8) / 2,
            theme.fg_primary,
            true,
            String::from(desc.title_en),
        );
        if nav.w >= 110 {
            let pw = 52usize.min(nav.w / 3);
            sb.pill(
                UnifiedRect::new(
                    nav.right().saturating_sub(pw + 5),
                    nav.y + 3,
                    pw,
                    nav_h.saturating_sub(6).max(10),
                ),
                theme.accent_fill,
                String::from(desc.slug),
            );
        }

        let body_y = nav.bottom() + 4;
        let body_h = vp.bottom().saturating_sub(body_y + 8);
        if body_h >= 16 {
            let body_rect = UnifiedRect::new(vp.x + 4, body_y, vp.w.saturating_sub(8), body_h);
            self.emit_app_body(sb, app, UnifiedFormFactor::Phone, body_rect, outer_r, theme);
        }

        // Bottom iOS Home Indicator line
        let ind_w = (vp.w / 3).clamp(16, 72);
        sb.divider(
            vp.x + vp.w.saturating_sub(ind_w) / 2,
            vp.bottom().saturating_sub(3),
            ind_w,
            true,
            theme.fg_primary,
        );
    }

    fn emit_sidebar_items(
        &self,
        sb: &mut SceneBuilder,
        app: UnifiedAppId,
        rect: UnifiedRect,
        theme: &SceneTheme,
    ) {
        if rect.w < 24 || rect.h < 20 {
            return;
        }
        let items: [&str; 4] = match app {
            UnifiedAppId::Finder => ["Recents", "Projects", "EFI Boot", "iCloud"],
            UnifiedAppId::Terminal => ["zsh - el1", "serial0", "coretest", "ssh"],
            UnifiedAppId::Browser => ["Favorites", "Portal", "Docs", "Tab #2"],
            UnifiedAppId::TextEdit => ["release.toml", "limine.conf", "notes.md", "UTF-8"],
            UnifiedAppId::Calculator => ["Standard", "Scientific", "Fixed i64", "Tape"],
            UnifiedAppId::Calendar => ["May 2026", "Work", "Release", "Reminders"],
            UnifiedAppId::Notes => ["Pinned", "All Notes", "Kernel", "Archive"],
            UnifiedAppId::Settings => ["Wi-Fi & BT", "Appearance", "Sound", "Security"],
            UnifiedAppId::AppStore => ["Discover", "Create", "Develop", "Installed"],
            UnifiedAppId::MediaPlayer => ["Listen Now", "Playlists", "Lossless", "EQ Live"],
            UnifiedAppId::Photos => ["Library", "Favorites", "Memories", "4K RAW"],
            UnifiedAppId::PreviewPdf => ["Thumbnails", "Outline", "Highlights", "Signatures"],
            UnifiedAppId::Mail => ["Inbox", "VIP", "Sent", "Flagged"],
            UnifiedAppId::Contacts => ["All People", "Kernel VIP", "Security", "Design"],
            UnifiedAppId::Weather => ["Cupertino", "Beijing", "Tokyo", "London"],
            UnifiedAppId::Maps => ["Explore", "Transit", "Satellite", "Pinned"],
            UnifiedAppId::MessagesChat => ["Build Bot", "SecOps", "UI Team", "Alerts"],
            UnifiedAppId::VoiceMemos => ["All Clips", "Standups", "48kHz PCM", "Favorites"],
            UnifiedAppId::HomeIot => ["Studio", "Living", "Entry", "Rack"],
            UnifiedAppId::ActivityMonitor => ["CPU Load", "Memory", "Energy", "Network"],
            UnifiedAppId::DiskUtility => ["Internal", "nvme0n1p1", "nvme0n1p2", "vda1"],
            UnifiedAppId::ArchiveUtility => ["USTAR Tar", "ZIP64", "Verify", "Queue"],
            UnifiedAppId::TimeMachine => ["Snapshots", "NVMe Pool", "Schedule", "Restore"],
            UnifiedAppId::PaintStudio => ["Layers", "Brushes", "Vector", "Swatches"],
        };

        let mut y = rect.y + 6;
        let step = 18usize;
        for (idx, &label) in items.iter().enumerate() {
            if y + 14 > rect.bottom().saturating_sub(2) {
                break;
            }
            if idx == 0 {
                sb.pill(
                    UnifiedRect::new(rect.x + 4, y, rect.w.saturating_sub(8), 15),
                    theme.accent_fill,
                    String::from(label),
                );
            } else {
                sb.text(
                    rect.x + 8,
                    y + 3,
                    theme.fg_secondary,
                    false,
                    String::from(label),
                );
            }
            y += step;
        }
    }

    fn emit_app_body(
        &self,
        sb: &mut SceneBuilder,
        app: UnifiedAppId,
        form: UnifiedFormFactor,
        rect: UnifiedRect,
        outer_r: usize,
        theme: &SceneTheme,
    ) {
        if rect.w < 16 || rect.h < 16 {
            return;
        }
        let card_r = outer_r.saturating_sub(5).max(3);
        sb.panel(rect, card_r, theme.card_fill, theme.card_border);

        let inner = rect.inset(6);
        if inner.w < 12 || inner.h < 12 {
            return;
        }

        // Top hero summary row + metric/pill tailored to every single app
        let (headline, subline, ratio_permille) = self.app_summary_metrics(app);
        sb.text(inner.x, inner.y, theme.fg_primary, true, headline);

        if inner.h >= 24 {
            sb.text(inner.x, inner.y + 13, theme.fg_secondary, false, subline);
        }

        if inner.h >= 36 {
            sb.divider(inner.x, inner.y + 25, inner.w, true, theme.divider);
            let bar_h = if form == UnifiedFormFactor::Phone { 7 } else { 8 };
            sb.metric_bar(
                UnifiedRect::new(inner.x, inner.y + 29, inner.w, bar_h),
                ratio_permille,
                theme.accent_solid,
                theme.track_fill,
            );
        }

        let detail_y = inner.y + 42;
        if detail_y + 12 > inner.bottom() {
            return;
        }
        let detail_rect = UnifiedRect::new(
            inner.x,
            detail_y,
            inner.w,
            inner.bottom().saturating_sub(detail_y),
        );
        self.emit_app_specific_widgets(sb, app, form, detail_rect, card_r, theme);
    }

    fn app_summary_metrics(&self, app: UnifiedAppId) -> (String, String, u16) {
        match app {
            UnifiedAppId::Finder => (
                format!("Path: {}", self.finder_cwd),
                format!("{} items  Dual-Arch VFS", self.finder_entries.len()),
                640,
            ),
            UnifiedAppId::Terminal => (
                String::from("wmos-sh  EL1/Ring0 Console"),
                self.terminal_lines
                    .last()
                    .cloned()
                    .unwrap_or_else(|| String::from("$ ready")),
                820,
            ),
            UnifiedAppId::Browser => (
                format!("GET {} [{}]", self.browser_url, self.browser_status),
                self.browser_title.clone(),
                1000,
            ),
            UnifiedAppId::TextEdit => (
                format!(
                    "{}{}",
                    self.editor_path,
                    if self.editor_dirty { " *" } else { "" }
                ),
                format!("{} lines  UTF-8 LF", self.editor_lines.len()),
                720,
            ),
            UnifiedAppId::Calculator => (
                format!("{} = {}", self.calc_expr, self.calc_result),
                format!("Tape history: {} entries", self.calc_tape.len()),
                750,
            ),
            UnifiedAppId::Calendar => (
                format!(
                    "{:04}-{:02}-{:02}",
                    self.calendar_year, self.calendar_month, self.calendar_day
                ),
                format!("{} scheduled events", self.calendar_events.len()),
                580,
            ),
            UnifiedAppId::Notes => {
                let cur = self.notes_list.get(self.notes_selected);
                (
                    cur.map(|n| n.title.clone())
                        .unwrap_or_else(|| String::from("Notes")),
                    format!("{} synced Markdown notes", self.notes_list.len()),
                    690,
                )
            }
            UnifiedAppId::Settings => (
                format!(
                    "Wi-Fi:{}  BT:{}  Stage:{}",
                    if self.settings_wifi { "ON" } else { "OFF" },
                    if self.settings_bt { "ON" } else { "OFF" },
                    if self.settings_stage_mgr { "ON" } else { "OFF" }
                ),
                format!(
                    "Vol {}%  Bright {}%",
                    self.settings_volume_permille / 10,
                    self.settings_brightness_permille / 10
                ),
                self.settings_volume_permille,
            ),
            UnifiedAppId::AppStore => {
                let inst = self.store_catalog.iter().filter(|p| p.installed).count();
                (
                    format!("WMOS App Store ({} installed)", inst),
                    format!("{} signed universal packages", self.store_catalog.len()),
                    ((inst * 1000) / self.store_catalog.len().max(1)) as u16,
                )
            }
            UnifiedAppId::MediaPlayer => {
                let trk = &self.media_tracks[self.media_active % self.media_tracks.len()];
                (
                    format!(
                        "{} - {}",
                        if self.media_playing { "Playing" } else { "Paused" },
                        trk.title
                    ),
                    format!("{}  {} BPM", trk.artist, trk.bpm),
                    670,
                )
            }
            UnifiedAppId::Photos => {
                let ph = &self.photos_gallery[self.photos_selected % self.photos_gallery.len()];
                (
                    format!("{} ({})", ph.title, ph.resolution),
                    format!(
                        "ISO {}  {} photos in library",
                        ph.iso,
                        self.photos_gallery.len()
                    ),
                    830,
                )
            }
            UnifiedAppId::PreviewPdf => (
                self.pdf_title.clone(),
                format!(
                    "Page {}/{}  Zoom {}%  Notes {}",
                    self.pdf_page,
                    self.pdf_total_pages,
                    self.pdf_zoom_pct,
                    self.pdf_annotations.len()
                ),
                ((self.pdf_page * 1000) / self.pdf_total_pages.max(1)) as u16,
            ),
            UnifiedAppId::Mail => {
                let unread = self.mail_inbox.iter().filter(|m| m.unread).count();
                (
                    format!("Inbox: {} ({} unread)", self.mail_inbox.len(), unread),
                    format!("Sent queue: {} messages", self.mail_sent.len()),
                    760,
                )
            }
            UnifiedAppId::Contacts => (
                format!("Directory: {} cards", self.contacts_dir.len()),
                self.contacts_dir
                    .last()
                    .map(|c| format!("{} <{}>", c.name, c.email))
                    .unwrap_or_else(|| String::from("No contacts")),
                880,
            ),
            UnifiedAppId::Weather => (
                format!(
                    "{}  {}C  {}",
                    self.weather_city, self.weather_temp_c, self.weather_condition
                ),
                format!(
                    "Humidity {}%  AQI {}  7-Day Forecast",
                    self.weather_humidity_pct, self.weather_aqi
                ),
                (self.weather_humidity_pct as u16).saturating_mul(10),
            ),
            UnifiedAppId::Maps => (
                format!("{} (z={})", self.maps_region, self.maps_zoom),
                format!("{} pinned waypoints", self.maps_waypoints.len()),
                (self.maps_zoom as u16).saturating_mul(50).min(1000),
            ),
            UnifiedAppId::MessagesChat => {
                let th = &self.chat_threads[self.chat_active_thread % self.chat_threads.len()];
                (
                    format!("Chat: {} ({})", th.peer, th.status),
                    th.messages
                        .last()
                        .map(|m| m.text.clone())
                        .unwrap_or_else(|| String::from("No messages")),
                    910,
                )
            }
            UnifiedAppId::VoiceMemos => {
                let clip = self.voice_memos.last();
                (
                    clip.map(|c| format!("Memo: {} ({}s)", c.title, c.duration_sec))
                        .unwrap_or_else(|| String::from("Voice Memos")),
                    format!(
                        "{} clips  48kHz PCM {}",
                        self.voice_memos.len(),
                        if self.voice_recording { "REC" } else { "IDLE" }
                    ),
                    790,
                )
            }
            UnifiedAppId::HomeIot => {
                let on_cnt = self.home_devices.iter().filter(|d| d.active).count();
                (
                    format!("HomeKit & Matter ({}/{} ON)", on_cnt, self.home_devices.len()),
                    self.home_devices
                        .first()
                        .map(|d| format!("{} {}: {}", d.room, d.device, if d.active { "ON" } else { "OFF" }))
                        .unwrap_or_else(|| String::from("No rooms")),
                    ((on_cnt * 1000) / self.home_devices.len().max(1)) as u16,
                )
            }
            UnifiedAppId::ActivityMonitor => (
                format!(
                    "CPU {}.{}%  Processes {}",
                    self.activity_cpu_permille / 10,
                    self.activity_cpu_permille % 10,
                    self.activity_procs.len()
                ),
                format!(
                    "Memory {}/{} MiB  W^X Active",
                    self.activity_mem_used_mib, self.activity_mem_total_mib
                ),
                self.activity_cpu_permille,
            ),
            UnifiedAppId::DiskUtility => {
                let v = &self.disk_volumes[0];
                (
                    format!("{} -> {} ({})", v.device, v.mount, v.fs_type),
                    format!(
                        "{} volumes  {}/{} MiB",
                        self.disk_volumes.len(),
                        v.used_mib,
                        v.total_mib
                    ),
                    ((v.used_mib.saturating_mul(1000)) / v.total_mib.max(1)).min(1000) as u16,
                )
            }
            UnifiedAppId::ArchiveUtility => (
                format!("{} ({})", self.archive_name, self.archive_format),
                format!(
                    "{} entries  extracted={}x",
                    self.archive_members.len(),
                    self.archive_extracted_runs
                ),
                610,
            ),
            UnifiedAppId::TimeMachine => (
                format!("Backup: {}", self.timemachine_target),
                format!(
                    "{} CoW snapshots verified",
                    self.timemachine_snapshots.len()
                ),
                940,
            ),
            UnifiedAppId::PaintStudio => (
                format!(
                    "Tool: {} ({}px)",
                    self.paint_tool, self.paint_brush_px
                ),
                format!("{} layers  RGB #{:06X}", self.paint_layers.len(), self.paint_color_rgb),
                860,
            ),
        }
    }

    fn emit_app_specific_widgets(
        &self,
        sb: &mut SceneBuilder,
        app: UnifiedAppId,
        form: UnifiedFormFactor,
        rect: UnifiedRect,
        parent_r: usize,
        theme: &SceneTheme,
    ) {
        let sub_r = parent_r.saturating_sub(2).max(2);
        let cols: usize = match form {
            UnifiedFormFactor::Desktop => 2,
            UnifiedFormFactor::Tablet => 2,
            UnifiedFormFactor::Phone => 1,
        };

        match app {
            UnifiedAppId::Photos | UnifiedAppId::PaintStudio => {
                // Palette / Photo gallery swatches + layer or EXIF rows
                let swatches: Vec<u32> = if app == UnifiedAppId::Photos {
                    self.photos_gallery
                        .iter()
                        .take(6)
                        .map(|p| 0xFF00_0000 | p.color_rgb)
                        .collect()
                } else {
                    self.paint_palette
                        .iter()
                        .map(|&c| 0xFF00_0000 | c)
                        .collect()
                };
                let count = swatches.len().max(1);
                let gap = 4usize;
                let sw_w = rect.w.saturating_sub(gap * (count - 1)) / count;
                let sw_h = (rect.h / 2).clamp(10, 32);
                if sw_w >= 6 {
                    for (i, &argb) in swatches.iter().enumerate() {
                        let sx = rect.x + i * (sw_w + gap);
                        sb.swatch(UnifiedRect::new(sx, rect.y, sw_w, sw_h), argb);
                    }
                }
                if rect.h > sw_h + 14 {
                    let footer = if app == UnifiedAppId::Photos {
                        format!(
                            "Selected #{} {}",
                            self.photos_selected + 1,
                            self.photos_gallery[self.photos_selected].title
                        )
                    } else {
                        let strokes: u32 = self.paint_layers.iter().map(|l| l.strokes).sum();
                        format!("Canvas 1024x768  Total strokes: {}", strokes)
                    };
                    sb.text(rect.x, rect.y + sw_h + 5, theme.fg_primary, false, footer);
                }
            }
            UnifiedAppId::VoiceMemos | UnifiedAppId::MediaPlayer => {
                // Multi-bar PCM dB / Spectrum level meters + action pill
                let bars: &[u8] = if app == UnifiedAppId::VoiceMemos {
                    self.voice_memos
                        .last()
                        .map(|m| m.db_bars.as_slice())
                        .unwrap_or(&[50; 8])
                } else {
                    &self.media_eq_bars
                };
                let max_rows = (rect.h / 11).clamp(1, 4);
                for i in 0..max_rows.min(bars.len()) {
                    let by = rect.y + i * 11;
                    let ratio = ((bars[i] as u16) * 10).min(1000);
                    sb.metric_bar(
                        UnifiedRect::new(rect.x, by, rect.w, 7),
                        ratio,
                        theme.accent_solid,
                        theme.track_fill,
                    );
                }
            }
            UnifiedAppId::Weather => {
                // 7-day forecast temperature range bars
                let max_days = (rect.h / 13).clamp(1, 7);
                for i in 0..max_days {
                    let d = &self.weather_forecast[i];
                    let ry = rect.y + i * 13;
                    sb.text(
                        rect.x,
                        ry,
                        theme.fg_secondary,
                        false,
                        format!("{} {}..{}C", d.day_label, d.low_c, d.high_c),
                    );
                    if rect.w >= 110 {
                        let bar_x = rect.x + (rect.w / 2);
                        let bar_w = rect.w.saturating_sub(rect.w / 2 + 4);
                        let ratio = ((d.high_c.clamp(0, 40) as u16) * 25).min(1000);
                        sb.metric_bar(
                            UnifiedRect::new(bar_x, ry + 1, bar_w, 6),
                            ratio,
                            theme.accent_solid,
                            theme.track_fill,
                        );
                    }
                }
            }
            UnifiedAppId::Maps => {
                // Tile grid + waypoint swatches
                let map_h = rect.h.saturating_sub(2);
                sb.panel(
                    UnifiedRect::new(rect.x, rect.y, rect.w, map_h),
                    sub_r,
                    theme.sidebar_fill,
                    theme.card_border,
                );
                if map_h >= 16 && rect.w >= 24 {
                    sb.divider(rect.x + rect.w / 2, rect.y + 2, map_h - 4, false, theme.divider);
                    sb.divider(rect.x + 2, rect.y + map_h / 2, rect.w - 4, true, theme.divider);
                    for (idx, wp) in self.maps_waypoints.iter().take(3).enumerate() {
                        let px = rect.x + 6 + ((wp.grid_x as usize * 11 + idx * 13) % (rect.w - 14).max(1));
                        let py = rect.y + 4 + ((wp.grid_y as usize * 7 + idx * 9) % (map_h - 12).max(1));
                        sb.swatch(UnifiedRect::new(px, py, 7, 7), 0xFF00_0000 | wp.color_rgb);
                    }
                }
            }
            UnifiedAppId::HomeIot => {
                // Room IoT status cards / toggles
                let per_col = if cols == 2 && rect.w >= 110 { 2 } else { 1 };
                let gap = 4usize;
                let cw = rect.w.saturating_sub(gap * (per_col - 1)) / per_col;
                let ch = 22usize.min(rect.h);
                for (i, dev) in self.home_devices.iter().take(per_col * 2).enumerate() {
                    let col = i % per_col;
                    let row = i / per_col;
                    let cx = rect.x + col * (cw + gap);
                    let cy = rect.y + row * (ch + gap);
                    if cy + ch > rect.bottom() {
                        break;
                    }
                    let tile = UnifiedRect::new(cx, cy, cw, ch);
                    sb.panel(tile, sub_r, theme.sidebar_fill, theme.card_border);
                    sb.text(
                        cx + 4,
                        cy + 4,
                        if dev.active { theme.fg_primary } else { theme.fg_secondary },
                        dev.active,
                        format!("{}: {}", dev.room, if dev.active { "ON" } else { "OFF" }),
                    );
                }
            }
            _ => {
                // Structured list rows + status badge for productivity, mail, chat, store, admin utilities
                let rows = self.app_detail_rows(app);
                let max_rows = (rect.h / 14).clamp(1, rows.len());
                for (i, row_txt) in rows.iter().take(max_rows).enumerate() {
                    let ry = rect.y + i * 14;
                    if i == 0 && rect.w >= 64 && rect.h >= 16 {
                        sb.pill(
                            UnifiedRect::new(rect.x, ry, rect.w.min(180), 13),
                            theme.accent_fill,
                            row_txt.clone(),
                        );
                    } else {
                        sb.text(rect.x + 2, ry + 2, theme.fg_secondary, false, row_txt.clone());
                    }
                }
            }
        }
    }

    fn app_detail_rows(&self, app: UnifiedAppId) -> Vec<String> {
        match app {
            UnifiedAppId::Finder => self
                .finder_entries
                .iter()
                .take(4)
                .map(|e| format!("{} [{}] {}K", e.name, e.kind, e.size_kib))
                .collect(),
            UnifiedAppId::Terminal => self.terminal_lines.iter().rev().take(4).cloned().collect(),
            UnifiedAppId::Browser => vec![
                String::from("TLS 1.3  Strict W^X Sandbox"),
                format!("Origin: {}", self.browser_url),
                String::from("HTML5 Liquid Layout Ready"),
            ],
            UnifiedAppId::TextEdit => self.editor_lines.iter().take(4).cloned().collect(),
            UnifiedAppId::Calculator => self
                .calc_tape
                .iter()
                .rev()
                .take(4)
                .map(|(e, r)| format!("{} = {}", e, r))
                .collect(),
            UnifiedAppId::Calendar => self
                .calendar_events
                .iter()
                .take(4)
                .map(|ev| format!("May {:02} {} {}", ev.day, ev.time, ev.title))
                .collect(),
            UnifiedAppId::Notes => self
                .notes_list
                .iter()
                .take(4)
                .map(|n| format!("{}: {}", n.title, n.body))
                .collect(),
            UnifiedAppId::Settings => vec![
                format!("Theme: {}", if self.dark_mode { "Dark Glass" } else { "Light Glass" }),
                format!("Brightness: {}%", self.settings_brightness_permille / 10),
                String::from("Secure Boot: Microsoft UEFI CA + SBAT"),
            ],
            UnifiedAppId::AppStore => self
                .store_catalog
                .iter()
                .take(4)
                .map(|p| {
                    format!(
                        "{} v{} [{}]",
                        p.title,
                        p.version,
                        if p.installed { "INSTALLED" } else { "GET" }
                    )
                })
                .collect(),
            UnifiedAppId::PreviewPdf => {
                let mut v = vec![format!("Viewing page {} of {}", self.pdf_page, self.pdf_total_pages)];
                for (pg, note) in self.pdf_annotations.iter().take(3) {
                    v.push(format!("p.{}: {}", pg, note));
                }
                v
            }
            UnifiedAppId::Mail => {
                let mut v: Vec<String> = self
                    .mail_inbox
                    .iter()
                    .take(2)
                    .map(|m| format!("From {}: {}", m.peer, m.subject))
                    .collect();
                if let Some(last_sent) = self.mail_sent.last() {
                    v.push(format!("Sent -> {}: {}", last_sent.peer, last_sent.subject));
                }
                v
            }
            UnifiedAppId::Contacts => self
                .contacts_dir
                .iter()
                .take(4)
                .map(|c| format!("{} - {} ({})", c.name, c.role, c.email))
                .collect(),
            UnifiedAppId::MessagesChat => {
                let th = &self.chat_threads[self.chat_active_thread % self.chat_threads.len()];
                th.messages
                    .iter()
                    .rev()
                    .take(4)
                    .map(|m| format!("{} {}", if m.outbound { "Me:" } else { "Peer:" }, m.text))
                    .collect()
            }
            UnifiedAppId::ActivityMonitor => self
                .activity_procs
                .iter()
                .take(4)
                .map(|p| format!("PID {:2} {} ({} MiB)", p.pid, p.name, p.mem_mib))
                .collect(),
            UnifiedAppId::DiskUtility => self
                .disk_volumes
                .iter()
                .take(4)
                .map(|d| format!("{} {} {}/{}M", d.device, d.fs_type, d.used_mib, d.total_mib))
                .collect(),
            UnifiedAppId::ArchiveUtility => self
                .archive_members
                .iter()
                .take(4)
                .map(|m| format!("{} ({} -> {} B)", m.path, m.raw_bytes, m.packed_bytes))
                .collect(),
            UnifiedAppId::TimeMachine => self
                .timemachine_snapshots
                .iter()
                .rev()
                .take(4)
                .map(|s| format!("{} @ {} (+{}M)", s.tag, s.timestamp, s.delta_mib))
                .collect(),
            _ => vec![String::from(app.descriptor().title_en)],
        }
    }
}

// ============================================================================
// Bounds-Checked Scene Builder & Theme Tokens
// ============================================================================

struct SceneTheme {
    window_fill: u32,
    window_border: u32,
    header_fill: u32,
    sidebar_fill: u32,
    card_fill: u32,
    card_border: u32,
    divider: u32,
    track_fill: u32,
    fg_primary: u32,
    fg_secondary: u32,
    accent_solid: u32,
    accent_fill: u32,
}

impl SceneTheme {
    fn for_mode(dark_mode: bool, accent_rgb: u32) -> Self {
        let rgb = accent_rgb & 0x00FF_FFFF;
        if dark_mode {
            Self {
                window_fill: 0xCC0C_1324,
                window_border: 0x38FF_FFFF,
                header_fill: 0x661E_293B,
                sidebar_fill: 0x8807_0D1B,
                card_fill: 0xAA0F_172A,
                card_border: 0x2EFF_FFFF,
                divider: 0x28FF_FFFF,
                track_fill: 0xB833_4155,
                fg_primary: 0xFFF8_FAFC,
                fg_secondary: 0xFFCB_D5E1,
                accent_solid: 0xFF00_0000 | rgb,
                accent_fill: 0xB800_0000 | rgb,
            }
        } else {
            Self {
                window_fill: 0xDCF4_F7FC,
                window_border: 0x580F_172A,
                header_fill: 0xB8E2_E8F0,
                sidebar_fill: 0xC8DC_E6F5,
                card_fill: 0xE8FF_FFFF,
                card_border: 0x340F_172A,
                divider: 0x240F_172A,
                track_fill: 0xC8CB_D5E1,
                fg_primary: 0xFF0F_172A,
                fg_secondary: 0xFF33_4155,
                accent_solid: 0xFF00_0000 | rgb,
                accent_fill: 0xD000_0000 | rgb,
            }
        }
    }
}

struct SceneBuilder {
    viewport: UnifiedRect,
    cmds: Vec<UnifiedDrawCmd>,
}

impl SceneBuilder {
    fn new(viewport: UnifiedRect) -> Self {
        Self {
            viewport,
            cmds: Vec::with_capacity(32),
        }
    }

    fn panel(&mut self, rect: UnifiedRect, radius: usize, fill_argb: u32, border_argb: u32) {
        if let Some(clipped) = self.viewport.intersect(rect) {
            let max_r = (clipped.w / 2).min(clipped.h / 2);
            self.cmds.push(UnifiedDrawCmd::RoundedPanel {
                rect: clipped,
                radius: radius.min(max_r),
                fill_argb,
                border_argb,
            });
        }
    }

    fn pill(&mut self, rect: UnifiedRect, fill_argb: u32, label: String) {
        if let Some(clipped) = self.viewport.intersect(rect) {
            if clipped.w >= 8 && clipped.h >= 8 {
                let max_chars = (clipped.w.saturating_sub(6) / 6).max(1);
                let text = truncate_chars(&label, max_chars);
                self.cmds.push(UnifiedDrawCmd::AccentPill {
                    rect: clipped,
                    fill_argb,
                    label: text,
                });
            }
        }
    }

    fn text(&mut self, x: usize, y: usize, color_argb: u32, bold: bool, text: String) {
        if x < self.viewport.x
            || y < self.viewport.y
            || x >= self.viewport.right()
            || y.saturating_add(8) > self.viewport.bottom()
        {
            return;
        }
        let avail_px = self.viewport.right() - x;
        let max_chars = avail_px / 6;
        if max_chars == 0 || text.is_empty() {
            return;
        }
        let clipped_text = truncate_chars(&text, max_chars);
        if !clipped_text.is_empty() {
            self.cmds.push(UnifiedDrawCmd::TextRun {
                x,
                y,
                color_argb,
                bold,
                text: clipped_text,
            });
        }
    }

    fn metric_bar(
        &mut self,
        rect: UnifiedRect,
        ratio_permille: u16,
        fill_argb: u32,
        track_argb: u32,
    ) {
        if let Some(clipped) = self.viewport.intersect(rect) {
            if clipped.w >= 4 && clipped.h >= 3 {
                self.cmds.push(UnifiedDrawCmd::MetricBar {
                    rect: clipped,
                    ratio_permille: ratio_permille.min(1000),
                    fill_argb,
                    track_argb,
                });
            }
        }
    }

    fn divider(&mut self, x: usize, y: usize, len: usize, horizontal: bool, color_argb: u32) {
        if len == 0 {
            return;
        }
        if horizontal {
            if y < self.viewport.y || y >= self.viewport.bottom() || x >= self.viewport.right() {
                return;
            }
            let x0 = x.max(self.viewport.x);
            let x1 = x.saturating_add(len).min(self.viewport.right());
            if x1 > x0 {
                self.cmds.push(UnifiedDrawCmd::Divider {
                    x: x0,
                    y,
                    len: x1 - x0,
                    horizontal: true,
                    color_argb,
                });
            }
        } else {
            if x < self.viewport.x || x >= self.viewport.right() || y >= self.viewport.bottom() {
                return;
            }
            let y0 = y.max(self.viewport.y);
            let y1 = y.saturating_add(len).min(self.viewport.bottom());
            if y1 > y0 {
                self.cmds.push(UnifiedDrawCmd::Divider {
                    x,
                    y: y0,
                    len: y1 - y0,
                    horizontal: false,
                    color_argb,
                });
            }
        }
    }

    fn swatch(&mut self, rect: UnifiedRect, color_argb: u32) {
        if let Some(clipped) = self.viewport.intersect(rect) {
            self.cmds.push(UnifiedDrawCmd::ColorSwatch {
                rect: clipped,
                color_argb,
            });
        }
    }

    fn finish(self) -> Vec<UnifiedDrawCmd> {
        self.cmds
    }
}

// ============================================================================
// Pure-Integer Utility Functions
// ============================================================================

fn split_first_word(s: &str) -> (&str, &str) {
    let trimmed = s.trim();
    match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim_start()),
        None => (trimmed, ""),
    }
}

fn parse_u32_ascii(s: &str) -> Option<u32> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let mut acc: u32 = 0;
    for b in t.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(acc)
}

fn deterministic_str_hash(s: &str) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for b in s.bytes() {
        h ^= b.to_ascii_lowercase() as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            break;
        }
        out.push(ch);
    }
    out
}

fn build_city_forecast(base_c: i16) -> [WeatherDay; 7] {
    [
        WeatherDay {
            day_label: "Mon",
            low_c: base_c - 6,
            high_c: base_c + 2,
            condition: "Sunny",
        },
        WeatherDay {
            day_label: "Tue",
            low_c: base_c - 5,
            high_c: base_c + 3,
            condition: "Clear",
        },
        WeatherDay {
            day_label: "Wed",
            low_c: base_c - 7,
            high_c: base_c + 1,
            condition: "Breeze",
        },
        WeatherDay {
            day_label: "Thu",
            low_c: base_c - 4,
            high_c: base_c + 4,
            condition: "Sunny",
        },
        WeatherDay {
            day_label: "Fri",
            low_c: base_c - 5,
            high_c: base_c + 2,
            condition: "Clouds",
        },
        WeatherDay {
            day_label: "Sat",
            low_c: base_c - 6,
            high_c: base_c + 3,
            condition: "Clear",
        },
        WeatherDay {
            day_label: "Sun",
            low_c: base_c - 4,
            high_c: base_c + 5,
            condition: "Sunny",
        },
    ]
}

fn eval_simple_int_expr(expr: &str) -> Result<i64, &'static str> {
    struct Parser<'a> {
        bytes: &'a [u8],
        pos: usize,
    }
    impl<'a> Parser<'a> {
        fn skip_ws(&mut self) {
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
        }
        fn parse_add(&mut self) -> Result<i64, &'static str> {
            let mut v = self.parse_mul()?;
            loop {
                self.skip_ws();
                if self.pos >= self.bytes.len() {
                    break;
                }
                match self.bytes[self.pos] {
                    b'+' => {
                        self.pos += 1;
                        v = v.checked_add(self.parse_mul()?).ok_or("overflow")?;
                    }
                    b'-' => {
                        self.pos += 1;
                        v = v.checked_sub(self.parse_mul()?).ok_or("overflow")?;
                    }
                    _ => break,
                }
            }
            Ok(v)
        }
        fn parse_mul(&mut self) -> Result<i64, &'static str> {
            let mut v = self.parse_atom()?;
            loop {
                self.skip_ws();
                if self.pos >= self.bytes.len() {
                    break;
                }
                match self.bytes[self.pos] {
                    b'*' => {
                        self.pos += 1;
                        v = v.checked_mul(self.parse_atom()?).ok_or("overflow")?;
                    }
                    b'/' => {
                        self.pos += 1;
                        let rhs = self.parse_atom()?;
                        if rhs == 0 {
                            return Err("division by zero");
                        }
                        v = v.checked_div(rhs).ok_or("overflow")?;
                    }
                    _ => break,
                }
            }
            Ok(v)
        }
        fn parse_atom(&mut self) -> Result<i64, &'static str> {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err("unexpected end");
            }
            if self.bytes[self.pos] == b'-' {
                self.pos += 1;
                return self.parse_atom()?.checked_neg().ok_or("overflow");
            }
            if self.bytes[self.pos] == b'(' {
                self.pos += 1;
                let inner = self.parse_add()?;
                self.skip_ws();
                if self.pos >= self.bytes.len() || self.bytes[self.pos] != b')' {
                    return Err("missing closing paren");
                }
                self.pos += 1;
                return Ok(inner);
            }
            let start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if self.pos == start {
                return Err("expected integer");
            }
            let mut acc: i64 = 0;
            for &b in &self.bytes[start..self.pos] {
                acc = acc
                    .checked_mul(10)
                    .and_then(|x| x.checked_add((b - b'0') as i64))
                    .ok_or("overflow")?;
            }
            Ok(acc)
        }
    }

    let mut p = Parser {
        bytes: expr.as_bytes(),
        pos: 0,
    };
    let out = p.parse_add()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err("trailing characters");
    }
    Ok(out)
}

fn verify_cmd_in_viewport(cmd: &UnifiedDrawCmd, vp: UnifiedRect) -> bool {
    match cmd {
        UnifiedDrawCmd::RoundedPanel { rect, radius, .. } => {
            vp.contains_rect(*rect) && *radius <= (rect.w / 2).min(rect.h / 2)
        }
        UnifiedDrawCmd::AccentPill { rect, label, .. } => {
            vp.contains_rect(*rect) && !label.is_empty()
        }
        UnifiedDrawCmd::TextRun { x, y, text, .. } => {
            *x >= vp.x
                && *y >= vp.y
                && *x < vp.right()
                && y.saturating_add(8) <= vp.bottom()
                && !text.is_empty()
        }
        UnifiedDrawCmd::MetricBar {
            rect,
            ratio_permille,
            ..
        } => vp.contains_rect(*rect) && *ratio_permille <= 1000,
        UnifiedDrawCmd::Divider {
            x,
            y,
            len,
            horizontal,
            ..
        } => {
            if *len == 0 {
                return false;
            }
            if *horizontal {
                *x >= vp.x && *y >= vp.y && *y < vp.bottom() && x.saturating_add(*len) <= vp.right()
            } else {
                *x >= vp.x && *x < vp.right() && *y >= vp.y && y.saturating_add(*len) <= vp.bottom()
            }
        }
        UnifiedDrawCmd::ColorSwatch { rect, .. } => vp.contains_rect(*rect),
    }
}

/// Deterministic `#![no_std]` self-test verifying all 24 commercial app descriptors,
/// slug round-trips, interactive domain mutations, and clipped `72` `(app, form)` scenes.
pub fn unified_suite_core_selftest() -> bool {
    if UnifiedAppId::ALL.len() != UNIFIED_APP_COUNT {
        return false;
    }

    for (idx, &app) in UnifiedAppId::ALL.iter().enumerate() {
        if app.index() != idx {
            return false;
        }
        let d = app.descriptor();
        if d.slug.is_empty() || d.title_en.is_empty() || d.title_zh.is_empty() {
            return false;
        }
        if (d.accent_rgb & 0x00FF_FFFF) == 0 {
            return false;
        }
        if UnifiedAppId::from_slug(d.slug) != Some(app) {
            return false;
        }
    }

    let mut suite = UnifiedSuiteState::new();
    let sample_cmds = [
        "mail send qa@wmos.io Release_v83",
        "contacts add Grace grace@wmos.io",
        "weather city Tokyo",
        "maps pin Shibuya_Crossing",
        "chat send Dual_Arch_Green",
        "memo record Boot_Audit",
        "home toggle 0",
        "photos select 2",
        "pdf page 5",
        "paint tool Airbrush",
        "store install org.wmos.xcode",
        "disk verify 1",
        "archive extract",
        "timemachine snapshot snap-v83-rc1",
        "calc eval (300 + 20) * 2",
    ];
    for c in sample_cmds {
        if suite.dispatch_command(c).is_err() {
            return false;
        }
    }
    if suite.calc_result != "640" || suite.pdf_page != 5 || suite.weather_city != "Tokyo" {
        return false;
    }

    let vp = UnifiedRect::new(12, 16, 296, 204);
    for &app in &UnifiedAppId::ALL {
        for &form in &UnifiedFormFactor::ALL {
            let cmds = suite.emit_app_scene(app, form, vp, true);
            if cmds.len() < 4 {
                return false;
            }
            for cmd in &cmds {
                if !verify_cmd_in_viewport(cmd, vp) {
                    return false;
                }
            }
        }
    }

    // Degenerate viewport must never panic or emit out-of-bounds commands
    if !suite
        .emit_app_scene(
            UnifiedAppId::Finder,
            UnifiedFormFactor::Desktop,
            UnifiedRect::new(0, 0, 0, 0),
            true,
        )
        .is_empty()
    {
        return false;
    }

    // Also verify v92 Sequoia shared descriptors
    if QuickLookCategory::from_path("/home/wmos/report.pdf") != QuickLookCategory::Document {
        return false;
    }
    let ql = QuickLookDescriptor::from_file("/home/wmos/src/main.rs", 2048, 84);
    if ql.category != QuickLookCategory::Text || ql.formatted_size_unit() != (2, "KiB") {
        return false;
    }
    let (mn_toks, mn_res) = analyze_math_note("budget = (120 + 80) * 3");
    if !mn_res.expr_ok || !mn_res.has_assignment || mn_res.value != 600 || mn_toks.is_empty() {
        return false;
    }
    let totp = TotpEntryMeta::from_epoch("WMOS", "dev@wmos.io", 0xA1B2_C3D4, 58, 6);
    if totp.period_secs != TOTP_PERIOD_SECS || totp.remaining_secs != 2 || !totp.is_expiring_soon() {
        return false;
    }
    if WritingToolMode::from_slug("proofread") != Some(WritingToolMode::Proofread) {
        return false;
    }

    true
}

// ============================================================================
// WMOS v92.0.0 Cross-Arch Sequoia Shared Descriptors & Pure-Integer Models
// ============================================================================

/// Shared Quick Look preview category shared across `x86_64` and `aarch64`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickLookCategory {
    Text,
    Image,
    Audio,
    Archive,
    ElfBinary,
    Document,
    Unknown,
}

impl QuickLookCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "TEXT",
            Self::Image => "IMAGE",
            Self::Audio => "AUDIO",
            Self::Archive => "ARCHIVE",
            Self::ElfBinary => "ELF64",
            Self::Document => "DOCUMENT",
            Self::Unknown => "FILE",
        }
    }

    pub const fn accent_rgb(self) -> u32 {
        match self {
            Self::Text => 0x60A5FA,
            Self::Image => 0xEC4899,
            Self::Audio => 0xFB7185,
            Self::Archive => 0xFBBF24,
            Self::ElfBinary => 0x34D399,
            Self::Document => 0xA78BFA,
            Self::Unknown => 0x94A3B8,
        }
    }

    /// Infers preview category from file path extension (ASCII case-insensitive).
    pub fn from_path(path: &str) -> Self {
        let trimmed = path.trim();
        let name = match trimmed.rsplit('/').next() {
            Some(s) => s,
            None => trimmed,
        };
        let ext = match name.rsplit('.').next() {
            Some(e) if e.len() < name.len() => e,
            _ => return Self::Unknown,
        };
        if ext.eq_ignore_ascii_case("rs")
            || ext.eq_ignore_ascii_case("txt")
            || ext.eq_ignore_ascii_case("md")
            || ext.eq_ignore_ascii_case("toml")
            || ext.eq_ignore_ascii_case("json")
            || ext.eq_ignore_ascii_case("conf")
            || ext.eq_ignore_ascii_case("log")
            || ext.eq_ignore_ascii_case("sh")
            || ext.eq_ignore_ascii_case("c")
            || ext.eq_ignore_ascii_case("h")
        {
            Self::Text
        } else if ext.eq_ignore_ascii_case("png")
            || ext.eq_ignore_ascii_case("jpg")
            || ext.eq_ignore_ascii_case("jpeg")
            || ext.eq_ignore_ascii_case("bmp")
            || ext.eq_ignore_ascii_case("svg")
            || ext.eq_ignore_ascii_case("webp")
        {
            Self::Image
        } else if ext.eq_ignore_ascii_case("wav")
            || ext.eq_ignore_ascii_case("mp3")
            || ext.eq_ignore_ascii_case("flac")
            || ext.eq_ignore_ascii_case("pcm")
            || ext.eq_ignore_ascii_case("ogg")
        {
            Self::Audio
        } else if ext.eq_ignore_ascii_case("tar")
            || ext.eq_ignore_ascii_case("gz")
            || ext.eq_ignore_ascii_case("zip")
            || ext.eq_ignore_ascii_case("zst")
            || ext.eq_ignore_ascii_case("cpio")
        {
            Self::Archive
        } else if ext.eq_ignore_ascii_case("elf")
            || ext.eq_ignore_ascii_case("bin")
            || ext.eq_ignore_ascii_case("so")
            || ext.eq_ignore_ascii_case("o")
        {
            Self::ElfBinary
        } else if ext.eq_ignore_ascii_case("pdf")
            || ext.eq_ignore_ascii_case("doc")
            || ext.eq_ignore_ascii_case("docx")
            || ext.eq_ignore_ascii_case("rtf")
            || ext.eq_ignore_ascii_case("csv")
        {
            Self::Document
        } else {
            Self::Unknown
        }
    }
}

/// Shared Quick Look metadata descriptor for rendering previews on both architectures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuickLookDescriptor {
    pub category: QuickLookCategory,
    pub badge: &'static str,
    pub size_bytes: u64,
    pub line_or_page_count: u32,
    pub accent_rgb: u32,
}

impl QuickLookDescriptor {
    pub fn from_file(path: &str, size_bytes: u64, line_or_page_count: u32) -> Self {
        let category = QuickLookCategory::from_path(path);
        Self {
            category,
            badge: category.as_str(),
            size_bytes,
            line_or_page_count,
            accent_rgb: category.accent_rgb(),
        }
    }

    /// Returns `(scaled_value, unit_label)` using pure-integer binary unit scaling.
    pub const fn formatted_size_unit(&self) -> (u64, &'static str) {
        const KIB: u64 = 1024;
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * 1024 * 1024;
        if self.size_bytes >= GIB {
            (self.size_bytes / GIB, "GiB")
        } else if self.size_bytes >= MIB {
            (self.size_bytes / MIB, "MiB")
        } else if self.size_bytes >= KIB {
            (self.size_bytes / KIB, "KiB")
        } else {
            (self.size_bytes, "B")
        }
    }
}

/// Operator or literal token produced by the pure-integer Math Notes tokenizer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MathNoteOp {
    Add,
    Sub,
    Mul,
    Div,
    Assign,
    Literal,
}

/// Span-tagged token inside a Math Notes line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MathNoteToken {
    pub op: MathNoteOp,
    pub value: i64,
    pub start_byte: u16,
    pub end_byte: u16,
}

/// Structured evaluation outcome for a Math Notes line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MathNoteResult {
    pub expr_ok: bool,
    pub has_assignment: bool,
    pub var_name: String,
    pub value: i64,
    pub token_count: usize,
    pub error_msg: &'static str,
}

/// Tokenizes and evaluates a pure-integer Math Notes line (with optional `var = expr`).
pub fn analyze_math_note(line: &str) -> (Vec<MathNoteToken>, MathNoteResult) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return (
            Vec::new(),
            MathNoteResult {
                expr_ok: false,
                has_assignment: false,
                var_name: String::new(),
                value: 0,
                token_count: 0,
                error_msg: "empty math note",
            },
        );
    }

    let (has_assignment, var_name, expr_str, expr_offset) = match trimmed.find('=') {
        Some(eq_pos) => {
            let lhs = trimmed[..eq_pos].trim();
            let rhs = trimmed[eq_pos + 1..].trim();
            if lhs.is_empty() {
                (false, String::new(), trimmed, 0usize)
            } else {
                let rhs_off = trimmed[eq_pos + 1..]
                    .find(rhs)
                    .map(|rel| eq_pos + 1 + rel)
                    .unwrap_or(eq_pos + 1);
                (true, String::from(lhs), rhs, rhs_off)
            }
        }
        None => (false, String::new(), trimmed, 0usize),
    };

    let mut tokens = Vec::new();
    if has_assignment {
        if let Some(eq_pos) = trimmed.find('=') {
            tokens.push(MathNoteToken {
                op: MathNoteOp::Assign,
                value: 0,
                start_byte: eq_pos as u16,
                end_byte: (eq_pos + 1) as u16,
            });
        }
    }

    let bytes = expr_str.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() || b == b'(' || b == b')' {
            i += 1;
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            let mut acc: i64 = 0;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                acc = acc
                    .saturating_mul(10)
                    .saturating_add((bytes[i] - b'0') as i64);
                i += 1;
            }
            tokens.push(MathNoteToken {
                op: MathNoteOp::Literal,
                value: acc,
                start_byte: (expr_offset + start) as u16,
                end_byte: (expr_offset + i) as u16,
            });
            continue;
        }
        let op = match b {
            b'+' => Some(MathNoteOp::Add),
            b'-' => Some(MathNoteOp::Sub),
            b'*' => Some(MathNoteOp::Mul),
            b'/' => Some(MathNoteOp::Div),
            _ => None,
        };
        if let Some(kind) = op {
            tokens.push(MathNoteToken {
                op: kind,
                value: 0,
                start_byte: (expr_offset + i) as u16,
                end_byte: (expr_offset + i + 1) as u16,
            });
        }
        i += 1;
    }

    match eval_simple_int_expr(expr_str) {
        Ok(val) => {
            let res = MathNoteResult {
                expr_ok: true,
                has_assignment,
                var_name,
                value: val,
                token_count: tokens.len(),
                error_msg: "",
            };
            (tokens, res)
        }
        Err(msg) => {
            let res = MathNoteResult {
                expr_ok: false,
                has_assignment,
                var_name,
                value: 0,
                token_count: tokens.len(),
                error_msg: msg,
            };
            (tokens, res)
        }
    }
}

/// Standard TOTP time-step window in seconds (`30s` RFC 6238 bucket).
pub const TOTP_PERIOD_SECS: u64 = 30;

/// Shared Passwords app TOTP entry metadata with exact 30-second bucket countdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TotpEntryMeta {
    pub issuer: String,
    pub account: String,
    pub digits: u8,
    pub period_secs: u64,
    pub step_index: u64,
    pub remaining_secs: u8,
    pub code_preview: u32,
}

impl TotpEntryMeta {
    /// Computes pure-integer 30-second TOTP bucket metadata and preview digits for `epoch_secs`.
    pub fn from_epoch(
        issuer: &str,
        account: &str,
        seed: u64,
        epoch_secs: u64,
        digits: u8,
    ) -> Self {
        let clamped_digits = digits.clamp(6, 8);
        let step_index = epoch_secs / TOTP_PERIOD_SECS;
        let elapsed_in_bucket = epoch_secs % TOTP_PERIOD_SECS;
        let remaining_secs = (TOTP_PERIOD_SECS - elapsed_in_bucket) as u8;

        let mut h: u64 = 0xCBF2_9CE4_8422_2325 ^ seed ^ step_index.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for &b in issuer.as_bytes().iter().chain(account.as_bytes().iter()) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
        h ^= h >> 30;
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 27;

        let modulus: u64 = match clamped_digits {
            8 => 100_000_000,
            7 => 10_000_000,
            _ => 1_000_000,
        };
        let code_preview = (h % modulus) as u32;

        Self {
            issuer: String::from(issuer),
            account: String::from(account),
            digits: clamped_digits,
            period_secs: TOTP_PERIOD_SECS,
            step_index,
            remaining_secs,
            code_preview,
        }
    }

    /// Returns `true` when the active 30-second bucket has 5 seconds or fewer remaining.
    pub const fn is_expiring_soon(&self) -> bool {
        self.remaining_secs <= 5
    }

    /// Formats `code_preview` with leading zeros to match `self.digits`.
    pub fn formatted_code(&self) -> String {
        match self.digits {
            8 => format!("{:08}", self.code_preview),
            7 => format!("{:07}", self.code_preview),
            _ => format!("{:06}", self.code_preview),
        }
    }
}

/// Shared Apple Intelligence Writing Tools transform modes across both architectures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritingToolMode {
    Proofread,
    Rewrite,
    Friendly,
    Professional,
    Concise,
    Summarize,
    KeyPoints,
    Table,
}

impl WritingToolMode {
    pub const ALL: [Self; 8] = [
        Self::Proofread,
        Self::Rewrite,
        Self::Friendly,
        Self::Professional,
        Self::Concise,
        Self::Summarize,
        Self::KeyPoints,
        Self::Table,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Proofread => "proofread",
            Self::Rewrite => "rewrite",
            Self::Friendly => "friendly",
            Self::Professional => "professional",
            Self::Concise => "concise",
            Self::Summarize => "summarize",
            Self::KeyPoints => "keypoints",
            Self::Table => "table",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Proofread => "Proofread",
            Self::Rewrite => "Rewrite",
            Self::Friendly => "Friendly",
            Self::Professional => "Professional",
            Self::Concise => "Concise",
            Self::Summarize => "Summarize",
            Self::KeyPoints => "Key Points",
            Self::Table => "Table",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Proofread => "校对",
            Self::Rewrite => "重写",
            Self::Friendly => "友好",
            Self::Professional => "专业",
            Self::Concise => "简洁",
            Self::Summarize => "摘要",
            Self::KeyPoints => "要点",
            Self::Table => "表格",
        }
    }

    pub const fn accent_rgb(self) -> u32 {
        match self {
            Self::Proofread => 0x34D399,
            Self::Rewrite => 0x60A5FA,
            Self::Friendly => 0xFBBF24,
            Self::Professional => 0x818CF8,
            Self::Concise => 0x38BDF8,
            Self::Summarize => 0xC084FC,
            Self::KeyPoints => 0xF472B6,
            Self::Table => 0x2DD4BF,
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        let s = slug.trim();
        for &mode in &Self::ALL {
            if mode.slug().eq_ignore_ascii_case(s) {
                return Some(mode);
            }
        }
        None
    }
}

/// Deterministic preview output for a Writing Tools transform request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WritingToolTransform {
    pub mode: WritingToolMode,
    pub input_chars: usize,
    pub input_words: usize,
    pub output_preview: String,
}

/// Builds a pure-integer deterministic preview of a Writing Tools transform mode.
pub fn preview_writing_tool_transform(mode: WritingToolMode, input: &str) -> WritingToolTransform {
    let trimmed = input.trim();
    let input_chars = trimmed.chars().count();
    let input_words = trimmed.split_whitespace().count();
    let normalized = {
        let mut out = String::new();
        for (idx, word) in trimmed.split_whitespace().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            out.push_str(word);
        }
        out
    };
    let output_preview = match mode {
        WritingToolMode::Proofread => {
            if normalized.is_empty() {
                String::from("[Proofread] No text selected.")
            } else {
                format!("[Proofread] {}", normalized)
            }
        }
        WritingToolMode::Rewrite => {
            format!("[Rewrite] Clearer draft ({} words): {}", input_words, normalized)
        }
        WritingToolMode::Friendly => {
            format!("[Friendly] Warm tone: {}", normalized)
        }
        WritingToolMode::Professional => {
            format!("[Professional] Formal register: {}", normalized)
        }
        WritingToolMode::Concise => {
            let mut short = String::new();
            for (idx, word) in trimmed.split_whitespace().take(6).enumerate() {
                if idx > 0 {
                    short.push(' ');
                }
                short.push_str(word);
            }
            format!("[Concise] {}", short)
        }
        WritingToolMode::Summarize => {
            format!("[Summary] {} chars / {} words captured.", input_chars, input_words)
        }
        WritingToolMode::KeyPoints => {
            let first = trimmed.split_whitespace().next().unwrap_or("-");
            format!("- Lead token: {} ({} words)", first, input_words)
        }
        WritingToolMode::Table => {
            format!("| Mode | Words | Chars | -> | {} | {} | {} |", mode.label_en(), input_words, input_chars)
        }
    };
    WritingToolTransform {
        mode,
        input_chars,
        input_words,
        output_preview,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_24_descriptors_and_slug_roundtrips() {
        assert_eq!(UNIFIED_APP_COUNT, 24);
        assert_eq!(UnifiedAppId::ALL.len(), 24);
        for (idx, app) in UnifiedAppId::ALL.into_iter().enumerate() {
            assert_eq!(app.index(), idx);
            let desc = app.descriptor();
            assert_eq!(UnifiedAppId::from_slug(desc.slug), Some(app));
            assert!(!desc.title_en.is_empty());
            assert!(!desc.title_zh.is_empty());
        }
        assert_eq!(UnifiedAppId::from_slug("MAIL"), Some(UnifiedAppId::Mail));
        assert_eq!(UnifiedAppId::from_slug("homekit") , None);
        assert_eq!(UnifiedAppId::from_slug("home"), Some(UnifiedAppId::HomeIot));
        assert_eq!(UnifiedAppId::from_slug("chat"), Some(UnifiedAppId::MessagesChat));
        assert_eq!(UnifiedAppId::from_slug("unknown-app"), None);
    }

    #[test]
    fn test_interactive_dispatch_command_mutations() {
        let mut st = UnifiedSuiteState::new();
        assert_eq!(st.mail_sent.len(), 1);
        assert!(st.dispatch_command("mail send sec@wmos.io SBAT_Verified").is_ok());
        assert_eq!(st.mail_sent.len(), 2);
        assert_eq!(st.active_app, UnifiedAppId::Mail);

        assert!(st.dispatch_command("contacts add Ada ada@wmos.io").is_ok());
        assert_eq!(st.contacts_dir.last().unwrap().name, "Ada");

        let old_temp = st.weather_temp_c;
        assert!(st.dispatch_command("weather city London").is_ok());
        assert_eq!(st.weather_city, "London");
        assert_ne!(st.weather_forecast[0].high_c, old_temp + 99);

        assert!(st.dispatch_command("maps pin Cupertino_HQ").is_ok());
        assert_eq!(st.maps_waypoints.len(), 3);

        assert!(st.dispatch_command("chat send Hello_ARM64").is_ok());
        assert_eq!(
            st.chat_threads[0].messages.last().unwrap().text,
            "Hello_ARM64"
        );

        assert!(st.dispatch_command("memo record VoiceCheck").is_ok());
        assert_eq!(st.voice_memos.len(), 3);

        let initial_on = st.home_devices[0].active;
        assert!(st.dispatch_command("home toggle 0").is_ok());
        assert_eq!(st.home_devices[0].active, !initial_on);

        assert!(st.dispatch_command("photos select 3").is_ok());
        assert_eq!(st.photos_selected, 3);

        assert!(st.dispatch_command("pdf page 9").is_ok());
        assert_eq!(st.pdf_page, 9);

        assert!(st.dispatch_command("paint tool PixelPen").is_ok());
        assert_eq!(st.paint_tool, "PixelPen");

        assert!(st.dispatch_command("store install org.wmos.xcode").is_ok());
        assert!(st.store_catalog.iter().any(|p| p.id == "org.wmos.xcode" && p.installed));

        assert!(st.dispatch_command("timemachine snapshot snap-test").is_ok());
        assert_eq!(st.timemachine_snapshots.len(), 3);
    }

    #[test]
    fn test_all_72_app_and_form_factor_scenes_clipped() {
        let st = UnifiedSuiteState::new();
        let vp = UnifiedRect::new(20, 24, 300, 210);
        for app in UnifiedAppId::ALL {
            let desktop = st.emit_app_scene(app, UnifiedFormFactor::Desktop, vp, true);
            let tablet = st.emit_app_scene(app, UnifiedFormFactor::Tablet, vp, true);
            let phone = st.emit_app_scene(app, UnifiedFormFactor::Phone, vp, false);
            assert!(!desktop.is_empty());
            assert!(!tablet.is_empty());
            assert!(!phone.is_empty());
            assert_ne!(desktop, tablet);
            assert_ne!(tablet, phone);
            for cmd in desktop.iter().chain(tablet.iter()).chain(phone.iter()) {
                assert!(verify_cmd_in_viewport(cmd, vp));
            }
        }
        assert!(unified_suite_core_selftest());
    }

    #[test]
    fn test_sequoia_v92_shared_descriptors() {
        // 1. Quick Look category inference and binary size units
        assert_eq!(QuickLookCategory::from_path("/src/kernel.rs"), QuickLookCategory::Text);
        assert_eq!(QuickLookCategory::from_path("wallpaper.PNG"), QuickLookCategory::Image);
        assert_eq!(QuickLookCategory::from_path("mix.wav"), QuickLookCategory::Audio);
        assert_eq!(QuickLookCategory::from_path("initramfs.tar"), QuickLookCategory::Archive);
        assert_eq!(QuickLookCategory::from_path("wmos-init.elf"), QuickLookCategory::ElfBinary);
        assert_eq!(QuickLookCategory::from_path("manual.pdf"), QuickLookCategory::Document);
        assert_eq!(QuickLookCategory::from_path("Makefile"), QuickLookCategory::Unknown);

        let ql_small = QuickLookDescriptor::from_file("notes.txt", 512, 12);
        assert_eq!(ql_small.badge, "TEXT");
        assert_eq!(ql_small.formatted_size_unit(), (512, "B"));
        let ql_kib = QuickLookDescriptor::from_file("dump.tar", 4096, 4);
        assert_eq!(ql_kib.formatted_size_unit(), (4, "KiB"));
        let ql_mib = QuickLookDescriptor::from_file("kernel.elf", 3 * 1024 * 1024, 1);
        assert_eq!(ql_mib.formatted_size_unit(), (3, "MiB"));
        assert_ne!(ql_small.accent_rgb, ql_mib.accent_rgb);

        // 2. Math Notes tokenizer & evaluator
        let (toks_assign, res_assign) = analyze_math_note("total = (25 + 15) * 4");
        assert!(res_assign.expr_ok);
        assert!(res_assign.has_assignment);
        assert_eq!(res_assign.var_name, "total");
        assert_eq!(res_assign.value, 160);
        assert!(toks_assign.iter().any(|t| t.op == MathNoteOp::Assign));
        assert!(toks_assign.iter().any(|t| t.op == MathNoteOp::Mul));

        let (_toks_plain, res_plain) = analyze_math_note("100 - 37");
        assert!(res_plain.expr_ok);
        assert!(!res_plain.has_assignment);
        assert_eq!(res_plain.value, 63);

        let (_toks_err, res_err) = analyze_math_note("10 / 0");
        assert!(!res_err.expr_ok);
        assert_eq!(res_err.error_msg, "division by zero");

        // 3. Passwords TOTP 30-second bucket remaining
        let t0 = TotpEntryMeta::from_epoch("WMOS", "alice@wmos.io", 0x1234, 60, 6);
        assert_eq!(t0.period_secs, 30);
        assert_eq!(t0.step_index, 2);
        assert_eq!(t0.remaining_secs, 30);
        assert!(!t0.is_expiring_soon());
        assert_eq!(t0.formatted_code().len(), 6);

        let t_same_bucket = TotpEntryMeta::from_epoch("WMOS", "alice@wmos.io", 0x1234, 86, 6);
        assert_eq!(t_same_bucket.step_index, 2);
        assert_eq!(t_same_bucket.remaining_secs, 4);
        assert!(t_same_bucket.is_expiring_soon());
        assert_eq!(t_same_bucket.code_preview, t0.code_preview);

        let t_next_bucket = TotpEntryMeta::from_epoch("WMOS", "alice@wmos.io", 0x1234, 90, 8);
        assert_eq!(t_next_bucket.step_index, 3);
        assert_eq!(t_next_bucket.remaining_secs, 30);
        assert_eq!(t_next_bucket.formatted_code().len(), 8);

        // 4. Writing Tools all 8 modes round-trip & preview transforms
        assert_eq!(WritingToolMode::ALL.len(), 8);
        for mode in WritingToolMode::ALL {
            assert_eq!(WritingToolMode::from_slug(mode.slug()), Some(mode));
            assert!(!mode.label_en().is_empty());
            assert!(!mode.label_zh().is_empty());
            assert_ne!(mode.accent_rgb(), 0);
            let tr = preview_writing_tool_transform(mode, "  WMOS   Sequoia   parity  ready  ");
            assert_eq!(tr.mode, mode);
            assert_eq!(tr.input_words, 4);
            assert!(!tr.output_preview.is_empty());
        }
        assert_eq!(WritingToolMode::from_slug("unknown-mode"), None);
    }
}
