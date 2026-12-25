//! Intel `iwlwifi` & Realtek `rtw88`/`rtw89` PCIe Wi-Fi Hardware Drivers (`drivers/wifi_hw.rs`).
//!
//! Provides:
//! 1. Authoritative PCIe hardware ID table and bus probing for Intel `iwlwifi` (AX200/AX201/AX210/AX211/AC9260/AC8265)
//!    and Realtek `rtw88`/`rtw89` (RTL8821CE/RTL8822BE/RTL8822CE/RTL8852AE/RTL8852BE) wireless NICs.
//! 2. Intel CSR (`CSR_HW_IF_CONFIG_REG`, `CSR_INT`, `CSR_GP_CNTRL`, `CSR_FH_TX_CONFIG`) and Realtek
//!    (`REG_SYS_FUNC_EN`, `REG_CR`) hardware register definitions and DMA ring descriptors.
//! 3. Intel `IWL\n` TLV uCode firmware parser and `WMOSFW1\0` SHA-256 verified firmware manifest validator.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::mem::{align_of, size_of};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::crypto;
use crate::crypto::hmac::{ct_eq, hmac_sha256, pbkdf2_hmac_sha256};
use crate::crypto::sha256;
use crate::drivers::{bt, pci};
use crate::fs;
use crate::serial_println;

#[allow(dead_code)]
pub const PCI_VENDOR_INTEL: u16 = 0x8086;
#[allow(dead_code)]
pub const PCI_VENDOR_REALTEK: u16 = 0x10EC;

// Intel iwlwifi PCIe Device IDs
#[allow(dead_code)]
pub const IWL_DEV_AC8265: u16 = 0x24FD;
#[allow(dead_code)]
pub const IWL_DEV_AC9260: u16 = 0x2526;
#[allow(dead_code)]
pub const IWL_DEV_AX200: u16 = 0x2723;
#[allow(dead_code)]
pub const IWL_DEV_AX201_CML: u16 = 0x02F0;
#[allow(dead_code)]
pub const IWL_DEV_AX201_TGL: u16 = 0xA0F0;
#[allow(dead_code)]
pub const IWL_DEV_AX210: u16 = 0x2725;
#[allow(dead_code)]
pub const IWL_DEV_AX211: u16 = 0x51F0;

// Realtek rtw88 / rtw89 PCIe Device IDs
#[allow(dead_code)]
pub const RTW_DEV_8821CE: u16 = 0xC821;
#[allow(dead_code)]
pub const RTW_DEV_8822BE: u16 = 0xB822;
#[allow(dead_code)]
pub const RTW_DEV_8822CE: u16 = 0xC822;
#[allow(dead_code)]
pub const RTW_DEV_8852AE: u16 = 0x8852;
#[allow(dead_code)]
pub const RTW_DEV_8852BE: u16 = 0xB852;

// Intel iwlwifi Control & Status Register (CSR) MMIO offsets
#[allow(dead_code)]
pub const CSR_HW_IF_CONFIG_REG: u32 = 0x000;
#[allow(dead_code)]
pub const CSR_INT_COALESCING: u32 = 0x004;
#[allow(dead_code)]
pub const CSR_INT: u32 = 0x008;
#[allow(dead_code)]
pub const CSR_INT_MASK: u32 = 0x00C;
#[allow(dead_code)]
pub const CSR_FH_INT_STATUS: u32 = 0x010;
#[allow(dead_code)]
pub const CSR_RESET: u32 = 0x020;
#[allow(dead_code)]
pub const CSR_GP_CNTRL: u32 = 0x024;
#[allow(dead_code)]
pub const CSR_HW_REV: u32 = 0x028;
#[allow(dead_code)]
pub const CSR_EEPROM_REG: u32 = 0x02C;
#[allow(dead_code)]
pub const CSR_FH_TX_CONFIG: u32 = 0x1D00;

// Intel CSR bit definitions
#[allow(dead_code)]
pub const CSR_GP_CNTRL_MAC_CLOCK_READY: u32 = 1 << 0;
#[allow(dead_code)]
pub const CSR_GP_CNTRL_INIT_DONE: u32 = 1 << 2;
#[allow(dead_code)]
pub const CSR_GP_CNTRL_MAC_ACCESS_REQ: u32 = 1 << 3;
#[allow(dead_code)]
pub const CSR_GP_CNTRL_HW_RF_KILL_SW: u32 = 1 << 27;
#[allow(dead_code)]
pub const CSR_INT_BIT_ALIVE: u32 = 1 << 0;
#[allow(dead_code)]
pub const CSR_INT_BIT_FH_RX: u32 = 1 << 3;
#[allow(dead_code)]
pub const CSR_INT_BIT_RF_KILL: u32 = 1 << 7;
#[allow(dead_code)]
pub const CSR_INT_BIT_SW_ERR: u32 = 1 << 25;
#[allow(dead_code)]
pub const CSR_INT_BIT_FH_TX: u32 = 1 << 31;
#[allow(dead_code)]
pub const CSR_FH_TX_CHNL_DMA_ENABLE: u32 = 1 << 31;

// Realtek rtw88 / rtw89 MMIO register offsets
#[allow(dead_code)]
pub const REG_SYS_FUNC_EN: u32 = 0x0002;
#[allow(dead_code)]
pub const REG_APS_FSMCO: u32 = 0x0004;
#[allow(dead_code)]
pub const REG_SYS_CLKR: u32 = 0x0008;
#[allow(dead_code)]
pub const REG_HIMR0: u32 = 0x00B0;
#[allow(dead_code)]
pub const REG_HISR0: u32 = 0x00B4;
#[allow(dead_code)]
pub const REG_CR: u32 = 0x0100;
#[allow(dead_code)]
pub const RTW89_REG_PCIE_INIT_CFG1: u32 = 0x1000;
#[allow(dead_code)]
pub const RTW89_REG_TXBD_RWPTR_CLR1: u32 = 0x1014;

// Realtek REG_SYS_FUNC_EN / REG_CR control flags
#[allow(dead_code)]
pub const REG_SYS_FUNC_EN_BB_GLB_RST: u16 = 1 << 0;
#[allow(dead_code)]
pub const REG_SYS_FUNC_EN_BB_RSTB: u16 = 1 << 1;
#[allow(dead_code)]
pub const REG_SYS_FUNC_EN_PCIEA: u16 = 1 << 6;
#[allow(dead_code)]
pub const REG_SYS_FUNC_EN_CPUEN: u16 = 1 << 10;
#[allow(dead_code)]
pub const REG_SYS_FUNC_EN_ELDR: u16 = 1 << 12;

#[allow(dead_code)]
pub const REG_CR_HCI_TXDMA_EN: u16 = 1 << 0;
#[allow(dead_code)]
pub const REG_CR_HCI_RXDMA_EN: u16 = 1 << 1;
#[allow(dead_code)]
pub const REG_CR_TXDMA_EN: u16 = 1 << 2;
#[allow(dead_code)]
pub const REG_CR_RXDMA_EN: u16 = 1 << 3;
#[allow(dead_code)]
pub const REG_CR_PROTOCOL_EN: u16 = 1 << 4;
#[allow(dead_code)]
pub const REG_CR_SCHEDULE_EN: u16 = 1 << 5;
#[allow(dead_code)]
pub const REG_CR_MACTXEN: u16 = 1 << 6;
#[allow(dead_code)]
pub const REG_CR_MACRXEN: u16 = 1 << 7;
#[allow(dead_code)]
pub const REG_CR_ENSEC: u16 = 1 << 9;

// Firmware header constants
#[allow(dead_code)]
pub const IWL_TLV_UCODE_MAGIC: [u8; 4] = *b"IWL\n";
#[allow(dead_code)]
pub const IWL_TLV_HEADER_LEN: usize = 88;
#[allow(dead_code)]
pub const IWL_UCODE_TLV_INST: u32 = 1;
#[allow(dead_code)]
pub const IWL_UCODE_TLV_DATA: u32 = 2;
#[allow(dead_code)]
pub const IWL_UCODE_TLV_INIT: u32 = 3;
#[allow(dead_code)]
pub const IWL_UCODE_TLV_SEC_RT: u32 = 19;
#[allow(dead_code)]
pub const IWL_UCODE_TLV_SEC_INIT: u32 = 20;
#[allow(dead_code)]
pub const IWL_UCODE_TLV_FW_VERSION: u32 = 43;

#[allow(dead_code)]
pub const WMOS_FW_MAGIC: [u8; 8] = *b"WMOSFW1\0";
#[allow(dead_code)]
pub const WMOS_FW_HEADER_LEN: usize = 48;

static WIFI_HW_SELFTEST_OK: AtomicBool = AtomicBool::new(false);

/// PCIe wireless driver family classification.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WifiDriverKind {
    Iwlwifi,
    Rtw88,
    Rtw89,
    Generic80211,
}

impl WifiDriverKind {
    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Iwlwifi => "iwlwifi",
            Self::Rtw88 => "rtw88",
            Self::Rtw89 => "rtw89",
            Self::Generic80211 => "generic-80211",
        }
    }
}

/// Static hardware match entry in the WMOS PCIe Wi-Fi chip database.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WifiChipSpec {
    pub vendor_id: u16,
    pub device_id: u16,
    pub driver: WifiDriverKind,
    pub chip_name: &'static str,
    pub fw_image_name: &'static str,
    pub dma_tx_rings: u16,
    pub dma_rx_rings: u16,
}

/// Probed PCIe Wi-Fi hardware controller descriptor.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WifiHwDevice {
    pub vendor_id: u16,
    pub device_id: u16,
    pub driver: WifiDriverKind,
    pub chip_name: &'static str,
    pub bar0: u64,
    pub irq: u8,
    pub fw_image_name: &'static str,
    pub dma_tx_rings: u16,
    pub dma_rx_rings: u16,
}

const WIFI_CHIP_TABLE: [WifiChipSpec; 12] = [
    WifiChipSpec {
        vendor_id: PCI_VENDOR_INTEL,
        device_id: IWL_DEV_AX200,
        driver: WifiDriverKind::Iwlwifi,
        chip_name: "Intel Wi-Fi 6 AX200",
        fw_image_name: "iwlwifi-cc-a0-77.ucode",
        dma_tx_rings: 32,
        dma_rx_rings: 2,
    },
    WifiChipSpec {
        vendor_id: PCI_VENDOR_INTEL,
        device_id: IWL_DEV_AX201_CML,
        driver: WifiDriverKind::Iwlwifi,
        chip_name: "Intel Wi-Fi 6 AX201 (CNVi)",
        fw_image_name: "iwlwifi-QuZ-a0-hr-b0-77.ucode",
        dma_tx_rings: 32,
        dma_rx_rings: 2,
    },
    WifiChipSpec {
        vendor_id: PCI_VENDOR_INTEL,
        device_id: IWL_DEV_AX201_TGL,
        driver: WifiDriverKind::Iwlwifi,
        chip_name: "Intel Wi-Fi 6 AX201 (CNVi)",
        fw_image_name: "iwlwifi-QuZ-a0-hr-b0-77.ucode",
        dma_tx_rings: 32,
        dma_rx_rings: 2,
    },
    WifiChipSpec {
        vendor_id: PCI_VENDOR_INTEL,
        device_id: IWL_DEV_AX210,
        driver: WifiDriverKind::Iwlwifi,
        chip_name: "Intel Wi-Fi 6E AX210",
        fw_image_name: "iwlwifi-ty-a0-gf-a0-86.ucode",
        dma_tx_rings: 32,
        dma_rx_rings: 2,
    },
    WifiChipSpec {
        vendor_id: PCI_VENDOR_INTEL,
        device_id: IWL_DEV_AX211,
        driver: WifiDriverKind::Iwlwifi,
        chip_name: "Intel Wi-Fi 6E AX211 (CNVi)",
        fw_image_name: "iwlwifi-so-a0-gf-a0-86.ucode",
        dma_tx_rings: 32,
        dma_rx_rings: 2,
    },
    WifiChipSpec {
        vendor_id: PCI_VENDOR_INTEL,
        device_id: IWL_DEV_AC9260,
        driver: WifiDriverKind::Iwlwifi,
        chip_name: "Intel Wireless-AC 9260",
        fw_image_name: "iwlwifi-9260-th-b0-jf-b0-46.ucode",
        dma_tx_rings: 31,
        dma_rx_rings: 1,
    },
    WifiChipSpec {
        vendor_id: PCI_VENDOR_INTEL,
        device_id: IWL_DEV_AC8265,
        driver: WifiDriverKind::Iwlwifi,
        chip_name: "Intel Dual Band Wireless-AC 8265",
        fw_image_name: "iwlwifi-8265-36.ucode",
        dma_tx_rings: 31,
        dma_rx_rings: 1,
    },
    WifiChipSpec {
        vendor_id: PCI_VENDOR_REALTEK,
        device_id: RTW_DEV_8821CE,
        driver: WifiDriverKind::Rtw88,
        chip_name: "Realtek RTL8821CE 802.11ac",
        fw_image_name: "rtw88/rtw8821c_fw.bin",
        dma_tx_rings: 8,
        dma_rx_rings: 1,
    },
    WifiChipSpec {
        vendor_id: PCI_VENDOR_REALTEK,
        device_id: RTW_DEV_8822BE,
        driver: WifiDriverKind::Rtw88,
        chip_name: "Realtek RTL8822BE 802.11ac",
        fw_image_name: "rtw88/rtw8822b_fw.bin",
        dma_tx_rings: 8,
        dma_rx_rings: 1,
    },
    WifiChipSpec {
        vendor_id: PCI_VENDOR_REALTEK,
        device_id: RTW_DEV_8822CE,
        driver: WifiDriverKind::Rtw88,
        chip_name: "Realtek RTL8822CE 802.11ac",
        fw_image_name: "rtw88/rtw8822c_fw.bin",
        dma_tx_rings: 8,
        dma_rx_rings: 1,
    },
    WifiChipSpec {
        vendor_id: PCI_VENDOR_REALTEK,
        device_id: RTW_DEV_8852AE,
        driver: WifiDriverKind::Rtw89,
        chip_name: "Realtek RTL8852AE Wi-Fi 6",
        fw_image_name: "rtw89/rtw8852a_fw.bin",
        dma_tx_rings: 12,
        dma_rx_rings: 2,
    },
    WifiChipSpec {
        vendor_id: PCI_VENDOR_REALTEK,
        device_id: RTW_DEV_8852BE,
        driver: WifiDriverKind::Rtw89,
        chip_name: "Realtek RTL8852BE Wi-Fi 6",
        fw_image_name: "rtw89/rtw8852b_fw.bin",
        dma_tx_rings: 12,
        dma_rx_rings: 2,
    },
];

/// Intel `iwlwifi` Transmit Buffer entry inside a 256-byte Gen2 TFD.
#[allow(dead_code)]
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct IwlTfdTb {
    pub phys_addr: u64,
    pub len_flags: u32,
    pub reserved: u32,
}

/// Intel `iwlwifi` 256-byte aligned Transmit Frame Descriptor (`TFD`).
#[allow(dead_code)]
#[repr(C, align(256))]
#[derive(Clone, Copy)]
pub struct IwlTfd {
    pub num_tbs: u16,
    pub reserved: [u16; 3],
    pub meta: u64,
    pub tbs: [IwlTfdTb; 15],
}

/// Intel `iwlwifi` Receive Buffer Descriptor (`16`-byte aligned).
#[allow(dead_code)]
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct IwlRxRbDesc {
    pub phys_addr: u64,
    pub vid_flags: u32,
    pub reserved: u32,
}

/// Realtek `rtw88`/`rtw89` PCIe Transmit Buffer Descriptor (`TXBD`, `16`-byte aligned).
#[allow(dead_code)]
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RtwTxBd {
    pub tx_buf_size: u16,
    pub psb_len: u16,
    pub dma_addr_lo: u32,
    pub dma_addr_hi: u32,
    pub reserved: u32,
}

/// Realtek `rtw88`/`rtw89` PCIe Receive Buffer Descriptor (`RXBD`, `16`-byte aligned).
#[allow(dead_code)]
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct RtwRxBd {
    pub rx_buf_size: u16,
    pub flags: u16,
    pub dma_addr_lo: u32,
    pub dma_addr_hi: u32,
    pub reserved: u32,
}

/// Hardware DMA ring geometry and alignment constraints per driver family.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WifiDmaRingSpec {
    pub tx_desc_size: usize,
    pub tx_desc_align: usize,
    pub rx_desc_size: usize,
    pub rx_desc_align: usize,
    pub ring_base_align: usize,
    pub tx_ring_depth: u16,
    pub rx_ring_depth: u16,
}

/// Returns the DMA descriptor and ring alignment specification for `driver`.
#[allow(dead_code)]
pub const fn dma_ring_spec(driver: WifiDriverKind) -> WifiDmaRingSpec {
    match driver {
        WifiDriverKind::Iwlwifi => WifiDmaRingSpec {
            tx_desc_size: size_of::<IwlTfd>(),
            tx_desc_align: align_of::<IwlTfd>(),
            rx_desc_size: size_of::<IwlRxRbDesc>(),
            rx_desc_align: align_of::<IwlRxRbDesc>(),
            ring_base_align: 4096,
            tx_ring_depth: 256,
            rx_ring_depth: 256,
        },
        WifiDriverKind::Rtw88 | WifiDriverKind::Rtw89 => WifiDmaRingSpec {
            tx_desc_size: size_of::<RtwTxBd>(),
            tx_desc_align: align_of::<RtwTxBd>(),
            rx_desc_size: size_of::<RtwRxBd>(),
            rx_desc_align: align_of::<RtwRxBd>(),
            ring_base_align: 4096,
            tx_ring_depth: 128,
            rx_ring_depth: 128,
        },
        WifiDriverKind::Generic80211 => WifiDmaRingSpec {
            tx_desc_size: size_of::<RtwTxBd>(),
            tx_desc_align: align_of::<RtwTxBd>(),
            rx_desc_size: size_of::<RtwRxBd>(),
            rx_desc_align: align_of::<RtwRxBd>(),
            ring_base_align: 4096,
            tx_ring_depth: 64,
            rx_ring_depth: 64,
        },
    }
}

/// Checks whether a candidate DMA ring base physical address and ring depth satisfy hardware alignment rules.
#[allow(dead_code)]
pub const fn validate_dma_ring_layout(spec: &WifiDmaRingSpec, base_phys: u64, depth: u16) -> bool {
    let align_ok = spec.ring_base_align.is_power_of_two()
        && (base_phys & ((spec.ring_base_align as u64) - 1)) == 0;
    let desc_ok = spec.tx_desc_align.is_power_of_two()
        && spec.rx_desc_align.is_power_of_two()
        && spec.tx_desc_size % spec.tx_desc_align == 0
        && spec.rx_desc_size % spec.rx_desc_align == 0;
    let depth_ok = depth >= 16 && depth.is_power_of_two();
    align_ok && desc_ok && depth_ok
}

/// Returns whether Intel `CSR_GP_CNTRL` reports MAC clock ready and hardware init complete.
#[allow(dead_code)]
pub const fn iwl_csr_mac_ready(gp_cntrl: u32) -> bool {
    let needed = CSR_GP_CNTRL_MAC_CLOCK_READY | CSR_GP_CNTRL_INIT_DONE;
    (gp_cntrl & needed) == needed
}

/// Returns whether Intel `CSR_GP_CNTRL` indicates the hardware RF-kill switch is engaged (bit 27 == 0).
#[allow(dead_code)]
pub const fn iwl_csr_rfkill_engaged(gp_cntrl: u32) -> bool {
    (gp_cntrl & CSR_GP_CNTRL_HW_RF_KILL_SW) == 0
}

/// Returns the Realtek `REG_CR` enable mask for PCIe TX/RX DMA + MAC + security engines.
#[allow(dead_code)]
pub const fn rtw_cr_enable_mask() -> u16 {
    REG_CR_HCI_TXDMA_EN
        | REG_CR_HCI_RXDMA_EN
        | REG_CR_TXDMA_EN
        | REG_CR_RXDMA_EN
        | REG_CR_PROTOCOL_EN
        | REG_CR_SCHEDULE_EN
        | REG_CR_MACTXEN
        | REG_CR_MACRXEN
        | REG_CR_ENSEC
}

/// Parsed TLV section record inside an Intel `iwlwifi` uCode container.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IwlTlvSection {
    pub tlv_type: u32,
    pub offset: usize,
    pub len: usize,
}

/// Parsed Intel `IWL\n` TLV firmware header and section table.
#[allow(dead_code)]
#[derive(Clone)]
pub struct IwlTlvFirmware {
    pub description: String,
    pub version: u32,
    pub build: u32,
    pub sections: Vec<IwlTlvSection>,
    pub total_payload_bytes: usize,
}

/// Parsed `WMOSFW1\0` firmware manifest verified with SHA-256.
#[allow(dead_code)]
#[derive(Clone)]
pub struct WmosFwManifest {
    pub vendor: String,
    pub version: String,
    pub chip: String,
    pub payload_offset: usize,
    pub payload_len: usize,
    pub sha256: [u8; 32],
    pub verified: bool,
}

/// Looks up a known Intel `iwlwifi` or Realtek `rtw88`/`rtw89` chip by PCI vendor/device ID.
#[allow(dead_code)]
pub fn lookup_chip(vendor_id: u16, device_id: u16) -> Option<WifiChipSpec> {
    for &entry in &WIFI_CHIP_TABLE {
        if entry.vendor_id == vendor_id && entry.device_id == device_id {
            return Some(entry);
        }
    }
    None
}

/// Returns the number of explicitly supported Intel and Realtek PCIe Wi-Fi chip IDs.
#[allow(dead_code)]
pub const fn supported_chip_count() -> usize {
    WIFI_CHIP_TABLE.len()
}

/// Probes all enumerated PCIe functions for Intel `iwlwifi`, Realtek `rtw88`/`rtw89`, or generic 802.11 NICs.
#[allow(dead_code)]
pub fn probe_all() -> Vec<WifiHwDevice> {
    let mut found = Vec::new();
    for dev in pci::devices() {
        if dev.class_code != 0x02 {
            continue;
        }
        if let Some(spec) = lookup_chip(dev.vendor_id, dev.device_id) {
            let bar0 = pci::read_bar64(dev.bus, dev.device, dev.function, 0);
            found.push(WifiHwDevice {
                vendor_id: dev.vendor_id,
                device_id: dev.device_id,
                driver: spec.driver,
                chip_name: spec.chip_name,
                bar0,
                irq: dev.irq_line,
                fw_image_name: spec.fw_image_name,
                dma_tx_rings: spec.dma_tx_rings,
                dma_rx_rings: spec.dma_rx_rings,
            });
        } else if dev.subclass == 0x80 {
            let bar0 = pci::read_bar64(dev.bus, dev.device, dev.function, 0);
            found.push(WifiHwDevice {
                vendor_id: dev.vendor_id,
                device_id: dev.device_id,
                driver: WifiDriverKind::Generic80211,
                chip_name: "Generic 802.11 Wireless Controller",
                bar0,
                irq: dev.irq_line,
                fw_image_name: "generic-80211.fw",
                dma_tx_rings: 4,
                dma_rx_rings: 1,
            });
        }
    }
    found
}

/// Parses and validates an Intel `iwlwifi` TLV uCode firmware image (`zero == 0`, magic `IWL\n`).
#[allow(dead_code)]
pub fn parse_iwl_tlv_fw(blob: &[u8]) -> Option<IwlTlvFirmware> {
    if blob.len() < IWL_TLV_HEADER_LEN {
        return None;
    }
    let zero = u32::from_le_bytes([blob[0], blob[1], blob[2], blob[3]]);
    if zero != 0 || blob[4..8] != IWL_TLV_UCODE_MAGIC {
        return None;
    }

    let raw_desc = &blob[8..72];
    let nul_pos = raw_desc.iter().position(|&b| b == 0).unwrap_or(raw_desc.len());
    let description = String::from(String::from_utf8_lossy(&raw_desc[..nul_pos]));
    let version = u32::from_le_bytes([blob[72], blob[73], blob[74], blob[75]]);
    let build = u32::from_le_bytes([blob[76], blob[77], blob[78], blob[79]]);

    let mut sections = Vec::new();
    let mut total_payload_bytes = 0usize;
    let mut pos = IWL_TLV_HEADER_LEN;

    while pos < blob.len() {
        if pos + 8 > blob.len() {
            return None;
        }
        let tlv_type = u32::from_le_bytes([blob[pos], blob[pos + 1], blob[pos + 2], blob[pos + 3]]);
        let tlv_len =
            u32::from_le_bytes([blob[pos + 4], blob[pos + 5], blob[pos + 6], blob[pos + 7]])
                as usize;
        let data_off = pos.checked_add(8)?;
        let data_end = data_off.checked_add(tlv_len)?;
        if data_end > blob.len() {
            return None;
        }

        sections.push(IwlTlvSection {
            tlv_type,
            offset: data_off,
            len: tlv_len,
        });
        total_payload_bytes = total_payload_bytes.checked_add(tlv_len)?;

        let padded = (tlv_len.checked_add(3)?) & !3usize;
        let next_pos = data_off.checked_add(padded)?;
        if next_pos > blob.len() {
            return None;
        }
        pos = next_pos;
    }

    Some(IwlTlvFirmware {
        description,
        version,
        build,
        sections,
        total_payload_bytes,
    })
}

/// Parses and SHA-256 verifies a `WMOSFW1\0` firmware manifest container.
#[allow(dead_code)]
pub fn parse_wmos_fw_manifest(raw: &[u8]) -> Option<WmosFwManifest> {
    if raw.len() < WMOS_FW_HEADER_LEN || raw[0..8] != WMOS_FW_MAGIC {
        return None;
    }
    let hdr_len = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]) as usize;
    let pay_len = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
    let expected_sha = &raw[16..48];

    let payload_offset = WMOS_FW_HEADER_LEN.checked_add(hdr_len)?;
    let total_len = payload_offset.checked_add(pay_len)?;
    if total_len != raw.len() {
        return None;
    }

    let meta_str = core::str::from_utf8(&raw[WMOS_FW_HEADER_LEN..payload_offset]).ok()?;
    let payload = &raw[payload_offset..];
    let digest = sha256::digest(payload);
    let verified = ct_eq(&digest, expected_sha);

    let mut vendor = String::from("generic-80211");
    let mut version = String::from("1.0");
    let mut chip = String::from("unknown");
    for line in meta_str.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "vendor" => vendor = String::from(v.trim()),
                "version" => version = String::from(v.trim()),
                "chip" => chip = String::from(v.trim()),
                _ => {}
            }
        }
    }

    Some(WmosFwManifest {
        vendor,
        version,
        chip,
        payload_offset,
        payload_len: pay_len,
        sha256: digest,
        verified,
    })
}

fn build_test_iwl_tlv_blob() -> Vec<u8> {
    let mut blob = Vec::with_capacity(144);
    blob.extend_from_slice(&0u32.to_le_bytes());
    blob.extend_from_slice(&IWL_TLV_UCODE_MAGIC);

    let mut desc = [0u8; 64];
    let label = b"WMOS-AX210-TLV-uCode";
    desc[..label.len()].copy_from_slice(label);
    blob.extend_from_slice(&desc);

    blob.extend_from_slice(&86u32.to_le_bytes()); // API version 86
    blob.extend_from_slice(&2026u32.to_le_bytes()); // build
    blob.extend_from_slice(&[0u8; 8]); // reserved

    // Section 1: IWL_UCODE_TLV_FW_VERSION (6 bytes -> padded to 8 bytes)
    let fw_ver_payload = [0x56u8, 0x00, 0x01, 0x00, 0x2A, 0x00];
    blob.extend_from_slice(&IWL_UCODE_TLV_FW_VERSION.to_le_bytes());
    blob.extend_from_slice(&(fw_ver_payload.len() as u32).to_le_bytes());
    blob.extend_from_slice(&fw_ver_payload);
    blob.extend_from_slice(&[0u8; 2]); // 4-byte alignment padding

    // Section 2: IWL_UCODE_TLV_SEC_RT (16 bytes)
    let sec_rt_payload = [0xA5u8; 16];
    blob.extend_from_slice(&IWL_UCODE_TLV_SEC_RT.to_le_bytes());
    blob.extend_from_slice(&(sec_rt_payload.len() as u32).to_le_bytes());
    blob.extend_from_slice(&sec_rt_payload);
    blob
}

fn build_test_wmos_fw_manifest(payload: &[u8]) -> Vec<u8> {
    let meta = b"vendor=intel-iwlwifi\nchip=AX210\nversion=86.2026\n";
    let digest = sha256::digest(payload);
    let mut raw = Vec::with_capacity(WMOS_FW_HEADER_LEN + meta.len() + payload.len());
    raw.extend_from_slice(&WMOS_FW_MAGIC);
    raw.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    raw.extend_from_slice(&digest);
    raw.extend_from_slice(meta);
    raw.extend_from_slice(payload);
    raw
}

/// Runs hardware chip lookup (AX210 & RTL8822CE), DMA descriptor alignment, Intel TLV firmware,
/// and `WMOSFW1` SHA-256 manifest self-tests.
#[allow(dead_code)]
pub fn wifi_hw_selftest() -> bool {
    // 1. Verify PCIe chip table lookup for Intel AX210, Realtek RTL8822CE, and Realtek RTL8852BE
    let Some(ax210) = lookup_chip(PCI_VENDOR_INTEL, IWL_DEV_AX210) else {
        return false;
    };
    let Some(rtl8822ce) = lookup_chip(PCI_VENDOR_REALTEK, RTW_DEV_8822CE) else {
        return false;
    };
    let Some(rtl8852be) = lookup_chip(PCI_VENDOR_REALTEK, RTW_DEV_8852BE) else {
        return false;
    };
    if ax210.driver != WifiDriverKind::Iwlwifi
        || rtl8822ce.driver != WifiDriverKind::Rtw88
        || rtl8852be.driver != WifiDriverKind::Rtw89
        || lookup_chip(0x1234, 0xFFFF).is_some()
    {
        return false;
    }

    // 2. Verify DMA ring descriptor sizes, alignments, and ring layout guards
    let iwl_spec = dma_ring_spec(WifiDriverKind::Iwlwifi);
    let rtw_spec = dma_ring_spec(WifiDriverKind::Rtw88);
    if iwl_spec.tx_desc_size != 256
        || iwl_spec.tx_desc_align != 256
        || iwl_spec.rx_desc_size != 16
        || iwl_spec.rx_desc_align != 16
        || rtw_spec.tx_desc_size != 16
        || rtw_spec.tx_desc_align != 16
        || rtw_spec.rx_desc_size != 16
        || rtw_spec.rx_desc_align != 16
    {
        return false;
    }
    if !validate_dma_ring_layout(&iwl_spec, 0x0010_0000, iwl_spec.tx_ring_depth)
        || !validate_dma_ring_layout(&rtw_spec, 0x0020_0000, rtw_spec.rx_ring_depth)
        || validate_dma_ring_layout(&iwl_spec, 0x0010_0080, iwl_spec.tx_ring_depth)
        || validate_dma_ring_layout(&rtw_spec, 0x0020_0000, 96)
    {
        return false;
    }

    // 3. Verify Intel CSR & Realtek register helper logic
    if !iwl_csr_mac_ready(CSR_GP_CNTRL_MAC_CLOCK_READY | CSR_GP_CNTRL_INIT_DONE)
        || iwl_csr_mac_ready(CSR_GP_CNTRL_MAC_CLOCK_READY)
        || !iwl_csr_rfkill_engaged(0)
        || iwl_csr_rfkill_engaged(CSR_GP_CNTRL_HW_RF_KILL_SW)
        || (rtw_cr_enable_mask() & (REG_CR_TXDMA_EN | REG_CR_RXDMA_EN | REG_CR_ENSEC))
            != (REG_CR_TXDMA_EN | REG_CR_RXDMA_EN | REG_CR_ENSEC)
    {
        return false;
    }

    // 4. Verify Intel IWL\n TLV firmware parser + truncated image rejection
    let iwl_blob = build_test_iwl_tlv_blob();
    let Some(parsed_tlv) = parse_iwl_tlv_fw(&iwl_blob) else {
        return false;
    };
    if parsed_tlv.description != "WMOS-AX210-TLV-uCode"
        || parsed_tlv.version != 86
        || parsed_tlv.build != 2026
        || parsed_tlv.sections.len() != 2
        || parsed_tlv.sections[0].tlv_type != IWL_UCODE_TLV_FW_VERSION
        || parsed_tlv.sections[1].tlv_type != IWL_UCODE_TLV_SEC_RT
        || parsed_tlv.total_payload_bytes != 22
    {
        return false;
    }
    if parse_iwl_tlv_fw(&iwl_blob[..iwl_blob.len() - 4]).is_some() {
        return false;
    }

    // 5. Verify WMOSFW1 manifest SHA-256 integrity + 1-bit tamper rejection
    let mut manifest_raw = build_test_wmos_fw_manifest(&iwl_blob);
    let Some(manifest) = parse_wmos_fw_manifest(&manifest_raw) else {
        return false;
    };
    if !manifest.verified
        || manifest.vendor != "intel-iwlwifi"
        || manifest.chip != "AX210"
        || manifest.payload_len != iwl_blob.len()
    {
        return false;
    }
    let last_idx = manifest_raw.len() - 1;
    manifest_raw[last_idx] ^= 0x01;
    let Some(tampered) = parse_wmos_fw_manifest(&manifest_raw) else {
        return false;
    };
    if tampered.verified {
        return false;
    }

    let probed = probe_all();
    WIFI_HW_SELFTEST_OK.store(true, Ordering::Release);
    serial_println!(
        "[wmos] wifi_hw selftest ok chips={} ax210={} rtw8822ce={} tlv_secs={} wmosfw1=verified probed={}",
        supported_chip_count(),
        ax210.driver.as_str(),
        rtl8822ce.driver.as_str(),
        parsed_tlv.sections.len(),
        probed.len()
    );
    true
}

#[allow(dead_code)]
pub fn is_selftest_ok() -> bool {
    WIFI_HW_SELFTEST_OK.load(Ordering::Acquire)
}

// ============================================================================
// WMOS v76.0.0: 802.11 Hardware Scanner, Encrypted Profile Keychain,
// Intel iwlwifi TLV Integrity/TFD Ring & Realtek rtw88 H2C Firmware Chunks
// ============================================================================

/// Encrypted Wi-Fi profile store primary path on FAT32 `/disk/`.
#[allow(dead_code)]
pub const WIFI_PROFILES_DISK_PATH: &str = "/disk/wifi_profiles.enc";
/// Encrypted Wi-Fi profile store RAMFS fallback path.
#[allow(dead_code)]
pub const WIFI_PROFILES_FALLBACK_PATH: &str = "/tmp/wifi_profiles.enc";
/// Authenticated ciphertext envelope prefix (`WMOS-WIFI1:<hex>`).
#[allow(dead_code)]
pub const WIFI_PROFILE_ENC_PREFIX: &str = "WMOS-WIFI1:";

/// Extended TLV tag carrying an IEEE 802.3 CRC-32 checksum over firmware header and sections.
#[allow(dead_code)]
pub const IWL_UCODE_TLV_CRC32: u32 = 0x574D_0001;
/// Extended TLV tag carrying a 32-byte SHA-256 digest over firmware header and sections.
#[allow(dead_code)]
pub const IWL_UCODE_TLV_SHA256: u32 = 0x574D_0002;

/// Realtek `rtw88` TX descriptor queue selector for H2C firmware download (`QSEL_FW_DL`).
#[allow(dead_code)]
pub const RTW88_TX_QSEL_FW_DL: u32 = 0x12;
/// Realtek `rtw88` TX descriptor size in bytes embedded in `DW0[23:16]` (`OFFSET = 40`).
#[allow(dead_code)]
pub const RTW88_TX_DESC_OFFSET_BYTES: u32 = 40;

const WIFI_KEYCHAIN_SECRET: &[u8] = b"WMOS-WIFI-KEYCHAIN-V76-MASTER";
const WIFI_KEYCHAIN_PBKDF2_ITERS: u32 = 256;
const DMA_PAGE_SIZE: usize = 4096;

static WIFI_BT_V76_SELFTEST_OK: AtomicBool = AtomicBool::new(false);

/// IEEE 802.11 wireless security suite classification parsed from RSN IEs.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiSecurityKind {
    Open,
    Wpa2Psk,
    Wpa3Sae,
    Enterprise8021x,
}

impl WifiSecurityKind {
    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Wpa2Psk => "WPA2-PSK",
            Self::Wpa3Sae => "WPA3-SAE",
            Self::Enterprise8021x => "802.1X-Enterprise",
        }
    }

    #[allow(dead_code)]
    pub const fn to_wire_u8(self) -> u8 {
        match self {
            Self::Open => 0,
            Self::Wpa2Psk => 1,
            Self::Wpa3Sae => 2,
            Self::Enterprise8021x => 3,
        }
    }

    #[allow(dead_code)]
    pub const fn from_wire_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Open),
            1 => Some(Self::Wpa2Psk),
            2 => Some(Self::Wpa3Sae),
            3 => Some(Self::Enterprise8021x),
            _ => None,
        }
    }
}

/// Decoded IEEE 802.11 access point beacon/probe-response scan entry.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiScanResult {
    pub ssid: String,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub freq_mhz: u16,
    pub rssi_dbm: i8,
    pub security: WifiSecurityKind,
    pub wifi6_ax: bool,
}

/// Persisted Wi-Fi network credential profile stored encrypted-at-rest.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiProfile {
    pub ssid: String,
    pub passphrase: String,
    pub security: WifiSecurityKind,
    pub auto_connect: bool,
    pub priority: u8,
}

struct ScanState {
    cached: Vec<WifiScanResult>,
    rx_frames: Vec<(Vec<u8>, Option<i8>)>,
}

struct ScanLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<ScanState>>,
}

unsafe impl Sync for ScanLock {}

static WIFI_SCAN_STATE: ScanLock = ScanLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct ScanGuard<'a> {
    lock: &'a ScanLock,
    saved_if: bool,
}

impl<'a> ScanGuard<'a> {
    fn acquire(lock: &'a ScanLock) -> Self {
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
    fn state_mut(&mut self) -> &mut ScanState {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(|| ScanState {
            cached: Vec::new(),
            rx_frames: Vec::new(),
        })
    }
}

impl Drop for ScanGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// Converts an IEEE 802.11 channel number (2.4 GHz or 5 GHz) to center frequency in MHz.
#[allow(dead_code)]
pub const fn channel_to_freq_mhz(channel: u8) -> u16 {
    match channel {
        1..=13 => 2407 + (channel as u16) * 5,
        14 => 2484,
        32..=177 => 5000 + (channel as u16) * 5,
        _ => 2412,
    }
}

const fn freq_mhz_to_channel(freq_mhz: u16) -> u8 {
    if freq_mhz == 2484 {
        14
    } else if freq_mhz >= 2412 && freq_mhz <= 2472 && (freq_mhz - 2407) % 5 == 0 {
        ((freq_mhz - 2407) / 5) as u8
    } else if freq_mhz >= 5160 && freq_mhz <= 5885 && (freq_mhz - 5000) % 5 == 0 {
        ((freq_mhz - 5000) / 5) as u8
    } else {
        1
    }
}

fn parse_radiotap_prefix(raw: &[u8]) -> Option<(usize, Option<u16>, Option<i8>)> {
    if raw.len() < 8 || raw[0] != 0 || raw[1] != 0 {
        return None;
    }
    let rt_len = u16::from_le_bytes([raw[2], raw[3]]) as usize;
    if rt_len < 8 || rt_len > raw.len() {
        return None;
    }
    let present0 = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let mut off = 8usize;
    let mut cur_present = present0;
    while (cur_present & (1u32 << 31)) != 0 {
        if off + 4 > rt_len {
            return None;
        }
        cur_present = u32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
        off += 4;
    }

    let mut freq: Option<u16> = None;
    let mut rssi: Option<i8> = None;

    // Bit 0: TSFT (align 8, size 8)
    if (present0 & (1 << 0)) != 0 {
        off = (off + 7) & !7usize;
        off = off.checked_add(8)?;
    }
    // Bit 1: Flags (align 1, size 1)
    if (present0 & (1 << 1)) != 0 {
        off = off.checked_add(1)?;
    }
    // Bit 2: Rate (align 1, size 1)
    if (present0 & (1 << 2)) != 0 {
        off = off.checked_add(1)?;
    }
    // Bit 3: Channel (align 2, size 4: freq u16 + flags u16)
    if (present0 & (1 << 3)) != 0 {
        off = (off + 1) & !1usize;
        if off + 4 > rt_len {
            return None;
        }
        freq = Some(u16::from_le_bytes([raw[off], raw[off + 1]]));
        off += 4;
    }
    // Bit 4: FHSS (align 2, size 2)
    if (present0 & (1 << 4)) != 0 {
        off = (off + 1) & !1usize;
        off = off.checked_add(2)?;
    }
    // Bit 5: dBm Antenna Signal (align 1, size 1 i8)
    if (present0 & (1 << 5)) != 0 {
        if off + 1 > rt_len {
            return None;
        }
        rssi = Some(raw[off] as i8);
    }

    Some((rt_len, freq, rssi))
}

fn parse_rsn_akm_security(body: &[u8]) -> Option<WifiSecurityKind> {
    if body.len() < 8 {
        return None;
    }
    let version = u16::from_le_bytes([body[0], body[1]]);
    if version != 1 {
        return None;
    }
    // Bytes 2..6: Group Data Cipher Suite; bytes 6..8: Pairwise Cipher Suite Count
    let pw_count = u16::from_le_bytes([body[6], body[7]]) as usize;
    let akm_count_off = 8usize.checked_add(pw_count.checked_mul(4)?)?;
    if akm_count_off + 2 > body.len() {
        return None;
    }
    let akm_count = u16::from_le_bytes([body[akm_count_off], body[akm_count_off + 1]]) as usize;
    let akm_start = akm_count_off + 2;
    let akm_end = akm_start.checked_add(akm_count.checked_mul(4)?)?;
    if akm_end > body.len() {
        return None;
    }

    let mut has_sae = false;
    let mut has_ent = false;
    let mut has_psk = false;
    for i in 0..akm_count {
        let s = &body[akm_start + i * 4..akm_start + (i + 1) * 4];
        if s[0] == 0x00 && s[1] == 0x0F && s[2] == 0xAC {
            match s[3] {
                0x08 | 0x09 => has_sae = true,
                0x01 | 0x03 | 0x05 | 0x0B | 0x0C => has_ent = true,
                0x02 | 0x04 | 0x06 => has_psk = true,
                _ => {}
            }
        }
    }

    if has_sae {
        Some(WifiSecurityKind::Wpa3Sae)
    } else if has_ent {
        Some(WifiSecurityKind::Enterprise8021x)
    } else if has_psk {
        Some(WifiSecurityKind::Wpa2Psk)
    } else {
        None
    }
}

/// Parses a raw IEEE 802.11 Beacon (`FC=0x0080`) or Probe-Response (`FC=0x0050`) management
/// frame (with optional Radiotap header prefix), extracting SSID (IE 0), DS Channel (IE 3),
/// RSN WPA2/WPA3/802.1X AKM suites (IE 48), and Wi-Fi 6 HE Capabilities (IE 255 ext 35/36).
#[allow(dead_code)]
pub fn parse_beacon_frame(raw: &[u8]) -> Option<WifiScanResult> {
    let (frame_start, rt_freq, rt_rssi) = match parse_radiotap_prefix(raw) {
        Some((len, freq, rssi)) if len + 36 <= raw.len() => (len, freq, rssi),
        _ => (0usize, None, None),
    };

    let frame = &raw[frame_start..];
    if frame.len() < 36 {
        return None;
    }
    let fc = u16::from_le_bytes([frame[0], frame[1]]);
    let frame_type = (fc >> 2) & 0x03;
    let frame_subtype = (fc >> 4) & 0x0F;
    // Type 0 = Management; Subtype 8 = Beacon, Subtype 5 = Probe Response
    if frame_type != 0 || (frame_subtype != 8 && frame_subtype != 5) {
        return None;
    }

    let mut bssid = [0u8; 6];
    bssid.copy_from_slice(&frame[16..22]);

    let ies = &frame[36..];
    let mut pos = 0usize;
    let mut ssid = String::new();
    let mut has_ssid_ie = false;
    let mut channel = 0u8;
    let mut security = WifiSecurityKind::Open;
    let mut wifi6_ax = false;

    while pos < ies.len() {
        if pos + 2 > ies.len() {
            return None;
        }
        let id = ies[pos];
        let len = ies[pos + 1] as usize;
        pos += 2;
        if pos + len > ies.len() {
            return None;
        }
        let body = &ies[pos..pos + len];
        match id {
            0x00 => {
                if len > 32 {
                    return None;
                }
                has_ssid_ie = true;
                ssid = String::from(String::from_utf8_lossy(body));
            }
            0x03 if len == 1 => {
                channel = body[0];
            }
            0x3D if len >= 1 && channel == 0 => {
                // HT Operation primary channel fallback for 5 GHz beacons
                channel = body[0];
            }
            0x30 => {
                if let Some(sec) = parse_rsn_akm_security(body) {
                    security = sec;
                }
            }
            0xFF if len >= 1 => {
                // Extension Element: 35 = HE Capabilities, 36 = HE Operation (802.11ax / Wi-Fi 6)
                if body[0] == 35 || body[0] == 36 {
                    wifi6_ax = true;
                }
            }
            _ => {}
        }
        pos += len;
    }

    if !has_ssid_ie || ssid.is_empty() {
        return None;
    }

    let (eff_channel, freq_mhz) = if channel != 0 {
        (channel, rt_freq.unwrap_or_else(|| channel_to_freq_mhz(channel)))
    } else if let Some(f) = rt_freq {
        (freq_mhz_to_channel(f), f)
    } else {
        (1, 2412)
    };

    Some(WifiScanResult {
        ssid,
        bssid,
        channel: eff_channel,
        freq_mhz,
        rssi_dbm: rt_rssi.unwrap_or(-58),
        security,
        wifi6_ax,
    })
}

/// Parses an 802.11 Beacon/Probe-Response frame and applies an explicit hardware RX RSSI (dBm).
#[allow(dead_code)]
pub fn parse_beacon_frame_with_rssi(raw: &[u8], rssi_dbm: i8) -> Option<WifiScanResult> {
    let mut res = parse_beacon_frame(raw)?;
    res.rssi_dbm = rssi_dbm;
    Some(res)
}

/// Builds a standards-compliant IEEE 802.11 Beacon management frame (with optional Radiotap RSSI).
#[allow(dead_code)]
pub fn build_beacon_frame(
    ssid: &str,
    bssid: [u8; 6],
    channel: u8,
    security: WifiSecurityKind,
    wifi6_ax: bool,
    rssi_dbm: Option<i8>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(112);
    if let Some(rssi) = rssi_dbm {
        // Minimal 14-byte Radiotap header: version(1), pad(1), len(2), present(4: bit3=chan|bit5=rssi),
        // chan_freq(2), chan_flags(2), antenna_signal(1), pad(1)
        let freq = channel_to_freq_mhz(channel);
        let chan_flags: u16 = if freq >= 5000 { 0x0140 } else { 0x00A0 };
        out.push(0);
        out.push(0);
        out.extend_from_slice(&14u16.to_le_bytes());
        out.extend_from_slice(&((1u32 << 3) | (1u32 << 5)).to_le_bytes());
        out.extend_from_slice(&freq.to_le_bytes());
        out.extend_from_slice(&chan_flags.to_le_bytes());
        out.push(rssi as u8);
        out.push(0);
    }

    // 24-byte IEEE 802.11 Beacon MAC header
    out.extend_from_slice(&0x0080u16.to_le_bytes()); // FC: Management / Beacon
    out.extend_from_slice(&0u16.to_le_bytes());      // Duration
    out.extend_from_slice(&[0xFF; 6]);               // Addr1: Broadcast DA
    out.extend_from_slice(&bssid);                   // Addr2: SA
    out.extend_from_slice(&bssid);                   // Addr3: BSSID
    out.extend_from_slice(&0x0010u16.to_le_bytes()); // Sequence Control

    // 12-byte Fixed Parameters
    out.extend_from_slice(&0u64.to_le_bytes());      // Timestamp
    out.extend_from_slice(&100u16.to_le_bytes());    // Beacon Interval (100 TU)
    let cap_info: u16 = if security == WifiSecurityKind::Open {
        0x0401
    } else {
        0x0411
    };
    out.extend_from_slice(&cap_info.to_le_bytes());

    // IE 0: SSID
    let sb = ssid.as_bytes();
    let sl = sb.len().min(32);
    out.push(0x00);
    out.push(sl as u8);
    out.extend_from_slice(&sb[..sl]);

    // IE 3: DS Parameter Set (Channel)
    out.push(0x03);
    out.push(1);
    out.push(channel);

    // IE 48: RSN Information Element
    if security != WifiSecurityKind::Open {
        let akm_type: u8 = match security {
            WifiSecurityKind::Wpa2Psk => 0x02,
            WifiSecurityKind::Wpa3Sae => 0x08,
            WifiSecurityKind::Enterprise8021x => 0x01,
            WifiSecurityKind::Open => 0x00,
        };
        let rsn_caps: u16 = if security == WifiSecurityKind::Wpa3Sae {
            0x00C0 // MFPC + MFPR
        } else {
            0x0000
        };
        out.push(0x30);
        out.push(20);
        out.extend_from_slice(&1u16.to_le_bytes()); // Version 1
        out.extend_from_slice(&[0x00, 0x0F, 0xAC, 0x04]); // Group CCMP-128
        out.extend_from_slice(&1u16.to_le_bytes()); // Pairwise count = 1
        out.extend_from_slice(&[0x00, 0x0F, 0xAC, 0x04]); // Pairwise CCMP-128
        out.extend_from_slice(&1u16.to_le_bytes()); // AKM count = 1
        out.extend_from_slice(&[0x00, 0x0F, 0xAC, akm_type]);
        out.extend_from_slice(&rsn_caps.to_le_bytes());
    }

    // IE 255 (ext 35): IEEE 802.11ax HE Capabilities
    if wifi6_ax {
        out.push(0xFF);
        out.push(7);
        out.push(35);
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0x00, 0x00, 0x00]);
    }

    out
}

/// Queues a raw 802.11 Beacon/Probe-Response frame from hardware RX rings for the next scan pass.
#[allow(dead_code)]
pub fn push_rx_beacon_frame(raw: Vec<u8>, rssi_override: Option<i8>) {
    let mut g = ScanGuard::acquire(&WIFI_SCAN_STATE);
    g.state_mut().rx_frames.push((raw, rssi_override));
}

/// Inserts or updates a cached [`WifiScanResult`] entry.
#[allow(dead_code)]
pub fn cache_scan_result(res: WifiScanResult) {
    let mut g = ScanGuard::acquire(&WIFI_SCAN_STATE);
    g.state_mut().cached.push(res);
}

/// Clears both queued RX beacons and cached scan results.
#[allow(dead_code)]
pub fn clear_scan_cache() {
    let mut g = ScanGuard::acquire(&WIFI_SCAN_STATE);
    let st = g.state_mut();
    st.cached.clear();
    st.rx_frames.clear();
}

/// Scans available 802.11 networks by draining queued hardware Beacon/Probe-Response frames
/// via [`parse_beacon_frame`], merging with cached scan results, deduplicating by BSSID
/// (retaining the strongest RSSI), and sorting descending by RSSI (dBm).
#[allow(dead_code)]
pub fn scan_networks() -> Vec<WifiScanResult> {
    let _probed = probe_all();
    let (raw_frames, mut merged) = {
        let mut g = ScanGuard::acquire(&WIFI_SCAN_STATE);
        let st = g.state_mut();
        let drained = core::mem::take(&mut st.rx_frames);
        let existing = st.cached.clone();
        (drained, existing)
    };

    for (frame, rssi_opt) in raw_frames {
        let parsed = match rssi_opt {
            Some(r) => parse_beacon_frame_with_rssi(&frame, r),
            None => parse_beacon_frame(&frame),
        };
        if let Some(item) = parsed {
            merged.push(item);
        }
    }

    // Deduplicate by BSSID (keeping strongest RSSI and promoting wifi6_ax if observed)
    let mut deduped: Vec<WifiScanResult> = Vec::with_capacity(merged.len());
    for cand in merged {
        if let Some(prev) = deduped.iter_mut().find(|x| x.bssid == cand.bssid) {
            let ax = prev.wifi6_ax || cand.wifi6_ax;
            if cand.rssi_dbm > prev.rssi_dbm {
                *prev = cand;
            }
            prev.wifi6_ax = ax;
        } else {
            deduped.push(cand);
        }
    }

    // Sort strongest RSSI first (closest to 0 dBm), breaking ties by SSID then BSSID
    deduped.sort_by(|a, b| {
        b.rssi_dbm
            .cmp(&a.rssi_dbm)
            .then_with(|| a.ssid.cmp(&b.ssid))
            .then_with(|| a.bssid.cmp(&b.bssid))
    });

    {
        let mut g = ScanGuard::acquire(&WIFI_SCAN_STATE);
        g.state_mut().cached = deduped.clone();
    }
    deduped
}

// ============================================================================
// Encrypted Wi-Fi Profile Store (PBKDF2-HMAC-SHA256 + SHA-256 CTR + HMAC-SHA256)
// ============================================================================

fn wifi_hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn wifi_hex_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.trim().as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0usize;
    while i < b.len() {
        let hi = match b[i] {
            b'0'..=b'9' => b[i] - b'0',
            b'a'..=b'f' => b[i] - b'a' + 10,
            b'A'..=b'F' => b[i] - b'A' + 10,
            _ => return None,
        };
        let lo = match b[i + 1] {
            b'0'..=b'9' => b[i + 1] - b'0',
            b'a'..=b'f' => b[i + 1] - b'a' + 10,
            b'A'..=b'F' => b[i + 1] - b'A' + 10,
            _ => return None,
        };
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

fn sha256_ctr_xor(enc_key: &[u8; 32], nonce: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut block_idx = 0u32;
    let mut pos = 0usize;
    while pos < data.len() {
        let mut h = sha256::Sha256::new();
        h.update(b"WMOS-WIFI1-CTR");
        h.update(enc_key);
        h.update(nonce);
        h.update(&block_idx.to_be_bytes());
        let ks = h.finalize();
        let take = (data.len() - pos).min(32);
        for i in 0..take {
            out.push(data[pos + i] ^ ks[i]);
        }
        pos += take;
        block_idx = block_idx.wrapping_add(1);
    }
    out
}

fn compute_profile_mac(mac_key: &[u8; 32], salt: &[u8; 16], nonce: &[u8; 16], ct: &[u8]) -> [u8; 32] {
    let mut msg = Vec::with_capacity(10 + 16 + 16 + ct.len());
    msg.extend_from_slice(b"WMOS-WIFI1");
    msg.extend_from_slice(salt);
    msg.extend_from_slice(nonce);
    msg.extend_from_slice(ct);
    hmac_sha256(mac_key, &msg)
}

fn encode_profiles_plain(profiles: &[WifiProfile]) -> Vec<u8> {
    let mut buf = Vec::new();
    let count = profiles.len().min(u16::MAX as usize) as u16;
    buf.extend_from_slice(&count.to_le_bytes());
    for p in profiles.iter().take(count as usize) {
        let sb = p.ssid.as_bytes();
        let pb = p.passphrase.as_bytes();
        let sl = sb.len().min(u16::MAX as usize) as u16;
        let pl = pb.len().min(u16::MAX as usize) as u16;
        buf.extend_from_slice(&sl.to_le_bytes());
        buf.extend_from_slice(&sb[..sl as usize]);
        buf.extend_from_slice(&pl.to_le_bytes());
        buf.extend_from_slice(&pb[..pl as usize]);
        buf.push(p.security.to_wire_u8());
        buf.push(if p.auto_connect { 1 } else { 0 });
        buf.push(p.priority);
    }
    buf
}

fn decode_profiles_plain(raw: &[u8]) -> Option<Vec<WifiProfile>> {
    if raw.len() < 2 {
        return None;
    }
    let count = u16::from_le_bytes([raw[0], raw[1]]) as usize;
    let mut pos = 2usize;
    let mut out = Vec::with_capacity(count.min(128));
    for _ in 0..count {
        if pos + 2 > raw.len() {
            return None;
        }
        let sl = u16::from_le_bytes([raw[pos], raw[pos + 1]]) as usize;
        pos += 2;
        if pos + sl + 2 > raw.len() {
            return None;
        }
        let ssid = String::from(core::str::from_utf8(&raw[pos..pos + sl]).ok()?);
        pos += sl;

        let pl = u16::from_le_bytes([raw[pos], raw[pos + 1]]) as usize;
        pos += 2;
        if pos + pl + 3 > raw.len() {
            return None;
        }
        let passphrase = String::from(core::str::from_utf8(&raw[pos..pos + pl]).ok()?);
        pos += pl;

        let security = WifiSecurityKind::from_wire_u8(raw[pos])?;
        let auto_connect = (raw[pos + 1] & 1) != 0;
        let priority = raw[pos + 2];
        pos += 3;

        out.push(WifiProfile {
            ssid,
            passphrase,
            security,
            auto_connect,
            priority,
        });
    }
    if pos != raw.len() {
        return None;
    }
    Some(out)
}

/// Encrypts Wi-Fi profiles into an authenticated `WMOS-WIFI1:<hex>` envelope using
/// PBKDF2-HMAC-SHA256 key derivation, keyed SHA-256 CTR encryption, and HMAC-SHA256 tag.
#[allow(dead_code)]
pub fn encrypt_wifi_profiles(profiles: &[WifiProfile]) -> String {
    let plain = encode_profiles_plain(profiles);
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 16];
    crypto::csprng_fill(&mut salt);
    crypto::csprng_fill(&mut nonce);

    let master = pbkdf2_hmac_sha256(WIFI_KEYCHAIN_SECRET, &salt, WIFI_KEYCHAIN_PBKDF2_ITERS);
    let enc_key = hmac_sha256(&master, b"WMOS-WIFI1-ENC");
    let mac_key = hmac_sha256(&master, b"WMOS-WIFI1-MAC");

    let ct = sha256_ctr_xor(&enc_key, &nonce, &plain);
    let tag = compute_profile_mac(&mac_key, &salt, &nonce, &ct);

    let mut wire = Vec::with_capacity(16 + 16 + ct.len() + 32);
    wire.extend_from_slice(&salt);
    wire.extend_from_slice(&nonce);
    wire.extend_from_slice(&ct);
    wire.extend_from_slice(&tag);
    format!("{}{}\n", WIFI_PROFILE_ENC_PREFIX, wifi_hex_encode(&wire))
}

/// Authenticates and decrypts a `WMOS-WIFI1:<hex>` encrypted Wi-Fi profile store envelope.
#[allow(dead_code)]
pub fn decrypt_wifi_profiles(encoded: &str) -> Option<Vec<WifiProfile>> {
    let hex = encoded.trim().strip_prefix(WIFI_PROFILE_ENC_PREFIX)?;
    let wire = wifi_hex_decode(hex)?;
    if wire.len() < 64 {
        return None;
    }
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 16];
    salt.copy_from_slice(&wire[0..16]);
    nonce.copy_from_slice(&wire[16..32]);
    let ct = &wire[32..wire.len() - 32];
    let given_tag = &wire[wire.len() - 32..];

    let master = pbkdf2_hmac_sha256(WIFI_KEYCHAIN_SECRET, &salt, WIFI_KEYCHAIN_PBKDF2_ITERS);
    let enc_key = hmac_sha256(&master, b"WMOS-WIFI1-ENC");
    let mac_key = hmac_sha256(&master, b"WMOS-WIFI1-MAC");

    let expected_tag = compute_profile_mac(&mac_key, &salt, &nonce, ct);
    if !ct_eq(&expected_tag, given_tag) {
        return None;
    }
    let plain = sha256_ctr_xor(&enc_key, &nonce, ct);
    decode_profiles_plain(&plain)
}

fn write_encrypted_profiles(profiles: &[WifiProfile]) -> Result<&'static str, &'static str> {
    let enc = encrypt_wifi_profiles(profiles);
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        if fs::write(WIFI_PROFILES_DISK_PATH, enc.as_bytes()).is_ok() {
            return Ok(WIFI_PROFILES_DISK_PATH);
        }
    }
    fs::write(WIFI_PROFILES_FALLBACK_PATH, enc.as_bytes())?;
    Ok(WIFI_PROFILES_FALLBACK_PATH)
}

/// Loads all saved Wi-Fi profiles from `/disk/wifi_profiles.enc` (or `/tmp/wifi_profiles.enc` fallback).
#[allow(dead_code)]
pub fn load_wifi_profiles() -> Vec<WifiProfile> {
    if fs::is_disk_mounted() {
        if let Some(txt) = fs::read_to_string(WIFI_PROFILES_DISK_PATH) {
            if let Some(profiles) = decrypt_wifi_profiles(&txt) {
                return profiles;
            }
        }
    }
    if let Some(txt) = fs::read_to_string(WIFI_PROFILES_FALLBACK_PATH) {
        if let Some(profiles) = decrypt_wifi_profiles(&txt) {
            return profiles;
        }
    }
    Vec::new()
}

/// Encrypts and persists a [`WifiProfile`] into `/disk/wifi_profiles.enc` (with `/tmp/wifi_profiles.enc`
/// fallback), upserting by SSID with zero plaintext credentials written to storage.
#[allow(dead_code)]
pub fn save_wifi_profile(profile: WifiProfile) -> Result<&'static str, &'static str> {
    if profile.ssid.is_empty() || profile.ssid.len() > 32 {
        return Err("SSID must be 1..=32 bytes");
    }
    if profile.security != WifiSecurityKind::Open && profile.passphrase.len() < 8 {
        return Err("Protected Wi-Fi profile requires passphrase >= 8 chars");
    }
    let mut profiles = load_wifi_profiles();
    if let Some(existing) = profiles.iter_mut().find(|p| p.ssid == profile.ssid) {
        *existing = profile;
    } else {
        profiles.push(profile);
    }
    write_encrypted_profiles(&profiles)
}

/// Selects the strongest-RSSI scanned network matching an auto-connect saved profile
/// with exact security-kind match (preventing Open-AP downgrade attacks).
#[allow(dead_code)]
pub fn select_auto_reconnect_profile(
    scanned: &[WifiScanResult],
    saved: &[WifiProfile],
) -> Option<(WifiScanResult, WifiProfile)> {
    let mut best: Option<(WifiScanResult, WifiProfile)> = None;
    for ap in scanned {
        for prof in saved {
            if !prof.auto_connect || ap.ssid != prof.ssid || ap.security != prof.security {
                continue;
            }
            let replace = match &best {
                None => true,
                Some((cur_ap, cur_prof)) => {
                    ap.rssi_dbm > cur_ap.rssi_dbm
                        || (ap.rssi_dbm == cur_ap.rssi_dbm && prof.priority > cur_prof.priority)
                        || (ap.rssi_dbm == cur_ap.rssi_dbm
                            && prof.priority == cur_prof.priority
                            && ap.wifi6_ax
                            && !cur_ap.wifi6_ax)
                }
            };
            if replace {
                best = Some((ap.clone(), prof.clone()));
            }
        }
    }
    best
}

// ============================================================================
// Intel iwlwifi TLV Integrity Verifier + DMA TFD Builder & Realtek rtw88 H2C
// ============================================================================

/// Computes standard IEEE 802.3 CRC-32 (`0xEDB8_8320` reflected polynomial).
#[allow(dead_code)]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

/// Verified Intel `iwlwifi` TLV firmware image with computed/checked CRC-32 and SHA-256 digest.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IwlVerifiedFirmware {
    pub description: String,
    pub version: u32,
    pub build: u32,
    pub sections: Vec<IwlTlvSection>,
    pub total_payload_bytes: usize,
    pub crc32: u32,
    pub sha256: [u8; 32],
    pub crc_verified: bool,
    pub sha256_verified: bool,
}

/// Parses an Intel `iwlwifi` `IWL\n` TLV firmware image and validates header magic, TLV framing,
/// and embedded `IWL_UCODE_TLV_CRC32` / `IWL_UCODE_TLV_SHA256` integrity digests (if present).
#[allow(dead_code)]
pub fn parse_iwlwifi_tlv_firmware(blob: &[u8]) -> Option<IwlVerifiedFirmware> {
    if blob.len() < IWL_TLV_HEADER_LEN {
        return None;
    }
    let zero = u32::from_le_bytes([blob[0], blob[1], blob[2], blob[3]]);
    if zero != 0 || blob[4..8] != IWL_TLV_UCODE_MAGIC {
        return None;
    }

    let raw_desc = &blob[8..72];
    let nul_pos = raw_desc.iter().position(|&b| b == 0).unwrap_or(raw_desc.len());
    let description = String::from(String::from_utf8_lossy(&raw_desc[..nul_pos]));
    let version = u32::from_le_bytes([blob[72], blob[73], blob[74], blob[75]]);
    let build = u32::from_le_bytes([blob[76], blob[77], blob[78], blob[79]]);

    let mut sections = Vec::new();
    let mut total_payload_bytes = 0usize;
    let mut expected_crc: Option<u32> = None;
    let mut expected_sha: Option<[u8; 32]> = None;
    let mut digest_end_offset = IWL_TLV_HEADER_LEN;
    let mut pos = IWL_TLV_HEADER_LEN;

    while pos < blob.len() {
        if pos + 8 > blob.len() {
            return None;
        }
        let tlv_type = u32::from_le_bytes([blob[pos], blob[pos + 1], blob[pos + 2], blob[pos + 3]]);
        let tlv_len =
            u32::from_le_bytes([blob[pos + 4], blob[pos + 5], blob[pos + 6], blob[pos + 7]])
                as usize;
        let data_off = pos.checked_add(8)?;
        let data_end = data_off.checked_add(tlv_len)?;
        if data_end > blob.len() {
            return None;
        }
        let padded = (tlv_len.checked_add(3)?) & !3usize;
        let next_pos = data_off.checked_add(padded)?;
        if next_pos > blob.len() {
            return None;
        }

        match tlv_type {
            IWL_UCODE_TLV_CRC32 => {
                if tlv_len != 4 {
                    return None;
                }
                expected_crc = Some(u32::from_le_bytes([
                    blob[data_off],
                    blob[data_off + 1],
                    blob[data_off + 2],
                    blob[data_off + 3],
                ]));
            }
            IWL_UCODE_TLV_SHA256 => {
                if tlv_len != 32 {
                    return None;
                }
                let mut d = [0u8; 32];
                d.copy_from_slice(&blob[data_off..data_off + 32]);
                expected_sha = Some(d);
            }
            _ => {
                if expected_crc.is_some() || expected_sha.is_some() {
                    // Integrity trailer TLVs must be trailing so covered range is contiguous.
                    return None;
                }
                sections.push(IwlTlvSection {
                    tlv_type,
                    offset: data_off,
                    len: tlv_len,
                });
                total_payload_bytes = total_payload_bytes.checked_add(tlv_len)?;
                digest_end_offset = next_pos;
            }
        }
        pos = next_pos;
    }

    if sections.is_empty() {
        return None;
    }

    let covered = &blob[..digest_end_offset];
    let computed_crc = crc32_ieee(covered);
    let computed_sha = sha256::digest(covered);

    let crc_verified = match expected_crc {
        Some(c) => {
            if c != computed_crc {
                return None;
            }
            true
        }
        None => false,
    };
    let sha256_verified = match expected_sha {
        Some(s) => {
            if !ct_eq(&s, &computed_sha) {
                return None;
            }
            true
        }
        None => false,
    };

    Some(IwlVerifiedFirmware {
        description,
        version,
        build,
        sections,
        total_payload_bytes,
        crc32: computed_crc,
        sha256: computed_sha,
        crc_verified,
        sha256_verified,
    })
}

/// Builds page-aligned 256-byte Intel `iwlwifi` Transmit Frame Descriptors (`IwlTfd`)
/// mapping all verified firmware sections across `dma_phys_base` in `DMA_PAGE_SIZE` chunks.
#[allow(dead_code)]
pub fn build_iwlwifi_dma_tfds(fw: &IwlVerifiedFirmware, dma_phys_base: u64) -> Option<Vec<IwlTfd>> {
    if dma_phys_base == 0 || (dma_phys_base & ((DMA_PAGE_SIZE as u64) - 1)) != 0 {
        return None;
    }
    let mut tfds = Vec::new();
    let mut cur_tfd = IwlTfd {
        num_tbs: 0,
        reserved: [0; 3],
        meta: 0,
        tbs: [IwlTfdTb {
            phys_addr: 0,
            len_flags: 0,
            reserved: 0,
        }; 15],
    };
    let mut next_phys = dma_phys_base;
    let mut total_mapped = 0u64;

    for sec in &fw.sections {
        if sec.len == 0 {
            continue;
        }
        let mut rem = sec.len;
        while rem > 0 {
            let chunk = rem.min(DMA_PAGE_SIZE);
            let slot = cur_tfd.num_tbs as usize;
            let is_last_of_sec = chunk == rem;
            let flags: u32 = if is_last_of_sec { 1u32 << 16 } else { 0 };
            cur_tfd.tbs[slot] = IwlTfdTb {
                phys_addr: next_phys,
                len_flags: (chunk as u32) | flags,
                reserved: sec.tlv_type,
            };
            cur_tfd.num_tbs += 1;
            total_mapped = total_mapped.checked_add(chunk as u64)?;
            next_phys = next_phys.checked_add(DMA_PAGE_SIZE as u64)?;
            rem -= chunk;

            if cur_tfd.num_tbs as usize == 15 {
                cur_tfd.meta = total_mapped;
                tfds.push(cur_tfd);
                cur_tfd = IwlTfd {
                    num_tbs: 0,
                    reserved: [0; 3],
                    meta: 0,
                    tbs: [IwlTfdTb {
                        phys_addr: 0,
                        len_flags: 0,
                        reserved: 0,
                    }; 15],
                };
            }
        }
    }

    if cur_tfd.num_tbs > 0 {
        cur_tfd.meta = total_mapped;
        tfds.push(cur_tfd);
    }
    if tfds.is_empty() { None } else { Some(tfds) }
}

/// Realtek `rtw88` Hardware TX / H2C Firmware Download Descriptor (`48` bytes, `16`-byte aligned).
#[allow(dead_code)]
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RtwTxDesc {
    pub dw0: u32,
    pub dw1: u32,
    pub dw2: u32,
    pub dw3: u32,
    pub dw4: u32,
    pub dw5: u32,
    pub dw6: u32,
    pub dw7: u32,
    pub dma_phys_addr: u64,
    pub chunk_len: u32,
    pub chunk_crc32: u32,
}

/// Page-aligned Realtek `rtw88` H2C firmware transfer chunk pairing [`RtwTxDesc`] and [`RtwTxBd`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RtwH2cFwChunk {
    pub chunk_index: u16,
    pub total_chunks: u16,
    pub is_first: bool,
    pub is_last: bool,
    pub tx_desc: RtwTxDesc,
    pub tx_bd: RtwTxBd,
    pub payload: Vec<u8>,
}

/// Builds a page-aligned Realtek `rtw88` H2C firmware download chunk with [`RtwTxDesc`],
/// [`RtwTxBd`], and per-chunk IEEE 802.3 CRC-32 checksum.
#[allow(dead_code)]
pub fn build_rtw88_h2c_fw_chunk(
    fw_payload: &[u8],
    chunk_index: u16,
    dma_phys_base: u64,
    chunk_size: usize,
) -> Option<RtwH2cFwChunk> {
    if fw_payload.is_empty()
        || chunk_size == 0
        || chunk_size > DMA_PAGE_SIZE
        || (chunk_size & 3) != 0
        || dma_phys_base == 0
        || (dma_phys_base & ((DMA_PAGE_SIZE as u64) - 1)) != 0
    {
        return None;
    }

    let total_chunks_usize = fw_payload.len().checked_add(chunk_size - 1)? / chunk_size;
    if total_chunks_usize == 0 || total_chunks_usize > u16::MAX as usize {
        return None;
    }
    let idx = chunk_index as usize;
    if idx >= total_chunks_usize {
        return None;
    }

    let start = idx.checked_mul(chunk_size)?;
    let end = start.checked_add(chunk_size)?.min(fw_payload.len());
    let slice = &fw_payload[start..end];
    let chunk_crc32 = crc32_ieee(slice);
    let chunk_phys = dma_phys_base.checked_add((idx as u64).checked_mul(DMA_PAGE_SIZE as u64)?)?;

    let is_first = idx == 0;
    let is_last = idx + 1 == total_chunks_usize;
    let total_chunks = total_chunks_usize as u16;

    // DW0: pkt_size[15:0] | offset[23:16] | ls[26] | fs[27] | own[31]
    let dw0 = (slice.len() as u32 & 0xFFFF)
        | (RTW88_TX_DESC_OFFSET_BYTES << 16)
        | if is_last { 1u32 << 26 } else { 0 }
        | if is_first { 1u32 << 27 } else { 0 }
        | (1u32 << 31);
    let dw1 = RTW88_TX_QSEL_FW_DL << 8;
    let dw2 = (chunk_index as u32) | ((total_chunks as u32) << 16);

    let tx_desc = RtwTxDesc {
        dw0,
        dw1,
        dw2,
        dw3: 0,
        dw4: 0,
        dw5: 0,
        dw6: 0,
        dw7: 0,
        dma_phys_addr: chunk_phys,
        chunk_len: slice.len() as u32,
        chunk_crc32,
    };

    let tx_bd = RtwTxBd {
        tx_buf_size: (RTW88_TX_DESC_OFFSET_BYTES as u16).saturating_add(slice.len() as u16),
        psb_len: ((slice.len() + 127) / 128) as u16,
        dma_addr_lo: (chunk_phys & 0xFFFF_FFFF) as u32,
        dma_addr_hi: (chunk_phys >> 32) as u32,
        reserved: 0,
    };

    Some(RtwH2cFwChunk {
        chunk_index,
        total_chunks,
        is_first,
        is_last,
        tx_desc,
        tx_bd,
        payload: slice.to_vec(),
    })
}

/// Builds the full page-aligned Realtek `rtw88` H2C firmware DMA chunk ring for `fw_payload`.
#[allow(dead_code)]
pub fn build_rtw88_h2c_fw_ring(
    fw_payload: &[u8],
    dma_phys_base: u64,
    chunk_size: usize,
) -> Option<Vec<RtwH2cFwChunk>> {
    let first = build_rtw88_h2c_fw_chunk(fw_payload, 0, dma_phys_base, chunk_size)?;
    let total = first.total_chunks;
    let mut ring = Vec::with_capacity(total as usize);
    ring.push(first);
    for i in 1..total {
        ring.push(build_rtw88_h2c_fw_chunk(fw_payload, i, dma_phys_base, chunk_size)?);
    }
    Some(ring)
}

fn build_verified_test_iwl_tlv_blob() -> Vec<u8> {
    let mut blob = Vec::with_capacity(6400);
    blob.extend_from_slice(&0u32.to_le_bytes());
    blob.extend_from_slice(&IWL_TLV_UCODE_MAGIC);

    let mut desc = [0u8; 64];
    let label = b"WMOS-AX210-v76-Signed-TLV";
    desc[..label.len()].copy_from_slice(label);
    blob.extend_from_slice(&desc);

    blob.extend_from_slice(&86u32.to_le_bytes());
    blob.extend_from_slice(&7600u32.to_le_bytes());
    blob.extend_from_slice(&[0u8; 8]);

    // Section 1: FW version (8 bytes)
    let fw_ver: [u8; 8] = [86, 0, 76, 0, 1, 0, 0, 0];
    blob.extend_from_slice(&IWL_UCODE_TLV_FW_VERSION.to_le_bytes());
    blob.extend_from_slice(&(fw_ver.len() as u32).to_le_bytes());
    blob.extend_from_slice(&fw_ver);

    // Section 2: Runtime uCode section spanning two 4096-byte DMA pages (5120 bytes)
    let sec_len = 5120usize;
    blob.extend_from_slice(&IWL_UCODE_TLV_SEC_RT.to_le_bytes());
    blob.extend_from_slice(&(sec_len as u32).to_le_bytes());
    for i in 0..sec_len {
        blob.push(((i.wrapping_mul(17) ^ 0x5A) & 0xFF) as u8);
    }

    // Compute CRC-32 and SHA-256 over header + firmware sections, then append trailer TLVs
    let crc = crc32_ieee(&blob);
    let digest = sha256::digest(&blob);

    blob.extend_from_slice(&IWL_UCODE_TLV_CRC32.to_le_bytes());
    blob.extend_from_slice(&4u32.to_le_bytes());
    blob.extend_from_slice(&crc.to_le_bytes());

    blob.extend_from_slice(&IWL_UCODE_TLV_SHA256.to_le_bytes());
    blob.extend_from_slice(&32u32.to_le_bytes());
    blob.extend_from_slice(&digest);
    blob
}

/// Runs the comprehensive WMOS v76.0.0 Wi-Fi + Bluetooth driver hardening self-test:
/// 802.11 Beacon parsing (SSID + WPA3-SAE + Wi-Fi 6), encrypted `WMOS-WIFI1:` profile store,
/// auto-reconnect selection, Intel `iwlwifi` TLV integrity/DMA TFD ring, Realtek `rtw88` H2C
/// chunk builder, and Bluetooth HCI Inquiry/SSP/Bonding/A2DP SBC negotiation.
#[allow(dead_code)]
pub fn wifi_bt_v76_selftest() -> bool {
    // 1. 802.11 Beacon frame parsing (WPA3-SAE Wi-Fi 6, WPA2-PSK, Open, Enterprise) + scan dedup/sort
    let bssid_wpa3 = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    let bssid_wpa2 = [0x02, 0x66, 0x77, 0x88, 0x99, 0xAA];
    let bssid_spoof = [0x02, 0xDE, 0xAD, 0xBE, 0xEF, 0x01];
    let bssid_ent = [0x02, 0x44, 0x55, 0x66, 0x77, 0x88];

    let beacon_wpa3_weak = build_beacon_frame(
        "WMOS-WiFi6E-Lab",
        bssid_wpa3,
        36,
        WifiSecurityKind::Wpa3Sae,
        true,
        Some(-71),
    );
    let beacon_wpa3_strong = build_beacon_frame(
        "WMOS-WiFi6E-Lab",
        bssid_wpa3,
        36,
        WifiSecurityKind::Wpa3Sae,
        true,
        Some(-42),
    );
    let beacon_wpa2 = build_beacon_frame(
        "WMOS-Office-24G",
        bssid_wpa2,
        6,
        WifiSecurityKind::Wpa2Psk,
        false,
        Some(-55),
    );
    let beacon_spoof_open = build_beacon_frame(
        "WMOS-WiFi6E-Lab",
        bssid_spoof,
        11,
        WifiSecurityKind::Open,
        false,
        Some(-30),
    );
    let beacon_ent = build_beacon_frame(
        "WMOS-Corp-8021X",
        bssid_ent,
        44,
        WifiSecurityKind::Enterprise8021x,
        true,
        None,
    );

    let Some(parsed_wpa3) = parse_beacon_frame(&beacon_wpa3_strong) else {
        return false;
    };
    if parsed_wpa3.ssid != "WMOS-WiFi6E-Lab"
        || parsed_wpa3.bssid != bssid_wpa3
        || parsed_wpa3.channel != 36
        || parsed_wpa3.freq_mhz != 5180
        || parsed_wpa3.rssi_dbm != -42
        || parsed_wpa3.security != WifiSecurityKind::Wpa3Sae
        || !parsed_wpa3.wifi6_ax
    {
        return false;
    }
    let Some(parsed_ent) = parse_beacon_frame(&beacon_ent) else {
        return false;
    };
    if parsed_ent.security != WifiSecurityKind::Enterprise8021x || parsed_ent.freq_mhz != 5220 {
        return false;
    }
    if parse_beacon_frame(&beacon_wpa3_strong[..20]).is_some() {
        return false;
    }

    clear_scan_cache();
    push_rx_beacon_frame(beacon_wpa2, None);
    push_rx_beacon_frame(beacon_wpa3_weak, None);
    push_rx_beacon_frame(beacon_wpa3_strong, None);
    push_rx_beacon_frame(beacon_spoof_open, None);
    let scanned = scan_networks();
    clear_scan_cache();
    if scanned.len() != 3
        || scanned[0].bssid != bssid_spoof
        || scanned[1].bssid != bssid_wpa3
        || scanned[1].rssi_dbm != -42
        || scanned[2].bssid != bssid_wpa2
    {
        return false;
    }

    // 2. Encrypted WMOS-WIFI1: profile store round-trip + zero-plaintext verification + auto-reconnect
    let prev_fallback = fs::read(WIFI_PROFILES_FALLBACK_PATH);
    let prev_disk = if fs::is_disk_mounted() {
        fs::read(WIFI_PROFILES_DISK_PATH)
    } else {
        None
    };

    let prof_wpa3 = WifiProfile {
        ssid: String::from("WMOS-WiFi6E-Lab"),
        passphrase: String::from("UltraSecretWPA3Key2026!"),
        security: WifiSecurityKind::Wpa3Sae,
        auto_connect: true,
        priority: 10,
    };
    let prof_wpa2 = WifiProfile {
        ssid: String::from("WMOS-Office-24G"),
        passphrase: String::from("OfficeSharedPass8899"),
        security: WifiSecurityKind::Wpa2Psk,
        auto_connect: true,
        priority: 20,
    };

    let Ok(saved_path) = save_wifi_profile(prof_wpa2.clone()) else {
        return false;
    };
    let Ok(saved_path2) = save_wifi_profile(prof_wpa3.clone()) else {
        return false;
    };
    let raw_enc = fs::read_to_string(saved_path2).unwrap_or_default();
    let enc_ok = saved_path == saved_path2
        && raw_enc.starts_with(WIFI_PROFILE_ENC_PREFIX)
        && !raw_enc.contains("UltraSecretWPA3Key2026!")
        && !raw_enc.contains("OfficeSharedPass8899")
        && !raw_enc.contains("WMOS-WiFi6E-Lab");

    // Verify 1-bit ciphertext tamper rejection
    let mut tampered_enc = raw_enc.into_bytes();
    if tampered_enc.len() > 40 {
        let idx = tampered_enc.len() - 4;
        tampered_enc[idx] = if tampered_enc[idx] == b'a' { b'b' } else { b'a' };
    }
    let tamper_rejected = core::str::from_utf8(&tampered_enc)
        .ok()
        .and_then(decrypt_wifi_profiles)
        .is_none();

    let loaded = load_wifi_profiles();
    let loaded_ok = loaded.iter().any(|p| *p == prof_wpa3) && loaded.iter().any(|p| *p == prof_wpa2);

    // Must choose WPA3-SAE (-42 dBm) over WPA2-PSK (-55 dBm), ignoring rogue Open AP (-30 dBm)
    let auto_ok = matches!(
        select_auto_reconnect_profile(&scanned, &loaded),
        Some((ref ap, ref pr)) if ap.bssid == bssid_wpa3 && pr.ssid == "WMOS-WiFi6E-Lab"
    );

    // Restore prior filesystem state so selftest leaves storage spotless
    if let Some(bytes) = prev_fallback {
        let _ = fs::write(WIFI_PROFILES_FALLBACK_PATH, &bytes);
    } else {
        let _ = fs::remove(WIFI_PROFILES_FALLBACK_PATH);
    }
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        if let Some(bytes) = prev_disk {
            let _ = fs::write(WIFI_PROFILES_DISK_PATH, &bytes);
        } else {
            let _ = fs::remove(WIFI_PROFILES_DISK_PATH);
        }
    }

    if !enc_ok || !tamper_rejected || !loaded_ok || !auto_ok {
        return false;
    }

    // 3. Intel iwlwifi TLV firmware CRC-32 + SHA-256 verification & page-aligned DMA TFD build
    let mut iwl_signed = build_verified_test_iwl_tlv_blob();
    let Some(fw) = parse_iwlwifi_tlv_firmware(&iwl_signed) else {
        return false;
    };
    if !fw.crc_verified
        || !fw.sha256_verified
        || fw.sections.len() != 2
        || fw.total_payload_bytes != 5128
    {
        return false;
    }
    let Some(tfds) = build_iwlwifi_dma_tfds(&fw, 0x0040_0000) else {
        return false;
    };
    if tfds.len() != 1
        || align_of::<IwlTfd>() != 256
        || tfds[0].num_tbs != 3
        || (tfds[0].tbs[0].phys_addr & 0xFFF) != 0
        || (tfds[0].tbs[1].phys_addr & 0xFFF) != 0
        || (tfds[0].tbs[2].phys_addr & 0xFFF) != 0
        || tfds[0].meta != 5128
    {
        return false;
    }
    if build_iwlwifi_dma_tfds(&fw, 0x0040_0080).is_some() {
        return false;
    }
    // 1-bit tamper inside firmware section must fail CRC-32/SHA-256 verification
    iwl_signed[IWL_TLV_HEADER_LEN + 20] ^= 0x01;
    if parse_iwlwifi_tlv_firmware(&iwl_signed).is_some() {
        return false;
    }

    // 4. Realtek rtw88 H2C firmware chunk builder & RtwTxDesc alignment verification
    let mut rtw_fw = Vec::with_capacity(5000);
    for i in 0..5000usize {
        rtw_fw.push(((i.wrapping_mul(31) ^ 0xA3) & 0xFF) as u8);
    }
    let Some(rtw_ring) = build_rtw88_h2c_fw_ring(&rtw_fw, 0x0050_0000, 4096) else {
        return false;
    };
    if size_of::<RtwTxDesc>() != 48
        || align_of::<RtwTxDesc>() != 16
        || rtw_ring.len() != 2
        || !rtw_ring[0].is_first
        || rtw_ring[0].is_last
        || rtw_ring[0].tx_desc.chunk_len != 4096
        || rtw_ring[0].tx_desc.dma_phys_addr != 0x0050_0000
        || rtw_ring[1].is_first
        || !rtw_ring[1].is_last
        || rtw_ring[1].tx_desc.chunk_len != 904
        || rtw_ring[1].tx_desc.dma_phys_addr != 0x0050_1000
        || rtw_ring[1].tx_desc.chunk_crc32 != crc32_ieee(&rtw_fw[4096..])
    {
        return false;
    }
    if build_rtw88_h2c_fw_chunk(&rtw_fw, 0, 0x0050_0100, 4096).is_some() {
        return false;
    }

    // 5. Bluetooth v76 HCI Inquiry, SSP 6-digit Numeric Comparison, Bonding & A2DP SBC negotiator
    if !bt::bt_v76_selftest() {
        return false;
    }

    WIFI_BT_V76_SELFTEST_OK.store(true, Ordering::Release);
    serial_println!(
        "[wmos] wifi_bt_v76 selftest ok scan_wpa3=ok profiles_enc=ok bt_ssp_a2dp=ok"
    );
    true
}

#[allow(dead_code)]
pub fn is_v76_selftest_ok() -> bool {
    WIFI_BT_V76_SELFTEST_OK.load(Ordering::Acquire)
}
