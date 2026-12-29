//! MIR data types (RFC 0006 3.1, 3.2, 3.2.1, 3.2.2). Plain data: no behaviour beyond small walkers.

use crate::ast::{BinOp, PatLit};
use crate::hir::NodeId;
use crate::region_walk::RegionSite;
use crate::span::Span;
use crate::ty::TyId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Local(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RegionId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HiddenKind {
    CallerParent,
    ResultSink,
    /// Holds the arena token of one region; `RegionReset` reassigns it (3.2.2 item 4).
    RegionArena,
    /// The arena made by `ArenaCreateDynamic`.
    DynamicArena,
    /// Runtime debug scope token (`-g`): `StorageLive` enters the scope, `StorageDead` leaves it (#226).
    DebugScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalKind {
    Arg,
    Var,
    Val,
    Temp,
    Return,
    Hidden(HiddenKind),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LocalDecl {
    pub ty: TyId,
    pub kind: LocalKind,
    pub name: Option<String>,
    /// Innermost report region open where the local was declared (allocation planning, M4b).
    pub region: RegionId,
}

/// What the runtime registry needs to name an allocation, copy or slot (3.2.2 item 7).
#[derive(Debug, Clone, PartialEq)]
pub struct DebugLabel {
    pub name: String,
    pub ty: TyId,
    pub span: Span,
    pub source: Option<&'static str>,
    pub declaration: bool,
    /// Parameter position, for DWARF `arg` variables.
    pub argument: Option<u32>,
    /// Slot labels: the owning arena and, for array elements, the runtime index.
    pub owner: Option<ArenaTarget>,
    pub index: Option<Operand>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Proj {
    Field(u32),
    Index(Box<Operand>),
    Deref,
    Variant(u32),
    Some,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub local: Local,
    pub proj: Vec<Proj>,
}

impl Operand {
    pub fn place(&self) -> Option<&Place> {
        match self {
            Operand::Copy(p) | Operand::Move(p) | Operand::Reborrow(p) => Some(p),
            Operand::Const(_) => None,
        }
    }
}

impl Place {
    pub fn local(local: Local) -> Place {
        Place { local, proj: Vec::new() }
    }
    pub fn is_bare(&self) -> bool {
        self.proj.is_empty()
    }
    /// No projection but `Deref`, which LLVM lowers to the same address and type: for a buffer, the local itself. The
    /// shared half of the buffer-place classification (`lease::Ctx::buf_local`, `verify`'s buffer operand check).
    pub fn is_deref_only(&self) -> bool {
        self.proj.iter().all(|x| matches!(x, Proj::Deref))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Const {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Unit,
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    Copy(Place),
    Move(Place),
    /// A view passed on (RFC 3.10).
    Reborrow(Place),
    Const(Const),
}

/// The arena an allocating op names explicitly (INV-MIR-2).
#[derive(Debug, Clone, PartialEq)]
pub enum ArenaTarget {
    Current,
    Region(RegionId),
    Home(Local),
    ResultSink,
    CallerParent,
    ObjectArena(Local),
    Fresh(u32),
    Root,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AllocKind {
    Object { class: String },
    EnumSlot { enum_name: String, variant: u32 },
    String,
    Array,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DropGlue {
    RefSlot,
    Enum(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirUnOp {
    Not,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Rvalue {
    Use(Operand),
    Binary(BinOp, Operand, Operand),
    Unary(MirUnOp, Operand),
    Cast(Operand, TyId),
    Len(Place),
    Slice { base: Operand, lo: Operand, hi: Operand },
    /// A closure value (RFC 0007): the environment `{ code pointer of `function`, captures... }`,
    /// allocated in the current region (none for a closure without captures).
    /// `modes[i]`: how capture `i` is taken (`ByValue`, `ByAddress`, or `InPlace`, parallel to `captures`).
    /// `arena` holds the environment: the current region, or the result sink when the closure is returned.
    /// `owned_refs[i]`: capture `i` is a direct `Ref`/`ArenaRef` owned by the environment (`modes[i] == InPlace && is_managed_ref`).
    Closure { function: String, captures: Vec<Operand>, modes: Vec<crate::hir::CaptureMode>, owned_refs: Vec<bool>, arena: ArenaTarget },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntrinsicOp {
    PrintInt,
    PrintlnInt,
    PrintStr,
    PrintlnStr,
    StringEq,
    Utf8Valid,
    /// `stringFromUtf8(bytes, start, count)`: a `String?` allocated in `arena`.
    StringFromUtf8,
    Concat,
    StrongCount,
    WeakCount,
    /// `Buf<T>` primitives (#285). The builder guards indexes and sizes first (`build/buf.rs`).
    /// `bufAlloc(arena, cap)`: a `Buf` of `cap` slots in the `Arena` operand.
    BufAlloc,
    /// `bufEmpty()`: a `{null, 0}` `Buf`; owns no memory and registers no drop.
    BufEmpty,
    /// `(buf, i)`: slot `i`.
    SlotLoad,
    /// `(buf, i, v)`: writes slot `i`.
    SlotStore,
    /// `(buf, i)`: moves the value out of slot `i`; a `Ref` slot is left `None`.
    SlotTake,
    /// `(buf, i)`: releases a `Ref` in slot `i` (leaving `None`); a no-op for other slot types.
    SlotDrop,
    /// `(receiver, buf, i)`: a view of slot `i` of a `Vec` (`&v[i]`, `&rw v[i]`); the receiver only names the locked vector.
    SlotView,
    SlotViewRw,
    /// `(buf, newCap)`: a new `Buf` in `arena` holding a copy of the old `cap` slots.
    BufGrow,
    /// `(segbuf)`: a `SegBuf` with one more segment, allocated in `arena` (#364).
    SegGrow,
    /// `(buf)`: its slot count.
    BufCap,
    /// `arenaOf(this)`, no args: the arena `ObjectArena(this)` names.
    ArenaOf,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RefOp {
    /// `adaptive`: the destination slot is an adaptive `Ref<T>`, so the runtime may classify the handle `Back` (RFC 0008 §6.2).
    /// The flag says which classifier runs; it does not say the result is backward.
    Create { dst: Place, source: ArenaTarget, target: ArenaTarget, object: Operand, adaptive: bool },
    Clone { dst: Place, src: Operand },
    MoveOut { dst: Place, src: Place },
    /// `fresh`: the slot is uninitialized arena memory, so it is zeroed before the store.
    Store { slot: Place, owner: ArenaTarget, value: Operand, fresh: bool, adaptive: bool },
    /// `keep`: the value of a block goes on to a region of this body around it, as an `ArenaRef` that stays one (RFC 0008 §5.5). A `Strong` handle passes as it
    /// is, and `owner` takes over the lease it has. Every other one (`None`, `Arena`, `Borrow`, `Weak`) is made for `owner`, as without the flag; `Back` is no
    /// kind of an `ArenaRef`. It says how the value is transferred, not where its object is.
    Rehome { dst: Place, owner: ArenaTarget, value: Operand, adaptive: bool, keep: bool },
    Drop(Operand),
    Eq { dst: Place, lhs: Operand, rhs: Operand },
    /// Consumes `value` (3.2.2 item 2).
    Count { dst: Place, value: Operand, weak: bool },
    IsNone { dst: Place, value: Operand },
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    Assign(Place, Rvalue),
    Alloc { dst: Place, kind: AllocKind, arena: ArenaTarget },
    ArenaCreateDynamic { dst: Local, parent: ArenaTarget, scoped: bool },
    RegisterStrongRoot { owner: ArenaTarget, arena: Local },
    CopyInto { dst: Place, src: Place, arena: ArenaTarget },
    Borrow { dst: Place, src: Place, rw: bool },
    Move { dst: Place, src: Place },
    Promote { dst: Place, src: Place, arena: ArenaTarget },
    Ref(RefOp),
    Observe { obs: Local, object: Local, absent: Local, value: Operand },
    ObservationRegister { arena: ArenaTarget, obs: Local },
    ObservationRelease(Local),
    RegisterDrop { arena: ArenaTarget, place: Place, glue: DropGlue },
    RegionEnter(RegionId),
    RegionExit(RegionId),
    RegionReset { region: RegionId, dst: Local },
    /// `arena` is the allocation arena of ops that return fresh bytes (`concat`, `stringFromUtf8`).
    Intrinsic { dst: Option<Place>, op: IntrinsicOp, args: Vec<Operand>, arena: Option<ArenaTarget> },
    StorageLive(Local),
    StorageDead(Local),
    /// RFC 0008 §8.4: the only place a collection may run (`if pending { bork_gc_poll_tracked() }`).
    CollectionSafepoint,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    pub span: Span,
    pub node: Option<NodeId>,
    pub kind: StmtKind,
    pub debug: Option<DebugLabel>,
    /// Innermost report region open at this statement, pushed or not (allocation planning, M4b).
    pub region: RegionId,
}

/// `MirPat` mirrors `HirPatKind` (3.2.1).
#[derive(Debug, Clone, PartialEq)]
pub enum MirPat {
    Wildcard,
    Bind,
    Lit(PatLit),
    Variant { enum_name: String, index: u32, fields: Vec<MirPat> },
    Some(Box<MirPat>),
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirArm {
    pub pat: MirPat,
    /// Borrows of the matched value; the arm never owns the payload.
    pub bindings: Vec<(Local, Place)>,
    pub target: BlockId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortReason {
    Binop,
    Bounds,
    NegativeCapacity,
    Utf8Range,
    NullUnwrap,
    MatchFallthrough,
    /// `bufGrow` to a capacity not larger than the current one.
    BufGrow,
    /// An explicit `abort()`.
    Explicit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TermKind {
    Goto(BlockId),
    Switch { value: Operand, cases: Vec<(i64, BlockId)>, otherwise: BlockId },
    /// Arms tried in source order; no match is `Unreachable` (typeck proved exhaustiveness).
    Match { scrutinee: Place, arms: Vec<MirArm> },
    Call {
        callee: String,
        args: Vec<Operand>,
        /// Hidden arena arguments the callee's `CallAbi` asks for.
        hidden: Vec<ArenaTarget>,
        dest: Place,
        target: Option<BlockId>,
        /// Indexes of `args` the result borrows from (#202 forward compatibility).
        ret_borrows: Vec<u32>,
        /// The method of the prelude `Vec` this call is (`push`), `None` for every other callee, a user class `Vec` included.
        vec_method: Option<String>,
        /// What the result may alias, as the allocation planner derived it from the callee's return paths. `Unknown` unless the
        /// builder copied a `Fresh` from the plan: a claim nothing in the MIR proves, which the verifier does not honour (see `RetOrigin`).
        ret_origin: RetOrigin,
    },
    /// A call through a closure value (RFC 0007); `hidden` as for `Call`.
    CallClosure {
        callee: Operand,
        args: Vec<Operand>,
        hidden: Vec<ArenaTarget>,
        dest: Place,
        target: Option<BlockId>,
    },
    Return,
    Unreachable,
    Abort(AbortReason),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Terminator {
    pub span: Span,
    pub node: Option<NodeId>,
    pub kind: TermKind,
    /// Innermost report region open at the terminator (allocation planning, M4b).
    pub region: RegionId,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Block {
    pub stmts: Vec<Statement>,
    /// `None` only while a body is being built; the verifier rejects it.
    pub term: Option<Terminator>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RegionInfo {
    pub parent: Option<RegionId>,
    pub site: RegionSite,
    /// `ArenaNode::id` of the report region this one was built from.
    pub arena: usize,
}

/// What the result of a call to a *known* callee may alias (RFC 0008 A5, call-result contract). Derived by
/// `mir::plan::derive_memory_plan` from the callee's return paths and copied into the call by the builder; every call built
/// any other way (hand-written MIR, a callee the plan cannot name) is `Unknown`. `Fresh` is the planner's claim, not evidence: the
/// verifier judges it like `Unknown` until it can prove it itself (#571, #576).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RetOrigin {
    /// The result may be, hold or point into any argument (a forwarded handle, a borrow, a value built from an argument) or
    /// anything an argument reaches.
    #[default]
    Unknown,
    /// Every return path of the callee yields a value it built itself (or a value that carries no pointer): the result
    /// neither aliases nor retains an argument's payload, so it lives only in the arenas the call was handed.
    Fresh,
}

/// Hidden parameters the function takes (`call_abi.rs` today).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CallAbi {
    pub caller_parent: bool,
    pub result_sink: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Body {
    /// Mono instance name (`id<i32>` or a plain function name).
    pub name: String,
    pub locals: Vec<LocalDecl>,
    pub blocks: Vec<Block>,
    pub regions: Vec<RegionInfo>,
    pub abi: CallAbi,
    /// The `Return` local.
    pub ret: Local,
    /// Field types of every class instance by mono name, so the verifier can type a projected place (#412).
    pub classes: std::rc::Rc<std::collections::HashMap<String, Vec<TyId>>>,
    /// Per-capture modes of a lifted closure body (empty for ordinary functions; `INV-2.1`, `#558`).
    pub env_modes: Vec<crate::hir::CaptureMode>,
}

impl Body {
    pub fn local(&self, local: Local) -> Option<&LocalDecl> {
        self.locals.get(local.0 as usize)
    }
}

/// One thing a statement or terminator touches, for the verifier and printers.
pub enum Use<'a> {
    /// Writes to a place.
    Def(&'a Place),
    /// Reads a place without consuming it.
    Read(&'a Place),
    /// Reads a place and takes ownership of it (`Move`, `RefMoveOut`).
    Consume(&'a Place),
    Op(&'a Operand),
    Arena(&'a ArenaTarget),
    /// A bare local written or read directly (dynamic arenas, observations, region tokens).
    Local(Local),
    Region(RegionId),
}

fn rvalue_uses<'a>(r: &'a Rvalue, f: &mut dyn FnMut(Use<'a>)) {
    match r {
        Rvalue::Use(a) | Rvalue::Unary(_, a) | Rvalue::Cast(a, _) => f(Use::Op(a)),
        Rvalue::Binary(_, a, b) => {
            f(Use::Op(a));
            f(Use::Op(b));
        }
        Rvalue::Len(p) => f(Use::Read(p)),
        Rvalue::Slice { base, lo, hi } => {
            f(Use::Op(base));
            f(Use::Op(lo));
            f(Use::Op(hi));
        }
        Rvalue::Closure { captures, arena, .. } => {
            captures.iter().for_each(|c| f(Use::Op(c)));
            f(Use::Arena(arena));
        }
    }
}

impl StmtKind {
    /// Operands and sources are reported before destinations.
    pub fn walk<'a>(&'a self, f: &mut dyn FnMut(Use<'a>)) {
        match self {
            StmtKind::Assign(dst, r) => {
                rvalue_uses(r, f);
                f(Use::Def(dst));
            }
            StmtKind::Alloc { dst, arena, .. } => {
                f(Use::Arena(arena));
                f(Use::Def(dst));
            }
            StmtKind::ArenaCreateDynamic { dst, parent, .. } => {
                f(Use::Arena(parent));
                f(Use::Local(*dst));
            }
            StmtKind::RegisterStrongRoot { owner, arena } => {
                f(Use::Arena(owner));
                f(Use::Local(*arena));
            }
            StmtKind::CopyInto { dst, src, arena } | StmtKind::Promote { dst, src, arena } => {
                f(Use::Arena(arena));
                f(Use::Read(src));
                f(Use::Def(dst));
            }
            StmtKind::Borrow { dst, src, .. } => {
                f(Use::Read(src));
                f(Use::Def(dst));
            }
            StmtKind::Move { dst, src } => {
                f(Use::Consume(src));
                f(Use::Def(dst));
            }
            StmtKind::Ref(op) => match op {
                RefOp::Create { dst, source, target, object, .. } => {
                    f(Use::Arena(source));
                    f(Use::Arena(target));
                    f(Use::Op(object));
                    f(Use::Def(dst));
                }
                RefOp::Clone { dst, src } => {
                    f(Use::Op(src));
                    f(Use::Def(dst));
                }
                RefOp::MoveOut { dst, src } => {
                    f(Use::Consume(src));
                    f(Use::Def(dst));
                }
                RefOp::Store { slot, owner, value, .. } => {
                    f(Use::Arena(owner));
                    f(Use::Op(value));
                    f(Use::Def(slot));
                }
                RefOp::Rehome { dst, owner, value, .. } => {
                    f(Use::Arena(owner));
                    f(Use::Op(value));
                    f(Use::Def(dst));
                }
                RefOp::Drop(v) => f(Use::Op(v)),
                RefOp::Eq { dst, lhs, rhs } => {
                    f(Use::Op(lhs));
                    f(Use::Op(rhs));
                    f(Use::Def(dst));
                }
                RefOp::Count { dst, value, .. } | RefOp::IsNone { dst, value } => {
                    f(Use::Op(value));
                    f(Use::Def(dst));
                }
            },
            StmtKind::Observe { obs, object, absent, value } => {
                f(Use::Op(value));
                f(Use::Local(*obs));
                f(Use::Local(*object));
                f(Use::Local(*absent));
            }
            StmtKind::ObservationRegister { arena, obs } => {
                f(Use::Arena(arena));
                f(Use::Local(*obs));
            }
            StmtKind::CollectionSafepoint => {}
            StmtKind::ObservationRelease(l) | StmtKind::StorageLive(l) | StmtKind::StorageDead(l) => {
                f(Use::Local(*l))
            }
            StmtKind::RegisterDrop { arena, place, .. } => {
                f(Use::Arena(arena));
                f(Use::Read(place));
            }
            StmtKind::RegionEnter(r) | StmtKind::RegionExit(r) => f(Use::Region(*r)),
            StmtKind::RegionReset { region, dst } => {
                f(Use::Region(*region));
                f(Use::Local(*dst));
            }
            StmtKind::Intrinsic { dst, args, arena, .. } => {
                args.iter().for_each(|a| f(Use::Op(a)));
                if let Some(a) = arena {
                    f(Use::Arena(a));
                }
                if let Some(d) = dst {
                    f(Use::Def(d));
                }
            }
        }
    }
}

impl TermKind {
    pub fn walk<'a>(&'a self, f: &mut dyn FnMut(Use<'a>)) {
        match self {
            TermKind::Switch { value, .. } => f(Use::Op(value)),
            TermKind::Match { scrutinee, arms } => {
                f(Use::Read(scrutinee));
                for arm in arms {
                    for (bound, place) in &arm.bindings {
                        f(Use::Local(*bound));
                        f(Use::Read(place));
                    }
                }
            }
            TermKind::Call { args, hidden, dest, .. } => {
                args.iter().for_each(|a| f(Use::Op(a)));
                hidden.iter().for_each(|a| f(Use::Arena(a)));
                f(Use::Def(dest));
            }
            TermKind::CallClosure { callee, args, hidden, dest, .. } => {
                f(Use::Op(callee));
                args.iter().for_each(|a| f(Use::Op(a)));
                hidden.iter().for_each(|a| f(Use::Arena(a)));
                f(Use::Def(dest));
            }
            TermKind::Goto(_) | TermKind::Return | TermKind::Unreachable | TermKind::Abort(_) => {}
        }
    }

    /// A call to a user function or through a closure: the callee may reach a safepoint before it returns.
    pub fn is_call(&self) -> bool {
        matches!(self, TermKind::Call { .. } | TermKind::CallClosure { .. })
    }

    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            TermKind::Goto(b) => vec![*b],
            TermKind::Switch { cases, otherwise, .. } => {
                cases.iter().map(|(_, b)| *b).chain([*otherwise]).collect()
            }
            TermKind::Match { arms, .. } => arms.iter().map(|a| a.target).collect(),
            TermKind::Call { target, .. } | TermKind::CallClosure { target, .. } => target.iter().copied().collect(),
            TermKind::Return | TermKind::Unreachable | TermKind::Abort(_) => Vec::new(),
        }
    }
}
