//! Semantic types.

use std::fmt;

pub type AdtId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntTy {
    I8,
    I16,
    I32,
    I64,
    Isize,
    U8,
    U16,
    U32,
    U64,
    Usize,
}

impl IntTy {
    pub fn signed(self) -> bool {
        matches!(
            self,
            IntTy::I8 | IntTy::I16 | IntTy::I32 | IntTy::I64 | IntTy::Isize
        )
    }

    pub fn bits(self, ptr_bits: u32) -> u32 {
        match self {
            IntTy::I8 | IntTy::U8 => 8,
            IntTy::I16 | IntTy::U16 => 16,
            IntTy::I32 | IntTy::U32 => 32,
            IntTy::I64 | IntTy::U64 => 64,
            IntTy::Isize | IntTy::Usize => ptr_bits,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            IntTy::I8 => "i8",
            IntTy::I16 => "i16",
            IntTy::I32 => "i32",
            IntTy::I64 => "i64",
            IntTy::Isize => "isize",
            IntTy::U8 => "u8",
            IntTy::U16 => "u16",
            IntTy::U32 => "u32",
            IntTy::U64 => "u64",
            IntTy::Usize => "usize",
        }
    }

    pub fn from_name(s: &str) -> Option<IntTy> {
        Some(match s {
            "i8" => IntTy::I8,
            "i16" => IntTy::I16,
            "i32" => IntTy::I32,
            "i64" => IntTy::I64,
            "isize" => IntTy::Isize,
            "u8" => IntTy::U8,
            "u16" => IntTy::U16,
            "u32" => IntTy::U32,
            "u64" => IntTy::U64,
            "usize" => IntTy::Usize,
            _ => return None,
        })
    }

    /// Inclusive value range for the given pointer width.
    pub fn range(self, ptr_bits: u32) -> (i128, i128) {
        let b = self.bits(ptr_bits);
        if self.signed() {
            (-(1i128 << (b - 1)), (1i128 << (b - 1)) - 1)
        } else {
            (0, (1i128 << b) - 1)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatTy {
    F32,
    F64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Int(IntTy),
    Float(FloatTy),
    Bool,
    Never,
    /// Unsized UTF-8 bytes; only usable behind a reference (`&str`).
    Str,
    Ref(Box<Ty>, bool),
    Ptr(Box<Ty>),
    Array(Box<Ty>, u64),
    /// Unsized; only usable behind a reference (`&[T]`).
    Slice(Box<Ty>),
    Tuple(Vec<Ty>),
    Adt(AdtId, Vec<Ty>),
    /// A generic parameter inside a signature/field template.
    Param(u32),
    /// The unique type of one closure expression (its captures live in the checker).
    Closure(u32),
    /// A plain function pointer: `fn(A, B) -> R`.
    FnPtr(Vec<Ty>, Box<Ty>),
    /// An associated type of a type that is not known yet (`T.Item`,
    /// `Self.Output`), inside a signature template. It is resolved once the
    /// base type is concrete.
    Assoc(Box<AssocTy>),
    /// A trait object (`dyn Shape`, `dyn FnOnce() + Send`): unsized; used
    /// behind `&`, `&mut`, `Box`.
    Dyn(Box<DynTy>),
    /// The future returned by calling an `async fn` instance: its state
    /// machine (the state, the function's locals and their drop flags).
    Frame(u32),
}

/// What a trait object is: a trait or a closure signature, and whether it
/// is known to be `Send` and `Sync` (`dyn Shape + Send + Sync`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DynTy {
    pub base: DynBase,
    pub send: bool,
    pub sync: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DynBase {
    Trait(u32),
    /// `dyn Fn(A) -> R` (kind 0), `dyn FnMut(A) -> R` (1), `dyn FnOnce(A) -> R` (2).
    Fn(u8, Vec<Ty>, Ty),
}

impl DynTy {
    pub fn of_trait(tid: u32) -> Ty {
        Ty::Dyn(Box::new(DynTy {
            base: DynBase::Trait(tid),
            send: false,
            sync: false,
        }))
    }

    pub fn trait_id(&self) -> Option<u32> {
        match self.base {
            DynBase::Trait(t) => Some(t),
            DynBase::Fn(..) => None,
        }
    }

    fn map(&self, f: &dyn Fn(&Ty) -> Ty) -> DynTy {
        DynTy {
            base: match &self.base {
                DynBase::Trait(t) => DynBase::Trait(*t),
                DynBase::Fn(k, ps, r) => DynBase::Fn(*k, ps.iter().map(f).collect(), f(r)),
            },
            send: self.send,
            sync: self.sync,
        }
    }

    fn parts(&self) -> Vec<&Ty> {
        match &self.base {
            DynBase::Trait(_) => Vec::new(),
            DynBase::Fn(_, ps, r) => ps.iter().chain(std::iter::once(r)).collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AssocTy {
    pub base: Ty,
    /// The trait (and its arguments) the name belongs to, when known.
    pub tr: Option<(u32, Vec<Ty>)>,
    pub name: String,
}

impl Ty {
    /// How deeply types are nested in this one (a plain type is 1).
    pub fn depth(&self) -> usize {
        1 + match self {
            Ty::Ref(t, _) | Ty::Ptr(t) | Ty::Array(t, _) | Ty::Slice(t) => t.depth(),
            Ty::Tuple(ts) | Ty::Adt(_, ts) => ts.iter().map(Ty::depth).max().unwrap_or(0),
            Ty::FnPtr(ps, r) => ps.iter().map(Ty::depth).max().unwrap_or(0).max(r.depth()),
            Ty::Assoc(a) => a.base.depth(),
            Ty::Dyn(d) => d.parts().iter().map(|t| t.depth()).max().unwrap_or(0),
            _ => 0,
        }
    }

    pub fn unit() -> Ty {
        Ty::Tuple(Vec::new())
    }

    pub fn is_unit(&self) -> bool {
        matches!(self, Ty::Tuple(v) if v.is_empty())
    }

    pub fn is_never(&self) -> bool {
        matches!(self, Ty::Never)
    }

    pub fn is_int(&self) -> bool {
        matches!(self, Ty::Int(_))
    }

    pub fn is_float(&self) -> bool {
        matches!(self, Ty::Float(_))
    }

    pub fn is_numeric(&self) -> bool {
        self.is_int() || self.is_float()
    }

    pub fn is_unsized(&self) -> bool {
        matches!(self, Ty::Str | Ty::Slice(_) | Ty::Dyn(_))
    }

    /// `&str` / `&[T]` are fat pointers (pointer + length).
    pub fn is_fat_ref(&self) -> bool {
        matches!(self, Ty::Ref(inner, _) if inner.is_unsized())
    }

    pub fn reference(inner: Ty, mutable: bool) -> Ty {
        Ty::Ref(Box::new(inner), mutable)
    }

    pub fn has_params(&self) -> bool {
        match self {
            Ty::Param(_) => true,
            Ty::Ref(t, _) | Ty::Ptr(t) | Ty::Array(t, _) | Ty::Slice(t) => t.has_params(),
            Ty::Tuple(ts) | Ty::Adt(_, ts) => ts.iter().any(|t| t.has_params()),
            Ty::FnPtr(ps, r) => ps.iter().any(|t| t.has_params()) || r.has_params(),
            Ty::Dyn(d) => d.parts().iter().any(|t| t.has_params()),
            Ty::Assoc(a) => {
                a.base.has_params()
                    || a.tr
                        .as_ref()
                        .is_some_and(|(_, ts)| ts.iter().any(|t| t.has_params()))
            }
            _ => false,
        }
    }

    /// Does this type still contain an unresolved associated type?
    pub fn has_assoc(&self) -> bool {
        match self {
            Ty::Assoc(_) => true,
            Ty::Ref(t, _) | Ty::Ptr(t) | Ty::Array(t, _) | Ty::Slice(t) => t.has_assoc(),
            Ty::Tuple(ts) | Ty::Adt(_, ts) => ts.iter().any(|t| t.has_assoc()),
            Ty::FnPtr(ps, r) => ps.iter().any(|t| t.has_assoc()) || r.has_assoc(),
            Ty::Dyn(d) => d.parts().iter().any(|t| t.has_assoc()),
            _ => false,
        }
    }

    /// The generic parameters (`Param(i)`) that occur in this type, outside
    /// associated types (whose value is not known yet).
    pub fn params(&self, out: &mut Vec<u32>) {
        match self {
            Ty::Param(i) => {
                if !out.contains(i) {
                    out.push(*i)
                }
            }
            Ty::Ref(t, _) | Ty::Ptr(t) | Ty::Array(t, _) | Ty::Slice(t) => t.params(out),
            Ty::Tuple(ts) | Ty::Adt(_, ts) => ts.iter().for_each(|t| t.params(out)),
            Ty::FnPtr(ps, r) => {
                ps.iter().for_each(|t| t.params(out));
                r.params(out);
            }
            _ => {}
        }
    }

    /// The number of nodes in this type, counting up to `limit` (a type can
    /// double at each step of a runaway instantiation, so the count stops
    /// early rather than walking a huge type).
    pub fn size_up_to(&self, limit: usize) -> usize {
        fn go(t: &Ty, n: &mut usize, limit: usize) {
            *n += 1;
            if *n > limit {
                return;
            }
            match t {
                Ty::Ref(t, _) | Ty::Ptr(t) | Ty::Array(t, _) | Ty::Slice(t) => go(t, n, limit),
                Ty::Tuple(ts) | Ty::Adt(_, ts) => ts.iter().for_each(|t| go(t, n, limit)),
                Ty::FnPtr(ps, r) => {
                    ps.iter().for_each(|t| go(t, n, limit));
                    go(r, n, limit);
                }
                Ty::Assoc(a) => go(&a.base, n, limit),
                _ => {}
            }
        }
        let mut n = 0;
        go(self, &mut n, limit);
        n
    }

    /// Replace `Param(i)` with `args[i]`.
    pub fn subst(&self, args: &[Ty]) -> Ty {
        match self {
            Ty::Param(i) => args
                .get(*i as usize)
                .cloned()
                .unwrap_or_else(|| self.clone()),
            Ty::Ref(t, m) => Ty::Ref(Box::new(t.subst(args)), *m),
            Ty::Ptr(t) => Ty::Ptr(Box::new(t.subst(args))),
            Ty::Array(t, n) => Ty::Array(Box::new(t.subst(args)), *n),
            Ty::Slice(t) => Ty::Slice(Box::new(t.subst(args))),
            Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(|t| t.subst(args)).collect()),
            Ty::Adt(id, ts) => Ty::Adt(*id, ts.iter().map(|t| t.subst(args)).collect()),
            Ty::FnPtr(ps, r) => Ty::FnPtr(
                ps.iter().map(|t| t.subst(args)).collect(),
                Box::new(r.subst(args)),
            ),
            Ty::Assoc(a) => Ty::Assoc(Box::new(AssocTy {
                base: a.base.subst(args),
                tr: a
                    .tr
                    .as_ref()
                    .map(|(id, ts)| (*id, ts.iter().map(|t| t.subst(args)).collect())),
                name: a.name.clone(),
            })),
            Ty::Dyn(d) => Ty::Dyn(Box::new(d.map(&|t| t.subst(args)))),
            _ => self.clone(),
        }
    }

    /// Strip references: `&&T` -> `T`.
    pub fn deref_all(&self) -> &Ty {
        match self {
            Ty::Ref(t, _) => t.deref_all(),
            _ => self,
        }
    }
}

/// Bind template `pat` (containing `Param`s) against concrete `ty`,
/// filling `out[i]` for each `Param(i)`. Returns false on mismatch.
pub fn match_template(pat: &Ty, ty: &Ty, out: &mut Vec<Option<Ty>>) -> bool {
    match (pat, ty) {
        (Ty::Param(i), _) => {
            let i = *i as usize;
            if out.len() <= i {
                out.resize(i + 1, None);
            }
            match &out[i] {
                Some(prev) => prev == ty,
                None => {
                    out[i] = Some(ty.clone());
                    true
                }
            }
        }
        (Ty::Ref(a, m1), Ty::Ref(b, m2)) => m1 == m2 && match_template(a, b, out),
        (Ty::Ptr(a), Ty::Ptr(b)) | (Ty::Slice(a), Ty::Slice(b)) => match_template(a, b, out),
        (Ty::Array(a, n1), Ty::Array(b, n2)) => n1 == n2 && match_template(a, b, out),
        (Ty::Tuple(a), Ty::Tuple(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| match_template(x, y, out))
        }
        (Ty::Adt(i1, a), Ty::Adt(i2, b)) => {
            i1 == i2
                && a.len() == b.len()
                && a.iter().zip(b).all(|(x, y)| match_template(x, y, out))
        }
        (Ty::FnPtr(a, r1), Ty::FnPtr(b, r2)) => {
            a.len() == b.len()
                && a.iter().zip(b).all(|(x, y)| match_template(x, y, out))
                && match_template(r1, r2, out)
        }
        (Ty::Dyn(a), Ty::Dyn(b)) => {
            let (pa, pb) = (a.parts(), b.parts());
            match (&a.base, &b.base) {
                (DynBase::Trait(x), DynBase::Trait(y)) if x != y => return false,
                (DynBase::Fn(x, ..), DynBase::Fn(y, ..)) if x != y => return false,
                (DynBase::Trait(_), DynBase::Fn(..)) | (DynBase::Fn(..), DynBase::Trait(_)) => {
                    return false
                }
                _ => {}
            }
            a.send == b.send
                && a.sync == b.sync
                && pa.len() == pb.len()
                && pa.iter().zip(pb).all(|(x, y)| match_template(x, y, out))
        }
        // decided once the base type is known (the caller re-checks)
        (Ty::Assoc(_), _) => true,
        _ => pat == ty,
    }
}

/// Formats types using a name lookup for ADTs.
pub struct TyFmt<'a> {
    pub ty: &'a Ty,
    pub adt_name: &'a dyn Fn(AdtId) -> String,
    pub param_name: &'a dyn Fn(u32) -> String,
    pub trait_name: &'a dyn Fn(u32) -> String,
    pub frame_name: &'a dyn Fn(u32) -> String,
    pub closure_name: &'a dyn Fn(u32) -> String,
}

impl fmt::Display for TyFmt<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sub = |t: &Ty| {
            TyFmt {
                ty: t,
                adt_name: self.adt_name,
                param_name: self.param_name,
                trait_name: self.trait_name,
                frame_name: self.frame_name,
                closure_name: self.closure_name,
            }
            .to_string()
        };
        match self.ty {
            Ty::Int(i) => write!(f, "{}", i.name()),
            Ty::Float(FloatTy::F32) => write!(f, "f32"),
            Ty::Float(FloatTy::F64) => write!(f, "f64"),
            Ty::Bool => write!(f, "bool"),
            Ty::Never => write!(f, "!"),
            Ty::Str => write!(f, "str"),
            Ty::Ref(t, true) => write!(f, "&mut {}", sub(t)),
            Ty::Ref(t, false) => write!(f, "&{}", sub(t)),
            Ty::Ptr(t) => write!(f, "*{}", sub(t)),
            Ty::Array(t, n) => write!(f, "[{}; {}]", sub(t), n),
            Ty::Slice(t) => write!(f, "[{}]", sub(t)),
            Ty::Tuple(ts) => {
                write!(f, "(")?;
                for (i, t) in ts.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", sub(t))?;
                }
                if ts.len() == 1 {
                    write!(f, ",")?;
                }
                write!(f, ")")
            }
            Ty::Adt(id, args) => {
                write!(f, "{}", (self.adt_name)(*id))?;
                if !args.is_empty() {
                    write!(f, "<")?;
                    for (i, t) in args.iter().enumerate() {
                        if i > 0 {
                            write!(f, ", ")?;
                        }
                        write!(f, "{}", sub(t))?;
                    }
                    write!(f, ">")?;
                }
                Ok(())
            }
            Ty::Param(i) => write!(f, "{}", (self.param_name)(*i)),
            Ty::Assoc(a) => write!(f, "{}.{}", sub(&a.base), a.name),
            Ty::Dyn(d) => {
                match &d.base {
                    DynBase::Trait(t) => write!(f, "dyn {}", (self.trait_name)(*t))?,
                    DynBase::Fn(k, ps, r) => {
                        let name = ["Fn", "FnMut", "FnOnce"][(*k as usize).min(2)];
                        write!(f, "dyn {name}(")?;
                        for (i, t) in ps.iter().enumerate() {
                            if i > 0 {
                                write!(f, ", ")?;
                            }
                            write!(f, "{}", sub(t))?;
                        }
                        write!(f, ")")?;
                        if !r.is_unit() {
                            write!(f, " -> {}", sub(r))?;
                        }
                    }
                }
                if d.send {
                    write!(f, " + Send")?;
                }
                if d.sync {
                    write!(f, " + Sync")?;
                }
                Ok(())
            }
            Ty::Frame(id) => write!(f, "{}", (self.frame_name)(*id)),
            Ty::Closure(id) => write!(f, "{}", (self.closure_name)(*id)),
            Ty::FnPtr(ps, r) => {
                write!(f, "fn(")?;
                for (i, t) in ps.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", sub(t))?;
                }
                write!(f, ")")?;
                if !r.is_unit() {
                    write!(f, " -> {}", sub(r))?;
                }
                Ok(())
            }
        }
    }
}
