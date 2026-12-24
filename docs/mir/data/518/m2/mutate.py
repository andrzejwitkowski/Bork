"""Mutations of the maps keyed by an arena, one at a time on copies of the runtime crate, four copies side by side. usage: mutate.py WORK_DIR  (from the repo root)
First the tests of this change (`id_map_tests`, then the runs with other seeds); what they miss goes through all unit tests."""
import concurrent.futures as cf, queue, re, shutil, subprocess, sys
I, P = 'arena/id_map.rs', 'arena/policy.rs'; MIX = 'self.0 = mix(self.0 ^ id as u64);'; DRAW = 'Self { seed: NEXT_SEED.with(|next| next.replace(next.get().wrapping_add(0x9e37_79b9_7f4a_7c15))) }'
M = [
    ('all maps of a thread share a seed', I, DRAW, 'Self { seed: NEXT_SEED.get() }'),
    ('the seed is drawn and not used', I, MIX, 'self.0 = mix(id as u64);'),
    ('the seed is not random', I, 'RandomState::new().hash_one(0)', '{ let _ = RandomState::new; 0u64 }'),
    ('the id is not hashed', I, MIX, 'self.0 ^= id as u64;'),
    ('a plain multiplication', I, MIX, 'self.0 = (self.0 ^ id as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);'),
    ('the last step of the mixer is missing', I, '    x ^ (x >> 31)\n', '    x\n'),
    ('one multiplication of the mixer is missing', I, '    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);\n', ''),
    ('only the low half of the id is hashed', I, MIX, 'self.0 = mix(self.0 ^ id as u32 as u64);'),
    ('the low bit of the id is lost', I, MIX, 'self.0 = mix(self.0 ^ (id as u64 | 1));'),
    ('a copy of a map gets another seed', I, '#[derive(Clone)]\npub(super) struct IdHash {\n    pub(super) seed: u64,\n}\n', 'pub(super) struct IdHash {\n    pub(super) seed: u64,\n}\n\nimpl Clone for IdHash {\n    fn clone(&self) -> Self {\n        Self::default()\n    }\n}\n'),
    ('every hash draws a seed', I, 'IdHasher(self.seed)', '{ let _ = self.seed; IdHasher(Self::default().seed) }'),
    ('D takes the seed of the controls', P, '        m.pos.reserve(m.ids.len());\n', '        m.pos = IdMap::with_capacity_and_hasher(m.ids.len(), controls.hasher().clone());\n'),
    ('some seeds let the work wait', P, 'PolicyState::Trial(r) => r.full_requested || !r.next.ids.is_empty(),', 'PolicyState::Trial(r) => (r.full_requested || !r.next.ids.is_empty()) && r.next.pos.hasher().seed % 16 != 1,'),
    ('some seeds let the owner hint pass unchecked', P, '            let proven = r.next.prove(controls, hinted, &mut p);', '            let hinted = hinted.or((r.next.pos.hasher().seed % 16 == 1 && !r.next.ids.is_empty()).then_some(0));\n            let proven = r.next.prove(controls, hinted, &mut p);'),
]
work, src = sys.argv[1], 'crates/bork_runtime'; idle = queue.Queue()
for w in range(4):
    shutil.rmtree(f'{work}/{w}/rt', ignore_errors=True); shutil.copytree(src, f'{work}/{w}/rt', ignore=shutil.ignore_patterns('target')); open(f'{work}/{w}/rt/Cargo.toml', 'a').write('\n[workspace]\n'); idle.put(w)
def one(m):
    what, file, old, new = m; w = idle.get()
    try:
        path = f'{work}/{w}/rt/src/{file}'; text = open(f'{src}/src/{file}').read(); assert text.count(old) == 1, (what, text.count(old)); open(path, 'w').write(text.replace(old, new)); note = 'NOT CAUGHT'
        for scope in (['--lib', 'id_map_tests'], ['--lib', 'the_seeds_of_the_maps'], ['--lib']):
            r = subprocess.run(['cargo', 'test', '-j1', '--offline', *scope, '--', '--test-threads=4'], cwd=f'{work}/{w}/rt', capture_output=True, text=True, timeout=300); out = r.stdout+r.stderr
            # Only a failure of started tests counts; anything else (no compile, no cargo) stops the run.
            assert re.search(r'^running \d+ tests?$', out, re.M), (what, out[-1500:])
            if r.returncode: note = 'caught by '+', '.join(sorted({x.split('::')[-1] for x in re.findall(r'^test (\S+) \.\.\. FAILED', out, re.M)})[:3] or ['an abort']); break
        open(path, 'w').write(text); return f'{what}: {note}'
    finally: idle.put(w)
with cf.ThreadPoolExecutor(4) as ex: out = list(ex.map(one, M))
print('\n'.join(out)); print(f'{sum("NOT CAUGHT" not in x for x in out)} of {len(out)} caught')
