use std::{
    collections::BTreeMap,
    error::Error,
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use hdrhistogram::Histogram;
use reqwest::{
    Client, ClientBuilder, Method, Request, StatusCode, header::HeaderMap, redirect, retry,
};
use tokio::task::JoinSet;

use crate::{
    cli::Options,
    contract::{ContractBody, ContractStats, SimulationContract},
};

pub(crate) type BenchError = Box<dyn Error + Send + Sync>;

pub struct Report {
    stats: Stats,
    elapsed: Duration,
    concurrency: u32,
    duration: Option<Duration>,
    request: serde_json::Value,
    header_names: Vec<String>,
    workload: serde_json::Value,
    started_at_unix_ms: u64,
    finished_at_unix_ms: u64,
    contract_enabled: bool,
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone)]
enum Limit {
    /// One budget shared by every worker, so a worker on a slow connection
    /// never leaves the others idle while it works through a fixed quota.
    Requests(Arc<AtomicU32>),
    Deadline(Instant),
}

impl Limit {
    fn next_request(&self) -> bool {
        match self {
            Self::Requests(remaining) => remaining
                .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                    count.checked_sub(1)
                })
                .is_ok(),
            Self::Deadline(deadline) => Instant::now() < *deadline,
        }
    }
}

/// Latency samples with the exact maximum kept beside the histogram.
struct Latency {
    histogram: Histogram<u64>,
    max_us: u64,
}

impl Latency {
    fn new() -> Result<Self, BenchError> {
        Ok(Self {
            histogram: Histogram::new(3)?,
            max_us: 0,
        })
    }

    fn record(&mut self, elapsed_us: u64) -> Result<(), BenchError> {
        self.histogram.record(elapsed_us)?;
        self.max_us = self.max_us.max(elapsed_us);
        Ok(())
    }

    fn merge(&mut self, other: &Self) -> Result<(), BenchError> {
        self.histogram.add(&other.histogram)?;
        self.max_us = self.max_us.max(other.max_us);
        Ok(())
    }

    /// Histogram buckets round up; never report a percentile above the exact maximum.
    fn quantile(&self, quantile: f64) -> u64 {
        self.histogram.value_at_quantile(quantile).min(self.max_us)
    }

    fn len(&self) -> u64 {
        self.histogram.len()
    }

    fn to_json(&self) -> serde_json::Value {
        if self.histogram.is_empty() {
            return serde_json::json!({
                "samples": 0, "p50_us": null, "p95_us": null, "p99_us": null, "max_us": null,
            });
        }
        serde_json::json!({
            "samples": self.histogram.len(),
            "p50_us": self.quantile(0.50),
            "p95_us": self.quantile(0.95),
            "p99_us": self.quantile(0.99),
            "max_us": self.max_us,
        })
    }

    fn line(&self) -> String {
        if self.histogram.is_empty() {
            return "  none".to_owned();
        }
        let ms = |us: u64| us as f64 / 1000.0;
        format!(
            "  p50: {:.3} ms | p95: {:.3} ms | p99: {:.3} ms | max: {:.3} ms",
            ms(self.quantile(0.50)),
            ms(self.quantile(0.95)),
            ms(self.quantile(0.99)),
            ms(self.max_us),
        )
    }
}

struct Stats {
    succeeded: u64,
    unexpected_status: u64,
    timeouts: u64,
    transport_errors: u64,
    statuses: BTreeMap<u16, u64>,
    latency_us: Latency,
    success_latency_us: Latency,
    contract: ContractStats,
}

impl Stats {
    fn new() -> Result<Self, BenchError> {
        Ok(Self {
            succeeded: 0,
            unexpected_status: 0,
            timeouts: 0,
            transport_errors: 0,
            statuses: BTreeMap::new(),
            latency_us: Latency::new()?,
            success_latency_us: Latency::new()?,
            contract: ContractStats::default(),
        })
    }

    fn merge(&mut self, other: Self) -> Result<(), BenchError> {
        self.succeeded += other.succeeded;
        self.unexpected_status += other.unexpected_status;
        self.timeouts += other.timeouts;
        self.transport_errors += other.transport_errors;
        for (status, count) in other.statuses {
            *self.statuses.entry(status).or_default() += count;
        }
        self.latency_us.merge(&other.latency_us)?;
        self.success_latency_us.merge(&other.success_latency_us)?;
        self.contract.merge(other.contract);
        Ok(())
    }
}

/// The HTTP client settings of a direct request, shared with `doctor`.
pub(crate) fn client_builder(timeout: Duration) -> ClientBuilder {
    Client::builder()
        .http1_only()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .timeout(timeout)
}

/// `headers` come from [`crate::headers::HeaderOptions::resolve`]; reports
/// and terminal output name them but never show their values.
pub async fn run(
    method: Method,
    options: Options,
    json: Option<String>,
    headers: HeaderMap,
) -> Result<Report, BenchError> {
    run_with_contract(method, options, json, headers, None).await
}

pub async fn run_with_contract(
    method: Method,
    options: Options,
    json: Option<String>,
    headers: HeaderMap,
    contract: Option<SimulationContract>,
) -> Result<Report, BenchError> {
    let Options {
        url, run: options, ..
    } = options;
    let duration = options
        .duration_secs
        .map(|seconds| Duration::from_secs(u64::from(seconds)));
    let requested_concurrency = options.concurrency.unwrap_or(1);
    let concurrency = if duration.is_some() {
        u32::from(requested_concurrency)
    } else {
        u32::from(requested_concurrency).min(options.requests)
    };
    // Reports omit credentials, query tokens, fragments, request bodies, and
    // header values; only header names are kept.
    let header_names = crate::headers::names(&headers);
    let request_metadata = serde_json::json!({
        "method": method.as_str(),
        "url": crate::cli::redacted_url(&url).as_str(),
        "query_redacted": url.query().is_some(),
        "body_bytes": json.as_ref().map_or(0, String::len),
        "header_names": header_names,
    });
    let workload = serde_json::json!({
        "mode": if duration.is_some() { "duration" } else { "requests" },
        "requests": duration.is_none().then_some(options.requests),
        "duration_secs": options.duration_secs,
        "requested_concurrency": requested_concurrency,
        "effective_concurrency": concurrency,
        "timeout_ms": options.timeout_ms,
        "expect_status": options.expect_status,
    });
    let client = client_builder(Duration::from_millis(u64::from(options.timeout_ms)))
        .pool_max_idle_per_host(concurrency as usize)
        .build()?;

    let mut builder = client.request(method, url);
    if let Some(json) = json {
        // An explicit Content-Type header replaces the JSON default.
        if !headers.contains_key(reqwest::header::CONTENT_TYPE) {
            builder = builder.header(reqwest::header::CONTENT_TYPE, "application/json");
        }
        builder = builder.body(json);
    }
    let builder = builder.headers(headers);
    let request = builder.build()?;
    let mut stats = Stats::new()?;
    let mut workers = JoinSet::new();
    let started_at_unix_ms = unix_ms();
    let started = Instant::now();
    let deadline = duration
        .map(|duration| {
            started
                .checked_add(duration)
                .ok_or("duration exceeds the system clock range")
        })
        .transpose()?;

    let limit = if let Some(deadline) = deadline {
        // All workers use the same deadline and keep one request in flight.
        Limit::Deadline(deadline)
    } else {
        // Workers draw from one shared budget until it is spent.
        Limit::Requests(Arc::new(AtomicU32::new(options.requests)))
    };
    for _ in 0..concurrency {
        let client = client.clone();
        let request = request
            .try_clone()
            .ok_or("the request body cannot be replayed")?;
        workers.spawn(run_worker(
            client,
            request,
            limit.clone(),
            options.expect_status,
            contract,
        ));
    }

    while let Some(result) = workers.join_next().await {
        stats.merge(result??)?;
    }

    Ok(Report {
        stats,
        elapsed: started.elapsed(),
        concurrency,
        duration,
        request: request_metadata,
        header_names,
        workload,
        started_at_unix_ms,
        finished_at_unix_ms: unix_ms(),
        contract_enabled: contract.is_some(),
    })
}

async fn run_worker(
    client: Client,
    request: Request,
    limit: Limit,
    expected_status: Option<u16>,
    contract: Option<SimulationContract>,
) -> Result<Stats, BenchError> {
    let mut stats = Stats::new()?;
    while limit.next_request() {
        let request = request
            .try_clone()
            .ok_or("the request body cannot be replayed")?;
        let started = Instant::now();
        let result = send(&client, request, contract.is_some()).await;
        // Record every attempt, including failures, after consuming the body.
        let elapsed_us = u64::try_from(started.elapsed().as_micros())?.max(1);
        stats.latency_us.record(elapsed_us)?;

        match result {
            Ok((status, captured)) => {
                // Validate after the latency sample; throughput still includes
                // capture/validation overhead. Status accounting stays separate.
                if let (Some(contract), Some(captured)) = (contract, captured) {
                    stats.contract.record(contract.validate(status, &captured));
                }
                *stats.statuses.entry(status.as_u16()).or_default() += 1;
                let accepted = expected_status.map_or_else(
                    || status.is_success(),
                    |expected| status.as_u16() == expected,
                );
                if accepted {
                    stats.succeeded += 1;
                    stats.success_latency_us.record(elapsed_us)?;
                } else {
                    stats.unexpected_status += 1;
                }
            }
            Err(error) if error.is_timeout() => stats.timeouts += 1,
            Err(_) => stats.transport_errors += 1,
        }
    }
    Ok(stats)
}

async fn send(
    client: &Client,
    request: Request,
    capture_contract: bool,
) -> Result<(StatusCode, Option<ContractBody>), reqwest::Error> {
    let mut response = client.execute(request).await?;
    let status = response.status();
    let mut captured = capture_contract.then(|| ContractBody::new(response.headers()));
    // Always drain, including oversized bodies, to retain connection reuse and
    // full-response timing. Ordinary requests retain no body data.
    while let Some(chunk) = response.chunk().await? {
        if let Some(captured) = &mut captured {
            captured.capture(&chunk);
        }
    }
    Ok((status, captured))
}

impl Report {
    pub fn to_json(&self) -> serde_json::Value {
        let stats = &self.stats;
        let seconds = self.elapsed.as_secs_f64();
        let responses = stats.succeeded + stats.unexpected_status;
        let mut report = serde_json::json!({
            "request": self.request,
            "workload": self.workload,
            "started_at_unix_ms": self.started_at_unix_ms,
            "finished_at_unix_ms": self.finished_at_unix_ms,
            "metrics": {
                "attempted": stats.latency_us.len(),
                "succeeded": stats.succeeded,
                "unexpected_status": stats.unexpected_status,
                "timeouts": stats.timeouts,
                "transport_errors": stats.transport_errors,
                "complete_responses": responses,
                "status_counts": stats.statuses,
                "elapsed_secs": seconds,
                "complete_responses_per_sec": responses as f64 / seconds,
                "successful_responses_per_sec": stats.succeeded as f64 / seconds,
                "latency": stats.latency_us.to_json(),
                "success_latency": stats.success_latency_us.to_json(),
            },
        });
        if self.contract_enabled {
            report["contract_validation"] = self.stats.contract.to_json();
        }
        report
    }

    pub fn passed(&self) -> bool {
        self.stats.succeeded > 0
            && self.stats.unexpected_status + self.stats.timeouts + self.stats.transport_errors == 0
            && self.stats.contract.failed == 0
    }

    pub fn print_verdict(
        &self,
        out: &mut impl Write,
        method: &Method,
        path: &str,
        expected: Option<u16>,
    ) -> io::Result<()> {
        let verdict = if self.passed() { "PASS" } else { "FAIL" };
        let outcome = if let Some(status) = self.stats.statuses.keys().next() {
            format!("returned {status}")
        } else if self.stats.timeouts > 0 {
            "timed out".to_owned()
        } else {
            "failed with a transport error".to_owned()
        };
        let expected = expected.map_or_else(|| "2xx".to_owned(), |status| status.to_string());
        writeln!(
            out,
            "{verdict} — {method} {path} {outcome} (expected {expected})"
        )
    }

    pub fn print(&self, out: &mut impl Write) -> io::Result<()> {
        let stats = &self.stats;
        let samples = stats.latency_us.len();
        let responses = stats.succeeded + stats.unexpected_status;
        let seconds = self.elapsed.as_secs_f64();

        if let Some(duration) = self.duration {
            writeln!(out, "Mode: HTTP/1.1, duration, closed loop")?;
            writeln!(out, "Request window: {} s", duration.as_secs())?;
            writeln!(
                out,
                "In-flight requests finish under their per-request timeout."
            )?;
        } else {
            writeln!(out, "Mode: HTTP/1.1, fixed request count, closed loop")?;
        }
        if !self.header_names.is_empty() {
            writeln!(
                out,
                "Headers sent: {} (values hidden)",
                self.header_names.join(", ")
            )?;
        }
        writeln!(out, "Warmup: none (connection setup is included)")?;
        writeln!(out, "Concurrency: {}", self.concurrency)?;
        writeln!(out, "Requests: {samples}")?;
        writeln!(out, "Succeeded: {}", stats.succeeded)?;
        writeln!(out, "Unexpected status: {}", stats.unexpected_status)?;
        writeln!(out, "Timeouts: {}", stats.timeouts)?;
        writeln!(out, "Transport errors: {}", stats.transport_errors)?;
        if self.contract_enabled {
            stats.contract.print(out)?;
        }
        writeln!(out, "Elapsed: {seconds:.3} s")?;
        writeln!(
            out,
            "Throughput: {:.2} complete responses/s",
            responses as f64 / seconds
        )?;
        writeln!(
            out,
            "Successful throughput: {:.2} responses/s",
            stats.succeeded as f64 / seconds
        )?;

        let statuses = stats
            .statuses
            .iter()
            .map(|(status, count)| format!("{status}={count}"))
            .collect::<Vec<_>>();
        writeln!(
            out,
            "HTTP statuses (complete responses): {}",
            if statuses.is_empty() {
                "none".into()
            } else {
                statuses.join(", ")
            }
        )?;
        writeln!(out, "Latency samples: {samples}")?;
        writeln!(out, "Latency: all attempts, through full body or failure")?;
        writeln!(out, "{}", stats.latency_us.line())?;
        writeln!(out, "Success latency: accepted responses only")?;
        writeln!(out, "{}", stats.success_latency_us.line())?;
        if samples < 100 {
            writeln!(
                out,
                "Note: fewer than 100 samples; tail percentiles are not stable."
            )?;
        }
        if samples > 1 {
            writeln!(
                out,
                "Note: closed-loop percentiles hide server stalls (coordinated omission); \
                 check max. For latency work, rerun with get, post or target and \
                 --rate PER_SEC --duration-secs N."
            )?;
        }
        Ok(())
    }
}
