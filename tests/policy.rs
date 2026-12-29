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
        // Commands that read files instead of stdin (e.g. `reconcile --local
        // --facilitator`) may exit before consuming piped input. That is a
        // valid outcome for the assertion below, not a test harness failure.
        if let Err(err) = child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(input.as_bytes())
        {
            if err.kind() != std::io::ErrorKind::BrokenPipe {
                panic!("write stdin: {err}");
            }
        }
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
        // Not `zero-amount`: the rejected code is `zero-amounts`, so that
        // substring is satisfied by the input and would pass even if the list
        // of valid codes were empty.
        err.contains("duplicate-nonce") && err.contains("network-not-allowed"),
        "the message must list the valid codes: {err}"
    );
}

#[test]
fn a_duplicated_rule_key_is_refused_instead_of_last_wins() {
    // Read the file top to bottom and it says `zero-amount` is an error; a
    // last-one-wins JSON reader loads `off`, so the reviewed rule that looked
    // strictest is the one that disappears. That is the same silent-rule
    // failure as a misspelled code, and it must be a load error (exit 1)
    // naming the code rather than a policy that quietly judges differently.
    let policy = Fixture::new(
        "duplicate-rule",
        r#"{"version":1,"rules":{"zero-amount":"error","zero-amount":"off"}}"#,
    );
    let output = run(
        &["validate", "--policy", policy.path(), "--input", "-"],
        Some(WARNING_LEDGER),
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "a duplicated rule key is a bad artifact, not a clean run: {}",
        stdout_text(&output)
    );
    let err = stderr_text(&output);
    assert!(err.contains("duplicate rule"), "{err}");
    assert!(err.contains("zero-amount"), "{err}");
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
    assert!(
        html.contains(policy.path()),
        "HTML names the digest but not the file it came from: {html}"
    );
}

/// CSV is the format a spreadsheet or an audit importer reads. A finding row
/// that carries no policy digest is a finding nobody can reproduce: the same
/// ledger under a different rule set looks identical once it is in the import.
#[test]
fn csv_artifacts_name_the_policy_that_judged_them() {
    let policy = Fixture::new("csv-policy", r#"{"version":1,"gate":{"fail_on":"error"}}"#);
    let digest = digest_of(&stdout_text(&run(&["policy", "show", policy.path()], None)));
    let source = policy.path();
    let local = Fixture::new("csv-local", CLEAN_LEDGER);
    let other = CLEAN_LEDGER.replace("cccc", "eeee");
    let facilitator = Fixture::new("csv-facilitator", &other);

    // `validate` and `report` both produce finding rows, through two different
    // renderers. `reconcile` produces a different row shape again. All three
    // are judged under the same artifact, so all three must say which one.
    for (name, output) in [
        (
            "validate",
            stdout_text(&run(
                &[
                    "validate", "--policy", source, "--input", "-", "--format", "csv",
                ],
                Some(CLEAN_LEDGER),
            )),
        ),
        (
            "report",
            stdout_text(&run(
                &[
                    "report", "--policy", source, "--input", "-", "--format", "csv",
                ],
                Some(CLEAN_LEDGER),
            )),
        ),
        (
            "reconcile",
            stdout_text(&run(
                &[
                    "reconcile",
                    "--policy",
                    source,
                    "--local",
                    local.path(),
                    "--facilitator",
                    facilitator.path(),
                    "--format",
                    "csv",
                ],
                None,
            )),
        ),
    ] {
        assert!(
            output.contains(&digest),
            "{name} CSV carries no policy digest:\n{output}"
        );
        assert!(
            output.contains(source),
            "{name} CSV carries no policy source:\n{output}"
        );
        assert!(
            output.contains("error"),
            "{name} CSV carries no resolved gate:\n{output}"
        );
    }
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

// ---- reviewing a policy change -------------------------------------------

/// A policy in force, with one network in scope and a real gate.
const IN_FORCE: &str = r#"{"version":1,"networks":["eip155:2424"],"gate":{"fail_on":"error"}}"#;

/// The same policy, re-indented with its keys reordered: no change of meaning.
const IN_FORCE_REFORMATTED: &str = r#"
{
  "gate":   { "fail_on": "error" },
  "version": 1,
  "networks": ["eip155:2424"]
}
"#;

/// A proposal that lets more through: another network and a quieter gate.
const LOOSER: &str = r#"{"version":1,"networks":["eip155:2424","eip155:1"],"rules":{"duplicate-nonce":"off"},"gate":{"fail_on":"none"}}"#;

/// A proposal that catches more.
const TIGHTER: &str = r#"{"version":1,"networks":["eip155:2424"],"rules":{"zero-amount":"error"},"gate":{"fail_on":"warning"}}"#;

#[test]
fn policy_diff_reports_no_change_for_a_reformat() {
    // The reviewer's attention is the scarce resource here: a change of
    // whitespace must not ask for any.
    let before = Fixture::new("diff-before", IN_FORCE);
    let after = Fixture::new("diff-reformatted", IN_FORCE_REFORMATTED);
    let output = run(&["policy", "diff", before.path(), after.path()], None);
    assert!(
        output.status.success(),
        "a no-op must not need approval: {}",
        stderr_text(&output)
    );
    let text = stdout_text(&output);
    assert!(text.contains("verdict   unchanged"), "{text}");
    assert!(!text.contains("looser"), "{text}");
}

#[test]
fn policy_diff_fails_when_the_change_loosens_the_audit() {
    let before = Fixture::new("diff-tight-before", IN_FORCE);
    let after = Fixture::new("diff-loose-after", LOOSER);
    let output = run(&["policy", "diff", before.path(), after.path()], None);

    assert_eq!(
        output.status.code(),
        Some(3),
        "a loosening is the one thing automation may not approve"
    );
    let text = stdout_text(&output);
    assert!(text.contains("verdict   weakens"), "{text}");
    assert!(text.contains("+ eip155:1"), "{text}");
    assert!(
        text.contains("error (built-in) -> off"),
        "the reviewer must see what the rule replaced: {text}"
    );
    assert!(
        text.contains("fail-on error   -> none"),
        "the gate must be spelled out: {text}"
    );
    assert!(
        stderr_text(&output).contains("3 of 3 change(s)"),
        "the status needs a reason: {}",
        stderr_text(&output)
    );
}

#[test]
fn policy_diff_passes_a_tightening_without_asking() {
    let before = Fixture::new("diff-loose-before", IN_FORCE);
    let after = Fixture::new("diff-tight-after", TIGHTER);
    let output = run(&["policy", "diff", before.path(), after.path()], None);
    assert!(
        output.status.success(),
        "tightening is safe to apply unattended: {}",
        stderr_text(&output)
    );
    let text = stdout_text(&output);
    assert!(text.contains("verdict   tightens"), "{text}");
    assert!(text.contains("warning (built-in) -> error"), "{text}");
}

#[test]
fn policy_diff_json_is_machine_readable() {
    let before = Fixture::new("diff-json-before", IN_FORCE);
    let after = Fixture::new("diff-json-after", LOOSER);
    let output = run(
        &[
            "policy",
            "diff",
            before.path(),
            after.path(),
            "--format",
            "json",
        ],
        None,
    );
    assert_eq!(output.status.code(), Some(3));

    let diff: serde_json::Value =
        serde_json::from_str(&stdout_text(&output)).expect("diff is JSON");
    assert_eq!(diff["verdict"], "weakens");
    assert!(diff["changeset"]
        .as_str()
        .expect("changeset")
        .starts_with("sha256:"));
    assert_eq!(diff["changes"]["scope"]["added"][0], "eip155:1");
    assert_eq!(diff["changes"]["scope"]["effect"], "weakens");
    assert_eq!(diff["changes"]["rules"][0]["code"], "duplicate-nonce");
    assert_eq!(diff["changes"]["rules"][0]["after"], "off");
    assert_eq!(diff["changes"]["gate"]["after"], "none");
    assert_eq!(
        diff["from"].as_str().expect("from").len(),
        "sha256:".len() + 64
    );

    // The changeset names the change, not the files: same delta under another
    // name is the same question for a reviewer, not a second twin of it.
    let renamed = Fixture::new("diff-json-after-renamed", LOOSER);
    let again = run(
        &[
            "policy",
            "diff",
            before.path(),
            renamed.path(),
            "--format",
            "json",
        ],
        None,
    );
    let second: serde_json::Value =
        serde_json::from_str(&stdout_text(&again)).expect("diff is JSON");
    assert_eq!(second["changeset"], diff["changeset"]);
}

#[test]
fn expect_digest_refuses_a_policy_that_changed_after_review() {
    // The approval was for one document. A different document — even a stricter
    // one — has not been reviewed, and must not borrow the approval.
    let reviewed = Fixture::new("pin-reviewed", IN_FORCE);
    let digest = digest_of(&stdout_text(&run(
        &["policy", "show", reviewed.path()],
        None,
    )));
    let swapped = Fixture::new("pin-swapped", TIGHTER);

    let output = run(
        &[
            "validate",
            "--policy",
            swapped.path(),
            "--expect-digest",
            &digest,
            "--input",
            "-",
        ],
        Some(CLEAN_LEDGER),
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "a stale pin is a usage error, not a dirty ledger"
    );
    let err = stderr_text(&output);
    assert!(err.contains(&digest), "{err}");
    assert!(err.contains("re-review"), "{err}");
}

#[test]
fn expect_digest_accepts_the_reviewed_revision() {
    let reviewed = Fixture::new("pin-ok", IN_FORCE);
    let digest = digest_of(&stdout_text(&run(
        &["policy", "show", reviewed.path()],
        None,
    )));
    // Same meaning, different wording: the pinned identity is about meaning, so
    // reformatting the file between review and execution is not a drift.
    let reformatted = Fixture::new("pin-reformatted", IN_FORCE_REFORMATTED);

    let output = run(
        &[
            "validate",
            "--policy",
            reformatted.path(),
            "--expect-digest",
            &digest,
            "--input",
            "-",
        ],
        Some(CLEAN_LEDGER),
    );
    assert!(output.status.success(), "{}", stderr_text(&output));
}

#[test]
fn expect_digest_without_a_policy_is_a_usage_error() {
    let output = run(
        &[
            "validate",
            "--expect-digest",
            "sha256:0000000000000000000000000000000000000000000000000000000000000000",
            "--input",
            "-",
        ],
        Some(CLEAN_LEDGER),
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr_text(&output).contains("needs --policy"),
        "a pin with nothing to pin is a caller bug: {}",
        stderr_text(&output)
    );
}

#[test]
fn the_pin_is_settled_before_the_ledger_is_read() {
    // A stale pin and an unreadable ledger are both failures, but only one of
    // them is about the invocation. If the ledger were opened first, the exit
    // status would depend on whether the file happened to exist — so a rotated
    // export would mask a policy nobody has re-approved, and the operator would
    // be told to look at their data instead of at their approval.
    let policy = Fixture::new("pin-order", IN_FORCE);
    let pinned = run(
        &[
            "validate",
            "--policy",
            policy.path(),
            "--expect-digest",
            "sha256:0000",
            "--input",
            "/nonexistent/kite-x402-reconciler/ledger.json",
        ],
        None,
    );
    assert_eq!(
        pinned.status.code(),
        Some(2),
        "the pin must be refused first, whatever the ledger does: {}",
        stderr_text(&pinned)
    );
    assert!(stderr_text(&pinned).contains("re-review"));

    // The contrast that gives the assertion its meaning: the same unreadable
    // input without a pin is a runtime failure, not a usage error.
    let unpinned = run(
        &[
            "validate",
            "--input",
            "/nonexistent/kite-x402-reconciler/ledger.json",
        ],
        None,
    );
    assert_eq!(unpinned.status.code(), Some(1));
}

#[test]
fn every_judging_command_honours_the_pin() {
    // One resolver, four commands. A future command that loads `--policy`
    // without going through it would silently accept an unreviewed revision, so
    // the contract is asserted per command rather than assumed.
    let reviewed = Fixture::new("pin-all", IN_FORCE);
    let digest = digest_of(&stdout_text(&run(
        &["policy", "show", reviewed.path()],
        None,
    )));
    let swapped = Fixture::new("pin-all-swapped", LOOSER);
    let local = Fixture::new("pin-local", CLEAN_LEDGER);
    let facilitator = Fixture::new("pin-facilitator", CLEAN_LEDGER);
    let out_path = Fixture::new("pin-out", "{}");

    let invocations: [Vec<&str>; 4] = [
        vec!["validate", "--input", "-"],
        vec!["duplicates", "--input", "-"],
        vec![
            "report",
            "--input",
            "-",
            "--output",
            out_path.path(),
            "--format",
            "json",
        ],
        vec![
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
        ],
    ];

    for mut args in invocations {
        let command = args.first().copied().expect("a subcommand");
        args.extend(["--policy", swapped.path(), "--expect-digest", &digest]);
        let output = run(&args, Some(CLEAN_LEDGER));
        assert_eq!(
            output.status.code(),
            Some(2),
            "`{command}` accepted a revision that is not the one reviewed: {}",
            stderr_text(&output)
        );
    }
}

#[test]
fn policy_check_honours_the_pin_too() {
    // `check` takes the file positionally, so it is not in the loop above — but
    // it previews a verdict for a human, which is exactly the moment a stale
    // artifact would do damage.
    let reviewed = Fixture::new("pin-check", IN_FORCE);
    let digest = digest_of(&stdout_text(&run(
        &["policy", "show", reviewed.path()],
        None,
    )));
    let swapped = Fixture::new("pin-check-swapped", LOOSER);
    let ledger = Fixture::new("pin-check-ledger", CLEAN_LEDGER);

    let ok = run(
        &[
            "policy",
            "check",
            reviewed.path(),
            "--input",
            ledger.path(),
            "--expect-digest",
            &digest,
        ],
        None,
    );
    assert!(ok.status.success(), "{}", stderr_text(&ok));

    let stale = run(
        &[
            "policy",
            "check",
            swapped.path(),
            "--input",
            ledger.path(),
            "--expect-digest",
            &digest,
        ],
        None,
    );
    assert_eq!(stale.status.code(), Some(2));
    assert!(stderr_text(&stale).contains("re-review"));
}
