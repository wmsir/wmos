//! GPU 3D Command Ring, Shader Bytecode Verifier, VA-API Video Decode Queue, and
//! USB-C / DP-MST Multi-Monitor Hotplug Manager (`drivers/gpu_3d.rs`).
//!
//! Pure 100% integer `#![no_std]` kernel driver infrastructure:
//! - Hardware class taxonomy (`IntelXe`, `AmdRdna`, `VirtioVirgl`, `AppleAgx`)
//! - Bounded FIFO 3D/VA-API command submission ring (`ClearColor`, `BindPipeline`,
//!   `DrawIndexed`, `VaDecodeFrame`, `SignalFence`) with monotonic fence enforcement
//! - Static `WMSH` shader IR bytecode verifier enforcing magic, version, bounded instruction
//!   count, legal opcode set, in-bounds virtual register indices, and terminal `END`
//! - Multi-monitor USB-C / DP-MST hotplug manager with automatic extended desktop coordinate
//!   relayout and per-display independent integer HiDPI scaling (`100` / `150` / `200`)

use alloc::vec;
use alloc::vec::Vec;

/// 4-byte magic identifier (`"WMSH"`) for WMOS validated shader intermediate representation.
#[allow(dead_code)]
pub const SHADER_IR_MAGIC: [u8; 4] = *b"WMSH";
/// Supported WMOS shader IR binary container format version.
#[allow(dead_code)]
pub const SHADER_IR_VERSION: u16 = 1;
/// Size in bytes of a serialized [`ShaderIrHeader`].
#[allow(dead_code)]
pub const SHADER_IR_HEADER_LEN: usize = 16;
/// Maximum permitted virtual vector registers per shader program.
#[allow(dead_code)]
pub const MAX_SHADER_REGS: u8 = 64;
/// Maximum permitted instructions per shader program.
#[allow(dead_code)]
pub const MAX_SHADER_INSTRUCTIONS: u32 = 4_096;
/// Maximum permitted command ring capacity.
#[allow(dead_code)]
pub const MAX_CMD_RING_CAPACITY: usize = 256;
/// Maximum simultaneously tracked display connector slots.
#[allow(dead_code)]
pub const MAX_DISPLAY_OUTPUTS: usize = 16;

// Validated WMSH shader IR opcodes (fixed 4-byte instruction format: [op, dst, src0, src1])
#[allow(dead_code)]
pub const SHADER_OP_NOP: u8 = 0x00;
#[allow(dead_code)]
pub const SHADER_OP_MOV: u8 = 0x01;
#[allow(dead_code)]
pub const SHADER_OP_ADD: u8 = 0x02;
#[allow(dead_code)]
pub const SHADER_OP_SUB: u8 = 0x03;
#[allow(dead_code)]
pub const SHADER_OP_MUL: u8 = 0x04;
#[allow(dead_code)]
pub const SHADER_OP_MAD: u8 = 0x05;
#[allow(dead_code)]
pub const SHADER_OP_DOT: u8 = 0x06;
#[allow(dead_code)]
pub const SHADER_OP_TEX_SAMPLE: u8 = 0x07;
#[allow(dead_code)]
pub const SHADER_OP_LOAD_UNIFORM: u8 = 0x08;
#[allow(dead_code)]
pub const SHADER_OP_STORE_OUT: u8 = 0x09;
#[allow(dead_code)]
pub const SHADER_OP_CLAMP: u8 = 0x0A;
#[allow(dead_code)]
pub const SHADER_OP_END: u8 = 0xFF;

// Shader IR stage identifiers
#[allow(dead_code)]
pub const SHADER_STAGE_VERTEX: u8 = 0;
#[allow(dead_code)]
pub const SHADER_STAGE_FRAGMENT: u8 = 1;
#[allow(dead_code)]
pub const SHADER_STAGE_COMPUTE: u8 = 2;

const SHADER_FLAGS_VALID_MASK: u32 = 0x0000_0003;
const MAX_TEXTURE_UNIT: u8 = 15;
const MAX_UNIFORM_SLOT: u8 = 63;
const MAX_OUTPUT_SLOT: u8 = 7;

/// GPU hardware architecture family supported by the WMOS 3D / VA-API command ring.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuArchClass {
    IntelXe,
    AmdRdna,
    VirtioVirgl,
    AppleAgx,
}

impl GpuArchClass {
    /// Returns the canonical architecture identifier string.
    #[allow(dead_code)]
    pub const fn name(self) -> &'static str {
        match self {
            Self::IntelXe => "intel-xe",
            Self::AmdRdna => "amd-rdna",
            Self::VirtioVirgl => "virtio-virgl",
            Self::AppleAgx => "apple-agx",
        }
    }

    /// Returns whether this GPU architecture provides a hardware VA-API video decode engine.
    #[allow(dead_code)]
    pub const fn supports_vaapi(self) -> bool {
        match self {
            Self::IntelXe | Self::AmdRdna | Self::AppleAgx => true,
            Self::VirtioVirgl => false,
        }
    }

    /// Returns whether this GPU display engine supports DisplayPort Multi-Stream Transport.
    #[allow(dead_code)]
    pub const fn supports_dp_mst(self) -> bool {
        match self {
            Self::IntelXe | Self::AmdRdna | Self::AppleAgx => true,
            Self::VirtioVirgl => false,
        }
    }
}

/// Hardware video decode codec targeted by VA-API queue submissions.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaCodec {
    H264,
    Hevc,
    Vp9,
    Av1,
}

impl VaCodec {
    /// Returns the short codec identifier string.
    #[allow(dead_code)]
    pub const fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Vp9 => "vp9",
            Self::Av1 => "av1",
        }
    }
}

/// Command packet submitted into [`GpuCmdRing`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuCommand {
    ClearColor {
        r: u8,
        g: u8,
        b: u8,
        a: u8,
    },
    BindPipeline {
        pipeline_id: u32,
        shader_hash: u64,
    },
    DrawIndexed {
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
    },
    VaDecodeFrame {
        codec: VaCodec,
        width: u32,
        height: u32,
        pts_ms: u64,
    },
    SignalFence(u64),
}

/// Bounded FIFO 3D graphics & VA-API video decode command submission ring with monotonic fences.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct GpuCmdRing {
    arch: GpuArchClass,
    slots: Vec<Option<GpuCommand>>,
    head: usize,
    tail: usize,
    pending: usize,
    last_submitted_fence: u64,
    completed_fence: u64,
    bound_pipeline: Option<(u32, u64)>,
    last_clear_rgba: u32,
    clears_executed: u64,
    draw_calls_executed: u64,
    indices_processed: u64,
    va_frames_decoded: u64,
    va_last_pts_ms: u64,
    va_last_codec: Option<VaCodec>,
}

impl GpuCmdRing {
    /// Creates a new GPU command ring for `arch` with bounded slot capacity (`1..=256`).
    #[allow(dead_code)]
    pub fn new(arch: GpuArchClass, capacity: usize) -> Self {
        let cap = capacity.clamp(1, MAX_CMD_RING_CAPACITY);
        Self {
            arch,
            slots: vec![None; cap],
            head: 0,
            tail: 0,
            pending: 0,
            last_submitted_fence: 0,
            completed_fence: 0,
            bound_pipeline: None,
            last_clear_rgba: 0,
            clears_executed: 0,
            draw_calls_executed: 0,
            indices_processed: 0,
            va_frames_decoded: 0,
            va_last_pts_ms: 0,
            va_last_codec: None,
        }
    }

    /// Returns the GPU architecture class owning this command ring.
    #[allow(dead_code)]
    pub fn arch(&self) -> GpuArchClass {
        self.arch
    }

    /// Returns the total slot capacity of this command ring.
    #[allow(dead_code)]
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Returns the number of queued commands awaiting execution.
    #[allow(dead_code)]
    pub fn pending_count(&self) -> usize {
        self.pending
    }

    /// Returns the highest fence value submitted to the ring so far.
    #[allow(dead_code)]
    pub fn last_submitted_fence(&self) -> u64 {
        self.last_submitted_fence
    }

    /// Returns the highest fence value completed by [`Self::flush`].
    #[allow(dead_code)]
    pub fn completed_fence(&self) -> u64 {
        self.completed_fence
    }

    /// Returns `true` if `fence` has retired cleanly.
    #[allow(dead_code)]
    pub fn is_fence_complete(&self, fence: u64) -> bool {
        fence > 0 && self.completed_fence >= fence
    }

    /// Returns the cumulative number of VA-API video frames decoded through this ring.
    #[allow(dead_code)]
    pub fn va_frames_decoded(&self) -> u64 {
        self.va_frames_decoded
    }

    /// Returns the cumulative number of `DrawIndexed` commands executed.
    #[allow(dead_code)]
    pub fn draw_calls_executed(&self) -> u64 {
        self.draw_calls_executed
    }

    /// Returns the last presentation timestamp (in milliseconds) decoded on the VA-API queue.
    #[allow(dead_code)]
    pub fn va_last_pts_ms(&self) -> u64 {
        self.va_last_pts_ms
    }

    /// Returns the last VA-API codec decoded on this ring, if any.
    #[allow(dead_code)]
    pub fn va_last_codec(&self) -> Option<VaCodec> {
        self.va_last_codec
    }

    /// Returns the packed RGBA8 value (`0xRRGGBBAA`) from the last `ClearColor` command.
    #[allow(dead_code)]
    pub fn last_clear_rgba(&self) -> u32 {
        self.last_clear_rgba
    }

    /// Validates and enqueues `cmd` into the ring buffer, returning the allocated ring slot index.
    #[allow(dead_code)]
    pub fn submit(&mut self, cmd: GpuCommand) -> Result<usize, &'static str> {
        if self.pending >= self.slots.len() {
            return Err("gpu_3d: command ring full");
        }

        match cmd {
            GpuCommand::BindPipeline {
                pipeline_id,
                shader_hash,
            } => {
                if pipeline_id == 0 || shader_hash == 0 {
                    return Err("gpu_3d: invalid pipeline_id or shader_hash");
                }
            }
            GpuCommand::DrawIndexed {
                index_count,
                instance_count,
                ..
            } => {
                if index_count == 0 || instance_count == 0 {
                    return Err("gpu_3d: DrawIndexed requires non-zero index and instance counts");
                }
            }
            GpuCommand::VaDecodeFrame { width, height, .. } => {
                if !(16..=7680).contains(&width)
                    || !(16..=4320).contains(&height)
                    || (width & 1) != 0
                    || (height & 1) != 0
                {
                    return Err("gpu_3d: VA-API frame dimensions must be even and within 16..=8K");
                }
            }
            GpuCommand::SignalFence(fence) => {
                if fence == 0 || fence <= self.last_submitted_fence {
                    return Err("gpu_3d: fence value must be strictly monotonic");
                }
                self.last_submitted_fence = fence;
            }
            GpuCommand::ClearColor { .. } => {}
        }

        let slot = self.tail;
        self.slots[slot] = Some(cmd);
        self.tail = (self.tail + 1) % self.slots.len();
        self.pending += 1;
        Ok(slot)
    }

    /// Drains and retires all queued commands in FIFO order, returning the latest completed fence.
    #[allow(dead_code)]
    pub fn flush(&mut self) -> Result<u64, &'static str> {
        while self.pending > 0 {
            let cmd = self.slots[self.head]
                .take()
                .ok_or("gpu_3d: corrupted empty ring slot")?;
            self.head = (self.head + 1) % self.slots.len();
            self.pending -= 1;

            match cmd {
                GpuCommand::ClearColor { r, g, b, a } => {
                    self.last_clear_rgba = ((r as u32) << 24)
                        | ((g as u32) << 16)
                        | ((b as u32) << 8)
                        | (a as u32);
                    self.clears_executed = self.clears_executed.saturating_add(1);
                }
                GpuCommand::BindPipeline {
                    pipeline_id,
                    shader_hash,
                } => {
                    self.bound_pipeline = Some((pipeline_id, shader_hash));
                }
                GpuCommand::DrawIndexed {
                    index_count,
                    instance_count,
                    ..
                } => {
                    if self.bound_pipeline.is_none() {
                        return Err("gpu_3d: DrawIndexed executed without a bound pipeline");
                    }
                    self.draw_calls_executed = self.draw_calls_executed.saturating_add(1);
                    let total_idx = (index_count as u64).saturating_mul(instance_count as u64);
                    self.indices_processed = self.indices_processed.saturating_add(total_idx);
                }
                GpuCommand::VaDecodeFrame {
                    codec,
                    width: _,
                    height: _,
                    pts_ms,
                } => {
                    self.va_frames_decoded = self.va_frames_decoded.saturating_add(1);
                    self.va_last_pts_ms = pts_ms;
                    self.va_last_codec = Some(codec);
                }
                GpuCommand::SignalFence(fence) => {
                    if fence <= self.completed_fence {
                        return Err("gpu_3d: non-monotonic fence completion");
                    }
                    self.completed_fence = fence;
                }
            }
        }
        Ok(self.completed_fence)
    }
}

/// Verified header of a WMOS `WMSH` shader IR bytecode blob.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShaderIrHeader {
    pub magic: [u8; 4],
    pub version: u16,
    pub stage: u8,
    pub reg_count: u8,
    pub instruction_count: u32,
    pub flags: u32,
}

/// Computes a deterministic 64-bit FNV-1a hash over shader IR bytecode for pipeline binding.
#[allow(dead_code)]
pub fn shader_ir_hash(bytecode: &[u8]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for &b in bytecode {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3u64);
    }
    hash
}

/// Serializes a `WMSH` shader IR binary blob from `header` and fixed 4-byte instructions.
#[allow(dead_code)]
pub fn encode_shader_ir(header: &ShaderIrHeader, instructions: &[[u8; 4]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(SHADER_IR_HEADER_LEN + instructions.len() * 4);
    out.extend_from_slice(&header.magic);
    out.extend_from_slice(&header.version.to_le_bytes());
    out.push(header.stage);
    out.push(header.reg_count);
    out.extend_from_slice(&header.instruction_count.to_le_bytes());
    out.extend_from_slice(&header.flags.to_le_bytes());
    for ins in instructions {
        out.extend_from_slice(ins);
    }
    out
}

/// Statically verifies a `WMSH` shader IR bytecode blob:
/// - Magic `WMSH` and version `1`
/// - Valid shader stage (`0..=2`), register budget (`1..=64`), bounded instruction count (`1..=4096`)
/// - Exact payload length (`16 + instruction_count * 4`) and clean reserved flag bits
/// - Zero illegal opcodes, zero out-of-bounds register/slot indices, and mandatory terminal `END`
#[allow(dead_code)]
pub fn validate_shader_ir(bytecode: &[u8]) -> Result<ShaderIrHeader, &'static str> {
    if bytecode.len() < SHADER_IR_HEADER_LEN {
        return Err("shader_ir: bytecode shorter than 16-byte header");
    }

    let magic = [bytecode[0], bytecode[1], bytecode[2], bytecode[3]];
    if magic != SHADER_IR_MAGIC {
        return Err("shader_ir: invalid WMSH magic");
    }

    let version = u16::from_le_bytes([bytecode[4], bytecode[5]]);
    if version != SHADER_IR_VERSION {
        return Err("shader_ir: unsupported shader IR version");
    }

    let stage = bytecode[6];
    if stage > SHADER_STAGE_COMPUTE {
        return Err("shader_ir: invalid shader stage");
    }

    let reg_count = bytecode[7];
    if reg_count == 0 || reg_count > MAX_SHADER_REGS {
        return Err("shader_ir: reg_count out of range (1..=64)");
    }

    let instruction_count =
        u32::from_le_bytes([bytecode[8], bytecode[9], bytecode[10], bytecode[11]]);
    if instruction_count == 0 || instruction_count > MAX_SHADER_INSTRUCTIONS {
        return Err("shader_ir: instruction_count out of range (1..=4096)");
    }

    let flags = u32::from_le_bytes([bytecode[12], bytecode[13], bytecode[14], bytecode[15]]);
    if (flags & !SHADER_FLAGS_VALID_MASK) != 0 {
        return Err("shader_ir: non-zero reserved header flags");
    }

    let expected_len = SHADER_IR_HEADER_LEN
        .checked_add((instruction_count as usize).saturating_mul(4))
        .ok_or("shader_ir: bytecode length overflow")?;
    if bytecode.len() != expected_len {
        return Err("shader_ir: bytecode length mismatch");
    }

    let count_usize = instruction_count as usize;
    let mut saw_end = false;

    for idx in 0..count_usize {
        let base = SHADER_IR_HEADER_LEN + idx * 4;
        let op = bytecode[base];
        let dst = bytecode[base + 1];
        let src0 = bytecode[base + 2];
        let src1 = bytecode[base + 3];

        if saw_end {
            return Err("shader_ir: unreachable instructions after END");
        }

        match op {
            SHADER_OP_NOP => {
                if dst != 0 || src0 != 0 || src1 != 0 {
                    return Err("shader_ir: NOP must have zero operands");
                }
            }
            SHADER_OP_MOV => {
                if dst >= reg_count || src0 >= reg_count || src1 != 0 {
                    return Err("shader_ir: MOV register out of bounds");
                }
            }
            SHADER_OP_ADD
            | SHADER_OP_SUB
            | SHADER_OP_MUL
            | SHADER_OP_MAD
            | SHADER_OP_DOT
            | SHADER_OP_CLAMP => {
                if dst >= reg_count || src0 >= reg_count || src1 >= reg_count {
                    return Err("shader_ir: ALU register out of bounds");
                }
            }
            SHADER_OP_TEX_SAMPLE => {
                if dst >= reg_count || src0 >= reg_count || src1 > MAX_TEXTURE_UNIT {
                    return Err("shader_ir: TEX_SAMPLE register or texture unit out of bounds");
                }
            }
            SHADER_OP_LOAD_UNIFORM => {
                if dst >= reg_count || src0 > MAX_UNIFORM_SLOT || src1 != 0 {
                    return Err("shader_ir: LOAD_UNIFORM register or slot out of bounds");
                }
            }
            SHADER_OP_STORE_OUT => {
                if dst > MAX_OUTPUT_SLOT || src0 >= reg_count || src1 != 0 {
                    return Err("shader_ir: STORE_OUT slot or register out of bounds");
                }
            }
            SHADER_OP_END => {
                if dst != 0 || src0 != 0 || src1 != 0 {
                    return Err("shader_ir: END must have zero operands");
                }
                saw_end = true;
            }
            _ => return Err("shader_ir: illegal opcode"),
        }
    }

    if !saw_end {
        return Err("shader_ir: missing terminal END instruction");
    }

    Ok(ShaderIrHeader {
        magic,
        version,
        stage,
        reg_count,
        instruction_count,
        flags,
    })
}

/// Active or hotpluggable physical display connector with independent HiDPI scaling and
/// extended virtual desktop coordinates.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayOutput {
    pub port_id: u8,
    pub kind: &'static str,
    pub connected: bool,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub scale_x100: u16,
    pub pos_x: i32,
    pub pos_y: i32,
}

impl DisplayOutput {
    /// Returns the integer logical width (`width * 100 / scale_x100`) used in extended desktop layout.
    #[allow(dead_code)]
    pub const fn logical_width(&self) -> u32 {
        if self.scale_x100 == 0 {
            self.width
        } else {
            self.width.saturating_mul(100) / (self.scale_x100 as u32)
        }
    }

    /// Returns the integer logical height (`height * 100 / scale_x100`) used in extended desktop layout.
    #[allow(dead_code)]
    pub const fn logical_height(&self) -> u32 {
        if self.scale_x100 == 0 {
            self.height
        } else {
            self.height.saturating_mul(100) / (self.scale_x100 as u32)
        }
    }
}

/// Returns `true` if `scale_x100` is a supported integer HiDPI scaling factor (`100`, `150`, or `200`).
#[allow(dead_code)]
pub const fn is_valid_hidpi_scale(scale_x100: u16) -> bool {
    matches!(scale_x100, 100 | 150 | 200)
}

/// USB-C DisplayPort Alt-Mode and DP-MST multi-monitor hotplug manager.
///
/// Tracks per-port connection state, enforces supported independent per-display HiDPI scales
/// (`100` / `150` / `200`), and deterministically recomputes contiguous horizontal extended
/// desktop coordinates whenever monitors attach, detach, or change scale.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct MultiDisplayManager {
    outputs: Vec<DisplayOutput>,
    hotplug_generation: u64,
}

impl Default for MultiDisplayManager {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiDisplayManager {
    /// Creates an empty multi-display hotplug manager.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            outputs: Vec::new(),
            hotplug_generation: 0,
        }
    }

    /// Attaches or updates a monitor on `port_id` (e.g., `"eDP"`, `"USB-C/DP-Alt"`, `"DP-MST-2"`),
    /// validates timing and HiDPI scale, and recalculates extended desktop coordinates.
    #[allow(dead_code)]
    pub fn hotplug_connect(
        &mut self,
        port_id: u8,
        kind: &'static str,
        width: u32,
        height: u32,
        refresh_hz: u32,
        scale_x100: u16,
    ) -> Result<DisplayOutput, &'static str> {
        if !(320..=7680).contains(&width) || !(200..=4320).contains(&height) {
            return Err("display: resolution out of range (320x200..=7680x4320)");
        }
        if !(24..=240).contains(&refresh_hz) {
            return Err("display: refresh_hz out of range (24..=240)");
        }
        if !is_valid_hidpi_scale(scale_x100) {
            return Err("display: unsupported HiDPI scale_x100 (expected 100, 150, or 200)");
        }

        if let Some(existing) = self.outputs.iter_mut().find(|o| o.port_id == port_id) {
            existing.kind = kind;
            existing.connected = true;
            existing.width = width;
            existing.height = height;
            existing.refresh_hz = refresh_hz;
            existing.scale_x100 = scale_x100;
        } else {
            if self.outputs.len() >= MAX_DISPLAY_OUTPUTS {
                return Err("display: maximum display output table reached");
            }
            self.outputs.push(DisplayOutput {
                port_id,
                kind,
                connected: true,
                width,
                height,
                refresh_hz,
                scale_x100,
                pos_x: 0,
                pos_y: 0,
            });
        }

        self.relayout();
        self.hotplug_generation = self.hotplug_generation.saturating_add(1);
        self.get_output(port_id)
            .ok_or("display: output missing after hotplug connect")
    }

    /// Disconnects `port_id`, compacts the remaining extended desktop layout, and returns `true`
    /// if the output transitioned from connected to disconnected.
    #[allow(dead_code)]
    pub fn hotplug_disconnect(&mut self, port_id: u8) -> bool {
        let mut changed = false;
        if let Some(out) = self.outputs.iter_mut().find(|o| o.port_id == port_id) {
            if out.connected {
                out.connected = false;
                out.pos_x = 0;
                out.pos_y = 0;
                changed = true;
            }
        }
        if changed {
            self.relayout();
            self.hotplug_generation = self.hotplug_generation.saturating_add(1);
        }
        changed
    }

    /// Updates an individual monitor's HiDPI scale (`100` / `150` / `200`) and relayouts the desktop.
    #[allow(dead_code)]
    pub fn set_scale(
        &mut self,
        port_id: u8,
        scale_x100: u16,
    ) -> Result<DisplayOutput, &'static str> {
        if !is_valid_hidpi_scale(scale_x100) {
            return Err("display: unsupported HiDPI scale_x100 (expected 100, 150, or 200)");
        }
        let Some(out) = self.outputs.iter_mut().find(|o| o.port_id == port_id) else {
            return Err("display: unknown port_id");
        };
        out.scale_x100 = scale_x100;
        self.relayout();
        self.hotplug_generation = self.hotplug_generation.saturating_add(1);
        self.get_output(port_id)
            .ok_or("display: output missing after scale update")
    }

    /// Recomputes deterministic left-to-right extended desktop coordinates sorted by `port_id`.
    #[allow(dead_code)]
    pub fn relayout(&mut self) {
        self.outputs.sort_by_key(|o| o.port_id);
        let mut cursor_x: i32 = 0;
        for out in &mut self.outputs {
            if out.connected {
                out.pos_x = cursor_x;
                out.pos_y = 0;
                cursor_x = cursor_x.saturating_add(out.logical_width() as i32);
            } else {
                out.pos_x = 0;
                out.pos_y = 0;
            }
        }
    }

    /// Returns the number of currently connected display outputs.
    #[allow(dead_code)]
    pub fn connected_count(&self) -> usize {
        self.outputs.iter().filter(|o| o.connected).count()
    }

    /// Returns a snapshot of all currently connected display outputs in layout order.
    #[allow(dead_code)]
    pub fn connected_outputs(&self) -> Vec<DisplayOutput> {
        self.outputs
            .iter()
            .copied()
            .filter(|o| o.connected)
            .collect()
    }

    /// Returns the full tracked output table (connected and disconnected ports).
    #[allow(dead_code)]
    pub fn all_outputs(&self) -> &[DisplayOutput] {
        &self.outputs
    }

    /// Looks up a display output by `port_id`.
    #[allow(dead_code)]
    pub fn get_output(&self, port_id: u8) -> Option<DisplayOutput> {
        self.outputs.iter().copied().find(|o| o.port_id == port_id)
    }

    /// Returns `(total_logical_width, max_logical_height)` across all connected monitors.
    #[allow(dead_code)]
    pub fn virtual_desktop_bounds(&self) -> (u32, u32) {
        let mut total_w = 0u32;
        let mut max_h = 0u32;
        for out in &self.outputs {
            if out.connected {
                total_w = total_w.saturating_add(out.logical_width());
                let lh = out.logical_height();
                if lh > max_h {
                    max_h = lh;
                }
            }
        }
        (total_w, max_h)
    }

    /// Resolves which connected monitor owns logical desktop point `(logical_x, logical_y)`.
    #[allow(dead_code)]
    pub fn hit_test(&self, logical_x: i32, logical_y: i32) -> Option<u8> {
        if logical_y < 0 {
            return None;
        }
        for out in &self.outputs {
            if !out.connected {
                continue;
            }
            let x0 = out.pos_x;
            let x1 = x0.saturating_add(out.logical_width() as i32);
            let y0 = out.pos_y;
            let y1 = y0.saturating_add(out.logical_height() as i32);
            if logical_x >= x0 && logical_x < x1 && logical_y >= y0 && logical_y < y1 {
                return Some(out.port_id);
            }
        }
        None
    }

    /// Returns the monotonic hotplug topology generation counter.
    #[allow(dead_code)]
    pub fn hotplug_generation(&self) -> u64 {
        self.hotplug_generation
    }
}

/// Self-test verifying `WMSH` shader IR verification, `GpuCmdRing` 3D + VA-API submission with
/// monotonic fences, and USB-C / DP-MST multi-monitor hotplug + per-display HiDPI relayout.
#[allow(dead_code)]
pub fn gpu_3d_selftest() -> bool {
    // 1. Architecture capabilities sanity check
    if GpuArchClass::IntelXe.name() != "intel-xe"
        || GpuArchClass::AmdRdna.name() != "amd-rdna"
        || GpuArchClass::VirtioVirgl.name() != "virtio-virgl"
        || GpuArchClass::AppleAgx.name() != "apple-agx"
        || !GpuArchClass::IntelXe.supports_vaapi()
        || !GpuArchClass::AmdRdna.supports_dp_mst()
        || GpuArchClass::VirtioVirgl.supports_vaapi()
    {
        return false;
    }

    // 2. Shader IR verifier: valid WMSH fragment shader + malformed bytecode rejections
    let valid_hdr = ShaderIrHeader {
        magic: SHADER_IR_MAGIC,
        version: SHADER_IR_VERSION,
        stage: SHADER_STAGE_FRAGMENT,
        reg_count: 4,
        instruction_count: 5,
        flags: 0x03,
    };
    let valid_ins: [[u8; 4]; 5] = [
        [SHADER_OP_LOAD_UNIFORM, 0, 0, 0],
        [SHADER_OP_TEX_SAMPLE, 1, 0, 0],
        [SHADER_OP_MUL, 2, 0, 1],
        [SHADER_OP_STORE_OUT, 0, 2, 0],
        [SHADER_OP_END, 0, 0, 0],
    ];
    let shader_blob = encode_shader_ir(&valid_hdr, &valid_ins);
    let Ok(parsed_hdr) = validate_shader_ir(&shader_blob) else {
        return false;
    };
    if parsed_hdr != valid_hdr {
        return false;
    }
    let shader_hash = shader_ir_hash(&shader_blob);
    if shader_hash == 0 {
        return false;
    }

    // Bad magic
    let mut bad_magic = shader_blob.clone();
    bad_magic[0] = b'X';
    if validate_shader_ir(&bad_magic).is_ok() {
        return false;
    }
    // Illegal opcode
    let mut bad_opcode = shader_blob.clone();
    bad_opcode[SHADER_IR_HEADER_LEN] = 0x7E;
    if validate_shader_ir(&bad_opcode).is_ok() {
        return false;
    }
    // Out-of-bounds register (reg 4 when reg_count == 4)
    let mut bad_reg = shader_blob.clone();
    bad_reg[SHADER_IR_HEADER_LEN + 9] = 4;
    if validate_shader_ir(&bad_reg).is_ok() {
        return false;
    }
    // Missing terminal END
    let mut no_end = shader_blob.clone();
    no_end[SHADER_IR_HEADER_LEN + 16] = SHADER_OP_NOP;
    if validate_shader_ir(&no_end).is_ok() {
        return false;
    }
    // Truncated stream
    if validate_shader_ir(&shader_blob[..shader_blob.len() - 4]).is_ok() {
        return false;
    }

    // 3. GPU 3D + VA-API command ring submission & monotonic fence retirement
    let mut ring = GpuCmdRing::new(GpuArchClass::IntelXe, 16);
    if ring.submit(GpuCommand::ClearColor {
        r: 16,
        g: 24,
        b: 40,
        a: 255,
    })
    .is_err()
    {
        return false;
    }
    if ring
        .submit(GpuCommand::BindPipeline {
            pipeline_id: 1,
            shader_hash,
        })
        .is_err()
    {
        return false;
    }
    if ring
        .submit(GpuCommand::DrawIndexed {
            index_count: 36,
            instance_count: 2,
            first_index: 0,
            vertex_offset: 0,
        })
        .is_err()
    {
        return false;
    }
    if ring
        .submit(GpuCommand::VaDecodeFrame {
            codec: VaCodec::H264,
            width: 1920,
            height: 1080,
            pts_ms: 33,
        })
        .is_err()
    {
        return false;
    }
    if ring
        .submit(GpuCommand::VaDecodeFrame {
            codec: VaCodec::Hevc,
            width: 3840,
            height: 2160,
            pts_ms: 66,
        })
        .is_err()
    {
        return false;
    }
    if ring.submit(GpuCommand::SignalFence(1)).is_err() {
        return false;
    }
    if ring.flush() != Ok(1)
        || !ring.is_fence_complete(1)
        || ring.va_frames_decoded() != 2
        || ring.draw_calls_executed() != 1
        || ring.last_clear_rgba() != 0x1018_28FF
    {
        return false;
    }

    // Non-monotonic fence and invalid VA frame dimensions must be rejected
    if ring.submit(GpuCommand::SignalFence(1)).is_ok()
        || ring.submit(GpuCommand::SignalFence(0)).is_ok()
        || ring
            .submit(GpuCommand::VaDecodeFrame {
                codec: VaCodec::Av1,
                width: 1921,
                height: 1080,
                pts_ms: 99,
            })
            .is_ok()
    {
        return false;
    }

    // Second monotonic submission batch with AV1 4K decode
    if ring
        .submit(GpuCommand::VaDecodeFrame {
            codec: VaCodec::Av1,
            width: 3840,
            height: 2160,
            pts_ms: 100,
        })
        .is_err()
        || ring.submit(GpuCommand::SignalFence(2)).is_err()
    {
        return false;
    }
    if ring.flush() != Ok(2)
        || ring.va_frames_decoded() != 3
        || ring.va_last_codec() != Some(VaCodec::Av1)
        || ring.va_last_pts_ms() != 100
    {
        return false;
    }

    // DrawIndexed on a fresh ring without BindPipeline must fail on flush
    let mut unbound_ring = GpuCmdRing::new(GpuArchClass::AmdRdna, 4);
    if unbound_ring
        .submit(GpuCommand::DrawIndexed {
            index_count: 6,
            instance_count: 1,
            first_index: 0,
            vertex_offset: 0,
        })
        .is_err()
    {
        return false;
    }
    if unbound_ring.flush().is_ok() {
        return false;
    }

    // 4. Multi-display USB-C / DP-MST hotplug + independent per-display HiDPI scaling
    let mut displays = MultiDisplayManager::new();
    let Ok(m0) = displays.hotplug_connect(0, "eDP", 2560, 1600, 60, 200) else {
        return false;
    };
    let Ok(m1) = displays.hotplug_connect(1, "USB-C/DP-Alt", 3840, 2160, 60, 150) else {
        return false;
    };
    let Ok(m2) = displays.hotplug_connect(2, "DP-MST-2", 1920, 1080, 120, 100) else {
        return false;
    };

    // Logical widths: m0 = 1280, m1 = 2560, m2 = 1920 -> positions 0, 1280, 3840; bounds (5760, 1440)
    if m0.pos_x != 0
        || m1.pos_x != 1280
        || m2.pos_x != 3840
        || displays.virtual_desktop_bounds() != (5760, 1440)
        || displays.hit_test(600, 400) != Some(0)
        || displays.hit_test(2000, 900) != Some(1)
        || displays.hit_test(4500, 500) != Some(2)
        || displays.hit_test(6000, 100).is_some()
    {
        return false;
    }

    // Hotplug disconnect middle USB-C display -> DP-MST-2 slides seamlessly to pos_x = 1280
    if !displays.hotplug_disconnect(1) || displays.connected_count() != 2 {
        return false;
    }
    if displays.get_output(2).map(|o| o.pos_x) != Some(1280)
        || displays.virtual_desktop_bounds() != (3200, 1080)
    {
        return false;
    }

    // Hotplug reconnect middle USB-C display & verify scale change + invalid scale rejection
    if displays
        .hotplug_connect(1, "USB-C/DP-Alt", 3840, 2160, 60, 150)
        .is_err()
    {
        return false;
    }
    if displays.set_scale(1, 125).is_ok() {
        return false;
    }
    let Ok(m1_200) = displays.set_scale(1, 200) else {
        return false;
    };
    if m1_200.logical_width() != 1920
        || displays.get_output(2).map(|o| o.pos_x) != Some(3200)
        || displays.connected_count() != 3
    {
        return false;
    }

    crate::serial_println!(
        "[wmos] gpu_3d selftest ok ring_fence={} va_frames={} monitors={}",
        ring.completed_fence(),
        ring.va_frames_decoded(),
        displays.connected_count()
    );
    true
}
