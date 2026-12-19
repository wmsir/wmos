//! Kernel GDB Remote Serial Protocol (RSP) Stub (`arch/gdbstub.rs`).
//!
//! Implements authentic GDB RSP packet framing (`$<data>#<cc>`), x86_64 target
//! register serialization (`rax..r15, rip, eflags, cs, ss, ds, es, fs, gs`),
//! page-table-validated memory inspection (`m`/`M`), `INT3` (`0xCC`) software
//! breakpoint patching (`Z0`/`z0`), and execution control (`c`/`s`/`k`/`D`)
//! over COM1/COM2 UART or deterministic in-memory buffer transports.

use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

use crate::arch::gdt;
use crate::arch::idt::InterruptFrame;
use crate::arch::io::{inb, outb};
use crate::mem::vmm;

/// Maximum number of concurrent software `INT3` breakpoints tracked by the stub.
#[allow(dead_code)]
pub const MAX_SW_BREAKPOINTS: usize = 16;

/// x86_64 software breakpoint instruction opcode (`INT3`).
#[allow(dead_code)]
pub const INT3_OPCODE: u8 = 0xCC;

/// `RFLAGS.TF` (Trap Flag, bit 8) enabling hardware single-step `#DB` traps.
#[allow(dead_code)]
pub const EFLAGS_TF: u32 = 1 << 8;

/// GDB SIGTRAP stop signal number (`S05`).
#[allow(dead_code)]
pub const SIGTRAP: u8 = 5;

/// Standard x86_64 GDB `g`/`G` register payload size in raw bytes
/// (17 x 64-bit GPRs/RIP = 136B + 7 x 32-bit EFLAGS/segment regs = 28B).
#[allow(dead_code)]
pub const GDB_REGS_BYTE_LEN: usize = 164;

/// Standard x86_64 GDB `g`/`G` register payload size in ASCII hex characters.
#[allow(dead_code)]
pub const GDB_REGS_HEX_LEN: usize = GDB_REGS_BYTE_LEN * 2;

/// Maximum bytes returned by a single `m<addr>,<len>` read (fits inside `PacketSize=4096`).
const MAX_MEM_READ_LEN: usize = 2048;

/// COM1 I/O base port (`0x3F8`).
#[allow(dead_code)]
pub const COM1_PORT: u16 = 0x3F8;

/// COM2 I/O base port (`0x2F8`).
#[allow(dead_code)]
pub const COM2_PORT: u16 = 0x2F8;

const LSR_RX_READY: u8 = 0x01;
const LSR_TX_EMPTY: u8 = 0x20;
const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Byte-oriented transport abstraction for GDB RSP sessions (COM1, COM2, or memory buffer).
#[allow(dead_code)]
pub trait GdbTransport {
    fn read_byte(&mut self) -> Option<u8>;
    fn write_byte(&mut self, byte: u8);

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_byte(b);
        }
    }
}

/// Raw 16550 UART serial transport targeting COM1 (`0x3F8`) or COM2 (`0x2F8`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct SerialPortTransport {
    base_port: u16,
}

#[allow(dead_code)]
impl SerialPortTransport {
    /// Creates a GDB RSP transport bound to a raw UART I/O base port.
    pub const fn new(base_port: u16) -> Self {
        Self { base_port }
    }

    /// Creates a GDB RSP transport on COM1 (`0x3F8`).
    pub const fn com1() -> Self {
        Self::new(COM1_PORT)
    }

    /// Creates a GDB RSP transport on COM2 (`0x2F8`).
    pub const fn com2() -> Self {
        Self::new(COM2_PORT)
    }

    /// Returns the UART I/O base port address.
    pub const fn base_port(&self) -> u16 {
        self.base_port
    }
}

impl GdbTransport for SerialPortTransport {
    fn read_byte(&mut self) -> Option<u8> {
        unsafe {
            if (inb(self.base_port + 5) & LSR_RX_READY) != 0 {
                Some(inb(self.base_port))
            } else {
                None
            }
        }
    }

    fn write_byte(&mut self, byte: u8) {
        unsafe {
            for _ in 0..100_000 {
                if (inb(self.base_port + 5) & LSR_TX_EMPTY) != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            outb(self.base_port, byte);
        }
    }
}

/// Deterministic in-memory ring/buffer transport for headless RSP testing and selftests.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct BufferTransport {
    pub rx: Vec<u8>,
    pub rx_pos: usize,
    pub tx: Vec<u8>,
}

#[allow(dead_code)]
impl BufferTransport {
    pub fn from_rx(input: &[u8]) -> Self {
        Self {
            rx: input.to_vec(),
            rx_pos: 0,
            tx: Vec::new(),
        }
    }
}

impl GdbTransport for BufferTransport {
    fn read_byte(&mut self) -> Option<u8> {
        if self.rx_pos < self.rx.len() {
            let b = self.rx[self.rx_pos];
            self.rx_pos += 1;
            Some(b)
        } else {
            None
        }
    }

    fn write_byte(&mut self, byte: u8) {
        self.tx.push(byte);
    }
}

/// Computes the standard GDB RSP modulo-256 checksum over `data`.
#[allow(dead_code)]
#[inline]
pub fn rsp_checksum(data: &[u8]) -> u8 {
    let mut sum = 0u8;
    for &b in data {
        sum = sum.wrapping_add(b);
    }
    sum
}

/// Encodes `payload` into a framed GDB RSP packet `$<payload>#<2-hex-checksum>`.
#[allow(dead_code)]
pub fn encode_packet(payload: &[u8]) -> Vec<u8> {
    let csum = rsp_checksum(payload);
    let mut out = Vec::with_capacity(payload.len() + 4);
    out.push(b'$');
    out.extend_from_slice(payload);
    out.push(b'#');
    out.push(HEX_LOWER[(csum >> 4) as usize]);
    out.push(HEX_LOWER[(csum & 0x0F) as usize]);
    out
}

/// Decodes a framed GDB RSP packet (`[+...]$<payload>#<cc>`).
///
/// Strips any leading `+` ACK bytes, locates the `$`..`#` payload body and trailing
/// 2-digit hex checksum, and returns `Some((payload, checksum_valid))`. Returns `None`
/// if packet framing is incomplete or the checksum field is not valid hexadecimal.
#[allow(dead_code)]
pub fn decode_packet(raw: &[u8]) -> Option<(&[u8], bool)> {
    let mut start = 0usize;
    while start < raw.len() && raw[start] == b'+' {
        start += 1;
    }
    if start >= raw.len() || raw[start] != b'$' {
        return None;
    }
    let body_start = start + 1;
    let hash_rel = raw[body_start..].iter().position(|&b| b == b'#')?;
    let hash_idx = body_start + hash_rel;
    if hash_idx + 2 >= raw.len() {
        return None;
    }
    let hi = parse_hex_nibble(raw[hash_idx + 1])?;
    let lo = parse_hex_nibble(raw[hash_idx + 2])?;
    let expected = (hi << 4) | lo;
    let payload = &raw[body_start..hash_idx];
    let actual = rsp_checksum(payload);
    Some((payload, actual == expected))
}

/// Standard x86_64 GDB target register file (`64bit-core.xml` order).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GdbRegsX64 {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub rsp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub eflags: u32,
    pub cs: u32,
    pub ss: u32,
    pub ds: u32,
    pub es: u32,
    pub fs: u32,
    pub gs: u32,
}

impl Default for GdbRegsX64 {
    fn default() -> Self {
        Self {
            rax: 0,
            rbx: 0,
            rcx: 0,
            rdx: 0,
            rsi: 0,
            rdi: 0,
            rbp: 0,
            rsp: 0,
            r8: 0,
            r9: 0,
            r10: 0,
            r11: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,
            rip: 0,
            eflags: 0x0000_0002,
            cs: gdt::KERNEL_CS as u32,
            ss: gdt::KERNEL_DS as u32,
            ds: gdt::KERNEL_DS as u32,
            es: gdt::KERNEL_DS as u32,
            fs: 0,
            gs: 0,
        }
    }
}

#[allow(dead_code)]
impl GdbRegsX64 {
    /// Captures x86_64 register state from an IDT [`InterruptFrame`].
    pub fn from_interrupt_frame(frame: &InterruptFrame) -> Self {
        Self {
            rax: frame.rax,
            rbx: frame.rbx,
            rcx: frame.rcx,
            rdx: frame.rdx,
            rsi: frame.rsi,
            rdi: frame.rdi,
            rbp: frame.rbp,
            rsp: frame.rsp,
            r8: frame.r8,
            r9: frame.r9,
            r10: frame.r10,
            r11: frame.r11,
            r12: frame.r12,
            r13: frame.r13,
            r14: frame.r14,
            r15: frame.r15,
            rip: frame.rip,
            eflags: frame.rflags as u32,
            cs: frame.cs as u32,
            ss: frame.ss as u32,
            ds: gdt::KERNEL_DS as u32,
            es: gdt::KERNEL_DS as u32,
            fs: 0,
            gs: 0,
        }
    }

    /// Writes modified GDB register values back into an IDT [`InterruptFrame`].
    pub fn apply_to_interrupt_frame(&self, frame: &mut InterruptFrame) {
        frame.rax = self.rax;
        frame.rbx = self.rbx;
        frame.rcx = self.rcx;
        frame.rdx = self.rdx;
        frame.rsi = self.rsi;
        frame.rdi = self.rdi;
        frame.rbp = self.rbp;
        frame.rsp = self.rsp;
        frame.r8 = self.r8;
        frame.r9 = self.r9;
        frame.r10 = self.r10;
        frame.r11 = self.r11;
        frame.r12 = self.r12;
        frame.r13 = self.r13;
        frame.r14 = self.r14;
        frame.r15 = self.r15;
        frame.rip = self.rip;
        frame.rflags = (frame.rflags & 0xFFFF_FFFF_0000_0000) | (self.eflags as u64);
        frame.cs = self.cs as u64;
        frame.ss = self.ss as u64;
    }

    /// Serializes all 24 target registers into 328 little-endian lowercase hex ASCII bytes.
    pub fn to_hex(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(GDB_REGS_HEX_LEN);
        for reg in [
            self.rax, self.rbx, self.rcx, self.rdx, self.rsi, self.rdi, self.rbp, self.rsp,
            self.r8, self.r9, self.r10, self.r11, self.r12, self.r13, self.r14, self.r15,
            self.rip,
        ] {
            push_hex_bytes(&mut out, &reg.to_le_bytes());
        }
        for reg in [
            self.eflags,
            self.cs,
            self.ss,
            self.ds,
            self.es,
            self.fs,
            self.gs,
        ] {
            push_hex_bytes(&mut out, &reg.to_le_bytes());
        }
        out
    }

    /// Parses 328 little-endian hex ASCII bytes (as sent by GDB `G`) into the register file.
    pub fn from_hex(&mut self, hex: &[u8]) -> bool {
        if hex.len() != GDB_REGS_HEX_LEN {
            return false;
        }
        let mut raw = [0u8; GDB_REGS_BYTE_LEN];
        for i in 0..GDB_REGS_BYTE_LEN {
            let Some(hi) = parse_hex_nibble(hex[i * 2]) else {
                return false;
            };
            let Some(lo) = parse_hex_nibble(hex[i * 2 + 1]) else {
                return false;
            };
            raw[i] = (hi << 4) | lo;
        }

        let r64 = |idx: usize| -> u64 {
            let o = idx * 8;
            u64::from_le_bytes([
                raw[o],
                raw[o + 1],
                raw[o + 2],
                raw[o + 3],
                raw[o + 4],
                raw[o + 5],
                raw[o + 6],
                raw[o + 7],
            ])
        };
        let r32 = |idx: usize| -> u32 {
            let o = 17 * 8 + idx * 4;
            u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]])
        };

        self.rax = r64(0);
        self.rbx = r64(1);
        self.rcx = r64(2);
        self.rdx = r64(3);
        self.rsi = r64(4);
        self.rdi = r64(5);
        self.rbp = r64(6);
        self.rsp = r64(7);
        self.r8 = r64(8);
        self.r9 = r64(9);
        self.r10 = r64(10);
        self.r11 = r64(11);
        self.r12 = r64(12);
        self.r13 = r64(13);
        self.r14 = r64(14);
        self.r15 = r64(15);
        self.rip = r64(16);
        self.eflags = r32(0);
        self.cs = r32(1);
        self.ss = r32(2);
        self.ds = r32(3);
        self.es = r32(4);
        self.fs = r32(5);
        self.gs = r32(6);
        true
    }
}

/// Software `INT3` (`0xCC`) breakpoint patch record saving the original instruction byte.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwBreakpoint {
    pub active: bool,
    pub addr: u64,
    pub orig_byte: u8,
    pub kind: u8,
}

impl SwBreakpoint {
    const EMPTY: Self = Self {
        active: false,
        addr: 0,
        orig_byte: 0,
        kind: 0,
    };
}

/// Target execution state driven by GDB RSP `c`, `s`, and `k`/`D` commands.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GdbRunState {
    Halted,
    Continue,
    SingleStep,
    Detached,
}

/// Stateful kernel GDB Remote Serial Protocol (RSP) stub.
#[allow(dead_code)]
pub struct GdbStub {
    pub regs: GdbRegsX64,
    pub breakpoints: [SwBreakpoint; MAX_SW_BREAKPOINTS],
    pub stop_signal: u8,
    pub run_state: GdbRunState,
}

impl Default for GdbStub {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl GdbStub {
    /// Creates a halted GDB stub initialized with default x86_64 kernel registers and `SIGTRAP`.
    pub fn new() -> Self {
        Self {
            regs: GdbRegsX64::default(),
            breakpoints: [SwBreakpoint::EMPTY; MAX_SW_BREAKPOINTS],
            stop_signal: SIGTRAP,
            run_state: GdbRunState::Halted,
        }
    }

    /// Creates a GDB stub populated from a live CPU [`InterruptFrame`] and halt signal.
    pub fn from_interrupt_frame(frame: &InterruptFrame, stop_signal: u8) -> Self {
        Self {
            regs: GdbRegsX64::from_interrupt_frame(frame),
            breakpoints: [SwBreakpoint::EMPTY; MAX_SW_BREAKPOINTS],
            stop_signal,
            run_state: GdbRunState::Halted,
        }
    }

    /// Returns the number of currently active software breakpoints.
    pub fn active_breakpoint_count(&self) -> usize {
        self.breakpoints.iter().filter(|bp| bp.active).count()
    }

    /// Looks up an active software breakpoint at `addr`.
    pub fn find_breakpoint(&self, addr: u64) -> Option<SwBreakpoint> {
        self.breakpoints
            .iter()
            .copied()
            .find(|bp| bp.active && bp.addr == addr)
    }

    /// Inserts a software `INT3` (`0xCC`) breakpoint at `addr`, saving the original byte.
    pub fn insert_sw_breakpoint(&mut self, addr: u64, kind: u8) -> Result<(), &'static str> {
        if let Some(existing) = self.breakpoints.iter().find(|bp| bp.active && bp.addr == addr) {
            let _ = existing;
            return Ok(());
        }
        let slot = self
            .breakpoints
            .iter_mut()
            .find(|bp| !bp.active)
            .ok_or("E28")?;

        let orig = safe_read_byte(addr).ok_or("E14")?;
        if !safe_write_byte(addr, INT3_OPCODE) {
            return Err("E14");
        }
        *slot = SwBreakpoint {
            active: true,
            addr,
            orig_byte: orig,
            kind,
        };
        Ok(())
    }

    /// Removes a software `INT3` breakpoint at `addr` and restores the original opcode byte.
    pub fn remove_sw_breakpoint(&mut self, addr: u64) -> Result<(), &'static str> {
        let slot = self
            .breakpoints
            .iter_mut()
            .find(|bp| bp.active && bp.addr == addr)
            .ok_or("E02")?;

        let orig = slot.orig_byte;
        if !safe_write_byte(addr, orig) {
            return Err("E14");
        }
        *slot = SwBreakpoint::EMPTY;
        Ok(())
    }

    /// Restores and clears all active software breakpoints (used on `k` kill/detach).
    pub fn clear_all_breakpoints(&mut self) {
        for slot in self.breakpoints.iter_mut() {
            if slot.active {
                let _ = safe_write_byte(slot.addr, slot.orig_byte);
                *slot = SwBreakpoint::EMPTY;
            }
        }
    }

    /// Dispatches a decoded GDB RSP command payload and returns the raw response payload
    /// (unframed; callers wrap with [`encode_packet`] when sending on the wire).
    pub fn handle_packet(&mut self, cmd: &[u8]) -> Vec<u8> {
        if cmd.is_empty() {
            return Vec::new();
        }

        if cmd == b"?" {
            return format_stop_reply(self.stop_signal);
        }

        if cmd == b"qSupported" || cmd.starts_with(b"qSupported:") {
            return b"PacketSize=4096;swbreak+;hwbreak+".to_vec();
        }

        if cmd == b"qAttached" || cmd.starts_with(b"qAttached:") {
            return b"1".to_vec();
        }

        if cmd == b"qC" {
            return b"QC1".to_vec();
        }

        if cmd == b"g" {
            return self.regs.to_hex();
        }

        if cmd[0] == b'G' {
            return if self.regs.from_hex(&cmd[1..]) {
                b"OK".to_vec()
            } else {
                b"E22".to_vec()
            };
        }

        if cmd[0] == b'm' {
            return self.handle_mem_read(&cmd[1..]);
        }

        if cmd[0] == b'M' {
            return self.handle_mem_write(&cmd[1..]);
        }

        if cmd.starts_with(b"Z0,") {
            return match parse_bp_args(&cmd[3..]) {
                Some((addr, kind)) => match self.insert_sw_breakpoint(addr, kind) {
                    Ok(()) => b"OK".to_vec(),
                    Err(code) => code.as_bytes().to_vec(),
                },
                None => b"E22".to_vec(),
            };
        }

        if cmd.starts_with(b"z0,") {
            return match parse_bp_args(&cmd[3..]) {
                Some((addr, _kind)) => match self.remove_sw_breakpoint(addr) {
                    Ok(()) => b"OK".to_vec(),
                    Err(code) => code.as_bytes().to_vec(),
                },
                None => b"E22".to_vec(),
            };
        }

        if cmd[0] == b'c' {
            if cmd.len() > 1 {
                let Some(addr) = parse_hex_u64(&cmd[1..]) else {
                    return b"E22".to_vec();
                };
                self.regs.rip = addr;
            }
            self.regs.eflags &= !EFLAGS_TF;
            self.run_state = GdbRunState::Continue;
            return b"OK".to_vec();
        }

        if cmd[0] == b's' {
            if cmd.len() > 1 {
                let Some(addr) = parse_hex_u64(&cmd[1..]) else {
                    return b"E22".to_vec();
                };
                self.regs.rip = addr;
            }
            self.regs.eflags |= EFLAGS_TF;
            self.stop_signal = SIGTRAP;
            self.run_state = GdbRunState::SingleStep;
            return format_stop_reply(SIGTRAP);
        }

        if cmd == b"k" || cmd == b"D" || cmd.starts_with(b"D;") {
            self.clear_all_breakpoints();
            self.regs.eflags &= !EFLAGS_TF;
            self.run_state = GdbRunState::Detached;
            return b"OK".to_vec();
        }

        if cmd[0] == b'H' {
            return b"OK".to_vec();
        }

        Vec::new()
    }

    /// Reads one framed RSP packet from `transport`, sends `+`/`-` ACK/NACK, dispatches
    /// [`Self::handle_packet`], and writes the framed reply `$<resp>#<cc>`.
    ///
    /// Returns `true` if a complete packet frame was processed, `false` if no packet arrived.
    pub fn process_transport<T: GdbTransport>(&mut self, transport: &mut T) -> bool {
        let mut frame = Vec::new();
        let mut in_packet = false;
        let mut hash_seen = false;
        let mut csum_rem = 0usize;

        while let Some(b) = transport.read_byte() {
            if !in_packet {
                if b == b'$' {
                    in_packet = true;
                    frame.clear();
                    frame.push(b);
                } else if b == 0x03 {
                    // Ctrl-C interrupt from GDB host
                    self.stop_signal = SIGTRAP;
                    self.run_state = GdbRunState::Halted;
                    let reply = encode_packet(&format_stop_reply(SIGTRAP));
                    transport.write_bytes(&reply);
                    return true;
                }
                continue;
            }

            frame.push(b);
            if !hash_seen {
                if b == b'#' {
                    hash_seen = true;
                    csum_rem = 2;
                } else if frame.len() > 4096 {
                    transport.write_byte(b'-');
                    return true;
                }
            } else {
                csum_rem -= 1;
                if csum_rem == 0 {
                    break;
                }
            }
        }

        if !in_packet || !hash_seen || csum_rem != 0 {
            return false;
        }

        match decode_packet(&frame) {
            Some((payload, true)) => {
                transport.write_byte(b'+');
                let resp = self.handle_packet(payload);
                let encoded = encode_packet(&resp);
                transport.write_bytes(&encoded);
                true
            }
            _ => {
                transport.write_byte(b'-');
                true
            }
        }
    }

    fn handle_mem_read(&self, args: &[u8]) -> Vec<u8> {
        let Some(comma) = args.iter().position(|&b| b == b',') else {
            return b"E22".to_vec();
        };
        let Some(addr) = parse_hex_u64(&args[..comma]) else {
            return b"E22".to_vec();
        };
        let Some(len_u64) = parse_hex_u64(&args[comma + 1..]) else {
            return b"E22".to_vec();
        };
        if len_u64 as usize > MAX_MEM_READ_LEN {
            return b"E22".to_vec();
        }
        let len = len_u64 as usize;
        if len == 0 {
            return Vec::new();
        }
        if addr.checked_add(len as u64).is_none() {
            return b"E14".to_vec();
        }

        let mut out = Vec::with_capacity(len * 2);
        for offset in 0..len {
            let Some(byte) = safe_read_byte(addr + offset as u64) else {
                return b"E14".to_vec();
            };
            out.push(HEX_LOWER[(byte >> 4) as usize]);
            out.push(HEX_LOWER[(byte & 0x0F) as usize]);
        }
        out
    }

    fn handle_mem_write(&self, args: &[u8]) -> Vec<u8> {
        let Some(colon) = args.iter().position(|&b| b == b':') else {
            return b"E22".to_vec();
        };
        let header = &args[..colon];
        let hex_data = &args[colon + 1..];
        let Some(comma) = header.iter().position(|&b| b == b',') else {
            return b"E22".to_vec();
        };
        let Some(addr) = parse_hex_u64(&header[..comma]) else {
            return b"E22".to_vec();
        };
        let Some(len_u64) = parse_hex_u64(&header[comma + 1..]) else {
            return b"E22".to_vec();
        };
        let len = len_u64 as usize;
        if len > MAX_MEM_READ_LEN || hex_data.len() != len * 2 {
            return b"E22".to_vec();
        }
        if addr.checked_add(len as u64).is_none() {
            return b"E14".to_vec();
        }

        // Validate entire address range before writing any byte.
        for offset in 0..len {
            if safe_read_byte(addr + offset as u64).is_none() {
                return b"E14".to_vec();
            }
        }
        for offset in 0..len {
            let (Some(hi), Some(lo)) = (
                parse_hex_nibble(hex_data[offset * 2]),
                parse_hex_nibble(hex_data[offset * 2 + 1]),
            ) else {
                return b"E22".to_vec();
            };
            if !safe_write_byte(addr + offset as u64, (hi << 4) | lo) {
                return b"E14".to_vec();
            }
        }
        b"OK".to_vec()
    }
}

#[inline]
fn is_canonical_addr(addr: u64) -> bool {
    let sign_ext = (addr as i64) >> 47;
    sign_ext == 0 || sign_ext == -1
}

/// Safely reads one byte from virtual address `addr` via page-table translation and HHDM.
fn safe_read_byte(addr: u64) -> Option<u8> {
    if addr < 0x1000 || !is_canonical_addr(addr) {
        return None;
    }
    let hhdm = vmm::hhdm_offset();
    if hhdm == 0 {
        return None;
    }
    let phys = vmm::translate(addr)?;
    let ptr = phys.checked_add(hhdm)? as *const u8;
    Some(unsafe { read_volatile(ptr) })
}

/// Safely writes one byte to virtual address `addr` via page-table translation and HHDM.
fn safe_write_byte(addr: u64, val: u8) -> bool {
    if addr < 0x1000 || !is_canonical_addr(addr) {
        return false;
    }
    let hhdm = vmm::hhdm_offset();
    if hhdm == 0 {
        return false;
    }
    let Some(phys) = vmm::translate(addr) else {
        return false;
    };
    let Some(hhdm_addr) = phys.checked_add(hhdm) else {
        return false;
    };
    unsafe {
        write_volatile(hhdm_addr as *mut u8, val);
    }
    true
}

#[inline]
fn parse_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_hex_u64(hex: &[u8]) -> Option<u64> {
    if hex.is_empty() || hex.len() > 16 {
        return None;
    }
    let mut val = 0u64;
    for &b in hex {
        let nib = parse_hex_nibble(b)? as u64;
        val = (val << 4) | nib;
    }
    Some(val)
}

fn parse_bp_args(args: &[u8]) -> Option<(u64, u8)> {
    let comma = args.iter().position(|&b| b == b',')?;
    let addr = parse_hex_u64(&args[..comma])?;
    let kind_slice = &args[comma + 1..];
    let kind_end = kind_slice
        .iter()
        .position(|&b| b == b';')
        .unwrap_or(kind_slice.len());
    let kind_val = parse_hex_u64(&kind_slice[..kind_end])?;
    if kind_val > u8::MAX as u64 {
        return None;
    }
    Some((addr, kind_val as u8))
}

fn format_stop_reply(sig: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(3);
    out.push(b'S');
    out.push(HEX_LOWER[(sig >> 4) as usize]);
    out.push(HEX_LOWER[(sig & 0x0F) as usize]);
    out
}

fn push_hex_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    for &b in bytes {
        out.push(HEX_LOWER[(b >> 4) as usize]);
        out.push(HEX_LOWER[(b & 0x0F) as usize]);
    }
}

fn format_hex_u64_minimal(val: u64) -> Vec<u8> {
    if val == 0 {
        return b"0".to_vec();
    }
    let mut digits = [0u8; 16];
    let mut idx = 16usize;
    let mut n = val;
    while n > 0 {
        idx -= 1;
        digits[idx] = HEX_LOWER[(n & 0x0F) as usize];
        n >>= 4;
    }
    digits[idx..].to_vec()
}

/// Self-test verifying RSP framing/checksums, `?` -> `S05`, `qSupported`, `g`/`G` register hex
/// serialization, safe `m` memory reads (`E14` on invalid addresses), `Z0`/`z0` `INT3` software
/// breakpoint patching/restoration, `s`/`c` `RFLAGS.TF` single-step toggling, and transport ACK.
#[allow(dead_code)]
pub fn gdbstub_selftest() -> bool {
    // 1. Packet framing & checksum encode/decode (including '+' ACK prefix & bad checksum detection)
    if rsp_checksum(b"?") != 0x3F {
        return false;
    }
    let enc_q = encode_packet(b"?");
    if enc_q.as_slice() != b"$?#3f" {
        return false;
    }
    if decode_packet(&enc_q) != Some((b"?".as_slice(), true)) {
        return false;
    }
    if decode_packet(b"+$qSupported#37") != Some((b"qSupported".as_slice(), true)) {
        return false;
    }
    if decode_packet(b"$?#00") != Some((b"?".as_slice(), false)) {
        return false;
    }
    if decode_packet(b"invalid").is_some() || decode_packet(b"$?#zz").is_some() {
        return false;
    }

    // 2. Command dispatcher: ? -> S05 and qSupported
    let mut stub = GdbStub::new();
    if stub.handle_packet(b"?").as_slice() != b"S05" {
        return false;
    }
    if stub.handle_packet(b"qSupported").as_slice() != b"PacketSize=4096;swbreak+;hwbreak+" {
        return false;
    }

    // 3. Register hex dump (`g`) and write-back (`G`) in little-endian x86_64 order
    stub.regs.rax = 0x1122_3344_5566_7788;
    stub.regs.rip = 0xFFFF_FFFF_8000_1234;
    stub.regs.eflags = 0x0000_0202;
    let regs_hex = stub.handle_packet(b"g");
    if regs_hex.len() != GDB_REGS_HEX_LEN {
        return false;
    }
    if &regs_hex[0..16] != b"8877665544332211" {
        return false;
    }
    let mut write_g_cmd = Vec::with_capacity(1 + GDB_REGS_HEX_LEN);
    write_g_cmd.push(b'G');
    write_g_cmd.extend_from_slice(&regs_hex);
    stub.regs.rax = 0;
    if stub.handle_packet(&write_g_cmd).as_slice() != b"OK" {
        return false;
    }
    if stub.regs.rax != 0x1122_3344_5566_7788 || stub.regs.rip != 0xFFFF_FFFF_8000_1234 {
        return false;
    }

    // 4. Safe memory read (`m`): reject null address with E14, read live writable buffer
    if stub.handle_packet(b"m0,4").as_slice() != b"E14" {
        return false;
    }
    let mut code_buf: [u8; 4] = [0x90, 0x55, 0x48, 0xC3];
    let buf_addr = (&mut code_buf[0] as *mut u8) as u64;
    let addr_hex = format_hex_u64_minimal(buf_addr);

    let mut mem_cmd = Vec::with_capacity(addr_hex.len() + 3);
    mem_cmd.push(b'm');
    mem_cmd.extend_from_slice(&addr_hex);
    mem_cmd.extend_from_slice(b",4");
    if stub.handle_packet(&mem_cmd).as_slice() != b"905548c3" {
        return false;
    }

    // 5. Software breakpoint insert (`Z0`) & remove (`z0`) patching real `0xCC` INT3 byte
    let mut z_ins = Vec::with_capacity(addr_hex.len() + 5);
    z_ins.extend_from_slice(b"Z0,");
    z_ins.extend_from_slice(&addr_hex);
    z_ins.extend_from_slice(b",1");
    if stub.handle_packet(&z_ins).as_slice() != b"OK" {
        return false;
    }
    if stub.active_breakpoint_count() != 1 {
        return false;
    }
    let patched_byte = unsafe { read_volatile(&code_buf[0]) };
    if patched_byte != INT3_OPCODE {
        return false;
    }
    if stub.find_breakpoint(buf_addr).map(|bp| bp.orig_byte) != Some(0x90) {
        return false;
    }

    let mut z_rem = Vec::with_capacity(addr_hex.len() + 5);
    z_rem.extend_from_slice(b"z0,");
    z_rem.extend_from_slice(&addr_hex);
    z_rem.extend_from_slice(b",1");
    if stub.handle_packet(&z_rem).as_slice() != b"OK" {
        return false;
    }
    if stub.active_breakpoint_count() != 0 {
        return false;
    }
    let restored_byte = unsafe { read_volatile(&code_buf[0]) };
    if restored_byte != 0x90 {
        return false;
    }

    // 6. Single-step (`s`) sets RFLAGS.TF bit 8; continue (`c`) clears RFLAGS.TF
    if (stub.regs.eflags & EFLAGS_TF) != 0 {
        return false;
    }
    if stub.handle_packet(b"s").as_slice() != b"S05" {
        return false;
    }
    if (stub.regs.eflags & EFLAGS_TF) == 0 || stub.run_state != GdbRunState::SingleStep {
        return false;
    }
    if stub.handle_packet(b"c").as_slice() != b"OK" {
        return false;
    }
    if (stub.regs.eflags & EFLAGS_TF) != 0 || stub.run_state != GdbRunState::Continue {
        return false;
    }

    // 7. End-to-end BufferTransport framed exchange and kill/detach (`k`)
    let mut transport = BufferTransport::from_rx(b"+$?#3f");
    if !stub.process_transport(&mut transport) {
        return false;
    }
    if transport.tx.as_slice() != b"+$S05#b8" {
        return false;
    }
    if stub.handle_packet(b"k").as_slice() != b"OK" || stub.run_state != GdbRunState::Detached {
        return false;
    }

    true
}
