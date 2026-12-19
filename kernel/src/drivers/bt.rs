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
