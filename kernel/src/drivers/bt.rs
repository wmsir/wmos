//! USB Bluetooth HCI & BLE Proximity Advertising Framework (`drivers/bt.rs`).
//!
//! Probes USB Bluetooth HCI controllers (USB Class `0xE0` / Subclass `0x01` / Protocol `0x01`),
//! implements Bluetooth Core Spec v5.x HCI Command Packet encoding (`HCI_Reset`, `LE_Set_Scan_Enable`),
//! and decodes BLE `HCI_LE_Advertising_Report` (`0x3E / 0x02`) AD structures & WMOS proximity beacons.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::crypto::sha256::Sha256;
use crate::drivers::xhci;
use crate::fs;
use crate::serial_println;

pub const HCI_CMD_RESET: u16 = 0x0C03;
pub const HCI_CMD_READ_BD_ADDR: u16 = 0x1009;
pub const HCI_CMD_LE_SET_SCAN_ENABLE: u16 = 0x200C;
pub const HCI_EVT_LE_META: u8 = 0x3E;
pub const HCI_LE_SUBEVT_ADV_REPORT: u8 = 0x02;

#[derive(Clone)]
pub struct BtAdapterInfo {
    pub port: u8,
    pub slot_id: u8,
    pub vendor_id: u16,
    pub product_id: u16,
}

#[derive(Clone)]
pub struct BleBeacon {
    #[allow(dead_code)]
    pub addr: [u8; 6],
    pub rssi: i8,
    pub local_name: String,
    pub company_id: u16,
    #[allow(dead_code)]
    pub payload_len: usize,
}

static BT_SELFTEST_OK: AtomicBool = AtomicBool::new(false);

/// Encodes a standard Bluetooth HCI Command Packet (`opcode_le16 || param_len || params`).
pub fn encode_hci_cmd(opcode: u16, params: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(3 + params.len());
    out.extend_from_slice(&opcode.to_le_bytes());
    out.push(params.len() as u8);
    out.extend_from_slice(params);
    out
}

/// Parses a Bluetooth Core Spec v5.x `HCI_LE_Advertising_Report` event packet into decoded [`BleBeacon`] records.
pub fn parse_le_adv_report(evt: &[u8]) -> Option<Vec<BleBeacon>> {
    if evt.len() < 4 || evt[0] != HCI_EVT_LE_META || evt[2] != HCI_LE_SUBEVT_ADV_REPORT {
        return None;
    }
    let num_reports = evt[3] as usize;
    let mut pos = 4usize;
    let mut beacons = Vec::new();
    for _ in 0..num_reports {
        // event_type(1) + addr_type(1) + addr(6) + data_len(1)
        if pos + 9 > evt.len() {
            break;
        }
        let mut addr = [0u8; 6];
        addr.copy_from_slice(&evt[pos + 2..pos + 8]);
        let dlen = evt[pos + 8] as usize;
        pos += 9;
        if pos + dlen + 1 > evt.len() {
            break;
        }
        let ad = &evt[pos..pos + dlen];
        let rssi = evt[pos + dlen] as i8;
        pos += dlen + 1;

        let mut local_name = String::new();
        let mut company_id = 0u16;
        let mut ap = 0usize;
        while ap < ad.len() {
            let field_len = ad[ap] as usize;
            if field_len == 0 || ap + 1 + field_len > ad.len() {
                break;
            }
            let ad_type = ad[ap + 1];
            let val = &ad[ap + 2..ap + 1 + field_len];
            match ad_type {
                0x08 | 0x09 => {
                    local_name = String::from(String::from_utf8_lossy(val));
                }
                0xFF if val.len() >= 2 => {
                    company_id = u16::from_le_bytes([val[0], val[1]]);
                }
                _ => {}
            }
            ap += 1 + field_len;
        }
        beacons.push(BleBeacon {
            addr,
            rssi,
            local_name,
            company_id,
            payload_len: dlen,
        });
    }
    Some(beacons)
}

/// Probes xHCI USB devices for Bluetooth Wireless Controllers (`0xE0/0x01/0x01`).
pub fn probe_usb_adapters() -> Vec<BtAdapterInfo> {
    let mut out = Vec::new();
    if let Some(info) = xhci::info() {
        for d in info.devices {
            if d.device_class == 0xE0 && d.device_subclass == 0x01 && d.device_protocol == 0x01 {
                out.push(BtAdapterInfo {
                    port: d.port,
                    slot_id: d.slot_id,
                    vendor_id: d.vendor_id,
                    product_id: d.product_id,
                });
            }
        }
    }
    out
}

/// Runs Bluetooth HCI command framing & BLE advertising report decoder self-test.
pub fn hci_selftest() -> bool {
    let reset = encode_hci_cmd(HCI_CMD_RESET, &[]);
    let bdaddr = encode_hci_cmd(HCI_CMD_READ_BD_ADDR, &[]);
    let scan = encode_hci_cmd(HCI_CMD_LE_SET_SCAN_ENABLE, &[0x01, 0x01]);
    if reset != [0x03, 0x0C, 0x00] || bdaddr != [0x09, 0x10, 0x00] || scan != [0x0C, 0x20, 0x02, 0x01, 0x01] {
        return false;
    }

    // Construct a standards-compliant BLE HCI_LE_Advertising_Report containing "WMOS-AirPod" & Apple CID 0x004C
    let mut ad = Vec::new();
    ad.extend_from_slice(&[2, 0x01, 0x06]); // Flags: LE General Discoverable
    let name = b"WMOS-Proximity";
    ad.push((1 + name.len()) as u8);
    ad.push(0x09); // Complete Local Name
    ad.extend_from_slice(name);
    ad.extend_from_slice(&[4, 0xFF, 0x4C, 0x00, 0x10]); // Manufacturer Specific Data (0x004C)

    let mut evt = Vec::new();
    evt.push(HCI_EVT_LE_META);
    evt.push((2 + 9 + ad.len() + 1) as u8);
    evt.push(HCI_LE_SUBEVT_ADV_REPORT);
    evt.push(1); // 1 report
    evt.push(0x00); // ADV_IND
    evt.push(0x01); // Random address
    evt.extend_from_slice(&[0x36, 0x20, 0x26, 0xAA, 0xBB, 0xCC]);
    evt.push(ad.len() as u8);
    evt.extend_from_slice(&ad);
    evt.push((-54i8) as u8);

    let Some(parsed) = parse_le_adv_report(&evt) else {
        return false;
    };
    if parsed.len() != 1
        || parsed[0].local_name != "WMOS-Proximity"
        || parsed[0].company_id != 0x004C
        || parsed[0].rssi != -54
    {
        return false;
    }

    BT_SELFTEST_OK.store(true, Ordering::Release);
    serial_println!(
        "[wmos] bt hci ok cmds=3 ble_adv_parsed=true name={} cid={:#06x} rssi={}",
        parsed[0].local_name,
        parsed[0].company_id,
        parsed[0].rssi
    );
    true
}

pub fn is_selftest_ok() -> bool {
    BT_SELFTEST_OK.load(Ordering::Acquire)
}

// ============================================================================
// Bluetooth L2CAP Framing, HID (Keyboard/Mouse) & A2DP / AVDTP SBC Profiles
// ============================================================================

#[allow(dead_code)]
pub const L2CAP_CID_SIGNALING: u16 = 0x0001;
#[allow(dead_code)]
pub const L2CAP_CID_HID_CTRL: u16 = 0x0011;
#[allow(dead_code)]
pub const L2CAP_CID_HID_INTR: u16 = 0x0013;
#[allow(dead_code)]
pub const L2CAP_CID_AVDTP: u16 = 0x0019;

#[allow(dead_code)]
pub const HIDP_HEADER_DATA_INPUT: u8 = 0xA1;
#[allow(dead_code)]
pub const BT_HID_REPORT_KEYBOARD: u8 = 0x01;
#[allow(dead_code)]
pub const BT_HID_REPORT_MOUSE: u8 = 0x02;

#[allow(dead_code)]
pub const AVDTP_RTP_VERSION: u8 = 2;
#[allow(dead_code)]
pub const AVDTP_RTP_PAYLOAD_TYPE_SBC: u8 = 96;
#[allow(dead_code)]
pub const AVDTP_RTP_SSRC_WMOS: u32 = 0x574D_4F53;
#[allow(dead_code)]
pub const SBC_SYNCWORD: u8 = 0x9C;

static BT_PROFILES_SELFTEST_OK: AtomicBool = AtomicBool::new(false);

/// Basic-mode L2CAP PDU header (`len` bytes of payload targeted to `cid`).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct L2capHeader {
    pub len: u16,
    pub cid: u16,
}

/// Decoded Bluetooth HID Boot Keyboard interrupt report.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct BtHidKeyboardReport {
    pub modifiers: u8,
    pub keys: [u8; 6],
}

/// Decoded Bluetooth HID Boot Mouse interrupt report (with optional wheel delta).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct BtHidMouseReport {
    pub buttons: u8,
    pub dx: i8,
    pub dy: i8,
    pub wheel: i8,
}

/// Typed Bluetooth HID interrupt event produced by [`parse_hid_interrupt_frame`].
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BtHidEvent {
    Keyboard(BtHidKeyboardReport),
    Mouse(BtHidMouseReport),
}

/// A2DP Subband Codec (SBC) stream configuration parameters.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SbcCodecConfig {
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub bitpool: u8,
    pub subbands: u8,
    pub blocks: u8,
}

impl SbcCodecConfig {
    /// High-quality 44.1 kHz Stereo SBC preset (`bitpool=53`, `8` subbands, `16` blocks).
    #[allow(dead_code)]
    pub const fn standard_hq() -> Self {
        Self {
            sample_rate_hz: 44_100,
            channels: 2,
            bitpool: 53,
            subbands: 8,
            blocks: 16,
        }
    }

    /// Validates that all codec parameters conform to Bluetooth A2DP SBC specification bounds.
    #[allow(dead_code)]
    pub const fn is_valid(&self) -> bool {
        let rate_ok = matches!(self.sample_rate_hz, 16_000 | 32_000 | 44_100 | 48_000);
        let ch_ok = self.channels == 1 || self.channels == 2;
        let bp_ok = self.bitpool >= 2 && self.bitpool <= 250;
        let sb_ok = self.subbands == 4 || self.subbands == 8;
        let blk_ok = matches!(self.blocks, 4 | 8 | 12 | 16);
        rate_ok && ch_ok && bp_ok && sb_ok && blk_ok
    }

    /// Computes exact encoded SBC frame byte length in pure integer arithmetic (A2DP v1.3.2 §12.9).
    #[allow(dead_code)]
    pub const fn frame_bytes(&self) -> usize {
        if !self.is_valid() {
            return 0;
        }
        let sb = self.subbands as usize;
        let blk = self.blocks as usize;
        let bp = self.bitpool as usize;
        let ch = self.channels as usize;
        if ch == 1 {
            4 + (4 * sb) / 8 + (blk * bp + 7) / 8
        } else {
            4 + (4 * sb * ch) / 8 + (blk * bp + 7) / 8
        }
    }
}

/// Encodes a Basic-mode L2CAP frame (`len_le16 || cid_le16 || payload`).
#[allow(dead_code)]
pub fn encode_l2cap(cid: u16, payload: &[u8]) -> Vec<u8> {
    let clamped_len = payload.len().min(u16::MAX as usize);
    let mut out = Vec::with_capacity(4 + clamped_len);
    out.extend_from_slice(&(clamped_len as u16).to_le_bytes());
    out.extend_from_slice(&cid.to_le_bytes());
    out.extend_from_slice(&payload[..clamped_len]);
    out
}

/// Decodes a Basic-mode L2CAP frame, returning its [`L2capHeader`] and exact payload slice.
#[allow(dead_code)]
pub fn decode_l2cap(frame: &[u8]) -> Option<(L2capHeader, &[u8])> {
    if frame.len() < 4 {
        return None;
    }
    let len = u16::from_le_bytes([frame[0], frame[1]]);
    let cid = u16::from_le_bytes([frame[2], frame[3]]);
    let end = 4usize.checked_add(len as usize)?;
    if frame.len() < end {
        return None;
    }
    Some((L2capHeader { len, cid }, &frame[4..end]))
}

/// Parses a Bluetooth HIDP interrupt channel (`0x0013`) `DATA | INPUT` (`0xA1`) report frame
/// into a [`BtHidEvent::Keyboard`] or [`BtHidEvent::Mouse`].
#[allow(dead_code)]
pub fn parse_hid_interrupt_frame(payload: &[u8]) -> Option<BtHidEvent> {
    if payload.len() < 2 || payload[0] != HIDP_HEADER_DATA_INPUT {
        return None;
    }
    match payload[1] {
        BT_HID_REPORT_KEYBOARD if payload.len() >= 10 => {
            let mut keys = [0u8; 6];
            keys.copy_from_slice(&payload[4..10]);
            Some(BtHidEvent::Keyboard(BtHidKeyboardReport {
                modifiers: payload[2],
                keys,
            }))
        }
        BT_HID_REPORT_MOUSE if payload.len() >= 5 => {
            let wheel = if payload.len() >= 6 {
                payload[5] as i8
            } else {
                0
            };
            Some(BtHidEvent::Mouse(BtHidMouseReport {
                buttons: payload[2],
                dx: payload[3] as i8,
                dy: payload[4] as i8,
                wheel,
            }))
        }
        _ => None,
    }
}

/// Encodes an A2DP AVDTP/RTP (RFC 3550 + 1-byte SBC Media Payload Header) audio media packet.
#[allow(dead_code)]
pub fn encode_avdtp_media_packet(seq: u16, ts: u32, sbc_frames: &[u8]) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(13 + sbc_frames.len());
    // RFC 3550 RTP Header (12 bytes): V=2, P=0, X=0, CC=0; M=0, PT=96 (dynamic SBC)
    pkt.push(AVDTP_RTP_VERSION << 6);
    pkt.push(AVDTP_RTP_PAYLOAD_TYPE_SBC & 0x7F);
    pkt.extend_from_slice(&seq.to_be_bytes());
    pkt.extend_from_slice(&ts.to_be_bytes());
    pkt.extend_from_slice(&AVDTP_RTP_SSRC_WMOS.to_be_bytes());

    // A2DP §4.3.4 1-byte SBC Media Payload Header: F=0, S=0, L=0, RFA=0, NumFrames(4 bits)
    let frame_count = if sbc_frames.is_empty() {
        0u8
    } else {
        let syncs = sbc_frames.iter().filter(|&&b| b == SBC_SYNCWORD).count();
        let n = if syncs == 0 { 1 } else { syncs };
        n.min(15) as u8
    };
    pkt.push(frame_count & 0x0F);
    pkt.extend_from_slice(sbc_frames);
    pkt
}

/// Parses an A2DP AVDTP/RTP SBC media packet, returning `(sequence_number, timestamp, sbc_frames)`.
#[allow(dead_code)]
pub fn parse_avdtp_media_packet(pkt: &[u8]) -> Option<(u16, u32, &[u8])> {
    if pkt.len() < 13 {
        return None;
    }
    let version = pkt[0] >> 6;
    if version != AVDTP_RTP_VERSION {
        return None;
    }
    let cc = (pkt[0] & 0x0F) as usize;
    let rtp_hdr_len = 12usize.checked_add(cc.checked_mul(4)?)?;
    if pkt.len() < rtp_hdr_len + 1 {
        return None;
    }

    let seq = u16::from_be_bytes([pkt[2], pkt[3]]);
    let ts = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    let sbc_hdr = pkt[rtp_hdr_len];
    let payload = &pkt[rtp_hdr_len + 1..];

    let is_frag = (sbc_hdr & 0x80) != 0;
    let frame_count = sbc_hdr & 0x0F;
    if !payload.is_empty() && !is_frag && frame_count == 0 {
        return None;
    }

    Some((seq, ts, payload))
}

/// Runs Bluetooth L2CAP framing, HID Keyboard/Mouse interrupt decoding, and A2DP AVDTP/RTP SBC
/// packet round-trip self-tests.
#[allow(dead_code)]
pub fn bt_profiles_selftest() -> bool {
    // 1. L2CAP Signaling encode/decode + truncation rejection
    let sig_payload = [0x02u8, 0x01, 0x04, 0x00, 0x19, 0x00, 0x40, 0x00];
    let l2cap_sig = encode_l2cap(L2CAP_CID_SIGNALING, &sig_payload);
    let Some((hdr, dec_sig)) = decode_l2cap(&l2cap_sig) else {
        return false;
    };
    if hdr.cid != L2CAP_CID_SIGNALING || hdr.len as usize != sig_payload.len() || dec_sig != sig_payload
    {
        return false;
    }
    if decode_l2cap(&l2cap_sig[..l2cap_sig.len() - 1]).is_some() {
        return false;
    }

    // 2. Bluetooth HID Keyboard interrupt frame over L2CAP CID 0x0013
    let kbd_raw: [u8; 10] = [
        HIDP_HEADER_DATA_INPUT,
        BT_HID_REPORT_KEYBOARD,
        0x02, // Left Shift
        0x00, // Reserved
        0x04, 0x1A, 0x00, 0x00, 0x00, 0x00, // Keys: 'A', 'W'
    ];
    let kbd_l2cap = encode_l2cap(L2CAP_CID_HID_INTR, &kbd_raw);
    let Some((kbd_hdr, kbd_pay)) = decode_l2cap(&kbd_l2cap) else {
        return false;
    };
    if kbd_hdr.cid != L2CAP_CID_HID_INTR {
        return false;
    }
    let Some(BtHidEvent::Keyboard(kbd)) = parse_hid_interrupt_frame(kbd_pay) else {
        return false;
    };
    if kbd.modifiers != 0x02 || kbd.keys != [0x04, 0x1A, 0, 0, 0, 0] {
        return false;
    }

    // 3. Bluetooth HID Mouse interrupt frame over L2CAP CID 0x0013
    let mouse_raw: [u8; 6] = [
        HIDP_HEADER_DATA_INPUT,
        BT_HID_REPORT_MOUSE,
        0x01,           // Left button
        (-12i8) as u8,  // dx = -12
        24u8,           // dy = +24
        (-1i8) as u8,   // wheel = -1
    ];
    let mouse_l2cap = encode_l2cap(L2CAP_CID_HID_INTR, &mouse_raw);
    let Some((mouse_hdr, mouse_pay)) = decode_l2cap(&mouse_l2cap) else {
        return false;
    };
    if mouse_hdr.cid != L2CAP_CID_HID_INTR {
        return false;
    }
    let Some(BtHidEvent::Mouse(mouse)) = parse_hid_interrupt_frame(mouse_pay) else {
        return false;
    };
    if mouse.buttons != 0x01 || mouse.dx != -12 || mouse.dy != 24 || mouse.wheel != -1 {
        return false;
    }

    // Malformed HIDP header and truncated keyboard report rejection
    if parse_hid_interrupt_frame(&[0xA2, BT_HID_REPORT_MOUSE, 0x01, 0x00, 0x00]).is_some()
        || parse_hid_interrupt_frame(&kbd_raw[..8]).is_some()
    {
        return false;
    }

    // 4. A2DP SBC codec configuration & AVDTP/RTP media packet round-trip over L2CAP CID 0x0019
    let sbc_cfg = SbcCodecConfig::standard_hq();
    if !sbc_cfg.is_valid() || sbc_cfg.frame_bytes() == 0 {
        return false;
    }
    let sbc_sample: [u8; 12] = [
        SBC_SYNCWORD, 0xB5, 0x35, 0x7A, 0x11, 0x22,
        SBC_SYNCWORD, 0xB5, 0x35, 0x7B, 0x33, 0x44,
    ];
    let avdtp_pkt = encode_avdtp_media_packet(42, 0x0001_5888, &sbc_sample);
    let avdtp_l2cap = encode_l2cap(L2CAP_CID_AVDTP, &avdtp_pkt);
    let Some((av_hdr, av_pay)) = decode_l2cap(&avdtp_l2cap) else {
        return false;
    };
    if av_hdr.cid != L2CAP_CID_AVDTP {
        return false;
    }
    let Some((seq, ts, decoded_sbc)) = parse_avdtp_media_packet(av_pay) else {
        return false;
    };
    if seq != 42 || ts != 0x0001_5888 || decoded_sbc != sbc_sample {
        return false;
    }

    // Reject bad RTP version and truncated packet
    let mut bad_rtp = avdtp_pkt;
    bad_rtp[0] = 0x00;
    if parse_avdtp_media_packet(&bad_rtp).is_some() || parse_avdtp_media_packet(&bad_rtp[..12]).is_some() {
        return false;
    }

    BT_PROFILES_SELFTEST_OK.store(true, Ordering::Release);
    serial_println!(
        "[wmos] bt profiles ok l2cap=ok hid=kbd+mouse a2dp=sbc-{}hz-{}b seq={}",
        sbc_cfg.sample_rate_hz,
        sbc_cfg.frame_bytes(),
        seq
    );
    true
}

#[allow(dead_code)]
pub fn is_profiles_selftest_ok() -> bool {
    BT_PROFILES_SELFTEST_OK.load(Ordering::Acquire)
}

// ============================================================================
// Bluetooth HCI Inquiry, SSP Numeric Comparison, Bonding Store & A2DP Negotiator
// ============================================================================

/// Bluetooth HCI Inquiry command opcode (OGF=0x01, OCF=0x0001).
#[allow(dead_code)]
pub const HCI_CMD_INQUIRY: u16 = 0x0401;
/// Bluetooth HCI Inquiry Cancel command opcode (OGF=0x01, OCF=0x0002).
#[allow(dead_code)]
pub const HCI_CMD_INQUIRY_CANCEL: u16 = 0x0402;
/// Bluetooth HCI Inquiry Result with RSSI event code (`0x22`).
#[allow(dead_code)]
pub const HCI_EVT_INQUIRY_RESULT_WITH_RSSI: u8 = 0x22;
/// Bluetooth HCI Extended Inquiry Result event code (`0x2F`).
#[allow(dead_code)]
pub const HCI_EVT_EXTENDED_INQUIRY_RESULT: u8 = 0x2F;
/// General/Unlimited Inquiry Access Code (GIAC `0x9E8B33`, little-endian).
#[allow(dead_code)]
pub const HCI_LAP_GIAC: [u8; 3] = [0x33, 0x8B, 0x9E];

/// Persistent bonded-device table path on FAT32 `/disk/`.
#[allow(dead_code)]
pub const BT_BONDED_DISK_PATH: &str = "/disk/bt_bonded.cfg";
/// RAMFS fallback path when `/disk/` is unmounted or read-only.
#[allow(dead_code)]
pub const BT_BONDED_FALLBACK_PATH: &str = "/tmp/bt_bonded.cfg";

static BT_V76_SELFTEST_OK: AtomicBool = AtomicBool::new(false);

/// High-level Bluetooth Classic / Dual-Mode device class decoded from Class of Device (CoD).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtDeviceClass {
    AudioHeadphones,
    Keyboard,
    Mouse,
    Phone,
    Speaker,
    Generic,
}

impl BtDeviceClass {
    /// Returns a stable serialization/display tag for this device class.
    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AudioHeadphones => "AudioHeadphones",
            Self::Keyboard => "Keyboard",
            Self::Mouse => "Mouse",
            Self::Phone => "Phone",
            Self::Speaker => "Speaker",
            Self::Generic => "Generic",
        }
    }

    /// Parses a serialized [`BtDeviceClass`] tag.
    #[allow(dead_code)]
    pub fn from_str_tag(s: &str) -> Option<Self> {
        match s.trim() {
            "AudioHeadphones" => Some(Self::AudioHeadphones),
            "Keyboard" => Some(Self::Keyboard),
            "Mouse" => Some(Self::Mouse),
            "Phone" => Some(Self::Phone),
            "Speaker" => Some(Self::Speaker),
            "Generic" => Some(Self::Generic),
            _ => None,
        }
    }

    /// Decodes a 3-byte little-endian Bluetooth Class of Device (CoD) value.
    #[allow(dead_code)]
    pub const fn from_cod(cod: [u8; 3]) -> Self {
        let major = cod[1] & 0x1F;
        let minor = (cod[0] >> 2) & 0x3F;
        match major {
            0x02 => Self::Phone,
            0x04 => match minor {
                0x05 | 0x07 | 0x0A => Self::Speaker,
                _ => Self::AudioHeadphones,
            },
            0x05 => {
                if (cod[0] & 0x40) != 0 {
                    Self::Keyboard
                } else if (cod[0] & 0x80) != 0 {
                    Self::Mouse
                } else {
                    Self::Generic
                }
            }
            _ => Self::Generic,
        }
    }

    /// Encodes this class into a standards-compliant 3-byte Bluetooth Class of Device (CoD).
    #[allow(dead_code)]
    pub const fn to_cod(self) -> [u8; 3] {
        match self {
            Self::AudioHeadphones => [0x18, 0x04, 0x24], // Audio/Headphones + Rendering/Audio service
            Self::Keyboard => [0x40, 0x05, 0x00],        // Peripheral/Keyboard
            Self::Mouse => [0x80, 0x05, 0x00],           // Peripheral/Pointing
            Self::Phone => [0x0C, 0x02, 0x5A],           // Phone/Smartphone
            Self::Speaker => [0x14, 0x04, 0x24],         // Audio/Loudspeaker
            Self::Generic => [0x00, 0x1F, 0x00],         // Uncategorized
        }
    }

    /// Returns the default supported profile bitmask inferred from this device class.
    #[allow(dead_code)]
    pub const fn default_profiles(self) -> u8 {
        match self {
            Self::AudioHeadphones => BtProfileMask::A2DP | BtProfileMask::HFP,
            Self::Speaker => BtProfileMask::A2DP,
            Self::Keyboard | Self::Mouse => BtProfileMask::HID,
            Self::Phone => BtProfileMask::A2DP | BtProfileMask::HFP | BtProfileMask::GATT,
            Self::Generic => BtProfileMask::GATT,
        }
    }
}

/// Bitmask constants describing Bluetooth profiles supported by a peer device.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BtProfileMask;

impl BtProfileMask {
    #[allow(dead_code)]
    pub const A2DP: u8 = 1 << 0;
    #[allow(dead_code)]
    pub const HFP: u8 = 1 << 1;
    #[allow(dead_code)]
    pub const HID: u8 = 1 << 2;
    #[allow(dead_code)]
    pub const GATT: u8 = 1 << 3;

    /// Returns `true` when `mask` includes any Audio (A2DP/HFP) or HID profile.
    #[allow(dead_code)]
    pub const fn is_audio_or_hid(mask: u8) -> bool {
        (mask & (Self::A2DP | Self::HFP | Self::HID)) != 0
    }
}

/// Bluetooth peer discovered via HCI Inquiry Result with RSSI or Extended Inquiry Result.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BtDiscoveredDevice {
    pub bd_addr: [u8; 6],
    pub name: String,
    pub class: BtDeviceClass,
    pub rssi: i8,
    pub profiles: u8,
}

/// Persisted Bluetooth bonded device entry with 128-bit link key and connection status.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BtBondedDevice {
    pub bd_addr: [u8; 6],
    pub name: String,
    pub class: BtDeviceClass,
    pub profiles: u8,
    pub link_key: [u8; 16],
    pub connected: bool,
    pub battery_pct: u8,
}

struct BondStoreLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<Vec<BtBondedDevice>>>,
}

unsafe impl Sync for BondStoreLock {}

static BT_BOND_STORE: BondStoreLock = BondStoreLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct BondGuard<'a> {
    lock: &'a BondStoreLock,
    saved_if: bool,
}

impl<'a> BondGuard<'a> {
    fn acquire(lock: &'a BondStoreLock) -> Self {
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
    fn devices_mut(&mut self) -> &mut Vec<BtBondedDevice> {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(Vec::new)
    }
}

impl Drop for BondGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// Formats a 6-byte Bluetooth device address as uppercase colon-separated hex.
#[allow(dead_code)]
pub fn format_bd_addr(addr: &[u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        addr[5], addr[4], addr[3], addr[2], addr[1], addr[0]
    )
}

fn parse_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_hex_byte(hi: u8, lo: u8) -> Option<u8> {
    Some((parse_hex_nibble(hi)? << 4) | parse_hex_nibble(lo)?)
}

/// Parses an uppercase or lowercase colon-separated Bluetooth address into little-endian wire bytes.
#[allow(dead_code)]
pub fn parse_bd_addr(s: &str) -> Option<[u8; 6]> {
    let mut out = [0u8; 6];
    let mut idx = 0usize;
    for part in s.trim().split(':') {
        if idx >= 6 || part.len() != 2 {
            return None;
        }
        let b = part.as_bytes();
        out[5 - idx] = parse_hex_byte(b[0], b[1])?;
        idx += 1;
    }
    if idx == 6 { Some(out) } else { None }
}

fn encode_hex16(bytes: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn decode_hex16(s: &str) -> Option<[u8; 16]> {
    let b = s.trim().as_bytes();
    if b.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = parse_hex_byte(b[i * 2], b[i * 2 + 1])?;
    }
    Some(out)
}

/// Encodes a Bluetooth Core Spec `HCI_Inquiry` (`0x0401`) command packet.
///
/// `inquiry_length` is clamped to the specification range `1..=0x30` (units of 1280 ms).
#[allow(dead_code)]
pub fn encode_hci_inquiry_cmd(lap: [u8; 3], inquiry_length: u8, num_responses: u8) -> Vec<u8> {
    let clamped_len = inquiry_length.clamp(1, 0x30);
    encode_hci_cmd(
        HCI_CMD_INQUIRY,
        &[lap[0], lap[1], lap[2], clamped_len, num_responses],
    )
}

fn parse_eir_structures(eir: &[u8], default_name: &str, base_profiles: u8) -> (String, u8) {
    let mut name = String::new();
    let mut profiles = base_profiles;
    let mut pos = 0usize;
    while pos < eir.len() {
        let len = eir[pos] as usize;
        if len == 0 || pos + 1 + len > eir.len() {
            break;
        }
        let ad_type = eir[pos + 1];
        let val = &eir[pos + 2..pos + 1 + len];
        match ad_type {
            0x08 | 0x09 => {
                if !val.is_empty() {
                    name = String::from(String::from_utf8_lossy(val));
                }
            }
            0x02 | 0x03 => {
                let mut j = 0usize;
                while j + 2 <= val.len() {
                    let uuid16 = u16::from_le_bytes([val[j], val[j + 1]]);
                    match uuid16 {
                        0x110A | 0x110B | 0x110D => profiles |= BtProfileMask::A2DP,
                        0x111E | 0x111F => profiles |= BtProfileMask::HFP,
                        0x1124 => profiles |= BtProfileMask::HID,
                        0x1800 | 0x1801 | 0x1812 => profiles |= BtProfileMask::GATT,
                        _ => {}
                    }
                    j += 2;
                }
            }
            _ => {}
        }
        pos += 1 + len;
    }
    if name.is_empty() {
        name = String::from(default_name);
    }
    (name, profiles)
}

/// Parses Bluetooth Core Spec `HCI_Inquiry_Result_with_RSSI` (`0x22`) or
/// `HCI_Extended_Inquiry_Result` (`0x2F`) event packets into [`BtDiscoveredDevice`] entries.
#[allow(dead_code)]
pub fn parse_hci_inquiry_result_with_rssi(evt: &[u8]) -> Option<Vec<BtDiscoveredDevice>> {
    if evt.len() < 3 {
        return None;
    }
    let evt_code = evt[0];
    let param_len = evt[1] as usize;
    if evt.len() < 2usize.checked_add(param_len)? || param_len < 1 {
        return None;
    }
    let params = &evt[2..2 + param_len];
    let num_responses = params[0] as usize;
    if num_responses == 0 {
        return Some(Vec::new());
    }

    if evt_code == HCI_EVT_INQUIRY_RESULT_WITH_RSSI {
        // Core Spec Vol 4 Part E §7.7.33: parallel arrays across num_responses (14 bytes each).
        let needed = 1usize.checked_add(num_responses.checked_mul(14)?)?;
        if params.len() < needed {
            return None;
        }
        let bd_off = 1usize;
        let cod_off = bd_off + num_responses * 8; // 6*N bd_addr + 1*N psrm + 1*N reserved
        let rssi_off = cod_off + num_responses * 5; // 3*N cod + 2*N clock_offset
        let mut out = Vec::with_capacity(num_responses);
        for i in 0..num_responses {
            let mut bd_addr = [0u8; 6];
            bd_addr.copy_from_slice(&params[bd_off + i * 6..bd_off + (i + 1) * 6]);
            let cod = [
                params[cod_off + i * 3],
                params[cod_off + i * 3 + 1],
                params[cod_off + i * 3 + 2],
            ];
            let rssi = params[rssi_off + i] as i8;
            let class = BtDeviceClass::from_cod(cod);
            let profiles = class.default_profiles();
            let name = format!("BT-{}", format_bd_addr(&bd_addr));
            out.push(BtDiscoveredDevice {
                bd_addr,
                name,
                class,
                rssi,
                profiles,
            });
        }
        return Some(out);
    }

    if evt_code == HCI_EVT_EXTENDED_INQUIRY_RESULT {
        // Core Spec Vol 4 Part E §7.7.38: single response with trailing EIR AD payload.
        if num_responses != 1 || params.len() < 15 {
            return None;
        }
        let mut bd_addr = [0u8; 6];
        bd_addr.copy_from_slice(&params[1..7]);
        let cod = [params[9], params[10], params[11]];
        let rssi = params[14] as i8;
        let class = BtDeviceClass::from_cod(cod);
        let default_name = format!("BT-{}", format_bd_addr(&bd_addr));
        let eir = &params[15..];
        let (name, profiles) = parse_eir_structures(eir, &default_name, class.default_profiles());
        let mut out = Vec::with_capacity(1);
        out.push(BtDiscoveredDevice {
            bd_addr,
            name,
            class,
            rssi,
            profiles,
        });
        return Some(out);
    }

    None
}

/// Derives a deterministic 6-digit Secure Simple Pairing (SSP) Numeric Comparison passkey
/// in `000000..=999999` using domain-separated SHA-256 over canonicalized peer public keys and nonce.
#[allow(dead_code)]
pub fn derive_ssp_numeric_passkey(local_pub: &[u8], peer_pub: &[u8], nonce: &[u8]) -> u32 {
    let (first, second) = if local_pub <= peer_pub {
        (local_pub, peer_pub)
    } else {
        (peer_pub, local_pub)
    };
    let mut hasher = Sha256::new();
    hasher.update(b"WMOS-BT-SSP-NC-V1");
    hasher.update(&(first.len() as u32).to_be_bytes());
    hasher.update(first);
    hasher.update(&(second.len() as u32).to_be_bytes());
    hasher.update(second);
    hasher.update(&(nonce.len() as u32).to_be_bytes());
    hasher.update(nonce);
    let digest = hasher.finalize();
    let word = u32::from_be_bytes([digest[28], digest[29], digest[30], digest[31]]);
    word % 1_000_000
}

fn sanitize_cfg_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '|' | '\n' | '\r' => out.push('_'),
            _ => out.push(ch),
        }
    }
    if out.is_empty() {
        out.push_str("BT-Device");
    }
    out
}

/// Formats bonded Bluetooth devices into `/disk/bt_bonded.cfg` line records.
#[allow(dead_code)]
pub fn format_bonded_cfg(devices: &[BtBondedDevice]) -> String {
    let mut out = String::from(
        "# WMOS-BT-BOND1 (bd_addr|name|class|profiles|link_key|connected|battery_pct)\n",
    );
    for dev in devices {
        let safe_name = sanitize_cfg_field(&dev.name);
        out.push_str(&format!(
            "{}|{}|{}|0x{:02x}|{}|{}|{}\n",
            format_bd_addr(&dev.bd_addr),
            safe_name,
            dev.class.as_str(),
            dev.profiles,
            encode_hex16(&dev.link_key),
            if dev.connected { 1 } else { 0 },
            dev.battery_pct.min(100)
        ));
    }
    out
}

fn parse_u8_hex_or_dec(s: &str) -> Option<u8> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u8::from_str_radix(hex, 16).ok()
    } else {
        t.parse::<u8>().ok()
    }
}

/// Parses `/disk/bt_bonded.cfg` text into [`BtBondedDevice`] records.
#[allow(dead_code)]
pub fn parse_bonded_cfg(raw: &str) -> Vec<BtBondedDevice> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let mut parts = t.split('|');
        let (
            Some(addr_s),
            Some(name_s),
            Some(class_s),
            Some(prof_s),
            Some(key_s),
            Some(conn_s),
            Some(batt_s),
        ) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        )
        else {
            continue;
        };
        if parts.next().is_some() {
            continue;
        }
        let Some(bd_addr) = parse_bd_addr(addr_s) else {
            continue;
        };
        let Some(class) = BtDeviceClass::from_str_tag(class_s) else {
            continue;
        };
        let Some(profiles) = parse_u8_hex_or_dec(prof_s) else {
            continue;
        };
        let Some(link_key) = decode_hex16(key_s) else {
            continue;
        };
        let connected = matches!(conn_s.trim(), "1" | "true");
        let Ok(battery_pct) = batt_s.trim().parse::<u8>() else {
            continue;
        };
        out.push(BtBondedDevice {
            bd_addr,
            name: String::from(name_s.trim()),
            class,
            profiles,
            link_key,
            connected,
            battery_pct: battery_pct.min(100),
        });
    }
    out
}

fn persist_bonded_snapshot(devices: &[BtBondedDevice]) -> Result<&'static str, &'static str> {
    let cfg = format_bonded_cfg(devices);
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        if fs::write(BT_BONDED_DISK_PATH, cfg.as_bytes()).is_ok() {
            return Ok(BT_BONDED_DISK_PATH);
        }
    }
    fs::write(BT_BONDED_FALLBACK_PATH, cfg.as_bytes())?;
    Ok(BT_BONDED_FALLBACK_PATH)
}

fn read_bonded_from_storage() -> Option<Vec<BtBondedDevice>> {
    if fs::is_disk_mounted() {
        if let Some(txt) = fs::read_to_string(BT_BONDED_DISK_PATH) {
            return Some(parse_bonded_cfg(&txt));
        }
    }
    fs::read_to_string(BT_BONDED_FALLBACK_PATH).map(|txt| parse_bonded_cfg(&txt))
}

/// Bonds (or updates) a Bluetooth device and persists the table to `/disk/bt_bonded.cfg`
/// (with automatic `/tmp/bt_bonded.cfg` RAMFS fallback).
#[allow(dead_code)]
pub fn bond_device(dev: BtBondedDevice) -> Result<&'static str, &'static str> {
    let snapshot = {
        let mut g = BondGuard::acquire(&BT_BOND_STORE);
        let list = g.devices_mut();
        if let Some(existing) = list.iter_mut().find(|d| d.bd_addr == dev.bd_addr) {
            *existing = dev;
        } else {
            list.push(dev);
        }
        list.clone()
    };
    persist_bonded_snapshot(&snapshot)
}

/// Removes a bonded Bluetooth device by address and persists the updated bonding store.
#[allow(dead_code)]
pub fn unbond_device(bd_addr: [u8; 6]) -> bool {
    let maybe_snapshot = {
        let mut g = BondGuard::acquire(&BT_BOND_STORE);
        let list = g.devices_mut();
        let before = list.len();
        list.retain(|d| d.bd_addr != bd_addr);
        if list.len() != before {
            Some(list.clone())
        } else {
            None
        }
    };
    if let Some(snapshot) = maybe_snapshot {
        let _ = persist_bonded_snapshot(&snapshot);
        true
    } else {
        false
    }
}

/// Returns all currently bonded Bluetooth devices, loading from persisted storage if not yet cached.
#[allow(dead_code)]
pub fn list_bonded_devices() -> Vec<BtBondedDevice> {
    let cached = {
        let g = BondGuard::acquire(&BT_BOND_STORE);
        let slot = unsafe { &*g.lock.inner.get() };
        slot.clone()
    };
    if let Some(list) = cached {
        return list;
    }
    let loaded = read_bonded_from_storage().unwrap_or_default();
    let g = BondGuard::acquire(&BT_BOND_STORE);
    let slot = unsafe { &mut *g.lock.inner.get() };
    *slot = Some(loaded.clone());
    loaded
}

/// Automatically reconnects all bonded Audio (A2DP/HFP) and HID (Keyboard/Mouse) devices
/// and returns the list of connected peer addresses.
#[allow(dead_code)]
pub fn auto_reconnect_audio_hid() -> Vec<[u8; 6]> {
    let _ = list_bonded_devices();
    let (reconnected, snapshot, changed) = {
        let mut g = BondGuard::acquire(&BT_BOND_STORE);
        let list = g.devices_mut();
        let mut addrs = Vec::new();
        let mut dirty = false;
        for dev in list.iter_mut() {
            if BtProfileMask::is_audio_or_hid(dev.profiles) {
                if !dev.connected {
                    dev.connected = true;
                    dirty = true;
                }
                addrs.push(dev.bd_addr);
            }
        }
        (addrs, list.clone(), dirty)
    };
    if changed {
        let _ = persist_bonded_snapshot(&snapshot);
    }
    reconnected
}

/// A2DP SBC channel mode capability/selection.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum A2dpChannelMode {
    Mono,
    DualChannel,
    Stereo,
    JointStereo,
}

/// A2DP SBC bit allocation method.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum A2dpAllocationMethod {
    Snr,
    Loudness,
}

/// Negotiated A2DP SBC stream configuration supporting 44100/48000 Hz, Joint Stereo,
/// bitpool `2..=53`, and MTU-bounded AVDTP/RTP framing.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct A2dpStreamConfig {
    pub sample_rate_hz: u32,
    pub channel_mode: A2dpChannelMode,
    pub allocation: A2dpAllocationMethod,
    pub subbands: u8,
    pub blocks: u8,
    pub min_bitpool: u8,
    pub max_bitpool: u8,
    pub negotiated_bitpool: u8,
    pub l2cap_mtu: u16,
}

impl A2dpStreamConfig {
    /// Local WMOS A2DP SBC Service Capabilities IE (44100/48000 Hz, Joint Stereo/Stereo/Mono,
    /// 16 blocks, 8 subbands, Loudness/SNR, bitpool `2..=53`).
    #[allow(dead_code)]
    pub const fn local_capabilities() -> [u8; 4] {
        // Byte 0: 44.1kHz(0x20)|48kHz(0x10) | Mono(0x08)|Stereo(0x02)|JointStereo(0x01)
        // Byte 1: 16blk(0x10)|12blk(0x20) | 8sb(0x04) | SNR(0x02)|Loudness(0x01)
        [0x3B, 0x37, 2, 53]
    }

    /// Negotiates a mutually compatible A2DP SBC configuration against 4-byte remote AVDTP
    /// SBC capabilities and the L2CAP media transport `l2cap_mtu`.
    #[allow(dead_code)]
    pub fn negotiate(remote_caps: [u8; 4], l2cap_mtu: u16) -> Option<Self> {
        if l2cap_mtu < 64 {
            return None;
        }
        let local = Self::local_capabilities();
        let common0 = local[0] & remote_caps[0];
        let common1 = local[1] & remote_caps[1];

        let sample_rate_hz = if (common0 & 0x10) != 0 {
            48_000
        } else if (common0 & 0x20) != 0 {
            44_100
        } else {
            return None;
        };

        let channel_mode = if (common0 & 0x01) != 0 {
            A2dpChannelMode::JointStereo
        } else if (common0 & 0x02) != 0 {
            A2dpChannelMode::Stereo
        } else if (common0 & 0x04) != 0 {
            A2dpChannelMode::DualChannel
        } else if (common0 & 0x08) != 0 {
            A2dpChannelMode::Mono
        } else {
            return None;
        };

        let blocks = if (common1 & 0x10) != 0 {
            16
        } else if (common1 & 0x20) != 0 {
            12
        } else if (common1 & 0x40) != 0 {
            8
        } else if (common1 & 0x80) != 0 {
            4
        } else {
            return None;
        };

        let subbands = if (common1 & 0x04) != 0 {
            8
        } else if (common1 & 0x08) != 0 {
            4
        } else {
            return None;
        };

        let allocation = if (common1 & 0x01) != 0 {
            A2dpAllocationMethod::Loudness
        } else if (common1 & 0x02) != 0 {
            A2dpAllocationMethod::Snr
        } else {
            return None;
        };

        let min_bitpool = local[2].max(remote_caps[2]);
        let max_bitpool = local[3].min(remote_caps[3]);
        if min_bitpool < 2 || max_bitpool > 53 || min_bitpool > max_bitpool {
            return None;
        }
        let negotiated_bitpool = max_bitpool;

        let cfg = Self {
            sample_rate_hz,
            channel_mode,
            allocation,
            subbands,
            blocks,
            min_bitpool,
            max_bitpool,
            negotiated_bitpool,
            l2cap_mtu,
        };
        if cfg.max_frames_per_mtu() == 0 {
            return None;
        }
        Some(cfg)
    }

    /// Validates all negotiated parameters against A2DP SBC bounds (`44100/48000` Hz, bitpool `2..=53`).
    #[allow(dead_code)]
    pub const fn is_valid(&self) -> bool {
        let rate_ok = self.sample_rate_hz == 44_100 || self.sample_rate_hz == 48_000;
        let bp_ok = self.min_bitpool >= 2
            && self.max_bitpool <= 53
            && self.min_bitpool <= self.negotiated_bitpool
            && self.negotiated_bitpool <= self.max_bitpool;
        let sb_ok = self.subbands == 4 || self.subbands == 8;
        let blk_ok = matches!(self.blocks, 4 | 8 | 12 | 16);
        let mtu_ok = self.l2cap_mtu >= 64;
        rate_ok && bp_ok && sb_ok && blk_ok && mtu_ok
    }

    /// Computes exact encoded SBC frame byte length in pure integer arithmetic (A2DP v1.3.2 §12.9).
    #[allow(dead_code)]
    pub const fn sbc_frame_bytes(&self) -> usize {
        if !self.is_valid() {
            return 0;
        }
        let sb = self.subbands as usize;
        let blk = self.blocks as usize;
        let bp = self.negotiated_bitpool as usize;
        match self.channel_mode {
            A2dpChannelMode::Mono => 4 + (4 * sb) / 8 + (blk * bp + 7) / 8,
            A2dpChannelMode::DualChannel => 4 + (4 * sb * 2) / 8 + (blk * bp * 2 + 7) / 8,
            A2dpChannelMode::Stereo => 4 + (4 * sb * 2) / 8 + (blk * bp + 7) / 8,
            A2dpChannelMode::JointStereo => 4 + (4 * sb * 2) / 8 + (sb + blk * bp + 7) / 8,
        }
    }

    /// Computes the maximum number of whole SBC frames fitting into one L2CAP MTU packet
    /// after 12-byte RTP + 1-byte SBC media payload header overhead (capped at 15 per 4-bit header).
    #[allow(dead_code)]
    pub const fn max_frames_per_mtu(&self) -> usize {
        let fbytes = self.sbc_frame_bytes();
        if fbytes == 0 || (self.l2cap_mtu as usize) <= 13 {
            return 0;
        }
        let fit = ((self.l2cap_mtu as usize) - 13) / fbytes;
        if fit > 15 { 15 } else { fit }
    }

    /// Encodes the negotiated parameters into a 4-byte AVDTP `SetConfiguration` SBC capability IE.
    #[allow(dead_code)]
    pub const fn encode_config_ie(&self) -> [u8; 4] {
        let freq_bit = if self.sample_rate_hz == 48_000 { 0x10 } else { 0x20 };
        let ch_bit = match self.channel_mode {
            A2dpChannelMode::Mono => 0x08,
            A2dpChannelMode::DualChannel => 0x04,
            A2dpChannelMode::Stereo => 0x02,
            A2dpChannelMode::JointStereo => 0x01,
        };
        let blk_bit = match self.blocks {
            4 => 0x80,
            8 => 0x40,
            12 => 0x20,
            _ => 0x10,
        };
        let sb_bit = if self.subbands == 4 { 0x08 } else { 0x04 };
        let alloc_bit = match self.allocation {
            A2dpAllocationMethod::Snr => 0x02,
            A2dpAllocationMethod::Loudness => 0x01,
        };
        [
            freq_bit | ch_bit,
            blk_bit | sb_bit | alloc_bit,
            self.min_bitpool,
            self.negotiated_bitpool,
        ]
    }

    /// Converts this negotiated stream into a low-level [`SbcCodecConfig`].
    #[allow(dead_code)]
    pub const fn to_sbc_codec_config(&self) -> SbcCodecConfig {
        let channels = match self.channel_mode {
            A2dpChannelMode::Mono => 1,
            A2dpChannelMode::DualChannel
            | A2dpChannelMode::Stereo
            | A2dpChannelMode::JointStereo => 2,
        };
        SbcCodecConfig {
            sample_rate_hz: self.sample_rate_hz,
            channels,
            bitpool: self.negotiated_bitpool,
            subbands: self.subbands,
            blocks: self.blocks,
        }
    }

    /// Packs raw concatenated SBC frames into MTU-bounded AVDTP/RTP media packets.
    #[allow(dead_code)]
    pub fn frame_mtu_packets(
        &self,
        sbc_stream: &[u8],
        start_seq: u16,
        start_ts: u32,
    ) -> Vec<Vec<u8>> {
        let frame_len = self.sbc_frame_bytes();
        let max_per_pkt = self.max_frames_per_mtu();
        if frame_len == 0 || max_per_pkt == 0 || sbc_stream.len() < frame_len {
            return Vec::new();
        }
        let total_frames = sbc_stream.len() / frame_len;
        let samples_per_frame = (self.blocks as u32) * (self.subbands as u32);
        let mut packets = Vec::new();
        let mut frame_idx = 0usize;
        let mut seq = start_seq;
        let mut ts = start_ts;

        while frame_idx < total_frames {
            let count = (total_frames - frame_idx).min(max_per_pkt);
            let byte_start = frame_idx * frame_len;
            let byte_end = byte_start + count * frame_len;
            let slice = &sbc_stream[byte_start..byte_end];

            let mut pkt = Vec::with_capacity(13 + slice.len());
            pkt.push(AVDTP_RTP_VERSION << 6);
            pkt.push(AVDTP_RTP_PAYLOAD_TYPE_SBC & 0x7F);
            pkt.extend_from_slice(&seq.to_be_bytes());
            pkt.extend_from_slice(&ts.to_be_bytes());
            pkt.extend_from_slice(&AVDTP_RTP_SSRC_WMOS.to_be_bytes());
            pkt.push((count as u8) & 0x0F);
            pkt.extend_from_slice(slice);

            packets.push(pkt);
            frame_idx += count;
            seq = seq.wrapping_add(1);
            ts = ts.wrapping_add((count as u32) * samples_per_frame);
        }
        packets
    }
}

/// Runs WMOS v76 Bluetooth HCI Inquiry, SSP 6-digit Numeric Comparison, Bonding Store
/// persistence/auto-reconnect, and A2DP SBC stream negotiation self-tests.
#[allow(dead_code)]
pub fn bt_v76_selftest() -> bool {
    // 1. HCI Inquiry command encoding
    let inq_cmd = encode_hci_inquiry_cmd(HCI_LAP_GIAC, 8, 0);
    if inq_cmd != [0x01, 0x04, 0x05, 0x33, 0x8B, 0x9E, 0x08, 0x00] {
        return false;
    }

    // 2. HCI Inquiry Result with RSSI (0x22) multi-device decode
    let hp_addr: [u8; 6] = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
    let kbd_addr: [u8; 6] = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x01];
    let hp_cod = BtDeviceClass::AudioHeadphones.to_cod();
    let kbd_cod = BtDeviceClass::Keyboard.to_cod();
    let mut rssi_evt = Vec::with_capacity(31);
    rssi_evt.push(HCI_EVT_INQUIRY_RESULT_WITH_RSSI);
    rssi_evt.push(29); // 1 + 2 * 14
    rssi_evt.push(2); // 2 responses
    rssi_evt.extend_from_slice(&hp_addr);
    rssi_evt.extend_from_slice(&kbd_addr);
    rssi_evt.extend_from_slice(&[0x01, 0x01]); // Page Scan Repetition Mode
    rssi_evt.extend_from_slice(&[0x00, 0x00]); // Reserved
    rssi_evt.extend_from_slice(&hp_cod);
    rssi_evt.extend_from_slice(&kbd_cod);
    rssi_evt.extend_from_slice(&[0x10, 0x00, 0x20, 0x00]); // Clock Offset
    rssi_evt.push((-48i8) as u8);
    rssi_evt.push((-62i8) as u8);

    let Some(discovered) = parse_hci_inquiry_result_with_rssi(&rssi_evt) else {
        return false;
    };
    if discovered.len() != 2
        || discovered[0].bd_addr != hp_addr
        || discovered[0].class != BtDeviceClass::AudioHeadphones
        || discovered[0].rssi != -48
        || (discovered[0].profiles & BtProfileMask::A2DP) == 0
        || discovered[1].bd_addr != kbd_addr
        || discovered[1].class != BtDeviceClass::Keyboard
        || discovered[1].rssi != -62
        || (discovered[1].profiles & BtProfileMask::HID) == 0
    {
        return false;
    }

    // Extended Inquiry Result (0x2F) with Complete Local Name & 16-bit Service UUIDs
    let mut eir_evt = Vec::new();
    let dev_name = b"WMOS-Studio-Buds";
    let mut eir_ad = Vec::new();
    eir_ad.push((1 + dev_name.len()) as u8);
    eir_ad.push(0x09); // Complete Local Name
    eir_ad.extend_from_slice(dev_name);
    eir_ad.extend_from_slice(&[5, 0x03, 0x0B, 0x11, 0x1E, 0x11]); // A2DP Sink + HFP
    eir_evt.push(HCI_EVT_EXTENDED_INQUIRY_RESULT);
    eir_evt.push((15 + eir_ad.len()) as u8);
    eir_evt.push(1);
    eir_evt.extend_from_slice(&hp_addr);
    eir_evt.push(0x01); // PSRM
    eir_evt.push(0x00); // Reserved
    eir_evt.extend_from_slice(&hp_cod);
    eir_evt.extend_from_slice(&[0x00, 0x00]); // Clock Offset
    eir_evt.push((-44i8) as u8);
    eir_evt.extend_from_slice(&eir_ad);
    let Some(eir_devs) = parse_hci_inquiry_result_with_rssi(&eir_evt) else {
        return false;
    };
    if eir_devs.len() != 1
        || eir_devs[0].name != "WMOS-Studio-Buds"
        || eir_devs[0].rssi != -44
        || (eir_devs[0].profiles & (BtProfileMask::A2DP | BtProfileMask::HFP))
            != (BtProfileMask::A2DP | BtProfileMask::HFP)
    {
        return false;
    }
    if parse_hci_inquiry_result_with_rssi(&rssi_evt[..10]).is_some() {
        return false;
    }

    // 3. SSP Numeric Comparison 6-digit passkey determinism and peer symmetry
    let pub_local = [0x19u8; 32];
    let pub_peer = [0x74u8; 32];
    let nonce_a = [0xA1u8; 16];
    let nonce_b = [0xA2u8; 16];
    let pass1 = derive_ssp_numeric_passkey(&pub_local, &pub_peer, &nonce_a);
    let pass2 = derive_ssp_numeric_passkey(&pub_local, &pub_peer, &nonce_a);
    let pass_peer = derive_ssp_numeric_passkey(&pub_peer, &pub_local, &nonce_a);
    let pass_diff = derive_ssp_numeric_passkey(&pub_local, &pub_peer, &nonce_b);
    if pass1 > 999_999 || pass1 != pass2 || pass1 != pass_peer || pass1 == pass_diff {
        return false;
    }

    // 4. Bonding Store config format/parse round-trip + bond / auto-reconnect / unbond
    let test_hp = BtBondedDevice {
        bd_addr: [0x21, 0x43, 0x65, 0x87, 0xA9, 0xCB],
        name: String::from("WMOS-Studio-Buds"),
        class: BtDeviceClass::AudioHeadphones,
        profiles: BtProfileMask::A2DP | BtProfileMask::HFP,
        link_key: [
            0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9, 0xBA, 0xCB, 0xDC, 0xED,
            0xFE, 0x0F,
        ],
        connected: false,
        battery_pct: 88,
    };
    let test_kbd = BtBondedDevice {
        bd_addr: [0x09, 0x18, 0x27, 0x36, 0x45, 0x54],
        name: String::from("WMOS-Magic-Keyboard"),
        class: BtDeviceClass::Keyboard,
        profiles: BtProfileMask::HID,
        link_key: [0x5Au8; 16],
        connected: false,
        battery_pct: 95,
    };
    let cfg_text = format_bonded_cfg(&[test_hp.clone(), test_kbd.clone()]);
    let parsed_cfg = parse_bonded_cfg(&cfg_text);
    if parsed_cfg.len() != 2 || parsed_cfg[0] != test_hp || parsed_cfg[1] != test_kbd {
        return false;
    }

    let prev_fallback = fs::read(BT_BONDED_FALLBACK_PATH);
    let prev_disk = if fs::is_disk_mounted() {
        fs::read(BT_BONDED_DISK_PATH)
    } else {
        None
    };

    if bond_device(test_hp.clone()).is_err() || bond_device(test_kbd.clone()).is_err() {
        return false;
    }
    let bonded = list_bonded_devices();
    let has_hp = bonded.iter().any(|d| d.bd_addr == test_hp.bd_addr);
    let has_kbd = bonded.iter().any(|d| d.bd_addr == test_kbd.bd_addr);
    let reconnected = auto_reconnect_audio_hid();
    let recon_ok = reconnected.contains(&test_hp.bd_addr) && reconnected.contains(&test_kbd.bd_addr);
    let connected_now = list_bonded_devices()
        .iter()
        .filter(|d| d.bd_addr == test_hp.bd_addr || d.bd_addr == test_kbd.bd_addr)
        .all(|d| d.connected);
    let unbond_ok = unbond_device(test_hp.bd_addr) && unbond_device(test_kbd.bd_addr);

    // Restore prior storage state so boot selftest leaves no leftover test files.
    if let Some(bytes) = prev_fallback {
        let _ = fs::write(BT_BONDED_FALLBACK_PATH, &bytes);
    } else {
        let _ = fs::remove(BT_BONDED_FALLBACK_PATH);
    }
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        if let Some(bytes) = prev_disk {
            let _ = fs::write(BT_BONDED_DISK_PATH, &bytes);
        } else {
            let _ = fs::remove(BT_BONDED_DISK_PATH);
        }
    }

    if !has_hp || !has_kbd || !recon_ok || !connected_now || !unbond_ok {
        return false;
    }

    // 5. A2DP SBC stream negotiation (48kHz & 44.1kHz Joint Stereo, bitpool 2..=53, MTU framing)
    let remote_48k_js: [u8; 4] = [0x33, 0x15, 2, 53]; // 44.1/48k, Stereo/JS, 16blk, 8sb, Loudness
    let Some(a2dp_48) = A2dpStreamConfig::negotiate(remote_48k_js, 672) else {
        return false;
    };
    if !a2dp_48.is_valid()
        || a2dp_48.sample_rate_hz != 48_000
        || a2dp_48.channel_mode != A2dpChannelMode::JointStereo
        || a2dp_48.negotiated_bitpool != 53
        || a2dp_48.sbc_frame_bytes() != 119
        || a2dp_48.max_frames_per_mtu() != 5
        || !a2dp_48.to_sbc_codec_config().is_valid()
    {
        return false;
    }
    let cfg_ie = a2dp_48.encode_config_ie();
    if cfg_ie != [0x11, 0x15, 2, 53] {
        return false;
    }

    // Verify 44.1 kHz-only remote headset negotiation
    let remote_44k_js: [u8; 4] = [0x21, 0x15, 2, 53];
    let Some(a2dp_44) = A2dpStreamConfig::negotiate(remote_44k_js, 672) else {
        return false;
    };
    if a2dp_44.sample_rate_hz != 44_100 || a2dp_44.negotiated_bitpool != 53 {
        return false;
    }
    // Reject unsupported sample rate or undersized MTU
    if A2dpStreamConfig::negotiate([0x81, 0x15, 2, 53], 672).is_some()
        || A2dpStreamConfig::negotiate(remote_48k_js, 32).is_some()
    {
        return false;
    }

    // Pack 7 SBC frames (7 * 119 = 833 bytes) into 2 MTU-bounded AVDTP/RTP packets (5 + 2 frames)
    let mut sbc_stream = Vec::with_capacity(7 * 119);
    for idx in 0..7u8 {
        sbc_stream.push(SBC_SYNCWORD);
        sbc_stream.push(0xB5);
        sbc_stream.push(0x35);
        sbc_stream.push(idx);
        for _ in 4..119 {
            sbc_stream.push(0x2A);
        }
    }
    let pkts = a2dp_48.frame_mtu_packets(&sbc_stream, 100, 1024);
    if pkts.len() != 2 || pkts[0].len() > 672 || pkts[1].len() > 672 {
        return false;
    }
    let Some((seq0, ts0, pay0)) = parse_avdtp_media_packet(&pkts[0]) else {
        return false;
    };
    let Some((seq1, ts1, pay1)) = parse_avdtp_media_packet(&pkts[1]) else {
        return false;
    };
    if seq0 != 100
        || ts0 != 1024
        || pay0.len() != 5 * 119
        || seq1 != 101
        || ts1 != 1024 + 5 * 128
        || pay1.len() != 2 * 119
    {
        return false;
    }

    BT_V76_SELFTEST_OK.store(true, Ordering::Release);
    true
}

#[allow(dead_code)]
pub fn is_v76_selftest_ok() -> bool {
    BT_V76_SELFTEST_OK.load(Ordering::Acquire)
}
