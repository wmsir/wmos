use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{cpu, pit, rtc};
use crate::crypto::sha256;
use crate::fs;
use crate::mem::{heap, pmm};
use crate::ota;
use crate::serial_println;
use crate::user::elf;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PkgKind {
    BuiltinApp,
    ElfBinary,
    Utility,
    ContentPack,
}

pub struct PkgSpec {
    pub id: &'static str,
    pub bundle_name: &'static str,
    pub display_name: &'static str,
    pub version: &'static str,
    pub category: &'static str,
    pub size_kb: usize,
    pub description: &'static str,
    pub kind: PkgKind,
    pub launch_app_idx: Option<usize>,
}

pub const CATALOG: [PkgSpec; 6] = [
    PkgSpec {
        id: "hello-cli",
        bundle_name: "HelloApp.app",
        display_name: "Hello Ring-3",
        version: "1.0.0",
        category: "Developer",
        size_kb: 12,
        description: "Ring-3 ELF64 syscall demo bundled inside HelloApp.app",
        kind: PkgKind::ElfBinary,
        launch_app_idx: None,
    },
    PkgSpec {
        id: "sysbench",
        bundle_name: "SysBench.app",
        display_name: "SysBench Pro",
        version: "1.2.0",
        category: "Utilities",
        size_kb: 8,
        description: "CPU SHA-256 + PMM + Heap native benchmark utility",
        kind: PkgKind::Utility,
        launch_app_idx: None,
    },
    PkgSpec {
        id: "worldclock",
        bundle_name: "WorldClock.app",
        display_name: "World Clock",
        version: "1.1.0",
        category: "Productivity",
        size_kb: 6,
        description: "Live UTC / Beijing / Tokyo / London / New York clock",
        kind: PkgKind::Utility,
        launch_app_idx: None,
    },
    PkgSpec {
        id: "marknote",
        bundle_name: "MarkNote.app",
        display_name: "MarkNote Studio",
        version: "2.0.0",
        category: "Productivity",
        size_kb: 10,
        description: "Markdown todo & journal workspace for TextEdit",
        kind: PkgKind::ContentPack,
        launch_app_idx: Some(3),
    },
    PkgSpec {
        id: "devtools",
        bundle_name: "DevTools.app",
        display_name: "POSIX DevKit",
        version: "1.4.0",
        category: "Developer",
        size_kb: 14,
        description: "Mac/Linux CLI cheatsheet & workflow templates",
        kind: PkgKind::ContentPack,
        launch_app_idx: Some(1),
    },
    PkgSpec {
        id: "homedash",
        bundle_name: "HomeDash.app",
        display_name: "HomeDash IoT",
        version: "1.0.0",
        category: "SmartHome",
        size_kb: 9,
        description: "Smart home telemetry & MQTT/Modbus quick launcher",
        kind: PkgKind::BuiltinApp,
        launch_app_idx: Some(8),
    },
];

#[derive(Clone)]
pub struct InstalledPkg {
    pub id: String,
    pub bundle_name: String,
    pub display_name: String,
    pub version: String,
    pub category: String,
    pub bundle_path: String,
    pub installed_at_secs: u64,
}

#[derive(Clone)]
pub enum LaunchResult {
    Output(String),
    OpenApp(usize),
    OpenFile(String),
}

struct PkgLock {
    locked: AtomicBool,
    inner: UnsafeCell<Vec<InstalledPkg>>,
}

unsafe impl Sync for PkgLock {}

static PKG: PkgLock = PkgLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(Vec::new()),
};

struct IrqGuard<'a> {
    lock: &'a PkgLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a PkgLock) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    #[inline]
    fn list_mut(&mut self) -> &mut Vec<InstalledPkg> {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for IrqGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

pub fn catalog() -> &'static [PkgSpec] {
    &CATALOG
}

pub fn installed() -> Vec<InstalledPkg> {
    let mut g = IrqGuard::acquire(&PKG);
    g.list_mut().clone()
}

pub fn is_installed(id: &str) -> bool {
    let key = id.trim();
    let mut g = IrqGuard::acquire(&PKG);
    g.list_mut()
        .iter()
        .any(|p| p.id.eq_ignore_ascii_case(key) || p.bundle_name.eq_ignore_ascii_case(key))
}

fn find_spec(id_or_bundle: &str) -> Option<&'static PkgSpec> {
    let clean = id_or_bundle
        .trim()
        .trim_start_matches('/')
        .strip_prefix("Applications/")
        .unwrap_or_else(|| id_or_bundle.trim().trim_start_matches('/'))
        .trim_end_matches('/');
    CATALOG.iter().find(|s| {
        s.id.eq_ignore_ascii_case(clean)
            || s.bundle_name.eq_ignore_ascii_case(clean)
            || s.bundle_name
                .strip_suffix(".app")
                .map_or(false, |b| b.eq_ignore_ascii_case(clean))
    })
}

fn build_plist(
    bundle_name: &str,
    pkg_id: &str,
    version: &str,
    category: &str,
    display_name: &str,
) -> String {
    let short_name = bundle_name.strip_suffix(".app").unwrap_or(bundle_name);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
           <key>CFBundleName</key><string>{}</string>\n\
           <key>CFBundleDisplayName</key><string>{}</string>\n\
           <key>CFBundleIdentifier</key><string>org.wmos.app.{}</string>\n\
           <key>CFBundleVersion</key><string>{}</string>\n\
           <key>LSApplicationCategoryType</key><string>{}</string>\n\
           <key>WMOSPackageId</key><string>{}</string>\n\
         </dict>\n\
         </plist>\n",
        short_name, display_name, pkg_id, version, category, pkg_id
    )
}

fn materialize_bundle(spec: &PkgSpec) {
    let bundle_dir = format!("Applications/{}", spec.bundle_name);
    let _ = fs::mkdir(&bundle_dir);
    let plist_path = format!("{}/Info.plist", bundle_dir);
    let plist = build_plist(
        spec.bundle_name,
        spec.id,
        spec.version,
        spec.category,
        spec.display_name,
    );
    let _ = fs::write(&plist_path, plist.as_bytes());

    match spec.id {
        "hello-cli" => {
            if let Some(elf_bytes) = fs::read("/disk/bin/hello.elf").or_else(|| fs::read("hello.elf")) {
                let _ = fs::write(&format!("{}/bin/hello.elf", bundle_dir), &elf_bytes);
            }
        }
        "marknote" => {
            let _ = fs::write(
                "home/wmos/Documents/todo.md",
                b"# MarkNote Studio Todo\n- [x] Install MarkNote.app\n- [ ] Explore Sequoia Finder & App Store\n",
            );
            let _ = fs::write(
                "home/wmos/Documents/journal.md",
                b"# WMOS Journal\nRunning native 64-bit Rust OS personal desktop.\n",
            );
        }
        "devtools" => {
            let _ = fs::write(
                "home/wmos/Documents/cheatsheet.txt",
                b"WMOS POSIX + macOS Cheatsheet:\n  sw_vers | uname -a | neofetch\n  brew search | brew install sysbench | pkg run sysbench\n  trash put <file> | trash restore <file>\n  cat readme.txt | grep POSIX | wc -l\n",
            );
        }
        _ => {}
    }
}

fn save_installed_cfg() {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let ids: Vec<String> = {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut()
            .iter()
            .filter(|p| find_spec(&p.id).is_some())
            .map(|p| p.id.clone())
            .collect()
    };
    let mut payload = ids.join("\n");
    if !payload.is_empty() {
        payload.push('\n');
    }
    let _ = fs::write("/disk/apps.cfg", payload.as_bytes());
}

/// Initializes the macOS `.app` package manager and restores catalog apps recorded in `/disk/apps.cfg`.
pub fn init() {
    {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut().clear();
    }

    if let Some(cfg) = fs::read_to_string("/disk/apps.cfg") {
        for raw_line in cfg.lines() {
            let id = raw_line.trim();
            if id.is_empty() {
                continue;
            }
            if let Some(spec) = find_spec(id) {
                if !is_installed(spec.id) {
                    materialize_bundle(spec);
                    let entry = InstalledPkg {
                        id: String::from(spec.id),
                        bundle_name: String::from(spec.bundle_name),
                        display_name: String::from(spec.display_name),
                        version: String::from(spec.version),
                        category: String::from(spec.category),
                        bundle_path: format!("Applications/{}", spec.bundle_name),
                        installed_at_secs: pit::uptime_secs(),
                    };
                    let mut g = IrqGuard::acquire(&PKG);
                    g.list_mut().push(entry);
                }
            }
        }
    }

    let count = installed().len();
    serial_println!("[wmos] pkg ok catalog={} installed={}", CATALOG.len(), count);
}

/// Installs a catalog application bundle under `/Applications/<Bundle>.app/`.
pub fn install(id: &str) -> Result<InstalledPkg, &'static str> {
    let spec = find_spec(id).ok_or("Package not found in catalog")?;
    if is_installed(spec.id) {
        let mut g = IrqGuard::acquire(&PKG);
        if let Some(existing) = g.list_mut().iter().find(|p| p.id == spec.id) {
            return Ok(existing.clone());
        }
    }

    materialize_bundle(spec);
    let entry = InstalledPkg {
        id: String::from(spec.id),
        bundle_name: String::from(spec.bundle_name),
        display_name: String::from(spec.display_name),
        version: String::from(spec.version),
        category: String::from(spec.category),
        bundle_path: format!("Applications/{}", spec.bundle_name),
        installed_at_secs: pit::uptime_secs(),
    };
    {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut().push(entry.clone());
    }
    save_installed_cfg();
    serial_println!("[wmos] pkg install {} ok", spec.id);
    Ok(entry)
}

/// Installs a local ELF64 or package file as an `/Applications/<Name>.app/` bundle.
pub fn install_from_file(path: &str, name_opt: Option<&str>) -> Result<InstalledPkg, &'static str> {
    let bytes = fs::read(path).ok_or("Installer source file not found")?;
    let base_raw = name_opt.unwrap_or_else(|| {
        let f = path.trim().rsplit('/').next().unwrap_or("CustomApp");
        f.split('.').next().unwrap_or("CustomApp")
    });
    let clean_name = base_raw
        .trim()
        .trim_end_matches(".app")
        .trim_end_matches(".elf")
        .trim_end_matches(".wpkg");
    if clean_name.is_empty() {
        return Err("Invalid application name");
    }
    let id = clean_name.to_ascii_lowercase();
    let bundle_name = format!("{}.app", clean_name);
    let bundle_dir = format!("Applications/{}", bundle_name);
    let _ = fs::mkdir(&bundle_dir);
    let plist = build_plist(&bundle_name, &id, "1.0.0", "Custom", clean_name);
    let _ = fs::write(&format!("{}/Info.plist", bundle_dir), plist.as_bytes());
    fs::write(&format!("{}/bin/main.elf", bundle_dir), &bytes)?;

    let entry = InstalledPkg {
        id: id.clone(),
        bundle_name,
        display_name: String::from(clean_name),
        version: String::from("1.0.0"),
        category: String::from("Custom"),
        bundle_path: bundle_dir,
        installed_at_secs: pit::uptime_secs(),
    };
    {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut().retain(|p| p.id != entry.id);
        g.list_mut().push(entry.clone());
    }
    serial_println!("[wmos] pkg install {} ok", entry.id);
    Ok(entry)
}

/// Downloads a SHA-256 verified ELF64 binary over HTTP and installs it into `/Applications/`.
pub fn install_from_http(
    ip: [u8; 4],
    port: u16,
    url_path: &str,
    app_name: &str,
) -> Result<InstalledPkg, &'static str> {
    let res = ota::pull_verified(ip, port, url_path, "pkgdl.elf")?;
    install_from_file(&res.dest_path, Some(app_name))
}

/// Removes an installed application bundle from `/Applications/` and updates `/disk/apps.cfg`.
pub fn remove(id: &str) -> Result<(), &'static str> {
    let clean = id
        .trim()
        .trim_start_matches('/')
        .strip_prefix("Applications/")
        .unwrap_or_else(|| id.trim().trim_start_matches('/'))
        .trim_end_matches('/');

    let removed = {
        let mut g = IrqGuard::acquire(&PKG);
        let list = g.list_mut();
        let pos = list
            .iter()
            .position(|p| {
                p.id.eq_ignore_ascii_case(clean)
                    || p.bundle_name.eq_ignore_ascii_case(clean)
                    || p.bundle_name
                        .strip_suffix(".app")
                        .map_or(false, |b| b.eq_ignore_ascii_case(clean))
            })
            .ok_or("Package is not installed")?;
        list.remove(pos)
    };

    let _ = fs::remove_tree(&removed.bundle_path);
    crate::gfx::shortcuts::remove_for_package(&removed.id);
    save_installed_cfg();
    serial_println!("[wmos] pkg remove {} ok", removed.id);
    Ok(())
}

/// Reads the `Info.plist` metadata for an installed package.
pub fn bundle_info(id: &str) -> Option<String> {
    let clean = id
        .trim()
        .trim_start_matches('/')
        .strip_prefix("Applications/")
        .unwrap_or_else(|| id.trim().trim_start_matches('/'))
        .trim_end_matches('/');
    let bundle_path = {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut()
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(clean) || p.bundle_name.eq_ignore_ascii_case(clean))
            .map(|p| p.bundle_path.clone())
    }?;
    fs::read_to_string(&format!("{}/Info.plist", bundle_path))
}

/// Launches an installed package by catalog ID or `.app` bundle name.
pub fn launch(id_or_bundle: &str) -> Result<LaunchResult, &'static str> {
    let clean = id_or_bundle
        .trim()
        .trim_start_matches('/')
        .strip_prefix("Applications/")
        .unwrap_or_else(|| id_or_bundle.trim().trim_start_matches('/'))
        .trim_end_matches('/');

    let pkg_entry = {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut()
            .iter()
            .find(|p| {
                p.id.eq_ignore_ascii_case(clean)
                    || p.bundle_name.eq_ignore_ascii_case(clean)
                    || p.bundle_name
                        .strip_suffix(".app")
                        .map_or(false, |b| b.eq_ignore_ascii_case(clean))
            })
            .cloned()
    }
    .ok_or("App is not installed (use 'brew install <id>' or App Store)")?;

    let result = match pkg_entry.id.as_str() {
        "hello-cli" => {
            let elf_bytes = fs::read(&format!("{}/bin/hello.elf", pkg_entry.bundle_path))
                .or_else(|| fs::read("/disk/bin/hello.elf"));
            if let Some(bytes) = elf_bytes {
                let exec_out = elf::run_elf(&bytes)?;
                LaunchResult::Output(format!(
                    "HelloApp.app exit={}\n{}",
                    exec_out.exit_code,
                    exec_out.stdout.trim_end()
                ))
            } else {
                LaunchResult::Output(String::from("HelloApp.app ready (no /disk/bin/hello.elf attached)"))
            }
        }
        "sysbench" => {
            let t0 = pit::ticks();
            let mut acc = 0u8;
            for iter in 0u8..64u8 {
                let msg = [b'W', b'M', b'O', b'S', iter];
                let d = sha256::digest(&msg);
                acc ^= d[0];
            }
            let elapsed_ms = pit::ticks().wrapping_sub(t0).saturating_mul(10);
            let p = pmm::stats();
            let h = heap::stats();
            LaunchResult::Output(format!(
                "SysBench Pro v1.2.0: 64x SHA-256 in {}ms (chk={:#04x}) | PMM {}/{} frames | Heap {} KiB",
                elapsed_ms,
                acc,
                p.free_frames,
                p.total_frames,
                h.used_bytes / 1024
            ))
        }
        "worldclock" => {
            let dt = rtc::read();
            let utc_m = (dt.hour as i32) * 60 + (dt.minute as i32);
            let fmt_tz = |offset_h: i32| -> (i32, i32) {
                let m = (utc_m + offset_h * 60).rem_euclid(1440);
                (m / 60, m % 60)
            };
            let (bj_h, bj_m) = fmt_tz(8);
            let (tyo_h, tyo_m) = fmt_tz(9);
            let (ny_h, ny_m) = fmt_tz(-5);
            LaunchResult::Output(format!(
                "WorldClock: UTC {:02}:{:02} | Beijing {:02}:{:02} | Tokyo {:02}:{:02} | NewYork {:02}:{:02}",
                dt.hour, dt.minute, bj_h, bj_m, tyo_h, tyo_m, ny_h, ny_m
            ))
        }
        "marknote" => LaunchResult::OpenFile(String::from("home/wmos/Documents/todo.md")),
        _ => {
            let custom_bin = format!("{}/bin/main.elf", pkg_entry.bundle_path);
            if let Some(bytes) = fs::read(&custom_bin) {
                let exec_out = elf::run_elf(&bytes)?;
                LaunchResult::Output(format!(
                    "{} exit={}\n{}",
                    pkg_entry.bundle_name,
                    exec_out.exit_code,
                    exec_out.stdout.trim_end()
                ))
            } else if let Some(spec) = find_spec(&pkg_entry.id) {
                if let Some(app_idx) = spec.launch_app_idx {
                    LaunchResult::OpenApp(app_idx)
                } else {
                    LaunchResult::Output(format!("Launched {}", pkg_entry.bundle_name))
                }
            } else {
                LaunchResult::Output(format!("Launched {}", pkg_entry.bundle_name))
            }
        }
    };

    serial_println!("[wmos] pkg launch {} ok", pkg_entry.id);
    Ok(result)
}
