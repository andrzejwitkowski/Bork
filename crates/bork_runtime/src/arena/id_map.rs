//! The maps keyed by `ArenaId`, with a hash made for that key (#518, M2).
//!
//! An id is one number the runtime gives out itself: it counts up and is never reused. It takes no SipHash to spread such keys. The splitmix64 finalizer does it
//! as well (`docs/mir/data/518/m0/hash-dist.md`) and is inlined. It does **not** withstand keys chosen by an adversary, so nothing a program can choose may use
//! these maps: no strings, no user keys, no general containers.
//!
//! **Every map has a random seed of its own**, drawn when the map is made and kept as long as it lives; it moves and is cloned with the map. Two maps must not
//! share one: whoever copies a map into another reads the ids in the order of their hashes, and for a growing map with the same seed that is the order in which
//! they collide. A prototype whose table of D grew while the gate opened got superlinear that way.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher, RandomState};

use super::ArenaId;

pub(super) type IdMap<V> = HashMap<ArenaId, V, IdHash>;
pub(super) type IdSet = HashSet<ArenaId, IdHash>;

thread_local! {
    /// The seed of the next map of this thread. The first one comes from the generator the standard maps use.
    pub(super) static NEXT_SEED: Cell<u64> = Cell::new(first_seed());
}

fn first_seed() -> u64 {
    let seed = RandomState::new().hash_one(0);
    // A failed test shows its seed, and with that in the environment it repeats: the order of the maps depends on nothing else.
    #[cfg(test)]
    let seed = std::env::var("BORK_TEST_MAP_SEED").map_or(seed, |s| s.parse().expect("BORK_TEST_MAP_SEED is a number"));
    #[cfg(test)]
    eprintln!("BORK_TEST_MAP_SEED={seed}");
    seed
}

#[derive(Clone)]
pub(super) struct IdHash {
    pub(super) seed: u64,
}

impl Default for IdHash {
    #[inline]
    fn default() -> Self {
        Self { seed: NEXT_SEED.with(|next| next.replace(next.get().wrapping_add(0x9e37_79b9_7f4a_7c15))) }
    }
}

impl BuildHasher for IdHash {
    type Hasher = IdHasher;

    #[inline]
    fn build_hasher(&self) -> IdHasher {
        IdHasher(self.seed)
    }
}

pub(super) struct IdHasher(u64);

impl Hasher for IdHasher {
    #[inline]
    fn write_usize(&mut self, id: usize) {
        self.0 = mix(self.0 ^ id as u64);
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("only an `ArenaId` is hashed here");
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

/// The splitmix64 finalizer. The map takes the place of a key from the low bits and its tag from the top seven, so both ends have to be mixed.
#[inline]
pub(super) fn mix(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
