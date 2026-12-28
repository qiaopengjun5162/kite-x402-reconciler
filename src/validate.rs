//! Validation: check settlement records for structural and semantic issues,
//! including duplicate transactions and replayed nonces.

use std::collections::{HashMap, HashSet};

use serde::{Serialize, Serializer};

use crate::model::{
    is_hex_string, looks_like_address, normalize_address, normalize_hash, normalize_nonce,
    SettlementRecord,
};
use crate::policy::PolicyProvenance;
use crate::time::parse_utc;

/// Code for a settlement whose network is outside the policy allowlist.
///
/// Declared here, beside the other codes, because a policy may retune it like
/// any other finding — but it is emitted by
/// [`Policy::apply`](crate::policy::Policy::apply), since only a policy knows
/// what the allowlist is.
pub const NETWORK_NOT_ALLOWED: &str = "network-not-allowed";

/// Code for a transaction hash that settles more than once.
pub const DUPLICATE_TRANSACTION: &str = "duplicate-transaction";

/// Code for a `(payer, nonce)` pair used more than once.
pub const DUPLICATE_NONCE: &str = "duplicate-nonce";

/// The two codes `duplicates` shows, and the reason they are constants.
///
/// That command is a *view*: it runs the full validation and then keeps only
/// these findings, so it has to name them. A literal spelled in `main.rs` would
/// be a second copy of a wire value — rename it in the registry and no test
/// fails, because the view would simply keep nothing and report every ledger as
/// free of replays. Naming them here makes that rename a compile error at the
/// one call site that filters.
pub const DUPLICATE_CODES: [&str; 2] = [DUPLICATE_TRANSACTION, DUPLICATE_NONCE];

/// Every issue code this crate can emit, with the severity it carries when no
/// policy overrides it.
///
/// This is the single registry: a policy that names a code outside this list
/// is rejected at load time instead of being silently ignored, which is how a
/// typo in a reviewed rule would otherwise turn into a check that never fires.
///
/// The severity lives here rather than in a second table because a reviewer
/// comparing two policies needs to know what a rule *replaces*: switching a
/// warning off and switching an error off are different changes, and a rule
/// entry that merely restates the built-in value is not a change at all. Two
/// parallel tables would drift, and the drift would be silent — the one failure
/// mode this registry exists to prevent.
pub const KNOWN_CODES: &[(&str, Severity)] = &[
    ("failure-without-reason", Severity::Error),
    ("success-with-reason", Severity::Warning),
    ("invalid-network", Severity::Error),
    ("missing-transaction", Severity::Error),
    ("invalid-transaction", Severity::Warning),
    ("zero-amount", Severity::Warning),
    ("invalid-amount", Severity::Error),
    ("invalid-payer", Severity::Warning),
    ("invalid-timestamp", Severity::Warning),
    (DUPLICATE_TRANSACTION, Severity::Error),
    (DUPLICATE_NONCE, Severity::Error),
    // Only a policy can emit this one, but it needs an entry all the same: with
    // no rule for it, the finding is an error, and a change that silences it
    // must be reported as a loosening.
    (NETWORK_NOT_ALLOWED, Severity::Error),
];

/// The severity every finding with `code` carries before a policy touches it,
/// or `None` when `code` is not one this crate can emit.
#[must_use]
pub fn builtin_severity(code: &str) -> Option<Severity> {
    KNOWN_CODES
        .iter()
        .find(|(name, _)| *name == code)
        .map(|(_, severity)| *severity)
}

/// Every known code, in registry order, for error messages.
pub fn known_codes() -> impl Iterator<Item = &'static str> {
    KNOWN_CODES.iter().map(|(name, _)| *name)
}

/// How serious a validation issue is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// The record is not trustworthy and should not be counted.
    Error,
    /// The record is usable but suspicious.
    Warning,
}

impl Severity {
    /// The machine word for this severity, and the only spelling any surface
    /// may use.
    ///
    /// A finding travels into four formats from one run. If JSON said
    /// `"warning"` while the CSV column said `"Warning"`, a consumer joining
    /// them would silently see two different levels — so the word is a
    /// function here, and [`Serialize`] is implemented in terms of it rather
    /// than through `#[serde(rename_all)]`, which would be a second place to
    /// edit and a second thing to keep in step.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }

    /// Upper-case label for the human table: the same word, shouted.
    ///
    /// Returned unpadded on purpose. Padding is a property of one rendering,
    /// not of a severity, and a value that differs from [`Self::as_str`] only
    /// in invisible trailing space is a trap for the next person who compares
    /// the two.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warning => "WARNING",
        }
    }
}

/// Serialize as [`Severity::as_str`], so the JSON and the CSV/HTML tags of one
/// run cannot disagree about what a level is called.
impl Serialize for Severity {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// A single validation finding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Issue {
    /// Zero-based index of the record in the input.
    pub index: usize,
    /// Stable machine-readable code, e.g. `invalid-network`.
    pub code: &'static str,
    /// Severity.
    pub severity: Severity,
    /// Human-readable explanation.
    pub message: String,
}

/// Result of validating a batch of records.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ValidationReport {
    /// Number of records checked.
    pub checked: usize,
    /// Number of error-severity findings.
    pub errors: usize,
    /// Number of warning-severity findings.
    pub warnings: usize,
    /// All findings, in input order.
    pub issues: Vec<Issue>,
    /// Which audit policy judged this ledger, when one was applied.
    ///
    /// Recorded in the artifact itself so an audit can be reproduced: the same
    /// ledger judged by a policy with a different digest is a different
    /// verdict, and the report says which one it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<PolicyProvenance>,
}

impl ValidationReport {
    /// Build a report from an already-collected issue set, counting severities
    /// in one place. Callers must not compute `errors`/`warnings` by hand.
    pub fn from_issues(checked: usize, issues: Vec<Issue>) -> Self {
        let errors = issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .count();
        let warnings = issues
            .iter()
            .filter(|issue| issue.severity == Severity::Warning)
            .count();
        Self {
            checked,
            errors,
            warnings,
            issues,
            policy: None,
        }
    }

    /// Attach (or clear) the policy provenance recorded in the artifact.
    pub fn with_policy(mut self, policy: Option<PolicyProvenance>) -> Self {
        self.policy = policy;
        self
    }

    /// Keep only the findings a narrower view wants, preserving `checked` and
    /// the policy provenance.
    ///
    /// `duplicates` is a view over validation findings, not a second
    /// validator: dropping issues by hand would silently drop the digest too,
    /// and a filtered report would then claim it was produced without a
    /// policy.
    pub fn filtered(self, mut keep: impl FnMut(&Issue) -> bool) -> Self {
        let checked = self.checked;
        let policy = self.policy;
        let issues = self
            .issues
            .into_iter()
            .filter(|issue| keep(issue))
            .collect();
        Self::from_issues(checked, issues).with_policy(policy)
    }

    fn push(&mut self, issue: Issue) {
        match issue.severity {
            Severity::Error => self.errors += 1,
            Severity::Warning => self.warnings += 1,
        }
        self.issues.push(issue);
    }

    /// True when no error-severity findings were produced.
    pub fn is_ok(&self) -> bool {
        self.errors == 0
    }
}

/// True when `value` is `0x` (or `0X`) followed by exactly `hex_len` hex digits.
/// Look like a transaction hash: `0x` followed by 64 hex digits.
fn looks_like_tx_hash(value: &str) -> bool {
    is_hex_string(value, 64)
}

/// Validate a batch of records, including cross-record duplicate detection.
pub fn validate_all(records: &[SettlementRecord]) -> ValidationReport {
    let mut report = ValidationReport {
        checked: records.len(),
        ..ValidationReport::default()
    };

    for (index, record) in records.iter().enumerate() {
        // success=false must explain why. A whitespace-only reason carries no
        // information, so it must not pass the check — trim before deciding,
        // consistent with every other identity/free-text field in the pipeline.
        let has_error_info = |value: &Option<String>| {
            value
                .as_deref()
                .is_some_and(|reason| !reason.trim().is_empty())
        };
        if !record.success
            && !has_error_info(&record.error_reason)
            && !has_error_info(&record.error_message)
        {
            report.push(Issue {
                index,
                code: "failure-without-reason",
                severity: Severity::Error,
                message: "failed settlement has no errorReason or errorMessage".into(),
            });
        }

        // success=true should not carry a failure reason (suspicious).
        if record.success
            && (has_error_info(&record.error_reason) || has_error_info(&record.error_message))
        {
            report.push(Issue {
                index,
                code: "success-with-reason",
                severity: Severity::Warning,
                message: "successful settlement carries an error reason".into(),
            });
        }

        // CAIP-2 network.
        if !record.network_id().is_valid() {
            report.push(Issue {
                index,
                code: "invalid-network",
                severity: Severity::Error,
                message: format!("invalid CAIP-2 network: {:?}", record.network),
            });
        }

        // Transaction hash present and well-formed. A failed settlement never
        // reached the chain (the same fact `reconcile` acts on when it counts
        // it in `skipped_failed`), so an empty or placeholder hash there is
        // expected rather than a missing settlement. Only a successful record
        // claims a settlement whose hash must be identifiable.
        if record.success {
            if record.transaction.trim().is_empty() {
                report.push(Issue {
                    index,
                    code: "missing-transaction",
                    severity: Severity::Error,
                    message: "transaction hash is empty".into(),
                });
            } else if !looks_like_tx_hash(record.transaction.trim()) {
                report.push(Issue {
                    index,
                    code: "invalid-transaction",
                    severity: Severity::Warning,
                    message: "transaction hash is not 0x + 64 hex digits".into(),
                });
            }
        }

        // Amount: when present, must parse as u128 and be positive on success.
        match record.amount_atomic() {
            Ok(Some(value)) => {
                if record.success && value == 0 {
                    report.push(Issue {
                        index,
                        code: "zero-amount",
                        severity: Severity::Warning,
                        message: "successful settlement has zero amount".into(),
                    });
                }
            }
            Ok(None) => {}
            Err(_) => report.push(Issue {
                index,
                code: "invalid-amount",
                severity: Severity::Error,
                message: format!("amount is not a non-negative integer: {:?}", record.amount),
            }),
        }

        // Payer address, when present. Trim for the format check, matching
        // normalize_address used by replay detection and the hash check above.
        if let Some(payer) = &record.payer {
            if !looks_like_address(payer.trim()) {
                report.push(Issue {
                    index,
                    code: "invalid-payer",
                    severity: Severity::Warning,
                    message: "payer is not 0x + 40 hex digits".into(),
                });
            }
        }

        // Timestamp, when present.
        if let Some(ts) = &record.timestamp {
            if parse_utc(ts.trim()).is_none() {
                report.push(Issue {
                    index,
                    code: "invalid-timestamp",
                    severity: Severity::Warning,
                    message: format!("timestamp is not RFC 3339: {ts:?}"),
                });
            }
        }
    }

    append_duplicate_issues(records, &mut report);
    report
}

fn append_duplicate_issues(records: &[SettlementRecord], report: &mut ValidationReport) {
    // Duplicate transaction hashes (error: a tx should settle once).
    // Use the same normalized identity as reconciliation (model::normalize_hash)
    // so that a hash written in a different case or with padding is still
    // recognized as the same settlement — otherwise this check misses exactly
    // the records that reconcile later pairs together.
    //
    // Only successful records count. A failure never settled a transaction, so
    // two failed attempts sharing a placeholder hash are not a double
    // settlement; this is the same reason `diff` skips failed records instead
    // of pairing them.
    let mut first_tx: HashMap<String, usize> = HashMap::new();
    for (index, record) in records.iter().enumerate() {
        if !record.success {
            continue;
        }
        let Some(key) = normalize_hash(&record.transaction) else {
            continue;
        };
        if let Some(first) = first_tx.insert(key, index) {
            report.push(Issue {
                index,
                code: DUPLICATE_TRANSACTION,
                severity: Severity::Error,
                message: format!(
                    "transaction repeats the record at index {first}: {:?}",
                    record.transaction
                ),
            });
        }
    }

    // Replayed nonces within the same payer (error: double-spend risk).
    // Both halves of the key are canonicalized: the payer address like any
    // other EVM address, and the nonce like any other identifier (trimmed, and
    // case-folded when it is hex). Comparing raw spellings misses replays that
    // only differ in padding or hex case, on exactly the security view meant to
    // catch them.
    //
    // A failed attempt did not consume the authorization, so retrying the same
    // `(payer, nonce)` after a failure is normal operation; only two successful
    // settlements with one nonce are a replay.
    let mut seen_nonces: HashSet<(String, String)> = HashSet::new();
    for (index, record) in records.iter().enumerate() {
        if !record.success {
            continue;
        }
        let (Some(payer), Some(nonce)) = (&record.payer, &record.nonce) else {
            continue;
        };
        let Some(payer_key) = normalize_address(payer) else {
            continue;
        };
        // A blank nonce is "no nonce", not a nonce shared by every record.
        let Some(nonce_key) = normalize_nonce(nonce) else {
            continue;
        };
        if !seen_nonces.insert((payer_key, nonce_key)) {
            report.push(Issue {
                index,
                code: DUPLICATE_NONCE,
                severity: Severity::Error,
                message: format!("payer {payer} reused nonce {nonce:?}"),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(network: &str, tx: &str, amount: Option<&str>) -> SettlementRecord {
        SettlementRecord {
            success: true,
            error_reason: None,
            error_message: None,
            payer: None,
            transaction: tx.into(),
            network: network.into(),
            amount: amount.map(str::to_owned),
            resource: None,
            timestamp: None,
            nonce: None,
        }
    }

    #[test]
    fn accepts_a_clean_record() {
        let report = validate_all(&[record(
            "eip155:2424",
            &format!("0x{}", "a".repeat(64)),
            Some("100"),
        )]);
        assert!(report.is_ok());
        assert_eq!(report.issues.len(), 0);
    }

    #[test]
    fn flags_failure_without_reason() {
        let mut r = record("eip155:1", "0x1", None);
        r.success = false;
        let report = validate_all(&[r]);
        assert!(!report.is_ok());
        assert!(report
            .issues
            .iter()
            .any(|i| i.code == "failure-without-reason"));
    }

    #[test]
    fn flags_invalid_network_and_amount() {
        let report = validate_all(&[record("not-caip2", "0x1", Some("1.5"))]);
        let codes: Vec<_> = report.issues.iter().map(|i| i.code).collect();
        assert!(codes.contains(&"invalid-network"));
        assert!(codes.contains(&"invalid-amount"));
    }

    #[test]
    fn warns_on_success_with_reason_and_zero_amount() {
        let mut r = record("eip155:1", &format!("0x{}", "d".repeat(64)), Some("0"));
        r.error_reason = Some("leftover".into());
        let report = validate_all(&[r]);
        assert!(report.is_ok());
        assert_eq!(report.warnings, 2);
    }

    #[test]
    fn network_validation_trims_padding_like_reconciliation() {
        // `reconcile` trims a CAIP-2 network before comparing two sides (see
        // diff.rs): a hand-edited export with a padded network still pairs as
        // the same chain. Validation must not flag the very records the
        // reconciler accepts, or `validate` and `reconcile` disagree about
        // the same data. Only surrounding padding is tolerated; an embedded
        // space is still rejected by `NetworkId::is_valid`.
        let padded = "  eip155:2424  ";
        let report = validate_all(&[record(padded, &format!("0x{}", "a".repeat(64)), None)]);
        assert!(
            !report.issues.iter().any(|i| i.code == "invalid-network"),
            "a padded network must validate, as reconcile trims it before comparing"
        );
        // Trimming must not widen the shape check: whitespace inside the
        // identifier is still malformed CAIP-2 and stays an error.
        let embedded = "eip 155:1";
        let report = validate_all(&[record(embedded, &format!("0x{}", "b".repeat(64)), None)]);
        assert!(
            report.issues.iter().any(|i| i.code == "invalid-network"),
            "an embedded space must still be rejected"
        );
    }

    #[test]
    fn format_checks_trim_padding_like_the_rest_of_the_pipeline() {
        // reconcile and duplicate detection both trim before comparing hashes
        // and addresses (model::normalize_hash / normalize_address). A clean
        // record padded with whitespace must not be reported as malformed —
        // otherwise validate --fail-on warning rejects a ledger that
        // reconcile considers perfectly clean.
        let mut r = record(
            "eip155:2424",
            &format!("  0x{}  ", "a".repeat(64)),
            Some("100"),
        );
        r.payer = Some(format!("  0x{}  ", "b".repeat(40)));
        let report = validate_all(&[r]);
        assert!(
            !report
                .issues
                .iter()
                .any(|i| i.code == "invalid-transaction"),
            "a padded but valid tx hash must not be flagged"
        );
        assert!(
            !report.issues.iter().any(|i| i.code == "invalid-payer"),
            "a padded but valid payer must not be flagged"
        );
    }

    #[test]
    fn malformed_identifiers_are_flagged() {
        // The neighbouring tests only assert the *absence* of a finding for a
        // well-formed value. Mutation testing showed what that misses: replacing
        // `is_hex_string` with `true` keeps every one of them green, so the
        // malformed side of the contract was never exercised. These are the
        // positive counterexamples that pin the shape checks down.
        let good_tx = format!("0x{}", "a".repeat(64));
        let cases: [(Option<String>, String, &str); 6] = [
            // (payer, transaction, expected issue code)
            (None, "0xabc".to_owned(), "invalid-transaction"),
            (None, format!("0x{}", "z".repeat(64)), "invalid-transaction"),
            (None, "a".repeat(64), "invalid-transaction"),
            (Some("0x1234".to_owned()), good_tx.clone(), "invalid-payer"),
            (
                Some(format!("0x{}", "q".repeat(40))),
                good_tx.clone(),
                "invalid-payer",
            ),
            (Some("b".repeat(40)), good_tx.clone(), "invalid-payer"),
        ];

        for (payer, transaction, expected) in cases {
            let mut r = record("eip155:2424", &transaction, Some("100"));
            r.payer = payer;
            let report = validate_all(&[r]);
            let found = report
                .issues
                .iter()
                .map(|issue| issue.code)
                .collect::<Vec<_>>();
            assert!(
                found.contains(&expected),
                "{transaction:?} must be flagged as {expected}, got {found:?}",
            );
        }

        // `0X` is an accepted prefix, and a correctly shaped identifier must not
        // be flagged: the length and character checks have to both hold, not
        // either one (a `&&` -> `||` mutant passed with length-only values).
        let mut r = record("eip155:2424", &format!("0X{}", "a".repeat(64)), Some("100"));
        r.payer = Some(format!("0X{}", "b".repeat(40)));
        let report = validate_all(&[r]);
        assert!(
            !report
                .issues
                .iter()
                .any(|i| i.code == "invalid-transaction" || i.code == "invalid-payer"),
            "an uppercase 0X identifier of the right shape must pass"
        );
    }

    #[test]
    fn a_failed_settlement_is_not_required_to_carry_a_transaction_hash() {
        // A failed SettleResponse has no on-chain transaction (README, "Two-ledger
        // reconciliation"), which is why `reconcile` skips it as `skipped_failed`.
        // Requiring a settlement hash from the same record made `validate --fail-on
        // error` exit 3 on a ledger whose only content was an expected failure.
        let mut failed = record("eip155:2424", "", None);
        failed.success = false;
        failed.error_reason = Some("insufficient_funds".into());
        let report = validate_all(&[failed]);
        assert!(
            !report
                .issues
                .iter()
                .any(|i| i.code == "missing-transaction"),
            "a failed settlement has no settlement hash to be missing: {:?}",
            report.issues
        );
        assert!(
            report.is_ok(),
            "an explained failure is not a data error: {:?}",
            report.issues
        );

        // A placeholder hash on a failure is not a settlement hash either.
        let mut placeholder = record("eip155:2424", "0x1", None);
        placeholder.success = false;
        placeholder.error_reason = Some("insufficient_funds".into());
        let report = validate_all(&[placeholder]);
        assert!(
            !report
                .issues
                .iter()
                .any(|i| i.code == "invalid-transaction"),
            "a failed settlement's placeholder hash is not a settlement hash: {:?}",
            report.issues
        );
        assert!(report.is_ok(), "{:?}", report.issues);
    }

    #[test]
    fn failed_attempts_do_not_manufacture_duplicate_settlements_or_replays() {
        // A failed settlement neither settled a transaction nor consumed its
        // nonce. Two failures sharing a placeholder hash are not a double
        // settlement, and retrying the same authorization after a failure is
        // normal operation rather than a replay.
        let payer = format!("0x{}", "c".repeat(40));
        let mut failed = record("eip155:2424", "0x1", Some("100"));
        failed.success = false;
        failed.error_reason = Some("insufficient_funds".into());
        failed.payer = Some(payer.clone());
        failed.nonce = Some("n1".into());

        let mut retry = record("eip155:2424", &format!("0x{}", "a".repeat(64)), Some("100"));
        retry.payer = Some(payer);
        retry.nonce = Some("n1".into());

        let report = validate_all(&[failed.clone(), failed, retry]);
        assert!(
            !report
                .issues
                .iter()
                .any(|i| i.code == DUPLICATE_TRANSACTION),
            "failed records never settled a transaction: {:?}",
            report.issues
        );
        assert!(
            !report.issues.iter().any(|i| i.code == DUPLICATE_NONCE),
            "a retry after a failed settlement is not a replay: {:?}",
            report.issues
        );
        assert!(
            report.is_ok(),
            "two failures plus one successful retry is a clean ledger: {:?}",
            report.issues
        );
    }

    #[test]
    fn detects_duplicate_transaction() {
        let tx = format!("0x{}", "b".repeat(64));
        let report = validate_all(&[record("eip155:1", &tx, None), record("eip155:1", &tx, None)]);
        assert!(report
            .issues
            .iter()
            .any(|i| i.code == "duplicate-transaction"));
        assert_eq!(report.errors, 1);
    }

    #[test]
    fn duplicate_detection_normalizes_hash_case_and_padding() {
        // `reconcile` normalizes hashes with trim + lowercase before pairing
        // (see diff::match_key), because hex hashes arrive from hand-edited
        // exports and mixed-case logs. Duplicate detection must apply the exact
        // same normalization or it misses the very records reconcile pairs.
        let canonical = format!("0x{}", "b".repeat(64));
        let padded_upper = format!("  {}  ", canonical.to_ascii_uppercase());
        let report = validate_all(&[
            record("eip155:1", &canonical, None),
            record("eip155:1", &padded_upper, None),
        ]);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.code == "duplicate-transaction"),
            "the same hash in different case/padding must still be a duplicate"
        );
    }

    #[test]
    fn malformed_transaction_case_is_not_folded_into_a_duplicate() {
        // `Pending` and `pending` are two opaque strings flagged as
        // `invalid-transaction`, not two spellings of one settlement. Folding
        // them would report a duplicate-transaction error that never happened.
        let report = validate_all(&[
            record("eip155:1", "Pending", None),
            record("eip155:1", "pending", None),
        ]);
        assert!(
            !report
                .issues
                .iter()
                .any(|i| i.code == "duplicate-transaction"),
            "a malformed transaction must not be case-folded into a duplicate"
        );
        assert_eq!(
            report
                .issues
                .iter()
                .filter(|i| i.code == "invalid-transaction")
                .count(),
            2
        );
    }

    #[test]
    fn detects_replayed_nonce_per_payer() {
        let payer = format!("0x{}", "c".repeat(40));
        let mut a = record("eip155:1", "0x1", None);
        a.payer = Some(payer.clone());
        a.nonce = Some("n1".into());
        let mut b = record("eip155:1", "0x2", None);
        b.payer = Some(payer);
        b.nonce = Some("n1".into());
        let report = validate_all(&[a, b]);
        assert!(report.issues.iter().any(|i| i.code == "duplicate-nonce"));
    }

    #[test]
    fn duplicate_nonce_detection_normalizes_payer_case_and_padding() {
        // An EVM address is case-insensitive hex: `0xAB..` and ` 0xab.. `
        // denote the same payer, and `looks_like_address` accepts both.
        // Replay detection must normalize the payer exactly like the
        // transaction hash, or a reused nonce slips through when the address
        // is written in a different case or with surrounding whitespace.
        let canonical = format!("0x{}", "c".repeat(40));
        let padded_upper = format!("  {}  ", canonical.to_ascii_uppercase());
        let mut a = record("eip155:1", "0x1", None);
        a.payer = Some(canonical);
        a.nonce = Some("n1".into());
        let mut b = record("eip155:1", "0x2", None);
        b.payer = Some(padded_upper);
        b.nonce = Some("n1".into());
        let report = validate_all(&[a, b]);
        assert!(
            report.issues.iter().any(|i| i.code == "duplicate-nonce"),
            "the same payer in different case/padding must still be a reused nonce"
        );
    }

    #[test]
    fn malformed_payer_case_is_not_folded_into_a_replay() {
        // An opaque nonce keeps its case because two spellings may be two
        // different authorizations. A malformed payer has no hex identity
        // either (this check flags invalid-payer), so folding "Alice" and
        // "alice" invents a replay that never happened and merges two separate
        // keys in summary.by_payer.
        let mut a = record("eip155:1", &format!("0x{}", "1".repeat(64)), Some("100"));
        a.payer = Some("Alice".into());
        a.nonce = Some("n1".into());
        let mut b = record("eip155:1", &format!("0x{}", "2".repeat(64)), Some("200"));
        b.payer = Some("alice".into());
        b.nonce = Some("n1".into());

        let report = validate_all(&[a.clone(), b.clone()]);
        assert!(
            !report.issues.iter().any(|i| i.code == "duplicate-nonce"),
            "two malformed payers in different case must not be merged into a replay"
        );
        assert_eq!(crate::reconcile::summarize(&[a, b]).by_payer.len(), 2);
    }

    #[test]
    fn duplicate_nonce_detection_normalizes_nonce_identity() {
        // A nonce reaches the tool the same way a hash does: from hand-edited
        // exports and mixed-case logs. Padding is not part of the value, and a
        // hex nonce (the EIP-3009 bytes32 form) has no case, so `0xAB..` and
        // `0xab..` are one authorization. Comparing the raw strings misses both
        // replays — on the security view that is a silent false negative.
        let payer = format!("0x{}", "c".repeat(40));

        let mut padded_a = record("eip155:1", "0x1", None);
        padded_a.payer = Some(payer.clone());
        padded_a.nonce = Some("n1".into());
        let mut padded_b = record("eip155:1", "0x2", None);
        padded_b.payer = Some(payer.clone());
        padded_b.nonce = Some("  n1  ".into());
        let report = validate_all(&[padded_a, padded_b]);
        assert!(
            report.issues.iter().any(|i| i.code == "duplicate-nonce"),
            "a padded nonce must still be recognized as the same nonce"
        );

        let mut hex_a = record("eip155:1", "0x3", None);
        hex_a.payer = Some(payer.clone());
        hex_a.nonce = Some(format!("0x{}", "AB".repeat(32)));
        let mut hex_b = record("eip155:1", "0x4", None);
        hex_b.payer = Some(payer);
        hex_b.nonce = Some(format!(" 0x{} ", "ab".repeat(32)));
        let report = validate_all(&[hex_a, hex_b]);
        assert!(
            report.issues.iter().any(|i| i.code == "duplicate-nonce"),
            "the same hex nonce in different case/padding is one replay"
        );
    }

    #[test]
    fn blank_nonce_is_absent_not_a_replay() {
        // An empty nonce carries no authorization identity, exactly like a
        // blank payer. Treating it as a key makes every pair of records that
        // omit the nonce look like a replay.
        let payer = format!("0x{}", "d".repeat(40));
        let mut a = record("eip155:1", "0x1", None);
        a.payer = Some(payer.clone());
        a.nonce = Some(String::new());
        let mut b = record("eip155:1", "0x2", None);
        b.payer = Some(payer);
        b.nonce = Some(String::new());
        let report = validate_all(&[a, b]);
        assert!(
            !report.issues.iter().any(|i| i.code == "duplicate-nonce"),
            "a blank nonce must not be treated as a reused nonce"
        );
    }

    #[test]
    fn opaque_nonce_case_stays_significant() {
        // Only hex identifiers have a case-insensitive spelling. An opaque
        // nonce (`AbC` vs `aBc`) is two different values, so folding case on
        // every nonce would invent replays that never happened.
        let payer = format!("0x{}", "e".repeat(40));
        let mut a = record("eip155:1", "0x1", None);
        a.payer = Some(payer.clone());
        a.nonce = Some("AbC".into());
        let mut b = record("eip155:1", "0x2", None);
        b.payer = Some(payer);
        b.nonce = Some("aBc".into());
        assert!(
            !validate_all(&[a, b])
                .issues
                .iter()
                .any(|i| i.code == "duplicate-nonce"),
            "opaque nonces are case-sensitive"
        );
    }

    #[test]
    fn same_nonce_different_payer_is_fine() {
        let mut a = record("eip155:1", "0x1", None);
        a.payer = Some(format!("0x{}", "1".repeat(40)));
        a.nonce = Some("n1".into());
        let mut b = record("eip155:1", "0x2", None);
        b.payer = Some(format!("0x{}", "2".repeat(40)));
        b.nonce = Some("n1".into());
        assert!(validate_all(&[a, b]).is_ok());
    }

    #[test]
    fn empty_batch_is_ok() {
        let report = validate_all(&[]);
        assert!(report.is_ok());
        assert_eq!(report.checked, 0);
    }

    #[test]
    fn blank_error_reason_is_still_no_reason_for_failure() {
        let mut failed = record("eip155:1", &format!("0x{}", "e".repeat(64)), None);
        failed.success = false;
        failed.error_reason = Some("   ".into());
        let report = validate_all(&[failed]);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.code == "failure-without-reason"),
            "a whitespace-only errorReason carries no info and must be flagged"
        );

        let mut ok = record("eip155:1", &format!("0x{}", "f".repeat(64)), Some("1"));
        ok.error_reason = Some("".into());
        let report = validate_all(&[ok]);
        assert!(
            !report
                .issues
                .iter()
                .any(|i| i.code == "success-with-reason"),
            "an empty errorReason must not be treated as a carried reason"
        );
    }

    #[test]
    fn padded_timestamp_is_not_flagged_invalid() {
        let mut r = record("eip155:1", &format!("0x{}", "c".repeat(64)), Some("1"));
        r.timestamp = Some(" 2026-11-17T10:00:00Z ".into());
        let report = validate_all(&[r]);
        assert!(
            !report.issues.iter().any(|i| i.code == "invalid-timestamp"),
            "a padded RFC 3339 timestamp must validate, like other padded fields"
        );
    }

    #[test]
    fn a_second_of_sixty_is_only_a_leap_second_at_the_end_of_the_utc_day() {
        // Pinned at the validator, not just in `time`, because this is the one
        // accepted-set change a user can see: `00:00:60Z` and `12:59:60Z` are
        // not leap seconds anywhere in the calendar; only the last second of a
        // UTC day is (`23:59:60Z`, or its equivalent under a zone offset).
        let mut leap = record("eip155:1", &format!("0x{}", "c".repeat(64)), Some("1"));
        leap.timestamp = Some("2026-11-17T23:59:60Z".into());
        let mut midday = record("eip155:1", &format!("0x{}", "d".repeat(64)), Some("1"));
        midday.timestamp = Some("2026-11-17T12:59:60Z".into());
        let mut not_leap = record("eip155:1", &format!("0x{}", "e".repeat(64)), Some("1"));
        not_leap.timestamp = Some("2026-11-17T00:00:60Z".into());

        let report = validate_all(&[leap, midday, not_leap]);
        let flagged: Vec<usize> = report
            .issues
            .iter()
            .filter(|i| i.code == "invalid-timestamp")
            .map(|i| i.index)
            .collect();
        assert_eq!(
            flagged,
            vec![1, 2],
            "only the timestamp that cannot be a leap second is flagged"
        );
    }

    #[test]
    fn the_duplicate_view_names_codes_the_registry_knows() {
        // `duplicates` filters by these names. A code that is not in the
        // registry cannot be retuned by a policy (the file is rejected), so the
        // view and the policy would disagree about which findings can be
        // silenced — the view keeps a finding a reviewed policy has no way to
        // mention.
        for code in DUPLICATE_CODES {
            assert_eq!(
                builtin_severity(code),
                Some(Severity::Error),
                "{code} must be a registered error, because `duplicates` shows it"
            );
        }
    }

    #[test]
    fn a_severity_has_one_spelling_across_formats() {
        // The same finding is rendered as JSON, as a CSV cell and as an HTML
        // tag. These words are the contract a consumer joins on, so they are
        // asserted rather than left to whichever derive happens to be in use.
        for (severity, word, label) in [
            (Severity::Error, "error", "ERROR"),
            (Severity::Warning, "warning", "WARNING"),
        ] {
            assert_eq!(severity.as_str(), word);
            assert_eq!(severity.label(), label);
            assert_eq!(
                serde_json::to_string(&severity).expect("a severity serializes"),
                format!("\"{word}\""),
                "the JSON spelling must be the same word the CSV/HTML tags use"
            );
            assert_eq!(
                label,
                word.to_ascii_uppercase(),
                "the human label must be the machine word, upper-cased"
            );
        }
    }

    #[test]
    fn the_known_code_registry_is_exactly_what_the_validator_emits() {
        // A policy is only as good as this list: a code missing from it cannot
        // be retuned (the file is rejected), and a code in it that nothing
        // emits is a rule that silently does nothing. So build one batch that
        // triggers every validator code and compare both directions.
        let tx = format!("0x{}", "a".repeat(64));
        let payer = format!("0x{}", "b".repeat(40));

        let mut everything_wrong = record("not-caip2", "", Some("1.5"));
        everything_wrong.success = false;
        everything_wrong.payer = Some("0x1234".into());
        everything_wrong.timestamp = Some("yesterday".into());

        let mut success_with_reason = record("eip155:1", "0xabc", Some("0"));
        success_with_reason.error_reason = Some("leftover".into());

        // A successful settlement claiming an empty hash is the missing-transaction
        // case; a failed record no longer emits it.
        let unidentified_success = record("eip155:1", "", None);

        let mut first = record("eip155:1", &tx, Some("1"));
        first.payer = Some(payer.clone());
        first.nonce = Some("n1".into());
        let mut replay = record("eip155:1", &tx, Some("1"));
        replay.payer = Some(payer);
        replay.nonce = Some("n1".into());

        let emitted: std::collections::BTreeMap<&str, Severity> = validate_all(&[
            everything_wrong,
            success_with_reason,
            unidentified_success,
            first,
            replay,
        ])
        .issues
        .iter()
        .map(|issue| (issue.code, issue.severity))
        .collect();

        // `network-not-allowed` is the one code only a policy can emit.
        let expected: std::collections::BTreeMap<&str, Severity> = KNOWN_CODES
            .iter()
            .filter(|(code, _)| *code != NETWORK_NOT_ALLOWED)
            .map(|(code, severity)| (*code, *severity))
            .collect();

        assert_eq!(
            emitted, expected,
            "KNOWN_CODES and the codes validate_all actually emits have drifted"
        );
    }
}
