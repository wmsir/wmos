//! Deterministic in-kernel fuzzing and memory-leak stress suite (`user/fuzz.rs`).
//!
//! Exercises live `#![no_std]` parsers across ELF64 loading (`elf::inspect_elf`),
//! image decoders (`png::decode_png`, `png::inflate_raw`, `png::decompress_gzip`,
//! `jpeg::decode_jpeg`, `gif::decode_gif`, `gif::decode_gif_frames`), network wire
//! parsers (`tcp::parse_tcp_options`, `ipv6::parse_ipv6_packet`, NDP `parse_*`,
//! `http2::decode_frame`, `http2::hpack_decode_headers`), and X.509/PEM certificate
//! parsers (`x509::parse_der`, `ca::verify_chain`), while verifying zero panics,
//! zero leaked PMM physical frames, and bounded/zero heap growth.

use alloc::vec;
use alloc::vec::Vec;

use crate::arch::rtc;
use crate::crypto::{ca, x509};
use crate::gfx::color::Color;
use crate::gfx::{gif, jpeg, png};
use crate::mem::{heap, pmm};
use crate::net::{http2, ipv6, tcp};
use crate::serial_println;
use crate::user::elf;

/// Default round count executed by [`run_fuzz_suite`] when `0` is passed.
#[allow(dead_code)]
pub const DEFAULT_FUZZ_ROUNDS: usize = 64;
/// Minimum clamped round count for [`run_fuzz_suite`].
#[allow(dead_code)]
pub const MIN_FUZZ_ROUNDS: usize = 16;
/// Maximum clamped round count for [`run_fuzz_suite`].
#[allow(dead_code)]
pub const MAX_FUZZ_ROUNDS: usize = 512;

/// Default deterministic seed (`"WMOSFUZZ"`).
#[allow(dead_code)]
pub const DEFAULT_FUZZ_SEED: u64 = 0x574D_4F53_4655_5A5A;

const MAX_HEAP_DRIFT_BYTES: i64 = 4096;

/// Deterministic Xorshift64* PRNG used to generate repeatable mutation corpora.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FuzzRng {
    state: u64,
}

#[allow(dead_code)]
impl FuzzRng {
    /// Creates a new Xorshift64* generator from `seed` (zero seeds map to a non-zero constant).
    pub const fn new(seed: u64) -> Self {
        let init = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        Self { state: init }
    }

    /// Advances the Xorshift64* state and returns the next pseudorandom `u64`.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    #[inline]
    pub fn next_u16(&mut self) -> u16 {
        (self.next_u64() >> 48) as u16
    }

    #[inline]
    pub fn next_u8(&mut self) -> u8 {
        (self.next_u64() >> 56) as u8
    }

    /// Returns a value in `0..bound` (or `0` if `bound == 0`).
    #[inline]
    pub fn range(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    /// Fills `dst` with deterministic pseudorandom bytes.
    pub fn fill_bytes(&mut self, dst: &mut [u8]) {
        let mut i = 0usize;
        while i < dst.len() {
            let word = self.next_u64().to_le_bytes();
            let take = (dst.len() - i).min(8);
            dst[i..i + take].copy_from_slice(&word[..take]);
            i += take;
        }
    }

    /// Applies deterministic mutations (bit flips, boundary byte injection, truncation,
    /// or byte splicing) within `buf[protect_prefix..]`.
    pub fn mutate_tail(&mut self, buf: &mut Vec<u8>, protect_prefix: usize) {
        if buf.len() <= protect_prefix {
            return;
        }
        let ops = 1 + self.range(4);
        for _ in 0..ops {
            let span = buf.len().saturating_sub(protect_prefix);
            if span == 0 {
                break;
            }
            match self.range(5) {
                0 => {
                    // Single bit flip
                    let idx = protect_prefix + self.range(span);
                    let bit = 1u8 << (self.next_u8() & 7);
                    buf[idx] ^= bit;
                }
                1 => {
                    // Interesting boundary byte injection
                    const INTERESTING: [u8; 8] = [0x00, 0x01, 0x7E, 0x7F, 0x80, 0xFE, 0xFF, 0x20];
                    let idx = protect_prefix + self.range(span);
                    buf[idx] = INTERESTING[self.range(INTERESTING.len())];
                }
                2 => {
                    // Truncate tail to exercise EOF bounds checks
                    let new_len = protect_prefix + self.range(span);
                    buf.truncate(new_len);
                }
                3 => {
                    // Overwrite short 1..=4 byte window with random bytes
                    let idx = protect_prefix + self.range(span);
                    let width = (1 + self.range(4)).min(buf.len() - idx);
                    for j in 0..width {
                        buf[idx + j] = self.next_u8();
                    }
                }
                _ => {
                    // Append short bounded random suffix
                    if buf.len() < 512 {
                        let extra = 1 + self.range(16);
                        for _ in 0..extra {
                            buf.push(self.next_u8());
                        }
                    }
                }
            }
        }
    }
}

/// Summary report returned by [`run_fuzz_suite`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FuzzReport {
    pub total_cases: u64,
    pub elf_cases: u64,
    pub image_cases: u64,
    pub net_cases: u64,
    pub crypto_cases: u64,
    pub crashes: u64,
    pub pmm_leak_frames: i64,
    pub heap_leak_bytes: i64,
    pub passed: bool,
}

#[inline]
fn put_u16_le(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn put_u32_le(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn put_u64_le(buf: &mut [u8], off: usize, val: u64) {
    buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn put_u32_be(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_be_bytes());
}

/// Builds a minimal ELF64 header with optional valid or boundary-violating program headers.
fn build_elf_case(rng: &mut FuzzRng, round: usize) -> Vec<u8> {
    match round % 5 {
        0 => {
            // Short / truncated / random magic corpus
            let len = rng.range(72);
            let mut buf = vec![0u8; len];
            rng.fill_bytes(&mut buf);
            if len >= 4 && (round & 1) == 0 {
                buf[0..4].copy_from_slice(b"\x7FELF");
            }
            buf
        }
        1 => {
            // Header boundary mutations (e_type, e_machine, e_phoff, e_phentsize, e_phnum)
            let mut buf = vec![0u8; 128];
            buf[0..4].copy_from_slice(b"\x7FELF");
            buf[4] = 2; // ELFCLASS64
            buf[5] = 1; // ELFDATA2LSB
            put_u16_le(&mut buf, 16, if (round & 1) == 0 { 2 } else { 3 });
            put_u16_le(&mut buf, 18, 62); // EM_X86_64
            put_u64_le(&mut buf, 32, 64); // e_phoff
            put_u16_le(&mut buf, 54, 56); // e_phentsize
            put_u16_le(&mut buf, 56, 1); // e_phnum
            match (round / 5) % 4 {
                0 => put_u64_le(&mut buf, 32, u64::MAX - 8),
                1 => put_u16_le(&mut buf, 54, 16),
                2 => put_u16_le(&mut buf, 56, 200),
                _ => rng.mutate_tail(&mut buf, 4),
            }
            buf
        }
        2 => {
            // PT_LOAD segment boundary rejection cases (memsz < filesz, >= USER_ADDR_CEIL, overflow)
            let mut buf = vec![0u8; 160];
            buf[0..4].copy_from_slice(b"\x7FELF");
            buf[4] = 2;
            buf[5] = 1;
            put_u16_le(&mut buf, 16, 2); // ET_EXEC
            put_u16_le(&mut buf, 18, 62);
            put_u64_le(&mut buf, 32, 64);
            put_u16_le(&mut buf, 54, 56);
            put_u16_le(&mut buf, 56, 1);

            let ph = 64;
            put_u32_le(&mut buf, ph, 1); // PT_LOAD
            put_u32_le(&mut buf, ph + 4, 5); // PF_R | PF_X
            match (round / 5) % 4 {
                0 => {
                    // p_memsz < p_filesz
                    put_u64_le(&mut buf, ph + 8, 0);
                    put_u64_le(&mut buf, ph + 16, 0x40_0000);
                    put_u64_le(&mut buf, ph + 32, 128);
                    put_u64_le(&mut buf, ph + 40, 64);
                }
                1 => {
                    // p_vaddr >= USER_ADDR_CEIL
                    put_u64_le(&mut buf, ph + 8, 0);
                    put_u64_le(&mut buf, ph + 16, 0x0000_7FFF_FFFF_0000);
                    put_u64_le(&mut buf, ph + 32, 64);
                    put_u64_le(&mut buf, ph + 40, 4096);
                }
                2 => {
                    // p_offset + p_filesz past EOF
                    put_u64_le(&mut buf, ph + 8, 120);
                    put_u64_le(&mut buf, ph + 16, 0x40_0000);
                    put_u64_le(&mut buf, ph + 32, 128);
                    put_u64_le(&mut buf, ph + 40, 4096);
                }
                _ => {
                    // p_vaddr + p_memsz arithmetic overflow
                    put_u64_le(&mut buf, ph + 8, 0);
                    put_u64_le(&mut buf, ph + 16, 0x40_0000);
                    put_u64_le(&mut buf, ph + 32, 32);
                    put_u64_le(&mut buf, ph + 40, u64::MAX - 0x1000);
                }
            }
            buf
        }
        3 => {
            // Mappable 1-page ET_EXEC stressing real UserAddressSpace allocation + Drop reclamation
            let mut buf = vec![0u8; 256];
            rng.fill_bytes(&mut buf[120..256]);
            buf[0..4].copy_from_slice(b"\x7FELF");
            buf[4] = 2;
            buf[5] = 1;
            put_u16_le(&mut buf, 16, 2); // ET_EXEC
            put_u16_le(&mut buf, 18, 62);
            put_u64_le(&mut buf, 32, 64);
            put_u16_le(&mut buf, 54, 56);
            put_u16_le(&mut buf, 56, 1);

            let ph = 64;
            put_u32_le(&mut buf, ph, 1); // PT_LOAD
            put_u32_le(&mut buf, ph + 4, 4 | ((rng.next_u32() & 3))); // R + optional W/X
            put_u64_le(&mut buf, ph + 8, 0);
            put_u64_le(&mut buf, ph + 16, 0x40_0000 + ((rng.range(4) as u64) * 4096));
            put_u64_le(&mut buf, ph + 32, 256);
            put_u64_le(&mut buf, ph + 40, 4096);
            buf
        }
        _ => {
            // Mappable 1-page ET_DYN with PT_LOAD + PT_DYNAMIC exercising dynamic symbol/table parsing
            let mut buf = vec![0u8; 512];
            buf[0..4].copy_from_slice(b"\x7FELF");
            buf[4] = 2;
            buf[5] = 1;
            put_u16_le(&mut buf, 16, 3); // ET_DYN
            put_u16_le(&mut buf, 18, 62);
            put_u64_le(&mut buf, 32, 64);
            put_u16_le(&mut buf, 54, 56);
            put_u16_le(&mut buf, 56, 2);

            // Phdr 0: PT_LOAD (maps [0..4096) at PIE_ASLR_BASE)
            let ph0 = 64;
            put_u32_le(&mut buf, ph0, 1); // PT_LOAD
            put_u32_le(&mut buf, ph0 + 4, 6); // PF_R | PF_W
            put_u64_le(&mut buf, ph0 + 8, 0);
            put_u64_le(&mut buf, ph0 + 16, 0);
            put_u64_le(&mut buf, ph0 + 32, 512);
            put_u64_le(&mut buf, ph0 + 40, 4096);

            // Phdr 1: PT_DYNAMIC pointing to offset 0x100
            let ph1 = 64 + 56;
            put_u32_le(&mut buf, ph1, 2); // PT_DYNAMIC
            put_u32_le(&mut buf, ph1 + 4, 6);
            put_u64_le(&mut buf, ph1 + 8, 0x100);
            put_u64_le(&mut buf, ph1 + 16, 0x100);
            put_u64_le(&mut buf, ph1 + 32, 128);
            put_u64_le(&mut buf, ph1 + 40, 128);

            // Populate bounded dynamic tags at 0x100..0x180
            let strtab_off = 0x180u64;
            let symtab_off = 0x1A0u64;
            let hash_off = 0x1E0u64;
            let dyn_entries: [(i64, u64); 8] = [
                (5, strtab_off),                          // DT_STRTAB
                (6, symtab_off),                          // DT_SYMTAB
                (4, hash_off),                            // DT_HASH
                (1, (rng.range(24)) as u64),              // DT_NEEDED
                (7, 0x190),                               // DT_RELA
                (8, ((rng.range(4)) as u64) * 24),        // DT_RELASZ
                (9, 24),                                  // DT_RELAENT
                (0, 0),                                   // DT_NULL
            ];
            for (i, &(tag, val)) in dyn_entries.iter().enumerate() {
                let off = 0x100 + i * 16;
                put_u64_le(&mut buf, off, tag as u64);
                put_u64_le(&mut buf, off + 8, val);
            }
            // String table at 0x180
            buf[0x180..0x18C].copy_from_slice(b"\0libfuzz.so\0");
            // Small SYSV hash table at 0x1E0: nbucket=1, nchain=2
            put_u32_le(&mut buf, 0x1E0, 1);
            put_u32_le(&mut buf, 0x1E4, 2);
            // Mutate symbol entry bytes at 0x1A0..0x1DF safely
            rng.fill_bytes(&mut buf[0x1A0..0x1DC]);
            // Keep st_name small so strtab_va + st_name stays in lower user half
            let safe_name = (rng.range(16)) as u32;
            put_u32_le(&mut buf, 0x1B8, safe_name);
            buf
        }
    }
}

/// Builds a mutated or boundary-violating PNG buffer without triggering 4K OOM allocations.
fn build_png_case(rng: &mut FuzzRng, seed_png: &[u8], round: usize) -> Vec<u8> {
    match round % 4 {
        0 => {
            // Mutate real 4x4 PNG after IHDR (chunk lengths, IDAT zlib/DEFLATE stream, truncations)
            let mut buf = seed_png.to_vec();
            rng.mutate_tail(&mut buf, 33);
            buf
        }
        1 => {
            // Malformed IHDR dimensions / bit depth / color type / interlace rejections
            let mut buf = seed_png.to_vec();
            match (round / 4) % 5 {
                0 => put_u32_be(&mut buf, 16, 0),          // width = 0
                1 => put_u32_be(&mut buf, 20, 5000),       // height > 4096
                2 => buf[24] = 16,                         // bit_depth != 8
                3 => buf[25] = 7,                          // invalid color_type
                _ => buf[28] = 1,                          // interlace != 0
            }
            buf
        }
        2 => {
            // Chunk length overflow / truncated header / invalid PLTE
            let mut buf = Vec::with_capacity(64);
            buf.extend_from_slice(b"\x89PNG\r\n\x1a\n");
            let bad_len = match (round / 4) % 3 {
                0 => u32::MAX,
                1 => 0x0010_0000,
                _ => 5,
            };
            buf.extend_from_slice(&bad_len.to_be_bytes());
            buf.extend_from_slice(if (round & 1) == 0 { b"IHDR" } else { b"PLTE" });
            let tail_len = rng.range(32);
            for _ in 0..tail_len {
                buf.push(rng.next_u8());
            }
            buf
        }
        _ => {
            // Random short buffer with or without PNG signature
            let len = rng.range(48);
            let mut buf = vec![0u8; len];
            rng.fill_bytes(&mut buf);
            if len >= 8 && (round & 1) == 0 {
                buf[0..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
            }
            buf
        }
    }
}

/// Builds a mutated or boundary-violating JPEG buffer while keeping valid SOF0 dims small.
fn build_jpeg_case(rng: &mut FuzzRng, seed_jpeg: &[u8], round: usize) -> Vec<u8> {
    match round % 4 {
        0 => {
            // Mutate entropy-coded scan tail of a real small 8x8 JPEG (keeping SOF0 dims safe)
            let mut buf = seed_jpeg.to_vec();
            let protect = (buf.len() / 2).min(buf.len());
            rng.mutate_tail(&mut buf, protect);
            buf
        }
        1 => {
            // Malformed marker / SOF2 progressive / oversized SOF0 / truncated DHT & DQT
            let mut buf = Vec::with_capacity(96);
            buf.extend_from_slice(&[0xFF, 0xD8]);
            match (round / 4) % 5 {
                0 => {
                    // Progressive SOF2 rejection
                    buf.extend_from_slice(&[0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00]);
                }
                1 => {
                    // Oversized SOF0 (> 4096) rejection
                    buf.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x13, 0x88, 0x13, 0x88, 0x01, 0x01, 0x11, 0x00]);
                }
                2 => {
                    // Invalid DQT table ID (>= 4)
                    buf.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x04, 0x07, 0x10]);
                }
                3 => {
                    // Truncated DHT symbol list
                    buf.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x13, 0x00]);
                    buf.extend_from_slice(&[1u8; 16]);
                }
                _ => {
                    // SOS before SOF0
                    buf.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
                }
            }
            buf
        }
        2 => {
            // Truncated valid JPEG at arbitrary offset
            let cut = rng.range(seed_jpeg.len().max(1));
            seed_jpeg[..cut].to_vec()
        }
        _ => {
            // Random bytes with SOI prefix
            let len = 3 + rng.range(64);
            let mut buf = vec![0u8; len];
            rng.fill_bytes(&mut buf);
            buf[0] = 0xFF;
            buf[1] = 0xD8;
            buf[2] = 0xFF;
            buf
        }
    }
}

/// Builds a mutated or boundary-violating GIF87a/GIF89a buffer while keeping frame dims bounded.
fn build_gif_case(rng: &mut FuzzRng, seed_gif: &[u8], round: usize) -> Vec<u8> {
    match round % 4 {
        0 => {
            // Mutate LZW compressed image sub-blocks of a real 8x8 GIF89a (after image descriptor)
            let mut buf = seed_gif.to_vec();
            let protect = 71usize.min(buf.len());
            rng.mutate_tail(&mut buf, protect);
            buf
        }
        1 => {
            // Boundary GIF header / min_code_size / truncated color tables
            let mut buf = seed_gif.to_vec();
            match (round / 4) % 4 {
                0 => {
                    // Screen width = 0
                    buf[6] = 0;
                    buf[7] = 0;
                }
                1 => {
                    // Screen height = 5000 (> 4096)
                    buf[8] = 0x88;
                    buf[9] = 0x13;
                }
                2 => {
                    // Truncated GCT
                    buf.truncate(20);
                }
                _ => {
                    // Corrupt LZW min_code_size (at offset 71 in 16-color seed)
                    if buf.len() > 71 {
                        buf[71] = if (round & 1) == 0 { 1 } else { 12 };
                    }
                }
            }
            buf
        }
        2 => {
            // Truncated seed GIF at arbitrary offset
            let cut = rng.range(seed_gif.len().max(1));
            seed_gif[..cut].to_vec()
        }
        _ => {
            // Random GIF89a / GIF87a prefixed bytes (rejects or exercises extension walker safely)
            let len = 6 + rng.range(48);
            let mut buf = vec![0u8; len];
            rng.fill_bytes(&mut buf);
            buf[0..6].copy_from_slice(if (round & 1) == 0 { b"GIF89a" } else { b"GIF87a" });
            if len >= 10 {
                // Keep random dimensions small (1..=16) so random LZW buffers stay tiny
                buf[6] = (1 + rng.range(16)) as u8;
                buf[7] = 0;
                buf[8] = (1 + rng.range(16)) as u8;
                buf[9] = 0;
            }
            buf
        }
    }
}

/// Builds a mutated TCP option byte slice (RFC 793/7323/2018).
fn build_tcp_opts_case(rng: &mut FuzzRng, round: usize) -> Vec<u8> {
    match round % 3 {
        0 => {
            let (syn, len) = tcp::build_syn_options(1460, 7, true);
            let mut buf = syn[..len].to_vec();
            rng.mutate_tail(&mut buf, 0);
            buf
        }
        1 => {
            let (sack, len) = tcp::build_sack_options(&[(1000, 2000), (3000, 4000)]);
            let mut buf = sack[..len].to_vec();
            rng.mutate_tail(&mut buf, 0);
            buf
        }
        _ => {
            // Deliberate zero-length / 1-length / truncated option loop stress
            let len = rng.range(44);
            let mut buf = vec![0u8; len];
            rng.fill_bytes(&mut buf);
            if len >= 2 && (round & 1) == 0 {
                buf[0] = 2; // MSS
                buf[1] = if (round & 2) == 0 { 0 } else { 1 };
            }
            buf
        }
    }
}

/// Builds mutated IPv6 packets and NDP ICMPv6 payloads.
fn build_ipv6_and_ndp_case(rng: &mut FuzzRng, round: usize) -> (Vec<u8>, Vec<u8>) {
    let mut pkt = vec![0u8; 40 + rng.range(48)];
    rng.fill_bytes(&mut pkt);
    if (round & 1) == 0 && pkt.len() >= 40 {
        pkt[0] = 0x60 | (rng.next_u8() & 0x0F); // IPv6 version 6
        let plen = if (round % 4) == 0 {
            (pkt.len() - 40) as u16
        } else {
            rng.next_u16()
        };
        pkt[4..6].copy_from_slice(&plen.to_be_bytes());
        pkt[6] = 58; // ICMPv6
    }

    let icmp_types: [u8; 4] = [133, 134, 135, 136];
    let ndp_len = rng.range(72);
    let mut ndp = vec![0u8; ndp_len];
    rng.fill_bytes(&mut ndp);
    if ndp_len >= 2 {
        ndp[0] = icmp_types[round % 4];
        ndp[1] = 0;
    }
    // Inject zero option length unit on alternating rounds to verify loop termination
    if ndp_len >= 26 && (round % 3) == 0 {
        ndp[24] = 1;
        ndp[25] = 0;
    }
    (pkt, ndp)
}

/// Builds mutated HTTP/2 frames and HPACK header blocks.
fn build_http2_case(rng: &mut FuzzRng, round: usize) -> (Vec<u8>, Vec<u8>) {
    let frame_buf = match round % 3 {
        0 => {
            let f = http2::build_settings_frame(&[(1, 4096), (3, 100)], (round & 1) != 0);
            let mut raw = http2::encode_frame(&f);
            rng.mutate_tail(&mut raw, 0);
            raw
        }
        1 => {
            let f = http2::build_goaway_frame(round as u32, 0, b"fuzz");
            let mut raw = http2::encode_frame(&f);
            rng.mutate_tail(&mut raw, 0);
            raw
        }
        _ => {
            let len = rng.range(64);
            let mut raw = vec![0u8; len];
            rng.fill_bytes(&mut raw);
            if len >= 9 && (round & 1) == 0 {
                // Valid length matching remaining buffer
                let plen = (len - 9) as u32;
                raw[0] = ((plen >> 16) & 0xFF) as u8;
                raw[1] = ((plen >> 8) & 0xFF) as u8;
                raw[2] = (plen & 0xFF) as u8;
            }
            raw
        }
    };

    let hpack_buf = match round % 3 {
        0 => {
            let mut blk = http2::hpack_encode_headers(&[
                (":method", "GET"),
                (":path", "/fuzz"),
                ("x-wmos", "m6-3"),
            ]);
            rng.mutate_tail(&mut blk, 0);
            blk
        }
        1 => {
            // Prefix integer overflow / max continuation bytes
            vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F, 0x00]
        }
        _ => {
            let len = rng.range(48);
            let mut blk = vec![0u8; len];
            rng.fill_bytes(&mut blk);
            blk
        }
    };

    (frame_buf, hpack_buf)
}

fn b64_decode_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes the first PEM `CERTIFICATE` block in `pem` into raw DER bytes without mutating global state.
fn decode_pem_cert_block(pem: &[u8]) -> Option<Vec<u8>> {
    let text = core::str::from_utf8(pem).ok()?;
    let mut in_cert = false;
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u8;

    for line in text.lines() {
        let t = line.trim();
        if t == "-----BEGIN CERTIFICATE-----" {
            in_cert = true;
            out.clear();
            acc = 0;
            bits = 0;
            continue;
        }
        if t == "-----END CERTIFICATE-----" && in_cert {
            return Some(out);
        }
        if in_cert {
            for b in t.bytes() {
                if b == b'=' {
                    break;
                }
                if let Some(v) = b64_decode_val(b) {
                    acc = (acc << 6) | (v as u32);
                    bits += 6;
                    if bits >= 8 {
                        bits -= 8;
                        out.push(((acc >> bits) & 0xFF) as u8);
                    }
                }
            }
        }
    }
    None
}

fn b64_encode(input: &[u8]) -> Vec<u8> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(((input.len() + 2) / 3) * 4);
    let mut i = 0usize;
    while i < input.len() {
        let b0 = input[i];
        let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize]);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize]);
        if i + 1 < input.len() {
            out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize]);
        } else {
            out.push(b'=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(b2 & 0x3F) as usize]);
        } else {
            out.push(b'=');
        }
        i += 3;
    }
    out
}

/// Builds a synthetic ASN.1 DER X.509 skeleton or mutated PEM certificate envelope.
fn build_cert_case(rng: &mut FuzzRng, round: usize) -> Vec<u8> {
    match round % 3 {
        0 => {
            // Near-valid ASN.1 DER X.509 skeleton with SEQUENCE, OIDs, CN, UTCTime, and SPKI
            let mut der: Vec<u8> = vec![
                0x30, 0x58, // Certificate SEQUENCE
                0x30, 0x42, // TBSCertificate SEQUENCE
                0xA0, 0x03, 0x02, 0x01, 0x02, // v3
                0x02, 0x01, 0x01, // serial
                0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70, // Ed25519 alg
                // Issuer CN="wmos"
                0x30, 0x0F, 0x31, 0x0D, 0x30, 0x0B, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0C, 0x04, b'w', b'm', b'o', b's',
                // Validity
                0x30, 0x06, 0x17, 0x01, 0x30, 0x18, 0x01, 0x30,
                // Subject CN="fuzz"
                0x30, 0x0F, 0x31, 0x0D, 0x30, 0x0B, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0C, 0x04, b'f', b'u', b'z', b'z',
                // SPKI (Ed25519 OID + short BIT STRING)
                0x30, 0x0B, 0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70, 0x03, 0x02, 0x00, 0x42,
                // Outer signatureAlgorithm + BIT STRING
                0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70,
                0x03, 0x05, 0x00, 0xAA, 0xBB, 0xCC, 0xDD,
            ];
            rng.mutate_tail(&mut der, 1);
            der
        }
        1 => {
            // PEM certificate envelope with mutated base64 body
            let body_len = 16 + rng.range(64);
            let mut raw = vec![0u8; body_len];
            rng.fill_bytes(&mut raw);
            raw[0] = 0x30;
            let mut pem = Vec::with_capacity(body_len * 2 + 64);
            pem.extend_from_slice(b"-----BEGIN CERTIFICATE-----\n");
            let mut b64 = b64_encode(&raw);
            rng.mutate_tail(&mut b64, 0);
            pem.extend_from_slice(&b64);
            if (round & 1) == 0 {
                pem.extend_from_slice(b"\n-----END CERTIFICATE-----\n");
            }
            decode_pem_cert_block(&pem).unwrap_or(raw)
        }
        _ => {
            // Indefinite/oversized ASN.1 length encodings & truncated TLVs
            let len = rng.range(80);
            let mut der = vec![0u8; len];
            rng.fill_bytes(&mut der);
            if len >= 6 {
                der[0] = 0x30;
                der[1] = match (round / 3) % 3 {
                    0 => 0x80, // indefinite length
                    1 => 0x84, // 4-byte length
                    _ => 0x85, // unsupported 5-byte length
                };
            }
            der
        }
    }
}

/// Warms any one-time lazy caches (such as the WebPKI CA store) before snapshotting heap baseline.
fn warmup_one_time_caches() {
    let _ = ca::list();
    let _ = x509::parse_der(&[0x30, 0x00]);
    let _ = tcp::parse_tcp_options(&[2, 4, 0x05, 0xB4]);
    let _ = ipv6::parse_ipv6_packet(&[]);
    let _ = http2::decode_frame(&[]);
    let _ = http2::hpack_decode_headers(&[]);
}

/// Runs the in-kernel deterministic fuzzing and memory-leak stress suite across ELF64,
/// image decoders (PNG/JPEG/GIF), network wire parsers (TCP/IPv6/NDP/HTTP/2/HPACK),
/// and X.509/PEM certificate parsers.
#[allow(dead_code)]
pub fn run_fuzz_suite(rounds: usize) -> FuzzReport {
    let target_rounds = if rounds == 0 {
        DEFAULT_FUZZ_ROUNDS
    } else {
        rounds.clamp(MIN_FUZZ_ROUNDS, MAX_FUZZ_ROUNDS)
    };

    warmup_one_time_caches();

    let pmm_before = pmm::stats().free_frames;
    let heap_before = heap::stats().used_bytes;

    let mut elf_cases = 0u64;
    let mut image_cases = 0u64;
    let mut net_cases = 0u64;
    let mut crypto_cases = 0u64;
    let crashes = 0u64;

    {
        let mut rng = FuzzRng::new(DEFAULT_FUZZ_SEED ^ (target_rounds as u64));

        // Build compact valid seed images once inside this drop-scoped block
        let mut px4 = Vec::with_capacity(16);
        for i in 0..16u8 {
            px4.push(Color::rgb(i.wrapping_mul(15), i.wrapping_mul(9), 120));
        }
        let seed_png = png::encode_png_rgb(4, 4, &px4);

        let mut px8 = Vec::with_capacity(64);
        for i in 0..64u8 {
            px8.push(Color::rgb(i.wrapping_mul(4), 255u8.wrapping_sub(i.wrapping_mul(3)), 96));
        }
        let seed_jpeg = jpeg::encode_jpeg_baseline(8, 8, &px8);

        let mut pal = [Color::rgb(0, 0, 0); 16];
        for (i, slot) in pal.iter_mut().enumerate() {
            *slot = Color::rgb((i * 17) as u8, ((15 - i) * 17) as u8, 128);
        }
        let mut gif_idx = Vec::with_capacity(64);
        for i in 0..64usize {
            gif_idx.push((i % 16) as u8);
        }
        let seed_gif = gif::encode_gif_16(8, 8, &pal, &gif_idx);

        let now_unix = rtc::unix_timestamp();

        for r in 0..target_rounds {
            // 1. ELF64 loader/inspector fuzzing (including real UserAddressSpace PMM alloc+drop)
            {
                let elf_buf = build_elf_case(&mut rng, r);
                let _ = elf::inspect_elf(&elf_buf);
                elf_cases += 1;
            }

            // 2. Image decoders (PNG, JPEG, GIF + DEFLATE/GZIP)
            {
                let png_buf = build_png_case(&mut rng, &seed_png, r);
                let _ = png::decode_png(&png_buf);
                let _ = png::inflate_raw(&png_buf[..png_buf.len().min(64)], 1024);
                let _ = png::decompress_gzip(&png_buf[..png_buf.len().min(64)], 1024);
                image_cases += 1;

                let jpg_buf = build_jpeg_case(&mut rng, &seed_jpeg, r);
                let _ = jpeg::decode_jpeg(&jpg_buf);
                image_cases += 1;

                let gif_buf = build_gif_case(&mut rng, &seed_gif, r);
                let _ = gif::decode_gif(&gif_buf);
                if (r & 1) == 0 {
                    let _ = gif::decode_gif_frames(&gif_buf, 2, 32, 32);
                }
                image_cases += 1;
            }

            // 3. Network wire parsers (TCP options, IPv6/NDP, HTTP/2 frames & HPACK)
            {
                let tcp_buf = build_tcp_opts_case(&mut rng, r);
                let opts = tcp::parse_tcp_options(&tcp_buf);
                let _ = opts.sack_slice();
                net_cases += 1;

                let (v6_pkt, ndp_buf) = build_ipv6_and_ndp_case(&mut rng, r);
                let _ = ipv6::parse_ipv6_packet(&v6_pkt);
                let _ = ipv6::parse_router_solicitation(&ndp_buf);
                let _ = ipv6::parse_router_advertisement(&ndp_buf);
                let _ = ipv6::parse_neighbor_solicitation(&ndp_buf);
                let _ = ipv6::parse_neighbor_advertisement(&ndp_buf);
                net_cases += 1;

                let (h2_frame, hpack_blk) = build_http2_case(&mut rng, r);
                let _ = http2::decode_frame(&h2_frame);
                let _ = http2::hpack_decode_headers(&hpack_blk);
                let prefix_bits = (1 + (r % 8)) as u8;
                let _ = http2::hpack_decode_int(&hpack_blk, prefix_bits);
                net_cases += 1;
            }

            // 4. Crypto / X.509 DER & PEM certificate parsers
            {
                let der_buf = build_cert_case(&mut rng, r);
                let info = x509::parse_der(&der_buf);
                let _ = info.matches_hostname("wmos.local");
                let _ = info.matches_hostname("sub.example.com");
                let _ = info.is_valid_at(1_760_000_000);
                // Avoid triggering noisy expired-cert serial logs while exercising CA verification
                let would_log_expired = now_unix >= 1_704_067_200
                    && (info.not_after_unix.map_or(false, |na| now_unix > na)
                        || info.not_before_unix.map_or(false, |nb| now_unix + 86_400 < nb));
                if !would_log_expired {
                    let _ = ca::verify_chain(&[info]);
                }
                crypto_cases += 1;
            }
        }
    }

    let pmm_after = pmm::stats().free_frames;
    let heap_after = heap::stats().used_bytes;

    let pmm_leak_frames = (pmm_before as i64) - (pmm_after as i64);
    let heap_leak_bytes = (heap_after as i64) - (heap_before as i64);
    let total_cases = elf_cases + image_cases + net_cases + crypto_cases;
    let passed = crashes == 0 && pmm_leak_frames == 0 && heap_leak_bytes <= MAX_HEAP_DRIFT_BYTES;

    let report = FuzzReport {
        total_cases,
        elf_cases,
        image_cases,
        net_cases,
        crypto_cases,
        crashes,
        pmm_leak_frames,
        heap_leak_bytes,
        passed,
    };

    serial_println!(
        "[wmos] fuzz ok cases={} elf={} img={} net={} crypto={} pmm_leak={} passed={}",
        report.total_cases,
        report.elf_cases,
        report.image_cases,
        report.net_cases,
        report.crypto_cases,
        report.pmm_leak_frames,
        report.passed,
    );

    report
}

/// Convenience boot/shell self-test hook returning `true` when [`run_fuzz_suite`] passes cleanly.
#[allow(dead_code)]
pub fn self_test() -> bool {
    run_fuzz_suite(DEFAULT_FUZZ_ROUNDS).passed
}
