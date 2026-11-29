# RFC 0002: mutation-tested quality

- **Status**: Accepted
- **Date**: 2026-11-29
- **Supersedes**: nothing
- **Related**: RFC 0001 (engineering gates)

## Problem

The project already had a green suite and a rule that every bug fix starts with a
counterexample that fails on the unpatched base. What it did not have was any
evidence that the *rest* of the suite would notice a wrong line. Line coverage
cannot answer that: it only says a line ran, not that an assertion depended on
what the line computed.

Running `cargo-mutants` over the crate surfaced the gap concretely:

- `is_hex_string` could be replaced with `true` — accepting any string as an
  address or transaction hash — and **all 121 tests still passed**. The two
  existing tests for that path only asserted the *absence* of a finding for a
  well-formed value, which a function that never flags anything satisfies.
- `LedgerDiff::local_records` / `facilitator_records` could be deleted from the
  constructor, so a report could claim `0 records` beside a table full of
  findings, and nothing failed.
- The severity classes in the HTML report (`class="card err"` / `"warn"`) could
  be inverted, losing the only visual signal the HTML view exists to provide.
- Most of the `web` router was never exercised end to end: `/api/sample`,
  `/`, `/api/reconcile/html` and the 400 mapping for a malformed body all could
  return an empty response without a test failing.

A test that only asserts "no finding here" is mutation-blind in one direction.
This is the same failure mode as an agent writing a test to get a green
checkmark: the assertion passes, the contract is unpinned.

## Decision

1. **Assert both directions.** Every guard gets a positive counterexample next
   to its negative one. "A padded hash must not be flagged" is only half a test;
   "a 3-digit hash must be flagged" is the other half.
2. **Review the verification set, not the diff.** The question for a change is
   "which test would fail if this line were wrong?". If none would, the change is
   unverified regardless of how clean it reads.
3. **Mutation testing is a gate, not a dashboard.**
   - `make mutants` — full run, used before a release and weekly in CI.
   - `make mutants-diff` — only the lines a branch changes, used on PRs. New code
     must be covered by a test that can actually fail.
   - Always `--all-features`. Without it every mutant in the optional `web`
     module is reported as *survived* only because the module is not compiled —
     the first run of this project reported 43 phantom web survivors for exactly
     that reason.
4. **A surviving mutant is triaged, not tolerated.** Either it is a test gap
   (add the assertion), an equivalent mutant (the mutation cannot change
   behaviour — must be argued here), or a real defect (fix it).

## Cost

- Full run: ~4 minutes on 8 cores for 305 mutants. Too slow for every push,
  which is why PRs only mutate changed lines.
- One dev-dependency (`tower`, `util` feature) so the router can be driven
  in-process without binding a socket. It is not part of the published
  dependency set; `cargo build`/`cargo package` are unchanged.
- Tests grew from 90 to 102 unit tests, and **no production code changed**: every
  gap was closed by asserting behaviour that already existed. That is the useful
  signal here — mutation testing found missing tests, not missing features.

## Baseline and disposition

Measured on 2026-11-29 with `cargo mutants --all-features`:

| Module set | Mutants | Caught | Unviable | Missed before | Missed after |
|---|---|---|---|---|---|
| `validate` / `diff` / `gate` / `errors` | 111 | 108 | 3 | 12 | **0** |
| `report` | 72 | 71 | 1 | 35 | **0** |
| `web` | 43 | — | — | see note | **1 (accepted)** |

A note on the first run: it used the default feature set, so `src/web.rs` was
never compiled and all 43 of its mutants were reported as *survived*. Those were
phantom. The figures above are from `--all-features` runs.

The only accepted survivor:

- `web::serve` returning `Ok(())` without serving. Exercising it requires binding
  a real loopback socket and discovering the ephemeral port printed to stderr;
  the router itself is covered in-process, and `serve` is four lines of
  `TcpListener::bind` + `axum::serve` plus an `eprintln!`. The risk is a silent
  no-op server, which the manual smoke run (`serve --port N` then `curl`) covers.
  Revisit if `serve` ever grows logic beyond wiring.

Everything else that survived was closed with an assertion, not accepted. The
policy going forward is the ratio, not a fixed count: a new survivor needs a
reason in this section.

## Alternatives considered

- **Line/branch coverage only (`cargo llvm-cov`).** Kept as `make cov`, but it
  cannot distinguish "ran" from "verified" — the `is_hex_string` defect sits on a
  line that was 100% covered.
- **Block all PRs on 100% mutation score.** Rejected: equivalent mutants exist,
  and display-only code invites tests written to please the tool rather than the
  user. PRs are gated on *changed lines*; the full score is tracked weekly.
- **Use a hosted mutation service.** Adds a network dependency and a vendor to a
  project whose selling point is being offline and self-contained.
