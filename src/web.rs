//! Optional local web UI for the reconciliation toolkit.
//!
//! This module is a thin shell, exactly like the CLI: it parses incoming
//! ledger text with [`parse_records`], runs the **same** library functions
//! (`summarize`, `validate_all`, `reconcile`) and serializes their results.
//! No validation or accounting logic lives here — a web user must get the
//! identical answer a CLI user gets from the same bytes.
//!
//! Security / scope notes:
//! - The listener binds `127.0.0.1` only. There is no auth, no persistence and
//!   no CORS: this is a local tool, not a service.
//! - The page is embedded at compile time (`include_str!`) and has no external
//!   CSS/JS/fonts, so it works offline. The browser renders every dynamic
//!   value with `textContent`; the HTML endpoints reuse `report`'s escaping.

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::DefaultBodyLimit;
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::diff::{reconcile as reconcile_ledgers, LedgerDiff};
use crate::ingest::parse_records;
use crate::reconcile::summarize;
use crate::report::{render_diff, render_full_report, Format};
use crate::sample_records;
use crate::validate::validate_all;

/// The single self-contained page, embedded so there is nothing to serve from
/// disk and nothing to fetch from the network at runtime.
const INDEX_HTML: &str = include_str!("web/index.html");

/// Maximum accepted POST body (64 MiB).
///
/// axum's default is 2 MiB for `Bytes`, which rejected real ledger exports
/// that the CLI ingests without complaint. This listener binds loopback only,
/// so a generous finite cap keeps the two front ends in agreement without
/// making the process an unbounded memory sink.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

/// The axum router. Public so integration tests can drive it in-process with
/// `tower::ServiceExt::oneshot` without binding a socket.
pub fn router() -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/sample", get(sample))
        .route("/api/report", post(report_json))
        .route("/api/report/html", post(report_html))
        .route("/api/reconcile", post(reconcile_json))
        .route("/api/reconcile/html", post(reconcile_html))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// Start the local-only server.
///
/// `port = 0` lets the OS pick a free port; the chosen address is printed to
/// stderr so a wrapper can discover it. No `--host` flag exists on purpose:
/// exposing this unauthenticated UI on a LAN would be a footgun.
///
/// # Errors
/// Returns an error if the loopback port cannot be bound or the server fails.
pub async fn serve(port: u16) -> anyhow::Result<()> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|err| anyhow::anyhow!("failed to bind {addr}: {err}"))?;
    crate::errors::emit_stderr(&format!(
        "kite-x402-reconciler web UI: http://{}  (Ctrl-C to stop)",
        listener.local_addr()?
    ));
    axum::serve(listener, router())
        .await
        .map_err(|err| anyhow::anyhow!("web server failed: {err}"))
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn sample() -> Json<Vec<crate::model::SettlementRecord>> {
    Json(sample_records())
}

/// JSON envelope for the single-ledger endpoint. Keeps summary and validation
/// in one object — two concatenated JSON documents would be unparsable.
#[derive(Serialize)]
struct ReportPayload {
    summary: crate::reconcile::Summary,
    validation: crate::validate::ValidationReport,
    /// Exact decimal strings for the amounts the embedded page displays.
    amounts: AmountView,
}

/// Exact decimal strings derived from the same [`crate::reconcile::Summary`].
///
/// `Totals::amount_atomic` is a `u128` serialized as a JSON number, and every
/// browser parses JSON numbers as IEEE-754 doubles. Above `2^53 - 1` that
/// rounds silently: `18446744073709551616` arrived in the page as
/// `18446744073709552000`, while the CLI printed the exact amount. Displaying
/// these strings keeps both front ends honest to the last atomic unit, without
/// changing the public `Summary` JSON schema.
#[derive(Serialize)]
struct AmountView {
    total: String,
    by_network: BTreeMap<String, String>,
    by_payer: BTreeMap<String, String>,
    by_day: BTreeMap<String, String>,
}

fn exact_group_amounts(
    groups: &BTreeMap<String, crate::reconcile::Totals>,
) -> BTreeMap<String, String> {
    groups
        .iter()
        .map(|(key, totals)| (key.clone(), totals.amount_atomic.to_string()))
        .collect()
}

impl AmountView {
    fn from_summary(summary: &crate::reconcile::Summary) -> Self {
        Self {
            total: summary.total.amount_atomic.to_string(),
            by_network: exact_group_amounts(&summary.by_network),
            by_payer: exact_group_amounts(&summary.by_payer),
            by_day: exact_group_amounts(&summary.by_day),
        }
    }
}

#[derive(Deserialize)]
struct ReconcileRequest {
    local: String,
    facilitator: String,
}

/// A client error that must be reported as HTTP 400 rather than a 500: bad
/// ledger text is expected input, not a server fault.
#[derive(Debug)]
struct BadRequest(String);

impl IntoResponse for BadRequest {
    fn into_response(self) -> Response {
        let body = serde_json::json!({ "error": self.0 }).to_string();
        (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            body,
        )
            .into_response()
    }
}

fn text_of(body: &Bytes) -> Result<String, BadRequest> {
    String::from_utf8(body.to_vec())
        .map_err(|_| BadRequest("request body is not valid UTF-8".to_owned()))
}

fn build_report(text: &str) -> Result<ReportPayload, BadRequest> {
    let records = parse_records(text)
        .map_err(|err| BadRequest(format!("failed to parse ledger: {err:#}")))?;
    let summary = summarize(&records);
    let amounts = AmountView::from_summary(&summary);
    Ok(ReportPayload {
        summary,
        validation: validate_all(&records),
        amounts,
    })
}

fn build_diff(text: &str) -> Result<LedgerDiff, BadRequest> {
    // The outer request is JSON too, so strip a leading BOM with the same
    // helper ledger and payment-response ingestion use.
    let request: ReconcileRequest = serde_json::from_str(crate::ingest::strip_bom(text))
        .map_err(|err| BadRequest(format!("invalid reconcile request: {err}")))?;
    let local = parse_records(&request.local)
        .map_err(|err| BadRequest(format!("failed to parse local ledger: {err:#}")))?;
    let facilitator = parse_records(&request.facilitator)
        .map_err(|err| BadRequest(format!("failed to parse facilitator ledger: {err:#}")))?;
    Ok(reconcile_ledgers(&local, &facilitator))
}

async fn report_json(body: Bytes) -> Result<Json<ReportPayload>, BadRequest> {
    let payload = build_report(&text_of(&body)?)?;
    // Serialize the struct directly, as the CLI does. Routing it through
    // serde_json::Value would force every u128 into a number slot that tops out
    // at u64, so a valid atomic amount above 2^64 became HTTP 400 here while
    // `summary --format json` printed it in full. One serialization path for
    // both front ends keeps their answers identical.
    Ok(Json(payload))
}

async fn report_html(body: Bytes) -> Result<Html<String>, BadRequest> {
    let payload = build_report(&text_of(&body)?)?;
    Ok(Html(render_full_report(
        &payload.summary,
        &payload.validation,
        Format::Html,
    )))
}

async fn reconcile_json(body: Bytes) -> Result<Json<LedgerDiff>, BadRequest> {
    Ok(Json(build_diff(&text_of(&body)?)?))
}

async fn reconcile_html(body: Bytes) -> Result<Html<String>, BadRequest> {
    Ok(Html(render_diff(
        &build_diff(&text_of(&body)?)?,
        Format::Html,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn report_matches_library_functions() {
        let ledger = json!(sample_records()).to_string();
        let payload = build_report(&ledger).expect("sample ledger parses");
        assert_eq!(payload.summary.total.count, 4);
        assert_eq!(payload.validation.errors, 2);
    }

    #[test]
    fn reconcile_matches_library_functions() {
        let ledger = json!(sample_records()).to_string();
        let request = json!({ "local": ledger, "facilitator": ledger }).to_string();
        let diff = build_diff(&request).expect("matching ledgers parse");
        assert_eq!(diff.errors(), 0);
        assert_eq!(diff.matched, 3);
    }

    #[test]
    fn bad_ledger_is_a_client_error() {
        assert!(build_report("not json").is_err());
        assert!(build_diff("not json").is_err());
    }

    #[test]
    fn page_is_self_contained() {
        assert!(INDEX_HTML.contains("<script>"));
        assert!(!INDEX_HTML.contains("src=\"http"));
        assert!(!INDEX_HTML.contains("href=\"http"));
        assert!(!INDEX_HTML.contains("innerHTML"));
    }

    /// The text of one page function, from its `function name(` to the start of
    /// the next one.
    ///
    /// Scoping the scan to a function matters: the page has an unrelated local
    /// named `d` elsewhere, and a whole-file scan reads that as a payload
    /// reference and makes this test fail for the wrong reason.
    fn page_function(name: &str) -> &'static str {
        let start = INDEX_HTML
            .find(&format!("function {name}("))
            .unwrap_or_else(|| panic!("the page no longer defines {name}"));
        let rest = &INDEX_HTML[start..];
        let end = rest[1..]
            .find("\nfunction ")
            .map_or(rest.len(), |at| at + 1);
        &rest[..end]
    }

    /// Every `root.name` reference inside `body`, and whether it is followed by
    /// `(` — i.e. used as a function call.
    ///
    /// A hand-written scan rather than a regex: the reference shape is fixed
    /// (`s.total`, `d.matched`), and the alternative is a dependency for one
    /// test. `issues.` and similar are skipped by requiring the root to start a
    /// token rather than end one.
    fn page_references(body: &str, root: &str) -> Vec<(String, bool)> {
        let marker = format!("{root}.");
        let mut out = Vec::new();
        for (start, _) in body.match_indices(&marker) {
            let continues_a_word = body[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
            if continues_a_word {
                continue;
            }
            let rest = &body[start + marker.len()..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if name.is_empty() {
                continue;
            }
            out.push((name.clone(), rest[name.len()..].starts_with('(')));
        }
        out
    }

    #[test]
    fn the_page_surfaces_incomplete_totals() {
        // CLI text and HTML overviews warn when the grand total omits a
        // successful amount (overflow or unavailable amount); the page printed
        // `total.amount_atomic` as if it were exact. A browser user must see
        // the same warning as a CLI user for the same ledger bytes.
        let body = page_function("renderReport");
        assert!(
            body.contains("s.total.amount_overflows"),
            "renderReport must warn when successful amounts overflowed u128"
        );
        assert!(
            body.contains("s.total.amount_unavailable"),
            "renderReport must warn when successful amounts were missing or invalid"
        );
    }

    #[test]
    fn the_page_does_not_print_json_null_for_a_missing_amount() {
        // An amount mismatch may carry `null` on the side that omitted the
        // amount (`AmountMismatch` has no skip_serializing_if). CLI text and
        // HTML show `(none)` and CSV leaves the cell empty; the browser used
        // to render the literal word `null` into the table, making a missing
        // amount look like a value the facilitator reported.
        let local =
            json!([{"success":true,"transaction":"0x1","network":"eip155:1","amount":"100"}])
                .to_string();
        let facilitator =
            json!([{"success":true,"transaction":"0x1","network":"eip155:1"}]).to_string();
        let pair = json!({ "local": local, "facilitator": facilitator }).to_string();
        let diff = build_diff(&pair).expect("valid pair");
        let value = serde_json::to_value(&diff).expect("serializes");
        assert_eq!(value["amount_mismatch"][0]["local_amount"], "100");
        assert!(
            value["amount_mismatch"][0]["facilitator_amount"].is_null(),
            "the payload carries a literal null for the missing amount"
        );

        let body = page_function("renderDiff");
        assert!(
            body.contains("c == null"),
            "renderDiff must treat a JSON null cell as a missing value, not print `null`: {body}"
        );
    }

    #[test]
    fn the_page_reads_the_payload_as_data() {
        // The page is plain JS over the JSON the endpoints return, so a payload
        // field is reachable and a Rust method is not. `LedgerDiff::errors`
        // reads exactly like a field and calling it throws "... is not a
        // function" in the browser, where the click handler swallows it into an
        // error banner — so the reconciliation view drew nothing while every
        // test here stayed green, because they assert on the response and not
        // on whether it can be drawn.
        //
        // Comments are not stripped before scanning, deliberately: a comment
        // naming a payload field is a claim about the payload, and a stale one
        // is exactly how the bug above survived review.
        let ledger = json!(sample_records()).to_string();
        let payload = serde_json::to_value(build_report(&ledger).expect("sample parses"))
            .expect("serializes");
        let pair = json!({ "local": ledger, "facilitator": ledger }).to_string();
        let diff =
            serde_json::to_value(build_diff(&pair).expect("sample parses")).expect("serializes");

        let report_view = page_function("renderReport");
        let diff_view = page_function("renderDiff");
        for (root, body, object) in [
            ("s", report_view, &payload["summary"]),
            ("v", report_view, &payload["validation"]),
            ("data", report_view, &payload),
            ("d", diff_view, &diff),
        ] {
            let references = page_references(body, root);
            assert!(!references.is_empty(), "the page should use `{root}.`");
            for (name, called) in references {
                assert!(
                    !called,
                    "the page calls `{root}.{name}()`; the payload is JSON, so that throws at runtime"
                );
                assert!(
                    object.get(name.as_str()).is_some(),
                    "the page reads `{root}.{name}`, which the payload does not carry"
                );
            }
        }
    }

    #[test]
    fn the_page_reads_diff_item_fields_the_payload_carries() {
        // The four finding tables iterate items with `(x) => [...]`, and
        // `the_page_reads_the_payload_as_data` only scans `s.`, `v.` and `d.`
        // references — a renamed field on `AmountMismatch` or `DiffEntry`
        // would render an empty column with every test staying green.
        let local = r#"[
            {"success":true,"transaction":"0x1","network":"eip155:1","amount":"100","payer":"0xaaa"},
            {"success":true,"transaction":"0x2","network":"eip155:1","amount":"200","payer":"0xaaa"},
            {"success":true,"transaction":"0x3","network":"eip155:1","amount":"300","payer":"0xaaa"}
        ]"#;
        let facilitator = r#"[
            {"success":true,"transaction":"0x1","network":"eip155:1","amount":"101","payer":"0xaaa"},
            {"success":true,"transaction":"0x2","network":"eip155:2424","amount":"200","payer":"0xaaa"},
            {"success":true,"transaction":"0x4","network":"eip155:1","amount":"400","payer":"0xaaa"}
        ]"#;
        let pair = json!({ "local": local, "facilitator": facilitator }).to_string();
        let diff = build_diff(&pair).expect("both ledgers parse");
        assert_eq!(diff.amount_mismatch.len(), 1);
        assert_eq!(diff.network_mismatch.len(), 1);
        assert_eq!(diff.only_local.len(), 1);
        assert_eq!(diff.only_facilitator.len(), 1);
        let value = serde_json::to_value(&diff).expect("serializes");
        let mut keys = std::collections::BTreeSet::new();
        for list in [
            "amount_mismatch",
            "network_mismatch",
            "only_local",
            "only_facilitator",
        ] {
            for item in value[list].as_array().expect("an array") {
                keys.extend(item.as_object().expect("an object").keys().cloned());
            }
        }
        let references = page_references(page_function("renderDiff"), "x");
        assert!(!references.is_empty(), "the page should use `x.`");
        for (name, called) in references {
            assert!(!called, "the page calls `x.{name}()`; diff items are JSON");
            assert!(
                keys.contains(&name),
                "the page reads `x.{name}`, which no diff item carries"
            );
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime builds")
    }

    #[test]
    fn json_endpoint_matches_library_result() {
        let ledger = Bytes::from(json!(sample_records()).to_string());
        let value = runtime()
            .block_on(report_json(ledger))
            .expect("valid ledger");
        let value = serde_json::to_value(&value.0).expect("serializes");
        assert_eq!(value["summary"]["total"]["count"], 4);
        assert_eq!(value["validation"]["errors"], 2);
    }

    #[test]
    fn json_endpoint_keeps_an_amount_larger_than_u64() {
        // u128 is the ledger's amount type; a settlement above u64::MAX is
        // valid input. The CLI prints it exactly, so the browser must too —
        // routing the payload through serde_json::Value used to fail here,
        // because Value only holds numbers up to u64.
        let ledger = Bytes::from_static(br#"[{"success":true,"transaction":"0x1","network":"eip155:1","amount":"18446744073709551616"}]"#);
        let value = runtime()
            .block_on(report_json(ledger))
            .expect("a u128 amount must not fail the report endpoint");
        let body = serde_json::to_string(&value.0).expect("serializes");
        assert!(
            body.contains("\"amount_atomic\":18446744073709551616"),
            "the exact u128 amount must survive serialization: {body}"
        );
    }

    #[test]
    fn the_page_displays_exact_amounts_beyond_js_safe_integer() {
        // `Totals::amount_atomic` is a u128 serialized as a JSON number. A
        // browser parses JSON numbers as IEEE-754 doubles, so an amount above
        // 2^53-1 is rounded before `renderReport` sees it: the exact wire
        // value 18446744073709551616 was displayed as 18446744073709552000,
        // while the CLI printed the exact integer. The page must display exact
        // decimal strings derived from the same Totals.
        let ledger = Bytes::from_static(
            br#"[
                {"success":true,"transaction":"0x1","network":"eip155:1","amount":"18446744073709551616","payer":"0xaaa","timestamp":"2026-12-01T00:00:00Z"},
                {"success":true,"transaction":"0x2","network":"eip155:2424","amount":"18446744073709551617","payer":"0xbbb","timestamp":"2026-12-02T00:00:00Z"}
            ]"#,
        );
        let payload = runtime()
            .block_on(report_json(ledger))
            .expect("a u128 amount must not fail the report endpoint")
            .0;
        // `serde_json::Value` cannot even hold a u128 number, so inspect the
        // serialized wire form — exactly what the browser receives.
        let body = serde_json::to_string(&payload).expect("serializes");
        assert!(
            body.contains("\"amount_atomic\":36893488147419103233"),
            "the exact u128 total must stay on the wire: {body}"
        );
        let value: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
        assert_eq!(value["amounts"]["total"], "36893488147419103233");
        for field in ["by_network", "by_payer", "by_day"] {
            assert_eq!(
                value["amounts"][field].as_object().expect("a map").len(),
                2,
                "{field} must carry both groups"
            );
        }
        assert_eq!(
            value["amounts"]["by_network"]["eip155:1"],
            "18446744073709551616"
        );
        assert_eq!(
            value["amounts"]["by_network"]["eip155:2424"],
            "18446744073709551617"
        );
        assert_eq!(
            value["amounts"]["by_payer"]["0xaaa"],
            "18446744073709551616"
        );
        assert_eq!(
            value["amounts"]["by_payer"]["0xbbb"],
            "18446744073709551617"
        );
        assert_eq!(
            value["amounts"]["by_day"]["2026-12-01"],
            "18446744073709551616"
        );
        assert_eq!(
            value["amounts"]["by_day"]["2026-12-02"],
            "18446744073709551617"
        );

        let page = page_function("renderReport");
        assert!(
            page.contains("data.amounts.total"),
            "the total card must show the exact string: {page}"
        );
        assert!(
            page.contains("data.amounts.by_network")
                && page.contains("data.amounts.by_payer")
                && page.contains("data.amounts.by_day"),
            "every group table must show exact strings: {page}"
        );
        assert!(
            !page.contains("s.total.amount_atomic") && !page.contains("t.amount_atomic"),
            "the page must not display a JSON number that JS rounds: {page}"
        );
    }

    #[test]
    fn html_endpoint_escapes_a_hostile_field() {
        let mut records = sample_records();
        records[0].network = "eip155:1<script>alert(1)</script>".into();
        let ledger = Bytes::from(serde_json::to_string(&records).expect("serializes"));
        let html = runtime()
            .block_on(report_html(ledger))
            .expect("valid ledger")
            .0;
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(
            !html.contains("<script>alert(1)</script>"),
            "raw script leaked"
        );
        assert!(html.contains("&lt;script&gt;"), "escaped form missing");
    }

    #[test]
    fn reconcile_endpoint_handles_two_ledgers() {
        let ledger = json!(sample_records()).to_string();
        let body = Bytes::from(json!({ "local": ledger, "facilitator": ledger }).to_string());
        let diff = runtime()
            .block_on(reconcile_json(body))
            .expect("matching ledgers");
        assert_eq!(diff.0.errors(), 0);
        assert_eq!(diff.0.matched, 3);
    }

    #[test]
    fn every_post_endpoint_accepts_a_body_with_a_utf8_bom() {
        // A curl/PowerShell client can prepend U+FEFF to the request body.
        // `parse_records` already strips it for ledger text, but the outer
        // reconcile request is a separate JSON object; all four POST endpoints
        // must agree on BOM handling or the same payload succeeds on one route
        // and returns 400 on another.
        let rt = runtime();
        let ledger = json!(sample_records()).to_string();
        let bodies = [
            ("/api/report", ledger.clone()),
            ("/api/report/html", ledger.clone()),
            (
                "/api/reconcile",
                json!({ "local": ledger, "facilitator": ledger }).to_string(),
            ),
            (
                "/api/reconcile/html",
                json!({ "local": ledger, "facilitator": ledger }).to_string(),
            ),
        ];
        for (uri, body) in bodies {
            let (plain_status, plain_body) = request(&rt, post(uri, body.clone()));
            assert_eq!(plain_status, axum::http::StatusCode::OK, "{uri}");
            let (bom_status, bom_body) = request(&rt, post(uri, format!("\u{FEFF}{body}")));
            assert_eq!(bom_status, plain_status, "{uri} status");
            assert_eq!(bom_body, plain_body, "{uri} response");
        }
    }

    #[test]
    fn a_ledger_beyond_axums_default_2mb_limit_is_accepted() {
        // axum's `Bytes` extractor rejects bodies above 2 MiB by default.
        // The CLI has no such ceiling, so a real export that works on the
        // command line would fail in the browser with a bare 413 from the
        // framework before any handler ran. Keep a generous, explicit limit so
        // both front ends agree on realistic ledgers.
        let rt = runtime();
        let padding = "x".repeat(2 * 1024 * 1024 + 1024);
        let ledger = format!(
            "[{{\"success\":true,\"transaction\":\"0x1\",\"network\":\"eip155:1\",\"amount\":\"100\",\"resource\":\"{padding}\"}}]"
        );
        assert!(ledger.len() > 2 * 1024 * 1024);

        let (status, body) = request(&rt, post("/api/report", ledger));
        assert_eq!(
            status,
            axum::http::StatusCode::OK,
            "a 2+ MiB ledger must parse"
        );
        assert!(
            body.contains("\"amount_atomic\":100"),
            "report body: {body}"
        );
    }

    #[test]
    fn malformed_input_is_rejected_as_bad_request() {
        let body = Bytes::from_static(b"not json");
        assert!(runtime().block_on(report_json(body)).is_err());
    }

    fn request(
        rt: &tokio::runtime::Runtime,
        request: axum::http::Request<axum::body::Body>,
    ) -> (axum::http::StatusCode, String) {
        use tower::ServiceExt;
        rt.block_on(async {
            let response = router().oneshot(request).await.expect("router responds");
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
                .await
                .expect("body collects");
            (status, String::from_utf8_lossy(&bytes).into_owned())
        })
    }

    fn get(uri: &str) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::builder()
            .uri(uri)
            .body(axum::body::Body::empty())
            .expect("request builds")
    }

    fn post(uri: &str, body: String) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::builder()
            .method(axum::http::Method::POST)
            .uri(uri)
            .body(axum::body::Body::from(body))
            .expect("request builds")
    }

    #[test]
    fn the_router_serves_every_path_the_page_calls() {
        // The embedded page hard-codes these paths, and nothing else checks
        // that the router agrees with it. Without this test a renamed route or
        // a handler stubbed out to an empty response is invisible until someone
        // clicks the button in a browser.
        let rt = runtime();
        let ledger = json!(sample_records()).to_string();

        let (status, page) = request(&rt, get("/"));
        assert_eq!(status, axum::http::StatusCode::OK);
        assert!(
            page.starts_with("<!DOCTYPE html>"),
            "index must serve the page itself, not an empty body"
        );

        let (status, body) = request(&rt, get("/api/sample"));
        assert_eq!(status, axum::http::StatusCode::OK);
        let records: Vec<serde_json::Value> = serde_json::from_str(&body).expect("sample is JSON");
        assert_eq!(records.len(), 4, "sample must return the demo ledger");

        let (status, body) = request(&rt, post("/api/report", ledger.clone()));
        assert_eq!(status, axum::http::StatusCode::OK);
        assert!(body.contains("\"errors\":2"), "report body: {body}");

        let (status, _) = request(&rt, post("/api/report", "not json".to_owned()));
        assert_eq!(
            status,
            axum::http::StatusCode::BAD_REQUEST,
            "a malformed body is the client's fault, not a 500"
        );

        let pair = json!({ "local": ledger, "facilitator": ledger }).to_string();
        let (status, body) = request(&rt, post("/api/reconcile", pair.clone()));
        assert_eq!(status, axum::http::StatusCode::OK);
        assert!(body.contains("\"matched\":3"), "diff body: {body}");

        let (status, body) = request(&rt, post("/api/reconcile/html", pair));
        assert_eq!(status, axum::http::StatusCode::OK);
        assert!(
            body.starts_with("<!DOCTYPE html>"),
            "the diff download must be a full document"
        );
    }
}
