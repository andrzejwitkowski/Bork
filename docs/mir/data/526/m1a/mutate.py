"""mutate.py WORK_DIR [WORD] : every condition of src/mir/rehome.rs taken out, one at a time, on copies of the compiler without LLVM, three side by side. A mutation counts as caught only if tests started
and one failed. WORD: only the mutations with it in their name. Repo root."""
import concurrent.futures as cf, queue, re, shutil, subprocess, sys, os
F = 'src/mir/rehome.rs'
M = [
    ('statements are not adjacent', "block.stmts.windows(3).enumerate()", "block.stmts.iter().filter(|s| !matches!(s.kind, StmtKind::Alloc { .. } | StmtKind::CollectionSafepoint | StmtKind::StorageLive(_))).cloned().collect::<Vec<_>>().windows(3).enumerate()"),
    ('t2 is used again', " && facts.mentions(*t2) == 2", " && facts.mentions(*t2) >= 1"),
    ('t1 is used again', "facts.mentions(*t1) == 2", "facts.mentions(*t1) >= 1"),
    ('a mention in a terminator does not count', "                        mentions[l.0 as usize] += 1;\n                        against", "                        against"),
    ('t2 need not be a temporary', "        && temp(t2)\n", "        && t2.is_bare()\n"),
    ('t1 need not be a temporary', "        && temp(t1)\n", "        && t1.is_bare()\n"),
    ('what is stored is not what was rehomed', "stored == t2\n        && temp(t2)", "temp(t2)"),
    ('t1 is not what was taken', "if dst == t1 => src,", "if dst == t1 || dst.is_bare() => src,"),
    ('another owner', "        && owner == slot_owner\n", "        && (owner == slot_owner || *slot_owner == ArenaTarget::Root)\n"),
    ('another region', "        && rehome.region == store.region\n", ""),
    ('a variable is a slot', "        && !slot.is_bare()\n", ""),
    ('the plain rehome too', "value: Operand::Move(t1), adaptive: true }", "value: Operand::Move(t1), .. }"),
    ('the plain store too', "value: Operand::Move(stored), adaptive: true, .. }", "value: Operand::Move(stored), .. }"),
    ('t1 may be a `Ref`', "tcx.is_managed_ref(l.ty) && !tcx.is_adap_ref(l.ty)", "tcx.is_managed_ref(l.ty)"),
    ('t1 may be anything', "tcx.is_managed_ref(l.ty) && !tcx.is_adap_ref(l.ty)", "!tcx.is_adap_ref(l.ty)"),
    ('a field is a source', "| RefOp::MoveOut { dst, src }) => is_l(src) && !is_l(dst),", "| RefOp::MoveOut { dst, src }) => src.local == l && !is_l(dst),"),
    ('any local is a source', " && facts.lexical[source.0 as usize]", ""),
    ('a temporary behind a local is a source', "            lexical[i] = named[i];\n", "            lexical[i] = true;\n"),
    ('a parameter is a source', "matches!(d.kind, LocalKind::Val | LocalKind::Var)", "matches!(d.kind, LocalKind::Val | LocalKind::Var | LocalKind::Arg)"),
    ('a temporary is a source', "matches!(d.kind, LocalKind::Val | LocalKind::Var)", "matches!(d.kind, LocalKind::Val | LocalKind::Var | LocalKind::Temp)"),
    ('an unknown use of the source is harmless', "        StmtKind::RegisterDrop { place, .. } => is_l(place),\n        _ => false,\n", "        _ => true,\n"),
    ('a local filled from a field', "| RefOp::MoveOut { src, .. }) if src.is_bare() => Says::As(src.local),", "| RefOp::MoveOut { src, .. }) => if src.is_bare() { Says::As(src.local) } else { Says::Harmless },"),
    ('nothing writes the temporary', "let mut made = named.clone();", "let mut made = vec![true; n];"),
    ('a call that writes the temporary', "(named[l.0 as usize] || writes)", "(named[l.0 as usize] || writes && false)"),
    ('a call that writes the source', "(named[l.0 as usize] || writes)", "(!named[l.0 as usize] && writes)"),
    ('made for any arena', "            _ => false,\n        };\n        // Per local", "            _ => true,\n        };\n        // Per local"),
    ('nobody waits', "                                waits[i] += 1;\n", ""),
    ('one good reason is enough', "if waits[w] == 0 && !against[w]", "if !against[w]"),
    ('what is against a local is forgotten', "if waits[w] == 0 && !against[w]", "if waits[w] == 0"),
    ('every place searches the body', "    let facts = Facts::of(body, tcx);\n", "    let facts = Facts::of(body, tcx);\n    places.iter().for_each(|_| { Facts::of(body, tcx); });\n"),
    ('nothing is found', "                places.push(((b, i + 1), locals));\n", "                if locals.0 .0 == u32::MAX { places.push(((b, i + 1), locals)); }\n"),
    ('the statement before', "places.push(((b, i + 1), locals));", "places.push(((b, i), locals));"),
]
work = sys.argv[1]; M = [m for m in M if ''.join(sys.argv[2:3]) in m[0]]; idle = queue.Queue(); keep = [x for x in subprocess.run(['git', 'ls-files'], capture_output=True, text=True).stdout.split('\n') if x and not x.startswith(('docs/', 'tools/', 'editors/'))]
for w in range(3):
    for f in keep: os.makedirs(os.path.dirname(f'{work}/{w}/{f}') or '.', exist_ok=True); shutil.copy2(f, f'{work}/{w}/{f}')
    idle.put(w)
def one(m):
    what, old, new = m; text = open(F).read(); i = text.index('#[cfg(test)]\nmod tests'); assert text[:i].count(old) == 1, (what, text[:i].count(old)); w = idle.get()
    try:
        open(f'{work}/{w}/{F}', 'w').write(text[:i].replace(old, new)+text[i:]); r = subprocess.run(['cargo', 'test', '-j2', '--offline', '--lib', 'mir::rehome'], cwd=f'{work}/{w}', capture_output=True, text=True, timeout=400); out = r.stdout+r.stderr
        assert re.search(r'^running \d+ tests?$', out, re.M), (what, out[-1500:])
        return f'{what}: '+('caught by '+', '.join(sorted(set(x.split('::')[-1] for x in re.findall(r'^test (\S+) \.\.\. FAILED', out, re.M)))) if r.returncode else 'NOT CAUGHT')
    finally: idle.put(w)
with cf.ThreadPoolExecutor(3) as ex: out = list(ex.map(one, M))
print('\n'.join(out)); print(f'{sum("NOT CAUGHT" not in x for x in out)} of {len(out)} caught')
