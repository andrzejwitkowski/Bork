# Profile of the runtime for `bork build --layout=pgo`

`build.rs` always compiles the ordinary archive. It compiles a second one, with this profile and one codegen unit, only if the manifest matches the build exactly.
Otherwise everything works except `pgo`, which `bork build` then skips with the reason (or refuses, with `--layout-strict`):

| status | meaning |
|---|---|
| `MISSING` | no profile or no manifest |
| `INVALID` | damaged profile or manifest, or rustc complains about the profile |
| `INCOMPATIBLE` | made for another toolchain (any line of `rustc -vV`) or other arguments |
| `STALE` | a source file of the runtime changed (tests do not count) |

Building Bork with another rustc is fine; it only means no `pgo`. CI uses the rustc of the manifest.

## When it has to be made again

Not for every change of the runtime. A stale profile only turns `pgo` off:

- An ordinary build and CI go on. CI then shows the job *PGO qualification (real profile)* as **skipped**, with the warning `PGO NOT VALIDATED`. Skipped is not passed: nothing was said about PGO.
- A change of the PGO mechanism or of the profile itself always runs that job, and it fails if `pgo` is not really applied.
- **Before PGO is qualified for production, and before the final campaign (#503), the profile must be made again** and the qualification must pass.

## Making it again

After a change of the runtime, or together with a new rustc:

```bash
rustup component add llvm-tools          # llvm-profdata of the same LLVM as rustc; that of Bork's LLVM 23 cannot read these files
cargo build --release --features codegen --bin bork
tools/pgo_runtime.sh                     # about 10 seconds; a failed run changes nothing
cargo build --release --features codegen --bin bork
cargo test --features codegen --test layout --test pgo_profile
cargo test --features codegen --test pgo_qualification -- --include-ignored
```

Then compare the new archive with the old one on a few programs (`docs/mir/data/517/m2`) and commit `runtime.profdata` and `manifest.txt` together.

- **The same profile gives the same archive**, byte for byte, in any directory.
- **Training again does not give the same profile**: the hash maps of the runtime are seeded at random. So never replace the profile in the middle of a campaign, and record its hash (`profile_sha3_256`) with the results.
- The programs of the training must not be the ones that judge the result.
