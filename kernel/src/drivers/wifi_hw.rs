//! Intel `iwlwifi` & Realtek `rtw88`/`rtw89` PCIe Wi-Fi Hardware Drivers (`drivers/wifi_hw.rs`).
//!
//! Provides:
//! 1. Authoritative PCIe hardware ID table and bus probing for Intel `iwlwifi` (AX200/AX201/AX210/AX211/AC9260/AC8265)
//!    and Realtek `rtw88`/`rtw89` (RTL8821CE/RTL8822BE/RTL8822CE/RTL8852AE/RTL8852BE) wireless NICs.
//! 2. Intel CSR (`CSR_HW_IF_CONFIG_REG`, `CSR_INT`, `CSR_GP_CNTRL`, `CSR_FH_TX_CONFIG`) and Realtek
//!    (`REG_SYS_FUNC_EN`, `REG_CR`) hardware register definitions and DMA ring descriptors.
//! 3. Intel `IWL\n` TLV uCode firmware parser and `WMOSFW1\0` SHA-256 verified firmware manifest validator.

use alloc::string::String;
use alloc::vec::Vec;
use core::mem::{align_of, size_of};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::crypto::hmac::ct_eq;
use crate::crypto::sha256;
use crate::drivers::pci;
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
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy, PartialEq, Eq)]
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
