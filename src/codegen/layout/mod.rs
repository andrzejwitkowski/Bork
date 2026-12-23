//! Code layout optimisations of `bork build --layout=...` (#517). Each one is a [`Layer`] in the static registry [`LAYERS`];
//! a build resolves its [`Request`] into a [`Plan`] first, so what is applied never differs from what is reported.

mod align;
mod pgo;

use std::path::Path;

use inkwell::module::Module;

/// One optimisation. It acts in the hooks it implements; the pipeline calls each hook for the applied layers in registry order.
pub trait Layer: Sync {
    fn name(&self) -> &'static str;
    /// Why this build cannot use the layer, if it cannot.
    fn unavailable(&self, build: &Conditions) -> Option<String>;
    /// The runtime archive to link instead of the ordinary one.
    fn runtime_archive(&self) -> Option<&'static Path> {
        None
    }
    /// Runs on the optimised module, right before the object is emitted.
    fn on_optimized_module(&self, _module: &Module<'_>) -> Result<(), String> {
        Ok(())
    }
}

/// What the availability of a layer depends on.
pub struct Conditions {
    debug: bool,
    /// Architecture of the generated code.
    arch: &'static str,
    /// `BORK_RUNTIME_LIB` names another archive than the built-in one: the user's choice of the runtime comes before that of a layer.
    runtime_override: bool,
}

/// The order here is the order of execution; the order on the command line has no meaning.
static LAYERS: [&dyn Layer; 2] = [&pgo::Pgo, &align::Align];

/// What `--layout` and `--layout-strict` ask for. The default is `default`, which is `none` until #517 decides otherwise.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Request {
    wanted: [bool; LAYERS.len()],
    /// A layer that is not available fails the build instead of being skipped.
    pub strict: bool,
}

impl Request {
    /// Parses the value of `--layout`: `none`, `default`, or a comma-separated list of layers.
    pub fn parse(list: &str, strict: bool) -> Result<Self, String> {
        let mut request = Request { strict, ..Self::default() };
        if matches!(list, "none" | "default") {
            return Ok(request);
        }
        for name in list.split(',') {
            match name {
                "" => return Err(format!("empty name in --layout={list}")),
                "none" | "default" => return Err(format!("`{name}` cannot be combined with other layouts")),
                _ => {}
            }
            let Some(at) = LAYERS.iter().position(|layer| layer.name() == name) else {
                let known: Vec<_> = LAYERS.iter().map(|layer| layer.name()).collect();
                return Err(format!("unknown layout `{name}` (known: none, default, {})", known.join(", ")));
            };
            if std::mem::replace(&mut request.wanted[at], true) {
                return Err(format!("layout `{name}` given twice"));
            }
        }
        Ok(request)
    }

    /// Decides what this build applies, before any work is done.
    pub(super) fn resolve(self, debug: bool) -> Result<Plan, String> {
        // `cargo run` and `cargo test` set the variable to the archive of build.rs themselves; that is no choice of the user.
        let runtime_override = std::env::var_os("BORK_RUNTIME_LIB").is_some_and(|path| path != env!("BORK_RUNTIME_LIB"));
        self.resolve_for(&Conditions { debug, arch: std::env::consts::ARCH, runtime_override })
    }

    fn resolve_for(self, build: &Conditions) -> Result<Plan, String> {
        let mut plan = Plan::default();
        for (layer, _) in LAYERS.iter().zip(self.wanted).filter(|(_, wanted)| *wanted) {
            match layer.unavailable(build) {
                Some(reason) => plan.skipped.push((layer.name(), reason)),
                None => plan.applied.push(*layer),
            }
        }
        if self.strict && !plan.skipped.is_empty() {
            return Err(format!("--layout-strict: {}", plan.skipped_text()));
        }
        Ok(plan)
    }
}

/// What a build applies and what it had to skip.
#[derive(Default)]
pub struct Plan {
    applied: Vec<&'static dyn Layer>,
    skipped: Vec<(&'static str, String)>,
}

impl Plan {
    /// The names of the applied layers in order of execution, or `none`.
    pub fn effective(&self) -> String {
        match self.applied.is_empty() {
            true => "none".into(),
            false => self.applied.iter().map(|layer| layer.name()).collect::<Vec<_>>().join(","),
        }
    }

    /// The warning for a build that applied less than it was asked for.
    pub fn warning(&self) -> Option<String> {
        (!self.skipped.is_empty()).then(|| format!("effective layout: {}; skipped: {}", self.effective(), self.skipped_text()))
    }

    fn skipped_text(&self) -> String {
        self.skipped.iter().map(|(name, reason)| format!("{name} ({reason})")).collect::<Vec<_>>().join(", ")
    }

    pub(super) fn runtime_archive(&self) -> Option<&'static Path> {
        self.applied.iter().find_map(|layer| layer.runtime_archive())
    }

    pub(super) fn on_optimized_module(&self, module: &Module<'_>) -> Result<(), String> {
        self.applied.iter().try_for_each(|layer| layer.on_optimized_module(module).map_err(|err| format!("layout `{}`: {err}", layer.name())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILD: Conditions = Conditions { debug: false, arch: "x86_64", runtime_override: false };

    #[test]
    fn parse_accepts_single_words_and_layers() {
        assert_eq!(Request::parse("none", false), Ok(Request::default()));
        assert_eq!(Request::parse("default", false), Ok(Request::default()));
        assert_eq!(Request::parse("align", true).unwrap().resolve_for(&BUILD).unwrap().effective(), "align");
        assert_eq!(Request::parse("align,pgo", true), Request::parse("pgo,align", true));
    }

    #[test]
    fn parse_rejects_everything_else() {
        for (list, part) in [
            ("", "empty"), ("align,", "empty"), (",align", "empty"), ("align,align", "twice"), ("none,align", "combined"),
            ("align,default", "combined"), ("Align", "unknown"), ("align, align", "unknown"),
        ] {
            let err = Request::parse(list, false).expect_err(list);
            assert!(err.contains(part), "{list}: {err}");
        }
    }

    #[test]
    fn unavailable_layers_are_skipped_with_a_reason_or_fail_a_strict_build() {
        for (list, build, reason) in [
            ("align", Conditions { debug: true, ..BUILD }, "-g"),
            ("align", Conditions { arch: "aarch64", ..BUILD }, "aarch64"),
            ("pgo", Conditions { debug: true, ..BUILD }, "-g"),
            ("pgo", Conditions { runtime_override: true, ..BUILD }, "BORK_RUNTIME_LIB"),
        ] {
            let plan = Request::parse(list, false).unwrap().resolve_for(&build).unwrap();
            assert_eq!(plan.effective(), "none");
            assert!(plan.warning().unwrap().contains(reason), "{:?}", plan.warning());
            assert!(Request::parse(list, true).unwrap().resolve_for(&build).err().unwrap().contains(reason));
        }
        assert!(Request::parse("none", true).unwrap().resolve_for(&Conditions { debug: true, arch: "aarch64", runtime_override: true }).unwrap().warning().is_none());
    }
}
