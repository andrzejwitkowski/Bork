//! Codegen integration tests for M9 progress and pressure triggers at generated safepoints (#394, RFC 0008 §12.1).
#![cfg(feature = "codegen")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn compile_fixture(src_path: &Path, dir: &Path, name: &str) -> PathBuf {
    let bin = dir.join(name);
    let out = Command::new(env!("CARGO_BIN_EXE_bork"))
        .args(["build", "-o"])
        .arg(&bin)
        .arg(src_path)
        .output()
        .expect("runs bork build");
    assert_eq!(out.status.code(), Some(0), "bork build failed:\n{}", String::from_utf8_lossy(&out.stderr));
    bin
}

fn run_bin(bin: &Path, mode: &str, k: &str, work: &str) -> (Option<i32>, String, String) {
    let out = Command::new(bin)
        .env_remove("BORK_ADAPTIVE_GC")
        .env_remove("BORK_ADAPTIVE_GC_EAGER")
        .env_remove("BORK_ADAPTIVE_GC_K")
        .env_remove("BORK_ADAPTIVE_GC_WORK")
        .env_remove("BORK_ADAPTIVE_GC_TIMING")
        .env_remove("BORK_ARENA_SNAPSHOT_ON")
        .env("BORK_ADAPTIVE_GC", mode)
        .env("BORK_ADAPTIVE_GC_EAGER", "0")
        .env("BORK_ADAPTIVE_GC_K", k)
        .env("BORK_ADAPTIVE_GC_WORK", work)
        .env("BORK_ARENA_STATS", "1")
        .output()
        .expect("runs binary");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn gc_field(stderr: &str, name: &str) -> u64 {
    let line = stderr
        .lines()
        .find(|l| l.starts_with("bork gc stats:"))
        .unwrap_or_else(|| panic!("missing bork gc stats in:\n{stderr}"));
    line.split_whitespace()
        .filter_map(|kv| kv.strip_prefix(name).and_then(|rest| rest.strip_prefix('=')))
        .next()
        .unwrap_or_else(|| panic!("missing `{name}` in: {line}"))
        .parse()
        .unwrap_or_else(|e| panic!("bad `{name}`: {e}: {line}"))
}

#[test]
fn weak_behind_loop_backedge_respects_k_across_all_policies() {
    let dir = scratch("trigger_weak_backedge");
    let src_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build/adaptive_refs/weak_behind_loop_backedge.bork");
    let bin = compile_fixture(&src_path, &dir, "weak_backedge");
    let max_work = u64::MAX.to_string();

    for mode in ["tracing", "rc", "rc-hybrid"] {
        // K=1: reclaimed on latch 1.
        let (code, stdout, stderr) = run_bin(&bin, mode, "1", &max_work);
        assert_eq!(code, Some(127), "{mode} K=1:\n{stderr}");
        assert_eq!(stdout, "10111\n1\n0\n7\n", "{mode} K=1:\n{stderr}");
        assert_eq!(gc_field(&stderr, "blocked"), 0, "{mode} K=1:\n{stderr}");
        assert!(gc_field(&stderr, "cause_active") >= 1, "{mode} K=1:\n{stderr}");
        assert_eq!(
            gc_field(&stderr, "collections"),
            gc_field(&stderr, "cause_forced")
                + gc_field(&stderr, "cause_eager")
                + gc_field(&stderr, "cause_active")
                + gc_field(&stderr, "cause_pressure")
                + gc_field(&stderr, "cause_pressure_empty"),
            "{mode} K=1 cause sum:\n{stderr}"
        );

        // K=3: fixture collects on latch 3 across all three policies.
        let (code, stdout, stderr) = run_bin(&bin, mode, "3", &max_work);
        assert_eq!(stdout, "10001\n1\n0\n7\n", "{mode} K=3:\n{stderr}");
        assert_eq!(code, Some(10001 & 0xff), "{mode} K=3 exit");
        assert_eq!(gc_field(&stderr, "blocked"), 0, "{mode} K=3:\n{stderr}");

        // K=1000000: deferred across the whole loop; cycle stays alive.
        let (code, stdout, stderr) = run_bin(&bin, mode, "1000000", &max_work);
        assert_eq!(code, Some(16), "{mode} K=1000000:\n{stderr}");
        assert_eq!(stdout, "10000\n0\n2\n2\n", "{mode} K=1000000:\n{stderr}");
        assert_eq!(gc_field(&stderr, "blocked"), 0, "{mode} K=1000000:\n{stderr}");
        assert_eq!(gc_field(&stderr, "collections"), 0, "{mode} K=1000000 must not collect:\n{stderr}");
    }
}

#[test]
fn pressure_before_progress_collects_at_generated_safepoints() {
    // Same cycle dropped before a loop, with K=1000000 and WORK=1: E1 decrement hits pressure before progress.
    let dir = scratch("trigger_pressure_before_progress");
    let src_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("programs/build/adaptive_refs/weak_behind_loop_backedge.bork");
    let bin = compile_fixture(&src_path, &dir, "pressure_backedge");

    for mode in ["tracing", "rc", "rc-hybrid"] {
        let (code, stdout, stderr) = run_bin(&bin, mode, "1000000", "1");
        assert_eq!(code, Some(127), "{mode} pressure:\n{stderr}");
        assert_eq!(stdout, "10111\n1\n0\n7\n", "{mode} pressure:\n{stderr}");
        assert_eq!(gc_field(&stderr, "blocked"), 0, "{mode} pressure:\n{stderr}");
        assert_eq!(gc_field(&stderr, "activations"), 0, "{mode} pressure must not activate active drain:\n{stderr}");
        assert!(gc_field(&stderr, "cause_pressure") >= 1, "{mode} pressure cause:\n{stderr}");
    }
}

// ---- the liveness certificate (#500, RFC 0008 §9.6) ---------------------------------------------------------------

/// A cycle of `n` nodes held by a `Vec`: only its last edge goes backward, so building it analyses nothing. After 8 warm-up
/// visits, `rep` net-zero visits run between the markers 1001 and 1002. The `Vec` then dies, and with it the cycle's root;
/// marker 1003 follows a few safepoints later.
fn ring_source(n: u32, rep: u32) -> String {
    format!(
        "class Node {{
    id: i32
    next: Ref<Node>
}}
fun main(): i32 {{
    var r = 0
    {{
        val n = {n}
        var nodes: Vec<Ref<Node>> = vecWithCapacity(n)
        nodes.push(Node(0, None))
        var i = 1
        while (i < n) {{
            nodes.push(Node(i, None))
            val prev = nodes.get(i - 1)
            val cur = nodes.get(i)
            if val p = prev {{
                p.next = move cur
            }}
            i = i + 1
        }}
        val tail = nodes.get(n - 1)
        val head = nodes.get(0)
        if val t = tail {{
            t.next = move head
        }}
        var w = 0
        while (w < 8) {{
            var tmp: Ref<Node> = nodes.get(0)
            tmp = None
            w = w + 1
        }}
        println(1001)
        while (r < {rep}) {{
            var tmp: Ref<Node> = nodes.get(0)
            tmp = None
            r = r + 1
        }}
        println(1002)
    }}
    var d = 0
    while (d < 4) {{
        d = d + 1
    }}
    println(1003)
    println(r)
    return 0
}}
"
    )
}

/// `bork build` of `source` with the archives `build.rs` compiled, or with `archive` in their place.
fn build_ring(dir: &Path, name: &str, source: &str, debug: bool, archive: Option<&Path>) -> PathBuf {
    let src = dir.join(format!("{name}.bork"));
    fs::write(&src, source).unwrap();
    let bin = dir.join(name);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bork"));
    cmd.arg("build").args(debug.then_some("-g")).arg("-o").arg(&bin).arg(&src);
    cmd.env_remove("BORK_RUNTIME_LIB").env_remove("BORK_RUNTIME_DEBUG_LIB");
    if let Some(archive) = archive {
        cmd.env(if debug { "BORK_RUNTIME_DEBUG_LIB" } else { "BORK_RUNTIME_LIB" }, archive);
    }
    let out = cmd.output().expect("runs bork build");
    assert_eq!(out.status.code(), Some(0), "bork build failed:\n{}", String::from_utf8_lossy(&out.stderr));
    bin
}

/// Runs a ring program at K=1, WORK=0 with a snapshot at every marker, killed after `limit`; returns its stderr.
fn run_ring(bin: &Path, mode: &str, rep: u32, limit: Duration) -> String {
    let err_path = bin.with_extension(format!("{mode}.err"));
    let out_path = bin.with_extension(format!("{mode}.out"));
    let mut child = Command::new(bin)
        .env_remove("BORK_ADAPTIVE_GC_EAGER")
        .env_remove("BORK_ADAPTIVE_GC_TIMING")
        .env("BORK_ADAPTIVE_GC", mode)
        .env("BORK_ADAPTIVE_GC_K", "1")
        .env("BORK_ADAPTIVE_GC_WORK", "0")
        .env("BORK_ARENA_STATS", "1")
        .env("BORK_ARENA_SNAPSHOT_ON", "1001,1002,1003")
        .stdout(Stdio::from(fs::File::create(&out_path).unwrap()))
        .stderr(Stdio::from(fs::File::create(&err_path).unwrap()))
        .spawn()
        .expect("runs binary");
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > limit {
            child.kill().ok();
            child.wait().ok();
            panic!("{} {mode}: TIMEOUT after {limit:?}\n{}", bin.display(), fs::read_to_string(&err_path).unwrap());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let stderr = fs::read_to_string(&err_path).unwrap();
    assert_eq!(status.code(), Some(0), "{mode}:\n{stderr}");
    assert_eq!(fs::read_to_string(&out_path).unwrap(), format!("1001\n1002\n1003\n{rep}\n"), "{mode}:\n{stderr}");
    stderr
}

/// Sum of `name` over the records `prefix` taken at `at`; there must be one at least.
fn at(stderr: &str, prefix: &str, at: &str, name: &str) -> u64 {
    let values: Vec<u64> = stderr
        .lines()
        .filter(|l| l.starts_with(prefix) && l.split(' ').any(|kv| kv == format!("at={at}")))
        .map(|l| l.split(' ').find_map(|kv| kv.strip_prefix(name)?.strip_prefix('=')).unwrap_or_else(|| panic!("no {name} in {l}")).parse().unwrap())
        .collect();
    assert!(!values.is_empty(), "no `{prefix}` at {at}:\n{stderr}");
    values.iter().sum()
}

const WORK: &str = "bork gc work:";
const MEMO: &str = "bork gc memo:";
const PRUNE: &str = "bork gc prune:";

/// Generations settled without an analysis: by the certificate or by pruning (#501).
fn settled(stderr: &str, marker: &str) -> u64 {
    at(stderr, MEMO, marker, "certified_noop") + at(stderr, PRUNE, marker, "fully_pruned_batches")
}

fn grew(stderr: &str, prefix: &str, name: &str) -> u64 {
    at(stderr, prefix, "1002", name) - at(stderr, prefix, "1001", name)
}

/// R1, R3-R5 and R7 of the telemetry contract, on the exit records.
fn assert_memo_relations(stderr: &str) {
    let (gc, memo) = (|n: &str| gc_field(stderr, n), |n: &str| at(stderr, MEMO, "exit", n));
    let causes = ["cause_forced", "cause_eager", "cause_active", "cause_pressure", "cause_pressure_empty"];
    assert_eq!(gc("collections"), causes.iter().map(|c| gc(c)).sum::<u64>(), "{stderr}");
    assert_eq!(memo("certified_noop"), memo("noop_active") + memo("noop_pressure") + memo("noop_pressure_empty"), "{stderr}");
    assert_eq!(gc("counted_polls"), gc("collections") - gc("cause_forced") + memo("certified_noop") + at(stderr, PRUNE, "exit", "fully_pruned_batches") + gc("deferred"), "{stderr}");
    let prune = |n: &str| at(stderr, PRUNE, "exit", n);
    assert_eq!(prune("resolved_generations"), prune("noop_active") + prune("noop_pressure") + prune("executed_analyses"), "{stderr}");
    let missed: u64 = ["miss_none", "miss_epoch", "miss_below", "miss_overflow", "miss_legacy"].iter().map(|m| memo(m)).sum();
    assert_eq!(gc("collections") - gc("cause_forced") - gc("cause_eager"), missed, "{stderr}");
}

/// The visits of a stable live graph cost no analysis, whatever its size and their number, on the archive programs ship
/// with. The cycle is still collected at once when its root goes.
#[test]
fn certified_loop_work_is_independent_of_n_and_rep() {
    let has = |archive: &str, text: &[u8]| fs::read(archive).unwrap().windows(text.len()).any(|w| w == text);
    assert!(!has(env!("BORK_RUNTIME_LIB"), b"garbage oracle"), "the production archive must not contain the oracle");
    assert!(has(env!("BORK_RUNTIME_DEBUG_LIB"), b"garbage oracle"));
    let dir = scratch("certified_loop");
    let bins: Vec<(u32, u32, PathBuf)> = [(10_000, 1000), (10_000, 5000), (100_000, 1000), (100_000, 5000)]
        .map(|(n, rep)| (n, rep, build_ring(&dir, &format!("ring_{n}_{rep}"), &ring_source(n, rep), false, None)))
        .into();
    std::thread::scope(|s| {
        for (n, rep, bin) in &bins {
            s.spawn(move || {
                for mode in ["rc", "rc-hybrid"] {
                    let err = run_ring(bin, mode, *rep, Duration::from_secs(60));
                    let what = format!("{mode} N={n} REP={rep}:\n{err}");
                    assert_eq!(at(&err, WORK, "1001", "pending"), 0, "{what}");
                    // Every node has a lease of the lexical `Vec`, so R may need no analysis at all (#501).
                    assert!(at(&err, WORK, "1001", "analyses") <= 16, "{what}");
                    assert!(settled(&err, "1001") > 0, "{what}");
                    for name in ["analyses", "members", "edges", "visited_slots"] {
                        assert_eq!(grew(&err, WORK, name), 0, "{name} {what}");
                    }
                    assert!(settled(&err, "1002") - settled(&err, "1001") >= u64::from(*rep), "{what}");
                    assert_eq!(at(&err, WORK, "1002", "pending"), 0, "{what}");
                    assert_eq!(at(&err, MEMO, "exit", "miss_legacy"), 0, "{what}");
                    assert_eq!(gc_field(&err, "arenas_destroyed"), u64::from(*n), "exactly the cycle: {what}");
                    assert_memo_relations(&err);
                }
            });
        }
    });
    // Positive control: without the certificate the same loop does make the collector work.
    let err = run_ring(&build_ring(&dir, "ring_control", &ring_source(1000, 1000), false, None), "tracing", 1000, Duration::from_secs(60));
    assert!(grew(&err, WORK, "analyses") >= 1000 && grew(&err, WORK, "members") > 0, "{err}");
    assert!(!err.contains(MEMO), "tracing has no certificate:\n{err}");
}

/// Two lists, each built through one variable (#511): a node holds the one before and the shared parent, and takes over its only root. Two of them lose
/// theirs between safepoints, so the owner hint (#512) proves one and the scan the other. At 1001 the lists are built, at 1002 their last edges have
/// closed cycles through the parent, and at 1003 every root is gone.
fn list_source(n: u32) -> String {
    format!(
        "class Node {{
    id: i32
    parent: Ref<Node>
    prev: Ref<Node>
    other: Ref<Node>
}}
fun main(): i32 {{
    {{
        val p: Ref<Node> = Node(0, None, None, None)
        var a: ArenaRef<Node> = None
        var b: ArenaRef<Node> = None
        var i = 0
        while (i < {n}) {{
            val c: ArenaRef<Node> = Node(i + 1, p, a, None)
            a = c
            val d: ArenaRef<Node> = Node(i + 2, p, b, None)
            b = d
            i = i + 2
        }}
        println(1001)
        if val pr = p {{
            pr.prev = a
            pr.other = b
        }}
        println(1002)
    }}
    var d = 0
    while (d < 4) {{
        d = d + 1
    }}
    println(1003)
    println({n})
    return 0
}}
"
    )
}

#[test]
fn a_list_built_through_one_variable_needs_no_analysis_per_node() {
    let dir = scratch("propagation");
    let bins: Vec<(u32, PathBuf)> = [1_000, 30_000].map(|n| (n, build_ring(&dir, &format!("list_{n}"), &list_source(n), false, None))).into();
    std::thread::scope(|s| {
        for (n, bin) in &bins {
            s.spawn(move || {
                for mode in ["rc", "rc-hybrid"] {
                    let err = run_ring(bin, mode, *n, Duration::from_secs(60));
                    let what = format!("{mode} N={n}:\n{err}");
                    let prune = |name| at(&err, PRUNE, "1001", name);
                    assert!(at(&err, WORK, "1001", "analyses") <= 4, "{what}");
                    assert!(prune("propagated_seeds") + prune("hint_hits") >= u64::from(*n) - 4, "every node loses its root to the next: {what}");
                    assert!(prune("propagated_seeds") >= u64::from(*n) / 2 - 4, "one of each two is left to the scan: {what}");
                    assert_eq!(prune("pruned_seeds"), prune("hits") + prune("hint_hits") + prune("propagated_seeds"), "{what}");
                    assert!(prune("scanned_units") <= 64 * prune("propagation_generations") + 32 * prune("propagation_misses"), "{what}");
                    assert_eq!(gc_field(&err, "arenas_destroyed"), u64::from(*n) + 1, "the whole cycle: {what}");
                    assert_memo_relations(&err);
                }
            });
        }
    });
    // Under the lease ledger and the `Full` oracle, which checks every proof.
    let err = run_ring(&build_ring(&dir, "list_debug", &list_source(200), true, None), "rc", 200, Duration::from_secs(60));
    assert!(at(&err, PRUNE, "1001", "propagated_seeds") >= 96, "{err}");
    assert_eq!(gc_field(&err, "arenas_destroyed"), 201, "{err}");
}

/// Graphs built inside a container that lives in a dynamic arena (#512). At 1001 the graph is built and its last element has lost its variable.
const DYNAMIC_CONTAINERS: [(&str, &str); 5] = [
    ("back_link_then_push", "
class Holder { nodes: Vec<Ref<Node>> }
fun build(h: &rw Holder, n: i32) {
    val first: Ref<Node> = Node(0, None, None)
    h.nodes.push(first)
    var i = 1
    while (i < n) {
        val prev = h.nodes.get(i - 1)
        val cur: ArenaRef<Node> = Node(i, prev, None)
        if val p = prev { p.back = cur }
        h.nodes.push(cur)
        i = i + 1
    }
}
fun main(): i32 {
    var h = Holder(vecNew())
    build(&rw h, @N@)
"),
    ("push_then_back_link", "
class Holder { nodes: Vec<Ref<Node>> }
fun build(h: &rw Holder, n: i32) {
    val first: Ref<Node> = Node(0, None, None)
    h.nodes.push(first)
    var i = 1
    while (i < n) {
        val prev = h.nodes.get(i - 1)
        val cur: ArenaRef<Node> = Node(i, prev, None)
        h.nodes.push(cur)
        if val p = prev { p.back = cur }
        i = i + 1
    }
}
fun main(): i32 {
    var h = Holder(vecNew())
    build(&rw h, @N@)
"),
    ("segvec", "
class Holder { nodes: SegVec<Ref<Node>> }
fun build(h: &rw Holder, n: i32) {
    val first: Ref<Node> = Node(0, None, None)
    h.nodes.push(first)
    var i = 1
    while (i < n) {
        val prev = h.nodes.get(i - 1)
        val cur: ArenaRef<Node> = Node(i, prev, None)
        if val p = prev { p.back = cur }
        h.nodes.push(cur)
        i = i + 1
    }
}
fun main(): i32 {
    var h = Holder(segVecNew())
    build(&rw h, @N@)
"),
    ("two_containers", "
class Holder { nodes: Vec<Ref<Node>> }
fun add(h: &rw Holder, i: i32) {
    val len = h.nodes.len()
    var prev: Ref<Node> = None
    if (len > 0) { prev = h.nodes.get(len - 1) }
    val cur: ArenaRef<Node> = Node(i, prev, None)
    h.nodes.push(cur)
    if val p = prev { p.back = cur }
}
fun main(): i32 {
    var a = Holder(vecNew())
    var b = Holder(vecNew())
    var i = 0
    while (i < @N@) {
        add(&rw a, i)
        add(&rw b, i + 1)
        i = i + 2
    }
"),
    ("enum_holder", "
enum Slot { Empty, Held(node: Ref<Node>) }
class Holder { s: Slot }
fun main(): i32 {
    val r: Ref<Node> = Node(0, None, None)
    val q: ArenaRef<Node> = Node(0, r, None)
    if val x = r { x.back = q }
    var h = Holder(Slot.Empty)
    var i = 0
    while (i < @N@) {
        val cur: Ref<Node> = Node(i, None, None)
        h.s = Slot.Held(cur)
        h.s = Slot.Empty
        h.s = Slot.Held(cur)
        i = i + 1
    }
"),
];

fn container_source(body: &str, n: u32) -> String {
    format!("class Node {{\n    id: i32\n    next: Ref<Node>\n    back: Ref<Node>\n}}{}    println(1001)\n    println(1002)\n    println(1003)\n    println({n})\n    return 0\n}}\n", body.replace("@N@", &n.to_string()))
}

#[test]
fn a_graph_built_in_a_dynamic_container_needs_no_analysis_per_element() {
    let dir = scratch("owner_hint");
    for (name, body) in &DYNAMIC_CONTAINERS[..4] {
        for n in [1_000, 10_000] {
            let bin = build_ring(&dir, &format!("{name}_{n}"), &container_source(body, n), false, None);
            for mode in ["rc", "rc-hybrid"] {
                let err = run_ring(&bin, mode, n, Duration::from_secs(60));
                let what = format!("{name} {mode} N={n}:\n{err}");
                let prune = |field| at(&err, PRUNE, "1001", field);
                assert!(at(&err, WORK, "1001", "analyses") <= 4, "{what}");
                assert!(prune("hint_hits") >= u64::from(n) - 8, "{what}");
                assert_eq!(prune("pruned_seeds"), prune("hits") + prune("hint_hits") + prune("propagated_seeds"), "{what}");
                assert!(prune("hint_units") <= 34 * prune("hint_attempts"), "{what}");
                assert!(gc_field(&err, "arenas_destroyed") <= u64::from(n), "{what}");
                assert_memo_relations(&err);
            }
        }
    }
    // Under the lease ledger and the `Full` oracle, which checks every proof. An enum payload is no slot a hint can use.
    for (name, body) in &DYNAMIC_CONTAINERS {
        let bin = build_ring(&dir, &format!("{name}_debug"), &container_source(body, 100), true, None);
        for mode in ["rc", "rc-hybrid"] {
            let err = run_ring(&bin, mode, 100, Duration::from_secs(60));
            if *name != "enum_holder" {
                assert!(at(&err, PRUNE, "exit", "hint_hits") >= 90, "{name} {mode}:\n{err}");
            }
        }
    }
}

/// A linked graph in a `SegVec` of a dynamic arena (#512). Growth registers one more segment and moves nothing. At 1001 the graph is built, at 1002 an
/// element of the first segment has been replaced, and at 1003 the container, the last root, is gone.
fn segvec_source(n: u32) -> String {
    format!(
        "class Node {{
    id: i32
    next: Ref<Node>
    back: Ref<Node>
}}
class Holder {{
    nodes: SegVec<Ref<Node>>
}}
fun build(h: &rw Holder, n: i32) {{
    val first: Ref<Node> = Node(0, None, None)
    h.nodes.push(first)
    var i = 1
    while (i < n) {{
        val prev = h.nodes.get(i - 1)
        val cur: ArenaRef<Node> = Node(i, prev, None)
        if val p = prev {{ p.back = cur }}
        h.nodes.push(cur)
        i = i + 1
    }}
}}
fun replace(h: &rw Holder, at: i32) {{
    val fresh: ArenaRef<Node> = Node(at, None, None)
    h.nodes.set(at, fresh)
}}
fun main(): i32 {{
    {{
        var h = Holder(segVecNew())
        build(&rw h, {n})
        println(1001)
        replace(&rw h, 1)
        println(1002)
    }}
    var d = 0
    while (d < 4) {{
        d = d + 1
    }}
    println(1003)
    println({n})
    return 0
}}
"
    )
}

#[test]
fn a_graph_in_a_segvec_uses_the_hint_in_every_segment_and_dies_with_its_last_root() {
    let dir = scratch("segvec_hint");
    let n = 100; // segments of 4, 8, 16, 32 and 64 slots
    let live = |err: &str, marker: &str| {
        let line = err.lines().find(|l| l.starts_with("bork arena snapshot:") && l.contains(&format!(" marker={marker} "))).unwrap_or_else(|| panic!("no snapshot {marker}:\n{err}"));
        line.split(' ').find_map(|kv| kv.strip_prefix("live_dynamic_arenas=")).unwrap().parse::<u64>().unwrap()
    };
    for debug in [false, true] {
        // The debug run also has the lease ledger and the `Full` oracle, which checks every proof.
        let bin = build_ring(&dir, if debug { "segvec_debug" } else { "segvec" }, &segvec_source(n), debug, None);
        for mode in ["rc", "rc-hybrid"] {
            let err = run_ring(&bin, mode, n, Duration::from_secs(60));
            let what = format!("debug={debug} {mode}:\n{err}");
            let prune = |marker, name| at(&err, PRUNE, marker, name);
            let n = u64::from(n);
            assert!(at(&err, WORK, "1001", "analyses") <= 4, "{what}");
            assert!(prune("1001", "hint_hits") >= n - 4, "elements of every segment: {what}");
            assert!(prune("1001", "propagated_seeds") >= n - 4, "each proves the one before: {what}");
            // The replaced element is in the oldest of five entries: the owner, five entries and the slot.
            assert_eq!(prune("1002", "hint_hits") - prune("1001", "hint_hits"), 1, "{what}");
            assert_eq!(prune("1002", "hint_units") - prune("1001", "hint_units"), 7, "{what}");
            // Nothing live was reclaimed. The replaced element is still held by its neighbours, so there is one node more.
            assert!(live(&err, "1001") > n, "the nodes and their holder: {what}");
            assert_eq!(live(&err, "1002"), live(&err, "1001") + 1, "{what}");
            assert_eq!(live(&err, "1003"), 0, "{what}");
            assert!(gc_field(&err, "arenas_destroyed") >= n - 1, "the graph is a cycle only the collector frees: {what}");
            assert_memo_relations(&err);
        }
    }
}

/// The program of an older compiler: the same module, its safepoints calling the ordinary poll.
fn build_with_ordinary_polls(dir: &Path, source: &str) -> PathBuf {
    let checked = bork::frontend::check(source);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.as_ref().unwrap(), checked.report.as_ref().unwrap());
    let mut tcx = checked.tcx.clone();
    let mono = bork::mono::monomorphize(hir, &mut tcx, report).expect("monomorphizes");
    let bodies = bork::codegen::llvm::build_bodies(&mono, &tcx).expect("builds");
    let context = inkwell::context::Context::create();
    let module = bork::codegen::llvm::emit_module_from(&context, &mono, &tcx, None, bodies).expect("emit");
    let tracked = module.get_function("bork_gc_poll_tracked").expect("generated safepoints");
    assert_eq!(tracked.get_linkage(), inkwell::module::Linkage::WeakAny);
    tracked.replace_all_uses_with(module.get_function("bork_gc_poll").unwrap());
    // SAFETY: nothing refers to it any more.
    unsafe { tracked.delete() };
    let object = dir.join("older_compiler.o");
    bork::codegen::llvm::write_object(&module, &object).expect("write object");
    let bin = dir.join("older_compiler");
    bork::codegen::link_executable(&object, &bin).expect("link");
    bin
}

/// A copy of `archive` whose tracked poll is invisible to the linker, as in a runtime from before #500.
fn older_archive(dir: &Path, archive: &str) -> PathBuf {
    let copy = dir.join(Path::new(archive).file_name().unwrap());
    let out = Command::new("objcopy").arg("--localize-symbol=bork_gc_poll_tracked").arg(archive).arg(&copy).output().expect("runs objcopy");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    copy
}

/// Every combination of old and new compiler and runtime links and collects; only the matched pair uses the certificate and pruning.
#[test]
fn only_a_matched_compiler_and_runtime_use_the_certificate() {
    let dir = scratch("poll_pairs");
    let (n, rep) = (50, 40);
    let source = ring_source(n, rep);
    let limit = Duration::from_secs(60);
    for (label, debug, archive) in [("release", false, env!("BORK_RUNTIME_LIB")), ("debug", true, env!("BORK_RUNTIME_DEBUG_LIB"))] {
        let matched = build_ring(&dir, &format!("matched_{label}"), &source, debug, None);
        let old_runtime = build_ring(&dir, &format!("old_runtime_{label}"), &source, debug, Some(&older_archive(&dir, archive)));
        for mode in ["rc", "rc-hybrid"] {
            let err = run_ring(&matched, mode, rep, limit);
            assert!(settled(&err, "exit") >= u64::from(rep), "{label} {mode}: the weak definition won?\n{err}");
            assert_eq!(at(&err, MEMO, "exit", "miss_legacy"), 0, "{label} {mode}:\n{err}");
            assert_eq!(gc_field(&err, "arenas_destroyed"), u64::from(n), "{label} {mode}:\n{err}");
            assert_memo_relations(&err);
            let old = run_ring(&old_runtime, mode, rep, limit);
            assert_ordinary(&old, &err, &format!("{label} {mode}: older runtime"));
        }
    }
    let old_compiler = build_with_ordinary_polls(&dir, &source);
    let matched = dir.join("matched_release");
    for mode in ["rc", "rc-hybrid"] {
        let (old, new) = (run_ring(&old_compiler, mode, rep, limit), run_ring(&matched, mode, rep, limit));
        assert_ordinary(&old, &new, &format!("{mode}: older compiler"));
    }
}

/// `old` never used the certificate, yet settled the same generations for the same causes and destroyed the same number.
fn assert_ordinary(old: &str, new: &str, what: &str) {
    let memo = |e: &str, n: &str| at(e, MEMO, "exit", n);
    assert_eq!(settled(old, "exit"), 0, "{what}:\n{old}");
    assert_eq!(memo(old, "miss_legacy"), gc_field(old, "collections"), "{what}:\n{old}");
    for name in ["polls", "counted_polls", "skipped", "deferred", "activations", "blocked", "arenas_destroyed"] {
        assert_eq!(gc_field(old, name), gc_field(new, name), "{what}: {name}\n{old}\n{new}");
    }
    let pruned = |n: &str| at(new, PRUNE, "exit", n);
    for (cause, noop, pruned) in [
        ("cause_active", "noop_active", pruned("noop_active")),
        ("cause_pressure", "noop_pressure", pruned("noop_pressure")),
        ("cause_pressure_empty", "noop_pressure_empty", 0),
    ] {
        assert_eq!(gc_field(old, cause), gc_field(new, cause) + memo(new, noop) + pruned, "{what}: {cause}\n{old}\n{new}");
    }
    assert!(gc_field(old, "collections") > gc_field(new, "collections"), "{what}");
    assert_memo_relations(old);
}

/// What a `move` closure stores into its own captures belongs to its environment's arena. Before #500 the owner was the
/// arena of the call, which the lease ledger of the debug runtime rejects.
#[test]
fn stores_into_a_move_closures_captures_belong_to_its_environment() {
    let dir = scratch("closure_owner");
    let source = "class Node {
    id: i32
    next: Ref<Node>
    back: Ref<Node>
}
fun main(): i32 {
    var nodes: Vec<Ref<Node>> = vecWithCapacity(4)
    nodes.push(Node(1, None, None))
    nodes.push(Node(2, None, None))
    val a0 = nodes.get(0)
    val a1 = nodes.get(1)
    val b0 = nodes.get(0)
    val b1 = nodes.get(1)
    if val p = a0 {
        p.next = move a1
    }
    if val q = b1 {
        q.back = move b0
    }
    val c0 = nodes.get(0)
    val t = nodes.get(1)
    val u = nodes.get(1)
    var a = [move c0]
    var r: Ref<Node> = nodes.get(0)
    val f = move (a, t) { ->
        a[0] = t
        strongCount(t)
    }
    val g = move (r, u) { ->
        r = u
        strongCount(u)
    }
    var i = 0
    while (i < 3) {
        f()
        g()
        i = i + 1
    }
    println(i)
    return 0
}
";
    for debug in [false, true] {
        let bin = build_ring(&dir, if debug { "owner_debug" } else { "owner" }, source, debug, None);
        let runs: Vec<_> = [("tracing", "0"), ("rc", "0"), ("rc", "1"), ("rc-hybrid", "0"), ("rc-hybrid", "1")]
            .map(|(mode, eager)| {
                let out = Command::new(&bin).env("BORK_ADAPTIVE_GC", mode).env("BORK_ADAPTIVE_GC_EAGER", eager).output().unwrap();
                assert_eq!(out.status.code(), Some(0), "{mode} eager={eager}:\n{}", String::from_utf8_lossy(&out.stderr));
                String::from_utf8(out.stdout).unwrap()
            })
            .into();
        assert!(runs.iter().all(|r| r == "3\n"), "{runs:?}");
    }
}
