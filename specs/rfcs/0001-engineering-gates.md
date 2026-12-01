# RFC 0001 — Engineering gates

- Feature: engineering-gates
- Status: Accepted
- Date: 2026-11-29
- Inspiration: Tyr Chen's `rust-lib-template` / `renovate`

## Summary

Adopt a single entry point (`make check`) and machine-verifiable supply-chain
checks (cargo-deny, typos) so quality does not depend on remembering a flag
list. Add specs and an agent discipline file so the reasoning behind a change
outlives the session that produced it.

## Motivation

The correctness core is already strong: `u128` atomic arithmetic, identity
canonicalization, reverse-verified counterexamples, `unsafe_code = forbid`,
MSRV 1.88 in CI. The weak surface was engineering hygiene:

1. No `Makefile` — every gate was a hand-typed shell command, easy to omit.
2. No dependency audit — the "six dependencies, single binary" claim was
   asserted in docs but never machine-checked.
3. No spell check across a growing doc set; two rounds of doc drift had
   already been caught by manual review.
4. No spec layer — design decisions lived only in commit messages and
   CHANGELOG prose, so the same drift kept recurring.

## Guide-level explanation

```bash
make check     # fmt + clippy + test + MSRV + deny + typos: what CI runs
make cov       # coverage report
make changes   # release notes from conventional commits (not CHANGELOG.md)
```

CI gains `deny` and `typos` steps. `CHANGELOG.md` stays hand-curated in Keep a
Changelog format; git-cliff is used only for release bodies.

## Reference-level explanation

- `Makefile` keeps every existing flag (`--locked`, `--all-targets`,
  `--all-features`, `-D warnings`, MSRV 1.88 default **and** web feature).
- `deny.toml` uses an explicit SPDX allowlist, `all-features = true` so the
  optional `web` tree is audited too, `unknown-registry/git = deny`.
- `_typos.toml` excludes `CHANGELOG.md` (historical prose) and `target/`.
- `cliff.toml` generates release notes from conventional commits; it never
  rewrites `CHANGELOG.md`.
- `AGENTS.md` records the discipline: scoped verification, no `cargo clean`
  without asking, reject-don't-sanitize at boundaries, docs/specs placement.
- `specs/` records decisions; `docs/` records the user contract.

## Alternatives considered

- **Copy the template wholesale** (2024 edition, nightly fmt, nextest, thiserror,
  typed-builder, tokio everywhere): rejected. It would raise MSRV, add
  dependencies, and destroy the deliberate "offline, six deps, one binary"
  positioning. We adopt the *discipline*, not the *stack*.
- **Let git-cliff own CHANGELOG.md**: rejected. Our changelog entries are
  hand-written explanations of *why* a bug mattered; auto-generated commit
  summaries would lose that and break the existing Keep a Changelog links.

## Verification plan

- `make check` exits 0 locally.
- CI green with the two new steps.
- `cargo deny check` reports no unignored advisories, no disallowed licenses,
  no unknown sources.
- No change to the library public API, CLI surface, or dependency tree.

## Open item found by the new gate

`cargo deny check` surfaced **RUSTSEC-2026-0543: chrono is unmaintained** (all
versions; no safe upgrade; upstream recommends `jiff` or `time`). Our usage is
two stable APIs in two modules (`DateTime::parse_from_rfc3339` and
`with_timezone(&Utc).format("%Y-%m-%d")`). It is recorded as a reasoned ignore
in `deny.toml` so the gate is green without hiding the risk. Migrating the
dependency changes the release binary and the "six dependencies" claim, so it
is intentionally a separate change — do not fold it into this RFC's commit.

**Resolved by [RFC 0005](0005-owning-the-rfc3339-grammar.md).** The dependency
was removed rather than replaced: the same measurement that made a swap look
easy showed that the obvious replacement parses a looser dialect and would have
widened what `validate` accepts. `deny.toml` no longer ignores any advisory.

