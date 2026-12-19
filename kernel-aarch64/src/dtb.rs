//! IEEE 1275 Flattened Device Tree (FDT / DTB `0xD00DFEED`) Binary Parser.
//!
//! Zero-allocation, `#![no_std]` parser and builder targeting ARM64 bare-metal
//! guests and mobile/SBC platforms (QEMU `virt`, Android AVF/pKVM, Rockchip RK3588,
//! Broadcom BCM2712, Apple Silicon). Implements Devicetree Specification v0.4
//! Chapter 5 big-endian header validation, memory-reservation traversal, and
//! bounded-depth structure block walking.

/// Big-endian FDT header magic (`0xD00DFEED`).
pub const FDT_MAGIC: u32 = 0xD00D_FEED;
/// Size in bytes of the fixed FDT v17 header.
pub const FDT_HEADER_SIZE: usize = 40;
/// Structure block token: start of a devicetree node.
pub const FDT_BEGIN_NODE: u32 = 1;
/// Structure block token: end of the current devicetree node.
pub const FDT_END_NODE: u32 = 2;
/// Structure block token: node property header + value bytes.
pub const FDT_PROP: u32 = 3;
/// Structure block token: no-operation padding word.
pub const FDT_NOP: u32 = 4;
/// Structure block token: end of the structure block.
pub const FDT_END: u32 = 9;

const MAX_DEPTH: usize = 16;

/// Decoded IEEE 1275 / Devicetree v17 Flattened Device Tree header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FdtHeader {
    pub magic: u32,
    pub totalsize: u32,
    pub off_dt_struct: u32,
    pub off_dt_strings: u32,
    pub off_mem_rsvmap: u32,
    pub version: u32,
    pub last_comp_version: u32,
    pub boot_cpuid_phys: u32,
    pub size_dt_strings: u32,
    pub size_dt_struct: u32,
}

/// Hardware topology summary extracted from a Flattened Device Tree blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DtbSummary {
    pub total_size: u32,
    pub version: u32,
    pub node_count: usize,
    pub cpu_count: usize,
    pub memory_base: u64,
    pub memory_size: u64,
    pub uart_base: u64,
    pub gic_dist_base: u64,
    pub gic_cpu_base: u64,
    pub model: [u8; 64],
    pub model_len: usize,
    pub compatible: [u8; 64],
    pub compatible_len: usize,
}

impl DtbSummary {
    /// Creates a zeroed `DtbSummary`.
    pub const fn empty() -> Self {
        Self {
            total_size: 0,
            version: 0,
            node_count: 0,
            cpu_count: 0,
            memory_base: 0,
            memory_size: 0,
            uart_base: 0,
            gic_dist_base: 0,
            gic_cpu_base: 0,
            model: [0u8; 64],
            model_len: 0,
            compatible: [0u8; 64],
            compatible_len: 0,
        }
    }

    /// Returns the decoded root `model` string as UTF-8, or `""` if invalid.
    pub fn model_str(&self) -> &str {
        let len = self.model_len.min(self.model.len());
        core::str::from_utf8(&self.model[..len]).unwrap_or("")
    }

    /// Returns the decoded root `compatible` list (comma-joined) as UTF-8.
    pub fn compatible_str(&self) -> &str {
        let len = self.compatible_len.min(self.compatible.len());
        core::str::from_utf8(&self.compatible[..len]).unwrap_or("")
    }
}

#[derive(Clone, Copy)]
struct NodeFrame {
    is_root: bool,
    is_cpus_container: bool,
    is_cpu: bool,
    is_memory: bool,
    is_uart: bool,
    is_gic: bool,
    child_addr_cells: u32,
    child_size_cells: u32,
    reg0: Option<(u64, u64)>,
    reg1: Option<(u64, u64)>,
}

impl NodeFrame {
    const fn empty() -> Self {
        Self {
            is_root: false,
            is_cpus_container: false,
            is_cpu: false,
            is_memory: false,
            is_uart: false,
            is_gic: false,
            child_addr_cells: 2,
            child_size_cells: 1,
            reg0: None,
            reg1: None,
        }
    }
}

fn read_be_u32(blob: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let bytes = blob.get(off..end)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_be_u64(blob: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    let bytes = blob.get(off..end)?;
    Some(u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

fn align4(n: usize) -> Option<usize> {
    n.checked_add(3).map(|v| v & !3)
}

fn read_cstr(buf: &[u8], off: usize) -> Option<(&[u8], usize)> {
    let tail = buf.get(off..)?;
    for (idx, &b) in tail.iter().enumerate() {
        if b == 0 {
            return Some((&tail[..idx], off + idx));
        }
    }
    None
}

fn starts_with_bytes(haystack: &[u8], prefix: &[u8]) -> bool {
    haystack.len() >= prefix.len() && &haystack[..prefix.len()] == prefix
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    let limit = haystack.len() - needle.len();
    let mut i = 0;
    while i <= limit {
        if &haystack[i..i + needle.len()] == needle {
            return true;
        }
        i += 1;
    }
    false
}

fn trim_trailing_nul(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == 0 {
        end -= 1;
    }
    &bytes[..end]
}

fn copy_model_string(dst: &mut [u8; 64], raw: &[u8]) -> usize {
    let trimmed = trim_trailing_nul(raw);
    let mut len = 0usize;
    for &b in trimmed {
        if b == 0 || len >= dst.len() {
            break;
        }
        dst[len] = b;
        len += 1;
    }
    len
}

fn copy_compatible_list(dst: &mut [u8; 64], raw: &[u8]) -> usize {
    let trimmed = trim_trailing_nul(raw);
    let mut len = 0usize;
    let mut prev_sep = false;
    for &b in trimmed {
        if len >= dst.len() {
            break;
        }
        if b == 0 {
            if len > 0 && !prev_sep {
                dst[len] = b',';
                len += 1;
                prev_sep = true;
            }
        } else {
            dst[len] = b;
            len += 1;
            prev_sep = false;
        }
    }
    if len > 0 && dst[len - 1] == b',' {
        len -= 1;
    }
    len
}

fn classify_device_compatible(raw: &[u8]) -> (bool, bool) {
    let mut is_uart = false;
    let mut is_gic = false;
    let mut start = 0usize;
    while start < raw.len() {
        let mut end = start;
        while end < raw.len() && raw[end] != 0 {
            end += 1;
        }
        let entry = &raw[start..end];
        if !entry.is_empty() {
            if contains_bytes(entry, b"pl011")
                || contains_bytes(entry, b"dw-apb-uart")
                || contains_bytes(entry, b"ns16550")
                || contains_bytes(entry, b"16550")
                || contains_bytes(entry, b"s5l-uart")
                || contains_bytes(entry, b"uart")
                || contains_bytes(entry, b"serial")
            {
                is_uart = true;
            }
            if contains_bytes(entry, b"arm,gic")
                || contains_bytes(entry, b"gic-v3")
                || contains_bytes(entry, b"gic-400")
                || contains_bytes(entry, b"cortex-a15-gic")
                || contains_bytes(entry, b"cortex-a9-gic")
                || contains_bytes(entry, b"apple,aic")
            {
                is_gic = true;
            }
        }
        start = end.saturating_add(1);
    }
    (is_uart, is_gic)
}

fn read_cells(bytes: &[u8], off: usize, cells: u32) -> Option<u64> {
    match cells {
        0 => Some(0),
        1 => read_be_u32(bytes, off).map(|v| v as u64),
        2 => read_be_u64(bytes, off),
        _ => None,
    }
}

fn parse_reg_entries(
    val: &[u8],
    addr_cells: u32,
    size_cells: u32,
) -> (Option<(u64, u64)>, Option<(u64, u64)>) {
    if addr_cells == 0 || addr_cells > 2 || size_cells > 2 {
        return (None, None);
    }
    let addr_bytes = (addr_cells as usize) * 4;
    let size_bytes = (size_cells as usize) * 4;
    let entry_bytes = addr_bytes + size_bytes;
    if entry_bytes == 0 || val.len() < entry_bytes {
        return (None, None);
    }
    let reg0 = match (
        read_cells(val, 0, addr_cells),
        read_cells(val, addr_bytes, size_cells),
    ) {
        (Some(base), Some(size)) => Some((base, size)),
        _ => None,
    };
    let reg1 = if val.len() >= entry_bytes * 2 {
        match (
            read_cells(val, entry_bytes, addr_cells),
            read_cells(val, entry_bytes + addr_bytes, size_cells),
        ) {
            (Some(base), Some(size)) => Some((base, size)),
            _ => None,
        }
    } else {
        None
    };
    (reg0, reg1)
}

/// Validates and decodes the 40-byte big-endian FDT header at the start of `blob`.
pub fn parse_fdt_header(blob: &[u8]) -> Result<FdtHeader, &'static str> {
    if blob.len() < FDT_HEADER_SIZE {
        return Err("dtb: blob smaller than 40-byte FDT header");
    }
    let magic = read_be_u32(blob, 0).ok_or("dtb: truncated header")?;
    if magic != FDT_MAGIC {
        return Err("dtb: invalid magic (expected 0xD00DFEED)");
    }
    let totalsize = read_be_u32(blob, 4).ok_or("dtb: truncated header")?;
    let off_dt_struct = read_be_u32(blob, 8).ok_or("dtb: truncated header")?;
    let off_dt_strings = read_be_u32(blob, 12).ok_or("dtb: truncated header")?;
    let off_mem_rsvmap = read_be_u32(blob, 16).ok_or("dtb: truncated header")?;
    let version = read_be_u32(blob, 20).ok_or("dtb: truncated header")?;
    let last_comp_version = read_be_u32(blob, 24).ok_or("dtb: truncated header")?;
    let boot_cpuid_phys = read_be_u32(blob, 28).ok_or("dtb: truncated header")?;
    let size_dt_strings = read_be_u32(blob, 32).ok_or("dtb: truncated header")?;
    let size_dt_struct = read_be_u32(blob, 36).ok_or("dtb: truncated header")?;

    let total = totalsize as usize;
    if total < FDT_HEADER_SIZE || total > blob.len() {
        return Err("dtb: totalsize out of bounds");
    }
    if version < 16 || last_comp_version > version {
        return Err("dtb: unsupported FDT version");
    }

    let struct_off = off_dt_struct as usize;
    let struct_len = size_dt_struct as usize;
    if struct_off < FDT_HEADER_SIZE || (struct_off & 3) != 0 {
        return Err("dtb: unaligned or invalid off_dt_struct");
    }
    let struct_end = struct_off
        .checked_add(struct_len)
        .ok_or("dtb: dt_struct range overflow")?;
    if struct_end > total || struct_len < 4 {
        return Err("dtb: dt_struct out of bounds");
    }

    let strings_off = off_dt_strings as usize;
    let strings_len = size_dt_strings as usize;
    if strings_off < FDT_HEADER_SIZE {
        return Err("dtb: invalid off_dt_strings");
    }
    let strings_end = strings_off
        .checked_add(strings_len)
        .ok_or("dtb: dt_strings range overflow")?;
    if strings_end > total {
        return Err("dtb: dt_strings out of bounds");
    }

    let rsv_off = off_mem_rsvmap as usize;
    if rsv_off < FDT_HEADER_SIZE || (rsv_off & 7) != 0 || rsv_off > total {
        return Err("dtb: invalid off_mem_rsvmap");
    }

    Ok(FdtHeader {
        magic,
        totalsize,
        off_dt_struct,
        off_dt_strings,
        off_mem_rsvmap,
        version,
        last_comp_version,
        boot_cpuid_phys,
        size_dt_strings,
        size_dt_struct,
    })
}

/// Counts non-zero `(address, size)` pairs in the FDT memory reservation block.
pub fn count_mem_reservations(blob: &[u8]) -> Result<usize, &'static str> {
    let hdr = parse_fdt_header(blob)?;
    let total = hdr.totalsize as usize;
    let mut pos = hdr.off_mem_rsvmap as usize;
    let mut count = 0usize;
    loop {
        let end = pos
            .checked_add(16)
            .ok_or("dtb: mem_rsvmap offset overflow")?;
        if end > total {
            return Err("dtb: unterminated mem_rsvmap");
        }
        let addr = read_be_u64(blob, pos).ok_or("dtb: truncated mem_rsvmap")?;
        let size = read_be_u64(blob, pos + 8).ok_or("dtb: truncated mem_rsvmap")?;
        if addr == 0 && size == 0 {
            return Ok(count);
        }
        count += 1;
        pos = end;
    }
}

/// Parses a big-endian IEEE 1275 Flattened Device Tree blob without heap allocation.
pub fn parse_dtb(blob: &[u8]) -> Result<DtbSummary, &'static str> {
    let hdr = parse_fdt_header(blob)?;
    let struct_off = hdr.off_dt_struct as usize;
    let struct_end = struct_off + (hdr.size_dt_struct as usize);
    let dt_struct = &blob[struct_off..struct_end];

    let strings_off = hdr.off_dt_strings as usize;
    let strings_end = strings_off + (hdr.size_dt_strings as usize);
    let dt_strings = &blob[strings_off..strings_end];

    let mut summary = DtbSummary::empty();
    summary.total_size = hdr.totalsize;
    summary.version = hdr.version;

    let mut stack = [NodeFrame::empty(); MAX_DEPTH];
    let mut depth = 0usize;
    let mut root_seen = false;
    let mut pos = 0usize;

    while pos < dt_struct.len() {
        let token = read_be_u32(dt_struct, pos).ok_or("dtb: truncated token in dt_struct")?;
        pos += 4;

        match token {
            FDT_NOP => {}
            FDT_BEGIN_NODE => {
                if depth >= MAX_DEPTH {
                    return Err("dtb: max node nesting depth exceeded");
                }
                let (name, nul_idx) =
                    read_cstr(dt_struct, pos).ok_or("dtb: unterminated node name")?;
                let next_pos = align4(nul_idx + 1).ok_or("dtb: node name alignment overflow")?;
                if next_pos > dt_struct.len() {
                    return Err("dtb: node name padding out of bounds");
                }
                pos = next_pos;

                if depth == 0 {
                    if root_seen {
                        return Err("dtb: multiple root nodes");
                    }
                    if !name.is_empty() {
                        return Err("dtb: root node name must be empty");
                    }
                    root_seen = true;
                }

                let parent_is_cpus = depth >= 1 && stack[depth - 1].is_cpus_container;
                let mut frame = NodeFrame::empty();
                frame.is_root = depth == 0;
                frame.is_cpus_container = depth == 1 && name == b"cpus";
                frame.is_cpu =
                    parent_is_cpus && (name == b"cpu" || starts_with_bytes(name, b"cpu@"));
                frame.is_memory = name == b"memory" || starts_with_bytes(name, b"memory@");
                frame.is_uart = name == b"serial"
                    || starts_with_bytes(name, b"serial@")
                    || name == b"uart"
                    || starts_with_bytes(name, b"uart@");
                frame.is_gic = name == b"gic"
                    || starts_with_bytes(name, b"gic@")
                    || name == b"intc"
                    || starts_with_bytes(name, b"intc@")
                    || name == b"interrupt-controller"
                    || starts_with_bytes(name, b"interrupt-controller@");

                stack[depth] = frame;
                depth += 1;
                summary.node_count += 1;
            }
            FDT_END_NODE => {
                if depth == 0 {
                    return Err("dtb: unexpected FDT_END_NODE");
                }
                depth -= 1;
                let frame = stack[depth];

                if frame.is_cpu {
                    summary.cpu_count += 1;
                }
                if frame.is_memory {
                    if let Some((base, size)) = frame.reg0 {
                        if summary.memory_size == 0 && size > 0 {
                            summary.memory_base = base;
                            summary.memory_size = size;
                        }
                    }
                }
                if frame.is_uart {
                    if let Some((base, _)) = frame.reg0 {
                        if summary.uart_base == 0 {
                            summary.uart_base = base;
                        }
                    }
                }
                if frame.is_gic {
                    if let Some((dist, _)) = frame.reg0 {
                        if summary.gic_dist_base == 0 {
                            summary.gic_dist_base = dist;
                        }
                    }
                    if let Some((cpu_if, _)) = frame.reg1 {
                        if summary.gic_cpu_base == 0 {
                            summary.gic_cpu_base = cpu_if;
                        }
                    }
                }
            }
            FDT_PROP => {
                if depth == 0 {
                    return Err("dtb: property outside node");
                }
                let prop_len =
                    read_be_u32(dt_struct, pos).ok_or("dtb: truncated property len")? as usize;
                let nameoff = read_be_u32(dt_struct, pos + 4)
                    .ok_or("dtb: truncated property nameoff")? as usize;
                pos += 8;

                let val_end = pos
                    .checked_add(prop_len)
                    .ok_or("dtb: property value overflow")?;
                let next_pos = align4(val_end).ok_or("dtb: property alignment overflow")?;
                if val_end > dt_struct.len() || next_pos > dt_struct.len() {
                    return Err("dtb: property value out of bounds");
                }
                let val = &dt_struct[pos..val_end];
                pos = next_pos;

                let (prop_name, _) =
                    read_cstr(dt_strings, nameoff).ok_or("dtb: invalid property nameoff")?;

                let (parent_addr_cells, parent_size_cells) = if depth >= 2 {
                    (
                        stack[depth - 2].child_addr_cells,
                        stack[depth - 2].child_size_cells,
                    )
                } else {
                    (2, 1)
                };

                let frame = &mut stack[depth - 1];
                match prop_name {
                    b"#address-cells" => {
                        if val.len() == 4 {
                            if let Some(c) = read_be_u32(val, 0) {
                                frame.child_addr_cells = c;
                            }
                        }
                    }
                    b"#size-cells" => {
                        if val.len() == 4 {
                            if let Some(c) = read_be_u32(val, 0) {
                                frame.child_size_cells = c;
                            }
                        }
                    }
                    b"model" => {
                        if frame.is_root {
                            summary.model_len = copy_model_string(&mut summary.model, val);
                        }
                    }
                    b"compatible" => {
                        if frame.is_root {
                            summary.compatible_len =
                                copy_compatible_list(&mut summary.compatible, val);
                        } else {
                            let (uart_hit, gic_hit) = classify_device_compatible(val);
                            if uart_hit {
                                frame.is_uart = true;
                            }
                            if gic_hit {
                                frame.is_gic = true;
                            }
                        }
                    }
                    b"device_type" => {
                        let dt = trim_trailing_nul(val);
                        if dt == b"cpu" {
                            frame.is_cpu = true;
                        } else if dt == b"memory" {
                            frame.is_memory = true;
                        }
                    }
                    b"reg" => {
                        let (r0, r1) = parse_reg_entries(val, parent_addr_cells, parent_size_cells);
                        if r0.is_some() {
                            frame.reg0 = r0;
                        }
                        if r1.is_some() {
                            frame.reg1 = r1;
                        }
                    }
                    _ => {}
                }
            }
            FDT_END => {
                if depth != 0 {
                    return Err("dtb: unclosed node before FDT_END");
                }
                if !root_seen {
                    return Err("dtb: empty structure block");
                }
                return Ok(summary);
            }
            _ => return Err("dtb: unknown FDT structure token"),
        }
    }

    Err("dtb: missing FDT_END token")
}

struct FdtBuilder<const N: usize> {
    struct_buf: [u8; N],
    struct_len: usize,
    strings_buf: [u8; 128],
    strings_len: usize,
    overflow: bool,
}

impl<const N: usize> FdtBuilder<N> {
    const fn new() -> Self {
        Self {
            struct_buf: [0u8; N],
            struct_len: 0,
            strings_buf: [0u8; 128],
            strings_len: 0,
            overflow: false,
        }
    }

    fn push_struct_bytes(&mut self, bytes: &[u8]) {
        if self.overflow || self.struct_len + bytes.len() > N {
            self.overflow = true;
            return;
        }
        self.struct_buf[self.struct_len..self.struct_len + bytes.len()].copy_from_slice(bytes);
        self.struct_len += bytes.len();
    }

    fn push_struct_u32(&mut self, v: u32) {
        self.push_struct_bytes(&v.to_be_bytes());
    }

    fn pad_struct4(&mut self) {
        while (self.struct_len & 3) != 0 {
            self.push_struct_bytes(&[0u8]);
        }
    }

    fn intern_string(&mut self, s: &str) -> u32 {
        let needle = s.as_bytes();
        let mut pos = 0usize;
        while pos < self.strings_len {
            let mut end = pos;
            while end < self.strings_len && self.strings_buf[end] != 0 {
                end += 1;
            }
            if &self.strings_buf[pos..end] == needle {
                return pos as u32;
            }
            pos = end + 1;
        }
        let offset = self.strings_len;
        if offset + needle.len() + 1 > self.strings_buf.len() {
            self.overflow = true;
            return 0;
        }
        self.strings_buf[offset..offset + needle.len()].copy_from_slice(needle);
        self.strings_buf[offset + needle.len()] = 0;
        self.strings_len += needle.len() + 1;
        offset as u32
    }

    fn begin_node(&mut self, name: &str) {
        self.push_struct_u32(FDT_BEGIN_NODE);
        self.push_struct_bytes(name.as_bytes());
        self.push_struct_bytes(&[0u8]);
        self.pad_struct4();
    }

    fn end_node(&mut self) {
        self.push_struct_u32(FDT_END_NODE);
    }

    fn nop(&mut self) {
        self.push_struct_u32(FDT_NOP);
    }

    fn prop_bytes(&mut self, name: &str, val: &[u8]) {
        let nameoff = self.intern_string(name);
        self.push_struct_u32(FDT_PROP);
        self.push_struct_u32(val.len() as u32);
        self.push_struct_u32(nameoff);
        self.push_struct_bytes(val);
        self.pad_struct4();
    }

    fn prop_str(&mut self, name: &str, s: &str) {
        let bytes = s.as_bytes();
        let mut tmp = [0u8; 64];
        let copy_len = bytes.len().min(63);
        tmp[..copy_len].copy_from_slice(&bytes[..copy_len]);
        tmp[copy_len] = 0;
        self.prop_bytes(name, &tmp[..copy_len + 1]);
    }

    fn prop_u32(&mut self, name: &str, v: u32) {
        self.prop_bytes(name, &v.to_be_bytes());
    }

    fn prop_cells(&mut self, name: &str, cells: &[u32]) {
        let mut tmp = [0u8; 48];
        let count = cells.len().min(12);
        for (i, &c) in cells[..count].iter().enumerate() {
            tmp[i * 4..i * 4 + 4].copy_from_slice(&c.to_be_bytes());
        }
        self.prop_bytes(name, &tmp[..count * 4]);
    }

    fn finish(&mut self) -> ([u8; N], usize) {
        self.push_struct_u32(FDT_END);
        let mut out = [0u8; N];
        if self.overflow {
            return (out, 0);
        }
        let off_mem_rsvmap = FDT_HEADER_SIZE;
        let rsv_len = 16usize; // Mandatory (0, 0) terminator entry
        let off_dt_struct = off_mem_rsvmap + rsv_len;
        let size_dt_struct = self.struct_len;
        let off_dt_strings = off_dt_struct + size_dt_struct;
        let size_dt_strings = self.strings_len;
        let raw_total = off_dt_strings + size_dt_strings;
        let total = match align4(raw_total) {
            Some(t) if t <= N => t,
            _ => return (out, 0),
        };

        let header_words: [u32; 10] = [
            FDT_MAGIC,
            total as u32,
            off_dt_struct as u32,
            off_dt_strings as u32,
            off_mem_rsvmap as u32,
            17, // FDT version 17
            16, // last_comp_version 16
            0,  // boot_cpuid_phys
            size_dt_strings as u32,
            size_dt_struct as u32,
        ];
        for (i, &w) in header_words.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }

        // Bytes 40..56 remain zeroed as the (0, 0) mem_rsvmap terminator.
        out[off_dt_struct..off_dt_struct + size_dt_struct]
            .copy_from_slice(&self.struct_buf[..size_dt_struct]);
        out[off_dt_strings..off_dt_strings + size_dt_strings]
            .copy_from_slice(&self.strings_buf[..size_dt_strings]);
        (out, total)
    }
}

/// Builds a valid IEEE 1275 FDT v17 binary describing a Rockchip RK3588 / Android AVF
/// mobile SoC with 4 CPUs, 2 GiB RAM, DesignWare UART2 (`0xFEB5_0000`), and GIC-600
/// (`0xFE60_0000` / `0xFE68_0000`).
pub fn build_sample_dtb_rk3588() -> ([u8; 512], usize) {
    // IEEE 1275 §2.3.5 default cell sizes (#address-cells=2, #size-cells=1)
    // keep all 4 CPUs, memory, UART, and GICv3 inside the 512-byte budget.
    let mut b = FdtBuilder::<512>::new();
    b.begin_node("");
    b.prop_str("model", "RK3588 AVF");
    b.prop_str("compatible", "rockchip,rk3588");

    b.begin_node("cpus");
    for cpu_name in ["cpu@0", "cpu@1", "cpu@2", "cpu@3"] {
        b.begin_node(cpu_name);
        b.prop_str("device_type", "cpu");
        b.end_node();
    }
    b.end_node();

    b.begin_node("memory");
    b.prop_str("device_type", "memory");
    b.prop_cells("reg", &[0x0, 0x0040_0000, 0x8000_0000]);
    b.end_node();

    b.begin_node("uart");
    b.prop_str("compatible", "snps,dw-apb-uart");
    b.prop_cells("reg", &[0x0, 0xFEB5_0000, 0x0100]);
    b.end_node();

    b.begin_node("gic");
    b.prop_str("compatible", "arm,gic-v3");
    b.prop_cells(
        "reg",
        &[0x0, 0xFE60_0000, 0x0001_0000, 0x0, 0xFE68_0000, 0x0010_0000],
    );
    b.end_node();

    b.end_node();
    b.finish()
}

/// Runs comprehensive deterministic self-tests for the FDT header validator,
/// structure-block walker, `#address-cells`/`#size-cells` decoder, and bounds checks.
pub fn dtb_selftest() -> bool {
    // 1. Validate RK3588 sample DTB round-trip
    let (rk_buf, rk_len) = build_sample_dtb_rk3588();
    if rk_len == 0 || rk_len > rk_buf.len() {
        return false;
    }
    let rk_hdr = match parse_fdt_header(&rk_buf[..rk_len]) {
        Ok(h) => h,
        Err(_) => return false,
    };
    if rk_hdr.magic != FDT_MAGIC
        || rk_hdr.version != 17
        || rk_hdr.last_comp_version != 16
        || rk_hdr.boot_cpuid_phys != 0
        || rk_hdr.totalsize as usize != rk_len
        || rk_hdr.off_mem_rsvmap != FDT_HEADER_SIZE as u32
        || rk_hdr.off_dt_struct < rk_hdr.off_mem_rsvmap
        || rk_hdr.size_dt_struct == 0
        || rk_hdr.size_dt_strings == 0
    {
        return false;
    }
    if count_mem_reservations(&rk_buf[..rk_len]) != Ok(0) {
        return false;
    }
    let rk = match parse_dtb(&rk_buf[..rk_len]) {
        Ok(s) => s,
        Err(_) => return false,
    };
    if rk.total_size as usize != rk_len
        || rk.version != 17
        || rk.node_count != 9
        || rk.cpu_count != 4
        || rk.memory_base != 0x0040_0000
        || rk.memory_size != 0x8000_0000
        || rk.uart_base != 0xFEB5_0000
        || rk.gic_dist_base != 0xFE60_0000
        || rk.gic_cpu_base != 0xFE68_0000
        || rk.model_str() != "RK3588 AVF"
        || rk.compatible_str() != "rockchip,rk3588"
    {
        return false;
    }

    // 2. Explicit #address-cells=<2>, #size-cells=<2>, 64-bit 4 GiB RAM,
    //    reversed property order (reg before compatible/device_type), FDT_NOP,
    //    and multi-entry NUL-separated compatible list (QEMU virt).
    let mut qb = FdtBuilder::<640>::new();
    qb.begin_node("");
    qb.nop();
    qb.prop_u32("#address-cells", 2);
    qb.prop_u32("#size-cells", 2);
    qb.prop_str("model", "QEMU ARM Virt");
    qb.prop_bytes("compatible", b"qemu,virt\0linux,dummy-virt\0");

    qb.begin_node("cpus");
    qb.begin_node("cpu@0");
    qb.prop_str("device_type", "cpu");
    qb.end_node();
    qb.begin_node("cpu@1");
    qb.prop_str("device_type", "cpu");
    qb.end_node();
    qb.end_node();

    qb.begin_node("ram@40000000");
    qb.prop_cells("reg", &[0x0, 0x4000_0000, 0x1, 0x0000_0000]);
    qb.prop_str("device_type", "memory");
    qb.end_node();

    qb.begin_node("pl011@9000000");
    qb.prop_cells("reg", &[0x0, 0x0900_0000, 0x0, 0x1000]);
    qb.prop_bytes("compatible", b"arm,pl011\0arm,primecell\0");
    qb.end_node();

    qb.begin_node("intc@8000000");
    qb.prop_cells(
        "reg",
        &[0x0, 0x0800_0000, 0x0, 0x1_0000, 0x0, 0x0801_0000, 0x0, 0x1_0000],
    );
    qb.prop_str("compatible", "arm,cortex-a15-gic");
    qb.end_node();

    qb.end_node();
    let (q_buf, q_len) = qb.finish();
    if q_len == 0 {
        return false;
    }
    let q = match parse_dtb(&q_buf[..q_len]) {
        Ok(s) => s,
        Err(_) => return false,
    };
    if q.cpu_count != 2
        || q.memory_base != 0x4000_0000
        || q.memory_size != 0x1_0000_0000
        || q.uart_base != 0x0900_0000
        || q.gic_dist_base != 0x0800_0000
        || q.gic_cpu_base != 0x0801_0000
        || q.compatible_str() != "qemu,virt,linux,dummy-virt"
    {
        return false;
    }

    // 3. Explicit #address-cells=<1>, #size-cells=<1> (32-bit cell encoding)
    let mut b32 = FdtBuilder::<384>::new();
    b32.begin_node("");
    b32.prop_u32("#address-cells", 1);
    b32.prop_u32("#size-cells", 1);
    b32.begin_node("memory@10000000");
    b32.prop_cells("reg", &[0x1000_0000, 0x2000_0000]);
    b32.end_node();
    b32.end_node();
    let (blob_32, len32) = b32.finish();
    if len32 == 0 {
        return false;
    }
    let s32 = match parse_dtb(&blob_32[..len32]) {
        Ok(s) => s,
        Err(_) => return false,
    };
    if s32.memory_base != 0x1000_0000 || s32.memory_size != 0x2000_0000 {
        return false;
    }

    // 4. Negative boundary checks: corrupt magic, truncated blob, bad totalsize,
    //    unknown token, unclosed node, and out-of-bounds property nameoff
    if parse_dtb(&[]).is_ok() || parse_dtb(&rk_buf[..16]).is_ok() {
        return false;
    }
    let mut bad_magic = rk_buf;
    bad_magic[0] = 0xDE;
    if parse_dtb(&bad_magic[..rk_len]).is_ok() {
        return false;
    }
    if parse_dtb(&rk_buf[..rk_len - 4]).is_ok() {
        return false;
    }
    let mut bad_token = rk_buf;
    let struct_off = rk_hdr.off_dt_struct as usize;
    bad_token[struct_off..struct_off + 4].copy_from_slice(&0x0000_00FFu32.to_be_bytes());
    if parse_dtb(&bad_token[..rk_len]).is_ok() {
        return false;
    }

    let mut unclosed = FdtBuilder::<256>::new();
    unclosed.begin_node("");
    unclosed.begin_node("orphan");
    let (unclosed_blob, unclosed_len) = unclosed.finish();
    if unclosed_len == 0 || parse_dtb(&unclosed_blob[..unclosed_len]).is_ok() {
        return false;
    }

    let mut bad_nameoff = blob_32;
    // Corrupt the first property's nameoff word in the 32-bit sample DTB.
    let hdr32 = match parse_fdt_header(&blob_32[..len32]) {
        Ok(h) => h,
        Err(_) => return false,
    };
    let prop_nameoff_pos = (hdr32.off_dt_struct as usize) + 8 + 8;
    bad_nameoff[prop_nameoff_pos..prop_nameoff_pos + 4]
        .copy_from_slice(&0xFFFF_0000u32.to_be_bytes());
    if parse_dtb(&bad_nameoff[..len32]).is_ok() {
        return false;
    }

    true
}
