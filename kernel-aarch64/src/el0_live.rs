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

// ============================================================================
// WMOS v92.0.0 ARM64 EL0 POSIX Threads, statx & AF_INET Loopback Socket/Epoll SVC
// ============================================================================

/// Linux AArch64 `epoll_create1(flags)` syscall number.
pub const SYS_EPOLL_CREATE1: u64 = 20;
/// Linux AArch64 `epoll_ctl(epfd, op, fd, event)` syscall number.
pub const SYS_EPOLL_CTL: u64 = 21;
/// Linux AArch64 `epoll_pwait(epfd, events, maxevents, timeout, sigmask, sigsetsize)` syscall number.
pub const SYS_EPOLL_PWAIT: u64 = 22;
/// Linux AArch64 `futex(uaddr, op, val, ...)` syscall number.
pub const SYS_FUTEX: u64 = 98;
/// Linux AArch64 `socket(domain, type, protocol)` syscall number.
pub const SYS_SOCKET: u64 = 198;
/// Linux AArch64 `bind(sockfd, addr, addrlen)` syscall number.
pub const SYS_BIND: u64 = 200;
/// Linux AArch64 `listen(sockfd, backlog)` syscall number.
pub const SYS_LISTEN: u64 = 201;
/// Linux AArch64 `accept(sockfd, addr, addrlen)` syscall number.
pub const SYS_ACCEPT: u64 = 202;
/// Linux AArch64 `connect(sockfd, addr, addrlen)` syscall number.
pub const SYS_CONNECT: u64 = 203;
/// Linux AArch64 `sendto(sockfd, buf, len, flags, dest_addr, addrlen)` syscall number.
pub const SYS_SENDTO: u64 = 206;
/// Linux AArch64 `recvfrom(sockfd, buf, len, flags, src_addr, addrlen)` syscall number.
pub const SYS_RECVFROM: u64 = 207;
/// Linux AArch64 `clone(flags, stack, ptid, tls, ctid)` syscall number.
pub const SYS_CLONE: u64 = 220;
/// Linux AArch64 `statx(dirfd, pathname, flags, mask, statxbuf)` syscall number.
pub const SYS_STATX: u64 = 291;

const EAGAIN: i64 = 11;
const EBADF: i64 = 9;
const EFAULT: i64 = 14;
const EINVAL: i64 = 22;
const ENOENT: i64 = 2;
const ENOTCONN: i64 = 107;
const EADDRINUSE: i64 = 98;
const EAFNOSUPPORT: i64 = 97;
const EOPNOTSUPP: i64 = 95;
const EEXIST: i64 = 17;

const AF_INET: u32 = 2;
const SOCK_STREAM: u32 = 1;
const SOCK_DGRAM: u32 = 2;
const SOCK_TYPE_MASK: u32 = 0x0F;
const SOCKADDR_IN_LEN: usize = 16;

const FUTEX_WAIT: u32 = 0;
const FUTEX_WAKE: u32 = 1;
const FUTEX_PRIVATE_FLAG: u32 = 128;

const CLONE_VM: u64 = 0x0000_0100;
const CLONE_THREAD: u64 = 0x0001_0000;

const EPOLL_CTL_ADD: u32 = 1;
const EPOLL_CTL_DEL: u32 = 2;
const EPOLL_CTL_MOD: u32 = 3;
const EPOLLIN: u32 = 0x0001;
const EPOLLOUT: u32 = 0x0004;
const EPOLL_EVENT_SIZE: usize = 12;

const STATX_SIZE: usize = 256;
const STATX_BASIC_STATS: u32 = 0x0000_07FF;
const S_IFREG: u16 = 0o100000;

const MAX_LOOPBACK_BUF: usize = 4096;

#[inline]
fn user_read(mem: &[u8], base: u64, va: u64, len: usize) -> Option<&[u8]> {
    let off = usize::try_from(va.checked_sub(base)?).ok()?;
    mem.get(off..off.checked_add(len)?)
}

#[inline]
fn user_write(mem: &mut [u8], base: u64, va: u64, len: usize) -> Option<&mut [u8]> {
    let off = usize::try_from(va.checked_sub(base)?).ok()?;
    mem.get_mut(off..off.checked_add(len)?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct El0ThreadSlot {
    tid: u32,
    stack_ptr: u64,
    tls_ptr: u64,
    flags: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FutexWaiter {
    uaddr: u64,
    tid: u32,
}

#[derive(Clone, Debug)]
struct LoopbackSocket {
    fd: i32,
    sock_type: u32,
    bound_addr: Option<([u8; 4], u16)>,
    listening: bool,
    backlog: usize,
    peer_fd: Option<i32>,
    pending_accept: Vec<i32>,
    rx_buf: Vec<u8>,
    rx_last_src: Option<([u8; 4], u16)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EpollWatch {
    fd: i32,
    events: u32,
    data: u64,
}

#[derive(Clone, Debug)]
struct EpollInstance {
    epfd: i32,
    watches: Vec<EpollWatch>,
}

/// Pure-`#![no_std]` loopback POSIX thread, futex, `statx`, `AF_INET` socket, and epoll state.
pub struct El0PosixNetState {
    next_fd: i32,
    next_tid: u32,
    next_ephemeral_port: u16,
    threads: Vec<El0ThreadSlot>,
    futex_waiters: Vec<FutexWaiter>,
    sockets: Vec<LoopbackSocket>,
    epolls: Vec<EpollInstance>,
    vfs_entries: Vec<(&'static str, u64, u64, u16)>,
}

impl Default for El0PosixNetState {
    fn default() -> Self {
        Self::new()
    }
}

impl El0PosixNetState {
    pub fn new() -> Self {
        let mut vfs_entries = Vec::new();
        vfs_entries.push(("/etc/os-release", 101, 256, S_IFREG | 0o644));
        vfs_entries.push(("/bin/wmos-arm64-hello", 102, LIVE_ELF_SIZE as u64, S_IFREG | 0o755));
        vfs_entries.push(("/home/wmos/README.txt", 103, 512, S_IFREG | 0o644));
        Self {
            next_fd: 3,
            next_tid: 200,
            next_ephemeral_port: 49152,
            threads: Vec::new(),
            futex_waiters: Vec::new(),
            sockets: Vec::new(),
            epolls: Vec::new(),
            vfs_entries,
        }
    }

    pub fn thread_count(&self) -> usize {
        self.threads.len()
    }

    pub fn futex_waiter_count(&self) -> usize {
        self.futex_waiters.len()
    }

    fn alloc_fd(&mut self) -> i32 {
        let fd = self.next_fd;
        self.next_fd = self.next_fd.saturating_add(1);
        fd
    }

    fn alloc_ephemeral_port(&mut self) -> u16 {
        let p = self.next_ephemeral_port;
        self.next_ephemeral_port = if p >= 65000 { 49152 } else { p + 1 };
        p
    }

    fn socket_readiness(&self, fd: i32) -> u32 {
        let Some(sock) = self.sockets.iter().find(|s| s.fd == fd) else {
            return 0;
        };
        let mut revents = 0u32;
        if sock.listening {
            if !sock.pending_accept.is_empty() {
                revents |= EPOLLIN;
            }
        } else {
            if !sock.rx_buf.is_empty() {
                revents |= EPOLLIN;
            }
            if sock.peer_fd.is_some() || sock.sock_type == SOCK_DGRAM {
                revents |= EPOLLOUT;
            }
        }
        revents
    }
}

fn parse_sockaddr_in(buf: &[u8]) -> Result<([u8; 4], u16), i64> {
    if buf.len() < SOCKADDR_IN_LEN {
        return Err(-EINVAL);
    }
    let family = u16::from_le_bytes([buf[0], buf[1]]) as u32;
    if family != AF_INET {
        return Err(-EAFNOSUPPORT);
    }
    let port = u16::from_be_bytes([buf[2], buf[3]]);
    let ip = [buf[4], buf[5], buf[6], buf[7]];
    Ok((ip, port))
}

fn write_sockaddr_in(dst: &mut [u8], ip: [u8; 4], port: u16) {
    if dst.len() < SOCKADDR_IN_LEN {
        return;
    }
    dst[..SOCKADDR_IN_LEN].fill(0);
    dst[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    dst[2..4].copy_from_slice(&port.to_be_bytes());
    dst[4..8].copy_from_slice(&ip);
}

fn is_loopback_or_any(ip: [u8; 4]) -> bool {
    ip == [127, 0, 0, 1] || ip == [0, 0, 0, 0]
}

fn read_cstr(mem: &[u8], base: u64, va: u64, max_len: usize) -> Option<&str> {
    let off = usize::try_from(va.checked_sub(base)?).ok()?;
    let limit = mem.len().saturating_sub(off).min(max_len);
    let slice = mem.get(off..off + limit)?;
    let nul = slice.iter().position(|&b| b == 0)?;
    core::str::from_utf8(&slice[..nul]).ok()
}

/// Dispatches WMOS v92.0.0 AArch64 Linux SVC `#0` syscalls (`clone`, `futex`, `statx`,
/// `socket`, `bind`, `listen`, `accept`, `connect`, `sendto`, `recvfrom`, `epoll_*`),
/// delegating all core syscalls (`write`, `exit`, `brk`, `uname`, `getpid`, etc.) to
/// `crate::el0_user::dispatch_svc_syscall`.
pub fn dispatch_el0_posix_net_svc(
    state: &mut El0PosixNetState,
    proc: &mut El0ProcessState,
    frame: &mut El0TrapFrame,
    mem: &mut [u8],
    mem_base_va: u64,
) -> bool {
    match frame.x[8] {
        SYS_CLONE => {
            let flags = frame.x[0];
            let child_stack = frame.x[1];
            let ptid_va = frame.x[2];
            let tls_va = frame.x[3];
            let ctid_va = frame.x[4];

            if child_stack != 0 && (child_stack & 0xF) != 0 {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            if (flags & CLONE_THREAD) != 0 && (flags & CLONE_VM) == 0 {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            let tid = state.next_tid;
            state.next_tid = state.next_tid.saturating_add(1);
            state.threads.push(El0ThreadSlot {
                tid,
                stack_ptr: child_stack,
                tls_ptr: tls_va,
                flags,
            });
            if ptid_va != 0 {
                if let Some(dst) = user_write(mem, mem_base_va, ptid_va, 4) {
                    dst.copy_from_slice(&tid.to_le_bytes());
                } else {
                    frame.x[0] = (-EFAULT) as u64;
                    return true;
                }
            }
            if ctid_va != 0 {
                if let Some(dst) = user_write(mem, mem_base_va, ctid_va, 4) {
                    dst.copy_from_slice(&tid.to_le_bytes());
                } else {
                    frame.x[0] = (-EFAULT) as u64;
                    return true;
                }
            }
            frame.x[0] = tid as u64;
            true
        }
        SYS_FUTEX => {
            let uaddr = frame.x[0];
            let raw_op = (frame.x[1] as u32) & !FUTEX_PRIVATE_FLAG;
            let val = frame.x[2] as u32;
            if (uaddr & 0x3) != 0 {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            match raw_op {
                FUTEX_WAIT => {
                    let Some(word) = user_read(mem, mem_base_va, uaddr, 4) else {
                        frame.x[0] = (-EFAULT) as u64;
                        return true;
                    };
                    let cur = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
                    if cur != val {
                        frame.x[0] = (-EAGAIN) as u64;
                        return true;
                    }
                    state.futex_waiters.push(FutexWaiter {
                        uaddr,
                        tid: proc.pid,
                    });
                    frame.x[0] = 0;
                    true
                }
                FUTEX_WAKE => {
                    let max_wake = val as usize;
                    let mut woken = 0usize;
                    let mut i = 0usize;
                    while i < state.futex_waiters.len() && woken < max_wake {
                        if state.futex_waiters[i].uaddr == uaddr {
                            state.futex_waiters.remove(i);
                            woken += 1;
                        } else {
                            i += 1;
                        }
                    }
                    frame.x[0] = woken as u64;
                    true
                }
                _ => {
                    frame.x[0] = (-EINVAL) as u64;
                    true
                }
            }
        }
        SYS_STATX => {
            let path_va = frame.x[1];
            let statx_va = frame.x[4];
            let Some(path) = read_cstr(mem, mem_base_va, path_va, 128) else {
                frame.x[0] = (-EFAULT) as u64;
                return true;
            };
            let entry = state
                .vfs_entries
                .iter()
                .copied()
                .find(|(p, _, _, _)| *p == path);
            let Some((_, ino, size_bytes, mode)) = entry else {
                frame.x[0] = (-ENOENT) as u64;
                return true;
            };
            let Some(dst) = user_write(mem, mem_base_va, statx_va, STATX_SIZE) else {
                frame.x[0] = (-EFAULT) as u64;
                return true;
            };
            dst.fill(0);
            let blocks = (size_bytes + 511) / 512;
            dst[0..4].copy_from_slice(&STATX_BASIC_STATS.to_le_bytes()); // stx_mask
            dst[4..8].copy_from_slice(&4096u32.to_le_bytes()); // stx_blksize
            dst[16..20].copy_from_slice(&1u32.to_le_bytes()); // stx_nlink
            dst[28..30].copy_from_slice(&mode.to_le_bytes()); // stx_mode
            dst[32..40].copy_from_slice(&ino.to_le_bytes()); // stx_ino
            dst[40..48].copy_from_slice(&size_bytes.to_le_bytes()); // stx_size
            dst[48..56].copy_from_slice(&blocks.to_le_bytes()); // stx_blocks
            dst[136..140].copy_from_slice(&1u32.to_le_bytes()); // stx_dev_major
            frame.x[0] = 0;
            true
        }
        SYS_SOCKET => {
            let domain = frame.x[0] as u32;
            let sock_type = (frame.x[1] as u32) & SOCK_TYPE_MASK;
            if domain != AF_INET {
                frame.x[0] = (-EAFNOSUPPORT) as u64;
                return true;
            }
            if sock_type != SOCK_STREAM && sock_type != SOCK_DGRAM {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            let fd = state.alloc_fd();
            state.sockets.push(LoopbackSocket {
                fd,
                sock_type,
                bound_addr: None,
                listening: false,
                backlog: 0,
                peer_fd: None,
                pending_accept: Vec::new(),
                rx_buf: Vec::new(),
                rx_last_src: None,
            });
            frame.x[0] = fd as u64;
            true
        }
        SYS_BIND => {
            let fd = frame.x[0] as i32;
            let addr_va = frame.x[1];
            let addrlen = frame.x[2] as usize;
            if addrlen < SOCKADDR_IN_LEN {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            let Some(addr_bytes) = user_read(mem, mem_base_va, addr_va, SOCKADDR_IN_LEN) else {
                frame.x[0] = (-EFAULT) as u64;
                return true;
            };
            let (ip, port) = match parse_sockaddr_in(addr_bytes) {
                Ok(v) => v,
                Err(e) => {
                    frame.x[0] = e as u64;
                    return true;
                }
            };
            if !is_loopback_or_any(ip) {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            let assigned_port = if port == 0 {
                state.alloc_ephemeral_port()
            } else {
                port
            };
            let Some(idx) = state.sockets.iter().position(|s| s.fd == fd) else {
                frame.x[0] = (-EBADF) as u64;
                return true;
            };
            let stype = state.sockets[idx].sock_type;
            if state.sockets.iter().any(|s| {
                s.fd != fd
                    && s.sock_type == stype
                    && s.bound_addr.map(|(_, p)| p) == Some(assigned_port)
            }) {
                frame.x[0] = (-EADDRINUSE) as u64;
                return true;
            }
            state.sockets[idx].bound_addr = Some(([127, 0, 0, 1], assigned_port));
            frame.x[0] = 0;
            true
        }
        SYS_LISTEN => {
            let fd = frame.x[0] as i32;
            let backlog = (frame.x[1] as usize).clamp(1, 32);
            let Some(sock) = state.sockets.iter_mut().find(|s| s.fd == fd) else {
                frame.x[0] = (-EBADF) as u64;
                return true;
            };
            if sock.sock_type != SOCK_STREAM {
                frame.x[0] = (-EOPNOTSUPP) as u64;
                return true;
            }
            sock.listening = true;
            sock.backlog = backlog;
            frame.x[0] = 0;
            true
        }
        SYS_CONNECT => {
            let fd = frame.x[0] as i32;
            let addr_va = frame.x[1];
            let addrlen = frame.x[2] as usize;
            if addrlen < SOCKADDR_IN_LEN {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            let Some(addr_bytes) = user_read(mem, mem_base_va, addr_va, SOCKADDR_IN_LEN) else {
                frame.x[0] = (-EFAULT) as u64;
                return true;
            };
            let (ip, port) = match parse_sockaddr_in(addr_bytes) {
                Ok(v) => v,
                Err(e) => {
                    frame.x[0] = e as u64;
                    return true;
                }
            };
            if !is_loopback_or_any(ip) {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            let Some(client_idx) = state.sockets.iter().position(|s| s.fd == fd) else {
                frame.x[0] = (-EBADF) as u64;
                return true;
            };
            let stype = state.sockets[client_idx].sock_type;
            if state.sockets[client_idx].bound_addr.is_none() {
                let eph = state.alloc_ephemeral_port();
                state.sockets[client_idx].bound_addr = Some(([127, 0, 0, 1], eph));
            }
            if stype == SOCK_DGRAM {
                state.sockets[client_idx].rx_last_src = Some(([127, 0, 0, 1], port));
                frame.x[0] = 0;
                return true;
            }
            let Some(listen_idx) = state
                .sockets
                .iter()
                .position(|s| s.listening && s.bound_addr.map(|(_, p)| p) == Some(port))
            else {
                frame.x[0] = (-ENOTCONN) as u64;
                return true;
            };
            let server_fd = state.alloc_fd();
            let listener_addr = state.sockets[listen_idx].bound_addr;
            state.sockets[listen_idx].pending_accept.push(server_fd);
            state.sockets[client_idx].peer_fd = Some(server_fd);
            state.sockets.push(LoopbackSocket {
                fd: server_fd,
                sock_type: SOCK_STREAM,
                bound_addr: listener_addr,
                listening: false,
                backlog: 0,
                peer_fd: Some(fd),
                pending_accept: Vec::new(),
                rx_buf: Vec::new(),
                rx_last_src: state.sockets[client_idx].bound_addr,
            });
            frame.x[0] = 0;
            true
        }
        SYS_ACCEPT => {
            let fd = frame.x[0] as i32;
            let addr_va = frame.x[1];
            let addrlen_va = frame.x[2];
            let Some(listen_idx) = state.sockets.iter().position(|s| s.fd == fd) else {
                frame.x[0] = (-EBADF) as u64;
                return true;
            };
            if !state.sockets[listen_idx].listening {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            if state.sockets[listen_idx].pending_accept.is_empty() {
                frame.x[0] = (-EAGAIN) as u64;
                return true;
            }
            let accepted_fd = state.sockets[listen_idx].pending_accept.remove(0);
            let peer_addr = state
                .sockets
                .iter()
                .find(|s| s.fd == accepted_fd)
                .and_then(|s| s.rx_last_src)
                .unwrap_or(([127, 0, 0, 1], 0));
            if addr_va != 0 && addrlen_va != 0 {
                if let Some(dst) = user_write(mem, mem_base_va, addr_va, SOCKADDR_IN_LEN) {
                    write_sockaddr_in(dst, peer_addr.0, peer_addr.1);
                } else {
                    frame.x[0] = (-EFAULT) as u64;
                    return true;
                }
                if let Some(ldst) = user_write(mem, mem_base_va, addrlen_va, 4) {
                    ldst.copy_from_slice(&(SOCKADDR_IN_LEN as u32).to_le_bytes());
                } else {
                    frame.x[0] = (-EFAULT) as u64;
                    return true;
                }
            }
            frame.x[0] = accepted_fd as u64;
            true
        }
        SYS_SENDTO => {
            let fd = frame.x[0] as i32;
            let buf_va = frame.x[1];
            let len = match usize::try_from(frame.x[2]) {
                Ok(n) if n <= MAX_LOOPBACK_BUF => n,
                _ => {
                    frame.x[0] = (-EINVAL) as u64;
                    return true;
                }
            };
            let dest_va = frame.x[4];
            let dest_len = frame.x[5] as usize;
            let Some(src_idx) = state.sockets.iter().position(|s| s.fd == fd) else {
                frame.x[0] = (-EBADF) as u64;
                return true;
            };
            let stype = state.sockets[src_idx].sock_type;
            let src_addr = state.sockets[src_idx].bound_addr.unwrap_or(([127, 0, 0, 1], 0));
            let target_fd = if stype == SOCK_STREAM {
                match state.sockets[src_idx].peer_fd {
                    Some(p) => p,
                    None => {
                        frame.x[0] = (-ENOTCONN) as u64;
                        return true;
                    }
                }
            } else {
                let target_port = if dest_va != 0 && dest_len >= SOCKADDR_IN_LEN {
                    let Some(ab) = user_read(mem, mem_base_va, dest_va, SOCKADDR_IN_LEN) else {
                        frame.x[0] = (-EFAULT) as u64;
                        return true;
                    };
                    match parse_sockaddr_in(ab) {
                        Ok((_, port)) => port,
                        Err(e) => {
                            frame.x[0] = e as u64;
                            return true;
                        }
                    }
                } else if let Some((_, port)) = state.sockets[src_idx].rx_last_src {
                    port
                } else {
                    frame.x[0] = (-ENOTCONN) as u64;
                    return true;
                };
                match state.sockets.iter().find(|s| {
                    s.sock_type == SOCK_DGRAM && s.bound_addr.map(|(_, p)| p) == Some(target_port)
                }) {
                    Some(s) => s.fd,
                    None => {
                        frame.x[0] = (-ENOTCONN) as u64;
                        return true;
                    }
                }
            };
            let Some(payload) = user_read(mem, mem_base_va, buf_va, len) else {
                frame.x[0] = (-EFAULT) as u64;
                return true;
            };
            let payload_vec = payload.to_vec();
            let Some(dst_sock) = state.sockets.iter_mut().find(|s| s.fd == target_fd) else {
                frame.x[0] = (-ENOTCONN) as u64;
                return true;
            };
            let space = MAX_LOOPBACK_BUF.saturating_sub(dst_sock.rx_buf.len());
            let copy_n = payload_vec.len().min(space);
            dst_sock.rx_buf.extend_from_slice(&payload_vec[..copy_n]);
            dst_sock.rx_last_src = Some(src_addr);
            frame.x[0] = copy_n as u64;
            true
        }
        SYS_RECVFROM => {
            let fd = frame.x[0] as i32;
            let buf_va = frame.x[1];
            let len = match usize::try_from(frame.x[2]) {
                Ok(n) if n <= MAX_LOOPBACK_BUF => n,
                _ => {
                    frame.x[0] = (-EINVAL) as u64;
                    return true;
                }
            };
            let src_addr_va = frame.x[4];
            let src_len_va = frame.x[5];
            let Some(sock_idx) = state.sockets.iter().position(|s| s.fd == fd) else {
                frame.x[0] = (-EBADF) as u64;
                return true;
            };
            if state.sockets[sock_idx].rx_buf.is_empty() {
                frame.x[0] = (-EAGAIN) as u64;
                return true;
            }
            let Some(dst) = user_write(mem, mem_base_va, buf_va, len) else {
                frame.x[0] = (-EFAULT) as u64;
                return true;
            };
            let read_n = len.min(state.sockets[sock_idx].rx_buf.len());
            dst[..read_n].copy_from_slice(&state.sockets[sock_idx].rx_buf[..read_n]);
            state.sockets[sock_idx].rx_buf.drain(0..read_n);
            let sender = state.sockets[sock_idx].rx_last_src.unwrap_or(([127, 0, 0, 1], 0));
            if src_addr_va != 0 && src_len_va != 0 {
                if let Some(adst) = user_write(mem, mem_base_va, src_addr_va, SOCKADDR_IN_LEN) {
                    write_sockaddr_in(adst, sender.0, sender.1);
                } else {
                    frame.x[0] = (-EFAULT) as u64;
                    return true;
                }
                if let Some(ldst) = user_write(mem, mem_base_va, src_len_va, 4) {
                    ldst.copy_from_slice(&(SOCKADDR_IN_LEN as u32).to_le_bytes());
                } else {
                    frame.x[0] = (-EFAULT) as u64;
                    return true;
                }
            }
            frame.x[0] = read_n as u64;
            true
        }
        SYS_EPOLL_CREATE1 => {
            let epfd = state.alloc_fd();
            state.epolls.push(EpollInstance {
                epfd,
                watches: Vec::new(),
            });
            frame.x[0] = epfd as u64;
            true
        }
        SYS_EPOLL_CTL => {
            let epfd = frame.x[0] as i32;
            let op = frame.x[1] as u32;
            let fd = frame.x[2] as i32;
            let event_va = frame.x[3];
            let Some(ep) = state.epolls.iter_mut().find(|e| e.epfd == epfd) else {
                frame.x[0] = (-EBADF) as u64;
                return true;
            };
            match op {
                EPOLL_CTL_ADD => {
                    if ep.watches.iter().any(|w| w.fd == fd) {
                        frame.x[0] = (-EEXIST) as u64;
                        return true;
                    }
                    let Some(ev_bytes) = user_read(mem, mem_base_va, event_va, EPOLL_EVENT_SIZE)
                    else {
                        frame.x[0] = (-EFAULT) as u64;
                        return true;
                    };
                    let events = u32::from_le_bytes([ev_bytes[0], ev_bytes[1], ev_bytes[2], ev_bytes[3]]);
                    let data = u64::from_le_bytes([
                        ev_bytes[4], ev_bytes[5], ev_bytes[6], ev_bytes[7],
                        ev_bytes[8], ev_bytes[9], ev_bytes[10], ev_bytes[11],
                    ]);
                    ep.watches.push(EpollWatch { fd, events, data });
                    frame.x[0] = 0;
                    true
                }
                EPOLL_CTL_MOD => {
                    let Some(ev_bytes) = user_read(mem, mem_base_va, event_va, EPOLL_EVENT_SIZE)
                    else {
                        frame.x[0] = (-EFAULT) as u64;
                        return true;
                    };
                    let events = u32::from_le_bytes([ev_bytes[0], ev_bytes[1], ev_bytes[2], ev_bytes[3]]);
                    let data = u64::from_le_bytes([
                        ev_bytes[4], ev_bytes[5], ev_bytes[6], ev_bytes[7],
                        ev_bytes[8], ev_bytes[9], ev_bytes[10], ev_bytes[11],
                    ]);
                    if let Some(w) = ep.watches.iter_mut().find(|w| w.fd == fd) {
                        w.events = events;
                        w.data = data;
                        frame.x[0] = 0;
                    } else {
                        frame.x[0] = (-ENOENT) as u64;
                    }
                    true
                }
                EPOLL_CTL_DEL => {
                    if let Some(pos) = ep.watches.iter().position(|w| w.fd == fd) {
                        ep.watches.remove(pos);
                        frame.x[0] = 0;
                    } else {
                        frame.x[0] = (-ENOENT) as u64;
                    }
                    true
                }
                _ => {
                    frame.x[0] = (-EINVAL) as u64;
                    true
                }
            }
        }
        SYS_EPOLL_PWAIT => {
            let epfd = frame.x[0] as i32;
            let events_va = frame.x[1];
            let maxevents = frame.x[2] as usize;
            if maxevents == 0 {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            let Some(ep_idx) = state.epolls.iter().position(|e| e.epfd == epfd) else {
                frame.x[0] = (-EBADF) as u64;
                return true;
            };
            let total_bytes = match maxevents.checked_mul(EPOLL_EVENT_SIZE) {
                Some(n) => n,
                None => {
                    frame.x[0] = (-EINVAL) as u64;
                    return true;
                }
            };
            let watches = state.epolls[ep_idx].watches.clone();
            let mut ready = Vec::new();
            for w in watches {
                let revents = state.socket_readiness(w.fd) & w.events;
                if revents != 0 {
                    ready.push((revents, w.data));
                    if ready.len() >= maxevents {
                        break;
                    }
                }
            }
            let Some(dst) = user_write(mem, mem_base_va, events_va, total_bytes) else {
                frame.x[0] = (-EFAULT) as u64;
                return true;
            };
            for (i, (revents, data)) in ready.iter().enumerate() {
                let off = i * EPOLL_EVENT_SIZE;
                dst[off..off + 4].copy_from_slice(&revents.to_le_bytes());
                dst[off + 4..off + 12].copy_from_slice(&data.to_le_bytes());
            }
            frame.x[0] = ready.len() as u64;
            true
        }
        _ => dispatch_svc_syscall(proc, frame, mem, mem_base_va),
    }
}

/// End-to-end self-test verifying all 13 WMOS v92.0.0 ARM64 EL0 POSIX / `statx` /
/// `AF_INET` loopback socket & epoll SVC handlers plus bounds and error rejection.
pub fn el0_posix_net_v92_selftest() -> bool {
    let mut state = El0PosixNetState::new();
    let mut proc = El0ProcessState::new(301, LIVE_USER_DATA_VA + LIVE_BRK_OFF);
    let mut frame = El0TrapFrame::new_user(LIVE_USER_CODE_VA, LIVE_USER_STACK_VA + LIVE_STACK_TOP_OFF);
    let mut mem = vec![0u8; LIVE_USER_MEM_LEN];
    let base = LIVE_USER_CODE_VA;

    // 1. SYS_CLONE: unaligned stack rejected, valid thread creation writes ptid/ctid
    frame.x[8] = SYS_CLONE;
    frame.x[0] = CLONE_VM | CLONE_THREAD;
    frame.x[1] = base + 0x1003; // unaligned
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != (-EINVAL) as u64 {
        return false;
    }
    let ptid_va = base + 0x1000;
    let ctid_va = base + 0x1004;
    frame.x[1] = base + 0x1F00;
    frame.x[2] = ptid_va;
    frame.x[3] = 0;
    frame.x[4] = ctid_va;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    let child_tid = frame.x[0] as u32;
    if child_tid < 200 || state.thread_count() != 1 {
        return false;
    }

    // 2. SYS_FUTEX: mismatch -> EAGAIN, match -> wait, wake -> 1
    let futex_va = base + 0x1010;
    mem[0x1010..0x1014].copy_from_slice(&42u32.to_le_bytes());
    frame.x[8] = SYS_FUTEX;
    frame.x[0] = futex_va;
    frame.x[1] = (FUTEX_WAIT | FUTEX_PRIVATE_FLAG) as u64;
    frame.x[2] = 99;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != (-EAGAIN) as u64 {
        return false;
    }
    frame.x[0] = futex_va;
    frame.x[2] = 42;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != 0 || state.futex_waiter_count() != 1 {
        return false;
    }
    frame.x[0] = futex_va;
    frame.x[1] = (FUTEX_WAKE | FUTEX_PRIVATE_FLAG) as u64;
    frame.x[2] = 1;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != 1 || state.futex_waiter_count() != 0 {
        return false;
    }

    // 3. SYS_STATX: authentic 256-byte struct + OOB fault rejection
    let path_va = base + 0x1040;
    let path_bytes = b"/etc/os-release\0";
    mem[0x1040..0x1040 + path_bytes.len()].copy_from_slice(path_bytes);
    let statx_va = base + 0x1100;
    frame.x[8] = SYS_STATX;
    frame.x[0] = 0;
    frame.x[1] = path_va;
    frame.x[4] = statx_va;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != 0 {
        return false;
    }
    let stx_mask = u32::from_le_bytes([mem[0x1100], mem[0x1101], mem[0x1102], mem[0x1103]]);
    let stx_size = u64::from_le_bytes([
        mem[0x1128], mem[0x1129], mem[0x112A], mem[0x112B],
        mem[0x112C], mem[0x112D], mem[0x112E], mem[0x112F],
    ]);
    if stx_mask != STATX_BASIC_STATS || stx_size != 256 {
        return false;
    }
    frame.x[4] = base + (LIVE_USER_MEM_LEN as u64) - 64; // truncated buffer
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != (-EFAULT) as u64 {
        return false;
    }

    // 4. TCP loopback: socket -> bind -> listen -> epoll -> connect -> accept -> sendto -> recvfrom
    frame.x[8] = SYS_SOCKET;
    frame.x[0] = 99; // invalid family
    frame.x[1] = SOCK_STREAM as u64;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != (-EAFNOSUPPORT) as u64 {
        return false;
    }

    frame.x[0] = AF_INET as u64;
    frame.x[1] = SOCK_STREAM as u64;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    let srv_fd = frame.x[0] as i32;

    let addr_va = base + 0x1300;
    write_sockaddr_in(&mut mem[0x1300..0x1310], [127, 0, 0, 1], 8080);
    frame.x[8] = SYS_BIND;
    frame.x[0] = srv_fd as u64;
    frame.x[1] = addr_va;
    frame.x[2] = SOCKADDR_IN_LEN as u64;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != 0 {
        return false;
    }

    frame.x[8] = SYS_LISTEN;
    frame.x[0] = srv_fd as u64;
    frame.x[1] = 8;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != 0 {
        return false;
    }

    frame.x[8] = SYS_EPOLL_CREATE1;
    frame.x[0] = 0;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    let epfd = frame.x[0] as i32;

    let ev_va = base + 0x1320;
    mem[0x1320..0x1324].copy_from_slice(&EPOLLIN.to_le_bytes());
    mem[0x1324..0x132C].copy_from_slice(&0xCAFE_0001u64.to_le_bytes());
    frame.x[8] = SYS_EPOLL_CTL;
    frame.x[0] = epfd as u64;
    frame.x[1] = EPOLL_CTL_ADD as u64;
    frame.x[2] = srv_fd as u64;
    frame.x[3] = ev_va;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != 0 {
        return false;
    }

    frame.x[8] = SYS_SOCKET;
    frame.x[0] = AF_INET as u64;
    frame.x[1] = SOCK_STREAM as u64;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    let cli_fd = frame.x[0] as i32;

    frame.x[8] = SYS_CONNECT;
    frame.x[0] = cli_fd as u64;
    frame.x[1] = addr_va;
    frame.x[2] = SOCKADDR_IN_LEN as u64;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != 0 {
        return false;
    }

    let out_ev_va = base + 0x1340;
    frame.x[8] = SYS_EPOLL_PWAIT;
    frame.x[0] = epfd as u64;
    frame.x[1] = out_ev_va;
    frame.x[2] = 4;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != 1 {
        return false;
    }
    let rev = u32::from_le_bytes([mem[0x1340], mem[0x1341], mem[0x1342], mem[0x1343]]);
    if (rev & EPOLLIN) == 0 {
        return false;
    }

    let peer_addr_va = base + 0x1380;
    let peer_len_va = base + 0x1390;
    frame.x[8] = SYS_ACCEPT;
    frame.x[0] = srv_fd as u64;
    frame.x[1] = peer_addr_va;
    frame.x[2] = peer_len_va;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    let conn_fd = frame.x[0] as i32;
    if conn_fd < 3 {
        return false;
    }

    let msg = b"PING_TCP_V92";
    let tx_va = base + 0x1400;
    let rx_va = base + 0x1440;
    mem[0x1400..0x1400 + msg.len()].copy_from_slice(msg);
    frame.x[8] = SYS_SENDTO;
    frame.x[0] = cli_fd as u64;
    frame.x[1] = tx_va;
    frame.x[2] = msg.len() as u64;
    frame.x[4] = 0;
    frame.x[5] = 0;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != msg.len() as u64 {
        return false;
    }

    frame.x[8] = SYS_RECVFROM;
    frame.x[0] = conn_fd as u64;
    frame.x[1] = rx_va;
    frame.x[2] = 64;
    frame.x[4] = 0;
    frame.x[5] = 0;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != msg.len() as u64 || &mem[0x1440..0x1440 + msg.len()] != msg {
        return false;
    }

    // 5. UDP loopback roundtrip
    frame.x[8] = SYS_SOCKET;
    frame.x[0] = AF_INET as u64;
    frame.x[1] = SOCK_DGRAM as u64;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    let udp_srv = frame.x[0] as i32;

    let udp_addr_va = base + 0x1500;
    write_sockaddr_in(&mut mem[0x1500..0x1510], [127, 0, 0, 1], 9090);
    frame.x[8] = SYS_BIND;
    frame.x[0] = udp_srv as u64;
    frame.x[1] = udp_addr_va;
    frame.x[2] = SOCKADDR_IN_LEN as u64;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != 0 {
        return false;
    }

    frame.x[8] = SYS_SOCKET;
    frame.x[0] = AF_INET as u64;
    frame.x[1] = SOCK_DGRAM as u64;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    let udp_cli = frame.x[0] as i32;

    let udp_msg = b"UDP_LOOP_OK";
    mem[0x1520..0x1520 + udp_msg.len()].copy_from_slice(udp_msg);
    frame.x[8] = SYS_SENDTO;
    frame.x[0] = udp_cli as u64;
    frame.x[1] = base + 0x1520;
    frame.x[2] = udp_msg.len() as u64;
    frame.x[4] = udp_addr_va;
    frame.x[5] = SOCKADDR_IN_LEN as u64;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    if frame.x[0] != udp_msg.len() as u64 {
        return false;
    }

    frame.x[8] = SYS_RECVFROM;
    frame.x[0] = udp_srv as u64;
    frame.x[1] = base + 0x1560;
    frame.x[2] = 64;
    frame.x[4] = 0;
    frame.x[5] = 0;
    let _ = dispatch_el0_posix_net_svc(&mut state, &mut proc, &mut frame, &mut mem, base);
    frame.x[0] == udp_msg.len() as u64 && &mem[0x1560..0x1560 + udp_msg.len()] == udp_msg
}
