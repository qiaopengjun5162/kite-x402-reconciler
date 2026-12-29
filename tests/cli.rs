//! End-to-end integration tests for the CLI and the public library API.
//!
//! These exercise real binary invocations (via `env!("CARGO_BIN_EXE_...")`)
//! so we cover argument parsing, stdin/stdout and exit codes — not just the
//! library functions in isolation.

use std::io::Write;
use std::process::{Command, Output, Stdio};

use kite_x402_reconciler::ingest::parse_records;
use kite_x402_reconciler::reconcile::{format_atomic, summarize};
use kite_x402_reconciler::sample_records;
use kite_x402_reconciler::validate::validate_all;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_kite-x402-reconciler"))
}

/// Run the binary with args and optional stdin, returning its output.
fn run(args: &[&str], stdin: Option<&str>) -> Output {
    let mut command = bin();
    command.args(args);
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn binary");
    if let Some(input) = stdin {
        // Usage-error cases exit before consuming piped stdin; on Linux that
        // surfaces as BrokenPipe, which is an expected outcome for the assertion.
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

#[test]
fn cli_help_lists_all_commands() {
    let output = run(&["--help"], None);
    assert!(output.status.success());
    let text = stdout_text(&output);
    for command in [
        "ingest",
        "validate",
        "summary",
        "duplicates",
        "report",
        "reconcile",
        "decode",
        "sample",
        "policy",
    ] {
        assert!(text.contains(command), "help missing command: {command}");
    }
}

#[test]
fn cli_sample_emits_parseable_json() {
    let output = run(&["sample", "--format", "json"], None);
    assert!(output.status.success());
    let records = parse_records(&stdout_text(&output)).expect("sample is valid JSON");
    assert_eq!(records.len(), 4);
}

#[test]
fn cli_validate_strict_fails_on_sample() {
    // The sample deliberately contains a duplicate transaction.
    let output = run(&["sample", "--format", "json"], None);
    let ledger = stdout_text(&output);
    let validated = run(&["validate", "--input", "-", "--strict"], Some(&ledger));
    assert!(!validated.status.success(), "--strict should exit non-zero");
    assert!(stdout_text(&validated).contains("duplicate-transaction"));
}

#[test]
fn cli_validate_passes_on_clean_ledger() {
    let clean = r#"[{"success":true,"transaction":"0x1111111111111111111111111111111111111111111111111111111111111111","network":"eip155:2424","amount":"1"}]"#;
    let output = run(&["validate", "--input", "-", "--strict"], Some(clean));
    assert!(
        output.status.success(),
        "clean ledger should pass: {}",
        stdout_text(&output)
    );
}

#[test]
fn cli_summary_via_stdin_shows_totals() {
    let output = run(&["summary", "--input", "-"], Some("[{\"success\":true,\"transaction\":\"0x1\",\"network\":\"eip155:2424\",\"amount\":\"250\"}]"));
    assert!(output.status.success());
    let text = stdout_text(&output);
    assert!(text.contains("total atomic: 250"), "unexpected: {text}");
}

#[test]
fn cli_duplicates_detects_replayed_nonce() {
    let payer = format!("0x{}", "a".repeat(40));
    let json = format!(
        r#"[
          {{"success":true,"transaction":"0x{}","network":"eip155:1","payer":"{payer}","nonce":"n"}},
          {{"success":true,"transaction":"0x{}","network":"eip155:1","payer":"{payer}","nonce":"n"}}
        ]"#,
        "1".repeat(64),
        "2".repeat(64)
    );
    let output = run(
        &["duplicates", "--input", "-", "--format", "json"],
        Some(&json),
    );
    assert!(output.status.success());
    assert!(stdout_text(&output).contains("duplicate-nonce"));
}

#[test]
fn cli_duplicates_gates_a_replay_that_differs_only_in_spelling() {
    // The security view exists to catch a reused authorization, so a nonce
    // padded with whitespace or written as the same hex value in another case
    // must still trip the gate. Comparing the raw strings let both through and
    // exited 0 on a replayed nonce.
    let payer = format!("0x{}", "a".repeat(40));
    let hex_nonce = format!("0x{}", "AB".repeat(32));
    let hex_nonce_lower = format!(" 0x{} ", "ab".repeat(32));
    let json = format!(
        r#"[
          {{"success":true,"transaction":"0x{}","network":"eip155:1","payer":"{payer}","nonce":"n1"}},
          {{"success":true,"transaction":"0x{}","network":"eip155:1","payer":"{payer}","nonce":"  n1  "}},
          {{"success":true,"transaction":"0x{}","network":"eip155:1","payer":"{payer}","nonce":"{hex_nonce}"}},
          {{"success":true,"transaction":"0x{}","network":"eip155:1","payer":"{payer}","nonce":"{hex_nonce_lower}"}}
        ]"#,
        "1".repeat(64),
        "2".repeat(64),
        "3".repeat(64),
        "4".repeat(64)
    );
    let output = run(
        &[
            "duplicates",
            "--input",
            "-",
            "--format",
            "json",
            "--fail-on",
            "error",
        ],
        Some(&json),
    );
    assert_eq!(output.status.code(), Some(3), "a replay must trip the gate");
    let text = stdout_text(&output);
    assert_eq!(
        text.matches("duplicate-nonce").count(),
        2,
        "both spelling-only replays must be reported: {text}"
    );
}

#[test]
fn cli_decode_header() {
    use base64::Engine;
    let inner = r#"{"success":true,"transaction":"0x1","network":"eip155:2424","amount":"7"}"#;
    let header = base64::engine::general_purpose::STANDARD.encode(inner);
    let output = run(&["decode", &header], None);
    assert!(output.status.success());
    assert!(stdout_text(&output).contains("\"amount\": \"7\""));
}

#[test]
fn cli_decode_header_with_a_utf8_bom() {
    use base64::Engine;
    let inner = "\u{FEFF}{\"success\":true,\"transaction\":\"0x1\",\"network\":\"eip155:2424\",\"amount\":\"7\"}";
    let header = base64::engine::general_purpose::STANDARD.encode(inner);
    let output = run(&["decode", &header], None);
    assert!(
        output.status.success(),
        "a BOM in the decoded header must not fail: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout_text(&output).contains("\"amount\": \"7\""));

    // The same base64 inside a ledger envelope hits the same path.
    let envelope = format!(r#"{{"paymentResponse":"{header}"}}"#);
    let output = run(&["validate", "--input", "-"], Some(&envelope));
    assert!(
        output.status.success(),
        "an enveloped header with a BOM must validate cleanly: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cli_decode_header_text_with_a_utf8_bom() {
    use base64::Engine;
    let inner = r#"{"success":true,"transaction":"0x1","network":"eip155:2424","amount":"7"}"#;
    let header = base64::engine::general_purpose::STANDARD.encode(inner);
    let with_bom = format!("\u{FEFF}{header}");
    let output = run(&["decode"], Some(&with_bom));
    assert!(
        output.status.success(),
        "a BOM on the base64 header text must not fail: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout_text(&output).contains("\"amount\": \"7\""));
}

#[test]
fn cli_jsonl_with_a_utf8_bom_on_each_line() {
    // A single BOM at byte 0 was already stripped, but concatenating two
    // PowerShell exports leaves U+FEFF at the start of later lines too.
    let jsonl = concat!(
        "\u{FEFF}{\"success\":true,\"transaction\":\"0x1\",\"network\":\"eip155:2424\",\"amount\":\"1\"}\n",
        "\u{FEFF}{\"success\":true,\"transaction\":\"0x2\",\"network\":\"eip155:2424\",\"amount\":\"2\"}\n",
    );
    let output = run(&["ingest", "--input", "-"], Some(jsonl));
    assert!(
        output.status.success(),
        "every JSONL line may carry a BOM: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = stdout_text(&output);
    assert!(text.contains("\"amount\": \"1\""), "{text}");
    assert!(text.contains("\"amount\": \"2\""), "{text}");
}

#[test]
fn cli_ingest_csv_pipeline() {
    let output = run(&["sample"], None);
    let ledger = stdout_text(&output);
    let csv = run(
        &["ingest", "--input", "-", "--format", "csv"],
        Some(&ledger),
    );
    assert!(csv.status.success());
    let text = stdout_text(&csv);
    assert!(text.starts_with("success,transaction,network"));
    assert_eq!(text.lines().count(), 5); // header + 4 records
}

#[test]
fn cli_rejects_a_ledger_record_with_a_repeated_field() {
    // A repeated JSON key is resolved last-one-wins by common parsers. Here it
    // would flip this failed settlement to `success: true` and exit 0, so the
    // CLI must refuse the input as a load error instead.
    let ledger = r#"[{"success":false,"success":true,"transaction":"0x1","network":"eip155:2424","amount":"100"}]"#;
    let output = run(&["ingest", "--input", "-"], Some(ledger));
    assert_eq!(
        output.status.code(),
        Some(1),
        "an ambiguous record is a runtime load error, not a clean ledger"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("duplicate key \"success\""),
        "the refusal must name the repeated field: {stderr}"
    );
    assert!(output.stdout.is_empty(), "nothing should be emitted");
}

#[test]
fn cli_csv_neutralizes_formulas_from_an_external_ledger() {
    // A payer is arbitrary text from a payment response. Spreadsheets evaluate
    // cells beginning with these characters even when RFC 4180 quotes them,
    // so the exported cell must carry a text guard before anything else.
    let ledger = r#"[{"success":true,"transaction":"0xaa","network":"eip155:1","payer":"=HYPERLINK(\"http://evil.example/steal\",\"click me\")"}]"#;
    let csv = run(&["ingest", "--input", "-", "--format", "csv"], Some(ledger));
    assert!(csv.status.success());
    let text = stdout_text(&csv);
    assert!(
        text.contains("'=HYPERLINK"),
        "the formula lost its text guard: {text}"
    );
    assert!(
        !text.contains(",=HYPERLINK") && !text.contains("\n=HYPERLINK"),
        "a cell still starts with a formula: {text}"
    );
}

#[test]
fn cli_report_json_contains_summary_and_issues() {
    let output = run(&["sample"], None);
    let ledger = stdout_text(&output);
    let report = run(
        &["report", "--input", "-", "--format", "json"],
        Some(&ledger),
    );
    assert!(report.status.success());
    let text = stdout_text(&report);
    assert!(text.contains("record_count"));
    assert!(text.contains("duplicate-transaction"));
}

#[test]
fn cli_report_json_is_a_single_parseable_document() {
    // Regression: `report --format json` used to concatenate two independent
    // JSON documents (summary + validation), which no JSON parser accepts.
    let output = run(&["sample"], None);
    let ledger = stdout_text(&output);
    let report = run(
        &["report", "--input", "-", "--format", "json"],
        Some(&ledger),
    );
    assert!(report.status.success());
    let value: serde_json::Value = serde_json::from_str(&stdout_text(&report))
        .expect("report JSON must be one parseable document");
    assert!(value.get("summary").is_some(), "missing summary object");
    assert!(
        value.get("validation").is_some(),
        "missing validation object"
    );
    assert_eq!(value.as_object().map(|m| m.len()), Some(2));
}

#[test]
fn cli_report_csv_has_one_header_and_both_kinds() {
    let output = run(&["sample"], None);
    let ledger = stdout_text(&output);
    let report = run(
        &["report", "--input", "-", "--format", "csv"],
        Some(&ledger),
    );
    assert!(report.status.success());
    let text = stdout_text(&report);
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("section,"))
            .count(),
        1,
        "report CSV must have exactly one header"
    );
    assert!(
        !text.contains("index,code,severity,message"),
        "no second header"
    );
    assert!(text.contains("summary,total"), "summary rows present");
    assert!(text.contains("issue,"), "issue rows present");
    // Every data row must have the same column count as the header.
    let columns = text.lines().next().unwrap().split(',').count();
    for line in text.lines().skip(1).filter(|l| !l.is_empty()) {
        assert_eq!(line.split(',').count(), columns, "ragged CSV row: {line}");
    }
}

// ---- library-level edge cases (boundary tests) ----

#[test]
fn library_sample_has_expected_issues() {
    let report = validate_all(&sample_records());
    assert_eq!(report.errors, 2);
    assert_eq!(report.checked, 4);
}

#[test]
fn library_sample_contains_both_documented_issues() {
    // `sample_records()` documents one duplicate transaction *and* one
    // replayed nonce. The sample is the only demo path for `duplicates`, so
    // if it lacks a replay the "security view" never shows that finding.
    let report = validate_all(&sample_records());
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.code == "duplicate-transaction"),
        "sample must contain the documented duplicate transaction"
    );
    assert!(
        report.issues.iter().any(|i| i.code == "duplicate-nonce"),
        "sample must contain the documented replayed nonce"
    );
}

#[test]
fn library_summary_amounts_are_exact() {
    let summary = summarize(&sample_records());
    assert_eq!(summary.total.amount_atomic, 3_500_000);
    assert_eq!(summary.by_network["eip155:2424"].succeeded, 3);
}

#[test]
fn library_format_atomic_boundaries() {
    assert_eq!(format_atomic(0, 18), "0");
    assert_eq!(format_atomic(1, 18), "0.000000000000000001");
    assert_eq!(format_atomic(u64::MAX as u128, 0), u64::MAX.to_string());
}

// ---- exit-code contract (`--fail-on`) ----
//
// 0 = success, 1 = runtime failure, 2 = usage error (clap), 3 = gate failed.

/// Unique scratch path so concurrently running tests never collide.
fn scratch(name: &str) -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("kxr-{}-{name}", std::process::id()));
    path
}

/// A ledger with no errors but one warning (`zero-amount` on a success).
const WARNING_ONLY_LEDGER: &str = r#"[{"success":true,"transaction":"0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","network":"eip155:2424","amount":"0","payer":"0xdddddddddddddddddddddddddddddddddddddddd","timestamp":"2026-11-17T10:00:00Z"}]"#;

#[test]
fn cli_gate_codes_are_distinct_per_failure_kind() {
    let sample = stdout_text(&run(&["sample", "--format", "json"], None));

    // Clean run: no gate requested.
    let ok = run(&["validate", "--input", "-"], Some(&sample));
    assert_eq!(ok.status.code(), Some(0), "default is informational");

    // Gate requested and tripped.
    let gated = run(
        &["validate", "--input", "-", "--fail-on", "error"],
        Some(&sample),
    );
    assert_eq!(
        gated.status.code(),
        Some(3),
        "gate failure has its own code"
    );

    // Runtime failure: unreadable input.
    let missing = scratch("missing.json");
    let runtime = run(&["validate", "--input", missing.to_str().unwrap()], None);
    assert_eq!(
        runtime.status.code(),
        Some(1),
        "io failure is not a gate failure"
    );

    // Usage error: unknown level, rejected by the parser before any work.
    let usage = run(&["validate", "--fail-on", "bogus"], Some(&sample));
    assert_eq!(usage.status.code(), Some(2), "clap keeps exit code 2");
    let stderr = String::from_utf8_lossy(&usage.stderr);
    assert!(stderr.contains("none, error, warning"), "{stderr}");
}

#[test]
fn cli_report_gate_failure_still_writes_the_artifact() {
    let ledger = scratch("gate-ledger.json");
    let report = scratch("gate-report.json");
    let sample = stdout_text(&run(&["sample", "--format", "json"], None));
    std::fs::write(&ledger, sample).expect("write ledger");

    let output = run(
        &[
            "report",
            "--input",
            ledger.to_str().unwrap(),
            "--output",
            report.to_str().unwrap(),
            "--fail-on",
            "error",
        ],
        None,
    );

    assert_eq!(output.status.code(), Some(3));
    // The operator needs the artifact even when the gate trips.
    let body = std::fs::read_to_string(&report).expect("report must be written before gating");
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("valid JSON report");
    assert!(
        parsed["validation"]["errors"].as_u64().unwrap_or(0) > 0,
        "the sample ledger has a duplicate transaction: {body}"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("gate failed"));
}

#[test]
fn cli_report_html_is_a_standalone_file() {
    // `report --format html --output file.html` must produce one self-contained
    // document that can be opened by double-clicking, with no network deps.
    let ledger = scratch("html-ledger.json");
    let report = scratch("html-report.html");
    let sample = stdout_text(&run(&["sample", "--format", "json"], None));
    std::fs::write(&ledger, sample).expect("write ledger");

    let output = run(
        &[
            "report",
            "--input",
            ledger.to_str().unwrap(),
            "--output",
            report.to_str().unwrap(),
            "--format",
            "html",
        ],
        None,
    );
    assert!(output.status.success());

    let body = std::fs::read_to_string(&report).expect("HTML report written");
    assert!(
        body.starts_with("<!DOCTYPE html>"),
        "must be a full document"
    );
    assert!(body.contains("<style>"), "CSS must be inlined");
    assert!(body.trim_end().ends_with("</html>"));
    assert!(body.contains("By network"), "summary sections present");
    assert!(
        body.contains("Validation findings"),
        "issues section present"
    );
    assert!(
        body.contains("duplicate-transaction"),
        "sample ledger finding must appear: {body}"
    );
    assert!(
        !body.contains("http://") && !body.contains("https://"),
        "no external resources"
    );
}

#[test]
fn cli_report_html_gate_failure_still_writes_the_file() {
    // The exit-code contract is format-independent: a dirty ledger still
    // exits 3 under HTML, but the operator keeps the artifact to inspect.
    let ledger = scratch("html-gate-ledger.json");
    let report = scratch("html-gate-report.html");
    let sample = stdout_text(&run(&["sample", "--format", "json"], None));
    std::fs::write(&ledger, sample).expect("write ledger");

    let output = run(
        &[
            "report",
            "--input",
            ledger.to_str().unwrap(),
            "--output",
            report.to_str().unwrap(),
            "--format",
            "html",
            "--fail-on",
            "error",
        ],
        None,
    );
    assert_eq!(output.status.code(), Some(3));
    let body = std::fs::read_to_string(&report).expect("HTML report written before gating");
    assert!(body.starts_with("<!DOCTYPE html>"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("gate failed"));
}

#[test]
fn cli_gate_threshold_separates_errors_from_warnings() {
    // One warning, zero errors.
    let lenient = run(
        &["validate", "--input", "-", "--fail-on", "error"],
        Some(WARNING_ONLY_LEDGER),
    );
    assert_eq!(
        lenient.status.code(),
        Some(0),
        "warnings only: error gate passes"
    );

    let strict = run(
        &["validate", "--input", "-", "--fail-on", "warning"],
        Some(WARNING_ONLY_LEDGER),
    );
    assert_eq!(
        strict.status.code(),
        Some(3),
        "warnings only: warning gate trips"
    );
}

#[test]
fn cli_duplicates_honours_the_gate() {
    let sample = stdout_text(&run(&["sample", "--format", "json"], None));
    let plain = run(&["duplicates", "--input", "-"], Some(&sample));
    assert_eq!(plain.status.code(), Some(0));

    let gated = run(
        &["duplicates", "--input", "-", "--fail-on", "error"],
        Some(&sample),
    );
    assert_eq!(gated.status.code(), Some(3));
    assert!(stdout_text(&gated).contains("duplicate-transaction"));
}

#[test]
fn cli_strict_alias_maps_to_fail_on_error() {
    let sample = stdout_text(&run(&["sample", "--format", "json"], None));
    let strict = run(&["validate", "--input", "-", "--strict"], Some(&sample));
    assert_eq!(strict.status.code(), Some(3), "--strict == --fail-on error");

    // `--strict` may only tighten, never relax, an explicit threshold.
    let both = run(
        &["validate", "--input", "-", "--strict", "--fail-on", "none"],
        Some(&sample),
    );
    assert_eq!(both.status.code(), Some(3));
}

// ---------------------------------------------------------------------------
// `reconcile`: local ledger vs facilitator ledger
// ---------------------------------------------------------------------------

/// A ledger file in the system temp dir that deletes itself on drop.
struct TempLedger(std::path::PathBuf);

impl TempLedger {
    fn new(name: &str, body: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("kx402-cli-{}-{name}.json", std::process::id()));
        std::fs::write(&path, body).expect("write temp ledger");
        Self(path)
    }

    fn path(&self) -> &str {
        self.0.to_str().expect("utf-8 temp path")
    }
}

impl Drop for TempLedger {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

const LOCAL_LEDGER: &str = r#"[
  {"success":true,"transaction":"0xAAA1","network":"eip155:2424","amount":"1500000"},
  {"success":true,"transaction":"0xAAA2","network":"eip155:2424","amount":"500000"},
  {"success":true,"transaction":"0xAAA3","network":"eip155:2424","amount":"250000"},
  {"success":false,"transaction":"","network":"eip155:2424","errorReason":"insufficient_funds"}
]"#;

const FACILITATOR_LEDGER: &str = r#"[
  {"success":true,"transaction":"0xaaa1","network":"eip155:2424","amount":"1500000"},
  {"success":true,"transaction":"0xAAA2","network":"eip155:2424","amount":"400000"},
  {"success":true,"transaction":"0xAAA4","network":"eip155:2424","amount":"900000"}
]"#;

#[test]
fn cli_reconcile_reports_both_directions_and_mismatches() {
    let local = TempLedger::new("local", LOCAL_LEDGER);
    let facilitator = TempLedger::new("facilitator", FACILITATOR_LEDGER);

    let output = run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
        ],
        None,
    );
    assert_eq!(output.status.code(), Some(0), "no gate by default");

    let text = stdout_text(&output);
    // `0xAAA1` vs `0xaaa1` must still pair: hex case is not meaningful.
    assert!(text.contains("Matched: 1"), "{text}");
    assert!(
        text.contains("0xAAA2 local=500000 facilitator=400000"),
        "{text}"
    );
    assert!(
        text.contains("0xAAA3"),
        "local-only settlement missing: {text}"
    );
    assert!(
        text.contains("0xAAA4"),
        "facilitator-only settlement missing: {text}"
    );
    // The failed record has no on-chain settlement, so it is skipped, not diffed.
    assert!(text.contains("1 failed"), "{text}");
}

#[test]
fn cli_reconcile_gate_uses_exit_code_3() {
    let local = TempLedger::new("gate-local", LOCAL_LEDGER);
    let facilitator = TempLedger::new("gate-facilitator", FACILITATOR_LEDGER);

    let gated = run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
            "--fail-on",
            "error",
        ],
        None,
    );
    assert_eq!(gated.status.code(), Some(3));
    assert!(stdout_text(&gated).contains("amount mismatches"));
}

#[test]
fn cli_reconcile_clean_pair_exits_zero_under_any_threshold() {
    let ledger = r#"[{"success":true,"transaction":"0xaa","network":"eip155:2424","amount":"1"}]"#;
    let local = TempLedger::new("clean-local", ledger);
    let facilitator = TempLedger::new("clean-facilitator", ledger);

    for level in ["none", "error", "warning"] {
        let output = run(
            &[
                "reconcile",
                "--local",
                local.path(),
                "--facilitator",
                facilitator.path(),
                "--fail-on",
                level,
            ],
            None,
        );
        assert_eq!(
            output.status.code(),
            Some(0),
            "fail-on={level} on a clean pair"
        );
    }
}

#[test]
fn cli_reconcile_json_is_one_parseable_document() {
    let local = TempLedger::new("json-local", LOCAL_LEDGER);
    let facilitator = TempLedger::new("json-facilitator", FACILITATOR_LEDGER);

    let output = run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
            "--format",
            "json",
        ],
        None,
    );
    let value: serde_json::Value =
        serde_json::from_str(&stdout_text(&output)).expect("reconcile JSON must parse");
    assert_eq!(value["matched"], 1);
    assert_eq!(value["amount_mismatch"].as_array().unwrap().len(), 1);
    assert_eq!(value["only_local"].as_array().unwrap().len(), 1);
    assert_eq!(value["only_facilitator"].as_array().unwrap().len(), 1);
    assert_eq!(value["skipped_failed"], 1);
}

#[test]
fn cli_reconcile_unidentified_success_is_a_warning_not_an_error() {
    let local = TempLedger::new(
        "unidentified-local",
        r#"[{"success":true,"transaction":"","network":"eip155:2424","amount":"1"}]"#,
    );
    let facilitator = TempLedger::new("unidentified-facilitator", "[]");

    // No errors, one warning: `--fail-on error` passes, `--fail-on warning` trips.
    let at_error = run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
            "--fail-on",
            "error",
        ],
        None,
    );
    assert_eq!(at_error.status.code(), Some(0));

    let at_warning = run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
            "--fail-on",
            "warning",
        ],
        None,
    );
    assert_eq!(at_warning.status.code(), Some(3));
    assert!(stdout_text(&at_warning).contains("WARNING"));
}

#[test]
fn cli_reconcile_missing_file_is_a_runtime_failure() {
    let local = TempLedger::new("missing-local", "[]");
    let output = run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            "/nonexistent/kite-x402-reconciler/facilitator.json",
        ],
        None,
    );
    // 1 (runtime failure), never 3 (gate): an unreadable input is not a finding.
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn cli_reconcile_both_sides_from_stdin_is_a_usage_error() {
    // Two `-` paths cannot both read the same stdin: the second read hits EOF
    // and invents an empty facilitator ledger, so every local record becomes
    // `only local`. That is a bad invocation (2), not a ledger disagreement.
    let output = run(
        &["reconcile", "--local", "-", "--facilitator", "-"],
        Some(r#"[{"success":true,"transaction":"0x1","network":"eip155:2424","amount":"100"}]"#),
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(stdout_text(&output).is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("stdin"));

    // One side from stdin remains supported: only the combination is refused.
    let entry = r#"{"success":true,"transaction":"0x1","network":"eip155:2424","amount":"100"}"#;
    let facilitator = TempLedger::new("stdin-local-facilitator", &format!("[{entry}]"));
    let ok = run(
        &[
            "reconcile",
            "--local",
            "-",
            "--facilitator",
            facilitator.path(),
        ],
        Some(entry),
    );
    assert_eq!(ok.status.code(), Some(0));
    assert!(stdout_text(&ok).contains("Matched: 1"));
}

// ---------------------------------------------------------------------------
// `reconcile`: CAIP-2 network is part of the settlement identity
// ---------------------------------------------------------------------------

const MAINNET_ENTRY: &str =
    r#"{"success":true,"transaction":"0xAA","network":"eip155:2424","amount":"1000"}"#;
const OTHER_CHAIN_ENTRY: &str =
    r#"{"success":true,"transaction":"0xaa","network":"eip155:9999","amount":"1000"}"#;

#[test]
fn cli_reconcile_network_mismatch_is_a_finding_in_all_formats() {
    let local = TempLedger::new("net-local", &format!("[{MAINNET_ENTRY}]"));
    let facilitator = TempLedger::new("net-facilitator", &format!("[{OTHER_CHAIN_ENTRY}]"));

    // Text: header counts it and the detailed section explains both sides.
    let text = run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
        ],
        None,
    );
    assert_eq!(text.status.code(), Some(0), "no gate configured");
    let body = stdout_text(&text);
    assert!(body.contains("network mismatches: 1"), "{body}");
    assert!(
        body.contains("0xAA local=eip155:2424 facilitator=eip155:9999"),
        "{body}"
    );
    assert!(body.contains("Matched: 0"), "{body}");

    // JSON: the structured finding is machine-readable.
    let json = run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
            "--format",
            "json",
        ],
        None,
    );
    let value: serde_json::Value =
        serde_json::from_str(&stdout_text(&json)).expect("one parseable JSON document");
    assert_eq!(value["network_mismatch"].as_array().unwrap().len(), 1);
    assert_eq!(value["network_mismatch"][0]["local_network"], "eip155:2424");
    assert_eq!(
        value["network_mismatch"][0]["facilitator_network"],
        "eip155:9999"
    );
    assert_eq!(value["matched"], 0);

    // CSV: one header, the new finding kind as its own section.
    let csv = run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
            "--format",
            "csv",
        ],
        None,
    );
    let csv_body = stdout_text(&csv);
    let rows: Vec<&str> = csv_body.lines().collect();
    assert_eq!(
        rows[0],
        "section,transaction,local_amount,facilitator_amount,network,facilitator_network,payer,policy_digest,policy_gate,policy_source"
    );
    assert!(rows[1].starts_with("network_mismatch,0xAA,,,"), "{rows:?}");
    assert!(
        rows[1].ends_with(",,,"),
        "a run without a policy must not claim one: {rows:?}"
    );
    assert_eq!(rows.len(), 2);
}

#[test]
fn cli_reconcile_network_mismatch_trips_the_error_gate() {
    let local = TempLedger::new("gate-net-local", &format!("[{MAINNET_ENTRY}]"));
    let facilitator = TempLedger::new("gate-net-facilitator", &format!("[{OTHER_CHAIN_ENTRY}]"));

    let gated = run(
        &[
            "reconcile",
            "--local",
            local.path(),
            "--facilitator",
            facilitator.path(),
            "--fail-on",
            "error",
        ],
        None,
    );
    assert_eq!(gated.status.code(), Some(3));
    assert!(stdout_text(&gated).contains("network mismatches: 1"));
}

#[test]
fn cli_does_not_panic_when_stdout_closes_early() {
    // Piping output into `head` closes the read end while the CLI is still
    // writing. Rust ignores SIGPIPE by default, so print! receives BrokenPipe
    // and panics with exit 101 — outside the 0/1/2/3 exit-code contract.
    let mut body = String::from("[");
    for i in 0..4000 {
        if i > 0 {
            body.push(',');
        }
        body.push_str(&format!(
            r#"{{"success":true,"transaction":"0x{i:x}","network":"eip155:2424","amount":"100"}}"#
        ));
    }
    body.push(']');
    let ledger = TempLedger::new("broken-pipe", &body);
    let mut child = bin()
        .args(["summary", "--input", ledger.path(), "--format", "csv"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn binary");
    // Close the read end before the CLI writes anything, so the first write
    // deterministically hits EPIPE rather than racing with the pipe buffer.
    drop(child.stdout.take());
    let status = child.wait().expect("wait");
    assert_eq!(
        status.code(),
        Some(0),
        "a closed pipe must exit cleanly, not panic or report a ledger failure"
    );
}

/// Run the binary with a stderr pipe whose read end is already closed, so
/// every diagnostic write deterministically hits `BrokenPipe` instead of
/// racing with the pipe buffer (as `2>&1 | head -1` does in real use).
fn run_with_closed_stderr(args: &[&str]) -> std::process::ExitStatus {
    let mut child = bin()
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn binary");
    drop(child.stderr.take());
    child.wait().expect("wait")
}

#[test]
fn cli_diagnostics_are_newline_terminated_lines() {
    // Every diagnostic used to go through `eprintln!`, which terminates the
    // line. When the writes moved to the shared stderr writer, the terminator
    // was lost: `error: ...` ran straight into the shell prompt and a pipeline
    // merging `2>&1` glued the reason to the next command's output.
    let clean = TempLedger::new(
        "diag-clean",
        r#"[{"success":true,"transaction":"0x1","network":"eip155:2424","amount":"100"}]"#,
    );
    let dirty = TempLedger::new(
        "diag-dirty",
        r#"[{"success":false,"transaction":"0x1","network":"eip155:2424"}]"#,
    );
    let out_path = TempLedger::new("diag-report", "");
    let strict = TempLedger::new(
        "diag-strict",
        r#"{"version":1,"networks":[],"rules":{},"gate":{"fail_on":"warning"}}"#,
    );
    let lenient = TempLedger::new(
        "diag-lenient",
        r#"{"version":1,"networks":[],"rules":{},"gate":{"fail_on":"none"}}"#,
    );

    let cases: [(&[&str], Option<&str>, i32, &str); 4] = [
        (
            &["validate", "--policy", "/nonexistent/kite-x402-policy.json"],
            Some("[]"),
            1,
            "error:",
        ),
        (
            &["validate", "--input", dirty.path(), "--fail-on", "error"],
            None,
            3,
            "gate failed:",
        ),
        (
            &[
                "report",
                "--input",
                clean.path(),
                "--output",
                out_path.path(),
                "--format",
                "text",
            ],
            None,
            0,
            "report written to",
        ),
        (
            &["policy", "diff", strict.path(), lenient.path()],
            None,
            3,
            "changeset loosens",
        ),
    ];

    for (args, stdin, expected_code, prefix) in cases {
        let output = run(args, stdin);
        assert_eq!(
            output.status.code(),
            Some(expected_code),
            "{args:?} must keep its exit code"
        );
        let stderr = String::from_utf8(output.stderr).expect("utf-8 stderr");
        assert!(
            stderr.starts_with(prefix),
            "{args:?} diagnostic changed shape: {stderr:?}"
        );
        assert!(
            stderr.ends_with('\n'),
            "{args:?} diagnostic must end with a newline: {stderr:?}"
        );
        assert_eq!(
            stderr.lines().count(),
            1,
            "{args:?} diagnostic must stay one complete line: {stderr:?}"
        );
    }
}

#[test]
fn cli_does_not_panic_when_stderr_closes_early() {
    let clean = TempLedger::new(
        "stderr-detached",
        r#"[{"success":true,"transaction":"0x1","network":"eip155:2424","amount":"100"}]"#,
    );
    let dirty = TempLedger::new(
        "stderr-dirty",
        r#"[{"success":false,"transaction":"0x1","network":"eip155:2424"}]"#,
    );
    let out_path = TempLedger::new("stderr-report", "");

    // Three different diagnostic writes share one contract: the status printed
    // to stderr ("report written to"), the gate failure, and Failure::exit's
    // error message. None of them may turn into Rust's panic status 101.
    assert_eq!(
        run_with_closed_stderr(&[
            "report",
            "--input",
            clean.path(),
            "--output",
            out_path.path(),
            "--format",
            "text",
        ])
        .code(),
        Some(0),
        "a closed diagnostic pipe must not fail a successful report"
    );
    assert_eq!(
        run_with_closed_stderr(&["validate", "--input", dirty.path(), "--fail-on", "error",])
            .code(),
        Some(3),
        "a closed diagnostic pipe must still report the gate status"
    );
    assert_eq!(
        run_with_closed_stderr(&[
            "validate",
            "--policy",
            "/nonexistent/kite-x402-policy.json",
            "--input",
            clean.path(),
        ])
        .code(),
        Some(1),
        "a closed diagnostic pipe must still report a runtime failure"
    );
}

#[cfg(all(unix, feature = "web"))]
#[test]
fn cli_serve_startup_diagnostic_is_a_complete_line() {
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    let mut child = bin()
        .args(["serve", "--port", "0"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn serve");
    let stderr = child.stderr.take().expect("piped stderr");
    let (sender, receiver) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut line = String::new();
        // `read_line` only returns once the terminator arrives. Without one the
        // banner is unreadable by any line-oriented log collector.
        let _ = BufReader::new(stderr).read_line(&mut line);
        let _ = sender.send(line);
    });
    let line = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("serve must print a newline-terminated startup line");
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    assert!(
        line.starts_with("kite-x402-reconciler web UI:"),
        "unexpected startup line: {line:?}"
    );
    assert!(
        line.ends_with('\n'),
        "startup line must end with a newline: {line:?}"
    );
}

#[cfg(all(unix, feature = "web"))]
#[test]
fn cli_serve_does_not_panic_when_stderr_closes_early() {
    use std::thread;
    use std::time::Duration;

    let mut child = bin()
        .args(["serve", "--port", "0"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn serve");
    drop(child.stderr.take());
    // Long enough for the server to start and attempt its startup diagnostic.
    thread::sleep(Duration::from_millis(300));
    let status = child.try_wait().expect("wait");
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        status.is_none(),
        "a closed diagnostic pipe must not panic the local web UI (status {status:?})"
    );
}

#[test]
fn cli_text_outputs_do_not_let_a_payer_forge_a_summary_line() {
    // An export can carry arbitrary text in `payer`. In text mode the forged
    // line looked identical to the tool's own `Records:` header, so a reader
    // grepping a report for the grand total could be shown the attacker's
    // number instead of the reconciled one.
    let forged = "Records: 999999 | succeeded: 999999 | failed: 0 | total atomic: 999999";
    let body = format!(
        "[{{\"success\":true,\"transaction\":\"0x1\",\"network\":\"eip155:2424\",\"amount\":\"100\",\"payer\":\"0xabc\\n{forged}\"}}]"
    );
    let ledger = TempLedger::new("text-injection", &body);
    let out = run(
        &["summary", "--input", ledger.path(), "--format", "text"],
        None,
    );
    assert_eq!(out.status.code(), Some(0));
    let text = stdout_text(&out);
    assert!(
        !text
            .lines()
            .any(|line| line.trim_start().starts_with("Records: 999999")),
        "a payer must not forge a summary line:\n{text}"
    );
    assert!(
        text.contains("0xabc\\nRecords: 999999"),
        "the escaped payer must still show its original value:\n{text}"
    );
    assert!(
        text.lines().any(|line| line.starts_with("Records: 1 |")),
        "the real total must remain intact:\n{text}"
    );
}
