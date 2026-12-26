pub mod chat;
pub mod cloud;
pub mod cookie;
pub mod doh;
pub mod http2;
pub mod httpd;
pub mod ipp;
pub mod ipp_cups;
pub mod ipv6;
pub mod net_hotpath;
pub mod quic;
pub mod sock;
pub mod softbus;
pub mod superdev;
pub mod tcp;
pub mod tls;
pub mod vnc_rfb;
pub mod webrtc;
pub mod wireguard;
pub mod ws;

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU16, Ordering};

use crate::arch::{cpu, pit};
use crate::drivers::nic;
use crate::serial_println;
use crate::task;

const ETH_TYPE_ARP: u16 = 0x0806;
const ETH_TYPE_IPV4: u16 = 0x0800;
const IP_PROTO_ICMP: u8 = 1;
const IP_PROTO_UDP: u8 = 17;
const ICMP_ECHO_ID: u16 = 0x574D;
const DHCP_XID: u32 = 0x574D_5635;

const ARP_CACHE_SIZE: usize = 16;
const MIN_ETH_LEN: usize = 60;

/// Active IPv4 network configuration.
#[derive(Clone, Copy)]
pub struct NetConfig {
    pub ip: [u8; 4],
    pub netmask: [u8; 4],
    pub gateway: [u8; 4],
    pub dns: [u8; 4],
    pub dns_port: u16,
}

#[derive(Clone, Copy)]
struct ArpEntry {
    valid: bool,
    ip: [u8; 4],
    mac: [u8; 6],
}

impl ArpEntry {
    const fn empty() -> Self {
        Self {
            valid: false,
            ip: [0; 4],
            mac: [0; 6],
        }
    }
}

struct DhcpReply {
    msg_type: u8,
    yiaddr: [u8; 4],
    netmask: [u8; 4],
    gateway: [u8; 4],
    dns: [u8; 4],
    server_id: [u8; 4],
}

struct NetState {
    up: bool,
    dhcp_bound: bool,
    local_mac: [u8; 6],
    cfg: NetConfig,
    arp_cache: [ArpEntry; ARP_CACHE_SIZE],
    arp_next_slot: usize,
    last_ping_reply: Option<([u8; 4], u16, u16)>,
    pending_udp_port: Option<u16>,
    last_udp_reply: Option<(u16, Vec<u8>)>,
    last_dhcp_reply: Option<DhcpReply>,
}

struct NetLock {
    locked: AtomicBool,
    inner: UnsafeCell<NetState>,
}

unsafe impl Sync for NetLock {}

static NET: NetLock = NetLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(NetState {
        up: false,
        dhcp_bound: false,
        local_mac: [0; 6],
        cfg: NetConfig {
            ip: [10, 0, 2, 15],
            netmask: [255, 255, 255, 0],
            gateway: [10, 0, 2, 2],
            dns: [10, 0, 2, 3],
            dns_port: 53,
        },
        arp_cache: [ArpEntry::empty(); ARP_CACHE_SIZE],
        arp_next_slot: 0,
        last_ping_reply: None,
        pending_udp_port: None,
        last_udp_reply: None,
        last_dhcp_reply: None,
    }),
};

static IP_IDENT: AtomicU16 = AtomicU16::new(1);
static EPHEMERAL_UDP: AtomicU16 = AtomicU16::new(0);

/// Default PCIe MSI-X interrupt vector for NIC RX queue completions.
#[allow(dead_code)]
pub const NIC_MSIX_RX_VECTOR: u8 = 0x61;
/// Default PCIe MSI-X interrupt vector for NIC TX queue completions.
#[allow(dead_code)]
pub const NIC_MSIX_TX_VECTOR: u8 = 0x62;

/// Lockless MSI-X interrupt-driven completion waitqueue for NIC RX packets.
#[allow(dead_code)]
pub static NET_RX_IRQ_WQ: crate::arch::sync::IrqWaitQueue =
    crate::arch::sync::IrqWaitQueue::with_vector(NIC_MSIX_RX_VECTOR);
/// Lockless MSI-X interrupt-driven completion waitqueue for NIC TX descriptors.
#[allow(dead_code)]
pub static NET_TX_IRQ_WQ: crate::arch::sync::IrqWaitQueue =
    crate::arch::sync::IrqWaitQueue::with_vector(NIC_MSIX_TX_VECTOR);

/// Lockless NIC MSI-X interrupt completion producer advancing RX/TX waitqueue sequences.
#[allow(dead_code)]
#[inline]
pub fn notify_nic_msix_irq(vector: u8, rx_packets: u32, tx_completions: u32) -> (u64, u64) {
    let rx_armed = NET_RX_IRQ_WQ.armed_vector();
    let tx_armed = NET_TX_IRQ_WQ.armed_vector();
    let valid_nic_vec = vector == rx_armed || vector == tx_armed;
    let rx_seq = if valid_nic_vec && rx_packets > 0 {
        NET_RX_IRQ_WQ.notify_from_irq(rx_armed, rx_packets as u64)
    } else {
        NET_RX_IRQ_WQ.notify_from_irq(vector, 0)
    };
    let tx_seq = if valid_nic_vec && tx_completions > 0 {
        NET_TX_IRQ_WQ.notify_from_irq(tx_armed, tx_completions as u64)
    } else {
        NET_TX_IRQ_WQ.notify_from_irq(vector, 0)
    };
    (rx_seq, tx_seq)
}

/// Waits up to `budget` pause iterations for [`NET_RX_IRQ_WQ`] to reach `target_seq` with zero locks.
#[allow(dead_code)]
#[inline]
pub fn wait_net_rx_completion(
    target_seq: u64,
    budget: u32,
) -> crate::arch::sync::IrqWaitOutcome {
    NET_RX_IRQ_WQ.wait_for_seq(target_seq, budget)
}

/// Waits up to `budget` pause iterations for [`NET_TX_IRQ_WQ`] to reach `target_seq` with zero locks.
#[allow(dead_code)]
#[inline]
pub fn wait_net_tx_completion(
    target_seq: u64,
    budget: u32,
) -> crate::arch::sync::IrqWaitOutcome {
    NET_TX_IRQ_WQ.wait_for_seq(target_seq, budget)
}

/// Returns `(rx_completed_seq, tx_completed_seq)` across the lockless NIC MSI-X waitqueues.
#[allow(dead_code)]
#[inline]
pub fn net_irq_waitqueue_seqs() -> (u64, u64) {
    (NET_RX_IRQ_WQ.current_seq(), NET_TX_IRQ_WQ.current_seq())
}

struct IrqGuard<'a> {
    lock: &'a NetLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a NetLock) -> Self {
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
    fn state_mut(&mut self) -> &mut NetState {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for IrqGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

pub(crate) fn rfc1071_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

pub(crate) fn pseudo_header_checksum(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    proto: u8,
    payload: &[u8],
) -> u16 {
    let mut sum: u32 = 0;
    sum += u16::from_be_bytes([src_ip[0], src_ip[1]]) as u32;
    sum += u16::from_be_bytes([src_ip[2], src_ip[3]]) as u32;
    sum += u16::from_be_bytes([dst_ip[0], dst_ip[1]]) as u32;
    sum += u16::from_be_bytes([dst_ip[2], dst_ip[3]]) as u32;
    sum += proto as u32;
    sum += (payload.len() as u16) as u32;

    let mut i = 0;
    while i + 1 < payload.len() {
        sum += u16::from_be_bytes([payload[i], payload[i + 1]]) as u32;
        i += 2;
    }
    if i < payload.len() {
        sum += (payload[i] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

pub(crate) fn local_mac() -> [u8; 6] {
    let mut guard = IrqGuard::acquire(&NET);
    guard.state_mut().local_mac
}

#[inline]
fn same_subnet(a: [u8; 4], cfg: NetConfig) -> bool {
    for i in 0..4 {
        if (a[i] & cfg.netmask[i]) != (cfg.ip[i] & cfg.netmask[i]) {
            return false;
        }
    }
    true
}

fn arp_learn(ip: [u8; 4], mac: [u8; 6]) {
    if ip == [0; 4] {
        return;
    }
    let mut guard = IrqGuard::acquire(&NET);
    let st = guard.state_mut();
    for entry in &mut st.arp_cache {
        if entry.valid && entry.ip == ip {
            entry.mac = mac;
            return;
        }
    }
    let slot = st.arp_next_slot;
    st.arp_cache[slot] = ArpEntry {
        valid: true,
        ip,
        mac,
    };
    st.arp_next_slot = (slot + 1) % ARP_CACHE_SIZE;
}

fn arp_lookup(ip: [u8; 4]) -> Option<[u8; 6]> {
    let mut guard = IrqGuard::acquire(&NET);
    let st = guard.state_mut();
    st.arp_cache
        .iter()
        .find(|e| e.valid && e.ip == ip)
        .map(|e| e.mac)
}

fn send_arp_packet(
    dst_mac: [u8; 6],
    oper: u16,
    target_mac: [u8; 6],
    target_ip: [u8; 4],
) -> Result<(), &'static str> {
    let (local_mac, local_ip) = {
        let mut guard = IrqGuard::acquire(&NET);
        let st = guard.state_mut();
        (st.local_mac, st.cfg.ip)
    };

    let mut frame = [0u8; MIN_ETH_LEN];
    frame[0..6].copy_from_slice(&dst_mac);
    frame[6..12].copy_from_slice(&local_mac);
    frame[12..14].copy_from_slice(&ETH_TYPE_ARP.to_be_bytes());

    let arp = &mut frame[14..42];
    arp[0..2].copy_from_slice(&1u16.to_be_bytes());
    arp[2..4].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    arp[4] = 6;
    arp[5] = 4;
    arp[6..8].copy_from_slice(&oper.to_be_bytes());
    arp[8..14].copy_from_slice(&local_mac);
    arp[14..18].copy_from_slice(&local_ip);
    arp[18..24].copy_from_slice(&target_mac);
    arp[24..28].copy_from_slice(&target_ip);

    nic::send_frame(&frame)
}

fn send_ipv4_with_src(
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    proto: u8,
    payload: &[u8],
) -> Result<(), &'static str> {
    let total_ip_len = 20 + payload.len();
    let frame_len = (14 + total_ip_len).max(MIN_ETH_LEN);
    if frame_len > 1514 {
        return Err("IPv4 packet exceeds Ethernet MTU");
    }

    let mac = local_mac();
    let mut frame = [0u8; 1514];
    frame[0..6].copy_from_slice(&dst_mac);
    frame[6..12].copy_from_slice(&mac);
    frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());

    let ident = IP_IDENT.fetch_add(1, Ordering::Relaxed);
    let ip = &mut frame[14..34];
    ip[0] = 0x45;
    ip[1] = 0x00;
    ip[2..4].copy_from_slice(&(total_ip_len as u16).to_be_bytes());
    ip[4..6].copy_from_slice(&ident.to_be_bytes());
    ip[6..8].copy_from_slice(&0x4000u16.to_be_bytes());
    ip[8] = 64;
    ip[9] = proto;
    ip[10..12].copy_from_slice(&[0, 0]);
    ip[12..16].copy_from_slice(&src_ip);
    ip[16..20].copy_from_slice(&dst_ip);
    let csum = rfc1071_checksum(ip);
    ip[10..12].copy_from_slice(&csum.to_be_bytes());

    frame[34..34 + payload.len()].copy_from_slice(payload);
    nic::send_frame(&frame[..frame_len])
}

pub(crate) fn send_ipv4_packet(
    dst_mac: [u8; 6],
    dst_ip: [u8; 4],
    proto: u8,
    payload: &[u8],
) -> Result<(), &'static str> {
    let src_ip = config().ip;
    send_ipv4_with_src(dst_mac, src_ip, dst_ip, proto, payload)
}

fn parse_dhcp_reply(bootp: &[u8]) -> Option<DhcpReply> {
    if bootp.len() < 240 {
        return None;
    }
    if bootp[0] != 2 {
        return None;
    }
    let xid = u32::from_be_bytes([bootp[4], bootp[5], bootp[6], bootp[7]]);
    if xid != DHCP_XID {
        return None;
    }
    if bootp[236..240] != [99, 130, 83, 99] {
        return None;
    }

    let yiaddr = [bootp[16], bootp[17], bootp[18], bootp[19]];
    let mut netmask = [0u8; 4];
    let mut gateway = [0u8; 4];
    let mut dns = [0u8; 4];
    let mut server_id = [0u8; 4];
    let mut msg_type = 0u8;

    let mut i = 240usize;
    while i < bootp.len() {
        let opt = bootp[i];
        i += 1;
        if opt == 0 {
            continue;
        }
        if opt == 255 {
            break;
        }
        if i >= bootp.len() {
            break;
        }
        let len = bootp[i] as usize;
        i += 1;
        if i + len > bootp.len() {
            break;
        }
        let data = &bootp[i..i + len];
        match opt {
            53 if len >= 1 => msg_type = data[0],
            1 if len >= 4 => netmask.copy_from_slice(&data[0..4]),
            3 if len >= 4 => gateway.copy_from_slice(&data[0..4]),
            6 if len >= 4 => dns.copy_from_slice(&data[0..4]),
            54 if len >= 4 => server_id.copy_from_slice(&data[0..4]),
            _ => {}
        }
        i += len;
    }

    if msg_type == 0 {
        return None;
    }
    if server_id == [0; 4] {
        server_id = gateway;
    }

    Some(DhcpReply {
        msg_type,
        yiaddr,
        netmask,
        gateway,
        dns,
        server_id,
    })
}

fn merge_dhcp_lease(offer: &DhcpReply, ack: &DhcpReply) -> ([u8; 4], [u8; 4], [u8; 4], [u8; 4]) {
    let ip = if ack.yiaddr != [0; 4] {
        ack.yiaddr
    } else {
        offer.yiaddr
    };
    let netmask = if ack.netmask != [0; 4] {
        ack.netmask
    } else if offer.netmask != [0; 4] {
        offer.netmask
    } else {
        [255, 255, 255, 0]
    };
    let gateway = if ack.gateway != [0; 4] {
        ack.gateway
    } else if offer.gateway != [0; 4] {
        offer.gateway
    } else if ack.server_id != [0; 4] {
        ack.server_id
    } else {
        offer.server_id
    };
    let dns = if ack.dns != [0; 4] {
        ack.dns
    } else if offer.dns != [0; 4] {
        offer.dns
    } else if gateway != [0; 4] {
        gateway
    } else {
        [223, 5, 5, 5]
    };
    (ip, netmask, gateway, dns)
}

/// Verifies DHCP option parsing has no hardcoded QEMU defaults and merges partial `DHCPACK` replies
/// cleanly with `DHCPOFFER` values (falling back `dns -> gateway`).
pub fn dhcp_parse_and_merge_selftest() -> bool {
    let build_pkt = |msg_type: u8, yiaddr: [u8; 4], opts: &[u8]| -> [u8; 300] {
        let mut pkt = [0u8; 300];
        pkt[0] = 2; // BOOTREPLY
        pkt[4..8].copy_from_slice(&DHCP_XID.to_be_bytes());
        pkt[16..20].copy_from_slice(&yiaddr);
        pkt[236..240].copy_from_slice(&[99, 130, 83, 99]);
        pkt[240] = 53;
        pkt[241] = 1;
        pkt[242] = msg_type;
        let end = 243 + opts.len();
        pkt[243..end].copy_from_slice(opts);
        pkt[end] = 255;
        pkt
    };

    let offer_pkt = build_pkt(
        2,
        [192, 168, 6, 128],
        &[
            1, 4, 255, 255, 255, 0,
            3, 4, 192, 168, 6, 2,
            6, 4, 192, 168, 6, 2,
            54, 4, 192, 168, 6, 254,
        ],
    );
    let ack_partial_pkt = build_pkt(
        5,
        [192, 168, 6, 128],
        &[
            1, 4, 255, 255, 255, 0,
            54, 4, 192, 168, 6, 254,
        ],
    );
    let (Some(offer), Some(ack_partial)) =
        (parse_dhcp_reply(&offer_pkt), parse_dhcp_reply(&ack_partial_pkt))
    else {
        return false;
    };
    if ack_partial.gateway != [0; 4] || ack_partial.dns != [0; 4] {
        return false;
    }
    let (ip, mask, gw, dns) = merge_dhcp_lease(&offer, &ack_partial);
    let partial_ok = ip == [192, 168, 6, 128]
        && mask == [255, 255, 255, 0]
        && gw == [192, 168, 6, 2]
        && dns == [192, 168, 6, 2];

    let offer_no_dns_pkt = build_pkt(
        2,
        [192, 168, 1, 55],
        &[
            1, 4, 255, 255, 255, 0,
            3, 4, 192, 168, 1, 1,
        ],
    );
    let ack_zero_dns_pkt = build_pkt(
        5,
        [192, 168, 1, 55],
        &[
            3, 4, 192, 168, 1, 1,
            6, 4, 0, 0, 0, 0,
        ],
    );
    let (Some(offer2), Some(ack2)) =
        (parse_dhcp_reply(&offer_no_dns_pkt), parse_dhcp_reply(&ack_zero_dns_pkt))
    else {
        return false;
    };
    let (ip2, mask2, gw2, dns2) = merge_dhcp_lease(&offer2, &ack2);
    let zero_dns_ok = ip2 == [192, 168, 1, 55]
        && mask2 == [255, 255, 255, 0]
        && gw2 == [192, 168, 1, 1]
        && dns2 == [192, 168, 1, 1];

    partial_ok && zero_dns_ok
}

pub(crate) fn handle_non_tcp_frame(frame: &[u8]) {
    if frame.len() < 14 {
        return;
    }
    let eth_type = u16::from_be_bytes([frame[12], frame[13]]);

    match eth_type {
        ETH_TYPE_ARP => {
            if frame.len() < 42 {
                return;
            }
            let arp = &frame[14..42];
            let htype = u16::from_be_bytes([arp[0], arp[1]]);
            let ptype = u16::from_be_bytes([arp[2], arp[3]]);
            if htype != 1 || ptype != ETH_TYPE_IPV4 || arp[4] != 6 || arp[5] != 4 {
                return;
            }
            let oper = u16::from_be_bytes([arp[6], arp[7]]);
            let mut sha = [0u8; 6];
            let mut spa = [0u8; 4];
            let mut tpa = [0u8; 4];
            sha.copy_from_slice(&arp[8..14]);
            spa.copy_from_slice(&arp[14..18]);
            tpa.copy_from_slice(&arp[24..28]);

            arp_learn(spa, sha);

            let local_ip = config().ip;
            if oper == 1 && tpa == local_ip {
                let _ = send_arp_packet(sha, 2, sha, spa);
            }
        }
        ETH_TYPE_IPV4 => {
            if frame.len() < 34 {
                return;
            }
            let ip = &frame[14..];
            let ver = ip[0] >> 4;
            let ihl = ((ip[0] & 0x0F) as usize) * 4;
            if ver != 4 || ihl < 20 || ip.len() < ihl {
                return;
            }
            let total_len = (u16::from_be_bytes([ip[2], ip[3]]) as usize).min(ip.len());
            if total_len < ihl {
                return;
            }
            let proto = ip[9];
            let src_ip = [ip[12], ip[13], ip[14], ip[15]];
            let dst_ip = [ip[16], ip[17], ip[18], ip[19]];

            let mut src_mac = [0u8; 6];
            src_mac.copy_from_slice(&frame[6..12]);

            if proto == IP_PROTO_UDP {
                let udp = &ip[ihl..total_len];
                if udp.len() < 8 {
                    return;
                }
                let src_port = u16::from_be_bytes([udp[0], udp[1]]);
                let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
                let udp_len = (u16::from_be_bytes([udp[4], udp[5]]) as usize).min(udp.len());
                if udp_len < 8 {
                    return;
                }
                let payload = &udp[8..udp_len];

                if src_port == 67 && dst_port == 68 {
                    arp_learn(src_ip, src_mac);
                    if let Some(reply) = parse_dhcp_reply(payload) {
                        let mut guard = IrqGuard::acquire(&NET);
                        guard.state_mut().last_dhcp_reply = Some(reply);
                    }
                    return;
                }

                let local_ip = config().ip;
                if dst_ip != local_ip && dst_ip != [255, 255, 255, 255] && dst_ip[3] != 255 {
                    return;
                }
                arp_learn(src_ip, src_mac);

                if dst_port == chat::LAN_UDP_PORT {
                    chat::on_lan_udp_packet(src_ip, src_port, payload);
                } else if dst_port == superdev::SUPERDEV_UDP_PORT {
                    superdev::on_udp_packet(src_ip, src_port, payload);
                }

                let mut guard = IrqGuard::acquire(&NET);
                let st = guard.state_mut();
                if st.pending_udp_port == Some(dst_port) {
                    st.last_udp_reply = Some((dst_port, payload.to_vec()));
                }
                return;
            }

            let local_ip = config().ip;
            if dst_ip != local_ip && dst_ip != [255, 255, 255, 255] {
                return;
            }
            arp_learn(src_ip, src_mac);

            if proto == 6 && dst_ip == local_ip {
                let tcp_bytes = &ip[ihl..total_len];
                if tcp_bytes.len() >= 20 {
                    let dst_port = u16::from_be_bytes([tcp_bytes[2], tcp_bytes[3]]);
                    if dst_port == httpd::HTTP_PORT && httpd::is_enabled() {
                        httpd::on_tcp_packet(src_ip, src_mac, tcp_bytes);
                    } else if dst_port == superdev::SUPERDEV_TCP_PORT {
                        superdev::on_tcp_packet(src_ip, src_mac, tcp_bytes);
                    } else if chat::wan_matches_port(dst_port) {
                        chat::on_wan_tcp_packet(src_ip, src_mac, tcp_bytes);
                    }
                }
                return;
            }

            if proto == IP_PROTO_ICMP {
                let icmp = &ip[ihl..total_len];
                if icmp.len() < 8 {
                    return;
                }
                let icmp_type = icmp[0];
                let id = u16::from_be_bytes([icmp[4], icmp[5]]);
                let seq = u16::from_be_bytes([icmp[6], icmp[7]]);

                if icmp_type == 0 {
                    let mut guard = IrqGuard::acquire(&NET);
                    guard.state_mut().last_ping_reply = Some((src_ip, id, seq));
                } else if icmp_type == 8 && icmp.len() <= 1480 {
                    let mut reply = [0u8; 1480];
                    reply[..icmp.len()].copy_from_slice(icmp);
                    reply[0] = 0;
                    reply[1] = 0;
                    reply[2] = 0;
                    reply[3] = 0;
                    let csum = rfc1071_checksum(&reply[..icmp.len()]);
                    reply[2..4].copy_from_slice(&csum.to_be_bytes());
                    let _ = send_ipv4_packet(src_mac, src_ip, IP_PROTO_ICMP, &reply[..icmp.len()]);
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn wait_step() {
    task::yield_now();
    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if (rflags & 0x200) != 0 {
        cpu::hlt();
    }
}

pub(crate) fn resolve_next_hop_mac(dst_ip: [u8; 4]) -> Result<[u8; 6], &'static str> {
    if dst_ip == [255, 255, 255, 255] {
        return Ok([0xFF; 6]);
    }
    let cfg = config();
    let next_hop = if same_subnet(dst_ip, cfg) {
        dst_ip
    } else {
        cfg.gateway
    };
    if let Some(mac) = arp_lookup(next_hop) {
        return Ok(mac);
    }

    let start = pit::ticks();
    send_arp_packet([0xFF; 6], 1, [0; 6], next_hop)?;
    let mut next_retry = 33u64;

    loop {
        poll();
        if let Some(mac) = arp_lookup(next_hop) {
            return Ok(mac);
        }
        let elapsed = pit::ticks().wrapping_sub(start);
        if elapsed >= 100 {
            return Err("ARP resolution timed out");
        }
        if elapsed >= next_retry {
            let _ = send_arp_packet([0xFF; 6], 1, [0; 6], next_hop);
            next_retry += 33;
        }
        wait_step();
    }
}

/// Initializes the IPv4/ARP/ICMP/UDP/TCP network stack when an e1000 NIC is present.
pub fn init() -> bool {
    NET_RX_IRQ_WQ.arm_vector(NIC_MSIX_RX_VECTOR);
    NET_TX_IRQ_WQ.arm_vector(NIC_MSIX_TX_VECTOR);
    let Some(nic_info) = nic::info() else {
        return false;
    };

    {
        let mut guard = IrqGuard::acquire(&NET);
        let st = guard.state_mut();
        st.up = true;
        st.dhcp_bound = false;
        st.local_mac = nic_info.mac;
        st.arp_cache = [ArpEntry::empty(); ARP_CACHE_SIZE];
        st.arp_next_slot = 0;
        st.last_ping_reply = None;
        st.pending_udp_port = None;
        st.last_udp_reply = None;
        st.last_dhcp_reply = None;
    }

    let gw = config().gateway;
    let _ = send_arp_packet([0xFF; 6], 1, [0; 6], gw);
    true
}

/// Returns `true` if the network stack is online.
pub fn is_up() -> bool {
    let mut guard = IrqGuard::acquire(&NET);
    guard.state_mut().up
}

/// Returns `true` if an IPv4 lease has been bound via DHCP.
pub fn is_dhcp_bound() -> bool {
    let mut guard = IrqGuard::acquire(&NET);
    guard.state_mut().dhcp_bound
}

/// Returns the active IPv4 configuration.
pub fn config() -> NetConfig {
    let mut guard = IrqGuard::acquire(&NET);
    guard.state_mut().cfg
}

/// Updates the active IPv4 configuration (preserving DNS server) and clears the ARP cache.
pub fn set_config(ip: [u8; 4], netmask: [u8; 4], gateway: [u8; 4]) {
    let mut guard = IrqGuard::acquire(&NET);
    let st = guard.state_mut();
    let dns = st.cfg.dns;
    let dns_port = st.cfg.dns_port;
    st.cfg = NetConfig {
        ip,
        netmask,
        gateway,
        dns,
        dns_port,
    };
    st.arp_cache = [ArpEntry::empty(); ARP_CACHE_SIZE];
    st.arp_next_slot = 0;
}

/// Updates the active UDP DNS resolver endpoint (`ip:port`, default `10.0.2.3:53`).
pub fn set_dns(dns: [u8; 4], dns_port: u16) {
    let mut guard = IrqGuard::acquire(&NET);
    let st = guard.state_mut();
    st.cfg.dns = dns;
    st.cfg.dns_port = dns_port;
}

fn resolve_net_prefs_action(p: &crate::prefs::SystemPrefs) -> (Option<([u8; 4], u16)>, bool) {
    let custom_dns = if p.dns_ip != [0, 0, 0, 0] && p.dns_port > 0 {
        Some((p.dns_ip, p.dns_port))
    } else {
        None
    };
    (custom_dns, p.auto_dhcp)
}

/// Applies persisted DNS settings from `crate::prefs` and returns whether boot-time auto-DHCP is enabled.
#[allow(dead_code)]
pub fn apply_persisted_net_prefs() -> bool {
    let p = crate::prefs::get();
    let (custom_dns, auto_dhcp) = resolve_net_prefs_action(&p);
    if let Some((dns_ip, dns_port)) = custom_dns {
        set_dns(dns_ip, dns_port);
        serial_println!(
            "[wmos] net prefs applied dns={}.{}.{}.{}:{} auto_dhcp={}",
            dns_ip[0],
            dns_ip[1],
            dns_ip[2],
            dns_ip[3],
            dns_port,
            auto_dhcp
        );
    }
    auto_dhcp
}

fn is_local_hostname_match(host_clean: &str, configured_hostname: &str) -> bool {
    let cfg_host = configured_hostname.trim().trim_end_matches('.');
    host_clean.eq_ignore_ascii_case("wmos-mac")
        || (!cfg_host.is_empty() && host_clean.eq_ignore_ascii_case(cfg_host))
}

fn is_local_self_hostname(host_clean: &str) -> bool {
    let configured = crate::prefs::get().hostname;
    is_local_hostname_match(host_clean, &configured)
}

/// Drains up to 16 received Ethernet frames and handles ARP, ICMP, and UDP traffic.
pub fn poll() {
    if !is_up() {
        return;
    }

    let mut rx_buf = [0u8; 2048];
    for _ in 0..16 {
        let Some(len) = nic::poll_recv(&mut rx_buf) else {
            break;
        };
        handle_non_tcp_frame(&rx_buf[..len]);
    }
}

fn send_dhcp_packet(options: &[u8]) -> Result<(), &'static str> {
    let mac = local_mac();
    let bootp_len = 240 + options.len();
    let pkt_len = bootp_len.max(300);
    let udp_len = 8 + pkt_len;
    let mut udp_pkt = [0u8; 512];

    udp_pkt[0..2].copy_from_slice(&68u16.to_be_bytes());
    udp_pkt[2..4].copy_from_slice(&67u16.to_be_bytes());
    udp_pkt[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    udp_pkt[6..8].copy_from_slice(&[0, 0]);

    let bootp = &mut udp_pkt[8..8 + pkt_len];
    bootp.fill(0);
    bootp[0] = 1; // BOOTREQUEST
    bootp[1] = 1; // Ethernet
    bootp[2] = 6; // MAC length
    bootp[4..8].copy_from_slice(&DHCP_XID.to_be_bytes());
    bootp[10..12].copy_from_slice(&0x8000u16.to_be_bytes()); // Broadcast flag
    bootp[28..34].copy_from_slice(&mac);
    bootp[236..240].copy_from_slice(&[99, 130, 83, 99]); // Magic cookie
    bootp[240..240 + options.len()].copy_from_slice(options);

    let csum = pseudo_header_checksum([0, 0, 0, 0], [255, 255, 255, 255], IP_PROTO_UDP, &udp_pkt[..udp_len]);
    let csum_bytes = if csum == 0 { [0xFF, 0xFF] } else { csum.to_be_bytes() };
    udp_pkt[6..8].copy_from_slice(&csum_bytes);

    send_ipv4_with_src(
        [0xFF; 6],
        [0, 0, 0, 0],
        [255, 255, 255, 255],
        IP_PROTO_UDP,
        &udp_pkt[..udp_len],
    )
}

fn wait_dhcp_reply(want_type: u8, wait_ticks: u64) -> Result<Option<DhcpReply>, &'static str> {
    let start = pit::ticks();
    let max_spins = wait_ticks.saturating_mul(2_000_000);
    let mut spins = 0u64;
    loop {
        poll();
        let taken = {
            let mut guard = IrqGuard::acquire(&NET);
            let st = guard.state_mut();
            match st.last_dhcp_reply.as_ref() {
                Some(r) if r.msg_type == want_type => st.last_dhcp_reply.take(),
                Some(r) if want_type == 5 && r.msg_type == 6 => {
                    st.last_dhcp_reply = None;
                    return Err("DHCP nak received");
                }
                _ => None,
            }
        };
        if let Some(msg) = taken {
            return Ok(Some(msg));
        }
        if pit::ticks().wrapping_sub(start) >= wait_ticks {
            return Ok(None);
        }
        spins = spins.saturating_add(1);
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        if (rflags & 0x200) == 0 && spins >= max_spins {
            return Ok(None);
        }
        wait_step();
    }
}

/// Acquires an IPv4 lease via `DHCPDISCOVER`/`DHCPOFFER`/`DHCPREQUEST`/`DHCPACK` with retries,
/// Option 55 parameter request list in both stages, partial-ACK merging, and Gratuitous ARP.
pub fn dhcp_acquire_ex(attempts: usize, wait_ticks_per_try: u64) -> Result<NetConfig, &'static str> {
    if !is_up() {
        return Err("Network interface is down");
    }

    let tries = attempts.max(1);
    let wait_ticks = wait_ticks_per_try.max(10);
    let discover_opts = [53u8, 1, 1, 55, 4, 1, 3, 6, 15, 255];

    let mut offer: Option<DhcpReply> = None;
    for _ in 0..tries {
        {
            let mut guard = IrqGuard::acquire(&NET);
            guard.state_mut().last_dhcp_reply = None;
        }
        send_dhcp_packet(&discover_opts)?;
        if let Some(off) = wait_dhcp_reply(2, wait_ticks)? {
            offer = Some(off);
            break;
        }
    }
    let offer = offer.ok_or("DHCP offer timed out")?;

    let mut req_opts = [0u8; 24];
    let mut rlen = 0usize;
    req_opts[rlen..rlen + 3].copy_from_slice(&[53, 1, 3]);
    rlen += 3;
    req_opts[rlen..rlen + 2].copy_from_slice(&[50, 4]);
    rlen += 2;
    req_opts[rlen..rlen + 4].copy_from_slice(&offer.yiaddr);
    rlen += 4;
    if offer.server_id != [0; 4] {
        req_opts[rlen..rlen + 2].copy_from_slice(&[54, 4]);
        rlen += 2;
        req_opts[rlen..rlen + 4].copy_from_slice(&offer.server_id);
        rlen += 4;
    }
    req_opts[rlen..rlen + 6].copy_from_slice(&[55, 4, 1, 3, 6, 15]);
    rlen += 6;
    req_opts[rlen] = 255;
    rlen += 1;

    let mut ack: Option<DhcpReply> = None;
    for _ in 0..2 {
        {
            let mut guard = IrqGuard::acquire(&NET);
            guard.state_mut().last_dhcp_reply = None;
        }
        send_dhcp_packet(&req_opts[..rlen])?;
        if let Some(ack_msg) = wait_dhcp_reply(5, wait_ticks)? {
            ack = Some(ack_msg);
            break;
        }
    }
    let ack = ack.ok_or("DHCP ack timed out")?;

    let (ip, netmask, gateway, dns) = merge_dhcp_lease(&offer, &ack);
    set_config(ip, netmask, gateway);
    set_dns(dns, 53);
    {
        let mut guard = IrqGuard::acquire(&NET);
        guard.state_mut().dhcp_bound = true;
    }
    // Announce our bound IP via Gratuitous ARP and warm the gateway MAC entry.
    let _ = send_arp_packet([0xFF; 6], 1, [0; 6], ip);
    if gateway != [0; 4] {
        let _ = send_arp_packet([0xFF; 6], 1, [0; 6], gateway);
    }
    Ok(config())
}

/// Acquires an IPv4 lease via DHCPDISCOVER/DHCPOFFER/DHCPREQUEST/DHCPACK and applies it.
pub fn dhcp_acquire() -> Result<NetConfig, &'static str> {
    dhcp_acquire_ex(2, 120)
}

/// Fast boot-time DHCP acquisition (`2` attempts × `80` ticks = max `1.6s` offline).
pub fn dhcp_acquire_boot() -> Result<NetConfig, &'static str> {
    dhcp_acquire_ex(2, 80)
}

/// Sends an ICMP Echo Request to `target_ip` and waits for the matching reply, returning RTT in ms.
pub fn ping(target_ip: [u8; 4], seq: u16) -> Result<u64, &'static str> {
    if !is_up() {
        return Err("Network interface is down");
    }

    let dst_mac = resolve_next_hop_mac(target_ip)?;

    {
        let mut guard = IrqGuard::acquire(&NET);
        guard.state_mut().last_ping_reply = None;
    }

    let mut icmp = [0u8; 24];
    icmp[0] = 8;
    icmp[1] = 0;
    icmp[4..6].copy_from_slice(&ICMP_ECHO_ID.to_be_bytes());
    icmp[6..8].copy_from_slice(&seq.to_be_bytes());
    icmp[8..24].copy_from_slice(b"wmos-v5.0-probe!");
    let csum = rfc1071_checksum(&icmp);
    icmp[2..4].copy_from_slice(&csum.to_be_bytes());

    let start_tick = pit::ticks();
    send_ipv4_packet(dst_mac, target_ip, IP_PROTO_ICMP, &icmp)?;

    loop {
        poll();
        let matched = {
            let mut guard = IrqGuard::acquire(&NET);
            let st = guard.state_mut();
            if st.last_ping_reply == Some((target_ip, ICMP_ECHO_ID, seq)) {
                st.last_ping_reply = None;
                true
            } else {
                false
            }
        };
        if matched {
            let elapsed_ticks = pit::ticks().wrapping_sub(start_tick);
            let rtt_ms = (elapsed_ticks.max(1) * 1000) / pit::HZ;
            return Ok(rtt_ms);
        }
        if pit::ticks().wrapping_sub(start_tick) >= 150 {
            return Err("ICMP ping timed out");
        }
        wait_step();
    }
}

fn send_udp_resolved(
    dst_mac: [u8; 6],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Result<(), &'static str> {
    if payload.len() > 1472 {
        return Err("UDP payload exceeds IPv4 MTU");
    }

    let src_ip = config().ip;
    let udp_len = 8 + payload.len();
    let mut udp_pkt = [0u8; 1480];
    udp_pkt[0..2].copy_from_slice(&src_port.to_be_bytes());
    udp_pkt[2..4].copy_from_slice(&dst_port.to_be_bytes());
    udp_pkt[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    udp_pkt[6..8].copy_from_slice(&[0, 0]);
    udp_pkt[8..udp_len].copy_from_slice(payload);

    let csum = pseudo_header_checksum(src_ip, dst_ip, IP_PROTO_UDP, &udp_pkt[..udp_len]);
    let csum_bytes = if csum == 0 { [0xFF, 0xFF] } else { csum.to_be_bytes() };
    udp_pkt[6..8].copy_from_slice(&csum_bytes);

    send_ipv4_packet(dst_mac, dst_ip, IP_PROTO_UDP, &udp_pkt[..udp_len])
}

/// Sends a UDP datagram over IPv4 to `dst_ip:dst_port`.
pub fn send_udp(
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Result<(), &'static str> {
    if !is_up() {
        return Err("Network interface is down");
    }
    let dst_mac = resolve_next_hop_mac(dst_ip)?;
    send_udp_resolved(dst_mac, dst_ip, src_port, dst_port, payload)
}

/// Sends a UDP datagram from an ephemeral port (`40000..=49999`) and awaits one reply.
pub fn udp_exchange(
    dst_ip: [u8; 4],
    dst_port: u16,
    payload: &[u8],
    timeout_ticks: u64,
) -> Result<Vec<u8>, &'static str> {
    if !is_up() {
        return Err("Network interface is down");
    }
    let dst_mac = resolve_next_hop_mac(dst_ip)?;
    let src_port = 40000 + (EPHEMERAL_UDP.fetch_add(1, Ordering::Relaxed) % 10000);

    {
        let mut guard = IrqGuard::acquire(&NET);
        let st = guard.state_mut();
        st.pending_udp_port = Some(src_port);
        st.last_udp_reply = None;
    }

    if let Err(e) = send_udp_resolved(dst_mac, dst_ip, src_port, dst_port, payload) {
        let mut guard = IrqGuard::acquire(&NET);
        guard.state_mut().pending_udp_port = None;
        return Err(e);
    }

    let start = pit::ticks();
    loop {
        poll();
        let reply = {
            let mut guard = IrqGuard::acquire(&NET);
            let st = guard.state_mut();
            match st.last_udp_reply.take() {
                Some((p, data)) if p == src_port => {
                    st.pending_udp_port = None;
                    Some(data)
                }
                other => {
                    st.last_udp_reply = other;
                    None
                }
            }
        };
        if let Some(data) = reply {
            return Ok(data);
        }
        if pit::ticks().wrapping_sub(start) >= timeout_ticks {
            let mut guard = IrqGuard::acquire(&NET);
            guard.state_mut().pending_udp_port = None;
            return Err("UDP exchange timed out");
        }
        wait_step();
    }
}

/// Parses a dotted-quad IPv4 address string such as `"10.0.2.2"`.
pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let trimmed = s.trim();
    let mut parts = trimmed.split('.');
    let mut out = [0u8; 4];

    for slot in &mut out {
        let seg = parts.next()?;
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = seg.parse::<u8>().ok()?;
    }

    if parts.next().is_some() {
        return None;
    }

    Some(out)
}

fn skip_dns_name(buf: &[u8], mut pos: usize) -> Option<usize> {
    for _ in 0..64 {
        if pos >= buf.len() {
            return None;
        }
        let len = buf[pos];
        if len == 0 {
            return Some(pos + 1);
        }
        if (len & 0xC0) == 0xC0 {
            if pos + 2 > buf.len() {
                return None;
            }
            return Some(pos + 2);
        }
        if (len & 0xC0) != 0 {
            return None;
        }
        pos += 1 + (len as usize);
    }
    None
}

/// Resolves an IPv4 `A` record via RFC-1035 UDP DNS against a specific `dns_ip:dns_port`.
pub fn dns_resolve_via(
    host: &str,
    dns_ip: [u8; 4],
    dns_port: u16,
) -> Result<[u8; 4], &'static str> {
    let host_clean = host.trim().trim_end_matches('.');
    if host_clean.is_empty() || host_clean.len() > 253 {
        return Err("Invalid hostname");
    }
    if let Some(ip) = parse_ipv4(host_clean) {
        return Ok(ip);
    }
    if host_clean.eq_ignore_ascii_case("localhost") {
        return Ok([127, 0, 0, 1]);
    }
    if is_local_self_hostname(host_clean) {
        return Ok(config().ip);
    }

    let tx_id: u16 = 0x574D ^ ((pit::ticks() as u16) & 0x0FFF) ^ (EPHEMERAL_UDP.load(Ordering::Relaxed) & 0x00FF);
    let mut query = Vec::with_capacity(64);
    query.extend_from_slice(&tx_id.to_be_bytes());
    query.extend_from_slice(&0x0100u16.to_be_bytes());
    query.extend_from_slice(&1u16.to_be_bytes());
    query.extend_from_slice(&0u16.to_be_bytes());
    query.extend_from_slice(&0u16.to_be_bytes());
    query.extend_from_slice(&0u16.to_be_bytes());

    for label in host_clean.split('.') {
        let lb = label.as_bytes();
        if lb.is_empty() || lb.len() > 63 {
            return Err("Invalid DNS label");
        }
        query.push(lb.len() as u8);
        query.extend_from_slice(lb);
    }
    query.push(0);
    query.extend_from_slice(&1u16.to_be_bytes());
    query.extend_from_slice(&1u16.to_be_bytes());

    let resp = udp_exchange(dns_ip, dns_port, &query, 120)?;
    if resp.len() < 12 {
        return Err("Truncated DNS response");
    }
    let resp_id = u16::from_be_bytes([resp[0], resp[1]]);
    if resp_id != tx_id || (resp[2] & 0x80) == 0 {
        return Err("Invalid DNS response header");
    }
    if (resp[3] & 0x0F) != 0 {
        return Err("DNS domain not found (NXDOMAIN/error)");
    }

    let qdcount = u16::from_be_bytes([resp[4], resp[5]]) as usize;
    let ancount = u16::from_be_bytes([resp[6], resp[7]]) as usize;
    let mut pos = 12usize;

    for _ in 0..qdcount {
        pos = skip_dns_name(&resp, pos).ok_or("Malformed DNS question name")?;
        if pos + 4 > resp.len() {
            return Err("Truncated DNS question");
        }
        pos += 4;
    }

    for _ in 0..ancount {
        pos = skip_dns_name(&resp, pos).ok_or("Malformed DNS answer name")?;
        if pos + 10 > resp.len() {
            return Err("Truncated DNS answer");
        }
        let rtype = u16::from_be_bytes([resp[pos], resp[pos + 1]]);
        let rclass = u16::from_be_bytes([resp[pos + 2], resp[pos + 3]]);
        let rdlength = u16::from_be_bytes([resp[pos + 8], resp[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlength > resp.len() {
            return Err("Truncated DNS RDATA");
        }
        if rtype == 1 && rclass == 1 && rdlength == 4 {
            return Ok([resp[pos], resp[pos + 1], resp[pos + 2], resp[pos + 3]]);
        }
        pos += rdlength;
    }

    Err("No IPv4 A record in DNS response")
}

/// Resolves a hostname using the configured DNS server with automatic fallback
/// (`10.0.2.3`, `223.5.5.5`, `1.1.1.1`, `8.8.8.8`) and one self-healing DHCP retry if unbound.
pub fn dns_resolve(host: &str) -> Result<[u8; 4], &'static str> {
    let host_clean = host.trim().trim_end_matches('.');
    if let Some(ip) = parse_ipv4(host_clean) {
        return Ok(ip);
    }
    if host_clean.eq_ignore_ascii_case("localhost") {
        return Ok([127, 0, 0, 1]);
    }
    if is_local_self_hostname(host_clean) {
        return Ok(config().ip);
    }

    let cfg = config();
    let candidates: [([u8; 4], u16); 5] = [
        (cfg.dns, cfg.dns_port),
        ([10, 0, 2, 3], 53),
        ([223, 5, 5, 5], 53),
        ([1, 1, 1, 1], 53),
        ([8, 8, 8, 8], 53),
    ];

    let mut last_err = "DNS lookup failed";
    for (idx, &(srv_ip, srv_port)) in candidates.iter().enumerate() {
        if srv_ip == [0; 4] || srv_port == 0 {
            continue;
        }
        if candidates[..idx].iter().any(|&(p_ip, p_port)| p_ip == srv_ip && p_port == srv_port) {
            continue;
        }
        match dns_resolve_via(host_clean, srv_ip, srv_port) {
            Ok(ip) => return Ok(ip),
            Err(e) => last_err = e,
        }
    }

    if is_up() && !is_dhcp_bound() {
        if let Ok(new_cfg) = dhcp_acquire_boot() {
            if new_cfg.dns != [0; 4] && new_cfg.dns_port != 0 {
                return dns_resolve_via(host_clean, new_cfg.dns, new_cfg.dns_port);
            }
        }
    }
    Err(last_err)
}

/// Extracts a clean hostname from a domain, URL (`http://...`), or IPv4 string and resolves it.
/// Returns `(clean_host, ipv4, resolved_via_dns)`.
pub fn resolve_host(raw: &str) -> Result<(String, [u8; 4], bool), &'static str> {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("telnet://"))
        .unwrap_or(trimmed);
    let authority = without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .split('?')
        .next()
        .unwrap_or(without_scheme);
    let host = authority.split(':').next().unwrap_or(authority).trim();
    if host.is_empty() {
        return Err("Empty host or IP address");
    }
    if let Some(ip) = parse_ipv4(host) {
        return Ok((String::from(host), ip, false));
    }
    let ip = dns_resolve(host)?;
    Ok((String::from(host), ip, true))
}

/// Verifies `v86.0.0` custom `prefs.hostname` self-resolution helper and `auto_dhcp` toggle reflection.
#[allow(dead_code)]
pub fn net_prefs_v66_selftest() -> bool {
    let cur_prefs = crate::prefs::get();
    let expected_ip = config().ip;
    let live_self_ok = dns_resolve("wmos-mac") == Ok(expected_ip)
        && dns_resolve(&cur_prefs.hostname) == Ok(expected_ip)
        && dns_resolve_via(&cur_prefs.hostname, [0, 0, 0, 0], 53) == Ok(expected_ip);

    let custom_off = crate::prefs::SystemPrefs::from_cfg_text(
        "hostname=wmos-studio\ndns_ip=1.1.1.1\ndns_port=5353\nauto_dhcp=false\n",
    );
    let custom_on = crate::prefs::SystemPrefs::from_cfg_text(
        "hostname=wmos-lab\ndns_ip=0.0.0.0\ndns_port=53\nauto_dhcp=true\n",
    );

    let hostname_dns_ok = live_self_ok
        && is_local_hostname_match("wmos-mac", &custom_off.hostname)
        && is_local_hostname_match("WMOS-MAC", &custom_off.hostname)
        && is_local_hostname_match("wmos-studio", &custom_off.hostname)
        && is_local_hostname_match("WMOS-STUDIO", &custom_off.hostname)
        && !is_local_hostname_match("example.com", &custom_off.hostname)
        && !is_local_hostname_match("", &custom_off.hostname);

    let (dns_off, dhcp_off) = resolve_net_prefs_action(&custom_off);
    let (dns_on, dhcp_on) = resolve_net_prefs_action(&custom_on);
    let (_, dhcp_cur) = resolve_net_prefs_action(&cur_prefs);
    let auto_dhcp_flag_ok = dns_off == Some(([1, 1, 1, 1], 5353))
        && !dhcp_off
        && dns_on.is_none()
        && dhcp_on
        && dhcp_cur == cur_prefs.auto_dhcp;

    let ok = hostname_dns_ok && auto_dhcp_flag_ok;
    if ok {
        serial_println!(
            "[wmos] net_prefs_v66 selftest ok hostname_dns=ok auto_dhcp_flag=ok"
        );
    } else {
        serial_println!(
            "[wmos] net_prefs_v66 selftest fail hostname_dns={} auto_dhcp_flag={}",
            hostname_dns_ok,
            auto_dhcp_flag_ok
        );
    }
    ok
}
