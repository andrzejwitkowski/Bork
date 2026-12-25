"""mutate.py WORK_DIR [WORD] : every part of the argument of RFC 0008 §17.1 (#530) taken out, one at a time, on copies of the compiler without LLVM, two side by side. A mutation counts as caught only if
the mutant compiled, tests started and one of them failed; the tests of the first group that caught it are named. A mutation is one change, or a list of them. WORD: only the mutations with it in their name. Repo root. Exit 1 if one is not caught.
WORK_DIR takes 3 GB and belongs on a disk: on a machine whose /tmp is a tmpfs it would be memory."""
import concurrent.futures as cf, os, queue, re, shutil, subprocess, sys, tempfile
L, V, C, B = 'src/mir/lease.rs', 'src/mir/verify.rs', 'src/mir/lease/calls.rs', 'src/mir/lease/storage.rs'
# The full walk that #536 had. Production code cannot write it: the map of `Contracts` is private and has no such method.
SCAN = (C, '    /// One operation that looks at `_entries` entries.\n', '    pub(super) fn retain(&mut self, keep: impl Fn(&String) -> bool) {\n        self.touch(self.0.len());\n        self.0.retain(|m, _| keep(m));\n    }\n\n    /// One operation that looks at `_entries` entries.\n')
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
    ('T1: a buffer holds nothing', V, ' || c.any_buf_elem(t).is_some()', ''),
    # What two types have to have in common (`compatible`)
    ('types: any two function types fit', V, '=> j == k && both(w, p, q) && both(w, &[*r], &[*s]),', '=> { let _ = (j, k, p, q, r, s); true }'),
    ('types: the kind of a function is ignored', V, '=> j == k && both(w, p, q)', '=> (j == k || true) && both(w, p, q)'),
    ('types: the kind of a closure is ignored', [(V, 'tcx.closure_kind(a).is_some_and(|k| k <= *kind)', 'tcx.closure_kind(a).is_some()'), (V, 'tcx.closure_kind(b).is_some_and(|k| k <= *kind)', 'tcx.closure_kind(b).is_some()')]),
    ('types: the kind of a closure is ignored if a function goes into it', V, 'tcx.closure_kind(b).is_some_and(|k| k <= *kind)', 'tcx.closure_kind(b).is_some()'),
    ('types: a closure has to have the kind the function asks for', [(V, 'tcx.closure_kind(a).is_some_and(|k| k <= *kind)', 'tcx.closure_kind(a).is_some_and(|k| k == *kind)'), (V, 'tcx.closure_kind(b).is_some_and(|k| k <= *kind)', 'tcx.closure_kind(b).is_some_and(|k| k == *kind)')]),
    ('types: any two closures of a signature fit', V, '=> i == j && both(w, c, d)', '=> (true || i == j && both(w, c, d))'),
    ('types: which closure it is does not matter', V, '=> i == j && both(w, c, d)', '=> (i == j || true) && both(w, c, d)'),
    ('types: the captures of a closure are not compared', V, '&& both(w, c, d) &&', '&& c.len() == d.len() &&'),
    ('types: the flag of a borrow is ignored', V, '(Ref(x, m), Ref(y, n)) => m == n &&', '(Ref(x, m), Ref(y, n)) => (m == n || true) &&'),
    ('types: ArenaRef and Ref are one', V, '(ArenaRef(x), ArenaRef(y)) | (AdapRef(x), AdapRef(y)) =>', '(ArenaRef(x), ArenaRef(y)) | (AdapRef(x), AdapRef(y)) | (ArenaRef(x), AdapRef(y)) | (AdapRef(x), ArenaRef(y)) =>'),
    ('types: a closure as a type argument is another type', V, '=> d == e && both(w, x, y),', '=> d == e && x == y,'),
    ('types: type arguments are not compared', V, '=> d == e && both(w, x, y),', '=> d == e && x.len() == y.len(),'),
    ('types: the definition is not compared', V, '=> d == e && both(w, x, y),', '=> (d == e || true) && both(w, x, y),'),
    ('types: the length of an array is ignored', V, '(Array { elem: x, len: m }, Array { elem: y, len: n }) => m == n &&', '(Array { elem: x, len: m }, Array { elem: y, len: n }) => (m == n || true) &&'),
    ('types: the number of parameters is ignored', V, '        x.len() == y.len()\n', '        true\n'),
    ('types: an unknown pair fits', V, '            _ => false,\n        };\n        if !fits', '            _ => true,\n        };\n        if !fits'),
    ('types: only the first level is compared', V, '        if !fits {\n            return false;\n        }\n', '        return fits;\n'),
    ('types: a refused pair is remembered as a good one', V, '        if !fits {\n            return false;', '        if !fits {\n            agreed.extend(seen);\n            return false;'),
    ('views: P<closure> and P<() -> T> are two classes for the facts about fields', L, '        effect_only.views = super::verify::views(&bodies, tcx, &effect_only);\n', '        let _ = &mut effect_only;\n'),
    ('views: what two such classes hold is not followed', V, 'work.extend(inside.into_iter().filter(|pair| met.insert(*pair)));', 'let _ = (inside, &mut met);'),
    ('views: all instances made with a callable are one class', L, 'map_or(instance, String::as_str)', 'map_or(if instance.contains("->") { &instance[..instance.find(\'<\').unwrap_or(0)] } else { instance }, |v| &v[..v.find(\'<\').unwrap_or(v.len())])'),
    ('views: the name leaves out the signature', 'src/mono.rs', '=> format!("({})->{}", list(params), show(ret)),', '=> { let _ = (params, ret); "callable".to_string() }'),
    ('views: the name keeps the kind of a function', 'src/mono.rs', 'TyData::Func { params, ret, .. } | TyData::Closure { params, ret, .. } => format!', 'TyData::Closure { params, ret, .. } => format!'),
    ('types: a borrow at the outermost level is another type', V, 'compatible(tcx, tcx.deref_ty(a), tcx.deref_ty(c), agreed)', 'compatible(tcx, a, c, agreed)'),
    ('T1: terminators are not compared', V, 'self.check_flows(b, None, self.term_flows(&term.kind));', ''),
    ('T1: a call argument is not compared', V, 'filter_map(|(a, p)| self.flow("call argument", Some(*p), a)).collect();', 'filter_map(|(a, p)| self.flow("call argument", Some(*p), a)).filter(|_| false).collect();'),
    ('T1: a call result is not compared', V, 'flows.push(("call result", self.place_ty(dest), Some(ret)));', ''),
    ('T1: a closure capture is not compared', V, 'filter_map(|(c, p)| self.flow("closure capture", p, c)).collect();', 'filter_map(|(c, p)| self.flow("closure capture", p, c)).filter(|_| false).collect();'),
    ('T1: a closure result is not compared', V, 'flows.push(("closure result", r, Some(*ret)));', ''),
    ('T1: a store is not compared', V, 'self.flow("Store", ty(slot), value).into_iter().collect()', 'Vec::new()'),
    # The narrowing
    ('narrowing without the proof', L, 'let mut tg = self.tracked_targets(st, p);\n', 'let mut tg = self.tracked_targets(st, p);\n        let st = &S { adap_open: false, ..S::default() };\n'),
    ('narrowing of an ArenaRef', L, 'is_some_and(|t| self.tcx.is_adap_ref(t)) && tg.remove', 'is_some_and(|t| self.tcx.is_managed_ref(t)) && tg.remove'),
    ('narrowing drops a known target', L, '&& tg.remove(&Own::AnyScoped) {\n            tg.insert', '&& tg.remove(&Own::AnyScoped) {\n            tg.clear();\n            tg.insert'),
    ('no narrowing', L, 'is_some_and(|t| self.tcx.is_adap_ref(t)) && tg.remove(&Own::AnyScoped) {', 'is_some_and(|t| self.tcx.is_adap_ref(t)) && false {'),
    ('overwritten: what was found before the state opened always holds', L, 'return if held() { tg } else { rewritable(tg) };', 'let _ = held; return tg;'),
    ('overwritten: a variable captured by address', L, '!self.by_address.contains(&p.local) && ', ''),
    ('overwritten: a variable the body has by address', L, ' && self.body.local(p.local).is_some_and(|d| d.kind != LocalKind::Arg);', ';'),
    ('overwritten: a field', L, 'let held = || p.is_bare() && ', 'let held = || '),
    ('overwritten: the environment of a closure', L, ' || st.adap_open && c.contains(&Own::NotScoped) {', ' {'),
    ('overwritten: an ArenaRef a closure captured', L, 'caps.extend(if adaptive || fixed { tg } else { rewritable(tg) });', 'let _ = (adaptive, fixed); caps.extend(tg);'),
    ('overwritten: every closure only reads', L, '    !by_ref && closure.and_then(|t| tcx.closure_kind(t)) == Some(crate::ty::ClosureKind::Fn)', '    { let _ = (tcx, closure, by_ref); true }'),
    ('overwritten: a closure that has the address only reads what it was', L, '    !by_ref && closure', '    let _ = by_ref;\n    closure'),
    ('overwritten: a closure that only reads may write', L, '    !by_ref && closure.and_then(|t| tcx.closure_kind(t)) == Some(crate::ty::ClosureKind::Fn)', '    { let _ = (tcx, closure, by_ref); false }'),
    ('overwritten: an ArenaRef in a field', L, 'let t = if *adaptive { t } else { rewritable(t) };', ''),
    ('overwritten: what a closure of a callee captured', L, 'Some(if self.sums.captures_refs_only.contains(callee) { out } else { rewritable(out) })', 'Some(out)'),
    ('overwritten: a closure of a callee that keeps only Refs may be anything', L, 'Some(if self.sums.captures_refs_only.contains(callee) { out } else { rewritable(out) })', 'Some(rewritable(out))'),
    ('overwritten: a closure that captures an ArenaRef is overlooked', L, '!(fixed && tcx.is_managed_ref(t)) && may_hold_arena_ref(body, tcx, t)', '{ let _ = (fixed, t); false }'),
    ('overwritten: a closure that captures an object with an ArenaRef is overlooked', L, '!(fixed && tcx.is_managed_ref(t)) && may_hold_arena_ref(body, tcx, t)', '!fixed && tcx.is_arena_ref(t)'),
    ('overwritten: an object in a closure that only reads is its own', L, '!(fixed && tcx.is_managed_ref(t)) && may_hold_arena_ref(body, tcx, t)', '!fixed && may_hold_arena_ref(body, tcx, t)'),
    ('overwritten: a buffer in a closure holds no ArenaRef', L, 'c.is_arena_ref(t) || c.any_buf_elem(t).is_some()', 'c.is_arena_ref(t)'),
    ('overwritten: a closure that is called inside captures nothing', L, 'matches!(b.term.as_ref().map(|t| &t.kind), Some(TermKind::CallClosure { .. }))\n            || b.stmts', 'b.stmts'),
    ('overwritten: what a callee of the callee captures is overlooked', L, ' || calls_in_body(unique[m.as_str()]).iter().any(|c| !effect_only.captures_refs_only.contains(*c))) {', ') {'),
    ('overwritten: an ArenaRef in an object with a closure is overlooked', L, '(refs_only || !self.may_hold_callable(l.ty)) && !may_hold_arena_ref(self.body, self.tcx, l.ty)', '(refs_only || !self.may_hold_callable(l.ty))'),
    ('overwritten: an object with a closure that keeps only Refs may be anything', L, '(refs_only || !self.may_hold_callable(l.ty)) &&', '{ let _ = refs_only; !self.may_hold_callable(l.ty) } &&'),
    ('overwritten: what an object of a callee holds', L, 'if kept { call_obj_caps.clone() } else { rewritable(call_obj_caps.clone()) }', '{ let _ = kept; call_obj_caps.clone() }'),
    ('a live temporary is not narrowed after a statement', L, 'let target = self.place_targets(st, &Place::local(d));\n            let clone_targets', 'let target = st.refs.get(&d).cloned().unwrap_or_else(unknown);\n            let clone_targets'),
    ('a live temporary is not narrowed after a call', L, 'let target = self.place_targets(st, &Place::local(d));\n            st.live.insert(d, Lease { target, carrier: Tg::new()', 'let target = st.refs.get(&d).cloned().unwrap_or_else(unknown);\n            st.live.insert(d, Lease { target, carrier: Tg::new()'),
    ('contract: what Phase B did not know is final', L, '            && (fx.adapts.is_empty() || !calls_closure() && calls.iter().all(|c| cur_sums.adapts.get(c) == effect_only.adapts.get(c)))\n', '            && { let _ = &calls_closure; let _ = fx; true }\n'),
    ('contract: what Phase B took a closure call for is final', L, '|| !calls_closure() && calls.iter().all(', '|| { let _ = &calls_closure; true } && calls.iter().all('),
    ('contract: a callee whose contract is better now changes nothing', L, '!calls_closure() && calls.iter().all(|c| cur_sums.adapts.get(c) == effect_only.adapts.get(c))', '!calls_closure()'),
    # The work
    ('scan: Phase B walks all contracts to drop a premise', [(L, '                    for m in scc {\n                        effect_only.adapts.remove(m);\n                    }\n', '                    effect_only.adapts.retain(|m| !scc.iter().any(|x| x == m));\n'), SCAN]),
    ('scan: Phase C walks all contracts to drop a premise', [(L, '                for m in scc {\n                    sums.adapts.remove(m);\n                }\n', '                sums.adapts.retain(|m| !scc.iter().any(|x| x == m));\n'), SCAN]),
    ('work: Phase C analyses again what Phase B settled', L, 'let dropped = scc.iter()', 'let dropped = false && scc.iter()'),
    ('work: equal types are walked too', V, '(Some(a), Some(c)) => !same(a, c) && (handles(a) || handles(c)),', '(Some(a), Some(c)) => (handles(a) || handles(c)) && !same(a, c),'),
    ('work: every flow is compared twice', V, 'self.check_flows(b, Some(si), self.stmt_flows(&s.kind));', 'self.check_flows(b, Some(si), self.stmt_flows(&s.kind)); self.check_flows(b, Some(si), self.stmt_flows(&s.kind));'),
    ('work: a pair of types is looked into again', V, '|| !seen.insert((a, b))', '|| { seen.insert((a, b)); false }'),
    ('work: a body forgets the pairs it compared', V, '    agreed.extend(seen);\n    true', '    let _ = (agreed, seen);\n    true'),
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
F = 'docs/mir/data/530/flip.py'
TOOL = [
    ('flip.py: the last of two records wins', [(F, "            need(tuple(row[1:4]) not in places, f'{at}: {\" \".join(row[1:4])} is there twice')\n", '')]),
    ('flip.py: the last of two programs wins', [(F, "            need(row[1] not in programs, f'{at}: {row[1]} is there twice')\n", '')]),
    ('flip.py: a file name is path enough', [(F, " and '/' in row[1]", '')]),
    ('flip.py: a path of one machine is path enough', [(F, " and not row[1].startswith('/')", '')]),
    ('flip.py: only common cases are compared', [(F, 'for k in sorted(old.keys() ^ new.keys())]', 'for k in ()]')]),
    ('flip.py: programs may stop elsewhere', [(F, 'if old_programs.get(p) != new_programs.get(p)]', 'if False]')]),
    ('flip.py: a file without END is complete', [(F, "    need(end is not None, f'{file}: no END, it was cut off')\n", '    end = end or (len(programs), len(cases))\n')]),
    ('flip.py: END is not compared', [(F, 'need(end == (len(programs), len(cases)),', 'need(True,')]),
    ('flip.py: arenas are not counted', [(F, 'need(edited[path] == arenas,', 'need(True,')]),
    ('flip.py: an empty file has no differences', [(F, "need(records, f'{file}: empty')", 'pass'), (F, "    need(any(k[2] != 'unedited' for k in cases), f'{file}: no arena was edited')\n", '')]),
    ('flip.py: a difference is no error', [(F, "if why[0] != change: bad.append", 'if False: bad.append')]),
    ('flip.py: the direction of a difference does not matter', [(F, 'if why[0] != change: bad.append', 'if why[0] is None: bad.append')]),
    ('flip.py: an expected difference need not happen', [(F, 'if changed.get(k) != change and k not in changed]', 'if False]')]),
    ('flip.py: a reason may be missing', [(F, 'need(len(row) == 6 and all(x.strip() for x in row),', 'need(len(row) >= 5,'), (F, '(row[4], row[5])', "(row[4], ''.join(row[5:]))")]),
    ('flip.py: the problems do not reach the exit code', [(F, 'return 1 if bad else 0', 'return 0')]),
    ('flip.py: the order of the lines shows', [(F, "for k in sorted(old.keys() & new.keys()) if old", 'for k in new if old')]),
]
TESTS = [['--test', 'executable_gate'], ['--lib', 'mir::lease'], ['--lib', 'mir::tests']]
work = sys.argv[1]; M = [(m[0], m[1] if len(m) == 2 else [m[1:]]) for m in M+TOOL if ''.join(sys.argv[2:3]) in m[0]]; M or sys.exit('FAIL: no such mutation')
idle = queue.Queue(); W = 2
keep = [x for x in subprocess.run(['git', 'ls-files', '-co', '--exclude-standard'], capture_output=True, text=True).stdout.split('\n') if x and not x.startswith(('docs/', 'tools/', 'editors/', 'assets/', 'tests/golden/'))]
for w in range(W):
    for f in keep: os.makedirs(os.path.dirname(f'{work}/{w}/{f}') or '.', exist_ok=True); shutil.copy2(f, f'{work}/{w}/{f}')
    idle.put(w)
class Broken(Exception): pass
def edited(edits):
    text = {}
    for path, old, new in edits:
        t = text.get(path) or open(path).read(); i = t.find('\n#[cfg(test)]\nmod tests {'); i = len(t) if i < 0 else i
        if t[:i].count(old) != 1: raise Broken(f'{t[:i].count(old)} places for it')
        text[path] = t[:i].replace(old, new)+t[i:]
    return text
def tool(text):
    """The tests of flip.py, on a copy."""
    with tempfile.TemporaryDirectory() as d:
        shutil.copy(os.path.dirname(F)+'/test_flip.py', d); open(d+'/flip.py', 'w').write(text[F])
        r = subprocess.run([sys.executable, '-B', 'test_flip.py'], cwd=d, capture_output=True, text=True, timeout=60)
    if not re.search(r'^Ran 10 tests', r.stderr, re.M): raise Broken(r.stderr[-1500:])
    return re.findall(r'^(?:FAIL|ERROR): (test_\S+)', r.stderr, re.M)
def compiler(text):
    w = idle.get()
    try:
        for path in text: open(f'{work}/{w}/{path}', 'w').write(text[path])
        for t in TESTS:
            r = subprocess.run(['timeout', '300', 'cargo', 'test', '-j3', '--offline', *t], cwd=f'{work}/{w}', capture_output=True, text=True); out = r.stdout+r.stderr
            failed = re.findall(r'^test (\S+) \.\.\. FAILED', out, re.M)
            if not re.search(r'^running [1-9]\d* tests?$', out, re.M) or bool(r.returncode) != bool(failed): raise Broken(out[-1500:])
            if failed: return failed
        return []
    finally: [shutil.copy(path, f'{work}/{w}/{path}') for path in text]; idle.put(w)
def one(m):
    what, edits = m
    try: text = edited(edits); failed = tool(text) if F in text else compiler(text)
    except (Broken, subprocess.TimeoutExpired) as e: return f'{what}: BROKEN, it says nothing: {e}'
    return f'{what}: '+('caught by '+', '.join(sorted(set(x.split('::')[-1] for x in failed))) if failed else 'NOT CAUGHT')
out = []
with cf.ThreadPoolExecutor(W) as ex:
    for line in ex.map(one, M): out.append(line); print(line, flush=True)
bad = sum(': caught by ' not in x for x in out); print(f'{len(out)-bad} of {len(out)} caught'); sys.exit(1 if bad else 0)
