"""Mutations of `create_lease`, one at a time on copies of the runtime crate, four copies side by side. usage: mutate.py WORK_DIR  (from the repo root)
First the tests of this change (`create_tests`); what they miss goes through all unit tests. D: with the lease ledger."""
import concurrent.futures as cf, queue, re, shutil, subprocess, sys
A, R = 'arena.rs', 'refs.rs'
M = [
    ('performance', '', 'a redundant lookup of the source comes back', R, '    let (kind, lease) = create_lease(', '    assert_eq!(state_of(source), ArenaState::Alive);\n    let (kind, lease) = create_lease('),
    ('performance', '', 'the target is always looked up again', A, "        let in_d = matches!(owner, LeaseOwner::Dynamic(_));\n        let edge", "        to = control_mut(&mut runtime.controls, target);\n        let in_d = matches!(owner, LeaseOwner::Dynamic(_));\n        let edge"),
    ('performance', '', 'one level of parents is walked through the table', A, '        if depth > target_depth + 1 {', '        if depth > target_depth {'),
    ('correctness', '', 'owner == target is counted as a lease', A, '        if source == target {\n            if adaptive {', '        if source == target && adaptive {\n            if adaptive {'),
    ('correctness', '', 'owner == target skips I5\'', A, '            if adaptive {\n                check_adaptive_target(from.mode);\n            }\n            return', '            return'),
    ('correctness', '', 'the lease is not counted', A, '        add_strong(to, &mut runtime.policy, &mut runtime.last_edge, &mut runtime.owner_hint, edge);\n', '        let _ = (&to, edge);\n'),
    ('correctness', '', 'the weak lease is not counted', A, '                add_weak_target(to);\n', '                let _ = &to;\n'),
    ('correctness', '', 'a dying source is accepted', A, '        assert_eq!(from.state, ArenaState::Alive);\n', ''),
    ('correctness', '', 'a dying target is accepted', A, '        assert_eq!(to.state, ArenaState::Alive);\n', ''),
    ('correctness', '', 'an adaptive target is not checked', A, '            check_adaptive_target(to.mode);\n', ''),
    ('correctness', '', 'the walk goes one level too far', A, '            if ancestor_at(&runtime.controls, above, depth - 1, target_depth)', '            if ancestor_at(&runtime.controls, above, depth, target_depth)'),
    ('correctness', '', 'the walk stops one level early', A, '    for _ in to..from {', '    for _ in to + 1..from {'),
    ('correctness', '', 'the parent is not taken for an ancestor', A, '        } else if depth > target_depth && above == Some(target) {', '        } else if depth > target_depth && above.is_none() {'),
    ('correctness', '', 'a backward edge does not open the gate', A, '                runtime.open_gate();\n                to =', '                to ='),
    ('correctness', '', 'the work the gate seeds is not published', A, '            collector::sync_pending_of(self);\n', ''),
    ('correctness', '', 'the gate is published only if the policy has work (EAGER is not)', A, '            collector::sync_pending_of(self);\n', '            if accepted {\n                collector::sync_pending_of(self);\n            }\n'),
    ('correctness', '', 'the epoch moves only for a lease that is created', A, "    let external = ();\n    let LeaseOwner::Dynamic(o) = owner else { return (external, false) };", "    let external = ();\n    if mode == ArenaMode::DynamicScoped || mode == ArenaMode::Lexical {\n        return (external, false);\n    }\n    let LeaseOwner::Dynamic(o) = owner else { return (external, false) };"),
    ('correctness', '', 'a backward edge is not counted', A, '            runtime.adaptive_backward = runtime\n                .adaptive_backward\n                .checked_add(1)', '            runtime.adaptive_backward = runtime\n                .adaptive_backward\n                .checked_add(0)'),
    ('correctness', '', 'Conf is not checked', A, '            check_confined(runtime, owner, parent);\n            to =', '            let _ = parent;\n            to ='),
    ('correctness', '', 'a lexical owner raises the bound on internal leases', A, '        let edge = slot.filter(|_| in_d)', '        let edge = slot.filter(|_| true)'),
    ('correctness', '', 'the edge of an owner in D is not noted', A, '        let edge = slot.filter(|_| in_d)', '        let edge = slot.filter(|_| !in_d)'),
    ('correctness', '', 'the epoch does not see a new edge', A, '    epoch::changed(epoch::Hook::Attribute);\n', ''),
    ('correctness', '', 'the certificate does not see the count', A, '    policy.note_rc(id, before, control.strong_count);\n}', '}'),
    ('correctness', 'D', 'the ledger takes a backward edge for an ordered one', A, 'LeaseOrigin::Back) => debug::ledger::LeaseClass::AdaptiveBackward', 'LeaseOrigin::Back) => debug::ledger::LeaseClass::Ordered'),
    ('correctness', 'D', 'the ledger is not told of the lease', R, '    if let Some((class, _)) = lease {', '    if let Some((class, true)) = lease {'),
    ('correctness', 'D', 'the audit does not count a handle that escapes its scope', A, 'debug::ledger::bump(|c| c.scoped_escape += 1);', 'debug::ledger::bump(|_| ());'),
    ('correctness', 'D', 'the audit does not name I5\'', A, "    if mode != ArenaMode::DynamicFree {\n        debug::ledger::violation(\"I5'\");\n    }\n    assert!(mode == ArenaMode::DynamicFree, \"I5': an adaptive", "    assert!(mode == ArenaMode::DynamicFree, \"I5': an adaptive"),
]
work, src = sys.argv[1], 'crates/bork_runtime'; idle = queue.Queue()
for w in range(4):
    shutil.rmtree(f'{work}/{w}/rt', ignore_errors=True); shutil.copytree(src, f'{work}/{w}/rt', ignore=shutil.ignore_patterns('target')); open(f'{work}/{w}/rt/Cargo.toml', 'a').write('\n[workspace]\n'); idle.put(w)
def one(m):
    group, debug, what, file, old, new = m; w = idle.get()
    try:
        path = f'{work}/{w}/rt/src/{file}'; text = open(f'{src}/src/{file}').read()
        if old: assert text.count(old) == 1, (what, text.count(old))
        open(path, 'w').write(text.replace(old, new) if old else text); note = 'passes'
        for scope in (['--lib', 'create_tests'], ['--test', 'lease_audit'] if debug else ['--lib']):
            r = subprocess.run(['cargo', 'test', '-j1', '--offline', *(['--features', 'debug-runtime'] if debug else []), *scope, '--', '--test-threads=4'], cwd=f'{work}/{w}/rt', capture_output=True, text=True, timeout=300); out = r.stdout+r.stderr
            # Only a failure of started tests counts; anything else (no compile, no cargo) stops the run.
            if r.returncode and not re.search(r'^running \d+ tests?$', out, re.M): raise RuntimeError(f'{what}: the tests did not start\n{out[-1500:]}')
            named = sorted(set(re.findall(r'^test (\S+) .*\.\.\. FAILED', out, re.M)))
            if r.returncode: note = 'caught by '+(', '.join(n.split('::')[-1] for n in named[:3]) or 'an abort of the test process')+(' ...' if len(named) > 3 else '')+('' if 'create_tests' in scope else ' (other tests)'); break
        open(path, 'w').write(text); return f'{group} | {"debug" if debug else "ordinary"} | {what} | {note}', bool(old) and note == 'passes'
    finally: idle.put(w)
control = one(('control', '', '(no mutation)', A, '', ''))
if not control[0].endswith('| passes'): sys.exit(f'the unchanged runtime fails: {control[0]}')
with cf.ThreadPoolExecutor(4) as ex: rows = [control]+list(ex.map(one, M))
print('\n'.join(r for r, _ in rows)); print('survived:', sum(s for _, s in rows), 'of', len(M))
