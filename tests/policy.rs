//! End-to-end tests for the audit policy artifact.
//!
//! The policy is the one input that decides whether a ledger is "clean", so
//! these cover the contract a CI wrapper depends on: a digest you can compare
//! across runs, a gate the command line cannot loosen, and a preview that shows
//! what a policy would hide before it is committed.

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_kite-x402-reconciler"))
}

fn run(args: &[&str], stdin: Option<&str>) -> Output {
    let mut command = bin();
    command.args(args);
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn binary");
    if let Some(input) = stdin {
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(input.as_bytes())
            .expect("write stdin");
    }
    child.wait_with_output().expect("wait")
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf-8 stdout")
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf-8 stderr")
}

/// A file in the system temp dir that removes itself on drop.
struct Fixture(std::path::PathBuf);

impl Fixture {
    fn new(name: &str, body: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("kx402-policy-{}-{name}.json", std::process::id()));
        std::fs::write(&path, body).expect("write fixture");
        Self(path)
    }

    fn path(&self) -> &str {
        self.0.to_str().expect("utf-8 temp path")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// One settlement that passes every structural check.
const CLEAN_LEDGER: &str = r#"[
  {"success":true,"transaction":"0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","network":"eip155:2424","amount":"1500000","payer":"0xdddddddddddddddddddddddddddddddddddddddd"}
]"#;

/// Structurally valid, but a successful settlement with a zero amount: exactly
/// one warning, no errors.
const WARNING_LEDGER: &str = r#"[
  {"success":true,"transaction":"0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","network":"eip155:2424","amount":"0"}
]"#;

/// The digest `policy show` prints on its first line.
fn digest_of(text: &str) -> String {
    text.lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .expect("policy show prints the digest first")
        .to_owned()
}

#[test]
fn the_printed_digest_is_the_hash_of_the_printed_document() {
    // The README tells an operator they can verify a policy with `shasum`:
    //
    //   kite-x402-reconciler policy show p.json | tail -n +2 | shasum -a 256
    //
    // This is that claim, executed: hash everything after the header line and
    // require it to equal the digest on the header. If it ever stops holding,
    // the audit trail stops being independently verifiable.
    let policy = Fixture::new(
        "verifiable",
        r#"{ "version": 1, "networks": ["eip155:2424"], "gate": { "fail_on": "warning" } }"#,
    );
    let text = stdout_text(&run(&["policy", "show", policy.path()], None));
    let (header, document) = text
        .split_once('\n')
        .expect("a header line, then the document");
    let digest = header
        .split_whitespace()
        .nth(1)
        .expect("the digest is the second word");

    use sha2::Digest as _;
    let computed = format!(
        "sha256:{}",
        sha2::Sha256::digest(document.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    assert_eq!(computed, digest);
}

#[test]
fn cli_help_lists_the_policy_command() {
    let text = stdout_text(&run(&["--help"], None));
    assert!(text.contains("policy"), "help missing the policy command");
}

#[test]
fn policy_show_prints_the_canonical_form_and_a_verifiable_digest() {
    let policy = Fixture::new(
        "show",
        r#"{ "gate": { "fail_on": "warning" }, "version": 1 }"#,
    );
    let output = run(&["policy", "show", policy.path()], None);
    assert!(output.status.success(), "{}", stderr_text(&output));

    let text = stdout_text(&output);
    let digest = digest_of(&text);
    assert!(digest.starts_with("sha256:"), "{digest}");
    assert_eq!(digest.len(), "sha256:".len() + 64, "{digest}");
    // Canonical means the defaults the tool acts on are visible, not implied.
    assert!(text.contains("\"networks\": []"), "{text}");
    assert!(text.contains("\"fail_on\": \"warning\""), "{text}");
}

#[test]
fn policy_identity_tracks_meaning_not_formatting() {
    let compact = Fixture::new(
        "compact",
        r#"{"version":1,"networks":["eip155:2424"],"gate":{"fail_on":"error"}}"#,
    );
    let spaced = Fixture::new(
        "spaced",
        r#"
        {
          "gate":   { "fail_on": "error" },
          "version": 1,
          "networks": ["eip155:2424"]
        }
        "#,
    );
    let first = digest_of(&stdout_text(&run(
        &["policy", "show", compact.path()],
        None,
    )));
    let second = digest_of(&stdout_text(&run(&["policy", "show", spaced.path()], None)));
    assert_eq!(
        first, second,
        "re-indenting a policy must not change the identity an old report recorded"
    );
}

#[test]
fn policy_show_json_carries_the_digest_and_the_document() {
    let policy = Fixture::new("json", r#"{"version":1,"gate":{"fail_on":"error"}}"#);
    let output = run(&["policy", "show", policy.path(), "--format", "json"], None);
    assert!(output.status.success(), "{}", stderr_text(&output));

    let view: serde_json::Value =
        serde_json::from_str(&stdout_text(&output)).expect("policy show --format json is JSON");
    assert!(view["digest"]
        .as_str()
        .expect("digest is a string")
        .starts_with("sha256:"));
    assert_eq!(view["policy"]["gate"]["fail_on"], "error");
}

#[test]
fn a_misspelled_rule_is_refused_instead_of_ignored() {
    // The failure mode this prevents: a reviewer adds a rule, the tool silently
    // ignores it, and everyone believes the check is enforced.
    let policy = Fixture::new("typo", r#"{"version":1,"rules":{"zero-amounts":"off"}}"#);
    let output = run(
        &["validate", "--policy", policy.path(), "--input", "-"],
        Some(CLEAN_LEDGER),
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "a bad artifact is a runtime failure"
    );
    let err = stderr_text(&output);
    assert!(err.contains("zero-amounts"), "{err}");
    assert!(err.contains("known codes"), "{err}");
    assert!(
        err.contains("zero-amount"),
        "the message must list the valid codes: {err}"
    );
}

#[test]
fn an_unreadable_policy_fails_before_the_ledger_is_read() {
    let output = run(
        &[
            "validate",
            "--policy",
            "/nonexistent/audit-policy.json",
            "--input",
            "-",
        ],
        Some(CLEAN_LEDGER),
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr_text(&output).contains("failed to read policy"));
}

#[test]
fn off_suppresses_a_finding_and_clears_the_gate() {
    let policy = Fixture::new("off", r#"{"version":1,"rules":{"zero-amount":"off"}}"#);
    let off = run(
        &[
            "validate",
            "--policy",
            policy.path(),
            "--input",
            "-",
            "--fail-on",
            "warning",
        ],
        Some(WARNING_LEDGER),
    );
    assert!(
        off.status.success(),
        "suppressed warnings must not trip the gate: {}",
        stdout_text(&off)
    );
    assert!(!stdout_text(&off).contains("zero-amount"));

    // Same ledger, same flag, no policy: the warning is still there.
    let plain = run(
        &["validate", "--input", "-", "--fail-on", "warning"],
        Some(WARNING_LEDGER),
    );
    assert_eq!(plain.status.code(), Some(3));
}

#[test]
fn the_allowlist_turns_a_structurally_clean_ledger_dirty() {
    let policy = Fixture::new("allow", r#"{"version":1,"networks":["eip155:1"]}"#);
    let output = run(
        &[
            "validate",
            "--policy",
            policy.path(),
            "--input",
            "-",
            "--fail-on",
            "error",
        ],
        Some(CLEAN_LEDGER),
    );
    assert_eq!(output.status.code(), Some(3));
    let text = stdout_text(&output);
    assert!(text.contains("network-not-allowed"), "{text}");
    assert!(text.contains("eip155:2424"), "{text}");
}

#[test]
fn a_policy_gate_applies_when_the_flag_is_absent() {
    let policy = Fixture::new("gate", r#"{"version":1,"gate":{"fail_on":"warning"}}"#);
    let judged = run(
        &["validate", "--policy", policy.path(), "--input", "-"],
        Some(WARNING_LEDGER),
    );
    assert_eq!(
        judged.status.code(),
        Some(3),
        "the reviewed threshold must apply without repeating it on every invocation"
    );

    let plain = run(&["validate", "--input", "-"], Some(WARNING_LEDGER));
    assert!(
        plain.status.success(),
        "without a policy, nothing gates by default"
    );
}

#[test]
fn a_flag_cannot_relax_a_reviewed_gate() {
    let policy = Fixture::new("relax", r#"{"version":1,"gate":{"fail_on":"error"}}"#);
    let output = run(
        &[
            "validate",
            "--policy",
            policy.path(),
            "--input",
            "-",
            "--fail-on",
            "none",
        ],
        Some(CLEAN_LEDGER),
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "a loosening flag is a usage error, not a silent override"
    );
    let err = stderr_text(&output);
    assert!(err.contains("at least error"), "{err}");
    assert!(err.contains("refusing none"), "{err}");
}

#[test]
fn a_stricter_flag_is_still_allowed() {
    let policy = Fixture::new("tighten", r#"{"version":1,"gate":{"fail_on":"none"}}"#);
    let output = run(
        &[
            "validate",
            "--policy",
            policy.path(),
            "--input",
            "-",
            "--fail-on",
            "warning",
        ],
        Some(WARNING_LEDGER),
    );
    assert_eq!(
        output.status.code(),
        Some(3),
        "tightening must stay possible"
    );
}

#[test]
fn the_gate_message_prints_the_effective_threshold() {
    let policy = Fixture::new("message", r#"{"version":1,"gate":{"fail_on":"warning"}}"#);
    let output = run(
        &["validate", "--policy", policy.path(), "--input", "-"],
        Some(WARNING_LEDGER),
    );
    assert_eq!(
        stderr_text(&output).trim(),
        "gate failed: 0 error(s), 1 warning(s) at fail-on=warning"
    );
}

#[test]
fn report_records_the_policy_in_every_audit_format() {
    let policy = Fixture::new("report", r#"{"version":1,"gate":{"fail_on":"error"}}"#);
    let json_path = Fixture::new("report-out", "{}");
    let html_path = Fixture::new("report-html", "");
    let expected_digest = digest_of(&stdout_text(&run(&["policy", "show", policy.path()], None)));

    let json_run = run(
        &[
            "report",
            "--policy",
            policy.path(),
            "--input",
            "-",
            "--output",
            json_path.path(),
            "--format",
            "json",
        ],
        Some(CLEAN_LEDGER),
    );
    assert!(json_run.status.success(), "{}", stderr_text(&json_run));

    let document: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(json_path.path()).expect("report written"))
            .expect("report is JSON");
    let recorded = &document["validation"]["policy"];
    assert_eq!(recorded["gate"], "error");
    assert_eq!(
        recorded["digest"].as_str().expect("digest"),
        expected_digest,
        "the artifact must name the exact policy that judged it"
    );

    // Text is what a human pastes into a ticket, so the provenance line has to
    // carry the digest too — a line that renders empty is worse than none.
    let text = stdout_text(&run(
        &[
            "report",
            "--policy",
            policy.path(),
            "--input",
            "-",
            "--format",
            "text",
        ],
        Some(CLEAN_LEDGER),
    ));
    assert!(
        text.contains(&format!("policy {expected_digest}")),
        "{text}"
    );
    assert!(text.contains("gate=error"), "{text}");
    assert!(
        text.contains(&format!("source={}", policy.path())),
        "the reader must be able to find the file: {text}"
    );

    run(
        &[
            "report",
            "--policy",
            policy.path(),
            "--input",
            "-",
            "--output",
            html_path.path(),
            "--format",
            "html",
        ],
        Some(CLEAN_LEDGER),
    );
    let html = std::fs::read_to_string(html_path.path()).expect("html written");
    assert!(
        html.contains("Policy <code>sha256:"),
        "human reports carry it too"
    );
    assert!(
        html.contains("gate error"),
        "the threshold is part of the audit trail"
    );
}

#[test]
fn a_report_without_a_policy_claims_no_policy() {
    let output = run(
        &["report", "--input", "-", "--format", "json"],
        Some(CLEAN_LEDGER),
    );
    let document: serde_json::Value =
        serde_json::from_str(&stdout_text(&output)).expect("report is JSON");
    assert!(
        document["validation"].get("policy").is_none(),
        "an absent policy must not be reported as a default one"
    );
}

#[test]
fn policy_check_previews_what_the_policy_hides() {
    let ledger = Fixture::new(
        "check-ledger",
        r#"[
          {"success":true,"transaction":"0x1111111111111111111111111111111111111111111111111111111111111111","network":"eip155:2424","amount":"1500000"},
          {"success":true,"transaction":"0x1111111111111111111111111111111111111111111111111111111111111111","network":"eip155:2424","amount":"1500000"}
        ]"#,
    );
    let policy = Fixture::new(
        "check-policy",
        r#"{"version":1,"rules":{"duplicate-transaction":"off"},"gate":{"fail_on":"error"}}"#,
    );
    let output = run(
        &["policy", "check", policy.path(), "--input", ledger.path()],
        None,
    );
    let text = stdout_text(&output);
    assert_eq!(
        output.status.code(),
        Some(0),
        "the replayed transaction is suppressed and nothing else fires: {text}"
    );
    assert!(text.contains("1 silenced"), "{text}");
    assert!(text.contains("without   1 error"), "{text}");
    assert!(text.contains("with      0 error"), "{text}");
    assert!(text.contains("clean under this policy"), "{text}");
}

#[test]
fn policy_check_fails_a_ledger_the_policy_calls_dirty() {
    let ledger = Fixture::new(
        "dirty-ledger",
        r#"[
          {"success":true,"transaction":"0x1111111111111111111111111111111111111111111111111111111111111111","network":"eip155:2424","amount":"1"},
          {"success":true,"transaction":"0x1111111111111111111111111111111111111111111111111111111111111111","network":"eip155:2424","amount":"1"}
        ]"#,
    );
    let policy = Fixture::new(
        "dirty-policy",
        r#"{"version":1,"gate":{"fail_on":"error"}}"#,
    );
    let output = run(
        &["policy", "check", policy.path(), "--input", ledger.path()],
        None,
    );
    assert_eq!(output.status.code(), Some(3));
    assert!(stdout_text(&output).contains("dirty under this policy"));
}

#[test]
fn policy_check_json_is_machine_readable() {
    let ledger = Fixture::new("json-ledger", CLEAN_LEDGER);
    let policy = Fixture::new("json-policy", r#"{"version":1,"gate":{"fail_on":"error"}}"#);
    let output = run(
        &[
            "policy",
            "check",
            policy.path(),
            "--input",
            ledger.path(),
            "--format",
            "json",
        ],
        None,
    );
    assert!(output.status.success(), "{}", stderr_text(&output));

    let check: serde_json::Value =
        serde_json::from_str(&stdout_text(&output)).expect("check is JSON");
    assert_eq!(check["checked"], 1);
    assert_eq!(check["silenced"], 0);
    assert_eq!(check["fails_gate"], false);
    assert_eq!(check["with_policy"]["errors"], 0);
}

#[test]
fn reconcile_records_the_policy_identity() {
    let ledger = r#"[{"success":true,"transaction":"0x1111111111111111111111111111111111111111111111111111111111111111","network":"eip155:2424","amount":"7"}]"#;
    let local = Fixture::new("rec-local", ledger);
    let facilitator = Fixture::new("rec-facilitator", ledger);
    let policy = Fixture::new("rec-policy", r#"{"version":1,"gate":{"fail_on":"error"}}"#);

    let output = run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
            "--policy",
            policy.path(),
            "--format",
            "json",
        ],
        None,
    );
    assert!(output.status.success(), "{}", stderr_text(&output));

    let diff: serde_json::Value =
        serde_json::from_str(&stdout_text(&output)).expect("diff is JSON");
    assert_eq!(diff["policy"]["gate"], "error");
    assert!(diff["policy"]["digest"]
        .as_str()
        .expect("digest")
        .starts_with("sha256:"));

    let text = stdout_text(&run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
            "--policy",
            policy.path(),
        ],
        None,
    ));
    assert!(text.contains("policy sha256:"), "{text}");
}

#[test]
fn the_shipped_example_policy_is_valid() {
    // An example that does not load is worse than no example: it teaches the
    // wrong shape and fails the first time someone copies it.
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/policy.example.json");
    let output = run(&["policy", "check", path], None);
    assert!(output.status.success(), "{}", stderr_text(&output));
    assert!(stdout_text(&output).contains("sha256:"));
}
