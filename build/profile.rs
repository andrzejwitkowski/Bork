//! Whether the stored PGO profile may be used for the runtime this build compiles (#517). Shared by `build.rs` and `tests/pgo_profile.rs`.
//! `tools/pgo_runtime.sh` writes the profile and its manifest.

/// Arguments of the PGO archive besides `-C profile-use`. The profile is made for exactly these.
pub const PGO_FLAGS: &str = "-C opt-level=2 -C codegen-units=1";

/// The build as it is now, compared with what the manifest says about the profile.
pub struct Current {
    pub rustc: String,
    pub llvm: String,
    pub target: String,
    /// Hash of the source files rustc reads for the runtime.
    pub inputs: String,
    /// Hash of the profile file.
    pub profile: String,
}

/// `Ok` if the profile fits, otherwise the status and its reason. Anything but an exact match keeps the profile out:
/// a profile of other sources is not harmless, it moves hot code by counts of functions that no longer exist.
pub fn check(manifest: &str, current: &Current) -> Result<(), String> {
    let mut entries = std::collections::BTreeMap::new();
    for line in manifest.lines().filter(|line| !line.trim().is_empty() && !line.starts_with('#')) {
        let (key, value) = line.split_once(" = ").ok_or_else(|| format!("INVALID: manifest line `{line}`"))?;
        if entries.insert(key, value).is_some() {
            return Err(format!("INVALID: `{key}` twice in the manifest"));
        }
    }
    let differs = |key: &str, now: &str| -> Result<Option<String>, String> {
        let then = entries.get(key).ok_or_else(|| format!("INVALID: no `{key}` in the manifest"))?;
        Ok((*then != now).then(|| format!("{key} is `{now}`, the profile is for `{then}`")))
    };
    for (key, now) in [("format", "1"), ("profile_sha3_256", &current.profile)] {
        if let Some(reason) = differs(key, now)? {
            return Err(format!("INVALID: {reason}"));
        }
    }
    for (key, now) in [("rustc", current.rustc.as_str()), ("llvm", &current.llvm), ("target", &current.target), ("flags", PGO_FLAGS)] {
        if let Some(reason) = differs(key, now)? {
            return Err(format!("INCOMPATIBLE: {reason}"));
        }
    }
    match differs("inputs_sha3_256", &current.inputs)? {
        Some(_) => Err("STALE: the runtime sources changed since the profile was made, run tools/pgo_runtime.sh".into()),
        None => Ok(()),
    }
}
