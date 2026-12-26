//! Ownership and borrow checking on XIR.
//!
//! Enforces, at compile time and with zero runtime cost:
//! * no use of a value after it has been moved (flow-sensitive, including
//!   moves in previous loop iterations),
//! * mutation only through `let mut` bindings or `&mut` references,
//! * aliasing XOR mutation: while a `&mut` loan is live nothing else may
//!   touch the borrowed place; while a `&` loan is live it may not be
//!   mutated or moved,
//! * no reference outlives the value it points to (block exits, returns).
//!
//! Loans are live from creation until the last use of the variable holding
//! them (non-lexical lifetimes approximated by evaluation order; a use inside
//! a loop keeps loans of outer variables live for the whole loop).

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::check::Checker;
use crate::diag::{Diagnostic, Span};
use crate::types::Ty;
use crate::xir::{self, BindMode, Expr, ExprKind as K, Func, LocalId, Pat, Place, Stmt, UseKind};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Root {
    Local(LocalId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Proj {
    Field(u32),
    Index,
    Deref,
}

#[derive(Clone, Debug)]
struct Loan {
    root: Root,
    path: Vec<Proj>,
    mutable: bool,
    span: Span,
}

impl Loan {
    fn via_deref(&self) -> bool {
        self.path.contains(&Proj::Deref)
    }
}

type Loans = BTreeSet<usize>;

#[derive(Clone, Default)]
struct State {
    moved: HashMap<LocalId, Span>,
    /// Fields moved out of locals whose other fields stay usable.
    moved_fields: HashMap<LocalId, Vec<(u32, Span)>>,
    holders: HashMap<LocalId, Loans>,
    diverged: bool,
}

impl State {
    fn merge(&mut self, other: &State) {
        if other.diverged {
            return;
        }
        if self.diverged {
            *self = other.clone();
            return;
        }
        for (k, v) in &other.moved {
            self.moved.entry(*k).or_insert(*v);
        }
        for (k, fs) in &other.moved_fields {
            let mine = self.moved_fields.entry(*k).or_default();
            for (i, sp) in fs {
                if !mine.iter().any(|(j, _)| j == i) {
                    mine.push((*i, *sp));
                }
            }
        }
        for (k, v) in &other.holders {
            self.holders
                .entry(*k)
                .or_default()
                .extend(v.iter().copied());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Access {
    Read,
    Write,
    Move,
    Shared,
    Mutable,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    Collect,
    Check,
}

struct Ck<'a> {
    ck: &'a Checker,
    f: &'a Func,
    mode: Mode,
    pos: u32,
    last_use: HashMap<LocalId, u32>,
    decl_pos: HashMap<LocalId, u32>,
    loop_ranges: Vec<(u32, u32)>,
    loans: Vec<Loan>,
    st: State,
    in_flight: Vec<Loans>,
    /// break states per loop id, continue states per loop id
    breaks: HashMap<u32, Vec<State>>,
    continues: HashMap<u32, Vec<State>>,
    /// locals currently in scope
    live_scope: Vec<Vec<LocalId>>,
    errors: Vec<Diagnostic>,
    seen: HashSet<(u32, u32)>,
    /// Locals whose destructor can read what they borrow (a thread handle
    /// joins its thread there): their loans last until they are destroyed.
    drop_readers: HashSet<LocalId>,
    /// Where each local is used (position, span), from the first pass: a
    /// conflict names the later use that keeps a borrow alive.
    uses: HashMap<LocalId, Vec<(u32, Span)>>,
    /// The span of the expression being checked.
    cur_span: Span,
    /// The next block is the function's body: what its value borrows is
    /// checked as the function's result.
    body_block: bool,
}

pub fn check(ck: &Checker, f: &Func) -> Result<(), Vec<Diagnostic>> {
    // pass 1: liveness
    let mut c = Ck::new(ck, f, Mode::Collect);
    c.run();
    let mut last_use = c.last_use;
    let decl_pos = c.decl_pos;
    let ranges = c.loop_ranges;
    let uses = c.uses;
    let ranges_ck = ranges.clone();
    for _ in 0..4 {
        for &(s, e) in &ranges {
            for (l, u) in last_use.iter_mut() {
                let d = decl_pos.get(l).copied().unwrap_or(0);
                if d < s && *u >= s && *u <= e {
                    *u = (*u).max(e);
                }
            }
        }
    }
    // pass 2: checking
    let mut c = Ck::new(ck, f, Mode::Check);
    c.last_use = last_use;
    c.decl_pos = decl_pos;
    c.uses = uses;
    c.loop_ranges = ranges_ck;
    c.run();
    if c.errors.is_empty() {
        Ok(())
    } else {
        Err(c.errors)
    }
}

impl<'a> Ck<'a> {
    fn new(ck: &'a Checker, f: &'a Func, mode: Mode) -> Self {
        Ck {
            ck,
            f,
            mode,
            pos: 0,
            last_use: HashMap::new(),
            decl_pos: HashMap::new(),
            loop_ranges: Vec::new(),
            loans: Vec::new(),
            st: State::default(),
            in_flight: Vec::new(),
            breaks: HashMap::new(),
            continues: HashMap::new(),
            live_scope: Vec::new(),
            errors: Vec::new(),
            seen: HashSet::new(),
            drop_readers: f
                .locals
                .iter()
                .enumerate()
                .filter(|(_, l)| ck.drop_uses_borrows(&l.ty))
                .map(|(i, _)| i as LocalId)
                .collect(),
            uses: HashMap::new(),
            cur_span: Span::default(),
            body_block: false,
        }
    }

    fn run(&mut self) {
        let f = self.f;
        self.live_scope.push(f.params.clone());
        for &p in &f.params {
            self.decl_pos.insert(p, 0);
        }
        self.body_block = matches!(f.body.kind, K::Block(_));
        let v = self.expr(&f.body);
        if !self.st.diverged {
            // point at the expression that makes the result
            let mut at = &f.body;
            while let K::Block(b) = &at.kind {
                match &b.tail {
                    Some(t) => at = t,
                    None => break,
                }
            }
            self.check_escape(&v, at.span, true);
        }
        self.live_scope.pop();
    }

    fn error(&mut self, span: Span, msg: String) {
        self.report(Diagnostic::new(span, msg));
    }

    fn error_note(&mut self, span: Span, msg: String, note_span: Span, note: &str) {
        self.report(Diagnostic::new(span, msg).note(note_span, note));
    }

    /// Report `d`, once: a second problem found at the same place (reading
    /// and then writing `x` in `x += 1`) would only repeat the first.
    fn report(&mut self, d: Diagnostic) {
        if self.mode != Mode::Check {
            return;
        }
        if self.seen.insert((d.span.lo, d.span.hi)) {
            self.errors.push(d);
        }
    }

    fn name(&self, l: LocalId) -> String {
        let loc = &self.f.locals[l as usize];
        if loc.synthetic || loc.name.contains('#') {
            "temporary value".into()
        } else {
            format!("`{}`", loc.name)
        }
    }

    fn tick(&mut self) -> u32 {
        self.pos += 1;
        self.pos
    }

    fn note_use(&mut self, l: LocalId) {
        if self.mode == Mode::Collect {
            let p = self.pos;
            let e = self.last_use.entry(l).or_insert(0);
            *e = (*e).max(p);
            self.uses.entry(l).or_default().push((p, self.cur_span));
        }
    }

    /// Where loan `id` is next used, after the current position, through a
    /// variable that holds it: what keeps the borrow alive.
    /// The flag is set when that use is in the next iteration of a loop.
    fn later_use(&self, id: usize) -> Option<(Span, LocalId, bool)> {
        let in_scope: HashSet<LocalId> = self.live_scope.iter().flatten().copied().collect();
        // the innermost loop around here, if any
        let lp = self
            .loop_ranges
            .iter()
            .filter(|&&(s, e)| s <= self.pos && self.pos <= e)
            .min_by_key(|&&(s, e)| e - s)
            .copied();
        let mut best: Option<(u32, Span, LocalId)> = None;
        let mut again: Option<(u32, Span, LocalId)> = None;
        for (h, loans) in &self.st.holders {
            if !loans.contains(&id) || !in_scope.contains(h) {
                continue;
            }
            let Some(us) = self.uses.get(h) else { continue };
            if let Some(&(p, sp)) = us.iter().find(|(p, _)| *p > self.pos) {
                if best.is_none_or(|(bp, ..)| p < bp) {
                    best = Some((p, sp, *h));
                }
            } else if let Some((s, _)) = lp {
                if let Some(&(p, sp)) = us.iter().find(|(p, _)| *p >= s && *p < self.pos) {
                    if again.is_none_or(|(bp, ..)| p < bp) {
                        again = Some((p, sp, *h));
                    }
                }
            }
        }
        match (best, again) {
            (Some((_, sp, h)), _) => Some((sp, h, false)),
            (None, Some((_, sp, h))) => Some((sp, h, true)),
            _ => None,
        }
    }

    fn declare(&mut self, l: LocalId) {
        let p = self.tick();
        if self.mode == Mode::Collect {
            self.decl_pos.insert(l, p);
        }
        self.st.moved.remove(&l);
        self.st.moved_fields.remove(&l);
        self.st.holders.remove(&l);
    }

    // ---------------------------------------------------------------- places

    /// Root, projection path for conflict detection.
    fn place_path(p: &Place) -> Option<(Root, Vec<Proj>)> {
        match p {
            Place::Local(l) => Some((Root::Local(*l), Vec::new())),
            Place::Static(..) => None,
            Place::Field(b, i) => {
                let (r, mut path) = Self::place_path(b)?;
                path.push(Proj::Field(*i));
                Some((r, path))
            }
            Place::Index(b, _) | Place::Slice(b, ..) => {
                let (r, mut path) = Self::place_path(b)?;
                path.push(Proj::Index);
                Some((r, path))
            }
            Place::Deref(e) => match &e.kind {
                K::Use(inner, _) => {
                    let (r, mut path) = Self::place_path(inner)?;
                    path.push(Proj::Deref);
                    Some((r, path))
                }
                _ => None,
            },
        }
    }

    fn root_local(p: &Place) -> Option<LocalId> {
        match Self::place_path(p) {
            Some((Root::Local(l), _)) => Some(l),
            None => None,
        }
    }

    /// Evaluate the sub-expressions inside a place; returns loans flowing
    /// out of it (for reads of reference-typed data).
    fn place_exprs(&mut self, p: &Place) -> Loans {
        match p {
            Place::Local(l) => {
                self.note_use(*l);
                self.st.holders.get(l).cloned().unwrap_or_default()
            }
            Place::Static(..) => Loans::new(),
            Place::Field(b, _) => self.place_exprs(b),
            Place::Index(b, i) => {
                let mut l = self.place_exprs(b);
                self.in_flight.push(l.clone());
                let li = self.expr(i);
                self.in_flight.pop();
                l.extend(li);
                l
            }
            Place::Deref(e) => self.expr(e),
            Place::Slice(b, lo, hi) => {
                let l = self.place_exprs(b);
                self.in_flight.push(l.clone());
                for e in [lo, hi].into_iter().flatten() {
                    self.expr(e);
                }
                self.in_flight.pop();
                l
            }
        }
    }

    fn is_mutable(&self, p: &Place, span: Span) -> Result<(), Diagnostic> {
        match p {
            Place::Local(l) => {
                let loc = &self.f.locals[*l as usize];
                if loc.mutable || loc.synthetic {
                    return Ok(());
                }
                let n = &loc.name;
                let is_param = self.f.params.contains(l);
                if let Ty::Closure(c) = &loc.ty {
                    if self
                        .ck
                        .closures
                        .get(*c as usize)
                        .is_some_and(|c| c.kind == 1)
                    {
                        return Err(Diagnostic::new(
                            span,
                            format!("cannot call `{n}`: the closure changes variables it captures, so `{n}` must be mutable"),
                        )
                        .note(loc.span, format!("`{n}` is declared here without `mut`"))
                        .help(if is_param {
                            format!("make the parameter mutable: `mut {n}`")
                        } else {
                            format!("make it mutable: `let mut {n}`")
                        }));
                    }
                }
                let d = Diagnostic::new(span, format!("cannot mutate immutable variable `{n}`"))
                    .note(loc.span, format!("`{n}` is declared here without `mut`"));
                Err(if is_param {
                    d.help(format!(
                        "make the parameter mutable: `mut {n}: {}`",
                        self.ck.ty_str(&loc.ty)
                    ))
                } else {
                    d.help(format!("make it mutable: `let mut {n}`"))
                })
            }
            Place::Static(name, m) => {
                if *m {
                    Ok(())
                } else {
                    let n = name.rsplit('.').next().unwrap_or(name);
                    Err(Diagnostic::new(span, format!("cannot mutate immutable static `{n}`"))
                        .help(format!("declare it `static mut {n}` (every access then needs `unsafe`), or put the value in a `Mutex` or an `Atomic`")))
                }
            }
            Place::Field(b, _) | Place::Index(b, _) | Place::Slice(b, ..) => {
                self.is_mutable(b, span)
            }
            Place::Deref(e) => match &e.ty {
                Ty::Ref(_, true) | Ty::Ptr(_) => Ok(()),
                Ty::Ref(inner, false) => {
                    let d = Diagnostic::new(span, "cannot mutate through a `&` reference");
                    // the reference is a variable: say where it comes from
                    let K::Use(Place::Local(r), _) = &e.kind else {
                        return Err(d.help("borrow it with `&mut` where the reference is made"));
                    };
                    let loc = &self.f.locals[*r as usize];
                    if loc.synthetic {
                        return Err(d.help("borrow it with `&mut` where the reference is made"));
                    }
                    let n = &loc.name;
                    let d = d.note(
                        loc.span,
                        format!("`{n}` is a `&` reference, which only allows reading"),
                    );
                    Err(if n == "self" && self.f.params.contains(r) {
                        d.help("take `&mut self` instead of `&self` in this method")
                    } else if self.f.params.contains(r) {
                        d.help(format!(
                            "take a mutable reference instead: `{n}: &mut {}`",
                            self.ck.ty_str(inner)
                        ))
                    } else {
                        d.help(format!(
                            "make `{n}` a mutable reference: borrow with `&mut`"
                        ))
                    })
                }
                _ => Ok(()),
            },
        }
    }

    fn live_loans(&self) -> Vec<usize> {
        let mut out = BTreeSet::new();
        let in_scope: HashSet<LocalId> = self.live_scope.iter().flatten().copied().collect();
        for (h, loans) in &self.st.holders {
            if !in_scope.contains(h) {
                continue;
            }
            let lu = self.last_use.get(h).copied().unwrap_or(0);
            let until_drop = self.drop_readers.contains(h) && !self.st.moved.contains_key(h);
            if lu >= self.pos || until_drop {
                out.extend(loans.iter().copied());
            }
        }
        for f in &self.in_flight {
            out.extend(f.iter().copied());
        }
        out.into_iter().collect()
    }

    fn overlaps(a: &[Proj], b: &[Proj]) -> bool {
        a.iter()
            .zip(b)
            .all(|(x, y)| x == y || matches!((x, y), (Proj::Index, Proj::Index)))
    }

    /// Check an access against live loans and the moved set.
    fn access(&mut self, p: &Place, kind: Access, span: Span) {
        if self.mode != Mode::Check {
            return;
        }
        let Some((root, path)) = Self::place_path(p) else {
            return;
        };
        let Root::Local(l) = root.clone();
        // use after move
        if kind != Access::Write || !path.is_empty() {
            if let Some(&mspan) = self.st.moved.get(&l) {
                let msg = if kind == Access::Write {
                    format!("cannot assign to a part of moved value {}", self.name(l))
                } else {
                    format!("use of moved value {}", self.name(l))
                };
                let d = Diagnostic::new(span, msg).note(
                    mspan,
                    if mspan.lo >= span.lo {
                        "value moved here, in an earlier iteration of the loop"
                    } else {
                        "value moved here"
                    },
                );
                let d = self.move_help(l, mspan, d);
                self.report(d);
                return;
            }
            // a field moved out: that field, or the whole value, is gone
            if let Some(fs) = self.st.moved_fields.get(&l) {
                let hit = match path.first() {
                    // assigning a whole field that was moved out puts it back
                    Some(Proj::Field(_)) if kind == Access::Write && path.len() == 1 => None,
                    Some(Proj::Field(i)) => fs.iter().find(|(j, _)| j == i),
                    _ if kind == Access::Write && path.is_empty() => None,
                    _ => fs.first(),
                };
                if let Some(&(i, mspan)) = hit {
                    let field = self.field_name(l, i);
                    let msg = if kind == Access::Write && path.len() > 1 {
                        // moving `d.a.b` moves all of `d.a`
                        format!(
                            "cannot assign to a part of `{field}` of {}, which was moved out",
                            self.name(l)
                        )
                    } else if kind == Access::Write {
                        format!(
                            "cannot assign to `{field}` of {}, which was moved out",
                            self.name(l)
                        )
                    } else if path.is_empty() {
                        format!(
                            "use of partly moved value {}: `{field}` was moved out",
                            self.name(l)
                        )
                    } else {
                        format!("use of moved field `{field}` of {}", self.name(l))
                    };
                    let d = Diagnostic::new(span, msg).note(mspan, "field moved here");
                    self.report(if kind == Access::Write && path.len() > 1 {
                        d.help(format!("moving a nested field moves the whole field; assign all of `{field}` again instead"))
                    } else {
                        d
                    });
                    return;
                }
            }
        }
        // mutability
        if matches!(kind, Access::Write | Access::Mutable) {
            if let Err(d) = self.is_mutable(p, span) {
                self.report(d);
                return;
            }
        }
        for id in self.live_loans() {
            let loan = &self.loans[id];
            if loan.root != root {
                continue;
            }
            if !Self::overlaps(&loan.path, &path) {
                continue;
            }
            // overwriting/moving a reference itself doesn't affect what it points to
            if matches!(kind, Access::Write | Access::Move)
                && loan.path.len() > path.len()
                && loan.path[path.len()..].contains(&Proj::Deref)
            {
                continue;
            }
            let conflict = match (loan.mutable, kind) {
                (true, _) => true,
                (false, Access::Read | Access::Shared) => false,
                (false, _) => true,
            };
            if conflict {
                let what = match kind {
                    Access::Read => "use",
                    Access::Write => "assign to",
                    Access::Move => "move out of",
                    Access::Shared => "borrow",
                    Access::Mutable => "mutably borrow",
                };
                let lspan = loan.span;
                let how = if loan.mutable {
                    "mutably borrowed"
                } else {
                    "borrowed"
                };
                let msg = format!("cannot {what} {} because it is {how}", self.name(l));
                let d = Diagnostic::new(span, msg);
                let kind_of = if loan.mutable {
                    "mutable borrow"
                } else {
                    "borrow"
                };
                let d = match self.later_use(id) {
                    Some((_, h, true)) if self.f.locals[h as usize].name == "for#iter" => {
                        d.note(lspan, format!("{kind_of} of {} created here, for the `for` loop, which uses it until the loop ends", self.name(l)))
                            .help(format!("{} cannot change while a `for` loop iterates over it; collect the changes and make them after the loop, or loop over indices", self.name(l)))
                    }
                    Some((use_span, h, again)) if use_span != span => {
                        let hl = &self.f.locals[h as usize];
                        let by = if hl.synthetic || hl.name.contains('#') {
                            String::new()
                        } else {
                            format!(", through {}", self.name(h))
                        };
                        let when = if again {
                            "again in the next iteration of the loop"
                        } else {
                            "later"
                        };
                        let d = d.note(lspan, format!("{kind_of} of {} created here", self.name(l)));
                        if use_span == lspan {
                            d
                        } else {
                            d.note(use_span, format!("the {kind_of} is used {when} here{by}"))
                        }
                    }
                    _ => d.note(lspan, format!("{kind_of} created here (and used later)")),
                };
                self.report(d);
                return;
            }
        }
    }

    /// After a use of moved local `l`: how to keep it usable.
    fn move_help(&self, l: LocalId, mspan: Span, d: Diagnostic) -> Diagnostic {
        let loc = &self.f.locals[l as usize];
        if loc.synthetic {
            return d;
        }
        let ty = self.ck.ty_str(&loc.ty);
        let moved_code = self.ck.snippet(mspan);
        let d = d.note(
            loc.span,
            format!(
                "`{}` has type `{ty}`, which is moved rather than copied",
                loc.name
            ),
        );
        match moved_code {
            Some(c) if c == loc.name => d.help(format!(
                "to keep using `{c}`, borrow it where it is moved (`&{c}`), if that accepts a reference, or move a copy: `{c}.clone()`"
            )),
            _ => d,
        }
    }

    fn new_loan(&mut self, p: &Place, mutable: bool, span: Span) -> Option<usize> {
        let (root, path) = Self::place_path(p)?;
        self.loans.push(Loan {
            root,
            path,
            mutable,
            span,
        });
        Some(self.loans.len() - 1)
    }

    fn mark_moved(&mut self, p: &Place, span: Span) {
        if self.mode != Mode::Check && self.mode != Mode::Collect {
            return;
        }
        match p {
            Place::Local(l) => {
                self.st.moved.insert(*l, span);
            }
            Place::Field(..) => {
                let Some(l) = Self::root_local(p) else { return };
                // a field of a struct or tuple local: only that field is gone
                // (moving `x.a.b` takes all of `x.a`)
                if let Some((_, path)) = Self::place_path(p) {
                    if let (Some(Proj::Field(i)), true) = (path.first(), self.partial_ok(l)) {
                        let fs = self.st.moved_fields.entry(l).or_default();
                        if !fs.iter().any(|(j, _)| j == i) {
                            fs.push((*i, span));
                        }
                        return;
                    }
                }
                // otherwise consuming a field consumes the whole (owned) value
                self.st.moved.insert(l, span);
            }
            _ => {}
        }
    }

    /// Matches the code generator's rule for keeping the other fields.
    fn partial_ok(&self, l: LocalId) -> bool {
        self.ck.partial_move_ok(&self.f.locals[l as usize].ty)
    }

    fn field_name(&self, l: LocalId, i: u32) -> String {
        match &self.f.locals[l as usize].ty {
            Ty::Adt(id, _) => self.ck.adts[*id as usize]
                .field_names()
                .get(i as usize)
                .cloned()
                .unwrap_or_else(|| i.to_string()),
            _ => i.to_string(),
        }
    }

    /// Moving out of a place is only allowed for owned locals and their fields.
    fn check_movable(&mut self, p: &Place, ty: &Ty, span: Span) {
        let mut cur = p;
        loop {
            match cur {
                Place::Local(_) => break,
                Place::Field(b, _) => {
                    // a field of a type with a `drop` block cannot be moved out
                    if let Some(bt) = self.place_ty(b) {
                        if let Ty::Adt(id, _) = &bt {
                            if self.ck.adts[*id as usize].drop_impl.is_some() {
                                let n = self.ck.adts[*id as usize].name.clone();
                                self.error(span, format!("cannot move a field out of `{n}`, which has a `drop` block; borrow it instead"));
                                return;
                            }
                        }
                    }
                    cur = b;
                }
                Place::Index(..) | Place::Slice(..) => {
                    self.error(span, format!("cannot move a `{}` out of an array or slice element; borrow it with `&` instead", self.ck.ty_str(ty)));
                    return;
                }
                Place::Deref(_) => {
                    let help = if self.has_clone(ty) {
                        "borrow it with `&`, or copy it with `.clone()`"
                    } else {
                        "borrow it with `&` instead"
                    };
                    self.report(
                        Diagnostic::new(
                            span,
                            format!("cannot move a `{}` out of a reference", self.ck.ty_str(ty)),
                        )
                        .help(help),
                    );
                    return;
                }
                Place::Static(..) => {
                    self.error(span, "cannot move out of a static".into());
                    return;
                }
            }
        }
    }

    /// Does `ty`'s type (constructor) implement `Clone`?
    fn has_clone(&self, ty: &Ty) -> bool {
        let Some(tid) = self.ck.prelude_trait("Clone") else {
            return false;
        };
        self.ck.impls.iter().any(|im| {
            im.trait_id == Some(tid)
                && match (&im.self_ty, ty) {
                    (Ty::Adt(a, _), Ty::Adt(b, _)) => a == b,
                    (a, b) => a == b,
                }
        })
    }

    fn place_ty(&self, p: &Place) -> Option<Ty> {
        match p {
            Place::Local(l) => Some(self.f.locals[*l as usize].ty.clone()),
            Place::Static(..) => None,
            Place::Field(b, i) => self
                .ck
                .fields_of(&self.place_ty(b)?)?
                .get(*i as usize)
                .cloned(),
            Place::Index(b, _) => match self.place_ty(b)? {
                Ty::Array(e, _) | Ty::Slice(e) => Some(*e),
                _ => None,
            },
            Place::Slice(b, ..) => match self.place_ty(b)? {
                Ty::Array(e, _) | Ty::Slice(e) => Some(Ty::Slice(e)),
                Ty::Str => Some(Ty::Str),
                _ => None,
            },
            Place::Deref(e) => match &e.ty {
                Ty::Ref(t, _) | Ty::Ptr(t) => Some((**t).clone()),
                _ => None,
            },
        }
    }

    // ------------------------------------------------------------ expressions

    fn exprs_in_flight(&mut self, xs: &[Expr]) -> Loans {
        self.exprs_in_flight_each(xs).0
    }

    /// Evaluate call arguments; returns all loans and each argument's loans.
    fn exprs_in_flight_each(&mut self, xs: &[Expr]) -> (Loans, Vec<Loans>) {
        let mut per: Vec<Loans> = Vec::new();
        let mut all = Loans::new();
        let base = self.in_flight.len();
        let mut reserved: Vec<(usize, Span, Place)> = Vec::new();
        for e in xs {
            // two-phase borrows: `&mut place` arguments are reserved until the call
            if let K::Borrow(p, true) = &e.kind {
                self.tick();
                self.cur_span = e.span;
                let pl = self.place_exprs(p);
                self.access(p, Access::Shared, e.span);
                let mut mine = Loans::new();
                if let Some(id) = self.new_loan(p, true, e.span) {
                    reserved.push((id, e.span, p.clone()));
                    mine.insert(id);
                } else {
                    self.access(p, Access::Mutable, e.span);
                }
                mine.extend(pl.iter().copied().filter(|_| matches!(p, Place::Deref(_))));
                all.extend(mine.iter().copied());
                per.push(mine);
                continue;
            }
            let l = self.expr(e);
            all.extend(l.iter().copied());
            per.push(l.clone());
            self.in_flight.push(l);
        }
        // activate reserved mutable loans
        if self.mode == Mode::Check {
            let others: Vec<usize> = self.in_flight[base..].iter().flatten().copied().collect();
            for (id, span, place) in &reserved {
                let me = self.loans[*id].clone();
                let conflicting = others
                    .iter()
                    .copied()
                    .chain(reserved.iter().map(|r| r.0).filter(|r| r != id))
                    .find(|o| {
                        let ol = &self.loans[*o];
                        ol.root == me.root && Self::overlaps(&ol.path, &me.path)
                    });
                if let Some(o) = conflicting {
                    let Root::Local(l) = me.root.clone();
                    let ospan = self.loans[o].span;
                    let msg = format!(
                        "cannot mutably borrow {} because it is also borrowed by another argument",
                        self.name(l)
                    );
                    self.error_note(*span, msg, ospan, "other borrow here");
                } else {
                    // activation: the full `&mut` check against live loans and mutability
                    self.access(place, Access::Mutable, *span);
                }
            }
        }
        self.in_flight.truncate(base);
        (all, per)
    }

    fn expr(&mut self, e: &Expr) -> Loans {
        self.tick();
        self.cur_span = e.span;
        match &e.kind {
            K::Int(_) | K::Float(_) | K::Bool(_) | K::Str(_) | K::Unit => Loans::new(),
            K::Use(p, kind) => {
                let loans = self.place_exprs(p);
                match kind {
                    UseKind::Copy => self.access(p, Access::Read, e.span),
                    UseKind::Move => {
                        self.access(p, Access::Move, e.span);
                        if self.mode == Mode::Check {
                            self.check_movable(p, &e.ty, e.span);
                        }
                        self.mark_moved(p, e.span);
                    }
                }
                if self.ck.has_refs(&e.ty) {
                    loans
                } else {
                    Loans::new()
                }
            }
            K::Borrow(p, m) => {
                let inner = self.place_exprs(p);
                self.access(p, if *m { Access::Mutable } else { Access::Shared }, e.span);
                let mut out = Loans::new();
                if let Some(id) = self.new_loan(p, *m, e.span) {
                    out.insert(id);
                }
                // reborrows through a reference keep the original loans alive
                if matches!(p, Place::Deref(_)) || place_has_deref(p) {
                    out.extend(inner);
                }
                out
            }
            K::Unary(_, a) => {
                self.expr(a);
                Loans::new()
            }
            K::Cast(a, _) => {
                let l = self.expr(a);
                if self.ck.has_refs(&e.ty) {
                    l
                } else {
                    Loans::new()
                }
            }
            K::ArrayToSlice(a) => self.expr(a),
            K::Binary(_, a, b) => {
                let la = self.expr(a);
                self.in_flight.push(la);
                self.expr(b);
                self.in_flight.pop();
                Loans::new()
            }
            K::FnRef(_) => Loans::new(),
            // suspending keeps every local where it is (the frame does not move)
            K::Suspend(_, v) => {
                self.expr(v);
                Loans::new()
            }
            K::CallPtr(f, args) => {
                let lf = self.expr(f);
                self.in_flight.push(lf);
                let l = self.exprs_in_flight(args);
                self.in_flight.pop();
                if self.ck.has_refs(&e.ty) {
                    l
                } else {
                    Loans::new()
                }
            }
            K::Call(name, args) => {
                let (_, per) = self.exprs_in_flight_each(args);
                let storing = self.ck.storing.contains(name);
                self.flow_into_mut_args(args, &per, e.span, storing);
                if !self.ck.has_refs(&e.ty) {
                    return Loans::new();
                }
                // the result keeps alive what it can point into (see `summaries`)
                let mut out = Loans::new();
                match self.ck.summaries.get(name) {
                    Some(sum) => {
                        for &(i, inner) in sum {
                            let Some(direct) = per.get(i) else { continue };
                            let deep = self.inner_loans(direct);
                            if !inner {
                                out.extend(direct.iter().copied());
                            }
                            out.extend(deep);
                        }
                    }
                    None => {
                        for direct in &per {
                            let deep = self.inner_loans(direct);
                            out.extend(direct.iter().copied());
                            out.extend(deep);
                        }
                    }
                }
                out
            }
            K::Intrinsic(xir::Intrinsic::Rebind, args) => {
                self.expr(&args[0]);
                self.expr(&args[1])
            }
            K::Intrinsic(_, args) => {
                let l = self.exprs_in_flight(args);
                if self.ck.has_refs(&e.ty) {
                    l
                } else {
                    Loans::new()
                }
            }
            K::Struct(xs) | K::Tuple(xs) | K::Array(xs) | K::Variant(_, xs) => {
                self.exprs_in_flight(xs)
            }
            K::ArrayRepeat(a, _) => self.expr(a),
            K::Assign(p, v) => {
                let lv = self.expr(v);
                self.tick();
                self.in_flight.push(lv.clone());
                let _ = self.place_exprs(p);
                self.in_flight.pop();
                self.access(p, Access::Write, e.span);
                match p {
                    Place::Local(l) => {
                        self.st.moved.remove(l);
                        self.st.moved_fields.remove(l);
                        self.st.holders.insert(*l, lv);
                    }
                    _ => {
                        if place_has_deref(p) {
                            // memory behind a reference may outlive this function's locals
                            self.check_store_behind_ref(&lv, e.span);
                        } else if let Some(l) = Self::root_local(p) {
                            if let Some((_, path)) = Self::place_path(p) {
                                if let [Proj::Field(i)] = path[..] {
                                    if let Some(fs) = self.st.moved_fields.get_mut(&l) {
                                        fs.retain(|(j, _)| *j != i);
                                        if fs.is_empty() {
                                            self.st.moved_fields.remove(&l);
                                        }
                                    }
                                }
                            }
                            self.st.holders.entry(l).or_default().extend(lv);
                        }
                    }
                }
                Loans::new()
            }
            K::CompoundAssign(_, p, v) => {
                self.expr(v);
                self.tick();
                let _ = self.place_exprs(p);
                self.access(p, Access::Read, e.span);
                self.access(p, Access::Write, e.span);
                Loans::new()
            }
            K::Block(b) => self.block(b, e.span),
            K::If(c, t, els) => {
                self.expr(c);
                let start = self.st.clone();
                let lt = self.expr(t);
                let after_then = std::mem::replace(&mut self.st, start);
                let le = match els {
                    Some(x) => self.expr(x),
                    None => Loans::new(),
                };
                self.st.merge(&after_then);
                if after_then.diverged && els.is_some() && self.st.diverged {
                    self.st.diverged = true;
                }
                let mut out = lt;
                out.extend(le);
                out
            }
            K::Loop(body, id) => {
                let start_pos = self.pos;
                let entry = self.st.clone();
                self.breaks.insert(*id, Vec::new());
                self.continues.insert(*id, Vec::new());
                self.expr(body);
                let end_pos = self.pos;
                if self.mode == Mode::Collect {
                    self.loop_ranges.push((start_pos, end_pos));
                } else {
                    // second iteration: values moved in the first one are now moved
                    let mut head = entry.clone();
                    head.merge(&self.st);
                    for c in self.continues.get(id).cloned().unwrap_or_default() {
                        head.merge(&c);
                    }
                    self.st = head;
                    self.pos = start_pos;
                    self.continues.insert(*id, Vec::new());
                    self.expr(body);
                    self.pos = end_pos;
                }
                let breaks = self.breaks.remove(id).unwrap_or_default();
                self.continues.remove(id);
                let mut out = State {
                    diverged: true,
                    ..Default::default()
                };
                for b in &breaks {
                    out.merge(b);
                }
                self.st = out;
                Loans::new()
            }
            K::Break(id, v) => {
                if let Some(v) = v {
                    self.expr(v);
                }
                let s = self.st.clone();
                self.breaks.entry(*id).or_default().push(s);
                self.st.diverged = true;
                Loans::new()
            }
            K::Continue(id) => {
                let s = self.st.clone();
                self.continues.entry(*id).or_default().push(s);
                self.st.diverged = true;
                Loans::new()
            }
            K::Return(v) => {
                if let Some(v) = v {
                    let l = self.expr(v);
                    self.check_escape(&l, v.span, true);
                }
                self.st.diverged = true;
                Loans::new()
            }
            K::Match(p, arms) => {
                let scrut_loans = self.place_exprs(p);
                let moves = arms.iter().any(|a| self.pat_moves(&a.pat));
                if !moves {
                    self.access(p, Access::Read, e.span);
                }
                let start = self.st.clone();
                let mut merged = State {
                    diverged: true,
                    ..Default::default()
                };
                let mut out = Loans::new();
                for arm in arms {
                    self.st = start.clone();
                    self.tick();
                    if self.pat_moves(&arm.pat) {
                        self.access(p, Access::Move, arm.span);
                        if self.mode == Mode::Check {
                            if let Some(t) = self.place_ty(p) {
                                self.check_movable(p, &t, arm.span);
                            }
                        }
                        self.mark_moved(p, arm.span);
                    }
                    self.bind_pat(&arm.pat, Some(p.clone()), &scrut_loans, arm.span);
                    if let Some(g) = &arm.guard {
                        self.expr(g);
                    }
                    let l = self.expr(&arm.body);
                    out.extend(l);
                    merged.merge(&self.st);
                }
                self.st = merged;
                out
            }
            K::Is(p, _) => {
                self.place_exprs(p);
                self.access(p, Access::Read, e.span);
                Loans::new()
            }
            K::Drop(p) => {
                self.place_exprs(p);
                self.access(p, Access::Move, e.span);
                self.mark_moved(p, e.span);
                Loans::new()
            }
        }
    }

    /// Loans held by what `loans` point to, transitively (references stored
    /// inside borrowed values).
    fn inner_loans(&self, loans: &Loans) -> Loans {
        let mut out = Loans::new();
        let mut work: Vec<usize> = loans.iter().copied().collect();
        let mut seen: HashSet<LocalId> = HashSet::new();
        while let Some(id) = work.pop() {
            let Root::Local(root) = self.loans[id].root.clone();
            if !seen.insert(root) {
                continue;
            }
            if let Some(h) = self.st.holders.get(&root) {
                for &x in h {
                    if out.insert(x) {
                        work.push(x);
                    }
                }
            }
        }
        out
    }

    /// A call `f(&mut x, &y)` where `x` can hold references may store `&y`
    /// inside `x`: from then on `x` holds `y`'s loans. If the `&mut` points
    /// outside this function (a parameter), no local may be stored.
    /// `storing`: the callee writes through raw pointers, so it can also
    /// store into values reached by shared references (`ch.send(&x)`).
    fn flow_into_mut_args(&mut self, args: &[Expr], per: &[Loans], span: Span, storing: bool) {
        // a closure argument that is given a `&mut` to something holding
        // references can store its captured references there (`m.with(|o|
        // *o = Some(&s))`): the call is as good as a storing one
        let storing = storing
            || args.iter().any(|a| match &a.ty {
                Ty::Closure(id) => self.ck.closures[*id as usize]
                    .params
                    .iter()
                    .any(|p| matches!(p, Ty::Ref(t, true) if self.ck.has_refs(t))),
                _ => false,
            });
        for (i, a) in args.iter().enumerate() {
            let Ty::Ref(inner, m) = &a.ty else {
                continue;
            };
            if !*m && !storing {
                continue;
            }
            // a storing callee changes memory behind a shared reference only
            // through raw pointers: never behind a `&&str` (`println("{}", s)`)
            if !*m && !self.ck.mutable_behind_shared(inner) {
                continue;
            }
            if !self.ck.has_refs(inner) {
                continue;
            }
            // a poll's `cx: &mut Context` is only stored by something that
            // can hold a Context (a frame keeps it just for one poll)
            let ctx = self.ck.prelude_adt("Context");
            let holds_ctx = ctx.is_some_and(|c| {
                !matches!(**inner, Ty::Frame(_)) && self.ck.mentions_adt(inner, c)
            });
            let mut others: Loans = per
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .filter(|(j, _)| {
                    let is_cx = matches!(&args[*j].ty, Ty::Ref(t, _) if matches!(&**t, Ty::Adt(id, _) if Some(*id) == ctx));
                    !is_cx || holds_ctx
                })
                // a `&U` (whose `U` holds no references) can only be stored
                // where references into a `U` fit
                .filter(|(j, _)| match &args[*j].ty {
                    Ty::Ref(u, _) if !self.ck.has_refs(u) => self.ck.may_hold_ref_into(inner, u),
                    _ => true,
                })
                .flat_map(|(_, l)| l.iter().copied())
                .collect();
            let deep = self.inner_loans(&others);
            // a closure (or a closure's environment) stores what its
            // captures hold; a reference to a captured variable itself only
            // where a reference into that variable's type fits (not a
            // `&String` parameter captured by reference into a
            // `Vec<&String>`)
            let closure_arg = |t: &Ty| match t {
                Ty::Closure(_) => true,
                Ty::Ref(c, _) => matches!(&**c, Ty::Closure(_)),
                _ => false,
            };
            let from_closures: Vec<usize> = per
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i && closure_arg(&args[*j].ty))
                .flat_map(|(_, l)| l.iter().copied())
                .collect();
            others.retain(|l| {
                if !from_closures.contains(l) {
                    return true;
                }
                let Root::Local(r) = self.loans[*l].root.clone();
                self.ck
                    .may_hold_ref_into(inner, &self.f.locals[r as usize].ty)
            });
            others.extend(deep);
            if others.is_empty() {
                continue;
            }
            let targets: Vec<usize> = per[i]
                .iter()
                .copied()
                .filter(|id| self.loans[*id].mutable || storing)
                .collect();
            let mut outside = targets.is_empty();
            for t in targets {
                let loan = self.loans[t].clone();
                if loan.via_deref() {
                    outside = true;
                    continue;
                }
                let Root::Local(root) = loan.root.clone();
                let add: Vec<usize> = others
                    .iter()
                    .copied()
                    .filter(|o| self.loans[*o].root != loan.root)
                    .collect();
                self.st.holders.entry(root).or_default().extend(add.clone());
                // a value that reaches other memory through a raw pointer (a
                // `MutexGuard` writing into its `Mutex`) stores there too:
                // into what it borrows
                if self.ck.mutable_behind_shared(inner) {
                    let held: Loans = self.st.holders.get(&root).cloned().unwrap_or_default();
                    let mut through = self.inner_loans(&held);
                    through.extend(held.iter().copied());
                    for h in through {
                        let hl = self.loans[h].clone();
                        if hl.root == loan.root || add.contains(&h) {
                            continue;
                        }
                        // only into borrowed memory that can be changed
                        // through a shared reference (the guard's `Mutex`),
                        // not into what an owning container's elements borrow
                        let Root::Local(hr) = hl.root.clone();
                        let rt = self.f.locals[hr as usize].ty.deref_all().clone();
                        if !self.ck.interior_target(&rt) {
                            continue;
                        }
                        if hl.via_deref() {
                            outside = true;
                            continue;
                        }
                        let Root::Local(r2) = hl.root.clone();
                        let add2: Vec<usize> = add
                            .iter()
                            .copied()
                            .filter(|o| self.loans[*o].root != hl.root)
                            .collect();
                        self.st.holders.entry(r2).or_default().extend(add2);
                    }
                }
            }
            if outside {
                self.check_store_behind_ref(&others, span);
            }
        }
    }

    /// Storing references to locals into memory reached through a reference.
    fn check_store_behind_ref(&mut self, loans: &Loans, span: Span) {
        if self.mode != Mode::Check {
            return;
        }
        for id in loans {
            let loan = self.loans[*id].clone();
            if !loan.via_deref() {
                let Root::Local(l) = loan.root.clone();
                // a closure's environment: the closure stores a reference to
                // a value it owns
                if let Ty::Closure(cid) = self.f.locals[l as usize].ty.deref_all() {
                    let c = &self.ck.closures[*cid as usize];
                    let owned: Vec<String> = c
                        .names
                        .iter()
                        .zip(&c.fields)
                        .filter(|(_, t)| !matches!(t, Ty::Ref(..)))
                        .map(|(n, _)| format!("`{n}`"))
                        .collect();
                    let what = if owned.is_empty() {
                        "a value it captured".to_string()
                    } else {
                        owned.join(", ")
                    };
                    self.report(
                        Diagnostic::new(
                            span,
                            format!("this closure stores a reference to {what}, which it owns: the reference would outlive the closure"),
                        )
                        .help("capture it by reference (without `move`), or store a clone"),
                    );
                    continue;
                }
                let msg = format!("{} does not live long enough: a reference to it would be stored in memory that outlives this function", self.name(l));
                self.error_note(span, msg, loan.span, "borrowed here");
            }
        }
    }

    fn pat_moves(&self, p: &Pat) -> bool {
        match p {
            Pat::Bind(id, BindMode::Value) => !self.ck.is_copy(&self.f.locals[*id as usize].ty),
            Pat::Tuple(ps) | Pat::Variant(_, ps) | Pat::Or(ps) => {
                ps.iter().any(|p| self.pat_moves(p))
            }
            _ => false,
        }
    }

    /// Declare pattern bindings; by-reference bindings borrow the scrutinee.
    /// `scrut` tracks the sub-place being matched (field projections and
    /// dereferences included) so by-reference bindings borrow exactly it.
    fn bind_pat(&mut self, p: &Pat, scrut: Option<Place>, scrut_loans: &Loans, span: Span) {
        match p {
            Pat::Bind(id, mode) => {
                self.declare(*id);
                let mut held = Loans::new();
                if let (BindMode::Ref(m), Some(sp)) = (mode, &scrut) {
                    self.access(sp, if *m { Access::Mutable } else { Access::Shared }, span);
                    if let Some(l) = self.new_loan(sp, *m, span) {
                        held.insert(l);
                    }
                    if place_has_deref(sp) {
                        held.extend(scrut_loans.iter().copied());
                    }
                } else if self.ck.has_refs(&self.f.locals[*id as usize].ty) {
                    held.extend(scrut_loans.iter().copied());
                }
                self.st.holders.insert(*id, held);
                if let Some(s) = self.live_scope.last_mut() {
                    s.push(*id);
                }
            }
            Pat::Tuple(ps) | Pat::Variant(_, ps) => {
                for (i, q) in ps.iter().enumerate() {
                    let sub = scrut.clone().map(|s| Place::Field(Box::new(s), i as u32));
                    self.bind_pat(q, sub, scrut_loans, span);
                }
            }
            Pat::Or(ps) => {
                for q in ps {
                    self.bind_pat(q, scrut.clone(), scrut_loans, span);
                }
            }
            Pat::Deref(inner) => {
                let sub = scrut.map(|s| {
                    let ty = self.place_ty(&s).unwrap_or(Ty::unit());
                    Place::Deref(Box::new(Expr {
                        kind: K::Use(s, UseKind::Copy),
                        ty,
                        span,
                    }))
                });
                self.bind_pat(inner, sub, scrut_loans, span)
            }
            _ => {}
        }
    }

    fn block(&mut self, b: &xir::Block, span: Span) -> Loans {
        let is_body = std::mem::take(&mut self.body_block);
        self.live_scope.push(Vec::new());
        // synthetic locals owned by this block are in scope for its duration
        for &l in &b.scope {
            if self.f.locals[l as usize].synthetic {
                self.live_scope.last_mut().unwrap().push(l);
            }
        }
        for s in &b.stmts {
            match s {
                Stmt::Let(l, v) => {
                    let lv = self.expr(v);
                    self.declare(*l);
                    self.st.holders.insert(*l, lv);
                    if !self.f.locals[*l as usize].synthetic {
                        self.live_scope.last_mut().unwrap().push(*l);
                    } else if !self.live_scope.iter().any(|s| s.contains(l)) {
                        // synthetic local owned by an enclosing block
                        if let Some(owner) = self.owner_scope(*l) {
                            self.live_scope[owner].push(*l);
                        }
                    }
                }
                Stmt::LetPat(p, v) => {
                    let lv = self.expr(v);
                    self.bind_pat(p, None, &lv, span);
                }
                Stmt::Expr(x) => {
                    self.expr(x);
                }
            }
        }
        let tail = match &b.tail {
            Some(t) => self.expr(t),
            None => Loans::new(),
        };
        // locals of this block die here
        let dying: Vec<LocalId> = b.scope.clone();
        if !self.st.diverged {
            let none = Loans::new();
            self.check_dying(
                &dying,
                if is_body { &none } else { &tail },
                b.tail.as_ref().map(|t| t.span).unwrap_or(span),
            );
        }
        self.live_scope.pop();
        for l in &dying {
            self.st.holders.remove(l);
        }
        tail
    }

    fn owner_scope(&self, _l: LocalId) -> Option<usize> {
        if self.live_scope.is_empty() {
            None
        } else {
            Some(self.live_scope.len() - 1)
        }
    }

    /// Values escaping a scope must not borrow from locals that die with it.
    fn check_dying(&mut self, dying: &[LocalId], tail: &Loans, tail_span: Span) {
        if self.mode != Mode::Check || dying.is_empty() {
            return;
        }
        let dying_set: HashSet<LocalId> = dying.iter().copied().collect();
        for id in tail {
            let loan = &self.loans[*id];
            let Root::Local(l) = loan.root.clone();
            if dying_set.contains(&l) && !loan.via_deref() {
                let lspan = loan.span;
                let msg = format!(
                    "{} does not live long enough: the borrow escapes the block that owns it",
                    self.name(l)
                );
                self.error_note(tail_span, msg, lspan, "borrowed here");
            }
        }
        // locals are destroyed in reverse order: one declared earlier is destroyed
        // later, so its destructor must not read a borrow of one declared after it
        for (i, &h) in dying.iter().enumerate() {
            if !self.ck.drop_uses_borrows(&self.f.locals[h as usize].ty)
                || self.st.moved.contains_key(&h)
            {
                continue;
            }
            let later: HashSet<LocalId> = dying[i + 1..].iter().copied().collect();
            let Some(ls) = self.st.holders.get(&h).cloned() else {
                continue;
            };
            for id in ls {
                let loan = self.loans[id].clone();
                let Root::Local(l) = loan.root.clone();
                if later.contains(&l) && !loan.via_deref() {
                    let msg = format!(
                        "{} does not live long enough: it is destroyed while {} still borrows it, and {}'s destructor runs afterwards",
                        self.name(l),
                        self.name(h),
                        self.name(h)
                    );
                    self.error_note(
                        loan.span,
                        msg,
                        self.f.locals[h as usize].span,
                        "declare this after the value it borrows, or drop it first",
                    );
                }
            }
        }
        // outer variables still used later must not hold loans on dying locals
        let outer: Vec<LocalId> = self.live_scope[..self.live_scope.len() - 1]
            .iter()
            .flatten()
            .copied()
            .collect();
        for h in outer {
            if dying_set.contains(&h) {
                continue;
            }
            let lu = self.last_use.get(&h).copied().unwrap_or(0);
            // a destructor that can read borrowed data is a use at scope end
            let drop_reads = self.ck.drop_uses_borrows(&self.f.locals[h as usize].ty)
                && !self.st.moved.contains_key(&h);
            if lu <= self.pos && !drop_reads {
                continue;
            }
            let Some(ls) = self.st.holders.get(&h).cloned() else {
                continue;
            };
            for id in ls {
                let loan = &self.loans[id];
                let Root::Local(l) = loan.root.clone();
                if dying_set.contains(&l) && !loan.via_deref() {
                    let lspan = loan.span;
                    let msg = format!("{} does not live long enough: it is still borrowed by {} after its scope ends", self.name(l), self.name(h));
                    self.error_note(
                        lspan,
                        msg,
                        self.f.locals[h as usize].span,
                        "the borrowing variable is declared here and used later",
                    );
                }
            }
        }
    }

    fn check_escape(&mut self, loans: &Loans, span: Span, is_return: bool) {
        if self.mode != Mode::Check {
            return;
        }
        for id in loans {
            let loan = &self.loans[*id];
            if !loan.via_deref() {
                let Root::Local(l) = loan.root.clone();
                let lspan = loan.span;
                let what = if is_return {
                    "returns a reference to"
                } else {
                    "leaks a reference to"
                };
                let returns_closure = is_return && matches!(self.f.ret, Ty::Closure(_));
                let msg = if returns_closure {
                    format!(
                        "the returned closure borrows {}, which is destroyed when the function returns",
                        self.name(l)
                    )
                } else {
                    format!(
                        "function {what} {}, which is destroyed when the function returns",
                        self.name(l)
                    )
                };
                let d = Diagnostic::new(span, msg);
                let loc = &self.f.locals[l as usize];
                let d = if lspan.lo >= span.lo && lspan.hi <= span.hi && !loc.synthetic {
                    let what = if self.f.params.contains(&l) {
                        "a parameter of this function, passed by value"
                    } else {
                        "a local variable of this function"
                    };
                    d.note(loc.span, format!("`{}` is {what}", loc.name))
                } else {
                    d.note(lspan, "borrowed here")
                };
                let d = match &self.f.ret {
                    _ if returns_closure => d.help("make it a `move` closure, which takes what it uses with it: `move |...| ...`"),
                    Ty::Ref(t, _) if is_return && matches!(**t, Ty::Slice(_)) => {
                        let Ty::Slice(e) = &**t else { unreachable!() };
                        d.help(format!(
                            "return an owned `Vec<{}>` instead of a slice",
                            self.ck.ty_str(e)
                        ))
                    }
                    Ty::Ref(t, _) if **t == Ty::Str => {
                        d.help("return an owned `String` instead of a `&str`")
                    }
                    Ty::Ref(t, _) if is_return => d.help(format!(
                        "return the value itself (`{}`) instead of a reference to it",
                        self.ck.ty_str(t)
                    )),
                    _ if is_return => d.help("return an owned value instead of a reference"),
                    _ => d,
                };
                self.report(d);
            }
        }
    }
}

fn place_has_deref(p: &Place) -> bool {
    match p {
        Place::Deref(_) => true,
        Place::Field(b, _) | Place::Index(b, _) | Place::Slice(b, ..) => place_has_deref(b),
        _ => false,
    }
}

// ------------------------------------------------------------------------
// Result summaries: what a function's returned references point into.
//
// A location is described relative to a parameter's value: level 1 is the
// memory the argument value refers to directly (`&self.field`), level 2+
// is memory reached through references stored inside it (`&self.input[..]`
// where `input: &str`). At a call site, a level-1 result keeps the
// argument's own loans alive; a level-2+ result only the loans the
// argument's referent holds, so `p.word()` borrows the text, not `p`.

/// (parameter index, `true` for level 2+ only).
pub type Summary = BTreeSet<(usize, bool)>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Mem {
    /// Memory at `level` relative to parameter `i` (0 = the parameter variable).
    Param(usize, u32),
    /// A local of the function being summarized.
    Frame(LocalId),
}

type Origins = BTreeSet<(usize, u32)>;

struct OriginCx<'a> {
    ck: &'a Checker,
    f: &'a Func,
    sums: &'a HashMap<String, Summary>,
    locals: HashMap<LocalId, Origins>,
    result: Origins,
    breaks: Vec<Origins>,
    /// What values written through raw pointers point to (they may be
    /// reachable from the result, e.g. `Box.new(value)`).
    stored: Origins,
}

pub fn summaries(ck: &Checker, funcs: &[Func]) -> HashMap<String, Summary> {
    let mut sums: HashMap<String, Summary> = funcs
        .iter()
        .map(|f| (f.name.clone(), Summary::new()))
        .collect();
    for _ in 0..16 {
        let mut changed = false;
        for f in funcs {
            if !ck.has_refs(&f.ret) && !contains_ptr(&f.ret) {
                continue;
            }
            let mut cx = OriginCx {
                ck,
                f,
                sums: &sums,
                locals: HashMap::new(),
                result: Origins::new(),
                breaks: Vec::new(),
                stored: Origins::new(),
            };
            // locals are flow-insensitive: iterate until their origins settle
            for _ in 0..4 {
                let tail = cx.expr(&f.body);
                cx.result.extend(tail);
            }
            let mut new: Summary = cx
                .result
                .iter()
                .chain(cx.stored.iter())
                .map(|&(i, lvl)| (i, lvl >= 2))
                .collect();
            // a by-value argument holding borrows may end up inside the result
            // (stored through a raw pointer, as `Box.new` does)
            for (i, &p) in f.params.iter().enumerate() {
                let t = &f.locals[p as usize].ty;
                if !matches!(t, Ty::Ref(..)) && ck.has_refs(t) {
                    new.insert((i, false));
                }
            }
            if sums.get(&f.name) != Some(&new) {
                let mut merged = sums.get(&f.name).cloned().unwrap_or_default();
                merged.extend(new);
                sums.insert(f.name.clone(), merged);
                changed = true;
            }
        }
        if !changed {
            return sums;
        }
    }
    // did not settle (deep recursion): assume results point into every argument
    for f in funcs {
        if ck.has_refs(&f.ret) {
            sums.insert(
                f.name.clone(),
                (0..f.params.len()).map(|i| (i, false)).collect(),
            );
        }
    }
    sums
}

impl OriginCx<'_> {
    fn param_index(&self, l: LocalId) -> Option<usize> {
        self.f.params.iter().position(|p| *p == l)
    }

    /// References stored in `mem` point to these locations.
    fn targets(&self, mem: &[Mem]) -> Origins {
        let mut out = Origins::new();
        for m in mem {
            match *m {
                Mem::Param(i, k) => {
                    out.insert((i, k + 1));
                }
                Mem::Frame(l) => out.extend(self.locals.get(&l).cloned().unwrap_or_default()),
            }
        }
        out
    }

    /// Raw pointers to owned memory (a `Vec`'s buffer, a `Box`'s contents)
    /// point into memory that belongs to their owner: same level.
    fn same_level(&self, mem: &[Mem]) -> Origins {
        let mut out = Origins::new();
        for m in mem {
            match *m {
                Mem::Param(i, k) => {
                    out.insert((i, k.max(1)));
                }
                Mem::Frame(l) => out.extend(self.locals.get(&l).cloned().unwrap_or_default()),
            }
        }
        out
    }

    /// Where a value of type `ty` read from `mem` can point.
    fn value_origins(&self, mem: &[Mem], ty: &Ty) -> Origins {
        let mut o = Origins::new();
        if self.ck.has_refs(ty) {
            o.extend(self.targets(mem));
        }
        if contains_ptr(ty) {
            o.extend(self.same_level(mem));
        }
        o
    }

    fn place_mem(&mut self, p: &Place) -> Vec<Mem> {
        match p {
            Place::Local(l) => match self.param_index(*l) {
                Some(i) => vec![Mem::Param(i, 0)],
                None => vec![Mem::Frame(*l)],
            },
            Place::Static(..) => Vec::new(),
            Place::Field(b, _) => self.place_mem(b),
            Place::Index(b, i) => {
                self.expr(i);
                self.place_mem(b)
            }
            Place::Slice(b, lo, hi) => {
                for e in [lo, hi].into_iter().flatten() {
                    self.expr(e);
                }
                self.place_mem(b)
            }
            Place::Deref(e) => match &e.kind {
                K::Use(inner, _) => {
                    let m = self.place_mem(inner);
                    let o = if matches!(e.ty, Ty::Ptr(_)) {
                        self.same_level(&m)
                    } else {
                        self.targets(&m)
                    };
                    o.into_iter().map(|(i, k)| Mem::Param(i, k)).collect()
                }
                _ => self
                    .expr(e)
                    .into_iter()
                    .map(|(i, k)| Mem::Param(i, k))
                    .collect(),
            },
        }
    }

    fn bind_pat(&mut self, pat: &Pat, mem: &[Mem]) {
        match pat {
            Pat::Bind(l, BindMode::Value) => {
                let t = self.targets(mem);
                self.locals.entry(*l).or_default().extend(t);
            }
            Pat::Bind(l, BindMode::Ref(_)) => {
                let v: Origins = mem
                    .iter()
                    .filter_map(|m| match *m {
                        Mem::Param(i, k) if k >= 1 => Some((i, k)),
                        _ => None,
                    })
                    .collect();
                self.locals.entry(*l).or_default().extend(v);
            }
            Pat::Tuple(ps) | Pat::Variant(_, ps) | Pat::Or(ps) => {
                for q in ps {
                    self.bind_pat(q, mem);
                }
            }
            Pat::Deref(inner) => {
                let deeper: Vec<Mem> = self
                    .targets(mem)
                    .into_iter()
                    .map(|(i, k)| Mem::Param(i, k))
                    .collect();
                self.bind_pat(inner, &deeper);
            }
            _ => {}
        }
    }

    fn expr(&mut self, e: &Expr) -> Origins {
        // raw pointers carry where they point too, so `&*(self.ptr + i)` is traced
        let refs = self.ck.has_refs(&e.ty) || contains_ptr(&e.ty);
        match &e.kind {
            K::Use(p, _) => {
                let m = self.place_mem(p);
                self.value_origins(&m, &e.ty)
            }
            K::Borrow(p, _) => self
                .place_mem(p)
                .into_iter()
                .filter_map(|m| match m {
                    Mem::Param(i, k) if k >= 1 => Some((i, k)),
                    _ => None,
                })
                .collect(),
            K::Call(name, args) => {
                let os: Vec<Origins> = args.iter().map(|a| self.expr(a)).collect();
                if !refs {
                    return Origins::new();
                }
                match self.sums.get(name) {
                    Some(sum) => {
                        let mut out = Origins::new();
                        for &(i, inner) in sum {
                            if let Some(o) = os.get(i) {
                                // level-2+ results point one level deeper than the argument
                                out.extend(
                                    o.iter()
                                        .map(|&(p, k)| if inner { (p, k + 1) } else { (p, k) }),
                                );
                            }
                        }
                        out
                    }
                    None => os.into_iter().flatten().collect(),
                }
            }
            K::CallPtr(f, args) => {
                self.expr(f);
                let os: Origins = args.iter().flat_map(|a| self.expr(a)).collect();
                if refs {
                    os
                } else {
                    Origins::new()
                }
            }
            K::Intrinsic(i, args) => {
                let os: Vec<Origins> = args.iter().map(|a| self.expr(a)).collect();
                match i {
                    // a slice/str built from a pointer points where the pointer does
                    xir::Intrinsic::MakeFat | xir::Intrinsic::DataPtr => {
                        os.into_iter().next().unwrap_or_default()
                    }
                    xir::Intrinsic::Rebind => os.into_iter().nth(1).unwrap_or_default(),
                    // a value read through a pointer: what that memory holds
                    xir::Intrinsic::PtrWrite | xir::Intrinsic::VolatileStore => {
                        if let Some(v) = os.get(1) {
                            self.stored.extend(v.iter().copied());
                        }
                        Origins::new()
                    }
                    xir::Intrinsic::PtrRead | xir::Intrinsic::VolatileLoad => {
                        let mem: Vec<Mem> = os
                            .into_iter()
                            .next()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(i, k)| Mem::Param(i, k))
                            .collect();
                        self.value_origins(&mem, &e.ty)
                    }
                    _ => Origins::new(),
                }
            }
            K::ArrayToSlice(a) | K::ArrayRepeat(a, _) => self.expr(a),
            K::Cast(a, _) => {
                let o = self.expr(a);
                if refs {
                    o
                } else {
                    Origins::new()
                }
            }
            K::Struct(xs) | K::Tuple(xs) | K::Array(xs) | K::Variant(_, xs) => {
                xs.iter().flat_map(|x| self.expr(x)).collect()
            }
            K::Unary(_, a) => {
                self.expr(a);
                Origins::new()
            }
            K::Binary(_, a, b) => {
                let o = self.expr(a);
                self.expr(b);
                // pointer arithmetic keeps the pointer's origin
                if matches!(e.ty, Ty::Ptr(_)) {
                    o
                } else {
                    Origins::new()
                }
            }
            K::Assign(p, v) => {
                let o = self.expr(v);
                if place_through_raw(p) {
                    self.stored.extend(o.iter().copied());
                }
                let mut cur = p;
                loop {
                    match cur {
                        Place::Local(l) => {
                            self.locals.entry(*l).or_default().extend(o);
                            break;
                        }
                        Place::Field(b, _) => cur = b,
                        _ => {
                            self.place_mem(cur);
                            break;
                        }
                    }
                }
                Origins::new()
            }
            K::CompoundAssign(_, p, v) => {
                self.expr(v);
                self.place_mem(p);
                Origins::new()
            }
            K::Block(b) => {
                for s in &b.stmts {
                    match s {
                        Stmt::Let(l, v) => {
                            let o = self.expr(v);
                            self.locals.entry(*l).or_default().extend(o);
                        }
                        Stmt::LetPat(pat, v) => {
                            let o = self.expr(v);
                            let mem: Vec<Mem> = o
                                .iter()
                                .map(|&(i, k)| Mem::Param(i, k.saturating_sub(1)))
                                .collect();
                            self.bind_pat(pat, &mem);
                        }
                        Stmt::Expr(x) => {
                            self.expr(x);
                        }
                    }
                }
                match &b.tail {
                    Some(t) => self.expr(t),
                    None => Origins::new(),
                }
            }
            K::If(c, t, els) => {
                self.expr(c);
                let mut o = self.expr(t);
                if let Some(x) = els {
                    o.extend(self.expr(x));
                }
                o
            }
            K::Loop(b, _) => {
                self.breaks.push(Origins::new());
                self.expr(b);
                self.breaks.pop().unwrap_or_default()
            }
            K::Break(_, v) => {
                if let Some(v) = v {
                    let o = self.expr(v);
                    if let Some(top) = self.breaks.last_mut() {
                        top.extend(o);
                    }
                }
                Origins::new()
            }
            K::Return(v) => {
                if let Some(v) = v {
                    let o = self.expr(v);
                    self.result.extend(o);
                }
                Origins::new()
            }
            K::Match(p, arms) => {
                let mem = self.place_mem(p);
                let mut out = Origins::new();
                for a in arms {
                    self.bind_pat(&a.pat, &mem);
                    if let Some(g) = &a.guard {
                        self.expr(g);
                    }
                    out.extend(self.expr(&a.body));
                }
                out
            }
            K::Is(p, _) | K::Drop(p) => {
                self.place_mem(p);
                Origins::new()
            }
            K::Int(_)
            | K::Float(_)
            | K::Bool(_)
            | K::Str(_)
            | K::Unit
            | K::Continue(_)
            | K::FnRef(_) => Origins::new(),
            K::Suspend(_, v) => {
                self.expr(v);
                Origins::new()
            }
        }
    }
}

fn contains_ptr(t: &Ty) -> bool {
    match t {
        Ty::Ptr(_) => true,
        Ty::Array(e, _) | Ty::Slice(e) | Ty::Ref(e, _) => contains_ptr(e),
        Ty::Tuple(ts) => ts.iter().any(contains_ptr),
        _ => false,
    }
}

/// Does the place go through a raw pointer dereference?
fn place_through_raw(p: &Place) -> bool {
    match p {
        Place::Deref(e) => {
            matches!(e.ty, Ty::Ptr(_))
                || matches!(&e.kind, K::Use(inner, _) if place_through_raw(inner))
        }
        Place::Field(b, _) | Place::Index(b, _) | Place::Slice(b, ..) => place_through_raw(b),
        _ => false,
    }
}

/// Functions that write through raw pointers, directly or through a call:
/// they can store an argument somewhere reachable from another argument
/// even through a shared reference (interior mutability: `Channel.send`).
/// Types whose fields a `&self` method changes through a raw pointer made
/// from a shared reference (`&self.data as *T`): interior mutability, as in
/// `Mutex` and `Atomic`.
pub fn interior_mut_adts(funcs: &[Func]) -> HashSet<crate::types::AdtId> {
    fn scan(f: &Func, e: &Expr, out: &mut HashSet<crate::types::AdtId>) {
        if let K::Cast(inner, Ty::Ptr(_)) = &e.kind {
            if let K::Borrow(p, _) = &inner.kind {
                let mut cur = p;
                while let Place::Field(b, _) = cur {
                    cur = b;
                }
                if let Place::Deref(r) = cur {
                    if let K::Use(Place::Local(l), _) = &r.kind {
                        if let Ty::Ref(t, false) = &f.locals[*l as usize].ty {
                            if let Ty::Adt(id, _) = &**t {
                                out.insert(*id);
                            }
                        }
                    }
                }
            }
        }
        crate::check::xir_children(e, &mut |c| scan(f, c, out));
    }
    let mut out = HashSet::new();
    for f in funcs {
        scan(f, &f.body, &mut out);
    }
    out
}

pub fn storing_fns(funcs: &[Func]) -> HashSet<String> {
    fn scan(e: &Expr, direct: &mut bool, calls: &mut Vec<String>) {
        match &e.kind {
            K::Intrinsic(
                xir::Intrinsic::PtrWrite
                | xir::Intrinsic::VolatileStore
                | xir::Intrinsic::AtomicStore,
                _,
            ) => *direct = true,
            K::Assign(p, _) if place_through_raw(p) => *direct = true,
            K::Call(name, _) => calls.push(name.clone()),
            _ => {}
        }
        crate::check::xir_children(e, &mut |c| scan(c, direct, calls));
    }
    let info: Vec<(String, bool, Vec<String>)> = funcs
        .iter()
        .map(|f| {
            let (mut direct, mut calls) = (false, Vec::new());
            scan(&f.body, &mut direct, &mut calls);
            (f.name.clone(), direct, calls)
        })
        .collect();
    let mut storing: HashSet<String> = info.iter().filter(|i| i.1).map(|i| i.0.clone()).collect();
    loop {
        let before = storing.len();
        for (name, _, calls) in &info {
            if !storing.contains(name) && calls.iter().any(|c| storing.contains(c)) {
                storing.insert(name.clone());
            }
        }
        if storing.len() == before {
            return storing;
        }
    }
}
