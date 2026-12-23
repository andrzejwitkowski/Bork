//! Collector configuration (RFC 0008 §9.1, §12.1; issues #438, #394): read once per process.
//!
//! `BORK_ADAPTIVE_GC`: unset or `off` leaves collection disabled (the default); `tracing` selects Policy T, `rc`
//! selects R-pure and `rc-hybrid` selects R-hybrid (#392). Anything else is rejected, never silently mapped to a policy.
//! `BORK_ADAPTIVE_GC_EAGER`: `1` makes every generated safepoint poll once the backward gate is open; `0` or unset does not.
//! `BORK_ADAPTIVE_GC_K`: progress bound in counted safepoints (strict decimal `u64`, `>= 1`, default `DEFAULT_K`).
//! `BORK_ADAPTIVE_GC_WORK`: pressure work threshold (strict decimal `u64`, `>= 0`, default `DEFAULT_WORK`; `0` disables empty-domain pressure, while pending collections fire on the first counted safepoint regardless of `K` and record `cause_pressure` if no higher trigger fired).
//! `BORK_ADAPTIVE_GC_TIMING`: `1` enables isolated collector timing telemetry; `0` or unset disables it.

use std::sync::OnceLock;

pub(super) const DEFAULT_K: u64 = 1;
pub(super) const DEFAULT_WORK: u64 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GcMode {
    Off,
    Tracing,
    Rc,
    RcHybrid,
}

impl GcMode {
    /// The R policies: they drop candidates with a proven external root (RFC 0008 §9.7).
    pub(super) fn prunes(self) -> bool {
        matches!(self, Self::Rc | Self::RcHybrid)
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            GcMode::Off => "off",
            GcMode::Tracing => "tracing",
            GcMode::Rc => "rc",
            GcMode::RcHybrid => "rc-hybrid",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GcConfig {
    pub mode: GcMode,
    pub eager: bool,
    pub k: u64,
    pub work_threshold: u64,
    pub timing: bool,
}

impl GcConfig {
    #[cfg(test)]
    pub(super) const OFF: GcConfig = GcConfig {
        mode: GcMode::Off,
        eager: false,
        k: DEFAULT_K,
        work_threshold: DEFAULT_WORK,
        timing: false,
    };

    #[cfg(test)]
    pub(super) const fn with_mode(mode: GcMode, eager: bool) -> GcConfig {
        GcConfig {
            mode,
            eager,
            k: DEFAULT_K,
            work_threshold: DEFAULT_WORK,
            timing: false,
        }
    }
}

/// Prefix of every configuration abort message; tests look for it.
pub(super) const CONFIG_MARKER: &str = "bork: gc config:";

fn parse_u64_strict(name: &str, raw: Option<&str>, default: u64, min: u64) -> Result<u64, String> {
    let Some(s) = raw else { return Ok(default) };
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
        return Err(format!("{name}={s:?}: expected strict decimal u64"));
    }
    let val = s
        .parse::<u64>()
        .map_err(|_| format!("{name}={s:?}: decimal u64 overflow"))?;
    if val < min {
        return Err(format!("{name}={val}: must be >= {min}"));
    }
    Ok(val)
}

fn parse_bool_flag(name: &str, raw: Option<&str>) -> Result<bool, String> {
    match raw {
        None | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(other) => Err(format!("{name}={other:?}: unsupported (accepted: 0, 1)")),
    }
}

/// Pure parser: the whole accepted grammar lives here.
pub(super) fn parse(
    gc: Option<&str>,
    eager: Option<&str>,
    k: Option<&str>,
    work: Option<&str>,
    timing: Option<&str>,
) -> Result<GcConfig, String> {
    let mode = match gc {
        None | Some("off") => GcMode::Off,
        Some("tracing") => GcMode::Tracing,
        Some("rc") => GcMode::Rc,
        Some("rc-hybrid") => GcMode::RcHybrid,
        Some(other) => return Err(format!("BORK_ADAPTIVE_GC={other:?}: unsupported (accepted: off, tracing, rc, rc-hybrid)")),
    };
    let eager = parse_bool_flag("BORK_ADAPTIVE_GC_EAGER", eager)?;
    let k = parse_u64_strict("BORK_ADAPTIVE_GC_K", k, DEFAULT_K, 1)?;
    let work_threshold = parse_u64_strict("BORK_ADAPTIVE_GC_WORK", work, DEFAULT_WORK, 0)?;
    let timing = parse_bool_flag("BORK_ADAPTIVE_GC_TIMING", timing)?;
    Ok(GcConfig { mode, eager, k, work_threshold, timing })
}

fn read(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(v) => Ok(Some(v)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("{name}: value is not valid unicode")),
    }
}

fn from_env() -> Result<GcConfig, String> {
    parse(
        read("BORK_ADAPTIVE_GC")?.as_deref(),
        read("BORK_ADAPTIVE_GC_EAGER")?.as_deref(),
        read("BORK_ADAPTIVE_GC_K")?.as_deref(),
        read("BORK_ADAPTIVE_GC_WORK")?.as_deref(),
        read("BORK_ADAPTIVE_GC_TIMING")?.as_deref(),
    )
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
        assert_eq!(parse(None, None, None, None, None), Ok(GcConfig::OFF));
        assert_eq!(parse(Some("off"), None, None, None, None), Ok(GcConfig::OFF));
    }

    #[test]
    fn tracing_rc_and_eager_are_the_only_other_accepted_values() {
        assert_eq!(parse(Some("tracing"), Some("1"), None, None, None), Ok(GcConfig::with_mode(GcMode::Tracing, true)));
        assert_eq!(parse(Some("tracing"), Some("0"), None, None, None), Ok(GcConfig::with_mode(GcMode::Tracing, false)));
        assert_eq!(parse(Some("rc"), Some("1"), None, None, None), Ok(GcConfig::with_mode(GcMode::Rc, true)));
        assert_eq!(parse(Some("rc"), Some("0"), None, None, None), Ok(GcConfig::with_mode(GcMode::Rc, false)));
        assert_eq!(parse(Some("rc"), None, None, None, None), Ok(GcConfig::with_mode(GcMode::Rc, false)));
        assert_eq!(parse(Some("rc-hybrid"), Some("1"), None, None, None), Ok(GcConfig::with_mode(GcMode::RcHybrid, true)));
        assert_eq!(parse(Some("rc-hybrid"), Some("0"), None, None, None), Ok(GcConfig::with_mode(GcMode::RcHybrid, false)));
        assert_eq!(parse(Some("rc-hybrid"), None, None, None, None), Ok(GcConfig::with_mode(GcMode::RcHybrid, false)));
        assert_eq!(parse(None, Some("1"), None, None, None), Ok(GcConfig::with_mode(GcMode::Off, true)));
    }

    #[test]
    fn k_work_and_timing_accept_strict_decimal_and_boundaries() {
        let cfg = parse(Some("tracing"), None, Some("1"), Some("0"), Some("0")).unwrap();
        assert_eq!((cfg.k, cfg.work_threshold, cfg.timing), (1, 0, false));
        let cfg = parse(Some("rc"), None, Some("18446744073709551615"), Some("18446744073709551615"), Some("1")).unwrap();
        assert_eq!((cfg.k, cfg.work_threshold, cfg.timing), (u64::MAX, u64::MAX, true));
        let cfg = parse(Some("off"), None, Some("42"), Some("64"), Some("1")).unwrap();
        assert_eq!((cfg.mode, cfg.k, cfg.work_threshold, cfg.timing), (GcMode::Off, 42, 64, true));
    }

    #[test]
    fn every_other_value_is_rejected_not_mapped() {
        for bad in ["RC", "rc ", "rc_hybrid", "rc-pure", "Tracing", "TRACING", "", " tracing", "tracing ", "1", "true"] {
            assert!(parse(Some(bad), None, None, None, None).is_err(), "BORK_ADAPTIVE_GC={bad:?} must be rejected");
        }
        for bad in ["2", "", "true", "yes", " 1", "01"] {
            assert!(parse(None, Some(bad), None, None, None).is_err(), "BORK_ADAPTIVE_GC_EAGER={bad:?} must be rejected");
            assert!(parse(None, None, None, None, Some(bad)).is_err(), "BORK_ADAPTIVE_GC_TIMING={bad:?} must be rejected");
        }
        for bad in ["", " 1", "1 ", "-1", "+1", "1e3", "0x10", "01", "00", "18446744073709551616"] {
            assert!(parse(None, None, Some(bad), None, None).is_err(), "BORK_ADAPTIVE_GC_K={bad:?} must be rejected");
            assert!(parse(None, None, None, Some(bad), None).is_err(), "BORK_ADAPTIVE_GC_WORK={bad:?} must be rejected");
        }
        assert!(parse(None, None, Some("0"), None, None).is_err(), "K=0 must be rejected");
    }
}
