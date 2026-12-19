//! Unified cross-architecture Hardware Abstraction Layer (HAL) traits for WMOS.
//!
//! All traits are `#![no_std]`, integer-only, and free of architecture-specific
//! instructions so both `x86_64` and `aarch64` kernels can share drivers and core logic.

/// Target CPU architecture supported by WMOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchKind {
    X86_64,
    Aarch64,
}

impl ArchKind {
    /// Canonical lowercase architecture name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }

    /// ELF64 `e_machine` identifier for this architecture.
    pub const fn elf_machine(self) -> u16 {
        match self {
            Self::X86_64 => 62,
            Self::Aarch64 => 183,
        }
    }

    /// Standard base virtual memory page size in bytes.
    pub const fn page_size(self) -> usize {
        4096
    }

    /// Native pointer width in bits.
    pub const fn pointer_width_bits(self) -> u8 {
        64
    }
}

/// Unified error type returned by HAL operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HalError {
    NotReady,
    InvalidArgument,
    OutOfRange,
    OutOfMemory,
    AlreadyMapped,
    NotMapped,
    PermissionDenied,
    IoError,
    Unsupported,
}

/// Serial UART / debug console abstraction (COM1 on x86_64, PL011 on aarch64).
pub trait HalSerial {
    /// Writes a single byte to the serial transmitter.
    fn write_byte(&mut self, byte: u8);

    /// Attempts to read a single byte from the serial receiver without blocking.
    fn read_byte(&mut self) -> Option<u8>;

    /// Returns `true` when the transmitter can accept at least one byte.
    fn is_tx_ready(&self) -> bool {
        true
    }

    /// Writes a raw byte slice sequentially.
    fn write_bytes(&mut self, data: &[u8]) {
        for &byte in data {
            self.write_byte(byte);
        }
    }

    /// Writes a UTF-8 string slice sequentially.
    fn write_str(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
    }

    /// Flushes any buffered transmit state.
    fn flush(&mut self) {}
}

/// Monotonic hardware timer abstraction (PIT/LAPIC/TSC on x86_64, Generic Timer on aarch64).
pub trait HalTimer {
    /// Returns the current monotonic tick counter.
    fn ticks(&self) -> u64;

    /// Returns the tick frequency in Hertz (ticks per second).
    fn frequency_hz(&self) -> u64;

    /// Returns elapsed whole milliseconds computed with overflow-safe integer math.
    fn elapsed_ms(&self) -> u64 {
        let freq = self.frequency_hz();
        if freq == 0 {
            return 0;
        }
        ((self.ticks() as u128) * 1_000 / (freq as u128)) as u64
    }

    /// Returns elapsed whole microseconds computed with overflow-safe integer math.
    fn elapsed_us(&self) -> u64 {
        let freq = self.frequency_hz();
        if freq == 0 {
            return 0;
        }
        ((self.ticks() as u128) * 1_000_000 / (freq as u128)) as u64
    }

    /// Returns elapsed whole nanoseconds computed with overflow-safe integer math.
    fn elapsed_ns(&self) -> u64 {
        let freq = self.frequency_hz();
        if freq == 0 {
            return 0;
        }
        ((self.ticks() as u128) * 1_000_000_000 / (freq as u128)) as u64
    }

    /// Converts a duration in milliseconds to whole timer ticks.
    fn ticks_for_ms(&self, ms: u64) -> u64 {
        let freq = self.frequency_hz();
        ((ms as u128) * (freq as u128) / 1_000) as u64
    }

    /// Arms a one-shot timer interrupt `delta_ticks` in the future, if supported.
    fn arm_oneshot(&mut self, _delta_ticks: u64) -> Result<(), HalError> {
        Err(HalError::Unsupported)
    }
}

/// Sector-addressed storage device abstraction (VirtIO-Blk, AHCI, NVMe).
pub trait HalBlockDevice {
    /// Logical sector size in bytes (typically 512 or 4096).
    fn sector_size(&self) -> usize;

    /// Total number of addressable logical sectors.
    fn sector_count(&self) -> u64;

    /// Reads a single sector at `lba` into `buf` (`buf.len() >= sector_size()`).
    fn read_sector(&self, lba: u64, buf: &mut [u8]) -> Result<(), HalError>;

    /// Writes a single sector at `lba` from `buf` (`buf.len() >= sector_size()`).
    fn write_sector(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError>;

    /// Flushes volatile device write caches.
    fn flush(&mut self) -> Result<(), HalError> {
        Ok(())
    }

    /// Returns total device capacity in bytes, saturating on overflow.
    fn total_bytes(&self) -> u64 {
        self.sector_count().saturating_mul(self.sector_size() as u64)
    }

    /// Reads `count` contiguous sectors starting at `start_lba` into `buf`.
    fn read_sectors(&self, start_lba: u64, count: u64, buf: &mut [u8]) -> Result<(), HalError> {
        let sec_size = self.sector_size();
        if sec_size == 0 {
            return Err(HalError::InvalidArgument);
        }
        let end_lba = start_lba.checked_add(count).ok_or(HalError::OutOfRange)?;
        if end_lba > self.sector_count() {
            return Err(HalError::OutOfRange);
        }
        let count_usize = usize::try_from(count).map_err(|_| HalError::OutOfRange)?;
        let needed = count_usize
            .checked_mul(sec_size)
            .ok_or(HalError::OutOfRange)?;
        if buf.len() < needed {
            return Err(HalError::InvalidArgument);
        }
        for i in 0..count_usize {
            let offset = i * sec_size;
            self.read_sector(start_lba + i as u64, &mut buf[offset..offset + sec_size])?;
        }
        Ok(())
    }

    /// Writes `count` contiguous sectors starting at `start_lba` from `buf`.
    fn write_sectors(&mut self, start_lba: u64, count: u64, buf: &[u8]) -> Result<(), HalError> {
        let sec_size = self.sector_size();
        if sec_size == 0 {
            return Err(HalError::InvalidArgument);
        }
        let end_lba = start_lba.checked_add(count).ok_or(HalError::OutOfRange)?;
        if end_lba > self.sector_count() {
            return Err(HalError::OutOfRange);
        }
        let count_usize = usize::try_from(count).map_err(|_| HalError::OutOfRange)?;
        let needed = count_usize
            .checked_mul(sec_size)
            .ok_or(HalError::OutOfRange)?;
        if buf.len() < needed {
            return Err(HalError::InvalidArgument);
        }
        for i in 0..count_usize {
            let offset = i * sec_size;
            self.write_sector(start_lba + i as u64, &buf[offset..offset + sec_size])?;
        }
        Ok(())
    }
}

/// Linear framebuffer geometry descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayInfo {
    pub width: u32,
    pub height: u32,
    pub stride_pixels: u32,
    pub bpp: u8,
}

/// Linear ARGB framebuffer display abstraction (Limine FB, VirtIO-GPU, KMS).
pub trait HalDisplay {
    /// Returns framebuffer dimensions and pixel stride.
    fn info(&self) -> DisplayInfo;

    /// Plots a single 32-bit ARGB pixel at `(x, y)`. Out-of-bounds writes must be ignored.
    fn put_pixel(&mut self, x: u32, y: u32, argb: u32);

    /// Flushes dirty regions to the scanout device.
    fn present(&mut self) -> Result<(), HalError> {
        Ok(())
    }

    /// Fills a clipped rectangle `[x, x + w) x [y, y + h)` with `argb`.
    fn fill_rect(&mut self, x: u32, y: u32, w: u32, h: u32, argb: u32) {
        let info = self.info();
        if x >= info.width || y >= info.height || w == 0 || h == 0 {
            return;
        }
        let x_end = x.saturating_add(w).min(info.width);
        let y_end = y.saturating_add(h).min(info.height);
        for py in y..y_end {
            for px in x..x_end {
                self.put_pixel(px, py, argb);
            }
        }
    }

    /// Clears the entire framebuffer with `argb`.
    fn clear(&mut self, argb: u32) {
        let info = self.info();
        self.fill_rect(0, 0, info.width, info.height, argb);
    }
}

/// Cross-architecture virtual memory page permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PagePerms {
    pub read: bool,
    pub write: bool,
    pub exec: bool,
    pub user: bool,
}

impl PagePerms {
    /// Kernel read-only data page.
    pub const KERNEL_RO: Self = Self::new(true, false, false, false);
    /// Kernel read-write data page.
    pub const KERNEL_RW: Self = Self::new(true, true, false, false);
    /// Kernel read-execute code page.
    pub const KERNEL_RX: Self = Self::new(true, false, true, false);
    /// User-space read-only data page.
    pub const USER_RO: Self = Self::new(true, false, false, true);
    /// User-space read-write data/stack/heap page.
    pub const USER_RW: Self = Self::new(true, true, false, true);
    /// User-space read-execute code page.
    pub const USER_RX: Self = Self::new(true, false, true, true);

    /// Constructs a new `PagePerms` descriptor.
    pub const fn new(read: bool, write: bool, exec: bool, user: bool) -> Self {
        Self {
            read,
            write,
            exec,
            user,
        }
    }

    /// Returns `true` if both `write` and `exec` are set (violating W^X).
    pub const fn violates_wx(self) -> bool {
        self.write && self.exec
    }

    /// Returns `true` if the permissions respect W^X (`!(write && exec)`).
    pub const fn is_wx_safe(self) -> bool {
        !self.violates_wx()
    }
}

/// Cross-architecture page-table address space abstraction (4-level x86_64 / aarch64 TTBR).
pub trait HalAddressSpace {
    /// Returns the CPU architecture owning this address space.
    fn arch(&self) -> ArchKind;

    /// Returns the page granularity in bytes.
    fn page_size(&self) -> usize {
        self.arch().page_size()
    }

    /// Maps a single page-aligned `vaddr` to `paddr` with `perms`.
    fn map_page(&mut self, vaddr: u64, paddr: u64, perms: PagePerms) -> Result<(), HalError>;

    /// Unmaps `vaddr` and returns its previously mapped physical address.
    fn unmap_page(&mut self, vaddr: u64) -> Result<u64, HalError>;

    /// Translates `vaddr` to its mapped `(paddr, PagePerms)` if present.
    fn translate(&self, vaddr: u64) -> Option<(u64, PagePerms)>;

    /// Invalidates any TLB entry caching `vaddr`.
    fn flush_tlb_page(&mut self, _vaddr: u64) {}

    /// Invalidates all TLB entries for this address space.
    fn flush_tlb_all(&mut self) {}

    /// Maps a single page while enforcing W^X (`write && exec` is rejected).
    fn map_page_strict_wx(
        &mut self,
        vaddr: u64,
        paddr: u64,
        perms: PagePerms,
    ) -> Result<(), HalError> {
        let page_size = self.page_size() as u64;
        if page_size == 0 || (vaddr & (page_size - 1)) != 0 || (paddr & (page_size - 1)) != 0 {
            return Err(HalError::InvalidArgument);
        }
        if perms.violates_wx() {
            return Err(HalError::PermissionDenied);
        }
        self.map_page(vaddr, paddr, perms)
    }

    /// Atomically maps `pages` contiguous pages with W^X enforcement, rolling back on error.
    fn map_range_strict_wx(
        &mut self,
        vaddr_start: u64,
        paddr_start: u64,
        pages: u64,
        perms: PagePerms,
    ) -> Result<(), HalError> {
        let page_size = self.page_size() as u64;
        if page_size == 0 {
            return Err(HalError::InvalidArgument);
        }
        let span = pages.checked_mul(page_size).ok_or(HalError::OutOfRange)?;
        vaddr_start.checked_add(span).ok_or(HalError::OutOfRange)?;
        paddr_start.checked_add(span).ok_or(HalError::OutOfRange)?;

        for i in 0..pages {
            let offset = i * page_size;
            if let Err(err) =
                self.map_page_strict_wx(vaddr_start + offset, paddr_start + offset, perms)
            {
                for j in 0..i {
                    let _ = self.unmap_page(vaddr_start + j * page_size);
                }
                return Err(err);
            }
        }
        Ok(())
    }
}
