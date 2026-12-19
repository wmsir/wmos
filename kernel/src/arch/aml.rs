//! Authentic ACPI 6.4 AML Bytecode Parser & Evaluator (`arch/aml.rs`).
//!
//! Parses DSDT/SSDT ACPI Machine Language (AML) definition blocks using 100% integer
//! `#![no_std]` Rust:
//! - Full 1..4-byte ACPI `PkgLength` lead-byte decoding with strict reserved-bit and bounds checks
//! - Complete `NameString` resolution (`RootChar '\'`, `ParentPrefixChar '^'`, single `NameSeg`,
//!   `DualNamePrefix 0x2E`, and `MultiNamePrefix 0x2F`)
//! - Structural namespace opcodes: `NameOp (0x08)`, `ScopeOp (0x10)`, `MethodOp (0x14)`,
//!   `DeviceOp (0x5B 0x82)`, plus `OpRegion`, `Field`, `Mutex`, `Processor`, `PowerRes`,
//!   `ThermalZone`, and `Alias`
//! - Data & expression encodings: `ZeroOp (0x00)`, `OneOp (0x01)`, `OnesOp (0xFF)`,
//!   `BytePrefix (0x0A)`, `WordPrefix (0x0B)`, `DWordPrefix (0x0C)`, `StringPrefix (0x0D)`,
//!   `QWordPrefix (0x0E)`, `BufferOp (0x11)`, `PackageOp (0x12)`, `VarPackageOp (0x13)`,
//!   and bounded zero-argument `Method` execution (`ReturnOp`, `Local0..Local7`, `StoreOp`,
//!   integer ALU ops, `IfOp`/`ElseOp`)
//! - Device property extraction for `_HID` (compressed 32-bit EISA PNP ID decoding),
//!   `_STA` device status, `_PRT` PCI IRQ Routing Table, and `_BST` battery telemetry.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

const ACPI_SDT_HEADER_LEN: usize = 36;
const MAX_AML_DEPTH: usize = 32;
const MAX_PACKAGE_ELEMENTS: usize = 256;
const MAX_BUFFER_LEN: usize = 65_536;
const MAX_STRING_LEN: usize = 4_096;
const MAX_NAME_SEGMENTS: usize = 64;
const MAX_METHOD_STEPS: usize = 256;

// Primary AML opcodes (ACPI 6.4 Section 20.3)
const OP_ZERO: u8 = 0x00;
const OP_ONE: u8 = 0x01;
const OP_ALIAS: u8 = 0x06;
const OP_NAME: u8 = 0x08;
const OP_BYTE_PREFIX: u8 = 0x0A;
const OP_WORD_PREFIX: u8 = 0x0B;
const OP_DWORD_PREFIX: u8 = 0x0C;
const OP_STRING_PREFIX: u8 = 0x0D;
const OP_QWORD_PREFIX: u8 = 0x0E;
const OP_SCOPE: u8 = 0x10;
const OP_BUFFER: u8 = 0x11;
const OP_PACKAGE: u8 = 0x12;
const OP_VAR_PACKAGE: u8 = 0x13;
const OP_METHOD: u8 = 0x14;
const OP_DUAL_NAME_PREFIX: u8 = 0x2E;
const OP_MULTI_NAME_PREFIX: u8 = 0x2F;
const OP_EXT_PREFIX: u8 = 0x5B;
const OP_ROOT_CHAR: u8 = 0x5C;
const OP_PARENT_PREFIX: u8 = 0x5E;
const OP_LOCAL0: u8 = 0x60;
const OP_LOCAL7: u8 = 0x67;
const OP_STORE: u8 = 0x70;
const OP_ADD: u8 = 0x72;
const OP_SUBTRACT: u8 = 0x74;
const OP_SHIFT_LEFT: u8 = 0x79;
const OP_SHIFT_RIGHT: u8 = 0x7A;
const OP_AND: u8 = 0x7B;
const OP_OR: u8 = 0x7D;
const OP_IF: u8 = 0xA0;
const OP_ELSE: u8 = 0xA1;
const OP_NOOP: u8 = 0xA3;
const OP_RETURN: u8 = 0xA4;
const OP_ONES: u8 = 0xFF;

// Extended AML opcodes preceded by 0x5B
const EXT_OP_MUTEX: u8 = 0x01;
const EXT_OP_EVENT: u8 = 0x02;
const EXT_OP_REVISION: u8 = 0x30;
const EXT_OP_OPREGION: u8 = 0x80;
const EXT_OP_FIELD: u8 = 0x81;
const EXT_OP_DEVICE: u8 = 0x82;
const EXT_OP_PROCESSOR: u8 = 0x83;
const EXT_OP_POWER_RES: u8 = 0x84;
const EXT_OP_THERMAL_ZONE: u8 = 0x85;

/// Evaluated ACPI AML data object value.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AmlValue {
    Integer(u64),
    String(String),
    Package(Vec<AmlValue>),
    Buffer(Vec<u8>),
}

impl AmlValue {
    /// Returns the integer payload if this value is [`AmlValue::Integer`].
    #[allow(dead_code)]
    pub fn as_integer(&self) -> Option<u64> {
        match self {
            Self::Integer(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the string slice if this value is [`AmlValue::String`].
    #[allow(dead_code)]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns the package element slice if this value is [`AmlValue::Package`].
    #[allow(dead_code)]
    pub fn as_package(&self) -> Option<&[AmlValue]> {
        match self {
            Self::Package(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    /// Returns the raw byte slice if this value is [`AmlValue::Buffer`].
    #[allow(dead_code)]
    pub fn as_buffer(&self) -> Option<&[u8]> {
        match self {
            Self::Buffer(bytes) => Some(bytes.as_slice()),
            _ => None,
        }
    }
}

/// Decoded PCI Interrupt Routing Table (`_PRT`) entry (ACPI 6.4 Section 6.2.13).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrtEntry {
    pub address: u64,
    pub pin: u8,
    pub source_gsi: u32,
}

impl PrtEntry {
    /// Extracts the PCI device slot number from the high 16 bits of `_PRT` `address`.
    #[allow(dead_code)]
    pub const fn pci_device(&self) -> u16 {
        ((self.address >> 16) & 0xFFFF) as u16
    }
}

/// Decoded ACPI `_BST` Control Method Battery status package (ACPI 6.4 Section 10.2.2.6).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryBst {
    pub state: u32,
    pub present_rate: u32,
    pub remaining_capacity: u32,
    pub present_voltage: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AmlNode {
    Scope,
    Device,
    Value(AmlValue),
    Method { flags: u8, body: Vec<u8> },
    Alias(String),
}

/// Hierarchical ACPI AML namespace populated by [`parse_aml_table`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmlNamespace {
    nodes: BTreeMap<String, AmlNode>,
}

impl Default for AmlNamespace {
    fn default() -> Self {
        Self::new()
    }
}

impl AmlNamespace {
    /// Creates an empty AML namespace containing only the root scope `"\\"`.
    #[allow(dead_code)]
    pub fn new() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(String::from("\\"), AmlNode::Scope);
        Self { nodes }
    }

    /// Returns the total number of parsed namespace entries (excluding the implicit root scope).
    #[allow(dead_code)]
    pub fn node_count(&self) -> usize {
        self.nodes.len().saturating_sub(1)
    }

    /// Returns `true` if `path` exists in the namespace.
    #[allow(dead_code)]
    pub fn contains(&self, path: &str) -> bool {
        let key = normalize_path(path);
        self.nodes.contains_key(&key)
    }

    /// Returns the static [`AmlValue`] bound to a `NameOp` object at `path`.
    #[allow(dead_code)]
    pub fn get(&self, path: &str) -> Option<&AmlValue> {
        let key = normalize_path(path);
        match self.nodes.get(&key)? {
            AmlNode::Value(val) => Some(val),
            AmlNode::Alias(target) => match self.nodes.get(target)? {
                AmlNode::Value(val) => Some(val),
                _ => None,
            },
            _ => None,
        }
    }

    /// Evaluates either a `NameOp` data object or a zero-argument `MethodOp` at `path`.
    #[allow(dead_code)]
    pub fn eval(&self, path: &str) -> Option<AmlValue> {
        let key = normalize_path(path);
        let node = self.nodes.get(&key)?;
        match node {
            AmlNode::Value(val) => Some(val.clone()),
            AmlNode::Method { flags, body } => {
                if (flags & 0x07) != 0 {
                    return None;
                }
                let scope = parent_segments_from_canonical(&key);
                eval_method_body(self, &scope, body, 0).ok()
            }
            AmlNode::Alias(target) => self.eval(target),
            AmlNode::Scope | AmlNode::Device => None,
        }
    }

    /// Lists canonical paths of all `DeviceOp` nodes discovered in this namespace.
    #[allow(dead_code)]
    pub fn devices(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (path, node) in &self.nodes {
            if matches!(node, AmlNode::Device) {
                out.push(path.clone());
            }
        }
        out
    }

    /// Returns the decoded `_HID` string (EISA 7-char PNP ID or ASCII string) for `device_path`.
    #[allow(dead_code)]
    pub fn device_hid(&self, device_path: &str) -> Option<String> {
        let child = join_child_path(device_path, "_HID");
        match self.eval(&child)? {
            AmlValue::Integer(raw) => {
                let bytes = decode_eisa_id(raw as u32);
                core::str::from_utf8(&bytes).ok().map(String::from)
            }
            AmlValue::String(s) => Some(s),
            _ => None,
        }
    }

    /// Evaluates `_STA` (device status bitmask) for `device_path`, if explicitly defined.
    #[allow(dead_code)]
    pub fn device_sta(&self, device_path: &str) -> Option<u32> {
        let child = join_child_path(device_path, "_STA");
        self.eval(&child)?.as_integer().map(|v| v as u32)
    }

    /// Finds all device paths whose decoded `_HID` matches `target_hid` (for example `"PNP0C0A"`).
    #[allow(dead_code)]
    pub fn find_devices_by_hid(&self, target_hid: &str) -> Vec<String> {
        let mut out = Vec::new();
        for dev in self.devices() {
            if self.device_hid(&dev).as_deref() == Some(target_hid) {
                out.push(dev);
            }
        }
        out
    }

    /// Evaluates and decodes `_PRT` PCI IRQ Routing Table entries under `device_path`.
    #[allow(dead_code)]
    pub fn pci_routing_table(&self, device_path: &str) -> Vec<PrtEntry> {
        let child = join_child_path(device_path, "_PRT");
        let Some(AmlValue::Package(entries)) = self.eval(&child) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries {
            let AmlValue::Package(fields) = entry else {
                continue;
            };
            if fields.len() < 4 {
                continue;
            }
            let Some(address) = fields[0].as_integer() else {
                continue;
            };
            let Some(pin_raw) = fields[1].as_integer() else {
                continue;
            };
            if pin_raw > 3 {
                continue;
            }
            let Some(source_index) = fields[3].as_integer() else {
                continue;
            };
            // Direct GSI routing uses Source == Integer(0); link devices carry a NameString.
            let is_direct_gsi = fields[2].as_integer() == Some(0);
            if is_direct_gsi || fields[2].as_str().is_some() {
                out.push(PrtEntry {
                    address,
                    pin: pin_raw as u8,
                    source_gsi: source_index as u32,
                });
            }
        }
        out
    }

    /// Collects all `_PRT` PCI routing entries across every device in the namespace.
    #[allow(dead_code)]
    pub fn all_prt_entries(&self) -> Vec<PrtEntry> {
        let mut out = Vec::new();
        for dev in self.devices() {
            out.extend(self.pci_routing_table(&dev));
        }
        out
    }

    /// Evaluates and decodes `_BST` battery status telemetry under `device_path`.
    #[allow(dead_code)]
    pub fn battery_bst(&self, device_path: &str) -> Option<BatteryBst> {
        let child = join_child_path(device_path, "_BST");
        let AmlValue::Package(fields) = self.eval(&child)? else {
            return None;
        };
        if fields.len() < 4 {
            return None;
        }
        Some(BatteryBst {
            state: fields[0].as_integer()? as u32,
            present_rate: fields[1].as_integer()? as u32,
            remaining_capacity: fields[2].as_integer()? as u32,
            present_voltage: fields[3].as_integer()? as u32,
        })
    }
}

/// Decodes a 32-bit ACPI compressed EISA PNP ID (little-endian `u32` as stored in AML `DWord`)
/// into its 7-byte ASCII representation (for example `0x0A0CD041` -> `*b"PNP0C0A"`).
#[allow(dead_code)]
pub fn decode_eisa_id(id: u32) -> [u8; 7] {
    let [b0, b1, b2, b3] = id.to_le_bytes();
    let c0 = ((b0 >> 2) & 0x1F).wrapping_add(0x40);
    let c1 = (((b0 & 0x03) << 3) | ((b1 >> 5) & 0x07)).wrapping_add(0x40);
    let c2 = (b1 & 0x1F).wrapping_add(0x40);
    [
        c0,
        c1,
        c2,
        hex_upper(b2 >> 4),
        hex_upper(b2 & 0x0F),
        hex_upper(b3 >> 4),
        hex_upper(b3 & 0x0F),
    ]
}

/// Encodes a 7-byte uppercase ASCII EISA PNP ID (for example `b"PNP0C0A"`) into its
/// 32-bit ACPI compressed integer representation.
#[allow(dead_code)]
pub fn encode_eisa_id(ascii: &[u8; 7]) -> Option<u32> {
    if !ascii[0].is_ascii_uppercase()
        || !ascii[1].is_ascii_uppercase()
        || !ascii[2].is_ascii_uppercase()
    {
        return None;
    }
    let v0 = ascii[0] - 0x40;
    let v1 = ascii[1] - 0x40;
    let v2 = ascii[2] - 0x40;
    let h0 = parse_hex_nibble(ascii[3])?;
    let h1 = parse_hex_nibble(ascii[4])?;
    let h2 = parse_hex_nibble(ascii[5])?;
    let h3 = parse_hex_nibble(ascii[6])?;

    let b0 = ((v0 & 0x1F) << 2) | ((v1 >> 3) & 0x03);
    let b1 = ((v1 & 0x07) << 5) | (v2 & 0x1F);
    let b2 = (h0 << 4) | h1;
    let b3 = (h2 << 4) | h3;
    Some(u32::from_le_bytes([b0, b1, b2, b3]))
}

#[inline]
const fn hex_upper(nibble: u8) -> u8 {
    let n = nibble & 0x0F;
    if n < 10 {
        b'0' + n
    } else {
        b'A' + (n - 10)
    }
}

#[inline]
const fn parse_hex_nibble(ch: u8) -> Option<u8> {
    match ch {
        b'0'..=b'9' => Some(ch - b'0'),
        b'A'..=b'F' => Some(ch - b'A' + 10),
        b'a'..=b'f' => Some(ch - b'a' + 10),
        _ => None,
    }
}

/// Parses an ACPI DSDT/SSDT table (with optional 36-byte ACPI SDT header and mod-256 checksum)
/// or raw AML definition block into an [`AmlNamespace`].
#[allow(dead_code)]
pub fn parse_aml_table(aml_bytes: &[u8]) -> Result<AmlNamespace, &'static str> {
    if aml_bytes.is_empty() {
        return Err("aml: empty bytecode buffer");
    }

    let payload = if aml_bytes.len() >= ACPI_SDT_HEADER_LEN
        && (&aml_bytes[0..4] == b"DSDT" || &aml_bytes[0..4] == b"SSDT")
    {
        let sdt_len = u32::from_le_bytes([
            aml_bytes[4],
            aml_bytes[5],
            aml_bytes[6],
            aml_bytes[7],
        ]) as usize;
        if sdt_len < ACPI_SDT_HEADER_LEN || sdt_len > aml_bytes.len() {
            return Err("aml: invalid SDT table length");
        }
        if !verify_acpi_checksum(&aml_bytes[..sdt_len]) {
            return Err("aml: invalid SDT mod-256 checksum");
        }
        &aml_bytes[ACPI_SDT_HEADER_LEN..sdt_len]
    } else {
        aml_bytes
    };

    let mut ns = AmlNamespace::new();
    let scope: Vec<[u8; 4]> = Vec::new();
    parse_term_list(payload, 0, payload.len(), &scope, &mut ns, 0)?;
    Ok(ns)
}

fn verify_acpi_checksum(table: &[u8]) -> bool {
    let mut sum = 0u8;
    for &b in table {
        sum = sum.wrapping_add(b);
    }
    sum == 0
}

#[inline]
const fn is_lead_name_char(b: u8) -> bool {
    b.is_ascii_uppercase() || b == b'_'
}

#[inline]
const fn is_name_char(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'
}

/// Parses an ACPI 6.4 `PkgLength` (1..=4 bytes) starting at `pos`, returning `(pkg_end, next_pos)`.
fn parse_pkg_length(data: &[u8], pos: usize) -> Result<(usize, usize), &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated PkgLength");
    }
    let lead = data[pos];
    let follow = (lead >> 6) as usize;
    let header_len = 1 + follow;
    if pos + header_len > data.len() {
        return Err("aml: truncated multi-byte PkgLength");
    }

    let pkg_len = if follow == 0 {
        (lead & 0x3F) as usize
    } else {
        if (lead & 0x30) != 0 {
            return Err("aml: non-zero reserved bits in multi-byte PkgLength");
        }
        let mut total = (lead & 0x0F) as usize;
        for i in 0..follow {
            total |= (data[pos + 1 + i] as usize) << (4 + i * 8);
        }
        total
    };

    if pkg_len < header_len {
        return Err("aml: PkgLength smaller than encoding length");
    }
    let pkg_end = pos
        .checked_add(pkg_len)
        .ok_or("aml: PkgLength address overflow")?;
    if pkg_end > data.len() {
        return Err("aml: PkgLength exceeds slice bounds");
    }
    Ok((pkg_end, pos + header_len))
}

struct ParsedName {
    root: bool,
    parent_ups: usize,
    segments: Vec<[u8; 4]>,
}

fn parse_name_seg(data: &[u8], pos: usize) -> Result<([u8; 4], usize), &'static str> {
    if pos + 4 > data.len() {
        return Err("aml: truncated NameSeg");
    }
    let s = [data[pos], data[pos + 1], data[pos + 2], data[pos + 3]];
    if !is_lead_name_char(s[0])
        || !is_name_char(s[1])
        || !is_name_char(s[2])
        || !is_name_char(s[3])
    {
        return Err("aml: invalid NameSeg character");
    }
    Ok((s, pos + 4))
}

fn parse_name_string(data: &[u8], mut pos: usize) -> Result<(ParsedName, usize), &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated NameString");
    }
    let mut root = false;
    let mut parent_ups = 0usize;

    if data[pos] == OP_ROOT_CHAR {
        root = true;
        pos += 1;
    } else {
        while pos < data.len() && data[pos] == OP_PARENT_PREFIX {
            parent_ups += 1;
            if parent_ups > MAX_NAME_SEGMENTS {
                return Err("aml: excessive ParentPrefixChar count");
            }
            pos += 1;
        }
    }

    if pos >= data.len() {
        return Err("aml: truncated NamePath");
    }

    let mut segments = Vec::new();
    match data[pos] {
        OP_ZERO => {
            pos += 1;
        }
        OP_DUAL_NAME_PREFIX => {
            pos += 1;
            let (s0, p1) = parse_name_seg(data, pos)?;
            let (s1, p2) = parse_name_seg(data, p1)?;
            segments.push(s0);
            segments.push(s1);
            pos = p2;
        }
        OP_MULTI_NAME_PREFIX => {
            pos += 1;
            if pos >= data.len() {
                return Err("aml: truncated MultiNamePrefix seg_count");
            }
            let count = data[pos] as usize;
            pos += 1;
            if count == 0 || count > MAX_NAME_SEGMENTS {
                return Err("aml: invalid MultiNamePrefix segment count");
            }
            for _ in 0..count {
                let (seg, next_pos) = parse_name_seg(data, pos)?;
                segments.push(seg);
                pos = next_pos;
            }
        }
        b if is_lead_name_char(b) => {
            let (seg, next_pos) = parse_name_seg(data, pos)?;
            segments.push(seg);
            pos = next_pos;
        }
        _ => return Err("aml: invalid NameString lead byte"),
    }

    Ok((
        ParsedName {
            root,
            parent_ups,
            segments,
        },
        pos,
    ))
}

fn resolve_segments(scope: &[[u8; 4]], parsed: &ParsedName) -> Vec<[u8; 4]> {
    let mut out = if parsed.root {
        Vec::new()
    } else {
        let keep = scope.len().saturating_sub(parsed.parent_ups);
        scope[..keep].to_vec()
    };
    out.extend_from_slice(&parsed.segments);
    out
}

fn format_canonical_path(segs: &[[u8; 4]]) -> String {
    if segs.is_empty() {
        return String::from("\\");
    }
    let mut out = String::with_capacity(1 + segs.len() * 5);
    out.push('\\');
    for (idx, seg) in segs.iter().enumerate() {
        if idx > 0 {
            out.push('.');
        }
        for &b in seg {
            out.push(b as char);
        }
    }
    out
}

fn normalize_path(path: &str) -> String {
    let trimmed = path.trim();
    let stripped = trimmed.strip_prefix('\\').unwrap_or(trimmed);
    if stripped.is_empty() {
        return String::from("\\");
    }
    let mut segs: Vec<[u8; 4]> = Vec::new();
    for raw_seg in stripped.split('.') {
        if raw_seg.is_empty() {
            continue;
        }
        let mut padded = [b'_'; 4];
        for (i, b) in raw_seg.bytes().take(4).enumerate() {
            padded[i] = b.to_ascii_uppercase();
        }
        segs.push(padded);
    }
    format_canonical_path(&segs)
}

fn join_child_path(parent: &str, child_seg: &str) -> String {
    let norm_parent = normalize_path(parent);
    let mut child_padded = [b'_'; 4];
    for (i, b) in child_seg.bytes().take(4).enumerate() {
        child_padded[i] = b.to_ascii_uppercase();
    }
    let child_str = core::str::from_utf8(&child_padded).unwrap_or("____");
    if norm_parent == "\\" {
        let mut s = String::with_capacity(5);
        s.push('\\');
        s.push_str(child_str);
        s
    } else {
        let mut s = String::with_capacity(norm_parent.len() + 5);
        s.push_str(&norm_parent);
        s.push('.');
        s.push_str(child_str);
        s
    }
}

fn parent_segments_from_canonical(canonical: &str) -> Vec<[u8; 4]> {
    let stripped = canonical.strip_prefix('\\').unwrap_or(canonical);
    if stripped.is_empty() {
        return Vec::new();
    }
    let mut segs = Vec::new();
    for part in stripped.split('.') {
        if part.len() == 4 {
            let b = part.as_bytes();
            segs.push([b[0], b[1], b[2], b[3]]);
        }
    }
    if !segs.is_empty() {
        segs.pop();
    }
    segs
}

fn parse_data_object(
    data: &[u8],
    pos: usize,
    scope: &[[u8; 4]],
    depth: usize,
) -> Result<(AmlValue, usize), &'static str> {
    if depth > MAX_AML_DEPTH {
        return Err("aml: data object nesting limit exceeded");
    }
    if pos >= data.len() {
        return Err("aml: unexpected end of data object");
    }

    match data[pos] {
        OP_ZERO => Ok((AmlValue::Integer(0), pos + 1)),
        OP_ONE => Ok((AmlValue::Integer(1), pos + 1)),
        OP_ONES => Ok((AmlValue::Integer(u64::MAX), pos + 1)),
        OP_BYTE_PREFIX => {
            if pos + 2 > data.len() {
                return Err("aml: truncated BytePrefix");
            }
            Ok((AmlValue::Integer(data[pos + 1] as u64), pos + 2))
        }
        OP_WORD_PREFIX => {
            if pos + 3 > data.len() {
                return Err("aml: truncated WordPrefix");
            }
            let v = u16::from_le_bytes([data[pos + 1], data[pos + 2]]);
            Ok((AmlValue::Integer(v as u64), pos + 3))
        }
        OP_DWORD_PREFIX => {
            if pos + 5 > data.len() {
                return Err("aml: truncated DWordPrefix");
            }
            let v = u32::from_le_bytes([
                data[pos + 1],
                data[pos + 2],
                data[pos + 3],
                data[pos + 4],
            ]);
            Ok((AmlValue::Integer(v as u64), pos + 5))
        }
        OP_QWORD_PREFIX => {
            if pos + 9 > data.len() {
                return Err("aml: truncated QWordPrefix");
            }
            let v = u64::from_le_bytes([
                data[pos + 1],
                data[pos + 2],
                data[pos + 3],
                data[pos + 4],
                data[pos + 5],
                data[pos + 6],
                data[pos + 7],
                data[pos + 8],
            ]);
            Ok((AmlValue::Integer(v), pos + 9))
        }
        OP_STRING_PREFIX => {
            let start = pos + 1;
            let mut cursor = start;
            let limit = data.len().min(start.saturating_add(MAX_STRING_LEN));
            while cursor < limit && data[cursor] != 0 {
                cursor += 1;
            }
            if cursor >= data.len() || data[cursor] != 0 {
                return Err("aml: unterminated StringPrefix");
            }
            let text = core::str::from_utf8(&data[start..cursor])
                .map_err(|_| "aml: non-UTF8 string literal")?;
            Ok((AmlValue::String(String::from(text)), cursor + 1))
        }
        OP_BUFFER => {
            let (pkg_end, next_pos) = parse_pkg_length(data, pos + 1)?;
            let (size_val, raw_start) = parse_data_object(data, next_pos, scope, depth + 1)?;
            let req_len = size_val
                .as_integer()
                .ok_or("aml: BufferOp size must be an integer")? as usize;
            if req_len > MAX_BUFFER_LEN {
                return Err("aml: BufferOp size exceeds limit");
            }
            if raw_start > pkg_end {
                return Err("aml: BufferOp size overflows package");
            }
            let avail = &data[raw_start..pkg_end];
            let mut buf = vec![0u8; req_len];
            let copy_len = avail.len().min(req_len);
            buf[..copy_len].copy_from_slice(&avail[..copy_len]);
            Ok((AmlValue::Buffer(buf), pkg_end))
        }
        OP_PACKAGE => {
            let (pkg_end, next_pos) = parse_pkg_length(data, pos + 1)?;
            if next_pos >= pkg_end {
                return Err("aml: truncated PackageOp NumElements");
            }
            let _declared_count = data[next_pos] as usize;
            let mut cursor = next_pos + 1;
            let mut elements = Vec::new();
            while cursor < pkg_end {
                if elements.len() >= MAX_PACKAGE_ELEMENTS {
                    return Err("aml: PackageOp element count exceeds limit");
                }
                let (elem, next_cursor) =
                    parse_package_element(&data[..pkg_end], cursor, scope, depth + 1)?;
                elements.push(elem);
                cursor = next_cursor;
            }
            Ok((AmlValue::Package(elements), pkg_end))
        }
        OP_VAR_PACKAGE => {
            let (pkg_end, next_pos) = parse_pkg_length(data, pos + 1)?;
            let (_declared_val, mut cursor) =
                parse_data_object(&data[..pkg_end], next_pos, scope, depth + 1)?;
            let mut elements = Vec::new();
            while cursor < pkg_end {
                if elements.len() >= MAX_PACKAGE_ELEMENTS {
                    return Err("aml: VarPackageOp element count exceeds limit");
                }
                let (elem, next_cursor) =
                    parse_package_element(&data[..pkg_end], cursor, scope, depth + 1)?;
                elements.push(elem);
                cursor = next_cursor;
            }
            Ok((AmlValue::Package(elements), pkg_end))
        }
        OP_EXT_PREFIX => {
            if pos + 2 > data.len() {
                return Err("aml: truncated ExtOp in data object");
            }
            match data[pos + 1] {
                EXT_OP_REVISION => Ok((AmlValue::Integer(2), pos + 2)),
                _ => Err("aml: unsupported ExtOp in data object"),
            }
        }
        _ => Err("aml: unsupported data object opcode"),
    }
}

fn parse_package_element(
    data: &[u8],
    pos: usize,
    scope: &[[u8; 4]],
    depth: usize,
) -> Result<(AmlValue, usize), &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated package element");
    }
    let op = data[pos];
    if op == OP_ROOT_CHAR
        || op == OP_PARENT_PREFIX
        || op == OP_DUAL_NAME_PREFIX
        || op == OP_MULTI_NAME_PREFIX
        || is_lead_name_char(op)
    {
        let (parsed_name, next_pos) = parse_name_string(data, pos)?;
        let resolved = resolve_segments(scope, &parsed_name);
        return Ok((AmlValue::String(format_canonical_path(&resolved)), next_pos));
    }
    parse_data_object(data, pos, scope, depth)
}

fn parse_term_list(
    data: &[u8],
    mut pos: usize,
    end: usize,
    scope: &[[u8; 4]],
    ns: &mut AmlNamespace,
    depth: usize,
) -> Result<(), &'static str> {
    if depth > MAX_AML_DEPTH {
        return Err("aml: namespace nesting depth exceeded");
    }
    if end > data.len() {
        return Err("aml: TermList end exceeds slice");
    }

    while pos < end {
        match data[pos] {
            OP_NOOP => {
                pos += 1;
            }
            OP_NAME => {
                let (name, after_name) = parse_name_string(&data[..end], pos + 1)?;
                let (val, after_val) = parse_data_object(&data[..end], after_name, scope, depth + 1)?;
                let resolved = resolve_segments(scope, &name);
                let canonical = format_canonical_path(&resolved);
                ns.nodes.insert(canonical, AmlNode::Value(val));
                pos = after_val;
            }
            OP_ALIAS => {
                let (src_name, after_src) = parse_name_string(&data[..end], pos + 1)?;
                let (dst_name, after_dst) = parse_name_string(&data[..end], after_src)?;
                let src_path = format_canonical_path(&resolve_segments(scope, &src_name));
                let dst_path = format_canonical_path(&resolve_segments(scope, &dst_name));
                ns.nodes.insert(dst_path, AmlNode::Alias(src_path));
                pos = after_dst;
            }
            OP_SCOPE => {
                let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 1)?;
                let (name, body_start) = parse_name_string(&data[..pkg_end], after_len)?;
                let next_scope = resolve_segments(scope, &name);
                let canonical = format_canonical_path(&next_scope);
                ns.nodes.entry(canonical).or_insert(AmlNode::Scope);
                parse_term_list(data, body_start, pkg_end, &next_scope, ns, depth + 1)?;
                pos = pkg_end;
            }
            OP_METHOD => {
                let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 1)?;
                let (name, after_name) = parse_name_string(&data[..pkg_end], after_len)?;
                if after_name >= pkg_end {
                    return Err("aml: truncated MethodFlags");
                }
                let flags = data[after_name];
                let body = data[after_name + 1..pkg_end].to_vec();
                let canonical = format_canonical_path(&resolve_segments(scope, &name));
                ns.nodes.insert(canonical, AmlNode::Method { flags, body });
                pos = pkg_end;
            }
            OP_EXT_PREFIX => {
                if pos + 2 > end {
                    return Err("aml: truncated ExtOpPrefix");
                }
                match data[pos + 1] {
                    EXT_OP_DEVICE => {
                        let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 2)?;
                        let (name, body_start) = parse_name_string(&data[..pkg_end], after_len)?;
                        let next_scope = resolve_segments(scope, &name);
                        let canonical = format_canonical_path(&next_scope);
                        ns.nodes.insert(canonical, AmlNode::Device);
                        parse_term_list(data, body_start, pkg_end, &next_scope, ns, depth + 1)?;
                        pos = pkg_end;
                    }
                    EXT_OP_PROCESSOR => {
                        let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 2)?;
                        let (name, after_name) = parse_name_string(&data[..pkg_end], after_len)?;
                        if after_name + 6 > pkg_end {
                            return Err("aml: truncated ProcessorOp header");
                        }
                        let next_scope = resolve_segments(scope, &name);
                        let canonical = format_canonical_path(&next_scope);
                        ns.nodes.entry(canonical).or_insert(AmlNode::Device);
                        parse_term_list(data, after_name + 6, pkg_end, &next_scope, ns, depth + 1)?;
                        pos = pkg_end;
                    }
                    EXT_OP_POWER_RES => {
                        let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 2)?;
                        let (name, after_name) = parse_name_string(&data[..pkg_end], after_len)?;
                        if after_name + 3 > pkg_end {
                            return Err("aml: truncated PowerResOp header");
                        }
                        let next_scope = resolve_segments(scope, &name);
                        let canonical = format_canonical_path(&next_scope);
                        ns.nodes.entry(canonical).or_insert(AmlNode::Scope);
                        parse_term_list(data, after_name + 3, pkg_end, &next_scope, ns, depth + 1)?;
                        pos = pkg_end;
                    }
                    EXT_OP_THERMAL_ZONE => {
                        let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 2)?;
                        let (name, body_start) = parse_name_string(&data[..pkg_end], after_len)?;
                        let next_scope = resolve_segments(scope, &name);
                        let canonical = format_canonical_path(&next_scope);
                        ns.nodes.entry(canonical).or_insert(AmlNode::Device);
                        parse_term_list(data, body_start, pkg_end, &next_scope, ns, depth + 1)?;
                        pos = pkg_end;
                    }
                    EXT_OP_OPREGION => {
                        let (_name, after_name) = parse_name_string(&data[..end], pos + 2)?;
                        if after_name >= end {
                            return Err("aml: truncated OpRegion space byte");
                        }
                        let (_offset, after_off) =
                            parse_data_object(&data[..end], after_name + 1, scope, depth + 1)?;
                        let (_len, after_len) =
                            parse_data_object(&data[..end], after_off, scope, depth + 1)?;
                        pos = after_len;
                    }
                    EXT_OP_FIELD => {
                        let (pkg_end, _after_len) = parse_pkg_length(&data[..end], pos + 2)?;
                        pos = pkg_end;
                    }
                    EXT_OP_MUTEX => {
                        let (_name, after_name) = parse_name_string(&data[..end], pos + 2)?;
                        if after_name >= end {
                            return Err("aml: truncated MutexOp flags");
                        }
                        pos = after_name + 1;
                    }
                    EXT_OP_EVENT => {
                        let (_name, after_name) = parse_name_string(&data[..end], pos + 2)?;
                        pos = after_name;
                    }
                    _ => return Err("aml: unsupported extended opcode"),
                }
            }
            _ => return Err("aml: unsupported top-level opcode"),
        }
    }
    Ok(())
}

fn eval_term_arg(
    ns: &AmlNamespace,
    scope: &[[u8; 4]],
    data: &[u8],
    pos: usize,
    locals: &mut [Option<AmlValue>; 8],
    depth: usize,
) -> Result<(AmlValue, usize), &'static str> {
    if depth > MAX_AML_DEPTH {
        return Err("aml: method expression depth exceeded");
    }
    if pos >= data.len() {
        return Err("aml: truncated method TermArg");
    }
    let op = data[pos];
    if (OP_LOCAL0..=OP_LOCAL7).contains(&op) {
        let idx = (op - OP_LOCAL0) as usize;
        let val = locals[idx].clone().unwrap_or(AmlValue::Integer(0));
        return Ok((val, pos + 1));
    }
    if matches!(
        op,
        OP_ADD | OP_SUBTRACT | OP_SHIFT_LEFT | OP_SHIFT_RIGHT | OP_AND | OP_OR
    ) {
        let (lhs, p1) = eval_term_arg(ns, scope, data, pos + 1, locals, depth + 1)?;
        let (rhs, p2) = eval_term_arg(ns, scope, data, p1, locals, depth + 1)?;
        let a = lhs.as_integer().ok_or("aml: ALU lhs must be integer")?;
        let b = rhs.as_integer().ok_or("aml: ALU rhs must be integer")?;
        let res = match op {
            OP_ADD => a.wrapping_add(b),
            OP_SUBTRACT => a.wrapping_sub(b),
            OP_SHIFT_LEFT => a.wrapping_shl((b & 63) as u32),
            OP_SHIFT_RIGHT => a.wrapping_shr((b & 63) as u32),
            OP_AND => a & b,
            OP_OR => a | b,
            _ => 0,
        };
        let out = AmlValue::Integer(res);
        if p2 >= data.len() {
            return Err("aml: truncated ALU target");
        }
        let target = data[p2];
        let p3 = if target == OP_ZERO {
            p2 + 1
        } else if (OP_LOCAL0..=OP_LOCAL7).contains(&target) {
            locals[(target - OP_LOCAL0) as usize] = Some(out.clone());
            p2 + 1
        } else {
            return Err("aml: unsupported ALU target");
        };
        return Ok((out, p3));
    }
    if op == OP_ROOT_CHAR
        || op == OP_PARENT_PREFIX
        || op == OP_DUAL_NAME_PREFIX
        || op == OP_MULTI_NAME_PREFIX
        || is_lead_name_char(op)
    {
        let (parsed, next_pos) = parse_name_string(data, pos)?;
        let resolved = resolve_segments(scope, &parsed);
        let canonical = format_canonical_path(&resolved);
        if let Some(val) = ns.eval(&canonical) {
            return Ok((val, next_pos));
        }
        return Err("aml: unresolved NameString in method");
    }
    parse_data_object(data, pos, scope, depth + 1)
}

fn eval_method_block(
    ns: &AmlNamespace,
    scope: &[[u8; 4]],
    data: &[u8],
    mut pos: usize,
    end: usize,
    locals: &mut [Option<AmlValue>; 8],
    steps: &mut usize,
    depth: usize,
) -> Result<Option<AmlValue>, &'static str> {
    if depth > MAX_AML_DEPTH {
        return Err("aml: method block depth exceeded");
    }
    while pos < end {
        *steps = steps.saturating_add(1);
        if *steps > MAX_METHOD_STEPS {
            return Err("aml: method step limit exceeded");
        }
        match data[pos] {
            OP_NOOP => pos += 1,
            OP_RETURN => {
                let (val, _next) =
                    eval_term_arg(ns, scope, &data[..end], pos + 1, locals, depth + 1)?;
                return Ok(Some(val));
            }
            OP_STORE => {
                let (val, after_val) =
                    eval_term_arg(ns, scope, &data[..end], pos + 1, locals, depth + 1)?;
                if after_val >= end {
                    return Err("aml: truncated StoreOp target");
                }
                let target = data[after_val];
                if (OP_LOCAL0..=OP_LOCAL7).contains(&target) {
                    locals[(target - OP_LOCAL0) as usize] = Some(val);
                    pos = after_val + 1;
                } else {
                    return Err("aml: unsupported StoreOp target");
                }
            }
            OP_ADD | OP_SUBTRACT | OP_SHIFT_LEFT | OP_SHIFT_RIGHT | OP_AND | OP_OR => {
                let (_val, next_pos) =
                    eval_term_arg(ns, scope, &data[..end], pos, locals, depth + 1)?;
                pos = next_pos;
            }
            OP_IF => {
                let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 1)?;
                let (pred, body_start) =
                    eval_term_arg(ns, scope, &data[..pkg_end], after_len, locals, depth + 1)?;
                let truthy = pred.as_integer().unwrap_or(0) != 0;
                pos = pkg_end;

                let else_range = if pos < end && data[pos] == OP_ELSE {
                    let (else_end, else_body) = parse_pkg_length(&data[..end], pos + 1)?;
                    pos = else_end;
                    Some((else_body, else_end))
                } else {
                    None
                };

                if truthy {
                    if let Some(ret) = eval_method_block(
                        ns,
                        scope,
                        data,
                        body_start,
                        pkg_end,
                        locals,
                        steps,
                        depth + 1,
                    )? {
                        return Ok(Some(ret));
                    }
                } else if let Some((else_body, else_end)) = else_range {
                    if let Some(ret) = eval_method_block(
                        ns,
                        scope,
                        data,
                        else_body,
                        else_end,
                        locals,
                        steps,
                        depth + 1,
                    )? {
                        return Ok(Some(ret));
                    }
                }
            }
            _ => return Err("aml: unsupported opcode in method body"),
        }
    }
    Ok(None)
}

fn eval_method_body(
    ns: &AmlNamespace,
    scope: &[[u8; 4]],
    body: &[u8],
    depth: usize,
) -> Result<AmlValue, &'static str> {
    let mut locals: [Option<AmlValue>; 8] = [None, None, None, None, None, None, None, None];
    let mut steps = 0usize;
    match eval_method_block(ns, scope, body, 0, body.len(), &mut locals, &mut steps, depth)? {
        Some(val) => Ok(val),
        None => Ok(AmlValue::Integer(0)),
    }
}

/// Encodes an ACPI 6.4 `PkgLength` (1..=4 bytes) for a payload of `payload_len` bytes.
fn encode_pkg_length(payload_len: usize) -> Vec<u8> {
    if payload_len + 1 <= 0x3F {
        vec![(payload_len + 1) as u8]
    } else if payload_len + 2 <= 0x0FFF {
        let total = payload_len + 2;
        vec![
            0x40 | ((total & 0x0F) as u8),
            ((total >> 4) & 0xFF) as u8,
        ]
    } else if payload_len + 3 <= 0x000F_FFFF {
        let total = payload_len + 3;
        vec![
            0x80 | ((total & 0x0F) as u8),
            ((total >> 4) & 0xFF) as u8,
            ((total >> 12) & 0xFF) as u8,
        ]
    } else {
        let total = payload_len + 4;
        vec![
            0xC0 | ((total & 0x0F) as u8),
            ((total >> 4) & 0xFF) as u8,
            ((total >> 12) & 0xFF) as u8,
            ((total >> 20) & 0xFF) as u8,
        ]
    }
}

fn emit_int(out: &mut Vec<u8>, value: u64) {
    if value == 0 {
        out.push(OP_ZERO);
    } else if value == 1 {
        out.push(OP_ONE);
    } else if value <= 0xFF {
        out.push(OP_BYTE_PREFIX);
        out.push(value as u8);
    } else if value <= 0xFFFF {
        out.push(OP_WORD_PREFIX);
        out.extend_from_slice(&(value as u16).to_le_bytes());
    } else if value <= 0xFFFF_FFFF {
        out.push(OP_DWORD_PREFIX);
        out.extend_from_slice(&(value as u32).to_le_bytes());
    } else {
        out.push(OP_QWORD_PREFIX);
        out.extend_from_slice(&value.to_le_bytes());
    }
}

fn emit_dword(out: &mut Vec<u8>, value: u32) {
    out.push(OP_DWORD_PREFIX);
    out.extend_from_slice(&value.to_le_bytes());
}

fn emit_name_op(out: &mut Vec<u8>, name_bytes: &[u8], value_bytes: &[u8]) {
    out.push(OP_NAME);
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(value_bytes);
}

fn emit_package(out: &mut Vec<u8>, elem_count: u8, elements_raw: &[u8]) {
    let mut payload = Vec::with_capacity(1 + elements_raw.len());
    payload.push(elem_count);
    payload.extend_from_slice(elements_raw);
    out.push(OP_PACKAGE);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

fn emit_buffer(out: &mut Vec<u8>, raw: &[u8]) {
    let mut payload = Vec::with_capacity(4 + raw.len());
    emit_int(&mut payload, raw.len() as u64);
    payload.extend_from_slice(raw);
    out.push(OP_BUFFER);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

fn emit_scope(out: &mut Vec<u8>, name_bytes: &[u8], body: &[u8]) {
    let mut payload = Vec::with_capacity(name_bytes.len() + body.len());
    payload.extend_from_slice(name_bytes);
    payload.extend_from_slice(body);
    out.push(OP_SCOPE);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

fn emit_device(out: &mut Vec<u8>, name_bytes: &[u8], body: &[u8]) {
    let mut payload = Vec::with_capacity(name_bytes.len() + body.len());
    payload.extend_from_slice(name_bytes);
    payload.extend_from_slice(body);
    out.push(OP_EXT_PREFIX);
    out.push(EXT_OP_DEVICE);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

fn emit_method(out: &mut Vec<u8>, name_bytes: &[u8], flags: u8, body: &[u8]) {
    let mut payload = Vec::with_capacity(name_bytes.len() + 1 + body.len());
    payload.extend_from_slice(name_bytes);
    payload.push(flags);
    payload.extend_from_slice(body);
    out.push(OP_METHOD);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

fn emit_prt_entry(out: &mut Vec<u8>, address: u32, pin: u8, gsi: u32) {
    let mut elems = Vec::new();
    emit_dword(&mut elems, address);
    emit_int(&mut elems, pin as u64);
    emit_int(&mut elems, 0);
    emit_int(&mut elems, gsi as u64);
    emit_package(out, 4, &elems);
}

/// Builds a complete, spec-compliant ACPI 6.4 DSDT binary (36-byte `"DSDT"` header with valid
/// mod-256 checksum + authentic AML bytecode) containing `\_SB_.PCI0` (`PNP0A08`, `_STA` method,
/// 4-entry `_PRT`) and `\_SB_.BAT0` (`PNP0C0A`, `_STA`, `_STR`, `_BST`, `_BIF`, 64-bit `QCAP`).
#[allow(dead_code)]
pub fn build_sample_dsdt_aml() -> Vec<u8> {
    let hid_pcie = encode_eisa_id(b"PNP0A08").unwrap_or(0x080A_D041);
    let cid_pci = encode_eisa_id(b"PNP0A03").unwrap_or(0x030A_D041);
    let hid_bat = encode_eisa_id(b"PNP0C0A").unwrap_or(0x0A0C_D041);

    // Device (PCI0) under \_SB_
    let mut pci0_body = Vec::new();
    let mut val = Vec::new();
    emit_dword(&mut val, hid_pcie);
    emit_name_op(&mut pci0_body, b"_HID", &val);

    val.clear();
    emit_dword(&mut val, cid_pci);
    emit_name_op(&mut pci0_body, b"_CID", &val);

    val.clear();
    emit_int(&mut val, 0);
    emit_name_op(&mut pci0_body, b"_ADR", &val);

    // Method (_STA, 0, NotSerialized) { Store(0x07, Local0); Add(Local0, 0x08, Local0); Return(Local0) }
    // Evaluates to 0x0F (present | enabled | visible | functional).
    let sta_method_body = [
        OP_STORE,
        OP_BYTE_PREFIX,
        0x07,
        OP_LOCAL0,
        OP_ADD,
        OP_LOCAL0,
        OP_BYTE_PREFIX,
        0x08,
        OP_LOCAL0,
        OP_RETURN,
        OP_LOCAL0,
    ];
    emit_method(&mut pci0_body, b"_STA", 0x00, &sta_method_body);

    // Name (_PRT, Package (4) { ... })
    let mut prt_entries = Vec::new();
    emit_prt_entry(&mut prt_entries, 0x0001_FFFF, 0, 16);
    emit_prt_entry(&mut prt_entries, 0x0002_FFFF, 1, 17);
    emit_prt_entry(&mut prt_entries, 0x0003_FFFF, 2, 18);
    emit_prt_entry(&mut prt_entries, 0x0004_FFFF, 3, 19);
    val.clear();
    emit_package(&mut val, 4, &prt_entries);
    emit_name_op(&mut pci0_body, b"_PRT", &val);

    // Device (BAT0) under \_SB_
    let mut bat0_body = Vec::new();
    val.clear();
    emit_dword(&mut val, hid_bat);
    emit_name_op(&mut bat0_body, b"_HID", &val);

    val.clear();
    emit_int(&mut val, 1);
    emit_name_op(&mut bat0_body, b"_UID", &val);

    val.clear();
    emit_int(&mut val, 0x1F);
    emit_name_op(&mut bat0_body, b"_STA", &val);

    val.clear();
    val.push(OP_STRING_PREFIX);
    val.extend_from_slice(b"WMOS Smart Battery\0");
    emit_name_op(&mut bat0_body, b"_STR", &val);

    // Name (_BST, Package (4) { 2 (charging), 15000 mW, 50000 mWh, 12000 mV })
    let mut bst_elems = Vec::new();
    emit_int(&mut bst_elems, 0x02);
    emit_int(&mut bst_elems, 15_000);
    emit_int(&mut bst_elems, 50_000);
    emit_int(&mut bst_elems, 12_000);
    val.clear();
    emit_package(&mut val, 4, &bst_elems);
    emit_name_op(&mut bat0_body, b"_BST", &val);

    // Name (_BIF, Buffer (4) { "WMB1" })
    val.clear();
    emit_buffer(&mut val, b"WMB1");
    emit_name_op(&mut bat0_body, b"_BIF", &val);

    // Name (QCAP, 0x0000_0001_0000_0000) exercising QWordPrefix (0x0E)
    val.clear();
    emit_int(&mut val, 0x0000_0001_0000_0000u64);
    emit_name_op(&mut bat0_body, b"QCAP", &val);

    // Scope (\_SB_) containing PCI0 and BAT0 (triggers 2-byte PkgLength!)
    let mut sb_body = Vec::new();
    emit_device(&mut sb_body, b"PCI0", &pci0_body);
    emit_device(&mut sb_body, b"BAT0", &bat0_body);

    let mut aml = Vec::new();
    emit_scope(&mut aml, b"\\_SB_", &sb_body);

    // DualNamePrefix Scope (\_SB_.PCI0) adding _BBN = 0
    let mut pci0_ext = Vec::new();
    val.clear();
    emit_int(&mut val, 0);
    emit_name_op(&mut pci0_ext, b"_BBN", &val);
    let dual_pci0_name = [
        OP_ROOT_CHAR,
        OP_DUAL_NAME_PREFIX,
        b'_', b'S', b'B', b'_',
        b'P', b'C', b'I', b'0',
    ];
    emit_scope(&mut aml, &dual_pci0_name, &pci0_ext);

    // MultiNamePrefix Name (\_SB_.BAT0.REV0, 2)
    let multi_rev_name = [
        OP_ROOT_CHAR,
        OP_MULTI_NAME_PREFIX,
        3,
        b'_', b'S', b'B', b'_',
        b'B', b'A', b'T', b'0',
        b'R', b'E', b'V', b'0',
    ];
    val.clear();
    emit_int(&mut val, 2);
    emit_name_op(&mut aml, &multi_rev_name, &val);

    // Wrap AML definition block in a valid 36-byte ACPI DSDT header
    let total_len = (ACPI_SDT_HEADER_LEN + aml.len()) as u32;
    let mut table = Vec::with_capacity(total_len as usize);
    table.extend_from_slice(b"DSDT");
    table.extend_from_slice(&total_len.to_le_bytes());
    table.push(2); // ACPI 2.0+ 64-bit integer revision
    table.push(0); // Checksum placeholder (offset 9)
    table.extend_from_slice(b"WMOS  "); // OEMID (6 bytes)
    table.extend_from_slice(b"WMOSDSDT"); // OEM Table ID (8 bytes)
    table.extend_from_slice(&1u32.to_le_bytes()); // OEM Revision
    table.extend_from_slice(b"WMAS"); // Creator ID
    table.extend_from_slice(&1u32.to_le_bytes()); // Creator Revision
    table.extend_from_slice(&aml);

    let mut sum = 0u8;
    for &b in &table {
        sum = sum.wrapping_add(b);
    }
    table[9] = 0u8.wrapping_sub(sum);
    table
}

/// Self-test verifying ACPI 6.4 AML `PkgLength` (1..4 byte), `NameString` resolution,
/// EISA PNP ID decoding, `_HID`/`_STA`/`_PRT`/`_BST` extraction, method execution,
/// and malformed bytecode rejection.
#[allow(dead_code)]
pub fn aml_selftest() -> bool {
    // 1. EISA PNP ID round-trip verification
    let pnp_bat_id = 0x0A0C_D041u32;
    let pnp_pcie_id = 0x080A_D041u32;
    if decode_eisa_id(pnp_bat_id) != *b"PNP0C0A" || decode_eisa_id(pnp_pcie_id) != *b"PNP0A08" {
        return false;
    }
    if encode_eisa_id(b"PNP0C0A") != Some(pnp_bat_id)
        || encode_eisa_id(b"PNP0A08") != Some(pnp_pcie_id)
    {
        return false;
    }

    // 2. Verify 1-byte, 2-byte, 3-byte, and 4-byte PkgLength encodings directly
    for &payload_len in &[10usize, 120, 5_000] {
        let mut fake = encode_pkg_length(payload_len);
        let hdr_len = fake.len();
        fake.resize(hdr_len + payload_len, OP_NOOP);
        let Ok((pkg_end, next_pos)) = parse_pkg_length(&fake, 0) else {
            return false;
        };
        if next_pos != hdr_len || pkg_end != hdr_len + payload_len {
            return false;
        }
    }
    // Verify 4-byte PkgLength valid decode (follow=3, low=5, b1=1 -> total=21 bytes)
    // and non-zero reserved-bit rejection.
    let mut four_byte_valid = vec![0xC5u8, 0x01, 0x00, 0x00];
    four_byte_valid.resize(21, OP_NOOP);
    let Ok((fb_end, fb_next)) = parse_pkg_length(&four_byte_valid, 0) else {
        return false;
    };
    if fb_next != 4 || fb_end != 21 {
        return false;
    }
    let four_byte_bad_reserved = [0xD0u8, 0x00, 0x00, 0x00];
    if parse_pkg_length(&four_byte_bad_reserved, 0).is_ok() {
        return false;
    }

    // 3. Parse authentic sample DSDT table
    let dsdt = build_sample_dsdt_aml();
    let Ok(ns) = parse_aml_table(&dsdt) else {
        return false;
    };

    // 4. Verify PCIe root bridge device (\_SB_.PCI0)
    if ns.device_hid("\\_SB_.PCI0").as_deref() != Some("PNP0A08") {
        return false;
    }
    if ns.device_sta("\\_SB_.PCI0") != Some(0x0F) {
        return false;
    }
    if ns.get("\\_SB.PCI0._BBN") != Some(&AmlValue::Integer(0)) {
        return false;
    }
    let prt = ns.pci_routing_table("\\_SB_.PCI0");
    if prt.len() != 4 {
        return false;
    }
    let expected_prt = [
        PrtEntry {
            address: 0x0001_FFFF,
            pin: 0,
            source_gsi: 16,
        },
        PrtEntry {
            address: 0x0002_FFFF,
            pin: 1,
            source_gsi: 17,
        },
        PrtEntry {
            address: 0x0003_FFFF,
            pin: 2,
            source_gsi: 18,
        },
        PrtEntry {
            address: 0x0004_FFFF,
            pin: 3,
            source_gsi: 19,
        },
    ];
    if prt.as_slice() != expected_prt.as_slice() || prt[0].pci_device() != 1 {
        return false;
    }

    // 5. Verify Battery device (\_SB_.BAT0)
    let bat_devs = ns.find_devices_by_hid("PNP0C0A");
    if bat_devs.len() != 1 || bat_devs[0] != "\\_SB_.BAT0" {
        return false;
    }
    let Some(bat_hid) = ns.device_hid("\\_SB_.BAT0") else {
        return false;
    };
    if bat_hid != "PNP0C0A" || ns.device_sta("\\_SB_.BAT0") != Some(0x1F) {
        return false;
    }
    if ns.get("\\_SB_.BAT0._STR") != Some(&AmlValue::String(String::from("WMOS Smart Battery"))) {
        return false;
    }
    let Some(bst) = ns.battery_bst("\\_SB_.BAT0") else {
        return false;
    };
    if bst
        != (BatteryBst {
            state: 2,
            present_rate: 15_000,
            remaining_capacity: 50_000,
            present_voltage: 12_000,
        })
    {
        return false;
    }
    if ns.get("\\_SB_.BAT0._BIF") != Some(&AmlValue::Buffer(b"WMB1".to_vec())) {
        return false;
    }
    if ns.get("\\_SB_.BAT0.QCAP") != Some(&AmlValue::Integer(0x0000_0001_0000_0000u64)) {
        return false;
    }
    if ns.get("\\_SB_.BAT0.REV0") != Some(&AmlValue::Integer(2)) {
        return false;
    }

    // 6. Negative boundary tests: corrupt checksum, truncated PkgLength, unterminated string
    let mut bad_cksum = dsdt.clone();
    bad_cksum[9] ^= 0x55;
    if parse_aml_table(&bad_cksum).is_ok() {
        return false;
    }
    if parse_aml_table(&[OP_SCOPE, 0x3F, b'_', b'S', b'B', b'_']).is_ok() {
        return false;
    }
    if parse_aml_table(&[OP_NAME, b'S', b'T', b'R', b'0', OP_STRING_PREFIX, b'A', b'B']).is_ok() {
        return false;
    }
    if parse_aml_table(&[]).is_ok() {
        return false;
    }

    crate::serial_println!(
        "[wmos] aml selftest ok nodes={} prt={} hid={}",
        ns.node_count(),
        prt.len(),
        bat_hid
    );
    true
}
