# kite-x402-reconciler — agent instructions

Discipline for humans and agents working in this repo. Adapted from Tyr
Chen's `rust-lib-template` AGENTS.md, with rules that would raise our MSRV or
add dependencies deliberately removed.

## Product invariants (do not violate)

- **Offline, zero-network, single binary.** The default build has six direct
  dependencies; the most recent addition, `sha2`, serves only the policy digest,
  and timestamps are parsed by `src/time.rs` rather than by a calendar crate. The
  optional `web` feature is a *shell*, off by default; it
  must never duplicate validation or money logic — every endpoint calls the
  same library functions as the CLI.
- **MSRV 1.88, edition 2021.** Do not bump the edition, switch to nightly
  rustfmt, or add a dependency that raises `rust-version` without an explicit
  decision recorded in `specs/`.
- **Exit codes are a contract** (`0` ok / `1` runtime failure / `2` usage /
  `3` gate failed). A broken input is `1`, never `3`, and a flag that cannot be
  honoured is `2`, never `3`. `report` writes its artifact before the gate is
  judged. `3` also covers `policy diff` finding a loosening: in both cases the
  meaning is "do not proceed without a human".
- **Policy is a reviewed artifact, one-way.** Severity overrides, the network
  allowlist and the default gate live in a committed policy file — never in
  environment variables, a writable store, or an ad-hoc flag that only one
  caller remembers. `--fail-on` may tighten a policy's gate; a flag that would
  relax it exits `2`. No command writes a policy back. A new issue code must be
  added to `validate::KNOWN_CODES` *with its built-in severity*, otherwise no
  policy can name it and the registry-reachability test fails; the severity is
  what `policy diff` compares against, so a wrong one turns a loosening into a
  tightening.
- **Automation may tighten an audit, never loosen one.** A change that loosens
  needs a human, and that judgement is computed by `policy diff`, not assembled
  by reading two files: if you add a rule, a network or a gate change, make the
  diff say what it does to the audit, and keep the changeset id covering the
  change rather than the file it arrived in.
- **Release only on explicit "发"**: unreleased work accumulates in
  `[Unreleased]`. Adding a `Format` variant is semver-minor; a formal release
  after `Format::Html` should be 0.3.0.

## Completion discipline

- Do not stop at a draft or "good enough" pass. If the requested outcome is
  not fully achieved, keep going or name the concrete blocker.
- Before declaring done: inspect the diff, run the smallest meaningful checks
  for the touched surface, and explain any skipped heavyweight gate.
- Honest status: never claim a task is finished when it is a first pass.

## Development workflow

- Use the `Makefile` targets. For a new automation task, add a `make` target
  rather than an ad-hoc shell script. Discoverable automation beats memory.
- Run `make check` (fmt + clippy + test + MSRV default/web + deny + typos)
  when Rust source, public APIs, tests, features, manifests, or generated
  artifacts change.
- For doc/spec-only changes, validate the docs (links, indexes, rendered
  Markdown) instead of running the full Rust gate.
- If unsure what broke, run the narrowest command first (`cargo test -p
  <crate> <name>`, `cargo check --features web`) and widen only if warranted.
- **Never run `cargo clean`** — ask first. Multi-session builds use the shared
  cargo cache; a clean nukes other people's work and invalidates incremental
  builds. If a stale-build symptom appears, `touch` the source file to force
  recompilation instead (this repo has hit a cp-without-mtime false failure).

## Code quality

- Borrow-checker and type design: make illegal states unrepresentable; prefer
  `NonZeroU*` and newtypes over runtime checks; implement `Debug` on all types.
- **No panics on external input.** Ledger bytes, HTTP bodies and CLI args are
  hostile. Use `?`, `.get()`, `try_into()`, explicit `match`. `unwrap`/
  `expect` are acceptable only for invariants the type system already proves
  (e.g. serializing to `String` cannot fail), never on user data.
- Checked arithmetic on external values: `checked_*` / `saturating_*`. The
  `u128` money path and overflow counter exist so totals never silently lie.
- Library errors use the hand-written `ReconcileError` (no `thiserror` — that
  dependency was deliberately avoided); applications use `anyhow`.
- Add new comparison/normalization fields through the existing helpers in
  `model.rs` (`normalize_hash`, `normalize_address`, `normalize_nonce`), so
  validate / duplicates / reconcile / summary cannot disagree about identity.

## Safety & security

- `#![forbid(unsafe_code)]` is set at the crate root. Keep it.
- Validate at the boundary; prefer rejection to sanitization. Enforce length
  caps in bytes, allowlists over blocklists, bounds on every collection.
- HTML output goes through `report::html_escape`; the browser UI uses
  `textContent`, never `innerHTML`. Every new rendered field needs an
  injection counterexample.
- For any bug fix: write a counterexample that **fails on the unpatched
  base**, fix it, then reverse-verify the test fails again when the fix is
  removed. This is the project's definition of "a real bug was fixed".

## Test strength (the thing to actually review)

- **Assert both directions.** A test that only checks the *absence* of a
  finding ("a padded hash must not be flagged") is satisfied by a function that
  never flags anything. Every guard needs a positive counterexample next to its
  negative one. Mutation testing found `is_hex_string -> true` surviving the
  whole suite for exactly this reason.
- **The diff is not the deliverable; the verification set is.** Reviewing a
  change means asking "which test would fail if this line were wrong?", not
  re-reading the implementation. If no test would fail, the change is not
  verified no matter how clean it reads.
- `make mutants` (full) and `make mutants-diff` (changed lines only) break the
  source on purpose and require the test set to notice. **Always pass
  `--all-features`** — the Makefile does — or every `web` mutant is reported as
  survived because the module is not compiled.
- A surviving mutant is one of three things: a **test gap** (add the missing
  assertion), an **equivalent mutant** (the code and its mutation behave
  identically for all inputs — acceptable, must be reasoned about in
  `specs/rfcs/0002-mutation-tested-quality.md`), or a **real defect**. Decide
  which before moving on; do not silently accept a number.
- Prefer assertions on observable contracts (exit codes, rendered text, CSS
  severity classes, counts) over assertions on internals. The HTML report's
  `class="card err"` is user-visible behaviour, not decoration.


## Documentation & specs

- `docs/` holds the user contract (ARCHITECTURE / USAGE / TESTING / DESIGN).
  `specs/` holds the reasoning (RFCs, PRDs, verification plans). Update the
  index in `specs/README.md` whenever a spec is added.
- A non-trivial change should point at the spec it implements. If none
  exists, decide whether the change needs one; don't retrofit user docs with
  implementation details.
- When changing a CLI surface or output format, update README, USAGE,
  ARCHITECTURE and CHANGELOG together in the same commit — this repo has been
  burned by drift twice.
- CHANGELOG.md is hand-curated in Keep a Changelog format. git-cliff generates
  release bodies only (`make changes`), never overwrites it.
