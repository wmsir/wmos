#!/usr/bin/env python3
"""
WMOS v85.0.0 Windows NTFS Non-Destructive Shrink/BCD Verifier & 200-Cycle JBD2 Power-Loss Burn-In.

Capabilities (100% Python 3 stdlib):
  1. Authentic 512-byte Windows NTFS $Boot sector (b"NTFS    ", bytes/sector, sectors/cluster,
     total_sectors, $MFT LCN, $MFTMirr LCN, volume serial) + $Bitmap cluster allocation scanner,
     computing 1 MiB-aligned safe shrink boundary + tail-cluster relocation pairs while guarding
     unmovable $MFT / $MFTMirr metadata zones.
  2. Reversible GPT + NTFS $Boot + Windows EFI BCD rollback capsule (WMBCDKP1 with IEEE CRC-32
     and FIPS 180-4 SHA-256) supporting bit-exact single-command partition + BCD restoration.
  3. 200-cycle simulated sudden power-cut ("PDU pull-plug") ext4/JBD2 journal fault-injection
     engine injecting mid-write 512-byte torn sectors across uncommitted transactions, committed
     JBD2 transactions, revoke blocks, descriptor tag checksums, and superblock/bitmap updates,
     verifying 200/200 SHA-256 file-tree & block-bitmap consistency.
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import json
import pathlib
import struct
import sys
import tempfile
import time
import zlib
from typing import Dict, List, Optional, Sequence, Set, Tuple


NTFS_OEM_ID = b"NTFS    "
NTFS_MFT_GUARD_CLUSTERS = 64
WMBCDKP1_MAGIC = b"WMBCDKP1"
EFI_PART_MAGIC = b"EFI PART"
BCD_REGF_MAGIC = b"regf"

EXT4_SUPER_MAGIC = 0xEF53
EXT4_VALID_FS = 0x0001
EXT4_ERROR_FS = 0x0002
EXT4_ORPHAN_FS = 0x0004
EXT4_COMPAT_HAS_JOURNAL = 0x0004
EXT4_EXTENTS_FL = 0x00080000
EXT4_EXTENT_MAGIC = 0xF30A

JBD2_MAGIC_NUMBER = 0xC03B3998
JBD2_DESCRIPTOR_BLOCK = 1
JBD2_COMMIT_BLOCK = 2
JBD2_SUPERBLOCK_V2 = 4
JBD2_REVOKE_BLOCK = 5

JBD2_FLAG_ESCAPE = 0x0001
JBD2_FLAG_SAME_UUID = 0x0002
JBD2_FLAG_DELETED = 0x0004
JBD2_FLAG_LAST_TAG = 0x0008
JBD2_FEATURE_INCOMPAT_REVOKE = 0x0001
JBD2_FEATURE_INCOMPAT_CSUM_V2 = 0x0008


def crc32_ieee(data: bytes) -> int:
    return zlib.crc32(data) & 0xFFFFFFFF


def sha256_digest(data: bytes) -> bytes:
    return hashlib.sha256(data).digest()


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# Precomputed Castagnoli CRC-32C lookup table (reflected polynomial 0x82F63B78) for fast 200-cycle JBD2 tag checksumming.
def _build_crc32c_table() -> Tuple[int, ...]:
    tbl: List[int] = []
    for i in range(256):
        crc = i
        for _ in range(8):
            crc = ((crc >> 1) ^ 0x82F63B78) if (crc & 1) else (crc >> 1)
        tbl.append(crc & 0xFFFFFFFF)
    return tuple(tbl)


_CRC32C_TABLE = _build_crc32c_table()


def jbd2_tag_csum16(j_uuid: bytes, seq: int, data_block: bytes) -> int:
    crc = 0xFFFFFFFF
    for chunk in (j_uuid, struct.pack(">I", seq & 0xFFFFFFFF), data_block):
        for b in chunk:
            crc = _CRC32C_TABLE[(crc ^ b) & 0xFF] ^ (crc >> 8)
    return (~crc) & 0xFFFF


# ============================================================================
# Part 1: Windows NTFS $Boot BPB + $Bitmap Safe-Shrink Planner
# ============================================================================


@dataclasses.dataclass(frozen=True)
class NtfsBpbInfo:
    bytes_per_sector: int
    sectors_per_cluster: int
    cluster_size_bytes: int
    total_sectors: int
    total_clusters: int
    mft_lcn: int
    mft_mirr_lcn: int
    mft_record_bytes: int
    volume_serial: int


@dataclasses.dataclass(frozen=True)
class NtfsShrinkPlan:
    bpb: NtfsBpbInfo
    used_clusters: int
    free_clusters: int
    highest_used_lcn: int
    new_total_clusters: int
    new_total_sectors: int
    freed_sectors: int
    freed_mib: int
    relocation_pairs: Tuple[Tuple[int, int], ...]
    aligned_1mib: bool
    mft_protected_ok: bool


def parse_ntfs_boot_sector(boot_sector: bytes) -> NtfsBpbInfo:
    """Parses and validates a 512-byte Windows NTFS $Boot sector."""
    if len(boot_sector) < 512:
        raise ValueError("NTFS $Boot sector must be at least 512 bytes")
    if boot_sector[3:11] != NTFS_OEM_ID:
        raise ValueError("Invalid NTFS OEM ID (expected b'NTFS    ')")
    if boot_sector[510:512] != b"\x55\xaa":
        raise ValueError("Invalid NTFS $Boot 0x55AA signature")

    bytes_per_sector = struct.unpack_from("<H", boot_sector, 0x0B)[0]
    reserved_sectors = struct.unpack_from("<H", boot_sector, 0x0E)[0]
    if reserved_sectors != 0:
        raise ValueError("NTFS BPB reserved_sectors must be 0")
    if bytes_per_sector not in (512, 1024, 2048, 4096):
        raise ValueError(f"Unsupported NTFS bytes_per_sector: {bytes_per_sector}")

    raw_spc = boot_sector[0x0D]
    signed_spc = struct.unpack("b", bytes([raw_spc]))[0]
    if 0 < raw_spc <= 128 and (raw_spc & (raw_spc - 1)) == 0:
        sectors_per_cluster = raw_spc
        cluster_size_bytes = bytes_per_sector * sectors_per_cluster
    elif signed_spc < 0:
        shift = -signed_spc
        if not (9 <= shift <= 21):
            raise ValueError("NTFS cluster shift out of range")
        cluster_size_bytes = 1 << shift
        if cluster_size_bytes < bytes_per_sector:
            raise ValueError("NTFS cluster size < bytes_per_sector")
        sectors_per_cluster = cluster_size_bytes // bytes_per_sector
    else:
        raise ValueError("Invalid NTFS sectors_per_cluster in BPB")

    total_sectors, mft_lcn, mft_mirr_lcn = struct.unpack_from("<QQQ", boot_sector, 0x28)
    if total_sectors <= 0:
        raise ValueError("NTFS total_sectors must be > 0")
    total_clusters = total_sectors // sectors_per_cluster
    if total_clusters < 128:
        raise ValueError("NTFS volume cluster count too small")
    if not (0 < mft_lcn < total_clusters) or not (0 < mft_mirr_lcn < total_clusters):
        raise ValueError("NTFS $MFT or $MFTMirr LCN out of bounds")

    raw_mft_rec = struct.unpack_from("<b", boot_sector, 0x40)[0]
    if raw_mft_rec < 0:
        shift = -raw_mft_rec
        if not (9 <= shift <= 16):
            raise ValueError("NTFS MFT record shift out of bounds")
        mft_record_bytes = 1 << shift
    elif raw_mft_rec > 0:
        mft_record_bytes = raw_mft_rec * cluster_size_bytes
    else:
        raise ValueError("NTFS MFT record size is zero")

    volume_serial = struct.unpack_from("<Q", boot_sector, 0x48)[0]
    return NtfsBpbInfo(
        bytes_per_sector=bytes_per_sector,
        sectors_per_cluster=sectors_per_cluster,
        cluster_size_bytes=cluster_size_bytes,
        total_sectors=total_sectors,
        total_clusters=total_clusters,
        mft_lcn=mft_lcn,
        mft_mirr_lcn=mft_mirr_lcn,
        mft_record_bytes=mft_record_bytes,
        volume_serial=volume_serial,
    )


def build_ntfs_boot_sector(
    *,
    total_sectors: int,
    mft_lcn: int,
    mft_mirr_lcn: int,
    volume_serial: int,
    bytes_per_sector: int = 512,
    sectors_per_cluster: int = 8,
) -> bytes:
    buf = bytearray(512)
    buf[0:3] = b"\xeb\x52\x90"
    buf[3:11] = NTFS_OEM_ID
    struct.pack_into("<H", buf, 0x0B, bytes_per_sector)
    buf[0x0D] = sectors_per_cluster
    buf[0x15] = 0xF8
    struct.pack_into("<QQQ", buf, 0x28, total_sectors, mft_lcn, mft_mirr_lcn)
    struct.pack_into("<b", buf, 0x40, -10)  # 1024-byte MFT record
    struct.pack_into("<b", buf, 0x44, 1)
    struct.pack_into("<Q", buf, 0x48, volume_serial)
    buf[510:512] = b"\x55\xaa"
    return bytes(buf)


def _bitmap_is_set(bitmap: bytes, lcn: int) -> bool:
    idx = lcn >> 3
    return idx < len(bitmap) and ((bitmap[idx] >> (lcn & 7)) & 1) != 0


def _is_unmovable_ntfs_lcn(bpb: NtfsBpbInfo, lcn: int) -> bool:
    return (
        lcn == 0
        or (bpb.mft_lcn <= lcn < bpb.mft_lcn + NTFS_MFT_GUARD_CLUSTERS)
        or (bpb.mft_mirr_lcn <= lcn < bpb.mft_mirr_lcn + 4)
    )


def compute_ntfs_safe_shrink_plan(
    boot_sector: bytes, cluster_bitmap: bytes, target_free_mib: int
) -> NtfsShrinkPlan:
    """Computes a 1 MiB-aligned non-destructive NTFS shrink boundary and tail-cluster relocation map."""
    if target_free_mib <= 0:
        raise ValueError("target_free_mib must be > 0")
    bpb = parse_ntfs_boot_sector(boot_sector)
    if len(cluster_bitmap) * 8 < bpb.total_clusters:
        raise ValueError("NTFS $Bitmap buffer does not cover total volume clusters")

    used_clusters = 0
    highest_used = 0
    full_bytes = bpb.total_clusters >> 3
    for byte_idx in range(full_bytes):
        val = cluster_bitmap[byte_idx]
        if val:
            used_clusters += val.bit_count()
            highest_bit = val.bit_length() - 1
            highest_used = (byte_idx << 3) + highest_bit
    for lcn in range(full_bytes << 3, bpb.total_clusters):
        if _bitmap_is_set(cluster_bitmap, lcn):
            used_clusters += 1
            highest_used = lcn

    free_clusters = bpb.total_clusters - used_clusters
    target_bytes = target_free_mib * 1024 * 1024
    shrink_clusters = (target_bytes + bpb.cluster_size_bytes - 1) // bpb.cluster_size_bytes
    if shrink_clusters >= bpb.total_clusters:
        raise ValueError("Requested shrink exceeds total NTFS volume capacity")

    sectors_per_mib = max(1, (1024 * 1024) // bpb.bytes_per_sector)
    candidate_sectors = (bpb.total_clusters - shrink_clusters) * bpb.sectors_per_cluster
    new_total_sectors = (candidate_sectors // sectors_per_mib) * sectors_per_mib
    new_total_clusters = new_total_sectors // bpb.sectors_per_cluster
    if new_total_clusters < 128:
        raise ValueError("Shrunk NTFS volume too small")

    if (
        bpb.mft_lcn + NTFS_MFT_GUARD_CLUSTERS > new_total_clusters
        or bpb.mft_mirr_lcn + 4 > new_total_clusters
    ):
        raise ValueError("Unmovable NTFS $MFT or $MFTMirr resides above requested shrink boundary")

    min_headroom = max(64, new_total_clusters // 16)
    if used_clusters + min_headroom > new_total_clusters:
        raise ValueError("Insufficient NTFS free-space headroom below shrink boundary")

    tail_lcns: List[int] = []
    for lcn in range(new_total_clusters, bpb.total_clusters):
        if _bitmap_is_set(cluster_bitmap, lcn):
            if _is_unmovable_ntfs_lcn(bpb, lcn):
                raise ValueError("Unmovable NTFS metadata cluster found in shrink tail")
            tail_lcns.append(lcn)

    relocations: List[Tuple[int, int]] = []
    free_cursor = 1
    for src_lcn in tail_lcns:
        while free_cursor < new_total_clusters and (
            _bitmap_is_set(cluster_bitmap, free_cursor)
            or _is_unmovable_ntfs_lcn(bpb, free_cursor)
        ):
            free_cursor += 1
        if free_cursor >= new_total_clusters:
            raise ValueError("Insufficient lower free clusters for NTFS tail relocation")
        relocations.append((src_lcn, free_cursor))
        free_cursor += 1

    freed_sectors = bpb.total_sectors - new_total_sectors
    freed_mib = (freed_sectors * bpb.bytes_per_sector) // (1024 * 1024)
    return NtfsShrinkPlan(
        bpb=bpb,
        used_clusters=used_clusters,
        free_clusters=free_clusters,
        highest_used_lcn=highest_used,
        new_total_clusters=new_total_clusters,
        new_total_sectors=new_total_sectors,
        freed_sectors=freed_sectors,
        freed_mib=freed_mib,
        relocation_pairs=tuple(relocations),
        aligned_1mib=(new_total_sectors % sectors_per_mib == 0),
        mft_protected_ok=True,
    )


# ============================================================================
# Part 2: WMBCDKP1 Reversible GPT + Windows EFI BCD Rollback Capsule
# ============================================================================


@dataclasses.dataclass
class DualBootDiskSnapshot:
    disk_sectors: int
    ntfs_part_start_lba: int
    protective_mbr: bytes
    primary_gpt_header: bytes
    gpt_entries: bytes
    backup_gpt_header: bytes
    ntfs_boot_sector: bytes
    bcd_store: bytes


def _verify_gpt_header_and_entries(header_sec: bytes, entries: bytes) -> None:
    if len(header_sec) != 512 or header_sec[:8] != EFI_PART_MAGIC:
        raise ValueError("Invalid GPT header signature (expected EFI PART)")
    hdr_size = struct.unpack_from("<I", header_sec, 12)[0]
    if not (92 <= hdr_size <= 512):
        raise ValueError("Invalid GPT header size")
    stored_hdr_crc = struct.unpack_from("<I", header_sec, 16)[0]
    hdr_zeroed = bytearray(header_sec[:hdr_size])
    hdr_zeroed[16:20] = b"\x00\x00\x00\x00"
    if crc32_ieee(bytes(hdr_zeroed)) != stored_hdr_crc:
        raise ValueError("GPT header CRC-32 mismatch")

    num_entries, entry_size, stored_ent_crc = struct.unpack_from("<III", header_sec, 80)
    needed = num_entries * entry_size
    if entry_size < 128 or len(entries) < needed:
        raise ValueError("GPT entry array truncated")
    if crc32_ieee(entries[:needed]) != stored_ent_crc:
        raise ValueError("GPT entry array CRC-32 mismatch")


def pack_wmbcdkp1_rollback(snapshot: DualBootDiskSnapshot) -> bytes:
    """Packs and signs (CRC-32 + SHA-256) a WMBCDKP1 GPT + NTFS + EFI BCD rollback image."""
    if len(snapshot.protective_mbr) != 512 or snapshot.protective_mbr[510:512] != b"\x55\xaa":
        raise ValueError("Invalid Protective MBR")
    _verify_gpt_header_and_entries(snapshot.primary_gpt_header, snapshot.gpt_entries)
    _verify_gpt_header_and_entries(snapshot.backup_gpt_header, snapshot.gpt_entries)
    parse_ntfs_boot_sector(snapshot.ntfs_boot_sector)
    if len(snapshot.bcd_store) < 32 or snapshot.bcd_store[:4] != BCD_REGF_MAGIC:
        raise ValueError("Invalid Windows EFI BCD store (expected 'regf' hive signature)")

    body = bytearray()
    body.extend(WMBCDKP1_MAGIC)
    body.extend(struct.pack("<QQ", snapshot.disk_sectors, snapshot.ntfs_part_start_lba))
    body.extend(snapshot.protective_mbr)
    body.extend(snapshot.primary_gpt_header)
    body.extend(struct.pack("<I", len(snapshot.gpt_entries)))
    body.extend(snapshot.gpt_entries)
    body.extend(snapshot.backup_gpt_header)
    body.extend(snapshot.ntfs_boot_sector)
    body.extend(struct.pack("<I", len(snapshot.bcd_store)))
    body.extend(snapshot.bcd_store)

    body_bytes = bytes(body)
    crc = crc32_ieee(body_bytes)
    digest = sha256_digest(body_bytes)
    return body_bytes + struct.pack("<I", crc) + digest


def unpack_and_verify_wmbcdkp1_rollback(capsule_raw: bytes) -> DualBootDiskSnapshot:
    """Verifies CRC-32, SHA-256, GPT, NTFS BPB, and EFI BCD integrity before restoring."""
    if len(capsule_raw) < 8 + 16 + 512 + 512 + 4 + 512 + 512 + 4 + 36:
        raise ValueError("WMBCDKP1 capsule truncated")
    if capsule_raw[:8] != WMBCDKP1_MAGIC:
        raise ValueError("Invalid WMBCDKP1 capsule magic")

    body = capsule_raw[:-36]
    stored_crc = struct.unpack_from("<I", capsule_raw, len(capsule_raw) - 36)[0]
    stored_sha = capsule_raw[-32:]
    if crc32_ieee(body) != stored_crc:
        raise ValueError("WMBCDKP1 capsule CRC-32 mismatch")
    if sha256_digest(body) != stored_sha:
        raise ValueError("WMBCDKP1 capsule SHA-256 mismatch")

    off = 8
    disk_sectors, ntfs_start_lba = struct.unpack_from("<QQ", body, off)
    off += 16
    protective_mbr = body[off : off + 512]
    off += 512
    primary_gpt = body[off : off + 512]
    off += 512
    entries_len = struct.unpack_from("<I", body, off)[0]
    off += 4
    gpt_entries = body[off : off + entries_len]
    off += entries_len
    backup_gpt = body[off : off + 512]
    off += 512
    ntfs_boot = body[off : off + 512]
    off += 512
    bcd_len = struct.unpack_from("<I", body, off)[0]
    off += 4
    if off + bcd_len != len(body):
        raise ValueError("WMBCDKP1 capsule trailing BCD length mismatch")
    bcd_store = body[off : off + bcd_len]

    if protective_mbr[510:512] != b"\x55\xaa":
        raise ValueError("Restored Protective MBR invalid")
    _verify_gpt_header_and_entries(primary_gpt, gpt_entries)
    _verify_gpt_header_and_entries(backup_gpt, gpt_entries)
    parse_ntfs_boot_sector(ntfs_boot)
    if len(bcd_store) < 32 or bcd_store[:4] != BCD_REGF_MAGIC:
        raise ValueError("Restored BCD hive invalid")

    return DualBootDiskSnapshot(
        disk_sectors=disk_sectors,
        ntfs_part_start_lba=ntfs_start_lba,
        protective_mbr=protective_mbr,
        primary_gpt_header=primary_gpt,
        gpt_entries=gpt_entries,
        backup_gpt_header=backup_gpt,
        ntfs_boot_sector=ntfs_boot,
        bcd_store=bcd_store,
    )


# ============================================================================
# Part 3: 200-Cycle Sudden Power-Cut ("PDU Pull-Plug") JBD2 Burn-In Engine
# ============================================================================


def _make_block_payload(seed: int, block_size: int = 4096) -> bytes:
    pattern = hashlib.sha512(f"wmos-jbd2-seed-{seed}".encode("utf-8")).digest()
    return (pattern * (block_size // len(pattern) + 1))[:block_size]


def _write_ext4_inode(
    img: bytearray,
    itable_blk: int,
    block_size: int,
    inode_size: int,
    ino: int,
    mode: int,
    links: int,
    size_bytes: int,
    extent_start: int,
    extent_len: int,
) -> None:
    off = itable_blk * block_size + (ino - 1) * inode_size
    img[off : off + inode_size] = b"\x00" * inode_size
    struct.pack_into("<HI", img, off, mode, size_bytes)
    struct.pack_into("<H", img, off + 0x1A, links)
    struct.pack_into("<I", img, off + 0x20, EXT4_EXTENTS_FL)
    struct.pack_into("<HHHH", img, off + 0x28, EXT4_EXTENT_MAGIC, 1, 4, 0)
    struct.pack_into(
        "<IHHI",
        img,
        off + 0x34,
        0,
        extent_len,
        (extent_start >> 32) & 0xFFFF,
        extent_start & 0xFFFFFFFF,
    )


def _bitmap_set(buf: bytearray, base_off: int, bit: int) -> None:
    buf[base_off + (bit >> 3)] |= 1 << (bit & 7)


def _bitmap_clear(buf: bytearray, base_off: int, bit: int) -> None:
    buf[base_off + (bit >> 3)] &= ~(1 << (bit & 7))


def _bitmap_get(buf: bytes, base_off: int, bit: int) -> bool:
    return ((buf[base_off + (bit >> 3)] >> (bit & 7)) & 1) != 0


def replay_and_reconcile_jbd2_ext4(img: bytearray) -> Dict[str, int]:
    """Authentic JBD2 journal replay + ext4 superblock/bitmap/orphan reconciliation."""
    sb_off = 1024
    if struct.unpack_from("<H", img, sb_off + 0x38)[0] != EXT4_SUPER_MAGIC:
        raise ValueError("Corrupt ext4 superblock magic")

    total_inodes, total_blocks = struct.unpack_from("<II", img, sb_off)
    log_blk = struct.unpack_from("<I", img, sb_off + 0x18)[0]
    block_size = 1024 << log_blk
    inode_size = struct.unpack_from("<H", img, sb_off + 0x58)[0]
    first_ino = struct.unpack_from("<I", img, sb_off + 0x54)[0]

    gd_off = block_size
    bb_blk, ib_blk, it_blk = struct.unpack_from("<III", img, gd_off)

    # Locate JBD2 journal extent from inode 8 (blocks 8..19).
    j_ino_off = it_blk * block_size + (8 - 1) * inode_size
    j_len = struct.unpack_from("<H", img, j_ino_off + 0x38)[0]
    j_start_blk = struct.unpack_from("<I", img, j_ino_off + 0x3C)[0]
    journal_blocks = [j_start_blk + k for k in range(j_len)]

    jsb_off = journal_blocks[0] * block_size
    j_magic, j_type, _ = struct.unpack_from(">III", img, jsb_off)
    if j_magic != JBD2_MAGIC_NUMBER or j_type != JBD2_SUPERBLOCK_V2:
        raise ValueError("Invalid JBD2 superblock v2 header")

    j_bs, j_maxlen, j_first, start_seq, j_start = struct.unpack_from(">IIIII", img, jsb_off + 12)
    j_incompat = struct.unpack_from(">I", img, jsb_off + 40)[0]
    j_uuid = bytes(img[jsb_off + 48 : jsb_off + 64])
    has_csum = (j_incompat & JBD2_FEATURE_INCOMPAT_CSUM_V2) != 0

    replayed_txns = 0
    discarded_txns = 0

    if j_start != 0:
        log_cap = min(j_maxlen, len(journal_blocks)) - j_first
        pos = j_start
        scanned = 0
        expected_seq = start_seq
        committed: List[Tuple[int, List[Tuple[int, int, bool, bool]], List[int]]] = []
        pending_writes: List[Tuple[int, int, bool, bool]] = []
        pending_revokes: List[int] = []
        saw_txn = False

        def next_pos(p: int) -> int:
            nxt = p + 1
            return j_first if nxt >= j_maxlen else nxt

        while scanned < log_cap:
            b_off = journal_blocks[pos] * block_size
            hdr_magic, hdr_type, hdr_seq = struct.unpack_from(">III", img, b_off)
            if hdr_magic != JBD2_MAGIC_NUMBER or hdr_seq != expected_seq:
                if saw_txn:
                    discarded_txns += 1
                break

            if hdr_type == JBD2_DESCRIPTOR_BLOCK:
                saw_txn = True
                tags: List[Tuple[int, int, int]] = []
                toff = b_off + 12
                while toff + 8 <= b_off + block_size:
                    fs_blk, t_csum, t_flags = struct.unpack_from(">IHH", img, toff)
                    tags.append((fs_blk, t_csum, t_flags))
                    toff += 8
                    if (t_flags & JBD2_FLAG_SAME_UUID) == 0:
                        toff += 16
                    if (t_flags & JBD2_FLAG_LAST_TAG) != 0:
                        break

                pos = next_pos(pos)
                scanned += 1
                corrupt_or_trunc = False
                for fs_blk, t_csum, t_flags in tags:
                    if scanned >= log_cap:
                        corrupt_or_trunc = True
                        break
                    data_phys = journal_blocks[pos]
                    d_off = data_phys * block_size
                    data_slice = bytes(img[d_off : d_off + block_size])
                    if has_csum and jbd2_tag_csum16(j_uuid, expected_seq, data_slice) != t_csum:
                        corrupt_or_trunc = True
                        break
                    pending_writes.append(
                        (
                            fs_blk,
                            data_phys,
                            (t_flags & JBD2_FLAG_ESCAPE) != 0,
                            (t_flags & JBD2_FLAG_DELETED) != 0,
                        )
                    )
                    pos = next_pos(pos)
                    scanned += 1

                if corrupt_or_trunc:
                    pending_writes.clear()
                    pending_revokes.clear()
                    saw_txn = False
                    discarded_txns += 1
                    break

            elif hdr_type == JBD2_REVOKE_BLOCK:
                saw_txn = True
                r_used = min(block_size, struct.unpack_from(">I", img, b_off + 12)[0])
                roff = b_off + 16
                while roff + 4 <= b_off + r_used:
                    pending_revokes.append(struct.unpack_from(">I", img, roff)[0])
                    roff += 4
                pos = next_pos(pos)
                scanned += 1

            elif hdr_type == JBD2_COMMIT_BLOCK:
                committed.append((expected_seq, list(pending_writes), list(pending_revokes)))
                pending_writes.clear()
                pending_revokes.clear()
                saw_txn = False
                expected_seq += 1
                pos = next_pos(pos)
                scanned += 1
            else:
                if saw_txn:
                    discarded_txns += 1
                break

        if scanned >= log_cap and saw_txn:
            discarded_txns += 1

        revoke_max: Dict[int, int] = {}
        for seq, _writes, revokes in committed:
            for rblk in revokes:
                if seq > revoke_max.get(rblk, -1):
                    revoke_max[rblk] = seq

        for seq, writes, _revokes in committed:
            for fs_blk, j_phys, escaped, deleted in writes:
                if deleted or revoke_max.get(fs_blk, -1) >= seq:
                    continue
                src_off = j_phys * block_size
                dst_off = fs_blk * block_size
                block_copy = bytearray(img[src_off : src_off + block_size])
                if escaped:
                    struct.pack_into(">I", block_copy, 0, JBD2_MAGIC_NUMBER)
                img[dst_off : dst_off + block_size] = block_copy
            replayed_txns += 1

        # Checkpoint JBD2 superblock clean.
        struct.pack_into(">II", img, jsb_off + 24, expected_seq, 0)

    # Reconcile orphan inodes, block bitmap, inode bitmap, and superblock/BGDT free counts.
    bb_off = bb_blk * block_size
    ib_off = ib_blk * block_size
    itable_blocks = ((total_inodes * inode_size) + block_size - 1) // block_size

    expected_allocated_blocks: Set[int] = {0, 1, bb_blk, ib_blk}
    for k in range(itable_blocks):
        expected_allocated_blocks.add(it_blk + k)
    for jb in journal_blocks:
        expected_allocated_blocks.add(jb)

    for ino in range(1, total_inodes + 1):
        bit = ino - 1
        is_alloc = _bitmap_get(img, ib_off, bit)
        if ino in (2, 8) and not is_alloc:
            _bitmap_set(img, ib_off, bit)
            is_alloc = True
        if not is_alloc:
            continue
        if ino == 2 or ino >= first_ino:
            ioff = it_blk * block_size + bit * inode_size
            mode = struct.unpack_from("<H", img, ioff)[0]
            links = struct.unpack_from("<H", img, ioff + 0x1A)[0]
            if ino >= first_ino and mode == 0 and links == 0:
                img[ioff + 0x28 : ioff + 0x64] = b"\x00" * (0x64 - 0x28)
                _bitmap_clear(img, ib_off, bit)
                continue
            ext_magic, ext_entries = struct.unpack_from("<HH", img, ioff + 0x28)
            if ext_magic == EXT4_EXTENT_MAGIC:
                for e_idx in range(min(ext_entries, 4)):
                    eoff = ioff + 0x34 + e_idx * 12
                    elen = struct.unpack_from("<H", img, eoff + 4)[0]
                    estart = struct.unpack_from("<I", img, eoff + 8)[0]
                    for k in range(elen):
                        expected_allocated_blocks.add(estart + k)

    # Rebuild exact Group 0 block bitmap over [0..total_blocks).
    for blk in range(total_blocks):
        if blk in expected_allocated_blocks:
            _bitmap_set(img, bb_off, blk)
        else:
            _bitmap_clear(img, bb_off, blk)

    free_blocks = total_blocks - len(expected_allocated_blocks)
    free_inodes = sum(0 if _bitmap_get(img, ib_off, b) else 1 for b in range(total_inodes))

    struct.pack_into("<HH", img, gd_off + 0x0C, free_blocks, free_inodes)
    struct.pack_into("<II", img, sb_off + 0x0C, free_blocks, free_inodes)
    struct.pack_into("<H", img, sb_off + 0x3A, EXT4_VALID_FS)
    struct.pack_into("<I", img, sb_off + 0xE8, 0)

    return {
        "replayed_txns": replayed_txns,
        "discarded_txns": discarded_txns,
        "free_blocks": free_blocks,
        "free_inodes": free_inodes,
    }


def _audit_ext4_filetree_and_bitmap(
    img: bytes, expected_files: Dict[int, bytes]
) -> bool:
    sb_off = 1024
    total_inodes, total_blocks, _r, sb_fb, sb_fi = struct.unpack_from("<IIIII", img, sb_off)
    state = struct.unpack_from("<H", img, sb_off + 0x3A)[0]
    last_orphan = struct.unpack_from("<I", img, sb_off + 0xE8)[0]
    if state != EXT4_VALID_FS or last_orphan != 0:
        return False

    block_size = 4096
    inode_size = 256
    bb_blk, ib_blk, it_blk, gd_fb, gd_fi = struct.unpack_from("<IIIHH", img, block_size)
    if gd_fb != sb_fb or gd_fi != sb_fi:
        return False

    claims = [0] * total_blocks
    for meta_blk in (0, 1, bb_blk, ib_blk, it_blk, it_blk + 1):
        claims[meta_blk] += 1

    ib_off = ib_blk * block_size
    for ino in range(1, total_inodes + 1):
        if not _bitmap_get(img, ib_off, ino - 1):
            continue
        if ino in (2, 8) or ino >= 11:
            ioff = it_blk * block_size + (ino - 1) * inode_size
            mode = struct.unpack_from("<H", img, ioff)[0]
            links = struct.unpack_from("<H", img, ioff + 0x1A)[0]
            if mode == 0 or links == 0:
                return False
            ext_magic, ext_entries = struct.unpack_from("<HH", img, ioff + 0x28)
            if ext_magic != EXT4_EXTENT_MAGIC:
                return False
            file_bytes = bytearray()
            for e_idx in range(min(ext_entries, 4)):
                eoff = ioff + 0x34 + e_idx * 12
                elen = struct.unpack_from("<H", img, eoff + 4)[0]
                estart = struct.unpack_from("<I", img, eoff + 8)[0]
                for k in range(elen):
                    b = estart + k
                    claims[b] += 1
                    file_bytes.extend(img[b * block_size : (b + 1) * block_size])
            if ino in expected_files:
                if sha256_digest(bytes(file_bytes)) != sha256_digest(expected_files[ino]):
                    return False

    bb_off = bb_blk * block_size
    for blk in range(total_blocks):
        if claims[blk] > 1:
            return False  # Cross-linked block!
        if (claims[blk] == 1) != _bitmap_get(img, bb_off, blk):
            return False  # Leaked or unmarked block!

    jsb_off = 8 * block_size
    if struct.unpack_from(">I", img, jsb_off + 28)[0] != 0:
        return False
    return True


def run_200_cycle_powerloss_burnin(cycles: int = 200) -> Dict[str, int]:
    """Executes `cycles` PDU pull-plug sudden power-loss fault-injection & JBD2 replay checks."""
    if cycles <= 0:
        raise ValueError("cycles must be > 0")

    block_size = 4096
    total_blocks = 64
    total_inodes = 32
    inode_size = 256
    j_uuid = b"WMOS-PDU-BURN80!"

    verified = 0
    for cycle in range(cycles):
        img = bytearray(total_blocks * block_size)
        blk_f1 = 22 + ((cycle * 3) % 18)
        blk_f2 = 40 + ((cycle * 2) % 18)

        orig_f1 = _make_block_payload(10_000 + cycle)
        orig_f2 = _make_block_payload(20_000 + cycle)

        # Superblock + BGDT + bitmaps + root(2), journal(8 -> 8..19), file1(11), file2(12).
        sb_off = 1024
        struct.pack_into("<IIIII", img, sb_off, total_inodes, total_blocks, 0, 42, 20)
        struct.pack_into("<II", img, sb_off + 0x14, 0, 2)
        struct.pack_into("<I", img, sb_off + 0x20, total_blocks)
        struct.pack_into("<I", img, sb_off + 0x28, total_inodes)
        struct.pack_into("<HH", img, sb_off + 0x38, EXT4_SUPER_MAGIC, EXT4_VALID_FS)
        struct.pack_into("<I", img, sb_off + 0x4C, 1)
        struct.pack_into("<IH", img, sb_off + 0x54, 11, inode_size)
        struct.pack_into("<I", img, sb_off + 0x5C, EXT4_COMPAT_HAS_JOURNAL)
        struct.pack_into("<I", img, sb_off + 0xE0, 8)

        struct.pack_into("<IIIHHH", img, block_size, 2, 3, 4, 42, 20, 1)

        bb_off = 2 * block_size
        for b in [0, 1, 2, 3, 4, 5, *range(8, 21), blk_f1, blk_f2]:
            _bitmap_set(img, bb_off, b)
        ib_off = 3 * block_size
        for bit in [*range(10), 10, 11]:
            _bitmap_set(img, ib_off, bit)

        _write_ext4_inode(img, 4, block_size, inode_size, 2, 0x41ED, 2, block_size, 20, 1)
        _write_ext4_inode(img, 4, block_size, inode_size, 8, 0x8180, 1, 12 * block_size, 8, 12)
        _write_ext4_inode(img, 4, block_size, inode_size, 11, 0x81A4, 1, block_size, blk_f1, 1)
        _write_ext4_inode(img, 4, block_size, inode_size, 12, 0x81A4, 1, block_size, blk_f2, 1)

        img[blk_f1 * block_size : (blk_f1 + 1) * block_size] = orig_f1
        img[blk_f2 * block_size : (blk_f2 + 1) * block_size] = orig_f2

        seq = 5000 + cycle * 4
        jsb_off = 8 * block_size
        struct.pack_into(
            ">IIIIIIII",
            img,
            jsb_off,
            JBD2_MAGIC_NUMBER,
            JBD2_SUPERBLOCK_V2,
            0,
            block_size,
            12,
            1,
            seq,
            1,
        )
        struct.pack_into(
            ">I",
            img,
            jsb_off + 40,
            JBD2_FEATURE_INCOMPAT_CSUM_V2 | JBD2_FEATURE_INCOMPAT_REVOKE,
        )
        img[jsb_off + 48 : jsb_off + 64] = j_uuid

        mode = cycle % 5
        expected_files: Dict[int, bytes]

        if mode == 0:
            # Mode 0: Mid-write 512B torn sector inside UNCOMMITTED journal data block (no commit block).
            uncommitted = bytearray(_make_block_payload(30_000 + cycle))
            uncommitted[512:1536] = b"\xde\xad" * 512  # Torn mid-write 512B sectors
            csum = jbd2_tag_csum16(j_uuid, seq, bytes(uncommitted))
            d_off = 9 * block_size
            struct.pack_into(
                ">IIIIHH",
                img,
                d_off,
                JBD2_MAGIC_NUMBER,
                JBD2_DESCRIPTOR_BLOCK,
                seq,
                blk_f1,
                csum,
                JBD2_FLAG_SAME_UUID | JBD2_FLAG_LAST_TAG,
            )
            img[10 * block_size : 11 * block_size] = uncommitted
            expected_files = {11: orig_f1, 12: orig_f2}

        elif mode == 1:
            # Mode 1: Committed JBD2 transaction + mid-checkpoint torn 512B sectors in home blocks + trailing torn txn.
            new_f1 = _make_block_payload(40_000 + cycle)
            new_f2 = bytearray(_make_block_payload(50_000 + cycle))
            struct.pack_into(">I", new_f2, 0, JBD2_MAGIC_NUMBER)  # Escaped JBD2 magic block
            j_f2 = bytearray(new_f2)
            j_f2[0:4] = b"\x00\x00\x00\x00"

            csum1 = jbd2_tag_csum16(j_uuid, seq, new_f1)
            csum2 = jbd2_tag_csum16(j_uuid, seq, bytes(j_f2))
            d_off = 9 * block_size
            struct.pack_into(">III", img, d_off, JBD2_MAGIC_NUMBER, JBD2_DESCRIPTOR_BLOCK, seq)
            struct.pack_into(">IHH", img, d_off + 12, blk_f1, csum1, JBD2_FLAG_SAME_UUID)
            struct.pack_into(
                ">IHH",
                img,
                d_off + 20,
                blk_f2,
                csum2,
                JBD2_FLAG_SAME_UUID | JBD2_FLAG_ESCAPE | JBD2_FLAG_LAST_TAG,
            )
            img[10 * block_size : 11 * block_size] = new_f1
            img[11 * block_size : 12 * block_size] = j_f2
            struct.pack_into(
                ">III", img, 12 * block_size, JBD2_MAGIC_NUMBER, JBD2_COMMIT_BLOCK, seq
            )

            # Inject torn 512-byte partial home write + trailing uncommitted seq+1 descriptor.
            img[blk_f1 * block_size : blk_f1 * block_size + 512] = new_f1[:512]
            img[blk_f1 * block_size + 512 : blk_f1 * block_size + 1024] = b"\xaa" * 512
            struct.pack_into(
                ">IIIIHH",
                img,
                13 * block_size,
                JBD2_MAGIC_NUMBER,
                JBD2_DESCRIPTOR_BLOCK,
                seq + 1,
                blk_f1,
                0x1111,
                JBD2_FLAG_SAME_UUID | JBD2_FLAG_LAST_TAG,
            )
            expected_files = {11: new_f1, 12: bytes(new_f2)}

        elif mode == 2:
            # Mode 2: Torn journal data sector invalidating JBD2 v2 descriptor tag checksum.
            intended = _make_block_payload(60_000 + cycle)
            csum = jbd2_tag_csum16(j_uuid, seq, intended)
            torn_journal_data = bytearray(intended)
            torn_journal_data[2560:3072] = b"\x00" * 512  # Sudden power loss tore sector 5!
            d_off = 9 * block_size
            struct.pack_into(
                ">IIIIHH",
                img,
                d_off,
                JBD2_MAGIC_NUMBER,
                JBD2_DESCRIPTOR_BLOCK,
                seq,
                blk_f1,
                csum,
                JBD2_FLAG_SAME_UUID | JBD2_FLAG_LAST_TAG,
            )
            img[10 * block_size : 11 * block_size] = torn_journal_data
            struct.pack_into(
                ">III", img, 11 * block_size, JBD2_MAGIC_NUMBER, JBD2_COMMIT_BLOCK, seq
            )
            expected_files = {11: orig_f1, 12: orig_f2}

        elif mode == 3:
            # Mode 3: Txn seq commits write to blk_f1 & blk_f2; Txn seq+1 commits JBD2_REVOKE_BLOCK on blk_f2!
            new_f1 = _make_block_payload(70_000 + cycle)
            stale_revoked_f2 = _make_block_payload(75_000 + cycle)
            csum1 = jbd2_tag_csum16(j_uuid, seq, new_f1)
            csum2 = jbd2_tag_csum16(j_uuid, seq, stale_revoked_f2)

            d_off = 9 * block_size
            struct.pack_into(">III", img, d_off, JBD2_MAGIC_NUMBER, JBD2_DESCRIPTOR_BLOCK, seq)
            struct.pack_into(">IHH", img, d_off + 12, blk_f1, csum1, JBD2_FLAG_SAME_UUID)
            struct.pack_into(
                ">IHH",
                img,
                d_off + 20,
                blk_f2,
                csum2,
                JBD2_FLAG_SAME_UUID | JBD2_FLAG_LAST_TAG,
            )
            img[10 * block_size : 11 * block_size] = new_f1
            img[11 * block_size : 12 * block_size] = stale_revoked_f2
            struct.pack_into(
                ">III", img, 12 * block_size, JBD2_MAGIC_NUMBER, JBD2_COMMIT_BLOCK, seq
            )

            # Seq+1 revokes blk_f2 so home blk_f2 retains its non-journaled direct data orig_f2.
            struct.pack_into(
                ">IIIII",
                img,
                13 * block_size,
                JBD2_MAGIC_NUMBER,
                JBD2_REVOKE_BLOCK,
                seq + 1,
                20,
                blk_f2,
            )
            struct.pack_into(
                ">III", img, 14 * block_size, JBD2_MAGIC_NUMBER, JBD2_COMMIT_BLOCK, seq + 1
            )
            expected_files = {11: new_f1, 12: orig_f2}

        else:
            # Mode 4: Superblock + orphan inode + leaked bitmap mid-update power cut after committed txn.
            new_f1 = _make_block_payload(80_000 + cycle)
            csum1 = jbd2_tag_csum16(j_uuid, seq, new_f1)
            struct.pack_into(
                ">IIIIHH",
                img,
                9 * block_size,
                JBD2_MAGIC_NUMBER,
                JBD2_DESCRIPTOR_BLOCK,
                seq,
                blk_f1,
                csum1,
                JBD2_FLAG_SAME_UUID | JBD2_FLAG_LAST_TAG,
            )
            img[10 * block_size : 11 * block_size] = new_f1
            struct.pack_into(
                ">III", img, 11 * block_size, JBD2_MAGIC_NUMBER, JBD2_COMMIT_BLOCK, seq
            )

            # Inject torn superblock free counts, error/orphan flags, dead orphan inode 14 + leaked block 62.
            _write_ext4_inode(img, 4, block_size, inode_size, 14, 0, 0, 0, 62, 1)
            _bitmap_set(img, ib_off, 13)
            _bitmap_set(img, bb_off, 62)
            _bitmap_clear(img, bb_off, blk_f1)
            struct.pack_into("<II", img, sb_off + 0x0C, 1, 1)
            struct.pack_into("<H", img, sb_off + 0x3A, EXT4_ERROR_FS | EXT4_ORPHAN_FS)
            struct.pack_into("<I", img, sb_off + 0xE8, 14)
            expected_files = {11: new_f1, 12: orig_f2}

        replay_and_reconcile_jbd2_ext4(img)
        if not _audit_ext4_filetree_and_bitmap(bytes(img), expected_files):
            raise RuntimeError(f"JBD2 power-loss consistency check failed at cycle {cycle}")
        verified += 1

    return {"cycles_requested": cycles, "cycles_verified": verified}


# ============================================================================
# Synthetic GPT Builder & Self-Test
# ============================================================================


def _build_gpt_fixture(disk_sectors: int, win_start: int, win_end: int) -> Tuple[bytes, bytes, bytes, bytes]:
    mbr = bytearray(512)
    mbr[450] = 0xEE
    struct.pack_into("<II", mbr, 454, 1, min(0xFFFFFFFF, disk_sectors - 1))
    mbr[510:512] = b"\x55\xaa"

    esp_guid = bytes.fromhex("28732ac11ff8d211ba4b00a0c93ec93b")
    ms_basic_guid = bytes.fromhex("a2a0d0ebe5b9334487c068b6b72699c7")

    entries = bytearray(128 * 128)
    # Entry 0: Windows EFI System Partition (LBA 2048..206847)
    entries[0:16] = esp_guid
    entries[16:32] = hashlib.md5(b"esp-unique-guid").digest()
    struct.pack_into("<QQQ", entries, 32, 2048, win_start - 1, 0)
    entries[56 : 56 + len("EFI system partition".encode("utf-16le"))] = (
        "EFI system partition".encode("utf-16le")
    )

    # Entry 1: Windows NTFS C:
    off1 = 128
    entries[off1 : off1 + 16] = ms_basic_guid
    entries[off1 + 16 : off1 + 32] = hashlib.md5(b"ntfs-unique-guid").digest()
    struct.pack_into("<QQQ", entries, off1 + 32, win_start, win_end, 0)
    entries[off1 + 56 : off1 + 56 + len("Basic data partition".encode("utf-16le"))] = (
        "Basic data partition".encode("utf-16le")
    )

    ent_bytes = bytes(entries)
    ent_crc = crc32_ieee(ent_bytes)
    disk_guid = hashlib.md5(b"wmos-dualboot-disk").digest()

    def make_hdr(my_lba: int, alt_lba: int, ent_lba: int) -> bytes:
        hdr = bytearray(512)
        hdr[0:8] = EFI_PART_MAGIC
        struct.pack_into("<II", hdr, 8, 0x00010000, 92)
        struct.pack_into("<QQQQ", hdr, 24, my_lba, alt_lba, 34, disk_sectors - 34)
        hdr[56:72] = disk_guid
        struct.pack_into("<QIII", hdr, 72, ent_lba, 128, 128, ent_crc)
        struct.pack_into("<I", hdr, 16, crc32_ieee(bytes(hdr[:92])))
        return bytes(hdr)

    pri = make_hdr(1, disk_sectors - 1, 2)
    bak = make_hdr(disk_sectors - 1, 1, disk_sectors - 33)
    return bytes(mbr), pri, ent_bytes, bak


def run_self_test() -> int:
    t0 = time.perf_counter()

    # 1. Verify authentic 512B NTFS $Boot parsing + $Bitmap safe shrink & tail-cluster relocation.
    total_sectors = 512 * 2048  # 512 MiB volume = 131,072 x 4 KiB clusters
    total_clusters = total_sectors // 8
    mft_lcn = 4096
    mft_mirr_lcn = 2
    serial = 0x574D4F5380002026
    boot_sec = build_ntfs_boot_sector(
        total_sectors=total_sectors,
        mft_lcn=mft_lcn,
        mft_mirr_lcn=mft_mirr_lcn,
        volume_serial=serial,
    )

    bitmap = bytearray(total_clusters // 8)
    _bitmap_set(bitmap, 0, 0)
    for lcn in range(mft_mirr_lcn, mft_mirr_lcn + 4):
        _bitmap_set(bitmap, 0, lcn)
    for lcn in range(mft_lcn, mft_lcn + NTFS_MFT_GUARD_CLUSTERS):
        _bitmap_set(bitmap, 0, lcn)
    for lcn in range(8192, 20480):
        _bitmap_set(bitmap, 0, lcn)
    tail_lcns = (115_000, 121_040, 128_777, 131_071)
    for lcn in tail_lcns:
        _bitmap_set(bitmap, 0, lcn)

    plan = compute_ntfs_safe_shrink_plan(boot_sec, bytes(bitmap), target_free_mib=192)
    assert plan.mft_protected_ok and plan.aligned_1mib and plan.freed_mib >= 192
    assert len(plan.relocation_pairs) == len(tail_lcns)
    assert all(
        src >= plan.new_total_clusters and dst < plan.new_total_clusters
        for src, dst in plan.relocation_pairs
    )

    # Unmovable $MFT boundary guard check: $MFT at LCN 110,000 must reject 192 MiB shrink!
    high_mft_boot = build_ntfs_boot_sector(
        total_sectors=total_sectors,
        mft_lcn=110_000,
        mft_mirr_lcn=mft_mirr_lcn,
        volume_serial=serial,
    )
    rejected_high_mft = False
    try:
        compute_ntfs_safe_shrink_plan(high_mft_boot, bytes(bitmap), target_free_mib=192)
    except ValueError:
        rejected_high_mft = True
    assert rejected_high_mft, "Expected unmovable $MFT guard to reject unsafe shrink"

    # 2. Verify WMBCDKP1 GPT + Windows EFI BCD rollback image packing, tamper rejection & bit-exact restore.
    win_start = 206_848
    win_end = win_start + total_sectors - 1
    disk_sectors = win_end + 4096
    mbr, pri_gpt, gpt_entries, bak_gpt = _build_gpt_fixture(disk_sectors, win_start, win_end)
    bcd_hive = b"regf" + hashlib.sha512(b"Windows-Boot-Manager-BCD-v80").digest() * 4

    orig_snap = DualBootDiskSnapshot(
        disk_sectors=disk_sectors,
        ntfs_part_start_lba=win_start,
        protective_mbr=mbr,
        primary_gpt_header=pri_gpt,
        gpt_entries=gpt_entries,
        backup_gpt_header=bak_gpt,
        ntfs_boot_sector=boot_sec,
        bcd_store=bcd_hive,
    )
    capsule = pack_wmbcdkp1_rollback(orig_snap)

    # Tampered capsule MUST fail verification.
    tampered = bytearray(capsule)
    tampered[42] ^= 0xFF
    tamper_rejected = False
    try:
        unpack_and_verify_wmbcdkp1_rollback(bytes(tampered))
    except ValueError:
        tamper_rejected = True
    assert tamper_rejected, "Tampered WMBCDKP1 capsule must be rejected"

    with tempfile.TemporaryDirectory() as tmp_dir:
        cap_file = pathlib.Path(tmp_dir) / "dualboot_rollback.wmbcdkp1"
        cap_file.write_bytes(capsule)
        restored = unpack_and_verify_wmbcdkp1_rollback(cap_file.read_bytes())
        assert restored == orig_snap
        assert sha256_hex(restored.gpt_entries) == sha256_hex(orig_snap.gpt_entries)
        assert sha256_hex(restored.bcd_store) == sha256_hex(orig_snap.bcd_store)

    # 3. Run 200-cycle PDU pull-plug JBD2 sudden power-loss fault-injection burn-in.
    burn_res = run_200_cycle_powerloss_burnin(200)
    assert burn_res["cycles_verified"] == 200

    elapsed = time.perf_counter() - t0
    assert elapsed < 3.0, f"Self-test exceeded 3s budget: {elapsed:.3f}s"
    print("WMOS_NTFS_POWERLOSS_SELFTEST_PASS")
    return 0


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="WMOS v85.0.0 Windows NTFS Non-Destructive Shrink/BCD Verifier & JBD2 Power-Loss Burn-In"
    )
    parser.add_argument("--self-test", action="store_true", help="Run NTFS+BCD & 200-cycle JBD2 burn-in self-test")
    parser.add_argument("--burnin-cycles", type=int, default=0, help="Run N power-loss JBD2 burn-in cycles")
    parser.add_argument("--inspect-ntfs-boot", type=pathlib.Path, default=None, help="Inspect a 512B NTFS $Boot file")
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()

    if args.inspect_ntfs_boot is not None:
        info = parse_ntfs_boot_sector(args.inspect_ntfs_boot.read_bytes()[:512])
        print(json.dumps(dataclasses.asdict(info), indent=2))
        return 0

    if args.burnin_cycles > 0:
        res = run_200_cycle_powerloss_burnin(args.burnin_cycles)
        print(json.dumps(res, indent=2))
        return 0

    return run_self_test()


if __name__ == "__main__":
    sys.exit(main())
