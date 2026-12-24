//! hashq.rs: quality and cost of the hash candidates for ArenaId (#518 M0). `hashq dist` counts, `hashq time` measures.
//! The table is modelled as hashbrown has it: bucket from the low bits, tag from the top 7, groups of 16, triangular probing, load at most 7/8.
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::hint::black_box;
use std::time::Instant;

const NAMES: [&str; 6] = ["sip", "fold", "fold2", "split", "mul", "id"];
const G: u64 = 0x9e37_79b9_7f4a_7c15;
fn mix<const K: usize>(seed: u64, x: u64) -> u64 {
    match K {
        1 => { let p = u128::from(x ^ seed) * u128::from(G); (p as u64) ^ ((p >> 64) as u64) }
        2 => { let p = u128::from(x ^ seed) * u128::from(seed.rotate_left(32) | 1); (p as u64) ^ ((p >> 64) as u64) }
        3 => { let mut x = x ^ seed; x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9); x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb); x ^ (x >> 31) }
        4 => (x ^ seed).wrapping_mul(G),
        _ => x,
    }
}
#[derive(Clone, Copy)]
struct Seeded<const K: usize>(u64);
struct One<const K: usize>(u64);
impl<const K: usize> BuildHasher for Seeded<K> { type Hasher = One<K>; #[inline] fn build_hasher(&self) -> One<K> { One(self.0) } }
impl<const K: usize> Hasher for One<K> {
    #[inline] fn write_usize(&mut self, x: usize) { self.0 = mix::<K>(self.0, x as u64) }
    fn write(&mut self, _: &[u8]) { unreachable!() }
    #[inline] fn finish(&self) -> u64 { self.0 }
}
type Hash = Box<dyn Fn(u64) -> u64>;
fn hash(kind: usize, seed: u64) -> Hash {
    match kind {
        0 => { let s = RandomState::new(); Box::new(move |x| s.hash_one(x as usize)) }
        1 => Box::new(move |x| mix::<1>(seed, x)), 2 => Box::new(move |x| mix::<2>(seed, x)), 3 => Box::new(move |x| mix::<3>(seed, x)),
        4 => Box::new(move |x| mix::<4>(seed, x)), _ => Box::new(|x| x),
    }
}
struct Table { tags: Vec<u8>, mask: usize, len: usize }
impl Table {
    fn new(buckets: usize) -> Self { Self { tags: vec![255; buckets], mask: buckets - 1, len: 0 } }
    /// Groups looked at until one has a free place, and the tags equal to that of `h` on the way (key comparisons of a miss).
    fn walk(&self, h: u64) -> (usize, usize, usize) {
        let (mut pos, mut stride, mut groups, mut equal) = (h as usize & self.mask, 0, 1, 0);
        loop {
            let mut free = None;
            for i in 0..16.min(self.mask + 1) {
                let t = self.tags[(pos + i) & self.mask];
                if t == 255 { free = free.or(Some((pos + i) & self.mask)); } else if t == (h >> 57) as u8 { equal += 1; }
            }
            if let Some(at) = free { return (groups, equal, at); }
            stride += 16; pos = (pos + stride) & self.mask; groups += 1;
        }
    }
    fn insert(&mut self, h: u64) -> usize { let (g, _, at) = self.walk(h); self.tags[at] = (h >> 57) as u8; self.len += 1; g }
}
fn buckets(n: usize) -> usize { if n < 4 { 4 } else if n < 8 { 8 } else { (n * 8 / 7).next_power_of_two() } }
fn rng(s: &mut u64) -> u64 { *s = s.wrapping_add(G); mix::<3>(0, *s) }
fn keys(set: &str, n: usize) -> Vec<u64> {
    let (n64, mut s) = (n as u64, 7);
    match set {
        "sequence" => (2..n64 + 2).collect(),
        "sparse 1/1000" => { let mut x = 1; (0..n).map(|_| { x += 1 + rng(&mut s) % 2000; x }).collect() }
        "3 of 1000" => (0..n64).map(|i| i / 3 * 1000 + i % 3 + 2).collect(),
        "old and new" => (2..n64 / 2 + 2).chain((0..n64 - n64 / 2).map(|i| 5_000_000_000 + i)).collect(),
        "even" => (1..=n64).map(|i| 2 * i).collect(),
        _ => { let k: u32 = set.strip_prefix("step 2^").unwrap().parse().unwrap(); (0..n64).map(|i| (i + 1) << k).collect() }
    }
}
const SETS: [&str; 9] = ["sequence", "even", "sparse 1/1000", "3 of 1000", "old and new", "step 2^6", "step 2^10", "step 2^16", "step 2^24"];
fn dist() {
    println!("Groups looked at and extra key comparisons, 1.000 and 0.00 are ideal; mean over seeds (worst seed). Load: 3000 of 4096, 57,000 of 65,536.\n");
    println!("| keys | n | hash | groups per hit | longest | groups per miss | comparisons per miss |\n|---|---|---|---|---|---|---|");
    let parts: Vec<String> = std::thread::scope(|sc| SETS.map(|set| sc.spawn(move || { let mut out = String::new();
        for (n, seeds) in [(14, 2000), (3000, 200), (57_000, 20)] {
            let all = keys(set, 2 * n); let (ks, others) = if set == "old and new" { let k = keys(set, n); let o = (0..n as u64).map(|i| 3_000_000_000 + i).collect::<Vec<_>>(); (k, o) } else { (all[..n].to_vec(), all[n..].to_vec()) };
            for kind in 0..6 {
                if kind > 3 && n > 3000 { continue; } // quadratic for the wide steps
                let mut r = vec![]; let mut s = 1;
                for _ in 0..match kind { 5 => 1, 4 => seeds.min(20), _ => seeds } {
                    let h = hash(kind, rng(&mut s)); let mut t = Table::new(buckets(n));
                    let g: Vec<usize> = ks.iter().map(|&k| t.insert(h(k))).collect();
                    let m: Vec<_> = others.iter().map(|&k| t.walk(h(k))).collect();
                    r.push([g.iter().sum::<usize>() as f64 / n as f64, *g.iter().max().unwrap() as f64, m.iter().map(|x| x.0).sum::<usize>() as f64 / n as f64, m.iter().map(|x| x.1).sum::<usize>() as f64 / n as f64]);
                }
                let f = |i: usize| (r.iter().map(|x| x[i]).sum::<f64>() / r.len() as f64, r.iter().map(|x| x[i]).fold(0., f64::max));
                out += &format!("| {set} | {n} | {} | {:.3} ({:.3}) | {:.0} | {:.3} ({:.3}) | {:.2} ({:.2}) |", NAMES[kind], f(0).0, f(0).1, f(1).1, f(2).0, f(2).1, f(3).0, f(3).1);
                out.push('\n');
            }
        }
        out
    })).map(|t| t.join().unwrap()).to_vec());
    print!("{}", parts.concat());
    println!("\nCopying a table into a growing one in the order of its buckets, as `on_gate_open` does: groups per insertion, rehashes included; n = 60% of a power of two.\n");
    println!("| hash | n | same seed | same seed, longest | same seed, room reserved | other seed |\n|---|---|---|---|---|---|");
    for kind in 1..4 {
        for n in [1200, 10_000, 79_000, 630_000] {
            let (mut s, ks) = (5, keys("sequence", n)); let h = hash(kind, rng(&mut s)); let h2 = hash(kind, rng(&mut s));
            // The places of the source table, in bucket order.
            let (mut t, mut at) = (Table::new(buckets(n)), vec![]);
            for &k in &ks { let p = t.walk(h(k)).2; t.insert(h(k)); at.push((p, k)); }
            at.sort_unstable();
            let run = |h: &Hash, reserve: bool| {
                let mut t = Table::new(if reserve { buckets(n) } else { 4 }); let mut inside: Vec<u64> = vec![]; let (mut ops, mut groups, mut longest) = (0usize, 0usize, 0);
                for &(_, k) in &at {
                    if t.len == (if t.mask < 8 { t.mask } else { (t.mask + 1) / 8 * 7 }) {
                        // hashbrown moves them in bucket order of the old table; the order of insertion is close enough for the count.
                        let mut bigger = Table::new(2 * (t.mask + 1)); for &h in &inside { groups += bigger.insert(h); ops += 1; } t = bigger;
                    }
                    let g = t.insert(h(k)); inside.push(h(k)); groups += g; ops += 1; longest = longest.max(g);
                }
                (groups as f64 / ops as f64, longest)
            };
            let (a, b, c) = (run(&h, false), run(&h, true), run(&h2, false));
            println!("| {} | {n} | {:.2} | {} | {:.2} | {:.2} |", NAMES[kind], a.0, a.1, b.0, c.0);
        }
    }
}
fn bench<S: BuildHasher + Clone>(name: &str, state: impl Fn() -> S) {
    #[derive(PartialEq, Eq, Clone, Copy)] struct Id(usize);
    impl std::hash::Hash for Id { #[inline] fn hash<H: Hasher>(&self, h: &mut H) { h.write_usize(self.0) } }
    let median = |v: &mut Vec<f64>| { v.sort_by(f64::total_cmp); v[v.len() / 2] };
    for n in [6, 100, 3000, 100_000] {
        let ks: Vec<Id> = keys("3 of 1000", n).iter().map(|&k| Id(k as usize)).collect(); let mut s = 3;
        // One dependent chain, as in the runtime: the next key is not known before the last lookup is done.
        let (mut hit, mut miss, mut churn, mut build) = (vec![], vec![], vec![], vec![]); const OPS: usize = 200_000;
        for _ in 0..15 {
            let mut m: HashMap<Id, [usize; 9], S> = HashMap::with_hasher(state()); for &k in &ks { m.insert(k, [0; 9]); }
            let order: Vec<Id> = (0..1024).map(|_| ks[rng(&mut s) as usize % n]).collect();
            let t = Instant::now(); let mut c = 0; for i in 0..OPS { c = m.get(&order[(i + c) & 1023]).unwrap()[0]; } black_box(c); hit.push(t.elapsed().as_nanos() as f64 / OPS as f64);
            let t = Instant::now(); let mut c = 0; for i in 0..OPS { c = usize::from(m.contains_key(&Id(order[(i + c) & 1023].0 + 500))); } black_box(c); miss.push(t.elapsed().as_nanos() as f64 / OPS as f64);
            let t = Instant::now(); for i in 0..OPS { m.insert(Id(1 << 40 | i), [i; 9]); black_box(m.remove(&Id(1 << 40 | i))); } churn.push(t.elapsed().as_nanos() as f64 / OPS as f64);
            let t = Instant::now(); let reps = (20_000 / n).max(1); for _ in 0..reps { let mut m: HashMap<Id, usize, S> = HashMap::with_hasher(state()); for &k in &ks { m.insert(k, 1); } black_box(&m); } build.push(t.elapsed().as_nanos() as f64 / (reps * n) as f64);
        }
        println!("| {name} | {n} | {:.1} | {:.1} | {:.1} | {:.1} |", median(&mut hit), median(&mut miss), median(&mut churn), median(&mut build));
    }
}
fn main() {
    if std::env::args().nth(1).as_deref() == Some("dist") { return dist(); }
    println!("| hash | n | hit ns | miss ns | insert + remove ns | build a map, ns per key |\n|---|---|---|---|---|---|");
    bench("sip", RandomState::new); let seed = RandomState::new().hash_one(0);
    bench("fold", || Seeded::<1>(seed)); bench("fold2", || Seeded::<2>(seed)); bench("split", || Seeded::<3>(seed)); bench("mul", || Seeded::<4>(seed)); bench("id", || Seeded::<5>(seed));
}
