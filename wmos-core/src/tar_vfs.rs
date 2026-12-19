//! Zero-copy POSIX USTAR `tar` archive builder and parser for WMOS initramfs bundles.
//!
//! Enables identical, architecture-independent initramfs archives across both
//! `x86_64` and `aarch64` kernels, with zero-allocation streaming lookup (`lookup_file`).

use alloc::string::String;
use alloc::vec::Vec;
use core::str;

/// Standard TAR 512-byte block size.
pub const TAR_BLOCK_SIZE: usize = 512;
/// Maximum byte length of the USTAR `name` field.
pub const USTAR_NAME_MAX: usize = 100;
/// Maximum byte length of the USTAR `prefix` field.
pub const USTAR_PREFIX_MAX: usize = 155;

const USTAR_MAGIC_POSIX: &[u8; 6] = b"ustar\0";
const USTAR_MAGIC_GNU: &[u8; 6] = b"ustar ";
const USTAR_VERSION: &[u8; 2] = b"00";

/// Errors produced while building or parsing POSIX USTAR archives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TarError {
    TruncatedArchive,
    InvalidMagic,
    InvalidChecksum,
    InvalidOctal,
    InvalidUtf8,
    PathTooLong,
    EmptyPath,
    InvalidPath,
    SizeOverflow,
    DirectoryHasData,
}

/// File type flag stored in a USTAR entry header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TarEntryKind {
    File,
    Directory,
    Symlink,
    Other(u8),
}

impl TarEntryKind {
    const fn to_typeflag(self) -> u8 {
        match self {
            Self::File => b'0',
            Self::Directory => b'5',
            Self::Symlink => b'2',
            Self::Other(b) => b,
        }
    }

    fn from_typeflag(flag: u8, name: &str) -> Self {
        match flag {
            b'0' | 0 => {
                if name.ends_with('/') {
                    Self::Directory
                } else {
                    Self::File
                }
            }
            b'5' => Self::Directory,
            b'2' => Self::Symlink,
            other => Self::Other(other),
        }
    }
}

/// Input descriptor for writing an entry with [`build_ustar_archive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TarInput<'a> {
    pub path: &'a str,
    pub mode: u32,
    pub kind: TarEntryKind,
    pub data: &'a [u8],
}

impl<'a> TarInput<'a> {
    /// Creates a regular file entry with mode `0o644`.
    pub const fn file(path: &'a str, data: &'a [u8]) -> Self {
        Self {
            path,
            mode: 0o644,
            kind: TarEntryKind::File,
            data,
        }
    }

    /// Creates an executable regular file entry with mode `0o755`.
    pub const fn executable(path: &'a str, data: &'a [u8]) -> Self {
        Self {
            path,
            mode: 0o755,
            kind: TarEntryKind::File,
            data,
        }
    }

    /// Creates a directory entry with mode `0o755` and empty payload.
    pub const fn directory(path: &'a str) -> Self {
        Self {
            path,
            mode: 0o755,
            kind: TarEntryKind::Directory,
            data: &[],
        }
    }
}

/// Zero-copy parsed entry borrowing directly from the underlying archive byte slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TarEntry<'a> {
    pub name: &'a str,
    pub prefix: &'a str,
    pub mode: u32,
    pub size: usize,
    pub mtime: u64,
    pub kind: TarEntryKind,
    pub data: &'a [u8],
}

impl<'a> TarEntry<'a> {
    /// Zero-allocation path match supporting optional USTAR `prefix` and leading `/` or `./`.
    pub fn matches_path(&self, query: &str) -> bool {
        let q = normalize_path(query);
        if q.is_empty() {
            return false;
        }
        if self.prefix.is_empty() {
            normalize_path(self.name) == q
        } else {
            let p = normalize_path(self.prefix).trim_end_matches('/');
            let n = self.name.trim_start_matches('/').trim_end_matches('/');
            if p.is_empty() {
                return n == q;
            }
            match q.strip_prefix(p) {
                Some(rest) => match rest.strip_prefix('/') {
                    Some(tail) => tail == n,
                    None => false,
                },
                None => false,
            }
        }
    }

    /// Reconstructs the full path as an owned `String` (combining `prefix` and `name`).
    pub fn full_path(&self) -> String {
        if self.prefix.is_empty() {
            String::from(self.name)
        } else {
            let p = self.prefix.trim_end_matches('/');
            let n = self.name.trim_start_matches('/');
            let mut out = String::with_capacity(p.len() + 1 + n.len());
            out.push_str(p);
            out.push('/');
            out.push_str(n);
            out
        }
    }

    /// Returns `true` if the path contains no leading `/` and no `..` traversal components.
    pub fn is_safe_relative_path(&self) -> bool {
        if self.prefix.starts_with('/') || (self.prefix.is_empty() && self.name.starts_with('/')) {
            return false;
        }
        let check_part = |s: &str| !s.split('/').any(|comp| comp == "..");
        check_part(self.prefix) && check_part(self.name)
    }
}

/// Zero-copy, zero-allocation streaming iterator over entries in a POSIX USTAR archive.
#[derive(Debug, Clone)]
pub struct TarIter<'a> {
    archive: &'a [u8],
    offset: usize,
    done: bool,
}

impl<'a> TarIter<'a> {
    /// Creates a new streaming iterator over `archive`.
    pub const fn new(archive: &'a [u8]) -> Self {
        Self {
            archive,
            offset: 0,
            done: false,
        }
    }
}

impl<'a> Iterator for TarIter<'a> {
    type Item = Result<TarEntry<'a>, TarError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.offset >= self.archive.len() {
            return None;
        }
        let rem = self.archive.len() - self.offset;
        if rem < TAR_BLOCK_SIZE {
            self.done = true;
            return Some(Err(TarError::TruncatedArchive));
        }

        let header = &self.archive[self.offset..self.offset + TAR_BLOCK_SIZE];
        if header.iter().all(|&b| b == 0) {
            self.done = true;
            return None;
        }

        match parse_header_and_slice(header, self.archive, self.offset) {
            Ok((entry, next_offset)) => {
                self.offset = next_offset;
                Some(Ok(entry))
            }
            Err(err) => {
                self.done = true;
                Some(Err(err))
            }
        }
    }
}

/// Returns a zero-copy, zero-allocation iterator over a POSIX USTAR archive.
pub const fn iter_ustar_archive<'a>(archive: &'a [u8]) -> TarIter<'a> {
    TarIter::new(archive)
}

/// Builds a POSIX.1-1988 USTAR archive from `entries`, terminated by two 512-byte zero blocks.
pub fn build_ustar_archive(entries: &[TarInput<'_>]) -> Result<Vec<u8>, TarError> {
    let mut total_size = TAR_BLOCK_SIZE * 2;
    for entry in entries {
        if entry.kind == TarEntryKind::Directory && !entry.data.is_empty() {
            return Err(TarError::DirectoryHasData);
        }
        let padded = align_up_512(entry.data.len())?;
        total_size = total_size
            .checked_add(TAR_BLOCK_SIZE)
            .and_then(|s| s.checked_add(padded))
            .ok_or(TarError::SizeOverflow)?;
    }

    let mut out = Vec::with_capacity(total_size);

    for entry in entries {
        let (prefix, name) = split_ustar_path(entry.path)?;
        let mut hdr = [0u8; TAR_BLOCK_SIZE];

        hdr[0..name.len()].copy_from_slice(name.as_bytes());
        write_octal(&mut hdr[100..108], entry.mode as u64)?;
        write_octal(&mut hdr[108..116], 0)?; // uid
        write_octal(&mut hdr[116..124], 0)?; // gid
        write_octal(&mut hdr[124..136], entry.data.len() as u64)?;
        write_octal(&mut hdr[136..148], 0)?; // mtime
        // Fill checksum slot with spaces prior to summing.
        hdr[148..156].fill(b' ');
        hdr[156] = entry.kind.to_typeflag();
        hdr[257..263].copy_from_slice(USTAR_MAGIC_POSIX);
        hdr[263..265].copy_from_slice(USTAR_VERSION);
        hdr[265..269].copy_from_slice(b"root");
        hdr[297..301].copy_from_slice(b"root");
        write_octal(&mut hdr[329..337], 0)?; // devmajor
        write_octal(&mut hdr[337..345], 0)?; // devminor
        if !prefix.is_empty() {
            hdr[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
        }

        let chksum = compute_header_checksum(&hdr);
        write_checksum_octal(&mut hdr[148..156], chksum)?;

        out.extend_from_slice(&hdr);
        out.extend_from_slice(entry.data);

        let rem = entry.data.len() & (TAR_BLOCK_SIZE - 1);
        if rem != 0 {
            let pad = TAR_BLOCK_SIZE - rem;
            out.resize(out.len() + pad, 0u8);
        }
    }

    // Two 512-byte all-zero end-of-archive blocks.
    out.resize(out.len() + TAR_BLOCK_SIZE * 2, 0u8);
    Ok(out)
}

/// Parses all entries in a POSIX USTAR archive into zero-copy [`TarEntry`] views.
pub fn parse_ustar_archive<'a>(archive: &'a [u8]) -> Result<Vec<TarEntry<'a>>, TarError> {
    let mut entries = Vec::new();
    for item in iter_ustar_archive(archive) {
        entries.push(item?);
    }
    Ok(entries)
}

/// Zero-copy, zero-allocation file lookup inside a POSIX USTAR archive.
///
/// Leading `/` and `./` prefixes are normalized on both archive paths and `path`.
/// Returns `Ok(Some(data))` for the first matching regular file, or `Ok(None)` if absent.
pub fn lookup_file<'a>(archive: &'a [u8], path: &str) -> Result<Option<&'a [u8]>, TarError> {
    for item in iter_ustar_archive(archive) {
        let entry = item?;
        if entry.kind == TarEntryKind::File && entry.matches_path(path) {
            return Ok(Some(entry.data));
        }
    }
    Ok(None)
}

fn normalize_path(mut s: &str) -> &str {
    loop {
        if let Some(rest) = s.strip_prefix('/') {
            s = rest;
        } else if let Some(rest) = s.strip_prefix("./") {
            s = rest;
        } else {
            break;
        }
    }
    s.trim_end_matches('/')
}

fn align_up_512(size: usize) -> Result<usize, TarError> {
    let rem = size & (TAR_BLOCK_SIZE - 1);
    if rem == 0 {
        Ok(size)
    } else {
        size.checked_add(TAR_BLOCK_SIZE - rem)
            .ok_or(TarError::SizeOverflow)
    }
}

fn split_ustar_path(path: &str) -> Result<(&str, &str), TarError> {
    if path.is_empty() {
        return Err(TarError::EmptyPath);
    }
    if path.as_bytes().contains(&0) {
        return Err(TarError::InvalidPath);
    }
    if path.len() <= USTAR_NAME_MAX {
        return Ok(("", path));
    }

    // Split on a '/' boundary so prefix <= 155 and name in 1..=100.
    let bytes = path.as_bytes();
    let max_prefix = (bytes.len() - 2).min(USTAR_PREFIX_MAX);
    let mut split_idx = None;
    for i in (1..=max_prefix).rev() {
        if bytes[i] == b'/' {
            let name_len = bytes.len() - (i + 1);
            if name_len > 0 && name_len <= USTAR_NAME_MAX {
                split_idx = Some(i);
                break;
            }
        }
    }
    match split_idx {
        Some(idx) => Ok((&path[..idx], &path[idx + 1..])),
        None => Err(TarError::PathTooLong),
    }
}

fn compute_header_checksum(hdr: &[u8]) -> u32 {
    let mut sum = 0u32;
    for (idx, &byte) in hdr.iter().take(TAR_BLOCK_SIZE).enumerate() {
        if (148..156).contains(&idx) {
            sum += b' ' as u32;
        } else {
            sum += byte as u32;
        }
    }
    sum
}

fn write_octal(dst: &mut [u8], mut value: u64) -> Result<(), TarError> {
    if dst.len() < 2 {
        return Err(TarError::InvalidOctal);
    }
    let digits = dst.len() - 1;
    dst[digits] = 0;
    for i in (0..digits).rev() {
        dst[i] = b'0' + (value & 7) as u8;
        value >>= 3;
    }
    if value != 0 {
        return Err(TarError::SizeOverflow);
    }
    Ok(())
}

fn write_checksum_octal(dst: &mut [u8], mut value: u32) -> Result<(), TarError> {
    if dst.len() != 8 {
        return Err(TarError::InvalidOctal);
    }
    dst[6] = 0;
    dst[7] = b' ';
    for i in (0..6).rev() {
        dst[i] = b'0' + (value & 7) as u8;
        value >>= 3;
    }
    if value != 0 {
        return Err(TarError::SizeOverflow);
    }
    Ok(())
}

fn parse_octal(field: &[u8], require_digit: bool) -> Result<u64, TarError> {
    // Trim up to first NUL, then trim leading/trailing ASCII spaces.
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    let slice = &field[..end];
    let start = slice.iter().position(|&b| b != b' ').unwrap_or(slice.len());
    let trimmed = &slice[start..];
    let trim_end = trimmed
        .iter()
        .rposition(|&b| b != b' ')
        .map(|i| i + 1)
        .unwrap_or(0);
    let digits = &trimmed[..trim_end];

    if digits.is_empty() {
        return if require_digit {
            Err(TarError::InvalidOctal)
        } else {
            Ok(0)
        };
    }

    let mut acc = 0u64;
    for &b in digits {
        if !(b'0'..=b'7').contains(&b) {
            return Err(TarError::InvalidOctal);
        }
        acc = acc
            .checked_mul(8)
            .and_then(|v| v.checked_add((b - b'0') as u64))
            .ok_or(TarError::SizeOverflow)?;
    }
    Ok(acc)
}

fn parse_nul_str(field: &[u8]) -> Result<&str, TarError> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    str::from_utf8(&field[..end]).map_err(|_| TarError::InvalidUtf8)
}

fn parse_header_and_slice<'a>(
    header: &'a [u8],
    archive: &'a [u8],
    header_offset: usize,
) -> Result<(TarEntry<'a>, usize), TarError> {
    let magic = &header[257..263];
    if magic != USTAR_MAGIC_POSIX && magic != USTAR_MAGIC_GNU {
        return Err(TarError::InvalidMagic);
    }

    let stored_sum = parse_octal(&header[148..156], true)?;
    let computed_sum = compute_header_checksum(header) as u64;
    if stored_sum != computed_sum {
        return Err(TarError::InvalidChecksum);
    }

    let name = parse_nul_str(&header[0..100])?;
    let prefix = parse_nul_str(&header[345..500])?;
    if name.is_empty() {
        return Err(TarError::EmptyPath);
    }

    let mode = u32::try_from(parse_octal(&header[100..108], false)?)
        .map_err(|_| TarError::SizeOverflow)?;
    let size_u64 = parse_octal(&header[124..136], false)?;
    let size = usize::try_from(size_u64).map_err(|_| TarError::SizeOverflow)?;
    let mtime = parse_octal(&header[136..148], false)?;
    let kind = TarEntryKind::from_typeflag(header[156], name);

    let data_start = header_offset
        .checked_add(TAR_BLOCK_SIZE)
        .ok_or(TarError::SizeOverflow)?;
    let data_end = data_start
        .checked_add(size)
        .ok_or(TarError::SizeOverflow)?;
    let padded_size = align_up_512(size)?;
    let next_offset = data_start
        .checked_add(padded_size)
        .ok_or(TarError::SizeOverflow)?;

    if next_offset > archive.len() {
        return Err(TarError::TruncatedArchive);
    }

    let entry = TarEntry {
        name,
        prefix,
        mode,
        size,
        mtime,
        kind,
        data: &archive[data_start..data_end],
    };
    Ok((entry, next_offset))
}
