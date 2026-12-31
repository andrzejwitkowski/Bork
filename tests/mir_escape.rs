//! Object-lifetime errors come from MIR (`mir::escape`, run by `check`): every `check_fail` program that expects one
//! gets it from MIR alone, and no program that must check or build gets a false one.

use std::fs;
use std::path::{Path, PathBuf};

use bork::frontend::object_lifetime_errors;

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "bork") {
            out.push(path);
        }
    }
}

const LIFETIME: [&str; 2] = ["is freed before the value that stores it", "is declared inside a loop"];

fn expected(source: &str) -> Option<&'static str> {
    let diag = source.lines().take(30).find_map(|l| l.trim().strip_prefix("//")?.trim().strip_prefix("diag:").map(|d| d.trim().to_owned()))?;
    LIFETIME.into_iter().find(|m| diag.contains(m))
}

#[test]
fn check_fail_lifetime_errors_come_from_mir() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("programs");
    let mut files = Vec::new();
    collect(&root.join("check_fail"), &mut files);
    files.sort();
    let (mut pinned, mut missing) = (0, Vec::new());
    for file in files {
        let source = fs::read_to_string(&file).unwrap();
        let Some(wanted) = expected(&source) else { continue };
        pinned += 1;
        if !object_lifetime_errors(&source).iter().any(|d| d.message.contains(wanted)) {
            missing.push(file.strip_prefix(&root).unwrap().display().to_string());
        }
    }
    assert!(pinned >= 10, "only {pinned} lifetime programs found");
    assert!(missing.is_empty(), "MIR does not report: {missing:?}");
}

#[test]
fn no_lifetime_error_on_programs_that_check_or_build() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("programs");
    let mut files = Vec::new();
    for suite in ["check", "build"] {
        collect(&root.join(suite), &mut files);
    }
    files.sort();
    for file in files {
        let found = object_lifetime_errors(&fs::read_to_string(&file).unwrap());
        assert!(found.is_empty(), "{}: {found:?}", file.display());
    }
}

// #578: an escape through what an object holds, through a result and through a by-address capture.

const CLASSES: &str = "class Node { id: i32 }\nclass Inner { n: Node }\nclass Holder { b: Inner }\nfun mk(n: Node): Inner { return Inner(move n) }\nfun set(h: &rw Inner, n: Node) { h.n = move n }\n";

/// `body` as the statements of a `main` with `h`, a holder older than the block that declares `n`.
fn in_block(decls: &str, body: &str) -> String {
    format!("{CLASSES}{decls}\nfun main(): i32 {{\n    var h = Holder(Inner(Node(0)))\n    if (true) {{\n        val n = Node(7)\n        {body}\n    }}\n    return h.b.n.id\n}}\n")
}

fn refused(name: &str, source: &str) {
    let found = object_lifetime_errors(source);
    assert!(found.iter().any(|d| LIFETIME.into_iter().any(|m| d.message.contains(m))), "{name} is accepted: {found:?}");
}

fn accepted(name: &str, source: &str) {
    let found = bork::frontend::check(source).diagnostics;
    assert!(found.is_empty(), "{name}: {found:?}");
}

#[test]
fn e0_reproductions_are_refused() {
    refused("p1", include_str!("../docs/mir/data/569/programs/p1.bork"));
    refused("p2", include_str!("../docs/mir/data/569/programs/p2.bork"));
    refused("p3", include_str!("../docs/mir/data/569/programs/p3.bork"));
}

#[test]
fn what_an_object_or_a_result_holds_escapes_with_it() {
    let cases: &[(&str, &str, &str)] = &[
        ("two calls", "fun mk2(n: Node): Inner { return mk(move n) }\nfun put(h: &rw Holder, i: Inner) { h.b = move i }", "put(&rw h, mk2(move n))"),
        ("recursion", "fun rec(n: Node, k: i32): Inner { if (k == 0) { return Inner(move n) }\n return rec(move n, k - 1) }", "h.b = rec(move n, 2)"),
        ("method", "class M { x: i32\n  fun put(this: Self, n: Node): Inner { return Inner(move n) } }", "val m = M(1)\n h.b = m.put(move n)"),
        ("alias in the callee", "fun put(h: &rw Holder, n: Node) { var t = Holder(Inner(Node(0)))\n val i = t.b\n i.n = move n\n h.b = t.b }", "put(&rw h, move n)"),
        ("projected source", "", "val w = Holder(Inner(Node(7)))\n h.b = w.b"),
        ("closure field write", "", "val f = { -> h.b = Inner(n) }\n f()"),
        ("closure result", "", "val f = { -> Inner(n) }\n h.b = f()"),
        ("closure through a wrapper", "fun run(f: () -> Inner): Inner { return f() }", "h.b = run({ -> Inner(n) })"),
        ("unknown callback", "fun apply(f: (Node) -> Inner, n: Node): Inner { return f(move n) }", "val g: (Node) -> Inner = { x -> mk(x) }\n h.b = apply(g, move n)"),
        ("nested closure", "", "val f = { ->\n val g = { -> h.b = Inner(n) }\n g() }\n f()"),
    ];
    for (name, decls, body) in cases {
        refused(name, &in_block(decls, body));
    }
    refused("enum payload", &format!("{CLASSES}enum E {{ A(n: Node), B }}\nclass K {{ e: E }}\nfun fill(k: &rw K, n: Node) {{ k.e = E.A(move n) }}\nfun main(): i32 {{ var k = K(E.B)\n if (true) {{ val n = Node(7)\n fill(&rw k, move n) }}\n return 0 }}\n"));
    refused("field of a result", &format!("{CLASSES}fun mki(): Inner {{ return Inner(Node(7)) }}\nfun main(): i32 {{ var h = Inner(Node(0))\n if (true) {{ val x = mki()\n set(&rw h, x.n) }}\n return h.n.id }}\n"));
    refused("temporary argument", &format!("{CLASSES}fun main(): i32 {{ var h = Inner(Node(0))\n if (true) {{ set(&rw h, Node(7)) }}\n return h.n.id }}\n"));
    refused("result handed back", &format!("{CLASSES}fun same(n: Node): Node {{ return n }}\nfun main(): i32 {{ var h = Inner(Node(0))\n if (true) {{ h.n = same(Node(7)) }}\n return h.n.id }}\n"));
}

#[test]
fn an_owner_without_an_allocation_of_its_own_is_still_judged() {
    let top = |decls: &str, main: &str| format!("{CLASSES}{decls}\n{main}\n");
    refused("owner from a call", &top("fun mki(): Inner { return Inner(Node(0)) }", "fun main(): i32 {\n var h = mki()\n if (true) { val n = Node(7)\n set(&rw h, move n) }\n return h.n.id }"));
    refused("two levels below", &top("class W { h: Holder }\nfun poke(w: &rw W, n: Node) { w.h.b.n = move n }", "fun main(): i32 {\n var o = Holder(Inner(Node(0)))\n val i = o.b\n if (true) { val n = Node(7)\n var w = W(Holder(i))\n poke(&rw w, move n) }\n return o.b.n.id }"));
    // The refusal has to be of `n`, at the call: other lines of this program are reported too.
    let found = object_lifetime_errors(&top("class W { h: Holder }\nfun poke(w: &rw W, n: Node) { w.h.b.n = move n }", "fun main(): i32 {\n var o = Holder(Inner(Node(0)))\n val i = o.b\n if (true) { val n = Node(7)\n var w = W(Holder(i))\n poke(&rw w, move n) }\n return o.b.n.id }"));
    assert!(found.iter().any(|d| d.message.starts_with("`n` is freed")), "{found:?}");
    // What a holds older than the block is `o`; `n` dies with it.
    let older = |decls: &str, stmts: &str| format!("{CLASSES}class W {{ old: Inner\n  young: Node }}\n{decls}\nfun main(): i32 {{ var h = Holder(Inner(Node(0)))\n val o = h.b\n if (true) {{ val n = Node(7)\n {stmts} }}\n return h.b.n.id }}\n");
    refused("one thing an argument holds into another", &older("fun shuffle(w: W) { w.old.n = w.young }", "val w = W(o, move n)\n shuffle(move w)"));
    refused("a callback writes below an argument", &format!("{CLASSES}class W {{ old: Inner\n  young: Node }}\nfun run(f: (&rw W, Node) -> i32): i32 {{ var h = Holder(Inner(Node(0)))\n val o = h.b\n if (true) {{ val n = Node(7)\n var w = W(o, Node(1))\n val r = f(&rw w, move n) }}\n return h.b.n.id }}\nfun main(): i32 {{ return run({{ w, x -> w.old.n = move x\n 1 }}) }}\n"));
    refused("construct assigned to a variable", &top("", "fun main(): i32 {\n var h = Holder(Inner(Node(0)))\n if (true) { val n = Node(7)\n h = Holder(mk(move n)) }\n return h.b.n.id }"));
    refused("construct assigned in a closure", &top("", "fun main(): i32 {\n var h = Holder(Inner(Node(0)))\n val g = { -> val o = Node(5)\n h = Holder(mk(move o)) }\n g()\n return h.b.n.id }"));
    refused("callback stores into a local owner", &top("fun mki(): Inner { return Inner(Node(0)) }\nfun apply(f: (&rw Inner, Node) -> i32): i32 { var h = mki()\n if (true) { val n = Node(7)\n val a = f(&rw h, move n) }\n return h.n.id }", "fun main(): i32 { return apply({ k, x -> k.n = move x\n 1 }) }"));
    refused("parameter owner in a function with a result", &top("fun f(h: &rw Holder): Inner { val n = Node(7)\n h.b = mk(move n)\n return Inner(Node(0)) }", "fun main(): i32 {\n var h = Holder(Inner(Node(0)))\n if (true) { val z = f(&rw h) }\n return h.b.n.id }"));
}

/// The precision the plan of #578 gives up until #571 / #575; each of these runs today.
#[test]
fn accepted_refusals_until_the_contracts_are_symbolic() {
    let apply = "fun apply(f: (i32) -> Inner, k: i32): Inner { return f(k) }";
    refused("Some of a parameter in a callee", "class Node { id: i32 }\nclass O { o: Node? }\nfun fill(h: &rw O, n: Node) { h.o = Some(move n) }\nfun main(): i32 { var h = O(Some(Node(0)))\n if (true) { val n = Node(7)\n fill(&rw h, move n) }\n return 0 }\n");
    refused("result of an unknown call", &in_block(apply, "h.b = apply({ x -> Inner(Node(x)) }, n.id)"));
    let top = |decls: &str, main: &str| format!("{CLASSES}{decls}\nfun main(): i32 {{ {main} }}\n");
    refused("fields are not told apart", &top("class Pair { a: Node\n  b: Node }", "var h = Inner(Node(0))\n val top = Node(1)\n if (true) { val n = Node(7)\n val w = Pair(move top, move n)\n h.n = w.a }\n return h.n.id"));
    refused("wrapper of a local", &top("fun f(): Inner { val n = Node(7)\n return mk(move n) }", "var h = Holder(Inner(Node(0)))\n if (true) { h.b = f() }\n return h.b.n.id"));
    refused("construct in a val, then returned", &top("fun f(): Holder { val n = Node(7)\n val w = Holder(mk(move n))\n return w }", "return f().b.n.id"));
}

#[test]
fn what_lives_long_enough_or_is_not_held_stays_accepted() {
    accepted("same region", &in_block("", "val x = mk(move n)\n val id = x.n.id"));
    accepted("only a scalar", &in_block("fun count(n: Node): Inner { return Inner(Node(n.id)) }", "h.b = count(n)"));
    accepted("own field beside an older one", &format!("{CLASSES}class W {{ h: Inner\n  own: Node }}\nfun poke(w: &rw W, n: Node) {{ w.own = move n }}\nfun main(): i32 {{ var h = Holder(Inner(Node(0)))\n val o = h.b\n if (true) {{ val n = Node(7)\n var w = W(o, Node(1))\n poke(&rw w, move n) }}\n return h.b.n.id }}\n"));
    accepted("result holding an older one", &in_block("", "val top = Node(1)\n var x = mk(move top)\n set(&rw x, move n)"));
    accepted("reference from an unknown call", "class Node { id: i32 }\nclass C { r: ArenaRef<Node> }\nfun apply(f: () -> ArenaRef<Node>): ArenaRef<Node> { return f() }\nfun main(): i32 { var c = C(None)\n if (true) { val g: () -> ArenaRef<Node> = { -> None }\n c.r = apply(g) }\n return 0 }\n");
    accepted("callback given objects of one region", &format!("{CLASSES}fun run(f: (&rw Holder, Node) -> i32): i32 {{ if (true) {{ var w = Holder(Inner(Node(0)))\n val n = Node(7)\n return f(&rw w, move n) }}\n return 0 }}\nfun main(): i32 {{ return run({{ w, x -> x.id }}) }}\n"));
    accepted("callback cannot write through a read-only borrow", &format!("{CLASSES}fun run(f: (&Holder, Node) -> i32): i32 {{ var h = Holder(Inner(Node(0)))\n val o = h.b\n if (true) {{ var w = Holder(o)\n val n = Node(7)\n return f(&w, move n) }}\n return 0 }}\nfun main(): i32 {{ return run({{ w, x -> x.id }}) }}\n"));
    accepted("shuffle within one region", &format!("{CLASSES}class W {{ old: Inner\n  young: Node }}\nfun shuffle(w: W) {{ w.old.n = w.young }}\nfun main(): i32 {{ if (true) {{ val n = Node(7)\n val w = W(Inner(Node(0)), move n)\n shuffle(move w) }}\n return 0 }}\n"));
    accepted("field below a fresh field", &format!("{CLASSES}fun main(): i32 {{ var h = Holder(Inner(Node(0)))\n h.b = Inner(Node(1))\n h.b.n = Node(7)\n return h.b.n.id }}\n"));
    accepted("local object handed to a callback", &format!("{CLASSES}fun apply(f: (Node) -> i32): i32 {{ val n = Node(7)\n return f(move n) }}\nfun main(): i32 {{ return apply({{ x -> x.id }}) }}\n"));
    accepted("temporary handed to a callback", &format!("{CLASSES}fun apply(f: (Node) -> i32): i32 {{ return f(Node(7)) }}\nfun main(): i32 {{ return apply({{ x -> x.id }}) }}\n"));
    accepted("borrow handed to a callback", &format!("{CLASSES}fun apply(f: (&Node) -> i32): i32 {{ val n = Node(7)\n return f(&n) }}\nfun main(): i32 {{ return apply({{ x -> x.id }}) }}\n"));
    accepted("reference handed to a callback", "class Node { id: i32 }\nfun go(f: (ArenaRef<Node>) -> i32, g: () -> ArenaRef<Node>): i32 { if (true) { val r = g()\n return f(r) }\n return 0 }\nfun main(): i32 { return go({ r -> 1 }, { -> None }) }\n");
    accepted("result that is the argument", &in_block("fun same(i: Inner): Inner { return i }", "var y = Inner(Node(1))\n var x = same(move y)\n set(&rw x, move n)"));
    accepted("keeping callback beside another call of the same function", &format!("{CLASSES}fun set(h: Inner, x: Node) {{ h.n = move x }}\nfun apply(f: (Node) -> i32, n: Node): i32 {{ return f(move n) }}\nfun main(): i32 {{ val keep = Inner(Node(0))\n val g: (Node) -> i32 = move (keep) {{ x -> set(keep, move x)\n 0 }}\n val top = Node(7)\n val a = apply(move g, move top)\n if (true) {{ val m = Node(3)\n val b = apply({{ x -> x.id }}, move m) }}\n return a }}\n"));
    accepted("closure that reads its capture", &in_block("", "val f = { -> Inner(Node(n.id)) }\n h.b = f()"));
    let top = |decls: &str, main: &str| format!("{CLASSES}{decls}\nfun main(): i32 {{ {main} }}\n");
    accepted("owner in the result arena, value of the same block", &top("fun work(): Inner { var r = 0\n if (true) { val m = Node(3)\n var y = mk(Node(1))\n set(&rw y, move m)\n r = y.n.id }\n return Inner(Node(r)) }", "return work().n.id"));
    accepted("construct as the value of a block", &top("", "val b = if (true) { val n = Node(7)\n Holder(mk(move n)) } else { Holder(Inner(Node(0))) }\n return b.b.n.id"));
    accepted("returned construct of a call", &top("fun f(): Holder { val n = Node(7)\n return Holder(mk(move n)) }", "return f().b.n.id"));
    accepted("wrapper used in place", &top("fun f(): Inner { val n = Node(7)\n return mk(move n) }", "val x = f()\n return x.n.id"));
    accepted("returned construct in a loop", &top("fun f(): Holder { var i = 0\n while (i < 3) { if (i == 1) { return Holder(Inner(Node(1))) }\n i = i + 1 }\n return Holder(Inner(Node(0))) }", "return f().b.n.id"));
    accepted("field of a returned var", &top("fun f(): Inner { var x = Inner(Node(0))\n x.n = Node(7)\n return x }", "var h = Holder(Inner(Node(0)))\n if (true) { h.b = f() }\n return h.b.n.id"));
    accepted("reference handed back", "class Node { id: i32 }\nclass C { r: ArenaRef<Node> }\nfun same(r: ArenaRef<Node>): ArenaRef<Node> { return r }\nfun main(): i32 { var c = C(None)\n if (true) { val n = Node(7)\n val a: ArenaRef<Node> = n\n c.r = same(a) }\n return 0 }\n");
}

/// #589: what a closure in a captured variable, a field or a callback holds. `lost_*`, `cb_call` and `move_mv_object` ran
/// clean before and are accepted losses (#573, #575).
#[test]
fn closure_environment_fixtures_are_refused_with_their_diagnostic() {
    let mut files = Vec::new();
    collect(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/closure_env_refused"), &mut files);
    assert!(!files.is_empty());
    for file in files {
        let source = fs::read_to_string(&file).unwrap();
        let header = |n: usize, key| source.lines().nth(n).and_then(|l| l.strip_prefix(key)).unwrap();
        let (wanted, at) = (header(0, "// diag: "), header(1, "// at: "));
        let found: Vec<_> = bork::frontend::check(&source).diagnostics.into_iter().map(|d| (d.span.map_or(0, |s| s.start), d.message)).collect();
        assert!(found.iter().any(|(start, m)| m.contains(wanted) && source[*start..].starts_with(at)), "{}: {found:?}", file.display());
    }
}

/// #573 PR 1: valid closures (including payload `Some`/enum writes skipped by rules 1 and 3) stay accepted.
#[test]
fn closure_environment_controls_stay_accepted() {
    let decls = "class N { id: i32 }\nclass Holder { n: N }\nclass H { cb: () -> i32 }\nclass Q { cb: (() -> i32)? }\nenum E { A(f: () -> i32), Z }\nclass EH { e: E }\nfun idN<T>(o: T?): T? { return o }\n";
    let cases: &[(&str, &str)] = &[
        ("null_fn", "fun put(q: &rw Q, o: N) { q.cb = Some(move (o) { -> o.id }) }\nfun main(): i32 {\n    var q = Q(None)\n    if (true) { val n = N(5)\n        put(&rw q, n) }\n    return if val g = (idN(q.cb)) { g() } else { 0 }\n}"),
        ("null_fld_in", "fun main(): i32 {\n    var q = Q(None)\n    if (true) { val n = N(5)\n        val w = Holder(n)\n        val t: () -> i32 = move (w) { -> w.n.id }\n        q.cb = Some(move (t) { -> t() }) }\n    return if val g = (idN(q.cb)) { g() } else { 0 }\n}"),
        ("null_fld_wr", "fun main(): i32 {\n    var q = Q(None)\n    val g = { -> val n = N(5)\n        val w = Holder(n)\n        val t: () -> i32 = move (w) { -> w.n.id }\n        q.cb = Some(move (t) { -> t() }) }\n    g()\n    return if val f = (idN(q.cb)) { f() } else { 0 }\n}"),
        ("ef_in_t", "fun ide<T>(x: T): T { return x }\nfun main(): i32 {\n    var h = EH(E.Z)\n    if (true) { val n = N(5)\n        val w = Holder(n)\n        val t: () -> i32 = move (w) { -> w.n.id }\n        h.e = E.A(move (t) { -> t() }) }\n    return when (ide(h.e)) { E.A(f) => { f() }\n        E.Z => { 0 } }\n}"),
        ("enum_in_t", "fun ide<T>(x: T): T { return x }\nfun main(): i32 {\n    var e = E.Z\n    if (true) { val n = N(5)\n        val w = Holder(n)\n        val t: () -> i32 = move (w) { -> w.n.id }\n        e = E.A(move (t) { -> t() }) }\n    return when (ide(move e)) { E.A(f) => { f() }\n        E.Z => { 0 } }\n}"),
        ("push_i32", "fun main(): i32 {\n    var v = Vec::<() -> i32>()\n    val k = 5\n    val g = { -> v.push(move (k) { -> k }) }\n    g()\n    val c = v[0]\n    return c()\n}"),
        ("block_push_t_w", "fun main(): i32 {\n    var v = Vec::<() -> i32>()\n    if (true) { val n = N(5)\n        val w = Holder(n)\n        val t: () -> i32 = move (w) { -> w.n.id }\n        v.push(move (t) { -> t() }) }\n    val c = v[0]\n    return c()\n}"),
        ("ret_tt_w", "fun mk(): () -> i32 {\n    val n = N(5)\n    val w = Holder(n)\n    val t: () -> i32 = move (w) { -> w.n.id }\n    return move (t) { -> t() }\n}\nfun main(): i32 { val c = mk()\n    return c() }"),
        ("ret_vec", "fun mk(): Vec<() -> i32> {\n    var v = Vec::<() -> i32>()\n    val n = N(5)\n    val w = Holder(n)\n    v.push(move (w) { -> w.n.id })\n    return v\n}\nfun main(): i32 { val v = mk()\n    val c = v[0]\n    return c() }"),
        ("vec_cap_m2", "fun m1(o: N): () -> i32 { return move (o) { -> o.id } }\nfun m2(o: N): () -> i32 { return m1(o) }\nfun main(): i32 {\n    var v = Vec::<() -> i32>()\n    if (true) { val n = N(5)\n        val t: () -> i32 = m2(n)\n        v.push(move (t) { -> t() }) }\n    val c = v[0]\n    return c()\n}"),
        ("union_ok", "fun main(): i32 {\n    var h = H({ -> 1 })\n    val p: (&rw H, N) -> i32 = { q, o -> q.cb = move (o) { -> o.id }\n        0 }\n    val rd: (&rw H, N) -> i32 = { q, o -> o.id }\n    val top = N(5)\n    val u = p(&rw h, top)\n    if (true) { val n = N(6)\n        val x = rd(&rw h, n) }\n    return h.cb()\n}"),
        ("sig2_ok", "fun main(): i32 {\n    val top = N(5)\n    var h = H({ -> 1 })\n    val a: (N) -> H = { o -> H(move (o) { -> o.id }) }\n    val b: (N) -> H = { o -> H({ -> 7 }) }\n    val x = a(top)\n    h.cb = x.cb\n    if (true) { val n = N(6)\n        var y = b(n)\n        val z = y.cb() }\n    return h.cb()\n}"),
        ("vb_pop", "fun main(): i32 {\n    var h = H({ -> 1 })\n    if (true) { val k = 5\n        var u = Vec::<() -> i32>()\n        u.push(move (k) { -> k })\n        val c = u.pop()\n        h.cb = if val f = (idN(c)) { f } else { { -> 1 } } }\n    return h.cb()\n}"),
        ("fn_vec_o_top", "fun put(v: &rw Vec<() -> i32>, o: N) { v.push(move (o) { -> o.id }) }\nfun main(): i32 {\n    var v = Vec::<() -> i32>()\n    val o = N(5)\n    put(&rw v, move o)\n    val c = v[0]\n    return c()\n}"),
        ("wr_fld_t_top", "fun main(): i32 {\n    var h = H({ -> 1 })\n    val k = 5\n    val t: () -> i32 = move (k) { -> k }\n    val g = { -> h.cb = move (t) { -> t() } }\n    g()\n    return h.cb()\n}"),
    ];
    for (name, body) in cases {
        accepted(name, &format!("{decls}{body}\n"));
    }
}
