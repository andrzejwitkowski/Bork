"""branches.py PATCH..: the branches a patch adds, by the rule frozen in step A5 of #569: added lines of `src/` outside of tests, every `=>` of a `match`, every `if`, `while` and
`let .. else`. Comments and strings do not count. What both variants share is in common.patch and is not counted for either."""
import re, sys
for patch in sys.argv[1:]:
    n, file, test = {'arms': 0, 'if': 0, 'while': 0, 'let-else': 0}, '', False
    for line in open(patch):
        if line.startswith('+++ '): file, test = line[6:].strip(), 'test' in line
        elif line.startswith('+') and file.startswith('src/') and not test:
            code = re.sub(r'"(\\.|[^"\\])*"', '""', line[1:]).split('//')[0]
            n['arms'] += len(re.findall(r'=>', code)); n['if'] += len(re.findall(r'\bif\b', code))
            n['while'] += len(re.findall(r'\bwhile\b', code)); n['let-else'] += len(re.findall(r'\belse \{ (?:return|continue)|\) else \{$|let .*\belse\b', code)) if 'if ' not in code else 0
    print(patch.split('/')[-1], sum(n.values()), n)
