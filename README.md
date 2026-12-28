# kite-x402-reconciler

A small, dependency-light CLI + Rust library for **reconciling and auditing Kite x402 settlement records**.

If you run an x402-paid service on the Kite chain, the facilitator returns a `SettleResponse` for every settled request (also base64-encoded into the `PAYMENT-RESPONSE` header). This tool answers the questions that come *after* the money is collected:

- **Are these records valid?** — field checks, CAIP-2 network, atomic-unit amounts, duplicate transactions, replayed nonces.
- **How much did I earn?** — exact aggregation by network / payer / day, using `u128` (no float errors).
- **Am I being double-charged or replayed?** — duplicate `transaction` and reused `nonce` detection.

This is **not** another payment wrapper. It is the audit/tooling layer that the existing x402 repos do not cover.

## Why this is a real Kite x402 project

- The `SettlementRecord` data model mirrors the Kite facilitator's `POST /settle` response field-for-field (`success`, `errorReason`, `errorMessage`, `payer`, `transaction`, `network`, `amount`, with camelCase aliases).
- `decode` understands the real x402 `PAYMENT-RESPONSE` header (base64 of JSON).
- `network` is parsed and validated as a CAIP-2 identifier (e.g. `eip155:2424`).
- `amount` is treated as an on-chain atomic unit (`u128`), never a float.

See [docs/DESIGN.md](docs/DESIGN.md) for the five-reference-repo comparison and the design rationale.

## Install

```bash
git clone https://github.com/qiaopengjun5162/kite-x402-reconciler.git
cd kite-x402-reconciler
cargo build --release
# binary: target/release/kite-x402-reconciler
```

Requires Rust 1.88+ (edition 2021).

## Quick start

```bash
# 1. Generate a sample ledger (includes a deliberate duplicate transaction).
kite-x402-reconciler sample --format json > ledger.json

# 2. Validate it — add --fail-on error to turn findings into a non-zero exit.
kite-x402-reconciler validate --input ledger.json --fail-on error

# 3. Aggregate totals by network / payer / day.
kite-x402-reconciler summary --input ledger.json

# 4. Find duplicate transactions and replayed nonces.
kite-x402-reconciler duplicates --input ledger.json

# 5. Write a full JSON report (and still exit 3 if the ledger is dirty).
kite-x402-reconciler report --input ledger.json --output report.json --format json --fail-on error

# 6. Decode a PAYMENT-RESPONSE header from a real x402 response.
kite-x402-reconciler decode 'eyJzdWNjZXNzIjp0cnVlLCJ0cmFuc2FjdGlvbiI6IjB4YTFiMmMzZDRhMWIyYzNkNGExYjJjM2Q0YTFiMmMzZDRhMWIyYzNkNGExYjJjM2Q0YTFiMmMzZDRhMWIyYzNkNCIsIm5ldHdvcmsiOiJlaXAxNTU6MjQyNCIsImFtb3VudCI6IjE1MDAwMDAiLCJwYXllciI6IjB4OWY4ZTdkNmM1YjRhMzkyODE3MDY5ZjhlN2Q2YzViNGEzOTI4MTcwNiJ9'
```

Input can be a JSON array, JSONL (one object per line), or a single object. Use `--input -` (or omit it) to read from stdin, so it pipes naturally:

```bash
cat ledger.jsonl | kite-x402-reconciler summary --format json
```

A JSON object that repeats a key is a load error (exit `1`) rather than
last-one-wins: a second `success` key cannot silently turn a failed settlement
into a successful one.

## Commands

| Command | What it does |
|---|---|
| `ingest` | Read and normalize records, re-emit as JSON/CSV/text |
| `validate` | Report structural + semantic issues |
| `summary` | Aggregate by network / payer / day (exact `u128`); days are UTC calendar dates |
| `duplicates` | Duplicate transactions + replayed nonces |
| `reconcile` | Compare a local ledger against the facilitator's, matched on transaction hash + CAIP-2 network |
| `report` | Summary + issues to a file (or stdout) |
| `decode` | Decode a base64 `PAYMENT-RESPONSE` header |
| `sample` | Print a sample ledger for demos/tests |
| `policy` | `show` a policy's canonical form + digest, `check` one (optionally against a ledger) |
| `serve` | *(needs `--features web`)* Local browser UI to drag in ledgers and click into findings |

Every command accepts `--format text|json|csv|html` (defaults vary by command).
The `html` format writes one self-contained document — inlined CSS, no
JavaScript, no external resources — that you can double-click to read. Use it
to hand a human a view of the audit results:

```bash
kite-x402-reconciler report --input ledger.json --output report.html --format html
```

`validate`, `duplicates`, `reconcile` and `report` also accept
`--policy <file>` and `--fail-on none|error|warning`. Without a policy the
threshold defaults to `none`; with one it defaults to the policy's
`gate.fail_on`, and an explicit flag can only make it stricter
(see [Policy as code](#policy-as-code)).

### Browser view (optional)

For a point-and-click view — drag in a ledger, click into each discrepancy,
download the report — build with the `web` feature:

```bash
cargo run --release --features web -- serve
# open the http://127.0.0.1:<port> address it prints
```

It binds loopback only, has no authentication, and makes no outbound requests.
The default build is unchanged: six dependencies, one binary, no server.

## Two-ledger reconciliation

`summary` and `duplicates` audit **one** ledger — they answer "is this ledger
self-consistent". They cannot answer "does it agree with what the facilitator
actually settled", and that is the question that costs money. `reconcile` takes
two ledgers and pairs them on the settlement transaction hash:

```bash
kite-x402-reconciler reconcile \
  --local /var/lib/x402/our-records.jsonl \
  --facilitator /var/lib/x402/facilitator-export.jsonl \
  --fail-on error
```

Four kinds of finding come out, and each has a different operational meaning:

| Finding | What it means | Why it is an error |
|---|---|---|
| `only_local` | Your service recorded a settlement the facilitator has no record of | You are billing/delivering against revenue that does not exist |
| `only_facilitator` | The facilitator settled something your service never recorded | The buyer paid for a request you may not have served, and a retry charges them twice |
| `amount_mismatch` | Both sides saw the same transaction but disagree on the amount | Your accounting and the chain disagree |
| `network_mismatch` | The same hash is recorded against a different CAIP-2 chain | The payment landed on another chain; billing and delivery driven off your ledger point at the wrong network |

Matching details worth knowing before you trust the output:

- Hashes are compared after trimming whitespace and lowercasing, because hex
  reaches the tool from hand-edited exports and mixed-case logs. The CAIP-2
  network must agree too — the same hash on another chain is not the same
  payment. Network strings are trimmed but **not** case-folded, because CAIP-2
  references may be case-sensitive. A network mismatch is reported instead of
  an amount mismatch when both differ: there is no single settlement whose
  amount could be right.
- **Failed settlements are excluded** from matching and reported as
  `skipped_failed`. A failed `SettleResponse` has no on-chain transaction, so
  pairing it against the other side's silence would report every failure as two
  discrepancies. This is the single most important rule: a naive diff of a
  production ledger is mostly failures. `validate` follows the same rule: a
  failed record is not required to carry a transaction hash, is not counted as
  a duplicate settlement, and retrying its nonce after the failure is not a
  replay.
- A **successful** record with an empty transaction hash is different — it
  claims a settlement that cannot be identified. That is a warning
  (`skipped_unidentified`), not a silent skip, and it is the only thing
  `--fail-on warning` catches that `--fail-on error` does not.
- Duplicate transactions pair in input order; the surplus copy on the longer
  side becomes a one-sided finding instead of disappearing.


## Exit codes

The tool is meant to run unattended, so the status codes are a contract:

| Code | Meaning |
|---|---|
| `0` | Ran, and the ledger met the requested threshold |
| `1` | Runtime failure (unreadable input, malformed ledger, write error) |
| `2` | Usage error (unknown flag or bad value) |
| `3` | Gate failed: findings at or above `--fail-on`, or (`policy diff`) a change that loosens the audit |

`report` writes the artifact **before** applying the gate, so a failing run
still leaves a report on disk:

```bash
# Cron/CI: always produce the report, alert only on a dirty ledger.
kite-x402-reconciler report --input /var/lib/x402/today.jsonl \
  --output /var/lib/x402/reports/today.json --fail-on error
case $? in
  0) echo "clean" ;;
  3) echo "ledger needs review" ; exit 1 ;;
  *) echo "reconciler broke" ; exit 1 ;;
esac
```

`validate --strict` is the deprecated spelling of `--fail-on error`. It can only
tighten the threshold, never relax it.

## Policy as code

"Clean" is not a property of a ledger on its own. Which chains are in scope, how
serious each finding is, and what may pass an unattended run are *your* rules,
and they change for reasons the validator knows nothing about: a new chain goes
live, an auditor decides a short/mock hash is acceptable in staging and fatal in
production.

Carrying those rules in a `--fail-on` flag on every invocation means the same
ledger can be judged two ways — a CI step and a cron job disagree — with nothing
in the repository recording which rule was actually in force. So the rules are a
file:

```json
{
  "version": 1,
  "networks": ["eip155:2424"],
  "rules": { "invalid-transaction": "error" },
  "gate": { "fail_on": "error" }
}
```

| Key | Meaning |
|---|---|
| `version` | Schema version this build understands (currently `1`). |
| `networks` | CAIP-2 allowlist. A settlement on another chain becomes `network-not-allowed` (an error). Empty means "any network of valid shape", which is what runs without a policy. |
| `rules` | Per-code severity: `error`, `warning` or `off`, keyed by the codes the report prints (see [Usage](docs/USAGE.md#validation-codes)). |
| `gate.fail_on` | Default threshold for `validate`, `duplicates`, `report` and `reconcile`. |

```bash
kite-x402-reconciler validate --policy policy.example.json --input ledger.json
kite-x402-reconciler report   --policy policy.example.json --input ledger.json --output report.json
```

Four rules make it an artifact rather than a config blob:

- **One source of truth, one direction.** The file is the reviewed decision.
  `--fail-on` may *tighten* it, and a flag that would relax it is refused with
  exit `2`. Nothing ever writes the file back: there is no `--save-policy`, no
  admin endpoint, no second copy in a database. The revision itself can be
  pinned with `--expect-digest`, so a policy edited between review and
  execution cannot judge anything until someone re-reviews it.
- **Content-addressed.** `policy show` prints the canonical form — defaults
  filled in, key order fixed — plus a `sha256:` digest of exactly those bytes,
  reproducible outside this tool:

  ```bash
  kite-x402-reconciler policy show policy.example.json | tail -n +2 | shasum -a 256
  ```

  Re-indenting the file or reordering its keys does not change the identity;
  changing a rule does. Every report records the digest it was judged under
  (`validation.policy`), which is what makes an audit reproducible months
  later.
- **Typos are fatal.** An unknown issue code, an unknown key, a rule code stated
  twice in `rules`, a malformed or duplicated network entry, or a `fail_on`
  value that is not a CLI word is a load error. A rule that looks enforced and
  silently never fires is the failure mode this exists to prevent.
- **Static load, separate pre-flight.** Loading reads exactly one document and
  checks it against facts compiled into the binary — never the clock, the
  network, or another file — so a policy that loads in CI also loads on a
  running instance. The cross-artifact question ("what would this policy do to
  today's ledger?") is a separate, opt-in command:

```bash
kite-x402-reconciler policy show  policy.example.json   # canonical form + digest
kite-x402-reconciler policy check policy.example.json   # load check: exit 1 if invalid

# Preview before committing: findings before/after, how many a rule silences,
# and exit 3 if today's ledger would fail the policy's own gate.
kite-x402-reconciler policy check policy.example.json --input ledger.json
```

A working example lives in [`policy.example.json`](policy.example.json).
The decision and its boundaries are recorded in
[RFC 0003](specs/rfcs/0003-policy-as-code.md).

### Reviewing a change

A policy is code, so it changes in pull requests — and the question a reviewer
has to answer ("does this make the audit catch more, or less?") is not one a
text diff answers well:

- a rule that restates the built-in severity looks like a change and is not,
  while *deleting* a rule looks like a no-op and silently reverts to it;
- `networks` is an allowlist, so **adding** a network widens what passes
  unremarked, and an empty list means "every network", not "none";
- re-indenting, reordering the list and renaming the file are all invisible to
  the meaning and all visible in a diff.

`policy diff` computes the change from the two documents' meaning, prints it,
and exits `3` when it loosens the audit:

```console
$ kite-x402-reconciler policy diff policy.example.json proposal.json
changeset sha256:044db5111c939fa0…
from      sha256:e69a862545ee8b30…  (policy.example.json)
to        sha256:71f58cccd3993db1…  (proposal.json)
verdict   mixed  (5 change(s), 4 loosening)

  networks  + eip155:1  (looser)
  rule      duplicate-nonce         error (built-in) -> off  (looser)
  rule      invalid-payer           warning (built-in) -> error  (tighter)
  rule      invalid-transaction     error -> warning  (looser)
  gate      fail-on error   -> none  (looser)
```

The asymmetry is the point: **automation may tighten an audit without asking,
it may never loosen one.** A CI step can therefore do this and leave the
loosening to a human:

```bash
git show origin/main:policy.json > /tmp/policy.base.json
kite-x402-reconciler policy diff /tmp/policy.base.json policy.json   # exit 3 = needs review
```

The `changeset` id hashes the *change*, not the artifacts: the same delta
reached from a reformatted file has the same id, so re-running a pipeline does
not mint a second approval request competing with the first. Pinning the
artifact itself is the other half of the question, and it is a separate flag —
`--expect-digest` on `validate`, `duplicates`, `report` and `reconcile` refuses
to run (exit `2`) unless the policy is the exact revision that was reviewed:

```bash
kite-x402-reconciler validate --policy policy.json \
  --expect-digest sha256:e69a862545ee8b30… --input ledger.json
```

A changeset says *this loosening was approved*; the digest says *and it was
applied to this file*. Neither substitutes for the other.

## Configuration

No environment variables are required — the tool is fully offline and every
command takes its input via `--input` (file or stdin). A [`.env.example`](.env.example)
is included for wrapper scripts and documents the optional hints
(`KITE_NETWORK`, `KITE_TOKEN_DECIMALS`, `KITE_RECONCILER_INPUT/OUTPUT`).
Durable rules belong in a policy file, not in the environment: an env var is
invisible to code review and travels with whoever happened to export it.

## Known limitations

- The tool is **offline only**: it reconciles records you provide. It does not
  call a Kite facilitator RPC or fetch on-chain state itself. `reconcile` closes
  the gap between *your* records and *the facilitator's* records, but you still
  supply both exports.
- `network` validation checks the CAIP-2 **shape** (`namespace:reference`), not
  a chain-id allowlist. A syntactically valid but non-existent chain id will
  pass the check by design (so new Kite networks work without code changes).
- `by_day` grouping converts each RFC 3339 timestamp to **UTC** first, then
  takes the calendar date. A settlement at `23:30-05:00` counts as the next
  UTC day; all payers are judged against the same clock. Without a timestamp,
  the record falls into `(unknown)`.
- Cross-record replay detection is scoped to the **current input batch**.
  Detecting nonces reused across days requires concatenating those ledgers
  into one input. The `(payer, nonce)` key is canonicalized before comparing:
  padding is ignored, a hex nonce is case-insensitive (it is the EIP-3009
  `bytes32` value), an opaque nonce keeps its case, and a blank nonce is
  treated as absent rather than as one nonce every record shares. A replay that
  only differs in spelling is still a replay.
- Amounts are summed in **atomic units** as `u128`. Values above `u128::MAX`
  are rejected at parse time. Human-readable decimals are a display concern
  (`format_atomic`); the CLI prints atomic units and does not assume a token's
  decimals.
- Some bookkeeping fields (`resource`, `timestamp`, `nonce`) are optional and
  are not part of the facilitator's `SettleResponse`. When absent, day
  grouping falls back to `(unknown)` and nonce replay detection is skipped.
- `validate` flags a successful settlement's hash that isn't `0x` + 64 hex as a
  **warning**, not an error, to stay compatible with test/mock facilitators that
  use short ids. A failed record's hash is not a settlement hash and is not
  judged.

## Docs

- [Design & five-repo comparison](docs/DESIGN.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Usage](docs/USAGE.md)
- [Testing & deployment](docs/TESTING.md)
- [Engineering rules](AGENTS.md) · [Specs & RFCs](specs/README.md)
- [Changelog](CHANGELOG.md)

## Quality

One command runs everything CI runs — formatting, clippy, tests (including the
optional `web` feature), MSRV 1.88 (default and `web`), the dependency audit and
the spell check:

```bash
make check
```

Individual gates are available as `make fmt`, `make clippy`, `make test`,
`make msrv`, `make deny`, `make typos`. `make cov` writes a coverage report and
`make changes` generates release notes from conventional commits. The gates
are defined in the [Makefile](Makefile), the dependency policy in
[deny.toml](deny.toml), and the engineering rules in [AGENTS.md](AGENTS.md) and
[specs/](specs/).

Coverage says a line ran; it does not say an assertion depended on it. Mutation
testing answers the second question by breaking the source on purpose and
requiring the tests to notice:

```bash
make mutants        # whole crate, ~4 min on 8 cores
make mutants-diff   # only the lines this branch changed (the PR gate)
```

Both pass `--all-features`; without it every mutant in the optional `web`
module would be reported as survived simply because the module is not compiled.
A survivor is triaged as a test gap, an equivalent mutant, or a defect — the
policy and the current accepted list are in
[RFC 0002](specs/rfcs/0002-mutation-tested-quality.md).

`tests/panic_safety.rs` feeds pseudo-random bytes and adversarial-but-parseable
ledgers through every public entry point: parsing must return `Err` rather than
panic, and `reconcile` must stay consistent under that input — swapping the two
sides mirrors the findings, and every identifiable record lands in exactly one
bucket. For a longer run, raise the sample count:

```bash
PANIC_SAFETY_ITERATIONS=300000 cargo test --release --test panic_safety
```

## License

Apache-2.0. See [LICENSE](LICENSE).
