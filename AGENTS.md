# Working in gamehub (for coding agents)

- **CI test budget: 2 minutes.** The tests CI runs on every push and pull request
  (`.github/workflows/ci.yml`) finish within 2 minutes of running; installing and compiling
  don't count. The test step times out past it. Never raise the budget to fit a test: make the
  test faster or move it to the slow suite.
- **Slow suite:** tests that are slow or need more than the code (a running server, node) are
  `#[ignore = "<why>"]` (Rust) and run only when the ci workflow is started by hand ("Run
  workflow"), or locally with `cd rust && cargo test -- --include-ignored`. A slow suite may also
  start automatically for a good reason named in its trigger (the files it guards changed).
- The Rust client in `rust/` is used by Solvane, pinned by commit: a change to its API needs the
  matching change there.
