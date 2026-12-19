//! PCIe Capability List Scanner + MSI (`0x05`) / MSI-X (`0x11`) Interrupt Matrix (`drivers/msix.rs`).
//!
//! Walks real PCI/PCIe capability pointer chains starting at configuration offset `0x34`
//! (guarded to [`MAX_CAP_HOPS`] = 48 hops and a 64-bit visited bitmap against firmware loops),
//! decodes MSI (`0x05`), PCIe (`0x10`), and MSI-X (`0x11`) capabilities, manages an atomic
//! x86_64 interrupt vector allocator (`0x50..=0xDF`), and encodes standard x86_64 LAPIC
//! MSI/MSI-X address & data payloads plus 16-byte MSI-X MMIO table entries.

use alloc::vec::Vec;
use core::mem::size_of;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::drivers::pci::{self, PciDevice};

/// PCI Capability ID for Message Signaled Interrupts (MSI).
#[allow(dead_code)]
pub const CAP_ID_MSI: u8 = 0x05;

/// PCI Capability ID for PCI Express.
#[allow(dead_code)]
pub const CAP_ID_PCIE: u8 = 0x10;

/// PCI Capability ID for Extended Message Signaled Interrupts (MSI-X).
#[allow(dead_code)]
pub const CAP_ID_MSIX: u8 = 0x11;

/// Maximum PCI capability hops within a 256-byte configuration space `(256 - 64) / 4`.
#[allow(dead_code)]
pub const MAX_CAP_HOPS: usize = 48;

/// Standard x86_64 xAPIC MSI target physical base address (`0xFEE0_0000`).
#[allow(dead_code)]
pub const LAPIC_MSI_ADDR_BASE: u64 = 0xFEE0_0000;

/// Fixed delivery mode bitfield (`000b << 8`) in x86_64 MSI Message Data.
#[allow(dead_code)]
pub const MSI_DELIVERY_FIXED: u32 = 0 << 8;

/// Edge-triggered bitfield (`0 << 15`) in x86_64 MSI Message Data.
#[allow(dead_code)]
pub const MSI_TRIGGER_EDGE: u32 = 0 << 15;

/// Vector Control Mask bit (`bit 0`) in a 16-byte MSI-X table entry.
#[allow(dead_code)]
pub const MSIX_VECTOR_CTRL_MASK: u32 = 1 << 0;

/// First dynamically allocatable x86_64 IDT vector reserved for PCIe MSI/MSI-X devices.
#[allow(dead_code)]
pub const MSI_VECTOR_BASE: u8 = 0x50;

/// Last dynamically allocatable x86_64 IDT vector reserved for PCIe MSI/MSI-X devices.
#[allow(dead_code)]
pub const MSI_VECTOR_END: u8 = 0xDF;

/// Total allocatable MSI/MSI-X IDT vectors (`0x50..=0xDF` = 144 vectors).
#[allow(dead_code)]
pub const MSI_VECTOR_COUNT: usize = (MSI_VECTOR_END - MSI_VECTOR_BASE) as usize + 1;

const PCI_STATUS_CAP_LIST: u16 = 0x0010;

/// Decoded PCI MSI (`0x05`) capability descriptor.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciMsiCap {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub cap_offset: u8,
    pub msg_ctrl: u16,
    pub enabled: bool,
    pub is_64bit: bool,
    pub per_vector_masking: bool,
    pub max_vectors: u8,
    pub enabled_vectors: u8,
    pub msg_addr: u64,
    pub msg_data: u16,
}

/// Decoded PCI MSI-X (`0x11`) capability descriptor.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciMsixCap {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub cap_offset: u8,
    pub msg_ctrl: u16,
    pub table_size: u16,
    pub enabled: bool,
    pub function_mask: bool,
    pub table_bir: u8,
    pub table_offset: u32,
    pub pba_bir: u8,
    pub pba_offset: u32,
}

/// Decoded PCI Express (`0x10`) capability header summary.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciPcieCap {
    pub cap_offset: u8,
    pub version: u8,
    pub device_port_type: u8,
    pub slot_implemented: bool,
}

/// Aggregate result of walking a single PCI function's capability pointer chain.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciCapabilityScan {
    pub msi: Option<PciMsiCap>,
    pub msix: Option<PciMsixCap>,
    pub pcie: Option<PciPcieCap>,
    pub cap_count: u8,
    pub loop_detected: bool,
}

/// Encoded x86_64 LAPIC MSI / MSI-X message address and data payload.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MsiVectorMsg {
    pub addr: u64,
    pub data: u32,
}

/// Standard 16-byte PCIe MSI-X MMIO table entry (PCI Local Bus 3.0 / PCIe Base Spec).
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MsixTableEntry {
    pub msg_addr_lo: u32,
    pub msg_addr_hi: u32,
    pub msg_data: u32,
    pub vector_ctrl: u32,
}

impl MsixTableEntry {
    /// Constructs a 16-byte MSI-X table entry from an encoded LAPIC message and mask state.
    #[allow(dead_code)]
    pub const fn from_msg(msg: MsiVectorMsg, masked: bool) -> Self {
        Self {
            msg_addr_lo: (msg.addr & 0xFFFF_FFFF) as u32,
            msg_addr_hi: (msg.addr >> 32) as u32,
            msg_data: msg.data,
            vector_ctrl: if masked { MSIX_VECTOR_CTRL_MASK } else { 0 },
        }
    }

    /// Reconstructs the 64-bit message address from `msg_addr_lo` and `msg_addr_hi`.
    #[allow(dead_code)]
    pub const fn msg_addr(&self) -> u64 {
        ((self.msg_addr_hi as u64) << 32) | (self.msg_addr_lo as u64)
    }

    /// Returns `true` when this MSI-X table entry is masked (`vector_ctrl & 1 != 0`).
    #[allow(dead_code)]
    pub const fn is_masked(&self) -> bool {
        (self.vector_ctrl & MSIX_VECTOR_CTRL_MASK) != 0
    }

    /// Updates the per-entry mask bit while preserving upper reserved bits.
    #[allow(dead_code)]
    pub fn set_masked(&mut self, masked: bool) {
        if masked {
            self.vector_ctrl |= MSIX_VECTOR_CTRL_MASK;
        } else {
            self.vector_ctrl &= !MSIX_VECTOR_CTRL_MASK;
        }
    }
}

/// Lock-free atomic bitmap allocator for x86_64 MSI/MSI-X vectors (`0x50..=0xDF`).
#[allow(dead_code)]
pub struct MsiVectorPool {
    words: [AtomicU64; 3],
}

impl MsiVectorPool {
    /// Creates an empty vector pool with all 144 vectors free.
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            words: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
        }
    }

    /// Allocates the lowest free IDT vector in `MSI_VECTOR_BASE..=MSI_VECTOR_END`.
    #[allow(dead_code)]
    pub fn allocate(&self) -> Option<u8> {
        for (word_idx, word) in self.words.iter().enumerate() {
            let max_bits = if word_idx == 2 {
                MSI_VECTOR_COUNT - 128
            } else {
                64
            };
            loop {
                let cur = word.load(Ordering::Acquire);
                let mut found_bit: Option<usize> = None;
                for bit in 0..max_bits {
                    if (cur & (1u64 << bit)) == 0 {
                        found_bit = Some(bit);
                        break;
                    }
                }
                let Some(bit) = found_bit else {
                    break;
                };
                let next = cur | (1u64 << bit);
                if word
                    .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    let idx = word_idx * 64 + bit;
                    return Some(MSI_VECTOR_BASE + (idx as u8));
                }
            }
        }
        None
    }

    /// Releases a previously allocated vector, returning `true` if it was marked allocated.
    #[allow(dead_code)]
    pub fn free(&self, vector: u8) -> bool {
        if vector < MSI_VECTOR_BASE || vector > MSI_VECTOR_END {
            return false;
        }
        let idx = (vector - MSI_VECTOR_BASE) as usize;
        let word_idx = idx / 64;
        let bit = idx % 64;
        let mask = 1u64 << bit;
        let prev = self.words[word_idx].fetch_and(!mask, Ordering::AcqRel);
        (prev & mask) != 0
    }
}

static GLOBAL_MSI_POOL: MsiVectorPool = MsiVectorPool::new();

/// Allocates a free x86_64 MSI/MSI-X IDT vector from the global kernel pool (`0x50..=0xDF`).
#[allow(dead_code)]
pub fn allocate_vector() -> Option<u8> {
    GLOBAL_MSI_POOL.allocate()
}

/// Returns a previously allocated MSI/MSI-X vector back to the global kernel pool.
#[allow(dead_code)]
pub fn free_vector(vector: u8) -> bool {
    GLOBAL_MSI_POOL.free(vector)
}

/// Encodes a standard x86_64 LAPIC physical-destination edge/fixed MSI/MSI-X message payload.
#[allow(dead_code)]
pub const fn encode_lapic_msi(dest_lapic_id: u8, vector: u8) -> MsiVectorMsg {
    MsiVectorMsg {
        addr: LAPIC_MSI_ADDR_BASE | ((dest_lapic_id as u64) << 12),
        data: (vector as u32) | MSI_DELIVERY_FIXED | MSI_TRIGGER_EDGE,
    }
}

/// Walks a PCI function's capability pointer chain using an injected 32-bit config dword reader.
#[allow(dead_code)]
pub fn scan_capabilities_with<F>(
    bus: u8,
    device: u8,
    function: u8,
    mut read_dword: F,
) -> PciCapabilityScan
where
    F: FnMut(u8) -> u32,
{
    let mut result = PciCapabilityScan {
        msi: None,
        msix: None,
        pcie: None,
        cap_count: 0,
        loop_detected: false,
    };

    let reg00 = read_dword(0x00);
    if (reg00 & 0xFFFF) == 0xFFFF {
        return result;
    }

    let reg04 = read_dword(0x04);
    let status = ((reg04 >> 16) & 0xFFFF) as u16;
    if (status & PCI_STATUS_CAP_LIST) == 0 {
        return result;
    }

    let reg0c = read_dword(0x0C);
    let header_type = ((reg0c >> 16) & 0x7F) as u8;
    if header_type != 0 && header_type != 1 {
        return result;
    }

    let mut ptr = (read_dword(0x34) & 0xFC) as u8;
    let mut visited_dwords = 0u64;

    for _ in 0..MAX_CAP_HOPS {
        if ptr < 0x40 {
            break;
        }
        let bit = 1u64 << (ptr >> 2);
        if (visited_dwords & bit) != 0 {
            result.loop_detected = true;
            break;
        }
        visited_dwords |= bit;
        result.cap_count = result.cap_count.saturating_add(1);

        let hdr = read_dword(ptr);
        let cap_id = (hdr & 0xFF) as u8;
        let next_ptr = (((hdr >> 8) & 0xFF) as u8) & 0xFC;
        let cap_ctrl = ((hdr >> 16) & 0xFFFF) as u16;

        match cap_id {
            CAP_ID_MSI if result.msi.is_none() => {
                let is_64bit = (cap_ctrl & 0x0080) != 0;
                let max_off = if is_64bit { 0xF0 } else { 0xF4 };
                if ptr <= max_off {
                    let addr_lo = read_dword(ptr + 4);
                    let (msg_addr, msg_data) = if is_64bit {
                        let addr_hi = read_dword(ptr + 8);
                        let data = (read_dword(ptr + 12) & 0xFFFF) as u16;
                        (((addr_hi as u64) << 32) | (addr_lo as u64), data)
                    } else {
                        let data = (read_dword(ptr + 8) & 0xFFFF) as u16;
                        (addr_lo as u64, data)
                    };
                    let mmc = ((cap_ctrl >> 1) & 0x07).min(5);
                    let mme = ((cap_ctrl >> 4) & 0x07).min(5);
                    result.msi = Some(PciMsiCap {
                        bus,
                        device,
                        function,
                        cap_offset: ptr,
                        msg_ctrl: cap_ctrl,
                        enabled: (cap_ctrl & 0x0001) != 0,
                        is_64bit,
                        per_vector_masking: (cap_ctrl & 0x0100) != 0,
                        max_vectors: 1u8 << mmc,
                        enabled_vectors: 1u8 << mme,
                        msg_addr,
                        msg_data,
                    });
                }
            }
            CAP_ID_PCIE if result.pcie.is_none() => {
                result.pcie = Some(PciPcieCap {
                    cap_offset: ptr,
                    version: (cap_ctrl & 0x000F) as u8,
                    device_port_type: ((cap_ctrl >> 4) & 0x000F) as u8,
                    slot_implemented: (cap_ctrl & 0x0100) != 0,
                });
            }
            CAP_ID_MSIX if result.msix.is_none() => {
                if ptr <= 0xF4 {
                    let table_reg = read_dword(ptr + 4);
                    let pba_reg = read_dword(ptr + 8);
                    let table_bir = (table_reg & 0x07) as u8;
                    let pba_bir = (pba_reg & 0x07) as u8;
                    if table_bir <= 5 && pba_bir <= 5 {
                        result.msix = Some(PciMsixCap {
                            bus,
                            device,
                            function,
                            cap_offset: ptr,
                            msg_ctrl: cap_ctrl,
                            table_size: (cap_ctrl & 0x07FF) + 1,
                            enabled: (cap_ctrl & 0x8000) != 0,
                            function_mask: (cap_ctrl & 0x4000) != 0,
                            table_bir,
                            table_offset: table_reg & !0x07,
                            pba_bir,
                            pba_offset: pba_reg & !0x07,
                        });
                    }
                }
            }
            _ => {}
        }

        if next_ptr == 0 {
            break;
        }
        if next_ptr == ptr {
            result.loop_detected = true;
            break;
        }
        ptr = next_ptr;
    }

    result
}

/// Scans a 256-byte (64-dword) PCI configuration space snapshot for MSI/MSI-X/PCIe capabilities.
#[allow(dead_code)]
pub fn scan_config_words(
    bus: u8,
    device: u8,
    function: u8,
    words: &[u32; 64],
) -> PciCapabilityScan {
    scan_capabilities_with(bus, device, function, |off| {
        words[((off & 0xFC) >> 2) as usize]
    })
}

/// Probes a live enumerated [`PciDevice`] for MSI, MSI-X, and PCIe capabilities via PCI config I/O.
#[allow(dead_code)]
pub fn probe_device_caps(dev: &PciDevice) -> PciCapabilityScan {
    scan_capabilities_with(dev.bus, dev.device, dev.function, |off| {
        pci::read_u32(dev.bus, dev.device, dev.function, off)
    })
}

/// Probes all enumerated live PCI devices and returns every discovered MSI-X (`0x11`) capability.
#[allow(dead_code)]
pub fn probe_all_msix() -> Vec<PciMsixCap> {
    let mut caps = Vec::new();
    for dev in pci::devices() {
        if let Some(msix) = probe_device_caps(&dev).msix {
            caps.push(msix);
        }
    }
    caps
}

/// Probes all enumerated live PCI devices and returns every discovered MSI (`0x05`) capability.
#[allow(dead_code)]
pub fn probe_all_msi() -> Vec<PciMsiCap> {
    let mut caps = Vec::new();
    for dev in pci::devices() {
        if let Some(msi) = probe_device_caps(&dev).msi {
            caps.push(msi);
        }
    }
    caps
}

/// Self-tests PCIe capability scanning, cycle protection, LAPIC MSI encoding, MSI-X table layout,
/// and vector allocation invariants.
#[allow(dead_code)]
pub fn msix_selftest() -> bool {
    // 1. Build a synthetic 256-byte PCIe NVMe/VirtIO function config space:
    //    0x40: PCIe Cap (0x10, v2 Endpoint) -> 0x60: MSI Cap (0x05, 64-bit, 4 vectors) -> 0x80: MSI-X Cap (0x11, 16 vectors)
    let mut cfg = [0u32; 64];
    cfg[0x00 >> 2] = (0x1050u32 << 16) | 0x1AF4; // VirtIO vendor/device
    cfg[0x04 >> 2] = (PCI_STATUS_CAP_LIST as u32) << 16; // Status: Capabilities List present
    cfg[0x0C >> 2] = 0x0000_0000; // Header Type 0
    cfg[0x34 >> 2] = 0x0000_0040; // First capability at 0x40

    // PCIe Capability at 0x40 (next = 0x60, version = 2, type = 0 Endpoint)
    cfg[0x40 >> 2] = (0x0002u32 << 16) | (0x60u32 << 8) | (CAP_ID_PCIE as u32);

    // MSI Capability at 0x60 (next = 0x80, 64-bit + PVM + MMC=2 -> 4 vectors, MME=1 -> 2 vectors, enabled)
    let msi_ctrl: u16 = 0x0001 | (2 << 1) | (1 << 4) | 0x0080 | 0x0100;
    cfg[0x60 >> 2] = ((msi_ctrl as u32) << 16) | (0x80u32 << 8) | (CAP_ID_MSI as u32);
    cfg[0x64 >> 2] = 0xFEE0_2000;
    cfg[0x68 >> 2] = 0x0000_0000;
    cfg[0x6C >> 2] = 0x0000_0050;

    // MSI-X Capability at 0x80 (next = 0x00, table_size = 16 -> N-1 = 15, table at BAR4+0x2000, PBA at BAR4+0x3000)
    let msix_ctrl: u16 = 0x8000 | 15;
    cfg[0x80 >> 2] = ((msix_ctrl as u32) << 16) | (CAP_ID_MSIX as u32);
    cfg[0x84 >> 2] = 0x0000_2000 | 4; // Table offset 0x2000, BIR = BAR4
    cfg[0x88 >> 2] = 0x0000_3000 | 4; // PBA offset 0x3000, BIR = BAR4

    let scan = scan_config_words(0, 4, 0, &cfg);
    if scan.loop_detected || scan.cap_count != 3 {
        return false;
    }

    let Some(pcie) = scan.pcie else {
        return false;
    };
    if pcie.cap_offset != 0x40 || pcie.version != 2 || pcie.device_port_type != 0 {
        return false;
    }

    let Some(msi) = scan.msi else {
        return false;
    };
    if msi.cap_offset != 0x60
        || !msi.enabled
        || !msi.is_64bit
        || !msi.per_vector_masking
        || msi.max_vectors != 4
        || msi.enabled_vectors != 2
        || msi.msg_addr != 0xFEE0_2000
        || msi.msg_data != 0x0050
    {
        return false;
    }

    let Some(msix) = scan.msix else {
        return false;
    };
    if msix.bus != 0
        || msix.device != 4
        || msix.function != 0
        || msix.cap_offset != 0x80
        || !msix.enabled
        || msix.function_mask
        || msix.table_size != 16
        || msix.table_bir != 4
        || msix.table_offset != 0x2000
        || msix.pba_bir != 4
        || msix.pba_offset != 0x3000
    {
        return false;
    }

    // 2. Broken firmware capability cycle (0x40 -> 0x50 -> 0x40) must terminate safely
    let mut cyclic = [0u32; 64];
    cyclic[0x00 >> 2] = 0x1234_8086;
    cyclic[0x04 >> 2] = (PCI_STATUS_CAP_LIST as u32) << 16;
    cyclic[0x34 >> 2] = 0x40;
    cyclic[0x40 >> 2] = (0x50u32 << 8) | 0x01;
    cyclic[0x50 >> 2] = (0x40u32 << 8) | 0x01;
    let cyclic_scan = scan_config_words(0, 5, 0, &cyclic);
    if !cyclic_scan.loop_detected || cyclic_scan.cap_count != 2 {
        return false;
    }

    // 3. x86_64 LAPIC MSI address & data encoding for vector 0x50 on CPU LAPIC ID 2
    let msg = encode_lapic_msi(2, 0x50);
    if msg.addr != 0xFEE0_2000 || msg.data != 0x0000_0050 {
        return false;
    }

    // 4. MSI-X 16-byte MMIO table entry layout and mask bit behavior
    if size_of::<MsixTableEntry>() != 16 {
        return false;
    }
    let mut entry = MsixTableEntry::from_msg(msg, true);
    if entry.msg_addr_lo != 0xFEE0_2000
        || entry.msg_addr_hi != 0
        || entry.msg_addr() != 0xFEE0_2000
        || entry.msg_data != 0x0000_0050
        || !entry.is_masked()
    {
        return false;
    }
    entry.set_masked(false);
    if entry.is_masked() || entry.vector_ctrl != 0 {
        return false;
    }

    // 5. Vector pool allocation & release round-trip
    let pool = MsiVectorPool::new();
    let v0 = pool.allocate();
    let v1 = pool.allocate();
    if v0 != Some(MSI_VECTOR_BASE) || v1 != Some(MSI_VECTOR_BASE + 1) {
        return false;
    }
    if !pool.free(MSI_VECTOR_BASE) || pool.free(MSI_VECTOR_BASE) {
        return false;
    }
    if pool.allocate() != Some(MSI_VECTOR_BASE) {
        return false;
    }

    // 6. Validate any live enumerated PCI devices' MSI-X capability invariants
    for cap in probe_all_msix() {
        if cap.table_size == 0
            || cap.table_size > 2048
            || cap.table_bir > 5
            || cap.pba_bir > 5
            || (cap.table_offset & 0x07) != 0
            || (cap.pba_offset & 0x07) != 0
        {
            return false;
        }
    }

    true
}
