//! Pure-Rust `#![no_std]` WebAssembly 1.0 MVP Binary Decoder & Stack-Machine Interpreter (`user/wasm.rs`).
//!
//! Decodes standard `\0asm` v1 `.wasm` binary modules (Type, Function, Memory, Export, Code sections)
//! and executes pure-integer WebAssembly 1.0 MVP instructions (`local.*`, `i32.*`, `i64.*`,
//! `block`/`loop`/`if`/`else`/`br`/`br_if`/`call`/`return`, linear memory `i32.load`/`i32.store`)
//! with deterministic step budget protection.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::serial_println;

const MAX_STEPS: usize = 200_000;
const MAX_CALL_DEPTH: usize = 32;

#[derive(Clone)]
struct FuncType {
    params: usize,
    results: usize,
}

#[derive(Clone)]
struct Export {
    name: String,
    kind: u8,
    index: usize,
}

#[derive(Clone)]
struct CodeBody {
    extra_locals: usize,
    code: Vec<u8>,
}

pub struct WasmModule {
    types: Vec<FuncType>,
    funcs: Vec<usize>,
    exports: Vec<Export>,
    bodies: Vec<CodeBody>,
    mem_pages: usize,
}

#[derive(Clone, Copy)]
struct Frame {
    kind: u8, // 0=block, 1=loop, 2=if
    start_pc: usize,
    end_pc: usize,
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }

    fn rem(&self) -> usize {
        self.b.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Result<u8, &'static str> {
        if self.pos >= self.b.len() {
            return Err("Wasm unexpected EOF");
        }
        let v = self.b[self.pos];
        self.pos += 1;
        Ok(v)
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        if self.pos + n > self.b.len() {
            return Err("Wasm slice out of bounds");
        }
        let s = &self.b[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn read_u32_leb(&mut self) -> Result<u32, &'static str> {
        let mut res = 0u32;
        let mut shift = 0u32;
        for _ in 0..5 {
            let byte = self.read_u8()?;
            res |= ((byte & 0x7F) as u32) << shift;
            if (byte & 0x80) == 0 {
                return Ok(res);
            }
            shift += 7;
        }
        Err("Invalid LEB128 u32")
    }

    fn read_i32_leb(&mut self) -> Result<i32, &'static str> {
        let mut res = 0i32;
        let mut shift = 0u32;
        let mut byte = 0u8;
        for _ in 0..5 {
            byte = self.read_u8()?;
            res |= ((byte & 0x7F) as i32) << shift;
            shift += 7;
            if (byte & 0x80) == 0 {
                break;
            }
        }
        if shift < 32 && (byte & 0x40) != 0 {
            res |= !0i32 << shift;
        }
        Ok(res)
    }

    fn read_i64_leb(&mut self) -> Result<i64, &'static str> {
        let mut res = 0i64;
        let mut shift = 0u32;
        let mut byte = 0u8;
        for _ in 0..10 {
            byte = self.read_u8()?;
            res |= ((byte & 0x7F) as i64) << shift;
            shift += 7;
            if (byte & 0x80) == 0 {
                break;
            }
        }
        if shift < 64 && (byte & 0x40) != 0 {
            res |= !0i64 << shift;
        }
        Ok(res)
    }
}

impl WasmModule {
    /// Decodes a standard WebAssembly 1.0 MVP binary module (`\0asm\x01\x00\x00\x00`).
    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() < 8 || &bytes[0..4] != b"\0asm" || &bytes[4..8] != [1, 0, 0, 0] {
            return Err("Invalid WebAssembly 1.0 magic/version header");
        }
        let mut r = Reader::new(&bytes[8..]);
        let mut types = Vec::new();
        let mut funcs = Vec::new();
        let mut exports = Vec::new();
        let mut bodies = Vec::new();
        let mut mem_pages = 1usize;

        while r.rem() > 0 {
            let sec_id = r.read_u8()?;
            let sec_len = r.read_u32_leb()? as usize;
            let sec_bytes = r.read_bytes(sec_len)?;
            let mut sr = Reader::new(sec_bytes);
            match sec_id {
                1 => {
                    // Type section
                    let cnt = sr.read_u32_leb()? as usize;
                    for _ in 0..cnt {
                        let tag = sr.read_u8()?;
                        if tag != 0x60 {
                            return Err("Unsupported Wasm type tag");
                        }
                        let np = sr.read_u32_leb()? as usize;
                        let _ = sr.read_bytes(np)?;
                        let nr = sr.read_u32_leb()? as usize;
                        let _ = sr.read_bytes(nr)?;
                        types.push(FuncType {
                            params: np,
                            results: nr,
                        });
                    }
                }
                3 => {
                    // Function section
                    let cnt = sr.read_u32_leb()? as usize;
                    for _ in 0..cnt {
                        funcs.push(sr.read_u32_leb()? as usize);
                    }
                }
                5 => {
                    // Memory section
                    let cnt = sr.read_u32_leb()? as usize;
                    if cnt > 0 {
                        let flags = sr.read_u8()?;
                        let min_p = sr.read_u32_leb()? as usize;
                        if (flags & 1) != 0 {
                            let _ = sr.read_u32_leb()?;
                        }
                        mem_pages = min_p.clamp(1, 4);
                    }
                }
                7 => {
                    // Export section
                    let cnt = sr.read_u32_leb()? as usize;
                    for _ in 0..cnt {
                        let nlen = sr.read_u32_leb()? as usize;
                        let nb = sr.read_bytes(nlen)?;
                        let name = String::from(String::from_utf8_lossy(nb));
                        let kind = sr.read_u8()?;
                        let index = sr.read_u32_leb()? as usize;
                        exports.push(Export { name, kind, index });
                    }
                }
                10 => {
                    // Code section
                    let cnt = sr.read_u32_leb()? as usize;
                    for _ in 0..cnt {
                        let blen = sr.read_u32_leb()? as usize;
                        let bslice = sr.read_bytes(blen)?;
                        let mut br = Reader::new(bslice);
                        let ldecl_cnt = br.read_u32_leb()? as usize;
                        let mut extra_locals = 0usize;
                        for _ in 0..ldecl_cnt {
                            let c = br.read_u32_leb()? as usize;
                            let _t = br.read_u8()?;
                            extra_locals = extra_locals.saturating_add(c);
                        }
                        let code = bslice[br.pos..].to_vec();
                        bodies.push(CodeBody { extra_locals, code });
                    }
                }
                _ => {}
            }
        }

        Ok(Self {
            types,
            funcs,
            exports,
            bodies,
            mem_pages,
        })
    }

    pub fn export_names(&self) -> Vec<String> {
        self.exports
            .iter()
            .filter(|e| e.kind == 0)
            .map(|e| e.name.clone())
            .collect()
    }

    /// Invokes an exported Wasm function by name with `i64` arguments (returned as `i64`).
    pub fn invoke(&self, export_name: &str, args: &[i64]) -> Result<i64, &'static str> {
        let exp = self
            .exports
            .iter()
            .find(|e| e.kind == 0 && e.name == export_name)
            .ok_or("Wasm exported function not found")?;
        let mut memory = vec![0u8; self.mem_pages * 65536];
        let mut steps = 0usize;
        self.exec_func(exp.index, args, &mut memory, &mut steps, 0)
    }

    fn find_matching_end(code: &[u8], start: usize) -> Result<(Option<usize>, usize), &'static str> {
        let mut pc = start;
        let mut depth = 0usize;
        let mut else_pos: Option<usize> = None;
        while pc < code.len() {
            let op = code[pc];
            pc += 1;
            match op {
                0x02 | 0x03 | 0x04 => {
                    // block / loop / if + blocktype byte
                    depth += 1;
                    pc = pc.saturating_add(1);
                }
                0x05 => {
                    if depth == 0 && else_pos.is_none() {
                        else_pos = Some(pc);
                    }
                }
                0x0B => {
                    if depth == 0 {
                        return Ok((else_pos, pc));
                    }
                    depth -= 1;
                }
                0x0C | 0x0D | 0x10 | 0x20 | 0x21 | 0x22 | 0x41 => {
                    let mut r = Reader { b: code, pos: pc };
                    let _ = r.read_u32_leb()?;
                    pc = r.pos;
                }
                0x42 => {
                    let mut r = Reader { b: code, pos: pc };
                    let _ = r.read_i64_leb()?;
                    pc = r.pos;
                }
                0x28 | 0x36 => {
                    let mut r = Reader { b: code, pos: pc };
                    let _ = r.read_u32_leb()?;
                    let _ = r.read_u32_leb()?;
                    pc = r.pos;
                }
                _ => {}
            }
        }
        Err("Unclosed Wasm structured control block")
    }

    fn exec_func(
        &self,
        func_idx: usize,
        args: &[i64],
        memory: &mut [u8],
        steps: &mut usize,
        depth: usize,
    ) -> Result<i64, &'static str> {
        if depth >= MAX_CALL_DEPTH {
            return Err("Wasm call stack overflow");
        }
        let type_idx = *self.funcs.get(func_idx).ok_or("Invalid Wasm func idx")?;
        let ftype = self.types.get(type_idx).ok_or("Invalid Wasm type idx")?;
        let body = self.bodies.get(func_idx).ok_or("Missing Wasm code body")?;

        let mut locals = vec![0i64; ftype.params + body.extra_locals];
        for i in 0..ftype.params.min(args.len()) {
            locals[i] = args[i];
        }

        let code = body.code.as_slice();
        let mut stack: Vec<i64> = Vec::with_capacity(64);
        let mut frames: Vec<Frame> = Vec::new();
        let mut pc = 0usize;

        while pc < code.len() {
            *steps += 1;
            if *steps > MAX_STEPS {
                return Err("Wasm execution step budget exceeded");
            }
            let op = code[pc];
            pc += 1;
            match op {
                0x00 => return Err("Wasm trap: unreachable"),
                0x01 => {}
                0x02 => {
                    // block
                    pc += 1; // blocktype
                    let (_, end_pc) = Self::find_matching_end(code, pc)?;
                    frames.push(Frame { kind: 0, start_pc: pc, end_pc });
                }
                0x03 => {
                    // loop
                    pc += 1;
                    let (_, end_pc) = Self::find_matching_end(code, pc)?;
                    frames.push(Frame { kind: 1, start_pc: pc, end_pc });
                }
                0x04 => {
                    // if
                    pc += 1;
                    let cond = stack.pop().ok_or("Wasm stack underflow")?;
                    let (else_opt, end_pc) = Self::find_matching_end(code, pc)?;
                    if cond != 0 {
                        frames.push(Frame { kind: 2, start_pc: pc, end_pc });
                    } else if let Some(ep) = else_opt {
                        frames.push(Frame { kind: 2, start_pc: ep, end_pc });
                        pc = ep;
                    } else {
                        pc = end_pc;
                    }
                }
                0x05 => {
                    // else (reached from taken 'if' branch -> jump to end)
                    if let Some(f) = frames.pop() {
                        pc = f.end_pc;
                    }
                }
                0x0B => {
                    // end
                    if frames.pop().is_none() {
                        break;
                    }
                }
                0x0C | 0x0D => {
                    // br / br_if
                    let mut r = Reader { b: code, pos: pc };
                    let label = r.read_u32_leb()? as usize;
                    pc = r.pos;
                    let take = if op == 0x0C {
                        true
                    } else {
                        stack.pop().ok_or("Wasm stack underflow")? != 0
                    };
                    if take {
                        if label >= frames.len() {
                            break;
                        }
                        let target_idx = frames.len() - 1 - label;
                        let target = frames[target_idx];
                        if target.kind == 1 {
                            frames.truncate(target_idx + 1);
                            pc = target.start_pc;
                        } else {
                            frames.truncate(target_idx);
                            pc = target.end_pc;
                        }
                    }
                }
                0x0F => break, // return
                0x10 => {
                    // call
                    let mut r = Reader { b: code, pos: pc };
                    let callee = r.read_u32_leb()? as usize;
                    pc = r.pos;
                    let c_tidx = *self.funcs.get(callee).ok_or("Invalid callee")?;
                    let c_type = self.types.get(c_tidx).ok_or("Invalid callee type")?;
                    if stack.len() < c_type.params {
                        return Err("Wasm call underflow");
                    }
                    let base = stack.len() - c_type.params;
                    let c_args = stack[base..].to_vec();
                    stack.truncate(base);
                    let res = self.exec_func(callee, &c_args, memory, steps, depth + 1)?;
                    if c_type.results > 0 {
                        stack.push(res);
                    }
                }
                0x1A => {
                    let _ = stack.pop();
                }
                0x1B => {
                    let c = stack.pop().ok_or("underflow")?;
                    let v2 = stack.pop().ok_or("underflow")?;
                    let v1 = stack.pop().ok_or("underflow")?;
                    stack.push(if c != 0 { v1 } else { v2 });
                }
                0x20 => {
                    let mut r = Reader { b: code, pos: pc };
                    let idx = r.read_u32_leb()? as usize;
                    pc = r.pos;
                    stack.push(*locals.get(idx).ok_or("local OOB")?);
                }
                0x21 => {
                    let mut r = Reader { b: code, pos: pc };
                    let idx = r.read_u32_leb()? as usize;
                    pc = r.pos;
                    let v = stack.pop().ok_or("underflow")?;
                    if idx >= locals.len() {
                        return Err("local OOB");
                    }
                    locals[idx] = v;
                }
                0x22 => {
                    let mut r = Reader { b: code, pos: pc };
                    let idx = r.read_u32_leb()? as usize;
                    pc = r.pos;
                    let v = *stack.last().ok_or("underflow")?;
                    if idx >= locals.len() {
                        return Err("local OOB");
                    }
                    locals[idx] = v;
                }
                0x28 => {
                    // i32.load
                    let mut r = Reader { b: code, pos: pc };
                    let _align = r.read_u32_leb()?;
                    let offset = r.read_u32_leb()? as usize;
                    pc = r.pos;
                    let addr = (stack.pop().ok_or("underflow")? as u32 as usize).saturating_add(offset);
                    if addr + 4 > memory.len() {
                        return Err("Wasm memory OOB");
                    }
                    let val = i32::from_le_bytes([memory[addr], memory[addr + 1], memory[addr + 2], memory[addr + 3]]);
                    stack.push(val as i64);
                }
                0x36 => {
                    // i32.store
                    let mut r = Reader { b: code, pos: pc };
                    let _align = r.read_u32_leb()?;
                    let offset = r.read_u32_leb()? as usize;
                    pc = r.pos;
                    let val = stack.pop().ok_or("underflow")? as i32;
                    let addr = (stack.pop().ok_or("underflow")? as u32 as usize).saturating_add(offset);
                    if addr + 4 > memory.len() {
                        return Err("Wasm memory OOB");
                    }
                    memory[addr..addr + 4].copy_from_slice(&val.to_le_bytes());
                }
                0x41 => {
                    let mut r = Reader { b: code, pos: pc };
                    let v = r.read_i32_leb()?;
                    pc = r.pos;
                    stack.push(v as i64);
                }
                0x42 => {
                    let mut r = Reader { b: code, pos: pc };
                    let v = r.read_i64_leb()?;
                    pc = r.pos;
                    stack.push(v);
                }
                0x45 => {
                    let a = stack.pop().ok_or("underflow")? as i32;
                    stack.push(if a == 0 { 1 } else { 0 });
                }
                0x46..=0x4F => {
                    let b = stack.pop().ok_or("underflow")? as i32;
                    let a = stack.pop().ok_or("underflow")? as i32;
                    let cond = match op {
                        0x46 => a == b,
                        0x47 => a != b,
                        0x48 => a < b,
                        0x49 => (a as u32) < (b as u32),
                        0x4A => a > b,
                        0x4B => (a as u32) > (b as u32),
                        0x4C => a <= b,
                        0x4D => (a as u32) <= (b as u32),
                        0x4E => a >= b,
                        _ => (a as u32) >= (b as u32),
                    };
                    stack.push(if cond { 1 } else { 0 });
                }
                0x6A..=0x76 => {
                    let b = stack.pop().ok_or("underflow")? as i32;
                    let a = stack.pop().ok_or("underflow")? as i32;
                    let res: i32 = match op {
                        0x6A => a.wrapping_add(b),
                        0x6B => a.wrapping_sub(b),
                        0x6C => a.wrapping_mul(b),
                        0x6D => {
                            if b == 0 { return Err("Wasm div0"); }
                            a.wrapping_div(b)
                        }
                        0x6E => {
                            if b == 0 { return Err("Wasm div0"); }
                            ((a as u32) / (b as u32)) as i32
                        }
                        0x6F => {
                            if b == 0 { return Err("Wasm div0"); }
                            a.wrapping_rem(b)
                        }
                        0x70 => {
                            if b == 0 { return Err("Wasm div0"); }
                            ((a as u32) % (b as u32)) as i32
                        }
                        0x71 => a & b,
                        0x72 => a | b,
                        0x73 => a ^ b,
                        0x74 => a.wrapping_shl(b as u32),
                        0x75 => a.wrapping_shr(b as u32),
                        _ => ((a as u32).wrapping_shr(b as u32)) as i32,
                    };
                    stack.push(res as i64);
                }
                0x7C => {
                    let b = stack.pop().ok_or("underflow")?;
                    let a = stack.pop().ok_or("underflow")?;
                    stack.push(a.wrapping_add(b));
                }
                0x7D => {
                    let b = stack.pop().ok_or("underflow")?;
                    let a = stack.pop().ok_or("underflow")?;
                    stack.push(a.wrapping_sub(b));
                }
                0x7E => {
                    let b = stack.pop().ok_or("underflow")?;
                    let a = stack.pop().ok_or("underflow")?;
                    stack.push(a.wrapping_mul(b));
                }
                _ => return Err("Unsupported Wasm opcode"),
            }
        }
        Ok(if ftype.results > 0 { stack.pop().unwrap_or(0) } else { 0 })
    }
}

/// Real WebAssembly 1.0 MVP binary module exporting `add(i32, i32) -> i32` and `fib(i32) -> i32`.
pub const DEMO_WASM_BYTES: &[u8] = &[
    // Header: \0asm v1
    0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
    // Type section (id=1, len=12): 2 types: (i32,i32)->i32 and (i32)->i32
    0x01, 0x0C, 0x02,
    0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F,
    0x60, 0x01, 0x7F, 0x01, 0x7F,
    // Function section (id=3, len=3): func0=type0 (add), func1=type1 (fib)
    0x03, 0x03, 0x02, 0x00, 0x01,
    // Export section (id=7, len=13): "add"->0, "fib"->1
    0x07, 0x0D, 0x02,
    0x03, b'a', b'd', b'd', 0x00, 0x00,
    0x03, b'f', b'i', b'b', 0x00, 0x01,
    // Code section (id=10, len=37):
    //   body0 (len=7): 0 locals, local.get 0, local.get 1, i32.add, end
    //   body1 (len=28): 0 locals, if (n <= 1) return n; return fib(n-1)+fib(n-2)
    0x0A, 0x26, 0x02,
    0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6A, 0x0B,
    0x1C, 0x00,
    0x20, 0x00, 0x41, 0x01, 0x4C, // local.get 0, i32.const 1, i32.le_s
    0x04, 0x40,                   // if (void)
    0x20, 0x00, 0x0F,             //   local.get 0, return
    0x0B,                         // end
    0x20, 0x00, 0x41, 0x01, 0x6B, 0x10, 0x01, // call fib(n - 1)
    0x20, 0x00, 0x41, 0x02, 0x6B, 0x10, 0x01, // call fib(n - 2)
    0x6A, 0x0B,                               // i32.add, end
];

pub fn self_test() -> bool {
    let Ok(m) = WasmModule::parse(DEMO_WASM_BYTES) else {
        return false;
    };
    let Ok(sum) = m.invoke("add", &[17, 25]) else {
        return false;
    };
    let Ok(f10) = m.invoke("fib", &[10]) else {
        return false;
    };
    if sum == 42 && f10 == 55 {
        serial_println!("[wmos] wasm selftest ok add={} fib10={}", sum, f10);
        true
    } else {
        false
    }
}
