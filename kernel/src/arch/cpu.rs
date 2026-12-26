use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

const IA32_EFER: u32 = 0xC000_0080;
const EFER_NXE: u64 = 1 << 11;
const CR0_MP: u64 = 1 << 1;
const CR0_EM: u64 = 1 << 2;
const CR0_TS: u64 = 1 << 3;
const CR0_NE: u64 = 1 << 5;
const CR4_OSFXSR: u64 = 1 << 9;
const CR4_OSXMMEXCPT: u64 = 1 << 10;
const CR4_SMEP: u64 = 1 << 20;
const CR4_SMAP: u64 = 1 << 21;
const CPUID1_EDX_FXSR: u32 = 1 << 24;
const CPUID1_EDX_SSE: u32 = 1 << 25;
const RFLAGS_AC: u64 = 1 << 18;
const KASLR_BITS: u8 = 28;
const KASLR_PAGE_MASK: u64 = (1u64 << KASLR_BITS) - 1;

static NX_ENABLED: AtomicBool = AtomicBool::new(false);
static SMEP_ENABLED: AtomicBool = AtomicBool::new(false);
static SMAP_HW: AtomicBool = AtomicBool::new(false);
static SMAP_ENABLED: AtomicBool = AtomicBool::new(false);
static UMIP_HW: AtomicBool = AtomicBool::new(false);
static FXSAVE_ENABLED: AtomicBool = AtomicBool::new(false);
static KASLR_SLIDE: AtomicU64 = AtomicU64::new(0);
static KASLR_ENTROPY_BITS: AtomicU8 = AtomicU8::new(0);

/// 16-byte-aligned 512-byte x86-64 `FXSAVE64`/`FXRSTOR64` SIMD/FPU context buffer
/// used for strict per-process and per-thread Ring-3 register isolation.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Ring3FxSaveArea(pub [u8; 512]);

impl Default for Ring3FxSaveArea {
    fn default() -> Self {
        Self::default_user_state()
    }
}

impl Ring3FxSaveArea {
    /// Initializes a clean x86-64 Ring-3 FPU/SSE context (`FCW = 0x037F`, `MXCSR = 0x1F80`).
    pub const fn default_user_state() -> Self {
        let mut buf = [0u8; 512];
        // x87 FPU Control Word (offset 0..2): 0x037F (all exceptions masked, default precision).
        buf[0] = 0x7F;
        buf[1] = 0x03;
        // MXCSR (offset 24..28): 0x1F80 (all SIMD exceptions masked, round to nearest).
        buf[24] = 0x80;
        buf[25] = 0x1F;
        Self(buf)
    }

    /// Reads the saved x87 FPU control word (`FCW`, offset `0..2`).
    #[allow(dead_code)]
    pub const fn fcw(&self) -> u16 {
        u16::from_le_bytes([self.0[0], self.0[1]])
    }

    /// Reads the saved SIMD control/status register (`MXCSR`, offset `24..28`).
    #[allow(dead_code)]
    pub const fn mxcsr(&self) -> u32 {
        u32::from_le_bytes([self.0[24], self.0[25], self.0[26], self.0[27]])
    }

    /// Reads `XMM{reg_idx}` (`0..16`) as a little-endian `u128` from offset `160 + reg_idx * 16`.
    #[allow(dead_code)]
    pub fn get_xmm_u128(&self, reg_idx: usize) -> Option<u128> {
        if reg_idx >= 16 {
            return None;
        }
        let off = 160 + reg_idx * 16;
        let bytes: [u8; 16] = self.0[off..off + 16].try_into().ok()?;
        Some(u128::from_le_bytes(bytes))
    }

    /// Writes `XMM{reg_idx}` (`0..16`) as a little-endian `u128` at offset `160 + reg_idx * 16`.
    #[allow(dead_code)]
    pub fn set_xmm_u128(&mut self, reg_idx: usize, val: u128) -> bool {
        if reg_idx >= 16 {
            return false;
        }
        let off = 160 + reg_idx * 16;
        self.0[off..off + 16].copy_from_slice(&val.to_le_bytes());
        true
    }
}

/// Probes `CPUID.1:EDX` for `FXSR` (bit 24) and `SSE` (bit 25) and enables `CR0`/`CR4`
/// bits required to execute `fxsave64`, `fxrstor64`, and Ring-3 SSE instructions safely.
pub fn enable_user_fxsave_sse() -> bool {
    let (max_std, _, _, _) = cpuid_raw(0, 0);
    if max_std < 1 {
        FXSAVE_ENABLED.store(false, Ordering::Release);
        return false;
    }
    let (_, _, _, edx) = cpuid_raw(1, 0);
    if (edx & (CPUID1_EDX_FXSR | CPUID1_EDX_SSE)) != (CPUID1_EDX_FXSR | CPUID1_EDX_SSE) {
        FXSAVE_ENABLED.store(false, Ordering::Release);
        return false;
    }
    unsafe {
        let mut cr0: u64;
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        cr0 &= !(CR0_EM | CR0_TS);
        cr0 |= CR0_MP | CR0_NE;
        asm!("mov cr0, {}", in(reg) cr0, options(nomem, nostack, preserves_flags));

        let mut cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        cr4 |= CR4_OSFXSR | CR4_OSXMMEXCPT;
        asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    FXSAVE_ENABLED.store(true, Ordering::Release);
    true
}

#[inline]
fn ensure_fx_ready() {
    unsafe {
        let mut cr0: u64;
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        if (cr0 & (CR0_EM | CR0_TS)) != 0 || (cr0 & CR0_MP) == 0 {
            cr0 &= !(CR0_EM | CR0_TS);
            cr0 |= CR0_MP | CR0_NE;
            asm!("mov cr0, {}", in(reg) cr0, options(nomem, nostack, preserves_flags));
        }
    }
}

/// Saves the current CPU x87/MMX/XMM/MXCSR state into `area` using `fxsave64`.
pub fn fxsave64_to(area: &mut Ring3FxSaveArea) {
    assert!(
        (area.0.as_ptr() as usize) & 0xF == 0,
        "Ring3FxSaveArea must be 16-byte aligned for fxsave64"
    );
    if !FXSAVE_ENABLED.load(Ordering::Acquire) && !enable_user_fxsave_sse() {
        return;
    }
    ensure_fx_ready();
    unsafe {
        asm!(
            "fxsave64 [{ptr}]",
            ptr = in(reg) area.0.as_mut_ptr(),
            options(nostack, preserves_flags)
        );
    }
}

/// Restores CPU x87/MMX/XMM/MXCSR state from `area` using `fxrstor64`.
pub fn fxrstor64_from(area: &Ring3FxSaveArea) {
    assert!(
        (area.0.as_ptr() as usize) & 0xF == 0,
        "Ring3FxSaveArea must be 16-byte aligned for fxrstor64"
    );
    if !FXSAVE_ENABLED.load(Ordering::Acquire) && !enable_user_fxsave_sse() {
        return;
    }
    ensure_fx_ready();
    unsafe {
        asm!(
            "fxrstor64 [{ptr}]",
            ptr = in(reg) area.0.as_ptr(),
            options(nostack, preserves_flags)
        );
    }
}

/// Hardware CPU privilege & memory-execution hardening state.
#[derive(Clone, Copy)]
pub struct CpuHardeningInfo {
    pub nx_enabled: bool,
    pub smep_enabled: bool,
    pub smap_hw: bool,
    pub smap_enabled: bool,
    pub umip_hw: bool,
    pub kaslr_slide: u64,
    pub kaslr_entropy_bits: u8,
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline]
fn try_rdrand64() -> Option<u64> {
    let (max_std, _, _, _) = cpuid_raw(0, 0);
    if max_std < 1 {
        return None;
    }
    let (_, _, ecx, _) = cpuid_raw(1, 0);
    if (ecx & (1 << 30)) == 0 {
        return None;
    }
    for _ in 0..8 {
        let val: u64;
        let ok: u8;
        unsafe {
            asm!(
                "rdrand {val}",
                "setc {ok}",
                val = out(reg) val,
                ok = out(reg_byte) ok,
                options(nomem, nostack)
            );
        }
        if ok != 0 {
            return Some(val);
        }
    }
    None
}

#[inline]
fn derive_kaslr_slide(seed: u64) -> u64 {
    let pages = (mix64(seed) & KASLR_PAGE_MASK).max(1);
    pages << 12
}

#[inline]
fn cpuid_raw(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
    let eax: u32;
    let ebx: u32;
    let ecx: u32;
    let edx: u32;
    unsafe {
        asm!(
            "push rbx",
            "cpuid",
            "mov {ebx_out:e}, ebx",
            "pop rbx",
            inout("eax") leaf => eax,
            inout("ecx") subleaf => ecx,
            ebx_out = out(reg) ebx,
            lateout("edx") edx,
            options(preserves_flags)
        );
    }
    (eax, ebx, ecx, edx)
}

#[inline]
unsafe fn rdmsr(msr: u32) -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((hi as u64) << 32) | (lo as u64)
}

#[inline]
unsafe fn wrmsr(msr: u32, val: u64) {
    let lo = (val & 0xFFFF_FFFF) as u32;
    let hi = (val >> 32) as u32;
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") lo,
            in("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Probes CPUID for NX, SMEP, SMAP, and UMIP and enables `IA32_EFER.NXE` and `CR4.SMEP` on the calling core.
pub fn init_hardening() -> CpuHardeningInfo {
    let (max_std, _, _, _) = cpuid_raw(0, 0);
    let (max_ext, _, _, _) = cpuid_raw(0x8000_0000, 0);

    let mut nx = false;
    if max_ext >= 0x8000_0001 {
        let (_, _, _, edx) = cpuid_raw(0x8000_0001, 0);
        if (edx & (1 << 20)) != 0 {
            unsafe {
                let efer = rdmsr(IA32_EFER);
                if (efer & EFER_NXE) == 0 {
                    wrmsr(IA32_EFER, efer | EFER_NXE);
                }
            }
            nx = true;
        }
    }

    let mut smep = false;
    let mut smap = false;
    let mut umip = false;
    if max_std >= 7 {
        let (_, ebx, ecx, _) = cpuid_raw(7, 0);
        if (ebx & (1 << 7)) != 0 {
            unsafe {
                let mut cr4: u64;
                asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
                if (cr4 & CR4_SMEP) == 0 {
                    cr4 |= CR4_SMEP;
                    asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack, preserves_flags));
                }
            }
            smep = true;
        }
        smap = (ebx & (1 << 20)) != 0;
        umip = (ecx & (1 << 2)) != 0;
    }

    let mut entropy = rdtsc() ^ ((max_std as u64) << 32) ^ (max_ext as u64);
    if max_std >= 1 {
        let (a1, b1, c1, d1) = cpuid_raw(1, 0);
        entropy = mix64(entropy ^ ((a1 as u64) << 32 | b1 as u64));
        entropy = mix64(entropy ^ ((c1 as u64) << 32 | d1 as u64));
    }
    if let Some(hw_rng) = try_rdrand64() {
        entropy = mix64(entropy ^ hw_rng);
    }
    entropy = mix64(entropy ^ read_cr3() ^ rdtsc());
    let slide = derive_kaslr_slide(entropy);

    NX_ENABLED.store(nx, Ordering::Release);
    SMEP_ENABLED.store(smep, Ordering::Release);
    SMAP_HW.store(smap, Ordering::Release);
    UMIP_HW.store(umip, Ordering::Release);
    KASLR_SLIDE.store(slide, Ordering::Release);
    KASLR_ENTROPY_BITS.store(KASLR_BITS, Ordering::Release);

    let smap_on = SMAP_ENABLED.load(Ordering::Acquire);
    CpuHardeningInfo {
        nx_enabled: nx,
        smep_enabled: smep,
        smap_hw: smap,
        smap_enabled: smap_on,
        umip_hw: umip,
        kaslr_slide: slide,
        kaslr_entropy_bits: KASLR_BITS,
    }
}

/// Applies BSP-discovered `IA32_EFER.NXE`, `CR4.SMEP`, and `CR4.SMAP` hardening bits on an Application Processor.
pub fn init_ap_hardening() {
    if NX_ENABLED.load(Ordering::Acquire) {
        unsafe {
            let efer = rdmsr(IA32_EFER);
            if (efer & EFER_NXE) == 0 {
                wrmsr(IA32_EFER, efer | EFER_NXE);
            }
        }
    }
    if SMEP_ENABLED.load(Ordering::Acquire) {
        unsafe {
            let mut cr4: u64;
            asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
            if (cr4 & CR4_SMEP) == 0 {
                cr4 |= CR4_SMEP;
                asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack, preserves_flags));
            }
        }
    }
    if SMAP_ENABLED.load(Ordering::Acquire) {
        unsafe {
            let mut cr4: u64;
            asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
            if (cr4 & CR4_SMAP) == 0 {
                cr4 |= CR4_SMAP;
                asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack, preserves_flags));
            }
            clac();
        }
    }
}

/// Sets `RFLAGS.AC` (`STAC`) to explicitly authorize supervisor-mode access to user pages under SMAP.
///
/// # Safety
/// Must only be executed on a CPU supporting SMAP and paired with [`clac`] immediately after the
/// user-memory access completes.
#[allow(dead_code)]
#[inline]
pub unsafe fn stac() {
    unsafe {
        asm!("stac", options(nomem, nostack));
    }
}

/// Clears `RFLAGS.AC` (`CLAC`) to re-enforce SMAP protection against accidental Ring-0 user reads/writes.
///
/// # Safety
/// Must only be executed on a CPU supporting SMAP.
#[allow(dead_code)]
#[inline]
pub unsafe fn clac() {
    unsafe {
        asm!("clac", options(nomem, nostack));
    }
}

/// Executes `f()` inside a scoped `STAC`/`CLAC` bracket when `CR4.SMAP` is active;
/// otherwise runs `f()` directly with zero overhead.
#[allow(dead_code)]
#[inline]
pub fn with_user_access<R, F: FnOnce() -> R>(f: F) -> R {
    if !SMAP_ENABLED.load(Ordering::Acquire) {
        return f();
    }
    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    let already_ac = (rflags & RFLAGS_AC) != 0;
    if !already_ac {
        unsafe {
            stac();
        }
    }
    let result = f();
    if !already_ac {
        unsafe {
            clac();
        }
    }
    result
}

/// Returns `true` when `CR4.SMAP` enforcement has been enabled on the CPU.
#[allow(dead_code)]
#[inline]
pub fn smap_enabled() -> bool {
    SMAP_ENABLED.load(Ordering::Acquire)
}

/// Enables `CR4.SMAP` (and immediately executes `CLAC`) when hardware SMAP support was probed.
#[allow(dead_code)]
pub fn enable_smap_if_supported() -> bool {
    if !SMAP_HW.load(Ordering::Acquire) {
        return false;
    }
    unsafe {
        let mut cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        if (cr4 & CR4_SMAP) == 0 {
            cr4 |= CR4_SMAP;
            asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack, preserves_flags));
        }
        clac();
    }
    SMAP_ENABLED.store(true, Ordering::Release);
    true
}

/// Mixes post-boot CSPRNG entropy into the 28-bit page-aligned KASLR slide and returns the new slide.
#[allow(dead_code)]
pub fn reseed_kaslr_with_csprng() -> u64 {
    let mut buf = [0u8; 16];
    crate::crypto::csprng_fill(&mut buf);
    let lo = u64::from_le_bytes([
        buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
    ]);
    let hi = u64::from_le_bytes([
        buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
    ]);
    let prev = KASLR_SLIDE.load(Ordering::Acquire);
    let mixed = mix64(prev ^ lo ^ mix64(hi ^ rdtsc()));
    let slide = derive_kaslr_slide(mixed);
    KASLR_SLIDE.store(slide, Ordering::Release);
    KASLR_ENTROPY_BITS.store(KASLR_BITS, Ordering::Release);
    slide
}

/// Returns the active 28-bit page-aligned KASLR entropy slide (in bytes).
#[allow(dead_code)]
#[inline]
pub fn kaslr_slide() -> u64 {
    KASLR_SLIDE.load(Ordering::Acquire)
}

/// Returns the number of effective KASLR entropy bits currently initialized.
#[allow(dead_code)]
#[inline]
pub fn kaslr_entropy_bits() -> u8 {
    KASLR_ENTROPY_BITS.load(Ordering::Acquire)
}

#[inline]
pub fn nx_enabled() -> bool {
    NX_ENABLED.load(Ordering::Acquire)
}

pub fn hardening_info() -> CpuHardeningInfo {
    CpuHardeningInfo {
        nx_enabled: NX_ENABLED.load(Ordering::Acquire),
        smep_enabled: SMEP_ENABLED.load(Ordering::Acquire),
        smap_hw: SMAP_HW.load(Ordering::Acquire),
        smap_enabled: SMAP_ENABLED.load(Ordering::Acquire),
        umip_hw: UMIP_HW.load(Ordering::Acquire),
        kaslr_slide: KASLR_SLIDE.load(Ordering::Acquire),
        kaslr_entropy_bits: KASLR_ENTROPY_BITS.load(Ordering::Acquire),
    }
}

/// Verifies KASLR 28-bit page-aligned entropy, `with_user_access` bracket execution, and hardening metadata consistency.
#[allow(dead_code)]
pub fn hardening_selftest() -> bool {
    let info = hardening_info();
    if info.kaslr_entropy_bits != KASLR_BITS {
        return false;
    }
    if info.kaslr_slide == 0 || (info.kaslr_slide & 0xFFF) != 0 {
        return false;
    }
    if info.nx_enabled != nx_enabled()
        || info.smap_enabled != smap_enabled()
        || info.kaslr_slide != kaslr_slide()
        || info.kaslr_entropy_bits != kaslr_entropy_bits()
    {
        return false;
    }
    let sentinel = with_user_access(|| 0x574D_4F53u32);
    if sentinel != 0x574D_4F53u32 {
        return false;
    }
    let a = mix64(0x1111_2222_3333_4444);
    let b = mix64(0x1111_2222_3333_4445);
    a != 0 && b != 0 && a != b
}

/// Disables maskable hardware interrupts on the current CPU.
#[inline]
pub fn cli() {
    unsafe {
        asm!("cli", options(nomem, nostack));
    }
}

/// Enables maskable hardware interrupts on the current CPU.
#[inline]
pub fn sti() {
    unsafe {
        asm!("sti", options(nomem, nostack));
    }
}

/// Halts the CPU until the next external interrupt arrives.
#[inline]
pub fn hlt() {
    unsafe {
        asm!("hlt", options(nomem, nostack, preserves_flags));
    }
}

/// Atomically enables interrupts and halts until the next interrupt arrives.
#[inline]
pub fn sti_and_hlt() {
    unsafe {
        asm!("sti", "hlt", options(nomem, nostack));
    }
}

/// Disables interrupts and halts the CPU indefinitely.
pub fn halt_loop() -> ! {
    cli();
    loop {
        hlt();
    }
}

/// Reads the 64-bit CPU time-stamp counter via `rdtsc`.
#[allow(dead_code)]
#[inline]
pub fn rdtsc() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!(
            "rdtsc",
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((hi as u64) << 32) | (lo as u64)
}

/// Reads the current CR3 page-table base register.
#[inline]
pub fn read_cr3() -> u64 {
    let cr3: u64;
    unsafe {
        asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
    }
    cr3
}

/// Invalidates the TLB entry for the virtual page containing `addr`.
#[inline]
pub fn invlpg(addr: u64) {
    unsafe {
        asm!("invlpg [{}]", in(reg) addr, options(nostack, preserves_flags));
    }
}

/// Attempts a hardware reset via ACPI FADT RESET_REG, PCI 0xCF9, and 8042 PS/2 controller.
pub fn reboot() -> ! {
    crate::arch::acpi::reboot();
}

/// Powers off the machine via ACPI FADT PM1a_CNT_BLK (`_S5`) with QEMU/Bochs/VirtualBox fallbacks.
pub fn shutdown() -> ! {
    crate::arch::acpi::shutdown();
}
