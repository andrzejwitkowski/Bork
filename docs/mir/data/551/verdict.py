"""How a run of the compiler ended. Shared by compare.py, programs.py and search.py, so that none of them takes a compiler that dies for one that refuses a program."""
import re
ICE = re.compile(r'panicked at|internal (?:compiler )?error')
# `file:line:column: error: type: ..`, without a place where there is none.
DIAGNOSTIC = re.compile(r'^[^\n]*?error: (?:parse|type|ownership|codegen): \S', re.M)

def verdict(code, said):
    """accepted, refused (exit 1 with a diagnostic), ice (it says that it is at fault, whatever the exit code), crash (a signal), silent (any other end)"""
    if code < 0: return 'crash'
    if ICE.search(said): return 'ice'
    if code == 0: return 'accepted'
    return 'refused' if code == 1 and DIAGNOSTIC.search(said) else 'silent'
