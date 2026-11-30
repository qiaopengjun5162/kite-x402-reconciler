//! Exit-status policy for gating unattended runs on reconciliation findings.
//!
//! A reconciler usually runs without a human watching: a cron job or a CI step
//! wants the report artifact **and** a non-zero exit status when the ledger is
//! not clean. [`FailOn`] expresses that threshold once, so `validate`,
//! `duplicates` and `report` cannot drift apart in how strict they are.

use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::validate::ValidationReport;

/// Lowest finding severity that makes a run fail.
///
/// Ordering matters: `None < Error < Warning`. `validate --strict` uses
/// [`Ord::max`] to raise the configured threshold to at least [`FailOn::Error`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum FailOn {
    /// Never fail; findings stay informational.
    #[default]
    None,
    /// Fail when at least one error-severity finding exists.
    Error,
    /// Fail on errors or warnings.
    Warning,
}

impl FailOn {
    /// Accepted command-line values, in help order.
    pub const POSSIBLE_VALUES: [&'static str; 3] = ["none", "error", "warning"];

    /// True when `report` holds a finding at or above this threshold.
    #[must_use]
    pub fn violated(self, report: &ValidationReport) -> bool {
        self.violated_counts(report.errors, report.warnings)
    }

    /// Same rule as [`Self::violated`], for reports that count findings
    /// themselves.
    ///
    /// `reconcile` produces a [`LedgerDiff`](crate::diff::LedgerDiff) rather
    /// than a [`ValidationReport`], but it must honour the same `--fail-on`
    /// contract: one threshold, one meaning of "dirty", across every command.
    #[must_use]
    pub fn violated_counts(self, errors: usize, warnings: usize) -> bool {
        match self {
            Self::None => false,
            Self::Error => errors > 0,
            Self::Warning => errors > 0 || warnings > 0,
        }
    }

    /// The threshold name, for the message printed when the gate trips.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }

    /// Combine the threshold a reviewer signed off on with a command-line
    /// override.
    ///
    /// The policy artifact carries the strictness that was reviewed and
    /// committed; `--fail-on` is a per-invocation convenience. Letting the
    /// flag *relax* the artifact would reopen the exact hole the artifact
    /// exists to close — two invocations of the same ledger judged by two
    /// different rules, with nothing in the repository recording the looser
    /// one. So an override may tighten the gate and is refused when it would
    /// weaken it.
    ///
    /// `explicit` is `None` when the flag was not passed; the reviewed value
    /// then applies unchanged.
    pub fn resolve(reviewed: Self, explicit: Option<Self>) -> Result<Self, String> {
        match explicit {
            None => Ok(reviewed),
            Some(level) if level >= reviewed => Ok(level),
            Some(level) => Err(format!(
                "policy requires --fail-on at least {}; refusing {} because it would \
                 relax a reviewed threshold",
                reviewed.as_str(),
                level.as_str()
            )),
        }
    }
}

impl FromStr for FailOn {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "none" => Ok(Self::None),
            "error" => Ok(Self::Error),
            "warning" => Ok(Self::Warning),
            other => Err(format!(
                "invalid fail-on level {other:?}; expected one of {}",
                Self::POSSIBLE_VALUES.join(", ")
            )),
        }
    }
}

/// Serialize as the same word the CLI accepts (`"warning"`), so a policy file
/// and a report never spell one threshold two ways.
impl Serialize for FailOn {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for FailOn {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::{Issue, Severity};

    fn report(errors: usize, warnings: usize) -> ValidationReport {
        let mut issues = Vec::new();
        for _ in 0..errors {
            issues.push(Issue {
                index: 0,
                code: "invalid-network",
                severity: Severity::Error,
                message: "x".into(),
            });
        }
        for _ in 0..warnings {
            issues.push(Issue {
                index: 0,
                code: "zero-amount",
                severity: Severity::Warning,
                message: "x".into(),
            });
        }
        ValidationReport::from_issues(0, issues)
    }

    #[test]
    fn none_never_trips() {
        assert!(!FailOn::None.violated(&report(0, 0)));
        assert!(!FailOn::None.violated(&report(3, 4)));
    }

    #[test]
    fn error_ignores_warnings() {
        assert!(!FailOn::Error.violated(&report(0, 5)));
        assert!(FailOn::Error.violated(&report(1, 0)));
    }

    #[test]
    fn warning_trips_on_either_kind() {
        assert!(!FailOn::Warning.violated(&report(0, 0)));
        assert!(FailOn::Warning.violated(&report(0, 1)));
        assert!(FailOn::Warning.violated(&report(1, 0)));
    }

    #[test]
    fn parse_accepts_exactly_the_documented_values() {
        assert_eq!("none".parse::<FailOn>(), Ok(FailOn::None));
        assert_eq!("error".parse::<FailOn>(), Ok(FailOn::Error));
        assert_eq!("warning".parse::<FailOn>(), Ok(FailOn::Warning));

        let err = "ERROR".parse::<FailOn>().unwrap_err();
        assert!(err.contains("none, error, warning"), "{err}");
    }

    #[test]
    fn threshold_names_match_the_cli_values() {
        // `as_str` is printed in the "gate failed (--fail-on ...)" message, so
        // it must be the same word the user typed and the same word
        // `FromStr` accepts. Mutation testing showed nothing asserted it.
        assert_eq!(FailOn::None.as_str(), "none");
        assert_eq!(FailOn::Error.as_str(), "error");
        assert_eq!(FailOn::Warning.as_str(), "warning");
        for level in [FailOn::None, FailOn::Error, FailOn::Warning] {
            assert_eq!(level.as_str().parse::<FailOn>(), Ok(level));
        }
    }

    #[test]
    fn strict_can_only_raise_the_threshold() {
        // Mirrors the `validate --strict` rule: never silently relax.
        assert_eq!(FailOn::None.max(FailOn::Error), FailOn::Error);
        assert_eq!(FailOn::Warning.max(FailOn::Error), FailOn::Warning);
    }

    #[test]
    fn resolve_keeps_the_reviewed_threshold_when_the_flag_is_absent() {
        for reviewed in [FailOn::None, FailOn::Error, FailOn::Warning] {
            assert_eq!(FailOn::resolve(reviewed, None), Ok(reviewed));
        }
    }

    #[test]
    fn resolve_accepts_a_tighter_flag() {
        assert_eq!(
            FailOn::resolve(FailOn::None, Some(FailOn::Warning)),
            Ok(FailOn::Warning)
        );
        assert_eq!(
            FailOn::resolve(FailOn::Error, Some(FailOn::Error)),
            Ok(FailOn::Error)
        );
        assert_eq!(
            FailOn::resolve(FailOn::Error, Some(FailOn::Warning)),
            Ok(FailOn::Warning)
        );
    }

    #[test]
    fn resolve_refuses_to_relax_the_reviewed_threshold() {
        // A policy exists so that "clean" cannot be redefined by whoever runs
        // the command; a looser flag must be an error, not a silent override.
        let err = FailOn::resolve(FailOn::Warning, Some(FailOn::None)).unwrap_err();
        assert!(err.contains("at least warning"), "{err}");
        assert!(err.contains("refusing none"), "{err}");
        assert!(FailOn::resolve(FailOn::Error, Some(FailOn::None)).is_err());
    }

    #[test]
    fn fail_on_round_trips_through_json_as_the_cli_word() {
        for level in [FailOn::None, FailOn::Error, FailOn::Warning] {
            let json = serde_json::to_string(&level).unwrap();
            assert_eq!(json, format!("\"{}\"", level.as_str()));
            assert_eq!(serde_json::from_str::<FailOn>(&json).unwrap(), level);
        }
    }

    #[test]
    fn fail_on_deserialization_reuses_the_cli_error_message() {
        let err = serde_json::from_str::<FailOn>("\"ERROR\"").unwrap_err();
        assert!(err.to_string().contains("none, error, warning"), "{err}");
    }
}
