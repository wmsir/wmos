//! TCG PC Client TPM 2.0 TIS/CRB MMIO driver with seamless software vTPM SHA-256 PCR bank
//! and RFC 8032 Ed25519 remote attestation quotes (`drivers/tpm2.rs`).
//!
//! Probes hardware TPM 2.0 silicon/swtpm at physical `0xFED4_0000` (Locality 0) over uncached MMIO,
//! executes big-endian TCG TPM 2.0 commands (`TPM2_Startup`, `TPM2_GetRandom`, `TPM2_PCR_Read`,
//! `TPM2_PCR_Extend`), and falls back cleanly to an in-kernel 24-PCR SHA-256 vTPM when QEMU or
//! host hardware does not expose a physical TPM device.

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::crypto::{self, ed25519, sha256};
use crate::mem::vmm;

/// Number of SHA-256 Platform Configuration Registers (`PCR[0..23]`).
#[allow(dead_code)]
pub const PCR_COUNT: usize = 24;

/// Standard TCG PC Client TPM 2.0 Locality 0 MMIO physical base address.
#[allow(dead_code)]
pub const TPM_TIS_PHYS_BASE: u64 = 0xFED4_0000;

const TPM_MMIO_VIRT: u64 = 0xFFFF_B00B_0000_0000;

// TIS Locality 0 register offsets
const TPM_ACCESS_0: u64 = 0x0000;
const TPM_INTF_CAPABILITY: u64 = 0x0014;
const TPM_STS_0: u64 = 0x0018;
const TPM_DATA_FIFO_0: u64 = 0x0024;
const TPM_INTERFACE_ID_0: u64 = 0x0030;
const TPM_DID_VID_0: u64 = 0x0F00;

// CRB Locality 0 register offsets
const TPM_CRB_LOC_STATE: u64 = 0x0000;
const TPM_CRB_LOC_CTRL: u64 = 0x0008;
const TPM_CRB_CTRL_REQ: u64 = 0x0040;
const TPM_CRB_CTRL_START: u64 = 0x004C;
const TPM_CRB_CTRL_CMD_SIZE: u64 = 0x0058;
const TPM_CRB_CTRL_CMD_LADDR: u64 = 0x005C;
const TPM_CRB_CTRL_CMD_HADDR: u64 = 0x0060;
const TPM_CRB_CTRL_RSP_SIZE: u64 = 0x0064;
const TPM_CRB_CTRL_RSP_ADDR: u64 = 0x0068;
const TPM_CRB_DATA_BUFFER: u64 = 0x0080;
const TPM_CRB_DATA_LEN: usize = 0x0E80;

// TIS ACCESS & STS bit masks
const ACCESS_VALID: u8 = 0x80;
const ACCESS_ACTIVE_LOCALITY: u8 = 0x20;
const ACCESS_REQUEST_USE: u8 = 0x02;

const STS_VALID: u8 = 0x80;
const STS_COMMAND_READY: u8 = 0x40;
const STS_TPM_GO: u8 = 0x20;
const STS_DATA_AVAIL: u8 = 0x10;
const STS_EXPECT: u8 = 0x08;

// TCG TPM 2.0 command tags, command codes, handles, and response codes (big-endian on wire)
#[allow(dead_code)]
pub const TPM_ST_NO_SESSIONS: u16 = 0x8001;
#[allow(dead_code)]
pub const TPM_ST_SESSIONS: u16 = 0x8002;
#[allow(dead_code)]
pub const TPM_CC_STARTUP: u32 = 0x0000_0144;
#[allow(dead_code)]
pub const TPM_CC_GET_RANDOM: u32 = 0x0000_017B;
#[allow(dead_code)]
pub const TPM_CC_PCR_READ: u32 = 0x0000_017E;
#[allow(dead_code)]
pub const TPM_CC_PCR_EXTEND: u32 = 0x0000_0182;

const TPM_SU_CLEAR: u16 = 0x0000;
const TPM_ALG_SHA256: u16 = 0x000B;
const TPM_RS_PW: u32 = 0x4000_0009;
const TPM_RC_SUCCESS: u32 = 0x0000_0000;
const TPM_RC_INITIALIZE: u32 = 0x0000_0100;

const POLL_LIMIT: u32 = 200_000;
const MAX_EVENT_LOG: usize = 64;
const QUOTE_DOMAIN_TAG: &[u8; 16] = b"WMOS-TPM2-QUOTE1";

/// Current TPM 2.0 hardware/vTPM status snapshot.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub struct TpmStatus {
    pub initialized: bool,
    pub hw_present: bool,
    pub backend: &'static str,
    pub vendor_did_vid: u32,
    pub intf_capability: u32,
    pub pcr_count: usize,
    pub extend_count: u64,
    pub ak_pub: [u8; 32],
}

/// RFC 8032 Ed25519-signed TPM 2.0 PCR Quote attestation payload.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub struct TpmQuote {
    pub pcr_mask: u32,
    pub nonce: [u8; 16],
    pub pcr_digest: [u8; 32],
    pub signature: [u8; 64],
    pub ak_pub: [u8; 32],
}

/// Measured-boot PCR extension log entry.
#[allow(dead_code)]
#[derive(Clone)]
pub struct TpmEventLogEntry {
    pub pcr: u8,
    pub event: String,
    pub digest: [u8; 32],
}

#[derive(Clone, Copy)]
enum HwTransport {
    None,
    TisFifo,
    Crb,
}

struct TpmState {
    initialized: bool,
    transport: HwTransport,
    vendor_did_vid: u32,
    intf_capability: u32,
    pcrs: [[u8; 32]; PCR_COUNT],
    extend_count: u64,
    ak_seed: [u8; 32],
    ak_pub: [u8; 32],
    events: Vec<TpmEventLogEntry>,
}

impl TpmState {
    fn snapshot(&self) -> TpmStatus {
        let hw_present = !matches!(self.transport, HwTransport::None);
        TpmStatus {
            initialized: self.initialized,
            hw_present,
            backend: if hw_present { "hw-tis" } else { "vtpm-sha256" },
            vendor_did_vid: self.vendor_did_vid,
            intf_capability: self.intf_capability,
            pcr_count: PCR_COUNT,
            extend_count: self.extend_count,
            ak_pub: self.ak_pub,
        }
    }
}

struct TpmLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<TpmState>>,
}

unsafe impl Sync for TpmLock {}

static TPM: TpmLock = TpmLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct TpmGuard<'a> {
    lock: &'a TpmLock,
    saved_if: bool,
}

impl<'a> TpmGuard<'a> {
    fn acquire(lock: &'a TpmLock) -> Self {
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

    fn state_mut(&mut self) -> &mut TpmState {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(|| {
            let ak_seed = derive_ak_seed(None);
            let ak_pub = ed25519::public_key(&ak_seed);
            TpmState {
                initialized: false,
                transport: HwTransport::None,
                vendor_did_vid: 0,
                intf_capability: 0,
                pcrs: [[0u8; 32]; PCR_COUNT],
                extend_count: 0,
                ak_seed,
                ak_pub,
                events: Vec::new(),
            }
        })
    }
}

impl Drop for TpmGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

#[inline]
unsafe fn mmio_read_u8(off: u64) -> u8 {
    unsafe { read_volatile((TPM_MMIO_VIRT + off) as *const u8) }
}

#[inline]
unsafe fn mmio_write_u8(off: u64, val: u8) {
    unsafe { write_volatile((TPM_MMIO_VIRT + off) as *mut u8, val) }
}

#[inline]
unsafe fn mmio_read_u32(off: u64) -> u32 {
    unsafe { read_volatile((TPM_MMIO_VIRT + off) as *const u32) }
}

#[inline]
unsafe fn mmio_write_u32(off: u64, val: u32) {
    unsafe { write_volatile((TPM_MMIO_VIRT + off) as *mut u32, val) }
}

fn derive_ak_seed(hw_entropy: Option<&[u8]>) -> [u8; 32] {
    let mut rng = [0u8; 32];
    crypto::csprng_fill(&mut rng);
    let mut h = sha256::Sha256::new();
    h.update(b"WMOS-TPM2-AK-v42");
    h.update(&rng);
    h.update(&cpu::rdtsc().to_le_bytes());
    if let Some(extra) = hw_entropy {
        h.update(extra);
    }
    h.finalize()
}

fn ensure_mmio_mapped() -> bool {
    if vmm::hhdm_offset() == 0 {
        return false;
    }
    if vmm::translate(TPM_MMIO_VIRT).is_some() {
        return true;
    }
    let mut flags = vmm::PRESENT | vmm::WRITABLE | vmm::CACHE_DISABLE | vmm::WRITE_THROUGH;
    if cpu::nx_enabled() {
        flags |= vmm::NO_EXECUTE;
    }
    vmm::map_page(TPM_MMIO_VIRT, TPM_TIS_PHYS_BASE, flags).is_ok()
}

fn tis_wait_burst() -> Option<usize> {
    for _ in 0..POLL_LIMIT {
        let sts = unsafe { mmio_read_u32(TPM_STS_0) };
        let burst = ((sts >> 8) & 0xFFFF) as usize;
        if burst > 0 {
            return Some(burst);
        }
        core::hint::spin_loop();
    }
    None
}

fn tis_request_locality0() -> bool {
    unsafe { mmio_write_u8(TPM_ACCESS_0, ACCESS_REQUEST_USE) };
    for _ in 0..POLL_LIMIT {
        let acc = unsafe { mmio_read_u8(TPM_ACCESS_0) };
        if (acc & (ACCESS_VALID | ACCESS_ACTIVE_LOCALITY))
            == (ACCESS_VALID | ACCESS_ACTIVE_LOCALITY)
        {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

fn tis_release_locality0() {
    unsafe { mmio_write_u8(TPM_ACCESS_0, ACCESS_ACTIVE_LOCALITY) };
}

fn tis_transmit(cmd: &[u8], rsp: &mut [u8]) -> Result<usize, &'static str> {
    if cmd.len() < 10 || rsp.len() < 10 {
        return Err("TPM command or response buffer too small");
    }
    if !tis_request_locality0() {
        return Err("TPM TIS locality 0 request timed out");
    }

    let result = (|| -> Result<usize, &'static str> {
        unsafe { mmio_write_u8(TPM_STS_0, STS_COMMAND_READY) };
        let mut ready = false;
        for _ in 0..POLL_LIMIT {
            if (unsafe { mmio_read_u8(TPM_STS_0) } & STS_COMMAND_READY) != 0 {
                ready = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !ready {
            return Err("TPM TIS commandReady timed out");
        }

        // Write all command bytes except the final byte while honoring FIFO burstCount.
        let mut sent = 0usize;
        while sent + 1 < cmd.len() {
            let burst = tis_wait_burst().ok_or("TPM TIS TX burstCount timed out")?;
            let chunk = burst.min(cmd.len() - 1 - sent);
            for _ in 0..chunk {
                unsafe { mmio_write_u8(TPM_DATA_FIFO_0, cmd[sent]) };
                sent += 1;
            }
        }

        // Write final command byte and verify TPM clears sts.expect.
        let _ = tis_wait_burst().ok_or("TPM TIS final byte burstCount timed out")?;
        unsafe { mmio_write_u8(TPM_DATA_FIFO_0, cmd[cmd.len() - 1]) };

        let mut expect_cleared = false;
        for _ in 0..POLL_LIMIT {
            let sts = unsafe { mmio_read_u8(TPM_STS_0) };
            if (sts & STS_VALID) != 0 {
                expect_cleared = (sts & STS_EXPECT) == 0;
                break;
            }
            core::hint::spin_loop();
        }
        if !expect_cleared {
            return Err("TPM TIS rejected command frame length");
        }

        // Execute command and wait for response data availability.
        unsafe { mmio_write_u8(TPM_STS_0, STS_TPM_GO) };
        let mut avail = false;
        for _ in 0..POLL_LIMIT {
            let sts = unsafe { mmio_read_u8(TPM_STS_0) };
            if (sts & (STS_VALID | STS_DATA_AVAIL)) == (STS_VALID | STS_DATA_AVAIL) {
                avail = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !avail {
            return Err("TPM TIS response timed out");
        }

        // Read 10-byte TPM 2.0 response header.
        let mut recvd = 0usize;
        while recvd < 10 {
            let burst = tis_wait_burst().ok_or("TPM TIS RX header burstCount timed out")?;
            let chunk = burst.min(10 - recvd);
            for _ in 0..chunk {
                rsp[recvd] = unsafe { mmio_read_u8(TPM_DATA_FIFO_0) };
                recvd += 1;
            }
        }

        let rsp_size = u32::from_be_bytes([rsp[2], rsp[3], rsp[4], rsp[5]]) as usize;
        if rsp_size < 10 || rsp_size > rsp.len() {
            return Err("TPM TIS response size out of bounds");
        }

        while recvd < rsp_size {
            let burst = tis_wait_burst().ok_or("TPM TIS RX body burstCount timed out")?;
            let chunk = burst.min(rsp_size - recvd);
            for _ in 0..chunk {
                rsp[recvd] = unsafe { mmio_read_u8(TPM_DATA_FIFO_0) };
                recvd += 1;
            }
        }

        unsafe { mmio_write_u8(TPM_STS_0, STS_COMMAND_READY) };
        Ok(rsp_size)
    })();

    tis_release_locality0();
    result
}

fn crb_transmit(cmd: &[u8], rsp: &mut [u8]) -> Result<usize, &'static str> {
    if cmd.len() < 10 || cmd.len() > TPM_CRB_DATA_LEN || rsp.len() < 10 {
        return Err("TPM CRB buffer length invalid");
    }

    // Request Locality 0 access.
    unsafe { mmio_write_u32(TPM_CRB_LOC_CTRL, 0x01) };
    let mut loc_ok = false;
    for _ in 0..POLL_LIMIT {
        let state = unsafe { mmio_read_u32(TPM_CRB_LOC_STATE) };
        if (state & 0x82) == 0x82 {
            loc_ok = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !loc_ok {
        return Err("TPM CRB locality 0 request timed out");
    }

    let result = (|| -> Result<usize, &'static str> {
        // Transition from Idle to Ready via CRB_CTRL_REQ.cmdReady.
        unsafe { mmio_write_u32(TPM_CRB_CTRL_REQ, 0x01) };
        let mut ready = false;
        for _ in 0..POLL_LIMIT {
            if (unsafe { mmio_read_u32(TPM_CRB_CTRL_REQ) } & 0x01) == 0 {
                ready = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !ready {
            return Err("TPM CRB cmdReady timed out");
        }

        // Ensure command/response buffer registers point to Locality 0 data buffer.
        let buf_phys = TPM_TIS_PHYS_BASE + TPM_CRB_DATA_BUFFER;
        if unsafe { mmio_read_u32(TPM_CRB_CTRL_CMD_LADDR) } == 0 {
            unsafe {
                mmio_write_u32(TPM_CRB_CTRL_CMD_LADDR, buf_phys as u32);
                mmio_write_u32(TPM_CRB_CTRL_CMD_HADDR, (buf_phys >> 32) as u32);
                mmio_write_u32(TPM_CRB_CTRL_CMD_SIZE, TPM_CRB_DATA_LEN as u32);
                mmio_write_u32(TPM_CRB_CTRL_RSP_SIZE, TPM_CRB_DATA_LEN as u32);
                mmio_write_u32(TPM_CRB_CTRL_RSP_ADDR, buf_phys as u32);
                mmio_write_u32(TPM_CRB_CTRL_RSP_ADDR + 4, (buf_phys >> 32) as u32);
            }
        }

        for (i, &b) in cmd.iter().enumerate() {
            unsafe { mmio_write_u8(TPM_CRB_DATA_BUFFER + i as u64, b) };
        }

        unsafe { mmio_write_u32(TPM_CRB_CTRL_START, 0x01) };
        let mut done = false;
        for _ in 0..POLL_LIMIT {
            if (unsafe { mmio_read_u32(TPM_CRB_CTRL_START) } & 0x01) == 0 {
                done = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !done {
            return Err("TPM CRB command execution timed out");
        }

        for i in 0..10 {
            rsp[i] = unsafe { mmio_read_u8(TPM_CRB_DATA_BUFFER + i as u64) };
        }
        let rsp_size = u32::from_be_bytes([rsp[2], rsp[3], rsp[4], rsp[5]]) as usize;
        if rsp_size < 10 || rsp_size > rsp.len() || rsp_size > TPM_CRB_DATA_LEN {
            return Err("TPM CRB response size out of bounds");
        }
        for i in 10..rsp_size {
            rsp[i] = unsafe { mmio_read_u8(TPM_CRB_DATA_BUFFER + i as u64) };
        }

        unsafe { mmio_write_u32(TPM_CRB_CTRL_REQ, 0x02) };
        Ok(rsp_size)
    })();

    unsafe { mmio_write_u32(TPM_CRB_LOC_CTRL, 0x02) };
    result
}

fn hw_transmit(transport: HwTransport, cmd: &[u8], rsp: &mut [u8]) -> Result<usize, &'static str> {
    match transport {
        HwTransport::TisFifo => tis_transmit(cmd, rsp),
        HwTransport::Crb => crb_transmit(cmd, rsp),
        HwTransport::None => Err("No hardware TPM transport active"),
    }
}

fn parse_response_code(rsp: &[u8], len: usize) -> Result<u32, &'static str> {
    if len < 10 {
        return Err("Truncated TPM 2.0 response");
    }
    Ok(u32::from_be_bytes([rsp[6], rsp[7], rsp[8], rsp[9]]))
}

fn hw_startup(transport: HwTransport) -> bool {
    let mut cmd = [0u8; 12];
    cmd[0..2].copy_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
    cmd[2..6].copy_from_slice(&12u32.to_be_bytes());
    cmd[6..10].copy_from_slice(&TPM_CC_STARTUP.to_be_bytes());
    cmd[10..12].copy_from_slice(&TPM_SU_CLEAR.to_be_bytes());

    let mut rsp = [0u8; 32];
    let Ok(len) = hw_transmit(transport, &cmd, &mut rsp) else {
        return false;
    };
    matches!(
        parse_response_code(&rsp, len),
        Ok(TPM_RC_SUCCESS) | Ok(TPM_RC_INITIALIZE)
    )
}

fn hw_get_random(transport: HwTransport, dst: &mut [u8]) -> bool {
    let req = dst.len().min(32) as u16;
    if req == 0 {
        return true;
    }
    let mut cmd = [0u8; 12];
    cmd[0..2].copy_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
    cmd[2..6].copy_from_slice(&12u32.to_be_bytes());
    cmd[6..10].copy_from_slice(&TPM_CC_GET_RANDOM.to_be_bytes());
    cmd[10..12].copy_from_slice(&req.to_be_bytes());

    let mut rsp = [0u8; 64];
    let Ok(len) = hw_transmit(transport, &cmd, &mut rsp) else {
        return false;
    };
    if parse_response_code(&rsp, len) != Ok(TPM_RC_SUCCESS) || len < 12 {
        return false;
    }
    let out_len = u16::from_be_bytes([rsp[10], rsp[11]]) as usize;
    if out_len == 0 || 12 + out_len > len {
        return false;
    }
    let take = out_len.min(dst.len());
    dst[..take].copy_from_slice(&rsp[12..12 + take]);
    true
}

fn hw_pcr_read(transport: HwTransport, pcr: usize) -> Option<[u8; 32]> {
    if pcr >= PCR_COUNT {
        return None;
    }
    let mut cmd = [0u8; 20];
    cmd[0..2].copy_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
    cmd[2..6].copy_from_slice(&20u32.to_be_bytes());
    cmd[6..10].copy_from_slice(&TPM_CC_PCR_READ.to_be_bytes());
    // TPML_PCR_SELECTION: count=1, hash=SHA-256, sizeofSelect=3, pcrSelect[3]
    cmd[10..14].copy_from_slice(&1u32.to_be_bytes());
    cmd[14..16].copy_from_slice(&TPM_ALG_SHA256.to_be_bytes());
    cmd[16] = 3;
    cmd[17 + (pcr / 8)] = 1u8 << (pcr % 8);

    let mut rsp = [0u8; 128];
    let len = hw_transmit(transport, &cmd, &mut rsp).ok()?;
    if parse_response_code(&rsp, len) != Ok(TPM_RC_SUCCESS) || len < 30 {
        return None;
    }

    // Response layout:
    // [0..10] header
    // [10..14] pcrUpdateCounter
    // [14..18] TPML_PCR_SELECTION.count
    let sel_count = u32::from_be_bytes([rsp[14], rsp[15], rsp[16], rsp[17]]) as usize;
    let mut off = 18usize;
    for _ in 0..sel_count {
        if off + 3 > len {
            return None;
        }
        let sel_size = rsp[off + 2] as usize;
        off = off.checked_add(3 + sel_size)?;
    }
    if off + 6 > len {
        return None;
    }
    let digest_count = u32::from_be_bytes([rsp[off], rsp[off + 1], rsp[off + 2], rsp[off + 3]]);
    off += 4;
    if digest_count < 1 || off + 2 > len {
        return None;
    }
    let digest_len = u16::from_be_bytes([rsp[off], rsp[off + 1]]) as usize;
    off += 2;
    if digest_len != 32 || off + 32 > len {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&rsp[off..off + 32]);
    Some(out)
}

fn hw_pcr_extend(transport: HwTransport, pcr: usize, digest: &[u8; 32]) -> bool {
    if pcr >= PCR_COUNT {
        return false;
    }
    let mut cmd = [0u8; 65];
    cmd[0..2].copy_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
    cmd[2..6].copy_from_slice(&65u32.to_be_bytes());
    cmd[6..10].copy_from_slice(&TPM_CC_PCR_EXTEND.to_be_bytes());
    // pcrHandle
    cmd[10..14].copy_from_slice(&(pcr as u32).to_be_bytes());
    // authorizationSize = 9 bytes (empty TPM_RS_PW session)
    cmd[14..18].copy_from_slice(&9u32.to_be_bytes());
    cmd[18..22].copy_from_slice(&TPM_RS_PW.to_be_bytes());
    // nonceCaller size=0 (2B), sessionAttributes=0 (1B), hmac size=0 (2B) -> already zero
    // TPML_DIGEST_VALUES: count=1, hashAlg=SHA256, digest[32]
    cmd[27..31].copy_from_slice(&1u32.to_be_bytes());
    cmd[31..33].copy_from_slice(&TPM_ALG_SHA256.to_be_bytes());
    cmd[33..65].copy_from_slice(digest);

    let mut rsp = [0u8; 64];
    let Ok(len) = hw_transmit(transport, &cmd, &mut rsp) else {
        return false;
    };
    parse_response_code(&rsp, len) == Ok(TPM_RC_SUCCESS)
}

fn extend_sha256_chain(prev: &[u8; 32], data_hash: &[u8; 32]) -> [u8; 32] {
    let mut h = sha256::Sha256::new();
    h.update(prev);
    h.update(data_hash);
    h.finalize()
}

fn build_quote_message(pcr_mask: u32, nonce: &[u8; 16], pcr_digest: &[u8; 32]) -> [u8; 68] {
    let mut msg = [0u8; 68];
    msg[0..16].copy_from_slice(QUOTE_DOMAIN_TAG);
    msg[16..20].copy_from_slice(&pcr_mask.to_be_bytes());
    msg[20..36].copy_from_slice(nonce);
    msg[36..68].copy_from_slice(pcr_digest);
    msg
}

/// Probes hardware TPM 2.0 TIS/CRB MMIO at `0xFED4_0000`, initializes the PCR bank and Ed25519
/// Attestation Key, and falls back seamlessly to the software SHA-256 vTPM when no silicon exists.
#[allow(dead_code)]
pub fn init() -> TpmStatus {
    let mut probed_transport = HwTransport::None;
    let mut did_vid = 0u32;
    let mut intf_cap = 0u32;
    let mut hw_rand = [0u8; 32];
    let mut has_hw_rand = false;
    let mut hw_pcrs = [[0u8; 32]; PCR_COUNT];
    let mut hw_pcr_synced = [false; PCR_COUNT];

    if ensure_mmio_mapped() {
        did_vid = unsafe { mmio_read_u32(TPM_DID_VID_0) };
        intf_cap = unsafe { mmio_read_u32(TPM_INTF_CAPABILITY) };
        let intf_id = unsafe { mmio_read_u32(TPM_INTERFACE_ID_0) };

        if did_vid != 0xFFFF_FFFF && did_vid != 0x0000_0000 && intf_cap != 0xFFFF_FFFF {
            let candidate = if (intf_id & 0x0F) == 0x01 {
                HwTransport::Crb
            } else {
                HwTransport::TisFifo
            };
            if hw_startup(candidate) {
                probed_transport = candidate;
                has_hw_rand = hw_get_random(candidate, &mut hw_rand);
                for i in 0..PCR_COUNT {
                    if let Some(val) = hw_pcr_read(candidate, i) {
                        hw_pcrs[i] = val;
                        hw_pcr_synced[i] = true;
                    }
                }
            }
        }
    }

    let fresh_ak_seed = derive_ak_seed(if has_hw_rand { Some(&hw_rand) } else { None });
    let fresh_ak_pub = ed25519::public_key(&fresh_ak_seed);

    let mut g = TpmGuard::acquire(&TPM);
    let st = g.state_mut();
    if st.initialized {
        return st.snapshot();
    }

    st.initialized = true;
    st.transport = probed_transport;
    st.vendor_did_vid = did_vid;
    st.intf_capability = intf_cap;
    st.ak_seed = fresh_ak_seed;
    st.ak_pub = fresh_ak_pub;
    if !matches!(probed_transport, HwTransport::None) {
        for i in 0..PCR_COUNT {
            if hw_pcr_synced[i] {
                st.pcrs[i] = hw_pcrs[i];
            }
        }
    }
    st.snapshot()
}

/// Extends `PCR[pcr]` with `SHA256(data)` using the TCG chain rule
/// `PCR_new = SHA256(PCR_old || SHA256(data))`, forwards to hardware TPM when present,
/// and records the measurement event.
#[allow(dead_code)]
pub fn pcr_extend(pcr: usize, event: &str, data: &[u8]) -> Result<[u8; 32], &'static str> {
    if pcr >= PCR_COUNT {
        return Err("PCR index out of range (0..23)");
    }

    let data_hash = sha256::digest(data);

    let mut g = TpmGuard::acquire(&TPM);
    let st = g.state_mut();

    let next_pcr = if !matches!(st.transport, HwTransport::None)
        && hw_pcr_extend(st.transport, pcr, &data_hash)
    {
        hw_pcr_read(st.transport, pcr)
            .unwrap_or_else(|| extend_sha256_chain(&st.pcrs[pcr], &data_hash))
    } else {
        extend_sha256_chain(&st.pcrs[pcr], &data_hash)
    };

    st.pcrs[pcr] = next_pcr;
    st.extend_count = st.extend_count.saturating_add(1);
    if st.events.len() >= MAX_EVENT_LOG {
        st.events.remove(0);
    }
    st.events.push(TpmEventLogEntry {
        pcr: pcr as u8,
        event: String::from(event),
        digest: data_hash,
    });

    Ok(next_pcr)
}

/// Reads the current 32-byte SHA-256 value of `PCR[pcr]` (`0..23`).
#[allow(dead_code)]
pub fn pcr_read(pcr: usize) -> Option<[u8; 32]> {
    if pcr >= PCR_COUNT {
        return None;
    }
    let mut g = TpmGuard::acquire(&TPM);
    let st = g.state_mut();
    Some(st.pcrs[pcr])
}

/// Generates an RFC 8032 Ed25519-signed Quote covering the PCRs selected in `pcr_mask` (bits `0..23`).
#[allow(dead_code)]
pub fn quote(pcr_mask: u32, nonce: &[u8; 16]) -> Result<TpmQuote, &'static str> {
    let mask = pcr_mask & 0x00FF_FFFF;
    if mask == 0 {
        return Err("PCR selection mask must select at least one PCR (bits 0..23)");
    }

    let (pcr_digest, ak_seed, ak_pub) = {
        let mut g = TpmGuard::acquire(&TPM);
        let st = g.state_mut();
        let mut h = sha256::Sha256::new();
        for i in 0..PCR_COUNT {
            if (mask & (1u32 << i)) != 0 {
                h.update(&st.pcrs[i]);
            }
        }
        (h.finalize(), st.ak_seed, st.ak_pub)
    };

    let msg = build_quote_message(mask, nonce, &pcr_digest);
    let signature = ed25519::sign(&ak_seed, &msg);

    Ok(TpmQuote {
        pcr_mask: mask,
        nonce: *nonce,
        pcr_digest,
        signature,
        ak_pub,
    })
}

/// Verifies an Ed25519-signed [`TpmQuote`] against its embedded Attestation Key (`ak_pub`).
#[allow(dead_code)]
pub fn verify_quote(q: &TpmQuote) -> bool {
    if q.pcr_mask == 0 || (q.pcr_mask & !0x00FF_FFFF) != 0 {
        return false;
    }
    let msg = build_quote_message(q.pcr_mask, &q.nonce, &q.pcr_digest);
    ed25519::verify(&q.ak_pub, &msg, &q.signature)
}

/// Returns the current TPM 2.0 backend status and Attestation Key public identity.
#[allow(dead_code)]
pub fn status() -> TpmStatus {
    let mut g = TpmGuard::acquire(&TPM);
    g.state_mut().snapshot()
}

/// Returns a cloned snapshot of recorded measured-boot PCR extension events.
#[allow(dead_code)]
pub fn event_log() -> Vec<TpmEventLogEntry> {
    let mut g = TpmGuard::acquire(&TPM);
    g.state_mut().events.clone()
}

/// Extends PCR 0 & PCR 7, verifies the deterministic SHA-256 PCR extend chain,
/// generates an Ed25519-signed Quote, verifies it, and checks tamper rejection.
#[allow(dead_code)]
pub fn self_test() -> bool {
    let _ = init();

    let Some(pcr0_before) = pcr_read(0) else {
        return false;
    };
    let Some(pcr7_before) = pcr_read(7) else {
        return false;
    };

    let sample0 = b"wmos-v42-measured-boot-pcr0";
    let sample7 = b"wmos-v42-secureboot-policy-pcr7";

    let exp0 = extend_sha256_chain(&pcr0_before, &sha256::digest(sample0));
    let exp7 = extend_sha256_chain(&pcr7_before, &sha256::digest(sample7));

    let Ok(got0) = pcr_extend(0, "selftest-pcr0", sample0) else {
        return false;
    };
    let Ok(got7) = pcr_extend(7, "selftest-pcr7", sample7) else {
        return false;
    };

    if got0 != exp0 || got7 != exp7 {
        return false;
    }
    if pcr_read(0) != Some(exp0) || pcr_read(7) != Some(exp7) {
        return false;
    }
    if pcr_read(PCR_COUNT).is_some() || pcr_extend(PCR_COUNT, "oob", b"x").is_ok() {
        return false;
    }

    let mask: u32 = (1 << 0) | (1 << 7);
    let nonce: [u8; 16] = [
        0x57, 0x4D, 0x4F, 0x53, 0x54, 0x50, 0x4D, 0x32,
        0x42, 0x00, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6,
    ];

    let Ok(q) = quote(mask, &nonce) else {
        return false;
    };

    let mut expected_composite = sha256::Sha256::new();
    expected_composite.update(&exp0);
    expected_composite.update(&exp7);
    if q.pcr_digest != expected_composite.finalize() {
        return false;
    }

    if !verify_quote(&q) {
        return false;
    }

    // Tampered PCR digest must fail signature verification.
    let mut bad_digest_q = q;
    bad_digest_q.pcr_digest[0] ^= 0x01;
    if verify_quote(&bad_digest_q) {
        return false;
    }

    // Tampered signature must fail verification.
    let mut bad_sig_q = q;
    bad_sig_q.signature[63] ^= 0x80;
    if verify_quote(&bad_sig_q) {
        return false;
    }

    true
}
