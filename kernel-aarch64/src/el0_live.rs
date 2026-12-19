//! Live ARM64 EL0 Userspace Execution Runtime & Cross-Arch `wmos-core` Unified Services.
//!
//! Bridges `crate::el0_user`, `crate::mmu`, and `wmos_core` (`tar_vfs`, `elf_header`,
//! `net_proto`) in pure `#![no_std]` + `alloc`, integer-only Rust:
//! - Extracts an authentic `EM_AARCH64` ELF64 binary from a POSIX USTAR archive
//! - Validates strict W^X and page separation via `wmos_core::elf_header::parse_elf64_with_policy`
//!   and `crate::el0_user::parse_aarch64_elf`
//! - Loads `PT_LOAD` segments into contiguous guest RAM and maps W^X-enforced EL0 RX / RW
//!   4 KiB pages (code, data/bss, stack) in `crate::mmu::Arm64AddressSpace`
//! - Executes decoded AArch64 EL0 instructions (`MOVZ`, `MOVK`, `NOP`, `SVC #0`) through
//!   `crate::el0_user::dispatch_svc_syscall` (`SYS_GETPID`, `SYS_UNAME`, `SYS_BRK`,
//!   `SYS_WRITE`, `SYS_EXIT`) with per-fetch MMU translation and permission checks
//! - Provides `arm64_unified_net_probe()` exercising `wmos_core::net_proto` Ethernet II,
//!   ARP, IPv4, ICMP Echo, and UDP pseudo-header checksum roundtrips and tamper rejection

use alloc::vec;
use alloc::vec::Vec;

use crate::el0_user::{
    dispatch_svc_syscall, parse_aarch64_elf, El0ProcessState, El0TrapFrame, SYS_BRK, SYS_EXIT,
    SYS_GETPID, SYS_UNAME, SYS_WRITE,
};
use crate::mmu::{
    Arm64AddressSpace, MapFlags, AP_EL0_RO, AP_EL0_RW, AP_MASK, PAGE_MASK, PAGE_SIZE, PXN, UXN,
};
use wmos_core::elf_header::{
    parse_elf64_with_policy, ElfArch, ElfImageSummary, ELF64_EHDR_SIZE, ELF64_PHDR_SIZE,
    ELFCLASS64, ELFDATA2LSB, ELF_MAGIC, EM_AARCH64, EM_X86_64, ET_EXEC, EV_CURRENT, PF_R, PF_W,
    PF_X, PT_LOAD,
};
use wmos_core::net_proto::{
    ArpPacket, EthHdr, IcmpEcho, Ipv4Hdr, NetProtoError, UdpHdr, ARP_OP_REPLY, ARP_OP_REQUEST,
    ARP_PACKET_LEN, ETH_HDR_LEN, ETH_TYPE_ARP, ETH_TYPE_IPV4, ICMP_ECHO_HDR_LEN,
    ICMP_TYPE_ECHO_REPLY, ICMP_TYPE_ECHO_REQUEST, IPV4_MIN_HDR_LEN, IP_PROTO_ICMP, IP_PROTO_UDP,
    UDP_HDR_LEN,
};
use wmos_core::tar_vfs::{build_ustar_archive, lookup_file, TarInput};

/// Virtual base address of the live EL0 RX code + rodata page (`4 KiB`).
pub const LIVE_USER_CODE_VA: u64 = 0x0040_0000;
/// Virtual base address of the live EL0 RW data/bss page (`4 KiB`).
pub const LIVE_USER_DATA_VA: u64 = 0x0040_1000;
/// Virtual base address of the live EL0 RW stack page (`4 KiB`).
pub const LIVE_USER_STACK_VA: u64 = 0x007F_F000;

/// Path of the `EM_AARCH64` init binary inside the unified USTAR initramfs archive.
pub const LIVE_INIT_BIN_PATH: &str = "bin/wmos-arm64-hello";
/// Expected stdout bytes emitted by the live EL0 binary via `SYS_WRITE`.
pub const LIVE_EXPECTED_STDOUT: &[u8] = b"HELLO_ARM64_EL0\n";

const LIVE_USER_CODE_PA: u64 = 0x4300_0000;
const LIVE_USER_STACK_PA: u64 = 0x4300_2000;
const LIVE_USER_MEM_LEN: usize = PAGE_SIZE * 2;
const LIVE_STACK_TOP_OFF: u64 = 0xFF0;

const LIVE_ELF_SIZE: usize = 768;
const LIVE_CODE_FILESZ: usize = 0x220;
const LIVE_ENTRY_OFF: usize = 0x100;
const LIVE_MSG_OFF: usize = 0x200;
const LIVE_DATA_FILE_OFF: usize = 0x240;
const LIVE_DATA_SEED: &[u8] = b"WMOS_EL0_DATA_OK";
const LIVE_BRK_OFF: u64 = 0x200;
const LIVE_BRK_GROW_OFF: u64 = 0x600;
const LIVE_UTS_FIELD_LEN: usize = 65;
const LIVE_RELEASE_PATH: &str = "etc/wmos-release";
const LIVE_RELEASE_DATA: &[u8] = b"WMOS_ARCH=aarch64\nEL0_RUNTIME=live\n";
const LIVE_PID: u32 = 101;
const LIVE_MAX_STEPS: usize = 64;

const AARCH64_SVC_0: u32 = 0xD400_0001;
const AARCH64_NOP: u32 = 0xD503_201F;
const AARCH64_MOVE_WIDE_MASK: u32 = 0xFF80_0000;
const AARCH64_MOVZ_OPCODE: u32 = 0xD280_0000;
const AARCH64_MOVK_OPCODE: u32 = 0xF280_0000;

/// Encodes AArch64 `MOVZ Xd, #imm16, LSL #(hw * 16)`.
#[inline]
const fn aarch64_movz(rd: u32, imm16: u16, hw: u32) -> u32 {
    AARCH64_MOVZ_OPCODE | ((hw & 0x3) << 21) | ((imm16 as u32) << 5) | (rd & 0x1F)
}

/// Encodes AArch64 `MOVK Xd, #imm16, LSL #(hw * 16)`.
#[inline]
const fn aarch64_movk(rd: u32, imm16: u16, hw: u32) -> u32 {
    AARCH64_MOVK_OPCODE | ((hw & 0x3) << 21) | ((imm16 as u32) << 5) | (rd & 0x1F)
}

#[inline]
fn put_u16_le(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn put_u32_le(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn put_u64_le(buf: &mut [u8], off: usize, val: u64) {
    buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
}

/// Summary captured from executing an EL0 `EM_AARCH64` image through `SVC #0` traps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arm64El0RunReport {
    pub entry: u64,
    pub pid: u32,
    pub segment_count: usize,
    pub steps: usize,
    pub syscall_count: usize,
    pub getpid_result: Option<u64>,
    pub uname_ok: bool,
    pub brk_initial: Option<u64>,
    pub brk_final: Option<u64>,
    pub write_bytes: u64,
    pub exit_code: i64,
    pub exited: bool,
    pub stdout_len: usize,
}

/// Live ARM64 EL0 execution runtime backed by `Arm64AddressSpace` and `El0ProcessState`.
pub struct Arm64El0Runtime {
    address_space: Arm64AddressSpace,
    elf_summary: ElfImageSummary,
    proc_state: El0ProcessState,
    frame: El0TrapFrame,
    user_mem: Vec<u8>,
}

impl Arm64El0Runtime {
    /// Extracts an `EM_AARCH64` ELF64 image from a POSIX USTAR archive, validates strict W^X
    /// policy via `wmos_core::elf_header::parse_elf64_with_policy` and
    /// `crate::el0_user::parse_aarch64_elf`, loads all `PT_LOAD` segments, and maps EL0 RX/RW
    /// pages (plus stack) into a 4-level `Arm64AddressSpace`.
    pub fn load_from_ustar(
        archive: &[u8],
        path: &str,
        pid: u32,
        brk_base: u64,
    ) -> Result<Self, &'static str> {
        let elf_bytes = lookup_file(archive, path)
            .map_err(|_| "failed to parse USTAR initramfs archive")?
            .ok_or("target ELF64 binary missing from USTAR archive")?;

        let elf_summary = parse_elf64_with_policy(elf_bytes, true)?;
        if elf_summary.arch != ElfArch::Aarch64 {
            return Err("ELF64 binary is not EM_AARCH64");
        }
        if elf_summary.has_wx_violation {
            return Err("ELF64 binary violates strict W^X policy");
        }
        if (elf_summary.entry & 0x3) != 0 {
            return Err("AArch64 ELF64 entry point is not 4-byte aligned");
        }
        if !elf_summary.entry_in_executable_segment() {
            return Err("ELF64 entry point is outside executable PT_LOAD segment");
        }

        // Cross-check with native kernel parser so both validators agree on W^X and bounds.
        let native_loaded = parse_aarch64_elf(elf_bytes)?;
        if native_loaded.entry != elf_summary.entry || !native_loaded.wx_clean {
            return Err("native AArch64 ELF64 validation mismatch");
        }

        let mut address_space =
            Arm64AddressSpace::new().ok_or("ARM64 MMU page table pool exhausted")?;
        let mut user_mem = vec![0u8; LIVE_USER_MEM_LEN];
        let mem_end_va = LIVE_USER_CODE_VA + LIVE_USER_MEM_LEN as u64;

        for seg in &elf_summary.load_segments {
            if seg.violates_wx() {
                return Err("PT_LOAD segment violates W^X");
            }
            if seg.vaddr < LIVE_USER_CODE_VA {
                return Err("PT_LOAD segment below runtime base VA");
            }
            let seg_end = seg
                .vaddr
                .checked_add(seg.memsz)
                .ok_or("PT_LOAD segment end VA overflow")?;
            if seg_end > mem_end_va {
                return Err("PT_LOAD segment exceeds runtime user window");
            }

            let file_start =
                usize::try_from(seg.offset).map_err(|_| "PT_LOAD offset exceeds usize")?;
            let file_len =
                usize::try_from(seg.filesz).map_err(|_| "PT_LOAD filesz exceeds usize")?;
            let mem_len = usize::try_from(seg.memsz).map_err(|_| "PT_LOAD memsz exceeds usize")?;
            let file_end = file_start
                .checked_add(file_len)
                .ok_or("PT_LOAD file range overflow")?;
            let src = elf_bytes
                .get(file_start..file_end)
                .ok_or("PT_LOAD file range out of bounds")?;

            let dst_start = usize::try_from(seg.vaddr - LIVE_USER_CODE_VA)
                .map_err(|_| "PT_LOAD dst offset exceeds usize")?;
            let dst_copy_end = dst_start
                .checked_add(file_len)
                .ok_or("PT_LOAD dst copy overflow")?;
            let dst_mem_end = dst_start
                .checked_add(mem_len)
                .ok_or("PT_LOAD dst mem overflow")?;

            user_mem[dst_start..dst_copy_end].copy_from_slice(src);
            if dst_mem_end > dst_copy_end {
                user_mem[dst_copy_end..dst_mem_end].fill(0);
            }

            let flags = if seg.is_executable() {
                MapFlags::user_rx()
            } else if seg.is_writable() {
                MapFlags::user_rw()
            } else {
                MapFlags {
                    user: true,
                    writable: false,
                    executable: false,
                    device: false,
                }
            };

            let (page_start, page_end) = seg
                .vaddr_page_range(PAGE_SIZE as u64)
                .ok_or("PT_LOAD page range overflow")?;
            let mut page_va = page_start;
            while page_va < page_end {
                let page_off = page_va - LIVE_USER_CODE_VA;
                let page_pa = LIVE_USER_CODE_PA
                    .checked_add(page_off)
                    .ok_or("physical page mapping overflow")?;
                address_space.map_page(page_va, page_pa, flags)?;
                page_va += PAGE_SIZE as u64;
            }
        }

        // Map dedicated EL0 RW stack page (AP_EL0_RW | PXN | UXN).
        address_space.map_page(LIVE_USER_STACK_VA, LIVE_USER_STACK_PA, MapFlags::user_rw())?;

        // Verify entry resides on an EL0 RX page.
        let (_, entry_desc) = address_space
            .translate(elf_summary.entry)
            .ok_or("ELF64 entry page is unmapped")?;
        if !is_el0_rx_desc(entry_desc) {
            return Err("ELF64 entry page is not strict EL0 RX");
        }

        let proc_state = El0ProcessState::new(pid, brk_base);
        let frame = El0TrapFrame::new_user(elf_summary.entry, LIVE_USER_STACK_VA + LIVE_STACK_TOP_OFF);

        Ok(Self {
            address_space,
            elf_summary,
            proc_state,
            frame,
            user_mem,
        })
    }

    /// Confirms strict W^X PTE permissions on the entry code page, RW data page, and RW stack page.
    pub fn verify_wx_mappings(&self, data_va: u64, stack_va: u64) -> bool {
        let code_ok = match self.address_space.translate(self.elf_summary.entry) {
            Some((pa, desc)) => {
                let expected_pa = LIVE_USER_CODE_PA + (self.elf_summary.entry - LIVE_USER_CODE_VA);
                pa == expected_pa && is_el0_rx_desc(desc)
            }
            None => false,
        };
        let data_ok = match self.address_space.translate(data_va) {
            Some((pa, desc)) => {
                let expected_pa = LIVE_USER_CODE_PA + (data_va - LIVE_USER_CODE_VA);
                pa == expected_pa && is_el0_rw_nx_desc(desc)
            }
            None => false,
        };
        let stack_ok = match self.address_space.translate(stack_va + LIVE_STACK_TOP_OFF) {
            Some((pa, desc)) => pa == LIVE_USER_STACK_PA + LIVE_STACK_TOP_OFF && is_el0_rw_nx_desc(desc),
            None => false,
        };
        code_ok && data_ok && stack_ok && self.address_space.root_phys() != 0
    }

    /// Executes decoded AArch64 EL0 instructions from `frame.elr_el1` until `SYS_EXIT`
    /// or `max_steps`, verifying EL0 RX translation on every instruction fetch.
    pub fn execute(&mut self, max_steps: usize) -> Result<Arm64El0RunReport, &'static str> {
        let mut steps = 0usize;
        let mut syscall_count = 0usize;
        let mut getpid_result = None;
        let mut uname_ok = false;
        let mut brk_initial = None;
        let mut brk_final = None;
        let mut write_bytes = 0u64;

        while !self.proc_state.exited && steps < max_steps {
            let pc = self.frame.elr_el1;
            if (pc & 0x3) != 0 {
                return Err("PC alignment fault at EL0");
            }
            let (_, desc) = self
                .address_space
                .translate(pc)
                .ok_or("EL0 instruction abort: unmapped PC")?;
            if !is_el0_rx_desc(desc) {
                return Err("EL0 instruction abort: page is not RX");
            }

            let off_u64 = pc
                .checked_sub(LIVE_USER_CODE_VA)
                .ok_or("EL0 PC below code window")?;
            let off = usize::try_from(off_u64).map_err(|_| "EL0 PC offset overflow")?;
            let end = off.checked_add(4).ok_or("EL0 instruction fetch overflow")?;
            let raw = self
                .user_mem
                .get(off..end)
                .ok_or("EL0 instruction fetch out of bounds")?;
            let insn = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);

            self.frame.elr_el1 = pc.checked_add(4).ok_or("EL0 PC overflow")?;
            steps += 1;

            if insn == AARCH64_SVC_0 {
                let nr = self.frame.x[8];
                let keep_running = dispatch_svc_syscall(
                    &mut self.proc_state,
                    &mut self.frame,
                    &mut self.user_mem,
                    LIVE_USER_CODE_VA,
                );
                let ret = self.frame.x[0];
                syscall_count += 1;
                match nr {
                    SYS_GETPID => {
                        getpid_result = Some(ret);
                    }
                    SYS_UNAME => {
                        uname_ok = ret == 0;
                    }
                    SYS_BRK => {
                        if brk_initial.is_none() {
                            brk_initial = Some(ret);
                        }
                        brk_final = Some(ret);
                    }
                    SYS_WRITE => {
                        if (ret as i64) >= 0 {
                            write_bytes = write_bytes.saturating_add(ret);
                        }
                    }
                    _ => {}
                }
                if !keep_running {
                    break;
                }
            } else if (insn & AARCH64_MOVE_WIDE_MASK) == AARCH64_MOVZ_OPCODE {
                let rd = (insn & 0x1F) as usize;
                let imm16 = ((insn >> 5) & 0xFFFF) as u64;
                let hw = (insn >> 21) & 0x3;
                let shift = hw * 16;
                if rd < 31 {
                    self.frame.x[rd] = imm16 << shift;
                }
            } else if (insn & AARCH64_MOVE_WIDE_MASK) == AARCH64_MOVK_OPCODE {
                let rd = (insn & 0x1F) as usize;
                let imm16 = ((insn >> 5) & 0xFFFF) as u64;
                let hw = (insn >> 21) & 0x3;
                let shift = hw * 16;
                if rd < 31 {
                    let keep_mask = !(0xFFFFu64 << shift);
                    self.frame.x[rd] = (self.frame.x[rd] & keep_mask) | (imm16 << shift);
                }
            } else if insn == AARCH64_NOP {
                continue;
            } else {
                return Err("unsupported AArch64 EL0 instruction");
            }
        }

        Ok(Arm64El0RunReport {
            entry: self.elf_summary.entry,
            pid: self.proc_state.pid,
            segment_count: self.elf_summary.load_segments.len(),
            steps,
            syscall_count,
            getpid_result,
            uname_ok,
            brk_initial,
            brk_final,
            write_bytes,
            exit_code: self.proc_state.exit_code,
            exited: self.proc_state.exited,
            stdout_len: self.proc_state.stdout_len,
        })
    }

    /// Returns captured stdout bytes emitted by `SYS_WRITE`.
    pub fn stdout_bytes(&self) -> &[u8] {
        self.proc_state.stdout_bytes()
    }

    /// Reads `len` bytes from guest user memory at `va` inside the mapped window.
    pub fn read_user_bytes(&self, va: u64, len: usize) -> Option<&[u8]> {
        let off_u64 = va.checked_sub(LIVE_USER_CODE_VA)?;
        let off = usize::try_from(off_u64).ok()?;
        let end = off.checked_add(len)?;
        self.user_mem.get(off..end)
    }

    /// Returns a reference to the process state managed across `SVC #0` traps.
    pub fn process_state(&self) -> &El0ProcessState {
        &self.proc_state
    }

    /// Returns the validated `wmos_core` ELF64 summary.
    pub fn elf_summary(&self) -> &ElfImageSummary {
        &self.elf_summary
    }

    /// Returns the backing 4-level VMSAv8-64 address space.
    pub fn address_space(&self) -> &Arm64AddressSpace {
        &self.address_space
    }
}

#[inline]
const fn is_el0_rx_desc(desc: u64) -> bool {
    (desc & AP_MASK) == AP_EL0_RO && (desc & PXN) != 0 && (desc & UXN) == 0
}

#[inline]
const fn is_el0_rw_nx_desc(desc: u64) -> bool {
    (desc & AP_MASK) == AP_EL0_RW && (desc & PXN) != 0 && (desc & UXN) != 0
}

/// Builds a 768-byte, strict W^X `EM_AARCH64` ELF64 executable with two page-separated
/// `PT_LOAD` segments (`PF_R | PF_X` at `0x0040_0000` and `PF_R | PF_W` at `0x0040_1000`).
///
/// Embedded AArch64 machine code exercises `SYS_GETPID`, `SYS_UNAME`, `SYS_BRK` (query + grow),
/// `SYS_WRITE` (`"HELLO_ARM64_EL0\n"`), and `SYS_EXIT(0)`.
pub fn build_live_aarch64_elf() -> [u8; LIVE_ELF_SIZE] {
    let mut img = [0u8; LIVE_ELF_SIZE];
    let entry_va = LIVE_USER_CODE_VA + LIVE_ENTRY_OFF as u64;
    let msg_va = LIVE_USER_CODE_VA + LIVE_MSG_OFF as u64;
    let brk_grow_va = LIVE_USER_DATA_VA + LIVE_BRK_GROW_OFF;

    // ELF64 Header (64 bytes).
    img[0..4].copy_from_slice(&ELF_MAGIC);
    img[4] = ELFCLASS64;
    img[5] = ELFDATA2LSB;
    img[6] = EV_CURRENT;
    put_u16_le(&mut img, 16, ET_EXEC);
    put_u16_le(&mut img, 18, EM_AARCH64);
    put_u32_le(&mut img, 20, EV_CURRENT as u32);
    put_u64_le(&mut img, 24, entry_va);
    put_u64_le(&mut img, 32, ELF64_EHDR_SIZE as u64);
    put_u16_le(&mut img, 52, ELF64_EHDR_SIZE as u16);
    put_u16_le(&mut img, 54, ELF64_PHDR_SIZE as u16);
    put_u16_le(&mut img, 56, 2);

    // Program Header 0: PT_LOAD RX (code + rodata page).
    let ph0 = ELF64_EHDR_SIZE;
    put_u32_le(&mut img, ph0, PT_LOAD);
    put_u32_le(&mut img, ph0 + 4, PF_R | PF_X);
    put_u64_le(&mut img, ph0 + 8, 0);
    put_u64_le(&mut img, ph0 + 16, LIVE_USER_CODE_VA);
    put_u64_le(&mut img, ph0 + 24, LIVE_USER_CODE_VA);
    put_u64_le(&mut img, ph0 + 32, LIVE_CODE_FILESZ as u64);
    put_u64_le(&mut img, ph0 + 40, LIVE_CODE_FILESZ as u64);
    put_u64_le(&mut img, ph0 + 48, PAGE_SIZE as u64);

    // Program Header 1: PT_LOAD RW (seeded .data + zero-filled .bss page).
    let ph1 = ELF64_EHDR_SIZE + ELF64_PHDR_SIZE;
    put_u32_le(&mut img, ph1, PT_LOAD);
    put_u32_le(&mut img, ph1 + 4, PF_R | PF_W);
    put_u64_le(&mut img, ph1 + 8, LIVE_DATA_FILE_OFF as u64);
    put_u64_le(&mut img, ph1 + 16, LIVE_USER_DATA_VA);
    put_u64_le(&mut img, ph1 + 24, LIVE_USER_DATA_VA);
    put_u64_le(&mut img, ph1 + 32, LIVE_DATA_SEED.len() as u64);
    put_u64_le(&mut img, ph1 + 40, PAGE_SIZE as u64);
    put_u64_le(&mut img, ph1 + 48, PAGE_SIZE as u64);

    // Real AArch64 EL0 instruction stream (22 instructions = 88 bytes):
    let code: [u32; 22] = [
        // 1. SYS_GETPID()
        aarch64_movz(8, SYS_GETPID as u16, 0),
        AARCH64_SVC_0,
        // 2. SYS_UNAME(LIVE_USER_DATA_VA)
        aarch64_movz(0, (LIVE_USER_DATA_VA >> 16) as u16, 1),
        aarch64_movk(0, (LIVE_USER_DATA_VA & 0xFFFF) as u16, 0),
        aarch64_movz(8, SYS_UNAME as u16, 0),
        AARCH64_SVC_0,
        // 3. SYS_BRK(0) query
        aarch64_movz(0, 0, 0),
        aarch64_movz(8, SYS_BRK as u16, 0),
        AARCH64_SVC_0,
        // 4. SYS_BRK(LIVE_USER_DATA_VA + LIVE_BRK_GROW_OFF) expand
        aarch64_movz(0, (brk_grow_va >> 16) as u16, 1),
        aarch64_movk(0, (brk_grow_va & 0xFFFF) as u16, 0),
        aarch64_movz(8, SYS_BRK as u16, 0),
        AARCH64_SVC_0,
        // 5. SYS_WRITE(1, msg_va, LIVE_EXPECTED_STDOUT.len())
        aarch64_movz(0, 1, 0),
        aarch64_movz(1, (msg_va >> 16) as u16, 1),
        aarch64_movk(1, (msg_va & 0xFFFF) as u16, 0),
        aarch64_movz(2, LIVE_EXPECTED_STDOUT.len() as u16, 0),
        aarch64_movz(8, SYS_WRITE as u16, 0),
        AARCH64_SVC_0,
        // 6. SYS_EXIT(0)
        aarch64_movz(0, 0, 0),
        aarch64_movz(8, SYS_EXIT as u16, 0),
        AARCH64_SVC_0,
    ];
    for (idx, insn) in code.iter().enumerate() {
        put_u32_le(&mut img, LIVE_ENTRY_OFF + idx * 4, *insn);
    }

    // Read-only payload string in RX segment.
    img[LIVE_MSG_OFF..LIVE_MSG_OFF + LIVE_EXPECTED_STDOUT.len()]
        .copy_from_slice(LIVE_EXPECTED_STDOUT);
    // Initialized .data marker in RW segment (remainder up to 4096 zero-filled at load).
    img[LIVE_DATA_FILE_OFF..LIVE_DATA_FILE_OFF + LIVE_DATA_SEED.len()]
        .copy_from_slice(LIVE_DATA_SEED);

    img
}

/// Packages `elf` into a POSIX.1-1988 USTAR initramfs archive shared with `x86_64`.
pub fn build_live_initramfs_ustar(elf: &[u8]) -> Result<Vec<u8>, &'static str> {
    build_ustar_archive(&[
        TarInput::directory("bin"),
        TarInput::directory("etc"),
        TarInput::file(LIVE_RELEASE_PATH, LIVE_RELEASE_DATA),
        TarInput::executable(LIVE_INIT_BIN_PATH, elf),
    ])
    .map_err(|_| "failed to construct USTAR initramfs archive")
}

/// Exercises `wmos_core::net_proto` on ARM64: Ethernet II + ARP request/reply,
/// IPv4 + ICMP Echo request/reply, and UDP IPv4 pseudo-header checksum roundtrips
/// with negative tamper rejection checks.
pub fn arm64_unified_net_probe() -> bool {
    let guest_mac = [0x52, 0x54, 0x00, 0x41, 0x52, 0x64];
    let gw_mac = [0x52, 0x55, 0x0A, 0x00, 0x02, 0x02];
    let guest_ip = [10, 0, 2, 15];
    let gw_ip = [10, 0, 2, 2];
    let dns_ip = [10, 0, 2, 3];

    // 1. Ethernet II + ARP request and reply roundtrip.
    let arp_req = ArpPacket::request(guest_mac, guest_ip, gw_ip);
    let eth_arp = EthHdr::new([0xFF; 6], guest_mac, ETH_TYPE_ARP);
    let mut arp_frame = [0u8; ETH_HDR_LEN + ARP_PACKET_LEN];
    if eth_arp.encode(&mut arp_frame).is_err()
        || arp_req.encode(&mut arp_frame[ETH_HDR_LEN..]).is_err()
    {
        return false;
    }
    match EthHdr::parse(&arp_frame) {
        Ok((eth, body)) if eth == eth_arp && eth.ethertype == ETH_TYPE_ARP => {
            match ArpPacket::parse(body) {
                Ok(pkt) if pkt == arp_req && pkt.oper == ARP_OP_REQUEST => {}
                _ => return false,
            }
        }
        _ => return false,
    }
    let arp_rep = ArpPacket::reply(gw_mac, gw_ip, guest_mac, guest_ip);
    match ArpPacket::parse(&arp_rep.to_bytes()) {
        Ok(pkt) if pkt == arp_rep && pkt.oper == ARP_OP_REPLY && pkt.sha == gw_mac => {}
        _ => return false,
    }

    // 2. Ethernet II + IPv4 + ICMP Echo request/reply roundtrip (odd payload length).
    let icmp_payload = b"arm64-el0-ok!";
    let icmp_req = IcmpEcho::request(0xA640, 7);
    let mut icmp_req_buf = [0u8; ICMP_ECHO_HDR_LEN + 13];
    let icmp_len = match icmp_req.encode(icmp_payload, &mut icmp_req_buf) {
        Ok(n) => n,
        Err(_) => return false,
    };
    let ip_icmp = match Ipv4Hdr::new(guest_ip, gw_ip, IP_PROTO_ICMP, icmp_len as u16, 100, 64) {
        Ok(h) => h,
        Err(_) => return false,
    };
    let eth_ip = EthHdr::new(gw_mac, guest_mac, ETH_TYPE_IPV4);
    let mut icmp_frame = [0u8; ETH_HDR_LEN + IPV4_MIN_HDR_LEN + ICMP_ECHO_HDR_LEN + 13];
    if eth_ip.encode(&mut icmp_frame).is_err()
        || ip_icmp.encode(&mut icmp_frame[ETH_HDR_LEN..]).is_err()
    {
        return false;
    }
    icmp_frame[ETH_HDR_LEN + IPV4_MIN_HDR_LEN..].copy_from_slice(&icmp_req_buf[..icmp_len]);

    match EthHdr::parse(&icmp_frame) {
        Ok((eth, ip_slice)) if eth == eth_ip => match Ipv4Hdr::parse(ip_slice) {
            Ok((ip_hdr, l4)) if ip_hdr == ip_icmp && ip_hdr.protocol == IP_PROTO_ICMP => {
                match IcmpEcho::parse(l4) {
                    Ok((hdr, data))
                        if hdr.icmp_type == ICMP_TYPE_ECHO_REQUEST
                            && hdr.identifier == 0xA640
                            && hdr.sequence == 7
                            && data == icmp_payload => {}
                    _ => return false,
                }
            }
            _ => return false,
        },
        _ => return false,
    }

    let icmp_rep = IcmpEcho::reply(0xA640, 7);
    let mut icmp_rep_buf = [0u8; ICMP_ECHO_HDR_LEN + 13];
    let rep_len = match icmp_rep.encode(icmp_payload, &mut icmp_rep_buf) {
        Ok(n) => n,
        Err(_) => return false,
    };
    match IcmpEcho::parse(&icmp_rep_buf[..rep_len]) {
        Ok((hdr, data)) if hdr.icmp_type == ICMP_TYPE_ECHO_REPLY && data == icmp_payload => {}
        _ => return false,
    }

    // Tamper checks for IPv4 TTL and ICMP Echo payload checksums.
    icmp_frame[ETH_HDR_LEN + 8] ^= 0x01;
    if Ipv4Hdr::parse(&icmp_frame[ETH_HDR_LEN..]) != Err(NetProtoError::InvalidChecksum) {
        return false;
    }
    icmp_rep_buf[rep_len - 1] ^= 0x01;
    if IcmpEcho::parse(&icmp_rep_buf[..rep_len]) != Err(NetProtoError::InvalidChecksum) {
        return false;
    }

    // 3. Ethernet II + IPv4 + UDP checksum roundtrip (odd payload length) + tamper rejection.
    let udp_payload = b"wmos-arm64-udp!";
    let udp = match UdpHdr::new(53000, 53, udp_payload.len() as u16) {
        Ok(u) => u,
        Err(_) => return false,
    };
    let mut udp_buf = [0u8; UDP_HDR_LEN + 15];
    let udp_len = match udp.encode_ipv4(guest_ip, dns_ip, udp_payload, &mut udp_buf) {
        Ok(n) => n,
        Err(_) => return false,
    };
    let ip_udp = match Ipv4Hdr::new(guest_ip, dns_ip, IP_PROTO_UDP, udp_len as u16, 101, 64) {
        Ok(h) => h,
        Err(_) => return false,
    };
    let mut udp_frame = [0u8; ETH_HDR_LEN + IPV4_MIN_HDR_LEN + UDP_HDR_LEN + 15];
    if eth_ip.encode(&mut udp_frame).is_err()
        || ip_udp.encode(&mut udp_frame[ETH_HDR_LEN..]).is_err()
    {
        return false;
    }
    udp_frame[ETH_HDR_LEN + IPV4_MIN_HDR_LEN..].copy_from_slice(&udp_buf[..udp_len]);

    match EthHdr::parse(&udp_frame) {
        Ok((eth, ip_slice)) if eth == eth_ip => match Ipv4Hdr::parse(ip_slice) {
            Ok((ip_hdr, l4)) if ip_hdr == ip_udp && ip_hdr.protocol == IP_PROTO_UDP => {
                match UdpHdr::parse_and_verify_ipv4(ip_hdr.src_ip, ip_hdr.dst_ip, l4) {
                    Ok((hdr, body))
                        if hdr.src_port == 53000 && hdr.dst_port == 53 && body == udp_payload => {}
                    _ => return false,
                }
            }
            _ => return false,
        },
        _ => return false,
    }

    // Wrong pseudo-header src_ip and corrupted payload must both fail checksum verification.
    if UdpHdr::parse_and_verify_ipv4(gw_ip, dns_ip, &udp_buf[..udp_len])
        != Err(NetProtoError::InvalidChecksum)
    {
        return false;
    }
    udp_buf[udp_len - 1] ^= 0x80;
    if UdpHdr::parse_and_verify_ipv4(guest_ip, dns_ip, &udp_buf[..udp_len])
        != Err(NetProtoError::InvalidChecksum)
    {
        return false;
    }

    true
}

/// End-to-end live self-test proving the unified cross-arch pipeline on ARM64:
/// USTAR extraction -> `wmos-core` ELF64 W^X verification -> 4-level MMU EL0 RX/RW mapping ->
/// decoded AArch64 EL0 `SVC #0` execution (`exit=0`, captured stdout) ->
/// `wmos-core` network frame & checksum verification.
pub fn el0_live_selftest() -> bool {
    let elf = build_live_aarch64_elf();
    let archive = match build_live_initramfs_ustar(&elf) {
        Ok(a) => a,
        Err(_) => return false,
    };

    // Confirm metadata file coexists inside the same USTAR bundle.
    match lookup_file(&archive, "/etc/wmos-release") {
        Ok(Some(data)) if data == LIVE_RELEASE_DATA => {}
        _ => return false,
    }

    // Negative check 1: tampered USTAR header checksum must be rejected.
    let mut bad_tar = archive.clone();
    bad_tar[0] ^= 0x01;
    if Arm64El0Runtime::load_from_ustar(
        &bad_tar,
        LIVE_INIT_BIN_PATH,
        LIVE_PID,
        LIVE_USER_DATA_VA + LIVE_BRK_OFF,
    )
    .is_ok()
    {
        return false;
    }

    // Negative check 2: ELF64 W^X violation (PF_W | PF_X) must be rejected.
    let mut bad_wx_elf = elf;
    put_u32_le(&mut bad_wx_elf, ELF64_EHDR_SIZE + 4, PF_R | PF_W | PF_X);
    let bad_wx_tar = match build_live_initramfs_ustar(&bad_wx_elf) {
        Ok(a) => a,
        Err(_) => return false,
    };
    if Arm64El0Runtime::load_from_ustar(
        &bad_wx_tar,
        LIVE_INIT_BIN_PATH,
        LIVE_PID,
        LIVE_USER_DATA_VA + LIVE_BRK_OFF,
    )
    .is_ok()
    {
        return false;
    }

    // Negative check 3: non-AArch64 ELF64 (EM_X86_64) must be rejected.
    let mut wrong_arch_elf = elf;
    put_u16_le(&mut wrong_arch_elf, 18, EM_X86_64);
    let wrong_arch_tar = match build_live_initramfs_ustar(&wrong_arch_elf) {
        Ok(a) => a,
        Err(_) => return false,
    };
    if Arm64El0Runtime::load_from_ustar(
        &wrong_arch_tar,
        LIVE_INIT_BIN_PATH,
        LIVE_PID,
        LIVE_USER_DATA_VA + LIVE_BRK_OFF,
    )
    .is_ok()
    {
        return false;
    }

    // Positive path: load EM_AARCH64 ELF64 from USTAR, enforce W^X, execute SVC #0 stream.
    let brk_base = LIVE_USER_DATA_VA + LIVE_BRK_OFF;
    let brk_grown = LIVE_USER_DATA_VA + LIVE_BRK_GROW_OFF;
    let mut rt = match Arm64El0Runtime::load_from_ustar(
        &archive,
        "/bin/wmos-arm64-hello",
        LIVE_PID,
        brk_base,
    ) {
        Ok(r) => r,
        Err(_) => return false,
    };

    if rt.elf_summary().arch != ElfArch::Aarch64
        || rt.elf_summary().load_segments.len() != 2
        || rt.elf_summary().has_wx_violation
        || !rt.verify_wx_mappings(LIVE_USER_DATA_VA, LIVE_USER_STACK_VA)
        || rt.address_space().root_phys() & PAGE_MASK != 0
    {
        return false;
    }

    // Confirm initialized .data loaded and .bss tail zero-filled prior to SYS_UNAME.
    if rt.read_user_bytes(LIVE_USER_DATA_VA, LIVE_DATA_SEED.len()) != Some(LIVE_DATA_SEED) {
        return false;
    }
    if rt.read_user_bytes(LIVE_USER_DATA_VA + LIVE_DATA_SEED.len() as u64, 16)
        != Some(&[0u8; 16])
    {
        return false;
    }

    let report = match rt.execute(LIVE_MAX_STEPS) {
        Ok(r) => r,
        Err(_) => return false,
    };

    let uname_sysname = rt.read_user_bytes(LIVE_USER_DATA_VA, 5);
    let uname_machine = rt.read_user_bytes(LIVE_USER_DATA_VA + (LIVE_UTS_FIELD_LEN * 4) as u64, 8);

    let el0_ok = report.entry == LIVE_USER_CODE_VA + LIVE_ENTRY_OFF as u64
        && report.pid == LIVE_PID
        && report.segment_count == 2
        && report.steps == 22
        && report.syscall_count == 6
        && report.getpid_result == Some(LIVE_PID as u64)
        && report.uname_ok
        && uname_sysname == Some(b"WMOS\0")
        && uname_machine == Some(b"aarch64\0")
        && report.brk_initial == Some(brk_base)
        && report.brk_final == Some(brk_grown)
        && rt.process_state().brk_curr == brk_grown
        && report.write_bytes == LIVE_EXPECTED_STDOUT.len() as u64
        && report.stdout_len == LIVE_EXPECTED_STDOUT.len()
        && rt.stdout_bytes() == LIVE_EXPECTED_STDOUT
        && report.exited
        && report.exit_code == 0;

    el0_ok && arm64_unified_net_probe()
}
