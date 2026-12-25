#!/usr/bin/env python3
"""WMOS Offline Linux Chromium MicroVM Image Builder (WMOS-CHROMIUM-VM-V1).

Pure Python 3 standard-library cross-platform builder (Windows / Linux / macOS)
that stages or downloads an offline-bootable Hardware VT-x / AMD-V Linux x86_64
Chromium MicroVM disk image (`dist/wmos-chromium-vm.img`) and deterministic
manifest (`dist/wmos-chromium-vm.manifest.json`).

Architecture & Wire Protocol (aligned with `kernel/src/arch/microvm_dev.rs`):
  - Shared Framebuffer (`WMFB`): GPA `0xE0000000`, magic `0x574D4642`, v1, 64B header
  - Shared Input Ring (`WMIN`):  GPA `0xE1000000`, magic `0x574D494E`, v2, 4096B SPSC ring
  - VirtIO-MMIO v2 Block:        GPA `0xD0000000`, IRQ 5 (`/dev/vda`)
  - VirtIO-MMIO v2 Network:      GPA `0xD0001000`, IRQ 6 (`10.0.20.2/24`, GW/DNS `10.0.20.1`)
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from typing import Any

MANIFEST_SCHEMA = "WMOS-CHROMIUM-VM-V1"

WMFB_GPA_DEFAULT = 0xE0000000
WMIN_GPA_DEFAULT = 0xE1000000
WMFB_MAGIC = 0x574D4642  # "WMFB"
WMIN_MAGIC = 0x574D494E  # "WMIN"
WMFB_VERSION = 1
WMIN_VERSION = 2
WMFB_HEADER_BYTES = 64
WMIN_RING_BYTES = 4096
WMIN_RING_CAP = 64
WMIN_URL_SLOTS = 4
WMIN_MAILBOX_CAP = 256
PAGE_SIZE = 4096

VIRTIO_BLK_GPA = 0xD0000000
VIRTIO_BLK_IRQ = 5
VIRTIO_NET_GPA = 0xD0001000
VIRTIO_NET_IRQ = 6

NAT_GUEST_IP = "10.0.20.2"
NAT_GUEST_CIDR = "10.0.20.2/24"
NAT_NETMASK = "255.255.255.0"
NAT_GATEWAY_DNS = "10.0.20.1"

ALPINE_MIRROR_DEFAULT = "https://dl-cdn.alpinelinux.org/alpine"
ALPINE_BRANCH_DEFAULT = "v3.21"
ALPINE_VERSION_DEFAULT = "3.21.3"
ALPINE_ARCH = "x86_64"

ALPINE_PACKAGES: tuple[str, ...] = (
    "chromium",
    "xvfb",
    "font-noto-cjk",
    "mesa-dri-gallium",
    "ttf-dejavu",
    "ca-certificates",
    "dbus",
)

MBR_PART1_START_LBA = 2048  # 1 MiB alignment
SECTOR_BYTES = 512


def align_up(value: int, alignment: int) -> int:
    rem = value % alignment
    return value if rem == 0 else value + (alignment - rem)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(65536)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def pack_wmfb_header(
    width: int = 1024,
    height: int = 768,
    chrome_state: int = 0,
    frame_seq: int = 0,
) -> bytes:
    """Packs the 64-byte SharedFbHeader matching `microvm_dev.rs` & C99 guest daemon."""
    if not (64 <= width <= 4096 and 64 <= height <= 2160):
        raise ValueError(f"Unsupported WMFB surface dimensions: {width}x{height}")
    return struct.pack(
        "<16I",
        WMFB_MAGIC,
        WMFB_VERSION,
        width,
        height,
        width,  # stride in pixels
        frame_seq,
        0,
        0,
        0,
        0,
        chrome_state,
        0,
        0,
        0,
        0,
        0,
    )


def pack_wmin_ring_empty() -> bytes:
    """Packs an initialized 4096-byte SharedInputRing v2 page matching `microvm_dev.rs`."""
    header = struct.pack(
        "<16I",
        WMIN_MAGIC,
        WMIN_VERSION,
        0,  # head
        0,  # tail
        WMIN_RING_CAP,
        0,  # dropped
        0,
        0,
        0,
        0,  # url_lens[4]
        0,
        0,
        0,
        0,
        0,
        0,  # reserved[6]
    )
    body_zeros = bytes(WMIN_RING_BYTES - len(header))
    ring = header + body_zeros
    if len(ring) != WMIN_RING_BYTES:
        raise AssertionError(f"Expected 4096-byte WMIN ring, got {len(ring)}")
    return ring


def build_wmfb_wmin_descriptors(
    width: int = 1024,
    height: int = 768,
    fb_gpa: int = WMFB_GPA_DEFAULT,
    in_gpa: int = WMIN_GPA_DEFAULT,
) -> dict[str, Any]:
    """Builds and validates non-overlapping WMFB & WMIN physical memory descriptors."""
    if not (64 <= width <= 4096 and 64 <= height <= 2160):
        raise ValueError(f"Display dimensions out of bounds: {width}x{height}")
    if fb_gpa % PAGE_SIZE != 0 or in_gpa % PAGE_SIZE != 0:
        raise ValueError("WMFB and WMIN GPAs must be 4 KiB page-aligned")

    pixel_bytes = width * height * 4
    fb_total_bytes = align_up(WMFB_HEADER_BYTES + pixel_bytes, PAGE_SIZE)
    fb_end = fb_gpa + fb_total_bytes
    in_end = in_gpa + WMIN_RING_BYTES

    if not (fb_end <= in_gpa or in_end <= fb_gpa):
        raise ValueError(
            f"WMFB [0x{fb_gpa:08X}..0x{fb_end:08X}) overlaps WMIN [0x{in_gpa:08X}..0x{in_end:08X})"
        )

    events_offset = 64
    url_mailbox_offset = events_offset + (WMIN_RING_CAP * 16)  # 1088
    clipboard_host_offset = url_mailbox_offset + (WMIN_URL_SLOTS * WMIN_MAILBOX_CAP)  # 2112
    clipboard_guest_offset = clipboard_host_offset + WMIN_MAILBOX_CAP  # 2368
    ime_mailbox_offset = clipboard_guest_offset + WMIN_MAILBOX_CAP  # 2624
    pad_offset = ime_mailbox_offset + WMIN_MAILBOX_CAP  # 2880
    pad_bytes = WMIN_RING_BYTES - pad_offset  # 1216

    return {
        "wmfb": {
            "magic_ascii": "WMFB",
            "magic_u32": f"0x{WMFB_MAGIC:08X}",
            "version": WMFB_VERSION,
            "gpa": f"0x{fb_gpa:08X}",
            "gpa_int": fb_gpa,
            "header_bytes": WMFB_HEADER_BYTES,
            "width": width,
            "height": height,
            "pixel_format": "0x00RRGGBB",
            "pixel_bytes": pixel_bytes,
            "mapped_bytes": fb_total_bytes,
        },
        "wmin": {
            "magic_ascii": "WMIN",
            "magic_u32": f"0x{WMIN_MAGIC:08X}",
            "version": WMIN_VERSION,
            "gpa": f"0x{in_gpa:08X}",
            "gpa_int": in_gpa,
            "mapped_bytes": WMIN_RING_BYTES,
            "ring_cap": WMIN_RING_CAP,
            "url_slots": WMIN_URL_SLOTS,
            "mailbox_cap": WMIN_MAILBOX_CAP,
            "offsets": {
                "events": events_offset,
                "url_mailbox": url_mailbox_offset,
                "clipboard_host": clipboard_host_offset,
                "clipboard_guest": clipboard_guest_offset,
                "ime_mailbox": ime_mailbox_offset,
                "pad": pad_offset,
                "pad_bytes": pad_bytes,
            },
        },
        "virtio_mmio": {
            "blk": {
                "gpa": f"0x{VIRTIO_BLK_GPA:08X}",
                "irq": VIRTIO_BLK_IRQ,
                "guest_dev": "/dev/vda",
            },
            "net": {
                "gpa": f"0x{VIRTIO_NET_GPA:08X}",
                "irq": VIRTIO_NET_IRQ,
                "guest_cidr": NAT_GUEST_CIDR,
                "gateway_dns": NAT_GATEWAY_DNS,
            },
        },
    }


def build_kernel_cmdline(
    ram_mib: int = 512,
    fb_gpa: int = WMFB_GPA_DEFAULT,
    in_gpa: int = WMIN_GPA_DEFAULT,
    root_dev: str = "/dev/vda",
) -> str:
    """Builds the deterministic Linux x86_64 MicroVM kernel command line."""
    if not (64 <= ram_mib <= 4096):
        raise ValueError(f"ram_mib must be between 64 and 4096, got {ram_mib}")
    if not root_dev.startswith("/dev/"):
        raise ValueError(f"root_dev must be a /dev/* path, got {root_dev!r}")
    parts = [
        "console=ttyS0,115200n8",
        "earlycon=uart,io,0x3f8,115200n8",
        "nokaslr",
        "noapic",
        "nolapic",
        "acpi=off",
        "pci=off",
        "tsc=reliable",
        "lpj=1000000",
        "reboot=k",
        "panic=-1",
        "iomem=relaxed",
        f"mem={ram_mib}M",
        "rdinit=/init",
        f"virtio_mmio.device=4K@0x{VIRTIO_BLK_GPA:08x}:{VIRTIO_BLK_IRQ}",
        f"virtio_mmio.device=4K@0x{VIRTIO_NET_GPA:08x}:{VIRTIO_NET_IRQ}",
        f"wmos_fb=0x{fb_gpa:08x}",
        f"wmos_in=0x{in_gpa:08x}",
        f"wmos_root={root_dev}",
    ]
    return " ".join(parts)


def generate_init_script(
    width: int = 1024,
    height: int = 768,
    fb_gpa: int = WMFB_GPA_DEFAULT,
    in_gpa: int = WMIN_GPA_DEFAULT,
    default_url: str = "https://qq.com/",
) -> str:
    """Generates the POSIX `/init` startup script with pure LF line endings."""
    fb_hex = f"0x{fb_gpa:08x}"
    in_hex = f"0x{in_gpa:08x}"
    lines = [
        "#!/bin/sh",
        "# WMOS Hardware VT-x / AMD-V Linux Chromium MicroVM PID-1 /init",
        "# Auto-generated by tools/wmos_build_chromium_vm.py (WMOS-CHROMIUM-VM-V1)",
        "set -eu",
        "",
        'export PATH="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"',
        'export HOME="/tmp/home"',
        'export DISPLAY=":99"',
        "",
        "mkdir -p /proc /sys /dev /tmp /run /var/tmp /mnt/root",
        "mount -t proc proc /proc 2>/dev/null || true",
        "mount -t sysfs sysfs /sys 2>/dev/null || true",
        "mount -t devtmpfs devtmpfs /dev 2>/dev/null || true",
        "mkdir -p /dev/pts /dev/shm /tmp/home /tmp/wmos-xvfb /tmp/wmos-chrome-profile",
        "mount -t devpts devpts /dev/pts 2>/dev/null || true",
        "mount -t tmpfs tmpfs /dev/shm 2>/dev/null || true",
        "chmod 1777 /tmp /var/tmp /dev/shm 2>/dev/null || true",
        "",
        f"# Configure VirtIO-Net ({NAT_GUEST_CIDR}, NAT Gateway & DNS {NAT_GATEWAY_DNS})",
        "ip link set lo up 2>/dev/null || ifconfig lo 127.0.0.1 up 2>/dev/null || true",
        "if [ -d /sys/class/net/eth0 ]; then",
        f"    (ip link set eth0 up && ip addr add {NAT_GUEST_CIDR} dev eth0 && ip route add default via {NAT_GATEWAY_DNS}) 2>/dev/null || \\",
        f"    (ifconfig eth0 {NAT_GUEST_IP} netmask {NAT_NETMASK} up && route add default gw {NAT_GATEWAY_DNS}) 2>/dev/null || true",
        "fi",
        f"printf 'nameserver {NAT_GATEWAY_DNS}\\n' > /tmp/resolv.conf 2>/dev/null || true",
        "if [ -w /etc/resolv.conf ] || [ ! -e /etc/resolv.conf ]; then",
        "    cp /tmp/resolv.conf /etc/resolv.conf 2>/dev/null || true",
        "fi",
        "",
        "# Mount VirtIO-Blk rootfs (/dev/vda1 or /dev/vda) if available",
        'ROOT_DEV=""',
        "for cand in /dev/vda1 /dev/vda; do",
        '    if [ -b "${cand}" ]; then',
        '        ROOT_DEV="${cand}"',
        "        break",
        "    fi",
        "done",
        "",
        'if [ -n "${ROOT_DEV}" ] && mount -t ext4 -o ro "${ROOT_DEV}" /mnt/root 2>/dev/null; then',
        '    echo "[wmos-chromium-init] mounted ${ROOT_DEV} -> /mnt/root"',
        "    mkdir -p /mnt/root/proc /mnt/root/sys /mnt/root/dev /mnt/root/tmp",
        "    mount --move /proc /mnt/root/proc 2>/dev/null || true",
        "    mount --move /sys /mnt/root/sys 2>/dev/null || true",
        "    mount --move /dev /mnt/root/dev 2>/dev/null || true",
        "    if [ -x /mnt/root/sbin/wmos-chrome-init ]; then",
        "        exec chroot /mnt/root /sbin/wmos-chrome-init",
        "    fi",
        "    if [ -x /mnt/root/usr/bin/wmos-chrome-guest ]; then",
        "        exec chroot /mnt/root /usr/bin/wmos-chrome-guest \\",
        "            --fb-dev /dev/mem \\",
        f"            --fb-phys {fb_hex} \\",
        f"            --in-phys {in_hex} \\",
        f"            --width {width} \\",
        f"            --height {height} \\",
        "            --chrome-bin /usr/bin/chromium-browser \\",
        f"            --url {default_url}",
        "    fi",
        "fi",
        "",
        "# Launch Xvfb + Chromium + WMFB/WMIN shared-memory bridge directly",
        "if command -v Xvfb >/dev/null 2>&1; then",
        f"    Xvfb :99 -screen 0 {width}x{height}x24 -ac -nolisten tcp >/tmp/xvfb.log 2>&1 &",
        "fi",
        'CHROME_BIN="/usr/bin/chromium-browser"',
        'if [ ! -x "${CHROME_BIN}" ] && [ -x /usr/bin/chromium ]; then',
        '    CHROME_BIN="/usr/bin/chromium"',
        "fi",
        "if [ -x /usr/bin/wmos-chrome-guest ]; then",
        "    exec /usr/bin/wmos-chrome-guest \\",
        "        --fb-dev /dev/mem \\",
        f"        --fb-phys {fb_hex} \\",
        f"        --in-phys {in_hex} \\",
        f"        --width {width} \\",
        f"        --height {height} \\",
        '        --chrome-bin "${CHROME_BIN}" \\',
        f"        --url {default_url}",
        "fi",
        'echo "[wmos-chromium-init] fallback shell (WMFB=' + fb_hex + ' WMIN=' + in_hex + ')"',
        "exec /bin/sh",
        "",
    ]
    return "\n".join(lines)


def pack_cpio_newc_gz(entries: list[tuple[str, int, bytes]]) -> bytes:
    """Packs `(rel_path, mode, payload)` items into a deterministic `070701` `.cpio.gz`."""

    def pad4(length: int) -> bytes:
        rem = length % 4
        return b"" if rem == 0 else (b"\x00" * (4 - rem))

    raw = io.BytesIO()
    seen: set[str] = set()
    ordered = sorted(entries, key=lambda item: item[0])
    if not ordered or ordered[0][0] != ".":
        ordered.insert(0, (".", 0o040755, b""))

    ino = 1
    for rel_path, mode, data in ordered:
        norm = rel_path.strip("/").replace("\\", "/") or "."
        if norm in seen:
            continue
        seen.add(norm)
        is_dir = (mode & 0o170000) == 0o040000
        payload = b"" if is_dir else data
        nlink = 2 if is_dir else 1
        name_bytes = norm.encode("utf-8") + b"\x00"
        header = (
            "070701"
            f"{ino:08x}{mode:08x}{0:08x}{0:08x}"
            f"{nlink:08x}{0:08x}"
            f"{len(payload):08x}{0:08x}{0:08x}{0:08x}{0:08x}"
            f"{len(name_bytes):08x}{0:08x}"
        ).encode("ascii")
        ino += 1
        raw.write(header)
        raw.write(name_bytes)
        raw.write(pad4(len(header) + len(name_bytes)))
        if payload:
            raw.write(payload)
            raw.write(pad4(len(payload)))

    trailer = b"TRAILER!!!\x00"
    tr_hdr = (
        "070701"
        f"{0:08x}{0:08x}{0:08x}{0:08x}"
        f"{1:08x}{0:08x}{0:08x}{0:08x}{0:08x}{0:08x}{0:08x}"
        f"{len(trailer):08x}{0:08x}"
    ).encode("ascii")
    raw.write(tr_hdr)
    raw.write(trailer)
    raw.write(pad4(len(tr_hdr) + len(trailer)))

    gz_out = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=gz_out, compresslevel=9, mtime=0) as gz:
        gz.write(raw.getvalue())
    return gz_out.getvalue()


def build_mbr_sector(part_start_lba: int, part_sectors: int, part_type: int = 0x83) -> bytes:
    """Builds a standard 512-byte MBR sector with one Linux (0x83) primary partition."""
    mbr = bytearray(SECTOR_BYTES)
    mbr[440:444] = b"WMOS"
    entry = struct.pack(
        "<BBBBBBBBII",
        0x80,  # bootable
        0xFE,
        0xFF,
        0xFF,
        part_type & 0xFF,
        0xFE,
        0xFF,
        0xFF,
        part_start_lba,
        part_sectors,
    )
    mbr[446 : 446 + 16] = entry
    mbr[510] = 0x55
    mbr[511] = 0xAA
    return bytes(mbr)


def format_vm_disk_image(
    out_img: Path,
    partition_payload: bytes,
    descriptor_json: bytes,
    min_mib: int = 16,
) -> dict[str, Any]:
    """Formats an MBR-partitioned MicroVM disk image embedding descriptor @ LBA 1 and payload @ LBA 2048."""
    out_img.parent.mkdir(parents=True, exist_ok=True)
    part_offset = MBR_PART1_START_LBA * SECTOR_BYTES
    min_bytes = max(min_mib * 1024 * 1024, part_offset + align_up(len(partition_payload), SECTOR_BYTES))
    total_sectors = align_up(min_bytes, SECTOR_BYTES) // SECTOR_BYTES
    part_sectors = total_sectors - MBR_PART1_START_LBA

    mbr = build_mbr_sector(MBR_PART1_START_LBA, part_sectors, part_type=0x83)
    meta_hdr = MANIFEST_SCHEMA.encode("ascii") + b"\x00" + struct.pack("<I", len(descriptor_json))
    meta_blob = meta_hdr + descriptor_json
    max_meta = (MBR_PART1_START_LBA - 1) * SECTOR_BYTES
    if len(meta_blob) > max_meta:
        raise ValueError("Descriptor JSON exceeds reserved MBR gap")

    with out_img.open("wb") as handle:
        handle.write(mbr)
        handle.write(meta_blob)
        handle.seek(part_offset)
        handle.write(partition_payload)
        handle.seek(total_sectors * SECTOR_BYTES - 1)
        handle.write(b"\x00")

    return {
        "image_path": str(out_img),
        "total_bytes": total_sectors * SECTOR_BYTES,
        "partition_lba": MBR_PART1_START_LBA,
        "partition_sectors": part_sectors,
        "payload_bytes": len(partition_payload),
        "image_sha256": sha256_file(out_img),
    }


def build_manifest(
    width: int = 1024,
    height: int = 768,
    ram_mib: int = 512,
    fb_gpa: int = WMFB_GPA_DEFAULT,
    in_gpa: int = WMIN_GPA_DEFAULT,
    alpine_mirror: str = ALPINE_MIRROR_DEFAULT,
    alpine_branch: str = ALPINE_BRANCH_DEFAULT,
    alpine_version: str = ALPINE_VERSION_DEFAULT,
    artifacts: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Constructs a deterministic `WMOS-CHROMIUM-VM-V1` manifest with canonical SHA-256."""
    descriptors = build_wmfb_wmin_descriptors(width=width, height=height, fb_gpa=fb_gpa, in_gpa=in_gpa)
    cmdline = build_kernel_cmdline(ram_mib=ram_mib, fb_gpa=fb_gpa, in_gpa=in_gpa, root_dev="/dev/vda")
    init_script = generate_init_script(width=width, height=height, fb_gpa=fb_gpa, in_gpa=in_gpa)

    minirootfs_name = f"alpine-minirootfs-{alpine_version}-{ALPINE_ARCH}.tar.gz"
    core: dict[str, Any] = {
        "schema": MANIFEST_SCHEMA,
        "alpine": {
            "arch": ALPINE_ARCH,
            "branch": alpine_branch,
            "version": alpine_version,
            "mirror": alpine_mirror,
            "minirootfs_url": f"{alpine_mirror}/{alpine_branch}/releases/{ALPINE_ARCH}/{minirootfs_name}",
            "vmlinuz_url": f"{alpine_mirror}/{alpine_branch}/releases/{ALPINE_ARCH}/netboot/vmlinuz-virt",
            "packages": list(ALPINE_PACKAGES),
        },
        "vm_config": {
            "ram_mib": ram_mib,
            "display_width": width,
            "display_height": height,
            "kernel_cmdline": cmdline,
            "init_sha256": sha256_bytes(init_script.encode("utf-8")),
        },
        "descriptors": descriptors,
        "install_target": {
            "wmos_disk_dir": "/disk/linux/",
            "wmos_usb_dir": "/usb/linux/",
            "bundle_image": "dist/wmos-chromium-vm.img",
        },
        "artifacts": artifacts or {},
    }
    canonical = json.dumps(core, sort_keys=True, separators=(",", ":")).encode("utf-8")
    core["manifest_sha256"] = sha256_bytes(canonical)
    return core


def detect_linux_guest_cc(repo_root: Path) -> str | None:
    """Finds an x86_64 Linux C compiler if available on the current host."""
    env_cc = os.environ.get("WMOS_MUSL_GCC")
    if env_cc and Path(env_cc).is_file():
        return env_cc
    bundled = repo_root / "musl-v1" / "out" / "bin" / "musl-gcc"
    if bundled.is_file():
        return str(bundled)
    for cand in ("x86_64-linux-musl-gcc", "musl-gcc", "x86_64-linux-gnu-gcc"):
        found = shutil.which(cand)
        if found:
            return found
    if platform.system().lower() == "linux":
        for cand in ("gcc", "cc"):
            found = shutil.which(cand)
            if found:
                return found
    return None


def try_compile_guest_daemon(repo_root: Path, out_elf: Path) -> tuple[bool, str]:
    """Compiles `tools/wmos_chrome_microvm_guest.c` when a Linux x86_64 toolchain is available."""
    guest_src = repo_root / "tools" / "wmos_chrome_microvm_guest.c"
    if not guest_src.is_file():
        return False, f"guest source missing: {guest_src}"
    cc = detect_linux_guest_cc(repo_root)
    if not cc:
        return False, "no x86_64-linux C cross-compiler on host (staged source + /init wrapper)"
    out_elf.parent.mkdir(parents=True, exist_ok=True)
    flags = [
        cc,
        "-std=c99",
        "-O2",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-march=x86-64",
        "-mtune=generic",
        "-static",
        "-no-pie",
        str(guest_src),
        "-o",
        str(out_elf),
    ]
    proc = subprocess.run(flags, capture_output=True, text=True, check=False)
    if proc.returncode == 0 and out_elf.is_file():
        return True, f"compiled static ELF via {cc}"
    flags_dyn = [f for f in flags if f not in ("-static", "-no-pie")]
    proc2 = subprocess.run(flags_dyn, capture_output=True, text=True, check=False)
    if proc2.returncode == 0 and out_elf.is_file():
        return True, f"compiled dynamic ELF via {cc}"
    return False, f"compiler {cc} failed: {(proc.stderr or proc2.stderr).strip()[:160]}"


def download_or_copy(url: str, local_override: Path | None, dst: Path, allow_network: bool) -> tuple[bool, str]:
    """Stages a file from `local_override` or downloads it from `url` when `allow_network` is True."""
    dst.parent.mkdir(parents=True, exist_ok=True)
    if local_override is not None:
        if not local_override.is_file():
            raise FileNotFoundError(f"Local asset not found: {local_override}")
        shutil.copyfile(local_override, dst)
        return True, f"copied local {local_override}"
    if dst.is_file() and dst.stat().st_size > 0:
        return True, f"reused cached {dst}"
    if not allow_network:
        return False, "offline mode (no local override provided)"
    try:
        req = urllib.request.Request(url, headers={"User-Agent": "WMOS-Chromium-VM-Builder/1.0"})
        with urllib.request.urlopen(req, timeout=30) as resp, dst.open("wb") as out:
            shutil.copyfileobj(resp, out)
        return True, f"downloaded {url}"
    except Exception as exc:  # noqa: BLE001
        return False, f"download skipped/failed ({exc})"


def build_tar_rootfs_bundle(
    init_script: str,
    guest_elf: Path | None,
    guest_src: Path | None,
    minirootfs_tar: Path | None,
    vmlinuz_file: Path | None,
    initramfs_bytes: bytes,
) -> bytes:
    """Packs a deterministic `.tar.gz` partition payload containing rootfs metadata, `/init`, and assets."""
    raw_tar = io.BytesIO()
    with tarfile.open(fileobj=raw_tar, mode="w") as tf:

        def add_bytes(arcname: str, payload: bytes, mode: int = 0o644) -> None:
            info = tarfile.TarInfo(name=arcname)
            info.size = len(payload)
            info.mode = mode
            info.mtime = 0
            info.uid = 0
            info.gid = 0
            info.uname = "root"
            info.gname = "root"
            tf.addfile(info, io.BytesIO(payload))

        add_bytes("init", init_script.encode("utf-8"), mode=0o755)
        add_bytes("sbin/wmos-chrome-init", init_script.encode("utf-8"), mode=0o755)
        add_bytes(
            "etc/apk/world",
            ("\n".join(ALPINE_PACKAGES) + "\n").encode("utf-8"),
            mode=0o644,
        )
        add_bytes(
            "etc/resolv.conf",
            f"nameserver {NAT_GATEWAY_DNS}\n".encode("utf-8"),
            mode=0o644,
        )
        add_bytes("boot/initramfs.cpio.gz", initramfs_bytes, mode=0o644)
        if vmlinuz_file and vmlinuz_file.is_file():
            add_bytes("boot/vmlinuz", vmlinuz_file.read_bytes(), mode=0o644)
        if minirootfs_tar and minirootfs_tar.is_file():
            add_bytes("boot/alpine-minirootfs.tar.gz", minirootfs_tar.read_bytes(), mode=0o644)
        if guest_elf and guest_elf.is_file():
            add_bytes("usr/bin/wmos-chrome-guest", guest_elf.read_bytes(), mode=0o755)
        if guest_src and guest_src.is_file():
            add_bytes("usr/src/wmos_chrome_microvm_guest.c", guest_src.read_bytes(), mode=0o644)

    gz_buf = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=gz_buf, compresslevel=9, mtime=0) as gz:
        gz.write(raw_tar.getvalue())
    return gz_buf.getvalue()


def run_build(args: argparse.Namespace, repo_root: Path) -> int:
    out_img = Path(args.output).resolve()
    out_dir = out_img.parent
    out_dir.mkdir(parents=True, exist_ok=True)
    cache_dir = out_dir / "cache"
    cache_dir.mkdir(parents=True, exist_ok=True)

    init_script = generate_init_script(
        width=args.width,
        height=args.height,
        fb_gpa=WMFB_GPA_DEFAULT,
        in_gpa=WMIN_GPA_DEFAULT,
    )

    guest_elf_path = cache_dir / "wmos-chrome-guest"
    compiled_ok, compile_note = try_compile_guest_daemon(repo_root, guest_elf_path)

    cpio_entries: list[tuple[str, int, bytes]] = [
        (".", 0o040755, b""),
        ("proc", 0o040755, b""),
        ("sys", 0o040755, b""),
        ("dev", 0o040755, b""),
        ("tmp", 0o040777, b""),
        ("etc", 0o040755, b""),
        ("usr", 0o040755, b""),
        ("usr/bin", 0o040755, b""),
        ("init", 0o100755, init_script.encode("utf-8")),
        ("etc/resolv.conf", 0o100644, f"nameserver {NAT_GATEWAY_DNS}\n".encode("utf-8")),
    ]
    if compiled_ok and guest_elf_path.is_file():
        cpio_entries.append(("usr/bin/wmos-chrome-guest", 0o100755, guest_elf_path.read_bytes()))

    initramfs_bytes = pack_cpio_newc_gz(cpio_entries)
    initramfs_out = out_dir / "initramfs.cpio.gz"
    initramfs_out.write_bytes(initramfs_bytes)

    plan_manifest = build_manifest(
        width=args.width,
        height=args.height,
        ram_mib=args.ram_mib,
        alpine_mirror=args.alpine_mirror,
        alpine_branch=args.alpine_branch,
        alpine_version=args.alpine_version,
    )

    vmlinuz_cache = cache_dir / "vmlinuz-virt"
    minirootfs_cache = cache_dir / f"alpine-minirootfs-{args.alpine_version}-{ALPINE_ARCH}.tar.gz"

    local_kernel = Path(args.local_kernel).resolve() if args.local_kernel else None
    local_rootfs = Path(args.local_minirootfs).resolve() if args.local_minirootfs else None

    got_kernel, kernel_note = download_or_copy(
        plan_manifest["alpine"]["vmlinuz_url"],
        local_kernel,
        vmlinuz_cache,
        allow_network=not args.offline,
    )
    got_rootfs, rootfs_note = download_or_copy(
        plan_manifest["alpine"]["minirootfs_url"],
        local_rootfs,
        minirootfs_cache,
        allow_network=not args.offline,
    )

    if got_kernel:
        shutil.copyfile(vmlinuz_cache, out_dir / "vmlinuz")

    guest_src = repo_root / "tools" / "wmos_chrome_microvm_guest.c"
    bundle_payload = build_tar_rootfs_bundle(
        init_script=init_script,
        guest_elf=guest_elf_path if compiled_ok else None,
        guest_src=guest_src if guest_src.is_file() else None,
        minirootfs_tar=minirootfs_cache if got_rootfs else None,
        vmlinuz_file=vmlinuz_cache if got_kernel else None,
        initramfs_bytes=initramfs_bytes,
    )

    pre_desc = json.dumps(plan_manifest["descriptors"], sort_keys=True, separators=(",", ":")).encode("utf-8")
    img_info = format_vm_disk_image(
        out_img=out_img,
        partition_payload=bundle_payload,
        descriptor_json=pre_desc,
        min_mib=args.disk_mib,
    )

    artifacts = {
        "vm_image": img_info,
        "initramfs": {
            "path": str(initramfs_out),
            "bytes": len(initramfs_bytes),
            "sha256": sha256_bytes(initramfs_bytes),
        },
        "guest_daemon": {
            "compiled": compiled_ok,
            "note": compile_note,
        },
        "kernel_staged": {
            "present": got_kernel,
            "note": kernel_note,
        },
        "minirootfs_staged": {
            "present": got_rootfs,
            "note": rootfs_note,
        },
    }

    final_manifest = build_manifest(
        width=args.width,
        height=args.height,
        ram_mib=args.ram_mib,
        alpine_mirror=args.alpine_mirror,
        alpine_branch=args.alpine_branch,
        alpine_version=args.alpine_version,
        artifacts=artifacts,
    )
    manifest_path = (
        Path(args.manifest_out).resolve()
        if args.manifest_out
        else out_img.with_suffix(".manifest.json")
    )
    manifest_path.write_text(
        json.dumps(final_manifest, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
        newline="\n",
    )

    print(f"[wmos-chromium-vm] Built image:    {out_img} ({img_info['total_bytes']} bytes)")
    print(f"[wmos-chromium-vm] Built manifest: {manifest_path} ({MANIFEST_SCHEMA})")
    print(f"[wmos-chromium-vm] Manifest SHA256: {final_manifest['manifest_sha256']}")
    return 0


def run_plan(args: argparse.Namespace) -> int:
    manifest = build_manifest(
        width=args.width,
        height=args.height,
        ram_mib=args.ram_mib,
        alpine_mirror=args.alpine_mirror,
        alpine_branch=args.alpine_branch,
        alpine_version=args.alpine_version,
    )
    if args.manifest_out:
        out_p = Path(args.manifest_out).resolve()
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(
            json.dumps(manifest, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
            newline="\n",
        )
    print(json.dumps(manifest, indent=2, sort_keys=True))
    return 0


def run_selftest() -> int:
    """Offline, rootless, deterministic validation of the entire MicroVM builder pipeline."""
    # 1. Validate /init generator (pure LF, WMFB/WMIN GPAs, NAT IP/DNS, Xvfb, Chromium)
    init_sh = generate_init_script(width=1024, height=768)
    assert "\r" not in init_sh, "/init must use pure LF line endings"
    assert init_sh.startswith("#!/bin/sh\n"), "/init must start with POSIX #!/bin/sh"
    for required_token in (
        "0xe0000000",
        "0xe1000000",
        "10.0.20.2/24",
        "10.0.20.1",
        "Xvfb :99",
        "wmos-chrome-guest",
        "/usr/bin/chromium-browser",
    ):
        assert required_token in init_sh, f"Missing token {required_token!r} in /init"

    # 2. Validate WMFB & WMIN physical address descriptors and C99/Rust binary wire layout
    desc = build_wmfb_wmin_descriptors(width=1024, height=768)
    assert desc["wmfb"]["gpa"] == "0xE0000000"
    assert desc["wmfb"]["magic_u32"] == "0x574D4642"
    assert desc["wmfb"]["header_bytes"] == 64
    assert desc["wmfb"]["mapped_bytes"] == align_up(64 + 1024 * 768 * 4, 4096)

    assert desc["wmin"]["gpa"] == "0xE1000000"
    assert desc["wmin"]["magic_u32"] == "0x574D494E"
    assert desc["wmin"]["version"] == 2
    assert desc["wmin"]["mapped_bytes"] == 4096
    offsets = desc["wmin"]["offsets"]
    assert offsets["events"] == 64
    assert offsets["url_mailbox"] == 1088
    assert offsets["clipboard_host"] == 2112
    assert offsets["clipboard_guest"] == 2368
    assert offsets["ime_mailbox"] == 2624
    assert offsets["pad"] + offsets["pad_bytes"] == 4096

    fb_hdr = pack_wmfb_header(1024, 768)
    assert len(fb_hdr) == 64
    assert fb_hdr[:4] == struct.pack("<I", WMFB_MAGIC)
    in_ring = pack_wmin_ring_empty()
    assert len(in_ring) == 4096
    assert in_ring[:4] == struct.pack("<I", WMIN_MAGIC)

    # Overlap detection must reject colliding GPAs
    overlap_caught = False
    try:
        build_wmfb_wmin_descriptors(width=1024, height=768, fb_gpa=0xE0000000, in_gpa=0xE0100000)
    except ValueError:
        overlap_caught = True
    assert overlap_caught, "Overlapping WMFB/WMIN range must raise ValueError"

    # 3. Validate Linux MicroVM kernel cmdline builder
    cmdline = build_kernel_cmdline(ram_mib=512)
    for token in (
        "console=ttyS0,115200n8",
        "mem=512M",
        "rdinit=/init",
        "virtio_mmio.device=4K@0xd0000000:5",
        "virtio_mmio.device=4K@0xd0001000:6",
        "wmos_fb=0xe0000000",
        "wmos_in=0xe1000000",
        "wmos_root=/dev/vda",
    ):
        assert token in cmdline, f"Missing cmdline token {token!r}"

    # 4. Validate deterministic manifest checksum & CPIO/MBR formatting without root or internet
    m1 = build_manifest(width=1024, height=768, ram_mib=512)
    m2 = build_manifest(width=1024, height=768, ram_mib=512)
    assert m1["schema"] == MANIFEST_SCHEMA
    assert m1["manifest_sha256"] == m2["manifest_sha256"]
    assert len(m1["manifest_sha256"]) == 64
    for pkg in ("chromium", "xvfb", "font-noto-cjk"):
        assert pkg in m1["alpine"]["packages"]

    cpio_gz_1 = pack_cpio_newc_gz([("init", 0o100755, init_sh.encode("utf-8"))])
    cpio_gz_2 = pack_cpio_newc_gz([("init", 0o100755, init_sh.encode("utf-8"))])
    assert cpio_gz_1 == cpio_gz_2, "CPIO.gz packer must be byte-for-byte deterministic"
    raw_cpio = gzip.decompress(cpio_gz_1)
    assert raw_cpio.startswith(b"070701"), "Uncompressed CPIO must use SVR4 newc 070701 magic"
    assert b"TRAILER!!!" in raw_cpio

    with tempfile.TemporaryDirectory(prefix="wmos_chromium_vm_test_") as tmp:
        tmp_img = Path(tmp) / "wmos-chromium-vm.img"
        desc_bytes = json.dumps(desc, sort_keys=True, separators=(",", ":")).encode("utf-8")
        info = format_vm_disk_image(tmp_img, cpio_gz_1, desc_bytes, min_mib=2)
        assert tmp_img.is_file()
        data = tmp_img.read_bytes()
        assert data[510:512] == b"\x55\xaa", "MBR boot signature 0x55AA missing"
        assert data[512 : 512 + len(MANIFEST_SCHEMA)] == MANIFEST_SCHEMA.encode("ascii")
        part_off = MBR_PART1_START_LBA * SECTOR_BYTES
        assert data[part_off : part_off + len(cpio_gz_1)] == cpio_gz_1
        assert info["image_sha256"] == sha256_bytes(data)

    print("WMOS_CHROMIUM_VM_BUILDER_SELFTEST_PASS")
    return 0


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Build or inspect an offline-bootable WMOS Hardware VT-x/AMD-V Chromium MicroVM image."
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--plan", action="store_true", help="Print WMOS-CHROMIUM-VM-V1 build plan & manifest JSON")
    mode.add_argument("--build", action="store_true", help="Stage assets and build dist/wmos-chromium-vm.img")
    mode.add_argument(
        "--self-test",
        action="store_true",
        help="Run deterministic offline self-tests without root or internet",
    )

    parser.add_argument(
        "--output",
        default="dist/wmos-chromium-vm.img",
        help="Output MicroVM disk image path (default: dist/wmos-chromium-vm.img)",
    )
    parser.add_argument(
        "--manifest-out",
        default="",
        help="Optional explicit output path for WMOS-CHROMIUM-VM-V1 manifest JSON",
    )
    parser.add_argument("--width", type=int, default=1024, help="WMFB display width (default: 1024)")
    parser.add_argument("--height", type=int, default=768, help="WMFB display height (default: 768)")
    parser.add_argument("--ram-mib", type=int, default=512, help="MicroVM RAM in MiB (default: 512)")
    parser.add_argument("--disk-mib", type=int, default=16, help="Minimum MBR image size in MiB (default: 16)")
    parser.add_argument("--offline", action="store_true", help="Do not attempt network downloads during --build")
    parser.add_argument("--local-kernel", default="", help="Path to local x86_64 vmlinuz-virt bzImage")
    parser.add_argument("--local-minirootfs", default="", help="Path to local Alpine x86_64 minirootfs.tar.gz")
    parser.add_argument("--alpine-mirror", default=ALPINE_MIRROR_DEFAULT, help="Alpine Linux mirror base URL")
    parser.add_argument("--alpine-branch", default=ALPINE_BRANCH_DEFAULT, help="Alpine Linux branch (default: v3.21)")
    parser.add_argument(
        "--alpine-version",
        default=ALPINE_VERSION_DEFAULT,
        help="Alpine minirootfs version (default: 3.21.3)",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    repo_root = Path(__file__).resolve().parent.parent

    if args.self_test:
        return run_selftest()
    if args.build:
        return run_build(args, repo_root)
    return run_plan(args)


if __name__ == "__main__":
    sys.exit(main())
