//! XIR -> LLVM IR (textual).
//!
//! Every local lives in an `alloca` in the entry block; LLVM's mem2reg/SROA
//! promote them to registers, so the optimized output is equivalent to
//! hand-written code. Values that need destruction carry a one-bit drop
//! flag, which the optimizer removes whenever ownership is statically known.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write;

use crate::ast::{BinOp, UnOp};
use crate::check::Checker;
use crate::debuginfo::{esc, DebugInfo};
use crate::diag::SourceMap;
use crate::types::{FloatTy, IntTy, Ty};
use crate::xir::{
    self, BindMode, ConstVal, Expr, ExprKind as K, Func, Intrinsic, LocalId, Pat, Place, Program,
    Stmt, UseKind,
};

struct LoopCg {
    id: u32,
    head: String,
    exit: String,
    depth: usize,
    /// Where a `break` stores the loop's value (for a memory value: the
    /// loop's destination itself).
    slot: Option<String>,
}

pub struct Codegen<'a> {
    ck: &'a Checker,
    ptr_bits: u32,
    triple: String,
    globals: String,
    out: String,
    strings: HashMap<Vec<u8>, String>,
    glue_done: HashSet<Ty>,
    /// Flags for fields moved out of a local (the rest is still owned):
    /// (local, field) -> the flag's alloca.
    field_moved: HashMap<(LocalId, u32), String>,
    glue_queue: Vec<Ty>,
    intrinsics: BTreeSet<String>,
    externs: HashMap<String, (Vec<Ty>, Ty, bool)>,
    /// `export fn`s: they keep the C calling convention. (Only scalars
    /// cross it today; `extern` functions may take memory values.)
    exports: HashSet<String>,
    layouts: RefCell<HashMap<Ty, (u64, u64)>>,
    // per function
    func: Option<&'a Func>,
    /// `async fn` instances by frame id (their locals give the frame layout).
    frames: HashMap<u32, &'a Func>,
    /// Per frame: the fields of its locals that are moved out one at a
    /// time (local, field), whose "moved out" flags live in the frame.
    frame_moves: RefCell<HashMap<u32, Vec<(LocalId, u32)>>>,
    body: String,
    allocas: String,
    tmp: u32,
    label: u32,
    terminated: bool,
    scopes: Vec<Vec<LocalId>>,
    loops: Vec<LoopCg>,
    /// Debug information (`-g`), and the debug type of each type described.
    dbg: Option<DebugInfo<'a>>,
    dbg_types: HashMap<Ty, u32>,
    /// Lexical blocks of the current function: of each block (by address),
    /// of the statement of a block where a shadowing `let` starts a new one,
    /// and of each local.
    dbg_blocks: HashMap<usize, u32>,
    dbg_splits: HashMap<(usize, usize), u32>,
    dbg_local_scope: HashMap<LocalId, u32>,
    /// The current function returns a memory value through `%sret`.
    sret: bool,
}

/// What `-g` needs: the sources, the root file, and whether to use CodeView
/// (Windows) and the code is optimized.
pub struct DebugOptions<'a> {
    pub sm: &'a SourceMap,
    pub root_file: u32,
    pub codeview: bool,
    pub optimized: bool,
}

enum PlacePtr {
    Thin(String),
    /// A fat pointer value `{ ptr, len }` for unsized places.
    Fat(String),
}

/// `own_runtime`: the program runs without libc (Linux), so emit its entry
/// point `_start` and the thread-creation trampoline.
pub fn generate<'a>(
    ck: &'a Checker,
    prog: &'a Program,
    triple: &str,
    ptr_bits: u32,
    own_runtime: bool,
    debug: Option<DebugOptions<'a>>,
) -> String {
    let mut cg = Codegen {
        ck,
        ptr_bits,
        triple: triple.to_string(),
        globals: String::new(),
        out: String::new(),
        strings: HashMap::new(),
        glue_done: HashSet::new(),
        field_moved: HashMap::new(),
        dbg: debug.map(|d| DebugInfo::new(d.sm, d.root_file, d.codeview, d.optimized)),
        dbg_types: HashMap::new(),
        dbg_blocks: HashMap::new(),
        dbg_splits: HashMap::new(),
        dbg_local_scope: HashMap::new(),
        glue_queue: Vec::new(),
        intrinsics: BTreeSet::new(),
        externs: prog
            .externs
            .iter()
            .map(|x| {
                (
                    x.name.clone(),
                    (x.params.clone(), x.ret.clone(), x.variadic),
                )
            })
            .collect(),
        exports: prog
            .funcs
            .iter()
            .filter(|f| f.export)
            .map(|f| f.name.clone())
            .collect(),
        layouts: RefCell::new(HashMap::new()),
        func: None,
        frame_moves: RefCell::new(HashMap::new()),
        frames: prog
            .funcs
            .iter()
            .filter_map(|f| f.async_frame.map(|(id, _)| (id, f)))
            .collect(),
        body: String::new(),
        allocas: String::new(),
        tmp: 0,
        label: 0,
        terminated: false,
        scopes: Vec::new(),
        loops: Vec::new(),
        sret: false,
    };
    let mut m = cg.module(prog);
    if own_runtime {
        m.push('\n');
        for line in runtime_asm(triple).lines() {
            let _ = writeln!(m, "module asm \"{}\"", line.trim());
        }
    }
    m
}

/// Program entry and `clone` trampoline for programs without libc.
///
/// `_start` passes `argc` and `argv` from the initial stack to `main` and
/// exits with its result. `__xero_clone(entry, stack, flags, arg, ptid, tls,
/// ctid)` starts a thread running `entry(arg)` on `stack`; the thread exits
/// (only itself) when `entry` returns.
fn runtime_asm(triple: &str) -> &'static str {
    match triple.split('-').next().unwrap_or("") {
        "x86_64" => {
            "
            .text
            .globl _start
            .type _start,@function
            _start:
            xor %ebp, %ebp
            mov (%rsp), %rdi
            lea 8(%rsp), %rsi
            and $-16, %rsp
            call main
            mov %eax, %edi
            mov $231, %eax
            syscall
            hlt
            .globl __xero_clone
            .type __xero_clone,@function
            __xero_clone:
            mov %rdi, %r11
            mov %rdx, %rdi
            mov %r8, %rdx
            mov %r9, %r8
            mov 8(%rsp), %r10
            mov %r11, %r9
            and $-16, %rsi
            sub $16, %rsi
            mov %rcx, (%rsi)
            mov $56, %eax
            syscall
            test %rax, %rax
            jnz 1f
            xor %ebp, %ebp
            mov (%rsp), %rdi
            call *%r9
            xor %edi, %edi
            mov $60, %eax
            syscall
            hlt
            1:
            ret"
        }
        "aarch64" => {
            "
            .text
            .globl _start
            .type _start,%function
            _start:
            mov x29, #0
            mov x30, #0
            ldr x0, [sp]
            add x1, sp, #8
            bl main
            mov x8, #94
            svc #0
            .globl __xero_clone
            .type __xero_clone,%function
            __xero_clone:
            and x1, x1, #-16
            stp x0, x3, [x1, #-16]!
            mov x0, x2
            mov x2, x4
            mov x3, x5
            mov x4, x6
            mov x8, #220
            svc #0
            cbz x0, 1f
            ret
            1:
            ldp x1, x0, [sp], #16
            blr x1
            mov x0, #0
            mov x8, #93
            svc #0"
        }
        "riscv64" => {
            "
            .text
            .globl _start
            .type _start,@function
            _start:
            .option push
            .option norelax
            lla gp, __global_pointer$
            .option pop
            ld a0, 0(sp)
            addi a1, sp, 8
            andi sp, sp, -16
            call main
            li a7, 94
            ecall
            .globl __xero_clone
            .type __xero_clone,@function
            __xero_clone:
            andi a1, a1, -16
            addi a1, a1, -16
            sd a0, 0(a1)
            sd a3, 8(a1)
            mv a0, a2
            mv a2, a4
            mv a3, a5
            mv a4, a6
            li a7, 220
            ecall
            beqz a0, 1f
            ret
            1:
            ld a1, 0(sp)
            ld a0, 8(sp)
            jalr a1
            li a0, 0
            li a7, 93
            ecall"
        }
        _ => "",
    }
}

fn quote(name: &str) -> String {
    format!("@\"{}\"", name.replace('"', "\\22"))
}

fn float_lit(v: f64, ty: FloatTy) -> String {
    let v = if ty == FloatTy::F32 {
        v as f32 as f64
    } else {
        v
    };
    format!("0x{:016X}", v.to_bits())
}

impl<'a> Codegen<'a> {
    fn module(&mut self, prog: &'a Program) -> String {
        for s in &prog.statics {
            let init = self.const_val(&s.init, &s.ty);
            let kw = if s.mutable { "global" } else { "constant" };
            let _ = writeln!(
                self.globals,
                "{} = internal {} {} {}",
                quote(&s.name),
                kw,
                self.llty(&s.ty),
                init
            );
        }
        let defined: HashSet<&str> = prog.funcs.iter().map(|f| f.name.as_str()).collect();
        for e in prog
            .externs
            .iter()
            .filter(|e| !defined.contains(e.name.as_str()))
        {
            let params: Vec<String> = e.params.iter().map(|t| self.abi_param(t)).collect();
            let mut ps = params.join(", ");
            if e.variadic {
                if !ps.is_empty() {
                    ps.push_str(", ");
                }
                ps.push_str("...");
            }
            let _ = writeln!(
                self.globals,
                "declare {} @{}({}) nounwind",
                self.ret_llty(&e.ret),
                e.name,
                ps
            );
        }
        for f in &prog.funcs {
            self.function(f);
        }
        // vtables: drop glue (or a no-op), then the methods
        let mut need_nop = false;
        for vt in &self.ck.vtables {
            let drop = if self.needs_drop(&vt.ty) {
                self.require_glue(&vt.ty);
                self.glue_name(&vt.ty)
            } else {
                need_nop = true;
                "@xero.drop.nop".to_string()
            };
            let mut entries = vec![format!("ptr {drop}")];
            for m in &vt.methods {
                entries.push(format!("ptr {}", quote(m)));
            }
            let _ = writeln!(
                self.globals,
                "{} = internal constant [{} x ptr] [{}]",
                quote(&vt.name),
                entries.len(),
                entries.join(", ")
            );
        }
        if need_nop {
            let _ = writeln!(
                self.out,
                "define internal void @xero.drop.nop(ptr %p) {{\n  ret void\n}}"
            );
        }
        while let Some(t) = self.glue_queue.pop() {
            self.drop_glue(&t);
        }
        let ut = self.usize_ty();
        let _ = writeln!(self.globals, "@xero.argc = internal global {ut} 0");
        let _ = writeln!(self.globals, "@xero.argv = internal global ptr null");
        if let Some((name, ret)) = &prog.entry {
            let _ = writeln!(self.out, "define i32 @main(i32 %argc, ptr %argv) {{");
            let _ = writeln!(
                self.out,
                "  %argc.u = {} i32 %argc to {ut}\n  store {ut} %argc.u, ptr @xero.argc\n  store ptr %argv, ptr @xero.argv",
                if self.ptr_bits > 32 { "zext" } else { "bitcast" }
            );
            if *ret == Ty::Int(IntTy::I32) {
                let _ = writeln!(
                    self.out,
                    "  %r = call i32 {}()\n  ret i32 %r\n}}",
                    quote(name)
                );
            } else if self.is_mem(ret) {
                let _ = writeln!(
                    self.out,
                    "  %r = alloca {}\n  call void {}(ptr %r)\n  ret i32 0\n}}",
                    self.llty(ret),
                    quote(name)
                );
            } else {
                let _ = writeln!(
                    self.out,
                    "  call {} {}()\n  ret i32 0\n}}",
                    self.ret_llty(ret),
                    quote(name)
                );
            }
        }
        let mut m = String::new();
        let _ = writeln!(m, "; generated by xeroc");
        let _ = writeln!(m, "target triple = \"{}\"\n", self.triple);
        m.push_str(&self.globals);
        m.push('\n');
        for i in &self.intrinsics {
            let _ = writeln!(m, "{i}");
        }
        m.push('\n');
        m.push_str(&self.out);
        if let Some(d) = &self.dbg {
            m.push('\n');
            m.push_str(&d.finish());
        }
        m
    }

    // ------------------------------------------------------------- types

    fn usize_ty(&self) -> String {
        format!("i{}", self.ptr_bits)
    }

    fn llty(&self, t: &Ty) -> String {
        match t {
            Ty::Int(it) => format!("i{}", it.bits(self.ptr_bits)),
            Ty::Float(FloatTy::F32) => "float".into(),
            Ty::Float(FloatTy::F64) => "double".into(),
            Ty::Bool => "i1".into(),
            Ty::Never => "{}".into(),
            Ty::Str | Ty::Slice(_) | Ty::Dyn(_) => "i8".into(),
            Ty::Frame(id) => {
                let t = self.frame_tuple(*id);
                self.llty(&t)
            }
            Ty::Ref(inner, _) | Ty::Ptr(inner) => {
                if inner.is_unsized() {
                    format!("{{ ptr, {} }}", self.usize_ty())
                } else {
                    "ptr".into()
                }
            }
            Ty::Array(e, n) => format!("[{} x {}]", n, self.llty(e)),
            Ty::Tuple(ts) => self.struct_llty(ts),
            Ty::Closure(id) => self.struct_llty(&self.ck.closures[*id as usize].fields),
            Ty::FnPtr(..) => "ptr".into(),
            Ty::Adt(id, args) => {
                let a = &self.ck.adts[*id as usize];
                if let Some((_, _, p)) = self.niche(t) {
                    return self.llty(&p);
                }
                if a.is_enum() {
                    let (tag, payload) = self.enum_layout(t);
                    match payload {
                        Some((n, unit)) => format!("{{ {tag}, [{n} x {unit}] }}"),
                        None => format!("{{ {tag} }}"),
                    }
                } else {
                    self.struct_llty(&self.ck.struct_fields(*id, args))
                }
            }
            Ty::Param(_) | Ty::Assoc(_) => "{}".into(),
        }
    }

    fn struct_llty(&self, ts: &[Ty]) -> String {
        if ts.is_empty() {
            return "{}".into();
        }
        let fs: Vec<String> = ts.iter().map(|t| self.llty(t)).collect();
        format!("{{ {} }}", fs.join(", "))
    }

    fn ret_llty(&self, t: &Ty) -> String {
        if t.is_unit() || t.is_never() {
            "void".into()
        } else {
            self.llty(t)
        }
    }

    fn abi_param(&self, t: &Ty) -> String {
        match t {
            Ty::Bool => "i1 zeroext".into(),
            _ => self.llty(t),
        }
    }

    /// (size, align) in bytes, matching LLVM's natural layout.
    pub fn layout(&self, t: &Ty) -> (u64, u64) {
        if let Some(&l) = self.layouts.borrow().get(t) {
            return l;
        }
        let l = self.layout_of(t);
        self.layouts.borrow_mut().insert(t.clone(), l);
        l
    }

    /// Values larger than two pointers are "memory values": never
    /// first-class LLVM aggregates (which LLVM's instruction selection
    /// scalarizes field by field), but always handled through a pointer to
    /// their memory, and copied with `llvm.memcpy`. Smaller values stay SSA
    /// values, so ordinary code is unchanged.
    fn is_mem(&self, t: &Ty) -> bool {
        self.layout(t).0 > 2 * (self.ptr_bits / 8) as u64 && !t.is_unsized()
    }

    fn layout_of(&self, t: &Ty) -> (u64, u64) {
        let p = (self.ptr_bits / 8) as u64;
        match t {
            Ty::Int(it) => {
                let s = (it.bits(self.ptr_bits) / 8) as u64;
                (s, s)
            }
            Ty::Float(FloatTy::F32) => (4, 4),
            Ty::Float(FloatTy::F64) => (8, 8),
            Ty::Bool => (1, 1),
            Ty::Never | Ty::Param(_) | Ty::Assoc(_) => (0, 1),
            Ty::Str | Ty::Slice(_) | Ty::Dyn(_) => (0, 1),
            Ty::Frame(id) => {
                let t = self.frame_tuple(*id);
                self.layout(&t)
            }
            Ty::Ref(inner, _) | Ty::Ptr(inner) => {
                if inner.is_unsized() {
                    (2 * p, p)
                } else {
                    (p, p)
                }
            }
            Ty::Array(e, n) => {
                let (s, a) = self.layout(e);
                (s * n, a)
            }
            Ty::Tuple(ts) => {
                self.struct_layout(&ts.iter().map(|t| self.layout(t)).collect::<Vec<_>>())
            }
            Ty::Closure(id) => self.struct_layout(
                &self.ck.closures[*id as usize]
                    .fields
                    .iter()
                    .map(|t| self.layout(t))
                    .collect::<Vec<_>>(),
            ),
            Ty::FnPtr(..) => (p, p),
            Ty::Adt(id, args) => {
                if let Some((_, _, p)) = self.niche(t) {
                    return self.layout(&p);
                }
                if self.ck.adts[*id as usize].is_enum() {
                    let (tag, payload) = self.enum_layout(t);
                    let tag_l = match tag.as_str() {
                        "i8" => (1, 1),
                        "i16" => (2, 2),
                        "i32" => (4, 4),
                        _ => (8, 8),
                    };
                    match payload {
                        Some((n, unit)) => {
                            let u = match unit.as_str() {
                                "i8" => 1,
                                "i16" => 2,
                                "i32" => 4,
                                _ => 8,
                            };
                            self.struct_layout(&[tag_l, (n * u, u)])
                        }
                        None => tag_l,
                    }
                } else {
                    let fs = self.ck.struct_fields(*id, args);
                    self.struct_layout(&fs.iter().map(|t| self.layout(t)).collect::<Vec<_>>())
                }
            }
        }
    }

    fn struct_layout(&self, fields: &[(u64, u64)]) -> (u64, u64) {
        let mut off = 0u64;
        let mut align = 1u64;
        for &(s, a) in fields {
            off = off.div_ceil(a) * a;
            off += s;
            align = align.max(a);
        }
        (off.div_ceil(align) * align, align)
    }

    /// Tag type and payload storage `(count, unit type)` of an enum.
    fn enum_layout(&self, t: &Ty) -> (String, Option<(u64, String)>) {
        let Ty::Adt(id, args) = t else { unreachable!() };
        let a = &self.ck.adts[*id as usize];
        let (lo, hi) = a
            .discriminants
            .iter()
            .fold((0i128, 0i128), |(lo, hi), d| (lo.min(*d), hi.max(*d)));
        let tag = if lo >= -128 && hi <= 127 {
            "i8"
        } else if lo >= -32768 && hi <= 32767 {
            "i16"
        } else if lo >= i32::MIN as i128 && hi <= i32::MAX as i128 {
            "i32"
        } else {
            "i64"
        };
        let mut size = 0;
        let mut align = 1;
        let mut any_fields = false;
        for v in self.ck.enum_variants(*id, args) {
            any_fields |= !v.is_empty();
            let (s, al) = self.struct_layout(&v.iter().map(|t| self.layout(t)).collect::<Vec<_>>());
            size = size.max(s);
            align = align.max(al);
        }
        if size == 0 {
            // `Option<()>`: variants with only zero-sized fields still get a
            // (zero-length) payload slot to address
            return (
                tag.into(),
                if any_fields {
                    Some((0, "i8".into()))
                } else {
                    None
                },
            );
        }
        let unit = match align {
            1 => "i8",
            2 => "i16",
            4 => "i32",
            _ => "i64",
        };
        let ua = align.min(8);
        (tag.into(), Some((size.div_ceil(ua), unit.into())))
    }

    /// An enum stored as its one pointer field, null meaning the other
    /// (fieldless) variant: `Option<&T>`, `Option<Box<T>>`, `Option<fn()>`.
    /// Returns (fieldless variant, pointer variant, pointer type).
    fn niche(&self, t: &Ty) -> Option<(u32, u32, Ty)> {
        let Ty::Adt(id, args) = t else { return None };
        let a = &self.ck.adts[*id as usize];
        if !a.is_enum() || a.variants.len() != 2 {
            return None;
        }
        let vs = self.ck.enum_variants(*id, args);
        let (empty, full) = match (vs[0].len(), vs[1].len()) {
            (0, 1) => (0, 1),
            (1, 0) => (1, 0),
            _ => return None,
        };
        let f = &vs[full as usize][0];
        let non_null = match f {
            Ty::Ref(inner, _) => !inner.is_unsized(),
            Ty::FnPtr(..) => true,
            Ty::Adt(bid, _) => {
                let b = &self.ck.adts[*bid as usize];
                b.name == "Box" && self.ck.modules[b.module as usize].path == "std.mem"
            }
            _ => false,
        };
        non_null.then(|| (empty, full, f.clone()))
    }

    /// The tag of the enum at `ptr`, as a value of `tag_ty(t)`.
    fn load_tag(&mut self, t: &Ty, ptr: &str) -> String {
        let Ty::Adt(id, _) = t else { unreachable!() };
        let tag_ty = self.tag_ty(t);
        if let Some((empty, full, _)) = self.niche(t) {
            let d = &self.ck.adts[*id as usize].discriminants;
            let (de, df) = (d[empty as usize], d[full as usize]);
            let p = self.fresh();
            self.ins(&format!("{p} = load ptr, ptr {ptr}"));
            let z = self.fresh();
            self.ins(&format!("{z} = icmp eq ptr {p}, null"));
            let r = self.fresh();
            self.ins(&format!(
                "{r} = select i1 {z}, {tag_ty} {de}, {tag_ty} {df}"
            ));
            return r;
        }
        let lt = self.llty(t);
        let tp = self.fresh();
        self.ins(&format!(
            "{tp} = getelementptr inbounds {lt}, ptr {ptr}, i32 0, i32 0"
        ));
        let tag = self.fresh();
        self.ins(&format!("{tag} = load {tag_ty}, ptr {tp}"));
        tag
    }

    /// Mark the enum at `ptr` as variant `idx` (before its fields are stored).
    fn store_tag(&mut self, t: &Ty, ptr: &str, idx: u32) {
        let Ty::Adt(id, _) = t else { unreachable!() };
        if let Some((empty, _, _)) = self.niche(t) {
            if idx == empty {
                self.ins(&format!("store ptr null, ptr {ptr}"));
            }
            return;
        }
        let disc = self.ck.adts[*id as usize].discriminants[idx as usize];
        let lt = self.llty(t);
        let tag_ty = self.tag_ty(t);
        let tp = self.fresh();
        self.ins(&format!(
            "{tp} = getelementptr inbounds {lt}, ptr {ptr}, i32 0, i32 0"
        ));
        self.ins(&format!("store {tag_ty} {disc}, ptr {tp}"));
    }

    /// Where the fields of the enum at `ptr` are.
    fn payload_ptr(&mut self, t: &Ty, ptr: &str) -> String {
        if self.niche(t).is_some() {
            return ptr.to_string();
        }
        let lt = self.llty(t);
        let pp = self.fresh();
        self.ins(&format!(
            "{pp} = getelementptr inbounds {lt}, ptr {ptr}, i32 0, i32 1"
        ));
        pp
    }

    fn variant_llty(&self, t: &Ty, idx: u32) -> String {
        let Ty::Adt(id, args) = t else { unreachable!() };
        let fields = &self.ck.enum_variants(*id, args)[idx as usize];
        self.struct_llty(fields)
    }

    fn tag_ty(&self, t: &Ty) -> String {
        self.enum_layout(t).0
    }

    fn needs_drop(&self, t: &Ty) -> bool {
        self.ck.needs_drop(t)
    }

    // --------------------------------------------------------- emission

    fn fresh(&mut self) -> String {
        self.tmp += 1;
        format!("%t{}", self.tmp)
    }

    fn new_label(&mut self, p: &str) -> String {
        self.label += 1;
        format!("{p}{}", self.label)
    }

    fn ins(&mut self, s: &str) {
        if self.terminated {
            let l = self.new_label("dead");
            let _ = writeln!(self.body, "{l}:");
            self.terminated = false;
        }
        match self.dbg.as_mut().and_then(|d| d.loc()) {
            Some(l) => {
                for line in s.lines() {
                    let _ = writeln!(self.body, "  {}, !dbg !{l}", line.trim_start());
                }
            }
            None => {
                let _ = writeln!(self.body, "  {s}");
            }
        }
    }

    fn term(&mut self, s: &str) {
        self.ins(s);
        self.terminated = true;
    }

    fn start(&mut self, label: &str) {
        if !self.terminated {
            let _ = writeln!(self.body, "  br label %{label}");
        }
        let _ = writeln!(self.body, "{label}:");
        self.terminated = false;
    }

    fn br(&mut self, label: &str) {
        self.term(&format!("br label %{label}"));
    }

    fn alloca(&mut self, ty: &str) -> String {
        self.tmp += 1;
        let n = format!("%a{}", self.tmp);
        let _ = writeln!(self.allocas, "  {n} = alloca {ty}");
        n
    }

    /// Alignment usable for copies of `t` (what every place of `t` has).
    fn mem_align(&self, t: &Ty) -> u64 {
        self.layout(t).1.clamp(1, 8)
    }

    /// Copy the value of type `t` at `src` to `dst`.
    fn memcpy(&mut self, dst: &str, src: &str, t: &Ty, volatile: bool) {
        let (size, _) = self.layout(t);
        if size == 0 {
            return;
        }
        let a = self.mem_align(t);
        let us = self.usize_ty();
        self.intrinsics.insert(format!(
            "declare void @llvm.memcpy.p0.p0.{us}(ptr noalias nocapture writeonly, ptr noalias nocapture readonly, {us}, i1 immarg) nounwind"
        ));
        self.ins(&format!(
            "call void @llvm.memcpy.p0.p0.{us}(ptr align {a} {dst}, ptr align {a} {src}, {us} {size}, i1 {volatile})"
        ));
    }

    /// Fill `size` bytes at `dst` (aligned for `t`) with the byte `byte` (an i8).
    fn memset(&mut self, dst: &str, byte: &str, size: u64, t: &Ty) {
        if size == 0 {
            return;
        }
        let a = self.mem_align(t);
        let us = self.usize_ty();
        self.intrinsics.insert(format!(
            "declare void @llvm.memset.p0.{us}(ptr nocapture writeonly, i8, {us}, i1 immarg) nounwind"
        ));
        self.ins(&format!(
            "call void @llvm.memset.p0.{us}(ptr align {a} {dst}, i8 {byte}, {us} {size}, i1 false)"
        ));
    }

    /// `llvm.lifetime.start`/`end` of a temporary, so that the stack slots
    /// of temporaries whose lives do not overlap can be shared.
    fn lifetime(&mut self, which: &str, ptr: &str, size: u64) {
        if size == 0 {
            return;
        }
        self.intrinsics.insert(format!(
            "declare void @llvm.lifetime.{which}.p0(i64 immarg, ptr nocapture) nounwind"
        ));
        self.ins(&format!(
            "call void @llvm.lifetime.{which}.p0(i64 {size}, ptr {ptr})"
        ));
    }

    /// A new stack slot for a value of type `t`.
    fn temp(&mut self, t: &Ty) -> String {
        let lt = self.llty(t);
        self.alloca(&lt)
    }

    fn local_ptr(&self, l: LocalId) -> String {
        format!("%l{l}")
    }

    fn flag_ptr(&self, l: LocalId) -> String {
        format!("%f{l}")
    }

    fn local_ty(&self, l: LocalId) -> Ty {
        self.func.unwrap().locals[l as usize].ty.clone()
    }

    fn trap(&mut self) {
        self.intrinsics
            .insert("declare void @llvm.trap() cold noreturn nounwind".into());
        self.ins("call void @llvm.trap()");
        self.term("unreachable");
    }

    /// Is byte offset `idx` of the UTF-8 text at `data` (of `len` bytes,
    /// `idx <= len`) the start of a character or the end? (An i1.)
    fn char_boundary(&mut self, data: &str, idx: &str, len: &str) -> String {
        let us = self.usize_ty();
        let at_end = self.fresh();
        self.ins(&format!("{at_end} = icmp eq {us} {idx}, {len}"));
        let slot = self.alloca("i1");
        self.ins(&format!("store i1 true, ptr {slot}"));
        let read = self.new_label("cb_read");
        let done = self.new_label("cb_done");
        self.term(&format!("br i1 {at_end}, label %{done}, label %{read}"));
        self.start(&read);
        let p = self.fresh();
        self.ins(&format!(
            "{p} = getelementptr inbounds i8, ptr {data}, {us} {idx}"
        ));
        let byte = self.fresh();
        self.ins(&format!("{byte} = load i8, ptr {p}"));
        let top = self.fresh();
        self.ins(&format!("{top} = and i8 {byte}, -64"));
        let starts = self.fresh();
        self.ins(&format!("{starts} = icmp ne i8 {top}, -128"));
        self.ins(&format!("store i1 {starts}, ptr {slot}"));
        self.br(&done);
        self.start(&done);
        let r = self.fresh();
        self.ins(&format!("{r} = load i1, ptr {slot}"));
        r
    }

    /// Branch to a trap if `cond` (i1) is false.
    /// Branch to a panic with `msg` if `cond` (i1) is false.
    fn check_msg(&mut self, cond: &str, msg: &str) {
        let ok = self.new_label("ok");
        let fail = self.new_label("fail");
        self.term(&format!(
            "br i1 {cond}, label %{ok}, label %{fail}, !prof !0"
        ));
        let _ = writeln!(self.body, "{fail}:");
        self.terminated = false;
        match self.ck.panic_fn.clone() {
            Some(p) => {
                let g = self.string(msg.as_bytes());
                let st = self.llty(&Ty::reference(Ty::Str, false));
                let us = self.usize_ty();
                let nt = self.llty(&Ty::Never);
                let f = quote(&p);
                self.ins(&format!(
                    "call {nt} {f}({st} {{ ptr {g}, {us} {} }})",
                    msg.len()
                ));
                self.term("unreachable");
            }
            None => self.trap(),
        }
        let _ = writeln!(self.body, "{ok}:");
        self.terminated = false;
        if !self.globals.contains("!0 = ") {
            self.globals
                .push_str("!0 = !{!\"branch_weights\", i32 2000, i32 1}\n");
        }
    }

    // --------------------------------------------------------- functions

    fn function(&mut self, f: &'a Func) {
        self.func = Some(f);
        // the standard library's exported runtime functions (`memcpy`,
        // `fmod`, ...) are left out: the linker drops those a program does
        // not use, which would leave their debug info at address 0
        let sp = self
            .dbg
            .as_mut()
            .filter(|d| !(f.export && d.in_std(f.span)))
            .map(|d| d.subprogram(&f.name, f.span));
        self.dbg_blocks.clear();
        self.dbg_splits.clear();
        self.dbg_local_scope.clear();
        if let Some(sp) = sp {
            self.dbg_scopes(f, sp);
        }
        self.body.clear();
        self.allocas.clear();
        self.field_moved.clear();
        self.tmp = 0;
        self.label = 0;
        self.terminated = false;
        self.scopes.clear();
        self.loops.clear();

        let mut params = Vec::new();
        // a memory value is returned through a pointer from the caller
        self.sret = !f.export && self.is_mem(&f.ret);
        if self.sret {
            params.push("ptr noalias %sret".to_string());
        }
        // memory-value parameters: the caller passes a pointer to a copy
        // that the callee owns, which serves as the parameter's local
        let by_ptr: Vec<bool> = f
            .locals
            .iter()
            .enumerate()
            .map(|(i, l)| {
                f.async_frame.is_none()
                    && !f.export
                    && f.params.contains(&(i as LocalId))
                    && self.is_mem(&l.ty)
            })
            .collect();
        if let Some((id, _)) = f.async_frame {
            // an async fn's `poll(frame, cx)`: its locals are frame fields
            params.push("ptr %frame".to_string());
            params.push("ptr %cx".to_string());
            let ft = self.llty(&Ty::Frame(id));
            let _ = writeln!(
                self.allocas,
                "  %frame.state = getelementptr inbounds {ft}, ptr %frame, i32 0, i32 0"
            );
            for (i, l) in f.locals.iter().enumerate() {
                let _ = writeln!(
                    self.allocas,
                    "  %l{i} = getelementptr inbounds {ft}, ptr %frame, i32 0, i32 {}",
                    i + 1
                );
                if let Some(fi) = self.frame_flag_index(id, i) {
                    let _ = writeln!(
                        self.allocas,
                        "  %f{i} = getelementptr inbounds {ft}, ptr %frame, i32 0, i32 {fi}"
                    );
                    self.require_glue(&l.ty);
                }
            }
            // fields moved out one at a time: their flags are in the frame too
            for (l, j) in self.frame_moves(id) {
                let fi = self.frame_move_index(id, l, j).unwrap();
                let n = format!("%fm{l}.{j}");
                let _ = writeln!(
                    self.allocas,
                    "  {n} = getelementptr inbounds {ft}, ptr %frame, i32 0, i32 {fi}"
                );
                self.field_moved.insert((l, j), n);
            }
        }
        for (i, &p) in f.params.iter().enumerate() {
            if f.async_frame.is_some() {
                break;
            }
            let t = &f.locals[p as usize].ty;
            if by_ptr[p as usize] {
                let (size, _) = self.layout(t);
                params.push(format!("ptr noalias dereferenceable({size}) %l{p}"));
                continue;
            }
            let pty = if f.export {
                self.abi_param(t)
            } else {
                self.llty(t)
            };
            params.push(format!("{pty} %p{i}"));
        }
        for (i, l) in f.locals.iter().enumerate() {
            if f.async_frame.is_some() {
                break;
            }
            if !by_ptr[i] {
                let _ = writeln!(self.allocas, "  %l{i} = alloca {}", self.llty(&l.ty));
            }
            if sp.is_some() && !l.synthetic && !l.name.contains('#') && !l.ty.is_unsized() {
                self.declare_variable(f, i);
            }
            if self.needs_drop(&l.ty) {
                let _ = writeln!(self.allocas, "  %f{i} = alloca i1");
                let _ = writeln!(self.allocas, "  store i1 false, ptr %f{i}");
                self.require_glue(&l.ty);
            }
        }
        for (i, &p) in f.params.iter().enumerate() {
            if f.async_frame.is_some() {
                break;
            }
            let t = f.locals[p as usize].ty.clone();
            if !by_ptr[p as usize] {
                let _ = writeln!(self.body, "  store {} %p{i}, ptr %l{p}", self.llty(&t));
            }
            if self.needs_drop(&t) {
                let _ = writeln!(self.body, "  store i1 true, ptr %f{p}");
            }
        }
        self.scopes.push(f.params.clone());
        if f.async_frame.is_some() {
            self.async_entry(f);
        }
        let v = self.eval_ret(&f.body);
        if !self.terminated {
            let bs = f.body.span;
            if bs.hi > 0 {
                self.at(crate::diag::Span::new(
                    bs.file,
                    bs.hi.saturating_sub(1),
                    bs.hi,
                ));
            }
            self.exit_scopes(0);
            if f.async_frame.is_some() {
                self.ins("store i32 -1, ptr %frame.state");
            }
            self.emit_ret(v);
        }
        self.scopes.pop();
        let linkage = if f.export { "" } else { "internal " };
        let dbg_attach = sp.map(|n| format!(" !dbg !{n}")).unwrap_or_default();
        let _ = writeln!(
            self.out,
            "define {}{} {}({}) nounwind{}{dbg_attach} {{",
            linkage,
            if self.sret {
                "void".to_string()
            } else {
                self.ret_llty(&f.ret)
            },
            if f.export {
                format!("@{}", f.name)
            } else {
                quote(&f.name)
            },
            params.join(", "),
            // the runtime's own memcpy & co. must not be turned into calls to themselves
            if f.export
                && matches!(
                    f.name.as_str(),
                    "memcpy" | "memmove" | "memset" | "memcmp" | "bcmp"
                )
            {
                " \"no-builtins\""
            } else {
                ""
            }
        );
        let _ = writeln!(self.out, "entry:");
        self.out.push_str(&self.allocas);
        self.out.push_str(&self.body);
        if !self.terminated {
            self.out.push_str("  unreachable\n");
        }
        let _ = writeln!(self.out, "}}\n");
        if let Some(d) = self.dbg.as_mut() {
            d.sp = None;
        }
    }

    /// Evaluate the value the current function returns: a memory value
    /// goes straight to `%sret`, anything else is returned as an SSA value
    /// (a memory value of a C-convention function: as a pointer to it).
    fn eval_ret(&mut self, e: &Expr) -> Option<String> {
        let rt = &self.func.unwrap().ret;
        if rt.is_unit() || rt.is_never() {
            self.expr(e);
            None
        } else if self.sret {
            self.expr_into(e, "%sret");
            None
        } else {
            Some(self.expr(e))
        }
    }

    /// Return from the current function (after `eval_ret`).
    fn emit_ret(&mut self, v: Option<String>) {
        let rt = self.func.unwrap().ret.clone();
        match v {
            Some(v) if !self.sret => {
                let t = self.llty(&rt);
                if self.is_mem(&rt) {
                    // the C convention: the value itself
                    let r = self.fresh();
                    self.ins(&format!("{r} = load {t}, ptr {v}"));
                    self.term(&format!("ret {t} {r}"));
                } else {
                    self.term(&format!("ret {t} {v}"));
                }
            }
            _ => self.term("ret void"),
        }
    }

    /// `llvm.dbg.declare` for local `i`, so a debugger can show it.
    fn declare_variable(&mut self, f: &Func, i: usize) {
        let l = &f.locals[i];
        let ty = self.dbg_type(&l.ty);
        let arg = f
            .params
            .iter()
            .position(|p| *p as usize == i)
            .map(|k| k + 1);
        let scope = self.dbg_local_scope.get(&(i as LocalId)).copied();
        let Some(d) = self.dbg.as_mut() else { return };
        let Some(var) = d.variable(&l.name, l.span, arg, ty, scope) else {
            return;
        };
        let saved = (d.span, d.scope);
        d.span = l.span;
        d.scope = scope;
        let loc = d.loc();
        (d.span, d.scope) = saved;
        let Some(loc) = loc else { return };
        self.intrinsics.insert(
            "declare void @llvm.dbg.declare(metadata, metadata, metadata) nounwind readnone".into(),
        );
        let _ = writeln!(
            self.allocas,
            "  call void @llvm.dbg.declare(metadata ptr %l{i}, metadata !{var}, metadata !DIExpression()), !dbg !{loc}"
        );
    }

    /// Lexical blocks for the blocks of `f` (its body is the subprogram
    /// itself), so that a debugger shows the variable a name means at each
    /// point: an inner block's `x`, not the outer one it shadows.
    fn dbg_scopes(&mut self, f: &Func, sp: u32) {
        fn bind(p: &Pat, scope: u32, out: &mut HashMap<LocalId, u32>) {
            match p {
                Pat::Bind(l, _) => {
                    out.insert(*l, scope);
                }
                Pat::Tuple(ps) | Pat::Variant(_, ps) | Pat::Or(ps) => {
                    ps.iter().for_each(|q| bind(q, scope, out))
                }
                Pat::Deref(q) => bind(q, scope, out),
                _ => {}
            }
        }
        fn walk(cg: &mut Codegen, f: &Func, e: &Expr, scope: u32, body: bool) {
            match &e.kind {
                K::Block(b) => {
                    let key = b as *const xir::Block as usize;
                    let mut cur = if body || e.span.hi == 0 {
                        scope
                    } else {
                        cg.dbg.as_mut().unwrap().lexical_block(scope, e.span)
                    };
                    cg.dbg_blocks.insert(key, cur);
                    let mut names: HashSet<&str> = HashSet::new();
                    for (i, st) in b.stmts.iter().enumerate() {
                        match st {
                            Stmt::Let(l, v) => {
                                walk(cg, f, v, cur, false);
                                let loc = &f.locals[*l as usize];
                                if !names.insert(loc.name.as_str()) && loc.span.hi > 0 {
                                    // `let x` again: a new scope for the rest of the block
                                    cur = cg.dbg.as_mut().unwrap().lexical_block(cur, loc.span);
                                    cg.dbg_splits.insert((key, i), cur);
                                }
                                cg.dbg_local_scope.insert(*l, cur);
                            }
                            Stmt::LetPat(p, v) => {
                                walk(cg, f, v, cur, false);
                                bind(p, cur, &mut cg.dbg_local_scope);
                            }
                            Stmt::Expr(v) => walk(cg, f, v, cur, false),
                        }
                    }
                    if let Some(t) = &b.tail {
                        walk(cg, f, t, cur, false);
                    }
                }
                K::Match(_, arms) => {
                    let mut kids = Vec::new();
                    crate::check::xir_children(e, &mut |c| kids.push(c));
                    for a in arms {
                        bind(&a.pat, scope, &mut cg.dbg_local_scope);
                    }
                    for k in kids {
                        walk(cg, f, k, scope, false);
                    }
                }
                _ => {
                    let mut kids = Vec::new();
                    crate::check::xir_children(e, &mut |c| kids.push(c));
                    for k in kids {
                        walk(cg, f, k, scope, false);
                    }
                }
            }
        }
        walk(self, f, &f.body, sp, true);
    }

    /// The debug description of `t` (made once per type).
    fn dbg_type(&mut self, t: &Ty) -> u32 {
        if let Some(&n) = self.dbg_types.get(t) {
            return n;
        }
        let name = esc(&self.ck.ty_str(t));
        let (size, align) = self.layout(t);
        let (bits, abits) = (size * 8, align * 8);
        let pbits = self.ptr_bits;
        let d = self.dbg.as_mut().unwrap();
        // simple types need no recursion
        let simple = match t {
            Ty::Int(it) => Some(format!(
                "!DIBasicType(name: \"{name}\", size: {bits}, encoding: {})",
                if it.signed() {
                    "DW_ATE_signed"
                } else {
                    "DW_ATE_unsigned"
                }
            )),
            Ty::Float(_) => Some(format!(
                "!DIBasicType(name: \"{name}\", size: {bits}, encoding: DW_ATE_float)"
            )),
            Ty::Bool => {
                Some("!DIBasicType(name: \"bool\", size: 8, encoding: DW_ATE_boolean)".into())
            }
            _ => None,
        };
        if let Some(body) = simple {
            let n = d.node(body);
            self.dbg_types.insert(t.clone(), n);
            return n;
        }
        // the rest may refer to themselves (a list node): number them first
        let n = d.reserve();
        self.dbg_types.insert(t.clone(), n);
        let body = match t {
            Ty::FnPtr(..) => {
                // a code address
                format!("!DIDerivedType(tag: DW_TAG_pointer_type, name: \"{name}\", baseType: null, size: {pbits})")
            }
            Ty::Ref(inner, _) | Ty::Ptr(inner) if !inner.is_unsized() => {
                let base = self.dbg_type(inner);
                format!("!DIDerivedType(tag: DW_TAG_pointer_type, name: \"{name}\", baseType: !{base}, size: {pbits})")
            }
            Ty::Ref(inner, _) | Ty::Ptr(inner) => {
                // `&str`, `&[T]`, `&dyn T`: a pointer and a length (or vtable)
                let elem = match &**inner {
                    Ty::Slice(e) => (**e).clone(),
                    _ => Ty::Int(IntTy::U8),
                };
                let et = self.dbg_type(&Ty::Ptr(Box::new(elem)));
                let ut = self.dbg_type(&Ty::Int(if pbits == 64 { IntTy::U64 } else { IntTy::U32 }));
                let second = if matches!(**inner, Ty::Dyn(_)) {
                    "vtable"
                } else {
                    "length"
                };
                let m1 = self.dbg.as_mut().unwrap().node(format!(
                    "!DIDerivedType(tag: DW_TAG_member, name: \"data_ptr\", scope: !{n}, baseType: !{et}, size: {pbits}, offset: 0)"
                ));
                let m2 = self.dbg.as_mut().unwrap().node(format!(
                    "!DIDerivedType(tag: DW_TAG_member, name: \"{second}\", scope: !{n}, baseType: !{ut}, size: {pbits}, offset: {pbits})"
                ));
                format!("distinct !DICompositeType(tag: DW_TAG_structure_type, name: \"{name}\", size: {bits}, align: {abits}, elements: !{{!{m1}, !{m2}}})")
            }
            Ty::Adt(id, _)
                if self.ck.adts[*id as usize].is_enum()
                    && self.ck.adts[*id as usize]
                        .variants
                        .iter()
                        .all(|v| v.is_empty()) =>
            {
                // a fieldless enum: its variants by name
                let a = &self.ck.adts[*id as usize];
                let names = a.variant_names();
                let discs = a.discriminants.clone();
                let tag = self.dbg_type(&Ty::Int(match size {
                    1 => IntTy::I8,
                    2 => IntTy::I16,
                    4 => IntTy::I32,
                    _ => IntTy::I64,
                }));
                let mut els = Vec::new();
                for (nm, v) in names.iter().zip(discs) {
                    els.push(
                        self.dbg
                            .as_mut()
                            .unwrap()
                            .node(format!("!DIEnumerator(name: \"{}\", value: {v})", esc(nm))),
                    );
                }
                let els: Vec<String> = els.iter().map(|e| format!("!{e}")).collect();
                format!("distinct !DICompositeType(tag: DW_TAG_enumeration_type, name: \"{name}\", baseType: !{tag}, size: {bits}, align: {abits}, elements: !{{{}}})", els.join(", "))
            }
            Ty::Adt(id, args) if self.ck.adts[*id as usize].is_enum() => {
                self.dbg_enum(t, n, *id, &args.clone(), &name, bits, abits)
            }
            Ty::Adt(id, _) if !self.ck.adts[*id as usize].is_enum() => {
                let names = self.ck.adts[*id as usize].field_names();
                let fields = self.ck.fields_of(t).unwrap_or_default();
                let els = self.dbg_members(n, &fields, &names);
                format!("distinct !DICompositeType(tag: DW_TAG_structure_type, name: \"{name}\", size: {bits}, align: {abits}, elements: !{{{els}}})")
            }
            Ty::Array(e, len) => {
                let et = self.dbg_type(e);
                let d = self.dbg.as_mut().unwrap();
                let range = d.node(format!("!DISubrange(count: {len})"));
                format!("!DICompositeType(tag: DW_TAG_array_type, baseType: !{et}, size: {bits}, align: {abits}, elements: !{{!{range}}})")
            }
            Ty::Tuple(ts) => {
                let names: Vec<String> = (0..ts.len()).map(|i| format!("__{i}")).collect();
                let els = self.dbg_members(n, &ts.clone(), &names);
                format!("distinct !DICompositeType(tag: DW_TAG_structure_type, name: \"{name}\", size: {bits}, align: {abits}, elements: !{{{els}}})")
            }
            _ => {
                // enums with data, closures, futures...: their bytes
                let u8t = self.dbg_type(&Ty::Int(IntTy::U8));
                let d = self.dbg.as_mut().unwrap();
                let range = d.node(format!("!DISubrange(count: {size})"));
                let arr = d.node(format!("!DICompositeType(tag: DW_TAG_array_type, baseType: !{u8t}, size: {bits}, elements: !{{!{range}}})"));
                let m = d.node(format!("!DIDerivedType(tag: DW_TAG_member, name: \"bytes\", scope: !{n}, baseType: !{arr}, size: {bits}, offset: 0)"));
                format!("distinct !DICompositeType(tag: DW_TAG_structure_type, name: \"{name}\", size: {bits}, align: {abits}, elements: !{{!{m}}})")
            }
        };
        self.dbg.as_mut().unwrap().define(n, body);
        n
    }

    /// An enum with data, as DWARF describes a tagged union (and rustc
    /// emits Rust's enums): a variant part whose discriminator is the tag,
    /// with one member per variant, a struct of that variant's fields, so a
    /// debugger shows the active variant and its fields by name. An enum
    /// stored as a pointer (`Option<&T>`) has the pointer as discriminator:
    /// null is the fieldless variant, anything else the other one.
    #[allow(clippy::too_many_arguments)]
    fn dbg_enum(
        &mut self,
        t: &Ty,
        n: u32,
        id: u32,
        args: &[Ty],
        name: &str,
        bits: u64,
        abits: u64,
    ) -> String {
        let a = &self.ck.adts[id as usize];
        let vnames = a.variant_names();
        let discs = a.discriminants.clone();
        let variants = self.ck.enum_variants(id, args);
        let niche = self.niche(t);
        // the discriminator and where the fields start
        let (disc_bits, disc_ty, payload_off) = match &niche {
            Some(_) => (self.ptr_bits as u64, None, 0u64),
            None => {
                let (tag, payload) = self.enum_layout(t);
                let tb: u64 = tag[1..].parse().unwrap();
                let unit = payload
                    .map(|(_, u)| u[1..].parse::<u64>().unwrap() / 8)
                    .unwrap_or(1);
                (tb, Some(tag), (tb / 8).div_ceil(unit) * unit)
            }
        };
        let dt = self.dbg_type(&Ty::Int(match disc_bits {
            8 => IntTy::I8,
            16 => IntTy::I16,
            32 => IntTy::I32,
            _ => IntTy::U64,
        }));
        // the tag shows the variant's name
        let dt = if niche.is_none() {
            let d = self.dbg.as_mut().unwrap();
            let els: Vec<String> = vnames
                .iter()
                .zip(&discs)
                .map(|(vn, v)| {
                    format!(
                        "!{}",
                        d.node(format!("!DIEnumerator(name: \"{}\", value: {v})", esc(vn)))
                    )
                })
                .collect();
            d.node(format!(
                "!DICompositeType(tag: DW_TAG_enumeration_type, name: \"{name}.tag\", baseType: !{dt}, size: {disc_bits}, align: {disc_bits}, elements: !{{{}}})",
                els.join(", ")
            ))
        } else {
            dt
        };
        // with a pointer as discriminator, show it as the pointer it is
        let (dname, dt) = match &niche {
            Some((_, _, pt)) => ("pointer", self.dbg_type(&pt.clone())),
            None => ("tag", dt),
        };
        let d = self.dbg.as_mut().unwrap();
        let discr = d.node(format!(
            "!DIDerivedType(tag: DW_TAG_member, name: \"{dname}\", scope: !{n}, baseType: !{dt}, size: {disc_bits}, offset: 0, flags: DIFlagArtificial)"
        ));
        let vp = d.reserve();
        let mut members = Vec::new();
        for (vi, fields) in variants.iter().enumerate() {
            let vn = vnames.get(vi).cloned().unwrap_or_default();
            let vs = self.dbg.as_mut().unwrap().reserve();
            // the fields, at their offsets in the whole enum
            let mut off = payload_off;
            let mut els = Vec::new();
            for (fi, ft) in fields.iter().enumerate() {
                let (fs, fa) = self.layout(ft);
                off = off.div_ceil(fa.max(1)) * fa.max(1);
                let base = self.dbg_type(ft);
                let m = self.dbg.as_mut().unwrap().node(format!(
                    "!DIDerivedType(tag: DW_TAG_member, name: \"__{fi}\", scope: !{vs}, baseType: !{base}, size: {}, offset: {})",
                    fs * 8,
                    off * 8
                ));
                els.push(format!("!{m}"));
                off += fs;
            }
            let d = self.dbg.as_mut().unwrap();
            d.define(
                vs,
                format!(
                    "distinct !DICompositeType(tag: DW_TAG_structure_type, name: \"{}\", scope: !{n}, size: {bits}, align: {abits}, elements: !{{{}}})",
                    esc(&vn),
                    els.join(", ")
                ),
            );
            let value = match (&niche, &disc_ty) {
                _ if d.codeview() => String::new(),
                (Some((empty, _, _)), _) if *empty as usize == vi => {
                    ", extraData: i64 0".to_string()
                }
                (Some(_), _) => String::new(),
                (None, Some(tag)) => format!(", extraData: {tag} {}", discs[vi]),
                (None, None) => String::new(),
            };
            members.push(format!(
                "!{}",
                d.node(format!(
                    "!DIDerivedType(tag: DW_TAG_member, name: \"{}\", scope: !{vp}, baseType: !{vs}, size: {bits}, align: {abits}, offset: 0{value})",
                    esc(&vn)
                ))
            ));
        }
        let d = self.dbg.as_mut().unwrap();
        if d.codeview() {
            // CodeView has no variant parts: the tag, and a union of the variants
            d.define(
                vp,
                format!(
                    "distinct !DICompositeType(tag: DW_TAG_union_type, scope: !{n}, size: {bits}, align: {abits}, elements: !{{{}}})",
                    members.join(", ")
                ),
            );
            let u = d.node(format!(
                "!DIDerivedType(tag: DW_TAG_member, name: \"variants\", scope: !{n}, baseType: !{vp}, size: {bits}, offset: 0)"
            ));
            return format!("distinct !DICompositeType(tag: DW_TAG_structure_type, name: \"{name}\", size: {bits}, align: {abits}, elements: !{{!{discr}, !{u}}})");
        }
        d.define(
            vp,
            format!(
                "distinct !DICompositeType(tag: DW_TAG_variant_part, scope: !{n}, size: {bits}, align: {abits}, elements: !{{{}}}, discriminator: !{discr})",
                members.join(", ")
            ),
        );
        format!("distinct !DICompositeType(tag: DW_TAG_structure_type, name: \"{name}\", size: {bits}, align: {abits}, elements: !{{!{vp}}})")
    }

    /// Member nodes of a struct or tuple (C layout), as `!a, !b, ...`.
    fn dbg_members(&mut self, scope: u32, fields: &[Ty], names: &[String]) -> String {
        let mut off = 0u64;
        let mut els = Vec::new();
        for (i, ft) in fields.iter().enumerate() {
            let (s, a) = self.layout(ft);
            off = off.div_ceil(a.max(1)) * a.max(1);
            let base = self.dbg_type(ft);
            let nm = names.get(i).cloned().unwrap_or_else(|| format!("__{i}"));
            let m = self.dbg.as_mut().unwrap().node(format!(
                "!DIDerivedType(tag: DW_TAG_member, name: \"{}\", scope: !{scope}, baseType: !{base}, size: {}, offset: {})",
                esc(&nm),
                s * 8,
                off * 8
            ));
            els.push(format!("!{m}"));
            off += s;
        }
        els.join(", ")
    }

    // ------------------------------------------------------------- drops

    fn require_glue(&mut self, t: &Ty) {
        if self.needs_drop(t) && self.glue_done.insert(t.clone()) {
            self.glue_queue.push(t.clone());
        }
    }

    /// A frame laid out as a tuple: the state, every local, then a drop
    /// flag for each local that needs one.
    fn frame_tuple(&self, id: u32) -> Ty {
        let Some(f) = self.frames.get(&id) else {
            // never polled or generated: only its state
            return Ty::Tuple(vec![Ty::Int(IntTy::U32)]);
        };
        let mut ts = vec![Ty::Int(IntTy::U32)];
        ts.extend(f.locals.iter().map(|l| l.ty.clone()));
        for l in &f.locals {
            if self.needs_drop(&l.ty) {
                ts.push(Ty::Bool);
            }
        }
        for _ in self.frame_moves(id) {
            ts.push(Ty::Bool);
        }
        Ty::Tuple(ts)
    }

    /// The fields that frame `id`'s function moves out of its locals one at
    /// a time (as `partial_local` allows), in a fixed order.
    fn frame_moves(&self, id: u32) -> Vec<(LocalId, u32)> {
        if let Some(v) = self.frame_moves.borrow().get(&id) {
            return v.clone();
        }
        let Some(f) = self.frames.get(&id).copied() else {
            return Vec::new();
        };
        fn walk(e: &Expr, out: &mut Vec<(LocalId, u32)>) {
            if let K::Use(p, UseKind::Move) = &e.kind {
                let mut p = p;
                let mut first = None;
                while let Place::Field(b, i) = p {
                    first = Some(*i);
                    p = b;
                }
                if let (Place::Local(l), Some(i)) = (p, first) {
                    if !out.contains(&(*l, i)) {
                        out.push((*l, i));
                    }
                }
            }
            crate::check::xir_children(e, &mut |c| walk(c, out));
        }
        let mut all = Vec::new();
        walk(&f.body, &mut all);
        let mut v: Vec<(LocalId, u32)> = all
            .into_iter()
            .filter(|(l, _)| self.ck.partial_move_ok(&f.locals[*l as usize].ty))
            .collect();
        v.sort();
        self.frame_moves.borrow_mut().insert(id, v.clone());
        v
    }

    /// Field index of the "moved out" flag of field `i` of local `l` in
    /// frame `id`.
    fn frame_move_index(&self, id: u32, l: LocalId, i: u32) -> Option<usize> {
        let f = self.frames.get(&id)?;
        let k = self.frame_moves(id).iter().position(|x| *x == (l, i))?;
        let flags = f.locals.iter().filter(|x| self.needs_drop(&x.ty)).count();
        Some(1 + f.locals.len() + flags + k)
    }

    /// Field index of local `l`'s drop flag in frame `id`.
    fn frame_flag_index(&self, id: u32, l: usize) -> Option<usize> {
        let f = self.frames.get(&id)?;
        if !self.needs_drop(&f.locals[l].ty) {
            return None;
        }
        let before = f.locals[..l]
            .iter()
            .filter(|x| self.needs_drop(&x.ty))
            .count();
        Some(1 + f.locals.len() + before)
    }

    /// Start of an async fn's `poll`: remember the context, then continue
    /// where the previous `poll` stopped.
    fn async_entry(&mut self, f: &Func) {
        let (_, cx) = f.async_frame.unwrap();
        self.ins(&format!("store ptr %cx, ptr %l{cx}"));
        let mut states = Vec::new();
        collect_suspends(&f.body, &mut states);
        let st = self.fresh();
        self.ins(&format!("{st} = load i32, ptr %frame.state"));
        let mut cases = String::from("i32 0, label %start");
        for k in &states {
            cases.push_str(&format!(" i32 {k}, label %resume{k}"));
        }
        // polling a finished future is a bug
        self.term(&format!("switch i32 {st}, label %polled_done [ {cases} ]"));
        self.start("polled_done");
        self.trap();
        self.start("start");
    }

    fn glue_name(&self, t: &Ty) -> String {
        quote(&format!("drop {}", self.ck.ty_mangle(t)))
    }

    /// Destroy the value at `ptr` of type `t`.
    fn drop_at(&mut self, ptr: &str, t: &Ty) {
        if let Ty::Dyn(_) = t {
            // `ptr` is the fat pointer: call the vtable's drop entry
            let us = self.usize_ty();
            let fty = format!("{{ ptr, {us} }}");
            let data = self.fresh();
            self.ins(&format!("{data} = extractvalue {fty} {ptr}, 0"));
            let vi = self.fresh();
            self.ins(&format!("{vi} = extractvalue {fty} {ptr}, 1"));
            let vt = self.fresh();
            self.ins(&format!("{vt} = inttoptr {us} {vi} to ptr"));
            let f = self.fresh();
            self.ins(&format!("{f} = load ptr, ptr {vt}"));
            self.ins(&format!("call void {f}(ptr {data})"));
            return;
        }
        if !self.needs_drop(t) {
            return;
        }
        self.require_glue(t);
        let g = self.glue_name(t);
        self.ins(&format!("call void {g}(ptr {ptr})"));
    }

    /// `p` is a local whose fields can be moved out one at a time.
    fn partial_local(&self, p: &Place) -> Option<LocalId> {
        let Place::Local(l) = p else { return None };
        let f = self.func?;
        if !self.ck.partial_move_ok(&self.local_ty(*l)) {
            return None;
        }
        // in an async fn, only the fields whose flags the frame has
        if let Some((id, _)) = f.async_frame {
            if !self.frame_moves(id).iter().any(|(x, _)| x == l) {
                return None;
            }
        }
        Some(*l)
    }

    /// The "moved out" flag of field `i` of local `l`, made on first use.
    fn field_flag(&mut self, l: LocalId, i: u32) -> String {
        if let Some(f) = self.field_moved.get(&(l, i)) {
            return f.clone();
        }
        let n = format!("%fm{l}.{i}");
        let _ = writeln!(self.allocas, "  {n} = alloca i1");
        let _ = writeln!(self.allocas, "  store i1 false, ptr {n}");
        self.field_moved.insert((l, i), n.clone());
        n
    }

    fn drop_local(&mut self, l: LocalId) {
        let t = self.local_ty(l);
        if !self.needs_drop(&t) {
            return;
        }
        let mut moved: Vec<(u32, String)> = self
            .field_moved
            .iter()
            .filter(|((x, _), _)| *x == l)
            .map(|((_, i), f)| (*i, f.clone()))
            .collect();
        if !moved.is_empty() {
            moved.sort();
            // drop the fields still owned, then clear the flags
            let f = self.flag_ptr(l);
            let c = self.fresh();
            self.ins(&format!("{c} = load i1, ptr {f}"));
            let yes = self.new_label("drop");
            let no = self.new_label("dropped");
            self.term(&format!("br i1 {c}, label %{yes}, label %{no}"));
            self.start(&yes);
            self.ins(&format!("store i1 false, ptr {f}"));
            let p = self.local_ptr(l);
            let sty = self.llty(&t);
            let fields = self.ck.fields_of(&t).unwrap_or_default();
            for (j, ft) in fields.iter().enumerate() {
                if !self.needs_drop(ft) {
                    continue;
                }
                let fp = self.fresh();
                self.ins(&format!(
                    "{fp} = getelementptr inbounds {sty}, ptr {p}, i32 0, i32 {j}"
                ));
                match moved.iter().find(|(i, _)| *i == j as u32) {
                    Some((_, flag)) => {
                        let m = self.fresh();
                        self.ins(&format!("{m} = load i1, ptr {flag}"));
                        let dropf = self.new_label("dropfield");
                        let skip = self.new_label("keptfield");
                        self.term(&format!("br i1 {m}, label %{skip}, label %{dropf}"));
                        self.start(&dropf);
                        self.drop_at(&fp, ft);
                        self.start(&skip);
                    }
                    None => self.drop_at(&fp, ft),
                }
            }
            self.start(&no);
            for (_, flag) in &moved {
                self.ins(&format!("store i1 false, ptr {flag}"));
            }
            return;
        }
        let f = self.flag_ptr(l);
        let c = self.fresh();
        self.ins(&format!("{c} = load i1, ptr {f}"));
        let yes = self.new_label("drop");
        let no = self.new_label("dropped");
        self.term(&format!("br i1 {c}, label %{yes}, label %{no}"));
        self.start(&yes);
        self.ins(&format!("store i1 false, ptr {f}"));
        let p = self.local_ptr(l);
        self.drop_at(&p, &t);
        self.start(&no);
    }

    /// Emit drops for scopes `depth..` (innermost first) without popping them.
    fn exit_scopes(&mut self, depth: usize) {
        let scopes: Vec<Vec<LocalId>> = self.scopes[depth..].to_vec();
        for s in scopes.iter().rev() {
            for &l in s.iter().rev() {
                self.drop_local(l);
            }
        }
    }

    fn set_flag(&mut self, l: LocalId, v: bool) {
        if self.needs_drop(&self.local_ty(l)) {
            let f = self.flag_ptr(l);
            self.ins(&format!("store i1 {v}, ptr {f}"));
        }
    }

    fn drop_glue(&mut self, t: &Ty) {
        // generated as a separate function; save per-function state
        let saved_fields = std::mem::take(&mut self.field_moved);
        let saved = (
            std::mem::take(&mut self.body),
            std::mem::take(&mut self.allocas),
            self.tmp,
            self.label,
            self.terminated,
        );
        self.tmp = 0;
        self.label = 0;
        self.terminated = false;
        match t {
            Ty::Adt(id, args) => {
                if let Some(user) = self.ck.drop_fns.get(t) {
                    let u = quote(user);
                    self.ins(&format!("call void {u}(ptr %p)"));
                }
                let a = &self.ck.adts[*id as usize];
                if a.is_enum() {
                    let variants = self.ck.enum_variants(*id, args);
                    let tag_ty = self.tag_ty(t);
                    let tag = self.load_tag(t, "%p");
                    let end = self.new_label("end");
                    for (vi, fields) in variants.iter().enumerate() {
                        if !fields.iter().any(|f| self.needs_drop(f)) {
                            continue;
                        }
                        let disc = a.discriminants[vi];
                        let c = self.fresh();
                        self.ins(&format!("{c} = icmp eq {tag_ty} {tag}, {disc}"));
                        let yes = self.new_label("v");
                        let no = self.new_label("n");
                        self.term(&format!("br i1 {c}, label %{yes}, label %{no}"));
                        self.start(&yes);
                        let vty = self.struct_llty(fields);
                        let pp = self.payload_ptr(t, "%p");
                        for (fi, ft) in fields.iter().enumerate() {
                            if self.needs_drop(ft) {
                                let fp = self.fresh();
                                self.ins(&format!("{fp} = getelementptr inbounds {vty}, ptr {pp}, i32 0, i32 {fi}"));
                                self.drop_at(&fp, ft);
                            }
                        }
                        self.br(&end);
                        self.start(&no);
                    }
                    self.start(&end);
                } else {
                    let fields = self.ck.struct_fields(*id, args);
                    self.drop_fields(t, &fields);
                }
            }
            Ty::Tuple(ts) => {
                let ts = ts.clone();
                self.drop_fields(t, &ts);
            }
            Ty::Closure(id) => {
                let fs = self.ck.closures[*id as usize].fields.clone();
                self.drop_fields(t, &fs);
            }
            Ty::Frame(id) => {
                // drop the locals that are alive in the suspended function
                let id = *id;
                if let Some(f) = self.frames.get(&id).copied() {
                    let ft = self.llty(t);
                    for (i, l) in f.locals.iter().enumerate().rev() {
                        let Some(fi) = self.frame_flag_index(id, i) else {
                            continue;
                        };
                        let fp = self.fresh();
                        self.ins(&format!(
                            "{fp} = getelementptr inbounds {ft}, ptr %p, i32 0, i32 {fi}"
                        ));
                        let c = self.fresh();
                        self.ins(&format!("{c} = load i1, ptr {fp}"));
                        let yes = self.new_label("live");
                        let no = self.new_label("dead");
                        self.term(&format!("br i1 {c}, label %{yes}, label %{no}"));
                        self.start(&yes);
                        let lp = self.fresh();
                        self.ins(&format!(
                            "{lp} = getelementptr inbounds {ft}, ptr %p, i32 0, i32 {}",
                            i + 1
                        ));
                        let lt = l.ty.clone();
                        let moved: Vec<(u32, usize)> = self
                            .frame_moves(id)
                            .iter()
                            .filter(|(x, _)| *x as usize == i)
                            .map(|&(x, j)| (j, self.frame_move_index(id, x, j).unwrap()))
                            .collect();
                        if moved.is_empty() {
                            self.drop_at(&lp, &lt);
                        } else {
                            // some fields were moved out: drop the others
                            let sty = self.llty(&lt);
                            let fields = self.ck.fields_of(&lt).unwrap_or_default();
                            for (j, fty) in fields.iter().enumerate() {
                                if !self.needs_drop(fty) {
                                    continue;
                                }
                                let fp = self.fresh();
                                self.ins(&format!(
                                    "{fp} = getelementptr inbounds {sty}, ptr {lp}, i32 0, i32 {j}"
                                ));
                                match moved.iter().find(|(x, _)| *x == j as u32) {
                                    Some(&(_, mi)) => {
                                        let mp = self.fresh();
                                        self.ins(&format!(
                                            "{mp} = getelementptr inbounds {ft}, ptr %p, i32 0, i32 {mi}"
                                        ));
                                        let m = self.fresh();
                                        self.ins(&format!("{m} = load i1, ptr {mp}"));
                                        let dropf = self.new_label("dropfield");
                                        let skip = self.new_label("keptfield");
                                        self.term(&format!(
                                            "br i1 {m}, label %{skip}, label %{dropf}"
                                        ));
                                        self.start(&dropf);
                                        self.drop_at(&fp, fty);
                                        self.br(&skip);
                                        self.start(&skip);
                                    }
                                    None => self.drop_at(&fp, fty),
                                }
                            }
                        }
                        self.br(&no);
                        self.start(&no);
                    }
                }
            }
            Ty::Array(e, n) => {
                let aty = self.llty(t);
                let us = self.usize_ty();
                let i = self.alloca(&us);
                self.ins(&format!("store {us} 0, ptr {i}"));
                let head = self.new_label("head");
                let bodyl = self.new_label("body");
                let end = self.new_label("end");
                self.start(&head);
                let iv = self.fresh();
                self.ins(&format!("{iv} = load {us}, ptr {i}"));
                let c = self.fresh();
                self.ins(&format!("{c} = icmp ult {us} {iv}, {n}"));
                self.term(&format!("br i1 {c}, label %{bodyl}, label %{end}"));
                self.start(&bodyl);
                let ep = self.fresh();
                self.ins(&format!(
                    "{ep} = getelementptr inbounds {aty}, ptr %p, {us} 0, {us} {iv}"
                ));
                self.drop_at(&ep, e);
                let nx = self.fresh();
                self.ins(&format!("{nx} = add {us} {iv}, 1"));
                self.ins(&format!("store {us} {nx}, ptr {i}"));
                self.br(&head);
                self.start(&end);
            }
            _ => {}
        }
        if !self.terminated {
            self.term("ret void");
        }
        let name = self.glue_name(t);
        let _ = writeln!(
            self.out,
            "define internal void {name}(ptr %p) nounwind {{\nentry:"
        );
        self.out.push_str(&self.allocas);
        self.out.push_str(&self.body);
        let _ = writeln!(self.out, "}}\n");
        (
            self.body,
            self.allocas,
            self.tmp,
            self.label,
            self.terminated,
        ) = saved;
        self.field_moved = saved_fields;
    }

    fn drop_fields(&mut self, t: &Ty, fields: &[Ty]) {
        let sty = self.llty(t);
        for (i, ft) in fields.iter().enumerate() {
            if self.needs_drop(ft) {
                let fp = self.fresh();
                self.ins(&format!(
                    "{fp} = getelementptr inbounds {sty}, ptr %p, i32 0, i32 {i}"
                ));
                self.drop_at(&fp, ft);
            }
        }
    }

    // ------------------------------------------------------------ places

    fn place_ty(&self, p: &Place) -> Ty {
        match p {
            Place::Local(l) => self.local_ty(*l),
            Place::Static(..) => unreachable!("static type requested without context"),
            Place::Field(b, i) => self
                .ck
                .fields_of(&self.place_ty_ctx(b))
                .expect("field of a non-struct")[*i as usize]
                .clone(),
            Place::Index(b, _) => match self.place_ty_ctx(b) {
                Ty::Array(e, _) | Ty::Slice(e) => *e,
                _ => unreachable!(),
            },
            Place::Slice(b, ..) => match self.place_ty_ctx(b) {
                Ty::Array(e, _) | Ty::Slice(e) => Ty::Slice(e),
                Ty::Str => Ty::Str,
                _ => unreachable!(),
            },
            Place::Deref(e) => match &e.ty {
                Ty::Ref(t, _) | Ty::Ptr(t) => (**t).clone(),
                _ => unreachable!(),
            },
        }
    }

    fn place_ty_ctx(&self, p: &Place) -> Ty {
        match p {
            Place::Static(name, _) => self.static_tys().get(name).cloned().expect("static type"),
            _ => self.place_ty(p),
        }
    }

    fn static_tys(&self) -> HashMap<String, Ty> {
        let mut m = HashMap::new();
        for s in &self.ck.statics {
            if let Some(t) = &s.resolved {
                m.insert(s.symbol.clone(), t.clone());
            }
        }
        m
    }

    fn place_ptr(&mut self, p: &Place) -> PlacePtr {
        match p {
            Place::Local(l) => PlacePtr::Thin(self.local_ptr(*l)),
            Place::Static(name, _) => PlacePtr::Thin(quote(name)),
            Place::Field(b, i) => {
                let bt = self.place_ty_ctx(b);
                let PlacePtr::Thin(bp) = self.place_ptr(b) else {
                    unreachable!()
                };
                let r = self.fresh();
                let sty = self.llty(&bt);
                self.ins(&format!(
                    "{r} = getelementptr inbounds {sty}, ptr {bp}, i32 0, i32 {i}"
                ));
                PlacePtr::Thin(r)
            }
            Place::Index(b, idx) => {
                let bt = self.place_ty_ctx(b);
                let base = self.place_ptr(b);
                let iv = self.expr(idx);
                let us = self.usize_ty();
                match (&bt, base) {
                    (Ty::Array(e, n), PlacePtr::Thin(bp)) => {
                        let c = self.fresh();
                        self.ins(&format!("{c} = icmp ult {us} {iv}, {n}"));
                        self.check_msg(&c, "index out of bounds");
                        let r = self.fresh();
                        let aty = self.llty(&bt);
                        let _ = e;
                        self.ins(&format!(
                            "{r} = getelementptr inbounds {aty}, ptr {bp}, {us} 0, {us} {iv}"
                        ));
                        PlacePtr::Thin(r)
                    }
                    (Ty::Slice(e), PlacePtr::Fat(fv)) => {
                        let fty = format!("{{ ptr, {us} }}");
                        let data = self.fresh();
                        self.ins(&format!("{data} = extractvalue {fty} {fv}, 0"));
                        let len = self.fresh();
                        self.ins(&format!("{len} = extractvalue {fty} {fv}, 1"));
                        let c = self.fresh();
                        self.ins(&format!("{c} = icmp ult {us} {iv}, {len}"));
                        self.check_msg(&c, "index out of bounds");
                        let r = self.fresh();
                        let ety = self.llty(e);
                        self.ins(&format!(
                            "{r} = getelementptr inbounds {ety}, ptr {data}, {us} {iv}"
                        ));
                        PlacePtr::Thin(r)
                    }
                    _ => unreachable!("bad index base"),
                }
            }
            Place::Deref(e) => {
                let v = self.expr(e);
                if e.ty.is_fat_ref() {
                    PlacePtr::Fat(v)
                } else {
                    PlacePtr::Thin(v)
                }
            }
            Place::Slice(b, lo, hi) => {
                let bt = self.place_ty_ctx(b);
                let base = self.place_ptr(b);
                let us = self.usize_ty();
                let fty = format!("{{ ptr, {us} }}");
                let (data, len, elem) = match (&bt, base) {
                    (Ty::Array(e, n), PlacePtr::Thin(bp)) => (bp, n.to_string(), self.llty(e)),
                    (Ty::Slice(_) | Ty::Str, PlacePtr::Fat(fv)) => {
                        let elem = match &bt {
                            Ty::Slice(e) => self.llty(e),
                            _ => "i8".to_string(),
                        };
                        let data = self.fresh();
                        self.ins(&format!("{data} = extractvalue {fty} {fv}, 0"));
                        let len = self.fresh();
                        self.ins(&format!("{len} = extractvalue {fty} {fv}, 1"));
                        (data, len, elem)
                    }
                    _ => unreachable!("bad slice base"),
                };
                let lo = match lo {
                    Some(e) => self.expr(e),
                    None => "0".to_string(),
                };
                let hi = match hi {
                    Some(e) => self.expr(e),
                    None => len.clone(),
                };
                // lo <= hi <= len
                let a = self.fresh();
                self.ins(&format!("{a} = icmp ule {us} {lo}, {hi}"));
                let c = self.fresh();
                self.ins(&format!("{c} = icmp ule {us} {hi}, {len}"));
                let ok = self.fresh();
                self.ins(&format!("{ok} = and i1 {a}, {c}"));
                self.check_msg(&ok, "slice range out of bounds");
                if bt == Ty::Str {
                    // a `&str` stays UTF-8: both ends on character boundaries
                    let a = self.char_boundary(&data, &lo, &len);
                    let b = self.char_boundary(&data, &hi, &len);
                    let ok = self.fresh();
                    self.ins(&format!("{ok} = and i1 {a}, {b}"));
                    self.check_msg(
                        &ok,
                        "string slice range is not on a character boundary (inside a multi-byte UTF-8 character)",
                    );
                }
                let ptr = self.fresh();
                self.ins(&format!(
                    "{ptr} = getelementptr inbounds {elem}, ptr {data}, {us} {lo}"
                ));
                let n = self.fresh();
                self.ins(&format!("{n} = sub {us} {hi}, {lo}"));
                let r1 = self.fresh();
                self.ins(&format!("{r1} = insertvalue {fty} poison, ptr {ptr}, 0"));
                let r2 = self.fresh();
                self.ins(&format!("{r2} = insertvalue {fty} {r1}, {us} {n}, 1"));
                PlacePtr::Fat(r2)
            }
        }
    }

    fn thin(&mut self, p: &Place) -> String {
        match self.place_ptr(p) {
            PlacePtr::Thin(s) => s,
            PlacePtr::Fat(_) => unreachable!("unsized place used by value"),
        }
    }

    /// Moving out of `x.a.b` consumes `x`: the sibling fields along the path
    /// are destroyed immediately and `x`'s drop flag is cleared.
    fn consume_path(&mut self, p: &Place) {
        match p {
            Place::Local(l) => self.set_flag(*l, false),
            Place::Field(b, i) if self.partial_local(b).is_some() => {
                // the other fields stay owned by the local
                let l = self.partial_local(b).unwrap();
                let f = self.field_flag(l, *i);
                self.ins(&format!("store i1 true, ptr {f}"));
            }
            Place::Field(b, i) => {
                let bt = self.place_ty_ctx(b);
                let fields = self.ck.fields_of(&bt).unwrap_or_default();
                if fields
                    .iter()
                    .enumerate()
                    .any(|(j, f)| j as u32 != *i && self.needs_drop(f))
                {
                    let bp = self.thin(b);
                    let sty = self.llty(&bt);
                    for (j, f) in fields.iter().enumerate() {
                        if j as u32 != *i && self.needs_drop(f) {
                            let fp = self.fresh();
                            self.ins(&format!(
                                "{fp} = getelementptr inbounds {sty}, ptr {bp}, i32 0, i32 {j}"
                            ));
                            self.drop_at(&fp, f);
                        }
                    }
                }
                self.consume_path(b);
            }
            _ => {}
        }
    }

    // ------------------------------------------------------- expressions

    fn unit(&self) -> String {
        "zeroinitializer".into()
    }

    /// Generate `e`; its instructions get `e`'s source location. A memory
    /// value (see `is_mem`) is built in a new stack slot, and the result is
    /// a pointer to it, which the user of the value owns.
    fn expr(&mut self, e: &Expr) -> String {
        let saved = self.dbg.as_ref().map(|d| d.span);
        if let Some(d) = self.dbg.as_mut() {
            if e.span.hi > 0 {
                d.span = e.span;
            }
        }
        let r = if self.is_mem(&e.ty) {
            let t = self.temp(&e.ty);
            self.expr_into_inner(e, &t);
            t
        } else {
            self.expr_inner(e)
        };
        if let (Some(d), Some(s)) = (self.dbg.as_mut(), saved) {
            d.span = s;
        }
        r
    }

    /// Generate `e` and store its value at `dst`: memory that nothing else
    /// can observe while `e` runs (a new local or a temporary), so a memory
    /// value is built in place there.
    fn expr_into(&mut self, e: &Expr, dst: &str) {
        let saved = self.dbg.as_ref().map(|d| d.span);
        if let Some(d) = self.dbg.as_mut() {
            if e.span.hi > 0 {
                d.span = e.span;
            }
        }
        if self.is_mem(&e.ty) {
            self.expr_into_inner(e, dst);
        } else {
            let v = self.expr_inner(e);
            if !self.terminated && !e.ty.is_never() {
                let lt = self.llty(&e.ty);
                self.ins(&format!("store {lt} {v}, ptr {dst}"));
            }
        }
        if let (Some(d), Some(s)) = (self.dbg.as_mut(), saved) {
            d.span = s;
        }
    }

    /// A memory value built at `dst`: copies are `memcpy`s, aggregates are
    /// filled in field by field, calls write their result there.
    fn expr_into_inner(&mut self, e: &Expr, dst: &str) {
        let ty = e.ty.clone();
        match &e.kind {
            K::Use(p, kind) => {
                let src = self.thin(p);
                self.memcpy(dst, &src, &ty, false);
                if *kind == UseKind::Move && (self.needs_drop(&ty) || matches!(p, Place::Field(..)))
                {
                    self.consume_path(p);
                }
            }
            K::Call(name, args) => {
                let (callee, sig, c_abi) = self.callee(name);
                self.call(&callee, sig, args, &ty, c_abi, Some(dst));
            }
            K::CallPtr(f, args) => {
                let fp = self.expr(f);
                self.call(&fp, None, args, &ty, false, Some(dst));
            }
            K::Struct(fields) | K::Tuple(fields) => {
                let lt = self.llty(&ty);
                for (i, f) in fields.iter().enumerate() {
                    let fp = self.fresh();
                    self.ins(&format!(
                        "{fp} = getelementptr inbounds {lt}, ptr {dst}, i32 0, i32 {i}"
                    ));
                    self.expr_into(f, &fp);
                }
            }
            K::Array(items) => {
                let lt = self.llty(&ty);
                let us = self.usize_ty();
                for (i, f) in items.iter().enumerate() {
                    let fp = self.fresh();
                    self.ins(&format!(
                        "{fp} = getelementptr inbounds {lt}, ptr {dst}, {us} 0, {us} {i}"
                    ));
                    self.expr_into(f, &fp);
                }
            }
            K::ArrayRepeat(item, n) => self.repeat_into(item, *n, &ty, dst),
            K::Variant(idx, fields) => {
                self.store_tag(&ty, dst, *idx);
                if !fields.is_empty() {
                    let vty = self.variant_llty(&ty, *idx);
                    let pp = self.payload_ptr(&ty, dst);
                    for (i, f) in fields.iter().enumerate() {
                        let fp = self.fresh();
                        self.ins(&format!(
                            "{fp} = getelementptr inbounds {vty}, ptr {pp}, i32 0, i32 {i}"
                        ));
                        self.expr_into(f, &fp);
                    }
                }
            }
            K::Block(b) => {
                self.block(b, &ty, e.span, Some(dst));
            }
            K::If(c, t, els) => {
                self.if_expr(c, t, els.as_deref(), &ty, Some(dst));
            }
            K::Loop(body, id) => {
                self.loop_expr(body, *id, &ty, Some(dst));
            }
            K::Match(p, arms) => {
                self.match_expr(p, arms, &ty, Some(dst));
            }
            K::Cast(a, _) => self.expr_into(a, dst),
            K::Intrinsic(i @ (Intrinsic::PtrRead | Intrinsic::VolatileLoad), args) => {
                let p = self.expr(&args[0]);
                self.memcpy(dst, &p, &ty, matches!(i, Intrinsic::VolatileLoad));
            }
            K::Intrinsic(Intrinsic::Rebind, args) => {
                self.expr_into(&args[0], dst);
                self.expr(&args[1]);
            }
            K::Intrinsic(Intrinsic::MakeFrame(id), args) => self.frame_into(*id, args, &ty, dst),
            _ => unreachable!("memory value from {:?}", e.kind),
        }
    }

    /// `[item; n]` built at `dst`.
    fn repeat_into(&mut self, item: &Expr, n: u64, ty: &Ty, dst: &str) {
        let size = self.layout(ty).0;
        if is_zero(item) {
            self.memset(dst, "0", size, ty);
            return;
        }
        let item_mem = self.is_mem(&item.ty);
        let v = self.expr(item);
        if self.terminated {
            return;
        }
        let et = self.llty(&item.ty);
        if et == "i8" {
            self.memset(dst, &v, size, ty);
            return;
        }
        let lt = self.llty(ty);
        let us = self.usize_ty();
        let i = self.alloca(&us);
        self.ins(&format!("store {us} 0, ptr {i}"));
        let head = self.new_label("fill");
        let body = self.new_label("fillb");
        let end = self.new_label("filled");
        self.start(&head);
        let iv = self.fresh();
        self.ins(&format!("{iv} = load {us}, ptr {i}"));
        let c = self.fresh();
        self.ins(&format!("{c} = icmp ult {us} {iv}, {n}"));
        self.term(&format!("br i1 {c}, label %{body}, label %{end}"));
        self.start(&body);
        let ep = self.fresh();
        self.ins(&format!(
            "{ep} = getelementptr inbounds {lt}, ptr {dst}, {us} 0, {us} {iv}"
        ));
        if item_mem {
            self.memcpy(&ep, &v, &item.ty, false);
        } else {
            self.ins(&format!("store {et} {v}, ptr {ep}"));
        }
        let nx = self.fresh();
        self.ins(&format!("{nx} = add {us} {iv}, 1"));
        self.ins(&format!("store {us} {nx}, ptr {i}"));
        self.br(&head);
        self.start(&end);
    }

    /// A new async fn frame at `dst`: state 0, the arguments in their
    /// locals, every drop flag but theirs clear (the other locals are
    /// written before they are read).
    fn frame_into(&mut self, id: u32, args: &[Expr], ty: &Ty, dst: &str) {
        let ft = self.llty(ty);
        let sp = self.fresh();
        self.ins(&format!(
            "{sp} = getelementptr inbounds {ft}, ptr {dst}, i32 0, i32 0"
        ));
        self.ins(&format!("store i32 0, ptr {sp}"));
        let Some(f) = self.frames.get(&id).copied() else {
            return;
        };
        for (k, &p) in f.params.iter().enumerate() {
            let lp = self.fresh();
            self.ins(&format!(
                "{lp} = getelementptr inbounds {ft}, ptr {dst}, i32 0, i32 {}",
                p as usize + 1
            ));
            self.expr_into(&args[k], &lp);
        }
        for i in 0..f.locals.len() {
            if let Some(fi) = self.frame_flag_index(id, i) {
                let fp = self.fresh();
                self.ins(&format!(
                    "{fp} = getelementptr inbounds {ft}, ptr {dst}, i32 0, i32 {fi}"
                ));
                let live = f.params.contains(&(i as LocalId));
                self.ins(&format!("store i1 {live}, ptr {fp}"));
            }
        }
        for (l, j) in self.frame_moves(id) {
            let fi = self.frame_move_index(id, l, j).unwrap();
            let fp = self.fresh();
            self.ins(&format!(
                "{fp} = getelementptr inbounds {ft}, ptr {dst}, i32 0, i32 {fi}"
            ));
            self.ins(&format!("store i1 false, ptr {fp}"));
        }
    }

    fn expr_inner(&mut self, e: &Expr) -> String {
        match &e.kind {
            K::Int(v) => match &e.ty {
                Ty::Float(f) => float_lit(*v as f64, *f),
                _ => v.to_string(),
            },
            K::Float(v) => match &e.ty {
                Ty::Float(f) => float_lit(*v, *f),
                _ => float_lit(*v, FloatTy::F64),
            },
            K::Bool(b) => b.to_string(),
            K::Str(s) => {
                let g = self.string(s);
                format!("{{ ptr {g}, {} {} }}", self.usize_ty(), s.len())
            }
            K::Unit => self.unit(),
            K::Use(p, kind) => {
                let ty = e.ty.clone();
                let ptr = self.thin(p);
                let r = self.fresh();
                let lt = self.llty(&ty);
                self.ins(&format!("{r} = load {lt}, ptr {ptr}"));
                if *kind == UseKind::Move && self.needs_drop(&ty) {
                    self.consume_path(p);
                } else if *kind == UseKind::Move {
                    // still consumes siblings that need dropping
                    if let Place::Field(..) = p {
                        self.consume_path(p);
                    }
                }
                r
            }
            K::Borrow(p, _) => match self.place_ptr(p) {
                PlacePtr::Thin(s) => s,
                PlacePtr::Fat(v) => v,
            },
            K::Unary(op, a) => {
                let v = self.expr(a);
                let t = self.llty(&a.ty);
                let r = self.fresh();
                match (op, &a.ty) {
                    (UnOp::Neg, Ty::Float(_)) => self.ins(&format!("{r} = fneg {t} {v}")),
                    (UnOp::Neg, _) => self.ins(&format!("{r} = sub {t} 0, {v}")),
                    (UnOp::Not, Ty::Bool) => self.ins(&format!("{r} = xor i1 {v}, true")),
                    (UnOp::Not, _) => self.ins(&format!("{r} = xor {t} {v}, -1")),
                }
                r
            }
            K::Binary(op, a, b) => self.binary(*op, a, b, &e.ty),
            K::Cast(a, to) => self.cast(a, to),
            K::ArrayToSlice(a) => {
                let v = self.expr(a);
                let n = match &a.ty {
                    Ty::Ref(inner, _) => match &**inner {
                        Ty::Array(_, n) => *n,
                        _ => 0,
                    },
                    _ => 0,
                };
                let us = self.usize_ty();
                let fty = format!("{{ ptr, {us} }}");
                let r1 = self.fresh();
                self.ins(&format!("{r1} = insertvalue {fty} poison, ptr {v}, 0"));
                let r2 = self.fresh();
                self.ins(&format!("{r2} = insertvalue {fty} {r1}, {us} {n}, 1"));
                r2
            }
            K::FnRef(name) => {
                if self.is_extern_name(name) {
                    format!("@{name}")
                } else {
                    quote(name)
                }
            }
            K::CallPtr(f, args) => {
                let fp = self.expr(f);
                self.call(&fp, None, args, &e.ty, false, None)
            }
            K::Call(name, args) => {
                let (callee, sig, c_abi) = self.callee(name);
                self.call(&callee, sig, args, &e.ty, c_abi, None)
            }
            K::Intrinsic(i, args) => self.intrinsic(i, args, &e.ty),
            K::Struct(fields) | K::Tuple(fields) => {
                let lt = self.llty(&e.ty);
                if fields.is_empty() {
                    return "zeroinitializer".into();
                }
                let mut cur = "poison".to_string();
                for (i, f) in fields.iter().enumerate() {
                    let v = self.expr(f);
                    let ft = self.llty(&f.ty);
                    let r = self.fresh();
                    self.ins(&format!("{r} = insertvalue {lt} {cur}, {ft} {v}, {i}"));
                    cur = r;
                }
                cur
            }
            K::Array(items) => {
                let lt = self.llty(&e.ty);
                if items.is_empty() {
                    return "zeroinitializer".into();
                }
                let mut cur = "poison".to_string();
                for (i, f) in items.iter().enumerate() {
                    let v = self.expr(f);
                    let ft = self.llty(&f.ty);
                    let r = self.fresh();
                    self.ins(&format!("{r} = insertvalue {lt} {cur}, {ft} {v}, {i}"));
                    cur = r;
                }
                cur
            }
            K::ArrayRepeat(item, n) => {
                let v = self.expr(item);
                let lt = self.llty(&e.ty);
                if *n == 0 {
                    return "zeroinitializer".into();
                }
                if v == "0" || v == "false" || v == "zeroinitializer" || v == "0x0000000000000000" {
                    return "zeroinitializer".into();
                }
                let et = self.llty(&item.ty);
                if *n <= 16 {
                    let mut cur = "poison".to_string();
                    for i in 0..*n {
                        let r = self.fresh();
                        self.ins(&format!("{r} = insertvalue {lt} {cur}, {et} {v}, {i}"));
                        cur = r;
                    }
                    return cur;
                }
                // fill loop
                let arr = self.alloca(&lt);
                let us = self.usize_ty();
                let i = self.alloca(&us);
                self.ins(&format!("store {us} 0, ptr {i}"));
                let head = self.new_label("fill");
                let body = self.new_label("fillb");
                let end = self.new_label("filled");
                self.start(&head);
                let iv = self.fresh();
                self.ins(&format!("{iv} = load {us}, ptr {i}"));
                let c = self.fresh();
                self.ins(&format!("{c} = icmp ult {us} {iv}, {n}"));
                self.term(&format!("br i1 {c}, label %{body}, label %{end}"));
                self.start(&body);
                let ep = self.fresh();
                self.ins(&format!(
                    "{ep} = getelementptr inbounds {lt}, ptr {arr}, {us} 0, {us} {iv}"
                ));
                self.ins(&format!("store {et} {v}, ptr {ep}"));
                let nx = self.fresh();
                self.ins(&format!("{nx} = add {us} {iv}, 1"));
                self.ins(&format!("store {us} {nx}, ptr {i}"));
                self.br(&head);
                self.start(&end);
                let r = self.fresh();
                self.ins(&format!("{r} = load {lt}, ptr {arr}"));
                r
            }
            K::Variant(idx, fields) => {
                let lt = self.llty(&e.ty);
                let vals: Vec<(String, Ty)> = fields
                    .iter()
                    .map(|f| (self.expr(f), f.ty.clone()))
                    .collect();
                let tmp = self.alloca(&lt);
                let Ty::Adt(id, _) = &e.ty else {
                    unreachable!()
                };
                let _ = id;
                self.store_tag(&e.ty, &tmp, *idx);
                if !vals.is_empty() {
                    let vty = self.variant_llty(&e.ty, *idx);
                    let pp = self.payload_ptr(&e.ty, &tmp);
                    for (i, (v, t)) in vals.iter().enumerate() {
                        let fp = self.fresh();
                        self.ins(&format!(
                            "{fp} = getelementptr inbounds {vty}, ptr {pp}, i32 0, i32 {i}"
                        ));
                        let ft = self.llty(t);
                        self.ins(&format!("store {ft} {v}, ptr {fp}"));
                    }
                }
                let r = self.fresh();
                self.ins(&format!("{r} = load {lt}, ptr {tmp}"));
                r
            }
            K::Assign(p, v) => {
                // (a memory value is built in a temporary: `v` may read `p`)
                let val = self.expr(v);
                let ty = v.ty.clone();
                let lt = self.llty(&ty);
                let ptr = if let Place::Local(l) = p {
                    if self.needs_drop(&ty) {
                        self.drop_local(*l);
                    }
                    self.local_ptr(*l)
                } else if let Some((l, i)) = match p {
                    Place::Field(b, i) => self.partial_local(b).map(|l| (l, *i)),
                    _ => None,
                } {
                    // the field may have been moved out: drop the old value
                    // only if it is still there, and mark it there again
                    let ptr = self.thin(p);
                    if self.needs_drop(&ty) {
                        let flag = self.field_flag(l, i);
                        let m = self.fresh();
                        self.ins(&format!("{m} = load i1, ptr {flag}"));
                        let dropf = self.new_label("dropold");
                        let skip = self.new_label("reinit");
                        self.term(&format!("br i1 {m}, label %{skip}, label %{dropf}"));
                        self.start(&dropf);
                        self.drop_at(&ptr, &ty);
                        self.start(&skip);
                        self.ins(&format!("store i1 false, ptr {flag}"));
                    }
                    ptr
                } else {
                    let ptr = self.thin(p);
                    if self.needs_drop(&ty) {
                        self.drop_at(&ptr, &ty);
                    }
                    ptr
                };
                if self.is_mem(&ty) {
                    self.memcpy(&ptr, &val, &ty, false);
                } else {
                    self.ins(&format!("store {lt} {val}, ptr {ptr}"));
                }
                if let Place::Local(l) = p {
                    self.set_flag(*l, true);
                }
                self.unit()
            }
            K::CompoundAssign(op, p, v) => {
                let val = self.expr(v);
                let ptr = self.thin(p);
                let ty = self.place_ty_ctx(p);
                let lt = self.llty(&ty);
                let cur = self.fresh();
                self.ins(&format!("{cur} = load {lt}, ptr {ptr}"));
                let r = self.arith(*op, &cur, &val, &ty, &v.ty, false);
                self.ins(&format!("store {lt} {r}, ptr {ptr}"));
                self.unit()
            }
            K::Block(b) => self.block(b, &e.ty, e.span, None),
            K::If(c, t, els) => self.if_expr(c, t, els.as_deref(), &e.ty, None),
            K::Loop(body, id) => self.loop_expr(body, *id, &e.ty, None),
            K::Break(id, v) => {
                let lp = self.loops.iter().rev().find(|l| l.id == *id).expect("loop");
                let (exit, depth, slot) = (lp.exit.clone(), lp.depth, lp.slot.clone());
                if let Some(v) = v {
                    match slot {
                        Some(s) => self.expr_into(v, &s),
                        None => {
                            self.expr(v);
                        }
                    }
                }
                if !self.terminated {
                    self.exit_scopes(depth);
                    self.br(&exit);
                }
                "poison".into()
            }
            K::Continue(id) => {
                let lp = self.loops.iter().rev().find(|l| l.id == *id).expect("loop");
                let (head, depth) = (lp.head.clone(), lp.depth);
                self.exit_scopes(depth);
                self.br(&head);
                "poison".into()
            }
            K::Suspend(k, pending) => {
                // `Pending` of this function's own `Poll<T>` (an async block's
                // `T` is only known after its body is checked)
                let rt = self.func.unwrap().ret.clone();
                let pv = crate::xir::Expr {
                    kind: pending.kind.clone(),
                    ty: rt.clone(),
                    span: pending.span,
                };
                let v = self.eval_ret(&pv);
                self.ins(&format!("store i32 {k}, ptr %frame.state"));
                self.emit_ret(v);
                self.start(&format!("resume{k}"));
                self.unit()
            }
            K::Return(v) => {
                let val = v.as_ref().and_then(|v| self.eval_ret(v));
                if self.terminated {
                    return "poison".into();
                }
                self.exit_scopes(0);
                if self.func.unwrap().async_frame.is_some() {
                    self.ins("store i32 -1, ptr %frame.state");
                }
                self.emit_ret(val);
                "poison".into()
            }
            K::Match(p, arms) => self.match_expr(p, arms, &e.ty, None),
            K::Is(p, pat) => {
                let ty = self.place_ty_ctx(p);
                let ptr = self.thin(p);
                let slot = self.alloca("i1");
                self.ins(&format!("store i1 false, ptr {slot}"));
                let end = self.new_label("isend");
                self.pat_test(pat, &ptr, &ty, &end);
                self.ins(&format!("store i1 true, ptr {slot}"));
                self.br(&end);
                self.start(&end);
                let r = self.fresh();
                self.ins(&format!("{r} = load i1, ptr {slot}"));
                r
            }
            K::Drop(p) => {
                if let Place::Local(l) = p {
                    self.drop_local(*l);
                }
                self.unit()
            }
        }
    }

    /// The callee of a direct call: its symbol, the full function type for
    /// a variadic extern, and whether it uses the C calling convention.
    fn callee(&self, name: &str) -> (String, Option<String>, bool) {
        let ext = self.is_extern_name(name);
        let callee = if ext { format!("@{name}") } else { quote(name) };
        (
            callee,
            self.extern_sig(name),
            ext || self.exports.contains(name),
        )
    }

    /// A call. Xero functions take memory values as pointers to copies the
    /// callee owns and return them through a leading out pointer (`dst`);
    /// C functions (`c_abi`) get and return them by value.
    fn call(
        &mut self,
        callee: &str,
        sig: Option<String>,
        args: &[Expr],
        ret: &Ty,
        c_abi: bool,
        dst: Option<&str>,
    ) -> String {
        let sret = !c_abi && self.is_mem(ret);
        let mut vals = Vec::new();
        if sret {
            let d = dst.expect("memory value without a destination");
            vals.push(format!("ptr {d}"));
        }
        // argument temporaries die when the call returns
        let mut temps = Vec::new();
        for (k, a) in args.iter().enumerate() {
            if !c_abi && self.is_mem(&a.ty) {
                // a local moved into the call is handed over as it is,
                // unless a later argument could still touch its memory
                if let K::Use(Place::Local(l), UseKind::Move) = &a.kind {
                    if !args[k + 1..].iter().any(|b| mentions_local(b, *l)) {
                        self.set_flag(*l, false);
                        vals.push(format!("ptr {}", self.local_ptr(*l)));
                        continue;
                    }
                }
                let t = self.temp(&a.ty);
                let size = self.layout(&a.ty).0;
                self.lifetime("start", &t, size);
                self.expr_into(a, &t);
                vals.push(format!("ptr {t}"));
                temps.push((t, size));
                continue;
            }
            let v = self.expr(a);
            if !self.is_mem(&a.ty) {
                vals.push(format!("{} {}", self.llty(&a.ty), v));
            } else if c_abi {
                let lt = self.llty(&a.ty);
                let r = self.fresh();
                self.ins(&format!("{r} = load {lt}, ptr {v}"));
                vals.push(format!("{lt} {r}"));
            } else {
                vals.push(format!("ptr {v}"));
            }
        }
        let vals = vals.join(", ");
        if sret {
            self.ins(&format!("call void {callee}({vals})"));
            for (t, size) in temps {
                self.lifetime("end", &t, size);
            }
            return String::new();
        }
        let rt = self.ret_llty(ret);
        let call_ty = sig.unwrap_or_else(|| rt.clone());
        if rt == "void" {
            self.ins(&format!("call {call_ty} {callee}({vals})"));
            for (t, size) in temps {
                self.lifetime("end", &t, size);
            }
            if ret.is_never() {
                self.term("unreachable");
                return "poison".into();
            }
            return self.unit();
        }
        let r = self.fresh();
        self.ins(&format!("{r} = call {call_ty} {callee}({vals})"));
        for (t, size) in temps {
            self.lifetime("end", &t, size);
        }
        if let Some(d) = dst {
            // a memory value from a C function
            self.ins(&format!("store {rt} {r}, ptr {d}"));
        }
        r
    }

    /// The value of an `if` is stored in a slot by each branch: a new one,
    /// or `dst` for a memory value.
    fn if_expr(
        &mut self,
        c: &Expr,
        t: &Expr,
        els: Option<&Expr>,
        ty: &Ty,
        dst: Option<&str>,
    ) -> String {
        let cv = self.expr(c);
        let then_l = self.new_label("then");
        let else_l = self.new_label("else");
        let end_l = self.new_label("endif");
        let has_val = !(ty.is_unit() || ty.is_never());
        let slot = match dst {
            Some(d) => Some(d.to_string()),
            None if has_val => Some(self.temp(ty)),
            None => None,
        };
        self.term(&format!("br i1 {cv}, label %{then_l}, label %{else_l}"));
        self.start(&then_l);
        match &slot {
            Some(s) => self.expr_into(t, s),
            None => {
                self.expr(t);
            }
        }
        if !self.terminated {
            self.br(&end_l);
        }
        self.start(&else_l);
        if let Some(x) = els {
            match &slot {
                Some(s) => self.expr_into(x, s),
                None => {
                    self.expr(x);
                }
            }
        }
        if !self.terminated {
            self.br(&end_l);
        }
        self.start(&end_l);
        match slot {
            Some(_) if dst.is_some() => String::new(),
            Some(s) => {
                let r = self.fresh();
                let lt = self.llty(ty);
                self.ins(&format!("{r} = load {lt}, ptr {s}"));
                r
            }
            None => self.unit(),
        }
    }

    /// A `loop`; `break` stores its value in a slot (`dst` for a memory value).
    fn loop_expr(&mut self, body: &Expr, id: u32, ty: &Ty, dst: Option<&str>) -> String {
        let head = self.new_label("loop");
        let exit = self.new_label("endloop");
        let has_val = !(ty.is_unit() || ty.is_never());
        let slot = match dst {
            Some(d) => Some(d.to_string()),
            None if has_val => Some(self.temp(ty)),
            None => None,
        };
        self.loops.push(LoopCg {
            id,
            head: head.clone(),
            exit: exit.clone(),
            depth: self.scopes.len(),
            slot: slot.clone(),
        });
        self.start(&head);
        self.expr(body);
        if !self.terminated {
            self.br(&head);
        }
        self.loops.pop();
        let _ = writeln!(self.body, "{exit}:");
        self.terminated = false;
        if ty.is_never() {
            self.term("unreachable");
            return "poison".into();
        }
        match slot {
            Some(_) if dst.is_some() => String::new(),
            Some(s) => {
                let r = self.fresh();
                let lt = self.llty(ty);
                self.ins(&format!("{r} = load {lt}, ptr {s}"));
                r
            }
            None => self.unit(),
        }
    }

    fn is_extern_name(&self, name: &str) -> bool {
        self.externs.contains_key(name)
    }

    /// For variadic externs the call needs the full function type.
    fn extern_sig(&self, name: &str) -> Option<String> {
        let (params, ret, variadic) = self.externs.get(name)?;
        if !*variadic {
            return None;
        }
        let ps: Vec<String> = params.iter().map(|t| self.llty(t)).collect();
        let mut s = ps.join(", ");
        if !s.is_empty() {
            s.push_str(", ");
        }
        s.push_str("...");
        Some(format!("{} ({})", self.ret_llty(ret), s))
    }

    fn string(&mut self, s: &[u8]) -> String {
        if let Some(g) = self.strings.get(s) {
            return g.clone();
        }
        let name = format!("@.str.{}", self.strings.len());
        let mut lit = String::new();
        for &b in s {
            if (0x20..0x7f).contains(&b) && b != b'"' && b != b'\\' {
                lit.push(b as char);
            } else {
                let _ = write!(lit, "\\{b:02X}");
            }
        }
        // a hidden NUL terminator makes every literal a valid C string too
        let _ = writeln!(
            self.globals,
            "{name} = private unnamed_addr constant [{} x i8] c\"{}\\00\"",
            s.len() + 1,
            lit
        );
        self.strings.insert(s.to_vec(), name.clone());
        name
    }

    /// Debug locations: the next instructions belong to `span`.
    fn at(&mut self, span: crate::diag::Span) {
        if let Some(d) = self.dbg.as_mut() {
            if span.hi > 0 {
                d.span = span;
            }
        }
    }

    /// A block; with `dst`, its value is stored there.
    fn block(
        &mut self,
        b: &xir::Block,
        ty: &Ty,
        span: crate::diag::Span,
        dst: Option<&str>,
    ) -> String {
        self.scopes.push(b.scope.clone());
        let key = b as *const xir::Block as usize;
        let saved_scope = self.dbg.as_ref().map(|d| d.scope);
        if let (Some(d), Some(&sc)) = (self.dbg.as_mut(), self.dbg_blocks.get(&key)) {
            d.scope = Some(sc);
        }
        for (i, s) in b.stmts.iter().enumerate() {
            if let (Some(d), Some(&sc)) = (self.dbg.as_mut(), self.dbg_splits.get(&(key, i))) {
                d.scope = Some(sc);
            }
            // a statement's instructions (the store of a `let` too) are on its line
            match s {
                Stmt::Let(_, v) | Stmt::LetPat(_, v) | Stmt::Expr(v) => self.at(v.span),
            }
            match s {
                Stmt::Let(l, v) => {
                    // the new local is not visible to `v`: build the value there
                    let p = self.local_ptr(*l);
                    self.expr_into(v, &p);
                    if !self.terminated {
                        self.set_flag(*l, true);
                    }
                }
                Stmt::LetPat(pat, v) => {
                    let tmp = self.temp(&v.ty);
                    self.expr_into(v, &tmp);
                    if !self.terminated {
                        let vt = v.ty.clone();
                        self.pat_bind(pat, &tmp, &vt);
                        self.drop_unbound(pat, &tmp, &vt);
                    }
                }
                Stmt::Expr(x) => {
                    let v = self.expr(x);
                    if !self.terminated
                        && self.needs_drop(&x.ty)
                        && !matches!(x.kind, K::Use(_, UseKind::Copy))
                    {
                        let t = x.ty.clone();
                        let tmp = if self.is_mem(&t) {
                            v
                        } else {
                            let lt = self.llty(&t);
                            let tmp = self.alloca(&lt);
                            self.ins(&format!("store {lt} {v}, ptr {tmp}"));
                            tmp
                        };
                        self.drop_at(&tmp, &t);
                    }
                }
            }
        }
        let v = match (&b.tail, dst) {
            (Some(t), Some(d)) => {
                self.at(t.span);
                self.expr_into(t, d);
                String::new()
            }
            (Some(t), None) => {
                self.at(t.span);
                self.expr(t)
            }
            (None, _) => self.unit(),
        };
        let _ = ty;
        if !self.terminated {
            // values destroyed at the closing brace
            if span.hi > 0 {
                self.at(crate::diag::Span::new(
                    span.file,
                    span.hi.saturating_sub(1),
                    span.hi,
                ));
            }
            let depth = self.scopes.len() - 1;
            self.exit_scopes(depth);
        }
        self.scopes.pop();
        if let (Some(d), Some(s)) = (self.dbg.as_mut(), saved_scope) {
            d.scope = s;
        }
        v
    }

    // --------------------------------------------------------- operators

    fn binary(&mut self, op: BinOp, a: &Expr, b: &Expr, ty: &Ty) -> String {
        if matches!(op, BinOp::And | BinOp::Or) {
            let slot = self.alloca("i1");
            let l = self.expr(a);
            self.ins(&format!("store i1 {l}, ptr {slot}"));
            let rhs = self.new_label("rhs");
            let end = self.new_label("sc");
            if op == BinOp::And {
                self.term(&format!("br i1 {l}, label %{rhs}, label %{end}"));
            } else {
                self.term(&format!("br i1 {l}, label %{end}, label %{rhs}"));
            }
            self.start(&rhs);
            let r = self.expr(b);
            if !self.terminated {
                self.ins(&format!("store i1 {r}, ptr {slot}"));
            }
            self.start(&end);
            let res = self.fresh();
            self.ins(&format!("{res} = load i1, ptr {slot}"));
            return res;
        }
        let l = self.expr(a);
        let r = self.expr(b);
        if op.is_comparison() {
            return self.compare(op, &l, &r, &a.ty);
        }
        self.arith(
            op,
            &l,
            &r,
            ty,
            &b.ty,
            matches!(b.kind, K::Int(n) if n != 0 && n != -1),
        )
    }

    fn compare(&mut self, op: BinOp, l: &str, r: &str, ty: &Ty) -> String {
        let res = self.fresh();
        match ty {
            Ty::Float(_) => {
                let pred = match op {
                    BinOp::Eq => "oeq",
                    BinOp::Ne => "une",
                    BinOp::Lt => "olt",
                    BinOp::Le => "ole",
                    BinOp::Gt => "ogt",
                    _ => "oge",
                };
                let t = self.llty(ty);
                self.ins(&format!("{res} = fcmp {pred} {t} {l}, {r}"));
            }
            Ty::Adt(..) => {
                // fieldless enums: compare tags
                let lt = self.llty(ty);
                let tt = self.tag_ty(ty);
                let a = self.fresh();
                self.ins(&format!("{a} = extractvalue {lt} {l}, 0"));
                let b = self.fresh();
                self.ins(&format!("{b} = extractvalue {lt} {r}, 0"));
                let pred = if op == BinOp::Eq { "eq" } else { "ne" };
                self.ins(&format!("{res} = icmp {pred} {tt} {a}, {b}"));
            }
            _ => {
                let signed = matches!(ty, Ty::Int(it) if it.signed());
                let pred = match op {
                    BinOp::Eq => "eq",
                    BinOp::Ne => "ne",
                    BinOp::Lt => {
                        if signed {
                            "slt"
                        } else {
                            "ult"
                        }
                    }
                    BinOp::Le => {
                        if signed {
                            "sle"
                        } else {
                            "ule"
                        }
                    }
                    BinOp::Gt => {
                        if signed {
                            "sgt"
                        } else {
                            "ugt"
                        }
                    }
                    _ => {
                        if signed {
                            "sge"
                        } else {
                            "uge"
                        }
                    }
                };
                let t = self.llty(ty);
                self.ins(&format!("{res} = icmp {pred} {t} {l}, {r}"));
            }
        }
        res
    }

    /// Integer arithmetic wraps (two's complement); division by zero and
    /// `MIN / -1` trap; shift amounts are masked to the bit width.
    fn arith(
        &mut self,
        op: BinOp,
        l: &str,
        r: &str,
        ty: &Ty,
        rty: &Ty,
        divisor_safe: bool,
    ) -> String {
        let t = self.llty(ty);
        let res = self.fresh();
        match ty {
            Ty::Float(_) => {
                let ins = match op {
                    BinOp::Add => "fadd",
                    BinOp::Sub => "fsub",
                    BinOp::Mul => "fmul",
                    BinOp::Div => "fdiv",
                    _ => "frem",
                };
                self.ins(&format!("{res} = {ins} {t} {l}, {r}"));
            }
            Ty::Ptr(inner) => {
                let us = self.usize_ty();
                let rt = self.llty(rty);
                let off = if rt != us {
                    let c = self.fresh();
                    let signed = matches!(rty, Ty::Int(it) if it.signed());
                    let (rb, ub) = (rty_bits(rty, self.ptr_bits), self.ptr_bits);
                    let ins = if rb > ub {
                        "trunc"
                    } else if signed {
                        "sext"
                    } else {
                        "zext"
                    };
                    self.ins(&format!("{c} = {ins} {rt} {r} to {us}"));
                    c
                } else {
                    r.to_string()
                };
                let off = if op == BinOp::Sub {
                    let n = self.fresh();
                    self.ins(&format!("{n} = sub {us} 0, {off}"));
                    n
                } else {
                    off
                };
                let et =
                    if inner.is_unsized() || matches!(**inner, Ty::Tuple(ref v) if v.is_empty()) {
                        "i8".to_string()
                    } else {
                        self.llty(inner)
                    };
                self.ins(&format!("{res} = getelementptr {et}, ptr {l}, {us} {off}"));
            }
            Ty::Bool => {
                let ins = match op {
                    BinOp::BitAnd => "and",
                    BinOp::BitOr => "or",
                    _ => "xor",
                };
                self.ins(&format!("{res} = {ins} i1 {l}, {r}"));
            }
            Ty::Int(it) => {
                let signed = it.signed();
                let bits = it.bits(self.ptr_bits);
                match op {
                    BinOp::Shl | BinOp::Shr => {
                        let rt = self.llty(rty);
                        let rb = rty_bits(rty, self.ptr_bits);
                        let amt = if rb != bits {
                            let c = self.fresh();
                            let ins = if rb > bits { "trunc" } else { "zext" };
                            self.ins(&format!("{c} = {ins} {rt} {r} to {t}"));
                            c
                        } else {
                            r.to_string()
                        };
                        let m = self.fresh();
                        self.ins(&format!("{m} = and {t} {amt}, {}", bits - 1));
                        let ins = match (op, signed) {
                            (BinOp::Shl, _) => "shl",
                            (_, true) => "ashr",
                            _ => "lshr",
                        };
                        self.ins(&format!("{res} = {ins} {t} {l}, {m}"));
                    }
                    BinOp::Div | BinOp::Rem => {
                        if !divisor_safe {
                            let nz = self.fresh();
                            self.ins(&format!("{nz} = icmp ne {t} {r}, 0"));
                            self.check_msg(&nz, "division by zero");
                            if signed {
                                let min = -(1i128 << (bits - 1));
                                let a = self.fresh();
                                self.ins(&format!("{a} = icmp ne {t} {l}, {min}"));
                                let b = self.fresh();
                                self.ins(&format!("{b} = icmp ne {t} {r}, -1"));
                                let c = self.fresh();
                                self.ins(&format!("{c} = or i1 {a}, {b}"));
                                self.check_msg(&c, "division overflow");
                            }
                        }
                        let ins = match (op, signed) {
                            (BinOp::Div, true) => "sdiv",
                            (BinOp::Div, false) => "udiv",
                            (_, true) => "srem",
                            _ => "urem",
                        };
                        self.ins(&format!("{res} = {ins} {t} {l}, {r}"));
                    }
                    BinOp::Add | BinOp::Sub | BinOp::Mul
                        if self.func.is_some_and(|f| f.overflow_checks) =>
                    {
                        let (name, verb) = match op {
                            BinOp::Add => ("add", "add"),
                            BinOp::Sub => ("sub", "subtract"),
                            _ => ("mul", "multiply"),
                        };
                        let pair = self.with_overflow(name, signed, l, r, ty);
                        let o = self.fresh();
                        self.ins(&format!("{o} = extractvalue {{ {t}, i1 }} {pair}, 1"));
                        let ok = self.fresh();
                        self.ins(&format!("{ok} = xor i1 {o}, true"));
                        self.check_msg(&ok, &format!("attempt to {verb} with overflow"));
                        self.ins(&format!("{res} = extractvalue {{ {t}, i1 }} {pair}, 0"));
                    }
                    _ => {
                        let ins = match op {
                            BinOp::Add => "add",
                            BinOp::Sub => "sub",
                            BinOp::Mul => "mul",
                            BinOp::BitAnd => "and",
                            BinOp::BitOr => "or",
                            _ => "xor",
                        };
                        self.ins(&format!("{res} = {ins} {t} {l}, {r}"));
                    }
                }
            }
            _ => unreachable!("arith on {:?}", ty),
        }
        res
    }

    /// `{ iN result, i1 overflowed }` from `llvm.*.with.overflow`.
    fn with_overflow(&mut self, op: &str, signed: bool, a: &str, b: &str, ty: &Ty) -> String {
        let t = self.llty(ty);
        let name = format!(
            "llvm.{}{op}.with.overflow.{t}",
            if signed { "s" } else { "u" }
        );
        self.intrinsics.insert(format!(
            "declare {{ {t}, i1 }} @{name}({t}, {t}) nounwind readnone"
        ));
        let r = self.fresh();
        self.ins(&format!(
            "{r} = call {{ {t}, i1 }} @{name}({t} {a}, {t} {b})"
        ));
        r
    }

    fn cast(&mut self, a: &Expr, to: &Ty) -> String {
        let v = self.expr(a);
        let from = a.ty.clone();
        if from == *to {
            return v;
        }
        let ft = self.llty(&from);
        let tt = self.llty(to);
        let r = self.fresh();
        match (&from, to) {
            (Ty::Int(fi), Ty::Int(ti)) => {
                let (fb, tb) = (fi.bits(self.ptr_bits), ti.bits(self.ptr_bits));
                if fb == tb {
                    return v;
                }
                let ins = if fb > tb {
                    "trunc"
                } else if fi.signed() {
                    "sext"
                } else {
                    "zext"
                };
                self.ins(&format!("{r} = {ins} {ft} {v} to {tt}"));
            }
            (Ty::Bool, Ty::Int(_)) => self.ins(&format!("{r} = zext i1 {v} to {tt}")),
            (Ty::Int(fi), Ty::Float(_)) => {
                let ins = if fi.signed() { "sitofp" } else { "uitofp" };
                self.ins(&format!("{r} = {ins} {ft} {v} to {tt}"));
            }
            (Ty::Float(_), Ty::Int(ti)) => {
                let name = format!(
                    "llvm.fpto{}i.sat.{}.{}",
                    if ti.signed() { "s" } else { "u" },
                    tt,
                    if ft == "float" { "f32" } else { "f64" }
                );
                self.intrinsics
                    .insert(format!("declare {tt} @{name}({ft}) nounwind readnone"));
                self.ins(&format!("{r} = call {tt} @{name}({ft} {v})"));
            }
            (Ty::Float(FloatTy::F32), Ty::Float(FloatTy::F64)) => {
                self.ins(&format!("{r} = fpext float {v} to double"))
            }
            (Ty::Float(FloatTy::F64), Ty::Float(FloatTy::F32)) => {
                self.ins(&format!("{r} = fptrunc double {v} to float"))
            }
            (Ty::Ptr(_) | Ty::Ref(..), Ty::Ptr(inner)) => {
                // a fat pointer cast to a thin one keeps its address
                if from.is_fat_ref() || matches!(&from, Ty::Ptr(i) if i.is_unsized()) {
                    if !inner.is_unsized() {
                        let r = self.fresh();
                        self.ins(&format!("{r} = extractvalue {ft} {v}, 0"));
                        return r;
                    }
                }
                return v;
            }
            (Ty::Ptr(_), Ty::Int(_)) => self.ins(&format!("{r} = ptrtoint ptr {v} to {tt}")),
            (Ty::Int(_), Ty::Ptr(_)) => self.ins(&format!("{r} = inttoptr {ft} {v} to ptr")),
            (Ty::Adt(..), Ty::Int(ti)) => {
                let tag_ty = self.tag_ty(&from);
                let t = self.fresh();
                self.ins(&format!("{t} = extractvalue {ft} {v}, 0"));
                let tb: u32 = tag_ty[1..].parse().unwrap();
                let bits = ti.bits(self.ptr_bits);
                if tb == bits {
                    return t;
                }
                let ins = if tb > bits { "trunc" } else { "sext" };
                self.ins(&format!("{r} = {ins} {tag_ty} {t} to {tt}"));
            }
            _ => return v,
        }
        r
    }

    fn intrinsic(&mut self, i: &Intrinsic, args: &[Expr], ty: &Ty) -> String {
        match i {
            Intrinsic::Overflowing(op) => {
                let a = self.expr(&args[0]);
                let b = self.expr(&args[1]);
                let signed = matches!(&args[0].ty, Ty::Int(it) if it.signed());
                self.with_overflow(op, signed, &a, &b, &args[0].ty)
            }
            Intrinsic::SizeOf(t) => self.layout(t).0.to_string(),
            Intrinsic::AlignOf(t) => self.layout(t).1.to_string(),
            Intrinsic::Trap => {
                self.trap();
                "poison".into()
            }
            Intrinsic::Asm(s) => {
                let esc = s
                    .replace('\\', "\\5C")
                    .replace('"', "\\22")
                    .replace('\n', "\\0A");
                self.ins(&format!(
                    "call void asm sideeffect \"{esc}\", \"~{{memory}}\"()"
                ));
                self.unit()
            }
            Intrinsic::MakeFat => {
                let p = self.expr(&args[0]);
                let n = self.expr(&args[1]);
                let lt = self.llty(ty);
                let us = self.usize_ty();
                let r1 = self.fresh();
                self.ins(&format!("{r1} = insertvalue {lt} poison, ptr {p}, 0"));
                let r2 = self.fresh();
                self.ins(&format!("{r2} = insertvalue {lt} {r1}, {us} {n}, 1"));
                r2
            }
            Intrinsic::Len => {
                let v = self.expr(&args[0]);
                if let Ty::Ref(inner, _) = &args[0].ty {
                    if let Ty::Array(_, n) = &**inner {
                        return n.to_string();
                    }
                }
                let lt = self.llty(&args[0].ty);
                let r = self.fresh();
                self.ins(&format!("{r} = extractvalue {lt} {v}, 1"));
                r
            }
            Intrinsic::PtrRead | Intrinsic::VolatileLoad => {
                let p = self.expr(&args[0]);
                let lt = self.llty(ty);
                let r = self.fresh();
                let vol = if matches!(i, Intrinsic::VolatileLoad) {
                    "volatile "
                } else {
                    ""
                };
                self.ins(&format!("{r} = load {vol}{lt}, ptr {p}"));
                r
            }
            Intrinsic::PtrWrite | Intrinsic::VolatileStore => {
                let p = self.expr(&args[0]);
                let v = self.expr(&args[1]);
                let volatile = matches!(i, Intrinsic::VolatileStore);
                if self.is_mem(&args[1].ty) {
                    let t = args[1].ty.clone();
                    self.memcpy(&p, &v, &t, volatile);
                    return self.unit();
                }
                let lt = self.llty(&args[1].ty);
                let vol = if volatile { "volatile " } else { "" };
                self.ins(&format!("store {vol}{lt} {v}, ptr {p}"));
                self.unit()
            }
            Intrinsic::Syscall => {
                let us = Ty::Int(IntTy::Usize);
                let mut vals: Vec<String> = args.iter().map(|a| self.cast(a, &us)).collect();
                let ut = self.usize_ty();
                let arch = self.triple.split('-').next().unwrap_or("");
                let (inst, regs, clobbers): (&str, &[&str], &str) = match arch {
                    "x86_64" => (
                        "syscall",
                        &["rax", "rdi", "rsi", "rdx", "r10", "r8", "r9"],
                        ",~{rcx},~{r11}",
                    ),
                    "aarch64" => ("svc #0", &["x8", "x0", "x1", "x2", "x3", "x4", "x5"], ""),
                    "riscv64" => (
                        "ecall",
                        &["x17", "x10", "x11", "x12", "x13", "x14", "x15"],
                        "",
                    ),
                    _ => {
                        self.trap();
                        return "poison".into();
                    }
                };
                while vals.len() < 7 {
                    vals.push("0".into());
                }
                let out = if arch == "x86_64" { "rax" } else { regs[1] };
                let mut cons = format!("={{{out}}}");
                for r in regs {
                    cons.push_str(&format!(",{{{r}}}"));
                }
                cons.push_str(clobbers);
                cons.push_str(",~{memory}");
                let ops: Vec<String> = vals.iter().map(|v| format!("{ut} {v}")).collect();
                let r = self.fresh();
                self.ins(&format!(
                    "{r} = call {ut} asm sideeffect \"{inst}\", \"{cons}\"({})",
                    ops.join(", ")
                ));
                r
            }
            Intrinsic::OsArgc | Intrinsic::OsArgv => {
                let (g, t) = if matches!(i, Intrinsic::OsArgc) {
                    ("@xero.argc", self.usize_ty())
                } else {
                    ("@xero.argv", "ptr".to_string())
                };
                let r = self.fresh();
                self.ins(&format!("{r} = load {t}, ptr {g}"));
                r
            }
            Intrinsic::Fence => {
                self.ins("fence seq_cst");
                self.unit()
            }
            Intrinsic::AtomicLoad
            | Intrinsic::AtomicStore
            | Intrinsic::AtomicRmw(_)
            | Intrinsic::AtomicCas => {
                let vals: Vec<String> = args.iter().map(|a| self.expr(a)).collect();
                let Ty::Ptr(elem) = &args[0].ty else {
                    unreachable!()
                };
                let lt = self.llty(elem);
                let align = self.layout(elem).0.max(1);
                let p = &vals[0];
                match i {
                    Intrinsic::AtomicLoad => {
                        let r = self.fresh();
                        self.ins(&format!(
                            "{r} = load atomic {lt}, ptr {p} seq_cst, align {align}"
                        ));
                        r
                    }
                    Intrinsic::AtomicStore => {
                        self.ins(&format!(
                            "store atomic {lt} {}, ptr {p} seq_cst, align {align}",
                            vals[1]
                        ));
                        self.unit()
                    }
                    Intrinsic::AtomicRmw(op) => {
                        let r = self.fresh();
                        self.ins(&format!(
                            "{r} = atomicrmw {op} ptr {p}, {lt} {} seq_cst",
                            vals[1]
                        ));
                        r
                    }
                    _ => {
                        let pair = self.fresh();
                        self.ins(&format!(
                            "{pair} = cmpxchg ptr {p}, {lt} {}, {lt} {} seq_cst seq_cst",
                            vals[1], vals[2]
                        ));
                        let r = self.fresh();
                        self.ins(&format!("{r} = extractvalue {{ {lt}, i1 }} {pair}, 0"));
                        r
                    }
                }
            }
            Intrinsic::DropInPlace(t) => {
                let p = self.expr(&args[0]);
                let t = t.clone();
                self.drop_at(&p, &t);
                self.unit()
            }
            Intrinsic::Forget => {
                self.expr(&args[0]);
                self.unit()
            }
            Intrinsic::Vtable(name) => {
                let us = self.usize_ty();
                format!("ptrtoint (ptr {} to {us})", quote(name))
            }
            Intrinsic::DynMethod(slot) => {
                let v = self.expr(&args[0]);
                let lt = self.llty(&args[0].ty);
                let us = self.usize_ty();
                let vi = self.fresh();
                self.ins(&format!("{vi} = extractvalue {lt} {v}, 1"));
                let vt = self.fresh();
                self.ins(&format!("{vt} = inttoptr {us} {vi} to ptr"));
                let sp = self.fresh();
                self.ins(&format!(
                    "{sp} = getelementptr inbounds ptr, ptr {vt}, i32 {}",
                    slot + 1
                ));
                let f = self.fresh();
                self.ins(&format!("{f} = load ptr, ptr {sp}"));
                f
            }
            Intrinsic::UnsizeBox(name) => {
                let v = self.expr(&args[0]);
                let st = self.llty(&args[0].ty);
                let dt = self.llty(ty);
                let us = self.usize_ty();
                let p = self.fresh();
                self.ins(&format!("{p} = extractvalue {st} {v}, 0"));
                let f1 = self.fresh();
                self.ins(&format!(
                    "{f1} = insertvalue {{ ptr, {us} }} poison, ptr {p}, 0"
                ));
                let f2 = self.fresh();
                self.ins(&format!(
                    "{f2} = insertvalue {{ ptr, {us} }} {f1}, {us} ptrtoint (ptr {} to {us}), 1",
                    quote(name)
                ));
                let r = self.fresh();
                self.ins(&format!(
                    "{r} = insertvalue {dt} poison, {{ ptr, {us} }} {f2}, 0"
                ));
                r
            }
            Intrinsic::Rebind => {
                let v = self.expr(&args[0]);
                self.expr(&args[1]);
                v
            }
            Intrinsic::MakeFrame(id) => {
                // state 0, the arguments in their locals, all other flags clear
                let vals: Vec<String> = args.iter().map(|a| self.expr(a)).collect();
                let ft = self.llty(ty);
                let mut cur = "zeroinitializer".to_string();
                if let Some(f) = self.frames.get(id).copied() {
                    for (k, (&p, v)) in f.params.iter().zip(&vals).enumerate() {
                        let lt = self.llty(&args[k].ty);
                        let r = self.fresh();
                        self.ins(&format!(
                            "{r} = insertvalue {ft} {cur}, {lt} {v}, {}",
                            p as usize + 1
                        ));
                        cur = r;
                        if let Some(fi) = self.frame_flag_index(*id, p as usize) {
                            let r = self.fresh();
                            self.ins(&format!("{r} = insertvalue {ft} {cur}, i1 true, {fi}"));
                            cur = r;
                        }
                    }
                }
                cur
            }
            Intrinsic::DataPtr => {
                let v = self.expr(&args[0]);
                let lt = self.llty(&args[0].ty);
                let r = self.fresh();
                self.ins(&format!("{r} = extractvalue {lt} {v}, 0"));
                r
            }
        }
    }

    // ---------------------------------------------------------- patterns

    /// A `match`; each arm stores its value in a slot (`dst` for a memory value).
    fn match_expr(&mut self, p: &Place, arms: &[xir::Arm], ty: &Ty, dst: Option<&str>) -> String {
        let sty = self.place_ty_ctx(p);
        let ptr = self.thin(p);
        let has_val = !(ty.is_unit() || ty.is_never());
        let slot = match dst {
            Some(d) => Some(d.to_string()),
            None if has_val => Some(self.temp(ty)),
            None => None,
        };
        let end = self.new_label("endmatch");
        for arm in arms {
            let next = self.new_label("arm");
            self.pat_test(&arm.pat, &ptr, &sty, &next);
            let moves = self.pat_moves(&arm.pat);
            self.pat_bind(&arm.pat, &ptr, &sty);
            if moves {
                // the scrutinee is consumed by this arm
                if let Place::Local(l) = p {
                    self.set_flag(*l, false);
                }
                self.drop_unbound(&arm.pat, &ptr, &sty);
            }
            if let Some(g) = &arm.guard {
                let gv = self.expr(g);
                let body = self.new_label("guarded");
                self.term(&format!("br i1 {gv}, label %{body}, label %{next}"));
                self.start(&body);
            }
            match &slot {
                Some(s) => self.expr_into(&arm.body, s),
                None => {
                    self.expr(&arm.body);
                }
            }
            if !self.terminated {
                self.br(&end);
            }
            self.start(&next);
        }
        self.term("unreachable");
        let _ = writeln!(self.body, "{end}:");
        self.terminated = false;
        if ty.is_never() {
            self.term("unreachable");
            return "poison".into();
        }
        match slot {
            Some(_) if dst.is_some() => String::new(),
            Some(s) => {
                let r = self.fresh();
                let lt = self.llty(ty);
                self.ins(&format!("{r} = load {lt}, ptr {s}"));
                r
            }
            None => self.unit(),
        }
    }

    fn pat_moves(&self, p: &Pat) -> bool {
        match p {
            Pat::Bind(id, BindMode::Value) => !self.ck.is_copy(&self.local_ty(*id)),
            Pat::Tuple(ps) | Pat::Variant(_, ps) | Pat::Or(ps) => {
                ps.iter().any(|p| self.pat_moves(p))
            }
            _ => false,
        }
    }

    /// Emit tests; falls through on match, branches to `fail` otherwise.
    fn pat_test(&mut self, pat: &Pat, ptr: &str, ty: &Ty, fail: &str) {
        match pat {
            Pat::Wild | Pat::Bind(..) => {}
            Pat::Int(v) => {
                let t = self.llty(ty);
                let x = self.fresh();
                self.ins(&format!("{x} = load {t}, ptr {ptr}"));
                let c = self.fresh();
                self.ins(&format!("{c} = icmp eq {t} {x}, {v}"));
                self.cond_br(&c, fail);
            }
            Pat::Bool(b) => {
                let x = self.fresh();
                self.ins(&format!("{x} = load i1, ptr {ptr}"));
                let c = self.fresh();
                self.ins(&format!("{c} = icmp eq i1 {x}, {b}"));
                self.cond_br(&c, fail);
            }
            Pat::Range(lo, hi) => {
                let t = self.llty(ty);
                let signed = matches!(ty, Ty::Int(it) if it.signed());
                let x = self.fresh();
                self.ins(&format!("{x} = load {t}, ptr {ptr}"));
                let a = self.fresh();
                self.ins(&format!(
                    "{a} = icmp {} {t} {x}, {lo}",
                    if signed { "sge" } else { "uge" }
                ));
                let b = self.fresh();
                self.ins(&format!(
                    "{b} = icmp {} {t} {x}, {hi}",
                    if signed { "sle" } else { "ule" }
                ));
                let c = self.fresh();
                self.ins(&format!("{c} = and i1 {a}, {b}"));
                self.cond_br(&c, fail);
            }
            Pat::Tuple(ps) => {
                let Ty::Tuple(ts) = ty else { unreachable!() };
                let lt = self.llty(ty);
                for (i, (p, t)) in ps.iter().zip(ts).enumerate() {
                    if matches!(p, Pat::Wild | Pat::Bind(..)) {
                        continue;
                    }
                    let fp = self.fresh();
                    self.ins(&format!(
                        "{fp} = getelementptr inbounds {lt}, ptr {ptr}, i32 0, i32 {i}"
                    ));
                    self.pat_test(p, &fp, t, fail);
                }
            }
            Pat::Variant(idx, ps) => {
                let Ty::Adt(id, args) = ty else {
                    unreachable!()
                };
                let a = &self.ck.adts[*id as usize];
                let lt = self.llty(ty);
                if a.is_enum() {
                    let disc = a.discriminants[*idx as usize];
                    let tag_ty = self.tag_ty(ty);
                    let tag = self.load_tag(ty, ptr);
                    let c = self.fresh();
                    self.ins(&format!("{c} = icmp eq {tag_ty} {tag}, {disc}"));
                    self.cond_br(&c, fail);
                    if ps.iter().any(|p| !matches!(p, Pat::Wild | Pat::Bind(..))) {
                        let fields = self.ck.enum_variants(*id, args)[*idx as usize].clone();
                        let vty = self.struct_llty(&fields);
                        let pp = self.payload_ptr(ty, ptr);
                        for (i, (p, t)) in ps.iter().zip(&fields).enumerate() {
                            if matches!(p, Pat::Wild | Pat::Bind(..)) {
                                continue;
                            }
                            let fp = self.fresh();
                            self.ins(&format!(
                                "{fp} = getelementptr inbounds {vty}, ptr {pp}, i32 0, i32 {i}"
                            ));
                            self.pat_test(p, &fp, t, fail);
                        }
                    }
                } else {
                    let fields = self.ck.struct_fields(*id, args);
                    for (i, (p, t)) in ps.iter().zip(&fields).enumerate() {
                        if matches!(p, Pat::Wild | Pat::Bind(..)) {
                            continue;
                        }
                        let fp = self.fresh();
                        self.ins(&format!(
                            "{fp} = getelementptr inbounds {lt}, ptr {ptr}, i32 0, i32 {i}"
                        ));
                        self.pat_test(p, &fp, t, fail);
                    }
                }
            }
            Pat::Or(alts) => {
                let ok = self.new_label("or_ok");
                for (i, alt) in alts.iter().enumerate() {
                    let next = if i + 1 == alts.len() {
                        fail.to_string()
                    } else {
                        self.new_label("or_next")
                    };
                    self.pat_test(alt, ptr, ty, &next);
                    self.br(&ok);
                    if i + 1 != alts.len() {
                        self.start(&next);
                    }
                }
                self.start(&ok);
            }
            Pat::Deref(inner) => {
                let Ty::Ref(t, _) = ty else { unreachable!() };
                let p2 = self.fresh();
                self.ins(&format!("{p2} = load ptr, ptr {ptr}"));
                self.pat_test(inner, &p2, t, fail);
            }
        }
    }

    fn cond_br(&mut self, c: &str, fail: &str) {
        let ok = self.new_label("m");
        self.term(&format!("br i1 {c}, label %{ok}, label %{fail}"));
        self.start(&ok);
    }

    /// Bind pattern variables from the value at `ptr`.
    fn pat_bind(&mut self, pat: &Pat, ptr: &str, ty: &Ty) {
        match pat {
            Pat::Bind(l, BindMode::Value) => {
                let lp = self.local_ptr(*l);
                if self.is_mem(ty) {
                    self.memcpy(&lp, ptr, ty, false);
                } else {
                    let lt = self.llty(ty);
                    let v = self.fresh();
                    self.ins(&format!("{v} = load {lt}, ptr {ptr}"));
                    self.ins(&format!("store {lt} {v}, ptr {lp}"));
                }
                self.set_flag(*l, true);
            }
            Pat::Bind(l, BindMode::Ref(_)) => {
                let lp = self.local_ptr(*l);
                self.ins(&format!("store ptr {ptr}, ptr {lp}"));
            }
            Pat::Tuple(ps) => {
                let Ty::Tuple(ts) = ty else { unreachable!() };
                let lt = self.llty(ty);
                for (i, (p, t)) in ps.iter().zip(ts).enumerate() {
                    if !pat_has_binds(p) {
                        continue;
                    }
                    let fp = self.fresh();
                    self.ins(&format!(
                        "{fp} = getelementptr inbounds {lt}, ptr {ptr}, i32 0, i32 {i}"
                    ));
                    self.pat_bind(p, &fp, t);
                }
            }
            Pat::Variant(idx, ps) => {
                if !ps.iter().any(pat_has_binds) {
                    return;
                }
                let Ty::Adt(id, args) = ty else {
                    unreachable!()
                };
                let lt = self.llty(ty);
                let (base, fields, sty) = if self.ck.adts[*id as usize].is_enum() {
                    let fields = self.ck.enum_variants(*id, args)[*idx as usize].clone();
                    let pp = self.payload_ptr(ty, ptr);
                    let vty = self.struct_llty(&fields);
                    (pp, fields, vty)
                } else {
                    (ptr.to_string(), self.ck.struct_fields(*id, args), lt)
                };
                for (i, (p, t)) in ps.iter().zip(&fields).enumerate() {
                    if !pat_has_binds(p) {
                        continue;
                    }
                    let fp = self.fresh();
                    self.ins(&format!(
                        "{fp} = getelementptr inbounds {sty}, ptr {base}, i32 0, i32 {i}"
                    ));
                    self.pat_bind(p, &fp, t);
                }
            }
            Pat::Deref(inner) => {
                if !pat_has_binds(inner) {
                    return;
                }
                let Ty::Ref(t, _) = ty else { unreachable!() };
                let p2 = self.fresh();
                self.ins(&format!("{p2} = load ptr, ptr {ptr}"));
                self.pat_bind(inner, &p2, t);
            }
            Pat::Or(alts) => {
                if alts.iter().any(pat_has_binds) {
                    self.or_dispatch(alts, ptr, ty, |cg, alt| cg.pat_bind(alt, ptr, ty));
                }
            }
            _ => {}
        }
    }

    /// Run `f` for whichever alternative of an `|` pattern matches.
    fn or_dispatch(
        &mut self,
        alts: &[Pat],
        ptr: &str,
        ty: &Ty,
        mut f: impl FnMut(&mut Self, &Pat),
    ) {
        let done = self.new_label("or_done");
        for (i, alt) in alts.iter().enumerate() {
            if i + 1 < alts.len() {
                let next = self.new_label("or_alt");
                self.pat_test(alt, ptr, ty, &next);
                f(self, alt);
                self.br(&done);
                self.start(&next);
            } else {
                f(self, alt);
                self.br(&done);
            }
        }
        self.start(&done);
    }

    /// After a moving match/destructure, destroy the parts not bound by value.
    fn drop_unbound(&mut self, pat: &Pat, ptr: &str, ty: &Ty) {
        if !self.needs_drop(ty) {
            return;
        }
        match pat {
            Pat::Wild | Pat::Bind(_, BindMode::Ref(_)) => self.drop_at(ptr, ty),
            Pat::Bind(_, BindMode::Value) => {}
            Pat::Tuple(ps) => {
                let Ty::Tuple(ts) = ty else { return };
                let lt = self.llty(ty);
                for (i, (p, t)) in ps.iter().zip(ts).enumerate() {
                    if !self.needs_drop(t) {
                        continue;
                    }
                    let fp = self.fresh();
                    self.ins(&format!(
                        "{fp} = getelementptr inbounds {lt}, ptr {ptr}, i32 0, i32 {i}"
                    ));
                    self.drop_unbound(p, &fp, t);
                }
            }
            Pat::Variant(idx, ps) => {
                let Ty::Adt(id, args) = ty else { return };
                if self.ck.adts[*id as usize].drop_impl.is_some() {
                    return;
                }
                let lt = self.llty(ty);
                let (base, fields, sty) = if self.ck.adts[*id as usize].is_enum() {
                    let fields = self.ck.enum_variants(*id, args)[*idx as usize].clone();
                    let pp = self.payload_ptr(ty, ptr);
                    let vty = self.struct_llty(&fields);
                    (pp, fields, vty)
                } else {
                    (ptr.to_string(), self.ck.struct_fields(*id, args), lt)
                };
                for (i, (p, t)) in ps.iter().zip(&fields).enumerate() {
                    if !self.needs_drop(t) {
                        continue;
                    }
                    let fp = self.fresh();
                    self.ins(&format!(
                        "{fp} = getelementptr inbounds {sty}, ptr {base}, i32 0, i32 {i}"
                    ));
                    self.drop_unbound(p, &fp, t);
                }
            }
            Pat::Or(alts) => {
                if alts.iter().any(|a| self.pat_moves(a)) {
                    self.or_dispatch(alts, ptr, ty, |cg, alt| cg.drop_unbound(alt, ptr, ty));
                } else {
                    self.drop_at(ptr, ty);
                }
            }
            _ => {}
        }
    }

    // --------------------------------------------------------- constants

    fn const_val(&mut self, v: &ConstVal, ty: &Ty) -> String {
        match (v, ty) {
            (ConstVal::Int(n), Ty::Float(f)) => float_lit(*n as f64, *f),
            (ConstVal::Int(n), _) => n.to_string(),
            (ConstVal::Float(f), Ty::Float(ft)) => float_lit(*f, *ft),
            (ConstVal::Float(f), _) => float_lit(*f, FloatTy::F64),
            (ConstVal::Bool(b), _) => b.to_string(),
            (ConstVal::Str(s), _) => {
                let g = self.string(s);
                format!("{{ ptr {g}, {} {} }}", self.usize_ty(), s.len())
            }
            (ConstVal::Array(items), Ty::Array(et, _)) => {
                let et_l = self.llty(et);
                let parts: Vec<String> = items
                    .iter()
                    .map(|i| format!("{et_l} {}", self.const_val(i, et)))
                    .collect();
                format!("[{}]", parts.join(", "))
            }
            (ConstVal::Repeat(item, n), Ty::Array(et, _)) => {
                let iv = self.const_val(item, et);
                if *n == 0 || iv == "0" || iv == "false" || iv == "0x0000000000000000" {
                    return "zeroinitializer".into();
                }
                let et_l = self.llty(et);
                let parts: Vec<String> = (0..*n).map(|_| format!("{et_l} {iv}")).collect();
                format!("[{}]", parts.join(", "))
            }
            (ConstVal::Tuple(items), Ty::Tuple(ts)) => {
                if items.is_empty() {
                    return "zeroinitializer".into();
                }
                let parts: Vec<String> = items
                    .iter()
                    .zip(ts)
                    .map(|(i, t)| format!("{} {}", self.llty(t), self.const_val(i, t)))
                    .collect();
                format!("{{ {} }}", parts.join(", "))
            }
            _ => "zeroinitializer".into(),
        }
    }
}

fn rty_bits(t: &Ty, ptr_bits: u32) -> u32 {
    match t {
        Ty::Int(it) => it.bits(ptr_bits),
        _ => ptr_bits,
    }
}

/// `e` (evaluated after a value was taken from local `l`) may use `l`.
fn mentions_local(e: &Expr, l: LocalId) -> bool {
    fn root(p: &Place) -> Option<LocalId> {
        match p {
            Place::Local(l) => Some(*l),
            Place::Field(b, _) | Place::Index(b, _) | Place::Slice(b, ..) => root(b),
            Place::Static(..) | Place::Deref(_) => None,
        }
    }
    let here = match &e.kind {
        K::Use(p, _)
        | K::Borrow(p, _)
        | K::Drop(p)
        | K::Is(p, _)
        | K::Match(p, _)
        | K::Assign(p, _)
        | K::CompoundAssign(_, p, _) => root(p) == Some(l),
        _ => false,
    };
    let mut found = here;
    crate::check::xir_children(e, &mut |c| found = found || mentions_local(c, l));
    found
}

/// `e` is a constant whose bytes are all zero.
fn is_zero(e: &Expr) -> bool {
    match &e.kind {
        K::Int(0) | K::Bool(false) | K::Unit => true,
        K::Float(f) => f.to_bits() == 0,
        K::ArrayRepeat(x, _) => is_zero(x),
        K::Array(xs) | K::Tuple(xs) | K::Struct(xs) => xs.iter().all(is_zero),
        _ => false,
    }
}

fn pat_has_binds(p: &Pat) -> bool {
    match p {
        Pat::Bind(..) => true,
        Pat::Tuple(ps) | Pat::Variant(_, ps) | Pat::Or(ps) => ps.iter().any(pat_has_binds),
        Pat::Deref(inner) => pat_has_binds(inner),
        _ => false,
    }
}

/// The states of an async fn's suspension points.
fn collect_suspends(e: &crate::xir::Expr, out: &mut Vec<u32>) {
    if let crate::xir::ExprKind::Suspend(k, _) = &e.kind {
        out.push(*k);
    }
    crate::check::xir_children(e, &mut |c| collect_suspends(c, out));
}
