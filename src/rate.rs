//! `--rate` for the direct commands: one fixed-rate request run through the
//! open-loop workload engine, so arrivals never wait for the server.
use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use reqwest::{Method, Url};
use serde_json::{Value, json};

use crate::{
    cli::{Options, RunOptions},
    workload,
};

/// Each actor keeps at most one request in flight, so actors set the cap.
pub const MAX_IN_FLIGHT: u16 = 128;
const OPERATION: &str = "direct";

/// The generated plan lives in a private directory removed after the run.
struct PlanDir(PathBuf);

impl PlanDir {
    fn create() -> io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("rusta-pitest-rate-{}-{nanos}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for PlanDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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
    let rate = run.rate.ok_or("rate_missing")?;
    let duration_secs = run.duration_secs.ok_or("--rate requires --duration-secs")?;
    let in_flight = run.concurrency.unwrap_or(MAX_IN_FLIGHT);
    if in_flight > MAX_IN_FLIGHT {
        return Err(format!(
            "--rate allows at most {MAX_IN_FLIGHT} requests in flight (--concurrency)"
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("--rate does not send credentials embedded in the URL".into());
    }
    let base_url = Url::parse(&format!("{}/", url.origin().ascii_serialization()))
        .map_err(|_| "--rate needs a URL with an HTTP origin")?;
    let directory = PlanDir::create().map_err(|_| "cannot create a temporary plan directory")?;
    let plan_path = directory.0.join("plan.json");
    if let Some(body) = &json {
        fs::write(directory.0.join("body.json"), body)
            .map_err(|_| "cannot write the temporary request body")?;
    }
    let plan = plan(
        &method,
        &url,
        &run,
        (rate, duration_secs, in_flight),
        json.is_some(),
    );
    fs::write(&plan_path, serde_json::to_vec(&plan).expect("plan is JSON"))
        .map_err(|_| "cannot write the temporary plan")?;
    let mut report = workload::run(workload::Options {
        plan: plan_path,
        execute: true,
        base_url: Some(base_url),
        operations: vec![OPERATION.to_owned()],
        report_checks: Vec::new(),
        allow_writes: method != Method::GET && method != Method::HEAD,
    })
    .await?;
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

fn ms(value: &Value) -> String {
    value
        .as_f64()
        .map_or_else(|| "n/a".to_owned(), |ms| format!("{ms:.3} ms"))
}

fn latency_line(histogram: &Value) -> String {
    if histogram["samples"].as_u64().unwrap_or(0) == 0 {
        return "  none".to_owned();
    }
    format!(
        "  p50: {} | p95: {} | p99: {} | max: {}",
        ms(&histogram["p50_ms"]),
        ms(&histogram["p95_ms"]),
        ms(&histogram["p99_ms"]),
        ms(&histogram["max_ms"]),
    )
}

/// A short terminal summary; the full workload report goes to --output.
pub fn print(report: &Value, out: &mut impl Write) -> io::Result<()> {
    let direct = &report["direct"];
    let counts = &report["counts"];
    let count = |key: &str| counts[key].as_u64().unwrap_or(0);
    let rates = &report["rates"];
    let rate = |key: &str| rates[key].as_f64().unwrap_or(0.0);
    let verdict = if report["passed"].as_bool() == Some(true) {
        "PASS"
    } else {
        "FAIL"
    };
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
    writeln!(
        out,
        "Achieved start rate: {:.2} /s (offered {:.2} /s)",
        rate("started_per_sec"),
        rate("offered_per_sec")
    )?;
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
    writeln!(
        out,
        "Latency: completed attempts, request start through full body or failure"
    )?;
    writeln!(out, "{}", latency_line(&report["metrics"]["latency"]))?;
    writeln!(out, "Start lag: scheduled time to actual start")?;
    writeln!(out, "{}", latency_line(&report["metrics"]["start_lag"]))?;
    if count("unsent") > 0 {
        writeln!(
            out,
            "Note: unsent offers were never measured. capacity or actor_busy means the in-flight cap \
             was reached; scheduler_late means this client fell behind its own schedule."
        )?;
    }
    writeln!(out, "Verdict: {verdict}")
}
