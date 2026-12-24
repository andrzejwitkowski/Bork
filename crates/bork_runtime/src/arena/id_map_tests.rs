//! The maps keyed by `ArenaId` (#518, M2): how well the hash spreads the ids a domain can hold, and that every map has a seed of its own.

use std::collections::HashSet;
use std::hash::BuildHasher;

use super::collector_tests::{collector_test, gated_pair, RC};
use super::id_map::{mix, IdHash, IdMap, NEXT_SEED};
use super::destroy_tests::{log, ring};
use super::policy_tests::run;
use super::*;

/// A table as the standard map has it: the place comes from the low bits of the hash, the tag from the top seven, 16 places are looked at together, the next
/// group is one group further away each time. The map itself does not say how far it searches.
struct Table {
    tags: Vec<u8>,
    len: usize,
}

const FREE: u8 = 255;

impl Table {
    fn new(places: usize) -> Self {
        assert!(places.is_power_of_two() && places >= 16);
        Self { tags: vec![FREE; places], len: 0 }
    }

    /// Groups looked at until one has a free place, and that place.
    fn walk(&self, hash: u64) -> (usize, usize) {
        let mask = self.tags.len() - 1;
        let (mut at, mut groups) = (hash as usize & mask, 1);
        loop {
            if let Some(free) = (0..16).map(|i| (at + i) & mask).find(|&i| self.tags[i] == FREE) {
                return (groups, free);
            }
            at = (at + 16 * groups) & mask;
            groups += 1;
        }
    }

    fn insert(&mut self, hash: u64) -> usize {
        let (groups, at) = self.walk(hash);
        self.tags[at] = (hash >> 57) as u8;
        self.len += 1;
        groups
    }
}

fn hasher(seed: u64) -> impl Fn(usize) -> u64 {
    let state = IdHash { seed };
    move |id| state.hash_one(ArenaId::new(id))
}

/// Sets of ids a domain can hold. Ids count up and are never reused; what is left of them depends on which arenas live long.
fn ids(set: &str, n: usize) -> Vec<usize> {
    match set {
        "all" => (2..n + 2).collect(),
        "every second" => (1..=n).map(|i| 2 * i).collect(),
        "one of about a thousand" => (0..n).map(|i| 1000 * i + 2 + mix(i as u64) as usize % 1000).collect(),
        "three of every thousand" => (0..n).map(|i| i / 3 * 1000 + i % 3 + 2).collect(),
        "old and new" => (0..n).map(|i| if i < n / 2 { i + 2 } else { 5_000_000_000 + i }).collect(),
        _ => {
            let step: u32 = set.strip_prefix("step 2^").unwrap().parse().unwrap();
            (1..=n).map(|i| i << step).collect()
        }
    }
}

const SETS: [&str; 9] = ["all", "every second", "one of about a thousand", "three of every thousand", "old and new", "step 2^6", "step 2^10", "step 2^16", "step 2^24"];

/// Groups per search for an id that is absent, the longest search there is. An ideal random hash needs 1.16 in a table with 3000 of 4096 places taken and 1.9
/// with 57,000 of 65,536 (SipHash: worst seed of many 1.28 and 1.97, `docs/mir/data/518/m0/hash-dist.md`).
#[test]
fn ids_spread_like_random_numbers() {
    for (n, places, seeds, mean, worst) in [(3000, 4096, 40, 1.20, 1.45), (57_000, 65_536, 3, 2.05, 2.15)] {
        for set in SETS {
            let ids = ids(set, n);
            let per_seed: Vec<f64> = (0..seeds)
                .map(|s| {
                    // Seeds as the maps of one thread get them, and the plain numbers a bad generator could give.
                    let hash = hasher(if s % 2 == 0 { mix(7).wrapping_add((s as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)) } else { s as u64 });
                    let mut table = Table::new(places);
                    ids.iter().for_each(|&id| {
                        table.insert(hash(id));
                    });
                    // Ids between and above the ones that are there.
                    let absent = (0..n).map(|i| 3_000_000_000 + 7 * i);
                    absent.map(|id| table.walk(hash(id)).0).sum::<usize>() as f64 / n as f64
                })
                .collect();
            let (m, w) = (per_seed.iter().sum::<f64>() / seeds as f64, per_seed.iter().fold(0.0, |a: f64, &b| a.max(b)));
            assert!(m <= mean && w <= worst, "{set}, {n} ids: {m:.3} groups per search, worst seed {w:.3}");
        }
    }
}

/// The tag tells the ids of one group apart before any is compared.
#[test]
fn tags_are_spread_too() {
    for set in SETS {
        let hash = hasher(mix(3));
        let mut tags = [0usize; 128];
        ids(set, 128 * 200).iter().for_each(|&id| tags[(hash(id) >> 57) as usize] += 1);
        // 200 each, with a standard deviation of 14.
        assert!(tags.iter().all(|&n| (130..270).contains(&n)), "{set}: {tags:?}");
    }
}

/// Groups looked at per id when the ids are copied from a table with the seed `from` into a growing one with the seed `to`, in the order of the first table.
fn copy(n: usize, places: usize, from: u64, to: u64) -> f64 {
    let (from, to) = (hasher(from), hasher(to));
    let mut order: Vec<_> = (2..n + 2).map(|id| (from(id) as usize & (places - 1), id)).collect();
    order.sort_unstable();
    let (mut table, mut held, mut groups) = (Table::new(16), Vec::new(), 0);
    for (_, id) in order {
        if table.len == table.tags.len() / 8 * 7 {
            table = Table::new(2 * table.tags.len());
            // The map moves its members in the order of their places.
            held.sort_unstable_by_key(|&id| to(id) as usize & (table.tags.len() / 2 - 1));
            held.iter().for_each(|&id| groups += table.insert(to(id)));
        }
        held.push(id);
        groups += table.insert(to(id));
    }
    groups as f64 / n as f64
}

/// Reading one map in its order while another grows is what makes a shared seed expensive, the more so the larger the maps: all that comes next belongs to the same part of the smaller table.
/// The gate copies the controls into D that way; today it makes room first, but nothing should depend on that.
#[test]
fn a_map_can_be_copied_into_another() {
    // 60% of a power of two: the copy is nearly full while the last ids arrive.
    let (n, places) = (39_300, 65_536);
    for first in 1..=4 {
        NEXT_SEED.set(mix(first));
        let (a, b) = (IdHash::default().seed, IdHash::default().seed);
        let (own, shared) = (copy(n, places, a, b), copy(n, places, a, a));
        assert!(own < 4.0, "{own:.1} groups per id with the seeds of two maps, {a:#x} and {b:#x}");
        assert!(shared > 8.0, "the test has to see a shared seed: {shared:.1}, with two seeds {own:.1}");
    }
}

/// A seed is drawn when a map is made, and then it stays: whatever the map does, its ids are found again.
#[test]
fn the_seed_belongs_to_the_map() {
    let seeds: HashSet<u64> = (0..1000).map(|_| IdMap::<usize>::default().hasher().seed).collect();
    assert_eq!(seeds.len(), 1000, "two maps with one seed");
    if std::env::var_os("BORK_TEST_MAP_SEED").is_none() {
        let first = || std::thread::spawn(|| IdHash::default().seed).join().unwrap();
        assert_ne!(first(), first(), "every thread starts at random");
    }

    let mut map = IdMap::<usize>::default();
    let (seed, next) = (map.hasher().seed, NEXT_SEED.get());
    let full = |map: &IdMap<usize>, ids: std::ops::Range<usize>| {
        assert_eq!(map.len(), ids.len());
        assert!(ids.clone().all(|i| map.get(&ArenaId::new(i)) == Some(&i)) && !map.contains_key(&ArenaId::new(ids.end)));
        assert_eq!(map.hasher().seed, seed);
    };
    for i in 1..=5000 {
        map.insert(ArenaId::new(i), i); // grows
    }
    full(&map, 1..5001);
    for i in 1..=40_000 {
        map.remove(&ArenaId::new(i)); // the marks of removed ids fill the table: it is rebuilt in place
        map.insert(ArenaId::new(5000 + i), 5000 + i);
    }
    full(&map, 40_001..45_001);
    for i in 40_101..45_001 {
        map.remove(&ArenaId::new(i));
    }
    map.shrink_to_fit();
    full(&map, 40_001..40_101);
    let mut twin = map.clone();
    twin.insert(ArenaId::new(1), 1);
    full(&map, 40_001..40_101);
    let taken = std::mem::take(&mut map);
    full(&taken, 40_001..40_101);
    // Only the empty map that `take` left behind drew a seed.
    assert_ne!(map.hasher().seed, seed);
    assert_eq!(map.hasher().seed, next);
}

/// Equal ids have equal hashes in one map, however the id was made, and every id has a hash of its own.
#[test]
fn equal_ids_hash_alike() {
    let hash = IdHash::default();
    let mut seen = HashSet::new();
    for raw in (1..10_000).chain((14..64).map(|bit| 1 << bit)).chain([usize::MAX]) {
        let (id, again) = (ArenaId::new(raw), ArenaId::from_token(ArenaId::new(raw).token()));
        assert_eq!(id, again);
        assert_eq!(hash.hash_one(id), hash.hash_one(again));
        assert!(seen.insert(hash.hash_one(id)), "{raw} has the hash of another id");
    }
}

/// The maps of a domain: the controls, D, and the candidates before and after a batch was taken from them.
#[test]
fn the_maps_of_a_domain_have_different_seeds() {
    collector_test(RC, || unsafe {
        gated_pair();
        let mut seeds = HashSet::new();
        for _ in 0..3 {
            RUNTIME.with(|r| {
                let mut r = r.borrow_mut();
                seeds.extend([r.controls.hasher().seed, r.policy.membership().unwrap().seed()]);
                seeds.insert(r.policy.candidate_seed().unwrap());
                r.policy.consume_settled();
            });
        }
        assert_eq!(seeds.len(), 2 + 3, "one for the controls, one for D, one for every buffer of candidates");
    });
}

/// With the same first seed a run repeats exactly, down to the order of D and of the drops in one garbage set; with another one both orders change.
#[test]
fn the_same_seed_replays_a_run() {
    let orders = |seed: u64| {
        run(move || unsafe {
            NEXT_SEED.set(seed); // before the first map of the thread, the one of the controls
            let nodes = ring(50); // its last edge opens the gate, which lists D in the order of the controls
            let d: Vec<_> = RUNTIME.with(|r| r.borrow().policy.membership().unwrap().ids().iter().map(|id| id.as_usize()).collect());
            assert_eq!(collector::force_collect(), nodes.len() as i64);
            assert_eq!(log().len(), nodes.len());
            (d, log())
        })
    };
    let ((d, drops), (other_d, other_drops)) = (orders(1), orders(2));
    assert_eq!(orders(1), (d.clone(), drops.clone()));
    assert_ne!(d, other_d);
    assert_ne!(drops, other_drops);
}
