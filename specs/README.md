# Specs

Specifications that describe *why* and *what* before code describes *how*.
Adapted from Tyr Chen's `rust-lib-template` / `renovate` convention.

## Why this directory exists

`docs/` holds the contract with users (ARCHITECTURE, USAGE, TESTING, DESIGN).
`specs/` holds the reasoning that produced a change: the problem, the decision,
and how we verified it. Keeping them separate is what stops implementation
details from silently drifting into user-facing docs — the failure mode this
project hit twice before (ARCHITECTURE missing `diff`/`gate`, DESIGN quoting
six commands and `thiserror`).

## Conventions

- Name a spec `{feature-name}-{type}.md`, e.g. `html-report-prd.md`,
  `nonce-canonicalization-design.md`, `web-ui-verification-plan.md`.
- `type` is one of: `prd`, `design`, `impl-plan`, `verification-plan`,
  `review`, `rfc`.
- Number significant cross-cutting decisions as RFCs in `specs/rfcs/`
  (`0001-...`, `0002-...`) and link them from the index below.
- Update this index whenever a spec is added. A spec nobody can find is a
  spec nobody follows.
- Specs are not release artifacts. Keep them concise and current; when a
  decision is superseded, mark it superseded rather than deleting history.

## Index

| Spec | Type | Status |
|---|---|---|
| `rfcs/0001-engineering-gates.md` | rfc | Accepted |
| `rfcs/0002-mutation-tested-quality.md` | rfc | Accepted |
| `rfcs/0003-policy-as-code.md` | rfc | Accepted |
| `rfcs/0004-reviewable-changesets.md` | rfc | Accepted |

## Relationship to AGENTS.md

`AGENTS.md` is the *discipline* (how we work); `specs/` is the *record* (what
we decided and why). Both are enforced by the same rule: a non-trivial change
should be able to point at the spec it implements.
