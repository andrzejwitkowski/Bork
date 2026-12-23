//! `pgo`: links the runtime archive that `build.rs` compiled with the stored profile and one codegen unit. The program itself is not profiled.

use std::path::Path;

/// `COMPATIBLE`, or why `build.rs` did not use the profile.
pub(super) const STATUS: &str = env!("BORK_RUNTIME_PGO_STATUS");
pub(super) const ARCHIVE: &str = env!("BORK_RUNTIME_PGO_LIB");

pub(super) struct Pgo;

impl super::Layer for Pgo {
    fn name(&self) -> &'static str {
        "pgo"
    }

    fn unavailable(&self, build: &super::Conditions) -> Option<String> {
        if build.debug {
            Some("not available with -g".into())
        } else if build.runtime_override {
            Some("BORK_RUNTIME_LIB names another runtime".into())
        } else if STATUS != "COMPATIBLE" {
            Some(format!("profile {STATUS}"))
        } else {
            (!Path::new(ARCHIVE).is_file()).then(|| format!("no archive at {ARCHIVE}"))
        }
    }

    fn runtime_archive(&self) -> Option<&'static Path> {
        Some(Path::new(ARCHIVE))
    }
}
