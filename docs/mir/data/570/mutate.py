"""mutate.py [WORD] : every rule of `Pv::Many` (#570) taken out, one at a time, on four copies of the compiler without LLVM below target/mutants. A mutation counts as caught only if the mutant
compiled, tests started, and the test that is there for it failed. In the root of the worktree, on its last commit, as one job of scripts/guarded.sh. Exit 1 if one is not caught."""
import concurrent.futures as cf, os, pathlib, queue, re, shutil, subprocess, sys
MANY = '(a, b) => Pv::Many { claims: a.claims() || b.claims() },'
JOIN, PRODUCT = '                cap(a)\n            }\n            ' + MANY, 'both(x, y))).collect()),\n            ' + MANY
STAYS = 'Some(o) if many && (!new || !arena_override.is_empty()) =>'
CLAIMS = 'Pv::Many { claims: matches!(o, Own::Dyn(_)) || parts.iter().any(Pv::claims) }'
COPY = 'if let Some(many @ Pv::Many { .. }) = st.pv.get(&p.local) {\n            return many.clone();'
SELF = '                    Some(many @ Pv::Many { .. }) => many.clone(),\n'
SP = '            let Some(alts) = st.pv.get(l).and_then(Pv::ways) else {\n                rep(si, format!("SP: _{} has no proven'
FIELD = '                    None => Pv::one(alt(BTreeMap::from([(n, root)]), BTreeSet::new())),'
DEEP = 'Input::Unknown(l) => parts.push(lost(l).unwrap_or_else(|| Pv::one(unproven()))),'
LOST = 'let lost = |l: &Local| prev.pv.get(l).or_else(|| st.pv.get(l)).filter('
SHARED = '.and_then(Pv::ways).is_none_or(|v| v.iter().any(|a| a.pairs.is_none()))'
M = [  # name, a word of the test that is there for it, old, new
    # join and cap
    ('cap: one unproven way, as before #570', 'the_production_fixpoint', 'if many { Pv::Many { claims: v.claims() } } else { v }', 'if many { Pv::one(Alt { poison: v.claims(), ..unproven() }) } else { v }'),
    ('cap: nine ways are kept', 'poison_marker_survives', 'let many = ways.len() > MAX_ALTS;', 'let many = ways.len() > MAX_ALTS + 1;'),
    ('join: Many gets ways back', 'semilattice', JOIN, JOIN.replace(MANY, '(Pv::Many { .. }, Pv::Ways(b)) if !b.is_empty() => Pv::Ways(b.clone()),\n            ' + MANY)),
    ('join: a late claim is lost', 'comes_late', JOIN, JOIN.replace(MANY, '(a, _) => Pv::Many { claims: a.claims() },')),
    ('claims: a dynamic arena is none', 'poison_marker_survives', 'Pv::Ways(v) => v.iter().any(|a| a.poison || a.pairs.as_ref().is_some_and(|m| !m.is_empty())),', 'Pv::Ways(v) => v.iter().any(|a| a.poison),'),
    ('join: an entry of one side is lost', 'whole_maps', '    for (l, v) in out.iter_mut() {\n        if !a.contains_key(l)', '    out.retain(|l, _| a.contains_key(l) && b.contains_key(l));\n    for (l, v) in out.iter_mut() {\n        if !a.contains_key(l)'),
    # copies of references
    ('copy: unproven', 'copy_of_a_many_reference', COPY, COPY.replace('many.clone()', 'Pv::one(unproven())')),
    ('copy: static storage', 'copy_of_a_many_reference', COPY, COPY.replace('many.clone()', 'Pv::of_pairs(Some(BTreeMap::new()))')),
    ('copy: the claim is lost', 'copy_of_a_many_reference', COPY, COPY.replace('many.clone()', 'Pv::Many { claims: false }')),
    ('copy: a field of a Many holder is a way out', 'copy_of_a_many_reference', COPY, COPY.replace('st.pv.get(&p.local)', 'st.pv.get(&p.local).filter(|_| p.is_bare())')),
    ('copy onto itself: unproven', 'copy_of_a_many_reference', SELF, ''),
    # derive
    ('product: Many is lost beside something unknown', 'made_of_a_many_value', PRODUCT, PRODUCT.replace(MANY, '_ => Pv::one(unproven()),')),
    ('product: only the claims of the first', 'known_owner', PRODUCT, PRODUCT.replace(MANY, '(a, _) => Pv::Many { claims: a.claims() },')),
    ('alias: a known arena is a way out', 'made_of_a_many_value', STAYS, 'Some(o) if many && !arena_override.is_empty() =>'),
    ('alias: the arena of the result is no claim', 'made_of_a_many_value', CLAIMS, 'Pv::Many { claims: parts.iter().any(Pv::claims) }'),
    ('alias: a Many reference is a way out', 'made_of_a_many_value', 'let known = if is_ref { lost(l) } else {', 'let known = if is_ref { None } else {'),
    ('override: a known owner is a way out', 'known_owner', STAYS, 'Some(o) if many && !new =>'),
    ('override: only the claims of the first input', 'known_owner', CLAIMS, 'Pv::Many { claims: matches!(o, Own::Dyn(_)) || parts.first().is_some_and(Pv::claims) }'),
    ('a new value with valid evidence stays Many', 'leaves_many', STAYS, 'Some(o) if many =>'),
    ('bind: an earlier instance is forgotten', 'leaves_many', '.then_some(Root::Old(None));', '.then_some(Root::Old(None)).filter(|_| false);'),
    ('bind: the mark is lost', 'leaves_many', 'if !fresh && parts.iter().any(Pv::poisoned) {', 'if !new && parts.iter().any(Pv::poisoned) {'),
    ('override: none counts', 'known_owner', 'for x in &arena_override {', 'for x in arena_override.iter().take(0) {'),
    ('override: an earlier instance does not count', 'known_owner', '                            arena_override.push(alt.clone());\n', ''),
    ('override: an unknown instance does not count', 'known_owner', '(Ident::Unknown, _) => {\n                            arena_override.push(unproven());', '(Ident::Unknown, _) => {'),
    # arena operands and calls
    ('operand: a Many object does not count', 'known_owner', 'if matches!(alts, Pv::Many { .. }) {', 'if false {'),
    ('operand: the claims are lost', 'arena_of_a_many_object', '            return Some(pv.clone());', '            return None;'),
    ('operand: Many names no arena, so all are fine', 'arena_of_a_many_object', '            return Some(pv.clone());', '            return Some(Pv::default());'),
    ('call: an unknown operand leaves the owner exact', 'arena_of_a_many_object', 'let exact = hidden_own.iter().all(Option::is_some);', 'let exact = true;'),
    ('call: the arena of a Many object is protected', 'proves_nothing', 'Ident::Unknown if !matches!(self.arena_alts(st, a), Some(Pv::Ways(alts)) if ', 'Ident::Unknown if matches!(self.arena_alts(st, a), Some(Pv::Ways(alts)) if !'),
    ('match: a binding is a new value', 'matched_out_of', '            _ if inputs.iter().any(|i| matches!(i, Input::Local(l) | Input::Unknown(l) if matches!(st.pv.get(l), Some(Pv::Many { .. })))) => Derivation::Alias,\n', ''),
    ('match: a binding deep in Many is a new value', 'matched_deep', 'Input::Local(l) | Input::Unknown(l) if matches!(st.pv', 'Input::Local(l) if matches!(st.pv'),
    # reads of more than one object
    ('deep read: a way out, as before', 'read_of_any_depth', DEEP, 'Input::Unknown(_) => parts.push(Pv::one(unproven())),'),
    ('deep read: the claims are lost', 'read_of_any_depth', DEEP, DEEP.replace('lost(l)', 'lost(l).map(|_| Pv::Many { claims: false })')),
    ('deep read: the ways of the holder come with it', 'read_of_any_depth', 'else { Input::Unknown(p.local) })', 'else { Input::Local(p.local) })'),
    ('deep read: the holder as it is after the statement', 'into_its_own_holder', LOST, LOST.replace('prev.pv.get(l).or_else(|| st.pv.get(l))', 'st.pv.get(l)')),
    ('deep read: an argument of a fresh call counts', 'counts_as_the_object', 'if fresh && matches!(i, Input::Local(_) | Input::Unknown(_)) {', 'if fresh && matches!(i, Input::Local(_)) {'),
    # readers
    ('sp_check: Many is silent', 'proves_nothing', SP, '            if matches!(st.pv.get(l), Some(Pv::Many { .. })) { continue }\n' + SP),
    ('pv_consistent: Many agrees with every owner', 'proves_nothing', '            Pv::Many { .. } => false,\n', '            Pv::Many { .. } => true,\n'),
    ('owner_instance: Many is the current one', 'proves_nothing', 'v.poisoned() || matches!(v, Pv::Many { .. })', 'v.poisoned()'),
    ('claims_unproven: a value that lost its ways without a claim is proven', 'proves_nothing', 'let Some(value) = st.pv.get(&l).and_then(Pv::ways) else { return true };', 'let Some(value) = st.pv.get(&l).and_then(Pv::ways) else { return st.pv.get(&l).is_none_or(Pv::claims) };'),
    ('claims_unproven: a holder that lost its ways is anywhere', 'proves_nothing', '.filter(|v| v.iter().all(|a| a.pairs.is_some())) else { return true };', '.filter(|v| v.iter().all(|a| a.pairs.is_some())) else { return !matches!(st.pv.get(&holder), Some(Pv::Many { .. })) };'),
    ('names_current_instance: Many is no entry', 'proves_nothing', 'Ident::Unknown => !st.pv.contains_key(l) ||', 'Ident::Unknown => st.pv.get(l).and_then(Pv::ways).is_none() ||'),
    ('a new instance: Many is no entry', 'does_not_age', '|| !st.pv.contains_key(*l))', '|| st.pv.get(*l).and_then(Pv::ways).is_none())'),
    ('Many ages', 'does_not_age', '            *v = std::mem::take(v).into_iter().map(f).collect();\n        }', '            *v = std::mem::take(v).into_iter().map(f).collect();\n        } else {\n            *self = Pv::default();\n        }'),
    # copies of a Vec, observations, fields
    ('vec: shared objects of Many are proven', 'vec_copy', SHARED, '.is_none_or(|v| match v { Pv::Many { claims } => *claims, v => v.ways().is_none_or(|v| v.iter().any(|a| a.pairs.is_none())) })'),
    ('vec: the claims of Many are no mark', 'vec_copy', 'Pv::Ways(v) => v.iter().any(|a| a.poison),\n            Pv::Many { claims } => *claims,', 'Pv::Ways(v) => v.iter().any(|a| a.poison),\n            Pv::Many { .. } => false,'),
    ('vec: Many is not marked', 'vec_copy', 'Pv::Many { claims } => *claims = true,', 'Pv::Many { .. } => {}'),
    ('observe: the claims are lost', 'observed_many', 'Some(Pv::Many { claims }) => (None, *claims),', 'Some(Pv::Many { .. }) => (None, false),'),
    ('observe: a reference in a field of Many has no claims', 'reference_deep', 'let (pairs, poison) = match value.place().and_then(', 'let (pairs, poison) = match value.place().filter(|p| p.is_bare()).and_then('),
    ('field: the pins of a Many holder are inherited', 'field_read_through', FIELD, FIELD.replace('BTreeSet::new())', 'st.obs.keys().map(|o| Pin::Obs(*o)).collect())')),
    ('field: an earlier instance is the current one', 'field_read_through', 'Own::Dyn(n) if old =>', 'Own::Dyn(n) if old && false =>'),
    ('field: a marked one is a proof', 'field_read_through', 'let valid_owner = owner.filter(|_| !poison);', 'let valid_owner = owner;'),
    ('field: no valid proof is a way out', 'field_read_through', 'if valid_owner.is_none() || old {', 'if false {'),
    ('field: one of an earlier instance is a way out', 'field_read_through', 'if valid_owner.is_none() || old {', 'if valid_owner.is_none() {'),
    ('field: none is a proof', 'field_read_through', '                None => Some(Pv::one(unproven())),\n', '                None => Some(Pv::of_pairs(Some(BTreeMap::new()))),\n'),
]
root = pathlib.Path.cwd(); work = root / 'target/mutants'; src = (root / 'src/mir/lease.rs').read_text(); at = src.index('\nmod tests {')
if len(sys.argv) > 1: M = [m for m in M if sys.argv[1] in m[0]]
for n, _, a, _ in M: assert src[:at].count(a) == 1, f'{n}: {src[:at].count(a)} places'
free = queue.Queue()
for i in range(4):
    d = work / str(i); (d / 'target').mkdir(parents=True, exist_ok=True); free.put(d)
    for x in ('src', 'crates', 'tests'): shutil.rmtree(d / x, ignore_errors=True)
    subprocess.run(['bash', '-c', 'git archive HEAD | tar -x -C "$1"', '-', str(d)], check=True, cwd=root)
def tests(d):
    p = subprocess.run(['cargo', 'test', '--no-default-features', '--lib', '--', '--test-threads=6', 'pv_tests', 'p6_tests', 'poison_marker_survives'], cwd=d, capture_output=True, text=True, timeout=600, env={**os.environ, 'CARGO_BUILD_JOBS': '4', 'CARGO_TARGET_DIR': str(d / 'target')})
    return p.returncode, p.stdout + p.stderr
def one(m):
    n, word, a, b = m; d = free.get()
    try:
        (d / 'src/mir/lease.rs').write_text(src[:at].replace(a, b) + src[at:]); code, said = tests(d)
        red = sorted(set(re.findall(r'^test mir::lease::(\S+) \.\.\. FAILED', said, re.M)))
        if 'running ' not in said: return n, 'NOT COMPILED', [l for l in said.split('\n') if l.startswith('error')][:2]
        return n, 'caught' if code and any(word in t for t in red) else 'BY ANOTHER TEST' if red else 'MISSED', red
    finally: free.put(d)
code, said = tests(work / '0')
if code: sys.exit('the compiler as it is fails: ' + said[-1500:])
with cf.ThreadPoolExecutor(4) as pool: done = list(pool.map(one, M))
for n, how, red in done: print(how, n, f'{len(red)}: ' + ', '.join(t.split('::')[-1] for t in red[:4]), sep='\t')
bad = [d for d in done if d[1] != 'caught']; print(f'{len(done) - len(bad)} of {len(done)} caught'); sys.exit(bool(bad))
