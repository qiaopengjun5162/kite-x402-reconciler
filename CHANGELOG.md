# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- **Reviewable policy changesets** (`policy diff`, `--expect-digest`). A policy
  change is now compared by meaning rather than by text: `policy diff old.json
  new.json` reports each moved rule, network and gate with a direction, and
  exits `3` when anything loosens the audit — automation may tighten an audit
  without asking, never loosen one. The comparison uses *effective* rules, so
  restating the built-in severity is not a change and deleting a rule is; it
  reads `networks` as the allowlist it is, so adding a chain is reported as
  looser and `[]` as "any network". The printed `changeset` id hashes the change
  alone, so a reformatted or renamed file yields the same id instead of a second
  approval request. Separately, `--expect-digest sha256:…` on `validate`,
  `duplicates`, `report` and `reconcile` refuses to run (exit `2`, both digests
  printed) unless the policy is the exact revision a reviewer recorded. Also
  makes `validate::KNOWN_CODES` carry each code's built-in severity, so the two
  can no longer drift. Recorded in RFC 0004.

- **Audit policy as a versioned artifact** (`--policy`, `policy show`,
  `policy check`). Which chains are in scope, how serious each finding is, and
  what counts as clean for an unattended run are now one committed JSON document
  instead of a flag typed at each call site. `networks` is a CAIP-2 allowlist
  (a settlement elsewhere becomes `network-not-allowed`), `rules` retunes any
  issue code to `error` / `warning` / `off`, and `gate.fail_on` supplies the
  default threshold. `--fail-on` may tighten that threshold; a flag that would
  relax it exits `2` and does not run. The policy is content-addressed:
  `policy show` prints its canonical form plus a `sha256:` digest, and every
  report format records the digest it was judged under, so an audit can be
  reproduced. Loading is deliberately static (one document, compile-time
  facts only); the cross-artifact preview lives in `policy check --input`, which
  reports how many findings a rule silences and exits `3` when a ledger fails
  the policy's own gate. Unknown codes and keys are load errors rather than
  silently ignored rules. Adds `sha2` (seventh direct dependency) and records
  the decision in RFC 0003.

- Mutation testing as a quality gate (`make mutants`, `make mutants-diff`,
  `cargo-mutants` in CI on PRs and weekly). Mutation testing deliberately breaks
  the source and requires the test set to notice, which is the only mechanical
  answer to "would any test fail if this line were wrong?". It immediately found
  real gaps that a green suite and 100% line coverage had hidden: the address and
  transaction-hash shape checks could be replaced by `true` without a single test
  failing, the ledger record counts were never asserted, the HTML severity
  classes could be inverted, and most of the `web` router (including the 400
  mapping for a malformed body) was never exercised end to end. All gaps were
  closed with assertions; no production code changed. Recorded as RFC 0002.

- Engineering gates, inspired by Tyr Chen's `rust-lib-template`: a `Makefile`
  with one `make check` entry point for every check CI runs (fmt, clippy,
  tests including the `web` feature, MSRV 1.88 for both feature sets,
  cargo-deny and typos); `deny.toml` for machine-verifiable supply-chain policy
  (advisories, SPDX allowlist, duplicate versions, source allowlist);
  `_typos.toml`; a `cliff.toml` that generates release notes from conventional
  commits via `make changes` without rewriting the hand-curated CHANGELOG;
  `AGENTS.md` engineering discipline and `specs/` with RFC 0001 recording the
  decision. CI gains a `supply-chain` job and tests the `web` feature. This
  adds no runtime dependency of its own, changes no public API and leaves the
  default build untouched.

- `report` (and every other rendering command) accepts `--format html`, which
  writes one self-contained HTML5 document: inlined CSS, no JavaScript and no
  external resources, so the report can be opened by double-clicking it with
  no network access. Full reports show overview cards, per-network/payer/day
  tables and a color-coded findings table; `reconcile --format html` shows the
  discrepancy tables. This is the first "human view" of the audit results —
  text/JSON/CSV remain unchanged for machines. All dynamic fields (payer,
  error messages, transaction hashes, grouping keys) are HTML-escaped before
  rendering: a `<script>` in a ledger is displayed as text, never executed.
  Adding `html` to the `Format` enum is a semver-minor API change for callers
  that match on it exhaustively; the CLI handles it transparently.

- Optional `web` feature and `serve` command: a local, browser-based view that
  lets you drag in a ledger, click into every discrepancy, and download the
  same HTML report. The server binds `127.0.0.1` only, has no authentication
  and makes no outbound calls; the page is embedded at compile time with no
  external CSS/JS/fonts. Every endpoint runs the same library functions as the
  CLI — no validation or money logic is duplicated — and browser-side values
  are rendered with `textContent` rather than `innerHTML`. The feature is off
  by default: a normal build still has seven dependencies and one binary, and
  the default `cargo test` builds nothing web-related.

- No behavior change: added a panic-safety and consistency test over
  pseudo-random ledgers. It asserts that adversarial bytes become decode errors
  rather than panics (a cron job should see exit `1`, not `101`), that swapping
  the two sides of `reconcile` only mirrors the one-sided findings, and that
  every identifiable record on a side lands in exactly one bucket
  (`matched` / amount mismatch / network mismatch / one-sided). 300k seeded
  iterations pass; the CI default is a 2k smoke run, and
  `PANIC_SAFETY_ITERATIONS` raises it.

### Changed

- **One spelling per level, one list of breakdowns, one exit-status type.**
  Three facts that were written down twice, each with a way to drift apart. A
  finding's level was spelled by `#[serde(rename_all)]` for JSON and by a
  `match` in every other renderer; it is now `Severity::as_str` (and `label`
  for the human table), with `Serialize` implemented through it, so the CSV
  column and the HTML tag cannot disagree with the JSON of the same run. The
  three summary breakdowns were enumerated separately in each of the four
  renderings; they are now `Summary::groups()`, which every format iterates.
  And each judging command mapped its own refusals to exit `2` by hand; the
  distinction between "this invocation was refused" and "this ledger could not
  be read" is now a `Failure` type turned into a status in exactly one place.
  One ordering change follows from that: `--expect-digest` is settled before
  the ledger is read, so a stale pin exits `2` even when the input is also
  unreadable, instead of reporting the input error and hiding the unapproved
  policy behind it.

- `--fail-on` no longer defaults to `none` unconditionally: when a policy is
  supplied it defaults to that policy's `gate.fail_on`, and an explicit flag may
  only raise it. A caller that passed both a policy and a weaker flag now exits
  `2` instead of quietly overriding the reviewed threshold. Without a policy the
  behaviour is unchanged. `ValidationReport` and `LedgerDiff` gain an optional
  `policy` provenance field (serialized only when set), which is additive for
  readers of the JSON output.

### Removed

- **The calendar dependency.** `chrono` (RUSTSEC-2026-0543: unmaintained) is
  gone: RFC 3339 parsing and UTC day bucketing now live in `src/time.rs`, and
  the default build is six direct dependencies. The swap was measured before it
  was adopted — the obvious replacement parses the Temporal ISO 8601 dialect,
  which accepts `20261201T000000Z`, `+0800`, `+08` and even an out-of-range
  `+24:00` offset, so taking it would have silently widened what `validate`
  calls "not RFC 3339". The accepted set is instead pinned by 25 accepted and 42
  rejected inputs in the module's tests, and the calendar arithmetic is checked
  over a full 400-year Gregorian cycle in both directions. `deny.toml` no longer
  ignores any advisory. Two edges are deliberate: a single space may still stand
  in for `T` (RFC 3339 §5.6 note 6, which `chrono` also accepted), and second
  `60` is accepted only for a leap second, i.e. when the instant lands on
  `23:59:59` UTC after the offset is applied — `00:00:60Z` and `12:59:60Z`,
  which a wall-clock-minute check let through, are not leap seconds anywhere
  in the calendar. A third is new: because the offset is
  applied before the day is named, a timestamp whose UTC day falls outside year
  `0000`-`9999` is out of range rather than rendered as a five-digit or wrapped
  year. The library grows one additive entry point (`time::parse_utc`); no
  existing signature, CLI flag or output format changes. Recorded in RFC 0005.

### Security

- Bumped `serde_json` from 1.0.154 to 1.0.157 in `Cargo.lock` to clear
  RUSTSEC-2026-0649 (RawValue deserialized from a `Map` skipped JSON
  validation) and RUSTSEC-2026-0650 (stack overflow on untrusted `Value`
  parsing). No public API or feature changes; MSRV 1.88 re-verified.

### Fixed

- **A control character in a policy's network allowlist reached `policy diff`
  output raw.** Policy networks reject whitespace but not other control
  characters, so an entry such as `eip155:\u001b[31m` loads. `policy show`
  prints canonical JSON (where serde escapes it) and ledger text views pass
  external strings through `text_field`, but `policy diff` printed the scope's
  added/removed networks verbatim: a policy could clear or spoof the reviewer's
  terminal while the exit status still said the change was a loosening. The
  scope line now escapes those networks like every other text artifact, so
  ordinary values stay unchanged and control characters remain visible as
  escapes.

- **A failed settlement was validated as if it had settled.** README already
  records that a failed `SettleResponse` has no on-chain transaction — which is
  why `reconcile` counts it in `skipped_failed` rather than reporting a
  discrepancy — but `validate` still demanded a 64-hex transaction hash from
  every record. A ledger whose only content was an explained failure therefore
  reported `missing-transaction` as an **error** and made `validate --fail-on
  error` exit `3`; a failure followed by a normal retry with the same
  `(payer, nonce)` reported `duplicate-nonce`, and two failures sharing a
  placeholder hash reported `duplicate-transaction`. The settlement hash checks
  and the cross-record duplicate checks now apply only to successful records, as
  their own messages ("a tx should settle once", "double-spend risk") describe.

- **CLI diagnostics lost their trailing newline.** Moving the stderr writes off
  `eprintln!` onto the shared broken-pipe-safe writer dropped the line
  terminator: `error: …`, `gate failed: …`, `report written to …` and
  `changeset loosens …` ran straight into the next shell prompt or the
  following line of a `2>&1` pipeline, and `serve`'s startup banner could not be
  read by a line-oriented reader at all. `errors::emit_stderr` now terminates
  every diagnostic line, restoring the `eprintln!` contract it replaced.

- **The local web UI panicked with status `101` when its stderr pipe closed.**
  `serve` was the last diagnostic path still using `eprintln!`: running with
  stderr's reader already closed (a log wrapper that exits early, or
  `serve 2>&1 | head -0`) killed the server with Rust's broken-pipe panic
  instead of letting it start or fail with its declared status. The broken-pipe and flush classification now lives once
  in the library (`errors::write_stream` / `emit_stderr`) and is shared by
  stdout, every CLI diagnostic and the web shell's startup line.

- **A newline in a policy file path could forge a line in `policy show` and `policy diff`.**
  Both text headers printed the path verbatim, so a path containing `\n` followed
  by `policy sha256:…` or `verdict   unchanged` produced a second, contradictory
  identity or verdict line next to the real one (and the real exit `3`). They now
  use the same `text_field` escaping as the ledger reports, keeping every text
  audit artifact's lines attributable to one renderer.

- **A closed stderr pipe panicked with exit `101`, outside the `0/1/2/3` contract.**
  stdout already treated `BrokenPipe` as a clean exit, but the diagnostic
  messages on stderr (`report written to`, `gate failed`, `changeset loosens`,
  and error reasons) went through `eprintln!`. When a wrapper closed stderr or
  piped `2>&1 | head -1`, that write panicked: a successful `report -o` exited
  `101`, a gated ledger exited `101` instead of `3`, and a runtime failure
  exited `101` instead of `1`. All diagnostics now go through `emit_stderr`,
  which shares `write_output`'s broken-pipe classification with stdout.

- **A ledger-supplied newline could forge a line in text reports.** HTML
  escapes ledger fields and CSV neutralizes formula cells, but text renderings
  printed external strings verbatim: a `payer` containing
  `\nRecords: 999999 | ...` forged a second summary header in
  `summary --format text`, and a reused payer could forge a `WARNING:` line in
  `validate --format text`. One `text_field` helper now escapes control
  characters (including Unicode line separators) across the text summary,
  validation, record and reconciliation views, keeping every line attributable
  to its renderer while leaving ordinary values unchanged.

- **A UTF-8 BOM on any JSONL line other than the first was rejected.**
  `parse_records` stripped U+FEFF once from the whole file, so concatenating
  Windows/PowerShell JSONL exports (each starting with a BOM) failed at
  `line 2: invalid JSON` even though every line was a valid record. JSON Lines
  now strip the BOM at each line's boundary, matching the file, header and web
  request-body boundaries.

- **A failed stdout flush was reported as exit `0` with no output.** `emit`
  wrote to the line-buffered `StdoutLock` without flushing; JSON renderings
  have no trailing newline, so their bytes stayed in the buffer until the lock
  dropped, where the I/O error was silently ignored. `write_output` now flushes
  and classifies flush errors under the same `0/1/2/3` contract as write
  errors, while a closed pipe (`BrokenPipe`) remains a clean exit.

- **A UTF-8 BOM on the `PAYMENT-RESPONSE` header text itself was rejected.**
  `decode_payment_response` stripped a BOM from the decoded JSON payload, but
  base64 decoding ran first on the raw header string, so a header exported via
  PowerShell `Out-File` or a Windows editor failed at offset 0 with an
  invalid-base64 error before the payload was ever reached. `decode` and `paymentResponse`
  envelopes now strip U+FEFF at the header-text boundary too, with the same
  `strip_bom` helper as every other text input.

- **Ledgers over 2 MiB failed in the local web UI with HTTP 413.** axum's
  `Bytes` extractor defaults to a 2 MiB body limit, so an export that the CLI
  ingested normally was rejected by the framework before any handler ran.
  The loopback-only router now sets an explicit 64 MiB `DefaultBodyLimit`,
  keeping a finite cap while letting both front ends analyse the same ledger.

- **A UTF-8 BOM in a web `/api/reconcile` request body returned HTTP 400.**
  Ledger files, JSON Lines and decoded `PAYMENT-RESPONSE` payloads already
  stripped U+FEFF, and `/api/report` inherits that through `parse_records`, but
  the outer `ReconcileRequest` object was parsed directly with `serde_json`.
  Both `/api/reconcile` and `/api/reconcile/html` now strip the leading BOM
  with the same `strip_bom` helper, so a curl or PowerShell client sending a
  BOM-prefixed body gets the same answer as the browser.

- **A UTF-8 BOM in a decoded `PAYMENT-RESPONSE` payload was rejected.**
  `parse_records` and `Policy::parse` already stripped the leading U+FEFF that
  Windows/Excel and PowerShell exports prepend, but `decode_payment_response`
  parsed the base64-decoded JSON directly, so `decode` and `paymentResponse`
  envelopes failed at column 1 while the same record ingested fine as a ledger
  file. Ledger text and decoded header payloads now share one `strip_bom`
  helper.

- **The local web UI rounded any atomic amount above `2^53 - 1`.** `Summary`
  serializes `u128` totals as JSON numbers; a browser parses every JSON
  number as an IEEE-754 double, so an exact wire value of
  `18446744073709551616` was displayed as `18446744073709552000` while the CLI
  printed the exact integer. `/api/report` now also carries an `amounts` view
  with exact decimal strings derived from the same `Summary` (`total`,
  `by_network`, `by_payer`, `by_day`), and the embedded page displays those.
  The public `Summary` JSON schema is unchanged.

- **The local web UI printed the literal word `null` for a missing amount in
  an amount mismatch.** `AmountMismatch` serializes absent amounts as JSON
  `null`, while the table cell only replaced `undefined` with `—`; CLI text
  and HTML show `(none)` and CSV leaves the cell empty for the same pair. The
  page now treats `null` and `undefined` alike. Also added a contract test
  checking that every `x.<field>` read by the four finding tables exists on
  the `/api/reconcile` payload, so a future field rename cannot silently blank
  a column.

- **A repeated JSON key in a settlement record silently rewrote the
  record.** `ingest` parsed through `serde_json::Value`, which resolves a
  duplicated object key last-one-wins: `{"amount":"100","amount":"999"}`
  became `999`, and `{"success":false,"success":true,...}` turned a failed
  settlement into a successful one with exit `0`. Ledger files, JSONL lines
  and decoded `PAYMENT-RESPONSE` payloads now parse through a visitor that
  refuses a key seen twice (`duplicate key "…" in ledger object`) as a load
  error (exit `1`), matching the treatment of a duplicated rule key in a
  policy. Valid inputs, output formats and exit codes are otherwise unchanged.

- **A duplicate rule key in a policy was resolved last-one-wins, silently
  discarding the earlier rule.** A JSON object that states `"zero-amount":
  "error"` and then repeats the key as `"off"` loaded as `off`; the canonical
  document printed by `policy show` showed only the surviving entry, so a
  reviewer who read the first rule had no way to see it was dropped. `rules`
  now deserializes through a visitor that refuses a code seen twice
  (`duplicate rule for issue code …`) as a load error (exit `1`), the same
  treatment as an unknown code or a duplicated network entry. The `Policy`
  type, canonical serialization and digest are unchanged.

- **A policy file saved with a UTF-8 BOM could not be loaded.** Windows
  Notepad and PowerShell `Out-File` prepend U+FEFF, which `str::trim` does not
  remove and `serde_json` rejects at column 1, so every command using
  `--policy` failed with `invalid policy JSON: expected value at line 1 column
  1`. `Policy::parse` now strips the leading BOM the same way record ingestion
  does; it never reaches the canonical form, so the digest is unchanged.

- **A malformed transaction hash was folded into a fabricated match or
  duplicate.** `normalize_hash` lowercased every non-blank string, so
  `Pending` and `pending` — both flagged `invalid-transaction` — paired as
  one settlement in `reconcile` (hiding two one-sided findings) and were
  reported as a `duplicate-transaction` error by `validate`. Only a hex
  spelling (`0x`/`0X` + hex digits) now folds case and keeps a `0x` prefix;
  an opaque or malformed spelling keeps its case, matching the payer and
  nonce identity rules. `normalize_hash` and `normalize_nonce` share the one
  hex-identity helper.

- `format_atomic` **silently dropped the decimal scale above 38 decimals**.
  `10^decimals` is computed in `u128`, so for `decimals > 38` the
  `checked_pow` branch returned the raw integer — `format_atomic(1, 39)` gave
  `"1"`, off by 10^39 from the exact decimal string the API promises. The
  decimal point is now placed directly in the digit string, which is exact for
  every `u8` value (including `decimals = 255`).

- The web page's live report **printed an incomplete total without warning**.
  CLI text and HTML overviews warn when successful amounts were unavailable or
  overflowed `u128::MAX`; `renderReport` only displayed `total.amount_atomic`.
  It now renders the same two warnings, matching what the downloadable report
  says for the same ledger bytes.

- Documentation still described the old leap-second rule (`second 60` accepted
  at wall-clock `:59`) after the parser moved to the UTC-day-end rule, and
  `Totals::amount_unavailable` was documented as counting every record rather
  than successful ones. Corrected in `time`, USAGE, the testing table and the
  RFCs; the validator test now also rejects `12:59:60Z` explicitly.

- Piping CLI output into a reader that closes early (`| head`) **panicked with
  exit 101**. Rust ignores SIGPIPE, so `print!` turned `BrokenPipe` into a
  panic outside the `0/1/2/3` exit-code contract. All stdout writes now go
  through one `emit` helper that treats `BrokenPipe` as a clean exit and maps
  other I/O errors to runtime failure (1).

- A summary total **depended on export row order** once amounts exceeded
  `u128::MAX`. A running `checked_add` kept `[u128::MAX, 1, 1]` at `MAX` and
  dropped both ones, while `[1, 1, u128::MAX]` kept `2` and dropped `MAX`.
  Amounts are now summed smallest-first through a private accumulator, so the
  total is a function of the ledger alone and keeps as many entries as fit.
  `Totals` and the JSON schema are unchanged; when a total overflows, group
  sums can still exceed `u128::MAX` and are not partitionable into one `u128`.

- A **malformed payer could fabricate a replay**. `normalize_address` folded
  the case of every string, so `"Alice"` and `"alice"` shared a replay key and
  a `by_payer` bucket even though `validate` flags both as `invalid-payer`.
  Only a real EVM address (`0x` + 40 hex digits) now folds case; opaque or
  malformed payers keep their spelling, matching `normalize_nonce` and the
  validator's address rule. Valid mixed-case addresses still normalize alike.

- The text and HTML overviews **hid missing or invalid amounts**. JSON, CSV and
  the group tables already reported `amount_unavailable`, but the headline
  total printed an exact number with no warning when a successful settlement
  had no parsable amount — unlike the warning shown for `u128` overflow. Both
  overviews now render one shared list of incomplete-total warnings covering
  both causes.

- `reconcile --local - --facilitator -` **silently invented an empty ledger**.
  Both paths read the same stdin stream, so the second read hit EOF and every
  local record became `only local` — a fabricated disagreement that could fail
  the gate with exit 3. The invocation is now refused as a usage error (2)
  before anything is read; one side from stdin still works.

- A reconciliation CSV **hid unreconciled settlements and its own policy**.
  A successful record without a transaction hash is never compared: text and
  HTML print a WARNING and JSON carries `skipped_unidentified`, but the CSV
  had no row for it. Worse, that warning made `warnings() > 0`, which suppressed
  the policy carrier row, so the tidiest-looking export was the one with no
  trace of either the skipped money or the reviewed policy. The CSV now emits a
  `skipped_unidentified` row carrying the count, and the carrier row is decided
  by whether any data row was emitted rather than by the warning count. The
  existing clean-ledger and rectangularity guarantees are unchanged.

- The web `/api/report` endpoint **rejected a valid large amount**. It routed
  the report through `serde_json::Value`, whose number slot tops out at `u64`,
  so a settlement above `2^64` became HTTP 400 while `summary --format json`
  printed the same amount in full — breaking the promise that a browser user
  and a CLI user get the same answer from the same bytes. The endpoint now
  serializes the payload struct directly, the same path the CLI uses. No change
  to the JSON schema or to any other endpoint.

- A **leap second in the middle of the day was accepted**. The RFC 3339 grammar
  checked only that the wall-clock minute was `:59`, so `12:59:60Z` parsed as a
  valid timestamp even though a leap second is the last second of a *UTC* day.
  The check now applies the offset first and requires the instant to land on
  `23:59:59` UTC; `23:59:60Z` and `1990-12-31T15:59:60-08:00` remain accepted,
  while `12:59:60Z`, `00:59:60Z` and `18:59:60+05:00` are rejected. No dependency
  or output format changes; only the set of timestamps `validate` calls valid.
  RFC 0005 records the corrected rule.

- `policy check --input` **under-reported what a policy silences** when an
  allowlist finding was switched off by a rule. The preview counts suppressed
  findings so a policy cannot hide a check behind a zero net change, but it
  counted only the validator's findings; `network-not-allowed` is added by the
  policy *after* validation, so `networks: [...]` together with
  `rules: {"network-not-allowed": "off"}` reported `silenced: 0` while quietly
  dropping an error. The allowlist findings now have one generator, used both
  by the judgement and by the preview, and the suppression count covers both
  sets. Text and JSON previews carry the corrected number; no command's
  pass/fail verdict changes.

- CSV exports could **execute a formula supplied by a counterpart**. Quoting a
  field per RFC 4180 does not stop Excel or Sheets from evaluating a cell whose
  first character is `=`, `+`, `-` or `@`; a payer or network is arbitrary text
  from a payment response, so `=HYPERLINK(...)` in an export could run when an
  auditor opened it. Every CSV cell now gets a leading `'` before those
  characters (leading whitespace included in the decision), with the original
  value preserved after it. Text/JSON/HTML are unaffected, and ordinary values
  are byte-identical so diffs across runs still work.

- A policy-judged CSV artifact **named no policy**. `validate`, `report` and
  `reconcile` all recorded `digest`, `gate` and `source` in JSON and text, but
  their CSV output had no column for any of them; `validate --format csv` on a
  clean ledger was a header and nothing else, so a clean run under one policy
  was byte-identical to a clean run under another. All three CSV renderers now
  append `policy_digest,policy_gate,policy_source` after their existing columns
  and put the values on every row, including a carrier row when a judged ledger
  yields no findings. HTML gained the missing `source`: it printed the digest
  and gate but not the file a reviewer would have to open. A mechanical test
  requires every CSV row to have the header's column count, counting commas
  inside quoted fields, so a renderer that adds a column on only one branch can
  no longer shift a consumer's columns silently.

- The **two-ledger view of the local web UI rendered nothing**. The page called
  `d.errors()` on the JSON payload, which is data and carries no methods, so
  every reconcile click threw `d.errors is not a function` and the click
  handler turned that into an error banner. The count is now computed from the
  four finding lists — the same rule `LedgerDiff::errors` gates on — and the
  view also announces successful records skipped for lack of a transaction
  hash, which is the one gap the cards cannot show. A test now reads the page's
  references against the real payload, so a field the endpoint does not carry,
  or a method call on a payload object, fails in CI instead of in the browser.

- `summary --format text` never printed the by-payer breakdown. JSON, CSV and
  HTML all carried it, so a reader of the default view saw two of the three
  groupings and nothing said the third existed — on a ledger with several
  payers, the network totals were the only view of who settled. Text now prints
  all three sections, aligned on each section's own widest key.

- Replay detection compared the raw nonce string, so it missed the replays it
  exists to catch: the same nonce written with surrounding whitespace
  (`" n1"` vs `"n1"`) or as the same hex value in a different case
  (`0xAB..` vs `0xab..`) was treated as two distinct authorizations, and
  `duplicates --fail-on error` exited `0` on a replayed nonce. The
  `(payer, nonce)` key is now canonicalized like every other identity in the
  crate. A blank nonce is no longer a key — previously two records that both
  omitted the value (`""`) were reported as a replay of each other. Opaque
  nonces keep their case, because only hex identifiers have a case-insensitive
  spelling and folding them would invent replays.

## [0.2.4] - 2026-11-25

### Fixed

- `reconcile` paired records within a transaction hash by position, so the
  verdict still depended on export row order whenever a hash appeared more than
  once on the same chain (a duplicated ledger row). Two ledgers holding exactly
  the same settlements, listed in opposite orders, were reported as two amount
  mismatches — and `--fail-on error` returned `3` for data that agrees. Pairing
  now runs in three passes: same network *and* equal amount first, then same
  network, then cross-chain leftovers. Equal settlements pair with their equals,
  while a genuine amount or chain disagreement is still reported. Pairing is
  also no longer capped at the shorter side's length, so when the facilitator
  settled only a subset, the settlement that has a counterpart is the one that
  pairs and the rest surface as one-sided findings.

### Changed

- No behavior change: `summary` gained an invariant test asserting that each
  breakdown (`by_network`, `by_payer`, `by_day`) adds up to the grand total —
  record counts, settled amounts and unavailable-amount counts alike. The
  existing tests pinned individual groups to expected values; none checked that
  the groups partition the total, so a record counted twice (or dropped from
  one view) could have passed. Verified to fail against the pre-v0.2.2
  raw-value grouping.

## [0.2.3] - 2026-11-25

### Fixed

- `sample_records()` documented "one duplicate transaction and one replayed
  nonce", but the returned ledger only had the duplicate transaction — the two
  records for payer `a` used different nonces, so `duplicates` (the tool's
  security view) never demonstrated replay detection on the sample the docs
  tell users to run. The replaying record now reuses `nonce-1`, so the sample
  exercises both documented findings.
- Three parsing/validity checks still used raw field values while the rest of
  the pipeline trims before comparing: an `errorReason`/`errorMessage` of `""`
  or whitespace passed `failure-without-reason` (and conversely tripped
  `success-with-reason`), a padded amount (`" 1000 "`) was rejected as
  `invalid-amount`, dropped from `summary` totals, and reported as an
  `amount_mismatch` against its unpadded twin, and a padded RFC 3339 timestamp
  was flagged `invalid-timestamp` and fell into the `(unknown)` day bucket.
  All now trim before parsing/judging, consistent with the hash, payer and
  network fields, so a hand-edited export no longer contradicts itself across
  `validate`, `reconcile` and `summary`.

## [0.2.2] - 2026-11-25

### Changed

- Release builds now use thin LTO with a single codegen unit. The distributed
  CLI binary shrank ~16% (1,399,072 → 1,177,632 bytes on macOS) and the release
  build got faster, while default debug symbols are kept so crashes still
  produce a usable backtrace. No runtime behavior or CLI surface changed.

### Fixed

- `validate` and `duplicates` detected repeated transaction hashes using the
  raw string, while `reconcile` normalizes hashes with trim + lowercase before
  pairing. The same hash written once as `0xABCD` and once as ` 0xabcd ` was
  reported as distinct records by validation yet paired as one settlement by
  reconciliation — the duplicate check missed exactly the records that would
  later collide. Both paths now share `model::normalize_hash`, so duplicate
  detection and reconciliation agree on what counts as the same hash.
- Replay (`duplicate-nonce`) detection keyed the nonce by the raw payer string.
  EVM addresses are case-insensitive hex, so the same payer written as `0xABCD`
  and ` 0xabcd ` looked like two payers and a reused nonce escaped detection —
  the exact double-spend case the check exists to catch. The payer is now
  normalized via the shared hex-identity rule (`model::normalize_address`),
  which uses the same canonicalization as hashes, so replay and duplicate
  detection agree on identity.
- `reconcile` paired records within a transaction hash by their row position.
  Since the CAIP-2 network is part of a settlement's identity, a hash seen on
  two chains with both sides agreeing could still be reported as two
  cross-chain mismatches if the two exports listed the rows in a different
  order — the verdict depended on export order, not on the data. Records in a
  hash group are now paired to the first unpaired record on the **same
  network**, falling back to another network only when that is exhausted; a
  genuine cross-chain difference is still reported as `network_mismatch`.
  Unpaired facilitator records keep their input order.
- `validate` checked the CAIP-2 network with the raw field while `reconcile`
  trims networks before comparing. A record whose network was padded (e.g.
  `" eip155:2424 "`) was flagged as `invalid-network` by validation yet paired
  as a same-chain match by reconciliation — the two commands disagreed about
  the same data. `network_id()` now trims surrounding whitespace, matching the
  reconciliation view; whitespace inside the identifier is still rejected.
- The format checks for transaction hashes and payer addresses used the raw
  field, so a valid identifier padded with whitespace (e.g. `"  0xaaaa…  "`)
  was flagged `invalid-transaction` / `invalid-payer` by `validate` while
  `reconcile` and duplicate detection — which trim before comparing — treated
  the same record as clean. `validate --fail-on warning` could therefore reject
  a ledger reconciliation considered valid. Both checks now trim before
  validating, consistent with the rest of the identity pipeline.
- A JSON **array** of `paymentResponse` / `header` envelopes — the bulk header
  import documented in `docs/USAGE.md` — was decoded by deserializing each
  element straight into `SettlementRecord`, skipping envelope decoding
  entirely. Every element failed with `missing field success`, while the same
  envelope as a single object worked. Array elements now go through the same
  `decode_record_value` path as single objects and JSONL lines.
- Input files beginning with a UTF-8 BOM (U+FEFF) failed to parse in every
  format. `str::trim()` does not strip the BOM (it is not Unicode White_Space)
  and serde_json rejects it at column 1. The BOM is now stripped before
  parsing, so Windows/Excel/PowerShell exports ingest like any other file.
- The `summary` breakdowns keyed `by_network` and `by_payer` on the raw export
  spelling, while replay detection, duplicate detection and reconciliation all
  key the same identities through `network_id()` (trim) and `normalize_address`
  (trim + lowercase). A single payer written `0xABCD` in one row and ` 0xabcd `
  in another — or a CAIP-2 network with stray padding — was reported as two
  groups with fragmented totals. Consumers of the JSON/CSV `by_payer` and
  `by_network` sections could therefore undercount a single payer or chain.
  Both breakdowns now group on the same canonical identities as the rest of the
  pipeline.
- Both CSV renders (`summary` and the full `report`) omitted `amount_overflows`,
  which text prints as a WARNING and JSON serializes. A machine CSV consumer
  therefore saw a plausible-but-incomplete `amount_atomic` with no signal that
  unrepresentable amounts were dropped — contradicting the "totals never
  silently lie" guarantee. Both headers now carry a trailing `amount_overflows`
  column; existing columns keep their names and order.

## [0.2.1] - 2026-11-21

### Fixed

- `reconcile` treated a transaction hash as a complete settlement identity, so
  a record logged against `eip155:2366` paired cleanly with the facilitator's
  `eip155:2368` record at the same hash and amount. The payment landed on a
  different chain than the ledger claims — exactly the kind of error this tool
  exists to catch. The CAIP-2 network is now checked before the amount; a
  mismatch produces a new `network_mismatch` finding and counts as an error
  under `--fail-on error`. Network strings are trimmed but not case-folded,
  since CAIP-2 references may be case-sensitive.
- When both the network and the amount differ, `network_mismatch` wins: the two
  records are not the same settlement, so reporting an "amount mismatch" as
  well would imply a single payment with two right answers.

### Added

- `NetworkMismatch` in `diff` and a `network_mismatch` column/section in the
  CSV and text renders. JSON gains the field automatically via `Serialize`.
  The CSV header gains a trailing `facilitator_network` column; existing
  columns keep their names and order.

**Test count: 81 (54 unit + 27 integration).**

## [0.2.0] - 2026-11-20

### Added

- New `reconcile --local <file> --facilitator <file>` command: pairs two
  ledgers on the settlement transaction hash and reports `only_local`,
  `only_facilitator` and `amount_mismatch`. This is the command the tool's name
  always implied — every other command only audits a single ledger. Failed
  settlements are excluded from matching (no on-chain transaction exists to
  pair) and counted as `skipped_failed`; a successful record without a
  transaction hash is a warning, not a silent skip. Supports the same
  `--fail-on` gate and exit code `3` as the other commands.
- `--fail-on none|error|warning` on `validate`, `duplicates`, `reconcile` and
  `report`: turns findings into process exit status `3` so the CLI can gate a
  cron job or CI step. `report` writes its artifact first, so a failing gate
  never costs the operator the report.
- `gate::FailOn` module: the threshold policy lives in one unit-tested place
  instead of being recomputed per command. `FailOn::violated_counts(errors,
  warnings)` extends it to reports that do not build a `ValidationReport`.
- `ValidationReport::from_issues()` constructor: severity counting lives in one
  place instead of being recomputed by hand in the CLI.
- Integration tests pinning the exit-code contract (`0`/`1`/`2`/`3`), the
  report-still-written guarantee, the `--strict` alias, and the rule that an
  unreadable input is `1`, never `3` — a broken input is not a finding.
- Regression tests for JSON report parseability, amount overflow, UTC day
  grouping, single-header CSV reports, and both directions of a ledger diff.
- `tests/cli.rs`: end-to-end integration tests driving the real binary via
  stdin/stdout.
- `docs/TESTING.md`: test commands, coverage matrix, build/deploy and
  troubleshooting.
- `demo.sh`: runnable end-to-end demonstration covering every command
  (submission artifact).

### Changed

- Gate failures now exit `3` instead of `1`. `validate --strict` is kept as a
  hidden alias for `--fail-on error` and follows the same code. `1` remains
  "runtime failure" and `2` remains clap's usage error, so a wrapper can tell a
  dirty ledger from a typo. See "Exit codes" in the README.
- `report --format csv` now emits a single flat table with a leading `section`
  column (`summary` / `issue`) instead of two concatenated CSV tables with
  different headers. All rows share one header and column count.
- `SettlementRecord::amount_atomic()` returns `Result<Option<u128>, _>` instead
  of `Option<Result<u128, _>>` — one layer instead of two. (`pub` API change.)

### Fixed

- `summary` by-day grouping now normalizes timestamps to UTC before taking the
  calendar date. A ledger mixing offsets no longer splits/merges settlement
  days incorrectly.
- CI now really verifies the declared MSRV: a `1.88` job runs `cargo check
  --locked --all-targets`, so a dependency silently raising the floor is caught.
- `report --format json` now emits **one** valid JSON document
  (`{"summary": ..., "validation": ...}`) instead of two concatenated objects
  that no JSON parser could read. New regression test parses the output.
- `u128` amount overflow no longer panics in debug (or silently wraps in
  release). `Totals.amount_overflows` counts dropped amounts and the text
  report prints a prominent warning so totals never silently lie.
- README `decode` quick-start example used a fake base64 payload that always
  failed; replaced with a real, parseable `PAYMENT-RESPONSE` header.

**Test count: 76 (51 unit + 25 integration). Verified on stable and MSRV 1.88.**

## [0.1.0] - 2026-11-17

### Added

- `SettlementRecord` model mirroring the Kite facilitator `SettleResponse`,
  with camelCase JSON aliases, CAIP-2 `NetworkId` validation and `u128`
  atomic-unit amount parsing.
- `ingest`: read records from JSON arrays, JSONL, single objects or stdin;
  decode base64 `PAYMENT-RESPONSE` headers and `paymentResponse` envelopes.
- `validate`: per-record rules (success/reason consistency, network, amount,
  transaction hash, payer, timestamp) plus cross-record duplicate-transaction
  and replayed-nonce detection.
- `reconcile`: exact (`u128`) aggregation by network, payer and day, and
  `format_atomic` for float-free human-readable amounts.
- `report`: text / JSON / CSV rendering (RFC 4180 CSV escaping).
- CLI with seven subcommands: `ingest`, `validate`, `summary`, `duplicates`,
  `report`, `decode`, `sample`; `--strict` mode for CI.
- Documentation: README, DESIGN (five-repo comparison), ARCHITECTURE, USAGE,
  `.env.example`, CHANGELOG, Apache-2.0 license, CI workflow.

[Unreleased]: https://github.com/qiaopengjun5162/kite-x402-reconciler/compare/v0.2.4...HEAD
[0.2.4]: https://github.com/qiaopengjun5162/kite-x402-reconciler/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/qiaopengjun5162/kite-x402-reconciler/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/qiaopengjun5162/kite-x402-reconciler/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/qiaopengjun5162/kite-x402-reconciler/releases/tag/v0.2.1
[0.2.0]: https://github.com/qiaopengjun5162/kite-x402-reconciler/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/qiaopengjun5162/kite-x402-reconciler/releases/tag/v0.1.0
