# Usage

All commands read settlement records from `--input <FILE>` (or stdin when
omitted / set to `-`). Records may be a JSON array, JSONL, or a single object.

## Common workflow

```bash
# Generate a sample ledger to play with.
kite-x402-reconciler sample > ledger.json

# Inspect / normalize.
kite-x402-reconciler ingest --input ledger.json --format csv

# Check validity (CI-friendly: --fail-on error exits 3 on any error).
kite-x402-reconciler validate --input ledger.json --format text --fail-on error

# Same, but judged by the rules committed in a policy file (chains in scope,
# per-code severity, and the default gate).
kite-x402-reconciler validate --input ledger.json --policy policy.example.json

# Money view.
kite-x402-reconciler summary --input ledger.json --format json

# Security view.
kite-x402-reconciler duplicates --input ledger.json

# Two-ledger view: does our ledger agree with the facilitator's?
kite-x402-reconciler reconcile --local ledger.json --facilitator facilitator-export.jsonl

# Everything to one file.
kite-x402-reconciler report --input ledger.json --output report.json

# Human-readable view: one self-contained HTML file you can double-click.
kite-x402-reconciler report --input ledger.json --output report.html --format html
```

### Output formats

`--format` accepts `text`, `json`, `csv` and `html` (defaults vary by command).
`html` produces a single standalone HTML5 document with inlined CSS — no
JavaScript, no external stylesheets, no network calls — so it opens offline by
double-clicking. `report --format html` shows overview cards, per-network /
payer / day tables and a color-coded findings table; `reconcile --format html`
shows the discrepancy tables. All ledger-sourced strings are HTML-escaped, so
a `<script>` in an error message is shown as text rather than executed. CSV
escapes fields per RFC 4180 and additionally prefixes a leading `' to any cell
that starts with `=`, `+`, `-` or `@` (ignoring leading whitespace): a payer or
network supplied by a counterpart is data, not a spreadsheet formula to run
when the export is opened. The original value remains in the cell after the
guard. Text views escape control characters (newlines, tabs and Unicode line
separators) in ledger-sourced strings, and in the policy-sourced network names
printed by `policy diff`, so an external `payer`, error message or network
entry cannot forge a `Records:`, `WARNING:` or verdict line or drive the
terminal. The `--fail-on` exit-code contract is unchanged: a dirty ledger still
exits `3`, and the HTML file is written before the gate is applied.

## Audit policy

`--policy <FILE>` replaces the built-in judgement with one committed JSON
document. It is available on `validate`, `duplicates`, `report` and
`reconcile`; see [README § Policy as code](../README.md#policy-as-code) for the
rationale and the schema. A policy file is UTF-8 JSON; a leading UTF-8 BOM is
ignored and never reaches the canonical form or its digest. A rule code that
appears twice in `rules` is a load error rather than last-one-wins, so a
duplicated key cannot silently override the rule a reviewer read first.

```bash
# Inspect what the tool would actually enforce: canonical form + sha256 digest.
kite-x402-reconciler policy show policy.example.json

# Validate the document alone (exit 1 on a bad artifact).
kite-x402-reconciler policy check policy.example.json

# Preview the policy against a ledger before committing it.
# Exit 3 when that ledger would fail the policy's own gate.
kite-x402-reconciler policy check policy.example.json --input ledger.json

# Review a proposed change: computed from the two documents' meaning, not from a
# text diff. Exit 3 when the change loosens the audit (needs a human).
kite-x402-reconciler policy diff policy.json proposal.json
```

What `policy diff` deliberately does *not* report as a change: re-indenting,
reordering keys, reordering the network list, renaming the file, or a rule that
restates the severity that already applied. What it does report, in the
direction a reviewer needs: `networks` additions as **looser** (the list is what
passes unremarked, and `[]` means every network), a deleted rule as the
built-in severity coming back, and `fail-on` moving down as looser. `verdict` is
`unchanged`, `tightens`, `weakens` or `mixed`.

A policy being introduced for the first time can be compared against
`{"version": 1}`, which is the document that overrides nothing — so "we closed
the network list" shows up as a tightening rather than as an unexplained new
file.

Contract details worth relying on in scripts:

- **The gate comes from the file.** With a policy, omitting `--fail-on` uses
  `gate.fail_on`. Passing a flag may tighten it; a flag that would relax it
  exits `2` with `policy requires --fail-on at least …` and does not run.
- **The revision can be pinned.** `--expect-digest <sha256:…>` (on the same four
  commands) checks the loaded policy against the digest a reviewer recorded. A
  mismatch is exit `2` with both digests printed — a stale approval, not a dirty
  ledger. `--expect-digest` without `--policy` is also exit `2`.
- **The artifact names its policy.** JSON reports carry
  `validation.policy = {digest, gate, source}`; text and HTML reports print the
  same three facts on a `policy` line. `reconcile --format json` carries it at
  `policy`. Every CSV row of `validate`, `report` and `reconcile` has three
  trailing columns — `policy_digest,policy_gate,policy_source` — appended after
  the original columns so existing readers keep working. When a judged ledger
  produces no finding rows (`validate` on a clean ledger, or a clean
  reconciliation), one row with empty finding fields carries the provenance; a
  CSV produced without `--policy` leaves all three cells empty.
- **Exit codes do not change.** A policy cannot turn a runtime failure into a
  gate failure: an unreadable or invalid policy is still `1`, and a dirty ledger
  under a strict policy is still `3`. `policy diff` reuses `3` for "this change
  loosens the audit", because that is the same thing a gate says: the run must
  not proceed without a human.
- **Nothing writes the file.** There is no command that saves a policy back, so
  the only way to change the rules is to edit the file and review the diff. Two
  runs of the same ledger under the same digest are comparable.

## Local web UI (optional)

A browser front-end is available behind the non-default `web` feature:

```bash
cargo run --release --features web -- serve
# prints: kite-x402-reconciler web UI: http://127.0.0.1:<port>
```

Open that address. Port `0` (the default) picks a free port; use
`serve --port 8787` to fix one. The page lets you drag in a JSON/JSONL ledger,
load a sample, click into each validation finding and discrepancy, and download
the full HTML report. The two-ledger tab does the same for `reconcile`.

The server binds loopback only and has **no authentication** — do not expose it
to a LAN or a public interface. It makes no outbound requests, and the page has
no external CSS/JS/fonts. POST bodies up to 64 MiB are accepted (axum's default
2 MiB limit rejected real exports that the CLI handles). Every analysis is
performed by the same library functions the CLI calls; the browser is only a
shell. Because a browser parses
every JSON number as a double, `/api/report` also includes an `amounts` object
of exact decimal strings (`total`, `by_network`, `by_payer`, `by_day`) for the
page to display; `summary` still carries the raw `u128` totals unchanged. A
normal build (no `--features web`) remains a six-dependency, single-binary CLI.

## Feeding real x402 data

If your service logs the facilitator's `SettleResponse` JSON, point `--input`
at it directly. If you captured the `PAYMENT-RESPONSE` header, decode it:

```bash
kite-x402-reconciler decode '<base64 header>' --format json
```

You can also wrap headers in a JSON file and ingest them in bulk:

```json
[{"paymentResponse": "<base64 header 1>"}, {"paymentResponse": "<base64 header 2>"}]
```

```bash
kite-x402-reconciler ingest --input headers.json
```

A JSON object with a repeated key — two `amount` fields in one record — is a
load error (exit `1`), not a last-one-wins guess. That applies to ledger files,
JSON Lines lines and decoded header payloads alike, so a failed settlement
cannot be silently flipped to `success: true` by a second `success` key. A
leading UTF-8 BOM is stripped from ledger files, every JSON Lines line,
`PAYMENT-RESPONSE` header text and its decoded payloads, and web POST request
bodies alike, so Windows/Excel and PowerShell exports ingest like any other
file.

## Record fields

| Field | Required | Meaning |
|---|---|---|
| `success` | yes | Settlement succeeded |
| `transaction` | yes | Transaction hash (`0x` + 64 hex) |
| `network` | yes | CAIP-2 network, e.g. `eip155:2424` |
| `amount` | no | Amount in atomic units (decimal string) |
| `payer` | no | Payer address (`0x` + 40 hex) |
| `errorReason` / `errorMessage` | no | Required in spirit when `success=false` |
| `resource` / `timestamp` / `nonce` | no | Bookkeeping for audit / replay detection |

Replay detection compares `(payer, nonce)` after canonicalizing both: surrounding
whitespace is not part of either value, a hex nonce (`0x` + hex digits) is
case-insensitive like every other hex identifier, and an opaque nonce keeps its
case. A blank nonce counts as absent, not as a nonce shared by every record.
Only successful settlements are compared: a failed attempt did not settle, so
retrying the same authorization after a failure is normal operation rather than
a replay.

A transaction hash follows the same rule: a hex spelling (`0x` + hex digits) is
trimmed and case-insensitive for both duplicate detection and reconciliation,
while an opaque or malformed spelling keeps its case, so `Pending` and
`pending` are two unidentified records rather than one settlement. A failed
record is not a settlement: it is not required to carry a hash, its placeholder
is not judged as one, and it does not count towards a duplicate transaction.

## Validation codes

| Code | Severity | Meaning |
|---|---|---|
| `failure-without-reason` | error | `success=false` with no error info |
| `invalid-network` | error | Not a CAIP-2 `namespace:reference` |
| `invalid-amount` | error | Amount is not a non-negative integer |
| `duplicate-transaction` | error | Same `transaction` appears twice among successful settlements; a hex hash is trimmed and case-insensitive, an opaque spelling keeps its case |
| `duplicate-nonce` | error | Same `(payer, nonce)` appears twice among successful settlements; both sides are trimmed, and a hex nonce is case-insensitive |
| `missing-transaction` | error | A successful settlement has an empty transaction hash |
| `success-with-reason` | warning | `success=true` but an error reason is set |
| `invalid-transaction` | warning | A successful settlement's hash is not `0x` + 64 hex |
| `zero-amount` | warning | Successful settlement with amount 0 |
| `invalid-payer` | warning | Payer is not `0x` + 40 hex |
| `invalid-timestamp` | warning | Timestamp is not RFC 3339 [^ts] |
| `network-not-allowed` | error | Network is outside the policy's `networks` allowlist (only a policy emits this) |

[^ts]: A timestamp is accepted when it has a full date, a time with seconds, and
a `Z` or `±HH:MM` offset; a single space may stand in for `T`. Offsets without a
colon (`+0800`), an offset hour of 24, the basic format (`20261201T000000Z`) and
a missing seconds field are rejected, as are impossible dates. Second `60` is
accepted only for a leap second — the instant must land on `23:59:59` UTC after
the offset is applied (`23:59:60Z`, or `18:59:60-05:00`) — and is bucketed
with `:59`.

Every code above can be retuned by a policy's `rules` map (`error`, `warning` or
`off`). The severity column is the built-in default, i.e. what a run without a
policy reports.

## Library usage

```rust
use kite_x402_reconciler::ingest::parse_records;
use kite_x402_reconciler::reconcile::summarize;
use kite_x402_reconciler::validate::validate_all;

let records = parse_records(&std::fs::read_to_string("ledger.json")?)?;
let report = validate_all(&records);
assert!(report.is_ok());
let summary = summarize(&records);
println!("settled atomic units: {}", summary.total.amount_atomic);
# Ok::<(), Box<dyn std::error::Error>>(())
```
