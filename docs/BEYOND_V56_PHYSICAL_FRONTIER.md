# WMOS `v1` -> `v56.0.0` Software Architecture & Beyond-`v56` Physical Frontier

# WMOS `v1` -> `v56.0.0` 软件架构全览与超越 `v56` 的物理世界边界

This document summarizes the software architecture completed in **WMOS** from `v1` through `v56.0.0`, and draws an explicit boundary between what pure software engineering and virtualized CI can prove versus the **five non-software, external-world prerequisites** required beyond `v56.0.0`.

本文档系统总结 **WMOS** 从 `v1` 演进至 `v56.0.0` 所建成的完整软件架构，并清晰划定软件工程与虚拟化 CI 验证的终点——即迈向大规模量产商用前必须跨越的 **5 项非软件/外部物理世界门槛**。

---

## 1. Complete Software Architecture (`v1` -> `v56.0.0`)

## 1. 软件架构全栈总结（`v1` -> `v56.0.0`）

WMOS evolved from a Limine-booted `x86_64` `#![no_std]` microkernel prototype into a dual-architecture, hardware-isolated commercial operating system and cloud fleet suite.

WMOS 从早期的 Limine 引导 `x86_64` `#![no_std]` 微内核原型演进为双架构硬件隔离的商用操作系统及企业云运维套件：

| Layer / Milestone | Key Capabilities Achieved (`v1` -> `v56.0.0`) | 核心技术成果（`v1` -> `v56.0.0`） |
| :--- | :--- | :--- |
| **Dual-Arch Microkernel & Shared Core** | 100% Rust Stable `#![no_std]`, zero `f32`/`f64` in Ring 0, `#![forbid(unsafe_code)]` shared `wmos-core` crate ([wmos-core/](../wmos-core/)) across `x86_64` ([kernel/](../kernel/)) and `aarch64` ([kernel-aarch64/](../kernel-aarch64/)). | 双架构共享 `#![forbid(unsafe_code)]` 核心库 `wmos-core`，`x86_64` 与 `aarch64` 100% Rust Stable `#![no_std]` 零浮点内核。 |
| **Live ARM64 MMU & SoC HAL** | Native `aarch64` EL1/EL0 execution with live Stage-1 hardware MMU (`SCTLR_EL1.M=1`), 4-level VMSAv8-64 W^X page tables, real QEMU `0x4000_0000` FDT/DTB parsing, GICv2, and VirtIO-Blk/Net/GPU-MMIO. | 原生 ARM64 真机开启 Stage-1 硬件 MMU（`SCTLR_EL1.M=1`）、4 级 W^X 页表、实时物理 DTB 解析与 VirtIO-MMIO 驱动栈。 |
| **Scheduling, Containers & Supervision** | SMP AP pool + EEVDF scheduler + MSI-X async multi-queue I/O; `launchd`-style service supervision, `eBPF` in-kernel verification/telemetry hooks, and `OCI`-compatible container/cgroup v2 runtime. | 多核 SMP + EEVDF 调度 + MSI-X 异步多队列 I/O；`launchd` 服务托管、`eBPF` 内核观测钩子与 `OCI` 容器/Cgroup v2 沙箱。 |
| **Storage, CoW FS, zRAM & Security** | Unified 4 KiB PageCache, CoW filesystem snapshots & `ext4` JBD2/`fsck`/exFAT/FAT32 LFN, `zRAM` compressed swap/reclaim, `WMOSFDE1` ChaCha20-Poly1305 FDE, TPM 2.0 (`vtpm-sha256` + Ed25519 Quote), UEFI MOK/SBAT, Passkeys, and TCC `-EACCES`. | 统一页缓存、CoW 文件系统与 `ext4` JBD2/`fsck`/exFAT、`zRAM` 内存压缩交换、`WMOSFDE1` 块加密、TPM 2.0 度量启动、UEFI MOK/SBAT 与内核 TCC 鉴权。 |
| **Networking & Remote Graphics** | TCP SACK/OOO/RFC 5681, IPv6 SLAAC, DoH, HTTP/2, QUIC v1/HTTP3, WireGuard `wg0` (`Noise_IKpsk2`), `WebRTC` media/data transport, and `VNC/RFB` remote framebuffer streaming. | TCP 乱序重组、IPv6、DoH、HTTP/2、QUIC/HTTP3、内核 WireGuard `wg0`、`WebRTC` 传输与 `VNC/RFB` 远程桌面协议。 |
| **Graphics Compositor & Windowing** | Double-buffered 4K glass compositor with 32x32 dirty-rect tiling, Display `P3` wide-gamut color math, `Subpixel` glyph anti-aliasing, `BSP` window layout partitioning, Wayland 1.x bridge, CJK TrueType + IME, and 24-App commercial suite. | 32x32 脏矩形双缓冲合成器、Display `P3` 广色域、次像素字体抗锯齿、`BSP` 窗口平铺、Wayland 1.x 桥接、全汉字 TTF/双拼及 24 款商业应用。 |
| **On-Device AI Runtime** | Pure-integer `Q8_0` GGUF LLM inference, `INT8` Vision & RAG retrieval pipelines, and deterministic `JSON` grammar-constrained decoding inside isolated Ring-3 sandboxes. | 纯整数 `Q8_0` GGUF 大模型推理、`INT8` 视觉与本地 RAG 检索管线，以及确定性 `JSON` 文法受限解码。 |
| **12/12 Real OSS Workloads** | Automated CI QEMU serial-log certification ([tools/wmos_oss_certify.py](../tools/wmos_oss_certify.py)) expanding from the 10-target baseline (QuickJS ES2023, TinyCC C99, FFmpeg 7.1, h264bsd, minimp3, Lua 5.4.7, WMOS-SQL, Wayland 1.x, 34-Syscall Linux ABI, POSIX Job/Signal/Poll) to 12/12 real OSS workloads. | 真实 QEMU 串口日志自动化认证从 10 项基线（QuickJS/TinyCC/FFmpeg/h264bsd/minimp3/Lua/SQL/Wayland/Linux ABI/POSIX）扩展至 12/12 开源工作负载。 |
| **Enterprise Canary & Compliance Ops** | Deterministic hash-bucketed A/B canary fleet orchestration (`1% -> 10% -> 50% -> 100%` with automatic crash-gate rollback) and Ed25519 + HMAC-SHA256 reproducible SOC2/ISO27001 evidence bundling ([tools/wmos_enterprise_ops.py](../tools/wmos_enterprise_ops.py), [tools/wmos_mdm_server.py](../tools/wmos_mdm_server.py), [tools/wmos_redteam_audit.py](../tools/wmos_redteam_audit.py)). | 确定性分桶灰度发布编排（`1% -> 10% -> 50% -> 100%` 崩溃阈值自动回滚）与 Ed25519 + HMAC-SHA256 可复现 SOC2/ISO27001 合规证据包工具链。 |

---

## 2. The Unmistakable Line: 5 Non-Software / External-World Steps Beyond `v56.0.0`

## 2. 不可逾越的工程边界：`v56.0.0` 之外的 5 项非软件/外部世界步骤

Software verification in QEMU/OVMF, `rust-lld`, Python test harnesses, and GitHub Actions reaches a hard physical, legal, and institutional boundary at `v56.0.0`. Completing the remaining five steps requires physical hardware labs, corporate legal identity, paid cloud/HSM infrastructure, independent third-party firms, or multi-decade upstream C++ browser engineering rather than additional kernel or CLI code inside this repository.

在 QEMU/OVMF、交叉编译链与 GitHub Actions 自动化验证体系中，`v56.0.0` 已将纯软件能力推至边界。以下 **5 项步骤无法在纯软件仓库内伪造或替代**，必须依赖实体实验室、企业法人资质、付费生产设施、独立第三方机构与上游生态投入：

### Step 1: 5–20 Real PC / Phone Hardware Bring-up Lab
### 第 1 步：5–20 台真实 PC / 手机硬件点亮实验室

- **What exists in software**: PCI/ACPI AML probes, hardware compatibility specs ([docs/HCL.md](HCL.md)), silicon burn-in controller ([docs/SILICON_BRINGUP_LAB.md](SILICON_BRINGUP_LAB.md)), and QEMU/KVM dual-arch CI.
- **External-world gap**: Physical silicon errata, OEM UEFI/ACPI BIOS quirks, real NVMe/USB-C/Thunderbolt power sequencing, closed-source vendor Wi-Fi/GPU firmware blobs (`.ucode`, `.pnvm`, `rtw*.bin` which cannot be redistributed without OEM licensing), display panel EDID/PWM backlight tuning, and multi-day thermal/PDU hardware burn-in across 5–20 physical laptops, mini-PCs, and ARM64 handsets/SBCs.
- **软件现状 vs 现实缺口**：仓库内已具备物理体检、ACPI AML 解析与 PDU 压测控制脚本，但真实物理主板上的 BIOS 怪癖、USB-C/雷电电源时序、闭源无线网卡微码授权及 72 小时真机热老化必须通过实体 5–20 台设备实验室实测。

### Step 2: Microsoft EV CA Legal-Entity UEFI Signing
### 第 2 步：微软 EV CA 企业法人主体 UEFI 签名

- **What exists in software**: PE32+ Authenticode digest auditing, 4 KiB section W^X checks, `.sbat` metadata generation, and local MOK signing ([tools/wmos_uefi_submission.py](../tools/wmos_uefi_submission.py), [tools/wmos_secureboot_sign.py](../tools/wmos_secureboot_sign.py)).
- **External-world gap**: Purchasing an Extended Validation (EV) Code Signing certificate issued to a verified legal entity, hardware FIPS token key-generation ceremonies, and passing Microsoft Hardware Dev Center review to obtain a `Microsoft Corporation UEFI CA` signature on the first-stage `shim` so locked-down retail PCs boot out of the box without disabling Secure Boot or enrolling a manual MOK.
- **软件现状 vs 现实缺口**：本地已完成 4 KiB 页对齐/W^X 校验、SBAT 与 MOK 签名工具，但微软第三方 UEFI CA 签名要求注册企业法人身份、EV 硬件令牌及微软官方人工/系统审核流程。

### Step 3: Paid Multi-Region CDN / HSM Production Ops
### 第 3 步：付费多区域 CDN 与硬件 HSM 生产运维

- **What exists in software**: Delta-OTA (`WMOSDLT1`) packaging, edge manifest routing simulation ([tools/wmos_cloud_ops.py](../tools/wmos_cloud_ops.py)), TLS 1.3 container templates, and deterministic compliance/MDM signing tools ([tools/wmos_enterprise_ops.py](../tools/wmos_enterprise_ops.py)).
- **External-world gap**: Provisioning paid global Anycast CDN nodes (`us-west`, `eu-central`, `ap-east`), ACME/EV TLS production certificates, FIPS 140-3 Level 3 Cloud HSMs storing live offline root & online release signing keys (never present in git), real DDoS protection, billing, and 7x24 SRE on-call operations.
- **软件现状 vs 现实缺口**：仓库已提供差分打包、路由模拟与非 root TLS 容器编排，但真实生产级的全球多活 CDN 带宽、FIPS 140-3 硬件 HSM 密钥托管及 7x24 SRE 值守需要付费云基础设施与运维团队支撑。

### Step 4: Independent Third-Party Red-Team Audit Firm
### 第 4 步：独立第三方红队审计与合规鉴证机构

- **What exists in software**: Automated `#![no_std]` safety/secret/parser self-audits ([tools/wmos_redteam_audit.py](../tools/wmos_redteam_audit.py)), CVE SLA rules ([docs/SECURITY_AUDIT_AND_CVE_SLA.md](SECURITY_AUDIT_AND_CVE_SLA.md)), and cryptographic evidence bundle export/verification (`tools/wmos_enterprise_ops.py`).
- **External-world gap**: Self-audits and self-signed evidence bundles cannot satisfy external procurement or regulatory attestations. An accredited, independent security firm and licensed CPA/ISO assessor must execute adversarial penetration testing, cryptographic side-channel reviews, and formal SOC2 Type II / ISO/IEC 27001:2022 / FIPS 140-3 audits before issuing legally recognized third-party reports.
- **软件现状 vs 现实缺口**：自研红队扫描器与加密合规打包器可保证代码基线自洽，但正式的 SOC2 Type II / ISO 27001 鉴证与渗透测试报告必须由具备资质的独立第三方审计机构出具，无法自证。

### Step 5: Upstream 20M-LOC Chromium / WebKit C++ Browser Port
### 第 5 步：上游两千万行级 Chromium / WebKit C++ 浏览器移植

- **What exists in software**: Compact pure-Rust HTML/CSS/Canvas/WebGL-subset browser engine integrated with isolated Ring-3 QuickJS ES2023 and WebAssembly 1.0 MVP.
- **External-world gap**: Full parity with arbitrary modern SaaS suites (Figma, Google Docs, WebGPU, Widevine DRM, full DOM Level 4 / CSS Grid subgrid / JIT V8) requires porting upstream **Chromium (Blink + V8 + Skia + Angle)** or **WebKit** — over 20 million lines of C++20 code depending on full glibc/pthreads/IPC/ICU/HarfBuzz/GPU driver ABIs — which lies fundamentally outside a compact Rust `#![no_std]` OS codebase and requires dedicated multi-year browser-engine porting teams.
- **软件现状 vs 现实缺口**：WMOS 内置的纯 Rust 浏览器 + QuickJS + Wasm 运行时已覆盖轻量 Web 与内嵌应用，但完整支持任意现代商业富 Web 应用需要移植逾 2,000 万行 C++ 代码的上游 Chromium/WebKit 引擎及其庞大的 POSIX/GPU 运行时生态。

---

## 3. Summary Decision Matrix / 总结决策表

| Boundary Item | Software Readiness in Repo (`<= v56.0.0`) | Required Non-Software Gate |
| :--- | :--- | :--- |
| **1. Hardware Bring-up** | QEMU x86_64/ARM64 + HCL + PDU/Bring-up tools | Physical 5–20 device lab & vendor firmware licenses |
| **2. Retail Secure Boot** | PE32+ NX/W^X audit + SBAT + MOK CLI | Legal entity EV cert + Microsoft Hardware Dev Center |
| **3. Cloud & Key Custody** | Delta-OTA + MDM/Cloud Ops + Enterprise Ops CLI | Paid multi-region CDN + FIPS 140-3 HSM + 24/7 SRE |
| **4. Security & Compliance** | Red-team self-audit + SBOM + Signed `.tar.gz` bundle | Accredited external Red-Team & SOC2/ISO27001 CPA firm |
| **5. Full Desktop Browser** | Pure-Rust Web Engine + QuickJS ES2023 + Wasm 1.0 | Upstream 20M+ LOC C++ Blink/V8/WebKit port & ABI |
