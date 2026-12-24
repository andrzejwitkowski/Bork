"""Every map keyed by ArenaId goes through arena/amap.rs. Exact replacements, each must match."""
import pathlib, re
S = pathlib.Path('crates/bork_runtime/src/arena.rs'); P = pathlib.Path('crates/bork_runtime/src/arena/policy.rs'); G = pathlib.Path('crates/bork_runtime/src/arena/destroy_set.rs')
def sub(f, pairs):
    t = f.read_text()
    for a, b, n in pairs:
        assert t.count(a) == n, (f.name, a, t.count(a)); t = t.replace(a, b)
    f.write_text(t)
sub(S, [
    ('pub(crate) mod epoch;', 'pub(crate) mod epoch;\nmod amap;', 1),
    ('    controls: HashMap<ArenaId, ArenaControl>,', '    controls: amap::Map<ArenaControl>,', 1),
    ('let mut controls = HashMap::new();', 'let mut controls: amap::Map<ArenaControl> = amap::tag(amap::Map::default(), amap::CONTROLS);', 1),
    ('controls: &mut HashMap<ArenaId, ArenaControl>', 'controls: &mut amap::Map<ArenaControl>', 2), ('controls: &HashMap<ArenaId, ArenaControl>', 'controls: &amap::Map<ArenaControl>', 2),
    ('use std::collections::{HashMap, VecDeque};', 'use std::collections::VecDeque;\n#[cfg(any(test, feature = "debug-runtime"))]\nuse std::collections::HashMap;', 1),
    ('    static RUNTIME: RefCell<RuntimeState> = RefCell::new(RuntimeState::new());',
     '    #[cfg(not(count))]\n    static RUNTIME: RefCell<RuntimeState> = RefCell::new(RuntimeState::new());\n    #[cfg(count)]\n    static RUNTIME: amap::Borrows<RuntimeState> = amap::Borrows(RefCell::new(RuntimeState::new()));', 1)])
t = P.read_text(); n = t.count('HashMap<ArenaId, ArenaControl>'); assert n == 9, n
t = t.replace('HashMap<ArenaId, ArenaControl>', 'amap::Map<ArenaControl>')
P.write_text(t)
sub(P, [
    ('use std::collections::HashMap;\n', '', 1),
    ('use super::{ArenaControl,', 'use super::{amap, ArenaControl,', 1),
    ('    pos: HashMap<ArenaId, usize>,', '    pos: amap::Map<usize>,', 1),
    ('    many: HashMap<ArenaId, usize>,', '    many: amap::Map<usize>,', 1),
    ('many: HashMap::new()', 'many: amap::tag(amap::Map::default(), amap::MANY)', 1),
    ('r.next = Membership::default();', 'r.next = Membership::tagged(amap::CAND);', 1),
    ('let next = std::mem::take(&mut r.next);', 'let next = std::mem::replace(&mut r.next, Membership::tagged(amap::CAND));', 1),
    ('let mut m = Membership::default();', 'let mut m = Membership::tagged(amap::D);', 1),
    ('Trial { hybrid: mode == GcMode::RcHybrid, ..Trial::default() }', 'Trial { hybrid: mode == GcMode::RcHybrid, next: Membership::tagged(amap::CAND), ..Trial::default() }', 1),
    ('impl Membership {\n    pub(super) fn insert', 'impl Membership {\n    fn tagged(tag: u8) -> Self {\n        Self { ids: Vec::new(), pos: amap::tag(amap::Map::default(), tag) }\n    }\n\n    pub(super) fn insert', 1),
])
sub(G, [('use std::collections::HashSet;\n\n', '', 1), ('let mut seen = HashSet::new();', 'let mut seen = amap::Set::default();', 1)])

A = pathlib.Path('crates/bork_runtime/src/arena/amap.rs'); t = A.read_text(); a = '        pub(in crate::arena) fn clear(&mut self) {'; assert t.count(a) == 1
A.write_text(t.replace(a, '        pub(in crate::arena) fn shrink_to_fit(&mut self) {\n            self.map.shrink_to_fit()\n        }\n'+a))
# The batch becomes S: from here on its hashes are those of S and not of the candidates.
t = P.read_text(); a = '            Batch::Incremental(mut seed) => {\n'; assert t.count(a) == 1
P.write_text(t.replace(a, a+'                seed.pos = amap::tag(seed.pos, amap::S);\n'))
