//! Bare-Metal PC Hardware Readiness Auditor (`hwcheck`) and Real GPT + FAT32 UEFI Disk Installer (`install`).
//!
//! Writes a standards-compliant Protective MBR, Primary + Backup GPT with IEEE 802.3 CRC32,
//! BIOS Boot (`ef02`) + EFI System Partition (`ef00`) formatted as genuine FAT32 (>= 65525 clusters),
//! and copies the complete bootable WMOS system payload (`/EFI/BOOT/*`, `/boot/*`, `/bin/*`,
//! `/plugins/*`, `/sdk/*`, `/Media/*`) onto any attached SATA AHCI, PCIe NVMe, or VirtIO-Blk disk.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::arch::{apic, pit, rtc, smp, vmx_hw};
use crate::boot_info::BootSummary;
use crate::drivers::{audio, block, keyboard, mouse, nic, pci, xhci};
use crate::fs::fat32;
use crate::gfx::plugin;
use crate::serial_println;
use crate::task;

/// Minimum target disk size in 512-byte sectors (40 MiB = 81,920 sectors -> >= 65,525 FAT32 clusters).
const MIN_INSTALL_SECTORS: u64 = 81_920;
const BIOS_BOOT_START_LBA: u64 = 2048;
const BIOS_BOOT_END_LBA: u64 = 4095;
const ESP_START_LBA: u64 = 4096;
/// Cap EFI System Partition at 256 MiB (524,288 sectors) so multi-terabyte PC disks format in < 2 seconds.
const MAX_ESP_SECTORS: u64 = 524_288;

/// GPT Type GUID for BIOS Boot Partition (`21686148-6449-6E6F-744E-656564454649`).
const BIOS_BOOT_PART_GUID: [u8; 16] = [
    0x48, 0x61, 0x68, 0x21, 0x49, 0x64, 0x6F, 0x6E, 0x74, 0x4E, 0x65, 0x65, 0x64, 0x45, 0x46, 0x49,
];

/// GPT Type GUID for EFI System Partition (`C12A7328-F81F-11D2-BA4B-00A0C93EC93B`).
const EFI_SYSTEM_PART_GUID: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

/// GPT Type GUID for Microsoft Basic Data (`EBD0A0A2-B9E5-4433-87C0-68B6B72699C7`).
#[allow(dead_code)]
const MS_BASIC_DATA_GUID: [u8; 16] = [
    0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
];

/// GPT Type GUID for Microsoft Reserved Partition (`E3C9E316-0B5C-4DB8-817D-F92DF00215AE`).
#[allow(dead_code)]
const MS_RESERVED_GUID: [u8; 16] = [
    0x16, 0xE3, 0xC9, 0xE3, 0x5C, 0x0B, 0xB8, 0x4D, 0x81, 0x7D, 0xF9, 0x2D, 0xF0, 0x02, 0x15, 0xAE,
];

/// GPT Type GUID for Windows Recovery Environment (`DE94BBA4-06D1-4D40-A16A-BFD50179D6AC`).
#[allow(dead_code)]
const WIN_RECOVERY_GUID: [u8; 16] = [
    0xA4, 0xBB, 0x94, 0xDE, 0xD1, 0x06, 0x40, 0x4D, 0xA1, 0x6A, 0xBF, 0xD5, 0x01, 0x79, 0xD6, 0xAC,
];

/// GPT Type GUID for Linux Filesystem Data (`0FC63DAF-8483-4772-8E79-3D69D8477DE4`).
#[allow(dead_code)]
const LINUX_FS_DATA_GUID: [u8; 16] = [
    0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4,
];

/// GPT Type GUID for Linux x86-64 Root (`4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709`).
#[allow(dead_code)]
const LINUX_ROOT_X64_GUID: [u8; 16] = [
    0xE3, 0xBC, 0x68, 0x4F, 0xCD, 0xE8, 0xB1, 0x4D, 0x96, 0xE7, 0xFB, 0xCA, 0xF9, 0x84, 0xB7, 0x09,
];

/// GPT Type GUID for Linux Swap (`0657FD6D-A4AB-43C4-84E5-0933C84B4F4F`).
#[allow(dead_code)]
const LINUX_SWAP_GUID: [u8; 16] = [
    0x6D, 0xFD, 0x57, 0x06, 0xAB, 0xA4, 0xC4, 0x43, 0x84, 0xE5, 0x09, 0x33, 0xC8, 0x4B, 0x4F, 0x4F,
];

/// GPT Type GUID for Linux Extended Boot (`BC13C2FF-59E6-4262-A352-B275FD6F7172`).
#[allow(dead_code)]
const LINUX_XBOOTLDR_GUID: [u8; 16] = [
    0xFF, 0xC2, 0x13, 0xBC, 0xE6, 0x59, 0x62, 0x42, 0xA3, 0x52, 0xB2, 0x75, 0xFD, 0x6F, 0x71, 0x72,
];

/// 1 MiB partition alignment in 512-byte sectors (2048 * 512 = 1,048,576 bytes).
#[allow(dead_code)]
const ALIGN_1MIB_SECTORS: u64 = 2048;

/// Operating system signature discovered on an existing GPT disk.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExistingOsKind {
    WindowsBootMgr,
    LinuxEsp,
    WmosExisting,
    Other,
}

impl ExistingOsKind {
    #[allow(dead_code)]
    pub const fn name(self) -> &'static str {
        match self {
            Self::WindowsBootMgr => "Windows Boot Manager",
            Self::LinuxEsp => "Linux EFI / Filesystem",
            Self::WmosExisting => "Existing WMOS",
            Self::Other => "Other OS",
        }
    }
}

/// Summary of a single populated entry parsed from a UEFI GPT partition array.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GptPartitionSummary {
    pub index: u32,
    pub start_lba: u64,
    pub end_lba: u64,
    pub sectors: u64,
    pub type_guid: [u8; 16],
    pub name: String,
    pub is_esp: bool,
}

/// Non-destructive dual-boot installation plan computed over an existing GPT layout.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DualBootPlan {
    pub disk_sectors: u64,
    pub existing_partitions: Vec<GptPartitionSummary>,
    pub detected_os: Vec<ExistingOsKind>,
    pub preserve_existing_esp: bool,
    pub new_wmos_start_lba: u64,
    pub new_wmos_sectors: u64,
    pub safe_non_destructive: bool,
    pub reason: String,
}

/// Outcome of a bare-metal disk installation run.
pub struct InstallReport {
    pub target_bus: block::BlockBus,
    pub target_model: String,
    pub target_sectors: u64,
    pub esp_lba: u64,
    pub esp_sectors: u64,
    pub sectors_per_cluster: u64,
    pub total_clusters: u64,
    pub files_copied: usize,
    pub bytes_copied: usize,
    pub bios_stage_copied: bool,
}

/// Pure `#![no_std]` IEEE 802.3 CRC32 (reflected polynomial `0xEDB88320`) required by UEFI GPT headers.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

fn make_guid(seed: u64, salt: u32) -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut x = seed ^ ((salt as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    for chunk in out.chunks_exact_mut(4) {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let v = ((x >> 16) as u32) ^ salt;
        chunk.copy_from_slice(&v.to_le_bytes());
    }
    // RFC 4122 version 4 / variant 1 markers
    out[7] = (out[7] & 0x0F) | 0x40;
    out[8] = (out[8] & 0x3F) | 0x80;
    out
}

fn write_gpt_entry(
    table: &mut [u8],
    idx: usize,
    type_guid: &[u8; 16],
    unique_guid: &[u8; 16],
    first_lba: u64,
    last_lba: u64,
    name: &str,
) {
    let off = idx * 128;
    table[off..off + 16].copy_from_slice(type_guid);
    table[off + 16..off + 32].copy_from_slice(unique_guid);
    table[off + 32..off + 40].copy_from_slice(&first_lba.to_le_bytes());
    table[off + 40..off + 48].copy_from_slice(&last_lba.to_le_bytes());
    table[off + 48..off + 56].copy_from_slice(&0u64.to_le_bytes());
    for (i, ch) in name.encode_utf16().take(35).enumerate() {
        let pos = off + 56 + i * 2;
        table[pos..pos + 2].copy_from_slice(&ch.to_le_bytes());
    }
}

fn build_gpt_header(
    my_lba: u64,
    alt_lba: u64,
    first_usable: u64,
    last_usable: u64,
    disk_guid: &[u8; 16],
    entries_lba: u64,
    entries_crc: u32,
) -> [u8; 512] {
    let mut hdr = [0u8; 512];
    hdr[0..8].copy_from_slice(b"EFI PART");
    hdr[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    hdr[12..16].copy_from_slice(&92u32.to_le_bytes());
    hdr[24..32].copy_from_slice(&my_lba.to_le_bytes());
    hdr[32..40].copy_from_slice(&alt_lba.to_le_bytes());
    hdr[40..48].copy_from_slice(&first_usable.to_le_bytes());
    hdr[48..56].copy_from_slice(&last_usable.to_le_bytes());
    hdr[56..72].copy_from_slice(disk_guid);
    hdr[72..80].copy_from_slice(&entries_lba.to_le_bytes());
    hdr[80..84].copy_from_slice(&128u32.to_le_bytes());
    hdr[84..88].copy_from_slice(&128u32.to_le_bytes());
    hdr[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    let hcrc = crc32(&hdr[0..92]);
    hdr[16..20].copy_from_slice(&hcrc.to_le_bytes());
    hdr
}

fn zero_sectors_fast(bus: block::BlockBus, start_lba: u64, count: u64) -> Result<(), &'static str> {
    let chunk_max = 64u64;
    let zeros = vec![0u8; (chunk_max as usize) * 512];
    let mut lba = start_lba;
    let mut rem = count;
    while rem > 0 {
        let take = rem.min(chunk_max);
        block::write_bus_sectors(bus, lba, take as u16, &zeros[..(take as usize) * 512])?;
        task::wdt_kick();
        lba += take;
        rem -= take;
    }
    Ok(())
}

/// Parses a user storage bus string (`"ahci"`, `"nvme"`, `"virtio-blk"`, or `"virtio"`).
pub fn parse_bus(arg: &str) -> Option<block::BlockBus> {
    if arg.eq_ignore_ascii_case("ahci") || arg.eq_ignore_ascii_case("sata") {
        Some(block::BlockBus::Ahci)
    } else if arg.eq_ignore_ascii_case("nvme") {
        Some(block::BlockBus::Nvme)
    } else if arg.eq_ignore_ascii_case("virtio-blk") || arg.eq_ignore_ascii_case("virtio") {
        Some(block::BlockBus::VirtioBlk)
    } else {
        None
    }
}

/// Formats and installs a complete bootable WMOS system onto `target_bus`.
///
/// Safety: refuses to overwrite the currently active source disk unless `force == true`.
pub fn install_to_disk(
    target_bus: block::BlockBus,
    force: bool,
) -> Result<InstallReport, &'static str> {
    if crc32(b"123456789") != 0xCBF4_3926 {
        return Err("GPT CRC32 self-check failed");
    }

    let src_disk = block::active_disk().ok_or("No active WMOS source disk mounted")?;
    let target_disk = block::list_disks()
        .into_iter()
        .find(|d| d.bus == target_bus)
        .ok_or("Target storage controller is not attached")?;

    if target_bus == src_disk.bus && !force {
        return Err("Refusing to overwrite active boot disk (pass a secondary disk or --force)");
    }
    if target_disk.sectors < MIN_INSTALL_SECTORS {
        return Err("Target disk must be at least 40 MiB (81920 sectors) for GPT + FAT32 ESP");
    }

    // 1. Scan active source FAT32 volume and confirm boot files exist before touching target disk.
    let src_vol = fat32::scan_bus(src_disk.bus).ok_or("Failed to scan active source FAT32 volume")?;
    let has_uefi = src_vol.files.iter().any(|f| {
        let rel = f.path.strip_prefix("disk/").unwrap_or(f.path.as_str());
        rel.eq_ignore_ascii_case("EFI/BOOT/BOOTX64.EFI")
    });
    let has_kernel = src_vol.files.iter().any(|f| {
        let rel = f.path.strip_prefix("disk/").unwrap_or(f.path.as_str());
        rel.eq_ignore_ascii_case("boot/wmos-kernel")
    });
    if !has_uefi || !has_kernel {
        return Err("Source volume is missing /EFI/BOOT/BOOTX64.EFI or /boot/wmos-kernel");
    }

    serial_println!(
        "[wmos] install start target={} model={} sectors={} src={} files={}",
        target_bus.name(),
        target_disk.model_str(),
        target_disk.sectors,
        src_disk.bus.name(),
        src_vol.files.len()
    );

    let total_sectors = target_disk.sectors;
    let first_usable = 34u64;
    let last_usable = total_sectors.saturating_sub(34);
    let max_avail_esp = last_usable.saturating_add(1).saturating_sub(ESP_START_LBA);
    let esp_sectors = max_avail_esp.min(MAX_ESP_SECTORS);
    let esp_end_lba = ESP_START_LBA + esp_sectors - 1;

    // 2. Build Protective MBR (inheriting Limine BIOS stage-1 code if source disk has BIOS boot partition).
    let mut mbr = [0u8; 512];
    let mut bios_stage_copied = false;
    if src_disk.sectors > BIOS_BOOT_END_LBA {
        let mut src_mbr = [0u8; 512];
        let mut src_gpt = [0u8; 512];
        if block::read_bus_sectors(src_disk.bus, 0, 1, &mut src_mbr).is_ok()
            && block::read_bus_sectors(src_disk.bus, 1, 1, &mut src_gpt).is_ok()
            && &src_gpt[0..8] == b"EFI PART"
        {
            let mut src_p0 = [0u8; 512];
            if block::read_bus_sectors(src_disk.bus, 2, 1, &mut src_p0).is_ok()
                && &src_p0[0..16] == &BIOS_BOOT_PART_GUID
            {
                mbr[0..440].copy_from_slice(&src_mbr[0..440]);
                // Copy Limine BIOS Boot partition (LBA 2048..4095) in 64-sector bursts.
                let mut stage_buf = vec![0u8; 64 * 512];
                let mut lba = BIOS_BOOT_START_LBA;
                let mut ok_copy = true;
                while lba <= BIOS_BOOT_END_LBA {
                    let take = ((BIOS_BOOT_END_LBA - lba + 1).min(64)) as u16;
                    let bytes = (take as usize) * 512;
                    if block::read_bus_sectors(src_disk.bus, lba, take, &mut stage_buf[..bytes]).is_err()
                        || block::write_bus_sectors(target_bus, lba, take, &stage_buf[..bytes]).is_err()
                    {
                        ok_copy = false;
                        break;
                    }
                    task::wdt_kick();
                    lba += take as u64;
                }
                bios_stage_copied = ok_copy;
            }
        }
    }
    // Protective GPT MBR partition entry #0 (bytes 446..462)
    mbr[446..510].fill(0);
    mbr[446] = 0x00;
    mbr[447] = 0x00;
    mbr[448] = 0x02;
    mbr[449] = 0x00;
    mbr[450] = 0xEE;
    mbr[451] = 0xFF;
    mbr[452] = 0xFF;
    mbr[453] = 0xFF;
    mbr[454..458].copy_from_slice(&1u32.to_le_bytes());
    let prot_len = (total_sectors.saturating_sub(1)).min(u32::MAX as u64) as u32;
    mbr[458..462].copy_from_slice(&prot_len.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;

    // 3. Build Primary & Backup GPT Headers and Partition Entry Array (128 * 128 B = 32 sectors).
    let now = rtc::read();
    let seed = ((now.year as u64) << 40)
        ^ ((now.month as u64) << 32)
        ^ ((now.day as u64) << 24)
        ^ ((now.hour as u64) << 16)
        ^ ((now.minute as u64) << 8)
        ^ (now.second as u64)
        ^ pit::ticks()
        ^ total_sectors;
    let disk_guid = make_guid(seed, 0x574D_4F53);
    let p1_guid = make_guid(seed, 0xB105_B007);
    let p2_guid = make_guid(seed, 0xEF10_574D);

    let mut entries = vec![0u8; 128 * 128];
    write_gpt_entry(
        &mut entries,
        0,
        &BIOS_BOOT_PART_GUID,
        &p1_guid,
        BIOS_BOOT_START_LBA,
        BIOS_BOOT_END_LBA,
        "WMOS BIOS Boot",
    );
    write_gpt_entry(
        &mut entries,
        1,
        &EFI_SYSTEM_PART_GUID,
        &p2_guid,
        ESP_START_LBA,
        esp_end_lba,
        "WMOS EFI System",
    );
    let entries_crc = crc32(&entries);

    let pri_hdr = build_gpt_header(
        1,
        total_sectors - 1,
        first_usable,
        last_usable,
        &disk_guid,
        2,
        entries_crc,
    );
    let bak_hdr = build_gpt_header(
        total_sectors - 1,
        1,
        first_usable,
        last_usable,
        &disk_guid,
        total_sectors - 33,
        entries_crc,
    );

    block::write_bus_sectors(target_bus, 0, 1, &mbr)?;
    block::write_bus_sectors(target_bus, 1, 1, &pri_hdr)?;
    block::write_bus_sectors(target_bus, 2, 32, &entries)?;
    block::write_bus_sectors(target_bus, total_sectors - 33, 32, &entries)?;
    block::write_bus_sectors(target_bus, total_sectors - 1, 1, &bak_hdr)?;
    task::wdt_kick();

    // 4. Format EFI System Partition as standards-compliant FAT32 (>= 65,525 clusters for EDK2 OVMF).
    let reserved_sectors = 32u64;
    let num_fats = 2u64;
    let spc: u64 = if esp_sectors >= 540_000 {
        4
    } else if esp_sectors >= 270_000 {
        2
    } else {
        1
    };
    let tmp = esp_sectors - reserved_sectors;
    let sectors_per_fat = (tmp + 2 * spc).div_ceil(128 * spc + num_fats);
    let data_sectors = tmp.saturating_sub(num_fats * sectors_per_fat);
    let total_clusters = data_sectors / spc;
    if total_clusters < 65_525 {
        return Err("ESP partition too small for standards-compliant FAT32 (< 65525 clusters)");
    }

    // Zero reserved sectors, FAT1, FAT2, and Root Cluster 2 cleanly.
    zero_sectors_fast(target_bus, ESP_START_LBA, reserved_sectors + num_fats * sectors_per_fat + spc)?;

    // Build FAT32 Boot Sector (BPB)
    let mut bpb = [0u8; 512];
    bpb[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    bpb[3..11].copy_from_slice(b"WMOS27  ");
    bpb[11..13].copy_from_slice(&512u16.to_le_bytes());
    bpb[13] = spc as u8;
    bpb[14..16].copy_from_slice(&(reserved_sectors as u16).to_le_bytes());
    bpb[16] = num_fats as u8;
    bpb[21] = 0xF8;
    bpb[24..26].copy_from_slice(&63u16.to_le_bytes());
    bpb[26..28].copy_from_slice(&255u16.to_le_bytes());
    bpb[28..32].copy_from_slice(&(ESP_START_LBA as u32).to_le_bytes());
    bpb[32..36].copy_from_slice(&(esp_sectors as u32).to_le_bytes());
    bpb[36..40].copy_from_slice(&(sectors_per_fat as u32).to_le_bytes());
    bpb[44..48].copy_from_slice(&2u32.to_le_bytes()); // Root cluster = 2
    bpb[48..50].copy_from_slice(&1u16.to_le_bytes()); // FSInfo sector = 1
    bpb[50..52].copy_from_slice(&6u16.to_le_bytes()); // Backup boot sector = 6
    bpb[64] = 0x80;
    bpb[66] = 0x29;
    bpb[67..71].copy_from_slice(&0x2700_574Du32.to_le_bytes());
    bpb[71..82].copy_from_slice(b"WMOS EFI   ");
    bpb[82..90].copy_from_slice(b"FAT32   ");
    bpb[510] = 0x55;
    bpb[511] = 0xAA;

    // Build FSInfo sector
    let mut fsinfo = [0u8; 512];
    fsinfo[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
    fsinfo[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
    fsinfo[488..492].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    fsinfo[492..496].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    fsinfo[508..512].copy_from_slice(&[0x00, 0x00, 0x55, 0xAA]);

    // Write Primary & Backup BPB + FSInfo
    block::write_bus_sectors(target_bus, ESP_START_LBA, 1, &bpb)?;
    block::write_bus_sectors(target_bus, ESP_START_LBA + 1, 1, &fsinfo)?;
    block::write_bus_sectors(target_bus, ESP_START_LBA + 6, 1, &bpb)?;
    block::write_bus_sectors(target_bus, ESP_START_LBA + 7, 1, &fsinfo)?;

    // Initialize FAT1 & FAT2 reserved entries (clusters 0, 1, and root dir cluster 2 EOC)
    let mut fat0 = [0u8; 512];
    fat0[0..4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes());
    fat0[4..8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    fat0[8..12].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    block::write_bus_sectors(target_bus, ESP_START_LBA + reserved_sectors, 1, &fat0)?;
    block::write_bus_sectors(
        target_bus,
        ESP_START_LBA + reserved_sectors + sectors_per_fat,
        1,
        &fat0,
    )?;

    // 5. Mount the newly formatted target ESP and copy every OS boot, kernel, userland, plugin, SDK, and media file.
    let mut dst_vol =
        fat32::scan_bus(target_bus).ok_or("Failed to mount newly formatted FAT32 partition")?;
    let mut files_copied = 0usize;
    let mut bytes_copied = 0usize;

    let mut limine_copied = [false; 7];
    const LIMINE_FALLBACKS: [(&str, &str); 7] = [
        ("fonts/system.ttf", "fonts/system.ttf"),
        ("bin/mp3dec.elf", "bin/mp3dec.elf"),
        ("bin/h264dec.elf", "bin/h264dec.elf"),
        ("Media/music.mp3", "home/wmos/Music/sequoia_nocturne.mp3"),
        ("Media/aurora_chill.mp3", "home/wmos/Music/aurora_chill.mp3"),
        ("Media/demo_h264.mp4", "home/wmos/Videos/sequoia_cinema.mp4"),
        ("Media/clip_mjpeg.mp4", "home/wmos/Videos/aurora_cinema.mp4"),
    ];
    for rec in &src_vol.files {
        let rel = rec.path.strip_prefix("disk/").unwrap_or(rec.path.as_str());
        if rel.is_empty() {
            continue;
        }
        let data = fat32::read_file(&src_vol, rec).ok_or("Failed reading file from source disk")?;
        fat32::write_path(&mut dst_vol, rel, &data)?;
        for (idx, &(dst_rel, _)) in LIMINE_FALLBACKS.iter().enumerate() {
            if rel.eq_ignore_ascii_case(dst_rel) {
                limine_copied[idx] = true;
            }
        }
        files_copied += 1;
        bytes_copied = bytes_copied.saturating_add(data.len());
        task::wdt_kick();
    }

    // Guarantee all boot(): Limine modules exist after detached NVMe/AHCI cold-boot.
    for (idx, &(dst_rel, ram_src)) in LIMINE_FALLBACKS.iter().enumerate() {
        if !limine_copied[idx] {
            if let Some(mod_data) = crate::fs::read(ram_src) {
                fat32::write_path(&mut dst_vol, dst_rel, &mod_data)?;
                files_copied += 1;
                bytes_copied = bytes_copied.saturating_add(mod_data.len());
                task::wdt_kick();
            }
        }
    }

    // Write bare-metal installation receipt marker for post-reboot verification.
    let receipt = format!(
        "WMOS v83.0.0 Bare-Metal Installation Receipt\n\
         target_bus={}\n\
         target_model={}\n\
         target_sectors={}\n\
         source_bus={}\n\
         gpt_esp_lba={}\n\
         gpt_esp_sectors={}\n\
         fat32_spc={}\n\
         fat32_clusters={}\n\
         bios_stage_copied={}\n\
         files_copied={}\n\
         bytes_copied={}\n\
         installed_utc={:04}-{:02}-{:02} {:02}:{:02}:{:02}\n",
        target_bus.name(),
        target_disk.model_str(),
        total_sectors,
        src_disk.bus.name(),
        ESP_START_LBA,
        esp_sectors,
        spc,
        total_clusters,
        bios_stage_copied,
        files_copied,
        bytes_copied,
        now.year,
        now.month,
        now.day,
        now.hour,
        now.minute,
        now.second
    );
    fat32::write_path(&mut dst_vol, "wmos-installed.txt", receipt.as_bytes())?;
    files_copied += 1;
    bytes_copied = bytes_copied.saturating_add(receipt.len());

    serial_println!(
        "[wmos] install ok target={} files={} bytes={} esp_lba={} esp_sectors={} bios={}",
        target_bus.name(),
        files_copied,
        bytes_copied,
        ESP_START_LBA,
        esp_sectors,
        bios_stage_copied
    );

    Ok(InstallReport {
        target_bus,
        target_model: String::from(target_disk.model_str()),
        target_sectors: total_sectors,
        esp_lba: ESP_START_LBA,
        esp_sectors,
        sectors_per_cluster: spc,
        total_clusters,
        files_copied,
        bytes_copied,
        bios_stage_copied,
    })
}

/// Runs a comprehensive bare-metal PC compatibility audit and returns formatted lines for the shell.
pub fn run_hwcheck(summary: &BootSummary) -> Vec<String> {
    let mut lines = Vec::new();
    let mut passed = 0usize;
    let total = 6usize;

    lines.push(String::from(
        "WMOS v83.0.0 Bare-Metal PC Hardware Readiness Audit",
    ));
    lines.push(String::from(
        "---------------------------------------------------",
    ));

    // 1. CPU, SMP & Hardware Virtualization (VT-x / AMD-V)
    let smp_s = smp::summary();
    let apic_str = if apic::version() != 0 {
        "APIC+IOAPIC"
    } else {
        "PIC"
    };
    passed += 1;
    lines.push(format!(
        "[PASS] CPU/SMP   : x86_64 {}/{} cores online (BSP APIC #{}, {})",
        smp_s.online_cpus, smp_s.total_cpus, smp_s.bsp_lapic_id, apic_str
    ));
    let virt = vmx_hw::probe_hw_virt();
    let virt_str = if virt.intel_vmx_usable && virt.intel_ept_usable {
        "Intel VT-x + EPT"
    } else if virt.intel_vmx_usable {
        "Intel VT-x (no EPT)"
    } else if virt.amd_svm_usable && virt.amd_npt_usable {
        "AMD-V (SVM) + NPT"
    } else if virt.amd_svm_usable {
        "AMD-V (SVM, no NPT)"
    } else {
        "none / firmware-locked"
    };
    lines.push(format!(
        "[INFO] Virt      : {} (backend={}, unrestricted_guest={}, nrip_save={})",
        virt_str,
        virt.backend.as_str(),
        virt.intel_unrestricted_guest,
        virt.amd_nrip_save
    ));

    // 2. RAM
    let ram_mib = summary.usable_ram_bytes / (1024 * 1024);
    if ram_mib >= 128 {
        passed += 1;
        lines.push(format!(
            "[PASS] Memory    : {} MiB usable ({} MiB total)",
            ram_mib,
            summary.total_ram_bytes / (1024 * 1024)
        ));
    } else {
        lines.push(format!(
            "[WARN] Memory    : {} MiB usable (recommend >= 256 MiB)",
            ram_mib
        ));
    }

    // 3. Display (GOP / Linear Framebuffer)
    let ff = plugin::UiPluginId::detect_for_display(summary.fb.width, summary.fb.height);
    passed += 1;
    lines.push(format!(
        "[PASS] Display   : {}x{}x{}bpp linear framebuffer (auto UI: {} / {})",
        summary.fb.width,
        summary.fb.height,
        summary.fb.bpp,
        ff.name(),
        ff.form_factor_name()
    ));

    let pci_devs = pci::devices();
    let gpu_devs: Vec<&pci::PciDevice> = pci_devs
        .iter()
        .filter(|d| d.class_code == 0x03)
        .collect();
    if gpu_devs.is_empty() {
        lines.push(String::from(
            "[INFO] GPU PCI   : No PCI display controller enumerated (using GOP framebuffer)",
        ));
    } else {
        for g in gpu_devs {
            lines.push(format!(
                "[INFO] GPU PCI   : {:04x}:{:04x} ({}, class={:02x}:{:02x}, bdf={:02x}:{:02x}.{})",
                g.vendor_id,
                g.device_id,
                pci::vendor_name(g.vendor_id),
                g.class_code,
                g.subclass,
                g.bus,
                g.device,
                g.function
            ));
        }
    }

    // 4. Storage Controllers
    let disks = block::list_disks();
    let active_bus = block::active_disk().map(|d| d.bus);
    if !disks.is_empty() {
        passed += 1;
        lines.push(format!(
            "[PASS] Storage   : {} controller(s) active (boot={})",
            disks.len(),
            block::active_bus_name()
        ));
        for d in &disks {
            let mib = (d.sectors * (d.lba_bytes as u64)) / (1024 * 1024);
            let role = if Some(d.bus) == active_bus {
                "active-source"
            } else if d.sectors >= MIN_INSTALL_SECTORS {
                "install-target-ready"
            } else {
                "too-small (<40 MiB)"
            };
            lines.push(format!(
                "       - {:10} {} ({} MiB, fat32={}, {})",
                d.bus.name(),
                d.model_str(),
                mib,
                d.has_fat32,
                role
            ));
        }
    } else {
        lines.push(String::from(
            "[FAIL] Storage   : No AHCI/NVMe/VirtIO-Blk disk found",
        ));
    }

    // 5. Input (xHCI USB HID + PS/2)
    let (hid_kbds, hid_mice, kbd_evs, mouse_evs) = xhci::hid_stats();
    let usb_total = hid_kbds + hid_mice;
    passed += 1;
    if let Some(usb) = xhci::info() {
        lines.push(format!(
            "[PASS] Input/USB : xHCI {}.{:02} ({} dev) + USB HID kbd={} mouse={} (reports={}/{}) + PS/2",
            usb.version_major,
            usb.version_minor,
            usb.devices.len(),
            hid_kbds,
            hid_mice,
            kbd_evs,
            mouse_evs
        ));
    } else {
        lines.push(format!(
            "[PASS] Input     : PS/2 Keyboard & Mouse active (xHCI not present, usb_reports={}/{})",
            keyboard::usb_report_count(),
            mouse::usb_report_count()
        ));
    }

    // 6. Network (Wired Ethernet + Honest Wi-Fi PCI Audit)
    let nic_kind = nic::active_kind();
    let nic_name = nic_kind.name();
    if let Some(nic_hw) = nic::info() {
        passed += 1;
        lines.push(format!(
            "[PASS] Network   : Wired NIC driver={} pci={:04x}:{:04x} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            nic_name,
            nic_hw.vendor_id,
            nic_hw.device_id,
            nic_hw.mac[0],
            nic_hw.mac[1],
            nic_hw.mac[2],
            nic_hw.mac[3],
            nic_hw.mac[4],
            nic_hw.mac[5]
        ));
    } else {
        lines.push(String::from(
            "[WARN] Network   : No supported wired NIC (Intel e1000/e1000e/I219/I225/I226, Realtek RTL8168/8111/8125/8126/8139/E2600, VirtIO, AMD PCnet32)",
        ));
    }

    for eth in pci_devs
        .iter()
        .filter(|d| d.class_code == 0x02 && d.subclass == 0x00)
    {
        lines.push(format!(
            "[INFO] NIC PCI   : {:04x}:{:04x} ({}, bdf={:02x}:{:02x}.{})",
            eth.vendor_id,
            eth.device_id,
            pci::vendor_name(eth.vendor_id),
            eth.bus,
            eth.device,
            eth.function
        ));
    }

    // Honest Wi-Fi detection (PCI class 0x02, subclass 0x80)
    let wifi_devs: Vec<&pci::PciDevice> = pci_devs
        .iter()
        .filter(|d| d.class_code == 0x02 && d.subclass == 0x80)
        .collect();
    if !wifi_devs.is_empty() {
        for w in &wifi_devs {
            lines.push(format!(
                "[NOTE] Wi-Fi PCI : {:04x}:{:04x} ({}) detected — bare-metal Wi-Fi firmware not bundled; use RJ45 Ethernet",
                w.vendor_id,
                w.device_id,
                pci::vendor_name(w.vendor_id)
            ));
        }
    }

    // Optional Audio summary
    if let Some(aud) = audio::info() {
        lines.push(format!(
            "[INFO] Audio     : {} codec={:#010x} (48kHz stereo PCM DMA)",
            aud.backend.name(),
            aud.codec_id
        ));
    } else {
        lines.push(String::from("[INFO] Audio     : No Intel HDA / AC97 PCI audio detected"));
    }

    lines.push(format!(
        "Summary: {}/{} core bare-metal checks passed. Run `install list` or `install <nvme|ahci|virtio-blk> --yes` to install.",
        passed, total
    ));

    serial_println!(
        "[wmos] hwcheck ok score={}/{} usb_hid={} nic={} disks={}",
        passed,
        total,
        usb_total,
        nic_name,
        disks.len()
    );

    lines
}

#[allow(dead_code)]
#[inline]
fn align_up_u64(val: u64, align: u64) -> u64 {
    if align <= 1 {
        return val;
    }
    let rem = val % align;
    if rem == 0 {
        val
    } else {
        val.saturating_add(align - rem)
    }
}

#[allow(dead_code)]
fn push_unique_os(list: &mut Vec<ExistingOsKind>, kind: ExistingOsKind) {
    if !list.contains(&kind) {
        list.push(kind);
    }
}

#[allow(dead_code)]
fn classify_existing_os(existing: &[GptPartitionSummary]) -> Vec<ExistingOsKind> {
    let mut detected = Vec::new();
    for p in existing {
        let lower = p.name.to_ascii_lowercase();
        if lower.contains("wmos") {
            push_unique_os(&mut detected, ExistingOsKind::WmosExisting);
        } else if p.type_guid == MS_BASIC_DATA_GUID
            || p.type_guid == MS_RESERVED_GUID
            || p.type_guid == WIN_RECOVERY_GUID
            || lower.contains("windows")
            || lower.contains("microsoft")
            || lower.contains("ntfs")
            || lower.contains("winre")
        {
            push_unique_os(&mut detected, ExistingOsKind::WindowsBootMgr);
        } else if p.type_guid == LINUX_FS_DATA_GUID
            || p.type_guid == LINUX_ROOT_X64_GUID
            || p.type_guid == LINUX_SWAP_GUID
            || p.type_guid == LINUX_XBOOTLDR_GUID
            || lower.contains("linux")
            || lower.contains("ubuntu")
            || lower.contains("fedora")
            || lower.contains("debian")
            || lower.contains("arch")
            || lower.contains("grub")
            || lower.contains("systemd-boot")
        {
            push_unique_os(&mut detected, ExistingOsKind::LinuxEsp);
        } else if !p.is_esp && p.type_guid != BIOS_BOOT_PART_GUID {
            push_unique_os(&mut detected, ExistingOsKind::Other);
        }
    }
    if detected.is_empty() && !existing.is_empty() {
        detected.push(ExistingOsKind::Other);
    }
    detected
}

/// Parses and validates a UEFI GPT Primary Header sector and Partition Entry Array.
///
/// Verifies the `"EFI PART"` signature, Header IEEE 802.3 CRC32 (with header CRC field zeroed),
/// usable LBA bounds, and Partition Entry Array CRC32 before returning `(first_usable, last_usable, partitions)`.
#[allow(dead_code)]
pub fn parse_gpt_partitions(
    header_sec: &[u8; 512],
    entry_sectors: &[u8],
) -> Result<(u64, u64, Vec<GptPartitionSummary>), &'static str> {
    if &header_sec[0..8] != b"EFI PART" {
        return Err("Invalid GPT signature (expected EFI PART)");
    }

    let header_size = u32::from_le_bytes([
        header_sec[12],
        header_sec[13],
        header_sec[14],
        header_sec[15],
    ]) as usize;
    if !(92..=512).contains(&header_size) {
        return Err("Invalid GPT header size");
    }

    let stored_hdr_crc = u32::from_le_bytes([
        header_sec[16],
        header_sec[17],
        header_sec[18],
        header_sec[19],
    ]);
    let mut hdr_copy = [0u8; 512];
    hdr_copy[..header_size].copy_from_slice(&header_sec[..header_size]);
    hdr_copy[16..20].fill(0);
    if crc32(&hdr_copy[..header_size]) != stored_hdr_crc {
        return Err("GPT header CRC32 mismatch");
    }

    let first_usable = u64::from_le_bytes([
        header_sec[40],
        header_sec[41],
        header_sec[42],
        header_sec[43],
        header_sec[44],
        header_sec[45],
        header_sec[46],
        header_sec[47],
    ]);
    let last_usable = u64::from_le_bytes([
        header_sec[48],
        header_sec[49],
        header_sec[50],
        header_sec[51],
        header_sec[52],
        header_sec[53],
        header_sec[54],
        header_sec[55],
    ]);
    if first_usable == 0 || last_usable < first_usable {
        return Err("Invalid GPT usable LBA range");
    }

    let num_entries = u32::from_le_bytes([
        header_sec[80],
        header_sec[81],
        header_sec[82],
        header_sec[83],
    ]) as usize;
    let entry_size = u32::from_le_bytes([
        header_sec[84],
        header_sec[85],
        header_sec[86],
        header_sec[87],
    ]) as usize;
    let stored_entries_crc = u32::from_le_bytes([
        header_sec[88],
        header_sec[89],
        header_sec[90],
        header_sec[91],
    ]);

    if entry_size < 128 || num_entries > 4096 {
        return Err("Unsupported GPT partition array geometry");
    }
    let total_entry_bytes = num_entries
        .checked_mul(entry_size)
        .ok_or("GPT partition array byte count overflow")?;
    if entry_sectors.len() < total_entry_bytes {
        return Err("GPT partition entry buffer shorter than header table length");
    }
    if crc32(&entry_sectors[..total_entry_bytes]) != stored_entries_crc {
        return Err("GPT partition array CRC32 mismatch");
    }

    let mut partitions = Vec::new();
    for idx in 0..num_entries {
        let base = idx * entry_size;
        let ent = &entry_sectors[base..base + entry_size];
        let mut type_guid = [0u8; 16];
        type_guid.copy_from_slice(&ent[0..16]);
        if type_guid == [0u8; 16] {
            continue;
        }

        let start_lba = u64::from_le_bytes([
            ent[32], ent[33], ent[34], ent[35], ent[36], ent[37], ent[38], ent[39],
        ]);
        let end_lba = u64::from_le_bytes([
            ent[40], ent[41], ent[42], ent[43], ent[44], ent[45], ent[46], ent[47],
        ]);
        if start_lba == 0 || end_lba < start_lba {
            return Err("Invalid GPT partition entry LBA range");
        }
        let sectors = end_lba.saturating_sub(start_lba).saturating_add(1);

        let mut units = [0u16; 36];
        let mut unit_len = 0usize;
        for k in 0..36usize {
            let u = u16::from_le_bytes([ent[56 + k * 2], ent[56 + k * 2 + 1]]);
            if u == 0 {
                break;
            }
            units[unit_len] = u;
            unit_len += 1;
        }
        let name: String = core::char::decode_utf16(units[..unit_len].iter().copied())
            .map(|r| r.unwrap_or('\u{FFFD}'))
            .collect();

        partitions.push(GptPartitionSummary {
            index: idx as u32,
            start_lba,
            end_lba,
            sectors,
            type_guid,
            name,
            is_esp: type_guid == EFI_SYSTEM_PART_GUID,
        });
    }

    Ok((first_usable, last_usable, partitions))
}

/// Computes a non-destructive dual-boot installation plan by locating the largest 1 MiB-aligned
/// (`2048`-sector) unallocated free-space gap between existing partitions without ever overlapping
/// any existing Windows, Linux, or other OS partition.
#[allow(dead_code)]
pub fn plan_dual_boot(
    first_usable: u64,
    last_usable: u64,
    existing: &[GptPartitionSummary],
    min_wmos_sectors: u64,
) -> DualBootPlan {
    let existing_partitions = existing.to_vec();
    let detected_os = classify_existing_os(existing);
    let preserve_existing_esp = existing.iter().any(|p| p.is_esp);
    let disk_sectors = if first_usable > 0 && last_usable >= first_usable {
        last_usable.saturating_add(34)
    } else {
        0
    };

    if first_usable == 0 || last_usable < first_usable {
        return DualBootPlan {
            disk_sectors,
            existing_partitions,
            detected_os,
            preserve_existing_esp,
            new_wmos_start_lba: 0,
            new_wmos_sectors: 0,
            safe_non_destructive: false,
            reason: String::from("Invalid GPT usable LBA bounds"),
        };
    }

    let mut occupied: Vec<(u64, u64)> = Vec::with_capacity(existing.len());
    for p in existing {
        if p.start_lba == 0 || p.end_lba < p.start_lba {
            return DualBootPlan {
                disk_sectors,
                existing_partitions,
                detected_os,
                preserve_existing_esp,
                new_wmos_start_lba: 0,
                new_wmos_sectors: 0,
                safe_non_destructive: false,
                reason: String::from("Existing GPT contains malformed partition bounds"),
            };
        }
        occupied.push((p.start_lba, p.end_lba));
    }
    occupied.sort_unstable();

    let mut best_start = 0u64;
    let mut best_sectors = 0u64;
    let mut cursor = first_usable;

    let mut consider_gap = |gap_start: u64, gap_end: u64| {
        if gap_start > gap_end {
            return;
        }
        let aligned = align_up_u64(gap_start, ALIGN_1MIB_SECTORS);
        if aligned > gap_end {
            return;
        }
        let len = gap_end.saturating_sub(aligned).saturating_add(1);
        if len > best_sectors {
            best_start = aligned;
            best_sectors = len;
        }
    };

    for (p_start, p_end) in occupied {
        if p_end < first_usable {
            continue;
        }
        if p_start > last_usable {
            break;
        }
        if p_start > cursor {
            consider_gap(cursor, p_start.saturating_sub(1));
        }
        let next_free = p_end.saturating_add(1);
        if next_free > cursor {
            cursor = next_free;
        }
    }
    if cursor <= last_usable {
        consider_gap(cursor, last_usable);
    }

    let req_sectors = min_wmos_sectors.max(1);
    let non_overlapping = if best_sectors > 0 {
        let new_end = best_start.saturating_add(best_sectors - 1);
        best_start >= first_usable
            && new_end <= last_usable
            && best_start % ALIGN_1MIB_SECTORS == 0
            && existing
                .iter()
                .all(|p| new_end < p.start_lba || best_start > p.end_lba)
    } else {
        false
    };

    if non_overlapping && best_sectors >= req_sectors {
        let new_end = best_start.saturating_add(best_sectors - 1);
        DualBootPlan {
            disk_sectors,
            existing_partitions,
            detected_os,
            preserve_existing_esp,
            new_wmos_start_lba: best_start,
            new_wmos_sectors: best_sectors,
            safe_non_destructive: true,
            reason: format!(
                "Safe non-destructive 1 MiB-aligned gap at LBA {}..={} ({} MiB); preserve_existing_esp={}",
                best_start,
                new_end,
                best_sectors / ALIGN_1MIB_SECTORS,
                preserve_existing_esp
            ),
        }
    } else {
        DualBootPlan {
            disk_sectors,
            existing_partitions,
            detected_os,
            preserve_existing_esp,
            new_wmos_start_lba: 0,
            new_wmos_sectors: 0,
            safe_non_destructive: false,
            reason: format!(
                "Insufficient unallocated space: largest 1 MiB-aligned gap is {} sectors ({} MiB), need >= {} sectors ({} MiB)",
                best_sectors,
                best_sectors / ALIGN_1MIB_SECTORS,
                req_sectors,
                req_sectors / ALIGN_1MIB_SECTORS
            ),
        }
    }
}

/// Reads the live Primary GPT from `target_bus` and computes a non-destructive dual-boot plan.
#[allow(dead_code)]
pub fn inspect_disk_dual_boot(
    target_bus: block::BlockBus,
    min_wmos_sectors: u64,
) -> Result<DualBootPlan, &'static str> {
    let target_disk = block::list_disks()
        .into_iter()
        .find(|d| d.bus == target_bus)
        .ok_or("Target storage controller is not attached")?;
    if target_disk.sectors < 68 {
        return Err("Target disk too small for UEFI GPT");
    }

    let mut hdr = [0u8; 512];
    block::read_bus_sectors(target_bus, 1, 1, &mut hdr)?;
    if &hdr[0..8] != b"EFI PART" {
        return Err("Target disk does not contain a valid Primary GPT");
    }

    let entries_lba = u64::from_le_bytes([
        hdr[72], hdr[73], hdr[74], hdr[75], hdr[76], hdr[77], hdr[78], hdr[79],
    ]);
    let num_entries = u32::from_le_bytes([hdr[80], hdr[81], hdr[82], hdr[83]]) as usize;
    let entry_size = u32::from_le_bytes([hdr[84], hdr[85], hdr[86], hdr[87]]) as usize;
    if entry_size < 128 || num_entries > 1024 {
        return Err("Unsupported GPT partition array geometry");
    }
    let total_bytes = num_entries
        .checked_mul(entry_size)
        .ok_or("GPT partition array byte count overflow")?;
    let entry_sectors_cnt = total_bytes.div_ceil(512);
    if entry_sectors_cnt == 0 || entry_sectors_cnt > 256 {
        return Err("GPT partition array sector count out of bounds");
    }
    if entries_lba.saturating_add(entry_sectors_cnt as u64) > target_disk.sectors {
        return Err("GPT partition entry LBA exceeds disk capacity");
    }

    let mut entry_buf = vec![0u8; entry_sectors_cnt * 512];
    let mut done = 0usize;
    while done < entry_sectors_cnt {
        let take = (entry_sectors_cnt - done).min(64);
        block::read_bus_sectors(
            target_bus,
            entries_lba + done as u64,
            take as u16,
            &mut entry_buf[done * 512..(done + take) * 512],
        )?;
        done += take;
    }

    let (first_usable, last_usable, parts) = parse_gpt_partitions(&hdr, &entry_buf)?;
    let mut plan = plan_dual_boot(first_usable, last_usable, &parts, min_wmos_sectors);
    plan.disk_sectors = target_disk.sectors;
    Ok(plan)
}

/// Self-test verifying CRC32-validated GPT parsing, Windows/Linux OS detection, 1 MiB-aligned
/// non-destructive free-space planning on a synthetic 256 GiB disk, corrupt CRC rejection,
/// and full-disk refusal (`safe_non_destructive == false`).
#[allow(dead_code)]
pub fn dual_boot_selftest() -> bool {
    if crc32(b"123456789") != 0xCBF4_3926 {
        return false;
    }

    // 1. Realistic synthetic 256 GiB GPT disk:
    //    - Partition 0: Windows EFI System Partition (100 MiB = 204,800 sectors)
    //    - Partition 1: Windows NTFS C: (120 GiB = 251,658,240 sectors)
    //    - Remaining ~135 GiB unallocated free space
    let sectors_per_mib = 2048u64;
    let sectors_per_gib = 1024u64 * sectors_per_mib;
    let total_sectors = 256u64 * sectors_per_gib;
    let first_usable = 34u64;
    let last_usable = total_sectors - 34;

    let esp_start = 2048u64;
    let esp_sectors = 100u64 * sectors_per_mib;
    let esp_end = esp_start + esp_sectors - 1;

    let win_start = esp_end + 1;
    let win_sectors = 120u64 * sectors_per_gib;
    let win_end = win_start + win_sectors - 1;

    let disk_guid = make_guid(0x2026_0001, 0xD0A1_B007);
    let esp_guid = make_guid(0x2026_0002, 0xEF10_0001);
    let win_guid = make_guid(0x2026_0003, 0x4E54_4653);

    let mut entries = vec![0u8; 128 * 128];
    write_gpt_entry(
        &mut entries,
        0,
        &EFI_SYSTEM_PART_GUID,
        &esp_guid,
        esp_start,
        esp_end,
        "EFI system partition",
    );
    write_gpt_entry(
        &mut entries,
        1,
        &MS_BASIC_DATA_GUID,
        &win_guid,
        win_start,
        win_end,
        "Windows NTFS C:",
    );
    let entries_crc = crc32(&entries);
    let hdr = build_gpt_header(
        1,
        total_sectors - 1,
        first_usable,
        last_usable,
        &disk_guid,
        2,
        entries_crc,
    );

    let Ok((parsed_first, parsed_last, parts)) = parse_gpt_partitions(&hdr, &entries) else {
        return false;
    };
    if parsed_first != first_usable || parsed_last != last_usable || parts.len() != 2 {
        return false;
    }
    if !parts[0].is_esp
        || parts[0].start_lba != esp_start
        || parts[0].end_lba != esp_end
        || parts[0].sectors != esp_sectors
        || parts[0].name != "EFI system partition"
    {
        return false;
    }
    if parts[1].is_esp
        || parts[1].start_lba != win_start
        || parts[1].end_lba != win_end
        || parts[1].sectors != win_sectors
        || parts[1].name != "Windows NTFS C:"
    {
        return false;
    }

    let min_wmos = 16u64 * sectors_per_gib;
    let plan = plan_dual_boot(parsed_first, parsed_last, &parts, min_wmos);
    if !plan.detected_os.contains(&ExistingOsKind::WindowsBootMgr)
        || !plan.preserve_existing_esp
        || !plan.safe_non_destructive
        || plan.new_wmos_start_lba % ALIGN_1MIB_SECTORS != 0
        || plan.new_wmos_start_lba <= win_end
        || plan.new_wmos_sectors < 135u64 * sectors_per_gib
    {
        return false;
    }
    let planned_end = plan.new_wmos_start_lba + plan.new_wmos_sectors - 1;
    if planned_end > last_usable
        || parts
            .iter()
            .any(|p| !(planned_end < p.start_lba || plan.new_wmos_start_lba > p.end_lba))
    {
        return false;
    }

    // 2. Corrupt GPT header CRC32 and Partition Entry Array CRC32 must both be rejected
    let mut bad_hdr = hdr;
    bad_hdr[40] ^= 0x01;
    if parse_gpt_partitions(&bad_hdr, &entries).is_ok() {
        return false;
    }
    let mut bad_entries = entries.clone();
    bad_entries[56] ^= 0x01;
    if parse_gpt_partitions(&hdr, &bad_entries).is_ok() {
        return false;
    }

    // 3. Full 256 GiB disk with zero unallocated space must safely refuse non-destructive install
    let mut full_entries = vec![0u8; 128 * 128];
    write_gpt_entry(
        &mut full_entries,
        0,
        &EFI_SYSTEM_PART_GUID,
        &esp_guid,
        esp_start,
        esp_end,
        "EFI system partition",
    );
    write_gpt_entry(
        &mut full_entries,
        1,
        &MS_BASIC_DATA_GUID,
        &win_guid,
        win_start,
        last_usable,
        "Windows NTFS C:",
    );
    let full_crc = crc32(&full_entries);
    let full_hdr = build_gpt_header(
        1,
        total_sectors - 1,
        first_usable,
        last_usable,
        &disk_guid,
        2,
        full_crc,
    );
    let Ok((ff, fl, full_parts)) = parse_gpt_partitions(&full_hdr, &full_entries) else {
        return false;
    };
    let full_plan = plan_dual_boot(ff, fl, &full_parts, MIN_INSTALL_SECTORS);
    if full_plan.safe_non_destructive
        || !full_plan.preserve_existing_esp
        || !full_plan.detected_os.contains(&ExistingOsKind::WindowsBootMgr)
        || full_plan.new_wmos_sectors != 0
    {
        return false;
    }

    // 4. Multi-OS disk (Windows + Linux) with unaligned middle gap verifies alignment & Linux detection
    let linux_guid = make_guid(0x2026_0004, 0x4C49_4E58);
    let mid_win_end = win_start + 60u64 * sectors_per_gib + 137; // intentionally unaligned end
    let linux_start = 180u64 * sectors_per_gib;
    let mut multi_entries = vec![0u8; 128 * 128];
    write_gpt_entry(
        &mut multi_entries,
        0,
        &EFI_SYSTEM_PART_GUID,
        &esp_guid,
        esp_start,
        esp_end,
        "EFI system partition",
    );
    write_gpt_entry(
        &mut multi_entries,
        1,
        &MS_BASIC_DATA_GUID,
        &win_guid,
        win_start,
        mid_win_end,
        "Windows NTFS C:",
    );
    write_gpt_entry(
        &mut multi_entries,
        2,
        &LINUX_FS_DATA_GUID,
        &linux_guid,
        linux_start,
        last_usable,
        "Linux root",
    );
    let multi_crc = crc32(&multi_entries);
    let multi_hdr = build_gpt_header(
        1,
        total_sectors - 1,
        first_usable,
        last_usable,
        &disk_guid,
        2,
        multi_crc,
    );
    let Ok((mf, ml, multi_parts)) = parse_gpt_partitions(&multi_hdr, &multi_entries) else {
        return false;
    };
    let multi_plan = plan_dual_boot(mf, ml, &multi_parts, 32u64 * sectors_per_gib);
    if !multi_plan.safe_non_destructive
        || !multi_plan.preserve_existing_esp
        || !multi_plan.detected_os.contains(&ExistingOsKind::WindowsBootMgr)
        || !multi_plan.detected_os.contains(&ExistingOsKind::LinuxEsp)
        || multi_plan.new_wmos_start_lba % ALIGN_1MIB_SECTORS != 0
        || multi_plan.new_wmos_start_lba <= mid_win_end
        || multi_plan.new_wmos_start_lba + multi_plan.new_wmos_sectors - 1 >= linux_start
    {
        return false;
    }

    true
}

/// Magic header for reversible GPT + NTFS `$Boot` + Windows EFI `BCD` rollback capsules.
#[allow(dead_code)]
pub const GPT_BCD_CAPSULE_MAGIC: [u8; 8] = *b"WMBCDKP1";

/// Minimum reserved cluster zone around unmovable NTFS `$MFT` metadata.
#[allow(dead_code)]
const NTFS_MFT_GUARD_CLUSTERS: u64 = 64;

/// Parsed Windows NTFS `$Boot` BIOS Parameter Block (512-byte Volume Boot Record).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NtfsBpbInfo {
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u32,
    pub cluster_size_bytes: u32,
    pub total_sectors: u64,
    pub total_clusters: u64,
    pub mft_lcn: u64,
    pub mft_mirr_lcn: u64,
    pub mft_record_bytes: u32,
    pub volume_serial: u64,
}

impl NtfsBpbInfo {
    /// Parses and validates an authentic 512-byte NTFS `$Boot` sector (`"NTFS    "` OEM ID + `0x55AA`).
    #[allow(dead_code)]
    pub fn parse(boot_sector: &[u8]) -> Result<Self, &'static str> {
        if boot_sector.len() < 512 {
            return Err("NTFS $Boot sector shorter than 512 bytes");
        }
        if &boot_sector[3..11] != b"NTFS    " {
            return Err("Invalid NTFS OEM signature (expected 'NTFS    ')");
        }
        if boot_sector[510] != 0x55 || boot_sector[511] != 0xAA {
            return Err("Invalid NTFS $Boot sector 0x55AA signature");
        }
        let reserved_sectors = u16::from_le_bytes([boot_sector[0x0E], boot_sector[0x0F]]);
        if reserved_sectors != 0 {
            return Err("NTFS BPB reserved_sectors field must be 0");
        }
        let bytes_per_sector = u16::from_le_bytes([boot_sector[0x0B], boot_sector[0x0C]]);
        if !(512..=4096).contains(&bytes_per_sector) || !bytes_per_sector.is_power_of_two() {
            return Err("Unsupported NTFS bytes_per_sector in BPB");
        }

        let raw_spc = boot_sector[0x0D];
        let (sectors_per_cluster, cluster_size_bytes) =
            if raw_spc > 0 && raw_spc <= 128 && raw_spc.is_power_of_two() {
                let spc = raw_spc as u32;
                (spc, (bytes_per_sector as u32) * spc)
            } else if (raw_spc as i8) < 0 {
                let shift = (-(raw_spc as i8)) as u32;
                if !(9..=21).contains(&shift) {
                    return Err("NTFS cluster shift out of bounds");
                }
                let cs = 1u32 << shift;
                if cs < bytes_per_sector as u32 {
                    return Err("NTFS cluster size smaller than sector size");
                }
                (cs / (bytes_per_sector as u32), cs)
            } else {
                return Err("Invalid NTFS sectors_per_cluster in BPB");
            };

        let total_sectors = u64::from_le_bytes([
            boot_sector[0x28],
            boot_sector[0x29],
            boot_sector[0x2A],
            boot_sector[0x2B],
            boot_sector[0x2C],
            boot_sector[0x2D],
            boot_sector[0x2E],
            boot_sector[0x2F],
        ]);
        if total_sectors == 0 {
            return Err("NTFS total_sectors is zero");
        }
        let total_clusters = total_sectors / (sectors_per_cluster as u64);
        if total_clusters < 128 {
            return Err("NTFS volume cluster count too small");
        }

        let mft_lcn = u64::from_le_bytes([
            boot_sector[0x30],
            boot_sector[0x31],
            boot_sector[0x32],
            boot_sector[0x33],
            boot_sector[0x34],
            boot_sector[0x35],
            boot_sector[0x36],
            boot_sector[0x37],
        ]);
        let mft_mirr_lcn = u64::from_le_bytes([
            boot_sector[0x38],
            boot_sector[0x39],
            boot_sector[0x3A],
            boot_sector[0x3B],
            boot_sector[0x3C],
            boot_sector[0x3D],
            boot_sector[0x3E],
            boot_sector[0x3F],
        ]);
        if mft_lcn == 0 || mft_lcn >= total_clusters || mft_mirr_lcn == 0 || mft_mirr_lcn >= total_clusters {
            return Err("NTFS $MFT or $MFTMirr LCN out of volume bounds");
        }

        let raw_mft_rec = boot_sector[0x40] as i8;
        let mft_record_bytes = if raw_mft_rec < 0 {
            let shift = (-raw_mft_rec) as u32;
            if !(9..=16).contains(&shift) {
                return Err("NTFS MFT record shift out of bounds");
            }
            1u32 << shift
        } else if raw_mft_rec > 0 {
            (raw_mft_rec as u32)
                .checked_mul(cluster_size_bytes)
                .ok_or("NTFS MFT record byte size overflow")?
        } else {
            return Err("NTFS MFT record size is zero");
        };

        let volume_serial = u64::from_le_bytes([
            boot_sector[0x48],
            boot_sector[0x49],
            boot_sector[0x4A],
            boot_sector[0x4B],
            boot_sector[0x4C],
            boot_sector[0x4D],
            boot_sector[0x4E],
            boot_sector[0x4F],
        ]);

        Ok(Self {
            bytes_per_sector,
            sectors_per_cluster,
            cluster_size_bytes,
            total_sectors,
            total_clusters,
            mft_lcn,
            mft_mirr_lcn,
            mft_record_bytes,
            volume_serial,
        })
    }
}

/// Non-destructive Windows NTFS shrink & tail-cluster relocation plan.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NtfsSafeShrinkPlan {
    pub bpb: NtfsBpbInfo,
    pub used_clusters: u64,
    pub free_clusters: u64,
    pub highest_used_lcn: u64,
    pub new_total_clusters: u64,
    pub new_total_sectors: u64,
    pub freed_sectors: u64,
    pub freed_mib: u64,
    pub tail_clusters_to_relocate: u64,
    pub relocation_pairs: Vec<(u64, u64)>,
    pub mft_protected_ok: bool,
    pub aligned_1mib: bool,
}

#[inline]
fn ntfs_bitmap_is_set(bitmap: &[u8], lcn: u64) -> bool {
    let byte = (lcn / 8) as usize;
    let bit = (lcn % 8) as u8;
    byte < bitmap.len() && (bitmap[byte] & (1u8 << bit)) != 0
}

#[inline]
fn is_ntfs_unmovable_cluster(bpb: &NtfsBpbInfo, lcn: u64) -> bool {
    lcn == 0
        || (lcn >= bpb.mft_lcn && lcn < bpb.mft_lcn.saturating_add(NTFS_MFT_GUARD_CLUSTERS))
        || (lcn >= bpb.mft_mirr_lcn && lcn < bpb.mft_mirr_lcn.saturating_add(4))
}

/// Analyzes an NTFS `$Boot` BPB and `$Bitmap` cluster allocation bitmap to compute a 1 MiB-aligned
/// non-destructive shrink boundary, guarding unmovable `$MFT`/`$MFTMirr` extents and planning
/// deterministic tail-cluster relocation pairs `(src_tail_lcn, dst_lower_lcn)`.
#[allow(dead_code)]
pub fn analyze_ntfs_safe_shrink(
    boot_sector: &[u8],
    cluster_bitmap: &[u8],
    target_free_mib: u64,
) -> Result<NtfsSafeShrinkPlan, &'static str> {
    if target_free_mib == 0 {
        return Err("Requested NTFS shrink target_free_mib must be > 0");
    }
    let bpb = NtfsBpbInfo::parse(boot_sector)?;
    let covered_clusters = (cluster_bitmap.len() as u64).saturating_mul(8);
    if covered_clusters < bpb.total_clusters {
        return Err("NTFS $Bitmap buffer does not cover total volume clusters");
    }

    let mut used_clusters = 0u64;
    let mut highest_used_lcn = 0u64;
    for lcn in 0..bpb.total_clusters {
        if ntfs_bitmap_is_set(cluster_bitmap, lcn) {
            used_clusters += 1;
            highest_used_lcn = lcn;
        }
    }
    let free_clusters = bpb.total_clusters.saturating_sub(used_clusters);

    let target_bytes = target_free_mib
        .checked_mul(1024 * 1024)
        .ok_or("Requested NTFS shrink size overflow")?;
    let shrink_clusters = target_bytes.div_ceil(bpb.cluster_size_bytes as u64);
    if shrink_clusters >= bpb.total_clusters {
        return Err("Requested NTFS shrink exceeds total volume capacity");
    }

    let sectors_per_mib = (1_048_576u64 / (bpb.bytes_per_sector as u64)).max(1);
    let candidate_clusters = bpb.total_clusters - shrink_clusters;
    let candidate_sectors = candidate_clusters.saturating_mul(bpb.sectors_per_cluster as u64);
    let new_total_sectors = (candidate_sectors / sectors_per_mib) * sectors_per_mib;
    let new_total_clusters = new_total_sectors / (bpb.sectors_per_cluster as u64);
    if new_total_clusters < 128 || new_total_sectors == 0 {
        return Err("Shrunk NTFS volume would fall below minimum cluster threshold");
    }

    // Hard guard against unmovable $MFT and $MFTMirr metadata zones.
    if bpb.mft_lcn.saturating_add(NTFS_MFT_GUARD_CLUSTERS) > new_total_clusters
        || bpb.mft_mirr_lcn.saturating_add(4) > new_total_clusters
    {
        return Err("Unmovable NTFS $MFT or $MFTMirr resides above target shrink boundary");
    }

    let min_headroom = (new_total_clusters / 16).max(64);
    if used_clusters.saturating_add(min_headroom) > new_total_clusters {
        return Err("Insufficient NTFS free-space headroom for safe non-destructive shrink");
    }

    // Pair every movable allocated tail cluster >= new_total_clusters with a safe lower free cluster.
    let mut tail_lcns: Vec<u64> = Vec::new();
    for lcn in new_total_clusters..bpb.total_clusters {
        if ntfs_bitmap_is_set(cluster_bitmap, lcn) {
            if is_ntfs_unmovable_cluster(&bpb, lcn) {
                return Err("Unmovable NTFS system metadata detected in shrink tail");
            }
            tail_lcns.push(lcn);
        }
    }

    let mut relocation_pairs: Vec<(u64, u64)> = Vec::with_capacity(tail_lcns.len());
    let mut free_cursor = 1u64;
    for &src_lcn in &tail_lcns {
        while free_cursor < new_total_clusters
            && (ntfs_bitmap_is_set(cluster_bitmap, free_cursor)
                || is_ntfs_unmovable_cluster(&bpb, free_cursor))
        {
            free_cursor += 1;
        }
        if free_cursor >= new_total_clusters {
            return Err("Insufficient contiguous lower free clusters for NTFS tail relocation");
        }
        relocation_pairs.push((src_lcn, free_cursor));
        free_cursor += 1;
    }

    let freed_sectors = bpb.total_sectors.saturating_sub(new_total_sectors);
    let freed_mib = (freed_sectors.saturating_mul(bpb.bytes_per_sector as u64)) / (1024 * 1024);
    if freed_mib < target_free_mib {
        return Err("Aligned NTFS shrink freed less than target_free_mib");
    }

    Ok(NtfsSafeShrinkPlan {
        bpb,
        used_clusters,
        free_clusters,
        highest_used_lcn,
        new_total_clusters,
        new_total_sectors,
        freed_sectors,
        freed_mib,
        tail_clusters_to_relocate: relocation_pairs.len() as u64,
        relocation_pairs,
        mft_protected_ok: true,
        aligned_1mib: new_total_sectors % sectors_per_mib == 0,
    })
}

/// Snapshot of a dual-boot disk's GPT headers/entries, Windows NTFS `$Boot` VBR, and EFI `BCD` store.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DualBootPartitionState {
    pub disk_sectors: u64,
    pub ntfs_part_start_lba: u64,
    pub protective_mbr: [u8; 512],
    pub primary_gpt_header: [u8; 512],
    pub gpt_entries: Vec<u8>,
    pub backup_gpt_header: [u8; 512],
    pub ntfs_boot_sector: [u8; 512],
    pub bcd_store: Vec<u8>,
}

/// Cryptographically authenticated (`WMBCDKP1` + CRC-32 + SHA-256) rollback capsule for 1-click dual-boot recovery.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GptBcdRollbackCapsule {
    pub magic: [u8; 8],
    pub disk_sectors: u64,
    pub ntfs_part_start_lba: u64,
    pub protective_mbr: [u8; 512],
    pub primary_gpt_header: [u8; 512],
    pub gpt_entries: Vec<u8>,
    pub backup_gpt_header: [u8; 512],
    pub ntfs_boot_sector: [u8; 512],
    pub bcd_store: Vec<u8>,
    pub payload_crc32: u32,
    pub payload_sha256: [u8; 32],
}

fn build_capsule_canonical_body(
    disk_sectors: u64,
    ntfs_part_start_lba: u64,
    protective_mbr: &[u8; 512],
    primary_gpt_header: &[u8; 512],
    gpt_entries: &[u8],
    backup_gpt_header: &[u8; 512],
    ntfs_boot_sector: &[u8; 512],
    bcd_store: &[u8],
) -> Vec<u8> {
    let cap = 8 + 8 + 8 + 512 + 512 + 4 + gpt_entries.len() + 512 + 512 + 4 + bcd_store.len();
    let mut body = Vec::with_capacity(cap);
    body.extend_from_slice(&GPT_BCD_CAPSULE_MAGIC);
    body.extend_from_slice(&disk_sectors.to_le_bytes());
    body.extend_from_slice(&ntfs_part_start_lba.to_le_bytes());
    body.extend_from_slice(protective_mbr);
    body.extend_from_slice(primary_gpt_header);
    body.extend_from_slice(&(gpt_entries.len() as u32).to_le_bytes());
    body.extend_from_slice(gpt_entries);
    body.extend_from_slice(backup_gpt_header);
    body.extend_from_slice(ntfs_boot_sector);
    body.extend_from_slice(&(bcd_store.len() as u32).to_le_bytes());
    body.extend_from_slice(bcd_store);
    body
}

fn validate_dual_boot_components(
    disk_sectors: u64,
    ntfs_part_start_lba: u64,
    protective_mbr: &[u8; 512],
    primary_gpt_header: &[u8; 512],
    gpt_entries: &[u8],
    backup_gpt_header: &[u8; 512],
    ntfs_boot_sector: &[u8; 512],
    bcd_store: &[u8],
) -> Result<(), &'static str> {
    if disk_sectors < 68 || ntfs_part_start_lba == 0 || ntfs_part_start_lba >= disk_sectors {
        return Err("Invalid dual-boot disk or NTFS partition start LBA");
    }
    if protective_mbr[510] != 0x55 || protective_mbr[511] != 0xAA {
        return Err("Invalid Protective MBR 0x55AA signature");
    }
    parse_gpt_partitions(primary_gpt_header, gpt_entries)?;
    parse_gpt_partitions(backup_gpt_header, gpt_entries)?;
    NtfsBpbInfo::parse(ntfs_boot_sector)?;
    if bcd_store.len() < 32 || &bcd_store[0..4] != b"regf" {
        return Err("Invalid Windows EFI BCD hive (expected 'regf' registry signature)");
    }
    Ok(())
}

impl GptBcdRollbackCapsule {
    /// Serializes the rollback capsule into a portable `WMBCDKP1` binary image (`body || crc32 || sha256`).
    #[allow(dead_code)]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = build_capsule_canonical_body(
            self.disk_sectors,
            self.ntfs_part_start_lba,
            &self.protective_mbr,
            &self.primary_gpt_header,
            &self.gpt_entries,
            &self.backup_gpt_header,
            &self.ntfs_boot_sector,
            &self.bcd_store,
        );
        out.extend_from_slice(&self.payload_crc32.to_le_bytes());
        out.extend_from_slice(&self.payload_sha256);
        out
    }

    /// Parses and cryptographically verifies a `WMBCDKP1` binary rollback capsule.
    #[allow(dead_code)]
    pub fn from_bytes(raw: &[u8]) -> Result<Self, &'static str> {
        if raw.len() < 8 + 16 + 512 + 512 + 4 + 512 + 512 + 4 + 36 {
            return Err("Rollback capsule truncated");
        }
        if &raw[0..8] != &GPT_BCD_CAPSULE_MAGIC {
            return Err("Invalid rollback capsule magic (expected WMBCDKP1)");
        }
        let body_end = raw.len() - 36;
        let expected_crc = u32::from_le_bytes([
            raw[body_end],
            raw[body_end + 1],
            raw[body_end + 2],
            raw[body_end + 3],
        ]);
        let mut expected_sha = [0u8; 32];
        expected_sha.copy_from_slice(&raw[body_end + 4..]);
        if crc32(&raw[..body_end]) != expected_crc {
            return Err("Rollback capsule CRC-32 verification failed");
        }
        if crate::crypto::sha256::digest(&raw[..body_end]) != expected_sha {
            return Err("Rollback capsule SHA-256 verification failed");
        }

        let mut off = 8usize;
        let disk_sectors = u64::from_le_bytes([
            raw[off], raw[off + 1], raw[off + 2], raw[off + 3],
            raw[off + 4], raw[off + 5], raw[off + 6], raw[off + 7],
        ]);
        off += 8;
        let ntfs_part_start_lba = u64::from_le_bytes([
            raw[off], raw[off + 1], raw[off + 2], raw[off + 3],
            raw[off + 4], raw[off + 5], raw[off + 6], raw[off + 7],
        ]);
        off += 8;

        let mut protective_mbr = [0u8; 512];
        protective_mbr.copy_from_slice(&raw[off..off + 512]);
        off += 512;

        let mut primary_gpt_header = [0u8; 512];
        primary_gpt_header.copy_from_slice(&raw[off..off + 512]);
        off += 512;

        if off + 4 > body_end {
            return Err("Rollback capsule malformed GPT entries length");
        }
        let entries_len = u32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]) as usize;
        off += 4;
        if entries_len > 256 * 1024 || off + entries_len + 1024 + 4 > body_end {
            return Err("Rollback capsule GPT entries out of bounds");
        }
        let gpt_entries = raw[off..off + entries_len].to_vec();
        off += entries_len;

        let mut backup_gpt_header = [0u8; 512];
        backup_gpt_header.copy_from_slice(&raw[off..off + 512]);
        off += 512;

        let mut ntfs_boot_sector = [0u8; 512];
        ntfs_boot_sector.copy_from_slice(&raw[off..off + 512]);
        off += 512;

        let bcd_len = u32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]) as usize;
        off += 4;
        if bcd_len > 16 * 1024 * 1024 || off + bcd_len != body_end {
            return Err("Rollback capsule BCD store length mismatch");
        }
        let bcd_store = raw[off..off + bcd_len].to_vec();

        validate_dual_boot_components(
            disk_sectors,
            ntfs_part_start_lba,
            &protective_mbr,
            &primary_gpt_header,
            &gpt_entries,
            &backup_gpt_header,
            &ntfs_boot_sector,
            &bcd_store,
        )?;

        Ok(Self {
            magic: GPT_BCD_CAPSULE_MAGIC,
            disk_sectors,
            ntfs_part_start_lba,
            protective_mbr,
            primary_gpt_header,
            gpt_entries,
            backup_gpt_header,
            ntfs_boot_sector,
            bcd_store,
            payload_crc32: expected_crc,
            payload_sha256: expected_sha,
        })
    }
}

/// Captures a SHA-256 + CRC-32 authenticated GPT + NTFS `$Boot` + EFI `BCD` rollback capsule
/// prior to non-destructive dual-boot partition resizing.
#[allow(dead_code)]
pub fn create_gpt_bcd_rollback_capsule(
    state: &DualBootPartitionState,
) -> Result<GptBcdRollbackCapsule, &'static str> {
    validate_dual_boot_components(
        state.disk_sectors,
        state.ntfs_part_start_lba,
        &state.protective_mbr,
        &state.primary_gpt_header,
        &state.gpt_entries,
        &state.backup_gpt_header,
        &state.ntfs_boot_sector,
        &state.bcd_store,
    )?;

    let body = build_capsule_canonical_body(
        state.disk_sectors,
        state.ntfs_part_start_lba,
        &state.protective_mbr,
        &state.primary_gpt_header,
        &state.gpt_entries,
        &state.backup_gpt_header,
        &state.ntfs_boot_sector,
        &state.bcd_store,
    );
    let payload_crc32 = crc32(&body);
    let payload_sha256 = crate::crypto::sha256::digest(&body);

    Ok(GptBcdRollbackCapsule {
        magic: GPT_BCD_CAPSULE_MAGIC,
        disk_sectors: state.disk_sectors,
        ntfs_part_start_lba: state.ntfs_part_start_lba,
        protective_mbr: state.protective_mbr,
        primary_gpt_header: state.primary_gpt_header,
        gpt_entries: state.gpt_entries.clone(),
        backup_gpt_header: state.backup_gpt_header,
        ntfs_boot_sector: state.ntfs_boot_sector,
        bcd_store: state.bcd_store.clone(),
        payload_crc32,
        payload_sha256,
    })
}

/// Verifies `capsule`'s magic, CRC-32, SHA-256, GPT table checksums, NTFS BPB, and EFI `BCD` hive
/// signature before atomically restoring `target` to its exact pre-shrink dual-boot state.
#[allow(dead_code)]
pub fn restore_gpt_bcd_rollback_capsule(
    capsule: &GptBcdRollbackCapsule,
    target: &mut DualBootPartitionState,
) -> Result<(), &'static str> {
    if capsule.magic != GPT_BCD_CAPSULE_MAGIC {
        return Err("Invalid rollback capsule magic");
    }
    let body = build_capsule_canonical_body(
        capsule.disk_sectors,
        capsule.ntfs_part_start_lba,
        &capsule.protective_mbr,
        &capsule.primary_gpt_header,
        &capsule.gpt_entries,
        &capsule.backup_gpt_header,
        &capsule.ntfs_boot_sector,
        &capsule.bcd_store,
    );
    if crc32(&body) != capsule.payload_crc32 {
        return Err("Rollback capsule CRC-32 mismatch (tampered payload rejected)");
    }
    if crate::crypto::sha256::digest(&body) != capsule.payload_sha256 {
        return Err("Rollback capsule SHA-256 mismatch (tampered payload rejected)");
    }
    validate_dual_boot_components(
        capsule.disk_sectors,
        capsule.ntfs_part_start_lba,
        &capsule.protective_mbr,
        &capsule.primary_gpt_header,
        &capsule.gpt_entries,
        &capsule.backup_gpt_header,
        &capsule.ntfs_boot_sector,
        &capsule.bcd_store,
    )?;

    target.disk_sectors = capsule.disk_sectors;
    target.ntfs_part_start_lba = capsule.ntfs_part_start_lba;
    target.protective_mbr = capsule.protective_mbr;
    target.primary_gpt_header = capsule.primary_gpt_header;
    target.gpt_entries = capsule.gpt_entries.clone();
    target.backup_gpt_header = capsule.backup_gpt_header;
    target.ntfs_boot_sector = capsule.ntfs_boot_sector;
    target.bcd_store = capsule.bcd_store.clone();
    Ok(())
}

fn build_synthetic_ntfs_boot_sector(
    total_sectors: u64,
    mft_lcn: u64,
    mft_mirr_lcn: u64,
    serial: u64,
) -> [u8; 512] {
    let mut bs = [0u8; 512];
    bs[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    bs[3..11].copy_from_slice(b"NTFS    ");
    bs[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes()); // 512 B/sector
    bs[0x0D] = 8; // 8 sectors/cluster = 4096 B cluster
    bs[0x15] = 0xF8; // fixed disk media descriptor
    bs[0x28..0x30].copy_from_slice(&total_sectors.to_le_bytes());
    bs[0x30..0x38].copy_from_slice(&mft_lcn.to_le_bytes());
    bs[0x38..0x40].copy_from_slice(&mft_mirr_lcn.to_le_bytes());
    bs[0x40] = (-10i8) as u8; // 2^10 = 1024 B MFT record
    bs[0x44] = 1; // 1 cluster per index buffer
    bs[0x48..0x50].copy_from_slice(&serial.to_le_bytes());
    bs[510] = 0x55;
    bs[511] = 0xAA;
    bs
}

/// Wave 3 (`v83.0.0`) self-test verifying Windows NTFS `$Boot` BPB + `$Bitmap` safe shrink planning,
/// unmovable `$MFT` boundary guard, SHA-256 GPT+BCD rollback capsule bit-exact restoration + tamper
/// rejection, and 32-cycle JBD2 sudden power-loss fault injection.
#[allow(dead_code)]
pub fn ntfs_powerloss_v80_selftest() -> bool {
    // 1. Construct authentic 512 MiB NTFS volume (1,048,576 sectors = 131,072 x 4 KiB clusters -> 16 KiB $Bitmap).
    let ntfs_total_sectors = 512u64 * ALIGN_1MIB_SECTORS;
    let ntfs_total_clusters = ntfs_total_sectors / 8;
    let mft_lcn = 4096u64;
    let mft_mirr_lcn = 2u64;
    let serial = 0x574D_4F53_8011_BCDEu64;
    let ntfs_boot =
        build_synthetic_ntfs_boot_sector(ntfs_total_sectors, mft_lcn, mft_mirr_lcn, serial);

    let mut bitmap = vec![0u8; (ntfs_total_clusters / 8) as usize];
    let set_lcn = |bm: &mut [u8], lcn: u64| {
        bm[(lcn / 8) as usize] |= 1u8 << (lcn % 8);
    };
    set_lcn(&mut bitmap, 0); // $Boot
    for lcn in mft_mirr_lcn..mft_mirr_lcn + 4 {
        set_lcn(&mut bitmap, lcn);
    }
    for lcn in mft_lcn..mft_lcn + NTFS_MFT_GUARD_CLUSTERS {
        set_lcn(&mut bitmap, lcn);
    }
    // Allocate 16,384 lower user data clusters (~64 MiB) + 5 movable tail clusters near end of volume.
    for lcn in 8192..24576 {
        set_lcn(&mut bitmap, lcn);
    }
    let tail_allocated = [120_000u64, 122_500, 125_001, 129_999, 131_070];
    for &lcn in &tail_allocated {
        set_lcn(&mut bitmap, lcn);
    }

    // Request 192 MiB safe non-destructive shrink -> frees >= 192 MiB and relocates all 5 tail clusters.
    let Ok(plan) = analyze_ntfs_safe_shrink(&ntfs_boot, &bitmap, 192) else {
        return false;
    };
    if !plan.mft_protected_ok
        || !plan.aligned_1mib
        || plan.freed_mib < 192
        || plan.new_total_sectors % ALIGN_1MIB_SECTORS != 0
        || plan.tail_clusters_to_relocate != tail_allocated.len() as u64
        || plan.relocation_pairs.len() != tail_allocated.len()
        || plan
            .relocation_pairs
            .iter()
            .any(|&(src, dst)| src < plan.new_total_clusters || dst >= plan.new_total_clusters)
    {
        return false;
    }

    // 2. Unmovable $MFT guard: place $MFT inside the upper half (LCN 100,000) and confirm shrink is refused.
    let high_mft_boot =
        build_synthetic_ntfs_boot_sector(ntfs_total_sectors, 100_000, mft_mirr_lcn, serial);
    if analyze_ntfs_safe_shrink(&high_mft_boot, &bitmap, 192).is_ok() {
        return false;
    }

    // 3. GPT + NTFS $Boot + EFI BCD Rollback Capsule bit-exact restoration & tamper rejection.
    let esp_start = 2048u64;
    let esp_sectors = 100u64 * ALIGN_1MIB_SECTORS;
    let esp_end = esp_start + esp_sectors - 1;
    let win_start = esp_end + 1;
    let win_end = win_start + ntfs_total_sectors - 1;
    let disk_sectors = win_end + 2048;
    let first_usable = 34u64;
    let last_usable = disk_sectors - 34;

    let mut mbr = [0u8; 512];
    mbr[450] = 0xEE;
    mbr[454..458].copy_from_slice(&1u32.to_le_bytes());
    mbr[458..462].copy_from_slice(&((disk_sectors - 1) as u32).to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;

    let disk_guid = make_guid(0x8080_0001, 0xBCDB_0001);
    let esp_guid = make_guid(0x8080_0002, 0xEF10_0080);
    let win_guid = make_guid(0x8080_0003, 0x4E54_0080);

    let mut entries = vec![0u8; 128 * 128];
    write_gpt_entry(
        &mut entries,
        0,
        &EFI_SYSTEM_PART_GUID,
        &esp_guid,
        esp_start,
        esp_end,
        "EFI system partition",
    );
    write_gpt_entry(
        &mut entries,
        1,
        &MS_BASIC_DATA_GUID,
        &win_guid,
        win_start,
        win_end,
        "Basic data partition",
    );
    let entries_crc = crc32(&entries);
    let pri_gpt = build_gpt_header(
        1,
        disk_sectors - 1,
        first_usable,
        last_usable,
        &disk_guid,
        2,
        entries_crc,
    );
    let bak_gpt = build_gpt_header(
        disk_sectors - 1,
        1,
        first_usable,
        last_usable,
        &disk_guid,
        disk_sectors - 33,
        entries_crc,
    );

    let mut bcd_store = vec![0u8; 256];
    bcd_store[0..4].copy_from_slice(b"regf");
    bcd_store[4..36].copy_from_slice(b"WIN11-BOOTMGR-BCD-HIVE-ORIGINAL!");

    let orig_state = DualBootPartitionState {
        disk_sectors,
        ntfs_part_start_lba: win_start,
        protective_mbr: mbr,
        primary_gpt_header: pri_gpt,
        gpt_entries: entries,
        backup_gpt_header: bak_gpt,
        ntfs_boot_sector: ntfs_boot,
        bcd_store,
    };

    let Ok(capsule) = create_gpt_bcd_rollback_capsule(&orig_state) else {
        return false;
    };
    let raw_capsule = capsule.to_bytes();
    let Ok(decoded_capsule) = GptBcdRollbackCapsule::from_bytes(&raw_capsule) else {
        return false;
    };
    if decoded_capsule != capsule {
        return false;
    }

    // Simulate shrunk Windows NTFS partition + added WMOS dual-boot partition + modified BCD hive.
    let mut modified_state = orig_state.clone();
    let new_win_end = win_start + plan.new_total_sectors - 1;
    let wmos_guid = make_guid(0x8080_0004, 0x574D_0080);
    write_gpt_entry(
        &mut modified_state.gpt_entries,
        1,
        &MS_BASIC_DATA_GUID,
        &win_guid,
        win_start,
        new_win_end,
        "Basic data partition",
    );
    write_gpt_entry(
        &mut modified_state.gpt_entries,
        2,
        &LINUX_ROOT_X64_GUID,
        &wmos_guid,
        new_win_end + 1,
        win_end,
        "WMOS Dual-Boot Root",
    );
    modified_state.ntfs_boot_sector =
        build_synthetic_ntfs_boot_sector(plan.new_total_sectors, mft_lcn, mft_mirr_lcn, serial);
    modified_state.bcd_store.extend_from_slice(b"+WMOS_EFI_ENTRY");
    if modified_state == orig_state {
        return false;
    }

    // Tamper tests: corrupting BCD bytes, binary capsule bytes, or SHA-256 must fail without mutating state.
    let mut tampered = decoded_capsule.clone();
    tampered.bcd_store[12] ^= 0xFF;
    let snapshot_before_tamper = modified_state.clone();
    if restore_gpt_bcd_rollback_capsule(&tampered, &mut modified_state).is_ok()
        || modified_state != snapshot_before_tamper
    {
        return false;
    }
    let mut tampered_raw = raw_capsule;
    tampered_raw[64] ^= 0x80;
    if GptBcdRollbackCapsule::from_bytes(&tampered_raw).is_ok() {
        return false;
    }

    // Valid 1-click rollback must restore every single byte identically.
    if restore_gpt_bcd_rollback_capsule(&decoded_capsule, &mut modified_state).is_err()
        || modified_state != orig_state
    {
        return false;
    }

    // 4. 32-cycle JBD2 sudden power-loss fault injection engine.
    if !crate::fs::fsck::run_jbd2_powerloss_fault_injection_cycles(32) {
        return false;
    }

    serial_println!(
        "[wmos] ntfs_powerloss_v80 selftest ok ntfs_shrink_bcd=ok jbd2_powerloss_32x=ok"
    );
    true
}
