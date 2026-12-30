//! The memory events of MIR (RFC 0009 §3, #572): the one place that says what a statement or terminator does to memory.
//!
//! An event sequence states what the lowered instruction does, in an order it really has. It does not say that the fields of an environment that own nothing are written (the value of the closure
//! covers them), and it names `hi` of a slice, the receiver of a view and the arena of a closure without captures, which the lowering never
//! touches. The access oracle (`access`) lists each. What an analysis may rely on:
//! - the operands an instruction names are read or consumed before its effects, and on an edge of a `Match` each binding is read
//!   before it is written;
//! - for each destination slot, the new value is linked before the previous content of that slot, and before the incoming value it
//!   was made from, is unlinked;
//! - a slot is written before its previous content is unlinked: an unlink may destroy an arena and run drops that read the slot;
//! - `RegionReset` ends the old arena instance before it creates the new one.
//!
//! There is no such order between different slots (a closure with several owned references), among the aggregate effects of a
//! `CopyInto`, or among operand reads.
//!
//! An event on a place includes the reads of its base handles and index operands; `Home(l)` and `ObjectArena(l)` include the read of
//! the handle `l`. The dictionary names a condition (`When`) and never answers it: it has no types and no facts of an analysis.
//! Events borrow from the MIR and nothing is allocated to make them.
//!
//! [`Use`], the older view, is derived from the events in its historical shape. It says nothing about order or effects.

use super::body::*;
use crate::hir::CaptureMode;

/// How far an access goes: `Handle` takes only the bits of the value (a handle is copied, moved, compared, dropped). `Target` may go on to what the
/// value leads to; it is what every access has that is not known to take the bits only, not a proof of a dereference.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Depth {
    Handle,
    Target,
}

/// A slot of a buffer: not a place of a local.
#[derive(Clone, Copy, Debug)]
pub struct Cell<'a> {
    /// The buffer operand; a constant if the instruction names none.
    pub buf: &'a Operand,
    pub at: At<'a>,
}

#[derive(Clone, Copy, Debug)]
pub enum At<'a> {
    Index(&'a Operand),
    /// Slot `i`, lent for writing (`SlotViewRw`).
    Lend(&'a Operand),
    All,
    /// The slots a `SegGrow` adds.
    Next,
}

/// Where a value is read from.
#[derive(Clone, Copy, Debug)]
pub enum Src<'a> {
    /// An operand, with its form: `Copy`, `Move` or `Reborrow`.
    Op(&'a Operand),
    /// A place the instruction names as a place.
    Place(&'a Place),
    Cell(Cell<'a>),
    /// The return local, which `Return` loads.
    Ret,
}

impl<'a> Src<'a> {
    /// The place read, if it is one: not a slot of a buffer, not the return local, not a constant.
    pub fn place(self) -> Option<&'a Place> {
        match self {
            Src::Op(o) => o.place(),
            Src::Place(p) => Some(p),
            Src::Cell(_) | Src::Ret => None,
        }
    }
}

/// Where a value is written to.
#[derive(Clone, Copy, Debug)]
pub enum Slot<'a> {
    Place(&'a Place),
    Local(Local),
    Cell(Cell<'a>),
    /// Field `i` of the environment the statement makes.
    Env(u32),
    /// Every slot of a handle inside the value the statement makes in this place: the elements of a new buffer, what a deep copy made.
    Contents(&'a Place),
}

#[derive(Clone, Copy, Debug)]
pub enum WriteKind<'a> {
    /// The slot is zeroed before it is stored to (`Store` with `fresh`, an owned capture).
    Zero,
    /// `Assign` of an operand.
    Assign,
    /// The `Move` statement.
    Move,
    Cast,
    /// `Assign` of something computed (`Unary`, `Binary`, `Len`).
    Rvalue,
    Slice,
    Borrow { rw: bool },
    CopyInto,
    Promote,
    Bind,
    Alloc { kind: &'a AllocKind, arena: &'a ArenaTarget },
    /// A closure value.
    Env { function: &'a str, captures: &'a [Operand], arena: &'a ArenaTarget },
    Create,
    Clone,
    MoveOut,
    Rehome,
    Store,
    /// The result of an intrinsic, or the slot it writes. The slots of a new buffer of references are `None`.
    Intrinsic(IntrinsicOp),
    /// The result of an operation on references (`Eq`, `Count`, `IsNone`).
    Computed,
    Observed,
    CallResult,
}

#[derive(Clone, Copy, Debug)]
pub enum ArenaEvent<'a> {
    /// The instruction names an arena as an operand.
    Name(&'a ArenaTarget),
    Enter(RegionId),
    Dynamic(Local),
    /// The next instance of the region's arena, after `RegionReset` ended the last one.
    Again { region: RegionId, dst: Local },
    End(RegionId),
    /// The arena in `Local` is rooted in the owner named before it.
    Root(Local),
}

/// What is moved or given up.
#[derive(Clone, Copy, Debug)]
pub enum Of<'a> {
    /// What a slot holds: the slot holds `None` afterwards, under the same condition; for an `Unlink` it is emptied before the release.
    Emptied(Slot<'a>),
    /// What a slot held before this instruction wrote it.
    Previous(Slot<'a>),
    /// What an operand holds; the operand is not emptied.
    Value(&'a Operand),
}

/// The operation that unlinks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum By {
    Store,
    Rehome,
    Drop,
    Count,
    Eq,
    Slot,
    Env,
}

#[derive(Clone, Copy, Debug)]
pub enum LeaseOp<'a> {
    /// A handle is made for the owner of `to`. Whether it is counted is the runtime's classification; `None` has no lease.
    Link { to: Slot<'a> },
    Unlink { of: Of<'a>, by: By },
    Move { from: Of<'a>, to: Slot<'a> },
    /// The slot is registered to be released with the arena named before it. For [`Slot::Contents`] and buffer cells the glue is not one kind of
    /// the MIR (a slot's, an enum's or a buffer's release): [`DropGlue::RefSlot`] stands for "releases handles".
    Register { slot: Slot<'a>, glue: &'a DropGlue },
    /// The arena named before it keeps the arena of each object `slot` holds: one more counted lease, if that arena is dynamic and another one
    /// (`bork_arena_root_strong_if_dynamic`). Not [`ArenaEvent::Root`], which takes over the lease the creator of an arena had.
    Root { slot: Slot<'a> },
}

/// The condition of a lease effect, which the dictionary cannot decide.
#[derive(Clone, Copy, Debug)]
pub enum When<'a> {
    Always,
    /// The element of the buffer named here is a `Ref` or an `ArenaRef`.
    RefElement(Src<'a>),
    /// The copy of the value in this place makes handles of its own for managed references: it clones them and registers their release, and the
    /// lowering does neither without the other (an owning array, a `Vec` or `SegVec`, an enum with a `Ref` payload, an environment with owned
    /// captures). "May": a closure without copy glue shares its environment, and a `None` or empty value has nothing to clone.
    ClonesRefs(&'a Place),
    /// The value in this place holds objects its copy does not copy: in a nullable payload, an enum field or a closure capture, not in a `Vec`
    /// or an array, whose elements are copied bitwise. "May", as above.
    KeepsObjects(&'a Place),
    /// The value in this place carries no arena of its own (`TyCtx::is_homed`).
    Homed(&'a Place),
    /// The kind of this handle is known only at run time.
    Strong(&'a Operand),
    NotStrong(&'a Operand),
}

#[derive(Clone, Copy, Debug)]
pub enum ObserveEvent {
    Take(Local),
    Register(Local),
    Release(Local),
}

#[derive(Clone, Copy, Debug)]
pub enum Callee<'a> {
    Named(&'a str),
    Value(&'a Operand),
}

/// The call a terminator makes, as its [`Event::Invoke`] says it.
#[derive(Clone, Copy, Debug)]
pub struct Call<'a> {
    pub callee: Callee<'a>,
    pub args: &'a [Operand],
    pub hidden: &'a [ArenaTarget],
    pub dest: &'a Place,
}

#[derive(Clone, Copy, Debug)]
pub enum NoEvent<'a> {
    Const(&'a Operand),
    Safepoint,
    DebugScope(Local),
    ControlFlow,
}

#[derive(Clone, Copy, Debug)]
pub enum Event<'a> {
    Read { from: Src<'a>, depth: Depth },
    Consume { from: Src<'a>, depth: Depth },
    Write { to: Slot<'a>, from: Option<Src<'a>>, kind: WriteKind<'a> },
    /// The address of a captured variable is put into the environment, and with it the arena that is `home` to the variable, under the condition: a
    /// value whose arena cannot be read from the value. That arena is the one of the slot, not the one of what the slot holds.
    Expose { capture: &'a Operand, function: &'a str, index: u32, home: Option<(Local, When<'a>)> },
    Arena(ArenaEvent<'a>),
    Lease(LeaseOp<'a>, When<'a>),
    Observe(ObserveEvent),
    /// A call and what it is handed, not what the callee does. The reads of the operands are their own events; `dest` is named here and written
    /// only on the edge.
    Invoke { callee: Callee<'a>, args: &'a [Operand], hidden: &'a [ArenaTarget], dest: &'a Place },
    Nothing(NoEvent<'a>),
}

/// Stands for an operand an instruction should name and does not; the builder writes no such instruction.
const MISSING: &Operand = &Operand::Const(Const::Unit);
const REF_SLOT: &DropGlue = &DropGlue::RefSlot;

impl StmtKind {
    /// Operand reads come first, then the effects in the order the lowering has them.
    pub fn events<'a>(&'a self, f: &mut impl FnMut(Event<'a>)) {
        match self {
            StmtKind::Assign(dst, rvalue) => {
                let (from, kind) = rvalue_events(rvalue, f);
                f(Event::Write { to: Slot::Place(dst), from, kind });
            }
            StmtKind::Alloc { dst, kind, arena } => {
                f(name(arena));
                f(write(dst, None, WriteKind::Alloc { kind, arena }));
            }
            StmtKind::ArenaCreateDynamic { dst, parent, scoped: _ } => {
                f(name(parent));
                f(Event::Arena(ArenaEvent::Dynamic(*dst)));
            }
            StmtKind::RegisterStrongRoot { owner, arena } => {
                f(name(owner));
                f(Event::Arena(ArenaEvent::Root(*arena)));
            }
            StmtKind::CopyInto { dst, src, arena } => {
                f(name(arena));
                f(Event::Read { from: Src::Place(src), depth: Depth::Target });
                // Aggregates over the value: which handles and objects it holds depends on its type, and the lowering has its own order per type.
                let contents = Slot::Contents(dst);
                f(Event::Lease(LeaseOp::Link { to: contents }, When::ClonesRefs(src)));
                f(Event::Lease(LeaseOp::Register { slot: contents, glue: REF_SLOT }, When::ClonesRefs(src)));
                f(Event::Lease(LeaseOp::Root { slot: contents }, When::KeepsObjects(src)));
                f(write(dst, Some(Src::Place(src)), WriteKind::CopyInto));
            }
            // Nothing lowers `Promote`, so what it does cannot be checked against code.
            StmtKind::Promote { dst, src, arena } => {
                f(name(arena));
                f(Event::Read { from: Src::Place(src), depth: Depth::Target });
                f(write(dst, Some(Src::Place(src)), WriteKind::Promote));
            }
            // The handle is copied; the address of the variable it was in does not escape.
            StmtKind::Borrow { dst, src, rw } => {
                f(Event::Read { from: Src::Place(src), depth: Depth::Handle });
                f(write(dst, Some(Src::Place(src)), WriteKind::Borrow { rw: *rw }));
            }
            StmtKind::Move { dst, src } => {
                f(Event::Consume { from: Src::Place(src), depth: Depth::Handle });
                f(write(dst, Some(Src::Place(src)), WriteKind::Move));
            }
            StmtKind::Ref(op) => op.events(f),
            StmtKind::Observe { obs, object, absent, value } => {
                operand(value, Depth::Target, f);
                f(Event::Observe(ObserveEvent::Take(*obs)));
                for l in [object, absent] {
                    f(Event::Write { to: Slot::Local(*l), from: None, kind: WriteKind::Observed });
                }
            }
            StmtKind::ObservationRegister { arena, obs } => {
                f(name(arena));
                f(Event::Observe(ObserveEvent::Register(*obs)));
            }
            StmtKind::ObservationRelease(obs) => f(Event::Observe(ObserveEvent::Release(*obs))),
            StmtKind::RegisterDrop { arena, place, glue } => {
                f(name(arena));
                f(Event::Lease(LeaseOp::Register { slot: Slot::Place(place), glue }, When::Always));
            }
            StmtKind::RegionEnter(r) => f(Event::Arena(ArenaEvent::Enter(*r))),
            StmtKind::RegionExit(r) => f(Event::Arena(ArenaEvent::End(*r))),
            StmtKind::RegionReset { region, dst } => {
                f(Event::Arena(ArenaEvent::End(*region)));
                f(Event::Arena(ArenaEvent::Again { region: *region, dst: *dst }));
            }
            StmtKind::StorageLive(l) | StmtKind::StorageDead(l) => f(Event::Nothing(NoEvent::DebugScope(*l))),
            // It names no place. What a collection there may free is for the safepoint rules.
            StmtKind::CollectionSafepoint => f(Event::Nothing(NoEvent::Safepoint)),
            StmtKind::Intrinsic { dst, op, args, arena } => {
                for a in args {
                    operand(a, Depth::Target, f);
                }
                if let Some(a) = arena {
                    f(name(a));
                }
                let from = buffer_events(*op, args, dst.as_ref(), f);
                if let Some(d) = dst {
                    f(write(d, from, WriteKind::Intrinsic(*op)));
                }
            }
        }
    }

    /// The older view: operands and sources are reported before destinations.
    pub fn walk<'a>(&'a self, f: &mut dyn FnMut(Use<'a>)) {
        self.events(&mut |e| as_use(e, f));
    }
}

#[inline]
fn operand<'a>(op: &'a Operand, depth: Depth, f: &mut impl FnMut(Event<'a>)) {
    match op {
        Operand::Copy(_) | Operand::Reborrow(_) => f(Event::Read { from: Src::Op(op), depth }),
        Operand::Move(_) => f(Event::Consume { from: Src::Op(op), depth }),
        Operand::Const(_) => f(Event::Nothing(NoEvent::Const(op))),
    }
}

#[inline]
fn name<'a>(a: &'a ArenaTarget) -> Event<'a> {
    Event::Arena(ArenaEvent::Name(a))
}

#[inline]
fn write<'a>(to: &'a Place, from: Option<Src<'a>>, kind: WriteKind<'a>) -> Event<'a> {
    Event::Write { to: Slot::Place(to), from, kind }
}

/// Everything but the write of the destination, and what that write is.
fn rvalue_events<'a>(rvalue: &'a Rvalue, f: &mut impl FnMut(Event<'a>)) -> (Option<Src<'a>>, WriteKind<'a>) {
    match rvalue {
        Rvalue::Use(a) => {
            operand(a, Depth::Handle, f);
            (Some(Src::Op(a)), WriteKind::Assign)
        }
        Rvalue::Unary(_, a) => {
            operand(a, Depth::Target, f);
            (None, WriteKind::Rvalue)
        }
        Rvalue::Cast(a, _) => {
            operand(a, Depth::Target, f);
            (Some(Src::Op(a)), WriteKind::Cast)
        }
        Rvalue::Binary(_, a, b) => {
            operand(a, Depth::Target, f);
            operand(b, Depth::Target, f);
            (None, WriteKind::Rvalue)
        }
        Rvalue::Len(p) => {
            f(Event::Read { from: Src::Place(p), depth: Depth::Target });
            (None, WriteKind::Rvalue)
        }
        Rvalue::Slice { base, lo, hi } => {
            operand(base, Depth::Target, f);
            operand(lo, Depth::Target, f);
            operand(hi, Depth::Target, f);
            (Some(Src::Op(base)), WriteKind::Slice)
        }
        Rvalue::Closure { function, captures, modes, owned_refs, arena } => {
            for (i, c) in captures.iter().enumerate() {
                if modes.get(i) == Some(&CaptureMode::ByAddress) {
                    f(Event::Expose { capture: c, function, index: i as u32, home: c.place().map(|p| (p.local, When::Homed(p))) });
                } else {
                    operand(c, Depth::Target, f);
                }
            }
            f(name(arena));
            // A reference the environment owns is stored like into any slot: zeroed, stored, registered.
            for (i, c) in captures.iter().enumerate() {
                if owned_refs.get(i) == Some(&true) {
                    let env = Slot::Env(i as u32);
                    f(Event::Write { to: env, from: None, kind: WriteKind::Zero });
                    f(Event::Lease(LeaseOp::Link { to: env }, When::Always));
                    f(Event::Write { to: env, from: Some(Src::Op(c)), kind: WriteKind::Store });
                    f(Event::Lease(LeaseOp::Unlink { of: Of::Value(c), by: By::Env }, When::Always));
                    f(Event::Lease(LeaseOp::Register { slot: env, glue: REF_SLOT }, When::Always));
                }
            }
            (None, WriteKind::Env { function, captures, arena })
        }
    }
}

impl RefOp {
    fn events<'a>(&'a self, f: &mut impl FnMut(Event<'a>)) {
        let link = |to: Slot<'a>, when: When<'a>| Event::Lease(LeaseOp::Link { to }, when);
        let unlink = |of: Of<'a>, by: By, when: When<'a>| Event::Lease(LeaseOp::Unlink { of, by }, when);
        match self {
            RefOp::Create { dst, source, target, object, adaptive: _ } => {
                f(name(source));
                f(name(target));
                operand(object, Depth::Target, f);
                f(link(Slot::Place(dst), When::Always));
                f(write(dst, None, WriteKind::Create));
            }
            RefOp::Clone { dst, src } => {
                operand(src, Depth::Handle, f);
                f(link(Slot::Place(dst), When::Always));
                f(write(dst, Some(Src::Op(src)), WriteKind::Clone));
            }
            RefOp::MoveOut { dst, src } => {
                f(Event::Consume { from: Src::Place(src), depth: Depth::Handle });
                f(Event::Lease(LeaseOp::Move { from: Of::Emptied(Slot::Place(src)), to: Slot::Place(dst) }, When::Always));
                f(write(dst, Some(Src::Place(src)), WriteKind::MoveOut));
            }
            // `bork_ref_store_take`: the new handle is linked and stored, then the old one and the incoming one are released.
            RefOp::Store { slot, owner, value, fresh, adaptive: _ } => {
                let to = Slot::Place(slot);
                f(name(owner));
                operand(value, Depth::Target, f);
                if *fresh {
                    f(write(slot, None, WriteKind::Zero));
                }
                f(link(to, When::Always));
                f(write(slot, Some(Src::Op(value)), WriteKind::Store));
                if !*fresh {
                    f(unlink(Of::Previous(to), By::Store, When::Always));
                }
                f(unlink(Of::Value(value), By::Store, When::Always));
            }
            RefOp::Rehome { dst, owner, value, adaptive: _, keep } => {
                let to = Slot::Place(dst);
                f(name(owner));
                operand(value, Depth::Target, f);
                let mut made = When::Always;
                if *keep {
                    f(Event::Lease(LeaseOp::Move { from: Of::Value(value), to }, When::Strong(value)));
                    made = When::NotStrong(value);
                }
                f(link(to, made));
                f(unlink(Of::Value(value), By::Rehome, made));
                f(write(dst, Some(Src::Op(value)), WriteKind::Rehome));
            }
            RefOp::Drop(v) => {
                operand(v, Depth::Handle, f);
                f(unlink(Of::Value(v), By::Drop, When::Always));
            }
            RefOp::Eq { dst, lhs, rhs } => {
                operand(lhs, Depth::Handle, f);
                operand(rhs, Depth::Handle, f);
                f(unlink(Of::Value(lhs), By::Eq, When::Always));
                f(unlink(Of::Value(rhs), By::Eq, When::Always));
                f(write(dst, None, WriteKind::Computed));
            }
            // The operand is released before the count is read.
            RefOp::Count { dst, value, weak: _ } => {
                operand(value, Depth::Target, f);
                f(unlink(Of::Value(value), By::Count, When::Always));
                f(write(dst, None, WriteKind::Computed));
            }
            RefOp::IsNone { dst, value } => {
                operand(value, Depth::Handle, f);
                f(write(dst, None, WriteKind::Computed));
            }
        }
    }
}

/// What a buffer intrinsic does to slots, after its operands are read. Returns the slot its result is read from, if it reads one out.
fn buffer_events<'a>(op: IntrinsicOp, args: &'a [Operand], dst: Option<&'a Place>, f: &mut impl FnMut(Event<'a>)) -> Option<Src<'a>> {
    // A view is `(receiver, buf, i)`; everything else names the buffer first.
    let first = usize::from(matches!(op, IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw));
    let buf = args.get(first).unwrap_or(MISSING);
    let index = args.get(first + 1);
    let cell = Cell { buf, at: index.map_or(At::All, At::Index) };
    let slot = Slot::Cell(cell);
    let refs = When::RefElement(Src::Op(buf));
    let read = |from: Cell<'a>| Event::Read { from: Src::Cell(from), depth: Depth::Handle };
    match op {
        IntrinsicOp::SlotLoad => {
            f(read(cell));
            if let Some(d) = dst {
                f(Event::Lease(LeaseOp::Link { to: Slot::Place(d) }, refs));
            }
            Some(Src::Cell(cell))
        }
        IntrinsicOp::SlotView => {
            f(read(cell));
            Some(Src::Cell(cell))
        }
        IntrinsicOp::SlotViewRw => {
            let lent = Cell { buf, at: At::Lend(index.unwrap_or(MISSING)) };
            f(read(lent));
            Some(Src::Cell(lent))
        }
        IntrinsicOp::SlotTake => {
            f(Event::Consume { from: Src::Cell(cell), depth: Depth::Handle });
            if let Some(d) = dst {
                f(Event::Lease(LeaseOp::Move { from: Of::Emptied(slot), to: Slot::Place(d) }, refs));
            }
            Some(Src::Cell(cell))
        }
        IntrinsicOp::SlotStore => {
            let value = args.get(2);
            f(Event::Lease(LeaseOp::Link { to: slot }, refs));
            f(Event::Write { to: slot, from: value.map(Src::Op), kind: WriteKind::Intrinsic(op) });
            f(Event::Lease(LeaseOp::Unlink { of: Of::Previous(slot), by: By::Slot }, refs));
            if let Some(v) = value {
                f(Event::Lease(LeaseOp::Unlink { of: Of::Value(v), by: By::Slot }, refs));
            }
            None
        }
        IntrinsicOp::SlotDrop => {
            f(Event::Lease(LeaseOp::Unlink { of: Of::Emptied(slot), by: By::Slot }, refs));
            None
        }
        // The old buffer is dead afterwards for every element; `Ref` slots are moved and zeroed.
        IntrinsicOp::BufGrow => {
            let all = Cell { buf, at: At::All };
            f(Event::Consume { from: Src::Cell(all), depth: Depth::Handle });
            if let Some(d) = dst {
                // The new buffer is registered before anything moves into it.
                f(Event::Lease(LeaseOp::Register { slot: Slot::Contents(d), glue: REF_SLOT }, refs));
                f(Event::Lease(LeaseOp::Move { from: Of::Emptied(Slot::Cell(all)), to: Slot::Place(d) }, refs));
            }
            None
        }
        // The slots that are there stay where they are.
        IntrinsicOp::SegGrow => {
            f(Event::Lease(LeaseOp::Register { slot: Slot::Cell(Cell { buf, at: At::Next }), glue: REF_SLOT }, refs));
            f(Event::Write { to: Slot::Cell(Cell { buf, at: At::Next }), from: None, kind: WriteKind::Intrinsic(op) });
            None
        }
        // A buffer of references registers the release of its slots with its arena, inside the allocation.
        IntrinsicOp::BufAlloc => {
            if let Some(d) = dst {
                f(Event::Lease(LeaseOp::Register { slot: Slot::Contents(d), glue: REF_SLOT }, When::RefElement(Src::Place(d))));
            }
            None
        }
        IntrinsicOp::PrintInt
        | IntrinsicOp::PrintlnInt
        | IntrinsicOp::PrintStr
        | IntrinsicOp::PrintlnStr
        | IntrinsicOp::StringEq
        | IntrinsicOp::Utf8Valid
        | IntrinsicOp::StringFromUtf8
        | IntrinsicOp::Concat
        | IntrinsicOp::StrongCount
        | IntrinsicOp::WeakCount
        | IntrinsicOp::BufEmpty
        | IntrinsicOp::BufCap
        | IntrinsicOp::ArenaOf => None,
    }
}

impl TermKind {
    /// What happens before an edge is chosen.
    pub fn events<'a>(&'a self, f: &mut impl FnMut(Event<'a>)) {
        match self {
            TermKind::Goto(_) | TermKind::Unreachable | TermKind::Abort(_) => f(Event::Nothing(NoEvent::ControlFlow)),
            TermKind::Return => f(Event::Read { from: Src::Ret, depth: Depth::Target }),
            TermKind::Switch { value, cases: _, otherwise: _ } => operand(value, Depth::Target, f),
            // The pattern tests; which of them run depends on the arm taken.
            TermKind::Match { scrutinee, arms: _ } => f(Event::Read { from: Src::Place(scrutinee), depth: Depth::Target }),
            TermKind::Call { callee: _, args: _, hidden: _, dest: _, target: _, ret_borrows: _, vec_method: _, ret_origin: _ } | TermKind::CallClosure { callee: _, args: _, hidden: _, dest: _, target: _ } => {
                if let Some(call) = self.invocation() {
                    call_events(call, f);
                }
            }
        }
    }

    /// The call this terminator makes, if it is one: the one place that reads a call off the syntax. What a call does is [`TermKind::events`].
    /// `ret_origin` is a claim of the planner, `ret_borrows` and `vec_method` are facts about the callee: not part of it.
    pub fn invocation(&self) -> Option<Call<'_>> {
        match self {
            TermKind::Call { callee, args, hidden, dest, target: _, ret_borrows: _, vec_method: _, ret_origin: _ } => Some(Call { callee: Callee::Named(callee), args, hidden, dest }),
            TermKind::CallClosure { callee, args, hidden, dest, target: _ } => Some(Call { callee: Callee::Value(callee), args, hidden, dest }),
            TermKind::Goto(_) | TermKind::Switch { value: _, cases: _, otherwise: _ } | TermKind::Match { scrutinee: _, arms: _ } | TermKind::Return | TermKind::Unreachable | TermKind::Abort(_) => None,
        }
    }

    /// The number of `successors()`, without building them.
    pub fn edge_count(&self) -> usize {
        match self {
            TermKind::Goto(_) => 1,
            TermKind::Switch { value: _, cases, otherwise: _ } => cases.len() + 1,
            TermKind::Match { scrutinee: _, arms } => arms.len(),
            TermKind::Call { callee: _, args: _, hidden: _, dest: _, target, ret_borrows: _, vec_method: _, ret_origin: _ } => usize::from(target.is_some()),
            TermKind::CallClosure { callee: _, args: _, hidden: _, dest: _, target } => usize::from(target.is_some()),
            TermKind::Return | TermKind::Unreachable | TermKind::Abort(_) => 0,
        }
    }

    /// What happens on edge `i`, the `i`-th of `successors()`.
    pub fn edge_events<'a>(&'a self, i: usize, f: &mut impl FnMut(Event<'a>)) {
        match self {
            TermKind::Match { scrutinee: _, arms } => {
                if let Some(arm) = arms.get(i) {
                    for (bound, place) in &arm.bindings {
                        f(Event::Read { from: Src::Place(place), depth: Depth::Handle });
                        f(Event::Write { to: Slot::Local(*bound), from: Some(Src::Place(place)), kind: WriteKind::Bind });
                    }
                }
            }
            // A call that does not return writes no result.
            TermKind::Call { callee: _, args: _, hidden: _, dest, target, ret_borrows: _, vec_method: _, ret_origin: _ } | TermKind::CallClosure { callee: _, args: _, hidden: _, dest, target } => {
                if target.is_some() && i == 0 {
                    f(write(dest, None, WriteKind::CallResult));
                }
            }
            TermKind::Goto(_) | TermKind::Switch { value: _, cases: _, otherwise: _ } | TermKind::Return | TermKind::Unreachable | TermKind::Abort(_) => {}
        }
    }

    pub fn walk<'a>(&'a self, f: &mut dyn FnMut(Use<'a>)) {
        self.events(&mut |e| as_use(e, f));
        for i in 0..self.edge_count() {
            self.edge_events(i, &mut |e| as_edge_use(e, f));
        }
    }
}

fn call_events<'a>(Call { callee, args, hidden, dest }: Call<'a>, f: &mut impl FnMut(Event<'a>)) {
    if let Callee::Value(closure) = callee {
        operand(closure, Depth::Target, f);
    }
    for a in args {
        operand(a, Depth::Target, f);
    }
    for a in hidden {
        f(name(a));
    }
    f(Event::Invoke { callee, args, hidden, dest });
}

/// The [`Use`] of an event of a statement, or of a terminator before its edges.
#[inline]
pub(super) fn as_use<'a>(e: Event<'a>, f: &mut dyn FnMut(Use<'a>)) {
    match e {
        Event::Read { from, depth: _ } => match from {
            Src::Op(o) => f(Use::Op(o)),
            Src::Place(p) => f(Use::Read(p)),
            Src::Cell(_) | Src::Ret => {}
        },
        Event::Consume { from, depth: _ } => match from {
            Src::Op(o) => f(Use::Op(o)),
            Src::Place(p) => f(Use::Consume(p)),
            Src::Cell(_) | Src::Ret => {}
        },
        Event::Write { to, from: _, kind } => match kind {
            // The store itself is the definition. A result is defined where the call is named.
            WriteKind::Zero | WriteKind::CallResult => {}
            WriteKind::Assign
            | WriteKind::Move
            | WriteKind::Cast
            | WriteKind::Rvalue
            | WriteKind::Slice
            | WriteKind::Borrow { rw: _ }
            | WriteKind::CopyInto
            | WriteKind::Promote
            | WriteKind::Bind
            | WriteKind::Alloc { kind: _, arena: _ }
            | WriteKind::Env { function: _, captures: _, arena: _ }
            | WriteKind::Create
            | WriteKind::Clone
            | WriteKind::MoveOut
            | WriteKind::Rehome
            | WriteKind::Store
            | WriteKind::Intrinsic(_)
            | WriteKind::Computed
            | WriteKind::Observed => match to {
                Slot::Place(p) => f(Use::Def(p)),
                Slot::Local(l) => f(Use::Local(l)),
                Slot::Cell(_) | Slot::Env(_) | Slot::Contents(_) => {}
            },
        },
        Event::Expose { capture, function: _, index: _, home: _ } => f(Use::Op(capture)),
        Event::Arena(a) => match a {
            ArenaEvent::Name(t) => f(Use::Arena(t)),
            ArenaEvent::Enter(r) | ArenaEvent::End(r) => f(Use::Region(r)),
            ArenaEvent::Dynamic(l) | ArenaEvent::Again { region: _, dst: l } | ArenaEvent::Root(l) => f(Use::Local(l)),
        },
        Event::Lease(op, _) => match op {
            LeaseOp::Register { slot, glue: _ } => match slot {
                Slot::Place(p) => f(Use::Read(p)),
                Slot::Local(_) | Slot::Cell(_) | Slot::Env(_) | Slot::Contents(_) => {}
            },
            LeaseOp::Link { to: _ } | LeaseOp::Unlink { of: _, by: _ } | LeaseOp::Move { from: _, to: _ } | LeaseOp::Root { slot: _ } => {}
        },
        Event::Observe(o) => match o {
            ObserveEvent::Take(l) | ObserveEvent::Register(l) | ObserveEvent::Release(l) => f(Use::Local(l)),
        },
        Event::Invoke { callee: _, args: _, hidden: _, dest } => f(Use::Def(dest)),
        Event::Nothing(n) => match n {
            NoEvent::Const(o) => f(Use::Op(o)),
            NoEvent::DebugScope(l) => f(Use::Local(l)),
            NoEvent::Safepoint | NoEvent::ControlFlow => {}
        },
    }
}

/// The [`Use`] of an event on an edge: a binding was reported before the place it reads. The result of a call came with its [`Event::Invoke`].
#[inline]
fn as_edge_use<'a>(e: Event<'a>, f: &mut dyn FnMut(Use<'a>)) {
    if let Event::Write { to: Slot::Local(l), from: Some(Src::Place(p)), kind: WriteKind::Bind } = e {
        f(Use::Local(l));
        f(Use::Read(p));
    }
}

#[cfg(test)]
mod access;
#[cfg(test)]
pub(super) mod tests;
