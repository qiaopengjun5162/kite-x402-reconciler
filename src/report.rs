//! Reporting: render validation reports, summaries and records as JSON, CSV,
//! HTML or human-readable tables.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::diff::LedgerDiff;
use crate::model::SettlementRecord;
use crate::policy::PolicyProvenance;
use crate::reconcile::{Group, Summary, Totals};
use crate::validate::ValidationReport;

/// Output format selected on the CLI.
///
/// Adding a variant is a semver-minor change for callers that exhaustively
/// match on this enum; the CLI itself handles every variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Human-readable table.
    Text,
    /// JSON document.
    Json,
    /// Comma-separated values.
    Csv,
    /// Self-contained HTML document, viewable by double-clicking the file.
    Html,
}

impl std::str::FromStr for Format {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "csv" => Ok(Self::Csv),
            "html" => Ok(Self::Html),
            other => Err(format!("unknown format: {other} (use text/json/csv/html)")),
        }
    }
}

/// Render an optional field for human output without leaking Rust's `Option`
/// debug formatting (`Some("999")`) into a CLI the operator reads.
fn shown(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("(none)")
}

/// Escape one field for CSV per RFC 4180, and keep spreadsheet software from
/// evaluating it.
///
/// Quoting is an encoding rule, not a safety boundary: Excel and Sheets still
/// execute a cell whose first character is `=`, `+`, `-` or `@`, quoted or not,
/// and a payer or network is text an arbitrary counterpart supplied. A leading
/// apostrophe makes such a cell text on open; the original bytes remain in the
/// file after it, so the value is not lost. Leading whitespace is skipped when
/// deciding, because `  =1+1` is a formula too — and the apostrophe is placed
/// before that whitespace so it stays the first character.
fn csv_field(value: &str) -> String {
    let starts_formula = value
        .trim_start_matches(char::is_whitespace)
        .starts_with(['=', '+', '-', '@']);
    let value = if starts_formula {
        format!("'{value}")
    } else {
        value.to_owned()
    };
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

fn to_json_pretty<T: Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string_pretty(value).expect("serialization to string cannot fail")
}

/// Assemble one RFC 4180 row from already-escaped fields.
///
/// One join for every CSV renderer: a hand-written `format!` per renderer was
/// another place to forget a trailing comma when a column was added.
fn csv_row(fields: &[String]) -> String {
    let mut line = fields.join(",");
    line.push('\n');
    line
}

/// The policy columns appended to every machine-facing CSV.
///
/// Appended rather than inserted so a consumer reading the original leading
/// columns by position keeps working. A provenance-free artifact leaves them
/// empty, which is distinct from claiming a policy.
const POLICY_CSV_COLUMNS: &str = ",policy_digest,policy_gate,policy_source";

/// The three policy cells for one CSV row, in [`POLICY_CSV_COLUMNS`] order.
fn policy_csv_fields(provenance: Option<&PolicyProvenance>) -> [String; 3] {
    match provenance {
        Some(policy) => [
            csv_field(&policy.digest),
            csv_field(policy.gate.as_str()),
            csv_field(policy.source.as_deref().unwrap_or("")),
        ],
        None => [String::new(), String::new(), String::new()],
    }
}

/// Append the policy cells to one already-escaped CSV row.
fn with_policy_csv(fields: &mut Vec<String>, provenance: Option<&PolicyProvenance>) {
    fields.extend(policy_csv_fields(provenance));
}

/// One line naming the policy an artifact was judged under.
///
/// The digest is the point: "clean" is only meaningful together with the rules
/// that produced it, so a report that cannot name its policy is not auditable.
fn policy_line(provenance: &PolicyProvenance) -> String {
    let mut line = format!("{}  gate={}", provenance.digest, provenance.gate.as_str());
    if let Some(source) = &provenance.source {
        line.push_str(&format!("  source={}", text_field(source)));
    }
    line
}

/// The same three facts in an HTML paragraph, shared by all three HTML views.
///
/// `validate --format html` used to print only the digest and the gate. A
/// reviewer looking at that file could verify *which rules* ran but not find
/// the file they came from — the one fact that makes the digest actionable.
fn html_policy(provenance: &PolicyProvenance) -> String {
    let mut out = format!(
        "<p class=\"sub\">Policy <code>{}</code> · gate {}",
        html_escape(&provenance.digest),
        html_escape(provenance.gate.as_str())
    );
    if let Some(source) = &provenance.source {
        out.push_str(&format!(" · {}</p>", html_escape(source)));
    } else {
        out.push_str("</p>");
    }
    out
}

/// Keep an external string on one line in text audit artifacts.
///
/// Text reports are audit artifacts too. HTML escapes markup and CSV
/// neutralizes formula cells, but text printed external strings verbatim: a
/// `payer` containing `\nRecords: ...` forged a second summary header in
/// `summary --format text`, and a reused payer forged a `WARNING:` line in
/// `validate --format text`. A policy path with a newline forged a second
/// `policy sha256:...` or `verdict   unchanged` line in `policy show` and
/// `policy diff`. Escaping control characters (including Unicode line
/// separators) keeps every line attributable to one renderer, while ordinary
/// values stay byte-identical. Shared by every text artifact in the crate so
/// there is one definition of "one line".
pub(crate) fn text_field(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => {
                out.push_str(&format!("\\u{{{:x}}}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// Escape a value before embedding it in HTML.
///
/// Settlement records are external input (hand-edited exports, header
/// decodes). Rendering a `payer` or `errorMessage` containing `<script>` into
/// a report would turn the report into an XSS vector when opened in a
/// browser, so every dynamic value must pass through here first.
fn html_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Inline stylesheet so the report is a single self-contained file: no outer
/// CSS, no JS, no network. Colors are chosen to be legible on a light page.
const HTML_STYLE: &str = ":root{color-scheme:light}\
body{margin:0;padding:24px;font:14px/1.6 -apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif;color:#1f2937;background:#f9fafb}\
main{max-width:960px;margin:0 auto}h1{font-size:22px;margin:0 0 4px}\
h2{font-size:16px;margin:28px 0 10px}p.sub{color:#6b7280;margin:0 0 20px}\
.cards{display:flex;gap:12px;flex-wrap:wrap;margin:16px 0 8px}\
.card{flex:1 1 140px;background:#fff;border:1px solid #e5e7eb;border-radius:10px;padding:12px 16px}\
.card .k{font-size:12px;color:#6b7280}.card .v{font-size:22px;font-weight:600;margin-top:4px}\
.card.err .v{color:#b91c1c}.card.warn .v{color:#b45309}.card.ok .v{color:#047857}\
table{border-collapse:collapse;width:100%;background:#fff;border:1px solid #e5e7eb;border-radius:8px;overflow:hidden}\
th,td{text-align:left;padding:8px 12px;border-bottom:1px solid #f3f4f6}\
th{background:#f9fafb;color:#4b5563;font-weight:600;font-size:12px}\n\
tr:last-child td{border-bottom:0}\n\
.tag{display:inline-block;padding:1px 8px;border-radius:999px;font-size:12px;font-weight:600}\n\
.tag.error{background:#fee2e2;color:#991b1b}.tag.warning{background:#fef3c7;color:#92400e}\n\
.note{background:#fef3c7;border:1px solid #fcd34d;border-radius:8px;padding:10px 14px;margin:12px 0}\n\
code{font:12px/1.5 ui-monospace,SFMono-Regular,Menlo,monospace}\n\
.empty{color:#6b7280;font-style:italic}\n";

/// Wrap a body fragment in a complete HTML5 document.
fn html_document(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n<style>\n{}\n</style>\n</head>\n<body>\n<main>\n{}\n</main>\n</body>\n</html>\n",
        html_escape(title),
        HTML_STYLE,
        body
    )
}

/// One summary card (label + value, with an optional color class).
fn html_card(label: &str, value: &str, class: &str) -> String {
    format!(
        "<div class=\"card {}\"><div class=\"k\">{}</div><div class=\"v\">{}</div></div>",
        class,
        html_escape(label),
        html_escape(value)
    )
}

/// Warnings about a total that does not account for every successful amount.
///
/// Both the text view and the HTML overview render this single list, so they
/// cannot disagree about which causes of an incomplete total are surfaced.
fn incomplete_total_warnings(totals: &Totals) -> Vec<String> {
    let mut notes = Vec::new();
    if totals.amount_overflows > 0 {
        notes.push(format!(
            "WARNING: {} amount(s) exceeded u128::MAX and were NOT counted; the total is incomplete.",
            totals.amount_overflows
        ));
    }
    if totals.amount_unavailable > 0 {
        notes.push(format!(
            "WARNING: {} successful record(s) had a missing or invalid amount; the total is incomplete.",
            totals.amount_unavailable
        ));
    }
    notes
}

/// Render the overview cards shared by `report` and `summary`.
fn html_summary_cards(summary: &Summary) -> String {
    let mut out = String::from("<div class=\"cards\">");
    out.push_str(&html_card("Records", &summary.total.count.to_string(), ""));
    out.push_str(&html_card(
        "Succeeded",
        &summary.total.succeeded.to_string(),
        "ok",
    ));
    out.push_str(&html_card(
        "Failed",
        &summary.total.failed.to_string(),
        if summary.total.failed > 0 { "warn" } else { "" },
    ));
    out.push_str(&html_card(
        "Total (atomic)",
        &summary.total.amount_atomic.to_string(),
        "",
    ));
    out.push_str("</div>");
    for note in incomplete_total_warnings(&summary.total) {
        out.push_str(&format!("<div class=\"note\">{note}</div>"));
    }
    out
}

/// Render one network/payer/day group as an HTML table.
fn html_totals_table(groups: &BTreeMap<String, Totals>) -> String {
    if groups.is_empty() {
        return "<p class=\"empty\">No records.</p>".to_owned();
    }
    let mut out = String::from(
        "<table><thead><tr><th>Key</th><th>Count</th><th>OK</th><th>Fail</th><th>Amount (atomic)</th><th>No amount</th><th>Overflow</th></tr></thead><tbody>",
    );
    for (key, totals) in groups {
        out.push_str(&format!(
            "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            html_escape(key),
            totals.count,
            totals.succeeded,
            totals.failed,
            totals.amount_atomic,
            totals.amount_unavailable,
            totals.amount_overflows
        ));
    }
    out.push_str("</tbody></table>");
    out
}

/// The errors/warnings card pair, painted only when non-zero.
///
/// Two HTML views show these same two numbers under the same rule, and that
/// rule is what makes a clean ledger *look* clean — so it is written once
/// rather than twice. A copy is a second place for a `> 0` to be inverted.
fn html_findings_cards(errors: usize, warnings: usize) -> String {
    let mut out = String::from("<div class=\"cards\">");
    out.push_str(&html_card(
        "Errors",
        &errors.to_string(),
        if errors > 0 { "err" } else { "" },
    ));
    out.push_str(&html_card(
        "Warnings",
        &warnings.to_string(),
        if warnings > 0 { "warn" } else { "" },
    ));
    out.push_str("</div>");
    out
}

/// The narrowest key column the text report will use.
///
/// A floor, not a fixed width: with a short key like `eip155:1` the counters
/// would otherwise start immediately after it and read as a continuation of
/// the heading above them.
const MIN_KEY_WIDTH: usize = 12;

/// Rows of one breakdown for the text report.
///
/// The key column is as wide as the widest key *of this breakdown*: a payer
/// address is 42 characters and a CAIP-2 network id is not, so a single fixed
/// width would either misalign every payer row or leave a canyon in the network
/// table. The numeric columns are identical across breakdowns so two sections
/// can be read against each other.
fn text_group_rows(group: &Group<'_>) -> String {
    if group.totals.is_empty() {
        return "  (no records)\n".to_owned();
    }
    let rows: Vec<(String, &Totals)> = group
        .totals
        .iter()
        .map(|(key, totals)| (text_field(key), totals))
        .collect();
    let width = rows
        .iter()
        .map(|(key, _)| key.chars().count())
        .max()
        .unwrap_or(0)
        .max(MIN_KEY_WIDTH);
    let mut out = String::new();
    for (key, totals) in rows {
        out.push_str(&format!(
            "  {key:<width$}  count={:<4} ok={:<4} fail={:<4} atomic={}\n",
            totals.count, totals.succeeded, totals.failed, totals.amount_atomic
        ));
    }
    out
}

/// Render already-escaped rows under plain headers.
///
/// Callers escape each cell with [`html_escape`] before passing them here;
/// the header strings are compile-time literals owned by this crate.
fn html_rows_table<const N: usize>(headers: &[&str], rows: &[[String; N]]) -> String {
    if rows.is_empty() {
        return "<p class=\"empty\">None.</p>".to_owned();
    }
    let mut out = String::from("<table><thead><tr>");
    for header in headers {
        out.push_str(&format!("<th>{}</th>", html_escape(header)));
    }
    out.push_str("</tr></thead><tbody>");
    for row in rows {
        out.push_str("<tr>");
        for cell in row {
            out.push_str(&format!("<td>{}</td>", cell));
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table>");
    out
}

/// Render validation findings as an HTML table with colored severity tags.
fn html_issues_table(report: &ValidationReport) -> String {
    if report.issues.is_empty() {
        return "<p class=\"empty\">No findings — this ledger is clean.</p>".to_owned();
    }
    let mut out = String::from(
        "<table><thead><tr><th>#</th><th>Severity</th><th>Code</th><th>Message</th></tr></thead><tbody>",
    );
    for issue in &report.issues {
        // The tag text and the CSS class are deliberately the same word: both
        // come from the severity, so the stylesheet cannot be missing a class
        // that a rendering path emits.
        let tag = issue.severity.as_str();
        out.push_str(&format!(
            "<tr><td>{}</td><td><span class=\"tag {tag}\">{tag}</span></td><td><code>{}</code></td><td>{}</td></tr>",
            issue.index,
            html_escape(issue.code),
            html_escape(&issue.message)
        ));
    }
    out.push_str("</tbody></table>");
    out
}

/// Render a validation report.
pub fn render_validation(report: &ValidationReport, format: Format) -> String {
    match format {
        Format::Json => to_json_pretty(report),
        Format::Html => {
            let mut body = String::from("<h1>Validation report</h1>");
            body.push_str(&format!(
                "<p class=\"sub\">Checked {} record(s)</p>",
                report.checked
            ));
            if let Some(policy) = &report.policy {
                body.push_str(&html_policy(policy));
            }
            body.push_str(&html_findings_cards(report.errors, report.warnings));
            body.push_str(&html_issues_table(report));
            html_document("Validation report", &body)
        }
        Format::Csv => {
            let mut out = format!("index,code,severity,message{POLICY_CSV_COLUMNS}\n");
            for issue in &report.issues {
                let mut fields = vec![
                    issue.index.to_string(),
                    csv_field(issue.code),
                    csv_field(issue.severity.as_str()),
                    csv_field(&issue.message),
                ];
                with_policy_csv(&mut fields, report.policy.as_ref());
                out.push_str(&csv_row(&fields));
            }
            // A clean ledger has no finding rows, which used to leave a CSV
            // containing nothing but a header — indistinguishable from a run
            // under no policy at all. One row with empty finding fields keeps
            // the verdict attributable.
            if report.issues.is_empty() && report.policy.is_some() {
                let mut fields = vec![String::new(), String::new(), String::new(), String::new()];
                with_policy_csv(&mut fields, report.policy.as_ref());
                out.push_str(&csv_row(&fields));
            }
            out
        }
        Format::Text => {
            let mut out = format!(
                "Validated {} record(s): {} error(s), {} warning(s)\n",
                report.checked, report.errors, report.warnings
            );
            if let Some(policy) = &report.policy {
                out.push_str(&format!("policy {}\n", policy_line(policy)));
            }
            for issue in &report.issues {
                // `{:<5}` is the width of the longest label: the severity owns
                // the word, the report owns the column.
                out.push_str(&format!(
                    "  [{:<5}] #{} {} — {}\n",
                    issue.severity.label(),
                    issue.index,
                    issue.code,
                    text_field(&issue.message)
                ));
            }
            out
        }
    }
}

/// Render an aggregated summary.
pub fn render_summary(summary: &Summary, format: Format) -> String {
    match format {
        Format::Json => to_json_pretty(summary),
        Format::Html => {
            let mut body = String::from("<h1>Settlement summary</h1>");
            body.push_str("<p class=\"sub\">Exact u128 atomic-unit totals · days in UTC</p>");
            body.push_str(&html_summary_cards(summary));
            for group in summary.groups() {
                body.push_str(&format!("<h2>{}</h2>", html_escape(group.heading)));
                body.push_str(&html_totals_table(group.totals));
            }
            html_document("Settlement summary", &body)
        }
        Format::Csv => {
            let mut out = String::from(
                "group,key,count,succeeded,failed,amount_atomic,amount_unavailable,amount_overflows\n",
            );
            for group in summary.groups() {
                for (key, totals) in group.totals {
                    out.push_str(&format!(
                        "{},{},{},{},{},{},{},{}\n",
                        group.label,
                        csv_field(key),
                        totals.count,
                        totals.succeeded,
                        totals.failed,
                        totals.amount_atomic,
                        totals.amount_unavailable,
                        totals.amount_overflows
                    ));
                }
            }
            out
        }
        Format::Text => {
            let mut out = format!(
                "Records: {} | succeeded: {} | failed: {} | total atomic: {}\n",
                summary.total.count,
                summary.total.succeeded,
                summary.total.failed,
                summary.total.amount_atomic
            );
            for note in incomplete_total_warnings(&summary.total) {
                out.push('\n');
                out.push_str(&note);
                out.push('\n');
            }
            for group in summary.groups() {
                out.push_str(&format!("\n{}:\n", group.heading));
                out.push_str(&text_group_rows(&group));
            }
            out
        }
    }
}

/// Render a complete reconciliation report (summary + validation issues) as a
/// single document.
///
/// For JSON this is one object with `summary` and `validation` keys — NOT two
/// concatenated JSON documents (which would be invalid JSON and unparsable).
/// Text and CSV keep the historic two-section layout.
pub fn render_full_report(
    summary: &Summary,
    validation: &ValidationReport,
    format: Format,
) -> String {
    #[derive(Serialize)]
    struct FullReport<'a> {
        summary: &'a Summary,
        validation: &'a ValidationReport,
    }

    match format {
        Format::Json => to_json_pretty(&FullReport {
            summary,
            validation,
        }),
        Format::Html => {
            let mut body = String::from("<h1>x402 settlement report</h1>");
            body.push_str("<p class=\"sub\">Offline audit · exact atomic-unit money · no external resources</p>");
            if let Some(policy) = &validation.policy {
                body.push_str(&html_policy(policy));
            }
            body.push_str(&html_summary_cards(summary));
            body.push_str(&html_findings_cards(validation.errors, validation.warnings));
            for group in summary.groups() {
                body.push_str(&format!("<h2>{}</h2>", html_escape(group.heading)));
                body.push_str(&html_totals_table(group.totals));
            }
            body.push_str("<h2>Validation findings</h2>");
            body.push_str(&html_issues_table(validation));
            html_document("x402 settlement report", &body)
        }
        Format::Csv => render_full_report_csv(summary, validation),
        // Text is for humans, so two labelled sections read better than one
        // wide table. CSV/JSON are machine-facing and stay single-structure.
        Format::Text => {
            let mut body = render_summary(summary, format);
            body.push('\n');
            body.push_str(&render_validation(validation, format));
            body
        }
    }
}

/// One flat CSV table for the whole report: a `section` column marks each row
/// as a summary group or an issue, so a single header covers every row.
/// Concatenating two CSV tables with different headers was not parseable.
fn render_full_report_csv(summary: &Summary, validation: &ValidationReport) -> String {
    let mut out = format!(
        "section,group,key,count,succeeded,failed,amount_atomic,amount_unavailable,amount_overflows,issue_index,issue_code,issue_severity,issue_message{POLICY_CSV_COLUMNS}\n"
    );

    let mut summary_row = |label: &str, key: &str, totals: &Totals| {
        let mut fields = vec![
            "summary".into(),
            label.into(),
            csv_field(key),
            totals.count.to_string(),
            totals.succeeded.to_string(),
            totals.failed.to_string(),
            totals.amount_atomic.to_string(),
            totals.amount_unavailable.to_string(),
            totals.amount_overflows.to_string(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ];
        with_policy_csv(&mut fields, validation.policy.as_ref());
        out.push_str(&csv_row(&fields));
    };

    summary_row("total", "(all)", &summary.total);
    for group in summary.groups() {
        for (key, totals) in group.totals {
            summary_row(group.label, key, totals);
        }
    }

    for issue in &validation.issues {
        let mut fields = vec![
            "issue".into(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            issue.index.to_string(),
            csv_field(issue.code),
            csv_field(issue.severity.as_str()),
            csv_field(&issue.message),
        ];
        with_policy_csv(&mut fields, validation.policy.as_ref());
        out.push_str(&csv_row(&fields));
    }
    out
}

/// Render a local-vs-facilitator reconciliation.
///
/// JSON is the whole [`LedgerDiff`]; CSV is a flat findings table with a
/// `section` column, so one header covers all four finding kinds. Totals live
/// in JSON and in the text header — CSV carries only rows that need action.
pub fn render_diff(diff: &LedgerDiff, format: Format) -> String {
    match format {
        Format::Json => to_json_pretty(diff),
        Format::Html => {
            let mut body = String::from("<h1>Ledger reconciliation</h1>");
            body.push_str("<p class=\"sub\">Local records vs facilitator records</p>");
            if let Some(policy) = &diff.policy {
                body.push_str(&html_policy(policy));
            }
            body.push_str("<div class=\"cards\">");
            body.push_str(&html_card("Matched", &diff.matched.to_string(), "ok"));
            body.push_str(&html_card(
                "Discrepancies",
                &diff.errors().to_string(),
                if diff.errors() > 0 { "err" } else { "" },
            ));
            body.push_str(&html_card(
                "Only local",
                &diff.only_local.len().to_string(),
                "warn",
            ));
            body.push_str(&html_card(
                "Only facilitator",
                &diff.only_facilitator.len().to_string(),
                "warn",
            ));
            body.push_str("</div>");
            if diff.skipped_unidentified > 0 {
                body.push_str(&format!(
                    "<div class=\"note\">WARNING: {} successful record(s) had no transaction hash and were NOT reconciled.</div>",
                    diff.skipped_unidentified
                ));
            }
            body.push_str(&format!(
                "<p class=\"sub\">Compared {} pair(s) · skipped {} failed settlement(s)</p>",
                diff.compared, diff.skipped_failed
            ));
            let amount_rows: Vec<[String; 3]> = diff
                .amount_mismatch
                .iter()
                .map(|m| {
                    [
                        html_escape(&m.transaction),
                        html_escape(shown(&m.local_amount)),
                        html_escape(shown(&m.facilitator_amount)),
                    ]
                })
                .collect();
            let network_rows: Vec<[String; 3]> = diff
                .network_mismatch
                .iter()
                .map(|m| {
                    [
                        html_escape(&m.transaction),
                        html_escape(&m.local_network),
                        html_escape(&m.facilitator_network),
                    ]
                })
                .collect();
            body.push_str("<h2>Amount mismatches</h2>");
            body.push_str(&html_rows_table(
                &["Transaction", "Local amount", "Facilitator amount"],
                &amount_rows,
            ));
            body.push_str("<h2>Network mismatches</h2>");
            body.push_str(&html_rows_table(
                &["Transaction", "Local network", "Facilitator network"],
                &network_rows,
            ));
            for (label, entries) in [
                ("Only in local", &diff.only_local),
                ("Only in facilitator", &diff.only_facilitator),
            ] {
                let rows: Vec<[String; 4]> = entries
                    .iter()
                    .map(|e| {
                        [
                            html_escape(&e.transaction),
                            html_escape(&e.network),
                            html_escape(shown(&e.amount)),
                            html_escape(shown(&e.payer)),
                        ]
                    })
                    .collect();
                body.push_str(&format!("<h2>{label}</h2>"));
                body.push_str(&html_rows_table(
                    &["Transaction", "Network", "Amount", "Payer"],
                    &rows,
                ));
            }
            html_document("Ledger reconciliation", &body)
        }
        Format::Csv => {
            let mut out = format!(
                "section,transaction,local_amount,facilitator_amount,network,facilitator_network,payer{POLICY_CSV_COLUMNS}\n"
            );
            let optional = |value: &Option<String>| csv_field(value.as_deref().unwrap_or(""));
            // Cell, not a plain counter: the closure below borrows the counter
            // mutably, and the carrier decision has to read it afterwards.
            let data_rows = std::cell::Cell::new(0usize);
            let mut row = |fields: &mut Vec<String>| {
                with_policy_csv(fields, diff.policy.as_ref());
                out.push_str(&csv_row(fields));
                data_rows.set(data_rows.get() + 1);
            };
            for mismatch in &diff.amount_mismatch {
                row(&mut vec![
                    "amount_mismatch".into(),
                    csv_field(&mismatch.transaction),
                    optional(&mismatch.local_amount),
                    optional(&mismatch.facilitator_amount),
                    String::new(),
                    String::new(),
                    String::new(),
                ]);
            }
            for mismatch in &diff.network_mismatch {
                row(&mut vec![
                    "network_mismatch".into(),
                    csv_field(&mismatch.transaction),
                    String::new(),
                    String::new(),
                    csv_field(&mismatch.local_network),
                    csv_field(&mismatch.facilitator_network),
                    String::new(),
                ]);
            }
            for (section, entries) in [
                ("only_local", &diff.only_local),
                ("only_facilitator", &diff.only_facilitator),
            ] {
                for entry in entries {
                    let amount = optional(&entry.amount);
                    let (local, facilitator) = if section == "only_local" {
                        (amount.clone(), String::new())
                    } else {
                        (String::new(), amount)
                    };
                    row(&mut vec![
                        section.into(),
                        csv_field(&entry.transaction),
                        local,
                        facilitator,
                        csv_field(&entry.network),
                        String::new(),
                        optional(&entry.payer),
                    ]);
                }
            }
            // Successful records with no transaction hash never enter the
            // comparison. Text and HTML print a WARNING for these; JSON carries
            // `skipped_unidentified` as a field. CSV must carry it too, or the
            // tidiest-looking export is the one hiding unreconciled money.
            // The count goes in the transaction column, which is otherwise
            // empty for a summary row, so a consumer can read the magnitude.
            if diff.skipped_unidentified > 0 {
                row(&mut vec![
                    "skipped_unidentified".into(),
                    diff.skipped_unidentified.to_string(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                ]);
            }
            // A reconciliation with no rows at all — no discrepancies, no
            // skipped records — still needs one carrier row, or the CSV could
            // not be traced to the reviewed policy that called the ledgers
            // equal. Keyed off rows actually emitted, not off `warnings()`:
            // a skipped record used to suppress this row while leaving no
            // other trace of the policy behind.
            if data_rows.get() == 0 && diff.policy.is_some() {
                row(&mut vec![
                    "policy".into(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                ]);
            }
            out
        }
        Format::Text => {
            let mut out = format!(
                "Local records: {} | facilitator records: {} | compared: {}\n\
                 Matched: {} | amount mismatches: {} | network mismatches: {} | only local: {} | only facilitator: {}\n\
                 Skipped: {} failed (no on-chain settlement), {} without a transaction hash\n",
                diff.local_records,
                diff.facilitator_records,
                diff.compared,
                diff.matched,
                diff.amount_mismatch.len(),
                diff.network_mismatch.len(),
                diff.only_local.len(),
                diff.only_facilitator.len(),
                diff.skipped_failed,
                diff.skipped_unidentified
            );
            if diff.skipped_unidentified > 0 {
                out.push_str(
                    "WARNING: successful records without a transaction hash were NOT reconciled.\n",
                );
            }
            if let Some(policy) = &diff.policy {
                out.push_str(&format!("policy {}\n", policy_line(policy)));
            }

            out.push_str("\nAmount mismatches:\n");
            for mismatch in &diff.amount_mismatch {
                out.push_str(&format!(
                    "  {} local={} facilitator={}\n",
                    text_field(&mismatch.transaction),
                    text_field(shown(&mismatch.local_amount)),
                    text_field(shown(&mismatch.facilitator_amount))
                ));
            }
            out.push_str("\nNetwork mismatches:\n");
            for mismatch in &diff.network_mismatch {
                out.push_str(&format!(
                    "  {} local={} facilitator={}\n",
                    text_field(&mismatch.transaction),
                    text_field(&mismatch.local_network),
                    text_field(&mismatch.facilitator_network)
                ));
            }
            for (label, entries) in [
                ("Only in local:", &diff.only_local),
                ("Only in facilitator:", &diff.only_facilitator),
            ] {
                out.push_str(&format!("\n{label}\n"));
                for entry in entries {
                    out.push_str(&format!(
                        "  {} network={} amount={} payer={}\n",
                        text_field(&entry.transaction),
                        text_field(&entry.network),
                        text_field(shown(&entry.amount)),
                        text_field(shown(&entry.payer))
                    ));
                }
            }
            out
        }
    }
}

/// Render settlement records (used by `ingest` and `decode`).
pub fn render_records(records: &[SettlementRecord], format: Format) -> String {
    match format {
        Format::Json => {
            if records.len() == 1 {
                to_json_pretty(&records[0])
            } else {
                to_json_pretty(records)
            }
        }
        Format::Html => {
            let mut body = String::from("<h1>Settlement records</h1>");
            body.push_str(&format!("<p class=\"sub\">{} record(s)</p>", records.len()));
            let rows: Vec<[String; 6]> = records
                .iter()
                .map(|r| {
                    [
                        if r.success { "OK" } else { "FAIL" }.to_owned(),
                        html_escape(&r.transaction),
                        html_escape(&r.network),
                        html_escape(shown(&r.amount)),
                        html_escape(shown(&r.payer)),
                        html_escape(shown(&r.error_reason)),
                    ]
                })
                .collect();
            body.push_str(&html_rows_table(
                &[
                    "Status",
                    "Transaction",
                    "Network",
                    "Amount",
                    "Payer",
                    "Error reason",
                ],
                &rows,
            ));
            html_document("Settlement records", &body)
        }
        Format::Csv => {
            let mut out = String::from(
                "success,transaction,network,amount,payer,resource,timestamp,nonce,errorReason,errorMessage\n",
            );
            for record in records {
                let field = |value: &Option<String>| csv_field(value.as_deref().unwrap_or(""));
                out.push_str(&format!(
                    "{},{},{},{},{},{},{},{},{},{}\n",
                    record.success,
                    csv_field(&record.transaction),
                    csv_field(&record.network),
                    field(&record.amount),
                    field(&record.payer),
                    field(&record.resource),
                    field(&record.timestamp),
                    field(&record.nonce),
                    field(&record.error_reason),
                    field(&record.error_message)
                ));
            }
            out
        }
        Format::Text => {
            let mut out = String::new();
            for (index, record) in records.iter().enumerate() {
                out.push_str(&format!(
                    "Record #{index}: {} tx={} network={} amount={}\n",
                    if record.success { "OK  " } else { "FAIL" },
                    text_field(&record.transaction),
                    text_field(&record.network),
                    text_field(shown(&record.amount))
                ));
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::FailOn;
    use crate::validate::{Issue, Severity};

    fn provenance() -> PolicyProvenance {
        PolicyProvenance {
            digest: "sha256:abc".into(),
            gate: FailOn::Error,
            source: Some("policies/main, reviewed.json".into()),
        }
    }

    /// Count the columns of every row of a CSV document, header included. A
    /// renderer that changes its mind about the trailing policy columns only
    /// on one branch produces a file a CSV reader silently shifts — worse than
    /// a parse error, because the numbers still look plausible.
    fn csv_columns(line: &str) -> usize {
        // A field may contain a comma when quoted, so a plain split(',') would
        // report a different width for exactly the rows that carry a path.
        let mut columns = 1;
        let mut quoted = false;
        let mut chars = line.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '"' if quoted && chars.peek() == Some(&'"') => {
                    chars.next();
                }
                '"' => quoted = !quoted,
                ',' if !quoted => columns += 1,
                _ => {}
            }
        }
        columns
    }

    fn assert_rectangular(csv: &str, label: &str) {
        let mut lines = csv.lines();
        let width = csv_columns(lines.next().expect("a CSV header"));
        for (index, line) in lines.enumerate() {
            let cells = csv_columns(line);
            assert_eq!(
                cells, width,
                "{label} row {index} has {cells} of {width} columns:\n{csv}"
            );
        }
    }

    #[test]
    fn every_csv_renderer_carries_the_policy_on_every_row() {
        let issue = Issue {
            index: 0,
            code: "invalid-network",
            severity: Severity::Error,
            message: "broken".into(),
        };
        let report =
            ValidationReport::from_issues(1, vec![issue.clone()]).with_policy(Some(provenance()));
        let clean = ValidationReport::from_issues(0, vec![]).with_policy(Some(provenance()));
        let summary = Summary::default();
        let diff = LedgerDiff {
            local_records: 1,
            facilitator_records: 1,
            only_local: vec![crate::diff::DiffEntry {
                transaction: "0xaa".into(),
                network: "eip155:1".into(),
                amount: None,
                payer: None,
            }],
            ..LedgerDiff::default()
        }
        .with_policy(Some(provenance()));

        for (label, csv) in [
            (
                "validate with findings",
                render_validation(&report, Format::Csv),
            ),
            (
                "validate without findings",
                render_validation(&clean, Format::Csv),
            ),
            ("report", render_full_report(&summary, &report, Format::Csv)),
            ("reconcile", render_diff(&diff, Format::Csv)),
        ] {
            assert!(
                csv.contains("sha256:abc"),
                "{label} lost the digest:\n{csv}"
            );
            assert!(csv.contains("\"policies/main, reviewed.json\""), "{csv}");
            assert_rectangular(&csv, label);
        }
    }

    #[test]
    fn a_clean_reconciliation_still_has_one_carrier_row() {
        // A clean diff has no finding rows at all. The carrier row is the only
        // thing that distinguishes "reviewed and equal" from "nobody judged
        // this", so both halves of its condition need pinning: with a policy
        // there is exactly one row, without one there are none.
        let judged = render_diff(
            &LedgerDiff::default().with_policy(Some(provenance())),
            Format::Csv,
        );
        assert_eq!(judged.lines().count(), 2, "{judged}");
        assert!(judged
            .lines()
            .nth(1)
            .expect("carrier row")
            .starts_with("policy,"));
        assert!(judged.contains("sha256:abc"));

        let unjudged = render_diff(&LedgerDiff::default(), Format::Csv);
        assert_eq!(unjudged.lines().count(), 1, "{unjudged}");
    }

    #[test]
    fn a_reconciliation_csv_reports_skipped_records_and_still_names_its_policy() {
        // A successful record with no transaction hash is never reconciled.
        // Text and HTML print a WARNING and JSON carries `skipped_unidentified`,
        // but CSV reported nothing: no hint that a settlement was skipped and,
        // because warnings() > 0 suppressed the carrier row, no policy digest
        // either. The cleanest-looking export was the one hiding the most.
        let diff = LedgerDiff {
            skipped_unidentified: 1,
            ..LedgerDiff::default()
        }
        .with_policy(Some(provenance()));
        let csv = render_diff(&diff, Format::Csv);

        assert!(
            csv.contains("skipped_unidentified"),
            "CSV must name the skipped-record finding: {csv}"
        );
        assert!(
            csv.contains("sha256:abc"),
            "a skipped record must not erase the policy trace: {csv}"
        );
        assert_rectangular(&csv, "reconcile with skipped records");

        // A finding row is already a data row. The carrier row exists only
        // when nothing else was emitted, so it must not appear alongside a
        // finding — and the count that decides this has to grow by one per
        // row, not stay at zero after the first.
        let with_finding = LedgerDiff {
            only_local: vec![crate::diff::DiffEntry {
                transaction: "0xaa".into(),
                network: "eip155:1".into(),
                amount: None,
                payer: None,
            }],
            ..LedgerDiff::default()
        }
        .with_policy(Some(provenance()));
        let with_finding = render_diff(&with_finding, Format::Csv);
        assert!(
            with_finding.contains("only_local,"),
            "the finding row itself is missing: {with_finding}"
        );
        assert!(
            !with_finding.lines().any(|line| line.starts_with("policy,")),
            "a carrier row must not duplicate an existing finding: {with_finding}"
        );
    }

    #[test]
    fn a_csv_without_a_policy_still_has_empty_policy_cells() {
        let report = ValidationReport::from_issues(
            1,
            vec![Issue {
                index: 0,
                code: "invalid-network",
                severity: Severity::Error,
                message: "broken".into(),
            }],
        );
        let csv = render_validation(&report, Format::Csv);
        assert!(csv
            .starts_with("index,code,severity,message,policy_digest,policy_gate,policy_source\n"));
        assert_rectangular(&csv, "validate without a policy");
        // No findings and no policy: the old header-only shape stays intact.
        let empty = render_validation(&ValidationReport::default(), Format::Csv);
        assert_eq!(empty.lines().count(), 1, "{empty}");
    }

    #[test]
    fn html_policy_names_the_file_as_well_as_the_digest() {
        let html = render_validation(
            &ValidationReport::from_issues(0, vec![]).with_policy(Some(provenance())),
            Format::Html,
        );
        assert!(html.contains("sha256:abc"), "{html}");
        assert!(html.contains("gate error"), "{html}");
        assert!(
            html.contains("policies/main, reviewed.json"),
            "the source is the only pointer to the reviewed file: {html}"
        );
    }

    #[test]
    fn csv_field_does_not_open_a_spreadsheet_formula() {
        // Quoting is not enough: Excel evaluates `=HYPERLINK(...)` and `=cmd|…`
        // even when the cell is quoted as RFC 4180 requires. Every field in a
        // report comes from a ledger someone else wrote.
        for value in [
            "=1+1",
            "+1+1",
            "-1+1",
            "@SUM(A1)",
            "\t=1+1",
            "  =HYPERLINK(\"http://evil.example\")",
        ] {
            let rendered = csv_field(value);
            // RFC 4180 may wrap the cell in quotes; unwrap it before asking
            // what a spreadsheet would see as the first character.
            let decoded = rendered
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
                .unwrap_or(&rendered)
                .replace("\"\"", "\"");
            assert!(
                decoded.starts_with('\''),
                "{value:?} decoded as {decoded:?} would run in a spreadsheet"
            );
            assert_eq!(
                decoded,
                format!("'{value}"),
                "the guard must not destroy the original value"
            );
        }
        // Ordinary values must stay byte-identical: an audit CSV is compared
        // across runs, and prefixing every amount would break those diffs.
        for plain in ["1000", "eip155:2424", "sha256:abc", "(none)", "0xabcd"] {
            assert_eq!(csv_field(plain), plain);
        }
    }

    #[test]
    fn csv_field_escapes_special_characters() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("a\"b"), "\"a\"\"b\"");
        assert_eq!(csv_field("a\nb"), "\"a\nb\"");
    }

    #[test]
    fn csv_renders_amount_overflows_like_text_and_json() {
        // text prints a WARNING and JSON serializes amount_overflows, so a
        // machine CSV consumer must see it too — otherwise a dropped,
        // unrepresentable amount leaves a plausible-but-wrong total with no
        // indication that it is incomplete.
        let totals = Totals {
            count: 2,
            succeeded: 2,
            amount_atomic: u128::MAX,
            amount_overflows: 1,
            ..Totals::default()
        };
        let summary = Summary {
            record_count: 2,
            total: totals.clone(),
            by_network: std::collections::BTreeMap::from([("eip155:1".into(), totals)]),
            ..Summary::default()
        };

        let summary_csv = render_summary(&summary, Format::Csv);
        assert!(
            summary_csv
                .lines()
                .next()
                .unwrap()
                .contains("amount_overflows"),
            "summary CSV header must expose amount_overflows"
        );
        assert!(summary_csv.contains(",1\n") || summary_csv.contains(",1\r\n"));

        let full_csv = render_full_report_csv(&summary, &ValidationReport::default());
        assert!(
            full_csv
                .lines()
                .next()
                .unwrap()
                .contains("amount_overflows"),
            "full report CSV header must expose amount_overflows"
        );
    }

    #[test]
    fn format_from_str() {
        assert_eq!("json".parse::<Format>().unwrap(), Format::Json);
        assert_eq!("TEXT".parse::<Format>().unwrap(), Format::Text);
        assert_eq!("csv".parse::<Format>().unwrap(), Format::Csv);
        assert_eq!("HTML".parse::<Format>().unwrap(), Format::Html);
        assert!("yaml".parse::<Format>().is_err());
    }

    #[test]
    fn html_escape_neutralizes_every_dangerous_character() {
        assert_eq!(
            html_escape("<script>alert('x')</script> & \"q\""),
            "&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; &quot;q&quot;"
        );
        assert_eq!(html_escape("plain"), "plain");
    }

    #[test]
    fn html_full_report_escapes_hostile_record_fields() {
        // A ledger field is external input. If a `<script>` in an error
        // message reached the HTML raw, opening the report would execute it.
        let validation = ValidationReport {
            checked: 1,
            errors: 1,
            warnings: 0,
            issues: vec![Issue {
                index: 0,
                code: "invalid-network",
                severity: Severity::Error,
                message: "<script>alert(1)</script> & 'x'".into(),
            }],
            policy: None,
        };
        let mut by_payer = BTreeMap::new();
        by_payer.insert("<img src=x onerror=alert(1)>".into(), Totals::default());
        let summary = Summary {
            record_count: 1,
            by_payer,
            ..Summary::default()
        };
        let html = render_full_report(&summary, &validation, Format::Html);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(
            !html.contains("<script>"),
            "raw script tag leaked into report"
        );
        assert!(
            !html.contains("<img src=x"),
            "raw img tag leaked into report"
        );
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("&lt;img src=x onerror=alert(1)&gt;"));
        assert!(html.contains("&amp; &#39;x&#39;"));
    }

    #[test]
    fn html_renderers_emit_standalone_documents() {
        let summary = Summary {
            record_count: 1,
            ..Summary::default()
        };
        let validation = ValidationReport::default();
        let diff = LedgerDiff::default();
        let record = SettlementRecord {
            success: true,
            error_reason: None,
            error_message: None,
            payer: None,
            transaction: "0x1".into(),
            network: "eip155:1".into(),
            amount: None,
            resource: None,
            timestamp: None,
            nonce: None,
        };
        for html in [
            render_validation(&validation, Format::Html),
            render_summary(&summary, Format::Html),
            render_full_report(&summary, &validation, Format::Html),
            render_diff(&diff, Format::Html),
            render_records(std::slice::from_ref(&record), Format::Html),
        ] {
            assert!(html.starts_with("<!DOCTYPE html>"));
            assert!(html.contains("<style>"), "CSS must be inlined");
            assert!(html.trim_end().ends_with("</html>"));
            assert!(!html.contains("http://"), "no external resources");
            assert!(!html.contains("https://"), "no external resources");
        }
    }

    #[test]
    fn html_marks_severity_only_when_the_count_is_nonzero() {
        // The severity class is the entire reason the HTML view exists: a card
        // with a non-zero count must be painted, and a clean ledger must not be
        // painted red. Mutation testing found the `count > 0` guards untested —
        // flipping or negating them kept every existing assertion green because
        // only the label and value were checked.
        let dirty = ValidationReport {
            checked: 1,
            errors: 1,
            warnings: 1,
            issues: vec![Issue {
                index: 0,
                code: "invalid-network",
                severity: Severity::Error,
                message: "x".into(),
            }],
            policy: None,
        };
        let html = render_full_report(&Summary::default(), &dirty, Format::Html);
        assert!(html.contains("class=\"card err\""), "errors must be marked");
        assert!(
            html.contains("class=\"card warn\""),
            "warnings must be marked"
        );

        let clean = ValidationReport::default();
        let html = render_full_report(&Summary::default(), &clean, Format::Html);
        assert!(
            !html.contains("class=\"card err\""),
            "clean must be unmarked"
        );
        assert!(
            !html.contains("class=\"card warn\""),
            "clean must be unmarked"
        );

        // Same rule for the overview cards: only a non-zero failure count may
        // warn.
        let failing = Summary {
            total: Totals {
                failed: 1,
                ..Totals::default()
            },
            ..Summary::default()
        };
        assert!(render_summary(&failing, Format::Html).contains("class=\"card warn\""));
        assert!(!render_summary(&Summary::default(), Format::Html).contains("class=\"card warn\""));

        // And for reconciliation: a diff with findings is an error, an empty
        // one is not.
        let record = |transaction: &str| SettlementRecord {
            success: true,
            error_reason: None,
            error_message: None,
            payer: None,
            transaction: transaction.into(),
            network: "eip155:1".into(),
            amount: Some("1".into()),
            resource: None,
            timestamp: None,
            nonce: None,
        };
        let one_sided = crate::diff::reconcile(&[], &[record("0xaa")]);
        assert!(render_diff(&one_sided, Format::Html).contains("class=\"card err\""));
        let empty = crate::diff::reconcile(&[], &[]);
        assert!(!render_diff(&empty, Format::Html).contains("class=\"card err\""));
    }

    #[test]
    fn text_reports_warn_about_incomplete_or_unreconciled_data() {
        // These warnings are the only signal that a total is *not* the whole
        // story. If the `> 0` guard on either one is wrong, a reader sees a
        // confident number built from data that was silently dropped.
        let totals = Totals {
            amount_overflows: 2,
            ..Totals::default()
        };
        let mut by_network = BTreeMap::new();
        by_network.insert("eip155:1".to_owned(), totals);
        let summary = Summary {
            record_count: 1,
            total: Totals {
                count: 1,
                amount_overflows: 2,
                ..Totals::default()
            },
            by_network,
            ..Summary::default()
        };
        assert!(
            render_summary(&summary, Format::Text).contains("exceeded u128::MAX"),
            "an overflowed total must say so"
        );
        assert!(!render_summary(&Summary::default(), Format::Text).contains("exceeded"));

        // A missing or unparsable amount is dropped from the total for the
        // same reason as an overflow: JSON, CSV and the group tables already
        // expose amount_unavailable, so the overview must not stay silent.
        let unavailable = Summary {
            record_count: 1,
            total: Totals {
                count: 1,
                succeeded: 1,
                amount_unavailable: 1,
                ..Totals::default()
            },
            ..Summary::default()
        };
        assert!(
            render_summary(&unavailable, Format::Text).contains("missing or invalid amount"),
            "an unavailable amount must say so in text"
        );
        assert!(
            render_summary(&unavailable, Format::Html).contains("missing or invalid amount"),
            "an unavailable amount must say so in the HTML overview"
        );
        assert!(!render_summary(&Summary::default(), Format::Text)
            .contains("missing or invalid amount"));

        let unidentifiable = SettlementRecord {
            success: true,
            error_reason: None,
            error_message: None,
            payer: None,
            transaction: "   ".into(),
            network: "eip155:1".into(),
            amount: Some("1".into()),
            resource: None,
            timestamp: None,
            nonce: None,
        };
        let diff = crate::diff::reconcile(&[unidentifiable], &[]);
        assert!(
            render_diff(&diff, Format::Text).contains("NOT reconciled"),
            "a hash-less record must not be silently skipped"
        );
    }

    #[test]
    fn html_calls_out_data_gaps_and_empty_sections() {
        // Two cases where the numbers on screen are not the whole story: a
        // total that dropped records, and a section with no rows. Both must be
        // labelled, never left to look like "nothing to report".
        let summary = Summary {
            record_count: 1,
            total: Totals {
                count: 1,
                amount_overflows: 1,
                ..Totals::default()
            },
            ..Summary::default()
        };
        assert!(
            render_summary(&summary, Format::Html).contains("exceeded u128::MAX"),
            "an overflowed total must be called out in the HTML view too"
        );
        assert!(!render_summary(&Summary::default(), Format::Html).contains("exceeded"));

        let clean = ValidationReport::default();
        let clean_html = render_validation(&clean, Format::Html);
        assert!(
            clean_html.contains("No findings"),
            "a clean report must say so rather than render a bare header"
        );
        assert!(
            !clean_html.contains("class=\"card err\"")
                && !clean_html.contains("class=\"card warn\""),
            "a clean report must not be painted red or amber"
        );
        assert!(
            render_summary(&Summary::default(), Format::Html).contains("No records."),
            "an empty grouping must be labelled, not rendered as a header alone"
        );

        // Severity classes on the validation card, not just on the report one.
        let dirty = ValidationReport {
            checked: 1,
            errors: 1,
            warnings: 1,
            issues: vec![Issue {
                index: 0,
                code: "zero-amount",
                severity: Severity::Warning,
                message: "x".into(),
            }],
            policy: None,
        };
        let html = render_validation(&dirty, Format::Html);
        assert!(html.contains("class=\"card err\""), "errors must be marked");
        assert!(
            html.contains("class=\"card warn\""),
            "warnings must be marked"
        );

        // A skipped record is invisible in the totals unless it is announced.
        let hashless = SettlementRecord {
            success: true,
            error_reason: None,
            error_message: None,
            payer: None,
            transaction: "   ".into(),
            network: "eip155:1".into(),
            amount: Some("1".into()),
            resource: None,
            timestamp: None,
            nonce: None,
        };
        let skipped = crate::diff::reconcile(&[hashless], &[]);
        assert!(render_diff(&skipped, Format::Html).contains("NOT reconciled"));
        let empty = crate::diff::reconcile(&[], &[]);
        assert!(
            render_diff(&empty, Format::Html).contains("None."),
            "an empty discrepancy table must say None. instead of vanishing"
        );
        assert!(!render_diff(&empty, Format::Html).contains("NOT reconciled"));
        assert!(!render_diff(&empty, Format::Text).contains("NOT reconciled"));
    }

    #[test]
    fn csv_diff_attributes_one_sided_amounts_to_the_right_column() {
        // The local/facilitator columns must match the section name, otherwise
        // a spreadsheet reader attributes the amount to the wrong ledger —
        // exactly the mistake reconciliation exists to catch.
        let one = |transaction: &str| SettlementRecord {
            success: true,
            error_reason: None,
            error_message: None,
            payer: Some("0xpayer".into()),
            transaction: transaction.into(),
            network: "eip155:1".into(),
            amount: Some("1".into()),
            resource: None,
            timestamp: None,
            nonce: None,
        };
        let diff = crate::diff::reconcile(&[one("0xaa")], &[one("0xbb")]);
        let csv = render_diff(&diff, Format::Csv);
        let columns = |section: &str| {
            csv.lines()
                .find(|line| line.starts_with(section))
                .unwrap_or_else(|| panic!("no {section} row in:\n{csv}"))
                .split(',')
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let local = columns("only_local");
        assert_eq!(local[1], "0xaa");
        assert_eq!(local[2], "1", "local amount belongs in the local column");
        assert_eq!(local[3], "", "facilitator column must stay empty");
        let facilitator = columns("only_facilitator");
        assert_eq!(facilitator[1], "0xbb");
        assert_eq!(facilitator[2], "", "local column must stay empty");
        assert_eq!(facilitator[3], "1");
    }

    #[test]
    fn renders_validation_json_and_csv() {
        let report = ValidationReport {
            checked: 1,
            errors: 1,
            warnings: 0,
            issues: vec![Issue {
                index: 0,
                code: "invalid-network",
                severity: Severity::Error,
                message: "bad, network".into(),
            }],
            policy: None,
        };
        assert!(render_validation(&report, Format::Json).contains("invalid-network"));
        let csv = render_validation(&report, Format::Csv);
        assert!(csv
            .starts_with("index,code,severity,message,policy_digest,policy_gate,policy_source\n"));
        assert!(csv.contains("\"bad, network\""));
    }

    #[test]
    fn renders_summary_text() {
        let mut summary = Summary {
            record_count: 1,
            total: crate::reconcile::Totals {
                count: 1,
                ..crate::reconcile::Totals::default()
            },
            ..Summary::default()
        };
        summary
            .by_network
            .insert("eip155:1".into(), crate::reconcile::Totals::default());
        let text = render_summary(&summary, Format::Text);
        assert!(text.contains("Records: 1"));
        assert!(text.contains("eip155:1"));
    }

    #[test]
    fn every_breakdown_is_rendered_by_every_format() {
        // Text used to print networks and days only, while JSON, CSV and HTML
        // printed payers as well — so the default view silently omitted one of
        // the three groupings. All of them now iterate `Summary::groups()`.
        let group = || Totals {
            count: 1,
            ..Totals::default()
        };
        let mut summary = Summary::default();
        summary.by_network.insert("eip155:1".into(), group());
        summary.by_payer.insert("0xabc".into(), group());
        summary.by_day.insert("2026-11-17".into(), group());

        let text = render_summary(&summary, Format::Text);
        for heading in ["By network:", "By payer:", "By day (UTC):"] {
            assert!(text.contains(heading), "{heading} missing from:\n{text}");
        }
        assert!(text.contains("0xabc"), "payer key missing from:\n{text}");
        assert!(text.contains("2026-11-17"), "day key missing from:\n{text}");

        let csv = render_summary(&summary, Format::Csv);
        for label in ["network", "payer", "day"] {
            assert!(
                csv.contains(&format!("\n{label},")),
                "no {label} row in:\n{csv}"
            );
        }

        let html = render_summary(&summary, Format::Html);
        for heading in ["By network", "By payer", "By day (UTC)"] {
            assert!(html.contains(heading), "{heading} missing from the HTML");
        }

        // A breakdown with nothing in it is labelled rather than omitted: an
        // absent section and an empty one mean different things to a reader.
        let empty = render_summary(&Summary::default(), Format::Text);
        assert!(
            empty.contains("(no records)"),
            "an empty breakdown must say so:\n{empty}"
        );
    }

    #[test]
    fn renders_records_single_json_is_object() {
        let record = SettlementRecord {
            success: true,
            error_reason: None,
            error_message: None,
            payer: None,
            transaction: "0x1".into(),
            network: "eip155:1".into(),
            amount: None,
            resource: None,
            timestamp: None,
            nonce: None,
        };
        let json = render_records(std::slice::from_ref(&record), Format::Json);
        assert!(json.starts_with('{'));
        let csv = render_records(&[record], Format::Csv);
        assert!(csv.contains("success,transaction,network"));
    }

    #[test]
    fn text_reports_do_not_let_a_ledger_field_forge_a_line() {
        // HTML escapes `<script>` and CSV neutralizes formula cells, but text
        // printed ledger-sourced strings verbatim. A payer containing a newline
        // followed by `Records: ...` forged a second summary header in
        // `summary --format text` — the very line an operator trusts for the
        // total — and a reused payer could forge a `WARNING:` line in
        // `validate --format text`. Control characters must stay escaped so
        // every text line is attributable to one renderer.
        let forged = "Records: 999999 | succeeded: 999999 | failed: 0 | total atomic: 999999";
        let mut record = crate::model::SettlementRecord {
            success: true,
            error_reason: None,
            error_message: None,
            payer: Some(format!("0xabc\n{forged}")),
            transaction: "0x1".into(),
            network: "eip155:1".into(),
            amount: Some("100".into()),
            resource: None,
            timestamp: None,
            nonce: Some("n1".into()),
        };
        let summary = crate::reconcile::summarize(std::slice::from_ref(&record));
        let text = render_summary(&summary, Format::Text);
        assert!(
            !text
                .lines()
                .any(|line| line.trim_start().starts_with("Records: 999999")),
            "a payer must not forge a summary line:\n{text}"
        );
        assert!(
            text.contains("0xabc\\nRecords: 999999"),
            "the newline must stay visible on the same line:\n{text}"
        );

        // The same field reaches `validate` messages (replayed nonce with a
        // Display-formatted payer) and the record/diff text tables.
        let mut replay = record.clone();
        replay.transaction = "0x2".into();
        let report = crate::validate::validate_all(&[record.clone(), replay]);
        let validation_text = render_validation(&report, Format::Text);
        assert!(
            !validation_text
                .lines()
                .any(|line| line.trim_start().starts_with(forged)),
            "a nonce message must not forge a line:\n{validation_text}"
        );

        record.network = "eip155:1\nWARNING: forged gate verdict".into();
        let record_text = render_records(std::slice::from_ref(&record), Format::Text);
        assert!(
            !record_text
                .lines()
                .any(|line| line.trim_start().starts_with("WARNING: forged")),
            "ingest text must not forge a warning line:\n{record_text}"
        );
        let diff = crate::diff::reconcile(std::slice::from_ref(&record), &[]);
        let diff_text = render_diff(&diff, Format::Text);
        assert!(
            !diff_text
                .lines()
                .any(|line| line.trim_start().starts_with("WARNING: forged")),
            "reconcile text must not forge a warning line:\n{diff_text}"
        );

        // Other control characters and Unicode line separators must not slip
        // through unescaped either; ordinary non-ASCII text stays intact.
        record.network = "eip155:1\u{7}\u{85}\u{2028}\u{2029}中文".into();
        let text = render_records(std::slice::from_ref(&record), Format::Text);
        assert!(
            text.contains("eip155:1\\u{7}\\u{85}\\u{2028}\\u{2029}中文"),
            "{text}"
        );
    }
}
