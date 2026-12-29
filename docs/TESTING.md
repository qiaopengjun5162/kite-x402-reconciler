# Testing & Deployment

## Test commands

```bash
# All tests (unit + integration + doc tests)
cargo test

# With the checked-in lockfile, fully offline after first fetch
cargo test --locked --offline

# Only the CLI end-to-end integration tests
cargo test --test cli

# Static checks required by the project's quality gate
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings

# Everything CI runs, in one command (fmt / clippy / test / MSRV / deny / typos)
make check
```

`make check` is the single entry point. Its targets mirror CI exactly:
`fmt`, `clippy`, `test` (with `--all-features`), `msrv` (1.88, default and
`web`), `deny` (cargo-deny: advisories / licenses / duplicate versions /
sources) and `typos`. CI runs the same checks in two jobs (`quality` and
`supply-chain`), so a gate that passes locally cannot be skipped in a PR.
`make cov` writes `coverage/lcov.info`; `make changes` generates release notes
from conventional commits via git-cliff without rewriting `CHANGELOG.md`.

## Mutation testing

`make mutants` runs the whole crate; `make mutants-diff` mutates only the lines
this branch changed (diff against `origin/master`, override with
`MUTANTS_BASE=...`). CI runs the diff-scoped form on PRs and the full form
weekly.

Both always pass `--all-features`. This is not cosmetic: without it every mutant
in the optional `web` module is reported as *survived* because the module is not
compiled, which looks like a test gap that does not exist (43 phantom survivors
on the first run of this project).

Rules for acting on a survivor:

| Survivor | Action |
|---|---|
| A guard no test exercises | Add the positive counterexample. Most gaps are this. |
| A display branch with identical output for all inputs | Argue it as equivalent in RFC 0002; do not add a test that only restates the implementation. |
| A real defect | Fix it, and keep the killing test. |

The recurring lesson: **a test that only asserts the absence of a finding is
satisfied by a function that never finds anything.** `is_hex_string` could be
replaced by `true` — accepting any address or transaction hash — while every
test stayed green, because the only tests for that path asserted that a
well-formed value was *not* flagged.

## Coverage scenarios

| Layer | What is covered |
|---|---|
| `model` (unit) | CAIP-2 valid/invalid forms, namespace/reference split, facilitator camelCase aliases, record round-trip, `u128` amount parse (missing/invalid) |
| `ingest` (unit) | JSON array / single object / JSONL, blank lines, empty input, malformed input, repeated record key rejected in arrays/pretty objects/JSONL/decoded headers (exit `1`), UTF-8 BOM in files, every JSONL line, header text and decoded headers, base64 `PAYMENT-RESPONSE`, `paymentResponse` envelope, file input |
| `validate` (unit) | success/reason consistency, network, amount, tx hash, payer, timestamp, duplicate transaction, replayed nonce (same vs different payer), failed settlements excluded from settlement-hash and duplicate checks (a failure needs no hash, two failures sharing a placeholder are not a duplicate, a retry after failure is not a replay), empty batch, one spelling per severity across JSON/CSV/HTML, the codes `duplicates` filters on are registry entries |
| `time` (unit) | the accepted and rejected timestamp grammars as two pinned tables (25 / 42 inputs, with the UTC day each accepted input must produce), epoch origin, `civil_from_days` ↔ `days_from_civil` round trip over a full 400-year Gregorian cycle, strictly increasing day indices, negative day indices through the public parser, fractional seconds never moving the day |
| `reconcile` (unit) | totals and group-by, failed/invalid amounts excluded, `format_atomic` exactness and boundaries, one ordered list of breakdowns (pointer identity, so an entry cannot point at the wrong map) |
| `report` (unit) | RFC 4180 CSV escaping and formula guard, text control-character escaping (a forged `payer` cannot inject a `Records:`/`WARNING:` line into summary/validation/record/diff text), rectangular CSV (commas inside quotes counted correctly), policy provenance on every CSV row and in HTML, zero-finding carrier rows, format parsing, validation/summary/record rendering in text/JSON/CSV, every breakdown rendered by every format (empty ones labelled rather than omitted) |
| `web` (unit, `--features web`) | every path the embedded page calls serves what it expects, JSON payload equals the library result, hostile ledger fields escaped in the HTML endpoint, malformed body is a `400` not a `500`, page is self-contained (no external `src`/`href`, no `innerHTML`), page field references resolve against the payload and are never called as methods (both summary/validation roots and the four finding-table item fields), `null` amount cells rendered as missing rather than the word `null`, exact decimal strings for `u128` totals in `amounts` (`total` plus all three group maps) so browser JS never rounds a displayed amount, a leading UTF-8 BOM on all four POST endpoints produces the same status and body as a plain request, a 2+ MiB ledger succeeds instead of hitting axum's default 413 |
| `policy` (unit) | defaults and canonical form, digest formatting-insensitivity vs meaning-sensitivity plus one pinned vector, unknown code/key/version/network rejection, duplicate rule key rejection, `off` suppression and counter recomputation, promote/demote, allowlist findings (and no double-report on a malformed network), stable ordering, provenance, preview counts, a multiline source path cannot forge a `policy sha256:` header line |
| `changeset` (unit) | effective-rule comparison (restating the built-in severity is no change, deleting a rule is), allowlist direction in all four shapes (`any -> list`, `list -> any`, widen, narrow, swap), gate direction, verdict/count invariants, a change identity that survives reformatting, reordering and renaming, a multiline path cannot forge a `verdict` line, control characters in allowlisted networks are escaped in the text scope line |
| `src/main.rs` (bin unit) | stdout write and flush error classification: `BrokenPipe` is a clean exit, other write errors and buffered flush failures are runtime errors (`1`); stderr diagnostics share that classification through `errors::write_stream` / `emit_stderr` (one newline-terminated line per diagnostic), which the web shell also uses for its startup line |
| `tests/cli.rs` (integration) | `--help`, `sample` JSON, `validate --strict` / `--fail-on` exit-code contract (`0`/`1`/`2`/`3`), report-still-written on a failing gate, closed stdout/stderr pipes keep the exit contract (`0`/`3`/`1`, never panic `101`), diagnostics stay complete newline-terminated lines, the local web UI survives a closed diagnostic pipe and prints a complete startup line, `summary` via stdin, duplicate nonce detection, header decode (including a BOM in the header text and in the payload), JSONL with a BOM on every line, CSV pipeline, repeated record field → `1`, text report newline-injection guard, full report |
| `tests/policy.rs` (integration) | `policy show` text/JSON and digest stability, bad artifact → `1`, duplicated rule key → `1`, loosening flag → `2`, `off` clearing the gate, allowlist turning a clean ledger dirty, policy gate applying with no flag, digest in JSON *and* HTML reports, `reconcile` provenance, preview "silenced" count and `3`, shipped example loads, `policy diff` (no-op → `0`, tightening → `0`, loosening → `3`, JSON shape, same id across file names), `--expect-digest` (stale → `2` and reformatted → `0`) enforced on all four judging commands, and settled before the input is read (a stale pin exits `2` even when the ledger is unreadable) |

## Build & deploy

This is a standalone CLI with no runtime service. To deploy:

```bash
cargo build --release --locked
# Copy the single binary to the target host:
cp target/release/kite-x402-reconciler /usr/local/bin/
kite-x402-reconciler --version
```

CI (`.github/workflows/ci.yml`) runs fmt, clippy (`-D warnings`), tests and a
release build on every push/PR to `main`/`master`.

## Troubleshooting

| Symptom | Cause / fix |
|---|---|
| `--strict` / `--fail-on` exits `3` with no visible issue on stdout | That is the gate code, not a crash. Issues are printed to stdout (above the shell prompt) and, for `report`, also stored in the artifact. `1` means the tool itself failed. |
| `--fail-on bogus` exits `2` | `2` is the argument-parser code; use `none`, `error` or `warning`. |
| `invalid-amount` on a value like `1.5` | `amount` must be an integer in atomic units (string), e.g. `1500000` for 1.5 tokens at 6 decimals. |
| `invalid-network` on `eip155:2424` | Not expected — that is valid. Ensure there is no whitespace or a third `:`. |
| `decode` says "invalid base64" | The header must be raw base64 of a JSON object, without the `PAYMENT-RESPONSE:` label; trim quotes. |
| `cargo test --locked` fails "cannot create lock file" | The lock file is checked in; if missing, run `cargo test --offline` once to generate `Cargo.lock`. |
| `git push` times out on port 443 | Use the local proxy: `git -c http.proxy=http://127.0.0.1:7890 -c https.proxy=http://127.0.0.1:7890 push`. |
| No `tests/` discovered | Ensure you run from the crate root (`kite-x402-reconciler/`), not the parent `Rust/` dir. |
