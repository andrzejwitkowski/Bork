"""Mutations of the truncated closure, one at a time on a copy of the runtime crate. usage: mutate.py <empty work dir>  (from the repo root)"""
import os, re, shutil, subprocess, sys

P, C = 'arena/policy.rs', 'arena/collector.rs'
M = [
    ('stops at an arena without a root of its own', P, '    rooted(c)\n}\n\n/// Whether the owner hint', '    c.strong_count > 0\n}\n\n/// Whether the owner hint'),
    ('an unknown bound counts as zero', P, '    c.internal_max.get().is_some_and(|bound| c.strong_count > bound)', '    c.strong_count > c.internal_max.get().unwrap_or(0)'),
    ('leases of owners that were not visited are subtracted', P, '            .checked_sub(internal[i])', '            .checked_sub(internal[i].max(c.internal_max.get().unwrap_or(0)).min(c.strong_count))'),
    ('a due Full runs as a (truncated) Incremental', P, 'let full = force_full || r.full_due();', 'let full = force_full;'),
    ('the ordinary poll truncates', C, 'let truncate = tracked && !', 'let truncate = entry != Entry::Force && !matches!(cause, Cause::Eager) && !'),
    ('EAGER truncates', C, 'let truncate = tracked && !', 'let truncate = entry == Entry::PollTracked && !'),
    ('a candidate is lost', P, '                let next = std::mem::take(&mut r.next);', '                let mut next = std::mem::take(&mut r.next);\n                if let Some(&x) = next.ids.first() {\n                    next.remove(x);\n                }'),
    ('the lookup is kept for the wrong arena', P, '                            let c = controls.get(&tid);\n                            if truncate {', '                            let c = controls.get(&tid);\n                            if truncate && c.is_some_and(is_boundary) {\n                                found.push(c);\n                            }\n                            if truncate {'),
    ('a certificate outlives a change of the graph', P, '        if self.cert? != token {', '        if self.cert? != token && token.is_current() && self.few.len() > usize::MAX - 1 {'),
    ('a certificate ignores counts below its base', P, '        if self.below > 0 {', '        if self.below > usize::MAX - 1 {'),
    ('a truncated analysis with garbage certifies', C, '.filter(|_| tracked && analysis.garbage.is_empty())', '.filter(|_| tracked)'),
    ('the oracle does not look at the boundary', C, '        let wrong: Vec<usize> = ids(boundary)', '        let wrong: Vec<usize> = ids(&[])'),
]
work = sys.argv[1]; src = 'crates/bork_runtime'
shutil.rmtree(f'{work}/rt/src', ignore_errors=True); shutil.copytree(src, f'{work}/rt', dirs_exist_ok=True, ignore=shutil.ignore_patterns('target')); open(f'{work}/rt/Cargo.toml', 'a').write('\n[workspace]\n')
survived = 0
for what, file, old, new in [('(no mutation)', P, '', '')] + M:
    path = f'{work}/rt/src/{file}'; text = open(f'{src}/src/{file}').read()
    if old: assert text.count(old) == 1, (what, text.count(old))
    open(path, 'w').write(text.replace(old, new) if old else text)
    r = subprocess.run(['cargo', 'test', '-j4', '--lib', '--', '--test-threads=6', '--nocapture'], cwd=f'{work}/rt', capture_output=True, text=True, timeout=200)
    out = r.stdout + r.stderr
    failed = sorted(set(re.findall(r'^test (\S+) \.\.\. FAILED|^    (arena::\S+)$', out, re.M))); named = sorted({(a or b).replace('arena::', '') for a, b in failed})
    oracle = sorted(set(re.findall(r'collector aborted: (.*?)[:\[]? ?(?:\[|entry=|$)', out, re.M)))
    aborted = 'SIGABRT' in out
    if 'could not compile' in out: print('DOES NOT COMPILE', what, out[-600:]); sys.exit(1)
    caught = bool(failed) or aborted
    survived += bool(old) and not caught
    print(f"{'caught' if caught else 'passes'} | {what} | {'aborts the test process: ' + '; '.join(oracle) + '; ' if aborted else ''}{', '.join(named[:6])}{' ...' if len(named) > 6 else ''}", flush=True)
    open(path, 'w').write(text)
print('survived:', survived)
