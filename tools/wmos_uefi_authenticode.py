#!/usr/bin/env python3
"""
WMOS v84.0.0 Pure-Python PE32+ UEFI Secure Boot Authenticode WIN_CERTIFICATE (PKCS#7)
Signer, Verifier & UEFI PK/KEK/db/MOK Enrollment Kit Generator.

Zero external pip dependencies (Python 3 stdlib only):
  - Deterministic pure-Python RSA-2048 key generation (Miller-Rabin probable primes),
    PKCS#1 v1.5 SHA-256 signing (CRT-accelerated with fault check) and constant-time verification.
  - Pure-Python strict definite-length ITU-T X.690 ASN.1 DER encoder & decoder.
  - Exact Microsoft PE/COFF Authenticode SHA-256 image digest calculation (skipping
    OptionalHeader.CheckSum and DataDirectory[4] Certificate Table, section sorting by
    PointerToRawData, 8-byte alignment aware trailing data) + PE OptionalHeader.CheckSum.
  - ASN.1 DER X.509v3 UEFI Code Signing certificate (CN=WMOS Commercial UEFI Secure Boot Signer,
    EKU=id-kp-codeSigning 1.3.6.1.5.5.7.3.3) and PKCS#7 SignedData (1.2.840.113549.1.7.2)
    wrapping SpcIndirectDataContent (1.3.6.1.4.1.311.2.1.4) in an 8-byte-aligned WIN_CERTIFICATE
    (wRevision=0x0200, wCertificateType=0x0002).
  - Full Authenticode PE/COFF PKCS#7 verifier with optional X.509 DER certificate pinning.
  - UEFI 2.10 Section 32.4.1 binary EFI_SIGNATURE_LIST (PK.esl, KEK.esl, db.esl with
    EFI_CERT_X509_GUID = a5c059a1-94e4-4aa7-87b5-ab155c2bf072) & Shim/MOK enrollment kit.
"""

from __future__ import annotations

import argparse
import array
import base64
from dataclasses import dataclass
import hashlib
import hmac
import json
import math
import os
import pathlib
import struct
import sys
import tempfile
import time
from typing import Any, Dict, List, Optional, Sequence, Tuple
import uuid


# ---------------------------------------------------------------------------
# Constants, OIDs & UEFI GUIDs
# ---------------------------------------------------------------------------

OID_RSA_ENCRYPTION = "1.2.840.113549.1.1.1"
OID_SHA256_WITH_RSA = "1.2.840.113549.1.1.11"
OID_SHA256 = "2.16.840.1.101.3.4.2.1"

OID_PKCS7_SIGNED_DATA = "1.2.840.113549.1.7.2"
OID_PKCS9_CONTENT_TYPE = "1.2.840.113549.1.9.3"
OID_PKCS9_MESSAGE_DIGEST = "1.2.840.113549.1.9.4"

OID_SPC_INDIRECT_DATA = "1.3.6.1.4.1.311.2.1.4"
OID_SPC_PE_IMAGE_DATA = "1.3.6.1.4.1.311.2.1.15"

OID_X509_COMMON_NAME = "2.5.4.3"
OID_X509_ORG_NAME = "2.5.4.10"

OID_EXT_SUBJECT_KEY_ID = "2.5.29.14"
OID_EXT_KEY_USAGE = "2.5.29.15"
OID_EXT_BASIC_CONSTRAINTS = "2.5.29.19"
OID_EXT_AUTHORITY_KEY_ID = "2.5.29.35"
OID_EXT_EXTENDED_KEY_USAGE = "2.5.29.37"
OID_KP_CODE_SIGNING = "1.3.6.1.5.5.7.3.3"

EFI_CERT_X509_GUID_STR = "a5c059a1-94e4-4aa7-87b5-ab155c2bf072"
EFI_CERT_X509_GUID_LE = uuid.UUID(EFI_CERT_X509_GUID_STR).bytes_le

WMOS_SIGNATURE_OWNER_GUID = uuid.uuid5(uuid.NAMESPACE_DNS, "uefi.wmos.org")
WMOS_SIGNATURE_OWNER_GUID_STR = str(WMOS_SIGNATURE_OWNER_GUID)
WMOS_SIGNATURE_OWNER_GUID_LE = WMOS_SIGNATURE_OWNER_GUID.bytes_le

WIN_CERT_REVISION_2_0 = 0x0200
WIN_CERT_TYPE_PKCS_SIGNED_DATA = 0x0002

PE_MAGIC_PE32 = 0x010B
PE_MAGIC_PE32_PLUS = 0x020B
IMAGE_FILE_MACHINE_AMD64 = 0x8664
IMAGE_SUBSYSTEM_EFI_APPLICATION = 10
IMAGE_DLLCHARACTERISTICS_NX_COMPAT = 0x0100

DEFAULT_SIGNER_CN = "WMOS Commercial UEFI Secure Boot Signer"
DEFAULT_SIGNER_ORG = "WMOS Project"
DEFAULT_KEY_SEED = "WMOS-UEFI-SECUREBOOT-SIGNER-V80-RSA2048"

# RFC 8017 Section 9.2 EMSA-PKCS1-v1_5 DER DigestInfo prefix for SHA-256 (19 bytes)
_SHA256_DIGESTINFO_PREFIX = bytes.fromhex("3031300d060960864801650304020105000420")

# Deterministic Miller-Rabin witness bases
_MR_WITNESSES: Tuple[int, ...] = (
    2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53
)


class AuthenticodeError(ValueError):
    """Raised when PE/COFF parsing, ASN.1 DER decoding, or Authenticode verification fails."""


def _build_small_odd_primes_product(limit: int = 10000) -> int:
    sieve = bytearray(b"\x01") * (limit + 1)
    sieve[0] = 0
    sieve[1] = 0
    for i in range(2, int(limit**0.5) + 1):
        if sieve[i]:
            sieve[i * i : limit + 1 : i] = b"\x00" * (((limit - i * i) // i) + 1)
    prod = 1
    for p in range(3, limit + 1, 2):
        if sieve[p]:
            prod *= p
    return prod


_SMALL_PRIMES_PROD = _build_small_odd_primes_product(10000)


# ---------------------------------------------------------------------------
# Pure-Python Deterministic RSA-2048 Keygen, PKCS#1 v1.5 SHA-256 Sign & Verify
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class RsaKeyPair:
    n: int
    e: int
    d: int
    p: int
    q: int
    dp: int
    dq: int
    qinv: int

    @property
    def modulus_bytes(self) -> int:
        return (self.n.bit_length() + 7) // 8


_KEY_CACHE: Dict[bytes, RsaKeyPair] = {}


def is_probable_prime(n: int) -> bool:
    """Miller-Rabin probable primality test with small-prime GCD prefilter."""
    if n < 2:
        return False
    if n in _MR_WITNESSES:
        return True
    if (n & 1) == 0:
        return False
    if math.gcd(n, _SMALL_PRIMES_PROD) != 1:
        return False

    # Fast base-2 screen in C-accelerated modular exponentiation
    d_odd = n - 1
    r = (d_odd & -d_odd).bit_length() - 1
    d_odd >>= r

    for a in _MR_WITNESSES:
        if a >= n:
            continue
        x = pow(a, d_odd, n)
        if x == 1 or x == n - 1:
            continue
        for _ in range(r - 1):
            x = (x * x) % n
            if x == n - 1:
                break
        else:
            return False
    return True


def _derive_1024bit_prime(seed: bytes, label: bytes, e: int = 65537) -> int:
    blk0 = hashlib.sha512(seed + b"|prime|" + label + b"|\x00").digest()
    blk1 = hashlib.sha512(seed + b"|prime|" + label + b"|\x01").digest()
    raw = int.from_bytes(blk0 + blk1, "big")
    # Set top two bits (0b11 << 1022) so p * q is guaranteed to be exactly 2048 bits, and force odd.
    cand = (raw | (0b11 << 1022) | 1) & ((1 << 1024) - 1)
    upper = 1 << 1024
    while True:
        if cand >= upper:
            cand = (0b11 << 1022) | 1
        if is_probable_prime(cand) and math.gcd(cand - 1, e) == 1:
            return cand
        cand += 2


def generate_rsa2048_keypair(seed: bytes | str = DEFAULT_KEY_SEED) -> RsaKeyPair:
    """Deterministically derives a 2048-bit RSA keypair from a domain-separated seed."""
    seed_bytes = seed.encode("utf-8") if isinstance(seed, str) else bytes(seed)
    cached = _KEY_CACHE.get(seed_bytes)
    if cached is not None:
        return cached

    e = 65537
    p = _derive_1024bit_prime(seed_bytes, b"P", e=e)
    attempt = 0
    while True:
        q_label = b"Q" if attempt == 0 else f"Q#{attempt}".encode("ascii")
        q = _derive_1024bit_prime(seed_bytes, q_label, e=e)
        if q != p and abs(p - q) > (1 << 900):
            break
        attempt += 1

    if p < q:
        p, q = q, p

    n = p * q
    if n.bit_length() != 2048:
        raise AuthenticodeError(f"Expected 2048-bit RSA modulus, got {n.bit_length()} bits")

    phi = (p - 1) * (q - 1)
    d = pow(e, -1, phi)
    dp = d % (p - 1)
    dq = d % (q - 1)
    qinv = pow(q, -1, p)

    key = RsaKeyPair(n=n, e=e, d=d, p=p, q=q, dp=dp, dq=dq, qinv=qinv)
    _KEY_CACHE[seed_bytes] = key
    return key


def rsa_pkcs1_v15_sha256_sign(key: RsaKeyPair, message: bytes) -> bytes:
    """Signs `message` with RSA PKCS#1 v1.5 SHA-256 (RFC 8017 Section 8.2.1 / 9.2)."""
    k = key.modulus_bytes
    digest = hashlib.sha256(message).digest()
    t = _SHA256_DIGESTINFO_PREFIX + digest
    if k < len(t) + 11:
        raise AuthenticodeError("RSA modulus too short for PKCS#1 v1.5 SHA-256 encoding")
    ps = b"\xff" * (k - len(t) - 3)
    em = b"\x00\x01" + ps + b"\x00" + t
    m = int.from_bytes(em, "big")

    # CRT-accelerated exponentiation + public verification fault guard
    m1 = pow(m % key.p, key.dp, key.p)
    m2 = pow(m % key.q, key.dq, key.q)
    h = (key.qinv * (m1 - m2)) % key.p
    s = m2 + h * key.q
    if pow(s, key.e, key.n) != m:
        s = pow(m, key.d, key.n)
        if pow(s, key.e, key.n) != m:
            raise AuthenticodeError("RSA signature self-consistency fault check failed")
    return s.to_bytes(k, "big")


def rsa_pkcs1_v15_sha256_verify(n: int, e: int, message: bytes, signature: bytes) -> bool:
    """Strictly verifies an RSA PKCS#1 v1.5 SHA-256 signature in constant time."""
    if n <= 0 or e < 3 or (e & 1) == 0:
        return False
    k = (n.bit_length() + 7) // 8
    if k < 128 or len(signature) != k:
        return False
    s = int.from_bytes(signature, "big")
    if s <= 0 or s >= n:
        return False
    m = pow(s, e, n)
    em = m.to_bytes(k, "big")

    digest = hashlib.sha256(message).digest()
    t = _SHA256_DIGESTINFO_PREFIX + digest
    if k < len(t) + 11:
        return False
    expected_em = b"\x00\x01" + (b"\xff" * (k - len(t) - 3)) + b"\x00" + t
    return hmac.compare_digest(em, expected_em)


# ---------------------------------------------------------------------------
# Pure-Python ITU-T X.690 ASN.1 DER Encoder & Definite-Length Decoder
# ---------------------------------------------------------------------------


def der_encode_length(length: int) -> bytes:
    if length < 0:
        raise AuthenticodeError("Negative ASN.1 DER length")
    if length < 0x80:
        return bytes([length])
    len_bytes = length.to_bytes((length.bit_length() + 7) // 8, "big")
    return bytes([0x80 | len(len_bytes)]) + len_bytes


def der_tlv(tag: int, value: bytes) -> bytes:
    return bytes([tag]) + der_encode_length(len(value)) + value


def der_null() -> bytes:
    return b"\x05\x00"


def der_bool(val: bool) -> bytes:
    return b"\x01\x01" + (b"\xff" if val else b"\x00")


def der_int(val: int) -> bytes:
    if val < 0:
        raise AuthenticodeError("Negative ASN.1 DER INTEGER not supported")
    if val == 0:
        return der_tlv(0x02, b"\x00")
    raw = val.to_bytes((val.bit_length() + 7) // 8, "big")
    if raw[0] & 0x80:
        raw = b"\x00" + raw
    return der_tlv(0x02, raw)


def _encode_base128_vlq(val: int) -> bytes:
    if val < 0:
        raise AuthenticodeError("Negative OID arc")
    if val == 0:
        return b"\x00"
    chunks: List[int] = []
    while val > 0:
        chunks.append(val & 0x7F)
        val >>= 7
    chunks.reverse()
    out = bytearray()
    for idx, c in enumerate(chunks):
        if idx < len(chunks) - 1:
            out.append(c | 0x80)
        else:
            out.append(c)
    return bytes(out)


def der_oid(oid_str: str) -> bytes:
    parts = [int(p) for p in oid_str.split(".")]
    if len(parts) < 2:
        raise AuthenticodeError(f"Invalid OID: {oid_str}")
    if parts[0] not in (0, 1, 2) or (parts[0] < 2 and parts[1] >= 40):
        raise AuthenticodeError(f"Invalid top-level OID arcs: {oid_str}")
    body = bytearray(_encode_base128_vlq(40 * parts[0] + parts[1]))
    for arc in parts[2:]:
        body.extend(_encode_base128_vlq(arc))
    return der_tlv(0x06, bytes(body))


def der_octet_string(data: bytes) -> bytes:
    return der_tlv(0x04, data)


def der_bit_string(data: bytes, unused_bits: int = 0) -> bytes:
    if not (0 <= unused_bits <= 7):
        raise AuthenticodeError("Invalid BIT STRING unused_bits")
    return der_tlv(0x03, bytes([unused_bits]) + data)


def der_utf8_string(text: str) -> bytes:
    return der_tlv(0x0C, text.encode("utf-8"))


def der_utctime(text: str) -> bytes:
    return der_tlv(0x17, text.encode("ascii"))


def der_seq(*items: bytes) -> bytes:
    return der_tlv(0x30, b"".join(items))


def der_set(*items: bytes) -> bytes:
    # ITU-T X.690 Section 11.6: SET OF elements in canonical DER are sorted by encoded bytes.
    return der_tlv(0x31, b"".join(sorted(items)))


def der_ctx_explicit(tag_num: int, inner: bytes) -> bytes:
    if not (0 <= tag_num <= 30):
        raise AuthenticodeError(f"Unsupported context tag number: {tag_num}")
    return der_tlv(0xA0 | tag_num, inner)


def der_ctx_implicit_constructed(tag_num: int, *items: bytes, sort_items: bool = False) -> bytes:
    if not (0 <= tag_num <= 30):
        raise AuthenticodeError(f"Unsupported context tag number: {tag_num}")
    ordered = sorted(items) if sort_items else items
    return der_tlv(0xA0 | tag_num, b"".join(ordered))


def der_ctx_implicit_primitive(tag_num: int, body: bytes) -> bytes:
    if not (0 <= tag_num <= 30):
        raise AuthenticodeError(f"Unsupported context tag number: {tag_num}")
    return der_tlv(0x80 | tag_num, body)


@dataclass(frozen=True)
class Asn1Node:
    tag: int
    value_bytes: bytes
    raw_bytes: bytes
    offset: int


def der_read_one(buf: bytes, offset: int = 0) -> Tuple[Asn1Node, int]:
    """Reads one definite-length DER TLV node starting at `offset`."""
    total = len(buf)
    if offset >= total:
        raise AuthenticodeError("Unexpected EOF reading ASN.1 tag")
    start = offset
    tag = buf[offset]
    if (tag & 0x1F) == 0x1F:
        raise AuthenticodeError("High-tag-number ASN.1 form not supported in strict DER profile")
    offset += 1
    if offset >= total:
        raise AuthenticodeError("Unexpected EOF reading ASN.1 length")

    first_len = buf[offset]
    offset += 1
    if first_len < 0x80:
        length = first_len
    elif first_len == 0x80:
        raise AuthenticodeError("Indefinite-length BER encoding rejected (DER required)")
    else:
        num_octets = first_len & 0x7F
        if num_octets > 4 or offset + num_octets > total:
            raise AuthenticodeError("Invalid or truncated multi-byte ASN.1 DER length")
        if buf[offset] == 0:
            raise AuthenticodeError("Non-minimal leading zero in ASN.1 DER length")
        length = int.from_bytes(buf[offset : offset + num_octets], "big")
        if length < 0x80:
            raise AuthenticodeError("Non-minimal multi-byte ASN.1 DER length (< 128)")
        offset += num_octets

    end = offset + length
    if end > total:
        raise AuthenticodeError("ASN.1 DER value extends past buffer end")
    node = Asn1Node(
        tag=tag,
        value_bytes=buf[offset:end],
        raw_bytes=buf[start:end],
        offset=start,
    )
    return node, end


def der_read_exact(buf: bytes, expected_tag: Optional[int] = None) -> Asn1Node:
    node, next_off = der_read_one(buf, 0)
    if next_off != len(buf):
        raise AuthenticodeError(
            f"Trailing {len(buf) - next_off} unexpected bytes after ASN.1 DER element"
        )
    if expected_tag is not None and node.tag != expected_tag:
        raise AuthenticodeError(f"Expected ASN.1 tag 0x{expected_tag:02x}, got 0x{node.tag:02x}")
    return node


def der_read_children(node: Asn1Node) -> List[Asn1Node]:
    children: List[Asn1Node] = []
    pos = 0
    val = node.value_bytes
    while pos < len(val):
        child, pos = der_read_one(val, pos)
        children.append(child)
    return children


def der_decode_oid(node: Asn1Node) -> str:
    if node.tag != 0x06 or len(node.value_bytes) == 0:
        raise AuthenticodeError("Invalid ASN.1 OBJECT IDENTIFIER")
    arcs: List[int] = []
    acc = 0
    in_arc = False
    for b in node.value_bytes:
        if not in_arc and b == 0x80:
            raise AuthenticodeError("Non-minimal leading 0x80 in OID subidentifier")
        in_arc = True
        acc = (acc << 7) | (b & 0x7F)
        if (b & 0x80) == 0:
            arcs.append(acc)
            acc = 0
            in_arc = False
    if in_arc or not arcs:
        raise AuthenticodeError("Truncated OID subidentifier")
    first = arcs[0]
    if first < 40:
        head = [0, first]
    elif first < 80:
        head = [1, first - 40]
    else:
        head = [2, first - 80]
    return ".".join(str(x) for x in (head + arcs[1:]))


def der_decode_nonneg_int(node: Asn1Node) -> int:
    if node.tag != 0x02 or len(node.value_bytes) == 0:
        raise AuthenticodeError("Invalid ASN.1 INTEGER")
    vb = node.value_bytes
    if len(vb) > 1 and vb[0] == 0x00 and (vb[1] & 0x80) == 0:
        raise AuthenticodeError("Non-minimal leading zero in ASN.1 DER INTEGER")
    if vb[0] & 0x80:
        raise AuthenticodeError("Negative ASN.1 INTEGER not allowed in positive field")
    return int.from_bytes(vb, "big")


def der_decode_bit_string(node: Asn1Node) -> bytes:
    if node.tag != 0x03 or len(node.value_bytes) < 1:
        raise AuthenticodeError("Invalid ASN.1 BIT STRING")
    unused = node.value_bytes[0]
    if unused != 0:
        raise AuthenticodeError(f"Expected 0 unused bits in byte-aligned BIT STRING, got {unused}")
    return node.value_bytes[1:]


# ---------------------------------------------------------------------------
# X.509v3 UEFI Code Signing Certificate Builder & Parser
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class X509CertInfo:
    der_bytes: bytes
    tbs_raw: bytes
    serial_number: int
    issuer_raw: bytes
    subject_raw: bytes
    subject_cn: str
    rsa_n: int
    rsa_e: int
    eku_oids: Tuple[str, ...]
    fingerprint_sha256: str


def _encode_x509_name(org: str, cn: str) -> bytes:
    rdn_org = der_set(der_seq(der_oid(OID_X509_ORG_NAME), der_utf8_string(org)))
    rdn_cn = der_set(der_seq(der_oid(OID_X509_COMMON_NAME), der_utf8_string(cn)))
    return der_seq(rdn_org, rdn_cn)


def build_uefi_x509_cert_der(
    key: RsaKeyPair,
    common_name: str = DEFAULT_SIGNER_CN,
    organization: str = DEFAULT_SIGNER_ORG,
) -> bytes:
    """Builds a self-signed DER X.509v3 UEFI Secure Boot Code Signing certificate."""
    rsa_pub_der = der_seq(der_int(key.n), der_int(key.e))
    spki = der_seq(
        der_seq(der_oid(OID_RSA_ENCRYPTION), der_null()),
        der_bit_string(rsa_pub_der, unused_bits=0),
    )

    # Deterministic positive 128-bit serial number & RFC 5280 160-bit SKI
    pub_sha256 = hashlib.sha256(rsa_pub_der).digest()
    serial_bytes = bytearray(pub_sha256[:16])
    serial_bytes[0] = (serial_bytes[0] & 0x7F) | 0x40
    serial_int = int.from_bytes(serial_bytes, "big")
    ski_20 = hashlib.sha1(rsa_pub_der).digest()

    alg_sha256_rsa = der_seq(der_oid(OID_SHA256_WITH_RSA), der_null())
    name_der = _encode_x509_name(organization, common_name)
    validity_der = der_seq(
        der_utctime("250101000000Z"),
        der_utctime("491231235959Z"),
    )

    # X.509v3 Extensions:
    # 1. basicConstraints (critical, CA:FALSE -> empty SEQUENCE per DER DEFAULT FALSE)
    ext_bc = der_seq(
        der_oid(OID_EXT_BASIC_CONSTRAINTS),
        der_bool(True),
        der_octet_string(der_seq()),
    )
    # 2. keyUsage (critical, digitalSignature bit 0 -> 0x80 with 7 unused trailing bits)
    ext_ku = der_seq(
        der_oid(OID_EXT_KEY_USAGE),
        der_bool(True),
        der_octet_string(der_bit_string(b"\x80", unused_bits=7)),
    )
    # 3. extKeyUsage (id-kp-codeSigning 1.3.6.1.5.5.7.3.3)
    ext_eku = der_seq(
        der_oid(OID_EXT_EXTENDED_KEY_USAGE),
        der_octet_string(der_seq(der_oid(OID_KP_CODE_SIGNING))),
    )
    # 4. subjectKeyIdentifier & authorityKeyIdentifier
    ext_ski = der_seq(
        der_oid(OID_EXT_SUBJECT_KEY_ID),
        der_octet_string(der_octet_string(ski_20)),
    )
    ext_aki = der_seq(
        der_oid(OID_EXT_AUTHORITY_KEY_ID),
        der_octet_string(der_seq(der_ctx_implicit_primitive(0, ski_20))),
    )

    extensions = der_ctx_explicit(3, der_seq(ext_bc, ext_ku, ext_eku, ext_ski, ext_aki))

    tbs_cert = der_seq(
        der_ctx_explicit(0, der_int(2)),  # v3 (integer 2)
        der_int(serial_int),
        alg_sha256_rsa,
        name_der,
        validity_der,
        name_der,
        spki,
        extensions,
    )

    sig = rsa_pkcs1_v15_sha256_sign(key, tbs_cert)
    return der_seq(tbs_cert, alg_sha256_rsa, der_bit_string(sig, unused_bits=0))


def _extract_cn_from_name(name_node: Asn1Node) -> str:
    for rdn in der_read_children(name_node):
        if rdn.tag != 0x31:
            continue
        for atv in der_read_children(rdn):
            if atv.tag != 0x30:
                continue
            fields = der_read_children(atv)
            if len(fields) == 2 and fields[0].tag == 0x06:
                if der_decode_oid(fields[0]) == OID_X509_COMMON_NAME:
                    return fields[1].value_bytes.decode("utf-8", errors="replace")
    return ""


def parse_x509_der(cert_der: bytes, verify_self_sig: bool = True) -> X509CertInfo:
    """Parses a DER X.509 certificate, extracting RSA public key, DN, serial, and EKU OIDs."""
    root = der_read_exact(cert_der, expected_tag=0x30)
    top = der_read_children(root)
    if len(top) != 3:
        raise AuthenticodeError("Invalid X.509 Certificate outer SEQUENCE field count")
    tbs_node, sig_alg_node, sig_val_node = top
    if tbs_node.tag != 0x30 or sig_alg_node.tag != 0x30:
        raise AuthenticodeError("Malformed X.509 TBSCertificate or signatureAlgorithm")

    tbs_fields = der_read_children(tbs_node)
    idx = 0
    if idx < len(tbs_fields) and tbs_fields[idx].tag == 0xA0:
        idx += 1
    if len(tbs_fields) < idx + 6:
        raise AuthenticodeError("Truncated X.509 TBSCertificate fields")

    serial_number = der_decode_nonneg_int(tbs_fields[idx])
    _tbs_sig_alg = tbs_fields[idx + 1]
    issuer_node = tbs_fields[idx + 2]
    _validity_node = tbs_fields[idx + 3]
    subject_node = tbs_fields[idx + 4]
    spki_node = tbs_fields[idx + 5]

    spki_children = der_read_children(spki_node)
    if len(spki_children) != 2 or spki_children[0].tag != 0x30:
        raise AuthenticodeError("Invalid X.509 SubjectPublicKeyInfo")
    alg_children = der_read_children(spki_children[0])
    if not alg_children or der_decode_oid(alg_children[0]) != OID_RSA_ENCRYPTION:
        raise AuthenticodeError("X.509 SubjectPublicKeyInfo algorithm is not rsaEncryption")

    rsa_pub_raw = der_decode_bit_string(spki_children[1])
    rsa_seq = der_read_exact(rsa_pub_raw, expected_tag=0x30)
    rsa_parts = der_read_children(rsa_seq)
    if len(rsa_parts) != 2:
        raise AuthenticodeError("Invalid RSAPublicKey SEQUENCE")
    rsa_n = der_decode_nonneg_int(rsa_parts[0])
    rsa_e = der_decode_nonneg_int(rsa_parts[1])

    eku_oids: List[str] = []
    for extra in tbs_fields[idx + 6 :]:
        if extra.tag == 0xA3:
            ext_seq_nodes = der_read_children(extra)
            if len(ext_seq_nodes) == 1 and ext_seq_nodes[0].tag == 0x30:
                for ext_node in der_read_children(ext_seq_nodes[0]):
                    ext_parts = der_read_children(ext_node)
                    if len(ext_parts) >= 2 and ext_parts[0].tag == 0x06:
                        oid = der_decode_oid(ext_parts[0])
                        val_node = ext_parts[-1]
                        if oid == OID_EXT_EXTENDED_KEY_USAGE and val_node.tag == 0x04:
                            eku_seq = der_read_exact(val_node.value_bytes, expected_tag=0x30)
                            for oid_node in der_read_children(eku_seq):
                                eku_oids.append(der_decode_oid(oid_node))

    if verify_self_sig and issuer_node.raw_bytes == subject_node.raw_bytes:
        sig_alg_parts = der_read_children(sig_alg_node)
        if not sig_alg_parts or der_decode_oid(sig_alg_parts[0]) != OID_SHA256_WITH_RSA:
            raise AuthenticodeError("Unsupported self-signed X.509 signature algorithm")
        sig_bytes = der_decode_bit_string(sig_val_node)
        if not rsa_pkcs1_v15_sha256_verify(rsa_n, rsa_e, tbs_node.raw_bytes, sig_bytes):
            raise AuthenticodeError("Self-signed X.509 certificate RSA-SHA256 signature invalid")

    return X509CertInfo(
        der_bytes=cert_der,
        tbs_raw=tbs_node.raw_bytes,
        serial_number=serial_number,
        issuer_raw=issuer_node.raw_bytes,
        subject_raw=subject_node.raw_bytes,
        subject_cn=_extract_cn_from_name(subject_node),
        rsa_n=rsa_n,
        rsa_e=rsa_e,
        eku_oids=tuple(eku_oids),
        fingerprint_sha256=hashlib.sha256(cert_der).hexdigest(),
    )


def cert_der_to_pem(cert_der: bytes) -> str:
    b64 = base64.b64encode(cert_der).decode("ascii")
    lines = [b64[i : i + 64] for i in range(0, len(b64), 64)]
    bar = "-" * 5
    return f"{bar}BEGIN CERTIFICATE{bar}\n" + "\n".join(lines) + f"\n{bar}END CERTIFICATE{bar}\n"


def load_cert_der_or_pem(raw: bytes) -> bytes:
    stripped = raw.strip()
    if stripped.startswith(b"-----BEGIN"):
        lines = [
            ln.strip()
            for ln in stripped.decode("ascii", errors="strict").splitlines()
            if ln.strip() and not ln.strip().startswith("-----")
        ]
        return base64.b64decode("".join(lines))
    return raw


# ---------------------------------------------------------------------------
# Microsoft PE/COFF Layout, CheckSum & Authenticode SHA-256 Digest
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class PeSection:
    name: str
    virtual_size: int
    virtual_address: int
    size_of_raw_data: int
    pointer_to_raw_data: int
    characteristics: int


@dataclass(frozen=True)
class PeLayout:
    pe_format: str
    machine: int
    num_sections: int
    opt_off: int
    size_opt_hdr: int
    sec_table_off: int
    size_of_headers: int
    checksum_off: int
    checksum_value: int
    num_rva_and_sizes: int
    has_cert_dir: bool
    cert_dir_off: int
    cert_table_offset: int
    cert_table_size: int
    sections: Tuple[PeSection, ...]


def parse_pe_layout(data: bytes) -> PeLayout:
    """Parses and validates PE32 / PE32+ headers, DataDirectory[4], and section table."""
    file_len = len(data)
    if file_len < 64 or data[0:2] != b"MZ":
        raise AuthenticodeError("Not a valid PE/COFF image (missing MZ signature)")

    e_lfanew = struct.unpack_from("<I", data, 0x3C)[0]
    if e_lfanew < 64 or e_lfanew + 24 > file_len or data[e_lfanew : e_lfanew + 4] != b"PE\x00\x00":
        raise AuthenticodeError("Not a valid PE/COFF image (missing PE\\0\\0 header)")

    (
        machine,
        num_sections,
        _timestamp,
        _ptr_symtab,
        _num_syms,
        size_opt_hdr,
        _characteristics,
    ) = struct.unpack_from("<HHIIIHH", data, e_lfanew + 4)

    opt_off = e_lfanew + 24
    sec_table_off = opt_off + size_opt_hdr
    sec_table_end = sec_table_off + num_sections * 40
    if size_opt_hdr < 96 or sec_table_end > file_len:
        raise AuthenticodeError("Truncated PE OptionalHeader or Section Table")

    magic = struct.unpack_from("<H", data, opt_off)[0]
    if magic == PE_MAGIC_PE32:
        pe_format = "PE32"
        num_rva_off = opt_off + 92
        dd_off = opt_off + 96
    elif magic == PE_MAGIC_PE32_PLUS:
        pe_format = "PE32+"
        if size_opt_hdr < 112:
            raise AuthenticodeError("PE32+ OptionalHeader smaller than 112 bytes")
        num_rva_off = opt_off + 108
        dd_off = opt_off + 112
    else:
        raise AuthenticodeError(f"Unsupported PE OptionalHeader Magic: 0x{magic:04x}")

    size_of_headers = struct.unpack_from("<I", data, opt_off + 60)[0]
    checksum_off = opt_off + 64
    checksum_val = struct.unpack_from("<I", data, checksum_off)[0]
    if size_of_headers < sec_table_end or size_of_headers > file_len:
        raise AuthenticodeError("Invalid PE SizeOfHeaders")

    num_rva_and_sizes = struct.unpack_from("<I", data, num_rva_off)[0]
    cert_dir_off = dd_off + 4 * 8
    has_cert_dir = num_rva_and_sizes > 4 and (cert_dir_off + 8) <= (opt_off + size_opt_hdr)
    if has_cert_dir:
        cert_table_offset, cert_table_size = struct.unpack_from("<II", data, cert_dir_off)
    else:
        cert_table_offset, cert_table_size = 0, 0

    if cert_table_size > 0 or cert_table_offset > 0:
        if cert_table_offset < size_of_headers or cert_table_size < 8:
            raise AuthenticodeError("Invalid PE Certificate Table offset or size")
        if cert_table_offset + cert_table_size != file_len:
            raise AuthenticodeError(
                "PE Certificate Table must reside at the end of the image without trailing data"
            )
        if (cert_table_offset % 8) != 0:
            raise AuthenticodeError("PE Certificate Table file offset is not 8-byte aligned")

    payload_limit = file_len - cert_table_size
    sections: List[PeSection] = []
    for idx in range(num_sections):
        sh_off = sec_table_off + idx * 40
        raw_name = data[sh_off : sh_off + 8].split(b"\x00", 1)[0].decode("ascii", errors="replace")
        vsize, vaddr, size_raw, ptr_raw = struct.unpack_from("<IIII", data, sh_off + 8)
        chars = struct.unpack_from("<I", data, sh_off + 36)[0]
        if size_raw > 0:
            if ptr_raw < size_of_headers or ptr_raw + size_raw > payload_limit:
                raise AuthenticodeError(f"PE section {raw_name!r} (#{idx}) raw range out of bounds")
        sections.append(
            PeSection(
                name=raw_name,
                virtual_size=vsize,
                virtual_address=vaddr,
                size_of_raw_data=size_raw,
                pointer_to_raw_data=ptr_raw,
                characteristics=chars,
            )
        )

    return PeLayout(
        pe_format=pe_format,
        machine=machine,
        num_sections=num_sections,
        opt_off=opt_off,
        size_opt_hdr=size_opt_hdr,
        sec_table_off=sec_table_off,
        size_of_headers=size_of_headers,
        checksum_off=checksum_off,
        checksum_value=checksum_val,
        num_rva_and_sizes=num_rva_and_sizes,
        has_cert_dir=has_cert_dir,
        cert_dir_off=cert_dir_off,
        cert_table_offset=cert_table_offset,
        cert_table_size=cert_table_size,
        sections=tuple(sections),
    )


def compute_pe_checksum(data: bytes, checksum_off: int) -> int:
    """Computes standard Microsoft PE OptionalHeader.CheckSum (16-bit folding sum + file length)."""
    buf = bytearray(data)
    buf[checksum_off : checksum_off + 4] = b"\x00\x00\x00\x00"
    orig_len = len(buf)
    if orig_len & 1:
        buf.append(0)

    words = array.array("H")
    words.frombytes(buf)
    if sys.byteorder != "little":
        words.byteswap()

    total = sum(words)
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return (total + orig_len) & 0xFFFFFFFF


def compute_pe_authenticode_sha256(data: bytes) -> Tuple[bytes, PeLayout]:
    """
    Computes the exact Microsoft PE/COFF Authenticode SHA-256 digest:
      1. Header bytes [0 .. CheckSum) (skipping 4-byte CheckSum)
      2. Header bytes [CheckSum+4 .. DataDirectory[4]) (skipping 8-byte Certificate Table entry)
      3. Header bytes [DataDirectory[4]+8 .. SizeOfHeaders)
      4. Non-empty section bodies ordered ascending by PointerToRawData
      5. Trailing non-certificate bytes (including 8-byte alignment padding before WIN_CERTIFICATE)
    """
    layout = parse_pe_layout(data)
    h = hashlib.sha256()

    h.update(data[0 : layout.checksum_off])
    if layout.has_cert_dir:
        h.update(data[layout.checksum_off + 4 : layout.cert_dir_off])
        h.update(data[layout.cert_dir_off + 8 : layout.size_of_headers])
    else:
        h.update(data[layout.checksum_off + 4 : layout.size_of_headers])

    sum_of_bytes_hashed = layout.size_of_headers

    non_empty = [s for s in layout.sections if s.size_of_raw_data > 0]
    non_empty.sort(key=lambda s: s.pointer_to_raw_data)

    prev_end = layout.size_of_headers
    for sec in non_empty:
        if sec.pointer_to_raw_data < prev_end:
            raise AuthenticodeError(
                f"Overlapping PE section raw data at {sec.name!r} (offset 0x{sec.pointer_to_raw_data:x})"
            )
        h.update(data[sec.pointer_to_raw_data : sec.pointer_to_raw_data + sec.size_of_raw_data])
        sum_of_bytes_hashed += sec.size_of_raw_data
        prev_end = sec.pointer_to_raw_data + sec.size_of_raw_data

    payload_end = len(data) - layout.cert_table_size
    extra_len = payload_end - sum_of_bytes_hashed
    if extra_len < 0:
        raise AuthenticodeError("Corrupt PE section raw sizes exceed payload end")
    if extra_len > 0:
        h.update(data[sum_of_bytes_hashed : sum_of_bytes_hashed + extra_len])

    return h.digest(), layout


# ---------------------------------------------------------------------------
# PKCS#7 SignedData (SpcIndirectDataContent) + WIN_CERTIFICATE Signer & Verifier
# ---------------------------------------------------------------------------


def build_authenticode_pkcs7(pe_sha256: bytes, cert_der: bytes, key: RsaKeyPair) -> bytes:
    """
    Builds a Microsoft Authenticode PKCS#7 ContentInfo (1.2.840.113549.1.7.2 SignedData)
    wrapping SpcIndirectDataContent (1.3.6.1.4.1.311.2.1.4) + authenticatedAttributes.
    """
    if len(pe_sha256) != 32:
        raise AuthenticodeError("PE Authenticode SHA-256 digest must be 32 bytes")

    cert_info = parse_x509_der(cert_der, verify_self_sig=True)

    # SpcPeImageData ::= SEQUENCE { flags BIT STRING, file [0] EXPLICIT SpcLink }
    # SpcLink ::= file [2] EXPLICIT SpcString (unicode [0] IMPLICIT empty BMPString)
    spc_link = der_ctx_explicit(2, der_ctx_implicit_primitive(0, b""))
    spc_pe_image_data = der_seq(
        der_bit_string(b"", unused_bits=0),
        der_ctx_explicit(0, spc_link),
    )
    spc_data = der_seq(der_oid(OID_SPC_PE_IMAGE_DATA), spc_pe_image_data)
    digest_info = der_seq(
        der_seq(der_oid(OID_SHA256), der_null()),
        der_octet_string(pe_sha256),
    )

    # RFC 2315 Section 9.3 & Authenticode spec: messageDigest hashes the contents octets
    # of SpcIndirectDataContent SEQUENCE (excluding its outer SEQUENCE tag and length).
    spc_contents_octets = spc_data + digest_info
    spc_seq = der_tlv(0x30, spc_contents_octets)
    spc_digest = hashlib.sha256(spc_contents_octets).digest()

    attr_content_type = der_seq(
        der_oid(OID_PKCS9_CONTENT_TYPE),
        der_set(der_oid(OID_SPC_INDIRECT_DATA)),
    )
    attr_message_digest = der_seq(
        der_oid(OID_PKCS9_MESSAGE_DIGEST),
        der_set(der_octet_string(spc_digest)),
    )

    # Canonical DER SET OF Attribute (0x31) for RSA signing, and [0] IMPLICIT (0xA0) inside SignerInfo
    auth_attrs_set = der_set(attr_content_type, attr_message_digest)
    auth_attrs_implicit = b"\xa0" + auth_attrs_set[1:]
    rsa_sig = rsa_pkcs1_v15_sha256_sign(key, auth_attrs_set)

    alg_sha256 = der_seq(der_oid(OID_SHA256), der_null())
    alg_rsa = der_seq(der_oid(OID_RSA_ENCRYPTION), der_null())
    issuer_and_serial = der_seq(cert_info.issuer_raw, der_int(cert_info.serial_number))

    signer_info = der_seq(
        der_int(1),
        issuer_and_serial,
        alg_sha256,
        auth_attrs_implicit,
        alg_rsa,
        der_octet_string(rsa_sig),
    )

    encap_content_info = der_seq(
        der_oid(OID_SPC_INDIRECT_DATA),
        der_ctx_explicit(0, spc_seq),
    )

    signed_data = der_seq(
        der_int(1),
        der_set(alg_sha256),
        encap_content_info,
        der_ctx_implicit_constructed(0, cert_der),
        der_set(signer_info),
    )

    return der_seq(
        der_oid(OID_PKCS7_SIGNED_DATA),
        der_ctx_explicit(0, signed_data),
    )


def sign_pe_authenticode(pe_bytes: bytes, key: RsaKeyPair, cert_der: bytes) -> bytes:
    """
    Idempotently signs (or re-signs) a PE32 / PE32+ EFI binary with an 8-byte-aligned
    WIN_CERTIFICATE (PKCS#7 SignedData), updating DataDirectory[4] and OptionalHeader.CheckSum.
    """
    layout = parse_pe_layout(pe_bytes)
    if not layout.has_cert_dir:
        raise AuthenticodeError(
            "PE OptionalHeader lacks DataDirectory[4] (NumberOfRvaAndSizes must be >= 5)"
        )

    if layout.cert_table_size > 0:
        working = bytearray(pe_bytes[: layout.cert_table_offset])
    else:
        working = bytearray(pe_bytes)

    # Clear DataDirectory[4] and CheckSum, and align base image to 8-byte boundary before hashing
    struct.pack_into("<II", working, layout.cert_dir_off, 0, 0)
    struct.pack_into("<I", working, layout.checksum_off, 0)
    pad_before_cert = (-len(working)) % 8
    if pad_before_cert:
        working.extend(b"\x00" * pad_before_cert)

    pe_digest, _ = compute_pe_authenticode_sha256(bytes(working))
    pkcs7_der = build_authenticode_pkcs7(pe_digest, cert_der, key)

    raw_win_cert_len = 8 + len(pkcs7_der)
    padded_win_cert_len = (raw_win_cert_len + 7) & ~7
    win_cert_pad = b"\x00" * (padded_win_cert_len - raw_win_cert_len)
    win_cert = (
        struct.pack(
            "<IHH",
            padded_win_cert_len,
            WIN_CERT_REVISION_2_0,
            WIN_CERT_TYPE_PKCS_SIGNED_DATA,
        )
        + pkcs7_der
        + win_cert_pad
    )

    cert_offset = len(working)
    working.extend(win_cert)
    struct.pack_into("<II", working, layout.cert_dir_off, cert_offset, padded_win_cert_len)

    checksum = compute_pe_checksum(bytes(working), layout.checksum_off)
    struct.pack_into("<I", working, layout.checksum_off, checksum)
    return bytes(working)


def verify_pe_authenticode(
    pe_bytes: bytes,
    pinned_cert_der: Optional[bytes] = None,
) -> Dict[str, Any]:
    """
    Verifies a signed PE32/PE32+ EFI executable's Authenticode WIN_CERTIFICATE:
      1. Recomputes PE/COFF Authenticode SHA-256 digest & OptionalHeader.CheckSum.
      2. Parses DataDirectory[4] -> WIN_CERTIFICATE -> PKCS#7 ContentInfo (SignedData).
      3. Verifies SpcIndirectDataContent DigestInfo matches recomputed PE SHA-256 digest.
      4. Verifies authenticatedAttributes (contentType + messageDigest over SpcIndirectDataContent).
      5. Extracts embedded X.509v3 cert (and pins against `pinned_cert_der` if supplied),
         verifies EKU includes id-kp-codeSigning, and verifies RSA PKCS#1 v1.5 SHA-256 signature.
    """
    pe_digest, layout = compute_pe_authenticode_sha256(pe_bytes)
    if not layout.has_cert_dir or layout.cert_table_size == 0:
        raise AuthenticodeError("PE image carries no Authenticode Certificate Table (unsigned)")

    expected_checksum = compute_pe_checksum(pe_bytes, layout.checksum_off)
    if layout.checksum_value != expected_checksum:
        raise AuthenticodeError(
            f"PE OptionalHeader.CheckSum mismatch: header=0x{layout.checksum_value:08x}, "
            f"computed=0x{expected_checksum:08x}"
        )

    win_cert_slice = pe_bytes[
        layout.cert_table_offset : layout.cert_table_offset + layout.cert_table_size
    ]
    if len(win_cert_slice) < 16:
        raise AuthenticodeError("WIN_CERTIFICATE buffer too small")

    dw_length, w_revision, w_cert_type = struct.unpack_from("<IHH", win_cert_slice, 0)
    if w_revision != WIN_CERT_REVISION_2_0:
        raise AuthenticodeError(f"Unsupported WIN_CERTIFICATE revision: 0x{w_revision:04x}")
    if w_cert_type != WIN_CERT_TYPE_PKCS_SIGNED_DATA:
        raise AuthenticodeError(f"Unsupported WIN_CERTIFICATE type: 0x{w_cert_type:04x}")
    if dw_length < 16 or dw_length > layout.cert_table_size:
        raise AuthenticodeError("Invalid WIN_CERTIFICATE dwLength")
    if ((dw_length + 7) & ~7) != layout.cert_table_size:
        raise AuthenticodeError("WIN_CERTIFICATE padded dwLength does not match DataDirectory[4].Size")
    if any(b != 0 for b in win_cert_slice[dw_length:]):
        raise AuthenticodeError("Non-zero padding bytes after WIN_CERTIFICATE dwLength")

    pkcs7_buf = win_cert_slice[8:dw_length]
    ci_node, consumed = der_read_one(pkcs7_buf, 0)
    if ci_node.tag != 0x30:
        raise AuthenticodeError("PKCS#7 ContentInfo is not an ASN.1 SEQUENCE")
    if consumed < len(pkcs7_buf):
        pad_tail = pkcs7_buf[consumed:]
        if len(pad_tail) > 7 or any(b != 0 for b in pad_tail):
            raise AuthenticodeError("Unexpected trailing non-zero bytes after PKCS#7 ContentInfo")

    ci_children = der_read_children(ci_node)
    if len(ci_children) != 2 or der_decode_oid(ci_children[0]) != OID_PKCS7_SIGNED_DATA:
        raise AuthenticodeError("WIN_CERTIFICATE payload is not PKCS#7 SignedData")
    if ci_children[1].tag != 0xA0:
        raise AuthenticodeError("Missing [0] EXPLICIT SignedData wrapper")

    sd_node = der_read_exact(ci_children[1].value_bytes, expected_tag=0x30)
    sd_children = der_read_children(sd_node)
    if len(sd_children) < 4:
        raise AuthenticodeError("Truncated PKCS#7 SignedData SEQUENCE")

    _sd_ver = der_decode_nonneg_int(sd_children[0])
    _digest_algs = sd_children[1]
    encap_ci = sd_children[2]
    if encap_ci.tag != 0x30:
        raise AuthenticodeError("Malformed PKCS#7 EncapsulatedContentInfo")

    encap_parts = der_read_children(encap_ci)
    if len(encap_parts) != 2 or der_decode_oid(encap_parts[0]) != OID_SPC_INDIRECT_DATA:
        raise AuthenticodeError("PKCS#7 contentType is not SpcIndirectDataContent")
    if encap_parts[1].tag != 0xA0:
        raise AuthenticodeError("Missing [0] EXPLICIT SpcIndirectDataContent content")

    spc_seq = der_read_exact(encap_parts[1].value_bytes, expected_tag=0x30)
    spc_body = spc_seq.value_bytes
    spc_parts = der_read_children(spc_seq)
    if len(spc_parts) != 2:
        raise AuthenticodeError("Malformed SpcIndirectDataContent SEQUENCE")

    spc_data_parts = der_read_children(spc_parts[0])
    if not spc_data_parts or der_decode_oid(spc_data_parts[0]) != OID_SPC_PE_IMAGE_DATA:
        raise AuthenticodeError("SpcIndirectDataContent data OID is not SpcPeImageData")

    di_parts = der_read_children(spc_parts[1])
    if len(di_parts) != 2 or di_parts[0].tag != 0x30 or di_parts[1].tag != 0x04:
        raise AuthenticodeError("Malformed SpcIndirectDataContent DigestInfo")
    di_alg_parts = der_read_children(di_parts[0])
    if not di_alg_parts or der_decode_oid(di_alg_parts[0]) != OID_SHA256:
        raise AuthenticodeError("Unsupported Authenticode PE digest algorithm (SHA-256 required)")
    spc_pe_digest = di_parts[1].value_bytes
    if not hmac.compare_digest(spc_pe_digest, pe_digest):
        raise AuthenticodeError(
            f"Authenticode PE SHA-256 mismatch: signed={spc_pe_digest.hex()}, "
            f"computed={pe_digest.hex()}"
        )

    certs_node: Optional[Asn1Node] = None
    signer_infos_node: Optional[Asn1Node] = None
    for item in sd_children[3:]:
        if item.tag == 0xA0:
            certs_node = item
        elif item.tag == 0x31:
            signer_infos_node = item

    if certs_node is None:
        raise AuthenticodeError("PKCS#7 SignedData embeds no X.509 certificates")
    if signer_infos_node is None:
        raise AuthenticodeError("PKCS#7 SignedData contains no SignerInfos")

    embedded_certs = [
        parse_x509_der(c_node.raw_bytes, verify_self_sig=True)
        for c_node in der_read_children(certs_node)
    ]
    if not embedded_certs:
        raise AuthenticodeError("Empty certificate set in PKCS#7 SignedData")

    signer_nodes = der_read_children(signer_infos_node)
    if not signer_nodes:
        raise AuthenticodeError("Empty SignerInfos SET in PKCS#7 SignedData")

    si_fields = der_read_children(signer_nodes[0])
    if len(si_fields) < 6:
        raise AuthenticodeError("Malformed PKCS#7 SignerInfo (authenticatedAttributes required)")

    _si_ver = der_decode_nonneg_int(si_fields[0])
    ias_parts = der_read_children(si_fields[1])
    if len(ias_parts) != 2:
        raise AuthenticodeError("Malformed SignerInfo IssuerAndSerialNumber")
    si_issuer_raw = ias_parts[0].raw_bytes
    si_serial = der_decode_nonneg_int(ias_parts[1])

    si_dig_alg_parts = der_read_children(si_fields[2])
    if not si_dig_alg_parts or der_decode_oid(si_dig_alg_parts[0]) != OID_SHA256:
        raise AuthenticodeError("SignerInfo digestAlgorithm is not SHA-256")

    auth_attrs_node = si_fields[3]
    if auth_attrs_node.tag != 0xA0:
        raise AuthenticodeError("SignerInfo missing [0] IMPLICIT authenticatedAttributes")

    found_ct: Optional[str] = None
    found_md: Optional[bytes] = None
    for attr_node in der_read_children(auth_attrs_node):
        if attr_node.tag != 0x30:
            raise AuthenticodeError("Malformed Attribute in authenticatedAttributes")
        attr_parts = der_read_children(attr_node)
        if len(attr_parts) != 2 or attr_parts[0].tag != 0x06 or attr_parts[1].tag != 0x31:
            raise AuthenticodeError("Invalid Attribute OID/SET structure")
        attr_oid = der_decode_oid(attr_parts[0])
        attr_vals = der_read_children(attr_parts[1])
        if len(attr_vals) != 1:
            continue
        if attr_oid == OID_PKCS9_CONTENT_TYPE and attr_vals[0].tag == 0x06:
            found_ct = der_decode_oid(attr_vals[0])
        elif attr_oid == OID_PKCS9_MESSAGE_DIGEST and attr_vals[0].tag == 0x04:
            found_md = attr_vals[0].value_bytes

    if found_ct != OID_SPC_INDIRECT_DATA:
        raise AuthenticodeError("authenticatedAttributes contentType != SpcIndirectDataContent")

    expected_spc_md = hashlib.sha256(spc_body).digest()
    if found_md is None or not hmac.compare_digest(found_md, expected_spc_md):
        raise AuthenticodeError("authenticatedAttributes messageDigest mismatch")

    sig_alg_parts = der_read_children(si_fields[4])
    if not sig_alg_parts or der_decode_oid(sig_alg_parts[0]) not in (
        OID_RSA_ENCRYPTION,
        OID_SHA256_WITH_RSA,
    ):
        raise AuthenticodeError("Unsupported SignerInfo signature encryption algorithm")

    if si_fields[5].tag != 0x04:
        raise AuthenticodeError("SignerInfo encryptedDigest is not an OCTET STRING")
    encrypted_digest = si_fields[5].value_bytes

    signer_cert: Optional[X509CertInfo] = None
    for cand in embedded_certs:
        if cand.issuer_raw == si_issuer_raw and cand.serial_number == si_serial:
            signer_cert = cand
            break
    if signer_cert is None:
        raise AuthenticodeError("No embedded X.509 certificate matches SignerInfo issuer+serial")

    if OID_KP_CODE_SIGNING not in signer_cert.eku_oids:
        raise AuthenticodeError("Signer X.509 certificate lacks ExtendedKeyUsage codeSigning")

    if pinned_cert_der is not None:
        pinned_info = parse_x509_der(pinned_cert_der, verify_self_sig=True)
        if not hmac.compare_digest(signer_cert.der_bytes, pinned_info.der_bytes):
            raise AuthenticodeError(
                "Signer X.509 certificate does not match pinned --cert DER certificate"
            )

    # RFC 2315 Section 9.3: replace [0] IMPLICIT tag (0xA0) with universal SET tag (0x31)
    auth_attrs_for_sig = b"\x31" + auth_attrs_node.raw_bytes[1:]
    if not rsa_pkcs1_v15_sha256_verify(
        signer_cert.rsa_n, signer_cert.rsa_e, auth_attrs_for_sig, encrypted_digest
    ):
        raise AuthenticodeError("RSA-2048 PKCS#1 v1.5 SHA-256 signature verification failed")

    return {
        "valid": True,
        "pe_format": layout.pe_format,
        "machine": f"0x{layout.machine:04x}",
        "authenticode_sha256": pe_digest.hex(),
        "pe_checksum": f"0x{layout.checksum_value:08x}",
        "cert_table_offset": layout.cert_table_offset,
        "cert_table_size": layout.cert_table_size,
        "signer_cn": signer_cert.subject_cn,
        "signer_serial": hex(signer_cert.serial_number),
        "cert_sha256": signer_cert.fingerprint_sha256,
        "rsa_bits": signer_cert.rsa_n.bit_length(),
    }


# ---------------------------------------------------------------------------
# UEFI 2.10 EFI_SIGNATURE_LIST (PK.esl, KEK.esl, db.esl) & MOK Enrollment Kit
# ---------------------------------------------------------------------------


def build_efi_signature_list(
    cert_der: bytes,
    owner_guid: uuid.UUID = WMOS_SIGNATURE_OWNER_GUID,
) -> bytes:
    """
    Builds a binary UEFI 2.10 Section 32.4.1 EFI_SIGNATURE_LIST containing one X.509 DER cert
    (SignatureType = EFI_CERT_X509_GUID = a5c059a1-94e4-4aa7-87b5-ab155c2bf072).
    """
    parse_x509_der(cert_der, verify_self_sig=True)
    sig_size = 16 + len(cert_der)
    sig_header_size = 0
    sig_list_size = 28 + sig_header_size + sig_size
    header = EFI_CERT_X509_GUID_LE + struct.pack(
        "<III", sig_list_size, sig_header_size, sig_size
    )
    sig_data = owner_guid.bytes_le + cert_der
    return header + sig_data


def verify_efi_signature_list(esl_bytes: bytes) -> Dict[str, Any]:
    """Parses and validates a UEFI EFI_SIGNATURE_LIST header and its embedded X.509 DER cert."""
    if len(esl_bytes) < 44:
        raise AuthenticodeError("EFI_SIGNATURE_LIST shorter than 44-byte minimum")
    sig_type_le = esl_bytes[0:16]
    if sig_type_le != EFI_CERT_X509_GUID_LE:
        got_guid = str(uuid.UUID(bytes_le=sig_type_le))
        raise AuthenticodeError(
            f"Unexpected EFI_SIGNATURE_LIST SignatureType GUID: {got_guid}"
        )
    sig_list_size, sig_hdr_size, sig_size = struct.unpack_from("<III", esl_bytes, 16)
    if sig_hdr_size != 0:
        raise AuthenticodeError("EFI_CERT_X509_GUID SignatureHeaderSize must be 0")
    if sig_list_size != len(esl_bytes) or sig_size != len(esl_bytes) - 28 or sig_size <= 16:
        raise AuthenticodeError("Invalid EFI_SIGNATURE_LIST size fields")
    owner_guid = str(uuid.UUID(bytes_le=esl_bytes[28:44]))
    cert_der = esl_bytes[44:]
    cert_info = parse_x509_der(cert_der, verify_self_sig=True)
    return {
        "signature_type_guid": EFI_CERT_X509_GUID_STR,
        "signature_list_size": sig_list_size,
        "signature_header_size": sig_hdr_size,
        "signature_size": sig_size,
        "owner_guid": owner_guid,
        "cert_cn": cert_info.subject_cn,
        "cert_sha256": cert_info.fingerprint_sha256,
    }


def _atomic_write_bytes(path: pathlib.Path, content: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(content)
        os.replace(tmp_name, path)
    except Exception:
        if os.path.exists(tmp_name):
            os.unlink(tmp_name)
        raise


def write_enroll_kit(out_dir: pathlib.Path, cert_der: bytes) -> Dict[str, str]:
    """
    Emits the WMOS UEFI Secure Boot & Shim/MOK Enrollment Kit into `out_dir`:
      - wmos-uefi-db.der  (DER X.509v3 cert for `mokutil --import` & UEFI BIOS Setup)
      - wmos-uefi-db.pem  (PEM X.509v3 cert)
      - db.esl            (EFI_SIGNATURE_LIST with EFI_CERT_X509_GUID for UEFI `db`)
      - KEK.esl           (EFI_SIGNATURE_LIST with EFI_CERT_X509_GUID for UEFI `KEK`)
      - PK.esl            (EFI_SIGNATURE_LIST with EFI_CERT_X509_GUID for UEFI `PK`)
      - README-SECUREBOOT.txt
    """
    out_dir.mkdir(parents=True, exist_ok=True)
    cert_info = parse_x509_der(cert_der, verify_self_sig=True)
    esl_bytes = build_efi_signature_list(cert_der)

    der_path = out_dir / "wmos-uefi-db.der"
    pem_path = out_dir / "wmos-uefi-db.pem"
    db_esl_path = out_dir / "db.esl"
    kek_esl_path = out_dir / "KEK.esl"
    pk_esl_path = out_dir / "PK.esl"
    readme_path = out_dir / "README-SECUREBOOT.txt"

    readme_text = (
        "WMOS UEFI Secure Boot & Shim/MOK Enrollment Kit\n"
        "===============================================\n\n"
        f"Certificate Subject : CN={cert_info.subject_cn}\n"
        f"Certificate SHA-256 : {cert_info.fingerprint_sha256}\n"
        f"EFI_CERT_X509_GUID  : {EFI_CERT_X509_GUID_STR}\n"
        f"Owner GUID          : {WMOS_SIGNATURE_OWNER_GUID_STR}\n\n"
        "Included Files\n"
        "--------------\n"
        "  - wmos-uefi-db.der : X.509v3 DER certificate for Shim/MOK and UEFI BIOS file import\n"
        "  - wmos-uefi-db.pem : X.509v3 PEM certificate for OpenSSL / sbverify inspection\n"
        "  - db.esl           : UEFI Signature List (EFI_SIGNATURE_LIST) for Authorized Signature DB (db)\n"
        "  - KEK.esl          : UEFI Signature List (EFI_SIGNATURE_LIST) for Key Exchange Key (KEK)\n"
        "  - PK.esl           : UEFI Signature List (EFI_SIGNATURE_LIST) for Platform Key (PK)\n\n"
        "Option A: Linux Shim / MOK Enrollment (Dual-Boot Systems with Microsoft UEFI CA Enabled)\n"
        "----------------------------------------------------------------------------------------\n"
        "  1. Import the WMOS UEFI signing certificate into Machine Owner Keys (MOK):\n"
        "       sudo mokutil --import wmos-uefi-db.der\n"
        "  2. Set a one-time enrollment password when prompted and reboot.\n"
        "  3. In the blue MokManager UEFI screen at boot, choose:\n"
        "       Enroll MOK -> Continue -> Yes -> Enter password -> Reboot.\n\n"
        "Option B: Bare-Metal UEFI BIOS / OVMF Custom Mode Signature Database Import\n"
        "---------------------------------------------------------------------------\n"
        "  1. Copy `wmos-uefi-db.der` and `db.esl` (plus `KEK.esl` / `PK.esl` for full custom PKI)\n"
        "     onto the FAT32 EFI System Partition.\n"
        "  2. Enter UEFI Firmware Setup -> Security -> Secure Boot -> Custom Mode / Key Management.\n"
        "  3. Select Authorized Signatures (`db`) -> Append / Enroll Signature Using File ->\n"
        "     choose `db.esl` or `wmos-uefi-db.der`, save changes, and boot WMOS.\n\n"
        "Offline Signature Verification\n"
        "------------------------------\n"
        "  python3 tools/wmos_uefi_authenticode.py --verify-efi EFI/BOOT/BOOTX64.EFI --cert wmos-uefi-db.der\n"
    )

    _atomic_write_bytes(der_path, cert_der)
    _atomic_write_bytes(pem_path, cert_der_to_pem(cert_der).encode("utf-8"))
    _atomic_write_bytes(db_esl_path, esl_bytes)
    _atomic_write_bytes(kek_esl_path, esl_bytes)
    _atomic_write_bytes(pk_esl_path, esl_bytes)
    _atomic_write_bytes(readme_path, readme_text.encode("utf-8"))

    return {
        "der": str(der_path),
        "pem": str(pem_path),
        "db_esl": str(db_esl_path),
        "kek_esl": str(kek_esl_path),
        "pk_esl": str(pk_esl_path),
        "readme": str(readme_path),
    }


# ---------------------------------------------------------------------------
# Synthetic 64-bit PE32+ BOOTX64.EFI Builder & End-to-End Self-Test
# ---------------------------------------------------------------------------


def synthesize_pe32_plus_bootx64_stub() -> bytes:
    """
    Synthesizes a spec-compliant 64-bit PE32+ UEFI Application (`BOOTX64.EFI`) stub
    with 4 KiB page-aligned W^X `.text` and `.rdata` sections for `--self-test`.
    """
    e_lfanew = 0x80
    num_sections = 2
    size_opt_hdr = 240  # Standard PE32+ OptionalHeader with 16 DataDirectories
    size_of_headers = 0x400
    sec_align = 0x1000
    file_align = 0x200

    text_raw_off = 0x400
    text_raw_size = 0x200
    rdata_raw_off = 0x600
    rdata_raw_size = 0x200
    total_raw = rdata_raw_off + rdata_raw_size

    img = bytearray(total_raw)
    img[0:2] = b"MZ"
    struct.pack_into("<I", img, 0x3C, e_lfanew)
    img[e_lfanew : e_lfanew + 4] = b"PE\x00\x00"

    # COFF File Header (AMD64, 2 sections, EXECUTABLE_IMAGE | LARGE_ADDRESS_AWARE)
    struct.pack_into(
        "<HHIIIHH",
        img,
        e_lfanew + 4,
        IMAGE_FILE_MACHINE_AMD64,
        num_sections,
        0x67750000,
        0,
        0,
        size_opt_hdr,
        0x0022,
    )

    opt_off = e_lfanew + 24
    struct.pack_into("<HBB", img, opt_off, PE_MAGIC_PE32_PLUS, 14, 0)
    struct.pack_into("<IIIII", img, opt_off + 4, text_raw_size, rdata_raw_size, 0, 0x1000, 0x1000)
    struct.pack_into("<QII", img, opt_off + 24, 0x140000000, sec_align, file_align)
    struct.pack_into("<HHHHHH", img, opt_off + 40, 0, 0, 1, 0, 0, 0)
    struct.pack_into(
        "<IIIIHH",
        img,
        opt_off + 52,
        0,
        0x3000,  # SizeOfImage (headers + .text + .rdata @ 4 KiB alignment)
        size_of_headers,
        0,  # CheckSum (computed by signer)
        IMAGE_SUBSYSTEM_EFI_APPLICATION,
        IMAGE_DLLCHARACTERISTICS_NX_COMPAT,
    )
    struct.pack_into("<QQQQII", img, opt_off + 72, 0x100000, 0x10000, 0x100000, 0x10000, 0, 16)

    sec_off = opt_off + size_opt_hdr
    # Section 0: .text (MEM_EXECUTE | MEM_READ | CNT_CODE = 0x60000020)
    img[sec_off : sec_off + 8] = b".text\x00\x00\x00"
    struct.pack_into("<IIIIIIHHI", img, sec_off + 8, 0x100, 0x1000, text_raw_size, text_raw_off, 0, 0, 0, 0, 0x60000020)

    # Section 1: .rdata (MEM_READ | CNT_INITIALIZED_DATA = 0x40000040)
    sh1 = sec_off + 40
    img[sh1 : sh1 + 8] = b".rdata\x00\x00"
    struct.pack_into("<IIIIIIHHI", img, sh1 + 8, 0x80, 0x2000, rdata_raw_size, rdata_raw_off, 0, 0, 0, 0, 0x40000040)

    # x86_64 EFI_SUCCESS stub: xor eax, eax; ret
    img[text_raw_off : text_raw_off + 3] = b"\x31\xc0\xc3"
    banner = b"WMOS v84.0.0 UEFI Secure Boot PE32+ BOOTX64.EFI Self-Test Stub\x00"
    img[rdata_raw_off : rdata_raw_off + len(banner)] = banner

    return bytes(img)


def run_self_test() -> int:
    t0 = time.monotonic()
    key = generate_rsa2048_keypair(DEFAULT_KEY_SEED)
    cert_der = build_uefi_x509_cert_der(key)
    cert_info = parse_x509_der(cert_der, verify_self_sig=True)
    if cert_info.subject_cn != DEFAULT_SIGNER_CN:
        raise AuthenticodeError(f"Unexpected CN: {cert_info.subject_cn}")
    if OID_KP_CODE_SIGNING not in cert_info.eku_oids:
        raise AuthenticodeError("Missing codeSigning EKU in generated X.509v3 certificate")

    with tempfile.TemporaryDirectory(prefix="wmos_uefi_auth_") as tmp:
        tmp_dir = pathlib.Path(tmp)
        efi_path = tmp_dir / "BOOTX64.EFI"
        kit_dir = tmp_dir / "secureboot-enroll"

        stub_bytes = synthesize_pe32_plus_bootx64_stub()
        _atomic_write_bytes(efi_path, stub_bytes)

        # 1. Sign in-place and write enrollment kit
        signed_1 = sign_pe_authenticode(efi_path.read_bytes(), key, cert_der)
        _atomic_write_bytes(efi_path, signed_1)
        kit_files = write_enroll_kit(kit_dir, cert_der)

        # 2. Verify signature (embedded + pinned wmos-uefi-db.der)
        pinned_der = pathlib.Path(kit_files["der"]).read_bytes()
        ver_res = verify_pe_authenticode(efi_path.read_bytes(), pinned_cert_der=pinned_der)
        if not ver_res["valid"]:
            raise AuthenticodeError("Valid signed BOOTX64.EFI failed verification")

        # 3. Flip 1 bit inside .text (offset 0x400) and confirm tamper is REJECTED
        tampered = bytearray(signed_1)
        tampered[0x400] ^= 0x01
        tamper_rejected = False
        try:
            verify_pe_authenticode(bytes(tampered), pinned_cert_der=pinned_der)
        except AuthenticodeError:
            tamper_rejected = True
        if not tamper_rejected:
            raise AuthenticodeError("1-bit .text tamper was NOT rejected by verifier")

        # 4. Flip 1 bit inside WIN_CERTIFICATE RSA signature and confirm signature tamper is REJECTED
        sig_tampered = bytearray(signed_1)
        sig_tampered[-12] ^= 0x80
        sig_tamper_rejected = False
        try:
            verify_pe_authenticode(bytes(sig_tampered), pinned_cert_der=pinned_der)
        except AuthenticodeError:
            sig_tamper_rejected = True
        if not sig_tamper_rejected:
            raise AuthenticodeError("1-bit RSA signature tamper was NOT rejected by verifier")

        # 5. Restore .text and re-sign idempotently (re-signing already-signed EFI must match byte-for-byte)
        resigned = sign_pe_authenticode(signed_1, key, cert_der)
        if resigned != signed_1:
            raise AuthenticodeError("Idempotent re-signing produced differing PE bytes")
        _atomic_write_bytes(efi_path, resigned)
        verify_pe_authenticode(efi_path.read_bytes(), pinned_cert_der=pinned_der)

        # 6. Verify db.esl, KEK.esl, PK.esl EFI_SIGNATURE_LIST headers
        for esl_key in ("db_esl", "kek_esl", "pk_esl"):
            esl_raw = pathlib.Path(kit_files[esl_key]).read_bytes()
            esl_info = verify_efi_signature_list(esl_raw)
            if esl_info["signature_type_guid"] != EFI_CERT_X509_GUID_STR:
                raise AuthenticodeError(f"ESL GUID mismatch in {esl_key}")

    elapsed_ms = int((time.monotonic() - t0) * 1000)
    print(
        f"WMOS_UEFI_AUTHENTICODE_SELFTEST_PASS rsa_bits={cert_info.rsa_n.bit_length()} "
        f"pe_sha256={ver_res['authenticode_sha256'][:16]} "
        f"esl_guid={EFI_CERT_X509_GUID_STR} elapsed_ms={elapsed_ms}"
    )
    return 0


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def build_arg_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        description="WMOS Pure-Python UEFI Secure Boot PE32+ Authenticode Signer & Verifier"
    )
    p.add_argument("--self-test", action="store_true", help="Run built-in PE32+ Authenticode self-test")
    p.add_argument("--sign-efi", metavar="IN_EFI", help="Input unsigned/signed EFI binary to sign")
    p.add_argument("--out", metavar="OUT_EFI", help="Output path for --sign-efi")
    p.add_argument("--sign-in-place", metavar="FILE_EFI", help="Sign EFI binary atomically in-place")
    p.add_argument("--verify-efi", metavar="FILE_EFI", help="Verify PE/COFF Authenticode PKCS#7 signature")
    p.add_argument("--cert", metavar="CERT_DER", help="Optional pinned X.509 DER/PEM cert for --verify-efi")
    p.add_argument(
        "--enroll-kit-out",
        metavar="DIR",
        help="Output directory for UEFI Secure Boot enrollment kit (wmos-uefi-db.der, PK/KEK/db.esl, README)",
    )
    p.add_argument(
        "--key-seed",
        default=DEFAULT_KEY_SEED,
        help="Deterministic RSA-2048 key derivation seed",
    )
    p.add_argument("--json", action="store_true", help="Emit JSON output for sign/verify operations")
    return p


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()

    did_work = False
    key: Optional[RsaKeyPair] = None
    cert_der: Optional[bytes] = None

    def ensure_signer_material() -> Tuple[RsaKeyPair, bytes]:
        nonlocal key, cert_der
        if key is None or cert_der is None:
            key = generate_rsa2048_keypair(args.key_seed)
            cert_der = build_uefi_x509_cert_der(key)
        return key, cert_der

    if args.sign_efi:
        if not args.out:
            parser.error("--sign-efi requires --out <out.efi>")
        k, c = ensure_signer_material()
        in_path = pathlib.Path(args.sign_efi)
        out_path = pathlib.Path(args.out)
        signed = sign_pe_authenticode(in_path.read_bytes(), k, c)
        _atomic_write_bytes(out_path, signed)
        ver = verify_pe_authenticode(signed, pinned_cert_der=c)
        if args.json:
            print(json.dumps({"action": "sign-efi", "out": str(out_path), **ver}))
        else:
            print(
                f"[wmos-authenticode] signed {out_path} ({len(signed)} bytes, "
                f"sha256={ver['authenticode_sha256'][:16]}, checksum={ver['pe_checksum']})"
            )
        did_work = True

    if args.sign_in_place:
        k, c = ensure_signer_material()
        target_path = pathlib.Path(args.sign_in_place)
        signed = sign_pe_authenticode(target_path.read_bytes(), k, c)
        _atomic_write_bytes(target_path, signed)
        ver = verify_pe_authenticode(signed, pinned_cert_der=c)
        if args.json:
            print(json.dumps({"action": "sign-in-place", "file": str(target_path), **ver}))
        else:
            print(
                f"[wmos-authenticode] signed in-place {target_path} ({len(signed)} bytes, "
                f"sha256={ver['authenticode_sha256'][:16]}, checksum={ver['pe_checksum']})"
            )
        did_work = True

    if args.enroll_kit_out:
        _, c = ensure_signer_material()
        kit_dir = pathlib.Path(args.enroll_kit_out)
        kit = write_enroll_kit(kit_dir, c)
        if args.json:
            print(json.dumps({"action": "enroll-kit", "dir": str(kit_dir), "files": kit}))
        else:
            print(f"[wmos-authenticode] emitted UEFI Secure Boot enrollment kit -> {kit_dir}")
        did_work = True

    if args.verify_efi:
        verify_path = pathlib.Path(args.verify_efi)
        pinned: Optional[bytes] = None
        if args.cert:
            pinned = load_cert_der_or_pem(pathlib.Path(args.cert).read_bytes())
        ver = verify_pe_authenticode(verify_path.read_bytes(), pinned_cert_der=pinned)
        if args.json:
            print(json.dumps({"action": "verify-efi", "file": str(verify_path), **ver}))
        else:
            print(
                f"[wmos-authenticode] VERIFIED {verify_path}: PASS "
                f"(CN={ver['signer_cn']}, sha256={ver['authenticode_sha256'][:16]}, "
                f"checksum={ver['pe_checksum']})"
            )
        did_work = True

    if not did_work:
        parser.print_help()
        return 1
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except AuthenticodeError as exc:
        print(f"[wmos-authenticode] ERROR: {exc}", file=sys.stderr)
        sys.exit(1)
