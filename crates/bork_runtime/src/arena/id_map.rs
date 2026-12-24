//! The maps keyed by `ArenaId`, with a hash made for that key (#518, M2).
//!
//! The runtime gives out the ids itself, counting up and never one twice. The splitmix64 finalizer spreads such keys as well as SipHash does and is inlined
//! (`docs/mir/data/518/m0/hash-dist.md`). It is **not cryptographic** and does not withstand chosen keys, so these maps take the runtime's own ids only, never a
//! key a program can choose: no strings, no user keys, no general containers.
//!
//! **Seeds.** Every map that is made anew gets another seed than the maps of its thread before it: the next in a sequence that starts at random and goes on in
//! fixed steps, so the seeds differ but are not independent draws. A move and `mem::take` carry the seed with the map, `clone` copies it, nothing changes it.
//! Filling a growing map in the order of another one with the same seed takes superlinear time: that order is the one in which the ids collide.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher, RandomState};

use super::ArenaId;

pub(super) type IdMap<V> = HashMap<ArenaId, V, IdHash>;
pub(super) type IdSet = HashSet<ArenaId, IdHash>;

thread_local! {
    /// The seed of the next map made on this thread. The first one is random, from the generator the standard maps use.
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
