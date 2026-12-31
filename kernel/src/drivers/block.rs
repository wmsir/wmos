//! Unified commercial block storage layer spanning SATA AHCI, PCIe NVMe 1.4, and VirtIO 1.0 Block.
//!
//! Probes all attached controllers independently, auto-detects which bus holds the GPT/FAT32
//! system partition (enabling seamless bare-metal, workstation NVMe, and Cloud/KVM VirtIO boot),
//! and provides bus-targeted DMA verification (`blktest`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::drivers::{ahci, nvme, virtio_blk, xhci};

/// Hardware storage transport bus.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BlockBus {
    Ahci,
    Ahci1,
    Ahci2,
    Ahci3,
    Nvme,
    VirtioBlk,
    Usb,
}

impl BlockBus {
    /// Returns the short canonical bus identifier.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ahci => "ahci",
            Self::Ahci1 => "ahci1",
            Self::Ahci2 => "ahci2",
            Self::Ahci3 => "ahci3",
            Self::Nvme => "nvme",
            Self::VirtioBlk => "virtio-blk",
            Self::Usb => "usb",
        }
    }

    /// Returns the 0-based AHCI slot index (`0..4`) if this bus is an AHCI SATA drive.
    #[allow(dead_code)]
    pub const fn ahci_slot(self) -> Option<usize> {
        match self {
            Self::Ahci => Some(0),
            Self::Ahci1 => Some(1),
            Self::Ahci2 => Some(2),
            Self::Ahci3 => Some(3),
            _ => None,
        }
    }

    /// Maps a 0-based AHCI slot index (`0..4`) to its canonical [`BlockBus`] variant.
    pub const fn from_ahci_slot(slot: usize) -> Option<Self> {
        match slot {
            0 => Some(Self::Ahci),
            1 => Some(Self::Ahci1),
            2 => Some(Self::Ahci2),
            3 => Some(Self::Ahci3),
            _ => None,
        }
    }
}

/// Discovered block disk metadata across AHCI, NVMe, and VirtIO-Blk.
#[derive(Clone, Copy)]
pub struct BlockDisk {
    pub bus: BlockBus,
    pub sectors: u64,
    pub lba_bytes: u32,
    pub model: [u8; 40],
    pub has_fat32: bool,
}

impl BlockDisk {
    /// Returns the trimmed ASCII model name.
    pub fn model_str(&self) -> &str {
        core::str::from_utf8(&self.model)
            .unwrap_or("Block Disk")
            .trim_end()
    }
}

/// Boot initialization summary across all three storage controllers.
pub struct BlockInitReport {
    pub ahci: Option<ahci::DiskInfo>,
    pub nvme: Option<nvme::NvmeDiskInfo>,
    pub virtio: Option<virtio_blk::VirtioBlkInfo>,
}

struct BlockState {
    disks: Vec<BlockDisk>,
    active_bus: Option<BlockBus>,
}

struct BlockLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<BlockState>>,
}

unsafe impl Sync for BlockLock {}

static BLOCK: BlockLock = BlockLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct IrqGuard<'a> {
    lock: &'a BlockLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a BlockLock) -> Self {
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

    #[inline]
    fn inner_mut(&mut self) -> &mut Option<BlockState> {
        unsafe { &mut *self.lock.inner.get() }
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

fn copy_model_str(src: &str) -> [u8; 40] {
    let mut out = [b' '; 40];
    let bytes = src.as_bytes();
    let n = bytes.len().min(40);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

fn probe_has_gpt_or_fat32(bus: BlockBus) -> bool {
    let mut sec = [0u8; 512];
    if read_bus_sectors(bus, 1, 1, &mut sec).is_ok() && &sec[0..8] == b"EFI PART" {
        return true;
    }
    if read_bus_sectors(bus, 0, 1, &mut sec).is_ok() && sec[510] == 0x55 && sec[511] == 0xAA {
        if &sec[82..87] == b"FAT32" {
            return true;
        }
        for p in 0..4usize {
            let off = 446 + p * 16;
            let ptype = sec[off + 4];
            if matches!(ptype, 0x0B | 0x0C | 0x0E) {
                let start_lba = u32::from_le_bytes([
                    sec[off + 8],
                    sec[off + 9],
                    sec[off + 10],
                    sec[off + 11],
                ]) as u64;
                if start_lba > 0 {
                    let mut psec = [0u8; 512];
                    if read_bus_sectors(bus, start_lba, 1, &mut psec).is_ok()
                        && &psec[82..87] == b"FAT32"
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Registers an enumerated xHCI USB 3.0 Mass Storage drive into the unified block device list.
pub fn register_usb_disk() -> Option<BlockDisk> {
    let u = xhci::usb_storage_info()?;
    let has_fat32 = probe_has_gpt_or_fat32(BlockBus::Usb);
    let disk = BlockDisk {
        bus: BlockBus::Usb,
        sectors: u.sectors,
        lba_bytes: u.lba_bytes,
        model: u.model,
        has_fat32,
    };
    let mut guard = IrqGuard::acquire(&BLOCK);
    if let Some(st) = guard.inner_mut().as_mut() {
        st.disks.retain(|d| d.bus != BlockBus::Usb);
        st.disks.push(disk);
    }
    Some(disk)
}

/// Probes AHCI, NVMe 1.4, and VirtIO 1.0 Block controllers and selects the active FAT32 system disk.
pub fn init_all() -> BlockInitReport {
    let ahci_info = ahci::init();
    let nvme_info = nvme::init();
    let virtio_info = virtio_blk::init();

    let mut disks = Vec::new();
    let ahci_count = ahci::disk_count();
    for slot in 0..ahci_count {
        if let (Some(bus), Some(d)) = (BlockBus::from_ahci_slot(slot), ahci::disk_info_at(slot)) {
            let has_fat32 = probe_has_gpt_or_fat32(bus);
            disks.push(BlockDisk {
                bus,
                sectors: d.sectors,
                lba_bytes: 512,
                model: d.model,
                has_fat32,
            });
        }
    }
    if let Some(d) = nvme_info {
        let has_fat32 = probe_has_gpt_or_fat32(BlockBus::Nvme);
        disks.push(BlockDisk {
            bus: BlockBus::Nvme,
            sectors: d.sectors,
            lba_bytes: d.lba_bytes,
            model: d.model,
            has_fat32,
        });
    }
    if let Some(d) = virtio_info {
        let has_fat32 = probe_has_gpt_or_fat32(BlockBus::VirtioBlk);
        let label = format!("VirtIO-Blk PCI ({:#06x})", d.device_id);
        disks.push(BlockDisk {
            bus: BlockBus::VirtioBlk,
            sectors: d.sectors,
            lba_bytes: 512,
            model: copy_model_str(&label),
            has_fat32,
        });
    }

    // Prefer the first controller holding a valid GPT/FAT32 volume (AHCI -> NVMe -> VirtIO-Blk).
    let active_bus = disks
        .iter()
        .find(|d| d.has_fat32)
        .or_else(|| disks.first())
        .map(|d| d.bus);

    let mut guard = IrqGuard::acquire(&BLOCK);
    *guard.inner_mut() = Some(BlockState { disks, active_bus });

    BlockInitReport {
        ahci: ahci_info,
        nvme: nvme_info,
        virtio: virtio_info,
    }
}

/// Returns all initialized block disks across AHCI, NVMe, and VirtIO-Blk.
pub fn list_disks() -> Vec<BlockDisk> {
    let mut guard = IrqGuard::acquire(&BLOCK);
    guard
        .inner_mut()
        .as_ref()
        .map(|s| s.disks.clone())
        .unwrap_or_default()
}

/// Returns the active primary block disk used for `/disk` FAT32 mounting.
pub fn active_disk() -> Option<BlockDisk> {
    let mut guard = IrqGuard::acquire(&BLOCK);
    let st = guard.inner_mut().as_ref()?;
    let bus = st.active_bus?;
    st.disks.iter().copied().find(|d| d.bus == bus)
}

/// Returns the active primary storage bus name (`"ahci"`, `"nvme"`, `"virtio-blk"`, or `"none"`).
pub fn active_bus_name() -> &'static str {
    active_disk().map(|d| d.bus.name()).unwrap_or("none")
}

/// Reads sectors directly from a specific storage bus.
pub fn read_bus_sectors(
    bus: BlockBus,
    lba: u64,
    count: u16,
    buf: &mut [u8],
) -> Result<(), &'static str> {
    match bus {
        BlockBus::Ahci => ahci::read_sectors(lba, count, buf),
        BlockBus::Ahci1 => ahci::read_sectors_at(1, lba, count, buf),
        BlockBus::Ahci2 => ahci::read_sectors_at(2, lba, count, buf),
        BlockBus::Ahci3 => ahci::read_sectors_at(3, lba, count, buf),
        BlockBus::Nvme => nvme::read_sectors(lba, count, buf),
        BlockBus::VirtioBlk => virtio_blk::read_sectors(lba, count, buf),
        BlockBus::Usb => xhci::usb_read_sectors(lba, count, buf),
    }
}

/// Writes sectors directly to a specific storage bus.
pub fn write_bus_sectors(
    bus: BlockBus,
    lba: u64,
    count: u16,
    buf: &[u8],
) -> Result<(), &'static str> {
    match bus {
        BlockBus::Ahci => ahci::write_sectors(lba, count, buf),
        BlockBus::Ahci1 => ahci::write_sectors_at(1, lba, count, buf),
        BlockBus::Ahci2 => ahci::write_sectors_at(2, lba, count, buf),
        BlockBus::Ahci3 => ahci::write_sectors_at(3, lba, count, buf),
        BlockBus::Nvme => nvme::write_sectors(lba, count, buf),
        BlockBus::VirtioBlk => virtio_blk::write_sectors(lba, count, buf),
        BlockBus::Usb => xhci::usb_write_sectors(lba, count, buf),
    }
}

/// Reads `count` 512-byte sectors from the active primary block disk.
#[allow(dead_code)]
pub fn read_sectors(lba: u64, count: u16, buf: &mut [u8]) -> Result<(), &'static str> {
    let bus = active_disk().ok_or("No active block storage device")?.bus;
    read_bus_sectors(bus, lba, count, buf)
}

/// Writes `count` 512-byte sectors to the active primary block disk.
#[allow(dead_code)]
pub fn write_sectors(lba: u64, count: u16, buf: &[u8]) -> Result<(), &'static str> {
    let bus = active_disk().ok_or("No active block storage device")?.bus;
    write_bus_sectors(bus, lba, count, buf)
}

/// Executes a hardware DMA self-test on `bus`:
/// - Non-FAT32 scratch disks: full write -> flush -> read-back bit-exact verify -> restore at LBA 16.
/// - Mounted GPT/FAT32 disks: non-destructive read verification of LBA 0 and LBA 1.
pub fn test_bus(bus: BlockBus) -> Result<String, &'static str> {
    let disk = list_disks()
        .into_iter()
        .find(|d| d.bus == bus)
        .ok_or("Requested storage controller is not attached")?;

    if disk.has_fat32 {
        let mut s0 = [0u8; 512];
        let mut s1 = [0u8; 512];
        read_bus_sectors(bus, 0, 1, &mut s0)?;
        read_bus_sectors(bus, 1, 1, &mut s1)?;
        let gpt = &s1[0..8] == b"EFI PART";
        return Ok(format!(
            "bus={} model={} sectors={} mode=read-verify gpt={}",
            bus.name(),
            disk.model_str(),
            disk.sectors,
            gpt
        ));
    }

    if disk.sectors <= 32 {
        return Err("Scratch disk too small for LBA 16 DMA verification");
    }

    let test_lba = 16u64;
    let mut orig = [0u8; 512];
    read_bus_sectors(bus, test_lba, 1, &mut orig)?;

    let mut pattern = [0u8; 512];
    let tag = b"WMOS-BLKTEST-V19";
    pattern[..tag.len()].copy_from_slice(tag);
    let bus_tag = bus.name().as_bytes();
    pattern[16..16 + bus_tag.len()].copy_from_slice(bus_tag);
    for i in 32..512 {
        pattern[i] = ((i as u8).wrapping_mul(37)).wrapping_add(0x5A);
    }

    write_bus_sectors(bus, test_lba, 1, &pattern)?;

    let mut verify = [0u8; 512];
    read_bus_sectors(bus, test_lba, 1, &mut verify)?;

    // Always restore original sector contents before returning.
    let restore_res = write_bus_sectors(bus, test_lba, 1, &orig);
    if verify != pattern {
        return Err("DMA read-back mismatch on scratch sector LBA 16");
    }
    restore_res?;

    Ok(format!(
        "bus={} model={} sectors={} lba=16 rw_verify=512B_exact restored=true",
        bus.name(),
        disk.model_str(),
        disk.sectors
    ))
}
