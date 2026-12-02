# RFC 0005: owning the RFC 3339 grammar

- **Status**: Accepted
- **Date**: 2026-12-01
- **Supersedes**: nothing
- **Related**: RFC 0001 (engineering gates, where RUSTSEC-2026-0543 was recorded
  as a reasoned ignore), RFC 0002 (mutation-tested quality)

## Problem

RFC 0001 left one open item: `cargo deny` reports **RUSTSEC-2026-0543** — every
version of `chrono` is unmaintained, upstream recommends `jiff` or `time` — and
the gate was kept green by an entry in `deny.toml` rather than by removing the
dependency.

An ignore entry is a promise that someone will come back. This is that return
trip. Two things had to be settled first:

1. **What exactly do we use?** Two APIs in two modules:
   `DateTime::parse_from_rfc3339(ts)` to answer "is this a timestamp?", and
   `.with_timezone(&Utc).format("%Y-%m-%d")` to answer "which UTC day?".
2. **What is the accepted set today?** It is not documented anywhere. For a
   validator whose finding literally reads `timestamp is not RFC 3339`, the
   accepted set *is* the specification, so it has to be measured before it can
   be moved.

## Measurement

The obvious move — swap the crate, keep the call shape — was tested before being
adopted. A differential harness ran 43 inputs through `chrono 0.4.45`'s
`parse_from_rfc3339` and through `jiff 1.0.3`'s `DateTimeParser::parse_timestamp`
(the strict Temporal ISO 8601 parser, i.e. jiff's closest equivalent):

| Input | `chrono` | `jiff` | RFC 3339 |
| --- | --- | --- | --- |
| `2026-12-01T00:00:00+0800` | reject | **accept** | reject — `":"` is required |
| `2026-12-01T00:00:00+08` | reject | **accept** | reject |
| `20261201T000000Z` | reject | **accept** | reject — basic format |
| `2026-12-01T00:00Z` | reject | **accept** | reject — seconds are required |
| `2026-12-01T00:00:00,5Z` | reject | **accept** | reject — `","` is not `"."` |
| `2026-12-01T00:00:00+08:00:30` | reject | **accept** | reject — no offset seconds |
| `2026-12-01T00:00:00+24:00` | reject | **accept** | reject — `time-hour` is 00-23 |
| `2026-12-01T00:00:00.1234567891Z` | accept | **reject** | accept — any number of digits |
| `9999-12-31T23:59:59Z` | accept | **reject** | accept |
| `2026-12-01 00:00:00Z` | accept | accept | tolerated by §5.6 note 6 |

The two parsers disagree in **both** directions, and the disagreements are not
cosmetic. jiff's Temporal parser accepts an offset hour of 24 and an offset with
seconds — strings RFC 3339 does not define — and hands back an instant for them.
A ledger carrying `+24:00` would have been *silently accepted* by an audit tool
whose own message says "not RFC 3339". That is a correctness regression wearing
the costume of a refactor, and it would not show up in any of the existing
tests: none of them pin the accepted set.

`time`'s `format_description::well_known::Rfc3339` is the closer fit, but it
trades one calendar dependency for another plus its own advisory history, to
replace twenty lines of grammar that this project can state precisely.

## Decision

**`src/time.rs` owns the grammar.** The calendar dependency is removed; the
accepted set becomes explicit, tested, and documented in one place.

```rust
pub fn parse_utc(input: &str) -> Option<UtcDate>;
```

- One function, two call sites: `validate` asks `.is_none()`, `reconcile` asks
  for the day. There is no second parser to drift.
- The accepted set is pinned by two tables in the module — 25 accepted inputs
  with the UTC day each must produce, and 39 rejected inputs. The rejected table
  is where the jiff trap lives: `20261201T000000Z`, `+0800`, `+08`, `+24:00`,
  `T00:00Z`, `,5Z` are all rejected *on purpose*, with the reason beside them.
- Calendar arithmetic is Howard Hinnant's `days_from_civil` /
  `civil_from_days`, exact over the proleptic Gregorian calendar, so no year
  range beyond RFC 3339's four digits is reachable and no timezone database is
  involved.

Two tolerances are kept deliberately, each one written down where it is tested:

1. **A single space may replace `T`.** RFC 3339 §5.6 note 6 permits it and
   `chrono` accepted it. Generic datetime formatters emit that form, and the day
   bucket is identical — rejecting it would only add warnings to previously
   clean ledgers.
2. **Second `60` is accepted only for a leap second**, i.e. when the instant
   lands on `23:59:59` UTC after the offset is applied, and it is bucketed with
   `59`. `chrono` accepted `00:00:60Z`; that is a string RFC 3339's leap-second
   rules do not allow. An earlier version of this grammar checked only that the
   wall-clock minute was `:59`, which let `12:59:60Z` through — not a leap
   second anywhere. The check is on the UTC second-of-day (86399), so a zone
   offset shifts the leap second point correctly: `1990-12-31T15:59:60-08:00`
   is accepted and `18:59:60+05:00` is not.

One rule is new rather than inherited: the **UTC day has to stay four digits**.
The offset is applied *before* the day is named, so `0000-01-01T00:00:00+23:59`
— a valid RFC 3339 instant — lands on the last day of year −1, and
`9999-12-31T23:59:59-00:01` lands on the first day of year 10000. A `u32` year
would have rendered the first as `4294967295-12-31`. Both are rejected as out of
range, so every day key in every report matches `YYYY-MM-DD`.

## Boundaries

- **No offset arithmetic beyond the day.** The offset is applied to find the UTC
  day and then discarded. Nothing in the tool displays a local time, so nothing
  needs an offset-preserving type.
- **No fractional seconds are carried.** They are validated (at least one digit,
  digits only) and dropped; no fraction can move a timestamp across midnight on
  its own.
- **No leap-second table.** A leap second is bucketed with `:59` rather than
  being looked up in a list of announced leap seconds, which would need a
  data file that expires.
- **No timezone database, no `Local`, no `now()`.** The tool is offline and
  deterministic; the absence of a clock API is a property, not an omission.

## Cost

Hand-written calendar arithmetic is the kind of code that is wrong once and then
wrong forever, in an off-by-one that only appears on 1900-02-29. The mitigation
is that both directions are exercised over a **full 400-year Gregorian cycle**:

- `days_from_civil(civil_from_days(n)) == n` for all 146 097 days from
  2000-03-01, which covers every leap-year rule including the century
  exceptions;
- every generated date is asserted to be a real date (`1 <= day <=
  days_in_month`), so the round trip cannot be satisfied by an impossible date;
- day indices are asserted strictly increasing, which catches a calendar that
  repeats or skips;
- the epoch is pinned in both directions, and negative day indices are parsed
  through the public API, because `div_euclid` versus `/` is exactly the bug
  that makes pre-1970 timestamps land one day late.

This module is also the first target for the mutation gate (RFC 0002): the
counters, the bounds and the leap-year predicates are all things a mutant can
flip, and the tests either notice or they do not.

## Verification

- The full gate (`make check`) is green: fmt, clippy `-D warnings`, tests with
  and without `web`, MSRV 1.88, typos, `cargo deny`.
- `deny.toml` has **no** advisory ignore, and `cargo deny check` is green
  without one.
- The public API is additive: `parse_utc` is new, and `validate` / `reconcile`
  keep their signatures and output formats.
- The dependency tree loses `chrono`, `iana-time-zone` and `num-traits`; the
  default build is six direct dependencies.
- `cargo mutants --file src/time.rs` reports **234 caught, 1 unviable, 0 missed,
  0 timeouts** out of 235 mutants. The first run was not clean, and both
  survivors were real gaps rather than equivalent mutants:
  - `at + 3` → `at - 3` in the offset colon check survived because in every
    canonical timestamp `bytes[at - 3]` is the *other* colon, so the mutant
    agreed by accident. Killed by adding a timestamp that has both a fraction and
    a numeric offset;
  - `minute > 59 || second > 60` → `&&` survived because no case had exactly one
    of the two out of range. Killed by a minute of 60 and a second of 61.

  One mutant timed out instead of failing: `at += 1` mutated to `at *= 1` in the
  fraction loop spins forever. The loop now counts the digits and advances once,
  which turns that mutant into a caught failure.

## Alternatives considered

- **Keep `chrono` and keep the ignore.** Rejected: an unmaintained parser on the
  audit path is the dependency we are least able to patch, and the ignore has no
  expiry date.
- **Swap to `jiff`, keep the call shape.** Rejected on the measurement above: it
  widens the accepted set to strings RFC 3339 does not define, including an
  out-of-range offset, and narrows it at the top of the year range.
- **Swap to `jiff` and add a stricter pre-check.** Rejected: two parses of the
  same string, two authorities on the same question, and the failure mode is
  whichever one is called first.
- **Swap to `time`.** Rejected as a lateral move: one calendar crate out, one
  in, for two functions, with the same "we do not own the accepted set" problem.
- **Trim/replace characters and hand the result to a lenient parser.** Rejected:
  normalising before validating is how `+24:00` becomes acceptable, and it hides
  the grammar in a preprocessing step nobody reviews.
