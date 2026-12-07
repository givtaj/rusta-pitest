//! `--rate` for the direct commands: one fixed-rate request run through the
//! open-loop workload engine, so arrivals never wait for the server.
use std::{
    fs::{self, OpenOptions},
    future::Future,
    io::{self, Write},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use reqwest::{Method, Url};
use serde_json::{Value, json};

use crate::{
    cli::{Options, RunOptions},
    workload,
    workload_http::MAX_BODY_BYTES,
};

/// Request slots for --rate. Each slot is one workload actor that holds at
/// most one request, and arrivals are assigned to the slots in turn.
pub const MAX_IN_FLIGHT: u16 = 128;
/// Matches the engine cap the scheduler fix sets (workload::MAX_RATE, 2,000).
/// The engine on this branch still accepts 10,000 but does not hold high rates.
pub const MAX_RATE: u32 = 2_000;
/// Limits the workload engine enforces, checked here so errors name the option.
const MAX_DURATION_SECS: u32 = 3_600;
const MAX_OFFERS: u64 = 1_000_000;
const MAX_TIMEOUT_MS: u32 = 300_000;
const OPERATION: &str = "direct";

/// The generated plan, and any JSON body, staged for the engine.
///
/// On Unix the directory is owner-only (0700) and its files are 0600. It is
/// removed when the run ends normally, on Ctrl-C, on SIGTERM and on SIGHUP; a
/// SIGKILL, a crash, or a Ctrl-C in the first few milliseconds of start-up can
/// leave it behind.
struct PlanDir(PathBuf);

impl PlanDir {
    fn create() -> io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("rusta-pitest-rate-{}-{nanos}", std::process::id()));
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        // Not recursive: an existing path, including a symlink, is refused.
        directory.create(&path)?;
        Ok(Self(path))
    }

    /// Write a new file that refuses an existing file or symlink.
    fn write(&self, name: &str, contents: &[u8]) -> io::Result<PathBuf> {
        let path = self.0.join(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&path)?.write_all(contents)?;
        Ok(path)
    }
}

impl Drop for PlanDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// SIGTERM and SIGHUP end a rate run early so the staged files are removed.
/// Ctrl-C stays with the engine, which drains and still reports.
struct Termination {
    #[cfg(unix)]
    signals: (tokio::signal::unix::Signal, tokio::signal::unix::Signal),
}

impl Termination {
    fn watch() -> Result<Self, String> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let watch = |kind| signal(kind).map_err(|_| "cannot watch for termination signals");
            Ok(Self {
                signals: (
                    watch(SignalKind::terminate())?,
                    watch(SignalKind::hangup())?,
                ),
            })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    async fn race(self, run: impl Future<Output = Result<Value, String>>) -> Result<Value, String> {
        #[cfg(unix)]
        {
            const STOPPED: &str = "stopped by a termination signal; no report was written";
            let (mut terminate, mut hangup) = self.signals;
            tokio::select! {
                result = run => result,
                _ = terminate.recv() => Err(STOPPED.into()),
                _ = hangup.recv() => Err(STOPPED.into()),
            }
        }
        #[cfg(not(unix))]
        run.await
    }
}

/// --rate rebuilds the query from name=value pairs. Refuse a query whose
/// pairs would not survive that rebuild. The message never echoes the query.
fn check_query(url: &Url) -> Result<(), String> {
    let Some(query) = url.query() else {
        return Ok(());
    };
    let sendable = query.split('&').all(|pair| {
        pair.split_once('=').is_some_and(|(name, value)| {
            !name.is_empty() && decodes_to_utf8(name) && decodes_to_utf8(value)
        })
    });
    if sendable {
        Ok(())
    } else {
        Err(
            "--rate cannot send this query unchanged (it needs name=value pairs with \
             well-formed escapes in valid UTF-8); drop --rate or use a workload plan"
                .into(),
        )
    }
}

/// Percent-decode one query component; malformed escapes and bytes that are
/// not UTF-8 would be sent differently, so both fail.
fn decodes_to_utf8(component: &str) -> bool {
    let hex = |byte: u8| char::from(byte).to_digit(16);
    let bytes = component.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let (Some(high), Some(low)) = (
                bytes.get(index + 1).copied().and_then(hex),
                bytes.get(index + 2).copied().and_then(hex),
            ) else {
                return false;
            };
            decoded.push((high * 16 + low) as u8);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).is_ok()
}

/// The engine's limits, stated in terms of the options a user typed.
fn check_limits(
    rate: u32,
    duration_secs: u32,
    timeout_ms: u32,
    body_bytes: usize,
) -> Result<(), String> {
    if !(1..=MAX_RATE).contains(&rate) {
        return Err(format!("--rate must be from 1 to {MAX_RATE}"));
    }
    if duration_secs > MAX_DURATION_SECS {
        return Err(format!(
            "--rate allows --duration-secs of at most {MAX_DURATION_SECS}"
        ));
    }
    if u64::from(rate) * u64::from(duration_secs) > MAX_OFFERS {
        return Err("--rate times --duration-secs may offer at most 1,000,000 requests".into());
    }
    if timeout_ms > MAX_TIMEOUT_MS {
        return Err(format!(
            "--rate allows --timeout-ms of at most {MAX_TIMEOUT_MS}"
        ));
    }
    if body_bytes > MAX_BODY_BYTES {
        return Err(format!(
            "--rate allows a --json body of at most {MAX_BODY_BYTES} bytes"
        ));
    }
    Ok(())
}

/// Replace engine codes a direct user cannot act on with what to change.
fn explain(code: String) -> String {
    if code == "request_path_invalid" {
        "--rate does not accept this URL path (no empty segments, encoded slashes or \
         backslashes, encoded control characters such as %00, malformed % escapes, or more \
         than 8192 bytes)"
            .into()
    } else if code.starts_with("query_") {
        "--rate does not accept this query (at most 32 pairs; names up to 128 bytes, \
         values up to 4096 bytes, and 8192 bytes once encoded)"
            .into()
    } else {
        code
    }
}

/// Build a single-operation workload plan equivalent to the direct request.
fn plan(
    method: &Method,
    url: &Url,
    run: &RunOptions,
    (rate, duration_secs, in_flight): (u32, u32, u16),
    has_body: bool,
) -> Value {
    let actors: Vec<String> = (0..in_flight).map(|index| format!("a{index:03}")).collect();
    let query: Vec<Value> = url
        .query_pairs()
        .map(|(name, value)| json!({"name": name, "value": value}))
        .collect();
    let mut request = json!({"method": method.as_str(), "path": url.path(), "query": query});
    if let Some(status) = run.expect_status {
        request["expect_status"] = json!(status);
    }
    if has_body {
        request["body_file"] = json!("body.json");
        request["content_type"] = json!("application/json");
    }
    json!({
        "workload_version": 1,
        "actors": actors.iter().map(|id| (id.clone(), json!({}))).collect::<serde_json::Map<_, _>>(),
        "requests": {OPERATION: request},
        "groups": {OPERATION: {"actors": actors, "max_in_flight": in_flight, "requests": [OPERATION]}},
        "phases": [{"name": "rate", "duration_ms": u64::from(duration_secs) * 1000, "rates": {OPERATION: rate}}],
        "max_in_flight": in_flight,
        "timeout_ms": run.timeout_ms,
        "drain_timeout_ms": run.timeout_ms,
    })
}

pub async fn run(method: Method, options: Options, json: Option<String>) -> Result<Value, String> {
    let Options { url, run } = options;
    let rate = run.rate.ok_or("--rate is missing")?;
    let duration_secs = run.duration_secs.ok_or("--rate requires --duration-secs")?;
    let in_flight = run.concurrency.unwrap_or(MAX_IN_FLIGHT);
    if in_flight > MAX_IN_FLIGHT {
        return Err(format!(
            "--rate allows at most {MAX_IN_FLIGHT} request slots (--concurrency)"
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("--rate does not send credentials embedded in the URL".into());
    }
    check_query(&url)?;
    // Checked before anything is staged, so an oversized body never reaches disk.
    check_limits(
        rate,
        duration_secs,
        run.timeout_ms,
        json.as_ref().map_or(0, String::len),
    )?;
    let base_url = Url::parse(&format!("{}/", url.origin().ascii_serialization()))
        .map_err(|_| "--rate needs a URL with an HTTP origin")?;
    // Watch before staging, so SIGTERM and SIGHUP cannot arrive between the two.
    // Ctrl-C is handled by the engine, which starts listening a few milliseconds
    // after staging.
    let termination = Termination::watch()?;
    let directory = PlanDir::create().map_err(|_| "cannot create a temporary plan directory")?;
    if let Some(body) = &json {
        directory
            .write("body.json", body.as_bytes())
            .map_err(|_| "cannot write the temporary request body")?;
    }
    let plan = plan(
        &method,
        &url,
        &run,
        (rate, duration_secs, in_flight),
        json.is_some(),
    );
    let plan_path = directory
        .write(
            "plan.json",
            &serde_json::to_vec(&plan).expect("plan is JSON"),
        )
        .map_err(|_| "cannot write the temporary plan")?;
    let mut report = termination
        .race(async {
            workload::run(workload::Options {
                plan: plan_path,
                execute: true,
                base_url: Some(base_url),
                operations: vec![OPERATION.to_owned()],
                report_checks: Vec::new(),
                allow_writes: method != Method::GET && method != Method::HEAD,
            })
            .await
            .map_err(explain)
        })
        .await?;
    // The staged directory is removed when `directory` drops at the end of this function.
    // Reports omit credentials, query tokens, fragments, and request bodies.
    report["direct"] = json!({
        "method": method.as_str(),
        "url": crate::cli::redacted_url(&url).as_str(),
        "query_redacted": url.query().is_some(),
        "body_bytes": json.as_ref().map_or(0, String::len),
        "rate_per_sec": rate,
        "duration_secs": duration_secs,
        "max_in_flight": in_flight,
        "timeout_ms": run.timeout_ms,
        "expect_status": run.expect_status,
    });
    Ok(report)
}

/// 0 for a pass, 3 when the engine judged the run inconclusive (only its own
/// scheduling lost offers), and 1 otherwise.
pub fn exit_status(report: &Value) -> u8 {
    if report["verdict"] == "inconclusive" {
        3
    } else if report["passed"] == true {
        0
    } else {
        1
    }
}

fn ms(value: Option<f64>) -> String {
    value.map_or_else(|| "n/a".to_owned(), |ms| format!("{ms:.3} ms"))
}

fn latency_line(histogram: &Value) -> String {
    if histogram["samples"].as_u64().unwrap_or(0) == 0 {
        return "  none".to_owned();
    }
    let max = histogram["max_ms"].as_f64();
    // Engine quantiles are histogram bucket values and can exceed the exact maximum.
    let quantile = |key: &str| {
        histogram[key]
            .as_f64()
            .map(|value| max.map_or(value, |max| value.min(max)))
    };
    format!(
        "  p50: {} | p95: {} | p99: {} | max: {}",
        ms(quantile("p50_ms")),
        ms(quantile("p95_ms")),
        ms(quantile("p99_ms")),
        ms(max),
    )
}

/// Why an offer was not sent, for each reason that can be explained here.
const UNSENT_CAUSES: [(&str, &str); 3] = [
    ("capacity", "the in-flight cap (-c) was reached."),
    (
        "actor_busy",
        "the slot this offer was assigned to was still busy with an earlier request. \
         Slots are used in turn, so this can happen while other slots are free.",
    ),
    (
        "scheduler_late",
        "this client fell behind its own schedule; a client limit, not a result about the target.",
    ),
];

/// A short terminal summary; the full workload report goes to --output.
pub fn print(report: &Value, out: &mut impl Write) -> io::Result<()> {
    let direct = &report["direct"];
    let counts = &report["counts"];
    let count = |key: &str| counts[key].as_u64().unwrap_or(0);
    let reason = |key: &str| counts["reasons"][key].as_u64().unwrap_or(0);
    let rates = &report["rates"];
    let rate = |key: &str| rates[key].as_f64().unwrap_or(0.0);
    let interrupted = report["interrupted"] == true;
    // The engine's elapsed time includes the drain, so the interruption is
    // timed by the offers that fell due before it. That count-based time can be
    // up to one offer interval late, so the printed time is capped at elapsed.
    let elapsed = report["elapsed_secs"].as_f64().unwrap_or(0.0);
    let cancelled = reason("run_cancelled");
    let requested = direct["rate_per_sec"].as_f64().unwrap_or(0.0);
    let offering_secs = if requested > 0.0 {
        count("offered").saturating_sub(cancelled) as f64 / requested
    } else {
        0.0
    };
    let interrupted_secs = offering_secs.min(elapsed);

    writeln!(out, "Mode: HTTP/1.1, fixed rate, open loop")?;
    writeln!(
        out,
        "{} {}{}",
        direct["method"].as_str().unwrap_or(""),
        direct["url"].as_str().unwrap_or(""),
        if direct["query_redacted"] == true {
            " (query redacted)"
        } else {
            ""
        }
    )?;
    writeln!(
        out,
        "Requested rate: {} /s for {} s, at most {} in flight",
        direct["rate_per_sec"], direct["duration_secs"], direct["max_in_flight"]
    )?;
    if interrupted && cancelled > 0 {
        writeln!(
            out,
            "Interrupted about {interrupted_secs:.1} s into the {} s window: {cancelled} offers \
             were cancelled before they were due. The run ended after {elapsed:.1} s, including \
             any drain.",
            direct["duration_secs"]
        )?;
    } else if interrupted {
        writeln!(
            out,
            "Interrupted after the last offer was made. The run ended after {elapsed:.1} s, \
             including any drain."
        )?;
    }
    writeln!(
        out,
        "Offered: {} | Started: {} | Unsent: {}",
        count("offered"),
        count("started"),
        count("unsent")
    )?;
    writeln!(
        out,
        "Passed: {} | Failed: {} | Cancelled: {}",
        count("passed"),
        count("failed"),
        count("cancelled")
    )?;
    if interrupted {
        let started = if offering_secs > 0.0 {
            format!("{:.2} /s", count("started") as f64 / offering_secs)
        } else {
            "n/a".to_owned()
        };
        writeln!(
            out,
            "Start rate while running: {started} (requested {} /s)",
            direct["rate_per_sec"]
        )?;
    } else {
        writeln!(
            out,
            "Achieved start rate: {:.2} /s over the planned window (offered {:.2} /s)",
            rate("started_per_sec"),
            rate("offered_per_sec")
        )?;
    }
    writeln!(
        out,
        "Completed throughput: {:.2} /s",
        rate("completed_per_sec")
    )?;
    let reasons = counts["reasons"]
        .as_object()
        .map(|reasons| {
            reasons
                .iter()
                .map(|(reason, count)| format!("{reason}={count}"))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    writeln!(
        out,
        "Outcomes: {}",
        if reasons.is_empty() { "none" } else { &reasons }
    )?;
    let latency = &report["metrics"]["latency"];
    writeln!(
        out,
        "Latency: all completed attempts, failures included, request start through full body or failure"
    )?;
    writeln!(out, "{}", latency_line(latency))?;
    let failed = count("failed");
    if failed > 0 {
        writeln!(
            out,
            "Note: {failed} of {} completed attempts failed and are included above; --rate prints \
             no success-only line. Per-request status and timing are in the evidence records \
             of a report saved with --output; the records are bounded.",
            count("passed") + failed
        )?;
    }
    if (1..100).contains(&latency["samples"].as_u64().unwrap_or(0)) {
        writeln!(
            out,
            "Note: fewer than 100 samples; tail percentiles are not stable."
        )?;
    }
    writeln!(out, "Start lag: scheduled time to actual start")?;
    writeln!(out, "{}", latency_line(&report["metrics"]["start_lag"]))?;
    let causes: Vec<_> = UNSENT_CAUSES
        .iter()
        .filter(|(key, _)| reason(key) > 0)
        .collect();
    if !causes.is_empty() {
        writeln!(out, "Note: unsent offers were never measured.")?;
        for (key, cause) in causes {
            writeln!(out, "  {key}: {cause}")?;
        }
    }
    let verdict = match report["verdict"].as_str() {
        Some("pass") => "PASS",
        Some("fail") => "FAIL",
        Some("inconclusive") => "INCONCLUSIVE",
        _ if report["passed"] == true => "PASS",
        _ => "FAIL",
    };
    if verdict == "INCONCLUSIVE" {
        writeln!(
            out,
            "The client, not the target, fell behind its schedule, so the target was not judged."
        )?;
    }
    if verdict == "FAIL" && interrupted {
        writeln!(out, "Verdict: FAIL (interrupted)")
    } else {
        writeln!(out, "Verdict: {verdict}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn printed(report: &Value) -> String {
        let mut out = Vec::new();
        print(report, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn report(counts: Value, extra: Value) -> Value {
        let mut report = json!({
            "passed": false,
            "interrupted": false,
            "elapsed_secs": 2.0,
            "direct": {"method": "GET", "url": "http://127.0.0.1:1/x", "query_redacted": false,
                "rate_per_sec": 20, "duration_secs": 2, "max_in_flight": 128},
            "counts": counts,
            "rates": {"offered_per_sec": 20.0, "started_per_sec": 20.0, "completed_per_sec": 20.0},
            "metrics": {
                "latency": {"samples": 40, "p50_ms": 1.0, "p95_ms": 2.0, "p99_ms": 3.0, "max_ms": 4.0},
                "start_lag": {"samples": 40, "p50_ms": 0.1, "p95_ms": 0.2, "p99_ms": 0.3, "max_ms": 0.4},
            },
        });
        for (key, value) in extra.as_object().unwrap() {
            report[key] = value.clone();
        }
        report
    }

    #[test]
    fn queries_that_survive_the_rebuild_are_accepted() {
        for text in [
            "http://h/q",
            "http://h/q?a=1&b=two",
            "http://h/q?a=&b=%20x",
            "http://h/q?a=b=c",
            "http://h/q?caf%C3%A9=%E2%82%AC",
        ] {
            assert_eq!(check_query(&url(text)), Ok(()), "{text}");
        }
    }

    #[test]
    fn queries_the_rebuild_would_change_are_refused_without_echoing_them() {
        for text in [
            "http://h/q?flagMARK",
            "http://h/q?a=1&&b=MARK",
            "http://h/q?",
            "http://h/q?=MARK",
            "http://h/q?a=%FFMARK",
            "http://h/q?a=%G1MARK",
            "http://h/q?a=MARK%2",
            "http://h/q?a=%+1MARK",
        ] {
            let error = check_query(&url(text)).unwrap_err();
            assert!(
                error.starts_with("--rate cannot send this query unchanged"),
                "{text}"
            );
            assert!(!error.contains("MARK"), "{text}: {error}");
        }
    }

    #[test]
    fn engine_limits_are_named_by_option_before_anything_is_staged() {
        assert_eq!(check_limits(10, 10, 5000, 10), Ok(()));
        assert_eq!(check_limits(MAX_RATE, 500, 300_000, MAX_BODY_BYTES), Ok(()));
        let error = |rate, duration, timeout, body| {
            check_limits(rate, duration, timeout, body).unwrap_err()
        };
        assert_eq!(error(2_001, 1, 5000, 0), "--rate must be from 1 to 2000");
        assert_eq!(
            error(1, 3_601, 5000, 0),
            "--rate allows --duration-secs of at most 3600"
        );
        assert_eq!(
            error(2_000, 501, 5000, 0),
            "--rate times --duration-secs may offer at most 1,000,000 requests"
        );
        assert_eq!(
            error(1, 1, 300_001, 0),
            "--rate allows --timeout-ms of at most 300000"
        );
        assert_eq!(
            error(1, 1, 5000, MAX_BODY_BYTES + 1),
            "--rate allows a --json body of at most 65536 bytes"
        );
    }

    #[test]
    fn engine_codes_become_instructions() {
        assert!(
            explain("request_path_invalid".into())
                .starts_with("--rate does not accept this URL path")
        );
        assert!(
            explain("query_pair_limit".into()).starts_with("--rate does not accept this query")
        );
        assert!(
            explain("query_value_exceeds_limit".into())
                .starts_with("--rate does not accept this query")
        );
        assert_eq!(
            explain("timeout_must_be_positive".into()),
            "timeout_must_be_positive"
        );
    }

    #[test]
    fn printed_percentiles_never_exceed_the_maximum() {
        let line = latency_line(&json!({
            "samples": 5, "p50_ms": 1.0, "p95_ms": 10.271, "p99_ms": 10.271, "max_ms": 10.268,
        }));
        assert_eq!(
            line,
            "  p50: 1.000 ms | p95: 10.268 ms | p99: 10.268 ms | max: 10.268 ms"
        );
        assert_eq!(latency_line(&json!({"samples": 0})), "  none");
    }

    #[test]
    fn failures_and_small_samples_are_called_out() {
        let text = printed(&report(
            json!({"offered": 40, "started": 40, "completed": 40, "passed": 20, "failed": 20,
                "cancelled": 0, "unsent": 0, "reasons": {"passed": 20, "unexpected_status": 20}}),
            json!({}),
        ));
        assert!(
            text.contains("Latency: all completed attempts, failures included"),
            "{text}"
        );
        assert!(
            text.contains("Note: 20 of 40 completed attempts failed"),
            "{text}"
        );
        assert!(text.contains("Note: fewer than 100 samples"), "{text}");
        assert!(!text.contains("unsent offers"), "{text}");
        assert!(text.ends_with("Verdict: FAIL\n"), "{text}");

        let mut clean = report(
            json!({"offered": 200, "started": 200, "completed": 200, "passed": 200, "failed": 0,
                "cancelled": 0, "unsent": 0, "reasons": {"passed": 200}}),
            json!({"passed": true}),
        );
        clean["metrics"]["latency"]["samples"] = json!(200);
        let text = printed(&clean);
        assert!(!text.contains("Note:"), "{text}");
        assert!(
            text.contains("Achieved start rate: 20.00 /s over the planned window"),
            "{text}"
        );
        assert!(text.ends_with("Verdict: PASS\n"), "{text}");
    }

    #[test]
    fn unsent_notes_name_only_the_reasons_that_occurred() {
        let text = printed(&report(
            json!({"offered": 40, "started": 30, "completed": 30, "passed": 30, "failed": 0,
                "cancelled": 0, "unsent": 10, "reasons": {"passed": 30, "actor_busy": 10}}),
            json!({}),
        ));
        assert!(
            text.contains("Note: unsent offers were never measured.\n  actor_busy: the slot"),
            "{text}"
        );
        assert!(text.contains("while other slots are free"), "{text}");
        assert!(
            !text.contains("capacity:") && !text.contains("scheduler_late:"),
            "{text}"
        );
    }

    #[test]
    fn an_interrupted_run_says_so() {
        let direct = |rate_per_sec: u32, duration_secs: u32| {
            json!({"method": "GET", "url": "http://127.0.0.1:1/x", "query_redacted": false,
                "rate_per_sec": rate_per_sec, "duration_secs": duration_secs, "max_in_flight": 128})
        };
        let text = printed(&report(
            json!({"offered": 150, "started": 11, "completed": 11, "passed": 11, "failed": 0,
                "cancelled": 0, "unsent": 139, "reasons": {"passed": 11, "run_cancelled": 139}}),
            json!({"interrupted": true, "elapsed_secs": 2.4, "direct": direct(5, 30),
                "rates": {"offered_per_sec": 5.0, "started_per_sec": 0.37, "completed_per_sec": 4.58}}),
        ));
        for line in [
            "Interrupted about 2.2 s into the 30 s window: 139 offers were cancelled before they \
             were due. The run ended after 2.4 s, including any drain.",
            "Start rate while running: 5.00 /s (requested 5 /s)",
        ] {
            assert!(
                text.lines().any(|candidate| candidate == line),
                "{line:?} in {text}"
            );
        }
        assert!(text.ends_with("Verdict: FAIL (interrupted)\n"), "{text}");
        for absent in [
            "capacity",
            "scheduler_late",
            "Achieved start rate",
            "unsent offers",
        ] {
            assert!(!text.contains(absent), "{absent} in {text}");
        }

        // A long drain must not lower the start rate or move the interruption.
        let text = printed(&report(
            json!({"offered": 15, "started": 5, "completed": 5, "passed": 5, "failed": 0,
                "cancelled": 0, "unsent": 10, "reasons": {"passed": 5, "run_cancelled": 10}}),
            json!({"interrupted": true, "elapsed_secs": 3.3, "direct": direct(5, 3)}),
        ));
        for line in [
            "Interrupted about 1.0 s into the 3 s window: 10 offers were cancelled before they \
             were due. The run ended after 3.3 s, including any drain.",
            "Start rate while running: 5.00 /s (requested 5 /s)",
        ] {
            assert!(
                text.lines().any(|candidate| candidate == line),
                "{line:?} in {text}"
            );
        }

        // Ctrl-C during the final drain cancels no offers.
        let text = printed(&report(
            json!({"offered": 15, "started": 15, "completed": 15, "passed": 15, "failed": 0,
                "cancelled": 0, "unsent": 0, "reasons": {"passed": 15}}),
            json!({"interrupted": true, "elapsed_secs": 4.0, "direct": direct(5, 3)}),
        ));
        for line in [
            "Interrupted after the last offer was made. The run ended after 4.0 s, including any \
             drain.",
            "Start rate while running: 5.00 /s (requested 5 /s)",
        ] {
            assert!(
                text.lines().any(|candidate| candidate == line),
                "{line:?} in {text}"
            );
        }
        assert!(text.ends_with("Verdict: FAIL (interrupted)\n"), "{text}");

        // At low rates the offer count runs ahead of the clock; the printed
        // interruption never comes after the end of the run.
        let text = printed(&report(
            json!({"offered": 3, "started": 1, "completed": 1, "passed": 1, "failed": 0,
                "cancelled": 0, "unsent": 2, "reasons": {"passed": 1, "run_cancelled": 2}}),
            json!({"interrupted": true, "elapsed_secs": 0.3, "direct": direct(1, 3)}),
        ));
        for line in [
            "Interrupted about 0.3 s into the 3 s window: 2 offers were cancelled before they \
             were due. The run ended after 0.3 s, including any drain.",
            "Start rate while running: 1.00 /s (requested 1 /s)",
        ] {
            assert!(
                text.lines().any(|candidate| candidate == line),
                "{line:?} in {text}"
            );
        }
    }

    #[test]
    fn the_engine_verdict_sets_the_label_and_exit_status() {
        assert_eq!(exit_status(&json!({"passed": true})), 0);
        assert_eq!(exit_status(&json!({"passed": false})), 1);
        assert_eq!(
            exit_status(&json!({"passed": false, "verdict": "inconclusive"})),
            3
        );
        assert_eq!(exit_status(&json!({"passed": true, "verdict": "pass"})), 0);
        assert_eq!(exit_status(&json!({"passed": false, "verdict": "fail"})), 1);
        let text = printed(&report(
            json!({"offered": 40, "started": 39, "completed": 39, "passed": 39, "failed": 0,
                "cancelled": 0, "unsent": 1, "reasons": {"passed": 39, "scheduler_late": 1}}),
            json!({"verdict": "inconclusive"}),
        ));
        assert!(
            text.contains("  scheduler_late: this client fell behind its own schedule"),
            "{text}"
        );
        assert!(
            text.ends_with(
                "The client, not the target, fell behind its schedule, so the target was not judged.\nVerdict: INCONCLUSIVE\n"
            ),
            "{text}"
        );
    }
}
