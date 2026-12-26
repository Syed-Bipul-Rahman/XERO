//! Spilling operands to locals, so nothing is half-built across an early
//! exit or a suspension.
//!
//! The operands of a call, an operator or a struct, tuple, array or variant
//! literal are evaluated in order and only then combined. If a later operand
//! leaves the expression (`return`, `try`, `throw`, `break`, `continue`), the
//! values of the earlier ones would be lost without being dropped
//! (`W { a: make(), b: try parse(s) }` leaks `a`); and if it suspends
//! (`.await` in an `async fn`), they would not survive in registers. So the
//! operands up to the last one that exits or suspends are stored in
//! synthetic locals first, which the block's drop elaboration and the async
//! frame take care of; the operation then reads them.
//!
//! Operands that are constants, or borrows of plain places (`&mut v`,
//! `&mut self.items`) that the spilled operands do not reassign, stay where
//! they are: evaluating them later is not observable, and keeping the borrow
//! in flight keeps two-phase borrows (`v.push(try f(v.len()))`) working.

use super::expr::{x, X};
use crate::ast::BinOp;
use crate::xir::{self, Block, ExprKind as K, LocalId, LoopId, Place, Stmt, UseKind};

/// How an expression can leave: through `return` or a suspension, or by
/// `break`/`continue` to loops outside it.
#[derive(Default)]
struct Esc {
    out: bool,
    loops: Vec<LoopId>,
}

impl Esc {
    fn any(&self) -> bool {
        self.out || !self.loops.is_empty()
    }

    fn add(&mut self, o: Esc) {
        self.out |= o.out;
        for l in o.loops {
            if !self.loops.contains(&l) {
                self.loops.push(l);
            }
        }
    }
}

pub fn spill_exits(e: X, locals: &mut Vec<xir::Local>) -> X {
    go(e, locals).0
}

fn go(e: X, locals: &mut Vec<xir::Local>) -> (X, Esc) {
    let (ty, span) = (e.ty, e.span);
    let mut esc = Esc::default();
    let sub = |e: X, esc: &mut Esc, locals: &mut Vec<xir::Local>| {
        let (e, s) = go(e, locals);
        esc.add(s);
        e
    };
    let mut pre = Vec::new();
    let mut scope = Vec::new();
    let mut tail = None;
    let kind = match e.kind {
        K::Use(p, u) => K::Use(place(p, &mut esc, locals), u),
        K::Borrow(p, m) => K::Borrow(place(p, &mut esc, locals), m),
        K::Drop(p) => K::Drop(place(p, &mut esc, locals)),
        K::Is(p, pat) => K::Is(place(p, &mut esc, locals), pat),
        K::Unary(op, a) => K::Unary(op, Box::new(sub(*a, &mut esc, locals))),
        K::Cast(a, t) => K::Cast(Box::new(sub(*a, &mut esc, locals)), t),
        K::ArrayToSlice(a) => K::ArrayToSlice(Box::new(sub(*a, &mut esc, locals))),
        K::ArrayRepeat(a, n) => K::ArrayRepeat(Box::new(sub(*a, &mut esc, locals)), n),
        K::Suspend(k, a) => {
            esc.out = true;
            K::Suspend(k, Box::new(sub(*a, &mut esc, locals)))
        }
        K::Loop(a, id) => {
            let a = sub(*a, &mut esc, locals);
            esc.loops.retain(|l| *l != id);
            K::Loop(Box::new(a), id)
        }
        K::Break(id, v) => {
            if !esc.loops.contains(&id) {
                esc.loops.push(id);
            }
            K::Break(id, v.map(|v| Box::new(sub(*v, &mut esc, locals))))
        }
        K::Continue(id) => {
            if !esc.loops.contains(&id) {
                esc.loops.push(id);
            }
            K::Continue(id)
        }
        K::Return(v) => {
            esc.out = true;
            K::Return(v.map(|v| Box::new(sub(*v, &mut esc, locals))))
        }
        // the right side of `&&` and `||` is conditional, like a branch of
        // an `if`: never evaluated ahead
        K::Binary(op @ (BinOp::And | BinOp::Or), a, b) => {
            let a = sub(*a, &mut esc, locals);
            let b = sub(*b, &mut esc, locals);
            K::Binary(op, Box::new(a), Box::new(b))
        }
        K::Binary(op, a, b) => match operands(vec![*a, *b], &mut esc, locals, &mut pre, &mut scope)
        {
            Ok(mut v) => {
                let b = v.pop().unwrap();
                let a = v.pop().unwrap();
                K::Binary(op, Box::new(a), Box::new(b))
            }
            Err(t) => diverge(*t, &mut tail),
        },
        K::Call(n, args) => match operands(args, &mut esc, locals, &mut pre, &mut scope) {
            Ok(v) => K::Call(n, v),
            Err(t) => diverge(*t, &mut tail),
        },
        K::CallPtr(f, args) => {
            let mut all = vec![*f];
            all.extend(args);
            match operands(all, &mut esc, locals, &mut pre, &mut scope) {
                Ok(mut v) => {
                    let f = v.remove(0);
                    K::CallPtr(Box::new(f), v)
                }
                Err(t) => diverge(*t, &mut tail),
            }
        }
        K::Intrinsic(i, xs) => match operands(xs, &mut esc, locals, &mut pre, &mut scope) {
            Ok(v) => K::Intrinsic(i, v),
            Err(t) => diverge(*t, &mut tail),
        },
        K::Struct(xs) => match operands(xs, &mut esc, locals, &mut pre, &mut scope) {
            Ok(v) => K::Struct(v),
            Err(t) => diverge(*t, &mut tail),
        },
        K::Tuple(xs) => match operands(xs, &mut esc, locals, &mut pre, &mut scope) {
            Ok(v) => K::Tuple(v),
            Err(t) => diverge(*t, &mut tail),
        },
        K::Array(xs) => match operands(xs, &mut esc, locals, &mut pre, &mut scope) {
            Ok(v) => K::Array(v),
            Err(t) => diverge(*t, &mut tail),
        },
        K::Variant(i, xs) => match operands(xs, &mut esc, locals, &mut pre, &mut scope) {
            Ok(v) => K::Variant(i, v),
            Err(t) => diverge(*t, &mut tail),
        },
        K::Assign(p, v) => {
            let v = sub(*v, &mut esc, locals);
            K::Assign(place(p, &mut esc, locals), Box::new(v))
        }
        K::CompoundAssign(op, p, v) => {
            let v = sub(*v, &mut esc, locals);
            K::CompoundAssign(op, place(p, &mut esc, locals), Box::new(v))
        }
        K::Block(b) => K::Block(Block {
            stmts: b
                .stmts
                .into_iter()
                .map(|s| match s {
                    Stmt::Let(l, v) => Stmt::Let(l, sub(v, &mut esc, locals)),
                    Stmt::LetPat(p, v) => Stmt::LetPat(p, sub(v, &mut esc, locals)),
                    Stmt::Expr(v) => Stmt::Expr(sub(v, &mut esc, locals)),
                })
                .collect(),
            tail: b.tail.map(|t| Box::new(sub(*t, &mut esc, locals))),
            scope: b.scope,
        }),
        K::If(c, t, f) => K::If(
            Box::new(sub(*c, &mut esc, locals)),
            Box::new(sub(*t, &mut esc, locals)),
            f.map(|f| Box::new(sub(*f, &mut esc, locals))),
        ),
        K::Match(p, arms) => {
            let p = place(p, &mut esc, locals);
            let arms = arms
                .into_iter()
                .map(|a| xir::Arm {
                    guard: a.guard.map(|g| sub(g, &mut esc, locals)),
                    body: sub(a.body, &mut esc, locals),
                    ..a
                })
                .collect();
            K::Match(p, arms)
        }
        k @ (K::Int(_) | K::Float(_) | K::Bool(_) | K::Str(_) | K::Unit | K::FnRef(_)) => k,
    };
    let inner = match tail {
        Some(t) => t,
        None if pre.is_empty() => return (x(kind, ty, span), esc),
        None => x(kind, ty.clone(), span),
    };
    let e = x(
        K::Block(Block {
            stmts: pre,
            tail: Some(Box::new(inner)),
            scope,
        }),
        ty,
        span,
    );
    (e, esc)
}

/// The operation is replaced by its spilled operands and then `t`, which
/// never produces a value (the block keeps the operation's type).
fn diverge(t: X, tail: &mut Option<X>) -> K {
    *tail = Some(t);
    K::Unit
}

fn place(p: Place, esc: &mut Esc, locals: &mut Vec<xir::Local>) -> Place {
    match p {
        Place::Field(b, i) => Place::Field(Box::new(place(*b, esc, locals)), i),
        Place::Index(b, i) => {
            let b = place(*b, esc, locals);
            let (i, s) = go(*i, locals);
            esc.add(s);
            Place::Index(Box::new(b), Box::new(i))
        }
        Place::Deref(e) => {
            let (e, s) = go(*e, locals);
            esc.add(s);
            Place::Deref(Box::new(e))
        }
        Place::Slice(b, lo, hi) => {
            let b = place(*b, esc, locals);
            let mut sub = |e: Option<Box<X>>| {
                e.map(|e| {
                    let (e, s) = go(*e, locals);
                    esc.add(s);
                    Box::new(e)
                })
            };
            let lo = sub(lo);
            let hi = sub(hi);
            Place::Slice(Box::new(b), lo, hi)
        }
        p @ (Place::Local(_) | Place::Static(..)) => p,
    }
}

/// Rewrite the operands of one operation, spilling those evaluated before
/// the last one that can exit or suspend.
fn operands(
    xs: Vec<X>,
    esc: &mut Esc,
    locals: &mut Vec<xir::Local>,
    pre: &mut Vec<Stmt>,
    scope: &mut Vec<LocalId>,
) -> Result<Vec<X>, Box<X>> {
    let mut done = Vec::new();
    let mut last = None;
    for (i, a) in xs.into_iter().enumerate() {
        let (a, s) = go(a, locals);
        if s.any() {
            last = Some(i);
        }
        esc.add(s);
        done.push(a);
    }
    let Some(last) = last else { return Ok(done) };
    // an operand that never produces a value: the operation is never done,
    // so only the operands before it are evaluated (spilled, so they are
    // dropped), then it
    if let Some(n) = done.iter().position(|a| a.ty.is_never()) {
        let mut done = done;
        done.truncate(n + 1);
        let tail = done.pop().unwrap();
        for a in done {
            if !stays(&a, &[]) {
                spill(a, locals, pre, scope);
            }
        }
        return Err(Box::new(tail));
    }
    // the operation builds its value as it reads its operands (moving each
    // into place), so every operand up to the last one that can exit is
    // spilled
    let keep: Vec<bool> = (0..done.len())
        .map(|i| i > last || (i < last && stays(&done[i], &done[i + 1..=last])))
        .collect();
    let mut out = Vec::new();
    for (i, (a, keep)) in done.into_iter().zip(keep).enumerate() {
        if keep && i < last {
            // a borrow kept in place: its indexes are still read now, in
            // source order (a spilled operand may change them through an
            // alias), and only the borrow itself comes later
            let a = match a.kind {
                K::Borrow(p, m) => X {
                    kind: K::Borrow(hoist_indexes(p, locals, pre, scope), m),
                    ..a
                },
                _ => a,
            };
            out.push(a);
        } else if keep {
            out.push(a);
        } else {
            out.push(spill(a, locals, pre, scope));
        }
    }
    Ok(out)
}

/// `p` with its computed indexes stored in new locals first.
fn hoist_indexes(
    p: Place,
    locals: &mut Vec<xir::Local>,
    pre: &mut Vec<Stmt>,
    scope: &mut Vec<LocalId>,
) -> Place {
    let idx =
        |i: X, locals: &mut Vec<xir::Local>, pre: &mut Vec<Stmt>, scope: &mut Vec<LocalId>| {
            if matches!(i.kind, K::Int(_)) {
                return i;
            }
            let mut v = spill(i, locals, pre, scope);
            if let K::Use(_, u) = &mut v.kind {
                *u = UseKind::Copy;
            }
            v
        };
    match p {
        Place::Field(b, f) => Place::Field(Box::new(hoist_indexes(*b, locals, pre, scope)), f),
        Place::Index(b, i) => {
            let b = hoist_indexes(*b, locals, pre, scope);
            Place::Index(Box::new(b), Box::new(idx(*i, locals, pre, scope)))
        }
        Place::Deref(e) => match e.kind {
            K::Call(name, mut args)
                if (name.ends_with("index_mut") || name.ends_with(".index")) && args.len() == 2 =>
            {
                let i = args.pop().unwrap();
                let b = args.pop().unwrap();
                let b = match b.kind {
                    K::Borrow(bp, m) => X {
                        kind: K::Borrow(hoist_indexes(bp, locals, pre, scope), m),
                        ..b
                    },
                    _ => b,
                };
                let i = idx(i, locals, pre, scope);
                Place::Deref(Box::new(X {
                    kind: K::Call(name, vec![b, i]),
                    ..*e
                }))
            }
            k => Place::Deref(Box::new(X { kind: k, ..*e })),
        },
        p => p,
    }
}

/// Store `a` in a new local; returns the move out of it.
fn spill(a: X, locals: &mut Vec<xir::Local>, pre: &mut Vec<Stmt>, scope: &mut Vec<LocalId>) -> X {
    let id = locals.len() as LocalId;
    locals.push(xir::Local {
        name: "spill".into(),
        ty: a.ty.clone(),
        mutable: true,
        span: a.span,
        synthetic: true,
    });
    let (ty, sp) = (a.ty.clone(), a.span);
    pre.push(Stmt::Let(id, a));
    scope.push(id);
    x(K::Use(Place::Local(id), UseKind::Move), ty, sp)
}

/// Can operand `a` be evaluated after `later` (instead of before) without
/// a difference? Constants can, and borrows of plain places (`&mut v`,
/// `&mut self.items`, `&mut v[i]`) whose locals `later` does not assign,
/// move or borrow mutably: keeping such a borrow where it is keeps it
/// two-phase (`v[i].push(try f(v.len()))`).
fn stays(a: &X, later: &[X]) -> bool {
    match &a.kind {
        K::Int(_) | K::Float(_) | K::Bool(_) | K::Str(_) | K::Unit | K::FnRef(_) => true,
        K::Borrow(p, _) => {
            let mut ls = Vec::new();
            plain(p, &mut ls) && !ls.iter().any(|&l| later.iter().any(|e| mutates(e, l)))
        }
        _ => false,
    }
}

/// A place made of locals, fields, dereferences of locals, and indexes
/// (built in, or the `Index`/`IndexMut` operators) by constants, locals and
/// arithmetic on them; `ls` gets the locals it involves.
fn plain(p: &Place, ls: &mut Vec<LocalId>) -> bool {
    match p {
        Place::Local(l) => {
            ls.push(*l);
            true
        }
        Place::Field(b, _) => plain(b, ls),
        Place::Deref(e) => match &e.kind {
            K::Use(Place::Local(l), _) => {
                ls.push(*l);
                true
            }
            // `v[i]` on a type with `Index`/`IndexMut`: `*index_mut(&mut v, i)`
            K::Call(name, args)
                if (name.ends_with("index_mut") || name.ends_with(".index")) && args.len() == 2 =>
            {
                match &args[0].kind {
                    K::Borrow(b, _) => plain(b, ls) && pure(&args[1], ls),
                    _ => false,
                }
            }
            _ => false,
        },
        Place::Index(b, i) => pure(i, ls) && plain(b, ls),
        _ => false,
    }
}

/// An index computed from constants and copies of locals.
fn pure(e: &X, ls: &mut Vec<LocalId>) -> bool {
    match &e.kind {
        K::Int(_) => true,
        K::Use(Place::Local(l), UseKind::Copy) => {
            ls.push(*l);
            true
        }
        K::Binary(op, a, b) if !matches!(op, BinOp::And | BinOp::Or) => pure(a, ls) && pure(b, ls),
        K::Cast(a, _) => pure(a, ls),
        _ => false,
    }
}

/// The local a place is in, or whose reference it goes through.
fn root(p: &Place) -> Option<LocalId> {
    match p {
        Place::Local(l) => Some(*l),
        Place::Field(b, _) | Place::Index(b, _) | Place::Slice(b, ..) => root(b),
        Place::Deref(e) => match &e.kind {
            K::Use(p, _) | K::Borrow(p, _) => root(p),
            K::Call(_, args) => args.first().and_then(|a| match &a.kind {
                K::Use(p, _) | K::Borrow(p, _) => root(p),
                _ => None,
            }),
            _ => None,
        },
        Place::Static(..) => None,
    }
}

/// Does `e` assign, move or mutably borrow (a part of) local `l`?
fn mutates(e: &X, l: LocalId) -> bool {
    let hit = match &e.kind {
        K::Assign(p, _)
        | K::CompoundAssign(_, p, _)
        | K::Use(p, UseKind::Move)
        | K::Borrow(p, true)
        | K::Drop(p) => root(p) == Some(l),
        K::Match(p, _) => root(p) == Some(l),
        _ => false,
    };
    if hit {
        return true;
    }
    let mut found = false;
    super::xir_children(e, &mut |c| {
        if !found && mutates(c, l) {
            found = true;
        }
    });
    found
}
