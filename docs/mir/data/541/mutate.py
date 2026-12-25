"""mutate.py WORK_DIR [WORD] : every part of #541 taken out or turned around, one at a time, on copies of the compiler without LLVM, three side by side. A mutation counts as
caught only if the mutant compiled, tests started and one of them failed; the tests of the first group that caught it are named. WORD: only the mutations with it in
their name. Repo root, under scripts/guarded.sh. Exit 1 if one is not caught. WORK_DIR takes 2 GB and belongs on a disk."""
import concurrent.futures as cf, filecmp, os, queue, re, shutil, subprocess, sys
H, T, E, M, V, B = 'src/hir/resolve.rs', 'src/typeck/mod.rs', 'src/typeck/expr/mod.rs', 'src/mono.rs', 'src/mir/verify.rs', 'src/mir/build/refs.rs'
SETTLE = '    crate::hir::rewrite(&mut body, &mut |ty| ty, &mut |e| e.settle_use(env.tcx));\n'
READ, MOVE = 'UseKind::Local | UseKind::Shared => *use_kind = UseKind::RefCopy,', 'UseKind::Move | UseKind::Promote => *use_kind = UseKind::RefMove,'
REST = 'UseKind::Copy | UseKind::Borrow | UseKind::RefCopy | UseKind::RefMove => {}'
CLONE = '                self.stmt(StmtKind::Ref(RefOp::Clone { dst: Place::local(dst), src: Operand::Copy(place) }), span, Some(e.id));\n                Ok(Operand::Copy(Place::local(dst)))\n'
RESOLVE = '    crate::hir::resolve_types(&mut body, &mut settle);\n'
MUTATIONS = [
    # When it is decided
    ('settle_body decides nothing', [(T, SETTLE, '')]),
    ('the bug of #541: decided where the name is checked, and never again', [(T, SETTLE, ''), (E, '    env.expr_at(ident(use_kind), ty, span)\n}', '    let mut e = env.expr_at(ident(use_kind), ty, span);\n    e.hir.settle_use(env.tcx);\n    e\n}')]),
    ('settle_body decides before the types are there', [(T, RESOLVE, '    crate::hir::rewrite(&mut body, &mut |ty| ty, &mut |e| e.settle_use(tcx));\n    let mut settle = |ty: TyId| infcx.resolve(tcx, ty).unwrap();\n'+RESOLVE), (T, SETTLE, '')]),
    ('the monomorphization decides nothing', [(M, '            e.settle_use(tcx);\n', '')]),
    # What is decided
    ('a move is left out', [(H, MOVE, 'UseKind::Promote => *use_kind = UseKind::RefMove,\n                UseKind::Move => {}')]),
    ('a read is left out', [(H, READ, 'UseKind::Local | UseKind::Shared => {}')]),
    ('a read of a val is left out', [(H, READ, 'UseKind::Local => *use_kind = UseKind::RefCopy,\n                UseKind::Shared => {}')]),
    ('a read of a var is left out', [(H, READ, 'UseKind::Shared => *use_kind = UseKind::RefCopy,\n                UseKind::Local => {}')]),
    ('a read moves', [(H, READ, 'UseKind::Local | UseKind::Shared => *use_kind = UseKind::RefMove,')]),
    ('a move copies', [(H, MOVE, 'UseKind::Promote => *use_kind = UseKind::RefMove,\n                UseKind::Move => *use_kind = UseKind::RefCopy,')]),
    ('a promote is left out', [(H, MOVE, 'UseKind::Move => *use_kind = UseKind::RefMove,\n                UseKind::Promote => {}')]),
    ('a promote copies', [(H, MOVE, 'UseKind::Move => *use_kind = UseKind::RefMove,\n                UseKind::Promote => *use_kind = UseKind::RefCopy,')]),
    ('a borrow clones', [(H, REST, 'UseKind::Borrow => *use_kind = UseKind::RefCopy,\n                UseKind::Copy | UseKind::RefCopy | UseKind::RefMove => {}')]),
    ('a second decision turns a move into a copy', [(H, REST, 'UseKind::RefMove => *use_kind = UseKind::RefCopy,\n                UseKind::Copy | UseKind::Borrow | UseKind::RefCopy => {}')]),
    ('only Ref is a reference', [(H, 'tcx.is_handle_clone(self.ty)', 'tcx.is_adap_ref(self.ty)')]),
    ('only ArenaRef is a reference', [(H, 'tcx.is_handle_clone(self.ty)', 'tcx.is_arena_ref(self.ty)')]),
    ('every type is a reference', [(H, 'tcx.is_handle_clone(self.ty)', '{ let _ = tcx; true }')]),
    ('what the program asked for is lost: a move', [(E, 'if matches!(requested, UseKind::Move | UseKind::Promote | UseKind::Borrow) {', 'if matches!(requested, UseKind::Promote | UseKind::Borrow) {')]),
    ('what the program asked for is lost: a borrow', [(E, 'if matches!(requested, UseKind::Move | UseKind::Promote | UseKind::Borrow) {', 'if matches!(requested, UseKind::Move | UseKind::Promote) {')]),
    # The operations it leads to
    ('the clone is missing', [(B, CLONE, '                let _ = dst;\n                Ok(Operand::Copy(place))\n')]),
    ('the clone is made twice, and one is dropped again', [(B, CLONE, '                let twice = self.temp(e.ty);\n                self.stmt(StmtKind::Ref(RefOp::Clone { dst: Place::local(twice), src: Operand::Copy(place.clone()) }), span, Some(e.id));\n                self.stmt(StmtKind::Ref(RefOp::Drop(Operand::Move(Place::local(twice)))), span, Some(e.id));\n'+CLONE)]),
    ('the move leaves the variable as it is', [(B, '                self.stmt(StmtKind::Ref(RefOp::MoveOut { dst: Place::local(dst), src: place }), span, Some(e.id));\n                Ok(Operand::Copy(Place::local(dst)))\n', '                let _ = dst;\n                Ok(Operand::Move(place))\n')]),
    # The verifier
    ('verifier: statements are not asked', [(V, '                    self.check_takes(b, Some(si), stmt_takes(&s.kind));\n', '                    let _ = stmt_takes(&s.kind);\n')]),
    ('verifier: calls are not asked (the MIR of the issue)', [(V, '            self.check_takes(b, None, term_takes(&term.kind));\n', '            let _ = term_takes(&term.kind);\n')]),
    ('verifier: a move of the variable itself is fine', [(V, '!(moved && self.is_ref_local(p, &[LocalKind::Temp]))', '!(moved && p.is_bare() || self.is_ref_local(p, &[LocalKind::Temp]))')]),
    ('verifier: any use of a temporary is fine', [(V, '!(moved && self.is_ref_local(p, &[LocalKind::Temp]))', '!{ let _ = moved; self.is_ref_local(p, &[LocalKind::Temp]) }')]),
    ('verifier: a variable is as good as a temporary', [(V, '!(moved && self.is_ref_local(p, &[LocalKind::Temp]))', '!(moved && self.is_ref_local(p, &[LocalKind::Temp, LocalKind::Val, LocalKind::Var, LocalKind::Arg]))')]),
    ('verifier: a closure call is not asked', [(V, 'TermKind::Call { args, .. } | TermKind::CallClosure { args, .. } => args.iter().filter_map(|a| take("a call", a))', 'TermKind::Call { args, .. } => args.iter().filter_map(|a| take("a call", a))')]),
    ('verifier: only a closure call is asked', [(V, 'TermKind::Call { args, .. } | TermKind::CallClosure { args, .. } => args.iter().filter_map(|a| take("a call", a))', 'TermKind::CallClosure { args, .. } => args.iter().filter_map(|a| take("a call", a))')]),
    *[(f'verifier: {what} is not asked', [(V, f'one("{what}", {v})', f'{{ let _ = {v}; Vec::new() }}')]) for what, v in (('an assignment', 'v'), ('a store', 'value'), ('a rehome', 'value'), ('a drop', 'value'), ('a count', 'value'))],
    ('verifier: an assignment to a field is not asked', [(V, 'StmtKind::Assign(_, Rvalue::Use(v)) => one', 'StmtKind::Assign(d, Rvalue::Use(v)) if d.is_bare() => one')]),
    ('verifier: a comparison is not asked', [(V, 'take("a comparison", lhs).into_iter().chain(take("a comparison", rhs)).collect()', '{ let _ = (lhs, rhs); Vec::new() }')]),
    ('verifier: a slot store is not asked', [(V, 'args.get(2).and_then(|v| take("a slot store", v)).into_iter().collect()', '{ let _ = args; Vec::new() }')]),
    ('verifier: a capture the environment owns is not asked', [(V, '.filter(|(_, owned)| **owned)', '.filter(|(_, owned)| **owned && false)')]),
    ('verifier: a capture it does not own is asked', [(V, '.filter(|(_, owned)| **owned)', '.filter(|(_, owned)| **owned || true)')]),
    # The work
    ('work: a body is walked for every variable of the solver', [(T, SETTLE, '    for _ in 0..env.node_tys.len().max(1) {\n    '+SETTLE+'    }\n')]),
    ('work: an instance is decided twice', [(M, '            e.settle_use(tcx);\n', '            e.settle_use(tcx);\n            e.settle_use(tcx);\n')]),
    ('work: an operand is looked at for every statement of its block', [(V, 'self.check_takes(b, Some(si), stmt_takes(&s.kind));', 'block.stmts.iter().take(1 + si / 50).for_each(|_| self.check_takes(b, Some(si), stmt_takes(&s.kind)));')]),
]
GROUPS = [['--test', 'late_types'], ['--lib', 'hir::resolve'], ['--lib', 'typeck::tests::reference'], ['--lib', 'mir::lease::scale_tests::an_operand'], ['--lib', 'mir::tests']]
# No debug information: a third of the time and of the disk.
ENV = {**os.environ, 'CARGO_PROFILE_DEV_DEBUG': '0', 'CARGO_PROFILE_TEST_DEBUG': '0'}
class Broken(Exception): pass

def edited(edits):
    """The files with the edits made, each in one place outside the tests."""
    text = {}
    for path, old, new in edits:
        t = text.get(path) or open(path).read(); i = t.find('\n#[cfg(test)]\nmod tests {'); i = len(t) if i < 0 else i
        if t[:i].count(old) != 1: raise Broken(f'{t[:i].count(old)} places for {old[:60]!r}')
        text[path] = t[:i].replace(old, new)+t[i:]
    return text

def tests(text):
    w = idle.get()
    try:
        for path in text: open(f'{work}/{w}/{path}', 'w').write(text[path])
        for group in GROUPS:
            r = subprocess.run(['timeout', '200', 'cargo', 'test', '--offline', *group], cwd=f'{work}/{w}', capture_output=True, text=True, env=ENV); out = r.stdout+r.stderr
            failed = re.findall(r'^test (\S+) \.\.\. FAILED', out, re.M)
            if r.returncode == 124: raise Broken('timed out')
            if not re.search(r'^running [1-9]\d* tests?$', out, re.M) or bool(r.returncode) != bool(failed): raise Broken(out[-1500:])
            if failed: return failed
        return []
    finally: [shutil.copy(path, f'{work}/{w}/{path}') for path in text]; idle.put(w)

def one(mutation):
    what, edits = mutation
    try: failed = tests(edited(edits))
    except Broken as e: return f'{what}: BROKEN, it says nothing: {e}'
    return f'{what}: '+('caught by '+', '.join(sorted({x.split('::')[-1] for x in failed})) if failed else 'NOT CAUGHT')

work = os.path.abspath(sys.argv[1]); chosen = [m for m in MUTATIONS if ''.join(sys.argv[2:3]) in m[0]] or sys.exit('FAIL: no such mutation')
files = subprocess.run(['git', 'ls-files', '-co', '--exclude-standard'], capture_output=True, text=True, check=True).stdout.split('\n')[:-1]
idle, W = queue.Queue(), 3
for w in range(W):
    for f in files:
        if f.startswith('docs/') or not os.path.exists(f): continue
        os.makedirs(os.path.dirname(f'{work}/{w}/{f}'), exist_ok=True)
        # A link to the checkout's own file would have the mutation written there.
        if os.path.exists(f'{work}/{w}/{f}') and os.path.samefile(f, f'{work}/{w}/{f}'): sys.exit(f'FAIL: {work}/{w}/{f} is the file of the checkout')
        # Only what differs, and with the time of now: an older time would hide from cargo that a mutation of an earlier run was taken back.
        if not os.path.exists(f'{work}/{w}/{f}') or not filecmp.cmp(f, f'{work}/{w}/{f}', shallow=False): shutil.copy(f, f'{work}/{w}/{f}')
    idle.put(w)
out = []
with cf.ThreadPoolExecutor(W) as pool:
    # Without a mutation everything passes; this also builds the copies.
    if failed := [f for f in pool.map(lambda _: tests({}), range(W)) if f]: sys.exit(f'FAIL without a mutation: {failed}')
    for line in pool.map(one, chosen): out.append(line); print(line, flush=True)
bad = sum(': caught by ' not in x for x in out); print(f'{len(out)-bad} of {len(out)} caught'); sys.exit(1 if bad else 0)
