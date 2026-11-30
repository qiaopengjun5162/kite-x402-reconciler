//! CLI for `kite-x402-reconciler`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use kite_x402_reconciler::diff::reconcile as reconcile_ledgers;
use kite_x402_reconciler::gate::FailOn;
use kite_x402_reconciler::ingest::{decode_payment_response, read_records};
use kite_x402_reconciler::policy::{self, Policy, PolicyCheck};
use kite_x402_reconciler::reconcile::summarize;
use kite_x402_reconciler::report::{
    render_diff, render_full_report, render_records, render_summary, render_validation, Format,
};
use kite_x402_reconciler::sample_records;
use kite_x402_reconciler::validate::ValidationReport;

/// Exit status when the run finished and the ledger failed the requested gate.
///
/// The full contract is `0` success, `1` runtime failure (unreadable input,
/// malformed ledger), `2` usage error (clap's own code) and `3` gate failed.
/// Keeping the gate off `2` matters: a wrapper that treated a typo in the
/// command line the same as a dirty ledger would alert on the wrong thing.
const EXIT_GATE_FAILED: u8 = 3;

/// Exit status for a usage error this program detects itself (clap uses the
/// same code for its own): a flag that cannot be honoured, as opposed to a
/// ledger that cannot be read.
const EXIT_USAGE: u8 = 2;

#[derive(Debug, Parser)]
#[command(
    name = "kite-x402-reconciler",
    version,
    about = "Reconcile and audit Kite x402 settlement records"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Read and normalize settlement records from a file or stdin.
    Ingest {
        /// Input file (`-` or omitted for stdin). JSON array, JSONL, or one object.
        #[arg(short, long)]
        input: Option<PathBuf>,
        /// Output format.
        #[arg(short, long, default_value = "json")]
        format: Format,
    },
    /// Validate records and report issues (including duplicates/replays).
    Validate {
        #[arg(short, long)]
        input: Option<PathBuf>,
        #[arg(short, long, default_value = "text")]
        format: Format,
        /// Deprecated alias for `--fail-on error`.
        #[arg(long, hide = true)]
        strict: bool,
        /// Audit policy artifact (JSON): networks in scope and per-finding
        /// severity. Without one, findings keep their built-in severity.
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Exit with status 3 when findings reach this severity
        /// (`none`, `error`, `warning`). Defaults to the policy's gate; may
        /// tighten it, never relax it.
        #[arg(long, value_parser = FailOn::from_str)]
        fail_on: Option<FailOn>,
    },
    /// Aggregate records by network, payer and day.
    Summary {
        #[arg(short, long)]
        input: Option<PathBuf>,
        #[arg(short, long, default_value = "text")]
        format: Format,
    },
    /// Detect duplicate transactions and replayed nonces in one step.
    Duplicates {
        #[arg(short, long)]
        input: Option<PathBuf>,
        #[arg(short, long, default_value = "text")]
        format: Format,
        /// Audit policy artifact (JSON).
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Exit with status 3 when findings reach this severity
        /// (`none`, `error`, `warning`). Defaults to the policy's gate; may
        /// tighten it, never relax it.
        #[arg(long, value_parser = FailOn::from_str)]
        fail_on: Option<FailOn>,
    },
    /// Write a full reconciliation report (summary + issues) to a file.
    Report {
        #[arg(short, long)]
        input: Option<PathBuf>,
        /// Output path; `-` for stdout.
        #[arg(short, long, default_value = "-")]
        output: PathBuf,
        #[arg(short, long, default_value = "json")]
        format: Format,
        /// Audit policy artifact (JSON).
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Exit with status 3 when findings reach this severity
        /// (`none`, `error`, `warning`). The report is still written before the
        /// status is reported.
        #[arg(long, value_parser = FailOn::from_str)]
        fail_on: Option<FailOn>,
    },
    /// Compare a local ledger against the facilitator's ledger, matching on
    /// settlement transaction hash.
    Reconcile {
        /// Ledger your service recorded.
        #[arg(long)]
        local: PathBuf,
        /// Ledger the facilitator reports (e.g. an export of `/settle` responses).
        #[arg(long)]
        facilitator: PathBuf,
        #[arg(short, long, default_value = "text")]
        format: Format,
        /// Audit policy artifact (JSON). Its findings are structural, so the
        /// policy only supplies the gate — and the digest recorded in the
        /// report.
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Exit with status 3 when findings reach this severity
        /// (`none`, `error`, `warning`). Defaults to the policy's gate; may
        /// tighten it, never relax it.
        #[arg(long, value_parser = FailOn::from_str)]
        fail_on: Option<FailOn>,
    },
    /// Decode one PAYMENT-RESPONSE header (base64 JSON) into a record.
    Decode {
        /// The base64 header value. If omitted, read it from stdin.
        header: Option<String>,
        #[arg(short, long, default_value = "json")]
        format: Format,
    },
    /// Print a sample ledger (JSON array) for demos and piping.
    Sample {
        #[arg(short, long, default_value = "json")]
        format: Format,
    },
    /// Inspect or pre-flight an audit policy artifact.
    Policy {
        #[command(subcommand)]
        command: PolicyCommand,
    },
    /// Start a local-only web interface for exploring ledgers in a browser.
    ///
    /// Requires the `web` feature. Binds 127.0.0.1 only; there is no auth,
    /// so it must never be exposed to a network.
    #[cfg(feature = "web")]
    Serve {
        /// Port on 127.0.0.1 (0 = let the OS pick a free port).
        #[arg(short, long, default_value_t = 0)]
        port: u16,
    },
}

#[derive(Debug, Subcommand)]
enum PolicyCommand {
    /// Print a policy's canonical form and content digest.
    ///
    /// The canonical form is what the tool actually acts on — defaults filled
    /// in, key order fixed — so reviewing a diff of two runs shows a change of
    /// meaning, not a change of formatting.
    Show {
        /// Policy file (JSON).
        policy: PathBuf,
        #[arg(short, long, value_enum, default_value_t = PolicyFormat::Text)]
        format: PolicyFormat,
    },
    /// Check a policy, optionally previewing what it does to a ledger.
    ///
    /// Reads only the policy and the ledger: it never contacts the network or
    /// reads the clock, so it is safe to run before a reviewed policy takes
    /// effect. Exits 3 when the ledger fails the policy's own gate.
    Check {
        /// Policy file (JSON).
        policy: PathBuf,
        /// Ledger to preview against (omit to only check the policy itself).
        #[arg(short, long)]
        input: Option<PathBuf>,
        #[arg(short, long, value_enum, default_value_t = PolicyFormat::Text)]
        format: PolicyFormat,
    },
}

/// Output formats for the `policy` subcommands.
///
/// Deliberately narrower than [`Format`]: a policy is one small document, and
/// CSV/HTML views of it would be two more renderings to keep correct for no
/// reader.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum PolicyFormat {
    Text,
    Json,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            // `{:#}` keeps the anyhow context chain readable on one line.
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    match cli.command {
        Command::Ingest { input, format } => {
            let records = read_records(input.as_deref()).context("failed to read records")?;
            print!("{}", render_records(&records, format));
            Ok(ExitCode::SUCCESS)
        }
        Command::Validate {
            input,
            format,
            strict,
            policy: policy_path,
            fail_on,
        } => {
            let records = read_records(input.as_deref()).context("failed to read records")?;
            let audit = load_policy(policy_path.as_deref())?;
            let gate = match resolve_gate(fail_on, audit.as_ref()) {
                Ok(gate) => gate,
                Err(message) => return Ok(usage_error(&message)),
            };
            // `--strict` can only tighten the threshold, never relax `--fail-on`
            // or the gate a reviewed policy asks for.
            let gate = if strict {
                gate.max(FailOn::Error)
            } else {
                gate
            };
            let report = policy::evaluate(audit.as_ref(), &records, gate, policy_path.as_deref());
            print!("{}", render_validation(&report, format));
            Ok(gate_status(gate, &report))
        }
        Command::Summary { input, format } => {
            let records = read_records(input.as_deref()).context("failed to read records")?;
            let summary = summarize(&records);
            print!("{}", render_summary(&summary, format));
            Ok(ExitCode::SUCCESS)
        }
        Command::Duplicates {
            input,
            format,
            policy: policy_path,
            fail_on,
        } => {
            let records = read_records(input.as_deref()).context("failed to read records")?;
            let audit = load_policy(policy_path.as_deref())?;
            let gate = match resolve_gate(fail_on, audit.as_ref()) {
                Ok(gate) => gate,
                Err(message) => return Ok(usage_error(&message)),
            };
            let report = policy::evaluate(audit.as_ref(), &records, gate, policy_path.as_deref());
            // A view over the validated findings, not a second validator: the
            // policy's severity changes and the digest travel with it.
            let duplicates = report.filtered(|issue| {
                matches!(issue.code, "duplicate-transaction" | "duplicate-nonce")
            });
            print!("{}", render_validation(&duplicates, format));
            Ok(gate_status(gate, &duplicates))
        }
        Command::Report {
            input,
            output,
            format,
            policy: policy_path,
            fail_on,
        } => {
            let records = read_records(input.as_deref()).context("failed to read records")?;
            let audit = load_policy(policy_path.as_deref())?;
            let gate = match resolve_gate(fail_on, audit.as_ref()) {
                Ok(gate) => gate,
                Err(message) => return Ok(usage_error(&message)),
            };
            let summary = summarize(&records);
            let report = policy::evaluate(audit.as_ref(), &records, gate, policy_path.as_deref());
            let body = render_full_report(&summary, &report, format);
            if output.as_os_str() == "-" {
                print!("{body}");
            } else {
                std::fs::write(&output, body)
                    .with_context(|| format!("failed to write {}", output.display()))?;
                eprintln!("report written to {}", output.display());
            }
            // Gate after the artifact exists: a dirty ledger must still leave
            // a report on disk for the operator to inspect.
            Ok(gate_status(gate, &report))
        }
        Command::Reconcile {
            local,
            facilitator,
            format,
            policy: policy_path,
            fail_on,
        } => {
            let local_records = read_records(Some(&local))
                .with_context(|| format!("failed to read {}", local.display()))?;
            let facilitator_records = read_records(Some(&facilitator))
                .with_context(|| format!("failed to read {}", facilitator.display()))?;
            let audit = load_policy(policy_path.as_deref())?;
            let gate = match resolve_gate(fail_on, audit.as_ref()) {
                Ok(gate) => gate,
                Err(message) => return Ok(usage_error(&message)),
            };
            let provenance = audit
                .as_ref()
                .map(|policy| policy.provenance(policy_path.as_deref(), gate));
            let diff =
                reconcile_ledgers(&local_records, &facilitator_records).with_policy(provenance);
            print!("{}", render_diff(&diff, format));
            Ok(gate_counts(gate, diff.errors(), diff.warnings()))
        }
        Command::Decode { header, format } => {
            let value = match header {
                Some(value) => value,
                None => {
                    use std::io::Read;
                    let mut text = String::new();
                    std::io::stdin().read_to_string(&mut text)?;
                    text
                }
            };
            let record = decode_payment_response(&value).context("failed to decode header")?;
            print!("{}", render_records(std::slice::from_ref(&record), format));
            Ok(ExitCode::SUCCESS)
        }
        Command::Sample { format } => {
            let records = sample_records();
            print!("{}", render_records(&records, format));
            Ok(ExitCode::SUCCESS)
        }
        Command::Policy { command } => run_policy(command),
        #[cfg(feature = "web")]
        Command::Serve { port } => {
            // The web shell is async; the rest of this CLI is synchronous and
            // the runtime is built only for this command, so default builds
            // never link tokio.
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("failed to build async runtime")?;
            runtime
                .block_on(kite_x402_reconciler::web::serve(port))
                .context("web server failed")?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// `policy show --format json`: the digest plus the canonical policy.
#[derive(serde::Serialize)]
struct PolicyView<'a> {
    digest: String,
    source: String,
    policy: &'a Policy,
}

fn run_policy(command: PolicyCommand) -> Result<ExitCode> {
    match command {
        PolicyCommand::Show {
            policy: path,
            format,
        } => {
            let audit = Policy::load(&path)?;
            print!("{}", policy_document(&audit, &path, format));
            Ok(ExitCode::SUCCESS)
        }
        PolicyCommand::Check {
            policy: path,
            input,
            format,
        } => {
            let audit = Policy::load(&path)?;
            let Some(input) = input else {
                // Loading *is* the check: every failure it can report is a
                // fact this build already knows.
                print!("{}", policy_document(&audit, &path, format));
                return Ok(ExitCode::SUCCESS);
            };
            let records = read_records(Some(&input))
                .with_context(|| format!("failed to read {}", input.display()))?;
            let check = PolicyCheck::new(&audit, &records, audit.gate.fail_on);
            let body = match format {
                PolicyFormat::Text => check.render_text(),
                PolicyFormat::Json => {
                    serde_json::to_string_pretty(&check).expect("a check always serializes")
                }
            };
            print!("{body}");
            Ok(if check.fails_gate {
                ExitCode::from(EXIT_GATE_FAILED)
            } else {
                ExitCode::SUCCESS
            })
        }
    }
}

/// Render a policy document for `policy show` / `policy check`.
fn policy_document(audit: &Policy, path: &Path, format: PolicyFormat) -> String {
    match format {
        PolicyFormat::Text => policy::describe(audit, Some(path)),
        PolicyFormat::Json => serde_json::to_string_pretty(&PolicyView {
            digest: audit.digest(),
            source: path.display().to_string(),
            policy: audit,
        })
        .expect("a policy view always serializes"),
    }
}

/// Load the policy named on the command line, if any.
fn load_policy(path: Option<&Path>) -> Result<Option<Policy>> {
    path.map(Policy::load).transpose()
}

/// Resolve the effective threshold from the reviewed policy and the flag.
///
/// The refusal is a `String` rather than an [`anyhow::Error`] because the
/// caller maps it to the usage exit status: a flag that cannot be honoured is
/// not a broken ledger.
fn resolve_gate(
    cli: Option<FailOn>,
    policy: Option<&Policy>,
) -> std::result::Result<FailOn, String> {
    let reviewed = policy.map_or(FailOn::None, |policy| policy.gate.fail_on);
    FailOn::resolve(reviewed, cli)
}

/// Report a usage error and hand back its exit status.
fn usage_error(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::from(EXIT_USAGE)
}

/// Maps the configured threshold onto a process exit status.
///
/// Called only after the command's own output has been emitted, so a failing
/// gate never costs the operator the artifact.
fn gate_status(threshold: FailOn, report: &ValidationReport) -> ExitCode {
    gate_counts(threshold, report.errors, report.warnings)
}

/// Gate on raw finding counts, for commands that do not produce a
/// [`ValidationReport`] (`reconcile`).
fn gate_counts(policy: FailOn, errors: usize, warnings: usize) -> ExitCode {
    if policy.violated_counts(errors, warnings) {
        eprintln!(
            "gate failed: {} error(s), {} warning(s) at fail-on={}",
            errors,
            warnings,
            policy.as_str()
        );
        ExitCode::from(EXIT_GATE_FAILED)
    } else {
        ExitCode::SUCCESS
    }
}
