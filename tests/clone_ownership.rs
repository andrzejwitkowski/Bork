//! #468 D1: executable probes of the clone-ownership contract. Each program is built with `-g`, run with `BORK_LEASE_AUDIT=1`,
//! and its report must be complete and violation-free (`common::parse_audit_report`) with nothing outstanding after teardown.
#![cfg(feature = "codegen")]
mod common;
use std::process::Command;

const NODE: &str = "class Node { id: i32 }\nclass H { r: ArenaRef<Node> }\nfun id(x: ArenaRef<Node>): ArenaRef<Node> { return x }\n";

/// `(name, body of main, expected stdout)`.
const PROBES: &[(&str, &str, &str)] = &[
    // Clone -> Temp -> Move -> Val, one and several hops, then released with the block.
    ("temp_move_val", "val a: ArenaRef<Node> = Node(7)\nval s = strongCount(a)\nval w = weakCount(a)\n{\nval b = id(a)\nval c = id(id(b))\nprintln(strongCount(a) - s)\nprintln(weakCount(a) - w)\n}\nprintln(strongCount(a) - s)\nprintln(weakCount(a) - w)\nreturn 0\n", "0\n2\n0\n0\n"),
    // The direct clone, same program shape: no Rehome, strong, released with the block.
    ("direct_val", "val a: ArenaRef<Node> = Node(7)\nval s = strongCount(a)\n{\nval b = a\nval c = b\nprintln(strongCount(a) - s)\n}\nprintln(strongCount(a) - s)\nreturn 0\n", "2\n0\n"),
    // A join: only one branch makes a lease.
    ("branch_join", "val a: ArenaRef<Node> = Node(7)\nval s = strongCount(a)\nvar k = 0\nwhile (k < 2) {\nif (k == 0) {\nval b = id(a)\n} else {\nval c = 1\n}\nk = k + 1\n}\nprintln(strongCount(a) - s)\nprintln(weakCount(a))\nreturn 0\n", "0\n0\n"),
    // Hand-over to another owner: the holder keeps the lease after the block, the block's own registration is not doubled.
    ("handover_to_holder", "val a: ArenaRef<Node> = Node(7)\nval h = H(a)\n{\nval t = id(a)\nh.r = t\n}\nprintln(if val n = h.r { n.id } else { 0 - 1 })\nprintln(strongCount(a))\nreturn 0\n", "7\n3\n"),
    // Overwrite of a persistent slot releases the old lease exactly once.
    ("overwrite_slot", "val a: ArenaRef<Node> = Node(7)\nval b: ArenaRef<Node> = Node(8)\nval h = H(a)\nval s = strongCount(a)\nh.r = b\nprintln(strongCount(a) - s)\nprintln(strongCount(b))\nreturn 0\n", "-1\n3\n"),
];

#[test]
fn clone_ownership_probes_have_a_clean_audit_report() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bork-clone-ownership");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, body, expected) in PROBES {
        let src = dir.join(format!("{name}.bork"));
        std::fs::write(&src, format!("{NODE}fun main(): i32 {{\n{body}}}\n")).unwrap();
        let bin = dir.join(name);
        let build = Command::new(env!("CARGO_BIN_EXE_bork")).args(["build", "-g", "-o"]).arg(&bin).arg(&src).output().unwrap();
        assert!(build.status.success(), "{name}: build failed:\n{}", String::from_utf8_lossy(&build.stderr));
        let run = Command::new(&bin).env("BORK_LEASE_AUDIT", "1").output().unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(0), "{name}: {stderr}");
        assert_eq!(String::from_utf8_lossy(&run.stdout), *expected, "{name}");
        let report = common::parse_audit_report(&stderr).unwrap_or_else(|e| panic!("{name}: {e}\n{stderr}"));
        assert_eq!(report["outstanding"], 0, "{name}: leases outstanding after teardown");
    }
}
