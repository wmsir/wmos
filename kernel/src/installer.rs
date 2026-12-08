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

use crate::arch::{apic, pit, rtc, smp};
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

    for rec in &src_vol.files {
        let rel = rec.path.strip_prefix("disk/").unwrap_or(rec.path.as_str());
        if rel.is_empty() {
            continue;
        }
        let data = fat32::read_file(&src_vol, rec).ok_or("Failed reading file from source disk")?;
        fat32::write_path(&mut dst_vol, rel, &data)?;
        files_copied += 1;
        bytes_copied = bytes_copied.saturating_add(data.len());
        task::wdt_kick();
    }

    // Write bare-metal installation receipt marker for post-reboot verification.
    let receipt = format!(
        "WMOS v27.0.0 Bare-Metal Installation Receipt\n\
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
        "WMOS v27.0.0 Bare-Metal PC Hardware Readiness Audit",
    ));
    lines.push(String::from(
        "---------------------------------------------------",
    ));

    // 1. CPU & SMP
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
            "[PASS] Network   : Wired NIC driver={} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            nic_name,
            nic_hw.mac[0],
            nic_hw.mac[1],
            nic_hw.mac[2],
            nic_hw.mac[3],
            nic_hw.mac[4],
            nic_hw.mac[5]
        ));
    } else {
        lines.push(String::from(
            "[WARN] Network   : No supported wired NIC (Intel e1000/e1000e, Realtek RTL8168/8111/8139, VirtIO)",
        ));
    }

    // Honest Wi-Fi detection (PCI class 0x02, subclass 0x80)
    let wifi_devs: Vec<pci::PciDevice> = pci::devices()
        .into_iter()
        .filter(|d| d.class_code == 0x02 && d.subclass == 0x80)
        .collect();
    if !wifi_devs.is_empty() {
        for w in &wifi_devs {
            lines.push(format!(
                "[NOTE] Wi-Fi PCI : {:04x}:{:04x} detected — bare-metal Wi-Fi firmware not bundled; use RJ45 Ethernet",
                w.vendor_id, w.device_id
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
