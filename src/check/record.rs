//! What the checker learns about names and types, kept for editors (the
//! language server, `xeroc lsp`): which declaration each name refers to, the
//! type of each expression and variable, and the members of types and the
//! items of modules (for completion).
//!
//! Recording is off unless `Checker::recorder` is set; normal compilation
//! pays one `None` test per hook. The recorder is shared (`Rc<RefCell>`), so
//! what was recorded survives a failed check, which is the usual state of a
//! file being edited.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::{AdtKind, Checker, Def, ModId};
use crate::ast::Vis;
use crate::diag::Span;
use crate::types::{match_template, Ty};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymKind {
    Fn,
    Struct,
    Enum,
    Trait,
    Alias,
    Const,
    Static,
    Module,
    Variant,
    Field,
    Method,
    Local,
}

/// A field, method or variant of a type.
#[derive(Clone, Debug)]
pub struct Member {
    pub name: String,
    pub kind: SymKind,
    /// The declaration's name.
    pub def: Span,
    /// Called on a value (`x.name`), as opposed to on the type (`T.name`).
    pub on_value: bool,
    /// Usable outside its module (`pub`, a variant, or a trait's method).
    pub public: bool,
    /// A field's type.
    pub ty: Option<String>,
}

/// A name in a module's scope.
#[derive(Clone, Debug)]
pub struct ScopeItem {
    pub name: String,
    pub kind: SymKind,
    pub def: Option<Span>,
    pub public: bool,
    pub imported: bool,
}

#[derive(Clone, Debug)]
pub struct ModuleInfo {
    pub path: String,
    pub file: u32,
    pub is_std: bool,
    pub items: Vec<ScopeItem>,
}

#[derive(Clone, Debug)]
pub struct LocalInfo {
    pub name: String,
    pub span: Span,
}

#[derive(Default, Debug)]
pub struct Recorder {
    /// A name's span -> the span of the declaration's name it refers to.
    /// Declarations map to themselves.
    pub refs: HashMap<Span, Span>,
    /// Expression and variable spans -> their type.
    pub types: HashMap<Span, String>,
    /// Expression spans -> the key of their type's members in `members`.
    pub member_keys: HashMap<Span, String>,
    /// Members by type (references stripped).
    pub members: HashMap<String, Vec<Member>>,
    /// A type declaration's name span -> the key of its members.
    pub type_keys: HashMap<Span, String>,
    /// Variables (parameters, `let`, pattern bindings).
    pub locals: Vec<LocalInfo>,
    pub local_spans: HashSet<Span>,
    /// Spans of whole functions (their declarations), to scope locals.
    pub fns: Vec<Span>,
    pub modules: Vec<ModuleInfo>,
}

impl Recorder {
    pub fn shared() -> Rc<RefCell<Recorder>> {
        Rc::new(RefCell::new(Recorder::default()))
    }
}

impl Checker {
    #[inline]
    pub(crate) fn recording(&self) -> bool {
        self.recorder.is_some()
    }

    fn rec(&self) -> std::cell::RefMut<'_, Recorder> {
        self.recorder.as_ref().unwrap().borrow_mut()
    }

    /// The span of the name declaring `def`.
    pub fn def_span(&self, def: Def) -> Option<Span> {
        let in_scope = |module: ModId| {
            self.modules[module as usize]
                .scope
                .values()
                .find(|b| b.def == def && !b.imported)
                .map(|b| b.span)
        };
        match def {
            Def::Fn(f) => Some(self.fns[f as usize].decl.name.span),
            Def::Adt(a) => Some(self.adts[a as usize].span),
            Def::Trait(t) => Some(self.traits[t as usize].decl.name.span),
            Def::Variant(a, i) => match &self.adts[a as usize].kind {
                AdtKind::Enum(vs) => vs.get(i as usize).map(|v| v.name.span),
                AdtKind::Struct(_) => None,
            },
            Def::Module(m) => Some(Span::new(self.modules[m as usize].file, 0, 0)),
            Def::Alias(i) => in_scope(self.aliases[i as usize].module),
            Def::Const(i) => in_scope(self.consts[i as usize].module),
            Def::Static(i) => in_scope(self.statics[i as usize].module),
            Def::Intrinsic(_) => None,
        }
    }

    /// `name` (at `at`) refers to `def`.
    #[inline]
    pub(crate) fn record_def(&self, at: Span, def: Def) {
        if self.recording() && at.lo < at.hi {
            if let Some(d) = self.def_span(def) {
                self.rec().refs.insert(at, d);
            }
        }
    }

    /// `name` (at `at`) refers to the declaration whose name is at `def`.
    #[inline]
    pub(crate) fn record_ref(&self, at: Span, def: Span) {
        if self.recording() && at.lo < at.hi {
            self.rec().refs.insert(at, def);
        }
    }

    /// The expression or variable at `at` has type `ty`.
    #[inline]
    pub(crate) fn record_type(&self, at: Span, ty: &Ty) {
        if self.recording() {
            self.record_type_slow(at, ty);
        }
    }

    /// `ty_str`, with closures shown by their signature.
    fn display_ty(&self, ty: &Ty) -> String {
        match ty {
            Ty::Ref(t, m) => format!("&{}{}", if *m { "mut " } else { "" }, self.display_ty(t)),
            Ty::Closure(id) => match self.closures.get(*id as usize) {
                Some(c) => {
                    let ps: Vec<String> = c.params.iter().map(|p| self.ty_str(p)).collect();
                    let ret = match c.ret {
                        Ty::Param(_) => "_".to_string(),
                        _ => self.ty_str(&c.ret),
                    };
                    format!("|{}| -> {ret}", ps.join(", "))
                }
                None => "closure".into(),
            },
            _ => self.ty_str(ty),
        }
    }

    fn record_type_slow(&self, at: Span, ty: &Ty) {
        let s = self.display_ty(ty);
        let mut base = ty;
        while let Ty::Ref(t, _) = base {
            base = t;
        }
        let key = self.ty_str(base);
        let known = self.rec().members.contains_key(&key);
        if !known {
            let ms = self.members_of(base);
            self.rec().members.insert(key.clone(), ms);
        }
        let mut r = self.rec();
        r.types.insert(at, s);
        r.member_keys.insert(at, key);
    }

    /// A variable declaration.
    #[inline]
    pub(crate) fn record_local(&self, name: &str, at: Span, ty: &Ty) {
        if self.recording() && !name.contains('#') {
            self.record_type_slow(at, ty);
            let mut r = self.rec();
            r.refs.insert(at, at);
            if r.local_spans.insert(at) {
                r.locals.push(LocalInfo {
                    name: name.to_string(),
                    span: at,
                });
            }
        }
    }

    /// Fields, methods and variants of `t` (no references).
    pub(crate) fn members_of(&self, t: &Ty) -> Vec<Member> {
        let mut out: Vec<Member> = Vec::new();
        if let Ty::Adt(id, args) = t {
            let a = &self.adts[*id as usize];
            match &a.kind {
                AdtKind::Struct(fs) => {
                    for (i, f) in fs.iter().enumerate() {
                        let ty = a.fields.get(i).map(|ft| self.ty_str(&ft.subst(args)));
                        out.push(Member {
                            name: f.name.name.clone(),
                            kind: SymKind::Field,
                            def: f.name.span,
                            on_value: true,
                            public: f.vis == Vis::Pub,
                            ty,
                        });
                    }
                }
                AdtKind::Enum(vs) => {
                    for v in vs {
                        out.push(Member {
                            name: v.name.name.clone(),
                            kind: SymKind::Variant,
                            def: v.name.span,
                            on_value: false,
                            public: true,
                            ty: None,
                        });
                    }
                }
            }
        }
        let push_fn = |out: &mut Vec<Member>, name: &str, fid: u32| {
            let fdef = &self.fns[fid as usize];
            let d = &fdef.decl;
            let public = fdef.vis == Vis::Pub
                || match fdef.owner {
                    super::FnOwner::Impl(i) => self.impls[i as usize].trait_id.is_some(),
                    _ => true,
                };
            let name = name.strip_prefix("const#").unwrap_or(name);
            // (a field and a method may share a name: `len`)
            if name.contains('#')
                || out
                    .iter()
                    .any(|m| m.name == name && m.kind != SymKind::Field)
            {
                return;
            }
            out.push(Member {
                name: name.to_string(),
                kind: SymKind::Method,
                def: d.name.span,
                on_value: d.self_param.is_some(),
                public,
                ty: None,
            });
        };
        let mut traits = Vec::new();
        if let Some(tid) = match t {
            Ty::Dyn(d) => d.trait_id(),
            _ => None,
        } {
            traits.push(tid);
        }
        for im in &self.impls {
            if matches!(im.self_ty, Ty::Param(_)) {
                continue;
            }
            let mut slots = Vec::new();
            if !match_template(&im.self_ty, t, &mut slots) {
                continue;
            }
            let mut ms: Vec<(&String, &u32)> = im.methods.iter().collect();
            ms.sort_by_key(|(_, f)| **f);
            for (n, &f) in ms {
                push_fn(&mut out, n, f);
            }
            if let Some(tid) = im.trait_id {
                traits.push(tid);
            }
        }
        // trait methods not overridden (default bodies, or `dyn Trait`)
        let mut i = 0;
        while i < traits.len() {
            let tr = &self.traits[traits[i] as usize];
            for m in &tr.decl.methods {
                if out
                    .iter()
                    .any(|x| x.name == m.name.name && x.kind != SymKind::Field)
                {
                    continue;
                }
                out.push(Member {
                    name: m.name.name.clone(),
                    kind: SymKind::Method,
                    def: m.name.span,
                    on_value: m.self_param.is_some(),
                    public: true,
                    ty: None,
                });
            }
            for &s in &tr.supertraits {
                if !traits.contains(&s) {
                    traits.push(s);
                }
            }
            i += 1;
        }
        out
    }

    /// After collection: every module's names, every declaration (as a
    /// reference to itself) and the members of every type.
    pub(crate) fn record_scopes(&self) {
        if !self.recording() {
            return;
        }
        let mut modules = Vec::new();
        let mut decls: Vec<Span> = Vec::new();
        for m in &self.modules {
            let mut items: Vec<ScopeItem> = m
                .scope
                .iter()
                .map(|(n, b)| ScopeItem {
                    name: n.clone(),
                    kind: match b.def {
                        Def::Fn(_) | Def::Intrinsic(_) => SymKind::Fn,
                        Def::Adt(a) if self.adts[a as usize].is_enum() => SymKind::Enum,
                        Def::Adt(_) => SymKind::Struct,
                        Def::Trait(_) => SymKind::Trait,
                        Def::Alias(_) => SymKind::Alias,
                        Def::Const(_) => SymKind::Const,
                        Def::Static(_) => SymKind::Static,
                        Def::Module(_) => SymKind::Module,
                        Def::Variant(..) => SymKind::Variant,
                    },
                    def: self.def_span(b.def),
                    public: b.vis == Vis::Pub,
                    imported: b.imported,
                })
                .collect();
            items.sort_by(|a, b| a.name.cmp(&b.name));
            for it in &items {
                if !it.imported {
                    if let Some(d) = it.def {
                        decls.push(d);
                    }
                }
            }
            modules.push(ModuleInfo {
                path: m.path.clone(),
                file: m.file,
                is_std: m.is_std,
                items,
            });
        }
        let mut fns = Vec::new();
        for f in &self.fns {
            decls.push(f.decl.name.span);
            fns.push(f.decl.span);
        }
        let mut type_members = Vec::new();
        for (id, a) in self.adts.iter().enumerate() {
            let t = Ty::Adt(
                id as u32,
                (0..a.generics.len() as u32).map(Ty::Param).collect(),
            );
            let ms = self.members_of(&t);
            for m in &ms {
                decls.push(m.def);
            }
            type_members.push((a.span, format!("type#{id}"), ms));
        }
        for t in &self.traits {
            decls.push(t.decl.name.span);
            for m in &t.decl.methods {
                decls.push(m.name.span);
            }
        }
        let mut r = self.rec();
        r.modules = modules;
        r.fns = fns;
        for d in decls {
            r.refs.insert(d, d);
        }
        for (span, key, ms) in type_members {
            r.type_keys.insert(span, key.clone());
            r.members.insert(key, ms);
        }
    }
}
