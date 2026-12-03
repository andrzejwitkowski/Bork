//! AST type → interned `TyId` lowering.

use crate::ast::Type;
use crate::defs::{DefId, DefTable};
use crate::diag::{Diagnostic, Phase, Severity};
use crate::hir::Prim;
use crate::span::Span;
use crate::ty::{ParamIdx, TyCtx, TyData, TyId};

/// Type parameters visible to a declaration, in index order.
pub(crate) type Scope = [(String, ParamIdx)];

pub(crate) fn lower_type(
    ty: &Type,
    defs: &DefTable,
    scope: &Scope,
    tcx: &mut TyCtx,
    diagnostics: &mut Vec<Diagnostic>,
    span: Option<Span>,
    prelude: bool,
) -> TyId {
    LowerCx { defs, scope, tcx, diagnostics, span, prelude }.lower(ty)
}

/// What lowering one written type reads and reports to: the definitions and type parameters in
/// scope, the type interner, the diagnostics, and the span every problem is reported at.
struct LowerCx<'a> {
    defs: &'a DefTable,
    scope: &'a Scope,
    tcx: &'a mut TyCtx,
    diagnostics: &'a mut Vec<Diagnostic>,
    span: Option<Span>,
    /// Lowering prelude code; user code may not name the intrinsic `Buf` (#350).
    prelude: bool,
}

impl LowerCx<'_> {
    fn error(&mut self, message: impl Into<String>) {
        push_err(self.diagnostics, message, self.span);
    }

    fn lower(&mut self, ty: &Type) -> TyId {
        match ty {
            Type::Array { nullable, .. } if *nullable => {
                self.error("nullable array types `[T]?` are not supported");
                self.tcx.error()
            }
            Type::Array { elem, len, .. } => {
                let elem = self.lower(elem);
                // A borrow cannot be stored in an array either (RFC 0003 section 3).
                if self.tcx.contains_borrow(elem) {
                    let message = self.tcx.array_elem_message(elem);
                    self.error(message);
                }
                self.tcx.array(elem, *len)
            }
            Type::Named { name, args, nullable } => self.lower_named(name, args, *nullable),
            Type::ArenaRef { inner } => self.lower_managed_ref(inner, false),
            Type::AdapRef { inner } => self.lower_managed_ref(inner, true),
            Type::Func { kind, params, ret, nullable } => {
                let params = params.iter().map(|param| self.lower(param)).collect();
                let ret = self.lower(ret);
                let func = self.tcx.func_of(*kind, params, ret);
                self.nullable_if(func, *nullable)
            }
            Type::Ref { inner, rw, nullable } => self.lower_ref(inner, *rw, *nullable),
            Type::Assoc { base, name } => {
                let base = self.lower(base);
                if self.defs.assoc_type_declared(name) {
                    self.tcx.projection(base, None, name)
                } else {
                    self.error(format!("no trait declares an associated type `{name}`"));
                    self.tcx.error()
                }
            }
            Type::Primitive { name, nullable } => match Prim::from_name(name) {
                Some(prim) => {
                    let ty = self.tcx.prim(prim);
                    self.nullable_if(ty, *nullable)
                }
                None => self.tcx.error(),
            },
        }
    }

    /// `ty?` when `nullable`, else `ty` untouched. A written `?` adds a layer even to an `Option<T>`
    /// (`Option<i32>?` is `Option<Option<i32>>`); `with_nullable` would strip it first.
    fn nullable_if(&mut self, ty: TyId, nullable: bool) -> TyId {
        if !nullable {
            return ty;
        }
        if self.tcx.option_def().is_none() {
            self.error("`T?` is `Option<T>`, but this program's own `Option` replaces the prelude one; give it `Some(value: T)` and `None`");
        }
        self.tcx.nullable(ty).unwrap_or(ty)
    }

    /// `ArenaRef<T>` or, when `adaptive`, `Ref<T>`: the same target rules (RFC 0008 section 3.1).
    fn lower_managed_ref(&mut self, inner: &Type, adaptive: bool) -> TyId {
        let kind = if adaptive { "Ref" } else { "ArenaRef" };
        let inner_ty = self.lower(inner);
        // A parameter may turn out to be a class; checked at instantiation.
        let is_class =
            self.tcx.managed_ref_target_ok(inner_ty) || matches!(self.tcx.data(inner_ty), TyData::Param(_));
        if !self.tcx.is_unknown(inner_ty) && !is_class {
            let message = self.tcx.managed_ref_target_message(kind, inner_ty);
            self.error(message);
        }
        if self.tcx.is_managed_ref(inner_ty) {
            let message = format!("nested `{kind}<{}>` is not supported in the first implementation", self.tcx.display(inner_ty));
            self.error(message);
        }
        if adaptive {
            self.tcx.adap_ref(inner_ty)
        } else {
            self.tcx.arena_ref(inner_ty)
        }
    }

    fn lower_named(&mut self, name: &str, args: &[Type], nullable: bool) -> TyId {
        if let Some(&(_, idx)) = self.scope.iter().find(|(param, _)| param == name) {
            return self.lower_param(name, idx, args, nullable);
        }
        let lowered: Vec<TyId> = args.iter().map(|arg| self.lower(arg)).collect();
        if name == "String" {
            if !args.is_empty() {
                self.error("`String` takes no type arguments");
                return self.tcx.error();
            }
            return self.tcx.string(nullable);
        }
        self.lower_class(name, lowered, nullable)
    }

    fn lower_param(&mut self, name: &str, idx: ParamIdx, args: &[Type], nullable: bool) -> TyId {
        if !args.is_empty() {
            self.error(format!("type parameter `{name}` takes no type arguments"));
            return self.tcx.error();
        }
        let param = self.tcx.param(idx);
        self.nullable_if(param, nullable)
    }

    /// A class or enum name applied to the lowered type arguments `args`.
    fn lower_class(&mut self, name: &str, args: Vec<TyId>, nullable: bool) -> TyId {
        let Some((class, is_enum)) = self.resolve_class(name) else { return self.tcx.error() };
        if !self.prelude && (Some(class) == self.tcx.buf_def() || Some(class) == self.tcx.segbuf_def()) {
            self.error(format!("`{name}` is private to the prelude"));
            return self.tcx.error();
        }
        if !self.check_arity(name, self.defs.get(class).arity, args.len()) || !self.check_type_args(name, &args) {
            return self.tcx.error();
        }
        if self.defs.is_vec_def(class) {
            // The Bork `Vec` keeps the rules of the compiler one: not nullable, and only the supported element types.
            if nullable {
                self.error(format!("`{name}` cannot be nullable"));
                return self.tcx.error();
            }
            self.check_elem(args[0], TyCtx::is_vec_elem_supported, TyCtx::vec_elem_message);
        }
        if Some(class) == self.tcx.buf_def() || Some(class) == self.tcx.segbuf_def() {
            // Codegen lowers only these elements (`plain_buf`); reject the rest here, with a span.
            self.check_elem(args[0], TyCtx::is_vec_elem_supported, TyCtx::buf_elem_message);
        }
        let ty = if is_enum { self.tcx.enum_ty(class, args) } else { self.tcx.class(class, args) };
        self.nullable_if(ty, nullable)
    }

    /// Reports `message(elem)` unless `elem` is unknown, a type parameter (checked at instantiation) or supported.
    fn check_elem(&mut self, elem: TyId, supported: fn(&TyCtx, TyId) -> bool, message: fn(&TyCtx, TyId) -> String) {
        let is_param = matches!(self.tcx.data(elem), TyData::Param(_));
        if !self.tcx.is_unknown(elem) && !is_param && !supported(self.tcx, elem) {
            let message = message(self.tcx, elem);
            self.error(message);
        }
    }

    /// The definition `name` refers to and whether it is an enum; reports an unknown name.
    fn resolve_class(&mut self, name: &str) -> Option<(DefId, bool)> {
        let enum_def = self.defs.lookup_enum(name).filter(|_| self.defs.lookup_class(name).is_none());
        let found = self.defs.lookup_class(name).or(enum_def).map(|class| (class, enum_def.is_some()));
        if found.is_none() {
            let hint = match crate::prelude::chunk_names(name) {
                Some(names) if names.len() > 1 => format!(" (`{name}` is a prelude item defined together with {}; if you define one of them yourself, the whole group is turned off)", names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ")),
                _ => String::new(),
            };
            self.error(format!("unknown named type `{name}`{hint}"));
        }
        found
    }

    fn check_arity(&mut self, name: &str, arity: usize, given: usize) -> bool {
        if given == arity {
            return true;
        }
        let message = match arity {
            0 => format!("`{name}` takes no type arguments"),
            1 => format!("`{name}` expects 1 type argument, got {given}"),
            _ => format!("`{name}` expects {arity} type arguments, got {given}"),
        };
        self.error(message);
        false
    }

    /// An argument that already has a diagnostic must not leave a `Class(_, [Error])` behind, and
    /// no argument may store a borrow (RFC 0003 section 2).
    fn check_type_args(&mut self, name: &str, args: &[TyId]) -> bool {
        if args.iter().any(|&arg| self.tcx.is_error(arg)) {
            return false;
        }
        let Some(arg) = self.tcx.first_borrow_arg(args) else { return true };
        let message = self.tcx.borrow_type_arg_message(arg, name);
        self.error(message);
        false
    }

    fn lower_ref(&mut self, inner: &Type, rw: bool, nullable: bool) -> TyId {
        if nullable {
            self.error("nullable reference types `&T?` are not supported");
        }
        let inner_ty = self.lower(inner);
        if !self.tcx.is_unknown(inner_ty) && self.tcx.is_trivially_copy(inner_ty) {
            let message = format!("cannot borrow Copy type `{}`", self.tcx.display(inner_ty));
            self.error(message);
        }
        self.tcx.ref_to_flag(inner_ty, rw)
    }
}

fn push_err(diagnostics: &mut Vec<Diagnostic>, message: impl Into<String>, span: Option<Span>) {
    diagnostics.push(Diagnostic {
        phase: Phase::Type,
        severity: Severity::Error,
        message: message.into(),
        span,
        notes: Vec::new(),
    });
}
