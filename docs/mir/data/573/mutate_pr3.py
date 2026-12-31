"""mutate_pr3.py [number..]: #573 PR 3 typed diagnostic mutations (61 from plan §11, plus 71-76).
Each mutation must turn its named test FAILED (never a compile error or timeout).
Run in the root of a worktree whose tracked files are committed, under scripts/guarded.sh:
  LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu scripts/guarded.sh python3 docs/mir/data/573/mutate_pr3.py
Runs sequentially in target/mutate_pr3/0 reusing target/ci when present."""
import os, pathlib, re, signal, subprocess, sys

ROOT, WORK, LIMIT = pathlib.Path.cwd(), pathlib.Path.cwd() / "target/mutate_pr3/0", 420
SF = "src/mir/safepoint.rs"
VF = "src/mir/verify.rs"
EM = "src/mir/emit.rs"

MIXED = "mir::safepoint_diag_tests::mixed_errors_stay_internal_regardless_of_order_and_independent_of_text"
HOME = "mir::safepoint_diag_tests::lifted_closure_env_home_is_env_lifetime_while_invalid_home_local_stays_internal"
BOUNDS = "mir::safepoint_diag_tests::located_span_and_source_bounds_never_fabricate_or_leak_prelude_spans"
CERT = "mir::safepoint_diag_tests::certification_and_placement_errors_stay_internal_and_beat_env_lifetime"
EMIT = "mir::safepoint_diag_tests::env_lifetime_emits_diagnostic_without_internal_error_and_blocks_lowering"
ADDR = "mir::lease::addressed_tests::addressed_local_env_emits_typed_env_lifetime_with_user_name"
LEGACY = "mir::lease::addressed_tests::env_lifetime_stays_visible_in_legacy_into_parts_phase_b_reuse_and_rollback"
CROSS = "mir::safepoint_diag_tests::cross_body_stale_c5_beats_later_env_lifetime"
SAME = "mir::safepoint_diag_tests::env_home_env_lifetime_does_not_hide_internal_errors_in_same_body"
VERIFY_WITH = "mir::safepoint_diag_tests::verify_with_and_verify_executable_with_keep_env_lifetime_verdict"
AD = "src/mir/lease/addressed.rs"
CT = "src/mir/lease/certify.rs"
CG = "src/codegen/mod.rs"
LS = "src/mir/lease.rs"

MUTATIONS = [
    (61, "mixed error shown as user refusal (all -> any)", SF,
     "!self.errors.is_empty() && self.errors.iter().all(|e| e.kind == VerifyKind::EnvLifetime)",
     "!self.errors.is_empty() && self.errors.iter().any(|e| e.kind == VerifyKind::EnvLifetime)",
     MIXED),
    (71, "structural home(l) reclassified as EnvLifetime", VF,
     "self.err(Some(BlockId(bi as u32)), Some(si), format!(\"env home: `home(_{})` is not a variable captured by address or in the environment\", l.0));",
     "self.err_env(Some(BlockId(bi as u32)), Some(si), format!(\"env home: `home(_{})` is not a variable captured by address or in the environment\", l.0), \"bad\");",
     HOME),
    (72, "prelude body allowed to leak span into user source", SF,
     "let span = if !in_user_source {",
     "let span = if false && !in_user_source {",
     BOUNDS),
    (73, "located_span fabricates 0..0 instead of None", SF,
     "std::iter::once(own).chain(later).find_map(nonempty)",
     "std::iter::once(own).chain(later).find_map(nonempty).or(Some(Span::default()))",
     BOUNDS),
    (74, "check_body masks Internal placement/SP error behind EnvLifetime", SF,
     "if !sp_errs.is_empty() {",
     "if false && !sp_errs.is_empty() {",
     CERT),
    (75, "into_diagnostic reports first error instead of first Internal on mixed", SF,
     "match self.errors.iter().find(|e| e.kind == VerifyKind::Internal).or(self.errors.first())",
     "match self.errors.first()",
     MIXED),
    (76, "emit_mir panics on EnvLifetime-only rejection", EM,
     "if r.is_env_lifetime_only() {",
     "if false && r.is_env_lifetime_only() {",
     EMIT),
    (77, "check_body masks Internal C5 error behind EnvLifetime", SF,
     "        if let Some(u) = c5 {\n            let mut errs = vec![cert_error(u.to_string(), u.at)];",
     "        if let Some(u) = c5.filter(|_| false) {\n            let mut errs = vec![cert_error(u.to_string(), u.at)];",
     CERT),
    (78, "addressed.rs local env reported as Internal instead of EnvLifetime", AD,
     "                    self.push_env_err(\n                        si,\n                        format!(\"Conf: a closure environment from a local region is stored in `_{}`, a variable of the caller\", l.0),\n                        note,\n                    );",
     "                    _rep(si, format!(\"Conf: a closure environment from a local region is stored in `_{}`, a variable of the caller\", l.0));",
     ADDR),
    (79, "LocallyChecked::into_parts drops env_found", CT,
     "        if !self.env_found.is_empty() {",
     "        if false && !self.env_found.is_empty() {",
     LEGACY),
    (80, "verify_with_contracts returns EnvLifetime before earlier stale C5", SF,
     "            if !r.is_env_lifetime_only() {\n                return Err(r);\n            }",
     "            if true || !r.is_env_lifetime_only() {\n                return Err(r);\n            }",
     CROSS),
    (81, "check_body short-circuits on env home EnvLifetime hiding Internal errors", SF,
     "    if errors.iter().any(|e| e.kind == VerifyKind::Internal) {",
     "    if !errors.is_empty() {",
     SAME,
     "PR 4 moved EnvLifetime judgment out of check_env_homes into lease::envs (verify.rs:355 is the only err_env call, gated on run_lease=true, so check_structure emits only Internal); same-body non-masking is enforced at safepoint.rs:358-375 (guarded by #74, #77, and env_home_env_lifetime_does_not_hide_internal_errors_in_same_body)"),
    (82, "unmatched function name treated as user source", SF,
     "functions.iter().find(|f| f.name == name).is_some_and(|f| f.source.is_none())",
     "functions.iter().find(|f| f.name == name).is_none_or(|f| f.source.is_none())",
     BOUNDS),
    (83, "located_span fabricates terminator span on invalid stmt index", SF,
     "            let own = block.stmts.get(si)?.span;",
     "            let own = block.stmts.get(si).map(|s| s.span).unwrap_or_default();",
     BOUNDS),
    (84, "emit_checked drops diag_source when debug is false", CG,
     "llvm::emit_module_from_with_diag_source(context, &mono, &tcx, debug, source.map(|s| s.text), bodies)",
     "llvm::emit_module_from_with_diag_source(context, &mono, &tcx, debug, debug.map(|(t, _)| t), bodies)",
     EMIT),
    (85, "lease::check_typed drops env_found in verify_with", LS,
     "pub(super) fn check_typed(body: &Body, tcx: &TyCtx, sums: &Summaries) -> Result<(Found, EnvFound), certify::Uncertified> {\n    let (found, env, _) = run_certified(body, tcx, None, sums, sums.effects.contains_key(&body.name), false, false)?.into_typed_parts();\n    Ok((found, env))\n}",
     "pub(super) fn check_typed(body: &Body, tcx: &TyCtx, sums: &Summaries) -> Result<(Found, EnvFound), certify::Uncertified> {\n    let (found, _env, _) = run_certified(body, tcx, None, sums, sums.effects.contains_key(&body.name), false, false)?.into_typed_parts();\n    Ok((found, Vec::new()))\n}",
     VERIFY_WITH),
]


def kill_group(proc):
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    try:
        proc.wait(timeout=5)
        return
    except subprocess.TimeoutExpired:
        pass
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.wait()


def run(test):
    env = dict(os.environ, CARGO_TARGET_DIR=str(WORK / "target"), CARGO_BUILD_JOBS="2")
    cmd = ["cargo", "test", "--profile", "ci", "--features", "codegen", "--lib", "--", "--exact", test]
    proc = subprocess.Popen(cmd, cwd=WORK, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True)
    try:
        out, err = proc.communicate(timeout=LIMIT)
    except subprocess.TimeoutExpired:
        kill_group(proc)
        return "timeout", ""
    said = re.search(rf"^test {re.escape(test)} \.\.\. (\w+)", out, re.M)
    if said:
        return said.group(1), out + err
    return "no result: " + "\n".join(l for l in err.splitlines() if l.startswith("error"))[:300], ""


def main():
    picked = {int(a) for a in sys.argv[1:]}
    chosen = [m for m in MUTATIONS if not picked or m[0] in picked]
    WORK.mkdir(parents=True, exist_ok=True)
    archive = subprocess.run(["git", "archive", "HEAD"], check=True, cwd=ROOT, capture_output=True).stdout
    subprocess.run(["tar", "-x", "-m", "-C", str(WORK)], input=archive, check=True)
    if (ROOT / "target/ci").exists() and not (WORK / "target/ci").exists():
        (WORK / "target").mkdir(exist_ok=True)
        subprocess.run(["cp", "-a", "--reflink=auto", str(ROOT / "target/ci"), str(WORK / "target/")], check=True)

    ok_all = True
    seen = []
    for *_, test, in [m[:6] for m in chosen]:
        if test not in seen:
            seen.append(test)
            said, _ = run(test)
            ok = said == "ok"
            ok_all &= ok
            print(f"0 {'ok' if ok else 'FAIL'}: baseline {test}: {said}")
    if not ok_all:
        sys.exit(1)

    for mid, name, file, old, new, test, *equiv in chosen:
        path = WORK / file
        source = path.read_text()
        assert source.count(old) == 1, f"{mid}: expected 1 match, found {source.count(old)}"
        try:
            path.write_text(source.replace(old, new))
            said, out = run(test)
        finally:
            path.write_text(source)
        if said == "FAILED":
            print(f"{mid} caught: {name}: {said}")
        elif said == "ok" and equiv:
            print(f"{mid} equivalent: {name}: {said} ({equiv[0]})")
        else:
            ok_all = False
            print(f"{mid} NOT CAUGHT: {name}: {said}")
    sys.exit(not ok_all)


main()
