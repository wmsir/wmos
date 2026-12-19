//! RFC 6762 mDNS / DNS-SD Discovery & RFC 8010/8011 IPP/2.0 Driverless Printing (`net/ipp.rs`).
//!
//! Implements:
//! - Multicast DNS (`224.0.0.251:5353`) DNS-SD PTR query builder and full response parser
//!   (PTR, SRV, TXT, and A records with RFC 1035 name compression pointer decoding) for
//!   `_ipp._tcp.local` driverless AirPrint/IPP Everywhere printers.
//! - Binary IPP/2.0 encoder and parser supporting `Get-Printer-Attributes` (`0x000B`),
//!   `Print-Job` (`0x0002`), Operation/Job/End attribute group tags (`0x01`/`0x02`/`0x03`),
//!   and trailing document payload framing.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::serial_println;

/// RFC 6762 IPv4 Multicast DNS group address (`224.0.0.251`).
#[allow(dead_code)]
pub const MDNS_ADDR: [u8; 4] = [224, 0, 0, 251];
/// RFC 6762 Multicast DNS UDP port (`5353`).
#[allow(dead_code)]
pub const MDNS_PORT: u16 = 5353;
/// Default IPP TCP/HTTP port (`631`).
#[allow(dead_code)]
pub const IPP_DEFAULT_PORT: u16 = 631;
/// DNS-SD service type for IPP driverless printers.
#[allow(dead_code)]
pub const MDNS_SERVICE_IPP: &str = "_ipp._tcp.local";

/// IPP/2.0 major protocol version byte.
#[allow(dead_code)]
pub const IPP_VERSION_MAJOR: u8 = 2;
/// IPP/2.0 minor protocol version byte.
#[allow(dead_code)]
pub const IPP_VERSION_MINOR: u8 = 0;

/// IPP operation ID: `Print-Job` (`0x0002`).
#[allow(dead_code)]
pub const IPP_OP_PRINT_JOB: u16 = 0x0002;
/// IPP operation ID: `Get-Printer-Attributes` (`0x000B`).
#[allow(dead_code)]
pub const IPP_OP_GET_PRINTER_ATTRS: u16 = 0x000B;

/// IPP status code: `successful-ok` (`0x0000`).
#[allow(dead_code)]
pub const IPP_STATUS_OK: u16 = 0x0000;

/// RFC 8010 attribute group delimiter: Operation Attributes (`0x01`).
#[allow(dead_code)]
pub const IPP_TAG_OPERATION: u8 = 0x01;
/// RFC 8010 attribute group delimiter: Job Attributes (`0x02`).
#[allow(dead_code)]
pub const IPP_TAG_JOB: u8 = 0x02;
/// RFC 8010 attribute group delimiter: End of Attributes (`0x03`).
#[allow(dead_code)]
pub const IPP_TAG_END: u8 = 0x03;
/// RFC 8010 attribute group delimiter: Printer Attributes (`0x04`).
#[allow(dead_code)]
pub const IPP_TAG_PRINTER: u8 = 0x04;

/// RFC 8010 value tag: signed 32-bit integer (`0x21`).
#[allow(dead_code)]
pub const IPP_VAL_INTEGER: u8 = 0x21;
/// RFC 8010 value tag: enumeration (`0x23`).
#[allow(dead_code)]
pub const IPP_VAL_ENUM: u8 = 0x23;
/// RFC 8010 value tag: `textWithoutLanguage` (`0x41`).
#[allow(dead_code)]
pub const IPP_VAL_TEXT: u8 = 0x41;
/// RFC 8010 value tag: `nameWithoutLanguage` (`0x42`).
#[allow(dead_code)]
pub const IPP_VAL_NAME: u8 = 0x42;
/// RFC 8010 value tag: `keyword` (`0x44`).
#[allow(dead_code)]
pub const IPP_VAL_KEYWORD: u8 = 0x44;
/// RFC 8010 value tag: `uri` (`0x45`).
#[allow(dead_code)]
pub const IPP_VAL_URI: u8 = 0x45;
/// RFC 8010 value tag: `charset` (`0x47`).
#[allow(dead_code)]
pub const IPP_VAL_CHARSET: u8 = 0x47;
/// RFC 8010 value tag: `naturalLanguage` (`0x48`).
#[allow(dead_code)]
pub const IPP_VAL_NATURAL_LANG: u8 = 0x48;
/// RFC 8010 value tag: `mimeMediaType` (`0x49`).
#[allow(dead_code)]
pub const IPP_VAL_MIME_TYPE: u8 = 0x49;

const DNS_TYPE_A: u16 = 1;
const DNS_TYPE_PTR: u16 = 12;
const DNS_TYPE_TXT: u16 = 16;
const DNS_TYPE_SRV: u16 = 33;
const DNS_CLASS_IN: u16 = 1;

/// Printer endpoint discovered via RFC 6762 mDNS / DNS-SD (`_ipp._tcp.local`).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredPrinter {
    pub name: String,
    pub host: String,
    pub ip: [u8; 4],
    pub port: u16,
    pub rp_path: String,
    pub pdl_formats: Vec<String>,
}

impl DiscoveredPrinter {
    /// Formats a canonical `ipp://<ip>:<port>/<rp_path>` printer URI.
    #[allow(dead_code)]
    pub fn ipp_uri(&self) -> String {
        let rp = self.rp_path.trim_start_matches('/');
        format!(
            "ipp://{}.{}.{}.{}:{}/{}",
            self.ip[0], self.ip[1], self.ip[2], self.ip[3], self.port, rp
        )
    }
}

/// Decoded single RFC 8010 IPP attribute entry.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IppAttribute {
    pub group_tag: u8,
    pub value_tag: u8,
    pub name: String,
    pub value: Vec<u8>,
}

impl IppAttribute {
    /// Interprets the attribute value bytes as UTF-8 text when valid.
    #[allow(dead_code)]
    pub fn value_as_str(&self) -> Option<&str> {
        core::str::from_utf8(&self.value).ok()
    }

    /// Interprets a 4-byte big-endian `integer` or `enum` IPP attribute value.
    #[allow(dead_code)]
    pub fn value_as_i32(&self) -> Option<i32> {
        if self.value.len() == 4 {
            Some(i32::from_be_bytes([
                self.value[0],
                self.value[1],
                self.value[2],
                self.value[3],
            ]))
        } else {
            None
        }
    }
}

/// Parsed RFC 8010 IPP/2.0 binary message (response or request frame).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IppResponse {
    pub version_major: u8,
    pub version_minor: u8,
    pub status_code: u16,
    pub request_id: u32,
    pub attributes: Vec<IppAttribute>,
    pub document_data: Vec<u8>,
}

impl IppResponse {
    /// Returns `true` for RFC 8011 successful status codes (`0x0000..=0x00FF`).
    #[allow(dead_code)]
    pub fn is_ok(&self) -> bool {
        self.status_code < 0x0100
    }

    /// Finds the first attribute matching `name`.
    #[allow(dead_code)]
    pub fn get_attr(&self, name: &str) -> Option<&IppAttribute> {
        self.attributes.iter().find(|a| a.name == name)
    }
}

/// Encodes a dotted DNS name into RFC 1035 wire labels terminated by `0x00`.
#[allow(dead_code)]
pub fn encode_dns_name(name: &str, out: &mut Vec<u8>) -> bool {
    let trimmed = name.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return false;
    }
    for label in trimmed.split('.') {
        let lb = label.as_bytes();
        if lb.is_empty() || lb.len() > 63 {
            return false;
        }
        out.push(lb.len() as u8);
        out.extend_from_slice(lb);
    }
    out.push(0);
    true
}

/// Decodes an RFC 1035 / RFC 6762 DNS name starting at `offset`, resolving `0xC0` compression pointers.
fn decode_dns_name(pkt: &[u8], offset: usize) -> Option<(String, usize)> {
    let mut cur = offset;
    let mut end_pos: Option<usize> = None;
    let mut jumps = 0usize;
    let mut out = String::new();

    for _ in 0..128 {
        if cur >= pkt.len() {
            return None;
        }
        let len = pkt[cur];
        if len == 0 {
            return Some((out, end_pos.unwrap_or(cur + 1)));
        }
        if (len & 0xC0) == 0xC0 {
            if cur + 2 > pkt.len() {
                return None;
            }
            let ptr = (((len & 0x3F) as usize) << 8) | (pkt[cur + 1] as usize);
            if ptr >= pkt.len() {
                return None;
            }
            if end_pos.is_none() {
                end_pos = Some(cur + 2);
            }
            jumps += 1;
            if jumps > 16 {
                return None;
            }
            cur = ptr;
            continue;
        }
        if (len & 0xC0) != 0 {
            return None;
        }
        let llen = len as usize;
        if cur + 1 + llen > pkt.len() {
            return None;
        }
        if !out.is_empty() {
            out.push('.');
        }
        let label = String::from_utf8_lossy(&pkt[cur + 1..cur + 1 + llen]);
        out.push_str(&label);
        cur += 1 + llen;
    }
    None
}

/// Builds an RFC 6762 mDNS DNS-SD PTR query packet for `service` (e.g. `"_ipp._tcp.local"`).
#[allow(dead_code)]
pub fn build_mdns_query(service: &str) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(64);
    // RFC 6762 Section 18.1: mDNS query header uses Transaction ID = 0, Flags = 0, QDCOUNT = 1.
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ID
    pkt.extend_from_slice(&0u16.to_be_bytes()); // Flags (Standard Query)
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT
    pkt.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT

    if !encode_dns_name(service, &mut pkt) {
        pkt.push(0);
    }
    pkt.extend_from_slice(&DNS_TYPE_PTR.to_be_bytes());
    pkt.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    pkt
}

/// Builds an RFC 6762 mDNS DNS-SD PTR query for `_ipp._tcp.local` printers.
#[allow(dead_code)]
pub fn build_mdns_ipp_query() -> Vec<u8> {
    build_mdns_query(MDNS_SERVICE_IPP)
}

fn parse_txt_rdata(rdata: &[u8]) -> (Option<String>, Vec<String>) {
    let mut rp_path: Option<String> = None;
    let mut pdl_formats: Vec<String> = Vec::new();
    let mut pos = 0usize;

    while pos < rdata.len() {
        let len = rdata[pos] as usize;
        pos += 1;
        if pos + len > rdata.len() {
            break;
        }
        if let Ok(entry) = core::str::from_utf8(&rdata[pos..pos + len]) {
            if let Some((k, v)) = entry.split_once('=') {
                if k.eq_ignore_ascii_case("rp") {
                    rp_path = Some(String::from(v.trim_start_matches('/')));
                } else if k.eq_ignore_ascii_case("pdl") {
                    for fmt in v.split(',') {
                        let f = fmt.trim();
                        if !f.is_empty() {
                            pdl_formats.push(String::from(f));
                        }
                    }
                }
            }
        }
        pos += len;
    }

    (rp_path, pdl_formats)
}

/// Parses an RFC 6762 mDNS DNS-SD response packet (PTR + SRV + TXT + A records) into discovered IPP printers.
#[allow(dead_code)]
pub fn parse_mdns_response(packet: &[u8]) -> Vec<DiscoveredPrinter> {
    if packet.len() < 12 {
        return Vec::new();
    }
    // Response bit (QR = 0x8000) must be set.
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if (flags & 0x8000) == 0 {
        return Vec::new();
    }

    let qdcount = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let ancount = u16::from_be_bytes([packet[6], packet[7]]) as usize;
    let nscount = u16::from_be_bytes([packet[8], packet[9]]) as usize;
    let arcount = u16::from_be_bytes([packet[10], packet[11]]) as usize;
    let total_rrs = ancount.saturating_add(nscount).saturating_add(arcount);

    let mut pos = 12usize;
    for _ in 0..qdcount {
        let Some((_, next_pos)) = decode_dns_name(packet, pos) else {
            return Vec::new();
        };
        if next_pos + 4 > packet.len() {
            return Vec::new();
        }
        pos = next_pos + 4;
    }

    let mut ptr_instances: Vec<String> = Vec::new();
    let mut srv_records: Vec<(String, u16, String)> = Vec::new();
    let mut txt_records: Vec<(String, Option<String>, Vec<String>)> = Vec::new();
    let mut a_records: Vec<(String, [u8; 4])> = Vec::new();

    for _ in 0..total_rrs {
        let Some((rr_name, after_name)) = decode_dns_name(packet, pos) else {
            break;
        };
        if after_name + 10 > packet.len() {
            break;
        }
        let rtype = u16::from_be_bytes([packet[after_name], packet[after_name + 1]]);
        let rclass = u16::from_be_bytes([packet[after_name + 2], packet[after_name + 3]]) & 0x7FFF;
        let rdlength = u16::from_be_bytes([packet[after_name + 8], packet[after_name + 9]]) as usize;
        let rdata_start = after_name + 10;
        let Some(rdata_end) = rdata_start.checked_add(rdlength) else {
            break;
        };
        if rdata_end > packet.len() {
            break;
        }

        if rclass == DNS_CLASS_IN {
            match rtype {
                DNS_TYPE_PTR => {
                    if rr_name.eq_ignore_ascii_case(MDNS_SERVICE_IPP) {
                        if let Some((instance, _)) = decode_dns_name(packet, rdata_start) {
                            if !ptr_instances.iter().any(|n| n.eq_ignore_ascii_case(&instance)) {
                                ptr_instances.push(instance);
                            }
                        }
                    }
                }
                DNS_TYPE_SRV if rdlength >= 6 => {
                    let port = u16::from_be_bytes([packet[rdata_start + 4], packet[rdata_start + 5]]);
                    if let Some((target, _)) = decode_dns_name(packet, rdata_start + 6) {
                        srv_records.push((rr_name, port, target));
                    }
                }
                DNS_TYPE_TXT => {
                    let (rp, pdl) = parse_txt_rdata(&packet[rdata_start..rdata_end]);
                    txt_records.push((rr_name, rp, pdl));
                }
                DNS_TYPE_A if rdlength == 4 => {
                    let ip = [
                        packet[rdata_start],
                        packet[rdata_start + 1],
                        packet[rdata_start + 2],
                        packet[rdata_start + 3],
                    ];
                    a_records.push((rr_name, ip));
                }
                _ => {}
            }
        }
        pos = rdata_end;
    }

    // If an announcement omitted PTR and sent SRV directly for `_ipp._tcp.local`, include it.
    if ptr_instances.is_empty() {
        for (inst, _, _) in &srv_records {
            let lower_ok = inst.len() > MDNS_SERVICE_IPP.len()
                && inst[inst.len() - MDNS_SERVICE_IPP.len()..]
                    .eq_ignore_ascii_case(MDNS_SERVICE_IPP);
            if lower_ok && !ptr_instances.iter().any(|n| n.eq_ignore_ascii_case(inst)) {
                ptr_instances.push(inst.clone());
            }
        }
    }

    let mut printers = Vec::new();
    for instance in ptr_instances {
        let (port, host) = srv_records
            .iter()
            .find(|(n, _, _)| n.eq_ignore_ascii_case(&instance))
            .map(|(_, p, h)| (*p, h.clone()))
            .unwrap_or((IPP_DEFAULT_PORT, String::new()));

        let ip = a_records
            .iter()
            .find(|(h, _)| h.eq_ignore_ascii_case(&host))
            .map(|(_, addr)| *addr)
            .unwrap_or([0, 0, 0, 0]);

        let (rp_path, pdl_formats) = txt_records
            .iter()
            .find(|(n, _, _)| n.eq_ignore_ascii_case(&instance))
            .map(|(_, rp, pdl)| {
                (
                    rp.clone().unwrap_or_else(|| String::from("ipp/print")),
                    pdl.clone(),
                )
            })
            .unwrap_or_else(|| (String::from("ipp/print"), Vec::new()));

        printers.push(DiscoveredPrinter {
            name: instance,
            host,
            ip,
            port,
            rp_path,
            pdl_formats,
        });
    }
    printers
}

fn push_ipp_attr(out: &mut Vec<u8>, value_tag: u8, name: &str, value: &[u8]) {
    let name_bytes = name.as_bytes();
    out.push(value_tag);
    out.extend_from_slice(&(name_bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value);
}

fn push_ipp_header(out: &mut Vec<u8>, op_or_status: u16, req_id: u32) {
    out.push(IPP_VERSION_MAJOR);
    out.push(IPP_VERSION_MINOR);
    out.extend_from_slice(&op_or_status.to_be_bytes());
    out.extend_from_slice(&req_id.to_be_bytes());
}

fn detect_document_mime(doc_bytes: &[u8]) -> &'static str {
    if doc_bytes.starts_with(b"%PDF-") {
        "application/pdf"
    } else if doc_bytes.starts_with(b"RaS2") || doc_bytes.starts_with(b"UNIRAST\0") {
        "image/pwg-raster"
    } else if !doc_bytes.is_empty()
        && doc_bytes
            .iter()
            .all(|&b| b == b'\n' || b == b'\r' || b == b'\t' || (0x20..=0x7E).contains(&b))
    {
        "text/plain"
    } else {
        "application/octet-stream"
    }
}

/// Encodes an RFC 8010/8011 IPP/2.0 `Get-Printer-Attributes` (`0x000B`) binary request packet.
#[allow(dead_code)]
pub fn build_get_printer_attributes(uri: &str, req_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(128 + uri.len());
    push_ipp_header(&mut out, IPP_OP_GET_PRINTER_ATTRS, req_id);
    out.push(IPP_TAG_OPERATION);
    push_ipp_attr(&mut out, IPP_VAL_CHARSET, "attributes-charset", b"utf-8");
    push_ipp_attr(&mut out, IPP_VAL_NATURAL_LANG, "attributes-natural-language", b"en");
    push_ipp_attr(&mut out, IPP_VAL_URI, "printer-uri", uri.as_bytes());
    push_ipp_attr(&mut out, IPP_VAL_KEYWORD, "requested-attributes", b"all");
    out.push(IPP_TAG_END);
    out
}

/// Encodes an RFC 8010/8011 IPP/2.0 `Print-Job` (`0x0002`) binary request packet with attached document bytes.
#[allow(dead_code)]
pub fn build_print_job(uri: &str, job_name: &str, doc_bytes: &[u8], req_id: u32) -> Vec<u8> {
    let mime = detect_document_mime(doc_bytes);
    let mut out = Vec::with_capacity(192 + uri.len() + job_name.len() + doc_bytes.len());
    push_ipp_header(&mut out, IPP_OP_PRINT_JOB, req_id);

    out.push(IPP_TAG_OPERATION);
    push_ipp_attr(&mut out, IPP_VAL_CHARSET, "attributes-charset", b"utf-8");
    push_ipp_attr(&mut out, IPP_VAL_NATURAL_LANG, "attributes-natural-language", b"en");
    push_ipp_attr(&mut out, IPP_VAL_URI, "printer-uri", uri.as_bytes());
    push_ipp_attr(&mut out, IPP_VAL_NAME, "requesting-user-name", b"wmos");
    push_ipp_attr(&mut out, IPP_VAL_NAME, "job-name", job_name.as_bytes());
    push_ipp_attr(&mut out, IPP_VAL_MIME_TYPE, "document-format", mime.as_bytes());

    out.push(IPP_TAG_JOB);
    push_ipp_attr(&mut out, IPP_VAL_INTEGER, "copies", &1i32.to_be_bytes());

    out.push(IPP_TAG_END);
    out.extend_from_slice(doc_bytes);
    out
}

/// Parses an RFC 8010 IPP/2.0 binary response (or request) frame into [`IppResponse`].
///
/// Rejects truncated frames, attributes before an attribute group delimiter, or frames missing the `0x03` end tag.
#[allow(dead_code)]
pub fn parse_ipp_response(raw: &[u8]) -> Option<IppResponse> {
    if raw.len() < 9 {
        return None;
    }
    let version_major = raw[0];
    let version_minor = raw[1];
    if version_major == 0 {
        return None;
    }
    let status_code = u16::from_be_bytes([raw[2], raw[3]]);
    let request_id = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]);

    let mut pos = 8usize;
    let mut current_group: u8 = 0;
    let mut last_name = String::new();
    let mut attributes = Vec::new();

    while pos < raw.len() {
        let tag = raw[pos];
        pos += 1;

        if tag == IPP_TAG_END {
            let document_data = raw[pos..].to_vec();
            return Some(IppResponse {
                version_major,
                version_minor,
                status_code,
                request_id,
                attributes,
                document_data,
            });
        }

        if tag <= 0x0F {
            current_group = tag;
            last_name.clear();
            continue;
        }

        if current_group == 0 {
            return None;
        }
        if pos + 2 > raw.len() {
            return None;
        }
        let name_len = u16::from_be_bytes([raw[pos], raw[pos + 1]]) as usize;
        pos += 2;
        if pos + name_len + 2 > raw.len() {
            return None;
        }
        let name = if name_len == 0 {
            if last_name.is_empty() {
                return None;
            }
            last_name.clone()
        } else {
            let parsed = String::from(String::from_utf8_lossy(&raw[pos..pos + name_len]));
            last_name = parsed.clone();
            parsed
        };
        pos += name_len;

        let val_len = u16::from_be_bytes([raw[pos], raw[pos + 1]]) as usize;
        pos += 2;
        if pos + val_len > raw.len() {
            return None;
        }
        let value = raw[pos..pos + val_len].to_vec();
        pos += val_len;

        attributes.push(IppAttribute {
            group_tag: current_group,
            value_tag: tag,
            name,
            value,
        });
    }

    None
}

fn push_dns_rr_header(out: &mut Vec<u8>, rtype: u16, rclass: u16, ttl: u32, rdlen: u16) {
    out.extend_from_slice(&rtype.to_be_bytes());
    out.extend_from_slice(&rclass.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&rdlen.to_be_bytes());
}

fn build_synthetic_mdns_ipp_response() -> Vec<u8> {
    let mut pkt = Vec::with_capacity(256);
    // Header: ID=0, Flags=0x8400 (QR=1, AA=1), QD=0, AN=1 (PTR), NS=0, AR=3 (SRV, TXT, A).
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0x8400u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&3u16.to_be_bytes());

    // Answer 1: PTR _ipp._tcp.local -> WMOS LaserJet._ipp._tcp.local (compressed pointer to service).
    let svc_offset = pkt.len() as u16;
    let _ = encode_dns_name(MDNS_SERVICE_IPP, &mut pkt);
    let inst_label = b"WMOS LaserJet";
    let ptr_rdlen = (1 + inst_label.len() + 2) as u16;
    push_dns_rr_header(&mut pkt, DNS_TYPE_PTR, DNS_CLASS_IN, 120, ptr_rdlen);
    let inst_offset = pkt.len() as u16;
    pkt.push(inst_label.len() as u8);
    pkt.extend_from_slice(inst_label);
    pkt.extend_from_slice(&(0xC000u16 | svc_offset).to_be_bytes());

    // Additional 1: SRV <ptr to instance> -> port 631, target laserjet.local
    pkt.extend_from_slice(&(0xC000u16 | inst_offset).to_be_bytes());
    let mut target_wire = Vec::new();
    let _ = encode_dns_name("laserjet.local", &mut target_wire);
    push_dns_rr_header(
        &mut pkt,
        DNS_TYPE_SRV,
        DNS_CLASS_IN | 0x8000,
        120,
        (6 + target_wire.len()) as u16,
    );
    pkt.extend_from_slice(&0u16.to_be_bytes()); // priority
    pkt.extend_from_slice(&0u16.to_be_bytes()); // weight
    pkt.extend_from_slice(&IPP_DEFAULT_PORT.to_be_bytes()); // port = 631
    let host_offset = pkt.len() as u16;
    pkt.extend_from_slice(&target_wire);

    // Additional 2: TXT <ptr to instance> -> txtvers=1, rp=ipp/print, pdl=application/pdf,image/pwg-raster
    pkt.extend_from_slice(&(0xC000u16 | inst_offset).to_be_bytes());
    let txt_entries: [&[u8]; 3] = [
        b"txtvers=1",
        b"rp=ipp/print",
        b"pdl=application/pdf,image/pwg-raster",
    ];
    let mut txt_wire = Vec::new();
    for entry in txt_entries {
        txt_wire.push(entry.len() as u8);
        txt_wire.extend_from_slice(entry);
    }
    push_dns_rr_header(
        &mut pkt,
        DNS_TYPE_TXT,
        DNS_CLASS_IN | 0x8000,
        120,
        txt_wire.len() as u16,
    );
    pkt.extend_from_slice(&txt_wire);

    // Additional 3: A <ptr to host> -> 192.168.1.50
    pkt.extend_from_slice(&(0xC000u16 | host_offset).to_be_bytes());
    push_dns_rr_header(&mut pkt, DNS_TYPE_A, DNS_CLASS_IN | 0x8000, 120, 4);
    pkt.extend_from_slice(&[192, 168, 1, 50]);

    pkt
}

/// Self-test verifying mDNS `_ipp._tcp.local` query/response discovery and IPP/2.0 `Get-Printer-Attributes` & `Print-Job` packets.
#[allow(dead_code)]
pub fn ipp_selftest() -> bool {
    // 1. Validate mDNS PTR query builder for `_ipp._tcp.local`.
    let query = build_mdns_ipp_query();
    if query.len() < 12 + 4 || u16::from_be_bytes([query[4], query[5]]) != 1 {
        return false;
    }
    let Some((qname, q_end)) = decode_dns_name(&query, 12) else {
        return false;
    };
    if qname != MDNS_SERVICE_IPP || q_end + 4 != query.len() {
        return false;
    }
    let qtype = u16::from_be_bytes([query[q_end], query[q_end + 1]]);
    let qclass = u16::from_be_bytes([query[q_end + 2], query[q_end + 3]]);
    if qtype != DNS_TYPE_PTR || qclass != DNS_CLASS_IN {
        return false;
    }

    // 2. Parse synthetic RFC 6762 mDNS response with DNS compression pointers -> DiscoveredPrinter.
    let mdns_resp = build_synthetic_mdns_ipp_response();
    let printers = parse_mdns_response(&mdns_resp);
    if printers.len() != 1 {
        return false;
    }
    let p = &printers[0];
    if p.ip != [192, 168, 1, 50]
        || p.port != IPP_DEFAULT_PORT
        || p.host != "laserjet.local"
        || p.rp_path != "ipp/print"
        || p.pdl_formats.len() != 2
        || p.pdl_formats[0] != "application/pdf"
        || p.pdl_formats[1] != "image/pwg-raster"
    {
        return false;
    }

    // 3. Build and round-trip parse IPP/2.0 Get-Printer-Attributes request.
    let uri = p.ipp_uri();
    let get_attrs_pkt = build_get_printer_attributes(&uri, 101);
    let Some(parsed_attrs) = parse_ipp_response(&get_attrs_pkt) else {
        return false;
    };
    if parsed_attrs.version_major != IPP_VERSION_MAJOR
        || parsed_attrs.version_minor != IPP_VERSION_MINOR
        || parsed_attrs.status_code != IPP_OP_GET_PRINTER_ATTRS
        || parsed_attrs.request_id != 101
        || parsed_attrs.get_attr("printer-uri").and_then(|a| a.value_as_str()) != Some(uri.as_str())
    {
        return false;
    }

    // 4. Build and round-trip parse IPP/2.0 Print-Job request with embedded PDF document payload.
    let sample_pdf = b"%PDF-1.4\nWMOS-IPP-SELFTEST\n%%EOF";
    let print_pkt = build_print_job(&uri, "wmos-test.pdf", sample_pdf, 102);
    let Some(parsed_job) = parse_ipp_response(&print_pkt) else {
        return false;
    };
    if parsed_job.status_code != IPP_OP_PRINT_JOB
        || parsed_job.request_id != 102
        || parsed_job.get_attr("job-name").and_then(|a| a.value_as_str()) != Some("wmos-test.pdf")
        || parsed_job.get_attr("document-format").and_then(|a| a.value_as_str()) != Some("application/pdf")
        || parsed_job.get_attr("copies").and_then(|a| a.value_as_i32()) != Some(1)
        || parsed_job.document_data.as_slice() != sample_pdf
    {
        return false;
    }

    // 5. Build and parse a successful IPP/2.0 Print-Job server response (status 0x0000, job-id = 42).
    let mut ipp_reply = Vec::with_capacity(128);
    push_ipp_header(&mut ipp_reply, IPP_STATUS_OK, 102);
    ipp_reply.push(IPP_TAG_OPERATION);
    push_ipp_attr(&mut ipp_reply, IPP_VAL_CHARSET, "attributes-charset", b"utf-8");
    push_ipp_attr(&mut ipp_reply, IPP_VAL_NATURAL_LANG, "attributes-natural-language", b"en");
    push_ipp_attr(&mut ipp_reply, IPP_VAL_TEXT, "status-message", b"successful-ok");
    ipp_reply.push(IPP_TAG_JOB);
    push_ipp_attr(&mut ipp_reply, IPP_VAL_INTEGER, "job-id", &42i32.to_be_bytes());
    push_ipp_attr(&mut ipp_reply, IPP_VAL_ENUM, "job-state", &5i32.to_be_bytes());
    ipp_reply.push(IPP_TAG_END);

    let Some(parsed_reply) = parse_ipp_response(&ipp_reply) else {
        return false;
    };
    if !parsed_reply.is_ok()
        || parsed_reply.request_id != 102
        || parsed_reply.get_attr("job-id").and_then(|a| a.value_as_i32()) != Some(42)
    {
        return false;
    }

    // 6. Negative boundary checks: truncated packet & missing end-of-attributes delimiter must fail.
    if parse_ipp_response(&[2, 0, 0, 0]).is_some() {
        return false;
    }
    if parse_ipp_response(&ipp_reply[..ipp_reply.len() - 1]).is_some() {
        return false;
    }

    serial_println!(
        "[wmos] ipp ok mdns_printer={} uri={} pdl={} print_job_bytes={} job_id=42",
        p.name,
        uri,
        p.pdl_formats.len(),
        print_pkt.len()
    );
    true
}
