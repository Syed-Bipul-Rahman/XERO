//! Type checking and lowering of function bodies.

use std::collections::HashMap;

use super::{Checker, Def, Env, FnId, FnKey, FnOwner, ImplId, IntrinsicFn, ModId, TraitId};
use crate::ast::{self, BinOp, ExprKind as E, Ident, SelfKind, UnOp, Vis};
use crate::diag::{Diagnostic, Result, Span};
use crate::types::{match_template, AdtId, DynBase, DynTy, FloatTy, IntTy, Ty};
use crate::xir::{self, BindMode, ExprKind as K, LocalId, Pat, Place, UseKind};

const FUTURE_DROPPED: &str = "this future is dropped without running";
const FUTURE_DROPPED_HELP: &str =
    "futures do nothing until polled; `.await` it, or run it with `task.block_on`";

pub type X = xir::Expr;

/// Placeholder return type of an `-> impl Trait` function in signatures.
pub const OPAQUE_RET: Ty = Ty::Param(u32::MAX - 1);

pub struct LoopCx {
    pub id: u32,
    pub break_ty: Option<Ty>,
    pub allows_value: bool,
}

#[derive(Default)]
pub struct Scope {
    pub names: Vec<(String, LocalId)>,
    pub locals: Vec<LocalId>,
}

#[derive(Clone)]
pub struct AsyncCx {
    /// The `&mut Context` of the current `poll`.
    pub cx: LocalId,
    /// `Poll<T>` for the function's return type `T`.
    pub poll_ty: Ty,
    pub next_state: u32,
}

#[derive(Clone)]
pub enum IndexCall {
    /// `a[i]` through `Index`: the base type and the index value.
    Index(Ty, X),
    /// `&v[a..b]` through `as_slice`/`as_str`: the base type and the range.
    Slice(Ty),
}

pub struct FnCx<'a> {
    pub ck: &'a mut Checker,
    pub module: ModId,
    pub env: Env,
    pub locals: Vec<xir::Local>,
    pub scopes: Vec<Scope>,
    pub ret_ty: Ty,
    pub loops: Vec<LoopCx>,
    pub next_loop: u32,
    pub unsafe_depth: u32,
    /// Literal-typing retries: types chosen for literals that defaulted to
    /// `i32`/`f64` in an earlier attempt, keyed by the literal's span.
    pub overrides: HashMap<Span, Ty>,
    /// Locals whose type came from a defaulted literal, with that literal's key.
    pub defaulted: HashMap<LocalId, Span>,
    /// Types a closure argument's parameters get from generic arguments
    /// inferred from defaulted literals (`fold(0, |a, b| ...)`), with the
    /// literal: such a parameter can still retype the literal.
    pub literal_params: Vec<(Ty, Span)>,
    /// An instance of a generic function or a trait's default method:
    /// what is copied here may be moved in another instance.
    pub generic: bool,
    /// Untyped literals that took the default type (`i32`/`f64`).
    pub default_lits: std::collections::HashSet<Span>,
    /// First defaulted literal found to need a different type.
    pub pending: Option<(Span, Ty)>,
    /// Symbol of the function being checked (names its closures).
    pub fn_name: String,
    /// Inside a closure body: how captured variables are reached.
    pub captures: Option<super::closure::CaptureCx>,
    /// Captured variables (by field index) the closure body mutates.
    pub mut_captures: std::collections::BTreeSet<u32>,
    /// Closure functions created while checking; emitted with this function.
    pub pending_funcs: Vec<xir::Func>,
    /// Expected `fn(...)` shapes for arguments bounded by `Fn(...)`.
    pub arg_hints: Vec<Option<Ty>>,
    /// Expected result of the method call being resolved.
    pub method_expected: Option<Ty>,
    /// Calls made by `a[i]` on user types (`Index.index`) and by slicing a
    /// `Vec`/`String` (`as_slice`), by span: switched to `index_mut` /
    /// `as_mut_slice` when the place is used mutably.
    pub index_calls: HashMap<Span, IndexCall>,
    /// Variables bound by the first alternative of the `|` pattern being lowered.
    pub or_reuse: Option<Vec<(String, LocalId)>>,
    /// Inside an `async fn`: where `.await` gets its context and what `poll` returns.
    pub async_cx: Option<AsyncCx>,
    /// The context local of the async block just checked.
    pub async_block_cx: Option<LocalId>,
}

/// What a path-like expression (`a`, `a.b`, `Type.member`) refers to.
pub enum PathRes {
    Module(ModId),
    /// A type; `None` args means "generic, infer the arguments".
    Type(Ty),
    GenericAdt(AdtId),
    Def(Def, Vec<Ty>, Span),
    /// `Type.member`
    Member(Ty, Option<AdtId>, Ident, Vec<Ty>),
}

/// Receiver of a method call.
enum Recv {
    Place(Place, Ty),
    Value(X),
}

/// An expression statement that does nothing with its value: an operator's
/// result, a literal, a reference or a closure. After another statement,
/// the error explains that a line starting with an operator is a new one.
fn no_effect(e: &ast::Expr, after_stmt: bool) -> Option<Diagnostic> {
    let (what, op) = match &e.kind {
        E::Int(..) | E::Float(..) | E::Char(_) | E::Str(_) | E::Bool(_) => {
            ("this literal".to_string(), None)
        }
        E::Unary(op, _) => {
            let s = match op {
                UnOp::Neg => "-",
                UnOp::Not => "!",
            };
            (format!("the result of this `{s}`"), Some(s))
        }
        E::Ref(..) => ("this reference".to_string(), Some("&")),
        E::Deref(_) => ("the value of this `*`".to_string(), Some("*")),
        E::Binary(op, ..) if !matches!(op, BinOp::And | BinOp::Or) => {
            (format!("the result of this `{}`", op.symbol()), None)
        }
        E::Closure(c) if !c.is_async => (
            "this closure".to_string(),
            Some(if c.params.is_empty() { "||" } else { "|" }),
        ),
        _ => return None,
    };
    let d = Diagnostic::new(
        e.span,
        format!("{what} is never used, so this statement does nothing"),
    );
    Some(match op.filter(|_| after_stmt) {
        Some(op) => d.help(format!(
            "a line that starts with `{op}` is a new statement; to continue the previous line, end that line with the operator instead"
        )),
        None => d.help("use the value, or remove the statement"),
    })
}

/// Can a `have` trait object be used as a `want` one: the same trait,
/// promising at least as much (`dyn T + Send` is a `dyn T`)?
fn dyn_weakens(have: &DynTy, want: &DynTy) -> bool {
    have.base == want.base && (have.send || !want.send) && (have.sync || !want.sync)
}

pub fn x(kind: K, ty: Ty, span: Span) -> X {
    X { kind, ty, span }
}

/// Check a function. Untyped literals default to `i32`/`f64`; when such a
/// literal's variable later meets a different numeric type, the function is
/// re-checked with that type for the literal (bounded number of attempts).
pub fn check_fn(
    ck: &mut Checker,
    key: &FnKey,
    name: String,
) -> Result<(xir::Func, Vec<xir::Func>)> {
    let mut overrides = HashMap::new();
    for _ in 0..32 {
        match check_fn_once(ck, key, name.clone(), &overrides) {
            (Ok(f), _) => return Ok(f),
            (Err(d), Some((k, t))) if !overrides.contains_key(&k) => {
                let _ = d;
                overrides.insert(k, t);
            }
            (Err(d), _) => return Err(d),
        }
    }
    check_fn_once(ck, key, name, &overrides).0
}

fn check_fn_once(
    ck: &mut Checker,
    key: &FnKey,
    name: String,
    overrides: &HashMap<Span, Ty>,
) -> (Result<(xir::Func, Vec<xir::Func>)>, Option<(Span, Ty)>) {
    let mut pending = None;
    let r = check_fn_inner(ck, key, name, overrides, &mut pending);
    (r, pending)
}

fn check_fn_inner(
    ck: &mut Checker,
    key: &FnKey,
    name: String,
    overrides: &HashMap<Span, Ty>,
    pending_out: &mut Option<(Span, Ty)>,
) -> Result<(xir::Func, Vec<xir::Func>)> {
    let fdef = &ck.fns[key.fid as usize];
    let decl = fdef.decl.clone();
    let module = fdef.module;
    let owner = fdef.owner;
    let mut env = Env::default();
    let mut fn_targs = &key.targs[..];
    match owner {
        FnOwner::Free => {}
        FnOwner::Impl(iid) => {
            let im = &ck.impls[iid as usize];
            let n = im.generics.len();
            for (g, t) in im.generics.iter().zip(&key.targs[..n]) {
                env.names.insert(g.name.name.clone(), t.clone());
            }
            env.self_ty = Some(im.self_ty.subst(&key.targs[..n]));
            env.cur_trait = im.trait_id.map(|t| {
                (
                    t,
                    im.trait_args
                        .iter()
                        .map(|a| a.subst(&key.targs[..n]))
                        .collect(),
                )
            });
            fn_targs = &key.targs[n..];
        }
        FnOwner::Trait(tid) => {
            env.self_ty = key.self_ty.clone();
            let tg = &ck.traits[tid as usize].decl.generics.params;
            let n = tg.len().min(key.targs.len());
            for (g, t) in tg.iter().zip(&key.targs[..n]) {
                env.names.insert(g.name.name.clone(), t.clone());
            }
            env.cur_trait = Some((tid, key.targs[..n].to_vec()));
            fn_targs = &key.targs[n..];
        }
    }
    for (g, t) in decl.generics.params.iter().zip(fn_targs) {
        env.names.insert(g.name.name.clone(), t.clone());
    }
    let opaque_bounds = match &decl.ret {
        Some(ast::TypeExpr {
            kind: ast::TypeKind::Impl(bs),
            ..
        }) => Some(bs.clone()),
        _ => None,
    };
    let ret_ty = match &decl.ret {
        _ if opaque_bounds.is_some() => super::closure::UNKNOWN_RET,
        Some(t) => ck.resolve_type(t, module, &env)?,
        None => Ty::unit(),
    };
    let generic = !env.names.is_empty() || matches!(owner, FnOwner::Trait(_));
    let mut cx = FnCx {
        ck,
        module,
        env,
        generic,
        locals: Vec::new(),
        scopes: vec![Scope::default()],
        ret_ty: ret_ty.clone(),
        loops: Vec::new(),
        next_loop: 0,
        unsafe_depth: 0,
        overrides: overrides.clone(),
        defaulted: HashMap::new(),
        literal_params: Vec::new(),
        default_lits: Default::default(),
        pending: None,
        fn_name: name.clone(),
        captures: None,
        mut_captures: std::collections::BTreeSet::new(),
        pending_funcs: Vec::new(),
        arg_hints: Vec::new(),
        method_expected: None,
        index_calls: HashMap::new(),
        or_reuse: None,
        async_cx: None,
        async_block_cx: None,
    };
    if decl.is_unsafe {
        cx.unsafe_depth = 1;
    }
    let mut params = Vec::new();
    if let Some((kind, mutable, span)) = decl.self_param {
        let st = cx.env.self_ty.clone().unwrap();
        let ty = match kind {
            SelfKind::Value => st,
            SelfKind::Ref => Ty::reference(st, false),
            SelfKind::RefMut => Ty::reference(st, true),
        };
        let id = cx.new_local("self", ty, mutable, span, false);
        cx.declare("self", id);
        params.push(id);
    }
    for p in &decl.params {
        let ty = cx.ck.resolve_type(&p.ty, module, &cx.env)?;
        cx.check_sized(&ty, p.ty.span)?;
        let id = cx.new_local(&p.name.name, ty, p.mutable, p.name.span, false);
        cx.declare(&p.name.name, id);
        params.push(id);
    }
    if decl.is_export {
        for &p in &params {
            let t = cx.locals[p as usize].ty.clone();
            if !matches!(t, Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Ptr(_)) {
                return Err(Diagnostic::new(decl.span, "`export fn` parameters must be C-compatible (integers, floats, bool, raw pointers)"));
            }
        }
        if !matches!(ret_ty, Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Ptr(_)) && !ret_ty.is_unit()
        {
            return Err(Diagnostic::new(
                decl.span,
                "`export fn` must return a C-compatible type or nothing",
            ));
        }
    }
    let body_ast = decl.body.as_ref().unwrap();
    if decl.is_async {
        return check_async_body(cx, key, name, &decl, params, ret_ty, pending_out);
    }
    let (body, ret_ty) = if let Some(bounds) = &opaque_bounds {
        // `-> impl Trait`: the body's type is the return type. An `Fn(A) -> R`
        // bound types a returned closure's parameters.
        let mut hint = None;
        for b in bounds {
            if let ast::TypeKind::FnTrait(_, ps, r) = &b.kind {
                let env = cx.env.clone();
                let ps: Vec<Ty> = ps
                    .iter()
                    .map(|t| cx.ck.resolve_type(t, module, &env))
                    .collect::<Result<_>>()?;
                let r = match r {
                    Some(r) => cx.ck.resolve_type(r, module, &env)?,
                    None => Ty::unit(),
                };
                hint = Some(Ty::FnPtr(ps, Box::new(r)));
            }
        }
        let body = cx.block(body_ast, hint.as_ref());
        *pending_out = cx.pending.take();
        let body = body?;
        let t = body.ty.clone();
        for b in bounds {
            let env = cx.env.clone();
            if !cx.ck.bound_holds(b, module, &env, &t)? {
                let span = decl.ret.as_ref().unwrap().span;
                return Err(Diagnostic::new(
                    span,
                    format!(
                        "the returned value has type `{}`, which does not satisfy this bound",
                        cx.ck.ty_str(&t)
                    ),
                ));
            }
        }
        (body, t)
    } else {
        let body = cx.block(body_ast, Some(&ret_ty));
        let body = body.and_then(|b| {
            cx.coerce(b, &ret_ty, body_ast.span)
                .map_err(|d| return_type_note(d, &decl))
        });
        *pending_out = cx.pending.take();
        (body?, ret_ty)
    };
    let closures = std::mem::take(&mut cx.pending_funcs);
    Ok((
        xir::Func {
            name,
            params,
            ret: ret_ty,
            locals: cx.locals,
            body,
            export: decl.is_export,
            span: decl.span,
            async_frame: None,
            overflow_checks: cx.ck.overflow_checks && !cx.ck.modules[cx.module as usize].is_std,
        },
        closures,
    ))
}

/// A function's result has the wrong type: point at the declared return
/// type too (or say there is none).
fn return_type_note(d: Diagnostic, decl: &ast::FnDecl) -> Diagnostic {
    if !d.message.starts_with("mismatched types") || !d.notes.is_empty() {
        return d;
    }
    match &decl.ret {
        Some(r) => d.note(r.span, "expected because of the function's return type"),
        None => d.note(
            decl.name.span,
            "this function has no return type, so its body must not produce a value",
        ),
    }
}

/// The body of an `async fn` instance: checked like any function, then its
/// result is wrapped in `Poll.Ready`, as its frame's `poll` returns.
fn check_async_body(
    mut cx: FnCx,
    key: &FnKey,
    name: String,
    decl: &ast::FnDecl,
    params: Vec<LocalId>,
    ret_ty: Ty,
    pending_out: &mut Option<(Span, Ty)>,
) -> Result<(xir::Func, Vec<xir::Func>)> {
    let span = decl.span;
    let Some(poll_id) = cx.ck.prelude_adt("Poll") else {
        return Err(Diagnostic::new(
            span,
            "`async fn` needs the prelude type `Poll`",
        ));
    };
    let Some(ctx_id) = cx.ck.prelude_adt("Context") else {
        return Err(Diagnostic::new(
            span,
            "`async fn` needs the prelude type `Context`",
        ));
    };
    let poll_ty = Ty::Adt(poll_id, vec![ret_ty.clone()]);
    let param_tys: Vec<Ty> = params
        .iter()
        .map(|p| cx.locals[*p as usize].ty.clone())
        .collect();
    let frame = cx.ck.frame_for(key, &name, ret_ty.clone(), param_tys);
    let cx_ty = Ty::reference(Ty::Adt(ctx_id, Vec::new()), true);
    let cx_local = cx.new_local("cx#poll", cx_ty, false, span, true);
    cx.async_cx = Some(AsyncCx {
        cx: cx_local,
        poll_ty: poll_ty.clone(),
        next_state: 1,
    });
    cx.ret_ty = ret_ty.clone();
    let body_ast = decl.body.as_ref().unwrap();
    // what the future holds is known once the body is checked
    let was_busy = !cx.ck.frame_busy.insert(frame);
    let body = cx.block(body_ast, Some(&ret_ty));
    if !was_busy {
        cx.ck.frame_busy.remove(&frame);
    }
    let body = body.and_then(|b| {
        cx.coerce(b, &ret_ty, body_ast.span)
            .map_err(|d| return_type_note(d, decl))
    });
    *pending_out = cx.pending.take();
    let body = body?;
    let bs = body.span;
    let body = cx.ready(body, bs);
    // (operands that live across a suspension are spilled to locals in
    // `spill`, with those across early exits)
    let locals = cx.locals;
    let closures = std::mem::take(&mut cx.pending_funcs);
    let overflow_checks = cx.ck.overflow_checks && !cx.ck.modules[cx.module as usize].is_std;
    let f = xir::Func {
        name,
        params,
        ret: poll_ty,
        locals,
        body,
        export: false,
        span,
        async_frame: Some((frame, cx_local)),
        overflow_checks,
    };
    cx.ck.set_frame_held(frame, &f);
    Ok((f, closures))
}

impl<'a> FnCx<'a> {
    // ---------------------------------------------------------------- async

    /// `Poll.Ready(v)` of this `async fn`'s `Poll<T>`.
    fn ready(&self, v: X, span: Span) -> X {
        let poll_ty = self.async_cx.as_ref().unwrap().poll_ty.clone();
        let Ty::Adt(pid, _) = &poll_ty else {
            unreachable!()
        };
        let idx = self.ck.adts[*pid as usize].variant_index("Ready").unwrap();
        x(K::Variant(idx, vec![v]), poll_ty, span)
    }

    /// The value a `return` hands back: `v` itself, or `Poll.Ready(v)` in an
    /// `async fn` (whose frame's `poll` is what returns).
    fn returned(&self, v: X, span: Span) -> X {
        if self.async_cx.is_some() {
            self.ready(v, span)
        } else {
            v
        }
    }

    /// The `poll` function for a future of type `t`, and its output type.
    fn poll_fn_of(&mut self, t: &Ty, span: Span) -> Result<(String, Ty)> {
        if let Ty::Frame(id) = t {
            let f = &self.ck.frames[*id as usize];
            return Ok((f.name.clone(), f.output.clone()));
        }
        let Some(tid) = self.ck.prelude_trait("Future") else {
            return self.err(span, "`.await` needs the prelude trait `Future`");
        };
        let Some((iid, args)) = self.ck.find_trait_impl(t, tid) else {
            return self.err(span, format!("`{}` is not a future (it does not implement `Future`), so it cannot be awaited", self.ts(t)));
        };
        let Some(&fid) = self.ck.impls[iid as usize].methods.get("poll") else {
            return self.err(span, "`Future` implementation without `poll`");
        };
        let out = self
            .ck
            .project(t, Some((tid, Vec::new())), "Output", span)?;
        let name = self.ck.instance(FnKey {
            fid,
            targs: args,
            self_ty: None,
        });
        Ok((name, out))
    }

    /// `fut.await`:
    /// `{ let f = fut; loop { match poll(&mut f, cx) { Ready(v) => break v, Pending => suspend } } }`
    fn await_expr(&mut self, inner: &ast::Expr, span: Span) -> Result<X> {
        let Some(actx) = self.async_cx.clone() else {
            let d = Diagnostic::new(
                span,
                "`.await` is only allowed inside an `async fn` or an `async { }` block",
            );
            return Err(if self.captures.is_some() {
                d.help("a closure cannot wait; return an `async { ... }` block from it instead")
            } else {
                d.help("make this function an `async fn`, or run the future to completion with `task.block_on(...)` (from `std.task`)")
            });
        };
        let fut = self.expr(inner, None)?;
        let fty = fut.ty.clone();
        let (poll, out) = self.poll_fn_of(&fty, span)?;
        let state = actx.next_state;
        self.async_cx.as_mut().unwrap().next_state += 1;
        let Ty::Adt(pid, _) = &actx.poll_ty else {
            unreachable!()
        };
        let pid = *pid;
        let ready = self.ck.adts[pid as usize].variant_index("Ready").unwrap();
        let pending = self.ck.adts[pid as usize].variant_index("Pending").unwrap();
        let inner_poll = Ty::Adt(pid, vec![out.clone()]);
        let id = self.next_loop;
        self.next_loop += 1;
        self.push_scope();
        let f = self.synthetic("await", fty.clone(), span);
        let pl = self.synthetic("poll", inner_poll.clone(), span);
        let v = self.new_local("ready", out.clone(), false, span, true);
        let cx_ty = self.locals[actx.cx as usize].ty.clone();
        let Ty::Ref(ctx_inner, _) = cx_ty.clone() else {
            unreachable!()
        };
        let cx_use = x(
            K::Use(Place::Local(actx.cx), UseKind::Copy),
            cx_ty.clone(),
            span,
        );
        let cx_arg = x(
            K::Borrow(Place::Deref(Box::new(cx_use)), true),
            Ty::reference(*ctx_inner, true),
            span,
        );
        let call = x(
            K::Call(
                poll,
                vec![
                    x(
                        K::Borrow(Place::Local(f), true),
                        Ty::reference(fty.clone(), true),
                        span,
                    ),
                    cx_arg,
                ],
            ),
            inner_poll,
            span,
        );
        let pending_val = x(K::Variant(pending, Vec::new()), actx.poll_ty.clone(), span);
        let arms = vec![
            xir::Arm {
                pat: Pat::Variant(ready, vec![Pat::Bind(v, BindMode::Value)]),
                guard: None,
                body: x(
                    K::Break(
                        id,
                        Some(Box::new(x(
                            K::Use(Place::Local(v), UseKind::Move),
                            out.clone(),
                            span,
                        ))),
                    ),
                    Ty::Never,
                    span,
                ),
                span,
            },
            xir::Arm {
                pat: Pat::Variant(pending, Vec::new()),
                guard: None,
                body: x(K::Suspend(state, Box::new(pending_val)), Ty::unit(), span),
                span,
            },
        ];
        let body = x(
            K::Block(xir::Block {
                stmts: vec![xir::Stmt::Let(pl, call)],
                tail: Some(Box::new(x(
                    K::Match(Place::Local(pl), arms),
                    Ty::unit(),
                    span,
                ))),
                scope: vec![v],
            }),
            Ty::unit(),
            span,
        );
        let lp = x(K::Loop(Box::new(body), id), out.clone(), span);
        let scope = self.pop_scope();
        Ok(x(
            K::Block(xir::Block {
                stmts: vec![xir::Stmt::Let(f, fut)],
                tail: Some(Box::new(lp)),
                scope,
            }),
            out,
            span,
        ))
    }

    // ------------------------------------------------------------- helpers

    /// Struct `aid` has no field `name`: suggest a similar one, or list them.
    pub fn no_field(&self, span: Span, aid: super::AdtId, name: &str) -> Diagnostic {
        let a = &self.ck.adts[aid as usize];
        let d = Diagnostic::new(span, format!("struct `{}` has no field `{name}`", a.name));
        let fields = a.field_names();
        if let Some(f) = super::suggest::similar(name, fields.iter().map(|f| f.as_str())) {
            return d.help(format!("a field with a similar name exists: `{f}`"));
        }
        match fields.len() {
            0 => d.help(format!("`{}` has no fields", a.name)),
            1..=8 => d.help(format!(
                "the fields of `{}` are {}",
                a.name,
                fields
                    .iter()
                    .map(|f| format!("`{f}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            _ => d,
        }
    }

    /// No method `name` on `ty` (or on what it dereferences to, `tried`):
    /// suggest a similar method or field.
    fn no_method(&self, span: Span, ty: &Ty, tried: &[Ty], name: &str) -> Diagnostic {
        let d = Diagnostic::new(
            span,
            format!("no method named `{name}` found for type `{}`", self.ts(ty)),
        );
        // an extension method of a module that is not imported here
        let head = |t: &Ty| match t {
            Ty::Adt(id, _) => Ty::Adt(*id, Vec::new()),
            t => t.clone(),
        };
        let want = head(ty.deref_all());
        for (iid, im) in self.ck.impls.iter().enumerate() {
            if im.trait_id.is_none()
                && im.methods.contains_key(name)
                && head(&im.self_ty) == want
                && !self.ck.impl_visible(iid, self.module)
            {
                let path = &self.ck.modules[im.module as usize].path;
                return d.help(format!(
                    "`{name}` is an extension method from module `{path}`, which is not imported here: add `import {path}`"
                ));
            }
        }
        let mut names: Vec<String> = Vec::new();
        for t in std::iter::once(ty.deref_all()).chain(tried.iter().map(|t| t.deref_all())) {
            for m in self.ck.members_of(t) {
                if m.on_value && (m.public || self.ck.modules[self.module as usize].is_std) {
                    names.push(m.name);
                }
            }
        }
        // names other languages use
        const ALIASES: &[(&str, &str)] = &[
            ("length", "len"),
            ("lenght", "len"),
            ("size", "len"),
            ("count", "len"),
            ("append", "push"),
            ("add", "push"),
            ("push_back", "push"),
            ("pop_back", "pop"),
            ("toString", "to_string"),
            ("substr", "slice"),
            ("isEmpty", "is_empty"),
            ("empty", "is_empty"),
        ];
        let has = |n: &str| names.iter().any(|m| m == n);
        let alias = ALIASES
            .iter()
            .find(|(from, to)| *from == name && has(to))
            .map(|(_, to)| *to);
        match alias.or_else(|| super::suggest::similar(name, names.iter().map(|n| n.as_str()))) {
            Some(m) => d.help(format!("a method with a similar name exists: `{m}`")),
            None => d,
        }
    }

    /// `name` is not in scope: suggest a similar local or item, or an import.
    pub fn unknown_name(&self, span: Span, msg: String, name: &str) -> Diagnostic {
        let locals: Vec<&str> = self
            .scopes
            .iter()
            .flat_map(|s| s.names.iter().map(|(n, _)| n.as_str()))
            .collect();
        let d = Diagnostic::new(span, msg);
        match self
            .ck
            .unknown_name_help(name, super::suggest::StdKind::Value, &locals, self.module)
        {
            Some(h) => d.help(h),
            None => d,
        }
    }

    /// "cannot infer generic argument #N": name the parameter and say how to
    /// give it.
    fn explain_infer(&self, d: Diagnostic, fid: FnId, n_impl: usize) -> Diagnostic {
        let Some(i) = d
            .message
            .strip_prefix("cannot infer generic argument #")
            .and_then(|r| r.split(' ').next())
            .and_then(|n| n.parse::<usize>().ok())
            .map(|n| n - 1)
        else {
            return d;
        };
        let f = &self.ck.fns[fid as usize];
        let fname = &f.decl.name.name;
        if i < n_impl {
            let super::FnOwner::Impl(iid) = f.owner else {
                return d;
            };
            let im = &self.ck.impls[iid as usize];
            let Some(g) = im.generics.get(i) else {
                return d;
            };
            let tname = match &im.self_ty {
                Ty::Adt(id, _) => self.ck.adts[*id as usize].name.clone(),
                t => self.ts(t),
            };
            Diagnostic::new(
                d.span,
                format!("cannot infer the type `{}` of `{tname}` in this call to `{fname}`", g.name.name),
            )
            .help(format!(
                "say which type it is, in the call (`{tname}<i32>.{fname}(...)`) or on the variable it goes to (`let x: {tname}<i32> = ...`)"
            ))
        } else {
            let Some(g) = f.decl.generics.params.get(i - n_impl) else {
                return d;
            };
            Diagnostic::new(
                d.span,
                format!("cannot infer the type `{}` in this call to `{fname}`", g.name.name),
            )
            .help(format!(
                "say which type it is, in the call (`{fname}<i32>(...)`) or on the variable it goes to"
            ))
        }
    }

    fn is_string(&self, t: &Ty) -> bool {
        matches!(t.deref_all(), Ty::Adt(id, _) if self.ck.adts[*id as usize].name == "String")
    }

    /// `s == "a"` with `s: String`: compare as `&str`.
    fn string_compare_help(
        &self,
        d: Diagnostic,
        is_string: bool,
        op: BinOp,
        a: &ast::Expr,
        b: &ast::Expr,
    ) -> Diagnostic {
        if !is_string || !d.message.starts_with("mismatched types") || !d.message.contains("str`") {
            return d;
        }
        let mut d = d;
        d.helps.clear();
        match (self.ck.snippet(a.span), self.ck.snippet(b.span)) {
            (Some(ac), Some(bc)) => d.help(format!(
                "compare the text as a `&str`: `{ac}.as_str() {} {bc}`",
                op.symbol()
            )),
            _ => d.help("compare the text as a `&str`, with `.as_str()`"),
        }
    }

    /// `r == 1` with `r: &i32`: suggest dereferencing the reference side.
    fn deref_operand_help(&self, d: Diagnostic, op: BinOp, l: &X, r: &X) -> Diagnostic {
        let (lc, rc) = match (self.ck.snippet(l.span), self.ck.snippet(r.span)) {
            (Some(a), Some(b)) => (a, b),
            _ => return d,
        };
        let sym = op.symbol();
        match (&l.ty, &r.ty) {
            (Ty::Ref(a, _), b) if **a == *b => {
                d.help(format!("dereference the reference: `*{lc} {sym} {rc}`"))
            }
            (a, Ty::Ref(b, _)) if *a == **b => {
                d.help(format!("dereference the reference: `{lc} {sym} *{rc}`"))
            }
            _ => d,
        }
    }

    /// `function `f` takes 2 arguments, but 1 was given`
    pub fn arg_count_msg(what: &str, want: usize, got: usize) -> String {
        format!(
            "{what} takes {want} argument{}, but {got} {} given",
            if want == 1 { "" } else { "s" },
            if got == 1 { "was" } else { "were" }
        )
    }

    pub fn err<T>(&self, span: Span, msg: impl Into<String>) -> Result<T> {
        Err(Diagnostic::new(span, msg))
    }

    pub fn ts(&self, t: &Ty) -> String {
        self.ck.ty_str(t)
    }

    pub fn new_local(
        &mut self,
        name: &str,
        ty: Ty,
        mutable: bool,
        span: Span,
        synthetic: bool,
    ) -> LocalId {
        if !synthetic {
            self.ck.record_local(name, span, &ty);
        }
        self.locals.push(xir::Local {
            name: name.to_string(),
            ty,
            mutable,
            span,
            synthetic,
        });
        (self.locals.len() - 1) as LocalId
    }

    pub fn declare(&mut self, name: &str, id: LocalId) {
        let s = self.scopes.last_mut().unwrap();
        s.names.push((name.to_string(), id));
        s.locals.push(id);
    }

    /// A compiler temporary owned by the innermost block.
    pub fn synthetic(&mut self, name: &str, ty: Ty, span: Span) -> LocalId {
        let id = self.new_local(name, ty, true, span, true);
        self.scopes.last_mut().unwrap().locals.push(id);
        id
    }

    pub fn lookup_local(&self, name: &str) -> Option<LocalId> {
        for s in self.scopes.iter().rev() {
            if let Some((_, id)) = s.names.iter().rev().find(|(n, _)| n == name) {
                return Some(*id);
            }
        }
        None
    }

    pub fn check_sized(&self, ty: &Ty, span: Span) -> Result<()> {
        if ty.is_unsized() {
            return self.err(
                span,
                format!(
                    "`{}` has no statically known size; use a reference like `&{}`",
                    self.ts(ty),
                    self.ts(ty)
                ),
            );
        }
        Ok(())
    }

    pub fn in_unsafe(&self) -> bool {
        self.unsafe_depth > 0
    }

    fn require_unsafe(&self, span: Span, what: &str) -> Result<()> {
        if !self.in_unsafe() {
            return self.err(
                span,
                format!("{what} is unsafe and requires an `unsafe {{ ... }}` block"),
            );
        }
        Ok(())
    }

    pub fn use_place(&self, p: Place, ty: Ty, span: Span) -> X {
        let kind = if self.ck.is_copy(&ty) {
            UseKind::Copy
        } else {
            UseKind::Move
        };
        x(K::Use(p, kind), ty, span)
    }

    /// Materialize an rvalue into a synthetic local and return a place for it.
    pub fn materialize(&mut self, v: X) -> Place {
        let span = v.span;
        let ty = v.ty.clone();
        let tmp = self.synthetic("tmp", ty.clone(), span);
        let block = xir::Block {
            stmts: vec![xir::Stmt::Let(tmp, v)],
            tail: Some(Box::new(x(
                K::Borrow(Place::Local(tmp), true),
                Ty::reference(ty.clone(), true),
                span,
            ))),
            scope: Vec::new(),
        };
        Place::Deref(Box::new(x(K::Block(block), Ty::reference(ty, true), span)))
    }

    /// Borrow an rvalue: the temporary lives until the end of the enclosing block.
    fn borrow_value(&mut self, v: X, mutable: bool) -> X {
        let span = v.span;
        let ty = v.ty.clone();
        let tmp = self.synthetic("tmp", ty.clone(), span);
        let block = xir::Block {
            stmts: vec![xir::Stmt::Let(tmp, v)],
            tail: Some(Box::new(x(
                K::Borrow(Place::Local(tmp), mutable),
                Ty::reference(ty.clone(), mutable),
                span,
            ))),
            scope: Vec::new(),
        };
        x(K::Block(block), Ty::reference(ty, mutable), span)
    }

    fn deref_place(&self, p: Place, ty: &Ty, span: Span) -> (Place, Ty) {
        match ty {
            Ty::Ref(inner, _) => (
                Place::Deref(Box::new(x(K::Use(p, UseKind::Copy), ty.clone(), span))),
                (**inner).clone(),
            ),
            _ => (p, ty.clone()),
        }
    }

    /// Follow references until reaching a non-reference type.
    pub fn autoderef(&self, mut p: Place, mut ty: Ty, span: Span) -> (Place, Ty) {
        while let Ty::Ref(..) = ty {
            let (np, nt) = self.deref_place(p, &ty, span);
            p = np;
            ty = nt;
        }
        (p, ty)
    }

    // ------------------------------------------------- literal type inference

    /// If `v`'s type comes from a defaulted literal, that literal's key.
    fn defaulted_expr(&self, v: &X) -> Option<Span> {
        match &v.kind {
            K::Use(Place::Local(l), _) => self.defaulted.get(l).copied(),
            K::Use(p @ Place::Index(..), _) => self.place_default_key(p),
            K::Use(p, _) if self.captures.is_some() => self.capture_key(p),
            K::Binary(op, a, b) if !op.is_comparison() && !matches!(op, BinOp::And | BinOp::Or) => {
                self.defaulted_expr(a).or_else(|| self.defaulted_expr(b))
            }
            K::Unary(UnOp::Neg, a) => self.defaulted_expr(a),
            K::Int(_) | K::Float(_) if self.default_lits.contains(&v.span) => Some(v.span),
            K::Borrow(Place::Local(l), _) => self.defaulted.get(l).copied(),
            // `&(expr)` of an rvalue: `{ let tmp = expr; &tmp }`
            K::Block(b) => match (&b.stmts[..], b.tail.as_deref()) {
                (
                    [xir::Stmt::Let(t, inner)],
                    Some(X {
                        kind: K::Borrow(Place::Local(l), _),
                        ..
                    }),
                ) if t == l => self.defaulted_expr(inner),
                // a block (a function body) ending in such a value
                (_, Some(t)) => self.defaulted_expr(t),
                _ => None,
            },
            _ => None,
        }
    }

    /// The literal key of a variable (or an element of an array variable,
    /// or a captured variable) typed by a defaulted literal.
    fn place_default_key(&self, p: &Place) -> Option<Span> {
        let root = match p {
            Place::Index(b, _) => &**b,
            p => p,
        };
        match root {
            Place::Local(l) => self.defaulted.get(l).copied(),
            other if self.captures.is_some() => self.capture_key(other),
            _ => None,
        }
    }

    /// Remember that the literal `key` should have had type `want`.
    fn want_literal_type(&mut self, key: Span, have: &Ty, want: &Ty) {
        // `&[1, 2]` / `[1, 2]` for `&[i64]` / `[i64; 2]`: the elements
        fn elem(t: &Ty) -> &Ty {
            match t {
                Ty::Ref(t, _) | Ty::Array(t, _) | Ty::Slice(t) => elem(t),
                t => t,
            }
        }
        let (have, want) = match (have, want) {
            (Ty::Ref(..) | Ty::Array(..), Ty::Ref(..) | Ty::Array(..) | Ty::Slice(..)) => {
                (elem(have), elem(want))
            }
            _ => (have, want),
        };
        let numeric = |t: &Ty| t.is_int() || t.is_float();
        if self.pending.is_none()
            && numeric(have)
            && numeric(want)
            && have != want
            && !self.overrides.contains_key(&key)
        {
            self.pending = Some((key, want.clone()));
        }
    }

    // ------------------------------------------------------------ coercion

    pub fn coerce(&mut self, v: X, expected: &Ty, span: Span) -> Result<X> {
        if v.ty != *expected {
            if let Some(k) = self.defaulted_expr(&v) {
                let have = v.ty.clone();
                self.want_literal_type(k, &have, expected);
            }
        }
        if let Some(fp) = self.closure_to_fn_ptr(&v, expected) {
            return Ok(fp);
        }
        if v.ty == *expected || v.ty.is_never() {
            if v.ty.is_never() && !expected.is_never() {
                let mut v = v;
                v.ty = expected.clone();
                return Ok(v);
            }
            return Ok(v);
        }
        // &String -> &str, &Vec<T> -> &[T], &Box<T> -> &T (through `Deref`)
        if let (Ty::Ref(a, m1), Ty::Ref(b, m2)) = (v.ty.clone(), expected.clone()) {
            if (m1 || !m2) && !matches!(*b, Ty::Dyn(_)) && a != b {
                if let Some(target) = self.deref_target(&a, span) {
                    if target == *b {
                        let v = if m1 && !m2 { self.weaken(v) } else { v };
                        let (tname, m) = if m2 {
                            ("DerefMut", "deref_mut")
                        } else {
                            ("Deref", "deref")
                        };
                        if let Some(tid) = self.prelude_trait(tname) {
                            if !m2 || !self.ck.trait_impls_for(&a, tid).is_empty() {
                                return self.call_operator_with(
                                    tid,
                                    tname,
                                    m,
                                    "deref",
                                    &a,
                                    None,
                                    vec![v],
                                    span,
                                );
                            }
                        }
                        return self.err(
                            span,
                            format!(
                                "mismatched types: expected `{}`, found `{}`",
                                self.ts(expected),
                                self.ts(&Ty::Ref(a, m1))
                            ),
                        );
                    }
                }
            }
        }
        match (&v.ty, expected) {
            // &[T; N] -> &[T]
            (Ty::Ref(a, m1), Ty::Ref(b, m2)) if (*m1 || !*m2) => {
                if let (Ty::Array(e1, _), Ty::Slice(e2)) = (&**a, &**b) {
                    if e1 == e2 {
                        let vs = v.span;
                        let ty = expected.clone();
                        let v = if *m1 && !*m2 { self.weaken(v) } else { v };
                        return Ok(x(K::ArrayToSlice(Box::new(v)), ty, vs));
                    }
                }
                // &mut T -> &T
                if a == b && *m1 && !*m2 {
                    return Ok(self.weaken(v));
                }
                // &S -> &dyn Trait
                if let Ty::Dyn(d) = &**b {
                    if !a.is_unsized() {
                        let (s, d, m2) = ((**a).clone(), (**d).clone(), *m2);
                        let v = if *m1 && !m2 { self.weaken(v) } else { v };
                        return self.to_dyn(v, &s, &d, expected.clone(), span);
                    }
                    // &dyn T + Send -> &dyn T
                    if let Ty::Dyn(have) = &**a {
                        if dyn_weakens(have, d) {
                            let v = if *m1 && !*m2 { self.weaken(v) } else { v };
                            return Ok(X {
                                ty: expected.clone(),
                                ..v
                            });
                        }
                    }
                }
            }
            // Box<S> -> Box<dyn Trait>
            (Ty::Adt(i1, a1), Ty::Adt(i2, a2))
                if i1 == i2
                    && a1.len() == 1
                    && matches!(a2.first(), Some(Ty::Dyn(_)))
                    && self.ck.adts[*i1 as usize].name == "Box" =>
            {
                let Ty::Dyn(d) = &a2[0] else { unreachable!() };
                let d = (**d).clone();
                let s = a1[0].clone();
                // Box<dyn T + Send> -> Box<dyn T>
                if let Ty::Dyn(have) = &s {
                    if dyn_weakens(have, &d) {
                        return Ok(X {
                            ty: expected.clone(),
                            ..v
                        });
                    }
                }
                if !s.is_unsized() {
                    let vt = self.dyn_vtable(&s, &d, expected, span)?;
                    let vs = v.span;
                    return Ok(x(
                        K::Intrinsic(xir::Intrinsic::UnsizeBox(vt), vec![v]),
                        expected.clone(),
                        vs,
                    ));
                }
            }
            _ => {}
        }
        if expected.is_unit() && matches!(v.ty, Ty::Frame(_)) {
            // at the future itself, not at a block that ends with it (such
            // as the function body)
            let mut at = &v;
            while let K::Block(b) = &at.kind {
                match &b.tail {
                    Some(t) => at = t,
                    None => break,
                }
            }
            return Err(Diagnostic::new(at.span, FUTURE_DROPPED).help(FUTURE_DROPPED_HELP));
        }
        if expected.is_unit() {
            // value in statement context: evaluate and discard
            let vs = v.span;
            let block = xir::Block {
                stmts: vec![xir::Stmt::Expr(v)],
                tail: None,
                scope: Vec::new(),
            };
            return Ok(x(K::Block(block), Ty::unit(), vs));
        }
        if let (Ty::Closure(_), Ty::FnPtr(..)) = (&v.ty, expected) {
            return self.err(span, format!("this closure captures variables, so it cannot be used as the plain function pointer `{}`; take a generic `F: Fn(...)` instead", self.ts(expected)));
        }
        Err(self.mismatch(expected, &v, span))
    }

    /// `mismatched types: expected .., found ..`, at the expression that has
    /// the wrong type (a block's last expression), with a suggested fix.
    fn mismatch(&self, expected: &Ty, v: &X, span: Span) -> Diagnostic {
        let mut at = v;
        while let K::Block(b) = &at.kind {
            match &b.tail {
                Some(t) => at = t,
                None => break,
            }
        }
        let span = if std::ptr::eq(at, v) { span } else { at.span };
        let found = &at.ty;
        let d = Diagnostic::new(
            span,
            format!(
                "mismatched types: expected `{}`, found `{}`",
                self.ts(expected),
                self.ts(found)
            ),
        );
        let code = self.ck.snippet(span);
        let quote = |f: &dyn Fn(&str) -> String, general: &str| match code {
            Some(c) => format!("{general}: `{}`", f(c)),
            None => general.to_string(),
        };
        let paren = |c: &str| {
            if c.chars()
                .all(|ch| ch.is_alphanumeric() || "_.()".contains(ch))
            {
                c.to_string()
            } else {
                format!("({c})")
            }
        };
        let is_string =
            |t: &Ty| matches!(t, Ty::Adt(id, _) if self.ck.adts[*id as usize].name == "String");
        let adt_named = |t: &Ty, n: &str| match t {
            Ty::Adt(id, args) if self.ck.adts[*id as usize].name == n => Some(args.clone()),
            _ => None,
        };
        let help = match (found, expected) {
            (f, _) if f.is_unit() && matches!(&at.kind, K::Block(b) if b.tail.is_none()) => {
                Some(format!(
                    "the block has no value at its end; end it with an expression of type `{}`",
                    self.ts(expected)
                ))
            }
            (f, want) if adt_named(f, "Option").is_some_and(|a| a.first() == Some(want)) => {
                Some(
                    "it may be `None`: handle that with `match`, or use `.unwrap_or(default)`, or `.unwrap()` (which panics on `None`)"
                        .to_string(),
                )
            }
            (f, want) if adt_named(f, "Result").is_some_and(|a| a.first() == Some(want)) => {
                Some(quote(
                    &|c| format!("try {c}"),
                    "it may be an error: pass the error on to the caller with `try`, or handle it with `match` or `.unwrap()`",
                ))
            }
            (Ty::Ref(a, false), Ty::Ref(b, true)) if a == b => Some(quote(
                &|c| match c.strip_prefix('&') {
                    Some(rest) => format!("&mut {}", rest.trim_start()),
                    None => format!("&mut *{c}"),
                },
                "a mutable reference is needed; borrow with `&mut` (the borrowed variable must be `let mut`)",
            )),
            (have, want) if adt_named(want, "Option").is_some_and(|a| a.first() == Some(have)) => {
                Some(quote(&|c| format!("Some({c})"), "wrap it in `Some`"))
            }
            (have, want) if adt_named(want, "Result").is_some_and(|a| a.first() == Some(have)) => {
                Some(quote(&|c| format!("Ok({c})"), "wrap it in `Ok`"))
            }
            (Ty::Frame(id), want) if self.ck.frames[*id as usize].output == *want => Some(quote(
                &|c| format!("{}.await", paren(c)),
                "this is a future, which does nothing until it is awaited; add `.await` to get its result",
            )),
            (Ty::Ref(s, false), want) if **s == Ty::Str && is_string(want) => Some(quote(
                &|c| format!("String.from({c})"),
                "make an owned `String` from it",
            )),
            (have, Ty::Ref(want, m)) if **want == *have || (**want == Ty::Str && is_string(have)) => {
                let amp = if *m { "&mut " } else { "&" };
                Some(quote(&|c| format!("{amp}{c}"), "borrow it instead"))
            }
            (Ty::Ref(have, _), want) if **have == *want && self.ck.is_copy(want) => {
                Some(quote(&|c| format!("*{c}"), "copy the value out of the reference"))
            }
            (Ty::Ref(have, _), want) if **have == *want => Some(quote(
                &|c| format!("{}.clone()", paren(c)),
                "clone the value it refers to, if its type implements `Clone`",
            )),
            (Ty::Int(_) | Ty::Float(_), Ty::Int(_) | Ty::Float(_)) => {
                let t = self.ts(expected);
                Some(quote(
                    &|c| format!("{} as {t}", paren(c)),
                    "convert it with `as`",
                ))
            }
            (Ty::Int(_), Ty::Bool) => Some(quote(
                &|c| format!("{c} != 0"),
                "there are no implicit conversions to `bool`; compare instead",
            )),
            _ => None,
        };
        match help {
            Some(h) => d.help(h),
            None => d,
        }
    }

    /// The vtable that makes an `S` a `d` (checking that it can be one):
    /// the trait's, or for `dyn Fn(A) -> R`, the closure's call shim.
    fn dyn_vtable(&mut self, s: &Ty, d: &DynTy, target: &Ty, span: Span) -> Result<String> {
        for (want, send, tr) in [(d.send, true, "Send"), (d.sync, false, "Sync")] {
            if want && !self.ck.auto_trait(s, send) {
                let why = self.ck.auto_why(s, send);
                let what = match s {
                    Ty::Closure(_) => "this closure".to_string(),
                    _ => format!("`{}`", self.ts(s)),
                };
                let (why, help) = match why.find("; if `") {
                    Some(i) => (why[..i].to_string(), Some(why[i + 2..].to_string())),
                    None => (why, None),
                };
                let d = Diagnostic::new(
                    span,
                    format!(
                        "{what} is not `{tr}`, so it cannot become `{}`: {why}",
                        self.ts(target)
                    ),
                );
                return Err(match help {
                    Some(h) => d.help(h),
                    None => d,
                });
            }
        }
        match &d.base {
            DynBase::Trait(tid) => {
                let tid = *tid;
                if !self.ck.implements(s, tid) {
                    return self.err(
                        span,
                        format!(
                            "`{}` does not implement `{}`, so it cannot become `{}`",
                            self.ts(s),
                            self.ck.traits[tid as usize].name,
                            self.ts(target)
                        ),
                    );
                }
                self.ck.vtable(s, tid, span)
            }
            DynBase::Fn(kind, ps, r) => {
                let (kind, ps, r) = (*kind, ps.clone(), r.clone());
                let names = ["Fn", "FnMut", "FnOnce"];
                let Ty::Closure(cid) = s else {
                    return self.err(
                        span,
                        format!(
                            "only a closure can become `{}`, not `{}`",
                            self.ts(target),
                            self.ts(s)
                        ),
                    );
                };
                let c = self.ck.closures[*cid as usize].clone();
                if c.params != ps || c.ret != r {
                    let sig = Ty::FnPtr(c.params.clone(), Box::new(c.ret.clone()));
                    return self.err(
                        span,
                        format!(
                            "this closure has the signature `{}`, so it cannot become `{}`",
                            self.ts(&sig),
                            self.ts(target)
                        ),
                    );
                }
                if c.kind > kind {
                    let why = if c.kind == 2 {
                        "moves out of what it captures, so it can only be called once"
                    } else {
                        "changes what it captures"
                    };
                    return self.err(
                        span,
                        format!(
                            "this closure {why} (it is `{}`), so it cannot become `{}`",
                            names[c.kind as usize],
                            self.ts(target)
                        ),
                    );
                }
                Ok(self.ck.closure_vtable(*cid, kind, span))
            }
        }
    }

    /// `&S` (or `&mut S`) as `&dyn T`: the pointer plus `S`'s vtable.
    fn to_dyn(&mut self, v: X, s: &Ty, d: &DynTy, target: Ty, span: Span) -> Result<X> {
        let vt = self.dyn_vtable(s, d, &target, span)?;
        let vs = v.span;
        let meta = x(
            K::Intrinsic(xir::Intrinsic::Vtable(vt), Vec::new()),
            Ty::Int(IntTy::Usize),
            vs,
        );
        Ok(x(
            K::Intrinsic(xir::Intrinsic::MakeFat, vec![v, meta]),
            target,
            vs,
        ))
    }

    /// `obj.method(args)` on `&dyn T` / `&mut dyn T`: a call through the vtable.
    #[allow(clippy::too_many_arguments)]
    fn dyn_call(
        &mut self,
        recv: X,
        tid: TraitId,
        name: &Ident,
        args: &[ast::Expr],
        span: Span,
    ) -> Result<X> {
        let methods = self.ck.dyn_methods(tid);
        let Some(slot) = methods.iter().position(|(_, m)| m.name.name == name.name) else {
            return self.err(
                name.span,
                format!(
                    "no method named `{}` in trait `{}`",
                    name.name, self.ck.traits[tid as usize].name
                ),
            );
        };
        let (mt, m) = methods[slot].clone();
        self.ck.record_ref(name.span, m.name.span);
        let want_mut = m.self_param.map(|s| s.0) == Some(SelfKind::RefMut);
        let Ty::Ref(_, is_mut) = recv.ty.clone() else {
            unreachable!()
        };
        if want_mut && !is_mut {
            return self.err(
                name.span,
                format!(
                    "method `{}` takes `&mut self`; it needs a `&mut dyn {}`",
                    name.name, self.ck.traits[tid as usize].name
                ),
            );
        }
        // parameter types, with `Self` unknown (object-safe methods never mention it)
        let tmodule = self.ck.traits[mt as usize].module;
        let env = Env::default();
        let mut ps = Vec::new();
        for p in &m.params {
            ps.push(self.ck.resolve_type(&p.ty, tmodule, &env)?);
        }
        let ret = match &m.ret {
            Some(t) => self.ck.resolve_type(t, tmodule, &env)?,
            None => Ty::unit(),
        };
        if ps.len() != args.len() {
            return self.err(
                span,
                Self::arg_count_msg(&format!("method `{}`", name.name), ps.len(), args.len()),
            );
        }
        // the receiver, evaluated once
        let rs = recv.span;
        let rty = recv.ty.clone();
        let tmp = self.synthetic("dyn", rty.clone(), rs);
        let use_r = x(K::Use(Place::Local(tmp), UseKind::Copy), rty.clone(), rs);
        let use_r = if is_mut {
            // reborrow, so the `&mut dyn` local is not moved
            let Ty::Ref(inner, _) = rty.clone() else {
                unreachable!()
            };
            x(
                K::Borrow(Place::Deref(Box::new(use_r)), want_mut),
                Ty::reference(*inner, want_mut),
                rs,
            )
        } else {
            use_r
        };
        let self_ptr = Ty::reference(Ty::unit(), want_mut);
        let data = x(
            K::Intrinsic(xir::Intrinsic::DataPtr, vec![use_r.clone()]),
            self_ptr.clone(),
            rs,
        );
        let mut fps = vec![self_ptr];
        fps.extend(ps.iter().cloned());
        let fty = Ty::FnPtr(fps, Box::new(ret.clone()));
        let f = x(
            K::Intrinsic(xir::Intrinsic::DynMethod(slot as u32), vec![use_r]),
            fty,
            rs,
        );
        let mut xs = vec![data];
        for (a, t) in args.iter().zip(&ps) {
            xs.push(self.expr_as(a, t)?);
        }
        let call = x(K::CallPtr(Box::new(f), xs), ret.clone(), span);
        Ok(x(
            K::Block(xir::Block {
                stmts: vec![xir::Stmt::Let(tmp, recv)],
                tail: Some(Box::new(call)),
                scope: vec![tmp],
            }),
            ret,
            span,
        ))
    }

    /// `&mut T` -> `&T` (a shared reborrow).
    fn weaken(&mut self, v: X) -> X {
        let span = v.span;
        let Ty::Ref(inner, _) = v.ty.clone() else {
            return v;
        };
        let p = Place::Deref(Box::new(v));
        x(K::Borrow(p, false), Ty::Ref(inner, false), span)
    }

    /// `expr_as` for a value stored into `place`: if the place is a variable
    /// typed by a defaulted literal, a differently typed value retypes it.
    fn expr_as_into(&mut self, place: &Place, e: &ast::Expr, expected: &Ty) -> Result<X> {
        // `arr[i] = v` where `arr` came from a literal array: retype its elements
        {
            if let Some(k) = self.place_default_key(place) {
                let v = self.expr(e, Some(expected))?;
                if v.ty != *expected && !v.ty.is_never() {
                    let found = v.ty.clone();
                    self.want_literal_type(k, expected, &found);
                }
                return self.coerce(v, expected, e.span);
            }
        }
        self.expr_as(e, expected)
    }

    pub fn expr_as(&mut self, e: &ast::Expr, expected: &Ty) -> Result<X> {
        let v = self.expr(e, Some(expected))?;
        self.coerce(v, expected, e.span)
    }

    // -------------------------------------------------------------- blocks

    pub fn push_scope(&mut self) {
        self.scopes.push(Scope::default());
    }

    pub fn pop_scope(&mut self) -> Vec<LocalId> {
        self.scopes.pop().unwrap().locals
    }

    pub fn block(&mut self, b: &ast::Block, expected: Option<&Ty>) -> Result<X> {
        self.push_scope();
        let r = self.block_inner(b, expected);
        let scope = self.pop_scope();
        let (stmts, tail) = r?;
        let ty = match &tail {
            Some(t) => t.ty.clone(),
            None => {
                if stmts.iter().any(|s| {
                    matches!(s, xir::Stmt::Expr(e) if e.ty.is_never())
                        || matches!(s, xir::Stmt::Let(_, e) if e.ty.is_never())
                }) {
                    Ty::Never
                } else {
                    Ty::unit()
                }
            }
        };
        Ok(x(
            K::Block(xir::Block {
                stmts,
                tail: tail.map(Box::new),
                scope,
            }),
            ty,
            b.span,
        ))
    }

    fn block_inner(
        &mut self,
        b: &ast::Block,
        expected: Option<&Ty>,
    ) -> Result<(Vec<xir::Stmt>, Option<X>)> {
        let mut stmts = Vec::new();
        let n = b.stmts.len();
        for (i, s) in b.stmts.iter().enumerate() {
            let last = i + 1 == n;
            match s {
                ast::Stmt::Let {
                    pat,
                    ty,
                    init,
                    span,
                } => {
                    let declared = match ty {
                        Some(t) => {
                            let t = self.ck.resolve_type(t, self.module, &self.env)?;
                            Some(t)
                        }
                        None => None,
                    };
                    // an un-annotated literal may get its type from a later use
                    let literal_key = if declared.is_none() && untyped_literal(init) {
                        Some(init.span)
                    } else {
                        None
                    };
                    // `[0; 4]` / `[1, 2]`: the element literals can be retyped too
                    let array_key = if declared.is_none() && literal_array(init) {
                        Some(init.span)
                    } else {
                        None
                    };
                    let hinted = literal_key.and_then(|k| self.overrides.get(&k).cloned());
                    let elem_hint = array_key.and_then(|k| self.overrides.get(&k).cloned());
                    let v = match (&declared, &hinted, &elem_hint) {
                        (Some(t), _, _) | (None, Some(t), _) => {
                            let t = t.clone();
                            let v = self.expr(init, Some(&t))?;
                            self.coerce(v, &t, init.span)?
                        }
                        (None, None, Some(e)) => {
                            self.expr(init, Some(&Ty::Array(Box::new(e.clone()), 0)))?
                        }
                        (None, None, None) => self.expr(init, None)?,
                    };
                    let literal_key = literal_key.or(array_key);
                    let default_key = match literal_key {
                        Some(k) => Some(k),
                        None if declared.is_none() => self.defaulted_expr(&v),
                        None => None,
                    };
                    let vty = v.ty.clone();
                    if vty.is_never() {
                        stmts.push(xir::Stmt::Expr(v));
                        continue;
                    }
                    self.check_sized(&vty, *span)?;
                    match &pat.kind {
                        ast::PatKind::Bind(id, mutable) => {
                            let lid = self.new_local(&id.name, vty, *mutable, id.span, false);
                            stmts.push(xir::Stmt::Let(lid, v));
                            self.declare(&id.name, lid);
                            if let Some(k) = default_key {
                                self.defaulted.insert(lid, k);
                            }
                        }
                        ast::PatKind::Wild => {
                            let lid = self.synthetic("_", vty, pat.span);
                            stmts.push(xir::Stmt::Let(lid, v));
                        }
                        _ => {
                            let mut binds = Vec::new();
                            let p = self.pattern(pat, &vty, BindMode::Value, &mut binds)?;
                            stmts.push(xir::Stmt::LetPat(p, v));
                            for (name, id) in binds {
                                self.declare(&name, id);
                            }
                        }
                    }
                }
                ast::Stmt::Expr(e, semi) => {
                    // a value nobody uses: often a line meant to continue the
                    // previous one (`let c = a` / `- 2`)
                    let discarded = !(last && !semi) || matches!(expected, Some(t) if t.is_unit());
                    if discarded {
                        if let Some(d) = no_effect(e, i > 0) {
                            return Err(d);
                        }
                    }
                    if last && !semi {
                        let v = self.expr(e, expected)?;
                        return Ok((stmts, Some(v)));
                    }
                    let stmt_ctx = matches!(
                        e.kind,
                        E::If(..)
                            | E::Match(..)
                            | E::Block(_)
                            | E::Unsafe(_)
                            | E::Loop(_)
                            | E::While(..)
                            | E::For(..)
                    );
                    let v = if stmt_ctx {
                        self.expr(e, Some(&Ty::unit()))?
                    } else {
                        self.expr(e, None)?
                    };
                    if matches!(v.ty, Ty::Frame(_)) {
                        return Err(
                            Diagnostic::new(v.span, FUTURE_DROPPED).help(FUTURE_DROPPED_HELP)
                        );
                    }
                    let v = if stmt_ctx && !v.ty.is_unit() && !v.ty.is_never() {
                        self.coerce(v, &Ty::unit(), e.span)?
                    } else {
                        v
                    };
                    stmts.push(xir::Stmt::Expr(v));
                }
            }
        }
        Ok((stmts, None))
    }

    // --------------------------------------------------------- expressions

    pub fn expr(&mut self, e: &ast::Expr, expected: Option<&Ty>) -> Result<X> {
        let r = self.expr_inner(e, expected);
        if let (true, Ok(v)) = (self.ck.recording(), &r) {
            self.ck.record_type(e.span, &v.ty);
        }
        r
    }

    fn expr_inner(&mut self, e: &ast::Expr, expected: Option<&Ty>) -> Result<X> {
        let span = e.span;
        match &e.kind {
            E::Int(v, suffix) => self.int_lit(*v as i128, suffix.as_deref(), expected, span),
            E::Float(v, suffix) => {
                let ty = match (suffix.as_deref(), expected) {
                    (Some("f32"), _) => Ty::Float(FloatTy::F32),
                    (Some("f64"), _) => Ty::Float(FloatTy::F64),
                    (_, Some(Ty::Float(f))) => Ty::Float(*f),
                    (None, _) => match self.overrides.get(&span) {
                        Some(t @ Ty::Float(_)) => t.clone(),
                        _ => {
                            self.default_lits.insert(span);
                            Ty::Float(FloatTy::F64)
                        }
                    },
                    _ => Ty::Float(FloatTy::F64),
                };
                Ok(x(K::Float(*v), ty, span))
            }
            E::Char(c) => {
                let ty = match expected {
                    Some(Ty::Int(it)) => Ty::Int(*it),
                    _ => Ty::Int(IntTy::U8),
                };
                Ok(x(K::Int(*c as i128), ty, span))
            }
            E::Str(s) => Ok(x(K::Str(s.clone()), Ty::reference(Ty::Str, false), span)),
            E::Bool(b) => Ok(x(K::Bool(*b), Ty::Bool, span)),
            E::Unit => Ok(x(K::Unit, Ty::unit(), span)),
            // `f().field` as a value: `{ let tmp = f(); tmp.field }`, so the
            // field can be moved out and the rest is dropped right after
            E::Field(base, name, targs)
                if targs.is_empty()
                    && matches!(base.kind, E::Call(..))
                    && self.path(base)?.is_none() =>
            {
                let tmp = Ident {
                    name: format!("tmp#field{}", span.lo),
                    span,
                };
                let mk = |kind| ast::Expr { kind, span };
                let field = E::Field(
                    Box::new(mk(E::Name(tmp.clone(), Vec::new()))),
                    name.clone(),
                    Vec::new(),
                );
                let block = ast::Block {
                    stmts: vec![
                        ast::Stmt::Let {
                            pat: ast::Pattern {
                                kind: ast::PatKind::Bind(tmp.clone(), false),
                                span,
                            },
                            ty: None,
                            init: (**base).clone(),
                            span,
                        },
                        ast::Stmt::Expr(mk(field), false),
                    ],
                    span,
                };
                self.expr(&mk(E::Block(block)), expected)
            }
            E::Name(..)
            | E::SelfValue
            | E::SelfType(_)
            | E::Field(..)
            | E::TupleField(..)
            | E::Index(..)
            | E::Deref(_) => {
                if let Some((p, ty)) = self.place(e)? {
                    // implicit reborrow of `&mut T` places where a `&mut` is expected
                    if let (Ty::Ref(inner, true), Some(Ty::Ref(_, true))) = (&ty, expected) {
                        if matches!(p, Place::Local(_)) {
                            let inner = (**inner).clone();
                            let d = Place::Deref(Box::new(x(
                                K::Use(p, UseKind::Copy),
                                ty.clone(),
                                span,
                            )));
                            return Ok(x(K::Borrow(d, true), Ty::reference(inner, true), span));
                        }
                    }
                    self.check_sized(&ty, span)?;
                    return Ok(self.use_place(p, ty, span));
                }
                self.path_value(e, expected)
            }
            E::Call(callee, args) => {
                if let Some(v) = self.format_call(callee, args, span)? {
                    return Ok(v);
                }
                self.call(callee, args, expected, span)
            }
            E::Await(inner) => self.await_expr(inner, span),
            E::Unary(op, inner) => self.unary(*op, inner, expected, span),
            E::Binary(op, a, b) => self.binary(*op, a, b, expected, span),
            E::Assign(lhs, rhs) => {
                let (p, ty) = self.place_required(lhs, "assign to")?;
                let p = self.mut_place(p)?;
                self.note_mut(&p);
                let v = self.expr_as_into(&p, rhs, &ty)?;
                Ok(x(K::Assign(p, Box::new(v)), Ty::unit(), span))
            }
            E::CompoundAssign(op, lhs, rhs) => {
                let (p, ty) = self.place_required(lhs, "assign to")?;
                let p = self.mut_place(p)?;
                self.note_mut(&p);
                let rty = if matches!(op, BinOp::Shl | BinOp::Shr) {
                    let v = self.expr(rhs, None)?;
                    if !v.ty.is_int() || !ty.is_int() {
                        return self.err(
                            span,
                            format!(
                                "cannot apply `{}=` to `{}` and `{}`",
                                op.symbol(),
                                self.ts(&ty),
                                self.ts(&v.ty)
                            ),
                        );
                    }
                    return Ok(x(K::CompoundAssign(*op, p, Box::new(v)), Ty::unit(), span));
                } else {
                    ty.clone()
                };
                if self.overloadable(*op, &ty) {
                    return self.compound_overloaded(*op, p, ty, lhs, rhs, span);
                }
                let ok = match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                        ty.is_numeric()
                            || (matches!(ty, Ty::Ptr(_)) && matches!(op, BinOp::Add | BinOp::Sub))
                    }
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => ty.is_int() || ty == Ty::Bool,
                    _ => false,
                };
                if !ok {
                    return self.err(
                        span,
                        format!("cannot apply `{}=` to `{}`", op.symbol(), self.ts(&ty)),
                    );
                }
                let v = if matches!(ty, Ty::Ptr(_)) {
                    let v = self.expr(rhs, Some(&Ty::Int(IntTy::Usize)))?;
                    if !v.ty.is_int() {
                        return self.err(rhs.span, "pointer offset must be an integer");
                    }
                    v
                } else {
                    self.expr_as_into(&p, rhs, &rty)?
                };
                Ok(x(K::CompoundAssign(*op, p, Box::new(v)), Ty::unit(), span))
            }
            E::Ref(m, inner) => {
                let exp_inner = match expected {
                    Some(Ty::Ref(t, _)) => Some((**t).clone()),
                    _ => None,
                };
                if let Some((p, ty)) = self.place(inner)? {
                    let p = if *m { self.mut_place(p)? } else { p };
                    if *m {
                        self.note_mut(&p);
                    }
                    return Ok(x(K::Borrow(p, *m), Ty::reference(ty, *m), span));
                }
                let mut v = self.expr(inner, exp_inner.as_ref())?;
                if let Some(t) = &exp_inner {
                    if !t.is_unsized() {
                        v = self.coerce(v, t, inner.span)?;
                    }
                }
                Ok(self.borrow_value(v, *m))
            }
            E::Move(inner) => {
                let Some((p, ty)) = self.place(inner)? else {
                    return self.err(span, "`move` applies to a variable or field");
                };
                // (in generic code it may move in another instance)
                if self.ck.is_copy(&ty) && !self.generic {
                    let what = match &inner.kind {
                        E::Name(id, _) => format!("`{}`", id.name),
                        _ => "this value".to_string(),
                    };
                    return Err(Diagnostic::new(
                        span,
                        format!(
                            "{what} is copied, not moved: `{}` is a copy type",
                            self.ts(&ty)
                        ),
                    )
                    .help("remove `move`; a copy type is copied wherever it is used"));
                }
                Ok(x(
                    K::Use(
                        p,
                        if self.ck.is_copy(&ty) {
                            UseKind::Copy
                        } else {
                            UseKind::Move
                        },
                    ),
                    ty,
                    span,
                ))
            }
            E::Copy(inner) => {
                let v = self.expr(inner, expected)?;
                if !self.ck.is_copy(&v.ty) {
                    return self.err(
                        span,
                        format!(
                            "`copy` requires a copyable type, but `{}` is move-only",
                            self.ts(&v.ty)
                        ),
                    );
                }
                Ok(v)
            }
            E::Drop(inner) => {
                let Some((p, ty)) = self.place(inner)? else {
                    return self.err(span, "`drop` applies to a variable");
                };
                if !matches!(p, Place::Local(_)) {
                    return self.err(span, "`drop` applies to a whole local variable");
                }
                let _ = ty;
                Ok(x(K::Drop(p), Ty::unit(), span))
            }
            E::Cast(inner, ty) => {
                let target = self.ck.resolve_type(ty, self.module, &self.env)?;
                self.cast(inner, target, span)
            }
            E::Is(scrut, pat) => {
                let (p, ty) = self.place_or_temp(scrut)?;
                let mut binds = Vec::new();
                let xp = self.pattern(pat, &ty, BindMode::Value, &mut binds)?;
                if !binds.is_empty() {
                    return self.err(pat.span, "bindings in `is` patterns are only allowed directly in an `if` or `while` condition");
                }
                Ok(x(K::Is(p, xp), Ty::Bool, span))
            }
            E::StructLit(path, fields) => self.struct_lit(path, fields, expected, span),
            E::Tuple(items) => {
                let exp: Vec<Option<Ty>> = match expected {
                    Some(Ty::Tuple(ts)) if ts.len() == items.len() => {
                        ts.iter().cloned().map(Some).collect()
                    }
                    _ => vec![None; items.len()],
                };
                let mut out = Vec::new();
                for (it, et) in items.iter().zip(exp) {
                    let v = match et {
                        Some(t) => self.expr_as(it, &t)?,
                        None => self.expr(it, None)?,
                    };
                    self.check_sized(&v.ty, it.span)?;
                    out.push(v);
                }
                let ty = Ty::Tuple(out.iter().map(|v| v.ty.clone()).collect());
                Ok(x(K::Tuple(out), ty, span))
            }
            E::Array(items) => {
                let mut et = match expected {
                    Some(Ty::Array(t, _)) => Some((**t).clone()),
                    // `&[...]` passed as a slice
                    Some(Ty::Slice(t)) => Some((**t).clone()),
                    _ => None,
                };
                let mut out = Vec::new();
                for it in items {
                    let v = match &et {
                        Some(t) => self.expr_as(it, &t.clone())?,
                        None => {
                            let v = self.expr(it, None)?;
                            et = Some(v.ty.clone());
                            v
                        }
                    };
                    out.push(v);
                }
                let Some(et) = et else {
                    return self.err(
                        span,
                        "cannot infer the element type of an empty array; add a type annotation",
                    );
                };
                let n = out.len() as u64;
                Ok(x(K::Array(out), Ty::Array(Box::new(et), n), span))
            }
            E::ArrayRepeat(v, n) => {
                let et = match expected {
                    Some(Ty::Array(t, _)) => Some((**t).clone()),
                    _ => None,
                };
                let v = match &et {
                    Some(t) => self.expr_as(v, t)?,
                    None => self.expr(v, None)?,
                };
                let count = self.ck.const_int_in(n, self.module, &self.env.clone())?;
                if count < 0 {
                    return self.err(n.span, "array length must be non-negative");
                }
                if count > 1 && !self.ck.is_copy(&v.ty) {
                    return self.err(
                        span,
                        format!(
                            "`[value; N]` requires a copyable element type, `{}` is move-only",
                            self.ts(&v.ty)
                        ),
                    );
                }
                let ty = Ty::Array(Box::new(v.ty.clone()), count as u64);
                Ok(x(K::ArrayRepeat(Box::new(v), count as u64), ty, span))
            }
            E::Range(lo, hi, inclusive) => {
                // `a..b` as a value is a `Range` (an iterator)
                let (Some(lo), Some(hi)) = (lo, hi) else {
                    return self.err(span, "a range used as a value needs both ends: `a..b`");
                };
                let id = |n: &str| Ident {
                    name: n.into(),
                    span,
                };
                let mut fields = vec![(id("start"), (**lo).clone()), (id("end"), (**hi).clone())];
                let ty = if *inclusive {
                    fields.push((
                        id("done"),
                        ast::Expr {
                            kind: E::Bool(false),
                            span,
                        },
                    ));
                    "RangeInclusive"
                } else {
                    "Range"
                };
                let lit = ast::Expr {
                    kind: E::StructLit(
                        Box::new(ast::Expr {
                            kind: E::Name(id(ty), Vec::new()),
                            span,
                        }),
                        fields,
                    ),
                    span,
                };
                self.expr(&lit, expected)
            }
            E::Block(b) => self.block(b, expected),
            E::Unsafe(b) => {
                self.unsafe_depth += 1;
                let r = self.block(b, expected);
                self.unsafe_depth -= 1;
                r
            }
            E::If(cond, then, els) => self.if_expr(cond, then, els.as_deref(), expected, span),
            E::While(cond, body) => self.while_loop(cond, body, span),
            E::Loop(body) => {
                let id = self.next_loop;
                self.next_loop += 1;
                self.loops.push(LoopCx {
                    id,
                    break_ty: None,
                    allows_value: true,
                });
                let b = self.block(body, Some(&Ty::unit()));
                let cx = self.loops.pop().unwrap();
                let b = b?;
                let b = self.coerce(b, &Ty::unit(), body.span)?;
                let ty = cx.break_ty.unwrap_or(Ty::Never);
                Ok(x(K::Loop(Box::new(b), id), ty, span))
            }
            E::For(pat, iter, body) => self.for_loop(pat, iter, body, span),
            E::Break(v) => {
                let Some(lp) = self.loops.last() else {
                    return self.err(span, "`break` outside of a loop");
                };
                let id = lp.id;
                let allows = lp.allows_value;
                let prev = lp.break_ty.clone();
                let val = match v {
                    Some(v) => {
                        if !allows {
                            return self
                                .err(span, "`break` with a value is only allowed in `loop`");
                        }
                        let val = match &prev {
                            Some(t) => self.expr_as(v, t)?,
                            None => self.expr(v, None)?,
                        };
                        Some(val)
                    }
                    None => {
                        if let Some(t) = &prev {
                            if !t.is_unit() {
                                return self.err(
                                    span,
                                    format!(
                                        "this loop produces `{}`; `break` needs a value",
                                        self.ts(t)
                                    ),
                                );
                            }
                        }
                        None
                    }
                };
                let bty = val.as_ref().map(|v| v.ty.clone()).unwrap_or(Ty::unit());
                let lp = self.loops.last_mut().unwrap();
                if lp.break_ty.is_none() || lp.break_ty.as_ref().is_some_and(|t| t.is_never()) {
                    lp.break_ty = Some(bty);
                }
                Ok(x(K::Break(id, val.map(Box::new)), Ty::Never, span))
            }
            E::Continue => {
                let Some(lp) = self.loops.last() else {
                    return self.err(span, "`continue` outside of a loop");
                };
                Ok(x(K::Continue(lp.id), Ty::Never, span))
            }
            E::Return(v) => {
                let rt = self.ret_ty.clone();
                if rt == super::closure::UNKNOWN_RET {
                    return self.no_declared_ret("return", "i32", span);
                }
                // `return 5` in a function without a return type: an error,
                // not a value discarded like a statement's
                let unit_val = match v {
                    Some(v) if rt.is_unit() => {
                        let r = self.expr(v, Some(&rt))?;
                        if !r.ty.is_unit() && !r.ty.is_never() {
                            let d = Diagnostic::new(
                                v.span,
                                format!(
                                    "mismatched types: expected `()`, found `{}`",
                                    self.ts(&r.ty)
                                ),
                            );
                            let in_fn = self.async_cx.is_none() && self.captures.is_none();
                            return Err(if in_fn {
                                d.help(format!(
                                    "this function has no return type; to return the value, declare one: `-> {}`",
                                    self.ts(&r.ty)
                                ))
                            } else {
                                d
                            });
                        }
                        Some(self.coerce(r, &rt, v.span)?)
                    }
                    _ => None,
                };
                let val = match v {
                    Some(_) if unit_val.is_some() && self.async_cx.is_some() => {
                        let r = unit_val.unwrap();
                        Some(Box::new(self.ready(r, span)))
                    }
                    Some(_) if unit_val.is_some() => Some(Box::new(unit_val.unwrap())),
                    Some(v) if self.async_cx.is_some() => {
                        let r = self.expr_as(v, &rt)?;
                        Some(Box::new(self.ready(r, span)))
                    }
                    None if self.async_cx.is_some() && rt.is_unit() => {
                        let u = x(K::Unit, Ty::unit(), span);
                        Some(Box::new(self.ready(u, span)))
                    }
                    Some(v) => Some(Box::new(self.expr_as(v, &rt)?)),
                    None => {
                        if !rt.is_unit() {
                            return self.err(
                                span,
                                format!(
                                    "this function returns `{}`; `return` needs a value",
                                    self.ts(&rt)
                                ),
                            );
                        }
                        None
                    }
                };
                Ok(x(K::Return(val), Ty::Never, span))
            }
            E::Match(scrut, arms) => self.match_expr(scrut, arms, expected, span),
            E::Try(inner) => self.try_expr(inner, span),
            E::Throw(inner) => {
                let rt = self.ret_ty.clone();
                if rt == super::closure::UNKNOWN_RET {
                    return self.no_declared_ret("throw", "Result<i32, E>", span);
                }
                let Some((rid, args)) = self.result_parts(&rt) else {
                    return self.err(span, format!("`throw` requires the function to return `Result<T, E>`, but it returns `{}`", self.ts(&rt)));
                };
                let err_ty = args[1].clone();
                let v = self.expr_as(inner, &err_ty)?;
                let idx = self.ck.adts[rid as usize].variant_index("Err").unwrap();
                let val = x(K::Variant(idx, vec![v]), rt, span);
                let val = self.returned(val, span);
                Ok(x(K::Return(Some(Box::new(val))), Ty::Never, span))
            }
            E::Closure(c) => self.closure_expr(c, expected, span),
            E::Spawn(is_move, body) => {
                // `spawn { body }` is `std.thread.start(|| body)`
                let fid = self.ck.find_module("std.thread").and_then(|m| {
                    match self.ck.modules[m as usize]
                        .scope
                        .get("start")
                        .map(|b| b.def)
                    {
                        Some(Def::Fn(f)) => Some(f),
                        _ => None,
                    }
                });
                let Some(fid) = fid else {
                    return self.err(
                        span,
                        "`spawn` needs the standard library module `std.thread`",
                    );
                };
                let closure = ast::Expr {
                    kind: E::Closure(Box::new(ast::ClosureExpr {
                        params: Vec::new(),
                        ret: None,
                        body: ast::Expr {
                            kind: E::Block(body.clone()),
                            span: body.span,
                        },
                        is_move: *is_move,
                        is_async: false,
                    })),
                    span,
                };
                self.fn_call(
                    fid,
                    Vec::new(),
                    None,
                    std::slice::from_ref(&closure),
                    expected,
                    span,
                    span,
                )
            }
            E::Catch(inner, binding, handler) => {
                self.catch_expr(inner, binding.as_ref(), handler, expected, span)
            }
        }
    }

    fn int_lit(
        &mut self,
        v: i128,
        suffix: Option<&str>,
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        let ty = match (suffix, expected) {
            (Some(s), _) if s == "f32" || s == "f64" => {
                let f = if s == "f32" {
                    FloatTy::F32
                } else {
                    FloatTy::F64
                };
                return Ok(x(K::Float(v as f64), Ty::Float(f), span));
            }
            (Some(s), _) => Ty::Int(IntTy::from_name(s).unwrap()),
            (None, Some(Ty::Int(it))) => Ty::Int(*it),
            (None, _) => match self.overrides.get(&span) {
                Some(Ty::Float(f)) => return Ok(x(K::Float(v as f64), Ty::Float(*f), span)),
                Some(t @ Ty::Int(_)) => t.clone(),
                _ => {
                    self.default_lits.insert(span);
                    Ty::Int(IntTy::I32)
                }
            },
        };
        let Ty::Int(it) = ty else { unreachable!() };
        let (lo, hi) = it.range(self.ck.target.ptr_bits);
        if v < lo || v > hi {
            let d = Diagnostic::new(
                span,
                format!(
                    "integer literal {v} is out of range for `{}` ({lo}..={hi})",
                    it.name()
                ),
            );
            // the smallest type that holds it, of the same signedness if it can
            let pb = self.ck.target.ptr_bits;
            let order = [
                IntTy::I8,
                IntTy::I16,
                IntTy::I32,
                IntTy::I64,
                IntTy::U8,
                IntTy::U16,
                IntTy::U32,
                IntTy::U64,
            ];
            let fits = |t: &IntTy| {
                let (l, h) = t.range(pb);
                l <= v && v <= h
            };
            let wider = order
                .iter()
                .filter(|t| t.signed() == (it.signed() || v < 0) && t.bits(pb) >= it.bits(pb))
                .find(|t| fits(t))
                .or_else(|| order.iter().find(|t| fits(t)));
            return Err(match wider {
                Some(w) if v < 0 && !it.signed() => d.help(format!(
                    "`{}` cannot be negative; use a signed type such as `{}`",
                    it.name(),
                    w.name()
                )),
                Some(w) => d.help(format!("use a wider type such as `{}`", w.name())),
                None => d,
            });
        }
        Ok(x(K::Int(v), ty, span))
    }

    // -------------------------------------------------------------- places

    /// Lower `e` as a place expression, if it is one.
    pub fn place(&mut self, e: &ast::Expr) -> Result<Option<(Place, Ty)>> {
        let r = self.place_inner(e);
        if let (true, Ok(Some((_, t)))) = (self.ck.recording(), &r) {
            self.ck.record_type(e.span, t);
        }
        r
    }

    fn place_inner(&mut self, e: &ast::Expr) -> Result<Option<(Place, Ty)>> {
        let span = e.span;
        match &e.kind {
            E::Name(id, args) if args.is_empty() => {
                if let Some(l) = self.lookup_local(&id.name) {
                    if !id.name.contains('#') {
                        self.ck.record_ref(id.span, self.locals[l as usize].span);
                    }
                    return Ok(Some((Place::Local(l), self.locals[l as usize].ty.clone())));
                }
                if let Some(c) = self.capture_place(&id.name, span) {
                    return Ok(Some(c));
                }
                if let Some(Def::Static(sid)) = self.ck.lookup(self.module, &id.name) {
                    return self.static_place(sid, span).map(Some);
                }
                Ok(None)
            }
            E::SelfValue => match self.lookup_local("self") {
                Some(l) => {
                    self.ck.record_ref(span, self.locals[l as usize].span);
                    Ok(Some((Place::Local(l), self.locals[l as usize].ty.clone())))
                }
                None => match self.capture_place("self", span) {
                    Some(c) => Ok(Some(c)),
                    None => self.err(span, "`self` is only available in methods"),
                },
            },
            E::Field(base, name, targs) => {
                // `Type.CONST.field` takes the field of the constant's value
                let base_is_const = matches!(self.path(base)?, Some(PathRes::Member(..)));
                if !base_is_const && self.path(base)?.is_some() {
                    // `module.STATIC`
                    if let Some(PathRes::Module(m)) = self.path(base)? {
                        if let Def::Static(sid) =
                            self.ck.lookup_in(self.module, m, &name.name, name.span)?
                        {
                            return self.static_place(sid, span).map(Some);
                        }
                    }
                    return Ok(None);
                }
                if !targs.is_empty() {
                    return Ok(None);
                }
                let (bp, bty) = self.base_place(base, span)?;
                match &bty {
                    Ty::Adt(aid, args) if !self.ck.adts[*aid as usize].is_enum() => {
                        let Some(idx) = self.ck.adts[*aid as usize].field_index(&name.name) else {
                            if self.method_exists(&bty, &name.name) {
                                return self.err(
                                    name.span,
                                    format!(
                                        "`{}` is a method; call it with `{}()`",
                                        name.name, name.name
                                    ),
                                );
                            }
                            return Err(self.no_field(name.span, *aid, &name.name));
                        };
                        let a = &self.ck.adts[*aid as usize];
                        if let super::AdtKind::Struct(fs) = &a.kind {
                            self.ck.record_ref(name.span, fs[idx].name.span);
                            if fs[idx].vis != Vis::Pub && a.module != self.module {
                                let d = Diagnostic::new(
                                    name.span,
                                    format!(
                                        "field `{}` of struct `{}` is private",
                                        name.name, a.name
                                    ),
                                );
                                return Err(if self.method_exists(&bty, &name.name) {
                                    d.help(format!(
                                        "did you mean to call the method `{}()`?",
                                        name.name
                                    ))
                                } else {
                                    d
                                });
                            }
                        }
                        let fty = a.fields[idx].subst(args);
                        Ok(Some((Place::Field(Box::new(bp), idx as u32), fty)))
                    }
                    _ => {
                        if self.method_exists(&bty, &name.name) || name.name == "len" {
                            return self.err(
                                name.span,
                                format!(
                                    "`{}` is a method; call it with `{}()`",
                                    name.name, name.name
                                ),
                            );
                        }
                        self.err(
                            name.span,
                            format!("type `{}` has no field `{}`", self.ts(&bty), name.name),
                        )
                    }
                }
            }
            E::TupleField(base, idx, isp) => {
                let (bp, bty) = self.base_place(base, span)?;
                match &bty {
                    Ty::Tuple(ts) if (*idx as usize) < ts.len() => {
                        let t = ts[*idx as usize].clone();
                        Ok(Some((Place::Field(Box::new(bp), *idx), t)))
                    }
                    _ => self.err(
                        *isp,
                        format!("type `{}` has no field `{}`", self.ts(&bty), idx),
                    ),
                }
            }
            E::Index(base, idx) => {
                if let E::Range(lo, hi, inclusive) = &idx.kind {
                    let (mut bp, mut bty) = self.base_place(base, span)?;
                    if let Ty::Adt(..) = &bty {
                        // `&v[a..b]` on a Vec or String: slice its contents
                        let m = if self.method_exists(&bty, "as_slice") {
                            "as_slice"
                        } else if self.method_exists(&bty, "as_str") {
                            "as_str"
                        } else {
                            return self.err(
                                span,
                                format!(
                                    "type `{}` cannot be sliced (it has no `as_slice` method)",
                                    self.ts(&bty)
                                ),
                            );
                        };
                        let r = self.call_method_on_place(bp, &bty, m, false, span)?;
                        let Ty::Ref(inner, _) = r.ty.clone() else {
                            return self.err(span, format!("`{m}` must return a reference"));
                        };
                        self.index_calls.insert(span, IndexCall::Slice(bty.clone()));
                        bp = Place::Deref(Box::new(r));
                        bty = *inner;
                    }
                    let sliced = match &bty {
                        Ty::Array(t, _) | Ty::Slice(t) => Ty::Slice(t.clone()),
                        Ty::Str => Ty::Str,
                        _ => {
                            return self
                                .err(span, format!("type `{}` cannot be sliced", self.ts(&bty)))
                        }
                    };
                    let usize_t = Ty::Int(IntTy::Usize);
                    let lo = match lo {
                        Some(e) => Some(Box::new(self.expr_as(e, &usize_t)?)),
                        None => None,
                    };
                    let hi = match hi {
                        Some(e) => {
                            let h = self.expr_as(e, &usize_t)?;
                            if *inclusive {
                                // `a..=b` is `a..b + 1`
                                let hs = h.span;
                                let one = x(K::Int(1), usize_t.clone(), hs);
                                Some(Box::new(x(
                                    K::Binary(BinOp::Add, Box::new(h), Box::new(one)),
                                    usize_t,
                                    hs,
                                )))
                            } else {
                                Some(Box::new(h))
                            }
                        }
                        None if *inclusive => {
                            return self.err(idx.span, "an inclusive range `..=` needs an end")
                        }
                        None => None,
                    };
                    return Ok(Some((Place::Slice(Box::new(bp), lo, hi), sliced)));
                }
                let (bp, bty) = self.base_place(base, span)?;
                if matches!(bty, Ty::Adt(..)) {
                    return self.index_overloaded(bp, bty, idx, span).map(Some);
                }
                let elem = match &bty {
                    Ty::Array(t, _) | Ty::Slice(t) => (**t).clone(),
                    Ty::Ptr(_) => {
                        return self.err(
                            span,
                            "raw pointers cannot be indexed; use `*(p + i)` in unsafe code",
                        )
                    }
                    _ => {
                        return self
                            .err(span, format!("type `{}` cannot be indexed", self.ts(&bty)))
                    }
                };
                let i = self.expr_as(idx, &Ty::Int(IntTy::Usize))?;
                Ok(Some((Place::Index(Box::new(bp), Box::new(i)), elem)))
            }
            E::Deref(inner) => {
                // reading a reference in order to dereference it never moves it
                let v = match self.place(inner)? {
                    Some((p, t @ (Ty::Ref(..) | Ty::Ptr(_)))) => {
                        x(K::Use(p, UseKind::Copy), t, inner.span)
                    }
                    Some((p, t)) => self.use_place(p, t, inner.span),
                    None => self.expr(inner, None)?,
                };
                match v.ty.clone() {
                    Ty::Ref(t, _) => Ok(Some((Place::Deref(Box::new(v)), *t))),
                    Ty::Ptr(t) => {
                        self.require_unsafe(span, "dereferencing a raw pointer")?;
                        Ok(Some((Place::Deref(Box::new(v)), *t)))
                    }
                    t => self.err(
                        span,
                        format!("type `{}` cannot be dereferenced", self.ts(&t)),
                    ),
                }
            }
            _ => Ok(None),
        }
    }

    /// `a[i]` on a user type: `*Index.index(&a, i)`.
    fn index_overloaded(
        &mut self,
        bp: Place,
        bty: Ty,
        idx: &ast::Expr,
        span: Span,
    ) -> Result<(Place, Ty)> {
        let Some(tid) = self.prelude_trait("Index") else {
            return self.err(span, "indexing needs the prelude trait `Index`");
        };
        let impls = self.ck.trait_impls_for(&bty, tid);
        // index types the impls fix (an `Index<&Q>` that leaves `Q` open
        // takes whatever the index is)
        fn params(t: &Ty, out: &mut Vec<u32>) {
            match t {
                Ty::Param(i) => out.push(*i),
                Ty::Ref(e, _) | Ty::Ptr(e) | Ty::Slice(e) | Ty::Array(e, _) => params(e, out),
                Ty::Tuple(ts) | Ty::Adt(_, ts) => ts.iter().for_each(|t| params(t, out)),
                _ => {}
            }
        }
        let mut open = false;
        let mut idx_tys: Vec<Ty> = Vec::new();
        for (iid, args) in &impls {
            let im = &self.ck.impls[*iid as usize];
            let Some(tpl) = im.trait_args.first() else {
                continue;
            };
            let mut slots = vec![None; im.generics.len()];
            match_template(&im.self_ty, &bty, &mut slots);
            let mut ps = Vec::new();
            params(tpl, &mut ps);
            if ps
                .iter()
                .any(|p| slots.get(*p as usize).is_none_or(|s| s.is_none()))
            {
                open = true;
            } else {
                idx_tys.push(tpl.subst(args));
            }
        }
        if open {
            idx_tys.clear();
        }
        if idx_tys.is_empty() && !open {
            return self.err(span, format!("type `{}` cannot be indexed; implement `Index` for it:  impl Index<usize> for {} {{ type Output = ...  fn index(&self, i: usize) -> &Self.Output {{ ... }} }}", self.ts(&bty), self.ts(&bty)));
        }
        let i = if idx_tys.len() == 1 {
            self.expr_as(idx, &idx_tys[0])?
        } else {
            self.expr(idx, None)?
        };
        let r = self.index_call(bp, &bty, i.clone(), false, span)?;
        self.index_calls.insert(span, IndexCall::Index(bty, i));
        let Ty::Ref(out, _) = r.ty.clone() else {
            return self.err(span, "`index` must return a reference");
        };
        Ok((Place::Deref(Box::new(r)), *out))
    }

    /// `Index.index(&base, i)` or `IndexMut.index_mut(&mut base, i)`.
    fn index_call(&mut self, bp: Place, bty: &Ty, i: X, mutable: bool, span: Span) -> Result<X> {
        let (tname, m) = if mutable {
            ("IndexMut", "index_mut")
        } else {
            ("Index", "index")
        };
        let Some(tid) = self.prelude_trait(tname) else {
            return self.err(span, format!("indexing needs the prelude trait `{tname}`"));
        };
        if mutable && self.ck.trait_impls_for(bty, tid).is_empty() {
            return self.err(span, format!("cannot assign through an index of `{}`: it implements `Index` but not `IndexMut`", self.ts(bty)));
        }
        let recv = x(
            K::Borrow(bp, mutable),
            Ty::reference(bty.clone(), mutable),
            span,
        );
        let ity = i.ty.clone();
        let mut r = self.call_operator_with(
            tid,
            tname,
            m,
            "[]",
            bty,
            Some(vec![ity]),
            vec![recv, i],
            span,
        )?;
        r.span = span;
        Ok(r)
    }

    /// Call the no-argument method `name` on the place `bp` by reference.
    fn call_method_on_place(
        &mut self,
        bp: Place,
        bty: &Ty,
        name: &str,
        mutable: bool,
        span: Span,
    ) -> Result<X> {
        let Some((fid, impl_args, trait_self)) = self.find_method(bty, name) else {
            return self.err(
                span,
                format!("no method named `{name}` found for type `{}`", self.ts(bty)),
            );
        };
        let recv = x(
            K::Borrow(bp, mutable),
            Ty::reference(bty.clone(), mutable),
            span,
        );
        let mut r = self.invoke(
            fid,
            Vec::new(),
            impl_args,
            trait_self,
            vec![recv],
            &[],
            None,
            span,
            span,
        )?;
        r.span = span;
        Ok(r)
    }

    /// The place `p` is about to be used mutably: index operators and
    /// slicing in it switch to their `&mut` forms.
    pub fn mut_place(&mut self, p: Place) -> Result<Place> {
        Ok(match p {
            Place::Deref(e) => {
                let site = self.index_calls.get(&e.span).cloned();
                match (site, &e.kind) {
                    (Some(IndexCall::Index(bty, i)), K::Call(_, args)) => {
                        let K::Borrow(bp, _) = &args[0].kind else {
                            return Ok(Place::Deref(e));
                        };
                        let bp = self.mut_place(bp.clone())?;
                        let span = e.span;
                        let r = self.index_call(bp, &bty, i, true, span)?;
                        self.index_calls.remove(&span);
                        Place::Deref(Box::new(r))
                    }
                    (Some(IndexCall::Slice(bty)), K::Call(_, args)) => {
                        let K::Borrow(bp, _) = &args[0].kind else {
                            return Ok(Place::Deref(e));
                        };
                        let bp = self.mut_place(bp.clone())?;
                        let span = e.span;
                        let m = if self.method_exists(&bty, "as_mut_slice") {
                            "as_mut_slice"
                        } else {
                            return self.err(
                                span,
                                format!(
                                    "cannot slice `{}` mutably (it has no `as_mut_slice` method)",
                                    self.ts(&bty)
                                ),
                            );
                        };
                        let r = self.call_method_on_place(bp, &bty, m, true, span)?;
                        Place::Deref(Box::new(r))
                    }
                    _ => Place::Deref(e),
                }
            }
            Place::Field(b, i) => Place::Field(Box::new(self.mut_place(*b)?), i),
            Place::Index(b, i) => Place::Index(Box::new(self.mut_place(*b)?), i),
            Place::Slice(b, lo, hi) => Place::Slice(Box::new(self.mut_place(*b)?), lo, hi),
            p => p,
        })
    }

    fn static_place(&mut self, sid: u32, span: Span) -> Result<(Place, Ty)> {
        let ty = self.ck.static_type(sid)?;
        let s = &self.ck.statics[sid as usize];
        let mutable = s.mutable;
        let sym = s.symbol.clone();
        if mutable {
            self.require_unsafe(span, "accessing a `static mut` (a potential data race)")?;
        }
        self.ck.use_static(sid);
        Ok((Place::Static(sym, mutable), ty))
    }

    /// The value being matched: a place, or a temporary held in a hidden
    /// local (so patterns may move out of it: `while ch.recv() is Some(v)`).
    fn scrutinee(&mut self, e: &ast::Expr) -> Result<(Option<xir::Stmt>, Place, Ty)> {
        if let Some((p, t)) = self.place(e)? {
            return Ok((None, p, t));
        }
        let v = self.expr(e, None)?;
        let t = v.ty.clone();
        let tmp = self.synthetic("scrutinee", t.clone(), e.span);
        Ok((Some(xir::Stmt::Let(tmp, v)), Place::Local(tmp), t))
    }

    fn with_pre(&self, pre: Option<xir::Stmt>, m: X) -> X {
        match pre {
            None => m,
            Some(s) => {
                let (ty, span) = (m.ty.clone(), m.span);
                x(
                    K::Block(xir::Block {
                        stmts: vec![s],
                        tail: Some(Box::new(m)),
                        scope: Vec::new(),
                    }),
                    ty,
                    span,
                )
            }
        }
    }

    pub fn place_or_temp(&mut self, e: &ast::Expr) -> Result<(Place, Ty)> {
        if let Some(p) = self.place(e)? {
            return Ok(p);
        }
        let v = self.expr(e, None)?;
        let ty = v.ty.clone();
        Ok((self.materialize(v), ty))
    }

    /// Place for the base of a field/index access, dereferencing references.
    /// A reference-typed rvalue is dereferenced directly (no temporary).
    fn base_place(&mut self, base: &ast::Expr, span: Span) -> Result<(Place, Ty)> {
        if let Some((p, t)) = self.place(base)? {
            return Ok(self.autoderef(p, t, span));
        }
        let v = self.expr(base, None)?;
        if let Ty::Ref(inner, _) = v.ty.clone() {
            let p = Place::Deref(Box::new(v));
            return Ok(self.autoderef(p, *inner, span));
        }
        let t = v.ty.clone();
        Ok((self.materialize(v), t))
    }

    fn place_required(&mut self, e: &ast::Expr, what: &str) -> Result<(Place, Ty)> {
        match self.place(e)? {
            Some(p) => Ok(p),
            None => self.err(e.span, format!("cannot {what} this expression; expected a variable, field, index or dereference")),
        }
    }

    // --------------------------------------------------------------- paths

    /// Resolve a path-like expression to a module/type/item, or `None` if it
    /// is an ordinary value expression (e.g. a local variable).
    pub fn path(&mut self, e: &ast::Expr) -> Result<Option<PathRes>> {
        match &e.kind {
            E::Name(id, targs) => {
                if targs.is_empty()
                    && (self.lookup_local(&id.name).is_some() || self.is_capture(&id.name))
                {
                    return Ok(None);
                }
                if let Some(t) = self.env.names.get(&id.name) {
                    return Ok(Some(PathRes::Type(t.clone())));
                }
                let def = self.ck.lookup(self.module, &id.name);
                let def = match def {
                    Some(d) => d,
                    None => {
                        if let Some(p) = super::prim_type(&id.name) {
                            return Ok(Some(PathRes::Type(p)));
                        }
                        return Ok(None);
                    }
                };
                self.def_to_path(def, targs, id.span).map(Some)
            }
            E::SelfType(targs) => {
                let Some(st) = self.env.self_ty.clone() else {
                    return self.err(
                        e.span,
                        "`Self` is only available inside `impl` and `trait` blocks",
                    );
                };
                if !targs.is_empty() {
                    return self.err(e.span, "`Self` takes no generic arguments");
                }
                Ok(Some(PathRes::Type(st)))
            }
            E::Field(base, name, targs) => {
                let Some(b) = self.path(base)? else {
                    return Ok(None);
                };
                let targs: Vec<Ty> = targs
                    .iter()
                    .map(|t| self.ck.resolve_type(t, self.module, &self.env))
                    .collect::<Result<_>>()?;
                match b {
                    PathRes::Module(m) => {
                        let def = self.ck.lookup_in(self.module, m, &name.name, name.span)?;
                        let targs_ast = match &e.kind {
                            E::Field(_, _, t) => t.clone(),
                            _ => unreachable!(),
                        };
                        self.def_to_path(def, &targs_ast, name.span).map(Some)
                    }
                    PathRes::Type(t) => Ok(Some(PathRes::Member(t, None, name.clone(), targs))),
                    PathRes::GenericAdt(id) => Ok(Some(PathRes::Member(
                        Ty::unit(),
                        Some(id),
                        name.clone(),
                        targs,
                    ))),
                    _ => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }

    fn def_to_path(&mut self, def: Def, targs: &[ast::TypeExpr], span: Span) -> Result<PathRes> {
        self.ck.record_def(span, def);
        let targs: Vec<Ty> = targs
            .iter()
            .map(|t| self.ck.resolve_type(t, self.module, &self.env))
            .collect::<Result<_>>()?;
        Ok(match def {
            Def::Module(m) => PathRes::Module(m),
            Def::Adt(id) => {
                let n = self.ck.adts[id as usize].generics.len();
                if targs.is_empty() && n > 0 {
                    PathRes::GenericAdt(id)
                } else if targs.len() != n {
                    return self.err(
                        span,
                        format!(
                            "type `{}` expects {} generic argument(s), found {}",
                            self.ck.adts[id as usize].name,
                            n,
                            targs.len()
                        ),
                    );
                } else {
                    PathRes::Type(Ty::Adt(id, targs))
                }
            }
            Def::Alias(_) => {
                return self.err(
                    span,
                    "type aliases cannot be used as values; use the aliased type's name",
                );
            }
            d => PathRes::Def(d, targs, span),
        })
    }

    /// A path used as a value (not called): consts, unit variants, unit structs.
    fn path_value(&mut self, e: &ast::Expr, expected: Option<&Ty>) -> Result<X> {
        let span = e.span;
        let Some(res) = self.path(e)? else {
            if let E::Name(id, targs) = &e.kind {
                if !targs.is_empty() && self.lookup_local(&id.name).is_some() {
                    // `a < b >` read as `a<b>` (only functions and types take
                    // type arguments)
                    return Err(Diagnostic::new(
                        span,
                        format!("`{}` is a variable, so it takes no type arguments", id.name),
                    )
                    .help("comparison operators cannot be chained: write `a < b && b > c`"));
                }
                return Err(self.unknown_name(
                    span,
                    format!("cannot find value `{}` in this scope", id.name),
                    &id.name,
                ));
            }
            return self.err(span, "expected a value");
        };
        match res {
            PathRes::Def(Def::Const(cid), _, _) => {
                let (ty, v) = self.ck.const_item(cid, span)?;
                self.const_expr(&v, &ty, span)
            }
            PathRes::Def(Def::Variant(aid, idx), targs, _) => {
                self.variant_ctor(aid, idx, targs, &[], expected, span, false)
            }
            PathRes::Member(ty, gen, name, targs) => {
                if let Some((aid, idx, eargs)) = self.member_variant(&ty, gen, &name) {
                    let targs = if eargs.is_empty() { targs } else { eargs };
                    return self.variant_ctor(aid, idx, targs, &[], expected, span, false);
                }
                // an associated constant: `T.ZERO`
                let cname = Ident {
                    name: format!("const#{}", name.name),
                    span: name.span,
                };
                if self.has_assoc_fn(&ty, gen, &cname.name) {
                    return self.assoc_call(ty, gen, &cname, targs, &[], expected, span);
                }
                if !self.has_assoc_fn(&ty, gen, &name.name) {
                    // `C.Gren` for `C.Green`
                    let aid = match (&ty, gen) {
                        (_, Some(a)) => Some(a),
                        (Ty::Adt(a, _), None) => Some(*a),
                        _ => None,
                    };
                    if let Some(aid) = aid.filter(|a| self.ck.adts[*a as usize].is_enum()) {
                        let a = &self.ck.adts[aid as usize];
                        let vs = a.variant_names();
                        let d = Diagnostic::new(
                            name.span,
                            format!(
                                "no variant or associated item named `{}` in `{}`",
                                name.name, a.name
                            ),
                        );
                        return Err(
                            match super::suggest::similar(&name.name, vs.iter().map(|v| v.as_str()))
                            {
                                Some(v) => d.help(format!("did you mean the variant `{v}`?")),
                                None => d,
                            },
                        );
                    }
                    return self.err(
                        name.span,
                        format!("no associated constant or function named `{}`", name.name),
                    );
                }
                self.err(
                    name.span,
                    format!(
                        "`{}` is not a value; associated functions must be called",
                        name.name
                    ),
                )
            }
            PathRes::Type(Ty::Adt(aid, args))
                if !self.ck.adts[aid as usize].is_enum()
                    && self.ck.adts[aid as usize].fields.is_empty() =>
            {
                Ok(x(K::Struct(Vec::new()), Ty::Adt(aid, args), span))
            }
            PathRes::Def(Def::Fn(fid), targs, _) => self.fn_value(fid, targs, expected, span),
            PathRes::Module(_) => self.err(span, "a module is not a value"),
            _ => self.err(span, "expected a value, found a type"),
        }
    }

    fn const_expr(&mut self, v: &super::ConstValue, ty: &Ty, span: Span) -> Result<X> {
        use super::ConstValue as C;
        Ok(match (v, ty) {
            (C::Int(n), Ty::Int(_)) => x(K::Int(*n), ty.clone(), span),
            (C::Int(n), Ty::Float(_)) => x(K::Float(*n as f64), ty.clone(), span),
            (C::Float(f), _) => x(K::Float(*f), ty.clone(), span),
            (C::Bool(b), _) => x(K::Bool(*b), ty.clone(), span),
            (C::Str(s), _) => x(K::Str(s.clone()), ty.clone(), span),
            (C::Array(items), Ty::Array(et, _)) => {
                let items = items
                    .iter()
                    .map(|i| self.const_expr(i, et, span))
                    .collect::<Result<_>>()?;
                x(K::Array(items), ty.clone(), span)
            }
            (C::Repeat(item, n), Ty::Array(et, _)) => {
                let item = self.const_expr(item, et, span)?;
                x(K::ArrayRepeat(Box::new(item), *n), ty.clone(), span)
            }
            (C::Tuple(items), Ty::Tuple(ts)) => {
                let items = items
                    .iter()
                    .zip(ts)
                    .map(|(i, t)| self.const_expr(i, t, span))
                    .collect::<Result<_>>()?;
                x(K::Tuple(items), ty.clone(), span)
            }
            _ => return self.err(span, "invalid constant"),
        })
    }

    fn member_variant(
        &self,
        ty: &Ty,
        gen: Option<AdtId>,
        name: &Ident,
    ) -> Option<(AdtId, u32, Vec<Ty>)> {
        let (aid, args) = match (ty, gen) {
            (_, Some(id)) => (id, Vec::new()),
            (Ty::Adt(id, args), None) => (*id, args.clone()),
            _ => return None,
        };
        let idx = self.ck.adts[aid as usize].variant_index(&name.name)?;
        self.ck.record_def(name.span, Def::Variant(aid, idx));
        Some((aid, idx, args))
    }

    // ------------------------------------------------------- constructors

    #[allow(clippy::too_many_arguments)]
    fn variant_ctor(
        &mut self,
        aid: AdtId,
        idx: u32,
        targs: Vec<Ty>,
        args: &[ast::Expr],
        expected: Option<&Ty>,
        span: Span,
        called: bool,
    ) -> Result<X> {
        let a = &self.ck.adts[aid as usize];
        let n = a.generics.len();
        let fields = a.variants[idx as usize].clone();
        let vname = a.variant_name(idx).to_string();
        if !called && !fields.is_empty() {
            return self.err(
                span,
                format!(
                    "variant `{vname}` has {} field(s); construct it with `{vname}(...)`",
                    fields.len()
                ),
            );
        }
        if called && fields.is_empty() {
            return self.err(
                span,
                format!("variant `{vname}` has no fields; write it without parentheses"),
            );
        }
        if args.len() != fields.len() {
            return self.err(
                span,
                format!(
                    "variant `{vname}` expects {} field(s), found {}",
                    fields.len(),
                    args.len()
                ),
            );
        }
        let ret = Ty::Adt(aid, (0..n as u32).map(Ty::Param).collect());
        let pre: Vec<Option<Ty>> = if targs.is_empty() {
            vec![None; n]
        } else {
            targs.into_iter().map(Some).collect()
        };
        let (xs, slots) =
            self.infer_args(n, pre, &fields, &ret, Vec::new(), args, expected, span)?;
        let ty = Ty::Adt(aid, slots);
        Ok(x(K::Variant(idx, xs), ty, span))
    }

    fn struct_ctor(
        &mut self,
        aid: AdtId,
        targs: Vec<Ty>,
        args: &[ast::Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        let a = &self.ck.adts[aid as usize];
        let n = a.generics.len();
        let fields = a.fields.clone();
        let name = a.name.clone();
        if a.module != self.module {
            if let super::AdtKind::Struct(fs) = &a.kind {
                if let Some(f) = fs.iter().find(|f| f.vis != Vis::Pub) {
                    return self.err(
                        span,
                        format!(
                            "cannot construct `{name}` here: field `{}` is private",
                            f.name.name
                        ),
                    );
                }
            }
        }
        if args.len() != fields.len() {
            return self.err(
                span,
                format!(
                    "struct `{name}` has {} field(s), but {} value(s) were given",
                    fields.len(),
                    args.len()
                ),
            );
        }
        let ret = Ty::Adt(aid, (0..n as u32).map(Ty::Param).collect());
        let pre: Vec<Option<Ty>> = if targs.is_empty() {
            vec![None; n]
        } else {
            targs.into_iter().map(Some).collect()
        };
        let (xs, slots) =
            self.infer_args(n, pre, &fields, &ret, Vec::new(), args, expected, span)?;
        Ok(x(K::Struct(xs), Ty::Adt(aid, slots), span))
    }

    /// `User(a, b)`: structs are built with their field names.
    fn positional_struct(&self, aid: AdtId, span: Span) -> Diagnostic {
        let a = &self.ck.adts[aid as usize];
        let names = a.field_names();
        let lit = if names.is_empty() {
            format!("{} {{}}", a.name)
        } else {
            let fs: Vec<String> = names.iter().map(|n| format!("{n}: ...")).collect();
            format!("{} {{ {} }}", a.name, fs.join(", "))
        };
        Diagnostic::new(
            span,
            format!(
                "a struct is not built like a function call: `{}` has named fields",
                a.name
            ),
        )
        .help(format!("write `{lit}`"))
    }

    fn struct_lit(
        &mut self,
        path: &ast::Expr,
        fields: &[(Ident, ast::Expr)],
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        let (aid, targs) = match self.path(path)? {
            Some(PathRes::Type(Ty::Adt(id, args))) => (id, args),
            Some(PathRes::GenericAdt(id)) => (id, Vec::new()),
            _ => return self.err(path.span, "expected a struct name"),
        };
        let a = &self.ck.adts[aid as usize];
        let super::AdtKind::Struct(decls) = &a.kind else {
            return self.err(
                path.span,
                format!(
                    "`{}` is an enum; construct a variant like `{}.Variant(...)`",
                    a.name, a.name
                ),
            );
        };
        let mut ordered: Vec<Option<&ast::Expr>> = vec![None; decls.len()];
        for (name, v) in fields {
            let Some(i) = decls.iter().position(|d| d.name.name == name.name) else {
                return Err(self.no_field(name.span, aid, &name.name));
            };
            self.ck.record_ref(name.span, decls[i].name.span);
            if ordered[i].is_some() {
                return self.err(
                    name.span,
                    format!("field `{}` specified more than once", name.name),
                );
            }
            ordered[i] = Some(v);
        }
        let missing: Vec<String> = decls
            .iter()
            .zip(&ordered)
            .filter(|(_, o)| o.is_none())
            .map(|(d, _)| format!("`{}`", d.name.name))
            .collect();
        if !missing.is_empty() {
            return self.err(
                span,
                format!(
                    "missing field{} {} in initializer of `{}`",
                    if missing.len() == 1 { "" } else { "s" },
                    missing.join(", "),
                    a.name
                ),
            );
        }
        let args: Vec<ast::Expr> = ordered.into_iter().map(|o| o.unwrap().clone()).collect();
        self.struct_ctor(aid, targs, &args, expected, span)
    }

    /// Generic argument inference for calls and constructors.
    ///
    /// `param_tpls`/`ret_tpl` use `Param(i)` for the `n` inference slots.
    /// `pre` are already-lowered leading arguments (method receivers).
    #[allow(clippy::too_many_arguments)]
    fn infer_args(
        &mut self,
        n: usize,
        mut slots: Vec<Option<Ty>>,
        param_tpls: &[Ty],
        ret_tpl: &Ty,
        pre: Vec<X>,
        args: &[ast::Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<(Vec<X>, Vec<Ty>)> {
        slots.resize(n, None);
        let subst_known = |slots: &[Option<Ty>], t: &Ty| -> Option<Ty> {
            if !t.has_params() {
                return Some(t.clone());
            }
            let full: Option<Vec<Ty>> = slots.iter().cloned().collect();
            let s = t.subst(&full.unwrap_or_else(|| {
                slots
                    .iter()
                    .enumerate()
                    .map(|(i, s)| s.clone().unwrap_or(Ty::Param(i as u32)))
                    .collect()
            }));
            if s.has_params() {
                None
            } else {
                Some(s)
            }
        };
        // `Box.new(|x| ..)` where `Box<dyn Fn(i32) -> i32>` is expected: the
        // closure's parameter types (as a `fn(i32) -> i32` hint)
        let mut dyn_fn_hints: HashMap<usize, Ty> = HashMap::new();
        // a result that is thrown away (`()` expected) says nothing about it
        if let Some(exp) = expected.filter(|e| !e.is_unit() && !e.is_never()) {
            if ret_tpl.has_params() && *ret_tpl != OPAQUE_RET {
                let mut trial = slots.clone();
                // `Box.new(c)` where `Box<dyn T>` is expected: `T` is still the
                // argument's type (the result coerces afterwards)
                if match_template(ret_tpl, exp, &mut trial) {
                    if !trial.iter().flatten().any(|t| matches!(t, Ty::Dyn(_))) {
                        slots = trial;
                    } else {
                        for (j, t) in trial.iter().enumerate() {
                            if let Some(Ty::Dyn(d)) = t {
                                if let DynBase::Fn(_, ps, r) = &d.base {
                                    let h = Ty::FnPtr(ps.clone(), Box::new(r.clone()));
                                    dyn_fn_hints.insert(j, h);
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut out = Vec::new();
        for (i, v) in pre.into_iter().enumerate() {
            let tpl = &param_tpls[i];
            let mut trial = slots.clone();
            if match_template(tpl, &v.ty, &mut trial) {
                slots = trial;
            }
            out.push(v);
        }
        let offset = out.len();
        let hints = std::mem::take(&mut self.arg_hints);
        // slots filled from a defaulted literal argument, with its key
        let mut literal_slots: Vec<(usize, Span)> = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let tpl = &param_tpls[offset + i];
            let mut exp = subst_known(&slots, tpl);
            if let Some(t) = &exp {
                if t.has_assoc() {
                    exp = self.ck.normalize(t, a.span).ok();
                }
            }
            // (the type of a hinted argument still has to fill in `F` itself)
            let from_hint = exp.is_none();
            if exp.is_none() {
                // a closure for an `F: Fn(A) -> R` parameter learns `A` from the bound
                if let Some(Some(h)) = hints.get(offset + i) {
                    let partial: Vec<Ty> = slots
                        .iter()
                        .enumerate()
                        .map(|(j, s)| s.clone().unwrap_or(Ty::Param(j as u32)))
                        .collect();
                    exp = Some(h.subst(&partial));
                    self.literal_params = literal_slots
                        .iter()
                        .filter_map(|&(j, k)| slots[j].clone().map(|t| (t, k)))
                        .collect();
                } else if let (Ty::Param(j), E::Closure(_)) = (tpl, &a.kind) {
                    exp = dyn_fn_hints.get(&(*j as usize)).cloned();
                }
            }
            let v = self.expr(a, exp.as_ref());
            self.literal_params.clear();
            let v = v?;
            // the closure's actual signature fills in the bound's unknowns
            // (`U` in `map<U, F: Fn(&T) -> U>`)
            if let (Some(Some(h)), Some((ps, r, _))) =
                (hints.get(offset + i), self.ck.callable_sig(&v.ty))
            {
                let mut trial = slots.clone();
                if match_template(h, &Ty::FnPtr(ps, Box::new(r)), &mut trial) {
                    slots = trial;
                }
            }
            let exp = if from_hint
                || (matches!(exp, Some(Ty::FnPtr(..)))
                    && !matches!(v.ty, Ty::FnPtr(..))
                    && tpl.has_params())
            {
                None
            } else {
                exp
            };
            if exp.is_none() {
                let mut trial = slots.clone();
                if match_template(tpl, &v.ty, &mut trial) {
                    if let (Ty::Param(j), Some(k)) = (tpl, self.defaulted_expr(&v)) {
                        if slots.get(*j as usize).is_some_and(|s| s.is_none()) {
                            literal_slots.push((*j as usize, k));
                        }
                    }
                    slots = trial;
                } else if let Ty::Ref(inner, m) = &v.ty {
                    // &[T; N] argument for a &[T] parameter
                    if let Ty::Array(e, _) = &**inner {
                        let as_slice = Ty::Ref(Box::new(Ty::Slice(e.clone())), *m);
                        let mut trial = slots.clone();
                        if match_template(tpl, &as_slice, &mut trial) {
                            slots = trial;
                        }
                    }
                }
            }
            out.push(v);
        }
        let mut final_slots = Vec::new();
        for (i, s) in slots.iter().enumerate() {
            match s {
                Some(t) => final_slots.push(t.clone()),
                None => return self.err(span, format!("cannot infer generic argument #{} here; specify it explicitly (e.g. `name<T>(...)`) or annotate the expected type", i + 1)),
            }
        }
        let mut coerced = Vec::new();
        for (i, v) in out.into_iter().enumerate() {
            let vs = v.span;
            let pt = self.ck.normalize(&param_tpls[i].subst(&final_slots), vs)?;
            coerced.push(self.coerce(v, &pt, vs)?);
        }
        Ok((coerced, final_slots))
    }

    // --------------------------------------------------------------- calls

    fn call(
        &mut self,
        callee: &ast::Expr,
        args: &[ast::Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        if let E::Field(base, name, targs) = &callee.kind {
            // a value, or a constant or unit variant (`i32.MAX.checked_add(1)`)
            if matches!(
                self.path(base)?,
                None | Some(PathRes::Member(..))
                    | Some(PathRes::Def(Def::Const(_) | Def::Static(_), _, _))
            ) {
                return self.method_call(base, name, targs, args, expected, span);
            }
        }
        let Some(res) = self.path(callee)? else {
            if let E::Name(id, _) = &callee.kind {
                if self.lookup_local(&id.name).is_some() || self.is_capture(&id.name) {
                    return self.call_value(callee, args, span);
                }
                return Err(self.unknown_name(
                    callee.span,
                    format!("cannot find function `{}` in this scope", id.name),
                    &id.name,
                ));
            }
            return self.call_value(callee, args, span);
        };
        match res {
            PathRes::Def(Def::Fn(fid), targs, sp) => {
                self.fn_call(fid, targs, None, args, expected, span, sp)
            }
            PathRes::Def(Def::Variant(aid, idx), targs, _) => {
                self.variant_ctor(aid, idx, targs, args, expected, span, true)
            }
            PathRes::Def(Def::Intrinsic(i), targs, _) => {
                self.intrinsic(i, targs, args, expected, span)
            }
            PathRes::Type(Ty::Adt(aid, _)) | PathRes::GenericAdt(aid)
                if !self.ck.adts[aid as usize].is_enum() =>
            {
                Err(self.positional_struct(aid, span))
            }
            PathRes::Member(ty, gen, name, targs) => {
                if let Some((aid, idx, eargs)) = self.member_variant(&ty, gen, &name) {
                    if !targs.is_empty() {
                        return self.err(
                            name.span,
                            "generic arguments go on the enum type: `Enum<T>.Variant(...)`",
                        );
                    }
                    return self.variant_ctor(aid, idx, eargs, args, expected, span, true);
                }
                self.assoc_call(ty, gen, &name, targs, args, expected, span)
            }
            PathRes::Def(Def::Const(_) | Def::Static(_), _, _) => {
                self.err(callee.span, "this value is not callable")
            }
            _ => self.err(callee.span, "this is not a function"),
        }
    }

    /// Signature of a function as templates: impl generics are `Param(0..n_impl)`,
    /// the function's own generics follow. Includes `self` as the first parameter.
    pub fn signature(
        &mut self,
        fid: FnId,
        self_ty: Option<Ty>,
    ) -> Result<(Vec<Ty>, Ty, usize, usize)> {
        let f = &self.ck.fns[fid as usize];
        let decl = f.decl.clone();
        let module = f.module;
        let mut env = Env::default();
        let mut n_impl = 0;
        match f.owner {
            FnOwner::Impl(iid) => {
                let im = &self.ck.impls[iid as usize];
                n_impl = im.generics.len();
                for (i, g) in im.generics.iter().enumerate() {
                    env.names.insert(g.name.name.clone(), Ty::Param(i as u32));
                }
                env.self_ty = Some(im.self_ty.clone());
                env.cur_trait = im.trait_id.map(|t| (t, im.trait_args.clone()));
            }
            FnOwner::Trait(tid) => {
                env.self_ty = self_ty;
                let tg = &self.ck.traits[tid as usize].decl.generics.params;
                n_impl = tg.len();
                let params: Vec<Ty> = (0..n_impl as u32).map(Ty::Param).collect();
                for (g, t) in tg.iter().zip(&params) {
                    env.names.insert(g.name.name.clone(), t.clone());
                }
                env.cur_trait = Some((tid, params));
            }
            FnOwner::Free => {}
        }
        for (j, g) in decl.generics.params.iter().enumerate() {
            env.names
                .insert(g.name.name.clone(), Ty::Param((n_impl + j) as u32));
        }
        let mut params = Vec::new();
        if let Some((kind, _, _)) = decl.self_param {
            let st = env.self_ty.clone().unwrap();
            params.push(match kind {
                SelfKind::Value => st,
                SelfKind::Ref => Ty::reference(st, false),
                SelfKind::RefMut => Ty::reference(st, true),
            });
        }
        for p in &decl.params {
            params.push(self.ck.resolve_type(&p.ty, module, &env)?);
        }
        let ret = match &decl.ret {
            Some(ast::TypeExpr {
                kind: ast::TypeKind::Impl(_),
                ..
            }) => OPAQUE_RET,
            Some(t) => self.ck.resolve_type(t, module, &env)?,
            None => Ty::unit(),
        };
        Ok((params, ret, n_impl, decl.generics.params.len()))
    }

    #[allow(clippy::too_many_arguments)]
    fn fn_call(
        &mut self,
        fid: FnId,
        targs: Vec<Ty>,
        impl_args: Option<Vec<Ty>>,
        args: &[ast::Expr],
        expected: Option<&Ty>,
        span: Span,
        name_span: Span,
    ) -> Result<X> {
        self.invoke(
            fid,
            targs,
            impl_args,
            None,
            Vec::new(),
            args,
            expected,
            span,
            name_span,
        )
    }

    /// A `where` bound on the impl's parameters failed: if an untyped
    /// literal argument with another numeric type satisfies it, check again.
    #[allow(clippy::too_many_arguments)]
    fn retry_literal_for_bounds(
        &mut self,
        xs: &[X],
        slots: &[Ty],
        n_impl: usize,
        fn_generics: &[ast::GenericParam],
        outer: &[ast::GenericParam],
        module: ModId,
        span: Span,
        base: &Env,
    ) {
        for a in xs {
            let Some(key) = self.defaulted_expr(a) else {
                continue;
            };
            let lit_ty = match &a.ty {
                Ty::Ref(t, _) => (**t).clone(),
                t => t.clone(),
            };
            let Some(pos) = slots[n_impl..].iter().position(|s| *s == lit_ty) else {
                continue;
            };
            let candidates: Vec<Ty> = if lit_ty.is_int() {
                [
                    IntTy::I64,
                    IntTy::U64,
                    IntTy::Usize,
                    IntTy::Isize,
                    IntTy::U32,
                    IntTy::I16,
                    IntTy::U16,
                    IntTy::I8,
                    IntTy::U8,
                ]
                .into_iter()
                .map(Ty::Int)
                .collect()
            } else if lit_ty.is_float() {
                vec![Ty::Float(FloatTy::F32)]
            } else {
                Vec::new()
            };
            for c in candidates {
                let mut env = base.clone();
                for (k, g) in fn_generics.iter().enumerate() {
                    let t = if k == pos {
                        c.clone()
                    } else {
                        slots[n_impl + k].clone()
                    };
                    env.names.insert(g.name.name.clone(), t);
                }
                let args: Vec<Ty> = outer
                    .iter()
                    .filter_map(|g| env.names.get(&g.name.name).cloned())
                    .collect();
                if self
                    .ck
                    .check_bounds_in(outer, &args, module, span, env)
                    .is_ok()
                {
                    self.want_literal_type(key, &lit_ty, &c);
                    return;
                }
            }
        }
    }

    /// Call function `fid` with `pre` (already lowered receiver) + `args`.
    #[allow(clippy::too_many_arguments)]
    fn invoke(
        &mut self,
        fid: FnId,
        targs: Vec<Ty>,
        impl_args: Option<Vec<Ty>>,
        trait_self: Option<Ty>,
        pre: Vec<X>,
        args: &[ast::Expr],
        expected: Option<&Ty>,
        span: Span,
        name_span: Span,
    ) -> Result<X> {
        // (calls the compiler makes up, e.g. `v.iter()` for `for x in v`,
        // have no name of their own: `name_span` is the whole span)
        if name_span != span {
            self.ck
                .record_ref(name_span, self.ck.fns[fid as usize].decl.name.span);
        }
        let f = &self.ck.fns[fid as usize];
        let fname = f.decl.name.name.clone();
        let is_unsafe = f.decl.is_unsafe;
        let is_extern = f.decl.body.is_none();
        let variadic = f.decl.variadic;
        let fmodule = f.module;
        if f.vis != Vis::Pub && fmodule != self.module {
            return self.err(name_span, format!("function `{fname}` is private"));
        }
        let fn_generics = f.decl.generics.params.clone();
        if is_unsafe {
            self.require_unsafe(span, &format!("calling unsafe function `{fname}`"))?;
        }
        let (params, ret, n_impl, n_fn) = self.signature(fid, trait_self.clone())?;
        let n_args = pre.len() + args.len();
        if (!variadic && n_args != params.len()) || (variadic && n_args < params.len()) {
            let decl = &self.ck.fns[fid as usize].decl;
            let is_method = decl.self_param.is_some() && !pre.is_empty();
            let (what, want, got) = if is_method {
                (
                    format!("method `{fname}`"),
                    params.len() - pre.len(),
                    args.len(),
                )
            } else {
                (format!("function `{fname}`"), params.len(), n_args)
            };
            let msg = if variadic {
                Self::arg_count_msg(&what, want, got).replacen(" argument", " or more argument", 1)
            } else {
                Self::arg_count_msg(&what, want, got)
            };
            return Err(Diagnostic::new(span, msg)
                .note(decl.name.span, format!("`{fname}` is defined here")));
        }
        if !targs.is_empty() && targs.len() != n_fn {
            return self.err(
                name_span,
                format!(
                    "function `{fname}` expects {n_fn} generic argument(s), found {}",
                    targs.len()
                ),
            );
        }
        let mut slots: Vec<Option<Ty>> = match impl_args {
            Some(ia) => ia.into_iter().map(Some).collect(),
            None => vec![None; n_impl],
        };
        if targs.is_empty() {
            slots.extend(std::iter::repeat_n(None, n_fn));
        } else {
            slots.extend(targs.into_iter().map(Some));
        }
        let (fixed_args, extra) = if variadic {
            args.split_at(params.len() - pre.len())
        } else {
            (args, &[][..])
        };
        self.arg_hints = self.fn_bound_hints(fid, &params, n_impl, trait_self.clone());
        let (mut xs, slots) = self
            .infer_args(
                n_impl + n_fn,
                slots,
                &params,
                &ret,
                pre,
                fixed_args,
                expected,
                span,
            )
            .map_err(|d| self.explain_infer(d, fid, n_impl))?;
        for a in extra {
            let v = self.expr(a, None)?;
            let v = match &v.ty {
                Ty::Int(it) if it.bits(self.ck.target.ptr_bits) < 32 => {
                    let t = if it.signed() {
                        Ty::Int(IntTy::I32)
                    } else {
                        Ty::Int(IntTy::U32)
                    };
                    let vs = v.span;
                    x(K::Cast(Box::new(v), t.clone()), t, vs)
                }
                Ty::Float(FloatTy::F32) => {
                    let vs = v.span;
                    x(
                        K::Cast(Box::new(v), Ty::Float(FloatTy::F64)),
                        Ty::Float(FloatTy::F64),
                        vs,
                    )
                }
                Ty::Int(_) | Ty::Float(_) | Ty::Ptr(_) | Ty::Bool => v,
                t => {
                    return self.err(
                        a.span,
                        format!(
                            "type `{}` cannot be passed as a C variadic argument",
                            self.ts(t)
                        ),
                    )
                }
            };
            xs.push(v);
        }
        let opaque = ret == OPAQUE_RET;
        let ret = if opaque {
            ret
        } else {
            self.ck.normalize(&ret.subst(&slots), span)?
        };
        if is_extern {
            let sym = self.ck.declare_extern(fid)?;
            return Ok(x(K::Call(sym, xs), ret, span));
        }
        // bounds on the function's own generic parameters
        let mut base = Env::default();
        if let FnOwner::Impl(iid) = self.ck.fns[fid as usize].owner {
            let im = &self.ck.impls[iid as usize];
            for (g, t) in im.generics.iter().zip(&slots[..n_impl]) {
                base.names.insert(g.name.name.clone(), t.clone());
            }
            base.self_ty = Some(im.self_ty.subst(&slots[..n_impl]));
        }
        if let FnOwner::Trait(tid) = self.ck.fns[fid as usize].owner {
            let tg = self.ck.traits[tid as usize].decl.generics.params.clone();
            for (g, t) in tg.iter().zip(&slots[..n_impl]) {
                base.names.insert(g.name.name.clone(), t.clone());
            }
            base.self_ty = trait_self.clone();
        }
        // `where` bounds on the impl's parameters
        let outer = self.ck.fns[fid as usize].decl.generics.outer.clone();
        if !outer.is_empty() {
            let mut env = base.clone();
            for (g, t) in fn_generics.iter().zip(&slots[n_impl..]) {
                env.names.insert(g.name.name.clone(), t.clone());
            }
            let mut args = Vec::new();
            for g in &outer {
                match env.names.get(&g.name.name) {
                    Some(t) => args.push(t.clone()),
                    None => {
                        return self.err(
                            g.name.span,
                            format!(
                                "`where` clause names unknown type parameter `{}`",
                                g.name.name
                            ),
                        )
                    }
                }
            }
            if let Err(d) = self.ck.check_bounds_in(&outer, &args, fmodule, span, env) {
                self.retry_literal_for_bounds(
                    &xs,
                    &slots,
                    n_impl,
                    &fn_generics,
                    &outer,
                    fmodule,
                    span,
                    &base,
                );
                return Err(d);
            }
        }
        if let Err(mut d) =
            self.ck
                .check_bounds_in(&fn_generics, &slots[n_impl..], fmodule, span, base.clone())
        {
            // a bound of a compiler helper (`fmt__display`): about the
            // user's call, not the helper
            if self.ck.is_internal_fn(fid) {
                d.notes.clear();
                if let Some(i) = d.message.find(" (required by `") {
                    d.message.truncate(i);
                }
                let t = slots.get(n_impl).map(|t| self.ts(t)).unwrap_or_default();
                match self.ck.fns[fid as usize].decl.name.name.as_str() {
                    "fmt__float" => {
                        d = Diagnostic::new(span, format!("a precision (`{{:.2}}`) is for numbers, but this argument is `{t}`"));
                    }
                    "fmt__radix" => {
                        d = Diagnostic::new(span, format!("`{{:x}}`, `{{:X}}`, `{{:b}}` and `{{:o}}` are for integers, but this argument is `{t}`"));
                    }
                    _ => {}
                }
            }
            // an untyped literal argument (`m.get(&10)`) may just need another
            // numeric type: if one satisfies the bounds, check again with it
            for a in &xs {
                let Some(key) = self.defaulted_expr(a) else {
                    continue;
                };
                let lit_ty = match &a.ty {
                    Ty::Ref(t, _) => (**t).clone(),
                    t => t.clone(),
                };
                let Some(pos) = slots[n_impl..].iter().position(|s| *s == lit_ty) else {
                    continue;
                };
                let candidates: Vec<Ty> = if lit_ty.is_int() {
                    [
                        IntTy::I64,
                        IntTy::U64,
                        IntTy::Usize,
                        IntTy::Isize,
                        IntTy::U32,
                        IntTy::I16,
                        IntTy::U16,
                        IntTy::I8,
                        IntTy::U8,
                    ]
                    .into_iter()
                    .map(Ty::Int)
                    .collect()
                } else if lit_ty.is_float() {
                    vec![Ty::Float(FloatTy::F32)]
                } else {
                    Vec::new()
                };
                for c in candidates {
                    let mut trial = slots[n_impl..].to_vec();
                    trial[pos] = c.clone();
                    if self
                        .ck
                        .check_bounds_in(&fn_generics, &trial, fmodule, span, base.clone())
                        .is_ok()
                    {
                        self.want_literal_type(key, &lit_ty, &c);
                        break;
                    }
                }
            }
            return Err(d);
        }
        let self_ty = match self.ck.fns[fid as usize].owner {
            FnOwner::Trait(_) => trait_self,
            _ => None,
        };
        let key = FnKey {
            fid,
            targs: slots,
            self_ty,
        };
        let name = self.ck.instance(key.clone());
        // where user code first calls a standard library instance (its
        // borrow errors are reported there)
        if !self.ck.modules[self.module as usize].is_std {
            self.ck.call_sites.entry(name.clone()).or_insert(span);
        }
        if self.ck.fns[fid as usize].decl.is_async {
            let ptys: Vec<Ty> = xs.iter().map(|a| a.ty.clone()).collect();
            let frame = self.ck.frame_for(&key, &name, ret, ptys);
            return Ok(x(
                K::Intrinsic(xir::Intrinsic::MakeFrame(frame), xs),
                Ty::Frame(frame),
                span,
            ));
        }
        let ret = if opaque {
            self.ck.opaque_ty(&key, &name, span)?
        } else {
            ret
        };
        Ok(x(K::Call(name, xs), ret, span))
    }

    /// `Type.function(...)`
    #[allow(clippy::too_many_arguments)]
    /// Is `name` an associated function of some impl or trait (so that
    /// `Type.name` can mean it)?
    fn has_assoc_fn(&self, _ty: &Ty, _gen: Option<AdtId>, name: &str) -> bool {
        self.ck.impls.iter().any(|im| im.methods.contains_key(name))
            || self
                .ck
                .traits
                .iter()
                .any(|t| t.decl.methods.iter().any(|m| m.name.name == name))
    }

    fn assoc_call(
        &mut self,
        ty: Ty,
        gen: Option<AdtId>,
        name: &Ident,
        targs: Vec<Ty>,
        args: &[ast::Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        // inherent impls first
        for iid in 0..self.ck.impls.len() {
            let im = &self.ck.impls[iid];
            if im.trait_id.is_some() {
                continue;
            }
            let Some(&fid) = im.methods.get(&name.name) else {
                continue;
            };
            if !self.ck.impl_visible(iid, self.module) {
                continue;
            }
            let impl_args = match gen {
                Some(aid) => {
                    if !matches!(&im.self_ty, Ty::Adt(id, _) if *id == aid) {
                        continue;
                    }
                    None
                }
                None => match self.ck.match_impl(iid as ImplId, &ty) {
                    Some(a) => Some(a),
                    None => continue,
                },
            };
            if let Some(ia) = &impl_args {
                let generics = self.ck.impls[iid].generics.clone();
                let module = self.ck.impls[iid].module;
                self.ck.check_bounds(&generics, ia, module, span)?;
            }
            return self.invoke(
                fid,
                targs,
                impl_args,
                None,
                Vec::new(),
                args,
                expected,
                span,
                name.span,
            );
        }
        // trait methods called as `Type.method(receiver, ...)`
        if gen.is_none() {
            if let Some((fid, impl_args, trait_self)) = self.find_trait_method(&ty, &name.name) {
                return self.invoke(
                    fid,
                    targs,
                    impl_args,
                    trait_self,
                    Vec::new(),
                    args,
                    expected,
                    span,
                    name.span,
                );
            }
        }
        let tname = match gen {
            Some(id) => self.ck.adts[id as usize].name.clone(),
            None => self.ts(&ty),
        };
        self.err(
            name.span,
            format!(
                "no function or variant named `{}` found for type `{tname}`",
                name.name
            ),
        )
    }

    /// Search trait impls (and trait default methods) for `name` on `ty`.
    fn find_trait_method(
        &mut self,
        ty: &Ty,
        name: &str,
    ) -> Option<(FnId, Option<Vec<Ty>>, Option<Ty>)> {
        let mut found = Vec::new();
        for iid in 0..self.ck.impls.len() {
            let Some(tid) = self.ck.impls[iid].trait_id else {
                continue;
            };
            let declares = self.ck.traits[tid as usize]
                .decl
                .methods
                .iter()
                .any(|m| m.name.name == name);
            if !declares {
                continue;
            }
            let Some(args) = self.ck.match_impl(iid as ImplId, ty) else {
                continue;
            };
            if let Some(&fid) = self.ck.impls[iid].methods.get(name) {
                found.push((fid, Some(args), None));
            } else if let Some(&fid) = self.ck.traits[tid as usize].defaults.get(name) {
                let targs = self.ck.impls[iid]
                    .trait_args
                    .iter()
                    .map(|t| t.subst(&args))
                    .collect();
                found.push((fid, Some(targs), Some(ty.clone())));
            }
        }
        if found.len() > 1 {
            // one type implementing a generic trait several times
            // (`Convert<f64>` and `Convert<bool>`): the expected result decides
            if let Some(want) = self.method_expected.clone() {
                let mut keep = Vec::new();
                for c in &found {
                    let Ok((_, ret, n_impl, _)) = self.signature(c.0, c.2.clone()) else {
                        continue;
                    };
                    let mut args = c.1.clone().unwrap_or_default();
                    args.truncate(n_impl);
                    if args.len() < n_impl {
                        continue;
                    }
                    let r = ret.subst(&args);
                    if r.has_params() {
                        continue;
                    }
                    if self.ck.normalize(&r, Span::default()).ok() == Some(want.clone()) {
                        keep.push(c.clone());
                    }
                }
                if keep.len() == 1 {
                    return keep.pop();
                }
            }
        }
        found.into_iter().next()
    }

    fn find_method(&mut self, ty: &Ty, name: &str) -> Option<(FnId, Option<Vec<Ty>>, Option<Ty>)> {
        for iid in 0..self.ck.impls.len() {
            if self.ck.impls[iid].trait_id.is_some() {
                continue;
            }
            let Some(&fid) = self.ck.impls[iid].methods.get(name) else {
                continue;
            };
            if !self.ck.impl_visible(iid, self.module) {
                continue;
            }
            if let Some(args) = self.ck.match_impl(iid as ImplId, ty) {
                return Some((fid, Some(args), None));
            }
        }
        self.find_trait_method(ty, name)
    }

    /// Is there a method `name` on `ty` or behind its references?
    fn method_on_refs(&mut self, ty: &Ty, name: &str) -> bool {
        let mut t = ty.clone();
        loop {
            if self.method_exists(&t, name) {
                return true;
            }
            if let Ty::Array(e, _) = &t {
                if self.method_exists(&Ty::Slice(e.clone()), name) {
                    return true;
                }
            }
            match t {
                Ty::Ref(inner, _) => t = *inner,
                _ => return false,
            }
        }
    }

    /// `T.Target` if `t` implements `Deref`.
    fn deref_target(&mut self, t: &Ty, span: Span) -> Option<Ty> {
        let tid = self.prelude_trait("Deref")?;
        if !self.ck.implements(t, tid) {
            return None;
        }
        self.ck
            .project(t, Some((tid, Vec::new())), "Target", span)
            .ok()
    }

    fn method_exists(&mut self, ty: &Ty, name: &str) -> bool {
        self.find_method(ty, name).is_some()
    }

    fn method_call(
        &mut self,
        base: &ast::Expr,
        name: &Ident,
        targs_ast: &[ast::TypeExpr],
        args: &[ast::Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        let targs: Vec<Ty> = targs_ast
            .iter()
            .map(|t| self.ck.resolve_type(t, self.module, &self.env))
            .collect::<Result<_>>()?;
        let recv = match self.place(base)? {
            Some((p, t)) => Recv::Place(p, t),
            None => Recv::Value(self.expr(base, None)?),
        };
        let recv_ty = match &recv {
            Recv::Place(_, t) => t.clone(),
            Recv::Value(v) => v.ty.clone(),
        };
        // builtin `.len()` on arrays, slices and strings
        if name.name == "len"
            && args.is_empty()
            && matches!(recv_ty.deref_all(), Ty::Array(..) | Ty::Slice(_) | Ty::Str)
        {
            let (p, t) = self.recv_place(recv, span);
            let (p, t) = self.autoderef(p, t, span);
            if let Ty::Array(_, n) = t {
                return Ok(x(K::Int(n as i128), Ty::Int(IntTy::Usize), span));
            }
            let r = x(K::Borrow(p, false), Ty::reference(t, false), span);
            return Ok(x(
                K::Intrinsic(xir::Intrinsic::Len, vec![r]),
                Ty::Int(IntTy::Usize),
                span,
            ));
        }
        // arrays get the methods of slices: `arr.iter()`
        let mut recv = recv;
        let mut recv_ty = recv_ty;
        if let Ty::Array(elem, _) = recv_ty.deref_all().clone() {
            let st = Ty::Slice(elem.clone());
            if !self.method_exists(recv_ty.deref_all(), &name.name) {
                if let Some((fid, _, _)) = self.find_method(&st, &name.name) {
                    let m = self.ck.fns[fid as usize].decl.self_param.map(|s| s.0)
                        == Some(SelfKind::RefMut);
                    let (mut p, mut t) = self.recv_place(recv, span);
                    while let Ty::Ref(..) = t.clone() {
                        let (np, nt) = self.deref_place(p, &t, span);
                        p = np;
                        t = nt;
                    }
                    if m {
                        p = self.mut_place(p)?;
                        self.note_mut(&p);
                    }
                    let aref = x(K::Borrow(p, m), Ty::reference(t, m), base.span);
                    let sref = x(
                        K::ArrayToSlice(Box::new(aref)),
                        Ty::reference(st.clone(), m),
                        base.span,
                    );
                    recv_ty = sref.ty.clone();
                    recv = Recv::Value(sref);
                }
            }
        }
        // `fut.poll(cx)` on an async fn's future
        if let Ty::Frame(fid) = recv_ty.deref_all().clone() {
            if name.name == "poll" {
                self.require_unsafe(span, "polling a future (it must not move afterwards)")?;
                let fr = &self.ck.frames[fid as usize];
                let (sym, out) = (fr.name.clone(), fr.output.clone());
                let Some(pid) = self.ck.prelude_adt("Poll") else {
                    return self.err(span, "needs the prelude type `Poll`");
                };
                let Some(cid) = self.ck.prelude_adt("Context") else {
                    return self.err(span, "needs the prelude type `Context`");
                };
                if args.len() != 1 {
                    return self.err(span, "`poll` takes one argument: `&mut Context`");
                }
                let (mut p, mut t) = self.recv_place(recv, span);
                while let Ty::Ref(..) = t.clone() {
                    let (np, nt) = self.deref_place(p, &t, span);
                    p = np;
                    t = nt;
                }
                p = self.mut_place(p)?;
                self.note_mut(&p);
                let r = x(K::Borrow(p, true), Ty::reference(t, true), base.span);
                let c = self.expr_as(&args[0], &Ty::reference(Ty::Adt(cid, Vec::new()), true))?;
                return Ok(x(K::Call(sym, vec![r, c]), Ty::Adt(pid, vec![out]), span));
            }
        }
        // trait objects: `shape.area()` on `&dyn Shape`, `Box<dyn Shape>`
        {
            let mut dyn_tid = None;
            let mut boxed = false;
            let mut dyn_ty = None;
            match recv_ty.deref_all() {
                Ty::Dyn(d) => {
                    dyn_tid = d.trait_id();
                    dyn_ty = Some(Ty::Dyn(d.clone()));
                }
                Ty::Adt(aid, targs) if self.ck.adts[*aid as usize].name == "Box" => {
                    if let Some(Ty::Dyn(d)) = targs.first() {
                        boxed = true;
                        dyn_tid = d.trait_id();
                        dyn_ty = Some(Ty::Dyn(d.clone()));
                    }
                }
                _ => {}
            }
            if let (Some(tid), Some(dyn_ty)) = (dyn_tid, dyn_ty) {
                let (mut p, mut pt) = self.recv_place(recv, span);
                // down to the `dyn` place itself
                loop {
                    match pt.clone() {
                        Ty::Ref(..) => {
                            let (np, nt) = self.deref_place(p, &pt, span);
                            p = np;
                            pt = nt;
                        }
                        Ty::Adt(..) if boxed => {
                            // the box's contents: `*box.ptr`
                            let ptr_ty = Ty::Ptr(Box::new(dyn_ty.clone()));
                            let field = Place::Field(Box::new(p), 0);
                            let f = x(K::Use(field, UseKind::Copy), ptr_ty, span);
                            p = Place::Deref(Box::new(f));
                            pt = dyn_ty.clone();
                        }
                        _ => break,
                    }
                }
                let wants_mut = self.ck.dyn_methods(tid).iter().any(|(_, m)| {
                    m.name.name == name.name && m.self_param.map(|s| s.0) == Some(SelfKind::RefMut)
                });
                if wants_mut {
                    p = self.mut_place(p)?;
                    self.note_mut(&p);
                }
                let r = x(
                    K::Borrow(p, wants_mut),
                    Ty::reference(pt, wants_mut),
                    base.span,
                );
                return self.dyn_call(r, tid, name, args, span);
            }
        }
        let orig_recv_ty = recv_ty.clone();
        // methods of a `Deref` target: `string.trim()` (str), `boxed.area()`
        for _ in 0..8 {
            if self.method_on_refs(&recv_ty, &name.name) {
                break;
            }
            let base_t = recv_ty.deref_all().clone();
            let Some(target) = self.deref_target(&base_t, span) else {
                break;
            };
            let wants_mut = match self.find_method(&target, &name.name) {
                Some((fid, _, _)) => {
                    self.ck.fns[fid as usize].decl.self_param.map(|s| s.0) == Some(SelfKind::RefMut)
                }
                None => false,
            };
            let (tname, m) = if wants_mut {
                ("DerefMut", "deref_mut")
            } else {
                ("Deref", "deref")
            };
            let Some(tid) = self.prelude_trait(tname) else {
                break;
            };
            if wants_mut && self.ck.trait_impls_for(&base_t, tid).is_empty() {
                return self.err(
                    name.span,
                    format!(
                        "method `{}` needs `&mut self`, but `{}` does not implement `DerefMut`",
                        name.name,
                        self.ts(&base_t)
                    ),
                );
            }
            let (mut p, mut t) = self.recv_place(recv, span);
            while let Ty::Ref(..) = t.clone() {
                let (np, nt) = self.deref_place(p, &t, span);
                p = np;
                t = nt;
            }
            if wants_mut {
                p = self.mut_place(p)?;
                self.note_mut(&p);
            }
            let r = x(
                K::Borrow(p, wants_mut),
                Ty::reference(t.clone(), wants_mut),
                base.span,
            );
            let v = self.call_operator_with(tid, tname, m, ".", &t, None, vec![r], span)?;
            recv_ty = v.ty.clone();
            recv = Recv::Value(v);
        }
        // autoderef search
        let mut cand = recv_ty.clone();
        let mut depth = 0;
        self.method_expected = expected.cloned();
        let found = loop {
            // a reference receiver is first `&Self` itself, for `&self` and
            // `&mut self` methods of what it refers to (no auto-ref needed),
            // then `Self` for methods of the reference type
            if let Ty::Ref(inner, m) = &cand {
                let inner = (**inner).clone();
                let m = *m;
                if let Some(f) = self.find_method(&inner, &name.name) {
                    let kind = self.ck.fns[f.0 as usize].decl.self_param.map(|s| s.0);
                    if kind == Some(SelfKind::Ref) || (m && kind == Some(SelfKind::RefMut)) {
                        cand = inner;
                        depth += 1;
                        break Some(f);
                    }
                }
            }
            if let Some(m) = self.find_method(&cand, &name.name) {
                break Some(m);
            }
            match &cand {
                Ty::Ref(inner, _) => {
                    cand = (**inner).clone();
                    depth += 1;
                }
                _ => break None,
            }
        };
        self.method_expected = None;
        let Some((fid, impl_args, trait_self)) = found else {
            // `self.on_click(...)`: a field holding a closure or `fn`
            if let Some(v) = self.call_field(base, name, args, span)? {
                return Ok(v);
            }
            if let Ty::Adt(aid, _) = recv_ty.deref_all() {
                if self.ck.adts[*aid as usize]
                    .field_index(&name.name)
                    .is_some()
                {
                    return self.err(
                        name.span,
                        format!("`{}` is a field, not a method", name.name),
                    );
                }
            }
            let bare = recv_ty.deref_all().clone();
            if let Some(d) = self.ck.unmet_method_bound(&bare, &name.name, name.span) {
                return Err(d);
            }
            let mut chain = Vec::new();
            let mut t = orig_recv_ty.deref_all().clone();
            while chain.len() < 8 {
                match self.deref_target(&t, span) {
                    Some(n) => {
                        t = n.deref_all().clone();
                        chain.push(n);
                    }
                    None => break,
                }
            }
            return Err(self.no_method(name.span, orig_recv_ty.deref_all(), &chain, &name.name));
        };
        let decl = &self.ck.fns[fid as usize].decl;
        let Some((kind, _, _)) = decl.self_param else {
            let tn = self.ts(&cand);
            return self.err(
                name.span,
                format!(
                    "`{}` is an associated function, not a method; call it as `{tn}.{}(...)`",
                    name.name, name.name
                ),
            );
        };
        // build the receiver argument
        let recv_x = match kind {
            SelfKind::Value => {
                if depth == 0 {
                    match recv {
                        Recv::Place(p, t) => self.use_place(p, t, base.span),
                        Recv::Value(v) => v,
                    }
                } else {
                    let (mut p, mut t, d) = self.recv_place_deref(recv, depth, span);
                    for _ in 0..d {
                        let (np, nt) = self.deref_place(p, &t, span);
                        p = np;
                        t = nt;
                    }
                    if !self.ck.is_copy(&t) {
                        return self.err(
                            base.span,
                            format!(
                                "cannot move out of a borrowed `{}` to call `{}(self)`",
                                self.ts(&t),
                                name.name
                            ),
                        );
                    }
                    x(K::Use(p, UseKind::Copy), t, base.span)
                }
            }
            SelfKind::Ref | SelfKind::RefMut => {
                let m = kind == SelfKind::RefMut;
                let (mut p, mut t, d) = self.recv_place_deref(recv, depth, span);
                for _ in 0..d {
                    let (np, nt) = self.deref_place(p, &t, span);
                    p = np;
                    t = nt;
                }
                if m {
                    p = self.mut_place(p)?;
                    self.note_mut(&p);
                }
                x(K::Borrow(p, m), Ty::reference(t, m), base.span)
            }
        };
        if let Some(ia) = &impl_args {
            if let FnOwner::Impl(iid) = self.ck.fns[fid as usize].owner {
                let generics = self.ck.impls[iid as usize].generics.clone();
                let module = self.ck.impls[iid as usize].module;
                self.ck.check_bounds(&generics, ia, module, span)?;
            }
        }
        self.invoke(
            fid,
            targs,
            impl_args,
            trait_self,
            vec![recv_x],
            args,
            expected,
            span,
            name.span,
        )
    }

    /// Receiver place with `depth` pending dereferences; a reference rvalue
    /// is dereferenced in place instead of being stored in a temporary.
    fn recv_place_deref(&mut self, recv: Recv, depth: usize, span: Span) -> (Place, Ty, usize) {
        match recv {
            Recv::Value(v) if depth > 0 => {
                if let Ty::Ref(inner, _) = v.ty.clone() {
                    return (Place::Deref(Box::new(v)), *inner, depth - 1);
                }
                let (p, t) = self.recv_place(Recv::Value(v), span);
                (p, t, depth)
            }
            r => {
                let (p, t) = self.recv_place(r, span);
                (p, t, depth)
            }
        }
    }

    fn recv_place(&mut self, recv: Recv, _span: Span) -> (Place, Ty) {
        match recv {
            Recv::Place(p, t) => (p, t),
            Recv::Value(v) => {
                let t = v.ty.clone();
                (self.materialize(v), t)
            }
        }
    }

    fn intrinsic(
        &mut self,
        i: IntrinsicFn,
        targs: Vec<Ty>,
        args: &[ast::Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        let usize_t = Ty::Int(IntTy::Usize);
        let want = |cx: &Self, n: usize| -> Result<()> {
            if args.len() != n {
                return cx.err(span, Self::arg_count_msg("this intrinsic", n, args.len()));
            }
            Ok(())
        };
        match i {
            IntrinsicFn::SizeOf | IntrinsicFn::AlignOf => {
                want(self, 0)?;
                let [t] = &targs[..] else {
                    return self.err(span, "expected one generic argument, e.g. `size_of<T>()`");
                };
                self.check_sized(t, span)?;
                let k = if i == IntrinsicFn::SizeOf {
                    xir::Intrinsic::SizeOf(t.clone())
                } else {
                    xir::Intrinsic::AlignOf(t.clone())
                };
                Ok(x(K::Intrinsic(k, Vec::new()), usize_t, span))
            }
            IntrinsicFn::Trap => {
                want(self, 0)?;
                Ok(x(
                    K::Intrinsic(xir::Intrinsic::Trap, Vec::new()),
                    Ty::Never,
                    span,
                ))
            }
            IntrinsicFn::Asm => {
                want(self, 1)?;
                self.require_unsafe(span, "inline assembly")?;
                let E::Str(s) = &args[0].kind else {
                    return self.err(args[0].span, "`asm` expects a string literal");
                };
                let s = String::from_utf8(s.clone())
                    .map_err(|_| Diagnostic::new(args[0].span, "assembly must be valid UTF-8"))?;
                Ok(x(
                    K::Intrinsic(xir::Intrinsic::Asm(s), Vec::new()),
                    Ty::unit(),
                    span,
                ))
            }
            IntrinsicFn::PtrRead | IntrinsicFn::DropInPlace | IntrinsicFn::VolatileLoad => {
                want(self, 1)?;
                let what = if i == IntrinsicFn::DropInPlace {
                    "dropping through a raw pointer"
                } else {
                    "reading through a raw pointer"
                };
                self.require_unsafe(span, what)?;
                let exp = match (targs.first(), expected) {
                    (Some(t), _) => Some(Ty::Ptr(Box::new(t.clone()))),
                    (None, Some(t)) if i != IntrinsicFn::DropInPlace => {
                        Some(Ty::Ptr(Box::new(t.clone())))
                    }
                    _ => None,
                };
                let p = match &exp {
                    Some(t) => self.expr_as(&args[0], t)?,
                    None => self.expr(&args[0], None)?,
                };
                let Ty::Ptr(elem) = p.ty.clone() else {
                    return self.err(args[0].span, "expected a raw pointer");
                };
                // a trait object is dropped through its vtable
                if !(i == IntrinsicFn::DropInPlace && matches!(*elem, Ty::Dyn(_))) {
                    self.check_sized(&elem, span)?;
                }
                if i == IntrinsicFn::VolatileLoad {
                    if !self.ck.is_copy(&elem) {
                        return self.err(span, "`volatile_load` requires a copyable type");
                    }
                    Ok(x(
                        K::Intrinsic(xir::Intrinsic::VolatileLoad, vec![p]),
                        *elem,
                        span,
                    ))
                } else if i == IntrinsicFn::PtrRead {
                    Ok(x(
                        K::Intrinsic(xir::Intrinsic::PtrRead, vec![p]),
                        *elem,
                        span,
                    ))
                } else {
                    self.ck.ensure_drop(&elem);
                    Ok(x(
                        K::Intrinsic(xir::Intrinsic::DropInPlace(*elem), vec![p]),
                        Ty::unit(),
                        span,
                    ))
                }
            }
            IntrinsicFn::Syscall => {
                if args.is_empty() || args.len() > 7 {
                    return self.err(
                        span,
                        "`syscall` takes a system call number and up to 6 arguments",
                    );
                }
                self.require_unsafe(span, "a system call")?;
                let mut xs = Vec::new();
                for a in args {
                    let v = self.expr(a, Some(&usize_t))?;
                    if !(v.ty.is_int() || matches!(v.ty, Ty::Ptr(_))) {
                        return self.err(
                            a.span,
                            format!(
                                "system call arguments must be integers or raw pointers; found `{}`",
                                self.ts(&v.ty)
                            ),
                        );
                    }
                    xs.push(v);
                }
                Ok(x(
                    K::Intrinsic(xir::Intrinsic::Syscall, xs),
                    Ty::Int(IntTy::Isize),
                    span,
                ))
            }
            IntrinsicFn::Rebind => {
                // `rebind(r, source)`: the reference `r`, which the borrow checker
                // treats as pointing where `source` points (not into whatever `r`
                // was derived from). Unsafe: the caller promises that is true.
                want(self, 2)?;
                self.require_unsafe(span, "`rebind`")?;
                let r = self.expr(&args[0], expected)?;
                let s = self.expr(&args[1], None)?;
                if !matches!(r.ty, Ty::Ref(..)) || !matches!(s.ty, Ty::Ref(..)) {
                    return self.err(span, "`rebind` takes two references");
                }
                let t = r.ty.clone();
                Ok(x(K::Intrinsic(xir::Intrinsic::Rebind, vec![r, s]), t, span))
            }
            IntrinsicFn::OsArgc | IntrinsicFn::OsArgv => {
                want(self, 0)?;
                let (k, t) = if i == IntrinsicFn::OsArgc {
                    (xir::Intrinsic::OsArgc, usize_t)
                } else {
                    (
                        xir::Intrinsic::OsArgv,
                        Ty::Ptr(Box::new(Ty::Ptr(Box::new(Ty::Int(IntTy::U8))))),
                    )
                };
                Ok(x(K::Intrinsic(k, Vec::new()), t, span))
            }
            IntrinsicFn::Fence => {
                want(self, 0)?;
                Ok(x(
                    K::Intrinsic(xir::Intrinsic::Fence, Vec::new()),
                    Ty::unit(),
                    span,
                ))
            }
            IntrinsicFn::OverflowingAdd
            | IntrinsicFn::OverflowingSub
            | IntrinsicFn::OverflowingMul => {
                want(self, 2)?;
                let a = match targs.first() {
                    Some(t) => self.expr_as(&args[0], t)?,
                    None => self.expr(&args[0], None)?,
                };
                if !a.ty.is_int() {
                    return self.err(
                        args[0].span,
                        format!("expected an integer, found `{}`", self.ts(&a.ty)),
                    );
                }
                let t = a.ty.clone();
                let b = self.expr_as(&args[1], &t)?;
                let op = match i {
                    IntrinsicFn::OverflowingAdd => "add",
                    IntrinsicFn::OverflowingSub => "sub",
                    _ => "mul",
                };
                Ok(x(
                    K::Intrinsic(xir::Intrinsic::Overflowing(op), vec![a, b]),
                    Ty::Tuple(vec![t, Ty::Bool]),
                    span,
                ))
            }
            IntrinsicFn::AtomicLoad
            | IntrinsicFn::AtomicStore
            | IntrinsicFn::AtomicSwap
            | IntrinsicFn::AtomicAdd
            | IntrinsicFn::AtomicSub
            | IntrinsicFn::AtomicCas => {
                let n = match i {
                    IntrinsicFn::AtomicLoad => 1,
                    IntrinsicFn::AtomicCas => 3,
                    _ => 2,
                };
                want(self, n)?;
                self.require_unsafe(span, "atomic access through a raw pointer")?;
                let exp = targs.first().map(|t| Ty::Ptr(Box::new(t.clone())));
                let p = match &exp {
                    Some(t) => self.expr_as(&args[0], t)?,
                    None => self.expr(&args[0], None)?,
                };
                let Ty::Ptr(elem) = p.ty.clone() else {
                    return self.err(args[0].span, "expected a raw pointer");
                };
                let arith = matches!(i, IntrinsicFn::AtomicAdd | IntrinsicFn::AtomicSub);
                if !(elem.is_int() || (!arith && matches!(*elem, Ty::Ptr(_)))) {
                    return self.err(
                        span,
                        format!(
                            "atomics work on integers{}; found `{}`",
                            if arith { "" } else { " and raw pointers" },
                            self.ts(&elem)
                        ),
                    );
                }
                let mut xs = vec![p];
                for a in &args[1..] {
                    xs.push(self.expr_as(a, &elem)?);
                }
                let (k, ty) = match i {
                    IntrinsicFn::AtomicLoad => (xir::Intrinsic::AtomicLoad, *elem),
                    IntrinsicFn::AtomicStore => (xir::Intrinsic::AtomicStore, Ty::unit()),
                    IntrinsicFn::AtomicSwap => (xir::Intrinsic::AtomicRmw("xchg"), *elem),
                    IntrinsicFn::AtomicAdd => (xir::Intrinsic::AtomicRmw("add"), *elem),
                    IntrinsicFn::AtomicSub => (xir::Intrinsic::AtomicRmw("sub"), *elem),
                    _ => (xir::Intrinsic::AtomicCas, *elem),
                };
                Ok(x(K::Intrinsic(k, xs), ty, span))
            }
            IntrinsicFn::PtrWrite | IntrinsicFn::VolatileStore => {
                want(self, 2)?;
                self.require_unsafe(span, "writing through a raw pointer")?;
                let exp = targs.first().map(|t| Ty::Ptr(Box::new(t.clone())));
                let p = match &exp {
                    Some(t) => self.expr_as(&args[0], t)?,
                    None => self.expr(&args[0], None)?,
                };
                let Ty::Ptr(elem) = p.ty.clone() else {
                    return self.err(args[0].span, "expected a raw pointer");
                };
                let v = self.expr_as(&args[1], &elem)?;
                let k = if i == IntrinsicFn::VolatileStore {
                    xir::Intrinsic::VolatileStore
                } else {
                    xir::Intrinsic::PtrWrite
                };
                Ok(x(K::Intrinsic(k, vec![p, v]), Ty::unit(), span))
            }
            IntrinsicFn::Forget => {
                want(self, 1)?;
                // leaking a value skips its destructor; scoped threads rely on
                // their handles being joined on drop, so this must be explicit
                self.require_unsafe(span, "`forget` (skipping a destructor)")?;
                let v = self.expr(&args[0], targs.first())?;
                Ok(x(
                    K::Intrinsic(xir::Intrinsic::Forget, vec![v]),
                    Ty::unit(),
                    span,
                ))
            }
            IntrinsicFn::SliceFromRaw | IntrinsicFn::SliceFromRawMut | IntrinsicFn::StrFromRaw => {
                want(self, 2)?;
                self.require_unsafe(span, "building a slice from a raw pointer")?;
                let mutable = i == IntrinsicFn::SliceFromRawMut;
                let exp_ptr = match (i, expected, targs.first()) {
                    (IntrinsicFn::StrFromRaw, _, _) => Some(Ty::Ptr(Box::new(Ty::Int(IntTy::U8)))),
                    (_, _, Some(t)) => Some(Ty::Ptr(Box::new(t.clone()))),
                    (_, Some(Ty::Ref(inner, _)), _) => match &**inner {
                        Ty::Slice(t) => Some(Ty::Ptr(t.clone())),
                        _ => None,
                    },
                    _ => None,
                };
                let p = match &exp_ptr {
                    Some(t) => self.expr_as(&args[0], t)?,
                    None => self.expr(&args[0], None)?,
                };
                let Ty::Ptr(elem) = p.ty.clone() else {
                    return self.err(args[0].span, "expected a raw pointer");
                };
                let len = self.expr_as(&args[1], &usize_t)?;
                let ty = if i == IntrinsicFn::StrFromRaw {
                    Ty::reference(Ty::Str, false)
                } else {
                    Ty::reference(Ty::Slice(elem), mutable)
                };
                Ok(x(
                    K::Intrinsic(xir::Intrinsic::MakeFat, vec![p, len]),
                    ty,
                    span,
                ))
            }
        }
    }

    // ----------------------------------------------------------- operators

    fn unary(
        &mut self,
        op: UnOp,
        inner: &ast::Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        if op == UnOp::Neg {
            if let E::Int(v, suffix) = &inner.kind {
                let lit = self.int_lit_signed(-(*v as i128), suffix.as_deref(), expected, span)?;
                return Ok(lit);
            }
        }
        let v = self.expr(inner, expected)?;
        if op == UnOp::Neg && self.overloadable(BinOp::Sub, &v.ty) {
            let t = v.ty.clone();
            return self.call_operator("Neg", "neg", "-", &t, vec![v], span);
        }
        let ok = match op {
            UnOp::Neg => matches!(v.ty, Ty::Float(_)) || matches!(v.ty, Ty::Int(it) if it.signed()),
            UnOp::Not => v.ty == Ty::Bool || v.ty.is_int(),
        };
        if !ok {
            let sym = if op == UnOp::Neg { "-" } else { "!" };
            return self.err(
                span,
                format!("cannot apply unary `{sym}` to type `{}`", self.ts(&v.ty)),
            );
        }
        let ty = v.ty.clone();
        Ok(x(K::Unary(op, Box::new(v)), ty, span))
    }

    fn int_lit_signed(
        &mut self,
        v: i128,
        suffix: Option<&str>,
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        if let Some(Ty::Float(f)) = expected {
            if suffix.is_none() {
                return self.err(
                    span,
                    format!(
                        "expected `{}`, found an integer literal; write `{}.0`",
                        if *f == FloatTy::F32 { "f32" } else { "f64" },
                        v
                    ),
                );
            }
        }
        if let Some(s) = suffix {
            if s == "f32" || s == "f64" {
                let f = if s == "f32" {
                    FloatTy::F32
                } else {
                    FloatTy::F64
                };
                return Ok(x(K::Float(v as f64), Ty::Float(f), span));
            }
        }
        let lit = self.int_lit(v, suffix, expected, span)?;
        if let Ty::Int(it) = lit.ty {
            if !it.signed() {
                return self.err(span, format!("cannot negate unsigned type `{}`", it.name()));
            }
        }
        Ok(lit)
    }

    fn binary(
        &mut self,
        op: BinOp,
        a: &ast::Expr,
        b: &ast::Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        if matches!(op, BinOp::And | BinOp::Or) {
            let l = self.expr_as(a, &Ty::Bool)?;
            let r = self.expr_as(b, &Ty::Bool)?;
            return Ok(x(K::Binary(op, Box::new(l), Box::new(r)), Ty::Bool, span));
        }
        let arith_expected = if op.is_comparison() {
            None
        } else {
            expected.filter(|t| t.is_numeric())
        };
        let (l, r) = if matches!(op, BinOp::Shl | BinOp::Shr) {
            let l = self.expr(a, arith_expected)?;
            let r = self.expr(b, None)?;
            (l, r)
        } else if untyped_literal(a) && !untyped_literal(b) {
            let r = self.expr(b, arith_expected)?;
            let rt = r.ty.clone();
            let l = if matches!(rt, Ty::Ptr(_)) {
                self.expr(a, None)?
            } else {
                self.expr_as(a, &rt)?
            };
            (l, r)
        } else {
            // user types dispatch to the prelude's operator traits
            let l = match self.place(a)? {
                Some((p, t)) if op.is_comparison() && self.overloadable(op, &t) => {
                    let is_string = self.is_string(&t);
                    let lref = x(K::Borrow(p, false), Ty::reference(t, false), a.span);
                    return self
                        .overloaded_compare(op, lref, b, span)
                        .map_err(|d| self.string_compare_help(d, is_string, op, a, b));
                }
                Some((p, t)) => {
                    self.check_sized(&t, a.span)?;
                    self.use_place(p, t, a.span)
                }
                None => self.expr(a, arith_expected)?,
            };
            if self.overloadable(op, &l.ty) {
                if op.is_comparison() {
                    let is_string = self.is_string(&l.ty);
                    let lref = self.borrow_value(l, false);
                    return self
                        .overloaded_compare(op, lref, b, span)
                        .map_err(|d| self.string_compare_help(d, is_string, op, a, b));
                }
                return self.overloaded_arith(op, l, b, span);
            }
            // comparing two references compares what they refer to: `&x < &y`
            if let Ty::Ref(inner, _) = l.ty.clone() {
                let comparable =
                    inner.is_numeric() || *inner == Ty::Bool || self.overloadable(op, &inner);
                if op.is_comparison() && comparable {
                    let r = self.expr(b, Some(&l.ty))?;
                    if let Ty::Ref(rinner, _) = r.ty.clone() {
                        if rinner == inner {
                            if self.overloadable(op, &inner) {
                                let (tr, m) = match op {
                                    BinOp::Eq => ("Eq", "eq"),
                                    BinOp::Ne => ("Eq", "ne"),
                                    BinOp::Lt => ("Ord", "lt"),
                                    BinOp::Le => ("Ord", "le"),
                                    BinOp::Gt => ("Ord", "gt"),
                                    _ => ("Ord", "ge"),
                                };
                                let lr = x(l.kind, Ty::reference(*inner.clone(), false), l.span);
                                let rr = x(r.kind, Ty::reference(*inner.clone(), false), r.span);
                                return self.call_operator(
                                    tr,
                                    m,
                                    op.symbol(),
                                    &inner,
                                    vec![lr, rr],
                                    span,
                                );
                            }
                            let (ls, rs) = (l.span, r.span);
                            let lv = x(
                                K::Use(Place::Deref(Box::new(l)), UseKind::Copy),
                                *inner.clone(),
                                ls,
                            );
                            let rv = x(
                                K::Use(Place::Deref(Box::new(r)), UseKind::Copy),
                                *inner.clone(),
                                rs,
                            );
                            return Ok(x(
                                K::Binary(op, Box::new(lv), Box::new(rv)),
                                Ty::Bool,
                                span,
                            ));
                        }
                    }
                    let d = Diagnostic::new(
                        span,
                        format!(
                            "cannot compare `{}` with `{}`",
                            self.ts(&l.ty),
                            self.ts(&r.ty)
                        ),
                    );
                    return Err(self.deref_operand_help(d, op, &l, &r));
                }
            }
            let lt = l.ty.clone();
            let r = match &lt {
                Ty::Ptr(_) if matches!(op, BinOp::Add | BinOp::Sub) => {
                    self.expr(b, Some(&Ty::Int(IntTy::Usize)))?
                }
                _ => match match self.defaulted_expr(&l) {
                    // `i < v.len()` with `i` from a literal: `i` becomes `usize`
                    Some(k) => {
                        let r = self.expr(b, Some(&lt))?;
                        if r.ty != lt && !r.ty.is_never() {
                            let found = r.ty.clone();
                            self.want_literal_type(k, &lt, &found);
                        }
                        self.coerce(r, &lt, b.span)
                    }
                    None => self.expr_as(b, &lt),
                } {
                    Ok(r) => r,
                    // `r + 1` with `r: &i32`: the reference needs `*`
                    Err(mut d) if matches!(lt, Ty::Ref(..)) => {
                        d.helps.clear();
                        if let Ty::Ref(inner, _) = &lt {
                            let inner_s = self.ts(inner);
                            if d.message.ends_with(&format!("found `{inner_s}`")) {
                                d.message = format!(
                                    "cannot apply `{}` to `{}` and `{inner_s}`",
                                    op.symbol(),
                                    self.ts(&lt)
                                );
                                d.span = span;
                            }
                        }
                        if let (Some(lc), Some(rc)) =
                            (self.ck.snippet(l.span), self.ck.snippet(b.span))
                        {
                            d = d.help(format!(
                                "the left side is a reference; dereference it: `*{lc} {} {rc}`",
                                op.symbol()
                            ));
                        }
                        return Err(d);
                    }
                    Err(d) => return Err(d),
                },
            };
            (l, r)
        };
        let (lt, rt) = (l.ty.clone(), r.ty.clone());
        if lt.is_never() || rt.is_never() {
            let ty = if op.is_comparison() {
                Ty::Bool
            } else if lt.is_never() {
                rt.clone()
            } else {
                lt.clone()
            };
            return Ok(x(K::Binary(op, Box::new(l), Box::new(r)), ty, span));
        }
        let bad = |cx: &Self| {
            let d = Diagnostic::new(
                span,
                format!(
                    "cannot apply `{}` to `{}` and `{}`",
                    op.symbol(),
                    cx.ts(&lt),
                    cx.ts(&rt)
                ),
            );
            let str_ref = Ty::reference(Ty::Str, false);
            Err::<X, _>(if op == BinOp::Add && lt == str_ref && rt == str_ref {
                match (cx.ck.snippet(a.span), cx.ck.snippet(b.span)) {
                    (Some(ac), Some(bc)) => d.help(format!(
                        "`+` appends to an owned `String`: `String.from({ac}) + {bc}`, or build one with `format(\"{{}}{{}}\", {ac}, {bc})`"
                    )),
                    _ => d.help("`+` appends to an owned `String`: start from `String.from(...)`, or use `format`"),
                }
            } else {
                d
            })
        };
        let ty = match op {
            BinOp::Add | BinOp::Sub if matches!(lt, Ty::Ptr(_)) => {
                if !rt.is_int() {
                    return bad(self);
                }
                lt.clone()
            }
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                if !lt.is_numeric() || lt != rt {
                    return bad(self);
                }
                lt.clone()
            }
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                if !(lt.is_int() || lt == Ty::Bool) || lt != rt {
                    return bad(self);
                }
                lt.clone()
            }
            BinOp::Shl | BinOp::Shr => {
                if !lt.is_int() || !rt.is_int() {
                    return bad(self);
                }
                lt.clone()
            }
            BinOp::Eq | BinOp::Ne => {
                if lt != rt {
                    return bad(self);
                }
                if is_str_ref(&lt) {
                    return self.str_eq(op, l, r, span);
                }
                if !(lt.is_numeric()
                    || lt == Ty::Bool
                    || matches!(lt, Ty::Ptr(_))
                    || self.is_fieldless_enum(&lt))
                {
                    return self.err(span, format!("`{}` cannot be compared with `{}`; compare fields or implement an `eq` method", self.ts(&lt), op.symbol()));
                }
                Ty::Bool
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if lt != rt || !(lt.is_numeric() || matches!(lt, Ty::Ptr(_))) {
                    return bad(self);
                }
                Ty::Bool
            }
            BinOp::And | BinOp::Or => unreachable!(),
        };
        Ok(x(K::Binary(op, Box::new(l), Box::new(r)), ty, span))
    }

    /// Does `op` on values of type `t` go through an operator trait?
    fn overloadable(&self, op: BinOp, t: &Ty) -> bool {
        match t {
            Ty::Adt(..) => !(self.is_fieldless_enum(t) && matches!(op, BinOp::Eq | BinOp::Ne)),
            Ty::Tuple(ts) => !ts.is_empty(),
            Ty::Array(..) => true,
            _ => false,
        }
    }

    /// Call operator-trait method `method` of prelude trait `trait_name` on `self_ty`.
    fn call_operator(
        &mut self,
        trait_name: &str,
        method: &str,
        symbol: &str,
        self_ty: &Ty,
        args: Vec<X>,
        span: Span,
    ) -> Result<X> {
        let Some(tid) = self.prelude_trait(trait_name) else {
            return self.err(
                span,
                format!("operator `{symbol}` needs the prelude trait `{trait_name}`"),
            );
        };
        // a binary operator picks the impl by its right operand: `Mul<f64>`
        let targs: Option<Vec<Ty>> = if args.len() == 2 && trait_name != "Eq" && trait_name != "Ord"
        {
            Some(vec![args[1].ty.clone()])
        } else {
            None
        };
        self.call_operator_with(tid, trait_name, method, symbol, self_ty, targs, args, span)
    }

    fn prelude_trait(&self, name: &str) -> Option<TraitId> {
        self.ck.prelude.and_then(|p| {
            match self.ck.modules[p as usize].scope.get(name).map(|b| b.def) {
                Some(Def::Trait(t)) => Some(t),
                _ => None,
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn call_operator_with(
        &mut self,
        _tid: TraitId,
        trait_name: &str,
        method: &str,
        symbol: &str,
        self_ty: &Ty,
        targs: Option<Vec<Ty>>,
        args: Vec<X>,
        span: Span,
    ) -> Result<X> {
        let tid = self.ck.prelude.and_then(|p| {
            match self.ck.modules[p as usize]
                .scope
                .get(trait_name)
                .map(|b| b.def)
            {
                Some(Def::Trait(t)) => Some(t),
                _ => None,
            }
        });
        let Some(tid) = tid else {
            return self.err(
                span,
                format!("operator `{symbol}` needs the prelude trait `{trait_name}`"),
            );
        };
        let Some((iid, iargs)) = self.ck.find_trait_impl_args(self_ty, tid, targs.as_deref())
        else {
            let tn = self.ts(self_ty);
            if let Some(ta) = &targs {
                if ta[0] != *self_ty {
                    let rn = self.ts(&ta[0]);
                    return Err(Diagnostic::new(
                        span,
                        format!("operator `{symbol}` is not defined for `{tn}` {symbol} `{rn}`"),
                    )
                    .help(format!("implement `{trait_name}<{rn}>` for `{tn}`")));
                }
            }
            let sig = match trait_name {
                "Eq" => format!("fn eq(&self, other: &{tn}) -> bool"),
                "Ord" => format!("fn cmp(&self, other: &{tn}) -> Ordering"),
                "Neg" => format!("fn neg(self) -> {tn}"),
                _ => format!("fn {method}(self, other: {tn}) -> {tn}"),
            };
            return Err(Diagnostic::new(span, format!("operator `{symbol}` is not defined for `{tn}`")).help(format!("implement `{trait_name}` for it: `impl {trait_name} for {tn} {{ {sig} {{ ... }} }}`")));
        };
        if let Some(&fid) = self.ck.impls[iid as usize].methods.get(method) {
            return self.invoke(
                fid,
                Vec::new(),
                Some(iargs),
                None,
                args,
                &[],
                None,
                span,
                span,
            );
        }
        let trait_args: Vec<Ty> = self.ck.impls[iid as usize]
            .trait_args
            .iter()
            .map(|t| t.subst(&iargs))
            .collect();
        match self.ck.traits[tid as usize].defaults.get(method).copied() {
            Some(fid) => self.invoke(
                fid,
                Vec::new(),
                Some(trait_args),
                Some(self_ty.clone()),
                args,
                &[],
                None,
                span,
                span,
            ),
            None => self.err(
                span,
                format!("trait `{trait_name}` has no method `{method}`"),
            ),
        }
    }

    /// `a == b`, `a < b`, ... on user types: `Eq.eq(&a, &b)`, `Ord.lt(&a, &b)`, ...
    fn overloaded_compare(&mut self, op: BinOp, lref: X, b: &ast::Expr, span: Span) -> Result<X> {
        let Ty::Ref(t, _) = lref.ty.clone() else {
            unreachable!()
        };
        let t = *t;
        let rref = match self.place(b)? {
            Some((p, rt)) => x(K::Borrow(p, false), Ty::reference(rt, false), b.span),
            None => {
                let v = self.expr(b, Some(&t))?;
                self.borrow_value(v, false)
            }
        };
        let rref = self.coerce(rref, &Ty::reference(t.clone(), false), b.span)?;
        let (tr, m) = match op {
            BinOp::Eq => ("Eq", "eq"),
            BinOp::Ne => ("Eq", "ne"),
            BinOp::Lt => ("Ord", "lt"),
            BinOp::Le => ("Ord", "le"),
            BinOp::Gt => ("Ord", "gt"),
            _ => ("Ord", "ge"),
        };
        self.call_operator(tr, m, op.symbol(), &t, vec![lref, rref], span)
    }

    /// `a + b`, ... on user types: `Add.add(a, b)`, ... (operands are moved).
    fn overloaded_arith(&mut self, op: BinOp, l: X, b: &ast::Expr, span: Span) -> Result<X> {
        let t = l.ty.clone();
        let tname = match op {
            BinOp::Add => "Add",
            BinOp::Sub => "Sub",
            BinOp::Mul => "Mul",
            BinOp::Div => "Div",
            _ => "Rem",
        };
        // the right operand's expected type comes from the impls: with one
        // impl it is its `Rhs`; with several, the operand decides
        let rhs_tys: Vec<Ty> = match self.prelude_trait(tname) {
            Some(tid) => {
                let impls = self.ck.trait_impls_for(&t, tid);
                impls
                    .iter()
                    .filter_map(|(iid, args)| {
                        self.ck.impls[*iid as usize]
                            .trait_args
                            .first()
                            .map(|a| a.subst(args))
                    })
                    .collect()
            }
            None => Vec::new(),
        };
        let r = if rhs_tys.len() == 1 {
            self.expr_as(b, &rhs_tys[0])?
        } else if rhs_tys.is_empty() {
            self.expr_as(b, &t)?
        } else {
            let v = self.expr(b, None)?;
            if rhs_tys.contains(&v.ty) {
                v
            } else {
                // an untyped literal: the one candidate of its kind
                let same_kind: Vec<&Ty> = rhs_tys
                    .iter()
                    .filter(|c| (c.is_int() && v.ty.is_int()) || (c.is_float() && v.ty.is_float()))
                    .collect();
                if same_kind.len() == 1 && self.defaulted_expr(&v).is_some() {
                    let want = same_kind[0].clone();
                    self.expr_as(b, &want)?
                } else {
                    v
                }
            }
        };
        let (tr, m) = match op {
            BinOp::Add => ("Add", "add"),
            BinOp::Sub => ("Sub", "sub"),
            BinOp::Mul => ("Mul", "mul"),
            BinOp::Div => ("Div", "div"),
            BinOp::Rem => ("Rem", "rem"),
            _ => {
                return self.err(
                    span,
                    format!("operator `{}` cannot be overloaded", op.symbol()),
                )
            }
        };
        self.call_operator(tr, m, op.symbol(), &t, vec![l, r], span)
    }

    /// `a += b` on a user type: `AddAssign.add_assign(&mut a, b)` when it is
    /// implemented, otherwise `a = a + b` (for a move-only `a`, its value is
    /// taken out, combined and put back in place).
    fn compound_overloaded(
        &mut self,
        op: BinOp,
        p: Place,
        ty: Ty,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        span: Span,
    ) -> Result<X> {
        let (tname, method) = match op {
            BinOp::Add => ("AddAssign", "add_assign"),
            BinOp::Sub => ("SubAssign", "sub_assign"),
            BinOp::Mul => ("MulAssign", "mul_assign"),
            BinOp::Div => ("DivAssign", "div_assign"),
            BinOp::Rem => ("RemAssign", "rem_assign"),
            _ => return self.err(span, format!("`{}=` cannot be overloaded", op.symbol())),
        };
        if let Some(tid) = self.prelude_trait(tname) {
            let impls = self.ck.trait_impls_for(&ty, tid);
            if !impls.is_empty() {
                let rhs_tys: Vec<Ty> = impls
                    .iter()
                    .filter_map(|(iid, args)| {
                        self.ck.impls[*iid as usize]
                            .trait_args
                            .first()
                            .map(|a| a.subst(args))
                    })
                    .collect();
                let r = if rhs_tys.len() == 1 {
                    self.expr_as(rhs, &rhs_tys[0])?
                } else {
                    self.expr(rhs, None)?
                };
                let p = self.mut_place(p)?;
                self.note_mut(&p);
                let recv = x(
                    K::Borrow(p, true),
                    Ty::reference(ty.clone(), true),
                    lhs.span,
                );
                let rt = r.ty.clone();
                let sym = format!("{}=", op.symbol());
                let call = self.call_operator_with(
                    tid,
                    tname,
                    method,
                    &sym,
                    &ty,
                    Some(vec![rt]),
                    vec![recv, r],
                    span,
                )?;
                return Ok(self.coerce(call, &Ty::unit(), span)?);
            }
        }
        if self.ck.is_copy(&ty) {
            let cur = x(K::Use(p.clone(), UseKind::Copy), ty.clone(), lhs.span);
            let v = self.overloaded_arith(op, cur, rhs, span)?;
            return Ok(x(K::Assign(p, Box::new(v)), Ty::unit(), span));
        }
        // take the value out (bitwise), combine, and write the result back
        let p = self.mut_place(p)?;
        self.note_mut(&p);
        let ptr_ty = Ty::Ptr(Box::new(ty.clone()));
        let raw = |p: &Place| {
            let b = x(
                K::Borrow(p.clone(), true),
                Ty::reference(ty.clone(), true),
                lhs.span,
            );
            x(
                K::Cast(Box::new(b), ptr_ty.clone()),
                ptr_ty.clone(),
                lhs.span,
            )
        };
        let cur = x(
            K::Intrinsic(xir::Intrinsic::PtrRead, vec![raw(&p)]),
            ty.clone(),
            lhs.span,
        );
        let tmp = self.synthetic("old", ty.clone(), lhs.span);
        let use_tmp = x(
            K::Use(Place::Local(tmp), UseKind::Move),
            ty.clone(),
            lhs.span,
        );
        let v = self.overloaded_arith(op, use_tmp, rhs, span)?;
        let v = self.coerce(v, &ty, span)?;
        let write = x(
            K::Intrinsic(xir::Intrinsic::PtrWrite, vec![raw(&p), v]),
            Ty::unit(),
            span,
        );
        Ok(x(
            K::Block(xir::Block {
                stmts: vec![xir::Stmt::Let(tmp, cur), xir::Stmt::Expr(write)],
                tail: None,
                scope: Vec::new(),
            }),
            Ty::unit(),
            span,
        ))
    }

    fn is_fieldless_enum(&self, t: &Ty) -> bool {
        match t {
            Ty::Adt(id, _) => {
                let a = &self.ck.adts[*id as usize];
                a.is_enum() && a.variants.iter().all(|v| v.is_empty())
            }
            _ => false,
        }
    }

    /// `&str == &str` calls the prelude's `str_eq`.
    fn str_eq(&mut self, op: BinOp, l: X, r: X, span: Span) -> Result<X> {
        let Some(p) = self.ck.prelude else {
            return self.err(span, "string comparison requires the standard prelude");
        };
        let Some(Def::Fn(fid)) = self.ck.modules[p as usize]
            .scope
            .get("str_eq")
            .map(|b| b.def)
        else {
            return self.err(span, "string comparison requires `str_eq` in the prelude");
        };
        let name = self.ck.instance(FnKey {
            fid,
            targs: Vec::new(),
            self_ty: None,
        });
        let call = x(K::Call(name, vec![l, r]), Ty::Bool, span);
        if op == BinOp::Ne {
            return Ok(x(K::Unary(UnOp::Not, Box::new(call)), Ty::Bool, span));
        }
        Ok(call)
    }

    fn cast(&mut self, inner: &ast::Expr, target: Ty, span: Span) -> Result<X> {
        let exp = match &target {
            Ty::Int(_) | Ty::Float(_) if untyped_literal(inner) => Some(target.clone()),
            Ty::Ptr(_) if untyped_literal(inner) => Some(Ty::Int(IntTy::Usize)),
            _ => None,
        };
        let v = self.expr(inner, exp.as_ref())?;
        let from = v.ty.clone();
        let ok = match (&from, &target) {
            _ if from == target => true,
            (Ty::Int(_) | Ty::Float(_), Ty::Int(_) | Ty::Float(_)) => true,
            (Ty::Bool, Ty::Int(_)) => true,
            (Ty::Int(IntTy::U8), Ty::Bool) => false,
            (Ty::Ptr(_), Ty::Ptr(_)) => true,
            (Ty::Ptr(_), Ty::Int(IntTy::Usize | IntTy::Isize | IntTy::U64 | IntTy::I64)) => true,
            (Ty::Int(IntTy::Usize | IntTy::Isize | IntTy::U64 | IntTy::I64), Ty::Ptr(_)) => true,
            (Ty::Ref(a, _), Ty::Ptr(b)) => {
                let a = &**a;
                if a == &**b
                    || matches!(a, Ty::Array(e, _) | Ty::Slice(e) if **e == **b)
                    || (*a == Ty::Str && **b == Ty::Int(IntTy::U8))
                {
                    if from.is_fat_ref() {
                        return Ok(x(
                            K::Intrinsic(xir::Intrinsic::DataPtr, vec![v]),
                            target,
                            span,
                        ));
                    }
                    true
                } else {
                    false
                }
            }
            (Ty::Adt(..), Ty::Int(_)) if self.is_fieldless_enum(&from) => true,
            _ => false,
        };
        if !ok {
            return self.err(
                span,
                format!("cannot cast `{}` as `{}`", self.ts(&from), self.ts(&target)),
            );
        }
        Ok(x(K::Cast(Box::new(v), target.clone()), target, span))
    }

    // ------------------------------------------------------- control flow

    fn if_expr(
        &mut self,
        cond: &ast::Expr,
        then: &ast::Block,
        els: Option<&ast::Expr>,
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        // `if x is Pattern { ... }` with bindings lowers to a match
        if let E::Is(scrut, pat) = &cond.kind {
            if pattern_binds(pat) {
                return self.if_is(scrut, pat, then, els, expected, span);
            }
        }
        let c = self.expr_as(cond, &Ty::Bool)?;
        match els {
            None => {
                // used as a value (`let x = if c { 1 }`), it needs an `else`
                let as_value = !matches!(expected, Some(t) if t.is_unit());
                let t = if as_value {
                    let t = self.block(then, None)?;
                    if !t.ty.is_unit() && !t.ty.is_never() {
                        return Err(Diagnostic::new(
                            span,
                            format!(
                                "`if` may be missing an `else` clause: the `if` block has type `{}`, but without `else` the value is `()`",
                                self.ts(&t.ty)
                            ),
                        )
                        .help("add `else { ... }` with a value for the other case"));
                    }
                    t
                } else {
                    self.block(then, Some(&Ty::unit()))?
                };
                let t = self.coerce(t, &Ty::unit(), then.span)?;
                Ok(x(K::If(Box::new(c), Box::new(t), None), Ty::unit(), span))
            }
            Some(e) if expected.is_none() && block_is_untyped_literal(then) => {
                // `if c { 4 } else { n * 2 }`: let the typed branch decide
                let ev = self.expr(e, None)?;
                let ty = ev.ty.clone();
                let t = if ty.is_never() {
                    self.block(then, None)?
                } else {
                    self.block(then, Some(&ty))?
                };
                let ty = if ty.is_never() { t.ty.clone() } else { ty };
                let t = self.coerce(t, &ty, then.span)?;
                let ev = self.coerce(ev, &ty, e.span)?;
                Ok(x(
                    K::If(Box::new(c), Box::new(t), Some(Box::new(ev))),
                    ty,
                    span,
                ))
            }
            Some(e) => {
                let t = self.block(then, expected)?;
                let target = match expected {
                    Some(t) => Some(t.clone()),
                    None if t.ty.is_never() => None,
                    None => Some(t.ty.clone()),
                };
                let ev = self.expr(e, target.as_ref())?;
                let ty = match &target {
                    Some(t) => t.clone(),
                    None => ev.ty.clone(),
                };
                let t = self.coerce(t, &ty, then.span)?;
                let ev = self.coerce(ev, &ty, e.span)?;
                Ok(x(
                    K::If(Box::new(c), Box::new(t), Some(Box::new(ev))),
                    ty,
                    span,
                ))
            }
        }
    }

    fn if_is(
        &mut self,
        scrut: &ast::Expr,
        pat: &ast::Pattern,
        then: &ast::Block,
        els: Option<&ast::Expr>,
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        let (pre, p, sty) = self.scrutinee(scrut)?;
        // without `else`, as a value (`let x = if o is Some(v) { v }`): an error
        let as_value = els.is_none() && !matches!(expected, Some(t) if t.is_unit());
        let ty_target = if els.is_none() && !as_value {
            Some(Ty::unit())
        } else {
            expected.cloned()
        };
        self.push_scope();
        let mut binds = Vec::new();
        let xp = self.pattern(pat, &sty, BindMode::Value, &mut binds);
        let xp = match xp {
            Ok(p) => p,
            Err(e) => {
                self.pop_scope();
                return Err(e);
            }
        };
        for (n, id) in &binds {
            self.declare(n, *id);
        }
        let body = self.block(then, ty_target.as_ref());
        let scope = self.pop_scope();
        let body = body?;
        if as_value && !body.ty.is_unit() && !body.ty.is_never() {
            return Err(Diagnostic::new(
                span,
                format!(
                    "`if` may be missing an `else` clause: the `if` block has type `{}`, but without `else` the value is `()`",
                    self.ts(&body.ty)
                ),
            )
            .help("add `else { ... }` with a value for the other case"));
        }
        let ty_target = if els.is_none() {
            Some(Ty::unit())
        } else {
            ty_target
        };
        let ty = match (&ty_target, els) {
            (Some(t), _) => t.clone(),
            (None, _) if body.ty.is_never() => Ty::Never,
            (None, _) => body.ty.clone(),
        };
        let other = match els {
            Some(e) => {
                let target = if ty.is_never() {
                    None
                } else {
                    Some(ty.clone())
                };
                self.expr(e, target.as_ref())?
            }
            None => x(K::Unit, Ty::unit(), span),
        };
        let ty = if ty.is_never() { other.ty.clone() } else { ty };
        let body = self.coerce(body, &ty, then.span)?;
        let other = self.coerce(other, &ty, span)?;
        let bspan = body.span;
        let body = x(
            K::Block(xir::Block {
                stmts: Vec::new(),
                tail: Some(Box::new(body)),
                scope,
            }),
            ty.clone(),
            bspan,
        );
        let arms = vec![
            xir::Arm {
                pat: xp,
                guard: None,
                body,
                span: pat.span,
            },
            xir::Arm {
                pat: Pat::Wild,
                guard: None,
                body: other,
                span,
            },
        ];
        self.check_match_moves(&p, &arms, span)?;
        Ok(self.with_pre(pre, x(K::Match(p, arms), ty, span)))
    }

    fn while_loop(&mut self, cond: &ast::Expr, body: &ast::Block, span: Span) -> Result<X> {
        let id = self.next_loop;
        self.next_loop += 1;
        self.loops.push(LoopCx {
            id,
            break_ty: Some(Ty::unit()),
            allows_value: false,
        });
        self.push_scope();
        let r = (|| -> Result<X> {
            if let E::Is(scrut, pat) = &cond.kind {
                if pattern_binds(pat) {
                    // loop { match scrut { pat => body, _ => break } }
                    let (pre, p, sty) = self.scrutinee(scrut)?;
                    self.push_scope();
                    let mut binds = Vec::new();
                    let xp = self.pattern(pat, &sty, BindMode::Value, &mut binds);
                    let xp = match xp {
                        Ok(p) => p,
                        Err(e) => {
                            self.pop_scope();
                            return Err(e);
                        }
                    };
                    for (n, lid) in &binds {
                        self.declare(n, *lid);
                    }
                    let b = self.block(body, Some(&Ty::unit()));
                    let scope = self.pop_scope();
                    let b = self.coerce(b?, &Ty::unit(), body.span)?;
                    let bspan = b.span;
                    let b = x(
                        K::Block(xir::Block {
                            stmts: Vec::new(),
                            tail: Some(Box::new(b)),
                            scope,
                        }),
                        Ty::unit(),
                        bspan,
                    );
                    let arms = vec![
                        xir::Arm {
                            pat: xp,
                            guard: None,
                            body: b,
                            span: pat.span,
                        },
                        xir::Arm {
                            pat: Pat::Wild,
                            guard: None,
                            body: x(K::Break(id, None), Ty::Never, span),
                            span,
                        },
                    ];
                    self.check_match_moves(&p, &arms, span)?;
                    return Ok(self.with_pre(pre, x(K::Match(p, arms), Ty::unit(), span)));
                }
            }
            let c = self.expr_as(cond, &Ty::Bool)?;
            let not_c = x(K::Unary(UnOp::Not, Box::new(c)), Ty::Bool, cond.span);
            let brk = x(
                K::If(
                    Box::new(not_c),
                    Box::new(x(K::Break(id, None), Ty::Never, span)),
                    None,
                ),
                Ty::unit(),
                cond.span,
            );
            let b = self.block(body, Some(&Ty::unit()))?;
            let b = self.coerce(b, &Ty::unit(), body.span)?;
            let bspan = b.span;
            Ok(x(
                K::Block(xir::Block {
                    stmts: vec![xir::Stmt::Expr(brk)],
                    tail: Some(Box::new(b)),
                    scope: Vec::new(),
                }),
                Ty::unit(),
                bspan,
            ))
        })();
        let scope = self.pop_scope();
        self.loops.pop();
        let inner = r?;
        let ispan = inner.span;
        let body = x(
            K::Block(xir::Block {
                stmts: Vec::new(),
                tail: Some(Box::new(inner)),
                scope,
            }),
            Ty::unit(),
            ispan,
        );
        Ok(x(K::Loop(Box::new(body), id), Ty::unit(), span))
    }

    fn for_loop(
        &mut self,
        pat: &ast::Pattern,
        iter: &ast::Expr,
        body: &ast::Block,
        span: Span,
    ) -> Result<X> {
        let id = self.next_loop;
        self.next_loop += 1;
        let usize_t = Ty::Int(IntTy::Usize);
        self.push_scope(); // holds the iteration state
        let r = (|| -> Result<(Vec<xir::Stmt>, X)> {
            let mut pre = Vec::new();
            // Produces (condition, element value, increment) over local state.
            let (cond, elem, step): (X, X, X);
            // the loop variable of `for i in 0..10` is typed by its literals
            let mut range_key: Option<Span> = None;
            if let E::Range(lo, hi, inclusive) = &iter.kind {
                let (Some(lo), Some(hi)) = (lo, hi) else {
                    return self.err(
                        iter.span,
                        "`for` loops need a bounded range `a..b` or `a..=b`",
                    );
                };
                let both_literals = untyped_literal(lo) && untyped_literal(hi);
                let hinted = if both_literals {
                    self.overrides.get(&iter.span).cloned()
                } else {
                    None
                };
                let (l, h) = if let Some(t) = hinted {
                    (self.expr_as(lo, &t)?, self.expr_as(hi, &t)?)
                } else if untyped_literal(lo) && !untyped_literal(hi) {
                    let h = self.expr(hi, None)?;
                    let ht = h.ty.clone();
                    (self.expr_as(lo, &ht)?, h)
                } else {
                    let l = self.expr(lo, None)?;
                    let lt = l.ty.clone();
                    (l, self.expr_as(hi, &lt)?)
                };
                range_key = if both_literals {
                    Some(iter.span)
                } else {
                    self.defaulted_expr(&l).or_else(|| self.defaulted_expr(&h))
                };
                let ity = l.ty.clone();
                if !ity.is_int() {
                    return self.err(
                        iter.span,
                        format!("range bounds must be integers, found `{}`", self.ts(&ity)),
                    );
                }
                let cur = self.synthetic("i", ity.clone(), iter.span);
                let end = self.synthetic("end", ity.clone(), iter.span);
                pre.push(xir::Stmt::Let(cur, l));
                pre.push(xir::Stmt::Let(end, h));
                let usec = |id| {
                    x(
                        K::Use(Place::Local(id), UseKind::Copy),
                        ity.clone(),
                        iter.span,
                    )
                };
                if *inclusive {
                    let done = self.synthetic("done", Ty::Bool, iter.span);
                    pre.push(xir::Stmt::Let(
                        done,
                        x(
                            K::Binary(BinOp::Gt, Box::new(usec(cur)), Box::new(usec(end))),
                            Ty::Bool,
                            iter.span,
                        ),
                    ));
                    cond = x(
                        K::Unary(
                            UnOp::Not,
                            Box::new(x(
                                K::Use(Place::Local(done), UseKind::Copy),
                                Ty::Bool,
                                iter.span,
                            )),
                        ),
                        Ty::Bool,
                        iter.span,
                    );
                    elem = usec(cur);
                    // if cur == end { done = true } else { cur += 1 }
                    let at_end = x(
                        K::Binary(BinOp::Eq, Box::new(usec(cur)), Box::new(usec(end))),
                        Ty::Bool,
                        iter.span,
                    );
                    let set_done = x(
                        K::Assign(
                            Place::Local(done),
                            Box::new(x(K::Bool(true), Ty::Bool, iter.span)),
                        ),
                        Ty::unit(),
                        iter.span,
                    );
                    let inc = x(
                        K::CompoundAssign(
                            BinOp::Add,
                            Place::Local(cur),
                            Box::new(x(K::Int(1), ity.clone(), iter.span)),
                        ),
                        Ty::unit(),
                        iter.span,
                    );
                    step = x(
                        K::If(Box::new(at_end), Box::new(set_done), Some(Box::new(inc))),
                        Ty::unit(),
                        iter.span,
                    );
                } else {
                    cond = x(
                        K::Binary(BinOp::Lt, Box::new(usec(cur)), Box::new(usec(end))),
                        Ty::Bool,
                        iter.span,
                    );
                    elem = usec(cur);
                    step = x(
                        K::CompoundAssign(
                            BinOp::Add,
                            Place::Local(cur),
                            Box::new(x(K::Int(1), ity.clone(), iter.span)),
                        ),
                        Ty::unit(),
                        iter.span,
                    );
                }
            } else {
                // arrays and slices; `for x in [1, 2, 3]` types its literals by later use
                let literal_array = matches!(&iter.kind, E::Array(items) if !items.is_empty() && items.iter().all(untyped_literal));
                let v = match (literal_array, self.overrides.get(&iter.span).cloned()) {
                    (true, Some(t)) => {
                        let E::Array(items) = &iter.kind else {
                            unreachable!()
                        };
                        let at = Ty::Array(Box::new(t), items.len() as u64);
                        self.expr_as(iter, &at)?
                    }
                    _ => self.expr(iter, None)?,
                };
                if literal_array {
                    range_key = Some(iter.span);
                }
                if let Some(it) = self.iterator_of(v.clone(), iter.span)? {
                    return self.iterator_loop(it, pat, body, span);
                }
                let (seq, by_ref, mutable, elem_ty) = match v.ty.clone() {
                    Ty::Ref(inner, m) => match *inner {
                        Ty::Array(e, _) => {
                            let st = Ty::reference(Ty::Slice(e.clone()), m);
                            let vs = v.span;
                            (x(K::ArrayToSlice(Box::new(v)), st, vs), true, m, *e)
                        }
                        Ty::Slice(e) => (v, true, m, *e),
                        t => {
                            return self
                                .err(iter.span, format!("cannot iterate over `&{}`", self.ts(&t)))
                        }
                    },
                    Ty::Array(e, _) => {
                        if !self.ck.is_copy(&e) {
                            return self.err(iter.span, "iterating an array by value requires copyable elements; iterate over `&array` instead");
                        }
                        let arr = self.synthetic("arr", v.ty.clone(), iter.span);
                        let vt = v.ty.clone();
                        pre.push(xir::Stmt::Let(arr, v));
                        let st = Ty::reference(Ty::Slice(e.clone()), false);
                        let r = x(
                            K::Borrow(Place::Local(arr), false),
                            Ty::reference(vt, false),
                            iter.span,
                        );
                        (
                            x(K::ArrayToSlice(Box::new(r)), st, iter.span),
                            false,
                            false,
                            *e,
                        )
                    }
                    t => {
                        return self.err(
                            iter.span,
                            format!(
                                "cannot iterate over `{}`; use a range `a..b`, an array or a slice",
                                self.ts(&t)
                            ),
                        )
                    }
                };
                let sty = seq.ty.clone();
                let s = self.synthetic("seq", sty.clone(), iter.span);
                pre.push(xir::Stmt::Let(s, seq));
                let k = self.synthetic("k", usize_t.clone(), iter.span);
                pre.push(xir::Stmt::Let(k, x(K::Int(0), usize_t.clone(), iter.span)));
                let n = self.synthetic("n", usize_t.clone(), iter.span);
                let use_s = x(
                    K::Use(Place::Local(s), UseKind::Copy),
                    sty.clone(),
                    iter.span,
                );
                // a `&mut [T]` local is read (not moved) to compute its length
                let shared = if mutable {
                    x(
                        K::Borrow(Place::Deref(Box::new(use_s.clone())), false),
                        Ty::reference(
                            (*match &sty {
                                Ty::Ref(i, _) => i.clone(),
                                _ => unreachable!(),
                            })
                            .clone(),
                            false,
                        ),
                        iter.span,
                    )
                } else {
                    use_s.clone()
                };
                pre.push(xir::Stmt::Let(
                    n,
                    x(
                        K::Intrinsic(xir::Intrinsic::Len, vec![shared]),
                        usize_t.clone(),
                        iter.span,
                    ),
                ));
                let usek = x(
                    K::Use(Place::Local(k), UseKind::Copy),
                    usize_t.clone(),
                    iter.span,
                );
                cond = x(
                    K::Binary(
                        BinOp::Lt,
                        Box::new(usek.clone()),
                        Box::new(x(
                            K::Use(Place::Local(n), UseKind::Copy),
                            usize_t.clone(),
                            iter.span,
                        )),
                    ),
                    Ty::Bool,
                    iter.span,
                );
                let place = Place::Index(Box::new(Place::Deref(Box::new(use_s))), Box::new(usek));
                elem = if by_ref {
                    x(
                        K::Borrow(place, mutable),
                        Ty::reference(elem_ty.clone(), mutable),
                        iter.span,
                    )
                } else {
                    x(K::Use(place, UseKind::Copy), elem_ty.clone(), iter.span)
                };
                step = x(
                    K::CompoundAssign(
                        BinOp::Add,
                        Place::Local(k),
                        Box::new(x(K::Int(1), usize_t.clone(), iter.span)),
                    ),
                    Ty::unit(),
                    iter.span,
                );
            }
            // loop body
            self.loops.push(LoopCx {
                id,
                break_ty: Some(Ty::unit()),
                allows_value: false,
            });
            self.push_scope();
            let inner = (|| -> Result<Vec<xir::Stmt>> {
                let mut stmts = Vec::new();
                let not_c = x(K::Unary(UnOp::Not, Box::new(cond)), Ty::Bool, iter.span);
                stmts.push(xir::Stmt::Expr(x(
                    K::If(
                        Box::new(not_c),
                        Box::new(x(K::Break(id, None), Ty::Never, span)),
                        None,
                    ),
                    Ty::unit(),
                    iter.span,
                )));
                let ety = elem.ty.clone();
                match &pat.kind {
                    ast::PatKind::Bind(name, m) => {
                        let lid = self.new_local(&name.name, ety, *m, name.span, false);
                        stmts.push(xir::Stmt::Let(lid, elem));
                        stmts.push(xir::Stmt::Expr(step));
                        self.declare(&name.name, lid);
                        if let Some(k) = range_key {
                            self.defaulted.insert(lid, k);
                        }
                    }
                    ast::PatKind::Wild => {
                        stmts.push(xir::Stmt::Expr(elem));
                        stmts.push(xir::Stmt::Expr(step));
                    }
                    _ => {
                        let mut binds = Vec::new();
                        let p = self.pattern(pat, &ety, BindMode::Value, &mut binds)?;
                        stmts.push(xir::Stmt::LetPat(p, elem));
                        stmts.push(xir::Stmt::Expr(step));
                        for (n, lid) in binds {
                            self.declare(&n, lid);
                        }
                    }
                }
                let b = self.block(body, Some(&Ty::unit()))?;
                let b = self.coerce(b, &Ty::unit(), body.span)?;
                stmts.push(xir::Stmt::Expr(b));
                Ok(stmts)
            })();
            let scope = self.pop_scope();
            self.loops.pop();
            let stmts = inner?;
            let lb = x(
                K::Block(xir::Block {
                    stmts,
                    tail: None,
                    scope,
                }),
                Ty::unit(),
                body.span,
            );
            Ok((pre, x(K::Loop(Box::new(lb), id), Ty::unit(), span)))
        })();
        let scope = self.pop_scope();
        let (pre, lp) = r?;
        Ok(x(
            K::Block(xir::Block {
                stmts: pre,
                tail: Some(Box::new(lp)),
                scope,
            }),
            Ty::unit(),
            span,
        ))
    }

    /// The iterator a `for` loop walks for value `v`: `v` itself if it is an
    /// `Iterator`, else `v.iter()` for `&v`, `v.iter_mut()` for `&mut v` and
    /// `v.into_iter()` for `v`. `None` if none applies.
    fn iterator_of(&mut self, v: X, span: Span) -> Result<Option<X>> {
        let iter_tid = self.prelude_trait("Iterator");
        let is_iter = |cx: &mut Self, t: &Ty| iter_tid.is_some_and(|tid| cx.ck.implements(t, tid));
        match v.ty.clone() {
            Ty::Ref(inner, m) if matches!(*inner, Ty::Adt(..) | Ty::Slice(_) | Ty::Array(..)) => {
                let name = if m { "iter_mut" } else { "iter" };
                if matches!(*inner, Ty::Adt(..)) && self.method_exists(&inner, name) {
                    let p = Place::Deref(Box::new(v));
                    return Ok(Some(self.call_method_on_place(p, &inner, name, m, span)?));
                }
                Ok(None)
            }
            t @ Ty::Adt(..) => {
                if is_iter(self, &t) {
                    return Ok(Some(v));
                }
                if let Some((fid, ia, ts)) = self.find_method(&t, "into_iter") {
                    if self.ck.fns[fid as usize].decl.self_param.map(|s| s.0)
                        == Some(SelfKind::Value)
                    {
                        return Ok(Some(self.invoke(
                            fid,
                            Vec::new(),
                            ia,
                            ts,
                            vec![v],
                            &[],
                            None,
                            span,
                            span,
                        )?));
                    }
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// `for pat in it { body }` over an iterator:
    /// `{ let mut it = it; while it.next() is Some(pat) { body } }`.
    fn iterator_loop(
        &mut self,
        it: X,
        pat: &ast::Pattern,
        body: &ast::Block,
        span: Span,
    ) -> Result<(Vec<xir::Stmt>, X)> {
        let name = "for#iter";
        let ity = it.ty.clone();
        let lid = self.new_local(name, ity, true, it.span, false);
        let pre = vec![xir::Stmt::Let(lid, it)];
        self.declare(name, lid);
        let ps = pat.span;
        let mk = |kind| ast::Expr { kind, span: ps };
        let call = mk(E::Call(
            Box::new(mk(E::Field(
                Box::new(mk(E::Name(
                    Ident {
                        name: name.into(),
                        span: ps,
                    },
                    Vec::new(),
                ))),
                Ident {
                    name: "next".into(),
                    span: ps,
                },
                Vec::new(),
            ))),
            Vec::new(),
        ));
        let some = ast::Pattern {
            kind: ast::PatKind::Variant(
                vec![Ident {
                    name: "Some".into(),
                    span: ps,
                }],
                Some(vec![pat.clone()]),
            ),
            span: ps,
        };
        let cond = mk(E::Is(Box::new(call), some));
        let lp = self.while_loop(&cond, body, span)?;
        Ok((pre, lp))
    }

    fn match_expr(
        &mut self,
        scrut: &ast::Expr,
        arms: &[ast::Arm],
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        let (pre, p, sty) = self.scrutinee(scrut)?;
        if arms.is_empty() && !matches!(&sty, Ty::Never) {
            return self.err(span, "`match` needs at least one arm");
        }
        let mut target = expected.cloned();
        // lower arms with typed bodies first so literal arms adopt their type
        let mut order: Vec<usize> = (0..arms.len()).collect();
        if target.is_none() {
            order.sort_by_key(|&i| untyped_literal(&arms[i].body));
        }
        let mut out_slots: Vec<Option<xir::Arm>> = vec![None; arms.len()];
        for &ai in &order {
            let arm = &arms[ai];
            self.push_scope();
            let r = (|| -> Result<xir::Arm> {
                let mut binds = Vec::new();
                let xp = self.pattern(&arm.pat, &sty, BindMode::Value, &mut binds)?;
                for (n, id) in &binds {
                    self.declare(n, *id);
                }
                let guard = match &arm.guard {
                    Some(g) => Some(self.expr_as(g, &Ty::Bool)?),
                    None => None,
                };
                let body = self.expr(&arm.body, target.as_ref())?;
                if target.is_none() && !body.ty.is_never() {
                    target = Some(body.ty.clone());
                }
                Ok(xir::Arm {
                    pat: xp,
                    guard,
                    body,
                    span: arm.span,
                })
            })();
            let scope = self.pop_scope();
            let mut a = r?;
            if let Some(t) = &target {
                a.body = self.coerce(a.body, t, arm.body.span)?;
            }
            let bspan = a.body.span;
            let bty = a.body.ty.clone();
            a.body = x(
                K::Block(xir::Block {
                    stmts: Vec::new(),
                    tail: Some(Box::new(a.body)),
                    scope,
                }),
                bty,
                bspan,
            );
            out_slots[ai] = Some(a);
        }
        let mut out: Vec<xir::Arm> = out_slots.into_iter().map(|a| a.unwrap()).collect();
        if let Some(t) = &target {
            for a in out.iter_mut() {
                if a.body.ty != *t && !a.body.ty.is_never() {
                    let b = std::mem::replace(&mut a.body, x(K::Unit, Ty::unit(), span));
                    let bs = b.span;
                    a.body = self.coerce(b, t, bs)?;
                }
            }
        }
        let ty = target.unwrap_or(Ty::Never);
        for a in out.iter_mut() {
            if a.body.ty.is_never() && !ty.is_never() {
                a.body.ty = ty.clone();
            }
        }
        if let Some(i) = super::exhaust::unreachable_arm(self.ck, &sty, &out) {
            return Err(self.unreachable_arm_error(&sty, arms, i));
        }
        super::exhaust::check(self.ck, &sty, &out, scrut.span)?;
        self.check_match_moves(&p, &out, span)?;
        Ok(self.with_pre(pre, x(K::Match(p, out), ty, span)))
    }

    /// Arm `i` can never match. A bare name before it is the usual cause:
    /// a misspelt variant (`Grn`) is a binding that matches everything.
    fn unreachable_arm_error(&self, sty: &Ty, arms: &[ast::Arm], i: usize) -> Diagnostic {
        let mut d = Diagnostic::new(
            arms[i].pat.span,
            "this arm can never match: the arms before it already match every value it would",
        );
        let variants = match sty.deref_all() {
            Ty::Adt(aid, _) if self.ck.adts[*aid as usize].is_enum() => {
                self.ck.adts[*aid as usize].variant_names()
            }
            _ => Vec::new(),
        };
        // (a bare name that is a variant is not a binding)
        let catch_all = arms[..i].iter().find_map(|a| match &a.pat.kind {
            ast::PatKind::Bind(id, _)
                if a.guard.is_none()
                    && !variants.contains(&id.name)
                    && !matches!(
                        self.ck.lookup(self.module, &id.name),
                        Some(Def::Variant(..))
                    ) =>
            {
                Some(id)
            }
            _ => None,
        });
        if let Some(id) = catch_all {
            d = d.note(
                id.span,
                format!(
                    "`{}` is a new variable here, which matches any value",
                    id.name
                ),
            );
            match super::suggest::similar(&id.name, variants.iter().map(|s| s.as_str())) {
                Some(v) => d = d.help(format!("did you mean the variant `{v}`?")),
                None if id.name.starts_with(|c: char| c.is_ascii_uppercase()) => {
                    d = d.help(format!(
                        "`{}` is not a variant of `{}`; a bare name in a pattern is a variant only if the matched type has one by that name",
                        id.name,
                        self.ts(sty)
                    ))
                }
                None => {}
            }
        }
        d
    }

    /// Moving bindings require the scrutinee to be an owned local.
    pub fn check_match_moves(&self, p: &Place, arms: &[xir::Arm], span: Span) -> Result<()> {
        for a in arms {
            if self.pat_moves(&a.pat) {
                if a.guard.is_some() {
                    return self.err(a.span, "cannot move values out in a pattern with an `if` guard; match on a reference instead");
                }
                if !matches!(p, Place::Local(_)) {
                    return self.err(span, "cannot move out of this place in a pattern; match on a reference (`match &value`) or move the value into a variable first");
                }
            }
        }
        Ok(())
    }

    pub fn pat_moves(&self, p: &Pat) -> bool {
        match p {
            Pat::Bind(id, BindMode::Value) => !self.ck.is_copy(&self.locals[*id as usize].ty),
            Pat::Tuple(ps) | Pat::Variant(_, ps) | Pat::Or(ps) => {
                ps.iter().any(|p| self.pat_moves(p))
            }
            Pat::Deref(_) => false,
            _ => false,
        }
    }

    fn result_parts(&self, t: &Ty) -> Option<(AdtId, Vec<Ty>)> {
        let p = self.ck.prelude?;
        let Some(Def::Adt(rid)) = self.ck.modules[p as usize]
            .scope
            .get("Result")
            .map(|b| b.def)
        else {
            return None;
        };
        match t {
            Ty::Adt(id, args) if *id == rid => Some((rid, args.clone())),
            _ => None,
        }
    }

    fn option_parts(&self, t: &Ty) -> Option<(AdtId, Vec<Ty>)> {
        let p = self.ck.prelude?;
        let Some(Def::Adt(oid)) = self.ck.modules[p as usize]
            .scope
            .get("Option")
            .map(|b| b.def)
        else {
            return None;
        };
        match t {
            Ty::Adt(id, args) if *id == oid => Some((oid, args.clone())),
            _ => None,
        }
    }

    /// `return`, `throw` or `try` where the result type is not declared:
    /// in a closure without `-> T`, an `async { }` block, or a function
    /// returning `impl Trait`.
    fn no_declared_ret<T>(&self, what: &str, example: &str, span: Span) -> Result<T> {
        let closure = self
            .fn_name
            .rsplit('.')
            .next()
            .is_some_and(|n| n.starts_with("closure#"));
        if self.async_cx.is_some() {
            return Err(self.async_block_needs_type(span, what));
        }
        Err(if closure {
            Diagnostic::new(span, format!("`{what}` in a closure needs its return type")).help(
                format!("give the closure a return type: `|x: i32| -> {example} {{ ... }}`"),
            )
        } else {
            Diagnostic::new(
                span,
                format!("`{what}` is not allowed in a function returning `impl Trait`"),
            )
            .help("make the value the block's final expression")
        })
    }

    /// `return`, `try` or `throw` in an `async` block without a declared
    /// result type.
    fn async_block_needs_type(&self, span: Span, what: &str) -> Diagnostic {
        Diagnostic::new(
            span,
            format!("`{what}` in an `async` block needs the block's result type"),
        )
        .help("give the block a result type: `async -> Result<i32, Error> { ... }`")
    }

    /// `try e`: unwrap `Ok`/`Some` or return the `Err`/`None` early.
    fn try_expr(&mut self, inner: &ast::Expr, span: Span) -> Result<X> {
        if self.ret_ty == super::closure::UNKNOWN_RET && self.async_cx.is_some() {
            return Err(self.async_block_needs_type(span, "try"));
        }
        let v = self.expr(inner, None)?;
        let vty = v.ty.clone();
        let rt = self.ret_ty.clone();
        if rt == super::closure::UNKNOWN_RET {
            return self.no_declared_ret("try", "Result<i32, E>", span);
        }
        let tmp = self.synthetic("try", vty.clone(), span);
        if let Some((rid, args)) = self.result_parts(&vty) {
            let Some((_, rargs)) = self.result_parts(&rt) else {
                let d = Diagnostic::new(span, format!("`try` on a `Result` requires the function to return `Result<_, {}>`, but it returns `{}`", self.ts(&args[1]), self.ts(&rt)));
                return Err(if rt.is_unit() {
                    d.help(format!("declare the function `-> Result<(), {}>` and end it with `Ok(())`, or handle the error here with `match` or `.unwrap()`", self.ts(&args[1])))
                } else {
                    d
                });
            };
            if rargs[1] != args[1] {
                return self.err(span, format!("`try` error type mismatch: expression has error type `{}`, function returns error type `{}`", self.ts(&args[1]), self.ts(&rargs[1])));
            }
            let a = &self.ck.adts[rid as usize];
            let (ok, er) = (
                a.variant_index("Ok").unwrap(),
                a.variant_index("Err").unwrap(),
            );
            let val = self.new_local("ok", args[0].clone(), false, span, true);
            let err = self.new_local("err", args[1].clone(), false, span, true);
            let errv = x(
                K::Variant(
                    er,
                    vec![self.use_place(Place::Local(err), args[1].clone(), span)],
                ),
                rt,
                span,
            );
            let ret = x(
                K::Return(Some(Box::new(self.returned(errv, span)))),
                Ty::Never,
                span,
            );
            let arms = vec![
                xir::Arm {
                    pat: Pat::Variant(ok, vec![Pat::Bind(val, BindMode::Value)]),
                    guard: None,
                    body: self.wrap_scope(
                        self.use_place(Place::Local(val), args[0].clone(), span),
                        vec![val],
                    ),
                    span,
                },
                xir::Arm {
                    pat: Pat::Variant(er, vec![Pat::Bind(err, BindMode::Value)]),
                    guard: None,
                    body: self.wrap_scope(ret, vec![err]),
                    span,
                },
            ];
            let m = x(K::Match(Place::Local(tmp), arms), args[0].clone(), span);
            return Ok(x(
                K::Block(xir::Block {
                    stmts: vec![xir::Stmt::Let(tmp, v)],
                    tail: Some(Box::new(m)),
                    scope: Vec::new(),
                }),
                args[0].clone(),
                span,
            ));
        }
        if let Some((oid, args)) = self.option_parts(&vty) {
            if self.option_parts(&rt).is_none() {
                let d = Diagnostic::new(span, format!("`try` on an `Option` requires the function to return `Option<_>`, but it returns `{}`", self.ts(&rt)));
                return Err(if rt.is_unit() {
                    d.help("handle the `None` case here with `match`, `if x is Some(v)` or `.unwrap_or(default)`")
                } else {
                    d
                });
            }
            let a = &self.ck.adts[oid as usize];
            let (some, none) = (
                a.variant_index("Some").unwrap(),
                a.variant_index("None").unwrap(),
            );
            let val = self.new_local("some", args[0].clone(), false, span, true);
            let nonev = x(K::Variant(none, Vec::new()), rt, span);
            let ret = x(
                K::Return(Some(Box::new(self.returned(nonev, span)))),
                Ty::Never,
                span,
            );
            let arms = vec![
                xir::Arm {
                    pat: Pat::Variant(some, vec![Pat::Bind(val, BindMode::Value)]),
                    guard: None,
                    body: self.wrap_scope(
                        self.use_place(Place::Local(val), args[0].clone(), span),
                        vec![val],
                    ),
                    span,
                },
                xir::Arm {
                    pat: Pat::Variant(none, Vec::new()),
                    guard: None,
                    body: ret,
                    span,
                },
            ];
            let m = x(K::Match(Place::Local(tmp), arms), args[0].clone(), span);
            return Ok(x(
                K::Block(xir::Block {
                    stmts: vec![xir::Stmt::Let(tmp, v)],
                    tail: Some(Box::new(m)),
                    scope: Vec::new(),
                }),
                args[0].clone(),
                span,
            ));
        }
        self.err(
            span,
            format!(
                "`try` expects a `Result` or `Option`, found `{}`",
                self.ts(&vty)
            ),
        )
    }

    fn wrap_scope(&self, body: X, scope: Vec<LocalId>) -> X {
        let ty = body.ty.clone();
        let span = body.span;
        x(
            K::Block(xir::Block {
                stmts: Vec::new(),
                tail: Some(Box::new(body)),
                scope,
            }),
            ty,
            span,
        )
    }

    /// `e catch err { handler }`
    fn catch_expr(
        &mut self,
        inner: &ast::Expr,
        binding: Option<&Ident>,
        handler: &ast::Block,
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<X> {
        let v = self.expr(inner, None)?;
        let vty = v.ty.clone();
        let tmp = self.synthetic("catch", vty.clone(), span);
        let (ok_idx, err_idx, val_ty, err_ty) = if let Some((rid, args)) = self.result_parts(&vty) {
            let a = &self.ck.adts[rid as usize];
            (
                a.variant_index("Ok").unwrap(),
                a.variant_index("Err").unwrap(),
                args[0].clone(),
                Some(args[1].clone()),
            )
        } else if let Some((oid, args)) = self.option_parts(&vty) {
            if binding.is_some() {
                return self.err(
                    span,
                    "`catch` on an `Option` has no error value to bind; write `catch { ... }`",
                );
            }
            let a = &self.ck.adts[oid as usize];
            (
                a.variant_index("Some").unwrap(),
                a.variant_index("None").unwrap(),
                args[0].clone(),
                None,
            )
        } else {
            return self.err(
                span,
                format!(
                    "`catch` expects a `Result` or `Option`, found `{}`",
                    self.ts(&vty)
                ),
            );
        };
        let _ = expected;
        let val = self.new_local("ok", val_ty.clone(), false, span, true);
        self.push_scope();
        let mut err_pat = Vec::new();
        if let Some(et) = &err_ty {
            match binding {
                Some(b) => {
                    let id = self.new_local(&b.name, et.clone(), false, b.span, false);
                    self.declare(&b.name, id);
                    err_pat.push(Pat::Bind(id, BindMode::Value));
                }
                None => err_pat.push(Pat::Wild),
            }
        }
        let h = self.block(handler, Some(&val_ty));
        let scope = self.pop_scope();
        let h = self.coerce(h?, &val_ty, handler.span)?;
        let arms = vec![
            xir::Arm {
                pat: Pat::Variant(ok_idx, vec![Pat::Bind(val, BindMode::Value)]),
                guard: None,
                body: self.wrap_scope(
                    self.use_place(Place::Local(val), val_ty.clone(), span),
                    vec![val],
                ),
                span,
            },
            xir::Arm {
                pat: Pat::Variant(err_idx, err_pat),
                guard: None,
                body: self.wrap_scope(h, scope),
                span: handler.span,
            },
        ];
        let m = x(K::Match(Place::Local(tmp), arms), val_ty.clone(), span);
        Ok(x(
            K::Block(xir::Block {
                stmts: vec![xir::Stmt::Let(tmp, v)],
                tail: Some(Box::new(m)),
                scope: Vec::new(),
            }),
            val_ty,
            span,
        ))
    }
}

/// An array literal of untyped literals: `[0; 4]`, `[1, 2, 3]`.
fn literal_array(e: &ast::Expr) -> bool {
    match &e.kind {
        E::ArrayRepeat(v, _) => untyped_literal(v),
        E::Array(items) => !items.is_empty() && items.iter().all(untyped_literal),
        _ => false,
    }
}

fn block_is_untyped_literal(b: &ast::Block) -> bool {
    matches!(b.stmts.as_slice(), [ast::Stmt::Expr(e, false)] if untyped_literal(e))
}

/// An integer literal (possibly negated) without a type suffix.
pub fn untyped_literal(e: &ast::Expr) -> bool {
    match &e.kind {
        E::Int(_, None) | E::Float(_, None) | E::Char(_) => true,
        E::Unary(UnOp::Neg, inner) => untyped_literal(inner),
        E::Binary(op, a, b) if !op.is_comparison() && !matches!(op, BinOp::And | BinOp::Or) => {
            untyped_literal(a) && untyped_literal(b)
        }
        _ => false,
    }
}

fn is_str_ref(t: &Ty) -> bool {
    matches!(t, Ty::Ref(inner, _) if **inner == Ty::Str)
}

pub fn pattern_binds(p: &ast::Pattern) -> bool {
    match &p.kind {
        // a bare uppercase name is probably a unit variant; lowering decides
        ast::PatKind::Bind(..) => true,
        ast::PatKind::Tuple(ps) | ast::PatKind::Or(ps) => ps.iter().any(pattern_binds),
        ast::PatKind::Variant(_, Some(ps)) => ps.iter().any(pattern_binds),
        ast::PatKind::Struct(_, fs, _) => fs.iter().any(|(_, p)| pattern_binds(p)),
        _ => false,
    }
}
