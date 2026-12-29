//! What a lowered instruction really touches, written from `codegen/llvm/lower.rs`, `codegen/llvm/buf.rs` and `bork_runtime/src/refs.rs`.
//! It shares nothing with the dictionary. The orders it claims for reference and buffer operations are pinned on the emitted IR (`lower.rs` tests)
//! and, for a store, on the runtime itself (`bork_runtime/tests/store_order.rs`).
use super::super::body::*;

/// What an instruction cannot know by itself.
#[derive(Clone, Copy, Debug)]
pub struct World {
    pub ref_element: bool,
    pub holds_handles: bool,
    pub strong: bool,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Access {
    /// A handle read on the way to a place.
    Base(String),
    Load(String),
    Arena(String),
    Address(String),
    Store(String),
    Zero(String),
    Link(String),
    Unlink(String),
    Move(String, String),
    Register(String),
    Observe(&'static str, String),
    Begin(String),
    End(String),
    Root(String),
    Call(String),
    Pin,
    Unpin,
}

pub(super) fn name(p: &Place) -> String {
    let mut at = format!("_{}", p.local.0);
    for x in &p.proj {
        match x {
            Proj::Field(i) => at += &format!(".{i}"),
            Proj::Deref => at += "*",
            Proj::Variant(i) => at += &format!("@{i}"),
            Proj::Some => at += "?",
            Proj::Index(o) => at += &format!("[{}]", value(o)),
        }
    }
    at
}

pub(super) fn value(o: &Operand) -> String {
    o.place().map_or_else(|| "const".to_string(), name)
}

#[derive(Default)]
struct Log(Vec<Access>);

impl Log {
    fn push(&mut self, a: Access) {
        self.0.push(a);
    }

    /// `place_ptr`: the handles loaded on the way, and the index operands.
    fn reach(&mut self, p: &Place) {
        let mut at = Place::local(p.local);
        for x in &p.proj {
            match x {
                Proj::Field(_) | Proj::Some => self.push(Access::Base(name(&at))),
                Proj::Index(o) => {
                    self.push(Access::Base(name(&at)));
                    if let Some(q) = o.place() {
                        self.reach(q);
                        self.push(Access::Base(name(q)));
                    }
                }
                Proj::Deref | Proj::Variant(_) => {}
            }
            at.proj.push(x.clone());
        }
    }

    fn read(&mut self, p: &Place) {
        self.reach(p);
        self.push(Access::Load(name(p)));
    }

    /// `operand`: a constant loads nothing.
    fn load(&mut self, o: &Operand) {
        if let Some(p) = o.place() {
            self.read(p);
        }
    }

    fn write(&mut self, p: &Place) {
        self.reach(p);
        self.push(Access::Store(name(p)));
    }

    fn local(&mut self, l: Local) {
        self.push(Access::Store(format!("_{}", l.0)));
    }

    /// `arena_target_ptr`: `Home` and `ObjectArena` read the handle they name.
    fn arena(&mut self, a: &ArenaTarget) {
        if let ArenaTarget::Home(h) | ArenaTarget::ObjectArena(h) = a {
            self.push(Access::Load(format!("_{}", h.0)));
        }
        self.push(Access::Arena(format!("{a:?}")));
    }

    fn unlink_value(&mut self, o: &Operand) {
        self.push(Access::Unlink(format!("value {}", value(o))));
    }

    /// `bork_ref_store_take`: retain the new handle, replace the slot, release what it held, then the incoming handle.
    fn store_take(&mut self, slot: &str, value: &Operand, had: bool) {
        self.push(Access::Link(slot.to_string()));
        self.push(Access::Store(slot.to_string()));
        if had {
            self.push(Access::Unlink(format!("previous {slot}")));
        }
        self.unlink_value(value);
    }
}

/// Whether anything lowers the statement, so that the oracle can say what it does.
pub fn lowered(k: &StmtKind) -> bool {
    !matches!(k, StmtKind::Promote { .. } | StmtKind::Intrinsic { op: IntrinsicOp::Utf8Valid | IntrinsicOp::StrongCount | IntrinsicOp::WeakCount, .. })
}

pub fn stmt(k: &StmtKind, w: &World) -> Vec<Access> {
    let mut log = Log::default();
    match k {
        StmtKind::Assign(d, r) => {
            match r {
                Rvalue::Use(a) | Rvalue::Unary(_, a) | Rvalue::Cast(a, _) => log.load(a),
                Rvalue::Binary(_, a, b) => {
                    log.load(a);
                    log.load(b);
                }
                Rvalue::Len(p) => log.read(p),
                Rvalue::Slice { base, lo, .. } => {
                    log.load(base);
                    log.load(lo);
                }
                Rvalue::Closure { captures, modes, owned_refs, arena, .. } => {
                    for (i, c) in captures.iter().enumerate() {
                        match c.place() {
                            Some(p) if modes.get(i) == Some(&crate::hir::CaptureMode::ByAddress) => {
                                log.reach(p);
                                log.push(Access::Address(name(p)));
                            }
                            _ => log.load(c),
                        }
                    }
                    if !captures.is_empty() {
                        log.arena(arena);
                        for (i, c) in captures.iter().enumerate() {
                            let env = format!("env{i}");
                            if owned_refs.get(i) == Some(&true) {
                                log.push(Access::Zero(env.clone()));
                                log.store_take(&env, c, false);
                                log.push(Access::Register(env));
                            } else {
                                log.push(Access::Store(env));
                            }
                        }
                    }
                }
            }
            log.write(d);
        }
        StmtKind::Alloc { dst, arena, .. } => {
            log.arena(arena);
            log.write(dst);
        }
        StmtKind::ArenaCreateDynamic { dst, parent, .. } => {
            log.arena(parent);
            log.push(Access::Begin(format!("_{}", dst.0)));
        }
        StmtKind::RegisterStrongRoot { owner, arena } => {
            log.arena(owner);
            log.push(Access::Load(format!("_{}", arena.0)));
            log.push(Access::Root(format!("_{}", arena.0)));
        }
        StmtKind::CopyInto { dst, src, arena } => {
            log.arena(arena);
            log.read(src);
            if w.holds_handles {
                log.push(Access::Link(name(dst)));
                log.push(Access::Register(format!("{}<contents>", name(dst))));
            }
            log.write(dst);
        }
        StmtKind::Borrow { dst, src, .. } | StmtKind::Move { dst, src } => {
            log.read(src);
            log.write(dst);
        }
        StmtKind::Ref(op) => match op {
            RefOp::Create { dst, source, target, object, .. } => {
                log.arena(source);
                log.arena(target);
                log.load(object);
                log.push(Access::Link(name(dst)));
                log.write(dst);
            }
            RefOp::Clone { dst, src } => {
                log.load(src);
                log.push(Access::Link(name(dst)));
                log.write(dst);
            }
            // `bork_ref_move` reads the slot and leaves `None`.
            RefOp::MoveOut { dst, src } => {
                log.read(src);
                log.push(Access::Move(format!("emptied {}", name(src)), name(dst)));
                log.write(dst);
            }
            RefOp::Store { slot, owner, value, fresh, .. } => {
                log.arena(owner);
                log.load(value);
                log.reach(slot);
                if *fresh {
                    log.push(Access::Zero(name(slot)));
                }
                log.store_take(&name(slot), value, !*fresh);
            }
            // `ref_rehome` makes a handle and drops the one it was given; `ref_rehome_keep` passes a strong one on.
            RefOp::Rehome { dst, owner, value: v, keep, .. } => {
                log.arena(owner);
                log.load(v);
                if *keep && w.strong {
                    log.push(Access::Move(format!("value {}", value(v)), name(dst)));
                } else {
                    log.push(Access::Link(name(dst)));
                    log.unlink_value(v);
                }
                log.write(dst);
            }
            RefOp::Drop(v) => {
                log.load(v);
                log.unlink_value(v);
            }
            RefOp::Eq { dst, lhs, rhs } => {
                log.load(lhs);
                log.load(rhs);
                log.unlink_value(lhs);
                log.unlink_value(rhs);
                log.write(dst);
            }
            // `ref_count` pins the control record, drops the operand, then reads the count.
            RefOp::Count { dst, value, .. } => {
                log.load(value);
                log.push(Access::Pin);
                log.unlink_value(value);
                log.push(Access::Unpin);
                log.write(dst);
            }
            RefOp::IsNone { dst, value } => {
                log.load(value);
                log.write(dst);
            }
        },
        StmtKind::Observe { obs, object, absent, value } => {
            log.load(value);
            log.local(*obs);
            log.local(*object);
            log.local(*absent);
        }
        StmtKind::ObservationRegister { arena, obs } => {
            log.arena(arena);
            log.push(Access::Observe("register", format!("_{}", obs.0)));
        }
        StmtKind::ObservationRelease(obs) => log.push(Access::Observe("release", format!("_{}", obs.0))),
        StmtKind::RegisterDrop { arena, place, glue } => {
            log.arena(arena);
            log.reach(place);
            if matches!(glue, DropGlue::Enum(_)) {
                log.push(Access::Load(name(place)));
            }
            log.push(Access::Register(name(place)));
        }
        StmtKind::RegionEnter(r) => log.push(Access::Begin(format!("r{}", r.0))),
        StmtKind::RegionExit(r) => log.push(Access::End(format!("r{}", r.0))),
        // `bork_arena_reset` destroys the arena and then makes the next one.
        StmtKind::RegionReset { region, .. } => {
            log.push(Access::End(format!("r{}", region.0)));
            log.push(Access::Begin(format!("r{}", region.0)));
        }
        StmtKind::StorageLive(_) | StmtKind::StorageDead(_) | StmtKind::CollectionSafepoint => {}
        StmtKind::Intrinsic { dst, op, args, arena } => intrinsic(&mut log, *op, dst.as_ref(), args, arena.as_ref(), w),
        StmtKind::Promote { .. } => unreachable!("nothing lowers `Promote`"),
    }
    log.0
}

fn intrinsic(log: &mut Log, op: IntrinsicOp, dst: Option<&Place>, args: &[Operand], arena: Option<&ArenaTarget>, w: &World) {
    use IntrinsicOp::*;
    let view = matches!(op, SlotView | SlotViewRw);
    for (i, a) in args.iter().enumerate() {
        if !(view && i == 0) {
            log.load(a);
        }
    }
    if let Some(a) = arena {
        log.arena(a);
    }
    let cell = |at: Option<&Operand>| format!("{}<{}>", args.get(usize::from(view)).map_or("const".to_string(), value), at.map_or("all".to_string(), value));
    let index = args.get(usize::from(view) + 1);
    let to = dst.map(name);
    // `buf_alloc` of a `Ref` element zeroes the slots and registers their release.
    let registered = |log: &mut Log, slots: Option<String>| {
        if let (true, Some(slots)) = (w.ref_element, slots) {
            log.push(Access::Register(slots));
        }
    };
    let contents = dst.map(|d| format!("{}<contents>", name(d)));
    match op {
        BufAlloc => registered(log, contents),
        SlotLoad => {
            log.push(Access::Load(cell(index)));
            if let (true, Some(to)) = (w.ref_element, to.clone()) {
                log.push(Access::Link(to));
            }
        }
        SlotView | SlotViewRw => log.push(Access::Load(cell(index))),
        // A `Ref` leaves through `bork_ref_move_out`; anything else is copied out.
        SlotTake => {
            log.push(Access::Load(cell(index)));
            if let (true, Some(to)) = (w.ref_element, to.clone()) {
                log.push(Access::Move(format!("emptied {}", cell(index)), to));
            }
        }
        SlotStore => {
            let at = cell(index);
            match args.get(2) {
                Some(v) if w.ref_element => log.store_take(&at, v, true),
                _ => log.push(Access::Store(at)),
            }
        }
        // `bork_ref_drop` on the slot empties it, then releases.
        SlotDrop => {
            if w.ref_element {
                log.push(Access::Unlink(format!("emptied {}", cell(index))));
            }
        }
        // The one bitwise move: copy, then zero the old slots.
        BufGrow => {
            registered(log, contents);
            log.push(Access::Load(cell(None)));
            if let (true, Some(to)) = (w.ref_element, to.clone()) {
                log.push(Access::Move(format!("emptied {}", cell(None)), to));
            }
        }
        SegGrow => {
            let next = format!("{}<next>", args.first().map_or("const".to_string(), value));
            registered(log, Some(next.clone()));
            log.push(Access::Store(next));
        }
        PrintInt | PrintlnInt | PrintStr | PrintlnStr | StringEq | Utf8Valid | StringFromUtf8 | Concat | StrongCount | WeakCount | BufEmpty | BufCap | ArenaOf => {}
    }
    if let Some(d) = dst {
        log.write(d);
    }
}

/// A terminator on edge `edge` (or before any, if it has none).
pub fn term(t: &TermKind, edge: usize) -> Vec<Access> {
    let mut log = Log::default();
    match t {
        TermKind::Goto(_) | TermKind::Unreachable | TermKind::Abort(_) => {}
        TermKind::Return => log.push(Access::Load("ret".into())),
        TermKind::Switch { value, .. } => log.load(value),
        // The pattern tests read the scrutinee; the bindings belong to the arm that is taken.
        TermKind::Match { scrutinee, arms } => {
            log.read(scrutinee);
            for (l, src) in arms.get(edge).into_iter().flat_map(|a| &a.bindings) {
                log.read(src);
                log.local(*l);
            }
        }
        TermKind::Call { callee, args, hidden, dest, target, .. } => {
            hidden.iter().for_each(|a| log.arena(a));
            args.iter().for_each(|a| log.load(a));
            log.push(Access::Call(callee.clone()));
            if target.is_some() && edge == 0 {
                log.write(dest);
            }
        }
        TermKind::CallClosure { callee, args, hidden, dest, target } => {
            log.load(callee);
            hidden.iter().for_each(|a| log.arena(a));
            args.iter().for_each(|a| log.load(a));
            log.push(Access::Call("closure".into()));
            if target.is_some() && edge == 0 {
                log.write(dest);
            }
        }
    }
    log.0
}
