//! #565: what a closure writes through a capture reaches the planner. `tests/fixtures/closure_writes` holds the programs,
//! each with its exit code; the matrix below says where each allocation has to be placed and why.

use std::fs;
use std::path::PathBuf;

use bork::frontend::check;
use bork::mir::plan::LifetimeDomain;

#[cfg(feature = "codegen")]
mod common;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/closure_writes")
}

fn source(name: &str) -> String {
    fs::read_to_string(dir().join(format!("{name}.bork"))).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The fixtures that PR B (the closure's environment), #577 and #583 own are listed where they are expected to fail.
#[cfg(feature = "codegen")]
#[test]
fn every_fixture_runs_clean_in_all_modes() {
    let mut names: Vec<String> = fs::read_dir(dir()).unwrap().map(|e| e.unwrap().path().file_stem().unwrap().to_string_lossy().into_owned()).collect();
    names.sort();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failed = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                while let Some(name) = names.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let src = source(name);
                    let want = src.lines().next().and_then(|l| l.strip_prefix("// exit: ")).and_then(|x| x.parse().ok()).unwrap_or_else(|| panic!("{name}: no exit directive"));
                    if let Err(e) = std::panic::catch_unwind(|| common::run_all_modes(name, &src, want)) {
                        let message = e.downcast_ref::<String>().cloned().unwrap_or_default();
                        failed.lock().unwrap().push(format!("{name}: {}", message.lines().take(2).collect::<Vec<_>>().join(" ")));
                    }
                }
            });
        }
    });
    let mut failed = failed.into_inner().unwrap();
    failed.sort();
    assert!(failed.is_empty(), "{} of {} fixtures fail:\n{}", failed.len(), names.len(), failed.join("\n"));
}

/// Why the matrix wants an allocation program-lived, or not.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Why {
    /// The write makes the object outlive the region that allocated it.
    Escapes,
    /// The source of the write is not known.
    Unknown,
    /// The closure may be called, whether it is or not.
    MayBeCalled,
    /// A rule that was there before #565 decides, not the writes of a closure.
    Before,
    /// Nothing the object outlives: it stays with its region. A program-lived one here is needless.
    Stays,
}

#[rustfmt::skip]
const MATRIX: &[(&str, &str, Why)] = &[
    ("unrelated_capture", "N(7)", Why::Stays), ("unrelated_capture", "K(3)", Why::Stays),
    ("init_some_same", "N(1)", Why::Stays), ("init_some_same", "N(7)", Why::Stays),
    ("same_region_none", "N(7)", Why::Stays), ("loop_same_region", "N(i)", Why::Stays), ("cret_same", "N(7)", Why::Stays),
    ("two_closures", "N(7)", Why::Escapes), ("two_closures", "N(1)", Why::Stays), ("two_closures", "N(3)", Why::Stays),
    ("read_only", "N(7)", Why::Stays), ("read_only_passes", "N(7)", Why::Stays),
    ("never_called", "N(7)", Why::MayBeCalled), ("never_called_pair", "N(7)", Why::MayBeCalled),
    ("nested", "N(7)", Why::Escapes), ("recursion", "N(d)", Why::Escapes), ("loop_churn", "N(1)", Why::Escapes),
    ("block", "N(7)", Why::Escapes), ("loop_565", "N(7)", Why::Escapes),
    ("id_call", "N(7)", Why::Unknown), ("mixed_known_unknown", "N(7)", Why::Unknown), ("mixed_known_unknown", "N(3)", Why::Escapes),
    ("fcaps_ret", "N(7)", Why::Unknown), ("arg_nested_object", "N(7)", Why::Unknown),
    ("inplace_not_creator", "N(7)", Why::Stays),
    ("owner_known_called", "N(7)", Why::Stays), ("owner_from_call_called", "N(7)", Why::Before),
    ("owner_from_deep_call_not_called", "N(7)", Why::Stays),
    ("overwritten_with_none", "N(7)", Why::Stays), ("self_assign", "N(7)", Why::Stays),
    ("obj_to_ref_same_region", "N(7)", Why::Stays), ("obj_to_ref", "N(7)", Why::Escapes),
    ("plain_nested_argument", "N(7)", Why::Before),
];

/// Whether the allocation whose source text is `needle` is program-lived.
fn program_lived(name: &str, needle: &str) -> bool {
    let src = source(name);
    let at = src.find(needle).unwrap_or_else(|| panic!("{name}: no `{needle}`"));
    let mut result = check(&src);
    assert!(result.is_ok(), "{name}: {:?}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize_unchecked(&hir, &mut result.tcx, &report).unwrap();
    // The innermost allocation around the needle: the object that holds it spans it too.
    let around = mono.memory_plan.allocations.iter().filter(|a| a.allocation_site.start <= at && at < a.allocation_site.end);
    let hit = around.min_by_key(|a| a.allocation_site.end - a.allocation_site.start).unwrap_or_else(|| panic!("{name}: no allocation at `{needle}`"));
    hit.lifetime_domain == LifetimeDomain::Program
}

#[test]
fn the_plan_places_each_object_of_the_matrix_as_it_says() {
    let wrong: Vec<String> = MATRIX
        .iter()
        .filter(|(name, needle, why)| program_lived(name, needle) == (*why == Why::Stays))
        .map(|(name, needle, why)| format!("{name} {needle}: wanted {why:?}"))
        .collect();
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}
