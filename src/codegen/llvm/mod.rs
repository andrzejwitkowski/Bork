//! Inkwell (LLVM 23) emission for the codegen subset.

mod array;
mod buf;
mod call_abi;
mod context;
mod debug;
mod declare;
mod glue;
mod lower;
mod ref_ops;
mod value_ops;

use std::path::Path;

use inkwell::builder::BuilderError;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::passes::PassBuilderOptions;
use inkwell::targets::FileType;

use crate::codegen::layout::Plan;
use crate::diag::{Diagnostic, Phase, Severity};
use crate::mono::Mono;
use crate::ty::TyCtx;
use crate::span::Span;

use context::Codegen;
pub use context::native_target_machine;
use declare::Callees;

/// Lowers every function of `mono` from MIR. A construct MIR cannot lower is the gate's to reject, so reaching
/// one here is reported as an internal error naming the function.
pub fn emit_module<'ctx>(context: &'ctx Context, mono: &Mono, tcx: &TyCtx) -> Result<Module<'ctx>, Diagnostic> {
    emit_module_from(context, mono, tcx, None, build_bodies(mono, tcx)?)
}

pub fn emit_module_with_debug<'ctx>(context: &'ctx Context, mono: &Mono, tcx: &TyCtx, source: &str, path: &Path) -> Result<Module<'ctx>, Diagnostic> {
    emit_module_from(context, mono, tcx, Some((source, path)), build_bodies(mono, tcx)?)
}

/// One MIR body (or its build error) per function of `mono`.
pub type Bodies = Vec<Result<crate::mir::Body, crate::mir::build::BuildError>>;

pub fn build_bodies(mono: &Mono, tcx: &TyCtx) -> Result<Bodies, Diagnostic> {
    crate::mir::build::build_function_results(mono, tcx).map_err(mir_error)
}

/// Emits `mono` from MIR `bodies` already built by [`build_bodies`], so the gate and the emission share one build.
pub fn emit_module_from<'ctx>(
    context: &'ctx Context,
    mono: &Mono,
    tcx: &TyCtx,
    source: Option<(&str, &Path)>,
    bodies: Bodies,
) -> Result<Module<'ctx>, Diagnostic> {
    let hir = &mono.hir;
    if !hir.functions.iter().any(|function| function.name == "main") {
        return Err(codegen_error(
            "`fun main` is required to build an executable".into(),
            None,
        ));
    }
    let mut cx = Codegen::new(context, "bork", &hir.classes, &hir.enums, tcx)
        .map_err(|message| codegen_error(message, None))?;
    if let Some((source, path)) = source {
        cx.debug = Some(debug::DebugInfo::new(&cx, source, path));
    }
    let callees = hir
        .functions
        .iter()
        .map(|function| {
            let value = declare::declare_function(&cx, function)?;
            Ok((function.name.as_str(), (value, function)))
        })
        .collect::<Result<Callees, Diagnostic>>()?;
    // RFC 0008 A5 / #434: what each callee's returned buffer is, for the verifier of every caller.
    let sums = crate::mir::Summaries::of(bodies.iter().filter_map(|b| b.as_ref().ok()), tcx);
    for (function, body) in hir.functions.iter().zip(bodies) {
        let body = body.map_err(mir_error)?;
        // RFC 0008 8.4 / A5: executable lowering never sees a body the full verifier (structure, Conf, T1) and the
        // safepoint verifier have not accepted; the collector (M6) relies on both.
        if let Some(e) = crate::mir::safepoint::verify_executable_with(&body, tcx, &sums).first() {
            return Err(codegen_error(format!("internal error: invalid MIR for `{}`: {e}", function.name), None));
        }
        if !lower::supported(&cx, &callees, function, &body) {
            return Err(codegen_error(
                format!("internal error: MIR lowering does not cover `{}` (rerun with BORK_MIR_BACKEND_TRACE=1)", function.name),
                None,
            ));
        }
        lower::lower_function(&cx, &callees, function, &body)?;
    }
    if let Some(debug) = &cx.debug {
        debug.builder.finalize();
        debug::checks::instrument(&cx)?;
    }
    cx.module
        .verify()
        .map_err(|err| codegen_error(format!("LLVM rejected the module: {err}"), None))?;
    Ok(cx.module)
}

/// Failures here are toolchain problems, not user errors.
pub fn write_object(module: &Module<'_>, path: &Path) -> Result<(), String> {
    write_object_with_debug(module, path, false, &Plan::default())
}

pub fn write_object_with_debug(
    module: &Module<'_>,
    path: &Path,
    debug: bool,
    layout: &Plan,
) -> Result<(), String> {
    let machine = context::native_target_machine_with_debug(debug)?;
    module.set_triple(&machine.get_triple());
    module.set_data_layout(&machine.get_target_data().get_data_layout());

    if let Some(file) = std::env::var_os("BORK_DUMP_IR") {
        std::fs::write(
            std::path::PathBuf::from(file),
            module.print_to_string().to_string(),
        )
        .map_err(|err| format!("failed to dump IR: {err}"))?;
    }

    let options = PassBuilderOptions::create();
    options.set_loop_vectorization(true);
    options.set_loop_slp_vectorization(true);
    options.set_loop_unrolling(true);
    options.set_loop_interleaving(true);
    options.set_verify_each(false);
    module
        .run_passes(
            if debug {
                "default<O0>"
            } else {
                "default<O3>,mergefunc,function-attrs,globaldce"
            },
            &machine,
            options,
        )
        .map_err(|err| format!("LLVM pass pipeline failed: {err}"))?;
    layout.on_optimized_module(module)?;
    module
        .verify()
        .map_err(|err| format!("LLVM rejected the optimized module: {err}"))?;

    machine
        .write_to_file(module, FileType::Object, path)
        .map_err(|err| format!("failed to write {}: {err}", path.display()))
}

fn codegen_error(message: String, span: Option<Span>) -> Diagnostic {
    Diagnostic {
        phase: Phase::Codegen,
        severity: Severity::Error,
        message,
        span,
        notes: Vec::new(),
    }
}

pub(super) fn not_yet_supported(what: &str, span: Option<Span>) -> Diagnostic {
    codegen_error(format!("{what} is not supported by codegen yet"), span)
}

/// A MIR build failure: a gate gap names its capability, anything else is a compiler bug.
fn mir_error(error: crate::mir::build::BuildError) -> Diagnostic {
    let (message, span) = crate::codegen_gate::describe(&error);
    codegen_error(message, span)
}

impl From<BuilderError> for Diagnostic {
    fn from(err: BuilderError) -> Self {
        codegen_error(format!("LLVM builder error: {err}"), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::check;

    /// The program as `bork build` sees it: specialised, so every `T?` (an `Option<T>`) is an instance.
    fn monomorphized(checked: &crate::frontend::CheckResult) -> (crate::mono::Mono, crate::ty::TyCtx) {
        let mut tcx = checked.tcx.clone();
        let mono = crate::mono::monomorphize_every_function(checked.hir.as_ref().unwrap(), &mut tcx, checked.report.as_ref().unwrap())
            .expect("monomorphize");
        (mono, tcx)
    }

    fn ir_of(source: &str) -> String {
        let checked = check(source);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (mono, tcx) = monomorphized(&checked);
        let context = Context::create();
        let module =
            emit_module(&context, &mono, &tcx).expect("emit");
        module.print_to_string().to_string()
    }

    /// IR of the planner-mode MIR (adaptive `Ref<T>` lowered), handed to `emit_module_from` directly to test flag
    /// propagation through lowering (#388). The executable path lowers the same conversions and is exercised by
    /// `tests/adaptive_shapes.rs`.
    fn planner_ir(source: &str) -> String {
        planner_ir_with(source, None)
    }

    fn planner_ir_with(source: &str, debug: Option<&Path>) -> String {
        let checked = check(source);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (mono, tcx) = monomorphized(&checked);
        let bodies = crate::mir::build::build_program_for_planner(&mono, &tcx).expect("planner MIR").into_iter().map(Ok).collect();
        let context = Context::create();
        let module = emit_module_from(&context, &mono, &tcx, debug.map(|path| (source, path)), bodies).expect("emit");
        module.print_to_string().to_string()
    }

    /// Debug info for an adaptive `Ref<T>` local, class field and array element resolves the target (`managed_ref_inner`).
    #[test]
    fn debug_info_describes_adaptive_refs() {
        let source = "class Node { id: i32\n next: Ref<Node> }\nfun main() {\n val a = Node(1, None)\n val r: Ref<Node> = a\n var v = Vec::<Ref<Node>>()\n v.push(move r)\n}\n";
        let ir = planner_ir_with(source, Some(Path::new("adaptive_debug.bork")));
        assert!(ir.contains("bork::Ref<Node>"), "no debug type for the adaptive reference:\n{ir}");
        assert!(ir.contains("call void @bork_ref_store_take_adaptive_ptr("), "{ir}");
    }

    /// The adaptive flag picks the runtime symbol at every site: create, store (field, array element), rehome. The
    /// `ArenaRef` twin of each program emits only the ordinary symbols.
    #[test]
    fn adaptive_flag_selects_runtime_symbols_through_lowering() {
        let create_and_field = |kind: &str| format!("class Node {{ id: i32 }}\nclass Holder {{ n: {kind}<Node> }}\nfun main() {{\n val a = Node(1)\n val h = Holder(a)\n}}\n");
        let element = |kind: &str| format!("class Node {{ id: i32 }}\nfun main() {{\n val a = Node(1)\n val r: {kind}<Node> = a\n val xs = [move r]\n}}\n");
        let rehome = |kind: &str| format!("class Node {{ id: i32 }}\nfun make(n: Node): {kind}<Node> {{\n val r: {kind}<Node> = n\n return r\n}}\nfun main() {{\n val a = Node(1)\n val r = make(a)\n}}\n");
        for (name, program, adaptive_symbols, plain_symbols) in [
            ("create + field store", &create_and_field as &dyn Fn(&str) -> String, ["bork_ref_create_adaptive_out", "bork_ref_store_take_adaptive_ptr"], ["bork_ref_create_out", "bork_ref_store_take_ptr"]),
            ("array element store", &element, ["bork_ref_create_adaptive_out", "bork_ref_store_take_adaptive_ptr"], ["bork_ref_create_out", "bork_ref_store_take_ptr"]),
            ("rehome", &rehome, ["bork_ref_create_adaptive_out", "bork_ref_rehome_adaptive_out"], ["bork_ref_create_out", "bork_ref_rehome_out"]),
        ] {
            let (adaptive, plain) = (planner_ir(&program("Ref")), planner_ir(&program("ArenaRef")));
            for symbol in adaptive_symbols {
                assert!(adaptive.contains(&format!("call void @{symbol}(")), "{name}: no call to {symbol}:\n{adaptive}");
            }
            for symbol in plain_symbols {
                assert!(!adaptive.contains(&format!("@{symbol}(")), "{name}: ordinary {symbol} used for an adaptive ref:\n{adaptive}");
                assert!(plain.contains(&format!("call void @{symbol}(")), "{name}: no call to {symbol} in the ArenaRef twin:\n{plain}");
            }
            assert!(!plain.contains("_adaptive"), "{name}: the ArenaRef twin must not call an adaptive entrypoint:\n{plain}");
        }
    }

    const CONVERT: &str = "class Node { id: i32 }\nfun widen(a: ArenaRef<Node>): Ref<Node> { val r: Ref<Node> = a\n return r }\nfun narrow(r: Ref<Node>): ArenaRef<Node> { val a: ArenaRef<Node> = r\n return a }\nfun main() { val n = Node(1)\n val a: ArenaRef<Node> = n\n val r = widen(a)\n val b = narrow(r) }\n";

    /// A conversion rehomes with the destination's flavour (#443): `ArenaRef -> Ref` calls the adaptive entrypoint, and the
    /// body of `narrow` (`Ref -> ArenaRef`) the ordinary one.
    #[test]
    fn conversions_pick_the_rehome_symbol_of_the_destination_type() {
        let ir = planner_ir(CONVERT);
        let body = |name: &str| {
            let start = ir.match_indices("define ").map(|(i, _)| i).find(|i| ir[*i..].lines().next().is_some_and(|l| l.contains(name))).unwrap_or_else(|| panic!("no function {name}:\n{ir}"));
            ir[start..][..ir[start..].find("\n}\n").expect("end")].to_owned()
        };
        assert!(body("widen").contains("@bork_ref_rehome_adaptive_out("), "{}", body("widen"));
        assert!(body("narrow").contains("@bork_ref_rehome_out("), "{}", body("narrow"));
        assert!(!body("narrow").contains("@bork_ref_rehome_adaptive_out("), "{}", body("narrow"));
    }

    /// #526: a rehome that repeats the store after it is not emitted, and neither is the drop of what it was given. Every other call stays: over the programs of
    /// `programs/build` that use references, each function has exactly as many fewer of these two calls as `mir::rehome` names places, and as many of all others.
    #[test]
    fn exactly_the_redundant_rehomes_are_left_out() {
        let calls = |ir: &str, name: &str| ir.matches(&format!("call void @{name}(")).count();
        let (mut left_out, mut kept) = (0, 0);
        for dir in ["adaptive_refs", "arena_refs"] {
            let mut files: Vec<_> = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build").join(dir)).unwrap().map(|f| f.unwrap().path()).filter(|f| f.extension().is_some_and(|x| x == "bork")).collect();
            files.sort();
            for file in files {
                let checked = check(&std::fs::read_to_string(&file).unwrap());
                let (mono, tcx) = monomorphized(&checked);
                let bodies = build_bodies(&mono, &tcx).unwrap();
                let places: usize = bodies.iter().flatten().map(|b| crate::mir::rehome::redundant(b, &tcx).len()).sum();
                let stmts = bodies.iter().flatten().flat_map(|b| &b.blocks).flat_map(|b| &b.stmts);
                let rehomes = stmts.filter(|s| matches!(s.kind, crate::mir::StmtKind::Ref(crate::mir::RefOp::Rehome { .. }))).count();
                let context = Context::create();
                let ir = emit_module_from(&context, &mono, &tcx, None, bodies).unwrap().print_to_string().to_string();
                assert_eq!(calls(&ir, "bork_ref_rehome_out") + calls(&ir, "bork_ref_rehome_adaptive_out"), rehomes - places, "{}", file.display());
                (left_out, kept) = (left_out + places, kept + rehomes - places);
            }
        }
        assert!(left_out >= 3 && kept >= 30, "{left_out} left out, {kept} kept");
    }

    #[test]
    fn a_converting_assignment_is_a_clone_and_a_store() {
        let program = |value: &str| format!("class Node {{ id: i32\n peer: Ref<Node>\n plain: ArenaRef<Node> }}\nfun set(x: Ref<Node>, y: Ref<Node>) {{\n if val xr = x {{\n val a: ArenaRef<Node> = y\n xr.peer = {value}\n }}\n}}\nfun main() {{\n val n: Ref<Node> = Node(1, None, None)\n val m: Ref<Node> = Node(2, None, None)\n set(n, m)\n}}\n");
        let of_set = |value: &str| {
            let ir = planner_ir(&program(value));
            let start = ir.match_indices("define ").map(|(i, _)| i).find(|i| ir[*i..].lines().next().is_some_and(|l| l.contains("set"))).expect("the function");
            let body = ir[start..][..ir[start..].find("\n}\n").unwrap()].to_owned();
            ["bork_ref_clone_same_owner_out", "bork_ref_rehome_adaptive_out", "bork_ref_drop_value_ptr", "bork_ref_store_take_adaptive_ptr"].map(|name| body.matches(&format!("@{name}(")).count())
        };
        // The same type needs no conversion: the sequence a conversion is reduced to.
        let (converted, field, same) = (of_set("a"), of_set("xr.plain"), of_set("xr.peer"));
        assert_eq!(converted, same, "clone, rehome, drop, store");
        assert_eq!(field, [same[0], same[1] + 1, same[2] + 1, same[3]], "a field as the source keeps its rehome");
    }

    /// `bork build` emission runs the full executable verifier on adaptive bodies (#443, `verify_executable_with`
    /// in `emit_module_from`): the clean bodies emit, the same bodies with a `Rehome` whose `adaptive` flag disagrees with
    /// its slot type are rejected as `invalid MIR`, not just by a direct verifier call.
    #[test]
    fn emission_verifies_adaptive_bodies() {
        let emit = |edit: bool| {
            let checked = check(CONVERT);
            let (mono, tcx) = monomorphized(&checked);
            let mut bodies: Vec<_> = crate::mir::build::build_function_results(&mono, &tcx).expect("builds");
            if edit {
                let mut flipped = 0;
                for body in bodies.iter_mut().flatten().filter(|b| b.name == "widen") {
                    for stmt in body.blocks.iter_mut().flat_map(|k| k.stmts.iter_mut()) {
                        if let crate::mir::StmtKind::Ref(crate::mir::RefOp::Rehome { adaptive, .. }) = &mut stmt.kind {
                            *adaptive = !*adaptive;
                            flipped += 1;
                        }
                    }
                }
                assert!(flipped > 0);
            }
            let context = Context::create();
            emit_module_from(&context, &mono, &tcx, None, bodies).map(|m| m.print_to_string().to_string())
        };
        assert!(emit(false).is_ok());
        let err = emit(true).expect_err("an inconsistent Rehome must not emit");
        assert!(err.message.contains("internal error: invalid MIR for `widen`"), "{}", err.message);
    }

    /// The body of `block` (`enum.copy.<n>`) of the function whose `define` line contains `function`.
    fn enum_copy_blocks(ir: &str, function: &str) -> Vec<String> {
        let start = ir.match_indices("define ").map(|(i, _)| i).find(|i| ir[*i..].lines().next().is_some_and(|l| l.contains(function))).expect("function");
        let body = &ir[start..];
        let body = &body[..body.find("\n}\n").expect("end of function")];
        let mut blocks = Vec::new();
        let mut current: Option<String> = None;
        for line in body.lines() {
            // A label line is `name:` with an optional `; preds = ...` comment.
            if !line.starts_with(' ') && !line.starts_with(';') && line.split(';').next().is_some_and(|l| l.trim_end().ends_with(':')) {
                blocks.extend(current.take());
                let is_arm = line.starts_with("enum.copy.") && !line.starts_with("enum.copy.after") && !line.starts_with("enum.copy.end");
                current = is_arm.then(String::new);
            } else if let Some(text) = current.as_mut() {
                text.push_str(line);
                text.push('\n');
            }
        }
        blocks.extend(current);
        blocks
    }

    /// An existing enum value captured by a `move` closure is copied into the environment's arena (`copy_ref_enum_into`):
    /// the clone-and-store of each handle in the `enum.copy.<variant>` block must use the adaptive symbol, and the
    /// `ArenaRef` twin the ordinary one. Constructing the enum directly (`mkEnum`) never reaches that block.
    #[test]
    fn enum_copy_into_stores_handles_with_the_adaptive_symbol() {
        let program = |kind: &str| {
            format!("class Node {{ id: i32 }}\nenum Link {{ Nothing, One(a: {kind}<Node>) }}\nfun apply(f: () -> i32): i32 {{ return f() }}\nfun eat(l: Link): i32 {{ return 1 }}\nfun main(): i32 {{\n val n = Node(7)\n val r: {kind}<Node> = n\n var got = 0\n {{\n  val link = Link.One(r)\n  got = got + apply() move (link) {{ -> eat(link) }}\n }}\n return got\n}}\n")
        };
        let (adaptive, plain) = (planner_ir(&program("Ref")), planner_ir(&program("ArenaRef")));
        let (adaptive_blocks, plain_blocks) = (enum_copy_blocks(&adaptive, "closure.copy"), enum_copy_blocks(&plain, "closure.copy"));
        assert!(!plain_blocks.is_empty(), "the capture does not reach copy_ref_enum_into:\n{plain}");
        assert_eq!(adaptive_blocks.len(), plain_blocks.len(), "{adaptive}");
        for block in &adaptive_blocks {
            assert!(block.contains("call void @bork_ref_store_take_adaptive_ptr("), "no adaptive store in the enum.copy block:\n{block}");
            assert!(!block.contains("@bork_ref_store_take_ptr("), "{block}");
        }
        for block in &plain_blocks {
            assert!(block.contains("call void @bork_ref_store_take_ptr("), "{block}");
            assert!(!block.contains("_adaptive"), "{block}");
        }
    }

    /// `function -> classifying runtime calls` of `ir`, with each `_adaptive` symbol folded onto its ordinary name, plus the
    /// number of calls that used an adaptive symbol and of ordinary classifying symbols.
    fn classifying_calls(ir: &str) -> std::collections::BTreeMap<String, (std::collections::BTreeMap<String, usize>, usize, usize)> {
        let mut out: std::collections::BTreeMap<String, (std::collections::BTreeMap<String, usize>, usize, usize)> = Default::default();
        let mut current = String::new();
        for line in ir.lines() {
            if line.starts_with("define") {
                // Instance names embed the type: fold `ArenaRef<` onto `Ref<` so the twin lines up.
                current = line.split('@').nth(1).unwrap_or("").split('(').next().unwrap_or("").replace("ArenaRef<", "Ref<");
            }
            if !line.contains("call ") {
                continue;
            }
            let Some(symbol) = line.split("@bork_ref_").nth(1).map(|r| r.split('(').next().unwrap_or("")) else { continue };
            let (base, adaptive) = match symbol.strip_suffix("_adaptive_out").map(|b| format!("{b}_out")).or_else(|| symbol.strip_suffix("_adaptive_ptr").map(|b| format!("{b}_ptr"))) {
                Some(base) => (base, true),
                None => (symbol.to_string(), false),
            };
            if !["create_out", "store_take_ptr", "rehome_out"].contains(&base.as_str()) {
                continue;
            }
            let entry = out.entry(current.clone()).or_default();
            *entry.0.entry(base).or_default() += 1;
            if adaptive { entry.1 += 1 } else { entry.2 += 1 }
        }
        out
    }

    /// A1 (#388): in every function and glue function of a program with `Ref<T>` in place of `ArenaRef<T>`, each classifying
    /// call uses the adaptive symbol and the call counts are those of the `ArenaRef` twin, so no lowering site is missed.
    /// `site` names the function the lowering site emits into, and it must hold at least one such call.
    #[test]
    fn adaptive_flag_reaches_every_lowering_site() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("programs/build");
        let cases = [
            ("Vec/Buf SlotStore", "vec/ref_promote.bork", "bork.Vec.push<Ref<"),
            ("SegBuf SlotStore", "segvec/ref_promote.bork", "bork.SegVec.push<Ref<"),
            ("closure copy glue", "closures/move_ref_capture.bork", "bork.closure.copy.main$closure0"),
            ("closure environment", "closures/move_ref_capture.bork", "main"),
            ("array copy", "move_and_promote/ref_array_out_of_block.bork", "main"),
            ("enum payload store_owned (not the copy path)", "arena_refs/return_object_with_ref_field.bork", "bork.mkEnum"),
        ];
        for (name, file, site) in cases {
            let twin_src = std::fs::read_to_string(root.join(file)).unwrap();
            let (adaptive, twin) = (planner_ir(&twin_src.replace("ArenaRef<", "Ref<")), planner_ir(&twin_src));
            let (adaptive_calls, twin_calls) = (classifying_calls(&adaptive), classifying_calls(&twin));
            let (functions, twin_functions): (Vec<_>, Vec<_>) = (adaptive_calls.keys().collect(), twin_calls.keys().collect());
            assert_eq!(functions, twin_functions, "{name} ({file}): different functions emit classifying calls");
            for (function, (calls, adaptive_count, ordinary_count)) in &adaptive_calls {
                assert_eq!(*ordinary_count, 0, "{name} ({file}): `{function}` uses an ordinary classifying symbol for a `Ref`");
                let (twin_counts, twin_adaptive, twin_ordinary) = &twin_calls[function];
                assert_eq!((calls, *adaptive_count), (twin_counts, *twin_ordinary), "{name} ({file}): `{function}` differs from its ArenaRef twin");
                assert_eq!(*twin_adaptive, 0, "{name} ({file}): the ArenaRef twin of `{function}` used an adaptive symbol");
            }
            assert!(
                adaptive_calls.iter().any(|(function, (_, count, _))| function.contains(site.trim_matches('"')) && *count > 0),
                "{name} ({file}): no adaptive call inside `{site}`; functions: {:?}",
                adaptive_calls.keys().collect::<Vec<_>>()
            );
        }
    }

    /// The text of the function `name` (e.g. `@"bork.Vec.pop<i32>"`) from its `define` line to the closing brace.
    fn fn_body<'a>(ir: &'a str, name: &str) -> &'a str {
        let name = format!("{name}(");
        let start = ir.match_indices("\ndefine ").map(|(at, _)| at + 1).find(|&at| ir[at..].lines().next().is_some_and(|l| l.contains(&name)));
        let body = &ir[start.unwrap_or_else(|| panic!("no `{name}`: {ir}"))..];
        &body[..body.find("\n}\n").expect("end of function")]
    }

    /// `pop` moves a managed handle out through the runtime, so the graph epoch sees the edge leave (#499). No count
    /// changes, and other element types keep their plain load.
    #[test]
    fn epoch_ir_pop_moves_managed_handles_through_the_runtime() {
        for (vec, elem) in [("Vec", "Ref<C>"), ("Vec", "ArenaRef<C>"), ("SegVec", "Ref<C>"), ("SegVec", "ArenaRef<C>"), ("Vec", "i32")] {
            let init = if elem == "i32" { "1" } else { "C(1)" };
            let ir = ir_of(&format!("class C {{ id: i32 }}\nfun main() {{ var v = {vec}::<{elem}>()\n v.push({init})\n val p = v.pop() }}\n"));
            let pop = if elem == "i32" { "pop" } else { "popRef" };
            let body = fn_body(&ir, &format!("@\"bork.{vec}.{pop}<{elem}>\""));
            assert_eq!(body.matches("call void @bork_ref_move_out(").count(), usize::from(elem != "i32"), "{vec}<{elem}>: {body}");
            // The transfer itself takes no new reference.
            assert!(!body.contains("bork_ref_clone"), "{vec}<{elem}>: {body}");
        }
    }

    /// The epoch sees growth through the registration of the new storage (H4), which must precede the handle move (#499).
    #[test]
    fn epoch_ir_growth_registers_before_handles_move() {
        let ir = ir_of("class C { id: i32 }\nfun main() { var v = Vec::<Ref<C>>()\n v.push(C(1))\n var s = SegVec::<Ref<C>>()\n s.push(C(2)) }\n");
        let vec = fn_body(&ir, "@\"bork.Vec.reserveExact<Ref<C>>\"");
        let register = vec.find("call void @bork_arena_register_glue(").expect("the new buffer is registered");
        assert!(register < vec.find("call void @llvm.memcpy").expect("the handle move"), "{vec}");
        let seg = fn_body(&ir, "@\"bork.SegVec.grow<Ref<C>>\"");
        assert!(seg.contains("call void @bork_arena_register_glue(") && !seg.contains("@llvm.memcpy"), "{seg}");
    }

    /// Growth frees the old slots (#363), with the size they were allocated with, except for `Buf<ArenaRef<T>>`, whose
    /// registered drop still reads them.
    #[test]
    fn buf_grow_frees_old_storage_except_for_ref_elements() {
        let reserve_exact = |elem: &str, init: &str| {
            let ir = ir_of(&format!("class C {{ id: i32 }}\nfun main() {{ var v = Vec::<{elem}>()\n v.push({init}) }}\n"));
            let start = ir.find(&format!("define internal void @\"bork.Vec.reserveExact<{elem}>\"(")).expect("reserveExact instance");
            let body = &ir[start..];
            body[..body.find("\n}\n").expect("end of function")].to_string()
        };
        let scalar = reserve_exact("i32", "1");
        // The free takes the old pointer and the same byte count the memcpy copies, `old_cap * stride` (4 for `i32`).
        for line in ["%buf.bytes.old = mul i64 %buf.cap.old, 4", "call void @bork_arena_free(ptr %home.arena, ptr %buf.old, i64 %buf.bytes.old)",
            "call void @llvm.memcpy.p0.p0.i64(ptr align 4 %buf.new, ptr align 4 %buf.old, i64 %buf.bytes.old, i1 false)"] {
            assert!(scalar.contains(line), "missing `{line}`: {scalar}");
        }
        let managed = reserve_exact("ArenaRef<C>", "C(1)");
        assert!(!managed.contains("@bork_arena_free"), "{managed}");
        assert!(managed.contains("@llvm.memset"), "old Ref slots are zeroed instead: {managed}");
    }

    /// RFC 0008 5.5 T1, the relocation exception: handles are copied bitwise only inside one arena, and the source is
    /// zeroed right after the copy, with no call between them that could be a safepoint (#412).
    #[test]
    fn ref_buf_grow_zeroes_the_source_right_after_the_bitwise_copy() {
        let ir = ir_of("class C { id: i32 }\nfun main() { var v = Vec::<ArenaRef<C>>()\n v.push(C(1)) }\n");
        let start = ir.find("define internal void @\"bork.Vec.reserveExact<ArenaRef<C>>\"(").expect("reserveExact instance");
        let body = &ir[start..];
        let body = &body[..body.find("\n}\n").expect("end of function")];
        let copy = body.find("call void @llvm.memcpy").expect("the bitwise copy");
        let zero = copy + body[copy..].find("call void @llvm.memset").expect("the source is zeroed after the copy");
        assert!(!body[copy + 1..zero].contains("call "), "a call between the copy and the zeroing:\n{}", &body[copy..zero]);
        // The destination is the arena of the vector itself (`this`'s arena): the allocation that produces the buffer the
        // bytes are copied into takes it as its arena operand, not just any instruction that mentions the value.
        // `%buf.new` is derived from the arena allocation of the new storage: walk the definitions it is built from back to
        // the allocator calls and check the arena operand of every one reached (there must be at least one).
        let defs: std::collections::HashMap<&str, &str> = body.lines().filter_map(|l| l.trim().split_once(" = ")).filter(|(n, _)| n.starts_with('%')).collect();
        let (mut todo, mut seen, mut allocs) = (vec!["%buf.new"], std::collections::HashSet::new(), Vec::new());
        while let Some(n) = todo.pop() {
            let Some(rhs) = defs.get(n) else { continue };
            if !seen.insert(n) {
                continue;
            }
            if rhs.contains("@bork_arena_alloc(") {
                allocs.push(*rhs);
            } else {
                todo.extend(rhs.split(|c: char| !(c.is_alphanumeric() || matches!(c, '%' | '.' | '_'))).filter(|t| t.starts_with('%') && defs.contains_key(t)));
            }
        }
        assert!(!allocs.is_empty(), "`%buf.new` is not derived from an arena allocation:\n{body}");
        assert!(allocs.iter().all(|a| a.contains("@bork_arena_alloc(ptr %home.arena,")), "the new buffer storage is not allocated in the home arena: {allocs:?}");
        // ... and that buffer is what the bitwise copy writes into: the destination operand of the `llvm.memcpy`.
        let memcpy = body.lines().find(|l| l.contains("call void @llvm.memcpy")).expect("the bitwise copy");
        assert!(memcpy.contains("(ptr align 8 %buf.new,") || memcpy.contains("(ptr align 4 %buf.new,"), "the copy does not write into `%buf.new`: {memcpy}");
    }

    /// `SegGrow` adds a segment and copies no slot, so no handle is relocated.
    #[test]
    fn seg_grow_copies_no_slots() {
        let ir = ir_of("class C { id: i32 }\nfun main() { var v = SegVec::<ArenaRef<C>>()\n v.push(C(1))\n v.push(C(2)) }\n");
        let mut inspected = 0;
        for name in ir.match_indices("define internal").map(|(i, _)| i) {
            let body = &ir[name..];
            let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
            if body.lines().next().is_some_and(|l| l.contains("SegVec") && l.contains("grow")) {
                inspected += 1;
                assert!(!body.contains("@llvm.memcpy"), "{body}");
            }
        }
        // A renamed growth function must fail here, not leave the loop with nothing to check.
        assert!(inspected > 0, "no SegVec growth function in the IR:\n{ir}");
        assert!(!ir.contains("@llvm.memmove"), "{ir}");
    }

    /// A closure environment that owns a `Ref` is re-homed by the Ref protocol (clone, then store with the new owner, then
    /// register), never by a raw copy of the handle (#412 audit of `closure_copy_glue`).
    #[test]
    fn closure_env_copy_rehomes_owned_refs() {
        let ir = ir_of(
            "class Node { id: i32 }\nfun main(): i32 {\n val n = Node(3)\n val r: ArenaRef<Node> = n\n var v = Vec::<() -> i32>()\n v.push(move (r) { -> if val x = r { x.id } else { 0 } })\n return v.len()\n}\n",
        );
        let start = ir.match_indices("define ").map(|(i, _)| i).find(|i| ir[*i..].lines().next().is_some_and(|l| l.contains("bork.closure.copy."))).expect("copy glue");
        let glue = &ir[start..];
        let glue = &glue[..glue.find("\n}\n").expect("end of glue")];
        let call = |name: &str| glue.lines().find(|l| l.contains(name)).unwrap_or_else(|| panic!("missing `{name}`: {glue}")).trim().to_string();
        let args = |l: &str| -> Vec<String> { l.split_once('(').and_then(|(_, r)| r.rsplit_once(')')).map_or(String::new(), |(a, _)| a.to_string()).split(',').map(|a| a.trim().trim_start_matches("ptr ").to_string()).collect() };
        let (clone_call, store_call, register_call) = (call("@bork_ref_clone_same_owner_out"), call("@bork_ref_store_take_ptr"), call("@bork_arena_register_ref_drop"));
        let (clone_args, store_args, register_args) = (args(&clone_call), args(&store_call), args(&register_call));
        let at = |name: &str| glue.find(name).unwrap_or_else(|| panic!("missing `{name}`: {glue}"));
        // Clone, then store the clone into the slot, then register that same slot: in this order.
        assert!(at("@bork_ref_clone_same_owner_out") < at("@bork_ref_store_take_ptr") && at("@bork_ref_store_take_ptr") < at("@bork_arena_register_ref_drop"), "{glue}");
        // The store writes the slot the registration names, in the same arena (`store(slot, arena, in)`, `register(arena, slot)`).
        assert_eq!((store_args[0].as_str(), store_args[1].as_str()), (register_args[1].as_str(), register_args[0].as_str()), "store {store_call} / register {register_call}");
        // The clone is what the store takes: the value written into the store's input buffer was loaded from the clone's output.
        let stored = glue.lines().map(str::trim).find(|l| l.starts_with("store ") && l.ends_with(&format!(", ptr {}, align 8", store_args[2]))).unwrap_or_else(|| panic!("nothing is written to the store input {}: {glue}", store_args[2]));
        let value = stored.split(", ptr ").next().and_then(|h| h.rsplit(' ').next()).unwrap_or("").to_string();
        let value_def = glue.lines().map(str::trim).find(|l| l.starts_with(&format!("{value} = "))).unwrap_or("");
        assert!(value_def.contains(&format!("ptr {}", clone_args[0])), "the store input {} does not come from the clone output {}: {glue}", store_args[2], clone_args[0]);
    }

    #[test]
    fn debug_local_shadowing_parameter_is_not_an_argument() {
        let source = "fun bump(x: i32): i32 {\n val x = x + 1\n return x\n}\nfun main(): i32 { return bump(1) }\n";
        let checked = check(source);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (mono, tcx) = monomorphized(&checked);
        let context = Context::create();
        let module = emit_module_with_debug(&context, &mono, &tcx, source,
            Path::new("fixture.bork"),
        )
        .unwrap();
        module.verify().unwrap();
        let ir = module.print_to_string().to_string();
        let declarations: Vec<_> = ir
            .lines()
            .filter(|line| line.contains("!DILocalVariable(name: \"x\""))
            .collect();
        assert_eq!(declarations.len(), 2, "{ir}");
        assert_eq!(
            declarations
                .iter()
                .filter(|line| line.contains("arg: 1,"))
                .count(),
            1,
            "the shadowing local must not be another formal parameter: {declarations:?}"
        );
        assert_eq!(
            declarations
                .iter()
                .filter(|line| !line.contains("arg:"))
                .count(),
            1,
            "{declarations:?}"
        );
    }

    #[test]
    fn debug_metadata_and_persistent_ref_labels() {
        let source = "class Node { next: ArenaRef<Node> }\nfun helper(n: i32) {\n val r: ArenaRef<Node> = Node(None)\n { val inner: ArenaRef<Node> = r }\n}\nfun main() { helper(1) }\n";
        let checked = check(source);
        let (mono, tcx) = monomorphized(&checked);
        let context = Context::create();
        let ir = emit_module_with_debug(&context, &mono, &tcx, source,
            Path::new("fixture.bork"),
        )
        .unwrap()
        .print_to_string()
        .to_string();
        assert!(ir.contains("!DICompileUnit"), "missing DWARF: {ir}");
        assert!(
            ir.contains("!DILexicalBlock"),
            "missing lexical scopes: {ir}"
        );
        assert!(ir.contains("bork::ArenaRef<Node>"), "missing ArenaRef type: {ir}");
        assert!(
            ir.contains("bork::Payload<Node>"),
            "missing payload type: {ir}"
        );
        assert!(
            ir.contains("bork_debug_register_slot"),
            "missing slots: {ir}"
        );
        assert!(
            ir.contains("bork_debug_scope_exit"),
            "missing cleanup: {ir}"
        );
    }

    #[test]
    fn debug_bare_return_has_its_source_line() {
        let source = "fun main() {\n val n = 1\n return\n}\n";
        let checked = check(source);
        let (mono, tcx) = monomorphized(&checked);
        let context = Context::create();
        let module = emit_module_with_debug(&context, &mono, &tcx, source,
            Path::new("return.bork"),
        )
        .unwrap();
        let ir = module.print_to_string().to_string();
        let return_line = ir.lines().find(|l| l.contains("ret i32")).unwrap();
        let metadata = return_line.split("!dbg !").nth(1).unwrap().split(',').next().unwrap();
        assert!(
            ir.contains(&format!("!{metadata} = !DILocation(line: 3,")),
            "wrong return line: {ir}"
        );
    }

    #[test]
    fn debug_nullable_buffers_are_option_enum_handles() {
        let source = "class Holder { values: [i32; 2] }\nfun inspect(reference: ArenaRef<Holder>) {\n val a = reference?.values\n val text: String? = None\n}\nfun main() {}\n";
        let checked = check(source);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (mono, tcx) = monomorphized(&checked);
        let context = Context::create();
        let ir = emit_module_with_debug(&context, &mono, &tcx, source,
            Path::new("buffers.bork"),
        )
        .unwrap()
        .print_to_string()
        .to_string();
        assert!(
            ir.contains("bork::Object<Option<String>>"),
            "a nullable buffer is an `Option` enum behind an object handle: {ir}"
        );
        assert!(!ir.contains("name: \"present\""), "the old presence flag is gone: {ir}");
    }

    #[test]
    fn debug_ref_arrays_use_binding_and_field_names() {
        let source = "class Node { next: ArenaRef<Node> }\nclass Holder { refs: [ArenaRef<Node>; 2] }\nfun main() {\n val r: ArenaRef<Node> = Node(None)\n val refs = [r, None]\n val holder = Holder(refs)\n}\n";
        let checked = check(source);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (mono, tcx) = monomorphized(&checked);
        let context = Context::create();
        let ir = emit_module_with_debug(&context, &mono, &tcx, source,
            Path::new("arrays.bork"),
        )
        .unwrap()
        .print_to_string()
        .to_string();
        assert!(
            ir.contains("c\"refs\\00\""),
            "array slots need the local name: {ir}"
        );
        assert!(
            ir.contains("c\"Holder.refs\\00\""),
            "array slots need the field name: {ir}"
        );
    }

    fn assert_presence_drops_temporary_after_observe(ir: &str) {
        let observe = ir
            .find("call void @bork_ref_observe_out(")
            .expect("presence observation");
        let drop = ir[observe..]
            .find("call void @bork_ref_drop_value_ptr(")
            .map(|offset| observe + offset)
            .expect("temporary Ref drop");
        let branch = ir[drop..]
            .find("br i1")
            .map(|offset| drop + offset)
            .expect("presence branch");
        assert!(observe < drop && drop < branch, "{ir}");
    }

    #[test]
    fn float_optional_none_lowers() {
        let _ = ir_of("fun main(): i32 {\n    val n: f32? = None\n    return 0\n}\n");
    }

    #[test]
    fn nullable_primitive_equality_lowers() {
        for (ty, comparison) in [
            ("i32", "icmp eq i32"),
            ("f32", "fcmp oeq float"),
            ("f64", "fcmp oeq double"),
        ] {
            let ir = ir_of(&format!(
                "fun equal(a: {ty}?, b: {ty}?): bool {{ return a == b }}\n\
                 fun main(): i32 {{ return 0 }}\n"
            ));
            assert!(ir.contains(comparison), "{ir}");
        }
    }

    fn ret_blocks_contain_arena_pop(ir: &str) {
        // Enum drop glue (`bork.drop.*`) runs inside an arena's teardown and opens none.
        // Neither does the weak fallback of the safepoint entry.
        let ir: String = ir
            .split("\ndefine ")
            .filter(|function| !function.starts_with("internal void @bork.drop.") && !function.starts_with("weak void @bork_gc_poll_tracked("))
            .collect::<Vec<_>>()
            .join("\ndefine ");
        // A safepoint poll (RFC 0008 8.4) splits a block into `gc.poll` and `gc.done`; the continuation is the same
        // straight-line code, so it is glued back onto the block that holds the pop.
        let mut blocks: Vec<String> = Vec::new();
        for block in ir.split("\n\n").filter(|b| !b.starts_with("gc.poll")) {
            // LLVM does not keep the continuation next to its predecessor: find the block that branches to it.
            let owner = block.starts_with("gc.done").then(|| block.split(':').next().unwrap_or_default()).and_then(|name| blocks.iter().position(|b| b.contains(&format!("label %{name}"))));
            match owner {
                Some(i) => blocks[i].push_str(block),
                None => blocks.push(block.to_string()),
            }
        }
        for block in &blocks {
            if block.contains(" ret ") {
                assert!(
                    block.contains("call void @bork_arena_pop("),
                    "return block must pop open arenas:\n{block}"
                );
            }
        }
    }

    #[test]
    fn early_returns_pop_every_open_arena() {
        let ir = ir_of(
            "fun add(a: i32, b: i32): i32 { return a + b }\n\
             fun main(): i32 {\n\
                 val x = add(40, 2)\n\
                 if (x > 40) { return x } else { return 0 }\n\
             }\n",
        );
        assert_eq!(
            ir.matches("call ptr @bork_arena_push()").count()
                + ir.matches("call ptr @bork_arena_push_child(").count(),
            2,
            "{ir}"
        );
        assert_eq!(ir.matches("call void @bork_arena_pop(").count(), 3, "{ir}");
        ret_blocks_contain_arena_pop(&ir);
    }

    #[test]
    fn early_return_and_fallthrough_both_pop_function_arena() {
        let ir = ir_of(
            "fun helper(n: i32): i32 {\n\
                 if (n <= 0) { return 0 }\n\
                 val s = \".\"\n\
                 return n\n\
             }\n\
             fun main(): i32 { return helper(1) }\n",
        );
        assert_eq!(
            ir.matches("call ptr @bork_arena_push()").count()
                + ir.matches("call ptr @bork_arena_push_child(").count(),
            2,
            "{ir}"
        );
        let helper_body = ir
            .split("define internal i32 @bork.helper")
            .nth(1)
            .or_else(|| ir.split("define i32 @bork.helper").nth(1))
            .expect("helper IR")
            .split("\ndefine ")
            .next()
            .expect("helper IR only");
        let helper_pops = helper_body.matches("call void @bork_arena_pop(").count();
        assert_eq!(
            helper_pops, 2,
            "early return and final return each pop:\n{ir}"
        );
        ret_blocks_contain_arena_pop(helper_body);
    }

    #[test]
    fn fallthrough_pops_nested_then_function_arena() {
        let ir = ir_of(
            "fun main() {\n    val a = 1\n    {\n        val b = 2\n    }\n    val c = 3\n}\n",
        );
        assert_eq!(ir.matches("call ptr @bork_arena_push()").count(), 1, "{ir}");
        assert_eq!(ir.matches("call void @bork_arena_pop(").count(), 1, "{ir}");
    }

    #[test]
    fn record_field_and_arena_ref_lower_to_arena_handles() {
        let ir = ir_of(
            "class Box { value: i32 }\n\
             fun main(): i32 {\n\
                 val item = Box(7)\n\
                 val reference: ArenaRef<Box> = item\n\
                 return item.value\n\
             }\n",
        );
        assert!(
            ir.contains("%bork.Box = type { i32 }"),
            "record layout:\n{ir}"
        );
        assert!(
            ir.contains("call ptr @bork_arena_alloc("),
            "record payload:\n{ir}"
        );
        assert!(
            ir.contains("call void @bork_ref_create_out("),
            "managed ref:\n{ir}"
        );
        assert!(ir.contains("getelementptr"), "field load:\n{ir}");
    }

    #[test]
    fn ref_field_assignment_stores_through_the_handle_helper() {
        let ir = ir_of(
            "class Node { next: ArenaRef<Node> }\n\
             fun main() {\n\
                 val a = Node(None)\n\
                 val b = Node(None)\n\
                 a.next = b\n\
             }\n",
        );
        assert!(ir.contains("call void @bork_ref_store_take_ptr("), "{ir}");
        assert!(!ir.contains("@llvm.memcpy"), "{ir}");
    }

    #[test]
    fn callee_lexical_arena_is_a_child_of_the_caller() {
        let ir = ir_of(
            "fun id(n: i32): i32 { return n }\n\
             fun main(): i32 { return id(7) }\n",
        );
        assert!(ir.contains("define internal i32 @bork.id(ptr"), "{ir}");
        assert!(ir.contains("call ptr @bork_arena_push_child("), "{ir}");
        assert_eq!(ir.matches("call ptr @bork_arena_push()").count(), 1, "{ir}");
    }

    #[test]
    fn returned_string_is_allocated_in_the_caller_sink() {
        let ir = ir_of(
            "fun make(): String { return \"ab\" }\n\
             fun main() {\n\
                 val s = make()\n\
                 println(s)\n\
             }\n",
        );
        assert!(
            ir.contains("define internal { ptr, i64 } @bork.make(ptr"),
            "{ir}"
        );
        let make = ir.split("@bork.make").nth(1).expect("make");
        assert!(
            make.contains("@bork_arena_alloc(ptr %1,"),
            "result bytes use the caller sink:\n{ir}"
        );
    }

    #[test]
    fn safe_navigation_observes_and_releases_before_the_value_is_used() {
        let ir = ir_of(
            "class Box { value: i32 }\n\
             fun main(): i32 {\n\
                 val item = Box(7)\n\
                 val reference: ArenaRef<Box> = item\n\
                 val n = reference?.value\n\
                 return n ?: 0\n\
             }\n",
        );
        assert_eq!(
            ir.matches("call void @bork_ref_observe_out(").count(),
            1,
            "{ir}"
        );
        assert!(
            ir.contains("call void @bork_ref_release_observation_ptr("),
            "{ir}"
        );
        assert_presence_drops_temporary_after_observe(&ir);
    }

    #[test]
    fn loop_local_ref_is_dropped_at_each_iteration() {
        let ir = ir_of(
            "class Node { value: i32 }\n\
             fun main() {\n\
                 val refs: [ArenaRef<Node>; 2] = [Node(1), Node(2)]\n\
                 for (i in 0..2) { val candidate = refs[i] }\n\
             }\n",
        );
        assert!(ir.contains("call ptr @bork_arena_reset("), "{ir}");
    }

    #[test]
    fn copy_only_instances_emit_no_drop_glue() {
        let ir = ir_of(
            "enum Shape { Dot(x: i32), Line(a: i32, b: i32) }\n\
             class Pair<A, B> { a: A\n b: B }\n\
             fun main() {\n\
                 val s = Shape.Dot(1)\n\
                 val p = Pair(1, 2)\n\
                 var v = Vec::<i32>()\n\
                 v.push(3)\n\
             }\n",
        );
        assert!(!ir.contains("bork.drop."), "{ir}");
        assert!(!ir.contains("bork_arena_register_glue"), "{ir}");
        assert!(!ir.contains("bork.trace."), "{ir}");
    }

    #[test]
    fn ref_payload_enum_and_ref_vec_get_exactly_one_glue_each() {
        let ir = ir_of(
            "class Node { id: i32 }\n\
             enum Slot { Empty, Held(node: ArenaRef<Node>) }\n\
             fun main() {\n\
                 val n = Node(1)\n\
                 val r: ArenaRef<Node> = n\n\
                 val s = Slot.Held(r)\n\
                 var v = Vec::<ArenaRef<Node>>()\n\
                 v.push(r)\n\
             }\n",
        );
        assert_eq!(ir.matches("define internal void @bork.drop.Slot(").count(), 1, "{ir}");
        assert_eq!(ir.matches("define internal void @bork.trace.Slot(").count(), 1, "{ir}");
        // Enum entries carry kind 5 and both glues, `Vec<Ref>` registers `BufRefs` (kind 2) with the buffer drop and no trace.
        assert!(ir.contains("call void @bork_arena_register_glue(ptr") && ir.contains("i32 5, ptr @bork.drop.Slot, ptr @bork.trace.Slot)"), "{ir}");
        assert!(ir.contains("i32 2, ptr @bork_buf_drop_refs, ptr null)"), "{ir}");
        // No codegen site registers an `Opaque` entry: an opaque entry would hide counted leases from the TE+ check.
        assert!(!ir.contains("@bork_arena_register_drop"), "{ir}");
    }

    #[test]
    fn ref_array_stores_use_element_glue() {
        let ir = ir_of(
            "class Box { value: i32 }\n\
             fun main() {\n\
                 val item = Box(7)\n\
                 val first: ArenaRef<Box> = item\n\
                 val refs = [first, None]\n\
                 val taken = refs[0]\n\
             }\n",
        );
        assert!(ir.contains("call void @bork_ref_store_take_ptr("), "{ir}");
        assert!(
            ir.contains("call void @bork_ref_clone_same_owner_out("),
            "{ir}"
        );
        assert!(!ir.contains("@llvm.memcpy"), "{ir}");
    }

    #[test]
    fn record_ref_array_field_copies_elements_into_the_owner_arena() {
        let ir = ir_of(
            "class Node { value: i32 }\n\
             class Holder { refs: [ArenaRef<Node>; 2] }\n\
             fun main() {\n\
                 val item = Node(7)\n\
                 val reference: ArenaRef<Node> = item\n\
                 val refs = [reference, None]\n\
                 val holder = Holder(refs)\n\
             }\n",
        );
        assert!(
            ir.matches("call void @bork_ref_clone_same_owner_out(")
                .count()
                >= 2,
            "{ir}"
        );
        assert!(
            ir.matches("call void @bork_ref_store_take_ptr(").count() >= 2,
            "{ir}"
        );
    }

    #[test]
    fn record_string_field_copies_bytes_into_the_owner_arena() {
        let ir = ir_of(
            "class Box { text: String }\n\
             fun main() {\n\
                 val source = \"source\"\n\
                 val box = Box(source)\n\
             }\n",
        );
        assert!(ir.contains("call ptr @bork_arena_alloc("), "{ir}");
        assert!(ir.contains("@llvm.memcpy"), "{ir}");
    }

}
