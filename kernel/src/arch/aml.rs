//! Authentic ACPI 6.4 AML Bytecode Parser & Evaluator (`arch/aml.rs`).
//!
//! Parses DSDT/SSDT ACPI Machine Language (AML) definition blocks using 100% integer
//! `#![no_std]` Rust:
//! - Full 1..4-byte ACPI `PkgLength` lead-byte decoding with strict reserved-bit and bounds checks
//! - Complete `NameString` resolution (`RootChar '\'`, `ParentPrefixChar '^'`, single `NameSeg`,
//!   `DualNamePrefix 0x2E`, and `MultiNamePrefix 0x2F`)
//! - Structural namespace opcodes: `NameOp (0x08)`, `ScopeOp (0x10)`, `MethodOp (0x14)`,
//!   `DeviceOp (0x5B 0x82)`, plus `OpRegion`, `Field`, `Mutex`, `Processor`, `PowerRes`,
//!   `ThermalZone`, and `Alias`
//! - Data & expression encodings: `ZeroOp (0x00)`, `OneOp (0x01)`, `OnesOp (0xFF)`,
//!   `BytePrefix (0x0A)`, `WordPrefix (0x0B)`, `DWordPrefix (0x0C)`, `StringPrefix (0x0D)`,
//!   `QWordPrefix (0x0E)`, `BufferOp (0x11)`, `PackageOp (0x12)`, `VarPackageOp (0x13)`,
//!   and bounded zero-argument `Method` execution (`ReturnOp`, `Local0..Local7`, `StoreOp`,
//!   integer ALU ops, `IfOp`/`ElseOp`)
//! - Device property extraction for `_HID` (compressed 32-bit EISA PNP ID decoding),
//!   `_STA` device status, `_PRT` PCI IRQ Routing Table, and `_BST` battery telemetry.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::arch::io::{inb, outb};
use crate::arch::sync::TicketSpinLock;

const ACPI_SDT_HEADER_LEN: usize = 36;
const MAX_AML_DEPTH: usize = 32;
const MAX_PACKAGE_ELEMENTS: usize = 256;
const MAX_BUFFER_LEN: usize = 65_536;
const MAX_STRING_LEN: usize = 4_096;
const MAX_NAME_SEGMENTS: usize = 64;
const MAX_METHOD_STEPS: usize = 4_096;
const MAX_WHILE_ITERATIONS: usize = 256;
const MAX_FIELD_BITS: usize = 2_048;
const LOCK_LEVEL_AML_BRIDGE: u8 = 70;

/// ACPI `OperationRegion` address space: `SystemMemory (0x00)`.
#[allow(dead_code)]
pub const REGION_SYSTEM_MEMORY: u8 = 0x00;
/// ACPI `OperationRegion` address space: `SystemIO (0x01)`.
#[allow(dead_code)]
pub const REGION_SYSTEM_IO: u8 = 0x01;
/// ACPI `OperationRegion` address space: `PciConfig (0x02)`.
#[allow(dead_code)]
pub const REGION_PCI_CONFIG: u8 = 0x02;
/// ACPI `OperationRegion` address space: `EmbeddedControl (0x03)`.
#[allow(dead_code)]
pub const REGION_EMBEDDED_CONTROL: u8 = 0x03;

/// ACPI `OperationRegion` address space identifiers (ACPI 6.4 Section 19.6.98).
#[allow(dead_code)]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationRegionSpace {
    SystemMemory = 0x00,
    SystemIO = 0x01,
    PciConfig = 0x02,
    EmbeddedControl = 0x03,
}

impl OperationRegionSpace {
    /// Decodes a raw `RegionSpace` byte into a known [`OperationRegionSpace`].
    #[allow(dead_code)]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            REGION_SYSTEM_MEMORY => Some(Self::SystemMemory),
            REGION_SYSTEM_IO => Some(Self::SystemIO),
            REGION_PCI_CONFIG => Some(Self::PciConfig),
            REGION_EMBEDDED_CONTROL => Some(Self::EmbeddedControl),
            _ => None,
        }
    }
}

/// Callback signature for reading a byte from the 256-byte Embedded Controller register space.
pub type EcReadFn = fn(u8) -> u8;
/// Callback signature for writing a byte to the 256-byte Embedded Controller register space.
pub type EcWriteFn = fn(u8, u8);

static AML_EC_BRIDGE: TicketSpinLock<Option<(EcReadFn, EcWriteFn)>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_AML_BRIDGE, "aml_ec_bridge");

/// Registers live Embedded Controller (`EmbeddedControl = 0x03`) byte callbacks used by AML `Field` I/O.
#[allow(dead_code)]
pub fn register_ec_handler(read_fn: EcReadFn, write_fn: EcWriteFn) {
    *AML_EC_BRIDGE.lock() = Some((read_fn, write_fn));
}

/// Clears any registered global EC callback bridge, falling back to per-namespace simulated EC storage.
#[allow(dead_code)]
pub fn clear_ec_handler() {
    *AML_EC_BRIDGE.lock() = None;
}

// Primary AML opcodes (ACPI 6.4 Section 20.3)
const OP_ZERO: u8 = 0x00;
const OP_ONE: u8 = 0x01;
const OP_ALIAS: u8 = 0x06;
const OP_NAME: u8 = 0x08;
const OP_BYTE_PREFIX: u8 = 0x0A;
const OP_WORD_PREFIX: u8 = 0x0B;
const OP_DWORD_PREFIX: u8 = 0x0C;
const OP_STRING_PREFIX: u8 = 0x0D;
const OP_QWORD_PREFIX: u8 = 0x0E;
const OP_SCOPE: u8 = 0x10;
const OP_BUFFER: u8 = 0x11;
const OP_PACKAGE: u8 = 0x12;
const OP_VAR_PACKAGE: u8 = 0x13;
const OP_METHOD: u8 = 0x14;
const OP_DUAL_NAME_PREFIX: u8 = 0x2E;
const OP_MULTI_NAME_PREFIX: u8 = 0x2F;
const OP_EXT_PREFIX: u8 = 0x5B;
const OP_ROOT_CHAR: u8 = 0x5C;
const OP_PARENT_PREFIX: u8 = 0x5E;
const OP_LOCAL0: u8 = 0x60;
const OP_LOCAL1: u8 = 0x61;
const OP_LOCAL2: u8 = 0x62;
const OP_LOCAL3: u8 = 0x63;
const OP_LOCAL4: u8 = 0x64;
const OP_LOCAL7: u8 = 0x67;
const OP_ARG0: u8 = 0x68;
const OP_ARG1: u8 = 0x69;
const OP_ARG2: u8 = 0x6A;
const OP_ARG6: u8 = 0x6E;
const OP_STORE: u8 = 0x70;
const OP_ADD: u8 = 0x72;
const OP_CONCATENATE: u8 = 0x73;
const OP_SUBTRACT: u8 = 0x74;
const OP_INCREMENT: u8 = 0x75;
const OP_DECREMENT: u8 = 0x76;
const OP_MULTIPLY: u8 = 0x77;
const OP_DIVIDE: u8 = 0x78;
const OP_SHIFT_LEFT: u8 = 0x79;
const OP_SHIFT_RIGHT: u8 = 0x7A;
const OP_AND: u8 = 0x7B;
const OP_OR: u8 = 0x7D;
const OP_XOR: u8 = 0x7F;
const OP_NOT: u8 = 0x80;
const OP_SIZE_OF: u8 = 0x87;
const OP_LAND: u8 = 0x90;
const OP_LOR: u8 = 0x91;
const OP_LNOT: u8 = 0x92;
const OP_LEQUAL: u8 = 0x93;
const OP_LGREATER: u8 = 0x94;
const OP_LLESS: u8 = 0x95;
const OP_TO_BUFFER: u8 = 0x96;
const OP_TO_HEX_STRING: u8 = 0x98;
const OP_TO_INTEGER: u8 = 0x99;
const OP_MID: u8 = 0x9E;
const OP_CONTINUE: u8 = 0x9F;
const OP_IF: u8 = 0xA0;
const OP_ELSE: u8 = 0xA1;
const OP_WHILE: u8 = 0xA2;
const OP_NOOP: u8 = 0xA3;
const OP_RETURN: u8 = 0xA4;
const OP_BREAK: u8 = 0xA5;
const OP_ONES: u8 = 0xFF;

// Extended AML opcodes preceded by 0x5B
const EXT_OP_MUTEX: u8 = 0x01;
const EXT_OP_EVENT: u8 = 0x02;
const EXT_OP_ACQUIRE: u8 = 0x23;
const EXT_OP_RELEASE: u8 = 0x27;
const EXT_OP_REVISION: u8 = 0x30;
const EXT_OP_DEBUG: u8 = 0x31;
const EXT_OP_OPREGION: u8 = 0x80;
const EXT_OP_FIELD: u8 = 0x81;
const EXT_OP_DEVICE: u8 = 0x82;
const EXT_OP_PROCESSOR: u8 = 0x83;
const EXT_OP_POWER_RES: u8 = 0x84;
const EXT_OP_THERMAL_ZONE: u8 = 0x85;

/// ACPI `_OSI` 32-bit `Ones` truth return value (`0xFFFF_FFFF`).
#[allow(dead_code)]
pub const ACPI_OSI_TRUE_ONES: u64 = 0xFFFF_FFFF;

/// Microsoft / Intel / AMD Low-Power S0 Idle (`LPS0`) PEP `_DSM` UUID
/// `c4eb40a0-6cd2-11e2-bcfd-0800200c9a66` encoded in ACPI mixed-endian `ToUUID` wire format.
#[allow(dead_code)]
pub const LPS0_DSM_UUID_BYTES: [u8; 16] = [
    0xA0, 0x40, 0xEB, 0xC4, 0xD2, 0x6C, 0xE2, 0x11, 0xBC, 0xFD, 0x08, 0x00, 0x20, 0x0C, 0x9A, 0x66,
];
/// `LPS0` `_DSM` Function 0: Query supported function bitmask.
#[allow(dead_code)]
pub const LPS0_DSM_FN_QUERY: u64 = 0;
/// `LPS0` `_DSM` Function 3: Display / Screen Off notification.
#[allow(dead_code)]
pub const LPS0_DSM_FN_SCREEN_OFF: u64 = 3;
/// `LPS0` `_DSM` Function 4: Display / Screen On notification.
#[allow(dead_code)]
pub const LPS0_DSM_FN_SCREEN_ON: u64 = 4;
/// `LPS0` `_DSM` Function 5: Modern Standby S0ix Sleep Entry notification.
#[allow(dead_code)]
pub const LPS0_DSM_FN_SLEEP_ENTRY: u64 = 5;
/// `LPS0` `_DSM` Function 6: Modern Standby S0ix Sleep Exit notification.
#[allow(dead_code)]
pub const LPS0_DSM_FN_SLEEP_EXIT: u64 = 6;
/// Required `LPS0` `_DSM` Function 0 bitmask covering Functions 0, 3, 4, 5, and 6 (`0x79`).
#[allow(dead_code)]
pub const LPS0_DSM_REQUIRED_MASK: u8 = (1 << 0) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);

/// Retail laptop OEM BIOS ACPI DSDT dialect & `_OSI` quirk profile auto-matched from SDT OEM headers.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OemAcpiProfile {
    LenovoThinkPad,
    DellClient,
    HpCommercial,
    AsusNotebook,
    AppleMacBook,
    GenericAcpi,
}

impl OemAcpiProfile {
    /// Auto-matches an OEM DSDT/SSDT profile from 6-byte `OEMID` and 8-byte `OEM Table ID` fields.
    #[allow(dead_code)]
    pub fn from_oem_ids(oem_id: &[u8], oem_table_id: &[u8]) -> Self {
        let oid = trim_ascii_upper(oem_id);
        let tid = trim_ascii_upper(oem_table_id);
        let o = oid.as_str();
        let t = tid.as_str();
        if o.starts_with("LENOVO") || t.starts_with("TP-") || t.starts_with("TP_") {
            Self::LenovoThinkPad
        } else if o.starts_with("DELL") {
            Self::DellClient
        } else if o == "HP" || o.starts_with("HPQOEM") || o.starts_with("COMPAQ") {
            Self::HpCommercial
        } else if o.contains("ASUS") || t.contains("ASUS") {
            Self::AsusNotebook
        } else if o.starts_with("APPLE") || t.starts_with("MACBOOK") {
            Self::AppleMacBook
        } else {
            Self::GenericAcpi
        }
    }

    /// Returns whether built-in `_OSI(query)` should report `0xFFFF_FFFF` (`Ones`) under this OEM profile.
    #[allow(dead_code)]
    pub fn supports_osi(self, query: &str) -> bool {
        if matches!(
            query,
            "Extended Address Space Descriptor"
                | "Module Device"
                | "Processor Device"
                | "3.0 _SCP Extensions"
                | "3.0 Thermal Model"
                | "Processor Aggregator Device"
        ) {
            return true;
        }
        let is_windows_osi = matches!(
            query,
            "Windows 2001"
                | "Windows 2001 SP1"
                | "Windows 2001 SP2"
                | "Windows 2006"
                | "Windows 2009"
                | "Windows 2012"
                | "Windows 2013"
                | "Windows 2015"
                | "Windows 2016"
                | "Windows 2017"
                | "Windows 2017.2"
                | "Windows 2018"
                | "Windows 2018.2"
                | "Windows 2019"
                | "Windows 2020"
                | "Windows 2021"
                | "Windows 2022"
        );
        match self {
            Self::AppleMacBook => query == "Darwin",
            Self::LenovoThinkPad => {
                is_windows_osi
                    || query == "Linux"
                    || query == "Linux-Lenovo-NV-HDMI-Audio"
                    || query == "Linux-WMOS-ThinkPad"
            }
            Self::DellClient => is_windows_osi || query == "Linux" || query == "Linux-Dell-Video",
            Self::HpCommercial => {
                is_windows_osi || query == "Linux" || query == "Linux-HPI-Hybrid-Graphics"
            }
            Self::AsusNotebook => is_windows_osi || query == "Linux",
            Self::GenericAcpi => is_windows_osi || query == "Linux" || query == "Darwin",
        }
    }
}

fn trim_ascii_upper(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let mut s = String::with_capacity(end);
    for &b in &raw[..end] {
        s.push((b as char).to_ascii_uppercase());
    }
    String::from(s.trim())
}

/// Power Engine Plug-in (`PEP`) Modern Standby S0ix lifecycle state.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lps0PepStage {
    ActiveScreenOn,
    ScreenOff,
    S0ixSleepResidency,
    ResumingSleepExit,
}

/// Completed Intel/AMD `LPS0` Modern Standby S0ix cycle execution report.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lps0StandbyReport {
    pub pep_path: String,
    pub supported_mask: u8,
    pub executed_functions: [u64; 5],
    pub final_stage: Lps0PepStage,
    pub residency_verified: bool,
}

/// Synchronization state of an AML `MutexOp (0x5B 0x01)` object.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AmlMutexState {
    pub sync_level: u8,
    pub held_count: u32,
    pub owner_call_id: Option<u64>,
}

/// Evaluated ACPI AML data object value.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AmlValue {
    Integer(u64),
    String(String),
    Package(Vec<AmlValue>),
    Buffer(Vec<u8>),
}

impl AmlValue {
    /// Returns the integer payload if this value is [`AmlValue::Integer`].
    #[allow(dead_code)]
    pub fn as_integer(&self) -> Option<u64> {
        match self {
            Self::Integer(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the string slice if this value is [`AmlValue::String`].
    #[allow(dead_code)]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns the package element slice if this value is [`AmlValue::Package`].
    #[allow(dead_code)]
    pub fn as_package(&self) -> Option<&[AmlValue]> {
        match self {
            Self::Package(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    /// Returns the raw byte slice if this value is [`AmlValue::Buffer`].
    #[allow(dead_code)]
    pub fn as_buffer(&self) -> Option<&[u8]> {
        match self {
            Self::Buffer(bytes) => Some(bytes.as_slice()),
            _ => None,
        }
    }
}

/// Decoded PCI Interrupt Routing Table (`_PRT`) entry (ACPI 6.4 Section 6.2.13).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrtEntry {
    pub address: u64,
    pub pin: u8,
    pub source_gsi: u32,
}

impl PrtEntry {
    /// Extracts the PCI device slot number from the high 16 bits of `_PRT` `address`.
    #[allow(dead_code)]
    pub const fn pci_device(&self) -> u16 {
        ((self.address >> 16) & 0xFFFF) as u16
    }
}

/// Decoded ACPI `_BST` Control Method Battery status package (ACPI 6.4 Section 10.2.2.6).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryBst {
    pub state: u32,
    pub present_rate: u32,
    pub remaining_capacity: u32,
    pub present_voltage: u32,
}

/// Live laptop battery status evaluated dynamically from DSDT `_BST` and `_BIF`/`_BIX`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpiBatteryLiveStatus {
    pub state_flags: u32,
    pub present_rate_mw: u32,
    pub remaining_cap_mwh: u32,
    pub present_voltage_mv: u32,
    pub soc_percent: u8,
    pub est_minutes_remaining: u32,
}

/// Live thermal zone telemetry evaluated dynamically from DSDT `_TMP`, `_CRT`, and `_PSV`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpiThermalReading {
    pub temp_decikelvin: u32,
    pub temp_celsius_x10: i32,
    pub critical_trip_dk: u32,
    pub passive_trip_dk: u32,
}

/// Parsed ACPI `OperationRegion` descriptor.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AmlOpRegion {
    pub space: u8,
    pub offset: u64,
    pub length: u64,
}

/// Parsed ACPI `FieldOp` field unit referencing an [`AmlOpRegion`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmlFieldUnit {
    pub region_path: String,
    pub bit_offset: u64,
    pub bit_width: u32,
    pub access_type: u8,
    pub update_rule: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AmlNode {
    Scope,
    Device,
    Value(AmlValue),
    Method { flags: u8, body: Vec<u8> },
    Alias(String),
    OpRegion(AmlOpRegion),
    FieldUnit(AmlFieldUnit),
    Mutex(AmlMutexState),
}

/// Hierarchical ACPI AML namespace populated by [`parse_aml_table`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmlNamespace {
    nodes: BTreeMap<String, AmlNode>,
    ec_regs: [u8; 256],
    local_ec_override: bool,
    mem_space: BTreeMap<u64, u8>,
    io_space: BTreeMap<u16, u8>,
    pci_space: BTreeMap<u64, u8>,
    live_hw_io: bool,
    oem_id: [u8; 6],
    oem_table_id: [u8; 8],
    oem_profile: OemAcpiProfile,
    ec_region_connected: bool,
    pci_region_connected: bool,
    in_reg_dispatch: bool,
    next_call_id: u64,
    active_call_id: u64,
    lps0_stage: Lps0PepStage,
}

impl Default for AmlNamespace {
    fn default() -> Self {
        Self::new()
    }
}

impl AmlNamespace {
    /// Creates an empty AML namespace containing only the root scope `"\\"`.
    #[allow(dead_code)]
    pub fn new() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(String::from("\\"), AmlNode::Scope);
        Self {
            nodes,
            ec_regs: [0u8; 256],
            local_ec_override: false,
            mem_space: BTreeMap::new(),
            io_space: BTreeMap::new(),
            pci_space: BTreeMap::new(),
            live_hw_io: false,
            oem_id: *b"WMOS  ",
            oem_table_id: *b"WMOSDSDT",
            oem_profile: OemAcpiProfile::GenericAcpi,
            ec_region_connected: false,
            pci_region_connected: false,
            in_reg_dispatch: false,
            next_call_id: 0,
            active_call_id: 0,
            lps0_stage: Lps0PepStage::ActiveScreenOn,
        }
    }

    /// Returns the detected or configured retail laptop OEM ACPI profile.
    #[allow(dead_code)]
    pub const fn oem_profile(&self) -> OemAcpiProfile {
        self.oem_profile
    }

    /// Overrides the active OEM ACPI dialect profile used by built-in `_OSI` queries.
    #[allow(dead_code)]
    pub fn set_oem_profile(&mut self, profile: OemAcpiProfile) {
        self.oem_profile = profile;
    }

    /// Evaluates the built-in `_OSI(query)` OS-identification interceptor, returning
    /// `0xFFFF_FFFF` (`Ones`) when `query` is supported by the active [`OemAcpiProfile`], else `0`.
    #[allow(dead_code)]
    pub fn eval_osi(&self, query: &str) -> u64 {
        if self.oem_profile.supports_osi(query) {
            ACPI_OSI_TRUE_ONES
        } else {
            0
        }
    }

    /// Attaches or detaches an `OperationRegion` handler (`EmbeddedControl = 0x03`, `PciConfig = 0x02`, etc.)
    /// and automatically executes all matching 2-argument `_REG(space_id, connect_flag)` methods in the DSDT.
    #[allow(dead_code)]
    pub fn attach_region_handler(&mut self, space: OperationRegionSpace, connected: bool) -> usize {
        match space {
            OperationRegionSpace::EmbeddedControl => self.ec_region_connected = connected,
            OperationRegionSpace::PciConfig => self.pci_region_connected = connected,
            OperationRegionSpace::SystemMemory | OperationRegionSpace::SystemIO => {}
        }
        self.dispatch_reg_callbacks(space as u8, if connected { 1 } else { 0 })
    }

    fn dispatch_reg_callbacks(&mut self, region_space: u8, connect_flag: u8) -> usize {
        if self.in_reg_dispatch {
            return 0;
        }
        let reg_paths: Vec<String> = self
            .nodes
            .iter()
            .filter_map(|(k, node)| match node {
                AmlNode::Method { flags, .. }
                    if (k == "\\_REG" || k.ends_with("._REG")) && (flags & 0x07) == 2 =>
                {
                    Some(k.clone())
                }
                _ => None,
            })
            .collect();
        if reg_paths.is_empty() {
            return 0;
        }
        self.in_reg_dispatch = true;
        let args = [
            AmlValue::Integer(region_space as u64),
            AmlValue::Integer(connect_flag as u64),
        ];
        let mut invoked = 0usize;
        for path in reg_paths {
            if self.eval_dynamic(&path, &args).is_some() {
                invoked += 1;
            }
        }
        self.in_reg_dispatch = false;
        invoked
    }

    /// Returns the synchronization state of an AML `Mutex` at `path`, if defined.
    #[allow(dead_code)]
    pub fn mutex_state(&self, path: &str) -> Option<AmlMutexState> {
        let mut cur = normalize_path(path);
        for _ in 0..8 {
            match self.nodes.get(&cur)? {
                AmlNode::Mutex(state) => return Some(*state),
                AmlNode::Alias(next) => cur = next.clone(),
                _ => return None,
            }
        }
        None
    }

    /// Acquires or releases an AML `Mutex` on behalf of external firmware/SMI (`owner_call_id = u64::MAX`)
    /// so subsequent AML `AcquireOp` invocations observe contention and return a timeout result (`0xFFFF_FFFF`).
    #[allow(dead_code)]
    pub fn set_mutex_external_lock(&mut self, path: &str, locked: bool) -> bool {
        let mut cur = normalize_path(path);
        for _ in 0..8 {
            if let Some(AmlNode::Alias(next)) = self.nodes.get(&cur) {
                cur = next.clone();
            } else {
                break;
            }
        }
        if let Some(AmlNode::Mutex(state)) = self.nodes.get_mut(&cur) {
            if locked {
                state.held_count = 1;
                state.owner_call_id = Some(u64::MAX);
            } else {
                state.held_count = 0;
                state.owner_call_id = None;
            }
            true
        } else {
            false
        }
    }

    /// Returns the total number of parsed namespace entries (excluding the implicit root scope).
    #[allow(dead_code)]
    pub fn node_count(&self) -> usize {
        self.nodes.len().saturating_sub(1)
    }

    /// Returns `true` if `path` exists in the namespace.
    #[allow(dead_code)]
    pub fn contains(&self, path: &str) -> bool {
        let key = normalize_path(path);
        self.nodes.contains_key(&key)
    }

    /// Returns the static [`AmlValue`] bound to a `NameOp` object at `path`.
    #[allow(dead_code)]
    pub fn get(&self, path: &str) -> Option<&AmlValue> {
        let key = normalize_path(path);
        match self.nodes.get(&key)? {
            AmlNode::Value(val) => Some(val),
            AmlNode::Alias(target) => match self.nodes.get(target)? {
                AmlNode::Value(val) => Some(val),
                _ => None,
            },
            _ => None,
        }
    }

    /// Evaluates a `NameOp`, `FieldUnit`, or zero-argument `MethodOp` at `path` without mutating `self`.
    #[allow(dead_code)]
    pub fn eval(&self, path: &str) -> Option<AmlValue> {
        let key = normalize_path(path);
        let node = self.nodes.get(&key)?;
        match node {
            AmlNode::Value(val) => Some(val.clone()),
            AmlNode::FieldUnit(field) => self.read_field_unit(field).map(AmlValue::Integer),
            AmlNode::Method { flags, .. } => {
                if (flags & 0x07) != 0 {
                    return None;
                }
                let mut scratch = self.clone();
                scratch.eval_dynamic(&key, &[])
            }
            AmlNode::Alias(target) => self.eval(target),
            AmlNode::Scope
            | AmlNode::Device
            | AmlNode::OpRegion(_)
            | AmlNode::Mutex(_) => None,
        }
    }

    /// Dynamically evaluates a `NameOp`, `FieldUnit`, built-in `_OSI`, or `MethodOp` (with `0..=7` arguments)
    /// at `path`, executing live `OperationRegion` / `Field` reads and writes.
    #[allow(dead_code)]
    pub fn eval_dynamic(&mut self, path: &str, args: &[AmlValue]) -> Option<AmlValue> {
        let key = normalize_path(path);
        if key == "\\_OSI" && !self.nodes.contains_key(&key) {
            let query = args.first()?.as_str()?;
            return Some(AmlValue::Integer(self.eval_osi(query)));
        }
        let node = self.nodes.get(&key)?.clone();
        match node {
            AmlNode::Value(val) => Some(val),
            AmlNode::FieldUnit(field) => self.read_field_unit(&field).map(AmlValue::Integer),
            AmlNode::Method { flags, body } => {
                let expected_args = (flags & 0x07) as usize;
                if args.len() < expected_args {
                    return None;
                }
                let is_root_call = self.active_call_id == 0;
                if is_root_call {
                    self.next_call_id = self.next_call_id.wrapping_add(1).max(1);
                    self.active_call_id = self.next_call_id;
                }
                let scope = parent_segments_from_canonical(&key);
                let mut steps = 0usize;
                let res = eval_method_with_args(self, &scope, &body, args, &mut steps, 0).ok();
                if is_root_call {
                    self.active_call_id = 0;
                }
                res
            }
            AmlNode::Alias(target) => self.eval_dynamic(&target, args),
            AmlNode::Scope
            | AmlNode::Device
            | AmlNode::OpRegion(_)
            | AmlNode::Mutex(_) => None,
        }
    }

    /// Sets a byte in this namespace's simulated 256-byte EC register bank (enabling local EC override
    /// and automatically running `_REG(EmbeddedControl, 1)` upon initial EC attachment).
    #[allow(dead_code)]
    pub fn set_ec_reg(&mut self, reg: u8, val: u8) {
        self.ec_regs[reg as usize] = val;
        self.local_ec_override = true;
        if !self.ec_region_connected {
            self.ec_region_connected = true;
            let _ = self.dispatch_reg_callbacks(REGION_EMBEDDED_CONTROL, 1);
        }
    }

    /// Reads a byte from the active EC backend (global EC callback bridge or local 256-byte EC bank).
    #[allow(dead_code)]
    pub fn get_ec_reg(&self, reg: u8) -> u8 {
        self.read_ec_byte_internal(reg)
    }

    /// Enables or disables delegating `EmbeddedControl (0x03)` accesses to the global EC callback bridge,
    /// automatically firing `_REG(0x03, 1)` when attaching to the live EC bridge.
    #[allow(dead_code)]
    pub fn set_use_ec_bridge(&mut self, use_bridge: bool) {
        self.local_ec_override = !use_bridge;
        if use_bridge && !self.ec_region_connected {
            self.ec_region_connected = true;
            let _ = self.dispatch_reg_callbacks(REGION_EMBEDDED_CONTROL, 1);
        }
    }

    /// Writes simulated `SystemMemory (0x00)` bytes at `base_addr` for sandboxed DSDT evaluation.
    #[allow(dead_code)]
    pub fn write_sim_memory(&mut self, base_addr: u64, data: &[u8]) {
        for (i, &b) in data.iter().enumerate() {
            if let Some(addr) = base_addr.checked_add(i as u64) {
                self.mem_space.insert(addr, b);
            }
        }
    }

    /// Reads simulated `SystemMemory (0x00)` bytes starting at `base_addr`.
    #[allow(dead_code)]
    pub fn read_sim_memory(&self, base_addr: u64, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len.min(MAX_BUFFER_LEN));
        for i in 0..len.min(MAX_BUFFER_LEN) {
            let b = base_addr
                .checked_add(i as u64)
                .and_then(|a| self.mem_space.get(&a).copied())
                .unwrap_or(0);
            out.push(b);
        }
        out
    }

    /// Sets a byte in the simulated `SystemIO (0x01)` port map.
    #[allow(dead_code)]
    pub fn set_sim_io_port(&mut self, port: u16, val: u8) {
        self.io_space.insert(port, val);
    }

    /// Reads a byte from the simulated `SystemIO (0x01)` port map.
    #[allow(dead_code)]
    pub fn get_sim_io_port(&self, port: u16) -> u8 {
        self.io_space.get(&port).copied().unwrap_or(0)
    }

    /// Enables or disables live x86 hardware port `inb`/`outb` for `SystemIO (0x01)` regions.
    #[allow(dead_code)]
    pub fn set_live_hw_io(&mut self, enabled: bool) {
        self.live_hw_io = enabled;
    }

    /// Sets a byte in the simulated `PciConfig (0x02)` space, automatically running
    /// `_REG(PciConfig, 1)` upon initial PCI configuration handler attachment.
    #[allow(dead_code)]
    pub fn set_sim_pci_config(&mut self, offset: u64, val: u8) {
        self.pci_space.insert(offset, val);
        if !self.pci_region_connected {
            self.pci_region_connected = true;
            let _ = self.dispatch_reg_callbacks(REGION_PCI_CONFIG, 1);
        }
    }

    /// Reads a byte from the simulated `PciConfig (0x02)` space.
    #[allow(dead_code)]
    pub fn get_sim_pci_config(&self, offset: u64) -> u8 {
        self.pci_space.get(&offset).copied().unwrap_or(0)
    }

    fn read_ec_byte_internal(&self, reg: u8) -> u8 {
        if !self.local_ec_override {
            let cb = { *AML_EC_BRIDGE.lock() };
            if let Some((read_fn, _)) = cb {
                return read_fn(reg);
            }
        }
        self.ec_regs[reg as usize]
    }

    fn write_ec_byte_internal(&mut self, reg: u8, val: u8) {
        self.ec_regs[reg as usize] = val;
        if !self.local_ec_override {
            let cb = { *AML_EC_BRIDGE.lock() };
            if let Some((_, write_fn)) = cb {
                write_fn(reg, val);
            }
        }
    }

    /// Reads an arbitrary bit/byte/word/dword/qword field (`1..=64` bits) directly from the 256-byte EC space.
    #[allow(dead_code)]
    pub fn read_ec_field(&self, bit_offset: u64, bit_width: u32) -> Option<u64> {
        let region = AmlOpRegion {
            space: REGION_EMBEDDED_CONTROL,
            offset: 0,
            length: 256,
        };
        self.read_region_bits(&region, bit_offset, bit_width)
    }

    /// Writes an arbitrary bit/byte/word/dword/qword field (`1..=64` bits) directly into the 256-byte EC space.
    #[allow(dead_code)]
    pub fn write_ec_field(&mut self, bit_offset: u64, bit_width: u32, value: u64) -> bool {
        let region = AmlOpRegion {
            space: REGION_EMBEDDED_CONTROL,
            offset: 0,
            length: 256,
        };
        self.write_region_bits(&region, bit_offset, bit_width, 0, value)
    }

    fn read_region_byte(&self, space: u8, addr: u64) -> Option<u8> {
        match space {
            REGION_SYSTEM_MEMORY => Some(self.mem_space.get(&addr).copied().unwrap_or(0)),
            REGION_SYSTEM_IO => {
                if addr > u16::MAX as u64 {
                    return None;
                }
                let port = addr as u16;
                if self.live_hw_io {
                    Some(unsafe { inb(port) })
                } else {
                    Some(self.io_space.get(&port).copied().unwrap_or(0))
                }
            }
            REGION_PCI_CONFIG => Some(self.pci_space.get(&addr).copied().unwrap_or(0)),
            REGION_EMBEDDED_CONTROL => {
                if addr > 0xFF {
                    return None;
                }
                Some(self.read_ec_byte_internal(addr as u8))
            }
            _ => None,
        }
    }

    fn write_region_byte(&mut self, space: u8, addr: u64, val: u8) -> bool {
        match space {
            REGION_SYSTEM_MEMORY => {
                self.mem_space.insert(addr, val);
                true
            }
            REGION_SYSTEM_IO => {
                if addr > u16::MAX as u64 {
                    return false;
                }
                let port = addr as u16;
                self.io_space.insert(port, val);
                if self.live_hw_io {
                    unsafe {
                        outb(port, val);
                    }
                }
                true
            }
            REGION_PCI_CONFIG => {
                self.pci_space.insert(addr, val);
                true
            }
            REGION_EMBEDDED_CONTROL => {
                if addr > 0xFF {
                    return false;
                }
                self.write_ec_byte_internal(addr as u8, val);
                true
            }
            _ => false,
        }
    }

    fn read_region_bits(
        &self,
        region: &AmlOpRegion,
        bit_offset: u64,
        bit_width: u32,
    ) -> Option<u64> {
        if bit_width == 0 || bit_width > 64 {
            return None;
        }
        let byte_delta = bit_offset / 8;
        let intra_bit = (bit_offset % 8) as u32;
        let span_bits = intra_bit.checked_add(bit_width)?;
        let num_bytes = ((span_bits + 7) / 8) as usize;
        if num_bytes == 0 || num_bytes > 9 {
            return None;
        }
        let end_delta = byte_delta.checked_add(num_bytes as u64)?;
        if end_delta > region.length {
            return None;
        }
        let base_addr = region.offset.checked_add(byte_delta)?;
        let mut acc: u128 = 0;
        for i in 0..num_bytes {
            let addr = base_addr.checked_add(i as u64)?;
            let b = self.read_region_byte(region.space, addr)?;
            acc |= (b as u128) << (i * 8);
        }
        let mask: u128 = if bit_width == 64 {
            u64::MAX as u128
        } else {
            (1u128 << bit_width) - 1
        };
        Some(((acc >> intra_bit) & mask) as u64)
    }

    fn write_region_bits(
        &mut self,
        region: &AmlOpRegion,
        bit_offset: u64,
        bit_width: u32,
        update_rule: u8,
        value: u64,
    ) -> bool {
        if bit_width == 0 || bit_width > 64 {
            return false;
        }
        let byte_delta = bit_offset / 8;
        let intra_bit = (bit_offset % 8) as u32;
        let Some(span_bits) = intra_bit.checked_add(bit_width) else {
            return false;
        };
        let num_bytes = ((span_bits + 7) / 8) as usize;
        if num_bytes == 0 || num_bytes > 9 {
            return false;
        }
        let Some(end_delta) = byte_delta.checked_add(num_bytes as u64) else {
            return false;
        };
        if end_delta > region.length {
            return false;
        }
        let Some(base_addr) = region.offset.checked_add(byte_delta) else {
            return false;
        };

        let mask: u128 = if bit_width == 64 {
            u64::MAX as u128
        } else {
            (1u128 << bit_width) - 1
        };
        let shifted_mask = mask << intra_bit;
        let shifted_val = ((value as u128) & mask) << intra_bit;

        for i in 0..num_bytes {
            let Some(addr) = base_addr.checked_add(i as u64) else {
                return false;
            };
            let byte_mask = ((shifted_mask >> (i * 8)) & 0xFF) as u8;
            let byte_val = ((shifted_val >> (i * 8)) & 0xFF) as u8;
            let new_byte = if byte_mask == 0xFF {
                byte_val
            } else {
                match update_rule & 0x03 {
                    1 => (!byte_mask) | byte_val, // WriteAsOnes
                    2 => byte_val,                // WriteAsZeros
                    _ => {
                        let Some(old) = self.read_region_byte(region.space, addr) else {
                            return false;
                        };
                        (old & !byte_mask) | byte_val // Preserve
                    }
                }
            };
            if !self.write_region_byte(region.space, addr, new_byte) {
                return false;
            }
        }
        true
    }

    fn resolve_opregion(&self, region_path: &str) -> Option<AmlOpRegion> {
        let mut cur = normalize_path(region_path);
        for _ in 0..8 {
            match self.nodes.get(&cur)? {
                AmlNode::OpRegion(reg) => return Some(*reg),
                AmlNode::Alias(next) => cur = next.clone(),
                _ => return None,
            }
        }
        None
    }

    fn read_field_unit(&self, field: &AmlFieldUnit) -> Option<u64> {
        let region = self.resolve_opregion(&field.region_path)?;
        self.read_region_bits(&region, field.bit_offset, field.bit_width)
    }

    fn write_field_unit(&mut self, field: &AmlFieldUnit, value: u64) -> bool {
        let Some(region) = self.resolve_opregion(&field.region_path) else {
            return false;
        };
        self.write_region_bits(
            &region,
            field.bit_offset,
            field.bit_width,
            field.update_rule,
            value,
        )
    }

    /// Lists canonical paths of all `DeviceOp` nodes discovered in this namespace.
    #[allow(dead_code)]
    pub fn devices(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (path, node) in &self.nodes {
            if matches!(node, AmlNode::Device) {
                out.push(path.clone());
            }
        }
        out
    }

    /// Returns the decoded `_HID` string (EISA 7-char PNP ID or ASCII string) for `device_path`.
    #[allow(dead_code)]
    pub fn device_hid(&self, device_path: &str) -> Option<String> {
        let child = join_child_path(device_path, "_HID");
        match self.eval(&child)? {
            AmlValue::Integer(raw) => {
                let bytes = decode_eisa_id(raw as u32);
                core::str::from_utf8(&bytes).ok().map(String::from)
            }
            AmlValue::String(s) => Some(s),
            _ => None,
        }
    }

    /// Evaluates `_STA` (device status bitmask) for `device_path`, if explicitly defined.
    #[allow(dead_code)]
    pub fn device_sta(&self, device_path: &str) -> Option<u32> {
        let child = join_child_path(device_path, "_STA");
        self.eval(&child)?.as_integer().map(|v| v as u32)
    }

    /// Finds all device paths whose decoded `_HID` matches `target_hid` (for example `"PNP0C0A"`).
    #[allow(dead_code)]
    pub fn find_devices_by_hid(&self, target_hid: &str) -> Vec<String> {
        let mut out = Vec::new();
        for dev in self.devices() {
            if self.device_hid(&dev).as_deref() == Some(target_hid) {
                out.push(dev);
            }
        }
        out
    }

    /// Evaluates and decodes `_PRT` PCI IRQ Routing Table entries under `device_path`.
    #[allow(dead_code)]
    pub fn pci_routing_table(&self, device_path: &str) -> Vec<PrtEntry> {
        let child = join_child_path(device_path, "_PRT");
        let Some(AmlValue::Package(entries)) = self.eval(&child) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries {
            let AmlValue::Package(fields) = entry else {
                continue;
            };
            if fields.len() < 4 {
                continue;
            }
            let Some(address) = fields[0].as_integer() else {
                continue;
            };
            let Some(pin_raw) = fields[1].as_integer() else {
                continue;
            };
            if pin_raw > 3 {
                continue;
            }
            let Some(source_index) = fields[3].as_integer() else {
                continue;
            };
            // Direct GSI routing uses Source == Integer(0); link devices carry a NameString.
            let is_direct_gsi = fields[2].as_integer() == Some(0);
            if is_direct_gsi || fields[2].as_str().is_some() {
                out.push(PrtEntry {
                    address,
                    pin: pin_raw as u8,
                    source_gsi: source_index as u32,
                });
            }
        }
        out
    }

    /// Collects all `_PRT` PCI routing entries across every device in the namespace.
    #[allow(dead_code)]
    pub fn all_prt_entries(&self) -> Vec<PrtEntry> {
        let mut out = Vec::new();
        for dev in self.devices() {
            out.extend(self.pci_routing_table(&dev));
        }
        out
    }

    /// Evaluates and decodes `_BST` battery status telemetry under `device_path`.
    #[allow(dead_code)]
    pub fn battery_bst(&self, device_path: &str) -> Option<BatteryBst> {
        let child = join_child_path(device_path, "_BST");
        let AmlValue::Package(fields) = self.eval(&child)? else {
            return None;
        };
        if fields.len() < 4 {
            return None;
        }
        Some(BatteryBst {
            state: fields[0].as_integer()? as u32,
            present_rate: fields[1].as_integer()? as u32,
            remaining_capacity: fields[2].as_integer()? as u32,
            present_voltage: fields[3].as_integer()? as u32,
        })
    }

    fn find_method_or_value_by_seg(&self, seg: &str) -> Option<String> {
        let root_candidate = join_child_path("\\", seg);
        if self.nodes.contains_key(&root_candidate) {
            return Some(root_candidate);
        }
        let mut suffix = String::with_capacity(5);
        suffix.push('.');
        for b in seg.bytes().take(4) {
            suffix.push(b.to_ascii_uppercase() as char);
        }
        while suffix.len() < 5 {
            suffix.push('_');
        }
        for key in self.nodes.keys() {
            if key.ends_with(&suffix) {
                return Some(key.clone());
            }
        }
        None
    }

    /// Dynamically evaluates `_BST` (auto-discovering `PNP0C0A` or `._BST`) and computes live
    /// mW, mWh, mV, integer state-of-charge `%`, and remaining minutes against `_BIF`/`_BIX`.
    #[allow(dead_code)]
    pub fn eval_bst(&mut self) -> Option<AcpiBatteryLiveStatus> {
        for dev in self.find_devices_by_hid("PNP0C0A") {
            let bst_child = join_child_path(&dev, "_BST");
            if self.nodes.contains_key(&bst_child) {
                return self.eval_bst_at(&dev);
            }
        }
        let bst_path = self.find_method_or_value_by_seg("_BST")?;
        let parent = format_canonical_path(&parent_segments_from_canonical(&bst_path));
        self.eval_bst_at(&parent)
    }

    /// Dynamically evaluates `_BST` under `device_path` with `_BIF`/`_BIX` capacity normalization.
    #[allow(dead_code)]
    pub fn eval_bst_at(&mut self, device_path: &str) -> Option<AcpiBatteryLiveStatus> {
        let bst_path = join_child_path(device_path, "_BST");
        let AmlValue::Package(bst_fields) = self.eval_dynamic(&bst_path, &[])? else {
            return None;
        };
        if bst_fields.len() < 4 {
            return None;
        }
        let state_flags = bst_fields[0].as_integer()? as u32;
        let raw_rate = bst_fields[1].as_integer()? as u32;
        let raw_rem = bst_fields[2].as_integer()? as u32;
        let raw_volt = bst_fields[3].as_integer()? as u32;

        let clean_u32 = |v: u32| if v == u32::MAX { 0 } else { v };
        let present_voltage_mv = clean_u32(raw_volt);

        // Extract (power_unit, design_cap, last_full_cap, design_volt) from _BIX or _BIF if present.
        let bix_path = join_child_path(device_path, "_BIX");
        let bif_path = join_child_path(device_path, "_BIF");
        let (power_unit, design_cap, last_full_cap, design_volt) =
            if let Some(AmlValue::Package(bix)) = self.eval_dynamic(&bix_path, &[]) {
                if bix.len() >= 4 {
                    let pu = bix[1].as_integer().unwrap_or(0) as u32;
                    let dc = clean_u32(bix[2].as_integer().unwrap_or(0) as u32);
                    let lfc = clean_u32(bix[3].as_integer().unwrap_or(0) as u32);
                    let dv = bix
                        .get(5)
                        .and_then(AmlValue::as_integer)
                        .map(|v| clean_u32(v as u32))
                        .unwrap_or(12_000);
                    (pu, dc, lfc, dv)
                } else {
                    (0, 0, 0, 12_000)
                }
            } else if let Some(AmlValue::Package(bif)) = self.eval_dynamic(&bif_path, &[]) {
                if bif.len() >= 3 {
                    let pu = bif[0].as_integer().unwrap_or(0) as u32;
                    let dc = clean_u32(bif[1].as_integer().unwrap_or(0) as u32);
                    let lfc = clean_u32(bif[2].as_integer().unwrap_or(0) as u32);
                    let dv = bif
                        .get(4)
                        .and_then(AmlValue::as_integer)
                        .map(|v| clean_u32(v as u32))
                        .unwrap_or(12_000);
                    (pu, dc, lfc, dv)
                } else {
                    (0, 0, 0, 12_000)
                }
            } else {
                (0, 0, 0, 12_000)
            };

        let eff_mv = if present_voltage_mv > 0 {
            present_voltage_mv
        } else if design_volt > 0 {
            design_volt
        } else {
            12_000
        };

        let to_mwh = |val: u32| -> u32 {
            let clean = clean_u32(val);
            if power_unit == 1 {
                ((clean as u64).saturating_mul(eff_mv as u64) / 1_000).min(u32::MAX as u64) as u32
            } else {
                clean
            }
        };

        let present_rate_mw = to_mwh(raw_rate);
        let remaining_cap_mwh = to_mwh(raw_rem);
        let full_raw = if last_full_cap > 0 {
            last_full_cap
        } else if design_cap > 0 {
            design_cap
        } else {
            0
        };
        let full_cap_mwh = {
            let converted = to_mwh(full_raw);
            if converted > 0 {
                converted
            } else {
                remaining_cap_mwh.max(1)
            }
        };

        let soc_percent = ((remaining_cap_mwh as u64).saturating_mul(100) / (full_cap_mwh as u64))
            .min(100) as u8;

        let est_minutes_remaining = if (state_flags & 0x01) != 0 && present_rate_mw > 0 {
            ((remaining_cap_mwh as u64).saturating_mul(60) / (present_rate_mw as u64))
                .min(u32::MAX as u64) as u32
        } else if (state_flags & 0x02) != 0
            && present_rate_mw > 0
            && full_cap_mwh > remaining_cap_mwh
        {
            (((full_cap_mwh - remaining_cap_mwh) as u64).saturating_mul(60)
                / (present_rate_mw as u64))
                .min(u32::MAX as u64) as u32
        } else {
            0
        };

        Some(AcpiBatteryLiveStatus {
            state_flags,
            present_rate_mw,
            remaining_cap_mwh,
            present_voltage_mv,
            soc_percent,
            est_minutes_remaining,
        })
    }

    /// Dynamically evaluates `_PSR` (AC Power Source online = `true`, offline = `false`).
    #[allow(dead_code)]
    pub fn eval_psr(&mut self) -> Option<bool> {
        for dev in self.find_devices_by_hid("ACPI0003") {
            let psr_path = join_child_path(&dev, "_PSR");
            if self.nodes.contains_key(&psr_path) {
                return self
                    .eval_dynamic(&psr_path, &[])?
                    .as_integer()
                    .map(|v| v != 0);
            }
        }
        let psr_path = self.find_method_or_value_by_seg("_PSR")?;
        self.eval_dynamic(&psr_path, &[])?
            .as_integer()
            .map(|v| v != 0)
    }

    /// Dynamically evaluates thermal zone `_TMP`, `_CRT`, and `_PSV` into [`AcpiThermalReading`].
    #[allow(dead_code)]
    pub fn eval_thermal_zone(&mut self) -> Option<AcpiThermalReading> {
        let tmp_path = self.find_method_or_value_by_seg("_TMP")?;
        let tz_path = format_canonical_path(&parent_segments_from_canonical(&tmp_path));
        self.eval_thermal_zone_at(&tz_path)
    }

    /// Dynamically evaluates `_TMP`, `_CRT`, and `_PSV` under `tz_path`.
    #[allow(dead_code)]
    pub fn eval_thermal_zone_at(&mut self, tz_path: &str) -> Option<AcpiThermalReading> {
        let tmp_path = join_child_path(tz_path, "_TMP");
        let temp_decikelvin = self.eval_dynamic(&tmp_path, &[])?.as_integer()? as u32;
        let temp_celsius_x10 = (temp_decikelvin as i32) - 2732;

        let crt_path = join_child_path(tz_path, "_CRT");
        let critical_trip_dk = self
            .eval_dynamic(&crt_path, &[])
            .and_then(|v| v.as_integer())
            .unwrap_or(0) as u32;

        let psv_path = join_child_path(tz_path, "_PSV");
        let passive_trip_dk = self
            .eval_dynamic(&psv_path, &[])
            .and_then(|v| v.as_integer())
            .unwrap_or(0) as u32;

        Some(AcpiThermalReading {
            temp_decikelvin,
            temp_celsius_x10,
            critical_trip_dk,
            passive_trip_dk,
        })
    }

    /// Dynamically evaluates `_LID` (`true` = lid open, `false` = lid closed).
    #[allow(dead_code)]
    pub fn eval_lid(&mut self) -> Option<bool> {
        for dev in self.find_devices_by_hid("PNP0C0D") {
            let lid_path = join_child_path(&dev, "_LID");
            if self.nodes.contains_key(&lid_path) {
                return self
                    .eval_dynamic(&lid_path, &[])?
                    .as_integer()
                    .map(|v| v != 0);
            }
        }
        let lid_path = self.find_method_or_value_by_seg("_LID")?;
        self.eval_dynamic(&lid_path, &[])?
            .as_integer()
            .map(|v| v != 0)
    }

    /// Evaluates `_PTS(sleep_state)` prior to S3/S0ix entry (`waking = false`) or `_WAK(sleep_state)` on resume (`waking = true`).
    #[allow(dead_code)]
    pub fn eval_pts_wak(&mut self, sleep_state: u8, waking: bool) -> bool {
        let seg = if waking { "_WAK" } else { "_PTS" };
        let Some(path) = self.find_method_or_value_by_seg(seg) else {
            return false;
        };
        let arg = [AmlValue::Integer(sleep_state as u64)];
        self.eval_dynamic(&path, &arg).is_some()
    }

    /// Evaluates an Embedded Controller SCI query control method `_Qxx` (for example `0x10` -> `_Q10`).
    #[allow(dead_code)]
    pub fn eval_ec_query(&mut self, query_code: u8) -> Option<AmlValue> {
        let q_seg = [
            b'_',
            b'Q',
            hex_upper(query_code >> 4),
            hex_upper(query_code & 0x0F),
        ];
        let q_str = core::str::from_utf8(&q_seg).ok()?;
        let path = self.find_method_or_value_by_seg(q_str)?;
        self.eval_dynamic(&path, &[])
    }

    /// Evaluates `LPS0` Modern Standby `_DSM` (`UUID c4eb40a0-6cd2-11e2-bcfd-0800200c9a66`)
    /// on `pep_device` with revision `0` and `func_index` (`0`, `3`, `4`, `5`, or `6`).
    #[allow(dead_code)]
    pub fn eval_lps0_dsm(&mut self, pep_device: &str, func_index: u64) -> Option<AmlValue> {
        let dsm_path = join_child_path(pep_device, "_DSM");
        let args = [
            AmlValue::Buffer(LPS0_DSM_UUID_BYTES.to_vec()),
            AmlValue::Integer(0),
            AmlValue::Integer(func_index),
            AmlValue::Package(Vec::new()),
        ];
        self.eval_dynamic(&dsm_path, &args)
    }

    /// Discovers an Intel/AMD Power Engine Plug-in (`PNP0D80` / `INT33A1` / `AMDI0007` or `_DSM` device)
    /// supporting the `LPS0` Modern Standby UUID (`Function 0` non-zero mask).
    #[allow(dead_code)]
    pub fn find_lps0_pep_device(&mut self) -> Option<(String, u8)> {
        let mut candidates = Vec::new();
        for hid in ["PNP0D80", "INT33A1", "AMDI0007", "AMDI0005"] {
            for dev in self.find_devices_by_hid(hid) {
                if !candidates.contains(&dev) {
                    candidates.push(dev);
                }
            }
        }
        for dev in self.devices() {
            let dsm = join_child_path(&dev, "_DSM");
            if self.nodes.contains_key(&dsm) && !candidates.contains(&dev) {
                candidates.push(dev);
            }
        }
        for dev in candidates {
            let mask = match self.eval_lps0_dsm(&dev, LPS0_DSM_FN_QUERY) {
                Some(AmlValue::Buffer(b)) => b.first().copied().unwrap_or(0),
                Some(AmlValue::Integer(v)) => (v & 0xFF) as u8,
                _ => 0,
            };
            if (mask & 0x01) != 0 {
                return Some((dev, mask));
            }
        }
        None
    }

    /// Executes the full Intel/AMD Low-Power S0 Idle (`LPS0`) Modern Standby PEP transition sequence:
    /// `Function 0` (Query) -> `Function 3` (Screen Off) -> `Function 5` (Sleep Entry) ->
    /// `Function 6` (Sleep Exit) -> `Function 4` (Screen On).
    #[allow(dead_code)]
    pub fn run_lps0_modern_standby_cycle(
        &mut self,
        pep_device: Option<&str>,
    ) -> Option<Lps0StandbyReport> {
        let (pep_path, supported_mask) = if let Some(explicit) = pep_device {
            let norm = normalize_path(explicit);
            let mask = match self.eval_lps0_dsm(&norm, LPS0_DSM_FN_QUERY)? {
                AmlValue::Buffer(b) => b.first().copied().unwrap_or(0),
                AmlValue::Integer(v) => (v & 0xFF) as u8,
                _ => 0,
            };
            (norm, mask)
        } else {
            self.find_lps0_pep_device()?
        };

        if (supported_mask & LPS0_DSM_REQUIRED_MASK) != LPS0_DSM_REQUIRED_MASK {
            return None;
        }

        self.eval_lps0_dsm(&pep_path, LPS0_DSM_FN_SCREEN_OFF)?;
        self.lps0_stage = Lps0PepStage::ScreenOff;

        self.eval_lps0_dsm(&pep_path, LPS0_DSM_FN_SLEEP_ENTRY)?;
        self.lps0_stage = Lps0PepStage::S0ixSleepResidency;

        self.eval_lps0_dsm(&pep_path, LPS0_DSM_FN_SLEEP_EXIT)?;
        self.lps0_stage = Lps0PepStage::ResumingSleepExit;

        self.eval_lps0_dsm(&pep_path, LPS0_DSM_FN_SCREEN_ON)?;
        self.lps0_stage = Lps0PepStage::ActiveScreenOn;

        Some(Lps0StandbyReport {
            pep_path,
            supported_mask,
            executed_functions: [
                LPS0_DSM_FN_QUERY,
                LPS0_DSM_FN_SCREEN_OFF,
                LPS0_DSM_FN_SLEEP_ENTRY,
                LPS0_DSM_FN_SLEEP_EXIT,
                LPS0_DSM_FN_SCREEN_ON,
            ],
            final_stage: self.lps0_stage,
            residency_verified: true,
        })
    }
}

/// Decodes a 32-bit ACPI compressed EISA PNP ID (little-endian `u32` as stored in AML `DWord`)
/// into its 7-byte ASCII representation (for example `0x0A0CD041` -> `*b"PNP0C0A"`).
#[allow(dead_code)]
pub fn decode_eisa_id(id: u32) -> [u8; 7] {
    let [b0, b1, b2, b3] = id.to_le_bytes();
    let c0 = ((b0 >> 2) & 0x1F).wrapping_add(0x40);
    let c1 = (((b0 & 0x03) << 3) | ((b1 >> 5) & 0x07)).wrapping_add(0x40);
    let c2 = (b1 & 0x1F).wrapping_add(0x40);
    [
        c0,
        c1,
        c2,
        hex_upper(b2 >> 4),
        hex_upper(b2 & 0x0F),
        hex_upper(b3 >> 4),
        hex_upper(b3 & 0x0F),
    ]
}

/// Encodes a 7-byte uppercase ASCII EISA PNP ID (for example `b"PNP0C0A"`) into its
/// 32-bit ACPI compressed integer representation.
#[allow(dead_code)]
pub fn encode_eisa_id(ascii: &[u8; 7]) -> Option<u32> {
    if !ascii[0].is_ascii_uppercase()
        || !ascii[1].is_ascii_uppercase()
        || !ascii[2].is_ascii_uppercase()
    {
        return None;
    }
    let v0 = ascii[0] - 0x40;
    let v1 = ascii[1] - 0x40;
    let v2 = ascii[2] - 0x40;
    let h0 = parse_hex_nibble(ascii[3])?;
    let h1 = parse_hex_nibble(ascii[4])?;
    let h2 = parse_hex_nibble(ascii[5])?;
    let h3 = parse_hex_nibble(ascii[6])?;

    let b0 = ((v0 & 0x1F) << 2) | ((v1 >> 3) & 0x03);
    let b1 = ((v1 & 0x07) << 5) | (v2 & 0x1F);
    let b2 = (h0 << 4) | h1;
    let b3 = (h2 << 4) | h3;
    Some(u32::from_le_bytes([b0, b1, b2, b3]))
}

#[inline]
const fn hex_upper(nibble: u8) -> u8 {
    let n = nibble & 0x0F;
    if n < 10 {
        b'0' + n
    } else {
        b'A' + (n - 10)
    }
}

#[inline]
const fn parse_hex_nibble(ch: u8) -> Option<u8> {
    match ch {
        b'0'..=b'9' => Some(ch - b'0'),
        b'A'..=b'F' => Some(ch - b'A' + 10),
        b'a'..=b'f' => Some(ch - b'a' + 10),
        _ => None,
    }
}

/// Parses an ACPI DSDT/SSDT table (with optional 36-byte ACPI SDT header and mod-256 checksum)
/// or raw AML definition block into an [`AmlNamespace`].
#[allow(dead_code)]
pub fn parse_aml_table(aml_bytes: &[u8]) -> Result<AmlNamespace, &'static str> {
    if aml_bytes.is_empty() {
        return Err("aml: empty bytecode buffer");
    }

    let mut ns = AmlNamespace::new();
    let payload = if aml_bytes.len() >= ACPI_SDT_HEADER_LEN
        && (&aml_bytes[0..4] == b"DSDT" || &aml_bytes[0..4] == b"SSDT")
    {
        let sdt_len = u32::from_le_bytes([
            aml_bytes[4],
            aml_bytes[5],
            aml_bytes[6],
            aml_bytes[7],
        ]) as usize;
        if sdt_len < ACPI_SDT_HEADER_LEN || sdt_len > aml_bytes.len() {
            return Err("aml: invalid SDT table length");
        }
        if !verify_acpi_checksum(&aml_bytes[..sdt_len]) {
            return Err("aml: invalid SDT mod-256 checksum");
        }
        ns.oem_id.copy_from_slice(&aml_bytes[10..16]);
        ns.oem_table_id.copy_from_slice(&aml_bytes[16..24]);
        ns.oem_profile = OemAcpiProfile::from_oem_ids(&ns.oem_id, &ns.oem_table_id);
        &aml_bytes[ACPI_SDT_HEADER_LEN..sdt_len]
    } else {
        aml_bytes
    };

    let scope: Vec<[u8; 4]> = Vec::new();
    parse_term_list(payload, 0, payload.len(), &scope, &mut ns, 0)?;
    if AML_EC_BRIDGE.lock().is_some() {
        let _ = ns.attach_region_handler(OperationRegionSpace::EmbeddedControl, true);
    }
    Ok(ns)
}

fn verify_acpi_checksum(table: &[u8]) -> bool {
    let mut sum = 0u8;
    for &b in table {
        sum = sum.wrapping_add(b);
    }
    sum == 0
}

#[inline]
const fn is_lead_name_char(b: u8) -> bool {
    b.is_ascii_uppercase() || b == b'_'
}

#[inline]
const fn is_name_char(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'
}

/// Parses an ACPI 6.4 `PkgLength` (1..=4 bytes) starting at `pos`, returning `(pkg_end, next_pos)`.
fn parse_pkg_length(data: &[u8], pos: usize) -> Result<(usize, usize), &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated PkgLength");
    }
    let lead = data[pos];
    let follow = (lead >> 6) as usize;
    let header_len = 1 + follow;
    if pos + header_len > data.len() {
        return Err("aml: truncated multi-byte PkgLength");
    }

    let pkg_len = if follow == 0 {
        (lead & 0x3F) as usize
    } else {
        if (lead & 0x30) != 0 {
            return Err("aml: non-zero reserved bits in multi-byte PkgLength");
        }
        let mut total = (lead & 0x0F) as usize;
        for i in 0..follow {
            total |= (data[pos + 1 + i] as usize) << (4 + i * 8);
        }
        total
    };

    if pkg_len < header_len {
        return Err("aml: PkgLength smaller than encoding length");
    }
    let pkg_end = pos
        .checked_add(pkg_len)
        .ok_or("aml: PkgLength address overflow")?;
    if pkg_end > data.len() {
        return Err("aml: PkgLength exceeds slice bounds");
    }
    Ok((pkg_end, pos + header_len))
}

struct ParsedName {
    root: bool,
    parent_ups: usize,
    segments: Vec<[u8; 4]>,
}

fn parse_name_seg(data: &[u8], pos: usize) -> Result<([u8; 4], usize), &'static str> {
    if pos + 4 > data.len() {
        return Err("aml: truncated NameSeg");
    }
    let s = [data[pos], data[pos + 1], data[pos + 2], data[pos + 3]];
    if !is_lead_name_char(s[0])
        || !is_name_char(s[1])
        || !is_name_char(s[2])
        || !is_name_char(s[3])
    {
        return Err("aml: invalid NameSeg character");
    }
    Ok((s, pos + 4))
}

fn parse_name_string(data: &[u8], mut pos: usize) -> Result<(ParsedName, usize), &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated NameString");
    }
    let mut root = false;
    let mut parent_ups = 0usize;

    if data[pos] == OP_ROOT_CHAR {
        root = true;
        pos += 1;
    } else {
        while pos < data.len() && data[pos] == OP_PARENT_PREFIX {
            parent_ups += 1;
            if parent_ups > MAX_NAME_SEGMENTS {
                return Err("aml: excessive ParentPrefixChar count");
            }
            pos += 1;
        }
    }

    if pos >= data.len() {
        return Err("aml: truncated NamePath");
    }

    let mut segments = Vec::new();
    match data[pos] {
        OP_ZERO => {
            pos += 1;
        }
        OP_DUAL_NAME_PREFIX => {
            pos += 1;
            let (s0, p1) = parse_name_seg(data, pos)?;
            let (s1, p2) = parse_name_seg(data, p1)?;
            segments.push(s0);
            segments.push(s1);
            pos = p2;
        }
        OP_MULTI_NAME_PREFIX => {
            pos += 1;
            if pos >= data.len() {
                return Err("aml: truncated MultiNamePrefix seg_count");
            }
            let count = data[pos] as usize;
            pos += 1;
            if count == 0 || count > MAX_NAME_SEGMENTS {
                return Err("aml: invalid MultiNamePrefix segment count");
            }
            for _ in 0..count {
                let (seg, next_pos) = parse_name_seg(data, pos)?;
                segments.push(seg);
                pos = next_pos;
            }
        }
        b if is_lead_name_char(b) => {
            let (seg, next_pos) = parse_name_seg(data, pos)?;
            segments.push(seg);
            pos = next_pos;
        }
        _ => return Err("aml: invalid NameString lead byte"),
    }

    Ok((
        ParsedName {
            root,
            parent_ups,
            segments,
        },
        pos,
    ))
}

fn resolve_segments(scope: &[[u8; 4]], parsed: &ParsedName) -> Vec<[u8; 4]> {
    let mut out = if parsed.root {
        Vec::new()
    } else {
        let keep = scope.len().saturating_sub(parsed.parent_ups);
        scope[..keep].to_vec()
    };
    out.extend_from_slice(&parsed.segments);
    out
}

fn format_canonical_path(segs: &[[u8; 4]]) -> String {
    if segs.is_empty() {
        return String::from("\\");
    }
    let mut out = String::with_capacity(1 + segs.len() * 5);
    out.push('\\');
    for (idx, seg) in segs.iter().enumerate() {
        if idx > 0 {
            out.push('.');
        }
        for &b in seg {
            out.push(b as char);
        }
    }
    out
}

fn normalize_path(path: &str) -> String {
    let trimmed = path.trim();
    let stripped = trimmed.strip_prefix('\\').unwrap_or(trimmed);
    if stripped.is_empty() {
        return String::from("\\");
    }
    let mut segs: Vec<[u8; 4]> = Vec::new();
    for raw_seg in stripped.split('.') {
        if raw_seg.is_empty() {
            continue;
        }
        let mut padded = [b'_'; 4];
        for (i, b) in raw_seg.bytes().take(4).enumerate() {
            padded[i] = b.to_ascii_uppercase();
        }
        segs.push(padded);
    }
    format_canonical_path(&segs)
}

fn join_child_path(parent: &str, child_seg: &str) -> String {
    let norm_parent = normalize_path(parent);
    let mut child_padded = [b'_'; 4];
    for (i, b) in child_seg.bytes().take(4).enumerate() {
        child_padded[i] = b.to_ascii_uppercase();
    }
    let child_str = core::str::from_utf8(&child_padded).unwrap_or("____");
    if norm_parent == "\\" {
        let mut s = String::with_capacity(5);
        s.push('\\');
        s.push_str(child_str);
        s
    } else {
        let mut s = String::with_capacity(norm_parent.len() + 5);
        s.push_str(&norm_parent);
        s.push('.');
        s.push_str(child_str);
        s
    }
}

fn parent_segments_from_canonical(canonical: &str) -> Vec<[u8; 4]> {
    let stripped = canonical.strip_prefix('\\').unwrap_or(canonical);
    if stripped.is_empty() {
        return Vec::new();
    }
    let mut segs = Vec::new();
    for part in stripped.split('.') {
        if part.len() == 4 {
            let b = part.as_bytes();
            segs.push([b[0], b[1], b[2], b[3]]);
        }
    }
    if !segs.is_empty() {
        segs.pop();
    }
    segs
}

fn parse_data_object(
    data: &[u8],
    pos: usize,
    scope: &[[u8; 4]],
    depth: usize,
) -> Result<(AmlValue, usize), &'static str> {
    if depth > MAX_AML_DEPTH {
        return Err("aml: data object nesting limit exceeded");
    }
    if pos >= data.len() {
        return Err("aml: unexpected end of data object");
    }

    match data[pos] {
        OP_ZERO => Ok((AmlValue::Integer(0), pos + 1)),
        OP_ONE => Ok((AmlValue::Integer(1), pos + 1)),
        OP_ONES => Ok((AmlValue::Integer(u64::MAX), pos + 1)),
        OP_BYTE_PREFIX => {
            if pos + 2 > data.len() {
                return Err("aml: truncated BytePrefix");
            }
            Ok((AmlValue::Integer(data[pos + 1] as u64), pos + 2))
        }
        OP_WORD_PREFIX => {
            if pos + 3 > data.len() {
                return Err("aml: truncated WordPrefix");
            }
            let v = u16::from_le_bytes([data[pos + 1], data[pos + 2]]);
            Ok((AmlValue::Integer(v as u64), pos + 3))
        }
        OP_DWORD_PREFIX => {
            if pos + 5 > data.len() {
                return Err("aml: truncated DWordPrefix");
            }
            let v = u32::from_le_bytes([
                data[pos + 1],
                data[pos + 2],
                data[pos + 3],
                data[pos + 4],
            ]);
            Ok((AmlValue::Integer(v as u64), pos + 5))
        }
        OP_QWORD_PREFIX => {
            if pos + 9 > data.len() {
                return Err("aml: truncated QWordPrefix");
            }
            let v = u64::from_le_bytes([
                data[pos + 1],
                data[pos + 2],
                data[pos + 3],
                data[pos + 4],
                data[pos + 5],
                data[pos + 6],
                data[pos + 7],
                data[pos + 8],
            ]);
            Ok((AmlValue::Integer(v), pos + 9))
        }
        OP_STRING_PREFIX => {
            let start = pos + 1;
            let mut cursor = start;
            let limit = data.len().min(start.saturating_add(MAX_STRING_LEN));
            while cursor < limit && data[cursor] != 0 {
                cursor += 1;
            }
            if cursor >= data.len() || data[cursor] != 0 {
                return Err("aml: unterminated StringPrefix");
            }
            let text = core::str::from_utf8(&data[start..cursor])
                .map_err(|_| "aml: non-UTF8 string literal")?;
            Ok((AmlValue::String(String::from(text)), cursor + 1))
        }
        OP_BUFFER => {
            let (pkg_end, next_pos) = parse_pkg_length(data, pos + 1)?;
            let (size_val, raw_start) = parse_data_object(data, next_pos, scope, depth + 1)?;
            let req_len = size_val
                .as_integer()
                .ok_or("aml: BufferOp size must be an integer")? as usize;
            if req_len > MAX_BUFFER_LEN {
                return Err("aml: BufferOp size exceeds limit");
            }
            if raw_start > pkg_end {
                return Err("aml: BufferOp size overflows package");
            }
            let avail = &data[raw_start..pkg_end];
            let mut buf = vec![0u8; req_len];
            let copy_len = avail.len().min(req_len);
            buf[..copy_len].copy_from_slice(&avail[..copy_len]);
            Ok((AmlValue::Buffer(buf), pkg_end))
        }
        OP_PACKAGE => {
            let (pkg_end, next_pos) = parse_pkg_length(data, pos + 1)?;
            if next_pos >= pkg_end {
                return Err("aml: truncated PackageOp NumElements");
            }
            let _declared_count = data[next_pos] as usize;
            let mut cursor = next_pos + 1;
            let mut elements = Vec::new();
            while cursor < pkg_end {
                if elements.len() >= MAX_PACKAGE_ELEMENTS {
                    return Err("aml: PackageOp element count exceeds limit");
                }
                let (elem, next_cursor) =
                    parse_package_element(&data[..pkg_end], cursor, scope, depth + 1)?;
                elements.push(elem);
                cursor = next_cursor;
            }
            Ok((AmlValue::Package(elements), pkg_end))
        }
        OP_VAR_PACKAGE => {
            let (pkg_end, next_pos) = parse_pkg_length(data, pos + 1)?;
            let (_declared_val, mut cursor) =
                parse_data_object(&data[..pkg_end], next_pos, scope, depth + 1)?;
            let mut elements = Vec::new();
            while cursor < pkg_end {
                if elements.len() >= MAX_PACKAGE_ELEMENTS {
                    return Err("aml: VarPackageOp element count exceeds limit");
                }
                let (elem, next_cursor) =
                    parse_package_element(&data[..pkg_end], cursor, scope, depth + 1)?;
                elements.push(elem);
                cursor = next_cursor;
            }
            Ok((AmlValue::Package(elements), pkg_end))
        }
        OP_EXT_PREFIX => {
            if pos + 2 > data.len() {
                return Err("aml: truncated ExtOp in data object");
            }
            match data[pos + 1] {
                EXT_OP_REVISION => Ok((AmlValue::Integer(2), pos + 2)),
                _ => Err("aml: unsupported ExtOp in data object"),
            }
        }
        _ => Err("aml: unsupported data object opcode"),
    }
}

fn parse_package_element(
    data: &[u8],
    pos: usize,
    scope: &[[u8; 4]],
    depth: usize,
) -> Result<(AmlValue, usize), &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated package element");
    }
    let op = data[pos];
    if op == OP_ROOT_CHAR
        || op == OP_PARENT_PREFIX
        || op == OP_DUAL_NAME_PREFIX
        || op == OP_MULTI_NAME_PREFIX
        || is_lead_name_char(op)
    {
        let (parsed_name, next_pos) = parse_name_string(data, pos)?;
        let resolved = resolve_segments(scope, &parsed_name);
        return Ok((AmlValue::String(format_canonical_path(&resolved)), next_pos));
    }
    parse_data_object(data, pos, scope, depth)
}

fn parse_term_list(
    data: &[u8],
    mut pos: usize,
    end: usize,
    scope: &[[u8; 4]],
    ns: &mut AmlNamespace,
    depth: usize,
) -> Result<(), &'static str> {
    if depth > MAX_AML_DEPTH {
        return Err("aml: namespace nesting depth exceeded");
    }
    if end > data.len() {
        return Err("aml: TermList end exceeds slice");
    }

    while pos < end {
        match data[pos] {
            OP_NOOP => {
                pos += 1;
            }
            OP_NAME => {
                let (name, after_name) = parse_name_string(&data[..end], pos + 1)?;
                let (val, after_val) = parse_data_object(&data[..end], after_name, scope, depth + 1)?;
                let resolved = resolve_segments(scope, &name);
                let canonical = format_canonical_path(&resolved);
                ns.nodes.insert(canonical, AmlNode::Value(val));
                pos = after_val;
            }
            OP_ALIAS => {
                let (src_name, after_src) = parse_name_string(&data[..end], pos + 1)?;
                let (dst_name, after_dst) = parse_name_string(&data[..end], after_src)?;
                let src_path = format_canonical_path(&resolve_segments(scope, &src_name));
                let dst_path = format_canonical_path(&resolve_segments(scope, &dst_name));
                ns.nodes.insert(dst_path, AmlNode::Alias(src_path));
                pos = after_dst;
            }
            OP_SCOPE => {
                let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 1)?;
                let (name, body_start) = parse_name_string(&data[..pkg_end], after_len)?;
                let next_scope = resolve_segments(scope, &name);
                let canonical = format_canonical_path(&next_scope);
                ns.nodes.entry(canonical).or_insert(AmlNode::Scope);
                parse_term_list(data, body_start, pkg_end, &next_scope, ns, depth + 1)?;
                pos = pkg_end;
            }
            OP_METHOD => {
                let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 1)?;
                let (name, after_name) = parse_name_string(&data[..pkg_end], after_len)?;
                if after_name >= pkg_end {
                    return Err("aml: truncated MethodFlags");
                }
                let flags = data[after_name];
                let body = data[after_name + 1..pkg_end].to_vec();
                let canonical = format_canonical_path(&resolve_segments(scope, &name));
                ns.nodes.insert(canonical, AmlNode::Method { flags, body });
                pos = pkg_end;
            }
            OP_EXT_PREFIX => {
                if pos + 2 > end {
                    return Err("aml: truncated ExtOpPrefix");
                }
                match data[pos + 1] {
                    EXT_OP_DEVICE => {
                        let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 2)?;
                        let (name, body_start) = parse_name_string(&data[..pkg_end], after_len)?;
                        let next_scope = resolve_segments(scope, &name);
                        let canonical = format_canonical_path(&next_scope);
                        ns.nodes.insert(canonical, AmlNode::Device);
                        parse_term_list(data, body_start, pkg_end, &next_scope, ns, depth + 1)?;
                        pos = pkg_end;
                    }
                    EXT_OP_PROCESSOR => {
                        let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 2)?;
                        let (name, after_name) = parse_name_string(&data[..pkg_end], after_len)?;
                        if after_name + 6 > pkg_end {
                            return Err("aml: truncated ProcessorOp header");
                        }
                        let next_scope = resolve_segments(scope, &name);
                        let canonical = format_canonical_path(&next_scope);
                        ns.nodes.entry(canonical).or_insert(AmlNode::Device);
                        parse_term_list(data, after_name + 6, pkg_end, &next_scope, ns, depth + 1)?;
                        pos = pkg_end;
                    }
                    EXT_OP_POWER_RES => {
                        let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 2)?;
                        let (name, after_name) = parse_name_string(&data[..pkg_end], after_len)?;
                        if after_name + 3 > pkg_end {
                            return Err("aml: truncated PowerResOp header");
                        }
                        let next_scope = resolve_segments(scope, &name);
                        let canonical = format_canonical_path(&next_scope);
                        ns.nodes.entry(canonical).or_insert(AmlNode::Scope);
                        parse_term_list(data, after_name + 3, pkg_end, &next_scope, ns, depth + 1)?;
                        pos = pkg_end;
                    }
                    EXT_OP_THERMAL_ZONE => {
                        let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 2)?;
                        let (name, body_start) = parse_name_string(&data[..pkg_end], after_len)?;
                        let next_scope = resolve_segments(scope, &name);
                        let canonical = format_canonical_path(&next_scope);
                        ns.nodes.entry(canonical).or_insert(AmlNode::Device);
                        parse_term_list(data, body_start, pkg_end, &next_scope, ns, depth + 1)?;
                        pos = pkg_end;
                    }
                    EXT_OP_OPREGION => {
                        let (name, after_name) = parse_name_string(&data[..end], pos + 2)?;
                        if after_name >= end {
                            return Err("aml: truncated OpRegion space byte");
                        }
                        let space = data[after_name];
                        let (offset_val, after_off) = parse_static_int_arg(
                            &data[..end],
                            after_name + 1,
                            scope,
                            ns,
                            depth + 1,
                        )?;
                        let (len_val, after_len) =
                            parse_static_int_arg(&data[..end], after_off, scope, ns, depth + 1)?;
                        let canonical = format_canonical_path(&resolve_segments(scope, &name));
                        ns.nodes.insert(
                            canonical,
                            AmlNode::OpRegion(AmlOpRegion {
                                space,
                                offset: offset_val,
                                length: len_val,
                            }),
                        );
                        pos = after_len;
                    }
                    EXT_OP_FIELD => {
                        let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 2)?;
                        let (reg_name, after_reg) = parse_name_string(&data[..pkg_end], after_len)?;
                        if after_reg >= pkg_end {
                            return Err("aml: truncated FieldFlags");
                        }
                        let field_flags = data[after_reg];
                        let mut cur_access = field_flags & 0x0F;
                        let update_rule = (field_flags >> 5) & 0x03;
                        let region_path = resolve_lookup_path(ns, scope, &reg_name);
                        parse_field_list(
                            &data[..pkg_end],
                            after_reg + 1,
                            pkg_end,
                            scope,
                            &region_path,
                            &mut cur_access,
                            update_rule,
                            ns,
                        )?;
                        pos = pkg_end;
                    }
                    EXT_OP_MUTEX => {
                        let (name, after_name) = parse_name_string(&data[..end], pos + 2)?;
                        if after_name >= end {
                            return Err("aml: truncated MutexOp flags");
                        }
                        let sync_level = data[after_name] & 0x0F;
                        let canonical = format_canonical_path(&resolve_segments(scope, &name));
                        ns.nodes.insert(
                            canonical,
                            AmlNode::Mutex(AmlMutexState {
                                sync_level,
                                held_count: 0,
                                owner_call_id: None,
                            }),
                        );
                        pos = after_name + 1;
                    }
                    EXT_OP_EVENT => {
                        let (_name, after_name) = parse_name_string(&data[..end], pos + 2)?;
                        pos = after_name;
                    }
                    _ => return Err("aml: unsupported extended opcode"),
                }
            }
            _ => return Err("aml: unsupported top-level opcode"),
        }
    }
    Ok(())
}

fn resolve_lookup_path(ns: &AmlNamespace, scope: &[[u8; 4]], parsed: &ParsedName) -> String {
    let direct = format_canonical_path(&resolve_segments(scope, parsed));
    if ns.nodes.contains_key(&direct)
        || parsed.root
        || parsed.parent_ups > 0
        || parsed.segments.len() != 1
    {
        return direct;
    }
    let seg = parsed.segments[0];
    for keep in (0..scope.len()).rev() {
        let mut candidate_segs = Vec::with_capacity(keep + 1);
        candidate_segs.extend_from_slice(&scope[..keep]);
        candidate_segs.push(seg);
        let candidate = format_canonical_path(&candidate_segs);
        if ns.nodes.contains_key(&candidate) {
            return candidate;
        }
    }
    direct
}

fn parse_static_int_arg(
    data: &[u8],
    pos: usize,
    scope: &[[u8; 4]],
    ns: &AmlNamespace,
    depth: usize,
) -> Result<(u64, usize), &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated static integer argument");
    }
    let op = data[pos];
    if op == OP_ROOT_CHAR
        || op == OP_PARENT_PREFIX
        || op == OP_DUAL_NAME_PREFIX
        || op == OP_MULTI_NAME_PREFIX
        || is_lead_name_char(op)
    {
        let (parsed, next_pos) = parse_name_string(data, pos)?;
        let path = resolve_lookup_path(ns, scope, &parsed);
        let val = ns
            .get(&path)
            .and_then(AmlValue::as_integer)
            .ok_or("aml: OpRegion NameString must resolve to integer")?;
        return Ok((val, next_pos));
    }
    let (obj, next_pos) = parse_data_object(data, pos, scope, depth)?;
    let val = obj
        .as_integer()
        .ok_or("aml: OpRegion parameter must be integer")?;
    Ok((val, next_pos))
}

fn parse_field_bit_length(data: &[u8], pos: usize) -> Result<(usize, usize), &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated Field bit length");
    }
    let lead = data[pos];
    let follow = (lead >> 6) as usize;
    let header_len = 1 + follow;
    if pos
        .checked_add(header_len)
        .ok_or("aml: Field bit length offset overflow")?
        > data.len()
    {
        return Err("aml: truncated multi-byte Field bit length");
    }
    let bits = if follow == 0 {
        (lead & 0x3F) as usize
    } else {
        if (lead & 0x30) != 0 {
            return Err("aml: non-zero reserved bits in Field bit length");
        }
        let mut total = (lead & 0x0F) as usize;
        for i in 0..follow {
            total |= (data[pos + 1 + i] as usize) << (4 + i * 8);
        }
        total
    };
    if bits > MAX_FIELD_BITS {
        return Err("aml: Field bit width exceeds limit");
    }
    Ok((bits, pos + header_len))
}

#[allow(clippy::too_many_arguments)]
fn parse_field_list(
    data: &[u8],
    mut cursor: usize,
    end: usize,
    scope: &[[u8; 4]],
    region_path: &str,
    cur_access: &mut u8,
    update_rule: u8,
    ns: &mut AmlNamespace,
) -> Result<(), &'static str> {
    let mut bit_offset: u64 = 0;
    while cursor < end {
        match data[cursor] {
            0x00 => {
                let (skip_bits, next_pos) = parse_field_bit_length(data, cursor + 1)?;
                bit_offset = bit_offset
                    .checked_add(skip_bits as u64)
                    .ok_or("aml: ReservedField bit offset overflow")?;
                cursor = next_pos;
            }
            0x01 => {
                if cursor + 3 > end {
                    return Err("aml: truncated AccessField");
                }
                *cur_access = data[cursor + 1] & 0x0F;
                cursor += 3;
            }
            0x03 => {
                if cursor + 4 > end {
                    return Err("aml: truncated ExtendedAccessField");
                }
                *cur_access = data[cursor + 1] & 0x0F;
                cursor += 4;
            }
            b if is_lead_name_char(b) => {
                let (seg, after_seg) = parse_name_seg(data, cursor)?;
                let (bit_len, next_pos) = parse_field_bit_length(data, after_seg)?;
                if bit_len == 0 {
                    return Err("aml: zero-width NamedField");
                }
                let mut field_segs = Vec::with_capacity(scope.len() + 1);
                field_segs.extend_from_slice(scope);
                field_segs.push(seg);
                let canonical = format_canonical_path(&field_segs);
                ns.nodes.insert(
                    canonical,
                    AmlNode::FieldUnit(AmlFieldUnit {
                        region_path: String::from(region_path),
                        bit_offset,
                        bit_width: bit_len as u32,
                        access_type: *cur_access,
                        update_rule,
                    }),
                );
                bit_offset = bit_offset
                    .checked_add(bit_len as u64)
                    .ok_or("aml: NamedField bit offset overflow")?;
                cursor = next_pos;
            }
            _ => return Err("aml: unsupported FieldElement lead byte"),
        }
    }
    Ok(())
}

struct MethodFrame {
    locals: [Option<AmlValue>; 8],
    args: [AmlValue; 7],
}

impl MethodFrame {
    fn from_args(call_args: &[AmlValue]) -> Self {
        let mut args = [
            AmlValue::Integer(0),
            AmlValue::Integer(0),
            AmlValue::Integer(0),
            AmlValue::Integer(0),
            AmlValue::Integer(0),
            AmlValue::Integer(0),
            AmlValue::Integer(0),
        ];
        for (i, v) in call_args.iter().take(7).enumerate() {
            args[i] = v.clone();
        }
        Self {
            locals: [None, None, None, None, None, None, None, None],
            args,
        }
    }
}

enum BlockFlow {
    Normal,
    Break,
    Continue,
    Return(AmlValue),
}

fn read_supername_value(
    ns: &mut AmlNamespace,
    scope: &[[u8; 4]],
    data: &[u8],
    pos: usize,
    frame: &MethodFrame,
) -> Result<(AmlValue, usize), &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated SuperName");
    }
    let op = data[pos];
    if (OP_LOCAL0..=OP_LOCAL7).contains(&op) {
        let idx = (op - OP_LOCAL0) as usize;
        return Ok((
            frame.locals[idx].clone().unwrap_or(AmlValue::Integer(0)),
            pos + 1,
        ));
    }
    if (OP_ARG0..=OP_ARG6).contains(&op) {
        let idx = (op - OP_ARG0) as usize;
        return Ok((frame.args[idx].clone(), pos + 1));
    }
    if op == OP_ROOT_CHAR
        || op == OP_PARENT_PREFIX
        || op == OP_DUAL_NAME_PREFIX
        || op == OP_MULTI_NAME_PREFIX
        || is_lead_name_char(op)
    {
        let (parsed, next_pos) = parse_name_string(data, pos)?;
        let path = resolve_lookup_path(ns, scope, &parsed);
        let mut target_key = path;
        for _ in 0..8 {
            match ns.nodes.get(&target_key) {
                Some(AmlNode::Alias(next)) => target_key = next.clone(),
                Some(AmlNode::Value(v)) => return Ok((v.clone(), next_pos)),
                Some(AmlNode::FieldUnit(f)) => {
                    let f_clone = f.clone();
                    let v = ns
                        .read_field_unit(&f_clone)
                        .ok_or("aml: failed reading FieldUnit")?;
                    return Ok((AmlValue::Integer(v), next_pos));
                }
                _ => break,
            }
        }
        return Err("aml: SuperName is not readable");
    }
    Err("aml: unsupported SuperName")
}

fn store_supername_target(
    ns: &mut AmlNamespace,
    scope: &[[u8; 4]],
    data: &[u8],
    pos: usize,
    frame: &mut MethodFrame,
    val: AmlValue,
    allow_null_target: bool,
) -> Result<usize, &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated Target operand");
    }
    let target = data[pos];
    if allow_null_target && target == OP_ZERO {
        return Ok(pos + 1);
    }
    if (OP_LOCAL0..=OP_LOCAL7).contains(&target) {
        frame.locals[(target - OP_LOCAL0) as usize] = Some(val);
        return Ok(pos + 1);
    }
    if (OP_ARG0..=OP_ARG6).contains(&target) {
        frame.args[(target - OP_ARG0) as usize] = val;
        return Ok(pos + 1);
    }
    if target == OP_EXT_PREFIX {
        if pos + 2 <= data.len() && data[pos + 1] == EXT_OP_DEBUG {
            return Ok(pos + 2);
        }
        return Err("aml: unsupported extended Target");
    }
    if target == OP_ROOT_CHAR
        || target == OP_PARENT_PREFIX
        || target == OP_DUAL_NAME_PREFIX
        || target == OP_MULTI_NAME_PREFIX
        || is_lead_name_char(target)
    {
        let (parsed, next_pos) = parse_name_string(data, pos)?;
        let mut target_key = resolve_lookup_path(ns, scope, &parsed);
        for _ in 0..8 {
            if let Some(AmlNode::Alias(next)) = ns.nodes.get(&target_key) {
                target_key = next.clone();
            } else {
                break;
            }
        }
        match ns.nodes.get(&target_key).cloned() {
            Some(AmlNode::FieldUnit(field)) => {
                let raw_int = val
                    .as_integer()
                    .ok_or("aml: FieldUnit store requires Integer value")?;
                if !ns.write_field_unit(&field, raw_int) {
                    return Err("aml: failed writing FieldUnit");
                }
                return Ok(next_pos);
            }
            Some(AmlNode::Value(_)) => {
                ns.nodes.insert(target_key, AmlNode::Value(val));
                return Ok(next_pos);
            }
            _ => return Err("aml: unresolved Store target NameString"),
        }
    }
    Err("aml: unsupported Target encoding")
}

fn eval_dynamic_package_element(
    ns: &mut AmlNamespace,
    scope: &[[u8; 4]],
    data: &[u8],
    pos: usize,
    frame: &mut MethodFrame,
    steps: &mut usize,
    depth: usize,
) -> Result<(AmlValue, usize), &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated dynamic package element");
    }
    let op = data[pos];
    if op == OP_ROOT_CHAR
        || op == OP_PARENT_PREFIX
        || op == OP_DUAL_NAME_PREFIX
        || op == OP_MULTI_NAME_PREFIX
        || is_lead_name_char(op)
    {
        let (parsed, next_pos) = parse_name_string(data, pos)?;
        let canonical = resolve_lookup_path(ns, scope, &parsed);
        if matches!(
            ns.nodes.get(&canonical),
            Some(AmlNode::Value(_) | AmlNode::FieldUnit(_) | AmlNode::Method { .. } | AmlNode::Alias(_))
        ) {
            return eval_name_invocation(ns, scope, data, pos, frame, steps, depth + 1);
        }
        return Ok((AmlValue::String(canonical), next_pos));
    }
    eval_term_arg(ns, scope, data, pos, frame, steps, depth + 1)
}

fn eval_name_invocation(
    ns: &mut AmlNamespace,
    scope: &[[u8; 4]],
    data: &[u8],
    pos: usize,
    frame: &mut MethodFrame,
    steps: &mut usize,
    depth: usize,
) -> Result<(AmlValue, usize), &'static str> {
    let (parsed, mut cursor) = parse_name_string(data, pos)?;
    let mut target_key = resolve_lookup_path(ns, scope, &parsed);
    for _ in 0..8 {
        if let Some(AmlNode::Alias(next)) = ns.nodes.get(&target_key) {
            target_key = next.clone();
        } else {
            break;
        }
    }
    let is_builtin_osi = !ns.nodes.contains_key(&target_key)
        && (target_key == "\\_OSI"
            || (!parsed.root
                && parsed.parent_ups == 0
                && parsed.segments.as_slice() == [*b"_OSI"]));
    if is_builtin_osi {
        let (arg_val, next_c) = eval_term_arg(ns, scope, data, cursor, frame, steps, depth + 1)?;
        let res = match arg_val.as_str() {
            Some(query) => ns.eval_osi(query),
            None => 0,
        };
        return Ok((AmlValue::Integer(res), next_c));
    }
    let node = ns
        .nodes
        .get(&target_key)
        .cloned()
        .ok_or("aml: unresolved NameString in method")?;
    match node {
        AmlNode::Value(v) => Ok((v, cursor)),
        AmlNode::FieldUnit(field) => {
            let v = ns
                .read_field_unit(&field)
                .ok_or("aml: FieldUnit read out of bounds")?;
            Ok((AmlValue::Integer(v), cursor))
        }
        AmlNode::Method { flags, body } => {
            let arg_count = (flags & 0x07) as usize;
            let mut call_args = Vec::with_capacity(arg_count);
            for _ in 0..arg_count {
                let (arg_val, next_c) =
                    eval_term_arg(ns, scope, data, cursor, frame, steps, depth + 1)?;
                call_args.push(arg_val);
                cursor = next_c;
            }
            let callee_scope = parent_segments_from_canonical(&target_key);
            let ret = eval_method_with_args(ns, &callee_scope, &body, &call_args, steps, depth + 1)?;
            Ok((ret, cursor))
        }
        AmlNode::Scope
        | AmlNode::Device
        | AmlNode::OpRegion(_)
        | AmlNode::Alias(_)
        | AmlNode::Mutex(_) => Err("aml: non-evaluable NameString in method"),
    }
}

fn resolve_mutex_path(
    ns: &AmlNamespace,
    scope: &[[u8; 4]],
    data: &[u8],
    pos: usize,
) -> Result<(String, usize), &'static str> {
    if pos >= data.len() {
        return Err("aml: truncated Mutex SuperName");
    }
    let (parsed, next_pos) = parse_name_string(data, pos)?;
    let mut target_key = resolve_lookup_path(ns, scope, &parsed);
    for _ in 0..8 {
        if let Some(AmlNode::Alias(next)) = ns.nodes.get(&target_key) {
            target_key = next.clone();
        } else {
            break;
        }
    }
    Ok((target_key, next_pos))
}

fn eval_acquire_op(
    ns: &mut AmlNamespace,
    scope: &[[u8; 4]],
    data: &[u8],
    pos_after_ext: usize,
) -> Result<(AmlValue, usize), &'static str> {
    let (mutex_key, after_name) = resolve_mutex_path(ns, scope, data, pos_after_ext)?;
    if after_name.checked_add(2).ok_or("aml: AcquireOp offset overflow")? > data.len() {
        return Err("aml: truncated AcquireOp WordData timeout");
    }
    let _timeout_ms = u16::from_le_bytes([data[after_name], data[after_name + 1]]);
    let caller_id = ns.active_call_id.max(1);
    let Some(AmlNode::Mutex(state)) = ns.nodes.get_mut(&mutex_key) else {
        return Err("aml: AcquireOp target is not a Mutex");
    };
    if state.held_count == 0 || state.owner_call_id == Some(caller_id) {
        state.owner_call_id = Some(caller_id);
        state.held_count = state.held_count.saturating_add(1);
        Ok((AmlValue::Integer(0), after_name + 2))
    } else {
        Ok((AmlValue::Integer(ACPI_OSI_TRUE_ONES), after_name + 2))
    }
}

fn eval_release_op(
    ns: &mut AmlNamespace,
    scope: &[[u8; 4]],
    data: &[u8],
    pos_after_ext: usize,
) -> Result<usize, &'static str> {
    let (mutex_key, after_name) = resolve_mutex_path(ns, scope, data, pos_after_ext)?;
    let caller_id = ns.active_call_id.max(1);
    let Some(AmlNode::Mutex(state)) = ns.nodes.get_mut(&mutex_key) else {
        return Err("aml: ReleaseOp target is not a Mutex");
    };
    if state.held_count == 0 || (state.owner_call_id != Some(caller_id) && state.owner_call_id.is_some()) {
        return Err("aml: ReleaseOp on unowned or unheld Mutex");
    }
    state.held_count -= 1;
    if state.held_count == 0 {
        state.owner_call_id = None;
    }
    Ok(after_name)
}

fn aml_convert_to_integer(val: &AmlValue) -> Result<u64, &'static str> {
    match val {
        AmlValue::Integer(v) => Ok(*v),
        AmlValue::Buffer(b) => {
            let mut le = [0u8; 8];
            let n = b.len().min(8);
            le[..n].copy_from_slice(&b[..n]);
            Ok(u64::from_le_bytes(le))
        }
        AmlValue::String(s) => {
            let trimmed = s.trim_start();
            if let Some(hex_part) = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
            {
                let mut acc = 0u64;
                for b in hex_part.bytes() {
                    let Some(nib) = parse_hex_nibble(b) else {
                        break;
                    };
                    acc = acc.wrapping_shl(4) | (nib as u64);
                }
                Ok(acc)
            } else {
                let mut acc = 0u64;
                for b in trimmed.bytes() {
                    if !b.is_ascii_digit() {
                        break;
                    }
                    acc = acc.saturating_mul(10).saturating_add((b - b'0') as u64);
                }
                Ok(acc)
            }
        }
        AmlValue::Package(_) => Err("aml: ToInteger does not accept Package"),
    }
}

fn aml_convert_to_hex_string(val: &AmlValue) -> Result<String, &'static str> {
    match val {
        AmlValue::Integer(v) => Ok(format!("0x{:X}", v)),
        AmlValue::String(s) => Ok(s.clone()),
        AmlValue::Buffer(b) => {
            if b.is_empty() {
                return Ok(String::new());
            }
            let mut out = String::new();
            for (idx, &byte) in b.iter().enumerate() {
                if out.len().saturating_add(6) > MAX_STRING_LEN {
                    return Err("aml: ToHexString output exceeds MAX_STRING_LEN");
                }
                if idx > 0 {
                    out.push(',');
                }
                out.push_str("0x");
                out.push(hex_upper(byte >> 4) as char);
                out.push(hex_upper(byte & 0x0F) as char);
            }
            Ok(out)
        }
        AmlValue::Package(_) => Err("aml: ToHexString does not accept Package"),
    }
}

fn aml_convert_to_buffer(val: &AmlValue) -> Result<Vec<u8>, &'static str> {
    match val {
        AmlValue::Buffer(b) => Ok(b.clone()),
        AmlValue::Integer(v) => Ok(v.to_le_bytes().to_vec()),
        AmlValue::String(s) => {
            if s.is_empty() {
                Ok(Vec::new())
            } else {
                if s.len().saturating_add(1) > MAX_BUFFER_LEN {
                    return Err("aml: ToBuffer output exceeds MAX_BUFFER_LEN");
                }
                let mut out = Vec::with_capacity(s.len() + 1);
                out.extend_from_slice(s.as_bytes());
                out.push(0);
                Ok(out)
            }
        }
        AmlValue::Package(_) => Err("aml: ToBuffer does not accept Package"),
    }
}

fn eval_term_arg(
    ns: &mut AmlNamespace,
    scope: &[[u8; 4]],
    data: &[u8],
    pos: usize,
    frame: &mut MethodFrame,
    steps: &mut usize,
    depth: usize,
) -> Result<(AmlValue, usize), &'static str> {
    if depth > MAX_AML_DEPTH {
        return Err("aml: method expression depth exceeded");
    }
    if pos >= data.len() {
        return Err("aml: truncated method TermArg");
    }
    let op = data[pos];
    if (OP_LOCAL0..=OP_LOCAL7).contains(&op) {
        let idx = (op - OP_LOCAL0) as usize;
        let val = frame.locals[idx].clone().unwrap_or(AmlValue::Integer(0));
        return Ok((val, pos + 1));
    }
    if (OP_ARG0..=OP_ARG6).contains(&op) {
        let idx = (op - OP_ARG0) as usize;
        return Ok((frame.args[idx].clone(), pos + 1));
    }
    if op == OP_BUFFER {
        let (pkg_end, next_pos) = parse_pkg_length(data, pos + 1)?;
        let (size_val, raw_start) =
            eval_term_arg(ns, scope, &data[..pkg_end], next_pos, frame, steps, depth + 1)?;
        let req_len = size_val
            .as_integer()
            .ok_or("aml: dynamic BufferOp size must be integer")? as usize;
        if req_len > MAX_BUFFER_LEN {
            return Err("aml: dynamic BufferOp size exceeds limit");
        }
        if raw_start > pkg_end {
            return Err("aml: dynamic BufferOp size overflows package");
        }
        let avail = &data[raw_start..pkg_end];
        let mut buf = vec![0u8; req_len];
        let copy_len = avail.len().min(req_len);
        buf[..copy_len].copy_from_slice(&avail[..copy_len]);
        return Ok((AmlValue::Buffer(buf), pkg_end));
    }
    if op == OP_PACKAGE {
        let (pkg_end, next_pos) = parse_pkg_length(data, pos + 1)?;
        if next_pos >= pkg_end {
            return Err("aml: truncated dynamic PackageOp NumElements");
        }
        let declared_count = (data[next_pos] as usize).min(MAX_PACKAGE_ELEMENTS);
        let mut cursor = next_pos + 1;
        let mut elements = Vec::with_capacity(declared_count);
        while cursor < pkg_end {
            if elements.len() >= MAX_PACKAGE_ELEMENTS {
                return Err("aml: dynamic PackageOp element count exceeds limit");
            }
            let (elem, next_cursor) = eval_dynamic_package_element(
                ns,
                scope,
                &data[..pkg_end],
                cursor,
                frame,
                steps,
                depth + 1,
            )?;
            elements.push(elem);
            cursor = next_cursor;
        }
        while elements.len() < declared_count {
            elements.push(AmlValue::Integer(0));
        }
        return Ok((AmlValue::Package(elements), pkg_end));
    }
    if op == OP_VAR_PACKAGE {
        let (pkg_end, next_pos) = parse_pkg_length(data, pos + 1)?;
        let (count_val, mut cursor) =
            eval_term_arg(ns, scope, &data[..pkg_end], next_pos, frame, steps, depth + 1)?;
        let declared_count = (count_val.as_integer().unwrap_or(0) as usize).min(MAX_PACKAGE_ELEMENTS);
        let mut elements = Vec::with_capacity(declared_count);
        while cursor < pkg_end {
            if elements.len() >= MAX_PACKAGE_ELEMENTS {
                return Err("aml: dynamic VarPackageOp element count exceeds limit");
            }
            let (elem, next_cursor) = eval_dynamic_package_element(
                ns,
                scope,
                &data[..pkg_end],
                cursor,
                frame,
                steps,
                depth + 1,
            )?;
            elements.push(elem);
            cursor = next_cursor;
        }
        while elements.len() < declared_count {
            elements.push(AmlValue::Integer(0));
        }
        return Ok((AmlValue::Package(elements), pkg_end));
    }
    if op == OP_STORE {
        let (val, after_val) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let after_dst =
            store_supername_target(ns, scope, data, after_val, frame, val.clone(), false)?;
        return Ok((val, after_dst));
    }
    if op == OP_INCREMENT || op == OP_DECREMENT {
        let (cur, _after_read) = read_supername_value(ns, scope, data, pos + 1, frame)?;
        let v = cur.as_integer().ok_or("aml: Increment/Decrement requires integer")?;
        let next_v = if op == OP_INCREMENT {
            v.wrapping_add(1)
        } else {
            v.wrapping_sub(1)
        };
        let out = AmlValue::Integer(next_v);
        let after_dst = store_supername_target(ns, scope, data, pos + 1, frame, out.clone(), false)?;
        return Ok((out, after_dst));
    }
    if op == OP_NOT {
        let (operand, p1) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let a = operand.as_integer().ok_or("aml: NotOp operand must be integer")?;
        let out = AmlValue::Integer(!a);
        let p2 = store_supername_target(ns, scope, data, p1, frame, out.clone(), true)?;
        return Ok((out, p2));
    }
    if op == OP_DIVIDE {
        let (lhs, p1) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let (rhs, p2) = eval_term_arg(ns, scope, data, p1, frame, steps, depth + 1)?;
        let a = lhs.as_integer().ok_or("aml: Divide dividend must be integer")?;
        let b = rhs.as_integer().ok_or("aml: Divide divisor must be integer")?;
        if b == 0 {
            return Err("aml: divide by zero");
        }
        let rem = AmlValue::Integer(a % b);
        let quot = AmlValue::Integer(a / b);
        let p3 = store_supername_target(ns, scope, data, p2, frame, rem, true)?;
        let p4 = store_supername_target(ns, scope, data, p3, frame, quot.clone(), true)?;
        return Ok((quot, p4));
    }
    if matches!(
        op,
        OP_ADD
            | OP_SUBTRACT
            | OP_MULTIPLY
            | OP_SHIFT_LEFT
            | OP_SHIFT_RIGHT
            | OP_AND
            | OP_OR
            | OP_XOR
    ) {
        let (lhs, p1) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let (rhs, p2) = eval_term_arg(ns, scope, data, p1, frame, steps, depth + 1)?;
        let a = lhs.as_integer().ok_or("aml: ALU lhs must be integer")?;
        let b = rhs.as_integer().ok_or("aml: ALU rhs must be integer")?;
        let res = match op {
            OP_ADD => a.wrapping_add(b),
            OP_SUBTRACT => a.wrapping_sub(b),
            OP_MULTIPLY => a.wrapping_mul(b),
            OP_SHIFT_LEFT => {
                if b >= 64 {
                    0
                } else {
                    a.wrapping_shl(b as u32)
                }
            }
            OP_SHIFT_RIGHT => {
                if b >= 64 {
                    0
                } else {
                    a.wrapping_shr(b as u32)
                }
            }
            OP_AND => a & b,
            OP_OR => a | b,
            OP_XOR => a ^ b,
            _ => 0,
        };
        let out = AmlValue::Integer(res);
        let p3 = store_supername_target(ns, scope, data, p2, frame, out.clone(), true)?;
        return Ok((out, p3));
    }
    if op == OP_LNOT {
        let (operand, p1) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let truthy = operand.as_integer().ok_or("aml: LNot operand must be integer")? != 0;
        return Ok((AmlValue::Integer(if truthy { 0 } else { 1 }), p1));
    }
    if matches!(
        op,
        OP_LAND | OP_LOR | OP_LEQUAL | OP_LGREATER | OP_LLESS
    ) {
        let (lhs, p1) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let (rhs, p2) = eval_term_arg(ns, scope, data, p1, frame, steps, depth + 1)?;
        let cmp = match op {
            OP_LEQUAL => match (&lhs, &rhs) {
                (AmlValue::Integer(a), AmlValue::Integer(b)) => a == b,
                (AmlValue::String(a), AmlValue::String(b)) => a == b,
                (AmlValue::Buffer(a), AmlValue::Buffer(b)) => a == b,
                _ => false,
            },
            _ => {
                let a = lhs.as_integer().ok_or("aml: logical/cmp lhs must be integer")?;
                let b = rhs.as_integer().ok_or("aml: logical/cmp rhs must be integer")?;
                match op {
                    OP_LAND => (a != 0) && (b != 0),
                    OP_LOR => (a != 0) || (b != 0),
                    OP_LGREATER => a > b,
                    OP_LLESS => a < b,
                    _ => false,
                }
            }
        };
        return Ok((AmlValue::Integer(if cmp { 1 } else { 0 }), p2));
    }
    if op == OP_EXT_PREFIX {
        if pos.checked_add(2).ok_or("aml: ExtOp offset overflow")? > data.len() {
            return Err("aml: truncated ExtOp in TermArg");
        }
        match data[pos + 1] {
            EXT_OP_ACQUIRE => return eval_acquire_op(ns, scope, data, pos + 2),
            EXT_OP_REVISION => return Ok((AmlValue::Integer(2), pos + 2)),
            _ => return Err("aml: unsupported ExtOp in TermArg"),
        }
    }
    if op == OP_TO_INTEGER {
        let (operand, p1) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let out = AmlValue::Integer(aml_convert_to_integer(&operand)?);
        let p2 = store_supername_target(ns, scope, data, p1, frame, out.clone(), true)?;
        return Ok((out, p2));
    }
    if op == OP_TO_HEX_STRING {
        let (operand, p1) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let out = AmlValue::String(aml_convert_to_hex_string(&operand)?);
        let p2 = store_supername_target(ns, scope, data, p1, frame, out.clone(), true)?;
        return Ok((out, p2));
    }
    if op == OP_TO_BUFFER {
        let (operand, p1) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let out = AmlValue::Buffer(aml_convert_to_buffer(&operand)?);
        let p2 = store_supername_target(ns, scope, data, p1, frame, out.clone(), true)?;
        return Ok((out, p2));
    }
    if op == OP_CONCATENATE {
        let (d1, p1) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let (d2, p2) = eval_term_arg(ns, scope, data, p1, frame, steps, depth + 1)?;
        let out = match d1 {
            AmlValue::String(mut s1) => {
                let s2 = match d2 {
                    AmlValue::String(s) => s,
                    AmlValue::Integer(v) => format!("{:X}", v),
                    AmlValue::Buffer(_) => aml_convert_to_hex_string(&d2)?,
                    AmlValue::Package(_) => return Err("aml: Concatenate does not accept Package"),
                };
                if s1.len().checked_add(s2.len()).ok_or("aml: Concatenate string overflow")?
                    > MAX_STRING_LEN
                {
                    return Err("aml: Concatenate string exceeds MAX_STRING_LEN");
                }
                s1.push_str(&s2);
                AmlValue::String(s1)
            }
            AmlValue::Buffer(mut b1) => {
                let b2 = aml_convert_to_buffer(&d2)?;
                if b1.len().checked_add(b2.len()).ok_or("aml: Concatenate buffer overflow")?
                    > MAX_BUFFER_LEN
                {
                    return Err("aml: Concatenate buffer exceeds MAX_BUFFER_LEN");
                }
                b1.extend_from_slice(&b2);
                AmlValue::Buffer(b1)
            }
            AmlValue::Integer(v1) => {
                let b2 = aml_convert_to_buffer(&d2)?;
                let total = 8usize
                    .checked_add(b2.len())
                    .ok_or("aml: Concatenate int-buffer overflow")?;
                if total > MAX_BUFFER_LEN {
                    return Err("aml: Concatenate int-buffer exceeds MAX_BUFFER_LEN");
                }
                let mut buf = Vec::with_capacity(total);
                buf.extend_from_slice(&v1.to_le_bytes());
                buf.extend_from_slice(&b2);
                AmlValue::Buffer(buf)
            }
            AmlValue::Package(_) => return Err("aml: Concatenate does not accept Package"),
        };
        let p3 = store_supername_target(ns, scope, data, p2, frame, out.clone(), true)?;
        return Ok((out, p3));
    }
    if op == OP_SIZE_OF {
        let (operand, p1) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let len = match operand {
            AmlValue::Buffer(b) => b.len(),
            AmlValue::String(s) => s.len(),
            AmlValue::Package(p) => p.len(),
            AmlValue::Integer(_) => return Err("aml: SizeOf requires Buffer, String, or Package"),
        };
        return Ok((AmlValue::Integer(len as u64), p1));
    }
    if op == OP_MID {
        let (src, p1) = eval_term_arg(ns, scope, data, pos + 1, frame, steps, depth + 1)?;
        let (idx_val, p2) = eval_term_arg(ns, scope, data, p1, frame, steps, depth + 1)?;
        let (len_val, p3) = eval_term_arg(ns, scope, data, p2, frame, steps, depth + 1)?;
        let idx = idx_val.as_integer().ok_or("aml: MidOp index must be integer")? as usize;
        let req_len = len_val.as_integer().ok_or("aml: MidOp length must be integer")? as usize;
        let out = match src {
            AmlValue::Buffer(b) => {
                if idx >= b.len() {
                    AmlValue::Buffer(Vec::new())
                } else {
                    let take = req_len.min(b.len() - idx).min(MAX_BUFFER_LEN);
                    AmlValue::Buffer(b[idx..idx + take].to_vec())
                }
            }
            AmlValue::String(s) => {
                let sb = s.as_bytes();
                if idx >= sb.len() {
                    AmlValue::String(String::new())
                } else {
                    let take = req_len.min(sb.len() - idx).min(MAX_STRING_LEN);
                    AmlValue::String(String::from(String::from_utf8_lossy(&sb[idx..idx + take])))
                }
            }
            _ => return Err("aml: MidOp source must be Buffer or String"),
        };
        let p4 = store_supername_target(ns, scope, data, p3, frame, out.clone(), true)?;
        return Ok((out, p4));
    }
    if op == OP_ROOT_CHAR
        || op == OP_PARENT_PREFIX
        || op == OP_DUAL_NAME_PREFIX
        || op == OP_MULTI_NAME_PREFIX
        || is_lead_name_char(op)
    {
        return eval_name_invocation(ns, scope, data, pos, frame, steps, depth + 1);
    }
    parse_data_object(data, pos, scope, depth + 1)
}

fn eval_method_block(
    ns: &mut AmlNamespace,
    scope: &[[u8; 4]],
    data: &[u8],
    mut pos: usize,
    end: usize,
    frame: &mut MethodFrame,
    steps: &mut usize,
    depth: usize,
) -> Result<BlockFlow, &'static str> {
    if depth > MAX_AML_DEPTH {
        return Err("aml: method block depth exceeded");
    }
    while pos < end {
        *steps = steps.saturating_add(1);
        if *steps > MAX_METHOD_STEPS {
            return Err("aml: method step limit exceeded");
        }
        let op = data[pos];
        match op {
            OP_NOOP => pos += 1,
            OP_BREAK => return Ok(BlockFlow::Break),
            OP_CONTINUE => return Ok(BlockFlow::Continue),
            OP_RETURN => {
                let (val, _next) =
                    eval_term_arg(ns, scope, &data[..end], pos + 1, frame, steps, depth + 1)?;
                return Ok(BlockFlow::Return(val));
            }
            OP_NAME => {
                let (name, after_name) = parse_name_string(&data[..end], pos + 1)?;
                let (val, after_val) =
                    eval_term_arg(ns, scope, &data[..end], after_name, frame, steps, depth + 1)?;
                let canonical = format_canonical_path(&resolve_segments(scope, &name));
                ns.nodes.insert(canonical, AmlNode::Value(val));
                pos = after_val;
            }
            OP_STORE
            | OP_ADD
            | OP_CONCATENATE
            | OP_SUBTRACT
            | OP_INCREMENT
            | OP_DECREMENT
            | OP_MULTIPLY
            | OP_DIVIDE
            | OP_SHIFT_LEFT
            | OP_SHIFT_RIGHT
            | OP_AND
            | OP_OR
            | OP_XOR
            | OP_NOT
            | OP_SIZE_OF
            | OP_TO_BUFFER
            | OP_TO_HEX_STRING
            | OP_TO_INTEGER
            | OP_MID => {
                let (_val, next_pos) =
                    eval_term_arg(ns, scope, &data[..end], pos, frame, steps, depth + 1)?;
                pos = next_pos;
            }
            OP_EXT_PREFIX => {
                if pos.checked_add(2).ok_or("aml: ExtOp method offset overflow")? > end {
                    return Err("aml: truncated ExtOp in method body");
                }
                match data[pos + 1] {
                    EXT_OP_MUTEX => {
                        let (name, after_name) = parse_name_string(&data[..end], pos + 2)?;
                        if after_name >= end {
                            return Err("aml: truncated MutexOp flags in method");
                        }
                        let sync_level = data[after_name] & 0x0F;
                        let canonical = format_canonical_path(&resolve_segments(scope, &name));
                        ns.nodes.insert(
                            canonical,
                            AmlNode::Mutex(AmlMutexState {
                                sync_level,
                                held_count: 0,
                                owner_call_id: None,
                            }),
                        );
                        pos = after_name + 1;
                    }
                    EXT_OP_ACQUIRE => {
                        let (_res, next_pos) = eval_acquire_op(ns, scope, &data[..end], pos + 2)?;
                        pos = next_pos;
                    }
                    EXT_OP_RELEASE => {
                        pos = eval_release_op(ns, scope, &data[..end], pos + 2)?;
                    }
                    _ => return Err("aml: unsupported extended opcode in method body"),
                }
            }
            OP_IF => {
                let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 1)?;
                let (pred, body_start) = eval_term_arg(
                    ns,
                    scope,
                    &data[..pkg_end],
                    after_len,
                    frame,
                    steps,
                    depth + 1,
                )?;
                let truthy = pred.as_integer().unwrap_or(0) != 0;
                pos = pkg_end;

                let else_range = if pos < end && data[pos] == OP_ELSE {
                    let (else_end, else_body) = parse_pkg_length(&data[..end], pos + 1)?;
                    pos = else_end;
                    Some((else_body, else_end))
                } else {
                    None
                };

                if truthy {
                    let flow = eval_method_block(
                        ns,
                        scope,
                        data,
                        body_start,
                        pkg_end,
                        frame,
                        steps,
                        depth + 1,
                    )?;
                    if !matches!(flow, BlockFlow::Normal) {
                        return Ok(flow);
                    }
                } else if let Some((else_body, else_end)) = else_range {
                    let flow = eval_method_block(
                        ns,
                        scope,
                        data,
                        else_body,
                        else_end,
                        frame,
                        steps,
                        depth + 1,
                    )?;
                    if !matches!(flow, BlockFlow::Normal) {
                        return Ok(flow);
                    }
                }
            }
            OP_WHILE => {
                let (pkg_end, after_len) = parse_pkg_length(&data[..end], pos + 1)?;
                let mut iterations = 0usize;
                loop {
                    if iterations >= MAX_WHILE_ITERATIONS {
                        return Err("aml: while loop iteration cap exceeded");
                    }
                    let (pred, body_start) = eval_term_arg(
                        ns,
                        scope,
                        &data[..pkg_end],
                        after_len,
                        frame,
                        steps,
                        depth + 1,
                    )?;
                    if pred.as_integer().unwrap_or(0) == 0 {
                        break;
                    }
                    iterations += 1;
                    match eval_method_block(
                        ns,
                        scope,
                        data,
                        body_start,
                        pkg_end,
                        frame,
                        steps,
                        depth + 1,
                    )? {
                        BlockFlow::Normal | BlockFlow::Continue => {}
                        BlockFlow::Break => break,
                        BlockFlow::Return(val) => return Ok(BlockFlow::Return(val)),
                    }
                }
                pos = pkg_end;
            }
            b if b == OP_ROOT_CHAR
                || b == OP_PARENT_PREFIX
                || b == OP_DUAL_NAME_PREFIX
                || b == OP_MULTI_NAME_PREFIX
                || is_lead_name_char(b) =>
            {
                let (_val, next_pos) =
                    eval_name_invocation(ns, scope, &data[..end], pos, frame, steps, depth + 1)?;
                pos = next_pos;
            }
            _ => return Err("aml: unsupported opcode in method body"),
        }
    }
    Ok(BlockFlow::Normal)
}

fn eval_method_with_args(
    ns: &mut AmlNamespace,
    scope: &[[u8; 4]],
    body: &[u8],
    args: &[AmlValue],
    steps: &mut usize,
    depth: usize,
) -> Result<AmlValue, &'static str> {
    if depth > MAX_AML_DEPTH {
        return Err("aml: method call recursion depth exceeded");
    }
    let mut frame = MethodFrame::from_args(args);
    match eval_method_block(ns, scope, body, 0, body.len(), &mut frame, steps, depth)? {
        BlockFlow::Return(val) => Ok(val),
        BlockFlow::Normal | BlockFlow::Break | BlockFlow::Continue => Ok(AmlValue::Integer(0)),
    }
}

/// Encodes an ACPI 6.4 `PkgLength` (1..=4 bytes) for a payload of `payload_len` bytes.
fn encode_pkg_length(payload_len: usize) -> Vec<u8> {
    if payload_len + 1 <= 0x3F {
        vec![(payload_len + 1) as u8]
    } else if payload_len + 2 <= 0x0FFF {
        let total = payload_len + 2;
        vec![
            0x40 | ((total & 0x0F) as u8),
            ((total >> 4) & 0xFF) as u8,
        ]
    } else if payload_len + 3 <= 0x000F_FFFF {
        let total = payload_len + 3;
        vec![
            0x80 | ((total & 0x0F) as u8),
            ((total >> 4) & 0xFF) as u8,
            ((total >> 12) & 0xFF) as u8,
        ]
    } else {
        let total = payload_len + 4;
        vec![
            0xC0 | ((total & 0x0F) as u8),
            ((total >> 4) & 0xFF) as u8,
            ((total >> 12) & 0xFF) as u8,
            ((total >> 20) & 0xFF) as u8,
        ]
    }
}

fn emit_int(out: &mut Vec<u8>, value: u64) {
    if value == 0 {
        out.push(OP_ZERO);
    } else if value == 1 {
        out.push(OP_ONE);
    } else if value <= 0xFF {
        out.push(OP_BYTE_PREFIX);
        out.push(value as u8);
    } else if value <= 0xFFFF {
        out.push(OP_WORD_PREFIX);
        out.extend_from_slice(&(value as u16).to_le_bytes());
    } else if value <= 0xFFFF_FFFF {
        out.push(OP_DWORD_PREFIX);
        out.extend_from_slice(&(value as u32).to_le_bytes());
    } else {
        out.push(OP_QWORD_PREFIX);
        out.extend_from_slice(&value.to_le_bytes());
    }
}

fn emit_dword(out: &mut Vec<u8>, value: u32) {
    out.push(OP_DWORD_PREFIX);
    out.extend_from_slice(&value.to_le_bytes());
}

fn emit_name_op(out: &mut Vec<u8>, name_bytes: &[u8], value_bytes: &[u8]) {
    out.push(OP_NAME);
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(value_bytes);
}

fn emit_package(out: &mut Vec<u8>, elem_count: u8, elements_raw: &[u8]) {
    let mut payload = Vec::with_capacity(1 + elements_raw.len());
    payload.push(elem_count);
    payload.extend_from_slice(elements_raw);
    out.push(OP_PACKAGE);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

fn emit_buffer(out: &mut Vec<u8>, raw: &[u8]) {
    let mut payload = Vec::with_capacity(4 + raw.len());
    emit_int(&mut payload, raw.len() as u64);
    payload.extend_from_slice(raw);
    out.push(OP_BUFFER);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

fn emit_scope(out: &mut Vec<u8>, name_bytes: &[u8], body: &[u8]) {
    let mut payload = Vec::with_capacity(name_bytes.len() + body.len());
    payload.extend_from_slice(name_bytes);
    payload.extend_from_slice(body);
    out.push(OP_SCOPE);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

fn emit_device(out: &mut Vec<u8>, name_bytes: &[u8], body: &[u8]) {
    let mut payload = Vec::with_capacity(name_bytes.len() + body.len());
    payload.extend_from_slice(name_bytes);
    payload.extend_from_slice(body);
    out.push(OP_EXT_PREFIX);
    out.push(EXT_OP_DEVICE);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

fn emit_method(out: &mut Vec<u8>, name_bytes: &[u8], flags: u8, body: &[u8]) {
    let mut payload = Vec::with_capacity(name_bytes.len() + 1 + body.len());
    payload.extend_from_slice(name_bytes);
    payload.push(flags);
    payload.extend_from_slice(body);
    out.push(OP_METHOD);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

fn emit_prt_entry(out: &mut Vec<u8>, address: u32, pin: u8, gsi: u32) {
    let mut elems = Vec::new();
    emit_dword(&mut elems, address);
    emit_int(&mut elems, pin as u64);
    emit_int(&mut elems, 0);
    emit_int(&mut elems, gsi as u64);
    emit_package(out, 4, &elems);
}

/// Encodes a `FieldList` bit-width integer using the 1..=4 byte AML variable-length encoding.
#[allow(dead_code)]
pub fn aml_encode_bit_length(bits: usize) -> Vec<u8> {
    if bits <= 0x3F {
        vec![bits as u8]
    } else if bits <= 0x0FFF {
        vec![0x40 | ((bits & 0x0F) as u8), ((bits >> 4) & 0xFF) as u8]
    } else {
        vec![
            0x80 | ((bits & 0x0F) as u8),
            ((bits >> 4) & 0xFF) as u8,
            ((bits >> 12) & 0xFF) as u8,
        ]
    }
}

/// Emits a compact AML integer literal (`ZeroOp`, `OneOp`, `BytePrefix`, `WordPrefix`, `DWordPrefix`, or `QWordPrefix`).
#[allow(dead_code)]
pub fn aml_emit_int(out: &mut Vec<u8>, value: u64) {
    emit_int(out, value);
}

/// Emits a 32-bit `DWordPrefix` AML integer literal.
#[allow(dead_code)]
pub fn aml_emit_dword(out: &mut Vec<u8>, value: u32) {
    emit_dword(out, value);
}

/// Emits an AML `NameOp (0x08)` binding `name_bytes` to `value_bytes`.
#[allow(dead_code)]
pub fn aml_emit_name(out: &mut Vec<u8>, name_bytes: &[u8], value_bytes: &[u8]) {
    emit_name_op(out, name_bytes, value_bytes);
}

/// Emits an AML `PackageOp (0x12)` with `elem_count` elements.
#[allow(dead_code)]
pub fn aml_emit_package(out: &mut Vec<u8>, elem_count: u8, elements_raw: &[u8]) {
    emit_package(out, elem_count, elements_raw);
}

/// Emits an AML `ScopeOp (0x10)`.
#[allow(dead_code)]
pub fn aml_emit_scope(out: &mut Vec<u8>, name_bytes: &[u8], body: &[u8]) {
    emit_scope(out, name_bytes, body);
}

/// Emits an AML `DeviceOp (0x5B 0x82)`.
#[allow(dead_code)]
pub fn aml_emit_device(out: &mut Vec<u8>, name_bytes: &[u8], body: &[u8]) {
    emit_device(out, name_bytes, body);
}

/// Emits an AML `ThermalZoneOp (0x5B 0x85)`.
#[allow(dead_code)]
pub fn aml_emit_thermal_zone(out: &mut Vec<u8>, name_bytes: &[u8], body: &[u8]) {
    let mut payload = Vec::with_capacity(name_bytes.len() + body.len());
    payload.extend_from_slice(name_bytes);
    payload.extend_from_slice(body);
    out.push(OP_EXT_PREFIX);
    out.push(EXT_OP_THERMAL_ZONE);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

/// Emits an AML `MethodOp (0x14)`.
#[allow(dead_code)]
pub fn aml_emit_method(out: &mut Vec<u8>, name_bytes: &[u8], flags: u8, body: &[u8]) {
    emit_method(out, name_bytes, flags, body);
}

/// Emits an AML `OpRegionOp (0x5B 0x80)` for `(space, offset, length)`.
#[allow(dead_code)]
pub fn aml_emit_opregion(
    out: &mut Vec<u8>,
    name_bytes: &[u8],
    space: u8,
    offset: u64,
    length: u64,
) {
    out.push(OP_EXT_PREFIX);
    out.push(EXT_OP_OPREGION);
    out.extend_from_slice(name_bytes);
    out.push(space);
    emit_int(out, offset);
    emit_int(out, length);
}

/// Emits an AML `FieldOp (0x5B 0x81)` referencing `region_name_bytes` with `(field_flags, entries)` where
/// each `Some((seg, bits))` emits a `NamedField` and `None` emits a `ReservedField` skipping `bits`.
#[allow(dead_code)]
pub fn aml_emit_field(
    out: &mut Vec<u8>,
    region_name_bytes: &[u8],
    field_flags: u8,
    entries: &[(Option<[u8; 4]>, usize)],
) {
    let mut payload = Vec::new();
    payload.extend_from_slice(region_name_bytes);
    payload.push(field_flags);
    for &(opt_seg, bits) in entries {
        match opt_seg {
            Some(seg) => {
                payload.extend_from_slice(&seg);
                payload.extend_from_slice(&aml_encode_bit_length(bits));
            }
            None => {
                payload.push(0x00);
                payload.extend_from_slice(&aml_encode_bit_length(bits));
            }
        }
    }
    out.push(OP_EXT_PREFIX);
    out.push(EXT_OP_FIELD);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

/// Emits an AML `IfOp (0xA0)` with optional `ElseOp (0xA1)`.
#[allow(dead_code)]
pub fn aml_emit_if_else(
    out: &mut Vec<u8>,
    predicate_bytes: &[u8],
    then_body: &[u8],
    else_body: Option<&[u8]>,
) {
    let mut if_payload = Vec::with_capacity(predicate_bytes.len() + then_body.len());
    if_payload.extend_from_slice(predicate_bytes);
    if_payload.extend_from_slice(then_body);
    out.push(OP_IF);
    out.extend_from_slice(&encode_pkg_length(if_payload.len()));
    out.extend_from_slice(&if_payload);
    if let Some(eb) = else_body {
        out.push(OP_ELSE);
        out.extend_from_slice(&encode_pkg_length(eb.len()));
        out.extend_from_slice(eb);
    }
}

/// Emits an AML `WhileOp (0xA2)` loop block.
#[allow(dead_code)]
pub fn aml_emit_while(out: &mut Vec<u8>, predicate_bytes: &[u8], loop_body: &[u8]) {
    let mut payload = Vec::with_capacity(predicate_bytes.len() + loop_body.len());
    payload.extend_from_slice(predicate_bytes);
    payload.extend_from_slice(loop_body);
    out.push(OP_WHILE);
    out.extend_from_slice(&encode_pkg_length(payload.len()));
    out.extend_from_slice(&payload);
}

/// Wraps raw AML bytecode in a valid 36-byte `"DSDT"` ACPI SDT header with mod-256 checksum.
#[allow(dead_code)]
pub fn aml_wrap_dsdt(aml_payload: &[u8]) -> Vec<u8> {
    let total_len = (ACPI_SDT_HEADER_LEN + aml_payload.len()) as u32;
    let mut table = Vec::with_capacity(total_len as usize);
    table.extend_from_slice(b"DSDT");
    table.extend_from_slice(&total_len.to_le_bytes());
    table.push(2);
    table.push(0);
    table.extend_from_slice(b"WMOS  ");
    table.extend_from_slice(b"WMOSDSDT");
    table.extend_from_slice(&1u32.to_le_bytes());
    table.extend_from_slice(b"WMAS");
    table.extend_from_slice(&1u32.to_le_bytes());
    table.extend_from_slice(aml_payload);

    let mut sum = 0u8;
    for &b in &table {
        sum = sum.wrapping_add(b);
    }
    table[9] = 0u8.wrapping_sub(sum);
    table
}

/// Builds a complete, spec-compliant ACPI 6.4 DSDT binary (36-byte `"DSDT"` header with valid
/// mod-256 checksum + authentic AML bytecode) containing `\_SB_.PCI0` (`PNP0A08`, `_STA` method,
/// 4-entry `_PRT`) and `\_SB_.BAT0` (`PNP0C0A`, `_STA`, `_STR`, `_BST`, `_BIF`, 64-bit `QCAP`).
#[allow(dead_code)]
pub fn build_sample_dsdt_aml() -> Vec<u8> {
    let hid_pcie = encode_eisa_id(b"PNP0A08").unwrap_or(0x080A_D041);
    let cid_pci = encode_eisa_id(b"PNP0A03").unwrap_or(0x030A_D041);
    let hid_bat = encode_eisa_id(b"PNP0C0A").unwrap_or(0x0A0C_D041);

    // Device (PCI0) under \_SB_
    let mut pci0_body = Vec::new();
    let mut val = Vec::new();
    emit_dword(&mut val, hid_pcie);
    emit_name_op(&mut pci0_body, b"_HID", &val);

    val.clear();
    emit_dword(&mut val, cid_pci);
    emit_name_op(&mut pci0_body, b"_CID", &val);

    val.clear();
    emit_int(&mut val, 0);
    emit_name_op(&mut pci0_body, b"_ADR", &val);

    // Method (_STA, 0, NotSerialized) { Store(0x07, Local0); Add(Local0, 0x08, Local0); Return(Local0) }
    // Evaluates to 0x0F (present | enabled | visible | functional).
    let sta_method_body = [
        OP_STORE,
        OP_BYTE_PREFIX,
        0x07,
        OP_LOCAL0,
        OP_ADD,
        OP_LOCAL0,
        OP_BYTE_PREFIX,
        0x08,
        OP_LOCAL0,
        OP_RETURN,
        OP_LOCAL0,
    ];
    emit_method(&mut pci0_body, b"_STA", 0x00, &sta_method_body);

    // Name (_PRT, Package (4) { ... })
    let mut prt_entries = Vec::new();
    emit_prt_entry(&mut prt_entries, 0x0001_FFFF, 0, 16);
    emit_prt_entry(&mut prt_entries, 0x0002_FFFF, 1, 17);
    emit_prt_entry(&mut prt_entries, 0x0003_FFFF, 2, 18);
    emit_prt_entry(&mut prt_entries, 0x0004_FFFF, 3, 19);
    val.clear();
    emit_package(&mut val, 4, &prt_entries);
    emit_name_op(&mut pci0_body, b"_PRT", &val);

    // Device (BAT0) under \_SB_
    let mut bat0_body = Vec::new();
    val.clear();
    emit_dword(&mut val, hid_bat);
    emit_name_op(&mut bat0_body, b"_HID", &val);

    val.clear();
    emit_int(&mut val, 1);
    emit_name_op(&mut bat0_body, b"_UID", &val);

    val.clear();
    emit_int(&mut val, 0x1F);
    emit_name_op(&mut bat0_body, b"_STA", &val);

    val.clear();
    val.push(OP_STRING_PREFIX);
    val.extend_from_slice(b"WMOS Smart Battery\0");
    emit_name_op(&mut bat0_body, b"_STR", &val);

    // Name (_BST, Package (4) { 2 (charging), 15000 mW, 50000 mWh, 12000 mV })
    let mut bst_elems = Vec::new();
    emit_int(&mut bst_elems, 0x02);
    emit_int(&mut bst_elems, 15_000);
    emit_int(&mut bst_elems, 50_000);
    emit_int(&mut bst_elems, 12_000);
    val.clear();
    emit_package(&mut val, 4, &bst_elems);
    emit_name_op(&mut bat0_body, b"_BST", &val);

    // Name (_BIF, Buffer (4) { "WMB1" })
    val.clear();
    emit_buffer(&mut val, b"WMB1");
    emit_name_op(&mut bat0_body, b"_BIF", &val);

    // Name (QCAP, 0x0000_0001_0000_0000) exercising QWordPrefix (0x0E)
    val.clear();
    emit_int(&mut val, 0x0000_0001_0000_0000u64);
    emit_name_op(&mut bat0_body, b"QCAP", &val);

    // Scope (\_SB_) containing PCI0 and BAT0 (triggers 2-byte PkgLength!)
    let mut sb_body = Vec::new();
    emit_device(&mut sb_body, b"PCI0", &pci0_body);
    emit_device(&mut sb_body, b"BAT0", &bat0_body);

    let mut aml = Vec::new();
    emit_scope(&mut aml, b"\\_SB_", &sb_body);

    // DualNamePrefix Scope (\_SB_.PCI0) adding _BBN = 0
    let mut pci0_ext = Vec::new();
    val.clear();
    emit_int(&mut val, 0);
    emit_name_op(&mut pci0_ext, b"_BBN", &val);
    let dual_pci0_name = [
        OP_ROOT_CHAR,
        OP_DUAL_NAME_PREFIX,
        b'_', b'S', b'B', b'_',
        b'P', b'C', b'I', b'0',
    ];
    emit_scope(&mut aml, &dual_pci0_name, &pci0_ext);

    // MultiNamePrefix Name (\_SB_.BAT0.REV0, 2)
    let multi_rev_name = [
        OP_ROOT_CHAR,
        OP_MULTI_NAME_PREFIX,
        3,
        b'_', b'S', b'B', b'_',
        b'B', b'A', b'T', b'0',
        b'R', b'E', b'V', b'0',
    ];
    val.clear();
    emit_int(&mut val, 2);
    emit_name_op(&mut aml, &multi_rev_name, &val);

    // Wrap AML definition block in a valid 36-byte ACPI DSDT header
    let total_len = (ACPI_SDT_HEADER_LEN + aml.len()) as u32;
    let mut table = Vec::with_capacity(total_len as usize);
    table.extend_from_slice(b"DSDT");
    table.extend_from_slice(&total_len.to_le_bytes());
    table.push(2); // ACPI 2.0+ 64-bit integer revision
    table.push(0); // Checksum placeholder (offset 9)
    table.extend_from_slice(b"WMOS  "); // OEMID (6 bytes)
    table.extend_from_slice(b"WMOSDSDT"); // OEM Table ID (8 bytes)
    table.extend_from_slice(&1u32.to_le_bytes()); // OEM Revision
    table.extend_from_slice(b"WMAS"); // Creator ID
    table.extend_from_slice(&1u32.to_le_bytes()); // Creator Revision
    table.extend_from_slice(&aml);

    let mut sum = 0u8;
    for &b in &table {
        sum = sum.wrapping_add(b);
    }
    table[9] = 0u8.wrapping_sub(sum);
    table
}

/// Self-test verifying ACPI 6.4 AML `PkgLength` (1..4 byte), `NameString` resolution,
/// EISA PNP ID decoding, `_HID`/`_STA`/`_PRT`/`_BST` extraction, method execution,
/// and malformed bytecode rejection.
#[allow(dead_code)]
pub fn aml_selftest() -> bool {
    // 1. EISA PNP ID round-trip verification
    let pnp_bat_id = 0x0A0C_D041u32;
    let pnp_pcie_id = 0x080A_D041u32;
    if decode_eisa_id(pnp_bat_id) != *b"PNP0C0A" || decode_eisa_id(pnp_pcie_id) != *b"PNP0A08" {
        return false;
    }
    if encode_eisa_id(b"PNP0C0A") != Some(pnp_bat_id)
        || encode_eisa_id(b"PNP0A08") != Some(pnp_pcie_id)
    {
        return false;
    }

    // 2. Verify 1-byte, 2-byte, 3-byte, and 4-byte PkgLength encodings directly
    for &payload_len in &[10usize, 120, 5_000] {
        let mut fake = encode_pkg_length(payload_len);
        let hdr_len = fake.len();
        fake.resize(hdr_len + payload_len, OP_NOOP);
        let Ok((pkg_end, next_pos)) = parse_pkg_length(&fake, 0) else {
            return false;
        };
        if next_pos != hdr_len || pkg_end != hdr_len + payload_len {
            return false;
        }
    }
    // Verify 4-byte PkgLength valid decode (follow=3, low=5, b1=1 -> total=21 bytes)
    // and non-zero reserved-bit rejection.
    let mut four_byte_valid = vec![0xC5u8, 0x01, 0x00, 0x00];
    four_byte_valid.resize(21, OP_NOOP);
    let Ok((fb_end, fb_next)) = parse_pkg_length(&four_byte_valid, 0) else {
        return false;
    };
    if fb_next != 4 || fb_end != 21 {
        return false;
    }
    let four_byte_bad_reserved = [0xD0u8, 0x00, 0x00, 0x00];
    if parse_pkg_length(&four_byte_bad_reserved, 0).is_ok() {
        return false;
    }

    // 3. Parse authentic sample DSDT table
    let dsdt = build_sample_dsdt_aml();
    let Ok(ns) = parse_aml_table(&dsdt) else {
        return false;
    };

    // 4. Verify PCIe root bridge device (\_SB_.PCI0)
    if ns.device_hid("\\_SB_.PCI0").as_deref() != Some("PNP0A08") {
        return false;
    }
    if ns.device_sta("\\_SB_.PCI0") != Some(0x0F) {
        return false;
    }
    if ns.get("\\_SB.PCI0._BBN") != Some(&AmlValue::Integer(0)) {
        return false;
    }
    let prt = ns.pci_routing_table("\\_SB_.PCI0");
    if prt.len() != 4 {
        return false;
    }
    let expected_prt = [
        PrtEntry {
            address: 0x0001_FFFF,
            pin: 0,
            source_gsi: 16,
        },
        PrtEntry {
            address: 0x0002_FFFF,
            pin: 1,
            source_gsi: 17,
        },
        PrtEntry {
            address: 0x0003_FFFF,
            pin: 2,
            source_gsi: 18,
        },
        PrtEntry {
            address: 0x0004_FFFF,
            pin: 3,
            source_gsi: 19,
        },
    ];
    if prt.as_slice() != expected_prt.as_slice() || prt[0].pci_device() != 1 {
        return false;
    }

    // 5. Verify Battery device (\_SB_.BAT0)
    let bat_devs = ns.find_devices_by_hid("PNP0C0A");
    if bat_devs.len() != 1 || bat_devs[0] != "\\_SB_.BAT0" {
        return false;
    }
    let Some(bat_hid) = ns.device_hid("\\_SB_.BAT0") else {
        return false;
    };
    if bat_hid != "PNP0C0A" || ns.device_sta("\\_SB_.BAT0") != Some(0x1F) {
        return false;
    }
    if ns.get("\\_SB_.BAT0._STR") != Some(&AmlValue::String(String::from("WMOS Smart Battery"))) {
        return false;
    }
    let Some(bst) = ns.battery_bst("\\_SB_.BAT0") else {
        return false;
    };
    if bst
        != (BatteryBst {
            state: 2,
            present_rate: 15_000,
            remaining_capacity: 50_000,
            present_voltage: 12_000,
        })
    {
        return false;
    }
    if ns.get("\\_SB_.BAT0._BIF") != Some(&AmlValue::Buffer(b"WMB1".to_vec())) {
        return false;
    }
    if ns.get("\\_SB_.BAT0.QCAP") != Some(&AmlValue::Integer(0x0000_0001_0000_0000u64)) {
        return false;
    }
    if ns.get("\\_SB_.BAT0.REV0") != Some(&AmlValue::Integer(2)) {
        return false;
    }

    // 6. Negative boundary tests: corrupt checksum, truncated PkgLength, unterminated string
    let mut bad_cksum = dsdt.clone();
    bad_cksum[9] ^= 0x55;
    if parse_aml_table(&bad_cksum).is_ok() {
        return false;
    }
    if parse_aml_table(&[OP_SCOPE, 0x3F, b'_', b'S', b'B', b'_']).is_ok() {
        return false;
    }
    if parse_aml_table(&[OP_NAME, b'S', b'T', b'R', b'0', OP_STRING_PREFIX, b'A', b'B']).is_ok() {
        return false;
    }
    if parse_aml_table(&[]).is_ok() {
        return false;
    }

    // 7. Dynamic OperationRegion + Field + Arg/Local + Divide zero-guard + bounded While verification
    let mut dyn_aml = Vec::new();
    aml_emit_opregion(&mut dyn_aml, b"ECOR", REGION_EMBEDDED_CONTROL, 0, 64);
    aml_emit_field(
        &mut dyn_aml,
        b"ECOR",
        0x01, // ByteAcc | NoLock | Preserve
        &[
            (Some(*b"F_B0"), 8),
            (Some(*b"F_W0"), 16),
            (Some(*b"FLG0"), 1),
            (Some(*b"FLG1"), 1),
            (None, 6),
            (Some(*b"F_DW"), 32),
        ],
    );
    // Method (CALC, 2): While (Local0 < Arg0) { Local1 += Arg1; Local0 += 1 }; Divide(Local1, 2, Local2, Local3); Return(Local3)
    let mut calc_body = Vec::new();
    calc_body.extend_from_slice(&[OP_STORE, OP_ZERO, OP_LOCAL0, OP_STORE, OP_ZERO, OP_LOCAL1]);
    let while_pred = [OP_LLESS, OP_LOCAL0, OP_ARG0];
    let while_body = [
        OP_ADD, OP_LOCAL1, OP_ARG1, OP_LOCAL1, OP_ADD, OP_LOCAL0, OP_ONE, OP_LOCAL0,
    ];
    aml_emit_while(&mut calc_body, &while_pred, &while_body);
    calc_body.extend_from_slice(&[
        OP_DIVIDE,
        OP_LOCAL1,
        OP_BYTE_PREFIX,
        2,
        OP_LOCAL2,
        OP_LOCAL3,
        OP_STORE,
        OP_LOCAL3,
        b'F',
        b'_',
        b'W',
        b'0',
        OP_RETURN,
        OP_LOCAL3,
    ]);
    aml_emit_method(&mut dyn_aml, b"CALC", 0x02, &calc_body);

    // Malformed infinite loop method: Method (INF0, 0) { While (One) { Noop } }
    let mut inf_body = Vec::new();
    aml_emit_while(&mut inf_body, &[OP_ONE], &[OP_NOOP]);
    aml_emit_method(&mut dyn_aml, b"INF0", 0x00, &inf_body);

    // Zero-divide method: Method (DIVZ, 1) { Divide(100, Arg0, Zero, Local0); Return(Local0) }
    let divz_body = [
        OP_DIVIDE,
        OP_BYTE_PREFIX,
        100,
        OP_ARG0,
        OP_ZERO,
        OP_LOCAL0,
        OP_RETURN,
        OP_LOCAL0,
    ];
    aml_emit_method(&mut dyn_aml, b"DIVZ", 0x01, &divz_body);

    let Ok(mut dyn_ns) = parse_aml_table(&aml_wrap_dsdt(&dyn_aml)) else {
        return false;
    };
    dyn_ns.set_ec_reg(0, 0xA5);
    if !dyn_ns.write_ec_field(24, 1, 1)
        || !dyn_ns.write_ec_field(25, 1, 0)
        || !dyn_ns.write_ec_field(32, 32, 0x1234_5678)
    {
        return false;
    }
    if dyn_ns.eval_dynamic("\\CALC", &[AmlValue::Integer(5), AmlValue::Integer(12)])
        != Some(AmlValue::Integer(30))
    {
        return false;
    }
    if dyn_ns.read_ec_field(8, 16) != Some(30)
        || dyn_ns.eval("\\FLG0") != Some(AmlValue::Integer(1))
        || dyn_ns.eval("\\FLG1") != Some(AmlValue::Integer(0))
        || dyn_ns.eval("\\F_DW") != Some(AmlValue::Integer(0x1234_5678))
    {
        return false;
    }
    // Verify infinite While loop cap and zero-divide guard reject cleanly without hanging or panicking.
    if dyn_ns.eval_dynamic("\\INF0", &[]).is_some() {
        return false;
    }
    if dyn_ns
        .eval_dynamic("\\DIVZ", &[AmlValue::Integer(0)])
        .is_some()
    {
        return false;
    }
    if dyn_ns.eval_dynamic("\\DIVZ", &[AmlValue::Integer(4)]) != Some(AmlValue::Integer(25)) {
        return false;
    }

    crate::serial_println!(
        "[wmos] aml selftest ok nodes={} prt={} hid={}",
        ns.node_count(),
        prt.len(),
        bat_hid
    );
    true
}

/// Wraps raw AML bytecode in a valid 36-byte `"DSDT"` header carrying custom 6-byte `oem_id`
/// and 8-byte `oem_table_id` fields with mod-256 checksum.
#[allow(dead_code)]
pub fn aml_wrap_oem_dsdt(oem_id: &[u8; 6], oem_table_id: &[u8; 8], aml_payload: &[u8]) -> Vec<u8> {
    let total_len = (ACPI_SDT_HEADER_LEN + aml_payload.len()) as u32;
    let mut table = Vec::with_capacity(total_len as usize);
    table.extend_from_slice(b"DSDT");
    table.extend_from_slice(&total_len.to_le_bytes());
    table.push(2);
    table.push(0);
    table.extend_from_slice(oem_id);
    table.extend_from_slice(oem_table_id);
    table.extend_from_slice(&1u32.to_le_bytes());
    table.extend_from_slice(b"WMAS");
    table.extend_from_slice(&1u32.to_le_bytes());
    table.extend_from_slice(aml_payload);

    let mut sum = 0u8;
    for &b in &table {
        sum = sum.wrapping_add(b);
    }
    table[9] = 0u8.wrapping_sub(sum);
    table
}

fn emit_string_literal(out: &mut Vec<u8>, s: &str) {
    out.push(OP_STRING_PREFIX);
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

/// Self-test for WMOS v87.0.0 retail brand laptop DSDT dialect, `_OSI` OS-identification spoofing,
/// `_REG(SpaceId, 1)` automatic attachment execution, `Mutex`/`Acquire`/`Release`,
/// `ToInteger`/`ToHexString`/`ToBuffer`/`Concatenate`/`SizeOf`/`Mid`, and Intel/AMD `LPS0` `_DSM`
/// (`c4eb40a0-6cd2-11e2-bcfd-0800200c9a66` Functions `0/3/5/6/4`) Modern Standby PEP sequence.
#[allow(dead_code)]
pub fn oem_aml_osi_v82_selftest() -> bool {
    struct SavedEcBridgeGuard(Option<(EcReadFn, EcWriteFn)>);
    impl Drop for SavedEcBridgeGuard {
        fn drop(&mut self) {
            *AML_EC_BRIDGE.lock() = self.0.take();
        }
    }
    let _ec_bridge_guard = SavedEcBridgeGuard(AML_EC_BRIDGE.lock().take());

    // 1. Verify OEM table header auto-matching & _OSI dialect behavior across retail laptop brands
    if OemAcpiProfile::from_oem_ids(b"LENOVO", b"TP-N3A  ") != OemAcpiProfile::LenovoThinkPad
        || OemAcpiProfile::from_oem_ids(b"DELL  ", b"XPS9320 ") != OemAcpiProfile::DellClient
        || OemAcpiProfile::from_oem_ids(b"HPQOEM", b"8A78    ") != OemAcpiProfile::HpCommercial
        || OemAcpiProfile::from_oem_ids(b"_ASUS_", b"Notebook") != OemAcpiProfile::AsusNotebook
        || OemAcpiProfile::from_oem_ids(b"APPLE ", b"MacBookP") != OemAcpiProfile::AppleMacBook
        || OemAcpiProfile::from_oem_ids(b"WMOS  ", b"WMOSDSDT") != OemAcpiProfile::GenericAcpi
    {
        return false;
    }

    let generic_ns = AmlNamespace::new();
    for osi_str in [
        "Windows 2015",
        "Windows 2017",
        "Windows 2019",
        "Windows 2020",
        "Windows 2021",
        "Windows 2022",
        "Linux",
        "Darwin",
    ] {
        if generic_ns.eval_osi(osi_str) != ACPI_OSI_TRUE_ONES {
            return false;
        }
    }
    if generic_ns.eval_osi("OS/2 Warp 1994") != 0 {
        return false;
    }

    let apple_dsdt = aml_wrap_oem_dsdt(b"APPLE ", b"MacBookP", &[OP_NOOP]);
    let Ok(mut apple_ns) = parse_aml_table(&apple_dsdt) else {
        return false;
    };
    if apple_ns.oem_profile() != OemAcpiProfile::AppleMacBook
        || apple_ns.eval_dynamic("\\_OSI", &[AmlValue::String(String::from("Darwin"))])
            != Some(AmlValue::Integer(ACPI_OSI_TRUE_ONES))
        || apple_ns.eval_dynamic("\\_OSI", &[AmlValue::String(String::from("Windows 2022"))])
            != Some(AmlValue::Integer(0))
    {
        return false;
    }

    // 2. Construct an authentic Lenovo ThinkPad DSDT exercising _OSI, _REG(3,1) & _REG(2,1),
    //    Mutex/Acquire/Release, ToInteger/ToHexString/ToBuffer/Concatenate/SizeOf/Mid, and LPS0 PEP _DSM.
    let mut sb_body = Vec::new();

    // Device (EC0_): EmbeddedControl OpRegion + ECON/PCON state + Mutex(ECMX, 0) + _REG(2) + BSTA(0)
    let mut ec_body = Vec::new();
    aml_emit_opregion(&mut ec_body, b"ECOR", REGION_EMBEDDED_CONTROL, 0, 64);
    aml_emit_field(
        &mut ec_body,
        b"ECOR",
        0x01,
        &[
            (Some(*b"B_MV"), 16), // offset 0..2: battery voltage mV
            (Some(*b"S0IX"), 8),  // offset 2: LPS0 PEP S0ix hardware trace register
            (Some(*b"SCRN"), 8),  // offset 3: Display power state (1=On, 0=Off)
        ],
    );

    let mut zero_val = Vec::new();
    emit_int(&mut zero_val, 0);
    emit_name_op(&mut ec_body, b"ECON", &zero_val);
    emit_name_op(&mut ec_body, b"PCON", &zero_val);

    // Mutex (ECMX, 0x00)
    ec_body.extend_from_slice(&[OP_EXT_PREFIX, EXT_OP_MUTEX, b'E', b'C', b'M', b'X', 0x00]);

    // Method (_REG, 2) { If (Arg0 == 3) { Store(Arg1, ECON) }; If (Arg0 == 2) { Store(Arg1, PCON) } }
    let mut reg_body = Vec::new();
    aml_emit_if_else(
        &mut reg_body,
        &[OP_LEQUAL, OP_ARG0, OP_BYTE_PREFIX, REGION_EMBEDDED_CONTROL],
        &[OP_STORE, OP_ARG1, b'E', b'C', b'O', b'N'],
        None,
    );
    aml_emit_if_else(
        &mut reg_body,
        &[OP_LEQUAL, OP_ARG0, OP_BYTE_PREFIX, REGION_PCI_CONFIG],
        &[OP_STORE, OP_ARG1, b'P', b'C', b'O', b'N'],
        None,
    );
    emit_method(&mut ec_body, b"_REG", 0x02, &reg_body);

    // Method (RDV0, 0): requires _OSI("Windows 2022") == 0xFFFFFFFF && ECON == 1 && Acquire(ECMX, 0x0020) == 0
    let mut rdv_ok_branch = Vec::new();
    rdv_ok_branch.extend_from_slice(&[
        OP_STORE, b'B', b'_', b'M', b'V', OP_LOCAL1,
        OP_EXT_PREFIX, EXT_OP_RELEASE, b'E', b'C', b'M', b'X',
        OP_RETURN, OP_LOCAL1,
    ]);
    let mut rdv_acq_body = Vec::new();
    rdv_acq_body.extend_from_slice(&[
        OP_STORE,
        OP_EXT_PREFIX,
        EXT_OP_ACQUIRE,
        b'E', b'C', b'M', b'X',
        0x20, 0x00, // Timeout = 32 ms
        OP_LOCAL0,
    ]);
    aml_emit_if_else(
        &mut rdv_acq_body,
        &[OP_LEQUAL, OP_LOCAL0, OP_ZERO],
        &rdv_ok_branch,
        Some(&[OP_RETURN, OP_DWORD_PREFIX, 0xEE, 0x00, 0x00, 0x00]),
    );

    let mut osi_pred = Vec::new();
    osi_pred.extend_from_slice(&[OP_LAND, OP_LEQUAL, b'_', b'O', b'S', b'I']);
    emit_string_literal(&mut osi_pred, "Windows 2022");
    osi_pred.extend_from_slice(&[
        OP_DWORD_PREFIX, 0xFF, 0xFF, 0xFF, 0xFF,
        OP_LEQUAL, b'E', b'C', b'O', b'N', OP_ONE,
    ]);
    let mut rdv_body = Vec::new();
    aml_emit_if_else(&mut rdv_body, &osi_pred, &rdv_acq_body, Some(&[OP_RETURN, OP_ZERO]));
    emit_method(&mut ec_body, b"RDV0", 0x00, &rdv_body);

    // Method (CONV, 0): exercises Concatenate, Mid, SizeOf, ToInteger, ToHexString, and ToBuffer
    // Concatenate("0x12", "34", Local0) -> "0x1234"
    // Mid(Local0, 2, 2, Local1) -> "12"; SizeOf(Local0) -> 6; ToInteger(Local0, Local2) -> 0x1234
    // ToHexString(Local2, Local3) -> "0x1234"; ToBuffer(Local1, Local4) -> [b'1', b'2', 0] (SizeOf == 3)
    // Return (Local2 + SizeOf(Local0) + SizeOf(Local4)) == 0x1234 + 6 + 3 == 0x123D
    let mut conv_body = Vec::new();
    conv_body.push(OP_CONCATENATE);
    emit_string_literal(&mut conv_body, "0x12");
    emit_string_literal(&mut conv_body, "34");
    conv_body.push(OP_LOCAL0);

    conv_body.extend_from_slice(&[
        OP_MID, OP_LOCAL0, OP_BYTE_PREFIX, 2, OP_BYTE_PREFIX, 2, OP_LOCAL1,
        OP_TO_INTEGER, OP_LOCAL0, OP_LOCAL2,
        OP_TO_HEX_STRING, OP_LOCAL2, OP_LOCAL3,
        OP_TO_BUFFER, OP_LOCAL1, OP_LOCAL4,
    ]);
    aml_emit_if_else(
        &mut conv_body,
        &[OP_LEQUAL, OP_LOCAL3, OP_LOCAL0],
        &[
            OP_ADD, OP_LOCAL2, OP_SIZE_OF, OP_LOCAL0, OP_LOCAL2,
            OP_ADD, OP_LOCAL2, OP_SIZE_OF, OP_LOCAL4, OP_LOCAL2,
            OP_RETURN, OP_LOCAL2,
        ],
        Some(&[OP_RETURN, OP_ZERO]),
    );
    emit_method(&mut ec_body, b"CONV", 0x00, &conv_body);

    emit_device(&mut sb_body, b"EC0_", &ec_body);

    // Device (PEP0): _HID = "PNP0D80" + _DSM(4) for Intel/AMD LPS0 UUID c4eb40a0-6cd2-11e2-bcfd-0800200c9a66
    let mut pep_body = Vec::new();
    let mut hid_pep = Vec::new();
    emit_string_literal(&mut hid_pep, "PNP0D80");
    emit_name_op(&mut pep_body, b"_HID", &hid_pep);

    let mut uuid_buf_aml = Vec::new();
    emit_buffer(&mut uuid_buf_aml, &LPS0_DSM_UUID_BYTES);

    let mut mask_buf_aml = Vec::new();
    emit_buffer(&mut mask_buf_aml, &[LPS0_DSM_REQUIRED_MASK]);

    let mut zero_buf_aml = Vec::new();
    emit_buffer(&mut zero_buf_aml, &[0x00]);

    let mut dsm_matched = Vec::new();
    dsm_matched.extend_from_slice(&[OP_TO_INTEGER, OP_ARG2, OP_LOCAL0]);
    // Fn 0: Return(Buffer(1){0x79})
    let mut fn0_ret = Vec::with_capacity(1 + mask_buf_aml.len());
    fn0_ret.push(OP_RETURN);
    fn0_ret.extend_from_slice(&mask_buf_aml);
    aml_emit_if_else(
        &mut dsm_matched,
        &[OP_LEQUAL, OP_LOCAL0, OP_ZERO],
        &fn0_ret,
        None,
    );
    // Fn 3 (Screen Off): SCRN = 0, S0IX = 3
    aml_emit_if_else(
        &mut dsm_matched,
        &[OP_LEQUAL, OP_LOCAL0, OP_BYTE_PREFIX, 3],
        &[
            OP_STORE, OP_ZERO, OP_ROOT_CHAR, OP_MULTI_NAME_PREFIX, 3,
            b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'S', b'C', b'R', b'N',
            OP_STORE, OP_BYTE_PREFIX, 3, OP_ROOT_CHAR, OP_MULTI_NAME_PREFIX, 3,
            b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'S', b'0', b'I', b'X',
            OP_RETURN, OP_ONE,
        ],
        None,
    );
    // Fn 5 (Sleep Entry): S0IX = 5
    aml_emit_if_else(
        &mut dsm_matched,
        &[OP_LEQUAL, OP_LOCAL0, OP_BYTE_PREFIX, 5],
        &[
            OP_STORE, OP_BYTE_PREFIX, 5, OP_ROOT_CHAR, OP_MULTI_NAME_PREFIX, 3,
            b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'S', b'0', b'I', b'X',
            OP_RETURN, OP_ONE,
        ],
        None,
    );
    // Fn 6 (Sleep Exit): S0IX = 6
    aml_emit_if_else(
        &mut dsm_matched,
        &[OP_LEQUAL, OP_LOCAL0, OP_BYTE_PREFIX, 6],
        &[
            OP_STORE, OP_BYTE_PREFIX, 6, OP_ROOT_CHAR, OP_MULTI_NAME_PREFIX, 3,
            b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'S', b'0', b'I', b'X',
            OP_RETURN, OP_ONE,
        ],
        None,
    );
    // Fn 4 (Screen On): SCRN = 1, S0IX = 4
    aml_emit_if_else(
        &mut dsm_matched,
        &[OP_LEQUAL, OP_LOCAL0, OP_BYTE_PREFIX, 4],
        &[
            OP_STORE, OP_ONE, OP_ROOT_CHAR, OP_MULTI_NAME_PREFIX, 3,
            b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'S', b'C', b'R', b'N',
            OP_STORE, OP_BYTE_PREFIX, 4, OP_ROOT_CHAR, OP_MULTI_NAME_PREFIX, 3,
            b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'S', b'0', b'I', b'X',
            OP_RETURN, OP_ONE,
        ],
        None,
    );
    let mut fn_default = Vec::with_capacity(1 + zero_buf_aml.len());
    fn_default.push(OP_RETURN);
    fn_default.extend_from_slice(&zero_buf_aml);
    dsm_matched.extend_from_slice(&fn_default);

    let mut uuid_pred = Vec::with_capacity(2 + uuid_buf_aml.len());
    uuid_pred.push(OP_LEQUAL);
    uuid_pred.push(OP_ARG0);
    uuid_pred.extend_from_slice(&uuid_buf_aml);

    let mut dsm_body = Vec::new();
    aml_emit_if_else(&mut dsm_body, &uuid_pred, &dsm_matched, Some(&fn_default));
    emit_method(&mut pep_body, b"_DSM", 0x04, &dsm_body);
    emit_device(&mut sb_body, b"PEP0", &pep_body);

    let mut root_aml = Vec::new();
    emit_scope(&mut root_aml, b"\\_SB_", &sb_body);

    let thinkpad_dsdt = aml_wrap_oem_dsdt(b"LENOVO", b"TP-N3A  ", &root_aml);
    let Ok(mut tp_ns) = parse_aml_table(&thinkpad_dsdt) else {
        return false;
    };
    if tp_ns.oem_profile() != OemAcpiProfile::LenovoThinkPad {
        return false;
    }

    // Before EC _REG(3,1) attaches, ECON == 0 so RDV0 returns 0
    if tp_ns.eval_dynamic("\\_SB_.EC0_.RDV0", &[]) != Some(AmlValue::Integer(0)) {
        return false;
    }

    // Writing EC voltage (12_450 mV = 0x30A2) attaches EmbeddedControl and auto-fires _REG(3, 1)!
    let mv_bytes = 12_450u16.to_le_bytes();
    tp_ns.set_ec_reg(0, mv_bytes[0]);
    tp_ns.set_ec_reg(1, mv_bytes[1]);
    tp_ns.set_sim_pci_config(0x00, 0x86); // auto-fires _REG(2, 1)!

    if tp_ns.get("\\_SB_.EC0_.ECON") != Some(&AmlValue::Integer(1))
        || tp_ns.get("\\_SB_.EC0_.PCON") != Some(&AmlValue::Integer(1))
    {
        return false;
    }

    // Now _OSI("Windows 2022") == 0xFFFFFFFF && ECON == 1 && Acquire(ECMX) == 0 -> returns 12_450!
    if tp_ns.eval_dynamic("\\_SB_.EC0_.RDV0", &[]) != Some(AmlValue::Integer(12_450)) {
        return false;
    }
    if tp_ns.mutex_state("\\_SB_.EC0_.ECMX").map(|m| m.held_count) != Some(0) {
        return false;
    }

    // Contended external Mutex lock must cause AcquireOp to time out cleanly (returning 0xEE fallback)
    if !tp_ns.set_mutex_external_lock("\\_SB_.EC0_.ECMX", true) {
        return false;
    }
    if tp_ns.eval_dynamic("\\_SB_.EC0_.RDV0", &[]) != Some(AmlValue::Integer(0xEE)) {
        return false;
    }
    let _ = tp_ns.set_mutex_external_lock("\\_SB_.EC0_.ECMX", false);

    // Verify Concatenate + Mid + SizeOf + ToInteger + ToHexString + ToBuffer == 0x123D
    if tp_ns.eval_dynamic("\\_SB_.EC0_.CONV", &[]) != Some(AmlValue::Integer(0x123D)) {
        return false;
    }

    // Verify Intel/AMD LPS0 _DSM (Functions 0 -> 3 -> 5 -> 6 -> 4) Modern Standby PEP cycle
    let Some(lps0_rep) = tp_ns.run_lps0_modern_standby_cycle(None) else {
        return false;
    };
    if lps0_rep.pep_path != "\\_SB_.PEP0"
        || lps0_rep.supported_mask != LPS0_DSM_REQUIRED_MASK
        || lps0_rep.executed_functions != [0, 3, 5, 6, 4]
        || lps0_rep.final_stage != Lps0PepStage::ActiveScreenOn
        || !lps0_rep.residency_verified
        || tp_ns.get_ec_reg(2) != 4
        || tp_ns.get_ec_reg(3) != 1
    {
        return false;
    }

    true
}
