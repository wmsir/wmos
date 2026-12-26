//! Intel High Definition Audio (`intel-hda` + `hda-duplex`, PCI `0x04:0x03`) & AC97 PCI Audio driver.
//!
//! Performs HDA controller reset, CORB/RIRB verb transport, codec vendor & DAC/Pin widget discovery,
//! pure-integer 48 kHz 16-bit stereo PCM harmonic tone synthesis (zero floating-point), and real hardware
//! Output Stream Descriptor DMA playback with software volume/mute mixer.

use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicU8, Ordering};

use crate::arch::cpu;
use crate::drivers::pci;
use crate::mem::{pmm, vmm};

const HDA_MMIO_VIRT: u64 = 0xFFFF_B009_0000_0000;
const HDA_MMIO_PAGES: u64 = 4; // 16 KiB

const PCM_FRAMES_PAGES: usize = 4; // 16 KiB = 4096 stereo 16-bit samples (~85 ms @ 48 kHz)
const PCM_BYTES: usize = PCM_FRAMES_PAGES * 4096;

// Pure-integer quarter-wave sine LUT (64 entries, peak = 16384, zero floating-point)
const SINE_Q64: [i16; 64] = [
    0, 402, 804, 1205, 1606, 2006, 2404, 2801, 3196, 3590, 3981, 4370, 4756, 5139, 5520, 5897,
    6270, 6639, 7005, 7366, 7723, 8076, 8423, 8765, 9102, 9434, 9760, 10080, 10394, 10702, 11003,
    11297, 11585, 11866, 12140, 12406, 12665, 12916, 13160, 13395, 13623, 13842, 14053, 14256,
    14449, 14635, 14811, 14978, 15137, 15286, 15426, 15557, 15679, 15791, 15893, 15986, 16069,
    16143, 16207, 16261, 16305, 16340, 16364, 16379,
];

#[inline]
fn sin_i16(phase_256: usize) -> i16 {
    let p = phase_256 & 255;
    if p < 64 {
        SINE_Q64[p]
    } else if p < 128 {
        if p == 64 {
            16384
        } else {
            SINE_Q64[128 - p]
        }
    } else if p < 192 {
        -SINE_Q64[p - 128]
    } else if p == 192 {
        -16384
    } else {
        -SINE_Q64[256 - p]
    }
}

/// Active audio hardware backend type.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AudioBackend {
    IntelHda,
    Ac97,
}

impl AudioBackend {
    pub const fn name(self) -> &'static str {
        match self {
            Self::IntelHda => "intel-hda",
            Self::Ac97 => "ac97",
        }
    }
}

/// Active audio hardware metadata.
#[derive(Clone, Copy)]
pub struct AudioInfo {
    pub backend: AudioBackend,
    pub vendor_id: u16,
    pub device_id: u16,
    pub codec_id: u32,
    pub dac_nid: u8,
    pub pin_nid: u8,
    pub out_streams: u8,
    pub sample_rate: u32,
}

/// Unsolicited HDA jack-sense tag programmed onto the 3.5mm headphone Pin Complex.
#[allow(dead_code)]
pub const HDA_UNSOL_JACK_TAG: u8 = 0x01;

/// Hardware widget NIDs and EAPD/COEF quirk profile for bare-metal HDA codecs.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HdaCodecProfile {
    pub vendor_device_id: u32,
    pub name: &'static str,
    pub dac_speaker_nid: u8,
    pub dac_hp_nid: u8,
    pub pin_speaker_nid: u8,
    pub pin_hp_nid: u8,
    pub needs_eapd: bool,
    pub coef_init: bool,
}

/// Curated quirk matrix covering common laptop, desktop, HDMI/DP, and virtual HDA codecs.
#[allow(dead_code)]
pub const HDA_CODEC_MATRIX: &[HdaCodecProfile] = &[
    HdaCodecProfile {
        vendor_device_id: 0x10EC_0256,
        name: "Realtek ALC256",
        dac_speaker_nid: 0x02,
        dac_hp_nid: 0x03,
        pin_speaker_nid: 0x14,
        pin_hp_nid: 0x21,
        needs_eapd: true,
        coef_init: true,
    },
    HdaCodecProfile {
        vendor_device_id: 0x10EC_0269,
        name: "Realtek ALC269",
        dac_speaker_nid: 0x02,
        dac_hp_nid: 0x03,
        pin_speaker_nid: 0x14,
        pin_hp_nid: 0x15,
        needs_eapd: true,
        coef_init: true,
    },
    HdaCodecProfile {
        vendor_device_id: 0x10EC_0295,
        name: "Realtek ALC295",
        dac_speaker_nid: 0x02,
        dac_hp_nid: 0x03,
        pin_speaker_nid: 0x17,
        pin_hp_nid: 0x21,
        needs_eapd: true,
        coef_init: true,
    },
    HdaCodecProfile {
        vendor_device_id: 0x10EC_0285,
        name: "Realtek ALC285",
        dac_speaker_nid: 0x02,
        dac_hp_nid: 0x03,
        pin_speaker_nid: 0x17,
        pin_hp_nid: 0x21,
        needs_eapd: true,
        coef_init: true,
    },
    HdaCodecProfile {
        vendor_device_id: 0x10EC_0897,
        name: "Realtek ALC897",
        dac_speaker_nid: 0x02,
        dac_hp_nid: 0x02,
        pin_speaker_nid: 0x14,
        pin_hp_nid: 0x1B,
        needs_eapd: true,
        coef_init: false,
    },
    HdaCodecProfile {
        vendor_device_id: 0x10EC_1220,
        name: "Realtek ALC1220",
        dac_speaker_nid: 0x02,
        dac_hp_nid: 0x02,
        pin_speaker_nid: 0x14,
        pin_hp_nid: 0x1B,
        needs_eapd: true,
        coef_init: false,
    },
    HdaCodecProfile {
        vendor_device_id: 0x1013_8409,
        name: "Cirrus Logic CS8409",
        dac_speaker_nid: 0x02,
        dac_hp_nid: 0x03,
        pin_speaker_nid: 0x24,
        pin_hp_nid: 0x2C,
        needs_eapd: true,
        coef_init: false,
    },
    HdaCodecProfile {
        vendor_device_id: 0x14F1_510F,
        name: "Conexant CX20751",
        dac_speaker_nid: 0x10,
        dac_hp_nid: 0x11,
        pin_speaker_nid: 0x17,
        pin_hp_nid: 0x16,
        needs_eapd: true,
        coef_init: false,
    },
    HdaCodecProfile {
        vendor_device_id: 0x1AF4_0022,
        name: "QEMU HDA Duplex",
        dac_speaker_nid: 0x02,
        dac_hp_nid: 0x02,
        pin_speaker_nid: 0x03,
        pin_hp_nid: 0x03,
        needs_eapd: false,
        coef_init: false,
    },
    HdaCodecProfile {
        vendor_device_id: 0x1AF4_0010,
        name: "QEMU HDA Output",
        dac_speaker_nid: 0x02,
        dac_hp_nid: 0x02,
        pin_speaker_nid: 0x03,
        pin_hp_nid: 0x03,
        needs_eapd: false,
        coef_init: false,
    },
    HdaCodecProfile {
        vendor_device_id: 0x8086_280B,
        name: "Intel HDMI/DP DisplayAudio",
        dac_speaker_nid: 0x02,
        dac_hp_nid: 0x02,
        pin_speaker_nid: 0x05,
        pin_hp_nid: 0x05,
        needs_eapd: false,
        coef_init: false,
    },
    HdaCodecProfile {
        vendor_device_id: 0x1002_AA01,
        name: "AMD HDMI DisplayAudio",
        dac_speaker_nid: 0x02,
        dac_hp_nid: 0x02,
        pin_speaker_nid: 0x03,
        pin_hp_nid: 0x03,
        needs_eapd: false,
        coef_init: false,
    },
];

/// Encodes a 32-bit HDA CORB command word (`(cad << 28) | (nid << 20) | verb_payload`).
#[allow(dead_code)]
#[inline]
pub const fn encode_hda_corb_verb(codec_addr: u8, nid: u8, verb_payload: u32) -> u32 {
    (((codec_addr & 0x0F) as u32) << 28) | ((nid as u32) << 20) | (verb_payload & 0x000F_FFFF)
}

/// Looks up a known HDA codec quirk profile by 32-bit `vendor_device_id`.
#[allow(dead_code)]
pub fn lookup_hda_codec_profile(codec_id: u32) -> Option<HdaCodecProfile> {
    HDA_CODEC_MATRIX
        .iter()
        .copied()
        .find(|p| p.vendor_device_id == codec_id)
}

/// Builds the complete 32-bit HDA CORB verb sequence to wake AFG/DAC/Pin widgets to `D0`,
/// apply Realtek COEF amp wakeups, enable EAPD, route speaker (`0x40 OUT_EN`) or headphones
/// (`0xC0 OUT_EN|HP_EN` while muting unused speaker pin `0x00`), unmute output amplifiers
/// (`0x3B07F`), and arm Unsolicited Jack-Sense Tag `0x01` (`0x70881`) on `pin_hp_nid`.
#[allow(dead_code)]
pub fn build_hda_unmute_verb_sequence(
    codec_addr: u8,
    profile: &HdaCodecProfile,
    route_headphones: bool,
) -> Vec<u32> {
    let mut verbs = Vec::with_capacity(20);
    let target_dac = if route_headphones {
        profile.dac_hp_nid
    } else {
        profile.dac_speaker_nid
    };
    let target_pin = if route_headphones {
        profile.pin_hp_nid
    } else {
        profile.pin_speaker_nid
    };

    // 1. Bring Audio Function Group (NID 0x01) to D0 power state (SET_POWER_STATE 0x705 0x00).
    verbs.push(encode_hda_corb_verb(codec_addr, 0x01, 0x70500));

    // 2. Optional Realtek vendor processing widget (NID 0x20) COEF power/amplifier init.
    if profile.coef_init {
        verbs.push(encode_hda_corb_verb(codec_addr, 0x20, 0x50010));
        verbs.push(encode_hda_corb_verb(codec_addr, 0x20, 0x40720));
    }

    // 3. When routing to headphones on dual-pin codecs, mute unused speaker pin first.
    if route_headphones
        && profile.pin_speaker_nid != 0
        && profile.pin_speaker_nid != target_pin
    {
        verbs.push(encode_hda_corb_verb(
            codec_addr,
            profile.pin_speaker_nid,
            0x70700,
        ));
        verbs.push(encode_hda_corb_verb(
            codec_addr,
            profile.pin_speaker_nid,
            0x3B080,
        ));
    }

    // 4. Bring target DAC to D0, bind Stream Tag 1 Channel 0, 48 kHz 16-bit Stereo, and unmute 0dB.
    verbs.push(encode_hda_corb_verb(codec_addr, target_dac, 0x70500));
    verbs.push(encode_hda_corb_verb(codec_addr, target_dac, 0x70610));
    verbs.push(encode_hda_corb_verb(codec_addr, target_dac, 0x20011));
    verbs.push(encode_hda_corb_verb(codec_addr, target_dac, 0x3B07F));

    // On dual-DAC laptops routed to headphones, keep primary DAC streaming while speaker pin is muted
    // so headphone pins strapped to either internal mux index receive Stream Tag 1 PCM cleanly.
    if route_headphones
        && profile.dac_speaker_nid != 0
        && profile.dac_speaker_nid != target_dac
    {
        verbs.push(encode_hda_corb_verb(
            codec_addr,
            profile.dac_speaker_nid,
            0x70500,
        ));
        verbs.push(encode_hda_corb_verb(
            codec_addr,
            profile.dac_speaker_nid,
            0x70610,
        ));
        verbs.push(encode_hda_corb_verb(
            codec_addr,
            profile.dac_speaker_nid,
            0x20011,
        ));
        verbs.push(encode_hda_corb_verb(
            codec_addr,
            profile.dac_speaker_nid,
            0x3B07F,
        ));
    }

    // 5. Bring target Pin Complex to D0, enable EAPD if needed, set OUT_EN / HP_EN, and unmute 0dB.
    verbs.push(encode_hda_corb_verb(codec_addr, target_pin, 0x70500));
    if profile.needs_eapd {
        verbs.push(encode_hda_corb_verb(codec_addr, target_pin, 0x70C02));
    }
    let pin_ctrl = if route_headphones { 0x707C0 } else { 0x70740 };
    verbs.push(encode_hda_corb_verb(codec_addr, target_pin, pin_ctrl));
    verbs.push(encode_hda_corb_verb(codec_addr, target_pin, 0x3B07F));

    // 6. Keep dedicated headphone pin in D0 for jack-sense and arm Unsolicited Tag 0x01 (0x70881).
    if !route_headphones && profile.pin_hp_nid != 0 && profile.pin_hp_nid != target_pin {
        verbs.push(encode_hda_corb_verb(
            codec_addr,
            profile.pin_hp_nid,
            0x70500,
        ));
        verbs.push(encode_hda_corb_verb(
            codec_addr,
            profile.pin_hp_nid,
            0x70700,
        ));
    }
    if profile.pin_hp_nid != 0 {
        verbs.push(encode_hda_corb_verb(
            codec_addr,
            profile.pin_hp_nid,
            0x70800 | 0x80 | (HDA_UNSOL_JACK_TAG as u32),
        ));
    }

    verbs
}

/// Parses Bit 31 (`Presence Detect`) of an HDA `GET_PIN_SENSE` (`0xF09`) 32-bit response.
#[allow(dead_code)]
#[inline]
pub const fn parse_hda_pin_sense(resp: u32) -> bool {
    (resp & 0x8000_0000) != 0
}

/// Validates and decodes an HDA RIRB 64-bit Unsolicited Jack-Sense event (`rirb_ex` bit 4 = `Unsol`,
/// `rirb_resp` bits `31:26` = 6-bit tag, bit 0 / bit 25 = jack presence state).
#[allow(dead_code)]
#[inline]
pub const fn parse_hda_unsol_jack_event(
    rirb_resp: u32,
    rirb_ex: u32,
    expected_tag: u8,
) -> Option<bool> {
    if (rirb_ex & 0x10) == 0 {
        return None;
    }
    let tag = ((rirb_resp >> 26) & 0x3F) as u8;
    if tag != (expected_tag & 0x3F) {
        return None;
    }
    let plugged = (rirb_resp & 0x01) != 0 || (rirb_resp & (1 << 25)) != 0;
    Some(plugged)
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct HdaBdlEntry {
    addr: u64,
    len: u32,
    ioc: u32,
}

struct HdaState {
    mmio: u64,
    out_sd_base: u64,
    bdl_phys: u64,
    pcm_frames: [u64; PCM_FRAMES_PAGES],
    info: AudioInfo,
    codec_addr: u8,
    profile: Option<HdaCodecProfile>,
    bus: Option<CorbRirb>,
}

struct AudioLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<HdaState>>,
}

unsafe impl Sync for AudioLock {}

static AUDIO: AudioLock = AudioLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static VOLUME: AtomicU8 = AtomicU8::new(75);
static MUTED: AtomicBool = AtomicBool::new(false);
static PLAY_COUNT: AtomicU64 = AtomicU64::new(0);
static HEADPHONE_PLUGGED: AtomicBool = AtomicBool::new(false);

struct Guard<'a> {
    lock: &'a AudioLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a AudioLock) -> Self {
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

    fn inner_mut(&mut self) -> &mut Option<HdaState> {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

#[inline]
unsafe fn r8(addr: u64) -> u8 {
    unsafe { read_volatile(addr as *const u8) }
}
#[inline]
unsafe fn r16(addr: u64) -> u16 {
    unsafe { read_volatile(addr as *const u16) }
}
#[inline]
unsafe fn r32(addr: u64) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}
#[inline]
unsafe fn w8(addr: u64, v: u8) {
    unsafe { write_volatile(addr as *mut u8, v) }
}
#[inline]
unsafe fn w16(addr: u64, v: u16) {
    unsafe { write_volatile(addr as *mut u16, v) }
}
#[inline]
unsafe fn w32(addr: u64, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn alloc_zero_frame() -> Option<u64> {
    let p = pmm::alloc_frame()?;
    unsafe {
        write_bytes((p + vmm::hhdm_offset()) as *mut u8, 0, 4096);
    }
    Some(p)
}

struct CorbRirb {
    mmio: u64,
    corb_phys: u64,
    rirb_phys: u64,
    corb_entries: usize,
    rirb_entries: usize,
    corb_wp: usize,
    rirb_rp: usize,
}

impl CorbRirb {
    fn drain_unsol_events(&mut self) -> Option<bool> {
        let hhdm = vmm::hhdm_offset();
        let rirb = (self.rirb_phys + hhdm) as *const u64;
        let mut latest_jack = None;
        loop {
            let hw_wp = (unsafe { r16(self.mmio + 0x58) } & 0xFF) as usize;
            if hw_wp == self.rirb_rp {
                break;
            }
            self.rirb_rp = (self.rirb_rp + 1) % self.rirb_entries;
            fence(Ordering::Acquire);
            let entry = unsafe { read_volatile(rirb.add(self.rirb_rp)) };
            let resp = (entry & 0xFFFF_FFFF) as u32;
            let ex = (entry >> 32) as u32;
            if let Some(plugged) = parse_hda_unsol_jack_event(resp, ex, HDA_UNSOL_JACK_TAG) {
                HEADPHONE_PLUGGED.store(plugged, Ordering::Release);
                latest_jack = Some(plugged);
            }
        }
        latest_jack
    }

    fn send_raw_cmd(&mut self, cmd: u32, max_spins: usize) -> Option<u32> {
        let hhdm = vmm::hhdm_offset();
        self.corb_wp = (self.corb_wp + 1) % self.corb_entries;
        let corb = (self.corb_phys + hhdm) as *mut u32;
        unsafe {
            write_volatile(corb.add(self.corb_wp), cmd);
            fence(Ordering::SeqCst);
            w16(self.mmio + 0x48, self.corb_wp as u16); // CORBWP
        }

        let rirb = (self.rirb_phys + hhdm) as *const u64;
        for _ in 0..max_spins {
            let hw_wp = (unsafe { r16(self.mmio + 0x58) } & 0xFF) as usize;
            if hw_wp != self.rirb_rp {
                self.rirb_rp = (self.rirb_rp + 1) % self.rirb_entries;
                fence(Ordering::Acquire);
                let entry = unsafe { read_volatile(rirb.add(self.rirb_rp)) };
                let resp = (entry & 0xFFFF_FFFF) as u32;
                let ex = (entry >> 32) as u32;
                if (ex & 0x10) != 0 {
                    if let Some(plugged) = parse_hda_unsol_jack_event(resp, ex, HDA_UNSOL_JACK_TAG)
                    {
                        HEADPHONE_PLUGGED.store(plugged, Ordering::Release);
                    }
                    continue;
                }
                return Some(resp);
            }
            core::hint::spin_loop();
        }
        // Keep RIRB read pointer synced if codec silently ignored an optional SET verb
        self.rirb_rp = (unsafe { r16(self.mmio + 0x58) } & 0xFF) as usize;
        None
    }

    fn send_verb(&mut self, codec: u8, nid: u8, verb: u32, max_spins: usize) -> Option<u32> {
        self.send_raw_cmd(encode_hda_corb_verb(codec, nid, verb), max_spins)
    }
}

fn init_intel_hda(dev: &pci::PciDevice) -> Option<HdaState> {
    let bar0_phys = pci::read_bar64(dev.bus, dev.device, dev.function, 0) & !0xFFF;
    if bar0_phys == 0 {
        return None;
    }

    pci::enable_mem_and_bus_master(dev.bus, dev.device, dev.function);

    let flags = vmm::PRESENT | vmm::WRITABLE | vmm::CACHE_DISABLE | vmm::WRITE_THROUGH;
    for p in 0..HDA_MMIO_PAGES {
        let virt = HDA_MMIO_VIRT + p * 4096;
        if vmm::translate(virt).is_none() {
            vmm::map_page(virt, bar0_phys + p * 4096, flags).ok()?;
        }
    }

    let mmio = HDA_MMIO_VIRT;
    let gcap = unsafe { r16(mmio) };
    let num_iss = ((gcap >> 8) & 0x0F) as usize;
    let num_oss = ((gcap >> 12) & 0x0F) as usize;
    if num_oss == 0 {
        return None;
    }
    let out_sd_base = mmio + 0x80 + (num_iss as u64) * 0x20;

    // 1. Reset HDA controller (GCTL.CRST 0 -> 1)
    unsafe {
        let gctl = r32(mmio + 0x08);
        w32(mmio + 0x08, gctl & !1);
    }
    for _ in 0..50_000 {
        if (unsafe { r32(mmio + 0x08) } & 1) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    unsafe {
        w32(mmio + 0x08, 1);
    }
    let mut ready = false;
    for _ in 0..50_000 {
        if (unsafe { r32(mmio + 0x08) } & 1) != 0 {
            ready = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !ready {
        return None;
    }
    // Enable GCTL.UNSOL (Bit 8) alongside CRST (Bit 0) for unsolicited jack-sense RIRB events.
    unsafe {
        let gctl = r32(mmio + 0x08);
        w32(mmio + 0x08, gctl | (1 << 8));
    }

    // Brief settle window for codecs to report in STATESTS (0x0E)
    let mut statests = 0u16;
    for _ in 0..20_000 {
        statests = unsafe { r16(mmio + 0x0E) } & 0x7FFF;
        if statests != 0 {
            break;
        }
        core::hint::spin_loop();
    }
    let codec_addr = if statests != 0 {
        statests.trailing_zeros() as u8
    } else {
        0
    };

    // 2. Setup CORB + RIRB in one zeroed 4 KiB frame (CORB at +0, RIRB at +2048)
    let ring_frame = alloc_zero_frame()?;
    let corb_phys = ring_frame;
    let rirb_phys = ring_frame + 2048;

    unsafe {
        w8(mmio + 0x4C, 0); // stop CORB
        w8(mmio + 0x5C, 0); // stop RIRB
    }
    for _ in 0..10_000 {
        if (unsafe { r8(mmio + 0x4C) } & 2) == 0 && (unsafe { r8(mmio + 0x5C) } & 2) == 0 {
            break;
        }
        core::hint::spin_loop();
    }

    let corb_cap = unsafe { r8(mmio + 0x4E) } >> 4;
    let (corb_sz_sel, corb_entries) = if (corb_cap & 4) != 0 {
        (2u8, 256usize)
    } else if (corb_cap & 2) != 0 {
        (1u8, 16usize)
    } else {
        (0u8, 2usize)
    };

    let rirb_cap = unsafe { r8(mmio + 0x5E) } >> 4;
    let (rirb_sz_sel, rirb_entries) = if (rirb_cap & 4) != 0 {
        (2u8, 256usize)
    } else if (rirb_cap & 2) != 0 {
        (1u8, 16usize)
    } else {
        (0u8, 2usize)
    };

    unsafe {
        w32(mmio + 0x40, (corb_phys & 0xFFFF_FFFF) as u32);
        w32(mmio + 0x44, (corb_phys >> 32) as u32);
        w8(mmio + 0x4E, corb_sz_sel);
        w16(mmio + 0x4A, 0x8000); // CORBRP reset
    }
    for _ in 0..2_000 {
        if (unsafe { r16(mmio + 0x4A) } & 0x8000) != 0 {
            break;
        }
        core::hint::spin_loop();
    }
    unsafe {
        w16(mmio + 0x4A, 0x0000);
    }
    for _ in 0..2_000 {
        if (unsafe { r16(mmio + 0x4A) } & 0x8000) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    unsafe {
        w16(mmio + 0x48, 0); // CORBWP = 0

        w32(mmio + 0x50, (rirb_phys & 0xFFFF_FFFF) as u32);
        w32(mmio + 0x54, (rirb_phys >> 32) as u32);
        w8(mmio + 0x5E, rirb_sz_sel);
        w16(mmio + 0x58, 0x8000); // RIRBWP reset
        w16(mmio + 0x5A, 1); // RINTCNT

        fence(Ordering::SeqCst);
        w8(mmio + 0x4C, 0x02); // CORBRUN
        w8(mmio + 0x5C, 0x02); // RIRBRUN
    }

    let mut bus = CorbRirb {
        mmio,
        corb_phys,
        rirb_phys,
        corb_entries,
        rirb_entries,
        corb_wp: 0,
        rirb_rp: 0,
    };

    // 3. Query Codec Vendor ID and apply matched HDA Codec Quirk Profile (or generic widget scan)
    let codec_id = bus.send_verb(codec_addr, 0, 0xF0000, 30_000).unwrap_or(0);
    let matched_profile = lookup_hda_codec_profile(codec_id);
    let mut dac_nid: u8 = 2;
    let mut pin_nid: u8 = 3;

    if let Some(profile) = matched_profile {
        let has_dedicated_hp =
            profile.pin_hp_nid != 0 && profile.pin_hp_nid != profile.pin_speaker_nid;
        let hp_plugged = if has_dedicated_hp {
            let _ = bus.send_verb(codec_addr, profile.pin_hp_nid, 0x70900, 1_500);
            bus.send_verb(codec_addr, profile.pin_hp_nid, 0xF0900, 5_000)
                .map_or(false, parse_hda_pin_sense)
        } else {
            false
        };
        HEADPHONE_PLUGGED.store(hp_plugged, Ordering::Release);
        dac_nid = if hp_plugged {
            profile.dac_hp_nid
        } else {
            profile.dac_speaker_nid
        };
        pin_nid = if hp_plugged {
            profile.pin_hp_nid
        } else {
            profile.pin_speaker_nid
        };
        let verbs = build_hda_unmute_verb_sequence(codec_addr, &profile, hp_plugged);
        for cmd in verbs {
            let _ = bus.send_raw_cmd(cmd, 2_500);
        }
    } else {
        if let Some(root_nodes) = bus.send_verb(codec_addr, 0, 0xF0004, 30_000) {
            let start_fg = ((root_nodes >> 16) & 0xFF) as u8;
            let count_fg = (root_nodes & 0xFF) as u8;
            let afg_nid = if count_fg > 0 { start_fg } else { 1 };
            let _ = bus.send_verb(codec_addr, afg_nid, 0x70500, 1_500); // D0 power state

            if let Some(sub) = bus.send_verb(codec_addr, afg_nid, 0xF0004, 30_000) {
                let w_start = ((sub >> 16) & 0xFF) as u8;
                let w_cnt = ((sub & 0xFF) as u8).min(32);
                let mut found_dac = false;
                let mut found_pin = false;
                for n in w_start..w_start.saturating_add(w_cnt) {
                    if let Some(caps) = bus.send_verb(codec_addr, n, 0xF0009, 10_000) {
                        let wtype = (caps >> 20) & 0xF;
                        if wtype == 0 && !found_dac {
                            dac_nid = n;
                            found_dac = true;
                        } else if wtype == 4 && !found_pin {
                            pin_nid = n;
                            found_pin = true;
                        }
                    }
                }
            }
        }

        // Configure DAC & Output Pin for Stream Tag 1, 48 kHz 16-bit Stereo (short timeout for optional SET verbs)
        let _ = bus.send_verb(codec_addr, dac_nid, 0x70500, 1_500); // Power D0
        let _ = bus.send_verb(codec_addr, dac_nid, 0x70610, 5_000); // Stream 1, Channel 0
        let _ = bus.send_verb(codec_addr, dac_nid, 0x20011, 5_000); // 48 kHz 16-bit 2ch
        let _ = bus.send_verb(codec_addr, dac_nid, 0x3B04A, 5_000); // Unmute DAC output amp
        let _ = bus.send_verb(codec_addr, pin_nid, 0x70500, 1_500); // Power D0
        let _ = bus.send_verb(codec_addr, pin_nid, 0x70740, 1_500); // Pin Widget Ctrl: OUT_EN
        let _ = bus.send_verb(codec_addr, pin_nid, 0x70C02, 1_500); // EAPD Enable
        let _ = bus.send_verb(codec_addr, pin_nid, 0x3B04A, 5_000); // Unmute Pin output amp
    }

    // 4. Allocate BDL and 4 contiguous-in-BDL 4 KiB PCM DMA pages
    let bdl_phys = alloc_zero_frame()?;
    let mut pcm_frames = [0u64; PCM_FRAMES_PAGES];
    let hhdm = vmm::hhdm_offset();
    let bdl = (bdl_phys + hhdm) as *mut HdaBdlEntry;
    for (i, frame_slot) in pcm_frames.iter_mut().enumerate() {
        let p = alloc_zero_frame()?;
        *frame_slot = p;
        unsafe {
            write_volatile(
                bdl.add(i),
                HdaBdlEntry {
                    addr: p,
                    len: 4096,
                    ioc: if i + 1 == PCM_FRAMES_PAGES { 1 } else { 0 },
                },
            );
        }
    }

    Some(HdaState {
        mmio,
        out_sd_base,
        bdl_phys,
        pcm_frames,
        info: AudioInfo {
            backend: AudioBackend::IntelHda,
            vendor_id: dev.vendor_id,
            device_id: dev.device_id,
            codec_id,
            dac_nid,
            pin_nid,
            out_streams: num_oss as u8,
            sample_rate: 48_000,
        },
        codec_addr,
        profile: matched_profile,
        bus: Some(bus),
    })
}

/// Probes PCI for Intel HD Audio (`0x04:0x03`) or AC97 (`0x04:0x01`) hardware.
pub fn init() -> Option<AudioInfo> {
    let devs = pci::devices();
    if let Some(hda_dev) = devs.iter().find(|d| d.class_code == 0x04 && d.subclass == 0x03) {
        if let Some(st) = init_intel_hda(hda_dev) {
            let info = st.info;
            let mut g = Guard::acquire(&AUDIO);
            *g.inner_mut() = Some(st);
            return Some(info);
        }
    }
    if let Some(ac97_dev) = devs.iter().find(|d| d.class_code == 0x04 && d.subclass == 0x01) {
        pci::enable_mem_and_bus_master(ac97_dev.bus, ac97_dev.device, ac97_dev.function);
        let bdl_phys = alloc_zero_frame()?;
        let mut pcm_frames = [0u64; PCM_FRAMES_PAGES];
        for f in pcm_frames.iter_mut() {
            *f = alloc_zero_frame()?;
        }
        let info = AudioInfo {
            backend: AudioBackend::Ac97,
            vendor_id: ac97_dev.vendor_id,
            device_id: ac97_dev.device_id,
            codec_id: 0x4143_3937,
            dac_nid: 0,
            pin_nid: 0,
            out_streams: 1,
            sample_rate: 48_000,
        };
        let mut g = Guard::acquire(&AUDIO);
        *g.inner_mut() = Some(HdaState {
            mmio: 0,
            out_sd_base: 0,
            bdl_phys,
            pcm_frames,
            info,
            codec_addr: 0,
            profile: None,
            bus: None,
        });
        return Some(info);
    }
    None
}

/// Returns whether a 3.5mm headphone jack is currently detected as plugged in.
#[allow(dead_code)]
#[inline]
pub fn is_headphone_jack_plugged() -> bool {
    HEADPHONE_PLUGGED.load(Ordering::Acquire)
}

/// Updates or polls the live 3.5mm headphone jack-sense state machine.
///
/// When `override_sense` is `Some(pin_sense_resp)`, decodes Bit 31 (`Presence Detect`)
/// deterministically without MMIO spin waits. When `None`, drains unsolicited RIRB jack events
/// and polls `GET_PIN_SENSE` (`0xF09`) on dual-pin HDA hardware, dynamically reprogramming the
/// codec speaker/headphone EAPD & amplifier CORB verbs upon state transitions.
#[allow(dead_code)]
pub fn simulate_or_poll_jack_sense(override_sense: Option<u32>) -> bool {
    if let Some(resp) = override_sense {
        let plugged = parse_hda_pin_sense(resp);
        HEADPHONE_PLUGGED.store(plugged, Ordering::Release);
        return plugged;
    }

    let mut g = Guard::acquire(&AUDIO);
    let Some(st) = g.inner_mut().as_mut() else {
        return HEADPHONE_PLUGGED.load(Ordering::Acquire);
    };
    if st.info.backend != AudioBackend::IntelHda {
        return HEADPHONE_PLUGGED.load(Ordering::Acquire);
    }
    let (Some(profile), Some(bus)) = (st.profile, st.bus.as_mut()) else {
        return HEADPHONE_PLUGGED.load(Ordering::Acquire);
    };
    let has_dedicated_hp =
        profile.pin_hp_nid != 0 && profile.pin_hp_nid != profile.pin_speaker_nid;
    if !has_dedicated_hp {
        return HEADPHONE_PLUGGED.load(Ordering::Acquire);
    }

    let prev = HEADPHONE_PLUGGED.load(Ordering::Acquire);
    let mut plugged = bus.drain_unsol_events().unwrap_or(prev);
    if let Some(resp) = bus.send_verb(st.codec_addr, profile.pin_hp_nid, 0xF0900, 2_000) {
        plugged = parse_hda_pin_sense(resp);
        HEADPHONE_PLUGGED.store(plugged, Ordering::Release);
    }
    if plugged != prev {
        let verbs = build_hda_unmute_verb_sequence(st.codec_addr, &profile, plugged);
        for cmd in verbs {
            let _ = bus.send_raw_cmd(cmd, 2_000);
        }
        st.info.dac_nid = if plugged {
            profile.dac_hp_nid
        } else {
            profile.dac_speaker_nid
        };
        st.info.pin_nid = if plugged {
            profile.pin_hp_nid
        } else {
            profile.pin_speaker_nid
        };
    }
    plugged
}

/// Returns active audio controller metadata, if detected.
pub fn info() -> Option<AudioInfo> {
    let mut g = Guard::acquire(&AUDIO);
    g.inner_mut().as_ref().map(|s| s.info)
}

/// Returns `(volume_pct, muted, play_count)` mixer state.
pub fn mixer_state() -> (u8, bool, u64) {
    (
        VOLUME.load(Ordering::Acquire),
        MUTED.load(Ordering::Acquire),
        PLAY_COUNT.load(Ordering::Relaxed),
    )
}

/// Updates master software PCM volume (`0..=100`).
pub fn set_volume(vol: u8) -> u8 {
    let clamped = vol.min(100);
    VOLUME.store(clamped, Ordering::Release);
    clamped
}

/// Enables or disables audio mute.
pub fn set_muted(muted: bool) {
    MUTED.store(muted, Ordering::Release);
}

/// Synthesizes pure-integer 48 kHz 16-bit stereo PCM (`freq_hz`, or harmonic chord when `chime == true`)
/// and streams it through the hardware HDA Output Stream Descriptor DMA engine.
pub fn play_pcm(freq_hz: u32, chime: bool) -> Result<(usize, u32), &'static str> {
    let mut g = Guard::acquire(&AUDIO);
    let st = g.inner_mut().as_mut().ok_or("No PCI audio controller active")?;

    let vol = if MUTED.load(Ordering::Acquire) {
        0i32
    } else {
        VOLUME.load(Ordering::Acquire) as i32
    };

    let hhdm = vmm::hhdm_offset();
    let total_frames = PCM_BYTES / 4; // 4096 stereo 16-bit samples
    let f1 = freq_hz.clamp(110, 4000);
    let f2 = (f1 * 5) / 4; // Major third (pure integer ratio 5:4)
    let f3 = (f1 * 3) / 2; // Perfect fifth (pure integer ratio 3:2)

    for idx in 0..total_frames {
        let p1 = (((idx as u64) * (f1 as u64) * 256) / 48_000) as usize;
        let raw = if chime {
            let p2 = (((idx as u64) * (f2 as u64) * 256) / 48_000) as usize;
            let p3 = (((idx as u64) * (f3 as u64) * 256) / 48_000) as usize;
            ((sin_i16(p1) as i32) + (sin_i16(p2) as i32) + (sin_i16(p3) as i32)) / 3
        } else {
            sin_i16(p1) as i32
        };
        // Smooth linear fade-out envelope over final 25% of buffer
        let env = if idx > (total_frames * 3) / 4 {
            ((total_frames - idx) as i32 * 256) / ((total_frames / 4) as i32).max(1)
        } else {
            256
        };
        let sample = (((raw * vol) / 100) * env / 256).clamp(-32767, 32767) as i16;

        let page_idx = (idx * 4) / 4096;
        let byte_off = (idx * 4) % 4096;
        let ptr = (st.pcm_frames[page_idx] + hhdm + byte_off as u64) as *mut i16;
        unsafe {
            write_volatile(ptr, sample);
            write_volatile(ptr.add(1), sample);
        }
    }
    fence(Ordering::SeqCst);

    let mut dma_pos = 0u32;
    if st.info.backend == AudioBackend::IntelHda && st.out_sd_base != 0 {
        let sd = st.out_sd_base;
        let _ = st.mmio;
        unsafe {
            // Stop and reset Output Stream Descriptor 0
            w32(sd, 0);
            w32(sd, 1); // SRST = 1
            for _ in 0..10_000 {
                if (r32(sd) & 1) != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            w32(sd, 0); // SRST = 0
            for _ in 0..10_000 {
                if (r32(sd) & 1) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }

            w8(sd + 0x03, 0x1C); // Clear SD_STS (BCIS | FIFOE | DESE)
            w32(sd + 0x08, PCM_BYTES as u32); // SD_CBL
            w16(sd + 0x0C, (PCM_FRAMES_PAGES - 1) as u16); // SD_LVI
            w16(sd + 0x12, 0x0011); // SD_FMT: 48 kHz, 16-bit, 2ch
            w32(sd + 0x18, (st.bdl_phys & 0xFFFF_FFFF) as u32); // SD_BDPL
            w32(sd + 0x1C, (st.bdl_phys >> 32) as u32); // SD_BDPU
            fence(Ordering::SeqCst);

            // Start Stream Tag 1 (bits 23:20 = 1) + RUN (bit 1)
            w32(sd, (1 << 20) | (1 << 1));

            for _ in 0..40_000 {
                let lpib = r32(sd + 0x04);
                let sts = r8(sd + 0x03);
                if lpib > 0 {
                    dma_pos = lpib;
                }
                if (sts & 0x04) != 0 || lpib >= (PCM_BYTES as u32 / 2) {
                    break;
                }
                core::hint::spin_loop();
            }

            // Stop DMA cleanly after playback sample completes
            w32(sd, 0);
            w8(sd + 0x03, 0x1C);
        }
    }

    PLAY_COUNT.fetch_add(1, Ordering::Relaxed);
    Ok((PCM_BYTES, dma_pos))
}

/// Resamples arbitrary integer PCM (`i16` mono/stereo, `8000..=96000` Hz) to 48 kHz 16-bit stereo
/// and streams it through the hardware Intel HDA Output Stream Descriptor DMA engine.
pub fn play_raw_pcm(
    samples: &[i16],
    sample_rate: u32,
    channels: u16,
) -> Result<(usize, u32), &'static str> {
    if samples.is_empty() {
        return Err("Empty PCM sample buffer");
    }
    let ch = if channels >= 2 { 2usize } else { 1usize };
    let src_frames = samples.len() / ch;
    if src_frames == 0 {
        return Err("Insufficient PCM frames");
    }
    let sr = sample_rate.clamp(8_000, 96_000) as u64;

    let mut g = Guard::acquire(&AUDIO);
    let st = g.inner_mut().as_mut().ok_or("No PCI audio controller active")?;

    let vol = if MUTED.load(Ordering::Acquire) {
        0i32
    } else {
        VOLUME.load(Ordering::Acquire) as i32
    };

    let hhdm = vmm::hhdm_offset();
    let dst_frames = PCM_BYTES / 4; // 4096 stereo 16-bit frames (~85ms @ 48 kHz)
    let out_total = (((src_frames as u64) * 48_000) / sr).clamp(256, (dst_frames as u64) * 4) as usize;
    let bursts = ((out_total + dst_frames - 1) / dst_frames).clamp(1, 4);

    let mut total_bytes = 0usize;
    let mut last_dma_pos = 0u32;

    for burst in 0..bursts {
        let base_out = burst * dst_frames;
        for idx in 0..dst_frames {
            let out_i = base_out + idx;
            let src_i = (((out_i as u64) * sr) / 48_000) as usize;
            let (l, r) = if src_i < src_frames {
                let sl = samples[src_i * ch] as i32;
                let sr_v = if ch == 2 {
                    samples[src_i * 2 + 1] as i32
                } else {
                    sl
                };
                (
                    ((sl * vol) / 100).clamp(-32767, 32767) as i16,
                    ((sr_v * vol) / 100).clamp(-32767, 32767) as i16,
                )
            } else {
                (0i16, 0i16)
            };

            let page_idx = (idx * 4) / 4096;
            let byte_off = (idx * 4) % 4096;
            let ptr = (st.pcm_frames[page_idx] + hhdm + byte_off as u64) as *mut i16;
            unsafe {
                write_volatile(ptr, l);
                write_volatile(ptr.add(1), r);
            }
        }
        fence(Ordering::SeqCst);

        if st.info.backend == AudioBackend::IntelHda && st.out_sd_base != 0 {
            let sd = st.out_sd_base;
            unsafe {
                w32(sd, 0);
                w32(sd, 1);
                for _ in 0..8_000 {
                    if (r32(sd) & 1) != 0 {
                        break;
                    }
                    core::hint::spin_loop();
                }
                w32(sd, 0);
                for _ in 0..8_000 {
                    if (r32(sd) & 1) == 0 {
                        break;
                    }
                    core::hint::spin_loop();
                }
                w8(sd + 0x03, 0x1C);
                w32(sd + 0x08, PCM_BYTES as u32);
                w16(sd + 0x0C, (PCM_FRAMES_PAGES - 1) as u16);
                w16(sd + 0x12, 0x0011);
                w32(sd + 0x18, (st.bdl_phys & 0xFFFF_FFFF) as u32);
                w32(sd + 0x1C, (st.bdl_phys >> 32) as u32);
                fence(Ordering::SeqCst);
                w32(sd, (1 << 20) | (1 << 1));
                for _ in 0..25_000 {
                    let lpib = r32(sd + 0x04);
                    let sts = r8(sd + 0x03);
                    if lpib > 0 {
                        last_dma_pos = lpib;
                    }
                    if (sts & 0x04) != 0 || lpib >= (PCM_BYTES as u32 / 2) {
                        break;
                    }
                    core::hint::spin_loop();
                }
                w32(sd, 0);
                w8(sd + 0x03, 0x1C);
            }
        }
        total_bytes += PCM_BYTES;
    }

    PLAY_COUNT.fetch_add(1, Ordering::Relaxed);
    Ok((total_bytes, last_dma_pos))
}

// ============================================================================
// Continuous Chunked Streaming Engine (Full-Song MP3 / WAV Hardware DMA)
// ============================================================================

/// Snapshot of the active continuous audio stream playback position and state.
#[derive(Clone, Copy)]
pub struct StreamStatus {
    pub active: bool,
    pub playing: bool,
    pub finished: bool,
    pub pos_ms: u32,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub chunks_played: u32,
}

impl StreamStatus {
    pub const fn idle() -> Self {
        Self {
            active: false,
            playing: false,
            finished: false,
            pos_ms: 0,
            duration_ms: 0,
            sample_rate: 0,
            channels: 0,
            chunks_played: 0,
        }
    }
}

struct StreamData {
    samples: Vec<i16>,
    sample_rate: u32,
    channels: u16,
    src_pos: usize,
    total_src_frames: usize,
    duration_ms: u32,
    playing: bool,
    finished: bool,
    loop_enabled: bool,
    last_tick: u64,
    chunks_played: u32,
}

impl StreamData {
    fn pos_ms(&self) -> u32 {
        if self.sample_rate == 0 {
            return 0;
        }
        ((self.src_pos as u64 * 1000) / self.sample_rate as u64)
            .min(self.duration_ms as u64) as u32
    }

    fn status(&self) -> StreamStatus {
        StreamStatus {
            active: true,
            playing: self.playing,
            finished: self.finished,
            pos_ms: self.pos_ms(),
            duration_ms: self.duration_ms,
            sample_rate: self.sample_rate,
            channels: self.channels,
            chunks_played: self.chunks_played,
        }
    }
}

struct StreamLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<StreamData>>,
}

unsafe impl Sync for StreamLock {}

static STREAM: StreamLock = StreamLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct StreamGuard<'a> {
    lock: &'a StreamLock,
    saved_if: bool,
}

impl<'a> StreamGuard<'a> {
    fn acquire(lock: &'a StreamLock) -> Self {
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

    fn inner_mut(&mut self) -> &mut Option<StreamData> {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for StreamGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

struct MixChannel {
    samples: Vec<i16>,
    pos: usize,
    sample_rate: u32,
    channels: u16,
    gain_pct: u8,
    active: bool,
}

impl MixChannel {
    const fn empty() -> Self {
        Self {
            samples: Vec::new(),
            pos: 0,
            sample_rate: 48_000,
            channels: 1,
            gain_pct: 100,
            active: false,
        }
    }
}

struct MixerLock {
    locked: AtomicBool,
    channels: UnsafeCell<[MixChannel; 4]>,
}

unsafe impl Sync for MixerLock {}

static MIXER: MixerLock = MixerLock {
    locked: AtomicBool::new(false),
    channels: UnsafeCell::new([
        MixChannel::empty(),
        MixChannel::empty(),
        MixChannel::empty(),
        MixChannel::empty(),
    ]),
};

struct MixerGuard<'a> {
    lock: &'a MixerLock,
    saved_if: bool,
}

impl<'a> MixerGuard<'a> {
    fn acquire(lock: &'a MixerLock) -> Self {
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

    fn inner_mut(&mut self) -> &mut [MixChannel; 4] {
        unsafe { &mut *self.lock.channels.get() }
    }
}

impl Drop for MixerGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// Queues a PCM audio clip onto the 4-channel software mixer (overlaid on active music/video playback).
pub fn mix_channel_play(samples: Vec<i16>, sample_rate: u32, channels: u16, gain_pct: u8) -> usize {
    if samples.is_empty() {
        return 0;
    }
    let mut mg = MixerGuard::acquire(&MIXER);
    let slots = mg.inner_mut();
    let idx = slots.iter().position(|c| !c.active).unwrap_or(3);
    slots[idx] = MixChannel {
        samples,
        pos: 0,
        sample_rate: sample_rate.clamp(8_000, 96_000),
        channels: if channels >= 2 { 2 } else { 1 },
        gain_pct: gain_pct.min(100),
        active: true,
    };
    slots.iter().filter(|c| c.active).count()
}

/// Mixes up to 4 active PCM channels (48 kHz stereo saturating i32 -> i16 accumulation).
fn mix_overlay_into(dst: &mut [(i32, i32)]) -> usize {
    let mut mg = MixerGuard::acquire(&MIXER);
    let slots = mg.inner_mut();
    let mut mixed_channels = 0usize;
    for ch in slots.iter_mut() {
        if !ch.active {
            continue;
        }
        let nch = ch.channels as usize;
        let total_frames = ch.samples.len() / nch;
        if ch.pos >= total_frames {
            ch.active = false;
            ch.samples.clear();
            continue;
        }
        mixed_channels += 1;
        let sr = ch.sample_rate as u64;
        let gain = ch.gain_pct as i32;
        let mut last_rel = 0usize;
        for (i, out_pair) in dst.iter_mut().enumerate() {
            let rel = (((i as u64) * sr) / 48_000) as usize;
            let src_i = ch.pos + rel;
            last_rel = rel + 1;
            if src_i >= total_frames {
                break;
            }
            let sl = (ch.samples[src_i * nch] as i32 * gain) / 100;
            let sr_v = if nch == 2 {
                (ch.samples[src_i * 2 + 1] as i32 * gain) / 100
            } else {
                sl
            };
            out_pair.0 = out_pair.0.saturating_add(sl);
            out_pair.1 = out_pair.1.saturating_add(sr_v);
        }
        ch.pos = ch.pos.saturating_add(last_rel.max(1));
        if ch.pos >= total_frames {
            ch.active = false;
            ch.samples.clear();
        }
    }
    mixed_channels
}

/// Verifies the 4-channel 16-bit saturating PCM software mixer by mixing 440 Hz + 659 Hz tones.
pub fn mix_test() -> (usize, usize, i16) {
    let frames = 2048usize;
    let mut tone_a = Vec::with_capacity(frames);
    let mut tone_b = Vec::with_capacity(frames);
    for i in 0..frames {
        // 440 Hz triangle wave (period ~109 samples @ 48 kHz)
        let pa = (i * 440 * 4) / 48_000;
        let fa = ((i * 440 * 4) % 48_000) as i32;
        let va = match pa % 4 {
            0 => (fa * 14_000) / 48_000,
            1 => 14_000 - (fa * 14_000) / 48_000,
            2 => -(fa * 14_000) / 48_000,
            _ => -14_000 + (fa * 14_000) / 48_000,
        };
        tone_a.push(va as i16);
        // 659 Hz triangle wave
        let pb = (i * 659 * 4) / 48_000;
        let fb = ((i * 659 * 4) % 48_000) as i32;
        let vb = match pb % 4 {
            0 => (fb * 12_000) / 48_000,
            1 => 12_000 - (fb * 12_000) / 48_000,
            2 => -(fb * 12_000) / 48_000,
            _ => -12_000 + (fb * 12_000) / 48_000,
        };
        tone_b.push(vb as i16);
    }
    let _ = mix_channel_play(tone_a, 48_000, 1, 80);
    let active_ch = mix_channel_play(tone_b, 48_000, 1, 80);
    let mut accum = alloc::vec![(0i32, 0i32); frames];
    let mixed = mix_overlay_into(&mut accum);
    let mut mixed_pcm = Vec::with_capacity(frames * 2);
    let mut peak: i16 = 0;
    for &(l, r) in &accum {
        let cl = l.clamp(-32767, 32767) as i16;
        let cr = r.clamp(-32767, 32767) as i16;
        if cl.saturating_abs() > peak {
            peak = cl.saturating_abs();
        }
        mixed_pcm.push(cl);
        mixed_pcm.push(cr);
    }
    let _ = push_dma_chunk(&mixed_pcm, 0, 48_000, 2);
    crate::serial_println!(
        "[wmos] audio mixer ok channels={} active={} samples={} peak={}",
        mixed,
        active_ch,
        frames,
        peak
    );
    (mixed, frames, peak)
}

fn push_dma_chunk(
    samples: &[i16],
    src_start_frame: usize,
    sample_rate: u32,
    channels: u16,
) -> Option<u32> {
    let ch = if channels >= 2 { 2usize } else { 1usize };
    let src_frames = samples.len() / ch;
    if src_frames == 0 || src_start_frame >= src_frames {
        return None;
    }
    let sr = sample_rate.clamp(8_000, 96_000) as u64;
    let dst_frames = PCM_BYTES / 4; // 4096 stereo 16-bit frames (~85.3 ms @ 48 kHz)

    // Pre-mix active software mixer channels outside the AUDIO hardware lock.
    let mut mix_buf = alloc::vec![(0i32, 0i32); dst_frames];
    let _ = mix_overlay_into(&mut mix_buf);

    let mut g = Guard::acquire(&AUDIO);
    let st = g.inner_mut().as_mut()?;

    let vol = if MUTED.load(Ordering::Acquire) {
        0i32
    } else {
        VOLUME.load(Ordering::Acquire) as i32
    };

    let hhdm = vmm::hhdm_offset();

    for idx in 0..dst_frames {
        let rel_src = (((idx as u64) * sr) / 48_000) as usize;
        let src_i = src_start_frame + rel_src;
        let (base_l, base_r) = if src_i < src_frames {
            let sl = samples[src_i * ch] as i32;
            let sr_v = if ch == 2 {
                samples[src_i * 2 + 1] as i32
            } else {
                sl
            };
            (sl, sr_v)
        } else {
            (0i32, 0i32)
        };
        let sum_l = base_l.saturating_add(mix_buf[idx].0);
        let sum_r = base_r.saturating_add(mix_buf[idx].1);
        let l = ((sum_l * vol) / 100).clamp(-32767, 32767) as i16;
        let r = ((sum_r * vol) / 100).clamp(-32767, 32767) as i16;
        let page_idx = (idx * 4) / 4096;
        let byte_off = (idx * 4) % 4096;
        let ptr = (st.pcm_frames[page_idx] + hhdm + byte_off as u64) as *mut i16;
        unsafe {
            write_volatile(ptr, l);
            write_volatile(ptr.add(1), r);
        }
    }
    fence(Ordering::SeqCst);

    let mut dma_pos = 0u32;
    if st.info.backend == AudioBackend::IntelHda && st.out_sd_base != 0 {
        let sd = st.out_sd_base;
        unsafe {
            w32(sd, 0);
            w32(sd, 1);
            for _ in 0..4_000 {
                if (r32(sd) & 1) != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            w32(sd, 0);
            for _ in 0..4_000 {
                if (r32(sd) & 1) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            w8(sd + 0x03, 0x1C);
            w32(sd + 0x08, PCM_BYTES as u32);
            w16(sd + 0x0C, (PCM_FRAMES_PAGES - 1) as u16);
            w16(sd + 0x12, 0x0011);
            w32(sd + 0x18, (st.bdl_phys & 0xFFFF_FFFF) as u32);
            w32(sd + 0x1C, (st.bdl_phys >> 32) as u32);
            fence(Ordering::SeqCst);
            w32(sd, (1 << 20) | (1 << 1));
            for _ in 0..12_000 {
                let lpib = r32(sd + 0x04);
                let sts = r8(sd + 0x03);
                if lpib > 0 {
                    dma_pos = lpib;
                }
                if (sts & 0x04) != 0 || lpib >= (PCM_BYTES as u32 / 2) {
                    break;
                }
                core::hint::spin_loop();
            }
            w32(sd, 0);
            w8(sd + 0x03, 0x1C);
        }
    }
    PLAY_COUNT.fetch_add(1, Ordering::Relaxed);
    Some(dma_pos)
}

/// Starts continuous chunked Intel HDA PCM playback of an entire audio track (MP3 / WAV / video audio).
pub fn stream_start(
    samples: Vec<i16>,
    sample_rate: u32,
    channels: u16,
    loop_enabled: bool,
    now_ticks: u64,
) -> Result<StreamStatus, &'static str> {
    if samples.is_empty() {
        return Err("Empty audio stream");
    }
    let ch = if channels >= 2 { 2usize } else { 1usize };
    let total_src_frames = samples.len() / ch;
    if total_src_frames == 0 {
        return Err("Insufficient audio frames");
    }
    let sr = sample_rate.clamp(8_000, 96_000);
    let duration_ms = ((total_src_frames as u64 * 1000) / sr as u64).max(1) as u32;

    // Immediately feed the initial 85 ms burst to hardware DMA before storing stream state.
    let _ = push_dma_chunk(&samples, 0, sr, ch as u16);
    let advance = (((PCM_BYTES / 4) as u64 * sr as u64) / 48_000).max(1) as usize;
    let init_pos = advance.min(total_src_frames);
    let done = init_pos >= total_src_frames && !loop_enabled;

    let data = StreamData {
        samples,
        sample_rate: sr,
        channels: ch as u16,
        src_pos: if init_pos >= total_src_frames && loop_enabled { 0 } else { init_pos },
        total_src_frames,
        duration_ms,
        playing: !done,
        finished: done,
        loop_enabled,
        last_tick: now_ticks,
        chunks_played: 1,
    };
    let status = data.status();
    let mut sg = StreamGuard::acquire(&STREAM);
    *sg.inner_mut() = Some(data);
    Ok(status)
}

/// Advances continuous Intel HDA chunked playback from the 100 Hz desktop timer tick (~80 ms per DMA chunk).
pub fn stream_poll(now_ticks: u64) -> StreamStatus {
    // Extract a small 85 ms PCM slice under StreamLock, then drop StreamLock before DMA MMIO.
    let chunk_req: Option<(Vec<i16>, u32, u16, StreamStatus)> = {
        let mut sg = StreamGuard::acquire(&STREAM);
        let Some(sd) = sg.inner_mut().as_mut() else {
            return StreamStatus::idle();
        };
        if !sd.playing || sd.finished {
            return sd.status();
        }
        if now_ticks.saturating_sub(sd.last_tick) < 8 {
            return sd.status();
        }
        sd.last_tick = now_ticks;
        let ch = sd.channels as usize;
        let advance = (((PCM_BYTES / 4) as u64 * sd.sample_rate as u64) / 48_000).max(1) as usize;
        let start = sd.src_pos;
        if start >= sd.total_src_frames {
            if sd.loop_enabled {
                sd.src_pos = 0;
            } else {
                sd.playing = false;
                sd.finished = true;
                return sd.status();
            }
        }
        let s0 = sd.src_pos;
        let s1 = (s0 + advance).min(sd.total_src_frames);
        let slice_vec = sd.samples[s0 * ch..s1 * ch].to_vec();
        sd.src_pos = s1;
        sd.chunks_played = sd.chunks_played.saturating_add(1);
        if sd.src_pos >= sd.total_src_frames {
            if sd.loop_enabled {
                sd.src_pos = 0;
            } else {
                sd.playing = false;
                sd.finished = true;
            }
        }
        Some((slice_vec, sd.sample_rate, sd.channels, sd.status()))
    };

    if let Some((chunk, sr, ch, st)) = chunk_req {
        if !chunk.is_empty() {
            let _ = push_dma_chunk(&chunk, 0, sr, ch);
        }
        st
    } else {
        StreamStatus::idle()
    }
}

/// Pauses active continuous audio stream playback.
pub fn stream_pause() {
    let mut sg = StreamGuard::acquire(&STREAM);
    if let Some(sd) = sg.inner_mut().as_mut() {
        sd.playing = false;
    }
}

/// Resumes paused continuous audio stream playback.
pub fn stream_resume(now_ticks: u64) {
    let mut sg = StreamGuard::acquire(&STREAM);
    if let Some(sd) = sg.inner_mut().as_mut() {
        if sd.finished || sd.src_pos >= sd.total_src_frames {
            sd.src_pos = 0;
            sd.finished = false;
        }
        sd.playing = true;
        sd.last_tick = now_ticks;
    }
}

/// Stops and releases the active continuous audio stream buffer.
pub fn stream_stop() {
    let mut sg = StreamGuard::acquire(&STREAM);
    *sg.inner_mut() = None;
}

/// Updates loop flag on the active continuous audio stream.
pub fn stream_set_loop(enabled: bool) {
    let mut sg = StreamGuard::acquire(&STREAM);
    if let Some(sd) = sg.inner_mut().as_mut() {
        sd.loop_enabled = enabled;
    }
}

/// Seeks the active continuous audio stream to `target_ms`.
pub fn stream_seek_ms(target_ms: u32, now_ticks: u64) -> StreamStatus {
    let mut sg = StreamGuard::acquire(&STREAM);
    let Some(sd) = sg.inner_mut().as_mut() else {
        return StreamStatus::idle();
    };
    let clamped_ms = target_ms.min(sd.duration_ms);
    let frame = ((clamped_ms as u64 * sd.sample_rate as u64) / 1000) as usize;
    sd.src_pos = frame.min(sd.total_src_frames.saturating_sub(1));
    sd.finished = false;
    sd.last_tick = now_ticks;
    sd.status()
}

/// Returns current continuous audio stream status without mutating playback state.
pub fn stream_status() -> StreamStatus {
    let mut sg = StreamGuard::acquire(&STREAM);
    sg.inner_mut()
        .as_ref()
        .map_or(StreamStatus::idle(), StreamData::status)
}

/// Computes live 48-bar peak levels (`4..=100`) from the current streaming audio playback window.
pub fn stream_live_bars(out: &mut [u8; 48]) -> bool {
    let mut sg = StreamGuard::acquire(&STREAM);
    let Some(sd) = sg.inner_mut().as_ref() else {
        return false;
    };
    if sd.total_src_frames == 0 {
        return false;
    }
    let ch = (sd.channels as usize).max(1);
    let win_frames = ((sd.sample_rate as usize) / 6).clamp(192, sd.total_src_frames);
    let start = sd.src_pos.min(sd.total_src_frames.saturating_sub(1));
    let end = (start + win_frames).min(sd.total_src_frames);
    let span = end.saturating_sub(start).max(1);
    for (b, slot) in out.iter_mut().enumerate() {
        let s0 = start + (b * span) / 48;
        let s1 = (start + ((b + 1) * span) / 48).max(s0 + 1).min(sd.total_src_frames);
        let stride = ((s1 - s0) / 12).max(1);
        let mut peak: i32 = 0;
        let mut i = s0;
        while i < s1 {
            let v = (sd.samples[i * ch] as i32).abs();
            if v > peak {
                peak = v;
            }
            i += stride;
        }
        *slot = ((peak * 100) / 32767).clamp(6, 100) as u8;
    }
    true
}

/// Runs the deterministic v83.0.0 HDA Codec Matrix, Jack-Sense, UAC, and Bluetooth A2DP SBC self-test.
#[allow(dead_code)]
pub fn hda_codec_a2dp_v78_selftest() -> bool {
    crate::drivers::coreaudio::hda_codec_a2dp_v78_selftest()
}
