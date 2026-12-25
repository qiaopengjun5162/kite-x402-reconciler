//! Reconciliation: aggregate settlement records by network, payer and day
//! using exact `u128` atomic-unit arithmetic (never floating point).

use std::collections::BTreeMap;

use serde::Serialize;

use crate::model::{normalize_address, SettlementRecord};
use crate::time::parse_utc;

/// Totals for one grouping key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Totals {
    /// Number of records in the group.
    pub count: usize,
    /// Number of successful settlements.
    pub succeeded: usize,
    /// Number of failed settlements.
    pub failed: usize,
    /// Sum of successfully settled amounts, in atomic units.
    pub amount_atomic: u128,
    /// Number of successful records whose amount was missing or unparsable.
    /// Failed settlements are counted in `failed` and never summed.
    pub amount_unavailable: usize,
    /// Number of successful amounts dropped because they would push the total
    /// past `u128::MAX`. Non-zero means `amount_atomic` could not stay exact.
    /// Amounts are summed smallest-first, so the count does not depend on
    /// export row order and as many entries as fit are retained.
    pub amount_overflows: usize,
}

/// Internal accumulator that buffers amounts before summing them.
///
/// `Totals` is a public struct with public fields, so buffering cannot be
/// added to it without breaking struct literals in downstream callers.
/// Keeping the buffer private here preserves the public API and JSON schema.
#[derive(Default)]
struct Accumulator {
    count: usize,
    succeeded: usize,
    failed: usize,
    amount_unavailable: usize,
    amounts: Vec<u128>,
}

impl Accumulator {
    fn add(&mut self, record: &SettlementRecord) {
        self.count += 1;
        if record.success {
            self.succeeded += 1;
            match record.amount_atomic() {
                Ok(Some(value)) => self.amounts.push(value),
                Ok(None) | Err(_) => self.amount_unavailable += 1,
            }
        } else {
            self.failed += 1;
        }
    }

    fn into_totals(mut self) -> Totals {
        // A running `checked_add` in row order made the total a function of
        // the export's row order: `[MAX, 1, 1]` kept `MAX` and dropped both
        // ones, while `[1, 1, MAX]` kept `2` and dropped `MAX`. Ascending
        // order makes the answer depend only on the ledger's contents and
        // keeps the largest possible number of entries within `u128`.
        self.amounts.sort_unstable();
        let mut totals = Totals {
            count: self.count,
            succeeded: self.succeeded,
            failed: self.failed,
            amount_unavailable: self.amount_unavailable,
            ..Totals::default()
        };
        for value in self.amounts {
            match totals.amount_atomic.checked_add(value) {
                Some(sum) => totals.amount_atomic = sum,
                None => totals.amount_overflows += 1,
            }
        }
        totals
    }
}

/// Aggregated view over a batch of records.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Summary {
    /// Total records processed.
    pub record_count: usize,
    /// Overall totals.
    pub total: Totals,
    /// Breakdown by CAIP-2 network.
    pub by_network: BTreeMap<String, Totals>,
    /// Breakdown by payer address (`(unknown)` when absent).
    pub by_payer: BTreeMap<String, Totals>,
    /// Breakdown by RFC 3339 date (`YYYY-MM-DD`; `(unknown)` when absent).
    pub by_day: BTreeMap<String, Totals>,
}

/// Aggregate a batch of records.
pub fn summarize(records: &[SettlementRecord]) -> Summary {
    let mut total = Accumulator::default();
    let mut by_network: BTreeMap<String, Accumulator> = BTreeMap::new();
    let mut by_payer: BTreeMap<String, Accumulator> = BTreeMap::new();
    let mut by_day: BTreeMap<String, Accumulator> = BTreeMap::new();
    for record in records {
        total.add(record);

        // Group by canonical identity, not the raw export spelling. Replay
        // detection, duplicate detection and reconciliation all key payer and
        // network through these same rules; grouping on raw values would split
        // one payer (`0xAB…` / ` 0xab… `) or one padded CAIP-2 network into
        // separate rows and fragment the totals a machine consumer reads.
        let network = record.network_id().as_str().to_owned();
        by_network.entry(network).or_default().add(record);

        let payer = record
            .payer
            .as_deref()
            .and_then(normalize_address)
            .unwrap_or_else(|| "(unknown)".into());
        by_payer.entry(payer).or_default().add(record);

        // Normalize to UTC before taking the calendar date. Using the
        // record's own offset would split one settlement day across two keys
        // when a ledger mixes timezones (e.g. 23:30-05:00 is already next-day
        // UTC). UTC is the only stable reference across payers.
        let day = record
            .timestamp
            .as_deref()
            .and_then(|ts| parse_utc(ts.trim()))
            .map(|date| date.to_string())
            .unwrap_or_else(|| "(unknown)".into());
        by_day.entry(day).or_default().add(record);
    }
    let finalize = |groups: BTreeMap<String, Accumulator>| -> BTreeMap<String, Totals> {
        groups
            .into_iter()
            .map(|(key, acc)| (key, acc.into_totals()))
            .collect()
    };
    Summary {
        record_count: records.len(),
        total: total.into_totals(),
        by_network: finalize(by_network),
        by_payer: finalize(by_payer),
        by_day: finalize(by_day),
    }
}

/// One breakdown of a [`Summary`].
///
/// The three breakdowns are named in exactly one place — [`Summary::groups`] —
/// because they used to be spelled out separately in each renderer, and the
/// human one had quietly drifted: text printed networks and days, while JSON,
/// CSV and HTML all printed payers too. A renderer iterates this list, so a
/// grouping added here reaches every format or none of them.
#[derive(Clone, Copy, Debug)]
pub struct Group<'a> {
    /// Machine label, written into the CSV `group` column (`network`).
    pub label: &'static str,
    /// Human heading, printed as `By network:` and `<h2>By network</h2>`.
    pub heading: &'static str,
    /// Totals for this breakdown.
    pub totals: &'a BTreeMap<String, Totals>,
}

impl Summary {
    /// The breakdowns, in the order every format presents them.
    #[must_use]
    pub fn groups(&self) -> [Group<'_>; 3] {
        [
            Group {
                label: "network",
                heading: "By network",
                totals: &self.by_network,
            },
            Group {
                label: "payer",
                heading: "By payer",
                totals: &self.by_payer,
            },
            // `(UTC)` is not decoration: a ledger mixing offsets would
            // otherwise appear to have days that do not add up.
            Group {
                label: "day",
                heading: "By day (UTC)",
                totals: &self.by_day,
            },
        ]
    }
}

/// Format an atomic amount using `decimals` places, as an exact decimal string.
///
/// This avoids floating point entirely: value `1234567` with 6 decimals
/// becomes `"1.234567"`. Exact for every `decimals: u8`: the point is placed
/// in the decimal digits rather than dividing by a power of ten, which would
/// overflow `u128` above 38 decimals.
pub fn format_atomic(value: u128, decimals: u8) -> String {
    let digits = value.to_string();
    let decimals = usize::from(decimals);
    if decimals == 0 {
        return digits;
    }
    let (whole, fraction) = if digits.len() > decimals {
        let cut = digits.len() - decimals;
        (digits[..cut].to_owned(), digits[cut..].to_owned())
    } else {
        ("0".to_owned(), format!("{digits:0>decimals$}"))
    };
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        whole
    } else {
        format!("{whole}.{fraction}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(
        network: &str,
        payer: Option<&str>,
        day: Option<&str>,
        success: bool,
        amount: Option<&str>,
    ) -> SettlementRecord {
        SettlementRecord {
            success,
            error_reason: None,
            error_message: None,
            payer: payer.map(str::to_owned),
            transaction: "0x1".into(),
            network: network.into(),
            amount: amount.map(str::to_owned),
            resource: None,
            timestamp: day.map(|d| format!("{d}T10:00:00Z")),
            nonce: None,
        }
    }

    #[test]
    fn summarizes_totals_and_groups() {
        let records = vec![
            rec(
                "eip155:2424",
                Some("0xpayer"),
                Some("2026-11-17"),
                true,
                Some("1000000"),
            ),
            rec(
                "eip155:2424",
                Some("0xpayer"),
                Some("2026-11-17"),
                true,
                Some("500000"),
            ),
            rec("eip155:1", None, None, false, None),
        ];
        let summary = summarize(&records);
        assert_eq!(summary.record_count, 3);
        assert_eq!(summary.total.count, 3);
        assert_eq!(summary.total.succeeded, 2);
        assert_eq!(summary.total.failed, 1);
        assert_eq!(summary.total.amount_atomic, 1_500_000);
        assert_eq!(summary.by_network["eip155:2424"].amount_atomic, 1_500_000);
        assert_eq!(summary.by_payer["(unknown)"].count, 1);
        assert_eq!(summary.by_day["2026-11-17"].count, 2);
        assert_eq!(summary.by_day["(unknown)"].count, 1);
    }

    #[test]
    fn summary_groups_payer_and_network_by_canonical_identity() {
        // Replay detection and reconciliation both treat these as one payer
        // and one network: an EVM address is case-insensitive hex, network is
        // trimmed. The summary must not split them into duplicate groups, or a
        // machine consumer of by_payer/by_network sees the totals fragmented.
        let canonical = format!("0x{}", "ab".repeat(20));
        let upper = format!("0x{}", "AB".repeat(20));
        let padded = format!("  {canonical}  ");
        let records = vec![
            rec(
                "eip155:2424",
                Some(&upper),
                Some("2026-11-17"),
                true,
                Some("100"),
            ),
            rec(
                " eip155:2424 ",
                Some(&padded),
                Some("2026-11-17"),
                true,
                Some("200"),
            ),
        ];
        let summary = summarize(&records);
        assert_eq!(
            summary.by_network.len(),
            1,
            "the same CAIP-2 network (with padding) must be one group"
        );
        assert_eq!(summary.by_network["eip155:2424"].amount_atomic, 300);
        assert_eq!(
            summary.by_payer.len(),
            1,
            "the same payer (case/padding variants) must be one group"
        );
        assert_eq!(summary.by_payer[&canonical].amount_atomic, 300);
    }

    #[test]
    fn failed_and_invalid_amounts_are_not_summed() {
        let records = vec![
            rec("eip155:1", None, None, false, Some("999")),
            rec("eip155:1", None, None, true, Some("oops")),
            rec("eip155:1", None, None, true, None),
        ];
        let summary = summarize(&records);
        assert_eq!(summary.total.amount_atomic, 0);
        assert_eq!(summary.total.amount_unavailable, 2);
    }

    #[test]
    fn total_does_not_depend_on_export_row_order() {
        // A total is a property of the ledger, not of the row order in the
        // export. With a running checked_add, [MAX, 1, 1] dropped the two
        // small amounts while [1, 1, MAX] dropped only MAX — same money,
        // different answer.
        let max = u128::MAX.to_string();
        let big = rec("eip155:1", None, None, true, Some(&max));
        let one = rec("eip155:2424", None, None, true, Some("1"));
        let another = rec("eip155:2424", None, None, true, Some("1"));
        let forward = summarize(&[big.clone(), one.clone(), another.clone()]);
        let reverse = summarize(&[one, another, big]);
        assert_eq!(forward.total.amount_atomic, reverse.total.amount_atomic);
        assert_eq!(
            forward.total.amount_overflows,
            reverse.total.amount_overflows
        );
        assert_eq!(forward.total.amount_atomic, 2);
        assert_eq!(forward.total.amount_overflows, 1);
    }

    #[test]
    fn format_atomic_exact() {
        assert_eq!(format_atomic(1_234_567, 6), "1.234567");
        assert_eq!(format_atomic(1_000_000, 6), "1");
        assert_eq!(format_atomic(5, 6), "0.000005");
        assert_eq!(format_atomic(42, 0), "42");
        assert_eq!(format_atomic(123, 3), "0.123");
        // The cut index is `len - decimals`, not `len / decimals`. These two
        // rows (plus 1_234_567 / 6 above, where the two happen to agree) keep
        // the subtraction pinned: 123/1 and 12345/2 place the point differently.
        assert_eq!(format_atomic(123, 1), "12.3");
        assert_eq!(format_atomic(12_345, 2), "123.45");
    }

    #[test]
    fn format_atomic_handles_large_values() {
        assert_eq!(format_atomic(u128::MAX, 0), u128::MAX.to_string());
    }

    #[test]
    fn format_atomic_stays_exact_past_the_u128_scale() {
        // 10^38 is the largest power of ten that fits in u128; 10^39 does not.
        // A `checked_pow` guard that falls back to the raw integer makes 1
        // atomic unit with 39 decimals print as "1" — off by 10^39, and
        // silently so, despite the function promising an exact decimal string.
        assert_eq!(
            format_atomic(1, 39),
            format!("0.{}1", "0".repeat(38)),
            "an overflowing scale must not silently degrade to whole units"
        );
        assert_eq!(format_atomic(1, 38), format!("0.{}1", "0".repeat(37)));
        assert_eq!(
            format_atomic(1, u8::MAX),
            format!("0.{}1", "0".repeat(254)),
            "every u8 decimals value has an exact decimal form"
        );
        assert_eq!(format_atomic(10, 39), format!("0.{}1", "0".repeat(37)));
    }

    #[test]
    fn every_breakdown_reaches_every_renderer_through_one_list() {
        // `groups()` is the only place the breakdowns are named, so it is also
        // the only place one can be dropped or repeated. Pointer identity pins
        // which map each entry carries: an entry pointing at the wrong map
        // would print one breakdown twice under two headings, which reads as
        // "payers and networks happen to agree" rather than as a bug.
        let mut summary = Summary::default();
        summary
            .by_network
            .insert("eip155:1".into(), Totals::default());
        summary.by_payer.insert("0xabc".into(), Totals::default());
        summary
            .by_day
            .insert("2026-11-17".into(), Totals::default());

        let expected: [(&str, &BTreeMap<String, Totals>); 3] = [
            ("network", &summary.by_network),
            ("payer", &summary.by_payer),
            ("day", &summary.by_day),
        ];
        let groups = summary.groups();
        assert_eq!(groups.len(), expected.len(), "one entry per breakdown");
        for (group, (label, totals)) in groups.iter().zip(expected) {
            assert_eq!(group.label, label, "CSV group label");
            assert!(
                std::ptr::eq(group.totals, totals),
                "{label}: the entry must carry that breakdown's own totals"
            );
            assert!(
                group.heading.starts_with("By "),
                "{label}: headings are printed verbatim by text and HTML"
            );
        }
    }

    #[test]
    fn empty_summary() {
        let summary = summarize(&[]);
        assert_eq!(summary.record_count, 0);
        assert!(summary.by_network.is_empty());
    }

    #[test]
    fn by_day_normalizes_to_utc() {
        // 23:30 at -05:00 is 04:30 next day in UTC; 10:00 at +08:00 is
        // 02:00 the same UTC day. Both must land on the correct UTC date.
        let mut late = rec("eip155:1", None, None, true, Some("100"));
        late.timestamp = Some("2026-11-17T23:30:00-05:00".into());
        let mut early = rec("eip155:1", None, None, true, Some("200"));
        early.timestamp = Some("2026-11-17T10:00:00+08:00".into());

        let summary = summarize(&[late, early]);
        assert_eq!(summary.by_day["2026-11-18"].count, 1);
        assert_eq!(summary.by_day["2026-11-17"].count, 1);
    }

    #[test]
    fn amount_overflow_is_counted_instead_of_panicking() {
        // Amounts are summed smallest-first, so the `1` is kept and `MAX` is
        // the one reported as dropped. Either way one amount is dropped and
        // the warning fires; the choice is deterministic and row-order free.
        let max = u128::MAX.to_string();
        let records = vec![
            rec("eip155:1", None, None, true, Some(&max)),
            rec("eip155:1", None, None, true, Some("1")),
        ];
        let summary = summarize(&records);
        assert_eq!(summary.total.amount_atomic, 1);
        assert_eq!(summary.total.amount_overflows, 1);
    }

    #[test]
    fn padded_timestamp_groups_into_its_utc_day() {
        let mut r = rec("eip155:1", None, None, true, Some("1"));
        r.timestamp = Some(" 2026-11-17T10:00:00Z ".into());
        let summary = summarize(&[r]);
        assert!(
            summary.by_day.contains_key("2026-11-17"),
            "a padded RFC 3339 timestamp must still land in its UTC day bucket"
        );
    }

    /// Every record must be counted once in the grand total and exactly once in
    /// each breakdown. If a group ever holds a record the total does not (or
    /// vice versa) the two views disagree and the operator cannot tell which
    /// number is real — the failure mode this whole tool exists to prevent.
    ///
    /// Only for ledgers that fit in `u128`: once any total overflows, the
    /// group sums themselves exceed `u128::MAX` and cannot be added here.
    fn assert_partitions(label: &str, groups: &BTreeMap<String, Totals>, total: &Totals) {
        let count: usize = groups.values().map(|t| t.count).sum();
        let amount: u128 = groups.values().map(|t| t.amount_atomic).sum();
        let unavailable: usize = groups.values().map(|t| t.amount_unavailable).sum();
        assert_eq!(
            count, total.count,
            "{label}: counts must add up to the total"
        );
        assert_eq!(
            amount, total.amount_atomic,
            "{label}: amounts must add up to the total"
        );
        assert_eq!(
            unavailable, total.amount_unavailable,
            "{label}: unavailable counts must add up to the total"
        );
        for (key, group) in groups {
            assert_eq!(
                group.succeeded + group.failed,
                group.count,
                "{label}[{key}]: succeeded + failed must cover the group"
            );
        }
    }

    #[test]
    fn every_breakdown_partitions_the_total() {
        // One ledger that exercises every bucket at once: a payer written two
        // ways, a padded network, a second chain, a failed (uncounted) amount,
        // an unparsable amount and an unparsable day.
        let payer = format!("0x{}", "ab".repeat(20));
        let payer_upper = format!("0x{}", "AB".repeat(20));
        let payer_padded = format!("  {payer}  ");
        let other_payer = format!("0x{}", "de".repeat(20));
        let records = vec![
            rec(
                "eip155:2424",
                Some(&payer_upper),
                Some("2026-11-17"),
                true,
                Some("1000"),
            ),
            rec(
                " eip155:2424 ",
                Some(&payer_padded),
                Some("2026-11-17"),
                true,
                Some(" 2500 "),
            ),
            rec(
                "eip155:1",
                Some(&payer),
                Some("2026-11-18"),
                true,
                Some("7"),
            ),
            // Failed settlements are counted but never summed.
            rec("eip155:1", None, None, false, Some("999")),
            rec(
                "eip155:2424",
                Some(&other_payer),
                Some("bad"),
                true,
                Some("nope"),
            ),
        ];
        let summary = summarize(&records);

        assert_eq!(summary.total.count, 5);
        assert_eq!(summary.total.succeeded, 4);
        assert_eq!(summary.total.failed, 1);
        assert_eq!(summary.total.amount_atomic, 3507);
        assert_eq!(summary.total.amount_unavailable, 1);

        // The payer spellings are one identity, so this is one group — not
        // three groups holding fractions of the money each.
        assert_eq!(summary.by_payer[&payer].count, 3);
        assert_eq!(summary.by_payer[&payer].amount_atomic, 3507);

        assert_partitions("network", &summary.by_network, &summary.total);
        assert_partitions("payer", &summary.by_payer, &summary.total);
        assert_partitions("day", &summary.by_day, &summary.total);
    }
}
