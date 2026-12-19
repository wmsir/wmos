//! USB Bluetooth HCI & BLE Proximity Advertising Framework (`drivers/bt.rs`).
//!
//! Probes USB Bluetooth HCI controllers (USB Class `0xE0` / Subclass `0x01` / Protocol `0x01`),
//! implements Bluetooth Core Spec v5.x HCI Command Packet encoding (`HCI_Reset`, `LE_Set_Scan_Enable`),
//! and decodes BLE `HCI_LE_Advertising_Report` (`0x3E / 0x02`) AD structures & WMOS proximity beacons.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::drivers::xhci;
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
