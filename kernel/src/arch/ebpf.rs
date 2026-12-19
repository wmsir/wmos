//! 64-bit eBPF Static Verifier, VM Interpreter & Kprobe Flamegraph Profiler (`arch/ebpf.rs`).
//!
//! Implements in pure `#![no_std]` Rust:
//! - Authentic 8-byte Linux eBPF instruction format (`code`, `regs`, `off`, `imm`) and 11
//!   64-bit registers (`R0..R10`, where `R10` is the read-only frame pointer to a 512-byte stack).
//! - Single-pass forward DAG static verifier (`verify_ebpf_program`) enforcing loop-freedom,
//!   `BPF_EXIT` termination, `R10` immutability, definite initialization of registers and stack
//!   slots across control-flow joins, divide-by-zero rejection, strict stack (`-512..-1`) and
//!   context bounds, jump bounds, and helper allowlisting.
//! - Deterministic interpreter (`exec_ebpf`) executing verified `ALU64`, `JMP`, `LDX`/`STX`,
//!   and whitelisted helpers (`bpf_ktime_get_ns`, `bpf_get_current_pid`).
//! - Folded-stack flamegraph aggregator (`FlamegraphProfiler`) emitting Brendan Gregg lines.

#![allow(dead_code)]

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Number of architectural 64-bit eBPF registers (`R0..R10`).
pub const BPF_REG_COUNT: usize = 11;
/// Read-only frame pointer register index.
pub const BPF_REG_FP: u8 = 10;
/// Architectural eBPF stack size in bytes (addressed at offsets `-512..-1` from `R10`).
pub const BPF_STACK_SIZE: usize = 512;
/// Static upper bound on context packet/struct byte offsets accepted by the verifier.
pub const MAX_CTX_SIZE: usize = 256;
/// Defense-in-depth interpreter step ceiling.
pub const MAX_EXEC_STEPS: usize = 4096;

// Instruction classes (`code & 0x07`)
pub const BPF_LDX: u8 = 0x01;
pub const BPF_STX: u8 = 0x03;
pub const BPF_JMP: u8 = 0x05;
pub const BPF_ALU64: u8 = 0x07;

// Source operand flags (`code & 0x08`)
pub const BPF_K: u8 = 0x00;
pub const BPF_X: u8 = 0x08;

// Load/store width encodings (`code & 0x18`)
pub const BPF_W: u8 = 0x00;
pub const BPF_H: u8 = 0x08;
pub const BPF_B: u8 = 0x10;
pub const BPF_DW: u8 = 0x18;

// Load/store addressing mode (`code & 0xE0`)
pub const BPF_MEM: u8 = 0x60;

// ALU64 opcodes (`code & 0xF0`)
pub const BPF_ADD: u8 = 0x00;
pub const BPF_SUB: u8 = 0x10;
pub const BPF_MUL: u8 = 0x20;
pub const BPF_DIV: u8 = 0x30;
pub const BPF_OR: u8 = 0x40;
pub const BPF_AND: u8 = 0x50;
pub const BPF_LSH: u8 = 0x60;
pub const BPF_RSH: u8 = 0x70;
pub const BPF_XOR: u8 = 0xA0;
pub const BPF_MOV: u8 = 0xB0;

// JMP opcodes (`code & 0xF0`)
pub const BPF_JA: u8 = 0x00;
pub const BPF_JEQ: u8 = 0x10;
pub const BPF_JGT: u8 = 0x20;
pub const BPF_JGE: u8 = 0x30;
pub const BPF_JNE: u8 = 0x50;
pub const BPF_CALL: u8 = 0x80;
pub const BPF_EXIT: u8 = 0x90;

// Whitelisted Linux-compatible helper IDs
pub const BPF_FUNC_KTIME_GET_NS: i32 = 5;
pub const BPF_FUNC_GET_CURRENT_PID: i32 = 14;

/// Authentic 8-byte Linux eBPF instruction layout.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EbpfInsn {
    pub code: u8,
    pub regs: u8,
    pub off: i16,
    pub imm: i32,
}

const _: () = assert!(core::mem::size_of::<EbpfInsn>() == 8);

impl EbpfInsn {
    /// Constructs a raw instruction encoding `dst` in bits `0..3` and `src` in bits `4..7`.
    pub const fn new(code: u8, dst: u8, src: u8, off: i16, imm: i32) -> Self {
        Self {
            code,
            regs: (dst & 0x0F) | ((src & 0x0F) << 4),
            off,
            imm,
        }
    }

    pub const fn mov64_imm(dst: u8, imm: i32) -> Self {
        Self::new(BPF_ALU64 | BPF_MOV | BPF_K, dst, 0, 0, imm)
    }

    pub const fn mov64_reg(dst: u8, src: u8) -> Self {
        Self::new(BPF_ALU64 | BPF_MOV | BPF_X, dst, src, 0, 0)
    }

    pub const fn alu64_imm(op: u8, dst: u8, imm: i32) -> Self {
        Self::new(BPF_ALU64 | op | BPF_K, dst, 0, 0, imm)
    }

    pub const fn alu64_reg(op: u8, dst: u8, src: u8) -> Self {
        Self::new(BPF_ALU64 | op | BPF_X, dst, src, 0, 0)
    }

    pub const fn ldx_mem(size: u8, dst: u8, src: u8, off: i16) -> Self {
        Self::new(BPF_LDX | BPF_MEM | size, dst, src, off, 0)
    }

    pub const fn stx_mem(size: u8, dst: u8, src: u8, off: i16) -> Self {
        Self::new(BPF_STX | BPF_MEM | size, dst, src, off, 0)
    }

    pub const fn ja(off: i16) -> Self {
        Self::new(BPF_JMP | BPF_JA | BPF_K, 0, 0, off, 0)
    }

    pub const fn jmp_imm(op: u8, dst: u8, imm: i32, off: i16) -> Self {
        Self::new(BPF_JMP | op | BPF_K, dst, 0, off, imm)
    }

    pub const fn jmp_reg(op: u8, dst: u8, src: u8, off: i16) -> Self {
        Self::new(BPF_JMP | op | BPF_X, dst, src, off, 0)
    }

    pub const fn call(helper_id: i32) -> Self {
        Self::new(BPF_JMP | BPF_CALL | BPF_K, 0, 0, 0, helper_id)
    }

    pub const fn exit() -> Self {
        Self::new(BPF_JMP | BPF_EXIT | BPF_K, 0, 0, 0, 0)
    }

    #[inline]
    pub const fn dst(self) -> u8 {
        self.regs & 0x0F
    }

    #[inline]
    pub const fn src(self) -> u8 {
        (self.regs >> 4) & 0x0F
    }

    #[inline]
    pub const fn class(self) -> u8 {
        self.code & 0x07
    }

    #[inline]
    pub const fn src_kind(self) -> u8 {
        self.code & 0x08
    }

    #[inline]
    pub const fn op(self) -> u8 {
        self.code & 0xF0
    }

    #[inline]
    pub const fn size(self) -> u8 {
        self.code & 0x18
    }

    #[inline]
    pub const fn mode(self) -> u8 {
        self.code & 0xE0
    }
}

/// Read-only runtime context exposed to eBPF programs via `R1` and whitelisted helpers.
#[derive(Clone, Copy, Debug)]
pub struct EbpfContext<'a> {
    pub data: &'a [u8],
    pub ktime_ns: u64,
    pub pid: u32,
}

/// Summary metrics produced by [`verify_ebpf_program`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EbpfVerifyInfo {
    pub insn_count: usize,
    pub reachable_insns: usize,
    pub stack_bytes_used: usize,
    pub helper_calls: usize,
    pub max_steps: usize,
    pub exit_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegType {
    Uninit,
    Scalar,
    PtrToCtx,
    PtrToStack,
}

#[derive(Clone, Copy)]
struct VerifierState {
    regs: [RegType; BPF_REG_COUNT],
    stack_init: [u64; BPF_STACK_SIZE / 64],
}

impl VerifierState {
    fn entry() -> Self {
        let mut regs = [RegType::Uninit; BPF_REG_COUNT];
        regs[1] = RegType::PtrToCtx;
        regs[BPF_REG_FP as usize] = RegType::PtrToStack;
        Self {
            regs,
            stack_init: [0u64; BPF_STACK_SIZE / 64],
        }
    }

    fn merge_from(&mut self, other: &Self) {
        for r in 0..BPF_REG_COUNT {
            if self.regs[r] != other.regs[r] {
                self.regs[r] = RegType::Uninit;
            }
        }
        for word in 0..self.stack_init.len() {
            self.stack_init[word] &= other.stack_init[word];
        }
    }

    fn mark_stack_init(&mut self, start: usize, width: usize) {
        for idx in start..(start + width) {
            self.stack_init[idx / 64] |= 1u64 << (idx % 64);
        }
    }

    fn is_stack_init(&self, start: usize, width: usize) -> bool {
        for idx in start..(start + width) {
            if (self.stack_init[idx / 64] & (1u64 << (idx % 64))) == 0 {
                return false;
            }
        }
        true
    }
}

fn mem_width(size: u8) -> Result<usize, &'static str> {
    match size {
        BPF_B => Ok(1),
        BPF_H => Ok(2),
        BPF_W => Ok(4),
        BPF_DW => Ok(8),
        _ => Err("unsupported memory access width"),
    }
}

fn check_stack_offset(off: i16, width: usize) -> Result<usize, &'static str> {
    let off_i32 = off as i32;
    let width_i32 = width as i32;
    if off_i32 < -(BPF_STACK_SIZE as i32) || off_i32 > -1 {
        return Err("stack offset out of bounds (-512..-1)");
    }
    if off_i32 + width_i32 > 0 {
        return Err("stack access overflows frame pointer");
    }
    Ok((BPF_STACK_SIZE as i32 + off_i32) as usize)
}

fn check_jump_target(pc: usize, off: i16, len: usize) -> Result<usize, &'static str> {
    let target = (pc as isize) + 1 + (off as isize);
    if target <= pc as isize {
        return Err("backward jump rejected (program must be loop-free DAG)");
    }
    if target >= len as isize {
        return Err("jump target out of bounds");
    }
    Ok(target as usize)
}

fn check_syntactic_invariants(insns: &[EbpfInsn]) -> Result<(), &'static str> {
    let len = insns.len();
    for (pc, &insn) in insns.iter().enumerate() {
        let dst = insn.dst();
        let src = insn.src();
        if dst as usize >= BPF_REG_COUNT || src as usize >= BPF_REG_COUNT {
            return Err("invalid register index (must be R0..R10)");
        }
        match insn.class() {
            BPF_ALU64 => {
                if dst == BPF_REG_FP {
                    return Err("write to read-only frame pointer R10");
                }
                let op = insn.op();
                if !matches!(
                    op,
                    BPF_ADD
                        | BPF_SUB
                        | BPF_MUL
                        | BPF_DIV
                        | BPF_OR
                        | BPF_AND
                        | BPF_LSH
                        | BPF_RSH
                        | BPF_XOR
                        | BPF_MOV
                ) {
                    return Err("unsupported ALU64 opcode");
                }
                if insn.src_kind() == BPF_K {
                    if op == BPF_DIV && insn.imm == 0 {
                        return Err("division by zero immediate");
                    }
                    if matches!(op, BPF_LSH | BPF_RSH) && (insn.imm < 0 || insn.imm >= 64) {
                        return Err("shift amount immediate out of range (0..63)");
                    }
                }
            }
            BPF_LDX => {
                if dst == BPF_REG_FP {
                    return Err("load into read-only frame pointer R10");
                }
                if insn.mode() != BPF_MEM {
                    return Err("unsupported LDX mode");
                }
                let _ = mem_width(insn.size())?;
            }
            BPF_STX => {
                if insn.mode() != BPF_MEM {
                    return Err("unsupported STX mode");
                }
                let _ = mem_width(insn.size())?;
            }
            BPF_JMP => match insn.op() {
                BPF_JA => {
                    if insn.src_kind() != BPF_K {
                        return Err("BPF_JA requires immediate offset");
                    }
                    let _ = check_jump_target(pc, insn.off, len)?;
                }
                BPF_JEQ | BPF_JGT | BPF_JGE | BPF_JNE => {
                    let _ = check_jump_target(pc, insn.off, len)?;
                }
                BPF_CALL => {
                    if insn.src_kind() != BPF_K || dst != 0 || src != 0 || insn.off != 0 {
                        return Err("malformed BPF_CALL encoding");
                    }
                    if !matches!(insn.imm, BPF_FUNC_KTIME_GET_NS | BPF_FUNC_GET_CURRENT_PID) {
                        return Err("non-whitelisted helper call");
                    }
                }
                BPF_EXIT => {
                    if insn.src_kind() != BPF_K || dst != 0 || src != 0 || insn.off != 0 {
                        return Err("malformed BPF_EXIT encoding");
                    }
                }
                _ => return Err("unsupported JMP opcode"),
            },
            _ => return Err("unsupported eBPF instruction class"),
        }
    }
    Ok(())
}

/// Statically verifies an eBPF instruction slice and returns verification metrics.
pub fn verify_ebpf_program(insns: &[EbpfInsn]) -> Result<EbpfVerifyInfo, &'static str> {
    if insns.is_empty() {
        return Err("empty eBPF program");
    }
    if insns.len() > MAX_EXEC_STEPS {
        return Err("eBPF program exceeds maximum instruction count");
    }

    check_syntactic_invariants(insns)?;

    let len = insns.len();
    let mut entry_states: Vec<Option<VerifierState>> = vec![None; len];
    let mut max_depth: Vec<usize> = vec![0; len];
    entry_states[0] = Some(VerifierState::entry());

    let mut reachable_insns = 0usize;
    let mut stack_bytes_used = 0usize;
    let mut helper_calls = 0usize;
    let mut exit_count = 0usize;
    let mut max_steps = 0usize;

    for pc in 0..len {
        let mut state = match entry_states[pc] {
            Some(s) => s,
            None => continue,
        };
        reachable_insns += 1;
        let step_count = max_depth[pc] + 1;
        let insn = insns[pc];
        let dst = insn.dst() as usize;
        let src = insn.src() as usize;

        match insn.class() {
            BPF_ALU64 => {
                let op = insn.op();
                if op == BPF_MOV {
                    if insn.src_kind() == BPF_K {
                        state.regs[dst] = RegType::Scalar;
                    } else {
                        if state.regs[src] == RegType::Uninit {
                            return Err("read from uninitialized source register");
                        }
                        state.regs[dst] = state.regs[src];
                    }
                } else {
                    if state.regs[dst] != RegType::Scalar {
                        return Err("ALU64 destination must be initialized scalar");
                    }
                    if insn.src_kind() == BPF_X && state.regs[src] != RegType::Scalar {
                        return Err("ALU64 source must be initialized scalar");
                    }
                    state.regs[dst] = RegType::Scalar;
                }
                propagate(&mut entry_states, &mut max_depth, pc + 1, state, step_count)?;
            }
            BPF_LDX => {
                let width = mem_width(insn.size())?;
                match state.regs[src] {
                    RegType::PtrToStack => {
                        let start = check_stack_offset(insn.off, width)?;
                        if !state.is_stack_init(start, width) {
                            return Err("read from uninitialized stack slot");
                        }
                        let depth = (-insn.off) as usize;
                        if depth > stack_bytes_used {
                            stack_bytes_used = depth;
                        }
                    }
                    RegType::PtrToCtx => {
                        if insn.off < 0 {
                            return Err("negative context offset out of bounds");
                        }
                        let end = (insn.off as usize)
                            .checked_add(width)
                            .ok_or("context offset overflow")?;
                        if end > MAX_CTX_SIZE {
                            return Err("context offset exceeds verifier bound");
                        }
                    }
                    RegType::Uninit => return Err("dereference of uninitialized register"),
                    RegType::Scalar => return Err("dereference of non-pointer scalar register"),
                }
                state.regs[dst] = RegType::Scalar;
                propagate(&mut entry_states, &mut max_depth, pc + 1, state, step_count)?;
            }
            BPF_STX => {
                let width = mem_width(insn.size())?;
                if state.regs[dst] != RegType::PtrToStack {
                    return Err("STX destination must be stack frame pointer R10");
                }
                if state.regs[src] != RegType::Scalar {
                    return Err("STX source must be initialized scalar");
                }
                let start = check_stack_offset(insn.off, width)?;
                state.mark_stack_init(start, width);
                let depth = (-insn.off) as usize;
                if depth > stack_bytes_used {
                    stack_bytes_used = depth;
                }
                propagate(&mut entry_states, &mut max_depth, pc + 1, state, step_count)?;
            }
            BPF_JMP => match insn.op() {
                BPF_JA => {
                    let target = check_jump_target(pc, insn.off, len)?;
                    propagate(&mut entry_states, &mut max_depth, target, state, step_count)?;
                }
                BPF_JEQ | BPF_JGT | BPF_JGE | BPF_JNE => {
                    if state.regs[dst] != RegType::Scalar {
                        return Err("branch destination must be initialized scalar");
                    }
                    if insn.src_kind() == BPF_X && state.regs[src] != RegType::Scalar {
                        return Err("branch source must be initialized scalar");
                    }
                    let target = check_jump_target(pc, insn.off, len)?;
                    propagate(&mut entry_states, &mut max_depth, target, state, step_count)?;
                    propagate(&mut entry_states, &mut max_depth, pc + 1, state, step_count)?;
                }
                BPF_CALL => {
                    helper_calls += 1;
                    for r in 1..=5 {
                        state.regs[r] = RegType::Uninit;
                    }
                    state.regs[0] = RegType::Scalar;
                    propagate(&mut entry_states, &mut max_depth, pc + 1, state, step_count)?;
                }
                BPF_EXIT => {
                    if state.regs[0] != RegType::Scalar {
                        return Err("BPF_EXIT requires initialized scalar R0");
                    }
                    exit_count += 1;
                    if step_count > max_steps {
                        max_steps = step_count;
                    }
                }
                _ => return Err("unsupported JMP opcode"),
            },
            _ => return Err("unsupported eBPF instruction class"),
        }
    }

    if exit_count == 0 {
        return Err("program has no reachable BPF_EXIT");
    }

    Ok(EbpfVerifyInfo {
        insn_count: len,
        reachable_insns,
        stack_bytes_used,
        helper_calls,
        max_steps,
        exit_count,
    })
}

fn propagate(
    entry_states: &mut [Option<VerifierState>],
    max_depth: &mut [usize],
    target: usize,
    incoming: VerifierState,
    step_count: usize,
) -> Result<(), &'static str> {
    if target >= entry_states.len() {
        return Err("program must terminate with BPF_EXIT");
    }
    match &mut entry_states[target] {
        Some(existing) => existing.merge_from(&incoming),
        None => entry_states[target] = Some(incoming),
    }
    if step_count > max_depth[target] {
        max_depth[target] = step_count;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum RuntimeVal {
    Scalar(u64),
    CtxPtr,
    StackPtr,
}

impl RuntimeVal {
    fn as_scalar(self) -> Result<u64, &'static str> {
        match self {
            Self::Scalar(v) => Ok(v),
            _ => Err("expected scalar register value"),
        }
    }
}

fn read_le_bytes(buf: &[u8], start: usize, width: usize) -> Result<u64, &'static str> {
    let end = start.checked_add(width).ok_or("memory read overflow")?;
    if end > buf.len() {
        return Err("memory read out of bounds");
    }
    let mut tmp = [0u8; 8];
    tmp[..width].copy_from_slice(&buf[start..end]);
    Ok(u64::from_le_bytes(tmp))
}

fn write_le_bytes(buf: &mut [u8], start: usize, width: usize, value: u64) -> Result<(), &'static str> {
    let end = start.checked_add(width).ok_or("memory write overflow")?;
    if end > buf.len() {
        return Err("memory write out of bounds");
    }
    let bytes = value.to_le_bytes();
    buf[start..end].copy_from_slice(&bytes[..width]);
    Ok(())
}

/// Verifies and executes an eBPF program against `ctx`, returning `R0` on `BPF_EXIT`.
pub fn exec_ebpf(insns: &[EbpfInsn], ctx: &EbpfContext<'_>) -> Result<u64, &'static str> {
    let _ = verify_ebpf_program(insns)?;

    let mut regs = [RuntimeVal::Scalar(0); BPF_REG_COUNT];
    regs[1] = RuntimeVal::CtxPtr;
    regs[BPF_REG_FP as usize] = RuntimeVal::StackPtr;
    let mut stack = [0u8; BPF_STACK_SIZE];

    let mut pc = 0usize;
    let mut steps = 0usize;
    loop {
        if pc >= insns.len() {
            return Err("program counter escaped bounds");
        }
        steps += 1;
        if steps > MAX_EXEC_STEPS {
            return Err("execution step limit exceeded");
        }

        let insn = insns[pc];
        let dst = insn.dst() as usize;
        let src = insn.src() as usize;

        match insn.class() {
            BPF_ALU64 => {
                let op = insn.op();
                if op == BPF_MOV {
                    regs[dst] = if insn.src_kind() == BPF_K {
                        RuntimeVal::Scalar(insn.imm as i64 as u64)
                    } else {
                        regs[src]
                    };
                } else {
                    let lhs = regs[dst].as_scalar()?;
                    let rhs = if insn.src_kind() == BPF_K {
                        insn.imm as i64 as u64
                    } else {
                        regs[src].as_scalar()?
                    };
                    let out = match op {
                        BPF_ADD => lhs.wrapping_add(rhs),
                        BPF_SUB => lhs.wrapping_sub(rhs),
                        BPF_MUL => lhs.wrapping_mul(rhs),
                        BPF_DIV => {
                            if rhs == 0 {
                                return Err("division by zero");
                            }
                            lhs / rhs
                        }
                        BPF_OR => lhs | rhs,
                        BPF_AND => lhs & rhs,
                        BPF_LSH => lhs.wrapping_shl((rhs & 63) as u32),
                        BPF_RSH => lhs.wrapping_shr((rhs & 63) as u32),
                        BPF_XOR => lhs ^ rhs,
                        _ => return Err("unsupported ALU64 opcode"),
                    };
                    regs[dst] = RuntimeVal::Scalar(out);
                }
                pc += 1;
            }
            BPF_LDX => {
                let width = mem_width(insn.size())?;
                let value = match regs[src] {
                    RuntimeVal::StackPtr => {
                        let start = check_stack_offset(insn.off, width)?;
                        read_le_bytes(&stack, start, width)?
                    }
                    RuntimeVal::CtxPtr => {
                        if insn.off < 0 {
                            return Err("negative context offset out of bounds");
                        }
                        read_le_bytes(ctx.data, insn.off as usize, width)?
                    }
                    RuntimeVal::Scalar(_) => return Err("dereference of scalar register"),
                };
                regs[dst] = RuntimeVal::Scalar(value);
                pc += 1;
            }
            BPF_STX => {
                let width = mem_width(insn.size())?;
                match regs[dst] {
                    RuntimeVal::StackPtr => {
                        let start = check_stack_offset(insn.off, width)?;
                        let val = regs[src].as_scalar()?;
                        write_le_bytes(&mut stack, start, width, val)?;
                    }
                    _ => return Err("STX destination must be stack pointer"),
                }
                pc += 1;
            }
            BPF_JMP => match insn.op() {
                BPF_JA => {
                    pc = check_jump_target(pc, insn.off, insns.len())?;
                }
                BPF_JEQ | BPF_JGT | BPF_JGE | BPF_JNE => {
                    let lhs = regs[dst].as_scalar()?;
                    let rhs = if insn.src_kind() == BPF_K {
                        insn.imm as i64 as u64
                    } else {
                        regs[src].as_scalar()?
                    };
                    let take = match insn.op() {
                        BPF_JEQ => lhs == rhs,
                        BPF_JGT => lhs > rhs,
                        BPF_JGE => lhs >= rhs,
                        BPF_JNE => lhs != rhs,
                        _ => false,
                    };
                    pc = if take {
                        check_jump_target(pc, insn.off, insns.len())?
                    } else {
                        pc + 1
                    };
                }
                BPF_CALL => {
                    let ret = match insn.imm {
                        BPF_FUNC_KTIME_GET_NS => ctx.ktime_ns,
                        BPF_FUNC_GET_CURRENT_PID => ctx.pid as u64,
                        _ => return Err("non-whitelisted helper call"),
                    };
                    regs[0] = RuntimeVal::Scalar(ret);
                    pc += 1;
                }
                BPF_EXIT => {
                    return regs[0].as_scalar();
                }
                _ => return Err("unsupported JMP opcode"),
            },
            _ => return Err("unsupported eBPF instruction class"),
        }
    }
}

/// Kprobe folded-stack aggregator outputting Brendan Gregg flamegraph format lines.
pub struct FlamegraphProfiler {
    stacks: BTreeMap<String, u64>,
    total_samples: u64,
}

impl Default for FlamegraphProfiler {
    fn default() -> Self {
        Self::new()
    }
}

impl FlamegraphProfiler {
    /// Creates an empty folded-stack profiler.
    pub fn new() -> Self {
        Self {
            stacks: BTreeMap::new(),
            total_samples: 0,
        }
    }

    /// Records a single hit for the provided call stack frames (root-to-leaf order).
    pub fn record_stack(&mut self, frames: &[&str]) {
        self.record_stack_count(frames, 1);
    }

    /// Records `count` hits for the provided call stack frames (root-to-leaf order).
    pub fn record_stack_count(&mut self, frames: &[&str], count: u64) {
        if frames.is_empty() || count == 0 {
            return;
        }
        let mut key = String::new();
        for frame in frames {
            if frame.is_empty() {
                continue;
            }
            if !key.is_empty() {
                key.push(';');
            }
            key.push_str(frame);
        }
        if key.is_empty() {
            return;
        }
        let entry = self.stacks.entry(key).or_insert(0);
        *entry = entry.saturating_add(count);
        self.total_samples = self.total_samples.saturating_add(count);
    }

    /// Executes a verified kprobe eBPF filter; records the stack sample when it returns non-zero.
    pub fn record_kprobe_sample(
        &mut self,
        frames: &[&str],
        filter: &[EbpfInsn],
        ctx: &EbpfContext<'_>,
    ) -> Result<u64, &'static str> {
        let verdict = exec_ebpf(filter, ctx)?;
        if verdict != 0 {
            self.record_stack(frames);
        }
        Ok(verdict)
    }

    /// Returns the total number of aggregated sample hits.
    pub fn total_samples(&self) -> u64 {
        self.total_samples
    }

    /// Returns the number of distinct call stacks recorded.
    pub fn unique_stacks(&self) -> usize {
        self.stacks.len()
    }

    /// Renders all recorded stacks as sorted Brendan Gregg folded flamegraph lines.
    pub fn render_folded(&self) -> Vec<String> {
        self.stacks
            .iter()
            .map(|(stack, count)| format!("{} {}", stack, count))
            .collect()
    }

    /// Renders folded flamegraph output separated by LF newlines.
    pub fn render_folded_text(&self) -> String {
        self.render_folded().join("\n")
    }
}

/// Self-test covering valid eBPF execution, all negative verifier rejections,
/// runtime divide-by-zero & context bounds checks, and flamegraph aggregation.
pub fn ebpf_selftest() -> bool {
    // 1. Valid program exercising ctx load, stack store/load, all ALU64 ops, branches, and helpers.
    let prog = [
        EbpfInsn::mov64_reg(6, 1),                      // R6 = ctx ptr (saved across helper calls)
        EbpfInsn::call(BPF_FUNC_GET_CURRENT_PID),       // R0 = pid (42)
        EbpfInsn::stx_mem(BPF_DW, BPF_REG_FP, 0, -8),   // [R10 - 8] = 42
        EbpfInsn::call(BPF_FUNC_KTIME_GET_NS),          // R0 = ktime (1000)
        EbpfInsn::ldx_mem(BPF_DW, 7, BPF_REG_FP, -8),   // R7 = 42
        EbpfInsn::ldx_mem(BPF_W, 8, 6, 0),              // R8 = ctx[0..4] LE (10)
        EbpfInsn::alu64_reg(BPF_ADD, 7, 8),             // R7 = 52
        EbpfInsn::alu64_imm(BPF_SUB, 7, 2),             // R7 = 50
        EbpfInsn::alu64_imm(BPF_MUL, 7, 4),             // R7 = 200
        EbpfInsn::alu64_imm(BPF_DIV, 7, 5),             // R7 = 40
        EbpfInsn::alu64_imm(BPF_LSH, 7, 1),             // R7 = 80
        EbpfInsn::alu64_imm(BPF_RSH, 7, 2),             // R7 = 20
        EbpfInsn::alu64_imm(BPF_OR, 7, 0x05),           // R7 = 21
        EbpfInsn::alu64_imm(BPF_AND, 7, 0x1F),          // R7 = 21
        EbpfInsn::alu64_imm(BPF_XOR, 7, 0x01),          // R7 = 20
        EbpfInsn::alu64_reg(BPF_ADD, 0, 7),             // R0 = 1020
        EbpfInsn::jmp_imm(BPF_JGT, 0, 1000, 1),         // taken -> skip next MOV
        EbpfInsn::mov64_imm(0, 0),                      // skipped
        EbpfInsn::jmp_imm(BPF_JEQ, 0, 1020, 1),         // taken -> skip next MOV
        EbpfInsn::mov64_imm(0, 1),                      // skipped
        EbpfInsn::jmp_imm(BPF_JGE, 0, 1020, 1),         // taken -> skip next MOV
        EbpfInsn::mov64_imm(0, 2),                      // skipped
        EbpfInsn::jmp_imm(BPF_JNE, 0, 999, 1),          // taken -> skip next MOV
        EbpfInsn::mov64_imm(0, 3),                      // skipped
        EbpfInsn::ja(1),                                // skip dead trap
        EbpfInsn::mov64_imm(0, 4),                      // skipped
        EbpfInsn::exit(),                               // return 1020
    ];

    let info = match verify_ebpf_program(&prog) {
        Ok(i) => i,
        Err(_) => return false,
    };
    if info.helper_calls != 2 || info.stack_bytes_used != 8 || info.exit_count != 1 {
        return false;
    }

    let ctx_data = 10u32.to_le_bytes();
    let ctx = EbpfContext {
        data: &ctx_data,
        ktime_ns: 1000,
        pid: 42,
    };
    if exec_ebpf(&prog, &ctx) != Ok(1020) {
        return false;
    }

    // 2. Runtime divide-by-zero via register operand must fail cleanly.
    let div_zero_reg = [
        EbpfInsn::mov64_imm(0, 100),
        EbpfInsn::ldx_mem(BPF_W, 2, 1, 0), // reads 0 from zeroed ctx below
        EbpfInsn::alu64_reg(BPF_DIV, 0, 2),
        EbpfInsn::exit(),
    ];
    let zero_ctx = EbpfContext {
        data: &[0u8; 4],
        ktime_ns: 0,
        pid: 1,
    };
    if exec_ebpf(&div_zero_reg, &zero_ctx).is_ok() {
        return false;
    }

    // 3. Runtime context out-of-bounds read must fail cleanly.
    let oob_ctx_prog = [EbpfInsn::ldx_mem(BPF_DW, 0, 1, 0), EbpfInsn::exit()];
    if exec_ebpf(&oob_ctx_prog, &zero_ctx).is_ok() {
        return false;
    }

    // 4. Negative verifier rejection suite.
    let rejected: &[&[EbpfInsn]] = &[
        // Empty program
        &[],
        // Missing BPF_EXIT (fallthrough)
        &[EbpfInsn::mov64_imm(0, 1)],
        // Self-loop backward jump (off = -1)
        &[EbpfInsn::mov64_imm(0, 0), EbpfInsn::ja(-1), EbpfInsn::exit()],
        // Multi-instruction backward loop (off = -2)
        &[
            EbpfInsn::mov64_imm(0, 0),
            EbpfInsn::alu64_imm(BPF_ADD, 0, 1),
            EbpfInsn::jmp_imm(BPF_JNE, 0, 10, -2),
            EbpfInsn::exit(),
        ],
        // Uninitialized register read
        &[EbpfInsn::mov64_reg(0, 2), EbpfInsn::exit()],
        // Register initialized only on one branch of a diamond
        &[
            EbpfInsn::ldx_mem(BPF_B, 2, 1, 0),
            EbpfInsn::jmp_imm(BPF_JEQ, 2, 0, 1),
            EbpfInsn::mov64_imm(3, 7),
            EbpfInsn::mov64_reg(0, 3),
            EbpfInsn::exit(),
        ],
        // Write to read-only frame pointer R10
        &[EbpfInsn::mov64_imm(BPF_REG_FP, 0), EbpfInsn::exit()],
        &[EbpfInsn::alu64_imm(BPF_ADD, BPF_REG_FP, 8), EbpfInsn::exit()],
        &[
            EbpfInsn::ldx_mem(BPF_DW, BPF_REG_FP, 1, 0),
            EbpfInsn::exit(),
        ],
        // Divide-by-zero immediate
        &[
            EbpfInsn::mov64_imm(0, 9),
            EbpfInsn::alu64_imm(BPF_DIV, 0, 0),
            EbpfInsn::exit(),
        ],
        // Out-of-bounds stack offsets (< -512, > -1, and straddling frame pointer 0)
        &[
            EbpfInsn::mov64_imm(0, 1),
            EbpfInsn::stx_mem(BPF_B, BPF_REG_FP, 0, -513),
            EbpfInsn::exit(),
        ],
        &[
            EbpfInsn::mov64_imm(0, 1),
            EbpfInsn::stx_mem(BPF_B, BPF_REG_FP, 0, 0),
            EbpfInsn::exit(),
        ],
        &[
            EbpfInsn::mov64_imm(0, 1),
            EbpfInsn::stx_mem(BPF_DW, BPF_REG_FP, 0, -4),
            EbpfInsn::exit(),
        ],
        // Uninitialized stack slot read
        &[
            EbpfInsn::ldx_mem(BPF_DW, 0, BPF_REG_FP, -8),
            EbpfInsn::exit(),
        ],
        // Out-of-bounds jump target
        &[EbpfInsn::ja(5), EbpfInsn::exit()],
        // Non-whitelisted helper call
        &[EbpfInsn::call(99), EbpfInsn::exit()],
        // Write to read-only context pointer R1
        &[
            EbpfInsn::mov64_imm(0, 1),
            EbpfInsn::stx_mem(BPF_B, 1, 0, 0),
            EbpfInsn::exit(),
        ],
    ];

    for bad in rejected {
        if verify_ebpf_program(bad).is_ok() {
            return false;
        }
    }

    // 5. Kprobe execution + Brendan Gregg flamegraph folded-stack aggregation.
    let mut prof = FlamegraphProfiler::new();
    prof.record_stack_count(&["kmain", "net::poll", "tcp::rx"], 41);
    let filter = [EbpfInsn::call(BPF_FUNC_GET_CURRENT_PID), EbpfInsn::exit()];
    if prof.record_kprobe_sample(&["kmain", "net::poll", "tcp::rx"], &filter, &ctx) != Ok(42) {
        return false;
    }
    prof.record_stack_count(&["kmain", "sched::tick"], 8);

    if prof.total_samples() != 50 || prof.unique_stacks() != 2 {
        return false;
    }
    let lines = prof.render_folded();
    lines == ["kmain;net::poll;tcp::rx 42", "kmain;sched::tick 8"]
}
