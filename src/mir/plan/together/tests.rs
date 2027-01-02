//! #630: the rows of the plan's tables that source cannot write, on edited planner MIR, and the cost of the pass.

use super::super::settle;
use super::*;
use crate::hir::CaptureMode;
use crate::mir::{reset_work, work};

/// The planner's input and settled state of program 1.
fn program() -> (Vec<Body>, TyCtx, State) {
    program_of(include_str!("../../../../tests/fixtures/holder_placement/p01_r3_arenaref_holder.bork"))
}

fn program_of(source: &str) -> (Vec<Body>, TyCtx, State) {
    let mut result = crate::frontend::check(source);
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut result.tcx, &report).expect("monomorphizes");
    let bodies = crate::mir::build::build_program_for_planner(&mono, &result.tcx).expect("builds");
    let (st, _) = settle(&bodies, &result.tcx);
    (bodies, result.tcx, st)
}

/// The locals of `mk` that the edits name.
struct Names {
    p: Local,
    g: Local,
    h: Local,
    int: Local,
}

fn names(mk: &Body) -> Names {
    let named = |n: &str| Local(mk.locals.iter().position(|l| l.name.as_deref() == Some(n)).unwrap() as u32);
    let h = mk.blocks[0].stmts.iter().find_map(|s| match &s.kind {
        StmtKind::Alloc { dst, kind: AllocKind::Object { class }, .. } if class == "H" => Some(dst.local),
        _ => None,
    });
    let int = Local(mk.locals.len() as u32);
    Names { p: named("p"), g: named("g"), h: h.unwrap(), int }
}

/// The size of the group of program 1 after `edit`, which may add locals of the type of `like`.
fn grouped(edit: impl FnOnce(&mut Body, &Names)) -> usize {
    let (mut bodies, tcx, st) = program();
    let mk = bodies.iter_mut().find(|b| b.name == "mk").unwrap();
    let names = names(mk);
    let mut int = mk.locals[0].clone();
    int.ty = tcx.prim_id(crate::hir::Prim::I32);
    mk.locals.push(int);
    edit(mk, &names);
    together(&bodies, &tcx, &st).len()
}

fn new_local(body: &mut Body, like: Local, kind: LocalKind) -> Place {
    let mut decl = body.locals[like.0 as usize].clone();
    decl.kind = kind;
    body.locals.push(decl);
    Place::local(Local(body.locals.len() as u32 - 1))
}

fn push(body: &mut Body, kind: StmtKind) {
    let mut s = body.blocks[0].stmts[0].clone();
    (s.kind, s.node, s.debug) = (kind, None, None);
    body.blocks[0].stmts.push(s);
}

fn assign(to: Place, from: Operand) -> StmtKind {
    StmtKind::Assign(to, Rvalue::Use(from))
}

fn place(local: Local, proj: Vec<Proj>) -> Place {
    Place { local, proj }
}

fn closure_of(body: &mut Body) -> &mut Rvalue {
    body.blocks[0].stmts.iter_mut().find_map(|s| match &mut s.kind {
        StmtKind::Assign(_, r @ Rvalue::Closure { .. }) => Some(r),
        _ => None,
    }).unwrap()
}

#[test]
fn a_mention_that_nothing_accounts_for_refuses_the_group() {
    assert_eq!(grouped(|_, _| {}), 3, "program 1");
    // Reading a scalar of the object is no mention of it.
    assert_eq!(grouped(|b, n| { let t = new_local(b, n.int, LocalKind::Temp); push(b, assign(t, Operand::Copy(place(n.p, vec![Proj::Field(0)])))) }), 3);
    let refused = |what: &str, edit: fn(&mut Body, &Names)| assert_eq!(grouped(edit), 0, "{what}");
    refused("the address of the variable", |b, _| {
        let Rvalue::Closure { modes, .. } = closure_of(b) else { panic!() };
        modes[0] = CaptureMode::ByAddress;
    });
    // The address of a scalar is no mention of a member: only the modes of the literal say it (W4).
    refused("the address of a scalar", |b, n| {
        let int = Operand::Copy(Place::local(n.int));
        let Rvalue::Closure { captures, modes, owned_refs, .. } = closure_of(b) else { panic!() };
        captures.push(int);
        modes.push(CaptureMode::ByAddress);
        owned_refs.push(false);
    });
    refused("an alias by a reborrow", |b, n| {
        let s = b.blocks[0].stmts.iter_mut().find(|s| matches!(&s.kind, StmtKind::Assign(to, _) if to.local == n.g)).unwrap();
        let StmtKind::Assign(_, Rvalue::Use(o)) = &mut s.kind else { panic!() };
        *o = Operand::Reborrow(o.place().unwrap().clone());
    });
    refused("a return", |b, n| push(b, assign(Place::local(b.ret), Operand::Copy(Place::local(n.g)))));
    refused("the whole value behind a dereference", |b, n| { let t = new_local(b, n.g, LocalKind::Temp); push(b, assign(t, Operand::Copy(place(n.g, vec![Proj::Deref])))) });
    refused("a `Move` statement", |b, n| { let t = new_local(b, n.g, LocalKind::Temp); push(b, StmtKind::Move { dst: t, src: Place::local(n.g) }) });
    refused("a deep copy", |b, n| { let t = new_local(b, n.g, LocalKind::Temp); push(b, StmtKind::CopyInto { dst: t, src: Place::local(n.g), arena: ArenaTarget::Current }) });
    refused("a borrow", |b, n| { let t = new_local(b, n.g, LocalKind::Temp); push(b, StmtKind::Borrow { dst: t, src: Place::local(n.g), rw: false }) });
    refused("a second write of a name", |b, n| push(b, assign(Place::local(n.g), Operand::Copy(Place::local(n.g)))));
    refused("a second write of the object's name", |b, n| push(b, assign(Place::local(n.p), Operand::Copy(Place::local(n.p)))));
    refused("a lease on the slot", |b, n| push(b, StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: Place::local(n.g), glue: DropGlue::RefSlot }));
    refused("an allocation in the object's arena", |b, n| {
        let t = new_local(b, n.p, LocalKind::Temp);
        push(b, StmtKind::Alloc { dst: t, kind: AllocKind::String, arena: ArenaTarget::ObjectArena(n.p) })
    });
    refused("an allocation in the home of the closure", |b, n| {
        let t = new_local(b, n.p, LocalKind::Temp);
        push(b, StmtKind::Alloc { dst: t, kind: AllocKind::String, arena: ArenaTarget::Home(n.g) })
    });
    refused("a slot of a buffer", |b, n| {
        let t = new_local(b, n.g, LocalKind::Temp);
        push(b, StmtKind::Intrinsic { dst: Some(t), op: IntrinsicOp::SlotLoad, args: vec![Operand::Copy(Place::local(n.g)), Operand::Const(Const::Int(0))], arena: None })
    });
    refused("an argument of a call", |b, n| {
        let Some(Terminator { kind: TermKind::Call { args, .. }, .. }) = &mut b.blocks[0].term else { panic!() };
        args.push(Operand::Copy(Place::local(n.g)));
    });
    refused("a callee temporary mentioned again", |b, n| {
        let (t, u) = (new_local(b, n.g, LocalKind::Temp), new_local(b, n.g, LocalKind::Temp));
        push(b, assign(t.clone(), Operand::Copy(Place::local(n.g))));
        push(b, assign(u, Operand::Copy(t)));
    });
    refused("a second value in the closure field", |b, n| push(b, assign(place(n.h, vec![Proj::Field(0)]), Operand::Copy(Place::local(n.g)))));
    // A constant closure counts for no consumer, so only the field having its value already says this.
    refused("a constant closure written over the closure field", |b, n| {
        let t = new_local(b, n.g, LocalKind::Temp);
        let constant = Rvalue::Closure { function: "mk$closure0".to_string(), captures: Vec::new(), modes: Vec::new(), owned_refs: Vec::new(), arena: ArenaTarget::Current };
        push(b, StmtKind::Assign(t.clone(), constant));
        b.blocks[0].stmts.last_mut().unwrap().node = Some(NodeId::synthetic(1));
        push(b, assign(place(n.h, vec![Proj::Field(0)]), Operand::Move(t)))
    });
    // Only the construct may fill a closure field for the group; a later write, also under another name, is no construct.
    assert_eq!(
        grouped(|b, n| {
            let (h, t) = (new_local(b, n.h, LocalKind::Val), new_local(b, n.g, LocalKind::Temp));
            push(b, assign(h.clone(), Operand::Copy(Place::local(n.h))));
            let constant = Rvalue::Closure { function: "mk$closure0".to_string(), captures: Vec::new(), modes: Vec::new(), owned_refs: Vec::new(), arena: ArenaTarget::Current };
            push(b, StmtKind::Assign(t.clone(), constant));
            b.blocks[0].stmts.last_mut().unwrap().node = Some(NodeId::synthetic(1));
            push(b, assign(place(h.local, vec![Proj::Field(0)]), Operand::Move(t)))
        }),
        3,
        "a constant closure stored after the construct, through an alias"
    );
    // Program 1 has an object in its environment, so the closure field of `H` must not be read (W7).
    refused("the closure field read as a value", |b, n| {
        let t = new_local(b, n.g, LocalKind::Val);
        push(b, assign(t, Operand::Copy(place(n.h, vec![Proj::Field(0)]))))
    });
    refused("the closure field borrowed", |b, n| {
        let t = new_local(b, n.g, LocalKind::Temp);
        push(b, StmtKind::Borrow { dst: t, src: place(n.h, vec![Proj::Field(0)]), rw: false })
    });
    refused("a field of a place of no known type", |b, n| {
        let t = new_local(b, n.g, LocalKind::Val);
        push(b, assign(t, Operand::Copy(place(n.int, vec![Proj::Index(Box::new(Operand::Const(Const::Int(0)))), Proj::Field(0)]))))
    });
}

/// A closure of the group may only be called: also not handed to its own call (W7).
#[test]
fn a_captured_closure_handed_on_by_its_body_refuses_the_group() {
    let (mut bodies, tcx, st) = program_of(include_str!("../../../../tests/fixtures/holder_placement/p07_closure_in_closure.bork"));
    assert_eq!(together(&bodies, &tcx, &st).len(), 4);
    let call = bodies.iter_mut().flat_map(|b| &mut b.blocks).filter_map(|k| k.term.as_mut()).find_map(|t| match &mut t.kind {
        TermKind::CallClosure { callee: Operand::Copy(c), args, .. } if c.is_bare() && c.local == Local(1) => Some((c.clone(), args)),
        _ => None,
    });
    let (callee, args) = call.expect("`mk$closure1` calls its capture");
    args.push(Operand::Copy(callee));
    assert_eq!(together(&bodies, &tcx, &st).len(), 0);
}

/// W7 is by the definition of the class: the fields of every grouped instance count, in whatever order the bodies come, and a
/// scalar that another instance has at the same index does not.
#[test]
fn every_instance_of_a_holder_class_is_watched() {
    const CLASSES: &str = "class P { v: i32 }\nclass HG<T> {\n cb: () -> i32\n x: T\n}\n\
        fun wrap_c(r: ArenaRef<HG<() -> i32>>): () -> i32 { return move (r) { -> if val h = r { h.cb() } else { 0 } } }\n\
        fun wrap_i(r: ArenaRef<HG<i32>>): () -> i32 { return move (r) { -> if val h = r { h.cb() } else { 0 } } }\n\
        fun main(): i32 { return one() + two() }\n";
    let program = |in_one: &str, in_two: &str| {
        format!(
            "{CLASSES}fun one(): i32 {{\n val p = P(1)\n val g: () -> i32 = move (p) {{ -> p.v }}\n val k: () -> i32 = {{ -> 2 }}\n val a = HG(g, k)\n val r: ArenaRef<HG<() -> i32>> = a\n{in_one} val f = wrap_c(r)\n return f()\n}}\n\
             fun two(): i32 {{\n val s = P(3)\n val m: () -> i32 = move (s) {{ -> s.v }}\n val b = HG(m, 1)\n val r: ArenaRef<HG<i32>> = b\n{in_two} val f = wrap_i(r)\n return f()\n}}\n"
        )
    };
    let both_ways = |source: &str| {
        let (mut bodies, tcx, _) = program_of(source);
        let (st, _) = settle(&bodies, &tcx);
        let forward = together(&bodies, &tcx, &st);
        bodies.reverse();
        let (st, _) = settle(&bodies, &tcx);
        assert_eq!(together(&bodies, &tcx, &st), forward, "the order of the bodies");
        forward.len()
    };
    assert_eq!(both_ways(&program("", "")), 6, "both holders");
    assert_eq!(both_ways(&program(" val t = a.x\n println(t())\n", "")), 0, "the closure field of one instance read as a value");
    assert_eq!(both_ways(&program("", " println(b.x)\n")), 6, "a scalar where the other instance holds a closure");
}

/// A closure body belongs to one literal of one instance, which W7 relies on when it watches the parameters of a body.
#[test]
fn every_lifted_body_is_made_by_one_literal() {
    let (bodies, _, _) = program_of(
        "class P { v: i32 }\nfun take(p: P): i32 { return p.v }\n\
         fun mk<T>(t: T): i32 {\n val p = P(7)\n val g: () -> i32 = move (p) { -> take(p) }\n val k: () -> i32 = { -> 1 }\n return g() + k()\n}\n\
         fun main(): i32 { return mk(1) + mk(true) }\n",
    );
    let mut made: Vec<&str> = bodies
        .iter()
        .flat_map(|b| b.blocks.iter().flat_map(|k| &k.stmts))
        .filter_map(|s| match &s.kind {
            StmtKind::Assign(_, Rvalue::Closure { function, .. }) => Some(function.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(made.len(), 4, "two literals in each of two instances: {made:?}");
    made.sort_unstable();
    made.dedup();
    assert_eq!(made.len(), 4, "{made:?}");
}

#[test]
fn the_order_of_the_bodies_does_not_matter() {
    let (mut bodies, tcx, _) = program();
    let (st, _) = settle(&bodies, &tcx);
    let forward = together(&bodies, &tcx, &st);
    bodies.reverse();
    let (st, _) = settle(&bodies, &tcx);
    assert_eq!(together(&bodies, &tcx, &st), forward);
    assert_eq!(forward.len(), 3);
}

/// Composes planner MIR out of the constructs of program 1, with the state a fixed point would leave.
struct Shaped {
    /// `mk`, emptied, as a pattern for each body.
    template: Body,
    bodies: Vec<Body>,
    st: State,
    tcx: TyCtx,
    class_ty: TyId,
    holder_ty: TyId,
    closure_ty: TyId,
    node: u32,
}

impl Shaped {
    fn new() -> Shaped {
        let (all, tcx, _) = program();
        let closure = all.iter().find(|b| !b.env_modes.is_empty() && b.name.starts_with("mk$")).unwrap().clone();
        let mut template = all.iter().find(|b| b.name == "mk").unwrap().clone();
        let ty = |name: &str| template.locals.iter().find(|l| l.name.as_deref() == Some(name)).unwrap().ty;
        let (class_ty, closure_ty) = (ty("p"), ty("g"));
        let h = names(&template).h;
        let holder_ty = template.locals[h.0 as usize].ty;
        template.blocks = vec![Block::default()];
        template.openings = Vec::new();
        let mut st = State::default();
        st.closure_bodies.insert(0);
        st.ids.insert(closure.name.clone(), Some(0));
        let mut shaped = Shaped { template: template.clone(), bodies: vec![closure], st, tcx, class_ty, holder_ty, closure_ty, node: 0 };
        shaped.bodies.push(template);
        shaped
    }

    fn body(&mut self) -> &mut Body {
        self.bodies.last_mut().unwrap()
    }

    fn local(&mut self, ty: TyId, kind: LocalKind) -> Local {
        let body = self.body();
        body.locals.push(LocalDecl { ty, kind, name: None, region: RegionId(0) });
        Local(body.locals.len() as u32 - 1)
    }

    fn stmt(&mut self, node: Option<NodeId>, kind: StmtKind) {
        let body = self.body();
        let region = RegionId(body.regions.len() as u32 - 1);
        body.blocks[0].stmts.push(Statement { span: Default::default(), node, kind, debug: None, region });
    }

    fn open(&mut self, within: Option<NodeId>) -> NodeId {
        self.node += 1;
        let node = NodeId::synthetic(self.node);
        self.body().openings.push(Opening { node, within, block: BlockId(0) });
        node
    }

    /// Writes a value into a new temporary and names it.
    fn named(&mut self, node: NodeId, ty: TyId, make: impl FnOnce(Place) -> StmtKind) -> Local {
        let temp = self.local(ty, LocalKind::Temp);
        self.stmt(Some(node), make(Place::local(temp)));
        self.alias(temp, ty)
    }

    fn alias(&mut self, of: Local, ty: TyId) -> Local {
        let val = self.local(ty, LocalKind::Val);
        self.stmt(None, assign(Place::local(val), Operand::Copy(Place::local(of))));
        val
    }

    fn alloc(&mut self, node: NodeId, class: &str, ty: TyId) -> Local {
        self.named(node, ty, |dst| StmtKind::Alloc { dst, kind: AllocKind::Object { class: class.to_string() }, arena: ArenaTarget::Current })
    }

    fn object(&mut self) -> Local {
        let node = self.open(None);
        self.alloc(node, "P", self.class_ty)
    }

    fn closure(&mut self, captures: &[Local]) -> Local {
        let node = self.open(None);
        let function = self.bodies[0].name.clone();
        let (captures, modes): (Vec<_>, Vec<_>) = captures.iter().map(|c| (Operand::Move(Place::local(*c)), CaptureMode::ByValue)).unzip();
        let owned_refs = vec![false; captures.len()];
        self.named(node, self.closure_ty, |dst| StmtKind::Assign(dst, Rvalue::Closure { function, captures, modes, owned_refs, arena: ArenaTarget::Current }))
    }

    /// `H(value)`.
    fn holder(&mut self, value: Local) -> Local {
        self.holder_of("H", value)
    }

    /// The same of `class`, an instance of `H`.
    fn holder_of(&mut self, class: &str, value: Local) -> Local {
        let node = self.open(None);
        self.st.dynamic.insert(node);
        self.st.program.insert(node);
        let temp = self.local(self.holder_ty, LocalKind::Temp);
        self.stmt(Some(node), StmtKind::Alloc { dst: Place::local(temp), kind: AllocKind::Object { class: class.to_string() }, arena: ArenaTarget::Current });
        self.stmt(None, assign(place(temp, vec![Proj::Field(0)]), Operand::Copy(Place::local(value))));
        self.alias(temp, self.holder_ty)
    }

    /// One object, one closure over it, one holder of that.
    fn group(&mut self) {
        let p = self.object();
        let g = self.closure(&[p]);
        self.holder(g);
    }

    /// An object whose own plan is dynamic: no member, and a dynamic arena of its own where it is opened.
    fn dynamic(&mut self) {
        let node = self.open(None);
        self.st.dynamic.insert(node);
        self.alloc(node, "P", self.class_ty);
    }

    fn next_body(&mut self) {
        let mut body = self.template.clone();
        body.name = format!("mk{}", self.bodies.len());
        self.bodies.push(body);
    }

    /// The work of one pass, and the number of groups.
    fn run(&self) -> (usize, usize) {
        reset_work();
        let together = together(&self.bodies, &self.tcx, &self.st);
        let groups = together.values().collect::<std::collections::HashSet<_>>().len();
        (work().plan_together, groups)
    }
}

/// A shape of `n` and the number of groups it has.
fn shaped(shape: &str, n: usize) -> (Shaped, usize) {
    let mut s = Shaped::new();
    let groups = match shape {
        "independent holders" => {
            (0..n).for_each(|_| s.group());
            n
        }
        "chain of aliases" => {
            let p = s.object();
            let mut g = s.closure(&[p]);
            (0..n).for_each(|_| g = s.alias(g, s.closure_ty));
            s.holder(g);
            1
        }
        "nested closures" => {
            let p = s.object();
            let mut g = s.closure(&[p]);
            (0..n).for_each(|_| g = s.closure(&[g]));
            s.holder(g);
            1
        }
        "one group per body" => {
            s.group();
            (1..n).for_each(|_| {
                s.next_body();
                s.group();
            });
            n
        }
        "a holder deep in regions" => {
            let regions = &mut s.body().regions;
            (0..n).for_each(|i| regions.push(RegionInfo { parent: Some(RegionId(i as u32)), site: RegionSite::Block, arena: i + 1 }));
            s.group();
            1
        }
        "holders of one member" => {
            let p = s.object();
            let g = s.closure(&[p]);
            (0..n).for_each(|_| {
                s.holder(g);
            });
            0
        }
        "each holder shares with the next" => {
            let objects: Vec<Local> = (0..=n).map(|_| s.object()).collect();
            for pair in objects.windows(2) {
                let g = s.closure(pair);
                s.holder(g);
            }
            0
        }
        "a group refused by its last member" => {
            let objects: Vec<Local> = (0..n).map(|_| s.object()).collect();
            let (last, ty) = (objects[n - 1], s.class_ty);
            let elsewhere = s.local(ty, LocalKind::Temp);
            s.stmt(None, assign(Place::local(elsewhere), Operand::Copy(Place::local(last))));
            let g = s.closure(&objects);
            s.holder(g);
            0
        }
        "an arena between every member and its holder" => {
            (0..n).for_each(|_| {
                let p = s.object();
                let g = s.closure(&[p]);
                s.dynamic();
                s.holder(g);
            });
            0
        }
        "holders refused by a read of the field" => {
            (0..n).for_each(|_| {
                let p = s.object();
                let g = s.closure(&[p]);
                let h = s.holder(g);
                let t = s.local(s.closure_ty, LocalKind::Val);
                s.stmt(None, assign(Place::local(t), Operand::Copy(place(h, vec![Proj::Field(0)]))));
            });
            0
        }
        "no closure" => {
            s.st.closure_bodies.clear();
            (0..n).for_each(|_| {
                s.object();
            });
            0
        }
        "closures and no holder" => {
            (0..n).for_each(|_| {
                let p = s.object();
                s.closure(&[p]);
            });
            0
        }
        "instances of one class" => {
            (0..n).for_each(|i| {
                let class = format!("H{i}");
                let fields = vec![s.closure_ty];
                std::rc::Rc::make_mut(&mut s.body().classes).insert(class.clone(), fields);
                let p = s.object();
                let g = s.closure(&[p]);
                s.holder_of(&class, g);
            });
            n
        }
        "a long cycle after the holder" => {
            s.group();
            let term = |to: usize| Some(Terminator { span: Default::default(), node: None, kind: TermKind::Goto(BlockId(to as u32)), region: RegionId(0) });
            let blocks = &mut s.body().blocks;
            blocks.resize_with(n + 1, Block::default);
            blocks.iter_mut().enumerate().for_each(|(i, b)| b.term = term(if i == n { 1 } else { i + 1 }));
            1
        }
        "wide captures" => {
            let objects: Vec<Local> = (0..n).map(|_| s.object()).collect();
            let g = s.closure(&objects);
            s.holder(g);
            1
        }
        _ => unreachable!("{shape}"),
    };
    (s, groups)
}

#[test]
fn the_pass_is_linear_also_where_it_refuses() {
    for shape in [
        "independent holders",
        "chain of aliases",
        "nested closures",
        "one group per body",
        "a holder deep in regions",
        "holders of one member",
        "each holder shares with the next",
        "a group refused by its last member",
        "an arena between every member and its holder",
        "holders refused by a read of the field",
        "no closure",
        "closures and no holder",
        "a long cycle after the holder",
        "instances of one class",
        "wide captures",
    ] {
        let mut smaller: Option<usize> = None;
        for n in [100, 1000, 10_000] {
            let (s, groups) = shaped(shape, n);
            let time = std::time::Instant::now();
            let (counted, got) = s.run();
            let time = time.elapsed();
            eprintln!("{shape} {n}: {counted} counted, {got} groups, {time:?}");
            assert_eq!(got, groups, "{shape} {n}");
            assert!(time.as_secs() < 60, "{shape} {n}: {time:?}");
            if matches!(shape, "no closure" | "closures and no holder") {
                assert_eq!(counted, 0, "{shape} {n}");
            } else if let Some(smaller) = smaller {
                assert!(counted * 2 <= smaller * 21, "{shape} {n}: {counted} after {smaller}");
            }
            smaller = Some(counted);
        }
    }
}
