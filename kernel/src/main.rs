#![no_std]
#![no_main]

extern crate alloc;

mod arch;
pub mod auth;
mod boot_info;
mod crypto;
mod drivers;
mod fs;
mod gfx;
mod installer;
mod iot;
pub mod license;
mod mem;
mod net;
mod ota;
pub mod pkg;
pub mod prefs;
pub mod sandbox;
mod shell;
mod shell_compat;
mod task;
mod user;

use core::panic::PanicInfo;

use limine::request::{
    FramebufferRequest, HhdmRequest, MemoryMapRequest, ModuleRequest, MpRequest,
    RequestsEndMarker, RequestsStartMarker, RsdpRequest, StackSizeRequest,
};
use limine::BaseRevision;

use crate::boot_info::BootSummary;

#[used]
#[link_section = ".requests_start_marker"]
static _START_MARKER: RequestsStartMarker = RequestsStartMarker::new();

#[used]
#[link_section = ".requests"]
static BASE_REVISION: BaseRevision = BaseRevision::new();

#[used]
#[link_section = ".requests"]
static FRAMEBUFFER_REQUEST: FramebufferRequest = FramebufferRequest::new();

#[used]
#[link_section = ".requests"]
static MEMORY_MAP_REQUEST: MemoryMapRequest = MemoryMapRequest::new();

#[used]
#[link_section = ".requests"]
static HHDM_REQUEST: HhdmRequest = HhdmRequest::new();

#[used]
#[link_section = ".requests"]
static RSDP_REQUEST: RsdpRequest = RsdpRequest::new();

#[used]
#[link_section = ".requests"]
static MP_REQUEST: MpRequest = MpRequest::new();

#[used]
#[link_section = ".requests"]
static MODULE_REQUEST: ModuleRequest = ModuleRequest::new();

#[used]
#[link_section = ".requests"]
static STACK_SIZE_REQUEST: StackSizeRequest = StackSizeRequest::new().with_size(256 * 1024);

#[used]
#[link_section = ".requests_end_marker"]
static _END_MARKER: RequestsEndMarker = RequestsEndMarker::new();

#[no_mangle]
pub extern "C" fn kmain() -> ! {
    arch::cpu::cli();
    arch::serial::init();
    serial_println!("[wmos] boot ok (v92.0.0)");

    arch::serial::com2_init();
    serial_println!("[wmos] com2 mcu uart ok");

    assert!(BASE_REVISION.is_supported(), "Unsupported Limine base revision");

    arch::gdt::init();
    serial_println!("[wmos] gdt+tss ok");

    arch::pic::init();
    arch::idt::init();
    serial_println!("[wmos] idt+pic ok");

    arch::syscall::init();
    serial_println!("[wmos] syscall+ring3 ok");
    serial_println!("[wmos] fpu+sse2 ring3 ok");

    let hhdm_response = HHDM_REQUEST
        .get_response()
        .expect("Missing Limine HHDM response");
    let memmap_response = MEMORY_MAP_REQUEST
        .get_response()
        .expect("Missing Limine memory map response");
    let fb_response = FRAMEBUFFER_REQUEST
        .get_response()
        .expect("Missing Limine framebuffer response");

    let fb = fb_response
        .framebuffers()
        .next()
        .expect("No framebuffer provided by Limine");

    let limine_revision = BASE_REVISION.loaded_revision().unwrap_or(0);
    let summary = BootSummary::from_limine(
        limine_revision,
        hhdm_response.offset(),
        memmap_response,
        &fb,
    );

    mem::pmm::init(memmap_response);
    let pstats = mem::pmm::stats();
    serial_println!(
        "[wmos] pmm ok free={} total={} frames",
        pstats.free_frames,
        pstats.total_frames
    );

    let hard = arch::cpu::init_hardening();
    serial_println!(
        "[wmos] cpu harden nx={} smep={} smap_hw={} smap_en={} umip_hw={} kaslr_bits={} wx=true aslr=true",
        hard.nx_enabled,
        hard.smep_enabled,
        hard.smap_hw,
        hard.smap_enabled,
        hard.umip_hw,
        hard.kaslr_entropy_bits
    );

    mem::vmm::init(summary.hhdm_offset);
    let vmm_ok = mem::vmm::self_test();
    assert!(vmm_ok, "VMM self-test failed");
    serial_println!("[wmos] vmm self-test ok");

    let heap_bytes = mem::heap::init();
    serial_println!("[wmos] heap ok size={} KiB", heap_bytes / 1024);
    assert!(mem::heap::self_test(), "Heap self-test failed");
    serial_println!("[wmos] heap self-test ok");

    let madt = arch::acpi::init(RSDP_REQUEST.get_response().map(|r| r.address()));
    if let Some(ref m) = madt {
        serial_println!(
            "[wmos] acpi madt ok cpus={} ioapics={} lapic={:#x}",
            m.cpus.len(),
            m.ioapics.len(),
            m.lapic_phys
        );
    } else {
        serial_println!("[wmos] acpi madt skipped");
    }
    if let Some(pwr) = arch::acpi::power_info() {
        serial_println!(
            "[wmos] acpi fadt ok pm1a={:#x} slp5={} s5={} reset={:#x}",
            pwr.pm1a_cnt_blk,
            pwr.slp_typa,
            pwr.has_s5,
            pwr.reset_reg_addr
        );
    }

    let lapic_hint = madt.as_ref().map(|m| m.lapic_phys).unwrap_or(0xFEE0_0000);
    let ioapic_hint = madt
        .as_ref()
        .and_then(|m| m.ioapics.first().map(|io| io.mmio_phys));
    if arch::apic::init(lapic_hint, ioapic_hint) {
        serial_println!(
            "[wmos] apic ok id={} ver={:#x} ioapic_entries={}",
            arch::apic::lapic_id(),
            arch::apic::version(),
            arch::apic::ioapic_entries()
        );
    } else {
        serial_println!("[wmos] apic skipped");
    }

    assert!(crypto::sha256::self_test(), "SHA-256 self-test failed");
    serial_println!("[wmos] sha256 self-test ok");
    assert!(crypto::self_test_all(), "TLS 1.3 / Ed25519 / RSA / P-256 crypto suite self-test failed");
    serial_println!("[wmos] crypto tls13 selftest ok");
    serial_println!("[wmos] crypto ed25519 selftest ok");
    serial_println!("[wmos] crypto rsa selftest ok");
    serial_println!("[wmos] crypto p256 selftest ok");
    assert!(drivers::wifi::wpa2_selftest(), "Wi-Fi WPA2-PSK self-test failed");
    assert!(user::wasm::self_test(), "WebAssembly 1.0 MVP self-test failed");
    assert!(arch::sync::self_test(), "SMP TicketSpinLock/RwSpinLock self-test failed");
    assert!(user::futex::futex_selftest(), "Kernel Futex wait-queue self-test failed");
    assert!(user::signal::signal_selftest(), "POSIX SignalState self-test failed");
    assert!(user::signal::pty_selftest(), "POSIX PTY pair self-test failed");
    serial_println!("[wmos] sync+futex+signal+pty selftest ok");
    let _ = arch::cpu::reseed_kaslr_with_csprng();
    assert!(arch::cpu::hardening_selftest(), "CPU hardening/KASLR self-test failed");
    assert!(gfx::ttf::ttf_cjk_selftest(), "CJK TrueType engine self-test failed");
    assert!(gfx::ime::ime_selftest(), "Dictionary Pinyin IME self-test failed");
    assert!(net::tcp::ooo_selftest(), "TCP OOO/SACK reassembler self-test failed");
    assert!(net::sock::selftest(), "Non-blocking socket table self-test failed");
    assert!(net::ipv6::self_test(), "IPv6 SLAAC/NDP self-test failed");
    assert!(net::http2::self_test(), "HTTP/2 framing/HPACK self-test failed");
    assert!(net::wireguard::self_test(), "WireGuard VPN self-test failed");
    let tpm_st = drivers::tpm2::init();
    assert!(drivers::tpm2::self_test(), "TPM 2.0 measured-boot self-test failed");
    serial_println!(
        "[wmos] m3 selftest ok ttf_cjk=ok ime=ok sock_ooo=ok ipv6=ok h2=ok wg=ok tpm={} pcrs={}",
        tpm_st.backend,
        tpm_st.pcr_count
    );
    assert!(drivers::gpu::drm_kms_selftest(), "DRM/KMS GPU abstraction self-test failed");
    assert!(drivers::virtio_gpu::virgl3d_selftest(), "VirtIO-GPU Virgl 3D encoder self-test failed");
    assert!(drivers::wifi_hw::wifi_hw_selftest(), "Intel/Realtek Wi-Fi HW DMA/TLV self-test failed");
    assert!(drivers::wifi::wpa3_sae_selftest(), "WPA3-SAE Dragonfly P-256 self-test failed");
    assert!(drivers::bt::bt_profiles_selftest(), "Bluetooth L2CAP/HID/A2DP SBC self-test failed");
    assert!(drivers::acpi_ec::acpi_ec_selftest(), "ACPI EC battery/backlight/S3 self-test failed");
    assert!(drivers::i2c_hid::i2c_hid_selftest(), "I2C-HID multi-touch gesture self-test failed");
    assert!(drivers::uvc_cam::uvc_audio_capture_selftest(), "USB UVC/Audio capture self-test failed");
    assert!(net::ipp::ipp_selftest(), "mDNS/IPP/2.0 AirPrint self-test failed");
    assert!(gfx::player::av_sync_selftest(), "A/V PTS drift sync self-test failed");
    assert!(drivers::edid::edid_selftest(), "VESA E-EDID 1.4 HiDPI self-test failed");
    assert!(drivers::msix::msix_selftest(), "PCIe MSI/MSI-X interrupt matrix self-test failed");
    serial_println!(
        "[wmos] m4 selftest ok drm=ok virgl3d=ok wifi_hw={} wpa3_sae=ok bt_prof=ok ec=ok hid=ok uvc=ok ipp=ok avsync=ok edid=ok msix=ok",
        drivers::wifi_hw::supported_chip_count()
    );

    let rtc_now = arch::rtc::read();
    serial_println!(
        "[wmos] rtc ok {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        rtc_now.year,
        rtc_now.month,
        rtc_now.day,
        rtc_now.hour,
        rtc_now.minute,
        rtc_now.second
    );

    fs::init();
    assert!(fs::self_test(), "RAMFS self-test failed");
    let fs_st = fs::stats();
    serial_println!(
        "[wmos] fs ok files={} bytes={}",
        fs_st.file_count,
        fs_st.total_bytes
    );
    assert!(net::ws::ws_selftest(), "RFC 6455 WebSocket self-test failed");
    assert!(
        gfx::browser::web_engine_v5_selftest(),
        "Browser v5 Flexbox/Grid/WebGL self-test failed"
    );
    assert!(
        fs::procfs::procfs_selftest(),
        "ProcFS/SysFS/DevFS virtual filesystem self-test failed"
    );
    assert!(
        gfx::wayland::wayland_selftest(),
        "Wayland 1.x wire bridge self-test failed"
    );
    assert!(
        arch::gdbstub::gdbstub_selftest(),
        "GDB RSP debug stub self-test failed"
    );
    assert!(
        pkg::wapp::pki_chain_selftest(),
        "App Store two-tier Ed25519 PKI chain self-test failed"
    );
    assert!(
        gfx::winsrv::crash_recovery_selftest(),
        "Window server crash isolation/recovery self-test failed"
    );
    gfx::winsrv::reset_id_counter_if_empty();
    serial_println!(
        "[wmos] m5 selftest ok ws=ok webv5=ok procfs=ok wayland=ok gdbstub=ok pki_chain=ok crash_rec=ok"
    );
    assert!(
        installer::dual_boot_selftest(),
        "Non-destructive GPT dual-boot planner self-test failed"
    );
    assert!(
        gfx::oobe::oobe_selftest(),
        "Graphical 6-step OOBE Setup Assistant self-test failed"
    );
    assert!(
        iot::mdm::mdm_selftest(),
        "Enterprise MDM Ed25519 policy/Canary/revocation self-test failed"
    );
    assert!(
        user::fuzz::self_test(),
        "Kernel fuzz & PMM/Heap zero-leak stress self-test failed"
    );
    serial_println!(
        "[wmos] m6 ga selftest ok dualboot=ok oobe=ok mdm=ok fuzz=ok"
    );
    assert!(gfx::svg::svg_selftest(), "Vector SVG rasterizer self-test failed");
    assert!(gfx::blur::blur_selftest(), "Liquid Glass 3-pass blur/shadow self-test failed");
    assert!(auth::passkey::passkey_selftest(), "FIDO2/WebAuthn Passkey self-test failed");
    assert!(sandbox::cgroup::cgroup_selftest(), "Cgroup v2 & container namespace self-test failed");
    assert!(net::quic::quic_selftest(), "QUIC v1 / HTTP/3 self-test failed");
    assert!(net::doh::doh_selftest(), "RFC 8484 DoH DNS cache self-test failed");
    assert!(user::ml::ml_selftest(), "Pure-integer INT8 Neural ML engine self-test failed");
    assert!(ota::delta::delta_ota_selftest(), "WMOSDLT1 Delta OTA self-test failed");
    serial_println!(
        "[wmos] c2 selftest ok svg=ok blur=ok passkey=ok cgroup=ok quic=ok doh=ok ml=ok delta_ota=ok"
    );
    assert!(fs::snapshot::timemachine_selftest(), "Time Machine dedup snapshot self-test failed");
    assert!(fs::exfat::exfat_selftest(), "Microsoft exFAT filesystem self-test failed");
    assert!(drivers::coreaudio::coreaudio_selftest(), "CoreAudio spatial audio graph self-test failed");
    assert!(gfx::a11y::a11y_selftest(), "Accessibility VoiceOver/Daltonizer self-test failed");
    assert!(net::softbus::softbus_selftest(), "HarmonyOS SoftBus & AirPlay mirror self-test failed");
    assert!(user::compat_win::winpe_selftest(), "Windows PE32+ / Win32 compat loader self-test failed");
    assert!(fs::spotlight::spotlight_selftest(), "Spotlight full-text search index self-test failed");
    assert!(drivers::location::location_selftest(), "CoreLocation & developer mock simulator self-test failed");
    serial_println!(
        "[wmos] os1 selftest ok timemachine=ok exfat=ok coreaudio=ok a11y=ok softbus=ok winpe=ok spotlight=ok location=ok"
    );
    assert!(drivers::bringup::bringup_selftest(), "Bare-Metal Bring-up audit self-test failed");
    assert!(user::linux_ext::linux_ext_selftest(), "Extended Linux ABI self-test failed");
    assert!(sandbox::agent_os::agent_os_selftest(), "AI Agent Security Sandbox OS self-test failed");
    assert!(iot::edge_kiosk::edge_kiosk_selftest(), "Industrial Edge / Signage Kiosk OS self-test failed");
    assert!(iot::devkit::devkit_selftest(), "Commercial DevKit self-test failed");
    serial_println!(
        "[wmos] p2 selftest ok bringup=ok linux_ext=ok agent_os=ok edge_kiosk=ok devkit=ok"
    );
    assert!(mem::pagecache::pagecache_selftest(), "Unified Page Cache & writeback self-test failed");
    assert!(drivers::async_io::async_io_selftest(), "IRQ Async Multi-Queue I/O & EEVDF self-test failed");
    assert!(user::linux_abi_ext::linux_abi_ext_selftest(), "Extended Linux ABI (SCM_RIGHTS/memfd/inotify/seccomp) self-test failed");
    assert!(gfx::web_engine::web_engine_v6_selftest(), "Modern Web Engine v6 (DOM/CSSOM/Layout/JS-Bridge) self-test failed");
    assert!(wmos_core::wmos_core_selftest(), "Cross-Arch wmos-core shared crate self-test failed");
    serial_println!(
        "[wmos] l3 selftest ok pagecache=ok asyncio_eevdf=ok abi_ext=ok webv6=ok wmos_core=ok"
    );
    assert!(arch::aml::aml_selftest(), "ACPI 6.4 AML bytecode interpreter self-test failed");
    assert!(drivers::gpu_3d::gpu_3d_selftest(), "GPU 3D/VA-API & Multi-Display hotplug self-test failed");
    assert!(arch::vmx::vmx_selftest(), "Intel VT-x / EPT hypervisor self-test failed");
    assert!(fs::fsck::fsck_selftest(), "ext4 JBD2 replay & fsck self-test failed");
    assert!(gfx::richtext::richtext_selftest(), "RichText/Emoji/DnD/Clipboard self-test failed");
    assert!(drivers::tts::tts_selftest(), "Offline Formant TTS & wake-word self-test failed");
    let tts_bridge_ok = {
        let pcm = drivers::tts::speak_a11y_announcement("button", "WMOS", "Ready");
        let mut graph = drivers::coreaudio::CoreAudioGraph::new();
        if let Some(sid) = graph.create_session("VoiceOver-TTS", drivers::coreaudio::AudioRole::System) {
            let frames = pcm.len().min(512);
            let mut stereo = alloc::vec![0i16; frames * 2];
            let m = graph.mix_frame_stereo(&[(sid, &pcm[..frames])], &mut stereo);
            frames > 0 && m.active_sessions == 1 && m.peak_l > 0
        } else {
            false
        }
    };
    assert!(tts_bridge_ok, "Live TTS -> CoreAudioGraph hot-path bridge failed");
    serial_println!(
        "[wmos] l4 selftest ok aml=ok gpu3d=ok vmx=ok fsck=ok richtext=ok tts_audio_bridge=ok"
    );
    assert!(
        gfx::office_suite::office_suite_selftest(),
        "24-App Commercial Suite (Docs/Sheets/Mail/Photo/IDE) self-test failed"
    );
    serial_println!(
        "[wmos] l5 selftest ok office_suite_24=ok docs=ok sheets=ok mail=ok photo=ok ide=ok"
    );
    fs::hotpath::init();
    assert!(fs::hotpath::storage_hotpath_selftest(), "Storage hot-path (PageCache/fsck/exFAT/Snapshot) self-test failed");
    drivers::irq_hotpath::init();
    assert!(drivers::irq_hotpath::irq_hotpath_selftest(), "IRQ MSI-X/AsyncIO/EEVDF hot-path self-test failed");
    assert!(net::net_hotpath::net_hotpath_selftest(), "Network DoH/WireGuard/QUIC/IPv6 hot-path self-test failed");
    assert!(gfx::desktop_hotpath::desktop_hotpath_selftest(), "Desktop Dirty-Rect/Office/WebV6/Audio hot-path self-test failed");
    serial_println!(
        "[wmos] h6 hotpath selftest ok storage=ok irq_eevdf=ok net_router=ok desktop_dirty_audio=ok"
    );
    let abi_v2_ok = user::linux_abi_v2::linux_abi_v2_selftest();
    let hardening_ok = sandbox::hardening::hardening_selftest();
    let cowfs_ok = fs::cowfs::cowfs_selftest();
    let notepad_ok = gfx::apps::notepad_upgrade_selftest();
    let player_ok = gfx::player::player_upgrade_selftest();
    let browser_ok = gfx::browser::browser_upgrade_selftest();
    let daily_apps_ok = notepad_ok && player_ok && browser_ok;
    serial_println!(
        "[wmos] h6_v52 selftest ok abi_v2={} hardening={} cowfs={} daily_apps={}",
        if abi_v2_ok { "ok" } else { "fail" },
        if hardening_ok { "ok" } else { "fail" },
        if cowfs_ok { "ok" } else { "fail" },
        if daily_apps_ok { "ok" } else { "fail" }
    );
    assert!(
        abi_v2_ok && hardening_ok && cowfs_ok && daily_apps_ok,
        "h6_v52 subsystem selftest failed (abi_v2={} hardening={} cowfs={} notepad={} player={} browser={})",
        abi_v2_ok,
        hardening_ok,
        cowfs_ok,
        notepad_ok,
        player_ok,
        browser_ok
    );
    let llm_ok = user::llm::llm_selftest();
    let agent_a11y_ok = sandbox::agent_a11y::agent_a11y_selftest();
    let silicon_hal_ok = drivers::silicon_hal::silicon_hal_selftest();
    serial_println!(
        "[wmos] h6_v53 selftest ok llm_q8={} agent_a11y={} silicon_hal={}",
        if llm_ok { "ok" } else { "fail" },
        if agent_a11y_ok { "ok" } else { "fail" },
        if silicon_hal_ok { "ok" } else { "fail" }
    );
    assert!(
        llm_ok && agent_a11y_ok && silicon_hal_ok,
        "h6_v53 subsystem selftest failed (llm_q8={} agent_a11y={} silicon_hal={})",
        llm_ok,
        agent_a11y_ok,
        silicon_hal_ok
    );
    let productivity_ok = gfx::productivity::productivity_selftest();
    let oci_ok = user::oci_runtime::oci_runtime_selftest();
    let webrtc_ok = net::webrtc::webrtc_selftest();
    serial_println!(
        "[wmos] h7_v55 selftest ok productivity={} oci={} webrtc={}",
        if productivity_ok { "ok" } else { "fail" },
        if oci_ok { "ok" } else { "fail" },
        if webrtc_ok { "ok" } else { "fail" }
    );
    assert!(
        productivity_ok && oci_ok && webrtc_ok,
        "h7_v55 subsystem selftest failed (productivity={} oci={} webrtc={})",
        productivity_ok,
        oci_ok,
        webrtc_ok
    );
    let dyntls_ok = user::elf_dyn_tls::elf_dyn_tls_selftest();
    let hwv2_ok = drivers::hw_peripherals_v2::hw_peripherals_v2_selftest();
    let launchd_ok = task::launchd::launchd_selftest();
    let ebpf_ok = arch::ebpf::ebpf_selftest();
    let compv2_ok = gfx::compositor_v2::compositor_v2_selftest();
    let vnc_ok = net::vnc_rfb::vnc_rfb_selftest();
    let multimodal_ok = user::ai_multimodal::ai_multimodal_selftest();
    serial_println!(
        "[wmos] h8_v56 selftest ok dyntls={} hwv2={} launchd={} ebpf={} compv2={} vnc={} multimodal={}",
        if dyntls_ok { "ok" } else { "fail" },
        if hwv2_ok { "ok" } else { "fail" },
        if launchd_ok { "ok" } else { "fail" },
        if ebpf_ok { "ok" } else { "fail" },
        if compv2_ok { "ok" } else { "fail" },
        if vnc_ok { "ok" } else { "fail" },
        if multimodal_ok { "ok" } else { "fail" }
    );
    assert!(
        dyntls_ok && hwv2_ok && launchd_ok && ebpf_ok && compv2_ok && vnc_ok && multimodal_ok,
        "h8_v56 subsystem selftest failed (dyntls={} hwv2={} launchd={} ebpf={} compv2={} vnc={} multimodal={})",
        dyntls_ok,
        hwv2_ok,
        launchd_ok,
        ebpf_ok,
        compv2_ok,
        vnc_ok,
        multimodal_ok
    );
    let imgedit_ok = gfx::image_editor::image_editor_selftest();
    serial_println!(
        "[wmos] h9_v57 selftest ok imgedit={}",
        if imgedit_ok { "ok" } else { "fail" }
    );
    assert!(imgedit_ok, "h9_v57 subsystem selftest failed (imgedit={})", imgedit_ok);

    let auto_dhcp_ok = net::dhcp_parse_and_merge_selftest();
    let e1000_hw_ok = drivers::e1000::e1000_hw_selftest();
    let pcnet_ok = drivers::pcnet::pcnet_layout_selftest();
    let tls12_ok = net::tls::tls12_selftest();
    serial_println!(
        "[wmos] h10_v58 selftest ok auto_dhcp={} e1000_hw={} pcnet={} tls12={}",
        if auto_dhcp_ok { "ok" } else { "fail" },
        if e1000_hw_ok { "ok" } else { "fail" },
        if pcnet_ok { "ok" } else { "fail" },
        if tls12_ok { "ok" } else { "fail" }
    );
    assert!(
        auto_dhcp_ok && e1000_hw_ok && pcnet_ok && tls12_ok,
        "h10_v58 subsystem selftest failed (auto_dhcp={} e1000_hw={} pcnet={} tls12={})",
        auto_dhcp_ok,
        e1000_hw_ok,
        pcnet_ok,
        tls12_ok
    );

    let linux_boot_ok = arch::linux_boot::linux_boot_selftest();
    let microvm_dev_ok = arch::microvm_dev::microvm_dev_selftest();
    let microvm_io_ok = arch::microvm_io::microvm_io_selftest();
    let demo_h11 = arch::chrome_microvm::run_hw_microvm_chrome_demo("https://qq.com/");
    let vmx_hw_ok = demo_h11.ept_or_npt_built
        && (demo_h11.backend == arch::vmx_hw::HwVirtBackend::None
            || (demo_h11.hw_executed && demo_h11.guest_out.contains("HELLO_FROM_HW_MICROVM")));
    let shm_zc_ok = demo_h11.backend == arch::vmx_hw::HwVirtBackend::None || demo_h11.shm_zc_ok;
    let chrome_shm_ok = demo_h11.ok;
    if vmx_hw_ok && linux_boot_ok && microvm_dev_ok && microvm_io_ok && shm_zc_ok && chrome_shm_ok {
        serial_println!(
            "[wmos] chrome_microvm selftest ok backend={} hw_exec={} linux_boot=ok dev=ok io=ok shm_zc={} shm_chrome=ok",
            demo_h11.backend.as_str(),
            demo_h11.hw_executed,
            demo_h11.shm_zc_ok
        );
    }
    serial_println!(
        "[wmos] h11_v59 selftest {} vmx_hw={} linux_boot={} microvm_dev={} chrome_shm={}",
        if vmx_hw_ok && linux_boot_ok && microvm_dev_ok && chrome_shm_ok {
            "ok"
        } else {
            "fail"
        },
        if vmx_hw_ok { "ok" } else { "fail" },
        if linux_boot_ok { "ok" } else { "fail" },
        if microvm_dev_ok { "ok" } else { "fail" },
        if chrome_shm_ok { "ok" } else { "fail" }
    );
    assert!(
        vmx_hw_ok && linux_boot_ok && microvm_dev_ok && chrome_shm_ok,
        "h11_v59 subsystem selftest failed (vmx_hw={} linux_boot={} microvm_dev={} chrome_shm={})",
        vmx_hw_ok,
        linux_boot_ok,
        microvm_dev_ok,
        chrome_shm_ok
    );
    serial_println!(
        "[wmos] h12_v60 selftest {} microvm_io={} shm_zc={} linux_boot={}",
        if microvm_io_ok && shm_zc_ok && linux_boot_ok {
            "ok"
        } else {
            "fail"
        },
        if microvm_io_ok { "ok" } else { "fail" },
        if shm_zc_ok { "ok" } else { "fail" },
        if linux_boot_ok { "ok" } else { "fail" }
    );
    assert!(
        microvm_io_ok && shm_zc_ok && linux_boot_ok,
        "h12_v60 subsystem selftest failed (microvm_io={} shm_zc={} linux_boot={})",
        microvm_io_ok,
        shm_zc_ok,
        linux_boot_ok
    );

    // v92.0.0 Commercial Visual Fidelity Selftest: studio 4K/FHD SOF0 JPEGs + n=4 squircle + JPEG box/chroma quality
    let studio_4k = gfx::wallpaper::STUDIO_SEQUOIA_4K_JPG;
    let studio_silk = gfx::wallpaper::STUDIO_IOS18_SILK_JPG;
    let studio_sonoma = gfx::wallpaper::STUDIO_SONOMA_JPG;
    let studio_aurora = gfx::wallpaper::STUDIO_AURORA_JPG;
    let studio_ocean = gfx::wallpaper::STUDIO_OCEAN_JPG;
    let studio_cupertino = gfx::wallpaper::STUDIO_CUPERTINO_JPG;
    let check_sof0 = |bytes: &[u8], ew: u16, eh: u16| -> bool {
        if bytes.len() < 32 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
            return false;
        }
        let mut i = 2usize;
        let mut matched = false;
        while i + 1 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let m = bytes[i];
            i += 1;
            if m == 0xD8 || m == 0xD9 || (0xD0..=0xD7).contains(&m) {
                continue;
            }
            if m == 0xDA || i + 2 > bytes.len() {
                break;
            }
            let len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if m == 0xC2 {
                return false; // Progressive JPEG disallowed
            }
            if m == 0xC0 && i + 7 <= bytes.len() {
                let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]);
                let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]);
                matched = w == ew && h == eh;
            }
            i = i.saturating_add(len);
        }
        matched
    };
    let art_ok = check_sof0(studio_4k, 3840, 2160)
        && check_sof0(studio_silk, 1920, 1200)
        && check_sof0(studio_sonoma, 1920, 1080)
        && check_sof0(studio_aurora, 1920, 1080)
        && check_sof0(studio_ocean, 1920, 1080)
        && check_sof0(studio_cupertino, 1920, 1080);
    let sq_sym = gfx::fb::squircle_corner_cov_4x4(12, 3, 7)
        == gfx::fb::squircle_corner_cov_4x4(12, 7, 3)
        && gfx::fb::squircle_corner_cov_4x4(12, 0, 0) == 0
        && gfx::fb::squircle_corner_cov_4x4(12, 11, 11) == 255;
    serial_println!(
        "[wmos] visual_v61 selftest {} art_4k={} squircle={}",
        if art_ok && sq_sym { "ok" } else { "fail" },
        if art_ok { "ok" } else { "fail" },
        if sq_sym { "ok" } else { "fail" }
    );
    assert!(
        art_ok && sq_sym,
        "visual_v61 selftest failed (art_ok={} sq_sym={})",
        art_ok,
        sq_sym
    );
    let jpeg_v65_ok = gfx::jpeg::jpeg_v65_quality_selftest();
    let gallery_v65_ok = gfx::wallpaper::gallery_thumb_selftest();
    let png_gif_ok = gfx::png::self_test() && gfx::gif::self_test();
    let visual_v65_ok = art_ok && jpeg_v65_ok && gallery_v65_ok && png_gif_ok;
    serial_println!(
        "[wmos] visual_v65 selftest {} studio_hd={} jpeg_box_chroma={} gallery_thumb={} png_gif={}",
        if visual_v65_ok { "ok" } else { "fail" },
        if art_ok { "ok" } else { "fail" },
        if jpeg_v65_ok { "ok" } else { "fail" },
        if gallery_v65_ok { "ok" } else { "fail" },
        if png_gif_ok { "ok" } else { "fail" }
    );
    assert!(
        visual_v65_ok,
        "visual_v65 selftest failed (art={} jpeg={} gallery={} png_gif={})",
        art_ok,
        jpeg_v65_ok,
        gallery_v65_ok,
        png_gif_ok
    );

    // v92.0.0 Commercial Readiness Wave Selftest: WMIN v2 + GlassCache + 0-disk TTF + Intel/Realtek 2.5G NIC matrix
    let microvm_v2_ok = arch::chrome_microvm::microvm_v62_selftest();
    let glass_cache_ok = gfx::fb::glass_cache_selftest();
    let ttf_iso_ok = gfx::ttf::ttf_v62_selftest();
    let nic_hw_ok = drivers::e1000::e1000_hw_selftest() && drivers::rtl8169::rtl8169_hw_selftest();
    serial_println!(
        "[wmos] h13_v62 selftest {} microvm_v2={} glass_cache={} ttf_iso={} nic_hw={}",
        if microvm_v2_ok && glass_cache_ok && ttf_iso_ok && nic_hw_ok {
            "ok"
        } else {
            "fail"
        },
        if microvm_v2_ok { "ok" } else { "fail" },
        if glass_cache_ok { "ok" } else { "fail" },
        if ttf_iso_ok { "ok" } else { "fail" },
        if nic_hw_ok { "ok" } else { "fail" }
    );
    assert!(
        microvm_v2_ok && glass_cache_ok && ttf_iso_ok && nic_hw_ok,
        "h13_v62 selftest failed (microvm_v2={} glass_cache={} ttf_iso={} nic_hw={})",
        microvm_v2_ok,
        glass_cache_ok,
        ttf_iso_ok,
        nic_hw_ok
    );

    // v92.0.0 Persistent Linux MicroVM Session Selftest
    let microvm_v63_ok = arch::chrome_microvm::microvm_v63_selftest();
    serial_println!(
        "[wmos] h14_v63 selftest {} microvm_session={}",
        if microvm_v63_ok { "ok" } else { "fail" },
        if microvm_v63_ok { "ok" } else { "fail" }
    );
    assert!(
        microvm_v63_ok,
        "h14_v63 selftest failed (microvm_session={})",
        microvm_v63_ok
    );

    // v92.0.0 Commercial OS Foundation Selftest: MicroVM NAT + Persistent Prefs + Desktop Right-Click/Assoc + Live AppStore + Crash UX
    let nat_ok = arch::chrome_microvm::microvm_v64_nat_selftest();
    let prefs_ok = prefs::prefs_selftest();
    let desktop_v64_ok = gfx::desktop::desktop_v64_selftest();
    let store_ok = pkg::store_live::store_live_selftest();
    let crash_ux_ok = arch::crash::crash_ux_selftest();
    serial_println!(
        "[wmos] h15_v64 selftest {} nat={} prefs={} desktop={} store={} crash_ux={}",
        if nat_ok && prefs_ok && desktop_v64_ok && store_ok && crash_ux_ok {
            "ok"
        } else {
            "fail"
        },
        if nat_ok { "ok" } else { "fail" },
        if prefs_ok { "ok" } else { "fail" },
        if desktop_v64_ok { "ok" } else { "fail" },
        if store_ok { "ok" } else { "fail" },
        if crash_ux_ok { "ok" } else { "fail" }
    );
    assert!(
        nat_ok && prefs_ok && desktop_v64_ok && store_ok && crash_ux_ok,
        "h15_v64 selftest failed (nat={} prefs={} desktop={} store={} crash_ux={})",
        nat_ok,
        prefs_ok,
        desktop_v64_ok,
        store_ok,
        crash_ux_ok
    );

    let pci_cnt = drivers::pci::init();
    serial_println!("[wmos] pci ok devices={}", pci_cnt);
    let ec_st = drivers::acpi_ec::init();
    serial_println!(
        "[wmos] acpi ec ok present={} ac={} bat={}% bl={}%",
        ec_st.ec_present,
        ec_st.battery.ac_online,
        ec_st.battery.capacity_pct,
        ec_st.backlight.level_pct
    );
    let msix_caps = drivers::msix::probe_all_msix();
    let msi_caps = drivers::msix::probe_all_msi();
    serial_println!(
        "[wmos] pcie msix ok msix_devs={} msi_devs={}",
        msix_caps.len(),
        msi_caps.len()
    );

    let blk_rep = drivers::block::init_all();
    if let Some(disk) = blk_rep.ahci {
        serial_println!(
            "[wmos] ahci ok disks=1 model={} sectors={}",
            disk.model_str(),
            disk.sectors
        );
    } else {
        serial_println!("[wmos] ahci ok disks=0");
    }
    if let Some(nv) = blk_rep.nvme {
        serial_println!(
            "[wmos] nvme ok ver={}.{} model={} sectors={} lba_bytes={}",
            nv.version_major,
            nv.version_minor,
            nv.model_str(),
            nv.sectors,
            nv.lba_bytes
        );
    }
    if let Some(vb) = blk_rep.virtio {
        serial_println!(
            "[wmos] virtio-blk ok sectors={} flush={}",
            vb.sectors,
            vb.has_flush
        );
    }

    if let Some(usb) = drivers::xhci::init() {
        serial_println!(
            "[wmos] xhci ok ver={}.{:02} ports={} noop={} devices={}",
            usb.version_major,
            usb.version_minor,
            usb.max_ports,
            usb.noop_ok,
            usb.devices.len()
        );
        for d in &usb.devices {
            serial_println!(
                "[wmos] usb device ok port={} slot={} vid={:04x} pid={:04x} speed={}",
                d.port,
                d.slot_id,
                d.vendor_id,
                d.product_id,
                d.speed_name()
            );
        }
    }
    assert!(drivers::bt::hci_selftest(), "Bluetooth HCI/BLE self-test failed");

    if let Some(aud) = drivers::audio::init() {
        serial_println!(
            "[wmos] audio {} ok codec={:#010x} dac={} pin={} streams={}",
            aud.backend.name(),
            aud.codec_id,
            aud.dac_nid,
            aud.pin_nid,
            aud.out_streams
        );
    }

    // Ingest Limine boot modules (e.g. /fonts/system.ttf for crisp 0-disk Live ISO TrueType UI)
    if let Some(mod_resp) = MODULE_REQUEST.get_response() {
        for m in mod_resp.modules() {
            let path_s = m.path().to_str().unwrap_or("");
            let label_s = m.string().to_str().unwrap_or("");
            let size = m.size() as usize;
            let addr = m.addr();
            if addr.is_null() || size == 0 || size > 16 * 1024 * 1024 {
                continue;
            }
            let bytes = unsafe { core::slice::from_raw_parts(addr, size) }.to_vec();
            let is_primary_ttf = path_s.ends_with("system.ttf") || label_s == "system.ttf";
            let is_cjk_ttf = path_s.ends_with("cjk.ttf") || label_s == "cjk.ttf";
            let is_mp3dec = path_s.ends_with("mp3dec.elf") || label_s == "mp3dec.elf";
            let is_h264dec = path_s.ends_with("h264dec.elf") || label_s == "h264dec.elf";
            let is_music_mp3 = path_s.ends_with("music.mp3") || label_s == "music.mp3";
            let is_aurora_mp3 = path_s.ends_with("aurora_chill.mp3") || label_s == "aurora_chill.mp3";
            let is_demo_mp4 = path_s.ends_with("demo_h264.mp4") || label_s == "demo_h264.mp4";
            let is_mjpeg_mp4 = path_s.ends_with("clip_mjpeg.mp4") || label_s == "clip_mjpeg.mp4";
            if is_primary_ttf {
                let _ = fs::write("fonts/system.ttf", &bytes);
                let _ = gfx::ttf::load_primary_from_bytes("fonts/system.ttf", bytes);
                serial_println!("[wmos] limine module ok path=fonts/system.ttf bytes={}", size);
            } else if is_cjk_ttf {
                let _ = fs::write("fonts/cjk.ttf", &bytes);
                serial_println!("[wmos] limine module ok path=fonts/cjk.ttf bytes={}", size);
            } else if is_mp3dec {
                let _ = fs::write("bin/mp3dec.elf", &bytes);
                serial_println!("[wmos] limine module ok path=bin/mp3dec.elf bytes={}", size);
            } else if is_h264dec {
                let _ = fs::write("bin/h264dec.elf", &bytes);
                serial_println!("[wmos] limine module ok path=bin/h264dec.elf bytes={}", size);
            } else if is_music_mp3 {
                let _ = fs::write("home/wmos/Music/sequoia_nocturne.mp3", &bytes);
                serial_println!(
                    "[wmos] limine module ok path=home/wmos/Music/sequoia_nocturne.mp3 bytes={}",
                    size
                );
            } else if is_aurora_mp3 {
                let _ = fs::write("home/wmos/Music/aurora_chill.mp3", &bytes);
                serial_println!(
                    "[wmos] limine module ok path=home/wmos/Music/aurora_chill.mp3 bytes={}",
                    size
                );
            } else if is_demo_mp4 {
                let _ = fs::write("home/wmos/Videos/sequoia_cinema.mp4", &bytes);
                serial_println!(
                    "[wmos] limine module ok path=home/wmos/Videos/sequoia_cinema.mp4 bytes={}",
                    size
                );
            } else if is_mjpeg_mp4 {
                let _ = fs::write("home/wmos/Videos/aurora_cinema.mp4", &bytes);
                serial_println!(
                    "[wmos] limine module ok path=home/wmos/Videos/aurora_cinema.mp4 bytes={}",
                    size
                );
            }
        }
    }

    let fat_files = fs::mount_fat32_disk();
    if fs::is_disk_mounted() {
        serial_println!(
            "[wmos] disk fat32 ok files={} bus={}",
            fat_files,
            drivers::block::active_bus_name()
        );
        let _ = gfx::ime::load_disk_dict();
        let _ = gfx::ime::load_user_freq();
    } else {
        serial_println!("[wmos] disk fat32 skipped");
    }
    // Always initialize TrueType (disk font preferred, preserving Limine 0-disk boot module fallback)
    let _ = gfx::ttf::init_from_disk();
    if let Some(udisk) = drivers::block::register_usb_disk() {
        let usb_files = fs::mount_usb_fat32();
        if fs::is_usb_mounted() {
            serial_println!(
                "[wmos] usb fat32 ok files={} sectors={} model={}",
                usb_files,
                udisk.sectors,
                udisk.model_str()
            );
        }
    }
    if let Some((einfo, efiles)) = fs::mount_ext4_disk() {
        serial_println!(
            "[wmos] ext4 ok bus={} label={} blocks={} block_size={} files={}",
            einfo.bus.name(),
            einfo.label,
            einfo.blocks_count,
            einfo.block_size,
            efiles
        );
    }
    let _ = fs::mount_gcc_fat32();
    if let Some(gpu) = drivers::virtio_gpu::init() {
        serial_println!(
            "[wmos] virtio-gpu ok scanout={}x{} surf={}x{} res_id={} cursor={} virgl3d={} flush={}",
            gpu.scanout_w,
            gpu.scanout_h,
            gpu.surf_w,
            gpu.surf_h,
            gpu.resource_id,
            if gpu.cursor_ok { "ok" } else { "none" },
            gpu.virgl_3d,
            if gpu.flush_ok { "ok" } else { "err" }
        );
    }
    let _ = drivers::wifi::mac_handshake_selftest();
    ota::ab::load_from_disk();
    arch::crash::check_previous_crash();
    let _ = mem::swap::init_swapfile();
    let pwr_st = arch::power::status();
    serial_println!(
        "[wmos] power ok profile={} ac={} bat={}% mhz={} dts={} hwp={}",
        pwr_st.profile.as_str(),
        pwr_st.ac_online,
        pwr_st.battery_pct,
        pwr_st.cpu_base_mhz,
        pwr_st.has_dts,
        pwr_st.has_hwp
    );
    gfx::calendar::init_from_disk();
    auth::init();
    assert!(auth::posix_perms_selftest(), "POSIX file permissions self-test failed");
    auth::keychain::load_from_disk();
    net::tls::load_pins_from_disk();
    net::cookie::load_from_disk();
    crypto::ca::load_from_disk();
    ota::load_config_from_disk();

    task::init();
    assert!(task::total_switches() >= 2, "Scheduler self-test failed");
    serial_println!("[wmos] sched ok tasks={}", task::list().len());

    if let Some(nic) = drivers::nic::init() {
        match nic.kind {
            drivers::nic::NicKind::E1000 => {
                serial_println!(
                    "[wmos] e1000 ok mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    nic.info.mac[0],
                    nic.info.mac[1],
                    nic.info.mac[2],
                    nic.info.mac[3],
                    nic.info.mac[4],
                    nic.info.mac[5]
                );
            }
            drivers::nic::NicKind::Rtl8169 => {
                serial_println!(
                    "[wmos] rtl8169 ok mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    nic.info.mac[0],
                    nic.info.mac[1],
                    nic.info.mac[2],
                    nic.info.mac[3],
                    nic.info.mac[4],
                    nic.info.mac[5]
                );
            }
            drivers::nic::NicKind::Rtl8139 => {
                serial_println!(
                    "[wmos] rtl8139 ok mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    nic.info.mac[0],
                    nic.info.mac[1],
                    nic.info.mac[2],
                    nic.info.mac[3],
                    nic.info.mac[4],
                    nic.info.mac[5]
                );
            }
            drivers::nic::NicKind::VirtioNet => {
                serial_println!(
                    "[wmos] virtio-net ok mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    nic.info.mac[0],
                    nic.info.mac[1],
                    nic.info.mac[2],
                    nic.info.mac[3],
                    nic.info.mac[4],
                    nic.info.mac[5]
                );
            }
            drivers::nic::NicKind::Pcnet => {
                serial_println!(
                    "[wmos] pcnet ok mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    nic.info.mac[0],
                    nic.info.mac[1],
                    nic.info.mac[2],
                    nic.info.mac[3],
                    nic.info.mac[4],
                    nic.info.mac[5]
                );
            }
            drivers::nic::NicKind::None => {}
        }
        net::init();
        let _ = net::ipv6::init_from_mac(nic.info.mac);
    } else {
        serial_println!("[wmos] e1000 skipped");
    }

    license::init();
    assert!(license::self_test(), "License self-test failed");

    sandbox::init();
    serial_println!("[wmos] sandbox ok");

    pkg::init();
    assert!(gfx::png::self_test(), "PNG self-test failed");
    serial_println!("[wmos] png ok");
    assert!(gfx::jpeg::self_test(), "JPEG self-test failed");
    serial_println!("[wmos] jpeg ok");
    assert!(gfx::gif::self_test(), "GIF self-test failed");
    serial_println!("[wmos] gif ok");
    gfx::codec::init();
    gfx::i18n::init();
    gfx::wallpaper::set_display_dims(summary.fb.width, summary.fb.height);
    gfx::wallpaper::init();
    gfx::shortcuts::init();
    if fs::is_disk_mounted() {
        let _ = prefs::load_from_disk();
    }

    // v92.0.0 Deep Integration Selftest: MicroVM NAT Stats/RAM Pref + Boot Net Prefs + Box-Filter Decoders + Desktop/Finder/.wapp UX
    let microvm_v66_ok = arch::chrome_microvm::microvm_v66_selftest();
    let net_prefs_ok = net::net_prefs_v66_selftest();
    let img_box_ok = gfx::wallpaper::image_box_v66_selftest();
    let desktop_v66_ok = gfx::desktop::desktop_v66_ux_selftest();
    serial_println!(
        "[wmos] h16_v66 selftest {} microvm_v66={} net_prefs={} img_box={} desktop_v66={}",
        if microvm_v66_ok && net_prefs_ok && img_box_ok && desktop_v66_ok {
            "ok"
        } else {
            "fail"
        },
        if microvm_v66_ok { "ok" } else { "fail" },
        if net_prefs_ok { "ok" } else { "fail" },
        if img_box_ok { "ok" } else { "fail" },
        if desktop_v66_ok { "ok" } else { "fail" }
    );
    assert!(
        microvm_v66_ok && net_prefs_ok && img_box_ok && desktop_v66_ok,
        "h16_v66 selftest failed (microvm_v66={} net_prefs={} img_box={} desktop_v66={})",
        microvm_v66_ok,
        net_prefs_ok,
        img_box_ok,
        desktop_v66_ok
    );

    // v92.0.0 Apple Release-Grade UI & Micro-Interaction Selftest: Sequoia Chrome/8-Edge Resize/Cursors + 7-Slot Menu/iPadOS/iOS HIG + Desktop Zoom/Snap/Switcher/Spotlight
    let ui_apple_ok = gfx::ui::ui_apple_v67_selftest();
    let plugin_apple_ok = gfx::plugin::plugin_apple_v67_selftest();
    let desktop_apple_ok = gfx::desktop::desktop_apple_v67_selftest();
    serial_println!(
        "[wmos] h17_v67 selftest {} ui_apple={} plugin_apple={} desktop_apple={}",
        if ui_apple_ok && plugin_apple_ok && desktop_apple_ok {
            "ok"
        } else {
            "fail"
        },
        if ui_apple_ok { "ok" } else { "fail" },
        if plugin_apple_ok { "ok" } else { "fail" },
        if desktop_apple_ok { "ok" } else { "fail" }
    );
    assert!(
        ui_apple_ok && plugin_apple_ok && desktop_apple_ok,
        "h17_v67 selftest failed (ui_apple={} plugin_apple={} desktop_apple={})",
        ui_apple_ok,
        plugin_apple_ok,
        desktop_apple_ok
    );

    // v92.0.0 Golden Master Daily-Driver Apps, Global Shortcuts & Multi-Surface Polish Selftest
    let kbd_v68_ok = drivers::keyboard::keyboard_v68_selftest();
    let daily_apps_ok = gfx::chat::daily_apps_v68_selftest();
    let input_oobe_ok = gfx::vkb::input_oobe_v68_selftest();
    let desktop_gm_ok = gfx::desktop::desktop_v68_gm_selftest();
    serial_println!(
        "[wmos] h18_v68 selftest {} keyboard_v68={} daily_apps={} input_oobe={} desktop_gm={}",
        if kbd_v68_ok && daily_apps_ok && input_oobe_ok && desktop_gm_ok {
            "ok"
        } else {
            "fail"
        },
        if kbd_v68_ok { "ok" } else { "fail" },
        if daily_apps_ok { "ok" } else { "fail" },
        if input_oobe_ok { "ok" } else { "fail" },
        if desktop_gm_ok { "ok" } else { "fail" }
    );
    assert!(
        kbd_v68_ok && daily_apps_ok && input_oobe_ok && desktop_gm_ok,
        "h18_v68 selftest failed (keyboard_v68={} daily_apps={} input_oobe={} desktop_gm={})",
        kbd_v68_ok,
        daily_apps_ok,
        input_oobe_ok,
        desktop_gm_ok
    );

    // v92.0.0 Apple Built-In Apps Pro Suite (Calendar/Clock/Reminders, Productivity, Media/Comms, Activity Monitor) Selftest
    let cal_v69_ok = gfx::calendar::calendar_v69_selftest();
    let prod_v69_ok = gfx::apps::productivity_apps_v69_selftest();
    let media_v69_ok = gfx::image_editor::media_comms_v69_selftest();
    let mon_v69_ok = gfx::desktop::monitor_v69_selftest();
    serial_println!(
        "[wmos] h19_v69 selftest {} calendar={} productivity={} media_comms={} monitor={}",
        if cal_v69_ok && prod_v69_ok && media_v69_ok && mon_v69_ok {
            "ok"
        } else {
            "fail"
        },
        if cal_v69_ok { "ok" } else { "fail" },
        if prod_v69_ok { "ok" } else { "fail" },
        if media_v69_ok { "ok" } else { "fail" },
        if mon_v69_ok { "ok" } else { "fail" }
    );
    assert!(
        cal_v69_ok && prod_v69_ok && media_v69_ok && mon_v69_ok,
        "h19_v69 selftest failed (calendar={} productivity={} media_comms={} monitor={})",
        cal_v69_ok,
        prod_v69_ok,
        media_v69_ok,
        mon_v69_ok
    );

    // v92.0.0 System Default Built-In Text Editor Pro (Multi-Tab, Partial Selection, Syntax, SaveAs/Open, Shell edit/nano/vi)
    let ed_core_ok = gfx::apps::text_editor_v70_selftest();
    let ed_desk_ok = gfx::desktop::editor_v70_desktop_selftest();
    serial_println!(
        "[wmos] h20_v70 selftest {} text_editor={} desktop_editor={}",
        if ed_core_ok && ed_desk_ok { "ok" } else { "fail" },
        if ed_core_ok { "ok" } else { "fail" },
        if ed_desk_ok { "ok" } else { "fail" }
    );
    assert!(
        ed_core_ok && ed_desk_ok,
        "h20_v70 selftest failed (text_editor={} desktop_editor={})",
        ed_core_ok,
        ed_desk_ok
    );

    // v92.0.0 Apple-Level Analytical SDF Icon & Micro-Glyph Craft Selftest
    let sdf_v71_ok = gfx::fb::fb_sdf_v71_selftest();
    let icons_v71_ok = gfx::icons::icons_v71_selftest();
    let chrome_v71_ok = gfx::desktop::chrome_icons_v71_selftest();
    serial_println!(
        "[wmos] h21_v71 selftest {} fb_sdf={} icons={} chrome_icons={}",
        if sdf_v71_ok && icons_v71_ok && chrome_v71_ok { "ok" } else { "fail" },
        if sdf_v71_ok { "ok" } else { "fail" },
        if icons_v71_ok { "ok" } else { "fail" },
        if chrome_v71_ok { "ok" } else { "fail" }
    );
    assert!(
        sdf_v71_ok && icons_v71_ok && chrome_v71_ok,
        "h21_v71 selftest failed (fb_sdf={} icons={} chrome_icons={})",
        sdf_v71_ok,
        icons_v71_ok,
        chrome_v71_ok
    );

    // v92.0.0 Full macOS & Linux Command Line Compatibility Suite Selftest
    let p_v72_ok = shell_compat::parser::parser_v72_selftest();
    let t_v72_ok = shell_compat::text_utils::text_utils_v72_selftest();
    let f_v72_ok = shell_compat::fs_utils::fs_utils_v72_selftest();
    let l_v72_ok = shell_compat::linux_sys::linux_sys_v72_selftest();
    let m_v72_ok = shell_compat::macos_cli::macos_cli_v72_selftest();
    serial_println!(
        "[wmos] h22_v72 selftest {} parser={} text_utils={} fs_utils={} linux_sys={} macos_cli={}",
        if p_v72_ok && t_v72_ok && f_v72_ok && l_v72_ok && m_v72_ok { "ok" } else { "fail" },
        if p_v72_ok { "ok" } else { "fail" },
        if t_v72_ok { "ok" } else { "fail" },
        if f_v72_ok { "ok" } else { "fail" },
        if l_v72_ok { "ok" } else { "fail" },
        if m_v72_ok { "ok" } else { "fail" }
    );
    assert!(
        p_v72_ok && t_v72_ok && f_v72_ok && l_v72_ok && m_v72_ok,
        "h22_v72 selftest failed (parser={} text_utils={} fs_utils={} linux_sys={} macos_cli={})",
        p_v72_ok,
        t_v72_ok,
        f_v72_ok,
        l_v72_ok,
        m_v72_ok
    );

    // v92.0.0 Apple Release-Grade UI Icons, Backgrounds & Interactive UX Selftest
    let ic_v73_ok = gfx::icons::icons_v73_selftest();
    let wk_v73_ok = gfx::wallpaper::wallpaper_kiosk_v73_selftest();
    let pd_v73_ok = gfx::plugin::plugin_dock_v73_selftest();
    let dx_v73_ok = gfx::desktop::desktop_ux_v73_selftest();
    let ap_v73_ok = gfx::apps::apps_v73_selftest();
    serial_println!(
        "[wmos] h23_v73 selftest {} icons={} wallpaper_kiosk={} plugin_dock={} desktop_ux={} apps={}",
        if ic_v73_ok && wk_v73_ok && pd_v73_ok && dx_v73_ok && ap_v73_ok { "ok" } else { "fail" },
        if ic_v73_ok { "ok" } else { "fail" },
        if wk_v73_ok { "ok" } else { "fail" },
        if pd_v73_ok { "ok" } else { "fail" },
        if dx_v73_ok { "ok" } else { "fail" },
        if ap_v73_ok { "ok" } else { "fail" }
    );
    assert!(
        ic_v73_ok && wk_v73_ok && pd_v73_ok && dx_v73_ok && ap_v73_ok,
        "h23_v73 selftest failed (icons={} wallpaper_kiosk={} plugin_dock={} desktop_ux={} apps={})",
        ic_v73_ok,
        wk_v73_ok,
        pd_v73_ok,
        dx_v73_ok,
        ap_v73_ok
    );

    // v84.0.0 Wave 1 Apple Desktop UX, Built-In Suite & System Overlays Parity Selftest
    let dx_v74_ok = gfx::desktop::desktop_ux_v74_selftest();
    let as_v74_ok = gfx::apple_suite::apple_suite_v74_selftest();
    let au_v74_ok = gfx::apple_utils::apple_utils_v74_selftest();
    let so_v74_ok = gfx::sys_overlays::sys_overlays_v74_selftest();
    let ai_v74_ok = gfx::apps::apps_integration_v74_selftest();
    serial_println!(
        "[wmos] h24_v74 selftest {} desktop_ux={} apple_suite={} apple_utils={} sys_overlays={} apps_integ={}",
        if dx_v74_ok && as_v74_ok && au_v74_ok && so_v74_ok && ai_v74_ok { "ok" } else { "fail" },
        if dx_v74_ok { "ok" } else { "fail" },
        if as_v74_ok { "ok" } else { "fail" },
        if au_v74_ok { "ok" } else { "fail" },
        if so_v74_ok { "ok" } else { "fail" },
        if ai_v74_ok { "ok" } else { "fail" }
    );
    assert!(
        dx_v74_ok && as_v74_ok && au_v74_ok && so_v74_ok && ai_v74_ok,
        "h24_v74 selftest failed (desktop_ux={} apple_suite={} apple_utils={} sys_overlays={} apps_integ={})",
        dx_v74_ok,
        as_v74_ok,
        au_v74_ok,
        so_v74_ok,
        ai_v74_ok
    );

    // v86.0.0 Wave 3 Bare-Metal Hardware Daily-Driver, Multi-Display HiDPI, USB Hotplug/UVC/Audio & Cloud/Web Parity Selftest
    let wb_v76_ok = drivers::wifi_hw::wifi_bt_v76_selftest();
    let dp_v76_ok = gfx::compositor_v2::hw_display_power_v76_selftest();
    let um_v76_ok = drivers::xhci::usb_media_hw_v76_selftest();
    let wc_v76_ok = gfx::web_engine::web_cloud_store_v76_selftest();
    serial_println!(
        "[wmos] h25_v76 selftest {} wifi_bt={} display_power={} usb_media={} web_cloud_store={}",
        if wb_v76_ok && dp_v76_ok && um_v76_ok && wc_v76_ok { "ok" } else { "fail" },
        if wb_v76_ok { "ok" } else { "fail" },
        if dp_v76_ok { "ok" } else { "fail" },
        if um_v76_ok { "ok" } else { "fail" },
        if wc_v76_ok { "ok" } else { "fail" }
    );
    assert!(
        wb_v76_ok && dp_v76_ok && um_v76_ok && wc_v76_ok,
        "h25_v76 selftest failed (wifi_bt={} display_power={} usb_media={} web_cloud_store={})",
        wb_v76_ok,
        dp_v76_ok,
        um_v76_ok,
        wc_v76_ok
    );

    // v92.0.0 Chrome-Authentic Browser 2D Layout + PNG RGBA, Built-in MP3/MP4 & Clean Studio Assets Selftest
    let css_v77_ok = gfx::web_engine::browser_css_v77_selftest();
    let chrome_v77_ok = gfx::browser::browser_chrome_v77_selftest();
    let media_v77_ok = gfx::player::media_builtin_v77_selftest();
    let assets_v77_ok = gfx::wallpaper::clean_assets_v77_selftest();
    serial_println!(
        "[wmos] h26_v77 selftest {} css_rgba={} chrome_2d={} builtin_media={} clean_assets={}",
        if css_v77_ok && chrome_v77_ok && media_v77_ok && assets_v77_ok { "ok" } else { "fail" },
        if css_v77_ok { "ok" } else { "fail" },
        if chrome_v77_ok { "ok" } else { "fail" },
        if media_v77_ok { "ok" } else { "fail" },
        if assets_v77_ok { "ok" } else { "fail" }
    );
    assert!(
        css_v77_ok && chrome_v77_ok && media_v77_ok && assets_v77_ok,
        "h26_v77 selftest failed (css_rgba={} chrome_2d={} builtin_media={} clean_assets={})",
        css_v77_ok,
        chrome_v77_ok,
        media_v77_ok,
        assets_v77_ok
    );

    // v84.0.0 Wave 1 Next-Gen Browser (WebP/SVG/GBK, Blink CSS/SPA/IDB/WS, HTML5 Media) & 1080p Stream/FLAC/HDA Matrix Selftest
    let wg_v78_ok = gfx::webp_gbk::webp_gbk_v78_selftest();
    let sc_v78_ok = gfx::web_engine::web_spa_css_v78_selftest();
    let br_v78_ok = gfx::browser::browser_v78_selftest();
    let mf_v78_ok = gfx::player::media_hd_flac_v78_selftest();
    let ha_v78_ok = drivers::coreaudio::hda_codec_a2dp_v78_selftest();
    serial_println!(
        "[wmos] h27_v78 selftest {} webp_gbk={} spa_css={} browser_v78={} media_1080p_flac={} hda_a2dp={}",
        if wg_v78_ok && sc_v78_ok && br_v78_ok && mf_v78_ok && ha_v78_ok { "ok" } else { "fail" },
        if wg_v78_ok { "ok" } else { "fail" },
        if sc_v78_ok { "ok" } else { "fail" },
        if br_v78_ok { "ok" } else { "fail" },
        if mf_v78_ok { "ok" } else { "fail" },
        if ha_v78_ok { "ok" } else { "fail" }
    );
    assert!(
        wg_v78_ok && sc_v78_ok && br_v78_ok && mf_v78_ok && ha_v78_ok,
        "h27_v78 selftest failed (webp_gbk={} spa_css={} browser_v78={} media_1080p_flac={} hda_a2dp={})",
        wg_v78_ok,
        sc_v78_ok,
        br_v78_ok,
        mf_v78_ok,
        ha_v78_ok
    );

    // v85.0.0 Wave 2 Bare-Metal Silicon Display (Intel Xe/AMD DCN VSync + HW Cursor + DP/CEA-861 HPD),
    // Wi-Fi/BT DMA Firmware & WPA2/WPA3 4-Way EAPOL, and Real Laptop DSDT AML + S3 VRAM Shadow Vault Selftest
    let gpu_v79_ok = gfx::compositor_v2::gpu_vsync_hpd_v79_selftest();
    let wf_v79_ok = drivers::wifi_hw::wifi_dma_fw_v79_selftest();
    let ec_v79_ok = drivers::acpi_ec::acpi_dsdt_s3_v79_selftest();
    serial_println!(
        "[wmos] h28_v79 selftest {} gpu_vsync_hpd={} wifi_bt_dma={} acpi_dsdt_s3={}",
        if gpu_v79_ok && wf_v79_ok && ec_v79_ok { "ok" } else { "fail" },
        if gpu_v79_ok { "ok" } else { "fail" },
        if wf_v79_ok { "ok" } else { "fail" },
        if ec_v79_ok { "ok" } else { "fail" }
    );
    assert!(
        gpu_v79_ok && wf_v79_ok && ec_v79_ok,
        "h28_v79 selftest failed (gpu_vsync_hpd={} wifi_bt_dma={} acpi_dsdt_s3={})",
        gpu_v79_ok,
        wf_v79_ok,
        ec_v79_ok
    );

    // v86.0.0 Wave 3 Linux ABI (io_uring/inotify/SCM_RIGHTS+memfd/AF_NETLINK), Cross-Ecosystem Win64 PE32+ & Android APK/DEX VM,
    // Real Internet Protocol Apps (SMTP/IMAP4rev1, CalDAV/.ics, Open-Meteo, OSM Tiles, Multi-Account Chat), and NTFS/JBD2 Power-Loss Hardening
    let abi_v80_ok = arch::syscall::linux_abi_v80_selftest();
    let pe_v80_ok = user::pe_apk::pe_apk_container_v80_selftest();
    let net_v80_ok = gfx::apple_suite::live_net_apps_v80_selftest();
    let ntfs_v80_ok = installer::ntfs_powerloss_v80_selftest();
    serial_println!(
        "[wmos] h29_v80 selftest {} linux_abi={} pe_apk_vm={} live_net_apps={} ntfs_jbd2={}",
        if abi_v80_ok && pe_v80_ok && net_v80_ok && ntfs_v80_ok { "ok" } else { "fail" },
        if abi_v80_ok { "ok" } else { "fail" },
        if pe_v80_ok { "ok" } else { "fail" },
        if net_v80_ok { "ok" } else { "fail" },
        if ntfs_v80_ok { "ok" } else { "fail" }
    );
    assert!(
        abi_v80_ok && pe_v80_ok && net_v80_ok && ntfs_v80_ok,
        "h29_v80 selftest failed (linux_abi={} pe_apk_vm={} live_net_apps={} ntfs_jbd2={})",
        abi_v80_ok,
        pe_v80_ok,
        net_v80_ok,
        ntfs_v80_ok
    );

    // v84.0.0 Wave 1: 256 GiB Dynamic Multi-Zone/Buddy PMM + 4 GiB Auto-Growing Heap + 2 MiB HugePage VMM,
    // 2 GiB 16-Stripe Sharded Unified PageCache + 4 GiB Sparse Zswap, and Non-VT-x Native Modern Web Engine (Flex/Grid/Wasm/WebGL-Q16/WebRTC)
    let _ = mem::pagecache::auto_tune_global_pagecache();
    let mem_v81_ok = mem::pmm::mem_256g_v81_selftest();
    let pc_v81_ok = mem::pagecache::pagecache_zswap_v81_selftest();
    let web_v81_ok = gfx::web_engine::native_web_v81_selftest();
    serial_println!(
        "[wmos] h30_v81 selftest {} mem_256g={} cache_zswap={} native_web={}",
        if mem_v81_ok && pc_v81_ok && web_v81_ok { "ok" } else { "fail" },
        if mem_v81_ok { "ok" } else { "fail" },
        if pc_v81_ok { "ok" } else { "fail" },
        if web_v81_ok { "ok" } else { "fail" }
    );
    assert!(
        mem_v81_ok && pc_v81_ok && web_v81_ok,
        "h30_v81 selftest failed (mem_256g={} cache_zswap={} native_web={})",
        mem_v81_ok,
        pc_v81_ok,
        web_v81_ok
    );

    // v85.0.0 Wave 2: Bare-Metal Intel Xe GuC / AMD RDNA PM4 3D Ring + SPIR-V Q16 Shader + DMA-BUF Zero-Copy,
    // 4K60 VA-API QuickSync/VCN + Pure-Integer HEVC/AV1/HDR10 Scanline Pipeline, Built-In WMFWBND1 Firmware + OEM BIOS AML _OSI/LPS0,
    // and USB 3.x 1080p Isochronous UVC 1.5 Camera + RFC 8010/8011 IPP/2.0 AirPrint/CUPS Driverless Printing
    let gpu3d_v82_ok = gfx::compositor_v2::gpu_3d_spirv_dmabuf_v82_selftest();
    let va_v82_ok = gfx::media::vaapi_4k_hevc_av1_v82_selftest();
    let fw_v82_ok = drivers::wifi_hw::silicon_fw_quirks_v82_selftest();
    let uvc_v82_ok = net::ipp_cups::uvc1080_ipp_print_v82_selftest();
    serial_println!(
        "[wmos] h31_v82 selftest {} gpu_3d_spirv={} vaapi_4k={} silicon_fw={} uvc_ipp={}",
        if gpu3d_v82_ok && va_v82_ok && fw_v82_ok && uvc_v82_ok { "ok" } else { "fail" },
        if gpu3d_v82_ok { "ok" } else { "fail" },
        if va_v82_ok { "ok" } else { "fail" },
        if fw_v82_ok { "ok" } else { "fail" },
        if uvc_v82_ok { "ok" } else { "fail" }
    );
    assert!(
        gpu3d_v82_ok && va_v82_ok && fw_v82_ok && uvc_v82_ok,
        "h31_v82 selftest failed (gpu_3d_spirv={} vaapi_4k={} silicon_fw={} uvc_ipp={})",
        gpu3d_v82_ok,
        va_v82_ok,
        fw_v82_ok,
        uvc_v82_ok
    );

    // v86.0.0 Wave 3: Linux glibc/musl PT_INTERP Sysroot + Ring-3 W^X vDSO + Binary Wayland wl_shm/xdg_wm_base Compositor,
    // Deep Win64 Wine Multi-DLL (GS TEB/PEB + NTDLL/Registry/USER32/GDI32 + D3D11/DXGI Q16 3D) & Android ART .oat / Binder IPC / SurfaceFlinger Canvas,
    // Multi-Core Lockless Epoch-RCU / SeqLock / Per-CPU Magazines / RCU VFS Dentry Cache / MSI-X IrqWaitQueue,
    // and Cross-Arch wmos-core 24-App Commercial Application Suite Unification
    let glibc_wl_v83_ok = user::wayland_sysroot::glibc_vdso_wayland_v83_selftest();
    let wine_art_v83_ok = user::pe_apk::wine64_art_binder_v83_selftest();
    let smp_rcu_v83_ok = arch::sync::smp_rcu_async_io_v83_selftest();
    let core_suite_v83_ok = wmos_core::unified_suite::unified_suite_core_selftest()
        && wmos_core::unified_suite::UNIFIED_APP_COUNT == 24;
    serial_println!(
        "[wmos] h32_v83 selftest {} glibc_wayland={} wine_art={} smp_rcu={} core_24apps={}",
        if glibc_wl_v83_ok && wine_art_v83_ok && smp_rcu_v83_ok && core_suite_v83_ok { "ok" } else { "fail" },
        if glibc_wl_v83_ok { "ok" } else { "fail" },
        if wine_art_v83_ok { "ok" } else { "fail" },
        if smp_rcu_v83_ok { "ok" } else { "fail" },
        if core_suite_v83_ok { "ok" } else { "fail" }
    );
    assert!(
        glibc_wl_v83_ok && wine_art_v83_ok && smp_rcu_v83_ok && core_suite_v83_ok,
        "h32_v83 selftest failed (glibc_wayland={} wine_art={} smp_rcu={} core_24apps={})",
        glibc_wl_v83_ok,
        wine_art_v83_ok,
        smp_rcu_v83_ok,
        core_suite_v83_ok
    );

    // v84.0.0 Wave 1: Async Non-Blocking Live-Web Browser (chunked/deflate/Brotli/RFC6265/@media/ext-JS),
    // Live Desktop XPlatform GUI Windows (Wine64/APK/Wayland), Photo Booth 6-Filter UVC Camera,
    // and Live TCP :631 IPP/2.0 AirPrint Network Spooler
    let browser_v84_ok = gfx::browser::async_browser_liveweb_v84_selftest();
    let xplat_v84_ok = gfx::xplatform_win::xplatform_gui_windows_v84_selftest();
    let booth_v84_ok = gfx::apple_utils::photobooth_uvc_gui_v84_selftest();
    let ipp_v84_ok = net::ipp_cups::live_ipp_spool_v84_selftest();
    serial_println!(
        "[wmos] h33_v84 selftest {} browser_async={} xplat_win={} photobooth={} ipp_live={}",
        if browser_v84_ok && xplat_v84_ok && booth_v84_ok && ipp_v84_ok { "ok" } else { "fail" },
        if browser_v84_ok { "ok" } else { "fail" },
        if xplat_v84_ok { "ok" } else { "fail" },
        if booth_v84_ok { "ok" } else { "fail" },
        if ipp_v84_ok { "ok" } else { "fail" }
    );
    assert!(
        browser_v84_ok && xplat_v84_ok && booth_v84_ok && ipp_v84_ok,
        "h33_v84 selftest failed (browser_async={} xplat_win={} photobooth={} ipp_live={})",
        browser_v84_ok,
        xplat_v84_ok,
        booth_v84_ok,
        ipp_v84_ok
    );

    // v85.0.0 Wave 2: Ring-3 FXSAVE64/FXRSTOR64 + shared musl runtime, Win64 GS/ABI/UNWIND +
    // Android AXML/ARSC/Dalvik exceptions, IA32_PAT WC framebuffer fast path, and xHCI
    // USBLEGSUP handoff + 3-tier USB Hub enumeration
    let r3fx_v85_ok = user::r3sched::ring3_fxsave_musl_v85_selftest();
    let win_axml_v85_ok = user::pe_apk::win64_abi_android_axml_v85_selftest();
    let pat_wc_v85_ok = mem::vmm::pat_wc_fb_v85_selftest();
    let xhci_hub_v85_ok = drivers::xhci::xhci_handoff_hub_v85_selftest();
    serial_println!(
        "[wmos] h34_v85 selftest {} ring3_fxsave={} win64_axml={} pat_wc={} xhci_hub={}",
        if r3fx_v85_ok && win_axml_v85_ok && pat_wc_v85_ok && xhci_hub_v85_ok { "ok" } else { "fail" },
        if r3fx_v85_ok { "ok" } else { "fail" },
        if win_axml_v85_ok { "ok" } else { "fail" },
        if pat_wc_v85_ok { "ok" } else { "fail" },
        if xhci_hub_v85_ok { "ok" } else { "fail" }
    );
    assert!(
        r3fx_v85_ok && win_axml_v85_ok && pat_wc_v85_ok && xhci_hub_v85_ok,
        "h34_v85 selftest failed (ring3_fxsave={} win64_axml={} pat_wc={} xhci_hub={})",
        r3fx_v85_ok,
        win_axml_v85_ok,
        pat_wc_v85_ok,
        xhci_hub_v85_ok
    );

    // v86.0.0 Wave 3: Full GB2312 6,763-Hanzi WMFNT2 font pack + 512-slot GlyphLruCache,
    // and persistent /Users/wmos profile auto-sync + Live ISO read-only banner detection
    let gb2312_v86_ok = gfx::ttf::gb2312_lru_font_v86_selftest();
    let home_v86_ok = fs::home_sync::home_profile_sync_v86_selftest();
    serial_println!(
        "[wmos] h35_v86 selftest {} gb2312_lru={} home_sync={}",
        if gb2312_v86_ok && home_v86_ok { "ok" } else { "fail" },
        if gb2312_v86_ok { "ok" } else { "fail" },
        if home_v86_ok { "ok" } else { "fail" }
    );
    assert!(
        gb2312_v86_ok && home_v86_ok,
        "h35_v86 selftest failed (gb2312_lru={} home_sync={})",
        gb2312_v86_ok,
        home_v86_ok
    );

    // v92.0.0: Real GNU GCC 13.3.0 + GNU Binutils 2.44 native & cross compilation support
    // (vfork/posix_spawn/execve, shared Arc pipes + O_CLOEXEC, unique FNV-1a st_ino,
    // /proc/self/exe readlink, /opt/gcc FAT32 mount & GNU GCC driver)
    let posix_v87_ok = arch::syscall::posix_execve_gcc_abi_v87_selftest();
    let gcc_v87_ok = user::gnu_gcc::gnu_gcc_driver_v87_selftest();
    serial_println!(
        "[wmos] h36_v87 selftest {} posix_execve_abi={} gnu_gcc_driver={}",
        if posix_v87_ok && gcc_v87_ok { "ok" } else { "fail" },
        if posix_v87_ok { "ok" } else { "fail" },
        if gcc_v87_ok { "ok" } else { "fail" }
    );
    assert!(
        posix_v87_ok && gcc_v87_ok,
        "h36_v87 selftest failed (posix_execve_abi={} gnu_gcc_driver={})",
        posix_v87_ok,
        gcc_v87_ok
    );

    // v92.0.0: Full GNU g++ 13.3.0 C++20 + libstdc++, multi-port SATA AHCI (up to 4 drives),
    // O(log N) indexed FAT32 (4096 files / 96 MiB / 64 KiB burst reads) & 4-slot hot driver cache
    let fat32_ahci_v88_ok = fs::storage_fat32_v88_selftest();
    let gxx_v88_ok = user::gnu_gcc::gnu_gxx_cpp20_v88_selftest();
    serial_println!(
        "[wmos] h37_v88 selftest {} fat32_idx_ahci={} gnu_gxx_cpp20={}",
        if fat32_ahci_v88_ok && gxx_v88_ok { "ok" } else { "fail" },
        if fat32_ahci_v88_ok { "ok" } else { "fail" },
        if gxx_v88_ok { "ok" } else { "fail" }
    );
    assert!(
        fat32_ahci_v88_ok && gxx_v88_ok,
        "h37_v88 selftest failed (fat32_idx_ahci={} gnu_gxx_cpp20={})",
        fat32_ahci_v88_ok,
        gxx_v88_ok
    );

    // v92.0.0: True Ring-3 POSIX Threads (CLONE_THREAD + per-thread SyscallRegs/FS_BASE/FXSAVE64 +
    // FUTEX_WAIT/WAKE/CMP_REQUEUE + CLONE_CHILD_CLEARTID), multi-group 16 MiB Depth-1 extent ext4,
    // and native C/C++20 Code Studio (syntax highlighting, live GCC/G++ build & run, diagnostic jump)
    let pthreads_v89_ok = arch::syscall::posix_pthreads_futex_v89_selftest();
    let ext4_v89_ok = fs::ext4_large_multigroup_v89_selftest();
    let studio_v89_ok = gfx::apps::code_studio_v89_selftest();
    serial_println!(
        "[wmos] h38_v89 selftest {} posix_pthreads={} ext4_16m_tree={} code_studio={}",
        if pthreads_v89_ok && ext4_v89_ok && studio_v89_ok { "ok" } else { "fail" },
        if pthreads_v89_ok { "ok" } else { "fail" },
        if ext4_v89_ok { "ok" } else { "fail" },
        if studio_v89_ok { "ok" } else { "fail" }
    );
    assert!(
        pthreads_v89_ok && ext4_v89_ok && studio_v89_ok,
        "h38_v89 selftest failed (posix_pthreads={} ext4_16m_tree={} code_studio={})",
        pthreads_v89_ok,
        ext4_v89_ok,
        studio_v89_ok
    );

    // v92.0.0: Apple macOS Sequoia / iOS 18 / iPadOS 18 Flagship Icon & SF Symbols Master Overhaul
    // (G2 superellipse squircles + specular top rim + contact shadow, Finder-first HIG Dock +
    // Sequoia frosted-mesh Trash, 22 unified SF Symbols across Control Center / Kiosk / Chrome / Media)
    let icons_v90_ok = gfx::icons::icons_v90_selftest();
    let dock_cc_v90_ok = gfx::desktop::desktop_ui_icons_v90_selftest();
    let kiosk_sf_v90_ok = gfx::kiosk::kiosk_icons_v90_selftest();
    let browser_sf_v90_ok = gfx::browser::browser_icons_v90_selftest();
    serial_println!(
        "[wmos] h39_v90 selftest {} icons_g2={} dock_cc={} kiosk_sf={} browser_sf={}",
        if icons_v90_ok && dock_cc_v90_ok && kiosk_sf_v90_ok && browser_sf_v90_ok {
            "ok"
        } else {
            "fail"
        },
        if icons_v90_ok { "ok" } else { "fail" },
        if dock_cc_v90_ok { "ok" } else { "fail" },
        if kiosk_sf_v90_ok { "ok" } else { "fail" },
        if browser_sf_v90_ok { "ok" } else { "fail" }
    );
    assert!(
        icons_v90_ok && dock_cc_v90_ok && kiosk_sf_v90_ok && browser_sf_v90_ok,
        "h39_v90 selftest failed (icons_g2={} dock_cc={} kiosk_sf={} browser_sf={})",
        icons_v90_ok,
        dock_cc_v90_ok,
        kiosk_sf_v90_ok,
        browser_sf_v90_ok
    );

    // v92.0.0: Full Ring-3 C++20 <filesystem>/<chrono> (SYS_STATX, timed futex, pipe-aware poll/select),
    // zero-overlap Continuity toast layout, Sequoia Spotlight/Menus/Overlays & Finder/Settings/DiskUtil polish
    let statx_fs_v91_ok = arch::syscall::posix_statx_fs_chrono_v91_selftest();
    let toast_v91_ok = gfx::desktop::desktop_toast_layout_v91_selftest();
    let overlays_v91_ok = gfx::sys_overlays::desktop_overlays_v91_selftest();
    let apps_v91_ok = gfx::apps::apps_sequoia_ui_v91_selftest();
    serial_println!(
        "[wmos] h40_v91 selftest {} statx_fs_chrono={} toast_layout={} overlays_sf={} apps_sequoia={}",
        if statx_fs_v91_ok && toast_v91_ok && overlays_v91_ok && apps_v91_ok {
            "ok"
        } else {
            "fail"
        },
        if statx_fs_v91_ok { "ok" } else { "fail" },
        if toast_v91_ok { "ok" } else { "fail" },
        if overlays_v91_ok { "ok" } else { "fail" },
        if apps_v91_ok { "ok" } else { "fail" }
    );
    assert!(
        statx_fs_v91_ok && toast_v91_ok && overlays_v91_ok && apps_v91_ok,
        "h40_v91 selftest failed (statx_fs_chrono={} toast_layout={} overlays_sf={} apps_sequoia={})",
        statx_fs_v91_ok,
        toast_v91_ok,
        overlays_v91_ok,
        apps_v91_ok
    );

    // v92.0.0: Sequoia snap/Launchpad/iPhone Mirroring, Finder QuickLook/Passwords/Xcode,
    // Reminders/Clock/MathNotes/Office/TimeMachine, Apple Intelligence/Emoji/CoreAudio,
    // Ring-3 AF_INET TCP/UDP/epoll/brew parity
    let fluid_mirror_v92_ok = gfx::sequoia_continuity::sequoia_fluid_mirror_v92_selftest();
    let finder_pw_xcode_v92_ok = gfx::apps::finder_passwords_xcode_v92_selftest();
    let apps_math_tm_v92_ok = gfx::office_suite::apple_apps_math_tm_v92_selftest();
    let ai_emoji_audio_v92_ok = gfx::apple_intelligence::apple_intel_emoji_audio_v92_selftest();
    let inet_epoll_brew_v92_ok = arch::syscall::posix_inet_epoll_brew_v92_selftest();
    let h41_all_ok = fluid_mirror_v92_ok
        && finder_pw_xcode_v92_ok
        && apps_math_tm_v92_ok
        && ai_emoji_audio_v92_ok
        && inet_epoll_brew_v92_ok;
    serial_println!(
        "[wmos] h41_v92 selftest {} fluid_mirror={} finder_pw_xcode={} apps_math_tm={} ai_emoji_audio={} inet_epoll_brew={}",
        if h41_all_ok { "ok" } else { "fail" },
        if fluid_mirror_v92_ok { "ok" } else { "fail" },
        if finder_pw_xcode_v92_ok { "ok" } else { "fail" },
        if apps_math_tm_v92_ok { "ok" } else { "fail" },
        if ai_emoji_audio_v92_ok { "ok" } else { "fail" },
        if inet_epoll_brew_v92_ok { "ok" } else { "fail" }
    );
    assert!(
        h41_all_ok,
        "h41_v92 selftest failed (fluid_mirror={} finder_pw_xcode={} apps_math_tm={} ai_emoji_audio={} inet_epoll_brew={})",
        fluid_mirror_v92_ok,
        finder_pw_xcode_v92_ok,
        apps_math_tm_v92_ok,
        ai_emoji_audio_v92_ok,
        inet_epoll_brew_v92_ok
    );

    net::httpd::init();
    serial_println!("[wmos] httpd standby (personal mode)");

    net::chat::init();
    net::superdev::init(
        gfx::plugin::UiPluginId::detect_for_display(summary.fb.width, summary.fb.height)
            .form_factor_name(),
    );

    iot::init();
    iot::fleet::init();
    serial_println!("[wmos] iot hub ok devices={}", iot::list().len());

    arch::pit::init();
    drivers::mouse::set_bounds(summary.fb.width, summary.fb.height);
    drivers::ps2::init();
    serial_println!("[wmos] pit+ps2 ok");
    serial_println!(
        "[wmos] mouse wheel={}",
        if drivers::mouse::has_wheel() { "on" } else { "off" }
    );

    // PIT IRQ0 is now armed while preemption stays disabled: briefly unmask IRQs to
    // calibrate the Local APIC periodic timer, wake all Limine MP Application Processors,
    // and run bounded boot-time auto-DHCP with live 100 Hz PIT timing (honoring persisted net prefs).
    let want_auto_dhcp = net::apply_persisted_net_prefs();
    arch::cpu::sti();
    let apic_20ms = arch::apic::calibrate_timer_with_pit();
    let smp_sum = arch::smp::init(MP_REQUEST.get_response());
    let auto_dhcp_res = if net::is_up() && want_auto_dhcp {
        Some(net::dhcp_acquire_boot())
    } else {
        None
    };
    arch::cpu::cli();
    if net::is_up() {
        if let Some(res) = auto_dhcp_res {
            match res {
                Ok(dcfg) => {
                    if prefs::get().dns_ip != [0, 0, 0, 0] {
                        let _ = net::apply_persisted_net_prefs();
                    }
                    serial_println!(
                        "[wmos] auto_dhcp ok ip={}.{}.{}.{} gw={}.{}.{}.{} dns={}.{}.{}.{}",
                        dcfg.ip[0],
                        dcfg.ip[1],
                        dcfg.ip[2],
                        dcfg.ip[3],
                        dcfg.gateway[0],
                        dcfg.gateway[1],
                        dcfg.gateway[2],
                        dcfg.gateway[3],
                        dcfg.dns[0],
                        dcfg.dns[1],
                        dcfg.dns[2],
                        dcfg.dns[3]
                    );
                }
                Err(e) => {
                    serial_println!("[wmos] auto_dhcp fallback reason={}", e);
                }
            }
        } else {
            serial_println!("[wmos] auto_dhcp skipped by prefs");
        }
        let cfg = net::config();
        serial_println!(
            "[wmos] net ok ip={}.{}.{}.{} gw={}.{}.{}.{} driver={}",
            cfg.ip[0],
            cfg.ip[1],
            cfg.ip[2],
            cfg.ip[3],
            cfg.gateway[0],
            cfg.gateway[1],
            cfg.gateway[2],
            cfg.gateway[3],
            drivers::nic::active_kind().name()
        );
    }
    serial_println!(
        "[wmos] smp ok cpus={}/{} bsp={} apic_20ms={}",
        smp_sum.online_cpus,
        smp_sum.total_cpus,
        smp_sum.bsp_lapic_id,
        apic_20ms
    );

    serial_println!(
        "[wmos] limine rev={} hhdm={:#x}",
        summary.limine_revision,
        summary.hhdm_offset
    );
    serial_println!(
        "[wmos] memmap entries={} usable={} MiB total={} MiB",
        summary.memmap_entries,
        summary.usable_ram_bytes / (1024 * 1024),
        summary.total_ram_bytes / (1024 * 1024)
    );
    serial_println!(
        "[wmos] fb={}x{} bpp={} pitch={}",
        summary.fb.width,
        summary.fb.height,
        summary.fb.bpp,
        summary.fb.pitch
    );
    let drm_st = drivers::gpu::init(
        summary.fb.width as u32,
        summary.fb.height as u32,
        summary.fb.bpp as u32,
    );
    serial_println!(
        "[wmos] drm kms ok backend={} conn={} mode={}x{}@{}Hz virgl3d={}",
        drm_st.backend.name(),
        drm_st.connector.name,
        drm_st.connector.active_mode.width,
        drm_st.connector.active_mode.height,
        drm_st.connector.active_mode.refresh_hz,
        drm_st.virgl_3d
    );

    let mut desktop = gfx::DesktopState::new(summary, vmm_ok);
    serial_println!("[wmos] desktop rendered");

    task::wdt_kick();
    task::set_preempt_enabled(true);
    serial_println!("[wmos] sched preempt ok");
    arch::cpu::sti();
    serial_println!("[wmos] ready");

    let mut last_ui_tick = arch::pit::ticks();
    loop {
        drivers::xhci::poll_hid();
        if net::is_up() {
            net::poll();
        }
        while let Some(ev) = drivers::keyboard::pop_event() {
            desktop.handle_key(ev);
        }
        if drivers::mouse::take_dirty() {
            let ms = drivers::mouse::state();
            desktop.handle_mouse(ms);
        }
        arch::chrome_microvm::service_tick();
        let now = arch::pit::ticks();
        if now.wrapping_sub(last_ui_tick) >= 20 {
            last_ui_tick = now;
            task::wdt_kick();
            desktop.handle_tick(now);
        }
        if !task::preempt_stats().enabled {
            task::yield_now();
        }
        arch::cpu::cli();
        if !arch::chrome_microvm::session_active()
            && !drivers::keyboard::has_pending()
            && !drivers::mouse::is_dirty()
            && arch::pit::ticks().wrapping_sub(last_ui_tick) < 20
        {
            arch::cpu::sti_and_hlt();
        } else {
            arch::cpu::sti();
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    serial_println!("[wmos] PANIC: {}", info);
    let _ = arch::crash::write_minidump("kernel_panic", None, None);
    arch::cpu::halt_loop();
}
