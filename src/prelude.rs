//! The prelude (#54): `Option` and `Result` are ordinary generic enums written in Bork, and the
//! explicit conversions between them and `T?` / `ArenaRef<T>` are ordinary generic functions. Nothing
//! converts implicitly.
//!
//! A chunk may also declare traits and impls (#273).
//!
//! `Option` is always added, because `T?` is `Option<T>`. Every other chunk is added only when the
//! program mentions one of its names, and a chunk is skipped when the program defines that name
//! itself (a program with its own `Option` cannot use `T?`). Prelude items are numbered after the user's and kept out
//! of the span index, because their spans point into prelude text, not into the user's file.

use crate::ast::Program;

struct Chunk {
    path: &'static str,
    /// Names that pull the chunk in, and that a user definition of the same name suppresses.
    names: &'static [&'static str],
    /// Chunks whose names this one uses.
    needs: &'static [usize],
    source: &'static str,
}

const OPTION: usize = 0;
const ITERATOR: usize = 3;
const VEC: usize = 4;
const FN: usize = 5;
const BUF: usize = 7;
const SEGBUF: usize = 9;
/// Chunks from here on are always added: `==` and `<` on objects resolve `Eq` / `Ord` without the
/// program naming them. Each trait is its own chunk, so a program's own `Display` leaves `Eq` alone.
const ALWAYS_FROM: usize = 11;

const CHUNKS: [Chunk; 15] = [
    Chunk { path: "<bork-prelude>/option.bork", names: &["Option"], needs: &[], source: include_str!("prelude/option.bork") },
    Chunk { path: "<bork-prelude>/result.bork", names: &["Result"], needs: &[], source: include_str!("prelude/result.bork") },
    Chunk { path: "<bork-prelude>/option_conv.bork", names: &["optionFromRef", "optionToRef"], needs: &[OPTION], source: include_str!("prelude/option_conv.bork") },
    Chunk { path: "<bork-prelude>/iterator.bork", names: &["Iterator"], needs: &[OPTION], source: include_str!("prelude/iterator.bork") },
    Chunk { path: "<bork-prelude>/vec.bork", names: &["Vec", "vecNew", "vecWithCapacity"], needs: &[BUF], source: include_str!("prelude/vec.bork") },
    // `F: Fn(A) -> R` bounds (RFC 0007); the solver gives closures and functions their impls.
    Chunk { path: "<bork-prelude>/fn.bork", names: &["Fn", "FnMut", "FnOnce"], needs: &[], source: include_str!("prelude/fn.bork") },
    Chunk { path: "<bork-prelude>/iter.bork", names: &["VecIter", "iter", "IntoIter", "intoIter", "Map", "map", "Filter", "filter", "fold"], needs: &[OPTION, ITERATOR, VEC, FN], source: include_str!("prelude/iter.bork") },
    // `Buf<T>` and `Arena` (#285): the opaque types of the unsafe-only buffer primitives.
    Chunk { path: "<bork-prelude>/buf.bork", names: &["Buf", "Arena"], needs: &[], source: include_str!("prelude/buf.bork") },
    // Internal `Stack<T>` (#285 step 1) on `Buf<T>`.
    Chunk { path: "<bork-prelude>/stack.bork", names: &["Stack", "newStack"], needs: &[BUF], source: include_str!("prelude/stack.bork") },
    // `SegBuf<T>` (#364) is its own chunk, so a user `SegBuf` does not turn `Buf` (and `Vec`) off.
    Chunk { path: "<bork-prelude>/segbuf.bork", names: &["SegBuf"], needs: &[], source: include_str!("prelude/segbuf.bork") },
    // `SegVec<T>` (#364): the explicit segmented vector on `SegBuf<T>`.
    Chunk { path: "<bork-prelude>/segvec.bork", names: &["SegVec", "segVecNew", "segVecWithCapacity"], needs: &[BUF, SEGBUF], source: include_str!("prelude/segvec.bork") },
    // Always added (index >= ALWAYS_FROM): a literal `a..b` has the type `Range<i32>` without naming it.
    Chunk { path: "<bork-prelude>/range.bork", names: &["Range"], needs: &[], source: include_str!("prelude/range.bork") },
    Chunk { path: "<bork-prelude>/eq.bork", names: &["Eq"], needs: &[], source: include_str!("prelude/eq.bork") },
    Chunk { path: "<bork-prelude>/ord.bork", names: &["Ord"], needs: &[], source: include_str!("prelude/ord.bork") },
    Chunk { path: "<bork-prelude>/display.bork", names: &["Display"], needs: &[], source: include_str!("prelude/display.bork") },
];

pub(crate) fn source_file(name: &str) -> Option<&'static str> {
    CHUNKS.iter().find(|c| c.names.contains(&name)).map(|c| c.path)
}

/// Every name of the chunk that `name` belongs to (a user definition of any of them turns the chunk off).
pub(crate) fn chunk_names(name: &str) -> Option<&'static [&'static str]> {
    CHUNKS.iter().find(|c| c.names.contains(&name)).map(|c| c.names)
}

pub(crate) fn source_text(path: &str) -> &'static str {
    CHUNKS.iter().find(|c| c.path == path).expect("prelude source file").source
}

fn defines(program: &Program, name: &str) -> bool {
    program.classes.iter().any(|c| c.name == name)
        || program.enums.iter().any(|e| e.name.name == name)
        || program.functions.iter().any(|f| f.name == name)
        || program.constants.iter().any(|c| c.name.name == name)
        || program.traits.iter().any(|t| t.name.name == name)
}

/// `source` with comments and string literals blanked out, so only code can name a prelude item.
fn code_only(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => {
                while chars.peek().is_some_and(|&n| n != '\n') {
                    chars.next();
                }
            }
            '"' => {
                while let Some(n) = chars.next() {
                    match n {
                        '\\' => {
                            chars.next();
                        }
                        '"' => break,
                        _ => {}
                    }
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

fn mentions(code: &str, name: &str) -> bool {
    code.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|word| word == name)
}

/// Appends the prelude chunks `source` uses to `program`, after the user's items. `next_id` is the
/// first free `AstId`.
pub fn add_prelude(program: &mut Program, source: &str, next_id: u32) {
    let code = code_only(source);
    let shadowed = |chunk: &Chunk| chunk.names.iter().any(|name| defines(program, name));
    // A chunk is blocked when the user defines one of its names, or a chunk it builds on is blocked (`iter` -> `Vec` -> `Buf`).
    let mut blocked: [bool; CHUNKS.len()] = std::array::from_fn(|index| shadowed(&CHUNKS[index]));
    loop {
        let before = blocked;
        for (index, chunk) in CHUNKS.iter().enumerate() {
            blocked[index] |= chunk.needs.iter().any(|&need| blocked[need]);
        }
        if blocked == before {
            break;
        }
    }
    let mut wanted = [false; CHUNKS.len()];
    for (index, chunk) in CHUNKS.iter().enumerate() {
        // A chunk is skipped when the user defines its names, or one it builds on: the user's
        // `Option` has its own shape, so the conversions written for the prelude's cannot work.
        let blocked = blocked[index];
        wanted[index] = !blocked && (index == OPTION || index >= ALWAYS_FROM || chunk.names.iter().any(|name| mentions(&code, name)));
    }
    // Transitive: `iter` needs `Vec`, which needs `Buf`.
    loop {
        let before = wanted;
        for (index, chunk) in CHUNKS.iter().enumerate() {
            if wanted[index] {
                chunk.needs.iter().filter(|&&need| !blocked[need]).for_each(|&need| wanted[need] = true);
            }
        }
        if wanted == before {
            break;
        }
    }
    let mut extra = Program { constants: Vec::new(), classes: Vec::new(), enums: Vec::new(), functions: Vec::new(), traits: Vec::new(), impls: Vec::new() };
    for (index, chunk) in CHUNKS.iter().enumerate().filter(|(index, _)| wanted[*index]) {
        let parsed = crate::parse_unnumbered(chunk.source)
            .unwrap_or_else(|err| panic!("prelude chunk {index} does not parse: {err:?}"));
        extra.constants.extend(parsed.constants);
        extra.classes.extend(parsed.classes);
        extra.enums.extend(parsed.enums);
        extra.functions.extend(parsed.functions);
        extra.traits.extend(parsed.traits.into_iter().map(|mut t| {
            t.prelude = true;
            t
        }));
        extra.impls.extend(parsed.impls);
    }
    extra.mark_prelude();
    crate::ast_number::number_nodes_from(&mut extra, next_id);
    program.constants.extend(extra.constants);
    program.classes.extend(extra.classes);
    program.enums.extend(extra.enums);
    program.functions.extend(extra.functions);
    program.traits.extend(extra.traits);
    program.impls.extend(extra.impls);
}

#[cfg(test)]
mod tests {
    use crate::frontend::check;

    fn enum_names(source: &str) -> Vec<String> {
        let result = check(source);
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        result.hir.expect("clean").enums.into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn option_is_always_present_because_t_question_is_option_and_result_only_when_named() {
        let result = check("fun main() {\n    val x: i32? = None\n}\n");
        assert!(result.is_ok(), "{:?}", result.diagnostics);
        assert_eq!(result.hir.unwrap().enums.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Option"]);
        assert_eq!(enum_names("fun main() {}\n"), ["Option"]);
    }

    #[test]
    fn each_chunk_checks_clean_on_its_own() {
        assert_eq!(enum_names("fun f(o: Option<i32>) {}\nfun main() {}\n"), ["Option"]);
        assert_eq!(enum_names("fun f(r: Result<i32, String>) {}\nfun main() {}\n"), ["Option", "Result"]);
        let conv = "class Node {\n    v: i32\n}\nfun main() {\n    val n = Node(1)\n    val r: ArenaRef<Node> = n\n    val o = optionFromRef::<Node>(r)\n}\n";
        assert_eq!(enum_names(conv), ["Option"]);
        let iter = "class C {\n    n: i32\n}\nimpl Iterator for C {\n    type Item = i32\n    fun next(): i32? { return None }\n}\nfun main() {}\n";
        assert_eq!(enum_names(iter), ["Option"]);
    }

    #[test]
    fn a_conversion_pulls_in_the_enum_it_returns() {
        let names = enum_names("class N {\n    v: i32\n}\nfun main() {\n    val n = N(1)\n    val r: ArenaRef<N> = n\n    val o = optionFromRef::<N>(r)\n}\n");
        assert_eq!(names, ["Option"]);
    }

    #[test]
    fn a_user_definition_wins_and_the_prelude_is_not_added() {
        assert_eq!(enum_names("enum Option {\n    A,\n    B,\n}\nfun main() {\n    val o = Option.A\n}\n"), ["Option"]);
        let result = check("class Result {\n    v: i32\n}\nfun main() {\n    val r = Result(1)\n}\n");
        assert!(result.is_ok(), "{:?}", result.diagnostics);
        assert_eq!(result.hir.unwrap().enums.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Option"]);
    }

    #[test]
    fn names_in_comments_and_strings_do_not_load_the_conversions() {
        let source = "// optionFromRef and Result are only mentioned here\nfun main() {\n    println(\"Result optionFromRef\")\n}\n";
        assert_eq!(enum_names(source), ["Option"]);
        let result = check(source);
        assert!(result.hir.unwrap().functions.iter().all(|f| !f.name.starts_with("option")));
    }

    #[test]
    fn a_user_option_also_blocks_the_conversions_built_on_the_prelude_one() {
        let source = "enum Option {\n    A,\n}\n// optionFromRef is only a word in this comment\nfun main() {\n    val o = Option.A\n}\n";
        assert_eq!(enum_names(source), ["Option"]);
        let code = "enum Option {\n    A,\n}\nclass Node {\n    v: i32\n}\nfun main() {\n    val n = Node(1)\n    val r: ArenaRef<Node> = n\n    val o = optionFromRef::<Node>(r)\n}\n";
        let result = check(code);
        assert!(!result.is_ok(), "the prelude conversion must not be spliced onto a user `Option`");
    }

    #[test]
    fn prelude_items_stay_out_of_the_span_index() {
        let source = "fun f(o: Option<i32>) {}\nfun main() {}\n";
        let result = check(source);
        assert!(result.is_ok());
        assert!(result.node_index.iter().all(|(span, _)| span.end <= source.len()));
        let ids: std::collections::HashSet<_> = result.node_index.iter().map(|(_, id)| *id).collect();
        assert_eq!(ids.len(), result.node_index.len());
    }

    #[test]
    fn some_and_none_are_variants_where_an_option_is_expected_and_unchanged_for_nullables() {
        let ok = "fun f(n: i32): Option<i32> {\n    if (n > 0) {\n        return Some(n)\n    }\n    return None\n}\nfun g(): i32? {\n    return Some(1)\n}\nfun main() {}\n";
        assert_eq!(enum_names(ok), ["Option"]);
    }

    #[test]
    fn a_user_trait_named_fn_gets_no_callable_identity() {
        let messages = |code: &str| check(code).diagnostics.into_iter().map(|d| d.message).collect::<Vec<_>>();
        // A closure must not satisfy a user `Fn`, even when its shape matches the bound.
        let matching = messages("trait Fn<A> {}\nfun run<F: Fn(i32) -> i32>(f: F) {}\nfun main() {\n    run({ x -> x })\n}\n");
        assert!(matching.iter().any(|m| m.contains("is not satisfied")), "{matching:?}");
        // And it is reported as a missing impl, not as a signature mismatch.
        let zero_arg = messages("trait Fn {}\nfun run<F: Fn>(f: F) {}\nfun main() {\n    run({ -> 1 })\n}\n");
        assert_eq!(zero_arg.len(), 1, "{zero_arg:?}");
        assert!(zero_arg[0].contains("only classes and enums implement traits"), "{zero_arg:?}");
    }

    #[test]
    fn stack_comes_only_when_named() {
        let classes = |code: &str| {
            let result = check(code);
            assert!(result.is_ok(), "{:?}", result.diagnostics);
            result.hir.unwrap().classes.into_iter().map(|c| c.name).collect::<Vec<_>>()
        };
        let none = classes("fun main() {}\n");
        assert!(!none.iter().any(|c| c.starts_with("Stack")), "{none:?}");
        assert!(!none.iter().any(|c| c == "Buf" || c == "Arena"), "{none:?}");
        let named = classes("fun main(): i32 {\n    val s: Stack<i32> = newStack()\n    return s.len()\n}\n");
        assert!(named.iter().any(|n| n == "Stack"), "{named:?}");
    }

    #[test]
    fn a_chunk_pulls_in_the_dependencies_of_its_dependencies() {
        // `iter` -> `Vec` -> `Buf`: naming only `iter` must still load `Buf`.
        let result = check("fun main(): i32 {\n    val iter = 1\n    return iter\n}\n");
        assert!(result.is_ok(), "{:?}", result.diagnostics);
    }

    #[test]
    fn a_user_buf_class_blocks_vec_and_what_builds_on_it() {
        // `iter` -> `Vec` -> `Buf`: the user's `Buf` must not get a second, prelude `Buf` next to it.
        let result = check("class Buf {\n    x: i32\n}\nfun main(): i32 {\n    val iter = 1\n    return iter\n}\n");
        assert!(result.is_ok(), "{:?}", result.diagnostics);
    }

    #[test]
    fn vec_comes_only_when_named() {
        let classes = |code: &str| {
            let result = check(code);
            assert!(result.is_ok(), "{:?}", result.diagnostics);
            result.hir.unwrap().classes.into_iter().map(|c| c.name).collect::<Vec<_>>()
        };
        let none = classes("fun main() {}\n");
        assert!(!none.iter().any(|c| c.starts_with("Vec")), "{none:?}");
        let named = classes("fun main(): i32 {\n    val v: Vec<i32> = vecNew()\n    return v.len()\n}\n");
        assert!(named.iter().any(|n| n == "Vec"), "{named:?}");
    }

    #[test]
    fn buf_index_points_at_the_buf_chunk() {
        assert!(super::CHUNKS[super::BUF].names.contains(&"Buf"));
        assert!(super::CHUNKS[super::BUF + 1].names.contains(&"Stack"));
    }
}
