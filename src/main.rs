//! CLI for `kite-x402-reconciler`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;

use anyhow::Context;
use clap::{Args, Parser, Subcommand, ValueEnum};
use kite_x402_reconciler::changeset::PolicyDiff;
use kite_x402_reconciler::diff::reconcile as reconcile_ledgers;
use kite_x402_reconciler::gate::FailOn;
use kite_x402_reconciler::ingest::{decode_payment_response, read_records};
use kite_x402_reconciler::policy::{self, Policy, PolicyCheck, PolicyProvenance};
use kite_x402_reconciler::reconcile::summarize;
use kite_x402_reconciler::report::{
    render_diff, render_full_report, render_records, render_summary, render_validation, Format,
};
use kite_x402_reconciler::sample_records;
use kite_x402_reconciler::validate::{self, ValidationReport};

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
        #[command(flatten)]
        review: PolicyArgs,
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
        #[command(flatten)]
        review: PolicyArgs,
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
        #[command(flatten)]
        review: PolicyArgs,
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
        // Findings here are structural, so the policy only supplies the gate
        // and the digest recorded in the report.
        #[command(flatten)]
        review: PolicyArgs,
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

/// The audit-policy arguments shared by every command that judges a ledger.
///
/// Kept in one place so the four commands cannot drift in *which* artifact they
/// judge under: a flag added here reaches all of them, and one that is missing
/// here cannot be silently accepted by a wrapper script.
#[derive(Debug, Args)]
struct PolicyArgs {
    /// Audit policy artifact (JSON): networks in scope and per-finding
    /// severity. Without one, findings keep their built-in severity.
    #[arg(long)]
    policy: Option<PathBuf>,
    /// Refuse to judge anything unless the policy's digest is exactly this
    /// (`sha256:<hex>`, as printed by `policy show`).
    ///
    /// Pins the run to the revision a reviewer signed off on. A policy edited
    /// between review and execution fails with exit 2 instead of judging the
    /// ledger under rules nobody approved.
    #[arg(long, value_name = "SHA256")]
    expect_digest: Option<String>,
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
        /// Refuse to preview unless the policy's digest is exactly this
        /// (`sha256:<hex>`, as printed by `policy show`).
        #[arg(long, value_name = "SHA256")]
        expect_digest: Option<String>,
        #[arg(short, long, value_enum, default_value_t = PolicyFormat::Text)]
        format: PolicyFormat,
    },
    /// Compare two policies as a reviewed change.
    ///
    /// The change is computed from what the two documents *mean*, not from a
    /// text diff: re-indenting, reordering keys, reordering the allowlist or
    /// renaming a file is not a change, restating the built-in severity is not
    /// a change, and adding a network to an allowlist is reported as a
    /// loosening — because an allowlist is what passes unremarked.
    ///
    /// Exits 3 when the change loosens the audit. Automation may tighten an
    /// audit without asking; it may never loosen one.
    Diff {
        /// The policy currently in force.
        before: PathBuf,
        /// The policy being proposed.
        after: PathBuf,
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
        Err(failure) => failure.exit(),
    }
}

/// Why a run stopped before it could produce a verdict.
///
/// This type *is* the exit-status contract. A usage error (`2`) and a runtime
/// failure (`1`) are different events on purpose: a wrapper alerts on one and
/// not the other, so a typo in a cron line must never look like a dirty
/// ledger. When each command mapped its own refusals to
/// `Ok(ExitCode::from(2))` by hand, every new command was another chance to
/// get that wrong; now the distinction is a type and it is turned into a
/// status in exactly one place.
#[derive(Debug)]
enum Failure {
    /// The invocation asked for something this build refuses to do. Nothing
    /// was read, and re-running with a corrected command line would work.
    Usage(String),
    /// The input could not be read or the ledger could not be parsed.
    Runtime(anyhow::Error),
}

impl From<anyhow::Error> for Failure {
    fn from(err: anyhow::Error) -> Self {
        Self::Runtime(err)
    }
}

impl Failure {
    /// Refuse the invocation rather than the input.
    fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    /// Print the reason and hand back the matching status.
    fn exit(self) -> ExitCode {
        match self {
            Self::Usage(message) => {
                emit_stderr(&format!("error: {message}"));
                ExitCode::from(EXIT_USAGE)
            }
            // `{:#}` keeps the anyhow context chain readable on one line.
            Self::Runtime(err) => {
                emit_stderr(&format!("error: {err:#}"));
                ExitCode::FAILURE
            }
        }
    }
}

/// Write rendered output to stdout, treating a closed pipe as a clean exit.
///
/// Rust ignores SIGPIPE, so `print!` receives `BrokenPipe` and panics with exit
/// 101 when a reader pipes into `head`. That is outside the `0/1/2/3` contract:
/// a downstream consumer that stopped listening is not a ledger failure.
fn emit(text: &str) -> std::result::Result<(), Failure> {
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    write_output(&mut handle, text)
}

/// Classify a write failure on the output stream. Taking the writer as a
/// parameter lets the classification itself be tested without depending on
/// platform-specific ways of producing a non-BrokenPipe stdout error.
fn write_output(writer: &mut impl std::io::Write, text: &str) -> std::result::Result<(), Failure> {
    // `stdout` is line-buffered, and JSON output has no trailing newline: its
    // bytes sit in the buffer until `flush`, whose error would otherwise be
    // ignored when the lock drops, reporting exit 0 with no output on disk.
    let result = writer
        .write_all(text.as_bytes())
        .and_then(|()| writer.flush());
    match result {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(Failure::Runtime(err.into())),
    }
}

/// Write a diagnostic to stderr under the same broken-pipe rule as stdout.
///
/// `2>&1 | head -1` closes stderr's read end while the CLI is still printing
/// "report written to", "gate failed" or an error reason. `eprintln!` panics
/// with status 101 on `BrokenPipe`, outside the `0/1/2/3` contract. Routing
/// stderr through [`write_output`] keeps one classification for both streams:
/// a closed pipe is never a failure, and if stderr itself has failed there is
/// nowhere left to report it, so the verdict the caller chose still stands.
fn emit_stderr(text: &str) {
    let stderr = std::io::stderr();
    let mut handle = stderr.lock();
    let _ = write_output(&mut handle, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingWriter(std::io::ErrorKind);

    impl std::io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(self.0))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Buffers writes like `Stdout`'s `LineWriter` does for JSON (which has no
    /// trailing newline), and only reports the I/O failure on `flush`.
    struct FlushFailingWriter;

    impl std::io::Write for FlushFailingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::Other))
        }
    }

    #[test]
    fn stdout_write_errors_are_classified_not_all_swallowed() {
        assert!(
            write_output(&mut FailingWriter(std::io::ErrorKind::BrokenPipe), "x").is_ok(),
            "a reader that closed the pipe is a clean exit"
        );
        assert!(
            matches!(
                write_output(&mut FailingWriter(std::io::ErrorKind::Other), "x"),
                Err(Failure::Runtime(_))
            ),
            "other I/O errors must still fail as runtime errors"
        );
        assert!(
            matches!(
                write_output(&mut FlushFailingWriter, "{\"ok\":true}"),
                Err(Failure::Runtime(_))
            ),
            "a buffered write that fails on flush must not report exit 0 with no output"
        );
    }
}

fn run() -> std::result::Result<ExitCode, Failure> {
    let cli = Cli::parse();
    match cli.command {
        Command::Ingest { input, format } => {
            let records = read_records(input.as_deref()).context("failed to read records")?;
            emit(&render_records(&records, format))?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Validate {
            input,
            format,
            strict,
            review,
            fail_on,
        } => {
            // The artifact is resolved before the ledger is read. A stale pin
            // means there is nothing to run *under approved rules*, so reading
            // a large export first would only delay the refusal — and would
            // make the exit status depend on whether the input happened to be
            // readable, which is how a config error turns into a data error.
            let audit = Audit::load(&review, fail_on)?;
            let records = read_records(input.as_deref()).context("failed to read records")?;
            // `--strict` can only tighten the threshold, never relax `--fail-on`
            // or the gate a reviewed policy asks for.
            let gate = if strict {
                audit.gate.max(FailOn::Error)
            } else {
                audit.gate
            };
            let report = policy::evaluate(
                audit.policy.as_ref(),
                &records,
                gate,
                review.policy.as_deref(),
            );
            emit(&render_validation(&report, format))?;
            Ok(gate_status(gate, &report))
        }
        Command::Summary { input, format } => {
            let records = read_records(input.as_deref()).context("failed to read records")?;
            let summary = summarize(&records);
            emit(&render_summary(&summary, format))?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Duplicates {
            input,
            format,
            review,
            fail_on,
        } => {
            let audit = Audit::load(&review, fail_on)?;
            let records = read_records(input.as_deref()).context("failed to read records")?;
            let report = policy::evaluate(
                audit.policy.as_ref(),
                &records,
                audit.gate,
                review.policy.as_deref(),
            );
            // A view over the validated findings, not a second validator: the
            // policy's severity changes and the digest travel with it. The two
            // codes come from the library so a rename cannot leave this filter
            // matching nothing, which would report every ledger as clean.
            let duplicates =
                report.filtered(|issue| validate::DUPLICATE_CODES.contains(&issue.code));
            emit(&render_validation(&duplicates, format))?;
            Ok(gate_status(audit.gate, &duplicates))
        }
        Command::Report {
            input,
            output,
            format,
            review,
            fail_on,
        } => {
            let audit = Audit::load(&review, fail_on)?;
            let records = read_records(input.as_deref()).context("failed to read records")?;
            let summary = summarize(&records);
            let report = policy::evaluate(
                audit.policy.as_ref(),
                &records,
                audit.gate,
                review.policy.as_deref(),
            );
            let body = render_full_report(&summary, &report, format);
            if output.as_os_str() == "-" {
                emit(&body)?;
            } else {
                std::fs::write(&output, body)
                    .with_context(|| format!("failed to write {}", output.display()))?;
                emit_stderr(&format!("report written to {}", output.display()));
            }
            // Gate after the artifact exists: a dirty ledger must still leave
            // a report on disk for the operator to inspect.
            Ok(gate_status(audit.gate, &report))
        }
        Command::Reconcile {
            local,
            facilitator,
            format,
            review,
            fail_on,
        } => {
            // Both sides are read from the same stdin stream, so the second
            // read would see EOF and silently invent an empty facilitator
            // ledger. Refuse the invocation before reading anything; a bad
            // command line is a usage error (2), never a ledger finding (3).
            if local == Path::new("-") && facilitator == Path::new("-") {
                return Err(Failure::usage(
                    "reconcile cannot read both --local and --facilitator from stdin",
                ));
            }
            let audit = Audit::load(&review, fail_on)?;
            let local_records = read_records(Some(&local))
                .with_context(|| format!("failed to read {}", local.display()))?;
            let facilitator_records = read_records(Some(&facilitator))
                .with_context(|| format!("failed to read {}", facilitator.display()))?;
            let diff = reconcile_ledgers(&local_records, &facilitator_records)
                .with_policy(audit.provenance(review.policy.as_deref()));
            emit(&render_diff(&diff, format))?;
            Ok(gate_counts(audit.gate, diff.errors(), diff.warnings()))
        }
        Command::Decode { header, format } => {
            let value = match header {
                Some(value) => value,
                None => {
                    use std::io::Read;
                    let mut text = String::new();
                    // Named explicitly: a bare `?` on an io error would arrive
                    // as "failed to fill whole buffer", which says nothing
                    // about which input the operator forgot to pipe in.
                    std::io::stdin()
                        .read_to_string(&mut text)
                        .context("failed to read the header from stdin")?;
                    text
                }
            };
            let record = decode_payment_response(&value).context("failed to decode header")?;
            emit(&render_records(std::slice::from_ref(&record), format))?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Sample { format } => {
            let records = sample_records();
            emit(&render_records(&records, format))?;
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

fn run_policy(command: PolicyCommand) -> std::result::Result<ExitCode, Failure> {
    match command {
        PolicyCommand::Show {
            policy: path,
            format,
        } => {
            let audit = Policy::load(&path)?;
            emit(&policy_document(&audit, &path, format))?;
            Ok(ExitCode::SUCCESS)
        }
        PolicyCommand::Check {
            policy: path,
            input,
            expect_digest,
            format,
        } => {
            let audit = Policy::load(&path)?;
            verify_digest(Some(&audit), expect_digest.as_deref()).map_err(Failure::usage)?;
            let Some(input) = input else {
                // Loading *is* the check: every failure it can report is a
                // fact this build already knows.
                emit(&policy_document(&audit, &path, format))?;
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
            emit(&body)?;
            Ok(if check.fails_gate {
                ExitCode::from(EXIT_GATE_FAILED)
            } else {
                ExitCode::SUCCESS
            })
        }
        PolicyCommand::Diff {
            before,
            after,
            format,
        } => {
            let old = Policy::load(&before)?;
            let new = Policy::load(&after)?;
            let diff = PolicyDiff::between(&old, &new);
            let body = match format {
                PolicyFormat::Text => diff.render_text(&before, &after),
                PolicyFormat::Json => {
                    serde_json::to_string_pretty(&diff).expect("a diff always serializes")
                }
            };
            emit(&body)?;
            if diff.weakens() {
                // Say why the status is 3, in the terms a reviewer cares
                // about: not "the command failed" but "something is now
                // allowed through".
                emit_stderr(&format!(
                    "changeset loosens the audit ({} of {} change(s)); \
                     this needs a reviewer, not a re-run",
                    diff.changes.loosening(),
                    diff.changes.len()
                ));
                return Ok(ExitCode::from(EXIT_GATE_FAILED));
            }
            Ok(ExitCode::SUCCESS)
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

/// The audit artifact in force for one run, and the threshold it resolves to.
///
/// The four judging commands (`validate`, `duplicates`, `report`, `reconcile`)
/// all need these same two things in the same order, and all refuse the same
/// two invocations. Keeping that in one place is what stops them drifting: a
/// new refusal reaches every command, and a command cannot accidentally skip
/// the pin because it read the policy itself.
struct Audit {
    /// The loaded policy, when the invocation named one.
    policy: Option<Policy>,
    /// The threshold this run gates on: the reviewed value, never loosened.
    gate: FailOn,
}

impl Audit {
    /// Load the named policy and resolve the threshold against it.
    ///
    /// Two refusals live here, both of them the same rule from two sides —
    /// *run under the artifact that was approved*:
    ///
    /// - `--expect-digest` pins the exact revision, so a policy edited after
    ///   review cannot judge anything until someone re-reviews it;
    /// - `--fail-on` may raise the reviewed gate and is refused when it would
    ///   lower it, so the threshold cannot be redefined by whoever runs the
    ///   command.
    ///
    /// Both refusals are [`Failure::Usage`] rather than runtime errors: a flag
    /// that cannot be honoured is a broken invocation, not a broken ledger,
    /// and the two must not share an exit status.
    fn load(args: &PolicyArgs, cli: Option<FailOn>) -> std::result::Result<Self, Failure> {
        let policy = args.policy.as_deref().map(Policy::load).transpose()?;
        verify_digest(policy.as_ref(), args.expect_digest.as_deref()).map_err(Failure::usage)?;
        let reviewed = policy
            .as_ref()
            .map_or(FailOn::None, |policy| policy.gate.fail_on);
        let gate = FailOn::resolve(reviewed, cli).map_err(Failure::usage)?;
        Ok(Self { policy, gate })
    }

    /// Provenance for a report that carries its own findings rather than a
    /// [`ValidationReport`] (`reconcile`).
    fn provenance(&self, source: Option<&Path>) -> Option<PolicyProvenance> {
        self.policy
            .as_ref()
            .map(|policy| policy.provenance(source, self.gate))
    }
}

/// Check the loaded policy against the revision a reviewer recorded.
///
/// `policy check` has no gate of its own, but it still judges a ledger, so it
/// pins the artifact through this same function: a second copy of this message
/// would be a second chance to spell the digests differently.
fn verify_digest(
    policy: Option<&Policy>,
    expected: Option<&str>,
) -> std::result::Result<(), String> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let Some(policy) = policy else {
        return Err("--expect-digest needs --policy: there is no artifact to pin".to_owned());
    };
    let actual = policy.digest();
    if actual != expected {
        return Err(format!(
            "policy digest is {actual}, not the {expected} this run pinned; \
             re-review the change and update --expect-digest"
        ));
    }
    Ok(())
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
        emit_stderr(&format!(
            "gate failed: {} error(s), {} warning(s) at fail-on={}",
            errors,
            warnings,
            policy.as_str()
        ));
        ExitCode::from(EXIT_GATE_FAILED)
    } else {
        ExitCode::SUCCESS
    }
}
