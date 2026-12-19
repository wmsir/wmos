//! Authentic Wayland 1.x binary wire protocol compositor bridge (`gfx/wayland.rs`).
//!
//! Implements little-endian Wayland binary message framing
//! (`[object_id: u32, (size << 16) | opcode: u32, args...]`, 4-byte padded strings/arrays),
//! core protocol object lifecycle (`wl_display`, `wl_registry`, `wl_compositor`, `wl_shm`,
//! `wl_shm_pool`, `wl_buffer`, `wl_surface`, `wl_callback`, `xdg_wm_base`), and bridges
//! `wl_surface.commit` directly into WMOS's native [`crate::gfx::winsrv`] compositor.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::gfx::winsrv;
use crate::serial_println;

/// Pre-allocated Wayland singleton display object ID (`1`).
#[allow(dead_code)]
pub const WL_DISPLAY_ID: u32 = 1;

// Client -> Server request opcodes (official wayland.xml / xdg-shell.xml)
#[allow(dead_code)]
pub const WL_DISPLAY_REQ_SYNC: u16 = 0;
#[allow(dead_code)]
pub const WL_DISPLAY_REQ_GET_REGISTRY: u16 = 1;
#[allow(dead_code)]
pub const WL_REGISTRY_REQ_BIND: u16 = 0;
#[allow(dead_code)]
pub const WL_COMPOSITOR_REQ_CREATE_SURFACE: u16 = 0;
#[allow(dead_code)]
pub const WL_COMPOSITOR_REQ_CREATE_REGION: u16 = 1;
#[allow(dead_code)]
pub const WL_SHM_REQ_CREATE_POOL: u16 = 0;
#[allow(dead_code)]
pub const WL_SHM_POOL_REQ_CREATE_BUFFER: u16 = 0;
#[allow(dead_code)]
pub const WL_SHM_POOL_REQ_DESTROY: u16 = 1;
#[allow(dead_code)]
pub const WL_SHM_POOL_REQ_RESIZE: u16 = 2;
#[allow(dead_code)]
pub const WL_BUFFER_REQ_DESTROY: u16 = 0;
#[allow(dead_code)]
pub const WL_SURFACE_REQ_DESTROY: u16 = 0;
#[allow(dead_code)]
pub const WL_SURFACE_REQ_ATTACH: u16 = 1;
#[allow(dead_code)]
pub const WL_SURFACE_REQ_DAMAGE: u16 = 2;
#[allow(dead_code)]
pub const WL_SURFACE_REQ_FRAME: u16 = 3;
#[allow(dead_code)]
pub const WL_SURFACE_REQ_COMMIT: u16 = 6;
#[allow(dead_code)]
pub const XDG_WM_BASE_REQ_DESTROY: u16 = 0;
#[allow(dead_code)]
pub const XDG_WM_BASE_REQ_GET_XDG_SURFACE: u16 = 2;
#[allow(dead_code)]
pub const XDG_WM_BASE_REQ_PONG: u16 = 3;
#[allow(dead_code)]
pub const XDG_SURFACE_REQ_DESTROY: u16 = 0;
#[allow(dead_code)]
pub const XDG_SURFACE_REQ_GET_TOPLEVEL: u16 = 1;
#[allow(dead_code)]
pub const XDG_SURFACE_REQ_ACK_CONFIGURE: u16 = 4;
#[allow(dead_code)]
pub const XDG_TOPLEVEL_REQ_DESTROY: u16 = 0;
#[allow(dead_code)]
pub const XDG_TOPLEVEL_REQ_SET_TITLE: u16 = 2;

// Server -> Client event opcodes
#[allow(dead_code)]
pub const WL_DISPLAY_EVT_ERROR: u16 = 0;
#[allow(dead_code)]
pub const WL_DISPLAY_EVT_DELETE_ID: u16 = 1;
#[allow(dead_code)]
pub const WL_CALLBACK_EVT_DONE: u16 = 0;
#[allow(dead_code)]
pub const WL_REGISTRY_EVT_GLOBAL: u16 = 0;
#[allow(dead_code)]
pub const WL_REGISTRY_EVT_GLOBAL_REMOVE: u16 = 1;
#[allow(dead_code)]
pub const WL_SHM_EVT_FORMAT: u16 = 0;
#[allow(dead_code)]
pub const WL_BUFFER_EVT_RELEASE: u16 = 0;
#[allow(dead_code)]
pub const XDG_WM_BASE_EVT_PING: u16 = 0;
#[allow(dead_code)]
pub const XDG_SURFACE_EVT_CONFIGURE: u16 = 0;

// Standard wl_shm pixel formats
#[allow(dead_code)]
pub const WL_SHM_FORMAT_ARGB8888: u32 = 0;
#[allow(dead_code)]
pub const WL_SHM_FORMAT_XRGB8888: u32 = 1;

// Registry global names announced by WMOS compositor
#[allow(dead_code)]
pub const GLOBAL_WL_COMPOSITOR: u32 = 1;
#[allow(dead_code)]
pub const GLOBAL_WL_SHM: u32 = 2;
#[allow(dead_code)]
pub const GLOBAL_XDG_WM_BASE: u32 = 3;

const MAX_DAMAGE_RECTS: usize = 32;
const MAX_POOL_PIXELS: usize = winsrv::MAX_WIN_W * winsrv::MAX_WIN_H;

/// Decoded 8-byte Wayland binary wire message header.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WlHeader {
    pub object_id: u32,
    pub size: u16,
    pub opcode: u16,
}

/// Encodes a single Wayland binary wire message with automatic 4-byte payload padding.
#[allow(dead_code)]
pub fn encode_msg(obj_id: u32, opcode: u16, args_bytes: &[u8]) -> Vec<u8> {
    let max_args = (u16::MAX as usize) - 8;
    let clamped_len = args_bytes.len().min(max_args & !3);
    let pad = (4 - (clamped_len & 3)) & 3;
    let total_size = 8 + clamped_len + pad;
    let word1 = ((total_size as u32) << 16) | (opcode as u32);

    let mut out = Vec::with_capacity(total_size);
    out.extend_from_slice(&obj_id.to_le_bytes());
    out.extend_from_slice(&word1.to_le_bytes());
    out.extend_from_slice(&args_bytes[..clamped_len]);
    for _ in 0..pad {
        out.push(0);
    }
    out
}

/// Decodes one Wayland wire message from the front of `buf`.
/// Returns `(header, arg_payload_slice, total_bytes_consumed)` on valid framing.
#[allow(dead_code)]
pub fn decode_msg(buf: &[u8]) -> Option<(WlHeader, &[u8], usize)> {
    if buf.len() < 8 {
        return None;
    }
    let object_id = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let word1 = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let size = (word1 >> 16) as u16;
    let opcode = (word1 & 0xFFFF) as u16;
    let total = size as usize;
    if object_id == 0 || total < 8 || (total & 3) != 0 || total > buf.len() {
        return None;
    }
    Some((
        WlHeader {
            object_id,
            size,
            opcode,
        },
        &buf[8..total],
        total,
    ))
}

/// Appends a Wayland NUL-terminated, 4-byte-padded wire string argument.
#[allow(dead_code)]
pub fn encode_string(out: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let len_with_nul = (bytes.len() + 1) as u32;
    out.extend_from_slice(&len_with_nul.to_le_bytes());
    out.extend_from_slice(bytes);
    out.push(0);
    let pad = (4 - ((bytes.len() + 1) & 3)) & 3;
    for _ in 0..pad {
        out.push(0);
    }
}

/// Decodes a Wayland 4-byte-padded wire string argument and advances `cursor`.
#[allow(dead_code)]
pub fn decode_string<'a>(args: &'a [u8], cursor: &mut usize) -> Option<&'a str> {
    let len = read_u32(args, cursor)? as usize;
    if len == 0 {
        return Some("");
    }
    let padded = (len.checked_add(3)?) & !3;
    let end = cursor.checked_add(padded)?;
    if end > args.len() {
        return None;
    }
    let slice = &args[*cursor..*cursor + len];
    if *slice.last()? != 0 {
        return None;
    }
    let s = core::str::from_utf8(&slice[..len - 1]).ok()?;
    *cursor = end;
    Some(s)
}

/// Appends a Wayland 4-byte-padded byte array argument.
#[allow(dead_code)]
pub fn encode_array(out: &mut Vec<u8>, data: &[u8]) {
    let len = data.len() as u32;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(data);
    let pad = (4 - (data.len() & 3)) & 3;
    for _ in 0..pad {
        out.push(0);
    }
}

/// Decodes a Wayland 4-byte-padded byte array argument and advances `cursor`.
#[allow(dead_code)]
pub fn decode_array<'a>(args: &'a [u8], cursor: &mut usize) -> Option<&'a [u8]> {
    let len = read_u32(args, cursor)? as usize;
    let padded = (len.checked_add(3)?) & !3;
    let end = cursor.checked_add(padded)?;
    if end > args.len() {
        return None;
    }
    let slice = &args[*cursor..*cursor + len];
    *cursor = end;
    Some(slice)
}

/// Reads a little-endian `u32` wire argument and advances `cursor` by 4.
#[allow(dead_code)]
pub fn read_u32(args: &[u8], cursor: &mut usize) -> Option<u32> {
    let end = cursor.checked_add(4)?;
    if end > args.len() {
        return None;
    }
    let v = u32::from_le_bytes([
        args[*cursor],
        args[*cursor + 1],
        args[*cursor + 2],
        args[*cursor + 3],
    ]);
    *cursor = end;
    Some(v)
}

/// Reads a little-endian `i32` wire argument and advances `cursor` by 4.
#[allow(dead_code)]
pub fn read_i32(args: &[u8], cursor: &mut usize) -> Option<i32> {
    read_u32(args, cursor).map(|v| v as i32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WlObjectKind {
    Display,
    Registry,
    Compositor,
    Shm,
    ShmPool,
    Buffer,
    Surface,
    Region,
    XdgWmBase,
    XdgSurface { surface_id: u32 },
    XdgToplevel { surface_id: u32 },
    Callback,
}

#[derive(Clone)]
struct WlShmPool {
    size: i32,
    pixels: Vec<u32>,
}

/// Metadata for a Wayland `wl_buffer` created from a `wl_shm_pool`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WlBufferInfo {
    pub id: u32,
    pub pool_id: u32,
    pub offset: i32,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub format: u32,
}

/// Surface damage rectangle queued via `wl_surface.damage`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WlDamageRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

struct WlSurfaceState {
    title: String,
    pending_buffer: Option<u32>,
    attached_buffer: Option<u32>,
    attach_x: i32,
    attach_y: i32,
    pending_damage: Vec<WlDamageRect>,
    pending_frame_cb: Option<u32>,
    commits: u32,
    winsrv_id: Option<u32>,
}

/// Snapshot counters for a live [`WlSession`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WlSessionStats {
    pub globals_announced: u32,
    pub surfaces_created: u32,
    pub pools_created: u32,
    pub buffers_created: u32,
    pub commits: u32,
    pub sync_callbacks: u32,
    pub messages_rx: u64,
    pub messages_tx: u64,
    pub bytes_rx: u64,
    pub bytes_tx: u64,
}

/// Per-client Wayland binary wire protocol session bridged to [`crate::gfx::winsrv`].
#[allow(dead_code)]
pub struct WlSession {
    owner_pid: u32,
    next_serial: u32,
    objects: BTreeMap<u32, WlObjectKind>,
    pools: BTreeMap<u32, WlShmPool>,
    buffers: BTreeMap<u32, WlBufferInfo>,
    surfaces: BTreeMap<u32, WlSurfaceState>,
    globals_announced: u32,
    surfaces_created: u32,
    pools_created: u32,
    buffers_created: u32,
    commits: u32,
    sync_callbacks: u32,
    messages_rx: u64,
    messages_tx: u64,
    bytes_rx: u64,
    bytes_tx: u64,
}

impl WlSession {
    /// Creates a fresh Wayland wire session with pre-allocated `wl_display` (ID `1`).
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::with_owner_pid(0)
    }

    /// Creates a Wayland wire session attributed to Ring-3 process `owner_pid`.
    #[allow(dead_code)]
    pub fn with_owner_pid(owner_pid: u32) -> Self {
        let mut objects = BTreeMap::new();
        objects.insert(WL_DISPLAY_ID, WlObjectKind::Display);
        Self {
            owner_pid,
            next_serial: 1,
            objects,
            pools: BTreeMap::new(),
            buffers: BTreeMap::new(),
            surfaces: BTreeMap::new(),
            globals_announced: 0,
            surfaces_created: 0,
            pools_created: 0,
            buffers_created: 0,
            commits: 0,
            sync_callbacks: 0,
            messages_rx: 0,
            messages_tx: 0,
            bytes_rx: 0,
            bytes_tx: 0,
        }
    }

    /// Returns a snapshot of live session protocol counters.
    #[allow(dead_code)]
    pub fn stats(&self) -> WlSessionStats {
        WlSessionStats {
            globals_announced: self.globals_announced,
            surfaces_created: self.surfaces_created,
            pools_created: self.pools_created,
            buffers_created: self.buffers_created,
            commits: self.commits,
            sync_callbacks: self.sync_callbacks,
            messages_rx: self.messages_rx,
            messages_tx: self.messages_tx,
            bytes_rx: self.bytes_rx,
            bytes_tx: self.bytes_tx,
        }
    }

    /// Returns the bridged [`crate::gfx::winsrv`] window ID for `surface_id`, if presented.
    #[allow(dead_code)]
    pub fn surface_winsrv_id(&self, surface_id: u32) -> Option<u32> {
        self.surfaces.get(&surface_id).and_then(|s| s.winsrv_id)
    }

    /// Supplies backing `0x00RRGGBB` / `ARGB8888` pixels for an existing `wl_shm_pool`.
    #[allow(dead_code)]
    pub fn set_pool_pixels(&mut self, pool_id: u32, pixels: &[u32]) -> bool {
        let Some(pool) = self.pools.get_mut(&pool_id) else {
            return false;
        };
        let take = pixels.len().min(MAX_POOL_PIXELS);
        pool.pixels.clear();
        pool.pixels.extend_from_slice(&pixels[..take]);
        true
    }

    /// Closes every `winsrv` window opened by this Wayland session.
    #[allow(dead_code)]
    pub fn close_windows(&mut self) {
        for surf in self.surfaces.values_mut() {
            if let Some(wid) = surf.winsrv_id.take() {
                let _ = winsrv::close_window(wid);
            }
        }
    }

    fn alloc_serial(&mut self) -> u32 {
        let s = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        s
    }

    fn emit(&mut self, out: &mut Vec<u8>, obj_id: u32, opcode: u16, args: &[u8]) {
        let wire = encode_msg(obj_id, opcode, args);
        self.messages_tx = self.messages_tx.saturating_add(1);
        self.bytes_tx = self.bytes_tx.saturating_add(wire.len() as u64);
        out.extend_from_slice(&wire);
    }

    fn emit_error(&mut self, out: &mut Vec<u8>, target_id: u32, code: u32, message: &str) {
        let mut args = Vec::new();
        args.extend_from_slice(&target_id.to_le_bytes());
        args.extend_from_slice(&code.to_le_bytes());
        encode_string(&mut args, message);
        self.emit(out, WL_DISPLAY_ID, WL_DISPLAY_EVT_ERROR, &args);
    }

    fn emit_delete_id(&mut self, out: &mut Vec<u8>, id: u32) {
        self.emit(out, WL_DISPLAY_ID, WL_DISPLAY_EVT_DELETE_ID, &id.to_le_bytes());
    }

    fn emit_global(&mut self, out: &mut Vec<u8>, reg_id: u32, name: u32, iface: &str, version: u32) {
        let mut args = Vec::new();
        args.extend_from_slice(&name.to_le_bytes());
        encode_string(&mut args, iface);
        args.extend_from_slice(&version.to_le_bytes());
        self.emit(out, reg_id, WL_REGISTRY_EVT_GLOBAL, &args);
        self.globals_announced = self.globals_announced.saturating_add(1);
    }

    /// Processes one or more concatenated client-to-server Wayland wire messages and returns
    /// any server-to-client wire event bytes generated in response.
    #[allow(dead_code)]
    pub fn handle_client_msg(&mut self, msg: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut pos = 0usize;

        while pos < msg.len() {
            let Some((hdr, args, consumed)) = decode_msg(&msg[pos..]) else {
                self.emit_error(&mut out, WL_DISPLAY_ID, 0, "malformed wayland wire frame");
                break;
            };
            pos += consumed;
            self.messages_rx = self.messages_rx.saturating_add(1);
            self.bytes_rx = self.bytes_rx.saturating_add(consumed as u64);

            let Some(&kind) = self.objects.get(&hdr.object_id) else {
                self.emit_error(&mut out, hdr.object_id, 0, "unknown object id");
                continue;
            };

            match kind {
                WlObjectKind::Display => self.handle_display(hdr.opcode, args, &mut out),
                WlObjectKind::Registry => self.handle_registry(hdr.object_id, hdr.opcode, args, &mut out),
                WlObjectKind::Compositor => {
                    self.handle_compositor(hdr.object_id, hdr.opcode, args, &mut out);
                }
                WlObjectKind::Shm => self.handle_shm(hdr.object_id, hdr.opcode, args, &mut out),
                WlObjectKind::ShmPool => {
                    self.handle_shm_pool(hdr.object_id, hdr.opcode, args, &mut out);
                }
                WlObjectKind::Buffer => self.handle_buffer(hdr.object_id, hdr.opcode, &mut out),
                WlObjectKind::Surface => {
                    self.handle_surface(hdr.object_id, hdr.opcode, args, &mut out);
                }
                WlObjectKind::XdgWmBase => {
                    self.handle_xdg_wm_base(hdr.object_id, hdr.opcode, args, &mut out);
                }
                WlObjectKind::XdgSurface { surface_id } => {
                    self.handle_xdg_surface(hdr.object_id, surface_id, hdr.opcode, args, &mut out);
                }
                WlObjectKind::XdgToplevel { surface_id } => {
                    self.handle_xdg_toplevel(hdr.object_id, surface_id, hdr.opcode, args, &mut out);
                }
                WlObjectKind::Region | WlObjectKind::Callback => {}
            }
        }

        out
    }

    fn handle_display(&mut self, opcode: u16, args: &[u8], out: &mut Vec<u8>) {
        let mut cur = 0usize;
        match opcode {
            WL_DISPLAY_REQ_SYNC => {
                let Some(cb_id) = read_u32(args, &mut cur) else {
                    self.emit_error(out, WL_DISPLAY_ID, 1, "wl_display.sync missing callback");
                    return;
                };
                if cb_id == 0 {
                    self.emit_error(out, WL_DISPLAY_ID, 1, "wl_display.sync invalid callback id");
                    return;
                }
                self.objects.insert(cb_id, WlObjectKind::Callback);
                let serial = self.alloc_serial();
                self.emit(out, cb_id, WL_CALLBACK_EVT_DONE, &serial.to_le_bytes());
                self.objects.remove(&cb_id);
                self.emit_delete_id(out, cb_id);
                self.sync_callbacks = self.sync_callbacks.saturating_add(1);
            }
            WL_DISPLAY_REQ_GET_REGISTRY => {
                let Some(reg_id) = read_u32(args, &mut cur) else {
                    self.emit_error(out, WL_DISPLAY_ID, 1, "wl_display.get_registry missing id");
                    return;
                };
                if reg_id == 0 {
                    self.emit_error(out, WL_DISPLAY_ID, 1, "wl_display.get_registry invalid id");
                    return;
                }
                self.objects.insert(reg_id, WlObjectKind::Registry);
                self.emit_global(out, reg_id, GLOBAL_WL_COMPOSITOR, "wl_compositor", 4);
                self.emit_global(out, reg_id, GLOBAL_WL_SHM, "wl_shm", 1);
                self.emit_global(out, reg_id, GLOBAL_XDG_WM_BASE, "xdg_wm_base", 2);
            }
            _ => {
                self.emit_error(out, WL_DISPLAY_ID, 1, "invalid wl_display opcode");
            }
        }
    }

    fn handle_registry(&mut self, reg_id: u32, opcode: u16, args: &[u8], out: &mut Vec<u8>) {
        if opcode != WL_REGISTRY_REQ_BIND {
            self.emit_error(out, reg_id, 1, "invalid wl_registry opcode");
            return;
        }
        let mut cur = 0usize;
        let Some(name) = read_u32(args, &mut cur) else {
            self.emit_error(out, reg_id, 1, "wl_registry.bind missing name");
            return;
        };

        // Authentic Wayland wire encoding expands untyped new_id to (interface, version, id).
        // Also accept compact (name, id) when args length is 8 bytes.
        let (iface, new_id) = if args.len() == 8 {
            let Some(id) = read_u32(args, &mut cur) else {
                self.emit_error(out, reg_id, 1, "wl_registry.bind missing id");
                return;
            };
            let inferred = match name {
                GLOBAL_WL_COMPOSITOR => "wl_compositor",
                GLOBAL_WL_SHM => "wl_shm",
                GLOBAL_XDG_WM_BASE => "xdg_wm_base",
                _ => "",
            };
            (inferred, id)
        } else {
            let Some(iface) = decode_string(args, &mut cur) else {
                self.emit_error(out, reg_id, 1, "wl_registry.bind bad interface string");
                return;
            };
            let Some(_version) = read_u32(args, &mut cur) else {
                self.emit_error(out, reg_id, 1, "wl_registry.bind missing version");
                return;
            };
            let Some(id) = read_u32(args, &mut cur) else {
                self.emit_error(out, reg_id, 1, "wl_registry.bind missing new_id");
                return;
            };
            (iface, id)
        };

        if new_id == 0 {
            self.emit_error(out, reg_id, 1, "wl_registry.bind invalid new_id");
            return;
        }

        match (name, iface) {
            (GLOBAL_WL_COMPOSITOR, "wl_compositor") => {
                self.objects.insert(new_id, WlObjectKind::Compositor);
            }
            (GLOBAL_WL_SHM, "wl_shm") => {
                self.objects.insert(new_id, WlObjectKind::Shm);
                self.emit(
                    out,
                    new_id,
                    WL_SHM_EVT_FORMAT,
                    &WL_SHM_FORMAT_ARGB8888.to_le_bytes(),
                );
                self.emit(
                    out,
                    new_id,
                    WL_SHM_EVT_FORMAT,
                    &WL_SHM_FORMAT_XRGB8888.to_le_bytes(),
                );
            }
            (GLOBAL_XDG_WM_BASE, "xdg_wm_base") => {
                self.objects.insert(new_id, WlObjectKind::XdgWmBase);
            }
            _ => {
                self.emit_error(out, reg_id, 0, "unknown wl_registry global");
            }
        }
    }

    fn handle_compositor(&mut self, comp_id: u32, opcode: u16, args: &[u8], out: &mut Vec<u8>) {
        let mut cur = 0usize;
        match opcode {
            WL_COMPOSITOR_REQ_CREATE_SURFACE => {
                let Some(surf_id) = read_u32(args, &mut cur) else {
                    self.emit_error(out, comp_id, 1, "wl_compositor.create_surface missing id");
                    return;
                };
                if surf_id == 0 {
                    self.emit_error(out, comp_id, 1, "wl_compositor.create_surface invalid id");
                    return;
                }
                self.objects.insert(surf_id, WlObjectKind::Surface);
                self.surfaces.insert(
                    surf_id,
                    WlSurfaceState {
                        title: format!("Wayland Surface #{}", surf_id),
                        pending_buffer: None,
                        attached_buffer: None,
                        attach_x: 0,
                        attach_y: 0,
                        pending_damage: Vec::new(),
                        pending_frame_cb: None,
                        commits: 0,
                        winsrv_id: None,
                    },
                );
                self.surfaces_created = self.surfaces_created.saturating_add(1);
            }
            WL_COMPOSITOR_REQ_CREATE_REGION => {
                if let Some(region_id) = read_u32(args, &mut cur) {
                    if region_id != 0 {
                        self.objects.insert(region_id, WlObjectKind::Region);
                    }
                }
            }
            _ => {
                self.emit_error(out, comp_id, 1, "invalid wl_compositor opcode");
            }
        }
    }

    fn handle_shm(&mut self, shm_id: u32, opcode: u16, args: &[u8], out: &mut Vec<u8>) {
        if opcode != WL_SHM_REQ_CREATE_POOL {
            self.emit_error(out, shm_id, 1, "invalid wl_shm opcode");
            return;
        }
        let mut cur = 0usize;
        let Some(pool_id) = read_u32(args, &mut cur) else {
            self.emit_error(out, shm_id, 1, "wl_shm.create_pool missing id");
            return;
        };
        let Some(size) = read_i32(args, &mut cur) else {
            self.emit_error(out, shm_id, 1, "wl_shm.create_pool missing size");
            return;
        };
        if pool_id == 0 || size <= 0 {
            self.emit_error(out, shm_id, 2, "wl_shm.create_pool invalid size or id");
            return;
        }
        self.objects.insert(pool_id, WlObjectKind::ShmPool);
        self.pools.insert(
            pool_id,
            WlShmPool {
                size,
                pixels: Vec::new(),
            },
        );
        self.pools_created = self.pools_created.saturating_add(1);
    }

    fn handle_shm_pool(&mut self, pool_id: u32, opcode: u16, args: &[u8], out: &mut Vec<u8>) {
        let mut cur = 0usize;
        match opcode {
            WL_SHM_POOL_REQ_CREATE_BUFFER => {
                let (Some(buf_id), Some(offset), Some(width), Some(height), Some(stride), Some(format)) = (
                    read_u32(args, &mut cur),
                    read_i32(args, &mut cur),
                    read_i32(args, &mut cur),
                    read_i32(args, &mut cur),
                    read_i32(args, &mut cur),
                    read_u32(args, &mut cur),
                ) else {
                    self.emit_error(out, pool_id, 1, "wl_shm_pool.create_buffer truncated");
                    return;
                };
                if buf_id == 0 || offset < 0 || width <= 0 || height <= 0 || stride < width.saturating_mul(4) {
                    self.emit_error(out, pool_id, 2, "wl_shm_pool.create_buffer invalid geometry");
                    return;
                }
                if format != WL_SHM_FORMAT_ARGB8888 && format != WL_SHM_FORMAT_XRGB8888 {
                    self.emit_error(out, pool_id, 0, "wl_shm_pool.create_buffer unsupported format");
                    return;
                }
                self.objects.insert(buf_id, WlObjectKind::Buffer);
                self.buffers.insert(
                    buf_id,
                    WlBufferInfo {
                        id: buf_id,
                        pool_id,
                        offset,
                        width,
                        height,
                        stride,
                        format,
                    },
                );
                self.buffers_created = self.buffers_created.saturating_add(1);
            }
            WL_SHM_POOL_REQ_DESTROY => {
                self.pools.remove(&pool_id);
                self.objects.remove(&pool_id);
                self.emit_delete_id(out, pool_id);
            }
            WL_SHM_POOL_REQ_RESIZE => {
                if let Some(new_size) = read_i32(args, &mut cur) {
                    if let Some(pool) = self.pools.get_mut(&pool_id) {
                        if new_size > pool.size {
                            pool.size = new_size;
                        }
                    }
                }
            }
            _ => {
                self.emit_error(out, pool_id, 1, "invalid wl_shm_pool opcode");
            }
        }
    }

    fn handle_buffer(&mut self, buf_id: u32, opcode: u16, out: &mut Vec<u8>) {
        if opcode == WL_BUFFER_REQ_DESTROY {
            self.buffers.remove(&buf_id);
            self.objects.remove(&buf_id);
            self.emit_delete_id(out, buf_id);
        } else {
            self.emit_error(out, buf_id, 1, "invalid wl_buffer opcode");
        }
    }

    fn build_surface_pixels(&self, buf: WlBufferInfo, dst_w: usize, dst_h: usize, commits: u32) -> Vec<u32> {
        let mut frame = vec![0x0018_2234u32; dst_w * dst_h];
        if let Some(pool) = self.pools.get(&buf.pool_id) {
            if !pool.pixels.is_empty() {
                let src_w = (buf.width as usize).min(dst_w);
                let src_h = (buf.height as usize).min(dst_h);
                let stride_px = ((buf.stride as usize) / 4).max(src_w);
                let start_px = (buf.offset as usize) / 4;
                for y in 0..src_h {
                    let src_row = start_px.saturating_add(y.saturating_mul(stride_px));
                    let dst_row = y * dst_w;
                    for x in 0..src_w {
                        if let Some(&px) = pool.pixels.get(src_row + x) {
                            frame[dst_row + x] = px & 0x00FF_FFFF;
                        }
                    }
                }
                return frame;
            }
        }

        // Synthesize a clean integer gradient pattern when a headless wire client commits a
        // buffer without uploading external SHM pages, so winsrv presents a valid frame.
        let shift = (commits.wrapping_mul(17) & 0x3F) as usize;
        for y in 0..dst_h {
            let r = (24 + ((y * 44) / dst_h.max(1))) & 0xFF;
            let g = (42 + (((y + shift) * 88) / dst_h.max(1))) & 0xFF;
            let row_off = y * dst_w;
            for x in 0..dst_w {
                let b = (92 + ((x * 120) / dst_w.max(1))) & 0xFF;
                frame[row_off + x] = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
            }
        }
        frame
    }

    fn handle_surface(&mut self, surf_id: u32, opcode: u16, args: &[u8], out: &mut Vec<u8>) {
        let mut cur = 0usize;
        match opcode {
            WL_SURFACE_REQ_DESTROY => {
                if let Some(mut surf) = self.surfaces.remove(&surf_id) {
                    if let Some(wid) = surf.winsrv_id.take() {
                        let _ = winsrv::close_window(wid);
                    }
                }
                self.objects.remove(&surf_id);
                self.emit_delete_id(out, surf_id);
            }
            WL_SURFACE_REQ_ATTACH => {
                let (Some(buf_id), Some(x), Some(y)) = (
                    read_u32(args, &mut cur),
                    read_i32(args, &mut cur),
                    read_i32(args, &mut cur),
                ) else {
                    self.emit_error(out, surf_id, 1, "wl_surface.attach truncated");
                    return;
                };
                if let Some(surf) = self.surfaces.get_mut(&surf_id) {
                    surf.pending_buffer = if buf_id == 0 { None } else { Some(buf_id) };
                    surf.attach_x = x;
                    surf.attach_y = y;
                }
            }
            WL_SURFACE_REQ_DAMAGE => {
                let (Some(x), Some(y), Some(w), Some(h)) = (
                    read_i32(args, &mut cur),
                    read_i32(args, &mut cur),
                    read_i32(args, &mut cur),
                    read_i32(args, &mut cur),
                ) else {
                    self.emit_error(out, surf_id, 1, "wl_surface.damage truncated");
                    return;
                };
                if let Some(surf) = self.surfaces.get_mut(&surf_id) {
                    if surf.pending_damage.len() < MAX_DAMAGE_RECTS {
                        surf.pending_damage.push(WlDamageRect {
                            x,
                            y,
                            width: w,
                            height: h,
                        });
                    }
                }
            }
            WL_SURFACE_REQ_FRAME => {
                let Some(cb_id) = read_u32(args, &mut cur) else {
                    self.emit_error(out, surf_id, 1, "wl_surface.frame missing callback");
                    return;
                };
                if cb_id != 0 {
                    self.objects.insert(cb_id, WlObjectKind::Callback);
                    if let Some(surf) = self.surfaces.get_mut(&surf_id) {
                        surf.pending_frame_cb = Some(cb_id);
                    }
                }
            }
            WL_SURFACE_REQ_COMMIT => {
                let (buf_opt, frame_cb, title, existing_win, commit_num) = {
                    let Some(surf) = self.surfaces.get_mut(&surf_id) else {
                        return;
                    };
                    if let Some(pending) = surf.pending_buffer {
                        surf.attached_buffer = Some(pending);
                    }
                    surf.pending_damage.clear();
                    surf.commits = surf.commits.saturating_add(1);
                    let cb = surf.pending_frame_cb.take();
                    (
                        surf.attached_buffer,
                        cb,
                        surf.title.clone(),
                        surf.winsrv_id,
                        surf.commits,
                    )
                };

                self.commits = self.commits.saturating_add(1);

                // Bridge committed Wayland wl_buffer frame directly into native winsrv compositor.
                if let Some(buf_id) = buf_opt {
                    if let Some(&buf_info) = self.buffers.get(&buf_id) {
                        let dst_w = (buf_info.width as usize).clamp(winsrv::MIN_WIN_W, winsrv::MAX_WIN_W);
                        let dst_h = (buf_info.height as usize).clamp(winsrv::MIN_WIN_H, winsrv::MAX_WIN_H);
                        let win_id = match existing_win {
                            Some(id) => Some(id),
                            None => match winsrv::open_window(self.owner_pid, &title, dst_w, dst_h) {
                                Ok(id) => {
                                    if let Some(surf) = self.surfaces.get_mut(&surf_id) {
                                        surf.winsrv_id = Some(id);
                                    }
                                    Some(id)
                                }
                                Err(_) => None,
                            },
                        };
                        if let Some(wid) = win_id {
                            let pixels = self.build_surface_pixels(buf_info, dst_w, dst_h, commit_num);
                            let _ = winsrv::present_pixels(wid, &pixels);
                        }
                        self.emit(out, buf_id, WL_BUFFER_EVT_RELEASE, &[]);
                    }
                }

                if let Some(cb_id) = frame_cb {
                    let serial = self.alloc_serial();
                    self.emit(out, cb_id, WL_CALLBACK_EVT_DONE, &serial.to_le_bytes());
                    self.objects.remove(&cb_id);
                    self.emit_delete_id(out, cb_id);
                }
            }
            _ => {
                self.emit_error(out, surf_id, 1, "invalid wl_surface opcode");
            }
        }
    }

    fn handle_xdg_wm_base(&mut self, wm_id: u32, opcode: u16, args: &[u8], out: &mut Vec<u8>) {
        let mut cur = 0usize;
        match opcode {
            XDG_WM_BASE_REQ_DESTROY => {
                self.objects.remove(&wm_id);
                self.emit_delete_id(out, wm_id);
            }
            XDG_WM_BASE_REQ_GET_XDG_SURFACE => {
                let (Some(xdg_surf_id), Some(surface_id)) =
                    (read_u32(args, &mut cur), read_u32(args, &mut cur))
                else {
                    self.emit_error(out, wm_id, 1, "xdg_wm_base.get_xdg_surface truncated");
                    return;
                };
                if xdg_surf_id == 0 || !self.surfaces.contains_key(&surface_id) {
                    self.emit_error(out, wm_id, 1, "xdg_wm_base.get_xdg_surface invalid surface");
                    return;
                }
                self.objects
                    .insert(xdg_surf_id, WlObjectKind::XdgSurface { surface_id });
            }
            XDG_WM_BASE_REQ_PONG => {}
            _ => {
                self.emit_error(out, wm_id, 1, "invalid xdg_wm_base opcode");
            }
        }
    }

    fn handle_xdg_surface(
        &mut self,
        xdg_surf_id: u32,
        surface_id: u32,
        opcode: u16,
        args: &[u8],
        out: &mut Vec<u8>,
    ) {
        let mut cur = 0usize;
        match opcode {
            XDG_SURFACE_REQ_DESTROY => {
                self.objects.remove(&xdg_surf_id);
                self.emit_delete_id(out, xdg_surf_id);
            }
            XDG_SURFACE_REQ_GET_TOPLEVEL => {
                let Some(top_id) = read_u32(args, &mut cur) else {
                    self.emit_error(out, xdg_surf_id, 1, "xdg_surface.get_toplevel missing id");
                    return;
                };
                if top_id != 0 {
                    self.objects
                        .insert(top_id, WlObjectKind::XdgToplevel { surface_id });
                    let serial = self.alloc_serial();
                    self.emit(out, xdg_surf_id, XDG_SURFACE_EVT_CONFIGURE, &serial.to_le_bytes());
                }
            }
            XDG_SURFACE_REQ_ACK_CONFIGURE => {}
            _ => {
                self.emit_error(out, xdg_surf_id, 1, "invalid xdg_surface opcode");
            }
        }
    }

    fn handle_xdg_toplevel(
        &mut self,
        top_id: u32,
        surface_id: u32,
        opcode: u16,
        args: &[u8],
        out: &mut Vec<u8>,
    ) {
        let mut cur = 0usize;
        match opcode {
            XDG_TOPLEVEL_REQ_DESTROY => {
                self.objects.remove(&top_id);
                self.emit_delete_id(out, top_id);
            }
            XDG_TOPLEVEL_REQ_SET_TITLE => {
                if let Some(title) = decode_string(args, &mut cur) {
                    if let Some(surf) = self.surfaces.get_mut(&surface_id) {
                        surf.title = String::from(title);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Default for WlSession {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WlSession {
    fn drop(&mut self) {
        self.close_windows();
    }
}

/// Runs a full client↔server Wayland binary wire protocol handshake self-test:
/// `wl_display.get_registry` -> 3 `wl_registry.global` events -> `bind` (`wl_compositor` & `wl_shm`)
/// -> `create_surface` -> `create_pool` -> `create_buffer` -> `attach` -> `damage` -> `commit`
/// (bridged into `winsrv`) -> `wl_display.sync` -> `wl_callback.done`.
#[allow(dead_code)]
pub fn wayland_selftest() -> bool {
    let mut sess = WlSession::new();

    // 1. wl_display(1).get_registry(new_id=2)
    let reg_id: u32 = 2;
    let req_get_reg = encode_msg(WL_DISPLAY_ID, WL_DISPLAY_REQ_GET_REGISTRY, &reg_id.to_le_bytes());
    let resp_globals = sess.handle_client_msg(&req_get_reg);

    // Parse all 3 wl_registry.global events
    let mut pos = 0usize;
    let mut seen_compositor = false;
    let mut seen_shm = false;
    let mut seen_xdg = false;
    let mut global_count = 0u32;

    while pos < resp_globals.len() {
        let Some((hdr, args, consumed)) = decode_msg(&resp_globals[pos..]) else {
            return false;
        };
        pos += consumed;
        if hdr.object_id != reg_id || hdr.opcode != WL_REGISTRY_EVT_GLOBAL {
            return false;
        }
        let mut cur = 0usize;
        let Some(name) = read_u32(args, &mut cur) else {
            return false;
        };
        let Some(iface) = decode_string(args, &mut cur) else {
            return false;
        };
        let Some(ver) = read_u32(args, &mut cur) else {
            return false;
        };
        match (name, iface, ver) {
            (GLOBAL_WL_COMPOSITOR, "wl_compositor", 4) => seen_compositor = true,
            (GLOBAL_WL_SHM, "wl_shm", 1) => seen_shm = true,
            (GLOBAL_XDG_WM_BASE, "xdg_wm_base", 2) => seen_xdg = true,
            _ => return false,
        }
        global_count += 1;
    }
    if global_count != 3 || !seen_compositor || !seen_shm || !seen_xdg {
        return false;
    }

    // 2. wl_registry(2).bind wl_compositor -> id 3, wl_shm -> id 5
    let comp_id: u32 = 3;
    let surf_id: u32 = 4;
    let shm_id: u32 = 5;
    let pool_id: u32 = 6;
    let buf_id: u32 = 7;
    let sync_cb_id: u32 = 8;

    let mut bind_comp_args = Vec::new();
    bind_comp_args.extend_from_slice(&GLOBAL_WL_COMPOSITOR.to_le_bytes());
    encode_string(&mut bind_comp_args, "wl_compositor");
    bind_comp_args.extend_from_slice(&4u32.to_le_bytes());
    bind_comp_args.extend_from_slice(&comp_id.to_le_bytes());

    let mut bind_shm_args = Vec::new();
    bind_shm_args.extend_from_slice(&GLOBAL_WL_SHM.to_le_bytes());
    encode_string(&mut bind_shm_args, "wl_shm");
    bind_shm_args.extend_from_slice(&1u32.to_le_bytes());
    bind_shm_args.extend_from_slice(&shm_id.to_le_bytes());

    let mut bind_stream = encode_msg(reg_id, WL_REGISTRY_REQ_BIND, &bind_comp_args);
    bind_stream.extend_from_slice(&encode_msg(reg_id, WL_REGISTRY_REQ_BIND, &bind_shm_args));
    let shm_evts = sess.handle_client_msg(&bind_stream);

    // Expect wl_shm.format events for ARGB8888 and XRGB8888
    let mut fmt_pos = 0usize;
    let mut fmt_count = 0u32;
    while fmt_pos < shm_evts.len() {
        let Some((hdr, args, consumed)) = decode_msg(&shm_evts[fmt_pos..]) else {
            return false;
        };
        fmt_pos += consumed;
        if hdr.object_id != shm_id || hdr.opcode != WL_SHM_EVT_FORMAT || args.len() != 4 {
            return false;
        }
        fmt_count += 1;
    }
    if fmt_count < 2 {
        return false;
    }

    // 3. wl_compositor.create_surface(4), wl_shm.create_pool(6), wl_shm_pool.create_buffer(7)
    let w: i32 = 160;
    let h: i32 = 120;
    let stride: i32 = w * 4;
    let pool_size: i32 = stride * h;

    let mut setup_stream = encode_msg(comp_id, WL_COMPOSITOR_REQ_CREATE_SURFACE, &surf_id.to_le_bytes());

    let mut pool_args = Vec::new();
    pool_args.extend_from_slice(&pool_id.to_le_bytes());
    pool_args.extend_from_slice(&pool_size.to_le_bytes());
    setup_stream.extend_from_slice(&encode_msg(shm_id, WL_SHM_REQ_CREATE_POOL, &pool_args));

    let mut buf_args = Vec::new();
    buf_args.extend_from_slice(&buf_id.to_le_bytes());
    buf_args.extend_from_slice(&0i32.to_le_bytes());
    buf_args.extend_from_slice(&w.to_le_bytes());
    buf_args.extend_from_slice(&h.to_le_bytes());
    buf_args.extend_from_slice(&stride.to_le_bytes());
    buf_args.extend_from_slice(&WL_SHM_FORMAT_ARGB8888.to_le_bytes());
    setup_stream.extend_from_slice(&encode_msg(pool_id, WL_SHM_POOL_REQ_CREATE_BUFFER, &buf_args));

    let setup_resp = sess.handle_client_msg(&setup_stream);
    if !setup_resp.is_empty() {
        return false;
    }

    // 4. wl_surface.attach(7, 0, 0) + wl_surface.damage(0, 0, 160, 120) + wl_surface.commit()
    let mut attach_args = Vec::new();
    attach_args.extend_from_slice(&buf_id.to_le_bytes());
    attach_args.extend_from_slice(&0i32.to_le_bytes());
    attach_args.extend_from_slice(&0i32.to_le_bytes());

    let mut dmg_args = Vec::new();
    dmg_args.extend_from_slice(&0i32.to_le_bytes());
    dmg_args.extend_from_slice(&0i32.to_le_bytes());
    dmg_args.extend_from_slice(&w.to_le_bytes());
    dmg_args.extend_from_slice(&h.to_le_bytes());

    let mut commit_stream = encode_msg(surf_id, WL_SURFACE_REQ_ATTACH, &attach_args);
    commit_stream.extend_from_slice(&encode_msg(surf_id, WL_SURFACE_REQ_DAMAGE, &dmg_args));
    commit_stream.extend_from_slice(&encode_msg(surf_id, WL_SURFACE_REQ_COMMIT, &[]));

    let commit_resp = sess.handle_client_msg(&commit_stream);
    let Some((rel_hdr, rel_args, _)) = decode_msg(&commit_resp) else {
        return false;
    };
    if rel_hdr.object_id != buf_id || rel_hdr.opcode != WL_BUFFER_EVT_RELEASE || !rel_args.is_empty() {
        return false;
    }

    // Verify direct bridge into native winsrv window compositor
    let Some(win_id) = sess.surface_winsrv_id(surf_id) else {
        return false;
    };
    let win_presented = winsrv::list_windows()
        .iter()
        .any(|win| win.id == win_id && win.frames_presented >= 1);
    if !win_presented {
        return false;
    }

    // 5. wl_display.sync(8) -> expect wl_callback.done(8, serial)
    let sync_req = encode_msg(WL_DISPLAY_ID, WL_DISPLAY_REQ_SYNC, &sync_cb_id.to_le_bytes());
    let sync_resp = sess.handle_client_msg(&sync_req);
    let Some((cb_hdr, cb_args, consumed)) = decode_msg(&sync_resp) else {
        return false;
    };
    if cb_hdr.object_id != sync_cb_id || cb_hdr.opcode != WL_CALLBACK_EVT_DONE || cb_args.len() != 4 {
        return false;
    }
    let mut cb_cur = 0usize;
    let Some(serial) = read_u32(cb_args, &mut cb_cur) else {
        return false;
    };
    if serial == 0 {
        return false;
    }
    // Also verify trailing wl_display.delete_id(8)
    let Some((del_hdr, del_args, _)) = decode_msg(&sync_resp[consumed..]) else {
        return false;
    };
    let mut del_cur = 0usize;
    if del_hdr.object_id != WL_DISPLAY_ID
        || del_hdr.opcode != WL_DISPLAY_EVT_DELETE_ID
        || read_u32(del_args, &mut del_cur) != Some(sync_cb_id)
    {
        return false;
    }

    // 6. Cleanly destroy selftest surface via wire request so no dummy window lingers on desktop
    let destroy_req = encode_msg(surf_id, WL_SURFACE_REQ_DESTROY, &[]);
    let _ = sess.handle_client_msg(&destroy_req);
    if winsrv::list_windows().iter().any(|win| win.id == win_id) {
        return false;
    }

    let st = sess.stats();
    if st.globals_announced != 3 || st.surfaces_created != 1 || st.commits != 1 || st.sync_callbacks != 1 {
        return false;
    }

    serial_println!(
        "[wmos] wayland selftest ok globals={} surface={} commits={} wire_rx={} wire_tx={}",
        st.globals_announced,
        surf_id,
        st.commits,
        st.bytes_rx,
        st.bytes_tx
    );
    true
}
