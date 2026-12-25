# RFC 0003: policy as code

- **Status**: Accepted
- **Date**: 2026-11-30
- **Supersedes**: nothing
- **Related**: RFC 0001 (engineering gates), RFC 0002 (mutation-tested quality)

## Problem

The tool answers two different questions and only one of them was in the
repository:

1. **What is wrong with this ledger?** — structural rules, compiled in, the same
   answer for everyone. `validate` already did this.
2. **Does that make this ledger unacceptable for *us*?** — which chains are in
   scope, how serious each finding is, what may pass an unattended run. Before
   this RFC that judgement existed in exactly two places, both invisible to
   review: a `--fail-on` flag typed at each call site, and severities compiled
   into `validate.rs`.

The consequences are the ones that show up in production rather than in tests:

- **Two truths for one ledger.** A CI step ran `--fail-on error`, the nightly
  cron ran `--fail-on warning`, and the same day of settlements produced "green"
  and "red" depending on who asked. Neither invocation recorded which rule it
  used, so the disagreement could not even be reconstructed afterwards.
- **Judgement changed by recompiling.** "In production a short transaction hash
  is unacceptable; in staging the mock facilitator emits them" is a policy
  question. The only way to express it was to patch the source, which is a code
  change travelling through the same review path as money logic.
- **No allowlist at all.** `network` was validated as CAIP-2 *shape* only, by
  design, so a settlement on `eip155:1` was perfectly clean for a service that
  only operates on `eip155:2424`. That is documented as a limitation, but an
  auditor reasonably asks for a closed set without asking for a compiled-in
  constant that expires the day a new chain launches.
- **Audit artifacts without provenance.** A JSON report said `3 errors`. It did
  not say under which rules those three were counted, so two reports from
  different months were not comparable.

The pattern is the one behind "artifact as code": judgement that lives in an
invocation, an environment variable, or a database column is invisible to code
review, to `git log`, and to any agent reasoning about the repository.

## Decision

**A policy is one JSON document under version control, and it is the only
source of that judgement.**

```json
{
  "version": 1,
  "networks": ["eip155:2424"],
  "rules": { "invalid-transaction": "error" },
  "gate": { "fail_on": "error" }
}
```

1. **One-way, one source.** `--policy` reads it; nothing writes it. No
   `--save-policy`, no admin endpoint, no copy in a database. Changing the rules
   means editing the file and reviewing the diff.
2. **The flag may tighten, never relax.** `gate.fail_on` is the threshold a
   reviewer signed off on. An explicit `--fail-on` at or above it wins; a weaker
   one is refused with exit `2` and the run does not happen. Silently honouring
   it would reopen the exact hole the file closes, and silently ignoring it would
   make the CLI lie about what it accepted.
3. **Content-addressed identity.** The digest is `sha256` over the *canonical*
   serialization (defaults filled in, key order fixed, two-space indentation,
   one trailing newline), printed as `sha256:<hex>`. Re-indenting the file does
   not change the identity; a rule change does. The hashed bytes are exactly the
   bytes `policy show` prints, so the value is reproducible without this crate:
   `policy show p.json | tail -n +2 | shasum -a 256`. A pinned vector and an
   end-to-end test hold both halves of that claim.
4. **Provenance in the artifact.** `validation.policy = {digest, gate, source}`
   in JSON reports, a `policy` line in text and HTML, `policy` in `reconcile`'s
   diff. This is the property that makes an audit reproducible: same ledger plus
   same digest must give the same verdict.
5. **Static load, separate pre-flight.** Loading reads one document and checks
   it against facts compiled into the binary — the issue-code registry, the
   CAIP-2 grammar, the schema version — and nothing else. It never reads the
   clock, the network, or another file, so a policy that loads in CI loads on a
   running instance. The cross-artifact question ("what would this policy do to
   today's ledger?") is `policy check --input`, a pre-flight tool that is
   deliberately *not* on the load path.
6. **Typos are load errors.** Unknown issue code, unknown key, a rule code stated
   twice in `rules`, malformed or duplicated network entry, unknown `fail_on`
   word: all rejected. A rule that looks enforced and never fires is worse than
   no rule, because the operator stops looking.

### Boundaries

- **Policy is not data.** Records, ledgers and receipts are external input and
  stay out of the artifact. A policy holds rules, never rows.
- **Policy is not a plugin system.** It retunes existing findings; it cannot add
  a new check. Adding a check is a code change with a code, a registry entry and
  a test — precisely so that behaviour cannot appear without review.
- **`reconcile` findings are structural.** A local-only or amount-mismatch
  discrepancy is not a matter of taste, so a policy does not retune those
  severities. It contributes the gate and the provenance there, and the RFC says
  so rather than pretending the two surfaces are identical.
- **CSV provenance is appended, never inserted.** The original boundary said a
  CSV table had nowhere to put a digest without breaking parsers. The shipped
  resolution appends three trailing columns — `policy_digest,policy_gate,
  policy_source` — after the original columns, so positional readers keep
  working, and a judged ledger with no finding rows emits one carrier row that
  carries them. Documented in USAGE.md and covered by the CSV tests.

## Cost

- **One new dependency: `sha2`.** The digest is the one part that should not be
  hand-rolled. It moves the default build from six direct dependencies to seven
  (`digest` and friends are transitive). Recorded here because the dependency
  count is part of the product's promise, not an implementation detail.
- **A second artifact to keep valid.** Mitigated by `policy check` (load check
  plus a ledger preview) and by the shipped `policy.example.json`, which an
  integration test loads so the example cannot rot.
- **A stricter CLI contract.** `--fail-on` no longer has a documented default of
  `none`; it defaults to the policy's gate when a policy is present. This is a
  behaviour change for callers that pass a policy *and* rely on a weakened flag —
  intentionally: those callers were the problem.

## Verification

- **Counterexamples on the unpatched base.** Each rule was written as a test
  that fails without the code: an unknown code loads (before) / is refused
  (after); `off` leaves the finding; a relaxed flag runs (before) / exits `2`
  (after); a report carries no digest.
- **Registry reachability.** `the_known_code_registry_is_exactly_what_the_validator_emits`
  builds one batch that triggers every validator code and compares the emitted
  set against `KNOWN_CODES` in both directions, so a new check cannot ship
  unnamed (and un-retunable) and a listed code cannot go dead.
- **Digest stability.** A pinned digest plus a shell-reproducible recipe; the
  formatting-insensitivity and meaning-sensitivity directions both asserted.
- **End to end.** 19 integration tests in `tests/policy.rs` cover exit codes
  (`0` clean / `1` bad artifact / `2` loosening flag / `3` dirty ledger), the
  digest appearing in JSON *and* HTML reports, the preview's "silenced" count,
  `reconcile` provenance, and the shipped example.
- `make check` (fmt, clippy `-D warnings`, tests with `--all-features`, MSRV
  1.88 both feature sets, `cargo-deny`, `typos`) passes, and `make mutants-diff`
  is the PR gate for the new module.

## Alternatives considered

- **Environment variables** (`KITE_FAIL_ON`, `KITE_NETWORKS`). Invisible to code
  review, travels with whoever exported them, and three variables already exist
  as "optional hints" the README admits nobody can audit. Rejected as the home
  for judgement.
- **TOML.** Prettier for hand editing, but adds `toml` + `toml_edit` +
  `winnow` to a build whose pitch is a small dependency set, for a document that
  is mostly machine-read. JSON is already a dependency and keeps one parser for
  input, output and artifacts.
- **A minimal hand-written SHA-256.** No new dependency, but "we wrote our own
  hash" is the wrong trade in a tool whose digest ends up in audit reports, even
  though it is used for identity rather than authentication.
- **Letting `--fail-on` win.** Simplest to implement and wrong: the flag would
  become the real policy, and the file would be decoration.
- **Applying policy inside `validate_all`.** Would have made the validator depend
  on a configuration artifact and split "what is a finding" from "what a finding
  is worth". Keeping the two steps separate is why the counters can be recomputed
  from one constructor.
