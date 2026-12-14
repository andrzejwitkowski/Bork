//! Source fixtures of the executable-gate precision cases (#440), shared by the gate test crates.

// `H` has no `Buf` field on purpose: passing a buffer-holding object to a call is a `buf_leaves` leak, which would reject
// the wrappers before the all-return ownership check these fixtures target.
fn buf_program(extra_funs: &str, body: &str) -> String {
    format!(
        "class H {{\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {{\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }}\n}}\n\
class S {{\n    buf: Buf<i32>\n    n: i32\n}}\n{extra_funs}fun main(): i32 {{\n    unsafe {{\n        val h = H(0)\n{body}\n        return 0\n    }}\n}}\n"
    )
}

/// `wrap` returns the buffer `H.fresh` allocated in `h`'s arena.
pub fn case3_wrapper() -> String {
    buf_program("unsafe fun wrap(h: H): Buf<i32> {\n    return h.fresh(2)\n}\n", "        val s = S(wrap(h), 0)")
}

/// `even`/`odd` call each other; both bottom out in `h.fresh`.
pub fn case3_mutual_recursion() -> String {
    let funs = "unsafe fun even(h: H, n: i32): Buf<i32> {\n    if (n > 0) { return odd(h, n - 1) }\n    return h.fresh(2)\n}\n\
unsafe fun odd(h: H, n: i32): Buf<i32> {\n    if (n > 0) { return even(h, n - 1) }\n    return h.fresh(3)\n}\n";
    buf_program(funs, "        val s = S(even(h, 2), 0)")
}

/// One return is `h`'s fresh buffer, the other a buffer of unknown owner.
pub fn case3_mixed_returns() -> String {
    let funs = "unsafe fun maybe(h: H, n: i32): Buf<i32> {\n    if (n > 0) { return h.fresh(2) }\n    return bufEmpty::<i32>()\n}\n";
    buf_program(funs, "        val s = S(maybe(h, 1), 0)")
}

/// Both returns are proven, but owned by different parameter arenas.
pub fn case3_conflicting_owners() -> String {
    let funs = "unsafe fun pick(a: H, b: H, flag: bool): Buf<i32> {\n    if (flag) { return a.fresh(1) }\n    return b.fresh(2)\n}\n";
    buf_program(funs, "        val k = H(0)\n        val s = S(pick(h, k, true), 0)")
}
