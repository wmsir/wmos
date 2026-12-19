# WMOS Security Architecture Audit, External Red-Team Scope, CVD Policy, and 7x24 Delta-OTA CVE SLA

# WMOS 安全架构审计、外部红队范围、协调漏洞披露政策与 7x24 增量 OTA 补丁 SLA

This document defines the security architecture review checklist, external red-team engagement rules, Coordinated Vulnerability Disclosure (CVD) policy, and 7x24 Emergency Delta-OTA Patch SLA for WMOS (`v46.0.0`).

本文档规定 WMOS（`v46.0.0`）的正式安全架构审查清单、外部红队渗透测试范围与规则、协调漏洞披露（CVD）政策，以及 7x24 紧急增量 OTA 补丁服务级别协议（SLA）。

Companion engineering artifacts:

- Automated security auditor and CycloneDX 1.5 SBOM exporter: [tools/wmos_redteam_audit.py](../tools/wmos_redteam_audit.py)
- Host automated parser fuzzing suite: [tools/wmos_fuzz_suite.py](../tools/wmos_fuzz_suite.py)
- Production cloud deployment stack: [deploy/docker-compose.prod.yml](../deploy/docker-compose.prod.yml), [deploy/Dockerfile.cloud-ops](../deploy/Dockerfile.cloud-ops), [deploy/nginx-cdn.conf](../deploy/nginx-cdn.conf)
- Third-party notices and legal SBOM: [docs/THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)
- Commercial GA release dossier: [docs/COMMERCIAL_RELEASE_GA.md](COMMERCIAL_RELEASE_GA.md)

---

## 1. Automated baseline and security architecture review checklist

## 1. 自动化安全基线与安全架构审查清单

Run the following commands from the repository root to reproduce the current security audit counts and generate a verified CycloneDX 1.5 SBOM:

在仓库根目录执行以下命令，可复现当前安全审计统计并导出经校验的 CycloneDX 1.5 SBOM：

```bash
python3 tools/wmos_redteam_audit.py audit --repo .
python3 tools/wmos_redteam_audit.py generate-sbom dist/wmos-sbom.cdx.json --repo .
python3 tools/wmos_redteam_audit.py --self-test
```

Measured baseline snapshot on WMOS `v46.0.0` (verified by `tools/wmos_redteam_audit.py audit --repo .`):

- Kernel `#![no_std]` Rust files scanned: `159` (`155` in `kernel/src/`, `4` in `kernel-aarch64/src/`, `131,547` lines)
- Ring-0 floating-point (`f32`/`f64`) occurrences: `0`
- Ring-0 unfinished-work markers and `unimplemented!()` stubs: `0`
- Ring-0 `unsafe` occurrences: `786` (`5.98` per kLOC)
- Privilege and CPU hardening markers: `verify_user_` (`45`), `EACCES` (`10`), `NX` (`17`), `SMEP` (`9`), `SMAP` (`18`), `KASLR` (`20`)
- Committed production secrets or private keys outside test fixtures: `0`
- Protocol parser hardening checks passing: `15/15`
- CycloneDX 1.5 SBOM components tracked: `16`

### 1.1 Boot chain, attestation, and OTA integrity / 启动链、度量证明与 OTA 完整性

| Check ID | Control (EN / ZH) | Implementation Anchor | Verification Gate |
| :--- | :--- | :--- | :--- |
| `SEC-BOOT-01` | UEFI Secure Boot PE/COFF Authenticode digest and MOK signing / UEFI 安全启动 Authenticode 摘要与 MOK 签名 | [tools/wmos_secureboot_sign.py](../tools/wmos_secureboot_sign.py), [scripts/build-images.sh](../scripts/build-images.sh) | `python3 tools/wmos_secureboot_sign.py --self-test` and CI sign/verify on `BOOTX64.EFI` |
| `SEC-BOOT-02` | TPM 2.0 TIS/CRB measured boot and 24-PCR `vtpm-sha256` Ed25519 Quote / TPM 2.0 度量启动与 Ed25519 证明引用 | [kernel/src/drivers/tpm2.rs](../kernel/src/drivers/tpm2.rs) | QEMU Stage 2 `[wmos] m3 selftest ok` TPM check |
| `SEC-BOOT-03` | A/B atomic OTA with Ed25519 signature check and 3-strike automatic rollback / A/B 原子 OTA 验签与 3 次失败自动回滚 | [kernel/src/ota/ab.rs](../kernel/src/ota/ab.rs) | `sysota stage`, `switch`, `simfail`, and rollback verified in [scripts/verify-qemu.sh](../scripts/verify-qemu.sh) |
| `SEC-BOOT-04` | Binary Delta-OTA (`WMOSDLT1`) pre-image and post-image SHA-256 verification / 增量 OTA 补丁前后镜像 SHA-256 校验 | [kernel/src/ota/delta.rs](../kernel/src/ota/delta.rs) | `inspect_delta` bounds checks and `delta_ota=ok` boot selftest |
| `SEC-BOOT-05` | Crash minidump (`WMOSDUMP1`) register and stack capture for fleet rollback signals / 崩溃转储采集与异常回滚信号 | [kernel/src/arch/crash.rs](../kernel/src/arch/crash.rs) | Cold-reboot crash dump detection in QEMU Stage 3 |

### 1.2 Ring-0 and Ring-3 privilege and memory isolation / 内核态与用户态特权及内存隔离

| Check ID | Control (EN / ZH) | Implementation Anchor | Verification Gate |
| :--- | :--- | :--- | :--- |
| `SEC-CPU-01` | 100% Rust Stable `#![no_std]` kernel with zero `f32`/`f64` and zero compiler warnings / 纯 Rust Stable 无浮点零警告内核 | [kernel/Cargo.toml](../kernel/Cargo.toml), [kernel-aarch64/Cargo.toml](../kernel-aarch64/Cargo.toml) | `tools/wmos_redteam_audit.py audit --repo .` (`f32/f64=0`) and `cargo build --release` |
| `SEC-CPU-02` | Hardware `IA32_EFER.NXE`, `CR4.SMEP`, `CR4.SMAP` (`stac`/`clac`), `UMIP`, and 28-bit `KASLR` across BSP and APs / 全核硬件执行防护与 28 位 KASLR | [kernel/src/arch/cpu.rs](../kernel/src/arch/cpu.rs), [kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs) | `init_hardening`, `init_ap_hardening`, and `NO_EXECUTE` PTE flags |
| `SEC-CPU-03` | Strict user-pointer validation and canonical range bounds on every Ring-3 syscall / 系统调用用户指针范围与写权限校验 | [kernel/src/arch/syscall.rs](../kernel/src/arch/syscall.rs) | `verify_user_range`, `verify_user_range_ex`, `verify_user_write_range` (`45` references) |
| `SEC-CPU-04` | Per-process CR3 address space, `W^X` enforcement on `SYS_MPROTECT`, and CoW `PTE_COW` write-fault guard / 进程页表隔离、`W^X` 与 CoW 写时复制保护 | [kernel/src/mem/vmm.rs](../kernel/src/mem/vmm.rs), [kernel/src/user/elf.rs](../kernel/src/user/elf.rs) | `vm_test.elf`, `fork_test.elf`, and `linux_abi_suite.elf` in CI |
| `SEC-CPU-05` | Kernel TCC capability checks returning `-EACCES (-13)` and Cgroup/Sandbox quotas / 内核 TCC 能力鉴权与沙箱资源配额 | [kernel/src/auth/keychain.rs](../kernel/src/auth/keychain.rs), [kernel/src/sandbox/mod.rs](../kernel/src/sandbox/mod.rs), [kernel/src/sandbox/cgroup.rs](../kernel/src/sandbox/cgroup.rs) | `EACCES` enforcement in `syscall.rs` and `cgroup=ok` selftest |
| `SEC-CPU-06` | Encrypted storage at rest (`WMOSFDE1` sector AEAD, Keychain ChaCha20-Poly1305, PBKDF2-HMAC-SHA256 auth) / 静态加密与多用户认证 | [kernel/src/drivers/fde.rs](../kernel/src/drivers/fde.rs), [kernel/src/auth/mod.rs](../kernel/src/auth/mod.rs), [kernel/src/auth/passkey.rs](../kernel/src/auth/passkey.rs) | Zero plaintext leak checks in `verify-qemu.sh` and `passkey=ok` selftest |

### 1.3 Untrusted protocol parser hardening matrix / 不可信协议解析器加固矩阵

Every parser handling untrusted disk, network, binary, or firmware input must enforce explicit slice and integer bounds checks and execute in-module self-tests or automated fuzz/QEMU verification.

| Protocol | Primary Audited Module | Verification Coverage |
| :--- | :--- | :--- |
| `ELF64` | [kernel/src/user/elf.rs](../kernel/src/user/elf.rs) | `kernel/src/user/fuzz.rs` (`elf::inspect_elf`), `tools/wmos_fuzz_suite.py`, QEMU Ring-3 exec |
| `PNG` | [kernel/src/gfx/png.rs](../kernel/src/gfx/png.rs) | In-module `self_test`, `kernel/src/user/fuzz.rs` (`png::decode_png`) |
| `JPEG` | [kernel/src/gfx/jpeg.rs](../kernel/src/gfx/jpeg.rs) | In-module `self_test`, `kernel/src/user/fuzz.rs` (`jpeg::decode_jpeg`) |
| `GIF` | [kernel/src/gfx/gif.rs](../kernel/src/gfx/gif.rs) | In-module `self_test`, `kernel/src/user/fuzz.rs` (`gif::decode_gif`) |
| `FAT32` | [kernel/src/fs/fat32.rs](../kernel/src/fs/fat32.rs) | `kernel/src/fs/mod.rs` (`self_test`), QEMU Stage 2/3/6 FAT32 LFN persistence |
| `ext4` | [kernel/src/fs/ext4.rs](../kernel/src/fs/ext4.rs) | QEMU Stage 2 JBD2 transactions validated with host `e2fsck -fn` |
| `exFAT` | [kernel/src/fs/exfat.rs](../kernel/src/fs/exfat.rs) | In-module `exfat_selftest`, QEMU Stage 2 `[wmos] exfat ok` |
| `TCP` | [kernel/src/net/tcp.rs](../kernel/src/net/tcp.rs) | In-module `ooo_selftest`, `kernel/src/user/fuzz.rs` (`tcp::parse_tcp_options`) |
| `IPv6` | [kernel/src/net/ipv6.rs](../kernel/src/net/ipv6.rs) | In-module `self_test` and `run_self_test`, `kernel/src/user/fuzz.rs`, QEMU `ipv6` |
| `HTTP/2` | [kernel/src/net/http2.rs](../kernel/src/net/http2.rs) | In-module `self_test` and `run_self_test`, `kernel/src/user/fuzz.rs`, `tools/wmos_fuzz_suite.py` |
| `QUIC` | [kernel/src/net/quic.rs](../kernel/src/net/quic.rs) | In-module `quic_selftest`, QEMU Stage 2 `[wmos] quic ok` |
| `WireGuard` | [kernel/src/net/wireguard.rs](../kernel/src/net/wireguard.rs) | In-module `self_test` and `run_self_test`, QEMU Stage 2 `wg selftest` |
| `X.509` | [kernel/src/crypto/x509.rs](../kernel/src/crypto/x509.rs) | `kernel/src/user/fuzz.rs` (`x509::parse_der`), `kernel/src/crypto/ca.rs` (`verify_chain`) |
| `AML` | [kernel/src/arch/acpi.rs](../kernel/src/arch/acpi.rs) (or dedicated `aml.rs`) | `ACPI_MAX_TABLE_BYTES` bounds checks, `parse_aml_byte_int`, QEMU `[wmos] acpi` |
| `DTB` | [kernel-aarch64/src/main.rs](../kernel-aarch64/src/main.rs) (or dedicated `dtb.rs`) | Bounds-checked ARM64 platform probe, `sha256::self_test`, QEMU Stage 7 `aarch64` |

### 1.4 Supply chain, secrets, and cloud edge posture / 供应链、凭据与生产云边界

| Check ID | Control (EN / ZH) | Implementation Anchor | Verification Gate |
| :--- | :--- | :--- | :--- |
| `SEC-OPS-01` | Zero committed PEM private keys, AWS credentials, or live tokens / 仓库零生产私钥与云凭据泄露 | [tools/wmos_redteam_audit.py](../tools/wmos_redteam_audit.py) | `scan_secrets()` returns `0` production leaks |
| `SEC-OPS-02` | Machine-readable CycloneDX 1.5 SBOM covering Ring-0 crates and Ring-3 binaries / 机器可读 CycloneDX 1.5 软件物料清单 | [tools/wmos_redteam_audit.py](../tools/wmos_redteam_audit.py), [docs/THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) | `generate-sbom` schema validation passes with `0` errors |
| `SEC-OPS-03` | Hardened non-root containers (`UID 10001`), read-only rootfs, `cap_drop: ALL`, `no-new-privileges`, isolated internal network / 非特权只读容器与内网隔离 | [deploy/Dockerfile.cloud-ops](../deploy/Dockerfile.cloud-ops), [deploy/docker-compose.prod.yml](../deploy/docker-compose.prod.yml) | Container `HEALTHCHECK` probes on `:8090`, `:8091`, `:8092` |
| `SEC-OPS-04` | TLS 1.3 only edge proxy, HSTS preload, per-IP rate limiting, and 15-second revocation cache TTL / 纯 TLS 1.3 边缘代理、限流与快速吊销缓存 | [deploy/nginx-cdn.conf](../deploy/nginx-cdn.conf) | `ssl_protocols TLSv1.3`, `limit_req_zone`, `/v1/revocations.json` `15s` TTL |

---

## 2. External red-team scope and rules of engagement

## 2. 外部红队渗透测试范围与交战规则

Independent external red-team engagements target the following three primary technical domains plus the cloud PKI control plane before each major commercial release.

在每次重大商业版本发布前，外部独立红队应围绕以下三大核心技术攻击面与云端 PKI 控制面开展对抗测试。

### 2.1 Ring-3 escape and privilege escalation / Ring-3 沙箱逃逸与内核提权

- **Syscall ABI boundary (`kernel/src/arch/syscall.rs`)**: Fuzz all Linux-compatible and WMOS custom syscall numbers (`0..515`) with non-canonical addresses, wrap-around `(ptr, len)` pairs straddling `USER_ADDR_CEIL`, read-only destination buffers, and concurrent thread races (`clone`/`futex`).
- **Memory isolation (`kernel/src/mem/vmm.rs`, `kernel/src/arch/cpu.rs`)**: Attempt to bypass `CR4.SMEP`, `CR4.SMAP`, `W^X` (`SYS_MPROTECT`), or `PTE_COW` write-fault handling during `fork()` to gain Ring-0 code execution or arbitrary kernel memory read/write.
- **ELF64 dynamic loader (`kernel/src/user/elf.rs`)**: Supply crafted `PT_LOAD`, `PT_INTERP`, `DT_RELA`, and `DT_SYMTAB` sections attempting to overwrite kernel mappings or bypass `SandboxPolicy` syscall quotas.
- **TCC and Cgroup confinement (`kernel/src/auth/keychain.rs`, `kernel/src/sandbox/`)**: Attempt to bypass `-EACCES (-13)` capability gates (`files`, `network`, `audio`, `usb`, `clipboard`, `gui`) or exhaust kernel heap/PMM frames from a constrained Ring-3 child.
- **Pass criteria**: Zero Ring-0 panics, zero arbitrary kernel read/write primitives, zero privilege escalations, and zero TCC or Cgroup escapes.

### 2.2 Untrusted protocol parser fuzzing / 不可信协议解析器模糊测试

- **Target set**: All 15 protocol parsers listed in Section 1.3, plus `.wapp` package headers (`kernel/src/pkg/wapp.rs`), `WMOSDLT1` delta patches (`kernel/src/ota/delta.rs`), and PE/COFF Authenticode parsing (`tools/wmos_secureboot_sign.py`).
- **Methodology**: Run structure-aware and mutation-based fuzzing for at least `10,000,000` executions per parser (combining `tools/wmos_fuzz_suite.py`, `kernel/src/user/fuzz.rs`, and host `cargo-fuzz` harnesses extracted from `#![no_std]` parser units).
- **Failure triggers**: Any slice index out-of-bounds panic, integer overflow panic, infinite decompression loop (PNG/DEFLATE, GIF/LZW, HTTP/2 HPACK), stack exhaustion, or unfreed PMM frame/heap leak exceeding `MAX_HEAP_DRIFT_BYTES` (`4096` bytes).

### 2.3 Cryptographic implementation and side-channel review / 密码学实现与侧信道评估

- **Primitive review (`kernel/src/crypto/`)**: Audit pure-Rust `#![no_std]` implementations of `ed25519.rs`, `x25519.rs`, `p256.rs`, `rsa.rs`, `chacha20.rs`, `aes_gcm.rs`, `hmac.rs`, `sha256.rs`, and `sha512.rs`.
- **Timing and cache side-channels**: Measure secret-dependent branch and cache-access leakage during Ed25519 signing, X25519 scalar multiplication, P-256 ECDSA verification, Poly1305/GCM tag comparison (`ct_eq`), and WireGuard Noise IK handshake (`kernel/src/net/wireguard.rs`).
- **Nonce, key-reuse, and entropy audit**: Inspect CSPRNG seeding in `kernel/src/crypto/mod.rs`, per-sector AAD binding in `WMOSFDE1` (`kernel/src/drivers/fde.rs`), TLS 1.3 key schedule and downgrade protection (`kernel/src/net/tls.rs`), and two-tier App Store PKI revocation checks (`tools/wmos_appstore.py`).
- **Cloud edge and MDM PKI**: Test `deploy/nginx-cdn.conf` TLS 1.3 enforcement, rate-limit bypass resistance, path traversal against `/v1/apps/` and `/ota/deltas/`, and Ed25519 policy tampering against `tools/wmos_mdm_server.py`.

### 2.4 Rules of engagement and safe harbor / 交战规则与安全港条款

- **Authorized environment**: Conduct all active fuzzing, DoS, and exploitation tests solely against dedicated staging clusters, QEMU virtual machines, or isolated bare-metal test rigs. Do not execute volumetric DoS or credential stuffing against shared production endpoints.
- **No data exfiltration**: If a vulnerability exposes staging secrets or tenant metadata, stop immediately after proving access with a minimal non-sensitive artifact and report the finding through the CVD channel.
- **Safe harbor**: FWPT.CN authorizes good-faith security research conducted within this scope and will not pursue legal action against researchers who follow Section 3.

---

## 3. Coordinated Vulnerability Disclosure (CVD) policy

## 3. 协调漏洞披露（CVD）政策

### 3.1 Reporting channel / 漏洞提交通道

- **Primary security contact**: `security@fwpt.cn`
- **Escalation and commercial licensor contact**: `admin@fwpt.cn` (see [COMMERCIAL-LICENSE.md](../COMMERCIAL-LICENSE.md))
- **Required report contents**:
  1. Affected component, exact file path, and Git commit SHA or WMOS version tag.
  2. Minimal reproducible proof of concept (PoC), input corpus, or QEMU invocation steps.
  3. Assessed severity using CVSS v3.1 base vector and realistic attack preconditions.
  4. Optional researcher name or handle for public advisory attribution.

### 3.2 Disclosure timeline and handling workflow / 披露周期与处理流程

| Milestone / 里程碑 | Target Window / 目标时限 | Deliverable / 交付物 |
| :--- | :--- | :--- |
| Initial receipt acknowledgement / 受理确认 | `<= 4 hours` (Critical/High) / `<= 24 hours` (Medium/Low) | Tracking ticket ID (`WMOS-SEC-YYYY-NNNN`) and assigned security engineer |
| Triage and CVSS v3.1 classification / 复现定级 | `<= 3 business days` | Confirmed reproducibility, affected release branches, and CVSS v3.1 score |
| Mitigation and patch development / 修复与验证 | Governed by Section 4 SLA | Root-cause fix, regression test, and 7-stage QEMU CI pass |
| Coordinated disclosure embargo / 协调保密窗口 | `90 calendar days` standard (single `14-day` OEM hardware extension if required) | Synchronized CVE publication, `WMOS-SA-YYYY-NNNN` advisory, and CycloneDX VEX update |
| Active wild exploitation (`0-day` / KEV) / 在野利用应急 | Immediate P0 escalation; advisory published alongside emergency patch | Public advisory released within `24 hours` of global Delta-OTA GA |

---

## 4. 7x24 Emergency Delta-OTA Patch SLA

## 4. 7x24 紧急增量 OTA 补丁服务级别协议

WMOS maintains a 7x24 on-call security incident response rotation for commercial enterprise and OEM fleets using the `WMOSDLT1` binary delta engine ([kernel/src/ota/delta.rs](../kernel/src/ota/delta.rs)), A/B `sysota` 3-strike rollback ([kernel/src/ota/ab.rs](../kernel/src/ota/ab.rs)), Enterprise MDM Canary controller ([tools/wmos_mdm_server.py](../tools/wmos_mdm_server.py)), and TLS 1.3 edge CDN ([deploy/nginx-cdn.conf](../deploy/nginx-cdn.conf)).

### 4.1 Severity-tiered response and patch SLAs / 漏洞分级响应与补丁 SLA

| Severity (CVSS v3.1) | Coverage | Acknowledge | Containment / Mitigation | Signed Delta-OTA Ready | Global Fleet GA |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Critical (`P0`, `9.0-10.0`)** | 7x24 on-call | `<= 1 hour` | `<= 4 hours` (MDM policy block or cert revocation) | `<= 12 hours` (7-stage CI + Ed25519 sign) | `<= 24 hours` (staged Canary -> 100%) |
| **High (`P1`, `7.0-8.9`)** | 7x24 on-call | `<= 4 hours` | `<= 24 hours` | `<= 48 hours` | `<= 72 hours` |
| **Medium (`P2`, `4.0-6.9`)** | Business hours | `<= 24 hours` | `<= 5 business days` | `<= 10 calendar days` | `<= 14 calendar days` |
| **Low (`P3`, `0.1-3.9`)** | Business hours | `<= 48 hours` | Next maintenance window | Next scheduled release | `<= 30 calendar days` |

### 4.2 End-to-end 7x24 emergency Delta-OTA runbook / 紧急增量 OTA 发布执行流程

1. **T+0 to T+4h (Immediate Containment / 紧急止血)**:
   - For compromised `.wapp` developer certificates, append the compromised developer ID to `/v1/revocations.json` in [tools/wmos_appstore.py](../tools/wmos_appstore.py). The `nginx-cdn` edge cache expires revocation lists within `15 seconds`.
   - For compromised fleet devices or emergency feature lockdown, issue an Ed25519-signed policy update via `POST /v1/mdm/revoke` or `POST /v1/mdm/command` on [tools/wmos_mdm_server.py](../tools/wmos_mdm_server.py).
2. **T+4h to T+12h (Patch Build, Hardening Audit, and Signing / 补丁构建、审计与签名)**:
   - Land the minimal root-cause patch plus a regression test reproducing the CVE.
   - Run all mandatory local and CI verification gates: dual-architecture `cargo build --release`, `scripts/build-images.sh`, 7-stage `scripts/verify-qemu.sh`, `python3 tools/wmos_fuzz_suite.py --self-test`, and `python3 tools/wmos_redteam_audit.py --self-test`.
   - Generate the `WMOSDLT1` binary delta patch against the previous GA base image, verify `old_sha256` and `new_sha256`, sign the artifact offline with the Ed25519 release key, and export an updated CycloneDX 1.5 SBOM via `python3 tools/wmos_redteam_audit.py generate-sbom`.
3. **T+12h to T+18h (Edge CDN Staging and Canary Rings / 边缘 CDN 分发与灰度发布)**:
   - Publish the signed `.delta`, `.sha256`, and `.sig` files to `/srv/wmos/ota-deltas/` behind [deploy/nginx-cdn.conf](../deploy/nginx-cdn.conf) (`/ota/deltas/`, TLS 1.3 immutable cache).
   - Advance MDM Canary rings using deterministic device bucketing (`SHA-256("WMOS-CANARY:" || device_id)[0] % 100`):
     - **Ring 1 (`5%` fleet, `2 hours` soak)**: Monitor `WMOSDUMP1` crash telemetry and `sysota confirm` success rates.
     - **Ring 2 (`25%` fleet, `4 hours` soak)**: Validate zero regressions across x86_64 UEFI/BIOS and ARM64 targets.
   - **Automatic circuit breaker**: If the `WMOSDUMP1` crash rate increases by more than `0.5%` or `sysota confirm` completion drops below `99.5%`, halt Canary promotion immediately. Unconfirmed nodes automatically revert to the last known-good slot after `3` failed boots (`boot_tries = 3` in `kernel/src/ota/ab.rs`).
4. **T+18h to T+24h (Global Fleet GA and Post-Incident RCA / 全量发布与复盘)**:
   - Promote Canary percentage to `100%` (`POST /v1/mdm/command` with `action: "canary_rollout"`, `canary_pct: 100`).
   - Publish `WMOS-SA-YYYY-NNNN` security advisory with CVE ID, affected versions, fixed version, SHA-256 digests, and CycloneDX SBOM link.
   - Deliver a blameless Root Cause Analysis (RCA) and permanent regression check encoded in `tools/wmos_redteam_audit.py` or `tools/wmos_fuzz_suite.py` within `5 business days`.
