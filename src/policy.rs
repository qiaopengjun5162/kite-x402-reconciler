//! Audit policy as a reviewable artifact.
//!
//! The question "is this ledger clean?" has two halves. The structural half —
//! is the hash well formed, does the nonce repeat, do the two ledgers agree —
//! is code. The judgement half — which chains are in scope, how serious each
//! finding is, what counts as clean enough to let an unattended run pass — is
//! *platform will*, and it changes for reasons that have nothing to do with
//! the validator: a new chain goes live, an auditor decides a short/mock hash
//! is acceptable in staging but not in production.
//!
//! Keeping that will in a shell wrapper or a per-invocation `--fail-on` means
//! the same ledger can be judged two ways with nothing in the repository
//! recording the looser rule, and a reviewer cannot see what was in force.
//! This module makes it a single JSON document under version control with an
//! identity derived from its content:
//!
//! - **One source of truth.** `networks`, `rules` and `gate` live in the file,
//!   not in flags or environment variables. `--fail-on` may tighten a reviewed
//!   threshold, never relax it (see [`FailOn::resolve`]).
//! - **Static load, no ambient state.** [`Policy::load`] reads exactly one
//!   document and checks it against compile-time facts (the issue-code
//!   registry, the CAIP-2 grammar). It never reads the clock, the network, or
//!   another file, so a policy that loads before a deploy also loads on a
//!   running instance.
//! - **Content-addressed.** [`Policy::digest`] hashes the *canonical* form, so
//!   re-indenting the file or reordering its keys does not change the identity
//!   — only a change of meaning does. Every report records the digest it was
//!   judged under ([`PolicyProvenance`]).
//! - **No silent typos.** A rule naming an unknown issue code is an error at
//!   load time. A rule that quietly never fires is worse than no rule: the
//!   operator believes a check is being enforced.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::gate::FailOn;
use crate::model::{NetworkId, SettlementRecord};
use crate::validate::{
    builtin_severity, known_codes, validate_all, Issue, Severity, ValidationReport,
    NETWORK_NOT_ALLOWED,
};

/// Schema version this build understands.
///
/// A policy written for another version is refused rather than partially
/// applied: silently ignoring a field this build does not know would be the
/// same failure mode as a rule whose code is misspelled.
pub const SCHEMA_VERSION: u32 = 1;

/// What a policy says about one issue code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Rule {
    /// Promote (or keep) the finding as an error.
    Error,
    /// Demote (or keep) the finding as a warning.
    Warning,
    /// Suppress the finding entirely.
    Off,
}

/// The gate a policy asks unattended runs to use by default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    /// Threshold applied when the command line does not ask for a stricter one.
    #[serde(default)]
    pub fail_on: FailOn,
}

/// One reviewable audit policy.
///
/// Deserialization is strict (`deny_unknown_fields`): a misspelled key is a
/// load error, because the alternative — a policy that looks like it changes
/// something and does not — is the failure this type exists to prevent.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// Schema version; must equal [`SCHEMA_VERSION`].
    pub version: u32,
    /// CAIP-2 networks in scope. Empty means "any network of valid shape",
    /// which is the behaviour of a run without a policy.
    #[serde(default)]
    pub networks: Vec<String>,
    /// Per-issue-code severity overrides, keyed by the code the report prints.
    #[serde(default, deserialize_with = "deserialize_rules")]
    pub rules: BTreeMap<String, Rule>,
    /// Default gate for unattended runs.
    #[serde(default)]
    pub gate: Gate,
}

/// Deserialize `rules` while refusing a code that appears more than once.
///
/// A plain `BTreeMap` deserializer, like most JSON readers, resolves a
/// duplicated object key last-one-wins. For the reviewed artifact that is a
/// silent rewrite: a file that opens with `"zero-amount": "error"` and later
/// repeats the key as `"off"` loads as `off`, and the canonical document
/// printed by `policy show` never shows the discarded rule. Unknown codes and
/// duplicated network entries are load errors, so a duplicated rule key is
/// rejected the same way instead of depending on object key order.
fn deserialize_rules<'de, D>(deserializer: D) -> Result<BTreeMap<String, Rule>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct RulesVisitor;

    impl<'de> serde::de::Visitor<'de> for RulesVisitor {
        type Value = BTreeMap<String, Rule>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a map of issue codes to rules")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut rules = BTreeMap::new();
            while let Some(code) = map.next_key::<String>()? {
                let rule = map.next_value::<Rule>()?;
                if rules.insert(code.clone(), rule).is_some() {
                    return Err(serde::de::Error::custom(format!(
                        "duplicate rule for issue code {code:?}; list each code once"
                    )));
                }
            }
            Ok(rules)
        }
    }

    deserializer.deserialize_map(RulesVisitor)
}

impl Policy {
    /// Parse and check a policy document.
    pub fn parse(text: &str) -> Result<Self> {
        // U+FEFF (BOM) is not Unicode White_Space, so neither `trim` nor
        // serde_json removes it: a policy saved by a Windows editor would fail
        // with a syntax error at column 1. Strip it like `ingest::parse_records`
        // does; it never reaches the canonical form, so the digest is unchanged.
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let policy: Self = serde_json::from_str(text).context("invalid policy JSON")?;
        policy.check()?;
        Ok(policy)
    }

    /// Read and check a policy file.
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read policy {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid policy {}", path.display()))
    }

    /// Static, single-document checks.
    ///
    /// Everything here is a fact this build already knows, so the check is
    /// deterministic and cannot fail for an environmental reason. Cross-artifact
    /// checks (does this policy cover the networks in today's ledger?) live in
    /// [`PolicyCheck`], which is a pre-flight tool and is never on the load path.
    pub fn check(&self) -> Result<()> {
        if self.version != SCHEMA_VERSION {
            bail!(
                "unsupported policy version {} (this build understands {})",
                self.version,
                SCHEMA_VERSION
            );
        }

        for code in self.rules.keys() {
            if builtin_severity(code).is_none() {
                bail!(
                    "unknown issue code {code:?} in rules; known codes: {}",
                    known_codes().collect::<Vec<_>>().join(", ")
                );
            }
        }

        let mut seen = std::collections::BTreeSet::new();
        for network in &self.networks {
            // Normalizing on load would hide a typo in the artifact; the file
            // is meant to be the exact reviewed text, so ask for the canonical
            // spelling instead of quietly rewriting it.
            if network.trim() != network {
                bail!(
                    "network {network:?} has surrounding whitespace; write it as {:?}",
                    network.trim()
                );
            }
            if !NetworkId::new(network.as_str()).is_valid() {
                bail!("network {network:?} is not a CAIP-2 identifier (e.g. \"eip155:2424\")");
            }
            if !seen.insert(network.as_str()) {
                bail!("network {network:?} is listed more than once");
            }
        }

        Ok(())
    }

    /// The document this build actually acts on: defaults filled in, key order
    /// fixed, whitespace normalised to two-space indentation and one trailing
    /// newline — a text file, not a fragment.
    ///
    /// Same idea as canonical JSON in any config pipeline: what a reviewer
    /// compares is the meaning, not the formatting.
    #[must_use]
    pub fn canonical_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).expect("a policy always serializes");
        text.push('\n');
        text
    }

    /// The exact bytes [`Policy::canonical_json`] renders and
    /// [`Policy::digest`] hashes.
    ///
    /// One rendering, used for both, so the digest a report carries can be
    /// reproduced from what `policy show` prints — with `shasum`, not with this
    /// crate.
    fn canonical_bytes(&self) -> Vec<u8> {
        let mut bytes = serde_json::to_vec_pretty(self).expect("a policy always serializes");
        bytes.push(b'\n');
        bytes
    }

    /// Content address of this policy, as `sha256:<hex>`.
    ///
    /// Taken over the canonical bytes, so the identity changes only when the
    /// meaning changes. It is not an authentication mechanism: it names the
    /// rules a report was judged under, which is what makes an audit
    /// reproducible.
    #[must_use]
    pub fn digest(&self) -> String {
        sha256_tag(&self.canonical_bytes())
    }

    /// True when `network` (already trimmed) is in scope. An empty allowlist
    /// means every valid network is.
    #[must_use]
    pub fn allows_network(&self, network: &str) -> bool {
        self.networks.is_empty() || self.networks.iter().any(|allowed| allowed == network)
    }

    /// The rule for `code`, if the policy overrides it.
    #[must_use]
    pub fn rule_for(&self, code: &str) -> Option<Rule> {
        self.rules.get(code).copied()
    }

    /// Findings the allowlist adds for records outside its scope.
    ///
    /// Both [`Policy::apply`] and [`PolicyCheck::new`] need this exact set: the
    /// former to add it before overrides, the latter to count what a rule
    /// silences. Generating it in one place keeps a preview from disagreeing
    /// with the judgement it previews.
    fn allowlist_findings(&self, records: &[SettlementRecord]) -> Vec<Issue> {
        if self.networks.is_empty() {
            return Vec::new();
        }
        records
            .iter()
            .enumerate()
            .filter_map(|(index, record)| {
                let network = record.network_id();
                // A malformed network is already an `invalid-network` error;
                // membership in a list of valid identifiers is not a question
                // that can be asked of it.
                if !network.is_valid() || self.allows_network(network.as_str()) {
                    return None;
                }
                Some(Issue {
                    index,
                    code: NETWORK_NOT_ALLOWED,
                    severity: Severity::Error,
                    message: format!("network {network} is not in the policy allowlist"),
                })
            })
            .collect()
    }

    /// Apply this policy to an already-validated report.
    ///
    /// Three things happen, in this order:
    ///
    /// 1. settlements whose network is outside the allowlist gain a
    ///    [`NETWORK_NOT_ALLOWED`] error — added before overrides so the policy
    ///    can retune that code like any other;
    /// 2. every finding is promoted, demoted or suppressed per `rules`;
    /// 3. severity counters are recomputed from the surviving findings, through
    ///    the same constructor the validator uses, so the counts can never
    ///    disagree with the list.
    #[must_use]
    pub fn apply(
        &self,
        records: &[SettlementRecord],
        report: ValidationReport,
    ) -> ValidationReport {
        let checked = report.checked;
        let provenance = report.policy;
        let mut issues = report.issues;

        let allowlist = self.allowlist_findings(records);
        if !allowlist.is_empty() {
            issues.extend(allowlist);
            // Stable sort by record index: the findings stay in ledger order,
            // and an added finding lands next to the record it belongs to.
            issues.sort_by_key(|issue| issue.index);
        }

        let issues = issues
            .into_iter()
            .filter_map(|mut issue| match self.rule_for(issue.code) {
                Some(Rule::Off) => None,
                Some(Rule::Error) => {
                    issue.severity = Severity::Error;
                    Some(issue)
                }
                Some(Rule::Warning) => {
                    issue.severity = Severity::Warning;
                    Some(issue)
                }
                None => Some(issue),
            })
            .collect();

        ValidationReport::from_issues(checked, issues).with_policy(provenance)
    }

    /// The identity block a report carries for this policy.
    #[must_use]
    pub fn provenance(&self, source: Option<&Path>, gate: FailOn) -> PolicyProvenance {
        PolicyProvenance {
            digest: self.digest(),
            gate,
            source: source.map(|path| path.display().to_string()),
        }
    }
}

/// Which policy judged an artifact, and with what gate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PolicyProvenance {
    /// Content address of the policy document.
    pub digest: String,
    /// Effective threshold for this run (policy value, possibly tightened on
    /// the command line).
    pub gate: FailOn,
    /// File the policy was read from, when it came from one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Validate a ledger under an optional policy.
///
/// Every command funnels through here so a report can never carry findings
/// from one policy and a digest from another — the two are attached in the same
/// function that computes them.
#[must_use]
pub fn evaluate(
    policy: Option<&Policy>,
    records: &[SettlementRecord],
    gate: FailOn,
    source: Option<&Path>,
) -> ValidationReport {
    let report = validate_all(records);
    match policy {
        Some(policy) => policy
            .apply(records, report)
            .with_policy(Some(policy.provenance(source, gate))),
        None => report,
    }
}

/// What a policy would do to a real ledger, before it is committed.
///
/// This is the pre-flight half of the policy lifecycle: [`Policy::load`] proves
/// the document is well formed, and this proves it does not silently swallow
/// the findings an operator is relying on. It is deliberately *not* part of the
/// load path — it needs a second artifact (the ledger) and must never be able to
/// stop a running instance from starting.
#[derive(Clone, Debug, Serialize)]
pub struct PolicyCheck {
    /// Content address of the policy under test.
    pub digest: String,
    /// Gate the policy asks for.
    pub gate: FailOn,
    /// Records in the ledger the preview ran against.
    pub checked: usize,
    /// Findings without the policy.
    pub without_policy: Counts,
    /// Findings with the policy applied.
    pub with_policy: Counts,
    /// Findings the policy suppresses outright, by count.
    pub silenced: usize,
    /// True when the ledger would fail the policy's own gate.
    pub fails_gate: bool,
}

/// Error and warning counts, for [`PolicyCheck`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Counts {
    /// Error-severity findings.
    pub errors: usize,
    /// Warning-severity findings.
    pub warnings: usize,
}

impl Counts {
    fn of(report: &ValidationReport) -> Self {
        Self {
            errors: report.errors,
            warnings: report.warnings,
        }
    }
}

impl PolicyCheck {
    /// Preview `policy` against `records`.
    #[must_use]
    pub fn new(policy: &Policy, records: &[SettlementRecord], gate: FailOn) -> Self {
        let plain = validate_all(records);
        let judged = policy.apply(records, plain.clone());
        // Count actual suppressions rather than a net difference: a policy that
        // silences one finding and adds another nets to zero but is not a
        // no-op, and the operator needs to see the first number. Both sets of
        // findings matter here — the validator's *and* the ones the allowlist
        // adds after validation — because a rule can silence either.
        let silenced = plain
            .issues
            .iter()
            .chain(policy.allowlist_findings(records).iter())
            .filter(|issue| policy.rule_for(issue.code) == Some(Rule::Off))
            .count();
        Self {
            digest: policy.digest(),
            gate,
            checked: plain.checked,
            without_policy: Counts::of(&plain),
            with_policy: Counts::of(&judged),
            silenced,
            fails_gate: gate.violated(&judged),
        }
    }

    /// Human-readable preview.
    #[must_use]
    pub fn render_text(&self) -> String {
        format!(
            "policy    {}\ngate      {}\nledger    {} record(s)\n\
             without   {} error(s), {} warning(s)\nwith      {} error(s), {} warning(s) ({} silenced)\n\
             verdict   {}\n",
            self.digest,
            self.gate.as_str(),
            self.checked,
            self.without_policy.errors,
            self.without_policy.warnings,
            self.with_policy.errors,
            self.with_policy.warnings,
            self.silenced,
            if self.fails_gate {
                "dirty under this policy"
            } else {
                "clean under this policy"
            }
        )
    }
}

/// Lowercase hex, for a digest the operator can compare with `sha256sum`.
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
    }
    out
}

/// `sha256:<lowercase hex>` of `bytes` — the one spelling of a digest in this
/// crate, so a policy and a changeset cannot end up looking different.
pub(crate) fn sha256_tag(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("sha256:{}", hex(&hasher.finalize()))
}

/// Path plus canonical form, for the `policy show` human header.
#[must_use]
pub fn describe(policy: &Policy, source: Option<&Path>) -> String {
    let mut line = format!("policy {}", policy.digest());
    if let Some(source) = source {
        line.push_str(&format!(
            "  ({})",
            crate::report::text_field(&source.display().to_string())
        ));
    }
    line.push('\n');
    line.push_str(&policy.canonical_json());
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::validate_all;

    /// A policy that only states its schema version: every list empty, gate
    /// `none` — the same judgement as a run without a policy.
    const MINIMAL: &str = r#"{"version": 1}"#;

    fn parse(text: &str) -> Policy {
        Policy::parse(text).expect("policy should parse")
    }

    fn tx(seed: char) -> String {
        format!("0x{}", seed.to_string().repeat(64))
    }

    /// A clean settlement, built through the wire shape so the test does not
    /// drift from the facilitator's field names.
    fn record(transaction: &str, network: &str) -> SettlementRecord {
        serde_json::from_str(&format!(
            r#"{{"success":true,"transaction":"{transaction}","network":"{network}"}}"#
        ))
        .expect("record fixture is valid")
    }

    fn judged(policy: &Policy, records: &[SettlementRecord]) -> ValidationReport {
        policy.apply(records, validate_all(records))
    }

    #[test]
    fn parse_fills_every_default() {
        let policy = parse(MINIMAL);
        assert_eq!(policy.version, SCHEMA_VERSION);
        assert!(policy.networks.is_empty());
        assert!(policy.rules.is_empty());
        assert_eq!(policy.gate.fail_on, FailOn::None);
        // The canonical form shows the defaults, so a reviewer sees the rule
        // that is actually in force rather than the one that was typed.
        let canonical = policy.canonical_json();
        assert!(canonical.contains("\"networks\": []"), "{canonical}");
        assert!(canonical.contains("\"fail_on\": \"none\""), "{canonical}");
    }

    #[test]
    fn a_utf8_bom_does_not_hide_the_policy() {
        // Policy files are hand-edited and committed; Windows Notepad and
        // PowerShell `Out-File` save JSON with a leading U+FEFF. `str::trim()`
        // does not remove it (not White_Space) and serde_json rejects it at
        // column 1, so the policy failed to load with a misleading syntax
        // error. The BOM must be stripped before parsing, and must not change
        // the digest: it is not part of the meaning.
        let plain = r#"{"version":1,"networks":["eip155:2424"],"gate":{"fail_on":"error"}}"#;
        let with_bom = format!("\u{FEFF}{plain}");
        let parsed = Policy::parse(&with_bom).expect("a BOM is not part of the policy");
        assert_eq!(parsed.digest(), parse(plain).digest());

        let dir = std::env::temp_dir();
        let path = dir.join(format!("kite-policy-bom-{}.json", std::process::id()));
        std::fs::write(&path, &with_bom).unwrap();
        let loaded = Policy::load(&path).expect("a BOM-prefixed policy file loads");
        std::fs::remove_file(&path).ok();
        assert_eq!(loaded.digest(), parse(plain).digest());
    }

    #[test]
    fn a_multiline_path_cannot_forge_a_policy_line() {
        // `report`'s text views escape external strings so one ledger field
        // cannot forge a `Records:` or `WARNING:` line. `policy show` printed
        // the source path verbatim in its one-line header, so a path with a
        // newline followed by `policy sha256:0000…` produced a second, forged
        // policy identity line in the very same artifact.
        let policy = parse(MINIMAL);
        let forged = format!("/tmp/policy.json\npolicy sha256:{}", "0".repeat(64));
        let text = describe(&policy, Some(Path::new(&forged)));
        assert_eq!(
            text.lines()
                .filter(|line| line.starts_with("policy "))
                .count(),
            1,
            "exactly one policy header line may exist:\n{text}"
        );
        assert!(
            !text
                .lines()
                .any(|line| line.starts_with(&format!("policy sha256:{}", "0".repeat(64)))),
            "a path must not forge a policy identity line:\n{text}"
        );
        assert!(
            text.contains("\\n"),
            "the newline must be shown as an escape, not dropped:\n{text}"
        );
    }

    #[test]
    fn a_duplicated_rule_key_is_rejected_instead_of_last_wins() {
        // A JSON object cannot honestly state two rules for one code. A map
        // deserializer resolves the duplicate last-one-wins, so a reviewed file
        // that opens with `"zero-amount": "error"` and ends with the same key
        // as `"off"` would load as `off` while `policy show` printed only the
        // survivor — no reader could see which rule was discarded. The same
        // hazard as a misspelled code, so it is a load error naming the code.
        for text in [
            r#"{"version":1,"rules":{"zero-amount":"error","zero-amount":"off"}}"#,
            r#"{"version":1,"rules":{"zero-amount":"off","zero-amount":"off"}}"#,
        ] {
            let err = Policy::parse(text).expect_err("a duplicate rule key must not load");
            let message = format!("{err:#}");
            assert!(
                message.contains("duplicate rule") && message.contains("zero-amount"),
                "{message}"
            );
        }

        // Distinct codes still load, and the canonical form keeps both rules.
        let policy =
            parse(r#"{"version":1,"rules":{"zero-amount":"error","invalid-network":"warning"}}"#);
        assert_eq!(policy.rule_for("zero-amount"), Some(Rule::Error));
        assert_eq!(policy.rule_for("invalid-network"), Some(Rule::Warning));
    }

    #[test]
    fn rules_must_be_a_map_and_the_error_names_what_was_expected() {
        // `deserialize_rules` owns the `expecting` message. Mutation testing
        // showed nothing reached the non-map branch, so a type confusion like
        // `"rules": []` could regress to a generic error that does not tell the
        // operator what shape the field accepts.
        let err = Policy::parse(r#"{"version":1,"rules":[]}"#)
            .expect_err("a rule list is not a rule map");
        let message = format!("{err:#}");
        assert!(
            message.contains("a map of issue codes to rules"),
            "{message}"
        );
    }

    #[test]
    fn digest_ignores_formatting_and_tracks_meaning() {
        let compact = parse(
            r#"{"version":1,"networks":["eip155:2424"],"rules":{"zero-amount":"off"},"gate":{"fail_on":"warning"}}"#,
        );
        let verbose = parse(
            r#"
            {
              "gate": { "fail_on": "warning" },
              "rules": { "zero-amount": "off" },
              "networks": ["eip155:2424"],
              "version": 1
            }
            "#,
        );
        assert_eq!(
            compact.digest(),
            verbose.digest(),
            "key order and whitespace are not part of the meaning"
        );

        let retuned = parse(
            r#"{"version":1,"networks":["eip155:2424"],"rules":{"zero-amount":"error"},"gate":{"fail_on":"warning"}}"#,
        );
        assert_ne!(compact.digest(), retuned.digest());
    }

    #[test]
    fn digest_is_a_sha256_of_the_bytes_policy_show_prints() {
        // Pinned so an accidental change to the canonical form — a new default
        // field, a renamed key, an indentation change — cannot silently
        // re-identify every policy that is already recorded in past reports.
        // Reproducible outside this crate: `policy show` prints this document
        // after its header line, and
        //
        //   kite-x402-reconciler policy show p.json | tail -n +2 | shasum -a 256
        //
        // gives the same value.
        let policy = parse(r#"{"version":1,"networks":["eip155:2424"]}"#);
        assert_eq!(
            policy.digest(),
            "sha256:c47b10dcf2ccf8bc43357dadfa1f8933150e65a127d932550925d218e203fcb3"
        );
        assert_eq!(policy.digest().len(), "sha256:".len() + 64);
        assert!(policy
            .digest()
            .trim_start_matches("sha256:")
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));

        // One rendering, not two: the bytes that are hashed are the bytes that
        // are printed, which is the only reason the shell recipe above works.
        let mut hasher = Sha256::new();
        hasher.update(policy.canonical_json().as_bytes());
        assert_eq!(
            format!("sha256:{}", hex(&hasher.finalize())),
            policy.digest(),
            "the digest must cover exactly the canonical form the CLI prints"
        );
    }

    #[test]
    fn unknown_rule_codes_are_rejected_instead_of_ignored() {
        // A rule that never fires is worse than no rule: the operator believes
        // the check is being enforced. The typo must be an error at load time.
        let err = Policy::parse(r#"{"version":1,"rules":{"zero-amounts":"off"}}"#)
            .expect_err("an unknown code must not load");
        let text = format!("{err:#}");
        assert!(text.contains("zero-amounts"), "{text}");
        assert!(text.contains("known codes"), "{text}");

        // And it must actually list them: a message ending at "known codes:"
        // leaves the operator to guess, which is how a typo survives review.
        // Checking the list itself rather than the whole message matters —
        // the rejected code is `zero-amounts`, so a bare `contains("zero-amount")`
        // is satisfied by the input and would pass on an empty list.
        let listed = text
            .split_once("known codes:")
            .expect("the message must introduce the list")
            .1;
        for code in known_codes() {
            assert!(
                listed.contains(code),
                "the message must list {code:?} so the typo is fixable: {text}"
            );
        }
    }

    #[test]
    fn unknown_fields_are_rejected() {
        // `deny_unknown_fields` is what keeps a policy from looking like it
        // changes something while the tool ignores it.
        let top = Policy::parse(r#"{"version":1,"network":["eip155:1"]}"#).unwrap_err();
        assert!(format!("{top:#}").contains("unknown field"), "{top:#}");

        let gate =
            Policy::parse(r#"{"version":1,"gate":{"fail_on":"error","strict":true}}"#).unwrap_err();
        assert!(format!("{gate:#}").contains("unknown field"), "{gate:#}");
    }

    #[test]
    fn version_must_match_the_build() {
        let err = Policy::parse(r#"{"version":2}"#).unwrap_err();
        assert!(
            format!("{err:#}").contains("unsupported policy version 2"),
            "{err:#}"
        );

        let missing = Policy::parse(r#"{"networks":[]}"#).unwrap_err();
        assert!(format!("{missing:#}").contains("version"), "{missing:#}");
    }

    #[test]
    fn gate_values_are_the_cli_words() {
        let policy = parse(r#"{"version":1,"gate":{"fail_on":"warning"}}"#);
        assert_eq!(policy.gate.fail_on, FailOn::Warning);

        let err = Policy::parse(r#"{"version":1,"gate":{"fail_on":"warn"}}"#).unwrap_err();
        assert!(
            format!("{err:#}").contains("none, error, warning"),
            "{err:#}"
        );
    }

    #[test]
    fn network_entries_must_be_canonical_and_unique() {
        let padded = Policy::parse(r#"{"version":1,"networks":[" eip155:2424"]}"#).unwrap_err();
        assert!(
            format!("{padded:#}").contains("surrounding whitespace"),
            "{padded:#}"
        );

        let malformed = Policy::parse(r#"{"version":1,"networks":["not-caip2"]}"#).unwrap_err();
        assert!(
            format!("{malformed:#}").contains("not a CAIP-2 identifier"),
            "{malformed:#}"
        );

        let twice =
            Policy::parse(r#"{"version":1,"networks":["eip155:2424","eip155:2424"]}"#).unwrap_err();
        assert!(format!("{twice:#}").contains("more than once"), "{twice:#}");
    }

    #[test]
    fn rules_suppress_findings_and_recount() {
        let records = crate::sample_records();
        let plain = validate_all(&records);
        assert_eq!((plain.errors, plain.warnings), (2, 0));

        let policy = parse(r#"{"version":1,"rules":{"duplicate-transaction":"off"}}"#);
        let report = judged(&policy, &records);
        assert!(
            !report
                .issues
                .iter()
                .any(|issue| issue.code == "duplicate-transaction"),
            "an `off` rule must remove the finding"
        );
        assert_eq!(report.issues.len(), 1, "the replayed nonce still fires");
        assert_eq!((report.errors, report.warnings), (1, 0));
        assert_eq!(report.checked, 4, "suppression does not skip records");
    }

    #[test]
    fn rules_promote_and_demote() {
        let mut with_reason = record(&tx('a'), "eip155:2424");
        with_reason.error_reason = Some("leftover".into());
        let plain = validate_all(&[with_reason.clone()]);
        assert_eq!((plain.errors, plain.warnings), (0, 1));

        let promoted = parse(r#"{"version":1,"rules":{"success-with-reason":"error"}}"#)
            .apply(&[with_reason.clone()], plain.clone());
        assert_eq!((promoted.errors, promoted.warnings), (1, 0));

        let demoted = parse(r#"{"version":1,"rules":{"success-with-reason":"warning"}}"#)
            .apply(&[with_reason], plain);
        assert_eq!((demoted.errors, demoted.warnings), (0, 1));

        let bad_network = record(&tx('b'), "not-caip2");
        let plain = validate_all(std::slice::from_ref(&bad_network));
        assert_eq!((plain.errors, plain.warnings), (1, 0));
        let relaxed = parse(r#"{"version":1,"rules":{"invalid-network":"warning"}}"#)
            .apply(&[bad_network], plain);
        assert_eq!((relaxed.errors, relaxed.warnings), (0, 1));
    }

    #[test]
    fn the_allowlist_flags_out_of_scope_settlements() {
        let records = vec![record(&tx('a'), "eip155:2424")];
        let policy = parse(r#"{"version":1,"networks":["eip155:1"]}"#);
        let report = judged(&policy, &records);

        assert_eq!(report.errors, 1);
        let issue = report.issues.first().expect("one finding");
        assert_eq!(issue.code, NETWORK_NOT_ALLOWED);
        assert_eq!(issue.index, 0);
        assert!(issue.message.contains("eip155:2424"), "{}", issue.message);

        // The new code is retunable like any other, so a deliberately
        // permissive staging policy can still record what it ignored.
        let silenced =
            parse(r#"{"version":1,"networks":["eip155:1"],"rules":{"network-not-allowed":"off"}}"#);
        assert_eq!(silenced.apply(&records, validate_all(&records)).errors, 0);
    }

    #[test]
    fn an_empty_allowlist_means_any_valid_network() {
        let records = vec![record(&tx('a'), "eip155:9999")];
        let report = judged(&parse(MINIMAL), &records);
        assert!(report.issues.is_empty(), "{:?}", report.issues);
    }

    #[test]
    fn an_allowlisted_network_is_accepted() {
        // The other direction of the allowlist. Without it, a predicate that
        // answers "false" for everything still passes the out-of-scope test —
        // mutation testing found exactly that, twice (`-> false` and `|| -> &&`),
        // because no test ever asked for a network that was *in* the list.
        let policy = parse(r#"{"version":1,"networks":["eip155:2424","eip155:1"]}"#);
        assert!(policy.allows_network("eip155:2424"));
        assert!(
            policy.allows_network("eip155:1"),
            "every entry counts, not just the first"
        );
        assert!(!policy.allows_network("eip155:9999"));

        let records = vec![
            record(&tx('a'), "eip155:2424"),
            record(&tx('b'), "eip155:1"),
        ];
        assert!(
            judged(&policy, &records).issues.is_empty(),
            "settlements on allowlisted networks must not gain a finding"
        );

        // An empty list is not a list that matches nothing: it means the
        // operator did not restrict networks at all.
        assert!(parse(MINIMAL).allows_network("eip155:9999"));
    }

    #[test]
    fn a_malformed_network_is_not_double_reported() {
        let records = vec![record(&tx('a'), "not-caip2")];
        let report = judged(&parse(r#"{"version":1,"networks":["eip155:1"]}"#), &records);
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.code == "invalid-network"),
            "the shape error is the useful one"
        );
        assert!(
            !report
                .issues
                .iter()
                .any(|issue| issue.code == NETWORK_NOT_ALLOWED),
            "membership cannot be decided for a network that is not CAIP-2"
        );
    }

    #[test]
    fn added_findings_land_next_to_their_record_in_stable_order() {
        let mut first = record(&tx('a'), "eip155:2424");
        first.amount = Some("0".into()); // zero-amount warning, index 0
        let second = record(&tx('b'), "eip155:2424"); // out of scope, index 1
        let policy = parse(r#"{"version":1,"networks":["eip155:1"]}"#);
        let report = judged(&policy, &[first, second]);

        let codes: Vec<_> = report.issues.iter().map(|issue| issue.code).collect();
        assert_eq!(
            codes,
            vec!["zero-amount", NETWORK_NOT_ALLOWED, NETWORK_NOT_ALLOWED],
            "existing findings keep their place; additions sort into ledger order"
        );
        assert_eq!(
            report
                .issues
                .iter()
                .map(|issue| issue.index)
                .collect::<Vec<_>>(),
            vec![0, 0, 1]
        );
    }

    #[test]
    fn evaluate_records_which_policy_judged_the_ledger() {
        let policy = parse(r#"{"version":1,"gate":{"fail_on":"warning"}}"#);
        let records = crate::sample_records();
        let report = evaluate(
            Some(&policy),
            &records,
            FailOn::Warning,
            Some(Path::new("policy.json")),
        );

        let provenance = report.policy.expect("a policy run records its identity");
        assert_eq!(provenance.digest, policy.digest());
        assert_eq!(provenance.gate, FailOn::Warning);
        assert_eq!(provenance.source.as_deref(), Some("policy.json"));
        assert_eq!(report.checked, records.len());

        let without = evaluate(None, &records, FailOn::None, None);
        assert!(without.policy.is_none(), "no policy, no identity to record");
        assert_eq!(without.errors, 2, "default severities are unchanged");
    }

    #[test]
    fn provenance_serializes_the_gate_as_the_cli_word() {
        let provenance = PolicyProvenance {
            digest: "sha256:abc".into(),
            gate: FailOn::Error,
            source: None,
        };
        let json = serde_json::to_string(&provenance).unwrap();
        assert!(json.contains("\"gate\":\"error\""), "{json}");
        assert!(
            !json.contains("source"),
            "an in-process policy has no path to name: {json}"
        );
    }

    #[test]
    fn check_previews_what_the_policy_hides() {
        let policy = parse(
            r#"{"version":1,"rules":{"duplicate-transaction":"off"},"gate":{"fail_on":"error"}}"#,
        );
        let records = crate::sample_records();
        let check = PolicyCheck::new(&policy, &records, policy.gate.fail_on);

        assert_eq!(check.checked, 4);
        assert_eq!(
            check.without_policy,
            Counts {
                errors: 2,
                warnings: 0
            }
        );
        assert_eq!(
            check.with_policy,
            Counts {
                errors: 1,
                warnings: 0
            }
        );
        assert_eq!(check.silenced, 1);
        assert!(check.fails_gate, "one error still trips --fail-on error");

        let text = check.render_text();
        for expected in ["policy    sha256:", "1 silenced", "dirty under this policy"] {
            assert!(text.contains(expected), "{text}");
        }
    }

    #[test]
    fn check_counts_suppressions_not_the_net_difference() {
        // One finding is suppressed and one is added, so the total looks
        // unchanged; the operator still needs to know a check was switched off.
        let mut zero_amount = record(&tx('a'), "eip155:2424");
        zero_amount.amount = Some("0".into());
        let records = vec![zero_amount];
        let policy =
            parse(r#"{"version":1,"networks":["eip155:1"],"rules":{"zero-amount":"off"}}"#);
        let check = PolicyCheck::new(&policy, &records, FailOn::None);

        assert_eq!(
            check.without_policy,
            Counts {
                errors: 0,
                warnings: 1
            }
        );
        assert_eq!(
            check.with_policy,
            Counts {
                errors: 1,
                warnings: 0
            }
        );
        assert_eq!(check.silenced, 1, "the suppressed warning must be reported");
        assert!(!check.fails_gate);
    }

    #[test]
    fn check_counts_allowlist_findings_that_a_rule_silences() {
        // The allowlist adds `network-not-allowed` *after* validation, and a
        // rule then suppresses it. Both counts stay at zero, so without this
        // number the preview looks like a no-op — exactly the failure mode
        // `silenced` exists to expose.
        let records = vec![record(&tx('a'), "eip155:2424")];
        let policy =
            parse(r#"{"version":1,"networks":["eip155:1"],"rules":{"network-not-allowed":"off"}}"#);
        let check = PolicyCheck::new(&policy, &records, FailOn::Error);

        assert_eq!(
            check.without_policy,
            Counts {
                errors: 0,
                warnings: 0
            }
        );
        assert_eq!(
            check.with_policy,
            Counts {
                errors: 0,
                warnings: 0
            }
        );
        assert_eq!(
            check.silenced, 1,
            "an allowlist finding suppressed by a rule must be counted"
        );
        assert!(!check.fails_gate);
    }

    #[test]
    fn a_clean_ledger_passes_its_own_gate() {
        let records = vec![record(&tx('a'), "eip155:2424")];
        let policy = parse(r#"{"version":1,"gate":{"fail_on":"warning"}}"#);
        let check = PolicyCheck::new(&policy, &records, policy.gate.fail_on);
        assert!(!check.fails_gate);
        assert!(check.render_text().contains("clean under this policy"));
    }
}
