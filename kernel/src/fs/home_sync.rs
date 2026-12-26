//! Automatic `/Users/wmos` persistent profile hydration and checkpoint sync (`fs/home_sync.rs`).
//!
//! Pure-Rust `#![no_std]` profile persistence manager for WMOS `v86.0.0`.
//! Uses the versioned `WMHOME86` binary manifest format protected by an IEEE 802.3
//! CRC-32 checksum to persist browser bookmarks/cookies, system settings, notes,
//! documents, and Wi-Fi profiles across reboots when a writable FAT32 or ext4
//! disk is attached. Normalizes `/home/wmos` aliases bidirectionally to
//! `/Users/wmos` and surfaces a clear read-only Live ISO banner when no
//! writable backing store is available.

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

/// Binary magic header for the `WMHOME86` profile sync manifest.
pub const WMHOME86_MAGIC: [u8; 8] = *b"WMHOME86";

/// Current `WMHOME86` manifest wire format version.
pub const WMHOME86_VERSION: u16 = 1;

/// Fixed `WMHOME86` header byte length (`magic[8] + version[2] + flags[2] + seq[8] + count[4]`).
pub const WMHOME86_HEADER_LEN: usize = 24;

/// Fixed `WMHOME86` trailing IEEE 802.3 CRC-32 length.
pub const WMHOME86_TRAILER_LEN: usize = 4;

/// Canonical persistent home root path.
pub const CANONICAL_HOME_ROOT: &str = "/Users/wmos";

/// Legacy POSIX home root alias mapped onto [`CANONICAL_HOME_ROOT`].
pub const LEGACY_HOME_ALIAS: &str = "/home/wmos";

/// Relative VFS manifest filename written beneath a mounted writable disk root.
pub const MANIFEST_REL_PATH: &str = ".wmos/home_manifest.wmh86";

/// Banner shown when booted read-only from ISO 9660 without a writable backing disk.
pub const BANNER_LIVE_ISO_READONLY: &str = "Live ISO Mode — Launch Installer to Persist Data";

/// Banner shown when `/Users/wmos` is backed by a writable FAT32 or ext4 disk.
pub const BANNER_PERSISTENT_ACTIVE: &str = "Persistent Home Active (/Users/wmos)";

/// Hard safety cap on serialized manifest entries.
pub const MAX_MANIFEST_ENTRIES: usize = 256;

/// Hard safety cap on normalized path byte length per entry.
pub const MAX_ENTRY_PATH_LEN: usize = 256;

/// Hard safety cap on value payload byte length per entry.
pub const MAX_ENTRY_VALUE_LEN: usize = 65_536;

static FORCE_LIVE_ISO_READONLY: AtomicBool = AtomicBool::new(false);

/// Persistent profile categories stored in a [`HomeManifest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProfileCategory {
    /// Browser bookmarks database or JSON export.
    Bookmarks = 0,
    /// Browser cookies store.
    Cookies = 1,
    /// System and desktop preferences.
    Settings = 2,
    /// User notes.
    Notes = 3,
    /// User documents.
    Documents = 4,
    /// Saved Wi-Fi network profiles.
    WifiProfiles = 5,
}

impl ProfileCategory {
    /// Returns all six supported profile categories in stable wire-tag order.
    pub const fn all() -> [Self; 6] {
        [
            Self::Bookmarks,
            Self::Cookies,
            Self::Settings,
            Self::Notes,
            Self::Documents,
            Self::WifiProfiles,
        ]
    }

    /// Encodes the category as its 1-byte `WMHOME86` wire tag.
    pub const fn as_tag(self) -> u8 {
        self as u8
    }

    /// Decodes a 1-byte `WMHOME86` wire tag into a [`ProfileCategory`].
    pub const fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::Bookmarks),
            1 => Some(Self::Cookies),
            2 => Some(Self::Settings),
            3 => Some(Self::Notes),
            4 => Some(Self::Documents),
            5 => Some(Self::WifiProfiles),
            _ => None,
        }
    }

    /// Returns a human-readable identifier for diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bookmarks => "bookmarks",
            Self::Cookies => "cookies",
            Self::Settings => "settings",
            Self::Notes => "notes",
            Self::Documents => "documents",
            Self::WifiProfiles => "wifi_profiles",
        }
    }
}

/// Active persistence backing mode detected for `/Users/wmos`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackingMode {
    /// Writable FAT32 or ext4 disk is mounted; checkpoints persist across reboots.
    WritableDisk,
    /// Booted read-only from Live ISO 9660; user must run the installer to persist changes.
    LiveIsoReadOnly,
    /// Volatile RAMFS-only mode with no backing disk image attached.
    MemoryOnly,
}

/// Single key-value / file record inside a [`HomeManifest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomeEntry {
    pub category: ProfileCategory,
    pub path: String,
    pub value: Vec<u8>,
}

/// Parsed or staged `WMHOME86` profile synchronization manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomeManifest {
    pub magic: [u8; 8],
    pub version: u16,
    pub flags: u16,
    pub sequence: u64,
    pub entries: Vec<HomeEntry>,
    pub checksum: u32,
}

impl Default for HomeManifest {
    fn default() -> Self {
        Self::new(0)
    }
}

impl HomeManifest {
    /// Creates an empty `WMHOME86` manifest at the given sequence number.
    pub fn new(sequence: u64) -> Self {
        let mut manifest = Self {
            magic: WMHOME86_MAGIC,
            version: WMHOME86_VERSION,
            flags: 0,
            sequence,
            entries: Vec::new(),
            checksum: 0,
        };
        if let Ok(encoded) = encode_manifest_bytes(&manifest) {
            manifest.checksum = read_trailer_crc32(&encoded);
        }
        manifest
    }

    /// Inserts or updates a normalized entry in the manifest.
    pub fn upsert(
        &mut self,
        category: ProfileCategory,
        raw_path: &str,
        value: Vec<u8>,
    ) -> Result<String, &'static str> {
        if value.len() > MAX_ENTRY_VALUE_LEN {
            return Err("Profile entry value exceeds limit");
        }
        let norm = normalize_home_path(raw_path)?;
        if let Some(existing) = self.entries.iter_mut().find(|e| e.path == norm) {
            existing.category = category;
            existing.value = value;
            return Ok(norm);
        }
        if self.entries.len() >= MAX_MANIFEST_ENTRIES {
            return Err("Profile manifest entry table full");
        }
        self.entries.push(HomeEntry {
            category,
            path: norm.clone(),
            value,
        });
        Ok(norm)
    }

    /// Looks up an entry by canonical `/Users/wmos/...` or alias `/home/wmos/...` path.
    pub fn get(&self, raw_path: &str) -> Option<&HomeEntry> {
        let norm = normalize_home_path(raw_path).ok()?;
        self.entries.iter().find(|e| e.path == norm)
    }

    /// Returns all entries belonging to `category`.
    pub fn entries_by_category(&self, category: ProfileCategory) -> Vec<&HomeEntry> {
        self.entries
            .iter()
            .filter(|e| e.category == category)
            .collect()
    }

    /// Computes the IEEE 802.3 CRC-32 checksum over the serialized manifest body.
    pub fn compute_crc32(&self) -> Result<u32, &'static str> {
        let bytes = encode_manifest_bytes(self)?;
        Ok(read_trailer_crc32(&bytes))
    }
}

/// Stateful `/Users/wmos` profile hydration and checkpoint synchronization engine.
pub struct HomeSyncEngine {
    mode: BackingMode,
    manifest: HomeManifest,
    dirty: bool,
    last_checkpoint_seq: u64,
}

impl Default for HomeSyncEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl HomeSyncEngine {
    /// Constructs a new engine starting in [`BackingMode::MemoryOnly`] with an empty manifest.
    pub fn new() -> Self {
        Self {
            mode: BackingMode::MemoryOnly,
            manifest: HomeManifest::new(0),
            dirty: false,
            last_checkpoint_seq: 0,
        }
    }

    /// Determines and caches the backing mode from mount and read-only flags.
    pub fn detect_backing_mode(
        &mut self,
        disk_mounted: bool,
        ext4_mounted: bool,
        disk_readonly: bool,
    ) -> BackingMode {
        let mode = if disk_readonly {
            BackingMode::LiveIsoReadOnly
        } else if disk_mounted || ext4_mounted {
            BackingMode::WritableDisk
        } else {
            BackingMode::MemoryOnly
        };
        self.mode = mode;
        mode
    }

    /// Returns the currently cached [`BackingMode`].
    pub fn mode(&self) -> BackingMode {
        self.mode
    }

    /// Returns `true` if in-memory profile changes have not yet been checkpointed.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Returns the current manifest sequence number.
    pub fn sequence(&self) -> u64 {
        self.manifest.sequence
    }

    /// Returns the sequence number of the last completed checkpoint or hydration.
    pub fn last_checkpoint_seq(&self) -> u64 {
        self.last_checkpoint_seq
    }

    /// Returns an immutable reference to the active [`HomeManifest`].
    pub fn manifest(&self) -> &HomeManifest {
        &self.manifest
    }

    /// Returns the UI persistence banner corresponding to the engine's current backing mode.
    pub fn banner(&self) -> &'static str {
        banner_for_mode(self.mode)
    }

    /// Marks the manifest dirty so the next writable checkpoint persists updates.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Stores or updates a profile entry (normalizing `/home/wmos` aliases) and marks dirty.
    pub fn set_entry(
        &mut self,
        category: ProfileCategory,
        raw_path: &str,
        value: Vec<u8>,
    ) -> Result<String, &'static str> {
        let norm = self.manifest.upsert(category, raw_path, value)?;
        self.mark_dirty();
        Ok(norm)
    }

    /// Looks up a profile entry using either `/Users/wmos/...` or `/home/wmos/...`.
    pub fn get_entry(&self, raw_path: &str) -> Option<&HomeEntry> {
        self.manifest.get(raw_path)
    }

    /// Serializes the active manifest to the `WMHOME86` wire format with trailer CRC-32.
    pub fn serialize_manifest(&self) -> Result<Vec<u8>, &'static str> {
        encode_manifest_bytes(&self.manifest)
    }

    /// Parses and validates a `WMHOME86` byte image, atomically replacing the active manifest.
    pub fn hydrate_from_bytes(&mut self, raw: &[u8]) -> Result<usize, &'static str> {
        let parsed = decode_manifest_bytes(raw)?;
        let count = parsed.entries.len();
        self.last_checkpoint_seq = parsed.sequence;
        self.manifest = parsed;
        self.dirty = false;
        Ok(count)
    }

    /// Serializes a new checkpoint iff changes are dirty and the backing store is writable.
    ///
    /// Returns `Ok(None)` when clean or when booted in [`BackingMode::LiveIsoReadOnly`] /
    /// [`BackingMode::MemoryOnly`]. On [`BackingMode::WritableDisk`], advances the monotonic
    /// sequence counter, refreshes the CRC-32 checksum, clears `dirty`, and returns the
    /// ready-to-write `WMHOME86` bytes.
    pub fn checkpoint_if_writable(&mut self) -> Result<Option<Vec<u8>>, &'static str> {
        if !self.dirty || self.mode != BackingMode::WritableDisk {
            return Ok(None);
        }
        let next_seq = self.manifest.sequence.wrapping_add(1);
        let mut staged = self.manifest.clone();
        staged.sequence = next_seq;
        let bytes = encode_manifest_bytes(&staged)?;
        staged.checksum = read_trailer_crc32(&bytes);
        self.manifest = staged;
        self.last_checkpoint_seq = next_seq;
        self.dirty = false;
        Ok(Some(bytes))
    }

    /// Attempts to hydrate the manifest from a mounted writable `/disk/` or `/ext4/` volume.
    #[cfg(not(test))]
    pub fn hydrate_from_vfs(&mut self) -> Result<usize, &'static str> {
        let mode = self.detect_backing_mode(
            super::is_disk_mounted(),
            super::is_ext4_mounted(),
            is_live_iso_readonly(),
        );
        if mode != BackingMode::WritableDisk {
            return Ok(0);
        }
        let path = if super::is_disk_mounted() {
            alloc::format!("disk/{}", MANIFEST_REL_PATH)
        } else {
            alloc::format!("ext4/{}", MANIFEST_REL_PATH)
        };
        let Some(raw) = super::read(&path) else {
            return Ok(0);
        };
        self.hydrate_from_bytes(&raw)
    }

    /// Persists dirty profile state to the mounted writable `/disk/` or `/ext4/` volume.
    #[cfg(not(test))]
    pub fn checkpoint_to_vfs(&mut self) -> Result<bool, &'static str> {
        self.detect_backing_mode(
            super::is_disk_mounted(),
            super::is_ext4_mounted(),
            is_live_iso_readonly(),
        );
        let Some(bytes) = self.checkpoint_if_writable()? else {
            return Ok(false);
        };
        let target = if super::is_disk_mounted() {
            alloc::format!("disk/{}", MANIFEST_REL_PATH)
        } else if super::is_ext4_mounted() {
            alloc::format!("ext4/{}", MANIFEST_REL_PATH)
        } else {
            return Err("No writable backing volume");
        };
        if let Err(err) = super::write(&target, &bytes) {
            self.dirty = true;
            return Err(err);
        }
        Ok(true)
    }
}

/// Normalizes `/home/wmos/...` (and unprefixed `home/wmos/...` or `Users/wmos/...`)
/// to canonical `/Users/wmos/...` form, rejecting path traversal and paths outside home.
pub fn normalize_home_path(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("Invalid home path");
    }

    let mut segments: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err("Path traversal not allowed");
        }
        segments.push(seg);
    }

    if segments.len() < 2 {
        return Err("Path outside /Users/wmos");
    }

    let is_canonical = segments[0] == "Users" && segments[1] == "wmos";
    let is_legacy = segments[0] == "home" && segments[1] == "wmos";
    if !is_canonical && !is_legacy {
        return Err("Path outside /Users/wmos");
    }

    let mut out = String::from(CANONICAL_HOME_ROOT);
    for seg in &segments[2..] {
        out.push('/');
        out.push_str(seg);
    }
    if out.len() > MAX_ENTRY_PATH_LEN {
        return Err("Normalized home path too long");
    }
    Ok(out)
}

/// Maps a `/Users/wmos/...` or `/home/wmos/...` path to its legacy `/home/wmos/...` alias.
pub fn to_legacy_home_alias(raw: &str) -> Result<String, &'static str> {
    let norm = normalize_home_path(raw)?;
    let suffix = norm.strip_prefix(CANONICAL_HOME_ROOT).unwrap_or("");
    let mut out = String::from(LEGACY_HOME_ALIAS);
    out.push_str(suffix);
    Ok(out)
}

/// Returns the user-facing persistence status banner for the provided [`BackingMode`].
pub const fn banner_for_mode(mode: BackingMode) -> &'static str {
    match mode {
        BackingMode::WritableDisk => BANNER_PERSISTENT_ACTIVE,
        BackingMode::LiveIsoReadOnly | BackingMode::MemoryOnly => BANNER_LIVE_ISO_READONLY,
    }
}

/// Overrides the Live ISO read-only indicator (used during boot detection and tests).
pub fn set_live_iso_readonly(ro: bool) {
    FORCE_LIVE_ISO_READONLY.store(ro, Ordering::Release);
}

/// Returns `true` when booted read-only from ISO 9660 with no writable persistence disk.
#[cfg(not(test))]
pub fn is_live_iso_readonly() -> bool {
    FORCE_LIVE_ISO_READONLY.load(Ordering::Acquire)
        || super::is_disk_readonly()
        || (!super::is_disk_mounted() && !super::is_ext4_mounted())
}

/// Returns `true` when the read-only Live ISO override flag is set (unit test build).
#[cfg(test)]
pub fn is_live_iso_readonly() -> bool {
    FORCE_LIVE_ISO_READONLY.load(Ordering::Acquire)
}

/// Returns the current system persistence banner string.
pub fn persistence_banner() -> &'static str {
    if is_live_iso_readonly() {
        BANNER_LIVE_ISO_READONLY
    } else {
        BANNER_PERSISTENT_ACTIVE
    }
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

fn read_trailer_crc32(encoded: &[u8]) -> u32 {
    if encoded.len() < WMHOME86_TRAILER_LEN {
        return 0;
    }
    let off = encoded.len() - WMHOME86_TRAILER_LEN;
    u32::from_le_bytes([
        encoded[off],
        encoded[off + 1],
        encoded[off + 2],
        encoded[off + 3],
    ])
}

fn encode_manifest_bytes(manifest: &HomeManifest) -> Result<Vec<u8>, &'static str> {
    if manifest.entries.len() > MAX_MANIFEST_ENTRIES {
        return Err("Profile manifest entry table full");
    }

    let mut out = Vec::with_capacity(WMHOME86_HEADER_LEN + WMHOME86_TRAILER_LEN + manifest.entries.len() * 32);
    out.extend_from_slice(&WMHOME86_MAGIC);
    out.extend_from_slice(&WMHOME86_VERSION.to_le_bytes());
    out.extend_from_slice(&manifest.flags.to_le_bytes());
    out.extend_from_slice(&manifest.sequence.to_le_bytes());
    let count = u32::try_from(manifest.entries.len()).map_err(|_| "Entry count overflow")?;
    out.extend_from_slice(&count.to_le_bytes());

    for entry in &manifest.entries {
        let norm = normalize_home_path(&entry.path)?;
        let path_bytes = norm.as_bytes();
        let path_len = u16::try_from(path_bytes.len()).map_err(|_| "Entry path too long")?;
        if entry.value.len() > MAX_ENTRY_VALUE_LEN {
            return Err("Profile entry value exceeds limit");
        }
        let val_len = u32::try_from(entry.value.len()).map_err(|_| "Entry value too large")?;
        out.push(entry.category.as_tag());
        out.push(0);
        out.extend_from_slice(&path_len.to_le_bytes());
        out.extend_from_slice(&val_len.to_le_bytes());
        out.extend_from_slice(path_bytes);
        out.extend_from_slice(&entry.value);
    }

    let crc = crc32_ieee(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    Ok(out)
}

fn decode_manifest_bytes(raw: &[u8]) -> Result<HomeManifest, &'static str> {
    if raw.len() < WMHOME86_HEADER_LEN + WMHOME86_TRAILER_LEN {
        return Err("WMHOME86 buffer too short");
    }

    let body_len = raw.len() - WMHOME86_TRAILER_LEN;
    let body = &raw[..body_len];
    let stored_crc = read_trailer_crc32(raw);
    let computed_crc = crc32_ieee(body);
    if stored_crc != computed_crc {
        return Err("WMHOME86 CRC32 mismatch");
    }

    let mut magic = [0u8; 8];
    magic.copy_from_slice(&body[0..8]);
    if magic != WMHOME86_MAGIC {
        return Err("WMHOME86 invalid magic");
    }

    let version = u16::from_le_bytes([body[8], body[9]]);
    if version != WMHOME86_VERSION {
        return Err("WMHOME86 unsupported version");
    }

    let flags = u16::from_le_bytes([body[10], body[11]]);
    let sequence = u64::from_le_bytes([
        body[12], body[13], body[14], body[15], body[16], body[17], body[18], body[19],
    ]);
    let entry_count = u32::from_le_bytes([body[20], body[21], body[22], body[23]]) as usize;
    if entry_count > MAX_MANIFEST_ENTRIES {
        return Err("WMHOME86 entry count exceeds limit");
    }

    let mut cursor = WMHOME86_HEADER_LEN;
    let mut entries = Vec::with_capacity(entry_count);

    for _ in 0..entry_count {
        if body.len().saturating_sub(cursor) < 8 {
            return Err("WMHOME86 truncated entry header");
        }
        let category =
            ProfileCategory::from_tag(body[cursor]).ok_or("WMHOME86 invalid category tag")?;
        let path_len = u16::from_le_bytes([body[cursor + 2], body[cursor + 3]]) as usize;
        let val_len = u32::from_le_bytes([
            body[cursor + 4],
            body[cursor + 5],
            body[cursor + 6],
            body[cursor + 7],
        ]) as usize;
        cursor += 8;

        if path_len > MAX_ENTRY_PATH_LEN || val_len > MAX_ENTRY_VALUE_LEN {
            return Err("WMHOME86 entry length exceeds limit");
        }
        let total_entry = path_len
            .checked_add(val_len)
            .ok_or("WMHOME86 entry length overflow")?;
        if body.len().saturating_sub(cursor) < total_entry {
            return Err("WMHOME86 truncated entry payload");
        }

        let path_str = core::str::from_utf8(&body[cursor..cursor + path_len])
            .map_err(|_| "WMHOME86 invalid UTF-8 path")?;
        let norm_path = normalize_home_path(path_str)?;
        cursor += path_len;

        let value = body[cursor..cursor + val_len].to_vec();
        cursor += val_len;

        entries.push(HomeEntry {
            category,
            path: norm_path,
            value,
        });
    }

    if cursor != body.len() {
        return Err("WMHOME86 trailing unexpected bytes");
    }

    Ok(HomeManifest {
        magic,
        version,
        flags,
        sequence,
        entries,
        checksum: stored_crc,
    })
}

/// Self-test verifying `v86.0.0` `/Users/wmos` alias normalization, `WMHOME86`
/// serialization/hydration across all 6 categories, CRC-32 corruption rejection,
/// dirty-tracking checkpoint gating, and read-only Live ISO banner detection.
pub fn home_profile_sync_v86_selftest() -> bool {
    // 1. Bidirectional alias normalization & traversal rejection
    let Ok(norm_a) = normalize_home_path("/home/wmos//Documents/report.md") else {
        return false;
    };
    if norm_a != "/Users/wmos/Documents/report.md" {
        return false;
    }
    let Ok(norm_b) = normalize_home_path("Users/wmos/./Notes/tasks.txt") else {
        return false;
    };
    if norm_b != "/Users/wmos/Notes/tasks.txt" {
        return false;
    }
    let Ok(alias_a) = to_legacy_home_alias(&norm_a) else {
        return false;
    };
    if alias_a != "/home/wmos/Documents/report.md" {
        return false;
    }
    if normalize_home_path("/home/wmos/../etc/passwd").is_ok() {
        return false;
    }
    if normalize_home_path("/home/wmos2/evil").is_ok() {
        return false;
    }
    if normalize_home_path("/Users/other/secret").is_ok() {
        return false;
    }

    // 2. Populate all 6 ProfileCategory variants via mixed aliases
    let mut writer = HomeSyncEngine::new();
    let samples: [(ProfileCategory, &str, &[u8]); 6] = [
        (
            ProfileCategory::Bookmarks,
            "/home/wmos/Library/Browser/bookmarks.json",
            b"[{\"title\":\"WMOS\"}]",
        ),
        (
            ProfileCategory::Cookies,
            "/Users/wmos/Library/Browser/cookies.db",
            b"SID=abc123;Path=/",
        ),
        (
            ProfileCategory::Settings,
            "/home/wmos/Library/Preferences/system.cfg",
            b"theme=liquid_glass\n",
        ),
        (
            ProfileCategory::Notes,
            "/Users/wmos/Notes/welcome.txt",
            b"hello persistent home",
        ),
        (
            ProfileCategory::Documents,
            "/home/wmos/Documents/plan.md",
            b"# v86 roadmap",
        ),
        (
            ProfileCategory::WifiProfiles,
            "/Users/wmos/Library/Network/wifi.profiles",
            b"ssid=WMOS-Lab\n",
        ),
    ];

    for (cat, path, data) in samples {
        if writer.set_entry(cat, path, data.to_vec()).is_err() {
            return false;
        }
    }
    if !writer.is_dirty() {
        return false;
    }

    // 3. Checkpoint blocked when read-only Live ISO or MemoryOnly
    writer.detect_backing_mode(false, false, true);
    if writer.mode() != BackingMode::LiveIsoReadOnly {
        return false;
    }
    if writer.banner() != BANNER_LIVE_ISO_READONLY {
        return false;
    }
    match writer.checkpoint_if_writable() {
        Ok(None) => {}
        _ => return false,
    }
    if !writer.is_dirty() {
        return false;
    }

    writer.detect_backing_mode(false, false, false);
    if writer.mode() != BackingMode::MemoryOnly {
        return false;
    }
    match writer.checkpoint_if_writable() {
        Ok(None) => {}
        _ => return false,
    }

    // 4. Writable disk checkpoint advances sequence and clears dirty flag
    writer.detect_backing_mode(true, false, false);
    if writer.mode() != BackingMode::WritableDisk {
        return false;
    }
    if writer.banner() != BANNER_PERSISTENT_ACTIVE {
        return false;
    }
    let blob = match writer.checkpoint_if_writable() {
        Ok(Some(b)) => b,
        _ => return false,
    };
    if writer.is_dirty() || writer.sequence() != 1 || writer.last_checkpoint_seq() != 1 {
        return false;
    }
    // Second checkpoint with no new mutations must be a no-op
    match writer.checkpoint_if_writable() {
        Ok(None) => {}
        _ => return false,
    }

    // 5. Hydrate round-trip across all 6 categories
    let mut reader = HomeSyncEngine::new();
    let Ok(hydrated) = reader.hydrate_from_bytes(&blob) else {
        return false;
    };
    if hydrated != 6 || reader.sequence() != 1 || reader.is_dirty() {
        return false;
    }
    for cat in ProfileCategory::all() {
        if reader.manifest().entries_by_category(cat).len() != 1 {
            return false;
        }
    }
    if reader
        .get_entry("/home/wmos/Library/Preferences/system.cfg")
        .map(|e| e.value.as_slice())
        != Some(b"theme=liquid_glass\n")
    {
        return false;
    }
    if reader
        .get_entry("/Users/wmos/Library/Browser/bookmarks.json")
        .map(|e| e.value.as_slice())
        != Some(b"[{\"title\":\"WMOS\"}]")
    {
        return false;
    }

    // 6. CRC-32 corruption rejection must leave reader state intact
    let mut corrupted = blob.clone();
    let mid = corrupted.len() / 2;
    corrupted[mid] ^= 0x5A;
    if reader.hydrate_from_bytes(&corrupted).is_ok() {
        return false;
    }
    if reader.manifest().entries.len() != 6 || reader.sequence() != 1 {
        return false;
    }

    // Bad magic rejection
    let mut bad_magic = blob;
    bad_magic[0] = b'X';
    if reader.hydrate_from_bytes(&bad_magic).is_ok() {
        return false;
    }

    // 7. Global Live ISO banner check with clean restoration
    let prev_flag = FORCE_LIVE_ISO_READONLY.load(Ordering::Acquire);
    set_live_iso_readonly(true);
    let ro_ok = is_live_iso_readonly() && persistence_banner() == BANNER_LIVE_ISO_READONLY;
    set_live_iso_readonly(prev_flag);
    if !ro_ok {
        return false;
    }

    true
}
