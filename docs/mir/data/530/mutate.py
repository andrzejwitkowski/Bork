"""mutate.py WORK_DIR [WORD] : every part of the argument of RFC 0008 §17.1 (#530) taken out, one at a time, on copies of the compiler without LLVM, two side by side. A mutation counts as caught only if
the mutant compiled, tests started and one of them failed; the tests of the first group that caught it are named. WORD: only the mutations with it in their name. Repo root. Exit 1 if one is not caught.
WORK_DIR takes 3 GB and belongs on a disk: on a machine whose /tmp is a tmpfs it would be memory."""
import concurrent.futures as cf, os, queue, re, shutil, subprocess, sys
L, V, C, B = 'src/mir/lease.rs', 'src/mir/verify.rs', 'src/mir/lease/calls.rs', 'src/mir/lease/storage.rs'
M = [
    # The check of the target
    ('I5: a scoped target is no error', L, 'for t in tg.iter().filter(|t| matches!(t, Own::Dyn(n) if self.scoped.contains_key(n))) {', 'for t in tg.iter().filter(|_| false) {'),
    ('I5: Create is not checked', L, 'self.establish(st, &t, "Create", rep, si);', 'let _ = &t;'),
    ('I5: Rehome is not checked', L, 'self.establish(st, &t, "Rehome", rep, si);', 'let _ = &t;'),
    ('placed: a handle made from an object nobody placed is trusted', L, 'if matches!(target, ArenaTarget::ObjectArena(l) | ArenaTarget::Home(l) if !st.placed.contains(l)) {', 'if false {'),
    ('placed: every result of a call is', L, 'if matches!(t.kind, TermKind::Call { ret_origin: RetOrigin::Fresh, .. }) {', 'if true {'),
    ('placed: a copy always is', L, 'g.placed = src_place.is_some_and(|p| st.placed.contains(&p.local));', 'g.placed = src_place.is_some();'),
    ('placed: one path is enough at a join', L, 'placed: a.placed.intersection(&b.placed).copied().collect(),', 'placed: a.placed.union(&b.placed).copied().collect(),'),
    ('placed: a new value keeps the fact of the old one', L, '        st.placed.remove(&l);\n', ''),
    ('placed: an argument of a call need not be', L, 'Some(Some(p)) if st.placed.contains(&p.local) && p.is_bare() =>', 'Some(Some(p)) if p.is_bare() =>'),
    ('by address: a closure call is trusted', L, ' && !unique.values().any(|b| by_address(b));', '; let _ = by_address;'),
    ('circular: a Rehome is judged by the type it makes', L, 'if *adaptive && !value.place().and_then(|p| self.place_ty(p)).is_some_and(|ty| self.tcx.is_adap_ref(ty)) {', 'if *adaptive && !self.place_ty(dst).is_some_and(|ty| self.tcx.is_adap_ref(ty)) {'),
    ('an unknown target does not open the state', L, 'st.adap_open |= tg.contains(&Own::AnyScoped) || !self.expand(tg).is_empty();', 'st.adap_open |= tg.iter().any(|t| *t != Own::AnyScoped && !self.expand(&BTreeSet::from([*t])).is_empty());'),
    ('a scoped target does not open the state', L, 'st.adap_open |= tg.contains(&Own::AnyScoped) || !self.expand(tg).is_empty();', 'st.adap_open |= tg.contains(&Own::AnyScoped);'),
    # The boundary of a function
    ('call: what the callee adapts is ignored', L, 'let adapted = self.call_adapts(st, t.region, &t.kind);', 'let adapted = Tg::new();'),
    ('call: a callee with no summary adapts nothing', L, 'let Some(known) = known else { return unknown() };', 'let Some(known) = known else { return Tg::new() };'),
    ('call: a closure adapts nothing', L, 'TermKind::CallClosure { .. } if self.sums.closures_keep => return Tg::new(),', 'TermKind::CallClosure { .. } => return Tg::new(),'),
    ('call: no closure body adapts', L, 'closure_bodies.iter().all(|c| effect_only.adapts.get(*c).is_some_and(BTreeSet::is_empty))', 'true'),
    ('call: an arena the callee cannot name is none', L, '                _ => out.extend(unknown()),\n            }\n        }\n        out', '                _ => {}\n            }\n        }\n        out'),
    ('call: an object argument is in no arena', L, 'out.extend(self.target_of_arena(&ArenaTarget::ObjectArena(p.local), region, st)),', '{ let _ = region; }'),
    ('contract: the arena of a parameter object is not in it', L, 'Own::Param(l) => adapts.insert(self.arg_pos(*l)),', 'Own::Param(_) => false,'),
    ('contract: the target of a parameter reference is not in it', L, 'Own::RefArg(i) => adapts.insert(Some(*i)),', 'Own::RefArg(_) => false,'),
    ('contract: an unknown target is not in it', L, 'Own::Sink | Own::CallerParent | Own::AnyScoped => adapts.insert(None),', 'Own::Sink | Own::CallerParent | Own::AnyScoped => false,'),
    ('contract: only the last block counts', C, 'self.adapts.extend(&other.adapts);', 'self.adapts = other.adapts.clone();'),
    ('recursion: the premise is never dropped', L, 'if !keeps {\n', 'if !keeps && false {\n'),
    ('recursion: the premise is never dropped for closures', L, 'if !*premise || runs.iter().all(|r| r.0.is_empty() && r.4.adapts.is_empty()) {', 'if !runs.is_empty() {'),
    # T1
    ('T1: no flow is compared', V, '            if bad {\n                let show', '            if bad && false {\n                let show'),
    ('T1: an unknown type is fine', V, '(Some(t), None) | (None, Some(t)) => handles(t),', '(Some(_), None) | (None, Some(_)) => false,'),
    ('T1: a buffer holds nothing', V, ' || c.any_buf_elem(t).is_some());', ');'),
    ('T1: any two callables are the same', V, 'is_some_and(|sig| tcx.func_sig(tcx.base(c)) == Some(sig))', 'is_some_and(|_| tcx.func_sig(tcx.base(c)).is_some())'),
    ('T1: terminators are not compared', V, 'self.check_flows(b, None, self.term_flows(&term.kind));', ''),
    ('T1: a call argument is not compared', V, 'filter_map(|(a, p)| self.flow("call argument", Some(*p), a)).collect();', 'filter_map(|(a, p)| self.flow("call argument", Some(*p), a)).filter(|_| false).collect();'),
    ('T1: a call result is not compared', V, 'flows.push(("call result", self.place_ty(dest), Some(ret)));', ''),
    ('T1: a closure capture is not compared', V, 'filter_map(|(c, p)| self.flow("closure capture", p, c)).collect();', 'filter_map(|(c, p)| self.flow("closure capture", p, c)).filter(|_| false).collect();'),
    ('T1: a closure result is not compared', V, 'flows.push(("closure result", r, Some(*ret)));', ''),
    ('T1: a store is not compared', V, 'self.flow("Store", ty(slot), value).into_iter().collect()', 'Vec::new()'),
    # The narrowing
    ('narrowing without the proof', L, 'if !st.adap_open && tg.contains', 'if tg.contains'),
    ('narrowing of an ArenaRef', L, 'is_some_and(|t| self.tcx.is_adap_ref(t)) {\n            tg.remove', 'is_some_and(|t| self.tcx.is_managed_ref(t)) {\n            tg.remove'),
    ('narrowing drops a known target', L, 'tg.remove(&Own::AnyScoped);\n            tg.insert', 'tg.clear();\n            tg.insert'),
    ('no narrowing', L, 'if !st.adap_open && tg.contains', 'if false && tg.contains'),
    ('a live temporary is not narrowed after a statement', L, 'let target = self.place_targets(st, &Place::local(d));\n            let clone_targets', 'let target = st.refs.get(&d).cloned().unwrap_or_else(unknown);\n            let clone_targets'),
    ('a live temporary is not narrowed after a call', L, 'let target = self.place_targets(st, &Place::local(d));\n            st.live.insert(d, Lease { target, carrier: Tg::new()', 'let target = st.refs.get(&d).cloned().unwrap_or_else(unknown);\n            st.live.insert(d, Lease { target, carrier: Tg::new()'),
    ('contract: what Phase B did not know is final', L, '            && fx.adapts.is_empty()\n', ''),
    ('join: both paths have to be open', L, 'adap_open: a.adap_open || b.adap_open,', 'adap_open: a.adap_open && b.adap_open,'),
    ('join: the first path decides', L, 'adap_open: a.adap_open || b.adap_open,', 'adap_open: a.adap_open,'),
    # NotScoped proves nothing else
    ('NotScoped is an owner', L, 'Own::AnyScoped | Own::NotScoped | Own::RefArg(_) | Own::Fresh));', 'Own::AnyScoped | Own::RefArg(_) | Own::Fresh));'),
    ('NotScoped identifies an arena', C, 'Own::CallerParent | Own::Param(_)))', 'Own::CallerParent | Own::Param(_) | Own::NotScoped))'),
    ('NotScoped is disjoint from the arenas made here', B, 'Param(_) | RefArg(_) | Fresh);', 'Param(_) | RefArg(_) | Fresh | NotScoped);'),
    ('NotScoped needs no protection (SP)', L, 'Own::Empty | Own::Lex(_) | Own::Root | Own::Sink | Own::CallerParent | Own::Param(_) => {}\n', 'Own::Empty | Own::Lex(_) | Own::Root | Own::Sink | Own::CallerParent | Own::Param(_) | Own::NotScoped => {}\n'),
    ('NotScoped protects as an end owner (SP)', L, 'o @ (Own::Lex(_) | Own::Root | Own::Sink | Own::CallerParent | Own::Param(_)) => Some', 'o @ (Own::Lex(_) | Own::Root | Own::Sink | Own::CallerParent | Own::Param(_) | Own::NotScoped) => Some'),
    ('NotScoped gives a field provenance (SP)', L, 'Own::RefArg(_) | Own::AnyScoped | Own::NotScoped => None,', 'Own::RefArg(_) | Own::AnyScoped => None,\n            Own::NotScoped => Some(BTreeSet::from([alt(BTreeMap::new(), BTreeSet::new())])),'),
    ('NotScoped outlives every holder', L, 'Own::AnyScoped | Own::NotScoped => false,', 'Own::AnyScoped => false,'),
    ('NotScoped is a fresh result', L, 'Own::Root | Own::Fresh => Some(RefTarget::FreshFree),', 'Own::Root | Own::Fresh | Own::NotScoped => Some(RefTarget::FreshFree),'),
]
TESTS = [['--test', 'executable_gate'], ['--lib', 'mir::lease'], ['--lib', 'mir::tests']]
work = sys.argv[1]; M = [m for m in M if ''.join(sys.argv[2:3]) in m[0]]; idle = queue.Queue(); W = 2
keep = [x for x in subprocess.run(['git', 'ls-files', '-co', '--exclude-standard'], capture_output=True, text=True).stdout.split('\n') if x and not x.startswith(('docs/', 'tools/', 'editors/', 'assets/', 'tests/golden/'))]
for w in range(W):
    for f in keep: os.makedirs(os.path.dirname(f'{work}/{w}/{f}') or '.', exist_ok=True); shutil.copy2(f, f'{work}/{w}/{f}')
    idle.put(w)
def one(m):
    what, path, old, new = m; text = open(path).read(); i = text.find('\n#[cfg(test)]\nmod tests {'); i = len(text) if i < 0 else i; assert text[:i].count(old) == 1, (what, text[:i].count(old)); w = idle.get(); mutant = f'{work}/{w}/{path}'
    try:
        open(mutant, 'w').write(text[:i].replace(old, new)+text[i:]); failed = []
        for t in TESTS:
            r = subprocess.run(['cargo', 'test', '-j3', '--offline', *t], cwd=f'{work}/{w}', capture_output=True, text=True, timeout=400); out = r.stdout+r.stderr
            assert re.search(r'^running [1-9]\d* tests?$', out, re.M), (what, out[-1500:])
            failed += re.findall(r'^test (\S+) \.\.\. FAILED', out, re.M); assert bool(r.returncode) == bool(re.search(r'\.\.\. FAILED', out)), (what, out[-1500:])
            if failed: break
        return f'{what}: '+('caught by '+', '.join(sorted(set(x.split('::')[-1] for x in failed))) if failed else 'NOT CAUGHT')
    finally: shutil.copy(path, mutant); idle.put(w)
out = []
with cf.ThreadPoolExecutor(W) as ex:
    for line in ex.map(one, M): out.append(line); print(line, flush=True)
bad = sum('NOT CAUGHT' in x for x in out); print(f'{len(out)-bad} of {len(out)} caught'); sys.exit(1 if bad else 0)
