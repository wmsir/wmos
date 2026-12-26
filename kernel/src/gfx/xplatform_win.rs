//! Cross-Platform Live Desktop GUI Windows (`v84.0.0` Wave 1).
//!
//! Mounts three native macOS Sequoia-styled floating window families directly on top of the
//! WMOS desktop compositor without disturbing default boot output when no window is open:
//! 1. **Win64 `.exe` Wine64 GUI Windows** backed by [`Wine64Subsystem`] (`USER32`/`GDI32` +
//!    pure-integer Q16.16 `D3D11` SwapChain `ARGB8888` surface).
//! 2. **Android `.apk` Phone Windows** backed by [`BinderIpcBus`] and [`AndroidSurfaceCanvas`]
//!    inside rounded titanium portrait phone chrome (status bar, close dot, gesture pill).
//! 3. **Wayland Native Client Windows** backed by [`WaylandWireCompositor`] and
//!    [`WaylandWireEncoder`] executing binary `wl_display`/`wl_registry`/`wl_shm`/`xdg_wm_base`/
//!    `xdg_toplevel` wire exchanges and mounting the committed `ARGB8888` shared-memory surface.
#![allow(dead_code)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::pit;
use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::boot_info::FramebufferInfo;
use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::color::{self, Color, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::user::pe_apk::{
    self, AndroidSurfaceCanvas, BinderIpcBus, BinderParcel, D3d11VertexQ16, DxgiSwapChainDesc,
    Win32Msg, Win32Rect, Win32WndClassExA, Wine64Subsystem, AMS_PUBLISH_ACTIVITY_RESULT,
    AMS_START_ACTIVITY, BC_TRANSACTION, BINDER_CONTEXT_MGR_HANDLE, BR_REPLY,
    BR_TRANSACTION_COMPLETE, PM_REMOVE, PS_SOLID, Q16_ONE, SF_COMMIT_TRANSACTION,
    SF_CREATE_SURFACE, SVC_MGR_GET_SERVICE, SW_SHOWNORMAL, TRANSPARENT,
};
use crate::user::wayland_sysroot::{
    DecodedWaylandEvent, WaylandWireCompositor, WaylandWireEncoder, WL_SHM_FORMAT_ARGB8888,
};

/// Maximum simultaneously mounted cross-platform live GUI windows.
pub const MAX_XPLAT_WINDOWS: usize = 8;

/// Win32 `WM_LBUTTONDOWN` mouse message identifier.
pub const WM_LBUTTONDOWN: u32 = 0x0201;

/// Win32 `WM_KEYDOWN` keyboard message identifier.
pub const WM_KEYDOWN: u32 = 0x0100;

const TITLEBAR_H: usize = 28;
const WIN_BORDER: usize = 2;
const WIN_RADIUS: usize = 12;

const PHONE_TOP_BEZEL: usize = 24;
const PHONE_BOT_BEZEL: usize = 18;
const PHONE_SIDE_BEZEL: usize = 8;
const PHONE_RADIUS: usize = 24;

const WINE_CLIENT_W: u32 = 300;
const WINE_CLIENT_H: u32 = 188;

const APK_SURFACE_W: u32 = 210;
const APK_SURFACE_H: u32 = 320;

const WL_SURFACE_W: u32 = 296;
const WL_SURFACE_H: u32 = 184;
const WL_COMP_MARGIN_X: usize = 16;
const WL_COMP_MARGIN_Y: usize = 12;

const CLOSE_BTN_DX: usize = 18;
const CLOSE_BTN_DY: usize = 14;
const CLOSE_BTN_HIT_R: usize = 9;

/// Discriminant for mounted cross-platform desktop GUI window backends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum XPlatWindowKind {
    Wine64Exe,
    AndroidApk,
    WaylandClient,
}

impl XPlatWindowKind {
    /// Short badge label shown in titlebar metadata.
    pub fn badge(self) -> &'static str {
        match self {
            Self::Wine64Exe => "WIN64",
            Self::AndroidApk => "APK",
            Self::WaylandClient => "WL",
        }
    }
}

struct Wine64Backend {
    subsystem: Wine64Subsystem,
    hwnd: u64,
    d3d_dev: u64,
    d3d_ctx: u64,
    swapchain: u64,
    rtv: u64,
    vb_handles: [u64; 3],
    exe_label: String,
    pe_summary: String,
    click_count: u32,
    key_count: u32,
    last_click: Option<(u32, u32)>,
    last_key: u8,
}

struct AndroidApkBackend {
    bus: BinderIpcBus,
    surface_id: u32,
    ams_handle: u32,
    sf_handle: u32,
    task_id: i32,
    pkg_name: String,
    activity_name: String,
    version_name: String,
    dex_steps: usize,
    frame_no: u32,
    tap_count: u32,
    key_count: u32,
    last_tap: Option<(u32, u32)>,
    last_key: u8,
}

struct WaylandBackend {
    compositor: WaylandWireCompositor,
    toplevel_id: u32,
    surface_id: u32,
    buffer_id: u32,
    shm_fd: i32,
    next_cb_id: u32,
    app_id: String,
    width: u32,
    height: u32,
    frame_no: u32,
    click_count: u32,
    key_count: u32,
    last_click: Option<(u32, u32)>,
    last_key: u8,
}

enum XPlatBackend {
    Wine64(Wine64Backend),
    AndroidApk(AndroidApkBackend),
    Wayland(WaylandBackend),
}

/// A single live floating cross-platform GUI window managed by [`XPlatformWindowManager`].
pub struct XPlatformWindow {
    pub id: u32,
    pub kind: XPlatWindowKind,
    pub title: String,
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    backend: XPlatBackend,
}

impl XPlatformWindow {
    /// Returns the `(cx, cy, cw, ch)` client viewport rect in screen coordinates.
    pub fn client_rect(&self) -> (usize, usize, usize, usize) {
        match self.kind {
            XPlatWindowKind::AndroidApk => (
                self.x + PHONE_SIDE_BEZEL,
                self.y + PHONE_TOP_BEZEL,
                self.w.saturating_sub(PHONE_SIDE_BEZEL * 2),
                self.h.saturating_sub(PHONE_TOP_BEZEL + PHONE_BOT_BEZEL),
            ),
            XPlatWindowKind::Wine64Exe | XPlatWindowKind::WaylandClient => (
                self.x + WIN_BORDER,
                self.y + TITLEBAR_H,
                self.w.saturating_sub(WIN_BORDER * 2),
                self.h.saturating_sub(TITLEBAR_H + WIN_BORDER),
            ),
        }
    }

    fn close_button_center(&self) -> (usize, usize) {
        match self.kind {
            XPlatWindowKind::AndroidApk => (self.x + 20, self.y + 12),
            XPlatWindowKind::Wine64Exe | XPlatWindowKind::WaylandClient => {
                (self.x + CLOSE_BTN_DX, self.y + CLOSE_BTN_DY)
            }
        }
    }

    fn titlebar_height(&self) -> usize {
        match self.kind {
            XPlatWindowKind::AndroidApk => PHONE_TOP_BEZEL,
            XPlatWindowKind::Wine64Exe | XPlatWindowKind::WaylandClient => TITLEBAR_H,
        }
    }

    fn hit_test_outer(&self, mx: usize, my: usize) -> bool {
        mx >= self.x && mx < self.x + self.w && my >= self.y && my < self.y + self.h
    }

    fn hit_test_close(&self, mx: usize, my: usize) -> bool {
        let (cx, cy) = self.close_button_center();
        let dx = mx.abs_diff(cx);
        let dy = my.abs_diff(cy);
        dx * dx + dy * dy <= CLOSE_BTN_HIT_R * CLOSE_BTN_HIT_R
    }

    fn hit_test_titlebar(&self, mx: usize, my: usize) -> bool {
        mx >= self.x
            && mx < self.x + self.w
            && my >= self.y
            && my < self.y + self.titlebar_height()
    }

    /// Computes a non-zero deterministic checksum across the live backend client surface pixels.
    pub fn client_pixel_checksum(&self) -> u64 {
        let mut h: u64 = 0xCBF2_9CE4_8422_2325;
        let step = 7usize;
        match &self.backend {
            XPlatBackend::Wine64(b) => {
                if let Some(pxs) = b.subsystem.window_pixels(b.hwnd) {
                    let mut i = 0usize;
                    while i < pxs.len() {
                        h ^= pxs[i] as u64;
                        h = h.wrapping_mul(0x0100_0000_01B3);
                        i += step;
                    }
                }
            }
            XPlatBackend::AndroidApk(b) => {
                if let Some(cv) = b.bus.surface_canvas(b.surface_id) {
                    let pxs = cv.pixels();
                    let mut i = 0usize;
                    while i < pxs.len() {
                        h ^= pxs[i] as u64;
                        h = h.wrapping_mul(0x0100_0000_01B3);
                        i += step;
                    }
                }
            }
            XPlatBackend::Wayland(b) => {
                let (fw, _) = b.compositor.framebuffer_size();
                let pxs = b.compositor.framebuffer();
                let cw = b.width as usize;
                let ch = b.height as usize;
                let mut py = 0usize;
                while py < ch {
                    let row = (WL_COMP_MARGIN_Y + py) * fw;
                    let mut px = 0usize;
                    while px < cw {
                        if let Some(&val) = pxs.get(row + WL_COMP_MARGIN_X + px) {
                            h ^= val as u64;
                            h = h.wrapping_mul(0x0100_0000_01B3);
                        }
                        px += 5;
                    }
                    py += 3;
                }
            }
        }
        h
    }
}

/// Manages up to [`MAX_XPLAT_WINDOWS`] live floating Win64, Android APK, and Wayland GUI windows.
pub struct XPlatformWindowManager {
    windows: Vec<XPlatformWindow>,
    next_id: u32,
    dragging: Option<(u32, usize, usize)>,
    cascade_idx: usize,
    focused: bool,
}

impl XPlatformWindowManager {
    /// Creates an empty cross-platform window manager (const-safe for static globals).
    pub const fn new() -> Self {
        Self {
            windows: Vec::new(),
            next_id: 1,
            dragging: None,
            cascade_idx: 0,
            focused: false,
        }
    }

    /// Returns the number of currently open cross-platform windows.
    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    /// Returns `true` when at least one cross-platform GUI window is open.
    pub fn has_active_windows(&self) -> bool {
        !self.windows.is_empty()
    }

    /// Looks up a mounted window by its assigned ID.
    pub fn get(&self, id: u32) -> Option<&XPlatformWindow> {
        self.windows.iter().find(|w| w.id == id)
    }

    /// Returns the currently focused (topmost) window ID, if any.
    pub fn focused_window_id(&self) -> Option<u32> {
        self.windows.last().map(|w| w.id)
    }

    /// Closes the window with `id`, returning `true` if a window was removed.
    pub fn close_window(&mut self, id: u32) -> bool {
        if let Some(pos) = self.windows.iter().position(|w| w.id == id) {
            self.windows.remove(pos);
            if self.dragging.map(|d| d.0) == Some(id) {
                self.dragging = None;
            }
            if self.windows.is_empty() {
                self.focused = false;
            }
            true
        } else {
            false
        }
    }

    /// Returns the dispatched Win32 message count for `message` on a Wine64 window.
    pub fn wine_message_count(&self, id: u32, message: u32) -> Option<usize> {
        let win = self.get(id)?;
        match &win.backend {
            XPlatBackend::Wine64(b) => Some(b.subsystem.dispatched_message_count(message)),
            _ => None,
        }
    }

    /// Returns the total interaction count (clicks/taps + keys) recorded by a window.
    pub fn interaction_count(&self, id: u32) -> Option<(u32, u32)> {
        let win = self.get(id)?;
        match &win.backend {
            XPlatBackend::Wine64(b) => Some((b.click_count, b.key_count)),
            XPlatBackend::AndroidApk(b) => Some((b.tap_count, b.key_count)),
            XPlatBackend::Wayland(b) => Some((b.click_count, b.key_count)),
        }
    }

    fn alloc_position(&mut self, win_w: usize, win_h: usize, screen_w: usize, screen_h: usize) -> (usize, usize) {
        let idx = self.cascade_idx;
        self.cascade_idx = self.cascade_idx.wrapping_add(1);
        let base_x = 84 + (idx % 6) * 38;
        let base_y = 54 + (idx % 5) * 28;
        let max_x = screen_w.saturating_sub(win_w + 8);
        let max_y = screen_h.saturating_sub(win_h + 48).max(28);
        (base_x.min(max_x), base_y.min(max_y))
    }

    fn raise_window(&mut self, id: u32) -> Option<usize> {
        let pos = self.windows.iter().position(|w| w.id == id)?;
        if pos + 1 != self.windows.len() {
            let win = self.windows.remove(pos);
            self.windows.push(win);
            Some(self.windows.len() - 1)
        } else {
            Some(pos)
        }
    }

    /// Opens a live Win64 `.exe` Wine64 GUI window, loading PE32+ bytes from VFS when `path` exists.
    pub fn open_wine_gui(&mut self, path: &str) -> Result<u32, &'static str> {
        let trimmed = path.trim();
        let file_bytes = if !trimmed.is_empty() {
            fs::read(trimmed)
        } else {
            None
        };
        self.open_wine_gui_with_bytes(trimmed, file_bytes.as_deref())
    }

    /// Opens a live Win64 `.exe` Wine64 GUI window using caller-supplied PE32+ bytes (lock-safe).
    pub fn open_wine_gui_with_bytes(
        &mut self,
        path: &str,
        pe_bytes_opt: Option<&[u8]>,
    ) -> Result<u32, &'static str> {
        if self.windows.len() >= MAX_XPLAT_WINDOWS {
            return Err("Too many open cross-platform windows (max 8)");
        }
        let trimmed = path.trim();
        let is_demo = pe_bytes_opt.is_none();
        let demo_buf;
        let bytes = if let Some(b) = pe_bytes_opt {
            b
        } else {
            demo_buf = pe_apk::build_demo_win64_exe("WMOS Wine64 GUI Live", Some("Wine64 D3D11"));
            demo_buf.as_slice()
        };

        let argv_name = if trimmed.is_empty() {
            "demo_win64.exe"
        } else {
            trimmed
        };
        let rep = pe_apk::run_pe32plus_container(bytes, &[argv_name])?;
        let title = rep
            .window_title
            .clone()
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| {
                if trimmed.is_empty() {
                    String::from("Wine64 Demo")
                } else {
                    String::from(file_basename(trimmed))
                }
            });
        let exe_label = if is_demo && trimmed.is_empty() {
            String::from("demo_win64.exe (D3D11)")
        } else {
            String::from(file_basename(trimmed))
        };
        let pe_summary = format!(
            "base=0x{:x} imp={} exit={}",
            rep.loaded_base, rep.imports_resolved, rep.exit_code
        );

        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let (x, y) = self.alloc_position(
            WINE_CLIENT_W as usize + WIN_BORDER * 2,
            WINE_CLIENT_H as usize + TITLEBAR_H + WIN_BORDER,
            1024,
            768,
        );

        let mut subsystem = Wine64Subsystem::new(0x2000 + id, 0x2010 + id, rep.loaded_base, argv_name);
        let atom = subsystem.register_class_ex_a(Win32WndClassExA {
            class_name: String::from("WmosWine64GuiClass"),
            style: 0x0003,
            bg_colorref: pe_apk::win32_rgb(18, 25, 42),
        });
        if atom == 0 {
            return Err("Wine64 RegisterClassExA failed");
        }
        let hwnd = subsystem.create_window_ex_a(
            0,
            "WmosWine64GuiClass",
            &title,
            0x10CF_0000,
            x as i32,
            y as i32,
            WINE_CLIENT_W,
            WINE_CLIENT_H,
        )?;
        let _ = subsystem.show_window(hwnd, SW_SHOWNORMAL);
        while let Some(msg) = subsystem.peek_message_a(hwnd, PM_REMOVE) {
            subsystem.dispatch_message_a(&msg);
        }

        let (d3d_dev, d3d_ctx, swapchain) =
            subsystem.d3d11_create_device_and_swap_chain(DxgiSwapChainDesc {
                output_hwnd: hwnd,
                width: 0,
                height: 0,
                buffer_count: 2,
            })?;
        let rtv = subsystem.d3d11_create_render_target_view(d3d_dev, swapchain)?;
        let vb0 = subsystem.d3d11_create_buffer(d3d_dev, &build_wine_triangle_vertices(0))?;
        let vb1 = subsystem.d3d11_create_buffer(d3d_dev, &build_wine_triangle_vertices(1))?;
        let vb2 = subsystem.d3d11_create_buffer(d3d_dev, &build_wine_triangle_vertices(2))?;
        let _ = subsystem.d3d11_ia_set_vertex_buffers(
            d3d_ctx,
            0,
            vb0,
            core::mem::size_of::<D3d11VertexQ16>() as u32,
            0,
        );

        let mut backend = Wine64Backend {
            subsystem,
            hwnd,
            d3d_dev,
            d3d_ctx,
            swapchain,
            rtv,
            vb_handles: [vb0, vb1, vb2],
            exe_label,
            pe_summary,
            click_count: 0,
            key_count: 0,
            last_click: None,
            last_key: 0,
        };
        repaint_wine_surface(&mut backend);

        self.windows.push(XPlatformWindow {
            id,
            kind: XPlatWindowKind::Wine64Exe,
            title,
            x,
            y,
            w: WINE_CLIENT_W as usize + WIN_BORDER * 2,
            h: WINE_CLIENT_H as usize + TITLEBAR_H + WIN_BORDER,
            backend: XPlatBackend::Wine64(backend),
        });
        self.focused = true;
        Ok(id)
    }

    /// Opens a live Android `.apk` phone window, loading APK bytes from VFS when `path` exists.
    pub fn open_apk_gui(&mut self, path: &str) -> Result<u32, &'static str> {
        let trimmed = path.trim();
        let file_bytes = if !trimmed.is_empty() {
            fs::read(trimmed)
        } else {
            None
        };
        self.open_apk_gui_with_bytes(trimmed, file_bytes.as_deref())
    }

    /// Opens a live Android `.apk` phone window using caller-supplied APK bytes (lock-safe).
    pub fn open_apk_gui_with_bytes(
        &mut self,
        path: &str,
        apk_bytes_opt: Option<&[u8]>,
    ) -> Result<u32, &'static str> {
        if self.windows.len() >= MAX_XPLAT_WINDOWS {
            return Err("Too many open cross-platform windows (max 8)");
        }
        let trimmed = path.trim();
        let demo_buf;
        let bytes = if let Some(b) = apk_bytes_opt {
            b
        } else {
            demo_buf = pe_apk::build_demo_android_apk("com.wmos.android", "Android Live");
            demo_buf.as_slice()
        };

        let rep = pe_apk::run_apk_dex_container(bytes)?;
        let title = rep
            .activity_title
            .clone()
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| {
                if trimmed.is_empty() {
                    String::from("Android App")
                } else {
                    String::from(file_basename(trimmed))
                }
            });

        let mut bus = BinderIpcBus::new();
        let ams_handle = binder_lookup_service(&mut bus, "activity")?;
        let sf_handle = binder_lookup_service(&mut bus, "SurfaceFlinger")?;

        let mut start_p = BinderParcel::new();
        start_p.write_interface_token("android.app.IActivityManager");
        start_p.write_string16(&rep.package_name);
        start_p.write_string16(&rep.main_activity);
        let mut start_tx =
            bus.transact(BC_TRANSACTION, ams_handle, AMS_START_ACTIVITY, 0, &start_p)?;
        if start_tx.return_protocol.as_slice() != [BR_TRANSACTION_COMPLETE, BR_REPLY]
            || start_tx.status != 0
            || start_tx.reply.read_i32()? != 0
        {
            return Err("Binder IActivityManager::startActivity failed");
        }
        let task_id = start_tx.reply.read_i32()?;

        let mut sf_p = BinderParcel::new();
        sf_p.write_interface_token("android.ui.ISurfaceComposer");
        sf_p.write_string16(&rep.package_name);
        sf_p.write_i32(APK_SURFACE_W as i32);
        sf_p.write_i32(APK_SURFACE_H as i32);
        let mut sf_tx =
            bus.transact(BC_TRANSACTION, sf_handle, SF_CREATE_SURFACE, 0, &sf_p)?;
        if sf_tx.status != 0 || sf_tx.reply.read_i32()? != 0 {
            return Err("Binder SurfaceFlinger::createSurface failed");
        }
        let surface_id = sf_tx.reply.read_u32()?;

        let mut backend = AndroidApkBackend {
            bus,
            surface_id,
            ams_handle,
            sf_handle,
            task_id,
            pkg_name: rep.package_name,
            activity_name: rep.main_activity,
            version_name: rep.version_name,
            dex_steps: rep.instructions_executed,
            frame_no: 0,
            tap_count: 0,
            key_count: 0,
            last_tap: None,
            last_key: 0,
        };
        repaint_apk_surface(&mut backend)?;

        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let outer_w = APK_SURFACE_W as usize + PHONE_SIDE_BEZEL * 2;
        let outer_h = APK_SURFACE_H as usize + PHONE_TOP_BEZEL + PHONE_BOT_BEZEL;
        let (x, y) = self.alloc_position(outer_w, outer_h, 1024, 768);
        self.windows.push(XPlatformWindow {
            id,
            kind: XPlatWindowKind::AndroidApk,
            title,
            x,
            y,
            w: outer_w,
            h: outer_h,
            backend: XPlatBackend::AndroidApk(backend),
        });
        self.focused = true;
        Ok(id)
    }

    /// Opens a native Wayland client window executing real `wl_display`/`wl_shm`/`xdg_toplevel` wire traffic.
    pub fn open_wayland_window(&mut self, title: &str) -> Result<u32, &'static str> {
        if self.windows.len() >= MAX_XPLAT_WINDOWS {
            return Err("Too many open cross-platform windows (max 8)");
        }
        let clean_title = if title.trim().is_empty() {
            "Wayland Client"
        } else {
            title.trim()
        };
        let app_id = "org.wmos.wayland.toplevel";

        let cw = WL_SURFACE_W as usize;
        let ch = WL_SURFACE_H as usize;
        let stride = cw * 4;
        let pool_bytes = stride * ch;
        let mut comp = WaylandWireCompositor::new(
            cw + WL_COMP_MARGIN_X * 2,
            ch + WL_COMP_MARGIN_Y * 2,
            0xFF0F_172A,
        );
        let mut enc = WaylandWireEncoder::new();

        // Step 1: Registry discovery + sync barrier.
        enc.wl_display_get_registry(2);
        enc.wl_display_sync(3);
        let (w1, f1) = enc.take();
        let ev1_raw = comp
            .process_client_stream(&w1, &f1)
            .map_err(|_| "Wayland registry wire exchange failed")?;
        let ev1 = comp
            .decode_server_events(&ev1_raw)
            .map_err(|_| "Wayland registry event decode failed")?;
        if !ev1
            .iter()
            .any(|e| matches!(e, DecodedWaylandEvent::CallbackDone { callback_id: 3, .. }))
        {
            return Err("Wayland wl_display.sync callback missing");
        }

        // Step 2: Bind compositor, shm, xdg_wm_base and create xdg_toplevel surface.
        enc.wl_registry_bind(2, 1, "wl_compositor", 5, 4);
        enc.wl_registry_bind(2, 2, "wl_shm", 1, 5);
        enc.wl_registry_bind(2, 3, "xdg_wm_base", 3, 6);
        enc.wl_compositor_create_surface(4, 7);
        enc.xdg_wm_base_get_xdg_surface(6, 8, 7);
        enc.xdg_surface_get_toplevel(8, 9);
        enc.xdg_toplevel_set_title(9, clean_title);
        enc.xdg_toplevel_set_app_id(9, app_id);
        let (w2, f2) = enc.take();
        let ev2_raw = comp
            .process_client_stream(&w2, &f2)
            .map_err(|_| "Wayland xdg_toplevel creation failed")?;
        let ev2 = comp
            .decode_server_events(&ev2_raw)
            .map_err(|_| "Wayland xdg_surface configure decode failed")?;
        let serial = ev2
            .iter()
            .find_map(|e| match e {
                DecodedWaylandEvent::XdgSurfaceConfigure {
                    xdg_surface_id: 8,
                    serial,
                } => Some(*serial),
                _ => None,
            })
            .ok_or("Wayland missing xdg_surface.configure serial")?;

        // Step 3: Allocate SCM_RIGHTS memfd, paint ARGB8888 surface, ack_configure, attach, commit.
        let shm_fd = comp
            .create_shm_memfd("wmos-wl-client", pool_bytes)
            .map_err(|_| "Wayland memfd allocation failed")?;
        paint_wayland_shm_surface(&mut comp, shm_fd, cw, ch, 0, None, 0)?;

        enc.wl_shm_create_pool(5, 10, shm_fd, pool_bytes as i32);
        enc.wl_shm_pool_create_buffer(
            10,
            11,
            0,
            cw as i32,
            ch as i32,
            stride as i32,
            WL_SHM_FORMAT_ARGB8888,
        );
        enc.xdg_surface_ack_configure(8, serial);
        enc.wl_surface_attach(7, 11, 0, 0);
        enc.wl_surface_damage(7, 0, 0, cw as i32, ch as i32);
        enc.wl_surface_frame(7, 12);
        enc.wl_surface_commit(7);
        let (w3, f3) = enc.take();
        let ev3_raw = comp
            .process_client_stream(&w3, &f3)
            .map_err(|_| "Wayland wl_surface.commit failed")?;
        let ev3 = comp
            .decode_server_events(&ev3_raw)
            .map_err(|_| "Wayland commit event decode failed")?;
        if !ev3
            .iter()
            .any(|e| matches!(e, DecodedWaylandEvent::BufferRelease { buffer_id: 11 }))
        {
            return Err("Wayland missing wl_buffer.release event");
        }

        let resolved_title = String::from(comp.toplevel_title(9).unwrap_or(clean_title));
        let resolved_app_id = String::from(comp.toplevel_app_id(9).unwrap_or(app_id));

        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let outer_w = cw + WIN_BORDER * 2;
        let outer_h = ch + TITLEBAR_H + WIN_BORDER;
        let (x, y) = self.alloc_position(outer_w, outer_h, 1024, 768);
        self.windows.push(XPlatformWindow {
            id,
            kind: XPlatWindowKind::WaylandClient,
            title: resolved_title,
            x,
            y,
            w: outer_w,
            h: outer_h,
            backend: XPlatBackend::Wayland(WaylandBackend {
                compositor: comp,
                toplevel_id: 9,
                surface_id: 7,
                buffer_id: 11,
                shm_fd,
                next_cb_id: 13,
                app_id: resolved_app_id,
                width: WL_SURFACE_W,
                height: WL_SURFACE_H,
                frame_no: 1,
                click_count: 0,
                key_count: 0,
                last_click: None,
                last_key: 0,
            }),
        });
        self.focused = true;
        Ok(id)
    }

    /// Renders all mounted cross-platform windows back-to-front onto `fb`.
    /// Performs zero writes when no windows are open.
    pub fn render_all(&self, fb: &mut Framebuffer, pal: ThemePalette, _macos_style: bool) {
        if self.windows.is_empty() {
            return;
        }
        let last_idx = self.windows.len() - 1;
        for (idx, win) in self.windows.iter().enumerate() {
            let focused = idx == last_idx;
            render_window(fb, win, pal, focused);
        }
    }

    /// Handles a left mouse-down event at `(mx, my)` on a screen of size `(screen_w, screen_h)`.
    /// Returns `true` when the event hit and was consumed by a cross-platform window.
    pub fn handle_mouse_down(
        &mut self,
        mx: usize,
        my: usize,
        screen_w: usize,
        screen_h: usize,
    ) -> bool {
        let hit_pos = self
            .windows
            .iter()
            .rposition(|w| w.hit_test_outer(mx, my));
        let Some(pos) = hit_pos else {
            self.focused = false;
            return false;
        };
        let win_id = self.windows[pos].id;

        if self.windows[pos].hit_test_close(mx, my) {
            self.windows.remove(pos);
            if self.dragging.map(|d| d.0) == Some(win_id) {
                self.dragging = None;
            }
            if self.windows.is_empty() {
                self.focused = false;
            }
            return true;
        }

        let Some(top_idx) = self.raise_window(win_id) else {
            return false;
        };
        self.focused = true;
        let win = &mut self.windows[top_idx];
        win.x = win.x.min(screen_w.saturating_sub(win.w).max(0));
        win.y = win.y.min(screen_h.saturating_sub(32).max(0));

        if win.hit_test_titlebar(mx, my) {
            self.dragging = Some((win.id, mx.saturating_sub(win.x), my.saturating_sub(win.y)));
            return true;
        }

        // Forward client-area click into the live subsystem backend.
        let (cx, cy, cw, ch) = win.client_rect();
        if mx >= cx && mx < cx + cw && my >= cy && my < cy + ch {
            let lx = (mx - cx) as u32;
            let ly = (my - cy) as u32;
            match &mut win.backend {
                XPlatBackend::Wine64(b) => {
                    b.click_count = b.click_count.wrapping_add(1);
                    b.last_click = Some((lx, ly));
                    let lparam = (((ly as i64) & 0xFFFF) << 16) | ((lx as i64) & 0xFFFF);
                    let msg = Win32Msg {
                        hwnd: b.hwnd,
                        message: WM_LBUTTONDOWN,
                        wparam: 1,
                        lparam,
                        time: (pit::ticks() & 0xFFFF_FFFF) as u32,
                    };
                    b.subsystem.dispatch_message_a(&msg);
                    repaint_wine_surface(b);
                }
                XPlatBackend::AndroidApk(b) => {
                    b.tap_count = b.tap_count.wrapping_add(1);
                    b.last_tap = Some((lx, ly));
                    let mut p = BinderParcel::new();
                    p.write_interface_token("android.app.IActivityManager");
                    p.write_i32(b.task_id);
                    p.write_i32(b.tap_count as i32);
                    let _ = b.bus.transact(
                        BC_TRANSACTION,
                        b.ams_handle,
                        AMS_PUBLISH_ACTIVITY_RESULT,
                        0,
                        &p,
                    );
                    let _ = repaint_apk_surface(b);
                }
                XPlatBackend::Wayland(b) => {
                    b.click_count = b.click_count.wrapping_add(1);
                    b.last_click = Some((lx, ly));
                    let _ = commit_wayland_update(b);
                }
            }
        }
        true
    }

    /// Handles mouse motion during an active titlebar drag.
    /// Returns `true` when a window moved and a redraw is required.
    pub fn handle_mouse_move(
        &mut self,
        mx: usize,
        my: usize,
        screen_w: usize,
        screen_h: usize,
    ) -> bool {
        let Some((drag_id, dx, dy)) = self.dragging else {
            return false;
        };
        let Some(win) = self.windows.iter_mut().find(|w| w.id == drag_id) else {
            self.dragging = None;
            return false;
        };
        let max_x = screen_w.saturating_sub(win.w);
        let max_y = screen_h.saturating_sub(36);
        let nx = mx.saturating_sub(dx).min(max_x);
        let ny = my.saturating_sub(dy).max(24).min(max_y.max(24));
        if nx != win.x || ny != win.y {
            win.x = nx;
            win.y = ny;
            true
        } else {
            false
        }
    }

    /// Releases any active cross-platform window drag.
    pub fn handle_mouse_up(&mut self) -> bool {
        self.dragging.take().is_some()
    }

    /// Forwards a keyboard event to the focused (topmost) cross-platform window.
    /// Returns `true` when a window was focused and consumed the key event.
    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        if !self.focused {
            return false;
        }
        let Some(win) = self.windows.last_mut() else {
            self.focused = false;
            return false;
        };
        let vk = key_event_to_vk(ev);
        if vk == 0 {
            return false;
        }
        match &mut win.backend {
            XPlatBackend::Wine64(b) => {
                b.key_count = b.key_count.wrapping_add(1);
                b.last_key = vk;
                let msg = Win32Msg {
                    hwnd: b.hwnd,
                    message: WM_KEYDOWN,
                    wparam: vk as u64,
                    lparam: 0,
                    time: (pit::ticks() & 0xFFFF_FFFF) as u32,
                };
                b.subsystem.dispatch_message_a(&msg);
                repaint_wine_surface(b);
            }
            XPlatBackend::AndroidApk(b) => {
                b.key_count = b.key_count.wrapping_add(1);
                b.last_key = vk;
                let _ = repaint_apk_surface(b);
            }
            XPlatBackend::Wayland(b) => {
                b.key_count = b.key_count.wrapping_add(1);
                b.last_key = vk;
                let _ = commit_wayland_update(b);
            }
        }
        true
    }
}

// ----------------------------------------------------------------------------
// Backend Painting Helpers (Pure-Integer, Zero Floating Point)
// ----------------------------------------------------------------------------

fn file_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn key_event_to_vk(ev: KeyEvent) -> u8 {
    match ev {
        KeyEvent::Char(b) => b.to_ascii_uppercase(),
        KeyEvent::Enter => 0x0D,
        KeyEvent::Backspace => 0x08,
        KeyEvent::Tab => 0x09,
        KeyEvent::Escape => 0x1B,
        KeyEvent::Left => 0x25,
        KeyEvent::Up => 0x26,
        KeyEvent::Right => 0x27,
        KeyEvent::Down => 0x28,
        KeyEvent::Delete => 0x2E,
        _ => 0,
    }
}

fn binder_lookup_service(bus: &mut BinderIpcBus, name: &str) -> Result<u32, &'static str> {
    let mut p = BinderParcel::new();
    p.write_interface_token("android.os.IServiceManager");
    p.write_string16(name);
    let tx = bus.transact(
        BC_TRANSACTION,
        BINDER_CONTEXT_MGR_HANDLE,
        SVC_MGR_GET_SERVICE,
        0,
        &p,
    )?;
    if tx.return_protocol.as_slice() != [BR_TRANSACTION_COMPLETE, BR_REPLY] || tx.status != 0 {
        return Err("Binder IServiceManager lookup failed");
    }
    let mut rp = tx.reply;
    if rp.read_i32()? != 0 {
        return Err("Binder IServiceManager returned non-zero status");
    }
    let h = rp.read_u32()?;
    if h == 0 {
        return Err("Binder service not registered");
    }
    Ok(h)
}

fn build_wine_triangle_vertices(phase: u32) -> [D3d11VertexQ16; 3] {
    let shift = ((phase % 6) as i32) * 14 - 35;
    let cw = WINE_CLIENT_W as i32;
    let top_x = (cw / 2 + shift).clamp(50, cw - 50);
    let c_r = match phase % 3 {
        0 => (Q16_ONE, 12_288, 24_576),
        1 => (16_384, Q16_ONE, 40_960),
        _ => (24_576, 32_768, Q16_ONE),
    };
    [
        D3d11VertexQ16 {
            x_q16: top_x * Q16_ONE,
            y_q16: 66 * Q16_ONE,
            z_q16: Q16_ONE / 4,
            r_q16: c_r.0,
            g_q16: c_r.1,
            b_q16: c_r.2,
            a_q16: Q16_ONE,
        },
        D3d11VertexQ16 {
            x_q16: 54 * Q16_ONE,
            y_q16: 146 * Q16_ONE,
            z_q16: Q16_ONE / 2,
            r_q16: 12_288,
            g_q16: Q16_ONE,
            b_q16: 24_576,
            a_q16: Q16_ONE,
        },
        D3d11VertexQ16 {
            x_q16: (cw - 54) * Q16_ONE,
            y_q16: 146 * Q16_ONE,
            z_q16: Q16_ONE / 2,
            r_q16: 20_480,
            g_q16: 24_576,
            b_q16: Q16_ONE,
            a_q16: Q16_ONE,
        },
    ]
}

fn repaint_wine_surface(b: &mut Wine64Backend) {
    if let Ok((hdc, ps)) = b.subsystem.begin_paint(b.hwnd) {
        let bg = b.subsystem.create_solid_brush(pe_apk::win32_rgb(18, 26, 44));
        let card = b.subsystem.create_solid_brush(pe_apk::win32_rgb(28, 42, 68));
        let pen = b
            .subsystem
            .create_pen(PS_SOLID, 1, pe_apk::win32_rgb(56, 189, 248));
        let _ = b.subsystem.fill_rect(hdc, ps.rc_paint, bg);
        let prev_b = b.subsystem.select_object(hdc, card);
        let prev_p = b.subsystem.select_object(hdc, pen);
        let _ = b
            .subsystem
            .rectangle(hdc, 6, 4, (WINE_CLIENT_W as i32) - 10, 48);
        let _ = b.subsystem.set_bk_mode(hdc, TRANSPARENT);
        let _ = b
            .subsystem
            .set_text_color(hdc, pe_apk::win32_rgb(56, 189, 248));
        let _ = b.subsystem.text_out_a(hdc, 12, 10, &b.exe_label);
        let _ = b
            .subsystem
            .set_text_color(hdc, pe_apk::win32_rgb(226, 232, 240));
        let _ = b.subsystem.text_out_a(hdc, 12, 22, &b.pe_summary);
        let _ = b
            .subsystem
            .set_text_color(hdc, pe_apk::win32_rgb(250, 204, 21));
        let status = if let Some((cx, cy)) = b.last_click {
            format!(
                "WM_LBTN:{} ({},{}) KEY:{}",
                b.click_count, cx, cy, b.key_count
            )
        } else if b.key_count > 0 {
            format!("KEY:{} VK=0x{:02X} D3D11 OK", b.key_count, b.last_key)
        } else {
            String::from("USER32/GDI32 + D3D11 Q16")
        };
        let _ = b.subsystem.text_out_a(hdc, 12, 34, &status);
        let _ = b
            .subsystem
            .rectangle(hdc, 6, 152, (WINE_CLIENT_W as i32) - 10, 166);
        let _ = b
            .subsystem
            .set_text_color(hdc, pe_apk::win32_rgb(134, 239, 172));
        let _ = b
            .subsystem
            .text_out_a(hdc, 12, 155, "Click canvas -> WM_LBUTTONDOWN");
        let _ = b.subsystem.select_object(hdc, prev_b);
        let _ = b.subsystem.select_object(hdc, prev_p);
        let _ = b.subsystem.delete_object(bg);
        let _ = b.subsystem.delete_object(card);
        let _ = b.subsystem.delete_object(pen);
        let _ = b.subsystem.end_paint(b.hwnd, &ps);
    }

    // Select pre-allocated animated vertex buffer for the current phase (no handle leak).
    let phase = b.click_count.wrapping_add(b.key_count);
    let _ = b.d3d_dev;
    let vb = b.vb_handles[(phase as usize) % b.vb_handles.len()];
    let _ = b.subsystem.d3d11_ia_set_vertex_buffers(
        b.d3d_ctx,
        0,
        vb,
        core::mem::size_of::<D3d11VertexQ16>() as u32,
        0,
    );
    let clear_b = if (phase & 1) == 0 { 16_384 } else { 28_672 };
    let _ = b
        .subsystem
        .d3d11_clear_render_target_view(b.d3d_ctx, b.rtv, [0, 8_192, clear_b, 0]);
    let _ = b.subsystem.d3d11_draw(b.d3d_ctx, 3, 0);
    let _ = b.subsystem.dxgi_swap_chain_present(b.swapchain, 1);

    // Ensure the footer status hint stays legible even after DXGI SwapChain present.
    if let Some((lx, ly)) = b.last_click {
        if let Ok((hdc, ps)) = b.subsystem.begin_paint(b.hwnd) {
            let dot = b
                .subsystem
                .create_solid_brush(pe_apk::win32_rgb(250, 204, 21));
            let rx = (lx as i32).clamp(6, (WINE_CLIENT_W as i32) - 12);
            let ry = (ly as i32).clamp(52, (WINE_CLIENT_H as i32) - 34);
            let _ = b.subsystem.fill_rect(
                hdc,
                Win32Rect {
                    left: rx - 3,
                    top: ry - 3,
                    right: rx + 3,
                    bottom: ry + 3,
                },
                dot,
            );
            let _ = b.subsystem.delete_object(dot);
            let _ = b.subsystem.end_paint(b.hwnd, &ps);
        }
    }
}

fn repaint_apk_surface(b: &mut AndroidApkBackend) -> Result<(), &'static str> {
    let w = APK_SURFACE_W as i32;
    let (sb_h, _) = b
        .bus
        .surface_canvas(b.surface_id)
        .map(AndroidSurfaceCanvas::system_bar_heights)
        .unwrap_or((14, 14));
    let top = sb_h as i32;

    if let Some(cv) = b.bus.surface_canvas_mut(b.surface_id) {
        cv.draw_color(0xFF0F_172A);
        // Header Material You card
        cv.draw_round_rect(10, top + 10, w - 10, top + 76, 12, 0xFF1E_293B);
        cv.draw_round_rect(18, top + 20, 50, top + 52, 8, 0xFF10_B981);
        cv.draw_text("APK", 22, top + 32, 0xFF05_2E16);
        cv.draw_text(&truncate_ascii(&b.pkg_name, 16), 58, top + 24, 0xFFF8_FAFC);
        let ver_line = format!("v{} task#{}", truncate_ascii(&b.version_name, 6), b.task_id);
        cv.draw_text(&ver_line, 58, top + 40, 0xFF94_A3B8);
        cv.draw_text(
            &truncate_ascii(&b.activity_name, 22),
            18,
            top + 58,
            0xFF38_BDF8,
        );

        // Status & Binder Telemetry card
        cv.draw_round_rect(10, top + 88, w - 10, top + 178, 12, 0xFF17_2554);
        cv.draw_text("BINDER IPC ACTIVE", 20, top + 100, 0xFF60_A5FA);
        cv.draw_line(20, top + 114, w - 20, top + 114, 0xFF1E_40AF);
        let dex_str = format!("DEX steps: {}", b.dex_steps);
        cv.draw_text(&dex_str, 20, top + 124, 0xFFE2_E8F0);
        let frm_str = format!("SF frame:  #{}", b.frame_no + 1);
        cv.draw_text(&frm_str, 20, top + 140, 0xFF93_C5FD);
        let tap_str = format!("Taps: {}  Keys: {}", b.tap_count, b.key_count);
        cv.draw_text(&tap_str, 20, top + 156, 0xFFFDE047);

        // Interactive action button
        let btn_color = if (b.tap_count & 1) == 0 {
            0xFF05_9669
        } else {
            0xFF02_84C7
        };
        cv.draw_round_rect(20, top + 196, w - 20, top + 234, 14, btn_color);
        cv.draw_text("TAP BINDER PING", 45, top + 211, 0xFFFF_FFFF);

        if b.key_count > 0 {
            let k_str = format!("Last VK: 0x{:02X}", b.last_key);
            cv.draw_text(&k_str, 20, top + 250, 0xFF86_EFAC);
        } else {
            cv.draw_text("Touch screen ready", 26, top + 250, 0xFF94_A3B8);
        }

        if let Some((tx, ty)) = b.last_tap {
            let rx = tx as i32;
            let ry = ty as i32;
            cv.draw_round_rect(rx - 8, ry - 8, rx + 8, ry + 8, 8, 0xAA38_BDF8);
        }
    }

    let mut commit_p = BinderParcel::new();
    commit_p.write_interface_token("android.ui.ISurfaceComposer");
    commit_p.write_u32(b.surface_id);
    let mut tx = b.bus.transact(
        BC_TRANSACTION,
        b.sf_handle,
        SF_COMMIT_TRANSACTION,
        0,
        &commit_p,
    )?;
    if tx.status == 0 && tx.reply.read_i32()? == 0 {
        b.frame_no = tx.reply.read_u32()?;
    }
    Ok(())
}

fn paint_wayland_shm_surface(
    comp: &mut WaylandWireCompositor,
    shm_fd: i32,
    cw: usize,
    ch: usize,
    frame_no: u32,
    last_click: Option<(u32, u32)>,
    key_count: u32,
) -> Result<(), &'static str> {
    let stride = cw * 4;
    let accent = match (frame_no.wrapping_add(key_count)) % 3 {
        0 => 0xFF38_BDF8u32,
        1 => 0xFFA8_55F7u32,
        _ => 0xFF10_B981u32,
    };
    let mut row = alloc::vec![0u32; cw];
    for py in 0..ch {
        let is_border = py == 0 || py + 1 == ch;
        let is_header = py > 0 && py < 30;
        for (px, dst) in row.iter_mut().enumerate() {
            let x_border = px == 0 || px + 1 == cw;
            let mut c = if is_border || x_border {
                accent
            } else if is_header {
                0xFF1E_293B
            } else {
                // Subtle slate vertical gradient without floating point.
                let r = 15 + ((py * 12) / ch.max(1)) as u32;
                let g = 23 + ((py * 18) / ch.max(1)) as u32;
                let bl = 42 + ((py * 24) / ch.max(1)) as u32;
                0xFF00_0000 | (r << 16) | (g << 8) | bl
            };

            // Adwaita-inspired Wayland card & animated bar graph inside wl_shm.
            if py >= 42 && py < 128 && px >= 16 && px < cw - 16 {
                let card_edge = py == 42 || py == 127 || px == 16 || px == cw - 17;
                c = if card_edge { 0xFF47_5569 } else { 0xFF11_1827 };
                let bar_zone = px >= 32 && px < cw - 32 && py >= 56 && py < 114;
                if bar_zone {
                    let rel_x = px - 32;
                    let slot = rel_x / 24;
                    let within = rel_x % 24;
                    if within < 14 {
                        let bar_h = 18 + (((slot as u32) * 13 + frame_no * 7) % 38) as usize;
                        if py >= 114 - bar_h {
                            c = if (slot & 1) == 0 { accent } else { 0xFF60_A5FA };
                        }
                    }
                }
            }

            if let Some((cx, cy)) = last_click {
                let dx = px.abs_diff(cx as usize);
                let dy = py.abs_diff(cy as usize);
                if dx * dx + dy * dy <= 49 {
                    c = 0xFFFA_CC15;
                }
            }
            *dst = c;
        }
        let mut raw = Vec::with_capacity(stride);
        for &px in &row {
            raw.extend_from_slice(&px.to_le_bytes());
        }
        comp.write_shm_memfd(shm_fd, py * stride, &raw)
            .map_err(|_| "Wayland memfd write failed")?;
    }
    Ok(())
}

fn commit_wayland_update(b: &mut WaylandBackend) -> Result<(), &'static str> {
    let cw = b.width as usize;
    let ch = b.height as usize;
    b.frame_no = b.frame_no.wrapping_add(1);
    paint_wayland_shm_surface(
        &mut b.compositor,
        b.shm_fd,
        cw,
        ch,
        b.frame_no,
        b.last_click,
        b.key_count,
    )?;
    let cb_id = b.next_cb_id;
    b.next_cb_id = b.next_cb_id.wrapping_add(1).max(13);
    let mut enc = WaylandWireEncoder::new();
    enc.wl_surface_attach(b.surface_id, b.buffer_id, 0, 0);
    enc.wl_surface_damage(b.surface_id, 0, 0, cw as i32, ch as i32);
    enc.wl_surface_frame(b.surface_id, cb_id);
    enc.wl_surface_commit(b.surface_id);
    let (wire, fds) = enc.take();
    let _ = b
        .compositor
        .process_client_stream(&wire, &fds)
        .map_err(|_| "Wayland update commit failed")?;
    Ok(())
}

fn truncate_ascii(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in s.chars().take(max_chars) {
        out.push(ch);
    }
    out
}

// ----------------------------------------------------------------------------
// macOS Sequoia Floating Window Chrome & Blit Renderer
// ----------------------------------------------------------------------------

fn render_window(fb: &mut Framebuffer, win: &XPlatformWindow, pal: ThemePalette, focused: bool) {
    let is_light = pal.dock_bg.r > 180;
    let shadow_alpha = if focused { 148 } else { 96 };

    match win.kind {
        XPlatWindowKind::AndroidApk => render_android_phone(fb, win, shadow_alpha, focused),
        XPlatWindowKind::Wine64Exe | XPlatWindowKind::WaylandClient => {
            render_macos_window(fb, win, pal, is_light, shadow_alpha, focused);
        }
    }
}

fn render_macos_window(
    fb: &mut Framebuffer,
    win: &XPlatformWindow,
    pal: ThemePalette,
    is_light: bool,
    shadow_alpha: u8,
    focused: bool,
) {
    fb.draw_soft_shadow(
        win.x,
        win.y,
        win.w,
        win.h,
        WIN_RADIUS,
        if focused { 16 } else { 10 },
        if focused { 8 } else { 5 },
        shadow_alpha,
    );

    let frame_bg = if is_light {
        Color::rgb(241, 245, 249)
    } else {
        Color::rgb(24, 30, 44)
    };
    let tb_top = if focused {
        if is_light {
            Color::rgb(248, 250, 252)
        } else {
            Color::rgb(46, 56, 78)
        }
    } else if is_light {
        Color::rgb(226, 232, 240)
    } else {
        Color::rgb(30, 36, 52)
    };
    let tb_bot = if is_light {
        Color::rgb(226, 232, 240)
    } else {
        Color::rgb(32, 40, 58)
    };

    fb.fill_rounded_rect_alpha(win.x, win.y, win.w, win.h, WIN_RADIUS, frame_bg, 246);
    fb.fill_top_rounded_gradient_v(win.x, win.y, win.w, TITLEBAR_H, WIN_RADIUS, tb_top, tb_bot);
    fb.fill_rect(
        win.x,
        win.y + TITLEBAR_H - 1,
        win.w,
        1,
        if focused {
            pal.win_border_active
        } else {
            pal.win_border
        },
    );

    // Crisp macOS Sequoia traffic lights (red close button is interactive).
    let (rcx, rcy) = win.close_button_center();
    fb.draw_circle_aa(rcx as isize * 2, rcy as isize * 2, 11, color::DOT_RED);
    fb.draw_circle_aa(
        (rcx + 20) as isize * 2,
        rcy as isize * 2,
        11,
        if focused {
            color::DOT_YELLOW
        } else {
            Color::rgb(100, 116, 139)
        },
    );
    fb.draw_circle_aa(
        (rcx + 40) as isize * 2,
        rcy as isize * 2,
        11,
        if focused {
            color::DOT_GREEN
        } else {
            Color::rgb(100, 116, 139)
        },
    );

    // Badge pill + centered window title.
    let badge = win.kind.badge();
    let badge_w = badge.len() * 8 + 10;
    let bx = win.x + win.w.saturating_sub(badge_w + 10);
    let badge_col = match win.kind {
        XPlatWindowKind::Wine64Exe => Color::rgb(59, 130, 246),
        XPlatWindowKind::WaylandClient => Color::rgb(16, 185, 129),
        XPlatWindowKind::AndroidApk => Color::rgb(34, 197, 94),
    };
    fb.fill_rounded_rect_alpha(bx, win.y + 6, badge_w, 16, 6, badge_col, 210);
    fb.draw_str_centered(bx, win.y + 10, badge_w, badge, color::WHITE, None);

    let title_fg = if is_light {
        Color::rgb(15, 23, 42)
    } else {
        color::TEXT_PRIMARY
    };
    let title_max_w = win.w.saturating_sub(80 + badge_w);
    fb.draw_str_clipped(
        win.x + 74,
        win.y + 10,
        title_max_w,
        &win.title,
        title_fg,
        None,
    );

    // Blit backend ARGB8888 client pixels directly into the content region.
    let (cx, cy, cw, ch) = win.client_rect();
    match &win.backend {
        XPlatBackend::Wine64(b) => {
            if let (Some(pxs), Some((bw, bh))) = (
                b.subsystem.window_pixels(b.hwnd),
                b.subsystem.window_dimensions(b.hwnd),
            ) {
                blit_argb8888(fb, cx, cy, cw, ch, pxs, bw as usize, bh as usize, 0, 0);
            }
        }
        XPlatBackend::Wayland(b) => {
            let (fw, fh) = b.compositor.framebuffer_size();
            let pxs = b.compositor.framebuffer();
            blit_argb8888(
                fb,
                cx,
                cy,
                cw,
                ch,
                pxs,
                fw,
                fh,
                WL_COMP_MARGIN_X,
                WL_COMP_MARGIN_Y,
            );
            // Crisp Wayland protocol metadata footer inside the top header band.
            let hdr = format!(
                "wl_shm #{} | {} | c:{} k:{}",
                b.frame_no,
                truncate_ascii(&b.app_id, 14),
                b.click_count,
                b.key_count
            );
            fb.draw_str_clipped(cx + 8, cy + 10, cw.saturating_sub(16), &hdr, color::TERM_CYAN, None);
        }
        XPlatBackend::AndroidApk(_) => {}
    }

    // Crisp outer window border.
    fb.draw_rounded_rect_outline_alpha(
        win.x,
        win.y,
        win.w,
        win.h,
        WIN_RADIUS,
        if focused {
            pal.win_border_active
        } else {
            pal.win_border
        },
        if focused { 220 } else { 150 },
    );
}

fn render_android_phone(
    fb: &mut Framebuffer,
    win: &XPlatformWindow,
    shadow_alpha: u8,
    focused: bool,
) {
    fb.draw_soft_shadow(
        win.x,
        win.y,
        win.w,
        win.h,
        PHONE_RADIUS,
        if focused { 18 } else { 10 },
        if focused { 10 } else { 5 },
        shadow_alpha,
    );
    // Rounded titanium phone chassis.
    fb.fill_rounded_rect_alpha(
        win.x,
        win.y,
        win.w,
        win.h,
        PHONE_RADIUS,
        Color::rgb(39, 39, 46),
        252,
    );
    fb.draw_rounded_rect_outline_alpha(
        win.x,
        win.y,
        win.w,
        win.h,
        PHONE_RADIUS,
        if focused {
            Color::rgb(161, 161, 170)
        } else {
            Color::rgb(82, 82, 91)
        },
        220,
    );

    // Top speaker notch & interactive red close dot.
    let notch_w = 56usize;
    let notch_x = win.x + (win.w.saturating_sub(notch_w)) / 2;
    fb.fill_rounded_rect_alpha(notch_x, win.y + 8, notch_w, 8, 4, Color::rgb(9, 9, 11), 255);
    let (rcx, rcy) = win.close_button_center();
    fb.draw_circle_aa(rcx as isize * 2, rcy as isize * 2, 10, color::DOT_RED);

    // Blit Android SurfaceFlinger Canvas framebuffer.
    let (cx, cy, cw, ch) = win.client_rect();
    if let XPlatBackend::AndroidApk(b) = &win.backend {
        if let Some(cv) = b.bus.surface_canvas(b.surface_id) {
            let (sw, sh) = cv.dimensions();
            blit_argb8888(fb, cx, cy, cw, ch, cv.pixels(), sw as usize, sh as usize, 0, 0);
        }
    }
    fb.draw_rect_outline(cx, cy, cw, ch, 1, Color::rgb(63, 63, 70));

    // Bottom titanium gesture pill.
    let pill_w = 64usize;
    let pill_x = win.x + (win.w.saturating_sub(pill_w)) / 2;
    fb.fill_rounded_rect_alpha(
        pill_x,
        win.y + win.h - 11,
        pill_w,
        4,
        2,
        Color::rgb(212, 212, 216),
        220,
    );
}

#[allow(clippy::too_many_arguments)]
fn blit_argb8888(
    fb: &mut Framebuffer,
    dst_x: usize,
    dst_y: usize,
    dst_w: usize,
    dst_h: usize,
    src: &[u32],
    src_stride: usize,
    src_h: usize,
    src_ox: usize,
    src_oy: usize,
) {
    let copy_w = dst_w.min(src_stride.saturating_sub(src_ox));
    let copy_h = dst_h.min(src_h.saturating_sub(src_oy));
    let info = fb.info();
    for py in 0..copy_h {
        let row_off = (src_oy + py) * src_stride + src_ox;
        let fy = dst_y + py;
        for px in 0..copy_w {
            if let Some(&argb) = src.get(row_off + px) {
                let c = Color::rgb(
                    ((argb >> 16) & 0xFF) as u8,
                    ((argb >> 8) & 0xFF) as u8,
                    (argb & 0xFF) as u8,
                );
                fb.put_pixel_raw(dst_x + px, fy, c.pack(&info));
            }
        }
    }
}

// ----------------------------------------------------------------------------
// Global Lock-Safe Singleton API (`LOCK_LEVEL_SUBSYSTEM`, zero nested locks)
// ----------------------------------------------------------------------------

static XPLATFORM_MGR: TicketSpinLock<XPlatformWindowManager> = TicketSpinLock::with_level(
    XPlatformWindowManager::new(),
    LOCK_LEVEL_SUBSYSTEM,
    "xplatform_win_mgr",
);

/// Runs a closure with exclusive access to the global [`XPlatformWindowManager`].
pub fn with_manager<R, F: FnOnce(&mut XPlatformWindowManager) -> R>(f: F) -> R {
    let mut guard = XPLATFORM_MGR.lock();
    f(&mut guard)
}

/// Returns `true` if any global cross-platform window is open.
pub fn has_active_windows_global() -> bool {
    let guard = XPLATFORM_MGR.lock();
    guard.has_active_windows()
}

/// Returns the number of currently open global cross-platform windows.
pub fn window_count_global() -> usize {
    let guard = XPLATFORM_MGR.lock();
    guard.window_count()
}

/// Opens a Win64 Wine64 GUI window in the global desktop manager (VFS read happens outside lock).
pub fn open_wine_gui_global(path: &str) -> Result<u32, &'static str> {
    let trimmed = path.trim();
    let bytes = if !trimmed.is_empty() {
        fs::read(trimmed)
    } else {
        None
    };
    let mut guard = XPLATFORM_MGR.lock();
    guard.open_wine_gui_with_bytes(trimmed, bytes.as_deref())
}

/// Opens an Android `.apk` phone window in the global desktop manager (VFS read happens outside lock).
pub fn open_apk_gui_global(path: &str) -> Result<u32, &'static str> {
    let trimmed = path.trim();
    let bytes = if !trimmed.is_empty() {
        fs::read(trimmed)
    } else {
        None
    };
    let mut guard = XPLATFORM_MGR.lock();
    guard.open_apk_gui_with_bytes(trimmed, bytes.as_deref())
}

/// Opens a Wayland native client window in the global desktop manager.
pub fn open_wayland_window_global(title: &str) -> Result<u32, &'static str> {
    let mut guard = XPLATFORM_MGR.lock();
    guard.open_wayland_window(title)
}

/// Renders all global cross-platform windows onto `fb`.
pub fn render_all_global(fb: &mut Framebuffer, pal: ThemePalette, macos_style: bool) {
    let guard = XPLATFORM_MGR.lock();
    guard.render_all(fb, pal, macos_style);
}

/// Routes a left mouse-down event to the global cross-platform window manager.
pub fn handle_mouse_down_global(
    mx: usize,
    my: usize,
    screen_w: usize,
    screen_h: usize,
) -> bool {
    let mut guard = XPLATFORM_MGR.lock();
    guard.handle_mouse_down(mx, my, screen_w, screen_h)
}

/// Routes mouse motion to the global cross-platform window manager during active drags.
pub fn handle_mouse_move_global(
    mx: usize,
    my: usize,
    screen_w: usize,
    screen_h: usize,
) -> bool {
    let mut guard = XPLATFORM_MGR.lock();
    guard.handle_mouse_move(mx, my, screen_w, screen_h)
}

/// Ends any active drag in the global cross-platform window manager.
pub fn handle_mouse_up_global() -> bool {
    let mut guard = XPLATFORM_MGR.lock();
    guard.handle_mouse_up()
}

/// Forwards a keyboard event to the focused global cross-platform window.
pub fn handle_key_global(ev: KeyEvent) -> bool {
    let mut guard = XPLATFORM_MGR.lock();
    guard.handle_key(ev)
}

// ----------------------------------------------------------------------------
// Boot Self-Test (`v84.0.0` Wave 1)
// ----------------------------------------------------------------------------

/// Boot self-test verifying Win64 Wine64 GUI window, Android `.apk` phone window, and Wayland
/// `wl_shm`/`xdg_toplevel` native window rendering, distinct pixel checksums, titlebar drag,
/// click/key forwarding (`WM_LBUTTONDOWN` / touch / focus raise), close hit tests (`3 -> 2 -> 1 -> 0`),
/// and strict lock hierarchy (`hierarchy_violations == 0`).
pub fn xplatform_gui_windows_v84_selftest() -> bool {
    let mut mgr = XPlatformWindowManager::new();
    let Ok(wine_id) = mgr.open_wine_gui_with_bytes("", None) else {
        return false;
    };
    let Ok(apk_id) = mgr.open_apk_gui_with_bytes("", None) else {
        return false;
    };
    let Ok(wl_id) = mgr.open_wayland_window("WMOS Wayland v84") else {
        return false;
    };
    if mgr.window_count() != 3 || !mgr.has_active_windows() {
        return false;
    }

    // Verify distinct non-zero client pixel checksums across all 3 backends.
    let c_wine = mgr.get(wine_id).map(XPlatformWindow::client_pixel_checksum).unwrap_or(0);
    let c_apk = mgr.get(apk_id).map(XPlatformWindow::client_pixel_checksum).unwrap_or(0);
    let c_wl = mgr.get(wl_id).map(XPlatformWindow::client_pixel_checksum).unwrap_or(0);
    if c_wine == 0 || c_apk == 0 || c_wl == 0 || c_wine == c_apk || c_wine == c_wl || c_apk == c_wl {
        return false;
    }

    // Render all 3 onto a scratch 640x480 framebuffer and confirm non-background output.
    let fw = 640usize;
    let fh = 480usize;
    let mut vram = alloc::vec![0u32; fw * fh];
    let info = FramebufferInfo {
        addr: vram.as_mut_ptr() as *mut u8,
        width: fw,
        height: fh,
        pitch: fw * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut fb = Framebuffer::new(info);
    fb.clear(Color::rgb(8, 12, 20));
    let pal = color::Theme::Dark.palette();
    mgr.render_all(&mut fb, pal, true);
    let bg_raw = Color::rgb(8, 12, 20).pack(&info);
    let mut lit = 0usize;
    let mut y = 0usize;
    while y < fh {
        let mut x = 0usize;
        while x < fw {
            if fb.get_pixel_raw(x, y) != bg_raw {
                lit += 1;
            }
            x += 8;
        }
        y += 8;
    }
    if lit < 100 {
        return false;
    }

    // Test titlebar drag on focused Wayland window.
    let Some(wl_win) = mgr.get(wl_id) else {
        return false;
    };
    let (wl_x0, wl_y0) = (wl_win.x, wl_win.y);
    if !mgr.handle_mouse_down(wl_x0 + 100, wl_y0 + 12, fw, fh) {
        return false;
    }
    if !mgr.handle_mouse_move(wl_x0 + 132, wl_y0 + 36, fw, fh) {
        return false;
    }
    let _ = mgr.handle_mouse_up();
    let Some(wl_moved) = mgr.get(wl_id) else {
        return false;
    };
    if wl_moved.x <= wl_x0 || wl_moved.y <= wl_y0 {
        return false;
    }

    // Test focus raise + WM_LBUTTONDOWN + WM_KEYDOWN forwarding on Wine64 window.
    let Some(wine_before) = mgr.get(wine_id) else {
        return false;
    };
    let (wcx, wcy, _, _) = wine_before.client_rect();
    if !mgr.handle_mouse_down(wcx + 80, wcy + 90, fw, fh) {
        return false;
    }
    if mgr.focused_window_id() != Some(wine_id) {
        return false;
    }
    if !mgr.handle_key(KeyEvent::Char(b'a')) {
        return false;
    }
    if mgr.wine_message_count(wine_id, WM_LBUTTONDOWN).unwrap_or(0) < 1
        || mgr.wine_message_count(wine_id, WM_KEYDOWN).unwrap_or(0) < 1
        || mgr.interaction_count(wine_id) != Some((1, 1))
    {
        return false;
    }

    // Test close button hit-testing strictly 3 -> 2 -> 1 -> 0.
    // Close Wine64 (currently on top after raise), then Wayland, then APK.
    for target_id in [wine_id, wl_id, apk_id] {
        let Some(tw) = mgr.get(target_id) else {
            return false;
        };
        let (ccx, ccy) = tw.close_button_center();
        let before = mgr.window_count();
        if !mgr.handle_mouse_down(ccx, ccy, fw, fh) {
            return false;
        }
        if mgr.window_count() + 1 != before {
            return false;
        }
    }
    if mgr.window_count() != 0 || mgr.has_active_windows() {
        return false;
    }

    // Verify global lock acquisition keeps zero lock-hierarchy violations.
    let _ = has_active_windows_global();
    let _ = window_count_global();
    if crate::arch::sync::lock_stats().hierarchy_violations != 0 {
        return false;
    }

    crate::serial_println!(
        "[wmos] xplat_win_v84 selftest ok wine_gui_win=ok apk_gui_win=ok wayland_toplevel=ok"
    );
    true
}
