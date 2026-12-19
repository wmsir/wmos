//! Next-generation hardware peripheral protocols and controllers (`drivers/hw_peripherals_v2.rs`).
//!
//! Pure-integer `#![no_std]` implementations (zero floating-point) covering:
//! 1. USB Audio Class 2.0 (UAC2) descriptor parsing and Q16.16 asynchronous feedback tracking.
//! 2. PCIe Native Hotplug (`SHPC` / Cap `0x10`) slot state machine and SR-IOV (`ExtCap 0x0010`)
//!    Virtual Function BAR allocation.
//! 3. Bluetooth LE GATT (`ATT`) server/client PDU codec with permission checks, plus
//!    international USB HID keyboard layouts and Consumer Page (`0x0C`) media/brightness keys.
//! 4. NVMe 1.4/2.0 Multi-Namespace (`NSID 1..=16`) LBA router and 512-byte S.M.A.R.T. Health Log
//!    (`LID 0x02`) parser.

use alloc::vec;
use alloc::vec::Vec;

// ============================================================================
// 1. USB Audio Class 2.0 (UAC2)
// ============================================================================

/// USB Audio Device Class code (`0x01`).
#[allow(dead_code)]
pub const USB_CLASS_AUDIO: u8 = 0x01;
/// UAC2 AudioControl interface subclass (`0x01`).
#[allow(dead_code)]
pub const UAC2_SUBCLASS_AUDIOCONTROL: u8 = 0x01;
/// UAC2 AudioStreaming interface subclass (`0x02`).
#[allow(dead_code)]
pub const UAC2_SUBCLASS_AUDIOSTREAMING: u8 = 0x02;
/// UAC2 protocol identifier for Audio Device Class v2.0 (`0x20`).
#[allow(dead_code)]
pub const UAC2_PROTOCOL_V2: u8 = 0x20;
/// UAC2 Class-Specific Interface descriptor type (`0x24`).
#[allow(dead_code)]
pub const UAC2_DESC_CS_INTERFACE: u8 = 0x24;
/// UAC2 AC Header descriptor subtype (`0x01`).
#[allow(dead_code)]
pub const UAC2_AC_HEADER: u8 = 0x01;
/// UAC2 AC Clock Source Entity descriptor subtype (`0x0A`).
#[allow(dead_code)]
pub const UAC2_AC_CLOCK_SOURCE: u8 = 0x0A;
/// UAC2 AS General descriptor subtype (`0x01`).
#[allow(dead_code)]
pub const UAC2_AS_GENERAL: u8 = 0x01;
/// UAC2 AS Format Type descriptor subtype (`0x02`).
#[allow(dead_code)]
pub const UAC2_AS_FORMAT_TYPE: u8 = 0x02;
/// UAC2 Type I PCM format identifier.
#[allow(dead_code)]
pub const UAC2_FORMAT_TYPE_I: u8 = 0x01;
/// UAC2 Type I `bmFormats` bit 0: PCM.
#[allow(dead_code)]
pub const UAC2_BM_FORMAT_PCM: u32 = 1 << 0;
/// UAC2 `bcdADC` revision for version 2.00.
#[allow(dead_code)]
pub const UAC2_BCD_ADC_200: u16 = 0x0200;
/// Supported UAC2 sample rate: 48 kHz.
#[allow(dead_code)]
pub const UAC2_RATE_48KHZ: u32 = 48_000;
/// Supported UAC2 sample rate: 96 kHz.
#[allow(dead_code)]
pub const UAC2_RATE_96KHZ: u32 = 96_000;
/// USB High-Speed microframe rate (8,000 microframes/sec).
#[allow(dead_code)]
pub const USB_HS_SOF_RATE_HZ: u32 = 8_000;
/// USB Full-Speed frame rate (1,000 frames/sec).
#[allow(dead_code)]
pub const USB_FS_SOF_RATE_HZ: u32 = 1_000;
/// Maximum allowed feedback pull-range in parts per million (5,000 ppm = 0.5%).
#[allow(dead_code)]
pub const UAC2_MAX_PPM_LIMIT: u32 = 5_000;

/// Errors returned by UAC2 descriptor parsing or feedback computation.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Uac2Error {
    MalformedDescriptor,
    UnsupportedAdcVersion,
    MissingClockSource,
    MissingStreamGeneral,
    MissingFormatType,
    UnsupportedFormat,
    UnsupportedBitDepth,
    UnsupportedChannels,
    UnsupportedSampleRate,
    InvalidFeedbackParams,
}

/// Parsed UAC2 AudioControl Clock Source entity (`0x24 / 0x0A`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uac2ClockSource {
    pub clock_id: u8,
    pub attributes: u8,
    pub controls: u8,
    pub assoc_terminal: u8,
}

/// Parsed UAC2 AudioControl + AudioStreaming configuration.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uac2StreamConfig {
    pub bcd_adc: u16,
    pub category: u8,
    pub clock_source: Uac2ClockSource,
    pub terminal_link: u8,
    pub channels: u8,
    pub channel_config: u32,
    pub format_bitmap: u32,
    pub subslot_bytes: u8,
    pub bit_depth: u8,
    pub sample_rate_hz: u32,
}

impl Uac2StreamConfig {
    /// Parses concatenated UAC2 AudioControl and AudioStreaming class-specific descriptors.
    ///
    /// Requires AC Header (`bcdADC = 0x0200`), AC Clock Source (`clock_id != 0`),
    /// AS General (Type I PCM), AS Format Type I (16-bit or 24-bit), and a `48_000` or
    /// `96_000` Hz sample rate.
    #[allow(dead_code)]
    pub fn parse_descriptors(raw: &[u8], sample_rate_hz: u32) -> Result<Self, Uac2Error> {
        if sample_rate_hz != UAC2_RATE_48KHZ && sample_rate_hz != UAC2_RATE_96KHZ {
            return Err(Uac2Error::UnsupportedSampleRate);
        }

        let mut bcd_adc: Option<u16> = None;
        let mut category: u8 = 0;
        let mut clock_source: Option<Uac2ClockSource> = None;
        let mut as_general: Option<(u8, u8, u32, u32)> = None;
        let mut format_type: Option<(u8, u8)> = None;

        // Track whether we are parsing AC (0x01) or AS (0x02) when standard interface descriptors appear.
        let mut current_subclass: u8 = UAC2_SUBCLASS_AUDIOCONTROL;
        let mut pos = 0usize;

        while pos < raw.len() {
            if pos + 2 > raw.len() {
                return Err(Uac2Error::MalformedDescriptor);
            }
            let b_len = raw[pos] as usize;
            let b_type = raw[pos + 1];
            if b_len < 3 || pos + b_len > raw.len() {
                return Err(Uac2Error::MalformedDescriptor);
            }
            let desc = &raw[pos..pos + b_len];
            pos += b_len;

            if b_type == 0x04 {
                // Standard Interface Descriptor (9 bytes).
                if b_len < 9 {
                    return Err(Uac2Error::MalformedDescriptor);
                }
                if desc[5] == USB_CLASS_AUDIO {
                    current_subclass = desc[6];
                }
                continue;
            }

            if b_type != UAC2_DESC_CS_INTERFACE {
                continue;
            }

            let subtype = desc[2];
            match (current_subclass, subtype) {
                (UAC2_SUBCLASS_AUDIOCONTROL, UAC2_AC_HEADER) => {
                    if b_len < 9 {
                        return Err(Uac2Error::MalformedDescriptor);
                    }
                    let ver = u16::from_le_bytes([desc[3], desc[4]]);
                    if ver != UAC2_BCD_ADC_200 {
                        return Err(Uac2Error::UnsupportedAdcVersion);
                    }
                    bcd_adc = Some(ver);
                    category = desc[5];
                }
                (UAC2_SUBCLASS_AUDIOCONTROL, UAC2_AC_CLOCK_SOURCE) => {
                    if b_len < 8 {
                        return Err(Uac2Error::MalformedDescriptor);
                    }
                    let clock_id = desc[3];
                    if clock_id == 0 {
                        return Err(Uac2Error::MissingClockSource);
                    }
                    clock_source = Some(Uac2ClockSource {
                        clock_id,
                        attributes: desc[4],
                        controls: desc[5],
                        assoc_terminal: desc[6],
                    });
                }
                (UAC2_SUBCLASS_AUDIOSTREAMING, UAC2_AS_GENERAL) => {
                    if b_len < 16 {
                        return Err(Uac2Error::MalformedDescriptor);
                    }
                    let terminal_link = desc[3];
                    let fmt_type = desc[5];
                    let bm_formats = u32::from_le_bytes([desc[6], desc[7], desc[8], desc[9]]);
                    let channels = desc[10];
                    let ch_cfg = u32::from_le_bytes([desc[11], desc[12], desc[13], desc[14]]);
                    if fmt_type != UAC2_FORMAT_TYPE_I || (bm_formats & UAC2_BM_FORMAT_PCM) == 0 {
                        return Err(Uac2Error::UnsupportedFormat);
                    }
                    if channels == 0 || channels > 8 {
                        return Err(Uac2Error::UnsupportedChannels);
                    }
                    as_general = Some((terminal_link, channels, ch_cfg, bm_formats));
                }
                (UAC2_SUBCLASS_AUDIOSTREAMING, UAC2_AS_FORMAT_TYPE) => {
                    if b_len < 6 {
                        return Err(Uac2Error::MalformedDescriptor);
                    }
                    let fmt_type = desc[3];
                    let subslot = desc[4];
                    let bit_res = desc[5];
                    if fmt_type != UAC2_FORMAT_TYPE_I {
                        return Err(Uac2Error::UnsupportedFormat);
                    }
                    let valid_pcm = (bit_res == 16 && subslot == 2)
                        || (bit_res == 24 && (subslot == 3 || subslot == 4));
                    if !valid_pcm {
                        return Err(Uac2Error::UnsupportedBitDepth);
                    }
                    format_type = Some((subslot, bit_res));
                }
                _ => {}
            }
        }

        let bcd_adc = bcd_adc.ok_or(Uac2Error::UnsupportedAdcVersion)?;
        let clock_source = clock_source.ok_or(Uac2Error::MissingClockSource)?;
        let (terminal_link, channels, channel_config, format_bitmap) =
            as_general.ok_or(Uac2Error::MissingStreamGeneral)?;
        let (subslot_bytes, bit_depth) = format_type.ok_or(Uac2Error::MissingFormatType)?;

        Ok(Self {
            bcd_adc,
            category,
            clock_source,
            terminal_link,
            channels,
            channel_config,
            format_bitmap,
            subslot_bytes,
            bit_depth,
            sample_rate_hz,
        })
    }

    /// Parses a 4-byte little-endian UAC2 Clock Source `CUR` sampling frequency response.
    #[allow(dead_code)]
    pub fn parse_clock_sample_rate_cur(raw: &[u8]) -> Result<u32, Uac2Error> {
        if raw.len() != 4 {
            return Err(Uac2Error::MalformedDescriptor);
        }
        let hz = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        if hz != UAC2_RATE_48KHZ && hz != UAC2_RATE_96KHZ {
            return Err(Uac2Error::UnsupportedSampleRate);
        }
        Ok(hz)
    }

    /// Bytes per audio frame across all active channels.
    #[allow(dead_code)]
    pub const fn bytes_per_frame(&self) -> u32 {
        (self.channels as u32) * (self.subslot_bytes as u32)
    }

    /// Bytes transferred per millisecond at the configured sample rate.
    #[allow(dead_code)]
    pub const fn bytes_per_ms(&self) -> u32 {
        (self.sample_rate_hz / 1_000) * self.bytes_per_frame()
    }

    /// Returns `true` when the clock source exposes a programmable frequency control (`bits [1:0] != 0`).
    #[allow(dead_code)]
    pub const fn has_programmable_clock(&self) -> bool {
        (self.clock_source.controls & 0x03) != 0
    }
}

/// Computes a pure-integer Q16.16 asynchronous isochronous feedback value (samples per SOF/uframe).
///
/// Positive error (`fifo_fill_frames < target_fill_frames`) increases feedback rate so the host
/// delivers more samples per microframe; negative error decreases it. Adjustment is clamped to
/// `[-max_ppm_adjust, +max_ppm_adjust]` parts per million.
#[allow(dead_code)]
pub fn compute_uac2_feedback_q16(
    sample_rate_hz: u32,
    sof_rate_hz: u32,
    fifo_fill_frames: u32,
    target_fill_frames: u32,
    max_ppm_adjust: u32,
) -> Result<u32, Uac2Error> {
    if sample_rate_hz != UAC2_RATE_48KHZ && sample_rate_hz != UAC2_RATE_96KHZ {
        return Err(Uac2Error::UnsupportedSampleRate);
    }
    if (sof_rate_hz != USB_FS_SOF_RATE_HZ && sof_rate_hz != USB_HS_SOF_RATE_HZ)
        || target_fill_frames == 0
        || max_ppm_adjust > UAC2_MAX_PPM_LIMIT
    {
        return Err(Uac2Error::InvalidFeedbackParams);
    }

    let nominal_q16 = (((sample_rate_hz as u64) << 16) / (sof_rate_hz as u64)) as i64;
    let err = (target_fill_frames as i64) - (fifo_fill_frames as i64);
    let max_ppm = max_ppm_adjust as i64;
    let raw_ppm = err
        .saturating_mul(max_ppm)
        .checked_div(target_fill_frames as i64)
        .ok_or(Uac2Error::InvalidFeedbackParams)?;
    let clamped_ppm = raw_ppm.clamp(-max_ppm, max_ppm);

    let delta_q16 = (nominal_q16 * clamped_ppm) / 1_000_000;
    let adjusted = nominal_q16 + delta_q16;
    if adjusted <= 0 {
        return Err(Uac2Error::InvalidFeedbackParams);
    }
    Ok(adjusted as u32)
}

/// Encodes a Q16.16 feedback rate into the 4-byte little-endian UAC2 High-Speed wire format.
#[allow(dead_code)]
pub const fn encode_uac2_feedback_q16(feedback_q16: u32) -> [u8; 4] {
    feedback_q16.to_le_bytes()
}

// ============================================================================
// 2. PCIe Native Hotplug (SHPC / Cap 0x10) & SR-IOV (ExtCap 0x0010)
// ============================================================================

/// PCI Standard Hot-Plug Controller capability ID (`0x0C`).
#[allow(dead_code)]
pub const SHPC_CAP_ID: u8 = 0x0C;
/// PCI Express Capability ID (`0x10`).
#[allow(dead_code)]
pub const PCIE_CAP_ID: u8 = 0x10;
/// PCIe Extended Capability ID for SR-IOV (`0x0010`).
#[allow(dead_code)]
pub const SRIOV_EXT_CAP_ID: u16 = 0x0010;
/// Maximum Virtual Functions tracked per SR-IOV PF controller (64-bit bitmap).
#[allow(dead_code)]
pub const MAX_SRIOV_VFS: usize = 64;

/// `SLTCAP` bit 1: Power Controller Present.
#[allow(dead_code)]
pub const SLTCAP_PWR_CTRL: u32 = 1 << 1;
/// `SLTCAP` bit 3: Attention Indicator Present.
#[allow(dead_code)]
pub const SLTCAP_ATTN_IND: u32 = 1 << 3;
/// `SLTCAP` bit 4: Power Indicator Present.
#[allow(dead_code)]
pub const SLTCAP_PWR_IND: u32 = 1 << 4;
/// `SLTCAP` bit 5: Hot-Plug Surprise.
#[allow(dead_code)]
pub const SLTCAP_HP_SURPRISE: u32 = 1 << 5;
/// `SLTCAP` bit 6: Hot-Plug Capable.
#[allow(dead_code)]
pub const SLTCAP_HP_CAPABLE: u32 = 1 << 6;

/// `SLTCTL` Attention Indicator Control mask (bits `[7:6]`).
#[allow(dead_code)]
pub const SLTCTL_AIC_SHIFT: u16 = 6;
/// `SLTCTL` Power Indicator Control mask (bits `[9:8]`).
#[allow(dead_code)]
pub const SLTCTL_PIC_SHIFT: u16 = 8;
/// `SLTCTL` Power Controller Control bit (`bit 10`: 0 = On, 1 = Off).
#[allow(dead_code)]
pub const SLTCTL_PCC_OFF: u16 = 1 << 10;

/// `SLTSTA` Attention Button Pressed (`bit 0`).
#[allow(dead_code)]
pub const SLTSTA_ABP: u16 = 1 << 0;
/// `SLTSTA` Presence Detect State (`bit 6`).
#[allow(dead_code)]
pub const SLTSTA_PDS: u16 = 1 << 6;
/// `SLTSTA` Data Link Layer State Changed (`bit 8`).
#[allow(dead_code)]
pub const SLTSTA_DLLSC: u16 = 1 << 8;
/// `LNKSTA` Data Link Layer Link Active (`bit 13`).
#[allow(dead_code)]
pub const LNKSTA_DLLLA: u16 = 1 << 13;

/// Errors returned by PCIe hotplug and SR-IOV state machines.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcieError {
    InvalidTransition,
    UnsupportedCapability,
    MalformedExtCap,
    InvalidConfig,
    VfOutOfRange,
    VfAlreadyAllocated,
    VfNotAllocated,
    NoFreeVf,
    BarOverflow,
}

/// Indicator LED state encoded in `SLTCTL` (`01b` = On, `10b` = Blink, `11b` = Off).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotplugLedState {
    On = 0b01,
    Blink = 0b10,
    Off = 0b11,
}

/// PCIe Native Hotplug slot lifecycle state.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotplugSlotState {
    Empty,
    PresentDetected,
    AttentionSignaled,
    PoweredOn,
    LinkActive,
    EjectPending,
    SafeToRemove,
}

/// Decoded snapshot of PCIe `SLTCAP`, `SLTSTA`, and `LNKSTA` registers.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcieSlotCapSnapshot {
    pub hotplug_capable: bool,
    pub hotplug_surprise: bool,
    pub has_power_ctrl: bool,
    pub has_attn_led: bool,
    pub has_power_led: bool,
    pub presence_detect: bool,
    pub link_active: bool,
}

impl PcieSlotCapSnapshot {
    /// Decodes PCIe Capability `0x10` slot and link status registers.
    #[allow(dead_code)]
    pub const fn decode(slot_caps: u32, slot_sts: u16, link_sts: u16) -> Self {
        Self {
            hotplug_capable: (slot_caps & SLTCAP_HP_CAPABLE) != 0,
            hotplug_surprise: (slot_caps & SLTCAP_HP_SURPRISE) != 0,
            has_power_ctrl: (slot_caps & SLTCAP_PWR_CTRL) != 0,
            has_attn_led: (slot_caps & SLTCAP_ATTN_IND) != 0,
            has_power_led: (slot_caps & SLTCAP_PWR_IND) != 0,
            presence_detect: (slot_sts & SLTSTA_PDS) != 0,
            link_active: (link_sts & LNKSTA_DLLLA) != 0,
        }
    }
}

/// PCIe Native Hotplug slot state machine (`SHPC` / PCIe Cap `0x10`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcieHotplugSlot {
    pub slot_id: u16,
    pub cap_offset: u8,
    pub slot_caps: u32,
    pub state: HotplugSlotState,
    pub attn_led: HotplugLedState,
    pub power_led: HotplugLedState,
    pub power_on: bool,
    pub presence_detect: bool,
    pub link_active: bool,
    pub slot_sts: u16,
    pub link_sts: u16,
}

impl PcieHotplugSlot {
    /// Creates a new empty hotplug slot controller.
    #[allow(dead_code)]
    pub const fn new(slot_id: u16, cap_offset: u8, slot_caps: u32) -> Result<Self, PcieError> {
        if (slot_caps & SLTCAP_HP_CAPABLE) == 0 {
            return Err(PcieError::UnsupportedCapability);
        }
        Ok(Self {
            slot_id,
            cap_offset,
            slot_caps,
            state: HotplugSlotState::Empty,
            attn_led: HotplugLedState::Off,
            power_led: HotplugLedState::Off,
            power_on: false,
            presence_detect: false,
            link_active: false,
            slot_sts: 0,
            link_sts: 0,
        })
    }

    /// Encodes the current indicator and power controller state into a PCIe `SLTCTL` register value.
    #[allow(dead_code)]
    pub const fn encode_slot_control(&self) -> u16 {
        let mut ctl = ((self.attn_led as u16) << SLTCTL_AIC_SHIFT)
            | ((self.power_led as u16) << SLTCTL_PIC_SHIFT);
        if !self.power_on {
            ctl |= SLTCTL_PCC_OFF;
        }
        ctl
    }

    /// Handles a Presence Detect State (`PDS`) edge transition.
    #[allow(dead_code)]
    pub fn signal_presence_detect(&mut self, present: bool) -> Result<HotplugSlotState, PcieError> {
        if present {
            if self.state != HotplugSlotState::Empty {
                return Err(PcieError::InvalidTransition);
            }
            self.presence_detect = true;
            self.slot_sts |= SLTSTA_PDS;
            self.state = HotplugSlotState::PresentDetected;
            return Ok(self.state);
        }

        match self.state {
            HotplugSlotState::PresentDetected
            | HotplugSlotState::AttentionSignaled
            | HotplugSlotState::SafeToRemove => {
                self.presence_detect = false;
                self.power_on = false;
                self.link_active = false;
                self.attn_led = HotplugLedState::Off;
                self.power_led = HotplugLedState::Off;
                self.slot_sts &= !(SLTSTA_PDS | SLTSTA_ABP);
                self.link_sts &= !LNKSTA_DLLLA;
                self.state = HotplugSlotState::Empty;
                Ok(self.state)
            }
            HotplugSlotState::PoweredOn | HotplugSlotState::LinkActive
                if (self.slot_caps & SLTCAP_HP_SURPRISE) != 0 =>
            {
                self.presence_detect = false;
                self.power_on = false;
                self.link_active = false;
                self.attn_led = HotplugLedState::Off;
                self.power_led = HotplugLedState::Off;
                self.slot_sts = (self.slot_sts & !SLTSTA_PDS) | SLTSTA_DLLSC;
                self.link_sts &= !LNKSTA_DLLLA;
                self.state = HotplugSlotState::Empty;
                Ok(self.state)
            }
            _ => Err(PcieError::InvalidTransition),
        }
    }

    /// Updates the Attention Indicator LED (`SLTCTL.AIC`).
    #[allow(dead_code)]
    pub fn set_attention_led(&mut self, led: HotplugLedState) -> Result<HotplugSlotState, PcieError> {
        match self.state {
            HotplugSlotState::PresentDetected if led != HotplugLedState::Off => {
                self.attn_led = led;
                self.state = HotplugSlotState::AttentionSignaled;
                Ok(self.state)
            }
            HotplugSlotState::AttentionSignaled
            | HotplugSlotState::PoweredOn
            | HotplugSlotState::LinkActive
            | HotplugSlotState::EjectPending
            | HotplugSlotState::SafeToRemove => {
                self.attn_led = led;
                Ok(self.state)
            }
            _ => Err(PcieError::InvalidTransition),
        }
    }

    /// Drives the Slot Power Controller (`SLTCTL.PCC`).
    #[allow(dead_code)]
    pub fn set_power_controller(&mut self, on: bool) -> Result<HotplugSlotState, PcieError> {
        if on {
            match self.state {
                HotplugSlotState::PresentDetected | HotplugSlotState::AttentionSignaled => {
                    self.power_on = true;
                    self.power_led = HotplugLedState::On;
                    self.state = HotplugSlotState::PoweredOn;
                    Ok(self.state)
                }
                _ => Err(PcieError::InvalidTransition),
            }
        } else {
            match self.state {
                HotplugSlotState::PoweredOn => {
                    self.power_on = false;
                    self.power_led = HotplugLedState::Off;
                    self.state = HotplugSlotState::SafeToRemove;
                    Ok(self.state)
                }
                HotplugSlotState::EjectPending => {
                    self.power_on = false;
                    self.link_active = false;
                    self.power_led = HotplugLedState::Off;
                    self.attn_led = HotplugLedState::Off;
                    self.link_sts &= !LNKSTA_DLLLA;
                    self.slot_sts |= SLTSTA_DLLSC;
                    self.state = HotplugSlotState::SafeToRemove;
                    Ok(self.state)
                }
                _ => Err(PcieError::InvalidTransition),
            }
        }
    }

    /// Records Data Link Layer Link Active (`LNKSTA.DLLLA`) state change.
    #[allow(dead_code)]
    pub fn set_link_active(&mut self, active: bool) -> Result<HotplugSlotState, PcieError> {
        if active {
            if self.state != HotplugSlotState::PoweredOn || !self.power_on {
                return Err(PcieError::InvalidTransition);
            }
            self.link_active = true;
            self.link_sts |= LNKSTA_DLLLA;
            self.slot_sts |= SLTSTA_DLLSC;
            self.state = HotplugSlotState::LinkActive;
            Ok(self.state)
        } else {
            match self.state {
                HotplugSlotState::LinkActive => {
                    self.link_active = false;
                    self.link_sts &= !LNKSTA_DLLLA;
                    self.slot_sts |= SLTSTA_DLLSC;
                    self.state = HotplugSlotState::PoweredOn;
                    Ok(self.state)
                }
                HotplugSlotState::EjectPending => {
                    self.link_active = false;
                    self.link_sts &= !LNKSTA_DLLLA;
                    self.slot_sts |= SLTSTA_DLLSC;
                    Ok(self.state)
                }
                _ => Err(PcieError::InvalidTransition),
            }
        }
    }

    /// Initiates graceful hot-unplug (e.g., Attention Button press).
    #[allow(dead_code)]
    pub fn request_safe_eject(&mut self) -> Result<HotplugSlotState, PcieError> {
        match self.state {
            HotplugSlotState::PoweredOn | HotplugSlotState::LinkActive => {
                self.slot_sts |= SLTSTA_ABP;
                self.attn_led = HotplugLedState::Blink;
                self.power_led = HotplugLedState::Blink;
                self.state = HotplugSlotState::EjectPending;
                Ok(self.state)
            }
            _ => Err(PcieError::InvalidTransition),
        }
    }

    /// Completes graceful hot-unplug by tearing down link and slot power.
    #[allow(dead_code)]
    pub fn complete_safe_eject(&mut self) -> Result<HotplugSlotState, PcieError> {
        if self.state != HotplugSlotState::EjectPending {
            return Err(PcieError::InvalidTransition);
        }
        self.set_power_controller(false)
    }

    /// Returns a decoded register snapshot.
    #[allow(dead_code)]
    pub const fn snapshot(&self) -> PcieSlotCapSnapshot {
        PcieSlotCapSnapshot::decode(self.slot_caps, self.slot_sts, self.link_sts)
    }
}

/// Allocated SR-IOV Virtual Function routing and BAR slice descriptor.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SriovVfAllocation {
    pub vf_id: u16,
    pub rid: u16,
    pub device_id: u16,
    pub bar_addrs: [u64; 6],
    pub bar_sizes: [u64; 6],
}

/// SR-IOV (`ExtCap 0x0010`) Physical Function controller tracking up to 64 Virtual Functions.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SriovPfController {
    pub pf_rid: u16,
    pub total_vfs: u16,
    pub num_vfs: u16,
    pub first_vf_offset: u16,
    pub vf_stride: u16,
    pub vf_device_id: u16,
    pub vf_bar_bases: [u64; 6],
    pub vf_bar_sizes: [u64; 6],
    alloc_bitmap: u64,
}

impl SriovPfController {
    /// Creates an SR-IOV PF controller after validating VF geometry and BAR alignment.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pf_rid: u16,
        total_vfs: u16,
        num_vfs: u16,
        first_vf_offset: u16,
        vf_stride: u16,
        vf_device_id: u16,
        vf_bar_bases: [u64; 6],
        vf_bar_sizes: [u64; 6],
    ) -> Result<Self, PcieError> {
        if total_vfs == 0
            || (total_vfs as usize) > MAX_SRIOV_VFS
            || num_vfs > total_vfs
            || (num_vfs > 0 && (first_vf_offset == 0 || vf_stride == 0))
        {
            return Err(PcieError::InvalidConfig);
        }

        for i in 0..6 {
            let sz = vf_bar_sizes[i];
            if sz == 0 {
                continue;
            }
            if !sz.is_power_of_two() || sz < 4096 || (vf_bar_bases[i] & (sz - 1)) != 0 {
                return Err(PcieError::InvalidConfig);
            }
            let span = sz
                .checked_mul(num_vfs as u64)
                .ok_or(PcieError::BarOverflow)?;
            vf_bar_bases[i]
                .checked_add(span)
                .ok_or(PcieError::BarOverflow)?;
        }

        if num_vfs > 0 {
            let last_delta = (vf_stride as u32)
                .checked_mul((num_vfs - 1) as u32)
                .and_then(|v| v.checked_add(first_vf_offset as u32))
                .ok_or(PcieError::InvalidConfig)?;
            if (pf_rid as u32).checked_add(last_delta).filter(|&r| r <= 0xFFFF).is_none() {
                return Err(PcieError::InvalidConfig);
            }
        }

        Ok(Self {
            pf_rid,
            total_vfs,
            num_vfs,
            first_vf_offset,
            vf_stride,
            vf_device_id,
            vf_bar_bases,
            vf_bar_sizes,
            alloc_bitmap: 0,
        })
    }

    /// Parses a 64-byte PCIe SR-IOV Extended Capability (`0x0010`) block.
    #[allow(dead_code)]
    pub fn parse_ext_cap(
        raw: &[u8],
        pf_rid: u16,
        vf_bar_bases: [u64; 6],
        vf_bar_sizes: [u64; 6],
    ) -> Result<Self, PcieError> {
        if raw.len() < 0x40 {
            return Err(PcieError::MalformedExtCap);
        }
        let header = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let cap_id = (header & 0xFFFF) as u16;
        let cap_ver = (header >> 16) & 0x0F;
        if cap_id != SRIOV_EXT_CAP_ID || cap_ver != 1 {
            return Err(PcieError::UnsupportedCapability);
        }
        let total_vfs = u16::from_le_bytes([raw[0x0E], raw[0x0F]]);
        let num_vfs = u16::from_le_bytes([raw[0x10], raw[0x11]]);
        let first_vf_offset = u16::from_le_bytes([raw[0x14], raw[0x15]]);
        let vf_stride = u16::from_le_bytes([raw[0x16], raw[0x17]]);
        let vf_device_id = u16::from_le_bytes([raw[0x1A], raw[0x1B]]);
        Self::new(
            pf_rid,
            total_vfs,
            num_vfs,
            first_vf_offset,
            vf_stride,
            vf_device_id,
            vf_bar_bases,
            vf_bar_sizes,
        )
    }

    /// Computes exact Requester ID and BAR addresses for `vf_id`.
    #[allow(dead_code)]
    pub fn compute_vf_allocation(&self, vf_id: u16) -> Result<SriovVfAllocation, PcieError> {
        if vf_id >= self.num_vfs {
            return Err(PcieError::VfOutOfRange);
        }
        let rid_delta = (vf_id)
            .checked_mul(self.vf_stride)
            .and_then(|v| v.checked_add(self.first_vf_offset))
            .ok_or(PcieError::VfOutOfRange)?;
        let rid = self.pf_rid.checked_add(rid_delta).ok_or(PcieError::VfOutOfRange)?;
        let mut bar_addrs = [0u64; 6];
        for i in 0..6 {
            let sz = self.vf_bar_sizes[i];
            if sz == 0 {
                continue;
            }
            let off = sz.checked_mul(vf_id as u64).ok_or(PcieError::BarOverflow)?;
            bar_addrs[i] = self.vf_bar_bases[i]
                .checked_add(off)
                .ok_or(PcieError::BarOverflow)?;
        }
        Ok(SriovVfAllocation {
            vf_id,
            rid,
            device_id: self.vf_device_id,
            bar_addrs,
            bar_sizes: self.vf_bar_sizes,
        })
    }

    /// Allocates a specific Virtual Function ID (`0..num_vfs`).
    #[allow(dead_code)]
    pub fn allocate_vf(&mut self, vf_id: u16) -> Result<SriovVfAllocation, PcieError> {
        let alloc = self.compute_vf_allocation(vf_id)?;
        let bit = 1u64 << vf_id;
        if (self.alloc_bitmap & bit) != 0 {
            return Err(PcieError::VfAlreadyAllocated);
        }
        self.alloc_bitmap |= bit;
        Ok(alloc)
    }

    /// Allocates the lowest free Virtual Function ID.
    #[allow(dead_code)]
    pub fn allocate_next_vf(&mut self) -> Result<SriovVfAllocation, PcieError> {
        for vf_id in 0..self.num_vfs {
            if (self.alloc_bitmap & (1u64 << vf_id)) == 0 {
                return self.allocate_vf(vf_id);
            }
        }
        Err(PcieError::NoFreeVf)
    }

    /// Releases a previously allocated Virtual Function ID.
    #[allow(dead_code)]
    pub fn release_vf(&mut self, vf_id: u16) -> Result<(), PcieError> {
        if vf_id >= self.num_vfs {
            return Err(PcieError::VfOutOfRange);
        }
        let bit = 1u64 << vf_id;
        if (self.alloc_bitmap & bit) == 0 {
            return Err(PcieError::VfNotAllocated);
        }
        self.alloc_bitmap &= !bit;
        Ok(())
    }

    /// Number of currently allocated Virtual Functions.
    #[allow(dead_code)]
    pub const fn allocated_count(&self) -> u32 {
        self.alloc_bitmap.count_ones()
    }
}

// ============================================================================
// 3. Bluetooth LE GATT (ATT) + International HID Keymaps & Consumer Keys
// ============================================================================

/// Default BLE ATT MTU size in bytes.
#[allow(dead_code)]
pub const ATT_DEFAULT_MTU: usize = 23;
/// ATT Error Response opcode (`0x01`).
#[allow(dead_code)]
pub const ATT_ERROR_RSP: u8 = 0x01;
/// ATT Read Request opcode (`0x0A`).
#[allow(dead_code)]
pub const ATT_READ_REQ: u8 = 0x0A;
/// ATT Read Response opcode (`0x0B`).
#[allow(dead_code)]
pub const ATT_READ_RSP: u8 = 0x0B;
/// ATT Write Request opcode (`0x12`).
#[allow(dead_code)]
pub const ATT_WRITE_REQ: u8 = 0x12;
/// ATT Write Response opcode (`0x13`).
#[allow(dead_code)]
pub const ATT_WRITE_RSP: u8 = 0x13;
/// ATT Handle Value Notification opcode (`0x1B`).
#[allow(dead_code)]
pub const ATT_HANDLE_VALUE_NTF: u8 = 0x1B;

/// ATT Error Code: Invalid Handle (`0x01`).
#[allow(dead_code)]
pub const ATT_ERR_INVALID_HANDLE: u8 = 0x01;
/// ATT Error Code: Read Not Permitted (`0x02`).
#[allow(dead_code)]
pub const ATT_ERR_READ_NOT_PERMITTED: u8 = 0x02;
/// ATT Error Code: Write Not Permitted (`0x03`).
#[allow(dead_code)]
pub const ATT_ERR_WRITE_NOT_PERMITTED: u8 = 0x03;
/// ATT Error Code: Invalid PDU (`0x04`).
#[allow(dead_code)]
pub const ATT_ERR_INVALID_PDU: u8 = 0x04;
/// ATT Error Code: Insufficient Authentication (`0x05`).
#[allow(dead_code)]
pub const ATT_ERR_INSUFFICIENT_AUTH: u8 = 0x05;
/// ATT Error Code: Invalid Attribute Value Length (`0x0D`).
#[allow(dead_code)]
pub const ATT_ERR_INVALID_VALUE_LEN: u8 = 0x0D;

/// GATT UUID: Primary Service Declaration (`0x2800`).
#[allow(dead_code)]
pub const GATT_UUID_PRIMARY_SERVICE: u16 = 0x2800;
/// GATT UUID: Characteristic Declaration (`0x2803`).
#[allow(dead_code)]
pub const GATT_UUID_CHARACTERISTIC: u16 = 0x2803;
/// GATT UUID: Client Characteristic Configuration Descriptor (`0x2902`).
#[allow(dead_code)]
pub const GATT_UUID_CCCD: u16 = 0x2902;
/// GATT Service UUID: Heart Rate (`0x180D`).
#[allow(dead_code)]
pub const GATT_SVC_HEART_RATE: u16 = 0x180D;
/// GATT Characteristic UUID: Heart Rate Measurement (`0x2A37`).
#[allow(dead_code)]
pub const GATT_CHAR_HEART_RATE_MEAS: u16 = 0x2A37;
/// GATT Characteristic UUID: Body Sensor Location (`0x2A38`).
#[allow(dead_code)]
pub const GATT_CHAR_BODY_SENSOR_LOC: u16 = 0x2A38;
/// GATT Service UUID: Battery Service (`0x180F`).
#[allow(dead_code)]
pub const GATT_SVC_BATTERY: u16 = 0x180F;
/// GATT Characteristic UUID: Battery Level (`0x2A19`).
#[allow(dead_code)]
pub const GATT_CHAR_BATTERY_LEVEL: u16 = 0x2A19;

/// Attribute permission bit: Readable.
#[allow(dead_code)]
pub const GATT_PERM_READ: u8 = 1 << 0;
/// Attribute permission bit: Writable.
#[allow(dead_code)]
pub const GATT_PERM_WRITE: u8 = 1 << 1;
/// Attribute permission bit: Notifiable.
#[allow(dead_code)]
pub const GATT_PERM_NOTIFY: u8 = 1 << 2;
/// Attribute permission bit: Authentication required for reads.
#[allow(dead_code)]
pub const GATT_PERM_AUTH_READ: u8 = 1 << 3;
/// Attribute permission bit: Authentication required for writes.
#[allow(dead_code)]
pub const GATT_PERM_AUTH_WRITE: u8 = 1 << 4;

/// Standard handle for Heart Rate Measurement value in [`GattDatabase::new_standard`].
#[allow(dead_code)]
pub const HANDLE_HRM_VALUE: u16 = 0x0003;
/// Standard handle for Heart Rate Measurement CCCD in [`GattDatabase::new_standard`].
#[allow(dead_code)]
pub const HANDLE_HRM_CCCD: u16 = 0x0004;
/// Standard handle for Body Sensor Location value in [`GattDatabase::new_standard`].
#[allow(dead_code)]
pub const HANDLE_BSL_VALUE: u16 = 0x0006;
/// Standard handle for Battery Level value in [`GattDatabase::new_standard`].
#[allow(dead_code)]
pub const HANDLE_BATTERY_VALUE: u16 = 0x0012;
/// Standard handle for Battery Level CCCD in [`GattDatabase::new_standard`].
#[allow(dead_code)]
pub const HANDLE_BATTERY_CCCD: u16 = 0x0013;

/// Errors returned by GATT database operations and ATT PDU codec.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GattError {
    InvalidPdu,
    MtuExceeded,
    InvalidHandle,
    DuplicateHandle,
    NotNotifiable,
    NotificationsDisabled,
    InvalidValue,
}

/// Decoded BLE ATT Protocol Data Unit.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttPdu {
    ErrorRsp {
        req_opcode: u8,
        handle: u16,
        err_code: u8,
    },
    ReadReq {
        handle: u16,
    },
    ReadRsp {
        value: Vec<u8>,
    },
    WriteReq {
        handle: u16,
        value: Vec<u8>,
    },
    WriteRsp,
    HandleValueNtf {
        handle: u16,
        value: Vec<u8>,
    },
}

/// Encodes an [`AttPdu`] into its wire-format byte representation, checking `mtu`.
#[allow(dead_code)]
pub fn encode_att_pdu(pdu: &AttPdu, mtu: usize) -> Result<Vec<u8>, GattError> {
    if mtu < 3 {
        return Err(GattError::MtuExceeded);
    }
    let out = match pdu {
        AttPdu::ErrorRsp {
            req_opcode,
            handle,
            err_code,
        } => {
            let h = handle.to_le_bytes();
            vec![ATT_ERROR_RSP, *req_opcode, h[0], h[1], *err_code]
        }
        AttPdu::ReadReq { handle } => {
            let h = handle.to_le_bytes();
            vec![ATT_READ_REQ, h[0], h[1]]
        }
        AttPdu::ReadRsp { value } => {
            let mut buf = Vec::with_capacity(1 + value.len());
            buf.push(ATT_READ_RSP);
            buf.extend_from_slice(value);
            buf
        }
        AttPdu::WriteReq { handle, value } => {
            let h = handle.to_le_bytes();
            let mut buf = Vec::with_capacity(3 + value.len());
            buf.push(ATT_WRITE_REQ);
            buf.extend_from_slice(&h);
            buf.extend_from_slice(value);
            buf
        }
        AttPdu::WriteRsp => vec![ATT_WRITE_RSP],
        AttPdu::HandleValueNtf { handle, value } => {
            let h = handle.to_le_bytes();
            let mut buf = Vec::with_capacity(3 + value.len());
            buf.push(ATT_HANDLE_VALUE_NTF);
            buf.extend_from_slice(&h);
            buf.extend_from_slice(value);
            buf
        }
    };
    if out.len() > mtu {
        return Err(GattError::MtuExceeded);
    }
    Ok(out)
}

/// Decodes a wire-format BLE ATT PDU into an [`AttPdu`].
#[allow(dead_code)]
pub fn decode_att_pdu(raw: &[u8]) -> Result<AttPdu, GattError> {
    if raw.is_empty() {
        return Err(GattError::InvalidPdu);
    }
    match raw[0] {
        ATT_ERROR_RSP => {
            if raw.len() != 5 {
                return Err(GattError::InvalidPdu);
            }
            Ok(AttPdu::ErrorRsp {
                req_opcode: raw[1],
                handle: u16::from_le_bytes([raw[2], raw[3]]),
                err_code: raw[4],
            })
        }
        ATT_READ_REQ => {
            if raw.len() != 3 {
                return Err(GattError::InvalidPdu);
            }
            Ok(AttPdu::ReadReq {
                handle: u16::from_le_bytes([raw[1], raw[2]]),
            })
        }
        ATT_READ_RSP => Ok(AttPdu::ReadRsp {
            value: raw[1..].to_vec(),
        }),
        ATT_WRITE_REQ => {
            if raw.len() < 3 {
                return Err(GattError::InvalidPdu);
            }
            Ok(AttPdu::WriteReq {
                handle: u16::from_le_bytes([raw[1], raw[2]]),
                value: raw[3..].to_vec(),
            })
        }
        ATT_WRITE_RSP => {
            if raw.len() != 1 {
                return Err(GattError::InvalidPdu);
            }
            Ok(AttPdu::WriteRsp)
        }
        ATT_HANDLE_VALUE_NTF => {
            if raw.len() < 3 {
                return Err(GattError::InvalidPdu);
            }
            Ok(AttPdu::HandleValueNtf {
                handle: u16::from_le_bytes([raw[1], raw[2]]),
                value: raw[3..].to_vec(),
            })
        }
        _ => Err(GattError::InvalidPdu),
    }
}

/// Decodes a Bluetooth Heart Rate Measurement (`0x2A37`) payload into beats per minute.
#[allow(dead_code)]
pub fn decode_heart_rate_ntf(value: &[u8]) -> Option<u16> {
    if value.len() < 2 {
        return None;
    }
    let flags = value[0];
    if (flags & 0x01) == 0 {
        Some(value[1] as u16)
    } else if value.len() >= 3 {
        Some(u16::from_le_bytes([value[1], value[2]]))
    } else {
        None
    }
}

/// Decodes a Bluetooth Battery Level (`0x2A19`) payload (`0..=100` percent).
#[allow(dead_code)]
pub fn decode_battery_level(value: &[u8]) -> Option<u8> {
    if value.len() != 1 || value[0] > 100 {
        return None;
    }
    Some(value[0])
}

#[derive(Clone, Debug)]
struct GattAttr {
    handle: u16,
    uuid: u16,
    permissions: u8,
    cccd_handle: Option<u16>,
    value: Vec<u8>,
}

/// BLE GATT attribute database supporting Read/Write requests and CCCD-gated notifications.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct GattDatabase {
    attrs: Vec<GattAttr>,
}

impl Default for GattDatabase {
    fn default() -> Self {
        Self::new_standard()
    }
}

impl GattDatabase {
    /// Creates an empty GATT database.
    #[allow(dead_code)]
    pub const fn new_empty() -> Self {
        Self { attrs: Vec::new() }
    }

    /// Creates a GATT database pre-populated with Heart Rate (`0x180D`) and Battery (`0x180F`) services.
    #[allow(dead_code)]
    pub fn new_standard() -> Self {
        let mut db = Self::new_empty();
        // Heart Rate Service (0x180D)
        let _ = db.add_attr(
            0x0001,
            GATT_UUID_PRIMARY_SERVICE,
            GATT_PERM_READ,
            None,
            GATT_SVC_HEART_RATE.to_le_bytes().to_vec(),
        );
        let _ = db.add_attr(
            0x0002,
            GATT_UUID_CHARACTERISTIC,
            GATT_PERM_READ,
            None,
            vec![0x10, 0x03, 0x00, 0x37, 0x2A],
        );
        let _ = db.add_attr(
            HANDLE_HRM_VALUE,
            GATT_CHAR_HEART_RATE_MEAS,
            GATT_PERM_NOTIFY,
            Some(HANDLE_HRM_CCCD),
            vec![0x00, 72],
        );
        let _ = db.add_attr(
            HANDLE_HRM_CCCD,
            GATT_UUID_CCCD,
            GATT_PERM_READ | GATT_PERM_WRITE,
            None,
            vec![0x00, 0x00],
        );
        let _ = db.add_attr(
            0x0005,
            GATT_UUID_CHARACTERISTIC,
            GATT_PERM_READ,
            None,
            vec![0x02, 0x06, 0x00, 0x38, 0x2A],
        );
        // Body Sensor Location: 0x02 = Wrist
        let _ = db.add_attr(
            HANDLE_BSL_VALUE,
            GATT_CHAR_BODY_SENSOR_LOC,
            GATT_PERM_READ,
            None,
            vec![0x02],
        );

        // Battery Service (0x180F)
        let _ = db.add_attr(
            0x0010,
            GATT_UUID_PRIMARY_SERVICE,
            GATT_PERM_READ,
            None,
            GATT_SVC_BATTERY.to_le_bytes().to_vec(),
        );
        let _ = db.add_attr(
            0x0011,
            GATT_UUID_CHARACTERISTIC,
            GATT_PERM_READ,
            None,
            vec![0x12, 0x12, 0x00, 0x19, 0x2A],
        );
        let _ = db.add_attr(
            HANDLE_BATTERY_VALUE,
            GATT_CHAR_BATTERY_LEVEL,
            GATT_PERM_READ | GATT_PERM_NOTIFY,
            Some(HANDLE_BATTERY_CCCD),
            vec![100],
        );
        let _ = db.add_attr(
            HANDLE_BATTERY_CCCD,
            GATT_UUID_CCCD,
            GATT_PERM_READ | GATT_PERM_WRITE,
            None,
            vec![0x00, 0x00],
        );
        db
    }

    /// Inserts an attribute into the database, rejecting zero or duplicate handles.
    #[allow(dead_code)]
    pub fn add_attr(
        &mut self,
        handle: u16,
        uuid: u16,
        permissions: u8,
        cccd_handle: Option<u16>,
        value: Vec<u8>,
    ) -> Result<(), GattError> {
        if handle == 0 {
            return Err(GattError::InvalidHandle);
        }
        if self.attrs.iter().any(|a| a.handle == handle) {
            return Err(GattError::DuplicateHandle);
        }
        self.attrs.push(GattAttr {
            handle,
            uuid,
            permissions,
            cccd_handle,
            value,
        });
        Ok(())
    }

    /// Processes an incoming wire-format ATT request PDU and returns the wire-format response PDU.
    #[allow(dead_code)]
    pub fn handle_pdu(&mut self, raw_req: &[u8], authenticated: bool, mtu: usize) -> Vec<u8> {
        let req_opcode = raw_req.first().copied().unwrap_or(0);
        let pdu = match decode_att_pdu(raw_req) {
            Ok(p) => p,
            Err(_) => {
                return Self::encode_err_fallback(req_opcode, 0, ATT_ERR_INVALID_PDU);
            }
        };

        let rsp = match pdu {
            AttPdu::ReadReq { handle } => self.process_read(handle, authenticated, mtu),
            AttPdu::WriteReq { handle, value } => self.process_write(handle, value, authenticated),
            _ => AttPdu::ErrorRsp {
                req_opcode,
                handle: 0,
                err_code: ATT_ERR_INVALID_PDU,
            },
        };

        encode_att_pdu(&rsp, mtu)
            .unwrap_or_else(|_| Self::encode_err_fallback(req_opcode, 0, ATT_ERR_INVALID_VALUE_LEN))
    }

    fn process_read(&self, handle: u16, authenticated: bool, mtu: usize) -> AttPdu {
        let Some(attr) = self.attrs.iter().find(|a| a.handle == handle) else {
            return AttPdu::ErrorRsp {
                req_opcode: ATT_READ_REQ,
                handle,
                err_code: ATT_ERR_INVALID_HANDLE,
            };
        };
        if (attr.permissions & GATT_PERM_READ) == 0 {
            return AttPdu::ErrorRsp {
                req_opcode: ATT_READ_REQ,
                handle,
                err_code: ATT_ERR_READ_NOT_PERMITTED,
            };
        }
        if (attr.permissions & GATT_PERM_AUTH_READ) != 0 && !authenticated {
            return AttPdu::ErrorRsp {
                req_opcode: ATT_READ_REQ,
                handle,
                err_code: ATT_ERR_INSUFFICIENT_AUTH,
            };
        }
        let max_val = mtu.saturating_sub(1);
        let end = attr.value.len().min(max_val);
        AttPdu::ReadRsp {
            value: attr.value[..end].to_vec(),
        }
    }

    fn process_write(&mut self, handle: u16, value: Vec<u8>, authenticated: bool) -> AttPdu {
        let Some(idx) = self.attrs.iter().position(|a| a.handle == handle) else {
            return AttPdu::ErrorRsp {
                req_opcode: ATT_WRITE_REQ,
                handle,
                err_code: ATT_ERR_INVALID_HANDLE,
            };
        };
        let perms = self.attrs[idx].permissions;
        let uuid = self.attrs[idx].uuid;
        if (perms & GATT_PERM_WRITE) == 0 {
            return AttPdu::ErrorRsp {
                req_opcode: ATT_WRITE_REQ,
                handle,
                err_code: ATT_ERR_WRITE_NOT_PERMITTED,
            };
        }
        if (perms & GATT_PERM_AUTH_WRITE) != 0 && !authenticated {
            return AttPdu::ErrorRsp {
                req_opcode: ATT_WRITE_REQ,
                handle,
                err_code: ATT_ERR_INSUFFICIENT_AUTH,
            };
        }
        if uuid == GATT_UUID_CCCD {
            if value.len() != 2 || u16::from_le_bytes([value[0], value[1]]) > 0x0003 {
                return AttPdu::ErrorRsp {
                    req_opcode: ATT_WRITE_REQ,
                    handle,
                    err_code: ATT_ERR_INVALID_VALUE_LEN,
                };
            }
        } else if uuid == GATT_CHAR_BATTERY_LEVEL && decode_battery_level(&value).is_none() {
            return AttPdu::ErrorRsp {
                req_opcode: ATT_WRITE_REQ,
                handle,
                err_code: ATT_ERR_INVALID_VALUE_LEN,
            };
        }

        self.attrs[idx].value = value;
        AttPdu::WriteRsp
    }

    /// Updates a notifiable characteristic and emits an encoded `ATT_HANDLE_VALUE_NTF (0x1B)` PDU
    /// if the linked CCCD has notifications enabled (`bit 0`).
    #[allow(dead_code)]
    pub fn notify_value(
        &mut self,
        handle: u16,
        value: &[u8],
        mtu: usize,
    ) -> Result<Vec<u8>, GattError> {
        let Some(idx) = self.attrs.iter().position(|a| a.handle == handle) else {
            return Err(GattError::InvalidHandle);
        };
        let perms = self.attrs[idx].permissions;
        let uuid = self.attrs[idx].uuid;
        let cccd = self.attrs[idx].cccd_handle;
        if (perms & GATT_PERM_NOTIFY) == 0 {
            return Err(GattError::NotNotifiable);
        }
        if let Some(cccd_handle) = cccd {
            let enabled = self
                .attrs
                .iter()
                .find(|a| a.handle == cccd_handle)
                .map(|a| a.value.len() >= 2 && (a.value[0] & 0x01) != 0)
                .unwrap_or(false);
            if !enabled {
                return Err(GattError::NotificationsDisabled);
            }
        } else {
            return Err(GattError::NotificationsDisabled);
        }

        if uuid == GATT_CHAR_BATTERY_LEVEL && decode_battery_level(value).is_none() {
            return Err(GattError::InvalidValue);
        }
        if uuid == GATT_CHAR_HEART_RATE_MEAS && decode_heart_rate_ntf(value).is_none() {
            return Err(GattError::InvalidValue);
        }

        let pdu = encode_att_pdu(
            &AttPdu::HandleValueNtf {
                handle,
                value: value.to_vec(),
            },
            mtu,
        )?;
        self.attrs[idx].value = value.to_vec();
        Ok(pdu)
    }

    fn encode_err_fallback(req_opcode: u8, handle: u16, err_code: u8) -> Vec<u8> {
        let h = handle.to_le_bytes();
        vec![ATT_ERROR_RSP, req_opcode, h[0], h[1], err_code]
    }
}

/// Supported international USB HID keyboard layouts.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeymapLayout {
    UsQwerty,
    UkIso,
    DeQwertz,
    JpJis,
    Dvorak,
}

/// USB HID Consumer Control Usage Page (`0x0C`).
#[allow(dead_code)]
pub const HID_USAGE_PAGE_CONSUMER: u16 = 0x000C;

/// Decoded HID Consumer Control key events.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsumerKey {
    PlayPause,
    VolumeUp,
    VolumeDown,
    Mute,
    BrightnessUp,
    BrightnessDown,
}

/// Decodes a USB HID Consumer Page (`0x0C`) usage ID into a [`ConsumerKey`].
#[allow(dead_code)]
pub const fn decode_consumer_usage(usage_page: u16, usage_id: u16) -> Option<ConsumerKey> {
    if usage_page != HID_USAGE_PAGE_CONSUMER {
        return None;
    }
    match usage_id {
        0x00CD => Some(ConsumerKey::PlayPause),
        0x00E9 => Some(ConsumerKey::VolumeUp),
        0x00EA => Some(ConsumerKey::VolumeDown),
        0x00E2 => Some(ConsumerKey::Mute),
        0x006F => Some(ConsumerKey::BrightnessUp),
        0x0070 => Some(ConsumerKey::BrightnessDown),
        _ => None,
    }
}

const US_LETTERS: [char; 26] = [
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's',
    't', 'u', 'v', 'w', 'x', 'y', 'z',
];

const DVORAK_LETTERS: [char; 26] = [
    'a', 'x', 'j', 'e', '.', 'u', 'i', 'd', 'c', 'h', 't', 'n', 'm', 'b', 'r', 'l', '\'', 'p', 'o',
    'y', 'g', 'k', ',', 'q', 'f', ';',
];

const DVORAK_LETTERS_SHIFT: [char; 26] = [
    'A', 'X', 'J', 'E', '>', 'U', 'I', 'D', 'C', 'H', 'T', 'N', 'M', 'B', 'R', 'L', '"', 'P', 'O',
    'Y', 'G', 'K', '<', 'Q', 'F', ':',
];

/// Decodes a USB HID Keyboard Page (`0x07`) usage ID into a Unicode scalar according to `layout`.
#[allow(dead_code)]
pub fn decode_hid_key(
    layout: KeymapLayout,
    usage_id: u8,
    shift: bool,
    alt_gr: bool,
) -> Option<char> {
    // Common control / whitespace keys
    match usage_id {
        0x28 => return Some('\n'),
        0x2A => return Some('\x08'),
        0x2B => return Some('\t'),
        0x2C => return Some(' '),
        _ => {}
    }

    // AltGr overrides for ISO European layouts
    if alt_gr {
        match layout {
            KeymapLayout::UkIso => match usage_id {
                0x21 => return Some('\u{20AC}'), // €
                _ => {}
            },
            KeymapLayout::DeQwertz => match usage_id {
                0x08 => return Some('\u{20AC}'), // €
                0x14 => return Some('@'),
                0x24 => return Some('{'),
                0x25 => return Some('['),
                0x26 => return Some(']'),
                0x27 => return Some('}'),
                0x2D => return Some('\\'),
                _ => {}
            },
            _ => {}
        }
    }

    // Letters A..=Z (HID usages 0x04..=0x1D)
    if (0x04..=0x1D).contains(&usage_id) {
        let idx = (usage_id - 0x04) as usize;
        return match layout {
            KeymapLayout::Dvorak => Some(if shift {
                DVORAK_LETTERS_SHIFT[idx]
            } else {
                DVORAK_LETTERS[idx]
            }),
            KeymapLayout::DeQwertz => {
                let ch = match usage_id {
                    0x1C => 'z',
                    0x1D => 'y',
                    _ => US_LETTERS[idx],
                };
                Some(if shift { ch.to_ascii_uppercase() } else { ch })
            }
            _ => {
                let ch = US_LETTERS[idx];
                Some(if shift { ch.to_ascii_uppercase() } else { ch })
            }
        };
    }

    // Number row 1..=0 (HID usages 0x1E..=0x27)
    if (0x1E..=0x27).contains(&usage_id) {
        let idx = (usage_id - 0x1E) as usize;
        const DIGITS: [char; 10] = ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'];
        if !shift {
            return Some(DIGITS[idx]);
        }
        let shifted = match layout {
            KeymapLayout::UsQwerty | KeymapLayout::Dvorak => {
                ['!', '@', '#', '$', '%', '^', '&', '*', '(', ')'][idx]
            }
            KeymapLayout::UkIso => ['!', '"', '\u{00A3}', '$', '%', '^', '&', '*', '(', ')'][idx],
            KeymapLayout::DeQwertz => ['!', '"', '\u{00A7}', '$', '%', '&', '/', '(', ')', '='][idx],
            KeymapLayout::JpJis => ['!', '"', '#', '$', '%', '&', '\'', '(', ')', '~'][idx],
        };
        return Some(shifted);
    }

    // Punctuation & region-specific keys
    match (layout, usage_id, shift) {
        // US QWERTY
        (KeymapLayout::UsQwerty, 0x2D, false) => Some('-'),
        (KeymapLayout::UsQwerty, 0x2D, true) => Some('_'),
        (KeymapLayout::UsQwerty, 0x2E, false) => Some('='),
        (KeymapLayout::UsQwerty, 0x2E, true) => Some('+'),
        (KeymapLayout::UsQwerty, 0x2F, false) => Some('['),
        (KeymapLayout::UsQwerty, 0x2F, true) => Some('{'),
        (KeymapLayout::UsQwerty, 0x30, false) => Some(']'),
        (KeymapLayout::UsQwerty, 0x30, true) => Some('}'),
        (KeymapLayout::UsQwerty, 0x31, false) => Some('\\'),
        (KeymapLayout::UsQwerty, 0x31, true) => Some('|'),
        (KeymapLayout::UsQwerty, 0x33, false) => Some(';'),
        (KeymapLayout::UsQwerty, 0x33, true) => Some(':'),
        (KeymapLayout::UsQwerty, 0x34, false) => Some('\''),
        (KeymapLayout::UsQwerty, 0x34, true) => Some('"'),
        (KeymapLayout::UsQwerty, 0x35, false) => Some('`'),
        (KeymapLayout::UsQwerty, 0x35, true) => Some('~'),
        (KeymapLayout::UsQwerty, 0x36, false) => Some(','),
        (KeymapLayout::UsQwerty, 0x36, true) => Some('<'),
        (KeymapLayout::UsQwerty, 0x37, false) => Some('.'),
        (KeymapLayout::UsQwerty, 0x37, true) => Some('>'),
        (KeymapLayout::UsQwerty, 0x38, false) => Some('/'),
        (KeymapLayout::UsQwerty, 0x38, true) => Some('?'),

        // UK ISO
        (KeymapLayout::UkIso, 0x2D, false) => Some('-'),
        (KeymapLayout::UkIso, 0x2D, true) => Some('_'),
        (KeymapLayout::UkIso, 0x2E, false) => Some('='),
        (KeymapLayout::UkIso, 0x2E, true) => Some('+'),
        (KeymapLayout::UkIso, 0x2F, false) => Some('['),
        (KeymapLayout::UkIso, 0x2F, true) => Some('{'),
        (KeymapLayout::UkIso, 0x30, false) => Some(']'),
        (KeymapLayout::UkIso, 0x30, true) => Some('}'),
        (KeymapLayout::UkIso, 0x32, false) => Some('#'),
        (KeymapLayout::UkIso, 0x32, true) => Some('~'),
        (KeymapLayout::UkIso, 0x33, false) => Some(';'),
        (KeymapLayout::UkIso, 0x33, true) => Some(':'),
        (KeymapLayout::UkIso, 0x34, false) => Some('\''),
        (KeymapLayout::UkIso, 0x34, true) => Some('@'),
        (KeymapLayout::UkIso, 0x36, false) => Some(','),
        (KeymapLayout::UkIso, 0x36, true) => Some('<'),
        (KeymapLayout::UkIso, 0x37, false) => Some('.'),
        (KeymapLayout::UkIso, 0x37, true) => Some('>'),
        (KeymapLayout::UkIso, 0x38, false) => Some('/'),
        (KeymapLayout::UkIso, 0x38, true) => Some('?'),
        (KeymapLayout::UkIso, 0x64, false) => Some('\\'),
        (KeymapLayout::UkIso, 0x64, true) => Some('|'),

        // DE QWERTZ
        (KeymapLayout::DeQwertz, 0x2D, false) => Some('\u{00DF}'), // ß
        (KeymapLayout::DeQwertz, 0x2D, true) => Some('?'),
        (KeymapLayout::DeQwertz, 0x2F, false) => Some('\u{00FC}'), // ü
        (KeymapLayout::DeQwertz, 0x2F, true) => Some('\u{00DC}'),  // Ü
        (KeymapLayout::DeQwertz, 0x30, false) => Some('+'),
        (KeymapLayout::DeQwertz, 0x30, true) => Some('*'),
        (KeymapLayout::DeQwertz, 0x32, false) => Some('#'),
        (KeymapLayout::DeQwertz, 0x32, true) => Some('\''),
        (KeymapLayout::DeQwertz, 0x33, false) => Some('\u{00F6}'), // ö
        (KeymapLayout::DeQwertz, 0x33, true) => Some('\u{00D6}'),  // Ö
        (KeymapLayout::DeQwertz, 0x34, false) => Some('\u{00E4}'), // ä
        (KeymapLayout::DeQwertz, 0x34, true) => Some('\u{00C4}'),  // Ä
        (KeymapLayout::DeQwertz, 0x36, false) => Some(','),
        (KeymapLayout::DeQwertz, 0x36, true) => Some(';'),
        (KeymapLayout::DeQwertz, 0x37, false) => Some('.'),
        (KeymapLayout::DeQwertz, 0x37, true) => Some(':'),
        (KeymapLayout::DeQwertz, 0x38, false) => Some('-'),
        (KeymapLayout::DeQwertz, 0x38, true) => Some('_'),
        (KeymapLayout::DeQwertz, 0x64, false) => Some('<'),
        (KeymapLayout::DeQwertz, 0x64, true) => Some('>'),

        // JP JIS (109-key)
        (KeymapLayout::JpJis, 0x2D, false) => Some('-'),
        (KeymapLayout::JpJis, 0x2D, true) => Some('='),
        (KeymapLayout::JpJis, 0x2E, false) => Some('^'),
        (KeymapLayout::JpJis, 0x2E, true) => Some('~'),
        (KeymapLayout::JpJis, 0x2F, false) => Some('@'),
        (KeymapLayout::JpJis, 0x2F, true) => Some('`'),
        (KeymapLayout::JpJis, 0x30, false) => Some('['),
        (KeymapLayout::JpJis, 0x30, true) => Some('{'),
        (KeymapLayout::JpJis, 0x32, false) => Some(']'),
        (KeymapLayout::JpJis, 0x32, true) => Some('}'),
        (KeymapLayout::JpJis, 0x33, false) => Some(';'),
        (KeymapLayout::JpJis, 0x33, true) => Some('+'),
        (KeymapLayout::JpJis, 0x34, false) => Some(':'),
        (KeymapLayout::JpJis, 0x34, true) => Some('*'),
        (KeymapLayout::JpJis, 0x36, false) => Some(','),
        (KeymapLayout::JpJis, 0x36, true) => Some('<'),
        (KeymapLayout::JpJis, 0x37, false) => Some('.'),
        (KeymapLayout::JpJis, 0x37, true) => Some('>'),
        (KeymapLayout::JpJis, 0x38, false) => Some('/'),
        (KeymapLayout::JpJis, 0x38, true) => Some('?'),
        (KeymapLayout::JpJis, 0x87, false) => Some('\\'),
        (KeymapLayout::JpJis, 0x87, true) => Some('_'),
        (KeymapLayout::JpJis, 0x89, false) => Some('\u{00A5}'), // ¥
        (KeymapLayout::JpJis, 0x89, true) => Some('|'),

        // Dvorak punctuation remaps
        (KeymapLayout::Dvorak, 0x2D, false) => Some('['),
        (KeymapLayout::Dvorak, 0x2D, true) => Some('{'),
        (KeymapLayout::Dvorak, 0x2E, false) => Some(']'),
        (KeymapLayout::Dvorak, 0x2E, true) => Some('}'),
        (KeymapLayout::Dvorak, 0x2F, false) => Some('/'),
        (KeymapLayout::Dvorak, 0x2F, true) => Some('?'),
        (KeymapLayout::Dvorak, 0x30, false) => Some('='),
        (KeymapLayout::Dvorak, 0x30, true) => Some('+'),
        (KeymapLayout::Dvorak, 0x31, false) => Some('\\'),
        (KeymapLayout::Dvorak, 0x31, true) => Some('|'),
        (KeymapLayout::Dvorak, 0x33, false) => Some('s'),
        (KeymapLayout::Dvorak, 0x33, true) => Some('S'),
        (KeymapLayout::Dvorak, 0x34, false) => Some('-'),
        (KeymapLayout::Dvorak, 0x34, true) => Some('_'),
        (KeymapLayout::Dvorak, 0x36, false) => Some('w'),
        (KeymapLayout::Dvorak, 0x36, true) => Some('W'),
        (KeymapLayout::Dvorak, 0x37, false) => Some('v'),
        (KeymapLayout::Dvorak, 0x37, true) => Some('V'),
        (KeymapLayout::Dvorak, 0x38, false) => Some('z'),
        (KeymapLayout::Dvorak, 0x38, true) => Some('Z'),
        _ => None,
    }
}

// ============================================================================
// 4. NVMe Multi-Namespace (NSID 1..=16) & S.M.A.R.T. Health Log (LID 0x02)
// ============================================================================

/// NVMe Log Page ID for S.M.A.R.T. / Health Information (`0x02`).
#[allow(dead_code)]
pub const NVME_LOG_SMART_HEALTH: u8 = 0x02;
/// Canonical byte length of an NVMe S.M.A.R.T. / Health Information Log (`512`).
#[allow(dead_code)]
pub const NVME_SMART_LOG_BYTES: usize = 512;
/// NVMe Admin opcode for Get Log Page (`0x02`).
#[allow(dead_code)]
pub const NVME_ADMIN_GET_LOG_PAGE: u8 = 0x02;
/// Minimum valid multi-namespace identifier (`1`).
#[allow(dead_code)]
pub const NVME_MIN_NSID: u32 = 1;
/// Maximum valid multi-namespace identifier (`16`).
#[allow(dead_code)]
pub const NVME_MAX_NSID: u32 = 16;
/// Maximum number of active namespaces managed by [`NvmeNamespaceRouter`].
#[allow(dead_code)]
pub const NVME_MAX_NAMESPACES: usize = 16;
/// Bytes represented by one NVMe data unit (`1000 * 512 = 512_000`).
#[allow(dead_code)]
pub const NVME_DATA_UNIT_BYTES: u128 = 512_000;

/// Errors returned by NVMe SMART log parsing and multi-namespace LBA routing.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NvmeError {
    InvalidLogLength,
    InvalidTemperature,
    InvalidPercentage,
    InvalidNsid,
    DuplicateNamespace,
    NamespaceNotFound,
    NamespaceOverlap,
    InvalidGeometry,
    InvalidLbaCount,
    LbaOutOfRange,
    ReadOnlyNamespace,
}

/// Decoded 512-byte NVMe S.M.A.R.T. / Health Information Log (`LID 0x02`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NvmeSmartLog {
    pub critical_warning: u8,
    pub temperature_kelvin: u16,
    pub temperature_celsius: i32,
    pub avail_spare_pct: u8,
    pub avail_spare_threshold_pct: u8,
    pub percentage_used: u8,
    pub data_units_read: u128,
    pub data_units_written: u128,
    pub power_cycles: u128,
    pub power_on_hours: u128,
    pub media_errors: u128,
    pub error_log_entries: u128,
}

impl NvmeSmartLog {
    /// Builds NVMe Admin `Get Log Page` `CDW10` for the 512-byte S.M.A.R.T. Health Log (`LID 0x02`).
    #[allow(dead_code)]
    pub const fn build_get_log_cdw10() -> u32 {
        let numdl = ((NVME_SMART_LOG_BYTES / 4) - 1) as u32;
        (numdl << 16) | (NVME_LOG_SMART_HEALTH as u32)
    }

    /// Converts Kelvin temperature to whole degrees Celsius using integer subtraction (`K - 273`).
    #[allow(dead_code)]
    pub const fn kelvin_to_celsius(kelvin: u16) -> i32 {
        (kelvin as i32) - 273
    }

    /// Parses a 512-byte little-endian NVMe S.M.A.R.T. / Health Information Log.
    #[allow(dead_code)]
    pub fn parse(raw: &[u8]) -> Result<Self, NvmeError> {
        if raw.len() != NVME_SMART_LOG_BYTES {
            return Err(NvmeError::InvalidLogLength);
        }
        let critical_warning = raw[0];
        let temperature_kelvin = u16::from_le_bytes([raw[1], raw[2]]);
        if temperature_kelvin == 0 {
            return Err(NvmeError::InvalidTemperature);
        }
        let avail_spare_pct = raw[3];
        let avail_spare_threshold_pct = raw[4];
        if avail_spare_pct > 100 || avail_spare_threshold_pct > 100 {
            return Err(NvmeError::InvalidPercentage);
        }
        let percentage_used = raw[5];

        let le128 = |off: usize| -> u128 {
            let mut buf = [0u8; 16];
            buf.copy_from_slice(&raw[off..off + 16]);
            u128::from_le_bytes(buf)
        };

        Ok(Self {
            critical_warning,
            temperature_kelvin,
            temperature_celsius: Self::kelvin_to_celsius(temperature_kelvin),
            avail_spare_pct,
            avail_spare_threshold_pct,
            percentage_used,
            data_units_read: le128(32),
            data_units_written: le128(48),
            power_cycles: le128(112),
            power_on_hours: le128(128),
            media_errors: le128(160),
            error_log_entries: le128(176),
        })
    }

    /// Returns `true` if no critical warnings, spare below threshold, media errors, or end-of-life wear exist.
    #[allow(dead_code)]
    pub const fn is_healthy(&self) -> bool {
        self.critical_warning == 0
            && self.avail_spare_pct >= self.avail_spare_threshold_pct
            && self.media_errors == 0
            && self.percentage_used < 100
    }

    /// Total bytes read reported by `data_units_read` (`512,000` bytes per unit).
    #[allow(dead_code)]
    pub const fn bytes_read(&self) -> u128 {
        self.data_units_read.saturating_mul(NVME_DATA_UNIT_BYTES)
    }

    /// Total bytes written reported by `data_units_written` (`512,000` bytes per unit).
    #[allow(dead_code)]
    pub const fn bytes_written(&self) -> u128 {
        self.data_units_written.saturating_mul(NVME_DATA_UNIT_BYTES)
    }
}

/// Geometry and access policy for one NVMe namespace (`NSID 1..=16`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NvmeNamespaceDesc {
    pub nsid: u32,
    pub total_lbas: u64,
    pub lba_bytes: u32,
    pub physical_base_lba: u64,
    pub read_only: bool,
}

/// Result of routing a namespace-relative LBA request to physical backing storage.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NvmeRoutedIo {
    pub nsid: u32,
    pub physical_lba: u64,
    pub lba_count: u32,
    pub byte_len: u64,
    pub is_write: bool,
}

/// Zero-heap router managing up to 16 non-overlapping NVMe namespaces (`NSID 1..=16`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct NvmeNamespaceRouter {
    slots: [Option<NvmeNamespaceDesc>; NVME_MAX_NAMESPACES],
}

impl Default for NvmeNamespaceRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl NvmeNamespaceRouter {
    /// Creates an empty multi-namespace LBA router.
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            slots: [None; NVME_MAX_NAMESPACES],
        }
    }

    /// Registers a namespace (`NSID 1..=16`), validating geometry and non-overlapping physical LBAs.
    #[allow(dead_code)]
    pub fn register_namespace(&mut self, desc: NvmeNamespaceDesc) -> Result<(), NvmeError> {
        if desc.nsid < NVME_MIN_NSID || desc.nsid > NVME_MAX_NSID {
            return Err(NvmeError::InvalidNsid);
        }
        let valid_lba_bytes =
            desc.lba_bytes.is_power_of_two() && desc.lba_bytes >= 512 && desc.lba_bytes <= 4096;
        if desc.total_lbas == 0 || !valid_lba_bytes {
            return Err(NvmeError::InvalidGeometry);
        }
        let new_end = desc
            .physical_base_lba
            .checked_add(desc.total_lbas)
            .ok_or(NvmeError::InvalidGeometry)?;

        let idx = (desc.nsid - NVME_MIN_NSID) as usize;
        if self.slots[idx].is_some() {
            return Err(NvmeError::DuplicateNamespace);
        }
        for existing in self.slots.iter().flatten() {
            let ex_end = existing.physical_base_lba + existing.total_lbas;
            if desc.physical_base_lba < ex_end && existing.physical_base_lba < new_end {
                return Err(NvmeError::NamespaceOverlap);
            }
        }
        self.slots[idx] = Some(desc);
        Ok(())
    }

    /// Removes a previously registered namespace.
    #[allow(dead_code)]
    pub fn unregister_namespace(&mut self, nsid: u32) -> Result<(), NvmeError> {
        if nsid < NVME_MIN_NSID || nsid > NVME_MAX_NSID {
            return Err(NvmeError::InvalidNsid);
        }
        let idx = (nsid - NVME_MIN_NSID) as usize;
        if self.slots[idx].take().is_none() {
            return Err(NvmeError::NamespaceNotFound);
        }
        Ok(())
    }

    /// Routes a namespace-relative LBA read or write to its physical backing LBA slice.
    #[allow(dead_code)]
    pub fn route_io(
        &self,
        nsid: u32,
        start_lba: u64,
        lba_count: u32,
        is_write: bool,
    ) -> Result<NvmeRoutedIo, NvmeError> {
        if nsid < NVME_MIN_NSID || nsid > NVME_MAX_NSID {
            return Err(NvmeError::InvalidNsid);
        }
        if lba_count == 0 {
            return Err(NvmeError::InvalidLbaCount);
        }
        let idx = (nsid - NVME_MIN_NSID) as usize;
        let desc = self.slots[idx].ok_or(NvmeError::NamespaceNotFound)?;
        if is_write && desc.read_only {
            return Err(NvmeError::ReadOnlyNamespace);
        }
        let end_lba = start_lba
            .checked_add(lba_count as u64)
            .ok_or(NvmeError::LbaOutOfRange)?;
        if end_lba > desc.total_lbas {
            return Err(NvmeError::LbaOutOfRange);
        }
        let physical_lba = desc
            .physical_base_lba
            .checked_add(start_lba)
            .ok_or(NvmeError::LbaOutOfRange)?;
        let byte_len = (lba_count as u64) * (desc.lba_bytes as u64);
        Ok(NvmeRoutedIo {
            nsid,
            physical_lba,
            lba_count,
            byte_len,
            is_write,
        })
    }

    /// Returns the number of currently registered namespaces.
    #[allow(dead_code)]
    pub fn active_count(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }
}

// ============================================================================
// Self-Test
// ============================================================================

fn selftest_uac2() -> bool {
    let descriptors: [u8; 48] = [
        // Standard AC Interface Descriptor (subclass 0x01)
        9, 0x04, 0, 0, 0, USB_CLASS_AUDIO, UAC2_SUBCLASS_AUDIOCONTROL, UAC2_PROTOCOL_V2, 0,
        // UAC2 AC Header (bcdADC 0x0200, Desktop Speaker category 0x01)
        9, UAC2_DESC_CS_INTERFACE, UAC2_AC_HEADER, 0x00, 0x02, 0x01, 17, 0, 0,
        // UAC2 AC Clock Source (id=0x10, internal programmable)
        8, UAC2_DESC_CS_INTERFACE, UAC2_AC_CLOCK_SOURCE, 0x10, 0x03, 0x03, 0x00, 0x00,
        // UAC2 AS General (link=0x01, Type I PCM, 2 ch, FL|FR)
        16, UAC2_DESC_CS_INTERFACE, UAC2_AS_GENERAL, 0x01, 0x00, UAC2_FORMAT_TYPE_I, 0x01, 0x00,
        0x00, 0x00, 2, 0x03, 0x00, 0x00, 0x00, 0x00,
        // UAC2 AS Format Type I (subslot=3, 24-bit PCM)
        6, UAC2_DESC_CS_INTERFACE, UAC2_AS_FORMAT_TYPE, UAC2_FORMAT_TYPE_I, 3, 24,
    ];
    let mut patched = descriptors.to_vec();
    // Insert standard AS Interface Descriptor right before AS General (offset 26)
    let as_iface = [
        9, 0x04, 1, 1, 1, USB_CLASS_AUDIO, UAC2_SUBCLASS_AUDIOSTREAMING, UAC2_PROTOCOL_V2, 0,
    ];
    patched.splice(26..26, as_iface);

    let cfg96 = match Uac2StreamConfig::parse_descriptors(&patched, UAC2_RATE_96KHZ) {
        Ok(c) => c,
        Err(_) => return false,
    };
    if cfg96.clock_source.clock_id != 0x10
        || cfg96.bit_depth != 24
        || cfg96.subslot_bytes != 3
        || cfg96.channels != 2
        || cfg96.bytes_per_frame() != 6
        || cfg96.bytes_per_ms() != 576
        || !cfg96.has_programmable_clock()
    {
        return false;
    }

    // 16-bit / 48 kHz descriptor variant
    let mut patched16 = patched.clone();
    let last = patched16.len();
    patched16[last - 2] = 2;
    patched16[last - 1] = 16;
    let cfg48 = match Uac2StreamConfig::parse_descriptors(&patched16, UAC2_RATE_48KHZ) {
        Ok(c) => c,
        Err(_) => return false,
    };
    if cfg48.bytes_per_frame() != 4 || cfg48.bytes_per_ms() != 192 {
        return false;
    }

    // Negative rejections
    if Uac2StreamConfig::parse_descriptors(&patched, 44_100) != Err(Uac2Error::UnsupportedSampleRate)
    {
        return false;
    }
    let mut bad_depth = patched.clone();
    bad_depth[last - 1] = 32;
    if Uac2StreamConfig::parse_descriptors(&bad_depth, UAC2_RATE_48KHZ)
        != Err(Uac2Error::UnsupportedBitDepth)
    {
        return false;
    }
    let mut bad_ver = patched.clone();
    bad_ver[12] = 0x00;
    bad_ver[13] = 0x01;
    if Uac2StreamConfig::parse_descriptors(&bad_ver, UAC2_RATE_48KHZ)
        != Err(Uac2Error::UnsupportedAdcVersion)
    {
        return false;
    }
    if Uac2StreamConfig::parse_clock_sample_rate_cur(&UAC2_RATE_96KHZ.to_le_bytes())
        != Ok(UAC2_RATE_96KHZ)
        || Uac2StreamConfig::parse_clock_sample_rate_cur(&[0, 0])
            != Err(Uac2Error::MalformedDescriptor)
    {
        return false;
    }

    // Q16.16 feedback tracker
    let nom48 = match compute_uac2_feedback_q16(UAC2_RATE_48KHZ, USB_HS_SOF_RATE_HZ, 64, 64, 1_000) {
        Ok(v) => v,
        Err(_) => return false,
    };
    let fast48 = match compute_uac2_feedback_q16(UAC2_RATE_48KHZ, USB_HS_SOF_RATE_HZ, 32, 64, 1_000)
    {
        Ok(v) => v,
        Err(_) => return false,
    };
    let slow48 = match compute_uac2_feedback_q16(UAC2_RATE_48KHZ, USB_HS_SOF_RATE_HZ, 128, 64, 1_000)
    {
        Ok(v) => v,
        Err(_) => return false,
    };
    let clamped_slow =
        match compute_uac2_feedback_q16(UAC2_RATE_48KHZ, USB_HS_SOF_RATE_HZ, 999, 64, 1_000) {
            Ok(v) => v,
            Err(_) => return false,
        };
    let nom96 = match compute_uac2_feedback_q16(UAC2_RATE_96KHZ, USB_HS_SOF_RATE_HZ, 64, 64, 1_000) {
        Ok(v) => v,
        Err(_) => return false,
    };
    if nom48 != (6 << 16)
        || nom96 != (12 << 16)
        || fast48 <= nom48
        || slow48 >= nom48
        || clamped_slow != slow48
        || encode_uac2_feedback_q16(nom48) != (6u32 << 16).to_le_bytes()
    {
        return false;
    }
    if compute_uac2_feedback_q16(UAC2_RATE_48KHZ, USB_HS_SOF_RATE_HZ, 64, 0, 1_000)
        != Err(Uac2Error::InvalidFeedbackParams)
        || compute_uac2_feedback_q16(UAC2_RATE_48KHZ, USB_HS_SOF_RATE_HZ, 64, 64, 9_999)
            != Err(Uac2Error::InvalidFeedbackParams)
    {
        return false;
    }
    true
}

fn selftest_pcie_sriov() -> bool {
    let caps = SLTCAP_HP_CAPABLE | SLTCAP_PWR_CTRL | SLTCAP_ATTN_IND | SLTCAP_PWR_IND;
    let mut slot = match PcieHotplugSlot::new(3, 0x70, caps) {
        Ok(s) => s,
        Err(_) => return false,
    };

    // Illegal transition: power on empty slot
    if slot.set_power_controller(true) != Err(PcieError::InvalidTransition) {
        return false;
    }
    // Non-hotplug capability rejected
    if PcieHotplugSlot::new(0, 0x70, 0) != Err(PcieError::UnsupportedCapability) {
        return false;
    }

    // Full lifecycle: Presence -> Attention LED -> Power -> Link Active -> Safe Eject -> Extract
    if slot.signal_presence_detect(true) != Ok(HotplugSlotState::PresentDetected)
        || slot.set_attention_led(HotplugLedState::On) != Ok(HotplugSlotState::AttentionSignaled)
        || slot.set_power_controller(true) != Ok(HotplugSlotState::PoweredOn)
        || slot.set_link_active(true) != Ok(HotplugSlotState::LinkActive)
    {
        return false;
    }
    if slot.set_power_controller(false) != Err(PcieError::InvalidTransition) {
        return false;
    }
    // Without HP_SURPRISE, unexpected removal during LinkActive must be rejected
    if slot.signal_presence_detect(false) != Err(PcieError::InvalidTransition) {
        return false;
    }
    let ctl_active = slot.encode_slot_control();
    if (ctl_active & SLTCTL_PCC_OFF) != 0 || !slot.snapshot().link_active {
        return false;
    }
    if slot.request_safe_eject() != Ok(HotplugSlotState::EjectPending)
        || slot.complete_safe_eject() != Ok(HotplugSlotState::SafeToRemove)
        || slot.signal_presence_detect(false) != Ok(HotplugSlotState::Empty)
    {
        return false;
    }
    if (slot.encode_slot_control() & SLTCTL_PCC_OFF) == 0 {
        return false;
    }

    // SR-IOV Extended Capability (0x0010) parse & BAR stride checks
    let mut ext = [0u8; 0x40];
    ext[0..4].copy_from_slice(&((0x140u32 << 20) | (1u32 << 16) | (SRIOV_EXT_CAP_ID as u32)).to_le_bytes());
    ext[0x0E..0x10].copy_from_slice(&8u16.to_le_bytes()); // TotalVFs = 8
    ext[0x10..0x12].copy_from_slice(&4u16.to_le_bytes()); // NumVFs = 4
    ext[0x14..0x16].copy_from_slice(&0x0004u16.to_le_bytes()); // FirstVFOffset = 4
    ext[0x16..0x18].copy_from_slice(&0x0002u16.to_le_bytes()); // VFStride = 2
    ext[0x1A..0x1C].copy_from_slice(&0x10EDu16.to_le_bytes()); // VF Device ID

    let bar_bases = [0x0000_0000_F000_0000u64, 0, 0x0000_0000_F100_0000u64, 0, 0, 0];
    let bar_sizes = [0x0001_0000u64, 0, 0x0000_4000u64, 0, 0, 0];
    let mut pf = match SriovPfController::parse_ext_cap(&ext, 0x0300, bar_bases, bar_sizes) {
        Ok(c) => c,
        Err(_) => return false,
    };

    let vf0 = match pf.allocate_next_vf() {
        Ok(v) => v,
        Err(_) => return false,
    };
    let vf2 = match pf.allocate_vf(2) {
        Ok(v) => v,
        Err(_) => return false,
    };
    if vf0.rid != 0x0304
        || vf0.bar_addrs[0] != 0xF000_0000
        || vf2.rid != 0x0308
        || vf2.bar_addrs[0] != 0xF002_0000
        || vf2.bar_addrs[2] != 0xF100_8000
        || vf2.device_id != 0x10ED
        || pf.allocated_count() != 2
    {
        return false;
    }

    // Negative bounds & double-alloc / bad release checks
    if pf.allocate_vf(2) != Err(PcieError::VfAlreadyAllocated)
        || pf.allocate_vf(4) != Err(PcieError::VfOutOfRange)
        || pf.release_vf(1) != Err(PcieError::VfNotAllocated)
        || pf.release_vf(2) != Ok(())
        || pf.allocated_count() != 1
    {
        return false;
    }
    // Misaligned BAR base rejected
    let bad_bases = [0xF000_1000u64, 0, 0, 0, 0, 0];
    if SriovPfController::parse_ext_cap(&ext, 0x0300, bad_bases, bar_sizes)
        != Err(PcieError::InvalidConfig)
    {
        return false;
    }
    true
}

fn selftest_gatt_and_hid() -> bool {
    let mut db = GattDatabase::new_standard();

    // Read Body Sensor Location (0x0006 -> Wrist 0x02)
    let read_bsl = match encode_att_pdu(
        &AttPdu::ReadReq {
            handle: HANDLE_BSL_VALUE,
        },
        ATT_DEFAULT_MTU,
    ) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let rsp_bsl = db.handle_pdu(&read_bsl, false, ATT_DEFAULT_MTU);
    if decode_att_pdu(&rsp_bsl) != Ok(AttPdu::ReadRsp { value: vec![0x02] }) {
        return false;
    }

    // Negative permission: Reading Notify-only HRM value must return ATT_ERR_READ_NOT_PERMITTED
    let read_hrm = [ATT_READ_REQ, 0x03, 0x00];
    let rsp_hrm = db.handle_pdu(&read_hrm, false, ATT_DEFAULT_MTU);
    if decode_att_pdu(&rsp_hrm)
        != Ok(AttPdu::ErrorRsp {
            req_opcode: ATT_READ_REQ,
            handle: HANDLE_HRM_VALUE,
            err_code: ATT_ERR_READ_NOT_PERMITTED,
        })
    {
        return false;
    }

    // Negative permission: Writing Read-only Battery Level must return ATT_ERR_WRITE_NOT_PERMITTED
    let write_bat = [ATT_WRITE_REQ, 0x12, 0x00, 50];
    let rsp_bat_w = db.handle_pdu(&write_bat, false, ATT_DEFAULT_MTU);
    if decode_att_pdu(&rsp_bat_w)
        != Ok(AttPdu::ErrorRsp {
            req_opcode: ATT_WRITE_REQ,
            handle: HANDLE_BATTERY_VALUE,
            err_code: ATT_ERR_WRITE_NOT_PERMITTED,
        })
    {
        return false;
    }

    // Notify before CCCD enabled must fail
    if db.notify_value(HANDLE_HRM_VALUE, &[0x00, 88], ATT_DEFAULT_MTU)
        != Err(GattError::NotificationsDisabled)
    {
        return false;
    }

    // Enable HRM CCCD via ATT_WRITE_REQ (0x12)
    let enable_cccd = [ATT_WRITE_REQ, 0x04, 0x00, 0x01, 0x00];
    let rsp_cccd = db.handle_pdu(&enable_cccd, false, ATT_DEFAULT_MTU);
    if decode_att_pdu(&rsp_cccd) != Ok(AttPdu::WriteRsp) {
        return false;
    }
    // Invalid CCCD length rejected
    let bad_cccd = [ATT_WRITE_REQ, 0x04, 0x00, 0x01];
    let rsp_bad_cccd = db.handle_pdu(&bad_cccd, false, ATT_DEFAULT_MTU);
    if decode_att_pdu(&rsp_bad_cccd)
        != Ok(AttPdu::ErrorRsp {
            req_opcode: ATT_WRITE_REQ,
            handle: HANDLE_HRM_CCCD,
            err_code: ATT_ERR_INVALID_VALUE_LEN,
        })
    {
        return false;
    }

    // Now emit 16-bit Heart Rate notification (0x1B) and decode it
    let ntf = match db.notify_value(HANDLE_HRM_VALUE, &[0x01, 0x90, 0x00], ATT_DEFAULT_MTU) {
        Ok(p) => p,
        Err(_) => return false,
    };
    match decode_att_pdu(&ntf) {
        Ok(AttPdu::HandleValueNtf { handle, value }) => {
            if handle != HANDLE_HRM_VALUE || decode_heart_rate_ntf(&value) != Some(144) {
                return false;
            }
        }
        _ => return false,
    }

    // Enable Battery CCCD & reject invalid >100% battery value
    let _ = db.handle_pdu(&[ATT_WRITE_REQ, 0x13, 0x00, 0x01, 0x00], false, ATT_DEFAULT_MTU);
    if db.notify_value(HANDLE_BATTERY_VALUE, &[101], ATT_DEFAULT_MTU)
        != Err(GattError::InvalidValue)
        || db.notify_value(HANDLE_BATTERY_VALUE, &[85], ATT_DEFAULT_MTU).is_err()
        || decode_battery_level(&[101]).is_some()
    {
        return false;
    }

    // Protected attribute enforces authentication
    let _ = db.add_attr(
        0x0020,
        0xFF00,
        GATT_PERM_READ | GATT_PERM_AUTH_READ,
        None,
        vec![0xAB],
    );
    let rsp_unauth = db.handle_pdu(&[ATT_READ_REQ, 0x20, 0x00], false, ATT_DEFAULT_MTU);
    let rsp_auth = db.handle_pdu(&[ATT_READ_REQ, 0x20, 0x00], true, ATT_DEFAULT_MTU);
    if decode_att_pdu(&rsp_unauth)
        != Ok(AttPdu::ErrorRsp {
            req_opcode: ATT_READ_REQ,
            handle: 0x0020,
            err_code: ATT_ERR_INSUFFICIENT_AUTH,
        })
        || decode_att_pdu(&rsp_auth) != Ok(AttPdu::ReadRsp { value: vec![0xAB] })
    {
        return false;
    }

    // International HID Keymap verification (all 5 layouts)
    if decode_hid_key(KeymapLayout::UsQwerty, 0x20, true, false) != Some('#')
        || decode_hid_key(KeymapLayout::UkIso, 0x20, true, false) != Some('\u{00A3}')
        || decode_hid_key(KeymapLayout::UkIso, 0x21, false, true) != Some('\u{20AC}')
        || decode_hid_key(KeymapLayout::DeQwertz, 0x1C, false, false) != Some('z')
        || decode_hid_key(KeymapLayout::DeQwertz, 0x1D, false, false) != Some('y')
        || decode_hid_key(KeymapLayout::DeQwertz, 0x14, false, true) != Some('@')
        || decode_hid_key(KeymapLayout::JpJis, 0x89, false, false) != Some('\u{00A5}')
        || decode_hid_key(KeymapLayout::JpJis, 0x34, false, false) != Some(':')
        || decode_hid_key(KeymapLayout::Dvorak, 0x07, false, false) != Some('e')
        || decode_hid_key(KeymapLayout::Dvorak, 0x1C, true, false) != Some('F')
        || decode_hid_key(KeymapLayout::Dvorak, 0x1D, false, false) != Some(';')
    {
        return false;
    }

    // Consumer usage keys
    if decode_consumer_usage(HID_USAGE_PAGE_CONSUMER, 0x00CD) != Some(ConsumerKey::PlayPause)
        || decode_consumer_usage(HID_USAGE_PAGE_CONSUMER, 0x00E9) != Some(ConsumerKey::VolumeUp)
        || decode_consumer_usage(HID_USAGE_PAGE_CONSUMER, 0x00EA) != Some(ConsumerKey::VolumeDown)
        || decode_consumer_usage(HID_USAGE_PAGE_CONSUMER, 0x00E2) != Some(ConsumerKey::Mute)
        || decode_consumer_usage(HID_USAGE_PAGE_CONSUMER, 0x006F) != Some(ConsumerKey::BrightnessUp)
        || decode_consumer_usage(HID_USAGE_PAGE_CONSUMER, 0x0070)
            != Some(ConsumerKey::BrightnessDown)
        || decode_consumer_usage(0x0007, 0x00CD).is_some()
        || decode_consumer_usage(HID_USAGE_PAGE_CONSUMER, 0xFFFF).is_some()
    {
        return false;
    }
    true
}

fn selftest_nvme_smart_and_ns() -> bool {
    if NvmeSmartLog::build_get_log_cdw10() != ((127u32 << 16) | 0x02) {
        return false;
    }

    let mut raw = [0u8; NVME_SMART_LOG_BYTES];
    raw[0] = 0; // critical_warning
    raw[1..3].copy_from_slice(&310u16.to_le_bytes()); // 310 K -> 37 C
    raw[3] = 98; // avail_spare_pct
    raw[4] = 10; // avail_spare_threshold_pct
    raw[5] = 4; // percentage_used
    raw[32..48].copy_from_slice(&2_000u128.to_le_bytes()); // data_units_read
    raw[48..64].copy_from_slice(&1_500u128.to_le_bytes()); // data_units_written
    raw[112..128].copy_from_slice(&42u128.to_le_bytes()); // power_cycles
    raw[128..144].copy_from_slice(&1_024u128.to_le_bytes()); // power_on_hours
    raw[160..176].copy_from_slice(&0u128.to_le_bytes()); // media_errors

    let log = match NvmeSmartLog::parse(&raw) {
        Ok(l) => l,
        Err(_) => return false,
    };
    if log.temperature_kelvin != 310
        || log.temperature_celsius != 37
        || log.avail_spare_pct != 98
        || log.percentage_used != 4
        || log.data_units_read != 2_000
        || log.bytes_read() != 1_024_000_000
        || log.power_cycles != 42
        || log.power_on_hours != 1_024
        || !log.is_healthy()
    {
        return false;
    }

    // Critical warning & media error mark unhealthy
    let mut warn = raw;
    warn[0] = 0x02;
    warn[160] = 3;
    match NvmeSmartLog::parse(&warn) {
        Ok(w) if !w.is_healthy() && w.media_errors == 3 => {}
        _ => return false,
    }
    // Negative SMART parse rejections
    if NvmeSmartLog::parse(&raw[..256]) != Err(NvmeError::InvalidLogLength) {
        return false;
    }
    let mut zero_temp = raw;
    zero_temp[1] = 0;
    zero_temp[2] = 0;
    if NvmeSmartLog::parse(&zero_temp) != Err(NvmeError::InvalidTemperature) {
        return false;
    }
    let mut bad_spare = raw;
    bad_spare[3] = 101;
    if NvmeSmartLog::parse(&bad_spare) != Err(NvmeError::InvalidPercentage) {
        return false;
    }

    // Multi-namespace router (NSID 1..=16)
    let mut router = NvmeNamespaceRouter::new();
    if router.register_namespace(NvmeNamespaceDesc {
        nsid: 1,
        total_lbas: 1024,
        lba_bytes: 512,
        physical_base_lba: 0,
        read_only: false,
    }) != Ok(())
        || router.register_namespace(NvmeNamespaceDesc {
            nsid: 16,
            total_lbas: 256,
            lba_bytes: 4096,
            physical_base_lba: 2048,
            read_only: true,
        }) != Ok(())
        || router.active_count() != 2
    {
        return false;
    }

    // Negative registrations
    if router.register_namespace(NvmeNamespaceDesc {
        nsid: 0,
        total_lbas: 64,
        lba_bytes: 512,
        physical_base_lba: 4096,
        read_only: false,
    }) != Err(NvmeError::InvalidNsid)
        || router.register_namespace(NvmeNamespaceDesc {
            nsid: 17,
            total_lbas: 64,
            lba_bytes: 512,
            physical_base_lba: 4096,
            read_only: false,
        }) != Err(NvmeError::InvalidNsid)
        || router.register_namespace(NvmeNamespaceDesc {
            nsid: 2,
            total_lbas: 64,
            lba_bytes: 512,
            physical_base_lba: 512, // overlaps NSID 1
            read_only: false,
        }) != Err(NvmeError::NamespaceOverlap)
    {
        return false;
    }

    // Route valid IO and verify negative bounds/read-only rejections
    let io1 = match router.route_io(1, 100, 8, true) {
        Ok(r) => r,
        Err(_) => return false,
    };
    let io16 = match router.route_io(16, 10, 4, false) {
        Ok(r) => r,
        Err(_) => return false,
    };
    if io1.physical_lba != 100
        || io1.byte_len != 4096
        || io16.physical_lba != 2058
        || io16.byte_len != 16_384
    {
        return false;
    }
    if router.route_io(16, 0, 1, true) != Err(NvmeError::ReadOnlyNamespace)
        || router.route_io(1, 1020, 8, false) != Err(NvmeError::LbaOutOfRange)
        || router.route_io(1, 0, 0, false) != Err(NvmeError::InvalidLbaCount)
        || router.route_io(3, 0, 1, false) != Err(NvmeError::NamespaceNotFound)
        || router.unregister_namespace(16) != Ok(())
        || router.route_io(16, 0, 1, false) != Err(NvmeError::NamespaceNotFound)
    {
        return false;
    }
    true
}

/// Runs end-to-end verification across all four hardware peripheral v2 subsystems.
#[allow(dead_code)]
pub fn hw_peripherals_v2_selftest() -> bool {
    selftest_uac2() && selftest_pcie_sriov() && selftest_gatt_and_hid() && selftest_nvme_smart_and_ns()
}
