//! Collector configuration (RFC 0008 §9.1, issue #438): read once per process.
//!
//! `BORK_ADAPTIVE_GC`: unset or `off` leaves collection disabled (the default); `tracing` selects Policy T, `rc`
//! selects R-pure and `rc-hybrid` selects R-hybrid (#392). Anything else is rejected, never silently mapped to a policy.
//! `BORK_ADAPTIVE_GC_EAGER`: `1` makes every generated safepoint poll once the backward gate is open; `0` or unset does not.

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GcMode {
    Off,
    Tracing,
    Rc,
    RcHybrid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GcConfig {
    pub mode: GcMode,
    pub eager: bool,
}

impl GcConfig {
    #[cfg(test)]
    pub(super) const OFF: GcConfig = GcConfig { mode: GcMode::Off, eager: false };
}

/// Prefix of every configuration abort message; tests look for it.
pub(super) const CONFIG_MARKER: &str = "bork: gc config:";

/// Pure parser: the whole accepted grammar lives here.
pub(super) fn parse(gc: Option<&str>, eager: Option<&str>) -> Result<GcConfig, String> {
    let mode = match gc {
        None | Some("off") => GcMode::Off,
        Some("tracing") => GcMode::Tracing,
        Some("rc") => GcMode::Rc,
        Some("rc-hybrid") => GcMode::RcHybrid,
        Some(other) => return Err(format!("BORK_ADAPTIVE_GC={other:?}: unsupported (accepted: off, tracing, rc, rc-hybrid)")),
    };
    let eager = match eager {
        None | Some("0") => false,
        Some("1") => true,
        Some(other) => return Err(format!("BORK_ADAPTIVE_GC_EAGER={other:?}: unsupported (accepted: 0, 1)")),
    };
    Ok(GcConfig { mode, eager })
}

fn read(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(v) => Ok(Some(v)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("{name}: value is not valid unicode")),
    }
}

fn from_env() -> Result<GcConfig, String> {
    parse(read("BORK_ADAPTIVE_GC")?.as_deref(), read("BORK_ADAPTIVE_GC_EAGER")?.as_deref())
}

#[cfg(test)]
thread_local! {
    static OVERRIDE: std::cell::Cell<Option<GcConfig>> = const { std::cell::Cell::new(None) };
}

/// The effective configuration for a runtime domain that is being created. Production: the process environment, read
/// once. A bad value aborts the process with `CONFIG_MARKER` and no fallback. Tests may override it per thread; the
/// caller copies the result into `RuntimeState`, so nothing consults this function after construction.
pub(super) fn config() -> GcConfig {
    #[cfg(test)]
    if let Some(c) = OVERRIDE.with(|o| o.get()) {
        return c;
    }
    static CONFIG: OnceLock<GcConfig> = OnceLock::new();
    *CONFIG.get_or_init(|| match from_env() {
        Ok(c) => c,
        Err(message) => fatal(&message),
    })
}

/// Aborts with the configuration marker.
pub(super) fn fatal(message: &str) -> ! {
    eprintln!("{CONFIG_MARKER} {message}");
    std::process::abort()
}

/// Runs `f` with `c` as the configuration of every runtime created on this thread meanwhile. The override is cleared
/// afterwards, also when `f` panics.
#[cfg(test)]
pub(super) fn with_config<R>(c: GcConfig, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<GcConfig>);
    impl Drop for Reset {
        fn drop(&mut self) {
            OVERRIDE.with(|o| o.set(self.0));
        }
    }
    let _reset = Reset(OVERRIDE.with(|o| o.replace(Some(c))));
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_and_off_disable_collection() {
        assert_eq!(parse(None, None), Ok(GcConfig::OFF));
        assert_eq!(parse(Some("off"), None), Ok(GcConfig::OFF));
    }

    #[test]
    fn tracing_rc_and_eager_are_the_only_other_accepted_values() {
        assert_eq!(parse(Some("tracing"), Some("1")), Ok(GcConfig { mode: GcMode::Tracing, eager: true }));
        assert_eq!(parse(Some("tracing"), Some("0")), Ok(GcConfig { mode: GcMode::Tracing, eager: false }));
        assert_eq!(parse(Some("rc"), Some("1")), Ok(GcConfig { mode: GcMode::Rc, eager: true }));
        assert_eq!(parse(Some("rc"), Some("0")), Ok(GcConfig { mode: GcMode::Rc, eager: false }));
        assert_eq!(parse(Some("rc"), None), Ok(GcConfig { mode: GcMode::Rc, eager: false }));
        assert_eq!(parse(Some("rc-hybrid"), Some("1")), Ok(GcConfig { mode: GcMode::RcHybrid, eager: true }));
        assert_eq!(parse(Some("rc-hybrid"), Some("0")), Ok(GcConfig { mode: GcMode::RcHybrid, eager: false }));
        assert_eq!(parse(Some("rc-hybrid"), None), Ok(GcConfig { mode: GcMode::RcHybrid, eager: false }));
        assert_eq!(parse(None, Some("1")), Ok(GcConfig { mode: GcMode::Off, eager: true }));
    }

    #[test]
    fn every_other_value_is_rejected_not_mapped() {
        for bad in ["RC", "rc ", "rc_hybrid", "rc-pure", "Tracing", "TRACING", "", " tracing", "tracing ", "1", "true"] {
            assert!(parse(Some(bad), None).is_err(), "BORK_ADAPTIVE_GC={bad:?} must be rejected");
        }
        for bad in ["2", "", "true", "yes", " 1", "01"] {
            assert!(parse(None, Some(bad)).is_err(), "BORK_ADAPTIVE_GC_EAGER={bad:?} must be rejected");
        }
    }
}
