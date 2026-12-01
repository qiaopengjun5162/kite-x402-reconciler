# Architecture

## Layering

```
src/main.rs        clap CLI — thin, only wires commands to the library
src/lib.rs         public library API + sample_records()
  ├─ model.rs      SettlementRecord (mirrors Kite SettleResponse), NetworkId
  ├─ errors.rs     ReconcileError + Result alias
  ├─ ingest.rs     text/file/stdin -> Vec<SettlementRecord>; decode PAYMENT-RESPONSE
  ├─ validate.rs   per-record rules + cross-record duplicate/replay detection
  ├─ reconcile.rs  aggregate by network/payer/day with exact u128 arithmetic
  ├─ diff.rs       local-vs-facilitator pairing; four discrepancy kinds
  ├─ policy.rs     audit policy artifact: canonical form, sha256 identity, severity/net allowlist
  ├─ changeset.rs  two policies compared by meaning: tighten/loosen verdict + change identity
  ├─ gate.rs       --fail-on threshold -> process exit status
  ├─ time.rs       strict RFC 3339 parse -> UTC calendar day, no calendar dependency
  ├─ report.rs     render ValidationReport / Summary / diff / records as text|json|csv|html
  └─ web.rs        [feature = "web"] local-only axum shell + embedded HTML page
```

The CLI deliberately contains no business logic. Everything is testable through the library API. The web shell follows the same rule: its endpoints call `parse_records` / `summarize` / `validate_all` / `reconcile` / `render_*` and add no accounting logic of their own, so a browser user and a CLI user get the same answer from the same bytes.

## Data flow

```
file / stdin ──ingest::parse_records──> Vec<SettlementRecord>
                                            │
                    ┌───────────────────────┼────────────────────────┐
                    v                       v                        v
             validate::validate_all   reconcile::summarize      report::render_records
                    │                       │
              ValidationReport          Summary
                    │                       │
     policy::evaluate(policy, records)      │   (allowlist + severity overrides
                    │                       │    + provenance, when a policy is given)
                    └────────report.rs render text|json|csv|html─────┘
                                       │
                              gate.rs --fail-on -> exit 0/1/2/3
```

Policy is applied *after* validation, never inside it: `validate_all` stays the
one place that decides what a finding is, and `policy::apply` is the one place
that decides what a finding is worth. Severity counters are recomputed through
`ValidationReport::from_issues`, so a suppressed finding cannot leave a stale
count behind. `policy::evaluate` is the single entry point every command uses,
which is why a report cannot carry findings from one policy and a digest from
another.

Two-ledger mode feeds a second file into `diff::reconcile`, which emits a
`LedgerDiff` rendered by the same `report.rs` and gated by the same `gate.rs`.

Policy review is a third topology, with no ledger at all:

```
policy.json ──Policy::load──> Policy ──┐
                                       ├─ changeset::PolicyDiff::between ─> verdict + changeset id
proposal.json ─Policy::load─> Policy ──┘                                       │
                                                              exit 3 when anything loosens
```

`changeset` compares *effective* rules — stated, or the built-in severity from
`validate::KNOWN_CODES` — so the two traps of a text diff disappear: writing
down the severity that already applied is not a change, and deleting a rule is
one. It needs neither a clock nor a ledger, which is what lets a pull request
run it as a pure function of two files.

## Key design decisions

1. **Facilitator-compatible model.** Field names and JSON aliases match
   `kite-x402-axum`'s `SettleResponse`, so records exported by a real Kite
   service can be fed in unchanged. Bookkeeping fields (resource / timestamp /
   nonce) are optional so real facilitator output still deserializes.

2. **Exact money math.** `amount` is a decimal string in atomic units and is
   parsed to `u128`. Sums are `u128`. There is no floating point anywhere in
   the money path. `format_atomic(value, decimals)` converts to a human string
   with string padding only when display is needed.

3. **CAIP-2 by default, allowlist by policy.** Network validation checks the
   `namespace:reference` shape instead of hard-coding chain IDs, so new Kite
   networks work without a code change. An operator who needs a closed set
   states it in a policy's `networks` list; that is a reviewed artifact, not a
   compiled-in constant that expires.

4. **Detecting replay.** A transaction hash should appear once (duplicate =
   error). A `(payer, nonce)` pair should appear once (reused nonce = error);
   the same nonce under a different payer is fine.

5. **Offline-first.** No network calls; all deps are common crates with local
   caches. `cargo test --offline` works after the first fetch.

6. **Optional, local-only web shell.** `web.rs` is behind the non-default `web`
   feature, so the normal CLI keeps its six dependencies and single binary.
   When enabled it binds `127.0.0.1` only (no `--host` flag, no auth, no CORS)
   and embeds its page at compile time. This keeps the browser view a
   convenience layer, never a new deployment surface.

## Extension points

- Add a new validation rule: add a check in `validate::validate_all` plus a
  stable `code` string, add `(code, severity)` to `validate::KNOWN_CODES`, and
  add a unit test. Forgetting the registry entry is caught by
  `the_known_code_registry_is_exactly_what_the_validator_emits`, which compares
  both the codes and their severities against what the validator emits — a code
  a policy cannot name is a code nobody can retune, and a wrong severity there
  makes `policy diff` call a loosening a tightening.
- Add a new grouping: add a `BTreeMap` to `Summary`, fill it in `summarize`, and
  add it to `Summary::groups()`. That list is the only place the breakdowns are
  named — text, CSV and HTML all iterate it — so a grouping that is not in it
  is computed on every record and never shown.
- Add an input format: extend `ingest::parse_records`.
- Add a new output format: extend `report::Format` and the render functions.
