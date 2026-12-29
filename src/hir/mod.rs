//! Typed HIR for the frontend pipeline.
//!
//! HIR carries no region identity. Arenas and nesting live in
//! `sema::ArenaReport`; codegen should read region identity from there.

mod children;
mod number;
mod resolve;
mod ty;
pub use children::ChildMut;
pub use number::number_nodes;
pub(crate) use resolve::OwnerTakes;
pub use resolve::{resolve_types, rewrite};
#[cfg(test)]
pub(crate) use resolve::takes;
pub use ty::Prim;

use crate::ast;
use crate::span::Span;
use crate::ty::TyId;

#[derive(Debug, Clone, PartialEq)]
pub struct HirConditionalBinding {
    pub name: crate::span::SpannedName,
    pub value: HirExpr,
    pub binding_ty: TyId,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirArm {
    pub pat: HirPat,
    pub body: HirBlock,
}

/// A checked pattern. `ty` is the type of the value it matches (the scrutinee, or a payload
/// field instantiated at the scrutinee's type arguments); a `Bind` name has the binding mode's
/// type in `binding_ty`.
#[derive(Debug, Clone, PartialEq)]
pub struct HirPat {
    pub kind: HirPatKind,
    pub ty: TyId,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HirPatKind {
    Wildcard,
    /// Binds the matched value; `binding_ty` is `&ty` for a non-`Copy` payload, `ty` otherwise.
    Bind { name: crate::span::SpannedName, binding_ty: TyId },
    Lit(ast::PatLit),
    Variant { enum_name: String, variant: String, index: usize, fields: Vec<HirPat> },
    Some(Box<HirPat>),
    None,
}

/// Non-empty presence header. See [`ast::ConditionalBindings`].
#[derive(Debug, Clone, PartialEq)]
pub struct HirConditionalBindings {
    pub head: Box<HirConditionalBinding>,
    pub tail: Vec<HirConditionalBinding>,
}

impl HirConditionalBindings {
    pub fn iter(&self) -> impl Iterator<Item = &HirConditionalBinding> {
        std::iter::once(self.head.as_ref()).chain(&self.tail)
    }
}

/// How a name is used. The type checker writes down what the program asks for; what that means for a reference is known only
/// with its type, see [`HirExpr::settle_use`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseKind {
    Local,
    Shared,
    Copy,
    Move,
    Promote,
    /// `&name` observes an outer binding in place. The owner stays live.
    Borrow,
    /// A read of a reference: it clones the handle.
    RefCopy,
    /// `move` or `promote` of a reference: it takes the handle out of the variable.
    RefMove,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct HirProgram {
    pub classes: Vec<HirClass>,
    pub enums: Vec<HirEnum>,
    pub functions: Vec<HirFunction>,
    /// Trait and impl signatures, so monomorphization can turn a call of `Trait.method` into a call
    /// of the impl's method. Empty after monomorphization.
    pub traits: Vec<HirTrait>,
    pub impls: Vec<HirImpl>,
}

/// `trait Name<..> { fun m(..) }`. In a method, `Param(0)` is `Self`, then come the trait's
/// parameters and the method's own; `generics` names them in that order.
#[derive(Debug, Clone, PartialEq)]
pub struct HirTrait {
    pub name: String,
    pub methods: Vec<HirTraitMethod>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirTraitMethod {
    pub name: String,
    pub generics: Vec<String>,
    /// How many of `generics` are the method's own (the last ones).
    pub own_generics: usize,
    /// Starts with `this: &Self`.
    pub params: Vec<TyId>,
    pub ret: TyId,
}

/// `impl<..> Trait<trait_args> for self_ty`, over the impl's own `Param`s.
#[derive(Debug, Clone, PartialEq)]
pub struct HirImpl {
    pub trait_name: String,
    pub generics: Vec<String>,
    pub trait_args: Vec<TyId>,
    pub self_ty: TyId,
    /// Method name and the name of its `HirFunction`.
    pub methods: Vec<(String, String)>,
    /// `type Item = X`, for normalizing projections of the impl's self type.
    pub assoc: Vec<(String, TyId)>,
    /// `F: Fn(..) -> R` bounds as (`F`, `R`): a callable `F` fixes impl parameters only `R` mentions.
    pub callable_rets: Vec<(TyId, TyId)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirClass {
    pub name: String,
    /// Type parameter names; `TyData::Param(i)` in field types refers to `generics[i]`.
    pub generics: Vec<String>,
    pub fields: Vec<HirClassField>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirEnum {
    pub name: String,
    /// Type parameter names; `TyData::Param(i)` in payload types refers to `generics[i]`.
    pub generics: Vec<String>,
    /// In declaration order; the index is the variant's tag.
    pub variants: Vec<HirVariant>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirVariant {
    pub name: String,
    /// Payload fields; empty for a unit variant.
    pub fields: Vec<HirClassField>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirClassField {
    pub name: String,
    pub ty: TyId,
    pub span: Span,
    /// None denotes the user's input; prelude spans need their separate source file.
    pub source: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirFunction {
    pub name: String,
    /// Type parameter names, owner class first; `TyData::Param(i)` refers to `generics[i]`.
    pub generics: Vec<String>,
    pub name_span: Span,
    /// None denotes the user's input; prelude spans need their separate source file.
    pub source: Option<&'static str>,
    pub params: Vec<HirParam>,
    /// `Some(n)` for a lifted closure: its first `n` `params` are captures, which codegen passes as the one
    /// environment pointer every closure takes (also with `n == 0`). `None` for every ordinary function.
    pub env_params: Option<usize>,
    /// How a lifted closure reaches each of its leading capture parameters (parallel to `captures`, `INV-2.1`).
    pub env_modes: Vec<CaptureMode>,
    pub return_ty: TyId,
    /// `F: Fn(..) -> R` bounds as (`F`, `R`), as in `HirImpl`.
    pub callable_rets: Vec<(TyId, TyId)>,
    pub body: HirBlock,
}

/// Where a lifted closure's captured variables live (RFC 0007).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    /// A copy made when the closure is built, reloaded on each call (an `Fn` closure).
    ByValue,
    /// The environment holds the outer variable's address (a plain `FnMut` closure).
    ByAddress,
    /// The environment owns the value and the body updates it there (a `move` `FnMut` closure).
    InPlace,
}

/// An outer binding a closure uses; `ty` is the binding's type and `mode` says how the closure takes it (RFC 0007, D1).
#[derive(Debug, Clone, PartialEq)]
pub struct HirCapture {
    pub name: String,
    pub ty: TyId,
    pub mode: CaptureMode,
    /// The name in the `move (..)` list, for diagnostics.
    pub span: Option<crate::span::Span>,
}

pub use crate::ty::ClosureKind;

#[derive(Debug, Clone, PartialEq)]
pub struct HirParam {
    pub kind: ast::BindingKind,
    pub name: String,
    pub ty: TyId,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct HirBlock {
    pub stmts: Vec<HirStmt>,
    pub span: Option<Span>,
    /// One source span per statement; lowering preserves statement order and count.
    pub statement_spans: Vec<Span>,
    /// Lowered from `unsafe { ... }`.
    pub unsafe_: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HirStmt {
    Return {
        value: Option<HirExpr>,
    },
    Block(HirBlock),
    VarDecl {
        kind: ast::BindingKind,
        name: String,
        ty: TyId,
        value: HirExpr,
    },
    Assign {
        target: HirAssignTarget,
        value: HirExpr,
    },
    Expr(HirExpr),
    For {
        name: String,
        iter: HirExpr,
        body: HirBlock,
    },
    While {
        cond: HirExpr,
        body: HirBlock,
    },
    Break {
        span: Span,
    },
    Continue {
        span: Span,
    },
    MoveBlock {
        /// `None` = capture list omitted in the source; `Some(vec![])` = explicit empty.
        captures: Option<Vec<String>>,
        body: HirBlock,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum HirAssignTarget {
    Name {
        name: String,
    },
    Index {
        name: String,
        index: HirExpr,
    },
    /// `receiver.field =` updates a class object.
    Field {
        receiver: HirExpr,
        field: String,
        field_index: usize,
    },
}

impl HirAssignTarget {
    /// Local updated by this assignment. A class field store does not update its binding.
    pub fn binding_name(&self) -> Option<&str> {
        match self {
            HirAssignTarget::Name { name } | HirAssignTarget::Index { name, .. } => Some(name),
            HirAssignTarget::Field { .. } => None,
        }
    }

    pub fn index(&self) -> Option<&HirExpr> {
        match self {
            HirAssignTarget::Index { index, .. } => Some(index),
            HirAssignTarget::Name { .. } | HirAssignTarget::Field { .. } => None,
        }
    }

    pub fn receiver(&self) -> Option<&HirExpr> {
        match self {
            HirAssignTarget::Field { receiver, .. } => Some(receiver),
            HirAssignTarget::Name { .. } | HirAssignTarget::Index { .. } => None,
        }
    }
}

/// An expression annotated with the type it was inferred or checked at.
/// Identity of one HIR expression, unique within a program once [`number_nodes`] has run.
/// Spans are locations: literals have none and generic instances will share them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(u32);

impl NodeId {
    /// Not yet numbered (or synthetic); never a key for a fact.
    pub const DUMMY: NodeId = NodeId(u32::MAX);

    /// A planner-internal origin standing for "whatever the caller passed" (below `DUMMY`; numbered nodes never get here).
    pub const fn synthetic(k: u32) -> NodeId {
        NodeId(u32::MAX - 1 - k)
    }

    /// Raw token used inside `typeck` before `number_nodes` assigns final HIR ids.
    pub(crate) const fn from_raw(raw: u32) -> NodeId {
        NodeId(raw)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HirExpr {
    pub id: NodeId,
    pub ty: TyId,
    pub span: Option<Span>,
    pub kind: HirExprKind,
}

impl HirExpr {
    pub fn new(kind: HirExprKind, ty: TyId) -> Self {
        Self {
            id: NodeId::DUMMY,
            ty,
            span: None,
            kind,
        }
    }

    pub fn spanned(kind: HirExprKind, ty: TyId, span: Span) -> Self {
        Self {
            id: NodeId::DUMMY,
            ty,
            span: Some(span),
            kind,
        }
    }

    /// For the callee of a call: the function, method or builtin that is called. `None` for a call through a value, whose name says nothing about what runs.
    pub fn direct_callee(&self) -> Option<&str> {
        match &self.kind {
            HirExprKind::Ident { name, use_kind } if *use_kind != UseKind::Copy => Some(name),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HirExprKind {
    Int {
        value: i64,
    },
    Float {
        value: f64,
    },
    Str {
        value: String,
    },
    ArrayLit {
        elements: Vec<HirExpr>,
    },
    Index {
        receiver: Box<HirExpr>,
        index: Box<HirExpr>,
        use_kind: UseKind,
    },
    Slice {
        receiver: Box<HirExpr>,
        lo: Box<HirExpr>,
        hi: Box<HirExpr>,
    },
    Ident {
        name: String,
        use_kind: UseKind,
    },
    None,
    Some(Box<HirExpr>),
    RefCreate(Box<HirExpr>),
    /// `ArenaRef<T>` -> `Ref<T>` (RFC 0008 section 3.3): the source stays a plain handle, the result is a counted lease.
    /// A semantic conversion, not a copy: the planner and MIR must see it. Lowered as `RefOp::Rehome` by the planner and
    /// the executable builder.
    ArenaToRef(Box<HirExpr>),
    /// `Ref<T>` -> `ArenaRef<T>`: the result is classified like a plain `ArenaRef`, so it may be Weak.
    RefToArena(Box<HirExpr>),
    ObjectConstruct {
        class_name: String,
        fields: Vec<HirExpr>,
    },
    /// `E.V(args)`; unit variants have no fields.
    EnumConstruct {
        enum_name: String,
        variant: String,
        fields: Vec<HirExpr>,
    },
    ObjectField {
        receiver: Box<HirExpr>,
        class_name: String,
        field_index: usize,
        name: String,
        safe: bool,
        /// What the field holds, with the class's parameters replaced. The expression's own type is a borrow of an object behind a borrow, and for `?.` always an optional.
        field_ty: TyId,
    },
    PresenceMatch {
        bindings: HirConditionalBindings,
        some_block: HirBlock,
        none_block: Option<HirBlock>,
    },
    /// `when` over patterns (#50). Not lowered yet: exhaustiveness is #51, codegen #53.
    Match {
        scrutinee: Box<HirExpr>,
        arms: Vec<HirArm>,
    },
    Binary {
        op: ast::BinOp,
        lhs: Box<HirExpr>,
        rhs: Box<HirExpr>,
    },
    Unary {
        op: ast::UnaryOp,
        expr: Box<HirExpr>,
    },
    Field {
        receiver: Box<HirExpr>,
        name: String,
        safe: bool,
    },
    Call {
        callee: Box<HirExpr>,
        args: Vec<HirExpr>,
    },
    /// A closure value: the lifted function `function` (monomorphization, RFC 0007) plus the captured
    /// values, in the order of the function's leading parameters. Never produced by typeck.
    MakeClosure {
        function: String,
        captures: Vec<HirExpr>,
        /// How it takes each capture (parallel to `captures`, `INV-2.1`). Its call contract is in its type (`TyCtx::closure_kind`).
        modes: Vec<CaptureMode>,
        is_move: bool,
    },
    /// A closure body kept from source (RFC 0007); monomorphization lifts it into a function.
    Closure {
        /// The AST closure it was checked from; keys its region in the arena report.
        id: crate::span::AstId,
        params: Vec<HirParam>,
        body: HirBlock,
        is_move: bool,
        /// Outer bindings the body uses, in name order, each with its [`CaptureMode`].
        captures: Vec<HirCapture>,
    },
    If {
        cond: Box<HirExpr>,
        then_block: HirBlock,
        else_block: Option<HirBlock>,
    },
    Bool {
        value: bool,
    },
}

pub use crate::ast::peel_blocks;

impl ast::Peel for HirBlock {
    fn sole_inner_block(&self) -> Option<&Self> {
        match self.stmts.as_slice() {
            [HirStmt::Block(inner)] => Some(inner),
            _ => None,
        }
    }
}

pub fn peel_to_body(block: &HirBlock) -> &HirBlock {
    peel_blocks(block).0
}

#[cfg(test)]
mod peel_tests {
    use super::*;

    #[test]
    fn collapses_nested_bare_blocks() {
        let leaf = HirBlock::default();
        let mid = HirBlock { stmts: vec![HirStmt::Block(leaf)], ..HirBlock::default() };
        let outer = HirBlock { stmts: vec![HirStmt::Block(mid)], ..HirBlock::default() };
        let (peeled, n) = peel_blocks(&outer);
        assert_eq!(n, 2);
        assert!(peeled.stmts.is_empty());
    }
}
