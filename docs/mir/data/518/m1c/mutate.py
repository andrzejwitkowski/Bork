"""Mutations of the tables of D and S, one at a time on copies of the runtime crate, four copies side by side. usage: mutate.py WORK_DIR  (from the repo root)
First the tests of this change (`table_tests`); what they miss goes through all unit tests. D: with the lease ledger."""
import concurrent.futures as cf, queue, re, shutil, subprocess, sys
A, P = 'arena.rs', 'arena/policy.rs'
M = [
    ('performance', '', 'the gate makes no room', P, '        m.pos.reserve(m.ids.len());\n', ''),
    ('performance', '', 'D gets room for all controls', P, '        m.pos.reserve(m.ids.len());\n', '        m.pos.reserve(controls.len());\n'),
    ('performance', '', 'D gets room for all controls and gives it back', P, '            m.pos.insert(id, i);\n        }\n        self.members', '            m.pos.insert(id, i);\n        }\n        m.pos.reserve(controls.len());\n        m.pos.shrink_to_fit();\n        self.members'),
    ('performance', '', 'a target is looked up before its place is', P, 'if next < s.pos.capacity() {', 'if next < s.pos.capacity() && (s.pos.contains_key(&tid) || true) {'),
    ('performance', '', 'a full table is left to `entry`', P, 'if next < s.pos.capacity() {', 'if next <= s.pos.capacity() {'),
    ('performance', '', 'a full table grows before the target is judged', P, '                                    ctls.push(admit()?);\n                                    s.make_room();\n', '                                    s.make_room();\n                                    ctls.push(admit()?);\n'),
    ('performance', '', 'S grows in steps of two', P, '            self.pos.reserve(3 * len);\n', '            self.pos.reserve(1);\n'),
    ('performance', '', 'S grows in steps of sixteen', P, '            self.pos.reserve(3 * len);\n', '            self.pos.reserve(15 * len);\n'),
    ('performance', '', 'the steps of four never end', P, 'len <= FOURFOLD_UP_TO / 4', 'len <= usize::MAX'),
    ('performance', '', 'S gets room for all of D', P, '                Batch::Incremental(mut seed) => {\n'.replace('                Batch', '            Batch'), '            Batch::Incremental(mut seed) => {\n                seed.pos.reserve(members.ids.len());\n'),
    ('correctness', '', 'the gate loses an arena', P, 'for (i, &id) in m.ids.iter().enumerate() {\n            m.pos.insert', 'for (i, &id) in m.ids.iter().enumerate().skip(1) {\n            m.pos.insert'),
    ('correctness', '', 'the table of D points one place off', P, '            m.pos.insert(id, i);\n        }\n        self.members', '            m.pos.insert(id, i + 1);\n        }\n        self.members'),
    ('correctness', '', 'a larger table starts empty', P, '            self.pos.reserve(3 * len);\n', '            self.pos = HashMap::with_capacity(4 * len);\n'),
    ('correctness', '', 'a new member gets the index of another', P, '                                        *place.insert(next)\n', '                                        *place.insert(next.saturating_sub(1))\n'),
    ('correctness', '', 'a new member is not listed', P, '                                        s.ids.push(tid);\n', ''),
    ('correctness', '', 'a new member has no control', P, '                                        ctls.push(c);\n', '                                        let _ = c;\n'),
    ('correctness', '', 'a target outside D becomes a member', P, 'in_d(controls, &tid).filter(|c| {', 'controls.get(&tid).filter(|c| {'),
    ('correctness', '', 'a new member of a full table has no control', P, 'ctls.push(admit()?);', 'admit()?;'),
    ('correctness', '', 'the closure stops nowhere', P, 'let stop = truncate && is_boundary(c);', 'let stop = truncate && is_boundary(c) && boundary_tests > usize::MAX - 1;'),
    ('correctness', '', 'the whole closure stops too', P, 'let stop = truncate && is_boundary(c);', 'let stop = is_boundary(c);'),
    ('correctness', '', 'a stop is not counted', P, 'boundary_stops += usize::from(stop);', 'boundary_stops += usize::from(stop && !truncate);'),
    ('correctness', '', 'a Full takes in what it finds outside D', P, '                        let j = if d.is_none() {', '                        let j = if d.is_none() && truncate {'),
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
        for scope in (['--lib', 'table_tests'], ['--lib']):
            r = subprocess.run(['cargo', 'test', '-j1', '--offline', *(['--features', 'debug-runtime'] if debug else []), *scope, '--', '--test-threads=4'], cwd=f'{work}/{w}/rt', capture_output=True, text=True, timeout=300); out = r.stdout+r.stderr
            # Only a failure of started tests counts; anything else (no compile, no cargo) stops the run.
            if r.returncode and not re.search(r'^running \d+ tests?$', out, re.M): raise RuntimeError(f'{what}: the tests did not start\n{out[-1500:]}')
            named = sorted(set(re.findall(r'^test (\S+) .*\.\.\. FAILED', out, re.M)))
            if r.returncode: note = 'caught by '+(', '.join(n.split('::')[-1] for n in named[:3]) or 'an abort of the test process')+(' ...' if len(named) > 3 else '')+('' if 'table_tests' in scope else ' (other tests)'); break
        open(path, 'w').write(text); return f'{group} | {"debug" if debug else "ordinary"} | {what} | {note}', bool(old) and note == 'passes'
    finally: idle.put(w)
control = one(('control', '', '(no mutation)', A, '', ''))
if not control[0].endswith('| passes'): sys.exit(f'the unchanged runtime fails: {control[0]}')
with cf.ThreadPoolExecutor(4) as ex: rows = [control]+list(ex.map(one, M))
print('\n'.join(r for r, _ in rows)); print('survived:', sum(s for _, s in rows), 'of', len(M))
