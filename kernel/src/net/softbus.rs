//! HarmonyOS Distributed SoftBus + Apple Universal Control & AirPlay 2 Screen Mirroring Engine.
//!
//! Pure-Rust `#![no_std]` implementation using WMOS cryptography (`x25519`, `sha256`,
//! `chacha20`) and pure integer arithmetic:
//! - Device capability discovery beacons, Short Authentication String (SAS) trust pairing,
//!   and X25519 -> SHA-256 -> ChaCha20-Poly1305 AEAD encrypted sessions with strict monotonic
//!   anti-replay protection (`MAGIC = b"WMSB"`).
//! - Apple Universal Control / HarmonyOS mouse & keyboard edge-crossing controller and
//!   compact binary `RemoteInputEvent` codec.
//! - AirPlay 2 / Miracast dirty-tile + Delta-RLE `XRGB8888` framebuffer codec.
//! - Distributed App Continuity `HandoffBundle` codec carried inside encrypted SoftBus envelopes.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::crypto::chacha20;
use crate::crypto::sha256::Sha256;
use crate::crypto::x25519;

/// SoftBus wire protocol magic header (`"WMSB"`).
#[allow(dead_code)]
pub const SOFTBUS_MAGIC: [u8; 4] = *b"WMSB";
/// Default UDP/TCP transport port for WMOS Distributed SoftBus sessions.
#[allow(dead_code)]
pub const SOFTBUS_PORT: u16 = 19998;
/// Fixed header length of an encrypted SoftBus envelope (`magic[4] + seq[8] + msg_type[1]`).
#[allow(dead_code)]
pub const ENVELOPE_HEADER_LEN: usize = 13;
/// Poly1305 authentication tag length appended to every sealed SoftBus envelope.
#[allow(dead_code)]
pub const ENVELOPE_TAG_LEN: usize = 16;

/// SoftBus message type: cleartext discovery capability beacon.
#[allow(dead_code)]
pub const MSG_DISCOVERY_BEACON: u8 = 0x01;
/// SoftBus message type: trust pairing request.
#[allow(dead_code)]
pub const MSG_PAIR_REQUEST: u8 = 0x02;
/// SoftBus message type: trust pairing confirmation.
#[allow(dead_code)]
pub const MSG_PAIR_CONFIRM: u8 = 0x03;
/// SoftBus message type: Universal Control remote mouse/keyboard/scroll event.
#[allow(dead_code)]
pub const MSG_UNIVERSAL_INPUT: u8 = 0x10;
/// SoftBus message type: AirPlay 2 / Miracast Delta-RLE framebuffer delta.
#[allow(dead_code)]
pub const MSG_AIRPLAY_MIRROR: u8 = 0x20;
/// SoftBus message type: Distributed App Continuity Handoff bundle.
#[allow(dead_code)]
pub const MSG_HANDOFF_BUNDLE: u8 = 0x30;
/// SoftBus message type: Distributed Clipboard UTF-8 sync payload.
#[allow(dead_code)]
pub const MSG_DIST_CLIPBOARD: u8 = 0x31;
/// SoftBus message type: Distributed Audio routing packet.
#[allow(dead_code)]
pub const MSG_DIST_AUDIO: u8 = 0x40;
/// SoftBus message type: Session keepalive heartbeat.
#[allow(dead_code)]
pub const MSG_HEARTBEAT: u8 = 0x7F;

/// Capability bit: Universal Control keyboard and mouse sharing.
#[allow(dead_code)]
pub const CAP_UNIVERSAL_INPUT: u32 = 1 << 0;
/// Capability bit: AirPlay 2 / Miracast screen mirroring sink/source.
#[allow(dead_code)]
pub const CAP_AIRPLAY_MIRROR: u32 = 1 << 1;
/// Capability bit: Distributed universal clipboard synchronization.
#[allow(dead_code)]
pub const CAP_DIST_CLIPBOARD: u32 = 1 << 2;
/// Capability bit: Cross-device application continuity handoff.
#[allow(dead_code)]
pub const CAP_APP_CONTINUITY: u32 = 1 << 3;
/// Capability bit: Distributed low-latency audio routing.
#[allow(dead_code)]
pub const CAP_DIST_AUDIO: u32 = 1 << 4;

/// AirPlay Delta-RLE frame packet magic (`"WMIR"`).
#[allow(dead_code)]
pub const MIRROR_MAGIC: [u8; 4] = *b"WMIR";
/// AirPlay Delta-RLE codec wire format version.
#[allow(dead_code)]
pub const MIRROR_VERSION: u8 = 1;
/// Square tile edge length in pixels for dirty-tile screen mirroring.
#[allow(dead_code)]
pub const MIRROR_TILE_SIZE: usize = 16;

/// App Continuity Handoff binary payload magic (`"WMHO"`).
#[allow(dead_code)]
pub const HANDOFF_MAGIC: [u8; 4] = *b"WMHO";
/// App Continuity Handoff wire format version.
#[allow(dead_code)]
pub const HANDOFF_VERSION: u8 = 1;
/// Upper bound per string field when decoding untrusted discovery or handoff payloads.
#[allow(dead_code)]
pub const MAX_TEXT_FIELD_LEN: usize = 16 * 1024;

const TILE_ENC_SOLID: u8 = 0x00;
const TILE_ENC_DELTA_RLE: u8 = 0x01;
const TILE_ENC_RAW: u8 = 0x02;

const RLE_OP_SKIP: u8 = 0x00;
const RLE_OP_REPEAT: u8 = 0x40;
const RLE_OP_LITERAL: u8 = 0x80;
const RLE_OP_MASK: u8 = 0xC0;
const RLE_LEN_MASK: u8 = 0x3F;
const RLE_MAX_RUN: usize = 64;

const INPUT_TAG_MOUSE_MOVE: u8 = 0x01;
const INPUT_TAG_MOUSE_BUTTON: u8 = 0x02;
const INPUT_TAG_KEY_PRESS: u8 = 0x03;
const INPUT_TAG_SCROLL: u8 = 0x04;

// ============================================================================
// 1. Device Capability Discovery & Trust Pairing
// ============================================================================

/// Physical device category advertised on the SoftBus discovery mesh.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DeviceFormFactor {
    Desktop = 0,
    Tablet = 1,
    Phone = 2,
    SmartDisplay = 3,
    Watch = 4,
}

#[allow(dead_code)]
impl DeviceFormFactor {
    /// Converts this form factor into its wire-format discriminant.
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Parses a wire-format discriminant into a `DeviceFormFactor`.
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Desktop),
            1 => Some(Self::Tablet),
            2 => Some(Self::Phone),
            3 => Some(Self::SmartDisplay),
            4 => Some(Self::Watch),
            _ => None,
        }
    }

    /// Returns a human-readable label for diagnostics and UI lists.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Tablet => "Tablet",
            Self::Phone => "Phone",
            Self::SmartDisplay => "SmartDisplay",
            Self::Watch => "Watch",
        }
    }
}

/// Typed SoftBus peer capability bitflags (`u32`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SoftBusCaps(pub u32);

#[allow(dead_code)]
impl SoftBusCaps {
    pub const CAP_UNIVERSAL_INPUT: u32 = CAP_UNIVERSAL_INPUT;
    pub const CAP_AIRPLAY_MIRROR: u32 = CAP_AIRPLAY_MIRROR;
    pub const CAP_DIST_CLIPBOARD: u32 = CAP_DIST_CLIPBOARD;
    pub const CAP_APP_CONTINUITY: u32 = CAP_APP_CONTINUITY;
    pub const CAP_DIST_AUDIO: u32 = CAP_DIST_AUDIO;
    pub const ALL: u32 = CAP_UNIVERSAL_INPUT
        | CAP_AIRPLAY_MIRROR
        | CAP_DIST_CLIPBOARD
        | CAP_APP_CONTINUITY
        | CAP_DIST_AUDIO;

    /// Masks `bits` to the set of recognized SoftBus capability flags.
    pub const fn new(bits: u32) -> Self {
        Self(bits & Self::ALL)
    }

    /// Returns the raw `u32` capability bitmask.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns `true` when all bits in `flag` are enabled.
    pub const fn contains(self, flag: u32) -> bool {
        (self.0 & flag) == flag
    }

    /// Returns the union of two capability sets.
    pub const fn union(self, other: Self) -> Self {
        Self((self.0 | other.0) & Self::ALL)
    }

    /// Returns the common capabilities supported by both peers.
    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

/// Discovered or paired peer on the WMOS Distributed SoftBus.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoftBusPeer {
    pub device_id: String,
    pub name: String,
    pub form_factor: DeviceFormFactor,
    pub ip: [u8; 4],
    pub port: u16,
    pub pub_key: [u8; 32],
    pub caps: u32,
    pub trusted: bool,
}

#[allow(dead_code)]
impl SoftBusPeer {
    /// Returns `true` if the peer advertises all bits in `cap`.
    pub const fn has_cap(&self, cap: u32) -> bool {
        (self.caps & cap) == cap
    }

    /// Returns this peer's capabilities wrapped in [`SoftBusCaps`].
    pub const fn caps_flags(&self) -> SoftBusCaps {
        SoftBusCaps::new(self.caps)
    }

    /// Computes a 32-byte SHA-256 identity fingerprint bound to the peer's X25519 public key.
    pub fn identity_fingerprint(&self) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(b"WMSB-PEER-FP-v1");
        h.update(&self.pub_key);
        h.finalize()
    }
}

/// Encodes a [`SoftBusPeer`] into a binary discovery capability beacon.
#[allow(dead_code)]
pub fn encode_discovery_beacon(peer: &SoftBusPeer) -> Vec<u8> {
    let id_bytes = peer.device_id.as_bytes();
    let name_bytes = peer.name.as_bytes();
    let id_len = id_bytes.len().min(u16::MAX as usize);
    let name_len = name_bytes.len().min(u16::MAX as usize);

    let mut out = Vec::with_capacity(4 + 1 + 1 + 4 + 2 + 4 + 32 + 2 + id_len + 2 + name_len);
    out.extend_from_slice(&SOFTBUS_MAGIC);
    out.push(MSG_DISCOVERY_BEACON);
    out.push(peer.form_factor.to_u8());
    out.extend_from_slice(&peer.ip);
    out.extend_from_slice(&peer.port.to_be_bytes());
    out.extend_from_slice(&SoftBusCaps::new(peer.caps).bits().to_be_bytes());
    out.extend_from_slice(&peer.pub_key);
    out.extend_from_slice(&(id_len as u16).to_be_bytes());
    out.extend_from_slice(&id_bytes[..id_len]);
    out.extend_from_slice(&(name_len as u16).to_be_bytes());
    out.extend_from_slice(&name_bytes[..name_len]);
    out
}

/// Decodes a binary discovery beacon into an untrusted [`SoftBusPeer`].
#[allow(dead_code)]
pub fn decode_discovery_beacon(bytes: &[u8]) -> Result<SoftBusPeer, &'static str> {
    const MIN_LEN: usize = 4 + 1 + 1 + 4 + 2 + 4 + 32 + 2 + 2;
    if bytes.len() < MIN_LEN {
        return Err("SoftBus discovery beacon truncated");
    }
    if bytes[0..4] != SOFTBUS_MAGIC || bytes[4] != MSG_DISCOVERY_BEACON {
        return Err("SoftBus discovery beacon invalid header");
    }
    let form_factor = DeviceFormFactor::from_u8(bytes[5])
        .ok_or("SoftBus discovery beacon unknown form factor")?;
    let ip = [bytes[6], bytes[7], bytes[8], bytes[9]];
    let port = u16::from_be_bytes([bytes[10], bytes[11]]);
    let caps = SoftBusCaps::new(u32::from_be_bytes([
        bytes[12], bytes[13], bytes[14], bytes[15],
    ]))
    .bits();
    let mut pub_key = [0u8; 32];
    pub_key.copy_from_slice(&bytes[16..48]);
    if is_all_zero_32(&pub_key) {
        return Err("SoftBus discovery beacon zero public key");
    }

    let mut cur = 48usize;
    let device_id = read_u16_utf8(bytes, &mut cur, "SoftBus beacon device_id")?;
    let name = read_u16_utf8(bytes, &mut cur, "SoftBus beacon name")?;
    if cur != bytes.len() {
        return Err("SoftBus discovery beacon has trailing bytes");
    }
    if device_id.is_empty() {
        return Err("SoftBus discovery beacon empty device_id");
    }

    Ok(SoftBusPeer {
        device_id,
        name,
        form_factor,
        ip,
        port,
        pub_key,
        caps,
        trusted: false,
    })
}

/// Decrypted and authenticated SoftBus message envelope.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoftBusEnvelope {
    pub seq: u64,
    pub msg_type: u8,
    pub payload: Vec<u8>,
}

/// Authenticated encrypted SoftBus session established via X25519 + SHA-256 + ChaCha20-Poly1305.
///
/// Uses directional TX/RX keys and salts bound to both peers' X25519 public keys, plus a strict
/// monotonic anti-replay receive sequence counter.
#[allow(dead_code)]
#[derive(Clone)]
pub struct SoftBusSession {
    tx_key: [u8; 32],
    rx_key: [u8; 32],
    tx_salt: [u8; 4],
    rx_salt: [u8; 4],
    session_id: [u8; 8],
    pairing_pin: u32,
    tx_seq: u64,
    rx_highest_seq: u64,
    peer_pub_key: [u8; 32],
    is_initiator: bool,
}

#[allow(dead_code)]
impl SoftBusSession {
    /// Derives a symmetric 6-digit Short Authentication String (SAS) pairing PIN from two
    /// X25519 public keys and their ECDH shared secret. Both peers always derive the same PIN.
    pub fn derive_pairing_pin(
        pub_a: &[u8; 32],
        pub_b: &[u8; 32],
        shared_secret: &[u8; 32],
    ) -> u32 {
        let (lo, hi) = if pub_a <= pub_b {
            (pub_a, pub_b)
        } else {
            (pub_b, pub_a)
        };
        let mut h = Sha256::new();
        h.update(b"WMSB-SAS-PIN-v1");
        h.update(shared_secret);
        h.update(lo);
        h.update(hi);
        let digest = h.finalize();
        let raw = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
        raw % 1_000_000
    }

    /// Establishes a directional authenticated session from a local X25519 private key and a
    /// remote peer's X25519 public key.
    pub fn establish(
        local_priv_key: &[u8; 32],
        remote_pub_key: &[u8; 32],
        is_initiator: bool,
    ) -> Result<Self, &'static str> {
        if is_all_zero_32(local_priv_key) || is_all_zero_32(remote_pub_key) {
            return Err("SoftBus X25519 key must be non-zero");
        }
        let local_pub = x25519::x25519_base(local_priv_key);
        let shared = x25519::x25519(local_priv_key, remote_pub_key);
        if is_all_zero_32(&shared) {
            return Err("SoftBus X25519 low-order peer public key rejected");
        }

        let (init_pub, resp_pub) = if is_initiator {
            (&local_pub, remote_pub_key)
        } else {
            (remote_pub_key, &local_pub)
        };

        let i2r_key = kdf_sha256(b"WMSB-v1-key-i2r", &shared, init_pub, resp_pub);
        let r2i_key = kdf_sha256(b"WMSB-v1-key-r2i", &shared, init_pub, resp_pub);
        let i2r_iv = kdf_sha256(b"WMSB-v1-iv-i2r", &shared, init_pub, resp_pub);
        let r2i_iv = kdf_sha256(b"WMSB-v1-iv-r2i", &shared, init_pub, resp_pub);
        let sid_full = kdf_sha256(b"WMSB-v1-session-id", &shared, init_pub, resp_pub);

        let mut i2r_salt = [0u8; 4];
        let mut r2i_salt = [0u8; 4];
        let mut session_id = [0u8; 8];
        i2r_salt.copy_from_slice(&i2r_iv[0..4]);
        r2i_salt.copy_from_slice(&r2i_iv[0..4]);
        session_id.copy_from_slice(&sid_full[0..8]);

        let (tx_key, rx_key, tx_salt, rx_salt) = if is_initiator {
            (i2r_key, r2i_key, i2r_salt, r2i_salt)
        } else {
            (r2i_key, i2r_key, r2i_salt, i2r_salt)
        };

        let pairing_pin = Self::derive_pairing_pin(&local_pub, remote_pub_key, &shared);

        Ok(Self {
            tx_key,
            rx_key,
            tx_salt,
            rx_salt,
            session_id,
            pairing_pin,
            tx_seq: 1,
            rx_highest_seq: 0,
            peer_pub_key: *remote_pub_key,
            is_initiator,
        })
    }

    /// Establishes an encrypted session only if `peer.trusted` is `true`.
    pub fn establish_with_peer(
        local_priv_key: &[u8; 32],
        peer: &SoftBusPeer,
        is_initiator: bool,
    ) -> Result<Self, &'static str> {
        if !peer.trusted {
            return Err("SoftBus peer is not trusted");
        }
        Self::establish(local_priv_key, &peer.pub_key, is_initiator)
    }

    /// Returns the 6-digit SAS pairing PIN bound to this session's ECDH handshake.
    pub const fn pairing_pin(&self) -> u32 {
        self.pairing_pin
    }

    /// Returns the 8-byte session identifier shared identically by both endpoints.
    pub const fn session_id(&self) -> [u8; 8] {
        self.session_id
    }

    /// Returns the next transmit sequence number that will be assigned.
    pub const fn next_tx_seq(&self) -> u64 {
        self.tx_seq
    }

    /// Returns the highest authenticated receive sequence number accepted so far.
    pub const fn rx_highest_seq(&self) -> u64 {
        self.rx_highest_seq
    }

    /// Returns the remote peer's 32-byte X25519 public key.
    pub const fn peer_pub_key(&self) -> &[u8; 32] {
        &self.peer_pub_key
    }

    /// Returns `true` when this endpoint initiated the SoftBus session.
    pub const fn is_initiator(&self) -> bool {
        self.is_initiator
    }

    /// Seals `plaintext` into a `WMSB` ChaCha20-Poly1305 AEAD envelope and increments `tx_seq`.
    ///
    /// Wire format:
    /// `MAGIC ("WMSB", 4B) || seq (u64 BE, 8B) || msg_type (u8, 1B) || ciphertext || poly1305_tag (16B)`.
    pub fn seal_envelope(&mut self, msg_type: u8, plaintext: &[u8]) -> Result<Vec<u8>, &'static str> {
        if self.tx_seq == u64::MAX {
            return Err("SoftBus transmit sequence counter exhausted; rekey required");
        }
        let seq = self.tx_seq;
        self.tx_seq = seq + 1;

        let mut header = [0u8; ENVELOPE_HEADER_LEN];
        header[0..4].copy_from_slice(&SOFTBUS_MAGIC);
        header[4..12].copy_from_slice(&seq.to_be_bytes());
        header[12] = msg_type;

        let nonce = make_aead_nonce(&self.tx_salt, seq);
        let ct_and_tag = chacha20::seal(&self.tx_key, &nonce, &header, plaintext);

        let mut out = Vec::with_capacity(ENVELOPE_HEADER_LEN + ct_and_tag.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(&ct_and_tag);
        Ok(out)
    }

    /// Authenticates, decrypts, and replay-checks a `WMSB` ChaCha20-Poly1305 envelope.
    ///
    /// Strictly enforces monotonic `seq > rx_highest_seq`, and only advances `rx_highest_seq`
    /// after Poly1305 authentication succeeds so forged frames cannot poison the counter.
    pub fn open_envelope(&mut self, packet: &[u8]) -> Result<SoftBusEnvelope, &'static str> {
        if packet.len() < ENVELOPE_HEADER_LEN + ENVELOPE_TAG_LEN {
            return Err("SoftBus envelope truncated");
        }
        if packet[0..4] != SOFTBUS_MAGIC {
            return Err("SoftBus envelope invalid magic");
        }
        let seq = u64::from_be_bytes([
            packet[4], packet[5], packet[6], packet[7], packet[8], packet[9], packet[10],
            packet[11],
        ]);
        if seq == 0 || seq <= self.rx_highest_seq {
            return Err("SoftBus replayed or out-of-order sequence number");
        }

        let header = &packet[0..ENVELOPE_HEADER_LEN];
        let msg_type = packet[12];
        let nonce = make_aead_nonce(&self.rx_salt, seq);
        let payload = chacha20::open(&self.rx_key, &nonce, header, &packet[ENVELOPE_HEADER_LEN..])?;

        self.rx_highest_seq = seq;
        Ok(SoftBusEnvelope {
            seq,
            msg_type,
            payload,
        })
    }

    /// Encrypts a Universal Control [`RemoteInputEvent`] inside a SoftBus envelope.
    pub fn seal_input_event(&mut self, ev: RemoteInputEvent) -> Result<Vec<u8>, &'static str> {
        let encoded = encode_input_event(ev);
        self.seal_envelope(MSG_UNIVERSAL_INPUT, &encoded)
    }

    /// Decrypts and decodes a Universal Control [`RemoteInputEvent`] envelope.
    pub fn open_input_event(&mut self, packet: &[u8]) -> Result<RemoteInputEvent, &'static str> {
        let env = self.open_envelope(packet)?;
        if env.msg_type != MSG_UNIVERSAL_INPUT {
            return Err("SoftBus unexpected message type for input event");
        }
        decode_input_event(&env.payload)
    }

    /// Encrypts a Continuity [`HandoffBundle`] inside a SoftBus envelope.
    pub fn seal_handoff(&mut self, bundle: &HandoffBundle) -> Result<Vec<u8>, &'static str> {
        let encoded = encode_handoff_bundle(bundle);
        self.seal_envelope(MSG_HANDOFF_BUNDLE, &encoded)
    }

    /// Decrypts and decodes a Continuity [`HandoffBundle`] envelope.
    pub fn open_handoff(&mut self, packet: &[u8]) -> Result<HandoffBundle, &'static str> {
        let env = self.open_envelope(packet)?;
        if env.msg_type != MSG_HANDOFF_BUNDLE {
            return Err("SoftBus unexpected message type for handoff bundle");
        }
        decode_handoff_bundle(&env.payload)
    }

    /// Encodes and encrypts an AirPlay 2 screen-mirroring framebuffer delta.
    pub fn seal_mirror_delta(
        &mut self,
        prev_fb: &[u32],
        curr_fb: &[u32],
        w: usize,
        h: usize,
    ) -> Result<Vec<u8>, &'static str> {
        let delta = encode_mirror_delta(prev_fb, curr_fb, w, h);
        self.seal_envelope(MSG_AIRPLAY_MIRROR, &delta)
    }

    /// Decrypts and applies an AirPlay 2 screen-mirroring delta packet onto `dst_fb`.
    pub fn open_mirror_delta(
        &mut self,
        dst_fb: &mut [u32],
        w: usize,
        h: usize,
        packet: &[u8],
    ) -> Result<MirrorFrameStats, &'static str> {
        let env = self.open_envelope(packet)?;
        if env.msg_type != MSG_AIRPLAY_MIRROR {
            return Err("SoftBus unexpected message type for mirror frame");
        }
        apply_mirror_delta(dst_fb, w, h, &env.payload)
    }
}

/// Local SoftBus peer directory managing discovery beacons and trust-paired sessions.
#[allow(dead_code)]
#[derive(Clone)]
pub struct SoftBusDirectory {
    local_peer: SoftBusPeer,
    local_priv_key: [u8; 32],
    peers: Vec<SoftBusPeer>,
}

#[allow(dead_code)]
impl SoftBusDirectory {
    /// Creates a new SoftBus node identity from `local_priv_key` and metadata.
    pub fn new(
        device_id: String,
        name: String,
        form_factor: DeviceFormFactor,
        ip: [u8; 4],
        port: u16,
        local_priv_key: [u8; 32],
        caps: u32,
    ) -> Result<Self, &'static str> {
        if is_all_zero_32(&local_priv_key) {
            return Err("SoftBus local private key must be non-zero");
        }
        let pub_key = x25519::x25519_base(&local_priv_key);
        let local_peer = SoftBusPeer {
            device_id,
            name,
            form_factor,
            ip,
            port,
            pub_key,
            caps: SoftBusCaps::new(caps).bits(),
            trusted: true,
        };
        Ok(Self {
            local_peer,
            local_priv_key,
            peers: Vec::new(),
        })
    }

    /// Returns the local device descriptor.
    pub fn local_peer(&self) -> &SoftBusPeer {
        &self.local_peer
    }

    /// Encodes a discovery beacon advertising this local device.
    pub fn advertise_beacon(&self) -> Vec<u8> {
        encode_discovery_beacon(&self.local_peer)
    }

    /// Returns the slice of discovered peers.
    pub fn peers(&self) -> &[SoftBusPeer] {
        &self.peers
    }

    /// Inserts or updates a discovered peer. If an existing peer's public key changes,
    /// its trust bit is cleared until re-paired.
    pub fn ingest_peer(&mut self, mut peer: SoftBusPeer) -> Result<usize, &'static str> {
        if is_all_zero_32(&peer.pub_key) {
            return Err("SoftBus peer public key must be non-zero");
        }
        if peer.device_id == self.local_peer.device_id {
            return Err("SoftBus cannot register self as remote peer");
        }
        if let Some((idx, existing)) = self
            .peers
            .iter_mut()
            .enumerate()
            .find(|(_, p)| p.device_id == peer.device_id)
        {
            let keep_trust = existing.trusted && existing.pub_key == peer.pub_key;
            peer.trusted = keep_trust;
            *existing = peer;
            return Ok(idx);
        }
        peer.trusted = false;
        let idx = self.peers.len();
        self.peers.push(peer);
        Ok(idx)
    }

    /// Decodes a discovery beacon and registers/updates the peer in the directory.
    pub fn ingest_beacon(&mut self, beacon: &[u8]) -> Result<usize, &'static str> {
        let peer = decode_discovery_beacon(beacon)?;
        self.ingest_peer(peer)
    }

    /// Computes the expected 6-digit SAS pairing PIN for peer `peer_idx`.
    pub fn peer_pairing_pin(&self, peer_idx: usize) -> Result<u32, &'static str> {
        let peer = self.peers.get(peer_idx).ok_or("SoftBus unknown peer index")?;
        let shared = x25519::x25519(&self.local_priv_key, &peer.pub_key);
        if is_all_zero_32(&shared) {
            return Err("SoftBus X25519 low-order peer public key rejected");
        }
        Ok(SoftBusSession::derive_pairing_pin(
            &self.local_peer.pub_key,
            &peer.pub_key,
            &shared,
        ))
    }

    /// Verifies `confirmed_pin` (if provided), marks the peer trusted, and returns an encrypted
    /// [`SoftBusSession`].
    pub fn pair_and_establish(
        &mut self,
        peer_idx: usize,
        confirmed_pin: Option<u32>,
        is_initiator: bool,
    ) -> Result<SoftBusSession, &'static str> {
        let peer = self
            .peers
            .get_mut(peer_idx)
            .ok_or("SoftBus unknown peer index")?;
        let session = SoftBusSession::establish(&self.local_priv_key, &peer.pub_key, is_initiator)?;
        if let Some(pin) = confirmed_pin {
            if pin != session.pairing_pin() {
                return Err("SoftBus pairing PIN mismatch");
            }
        }
        peer.trusted = true;
        Ok(session)
    }
}

// ============================================================================
// 2. Apple Universal Control / HarmonyOS Keyboard+Mouse Edge-Crossing
// ============================================================================

/// Universal Control remote input event transmitted across paired SoftBus peers.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteInputEvent {
    MouseMove { dx: i16, dy: i16 },
    MouseButton { btn: u8, down: bool },
    KeyPress { scancode: u8, ch: u8, down: bool },
    Scroll { dy: i16 },
}

/// Encodes a [`RemoteInputEvent`] into its compact binary representation.
#[allow(dead_code)]
pub fn encode_input_event(ev: RemoteInputEvent) -> Vec<u8> {
    match ev {
        RemoteInputEvent::MouseMove { dx, dy } => {
            let mut out = Vec::with_capacity(5);
            out.push(INPUT_TAG_MOUSE_MOVE);
            out.extend_from_slice(&dx.to_be_bytes());
            out.extend_from_slice(&dy.to_be_bytes());
            out
        }
        RemoteInputEvent::MouseButton { btn, down } => {
            vec![INPUT_TAG_MOUSE_BUTTON, btn, if down { 1 } else { 0 }]
        }
        RemoteInputEvent::KeyPress { scancode, ch, down } => {
            vec![INPUT_TAG_KEY_PRESS, scancode, ch, if down { 1 } else { 0 }]
        }
        RemoteInputEvent::Scroll { dy } => {
            let mut out = Vec::with_capacity(3);
            out.push(INPUT_TAG_SCROLL);
            out.extend_from_slice(&dy.to_be_bytes());
            out
        }
    }
}

/// Decodes a binary [`RemoteInputEvent`] payload with strict length and boolean checks.
#[allow(dead_code)]
pub fn decode_input_event(bytes: &[u8]) -> Result<RemoteInputEvent, &'static str> {
    let (&tag, rest) = bytes
        .split_first()
        .ok_or("SoftBus remote input event empty")?;
    match tag {
        INPUT_TAG_MOUSE_MOVE => {
            if rest.len() != 4 {
                return Err("SoftBus MouseMove event length invalid");
            }
            let dx = i16::from_be_bytes([rest[0], rest[1]]);
            let dy = i16::from_be_bytes([rest[2], rest[3]]);
            Ok(RemoteInputEvent::MouseMove { dx, dy })
        }
        INPUT_TAG_MOUSE_BUTTON => {
            if rest.len() != 2 {
                return Err("SoftBus MouseButton event length invalid");
            }
            let down = decode_bool_byte(rest[1])?;
            Ok(RemoteInputEvent::MouseButton { btn: rest[0], down })
        }
        INPUT_TAG_KEY_PRESS => {
            if rest.len() != 3 {
                return Err("SoftBus KeyPress event length invalid");
            }
            let down = decode_bool_byte(rest[2])?;
            Ok(RemoteInputEvent::KeyPress {
                scancode: rest[0],
                ch: rest[1],
                down,
            })
        }
        INPUT_TAG_SCROLL => {
            if rest.len() != 2 {
                return Err("SoftBus Scroll event length invalid");
            }
            let dy = i16::from_be_bytes([rest[0], rest[1]]);
            Ok(RemoteInputEvent::Scroll { dy })
        }
        _ => Err("SoftBus unknown remote input event tag"),
    }
}

/// Screen boundary edge used to link adjacent Universal Control displays.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ScreenEdge {
    Left = 0,
    Right = 1,
    Top = 2,
    Bottom = 3,
}

#[allow(dead_code)]
impl ScreenEdge {
    /// Returns the index (`0..4`) for fixed-size edge lookup tables.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Returns the opposite edge on the neighboring display.
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }
}

/// Active focus state of the Universal Control edge-crossing state machine.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeCrossingState {
    Local,
    Remote { peer_idx: usize, edge: ScreenEdge },
}

/// Adjacency link binding a local display edge to a paired peer's screen dimensions.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdgePeerLink {
    pub peer_idx: usize,
    pub remote_w: u16,
    pub remote_h: u16,
}

/// Routing result produced by [`EdgeCrossingController::on_input`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputRouteAction {
    /// Consume the event locally on the host display.
    LocalOnly,
    /// Forward the event over the SoftBus session for `peer_idx`.
    ForwardToPeer {
        peer_idx: usize,
        event: RemoteInputEvent,
    },
    /// Pointer crossed from the local display into `peer_idx`'s display.
    EnteredRemote {
        peer_idx: usize,
        edge: ScreenEdge,
        remote_x: u16,
        remote_y: u16,
    },
    /// Pointer crossed back from `from_peer_idx`'s display onto the local display.
    ReturnedLocal {
        from_peer_idx: usize,
        local_x: u16,
        local_y: u16,
    },
}

/// Pure-integer Apple Universal Control / HarmonyOS edge-crossing state machine.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct EdgeCrossingController {
    local_w: u16,
    local_h: u16,
    local_x: i32,
    local_y: i32,
    remote_x: i32,
    remote_y: i32,
    push_threshold: i32,
    push_edge: Option<ScreenEdge>,
    push_accum: i32,
    links: [Option<EdgePeerLink>; 4],
    state: EdgeCrossingState,
}

#[allow(dead_code)]
impl EdgeCrossingController {
    /// Creates a new edge-crossing controller centered on a `local_w x local_h` display.
    pub fn new(local_w: u16, local_h: u16, push_threshold: u16) -> Self {
        let w = local_w.max(1);
        let h = local_h.max(1);
        Self {
            local_w: w,
            local_h: h,
            local_x: (w as i32) / 2,
            local_y: (h as i32) / 2,
            remote_x: 0,
            remote_y: 0,
            push_threshold: push_threshold as i32,
            push_edge: None,
            push_accum: 0,
            links: [None; 4],
            state: EdgeCrossingState::Local,
        }
    }

    /// Links `edge` of the local screen to a remote peer display (`remote_w x remote_h`).
    pub fn link_edge(&mut self, edge: ScreenEdge, peer_idx: usize, remote_w: u16, remote_h: u16) {
        self.links[edge.index()] = Some(EdgePeerLink {
            peer_idx,
            remote_w: remote_w.max(1),
            remote_h: remote_h.max(1),
        });
    }

    /// Removes any remote peer bound to `edge` and returns focus locally if currently there.
    pub fn unlink_edge(&mut self, edge: ScreenEdge) {
        self.links[edge.index()] = None;
        if let EdgeCrossingState::Remote { edge: active, .. } = self.state {
            if active == edge {
                self.force_return_local();
            }
        }
    }

    /// Returns the current [`EdgeCrossingState`].
    pub const fn state(&self) -> EdgeCrossingState {
        self.state
    }

    /// Sets the local pointer coordinates (clamped to display bounds).
    pub fn set_local_cursor(&mut self, x: u16, y: u16) {
        self.local_x = (x as i32).clamp(0, (self.local_w as i32) - 1);
        self.local_y = (y as i32).clamp(0, (self.local_h as i32) - 1);
    }

    /// Returns the current local cursor position `(x, y)`.
    pub const fn local_cursor(&self) -> (u16, u16) {
        (self.local_x as u16, self.local_y as u16)
    }

    /// Returns the tracked remote cursor position `(x, y)`.
    pub const fn remote_cursor(&self) -> (u16, u16) {
        (self.remote_x as u16, self.remote_y as u16)
    }

    /// Immediately returns input focus to the local display (for disconnect or escape hotkey).
    pub fn force_return_local(&mut self) {
        self.state = EdgeCrossingState::Local;
        self.push_edge = None;
        self.push_accum = 0;
    }

    /// Processes a local hardware input event and determines whether to consume locally,
    /// transition across a display edge, or forward to the active remote peer.
    pub fn on_input(&mut self, event: RemoteInputEvent) -> InputRouteAction {
        match self.state {
            EdgeCrossingState::Local => self.handle_local_input(event),
            EdgeCrossingState::Remote { peer_idx, edge } => {
                self.handle_remote_input(peer_idx, edge, event)
            }
        }
    }

    fn handle_local_input(&mut self, event: RemoteInputEvent) -> InputRouteAction {
        let RemoteInputEvent::MouseMove { dx, dy } = event else {
            return InputRouteAction::LocalOnly;
        };

        let max_x = (self.local_w as i32) - 1;
        let max_y = (self.local_h as i32) - 1;
        let next_x = self.local_x.saturating_add(dx as i32);
        let next_y = self.local_y.saturating_add(dy as i32);

        let overshoot = if next_x < 0 {
            Some((ScreenEdge::Left, -next_x))
        } else if next_x > max_x {
            Some((ScreenEdge::Right, next_x - max_x))
        } else if next_y < 0 {
            Some((ScreenEdge::Top, -next_y))
        } else if next_y > max_y {
            Some((ScreenEdge::Bottom, next_y - max_y))
        } else {
            None
        };

        self.local_x = next_x.clamp(0, max_x);
        self.local_y = next_y.clamp(0, max_y);

        let Some((edge, push)) = overshoot else {
            self.push_edge = None;
            self.push_accum = 0;
            return InputRouteAction::LocalOnly;
        };

        let Some(link) = self.links[edge.index()] else {
            self.push_edge = None;
            self.push_accum = 0;
            return InputRouteAction::LocalOnly;
        };

        if self.push_edge == Some(edge) {
            self.push_accum = self.push_accum.saturating_add(push);
        } else {
            self.push_edge = Some(edge);
            self.push_accum = push;
        }

        if self.push_accum < self.push_threshold {
            return InputRouteAction::LocalOnly;
        }

        let (rx, ry) = match edge {
            ScreenEdge::Right => (
                0,
                scale_coord(self.local_y, self.local_h, link.remote_h),
            ),
            ScreenEdge::Left => (
                (link.remote_w as i32) - 1,
                scale_coord(self.local_y, self.local_h, link.remote_h),
            ),
            ScreenEdge::Bottom => (
                scale_coord(self.local_x, self.local_w, link.remote_w),
                0,
            ),
            ScreenEdge::Top => (
                scale_coord(self.local_x, self.local_w, link.remote_w),
                (link.remote_h as i32) - 1,
            ),
        };

        self.remote_x = rx;
        self.remote_y = ry;
        self.push_edge = None;
        self.push_accum = 0;
        self.state = EdgeCrossingState::Remote {
            peer_idx: link.peer_idx,
            edge,
        };

        InputRouteAction::EnteredRemote {
            peer_idx: link.peer_idx,
            edge,
            remote_x: rx as u16,
            remote_y: ry as u16,
        }
    }

    fn handle_remote_input(
        &mut self,
        peer_idx: usize,
        edge: ScreenEdge,
        event: RemoteInputEvent,
    ) -> InputRouteAction {
        let Some(link) = self.links[edge.index()] else {
            self.force_return_local();
            return InputRouteAction::LocalOnly;
        };

        let RemoteInputEvent::MouseMove { dx, dy } = event else {
            return InputRouteAction::ForwardToPeer { peer_idx, event };
        };

        let max_rx = (link.remote_w as i32) - 1;
        let max_ry = (link.remote_h as i32) - 1;
        let next_rx = self.remote_x.saturating_add(dx as i32);
        let next_ry = self.remote_y.saturating_add(dy as i32);

        let returned = match edge {
            ScreenEdge::Right => next_rx < 0,
            ScreenEdge::Left => next_rx > max_rx,
            ScreenEdge::Bottom => next_ry < 0,
            ScreenEdge::Top => next_ry > max_ry,
        };

        if returned {
            let (lx, ly) = match edge {
                ScreenEdge::Right => (
                    (self.local_w as i32) - 1,
                    scale_coord(self.remote_y, link.remote_h, self.local_h),
                ),
                ScreenEdge::Left => (
                    0,
                    scale_coord(self.remote_y, link.remote_h, self.local_h),
                ),
                ScreenEdge::Bottom => (
                    scale_coord(self.remote_x, link.remote_w, self.local_w),
                    (self.local_h as i32) - 1,
                ),
                ScreenEdge::Top => (
                    scale_coord(self.remote_x, link.remote_w, self.local_w),
                    0,
                ),
            };
            self.local_x = lx;
            self.local_y = ly;
            self.state = EdgeCrossingState::Local;
            self.push_edge = None;
            self.push_accum = 0;
            return InputRouteAction::ReturnedLocal {
                from_peer_idx: peer_idx,
                local_x: lx as u16,
                local_y: ly as u16,
            };
        }

        self.remote_x = next_rx.clamp(0, max_rx);
        self.remote_y = next_ry.clamp(0, max_ry);
        InputRouteAction::ForwardToPeer { peer_idx, event }
    }
}

#[inline]
fn scale_coord(pos: i32, from_span: u16, to_span: u16) -> i32 {
    if from_span <= 1 || to_span <= 1 {
        return 0;
    }
    let clamped = pos.clamp(0, (from_span as i32) - 1) as u64;
    let scaled = (clamped * ((to_span as u64) - 1)) / ((from_span as u64) - 1);
    scaled as i32
}

// ============================================================================
// 3. AirPlay / Miracast Delta-RLE Screen Mirroring Frame Codec
// ============================================================================

/// Telemetry returned when applying a received AirPlay / Miracast delta frame.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MirrorFrameStats {
    pub width: u16,
    pub height: u16,
    pub total_tiles: u16,
    pub dirty_tiles: u16,
    pub pixels_updated: u32,
    pub raw_bytes: usize,
    pub encoded_bytes: usize,
    /// Integer compression savings in basis points (`0..=10000`, where `8000` = 80.00% saved).
    pub compression_bps: u32,
}

#[allow(dead_code)]
impl MirrorFrameStats {
    /// Returns whole-percent compression savings (`0..=100`).
    pub const fn compression_percent(&self) -> u32 {
        self.compression_bps / 100
    }
}

/// Encodes an `XRGB8888` (`u32`) framebuffer delta between `prev_fb` and `curr_fb` using
/// 16×16 dirty-tile detection + Solid/Delta-RLE/Raw tile compression.
///
/// When `prev_fb` is shorter than `w * h` (e.g., empty slice for initial sync), emits a
/// self-contained keyframe with no `SKIP` opcodes so any receiver buffer reconstructs cleanly.
#[allow(dead_code)]
pub fn encode_mirror_delta(prev_fb: &[u32], curr_fb: &[u32], w: usize, h: usize) -> Vec<u8> {
    let Some(total_pixels) = w.checked_mul(h) else {
        return Vec::new();
    };
    if w > u16::MAX as usize || h > u16::MAX as usize || curr_fb.len() < total_pixels {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&MIRROR_MAGIC);
    out.push(MIRROR_VERSION);
    out.push(MIRROR_TILE_SIZE as u8);
    out.extend_from_slice(&(w as u16).to_be_bytes());
    out.extend_from_slice(&(h as u16).to_be_bytes());
    let dirty_count_pos = out.len();
    out.extend_from_slice(&0u16.to_be_bytes());

    if total_pixels == 0 {
        return out;
    }

    let is_keyframe = prev_fb.len() < total_pixels;
    let tiles_x = (w + MIRROR_TILE_SIZE - 1) / MIRROR_TILE_SIZE;
    let tiles_y = (h + MIRROR_TILE_SIZE - 1) / MIRROR_TILE_SIZE;

    let mut dirty_tiles: u16 = 0;
    let mut curr_tile = [0u32; MIRROR_TILE_SIZE * MIRROR_TILE_SIZE];
    let mut prev_tile = [0u32; MIRROR_TILE_SIZE * MIRROR_TILE_SIZE];
    let mut rle_buf = Vec::with_capacity(256);

    for ty in 0..tiles_y {
        let y0 = ty * MIRROR_TILE_SIZE;
        let th = (h - y0).min(MIRROR_TILE_SIZE);
        for tx in 0..tiles_x {
            let x0 = tx * MIRROR_TILE_SIZE;
            let tw = (w - x0).min(MIRROR_TILE_SIZE);
            let tile_pixels = tw * th;

            let mut dirty = is_keyframe;
            let mut all_same = true;
            let first_px = curr_fb[y0 * w + x0];

            let mut idx = 0usize;
            for row in 0..th {
                let row_off = (y0 + row) * w + x0;
                for col in 0..tw {
                    let c = curr_fb[row_off + col];
                    curr_tile[idx] = c;
                    if c != first_px {
                        all_same = false;
                    }
                    if !is_keyframe {
                        let p = prev_fb[row_off + col];
                        prev_tile[idx] = p;
                        if c != p {
                            dirty = true;
                        }
                    }
                    idx += 1;
                }
            }

            if !dirty {
                continue;
            }

            dirty_tiles = dirty_tiles.saturating_add(1);
            out.extend_from_slice(&(tx as u16).to_be_bytes());
            out.extend_from_slice(&(ty as u16).to_be_bytes());

            if all_same {
                out.push(TILE_ENC_SOLID);
                out.extend_from_slice(&first_px.to_le_bytes());
                continue;
            }

            rle_buf.clear();
            encode_tile_delta_rle(
                &prev_tile[..tile_pixels],
                &curr_tile[..tile_pixels],
                is_keyframe,
                &mut rle_buf,
            );

            let raw_tile_bytes = tile_pixels * 4;
            if 2 + rle_buf.len() < raw_tile_bytes && rle_buf.len() <= u16::MAX as usize {
                out.push(TILE_ENC_DELTA_RLE);
                out.extend_from_slice(&(rle_buf.len() as u16).to_be_bytes());
                out.extend_from_slice(&rle_buf);
            } else {
                out.push(TILE_ENC_RAW);
                for &px in &curr_tile[..tile_pixels] {
                    out.extend_from_slice(&px.to_le_bytes());
                }
            }
        }
    }

    out[dirty_count_pos..dirty_count_pos + 2].copy_from_slice(&dirty_tiles.to_be_bytes());
    out
}

fn encode_tile_delta_rle(
    prev: &[u32],
    curr: &[u32],
    is_keyframe: bool,
    out: &mut Vec<u8>,
) {
    let n = curr.len();
    let mut i = 0usize;

    while i < n {
        if !is_keyframe && curr[i] == prev[i] {
            let mut run = 1usize;
            while i + run < n && run < RLE_MAX_RUN && curr[i + run] == prev[i + run] {
                run += 1;
            }
            out.push(RLE_OP_SKIP | ((run - 1) as u8));
            i += run;
            continue;
        }

        let px = curr[i];
        let mut rep = 1usize;
        while i + rep < n && rep < RLE_MAX_RUN && curr[i + rep] == px {
            rep += 1;
        }
        if rep >= 2 {
            out.push(RLE_OP_REPEAT | ((rep - 1) as u8));
            out.extend_from_slice(&px.to_le_bytes());
            i += rep;
            continue;
        }

        let start = i;
        let mut lit = 1usize;
        while start + lit < n && lit < RLE_MAX_RUN {
            let j = start + lit;
            if !is_keyframe && curr[j] == prev[j] {
                break;
            }
            if j + 1 < n && curr[j] == curr[j + 1] {
                break;
            }
            lit += 1;
        }
        out.push(RLE_OP_LITERAL | ((lit - 1) as u8));
        for &v in &curr[start..start + lit] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        i += lit;
    }
}

/// Decodes and applies an AirPlay / Miracast Delta-RLE packet onto `dst_fb`.
#[allow(dead_code)]
pub fn apply_mirror_delta(
    dst_fb: &mut [u32],
    w: usize,
    h: usize,
    pkt: &[u8],
) -> Result<MirrorFrameStats, &'static str> {
    const HEADER_LEN: usize = 12;
    if pkt.len() < HEADER_LEN {
        return Err("Mirror delta packet truncated");
    }
    if pkt[0..4] != MIRROR_MAGIC {
        return Err("Mirror delta invalid magic");
    }
    if pkt[4] != MIRROR_VERSION {
        return Err("Mirror delta unsupported version");
    }
    let tile_size = pkt[5] as usize;
    if tile_size != MIRROR_TILE_SIZE {
        return Err("Mirror delta unsupported tile size");
    }

    let pkt_w = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let pkt_h = u16::from_be_bytes([pkt[8], pkt[9]]) as usize;
    let dirty_tiles = u16::from_be_bytes([pkt[10], pkt[11]]);

    if pkt_w != w || pkt_h != h {
        return Err("Mirror delta dimensions mismatch destination framebuffer");
    }
    let total_pixels = w
        .checked_mul(h)
        .ok_or("Mirror delta framebuffer size overflow")?;
    if dst_fb.len() < total_pixels {
        return Err("Mirror delta destination framebuffer too small");
    }

    let tiles_x = if w == 0 {
        0
    } else {
        (w + tile_size - 1) / tile_size
    };
    let tiles_y = if h == 0 {
        0
    } else {
        (h + tile_size - 1) / tile_size
    };
    let total_tiles = (tiles_x * tiles_y).min(u16::MAX as usize) as u16;

    let mut cur = HEADER_LEN;
    let mut pixels_updated: u32 = 0;

    for _ in 0..dirty_tiles {
        if cur + 5 > pkt.len() {
            return Err("Mirror delta tile header truncated");
        }
        let tx = u16::from_be_bytes([pkt[cur], pkt[cur + 1]]) as usize;
        let ty = u16::from_be_bytes([pkt[cur + 2], pkt[cur + 3]]) as usize;
        let enc = pkt[cur + 4];
        cur += 5;

        if tx >= tiles_x || ty >= tiles_y {
            return Err("Mirror delta tile coordinates out of range");
        }
        let x0 = tx * tile_size;
        let y0 = ty * tile_size;
        let tw = (w - x0).min(tile_size);
        let th = (h - y0).min(tile_size);
        let tile_pixels = tw * th;

        match enc {
            TILE_ENC_SOLID => {
                if cur + 4 > pkt.len() {
                    return Err("Mirror delta solid tile truncated");
                }
                let px = u32::from_le_bytes([pkt[cur], pkt[cur + 1], pkt[cur + 2], pkt[cur + 3]]);
                cur += 4;
                for row in 0..th {
                    let row_off = (y0 + row) * w + x0;
                    for col in 0..tw {
                        dst_fb[row_off + col] = px;
                    }
                }
                pixels_updated = pixels_updated.saturating_add(tile_pixels as u32);
            }
            TILE_ENC_DELTA_RLE => {
                if cur + 2 > pkt.len() {
                    return Err("Mirror delta RLE length truncated");
                }
                let stream_len = u16::from_be_bytes([pkt[cur], pkt[cur + 1]]) as usize;
                cur += 2;
                if cur + stream_len > pkt.len() {
                    return Err("Mirror delta RLE stream truncated");
                }
                let stream = &pkt[cur..cur + stream_len];
                cur += stream_len;

                let written = apply_tile_delta_rle(dst_fb, w, x0, y0, tw, th, stream)?;
                pixels_updated = pixels_updated.saturating_add(written);
            }
            TILE_ENC_RAW => {
                let need = tile_pixels * 4;
                if cur + need > pkt.len() {
                    return Err("Mirror delta raw tile truncated");
                }
                for row in 0..th {
                    let row_off = (y0 + row) * w + x0;
                    for col in 0..tw {
                        let px = u32::from_le_bytes([
                            pkt[cur],
                            pkt[cur + 1],
                            pkt[cur + 2],
                            pkt[cur + 3],
                        ]);
                        cur += 4;
                        dst_fb[row_off + col] = px;
                    }
                }
                pixels_updated = pixels_updated.saturating_add(tile_pixels as u32);
            }
            _ => return Err("Mirror delta unknown tile encoding"),
        }
    }

    if cur != pkt.len() {
        return Err("Mirror delta packet has trailing bytes");
    }

    let raw_bytes = total_pixels * 4;
    let encoded_bytes = pkt.len();
    let compression_bps = if raw_bytes > 0 && encoded_bytes < raw_bytes {
        (((raw_bytes - encoded_bytes) as u64) * 10_000 / (raw_bytes as u64)) as u32
    } else {
        0
    };

    Ok(MirrorFrameStats {
        width: w as u16,
        height: h as u16,
        total_tiles,
        dirty_tiles,
        pixels_updated,
        raw_bytes,
        encoded_bytes,
        compression_bps,
    })
}

fn apply_tile_delta_rle(
    dst_fb: &mut [u32],
    fb_w: usize,
    x0: usize,
    y0: usize,
    tw: usize,
    th: usize,
    stream: &[u8],
) -> Result<u32, &'static str> {
    let tile_pixels = tw * th;
    let mut s = 0usize;
    let mut p = 0usize;
    let mut written: u32 = 0;

    while s < stream.len() {
        let op = stream[s];
        s += 1;
        let kind = op & RLE_OP_MASK;
        let run = ((op & RLE_LEN_MASK) as usize) + 1;
        if p + run > tile_pixels {
            return Err("Mirror delta RLE run exceeds tile bounds");
        }

        match kind {
            RLE_OP_SKIP => {
                p += run;
            }
            RLE_OP_REPEAT => {
                if s + 4 > stream.len() {
                    return Err("Mirror delta RLE repeat pixel truncated");
                }
                let px = u32::from_le_bytes([
                    stream[s],
                    stream[s + 1],
                    stream[s + 2],
                    stream[s + 3],
                ]);
                s += 4;
                for _ in 0..run {
                    let row = p / tw;
                    let col = p % tw;
                    dst_fb[(y0 + row) * fb_w + (x0 + col)] = px;
                    p += 1;
                }
                written = written.saturating_add(run as u32);
            }
            RLE_OP_LITERAL => {
                let need = run * 4;
                if s + need > stream.len() {
                    return Err("Mirror delta RLE literal pixels truncated");
                }
                for _ in 0..run {
                    let px = u32::from_le_bytes([
                        stream[s],
                        stream[s + 1],
                        stream[s + 2],
                        stream[s + 3],
                    ]);
                    s += 4;
                    let row = p / tw;
                    let col = p % tw;
                    dst_fb[(y0 + row) * fb_w + (x0 + col)] = px;
                    p += 1;
                }
                written = written.saturating_add(run as u32);
            }
            _ => return Err("Mirror delta RLE invalid opcode"),
        }
    }

    if p != tile_pixels {
        return Err("Mirror delta RLE tile pixel count mismatch");
    }
    Ok(written)
}

// ============================================================================
// 4. Distributed App Continuity Handoff Payload
// ============================================================================

/// Cross-device App Continuity Handoff state serialized inside encrypted SoftBus envelopes.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffBundle {
    pub app_id: String,
    pub route_url: String,
    pub scroll_y: u32,
    pub cursor_pos: u32,
    pub clipboard_utf8: String,
}

#[allow(dead_code)]
impl HandoffBundle {
    /// Serializes this handoff bundle into binary wire format (`WMHO`).
    pub fn encode(&self) -> Vec<u8> {
        encode_handoff_bundle(self)
    }

    /// Parses a binary `WMHO` payload into a [`HandoffBundle`].
    pub fn decode(bytes: &[u8]) -> Result<Self, &'static str> {
        decode_handoff_bundle(bytes)
    }
}

/// Encodes a [`HandoffBundle`] into compact binary wire format (`WMHO`).
#[allow(dead_code)]
pub fn encode_handoff_bundle(bundle: &HandoffBundle) -> Vec<u8> {
    let app_b = bundle.app_id.as_bytes();
    let url_b = bundle.route_url.as_bytes();
    let clip_b = bundle.clipboard_utf8.as_bytes();

    let app_len = app_b.len().min(MAX_TEXT_FIELD_LEN);
    let url_len = url_b.len().min(MAX_TEXT_FIELD_LEN);
    let clip_len = clip_b.len().min(MAX_TEXT_FIELD_LEN);

    let mut out = Vec::with_capacity(4 + 1 + 4 + 4 + 2 + app_len + 2 + url_len + 4 + clip_len);
    out.extend_from_slice(&HANDOFF_MAGIC);
    out.push(HANDOFF_VERSION);
    out.extend_from_slice(&bundle.scroll_y.to_be_bytes());
    out.extend_from_slice(&bundle.cursor_pos.to_be_bytes());
    out.extend_from_slice(&(app_len as u16).to_be_bytes());
    out.extend_from_slice(&app_b[..app_len]);
    out.extend_from_slice(&(url_len as u16).to_be_bytes());
    out.extend_from_slice(&url_b[..url_len]);
    out.extend_from_slice(&(clip_len as u32).to_be_bytes());
    out.extend_from_slice(&clip_b[..clip_len]);
    out
}

/// Decodes a binary `WMHO` payload into a validated [`HandoffBundle`].
#[allow(dead_code)]
pub fn decode_handoff_bundle(bytes: &[u8]) -> Result<HandoffBundle, &'static str> {
    const MIN_LEN: usize = 4 + 1 + 4 + 4 + 2 + 2 + 4;
    if bytes.len() < MIN_LEN {
        return Err("Handoff bundle truncated");
    }
    if bytes[0..4] != HANDOFF_MAGIC {
        return Err("Handoff bundle invalid magic");
    }
    if bytes[4] != HANDOFF_VERSION {
        return Err("Handoff bundle unsupported version");
    }

    let scroll_y = u32::from_be_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]);
    let cursor_pos = u32::from_be_bytes([bytes[9], bytes[10], bytes[11], bytes[12]]);

    let mut cur = 13usize;
    let app_id = read_u16_utf8(bytes, &mut cur, "Handoff app_id")?;
    let route_url = read_u16_utf8(bytes, &mut cur, "Handoff route_url")?;
    let clipboard_utf8 = read_u32_utf8(bytes, &mut cur, "Handoff clipboard_utf8")?;

    if cur != bytes.len() {
        return Err("Handoff bundle has trailing bytes");
    }
    if app_id.is_empty() {
        return Err("Handoff bundle empty app_id");
    }

    Ok(HandoffBundle {
        app_id,
        route_url,
        scroll_y,
        cursor_pos,
        clipboard_utf8,
    })
}

// ============================================================================
// Internal Helpers
// ============================================================================

#[inline]
fn is_all_zero_32(buf: &[u8; 32]) -> bool {
    let mut acc = 0u8;
    for &b in buf {
        acc |= b;
    }
    acc == 0
}

fn kdf_sha256(
    label: &[u8],
    shared: &[u8; 32],
    init_pub: &[u8; 32],
    resp_pub: &[u8; 32],
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(label);
    h.update(shared);
    h.update(init_pub);
    h.update(resp_pub);
    h.finalize()
}

#[inline]
fn make_aead_nonce(salt: &[u8; 4], seq: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[0..4].copy_from_slice(salt);
    nonce[4..12].copy_from_slice(&seq.to_le_bytes());
    nonce
}

#[inline]
fn decode_bool_byte(b: u8) -> Result<bool, &'static str> {
    match b {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err("SoftBus invalid boolean byte"),
    }
}

fn read_u16_utf8(bytes: &[u8], cur: &mut usize, err_ctx: &'static str) -> Result<String, &'static str> {
    if *cur + 2 > bytes.len() {
        return Err(err_ctx);
    }
    let len = u16::from_be_bytes([bytes[*cur], bytes[*cur + 1]]) as usize;
    *cur += 2;
    if len > MAX_TEXT_FIELD_LEN || *cur + len > bytes.len() {
        return Err(err_ctx);
    }
    let s = core::str::from_utf8(&bytes[*cur..*cur + len]).map_err(|_| err_ctx)?;
    *cur += len;
    Ok(String::from(s))
}

fn read_u32_utf8(bytes: &[u8], cur: &mut usize, err_ctx: &'static str) -> Result<String, &'static str> {
    if *cur + 4 > bytes.len() {
        return Err(err_ctx);
    }
    let len = u32::from_be_bytes([
        bytes[*cur],
        bytes[*cur + 1],
        bytes[*cur + 2],
        bytes[*cur + 3],
    ]) as usize;
    *cur += 4;
    if len > MAX_TEXT_FIELD_LEN || *cur + len > bytes.len() {
        return Err(err_ctx);
    }
    let s = core::str::from_utf8(&bytes[*cur..*cur + len]).map_err(|_| err_ctx)?;
    *cur += len;
    Ok(String::from(s))
}

// ============================================================================
// 5. Integrated Self-Test
// ============================================================================

/// Exercises end-to-end SoftBus discovery, X25519 + ChaCha20-Poly1305 trust pairing,
/// Universal Control edge-crossing and encrypted input events, App Continuity Handoff
/// with tamper/replay rejection, and 64×48 AirPlay 2 Delta-RLE screen mirroring.
#[allow(dead_code)]
pub fn softbus_selftest() -> bool {
    // 1. Construct Mac (Desktop) and iPad (Tablet) SoftBus nodes with deterministic X25519 keys.
    let mac_priv: [u8; 32] = [
        0x31, 0x41, 0x59, 0x26, 0x53, 0x58, 0x97, 0x93, 0x23, 0x84, 0x62, 0x64, 0x33, 0x83, 0x27,
        0x95, 0x02, 0x88, 0x41, 0x97, 0x16, 0x93, 0x99, 0x37, 0x51, 0x05, 0x82, 0x09, 0x74, 0x94,
        0x45, 0x92,
    ];
    let ipad_priv: [u8; 32] = [
        0x27, 0x18, 0x28, 0x18, 0x28, 0x45, 0x90, 0x45, 0x23, 0x53, 0x60, 0x28, 0x74, 0x71, 0x35,
        0x26, 0x62, 0x49, 0x77, 0x57, 0x24, 0x70, 0x93, 0x69, 0x99, 0x59, 0x57, 0x49, 0x66, 0x96,
        0x76, 0x27,
    ];

    let all_caps = SoftBusCaps::ALL;
    let Ok(mut mac_dir) = SoftBusDirectory::new(
        String::from("WMOS-MAC-01"),
        String::from("WMOS Studio Mac"),
        DeviceFormFactor::Desktop,
        [10, 0, 2, 15],
        SOFTBUS_PORT,
        mac_priv,
        all_caps,
    ) else {
        return false;
    };
    let Ok(mut ipad_dir) = SoftBusDirectory::new(
        String::from("WMOS-IPAD-02"),
        String::from("WMOS Pad Pro"),
        DeviceFormFactor::Tablet,
        [10, 0, 2, 22],
        SOFTBUS_PORT,
        ipad_priv,
        CAP_UNIVERSAL_INPUT | CAP_AIRPLAY_MIRROR | CAP_DIST_CLIPBOARD | CAP_APP_CONTINUITY,
    ) else {
        return false;
    };

    // Exchange capability discovery beacons; newly discovered peers must begin untrusted.
    let ipad_beacon = ipad_dir.advertise_beacon();
    let mac_beacon = mac_dir.advertise_beacon();
    let Ok(ipad_idx_on_mac) = mac_dir.ingest_beacon(&ipad_beacon) else {
        return false;
    };
    let Ok(mac_idx_on_ipad) = ipad_dir.ingest_beacon(&mac_beacon) else {
        return false;
    };
    if mac_dir.peers()[ipad_idx_on_mac].trusted
        || ipad_dir.peers()[mac_idx_on_ipad].trusted
        || mac_dir.peers()[ipad_idx_on_mac].form_factor != DeviceFormFactor::Tablet
        || ipad_dir.peers()[mac_idx_on_ipad].form_factor != DeviceFormFactor::Desktop
        || !mac_dir.peers()[ipad_idx_on_mac].has_cap(CAP_AIRPLAY_MIRROR)
    {
        return false;
    }

    // Untrusted peer must be refused by establish_with_peer.
    if SoftBusSession::establish_with_peer(&mac_priv, &mac_dir.peers()[ipad_idx_on_mac], true)
        .is_ok()
    {
        return false;
    }

    // Verify symmetric 6-digit SAS pairing PIN and reject wrong PIN before trusting.
    let Ok(mac_pin) = mac_dir.peer_pairing_pin(ipad_idx_on_mac) else {
        return false;
    };
    let Ok(ipad_pin) = ipad_dir.peer_pairing_pin(mac_idx_on_ipad) else {
        return false;
    };
    if mac_pin != ipad_pin {
        return false;
    }
    let bad_pin = (mac_pin + 1) % 1_000_000;
    if mac_dir
        .pair_and_establish(ipad_idx_on_mac, Some(bad_pin), true)
        .is_ok()
    {
        return false;
    }

    let Ok(mut mac_sess) = mac_dir.pair_and_establish(ipad_idx_on_mac, Some(mac_pin), true) else {
        return false;
    };
    let Ok(mut ipad_sess) = ipad_dir.pair_and_establish(mac_idx_on_ipad, Some(ipad_pin), false)
    else {
        return false;
    };
    if !mac_dir.peers()[ipad_idx_on_mac].trusted
        || !ipad_dir.peers()[mac_idx_on_ipad].trusted
        || mac_sess.session_id() != ipad_sess.session_id()
    {
        return false;
    }

    // 2. Universal Control edge-crossing state machine & encrypted input events (Mac -> iPad).
    let mut ctrl = EdgeCrossingController::new(1920, 1080, 8);
    ctrl.link_edge(ScreenEdge::Right, ipad_idx_on_mac, 1024, 768);
    ctrl.set_local_cursor(1919, 540);

    // Small push under threshold stays local.
    if ctrl.on_input(RemoteInputEvent::MouseMove { dx: 4, dy: 0 }) != InputRouteAction::LocalOnly {
        return false;
    }
    if ctrl.state() != EdgeCrossingState::Local {
        return false;
    }
    // Second push crosses the right edge onto iPad.
    let enter = ctrl.on_input(RemoteInputEvent::MouseMove { dx: 6, dy: 0 });
    if !matches!(
        enter,
        InputRouteAction::EnteredRemote {
            peer_idx,
            edge: ScreenEdge::Right,
            remote_x: 0,
            ..
        } if peer_idx == ipad_idx_on_mac
    ) {
        return false;
    }
    if ctrl.state()
        != (EdgeCrossingState::Remote {
            peer_idx: ipad_idx_on_mac,
            edge: ScreenEdge::Right,
        })
    {
        return false;
    }

    let events = [
        RemoteInputEvent::MouseMove { dx: 24, dy: -12 },
        RemoteInputEvent::MouseButton { btn: 1, down: true },
        RemoteInputEvent::KeyPress {
            scancode: 0x1E,
            ch: b'a',
            down: true,
        },
        RemoteInputEvent::Scroll { dy: -4 },
    ];
    for &ev in &events {
        if ctrl.on_input(ev)
            != (InputRouteAction::ForwardToPeer {
                peer_idx: ipad_idx_on_mac,
                event: ev,
            })
        {
            return false;
        }
        let Ok(pkt) = mac_sess.seal_input_event(ev) else {
            return false;
        };
        if pkt[0..4] != SOFTBUS_MAGIC || pkt[12] != MSG_UNIVERSAL_INPUT {
            return false;
        }
        let Ok(decoded) = ipad_sess.open_input_event(&pkt) else {
            return false;
        };
        if decoded != ev {
            return false;
        }
    }

    // Moving left past x=0 on the remote iPad returns cursor seamlessly to Mac.
    if !matches!(
        ctrl.on_input(RemoteInputEvent::MouseMove { dx: -40, dy: 0 }),
        InputRouteAction::ReturnedLocal {
            from_peer_idx,
            local_x: 1919,
            ..
        } if from_peer_idx == ipad_idx_on_mac
    ) || ctrl.state() != EdgeCrossingState::Local
    {
        return false;
    }

    // 3. Continuity Handoff bundle (iPad -> Mac) + tampered ciphertext & replay rejection.
    let bundle = HandoffBundle {
        app_id: String::from("com.wmos.browser"),
        route_url: String::from("https://wmos.dev/continuity/doc/42"),
        scroll_y: 1280,
        cursor_pos: 64,
        clipboard_utf8: String::from("WMOS SoftBus Continuity 跨端协同"),
    };
    let Ok(handoff_pkt) = ipad_sess.seal_handoff(&bundle) else {
        return false;
    };

    // Tampered ciphertext byte must fail Poly1305 and must NOT advance anti-replay state.
    let mut tampered_ct = handoff_pkt.clone();
    tampered_ct[ENVELOPE_HEADER_LEN] ^= 0x01;
    if mac_sess.open_handoff(&tampered_ct).is_ok() {
        return false;
    }
    // Tampered AAD header (msg_type) must also fail Poly1305.
    let mut tampered_hdr = handoff_pkt.clone();
    tampered_hdr[12] ^= 0x01;
    if mac_sess.open_handoff(&tampered_hdr).is_ok() {
        return false;
    }
    // Legitimate packet still succeeds after rejected tamper attempts.
    let Ok(recv_bundle) = mac_sess.open_handoff(&handoff_pkt) else {
        return false;
    };
    if recv_bundle != bundle {
        return false;
    }
    // Replaying the exact same sequence number must be rejected.
    if mac_sess.open_handoff(&handoff_pkt).is_ok() {
        return false;
    }

    // 4. AirPlay 2 64x48 Delta-RLE screen mirroring: exact pixel reconstruction & >70% compression.
    let w = 64usize;
    let h = 48usize;
    let mut prev_fb = vec![0x001E_293Bu32; w * h];
    // Top menu bar
    for y in 0..4 {
        for x in 0..w {
            prev_fb[y * w + x] = 0x000F_172A;
        }
    }
    // Desktop application window with title bar
    for y in 8..38 {
        for x in 6..46 {
            prev_fb[y * w + x] = if y < 12 { 0x0025_63EB } else { 0x00F8_FAFC };
        }
    }
    // Bottom dock
    for y in 42..48 {
        for x in 12..52 {
            prev_fb[y * w + x] = 0x0033_4155;
        }
    }

    // Verify full keyframe (empty prev_fb) into a dirty receiver buffer.
    let keyframe_pkt = encode_mirror_delta(&[], &prev_fb, w, h);
    let mut mirror_dst = vec![0x00AA_55AAu32; w * h];
    let Ok(kf_stats) = apply_mirror_delta(&mut mirror_dst, w, h, &keyframe_pkt) else {
        return false;
    };
    if mirror_dst != prev_fb || kf_stats.compression_bps < 8000 {
        return false;
    }

    // Produce next desktop frame: move a notification toast, progress bar, and multicolored cursor.
    let mut curr_fb = prev_fb.clone();
    for y in 18..22 {
        for x in 10..34 {
            curr_fb[y * w + x] = 0x0010_B981;
        }
    }
    for y in 6..14 {
        for x in 48..62 {
            curr_fb[y * w + x] = 0x00F5_9E0B;
        }
    }
    // Distinct literal pixels (cursor glyph)
    curr_fb[24 * w + 20] = 0x00FF_FFFF;
    curr_fb[24 * w + 21] = 0x0011_1827;
    curr_fb[25 * w + 20] = 0x0011_1827;
    curr_fb[25 * w + 21] = 0x00EF_4444;
    curr_fb[25 * w + 22] = 0x0038_BDF8;

    let Ok(enc_mirror) = mac_sess.seal_mirror_delta(&prev_fb, &curr_fb, w, h) else {
        return false;
    };
    let Ok(delta_stats) = ipad_sess.open_mirror_delta(&mut mirror_dst, w, h, &enc_mirror) else {
        return false;
    };
    if mirror_dst != curr_fb
        || delta_stats.raw_bytes != w * h * 4
        || delta_stats.compression_bps < 7000
        || delta_stats.dirty_tiles == 0
        || delta_stats.dirty_tiles >= delta_stats.total_tiles
    {
        return false;
    }

    true
}
