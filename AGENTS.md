# Working in gamehub (for coding agents)

- **Tests run where the work is done, not on GitHub** (Arnd, 2026-12-17: GitHub is congested
  at times, and we run the tests anyway).
- **Merge first, check afterwards** (Arnd, 2026-12-29). Merge once `cd rust && cargo check --locked
  --all-targets` passes with main merged in, then run `cargo test --locked` there on the newest
  main. When it fails, whoever sees it fixes it or takes the change back, with another merge. The
  ci workflow runs the same, but only by hand.
- **Test budget: 2 minutes.** The fast tests finish within 2 minutes of running; compiling
  doesn't count. Never raise the budget to fit a test: make the
  test faster or move it to the slow suite.
- **Slow suite:** tests that are slow or need more than the code (a running server, node) are
  `#[ignore = "<why>"]` (Rust) and run only when the ci workflow is started by hand ("Run
  workflow"), or locally with `cd rust && cargo test -- --include-ignored`. A slow suite never
  starts on its own (no push or path triggers): only by hand.
- The Rust client in `rust/` is used by Solvane, pinned by commit: a change to its API needs the
  matching change there.
