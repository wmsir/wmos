//! Architecture-independent shared kernel core crate for WMOS (`x86_64` + `aarch64`).
//!
//! 100% Rust Stable `#![no_std]` + `alloc`, integer-only, safe Rust (`#![forbid(unsafe_code)]`),
//! and zero external crate dependencies.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod elf_header;
pub mod hal;
pub mod net_proto;
pub mod pinyin_ime;
pub mod ringbuf;
pub mod shared_stack;
pub mod tar_vfs;
pub mod unified_suite;

use alloc::vec::Vec;

use elf_header::{
    build_synthetic_elf64, parse_elf64, parse_elf64_with_policy, ElfArch, ET_DYN, ET_EXEC, PF_R,
    PF_W, PF_X,
};
use hal::{
    ArchKind, DisplayInfo, HalAddressSpace, HalBlockDevice, HalDisplay, HalError, HalSerial,
    HalTimer, PagePerms,
};
use net_proto::{
    ArpPacket, EthHdr, IcmpEcho, Ipv4Hdr, UdpHdr, ARP_OP_REPLY, ARP_OP_REQUEST, ETH_HDR_LEN,
    ETH_TYPE_IPV4, IP_PROTO_ICMP, IP_PROTO_UDP,
};
use ringbuf::ByteRing;
use tar_vfs::{build_ustar_archive, lookup_file, parse_ustar_archive, TarInput};

/// In-memory HAL verification harness used by `wmos_core_selftest()` in `#![no_std]` kernels.
struct SelfTestSerial {
    tx: ByteRing<32>,
    rx: ByteRing<32>,
}

impl HalSerial for SelfTestSerial {
    fn write_byte(&mut self, byte: u8) {
        let _ = self.tx.push(byte);
    }

    fn read_byte(&mut self) -> Option<u8> {
        self.rx.pop()
    }
}

struct SelfTestTimer {
    ticks: u64,
    freq: u64,
}

impl HalTimer for SelfTestTimer {
    fn ticks(&self) -> u64 {
        self.ticks
    }

    fn frequency_hz(&self) -> u64 {
        self.freq
    }
}

struct SelfTestBlock {
    sectors: [[u8; 512]; 4],
}

impl HalBlockDevice for SelfTestBlock {
    fn sector_size(&self) -> usize {
        512
    }

    fn sector_count(&self) -> u64 {
        self.sectors.len() as u64
    }

    fn read_sector(&self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
        let idx = usize::try_from(lba).map_err(|_| HalError::OutOfRange)?;
        if idx >= self.sectors.len() || buf.len() < 512 {
            return Err(HalError::OutOfRange);
        }
        buf[..512].copy_from_slice(&self.sectors[idx]);
        Ok(())
    }

    fn write_sector(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
        let idx = usize::try_from(lba).map_err(|_| HalError::OutOfRange)?;
        if idx >= self.sectors.len() || buf.len() < 512 {
            return Err(HalError::OutOfRange);
        }
        self.sectors[idx].copy_from_slice(&buf[..512]);
        Ok(())
    }
}

struct SelfTestDisplay {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
}

impl HalDisplay for SelfTestDisplay {
    fn info(&self) -> DisplayInfo {
        DisplayInfo {
            width: self.width,
            height: self.height,
            stride_pixels: self.width,
            bpp: 32,
        }
    }

    fn put_pixel(&mut self, x: u32, y: u32, argb: u32) {
        if x < self.width && y < self.height {
            let idx = (y as usize) * (self.width as usize) + (x as usize);
            self.pixels[idx] = argb;
        }
    }
}

struct SelfTestAddressSpace {
    arch: ArchKind,
    mappings: Vec<(u64, u64, PagePerms)>,
}

impl HalAddressSpace for SelfTestAddressSpace {
    fn arch(&self) -> ArchKind {
        self.arch
    }

    fn map_page(&mut self, vaddr: u64, paddr: u64, perms: PagePerms) -> Result<(), HalError> {
        if self.mappings.iter().any(|&(v, _, _)| v == vaddr) {
            return Err(HalError::AlreadyMapped);
        }
        self.mappings.push((vaddr, paddr, perms));
        Ok(())
    }

    fn unmap_page(&mut self, vaddr: u64) -> Result<u64, HalError> {
        let pos = self
            .mappings
            .iter()
            .position(|&(v, _, _)| v == vaddr)
            .ok_or(HalError::NotMapped)?;
        let (_, paddr, _) = self.mappings.swap_remove(pos);
        Ok(paddr)
    }

    fn translate(&self, vaddr: u64) -> Option<(u64, PagePerms)> {
        self.mappings
            .iter()
            .find(|&&(v, _, _)| v == vaddr)
            .map(|&(_, p, perms)| (p, perms))
    }
}

/// Runs a deterministic, `#![no_std]` self-test across all 5 `wmos-core` subsystems:
/// `hal`, `ringbuf`, `net_proto`, `elf_header`, and `tar_vfs`.
///
/// Returns `true` only when every verification check passes.
pub fn wmos_core_selftest() -> bool {
    // 1. HAL checks
    if ArchKind::X86_64.elf_machine() != 62 || ArchKind::Aarch64.elf_machine() != 183 {
        return false;
    }
    if ArchKind::X86_64.page_size() != 4096 || ArchKind::Aarch64.page_size() != 4096 {
        return false;
    }
    let wx = PagePerms::new(true, true, true, true);
    if !wx.violates_wx() || PagePerms::USER_RX.violates_wx() {
        return false;
    }

    let mut serial = SelfTestSerial {
        tx: ByteRing::new(),
        rx: ByteRing::new(),
    };
    serial.write_str("WMOS");
    let _ = serial.rx.push(b'K');
    let mut tx_buf = [0u8; 4];
    if serial.tx.read_slice(&mut tx_buf) != 4 || &tx_buf != b"WMOS" || serial.read_byte() != Some(b'K')
    {
        return false;
    }

    let timer = SelfTestTimer {
        ticks: 2_500_000,
        freq: 1_000_000,
    };
    if timer.elapsed_ms() != 2500 || timer.elapsed_us() != 2_500_000 || timer.ticks_for_ms(5) != 5_000
    {
        return false;
    }

    let mut blk = SelfTestBlock {
        sectors: [[0u8; 512]; 4],
    };
    let mut wsec = [0xA5u8; 512];
    wsec[0] = 0x57;
    if blk.write_sectors(1, 1, &wsec).is_err() {
        return false;
    }
    let mut rsec = [0u8; 512];
    if blk.read_sectors(1, 1, &mut rsec).is_err() || rsec != wsec {
        return false;
    }

    let mut disp = SelfTestDisplay {
        width: 8,
        height: 4,
        pixels: alloc::vec![0u32; 32],
    };
    disp.fill_rect(2, 1, 3, 2, 0xFF11_2233);
    if disp.pixels[1 * 8 + 2] != 0xFF11_2233 || disp.pixels[0] != 0 {
        return false;
    }

    let mut aspace = SelfTestAddressSpace {
        arch: ArchKind::Aarch64,
        mappings: Vec::new(),
    };
    if aspace.map_page_strict_wx(0x4000, 0x8000, wx) != Err(HalError::PermissionDenied) {
        return false;
    }
    if aspace
        .map_page_strict_wx(0x4000, 0x8000, PagePerms::USER_RX)
        .is_err()
    {
        return false;
    }
    if aspace.translate(0x4000) != Some((0x8000, PagePerms::USER_RX)) {
        return false;
    }
    if aspace.unmap_page(0x4000) != Ok(0x8000) {
        return false;
    }

    // 2. Ring buffer wrap-around check
    let mut ring: ByteRing<6> = ByteRing::new();
    if ring.write_slice(b"ABCD") != 4 || ring.free_space() != 2 {
        return false;
    }
    let mut out = [0u8; 4];
    if ring.read_slice(&mut out[..2]) != 2 || &out[..2] != b"AB" {
        return false;
    }
    if ring.write_slice(b"EFGH") != 4 || !ring.is_full() {
        return false;
    }
    if ring.read_slice(&mut out) != 4 || &out != b"CDEF" {
        return false;
    }
    if ring.pop() != Some(b'G') || ring.pop() != Some(b'H') || !ring.is_empty() {
        return false;
    }

    // 3. Network protocol codecs & RFC 1071 checksums
    let eth = EthHdr::new([0xFF; 6], [0x52, 0x54, 0x00, 0x12, 0x34, 0x56], ETH_TYPE_IPV4);
    let mut eth_buf = [0u8; ETH_HDR_LEN + 4];
    if eth.encode(&mut eth_buf).is_err() {
        return false;
    }
    eth_buf[ETH_HDR_LEN..].copy_from_slice(b"PING");
    match EthHdr::parse(&eth_buf) {
        Ok((parsed, payload)) if parsed == eth && payload == b"PING" => {}
        _ => return false,
    }

    let arp_req = ArpPacket::request([0x52, 0x54, 0x00, 0x12, 0x34, 0x56], [10, 0, 2, 15], [10, 0, 2, 2]);
    let arp_bytes = arp_req.to_bytes();
    match ArpPacket::parse(&arp_bytes) {
        Ok(parsed) if parsed == arp_req && parsed.oper == ARP_OP_REQUEST => {}
        _ => return false,
    }
    let arp_rep = ArpPacket::reply([0xAA; 6], [10, 0, 2, 2], [0x52, 0x54, 0x00, 0x12, 0x34, 0x56], [10, 0, 2, 15]);
    if ArpPacket::parse(&arp_rep.to_bytes()).map(|p| p.oper) != Ok(ARP_OP_REPLY) {
        return false;
    }

    let icmp = IcmpEcho::request(0x574D, 1);
    let mut icmp_buf = [0u8; 16];
    let icmp_len = match icmp.encode(b"wmos-ok!", &mut icmp_buf) {
        Ok(n) => n,
        Err(_) => return false,
    };
    match IcmpEcho::parse(&icmp_buf[..icmp_len]) {
        Ok((hdr, payload)) if hdr.identifier == 0x574D && hdr.sequence == 1 && payload == b"wmos-ok!" => {}
        _ => return false,
    }

    let ip = match Ipv4Hdr::new([10, 0, 2, 15], [10, 0, 2, 2], IP_PROTO_ICMP, icmp_len as u16, 42, 64) {
        Ok(h) => h,
        Err(_) => return false,
    };
    let mut ip_pkt = [0u8; 36];
    if ip.encode(&mut ip_pkt).is_err() {
        return false;
    }
    ip_pkt[20..36].copy_from_slice(&icmp_buf[..icmp_len]);
    match Ipv4Hdr::parse(&ip_pkt) {
        Ok((parsed_ip, payload)) if parsed_ip == ip && payload == &icmp_buf[..icmp_len] => {}
        _ => return false,
    }

    let udp_payload = b"hello-udp";
    let udp = match UdpHdr::new(53000, 53, udp_payload.len() as u16) {
        Ok(u) => u,
        Err(_) => return false,
    };
    let mut udp_buf = [0u8; 32];
    let udp_len = match udp.encode_ipv4([10, 0, 2, 15], [10, 0, 2, 3], udp_payload, &mut udp_buf) {
        Ok(n) => n,
        Err(_) => return false,
    };
    match UdpHdr::parse_and_verify_ipv4([10, 0, 2, 15], [10, 0, 2, 3], &udp_buf[..udp_len]) {
        Ok((parsed_udp, body))
            if parsed_udp.src_port == 53000
                && parsed_udp.dst_port == 53
                && body == udp_payload
                && IP_PROTO_UDP == 17 => {}
        _ => return false,
    }

    // 4. Cross-arch ELF64 parser & W^X enforcement
    let x86_elf = build_synthetic_elf64(
        ElfArch::X86_64,
        ET_EXEC,
        0x40_1000,
        &[(PF_R | PF_X, 0x40_1000, &[0xC3; 16]), (PF_R | PF_W, 0x40_2000, &[0x01; 8])],
    );
    match parse_elf64(&x86_elf) {
        Ok(summary)
            if summary.arch == ElfArch::X86_64
                && summary.load_segments.len() == 2
                && !summary.has_wx_violation
                && summary.entry_in_executable_segment() => {}
        _ => return false,
    }

    let arm_elf = build_synthetic_elf64(
        ElfArch::Aarch64,
        ET_DYN,
        0x1000,
        &[(PF_R | PF_X, 0x1000, &[0xC0, 0x03, 0x5F, 0xD6])],
    );
    match parse_elf64(&arm_elf) {
        Ok(summary) if summary.arch == ElfArch::Aarch64 && summary.is_pie_or_dyn() => {}
        _ => return false,
    }

    let bad_wx_elf = build_synthetic_elf64(
        ElfArch::Aarch64,
        ET_EXEC,
        0x40_1000,
        &[(PF_R | PF_W | PF_X, 0x40_1000, &[0x00; 16])],
    );
    if parse_elf64(&bad_wx_elf).is_ok() {
        return false;
    }
    match parse_elf64_with_policy(&bad_wx_elf, false) {
        Ok(summary) if summary.has_wx_violation => {}
        _ => return false,
    }

    // 5. POSIX USTAR tar VFS round-trip
    let archive = match build_ustar_archive(&[
        TarInput::directory("etc"),
        TarInput::file("etc/hostname", b"wmos-dual-arch\n"),
        TarInput::executable("bin/init", b"\x7FELF"),
    ]) {
        Ok(a) => a,
        Err(_) => return false,
    };
    let parsed_entries = match parse_ustar_archive(&archive) {
        Ok(e) => e,
        Err(_) => return false,
    };
    if parsed_entries.len() != 3 {
        return false;
    }
    match lookup_file(&archive, "/etc/hostname") {
        Ok(Some(content)) if content == b"wmos-dual-arch\n" => {}
        _ => return false,
    }
    match lookup_file(&archive, "./bin/init") {
        Ok(Some(content)) if content == b"\x7FELF" => {}
        _ => return false,
    }

    // 6. Cross-architecture 24-application commercial suite & Liquid Glass scene emitter
    if !unified_suite::unified_suite_core_selftest() {
        return false;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use elf_header::{EM_AARCH64, EM_X86_64, PT_GNU_STACK};
    use net_proto::{rfc1071_checksum, verify_rfc1071_checksum, NetProtoError};
    use tar_vfs::{TarEntryKind, TarError};

    #[test]
    fn test_wmos_core_selftest_passes() {
        assert!(wmos_core_selftest());
    }

    #[test]
    fn test_hal_arch_and_perms() {
        assert_eq!(ArchKind::X86_64.name(), "x86_64");
        assert_eq!(ArchKind::Aarch64.name(), "aarch64");
        assert_eq!(ArchKind::X86_64.elf_machine(), EM_X86_64);
        assert_eq!(ArchKind::Aarch64.elf_machine(), EM_AARCH64);
        assert_eq!(ArchKind::X86_64.pointer_width_bits(), 64);
        assert_eq!(ArchKind::Aarch64.page_size(), 4096);

        assert!(PagePerms::KERNEL_RO.is_wx_safe());
        assert!(PagePerms::KERNEL_RW.is_wx_safe());
        assert!(PagePerms::KERNEL_RX.is_wx_safe());
        assert!(PagePerms::USER_RO.is_wx_safe());
        assert!(PagePerms::USER_RW.is_wx_safe());
        assert!(PagePerms::USER_RX.is_wx_safe());
        assert!(PagePerms::new(true, true, true, false).violates_wx());
    }

    #[test]
    fn test_hal_timer_and_address_space_rollback() {
        struct MockTimer(u64, u64);
        impl HalTimer for MockTimer {
            fn ticks(&self) -> u64 {
                self.0
            }
            fn frequency_hz(&self) -> u64 {
                self.1
            }
        }
        // Zero frequency never panics or divides by zero.
        let zt = MockTimer(999, 0);
        assert_eq!(zt.elapsed_ms(), 0);
        assert_eq!(zt.elapsed_us(), 0);
        assert_eq!(zt.elapsed_ns(), 0);

        // Large tick counts avoid u64 overflow via u128 intermediate math.
        let t = MockTimer(62_500_000_000, 62_500_000);
        assert_eq!(t.elapsed_ms(), 1_000_000);
        assert_eq!(t.elapsed_us(), 1_000_000_000);

        // Atomic range mapping rolls back already-mapped pages on collision.
        let mut space = SelfTestAddressSpace {
            arch: ArchKind::X86_64,
            mappings: Vec::new(),
        };
        assert!(space
            .map_page_strict_wx(0x2000, 0x9000, PagePerms::USER_RW)
            .is_ok());
        let res = space.map_range_strict_wx(0x1000, 0x10000, 3, PagePerms::USER_RW);
        assert_eq!(res, Err(HalError::AlreadyMapped));
        // Page 0x1000 was rolled back; preexisting 0x2000 remains intact.
        assert_eq!(space.translate(0x1000), None);
        assert_eq!(space.translate(0x2000), Some((0x9000, PagePerms::USER_RW)));
        // Unaligned mapping is rejected.
        assert_eq!(
            space.map_page_strict_wx(0x1004, 0x10000, PagePerms::USER_RO),
            Err(HalError::InvalidArgument)
        );
    }

    #[test]
    fn test_hal_block_and_display_clipping() {
        let mut blk = SelfTestBlock {
            sectors: [[0u8; 512]; 4],
        };
        assert_eq!(blk.total_bytes(), 2048);
        let mut two = vec![0x3Cu8; 1024];
        two[512] = 0x7E;
        assert!(blk.write_sectors(2, 2, &two).is_ok());
        let mut read_back = vec![0u8; 1024];
        assert!(blk.read_sectors(2, 2, &mut read_back).is_ok());
        assert_eq!(read_back, two);
        assert_eq!(
            blk.read_sectors(3, 2, &mut read_back),
            Err(HalError::OutOfRange)
        );
        assert_eq!(
            blk.read_sectors(0, 1, &mut read_back[..100]),
            Err(HalError::InvalidArgument)
        );

        let mut disp = SelfTestDisplay {
            width: 4,
            height: 4,
            pixels: vec![0u32; 16],
        };
        // Saturating clip on overflowed coordinates must not panic.
        disp.fill_rect(2, 2, u32::MAX, u32::MAX, 0xFFFF_0000);
        assert_eq!(disp.pixels[0], 0);
        assert_eq!(disp.pixels[2 * 4 + 2], 0xFFFF_0000);
        assert_eq!(disp.pixels[3 * 4 + 3], 0xFFFF_0000);
        disp.clear(0xFF00_00FF);
        assert!(disp.pixels.iter().all(|&p| p == 0xFF00_00FF));
    }

    #[test]
    fn test_ringbuf_full_lifecycle_and_wrap() {
        let mut ring: ByteRing<5> = ByteRing::new();
        assert_eq!(ring.capacity(), 5);
        assert!(ring.is_empty());
        assert!(!ring.is_full());
        assert_eq!(ring.free_space(), 5);
        assert_eq!(ring.pop(), None);
        assert_eq!(ring.peek(), None);

        for b in 1..=5u8 {
            assert!(ring.push(b));
        }
        assert!(ring.is_full());
        assert!(!ring.push(6));
        assert_eq!(ring.peek(), Some(1));

        // Overwrite oldest when full.
        ring.push_overwrite(6);
        assert_eq!(ring.len(), 5);
        assert_eq!(ring.peek(), Some(2));

        let mut peeked = [0u8; 5];
        assert_eq!(ring.peek_slice(&mut peeked), 5);
        assert_eq!(peeked, [2, 3, 4, 5, 6]);
        assert_eq!(ring.len(), 5);

        assert_eq!(ring.discard(2), 2);
        assert_eq!(ring.len(), 3);
        assert_eq!(ring.write_slice(&[7, 8, 9]), 2);
        assert!(ring.is_full());

        let mut out = [0u8; 8];
        assert_eq!(ring.read_slice(&mut out), 5);
        assert_eq!(&out[..5], &[4, 5, 6, 7, 8]);
        assert!(ring.is_empty());

        ring.write_slice(&[10, 20]);
        ring.clear();
        assert!(ring.is_empty());
        assert_eq!(ring.free_space(), 5);

        // Zero-capacity ring buffer is completely safe.
        let mut zero: ByteRing<0> = ByteRing::new();
        assert!(zero.is_empty());
        assert!(zero.is_full());
        assert!(!zero.push(1));
        zero.push_overwrite(1);
        assert_eq!(zero.pop(), None);
        assert_eq!(zero.write_slice(b"abc"), 0);
        assert_eq!(zero.read_slice(&mut out), 0);
    }

    #[test]
    fn test_net_proto_rfc1071_and_headers() {
        // RFC 1071 Section 3 canonical example bytes: 00 01 f2 03 f4 f5 f6 f7 -> sum 0xddf2 -> ~0xddf2 = 0x220d
        let sample = [0x00, 0x01, 0xF2, 0x03, 0xF4, 0xF5, 0xF6, 0xF7];
        assert_eq!(rfc1071_checksum(&sample), 0x220D);

        // Odd-length checksum verification
        let odd_with_csum = {
            let mut b = [0x12, 0x34, 0x00, 0x00, 0xAB];
            let c = rfc1071_checksum(&b);
            b[2..4].copy_from_slice(&c.to_be_bytes());
            b
        };
        assert!(verify_rfc1071_checksum(&odd_with_csum));

        // Ethernet truncation check
        assert_eq!(EthHdr::parse(&[0u8; 13]), Err(NetProtoError::BufferTooShort));

        // ARP invalid htype check
        let mut bad_arp = ArpPacket::request([1; 6], [10, 0, 0, 1], [10, 0, 0, 2]).to_bytes();
        bad_arp[1] = 9;
        assert_eq!(
            ArpPacket::parse(&bad_arp),
            Err(NetProtoError::InvalidHardwareOrProtoType)
        );

        // IPv4 checksum tamper detection
        let ip = Ipv4Hdr::new([192, 168, 1, 10], [192, 168, 1, 1], IP_PROTO_UDP, 12, 7, 64)
            .expect("valid IPv4 header");
        let mut pkt = [0u8; 32];
        assert_eq!(ip.encode(&mut pkt), Ok(20));
        assert!(Ipv4Hdr::parse(&pkt).is_ok());
        pkt[8] ^= 0x01; // corrupt TTL
        assert_eq!(Ipv4Hdr::parse(&pkt), Err(NetProtoError::InvalidChecksum));

        // ICMP Echo Reply + odd payload + tamper detection
        let rep = IcmpEcho::reply(0x1234, 99);
        let mut icmp_raw = [0u8; 13];
        assert_eq!(rep.encode(b"12345", &mut icmp_raw), Ok(13));
        let (parsed_icmp, data) = IcmpEcho::parse(&icmp_raw).expect("valid ICMP");
        assert_eq!(parsed_icmp.icmp_type, net_proto::ICMP_TYPE_ECHO_REPLY);
        assert_eq!(parsed_icmp.identifier, 0x1234);
        assert_eq!(parsed_icmp.sequence, 99);
        assert_eq!(data, b"12345");
        icmp_raw[12] ^= 0xFF;
        assert_eq!(
            IcmpEcho::parse(&icmp_raw),
            Err(NetProtoError::InvalidChecksum)
        );

        // UDP IPv4 pseudo-header checksum tamper detection (wrong src_ip must fail)
        let udp = UdpHdr::new(12345, 8080, 5).expect("valid UDP");
        let mut udp_raw = [0u8; 16];
        let written = udp
            .encode_ipv4([10, 0, 2, 15], [10, 0, 2, 2], b"hello", &mut udp_raw)
            .expect("encode UDP");
        assert_eq!(written, 13);
        let (parsed_udp, payload) =
            UdpHdr::parse_and_verify_ipv4([10, 0, 2, 15], [10, 0, 2, 2], &udp_raw[..written])
                .expect("verify UDP");
        assert_eq!(parsed_udp.dst_port, 8080);
        assert_eq!(payload, b"hello");
        assert_eq!(
            UdpHdr::parse_and_verify_ipv4([10, 0, 2, 99], [10, 0, 2, 2], &udp_raw[..written]),
            Err(NetProtoError::InvalidChecksum)
        );
    }

    #[test]
    fn test_elf64_dual_arch_wx_and_overlap_checks() {
        // Valid x86_64 ET_EXEC
        let x86 = build_synthetic_elf64(
            ElfArch::X86_64,
            ET_EXEC,
            0x40_1000,
            &[
                (PF_R | PF_X, 0x40_1000, &[0x90; 32]),
                (PF_R | PF_W, 0x40_2000, &[0x42; 16]),
            ],
        );
        let s = parse_elf64(&x86).expect("valid x86_64 elf");
        assert_eq!(s.arch, ElfArch::X86_64);
        assert_eq!(s.arch.to_arch_kind(), ArchKind::X86_64);
        assert_eq!(s.lowest_vaddr, 0x40_1000);
        assert_eq!(s.highest_vaddr, 0x40_2010);
        assert!(s.entry_in_executable_segment());

        // Valid aarch64 ET_DYN
        let arm = build_synthetic_elf64(
            ElfArch::Aarch64,
            ET_DYN,
            0x2000,
            &[
                (PF_R | PF_X, 0x2000, &[0xC0, 0x03, 0x5F, 0xD6]),
                (PF_R, 0x3000, b"rodata"),
            ],
        );
        let s_arm = parse_elf64(&arm).expect("valid aarch64 elf");
        assert_eq!(s_arm.arch, ElfArch::Aarch64);
        assert_eq!(s_arm.arch.to_arch_kind(), ArchKind::Aarch64);
        assert!(s_arm.is_pie_or_dyn());
        assert_eq!(
            s_arm.load_segments[0].page_perms(true),
            PagePerms::USER_RX
        );

        // Unsupported e_machine (RISC-V = 243) rejected
        let mut bad_arch = x86.clone();
        bad_arch[18..20].copy_from_slice(&243u16.to_le_bytes());
        assert!(parse_elf64(&bad_arch).is_err());

        // W+X segment rejected when strict_wx = true, flagged when strict_wx = false
        let wx = build_synthetic_elf64(
            ElfArch::X86_64,
            ET_EXEC,
            0x40_1000,
            &[(PF_R | PF_W | PF_X, 0x40_1000, &[0x90; 16])],
        );
        assert!(parse_elf64(&wx).is_err());
        let lenient = parse_elf64_with_policy(&wx, false).expect("lenient mode allows inspect");
        assert!(lenient.has_wx_violation);

        // Page-overlapping RX and RW segments rejected under strict_wx = true
        let same_page = build_synthetic_elf64(
            ElfArch::Aarch64,
            ET_EXEC,
            0x40_1000,
            &[
                (PF_R | PF_X, 0x40_1000, &[0x1F, 0x20, 0x03, 0xD5]),
                (PF_R | PF_W, 0x40_1100, &[0xAA; 16]),
            ],
        );
        assert!(parse_elf64(&same_page).is_err());
        assert!(parse_elf64_with_policy(&same_page, false).is_ok());

        // Direct byte-overlapping PT_LOAD segments always rejected
        let byte_overlap = build_synthetic_elf64(
            ElfArch::X86_64,
            ET_EXEC,
            0x40_1000,
            &[
                (PF_R | PF_X, 0x40_1000, &[0x90; 64]),
                (PF_R, 0x40_1020, &[0x00; 64]),
            ],
        );
        assert!(parse_elf64(&byte_overlap).is_err());
        assert!(parse_elf64_with_policy(&byte_overlap, false).is_err());

        // Executable PT_GNU_STACK rejected under strict_wx = true
        let mut exec_stack = build_synthetic_elf64(
            ElfArch::X86_64,
            ET_EXEC,
            0x40_1000,
            &[
                (PF_R | PF_X, 0x40_1000, &[0xC3; 8]),
                (PF_R | PF_W | PF_X, 0, &[0u8; 0]),
            ],
        );
        let ph2 = elf_header::ELF64_EHDR_SIZE + elf_header::ELF64_PHDR_SIZE;
        exec_stack[ph2..ph2 + 4].copy_from_slice(&PT_GNU_STACK.to_le_bytes());
        assert!(parse_elf64(&exec_stack).is_err());
        assert!(parse_elf64_with_policy(&exec_stack, false)
            .expect("lenient gnu stack")
            .has_wx_violation);
    }

    #[test]
    fn test_tar_vfs_roundtrip_long_prefix_and_integrity() {
        let long_path = "usr/share/wmos/initramfs/cross-arch/deeply/nested/configuration/directory/bundle/assets/system/manifest/default_boot_profile.conf";
        assert!(long_path.len() > tar_vfs::USTAR_NAME_MAX);

        let exact_block = vec![0x5Au8; 512];
        let archive = build_ustar_archive(&[
            TarInput::directory("etc"),
            TarInput::file("etc/os-release", b"NAME=WMOS\nARCH=dual\n"),
            TarInput::file("bin/exact512.bin", &exact_block),
            TarInput::file(long_path, b"boot=dual-arch\n"),
        ])
        .expect("build tar");

        // Must be an exact multiple of 512 bytes.
        assert_eq!(archive.len() % tar_vfs::TAR_BLOCK_SIZE, 0);

        let entries = parse_ustar_archive(&archive).expect("parse tar");
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].kind, TarEntryKind::Directory);
        assert_eq!(entries[1].mode, 0o644);
        assert_eq!(entries[2].data.len(), 512);
        assert_eq!(entries[2].data, exact_block.as_slice());
        assert_eq!(entries[3].full_path(), long_path);
        assert!(!entries[3].prefix.is_empty());
        assert!(entries[3].is_safe_relative_path());

        // Zero-copy lookup with normalized leading paths
        assert_eq!(
            lookup_file(&archive, "/etc/os-release"),
            Ok(Some(b"NAME=WMOS\nARCH=dual\n".as_slice()))
        );
        assert_eq!(
            lookup_file(&archive, "./bin/exact512.bin"),
            Ok(Some(exact_block.as_slice()))
        );
        assert_eq!(
            lookup_file(&archive, long_path),
            Ok(Some(b"boot=dual-arch\n".as_slice()))
        );
        assert_eq!(lookup_file(&archive, "etc"), Ok(None)); // directory is not returned by lookup_file
        assert_eq!(lookup_file(&archive, "missing.txt"), Ok(None));

        // Header checksum tamper detection
        let mut tampered = archive.clone();
        tampered[0] ^= 0x01;
        assert_eq!(
            parse_ustar_archive(&tampered),
            Err(TarError::InvalidChecksum)
        );
        assert_eq!(
            lookup_file(&tampered, "etc/os-release"),
            Err(TarError::InvalidChecksum)
        );

        // Truncated archive rejected
        assert_eq!(
            parse_ustar_archive(&archive[..100]),
            Err(TarError::TruncatedArchive)
        );

        // Exact max USTAR length (155 prefix + '/' + 100 name = 256 bytes) succeeds, 257 fails
        let mut max_path = alloc::string::String::new();
        for _ in 0..tar_vfs::USTAR_PREFIX_MAX {
            max_path.push('a');
        }
        max_path.push('/');
        for _ in 0..tar_vfs::USTAR_NAME_MAX {
            max_path.push('b');
        }
        assert_eq!(max_path.len(), 256);
        let max_tar =
            build_ustar_archive(&[TarInput::file(&max_path, b"max")]).expect("256-byte path");
        assert_eq!(lookup_file(&max_tar, &max_path), Ok(Some(b"max".as_slice())));

        let mut too_long = max_path;
        too_long.push('c');
        assert_eq!(
            build_ustar_archive(&[TarInput::file(&too_long, b"x")]),
            Err(TarError::PathTooLong)
        );
    }
}
