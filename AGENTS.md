# AGENTS.md

## Running tests

Run only the tests that cover the part you changed (`--lib <filter>`, `--test <name>`, or the specific
corpus test). The rest runs in CI; do not run the whole suite locally unless the user asks.

Every heavy command (a cargo build or test, a corpus run, a mutation run, a benchmark) goes through the guard, in every
worktree and session:

```sh
export LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu   # libz3.so.4 for the LLVM 23 build
mkdir -p target
scripts/guarded.sh cargo test --profile ci --features codegen --test programs -- --test-threads=2 > target/programs.log 2>&1
scripts/guarded.sh bench tools/bench_adaptive.sh        # a measurement: same limits and lock, no `nice`
```

- Use `--profile ci` (`opt-level = 1`, `incremental = false`) for heavy execution tests (`programs`, goldens, `closure_writes`,
  `bork_runtime --features debug-runtime`, `--lib`): it runs 3–8× faster than `dev`. Keep default `dev` (incremental,
  `opt-level = 0`) for mutation loops that edit `src/` and run one small unit test per mutant.
- For no-LSP checks locally, run `cargo check --workspace --no-default-features --all-targets` (only `src/lib.rs`,
  `tests/fnonce_fields.rs`, and `tests/hover_golden.rs` gate on `feature = "lsp"`).
- Run fast `--lib <filter>` checks before batching heavy goldens/`programs`; avoid combining 6–7 test binaries with
  `--test-threads=4` under `GUARD_MEM=5–6` (triggers exit 137). Remove finished worktrees you created so disks stay clear.

- It gives the job 6 GiB and no swap, all its children included, and starts only if 4 GiB more are available
  (`GUARD_MEM`, `GUARD_RESERVE`, `GUARD_DISK`, `GUARD_WAIT`; see the head of the script). One guarded job runs at a time
  in all worktrees of the repository. `build` (the default) also lowers the priority and sets `CARGO_BUILD_JOBS=2`.
- Exit 75 and `BLOCKED` mean the job did not run, or was stopped for disk space: report it as BLOCKED, never as a failure or a
  pass, and do not run the command without the guard. Exit 137 is the memory cap: use `-j1`, fewer test threads or smaller parts.
- If `scripts/test_guarded.sh` fails, stop heavy work and say so.
- Compare variants of a benchmark only under the same profile and settings, with nothing else building.
- `/tmp` is in memory here. Build directories, repository copies and large outputs go below the worktree's `target/`. Remove
  only what you made yourself, never the files, caches or worktrees of others.
- The guard is no promise that the machine never runs out of memory: it reads the available memory once, before the start, and
  processes started without it are neither limited nor locked out.
- Without `LD_LIBRARY_PATH` the test binary fails with `libz3.so.4: cannot open shared object file`.
- Tests that link executables need `clang` on `PATH`; without it they fail with
  `failed to run clang: No such file or directory`. That is an environment problem, not a code failure.

## Review comments on a PR (every thread gets an answer)

**ALWAYS reply to every review thread on a PR, in the PR itself, without being asked.** Fixing the code is not a reply:
each thread (human, OpenCodeReview, CodeRabbit, any bot) gets its own answer in that thread, and you do it as soon as you
have pushed or decided, not when the user reminds you. Never resolve a thread without a reply.

Before you tell the user a PR is done, no review thread may be left silently open. List them with
`gh api graphql` (`reviewThreads`: `id`, `isResolved`, `path`, `line`, first comment) and for each one:

- **Fixed:** reply with the commit SHA (`fixed in <sha>`), then resolve the thread.
- **Wrong or not applicable:** reply with the concrete reason (the code that disproves it), then resolve.
  Verify the claim in the code first; bots confuse AST control flow with checker control flow.
- **Valid but deferred:** reply with the issue that tracks it (`tracked in #N`), create that issue if none exists,
  then resolve. Never defer without an issue number.

Rules:
- Do this after every push: a new push can add new threads (OpenCodeReview and CodeRabbit re-review each head).
- Check CI against the PR's *current* head SHA (`gh pr view <n> --json headRefOid`, then `gh pr checks <n>` or `gh run list --branch <b> --json headSha,name,status,conclusion`; plain `gh run list` does not show SHAs), not
  the first red result you see; a push that GitHub did not register leaves the old runs on the old SHA.
- When you report status, say per thread what happened (fixed / rejected / deferred, with SHA or issue), and which
  CI checks are green on which SHA. Do not write "addressed" without one of those.
- Re-run the golden targets after any change to comments or prelude source too (spans move).

## Finish what the task lists (no "what I did not do" list)

Never end a report with a list of things left undone that the task asked for or that are still open. If something is
unfinished, finish it before reporting: write the missing test, run the missing check, settle the open question. Report
only what is actually done and verified. The one exception is a real blocker (missing access, an ambiguous requirement
that needs the user's decision); then say what blocks it and ask, instead of listing it as a note.
