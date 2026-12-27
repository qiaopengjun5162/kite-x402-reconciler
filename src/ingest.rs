//! Ingestion: read settlement records from files/stdin and decode the x402
//! `PAYMENT-RESPONSE` header (base64-encoded JSON).

use std::io::Read;
use std::path::Path;

use base64::Engine;
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::errors::{ReconcileError, Result};
use crate::model::SettlementRecord;

/// Read all settlement records from a path, or from stdin when the path is
/// `-` (or `None`). Accepted encodings, auto-detected in this order:
///
/// 1. A JSON array of records.
/// 2. A single JSON object (a record, or a `PAYMENT-RESPONSE`-style wrapper).
/// 3. JSON Lines (one JSON object per line).
pub fn read_records(path: Option<&Path>) -> Result<Vec<SettlementRecord>> {
    let mut text = String::new();
    match path {
        Some(p) if p.as_os_str() != "-" => {
            let mut file = std::fs::File::open(p)?;
            file.read_to_string(&mut text)?;
        }
        _ => {
            std::io::stdin().read_to_string(&mut text)?;
        }
    }
    parse_records(&text)
}

/// Remove a leading UTF-8 BOM, which `str::trim()` leaves in place.
///
/// U+FEFF is not Unicode `White_Space`, so `serde_json` rejects it at column 1
/// and base64 rejects it at offset 0. Shared by ledger text (files and JSON
/// Lines), `PAYMENT-RESPONSE` header text and its decoded payload, and web
/// request bodies so Windows/Excel and PowerShell exports ingest like any
/// other input.
pub(crate) fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{FEFF}').unwrap_or(text)
}

/// Parse settlement records from raw text. See [`read_records`] for the
/// accepted encodings.
pub fn parse_records(text: &str) -> Result<Vec<SettlementRecord>> {
    let text = strip_bom(text);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    // Try a single JSON value first. `CheckedValue` rejects a repeated object
    // key, which `serde_json::Value` would silently resolve last-one-wins.
    match serde_json::from_str::<CheckedValue>(trimmed) {
        Ok(checked) => {
            return match checked.0 {
                Value::Array(items) => items
                    .into_iter()
                    // Each element goes through the same envelope decoding as the
                    // single-object path, so a bulk array of `paymentResponse`
                    // wrappers (documented in USAGE.md) works too — not just an
                    // array of bare records.
                    .map(|item| decode_record_value(CheckedValue(item)))
                    .collect(),
                Value::Object(_) => Ok(vec![decode_record_value(checked)?]),
                _ => Err(ReconcileError::Decode(
                    "top-level JSON must be an object or array".into(),
                )),
            };
        }
        // A duplicate key is a data error found while parsing the whole
        // document, not a syntax error to heal by re-trying line by line. A
        // pretty-printed object with a repeated field must say so instead of
        // falling through to JSON Lines and failing on line 1 with "EOF".
        Err(err) if err.classify() == serde_json::error::Category::Data => {
            return Err(ReconcileError::Decode(format!("invalid record: {err}")));
        }
        Err(_) => {}
    }

    // Fall back to JSON Lines. Each line is its own export boundary, so a
    // concatenation of Windows/PowerShell files may carry U+FEFF on every
    // line, not just at byte 0 of the whole text.
    let mut out = Vec::new();
    for (index, line) in trimmed.lines().enumerate() {
        let line = strip_bom(line).trim();
        if line.is_empty() {
            continue;
        }
        let value: CheckedValue = serde_json::from_str(line).map_err(|e| {
            ReconcileError::Decode(format!("line {}: invalid JSON: {e}", index + 1))
        })?;
        out.push(decode_record_value(value)?);
    }
    if out.is_empty() {
        Err(ReconcileError::Decode("no records found in input".into()))
    } else {
        Ok(out)
    }
}

/// A parsed JSON value whose object keys are guaranteed unique.
///
/// `serde_json::Value` resolves a repeated object key last-one-wins, which in
/// a ledger silently rewrites the record the operator handed over: a second
/// `amount` replaces the first, and a second `success` can flip a failed
/// settlement into a successful one with exit code 0. A policy document
/// already refuses a repeated rule key; ingestion refuses a repeated record
/// key for the same reason — a value the format cannot represent faithfully is
/// a load error, not a guess.
struct CheckedValue(Value);

struct CheckedValueVisitor;

impl<'de> Visitor<'de> for CheckedValueVisitor {
    type Value = CheckedValue;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> std::result::Result<CheckedValue, E> {
        Ok(CheckedValue(Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> std::result::Result<CheckedValue, E> {
        Ok(CheckedValue(Value::Number(value.into())))
    }

    fn visit_u64<E>(self, value: u64) -> std::result::Result<CheckedValue, E> {
        Ok(CheckedValue(Value::Number(value.into())))
    }

    fn visit_f64<E>(self, value: f64) -> std::result::Result<CheckedValue, E> {
        // JSON has no NaN/Infinity literal; mirror `serde_json::Value`
        // by mapping a non-finite float to null instead of failing.
        Ok(CheckedValue(
            serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number),
        ))
    }

    fn visit_str<E>(self, value: &str) -> std::result::Result<CheckedValue, E> {
        Ok(CheckedValue(Value::String(value.to_owned())))
    }

    fn visit_string<E>(self, value: String) -> std::result::Result<CheckedValue, E> {
        Ok(CheckedValue(Value::String(value)))
    }

    fn visit_unit<E>(self) -> std::result::Result<CheckedValue, E> {
        Ok(CheckedValue(Value::Null))
    }

    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> std::result::Result<CheckedValue, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element::<CheckedValue>()? {
            items.push(item.0);
        }
        Ok(CheckedValue(Value::Array(items)))
    }

    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<CheckedValue, A::Error> {
        let mut object = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(serde::de::Error::custom(format!(
                    "duplicate key {key:?} in ledger object"
                )));
            }
            let value = map.next_value::<CheckedValue>()?;
            object.insert(key, value.0);
        }
        Ok(CheckedValue(Value::Object(object)))
    }
}

impl<'de> Deserialize<'de> for CheckedValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_any(CheckedValueVisitor)
    }
}

fn decode_record_value(value: CheckedValue) -> Result<SettlementRecord> {
    let object = match &value.0 {
        Value::Object(map) => map,
        _ => {
            return Err(ReconcileError::Decode(
                "record must be a JSON object".into(),
            ))
        }
    };

    // A record may be wrapped in a PAYMENT-RESPONSE-style envelope:
    // {"paymentResponse": "<base64>"} or {"header": "<base64>"}.
    for key in ["paymentResponse", "payment_response", "header"] {
        if let Some(encoded) = object.get(key).and_then(Value::as_str) {
            return decode_payment_response(encoded);
        }
    }

    serde_json::from_value(value.0)
        .map_err(|e| ReconcileError::Decode(format!("invalid record: {e}")))
}

/// Decode a single `PAYMENT-RESPONSE` header value (base64 of JSON) into a
/// settlement record.
pub fn decode_payment_response(header: &str) -> Result<SettlementRecord> {
    // A BOM on the header text itself (PowerShell `Out-File`, Windows editors)
    // is not part of the base64 payload, so strip it before decoding as every
    // other text boundary in this crate does.
    let header = strip_bom(header.trim()).trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(header)
        .map_err(|e| ReconcileError::Decode(format!("invalid base64: {e}")))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| ReconcileError::Decode(format!("decoded bytes are not UTF-8: {e}")))?;
    // The decoded payload is parsed by the same duplicate-rejecting parser as
    // a ledger file, so an envelope cannot smuggle in an ambiguous record.
    // Strip a BOM too: the header is an export boundary just like a file.
    let value: CheckedValue = serde_json::from_str(strip_bom(text))
        .map_err(|e| ReconcileError::Decode(format!("decoded payload is not JSON: {e}")))?;
    decode_record_value(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_object() -> &'static str {
        r#"{"success":true,"transaction":"0x1","network":"eip155:2424","amount":"100"}"#
    }

    #[test]
    fn parses_json_array() {
        let text = format!("[{}]", sample_object());
        let records = parse_records(&text).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].network, "eip155:2424");
    }

    #[test]
    fn parses_single_object() {
        let records = parse_records(sample_object()).unwrap();
        assert_eq!(records.len(), 1);
    }

    #[test]
    fn parses_json_lines_skipping_blanks() {
        let text = format!("{}\n\n{}\n", sample_object(), sample_object());
        let records = parse_records(&text).unwrap();
        assert_eq!(records.len(), 2);
    }

    #[test]
    fn strips_utf8_bom_before_parsing() {
        // Windows/Excel exports and PowerShell `Out-File` prepend U+FEFF.
        // str::trim() does not remove it (U+FEFF is not White_Space), and
        // serde_json rejects it, so every such file fails at column 1.
        let with_bom = format!("\u{FEFF}{}", sample_object());
        let records = parse_records(&with_bom).unwrap();
        assert_eq!(records.len(), 1);

        let array_with_bom = format!("\u{FEFF}[{}]", sample_object());
        assert_eq!(parse_records(&array_with_bom).unwrap().len(), 1);
    }

    #[test]
    fn strips_utf8_bom_on_every_jsonl_line() {
        // Concatenating Windows/PowerShell JSONL exports puts U+FEFF at the
        // start of *each* line, not just byte 0 of the file. Stripping the BOM
        // once from the whole text leaves every line after the first failing
        // at column 1, even though USAGE.md promises JSON Lines ingest.
        let jsonl = format!(
            "\u{FEFF}{}\n\u{FEFF}{}\n\u{FEFF}  {}\n",
            sample_object(),
            sample_object(),
            sample_object()
        );
        let records = parse_records(&jsonl).expect("a BOM on any JSONL line must not hide it");
        assert_eq!(records.len(), 3);
        assert!(records.iter().all(|r| r.network == "eip155:2424"));
    }

    #[test]
    fn empty_input_yields_empty_vec() {
        assert!(parse_records("  \n ").unwrap().is_empty());
    }

    #[test]
    fn malformed_input_errors() {
        assert!(parse_records("{not json").is_err());
        assert!(parse_records("42").is_err());
    }

    #[test]
    fn decodes_payment_response_header() {
        let inner = sample_object();
        let encoded = base64::engine::general_purpose::STANDARD.encode(inner);
        let record = decode_payment_response(&encoded).unwrap();
        assert!(record.success);
        assert_eq!(record.amount_atomic(), Ok(Some(100)));
    }

    #[test]
    fn decodes_a_payment_response_payload_with_a_utf8_bom() {
        // `parse_records` strips U+FEFF from Windows/Excel exports, but a
        // base64-encoded header reaches `decode_payment_response` directly. A
        // BOM in that decoded JSON rejected the whole header at column 1 even
        // though the identical record ingested fine as a ledger file.
        let inner = format!("\u{FEFF}{}", sample_object());
        let encoded = base64::engine::general_purpose::STANDARD.encode(inner);
        let record = decode_payment_response(&encoded).expect("a BOM must not hide a header");
        assert!(record.success);
        assert_eq!(record.amount_atomic(), Ok(Some(100)));
    }

    #[test]
    fn decodes_a_payment_response_header_text_with_a_utf8_bom() {
        // The header itself can be exported through PowerShell `Out-File` or a
        // Windows editor, which prepends U+FEFF to the base64 text. Stripping a
        // BOM from the *decoded JSON* does not help: base64 rejects the BOM
        // byte before anything is decoded.
        let inner = sample_object();
        let encoded = base64::engine::general_purpose::STANDARD.encode(inner);
        for text in [
            format!("\u{FEFF}{encoded}"),
            format!("\u{FEFF}  {encoded}\n"),
        ] {
            let record = decode_payment_response(&text)
                .expect("a BOM on the header text must not hide a valid header");
            assert!(record.success);
            assert_eq!(record.amount_atomic(), Ok(Some(100)));
        }

        // Only U+FEFF is ignored; arbitrary junk around the header still fails.
        assert!(decode_payment_response(&format!("!{encoded}")).is_err());
    }

    #[test]
    fn decodes_payment_response_envelope() {
        let inner = sample_object();
        let encoded = base64::engine::general_purpose::STANDARD.encode(inner);
        let text = format!(r#"{{"paymentResponse":"{encoded}"}}"#);
        let records = parse_records(&text).unwrap();
        assert_eq!(records.len(), 1);
    }

    #[test]
    fn decodes_payment_response_envelopes_in_a_json_array() {
        // USAGE.md documents bulk header ingestion as an array of envelopes.
        // Each element must go through the same envelope decoding as a single
        // object, otherwise every element fails with "missing field".
        let inner = sample_object();
        let encoded = base64::engine::general_purpose::STANDARD.encode(inner);
        let text =
            format!(r#"[{{"paymentResponse":"{encoded}"}},{{"paymentResponse":"{encoded}"}}]"#);
        let records = parse_records(&text).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].network, "eip155:2424");
        assert_eq!(records[1].network, "eip155:2424");
    }

    #[test]
    fn rejects_invalid_base64_header() {
        assert!(decode_payment_response("!!!not base64!!!").is_err());
    }

    #[test]
    fn rejects_a_duplicated_record_field_instead_of_last_one_wins() {
        // serde_json resolves a repeated object key last-one-wins, which
        // silently rewrites the operator's record: the second `amount`
        // replaces the first, and a second `success` can turn a failed
        // settlement into a successful one. Same rule as a policy document —
        // an ambiguous input is a load error, not a value to guess at.
        let dup_amount = r#"[{"success":true,"transaction":"0x1","network":"eip155:2424","amount":"100","amount":"999"}]"#;
        let err = parse_records(dup_amount).unwrap_err().to_string();
        assert!(err.contains("duplicate key \"amount\""), "{err}");

        let dup_success = r#"[{"success":false,"success":true,"transaction":"0x1","network":"eip155:2424","amount":"100"}]"#;
        let err = parse_records(dup_success).unwrap_err().to_string();
        assert!(err.contains("duplicate key \"success\""), "{err}");

        // A pretty-printed object must be diagnosed as the duplicate it is,
        // not fall through to JSON Lines and fail on line 1 with "EOF".
        let pretty = "{\n  \"success\": true,\n  \"transaction\": \"0x1\",\n  \"network\": \"eip155:2424\",\n  \"success\": false\n}";
        let err = parse_records(pretty).unwrap_err().to_string();
        assert!(err.contains("duplicate key \"success\""), "{err}");
    }

    #[test]
    fn checked_value_visitor_names_what_it_expects() {
        use serde::de::{Error as _, Unexpected};
        let err = serde_json::Error::invalid_type(Unexpected::Other("EOF"), &CheckedValueVisitor);
        assert!(err.to_string().contains("expected a JSON value"), "{err}");
    }

    #[test]
    fn rejects_a_duplicated_key_in_json_lines_and_decoded_headers() {
        let jsonl = "{\"success\":true,\"transaction\":\"0x1\",\"network\":\"eip155:2424\",\"amount\":\"1\"}\n{\"success\":true,\"transaction\":\"0x2\",\"network\":\"eip155:2424\",\"amount\":\"1\",\"amount\":\"2\"}";
        let err = parse_records(jsonl).unwrap_err().to_string();
        assert!(err.contains("line 2"), "{err}");
        assert!(err.contains("duplicate key \"amount\""), "{err}");

        // The envelope payload is JSON too, and took a different parser path.
        let inner = r#"{"success":true,"transaction":"0x1","network":"eip155:2424","amount":"1","amount":"2"}"#;
        let encoded = base64::engine::general_purpose::STANDARD.encode(inner);
        let err = decode_payment_response(&encoded).unwrap_err().to_string();
        assert!(err.contains("duplicate key \"amount\""), "{err}");
    }

    #[test]
    fn reads_records_from_file() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("kite-reconciler-test-{}.jsonl", std::process::id()));
        std::fs::write(&path, sample_object()).unwrap();
        let records = read_records(Some(&path)).unwrap();
        assert_eq!(records.len(), 1);
        std::fs::remove_file(&path).ok();
    }
}
