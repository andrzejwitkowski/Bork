<p align="center">
  <img src="assets/bork-mascot.png" alt="Bork mascot" width="280">
</p>

<p align="center">
  <em>A high-performance, native systems programming language with Kotlin-like expressive syntax, region-based memory management, and zero GC. When your code is invalid... the compiler borks.</em>
</p>

---

## 🧅 Why Bork?

Bork is designed to bridge the gap between high-level developer ergonomics (clean syntax, trailing closures, expressive DSL structures) and bare-metal systems performance (zero Garbage Collector, deterministic cleanup, LLVM code generation). 

Instead of fighting complex, single-variable borrow checkers like Rust's lifetime system, Bork relies on **hierarchical memory regions (arenas)** bound directly to code blocks (`{}`). 

### Core Pillars
1. **Kotlin-Like Ergonomics:** Clean syntax, block-based structure, first-class functions, and seamless DSL-friendly trailing closures.
2. **Region-Based Memory Management:** Curly braces `{}` define memory regions. Everything allocated within a block is cleaned up in bulk when the block closes. Zero manual `free`, zero runtime GC pauses.
3. **Loop Region Resetting:** Loop iterations automatically reset their arena offset, ensuring $O(1)$ memory growth inside heavy loops.
4. **Move & Copy Semantics:** Safe cross-region data flow without pointer invalidation.
5. **Native Performance:** Compiles directly to machine code via **LLVM**, providing C/C++ level execution speeds.

---

## 🚀 Language Syntax Preview

Bork's only record declaration is `class`, with constructor calls and mutable fields:

```bork
class Point { x: i32 }
fun main(): i32 {
    val point = Point(1)
    point.x = 2
    return point.x
}
```

Class values are not Copy and have no structural equality. `val` fixes the binding while fields stay mutable. See [the language guide](docs/language.md) for classes and managed `ArenaRef<T>` handles.

```kotlin
// A function taking types and a closure (lambda) as its last parameter
fun action(a: Int, b: Int, block: (Int, Int) -> Int): Int {
    return block(a, b)
}

fun main() {
    // Region: main block
    {
        var accumulator = 0
        val threshold = 5
        
        // Loop block acts as a repeating sub-region
        for (i in 0..10) {
            // DSL-style closure execution (trailing lambda)
            accumulator = action(accumulator, i) { acc, current ->
                if (current > threshold) {
                    acc + current
                } else {
                    acc
                }
            }
        }
    } 
    // End of main block -> entire arena memory released instantly in bulk.
}
```

---

## Compiler CLI

Checking a program does not require LLVM or the `codegen` Cargo feature:

```bash
cargo run --bin bork -- path/to/file.bork
cargo run --bin bork -- --dump-arenas path/to/file.bork
```

`bork build -g file.bork` enables source debugging and runtime Ref/arena inspection in GDB and LLDB; see [docs/debugging.md](docs/debugging.md).

`--dump-arenas` prints the compile-time arena / ownership tree (see [docs/memory-model.md](docs/memory-model.md)).

`bork build --layout=align file.bork` starts the loops of the program at multiples of 64 bytes, so that the speed of tight loops does not depend on where the linker puts them (x86-64; measured on Zen 5 only, see [docs/mir/data/517](docs/mir/data/517/m1/README.md)). It does not touch the runtime. `--layout=pgo` links a runtime compiled with a stored profile ([how it is made](crates/bork_runtime/pgo/README.md)); `--layout=align,pgo` does both. `pgo` is about speed, not about even speed: it is faster on average, but a few copies of a program run much slower than the rest ([measurements](docs/mir/data/517/m2/README.md)). `--layout=none` is the default and changes nothing. A layout that cannot be used, for example with `-g`, is skipped with a warning; `--layout-strict` makes that an error. `--layout-report <path>` writes what was asked for, applied and linked. Give `--layout` once, with a comma-separated list; it cannot be combined with `--emit-mir`.

`bork build --emit-mir file.bork` prints the MIR of every function instead of building (see [docs/mir/example.md](docs/mir/example.md)).

A from-source build with `--features codegen` needs LLVM 23, `clang`, and the shared libraries that `llvm-23-dev` installs with itself: `libz3`, `libedit`, `libxml2`, `libzstd`, and `libffi`. Ubuntu's default archive may not have LLVM 23 yet; use [apt.llvm.org](https://apt.llvm.org/):

```bash
wget -qO- https://apt.llvm.org/llvm-snapshot.gpg.key | sudo tee /etc/apt/trusted.gpg.d/apt.llvm.org.asc
source /etc/os-release
echo "deb http://apt.llvm.org/${VERSION_CODENAME}/ llvm-toolchain-${VERSION_CODENAME}-23 main" | sudo tee /etc/apt/sources.list.d/llvm-23.list
sudo apt-get update
sudo apt-get install llvm-23-dev clang
cargo run --features codegen -- build file.bork
cargo run --features codegen -- build -o out file.bork
```

Inkwell is pinned to `llvm23-1-force-dynamic`, so the compiler links `libLLVM.so`
and does not fall back to static archives. `llvm-config-23` is usually enough.
For a non-apt prefix, set `LLVM_SYS_231_PREFIX` to the directory that contains
`bin/llvm-config`.

A released `bork` binary does not need LLVM installed on the machine that runs
it. Build a release binary and copy the SONAME next to it (`RUNPATH` is
`$ORIGIN`):

```bash
cargo build --release --features codegen --bin bork
scripts/bundle-llvm.sh
```

Ship `bork` and the copied `libLLVM*` file in the same directory. `bork build`
still needs `clang` to link the user's program. Checking a program
(`cargo run --bin bork`) does not link LLVM. The bundled `libLLVM.so` still
loads ordinary system libraries (`libz3`, `libedit`, `libxml2`, `libzstd`,
`libffi`); it does not load an LLVM install.

The runtime archive is built automatically. Set `BORK_RUNTIME_LIB` to override
its path when invoking `bork build`, for example when using a separately built
`libbork_runtime.a`.

Run the full test suite, including the `bork_runtime` crate and the
`bork build` golden tests:

```bash
cargo test --workspace --features codegen
```

Runnable `.bork` examples grouped by frontend vs codegen live in [`programs/`](programs/README.md); `cargo test programs_corpus --features codegen` runs that corpus.

## Typecheck

`bork file.bork` runs parse, ownership, and full typecheck.
`bork build` currently supports the phase 2 codegen subset — see
`docs/superpowers/specs/2026-09-23-typed-hir-llvm-design.md`.

## Editor / LSP

Frontend and codegen diagnostics are available through a stdio language server:

```bash
cargo build --bin bork-lsp
# Point your editor's LSP client at: target/debug/bork-lsp
# Language id: bork
# (requires the default `lsp` Cargo feature)
```

On document open/change the server runs `frontend::check`, then the same codegen gate as
`bork build` when the program is clean. Hover shows type, arena, and ownership for bindings. Use
**Bork: Dump Arenas** for the ASCII arena tree (same as `bork --dump-arenas`).

See [docs/memory-model.md](docs/memory-model.md) for Copy/Move and region semantics.

### Cursor

Build and install the local Cursor extension from the repository root:

```bash
cargo build --bin bork-lsp
cd tools/bork-lsp-extension
npm install --omit=dev
npx @vscode/vsce package --allow-missing-repository
cursor --install-extension bork-language-support-0.0.1.vsix --force
```

Open the repository in Cursor and edit `.bork` files. The extension starts
`target/debug/bork-lsp`; if it is missing, it falls back to `cargo run --quiet
--bin bork-lsp`.
