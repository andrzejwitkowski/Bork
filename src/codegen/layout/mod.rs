//! Code layout optimisations of `bork build --layout=...` (#517). Each one is a [`Layer`] in the static registry [`LAYERS`];
//! a build resolves its [`Request`] into a [`Plan`] first, so what is applied never differs from what is reported.

mod align;

use inkwell::module::Module;

/// One optimisation. It acts in the hooks it implements; the pipeline calls each hook for the applied layers in registry order.
pub trait Layer: Sync {
    fn name(&self) -> &'static str;
    /// Why this build cannot use the layer, if it cannot. `arch` is that of the generated code (`std::env::consts::ARCH`).
    fn unavailable(&self, debug: bool, arch: &str) -> Option<String>;
    /// Runs on the optimised module, right before the object is emitted.
    fn on_optimized_module(&self, _module: &Module<'_>) -> Result<(), String> {
        Ok(())
    }
}

/// The order here is the order of execution; the order on the command line has no meaning.
static LAYERS: [&dyn Layer; 1] = [&align::Align];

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
        self.resolve_for(debug, std::env::consts::ARCH)
    }

    fn resolve_for(self, debug: bool, arch: &str) -> Result<Plan, String> {
        let mut plan = Plan::default();
        for (layer, _) in LAYERS.iter().zip(self.wanted).filter(|(_, wanted)| *wanted) {
            match layer.unavailable(debug, arch) {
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

    pub(super) fn on_optimized_module(&self, module: &Module<'_>) -> Result<(), String> {
        self.applied.iter().try_for_each(|layer| layer.on_optimized_module(module).map_err(|err| format!("layout `{}`: {err}", layer.name())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_single_words_and_layers() {
        assert_eq!(Request::parse("none", false), Ok(Request::default()));
        assert_eq!(Request::parse("default", false), Ok(Request::default()));
        assert_eq!(Request::parse("align", true).unwrap().resolve_for(false, "x86_64").unwrap().effective(), "align");
    }

    #[test]
    fn parse_rejects_everything_else() {
        for (list, part) in [
            ("", "empty"), ("align,", "empty"), (",align", "empty"), ("align,align", "twice"), ("none,align", "combined"),
            ("align,default", "combined"), ("pgo", "unknown"), ("Align", "unknown"), ("align, align", "unknown"),
        ] {
            let err = Request::parse(list, false).expect_err(list);
            assert!(err.contains(part), "{list}: {err}");
        }
    }

    #[test]
    fn unavailable_layers_are_skipped_with_a_reason_or_fail_a_strict_build() {
        for (debug, arch, reason) in [(true, "x86_64", "-g"), (false, "aarch64", "aarch64")] {
            let plan = Request::parse("align", false).unwrap().resolve_for(debug, arch).unwrap();
            assert_eq!(plan.effective(), "none");
            assert!(plan.warning().unwrap().contains(reason), "{:?}", plan.warning());
            assert!(Request::parse("align", true).unwrap().resolve_for(debug, arch).err().unwrap().contains(reason));
        }
        assert!(Request::parse("none", true).unwrap().resolve_for(true, "aarch64").unwrap().warning().is_none());
    }
}
