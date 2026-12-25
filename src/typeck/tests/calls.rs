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

/// The kind of the closure bound to `c`.
fn kind_of(src: &str) -> ClosureKind {
    use crate::hir::{HirExprKind, HirStmt};
    let hir = hir_of(src);
    let mut kinds = hir.functions.iter().flat_map(|f| &f.body.stmts).filter_map(|s| match s {
        HirStmt::VarDecl { name, value, .. } if name == "c" => match value.kind {
            HirExprKind::Closure { kind, .. } => Some(kind),
            _ => None,
        },
        _ => None,
    });
    let kind = kinds.next().unwrap_or_else(|| panic!("no closure `c` in {src}"));
    assert!(kinds.next().is_none());
    kind
}

/// A closure that calls a closure held by a field writes the object, unless that one is an `Fn`, however the field is written. An `FnOnce` in a field makes it no `FnOnce`: that
/// would give it copies of its captures.
#[test]
fn a_call_of_a_field_writes_the_object_unless_the_field_is_an_fn() {
    use ClosureKind::{Fn, FnMut};
    for (field, kind) in [("f", Fn), ("m", FnMut), ("o", FnMut)] {
        for call in [format!("{field}(1)"), format!("this.{field}(1)")] {
            assert_eq!(kind_of(&HEAD.replace("BODY", &call)), kind, "{call}");
            assert_eq!(kind_of(&HEAD.replace("BODY", &format!("g({call})"))), kind, "{call} as an argument");
            assert_eq!(kind_of(&HEAD.replace("BODY", &format!("if (n > 0) {{ {call} }} else {{ 0 }}"))), kind, "{call} in a branch");
        }
        // Through any path of fields, and of an object the closure captures.
        let outer = format!("{}class H {{ k: K }}\nfun other(h: H, k: K) {{\n    val d = {{ -> h.k.{field}(1) }}\n    val e = {{ -> k.{field}(1) }}\n}}", HEAD.replace("val c = { -> BODY }", ""));
        for (name, other) in [("d", "e"), ("e", "d")] {
            assert_eq!(kind_of(&outer.replace(&format!("val {name} ="), "val c =").replace(&format!("val {other} ="), "val x =")), kind, "{field} of {name}");
        }
    }
    // The function of the top level with the name of a field, a number of the same object, and an object the closure makes itself.
    let top = |body: &str| format!("{}fun other(k: K) {{\n    val c = {{ -> {body} }}\n}}", HEAD.replace("val c = { -> BODY }", ""));
    assert_eq!(kind_of(&top("m(1) + o(1) + k.n")), Fn);
    assert_eq!(kind_of(&top("\n        val own = K({ x -> x }, { x -> x }, { x -> x }, 1)\n        own.m(1) + own.o(1)\n    ")), Fn);
}

/// The type of the field may be a type parameter's, known where the object is made, and still an inference variable's while the closure is checked.
#[test]
fn a_call_of_a_generic_field_goes_by_what_it_holds() {
    let src = |stored: &str| format!("class K<G> {{ on: G }}\nfun main() {{\n    var n = 1\n    val k = K({stored})\n    val c = {{ -> k.on(2) }}\n    val y: i32 = c()\n}}");
    assert_eq!(kind_of(&src("move (n) { x -> x + n }")), ClosureKind::Fn);
    assert_eq!(kind_of(&src("move (n) { x ->\n        n = n + x\n        n\n    }")), ClosureKind::FnMut);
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
