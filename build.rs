use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha3::{Digest, Sha3_256};

#[path = "build/profile.rs"]
mod profile;

const RUNTIME: &str = "crates/bork_runtime/src/lib.rs";
const PROFILE: &str = "crates/bork_runtime/pgo/runtime.profdata";
const MANIFEST: &str = "crates/bork_runtime/pgo/manifest.txt";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/profile.rs");
    println!("cargo:rerun-if-changed=src/parser.lalrpop");
    lalrpop::process_src().unwrap();
    if env::var_os("CARGO_FEATURE_CODEGEN").is_some() {
        println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN");
        build_runtime(false);
        build_runtime(true);
        build_pgo_runtime();
    }
}

fn rustc() -> Command {
    Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
}

fn out_dir() -> PathBuf {
    PathBuf::from(env::var_os("OUT_DIR").unwrap())
}

/// `rustc` for the runtime as a static library.
/// The runtime has no dependencies; a nested `cargo` would contend for the outer build's locks.
fn runtime_rustc() -> Command {
    let mut command = rustc();
    command.args(profile::RUSTC_ARGS.split(' '));
    command
}

/// Compiles `bork_runtime` with plain `rustc` so `bork build` can link it into user programs.
fn build_runtime(debug: bool) {
    println!("cargo:rerun-if-changed={RUNTIME}");
    // The whole source tree: cargo scans a directory recursively, so no module (trace.rs, arena/collector.rs, ...) can be forgotten
    // and leave a stale runtime archive linked into `bork build` programs.
    println!("cargo:rerun-if-changed=crates/bork_runtime/src");
    let filename = if debug {
        "libbork_runtime_debug.a"
    } else {
        "libbork_runtime.a"
    };
    let output = out_dir().join(filename);
    let mut command = runtime_rustc();
    if debug {
        command.args([
            "--cfg",
            "feature=\"debug-runtime\"",
            "-C",
            "opt-level=0",
            "-C",
            "debuginfo=2",
        ]);
    } else {
        command.args(["-C", "opt-level=2"]);
    }
    let status = command
        .arg("-o")
        .arg(&output)
        .arg(RUNTIME)
        .status()
        .expect("failed to run rustc for bork_runtime");
    assert!(status.success(), "compiling bork_runtime failed: {status}");
    let variable = if debug {
        "BORK_RUNTIME_DEBUG_LIB"
    } else {
        "BORK_RUNTIME_LIB"
    };
    println!("cargo:rustc-env={variable}={}", output.display());
}

/// Compiles the second archive, for `bork build --layout=pgo`, if the stored profile fits this build. If not, the build goes on
/// without it and `bork` knows the reason.
fn build_pgo_runtime() {
    println!("cargo:rerun-if-changed=crates/bork_runtime/pgo");
    // A name of its own directory, not of its own file: rustc puts the file name into the members of the archive.
    let output = out_dir().join("pgo").join("libbork_runtime.a");
    let _ = fs::remove_dir_all(output.parent().unwrap());
    let version = run(rustc().arg("-vV")).unwrap_or_else(|_| "unknown".into());
    let status = match pgo_archive(&output, &version) {
        Ok(()) => "COMPATIBLE".to_string(),
        Err(reason) => {
            let _ = fs::remove_file(&output);
            reason.replace('\n', " ")
        }
    };
    println!("cargo:rustc-env=BORK_RUNTIME_PGO_LIB={}", output.display());
    println!("cargo:rustc-env=BORK_RUNTIME_PGO_STATUS={status}");
    // For `--layout-report`: what the archives were made with.
    let profile = fs::read(PROFILE).map_or("none".into(), |data| hex(Sha3_256::digest(data)));
    println!("cargo:rustc-env=BORK_RUNTIME_PGO_PROFILE={profile}");
    println!("cargo:rustc-env=BORK_RUNTIME_RUSTC={}", profile::one_line(&version));
}

fn pgo_archive(output: &Path, version: &str) -> Result<(), String> {
    let (manifest, data) = profile::stored(Path::new(MANIFEST), Path::new(PROFILE))?;
    let field = |name: &str| version.lines().find_map(|line| line.strip_prefix(name)).unwrap_or("unknown").to_string();
    let current = profile::Current {
        rustc: profile::one_line(version),
        llvm: field("LLVM version: "),
        target: field("host: "),
        inputs: inputs_hash()?,
        profile: hex(Sha3_256::digest(data)),
    };
    profile::check(&manifest, &current)?;
    fs::create_dir_all(output.parent().unwrap()).map_err(|err| err.to_string())?;
    let mut profile_use = OsString::from("profile-use=");
    profile_use.push(env::current_dir().map_err(|err| err.to_string())?.join(PROFILE));
    let result = runtime_rustc()
        .args(profile::PGO_FLAGS.split(' '))
        .arg("-C")
        .arg(profile_use)
        .arg("-o")
        .arg(output)
        .arg(RUNTIME)
        .output()
        .map_err(|err| format!("INVALID: {err}"))?;
    // The compiler only warns about a profile that does not match the code.
    match result.status.success() && result.stderr.is_empty() {
        true => Ok(()),
        false => Err(format!("INVALID: rustc on the profile: {}", String::from_utf8_lossy(&result.stderr).lines().next().unwrap_or("failed"))),
    }
}

/// Hash over the files rustc reads for the runtime (so not over its tests), each as `path\n` and its bytes, in order of the paths.
fn inputs_hash() -> Result<String, String> {
    let list = out_dir().join("runtime-inputs.d");
    let mut emit = OsString::from("--emit=dep-info=");
    emit.push(&list);
    run(runtime_rustc().arg(emit).arg(RUNTIME))?;
    let text = fs::read_to_string(&list).map_err(|err| err.to_string())?;
    let mut files: Vec<&str> = text.lines().filter_map(|line| line.strip_suffix(':')).collect();
    files.sort_unstable();
    let mut hash = Sha3_256::new();
    for file in files {
        hash.update(format!("{file}\n"));
        hash.update(fs::read(file).map_err(|err| format!("{file}: {err}"))?);
    }
    Ok(hex(hash.finalize()))
}

fn run(command: &mut Command) -> Result<String, String> {
    let output = command.output().map_err(|err| format!("INVALID: failed to run rustc: {err}"))?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        false => Err(format!("INVALID: rustc failed: {}", String::from_utf8_lossy(&output.stderr))),
    }
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes.as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
}
