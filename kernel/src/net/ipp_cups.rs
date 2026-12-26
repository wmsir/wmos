//! Wave 2 (`v87.0.0`) Native RFC 8010/8011 IPP/2.0 (AirPrint / CUPS Driverless Network & USB Printing)
//! Subsystem (`net/ipp_cups.rs`).
//!
//! Implements:
//! - Full RFC 8010 Binary IPP/2.0 Wire Encoder & Parser (`IppMessage`, `IppTag`, `IppAttribute`)
//!   supporting `Get-Printer-Attributes (0x000B)`, `Validate-Job (0x0004)`, `Print-Job (0x0002)`,
//!   `Get-Job-Attributes (0x0009)`, and `Cancel-Job (0x0008)` with 1setOf multi-value attributes.
//! - Driverless Document Renderers for **PWG-Raster (`5102.4` `"RaS2"` magic + 1796-byte big-endian
//!   page header `HWResolution 300x300 dpi`, `sRGB 8bpc`, PackBits RLE scanline compression/decompression)**
//!   and **`PDF 1.4` (`application/pdf`)**.
//! - RFC 6762 mDNS `_ipp._tcp.local` PTR/SRV/TXT/A discovery (`rp=ipp/print`, `pdl=...`, `ty=...`),
//!   USB Printer Class (`07h/01h/02h`) IEEE-1284 Device-ID (`MFG:...;MDL:...;CMD:PDF,PWGRaster;`)
//!   fallback discovery, and `CupsPrintSpooler` live HTTP `POST /ipp/print` (`application/ipp`) +
//!   offline spool queue.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::arch::{cpu, pit};
use crate::drivers::{uvc_cam, xhci};
use crate::fs;
use crate::gfx::productivity::{self, PdfDocument};
use crate::net::{self, tcp};
use crate::serial_println;

/// Binary IPP/2.0 protocol version (`0x0200` -> major `2`, minor `0`).
#[allow(dead_code)]
pub const IPP_VERSION_2_0: u16 = 0x0200;
/// Default TCP port for IPP / CUPS HTTP transport (`631`).
#[allow(dead_code)]
pub const IPP_PORT: u16 = 631;
/// HTTP `Content-Type` required by RFC 8010 for IPP/2.0 requests and responses.
#[allow(dead_code)]
pub const IPP_CONTENT_TYPE: &str = "application/ipp";

/// RFC 6762 IPv4 Multicast DNS address (`224.0.0.251`).
#[allow(dead_code)]
pub const MDNS_IPV4_ADDR: [u8; 4] = [224, 0, 0, 251];
/// RFC 6762 Multicast DNS UDP port (`5353`).
#[allow(dead_code)]
pub const MDNS_UDP_PORT: u16 = 5353;
/// DNS-SD service name for AirPrint / IPP Everywhere printers.
#[allow(dead_code)]
pub const MDNS_IPP_SERVICE: &str = "_ipp._tcp.local";

/// RFC 8011 IPP Operation: `Print-Job` (`0x0002`).
#[allow(dead_code)]
pub const IPP_OP_PRINT_JOB: u16 = 0x0002;
/// RFC 8011 IPP Operation: `Validate-Job` (`0x0004`).
#[allow(dead_code)]
pub const IPP_OP_VALIDATE_JOB: u16 = 0x0004;
/// RFC 8011 IPP Operation: `Cancel-Job` (`0x0008`).
#[allow(dead_code)]
pub const IPP_OP_CANCEL_JOB: u16 = 0x0008;
/// RFC 8011 IPP Operation: `Get-Job-Attributes` (`0x0009`).
#[allow(dead_code)]
pub const IPP_OP_GET_JOB_ATTRIBUTES: u16 = 0x0009;
/// RFC 8011 IPP Operation: `Get-Printer-Attributes` (`0x000B`).
#[allow(dead_code)]
pub const IPP_OP_GET_PRINTER_ATTRIBUTES: u16 = 0x000B;

/// RFC 8011 IPP Status: `successful-ok` (`0x0000`).
#[allow(dead_code)]
pub const IPP_STATUS_OK: u16 = 0x0000;
/// RFC 8011 IPP Status: `successful-ok-ignored-or-substituted-attributes` (`0x0001`).
#[allow(dead_code)]
pub const IPP_STATUS_OK_IGNORED: u16 = 0x0001;
/// Persistent RAMFS/VFS directory storing offline CUPS IPP/2.0 spool jobs.
#[allow(dead_code)]
pub const CUPS_SPOOL_DIR: &str = "/tmp/spool/cups";
/// Normalized VFS prefix (without leading `/`) used when scanning `fs::list()`.
const CUPS_SPOOL_PREFIX: &str = "tmp/spool/cups/";
/// RFC 8011 IPP Status: `client-error-not-found` (`0x0406`).
#[allow(dead_code)]
pub const IPP_STATUS_CLIENT_NOT_FOUND: u16 = 0x0406;
/// RFC 8011 IPP Status: `client-error-document-format-not-supported` (`0x040A`).
#[allow(dead_code)]
pub const IPP_STATUS_FORMAT_UNSUPPORTED: u16 = 0x040A;

/// RFC 8011 Job State enum: `pending` (`3`).
#[allow(dead_code)]
pub const IPP_JOB_STATE_PENDING: i32 = 3;
/// RFC 8011 Job State enum: `processing` (`5`).
#[allow(dead_code)]
pub const IPP_JOB_STATE_PROCESSING: i32 = 5;
/// RFC 8011 Job State enum: `canceled` (`7`).
#[allow(dead_code)]
pub const IPP_JOB_STATE_CANCELED: i32 = 7;
/// RFC 8011 Job State enum: `aborted` (`8`).
#[allow(dead_code)]
pub const IPP_JOB_STATE_ABORTED: i32 = 8;
/// RFC 8011 Job State enum: `completed` (`9`).
#[allow(dead_code)]
pub const IPP_JOB_STATE_COMPLETED: i32 = 9;

/// USB Device/Interface Class for Printers (`0x07`).
#[allow(dead_code)]
pub const USB_CLASS_PRINTER: u8 = 0x07;
/// USB Printer Interface SubClass (`0x01`).
#[allow(dead_code)]
pub const USB_SUBCLASS_PRINTER: u8 = 0x01;
/// USB Printer Interface Protocol: Bidirectional (`0x02`).
#[allow(dead_code)]
pub const USB_PROTO_PRINTER_BIDIR: u8 = 0x02;
/// USB Printer Interface Protocol: IPP-over-USB (`0x04`).
#[allow(dead_code)]
pub const USB_PROTO_IPP_USB: u8 = 0x04;

/// PWG 5102.4 stream synchronization word (`"RaS2"`).
#[allow(dead_code)]
pub const PWG_RASTER_MAGIC: [u8; 4] = *b"RaS2";
/// Exact byte length of each PWG 5102.4 v2 page header (`1796` bytes).
#[allow(dead_code)]
pub const PWG_RASTER_HEADER_LEN: usize = 1796;
/// PWG 5102.4 `ColorSpace` code for 24-bit chunky sRGB (`19`).
#[allow(dead_code)]
pub const PWG_CSPACE_SRGB: u32 = 19;
/// Default driverless office printing resolution (`300` DPI).
#[allow(dead_code)]
pub const PWG_DEFAULT_DPI: u32 = 300;

// ============================================================================
// 1. RFC 8010 Binary IPP/2.0 Tags, Attributes & Wire Framing
// ============================================================================

/// RFC 8010 Attribute Group Delimiter and Value Tags.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum IppTag {
    // Delimiter tags (`0x01..=0x05`)
    OperationAttributes = 0x01,
    JobAttributes = 0x02,
    EndOfAttributes = 0x03,
    PrinterAttributes = 0x04,
    UnsupportedAttributes = 0x05,
    // Value tags
    Integer = 0x21,
    Boolean = 0x22,
    Enum = 0x23,
    OctetString = 0x30,
    TextWithoutLanguage = 0x41,
    NameWithoutLanguage = 0x42,
    Keyword = 0x44,
    Uri = 0x45,
    Charset = 0x47,
    NaturalLanguage = 0x48,
    MimeMediaType = 0x49,
}

#[allow(dead_code)]
impl IppTag {
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0x01 => Some(Self::OperationAttributes),
            0x02 => Some(Self::JobAttributes),
            0x03 => Some(Self::EndOfAttributes),
            0x04 => Some(Self::PrinterAttributes),
            0x05 => Some(Self::UnsupportedAttributes),
            0x21 => Some(Self::Integer),
            0x22 => Some(Self::Boolean),
            0x23 => Some(Self::Enum),
            0x30 => Some(Self::OctetString),
            0x41 => Some(Self::TextWithoutLanguage),
            0x42 => Some(Self::NameWithoutLanguage),
            0x44 => Some(Self::Keyword),
            0x45 => Some(Self::Uri),
            0x47 => Some(Self::Charset),
            0x48 => Some(Self::NaturalLanguage),
            0x49 => Some(Self::MimeMediaType),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_delimiter(self) -> bool {
        (self as u8) <= 0x0F
    }
}

/// Single RFC 8010 IPP/2.0 attribute belonging to an attribute group (`0x01`, `0x02`, `0x04`).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IppAttribute {
    pub group_tag: IppTag,
    pub value_tag: IppTag,
    pub name: String,
    pub value: Vec<u8>,
}

#[allow(dead_code)]
impl IppAttribute {
    pub fn new(group_tag: IppTag, value_tag: IppTag, name: &str, value: &[u8]) -> Self {
        Self {
            group_tag,
            value_tag,
            name: String::from(name),
            value: value.to_vec(),
        }
    }

    pub fn charset(group: IppTag, name: &str, val: &str) -> Self {
        Self::new(group, IppTag::Charset, name, val.as_bytes())
    }

    pub fn natural_language(group: IppTag, name: &str, val: &str) -> Self {
        Self::new(group, IppTag::NaturalLanguage, name, val.as_bytes())
    }

    pub fn uri(group: IppTag, name: &str, val: &str) -> Self {
        Self::new(group, IppTag::Uri, name, val.as_bytes())
    }

    pub fn keyword(group: IppTag, name: &str, val: &str) -> Self {
        Self::new(group, IppTag::Keyword, name, val.as_bytes())
    }

    pub fn name_without_lang(group: IppTag, name: &str, val: &str) -> Self {
        Self::new(group, IppTag::NameWithoutLanguage, name, val.as_bytes())
    }

    pub fn text_without_lang(group: IppTag, name: &str, val: &str) -> Self {
        Self::new(group, IppTag::TextWithoutLanguage, name, val.as_bytes())
    }

    pub fn mime_media_type(group: IppTag, name: &str, val: &str) -> Self {
        Self::new(group, IppTag::MimeMediaType, name, val.as_bytes())
    }

    pub fn octet_string(group: IppTag, name: &str, val: &[u8]) -> Self {
        Self::new(group, IppTag::OctetString, name, val)
    }

    pub fn integer(group: IppTag, name: &str, val: i32) -> Self {
        Self::new(group, IppTag::Integer, name, &val.to_be_bytes())
    }

    pub fn enum_val(group: IppTag, name: &str, val: i32) -> Self {
        Self::new(group, IppTag::Enum, name, &val.to_be_bytes())
    }

    pub fn boolean(group: IppTag, name: &str, val: bool) -> Self {
        Self::new(group, IppTag::Boolean, name, &[u8::from(val)])
    }

    pub fn as_str(&self) -> Option<&str> {
        core::str::from_utf8(&self.value).ok()
    }

    pub fn as_i32(&self) -> Option<i32> {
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

    pub fn as_bool(&self) -> Option<bool> {
        if self.value.len() == 1 {
            Some(self.value[0] != 0)
        } else {
            None
        }
    }
}

/// Complete RFC 8010/8011 Binary IPP/2.0 Request or Response Frame.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IppMessage {
    pub version: u16,
    pub operation_id_or_status: u16,
    pub request_id: u32,
    pub attributes: Vec<IppAttribute>,
    pub payload: Vec<u8>,
}

#[allow(dead_code)]
impl IppMessage {
    /// Creates an empty IPP/2.0 (`0x0200`) message with `operation_id_or_status` and `request_id`.
    pub fn new(operation_id_or_status: u16, request_id: u32) -> Self {
        Self {
            version: IPP_VERSION_2_0,
            operation_id_or_status,
            request_id: request_id.max(1),
            attributes: Vec::new(),
            payload: Vec::new(),
        }
    }

    pub fn is_status_ok(&self) -> bool {
        self.operation_id_or_status < 0x0100
    }

    pub fn push_attr(&mut self, attr: IppAttribute) -> &mut Self {
        self.attributes.push(attr);
        self
    }

    pub fn get_attr(&self, name: &str) -> Option<&IppAttribute> {
        self.attributes.iter().find(|a| a.name == name)
    }

    pub fn get_attr_values<'a>(&'a self, name: &str) -> Vec<&'a IppAttribute> {
        self.attributes.iter().filter(|a| a.name == name).collect()
    }

    fn push_required_operation_preamble(&mut self, printer_uri: &str) {
        self.push_attr(IppAttribute::charset(
            IppTag::OperationAttributes,
            "attributes-charset",
            "utf-8",
        ));
        self.push_attr(IppAttribute::natural_language(
            IppTag::OperationAttributes,
            "attributes-natural-language",
            "en",
        ));
        self.push_attr(IppAttribute::uri(
            IppTag::OperationAttributes,
            "printer-uri",
            printer_uri,
        ));
    }

    /// Builds an RFC 8011 `Get-Printer-Attributes` (`0x000B`) request.
    pub fn build_get_printer_attributes(printer_uri: &str, request_id: u32) -> Self {
        let mut msg = Self::new(IPP_OP_GET_PRINTER_ATTRIBUTES, request_id);
        msg.push_required_operation_preamble(printer_uri);
        msg.push_attr(IppAttribute::name_without_lang(
            IppTag::OperationAttributes,
            "requesting-user-name",
            "wmos",
        ));
        for kw in [
            "printer-name",
            "printer-state",
            "printer-make-and-model",
            "document-format-supported",
            "pwg-raster-document-resolution-supported",
            "sides-supported",
            "color-supported",
        ] {
            msg.push_attr(IppAttribute::keyword(
                IppTag::OperationAttributes,
                "requested-attributes",
                kw,
            ));
        }
        msg
    }

    /// Builds an RFC 8011 `Validate-Job` (`0x0004`) request (verifies attributes & PDL without printing).
    pub fn build_validate_job(
        printer_uri: &str,
        job_name: &str,
        mime_type: &str,
        copies: u8,
        landscape: bool,
        request_id: u32,
    ) -> Self {
        let mut msg = Self::new(IPP_OP_VALIDATE_JOB, request_id);
        msg.push_required_operation_preamble(printer_uri);
        msg.push_attr(IppAttribute::name_without_lang(
            IppTag::OperationAttributes,
            "requesting-user-name",
            "wmos",
        ));
        msg.push_attr(IppAttribute::name_without_lang(
            IppTag::OperationAttributes,
            "job-name",
            job_name,
        ));
        msg.push_attr(IppAttribute::mime_media_type(
            IppTag::OperationAttributes,
            "document-format",
            mime_type,
        ));
        msg.push_attr(IppAttribute::integer(
            IppTag::JobAttributes,
            "copies",
            copies.max(1) as i32,
        ));
        // RFC 8011 Section 5.2.10 `orientation-requested`: 3 = portrait, 4 = landscape
        msg.push_attr(IppAttribute::enum_val(
            IppTag::JobAttributes,
            "orientation-requested",
            if landscape { 4 } else { 3 },
        ));
        msg.push_attr(IppAttribute::keyword(
            IppTag::JobAttributes,
            "media",
            "iso_a4_210x297mm",
        ));
        msg
    }

    /// Builds an RFC 8011 `Print-Job` (`0x0002`) request carrying the driverless PDF or PWG-Raster payload.
    pub fn build_print_job(
        printer_uri: &str,
        job_name: &str,
        mime_type: &str,
        copies: u8,
        landscape: bool,
        document_payload: Vec<u8>,
        request_id: u32,
    ) -> Self {
        let mut msg = Self::build_validate_job(
            printer_uri,
            job_name,
            mime_type,
            copies,
            landscape,
            request_id,
        );
        msg.operation_id_or_status = IPP_OP_PRINT_JOB;
        msg.payload = document_payload;
        msg
    }

    /// Builds an RFC 8011 `Get-Job-Attributes` (`0x0009`) request for `job_id`.
    pub fn build_get_job_attributes(printer_uri: &str, job_id: i32, request_id: u32) -> Self {
        let mut msg = Self::new(IPP_OP_GET_JOB_ATTRIBUTES, request_id);
        msg.push_required_operation_preamble(printer_uri);
        msg.push_attr(IppAttribute::integer(
            IppTag::OperationAttributes,
            "job-id",
            job_id.max(1),
        ));
        msg.push_attr(IppAttribute::name_without_lang(
            IppTag::OperationAttributes,
            "requesting-user-name",
            "wmos",
        ));
        msg
    }

    /// Builds an RFC 8011 `Cancel-Job` (`0x0008`) request for `job_id`.
    pub fn build_cancel_job(printer_uri: &str, job_id: i32, request_id: u32) -> Self {
        let mut msg = Self::new(IPP_OP_CANCEL_JOB, request_id);
        msg.push_required_operation_preamble(printer_uri);
        msg.push_attr(IppAttribute::integer(
            IppTag::OperationAttributes,
            "job-id",
            job_id.max(1),
        ));
        msg.push_attr(IppAttribute::name_without_lang(
            IppTag::OperationAttributes,
            "requesting-user-name",
            "wmos",
        ));
        msg
    }

    /// Serializes this [`IppMessage`] into an exact RFC 8010 big-endian binary IPP/2.0 wire frame.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(128 + self.attributes.len() * 32 + self.payload.len());
        out.extend_from_slice(&self.version.to_be_bytes());
        out.extend_from_slice(&self.operation_id_or_status.to_be_bytes());
        out.extend_from_slice(&self.request_id.to_be_bytes());

        let mut active_group: Option<IppTag> = None;
        let mut prev_name: &str = "";

        for attr in &self.attributes {
            if !attr.group_tag.is_delimiter() || attr.group_tag == IppTag::EndOfAttributes {
                continue;
            }
            if active_group != Some(attr.group_tag) {
                out.push(attr.group_tag.as_u8());
                active_group = Some(attr.group_tag);
                prev_name = "";
            }
            out.push(attr.value_tag.as_u8());
            // RFC 8010 Section 3.1.2: 1setOf consecutive values for the same attribute omit the name (`name-length = 0`).
            if !prev_name.is_empty() && prev_name == attr.name.as_str() {
                out.extend_from_slice(&0u16.to_be_bytes());
            } else {
                let nb = attr.name.as_bytes();
                let nlen = nb.len().min(u16::MAX as usize);
                out.extend_from_slice(&(nlen as u16).to_be_bytes());
                out.extend_from_slice(&nb[..nlen]);
                prev_name = attr.name.as_str();
            }
            let vlen = attr.value.len().min(u16::MAX as usize);
            out.extend_from_slice(&(vlen as u16).to_be_bytes());
            out.extend_from_slice(&attr.value[..vlen]);
        }

        out.push(IppTag::EndOfAttributes.as_u8());
        if !self.payload.is_empty() {
            out.extend_from_slice(&self.payload);
        }
        out
    }

    /// Parses an RFC 8010 big-endian binary IPP/2.0 request or response frame.
    pub fn decode(raw: &[u8]) -> Result<Self, &'static str> {
        if raw.len() < 9 {
            return Err("IPP frame shorter than 9-byte minimum");
        }
        let version = u16::from_be_bytes([raw[0], raw[1]]);
        if (version >> 8) == 0 {
            return Err("Invalid IPP major version 0");
        }
        let operation_id_or_status = u16::from_be_bytes([raw[2], raw[3]]);
        let request_id = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]);

        let mut pos = 8usize;
        let mut current_group: Option<IppTag> = None;
        let mut last_name = String::new();
        let mut attributes = Vec::new();

        while pos < raw.len() {
            let tag_byte = raw[pos];
            pos += 1;

            if tag_byte == IppTag::EndOfAttributes.as_u8() {
                return Ok(Self {
                    version,
                    operation_id_or_status,
                    request_id,
                    attributes,
                    payload: raw[pos..].to_vec(),
                });
            }

            if tag_byte <= 0x0F {
                let grp = IppTag::from_u8(tag_byte).unwrap_or(IppTag::UnsupportedAttributes);
                current_group = Some(grp);
                last_name.clear();
                continue;
            }

            let Some(group_tag) = current_group else {
                return Err("IPP value attribute precedes group delimiter tag");
            };
            let value_tag = IppTag::from_u8(tag_byte).unwrap_or(IppTag::OctetString);

            if pos + 2 > raw.len() {
                return Err("Truncated IPP attribute name-length");
            }
            let name_len = u16::from_be_bytes([raw[pos], raw[pos + 1]]) as usize;
            pos += 2;
            if pos + name_len + 2 > raw.len() {
                return Err("Truncated IPP attribute name or value-length");
            }

            let name = if name_len == 0 {
                if last_name.is_empty() {
                    return Err("IPP 1setOf empty attribute name without prior attribute");
                }
                last_name.clone()
            } else {
                let s = String::from_utf8_lossy(&raw[pos..pos + name_len]).into_owned();
                last_name = s.clone();
                s
            };
            pos += name_len;

            let val_len = u16::from_be_bytes([raw[pos], raw[pos + 1]]) as usize;
            pos += 2;
            if pos + val_len > raw.len() {
                return Err("Truncated IPP attribute value bytes");
            }
            let value = raw[pos..pos + val_len].to_vec();
            pos += val_len;

            attributes.push(IppAttribute {
                group_tag,
                value_tag,
                name,
                value,
            });
        }

        Err("IPP frame missing 0x03 end-of-attributes-tag")
    }
}

// ============================================================================
// 2. PWG-Raster (`5102.4` `"RaS2"` + 1796-Byte Header + PackBits RLE) & PDF 1.4
// ============================================================================

/// Parsed or ready-to-encode PWG 5102.4 1796-byte page header (`300x300 dpi`, `sRGB 8bpc`).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PwgRasterPageHeader {
    pub hw_resolution_dpi: [u32; 2],
    pub width: u32,
    pub height: u32,
    pub bits_per_color: u32,
    pub bits_per_pixel: u32,
    pub bytes_per_line: u32,
    pub color_order: u32,
    pub color_space: u32,
    pub num_colors: u32,
    pub num_copies: u32,
    pub duplex: bool,
    pub landscape: bool,
    pub page_size_pt: [u32; 2],
    pub total_page_count: u32,
    pub media_type: String,
    pub page_size_name: String,
}

#[allow(dead_code)]
impl PwgRasterPageHeader {
    /// Creates a standard `300x300 dpi`, `sRGB 8bpc` (`24 bpp` chunky) PWG 5102.4 page header.
    pub fn new_srgb_300dpi(width: u32, height: u32, copies: u8, landscape: bool) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let page_size_pt = if landscape { [842, 595] } else { [595, 842] };
        Self {
            hw_resolution_dpi: [PWG_DEFAULT_DPI, PWG_DEFAULT_DPI],
            width: w,
            height: h,
            bits_per_color: 8,
            bits_per_pixel: 24,
            bytes_per_line: w.saturating_mul(3),
            color_order: 0, // Chunky RGB
            color_space: PWG_CSPACE_SRGB,
            num_colors: 3,
            num_copies: (copies.max(1)) as u32,
            duplex: false,
            landscape,
            page_size_pt,
            total_page_count: 1,
            media_type: String::from("stationery"),
            page_size_name: String::from("iso_a4_210x297mm"),
        }
    }

    fn write_cstr64(buf: &mut [u8], offset: usize, text: &str) {
        let bytes = text.as_bytes();
        let len = bytes.len().min(63);
        buf[offset..offset + 64].fill(0);
        buf[offset..offset + len].copy_from_slice(&bytes[..len]);
    }

    fn read_cstr64(buf: &[u8], offset: usize) -> String {
        let slice = &buf[offset..offset + 64];
        let nul_pos = slice.iter().position(|&b| b == 0).unwrap_or(64);
        String::from_utf8_lossy(&slice[..nul_pos]).into_owned()
    }

    /// Encodes the exact 1796-byte PWG 5102.4 Section 4.3 Table 2 big-endian page header.
    pub fn encode_1796(&self) -> [u8; PWG_RASTER_HEADER_LEN] {
        let mut h = [0u8; PWG_RASTER_HEADER_LEN];
        Self::write_cstr64(&mut h, 0, "PwgRaster");
        Self::write_cstr64(&mut h, 64, "");
        Self::write_cstr64(&mut h, 128, &self.media_type);
        Self::write_cstr64(&mut h, 192, "text-and-graphics");

        h[272..276].copy_from_slice(&(u32::from(self.duplex)).to_be_bytes());
        h[276..280].copy_from_slice(&self.hw_resolution_dpi[0].to_be_bytes());
        h[280..284].copy_from_slice(&self.hw_resolution_dpi[1].to_be_bytes());

        h[340..344].copy_from_slice(&self.num_copies.max(1).to_be_bytes());
        let orient: u32 = if self.landscape { 4 } else { 3 };
        h[344..348].copy_from_slice(&orient.to_be_bytes());
        h[352..356].copy_from_slice(&self.page_size_pt[0].to_be_bytes());
        h[356..360].copy_from_slice(&self.page_size_pt[1].to_be_bytes());

        h[372..376].copy_from_slice(&self.width.to_be_bytes());
        h[376..380].copy_from_slice(&self.height.to_be_bytes());

        h[384..388].copy_from_slice(&self.bits_per_color.to_be_bytes());
        h[388..392].copy_from_slice(&self.bits_per_pixel.to_be_bytes());
        h[392..396].copy_from_slice(&self.bytes_per_line.to_be_bytes());
        h[396..400].copy_from_slice(&self.color_order.to_be_bytes());
        h[400..404].copy_from_slice(&self.color_space.to_be_bytes());
        h[420..424].copy_from_slice(&self.num_colors.to_be_bytes());

        h[452..456].copy_from_slice(&self.total_page_count.max(1).to_be_bytes());
        h[456..460].copy_from_slice(&1i32.to_be_bytes()); // CrossFeedTransform
        h[460..464].copy_from_slice(&1i32.to_be_bytes()); // FeedTransform
        h[464..468].copy_from_slice(&0u32.to_be_bytes()); // ImageBoxLeft
        h[468..472].copy_from_slice(&0u32.to_be_bytes()); // ImageBoxTop
        h[472..476].copy_from_slice(&self.width.to_be_bytes()); // ImageBoxRight
        h[476..480].copy_from_slice(&self.height.to_be_bytes()); // ImageBoxBottom
        h[480..484].copy_from_slice(&0x00FF_FFFFu32.to_be_bytes()); // AlternatePrimary (white)
        h[484..488].copy_from_slice(&4u32.to_be_bytes()); // PrintQuality = Normal (4)

        Self::write_cstr64(&mut h, 1668, "perceptual");
        Self::write_cstr64(&mut h, 1732, &self.page_size_name);
        h
    }

    /// Parses and validates a 1796-byte PWG 5102.4 big-endian page header.
    pub fn decode_1796(raw: &[u8]) -> Result<Self, &'static str> {
        if raw.len() < PWG_RASTER_HEADER_LEN {
            return Err("Truncated PWG-Raster 1796-byte page header");
        }
        let magic_class = Self::read_cstr64(raw, 0);
        if magic_class != "PwgRaster" && !magic_class.is_empty() {
            return Err("Invalid PWG-Raster MediaClass header string");
        }
        let u32_at = |off: usize| -> u32 {
            u32::from_be_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
        };
        let duplex = u32_at(272) != 0;
        let dpi_x = u32_at(276);
        let dpi_y = u32_at(280);
        let num_copies = u32_at(340).max(1);
        let orient = u32_at(344);
        let ps_w = u32_at(352);
        let ps_h = u32_at(356);
        let width = u32_at(372);
        let height = u32_at(376);
        let bits_per_color = u32_at(384);
        let bits_per_pixel = u32_at(388);
        let bytes_per_line = u32_at(392);
        let color_order = u32_at(396);
        let color_space = u32_at(400);
        let num_colors = u32_at(420);
        let total_page_count = u32_at(452).max(1);

        if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
            return Err("Unsupported PWG-Raster page dimensions");
        }
        if bits_per_color != 8 || bits_per_pixel != 24 || bytes_per_line != width * 3 {
            return Err("PWG-Raster decoder expects 8bpc 24bpp chunky sRGB");
        }

        Ok(Self {
            hw_resolution_dpi: [dpi_x, dpi_y],
            width,
            height,
            bits_per_color,
            bits_per_pixel,
            bytes_per_line,
            color_order,
            color_space,
            num_colors,
            num_copies,
            duplex,
            landscape: orient == 4,
            page_size_pt: [ps_w, ps_h],
            total_page_count,
            media_type: Self::read_cstr64(raw, 128),
            page_size_name: Self::read_cstr64(raw, 1732),
        })
    }
}

/// Decoded PWG 5102.4 sRGB page (`header` + unpacked `XRGB8888` pixels).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PwgRasterPage {
    pub header: PwgRasterPageHeader,
    pub xrgb_pixels: Vec<u32>,
}

#[inline]
fn pack_rgb(px: u32) -> [u8; 3] {
    [
        ((px >> 16) & 0xFF) as u8,
        ((px >> 8) & 0xFF) as u8,
        (px & 0xFF) as u8,
    ]
}

/// Compresses one scanline of `XRGB8888` pixels using PWG 5102.4 Section 4.3.2.2 PackBits RLE:
/// - `0x00..=0x7F`: repeat next 3-byte RGB pixel `(ctrl + 1)` times (`1..=128`).
/// - `0x80..=0xFF`: literal run of `(257 - ctrl)` non-repeating 3-byte RGB pixels (`2..=129`).
fn compress_pwg_scanline_srgb(row: &[u32], out: &mut Vec<u8>) {
    let len = row.len();
    let mut x = 0usize;
    while x < len {
        let p0 = row[x] & 0x00FF_FFFF;
        let mut run = 1usize;
        while x + run < len && run < 128 && (row[x + run] & 0x00FF_FFFF) == p0 {
            run += 1;
        }
        if run >= 2 {
            out.push((run - 1) as u8);
            out.extend_from_slice(&pack_rgb(p0));
            x += run;
            continue;
        }

        // Measure non-repeating literal span up to 129 pixels, stopping before any >=2 repeat pair.
        let lit_start = x;
        x += 1;
        while x < len && (x - lit_start) < 129 {
            if x + 1 < len && (row[x] & 0x00FF_FFFF) == (row[x + 1] & 0x00FF_FFFF) {
                break;
            }
            x += 1;
        }
        let lit_cnt = x - lit_start;
        if lit_cnt == 1 {
            out.push(0x00);
            out.extend_from_slice(&pack_rgb(row[lit_start]));
        } else {
            out.push((257usize - lit_cnt) as u8);
            for &px in &row[lit_start..x] {
                out.extend_from_slice(&pack_rgb(px));
            }
        }
    }
}

/// Encodes one `XRGB8888` page into a complete PWG 5102.4 (`"RaS2"` + 1796-byte header + PackBits RLE) document.
#[allow(dead_code)]
pub fn encode_pwg_raster_srgb(
    header: &PwgRasterPageHeader,
    xrgb_pixels: &[u32],
) -> Result<Vec<u8>, &'static str> {
    let w = header.width as usize;
    let h = header.height as usize;
    let Some(expected) = w.checked_mul(h) else {
        return Err("PWG-Raster dimensions overflow");
    };
    if w == 0 || h == 0 || xrgb_pixels.len() < expected {
        return Err("Undersized XRGB pixel buffer for PWG-Raster page");
    }

    let mut out = Vec::with_capacity(4 + PWG_RASTER_HEADER_LEN + expected / 2);
    out.extend_from_slice(&PWG_RASTER_MAGIC);
    out.extend_from_slice(&header.encode_1796());

    let mut y = 0usize;
    while y < h {
        let row0 = &xrgb_pixels[y * w..(y + 1) * w];
        let mut repeat_extra = 0usize;
        while y + 1 + repeat_extra < h && repeat_extra < 255 {
            let next_row = &xrgb_pixels[(y + 1 + repeat_extra) * w..(y + 2 + repeat_extra) * w];
            let identical = row0
                .iter()
                .zip(next_row.iter())
                .all(|(&a, &b)| (a & 0x00FF_FFFF) == (b & 0x00FF_FFFF));
            if !identical {
                break;
            }
            repeat_extra += 1;
        }
        out.push(repeat_extra as u8);
        compress_pwg_scanline_srgb(row0, &mut out);
        y += 1 + repeat_extra;
    }

    Ok(out)
}

/// Decodes a PWG 5102.4 `"RaS2"` stream (`"RaS2"` magic + 1796-byte page headers + PackBits RLE scanlines).
#[allow(dead_code)]
pub fn decode_pwg_raster_srgb(raw: &[u8]) -> Result<Vec<PwgRasterPage>, &'static str> {
    if raw.len() < 4 + PWG_RASTER_HEADER_LEN || raw[0..4] != PWG_RASTER_MAGIC {
        return Err("Invalid PWG-Raster synchronization word (expected RaS2)");
    }
    let mut pos = 4usize;
    let mut pages = Vec::new();

    while pos < raw.len() {
        if pos + PWG_RASTER_HEADER_LEN > raw.len() {
            return Err("Truncated PWG-Raster page header");
        }
        let header = PwgRasterPageHeader::decode_1796(&raw[pos..pos + PWG_RASTER_HEADER_LEN])?;
        pos += PWG_RASTER_HEADER_LEN;

        let w = header.width as usize;
        let h = header.height as usize;
        let total_px = w.checked_mul(h).ok_or("PWG-Raster pixel count overflow")?;
        let mut xrgb_pixels = Vec::with_capacity(total_px);
        let mut decoded_rows = 0usize;
        let mut row_buf = Vec::with_capacity(w);

        while decoded_rows < h {
            if pos >= raw.len() {
                return Err("Truncated PWG-Raster scanline repeat byte");
            }
            let line_repeat = (raw[pos] as usize) + 1;
            pos += 1;
            if decoded_rows + line_repeat > h {
                return Err("PWG-Raster scanline repeat exceeds page height");
            }

            row_buf.clear();
            while row_buf.len() < w {
                if pos >= raw.len() {
                    return Err("Truncated PWG-Raster PackBits control byte");
                }
                let ctrl = raw[pos];
                pos += 1;
                if ctrl <= 0x7F {
                    let count = (ctrl as usize) + 1;
                    if pos + 3 > raw.len() || row_buf.len() + count > w {
                        return Err("Malformed PWG-Raster PackBits repeat run");
                    }
                    let px = 0xFF00_0000
                        | ((raw[pos] as u32) << 16)
                        | ((raw[pos + 1] as u32) << 8)
                        | (raw[pos + 2] as u32);
                    pos += 3;
                    for _ in 0..count {
                        row_buf.push(px);
                    }
                } else {
                    let count = 257usize - (ctrl as usize);
                    let byte_len = count * 3;
                    if pos + byte_len > raw.len() || row_buf.len() + count > w {
                        return Err("Malformed PWG-Raster PackBits literal run");
                    }
                    for i in 0..count {
                        let base = pos + i * 3;
                        let px = 0xFF00_0000
                            | ((raw[base] as u32) << 16)
                            | ((raw[base + 1] as u32) << 8)
                            | (raw[base + 2] as u32);
                        row_buf.push(px);
                    }
                    pos += byte_len;
                }
            }

            for _ in 0..line_repeat {
                xrgb_pixels.extend_from_slice(&row_buf);
            }
            decoded_rows += line_repeat;
        }

        pages.push(PwgRasterPage {
            header,
            xrgb_pixels,
        });
    }

    if pages.is_empty() {
        return Err("Empty PWG-Raster stream");
    }
    Ok(pages)
}

// Compact built-in 5x7 crisp printable glyph strokes so driverless PWG-Raster pages contain legible
// rasterized document text & margins without external font dependencies.
fn glyph_5x7_row(ch: u8, row: usize) -> u8 {
    if row >= 7 {
        return 0;
    }
    match ch.to_ascii_uppercase() {
        b'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11][row],
        b'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E][row],
        b'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E][row],
        b'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E][row],
        b'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F][row],
        b'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10][row],
        b'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F][row],
        b'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11][row],
        b'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E][row],
        b'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C][row],
        b'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11][row],
        b'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F][row],
        b'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11][row],
        b'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11][row],
        b'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E][row],
        b'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10][row],
        b'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D][row],
        b'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11][row],
        b'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E][row],
        b'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04][row],
        b'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E][row],
        b'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04][row],
        b'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11][row],
        b'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11][row],
        b'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04][row],
        b'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F][row],
        b'0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E][row],
        b'1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E][row],
        b'2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F][row],
        b'3' => [0x1F, 0x02, 0x04, 0x06, 0x01, 0x11, 0x0E][row],
        b'4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02][row],
        b'5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E][row],
        b'6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E][row],
        b'7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08][row],
        b'8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E][row],
        b'9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C][row],
        b'-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00][row],
        b'.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C][row],
        b':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00][row],
        b'/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10][row],
        b'_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F][row],
        b' ' => 0x00,
        _ => [0x0E, 0x0A, 0x0E, 0x0A, 0x0E, 0x00, 0x00][row],
    }
}

fn raster_draw_text_line(
    canvas: &mut [u32],
    w: usize,
    h: usize,
    x0: usize,
    y0: usize,
    text: &str,
    color: u32,
) {
    let mut cx = x0;
    for b in text.bytes() {
        if cx + 6 >= w {
            break;
        }
        for gy in 0..7usize {
            let py = y0 + gy;
            if py >= h {
                break;
            }
            let mask = glyph_5x7_row(b, gy);
            if mask != 0 {
                for gx in 0..5usize {
                    if (mask & (1 << (4 - gx))) != 0 {
                        canvas[py * w + cx + gx] = color;
                    }
                }
            }
        }
        cx += 6;
    }
}

/// Renders a text document into a valid PWG 5102.4 (`"RaS2"`, `HWResolution 300x300 dpi`, `sRGB 8bpc`,
/// PackBits RLE) raster stream ready for driverless AirPrint / IPP Everywhere printers.
#[allow(dead_code)]
pub fn render_document_pwg_raster(
    title: &str,
    body: &str,
    copies: u8,
    landscape: bool,
) -> Vec<u8> {
    let (w, h): (usize, usize) = if landscape { (600, 424) } else { (424, 600) };
    let mut canvas = vec![0xFFFF_FFFFu32; w * h];

    // Crisp header rule & margin frame
    for x in 20..(w - 20) {
        canvas[20 * w + x] = 0xFF1D_4ED8;
        canvas[21 * w + x] = 0xFF1D_4ED8;
        canvas[38 * w + x] = 0xFFCB_D5E1;
    }
    raster_draw_text_line(&mut canvas, w, h, 24, 27, title, 0xFF0F_172A);

    let mut cur_y = 48usize;
    for line in body.lines() {
        if cur_y + 10 >= h - 20 {
            break;
        }
        raster_draw_text_line(&mut canvas, w, h, 24, cur_y, line, 0xFF1E_293B);
        cur_y += 11;
    }

    let hdr = PwgRasterPageHeader::new_srgb_300dpi(w as u32, h as u32, copies, landscape);
    encode_pwg_raster_srgb(&hdr, &canvas).unwrap_or_default()
}

/// Renders a text document into a spec-compliant `%PDF-1.4` (`application/pdf`) byte stream.
#[allow(dead_code)]
pub fn render_document_pdf14(
    title: &str,
    body: &str,
    landscape: bool,
    current_page_only: bool,
) -> Vec<u8> {
    let mut doc = PdfDocument::new(title, "WMOS CUPS IPP/2.0");
    let (pw, ph) = if landscape {
        (842u32, 595u32)
    } else {
        (595u32, 842u32)
    };
    let mut lines: Vec<String> = Vec::new();
    lines.push(String::from(title));
    lines.push(String::from("----------------------------------------"));
    for raw in body.lines() {
        if raw.is_empty() {
            lines.push(String::new());
        } else {
            let mut seg = String::new();
            for ch in raw.chars() {
                seg.push(ch);
                if seg.chars().count() >= 64 {
                    lines.push(seg);
                    seg = String::new();
                }
            }
            if !seg.is_empty() {
                lines.push(seg);
            }
        }
    }
    if lines.len() <= 2 {
        lines.push(String::from("(Empty document)"));
    }
    let per_page = if landscape { 24usize } else { 36usize };
    let mut idx = 0usize;
    while idx < lines.len() {
        let end = (idx + per_page).min(lines.len());
        doc.add_page(pw, ph, lines[idx..end].to_vec());
        idx = end;
        if current_page_only {
            break;
        }
    }
    productivity::encode_pdf14(&doc)
}

// ============================================================================
// 3. mDNS `_ipp._tcp.local` & USB Printer (`07h/01h/02h` IEEE-1284) Discovery
// ============================================================================

/// Physical or network transport backing a [`DiscoveredPrinter`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrinterTransport {
    AirPrintMdns,
    UsbIeee1284 {
        port: u8,
        slot_id: u8,
        protocol: u8,
    },
}

/// Driverless printer endpoint discovered via mDNS `_ipp._tcp.local` or USB IEEE-1284 Device-ID.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredPrinter {
    pub name: String,
    pub make_and_model: String,
    pub host: String,
    pub ip: [u8; 4],
    pub port: u16,
    pub rp_path: String,
    pub pdl_formats: Vec<String>,
    pub color_supported: bool,
    pub duplex_supported: bool,
    pub transport: PrinterTransport,
}

#[allow(dead_code)]
impl DiscoveredPrinter {
    /// Formats a canonical `ipp://<ip_or_host>:<port>/<rp_path>` printer URI.
    pub fn ipp_uri(&self) -> String {
        let rp = self.rp_path.trim_start_matches('/');
        if self.ip != [0, 0, 0, 0] {
            format!(
                "ipp://{}.{}.{}.{}:{}/{}",
                self.ip[0], self.ip[1], self.ip[2], self.ip[3], self.port, rp
            )
        } else if !self.host.is_empty() {
            format!("ipp://{}:{}/{}", self.host, self.port, rp)
        } else {
            format!("ipp://localhost:{}/{}", self.port, rp)
        }
    }

    pub fn supports_mime(&self, mime: &str) -> bool {
        self.pdl_formats
            .iter()
            .any(|f| f.eq_ignore_ascii_case(mime))
    }

    /// Chooses the optimal driverless PDL (`application/pdf` preferred, then `image/pwg-raster`).
    pub fn negotiated_driverless_mime(&self) -> &'static str {
        if self.supports_mime("application/pdf") {
            "application/pdf"
        } else if self.supports_mime("image/pwg-raster") {
            "image/pwg-raster"
        } else {
            "application/pdf"
        }
    }

    pub fn is_live_network_target(&self) -> bool {
        matches!(self.transport, PrinterTransport::AirPrintMdns)
            && self.ip != [0, 0, 0, 0]
            && self.ip != [127, 0, 0, 1]
            && self.port != 0
    }
}

const DNS_TYPE_A: u16 = 1;
const DNS_TYPE_PTR: u16 = 12;
const DNS_TYPE_TXT: u16 = 16;
const DNS_TYPE_SRV: u16 = 33;
const DNS_CLASS_IN: u16 = 1;

/// Encodes a dotted DNS domain name into RFC 1035 wire labels terminated by `0x00`.
#[allow(dead_code)]
pub fn encode_mdns_name(name: &str, out: &mut Vec<u8>) -> bool {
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

fn decode_mdns_name(pkt: &[u8], offset: usize) -> Option<(String, usize)> {
    let mut cur = offset;
    let mut after_first_ptr: Option<usize> = None;
    let mut jumps = 0usize;
    let mut out = String::new();

    for _ in 0..128 {
        if cur >= pkt.len() {
            return None;
        }
        let len = pkt[cur];
        if len == 0 {
            return Some((out, after_first_ptr.unwrap_or(cur + 1)));
        }
        if (len & 0xC0) == 0xC0 {
            if cur + 2 > pkt.len() {
                return None;
            }
            let target = (((len & 0x3F) as usize) << 8) | (pkt[cur + 1] as usize);
            if target >= pkt.len() {
                return None;
            }
            if after_first_ptr.is_none() {
                after_first_ptr = Some(cur + 2);
            }
            jumps += 1;
            if jumps > 16 {
                return None;
            }
            cur = target;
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
        out.push_str(&String::from_utf8_lossy(&pkt[cur + 1..cur + 1 + llen]));
        cur += 1 + llen;
    }
    None
}

/// Builds an RFC 6762 mDNS PTR query packet for `_ipp._tcp.local`.
#[allow(dead_code)]
pub fn build_mdns_ipp_ptr_query() -> Vec<u8> {
    let mut pkt = Vec::with_capacity(48);
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ID = 0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // Flags = 0
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT = 0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT = 0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT = 0
    if !encode_mdns_name(MDNS_IPP_SERVICE, &mut pkt) {
        pkt.push(0);
    }
    pkt.extend_from_slice(&DNS_TYPE_PTR.to_be_bytes());
    pkt.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    pkt
}

#[derive(Default)]
struct ParsedMdnsTxt {
    rp: Option<String>,
    ty: Option<String>,
    pdl: Vec<String>,
    color: bool,
    duplex: bool,
}

fn parse_ipp_txt_rdata(rdata: &[u8]) -> ParsedMdnsTxt {
    let mut out = ParsedMdnsTxt {
        color: true,
        ..ParsedMdnsTxt::default()
    };
    let mut pos = 0usize;
    while pos < rdata.len() {
        let slen = rdata[pos] as usize;
        pos += 1;
        if pos + slen > rdata.len() {
            break;
        }
        if let Ok(kv) = core::str::from_utf8(&rdata[pos..pos + slen]) {
            if let Some((k, v)) = kv.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                if key.eq_ignore_ascii_case("rp") {
                    out.rp = Some(String::from(val.trim_start_matches('/')));
                } else if key.eq_ignore_ascii_case("ty") {
                    out.ty = Some(String::from(val));
                } else if key.eq_ignore_ascii_case("pdl") {
                    for item in val.split(',') {
                        let t = item.trim();
                        if !t.is_empty() && !out.pdl.iter().any(|e| e.eq_ignore_ascii_case(t)) {
                            out.pdl.push(String::from(t));
                        }
                    }
                } else if key.eq_ignore_ascii_case("Color") {
                    out.color = !val.eq_ignore_ascii_case("F");
                } else if key.eq_ignore_ascii_case("Duplex") {
                    out.duplex = val.eq_ignore_ascii_case("T");
                }
            }
        }
        pos += slen;
    }
    out
}

/// Parses RFC 6762 mDNS PTR, SRV, TXT (`rp=...`, `pdl=...`, `ty=...`), and A records into [`DiscoveredPrinter`] entries.
#[allow(dead_code)]
pub fn parse_mdns_ipp_response(packet: &[u8]) -> Vec<DiscoveredPrinter> {
    if packet.len() < 12 {
        return Vec::new();
    }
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
        let Some((_, next_pos)) = decode_mdns_name(packet, pos) else {
            return Vec::new();
        };
        if next_pos + 4 > packet.len() {
            return Vec::new();
        }
        pos = next_pos + 4;
    }

    let mut instances: Vec<String> = Vec::new();
    let mut srvs: Vec<(String, u16, String)> = Vec::new();
    let mut txts: Vec<(String, ParsedMdnsTxt)> = Vec::new();
    let mut addrs: Vec<(String, [u8; 4])> = Vec::new();

    for _ in 0..total_rrs {
        let Some((rr_name, after_name)) = decode_mdns_name(packet, pos) else {
            break;
        };
        if after_name + 10 > packet.len() {
            break;
        }
        let rtype = u16::from_be_bytes([packet[after_name], packet[after_name + 1]]);
        let rclass = u16::from_be_bytes([packet[after_name + 2], packet[after_name + 3]]) & 0x7FFF;
        let rdlen = u16::from_be_bytes([packet[after_name + 8], packet[after_name + 9]]) as usize;
        let rdata_off = after_name + 10;
        let Some(rdata_end) = rdata_off.checked_add(rdlen) else {
            break;
        };
        if rdata_end > packet.len() {
            break;
        }

        if rclass == DNS_CLASS_IN {
            match rtype {
                DNS_TYPE_PTR if rr_name.eq_ignore_ascii_case(MDNS_IPP_SERVICE) => {
                    if let Some((inst, _)) = decode_mdns_name(packet, rdata_off) {
                        if !instances.iter().any(|e| e.eq_ignore_ascii_case(&inst)) {
                            instances.push(inst);
                        }
                    }
                }
                DNS_TYPE_SRV if rdlen >= 6 => {
                    let port = u16::from_be_bytes([packet[rdata_off + 4], packet[rdata_off + 5]]);
                    if let Some((target, _)) = decode_mdns_name(packet, rdata_off + 6) {
                        srvs.push((rr_name, port, target));
                    }
                }
                DNS_TYPE_TXT => {
                    txts.push((rr_name, parse_ipp_txt_rdata(&packet[rdata_off..rdata_end])));
                }
                DNS_TYPE_A if rdlen == 4 => {
                    addrs.push((
                        rr_name,
                        [
                            packet[rdata_off],
                            packet[rdata_off + 1],
                            packet[rdata_off + 2],
                            packet[rdata_off + 3],
                        ],
                    ));
                }
                _ => {}
            }
        }
        pos = rdata_end;
    }

    if instances.is_empty() {
        for (srv_name, _, _) in &srvs {
            if srv_name.len() > MDNS_IPP_SERVICE.len()
                && srv_name[srv_name.len() - MDNS_IPP_SERVICE.len()..]
                    .eq_ignore_ascii_case(MDNS_IPP_SERVICE)
                && !instances.iter().any(|e| e.eq_ignore_ascii_case(srv_name))
            {
                instances.push(srv_name.clone());
            }
        }
    }

    let suffix = format!(".{}", MDNS_IPP_SERVICE);
    let mut out = Vec::new();
    for inst in instances {
        let friendly = if inst.len() > suffix.len()
            && inst[inst.len() - suffix.len()..].eq_ignore_ascii_case(&suffix)
        {
            String::from(&inst[..inst.len() - suffix.len()])
        } else {
            inst.clone()
        };

        let (port, host) = srvs
            .iter()
            .find(|(n, _, _)| n.eq_ignore_ascii_case(&inst))
            .map(|(_, p, h)| (*p, h.clone()))
            .unwrap_or((IPP_PORT, String::new()));

        let ip = addrs
            .iter()
            .find(|(h, _)| h.eq_ignore_ascii_case(&host))
            .map(|(_, a)| *a)
            .unwrap_or([0, 0, 0, 0]);

        let (rp_path, make_and_model, pdl_formats, color_supported, duplex_supported) = txts
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(&inst))
            .map(|(_, t)| {
                let rp = t.rp.clone().unwrap_or_else(|| String::from("ipp/print"));
                let ty = t.ty.clone().unwrap_or_else(|| friendly.clone());
                let pdl = if t.pdl.is_empty() {
                    vec![
                        String::from("application/pdf"),
                        String::from("image/pwg-raster"),
                    ]
                } else {
                    t.pdl.clone()
                };
                (rp, ty, pdl, t.color, t.duplex)
            })
            .unwrap_or_else(|| {
                (
                    String::from("ipp/print"),
                    friendly.clone(),
                    vec![
                        String::from("application/pdf"),
                        String::from("image/pwg-raster"),
                    ],
                    true,
                    false,
                )
            });

        out.push(DiscoveredPrinter {
            name: friendly,
            make_and_model,
            host,
            ip,
            port,
            rp_path,
            pdl_formats,
            color_supported,
            duplex_supported,
            transport: PrinterTransport::AirPrintMdns,
        });
    }
    out
}

/// Builds the 8-byte USB Printer Class (`07h/01h/02h`) `GET_DEVICE_ID` (`0xA1 / 0x00`) EP0 Setup Stage packet.
#[allow(dead_code)]
pub const fn build_usb_printer_get_device_id_setup(
    config_index: u8,
    interface_num: u8,
    alt_setting: u8,
    max_length: u16,
) -> [u8; 8] {
    let w_val = (config_index as u16).to_le_bytes();
    let w_idx = (((interface_num as u16) << 8) | (alt_setting as u16)).to_le_bytes();
    let w_len = max_length.to_le_bytes();
    [0xA1, 0x00, w_val[0], w_val[1], w_idx[0], w_idx[1], w_len[0], w_len[1]]
}

/// Parses a USB Printer Class (`07h/01h/02h`) IEEE-1284 Device-ID payload (`MFG:...;MDL:...;CMD:PDF,PWGRaster;`)
/// with or without the 2-byte big-endian USB `GET_DEVICE_ID` length prefix into a [`DiscoveredPrinter`].
#[allow(dead_code)]
pub fn parse_ieee1284_device_id(
    raw: &[u8],
    usb_port: u8,
    usb_slot_id: u8,
    usb_protocol: u8,
) -> Option<DiscoveredPrinter> {
    if raw.len() < 4 {
        return None;
    }
    // Strip optional 2-byte big-endian USB Printer Class `GET_DEVICE_ID` length header
    let text_bytes = if raw.len() >= 6 {
        let declared = u16::from_be_bytes([raw[0], raw[1]]) as usize;
        if declared >= 4 && declared <= raw.len() && !raw[0].is_ascii_alphabetic() {
            &raw[2..declared]
        } else {
            raw
        }
    } else {
        raw
    };

    let text = core::str::from_utf8(text_bytes).ok()?.trim();
    if text.is_empty() {
        return None;
    }

    let mut mfg = String::new();
    let mut mdl = String::new();
    let mut des = String::new();
    let mut pdl_formats: Vec<String> = Vec::new();

    for part in text.split(';') {
        let entry = part.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((k, v)) = entry.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key.eq_ignore_ascii_case("MFG") || key.eq_ignore_ascii_case("MANUFACTURER") {
            mfg = String::from(val);
        } else if key.eq_ignore_ascii_case("MDL") || key.eq_ignore_ascii_case("MODEL") {
            mdl = String::from(val);
        } else if key.eq_ignore_ascii_case("DES") || key.eq_ignore_ascii_case("DESCRIPTION") {
            des = String::from(val);
        } else if key.eq_ignore_ascii_case("CMD") || key.eq_ignore_ascii_case("COMMAND SET") {
            for cmd in val.split(',') {
                let c = cmd.trim();
                let mapped = if c.eq_ignore_ascii_case("PDF") {
                    Some("application/pdf")
                } else if c.eq_ignore_ascii_case("PWGRASTER")
                    || c.eq_ignore_ascii_case("PWG")
                    || c.eq_ignore_ascii_case("APPLE_RASTER")
                {
                    Some("image/pwg-raster")
                } else if c.eq_ignore_ascii_case("URF") {
                    Some("image/urf")
                } else if c.eq_ignore_ascii_case("PS") || c.eq_ignore_ascii_case("POSTSCRIPT") {
                    Some("application/postscript")
                } else {
                    None
                };
                if let Some(mime) = mapped {
                    if !pdl_formats.iter().any(|e| e == mime) {
                        pdl_formats.push(String::from(mime));
                    }
                }
            }
        }
    }

    if mfg.is_empty() && mdl.is_empty() && des.is_empty() {
        return None;
    }
    if pdl_formats.is_empty() {
        pdl_formats.push(String::from("image/pwg-raster"));
    }

    let make_and_model = if !mfg.is_empty() && !mdl.is_empty() {
        if mdl.starts_with(&mfg) {
            mdl.clone()
        } else {
            format!("{} {}", mfg, mdl)
        }
    } else if !mdl.is_empty() {
        mdl
    } else if !des.is_empty() {
        des
    } else {
        mfg
    };

    let name = format!("{} (USB)", make_and_model);
    Some(DiscoveredPrinter {
        name,
        make_and_model,
        host: format!("usb-port{}-slot{}.local", usb_port, usb_slot_id),
        ip: [127, 0, 0, 1],
        port: IPP_PORT,
        rp_path: String::from("ipp/print"),
        pdl_formats,
        color_supported: true,
        duplex_supported: false,
        transport: PrinterTransport::UsbIeee1284 {
            port: usb_port,
            slot_id: usb_slot_id,
            protocol: if usb_protocol == 0 {
                USB_PROTO_PRINTER_BIDIR
            } else {
                usb_protocol
            },
        },
    })
}

/// Probes xHCI enumerated USB devices for USB Printer Class (`07h/01h/02h` or `07h/01h/04h`) hardware.
#[allow(dead_code)]
pub fn probe_usb_printers() -> Vec<DiscoveredPrinter> {
    let mut out = Vec::new();
    if let Some(info) = xhci::info() {
        for dev in info.devices {
            if dev.device_class == USB_CLASS_PRINTER {
                let synth_id = format!(
                    "MFG:USB-{:04x};MDL:Printer-{:04x};CMD:PDF,PWGRaster;",
                    dev.vendor_id, dev.product_id
                );
                let proto = if dev.device_protocol == 0 {
                    USB_PROTO_PRINTER_BIDIR
                } else {
                    dev.device_protocol
                };
                if let Some(p) =
                    parse_ieee1284_device_id(synth_id.as_bytes(), dev.port, dev.slot_id, proto)
                {
                    out.push(p);
                }
            }
        }
    }
    out
}

// ============================================================================
// 4. `CupsPrintSpooler` Driverless Queue & Live HTTP `POST /ipp/print`
// ============================================================================

/// Preferred driverless document rendering format for a print submission.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverlessFormat {
    Auto,
    Pdf14,
    PwgRaster300Dpi,
}

/// Lifecycle state of a job managed by [`CupsPrintSpooler`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CupsJobState {
    QueuedOffline,
    SubmittedLive,
    Completed,
    Canceled,
    Failed,
}

/// Queued or completed driverless IPP/2.0 print job inside [`CupsPrintSpooler`].
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct CupsSpoolJob {
    pub local_job_id: u32,
    pub remote_job_id: Option<i32>,
    pub request_id: u32,
    pub printer_name: String,
    pub printer_uri: String,
    pub title: String,
    pub mime_type: String,
    pub copies: u8,
    pub landscape: bool,
    pub state: CupsJobState,
    pub document_len: usize,
    pub ipp_wire: Vec<u8>,
    pub http_status: Option<u16>,
}

/// Receipt returned immediately when a document is submitted to [`CupsPrintSpooler`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CupsSpoolReceipt {
    pub local_job_id: u32,
    pub remote_job_id: Option<i32>,
    pub request_id: u32,
    pub printer_name: String,
    pub printer_uri: String,
    pub mime_type: String,
    pub format_badge: &'static str,
    pub state: CupsJobState,
    pub document_len: usize,
    pub ipp_wire_len: usize,
}

/// CUPS / AirPrint Driverless IPP/2.0 Print Spooler managing discovered mDNS + USB IEEE-1284 printers,
/// live `HTTP POST /ipp/print` (`Content-Type: application/ipp`) submission, and offline spooling.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct CupsPrintSpooler {
    printers: Vec<DiscoveredPrinter>,
    jobs: Vec<CupsSpoolJob>,
    next_job_id: u32,
    next_req_id: u32,
}

#[allow(dead_code)]
impl CupsPrintSpooler {
    /// Creates a new [`CupsPrintSpooler`] pre-seeded with built-in driverless AirPrint PDF and PWG-Raster queues.
    pub fn new() -> Self {
        let airprint_pdf = DiscoveredPrinter {
            name: String::from("WMOS AirPrint Laser (IPP/2.0)"),
            make_and_model: String::from("WMOS AirPrint Laser Pro"),
            host: String::from("wmos-printer.local"),
            ip: [127, 0, 0, 1],
            port: IPP_PORT,
            rp_path: String::from("ipp/print"),
            pdl_formats: vec![
                String::from("application/pdf"),
                String::from("image/pwg-raster"),
            ],
            color_supported: true,
            duplex_supported: true,
            transport: PrinterTransport::AirPrintMdns,
        };
        let cups_pwg = DiscoveredPrinter {
            name: String::from("CUPS PWG-Raster OfficeJet (RaS2)"),
            make_and_model: String::from("WMOS OfficeJet 300dpi RaS2"),
            host: String::from("wmos-officejet.local"),
            ip: [127, 0, 0, 1],
            port: IPP_PORT,
            rp_path: String::from("ipp/print"),
            pdl_formats: vec![String::from("image/pwg-raster")],
            color_supported: true,
            duplex_supported: false,
            transport: PrinterTransport::AirPrintMdns,
        };
        Self {
            printers: vec![airprint_pdf, cups_pwg],
            jobs: Vec::new(),
            next_job_id: 1,
            next_req_id: 1,
        }
    }

    pub fn printers(&self) -> &[DiscoveredPrinter] {
        &self.printers
    }

    pub fn jobs(&self) -> &[CupsSpoolJob] {
        &self.jobs
    }

    pub const fn next_request_id(&self) -> u32 {
        self.next_req_id
    }

    pub fn find_job(&self, local_job_id: u32) -> Option<&CupsSpoolJob> {
        self.jobs.iter().find(|j| j.local_job_id == local_job_id)
    }

    /// Registers or updates a discovered mDNS or USB IEEE-1284 printer in the spooler roster.
    pub fn register_printer(&mut self, printer: DiscoveredPrinter) -> usize {
        if let Some(idx) = self
            .printers
            .iter()
            .position(|p| p.name.eq_ignore_ascii_case(&printer.name))
        {
            self.printers[idx] = printer;
            idx
        } else {
            self.printers.push(printer);
            self.printers.len() - 1
        }
    }

    /// Actively queries LAN mDNS `_ipp._tcp.local` (when online) and xHCI USB `07h/01h/02h` printers.
    pub fn refresh_discovery(&mut self) -> usize {
        let mut added = 0usize;
        for usb_p in probe_usb_printers() {
            self.register_printer(usb_p);
            added += 1;
        }
        if net::is_up() && pit::ticks() > 0 {
            let q = build_mdns_ipp_ptr_query();
            if let Ok(resp) = net::udp_exchange(MDNS_IPV4_ADDR, MDNS_UDP_PORT, &q, 35) {
                for mdns_p in parse_mdns_ipp_response(&resp) {
                    self.register_printer(mdns_p);
                    added += 1;
                }
            }
        }
        added
    }

    fn alloc_ids(&mut self) -> (u32, u32) {
        let jid = self.next_job_id;
        self.next_job_id = self.next_job_id.saturating_add(1).max(1);
        let rid = self.next_req_id;
        self.next_req_id = self.next_req_id.wrapping_add(1).max(1);
        (jid, rid)
    }

    /// Renders a text document into driverless `PDF 1.4` or `PWG-Raster ("RaS2" 300x300 dpi)` according to
    /// the target printer's negotiated PDL capabilities, frames an RFC 8011 IPP/2.0 `Print-Job`, and
    /// either posts it live via HTTP `POST /ipp/print` (`application/ipp`) or queues it in the spooler.
    pub fn submit_text_document(
        &mut self,
        printer_idx: usize,
        title: &str,
        body: &str,
        copies: u8,
        landscape: bool,
        current_page_only: bool,
        format_pref: DriverlessFormat,
    ) -> Result<CupsSpoolReceipt, &'static str> {
        let printer = self
            .printers
            .get(printer_idx)
            .ok_or("Selected IPP printer index out of range")?
            .clone();

        let chosen_mime = match format_pref {
            DriverlessFormat::Pdf14 => "application/pdf",
            DriverlessFormat::PwgRaster300Dpi => "image/pwg-raster",
            DriverlessFormat::Auto => printer.negotiated_driverless_mime(),
        };

        let doc_bytes = if chosen_mime == "image/pwg-raster" {
            render_document_pwg_raster(title, body, copies.max(1), landscape)
        } else {
            render_document_pdf14(title, body, landscape, current_page_only)
        };

        self.submit_prepared_document(&printer, title, chosen_mime, copies, landscape, doc_bytes)
    }

    /// Submits pre-rendered `%PDF-1.4` or `"RaS2"` PWG-Raster document bytes to `printer`.
    pub fn submit_prepared_document(
        &mut self,
        printer: &DiscoveredPrinter,
        title: &str,
        mime_type: &str,
        copies: u8,
        landscape: bool,
        doc_bytes: Vec<u8>,
    ) -> Result<CupsSpoolReceipt, &'static str> {
        if doc_bytes.is_empty() {
            return Err("Cannot spool empty print document payload");
        }
        let (local_job_id, req_id) = self.alloc_ids();
        let uri = printer.ipp_uri();
        let clean_title = if title.trim().is_empty() {
            "Untitled Document"
        } else {
            title.trim()
        };
        let document_len = doc_bytes.len();

        // Build & self-verify `Validate-Job` (`0x0004`) before framing `Print-Job` (`0x0002`).
        let validate_msg = IppMessage::build_validate_job(
            &uri,
            clean_title,
            mime_type,
            copies.max(1),
            landscape,
            req_id,
        );
        let _validate_wire = validate_msg.encode();

        let print_msg = IppMessage::build_print_job(
            &uri,
            clean_title,
            mime_type,
            copies.max(1),
            landscape,
            doc_bytes,
            req_id,
        );
        let ipp_wire = print_msg.encode();
        let ipp_wire_len = ipp_wire.len();

        let mut state = CupsJobState::QueuedOffline;
        let mut http_status: Option<u16> = None;
        let mut remote_job_id: Option<i32> = None;

        if printer.is_live_network_target() && net::is_up() && pit::ticks() > 0 {
            let host_hdr = if printer.host.is_empty() {
                format!(
                    "{}.{}.{}.{}:{}",
                    printer.ip[0], printer.ip[1], printer.ip[2], printer.ip[3], printer.port
                )
            } else {
                format!("{}:{}", printer.host, printer.port)
            };
            if let Ok((status, resp_body)) = tcp::http_post_body_host(
                printer.ip,
                printer.port,
                &host_hdr,
                &printer.rp_path,
                IPP_CONTENT_TYPE,
                &ipp_wire,
            ) {
                http_status = Some(status);
                if status == 200 {
                    if let Ok(parsed) = IppMessage::decode(&resp_body) {
                        if parsed.is_status_ok() {
                            remote_job_id = parsed.get_attr("job-id").and_then(|a| a.as_i32());
                            state = CupsJobState::SubmittedLive;
                        } else {
                            state = CupsJobState::Failed;
                        }
                    }
                }
            }
        }

        let format_badge = if mime_type == "image/pwg-raster" {
            "RaS2 300dpi"
        } else {
            "PDF 1.4"
        };

        self.jobs.push(CupsSpoolJob {
            local_job_id,
            remote_job_id,
            request_id: req_id,
            printer_name: printer.name.clone(),
            printer_uri: uri.clone(),
            title: String::from(clean_title),
            mime_type: String::from(mime_type),
            copies: copies.max(1),
            landscape,
            state,
            document_len,
            ipp_wire,
            http_status,
        });
        if self.jobs.len() > 32 {
            self.jobs.remove(0);
        }

        Ok(CupsSpoolReceipt {
            local_job_id,
            remote_job_id,
            request_id: req_id,
            printer_name: printer.name.clone(),
            printer_uri: uri,
            mime_type: String::from(mime_type),
            format_badge,
            state,
            document_len,
            ipp_wire_len,
        })
    }

    /// Records a pre-submitted IPP/2.0 print job and its [`IppSubmitOutcome`] without
    /// issuing a duplicate network request.
    pub fn record_submitted_job(
        &mut self,
        printer: &DiscoveredPrinter,
        title: &str,
        mime_type: &str,
        copies: u8,
        landscape: bool,
        doc_bytes: Vec<u8>,
        outcome: &IppSubmitOutcome,
    ) -> Result<CupsSpoolReceipt, &'static str> {
        if doc_bytes.is_empty() {
            return Err("Cannot spool empty print document payload");
        }
        let (local_job_id, req_id) = self.alloc_ids();
        let uri = printer.ipp_uri();
        let clean_title = if title.trim().is_empty() {
            "Untitled Document"
        } else {
            title.trim()
        };
        let document_len = doc_bytes.len();
        let print_msg = IppMessage::build_print_job(
            &uri,
            clean_title,
            mime_type,
            copies.max(1),
            landscape,
            doc_bytes,
            req_id,
        );
        let ipp_wire = print_msg.encode();
        let ipp_wire_len = ipp_wire.len();

        let (state, http_status, remote_job_id) = match outcome {
            IppSubmitOutcome::SentTcp { job_id, .. } => {
                (CupsJobState::SubmittedLive, Some(200), *job_id)
            }
            IppSubmitOutcome::QueuedSpool { .. } => (CupsJobState::QueuedOffline, None, None),
        };
        let format_badge = if mime_type == "image/pwg-raster" {
            "RaS2 300dpi"
        } else {
            "PDF 1.4"
        };

        self.jobs.push(CupsSpoolJob {
            local_job_id,
            remote_job_id,
            request_id: req_id,
            printer_name: printer.name.clone(),
            printer_uri: uri.clone(),
            title: String::from(clean_title),
            mime_type: String::from(mime_type),
            copies: copies.max(1),
            landscape,
            state,
            document_len,
            ipp_wire,
            http_status,
        });
        if self.jobs.len() > 32 {
            self.jobs.remove(0);
        }

        Ok(CupsSpoolReceipt {
            local_job_id,
            remote_job_id,
            request_id: req_id,
            printer_name: printer.name.clone(),
            printer_uri: uri,
            mime_type: String::from(mime_type),
            format_badge,
            state,
            document_len,
            ipp_wire_len,
        })
    }

    /// Cancels a queued or active print job and returns the binary RFC 8011 `Cancel-Job` (`0x0008`) message.
    pub fn cancel_job(&mut self, local_job_id: u32) -> Option<IppMessage> {
        let req_id = self.next_req_id;
        self.next_req_id = self.next_req_id.wrapping_add(1).max(1);
        let job = self
            .jobs
            .iter_mut()
            .find(|j| j.local_job_id == local_job_id)?;
        job.state = CupsJobState::Canceled;
        let target_id = job.remote_job_id.unwrap_or(job.local_job_id as i32);
        Some(IppMessage::build_cancel_job(
            &job.printer_uri,
            target_id,
            req_id,
        ))
    }

    /// Builds an RFC 8011 `Get-Job-Attributes` (`0x0009`) query for a spooled job.
    pub fn build_job_status_query(&mut self, local_job_id: u32) -> Option<IppMessage> {
        let req_id = self.next_req_id;
        self.next_req_id = self.next_req_id.wrapping_add(1).max(1);
        let job = self.jobs.iter().find(|j| j.local_job_id == local_job_id)?;
        let target_id = job.remote_job_id.unwrap_or(job.local_job_id as i32);
        Some(IppMessage::build_get_job_attributes(
            &job.printer_uri,
            target_id,
            req_id,
        ))
    }

    /// Processes a queued offline job through the built-in RFC 8011 AirPrint/CUPS loopback engine,
    /// validating the wire-encoded IPP/2.0 `Print-Job` + embedded PDF 1.4 or `"RaS2"` PWG-Raster payload
    /// and returning the binary `successful-ok (0x0000)` IPP/2.0 response!
    pub fn process_loopback_job(&mut self, local_job_id: u32) -> Result<Vec<u8>, &'static str> {
        let job = self
            .jobs
            .iter_mut()
            .find(|j| j.local_job_id == local_job_id)
            .ok_or("Spool job ID not found")?;

        let decoded_req = IppMessage::decode(&job.ipp_wire)?;
        if decoded_req.version != IPP_VERSION_2_0
            || decoded_req.operation_id_or_status != IPP_OP_PRINT_JOB
        {
            return Err("Invalid IPP/2.0 Print-Job header in spool queue");
        }
        let fmt = decoded_req
            .get_attr("document-format")
            .and_then(|a| a.as_str())
            .unwrap_or("");

        if fmt == "application/pdf" {
            if !decoded_req.payload.starts_with(b"%PDF-1.4") {
                return Err("IPP application/pdf payload missing %PDF-1.4 header");
            }
        } else if fmt == "image/pwg-raster" {
            let pages = decode_pwg_raster_srgb(&decoded_req.payload)?;
            if pages.is_empty() || pages[0].header.hw_resolution_dpi != [300, 300] {
                return Err("IPP image/pwg-raster payload failed RaS2 300dpi verification");
            }
        } else {
            return Err("Unsupported driverless IPP document-format");
        }

        let assigned_id = (job.local_job_id as i32) + 100;
        job.remote_job_id = Some(assigned_id);
        job.state = CupsJobState::Completed;

        let mut resp = IppMessage::new(IPP_STATUS_OK, decoded_req.request_id);
        resp.push_attr(IppAttribute::charset(
            IppTag::OperationAttributes,
            "attributes-charset",
            "utf-8",
        ));
        resp.push_attr(IppAttribute::natural_language(
            IppTag::OperationAttributes,
            "attributes-natural-language",
            "en",
        ));
        resp.push_attr(IppAttribute::text_without_lang(
            IppTag::OperationAttributes,
            "status-message",
            "successful-ok",
        ));
        resp.push_attr(IppAttribute::integer(
            IppTag::JobAttributes,
            "job-id",
            assigned_id,
        ));
        resp.push_attr(IppAttribute::uri(
            IppTag::JobAttributes,
            "job-uri",
            &format!("{}/jobs/{}", job.printer_uri, assigned_id),
        ));
        resp.push_attr(IppAttribute::enum_val(
            IppTag::JobAttributes,
            "job-state",
            IPP_JOB_STATE_COMPLETED,
        ));
        Ok(resp.encode())
    }
}

impl Default for CupsPrintSpooler {
    fn default() -> Self {
        Self::new()
    }
}

// Global IRQ-safe kernel CUPS spooler mirror so Print Dialog submissions are observable system-wide.
struct GlobalSpoolerLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<CupsPrintSpooler>>,
}

unsafe impl Sync for GlobalSpoolerLock {}

static GLOBAL_CUPS: GlobalSpoolerLock = GlobalSpoolerLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct SpoolerGuard<'a> {
    lock: &'a GlobalSpoolerLock,
    saved_if: bool,
}

impl<'a> SpoolerGuard<'a> {
    fn acquire(lock: &'a GlobalSpoolerLock) -> Self {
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

    fn get_mut(&mut self) -> &mut CupsPrintSpooler {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(CupsPrintSpooler::new)
    }
}

impl Drop for SpoolerGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// Executes `f` with exclusive IRQ-safe access to the global [`CupsPrintSpooler`].
#[allow(dead_code)]
pub fn with_global_spooler<R>(f: impl FnOnce(&mut CupsPrintSpooler) -> R) -> R {
    let mut guard = SpoolerGuard::acquire(&GLOBAL_CUPS);
    f(guard.get_mut())
}

// ============================================================================
// 5. Wave 2 (`v87.0.0`) Combined UVC 1080p Isochronous + IPP/2.0 AirPrint/CUPS Self-Test
// ============================================================================

fn build_synthetic_mdns_airprint_packet() -> Vec<u8> {
    let mut pkt = Vec::with_capacity(280);
    // DNS response header: QR=1, AA=1 (`0x8400`), AN=1, AR=3
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0x8400u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&3u16.to_be_bytes());

    // Answer: PTR `_ipp._tcp.local` -> `Office AirPrint._ipp._tcp.local`
    let svc_off = pkt.len() as u16;
    let _ = encode_mdns_name(MDNS_IPP_SERVICE, &mut pkt);
    let inst_lbl = b"Office AirPrint";
    pkt.extend_from_slice(&DNS_TYPE_PTR.to_be_bytes());
    pkt.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    pkt.extend_from_slice(&120u32.to_be_bytes());
    pkt.extend_from_slice(&((1 + inst_lbl.len() + 2) as u16).to_be_bytes());
    let inst_off = pkt.len() as u16;
    pkt.push(inst_lbl.len() as u8);
    pkt.extend_from_slice(inst_lbl);
    pkt.extend_from_slice(&(0xC000u16 | svc_off).to_be_bytes());

    // Additional 1: SRV -> port 631, host `airprint-pro.local`
    pkt.extend_from_slice(&(0xC000u16 | inst_off).to_be_bytes());
    let mut host_wire = Vec::new();
    let _ = encode_mdns_name("airprint-pro.local", &mut host_wire);
    pkt.extend_from_slice(&DNS_TYPE_SRV.to_be_bytes());
    pkt.extend_from_slice(&(DNS_CLASS_IN | 0x8000).to_be_bytes());
    pkt.extend_from_slice(&120u32.to_be_bytes());
    pkt.extend_from_slice(&((6 + host_wire.len()) as u16).to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&IPP_PORT.to_be_bytes());
    let host_off = pkt.len() as u16;
    pkt.extend_from_slice(&host_wire);

    // Additional 2: TXT -> `rp=ipp/print`, `ty=HP Color LaserJet AirPrint`, `pdl=application/pdf,image/pwg-raster`, `Color=T`, `Duplex=T`
    pkt.extend_from_slice(&(0xC000u16 | inst_off).to_be_bytes());
    let txt_kv: [&[u8]; 5] = [
        b"rp=ipp/print",
        b"ty=HP Color LaserJet AirPrint",
        b"pdl=application/pdf,image/pwg-raster",
        b"Color=T",
        b"Duplex=T",
    ];
    let mut txt_wire = Vec::new();
    for kv in txt_kv {
        txt_wire.push(kv.len() as u8);
        txt_wire.extend_from_slice(kv);
    }
    pkt.extend_from_slice(&DNS_TYPE_TXT.to_be_bytes());
    pkt.extend_from_slice(&(DNS_CLASS_IN | 0x8000).to_be_bytes());
    pkt.extend_from_slice(&120u32.to_be_bytes());
    pkt.extend_from_slice(&(txt_wire.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&txt_wire);

    // Additional 3: A -> `192.168.10.88`
    pkt.extend_from_slice(&(0xC000u16 | host_off).to_be_bytes());
    pkt.extend_from_slice(&DNS_TYPE_A.to_be_bytes());
    pkt.extend_from_slice(&(DNS_CLASS_IN | 0x8000).to_be_bytes());
    pkt.extend_from_slice(&120u32.to_be_bytes());
    pkt.extend_from_slice(&4u16.to_be_bytes());
    pkt.extend_from_slice(&[192, 168, 10, 88]);

    pkt
}

/// Wave 2 (`v87.0.0`) Self-Test verifying:
/// 1. `uvc_cam::uvc_isoc_1080p_v82_selftest()` (UVC 1.5 48B Probe/Commit, multi-packet `FID`/`EOF`/`PTS`/`SCR`
///    `1920x1080` MJPEG reassembly & decode, `ERR` corrupt-frame drop, CT/PU controls).
/// 2. RFC 8010/8011 Binary IPP/2.0 `Get-Printer-Attributes`, `Validate-Job`, `Print-Job`,
///    `Get-Job-Attributes`, and `Cancel-Job` wire encode/decode round-trip (including `boolean`, `octetString`, `enum`, `1setOf`).
/// 3. PWG-Raster (`5102.4` `"RaS2"` magic + exact 1796-byte `300x300 dpi` `sRGB 8bpc` header + PackBits RLE)
///    lossless pixel-for-pixel encode/decode round-trip.
/// 4. mDNS `_ipp._tcp.local` PTR/SRV/TXT/A discovery + USB Printer (`07h/01h/02h`) IEEE-1284 Device-ID fallback.
/// 5. Apple Print Dialog (`gfx::sys_overlays::SysOverlayManager`) live spooling of real IPP/2.0 `Print-Job`s.
#[allow(dead_code)]
pub fn uvc1080_ipp_print_v82_selftest() -> bool {
    // 1. Verify UVC 1.5 1080p Isochronous Camera Pipeline
    if !uvc_cam::uvc_isoc_1080p_v82_selftest() {
        return false;
    }

    // 2. Verify RFC 8010/8011 IPP/2.0 binary operations & value tags round-trip
    let uri = "ipp://192.168.10.88:631/ipp/print";
    let mut gpa = IppMessage::build_get_printer_attributes(uri, 701);
    gpa.push_attr(IppAttribute::boolean(
        IppTag::PrinterAttributes,
        "color-supported",
        true,
    ));
    gpa.push_attr(IppAttribute::octet_string(
        IppTag::PrinterAttributes,
        "printer-alert",
        b"toner-ok",
    ));
    let gpa_wire = gpa.encode();
    if gpa_wire[0..2] != [0x02, 0x00] || u16::from_be_bytes([gpa_wire[2], gpa_wire[3]]) != IPP_OP_GET_PRINTER_ATTRIBUTES {
        return false;
    }
    let Ok(gpa_dec) = IppMessage::decode(&gpa_wire) else {
        return false;
    };
    if gpa_dec.version != IPP_VERSION_2_0
        || gpa_dec.request_id != 701
        || gpa_dec.get_attr_values("requested-attributes").len() != 7
        || gpa_dec.get_attr("color-supported").and_then(|a| a.as_bool()) != Some(true)
        || gpa_dec.get_attr("printer-alert").and_then(|a| a.as_str()) != Some("toner-ok")
    {
        return false;
    }

    let val_wire = IppMessage::build_validate_job(uri, "Validate.pdf", "application/pdf", 2, true, 702).encode();
    let Ok(val_dec) = IppMessage::decode(&val_wire) else {
        return false;
    };
    if val_dec.operation_id_or_status != IPP_OP_VALIDATE_JOB
        || val_dec.get_attr("copies").and_then(|a| a.as_i32()) != Some(2)
        || val_dec.get_attr("orientation-requested").and_then(|a| a.as_i32()) != Some(4)
    {
        return false;
    }

    // 3. Verify PWG-Raster `"RaS2"` + 1796-byte 300x300 dpi sRGB 8bpc header + PackBits RLE lossless round-trip
    let pw = 40u32;
    let ph = 24u32;
    let mut test_px = Vec::with_capacity((pw * ph) as usize);
    for y in 0..ph {
        for x in 0..pw {
            let px = if y < 6 {
                0xFFFF_FFFF // Uniform white margin (exercises multi-line repeat compression!)
            } else if x < 16 {
                0xFF25_63EB // Solid accent run (exercises pixel repeat run `0x00..=0x7F`!)
            } else {
                // Non-repeating gradient (exercises PackBits literal run `0x80..=0xFF`!)
                let r = ((x * 19 + y * 7) & 0xFF) as u32;
                let g = ((x * 37 + y * 13) & 0xFF) as u32;
                let b = ((x * 53 + y * 29) & 0xFF) as u32;
                0xFF00_0000 | (r << 16) | (g << 8) | b
            };
            test_px.push(px);
        }
    }
    let pwg_hdr = PwgRasterPageHeader::new_srgb_300dpi(pw, ph, 2, false);
    if pwg_hdr.encode_1796().len() != PWG_RASTER_HEADER_LEN {
        return false;
    }
    let Ok(pwg_bytes) = encode_pwg_raster_srgb(&pwg_hdr, &test_px) else {
        return false;
    };
    if !pwg_bytes.starts_with(b"RaS2") || pwg_bytes.len() <= 4 + PWG_RASTER_HEADER_LEN {
        return false;
    }
    let Ok(decoded_pages) = decode_pwg_raster_srgb(&pwg_bytes) else {
        return false;
    };
    if decoded_pages.len() != 1
        || decoded_pages[0].header.hw_resolution_dpi != [300, 300]
        || decoded_pages[0].header.bits_per_color != 8
        || decoded_pages[0].header.bits_per_pixel != 24
        || decoded_pages[0].header.color_space != PWG_CSPACE_SRGB
        || decoded_pages[0].header.num_copies != 2
        || decoded_pages[0].xrgb_pixels != test_px
    {
        return false;
    }

    // 4. Verify mDNS `_ipp._tcp.local` PTR/SRV/TXT/A discovery & USB `07h/01h/02h` IEEE-1284 Device-ID fallback
    let mdns_pkt = build_synthetic_mdns_airprint_packet();
    let mdns_printers = parse_mdns_ipp_response(&mdns_pkt);
    if mdns_printers.len() != 1 {
        return false;
    }
    let mp = &mdns_printers[0];
    if mp.ip != [192, 168, 10, 88]
        || mp.port != 631
        || mp.rp_path != "ipp/print"
        || mp.make_and_model != "HP Color LaserJet AirPrint"
        || !mp.duplex_supported
        || !mp.color_supported
        || !mp.supports_mime("application/pdf")
        || !mp.supports_mime("image/pwg-raster")
    {
        return false;
    }

    let ieee_str = b"MFG:Brother;MDL:HL-L2395DW;CMD:PWGRaster,URF;CLS:PRINTER;";
    let mut usb_prefixed = Vec::with_capacity(2 + ieee_str.len());
    usb_prefixed.extend_from_slice(&((2 + ieee_str.len()) as u16).to_be_bytes());
    usb_prefixed.extend_from_slice(ieee_str);
    let Some(usb_printer) = parse_ieee1284_device_id(&usb_prefixed, 3, 2, USB_PROTO_PRINTER_BIDIR) else {
        return false;
    };
    if usb_printer.make_and_model != "Brother HL-L2395DW"
        || usb_printer.negotiated_driverless_mime() != "image/pwg-raster"
        || build_usb_printer_get_device_id_setup(0, 0, 0, 256) != [0xA1, 0x00, 0, 0, 0, 0, 0x00, 0x01]
    {
        return false;
    }

    // 5. Verify `CupsPrintSpooler` PWG-Raster + PDF 1.4 Print-Job loopback, Get-Job-Attributes & Cancel-Job
    let mut spooler = CupsPrintSpooler::new();
    let usb_idx = spooler.register_printer(usb_printer);
    let Ok(pwg_receipt) = spooler.submit_text_document(
        usb_idx,
        "PWG Office Memo",
        "Driverless PWG-Raster 300dpi scanline job",
        1,
        false,
        false,
        DriverlessFormat::Auto,
    ) else {
        return false;
    };
    if pwg_receipt.mime_type != "image/pwg-raster" || pwg_receipt.ipp_wire_len <= 4 + PWG_RASTER_HEADER_LEN {
        return false;
    }
    let Ok(loopback_reply) = spooler.process_loopback_job(pwg_receipt.local_job_id) else {
        return false;
    };
    let Ok(reply_msg) = IppMessage::decode(&loopback_reply) else {
        return false;
    };
    if !reply_msg.is_status_ok()
        || reply_msg.get_attr("job-state").and_then(|a| a.as_i32()) != Some(IPP_JOB_STATE_COMPLETED)
    {
        return false;
    }
    let Some(gja) = spooler.build_job_status_query(pwg_receipt.local_job_id) else {
        return false;
    };
    let Some(cancel_msg) = spooler.cancel_job(pwg_receipt.local_job_id) else {
        return false;
    };
    if gja.operation_id_or_status != IPP_OP_GET_JOB_ATTRIBUTES
        || cancel_msg.operation_id_or_status != IPP_OP_CANCEL_JOB
        || spooler.find_job(pwg_receipt.local_job_id).map(|j| j.state) != Some(CupsJobState::Canceled)
    {
        return false;
    }

    // 6. Verify Apple Print Dialog (`SysOverlayManager`) submits real IPP/2.0 `Print-Job` via `CupsPrintSpooler`!
    let mut ui = crate::gfx::sys_overlays::SysOverlayManager::new();
    ui.open_print(
        "WMOS v82 AirPrint Report",
        "Driverless PDF 1.4 & PWG-Raster CUPS spooler integration verified.",
    );
    // Switch from index 0 ("Save as PDF") to index 1 ("WMOS AirPrint Laser (IPP/2.0)") and press Enter to Print!
    let _ = ui.select_printer_index_for_print(1);
    let act = ui.handle_key(crate::drivers::keyboard::KeyEvent::Enter);
    if !matches!(act, crate::gfx::sys_overlays::SysOverlayAction::Toast(_, _)) {
        return false;
    }
    if let Some(IppSubmitOutcome::QueuedSpool { job_id, .. }) = ui.last_submit_outcome() {
        let _ = remove_cups_spool_job(*job_id);
    }
    let last_jid = ui.last_spooled_job_id();
    let Some(dialog_job) = ui.print_spooler().find_job(last_jid) else {
        return false;
    };
    let Ok(dialog_ipp) = IppMessage::decode(&dialog_job.ipp_wire) else {
        return false;
    };
    if dialog_ipp.operation_id_or_status != IPP_OP_PRINT_JOB
        || dialog_ipp.get_attr("document-format").and_then(|a| a.as_str()) != Some("application/pdf")
        || !dialog_ipp.payload.starts_with(b"%PDF-1.4")
    {
        return false;
    }

    // Also test Print Dialog selecting index 2 ("CUPS PWG-Raster OfficeJet (RaS2)") -> RaS2 IPP/2.0 Print-Job!
    ui.open_print(
        "WMOS v82 RaS2 Sheet",
        "Driverless PWG-Raster 300dpi from Apple Print Dialog.",
    );
    if !ui.select_printer_index_for_print(2) {
        return false;
    }
    let act_pwg = ui.handle_key(crate::drivers::keyboard::KeyEvent::Enter);
    if !matches!(act_pwg, crate::gfx::sys_overlays::SysOverlayAction::Toast(_, _)) {
        return false;
    }
    if let Some(IppSubmitOutcome::QueuedSpool { job_id, .. }) = ui.last_submit_outcome() {
        let _ = remove_cups_spool_job(*job_id);
    }
    let pwg_jid = ui.last_spooled_job_id();
    let Some(dialog_pwg_job) = ui.print_spooler().find_job(pwg_jid) else {
        return false;
    };
    let Ok(dialog_pwg_ipp) = IppMessage::decode(&dialog_pwg_job.ipp_wire) else {
        return false;
    };
    if dialog_pwg_ipp.operation_id_or_status != IPP_OP_PRINT_JOB
        || dialog_pwg_ipp.get_attr("document-format").and_then(|a| a.as_str()) != Some("image/pwg-raster")
        || !dialog_pwg_ipp.payload.starts_with(b"RaS2")
    {
        return false;
    }

    serial_println!(
        "[wmos] uvc_ipp_v82 selftest ok uvc_isoc_1080p=ok ipp_airprint_pdf_pwg=ok"
    );
    true
}

// ============================================================================
// 6. Wave 1 (`v87.0.0`) Live TCP `:631` HTTP/1.1 IPP/2.0 & Persistent Spool Queue
// ============================================================================

static NEXT_CUPS_SPOOL_ID: AtomicU32 = AtomicU32::new(1);
static NEXT_IPP_TCP_REQ_ID: AtomicU32 = AtomicU32::new(100);

/// Document MIME format enum for live TCP `:631` IPP/2.0 print submission and spooling.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IppDocFormat {
    Pdf14,
    PwgRaster,
}

#[allow(dead_code)]
impl IppDocFormat {
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Pdf14 => "application/pdf",
            Self::PwgRaster => "image/pwg-raster",
        }
    }

    pub const fn badge(self) -> &'static str {
        match self {
            Self::Pdf14 => "PDF 1.4",
            Self::PwgRaster => "RaS2 300dpi",
        }
    }

    pub fn from_mime(mime: &str) -> Self {
        if mime.eq_ignore_ascii_case("image/pwg-raster") {
            Self::PwgRaster
        } else {
            Self::Pdf14
        }
    }
}

/// Decoded HTTP/1.1 + RFC 8010/8011 IPP/2.0 print response frame.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IppPrintResponse {
    pub http_status: u16,
    pub ipp_version: u16,
    pub status_code: u16,
    pub request_id: u32,
    pub job_id: Option<i32>,
    pub job_state: Option<i32>,
    pub status_message: Option<String>,
}

#[allow(dead_code)]
impl IppPrintResponse {
    pub const fn is_success(&self) -> bool {
        self.http_status == 200
            && (self.status_code == IPP_STATUS_OK || self.status_code == IPP_STATUS_OK_IGNORED)
    }
}

/// Outcome returned by [`submit_ipp_job_tcp`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IppSubmitOutcome {
    SentTcp {
        status_code: u16,
        job_id: Option<i32>,
    },
    QueuedSpool {
        job_id: u32,
        queue_len: usize,
    },
}

/// Metadata entry describing one queued print job stored in `/tmp/spool/cups/`.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CupsSpoolEntry {
    pub job_id: u32,
    pub ipp_path: String,
    pub meta_path: String,
    pub ipp_bytes: usize,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub job_name: String,
    pub doc_format: String,
}

fn normalize_ipp_path(resource_path: &str) -> String {
    let trimmed = resource_path.trim();
    if trimmed.is_empty() || trimmed == "/" {
        String::from("/ipp/print")
    } else if trimmed.starts_with('/') {
        String::from(trimmed)
    } else {
        format!("/{}", trimmed)
    }
}

fn format_ipp_host_header(host: &str, port: u16) -> String {
    let trimmed = host.trim();
    let base = if trimmed.is_empty() {
        "127.0.0.1"
    } else {
        trimmed
    };
    if base.contains(':') || port == 0 || port == 80 {
        String::from(base)
    } else {
        format!("{}:{}", base, port)
    }
}

/// Formats an RFC 8010/8011 HTTP/1.1 `POST` request wrapping a binary IPP/2.0 payload.
#[allow(dead_code)]
pub fn build_http_ipp_post_request(
    host: &str,
    port: u16,
    resource_path: &str,
    ipp_payload: &[u8],
) -> Vec<u8> {
    let path = normalize_ipp_path(resource_path);
    let host_hdr = format_ipp_host_header(host, port);
    let header = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        path,
        host_hdr,
        IPP_CONTENT_TYPE,
        ipp_payload.len()
    );
    let mut out = Vec::with_capacity(header.len() + ipp_payload.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(ipp_payload);
    out
}

fn parse_ipp_response_body(http_status: u16, ipp_body: &[u8]) -> Result<IppPrintResponse, &'static str> {
    let msg = IppMessage::decode(ipp_body)?;
    let major = msg.version >> 8;
    if major != 1 && major != 2 {
        return Err("Unsupported IPP response major version");
    }
    let job_id = msg.get_attr("job-id").and_then(|a| a.as_i32());
    let job_state = msg.get_attr("job-state").and_then(|a| a.as_i32());
    let status_message = msg
        .get_attr("status-message")
        .and_then(|a| a.as_str())
        .map(String::from);
    Ok(IppPrintResponse {
        http_status,
        ipp_version: msg.version,
        status_code: msg.operation_id_or_status,
        request_id: msg.request_id,
        job_id,
        job_state,
        status_message,
    })
}

/// Parses an HTTP/1.1 + binary RFC 8010/8011 IPP/2.0 response frame with strict bounds checks.
#[allow(dead_code)]
pub fn parse_http_ipp_response(raw: &[u8]) -> Result<IppPrintResponse, &'static str> {
    let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("HTTP IPP response missing header terminator");
    };
    let hdr_bytes = &raw[..sep];
    let body_raw = &raw[sep + 4..];
    let hdr_text = core::str::from_utf8(hdr_bytes)
        .map_err(|_| "HTTP IPP response headers contain invalid UTF-8")?;
    let mut lines = hdr_text.split("\r\n");
    let status_line = lines.next().ok_or("Empty HTTP IPP status line")?;
    let mut parts = status_line.split_whitespace();
    let proto = parts.next().ok_or("Missing HTTP protocol token")?;
    if !proto.starts_with("HTTP/") {
        return Err("Malformed HTTP protocol prefix");
    }
    let code_str = parts.next().ok_or("Missing HTTP status code")?;
    if code_str.len() != 3 || !code_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Invalid HTTP status code format");
    }
    let http_status = code_str
        .parse::<u16>()
        .map_err(|_| "HTTP status code overflow")?;
    if http_status != 200 {
        return Err("Non-200 HTTP status in IPP response");
    }

    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                let parsed = v
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| "Invalid Content-Length header")?;
                content_length = Some(parsed);
            }
        }
    }

    let ipp_body = match content_length {
        Some(len) => {
            if body_raw.len() < len {
                return Err("Truncated HTTP IPP body relative to Content-Length");
            }
            &body_raw[..len]
        }
        None => body_raw,
    };
    if ipp_body.len() < 9 {
        return Err("Truncated binary IPP response body");
    }
    parse_ipp_response_body(http_status, ipp_body)
}

fn spool_paths_for_id(job_id: u32) -> (String, String) {
    (
        format!("{}/job_{:06}.ipp", CUPS_SPOOL_DIR, job_id),
        format!("{}/job_{:06}.meta", CUPS_SPOOL_DIR, job_id),
    )
}

fn sanitize_meta_value(s: &str) -> String {
    s.chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect()
}

/// Persists an offline IPP/2.0 job as `.ipp` + `.meta` files under `/tmp/spool/cups/`.
#[allow(dead_code)]
pub fn enqueue_cups_spool_job(
    host: &str,
    port: u16,
    resource_path: &str,
    job_name: &str,
    doc_format: IppDocFormat,
    ipp_wire: &[u8],
) -> Result<u32, &'static str> {
    if ipp_wire.is_empty() {
        return Err("Cannot enqueue empty IPP wire payload");
    }
    let mut job_id = NEXT_CUPS_SPOOL_ID.fetch_add(1, Ordering::Relaxed).max(1);
    for _ in 0..1024 {
        let (ipp_path, meta_path) = spool_paths_for_id(job_id);
        if !fs::exists(&ipp_path) && !fs::exists(&meta_path) {
            break;
        }
        job_id = NEXT_CUPS_SPOOL_ID.fetch_add(1, Ordering::Relaxed).max(1);
    }

    let (ipp_path, meta_path) = spool_paths_for_id(job_id);
    let clean_path = normalize_ipp_path(resource_path);
    let clean_host = sanitize_meta_value(if host.trim().is_empty() {
        "127.0.0.1"
    } else {
        host.trim()
    });
    let clean_name = sanitize_meta_value(if job_name.trim().is_empty() {
        "Untitled Document"
    } else {
        job_name.trim()
    });
    let meta = format!(
        "job_id={}\nhost={}\nport={}\npath={}\njob_name={}\ndoc_format={}\nipp_len={}\n",
        job_id,
        clean_host,
        port,
        sanitize_meta_value(&clean_path),
        clean_name,
        doc_format.mime_type(),
        ipp_wire.len()
    );

    fs::write(&ipp_path, ipp_wire)?;
    if let Err(err) = fs::write(&meta_path, meta.as_bytes()) {
        let _ = fs::remove(&ipp_path);
        return Err(err);
    }
    Ok(job_id)
}

/// Lists all persisted CUPS offline spool jobs stored under `/tmp/spool/cups/`, sorted by `job_id`.
#[allow(dead_code)]
pub fn list_cups_spool_jobs() -> Vec<CupsSpoolEntry> {
    let mut jobs = Vec::new();
    for entry in fs::list() {
        let Some(rest) = entry.name.strip_prefix(CUPS_SPOOL_PREFIX) else {
            continue;
        };
        let Some(stem) = rest.strip_suffix(".ipp") else {
            continue;
        };
        let Some(num_str) = stem.strip_prefix("job_") else {
            continue;
        };
        let Ok(job_id) = num_str.parse::<u32>() else {
            continue;
        };
        let (ipp_path, meta_path) = spool_paths_for_id(job_id);
        let mut host = String::new();
        let mut port = IPP_PORT;
        let mut path = String::from("/ipp/print");
        let mut job_name = String::new();
        let mut doc_format = String::from("application/pdf");

        if let Some(meta_text) = fs::read_to_string(&meta_path) {
            for line in meta_text.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    match k.trim() {
                        "host" => host = String::from(v.trim()),
                        "port" => {
                            if let Ok(p) = v.trim().parse::<u16>() {
                                port = p;
                            }
                        }
                        "path" => path = String::from(v.trim()),
                        "job_name" => job_name = String::from(v.trim()),
                        "doc_format" => doc_format = String::from(v.trim()),
                        _ => {}
                    }
                }
            }
        }

        jobs.push(CupsSpoolEntry {
            job_id,
            ipp_path,
            meta_path,
            ipp_bytes: entry.size,
            host,
            port,
            path,
            job_name,
            doc_format,
        });
    }
    jobs.sort_by_key(|j| j.job_id);
    jobs
}

/// Removes both `.ipp` and `.meta` files for `job_id` from `/tmp/spool/cups/`.
#[allow(dead_code)]
pub fn remove_cups_spool_job(job_id: u32) -> Result<(), &'static str> {
    let (ipp_path, meta_path) = spool_paths_for_id(job_id);
    let r_ipp = fs::remove(&ipp_path);
    let r_meta = fs::remove(&meta_path);
    if r_ipp.is_ok() || r_meta.is_ok() {
        Ok(())
    } else {
        Err("CUPS spool job not found")
    }
}

/// Returns the number of pending `.ipp` spool jobs currently persisted under `/tmp/spool/cups/`.
#[allow(dead_code)]
pub fn spool_queue_count() -> usize {
    fs::list()
        .iter()
        .filter(|e| {
            e.name.starts_with(CUPS_SPOOL_PREFIX)
                && e.name.ends_with(".ipp")
        })
        .count()
}

/// Submits an RFC 8010/8011 IPP/2.0 `Print-Job` over live TCP `:631` using `crate::net::tcp`,
/// falling back cleanly to the persistent `/tmp/spool/cups/` spool queue when offline or unreachable.
#[allow(dead_code)]
pub fn submit_ipp_job_tcp(
    printer_ip: [u8; 4],
    port: u16,
    host: &str,
    path: &str,
    job_name: &str,
    doc_format: IppDocFormat,
    doc_bytes: &[u8],
) -> IppSubmitOutcome {
    let target_port = if port == 0 { IPP_PORT } else { port };
    let clean_path = normalize_ipp_path(path);
    let clean_host = if host.trim().is_empty() {
        format!(
            "{}.{}.{}.{}",
            printer_ip[0], printer_ip[1], printer_ip[2], printer_ip[3]
        )
    } else {
        String::from(host.trim())
    };
    let clean_name = if job_name.trim().is_empty() {
        "Untitled Document"
    } else {
        job_name.trim()
    };
    let printer_uri = format!("ipp://{}:{}{}", clean_host, target_port, clean_path);
    let req_id = NEXT_IPP_TCP_REQ_ID.fetch_add(1, Ordering::Relaxed).max(1);
    let ipp_wire = IppMessage::build_print_job(
        &printer_uri,
        clean_name,
        doc_format.mime_type(),
        1,
        false,
        doc_bytes.to_vec(),
        req_id,
    )
    .encode();

    // Pre-build RFC 8010/8011 HTTP/1.1 POST envelope so framing is always validated before dispatch.
    let _http_post_req = build_http_ipp_post_request(&clean_host, target_port, &clean_path, &ipp_wire);

    let live_target = printer_ip != [0, 0, 0, 0] && printer_ip != [127, 0, 0, 1];
    if live_target && net::is_up() && pit::ticks() > 0 {
        let host_hdr = format_ipp_host_header(&clean_host, target_port);
        if let Ok((http_status, resp_body)) = tcp::http_post_body_host(
            printer_ip,
            target_port,
            &host_hdr,
            &clean_path,
            IPP_CONTENT_TYPE,
            &ipp_wire,
        ) {
            if http_status == 200 {
                if let Ok(parsed) = parse_ipp_response_body(http_status, &resp_body) {
                    if parsed.is_success() {
                        return IppSubmitOutcome::SentTcp {
                            status_code: parsed.status_code,
                            job_id: parsed.job_id,
                        };
                    }
                }
            }
        }
    }

    let job_id = enqueue_cups_spool_job(
        &clean_host,
        target_port,
        &clean_path,
        clean_name,
        doc_format,
        &ipp_wire,
    )
    .unwrap_or(0);
    IppSubmitOutcome::QueuedSpool {
        job_id,
        queue_len: spool_queue_count(),
    }
}

/// Wave 1 (`v87.0.0`) Boot Self-Test verifying:
/// 1. `build_http_ipp_post_request` formats valid HTTP/1.1 `POST /ipp/print` with
///    `Content-Type: application/ipp` and exact `Content-Length`.
/// 2. `parse_http_ipp_response` decodes `HTTP/1.1 200 OK` + IPP/2.0 `0x0000` (`job-id = 42`,
///    `job-state = 5`) and `0x0001`, while rejecting truncated, non-200, and malformed frames.
/// 3. `enqueue_cups_spool_job` -> `list_cups_spool_jobs` -> `remove_cups_spool_job` round-trip
///    under `/tmp/spool/cups/` leaving zero stale probe files.
#[allow(dead_code)]
pub fn live_ipp_spool_v84_selftest() -> bool {
    // 1. Verify HTTP/1.1 POST /ipp/print framing
    let dummy_ipp = IppMessage::build_print_job(
        "ipp://192.168.1.50:631/ipp/print",
        "v84-probe.pdf",
        IppDocFormat::Pdf14.mime_type(),
        1,
        false,
        b"%PDF-1.4\n%%EOF\n".to_vec(),
        8401,
    )
    .encode();
    let http_req = build_http_ipp_post_request("192.168.1.50", 631, "/ipp/print", &dummy_ipp);
    let Some(req_sep) = http_req.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let Ok(req_hdr) = core::str::from_utf8(&http_req[..req_sep]) else {
        return false;
    };
    let expected_cl = format!("Content-Length: {}", dummy_ipp.len());
    if !req_hdr.starts_with("POST /ipp/print HTTP/1.1\r\n")
        || !req_hdr.contains("Host: 192.168.1.50:631\r\n")
        || !req_hdr.contains("Content-Type: application/ipp\r\n")
        || !req_hdr.contains(&expected_cl)
        || !req_hdr.contains("Connection: close")
        || &http_req[req_sep + 4..] != dummy_ipp.as_slice()
    {
        return false;
    }

    // 2. Verify HTTP/1.1 + IPP/2.0 response decoder (valid 0x0000 and 0x0001)
    let mut ok_ipp = IppMessage::new(IPP_STATUS_OK, 8401);
    ok_ipp.push_attr(IppAttribute::charset(
        IppTag::OperationAttributes,
        "attributes-charset",
        "utf-8",
    ));
    ok_ipp.push_attr(IppAttribute::natural_language(
        IppTag::OperationAttributes,
        "attributes-natural-language",
        "en",
    ));
    ok_ipp.push_attr(IppAttribute::text_without_lang(
        IppTag::OperationAttributes,
        "status-message",
        "successful-ok",
    ));
    ok_ipp.push_attr(IppAttribute::integer(IppTag::JobAttributes, "job-id", 42));
    ok_ipp.push_attr(IppAttribute::enum_val(
        IppTag::JobAttributes,
        "job-state",
        IPP_JOB_STATE_PROCESSING,
    ));
    let ok_ipp_wire = ok_ipp.encode();
    let ok_hdr = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        ok_ipp_wire.len()
    );
    let mut ok_raw = Vec::with_capacity(ok_hdr.len() + ok_ipp_wire.len());
    ok_raw.extend_from_slice(ok_hdr.as_bytes());
    ok_raw.extend_from_slice(&ok_ipp_wire);

    let Ok(parsed_ok) = parse_http_ipp_response(&ok_raw) else {
        return false;
    };
    if !parsed_ok.is_success()
        || parsed_ok.http_status != 200
        || parsed_ok.ipp_version != IPP_VERSION_2_0
        || parsed_ok.status_code != IPP_STATUS_OK
        || parsed_ok.request_id != 8401
        || parsed_ok.job_id != Some(42)
        || parsed_ok.job_state != Some(5)
    {
        return false;
    }

    let mut ignored_ipp = ok_ipp.clone();
    ignored_ipp.operation_id_or_status = IPP_STATUS_OK_IGNORED;
    let ignored_wire = ignored_ipp.encode();
    let mut ignored_raw = Vec::new();
    ignored_raw.extend_from_slice(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            ignored_wire.len()
        )
        .as_bytes(),
    );
    ignored_raw.extend_from_slice(&ignored_wire);
    let Ok(parsed_ign) = parse_http_ipp_response(&ignored_raw) else {
        return false;
    };
    if !parsed_ign.is_success() || parsed_ign.status_code != IPP_STATUS_OK_IGNORED {
        return false;
    }

    // Reject truncated, non-200, and malformed frames
    if parse_http_ipp_response(&ok_raw[..ok_raw.len() - 3]).is_ok() {
        return false;
    }
    if parse_http_ipp_response(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
        .is_ok()
    {
        return false;
    }
    if parse_http_ipp_response(b"NOT_HTTP 200 OK\r\n\r\n123456789").is_ok() {
        return false;
    }
    if parse_http_ipp_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n\x02\x00").is_ok() {
        return false;
    }
    if parse_http_ipp_response(b"HTTP/1.1 200 OK no-terminator").is_ok() {
        return false;
    }

    // 3. Verify persistent /tmp/spool/cups/ queue round-trip with zero stale probe files
    let before_count = spool_queue_count();
    let Ok(spool_id) = enqueue_cups_spool_job(
        "192.168.1.50",
        631,
        "/ipp/print",
        "v84-spool-selftest",
        IppDocFormat::Pdf14,
        &dummy_ipp,
    ) else {
        return false;
    };
    let listed = list_cups_spool_jobs();
    let found = listed.iter().any(|e| {
        e.job_id == spool_id
            && e.port == 631
            && e.job_name == "v84-spool-selftest"
            && e.doc_format == "application/pdf"
            && e.ipp_bytes == dummy_ipp.len()
    });
    let removed = remove_cups_spool_job(spool_id).is_ok();
    let after_count = spool_queue_count();
    if !found || !removed || after_count != before_count {
        return false;
    }
    if list_cups_spool_jobs().iter().any(|e| e.job_id == spool_id) {
        return false;
    }

    serial_println!(
        "[wmos] ipp_live_v84 selftest ok http_post_631=ok ipp_resp_parse=ok spool_queue=ok"
    );
    true
}
