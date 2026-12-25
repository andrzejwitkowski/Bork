//! #541: what a use of a reference does (clone the handle, or take it out of the variable) is decided when the type is final. Each shape of
//! `fixtures/late_types.txt` is one program in two versions, with the type known late and with the type written down.

use bork::frontend::check;
use bork::mir::build::build_function_results;
use bork::mir::print::print_body;
use bork::mir::safepoint::verify_executable_with;
use bork::mir::{Body, LocalKind, Operand, RefOp, Rvalue, StmtKind, Summaries, TermKind};

const KINDS: [&str; 2] = ["Ref", "ArenaRef"];

struct Shape {
    name: &'static str,
    exit: i32,
    /// `ref_clone` and `ref_move_out` in the program's own functions.
    counts: (usize, usize),
    /// The planner places an object differently, so the text of the MIR differs.
    plan: bool,
    text: &'static str,
}

const FIXTURE: &str = include_str!("fixtures/late_types.txt");

fn shapes() -> Vec<Shape> {
    let shapes: Vec<Shape> = FIXTURE
        .split("\n=== ")
        .skip(2)
        .map(|section| {
            let (header, text) = section.split_once('\n').unwrap();
            let words: Vec<&str> = header.split(' ').collect();
            let number = |i: usize, key: &str| words[i].strip_prefix(key).unwrap_or_else(|| panic!("{header}")).parse::<usize>().unwrap();
            Shape { name: words[0], exit: number(1, "exit=") as i32, counts: (number(2, "clone="), number(3, "move_out=")), plan: words.get(4) == Some(&"plan"), text }
        })
        .collect();
    assert!(shapes.len() >= 58, "{} shapes", shapes.len());
    shapes
}

impl Shape {
    /// The program with the type known late (`side` 0) or written down (1).
    fn program(&self, kind: &str, side: usize) -> String {
        let head = FIXTURE.split("\n=== ").nth(1).unwrap().strip_prefix("head\n").unwrap();
        let mut out = head.to_string();
        for (i, part) in self.text.split(['«', '»']).enumerate() {
            out += if i % 2 == 0 { part } else { part.split('|').nth(side).unwrap() };
        }
        out.replace("@R", kind)
    }
}

/// The bodies codegen gets, and whether each is one of the program's own functions (the vectors are the only part of the prelude the shapes use).
fn build(what: &str, source: &str) -> (Vec<(Body, bool)>, bork::ty::TyCtx) {
    let mut result = check(source);
    assert!(result.is_ok(), "{what}: {:?}\n{source}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let bodies = build_function_results(&mono, &result.tcx).unwrap().into_iter().map(Result::unwrap);
    let own = |b: &Body| !["Vec", "SegVec", "vec", "segVec"].iter().any(|p| b.name.starts_with(p));
    (bodies.map(|b| (own(&b), b)).map(|(own, b)| (b, own)).collect(), result.tcx)
}

/// The text of the statements of `body`, without what differs because one version is generic: the type arguments in names. The locals' types are left out too.
fn text(body: &Body, tcx: &bork::ty::TyCtx) -> Vec<String> {
    let strip = |line: &str| {
        let line = line.split("  // ").next().unwrap();
        let (line, target) = line.split_at(line.rfind(" -> bb").unwrap_or(line.len()));
        match (line.find('<'), line.rfind('>')) {
            (Some(a), Some(b)) if a < b && !line.contains("register_strong_root") => format!("{}{}{target}", &line[..a], &line[b + 1..]),
            _ => format!("{line}{target}"),
        }
    };
    print_body(body, tcx).lines().filter(|l| !l.starts_with("  let ")).map(strip).collect()
}

fn count(bodies: &[(Body, bool)], what: impl Fn(&StmtKind) -> bool) -> usize {
    bodies.iter().filter(|(_, user)| *user).flat_map(|(b, _)| &b.blocks).flat_map(|b| &b.stmts).filter(|s| what(&s.kind)).count()
}

#[test]
fn a_type_known_late_gives_the_mir_of_the_type_written_down() {
    for shape in shapes() {
        for kind in KINDS {
            let what = format!("{} {kind}", shape.name);
            let [late, typed] = [0, 1].map(|side| build(&what, &shape.program(kind, side)));
            // The numbers are absolute: a mistake in the classification itself would change both versions alike.
            for (version, (bodies, _)) in [("late", &late), ("typed", &typed)] {
                let counts = (count(bodies, |s| matches!(s, StmtKind::Ref(RefOp::Clone { .. }))), count(bodies, |s| matches!(s, StmtKind::Ref(RefOp::MoveOut { .. }))));
                assert_eq!(counts, shape.counts, "{what}, {version}: (clones, moves)");
            }
            let [a, b] = [&late, &typed].map(|(bodies, tcx)| bodies.iter().map(|(b, _)| text(b, tcx)).collect::<Vec<_>>());
            assert!(shape.plan && kind == "Ref" || a == b, "{what}: {a:#?}\n{b:#?}");
            assert!(!shape.plan || kind != "Ref" || a != b, "{what}: the planner makes no difference any more, take `plan` out");
        }
    }
}

/// Every operand of a statement or a terminator that may be a reference.
fn operands(kind: &mut StmtKind) -> Vec<&mut Operand> {
    match kind {
        StmtKind::Assign(_, Rvalue::Use(v)) | StmtKind::Observe { value: v, .. } => vec![v],
        StmtKind::Assign(_, Rvalue::Closure { captures, .. }) => captures.iter_mut().collect(),
        StmtKind::Ref(RefOp::Store { value: v, .. } | RefOp::Rehome { value: v, .. } | RefOp::Drop(v) | RefOp::Count { value: v, .. } | RefOp::IsNone { value: v, .. } | RefOp::Clone { src: v, .. }) => vec![v],
        StmtKind::Ref(RefOp::Eq { lhs, rhs, .. }) => vec![lhs, rhs],
        StmtKind::Intrinsic { args, .. } => args.iter_mut().collect(),
        _ => Vec::new(),
    }
}

/// The MIR #541 made: the operation that gives a temporary its lease is missing, and what used the temporary gets the variable itself. The verifier has to
/// refuse it wherever the temporary went, for that reason and no other.
#[test]
fn the_verifier_refuses_a_reference_handed_on_without_a_lease_of_its_own() {
    let (mut by_consumer, mut refused) = (std::collections::BTreeMap::<String, usize>::new(), 0);
    for shape in shapes() {
        for kind in KINDS {
            let (bodies, tcx) = build(shape.name, &shape.program(kind, 0));
            let sums = Summaries::of(bodies.iter().map(|(b, _)| b), &tcx);
            for (body, _) in &bodies {
                assert!(verify_executable_with(body, &tcx, &sums).is_empty(), "{} {kind}: {}", shape.name, body.name);
                for (b, block) in body.blocks.iter().enumerate() {
                    for (s, stmt) in block.stmts.iter().enumerate() {
                        let (dst, instead) = match &stmt.kind {
                            StmtKind::Ref(RefOp::Clone { dst, src }) => (dst, Operand::Copy(src.place().unwrap().clone())),
                            StmtKind::Ref(RefOp::MoveOut { dst, src }) => (dst, Operand::Move(src.clone())),
                            _ => continue,
                        };
                        // A payload bound by a `when` is cloned into its variable, which nothing takes over.
                        if body.local(dst.local).unwrap().kind != LocalKind::Temp {
                            continue;
                        }
                        let mut broken = body.clone();
                        broken.blocks[b].stmts.remove(s);
                        let mut changed = 0;
                        for block in &mut broken.blocks {
                            let mut all: Vec<&mut Operand> = block.stmts.iter_mut().flat_map(|s| operands(&mut s.kind)).collect();
                            if let Some(TermKind::Call { args, .. } | TermKind::CallClosure { args, .. }) = block.term.as_mut().map(|t| &mut t.kind) {
                                all.extend(args);
                            }
                            for op in all.into_iter().filter(|op| op.place() == Some(dst)) {
                                *op = instead.clone();
                                changed += 1;
                            }
                        }
                        let what = format!("{} {kind}, {} bb{b}[{s}] {:?}", shape.name, body.name, stmt.kind);
                        assert!(changed > 0, "{what}: nothing used the temporary");
                        let found = verify_executable_with(&broken, &tcx, &sums);
                        assert!(!found.is_empty(), "{what}: accepted");
                        refused += 1;
                        for m in found {
                            let words = m.message.strip_prefix("T1: ").and_then(|m| m.split_once(" takes over the lease of ")).unwrap_or_else(|| panic!("{what}: refused for another reason: {}", m.message));
                            *by_consumer.entry(words.0.to_string()).or_default() += 1;
                        }
                    }
                }
            }
        }
    }
    eprintln!("{refused} bodies refused, by who took the lease: {by_consumer:?}");
    let consumers: Vec<&str> = by_consumer.keys().map(String::as_str).collect();
    assert_eq!(consumers, ["a call", "a closure", "a comparison", "a count", "a drop", "a rehome", "a slot store", "a store", "an assignment"]);
}

/// A copy of a temporary is no better than one of a variable: `call same(copy _3)` and a release of `_3` afterwards is one lease released twice.
#[test]
fn the_verifier_refuses_a_temporary_that_is_handed_on_and_kept() {
    let shape = shapes().into_iter().find(|s| s.name == "argument").unwrap();
    let (bodies, tcx) = build("argument", &shape.program("Ref", 0));
    let sums = Summaries::of(bodies.iter().map(|(b, _)| b), &tcx);
    let mut broken = bodies.iter().find(|(b, _)| b.name == "main$closure0").unwrap().0.clone();
    let term = broken.blocks[0].term.as_mut().unwrap();
    let TermKind::Call { callee, args, target: Some(next), .. } = &mut term.kind else { panic!("{:?}", term.kind) };
    let (Operand::Move(temp), "same") = (args[0].clone(), callee.as_str()) else { panic!("{callee} {args:?}") };
    args[0] = Operand::Copy(temp.clone());
    let next = next.0 as usize;
    let release = bork::mir::Statement { kind: StmtKind::Ref(RefOp::Drop(Operand::Move(temp))), ..broken.blocks[0].stmts[0].clone() };
    broken.blocks[next].stmts.insert(0, release);
    let found: Vec<String> = verify_executable_with(&broken, &tcx, &sums).into_iter().map(|m| m.message).collect();
    assert!(matches!(&found[..], [m] if m.starts_with("T1: a call takes over the lease of ")), "{found:?}");
}

/// `q.r = copy s.r`: the handle of one field copied into another one. No name is involved, so no rule about variables sees it.
#[test]
fn the_verifier_refuses_a_field_copied_into_a_field() {
    let source = "class Node { id: i32 }\nclass Slot { r: Ref<Node> }\nfun main(): i32 {\n    val a: Ref<Node> = Node(1)\n    val s = Slot(a)\n    val q = Slot(s.r)\n    return 0\n}\n";
    let (bodies, tcx) = build("fields", source);
    let sums = Summaries::of(bodies.iter().map(|(b, _)| b), &tcx);
    let mut broken = bodies.iter().find(|(b, _)| b.name == "main").unwrap().0.clone();
    let stmts = &mut broken.blocks[0].stmts;
    let (at, temp, field) = stmts.iter().enumerate().find_map(|(i, s)| match &s.kind {
        StmtKind::Ref(RefOp::Clone { dst, src }) if !src.place().unwrap().is_bare() => Some((i, dst.clone(), src.place().unwrap().clone())),
        _ => None,
    }).unwrap();
    let store = stmts.iter_mut().find(|s| matches!(&s.kind, StmtKind::Ref(RefOp::Store { value, .. }) if value.place() == Some(&temp))).unwrap();
    let StmtKind::Ref(RefOp::Store { slot, .. }) = store.kind.clone() else { unreachable!() };
    store.kind = StmtKind::Assign(slot, Rvalue::Use(Operand::Copy(field)));
    stmts.remove(at);
    let found: Vec<String> = verify_executable_with(&broken, &tcx, &sums).into_iter().map(|m| m.message).collect();
    assert!(matches!(&found[..], [m] if m.starts_with("T1: an assignment takes over the lease of ")), "{found:?}");
}

/// #547: `promote` of a reference is a `move` into a variable of an outer region, so the MIR is the same.
#[test]
fn a_promote_of_a_reference_is_a_move() {
    let program = |word: &str| {
        format!("class Node {{ id: i32 }}\nclass Cell<T> {{ value: T }}\nfun same(r: Ref<Node>): Ref<Node> {{ return r }}\nfun lift<T>(x: T, y: T): Cell<T> {{\n    var out = move y\n    {{\n        val inner = move x\n        out = {word} inner\n    }}\n    return Cell(move out)\n}}\n\
fun main() {{\n    val a: Ref<Node> = Node(1)\n    var out: Ref<Node> = None\n    {{\n        val r = a\n        out = {word} r\n    }}\n    val c = Cell({{ r ->\n        var s = same(r)\n        {{\n            val t = move r\n            s = {word} t\n        }}\n        1\n    }})\n    c.value(a)\n    val b: ArenaRef<Node> = Node(2)\n    lift(a, a)\n    lift(b, b)\n}}\n")
    };
    let [promoted, moved] = ["promote", "move"].map(|word| build(word, &program(word)));
    let [a, b] = [&promoted, &moved].map(|(bodies, tcx)| bodies.iter().map(|(b, _)| text(b, tcx)).collect::<Vec<_>>());
    assert_eq!(a, b);
    // One in `main`, two in the closure, three in each instance of `lift`, one more where each cell takes its value.
    assert_eq!(count(&promoted.0, |s| matches!(s, StmtKind::Ref(RefOp::MoveOut { .. }))), 1 + 2 + 2 * 4);
}

/// One generic function with several type arguments in one program: each instance is what it is alone, and one without a reference has no operation on references.
#[test]
fn an_instance_does_not_depend_on_the_others() {
    let program = |calls: &str| {
        format!("class Node {{ id: i32 }}\nclass Two<T> {{\n    a: T\n    b: T\n}}\nfun f<T>(x: T, y: T): Two<T> {{ return Two(x, move y) }}\nfun main(): i32 {{\n    val r: Ref<Node> = Node(1)\n    val a: ArenaRef<Node> = Node(2)\n{calls}    return 0\n}}\n")
    };
    let calls = [("Ref<Node>", "    val p = f(r, r)\n"), ("ArenaRef<Node>", "    val q = f(a, a)\n"), ("i32", "    val s = f(1, 2)\n"), ("String", "    val t = f(\"a\", \"b\")\n")];
    let instance = |source: &str, ty: &str| {
        let (bodies, tcx) = build(ty, source);
        let name = format!("f<{ty}>");
        let (body, _) = bodies.iter().find(|(b, _)| b.name == name).unwrap_or_else(|| panic!("no {name}"));
        print_body(body, &tcx)
    };
    let forward: String = calls.iter().map(|(_, c)| *c).collect();
    let backward: String = calls.iter().rev().map(|(_, c)| *c).collect();
    for (ty, call) in calls {
        let alone = instance(&program(call), ty);
        assert_eq!(alone, instance(&program(&forward), ty), "{ty}");
        assert_eq!(alone, instance(&program(&backward), ty), "{ty}");
        let ops = (alone.matches(" = ref_clone ").count(), alone.matches(" = ref_move_out ").count());
        assert_eq!(ops, if ty.contains("Ref") { (1, 1) } else { (0, 0) }, "{alone}");
    }
}

#[cfg(feature = "codegen")]
mod common;

/// Builds every program and runs it with the release and the debug runtime, under every collector, the debug runs with the lease audit.
#[cfg(feature = "codegen")]
#[test]
fn every_shape_runs_clean_under_every_collector() {
    use std::process::Command;
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("late-types-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let programs: Vec<(String, String, i32)> = shapes().iter().flat_map(|s| KINDS.map(|k| (format!("{}-{k}", s.name), s.program(k, 0), s.exit))).collect();
    let run = |(name, source, exit): &(String, String, i32)| {
        let file = dir.join(format!("{name}.bork"));
        std::fs::write(&file, source).unwrap();
        for debug in [false, true] {
            let bin = dir.join(format!("{name}-{debug}"));
            let built = Command::new(env!("CARGO_BIN_EXE_bork")).arg("build").args(debug.then_some("-g")).arg("-o").arg(&bin).arg(&file).output().unwrap();
            assert!(built.status.success(), "{name}: {}", String::from_utf8_lossy(&built.stderr));
            for (policy, eager) in [("off", "0"), ("tracing", "0"), ("tracing", "1"), ("rc", "0"), ("rc", "1"), ("rc-hybrid", "0"), ("rc-hybrid", "1")] {
                let mut command = Command::new(&bin);
                command.env("BORK_ADAPTIVE_GC", policy).env("BORK_ADAPTIVE_GC_EAGER", eager).env_remove("BORK_LEASE_AUDIT");
                if debug {
                    command.env("BORK_LEASE_AUDIT", "1");
                }
                let out = command.output().unwrap();
                let (what, stderr) = (format!("{name}, debug={debug}, {policy}, eager={eager}"), String::from_utf8_lossy(&out.stderr));
                assert_eq!(out.status.code(), Some(*exit), "{what}: {:?}\n{stderr}", out.status);
                if debug {
                    let report = common::parse_audit_report(&stderr).unwrap_or_else(|e| panic!("{what}: {e}\n{stderr}"));
                    assert!(report["external_leases"] > 0 && report["outstanding"] == 0, "{what}: {report:?}");
                }
            }
            std::fs::remove_file(&bin).unwrap();
        }
    };
    std::thread::scope(|scope| programs.chunks(programs.len().div_ceil(4)).for_each(|part| drop(scope.spawn(|| part.iter().for_each(run)))));
    std::fs::remove_dir_all(&dir).unwrap();
}
