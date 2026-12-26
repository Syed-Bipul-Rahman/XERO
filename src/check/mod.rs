//! Semantic analysis: name resolution, type checking, monomorphization and
//! lowering of the AST to XIR.
//!
//! Generic functions are checked per instantiation (template style): every
//! instance is type-checked with concrete types, so the produced XIR is fully
//! monomorphic and all trait method calls are statically dispatched.

mod closure;
mod consteval;
mod exhaust;
mod expr;
mod format;
mod pat;
pub mod record;
mod spill;
mod suggest;
pub use suggest::similar as similar_name;
mod suspend;

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::ast::{self, FnDecl, GenericParam, Ident, ItemKind, SelfKind, TypeExpr, TypeKind, Vis};
use crate::diag::{Diagnostic, Result, Span};
use crate::types::{match_template, AdtId, DynBase, DynTy, FloatTy, IntTy, Ty, TyFmt};
use crate::xir;

/// The most nodes a type argument of a function instance may have: more only
/// comes from runaway instantiation (`f((x, x))` in `f<T>`).
const MAX_TYPE_SIZE: usize = 5000;
/// The deepest nesting of such a type argument (real types stay far below).
const MAX_TYPE_DEPTH: usize = 400;

pub use consteval::ConstValue;

pub type ModId = u32;
pub type FnId = u32;
pub type TraitId = u32;
pub type ImplId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntrinsicFn {
    SizeOf,
    AlignOf,
    Trap,
    Asm,
    SliceFromRaw,
    SliceFromRawMut,
    StrFromRaw,
    PtrRead,
    PtrWrite,
    DropInPlace,
    Forget,
    VolatileLoad,
    VolatileStore,
    AtomicLoad,
    AtomicStore,
    AtomicSwap,
    AtomicAdd,
    OverflowingAdd,
    OverflowingSub,
    OverflowingMul,
    AtomicSub,
    AtomicCas,
    Fence,
    Syscall,
    OsArgc,
    OsArgv,
    Rebind,
}

const INTRINSICS: &[(&str, IntrinsicFn)] = &[
    ("size_of", IntrinsicFn::SizeOf),
    ("align_of", IntrinsicFn::AlignOf),
    ("trap", IntrinsicFn::Trap),
    ("asm", IntrinsicFn::Asm),
    ("slice_from_raw", IntrinsicFn::SliceFromRaw),
    ("slice_from_raw_mut", IntrinsicFn::SliceFromRawMut),
    ("str_from_raw", IntrinsicFn::StrFromRaw),
    ("ptr_read", IntrinsicFn::PtrRead),
    ("ptr_write", IntrinsicFn::PtrWrite),
    ("drop_in_place", IntrinsicFn::DropInPlace),
    ("forget", IntrinsicFn::Forget),
    ("volatile_load", IntrinsicFn::VolatileLoad),
    ("volatile_store", IntrinsicFn::VolatileStore),
    ("atomic_load", IntrinsicFn::AtomicLoad),
    ("atomic_store", IntrinsicFn::AtomicStore),
    ("atomic_swap", IntrinsicFn::AtomicSwap),
    ("atomic_add", IntrinsicFn::AtomicAdd),
    ("overflowing_add", IntrinsicFn::OverflowingAdd),
    ("overflowing_sub", IntrinsicFn::OverflowingSub),
    ("overflowing_mul", IntrinsicFn::OverflowingMul),
    ("atomic_sub", IntrinsicFn::AtomicSub),
    ("atomic_cas", IntrinsicFn::AtomicCas),
    ("fence", IntrinsicFn::Fence),
    ("syscall", IntrinsicFn::Syscall),
    ("os_argc", IntrinsicFn::OsArgc),
    ("os_argv", IntrinsicFn::OsArgv),
    ("rebind", IntrinsicFn::Rebind),
];

/// Types from other std modules that are visible everywhere, like the prelude.
pub const PRELUDE_TYPES: &[(&str, &str)] = &[
    ("std.vec", "Vec"),
    ("std.string", "String"),
    ("std.mem", "Box"),
    ("std.collections", "HashMap"),
    ("std.collections", "HashSet"),
    ("std.collections", "VecDeque"),
    ("std.collections", "TreeMap"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Def {
    Fn(FnId),
    Adt(AdtId),
    Trait(TraitId),
    Alias(u32),
    Const(u32),
    Static(u32),
    Module(ModId),
    Variant(AdtId, u32),
    Intrinsic(IntrinsicFn),
}

#[derive(Clone, Copy, Debug)]
pub struct Binding {
    pub def: Def,
    pub vis: Vis,
    pub span: Span,
    /// Imported names are not re-exported.
    pub imported: bool,
}

pub struct ModuleDef {
    pub path: String,
    pub file: u32,
    pub scope: HashMap<String, Binding>,
    pub is_std: bool,
    /// The modules this one imports (for extension methods).
    pub imports: Vec<ModId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FnOwner {
    Free,
    Impl(ImplId),
    Trait(TraitId),
}

pub struct FnDef {
    pub decl: FnDecl,
    pub module: ModId,
    pub owner: FnOwner,
    pub vis: Vis,
}

#[derive(Clone)]
pub enum AdtKind {
    Struct(Vec<ast::FieldDecl>),
    Enum(Vec<ast::VariantDecl>),
}

pub struct AdtDef {
    pub name: String,
    pub module: ModId,
    pub generics: Vec<GenericParam>,
    pub is_copy: bool,
    pub kind: AdtKind,
    pub span: Span,
    pub vis: Vis,
    /// Field types (struct) or per-variant payload types (enum), as templates
    /// over the ADT's generic parameters.
    pub fields: Vec<Ty>,
    pub variants: Vec<Vec<Ty>>,
    pub discriminants: Vec<i128>,
    pub drop_impl: Option<ImplId>,
}

impl AdtDef {
    pub fn is_enum(&self) -> bool {
        matches!(self.kind, AdtKind::Enum(_))
    }

    pub fn variant_names(&self) -> Vec<String> {
        match &self.kind {
            AdtKind::Enum(vs) => vs.iter().map(|v| v.name.name.clone()).collect(),
            AdtKind::Struct(_) => Vec::new(),
        }
    }

    pub fn field_names(&self) -> Vec<String> {
        match &self.kind {
            AdtKind::Struct(fs) => fs.iter().map(|f| f.name.name.clone()).collect(),
            AdtKind::Enum(_) => Vec::new(),
        }
    }

    pub fn field_index(&self, name: &str) -> Option<usize> {
        match &self.kind {
            AdtKind::Struct(fs) => fs.iter().position(|f| f.name.name == name),
            AdtKind::Enum(_) => None,
        }
    }

    pub fn variant_index(&self, name: &str) -> Option<u32> {
        match &self.kind {
            AdtKind::Enum(vs) => vs
                .iter()
                .position(|v| v.name.name == name)
                .map(|i| i as u32),
            AdtKind::Struct(_) => None,
        }
    }

    pub fn variant_name(&self, idx: u32) -> &str {
        match &self.kind {
            AdtKind::Enum(vs) => &vs[idx as usize].name.name,
            AdtKind::Struct(_) => "",
        }
    }
}

pub struct TraitDef {
    pub name: String,
    pub module: ModId,
    pub decl: ast::TraitDecl,
    pub supertraits: Vec<TraitId>,
    /// Default method bodies, by name.
    pub defaults: HashMap<String, FnId>,
}

pub struct ImplDef {
    pub module: ModId,
    pub generics: Vec<GenericParam>,
    pub self_ty_ast: TypeExpr,
    pub trait_ast: Option<TypeExpr>,
    /// Template over the impl's generic params.
    pub self_ty: Ty,
    pub trait_id: Option<TraitId>,
    /// Arguments of a generic trait (`impl Mul<f64> for V`), as templates
    /// over the impl's generic params; defaults filled in.
    pub trait_args: Vec<Ty>,
    /// `type Item = T` declarations.
    pub assoc: Vec<(Ident, TypeExpr)>,
    pub methods: HashMap<String, FnId>,
    pub drop_fn: Option<FnId>,
    /// `unsafe impl` (only for `Send` and `Sync`).
    pub is_unsafe: bool,
    pub span: Span,
}

pub struct AliasDef {
    pub module: ModId,
    pub generics: Vec<GenericParam>,
    pub ty: TypeExpr,
}

pub struct ConstDef {
    pub name: String,
    pub module: ModId,
    pub ty: Option<TypeExpr>,
    pub value: ast::Expr,
    pub cache: Option<(Ty, ConstValue)>,
    pub in_progress: bool,
}

pub struct StaticDef {
    pub name: String,
    pub module: ModId,
    pub mutable: bool,
    pub ty: TypeExpr,
    pub value: ast::Expr,
    pub symbol: String,
    pub resolved: Option<Ty>,
}

/// The state machine of one `async fn` instance (`Ty::Frame`).
pub struct FrameDef {
    pub key: FnKey,
    /// Symbol of the instance, which is the frame's `poll` function.
    pub name: String,
    pub output: Ty,
    pub params: Vec<Ty>,
    /// What the future keeps across its `.await`s (name, type), once its
    /// body has been checked: decides whether it is `Send` and `Sync`.
    pub held: Option<Vec<(String, Ty)>>,
}

/// A vtable: drop glue, then the trait's methods, for one concrete type.
pub struct Vtable {
    pub name: String,
    pub ty: Ty,
    /// Method instance symbols, in `dyn_methods` order.
    pub methods: Vec<String>,
}

/// A function instance to generate: definition + concrete generic arguments.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FnKey {
    pub fid: FnId,
    /// Impl generic args followed by the function's own generic args.
    pub targs: Vec<Ty>,
    /// Concrete `Self` for trait default methods.
    pub self_ty: Option<Ty>,
}

/// Generic environment while resolving types.
#[derive(Clone, Default)]
pub struct Env {
    pub names: HashMap<String, Ty>,
    pub self_ty: Option<Ty>,
    /// The trait (with its arguments) whose items are being checked, so
    /// that `Self.Output` means that trait's associated type.
    pub cur_trait: Option<(TraitId, Vec<Ty>)>,
}

pub struct Target {
    pub ptr_bits: u32,
}

pub struct Checker {
    pub modules: Vec<ModuleDef>,
    pub fns: Vec<FnDef>,
    pub adts: Vec<AdtDef>,
    pub traits: Vec<TraitDef>,
    pub impls: Vec<ImplDef>,
    pub aliases: Vec<AliasDef>,
    pub consts: Vec<ConstDef>,
    pub statics: Vec<StaticDef>,
    pub prelude: Option<ModId>,
    pub target: Target,
    pub diags: Vec<Diagnostic>,
    /// The text of each source file (by `Span::file`), for quoting code in
    /// suggestions; may be empty.
    pub sources: Vec<String>,

    instances: HashMap<FnKey, String>,
    /// Run-time checks report failures with `panic` (not on bare metal or
    /// wasm, where they trap: there may be nowhere to print).
    pub panic_on_checks: bool,
    /// Check `+`, `-` and `*` on integers for overflow (outside std).
    pub overflow_checks: bool,
    /// `Send`/`Sync` answers, and the questions being answered (for cycles).
    auto_cache: HashMap<(Ty, bool), bool>,
    auto_stack: Vec<(Ty, bool)>,
    /// Associated constants being evaluated at compile time (`[u8; Self.N]`).
    const_stack: Vec<(FnId, Ty)>,
    /// The symbol of the prelude's `panic`, for run-time checks that fail.
    pub panic_fn: Option<String>,
    queue: VecDeque<(FnKey, String)>,
    pub out_funcs: Vec<xir::Func>,
    externs: HashMap<String, xir::Extern>,
    used_statics: HashSet<u32>,
    pub drop_fns: HashMap<Ty, String>,
    alias_depth: u32,
    assoc_depth: u32,
    /// Vtables for `dyn Trait`: one per (concrete type, trait).
    pub vtables: Vec<Vtable>,
    /// `async fn` instances' futures.
    pub frames: Vec<FrameDef>,
    pub frame_index: HashMap<FnKey, u32>,
    vtable_index: HashMap<(Ty, TraitId), usize>,
    /// Return types of `-> impl Trait` instances, found by checking them early.
    pub opaque: HashMap<FnKey, Ty>,
    opaque_busy: HashSet<FnKey>,
    /// Frames whose bodies are being checked (their `held` is not known yet).
    pub frame_busy: HashSet<u32>,
    /// Instances checked early (for `impl Trait`); `None` if checking failed.
    prechecked: HashMap<FnKey, Option<(xir::Func, Vec<xir::Func>)>>,
    /// Closure types, indexed by `Ty::Closure(id)`.
    pub closures: Vec<ClosureDef>,
    /// Stable ids: (enclosing function symbol, closure span) -> closure id,
    /// so re-checking a function reuses its closures' ids.
    pub closure_ids: HashMap<(String, Span), u32>,
    /// What each function's result borrows from: (parameter index,
    /// `true` if only data the parameter refers to, not the parameter's own memory).
    pub summaries: HashMap<String, BTreeSet<(usize, bool)>>,
    /// Functions that write through raw pointers (see `borrowck::storing_fns`).
    pub storing: HashSet<String>,
    /// Types with interior mutability (see `borrowck::interior_mut_adts`).
    pub interior_mut: HashSet<AdtId>,
    /// The first call from user code of each function instance.
    pub call_sites: HashMap<String, Span>,
    /// Names, types and members for editors (`xeroc lsp`); `None` normally.
    pub recorder: Option<std::rc::Rc<std::cell::RefCell<record::Recorder>>>,
}

/// One closure expression, after checking.
#[derive(Clone, Debug)]
pub struct ClosureDef {
    /// Types of the captured values (the closure's environment struct).
    pub fields: Vec<Ty>,
    /// The captured variables' names (for messages).
    pub names: Vec<String>,
    /// `move` closure: captures by value (else by reference).
    pub is_move: bool,
    pub params: Vec<Ty>,
    pub ret: Ty,
    /// Symbol of the generated function `(env, params...) -> ret`.
    pub fn_name: String,
    /// How calls reach the environment: `Fn` (0, `&env`), `FnMut` (1, `&mut env`:
    /// it mutates its captures) or `FnOnce` (2, by value: it moves a capture
    /// out, so it can be called only once).
    pub kind: u8,
}

/// Input to the checker: parsed modules, by module path.
pub struct ParsedModule {
    pub path: String,
    pub ast: ast::Module,
    pub is_std: bool,
}

impl Checker {
    pub fn new(target: Target) -> Checker {
        Checker {
            modules: Vec::new(),
            fns: Vec::new(),
            adts: Vec::new(),
            traits: Vec::new(),
            impls: Vec::new(),
            aliases: Vec::new(),
            consts: Vec::new(),
            statics: Vec::new(),
            prelude: None,
            sources: Vec::new(),
            target,
            diags: Vec::new(),
            instances: HashMap::new(),
            panic_fn: None,
            auto_cache: HashMap::new(),
            auto_stack: Vec::new(),
            const_stack: Vec::new(),
            overflow_checks: false,
            panic_on_checks: true,
            queue: VecDeque::new(),
            out_funcs: Vec::new(),
            externs: HashMap::new(),
            used_statics: HashSet::new(),
            drop_fns: HashMap::new(),
            alias_depth: 0,
            assoc_depth: 0,
            vtables: Vec::new(),
            frames: Vec::new(),
            frame_index: HashMap::new(),
            vtable_index: HashMap::new(),
            opaque: HashMap::new(),
            opaque_busy: HashSet::new(),
            frame_busy: HashSet::new(),
            prechecked: HashMap::new(),
            closures: Vec::new(),
            closure_ids: HashMap::new(),
            summaries: HashMap::new(),
            storing: HashSet::new(),
            interior_mut: HashSet::new(),
            call_sites: HashMap::new(),
            recorder: None,
        }
    }

    fn error(&mut self, d: Diagnostic) {
        self.diags.push(d);
    }

    // ------------------------------------------------------------ collection

    /// Run the whole front end. `root` indexes the module containing `main`.
    pub fn run(
        mut self,
        parsed: Vec<ParsedModule>,
        root: usize,
        is_lib: bool,
    ) -> std::result::Result<(xir::Program, Checker), Vec<Diagnostic>> {
        let mut impl_decls = Vec::new();
        let mut imports = Vec::new();
        for (mi, pm) in parsed.into_iter().enumerate() {
            let mid = mi as ModId;
            if pm.path == "std.prelude" {
                self.prelude = Some(mid);
            }
            self.modules.push(ModuleDef {
                path: pm.path.clone(),
                file: pm.ast.file,
                scope: HashMap::new(),
                is_std: pm.is_std,
                imports: Vec::new(),
            });
            for item in pm.ast.items {
                self.collect_item(mid, item, &mut impl_decls, &mut imports);
            }
        }
        for (mid, vis, imp, span) in imports {
            self.resolve_import(mid, vis, &imp, span);
        }
        // impls first: a field's array length may name an associated
        // constant (`[u8; Buf.SIZE]`)
        self.resolve_traits();
        for (mid, decl) in impl_decls {
            self.collect_impl(mid, decl);
        }
        self.resolve_adts();
        self.validate_impls();
        self.record_scopes();
        if !self.diags.is_empty() {
            return Err(self.diags);
        }

        // Roots: every non-generic function of user modules, plus `main`.
        let mut entry = None;
        for fid in 0..self.fns.len() {
            let f = &self.fns[fid];
            let m = &self.modules[f.module as usize];
            let generic = !f.decl.generics.params.is_empty();
            let in_generic_impl = match f.owner {
                FnOwner::Impl(iid) => !self.impls[iid as usize].generics.is_empty(),
                FnOwner::Trait(_) => true,
                FnOwner::Free => false,
            };
            if generic || in_generic_impl || f.decl.body.is_none() {
                continue;
            }
            if m.is_std && !f.decl.is_export {
                continue;
            }
            let key = FnKey {
                fid: fid as FnId,
                targs: Vec::new(),
                self_ty: None,
            };
            let name = self.instance(key);
            if fid_is_main(&self.fns[fid]) && self.fns[fid].module == root as ModId {
                let ret_ast = self.fns[fid].decl.ret.clone();
                let fmod = self.fns[fid].module;
                let ret = match &ret_ast {
                    Some(t) => self
                        .resolve_type(t, fmod, &Env::default())
                        .unwrap_or(Ty::unit()),
                    None => Ty::unit(),
                };
                if !(ret.is_unit() || ret == Ty::Int(IntTy::I32) || ret.is_never()) {
                    let sp = self.fns[fid].decl.name.span;
                    self.error(Diagnostic::new(sp, "`main` must return `()` or `i32`"));
                }
                if !self.fns[fid].decl.params.is_empty() {
                    let sp = self.fns[fid].decl.name.span;
                    self.error(Diagnostic::new(sp, "`main` takes no parameters"));
                }
                entry = Some((name, ret));
            }
        }
        if let (Some(p), true) = (self.prelude, self.panic_on_checks) {
            if let Some(Def::Fn(fid)) = self.modules[p as usize].scope.get("panic").map(|b| b.def) {
                let key = FnKey {
                    fid,
                    targs: Vec::new(),
                    self_ty: None,
                };
                self.panic_fn = Some(self.instance(key));
            }
        }
        if entry.is_none() && !is_lib {
            let file = self.modules[root].file;
            self.error(Diagnostic::new(
                Span::new(file, 0, 0),
                "no `main` function found (use `--lib` to build a library object)",
            ));
        }
        self.drain_queue();

        if !self.diags.is_empty() {
            return Err(self.diags);
        }
        let mut statics = Vec::new();
        let mut used: Vec<u32> = self.used_statics.iter().copied().collect();
        used.sort();
        for sid in used {
            match self.static_init(sid) {
                Ok((ty, init)) => {
                    let s = &self.statics[sid as usize];
                    statics.push(xir::Static {
                        name: s.symbol.clone(),
                        ty,
                        init,
                        mutable: s.mutable,
                    });
                }
                Err(d) => self.error(d),
            }
        }
        if !self.diags.is_empty() {
            return Err(self.diags);
        }
        let mut externs: Vec<xir::Extern> =
            std::mem::take(&mut self.externs).into_values().collect();
        externs.sort_by(|a, b| a.name.cmp(&b.name));
        let funcs = std::mem::take(&mut self.out_funcs);
        Ok((
            xir::Program {
                funcs,
                externs,
                statics,
                entry,
            },
            self,
        ))
    }

    fn define(&mut self, mid: ModId, name: &Ident, def: Def, vis: Vis) {
        let scope = &mut self.modules[mid as usize].scope;
        if let Some(prev) = scope.get(&name.name) {
            let d = Diagnostic::new(
                name.span,
                format!("`{}` is defined more than once in this module", name.name),
            )
            .note(prev.span, "previous definition here");
            self.diags.push(d);
            return;
        }
        scope.insert(
            name.name.clone(),
            Binding {
                def,
                vis,
                span: name.span,
                imported: false,
            },
        );
    }

    fn collect_item(
        &mut self,
        mid: ModId,
        item: ast::Item,
        impls: &mut Vec<(ModId, ast::ImplDecl)>,
        imports: &mut Vec<(ModId, Vis, ast::Import, Span)>,
    ) {
        let vis = item.vis;
        match item.kind {
            ItemKind::Import(imp) => imports.push((mid, vis, imp, item.span)),
            ItemKind::Fn(decl) => {
                if decl.body.is_none() && !decl.is_unsafe {
                    self.error(Diagnostic::new(
                        decl.name.span,
                        "a function without a body declares a foreign (C) symbol and must be marked `unsafe fn`",
                    ));
                }
                if decl.body.is_none() && !decl.generics.params.is_empty() {
                    self.error(Diagnostic::new(
                        decl.name.span,
                        "foreign functions cannot be generic",
                    ));
                }
                if decl.self_param.is_some() {
                    self.error(Diagnostic::new(
                        decl.name.span,
                        "`self` parameter is only allowed in `impl` and `trait` methods",
                    ));
                }
                let name = decl.name.clone();
                let fid = self.fns.len() as FnId;
                self.fns.push(FnDef {
                    decl,
                    module: mid,
                    owner: FnOwner::Free,
                    vis,
                });
                self.define(mid, &name, Def::Fn(fid), vis);
            }
            ItemKind::Struct(s) => {
                let id = self.adts.len() as AdtId;
                let name = s.name.clone();
                self.adts.push(AdtDef {
                    name: s.name.name.clone(),
                    module: mid,
                    generics: s.generics.params.clone(),
                    is_copy: s.is_copy,
                    kind: AdtKind::Struct(s.fields),
                    span: s.name.span,
                    vis,
                    fields: Vec::new(),
                    variants: Vec::new(),
                    discriminants: Vec::new(),
                    drop_impl: None,
                });
                self.define(mid, &name, Def::Adt(id), vis);
            }
            ItemKind::Enum(e) => {
                let id = self.adts.len() as AdtId;
                let name = e.name.clone();
                let mut seen = HashSet::new();
                for v in &e.variants {
                    if !seen.insert(v.name.name.clone()) {
                        self.error(Diagnostic::new(
                            v.name.span,
                            format!("duplicate variant `{}`", v.name.name),
                        ));
                    }
                }
                self.adts.push(AdtDef {
                    name: e.name.name.clone(),
                    module: mid,
                    generics: e.generics.params.clone(),
                    is_copy: e.is_copy,
                    kind: AdtKind::Enum(e.variants),
                    span: e.name.span,
                    vis,
                    fields: Vec::new(),
                    variants: Vec::new(),
                    discriminants: Vec::new(),
                    drop_impl: None,
                });
                self.define(mid, &name, Def::Adt(id), vis);
                // `Some`/`None`/`Ok`/`Err` are usable unqualified everywhere
                if self.modules[mid as usize].path == "std.prelude"
                    && (name.name == "Option" || name.name == "Result")
                {
                    if let AdtKind::Enum(vs) = &self.adts[id as usize].kind {
                        let vs: Vec<Ident> = vs.iter().map(|v| v.name.clone()).collect();
                        for (i, v) in vs.iter().enumerate() {
                            self.define(mid, v, Def::Variant(id, i as u32), Vis::Pub);
                        }
                    }
                }
            }
            ItemKind::Trait(t) => {
                let id = self.traits.len() as TraitId;
                let name = t.name.clone();
                let mut defaults = HashMap::new();
                for m in &t.methods {
                    if m.body.is_some() {
                        let fid = self.fns.len() as FnId;
                        self.fns.push(FnDef {
                            decl: m.clone(),
                            module: mid,
                            owner: FnOwner::Trait(id),
                            vis: Vis::Pub,
                        });
                        defaults.insert(m.name.name.clone(), fid);
                    }
                }
                self.traits.push(TraitDef {
                    name: t.name.name.clone(),
                    module: mid,
                    decl: t,
                    supertraits: Vec::new(),
                    defaults,
                });
                self.define(mid, &name, Def::Trait(id), vis);
            }
            ItemKind::Impl(i) => impls.push((mid, i)),
            ItemKind::TypeAlias { name, generics, ty } => {
                let id = self.aliases.len() as u32;
                self.aliases.push(AliasDef {
                    module: mid,
                    generics: generics.params,
                    ty,
                });
                self.define(mid, &name, Def::Alias(id), vis);
            }
            ItemKind::Const { name, ty, value } => {
                let id = self.consts.len() as u32;
                self.consts.push(ConstDef {
                    name: name.name.clone(),
                    module: mid,
                    ty,
                    value,
                    cache: None,
                    in_progress: false,
                });
                self.define(mid, &name, Def::Const(id), vis);
            }
            ItemKind::Static {
                name,
                mutable,
                ty,
                value,
            } => {
                let id = self.statics.len() as u32;
                let symbol = format!("{}.{}", self.modules[mid as usize].path, name.name);
                self.statics.push(StaticDef {
                    name: name.name.clone(),
                    module: mid,
                    mutable,
                    ty,
                    value,
                    symbol,
                    resolved: None,
                });
                self.define(mid, &name, Def::Static(id), vis);
            }
        }
    }

    pub fn find_module(&self, path: &str) -> Option<ModId> {
        self.modules
            .iter()
            .position(|m| m.path == path)
            .map(|i| i as ModId)
    }

    fn resolve_import(&mut self, mid: ModId, vis: Vis, imp: &ast::Import, span: Span) {
        let path: Vec<&str> = imp.path.iter().map(|i| i.name.as_str()).collect();
        let full = path.join(".");
        let Some(target) = self.find_module(&full) else {
            self.error(Diagnostic::new(span, format!("module `{full}` not found")));
            return;
        };
        if !self.modules[mid as usize].imports.contains(&target) {
            self.modules[mid as usize].imports.push(target);
        }
        if let Some(last) = imp.path.last() {
            self.record_def(last.span, Def::Module(target));
        }
        match &imp.names {
            None => {
                let bind = imp
                    .alias
                    .clone()
                    .unwrap_or_else(|| imp.path.last().unwrap().clone());
                let scope = &mut self.modules[mid as usize].scope;
                if scope.contains_key(&bind.name) {
                    self.error(Diagnostic::new(
                        bind.span,
                        format!("`{}` is already defined in this module", bind.name),
                    ));
                    return;
                }
                scope.insert(
                    bind.name.clone(),
                    Binding {
                        def: Def::Module(target),
                        vis,
                        span: bind.span,
                        imported: true,
                    },
                );
            }
            Some(names) => {
                for n in names {
                    let Some(b) = self.modules[target as usize].scope.get(&n.name).copied() else {
                        let d = Diagnostic::new(
                            n.span,
                            format!("module `{full}` has no item named `{}`", n.name),
                        );
                        let names = self.modules[target as usize]
                            .scope
                            .iter()
                            .filter(|(_, b)| b.vis == Vis::Pub && !b.imported)
                            .map(|(k, _)| k.as_str());
                        let d = match suggest::similar(&n.name, names) {
                            Some(m) => d.help(format!("a similar name exists: `{m}`")),
                            None => d,
                        };
                        self.error(d);
                        continue;
                    };
                    self.record_def(n.span, b.def);
                    if b.vis != Vis::Pub || b.imported {
                        self.error(Diagnostic::new(
                            n.span,
                            format!("`{}` is private to module `{full}`", n.name),
                        ));
                        continue;
                    }
                    let scope = &mut self.modules[mid as usize].scope;
                    if scope.contains_key(&n.name) {
                        self.error(Diagnostic::new(
                            n.span,
                            format!("`{}` is already defined in this module", n.name),
                        ));
                        continue;
                    }
                    scope.insert(
                        n.name.clone(),
                        Binding {
                            def: b.def,
                            vis,
                            span: n.span,
                            imported: true,
                        },
                    );
                }
            }
        }
    }

    /// Look up a name visible in module `mid`: own scope, then the prelude.
    pub fn lookup(&self, mid: ModId, name: &str) -> Option<Def> {
        // a helper named by compiler-generated code
        if let Some(n) = name.strip_prefix('#') {
            let p = self.prelude?;
            return self.modules[p as usize].scope.get(n).map(|b| b.def);
        }
        if let Some(b) = self.modules[mid as usize].scope.get(name) {
            return Some(b.def);
        }
        if let Some(p) = self.prelude {
            if let Some(b) = self.modules[p as usize].scope.get(name) {
                let hidden = is_internal_name(name) && !self.modules[mid as usize].is_std;
                if b.vis == Vis::Pub && !b.imported && !hidden {
                    return Some(b.def);
                }
            }
        }
        // core types re-exported by the prelude
        for (mpath, n) in PRELUDE_TYPES {
            if *n == name {
                if let Some(m) = self.find_module(mpath) {
                    if let Some(b) = self.modules[m as usize].scope.get(name) {
                        return Some(b.def);
                    }
                }
            }
        }
        INTRINSICS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, i)| Def::Intrinsic(*i))
    }

    /// Look up `name` inside module `target` from module `from` (respecting `pub`).
    pub fn lookup_in(&self, from: ModId, target: ModId, name: &str, span: Span) -> Result<Def> {
        let hidden = Some(target) == self.prelude
            && is_internal_name(name)
            && !self.modules[from as usize].is_std;
        match self.modules[target as usize]
            .scope
            .get(name)
            .filter(|_| !hidden)
        {
            Some(b) if b.vis == Vis::Pub && !b.imported || from == target => Ok(b.def),
            Some(_) => Err(Diagnostic::new(
                span,
                format!(
                    "`{name}` is private to module `{}`",
                    self.modules[target as usize].path
                ),
            )),
            None => Err(Diagnostic::new(
                span,
                format!(
                    "module `{}` has no item named `{name}`",
                    self.modules[target as usize].path
                ),
            )),
        }
    }

    fn adt_env(&self, adt: AdtId) -> Env {
        let mut env = Env::default();
        for (i, g) in self.adts[adt as usize].generics.iter().enumerate() {
            env.names.insert(g.name.name.clone(), Ty::Param(i as u32));
        }
        env
    }

    fn resolve_adts(&mut self) {
        for id in 0..self.adts.len() {
            let env = self.adt_env(id as AdtId);
            let module = self.adts[id].module;
            let mut fields = Vec::new();
            let mut variants = Vec::new();
            let mut discs = Vec::new();
            let mut errs = Vec::new();
            let kind = self.adts[id].kind.clone();
            match &kind {
                AdtKind::Struct(fs) => {
                    let mut seen = HashSet::new();
                    for f in fs {
                        if !seen.insert(f.name.name.clone()) {
                            errs.push(Diagnostic::new(
                                f.name.span,
                                format!("duplicate field `{}`", f.name.name),
                            ));
                        }
                        match self.resolve_type(&f.ty, module, &env) {
                            Ok(t) => fields.push(t),
                            Err(d) => {
                                errs.push(d);
                                fields.push(Ty::unit());
                            }
                        }
                    }
                }
                AdtKind::Enum(vs) => {
                    let mut next: i128 = 0;
                    for v in vs {
                        let mut tys = Vec::new();
                        for t in &v.fields {
                            match self.resolve_type(t, module, &env) {
                                Ok(t) => tys.push(t),
                                Err(d) => errs.push(d),
                            }
                        }
                        if let Some(e) = &v.discriminant {
                            if !v.fields.is_empty() {
                                errs.push(Diagnostic::new(e.span, "explicit discriminants are only allowed on variants without fields"));
                            }
                            match self.const_int(e, module) {
                                Ok(n) => next = n,
                                Err(d) => errs.push(d),
                            }
                        }
                        if discs.contains(&next) {
                            errs.push(Diagnostic::new(
                                v.name.span,
                                format!("discriminant value {next} is assigned more than once"),
                            ));
                        }
                        discs.push(next);
                        next += 1;
                        variants.push(tys);
                    }
                }
            }
            for f in fields.iter().chain(variants.iter().flatten()) {
                if f.is_unsized() {
                    let span = self.adts[id].span;
                    errs.push(Diagnostic::new(span, "fields must have a statically known size (use `&str`/`&[T]` behind a pointer)"));
                    break;
                }
            }
            for e in errs {
                self.error(e);
            }
            let a = &mut self.adts[id];
            a.fields = fields;
            a.variants = variants;
            a.discriminants = discs;
        }
        // Infinite-size check: a by-value cycle through fields.
        for id in 0..self.adts.len() {
            let args: Vec<Ty> = (0..self.adts[id].generics.len() as u32)
                .map(Ty::Param)
                .collect();
            let mut stack = Vec::new();
            if self.contains_by_value(&Ty::Adt(id as AdtId, args), id as AdtId, &mut stack, true) {
                let span = self.adts[id].span;
                let name = self.adts[id].name.clone();
                self.error(Diagnostic::new(span, format!("recursive type `{name}` has infinite size; use a raw pointer for indirection")));
            }
        }
        self.check_expansive_adts();
    }

    /// Reject polymorphic recursion in type definitions, such as
    /// `struct L<T> { next: Option<Box<L<(T, T)>>> }`: `L<i32>` would contain
    /// `L<(i32, i32)>`, which contains `L<((i32, i32), (i32, i32))>`, and so
    /// on, so a program using it would never finish instantiating its types
    /// (drop glue, `Send` checks). The graph has a node per generic parameter
    /// of each type; a field of `D` mentioning `C<.., A, ..>` adds an edge from
    /// each parameter `P` of `D` in `A` to that parameter of `C`, an expanding
    /// edge unless `A` is just `P`. A cycle through an expanding edge means
    /// infinitely many instances.
    fn check_expansive_adts(&mut self) {
        fn walk(t: &Ty, out: &mut Vec<(AdtId, usize, u32, bool)>) {
            match t {
                Ty::Adt(c, args) => {
                    for (j, a) in args.iter().enumerate() {
                        let mut ps = Vec::new();
                        a.params(&mut ps);
                        for p in ps {
                            out.push((*c, j, p, *a != Ty::Param(p)));
                        }
                        walk(a, out);
                    }
                }
                Ty::Ref(t, _) | Ty::Ptr(t) | Ty::Array(t, _) | Ty::Slice(t) => walk(t, out),
                Ty::Tuple(ts) => ts.iter().for_each(|t| walk(t, out)),
                Ty::FnPtr(ps, r) => {
                    ps.iter().for_each(|t| walk(t, out));
                    walk(r, out);
                }
                _ => {}
            }
        }
        // node: (adt, parameter); edges: node -> (node, expanding, field span)
        type Node = (AdtId, usize);
        let mut edges: HashMap<Node, Vec<(Node, bool, Span)>> = HashMap::new();
        for (id, a) in self.adts.iter().enumerate() {
            if a.generics.is_empty() {
                continue;
            }
            let spans: Vec<Span> = match &a.kind {
                AdtKind::Struct(fs) => fs.iter().map(|f| f.ty.span).collect(),
                AdtKind::Enum(vs) => vs
                    .iter()
                    .flat_map(|v| v.fields.iter().map(|t| t.span))
                    .collect(),
            };
            for (f, span) in a
                .fields
                .iter()
                .chain(a.variants.iter().flatten())
                .zip(spans)
            {
                let mut out = Vec::new();
                walk(f, &mut out);
                for (c, j, p, expanding) in out {
                    edges.entry((id as AdtId, p as usize)).or_default().push((
                        (c, j),
                        expanding,
                        span,
                    ));
                }
            }
        }
        let reaches = |from: (AdtId, usize), to: (AdtId, usize)| {
            let mut seen = HashSet::new();
            let mut work = vec![from];
            while let Some(n) = work.pop() {
                if n == to {
                    return true;
                }
                if seen.insert(n) {
                    if let Some(es) = edges.get(&n) {
                        work.extend(es.iter().map(|e| e.0));
                    }
                }
            }
            false
        };
        let mut errs = Vec::new();
        let mut reported = HashSet::new();
        let mut nodes: Vec<_> = edges.keys().copied().collect();
        nodes.sort();
        for from in nodes {
            for &(to, expanding, span) in &edges[&from] {
                if expanding && reaches(to, from) && reported.insert(from.0) {
                    let a = &self.adts[from.0 as usize];
                    let p = &a.generics[from.1].name.name;
                    errs.push(Diagnostic::new(
                        span,
                        format!(
                            "recursive type `{}` would need infinitely many instances: it contains itself with `{p}` wrapped in a larger type; recurse with the same type parameters",
                            a.name
                        ),
                    ));
                }
            }
        }
        for e in errs {
            self.error(e);
        }
    }

    /// Does a value of type `t` contain a `target` by value (through fields,
    /// tuples, arrays and enum payloads, but not through pointers)?
    fn contains_by_value(&self, t: &Ty, target: AdtId, stack: &mut Vec<Ty>, root: bool) -> bool {
        match t {
            Ty::Adt(id, args) => {
                if *id == target && !root {
                    return true;
                }
                if stack.contains(t) || stack.len() > 32 {
                    return false;
                }
                stack.push(t.clone());
                let a = &self.adts[*id as usize];
                let inner: Vec<Ty> = a
                    .fields
                    .iter()
                    .chain(a.variants.iter().flatten())
                    .map(|f| f.subst(args))
                    .collect();
                let found = inner
                    .iter()
                    .any(|f| self.contains_by_value(f, target, stack, false));
                stack.pop();
                found
            }
            Ty::Array(e, _) => self.contains_by_value(e, target, stack, false),
            Ty::Tuple(ts) => ts
                .iter()
                .any(|t| self.contains_by_value(t, target, stack, false)),
            _ => false,
        }
    }

    fn resolve_traits(&mut self) {
        for tid in 0..self.traits.len() {
            let module = self.traits[tid].module;
            let sups = self.traits[tid].decl.supertraits.clone();
            let mut ids = Vec::new();
            for s in &sups {
                match self.resolve_trait_ref(s, module) {
                    Ok(t) => ids.push(t),
                    Err(d) => self.error(d),
                }
            }
            self.traits[tid].supertraits = ids;
        }
    }

    pub fn resolve_trait_ref(&self, t: &TypeExpr, module: ModId) -> Result<TraitId> {
        let TypeKind::Path(path, _) = &t.kind else {
            return Err(Diagnostic::new(t.span, "expected a trait name"));
        };
        match self.resolve_path_def(path, module)? {
            Def::Trait(id) => Ok(id),
            _ => Err(Diagnostic::new(
                t.span,
                format!("`{}` is not a trait", path.last().unwrap().name),
            )),
        }
    }

    /// Resolve a trait reference with its generic arguments (`Mul<f64>`),
    /// filling in defaults (`Rhs = Self`, where `Self` is `self_ty`).
    pub fn resolve_trait_with_args(
        &mut self,
        t: &TypeExpr,
        module: ModId,
        env: &Env,
        self_ty: Option<Ty>,
    ) -> Result<(TraitId, Vec<Ty>)> {
        let tid = self.resolve_trait_ref(t, module)?;
        let TypeKind::Path(_, args) = &t.kind else {
            unreachable!()
        };
        // `Item = T` arguments are checked separately (`assoc_bounds_hold`)
        let args: Vec<TypeExpr> = args
            .iter()
            .filter(|a| !matches!(a.kind, TypeKind::AssocEq(..)))
            .cloned()
            .collect();
        let args = &args;
        let generics = self.traits[tid as usize].decl.generics.params.clone();
        let tmodule = self.traits[tid as usize].module;
        let tname = self.traits[tid as usize].name.clone();
        if args.len() > generics.len() {
            return Err(Diagnostic::new(
                t.span,
                format!(
                    "trait `{tname}` expects {} generic argument(s), found {}",
                    generics.len(),
                    args.len()
                ),
            ));
        }
        let mut out = Vec::new();
        for a in args {
            out.push(self.resolve_type(a, module, env)?);
        }
        for g in &generics[args.len()..] {
            let Some(d) = &g.default else {
                return Err(Diagnostic::new(
                    t.span,
                    format!(
                        "trait `{tname}` expects {} generic argument(s), found {}",
                        generics.len(),
                        args.len()
                    ),
                ));
            };
            let mut denv = Env {
                self_ty: self_ty.clone(),
                ..Env::default()
            };
            for (gp, a) in generics.iter().zip(&out) {
                denv.names.insert(gp.name.name.clone(), a.clone());
            }
            out.push(self.resolve_type(d, tmodule, &denv)?);
        }
        Ok((tid, out))
    }

    /// Help for a missing `impl Trait for T`: what to write, with the
    /// trait's required methods, when `T` is the user's own type.
    pub fn impl_help(&self, d: Diagnostic, t: &Ty, tid: TraitId) -> Diagnostic {
        let tr = &self.traits[tid as usize];
        let tys = self.ty_str(t);
        if tr.name == "Copy" {
            return d.help(format!(
                "`{tys}` is moved, not copied; declare it `copy struct` or `copy enum` if all its fields are copy types"
            ));
        }
        let own = match t {
            Ty::Adt(id, _) => !self.modules[self.adts[*id as usize].module as usize].is_std,
            _ => false,
        };
        if !own {
            return d;
        }
        let required: Vec<String> = tr
            .decl
            .methods
            .iter()
            .filter(|m| m.body.is_none())
            .filter_map(|m| self.snippet(Span::new(m.span.file, m.span.lo, m.span.hi)))
            .map(|sig| format!("{} {{ ... }}", sig.trim()))
            .collect();
        let body = if required.is_empty() {
            "{ ... }".to_string()
        } else {
            format!("{{ {} }}", required.join(" "))
        };
        d.help(format!("implement it: `impl {} for {tys} {body}`", tr.name))
    }

    /// `Trait<A, B>` for messages.
    pub fn trait_str(&self, tid: TraitId, args: &[Ty]) -> String {
        let name = self.traits[tid as usize].name.clone();
        if args.is_empty() {
            name
        } else {
            let a: Vec<String> = args.iter().map(|t| self.ty_str(t)).collect();
            format!("{name}<{}>", a.join(", "))
        }
    }

    fn resolve_path_def(&self, path: &[Ident], module: ModId) -> Result<Def> {
        let first = &path[0];
        let mut def = self.lookup(module, &first.name).ok_or_else(|| {
            let d = Diagnostic::new(
                first.span,
                format!("cannot find `{}` in this scope", first.name),
            );
            let kind = if path.len() > 1 {
                suggest::StdKind::Value
            } else {
                suggest::StdKind::Type
            };
            match self.unknown_name_help(&first.name, kind, &[], module) {
                Some(h) => d.help(h),
                None => d,
            }
        })?;
        self.record_def(first.span, def);
        for seg in &path[1..] {
            match def {
                Def::Module(m) => {
                    def = self.lookup_in(module, m, &seg.name, seg.span)?;
                    self.record_def(seg.span, def);
                }
                _ => {
                    return Err(Diagnostic::new(
                        seg.span,
                        format!("`{}` is not a module", first.name),
                    ))
                }
            }
        }
        Ok(def)
    }

    fn collect_impl(&mut self, mid: ModId, decl: ast::ImplDecl) {
        let iid = self.impls.len() as ImplId;
        let mut env = Env::default();
        for (i, g) in decl.generics.params.iter().enumerate() {
            env.names.insert(g.name.name.clone(), Ty::Param(i as u32));
        }
        let self_ty = match self.resolve_type(&decl.self_ty, mid, &env) {
            Ok(t) => t,
            Err(d) => {
                self.error(d);
                return;
            }
        };
        if let Ty::Adt(id, _) = &self_ty {
            if self.adts[*id as usize].module != mid && !self.modules[mid as usize].is_std {
                // Inherent impls on foreign types act like extension functions; allowed.
            }
        }
        env.self_ty = Some(self_ty.clone());
        let (trait_id, trait_args) = match &decl.trait_ref {
            Some(t) => match self.resolve_trait_with_args(t, mid, &env, Some(self_ty.clone())) {
                Ok((id, args)) => (Some(id), args),
                Err(d) => {
                    self.error(d);
                    return;
                }
            },
            None => (None, Vec::new()),
        };
        if trait_id.is_none() && !decl.assoc_types.is_empty() {
            self.error(Diagnostic::new(
                decl.assoc_types[0].0.span,
                "associated types belong in trait implementations (`impl Trait for Type`)",
            ));
        }
        let mut methods = HashMap::new();
        for (vis, m) in decl.methods {
            if m.body.is_none() {
                self.error(Diagnostic::new(
                    m.name.span,
                    "methods in an `impl` block need a body",
                ));
                continue;
            }
            let fid = self.fns.len() as FnId;
            let name = m.name.clone();
            let vis = if trait_id.is_some() { Vis::Pub } else { vis };
            self.fns.push(FnDef {
                decl: m,
                module: mid,
                owner: FnOwner::Impl(iid),
                vis,
            });
            if methods.insert(name.name.clone(), fid).is_some() {
                self.error(Diagnostic::new(
                    name.span,
                    format!("duplicate method `{}`", name.name),
                ));
            }
        }
        let mut drop_fn = None;
        if let Some(body) = decl.drop {
            if trait_id.is_some() {
                self.error(Diagnostic::new(
                    body.span,
                    "`drop` blocks belong in an inherent `impl Type { ... }` block",
                ));
            }
            let span = body.span;
            let fid = self.fns.len() as FnId;
            let fdecl = FnDecl {
                name: Ident {
                    name: "drop".into(),
                    span,
                },
                generics: ast::Generics::default(),
                self_param: Some((SelfKind::RefMut, false, span)),
                params: Vec::new(),
                variadic: false,
                ret: None,
                body: Some(body),
                is_unsafe: false,
                is_export: false,
                is_async: false,
                span,
            };
            self.fns.push(FnDef {
                decl: fdecl,
                module: mid,
                owner: FnOwner::Impl(iid),
                vis: Vis::Pub,
            });
            drop_fn = Some(fid);
            match &self_ty {
                Ty::Adt(id, args) => {
                    let a = &self.adts[*id as usize];
                    let generic_ok = args
                        .iter()
                        .enumerate()
                        .all(|(i, t)| *t == Ty::Param(i as u32))
                        && args.len() == decl.generics.params.len();
                    if a.module != mid {
                        self.error(Diagnostic::new(
                            span,
                            "a `drop` block must be in the same module as the type it destroys",
                        ));
                    } else if !generic_ok {
                        self.error(Diagnostic::new(span, "a `drop` block must apply to every instance of the type (`impl<T> Type<T> { drop { ... } }`)"));
                    } else if a.is_copy {
                        self.error(Diagnostic::new(
                            span,
                            format!("`copy` type `{}` cannot have a `drop` block", a.name),
                        ));
                    } else if a.drop_impl.is_some() {
                        self.error(Diagnostic::new(
                            span,
                            format!("type `{}` already has a `drop` block", a.name),
                        ));
                    } else {
                        self.adts[*id as usize].drop_impl = Some(iid);
                    }
                }
                _ => self.error(Diagnostic::new(
                    span,
                    "`drop` blocks are only allowed on structs and enums",
                )),
            }
        }
        self.impls.push(ImplDef {
            module: mid,
            generics: decl.generics.params,
            self_ty_ast: decl.self_ty,
            trait_ast: decl.trait_ref,
            self_ty,
            trait_id,
            trait_args,
            assoc: decl.assoc_types,
            methods,
            drop_fn,
            is_unsafe: decl.is_unsafe,
            span: decl.span,
        });
    }

    /// Can code in module `from` use the methods of inherent impl `iid`? An
    /// extension (an impl outside the module of the type it is for, or a
    /// user module's impl of a built-in type) is visible only in its own
    /// module and in the modules that import it. The standard library's
    /// impls are visible everywhere.
    pub fn impl_visible(&self, iid: usize, from: ModId) -> bool {
        let im = &self.impls[iid];
        let m = im.module;
        if im.trait_id.is_some() || self.modules[m as usize].is_std || m == from {
            return true;
        }
        if let Ty::Adt(id, _) = &im.self_ty {
            if self.adts[*id as usize].module == m {
                return true;
            }
        }
        self.modules[from as usize].imports.contains(&m)
    }

    /// Two inherent impls (in any modules) for types that overlap must not
    /// define a method of the same name: both would be `Type.name`.
    fn check_duplicate_methods(&mut self, iid: usize) {
        for other in 0..iid {
            if self.impls[other].trait_id.is_some()
                || !templates_unify(
                    std::slice::from_ref(&self.impls[other].self_ty),
                    std::slice::from_ref(&self.impls[iid].self_ty),
                )
            {
                continue;
            }
            let mut names: Vec<(&String, &FnId)> = self.impls[iid].methods.iter().collect();
            names.sort();
            let mut errs = Vec::new();
            for (name, &fid) in names {
                if let Some(&prev) = self.impls[other].methods.get(name) {
                    // reported at the one outside the standard library
                    let std_of =
                        |f: FnId| self.modules[self.fns[f as usize].module as usize].is_std;
                    let (here, there) = if std_of(fid) {
                        (prev, fid)
                    } else {
                        (fid, prev)
                    };
                    let ty = match &self.impls[iid].self_ty {
                        Ty::Adt(id, _) => self.adts[*id as usize].name.clone(),
                        t => self.ty_str(t),
                    };
                    let span = self.fns[here as usize].decl.name.span;
                    errs.push(if std_of(there) {
                        Diagnostic::new(
                            span,
                            format!("`{ty}` already has a method `{name}`; an extension method cannot replace it"),
                        )
                        .help("give the method another name")
                    } else {
                        Diagnostic::new(
                            span,
                            format!("duplicate definitions of method `{name}` for `{ty}`"),
                        )
                        .note(self.fns[there as usize].decl.name.span, "first defined here")
                    });
                }
            }
            for e in errs {
                self.error(e);
            }
        }
    }

    fn validate_impls(&mut self) {
        let send = self.prelude_trait("Send");
        let sync = self.prelude_trait("Sync");
        for iid in 0..self.impls.len() {
            let span = self.impls[iid].span;
            let tid = self.impls[iid].trait_id;
            let marker = tid.is_some() && (tid == send || tid == sync);
            if self.impls[iid].is_unsafe && !marker {
                self.error(Diagnostic::new(
                    span,
                    "`unsafe impl` is only for `Send` and `Sync`, which the compiler cannot check",
                ));
                continue;
            }
            if marker && !self.impls[iid].is_unsafe {
                let n = self.traits[tid.unwrap() as usize].name.clone();
                self.error(Diagnostic::new(span, format!("`{n}` is implemented automatically for types whose parts are `{n}`; for a type it cannot check (one built on raw pointers), write `unsafe impl {n} for ...` after making sure it is thread-safe")));
                continue;
            }
            let Some(tid) = self.impls[iid].trait_id else {
                self.check_duplicate_methods(iid);
                continue;
            };
            let span = self.impls[iid].span;
            let tname = self.traits[tid as usize].name.clone();
            if self.prelude_trait("Copy") == Some(tid) {
                self.error(Diagnostic::new(span, "`Copy` cannot be implemented: declare the type with `copy struct` or `copy enum`"));
                continue;
            }
            // methods must match the trait
            let required: Vec<(String, bool, Option<SelfKind>, usize)> = self.traits[tid as usize]
                .decl
                .methods
                .iter()
                .map(|m| {
                    (
                        m.name.name.clone(),
                        m.body.is_some(),
                        m.self_param.map(|s| s.0),
                        m.params.len(),
                    )
                })
                .collect();
            for (name, has_default, self_kind, nparams) in &required {
                match self.impls[iid].methods.get(name) {
                    Some(&fid) => {
                        let d = &self.fns[fid as usize].decl;
                        if d.self_param.map(|s| s.0) != *self_kind || d.params.len() != *nparams {
                            let sp = d.name.span;
                            self.error(Diagnostic::new(sp, format!("method `{name}` does not match the signature declared in trait `{tname}`")));
                        }
                    }
                    None if !has_default => {
                        let msg = match name.strip_prefix("const#") {
                            Some(c) => format!(
                                "missing constant `{c}` in implementation of trait `{tname}`"
                            ),
                            None => format!(
                                "missing method `{name}` in implementation of trait `{tname}`"
                            ),
                        };
                        self.error(Diagnostic::new(span, msg));
                    }
                    None => {}
                }
            }
            let names: Vec<(String, Span)> = self.impls[iid]
                .methods
                .iter()
                .map(|(n, f)| (n.clone(), self.fns[*f as usize].decl.name.span))
                .collect();
            for (n, sp) in names {
                if !required.iter().any(|r| r.0 == n) {
                    let msg = match n.strip_prefix("const#") {
                        Some(c) => format!("constant `{c}` is not a member of trait `{tname}`"),
                        None => format!("method `{n}` is not a member of trait `{tname}`"),
                    };
                    self.error(Diagnostic::new(sp, msg));
                }
            }
            // associated types: every one the trait declares, and no others
            let declared: Vec<(String, bool)> = self.traits[tid as usize]
                .decl
                .assoc_types
                .iter()
                .map(|a| (a.name.name.clone(), a.default.is_some()))
                .collect();
            for (name, has_default) in &declared {
                if !has_default && !self.impls[iid].assoc.iter().any(|(n, _)| &n.name == name) {
                    self.error(Diagnostic::new(
                        span,
                        format!("missing associated type `{name}` in implementation of trait `{tname}` (add `type {name} = ...`)"),
                    ));
                }
            }
            let given: Vec<Ident> = self.impls[iid]
                .assoc
                .iter()
                .map(|(n, _)| n.clone())
                .collect();
            for (i, n) in given.iter().enumerate() {
                if !declared.iter().any(|(d, _)| *d == n.name) {
                    self.error(Diagnostic::new(
                        n.span,
                        format!(
                            "associated type `{}` is not a member of trait `{tname}`",
                            n.name
                        ),
                    ));
                } else if given[..i].iter().any(|p| p.name == n.name) {
                    self.error(Diagnostic::new(
                        n.span,
                        format!("duplicate associated type `{}`", n.name),
                    ));
                }
            }
            // overlapping impls of the same trait for the same type
            for other in 0..iid {
                // both impls apply to some type only if their self types and
                // trait arguments unify together (`impl<T> Borrow<T> for T`
                // and `impl Borrow<str> for String` do not)
                let mut a = vec![self.impls[other].self_ty.clone()];
                a.extend(self.impls[other].trait_args.iter().cloned());
                let mut b = vec![self.impls[iid].self_ty.clone()];
                b.extend(self.impls[iid].trait_args.iter().cloned());
                if self.impls[other].trait_id == Some(tid) && templates_unify(&a, &b) {
                    let ty = self.ty_str(&self.impls[iid].self_ty);
                    let prev = self.impls[other].span;
                    self.error(
                        Diagnostic::new(
                            span,
                            format!("conflicting implementations of trait `{tname}` for `{ty}`"),
                        )
                        .note(prev, "first implementation here"),
                    );
                }
            }
            // supertraits: checked for non-generic impls now
            if self.impls[iid].generics.is_empty() {
                let ty = self.impls[iid].self_ty.clone();
                for sup in self.traits[tid as usize].supertraits.clone() {
                    if !self.implements(&ty, sup) {
                        let tys = self.ty_str(&ty);
                        let sname = self.traits[sup as usize].name.clone();
                        self.error(Diagnostic::new(span, format!("trait `{tname}` extends `{sname}`, but `{tys}` does not implement `{sname}`")));
                    }
                }
            }
        }
    }

    // ----------------------------------------------------------------- types

    /// The source text of `span`, if it is known and on one line.
    pub fn snippet(&self, span: Span) -> Option<&str> {
        let t = self.sources.get(span.file as usize)?;
        let s = t.get(span.lo as usize..span.hi as usize)?;
        (!s.is_empty() && !s.contains('\n')).then_some(s)
    }

    /// A type as the user writes it. Compiler-made types are shown by what
    /// they are: a future as `impl Future<Output = T>`, a closure by its
    /// signature (`|i32| -> i32`), a type not inferred yet as `_`.
    pub fn ty_str(&self, t: &Ty) -> String {
        let adt_name = |id: AdtId| self.adts[id as usize].name.clone();
        let param_name = |i: u32| {
            if i >= u32::MAX - 1 {
                "_".to_string()
            } else {
                format!("T{i}")
            }
        };
        let trait_name = |i: u32| self.traits[i as usize].name.clone();
        let frame_name = |i: u32| match self.frames.get(i as usize) {
            Some(fr) => format!("impl Future<Output = {}>", self.ty_str(&fr.output)),
            None => "impl Future".to_string(),
        };
        let closure_name = |i: u32| match self.closures.get(i as usize) {
            Some(c) => {
                let ps: Vec<String> = c.params.iter().map(|p| self.ty_str(p)).collect();
                if c.ret.is_unit() {
                    format!("|{}|", ps.join(", "))
                } else {
                    format!("|{}| -> {}", ps.join(", "), self.ty_str(&c.ret))
                }
            }
            None => "closure".to_string(),
        };
        TyFmt {
            ty: t,
            adt_name: &adt_name,
            param_name: &param_name,
            trait_name: &trait_name,
            frame_name: &frame_name,
            closure_name: &closure_name,
        }
        .to_string()
    }

    /// Module-qualified type name used in symbol mangling.
    pub fn ty_mangle(&self, t: &Ty) -> String {
        let adt_name = |id: AdtId| {
            let a = &self.adts[id as usize];
            format!("{}.{}", self.modules[a.module as usize].path, a.name)
        };
        let param_name = |i: u32| format!("T{i}");
        let trait_name = |i: u32| self.traits[i as usize].name.clone();
        let frame_name = |i: u32| {
            let k = &self.frames[i as usize].key;
            if k.fid == u32::MAX {
                format!("async#{i}")
            } else {
                format!("async fn {}#{i}", self.fns[k.fid as usize].decl.name.name)
            }
        };
        let closure_name = |i: u32| format!("closure#{i}");
        TyFmt {
            ty: t,
            adt_name: &adt_name,
            param_name: &param_name,
            trait_name: &trait_name,
            frame_name: &frame_name,
            closure_name: &closure_name,
        }
        .to_string()
    }

    pub fn resolve_type(&mut self, t: &TypeExpr, module: ModId, env: &Env) -> Result<Ty> {
        Ok(match &t.kind {
            TypeKind::Ref(m, inner) => {
                Ty::Ref(Box::new(self.resolve_type(inner, module, env)?), *m)
            }
            TypeKind::Ptr(inner) => Ty::Ptr(Box::new(self.resolve_type(inner, module, env)?)),
            TypeKind::Slice(inner) => Ty::Slice(Box::new(self.resolve_type(inner, module, env)?)),
            TypeKind::Array(inner, len) => {
                let elem = self.resolve_type(inner, module, env)?;
                let n = self.const_int_in(len, module, env)?;
                if n < 0 {
                    return Err(Diagnostic::new(
                        len.span,
                        "array length must be non-negative",
                    ));
                }
                Ty::Array(Box::new(elem), n as u64)
            }
            TypeKind::Tuple(ts) => Ty::Tuple(
                ts.iter()
                    .map(|t| self.resolve_type(t, module, env))
                    .collect::<Result<_>>()?,
            ),
            TypeKind::Never => Ty::Never,
            TypeKind::FnPtr(ps, r) => Ty::FnPtr(
                ps.iter().map(|t| self.resolve_type(t, module, env)).collect::<Result<_>>()?,
                Box::new(match r {
                    Some(r) => self.resolve_type(r, module, env)?,
                    None => Ty::unit(),
                }),
            ),
            TypeKind::AssocEq(..) => {
                return Err(Diagnostic::new(
                    t.span,
                    "`Name = Type` is only allowed in a trait bound, e.g. `I: Iterator<Item = i32>`",
                ))
            }
            TypeKind::Dyn(bounds) => self.resolve_dyn(bounds, module, env)?,
            TypeKind::Impl(_) => {
                return Err(Diagnostic::new(
                    t.span,
                    "`impl Trait` is only allowed as the return type of a function",
                ))
            }
            TypeKind::FnTrait(..) => {
                return Err(Diagnostic::new(
                    t.span,
                    "`Fn(...)` is a bound for generic parameters (`F: Fn(i32) -> i32`); for a value use `Box<dyn Fn(i32) -> i32>`, or a function pointer `fn(i32) -> i32`",
                ))
            }
            TypeKind::Infer => {
                return Err(Diagnostic::new(
                    t.span,
                    "type placeholder `_` is not allowed here",
                ))
            }
            TypeKind::SelfType => env.self_ty.clone().ok_or_else(|| {
                Diagnostic::new(
                    t.span,
                    "`Self` is only available inside `impl` and `trait` blocks",
                )
            })?,
            TypeKind::Path(path, args) => {
                if path.len() == 1 {
                    let name = &path[0].name;
                    if let Some(ty) = env.names.get(name) {
                        if !args.is_empty() {
                            return Err(Diagnostic::new(
                                t.span,
                                "type parameters cannot take generic arguments",
                            ));
                        }
                        return Ok(ty.clone());
                    }
                    if self.modules[module as usize].scope.get(name).is_none() {
                        if let Some(p) = prim_type(name) {
                            if !args.is_empty() {
                                return Err(Diagnostic::new(
                                    t.span,
                                    format!("`{name}` takes no generic arguments"),
                                ));
                            }
                            return Ok(p);
                        }
                    }
                }
                if path.len() == 2 && args.is_empty() {
                    let first = path[0].name.as_str();
                    let base = if first == "Self" {
                        Some(env.self_ty.clone().ok_or_else(|| {
                            Diagnostic::new(
                                t.span,
                                "`Self` is only available inside `impl` and `trait` blocks",
                            )
                        })?)
                    } else {
                        env.names.get(first).cloned()
                    };
                    if let Some(base) = base {
                        // an associated type: `Self.Item`, `T.Output`
                        let name = path[1].name.clone();
                        let tr = if first == "Self" {
                            env.cur_trait.clone().filter(|(tid, _)| {
                                self.traits[*tid as usize]
                                    .decl
                                    .assoc_types
                                    .iter()
                                    .any(|a| a.name.name == name)
                            })
                        } else {
                            None
                        };
                        let ty = Ty::Assoc(Box::new(crate::types::AssocTy { base, tr, name }));
                        return self.normalize(&ty, t.span);
                    }
                }
                let def = self.resolve_path_def(path, module)?;
                let args: Vec<Ty> = args
                    .iter()
                    .map(|a| self.resolve_type(a, module, env))
                    .collect::<Result<_>>()?;
                match def {
                    Def::Adt(id) => {
                        let a = &self.adts[id as usize];
                        if a.module != module && a.vis != Vis::Pub && !self.modules[module as usize].is_std {
                            return Err(Diagnostic::new(t.span, format!("type `{}` is private", a.name)));
                        }
                        if args.len() != a.generics.len() {
                            return Err(Diagnostic::new(
                                t.span,
                                format!("type `{}` expects {} generic argument(s), found {}", a.name, a.generics.len(), args.len()),
                            ));
                        }
                        Ty::Adt(id, args)
                    }
                    Def::Alias(id) => {
                        let (amod, generics, body) = {
                            let a = &self.aliases[id as usize];
                            (a.module, a.generics.clone(), a.ty.clone())
                        };
                        if args.len() != generics.len() {
                            return Err(Diagnostic::new(t.span, format!("type alias expects {} generic argument(s), found {}", generics.len(), args.len())));
                        }
                        let mut aenv = Env::default();
                        for (g, a) in generics.iter().zip(args) {
                            aenv.names.insert(g.name.name.clone(), a);
                        }
                        self.alias_depth += 1;
                        if self.alias_depth > 64 {
                            self.alias_depth = 0;
                            return Err(Diagnostic::new(t.span, "type alias expands recursively"));
                        }
                        let r = self.resolve_type(&body, amod, &aenv);
                        self.alias_depth -= 1;
                        r?
                    }
                    Def::Trait(_) => {
                        let n = path.last().unwrap().name.clone();
                        return Err(Diagnostic::new(t.span, format!("`{n}` is a trait, not a type; use `dyn {n}` behind a reference or `Box` (`&dyn {n}`, `Box<dyn {n}>`), or a generic parameter `<T: {n}>`")));
                    }
                    _ => return Err(Diagnostic::new(t.span, format!("`{}` is not a type", path.last().unwrap().name))),
                }
            }
        })
    }

    /// Struct field types of a concrete ADT instance.
    pub fn struct_fields(&self, id: AdtId, args: &[Ty]) -> Vec<Ty> {
        self.adts[id as usize]
            .fields
            .iter()
            .map(|f| f.subst(args))
            .collect()
    }

    pub fn enum_variants(&self, id: AdtId, args: &[Ty]) -> Vec<Vec<Ty>> {
        self.adts[id as usize]
            .variants
            .iter()
            .map(|v| v.iter().map(|f| f.subst(args)).collect())
            .collect()
    }

    pub fn is_copy(&self, t: &Ty) -> bool {
        match t {
            Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Never | Ty::Ptr(_) => true,
            Ty::Ref(_, m) => !m,
            Ty::Str | Ty::Slice(_) | Ty::Dyn(_) | Ty::Frame(_) => false,
            Ty::Array(e, _) => self.is_copy(e),
            Ty::Tuple(ts) => ts.iter().all(|t| self.is_copy(t)),
            Ty::Adt(id, args) => {
                let a = &self.adts[*id as usize];
                a.is_copy
                    && a.fields
                        .iter()
                        .chain(a.variants.iter().flatten())
                        .all(|f| self.is_copy(&f.subst(args)))
            }
            Ty::Param(_) | Ty::Assoc(_) => false,
            Ty::FnPtr(..) => true,
            Ty::Closure(id) => self.closures[*id as usize]
                .fields
                .iter()
                .all(|f| self.is_copy(f)),
        }
    }

    /// Field types of a struct, tuple or closure environment.
    /// Can one field of a value of type `t` be moved out, leaving the others
    /// usable? (A struct without a `drop` block, or a tuple.)
    pub fn partial_move_ok(&self, t: &Ty) -> bool {
        match t {
            Ty::Adt(id, _) => {
                let a = &self.adts[*id as usize];
                !a.is_enum() && a.drop_impl.is_none()
            }
            // a `move` closure called once owns its captures: moving one
            // out leaves the others (`f(captured_vec, captured_int)`)
            Ty::Tuple(_) | Ty::Closure(_) => true,
            _ => false,
        }
    }

    pub fn fields_of(&self, t: &Ty) -> Option<Vec<Ty>> {
        match t {
            Ty::Adt(id, args) if !self.adts[*id as usize].is_enum() => {
                Some(self.struct_fields(*id, args))
            }
            Ty::Tuple(ts) => Some(ts.clone()),
            Ty::Closure(id) => Some(self.closures[*id as usize].fields.clone()),
            _ => None,
        }
    }

    /// Parameter types, return type and FnMut-ness of a callable type.
    pub fn callable_sig(&self, t: &Ty) -> Option<(Vec<Ty>, Ty, u8)> {
        match t {
            Ty::Closure(id) => {
                let c = &self.closures[*id as usize];
                Some((c.params.clone(), c.ret.clone(), c.kind))
            }
            Ty::FnPtr(ps, r) => Some((ps.clone(), (**r).clone(), 0)),
            // `dyn Fn(A) -> R`, and a `Box` of one
            Ty::Dyn(d) => match &d.base {
                DynBase::Fn(k, ps, r) => Some((ps.clone(), r.clone(), *k)),
                DynBase::Trait(_) => None,
            },
            Ty::Adt(id, args) if self.adts[*id as usize].name == "Box" => match args.first() {
                Some(d @ Ty::Dyn(_)) => self.callable_sig(d),
                _ => None,
            },
            _ => None,
        }
    }

    /// Can a value of type `t` hold references (and so keep borrows alive)?
    /// Looks through struct/enum fields and closure captures.
    /// Could a value of type `container` hold a reference into a value of
    /// type `t` (to `t` itself or to anything it owns)? False only when
    /// that is certain, e.g. a `Vec<&String>` and a closure.
    pub fn may_hold_ref_into(&self, container: &Ty, t: &Ty) -> bool {
        let mut targets = Vec::new();
        let mut owned = Vec::new();
        if !self.walk_owned(container, &mut owned, Some(&mut targets), 0) {
            return true;
        }
        let mut inside = Vec::new();
        if !self.walk_owned(t, &mut inside, None, 0) {
            return true;
        }
        targets
            .iter()
            .any(|w| inside.contains(w) || matches!(w, Ty::Str | Ty::Slice(_)))
    }

    /// Collect `t` and every type it owns (through fields, elements and raw
    /// pointers) into `out`, and the types it holds references to into
    /// `refs` (followed too). False if some part is unknown (a generic
    /// parameter, a trait object, a future).
    fn walk_owned(
        &self,
        t: &Ty,
        out: &mut Vec<Ty>,
        mut refs: Option<&mut Vec<Ty>>,
        depth: u32,
    ) -> bool {
        if depth > 64 {
            return false;
        }
        if out.contains(t) {
            return true;
        }
        out.push(t.clone());
        match t {
            Ty::Ref(w, _) => match refs {
                Some(r) => {
                    if !r.contains(w) {
                        r.push((**w).clone());
                    }
                    let mut inner = Vec::new();
                    self.walk_owned(w, &mut inner, Some(r), depth + 1)
                }
                // what a reference points to is not owned
                None => true,
            },
            Ty::Param(_) | Ty::Assoc(_) | Ty::Dyn(_) | Ty::Frame(_) => false,
            Ty::Array(e, _) | Ty::Slice(e) | Ty::Ptr(e) => self.walk_owned(e, out, refs, depth + 1),
            Ty::Tuple(ts) => ts
                .iter()
                .all(|e| self.walk_owned(e, out, refs.as_deref_mut(), depth + 1)),
            Ty::Closure(id) => self.closures[*id as usize]
                .fields
                .iter()
                .all(|e| self.walk_owned(e, out, refs.as_deref_mut(), depth + 1)),
            Ty::Adt(id, args) => {
                let a = &self.adts[*id as usize];
                a.fields
                    .iter()
                    .chain(a.variants.iter().flatten())
                    .all(|f| self.walk_owned(&f.subst(args), out, refs.as_deref_mut(), depth + 1))
            }
            _ => true,
        }
    }

    pub fn has_refs(&self, t: &Ty) -> bool {
        self.has_refs_depth(t, 0)
    }

    fn has_refs_depth(&self, t: &Ty, depth: u32) -> bool {
        self.has_refs_in(t, depth, &mut Vec::new())
    }

    /// `seen` holds the struct/enum instances being examined: a recursive
    /// type (`Node { next: Option<Box<Node>> }`) adds nothing new on a cycle.
    fn has_refs_in(&self, t: &Ty, depth: u32, seen: &mut Vec<Ty>) -> bool {
        if depth > 256 {
            return true;
        }
        match t {
            // a trait object may hold references
            Ty::Ref(..) | Ty::Dyn(_) => true,
            // a future holds its arguments
            Ty::Frame(id) => self.frames[*id as usize]
                .params
                .iter()
                .any(|t| self.has_refs_in(t, depth + 1, seen)),
            // memory owned through a raw pointer (a Vec's buffer) counts too
            Ty::Array(e, _) | Ty::Slice(e) | Ty::Ptr(e) => self.has_refs_in(e, depth + 1, seen),
            Ty::Tuple(ts) => ts.iter().any(|t| self.has_refs_in(t, depth + 1, seen)),
            Ty::Closure(id) => self.closures[*id as usize]
                .fields
                .iter()
                .any(|t| self.has_refs_in(t, depth + 1, seen)),
            Ty::Adt(id, args) => {
                if seen.contains(t) {
                    return false;
                }
                seen.push(t.clone());
                let a = &self.adts[*id as usize];
                let r = a
                    .fields
                    .iter()
                    .chain(a.variants.iter().flatten())
                    .any(|f| self.has_refs_in(&f.subst(args), depth + 1, seen));
                seen.pop();
                r
            }
            _ => false,
        }
    }

    /// Could code holding only a shared reference to a `t` change it? Only
    /// by writing through a raw pointer it reaches (interior mutability, as
    /// in `Channel`). False for plain data and plain references, such as a
    /// `&str`: what they point to cannot be written through them.
    /// Does a value of type `t` contain, inline or in memory it owns
    /// through raw pointers (a `Vec`'s buffer, a `Box`), a value of a type
    /// with interior mutability, which a shared borrow lets others change?
    pub fn interior_target(&self, t: &Ty) -> bool {
        self.interior_in(t, 0, &mut Vec::new())
    }

    fn interior_in(&self, t: &Ty, depth: u32, seen: &mut Vec<Ty>) -> bool {
        if depth > 256 {
            return true;
        }
        match t {
            Ty::Adt(id, args) => {
                if self.interior_mut.contains(id) {
                    return true;
                }
                if seen.contains(t) {
                    return false;
                }
                seen.push(t.clone());
                let a = &self.adts[*id as usize];
                let r = a
                    .fields
                    .iter()
                    .chain(a.variants.iter().flatten())
                    .any(|f| self.interior_in(&f.subst(args), depth + 1, seen));
                seen.pop();
                r
            }
            // a trait object may be anything (its methods may hand out a
            // `&Mutex` it holds)
            Ty::Dyn(_) => true,
            Ty::Ptr(e) | Ty::Array(e, _) | Ty::Slice(e) => self.interior_in(e, depth + 1, seen),
            Ty::Tuple(ts) => ts.iter().any(|t| self.interior_in(t, depth + 1, seen)),
            Ty::Closure(id) => self.closures[*id as usize]
                .fields
                .iter()
                .any(|t| self.interior_in(t, depth + 1, seen)),
            _ => false,
        }
    }

    pub fn mutable_behind_shared(&self, t: &Ty) -> bool {
        self.mutable_behind_in(t, 0, &mut Vec::new())
    }

    fn mutable_behind_in(&self, t: &Ty, depth: u32, seen: &mut Vec<Ty>) -> bool {
        if depth > 256 {
            return true;
        }
        match t {
            Ty::Param(_) | Ty::Assoc(_) | Ty::Dyn(_) | Ty::Frame(_) => true,
            // memory reached through a raw pointer matters only if it can
            // hold a reference (a `String`'s bytes cannot)
            Ty::Ptr(e) => self.has_refs(e) || self.mutable_behind_in(e, depth + 1, seen),
            Ty::Ref(e, _) | Ty::Array(e, _) | Ty::Slice(e) => {
                self.mutable_behind_in(e, depth + 1, seen)
            }
            Ty::Tuple(ts) => ts
                .iter()
                .any(|t| self.mutable_behind_in(t, depth + 1, seen)),
            Ty::Closure(id) => self.closures[*id as usize]
                .fields
                .iter()
                .any(|t| self.mutable_behind_in(t, depth + 1, seen)),
            Ty::Adt(id, args) => {
                // a `&self` method changes it through a raw pointer
                if self.interior_mut.contains(id) {
                    return true;
                }
                if seen.contains(t) {
                    return false;
                }
                seen.push(t.clone());
                let a = &self.adts[*id as usize];
                let r = a
                    .fields
                    .iter()
                    .chain(a.variants.iter().flatten())
                    .any(|f| self.mutable_behind_in(&f.subst(args), depth + 1, seen));
                seen.pop();
                r
            }
            _ => false,
        }
    }

    /// Can destroying a value of type `t` read data it borrows? True when a
    /// `drop` block can see the borrows. `Vec`, `Box` and `String` only free
    /// memory and destroy their elements, so they just pass the question on.
    pub fn drop_uses_borrows(&self, t: &Ty) -> bool {
        self.drop_uses_borrows_depth(t, 0)
    }

    fn drop_uses_borrows_depth(&self, t: &Ty, depth: u32) -> bool {
        self.drop_uses_in(t, depth, &mut Vec::new())
    }

    fn drop_uses_in(&self, t: &Ty, depth: u32, seen: &mut Vec<Ty>) -> bool {
        if depth > 256 {
            return true;
        }
        match t {
            Ty::Dyn(_) | Ty::Frame(_) => true,
            Ty::Array(e, _) | Ty::Ptr(e) => self.drop_uses_in(e, depth + 1, seen),
            Ty::Tuple(ts) => ts.iter().any(|t| self.drop_uses_in(t, depth + 1, seen)),
            Ty::Closure(id) => self.closures[*id as usize]
                .fields
                .iter()
                .any(|t| self.drop_uses_in(t, depth + 1, seen)),
            Ty::Adt(id, args) => {
                if seen.contains(t) {
                    return false;
                }
                let a = &self.adts[*id as usize];
                let trusted = self.modules[a.module as usize].is_std
                    && matches!(a.name.as_str(), "Vec" | "Box" | "String");
                if a.drop_impl.is_some() && !trusted && self.has_refs(t) {
                    return true;
                }
                seen.push(t.clone());
                let r = a
                    .fields
                    .iter()
                    .chain(a.variants.iter().flatten())
                    .any(|f| self.drop_uses_in(&f.subst(args), depth + 1, seen));
                seen.pop();
                r
            }
            _ => false,
        }
    }

    pub fn needs_drop(&self, t: &Ty) -> bool {
        self.needs_drop_depth(t, 0)
    }

    fn needs_drop_depth(&self, t: &Ty, depth: u32) -> bool {
        if depth > 64 {
            return false;
        }
        match t {
            Ty::Dyn(_) | Ty::Frame(_) => true,
            Ty::Array(e, n) => *n > 0 && self.needs_drop_depth(e, depth + 1),
            Ty::Tuple(ts) => ts.iter().any(|t| self.needs_drop_depth(t, depth + 1)),
            Ty::Closure(id) => self.closures[*id as usize]
                .fields
                .iter()
                .any(|t| self.needs_drop_depth(t, depth + 1)),
            Ty::Adt(id, args) => {
                let a = &self.adts[*id as usize];
                a.drop_impl.is_some()
                    || a.fields
                        .iter()
                        .chain(a.variants.iter().flatten())
                        .any(|f| self.needs_drop_depth(&f.subst(args), depth + 1))
            }
            _ => false,
        }
    }

    /// Make sure the user `drop` functions needed to destroy `t` are instantiated.
    pub fn ensure_drop(&mut self, t: &Ty) {
        if !self.needs_drop(t) {
            return;
        }
        match t {
            Ty::Array(e, _) => self.ensure_drop(e),
            Ty::Tuple(ts) => {
                for t in ts.clone() {
                    self.ensure_drop(&t);
                }
            }
            Ty::Closure(id) => {
                for t in self.closures[*id as usize].fields.clone() {
                    self.ensure_drop(&t);
                }
            }
            Ty::Adt(id, args) => {
                if let Some(iid) = self.adts[*id as usize].drop_impl {
                    if !self.drop_fns.contains_key(t) {
                        let fid = self.impls[iid as usize].drop_fn.unwrap();
                        let name = self.instance(FnKey {
                            fid,
                            targs: args.clone(),
                            self_ty: None,
                        });
                        self.drop_fns.insert(t.clone(), name);
                    }
                }
                let a = &self.adts[*id as usize];
                let inner: Vec<Ty> = a
                    .fields
                    .iter()
                    .chain(a.variants.iter().flatten())
                    .map(|f| f.subst(args))
                    .collect();
                for f in inner {
                    self.ensure_drop(&f);
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ traits/impls

    /// Does concrete type `t` implement trait `tid`?
    pub fn implements(&mut self, t: &Ty, tid: TraitId) -> bool {
        self.is_future_frame(t, tid) || self.find_trait_impl(t, tid).is_some()
    }

    /// Find the impl of `tid` for `t`, returning impl id and its generic args.
    pub fn find_trait_impl(&mut self, t: &Ty, tid: TraitId) -> Option<(ImplId, Vec<Ty>)> {
        self.find_trait_impl_args(t, tid, None)
    }

    /// Find the impl of `tid` (with trait arguments `targs`, or any) for `t`.
    pub fn find_trait_impl_args(
        &mut self,
        t: &Ty,
        tid: TraitId,
        targs: Option<&[Ty]>,
    ) -> Option<(ImplId, Vec<Ty>)> {
        for iid in 0..self.impls.len() {
            if self.impls[iid].trait_id != Some(tid) {
                continue;
            }
            if let Some(args) = self.match_impl_with(iid as ImplId, t, targs) {
                return Some((iid as ImplId, args));
            }
        }
        None
    }

    /// Every impl of `tid` for `t`, whatever the trait's arguments.
    pub fn trait_impls_for(&mut self, t: &Ty, tid: TraitId) -> Vec<(ImplId, Vec<Ty>)> {
        let mut out = Vec::new();
        for iid in 0..self.impls.len() {
            if self.impls[iid].trait_id != Some(tid) {
                continue;
            }
            if let Some(args) = self.match_impl_with(iid as ImplId, t, None) {
                out.push((iid as ImplId, args));
            }
        }
        out
    }

    /// Match an impl's self type against `t`; checks the impl's bounds.
    pub fn match_impl(&mut self, iid: ImplId, t: &Ty) -> Option<Vec<Ty>> {
        self.match_impl_with(iid, t, None)
    }

    /// `match_impl`, also matching the trait's arguments when given.
    pub fn match_impl_with(
        &mut self,
        iid: ImplId,
        t: &Ty,
        targs: Option<&[Ty]>,
    ) -> Option<Vec<Ty>> {
        let n = self.impls[iid as usize].generics.len();
        let mut slots = vec![None; n];
        if !match_template(&self.impls[iid as usize].self_ty, t, &mut slots) {
            return None;
        }
        if let Some(targs) = targs {
            let tpl = self.impls[iid as usize].trait_args.clone();
            if tpl.len() != targs.len() {
                return None;
            }
            for (p, a) in tpl.iter().zip(targs) {
                if !match_template(p, a, &mut slots) {
                    return None;
                }
            }
        }
        let args: Vec<Ty> = slots.into_iter().map(|s| s.unwrap_or(Ty::unit())).collect();
        // check bounds
        let generics = self.impls[iid as usize].generics.clone();
        let module = self.impls[iid as usize].module;
        let env = generic_env(&generics, &args);
        for (g, a) in generics.iter().zip(&args) {
            for b in &g.bounds {
                if !self.bound_holds(b, module, &env, a).unwrap_or(false) {
                    return None;
                }
            }
        }
        Some(args)
    }

    /// A prelude helper that only compiler-generated code calls (named
    /// `fmt__...`); user code cannot name it.
    pub fn is_internal_fn(&self, fid: FnId) -> bool {
        let f = &self.fns[fid as usize];
        Some(f.module) == self.prelude && is_internal_name(&f.decl.name.name)
    }

    /// Why no inherent method `name` applies to `t` when one exists but its
    /// impl's bounds fail: that bound's error.
    pub fn unmet_method_bound(&mut self, t: &Ty, name: &str, span: Span) -> Option<Diagnostic> {
        for iid in 0..self.impls.len() {
            let imp = &self.impls[iid];
            if imp.trait_id.is_some() || !imp.methods.contains_key(name) {
                continue;
            }
            let mut slots = vec![None; imp.generics.len()];
            if !match_template(&imp.self_ty, t, &mut slots) {
                continue;
            }
            let args: Vec<Ty> = slots.into_iter().map(|s| s.unwrap_or(Ty::unit())).collect();
            let generics = imp.generics.clone();
            let module = imp.module;
            if let Err(d) = self.check_bounds(&generics, &args, module, span) {
                return Some(d);
            }
        }
        None
    }

    /// Check `T: Bound` requirements of generic params with concrete args.
    pub fn check_bounds(
        &mut self,
        generics: &[GenericParam],
        args: &[Ty],
        module: ModId,
        span: Span,
    ) -> Result<()> {
        self.check_bounds_in(generics, args, module, span, Env::default())
    }

    /// `check_bounds` where the bounds may also mention names from `base`
    /// (the enclosing impl's generic parameters and `Self`).
    pub fn check_bounds_in(
        &mut self,
        generics: &[GenericParam],
        args: &[Ty],
        module: ModId,
        span: Span,
        base: Env,
    ) -> Result<()> {
        let mut env = base;
        env.names.extend(generic_env(generics, args).names);
        for (g, a) in generics.iter().zip(args) {
            for b in &g.bounds {
                if let TypeKind::FnTrait(bound_kind, ..) = &b.kind {
                    if !self.bound_holds(b, module, &env, a)? {
                        let want = self.fn_bound_str(b, module, &env)?;
                        let have = match self.callable_sig(a) {
                            Some((ps, r, m)) => format!(
                                "`{}({}){}`",
                                kind_name(m),
                                ps.iter()
                                    .map(|t| self.ty_str(t))
                                    .collect::<Vec<_>>()
                                    .join(", "),
                                if r.is_unit() {
                                    String::new()
                                } else {
                                    format!(" -> {}", self.ty_str(&r))
                                }
                            ),
                            None => format!("`{}`, which is not callable", self.ty_str(a)),
                        };
                        let have_kind = self.callable_sig(a).map(|s| s.2).unwrap_or(0);
                        let d = Diagnostic::new(
                            span,
                            format!(
                                "expected a callable `{}: {want}`, found {have}",
                                g.name.name
                            ),
                        )
                        .note(
                            b.span,
                            format!("required by this bound on `{}`", g.name.name),
                        );
                        return Err(if have_kind > *bound_kind && have_kind == 2 {
                            d.help("the closure moves a captured value out, which makes it `FnOnce`: it can be called only once; require `FnOnce` in the bound, or clone the value inside the closure")
                        } else if have_kind > *bound_kind {
                            d.help("the closure changes a variable it captures, which makes it `FnMut`; require `FnMut` in the bound (and call it through a `mut` binding)")
                        } else {
                            d
                        });
                    }
                    continue;
                }
                let (tid, targs) =
                    self.resolve_trait_with_args(b, module, &env, Some(a.clone()))?;
                if !self.is_future_frame(a, tid)
                    && self.find_trait_impl_args(a, tid, Some(&targs)).is_none()
                {
                    let tys = self.ty_str(a);
                    let tname = self.trait_str(tid, &targs);
                    // thread safety: say which part is not, and why
                    let send = self.prelude_trait("Send") == Some(tid);
                    if send || self.prelude_trait("Sync") == Some(tid) {
                        let why = self.auto_why(a, send);
                        let thread_result = self.modules[module as usize].path == "std.thread"
                            && g.name.name == "T";
                        let what = if matches!(a, Ty::Closure(_)) {
                            "this closure cannot run on another thread".to_string()
                        } else if thread_result {
                            format!("a thread cannot return `{tys}`")
                        } else if send {
                            format!("`{tys}` cannot be sent to another thread")
                        } else {
                            format!("`{tys}` cannot be shared between threads")
                        };
                        let tail = if matches!(a, Ty::Closure(_)) {
                            String::new()
                        } else if thread_result {
                            " (what a thread returns goes back to the thread that joins it)"
                                .to_string()
                        } else {
                            format!(" (`{tname}` is required by `{}: {tname}`)", g.name.name)
                        };
                        // the way out, `unsafe impl`, is help
                        let (why, help) = match why.find("; if `") {
                            Some(i) => (why[..i].to_string(), Some(why[i + 2..].to_string())),
                            None => (why, None),
                        };
                        let d = Diagnostic::new(span, format!("{what}: {why}{tail}"));
                        return Err(match help {
                            Some(h) => d.help(h),
                            None => d,
                        });
                    }
                    let d = Diagnostic::new(span, format!("the trait `{tname}` is not implemented for `{tys}` (required by `{}: {tname}`)", g.name.name))
                        .note(b.span, format!("required by this bound on `{}`", g.name.name));
                    return Err(self.impl_help(d, a, tid));
                }
                if let Some((name, want, have)) =
                    self.assoc_mismatch(b, tid, &targs, module, &env, a, span)?
                {
                    let tys = self.ty_str(a);
                    return Err(Diagnostic::new(span, format!("`{tys}.{name}` is `{have}`, but the bound `{}: ...<{name} = {want}>` requires `{want}`", g.name.name)));
                }
            }
        }
        Ok(())
    }

    /// Does `arg` satisfy bound `b` (a trait or an `Fn(...)`/`FnMut(...)` bound)?
    pub fn bound_holds(
        &mut self,
        b: &TypeExpr,
        module: ModId,
        env: &Env,
        arg: &Ty,
    ) -> Result<bool> {
        if let TypeKind::FnTrait(bound_kind, ps, r) = &b.kind {
            let Some((aps, ar, akind)) = self.callable_sig(arg) else {
                return Ok(false);
            };
            let ps: Vec<Ty> = ps
                .iter()
                .map(|t| self.resolve_type(t, module, env))
                .collect::<Result<_>>()?;
            let r = match r {
                Some(r) => self.resolve_type(r, module, env)?,
                None => Ty::unit(),
            };
            return Ok(ps == aps && r == ar && akind <= *bound_kind);
        }
        let (tid, targs) = self.resolve_trait_with_args(b, module, env, Some(arg.clone()))?;
        let implemented = self.is_future_frame(arg, tid)
            || self.find_trait_impl_args(arg, tid, Some(&targs)).is_some();
        if !implemented {
            return Ok(false);
        }
        Ok(self
            .assoc_mismatch(b, tid, &targs, module, env, arg, b.span)?
            .is_none())
    }

    /// The first `Name = T` in bound `b` that `arg` does not satisfy, as
    /// (name, wanted type, actual type).
    #[allow(clippy::too_many_arguments)]
    fn assoc_mismatch(
        &mut self,
        b: &TypeExpr,
        tid: TraitId,
        targs: &[Ty],
        module: ModId,
        env: &Env,
        arg: &Ty,
        span: Span,
    ) -> Result<Option<(String, String, String)>> {
        let TypeKind::Path(_, args) = &b.kind else {
            return Ok(None);
        };
        for a in args {
            let TypeKind::AssocEq(name, want) = &a.kind else {
                continue;
            };
            let declared = self.traits[tid as usize]
                .decl
                .assoc_types
                .iter()
                .any(|x| x.name.name == name.name);
            if !declared && !(self.is_future_frame(arg, tid) && name.name == "Output") {
                let tn = self.traits[tid as usize].name.clone();
                return Err(Diagnostic::new(
                    name.span,
                    format!("trait `{tn}` has no associated type `{}`", name.name),
                ));
            }
            let want = self.resolve_type(want, module, env)?;
            let have = self.project(arg, Some((tid, targs.to_vec())), &name.name, span)?;
            if want != have {
                return Ok(Some((
                    name.name.clone(),
                    self.ty_str(&want),
                    self.ty_str(&have),
                )));
            }
        }
        Ok(None)
    }

    // ------------------------------------------------------ associated types

    /// Resolve associated types (`T.Item`) whose base type is now known.
    pub fn normalize(&mut self, t: &Ty, span: Span) -> Result<Ty> {
        if !t.has_assoc() {
            return Ok(t.clone());
        }
        Ok(match t {
            Ty::Assoc(a) => {
                let base = self.normalize(&a.base, span)?;
                let tr = match &a.tr {
                    Some((id, ts)) => Some((
                        *id,
                        ts.iter()
                            .map(|t| self.normalize(t, span))
                            .collect::<Result<Vec<_>>>()?,
                    )),
                    None => None,
                };
                let open = base.has_params()
                    || tr
                        .as_ref()
                        .is_some_and(|(_, ts)| ts.iter().any(|t| t.has_params()));
                if open {
                    return Ok(Ty::Assoc(Box::new(crate::types::AssocTy {
                        base,
                        tr,
                        name: a.name.clone(),
                    })));
                }
                self.project(&base, tr, &a.name, span)?
            }
            Ty::Ref(t, m) => Ty::Ref(Box::new(self.normalize(t, span)?), *m),
            Ty::Ptr(t) => Ty::Ptr(Box::new(self.normalize(t, span)?)),
            Ty::Array(t, n) => Ty::Array(Box::new(self.normalize(t, span)?), *n),
            Ty::Slice(t) => Ty::Slice(Box::new(self.normalize(t, span)?)),
            Ty::Tuple(ts) => Ty::Tuple(
                ts.iter()
                    .map(|t| self.normalize(t, span))
                    .collect::<Result<_>>()?,
            ),
            Ty::Adt(id, ts) => Ty::Adt(
                *id,
                ts.iter()
                    .map(|t| self.normalize(t, span))
                    .collect::<Result<_>>()?,
            ),
            Ty::FnPtr(ps, r) => Ty::FnPtr(
                ps.iter()
                    .map(|t| self.normalize(t, span))
                    .collect::<Result<_>>()?,
                Box::new(self.normalize(r, span)?),
            ),
            _ => t.clone(),
        })
    }

    /// The associated type `name` of the concrete type `base` (in trait
    /// `tr`, when given).
    pub fn project(
        &mut self,
        base: &Ty,
        tr: Option<(TraitId, Vec<Ty>)>,
        name: &str,
        span: Span,
    ) -> Result<Ty> {
        // an `async fn`'s future: its `Output` is the function's return type
        if let Ty::Frame(id) = base {
            if name == "Output" {
                return Ok(self.frames[*id as usize].output.clone());
            }
        }
        let mut found: Vec<(ImplId, Vec<Ty>)> = Vec::new();
        for iid in 0..self.impls.len() {
            let Some(tid) = self.impls[iid].trait_id else {
                continue;
            };
            if let Some((want, _)) = &tr {
                if *want != tid {
                    continue;
                }
            }
            let declares = self.traits[tid as usize]
                .decl
                .assoc_types
                .iter()
                .any(|a| a.name.name == name);
            if !declares {
                continue;
            }
            let targs = tr.as_ref().map(|(_, a)| a.clone());
            if let Some(args) = self.match_impl_with(iid as ImplId, base, targs.as_deref()) {
                found.push((iid as ImplId, args));
            }
        }
        let bs = self.ty_str(base);
        if found.is_empty() {
            return Err(Diagnostic::new(
                span,
                match &tr {
                    Some((tid, ts)) => format!(
                        "`{bs}` does not implement `{}`, so it has no associated type `{name}`",
                        self.trait_str(*tid, ts)
                    ),
                    None => format!("`{bs}` has no associated type `{name}`"),
                },
            ));
        }
        if found.len() > 1 {
            let tids: Vec<TraitId> = found
                .iter()
                .filter_map(|(i, _)| self.impls[*i as usize].trait_id)
                .collect();
            if tids.iter().any(|t| *t != tids[0]) {
                return Err(Diagnostic::new(span, format!("`{bs}.{name}` is ambiguous: more than one trait implemented by `{bs}` has an associated type `{name}`")));
            }
            return Err(Diagnostic::new(
                span,
                format!(
                    "`{bs}.{name}` is ambiguous: `{bs}` implements `{}` more than once",
                    self.traits[tids[0] as usize].name
                ),
            ));
        }
        let (iid, args) = found.remove(0);
        self.assoc_depth += 1;
        if self.assoc_depth > 64 {
            self.assoc_depth = 0;
            return Err(Diagnostic::new(
                span,
                format!("`{bs}.{name}` refers to itself"),
            ));
        }
        let r = self.impl_assoc(iid, &args, base, name, span);
        self.assoc_depth -= 1;
        r
    }

    /// Associated type `name` from impl `iid` (or its trait's default).
    fn impl_assoc(
        &mut self,
        iid: ImplId,
        args: &[Ty],
        base: &Ty,
        name: &str,
        span: Span,
    ) -> Result<Ty> {
        let im = &self.impls[iid as usize];
        let tid = im.trait_id.unwrap();
        let trait_args: Vec<Ty> = im.trait_args.iter().map(|t| t.subst(args)).collect();
        let module = im.module;
        let given = im
            .assoc
            .iter()
            .find(|(n, _)| n.name == name)
            .map(|(_, t)| t.clone());
        let generics = im.generics.clone();
        if let Some(te) = given {
            let mut env = generic_env(&generics, args);
            env.self_ty = Some(base.clone());
            env.cur_trait = Some((tid, trait_args));
            let t = self.resolve_type(&te, module, &env)?;
            return self.normalize(&t, span);
        }
        let tdecl = self.traits[tid as usize].decl.clone();
        let tmodule = self.traits[tid as usize].module;
        let Some(d) = tdecl
            .assoc_types
            .iter()
            .find(|a| a.name.name == name)
            .and_then(|a| a.default.clone())
        else {
            return Err(Diagnostic::new(
                span,
                format!("missing associated type `{name}`"),
            ));
        };
        let mut env = generic_env(&tdecl.generics.params, &trait_args);
        env.self_ty = Some(base.clone());
        env.cur_trait = Some((tid, trait_args));
        let t = self.resolve_type(&d, tmodule, &env)?;
        self.normalize(&t, span)
    }

    fn fn_bound_str(&mut self, b: &TypeExpr, module: ModId, env: &Env) -> Result<String> {
        let TypeKind::FnTrait(bound_kind, ps, r) = &b.kind else {
            return Ok(String::new());
        };
        let ps: Vec<String> = ps
            .iter()
            .map(|t| self.resolve_type(t, module, env).map(|t| self.ty_str(&t)))
            .collect::<Result<_>>()?;
        let r = match r {
            Some(r) => {
                let t = self.resolve_type(r, module, env)?;
                self.ty_str(&t)
            }
            None => "()".into(),
        };
        let r = if r == "()" {
            String::new()
        } else {
            format!(" -> {r}")
        };
        Ok(format!("{}({}){r}", kind_name(*bound_kind), ps.join(", ")))
    }

    // ------------------------------------------------------------- instances

    /// Get (or schedule) the instance for `key`, returning its symbol name.
    pub fn instance(&mut self, key: FnKey) -> String {
        if let Some(n) = self.instances.get(&key) {
            return n.clone();
        }
        let f = &self.fns[key.fid as usize];
        let name = if f.decl.is_export || (f.decl.body.is_none()) {
            f.decl.name.name.clone()
        } else {
            let mpath = &self.modules[f.module as usize].path;
            let owner = match f.owner {
                FnOwner::Free => String::new(),
                FnOwner::Impl(iid) => {
                    let im = &self.impls[iid as usize];
                    let n = im.generics.len();
                    let self_ty = im.self_ty.subst(&key.targs[..n.min(key.targs.len())]);
                    let tr = match im.trait_id {
                        Some(t) => {
                            let targs: Vec<String> = im
                                .trait_args
                                .iter()
                                .map(|a| {
                                    self.ty_mangle(&a.subst(&key.targs[..n.min(key.targs.len())]))
                                })
                                .collect();
                            if targs.is_empty() {
                                format!(" as {}", self.traits[t as usize].name)
                            } else {
                                format!(" as {}<{}>", self.traits[t as usize].name, targs.join(","))
                            }
                        }
                        None => String::new(),
                    };
                    format!("<{}{}>.", self.ty_mangle(&self_ty), tr)
                }
                FnOwner::Trait(tid) => {
                    format!(
                        "<{} as {}>.",
                        self.ty_mangle(key.self_ty.as_ref().unwrap()),
                        self.traits[tid as usize].name
                    )
                }
            };
            let fn_targs = match f.owner {
                FnOwner::Impl(iid) => {
                    &key.targs[self.impls[iid as usize].generics.len().min(key.targs.len())..]
                }
                _ => &key.targs[..],
            };
            let targs = if fn_targs.is_empty() {
                String::new()
            } else {
                format!(
                    "<{}>",
                    fn_targs
                        .iter()
                        .map(|t| self.ty_mangle(t))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            };
            if owner.is_empty() {
                format!("{}.{}{}", mpath, f.decl.name.name, targs)
            } else {
                format!("{}{}{}", owner, f.decl.name.name, targs)
            }
        };
        self.instances.insert(key.clone(), name.clone());
        if self.fns[key.fid as usize].decl.body.is_some() {
            self.queue.push_back((key, name.clone()));
        }
        name
    }

    fn drain_queue(&mut self) {
        // runaway instantiation shows as one generic function instantiated
        // again and again (a program may have any number of functions)
        let mut per_fn: HashMap<FnId, u32> = HashMap::new();
        while let Some((key, name)) = self.queue.pop_front() {
            let count = per_fn.entry(key.fid).or_insert(0);
            *count += 1;
            // a type nested this deeply, or this large, only comes from
            // instantiating without end (each step wrapping the last type,
            // or doubling it: `f((x, x))`)
            let too_deep =
                key.targs.iter().chain(key.self_ty.iter()).any(|t| {
                    t.depth() > MAX_TYPE_DEPTH || t.size_up_to(MAX_TYPE_SIZE) > MAX_TYPE_SIZE
                });
            if *count > 5000 || too_deep {
                let span = self.fns[key.fid as usize].decl.name.span;
                self.error(Diagnostic::new(
                    span,
                    "too many generic instantiations (infinitely recursive generic function?)",
                ));
                return;
            }
            let checked = match self.prechecked.remove(&key) {
                Some(Some(r)) => Ok(r),
                // checked early and failed; the error was reported then
                Some(None) => continue,
                None => expr::check_fn(self, &key, name),
            };
            match checked {
                Ok((f, closures)) => {
                    // a function and the closures defined in it
                    for mut f in std::iter::once(f).chain(closures) {
                        f.body = spill::spill_exits(f.body, &mut f.locals);
                        let mut tys = Vec::new();
                        for l in &f.locals {
                            tys.push(l.ty.clone());
                        }
                        collect_expr_tys(&f.body, &mut tys);
                        for t in tys {
                            self.ensure_drop(&t);
                        }
                        self.out_funcs.push(f);
                    }
                }
                Err(d) => self.error(d),
            }
        }
        // an async fn whose future would contain itself has no finite size
        let frame_locals: HashMap<u32, Vec<Ty>> = self
            .out_funcs
            .iter()
            .filter_map(|f| {
                f.async_frame
                    .map(|(id, _)| (id, f.locals.iter().map(|l| l.ty.clone()).collect()))
            })
            .collect();
        for (&id, _) in frame_locals.iter() {
            let mut seen = Vec::new();
            if self.frame_reaches(&Ty::Frame(id), id, &frame_locals, &mut seen, true) {
                let fid = self.frames[id as usize].key.fid;
                if fid == u32::MAX {
                    let f = self
                        .out_funcs
                        .iter()
                        .find(|f| f.async_frame.map(|a| a.0) == Some(id));
                    let sp = f.map(|f| f.span).unwrap_or_default();
                    self.error(Diagnostic::new(
                        sp,
                        "this `async` block's future would contain itself",
                    ));
                    return;
                }
                let d = &self.fns[fid as usize].decl;
                let (n, sp) = (d.name.name.clone(), d.name.span);
                self.error(Diagnostic::new(sp, format!("recursive `async fn` `{n}`: its future would contain itself and have no finite size; make the recursive call in a plain function, or restructure it as a loop")));
                return;
            }
        }
        // Borrow checking runs once every function is known, so calls can use
        // what each callee's result borrows from.
        self.summaries = crate::borrowck::summaries(self, &self.out_funcs);
        // a future's `poll(&mut frame, cx)` result holds what the frame holds
        for f in &self.frames {
            self.summaries
                .insert(f.name.clone(), [(0, true)].into_iter().collect());
        }
        self.storing = crate::borrowck::storing_fns(&self.out_funcs);
        // a frame keeps the `cx` of the current poll only until it returns
        for f in &self.frames {
            self.storing.remove(&f.name);
        }
        self.interior_mut = crate::borrowck::interior_mut_adts(&self.out_funcs);
        for i in 0..self.out_funcs.len() {
            if let Err(ds) = crate::borrowck::check(self, &self.out_funcs[i]) {
                // a problem found inside a standard library function, caused
                // by what the user passed it: at the user's call
                let site = self.call_sites.get(&self.out_funcs[i].name).copied();
                for mut d in ds {
                    let in_std = self
                        .modules
                        .iter()
                        .any(|m| m.is_std && m.file == d.span.file);
                    if let (true, Some(site)) = (in_std, site) {
                        d.span = site;
                        d.notes.retain(|(sp, _)| {
                            !self.modules.iter().any(|m| m.is_std && m.file == sp.file)
                        });
                    }
                    self.diags.push(d);
                }
            }
        }
    }

    /// The concrete return type of an `-> impl Trait` instance: its body is
    /// checked now (once) to find it.
    pub fn opaque_ty(&mut self, key: &FnKey, name: &str, span: Span) -> Result<Ty> {
        if let Some(t) = self.opaque.get(key) {
            return Ok(t.clone());
        }
        if !self.opaque_busy.insert(key.clone()) {
            return Err(Diagnostic::new(
                span,
                "a function returning `impl Trait` cannot call itself before its type is known",
            ));
        }
        let r = expr::check_fn(self, key, name.to_string());
        self.opaque_busy.remove(key);
        match r {
            Ok((f, closures)) => {
                let t = f.ret.clone();
                self.opaque.insert(key.clone(), t.clone());
                self.prechecked.insert(key.clone(), Some((f, closures)));
                Ok(t)
            }
            Err(d) => {
                self.prechecked.insert(key.clone(), None);
                Err(d)
            }
        }
    }

    // ---------------------------------------------------------------- async

    /// The frame type of `async fn` instance `key`.
    pub fn frame_for(&mut self, key: &FnKey, name: &str, output: Ty, params: Vec<Ty>) -> u32 {
        if let Some(&id) = self.frame_index.get(key) {
            return id;
        }
        let id = self.frames.len() as u32;
        self.frames.push(FrameDef {
            key: key.clone(),
            name: name.to_string(),
            output,
            params,
            held: None,
        });
        self.frame_index.insert(key.clone(), id);
        id
    }

    /// Record what frame `id` keeps across its `.await`s, from its finished
    /// `poll` function.
    pub fn set_frame_held(&mut self, id: u32, f: &xir::Func) {
        let (_, cx) = f.async_frame.unwrap();
        let held = suspend::held_across_suspends(&f.body, &f.params, cx);
        let mut v: Vec<(String, Ty)> = Vec::new();
        for &l in f.params.iter().chain(held.iter()) {
            let local = &f.locals[l as usize];
            let name = if local.synthetic || local.name.contains('#') {
                String::new()
            } else {
                local.name.clone()
            };
            if !v.iter().any(|(n, t)| *n == name && *t == local.ty) {
                v.push((name, local.ty.clone()));
            }
        }
        self.frames[id as usize].held = Some(v);
    }

    /// What frame `id` holds (see `FrameDef::held`). An `async fn`'s body is
    /// checked now if it has not been yet; until it is known (while it is
    /// being checked), only the arguments.
    fn frame_held(&mut self, id: u32) -> Vec<(String, Ty)> {
        if let Some(h) = &self.frames[id as usize].held {
            return h.clone();
        }
        let key = self.frames[id as usize].key.clone();
        let args = |ck: &Checker| -> Vec<(String, Ty)> {
            ck.frames[id as usize]
                .params
                .iter()
                .map(|t| (String::new(), t.clone()))
                .collect()
        };
        if key.fid == u32::MAX
            || self.frame_busy.contains(&id)
            || self.prechecked.contains_key(&key)
        {
            return args(self);
        }
        let name = self.frames[id as usize].name.clone();
        self.frame_busy.insert(id);
        let r = expr::check_fn(self, &key, name);
        self.frame_busy.remove(&id);
        match r {
            Ok((f, closures)) => {
                self.prechecked.insert(key, Some((f, closures)));
            }
            Err(d) => {
                self.error(d);
                self.prechecked.insert(key, None);
            }
        }
        match &self.frames[id as usize].held {
            Some(h) => h.clone(),
            None => args(self),
        }
    }

    /// Does `t` contain frame `target` by value (through other frames' locals)?
    fn frame_reaches(
        &self,
        t: &Ty,
        target: u32,
        locals: &HashMap<u32, Vec<Ty>>,
        seen: &mut Vec<Ty>,
        root: bool,
    ) -> bool {
        if *t == Ty::Frame(target) && !root {
            return true;
        }
        if seen.contains(t) {
            return false;
        }
        match t {
            Ty::Frame(id) => {
                if *id == target && !root {
                    return true;
                }
                seen.push(t.clone());
                let r = locals
                    .get(id)
                    .map(|ls| ls.clone())
                    .unwrap_or_default()
                    .iter()
                    .any(|l| self.frame_reaches(l, target, locals, seen, false));
                r
            }
            Ty::Array(e, _) => self.frame_reaches(e, target, locals, seen, false),
            Ty::Tuple(ts) => ts
                .iter()
                .any(|x| self.frame_reaches(x, target, locals, seen, false)),
            Ty::Closure(id) => self.closures[*id as usize]
                .fields
                .clone()
                .iter()
                .any(|x| self.frame_reaches(x, target, locals, seen, false)),
            Ty::Adt(id, args) => {
                seen.push(t.clone());
                let a = &self.adts[*id as usize];
                let fs: Vec<Ty> = a
                    .fields
                    .iter()
                    .chain(a.variants.iter().flatten())
                    .map(|f| f.subst(args))
                    .collect();
                fs.iter()
                    .any(|x| self.frame_reaches(x, target, locals, seen, false))
            }
            _ => false,
        }
    }

    /// Can a value of type `t` contain an `adt` (directly, in fields, behind
    /// references or pointers)?
    pub fn mentions_adt(&self, t: &Ty, adt: AdtId) -> bool {
        let mut seen = Vec::new();
        self.mentions_adt_in(t, adt, &mut seen)
    }

    fn mentions_adt_in(&self, t: &Ty, adt: AdtId, seen: &mut Vec<Ty>) -> bool {
        if seen.contains(t) {
            return false;
        }
        match t {
            Ty::Adt(id, args) => {
                if *id == adt {
                    return true;
                }
                seen.push(t.clone());
                let a = &self.adts[*id as usize];
                let fs: Vec<Ty> = a
                    .fields
                    .iter()
                    .chain(a.variants.iter().flatten())
                    .map(|f| f.subst(args))
                    .collect();
                fs.iter().any(|f| self.mentions_adt_in(f, adt, seen))
            }
            Ty::Ref(e, _) | Ty::Ptr(e) | Ty::Array(e, _) | Ty::Slice(e) => {
                self.mentions_adt_in(e, adt, seen)
            }
            Ty::Tuple(ts) => ts.iter().any(|x| self.mentions_adt_in(x, adt, seen)),
            Ty::Closure(id) => self.closures[*id as usize]
                .fields
                .iter()
                .any(|x| self.mentions_adt_in(x, adt, seen)),
            Ty::Frame(id) => self.frames[*id as usize]
                .params
                .iter()
                .any(|x| self.mentions_adt_in(x, adt, seen)),
            // a trait object could be anything
            Ty::Dyn(_) => true,
            _ => false,
        }
    }

    pub fn prelude_trait(&self, name: &str) -> Option<TraitId> {
        let p = self.prelude?;
        match self.modules[p as usize].scope.get(name).map(|b| b.def) {
            Some(Def::Trait(t)) => Some(t),
            _ => None,
        }
    }

    pub fn prelude_adt(&self, name: &str) -> Option<AdtId> {
        let p = self.prelude?;
        match self.modules[p as usize].scope.get(name).map(|b| b.def) {
            Some(Def::Adt(t)) => Some(t),
            _ => None,
        }
    }

    /// Traits the compiler implements itself: `Future` for the futures of
    /// `async fn`s, and `Copy` for the copy types.
    fn is_future_frame(&mut self, t: &Ty, tid: TraitId) -> bool {
        if matches!(t, Ty::Frame(_)) && self.prelude_trait("Future") == Some(tid) {
            return true;
        }
        if self.prelude_trait("Copy") == Some(tid) {
            return self.is_copy(t);
        }
        if self.prelude_trait("Send") == Some(tid) {
            return self.auto_trait(t, true);
        }
        if self.prelude_trait("Sync") == Some(tid) {
            return self.auto_trait(t, false);
        }
        false
    }

    /// Is `t` `Send` (`send`) or `Sync`? An `unsafe impl` says so; otherwise
    /// a type is when all its parts are. Raw pointers and trait objects are
    /// neither. A type that refers back to itself is assumed to be, at that
    /// point (the usual rule for such cycles).
    pub fn auto_trait(&mut self, t: &Ty, send: bool) -> bool {
        let key = (t.clone(), send);
        if let Some(&r) = self.auto_cache.get(&key) {
            return r;
        }
        if self.auto_stack.contains(&key) {
            return true;
        }
        self.auto_stack.push(key.clone());
        let name = if send { "Send" } else { "Sync" };
        let explicit = match self.prelude_trait(name) {
            Some(tid) => self.find_trait_impl(t, tid).is_some(),
            None => false,
        };
        let r = explicit || self.auto_parts(t, send);
        self.auto_stack.pop();
        if self.auto_stack.is_empty() {
            self.auto_cache.insert(key, r);
        }
        r
    }

    /// Why `t` is not `Send` (`send`) or `Sync`: the first part that is
    /// not, down to the raw pointer or trait object, and how to fix it.
    pub fn auto_why(&mut self, t: &Ty, send: bool) -> String {
        let mut seen = Vec::new();
        self.auto_why_in(t, send, &mut seen)
    }

    /// A type for a message: futures and closures by what they are, not by
    /// their internal names.
    fn describe_ty(&self, t: &Ty) -> String {
        match t {
            Ty::Frame(_) => "a future".into(),
            Ty::Closure(_) => "a closure".into(),
            _ => format!("type `{}`", self.ty_str(t)),
        }
    }

    fn auto_why_in(&mut self, t: &Ty, send: bool, seen: &mut Vec<(Ty, bool)>) -> String {
        let ts = self.ty_str(t);
        let tr = if send { "Send" } else { "Sync" };
        let key = (t.clone(), send);
        if seen.contains(&key) {
            return format!("`{ts}` is not `{tr}`");
        }
        seen.push(key);
        match t {
            Ty::Ptr(_) => format!("`{ts}` is a raw pointer, which the compiler cannot check"),
            Ty::Dyn(d) => {
                let fix = self.dyn_with(d, send);
                format!("`{ts}` is a trait object, which may hold anything (`{fix}` would only hold `{tr}` values)")
            }
            Ty::Ref(inner, m) => {
                let inner_send = send && *m;
                let is = if inner_send { "Send" } else { "Sync" };
                let rest = self.auto_why_in(inner, inner_send, seen);
                if inner_send {
                    format!(
                        "`{ts}` gives exclusive access to `{}`, which must be `Send`, and {rest}",
                        self.ty_str(inner)
                    )
                } else {
                    format!(
                        "`{ts}` shares `{}`, which must be `{is}`, and {rest}",
                        self.ty_str(inner)
                    )
                }
            }
            Ty::Closure(id) => {
                let c = &self.closures[*id as usize];
                let by_ref = !c.is_move;
                let parts: Vec<(String, Ty)> = c
                    .names
                    .iter()
                    .cloned()
                    .zip(c.fields.iter().cloned())
                    .collect();
                for (n, f) in parts {
                    if self.auto_trait(&f, send) {
                        continue;
                    }
                    // a variable used by reference: talk about the variable itself
                    if let (true, Ty::Ref(inner, m)) = (by_ref, &f) {
                        let inner = (**inner).clone();
                        let need_send = send && *m;
                        let rest = self.auto_why_in(&inner, need_send, seen);
                        let how = if need_send {
                            "changes it there, so it must be `Send`"
                        } else {
                            "uses it there while this thread can too, so it must be `Sync`"
                        };
                        return format!(
                            "it borrows `{n}` ({}) and {how}; {rest}",
                            self.describe_ty(&inner)
                        );
                    }
                    let why = self.auto_why_in(&f, send, seen);
                    return format!("it takes `{n}` ({}), and {why}", self.describe_ty(&f));
                }
                format!("a closure it uses is not `{tr}`")
            }
            Ty::Frame(id) => {
                let id = *id;
                let block = self.frames[id as usize].key.fid == u32::MAX;
                let ps = self.frames[id as usize].params.clone();
                // the arguments (or the block's environment) first
                for p in &ps {
                    if !self.auto_trait(p, send) {
                        let why = self.auto_why_in(p, send, seen);
                        let holds = if block {
                            "an `async` block's future holds what the block uses"
                        } else {
                            "an `async fn`'s future holds its arguments"
                        };
                        return format!("{holds}, and {why}");
                    }
                }
                for (n, t) in self.frame_held(id) {
                    if self.auto_trait(&t, send) {
                        continue;
                    }
                    let why = self.auto_why_in(&t, send, seen);
                    let what = match (n.is_empty(), &t) {
                        (true, Ty::Closure(_) | Ty::Frame(_)) => self.describe_ty(&t),
                        (true, _) => format!("a value of type `{}`", self.ty_str(&t)),
                        (false, Ty::Closure(_) | Ty::Frame(_)) => {
                            format!("`{n}` ({})", self.describe_ty(&t))
                        }
                        (false, _) => format!("`{n}` (type `{}`)", self.ty_str(&t)),
                    };
                    return format!("the future keeps {what} across an `.await`, and {why}");
                }
                format!("this future is not `{tr}`")
            }
            Ty::Array(e, _) | Ty::Slice(e) => self.auto_why_in(&e.clone(), send, seen),
            Ty::Tuple(es) => {
                for e in es.clone() {
                    if !self.auto_trait(&e, send) {
                        return self.auto_why_in(&e, send, seen);
                    }
                }
                format!("`{ts}` is not `{tr}`")
            }
            Ty::Adt(id, args) => {
                let a = &self.adts[*id as usize];
                let name = a.name.clone();
                let is_std = self.modules[a.module as usize].is_std;
                if is_std && name == "MutexGuard" && send {
                    return format!("a `MutexGuard` must be dropped, which unlocks its mutex, by the thread that locked it");
                }
                // an `unsafe impl` whose bounds fail: the argument that
                // misses its bound (`Channel<T>` is `Sync` when `T: Send`)
                if let Some(tid) = self.prelude_trait(tr) {
                    for iid in 0..self.impls.len() {
                        if self.impls[iid].trait_id != Some(tid) {
                            continue;
                        }
                        let mut slots = Vec::new();
                        if !match_template(&self.impls[iid].self_ty, t, &mut slots) {
                            continue;
                        }
                        let generics = self.impls[iid].generics.clone();
                        let module = self.impls[iid].module;
                        for (g, a) in generics.iter().zip(slots.iter()) {
                            let Some(a) = a else { continue };
                            for b in &g.bounds {
                                let Ok(btid) = self.resolve_trait_ref(b, module) else {
                                    continue;
                                };
                                let need_send = if Some(btid) == self.prelude_trait("Send") {
                                    true
                                } else if Some(btid) == self.prelude_trait("Sync") {
                                    false
                                } else {
                                    continue;
                                };
                                // (the same trait: "holds" below says it)
                                if need_send != send && !self.auto_trait(a, need_send) {
                                    let why = self.auto_why_in(a, need_send, seen);
                                    let need = if need_send { "Send" } else { "Sync" };
                                    return format!(
                                        "`{ts}` is `{tr}` only when `{}` is `{need}`, and {why}",
                                        self.ty_str(a)
                                    );
                                }
                            }
                        }
                    }
                }
                // a generic argument first (`Vec<Shared>`: the `Shared`)
                for g in args.clone() {
                    if !self.auto_trait(&g, send) {
                        let why = self.auto_why_in(&g, send, seen);
                        return format!("`{ts}` holds `{}`, and {why}", self.ty_str(&g));
                    }
                }
                let a = &self.adts[*id as usize];
                let names = a.field_names();
                let vnames = a.variant_names();
                let fields: Vec<(String, Ty)> = if a.is_enum() {
                    a.variants
                        .iter()
                        .enumerate()
                        .flat_map(|(vi, fs)| {
                            let vn = vnames.get(vi).cloned().unwrap_or_default();
                            fs.iter()
                                .map(move |f| (format!("variant `{vn}`"), f.clone()))
                                .collect::<Vec<_>>()
                        })
                        .map(|(n, f)| (n, f.subst(args)))
                        .collect()
                } else {
                    a.fields
                        .iter()
                        .enumerate()
                        .map(|(i, f)| {
                            (
                                format!(
                                    "field `{}`",
                                    names.get(i).cloned().unwrap_or_else(|| i.to_string())
                                ),
                                f.subst(args),
                            )
                        })
                        .collect()
                };
                // a raw pointer or trait object right there explains it best:
                // look at those before following other fields
                let mut fields = fields;
                fields.sort_by_key(|(_, f)| !matches!(f, Ty::Ptr(_) | Ty::Dyn(_)));
                // a field that only leads back to a type being explained says
                // nothing: prefer one whose explanation reaches a cause
                let mut fallback: Option<String> = None;
                for (what, f) in fields {
                    if self.auto_trait(&f, send) {
                        continue;
                    }
                    let direct = matches!(f, Ty::Ptr(_) | Ty::Dyn(_));
                    if !direct {
                        let mut seen2 = seen.clone();
                        let inner = self.auto_why_in(&f, send, &mut seen2);
                        let msg = format!(
                            "`{name}` has the {what} of type `{}`, and {inner}",
                            self.ty_str(&f)
                        );
                        if inner.ends_with("is not `Send`") || inner.ends_with("is not `Sync`") {
                            fallback.get_or_insert(msg);
                            continue;
                        }
                        return msg;
                    }
                    let kind = if matches!(f, Ty::Ptr(_)) {
                        "a raw pointer"
                    } else {
                        "a trait object"
                    };
                    if is_std {
                        return format!(
                            "`{name}` holds {kind} (`{}`) and is not `{tr}`",
                            self.ty_str(&f)
                        );
                    }
                    if let Ty::Dyn(d) = &f {
                        let fix = self.dyn_with(d, send);
                        return format!(
                            "`{name}` has the {what}, a trait object `{}`, which may hold anything; to hold only `{tr}` values, make it `{fix}`",
                            self.ty_str(&f)
                        );
                    }
                    // with generics, the impl needs them to be thread-safe too
                    let (generics, for_generics) = if args.is_empty() {
                        (String::new(), String::new())
                    } else {
                        let ps: Vec<String> = self.adts[*id as usize]
                            .generics
                            .iter()
                            .map(|g| g.name.name.clone())
                            .collect();
                        let bs: Vec<String> = ps.iter().map(|p| format!("{p}: {tr}")).collect();
                        (
                            format!("<{}>", bs.join(", ")),
                            format!("<{}>", ps.join(", ")),
                        )
                    };
                    return format!(
                        "`{name}` has the {what}, {kind} `{}`; if `{name}` is in fact safe to {} between threads, say so with `unsafe impl{generics} {tr} for {name}{for_generics} {{}}`",
                        self.ty_str(&f),
                        if send { "move" } else { "share" }
                    );
                }
                fallback.unwrap_or_else(|| format!("`{ts}` is not `{tr}`"))
            }
            _ => format!("`{ts}` is not `{tr}`"),
        }
    }

    /// `dyn T` with `+ Send` (`send`) or `+ Sync` added, as text.
    fn dyn_with(&self, d: &DynTy, send: bool) -> String {
        let mut d = d.clone();
        if send {
            d.send = true;
        } else {
            d.sync = true;
        }
        self.ty_str(&Ty::Dyn(Box::new(d)))
    }

    fn auto_parts(&mut self, t: &Ty, send: bool) -> bool {
        match t {
            Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Never | Ty::Str | Ty::FnPtr(..) => true,
            // `&T` lets another thread read `T`: `T` must be `Sync`; `&mut T`
            // moves access to `T` itself
            Ty::Ref(inner, m) => {
                if send && *m {
                    self.auto_trait(inner, true)
                } else {
                    self.auto_trait(inner, false)
                }
            }
            // a trait object is what it promises: `dyn Shape + Send`
            Ty::Dyn(d) => {
                if send {
                    d.send
                } else {
                    d.sync
                }
            }
            Ty::Ptr(_) | Ty::Param(_) | Ty::Assoc(_) => false,
            Ty::Array(e, _) | Ty::Slice(e) => self.auto_trait(e, send),
            Ty::Tuple(ts) => ts.clone().iter().all(|e| self.auto_trait(e, send)),
            Ty::Closure(id) => {
                let fs = self.closures[*id as usize].fields.clone();
                fs.iter().all(|e| self.auto_trait(e, send))
            }
            // a future holds its arguments and whatever it keeps across an
            // `.await`, and moves to another thread only between polls
            Ty::Frame(id) => {
                let held = self.frame_held(*id);
                held.iter().all(|(_, e)| self.auto_trait(e, send))
            }
            Ty::Adt(id, args) => {
                let a = &self.adts[*id as usize];
                let parts: Vec<Ty> = a
                    .fields
                    .iter()
                    .chain(a.variants.iter().flatten())
                    .map(|f| f.subst(args))
                    .collect();
                parts.iter().all(|e| self.auto_trait(e, send))
            }
        }
    }

    // ------------------------------------------------------- trait objects

    /// The methods of `tid` and its supertraits, in vtable order.
    pub fn dyn_methods(&self, tid: TraitId) -> Vec<(TraitId, ast::FnDecl)> {
        let mut out: Vec<(TraitId, ast::FnDecl)> = Vec::new();
        let mut stack = vec![tid];
        let mut seen = Vec::new();
        while let Some(t) = stack.pop() {
            if seen.contains(&t) {
                continue;
            }
            seen.push(t);
            for m in &self.traits[t as usize].decl.methods {
                if !out.iter().any(|(_, o)| o.name.name == m.name.name) {
                    out.push((t, m.clone()));
                }
            }
            stack.extend(self.traits[t as usize].supertraits.iter().rev());
        }
        out
    }

    /// `dyn Trait + Send + Sync`, `dyn FnOnce(A) -> R + Send`: the trait (or
    /// closure signature) first, then the auto traits it promises.
    fn resolve_dyn(&mut self, bounds: &[TypeExpr], module: ModId, env: &Env) -> Result<Ty> {
        let first = &bounds[0];
        let base = match &first.kind {
            TypeKind::FnTrait(kind, ps, r) => {
                let ps = ps
                    .iter()
                    .map(|t| self.resolve_type(t, module, env))
                    .collect::<Result<Vec<_>>>()?;
                let r = match r {
                    Some(r) => self.resolve_type(r, module, env)?,
                    None => Ty::unit(),
                };
                DynBase::Fn(*kind, ps, r)
            }
            _ => {
                let tid = self.resolve_trait_ref(first, module)?;
                self.check_object_safe(tid, first.span)?;
                DynBase::Trait(tid)
            }
        };
        let (send, sync) = (self.prelude_trait("Send"), self.prelude_trait("Sync"));
        let mut d = DynTy {
            base,
            send: false,
            sync: false,
        };
        for b in &bounds[1..] {
            let tid = match &b.kind {
                TypeKind::Path(_, args) if args.is_empty() => {
                    self.resolve_trait_ref(b, module).ok()
                }
                _ => None,
            };
            match tid {
                Some(t) if Some(t) == send => d.send = true,
                Some(t) if Some(t) == sync => d.sync = true,
                _ => {
                    return Err(Diagnostic::new(
                        b.span,
                        "only `Send` and `Sync` can be added to a `dyn` type (`dyn Shape + Send`)",
                    ))
                }
            }
        }
        Ok(Ty::Dyn(Box::new(d)))
    }

    /// `dyn T` needs every method to be callable through a pointer.
    fn check_object_safe(&self, tid: TraitId, span: Span) -> Result<()> {
        let tr = &self.traits[tid as usize];
        let why = |m: &str| {
            Err(Diagnostic::new(
                span,
                format!("`{}` cannot be used as `dyn {}`: {m}", tr.name, tr.name),
            ))
        };
        if !tr.decl.generics.params.is_empty() {
            return why("it has generic parameters");
        }
        if !tr.decl.assoc_types.is_empty() {
            return why("it has associated types");
        }
        fn mentions_self(t: &TypeExpr) -> bool {
            match &t.kind {
                TypeKind::SelfType => true,
                TypeKind::Path(p, args) => p[0].name == "Self" || args.iter().any(mentions_self),
                TypeKind::Ref(_, i)
                | TypeKind::Ptr(i)
                | TypeKind::Slice(i)
                | TypeKind::Array(i, _) => mentions_self(i),
                TypeKind::Tuple(ts) => ts.iter().any(mentions_self),
                TypeKind::FnPtr(ps, r) | TypeKind::FnTrait(_, ps, r) => {
                    ps.iter().any(mentions_self) || r.as_deref().is_some_and(mentions_self)
                }
                _ => false,
            }
        }
        for (_, m) in self.dyn_methods(tid) {
            let n = &m.name.name;
            match m.self_param {
                Some((SelfKind::Ref | SelfKind::RefMut, _, _)) => {}
                Some(_) => return why(&format!("method `{n}` takes `self` by value")),
                None => return why(&format!("`{n}` is a static function (it takes no `self`)")),
            }
            if !m.generics.params.is_empty() {
                return why(&format!("method `{n}` is generic"));
            }
            if m.params.iter().any(|p| mentions_self(&p.ty))
                || m.ret.as_ref().is_some_and(mentions_self)
            {
                return why(&format!("method `{n}` mentions `Self`"));
            }
        }
        Ok(())
    }

    /// The vtable for concrete type `t` as `dyn tid`; returns its symbol.
    pub fn vtable(&mut self, t: &Ty, tid: TraitId, span: Span) -> Result<String> {
        let key = (t.clone(), tid);
        if let Some(i) = self.vtable_index.get(&key) {
            return Ok(self.vtables[*i].name.clone());
        }
        let methods = self.dyn_methods(tid);
        let mut names = Vec::new();
        for (mt, m) in &methods {
            let Some((iid, args)) = self.find_trait_impl(t, *mt) else {
                return Err(Diagnostic::new(
                    span,
                    format!(
                        "`{}` does not implement `{}`",
                        self.ty_str(t),
                        self.traits[*mt as usize].name
                    ),
                ));
            };
            let key = match self.impls[iid as usize].methods.get(&m.name.name) {
                Some(&fid) => FnKey {
                    fid,
                    targs: args,
                    self_ty: None,
                },
                None => FnKey {
                    fid: self.traits[*mt as usize].defaults[&m.name.name],
                    targs: Vec::new(),
                    self_ty: Some(t.clone()),
                },
            };
            names.push(self.instance(key));
        }
        self.ensure_drop(t);
        let name = format!(
            "vtable.<{} as {}>",
            self.ty_mangle(t),
            self.traits[tid as usize].name
        );
        self.vtable_index.insert(key, self.vtables.len());
        self.vtables.push(Vtable {
            name: name.clone(),
            ty: t.clone(),
            methods: names,
        });
        Ok(name)
    }

    /// The vtable of closure `cid` as a `dyn Fn` (`kind` 0), `dyn FnMut` (1)
    /// or `dyn FnOnce` (2): its drop glue and a call shim
    /// `(data: *Closure, args...) -> R`. The `FnOnce` shim moves the closure
    /// out of `data` (the caller frees the box without dropping it).
    pub fn closure_vtable(&mut self, cid: u32, kind: u8, span: Span) -> String {
        let t = Ty::Closure(cid);
        let key = (t.clone(), u32::MAX - kind as u32);
        if let Some(i) = self.vtable_index.get(&key) {
            return self.vtables[*i].name.clone();
        }
        let c = self.closures[cid as usize].clone();
        let shim = format!("{}.dyn{}", c.fn_name, kind);
        let local = |name: &str, ty: Ty| xir::Local {
            name: name.to_string(),
            ty,
            mutable: false,
            span,
            synthetic: true,
        };
        let ex = |kind: xir::ExprKind, ty: Ty| xir::Expr { kind, ty, span };
        let data_ty = Ty::Ptr(Box::new(t.clone()));
        let mut locals = vec![local("data", data_ty.clone())];
        let mut params = vec![0];
        for (i, p) in c.params.iter().enumerate() {
            locals.push(local(&format!("a{i}"), p.clone()));
            params.push(i as xir::LocalId + 1);
        }
        let data = ex(
            xir::ExprKind::Use(xir::Place::Local(0), xir::UseKind::Copy),
            data_ty.clone(),
        );
        let mut stmts = Vec::new();
        let mut scope = Vec::new();
        let mut args = Vec::new();
        if !c.fields.is_empty() {
            let env = if kind == 2 {
                // take the closure out of the box
                let l = locals.len() as xir::LocalId;
                locals.push(local("env", t.clone()));
                stmts.push(xir::Stmt::Let(
                    l,
                    ex(
                        xir::ExprKind::Intrinsic(xir::Intrinsic::PtrRead, vec![data]),
                        t.clone(),
                    ),
                ));
                scope.push(l);
                xir::Place::Local(l)
            } else {
                xir::Place::Deref(Box::new(data))
            };
            args.push(match c.kind {
                2 => ex(xir::ExprKind::Use(env, xir::UseKind::Move), t.clone()),
                k => ex(
                    xir::ExprKind::Borrow(env, k == 1),
                    Ty::reference(t.clone(), k == 1),
                ),
            });
        }
        for (i, p) in c.params.iter().enumerate() {
            let k = if self.is_copy(p) {
                xir::UseKind::Copy
            } else {
                xir::UseKind::Move
            };
            args.push(ex(
                xir::ExprKind::Use(xir::Place::Local(i as xir::LocalId + 1), k),
                p.clone(),
            ));
        }
        let call = ex(xir::ExprKind::Call(c.fn_name.clone(), args), c.ret.clone());
        let body = ex(
            xir::ExprKind::Block(xir::Block {
                stmts,
                tail: Some(Box::new(call)),
                scope,
            }),
            c.ret.clone(),
        );
        self.ensure_drop(&t);
        self.out_funcs.push(xir::Func {
            name: shim.clone(),
            params,
            ret: c.ret.clone(),
            locals,
            body,
            export: false,
            span,
            async_frame: None,
            overflow_checks: false,
        });
        let name = format!(
            "vtable.<{} as {}>",
            self.ty_mangle(&t),
            ["Fn", "FnMut", "FnOnce"][kind as usize]
        );
        self.vtable_index.insert(key, self.vtables.len());
        self.vtables.push(Vtable {
            name: name.clone(),
            ty: t,
            methods: vec![shim],
        });
        name
    }

    pub fn declare_extern(&mut self, fid: FnId) -> Result<String> {
        let decl = self.fns[fid as usize].decl.clone();
        let module = self.fns[fid as usize].module;
        let name = decl.name.name.clone();
        if !self.externs.contains_key(&name) {
            let env = Env::default();
            let mut params = Vec::new();
            for p in &decl.params {
                let t = self.resolve_type(&p.ty, module, &env)?;
                if !ffi_safe(&t) {
                    return Err(Diagnostic::new(p.ty.span, format!("type `{}` cannot cross the C boundary; use integers, floats, bool or raw pointers", self.ty_str(&t))));
                }
                params.push(t);
            }
            let ret = match &decl.ret {
                Some(t) => self.resolve_type(t, module, &env)?,
                None => Ty::unit(),
            };
            if !ffi_safe(&ret) && !ret.is_unit() && !ret.is_never() {
                return Err(Diagnostic::new(decl.ret.as_ref().unwrap().span, "foreign functions may only return integers, floats, bool, raw pointers or nothing"));
            }
            self.externs.insert(
                name.clone(),
                xir::Extern {
                    name: name.clone(),
                    params,
                    ret,
                    variadic: decl.variadic,
                },
            );
        }
        Ok(name)
    }

    pub fn use_static(&mut self, sid: u32) {
        self.used_statics.insert(sid);
    }

    pub fn static_type(&mut self, sid: u32) -> Result<Ty> {
        if let Some(t) = &self.statics[sid as usize].resolved {
            return Ok(t.clone());
        }
        let (ty, module) = (
            self.statics[sid as usize].ty.clone(),
            self.statics[sid as usize].module,
        );
        let t = self.resolve_type(&ty, module, &Env::default())?;
        if self.needs_drop(&t) {
            return Err(Diagnostic::new(
                ty.span,
                "statics cannot hold values that need `drop`",
            ));
        }
        if self.has_refs(&t) && !matches!(&t, Ty::Ref(inner, false) if **inner == Ty::Str) {
            return Err(Diagnostic::new(
                ty.span,
                "statics cannot hold references (except `&str` literals)",
            ));
        }
        self.statics[sid as usize].resolved = Some(t.clone());
        Ok(t)
    }

    fn static_init(&mut self, sid: u32) -> Result<(Ty, xir::ConstVal)> {
        let ty = self.static_type(sid)?;
        let (value, module) = (
            self.statics[sid as usize].value.clone(),
            self.statics[sid as usize].module,
        );
        let v = self.const_eval(&value, module, Some(&ty))?;
        let v = consteval::to_xir(self, &v, &ty, value.span)?;
        Ok((ty, v))
    }
}

fn fid_is_main(f: &FnDef) -> bool {
    f.decl.name.name == "main" && f.owner == FnOwner::Free
}

fn kind_name(k: u8) -> &'static str {
    match k {
        0 => "Fn",
        1 => "FnMut",
        _ => "FnOnce",
    }
}

/// Map generic parameter names to concrete arguments.
fn generic_env(generics: &[GenericParam], args: &[Ty]) -> Env {
    let mut env = Env::default();
    for (g, a) in generics.iter().zip(args) {
        env.names.insert(g.name.name.clone(), a.clone());
    }
    env
}

pub fn prim_type(name: &str) -> Option<Ty> {
    if let Some(i) = IntTy::from_name(name) {
        return Some(Ty::Int(i));
    }
    Some(match name {
        "f32" => Ty::Float(FloatTy::F32),
        "f64" => Ty::Float(FloatTy::F64),
        "bool" => Ty::Bool,
        "str" => Ty::Str,
        _ => return None,
    })
}

/// Does `t` mention a reference anywhere in its type arguments? (Shallow:
/// use `Checker::has_refs` to also look inside struct and closure fields.)
pub fn contains_ref(t: &Ty) -> bool {
    match t {
        Ty::Ref(..) => true,
        Ty::Array(e, _) | Ty::Slice(e) => contains_ref(e),
        Ty::Tuple(ts) | Ty::Adt(_, ts) => ts.iter().any(contains_ref),
        _ => false,
    }
}

fn ffi_safe(t: &Ty) -> bool {
    matches!(
        t,
        Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Ptr(_) | Ty::FnPtr(..)
    )
}

/// Could two impl self-type templates match the same concrete type?
/// Can the templates `a` and `b` (each with its own `Param`s) be made equal
/// by one substitution on each side?
fn templates_unify(a: &[Ty], b: &[Ty]) -> bool {
    // a variable is (side, param index)
    fn walk(t: &Ty, side: u8, subst: &HashMap<(u8, u32), (Ty, u8)>) -> (Ty, u8) {
        let mut cur = (t.clone(), side);
        while let (Ty::Param(i), s) = &cur {
            match subst.get(&(*s, *i)) {
                Some(next) => cur = next.clone(),
                None => break,
            }
        }
        cur
    }
    fn unify(
        x: &Ty,
        xs: u8,
        y: &Ty,
        ys: u8,
        subst: &mut HashMap<(u8, u32), (Ty, u8)>,
        depth: u32,
    ) -> bool {
        if depth > 64 {
            return true;
        }
        let (x, xs) = walk(x, xs, subst);
        let (y, ys) = walk(y, ys, subst);
        match (&x, &y) {
            (Ty::Param(i), Ty::Param(j)) if xs == ys && i == j => true,
            (Ty::Param(i), _) => {
                subst.insert((xs, *i), (y.clone(), ys));
                true
            }
            (_, Ty::Param(j)) => {
                subst.insert((ys, *j), (x.clone(), xs));
                true
            }
            (Ty::Ref(p, m1), Ty::Ref(q, m2)) => m1 == m2 && unify(p, xs, q, ys, subst, depth + 1),
            (Ty::Ptr(p), Ty::Ptr(q)) | (Ty::Slice(p), Ty::Slice(q)) => {
                unify(p, xs, q, ys, subst, depth + 1)
            }
            (Ty::Array(p, n), Ty::Array(q, m)) => n == m && unify(p, xs, q, ys, subst, depth + 1),
            (Ty::Tuple(ps), Ty::Tuple(qs)) => {
                ps.len() == qs.len()
                    && ps
                        .iter()
                        .zip(qs)
                        .all(|(p, q)| unify(p, xs, q, ys, subst, depth + 1))
            }
            (Ty::Adt(i, ps), Ty::Adt(j, qs)) => {
                i == j
                    && ps
                        .iter()
                        .zip(qs)
                        .all(|(p, q)| unify(p, xs, q, ys, subst, depth + 1))
            }
            (Ty::FnPtr(ps, r), Ty::FnPtr(qs, s)) => {
                ps.len() == qs.len()
                    && ps
                        .iter()
                        .zip(qs)
                        .all(|(p, q)| unify(p, xs, q, ys, subst, depth + 1))
                    && unify(r, xs, s, ys, subst, depth + 1)
            }
            // associated types are not known here: assume they could match
            (Ty::Assoc(_), _) | (_, Ty::Assoc(_)) => true,
            _ => x == y,
        }
    }
    let mut subst = HashMap::new();
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| unify(x, 0, y, 1, &mut subst, 0))
}

#[allow(dead_code)]
fn templates_overlap(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Param(_), _) | (_, Ty::Param(_)) => true,
        (Ty::Ref(x, m1), Ty::Ref(y, m2)) => m1 == m2 && templates_overlap(x, y),
        (Ty::Ptr(x), Ty::Ptr(y)) | (Ty::Slice(x), Ty::Slice(y)) => templates_overlap(x, y),
        (Ty::Array(x, n), Ty::Array(y, m)) => n == m && templates_overlap(x, y),
        (Ty::Tuple(xs), Ty::Tuple(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| templates_overlap(x, y))
        }
        (Ty::Adt(i, xs), Ty::Adt(j, ys)) => {
            i == j && xs.iter().zip(ys).all(|(x, y)| templates_overlap(x, y))
        }
        _ => a == b,
    }
}

fn collect_expr_tys(e: &xir::Expr, out: &mut Vec<Ty>) {
    out.push(e.ty.clone());
    xir_children(e, &mut |c| collect_expr_tys(c, out));
}

/// Visit direct sub-expressions of an XIR expression.
/// Names of prelude helpers that only the standard library and
/// compiler-generated code use (`fmt__display`, `str_eq`): user code
/// cannot name them. Generated code names them with a leading `#`
/// (`#fmt__display`), which no identifier can have.
pub fn is_internal_name(name: &str) -> bool {
    name.starts_with("fmt__") || matches!(name, "write_str" | "str_eq" | "hash_of" | "borrow_as")
}

pub fn xir_children<'e>(e: &'e xir::Expr, f: &mut dyn FnMut(&'e xir::Expr)) {
    use xir::ExprKind as K;
    fn place<'e>(p: &'e xir::Place, f: &mut dyn FnMut(&'e xir::Expr)) {
        match p {
            xir::Place::Field(b, _) => place(b, f),
            xir::Place::Index(b, i) => {
                place(b, f);
                f(i);
            }
            xir::Place::Deref(e) => f(e),
            xir::Place::Slice(b, lo, hi) => {
                place(b, f);
                if let Some(lo) = lo {
                    f(lo);
                }
                if let Some(hi) = hi {
                    f(hi);
                }
            }
            _ => {}
        }
    }
    match &e.kind {
        K::Use(p, _) | K::Borrow(p, _) | K::Drop(p) | K::Is(p, _) => place(p, f),
        K::Unary(_, a)
        | K::Cast(a, _)
        | K::ArrayToSlice(a)
        | K::ArrayRepeat(a, _)
        | K::Suspend(_, a)
        | K::Loop(a, _) => f(a),
        K::Binary(_, a, b) => {
            f(a);
            f(b);
        }
        K::CallPtr(callee, args) => {
            f(callee);
            args.iter().for_each(|a| f(a));
        }
        K::Call(_, args)
        | K::Intrinsic(_, args)
        | K::Struct(args)
        | K::Tuple(args)
        | K::Array(args)
        | K::Variant(_, args) => args.iter().for_each(|a| f(a)),
        K::Assign(p, v) | K::CompoundAssign(_, p, v) => {
            place(p, f);
            f(v);
        }
        K::Block(b) => {
            for s in &b.stmts {
                match s {
                    xir::Stmt::Let(_, e) | xir::Stmt::LetPat(_, e) | xir::Stmt::Expr(e) => f(e),
                }
            }
            if let Some(t) = &b.tail {
                f(t);
            }
        }
        K::If(c, t, e) => {
            f(c);
            f(t);
            if let Some(e) = e {
                f(e);
            }
        }
        K::Break(_, v) | K::Return(v) => {
            if let Some(v) = v {
                f(v);
            }
        }
        K::Match(p, arms) => {
            place(p, f);
            for a in arms {
                if let Some(g) = &a.guard {
                    f(g);
                }
                f(&a.body);
            }
        }
        K::FnRef(_) => {}
        K::Int(_) | K::Float(_) | K::Bool(_) | K::Str(_) | K::Unit | K::Continue(_) => {}
    }
}
