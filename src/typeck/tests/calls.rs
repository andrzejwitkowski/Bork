//! Calls of a local binding or a field (#551): what is called, what is said when that cannot be known, and what the call asks of the closure around it.

use super::*;
use crate::ty::ClosureKind;

/// #551: the HIR says whether a call has a function or a value for its target, and it says it of the target, not of the name.
#[test]
fn the_callee_of_a_call_says_what_is_called() {
    use crate::hir::{HirExprKind, HirProgram};
    let callees = |src: &str| {
        let HirProgram { functions, .. } = &mut hir_of(src);
        let mut found = Vec::new();
        for function in functions.iter_mut().filter(|f| ["go", "K.go"].contains(&f.name.as_str())) {
            crate::hir::rewrite(&mut function.body, &mut |ty| ty, &mut |e| {
                if let HirExprKind::Call { callee, .. } = &e.kind {
                    found.push(callee.direct_callee().map(String::from));
                }
            });
        }
        found
    };
    let f = "fun f(n: i32): i32 { return n }\n";
    assert_eq!(callees(&format!("{f}fun go(): i32 {{ return f(1) }}")), [Some("f".to_string())]);
    assert_eq!(callees(&format!("{f}fun go(f: (i32) -> i32): i32 {{ return f(1) }}")), [None]);
    assert_eq!(callees(&format!("{f}class K {{\n    f: (i32) -> i32\n    fun go(): i32 {{ return f(1) }}\n}}")), [None]);
    assert_eq!(callees(&format!("{f}class K {{\n    x: i32\n    fun f(n: i32): i32 {{ return n }}\n    fun go(): i32 {{ return f(1) }}\n}}")), [Some("K.f".to_string())]);
    assert_eq!(callees("fun go(vecNew: () -> i32): i32 {\n    val v = Vec::<i32>()\n    return vecNew()\n}"), [Some("vecNew".to_string()), None]);
    assert_eq!(callees("fun go(println: (i32) -> i32): i32 { return println(1) }"), [None]);
}

const HEAD: &str = "class K {\n    f: (i32) -> i32\n    m: FnMut(i32) -> i32\n    o: FnOnce(i32) -> i32\n    n: i32\n    fun go() {\n        val c = { -> BODY }\n    }\n}\nfun g(x: i32): i32 { return x }\nfun m(x: i32): i32 { return x }\nfun o(x: i32): i32 { return x }\n";

/// The kind of the closure bound to `c`, which its type has, and the strongest capture mode across its captures.
fn kinds_of(src: &str) -> (ClosureKind, ClosureKind) {
    use crate::hir::{CaptureMode, HirExprKind, HirStmt};
    let (hir, tcx) = checked_of(src);
    let mut kinds = hir.functions.iter().flat_map(|f| &f.body.stmts).filter_map(|s| match s {
        HirStmt::VarDecl { name, value, .. } if name == "c" => match &value.kind {
            HirExprKind::Closure { captures, .. } => {
                let cap_kind = if captures.iter().any(|c| c.mode == CaptureMode::InPlace) {
                    ClosureKind::FnOnce
                } else if captures.iter().any(|c| c.mode == CaptureMode::ByAddress) {
                    ClosureKind::FnMut
                } else {
                    ClosureKind::Fn
                };
                Some((tcx.closure_kind(value.ty).unwrap(), cap_kind))
            }
            _ => None,
        },
        _ => None,
    });
    let found = kinds.next().unwrap_or_else(|| panic!("no closure `c` in {src}"));
    assert!(kinds.next().is_none());
    found
}

/// A closure that calls a closure held by a field is at least as strong as that one (RFC 0007 section 3.2), however the field is written. An `FnOnce` cannot be called there at all
/// (`an_fnonce_field_is_refused_however_it_is_written`).
#[test]
fn a_call_of_a_field_makes_the_closure_as_strong_as_the_field() {
    use ClosureKind::{Fn, FnMut};
    let head = |body: &str| HEAD.replace("BODY", body);
    let without = HEAD.replace("val c = { -> BODY }", "");
    for (field, kinds) in [("f", (Fn, Fn)), ("m", (FnMut, FnMut))] {
        let written = format!("this.{field}(1)");
        for body in [written.clone(), format!("g({written})"), format!("if (n > 0) {{ {written} }} else {{ 0 }}")] {
            assert_eq!(kinds_of(&head(&body)), kinds, "{body}");
        }
        assert_eq!(kinds_of(&head(&format!("{field}(1)"))), kinds, "{field}, bare");
        // Through a path of fields, of an object the closure captures, and through the name of another closure.
        let other = |body: &str| format!("{without}class H {{ k: K }}\nfun other(h: H, k: K) {{\n    {body}\n}}");
        assert_eq!(kinds_of(&other(&format!("val c = {{ -> h.k.{field}(1) }}"))), kinds, "h.k.{field}");
        assert_eq!(kinds_of(&other(&format!("val c = {{ -> k.{field}(1) }}"))), kinds, "k.{field}");
        assert_eq!(kinds_of(&other(&format!("val d = {{ -> k.{field}(1) }}\n    val c = {{ -> d() }}"))), kinds, "k.{field}, through a name");
        // With a write beside it the captures are taken by address, whatever the field holds.
        assert_eq!(kinds_of(&other(&format!("var w = 0\n    val c = {{ ->\n        w = w + 1\n        k.{field}(1)\n    }}"))), (kinds.0.max(FnMut), FnMut), "a write beside k.{field}");
    }
    // The function of the top level with the name of a field, a number of the same object, and an object the closure makes itself.
    let top = |body: &str| format!("{without}fun other(k: K) {{\n    val c = {{ -> {body} }}\n}}");
    assert_eq!(kinds_of(&top("m(1) + o(1) + k.n")), (Fn, Fn));
    assert_eq!(kinds_of(&top("\n        val own = K({ x -> x }, { x -> x }, { x -> x }, 1)\n        own.m(1) + own.f(1)\n    ")), (Fn, Fn));
}

/// `o(1)` and `this.o(1)` are one call with one rule, wherever the object comes from (#555, D-M4-1).
#[test]
fn an_fnonce_field_is_refused_however_it_is_written() {
    let without = HEAD.replace("val c = { -> BODY }", "");
    let other = |body: &str| format!("{without}class H {{ k: K }}\nfun other(h: H, k: K) {{\n    {body}\n}}");
    let own = "val own = K({ x -> x }, { x -> x }, { x -> x }, 1)\n    val y = own.o(1)";
    for src in [HEAD.replace("BODY", "this.o(1)"), HEAD.replace("BODY", "o(1)"), HEAD.replace("BODY", "g(o(1))"), other("val y = k.o(1)"), other("val y = h.k.o(1)"), other("val c = { -> k.o(1) }"), other(own)] {
        let said = diags_of(&src);
        assert!(said.len() == 1 && said[0].message.starts_with("cannot take an `FnOnce` out of field `o`"), "{src}: {said:?}");
    }
}

/// The type of the field may be a type parameter's, known where the object is made, and still an inference variable's while the closure is checked.
#[test]
fn a_call_of_a_generic_field_goes_by_what_it_holds() {
    let src = |stored: &str| format!("class K<G> {{ on: G }}\nfun main() {{\n    var n = 1\n    val k = K({stored})\n    val c = {{ -> k.on(2) }}\n    val y: i32 = c()\n}}");
    assert_eq!(kinds_of(&src("move (n) { x -> x + n }")).0, ClosureKind::Fn);
    assert_eq!(kinds_of(&src("move (n) { x ->\n        n = n + x\n        n\n    }")).0, ClosureKind::FnMut);
}

/// D-M4-2 of #555: a write through a `Ref` that the closure opens itself writes no capture, so the closure stays an `Fn`; so does the call of an `FnMut` behind it. What the closure
/// reaches without a `Ref`, or through a view that was opened outside, is written like any capture.
#[test]
fn a_call_through_a_reference_is_a_write_through_a_reference() {
    use ClosureKind::{Fn, FnMut};
    let src = |before: &str, body: &str| {
        format!(
            "class Q {{\n    on: FnMut(i32) -> i32\n    n: i32\n}}\nfun other(f: FnMut(i32) -> i32, k: Q, r: Ref<Q>, a: ArenaRef<Q>) {{\n    {before}\n    val c = {{ -> {body} }}\n}}"
        )
    };
    let opened = |value: &str| format!("if val x = {value} {{ x.on(1) }} else {{ 0 }}");
    for (before, body, kind) in [
        ("", opened("r"), Fn),
        ("", opened("a"), Fn),
        ("", "if val x = r {\n        x.n = x.n + 1\n        x.n\n    } else { 0 }".into(), Fn),
        ("val s = r", opened("s"), Fn),
        // The call through the reference adds nothing; the write beside it does.
        ("var w = 0", format!("\n        w = w + 1\n        {}\n    ", opened("r")), FnMut),
        ("", "f(1)".into(), FnMut),
        ("", "\n        val g = f\n        g(1)\n    ".into(), ClosureKind::FnOnce),
        ("", "k.on(1)".into(), FnMut),
        ("", "\n        k.n = 2\n        k.n\n    ".into(), FnMut),
        ("val j = k", "j.on(1)".into(), FnMut),
    ] {
        assert_eq!(kinds_of(&src(before, &body)).0, kind, "{before} {body}");
    }
    // Reading the field out is no call: it would give the closure a second owner.
    for body in ["if val x = r {\n        val g = x.on\n        g(1)\n    } else { 0 }", "\n        val g = k.on\n        g(1)\n    "] {
        assert!(said(&src("", body)).iter().any(|m| m.contains("cannot take an `FnMut` out of field `on`")), "{body}: {:?}", said(&src("", body)));
    }
    // A view that is opened outside is a capture, for a write and for a call.
    for body in ["x.on(1)", "\n            x.n = 2\n            x.n\n        "] {
        let src = format!("class Q {{\n    on: FnMut(i32) -> i32\n    n: i32\n}}\nfun fn2<F: Fn() -> i32>(h: F): i32 {{ return h() }}\nfun other(r: Ref<Q>): i32 {{\n    return if val x = r {{ fn2({{ -> {body} }}) }} else {{ 0 }}\n}}");
        assert!(said(&src).iter().any(|m| m.contains("the closure is `FnMut`")), "{src}: {:?}", said(&src));
    }
}

fn said(src: &str) -> Vec<String> {
    diags_of(src).into_iter().map(|d| d.message).collect()
}

const UNKNOWN: &str = "fun hold<T>(x: T): i32 { return 0 }\nfun same<T>(x: T): T { return x }\nfun two<T>(a: T, b: T): i32 { return 0 }\nfun main(): i32 {\n    val s = \"a\"\n    return hold({ PARAMS -> BODY })\n}\n";

/// Every binding of unknown type that is called is reported, once, and nothing else that is wrong goes missing for it.
#[test]
fn an_unknown_type_is_reported_once_for_a_binding_and_hides_nothing() {
    let cannot_call = |name: &str| format!("cannot call `{name}`: its type is not known here; annotate the binding with a function type");
    let cannot_infer = |name: &str| format!("cannot infer the type of closure parameter `{name}`; annotate the binding with a function type");
    let of = |params: &str, body: &str| said(&UNKNOWN.replace("PARAMS", params).replace("BODY", body));

    assert_eq!(of("p", "p(1)"), [cannot_call("p")]);
    assert_eq!(of("p", "p(1) + p(2) + p(3)"), [cannot_call("p")], "one binding, called more than once");
    assert_eq!(of("p, q", "p(1) + q(1)"), [cannot_call("p"), cannot_call("q")], "two bindings");
    assert_eq!(of("p, q", "p(1)"), [cannot_call("p"), cannot_infer("q")], "a parameter that is not called");
    // Known only afterwards, both by the same type: the calls were wrong all the same.
    let later = "\n        val a = p(1) + q(1)\n        val g: (i32) -> i32 = p\n        val h: (i32) -> i32 = q\n        a\n    ";
    assert_eq!(of("p, q", later), [cannot_call("p"), cannot_call("q")]);
    // Two variables that become one after the report: whichever stands for both, the one open type has been reported.
    for unified in ["two(p, q)", "two(q, p)"] {
        assert_eq!(of("p, q", &format!("\n        val a = p(1)\n        {unified}\n    ")), [cannot_call("p")], "{unified}");
        assert_eq!(of("q, p", &format!("\n        val a = p(1)\n        {unified}\n    ")), [cannot_call("p")], "{unified}, declared the other way round");
        assert_eq!(of("p, q", &format!("\n        val a = {unified}\n        p(1)\n    ")), [cannot_call("p")], "{unified} before the call");
    }
    // `same` has the open type for its `T`. That it becomes a borrow later is another mistake, and is found although the type was reported before.
    let borrow = of("p", "\n        val a = same(p)\n        val b = p(1)\n        two(p, &s)\n    ");
    assert_eq!(borrow[0], cannot_call("p"));
    assert!(borrow.iter().any(|m| m.contains("`same`") && m.contains("borrow")), "{borrow:?}");
    // The arguments are checked as ever.
    assert_eq!(of("p", "p(nope)"), [cannot_call("p"), "unknown binding `nope`".to_string()]);
}

/// The report costs the same for each binding, however many types are open: work counted, not time.
#[test]
fn reporting_unknown_types_takes_linear_work() {
    use crate::infer::RESOLVED;
    let lookups = |n: usize, call: &str| {
        let body: String = (0..n).map(|_| format!("    hold({{ p -> {call} }})\n")).collect();
        let program = crate::parse(&format!("fun hold<T>(x: T): i32 {{ return 0 }}\nfun main(): i32 {{\n{body}    return 0\n}}")).unwrap();
        RESOLVED.set(0);
        let diagnostics = crate::typeck::check_with_members(&program).diagnostics.len();
        assert_eq!(diagnostics, n, "{call}, {n}");
        RESOLVED.get()
    };
    for n in [100, 1000, 10_000] {
        let (unknown, no_call) = (lookups(n, "p(1)"), lookups(n, "1"));
        eprintln!("{n}: {unknown} lookups with a call of each parameter, {no_call} without");
        assert!(unknown <= no_call + 10 * n, "{n}: {unknown} lookups, {no_call} without the calls");
        assert!(lookups(n / 10, "p(1) + p(2) + p(3)") <= 60 * n / 10, "{n}: more calls of one parameter");
    }
}
