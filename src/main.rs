mod bench;
mod capacity;
mod catalogue;
mod cli;
mod contract;
mod cookie;
mod demo;
mod headers;
mod model;
mod openapi;
mod output;
mod plan_error;
mod profile;
mod rate;
mod schema;
mod secret;
mod strict_json;
mod suite_run;
mod wizard;
mod workload;
mod workload_http;

use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

use clap::{
    CommandFactory, Parser,
    error::{ContextKind, ContextValue, ErrorKind},
};
use reqwest::Method;

use cli::{Cli, Command};

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::try_parse().unwrap_or_else(|error| hide_typed_text(error).exit());
    let mut terminal = output::Terminal::new(cli.output.is_some());
    let result = run(cli, &mut terminal).await;
    match result.and_then(|code| terminal.finish().map(|()| code)) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Cannot write stdout: {error}");
            ExitCode::FAILURE
        }
    }
}

/// An error never repeats the text that was typed, because a mistyped command
/// can hold a secret. Two things may stay, because they help: a mistyped option
/// of dashes and letters only, and a number that the reason calls out of range.
fn hide_typed_text(mut error: clap::Error) -> clap::Error {
    let typed = match error.kind() {
        ErrorKind::UnknownArgument => ContextKind::InvalidArg,
        ErrorKind::InvalidSubcommand => ContextKind::InvalidSubcommand,
        _ => ContextKind::InvalidValue,
    };
    let Some(ContextValue::String(text)) = error.get(typed) else {
        return error;
    };
    let stray = typed == ContextKind::InvalidArg;
    let option = stray && text.starts_with('-');
    let in_a_name = |byte: u8| byte.is_ascii_alphabetic() || matches!(byte, b'-' | b'_');
    // clap reports an empty text as a missing value or as ''.
    if text.is_empty() || option && text.bytes().all(in_a_name) {
        return error;
    }
    error.insert(typed, ContextValue::String("[hidden]".into()));
    // clap's own tip repeats the word: "to pass '…' as a value".
    error.remove(ContextKind::Suggested);
    if stray {
        let tip = if option {
            "put '=' between an option and its value, such as --name=value"
        } else {
            "put quotes around a value with a space in it, such as 'Name: value'"
        };
        error.insert(
            ContextKind::Suggested,
            ContextValue::StyledStrs(vec![tip.into()]),
        );
    }
    error
}

async fn run(cli: Cli, out: &mut impl Write) -> io::Result<ExitCode> {
    if cli.output.is_some()
        && (matches!(&cli.command, Some(Command::Catalogue))
            || matches!(&cli.command, Some(Command::Openapi { .. }))
            || matches!(&cli.command, Some(Command::Profile(options)) if options.dry_run))
    {
        Cli::command()
            .error(
                ErrorKind::ArgumentConflict,
                "--output requires a benchmark or suite run; use --out with openapi generate",
            )
            .exit();
    }
    let stamp = output::RunStamp::start();
    let destination = match cli.output.as_deref().map(|path| stamp.expand(path)) {
        Some(Err(error)) => Cli::command()
            .error(ErrorKind::ValueValidation, error)
            .exit(),
        expanded => expanded.transpose().expect("checked above"),
    };
    let destination = destination.as_deref();
    let (method, options, json) = match cli.command {
        Some(Command::Demo { expect_status }) => {
            return run_demo(expect_status, destination, out, &stamp).await;
        }
        Some(Command::Openapi {
            command:
                cli::OpenApiCommand::Generate {
                    source,
                    out,
                    max_input_bytes,
                    max_suite_bytes,
                },
        }) => {
            return Ok(generate_suite(&source, &out, max_input_bytes, max_suite_bytes).await);
        }
        Some(Command::Suite {
            command: cli::SuiteCommand::Run(options),
        }) => {
            return run_suite(options, destination, out, &stamp).await;
        }
        Some(Command::Workload {
            command: cli::WorkloadCommand::Run(options),
        }) => {
            return run_workload(options, destination, out, &stamp).await;
        }
        Some(Command::Workload {
            command: cli::WorkloadCommand::Capacity(options),
        }) => {
            let file = match prepare_report(destination) {
                Ok(file) => file,
                Err(code) => return Ok(code),
            };
            let execute = options.execute;
            return match capacity::run(options).await {
                Ok(report) => finish_json_report(report, file, out, execute, &stamp),
                Err(error) => {
                    eprintln!("Capacity workload failed: {error}");
                    Ok(ExitCode::FAILURE)
                }
            };
        }
        Some(Command::Catalogue) => {
            catalogue::print();
            return Ok(ExitCode::SUCCESS);
        }
        Some(Command::Profile(options)) => {
            return Ok(run_profile(options, destination, out, &stamp).await);
        }
        Some(Command::Target {
            target,
            base_url,
            mut run,
        }) => {
            let expected_status = *run.expect_status.get_or_insert(target.expected_status);
            let url = target.url(&base_url);
            writeln!(out, "Target: {} — {}", target.id, target.label)?;
            writeln!(out, "{}", target.description)?;
            writeln!(out, "GET {url}")?;
            writeln!(out, "Expected status: {expected_status}\n")?;
            (
                Method::GET,
                cli::Options {
                    url,
                    run,
                    headers: Default::default(),
                },
                None,
            )
        }
        Some(Command::Get(options)) => (Method::GET, options, None),
        Some(Command::Post { options, json }) => (Method::POST, options, json),
        Some(Command::Wizard) | None => match wizard::run(out) {
            Ok(Some(wizard::Request::Http(method, options, json))) => (method, options, json),
            Ok(Some(wizard::Request::Demo)) => {
                return run_demo(200, destination, out, &stamp).await;
            }
            Ok(Some(wizard::Request::Profile(options))) => {
                return Ok(run_profile(options, destination, out, &stamp).await);
            }
            Ok(None) => return Ok(ExitCode::SUCCESS),
            Err(error) => {
                eprintln!("Wizard error: {error}");
                return Ok(ExitCode::FAILURE);
            }
        },
    };

    // Read header and cookie values before any report file is created. The
    // message names the option and its position, never what was typed.
    let headers = match options.headers.resolve() {
        Ok(headers) => headers,
        Err(error) => Cli::command()
            .error(ErrorKind::ValueValidation, error)
            .exit(),
    };
    let file = match prepare_report(destination) {
        Ok(file) => file,
        Err(code) => return Ok(code),
    };
    if options.run.rate.is_some() {
        let result = rate::run(method, options, json, headers, &stamp.id).await;
        return finish_rate(result, file, out, &stamp);
    }
    // A single request is a check: print its verdict before the measurements,
    // as the demo does. The line shows only the URL's path.
    let single_check =
        (options.run.requests == 1 && options.run.duration_secs.is_none()).then(|| {
            (
                method.clone(),
                options.url.path().to_owned(),
                options.run.expect_status,
            )
        });
    let result = bench::run(method, options, json, headers).await;
    if let (Ok(report), Some((method, path, expected))) = (&result, single_check) {
        report.print_verdict(out, &method, &path, expected)?;
    }
    finish_request(result, file, out, &stamp)
}

async fn run_demo(
    expect_status: u16,
    destination: Option<&Path>,
    out: &mut impl Write,
    stamp: &output::RunStamp,
) -> io::Result<ExitCode> {
    let file = match prepare_report(destination) {
        Ok(file) => file,
        Err(code) => return Ok(code),
    };
    let result = demo::run(expect_status).await;
    if let Ok(report) = &result {
        report.print_verdict(out, &Method::GET, "/health", Some(expect_status))?;
    }
    finish_request(result, file, out, stamp)
}

fn finish_rate(
    result: Result<serde_json::Value, String>,
    file: Option<output::ReportFile>,
    out: &mut impl Write,
    stamp: &output::RunStamp,
) -> io::Result<ExitCode> {
    let report = match result {
        Ok(report) => report,
        Err(error) => {
            eprintln!("Rate run failed: {error}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let published = file.map(|file| file.finish_value(&report)).transpose();
    // Keep the terminal summary available even when publishing the file fails.
    rate::print(&report, out)?;
    if let Err(error) = published {
        eprintln!("Cannot publish rate report: {error}");
        stamp.print_summary(out, "FAIL (report not saved)");
        return Ok(ExitCode::FAILURE);
    }
    stamp.print_summary(out, &output::result_label(&report));
    Ok(ExitCode::from(rate::exit_status(&report)))
}

fn finish_request(
    result: Result<bench::Report, bench::BenchError>,
    file: Option<output::ReportFile>,
    out: &mut impl Write,
    stamp: &output::RunStamp,
) -> io::Result<ExitCode> {
    let report = match result {
        Ok(report) => {
            report.print(out)?;
            Some(report)
        }
        Err(error) => {
            eprintln!("Error: {error}");
            None
        }
    };
    Ok(finish(
        output::Document {
            kind: "request",
            profile: None,
            runs: vec![output::RunRecord {
                route: None,
                report,
            }],
        },
        file,
        out,
        stamp,
    ))
}

async fn generate_suite(
    source: &str,
    out: &Path,
    max_input_bytes: u64,
    max_suite_bytes: u64,
) -> ExitCode {
    let file = match output::ReportFile::prepare(out) {
        Ok(file) => file,
        Err(_) => {
            eprintln!("Cannot prepare suite output; choose a new writable file path");
            return ExitCode::FAILURE;
        }
    };
    match openapi::generate(source, max_input_bytes).await {
        Ok(suite) => {
            let value = serde_json::to_value(&suite).expect("suite is serializable");
            let bytes = serde_json::to_vec_pretty(&value).expect("suite is serializable");
            // finish_value appends a final newline; it counts toward the output limit.
            if bytes.len() as u64 >= max_suite_bytes
                || strict_json::parse_json_with_limit(&bytes, max_suite_bytes as usize).is_err()
            {
                eprintln!("Generated suite exceeds the supported size or complexity limits");
                return ExitCode::FAILURE;
            }
            if file.finish_value(&value).is_err() {
                eprintln!("Cannot publish suite output");
                return ExitCode::FAILURE;
            }
            println!(
                "Generated {} cases. Review the suite, then use suite run to preview it.",
                suite.cases.len()
            );
            for case in &suite.cases {
                println!(
                    "{} {} — {}{}",
                    case.method,
                    case.path,
                    case.id,
                    if case.blockers.is_empty() {
                        ""
                    } else {
                        " [blocked]"
                    }
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("OpenAPI generation failed: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run_suite(
    options: cli::SuiteOptions,
    destination: Option<&Path>,
    out: &mut impl Write,
    stamp: &output::RunStamp,
) -> io::Result<ExitCode> {
    let file = match prepare_report(destination) {
        Ok(file) => file,
        Err(code) => return Ok(code),
    };
    let result = suite_run::run(suite_run::RunOptions {
        suite: options.suite,
        max_input_bytes: options.max_input_bytes,
        base_url: options.base_url,
        execute: options.execute,
        operations: options.operations,
        fixtures: options.fixtures,
        auth_env: options.auth_env,
        timeout_ms: options.timeout_ms,
        rate_per_second: options.rate_per_second,
        max_requests: options.max_requests,
    })
    .await;
    match result {
        Ok(report) => finish_json_report(report, file, out, options.execute, stamp),
        Err(error) => {
            eprintln!("Suite preflight failed: {error}");
            Ok(ExitCode::FAILURE)
        }
    }
}

fn prepare_report(destination: Option<&Path>) -> Result<Option<output::ReportFile>, ExitCode> {
    destination
        .map(output::ReportFile::prepare)
        .transpose()
        .map_err(|error| {
            eprintln!("Cannot prepare JSON report: {error}");
            ExitCode::FAILURE
        })
}

async fn run_workload(
    options: cli::WorkloadOptions,
    destination: Option<&Path>,
    out: &mut impl Write,
    stamp: &output::RunStamp,
) -> io::Result<ExitCode> {
    let file = match prepare_report(destination) {
        Ok(file) => file,
        Err(code) => return Ok(code),
    };
    match workload::run(workload::Options {
        plan: options.plan,
        execute: options.execute,
        base_url: options.base_url,
        operations: options.operations,
        report_checks: options.report_checks,
        allow_writes: options.allow_writes,
        run_id: stamp.id.clone(),
    })
    .await
    {
        Ok(report) => finish_json_report(report, file, out, options.execute, stamp),
        Err(error) => {
            eprintln!("Workload preflight failed: {error}");
            Ok(ExitCode::FAILURE)
        }
    }
}

fn finish_json_report(
    mut report: serde_json::Value,
    file: Option<output::ReportFile>,
    out: &mut impl Write,
    execute: bool,
    stamp: &output::RunStamp,
) -> io::Result<ExitCode> {
    // Every report names its run, as the summary line does.
    if report.get("run_id").is_none() {
        report["run_id"] = serde_json::json!(stamp.id);
    }
    let published = file.map(|file| file.finish_value(&report)).transpose();
    // Keep the terminal copy available even when publishing the file fails.
    writeln!(
        out,
        "{}",
        serde_json::to_string_pretty(&report).expect("report is JSON")
    )?;
    if let Err(error) = published {
        eprintln!(
            "Cannot publish {} report: {error}",
            report["kind"].as_str().expect("report kind")
        );
        stamp.print_summary(out, "FAIL (report not saved)");
        return Ok(ExitCode::FAILURE);
    }
    stamp.print_summary(out, &output::result_label(&report));
    Ok(report_exit_code(&report, execute))
}

/// Exit code for an executed report whose generator lost offers to its own
/// schedule. The target was not judged, so this is neither a pass nor a failure.
const EXIT_INCONCLUSIVE: u8 = 3;

fn report_exit_code(report: &serde_json::Value, execute: bool) -> ExitCode {
    if report["verdict"] == "inconclusive" {
        ExitCode::from(EXIT_INCONCLUSIVE)
    } else if report["passed"].as_bool().unwrap_or(!execute) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn finish(
    document: output::Document,
    file: Option<output::ReportFile>,
    out: &mut impl Write,
    stamp: &output::RunStamp,
) -> ExitCode {
    if let Some(file) = file
        && let Err(error) = file.finish(&document, &stamp.id)
    {
        eprintln!("Cannot save JSON report: {error}");
        stamp.print_summary(out, "FAIL (report not saved)");
        return ExitCode::FAILURE;
    }
    if document.passed() {
        stamp.print_summary(out, "PASS");
        ExitCode::SUCCESS
    } else {
        stamp.print_summary(out, "FAIL");
        ExitCode::FAILURE
    }
}

async fn run_profile(
    options: profile::ProfileOptions,
    destination: Option<&Path>,
    out: &mut impl Write,
    stamp: &output::RunStamp,
) -> ExitCode {
    let file = match prepare_report(destination) {
        Ok(file) => file,
        Err(code) => return code,
    };
    match profile::run(options, out).await {
        Ok(Some(document)) => finish(document, file, out, stamp),
        Ok(None) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Profile error: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inconclusive_reports_get_their_own_exit_code() {
        let code = |report| report_exit_code(&report, true);
        assert_eq!(
            code(json!({"passed": true, "verdict": "pass"})),
            ExitCode::SUCCESS
        );
        assert_eq!(
            code(json!({"passed": false, "verdict": "fail"})),
            ExitCode::FAILURE
        );
        assert_eq!(
            code(json!({"passed": false, "verdict": "inconclusive"})),
            ExitCode::from(EXIT_INCONCLUSIVE)
        );
        // Suite reports carry no verdict and keep their pass/fail exit codes.
        assert_eq!(code(json!({"passed": false})), ExitCode::FAILURE);
        assert_eq!(
            report_exit_code(&json!({"passed": null}), false),
            ExitCode::SUCCESS
        );
    }

    #[test]
    fn printed_inconclusive_reports_exit_3() {
        let report = json!({"kind": "workload", "passed": false, "verdict": "inconclusive", "run_id": "run-1-2"});
        let mut out = Vec::new();
        let stamp = output::RunStamp::start();
        assert_eq!(
            finish_json_report(report.clone(), None, &mut out, true, &stamp).unwrap(),
            ExitCode::from(EXIT_INCONCLUSIVE)
        );
        let printed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(printed, report);
        // A report without a run ID gets the command's.
        let mut out = Vec::new();
        assert_eq!(
            finish_json_report(
                json!({"kind": "suite", "passed": true}),
                None,
                &mut out,
                true,
                &stamp,
            )
            .unwrap(),
            ExitCode::SUCCESS
        );
        let printed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(printed["run_id"], stamp.id);
    }
}
