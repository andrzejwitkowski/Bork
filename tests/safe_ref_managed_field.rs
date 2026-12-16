//! #463: `r?.field` where the field is `Ref<U>` / `ArenaRef<U>` (receiver `Ref<T>` / `ArenaRef<T>`). The result is the flat field
//! type; MIR clones the field, rehomes it into the sink and only then releases the observation. When the field is a handle only
//! after monomorphization (`Cell<T>` with `T = Ref<U>`), the result is `Some(handle)` stored through the `Store` protocol.

mod common;

use bork::frontend::check;
use bork::mir::build::build_program;
use bork::mir::print::print_body;
use bork::mir::safepoint::verify_executable;
use bork::mir::{ArenaTarget, Body, Local, Operand, Place, Proj, RefOp, Statement, StmtKind, TermKind};
use std::process::Command;

const KINDS: [&str; 2] = ["Ref", "ArenaRef"];

/// Every (receiver kind, field kind) pair.
fn cells() -> Vec<(&'static str, &'static str)> {
    KINDS.iter().flat_map(|r| KINDS.iter().map(move |f| (*r, *f))).collect()
}

/// One distinct value per combination, so a mix-up between matrix cells changes the answer.
fn expected(recv: &str, field: &str) -> i32 {
    match (recv, field) {
        ("Ref", "Ref") => 7,
        ("Ref", _) => 11,
        (_, "Ref") => 13,
        _ => 17,
    }
}

const HOLDER: &str = "class Parent { id: i32 }\nclass Holder { id: i32\n parent: {field}<Parent> }\n";

fn holder(field: &str) -> String {
    HOLDER.replace("{field}", field)
}

/// `get` returns the flat field type with no conversion: a wrong result type is a type error.
fn program(recv: &str, field: &str) -> String {
    let k = expected(recv, field);
    holder(field)
        + &format!(
            "fun get(r: {recv}<Holder>): {field}<Parent> {{ return r?.parent }}\n\
             fun main(): i32 {{\n val h = Holder(1, Parent({k}))\n val r: {recv}<Holder> = h\n val p = get(r)\n \
             val v = if val q = p {{ q.id }} else {{ 0 }}\n println(v)\n return v\n}}\n"
        )
}

/// The observation is the last keeper of the `Holder`'s arena: `h` dies with its block, `r` is moved into the observation and
/// then dropped, and the dynamic arena's strong root is released at the block's exit. Only the rehomed result keeps the `Parent`
/// alive afterwards.
fn program_last_keeper(field: &str) -> String {
    let k = expected("ArenaRef", field);
    holder(field)
        + &format!(
            "fun main(): i32 {{\n var r: ArenaRef<Holder> = None\n {{\n  val h = Holder(1, Parent({k}))\n  r = h\n }}\n \
             val p = (move r)?.parent\n return if val q = p {{ q.id }} else {{ 0 }}\n}}\n"
        )
}

/// The same with a self-reference (`n.parent = n` lives in one arena and is not counted), so a plain clone cannot keep the arena.
const SELF_REF_LAST_KEEPER: &str = "class Node {\n    id: i32\n    parent: ArenaRef<Node>\n}\n\
fun main(): i32 {\n    var r: ArenaRef<Node> = None\n    {\n        val n = Node(7, None)\n        n.parent = n\n        r = n\n    }\n    \
val q = (move r)?.parent\n    return if val x = q { x.id } else { 0 }\n}\n";

/// A live receiver whose field is `None`: the original #463 shape.
fn program_none_field(recv: &str, field: &str) -> String {
    let k = expected(recv, field);
    holder(field)
        + &format!(
            "fun get(r: {recv}<Holder>): {field}<Parent> {{ return r?.parent }}\n\
             fun main(): i32 {{\n val h = Holder(1, None)\n val r: {recv}<Holder> = h\n val p = get(r)\n return if val q = p {{ q.id }} else {{ {k} }}\n}}\n"
        )
}

/// A `None` receiver.
fn program_none_receiver(recv: &str, field: &str) -> String {
    let k = expected(recv, field);
    holder(field)
        + &format!(
            "fun get(r: {recv}<Holder>): {field}<Parent> {{ return r?.parent }}\n\
             fun main(): i32 {{\n val r: {recv}<Holder> = None\n val p = get(r)\n return if val q = p {{ q.id }} else {{ {k} }}\n}}\n"
        )
}

/// `r?.parent?.id`: the second `?.` runs on the flat handle the first one returned.
fn program_chained(recv: &str, field: &str) -> String {
    let k = expected(recv, field);
    holder(field) + &format!("fun main(): i32 {{\n val h = Holder(1, Parent({k}))\n val r: {recv}<Holder> = h\n return if val q = r?.parent?.id {{ q }} else {{ 0 }}\n}}\n")
}

/// The flat result converts like any handle: `Ref` <-> `ArenaRef` on assignment.
fn program_converted(recv: &str, field: &str, to: &str) -> String {
    let k = expected(recv, field);
    holder(field) + &format!("fun main(): i32 {{\n val h = Holder(1, Parent({k}))\n val r: {recv}<Holder> = h\n val p: {to}<Parent> = r?.parent\n return if val q = p {{ q.id }} else {{ 0 }}\n}}\n")
}

/// A field that is an expired `Weak` (its target's block ended), and a receiver that is one.
const EXPIRED_FIELD: &str = "class Node {\n    id: i32\n    parent: ArenaRef<Node>\n}\n\
fun main(): i32 {\n    var saved: ArenaRef<Node> = None\n    {\n        val parent = Node(1, None)\n        val child = Node(2, parent)\n        saved = child\n    }\n    \
val p = saved?.parent\n    return if val q = p { q.id } else { 99 }\n}\n";
const EXPIRED_RECEIVER: &str = "class Node {\n    id: i32\n    parent: ArenaRef<Node>\n}\n\
fun main(): i32 {\n    var saved: ArenaRef<Node> = None\n    {\n        val parent = Node(1, None)\n        val child = Node(2, parent)\n        saved = child\n    }\n    \
var out = 98\n    if val c = saved {\n        val w: ArenaRef<Node> = c.parent\n        val gp = w?.parent\n        out = if val q = gp { q.id } else { 99 }\n    }\n    return out\n}\n";

/// Ordinary and nullable fields keep their `Some(f)` / flattened shape.
fn program_plain(recv: &str, label: &str) -> String {
    format!(
        "class Holder {{ id: i32\n label: String? }}\nfun main(): i32 {{\n val h = Holder(3, {label})\n val r: {recv}<Holder> = h\n val a: i32? = r?.id\n \
         val l: String? = r?.label\n return (a ?: 0) * 10 + (l?.length ?: 0)\n}}\n"
    )
}

/// `Cell<T>` read through `?.` where `T` is a handle only after monomorphization: the result is `Option<T>` (`Some(handle)`).
/// `read` hands the field back, so it is both stored into the enum and read afterwards.
fn program_generic(kind: &str) -> String {
    format!(
        "class Node {{ id: i32 }}\nclass Cell<T> {{ value: T }}\nfun read<T>(r: {kind}<Cell<T>>): T? {{ return r?.value }}\n\
         fun main(): i32 {{\n val n: {kind}<Node> = Node(5)\n val c: {kind}<Cell<{kind}<Node>>> = Cell(n)\n val q = read(c)\n val keep = c?.value\n \
         var i = 0\n while (i < 3) {{\n  i = i + 1\n }}\n return if val x = q {{ if val v = x?.id {{ v }} else {{ 1000 }} }} else {{ 10000 }}\n}}\n"
    )
}

/// The reproducer of the review: the result is only bound, never read.
fn program_generic_bound(kind: &str) -> String {
    format!(
        "class Node {{ id: i32 }}\nclass Cell<T> {{ value: T }}\nfun read<T>(r: {kind}<Cell<T>>) {{\n val q = r?.value\n}}\n\
         fun main() {{\n val n: {kind}<Node> = Node(2)\n val c: {kind}<Cell<{kind}<Node>>> = Cell(n)\n read(c)\n}}\n"
    )
}

fn bodies(source: &str) -> (bork::ty::TyCtx, Vec<Body>) {
    let mut result = check(source);
    assert!(result.is_ok(), "frontend rejected: {:?}\n{source}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let bodies = build_program(&mono, &result.tcx).expect("MIR builds");
    (result.tcx, bodies)
}

/// The one body whose name starts with `prefix`, verified in full (structure, leases, safepoints).
fn verified_body(source: &str, prefix: &str) -> (bork::ty::TyCtx, Body) {
    let (tcx, bodies) = bodies(source);
    for b in &bodies {
        let errors = verify_executable(b, &tcx);
        assert!(errors.is_empty(), "`{}` does not verify: {errors:#?}\n{}", b.name, print_body(b, &tcx));
    }
    let body = bodies.into_iter().find(|b| b.name.starts_with(prefix)).unwrap_or_else(|| panic!("no body `{prefix}`"));
    (tcx, body)
}

/// The first `Observe` of `body` (the receiver's: a later `if val` observes too) and the statements of its two arms (the switch on `absent` decides: `1 -> none`).
struct Flow {
    obs: Local,
    object: Local,
    block: usize,
    at: usize,
    present: Vec<Statement>,
    absent: Vec<Statement>,
}

fn flow(body: &Body) -> Flow {
    let mut found = body.blocks.iter().enumerate().flat_map(|(bi, b)| b.stmts.iter().enumerate().filter_map(move |(si, s)| if let StmtKind::Observe { obs, object, absent, .. } = &s.kind { Some((bi, si, *obs, *object, *absent)) } else { None }));
    let (block, at, obs, object, absent) = found.next().expect("an observation");
    let Some(TermKind::Switch { value, cases, otherwise }) = body.blocks[block].term.as_ref().map(|t| &t.kind) else { panic!("the observation is followed by a switch") };
    assert_eq!(value, &Operand::Copy(Place::local(absent)), "the switch tests the observation's own `absent` flag");
    let [(1, none)] = cases.as_slice() else { panic!("one `absent` case") };
    let arm = |b: &bork::mir::BlockId| body.blocks[b.0 as usize].stmts.clone();
    Flow { obs, object, block, at, present: arm(otherwise), absent: arm(none) }
}

fn index_of(stmts: &[Statement], what: &str, pred: impl Fn(&StmtKind) -> bool) -> usize {
    stmts.iter().position(|s| pred(&s.kind)).unwrap_or_else(|| panic!("no {what} in {:#?}", stmts.iter().map(|s| &s.kind).collect::<Vec<_>>()))
}

fn bare(op: &Operand) -> Option<Local> {
    op.place().filter(|p| p.is_bare()).map(|p| p.local)
}

/// Observe(receiver) -> Clone(observed_object.field) -> Rehome(move clone) [-> Store(move rehomed)] -> ObservationRelease(same
/// observation), each consuming the previous result, in that order on the present path, and none of them on the absent one.
/// Returns the local the last data step produced.
fn assert_dataflow(f: &Flow, stored: bool, what: &str) -> Local {
    let p = &f.present;
    let clone = index_of(p, "the field clone", |k| matches!(k, StmtKind::Ref(RefOp::Clone { src: Operand::Copy(s), .. }) if s.local == f.object && matches!(s.proj.as_slice(), [Proj::Deref, Proj::Field(_)])));
    let StmtKind::Ref(RefOp::Clone { dst, .. }) = &p[clone].kind else { unreachable!() };
    let cloned = dst.local;
    let rehome = index_of(p, "a rehome of the cloned field", |k| matches!(k, StmtKind::Ref(RefOp::Rehome { value: Operand::Move(v), .. }) if v.is_bare() && v.local == cloned));
    let StmtKind::Ref(RefOp::Rehome { dst, .. }) = &p[rehome].kind else { unreachable!() };
    let rehomed = dst.local;
    let mut last = rehome;
    if stored {
        last = index_of(p, "a store of the rehomed handle", |k| matches!(k, StmtKind::Ref(RefOp::Store { value, fresh: true, .. }) if bare(value) == Some(rehomed)));
    }
    let release = index_of(p, "the release of this observation", |k| matches!(k, StmtKind::ObservationRelease(o) if *o == f.obs));
    assert!(clone < rehome && rehome <= last && last < release, "{what}: clone {clone}, rehome {rehome}, store/last {last}, release {release}");
    let none = |k: &StmtKind| matches!(k, StmtKind::Ref(RefOp::Clone { .. } | RefOp::Rehome { .. } | RefOp::Store { .. }) | StmtKind::ObservationRelease(_));
    assert!(!f.absent.iter().any(|s| none(&s.kind)), "{what}: the absent arm touches no handle and holds no observation");
    rehomed
}

/// #464 review: `Cell<T> { value: T? }` with `T = Ref<U>` has the field type `Option<handle>`, which already is the result type
/// (`T?` flattens): the whole enum is copied with its handles, it is not wrapped in a second `Some`.
fn program_generic_nullable_field(kind: &str) -> String {
    format!(
        "class Node {{ id: i32 }}\nclass Cell<T> {{ value: T? }}\nfun read<T>(r: {kind}<Cell<T>>): T? {{ return r?.value }}\n\
         fun main(): i32 {{\n val n: {kind}<Node> = Node(5)\n val c: {kind}<Cell<{kind}<Node>>> = Cell(Some(n))\n val q = read(c)\n val keep = c?.value\n \
         return if val x = q {{ if val v = x?.id {{ v }} else {{ 1000 }} }} else {{ 10000 }}\n}}\n"
    )
}

/// #464 review: the field read sits in a `return if`, so the temporary result of the `if` must go to the caller's arena too.
/// The caller reads the handle after `get` has returned (and its frame arena is gone).
fn program_return_if(recv: &str, field: &str) -> String {
    let k = expected(recv, field);
    holder(field)
        + &format!(
            "fun get(r: {recv}<Holder>, flag: bool): {field}<Parent> {{ return if (flag) {{ r?.parent }} else {{ None }} }}\n\
             fun main(): i32 {{\n val h = Holder(1, Parent({k}))\n val r: {recv}<Holder> = h\n val p = get(r, true)\n val none = get(r, false)\n \
             val a = if val q = p {{ q.id }} else {{ 0 }}\n val b = if val q = none {{ 100 }} else {{ 0 }}\n return a + b\n}}\n"
        )
}

/// The generic form of the same: the `if` has the type `Option<handle>` after monomorphization, so its slot is an enum slot.
fn program_return_if_generic(kind: &str) -> String {
    format!(
        "class Node {{ id: i32 }}\nclass Cell<T> {{ value: T }}\nfun pick<T>(r: {kind}<Cell<T>>, flag: bool): T? {{ return if (flag) {{ r?.value }} else {{ None }} }}\n\
         fun main(): i32 {{\n val n: {kind}<Node> = Node(5)\n val c: {kind}<Cell<{kind}<Node>>> = Cell(n)\n val q = pick(c, true)\n val z = pick(c, false)\n \
         val a = if val x = q {{ if val v = x?.id {{ v }} else {{ 1000 }} }} else {{ 10000 }}\n val b = if val y = z {{ 100 }} else {{ 0 }}\n return a + b\n}}\n"
    )
}

/// #464 review: a dead receiver and a live one with a dead field must be told apart (both used to give 99). `child` survives
/// through `saved`, its `parent` does not. Each program reads `alive` on the receiver of the `?.` first:
/// `10 * receiver_alive + (1 if the field was there)`.
const RECEIVER_GONE: &str = "class Node {\n    id: i32\n    parent: ArenaRef<Node>\n}\n\
fun main(): i32 {\n    var saved: ArenaRef<Node> = None\n    {\n        val parent = Node(1, None)\n        val child = Node(2, parent)\n        saved = child\n    }\n    \
var out = 98\n    if val c = saved {\n        val w: ArenaRef<Node> = c.parent\n        val alive = if val z = w { 1 } else { 0 }\n        val gp = w?.parent\n        \
val field = if val q = gp { 1 } else { 0 }\n        out = 10 * alive + field\n    }\n    return out\n}\n";
const FIELD_GONE: &str = "class Node {\n    id: i32\n    parent: ArenaRef<Node>\n}\n\
fun main(): i32 {\n    var saved: ArenaRef<Node> = None\n    {\n        val parent = Node(1, None)\n        val child = Node(2, parent)\n        saved = child\n    }\n    \
val alive = if val c = saved { 1 } else { 0 }\n    val p = saved?.parent\n    val field = if val q = p { 1 } else { 0 }\n    return 10 * alive + field\n}\n";

#[test]
fn mir_clones_then_rehomes_then_releases_the_observation() {
    for (recv, field) in cells() {
        let (tcx, body) = verified_body(&program(recv, field), "get");
        assert_dataflow(&flow(&body), false, &format!("{recv}/{field}:\n{}", print_body(&body, &tcx)));
    }
}

#[test]
fn a_field_that_is_a_handle_only_after_monomorphization_is_cloned_rehomed_and_stored() {
    for kind in KINDS {
        for source in [program_generic(kind), program_generic_bound(kind)] {
            let (tcx, body) = verified_body(&source, "read<");
            let what = format!("{kind}:\n{}", print_body(&body, &tcx));
            let f = flow(&body);
            assert_dataflow(&f, true, &what);
            // The handle goes into the `Option` through the enum's own drop glue, exactly like a constructed `Some(..)`.
            assert!(f.present.iter().any(|s| matches!(&s.kind, StmtKind::RegisterDrop { glue: bork::mir::DropGlue::Enum(_), .. })), "{what}");
        }
    }
}

/// #464 review: `value: T?` with `T = Ref<U>` gives `r?.value` the type `Option<Option<handle>>`. That is an enum field read through
/// `?.`, which the builder refuses up front (`SafeFieldEnum`, before `safe_ref_field` can wrap a whole `Option` as a handle), so no
/// MIR with mismatched types is ever produced.
#[test]
fn a_nullable_field_of_a_generic_class_is_refused_not_miscompiled() {
    for kind in KINDS {
        let source = program_generic_nullable_field(kind);
        let mut result = check(&source);
        assert!(result.is_ok(), "frontend rejected: {:?}\n{source}", result.diagnostics);
        let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).unwrap();
        let err = build_program(&mono, &result.tcx).expect_err("an enum field through `?.` is not supported");
        assert!(format!("{err:?}").contains("SafeFieldEnum"), "{kind}: {err:?}");
    }
}

/// The last-keeper programs in MIR: the dynamic arena's strong root is released at its block's exit, the receiver handle is moved
/// out and dropped right after it is observed, nothing else clones it, and so the observation is all that is left before the
/// field is cloned and rehomed.
fn assert_last_keeper(source: &str, what: &str) {
    let (tcx, body) = verified_body(source, "main");
    let f = flow(&body);
    let text = format!("{what}:\n{}", print_body(&body, &tcx));
    let stmts = &body.blocks[f.block].stmts;
    let StmtKind::Observe { value, .. } = &stmts[f.at].kind else { unreachable!() };
    let handle = bare(value).expect("the observed handle is a local");
    let root = index_of(&stmts[..f.at], "the strong root", |k| matches!(k, StmtKind::RegisterStrongRoot { owner: ArenaTarget::Current, .. }));
    let root_region = stmts[root].region;
    let exit = index_of(&stmts[..f.at], "the exit of the root's region", |k| matches!(k, StmtKind::RegionExit(r) if *r == root_region));
    assert!(root < exit, "{text}");
    let moved = index_of(&stmts[..f.at], "the move of the receiver out of its slot", |k| matches!(k, StmtKind::Ref(RefOp::MoveOut { dst, .. }) if dst.local == handle));
    let dropped = index_of(&stmts[f.at..], "the drop of the moved receiver", |k| matches!(k, StmtKind::Ref(RefOp::Drop(Operand::Move(p))) if p.is_bare() && p.local == handle)) + f.at;
    assert!(exit < moved && moved < f.at && f.at < dropped, "{text}");
    // No other keeper: the receiver's slot is never cloned or stored anywhere in the body.
    let slot = if let StmtKind::Ref(RefOp::MoveOut { src, .. }) = &stmts[moved].kind { src.local } else { unreachable!() };
    for s in body.blocks.iter().flat_map(|b| &b.stmts) {
        if let StmtKind::Ref(RefOp::Clone { src, .. }) = &s.kind {
            assert!(src.place().is_none_or(|p| p.local != slot && p.local != handle), "{text}");
        }
    }
    assert_dataflow(&f, false, &text);
}

#[test]
fn the_observation_is_the_last_keeper_of_the_receiver_before_the_rehome() {
    assert_last_keeper(SELF_REF_LAST_KEEPER, "self reference");
    for field in KINDS {
        assert_last_keeper(&program_last_keeper(field), &format!("ArenaRef/{field}"));
    }
}

#[test]
fn cli_dump_arenas_succeeds() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("bork-safe-ref-managed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (recv, field) in cells() {
        let path = dir.join(format!("{recv}_{field}.bork"));
        std::fs::write(&path, program(recv, field)).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_bork")).arg("--dump-arenas").arg(&path).output().unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.status.code(), Some(0), "{recv}/{field}: {stderr}");
        assert!(!stderr.contains("panicked"), "{recv}/{field}: {stderr}");
        assert!(!stdout.contains("# semantic errors"), "{recv}/{field}:\n{stdout}");
    }
}

/// A built program and what it must exit with. `critical` programs also run on the debug runtime with the lease audit.
struct Case {
    name: String,
    source: String,
    exit: i32,
    critical: bool,
}

fn case(name: impl Into<String>, source: String, exit: i32, critical: bool) -> Case {
    Case { name: name.into(), source, exit, critical }
}

fn run_cases() -> Vec<Case> {
    let mut all = vec![
        case("self_ref_last_keeper", SELF_REF_LAST_KEEPER.into(), 7, true),
        case("expired_field", EXPIRED_FIELD.into(), 99, false),
        case("expired_receiver", EXPIRED_RECEIVER.into(), 99, false),
    ];
    for field in KINDS {
        all.push(case(format!("last_keeper_ArenaRef_{field}"), program_last_keeper(field), expected("ArenaRef", field), true));
    }
    all.push(case("receiver_gone", RECEIVER_GONE.into(), 0, false));
    all.push(case("field_gone", FIELD_GONE.into(), 10, false));
    for kind in KINDS {
        all.push(case(format!("generic_{kind}"), program_generic(kind), 5, true));
        all.push(case(format!("return_if_generic_{kind}"), program_return_if_generic(kind), 5, true));
    }
    for (recv, field) in cells() {
        let k = expected(recv, field);
        all.push(case(format!("live_{recv}_{field}"), program(recv, field), k, false));
        all.push(case(format!("return_if_{recv}_{field}"), program_return_if(recv, field), k, true));
        all.push(case(format!("none_field_{recv}_{field}"), program_none_field(recv, field), k, false));
        all.push(case(format!("none_receiver_{recv}_{field}"), program_none_receiver(recv, field), k, false));
        all.push(case(format!("chained_{recv}_{field}"), program_chained(recv, field), k, false));
        for to in KINDS {
            all.push(case(format!("converted_{recv}_{field}_to_{to}"), program_converted(recv, field, to), k, false));
        }
    }
    for recv in KINDS {
        all.push(case(format!("plain_{recv}"), program_plain(recv, "Some(\"abcd\")"), 34, false));
        all.push(case(format!("plain_none_{recv}"), program_plain(recv, "None"), 30, false));
    }
    all
}

/// Built and run with the collector off, tracing, and tracing + EAGER; critical programs also on the debug runtime (`-g`) with
/// `BORK_LEASE_AUDIT`, whose report must be complete and violation-free.
#[cfg(feature = "codegen")]
#[test]
fn built_programs_keep_the_field_after_the_observation() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("bork-safe-ref-managed-run-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for c in run_cases() {
        let src = dir.join(format!("{}.bork", c.name));
        std::fs::write(&src, &c.source).unwrap();
        for debug in [false, true].into_iter().filter(|d| !d || c.critical) {
            let bin = dir.join(format!("{}{}", c.name, if debug { "_g" } else { "" }));
            let mut build = Command::new(env!("CARGO_BIN_EXE_bork"));
            build.arg("build");
            if debug {
                build.arg("-g");
            }
            let built = build.arg("-o").arg(&bin).arg(&src).output().unwrap();
            assert!(built.status.success(), "{}: {}", c.name, String::from_utf8_lossy(&built.stderr));
            for (gc, eager) in [(None, false), (Some("tracing"), false), (Some("tracing"), true)] {
                let mut run = Command::new(&bin);
                run.env_remove("BORK_ADAPTIVE_GC").env_remove("BORK_ADAPTIVE_GC_EAGER").env_remove("BORK_LEASE_AUDIT");
                if let Some(gc) = gc {
                    run.env("BORK_ADAPTIVE_GC", gc);
                }
                if eager {
                    run.env("BORK_ADAPTIVE_GC_EAGER", "1");
                }
                if debug {
                    run.env("BORK_LEASE_AUDIT", "1");
                }
                let out = run.output().unwrap();
                let stderr = String::from_utf8_lossy(&out.stderr);
                let at = format!("{} debug={debug} gc={gc:?} eager={eager}: {stderr}", c.name);
                assert_eq!(out.status.code(), Some(c.exit), "{at}");
                if debug {
                    common::parse_audit_report(&stderr).unwrap_or_else(|e| panic!("{at}: {e}"));
                }
            }
        }
    }
}
