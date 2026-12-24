"""Mutations of the membership in D, one at a time on copies of the runtime crate, four copies side by side. usage: mutate.py WORK_DIR  (from the repo root)
First the tests of this change (`membership_tests`); what they miss goes through all unit tests. D: with the lease ledger."""
import concurrent.futures as cf, queue, re, shutil, subprocess, sys
A, P, D = 'arena.rs', 'arena/policy.rs', 'arena/destroy_set.rs'
SEEDS = 'let mut ctls: Vec<_> = seed.ids.iter().map(|id| in_d(controls, id)).collect();'
M = [
    ('performance', '', 'an event looks D up again', P, '        let member = is_dynamic(mode);\n', '        let member = self.members.as_ref().is_some_and(|d| d.pos.contains_key(&id));\n'),
    ('performance', '', 'a target is looked up in D and in the controls', P, '                            d?;\n', '                            d.filter(|d| d.pos.contains_key(&tid))?;\n'),
    ('performance', '', 'a candidate is looked up in D and in the controls', P, SEEDS, 'let mut ctls: Vec<_> = seed.ids.iter().map(|id| in_d(controls, id).filter(|_| members.pos.contains_key(id))).collect();'),
    ('correctness', '', 'a dead arena counts as a member', P, 'controls.get(id).filter(|c| c.state == ArenaState::Alive && is_dynamic(c.mode))', 'controls.get(id).filter(|c| is_dynamic(c.mode))'),
    ('correctness', '', 'a lexical arena counts as a member', P, 'controls.get(id).filter(|c| c.state == ArenaState::Alive && is_dynamic(c.mode))', 'controls.get(id).filter(|c| c.state == ArenaState::Alive)'),
    ('correctness', '', 'a scoped arena does not count as a member', P, 'controls.get(id).filter(|c| c.state == ArenaState::Alive && is_dynamic(c.mode))', 'controls.get(id).filter(|c| c.state == ArenaState::Alive && c.mode == ArenaMode::DynamicFree)'),
    ('correctness', '', 'an event of a lexical owner is accepted', P, '        let member = is_dynamic(mode);\n', '        let member = mode != ArenaMode::DomainRoot;\n'),
    ('correctness', '', 'an event of a scoped arena is lost', P, '        let member = is_dynamic(mode);\n', '        let member = mode == ArenaMode::DynamicFree;\n'),
    ('correctness', '', 'E1 comes with the mode of another arena', A, 'on_decrement_nonzero(&mut runtime.policy, id, mode)', 'on_decrement_nonzero(&mut runtime.policy, id, ArenaMode::Lexical)'),
    ('correctness', '', 'a new scoped arena does not join D', P, '        if let (Some(m), true) = (self.members.as_mut(), is_dynamic(mode)) {', '        if let (Some(m), true) = (self.members.as_mut(), mode == ArenaMode::DynamicFree) {'),
    ('correctness', '', 'the gate forgets the scoped arenas', P, '            if c.state == ArenaState::Alive && is_dynamic(c.mode) {\n                m.insert(id);', '            if c.state == ArenaState::Alive && c.mode == ArenaMode::DynamicFree {\n                m.insert(id);'),
    ('correctness', '', 'the gate takes dead arenas in', P, '            if c.state == ArenaState::Alive && is_dynamic(c.mode) {\n                m.insert(id);', '            if is_dynamic(c.mode) {\n                m.insert(id);'),
    ('correctness', '', 'an arena that dies by its count stays in D', A, '        RUNTIME.with(|runtime| policy::CyclePolicy::on_destroy(&mut runtime.borrow_mut().policy, id));\n', ''),
    ('correctness', '', 'collected arenas stay in D', D, '            policy::CyclePolicy::on_destroy(&mut runtime.policy, id);\n', '            let _ = (&mut runtime, id);\n'),
    ('correctness', '', 'a Full skips a member it cannot find', P, '                let c = in_d(controls, &id).ok_or(PolicyError::StaleMember(id.as_usize()))?;\n', '                let Some(c) = in_d(controls, &id).or_else(|| ctls.last().copied()) else { return Err(PolicyError::StaleMember(id.as_usize())) };\n'),
    ('correctness', '', 'the controls get out of step with S when a candidate is gone', P, '                        ctls.swap_remove(i);\n', '                        ctls.remove(i);\n'),
    ('correctness', '', 'only the last candidate that is gone is taken out', P, '                        ctls.swap_remove(i);\n', '                        ctls.swap_remove(i);\n                        break;\n'),
    ('correctness', '', 'a candidate that is gone leaves the batch but not the controls', P, '                        ctls.swap_remove(i);\n', '                        let last = ctls.len() - 1;\n                        ctls[i] = ctls[last];\n'),
    ('correctness', '', 'the controls get out of step with S when a target is found', P, '                            ctls.push(c);\n', '                            ctls.insert(0, c);\n'),
    ('correctness', '', 'nobody compares D with the control', P, '        assert_eq!(d.pos.contains_key(&id), member, ', '        assert_eq!(d.pos.contains_key(&id) || true, member || true, '),
    ('correctness', '', 'the end of a lexical arena is not compared', A, '        RUNTIME.with(|runtime| runtime.borrow().policy.check_member(id, false));\n', '        let _ = id;\n'),
    ('correctness', '', 'the end of a member is not compared', P, '        self.check_member(id, true);\n', ''),
    ('correctness', 'D', 'the analysis does not compare D with the controls', P, '        if missing || live != full_d.ids.len() {', '        if (missing || live != full_d.ids.len()) && live == usize::MAX {'),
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
        for scope in (['--lib', 'membership_tests'], ['--lib']):
            r = subprocess.run(['cargo', 'test', '-j1', '--offline', *(['--features', 'debug-runtime'] if debug else []), *scope, '--', '--test-threads=4'], cwd=f'{work}/{w}/rt', capture_output=True, text=True, timeout=300); out = r.stdout+r.stderr
            # Only a failure of started tests counts; anything else (no compile, no cargo) stops the run.
            if r.returncode and not re.search(r'^running \d+ tests?$', out, re.M): raise RuntimeError(f'{what}: the tests did not start\n{out[-1500:]}')
            named = sorted(set(re.findall(r'^test (\S+) .*\.\.\. FAILED', out, re.M)))
            if r.returncode: note = 'caught by '+(', '.join(n.split('::')[-1] for n in named[:3]) or 'an abort of the test process')+(' ...' if len(named) > 3 else '')+('' if 'membership_tests' in scope else ' (other tests)'); break
        open(path, 'w').write(text); return f'{group} | {"debug" if debug else "ordinary"} | {what} | {note}', bool(old) and note == 'passes'
    finally: idle.put(w)
control = one(('control', '', '(no mutation)', A, '', ''))
if not control[0].endswith('| passes'): sys.exit(f'the unchanged runtime fails: {control[0]}')
with cf.ThreadPoolExecutor(4) as ex: rows = [control]+list(ex.map(one, M))
print('\n'.join(r for r, _ in rows)); print('survived:', sum(s for _, s in rows), 'of', len(M))
