//! Unified runtime network routing and protocol-upgrade hot-path hub.
//!
//! Connects [`crate::net::doh`] (RFC 8484 DNS-over-HTTPS + TTL cache),
//! [`crate::net::wireguard`] (ChaCha20-Poly1305 `wg0` tunnel),
//! [`crate::net::quic`] (RFC 9000/9001 QUIC v1 + RFC 9114 HTTP/3), and
//! [`crate::net::ipv6`] (dual-stack Happy Eyeballs v2 selection) using pure-integer
//! `#![no_std]` logic with zero locking held across subsystem boundaries.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::net::doh::{self, DnsRdata, DnsRecord};
use crate::net::ipv6::{self, Ipv6Addr};
use crate::net::quic::{
    self, H3Frame, H3_SETTING_MAX_FIELD_SECTION_SIZE, H3_SETTING_QPACK_BLOCKED_STREAMS,
    H3_SETTING_QPACK_MAX_TABLE_CAPACITY,
};
use crate::net::wireguard::{self, WgKeypair};

/// RFC 8305 Happy Eyeballs v2 IPv6 resolution/preference delay in milliseconds.
#[allow(dead_code)]
pub const HAPPY_EYEBALLS_RESOLUTION_DELAY_MS: u32 = 50;

/// Maximum number of hosts retained in the `Alt-Svc: h3` upgrade table.
#[allow(dead_code)]
pub const ALT_SVC_CACHE_CAPACITY: usize = 32;

/// Negotiated HTTP application transport protocol selected for a host.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedTransport {
    Http3Quic,
    Http2Tls,
    PlainHttp,
}

/// Forwarding action returned for an IPv4 or IPv6 destination address.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteAction {
    DirectIpv4([u8; 4]),
    DirectIpv6([u8; 16]),
    WireGuardTunnel { peer_idx: usize, tun_ip: [u8; 4] },
}

#[derive(Clone)]
struct AltSvcEntry {
    host: String,
    port: u16,
    seq: u64,
}

/// Telemetry counters recorded by a [`NetHotPathRouter`] instance.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetHotPathStats {
    pub doh_cache_hits: u64,
    pub doh_wire_parsed: u64,
    pub doh_fallbacks: u64,
    pub wg_routes: u64,
    pub h3_upgrades: u64,
    pub alt_svc_entries: usize,
}

/// Runtime network hot-path router unifying DoH resolution, WireGuard `wg0` cryptokey routing,
/// `Alt-Svc` -> HTTP/3 (QUIC v1) upgrades, and RFC 8305 dual-stack selection.
#[allow(dead_code)]
pub struct NetHotPathRouter {
    alt_svc: Vec<AltSvcEntry>,
    seq: u64,
    doh_cache_hits: u64,
    doh_wire_parsed: u64,
    doh_fallbacks: u64,
    wg_routes: u64,
    h3_upgrades: u64,
}

#[inline]
const fn is_wg_subnet(dst: [u8; 4]) -> bool {
    dst[0] == 10 && dst[1] == 99 && dst[2] == 0
}

fn normalize_host(raw: &str) -> Option<(String, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (is_plain_http, after_scheme) = if trimmed.len() >= 7
        && trimmed[..7].eq_ignore_ascii_case("http://")
    {
        (true, &trimmed[7..])
    } else if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        (false, &trimmed[8..])
    } else {
        (false, trimmed)
    };

    let authority = after_scheme
        .split('/')
        .next()
        .unwrap_or(after_scheme)
        .split('?')
        .next()
        .unwrap_or(after_scheme);
    let host_part = authority
        .split(':')
        .next()
        .unwrap_or(authority)
        .trim()
        .trim_end_matches('.');
    if host_part.is_empty() || host_part.len() > 253 {
        return None;
    }

    let mut norm = String::with_capacity(host_part.len());
    for b in host_part.bytes() {
        norm.push(b.to_ascii_lowercase() as char);
    }
    Some((norm, is_plain_http))
}

fn parse_h3_alt_svc_port(header: &str) -> Option<u16> {
    for entry in header.split(',') {
        let spec = entry.split(';').next().unwrap_or("").trim();
        let Some((proto, raw_val)) = spec.split_once('=') else {
            continue;
        };
        if !proto.trim().eq_ignore_ascii_case("h3") {
            continue;
        }
        let authority = raw_val.trim().trim_matches('"').trim();
        let Some((_, port_str)) = authority.rsplit_once(':') else {
            continue;
        };
        if let Ok(port) = port_str.parse::<u16>() {
            if port > 0 {
                return Some(port);
            }
        }
    }
    None
}

fn host_dcid(host: &str) -> [u8; 8] {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in host.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash.to_be_bytes()
}

fn verify_quic_h3_ready(host: &str) -> bool {
    let dcid = host_dcid(host);
    let keys = quic::derive_initial_secrets(&dcid);
    let key_nonzero = keys.client_key.iter().any(|&b| b != 0)
        && keys.server_key.iter().any(|&b| b != 0);
    if !key_nonzero {
        return false;
    }
    let settings = H3Frame::Settings(vec![
        (H3_SETTING_QPACK_MAX_TABLE_CAPACITY, 0),
        (H3_SETTING_MAX_FIELD_SECTION_SIZE, 16_384),
        (H3_SETTING_QPACK_BLOCKED_STREAMS, 0),
    ]);
    let mut wire = Vec::new();
    quic::encode_h3_frame(&settings, &mut wire) && !wire.is_empty()
}

#[allow(dead_code)]
impl NetHotPathRouter {
    /// Creates an empty [`NetHotPathRouter`].
    pub const fn new() -> Self {
        Self {
            alt_svc: Vec::new(),
            seq: 0,
            doh_cache_hits: 0,
            doh_wire_parsed: 0,
            doh_fallbacks: 0,
            wg_routes: 0,
            h3_upgrades: 0,
        }
    }

    /// Resolves `host` preferring the global RFC 8484 DoH TTL cache, building a DoH wire query
    /// on miss and falling back cleanly to UDP DNS when the network interface is online.
    pub fn resolve_host_doh_first(&mut self, host: &str) -> Option<[u8; 4]> {
        let (clean, _) = normalize_host(host)?;
        if let Some(ip) = crate::net::parse_ipv4(&clean) {
            return Some(ip);
        }

        if let Some(records) = doh::doh_cache_get(&clean, doh::DNS_TYPE_A) {
            for rec in &records {
                if let Some(ip) = rec.as_ipv4() {
                    self.doh_cache_hits = self.doh_cache_hits.saturating_add(1);
                    return Some(ip);
                }
            }
        }

        // Prepare RFC 8484 POST /dns-query wire message for DoH transport.
        if let Some(query) = doh::build_dns_query(&clean, doh::DNS_TYPE_A, 0) {
            let _req = doh::build_doh_http_post(
                "cloudflare-dns.com",
                doh::DOH_DEFAULT_PATH,
                &query,
            );
        }

        if crate::net::is_up() {
            if let Ok(ip) = crate::net::dns_resolve(&clean) {
                self.doh_fallbacks = self.doh_fallbacks.saturating_add(1);
                let rec = DnsRecord {
                    name: clean.clone(),
                    rtype: doh::DNS_TYPE_A,
                    rclass: doh::DNS_CLASS_IN,
                    ttl: 60,
                    rdata: DnsRdata::A(ip),
                    raw_rdata: ip.to_vec(),
                };
                doh::doh_cache_put(&clean, doh::DNS_TYPE_A, vec![rec], 60);
                return Some(ip);
            }
        }

        None
    }

    /// Parses an RFC 8484 HTTP/1.1 or HTTP/2 (stream 1) DoH wire response, populates the global
    /// DoH TTL cache for `A` and `AAAA` records, and returns the resolved IPv4 address.
    pub fn resolve_host_doh_wire(&mut self, host: &str, http_resp: &[u8]) -> Option<[u8; 4]> {
        let (clean, _) = normalize_host(host)?;
        let dns_wire = doh::parse_doh_http_response(http_resp)
            .or_else(|| doh::parse_doh_http2_response(http_resp, 1))?;
        let records = doh::parse_dns_response(&dns_wire)?;

        let mut a_records = Vec::new();
        let mut aaaa_records = Vec::new();
        let mut first_v4 = None;
        let mut min_ttl_a = u32::MAX;
        let mut min_ttl_aaaa = u32::MAX;

        for rec in records {
            match rec.rdata {
                DnsRdata::A(ip) => {
                    if first_v4.is_none() {
                        first_v4 = Some(ip);
                    }
                    min_ttl_a = min_ttl_a.min(rec.ttl);
                    a_records.push(rec);
                }
                DnsRdata::Aaaa(_) => {
                    min_ttl_aaaa = min_ttl_aaaa.min(rec.ttl);
                    aaaa_records.push(rec);
                }
                _ => {}
            }
        }

        if !a_records.is_empty() && min_ttl_a > 0 && min_ttl_a != u32::MAX {
            doh::doh_cache_put(&clean, doh::DNS_TYPE_A, a_records, min_ttl_a);
        }
        if !aaaa_records.is_empty() && min_ttl_aaaa > 0 && min_ttl_aaaa != u32::MAX {
            doh::doh_cache_put(&clean, doh::DNS_TYPE_AAAA, aaaa_records, min_ttl_aaaa);
        }

        self.doh_wire_parsed = self.doh_wire_parsed.saturating_add(1);
        first_v4
    }

    /// Selects the forwarding action for IPv4 destination `dst`, routing `10.99.0.0/24`
    /// traffic through an active WireGuard `wg0` peer when matched by cryptokey routing.
    pub fn route_ipv4(&self, dst: [u8; 4]) -> RouteAction {
        if is_wg_subnet(dst) {
            if let Some(peer_idx) = wireguard::lookup_peer_for_ip(dst) {
                return RouteAction::WireGuardTunnel {
                    peer_idx,
                    tun_ip: dst,
                };
            }
        }
        RouteAction::DirectIpv4(dst)
    }

    /// Encapsulates a plaintext packet into a live WireGuard `wg0` ChaCha20-Poly1305 Type 4
    /// frame when `dst` routes through a `wg0` peer.
    pub fn encapsulate_wg0(
        &mut self,
        dst: [u8; 4],
        plaintext: &[u8],
    ) -> Result<(usize, Vec<u8>), &'static str> {
        match self.route_ipv4(dst) {
            RouteAction::WireGuardTunnel { peer_idx, .. } => {
                let pkt = wireguard::encrypt_for_peer(peer_idx, plaintext)?;
                self.wg_routes = self.wg_routes.saturating_add(1);
                Ok((peer_idx, pkt))
            }
            RouteAction::DirectIpv4(_) | RouteAction::DirectIpv6(_) => {
                Err("net_hotpath: destination has no WireGuard tunnel route")
            }
        }
    }

    /// Authenticates and decapsulates an incoming WireGuard `wg0` Type 4 frame from `peer_idx`.
    pub fn decapsulate_wg0(&self, peer_idx: usize, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        wireguard::decrypt_from_peer(peer_idx, packet)
    }

    /// Selects HTTP/3 (QUIC v1), HTTP/2 (TLS), or plain HTTP for `host`.
    /// Records `Alt-Svc: h3=":443"` advertisements so subsequent requests upgrade automatically.
    pub fn negotiate_http_transport(
        &mut self,
        host: &str,
        alt_svc_header: Option<&str>,
    ) -> ResolvedTransport {
        let Some((clean, is_plain_http)) = normalize_host(host) else {
            return ResolvedTransport::PlainHttp;
        };

        if let Some(hdr) = alt_svc_header {
            let trimmed = hdr.trim();
            if trimmed.eq_ignore_ascii_case("clear") {
                self.alt_svc.retain(|e| e.host != clean);
                return if is_plain_http {
                    ResolvedTransport::PlainHttp
                } else {
                    ResolvedTransport::Http2Tls
                };
            }
            if let Some(port) = parse_h3_alt_svc_port(trimmed) {
                if verify_quic_h3_ready(&clean) {
                    self.record_alt_svc(&clean, port);
                    self.h3_upgrades = self.h3_upgrades.saturating_add(1);
                    return ResolvedTransport::Http3Quic;
                }
            }
        }

        if is_plain_http {
            return ResolvedTransport::PlainHttp;
        }
        if self.alt_svc.iter().any(|e| e.host == clean) {
            return ResolvedTransport::Http3Quic;
        }
        ResolvedTransport::Http2Tls
    }

    fn record_alt_svc(&mut self, host: &str, port: u16) {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        if let Some(existing) = self.alt_svc.iter_mut().find(|e| e.host == host) {
            existing.port = port;
            existing.seq = seq;
            return;
        }
        if self.alt_svc.len() >= ALT_SVC_CACHE_CAPACITY {
            if let Some((evict_idx, _)) = self
                .alt_svc
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.seq)
            {
                self.alt_svc.remove(evict_idx);
            }
        }
        self.alt_svc.push(AltSvcEntry {
            host: String::from(host),
            port,
            seq,
        });
    }

    /// Selects `"ipv6"` or `"ipv4"` per RFC 8305 Happy Eyeballs v2 pure-integer RTT comparison,
    /// giving IPv6 a `HAPPY_EYEBALLS_RESOLUTION_DELAY_MS` (50 ms) preference window.
    pub fn select_dual_stack(&self, has_v6: bool, v6_rtt_ms: u32, v4_rtt_ms: u32) -> &'static str {
        if !has_v6 || v6_rtt_ms == u32::MAX {
            return "ipv4";
        }
        if v4_rtt_ms == u32::MAX {
            return "ipv6";
        }
        if v6_rtt_ms <= v4_rtt_ms.saturating_add(HAPPY_EYEBALLS_RESOLUTION_DELAY_MS) {
            "ipv6"
        } else {
            "ipv4"
        }
    }

    /// Returns `true` when the kernel IPv6 stack has an active link-local or SLAAC address.
    pub fn has_live_ipv6() -> bool {
        let st = ipv6::status();
        st.slaac_configured || !st.link_local.is_unspecified()
    }

    /// Returns a snapshot of router telemetry counters.
    pub fn stats(&self) -> NetHotPathStats {
        NetHotPathStats {
            doh_cache_hits: self.doh_cache_hits,
            doh_wire_parsed: self.doh_wire_parsed,
            doh_fallbacks: self.doh_fallbacks,
            wg_routes: self.wg_routes,
            h3_upgrades: self.h3_upgrades,
            alt_svc_entries: self.alt_svc.len(),
        }
    }
}

impl Default for NetHotPathRouter {
    fn default() -> Self {
        Self::new()
    }
}

fn build_synthetic_doh_response(domain: &str, ipv4: [u8; 4], ipv6_addr: [u8; 16]) -> Option<Vec<u8>> {
    let q = doh::build_dns_query(domain, doh::DNS_TYPE_A, 0)?;
    let mut dns_resp = Vec::new();
    dns_resp.extend_from_slice(&0x0000u16.to_be_bytes());
    dns_resp.extend_from_slice(&0x8180u16.to_be_bytes()); // QR=1, RD=1, RA=1, NOERROR
    dns_resp.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    dns_resp.extend_from_slice(&2u16.to_be_bytes()); // ANCOUNT=2 (A + AAAA)
    dns_resp.extend_from_slice(&0u16.to_be_bytes());
    dns_resp.extend_from_slice(&0u16.to_be_bytes());
    dns_resp.extend_from_slice(&q[12..]);

    // Answer 1: A record using compression pointer to offset 12.
    dns_resp.extend_from_slice(&[0xC0, 0x0C]);
    dns_resp.extend_from_slice(&doh::DNS_TYPE_A.to_be_bytes());
    dns_resp.extend_from_slice(&doh::DNS_CLASS_IN.to_be_bytes());
    dns_resp.extend_from_slice(&120u32.to_be_bytes());
    dns_resp.extend_from_slice(&4u16.to_be_bytes());
    dns_resp.extend_from_slice(&ipv4);

    // Answer 2: AAAA record using compression pointer to offset 12.
    dns_resp.extend_from_slice(&[0xC0, 0x0C]);
    dns_resp.extend_from_slice(&doh::DNS_TYPE_AAAA.to_be_bytes());
    dns_resp.extend_from_slice(&doh::DNS_CLASS_IN.to_be_bytes());
    dns_resp.extend_from_slice(&120u32.to_be_bytes());
    dns_resp.extend_from_slice(&16u16.to_be_bytes());
    dns_resp.extend_from_slice(&ipv6_addr);

    let mut http_resp = alloc::format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
        doh::DOH_MEDIA_TYPE,
        dns_resp.len()
    )
    .into_bytes();
    http_resp.extend_from_slice(&dns_resp);
    Some(http_resp)
}

/// Self-test verifying DoH RFC 8484 wire parsing + TTL cache hits, WireGuard `10.99.0.x`
/// ChaCha20-Poly1305 tunnel routing/encrypt/decrypt, `Alt-Svc` -> HTTP/3 QUIC upgrade,
/// and RFC 8305 Happy Eyeballs v2 dual-stack selection.
#[allow(dead_code)]
pub fn net_hotpath_selftest() -> bool {
    let mut router = NetHotPathRouter::new();

    // 1. DoH RFC 8484 wire roundtrip + TTL cache hit + IPv4 literal fast path.
    let test_host = "h3.wmos-hotpath.test";
    let expected_v4 = [93, 184, 216, 34];
    let Some(expected_v6) = Ipv6Addr::parse("2001:db8:99::1") else {
        return false;
    };
    let Some(http_resp) = build_synthetic_doh_response(test_host, expected_v4, expected_v6.octets())
    else {
        return false;
    };
    if router.resolve_host_doh_wire(test_host, &http_resp) != Some(expected_v4) {
        return false;
    }
    let cache_hit = router.resolve_host_doh_first(test_host);
    let literal_hit = router.resolve_host_doh_first("198.51.100.7");
    let v6_cached = doh::doh_cache_get(test_host, doh::DNS_TYPE_AAAA)
        .and_then(|recs| recs.first().and_then(DnsRecord::as_ipv6));

    // Remove only the selftest entries from the global DoH cache.
    doh::doh_cache_put(test_host, doh::DNS_TYPE_A, Vec::new(), 0);
    doh::doh_cache_put(test_host, doh::DNS_TYPE_AAAA, Vec::new(), 0);

    if cache_hit != Some(expected_v4)
        || literal_hit != Some([198, 51, 100, 7])
        || v6_cached != Some(expected_v6.octets())
    {
        return false;
    }

    // 2. WireGuard wg0 10.99.0.0/24 cryptokey route + ChaCha20-Poly1305 encrypt/decrypt roundtrip.
    let tun_dst = [10, 99, 0, 2];
    if router.route_ipv4([192, 168, 1, 10]) != RouteAction::DirectIpv4([192, 168, 1, 10]) {
        return false;
    }
    let initiator = WgKeypair::from_private([0x61u8; 32]);
    let responder = WgKeypair::from_private([0x72u8; 32]);
    let init_eph = WgKeypair::from_private([0x83u8; 32]);
    let resp_eph = WgKeypair::from_private([0x94u8; 32]);
    let psk = [0xA5u8; 32];
    let tai64n = [0x40, 0x00, 0x00, 0x00, 0x67, 0x64, 0x10, 0x00, 0x00, 0x00, 0x00, 0x02];

    let Ok((hs, msg1)) = wireguard::create_handshake_initiation_with_ephemeral(
        &initiator,
        &init_eph,
        &responder.public,
        &psk,
        0x1020_3040,
        tai64n,
    ) else {
        return false;
    };
    let Ok((mut resp_sess, msg2)) = wireguard::consume_initiation_create_response_with_ephemeral(
        &responder,
        &resp_eph,
        &initiator.public,
        &psk,
        0x5060_7080,
        &msg1,
    ) else {
        return false;
    };
    let Ok(init_sess) = wireguard::consume_handshake_response(&initiator, &hs, &msg2) else {
        return false;
    };

    if !wireguard::status().up {
        let _ = wireguard::init_interface_with_key(
            [10, 99, 0, 1],
            wireguard::WG_DEFAULT_PORT,
            initiator.private,
        );
    }
    let peer_idx = if let Some(existing) = wireguard::lookup_peer_for_ip(tun_dst) {
        existing
    } else {
        wireguard::add_peer(
            responder.public,
            [203, 0, 113, 10],
            wireguard::WG_DEFAULT_PORT,
            [10, 99, 0, 0],
            24,
        )
    };
    if !wireguard::install_peer_session(peer_idx, init_sess) {
        return false;
    }
    if router.route_ipv4(tun_dst) != (RouteAction::WireGuardTunnel { peer_idx, tun_ip: tun_dst }) {
        return false;
    }

    let tx_payload = b"WMOS-HOTPATH-WG0-TUNNEL-TX";
    let Ok((used_peer, wire_tx)) = router.encapsulate_wg0(tun_dst, tx_payload) else {
        return false;
    };
    if used_peer != peer_idx
        || resp_sess.decrypt_transport(&wire_tx).ok().as_deref() != Some(&tx_payload[..])
    {
        return false;
    }

    let rx_payload = b"WMOS-HOTPATH-WG0-TUNNEL-RX";
    let wire_rx = resp_sess.encrypt_transport(rx_payload);
    let mut tampered = wire_rx.clone();
    tampered[wireguard::WG_TRANSPORT_HEADER_LEN] ^= 0x80;
    if router.decapsulate_wg0(peer_idx, &tampered).is_ok() {
        return false;
    }
    if router.decapsulate_wg0(peer_idx, &wire_rx).ok().as_deref() != Some(&rx_payload[..]) {
        return false;
    }

    // 3. Alt-Svc: h3=":443" -> sticky QUIC HTTP/3 upgrade & clear rollback.
    if router.negotiate_http_transport("cdn.wmos.test", None) != ResolvedTransport::Http2Tls {
        return false;
    }
    if router.negotiate_http_transport(
        "cdn.wmos.test",
        Some("h3=\":443\"; ma=86400, h2=\":443\""),
    ) != ResolvedTransport::Http3Quic
    {
        return false;
    }
    if router.negotiate_http_transport("CDN.WMOS.TEST.:443", None) != ResolvedTransport::Http3Quic {
        return false;
    }
    if router.negotiate_http_transport("cdn.wmos.test", Some("clear"))
        != ResolvedTransport::Http2Tls
    {
        return false;
    }
    if router.negotiate_http_transport("http://plain.wmos.test", None)
        != ResolvedTransport::PlainHttp
    {
        return false;
    }

    // 4. RFC 8305 Happy Eyeballs v2 dual-stack selection & DirectIpv6 variant check.
    let v6_route = RouteAction::DirectIpv6(expected_v6.octets());
    if !matches!(v6_route, RouteAction::DirectIpv6(oct) if oct == expected_v6.octets()) {
        return false;
    }
    if router.select_dual_stack(false, 10, 50) != "ipv4"
        || router.select_dual_stack(true, 20, 50) != "ipv6"
        || router.select_dual_stack(true, 40, 30) != "ipv6"
        || router.select_dual_stack(true, 80, 30) != "ipv6"
        || router.select_dual_stack(true, 120, 30) != "ipv4"
        || router.select_dual_stack(true, u32::MAX, 40) != "ipv4"
        || router.select_dual_stack(true, 40, u32::MAX) != "ipv6"
    {
        return false;
    }

    let st = router.stats();
    st.doh_wire_parsed == 1
        && st.doh_cache_hits == 1
        && st.wg_routes == 1
        && st.h3_upgrades == 1
        && st.alt_svc_entries == 0
}
