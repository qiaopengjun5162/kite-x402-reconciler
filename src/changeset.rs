//! A policy change, computed by the tool instead of assembled by hand.
//!
//! A policy artifact answers "which rules are in force". The question a reviewer
//! is asked when one changes is narrower and harder: *does this make the audit
//! catch more, or less?* Reading two documents side by side answers that badly,
//! because the interesting part is invisible in a text diff:
//!
//! - a rule that restates the built-in severity looks like a change and is not,
//!   while *deleting* a rule looks like a no-op and silently reverts to it;
//! - `networks` is an **allowlist**. Adding a network widens what passes
//!   unremarked, so "added" means the opposite of what a reviewer expects, and
//!   an empty list means "every network", not "none";
//! - re-indenting, reordering keys, reordering the list and renaming the file
//!   are all invisible to the meaning and all visible in a diff.
//!
//! So the change is computed here, from the two documents' meaning, together
//! with an identity for the change itself ([`PolicyDiff::changeset`]).
//!
//! # What that identity covers, and what it deliberately does not
//!
//! The changeset id hashes the *change*, not the artifacts. The same delta
//! reached from two differently formatted files has one id, so re-running a
//! pipeline does not mint a second approval request competing with the first —
//! and a reviewer never has to work out whether two ids are the same question.
//!
//! Pinning the artifact is a separate question with a separate answer:
//! `--expect-digest` on the judging commands refuses to run unless the policy is
//! the exact revision a reviewer signed off on. A changeset says "this loosening
//! was approved"; the digest says "and it was applied to this file".
//!
//! # The asymmetry
//!
//! [`PolicyDiff::weakens`] is the only judgement made here, and it is
//! asymmetric on purpose: automation may tighten an audit without asking, but it
//! may never loosen one. `policy diff` exits 3 exactly when a change loosens,
//! which is what turns "a human approves loosening" from a habit into a rule a
//! pipeline can enforce.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::path::Path;

use serde::Serialize;

use crate::gate::FailOn;
use crate::policy::{sha256_tag, Policy, Rule};
use crate::validate::{builtin_severity, Severity};

/// Which way one change moves the audit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    /// The audit now catches something it used to let through.
    Tightens,
    /// The audit now lets through something it used to catch.
    Weakens,
}

/// The change as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// The two documents mean the same thing.
    Unchanged,
    /// Every change adds scrutiny.
    Tightens,
    /// Every change removes scrutiny.
    Weakens,
    /// Some of each: the audit moved sideways and needs a reader.
    Mixed,
}

impl Verdict {
    fn of(tightens: bool, weakens: bool) -> Self {
        match (tightens, weakens) {
            (false, false) => Self::Unchanged,
            (true, false) => Self::Tightens,
            (false, true) => Self::Weakens,
            (true, true) => Self::Mixed,
        }
    }

    /// The word printed in text output and serialized into JSON.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::Tightens => "tightens",
            Self::Weakens => "weakens",
            Self::Mixed => "mixed",
        }
    }

    /// True when anything at all is allowed through that used to be caught.
    #[must_use]
    pub fn loosens(self) -> bool {
        matches!(self, Self::Weakens | Self::Mixed)
    }
}

/// A change to the set of networks the audit looks at.
///
/// `effect` is never [`Verdict::Unchanged`]: a scope that did not change is
/// reported as no change at all, not as an empty one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScopeChange {
    /// The old policy listed no networks, i.e. it meant "any network".
    pub from_any: bool,
    /// The new policy lists no networks.
    pub to_any: bool,
    /// Networks that came into scope, in sorted order.
    pub added: Vec<String>,
    /// Networks that left scope, in sorted order.
    pub removed: Vec<String>,
    /// Which way the scope moved.
    pub effect: Verdict,
}

/// A change to how one issue code is judged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RuleChange {
    /// The issue code, as reported by `validate`.
    pub code: String,
    /// The rule that applied before — including the built-in one when the old
    /// document said nothing about this code.
    pub before: Rule,
    /// The rule that applies now.
    pub after: Rule,
    /// False when `before` is the built-in severity rather than a stated rule.
    pub before_explicit: bool,
    /// False when `after` is the built-in severity.
    pub after_explicit: bool,
    /// Which way this code moved.
    pub effect: Effect,
}

/// A change to the threshold unattended runs fail at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GateChange {
    /// The reviewed threshold before.
    pub before: FailOn,
    /// The reviewed threshold now.
    pub after: FailOn,
    /// Which way it moved.
    pub effect: Effect,
}

/// Everything that changes between two policies, in a stable order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Changes {
    /// The network allowlist, when it moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeChange>,
    /// Per-code severity changes, sorted by code.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<RuleChange>,
    /// The gate, when it moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateChange>,
}

impl Changes {
    /// Number of individual changes.
    ///
    /// Derived from the list rather than stored beside it, so a count can never
    /// disagree with what the reviewer is shown.
    #[must_use]
    pub fn len(&self) -> usize {
        usize::from(self.scope.is_some()) + self.rules.len() + usize::from(self.gate.is_some())
    }

    /// True when the two documents mean the same thing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many individual changes loosen the audit.
    #[must_use]
    pub fn loosening(&self) -> usize {
        let mut count = usize::from(self.scope.as_ref().is_some_and(|s| s.effect.loosens()));
        count += self
            .rules
            .iter()
            .filter(|rule| rule.effect == Effect::Weakens)
            .count();
        count += usize::from(
            self.gate
                .as_ref()
                .is_some_and(|g| g.effect == Effect::Weakens),
        );
        count
    }

    /// How many individual changes tighten it.
    #[must_use]
    pub fn tightening(&self) -> usize {
        self.len() - self.loosening()
    }

    fn verdict(&self) -> Verdict {
        Verdict::of(self.tightening() > 0, self.loosening() > 0)
    }

    /// Widen or narrow the scope, in one line.
    fn describe_scope(change: &ScopeChange) -> String {
        let effect = match change.effect {
            Verdict::Tightens => "(tighter)",
            Verdict::Weakens => "(looser)",
            Verdict::Mixed => "(mixed)",
            // `scope_change` reports "did not move" as `None`, so this arm is
            // unreachable — but printing it as unchanged is the honest fallback
            // if that ever stops being true.
            Verdict::Unchanged => "(unchanged)",
        };
        match (change.from_any, change.to_any) {
            (true, false) => format!(
                "any network -> allowlist of {}  {effect}",
                change.added.len()
            ),
            (false, true) => format!(
                "allowlist of {} -> any network  {effect}",
                change.removed.len()
            ),
            _ => {
                let mut parts: Vec<String> = Vec::new();
                for network in &change.added {
                    parts.push(format!("+ {}", crate::report::text_field(network)));
                }
                for network in &change.removed {
                    parts.push(format!("- {}", crate::report::text_field(network)));
                }
                format!("{}  {effect}", parts.join(" "))
            }
        }
    }
}

/// Two policy revisions compared by meaning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PolicyDiff {
    /// Digest of the policy in force.
    pub from: String,
    /// Digest of the proposed policy.
    pub to: String,
    /// What actually changes.
    pub changes: Changes,
    /// The change as a whole.
    pub verdict: Verdict,
    /// Content address of `changes` alone — the thing an approval names.
    pub changeset: String,
}

impl PolicyDiff {
    /// Compare two policies by what they mean.
    #[must_use]
    pub fn between(before: &Policy, after: &Policy) -> Self {
        let changes = Changes {
            scope: scope_change(before, after),
            rules: rule_changes(before, after),
            gate: gate_change(before, after),
        };
        let verdict = changes.verdict();
        Self {
            from: before.digest(),
            to: after.digest(),
            changeset: changeset_id(&changes),
            verdict,
            changes,
        }
    }

    /// True when the change lets something through that used to be caught.
    ///
    /// The one question that decides the exit status: a tightening is safe to
    /// apply unattended, a loosening is not.
    #[must_use]
    pub fn weakens(&self) -> bool {
        self.verdict.loosens()
    }

    /// Human-readable changeset, for a pull request comment or a terminal.
    #[must_use]
    pub fn render_text(&self, from: &Path, to: &Path) -> String {
        let mut out = format!(
            "changeset {}\nfrom      {}  ({})\nto        {}  ({})\nverdict   {}",
            self.changeset,
            self.from,
            crate::report::text_field(&from.display().to_string()),
            self.to,
            crate::report::text_field(&to.display().to_string()),
            self.verdict.as_str()
        );
        if !self.changes.is_empty() {
            out.push_str(&format!(
                "  ({} change(s), {} loosening)",
                self.changes.len(),
                self.changes.loosening()
            ));
        }
        out.push('\n');
        if self.changes.is_empty() {
            return out;
        }

        out.push('\n');
        if let Some(scope) = &self.changes.scope {
            out.push_str(&format!("  networks  {}\n", Changes::describe_scope(scope)));
        }
        for rule in &self.changes.rules {
            out.push_str(&format!(
                "  rule      {:<22}  {} -> {}  {}\n",
                rule.code,
                rule_label(rule.before, rule.before_explicit),
                rule_label(rule.after, rule.after_explicit),
                effect_label(rule.effect)
            ));
        }
        if let Some(gate) = &self.changes.gate {
            out.push_str(&format!(
                "  gate      fail-on {:<7} -> {}  {}\n",
                gate.before.as_str(),
                gate.after.as_str(),
                effect_label(gate.effect)
            ));
        }
        out
    }
}

/// `sha256:` over the canonical rendering of the change list.
///
/// Same convention as [`Policy::digest`]: pretty JSON plus one trailing newline,
/// so the two identities in this crate are spelled and computed the same way.
fn changeset_id(changes: &Changes) -> String {
    let mut text = serde_json::to_string_pretty(changes).expect("a changeset always serializes");
    text.push('\n');
    sha256_tag(text.as_bytes())
}

fn effect_label(effect: Effect) -> &'static str {
    match effect {
        Effect::Tightens => "(tighter)",
        Effect::Weakens => "(looser)",
    }
}

fn rule_label(rule: Rule, explicit: bool) -> String {
    let name = match rule {
        Rule::Error => "error",
        Rule::Warning => "warning",
        Rule::Off => "off",
    };
    if explicit {
        name.to_owned()
    } else {
        format!("{name} (built-in)")
    }
}

fn scope_change(before: &Policy, after: &Policy) -> Option<ScopeChange> {
    let old: BTreeSet<&str> = before.networks.iter().map(String::as_str).collect();
    let new: BTreeSet<&str> = after.networks.iter().map(String::as_str).collect();
    // Scope is a set. Reordering the list changes the file's bytes and the
    // policy's digest, but not a single settlement's fate — asking a human to
    // approve that would train them to approve without reading.
    if old == new {
        return None;
    }

    let from_any = old.is_empty();
    let to_any = new.is_empty();
    let added: Vec<String> = new.difference(&old).map(|net| (*net).to_owned()).collect();
    let removed: Vec<String> = old.difference(&new).map(|net| (*net).to_owned()).collect();

    // An empty allowlist means "every network", so leaving it for a list is a
    // narrowing, and adding entries to a list is a widening. This is the
    // inversion that makes a hand-read diff unreliable.
    let (tightens, weakens) = match (from_any, to_any) {
        (true, false) => (true, false),
        (false, true) => (false, true),
        // Both empty cannot happen: the sets would be equal.
        (true, true) => (false, false),
        (false, false) => (!removed.is_empty(), !added.is_empty()),
    };

    Some(ScopeChange {
        from_any,
        to_any,
        added,
        removed,
        effect: Verdict::of(tightens, weakens),
    })
}

/// The rule that actually applies to `code`, stated or built in.
fn effective_rule(policy: &Policy, code: &str) -> Rule {
    policy.rule_for(code).unwrap_or_else(|| builtin_rule(code))
}

fn builtin_rule(code: &str) -> Rule {
    match builtin_severity(code) {
        Some(Severity::Error) => Rule::Error,
        Some(Severity::Warning) => Rule::Warning,
        // Unreachable through `Policy::parse`, which rejects unknown codes; a
        // hand-built `Policy` is the only way here. The stricter value is the
        // safe guess in that case: the diff may over-report a loosening, but it
        // can never hide one.
        None => Rule::Error,
    }
}

/// Strictness of a rule, so two of them can be compared.
fn rank(rule: Rule) -> u8 {
    match rule {
        Rule::Off => 0,
        Rule::Warning => 1,
        Rule::Error => 2,
    }
}

fn rule_changes(before: &Policy, after: &Policy) -> Vec<RuleChange> {
    let codes: BTreeSet<&str> = before
        .rules
        .keys()
        .chain(after.rules.keys())
        .map(String::as_str)
        .collect();

    codes
        .into_iter()
        .filter_map(|code| {
            let old = effective_rule(before, code);
            let new = effective_rule(after, code);
            // Comparing *effective* rules, not stated ones, is the whole point:
            // writing down the severity that already applied is not a change,
            // and dropping a rule is one. A single comparison decides both,
            // so the "it did not move" case cannot drift from the "which way
            // did it move" case.
            let effect = match rank(new).cmp(&rank(old)) {
                Ordering::Greater => Effect::Tightens,
                Ordering::Less => Effect::Weakens,
                Ordering::Equal => return None,
            };
            Some(RuleChange {
                code: code.to_owned(),
                before: old,
                after: new,
                before_explicit: before.rule_for(code).is_some(),
                after_explicit: after.rule_for(code).is_some(),
                effect,
            })
        })
        .collect()
}

fn gate_change(before: &Policy, after: &Policy) -> Option<GateChange> {
    let old = before.gate.fail_on;
    let new = after.gate.fail_on;
    // `FailOn` is ordered least to most strict, so "greater" is "now fails
    // sooner". One comparison for both the no-change case and the direction.
    let effect = match new.cmp(&old) {
        Ordering::Greater => Effect::Tightens,
        Ordering::Less => Effect::Weakens,
        Ordering::Equal => return None,
    };
    Some(GateChange {
        before: old,
        after: new,
        effect,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Policy {
        Policy::parse(text).expect("policy should parse")
    }

    fn diff(before: &str, after: &str) -> PolicyDiff {
        PolicyDiff::between(&parse(before), &parse(after))
    }

    #[test]
    fn the_same_document_twice_is_not_a_change() {
        let same = r#"{"version":1,"networks":["eip155:2424"],"rules":{"zero-amount":"off"},"gate":{"fail_on":"error"}}"#;
        let result = diff(same, same);
        assert!(result.changes.is_empty(), "{:?}", result.changes);
        assert_eq!(result.verdict, Verdict::Unchanged);
        assert!(!result.weakens());
        assert_eq!(result.from, result.to);
        assert!(result
            .render_text(Path::new("a.json"), Path::new("a.json"))
            .contains("verdict   unchanged"));
    }

    #[test]
    fn formatting_and_key_order_are_not_changes() {
        // The same meaning, spelled two ways. A text diff is all noise here; a
        // reviewer should be told there is nothing to review.
        let compact = r#"{"version":1,"networks":["eip155:2424"],"rules":{"zero-amount":"off"},"gate":{"fail_on":"error"}}"#;
        let verbose = r#"
        {
          "gate": { "fail_on": "error" },
          "rules": { "zero-amount": "off" },
          "networks": [ "eip155:2424" ],
          "version": 1
        }
        "#;
        let result = diff(compact, verbose);
        assert!(result.changes.is_empty(), "{:?}", result.changes);
        assert_eq!(result.verdict, Verdict::Unchanged);
        // And the identity of "no change" is the same one, so a pipeline that
        // re-runs on reformatted files does not open a second approval request.
        assert_eq!(result.changeset, diff(compact, compact).changeset);
    }

    #[test]
    fn reordering_the_allowlist_is_not_a_change() {
        let before = r#"{"version":1,"networks":["eip155:1","eip155:2424"]}"#;
        let after = r#"{"version":1,"networks":["eip155:2424","eip155:1"]}"#;
        let result = diff(before, after);
        assert_eq!(result.verdict, Verdict::Unchanged, "{:?}", result.changes);
        // The files differ (the digest says so) — the change does not.
        assert_ne!(result.from, result.to);
        assert_eq!(result.changeset, diff(before, before).changeset);
    }

    #[test]
    fn widening_an_allowlist_loosens_the_audit() {
        let result = diff(
            r#"{"version":1,"networks":["eip155:2424"]}"#,
            r#"{"version":1,"networks":["eip155:2424","eip155:1"]}"#,
        );
        let scope = result.changes.scope.as_ref().expect("scope moved");
        assert_eq!(scope.added, vec!["eip155:1"]);
        assert!(scope.removed.is_empty());
        assert_eq!(scope.effect, Verdict::Weakens);
        assert_eq!(result.verdict, Verdict::Weakens);
        assert!(result.weakens(), "more networks pass unremarked now");
    }

    #[test]
    fn removing_a_network_tightens_the_audit() {
        let result = diff(
            r#"{"version":1,"networks":["eip155:1","eip155:2424"]}"#,
            r#"{"version":1,"networks":["eip155:2424"]}"#,
        );
        assert_eq!(result.verdict, Verdict::Tightens);
        assert!(!result.weakens());
        let scope = result.changes.scope.as_ref().expect("scope moved");
        assert_eq!(scope.removed, vec!["eip155:1"]);
        assert!(scope.added.is_empty());
    }

    #[test]
    fn emptying_the_allowlist_means_every_network() {
        let result = diff(
            r#"{"version":1,"networks":["eip155:2424"]}"#,
            r#"{"version":1}"#,
        );
        let scope = result.changes.scope.as_ref().expect("scope moved");
        assert!(scope.to_any, "an empty list is not a list of nothing");
        assert_eq!(scope.removed, vec!["eip155:2424"]);
        assert!(result.weakens(), "every network now passes unremarked");
        // And the line has to say so. A reviewer reading "allowlist of 1 ->
        // any network" understands the change; one reading a bare list of
        // removals reads it as a cleanup.
        assert!(
            result
                .render_text(Path::new("a.json"), Path::new("b.json"))
                .contains("networks  allowlist of 1 -> any network  (looser)"),
            "{}",
            result.render_text(Path::new("a.json"), Path::new("b.json"))
        );
    }

    #[test]
    fn writing_the_first_allowlist_tightens_the_audit() {
        let result = diff(
            r#"{"version":1}"#,
            r#"{"version":1,"networks":["eip155:2424"]}"#,
        );
        let scope = result.changes.scope.as_ref().expect("scope moved");
        assert!(scope.from_any);
        assert_eq!(scope.added, vec!["eip155:2424"]);
        assert_eq!(result.verdict, Verdict::Tightens);
        let text = result.render_text(Path::new("a.json"), Path::new("b.json"));
        assert!(
            text.contains("networks  any network -> allowlist of 1  (tighter)"),
            "the inverse of the usual reading has to be spelled out: {text}"
        );
    }

    #[test]
    fn moving_scope_between_networks_is_mixed() {
        let result = diff(
            r#"{"version":1,"networks":["eip155:1"]}"#,
            r#"{"version":1,"networks":["eip155:2424"]}"#,
        );
        let scope = result.changes.scope.as_ref().expect("scope moved");
        assert_eq!(scope.added, vec!["eip155:2424"]);
        assert_eq!(scope.removed, vec!["eip155:1"]);
        assert_eq!(scope.effect, Verdict::Mixed, "one chain in, one chain out");
        // A single change is still one line in the list, and it is counted in
        // the direction that matters: something new passes unremarked, so a
        // human has to read it. The detail line keeps the "mixed" nuance.
        assert_eq!(result.changes.len(), 1);
        assert_eq!(result.changes.loosening(), 1);
        assert_eq!(result.verdict, Verdict::Weakens);
        assert!(result.weakens());
        assert!(
            result
                .render_text(Path::new("a.json"), Path::new("b.json"))
                .contains("+ eip155:2424 - eip155:1  (mixed)"),
            "the reviewer must still see that scope moved sideways"
        );
    }

    #[test]
    fn silencing_a_code_loosens_the_audit() {
        let result = diff(
            r#"{"version":1}"#,
            r#"{"version":1,"rules":{"zero-amount":"off"}}"#,
        );
        let rule = &result.changes.rules[0];
        assert_eq!(rule.code, "zero-amount");
        assert_eq!(rule.before, Rule::Warning);
        assert!(!rule.before_explicit, "the old policy said nothing");
        assert_eq!(rule.after, Rule::Off);
        assert!(rule.after_explicit);
        assert_eq!(rule.effect, Effect::Weakens);
        assert!(result.weakens());
        let text = result.render_text(Path::new("a.json"), Path::new("b.json"));
        assert!(
            text.contains("warning (built-in) -> off  (looser)"),
            "the reviewer must see what the rule replaced: {text}"
        );
    }

    #[test]
    fn restating_the_builtin_severity_is_not_a_change() {
        // The trap a text diff sets: this looks like an edit and decides
        // nothing. Reporting it would cost a reviewer's attention for free.
        for (code, severity) in [("invalid-network", "error"), ("zero-amount", "warning")] {
            let result = diff(
                r#"{"version":1}"#,
                &format!(r#"{{"version":1,"rules":{{"{code}":"{severity}"}}}}"#),
            );
            assert!(
                result.changes.is_empty(),
                "{code}={severity} restates the built-in severity: {:?}",
                result.changes
            );
            assert_eq!(result.verdict, Verdict::Unchanged);
        }
    }

    #[test]
    fn promoting_a_warning_tightens_the_audit() {
        let result = diff(
            r#"{"version":1}"#,
            r#"{"version":1,"rules":{"zero-amount":"error"}}"#,
        );
        assert_eq!(result.changes.rules[0].effect, Effect::Tightens);
        assert_eq!(result.verdict, Verdict::Tightens);
        assert!(!result.weakens());
    }

    #[test]
    fn deleting_a_rule_falls_back_to_the_builtin_severity() {
        // The other trap: the file gets shorter, the audit gets stricter, and a
        // reviewer skimming a text diff reads it as a removal of scrutiny.
        let result = diff(
            r#"{"version":1,"rules":{"invalid-network":"warning"}}"#,
            r#"{"version":1}"#,
        );
        let rule = &result.changes.rules[0];
        assert_eq!(rule.code, "invalid-network");
        assert_eq!(rule.before, Rule::Warning);
        assert_eq!(rule.after, Rule::Error);
        assert!(rule.before_explicit);
        assert!(!rule.after_explicit);
        assert_eq!(rule.effect, Effect::Tightens);
    }

    #[test]
    fn relaxing_the_gate_loosens_the_audit() {
        let result = diff(
            r#"{"version":1,"gate":{"fail_on":"error"}}"#,
            r#"{"version":1,"gate":{"fail_on":"none"}}"#,
        );
        let gate = result.changes.gate.as_ref().expect("gate moved");
        assert_eq!(gate.before, FailOn::Error);
        assert_eq!(gate.after, FailOn::None);
        assert_eq!(gate.effect, Effect::Weakens);
        assert!(result.weakens());
    }

    #[test]
    fn tightening_the_gate_needs_no_approval() {
        let result = diff(
            r#"{"version":1}"#,
            r#"{"version":1,"gate":{"fail_on":"warning"}}"#,
        );
        assert_eq!(
            result.changes.gate.as_ref().expect("gate moved").effect,
            Effect::Tightens
        );
        assert!(!result.weakens());
    }

    #[test]
    fn a_mixed_change_still_needs_a_reader() {
        let result = diff(
            r#"{"version":1,"rules":{"zero-amount":"error"},"gate":{"fail_on":"error"}}"#,
            r#"{"version":1,"rules":{"zero-amount":"off"},"gate":{"fail_on":"warning"}}"#,
        );
        assert_eq!(result.verdict, Verdict::Mixed);
        assert!(result.weakens());
        assert_eq!(result.changes.len(), 2);
        assert_eq!(result.changes.loosening(), 1);
        assert_eq!(result.changes.tightening(), 1);
        assert!(result
            .render_text(Path::new("a.json"), Path::new("b.json"))
            .contains("2 change(s), 1 loosening"));
    }

    #[test]
    fn counts_are_derived_from_the_change_list() {
        let result = diff(
            r#"{"version":1,"networks":["eip155:1"],"rules":{"zero-amount":"error"}}"#,
            r#"{"version":1,"networks":["eip155:2424"],"rules":{"zero-amount":"off","invalid-payer":"error"}}"#,
        );
        // scope + two rules = three, and every one of them counts as a change.
        assert_eq!(result.changes.len(), 1 + result.changes.rules.len());
        assert_eq!(result.changes.len(), 3);
        assert_eq!(
            result.changes.loosening() + result.changes.tightening(),
            result.changes.len()
        );
    }

    #[test]
    fn the_changeset_id_covers_the_change_not_the_wording() {
        // Same delta, re-indented and with its keys swapped: one identity. This
        // is what keeps a re-run from minting a competing approval request.
        let spellings = [
            (
                r#"{"version":1,"networks":["eip155:1"]}"#,
                r#"{"version":1,"networks":["eip155:2424"]}"#,
            ),
            (
                "{\n    \"networks\": [\"eip155:1\"],\n    \"version\": 1\n}\n",
                "\n{\n  \"version\": 1,\n  \"networks\": [\n    \"eip155:2424\"\n  ]\n}\n",
            ),
        ];
        let first = diff(spellings[0].0, spellings[0].1);
        for (before, after) in &spellings[1..] {
            assert_eq!(diff(before, after).changeset, first.changeset);
        }

        // A different change gets a different identity, even when it is the
        // same *kind* of change.
        let other = diff(
            r#"{"version":1,"networks":["eip155:1"]}"#,
            r#"{"version":1,"networks":["eip155:8453"]}"#,
        );
        assert_ne!(other.changeset, first.changeset);
    }

    #[test]
    fn the_changeset_id_has_the_same_shape_as_a_policy_digest() {
        let result = diff(
            r#"{"version":1}"#,
            r#"{"version":1,"gate":{"fail_on":"error"}}"#,
        );
        let hex = result
            .changeset
            .strip_prefix("sha256:")
            .expect("tagged digest");
        assert_eq!(hex.len(), 64);
        assert!(hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    }

    #[test]
    fn verdicts_serialize_as_the_words_the_text_uses() {
        for verdict in [
            Verdict::Unchanged,
            Verdict::Tightens,
            Verdict::Weakens,
            Verdict::Mixed,
        ] {
            let json = serde_json::to_string(&verdict).unwrap();
            assert_eq!(json, format!("\"{}\"", verdict.as_str()));
        }
        assert!(Verdict::Weakens.loosens());
        assert!(Verdict::Mixed.loosens());
        assert!(!Verdict::Tightens.loosens());
        assert!(!Verdict::Unchanged.loosens());
    }

    #[test]
    fn a_scope_change_is_never_reported_as_unchanged() {
        // `scope_change` returns `None` for "did not move", so an `Unchanged`
        // effect here would be a contradiction a renderer could print.
        for (before, after) in [
            (
                r#"{"version":1,"networks":["eip155:1"]}"#,
                r#"{"version":1,"networks":["eip155:1","eip155:2424"]}"#,
            ),
            (
                r#"{"version":1,"networks":["eip155:1"]}"#,
                r#"{"version":1,"networks":["eip155:2424"]}"#,
            ),
            (
                r#"{"version":1}"#,
                r#"{"version":1,"networks":["eip155:1"]}"#,
            ),
            (
                r#"{"version":1,"networks":["eip155:1"]}"#,
                r#"{"version":1}"#,
            ),
        ] {
            let result = diff(before, after);
            let scope = result.changes.scope.as_ref().expect("scope moved");
            assert_ne!(scope.effect, Verdict::Unchanged, "{before} -> {after}");
            assert!(!scope.added.is_empty() || !scope.removed.is_empty());
        }
    }

    #[test]
    fn a_multiline_path_cannot_forge_a_verdict_line() {
        // A policy diff is text a pipeline may grep for `verdict` while acting
        // on the exit status. Printing the file paths verbatim let a path
        // containing a newline inject `verdict   unchanged` ahead of the real
        // `verdict   weakens` line, contradicting exit 3.
        let before = parse(r#"{"version":1,"gate":{"fail_on":"warning"}}"#);
        let after = parse(r#"{"version":1}"#);
        let diff = PolicyDiff::between(&before, &after);
        assert!(diff.weakens(), "the fixture must be a loosening");
        let forged = "/tmp/old.json\nverdict   unchanged";
        let text = diff.render_text(Path::new(forged), Path::new("/tmp/new.json"));
        assert_eq!(
            text.lines()
                .filter(|line| line.starts_with("verdict "))
                .count(),
            1,
            "exactly one verdict line may exist:\n{text}"
        );
        assert!(
            text.contains("verdict   weakens"),
            "the real verdict must survive:\n{text}"
        );
        assert!(
            text.contains("\\n"),
            "the injected newline must be visible as an escape:\n{text}"
        );
    }

    #[test]
    fn a_control_character_in_a_scope_network_is_escaped_in_text() {
        // `NetworkId::is_valid` rejects whitespace but not other control
        // characters, so `eip155:\u{1b}[31m` is a loadable policy network.
        // `policy show` prints canonical JSON (where serde escapes it) and
        // ledger text views pass external strings through `text_field`, but
        // `policy diff` printed the scope's added/removed networks raw: a
        // policy could carry terminal escape sequences into the reviewer's
        // terminal. Both directions (added and removed) must stay printable
        // and visible as escapes.
        let before = parse(r#"{"version":1,"networks":["eip155:1"]}"#);
        let after = parse(r#"{"version":1,"networks":["eip155:1","eip155:\u001b[31m"]}"#);

        for result in [
            PolicyDiff::between(&before, &after),
            PolicyDiff::between(&after, &before),
        ] {
            let text = result.render_text(Path::new("old.json"), Path::new("new.json"));
            assert!(
                !text.contains('\u{1b}'),
                "raw escape sequence reached the text artifact:\n{text:?}"
            );
            assert!(
                text.contains(r"eip155:\u{1b}[31m"),
                "the escaped network must stay visible:\n{text}"
            );
        }
    }
}
