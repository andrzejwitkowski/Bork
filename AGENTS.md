# AGENTS.md

## Running tests (the full suite can crash the machine)

Plain `cargo test --features codegen` takes the machine down (parallel LLVM compiles and test
processes). Run it throttled and in the background, with output to a file:

```sh
export LD_LIBRARY_PATH=/home/enrju/llvm23-prefix/usr/lib/x86_64-linux-gnu   # libz3.so.4 for the LLVM 23 build
nice -n 19 cargo test -j1 --features codegen -- --test-threads=1 > /path/to/log 2>&1 &
```

- Run a narrow target (`--lib <filter>`, `--test <name>`) instead of the whole suite when possible.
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
- Run the **whole** `--lib` target before pushing, not a `--lib <filter>`: a layout corpus test that the filter skipped
  is what turned CI red on #354. Re-run the golden targets after any change to comments or prelude source too (spans move).

## Finish what the task lists (no "what I did not do" list)

Never end a report with a list of things left undone that the task asked for or that are still open. If something is
unfinished, finish it before reporting: write the missing test, run the missing check, settle the open question. Report
only what is actually done and verified. The one exception is a real blocker (missing access, an ambiguous requirement
that needs the user's decision); then say what blocks it and ask, instead of listing it as a note.
