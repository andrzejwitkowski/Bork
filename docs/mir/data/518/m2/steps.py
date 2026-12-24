"""steps.py WORK_DIR : the runtime of this tree with the new hash in a part of the maps only; the others go back to SipHash. From the repo root; prints the archives.
Mc: only the controls. Mm: only D, the candidates and S, which are one type and change together. L: both, so all but `Memo::many` and `destroy_set::seen`.
Mcs, Mms: Mc and Mm, but the first seed is drawn through the SipHash of the maps, so that it has no second user (added after the campaign, to explain Mm)."""
import hashlib, pathlib, re, shutil, subprocess, sys
work = pathlib.Path(sys.argv[1]); src = pathlib.Path('crates/bork_runtime/src'); SIP = 'std::collections::HashMap<ArenaId, {}>'
EDITS = {  # what goes back
    'seed': [],
    'controls': [(f, 'IdMap<ArenaControl>', SIP.format('ArenaControl'), n) for f, n in (('arena.rs', 5), ('arena/policy.rs', 9))] + [('arena.rs', 'IdMap::default()', 'std::collections::HashMap::new()', 1), ('arena.rs', 'use id_map::IdMap;\n', '', 1)],
    'members': [('arena/policy.rs', '    pos: IdMap<usize>', '    pos: '+SIP.format('usize'), 1), ('arena/policy.rs', 'self.pos.hasher().seed', '0', 1)],
    'rare': [('arena/policy.rs', '    many: IdMap<usize>', '    many: '+SIP.format('usize'), 1), ('arena/policy.rs', 'many: IdMap::default()', 'many: Default::default()', 1), ('arena/destroy_set.rs', 'IdSet::default()', 'std::collections::HashSet::new()', 1), ('arena/destroy_set.rs', 'use super::id_map::IdSet;\n', '', 1)],
}
for name, keep in ('Mc', ['controls']), ('Mm', ['members']), ('L', ['controls', 'members']), ('Mcs', ['controls', 'seed']), ('Mms', ['members', 'seed']):
    t = work/f'steps-{name}'; shutil.rmtree(t, ignore_errors=True); shutil.copytree(src, t/src)
    for part, edits in EDITS.items():
        if part in keep: continue
        for file, old, new, n in edits:
            p = t/src/file; text = p.read_text(); assert text.count(old) == n, (name, file, old, text.count(old)); p.write_text(text.replace(old, new))
    if 'seed' in keep: p = t/src/'arena/id_map.rs'; text = p.read_text(); assert text.count('hash_one(0)') == 1; p.write_text(text.replace('hash_one(0)', 'hash_one(&ArenaId::new(1))'))
    out = work/f'lib/{name}'; out.mkdir(parents=True, exist_ok=True)
    r = subprocess.run(['rustc', '--crate-name', 'bork_runtime', '--crate-type', 'staticlib', '--edition', '2021', '-C', 'opt-level=2', '-o', (out/'libbork_runtime.a').resolve(), 'crates/bork_runtime/src/lib.rs'], cwd=t, capture_output=True, text=True)
    assert r.returncode == 0, r.stderr[-3000:]; print(name, '+'.join(keep), hashlib.sha256((out/'libbork_runtime.a').read_bytes()).hexdigest(), re.findall(r'^warning: (.*)', r.stderr, re.M))
