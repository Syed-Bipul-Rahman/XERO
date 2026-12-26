//! What a future keeps across its `.await`s: the locals of an `async fn`
//! (or `async` block) that may still hold a value at a suspension point.
//!
//! A future is `Send` (`Sync`) when those values are, together with its
//! arguments, which the future holds before it is first polled. A local
//! moved out or dropped before every `.await` (or whose scope ended there)
//! is not kept, so it does not count.

use std::collections::{BTreeSet, HashMap};

use crate::xir::{Expr, ExprKind as K, LocalId, LoopId, Pat, Place, Stmt, UseKind};

type Set = Option<BTreeSet<LocalId>>;

fn join(a: &mut Set, b: Set) {
    match (a.as_mut(), b) {
        (_, None) => {}
        (None, b) => *a = b,
        (Some(x), Some(y)) => x.extend(y),
    }
}

struct Walk {
    held: BTreeSet<LocalId>,
    /// The locals of the blocks being walked, innermost last: a `break` or
    /// `continue` destroys those of the blocks it leaves.
    scopes: Vec<Vec<LocalId>>,
    /// How many blocks were open when each loop started.
    loop_depth: HashMap<LoopId, usize>,
    breaks: HashMap<LoopId, Set>,
    conts: HashMap<LoopId, Set>,
}

/// The locals that may hold a value at some suspension point of `body`
/// (not counting `skip`, the `&mut Context` of the current poll, which is
/// replaced at each poll).
pub fn held_across_suspends(body: &Expr, params: &[LocalId], skip: LocalId) -> BTreeSet<LocalId> {
    let mut w = Walk {
        held: BTreeSet::new(),
        scopes: Vec::new(),
        loop_depth: HashMap::new(),
        breaks: HashMap::new(),
        conts: HashMap::new(),
    };
    let mut st: Set = Some(params.iter().copied().collect());
    w.expr(body, &mut st);
    w.held.remove(&skip);
    w.held
}

fn bind(p: &Pat, st: &mut Set) {
    match p {
        Pat::Bind(l, _) => {
            if let Some(s) = st {
                s.insert(*l);
            }
        }
        Pat::Tuple(ps) | Pat::Variant(_, ps) | Pat::Or(ps) => {
            for p in ps {
                bind(p, st);
            }
        }
        Pat::Deref(p) => bind(p, st),
        Pat::Wild | Pat::Int(_) | Pat::Bool(_) | Pat::Range(..) => {}
    }
}

fn remove(st: &mut Set, l: LocalId) {
    if let Some(s) = st {
        s.remove(&l);
    }
}

impl Walk {
    /// The state as a `break` or `continue` out of loop `id` leaves it:
    /// without the locals of the blocks it exits (they are destroyed).
    fn leaving(&self, id: LoopId, st: Set) -> Set {
        let depth = self.loop_depth.get(&id).copied().unwrap_or(0);
        st.map(|mut s| {
            for scope in &self.scopes[depth.min(self.scopes.len())..] {
                for l in scope {
                    s.remove(l);
                }
            }
            s
        })
    }

    fn place(&mut self, p: &Place, st: &mut Set) {
        match p {
            Place::Local(_) | Place::Static(..) => {}
            Place::Field(b, _) => self.place(b, st),
            Place::Index(b, i) => {
                self.place(b, st);
                self.expr(i, st);
            }
            Place::Deref(e) => self.expr(e, st),
            Place::Slice(b, lo, hi) => {
                self.place(b, st);
                if let Some(lo) = lo {
                    self.expr(lo, st);
                }
                if let Some(hi) = hi {
                    self.expr(hi, st);
                }
            }
        }
    }

    fn exprs(&mut self, es: &[Expr], st: &mut Set) {
        for e in es {
            self.expr(e, st);
        }
    }

    fn expr(&mut self, e: &Expr, st: &mut Set) {
        if st.is_none() {
            return;
        }
        match &e.kind {
            K::Int(_) | K::Float(_) | K::Bool(_) | K::Str(_) | K::Unit | K::FnRef(_) => {}
            K::Use(p, kind) => {
                self.place(p, st);
                if let (Place::Local(l), UseKind::Move) = (p, kind) {
                    remove(st, *l);
                }
            }
            K::Borrow(p, _) => self.place(p, st),
            K::Unary(_, a) | K::Cast(a, _) | K::ArrayToSlice(a) | K::ArrayRepeat(a, _) => {
                self.expr(a, st)
            }
            K::Binary(op, a, b) => {
                self.expr(a, st);
                if matches!(op, crate::ast::BinOp::And | crate::ast::BinOp::Or) {
                    // the right side may not run
                    let mut s = st.clone();
                    self.expr(b, &mut s);
                    join(st, s);
                } else {
                    self.expr(b, st);
                }
            }
            K::Call(_, args)
            | K::Intrinsic(_, args)
            | K::Struct(args)
            | K::Tuple(args)
            | K::Array(args)
            | K::Variant(_, args) => self.exprs(args, st),
            K::CallPtr(f, args) => {
                self.expr(f, st);
                self.exprs(args, st);
            }
            K::Suspend(_, v) => {
                self.expr(v, st);
                if let Some(s) = st {
                    self.held.extend(s.iter().copied());
                }
            }
            K::Assign(p, v) => {
                self.expr(v, st);
                self.place(p, st);
                if let (Place::Local(l), Some(s)) = (p, st.as_mut()) {
                    s.insert(*l);
                }
            }
            K::CompoundAssign(_, p, v) => {
                self.expr(v, st);
                self.place(p, st);
            }
            K::Block(b) => {
                self.scopes.push(b.scope.clone());
                for s in &b.stmts {
                    match s {
                        Stmt::Let(l, init) => {
                            self.expr(init, st);
                            if let Some(s) = st {
                                s.insert(*l);
                            }
                        }
                        Stmt::LetPat(p, init) => {
                            self.expr(init, st);
                            bind(p, st);
                        }
                        Stmt::Expr(e) => self.expr(e, st),
                    }
                }
                if let Some(t) = &b.tail {
                    self.expr(t, st);
                }
                self.scopes.pop();
                // the block's locals are destroyed when it ends
                for l in &b.scope {
                    remove(st, *l);
                }
            }
            K::If(c, t, f) => {
                self.expr(c, st);
                let mut a = st.clone();
                self.expr(t, &mut a);
                if let Some(f) = f {
                    self.expr(f, st);
                }
                join(st, a);
            }
            K::Loop(body, id) => {
                // iterate until the state at the loop's start stops growing
                let mut head = st.clone();
                self.loop_depth.insert(*id, self.scopes.len());
                loop {
                    self.breaks.insert(*id, None);
                    self.conts.insert(*id, None);
                    let mut s = head.clone();
                    self.expr(body, &mut s);
                    let mut next = head.clone();
                    join(&mut next, s);
                    join(&mut next, self.conts.remove(id).flatten());
                    if next == head {
                        break;
                    }
                    head = next;
                }
                self.conts.remove(id);
                *st = self.breaks.remove(id).flatten();
            }
            K::Break(id, v) => {
                if let Some(v) = v {
                    self.expr(v, st);
                }
                let s = self.leaving(*id, st.take());
                join(self.breaks.entry(*id).or_insert(None), s);
            }
            K::Continue(id) => {
                let s = self.leaving(*id, st.take());
                join(self.conts.entry(*id).or_insert(None), s);
            }
            K::Return(v) => {
                if let Some(v) = v {
                    self.expr(v, st);
                }
                *st = None;
            }
            K::Match(p, arms) => {
                self.place(p, st);
                let start = st.clone();
                let mut out: Set = None;
                for a in arms {
                    let mut s = start.clone();
                    bind(&a.pat, &mut s);
                    if let Some(g) = &a.guard {
                        self.expr(g, &mut s);
                    }
                    self.expr(&a.body, &mut s);
                    join(&mut out, s);
                }
                *st = out;
            }
            K::Drop(p) => {
                self.place(p, st);
                if let Place::Local(l) = p {
                    remove(st, *l);
                }
            }
            K::Is(p, _) => self.place(p, st),
        }
    }
}
