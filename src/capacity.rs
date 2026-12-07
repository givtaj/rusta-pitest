//! A bounded search over fixed arrival rates and synchronized read bursts.
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};

use hdrhistogram::Histogram;
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{sync::Semaphore, task::JoinSet, time::Instant};

use crate::{
    cli::CapacityOptions,
    workload::{
        self, FixedRate, FixedRateRun, Signal, hist_json, load_plan_json, offers, runner_metadata,
        safe_id,
    },
    workload_http::{self, Actor, Outcome, PreparedRequest, RequestSpec},
};

const CONFIRMATIONS: u32 = 2;
const MAX_LEVELS: usize = 12;
const MAX_TRIAL_MS: u64 = 120_000;
const MAX_RATE: u32 = 1_000;
const MAX_IN_FLIGHT: usize = 128;
const MAX_TOTAL_MS: u64 = 1_200_000;
const MAX_TOTAL_OFFERS: u64 = 100_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    capacity_version: u32,
    operation: String,
    actor: Actor,
    request: RequestSpec,
    warmup: Warmup,
    sustained: Sustained,
    bursts: Bursts,
    max_in_flight: usize,
    timeout_ms: u64,
    max_start_lag_ms: u64,
    max_success_p95_ms: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Warmup {
    duration_ms: u64,
    rate_per_sec: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sustained {
    duration_ms: u64,
    rates_per_sec: Vec<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bursts {
    sizes: Vec<u32>,
}

impl Plan {
    fn validate(&self) -> Result<(), String> {
        if self.capacity_version != 1 {
            return Err("unsupported_capacity_version".into());
        }
        if !safe_id(&self.operation)
            || !matches!(self.request.method.as_str(), "GET" | "HEAD")
            || self.request.idempotency_key_env.is_some()
            || self
                .request
                .expect_status
                .is_some_and(|status| !(200..300).contains(&status))
        {
            return Err("capacity_requires_a_named_positive_read".into());
        }
        if !(1..=MAX_IN_FLIGHT).contains(&self.max_in_flight)
            || !(1..=10_000).contains(&self.timeout_ms)
            || !(1..=1_000).contains(&self.max_start_lag_ms)
            || !(1..=MAX_TRIAL_MS).contains(&self.warmup.duration_ms)
            || !(1..=MAX_TRIAL_MS).contains(&self.sustained.duration_ms)
            || !(1..=MAX_RATE).contains(&self.warmup.rate_per_sec)
            || self
                .max_success_p95_ms
                .is_some_and(|maximum| maximum <= 0.0)
        {
            return Err("capacity_limits_invalid".into());
        }
        if !valid_levels(&self.sustained.rates_per_sec, MAX_RATE)
            || !valid_levels(&self.bursts.sizes, self.max_in_flight as u32)
        {
            return Err("capacity_levels_must_increase_within_bounds".into());
        }

        let rates = &self.sustained.rates_per_sec;
        let bursts = &self.bursts.sizes;
        let rate_ceiling = *rates.last().expect("nonempty validated rates");
        let burst_ceiling = *bursts.last().expect("nonempty validated bursts");
        let repeats = u64::from(CONFIRMATIONS);
        let total_offers = offers(self.warmup.duration_ms, self.warmup.rate_per_sec)
            + rates
                .iter()
                .map(|rate| offers(self.sustained.duration_ms, *rate))
                .sum::<u64>()
            + repeats * offers(self.sustained.duration_ms, rate_ceiling)
            + bursts.iter().map(|size| u64::from(*size)).sum::<u64>()
            + repeats * u64::from(burst_ceiling);
        // Fixed-rate trials (warmup, sustained levels and their confirmations)
        // may also start offers up to the allowance late and drain for their
        // HTTP timeout plus a margin.
        let fixed_rate_trials = 1 + rates.len() as u64 + repeats;
        let total_ms = self.warmup.duration_ms
            + self.sustained.duration_ms * (rates.len() as u64 + repeats)
            + self.timeout_ms * (1 + rates.len() as u64 + bursts.len() as u64 + 2 * repeats)
            + (self.max_start_lag_ms + workload::FIXED_RATE_DRAIN_MARGIN_MS) * fixed_rate_trials;
        if total_offers > MAX_TOTAL_OFFERS || total_ms > MAX_TOTAL_MS {
            return Err("capacity_total_budget_exceeded".into());
        }
        Ok(())
    }
}

/// Keep the error name a burst gives for a failed task.
fn capacity_error(error: String) -> String {
    if error == "workload_task_failed" {
        "capacity_task_failed".into()
    } else {
        error
    }
}

fn valid_levels(levels: &[u32], limit: u32) -> bool {
    (1..=MAX_LEVELS).contains(&levels.len())
        && levels[0] > 0
        && levels[levels.len() - 1] <= limit
        && levels.windows(2).all(|pair| pair[0] < pair[1])
}

#[derive(Clone, Copy)]
enum Schedule {
    FixedRate { duration_ms: u64 },
    Burst,
}

struct Latency {
    histogram: Histogram<u64>,
    maximum_us: u64,
}

impl Latency {
    fn new() -> Self {
        Self {
            histogram: Histogram::new(3).expect("valid precision"),
            maximum_us: 0,
        }
    }

    fn record(&mut self, elapsed: Duration) {
        let us = elapsed.as_micros() as u64;
        self.histogram.record(us).expect("auto-resizing histogram");
        self.maximum_us = self.maximum_us.max(us);
    }

    fn json(&self) -> Value {
        hist_json(&self.histogram, self.maximum_us)
    }
}

#[derive(Default)]
struct Activity {
    current: AtomicUsize,
    peak: AtomicUsize,
}

struct InFlight<'a>(&'a Activity);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.current.fetch_sub(1, Relaxed);
    }
}

struct Attempt {
    outcome: Outcome,
    started: Instant,
    finished: Instant,
}

struct Trial {
    level: u32,
    offered: u64,
    completed: u64,
    cancelled: u64,
    successful: u64,
    unsent: u64,
    no_status: u64,
    statuses: BTreeMap<u16, u64>,
    reasons: BTreeMap<String, u64>,
    all_latency: Latency,
    success_latency: Latency,
    peak: usize,
    elapsed: Duration,
    interrupted: bool,
    latency_gate_passed: Option<bool>,
}

impl Trial {
    fn new(level: u32, offered: u64) -> Self {
        Self {
            level,
            offered,
            completed: 0,
            cancelled: 0,
            successful: 0,
            unsent: 0,
            no_status: 0,
            statuses: BTreeMap::new(),
            reasons: BTreeMap::new(),
            all_latency: Latency::new(),
            success_latency: Latency::new(),
            peak: 0,
            elapsed: Duration::ZERO,
            interrupted: false,
            latency_gate_passed: None,
        }
    }

    fn from_fixed_rate(level: u32, mut run: FixedRateRun) -> Self {
        // Keep capacity's name for offers that an interrupt left unsent.
        if run.interrupted
            && let Some(count) = run.reasons.remove("run_cancelled")
        {
            *run.reasons.entry("run_interrupted".into()).or_default() += count;
        }
        Self {
            level,
            offered: run.offered,
            completed: run.completed,
            cancelled: run.cancelled,
            successful: run.passed,
            unsent: run.unsent,
            no_status: run.no_status,
            statuses: run.by_status,
            reasons: run.reasons,
            all_latency: Latency {
                histogram: run.latency,
                maximum_us: run.latency_max_us,
            },
            success_latency: Latency {
                histogram: run.success_latency,
                maximum_us: run.success_max_us,
            },
            peak: run.peak_in_flight,
            elapsed: run.elapsed,
            interrupted: run.interrupted,
            latency_gate_passed: None,
        }
    }

    fn unsent(&mut self, count: u64, reason: &str) {
        if count > 0 {
            self.unsent += count;
            *self.reasons.entry(reason.into()).or_default() += count;
        }
    }

    fn record(&mut self, outcome: Outcome, elapsed: Duration) {
        self.completed += 1;
        self.all_latency.record(elapsed);
        if let Some(code) = outcome.status {
            *self.statuses.entry(code).or_default() += 1;
        } else {
            self.no_status += 1;
        }
        if outcome.passed {
            self.successful += 1;
            self.success_latency.record(elapsed);
        } else {
            *self.reasons.entry(outcome.reason.into()).or_default() += 1;
        }
    }

    fn passed(&self) -> bool {
        !self.interrupted
            && self.successful == self.offered
            && self.latency_gate_passed.unwrap_or(true)
    }

    fn json(&self, phase: &'static str, confirmation: Option<u32>, ceiling: u32) -> Value {
        json!({
            "level": self.level, "configured_ceiling": ceiling, "attempt": phase,
            "confirmation": confirmation, "measured": phase != "warmup",
            "passed": self.passed(), "interrupted": self.interrupted,
            "success_p95_gate_passed": self.latency_gate_passed,
            "elapsed_secs": self.elapsed.as_secs_f64(), "peak_client_in_flight": self.peak,
            "counts": {
                "offered": self.offered, "started": self.completed + self.cancelled,
                "completed": self.completed, "cancelled": self.cancelled,
                "passed": self.successful, "failed": self.completed - self.successful,
                "unsent": self.unsent, "reasons": self.reasons,
                "by_status": self.statuses, "no_status": self.no_status,
            },
            "successful_requests_per_sec": self.successful as f64 / self.elapsed.as_secs_f64().max(f64::EPSILON),
            "successful_request_latency": self.success_latency.json(),
            "all_attempt_latency": self.all_latency.json(),
        })
    }
}

struct Runner<'a> {
    plan: &'a Plan,
    client: Client,
    request: Arc<PreparedRequest>,
    interrupt: Signal,
    interrupted: bool,
}

impl Runner<'_> {
    async fn trial(
        &mut self,
        schedule: Schedule,
        level: u32,
        measured: bool,
    ) -> Result<Trial, String> {
        let mut trial = match schedule {
            Schedule::FixedRate { duration_ms } => self.fixed_rate(duration_ms, level).await?,
            Schedule::Burst => self.burst(level).await?,
        };
        if measured {
            trial.latency_gate_passed = self.plan.max_success_p95_ms.map(|maximum| {
                !trial.success_latency.histogram.is_empty()
                    && trial.success_latency.histogram.value_at_quantile(0.95) as f64 / 1000.0
                        <= maximum
            });
        }
        Ok(trial)
    }

    /// Fixed arrivals run on the workload engine, the one open-loop scheduler.
    async fn fixed_rate(&mut self, duration_ms: u64, level: u32) -> Result<Trial, String> {
        let run = workload::fixed_rate(
            FixedRate {
                operation: &self.plan.operation,
                request: &self.plan.request,
                prepared: &self.request,
                duration_ms,
                rate: level,
                max_in_flight: self.plan.max_in_flight,
                timeout_ms: self.plan.timeout_ms,
                max_start_lag_ms: self.plan.max_start_lag_ms,
            },
            &self.client,
            &mut self.interrupt,
        )
        .await
        .map_err(capacity_error)?;
        if run.signal_failed {
            return Err("capacity_interrupt_handler_unavailable".into());
        }
        self.interrupted |= run.interrupted;
        Ok(Trial::from_fixed_rate(level, run))
    }

    /// A burst releases every request from one start gate at once.
    async fn burst(&mut self, level: u32) -> Result<Trial, String> {
        let origin = Instant::now();
        let mut tasks = JoinSet::new();
        let activity = Arc::new(Activity::default());
        let gate = Arc::new(Semaphore::new(0));
        for _ in 0..level {
            let client = self.client.clone();
            let request = self.request.clone();
            let activity = activity.clone();
            let gate = gate.clone();
            tasks.spawn(async move {
                gate.acquire()
                    .await
                    .expect("start gate remains open")
                    .forget();
                let started = Instant::now();
                let current = activity.current.fetch_add(1, Relaxed) + 1;
                let _in_flight = InFlight(&activity);
                activity.peak.fetch_max(current, Relaxed);
                let outcome = workload_http::execute(&client, &request).await;
                Attempt {
                    outcome,
                    started,
                    finished: Instant::now(),
                }
            });
        }
        let mut trial = Trial::new(level, u64::from(level));
        tokio::select! {
            biased;
            result = &mut self.interrupt => {
                result.map_err(|_| "capacity_interrupt_handler_unavailable")?;
                self.interrupted = true;
                tasks.shutdown().await;
                trial.interrupted = true;
                trial.unsent(trial.offered, "run_interrupted");
                return Ok(trial);
            }
            // All requests have been admitted before the shared gate opens.
            _ = std::future::ready(()) => gate.add_permits(level as usize),
        }
        let mut last_finished = origin;
        while !tasks.is_empty() {
            tokio::select! {
                biased;
                result = &mut self.interrupt, if !self.interrupted => {
                    result.map_err(|_| "capacity_interrupt_handler_unavailable")?;
                    self.interrupted = true;
                }
                result = tasks.join_next() => {
                    let attempt = result.expect("pending task").map_err(|_| "capacity_task_failed")?;
                    last_finished = last_finished.max(attempt.finished);
                    trial.record(attempt.outcome, attempt.finished - attempt.started);
                }
            }
        }
        trial.interrupted = self.interrupted;
        trial.elapsed = last_finished - origin;
        trial.peak = activity.peak.load(Relaxed);
        Ok(trial)
    }

    async fn sweep(&mut self, schedule: Schedule, levels: &[u32]) -> Result<Sweep, String> {
        let ceiling = *levels.last().expect("validated levels");
        let mut sweep = Sweep {
            ceiling,
            first_failure: None,
            last_pass: None,
            repeated: None,
            peak: 0,
            trials: Vec::new(),
        };
        for &level in levels {
            if self.interrupted {
                break;
            }
            let trial = self.trial(schedule, level, true).await?;
            sweep.record(&trial, "search", None);
            if trial.interrupted {
                break;
            }
            if !trial.passed() {
                sweep.first_failure = Some(level);
                break;
            }
            sweep.last_pass = Some(level);
        }
        if let Some(level) = sweep.last_pass {
            let mut confirmed = true;
            for number in 1..=CONFIRMATIONS {
                if self.interrupted {
                    confirmed = false;
                    break;
                }
                let trial = self.trial(schedule, level, true).await?;
                confirmed &= trial.passed();
                sweep.record(&trial, "confirmation", Some(number));
            }
            sweep.repeated = confirmed.then_some(level);
        }
        Ok(sweep)
    }
}

struct Sweep {
    ceiling: u32,
    first_failure: Option<u32>,
    last_pass: Option<u32>,
    repeated: Option<u32>,
    peak: usize,
    trials: Vec<Value>,
}

impl Sweep {
    fn record(&mut self, trial: &Trial, phase: &'static str, number: Option<u32>) {
        self.peak = self.peak.max(trial.peak);
        self.trials.push(trial.json(phase, number, self.ceiling));
    }

    fn json(&self) -> Value {
        json!({
            "configured_ceiling": self.ceiling, "first_failure": self.first_failure,
            "last_passing_search_level": self.last_pass,
            "highest_repeatedly_passing_level": self.repeated,
            "peak_client_in_flight": self.peak, "trials": self.trials,
        })
    }
}

pub async fn run(options: CapacityOptions) -> Result<Value, String> {
    let plan: Plan = serde_json::from_value(load_plan_json(&options.plan)?)
        .map_err(|_| "invalid_capacity_structure")?;
    plan.validate()?;
    if options
        .operation
        .as_ref()
        .is_some_and(|id| id != &plan.operation)
    {
        return Err("capacity_operation_selection_invalid".into());
    }
    let ready = options.base_url.is_some() && options.operation.is_some();
    if options.execute && !ready {
        return Err("execution_requires_explicit_base_url_and_operation".into());
    }
    let placeholder = Url::parse("http://preview.invalid/").expect("static URL");
    let request = workload_http::prepare(
        options.base_url.as_ref().unwrap_or(&placeholder),
        &plan.actor.bind(options.execute)?,
        &plan.request,
        Path::new("."),
        false,
    )?;

    let mut report = json!({
        "schema_version": 1, "kind": "workload_capacity", "capacity_version": 1,
        "runner": runner_metadata(), "mode": if options.execute { "execute" } else { "preview" },
        "executed": options.execute, "passed": null, "ready": ready, "operation": plan.operation,
        "measurement": {
            "warmup": {"duration_ms": plan.warmup.duration_ms, "rate_per_sec": plan.warmup.rate_per_sec, "measured": false},
            "sustained": {"duration_ms": plan.sustained.duration_ms, "rates_per_sec": plan.sustained.rates_per_sec},
            "bursts": {"sizes": plan.bursts.sizes}, "confirmations": CONFIRMATIONS,
            "max_in_flight": plan.max_in_flight, "timeout_ms": plan.timeout_ms,
            "max_start_lag_ms": plan.max_start_lag_ms, "max_success_p95_ms": plan.max_success_p95_ms,
            "success_criteria": "all_offers_pass_and_optional_success_p95",
            "latency_scope": "request_start_through_full_response_and_assertions_or_failure",
            "successful_rate_denominator": "elapsed_including_drain",
            "peak_scope": "client_requests_from_start_until_terminal_outcome",
        },
    });
    if !options.execute {
        return Ok(report);
    }
    let mut runner = Runner {
        plan: &plan,
        client: workload_http::client(plan.timeout_ms)?,
        request: Arc::new(request),
        interrupt: Box::pin(tokio::signal::ctrl_c()),
        interrupted: false,
    };
    let warmup = runner
        .trial(
            Schedule::FixedRate {
                duration_ms: plan.warmup.duration_ms,
            },
            plan.warmup.rate_per_sec,
            false,
        )
        .await?;
    let sustained = runner
        .sweep(
            Schedule::FixedRate {
                duration_ms: plan.sustained.duration_ms,
            },
            &plan.sustained.rates_per_sec,
        )
        .await?;
    let bursts = runner.sweep(Schedule::Burst, &plan.bursts.sizes).await?;
    report["warmup"] = warmup.json("warmup", None, plan.warmup.rate_per_sec);
    report["sustained"] = sustained.json();
    report["bursts"] = bursts.json();
    report["interrupted"] = json!(runner.interrupted);
    report["peak_client_in_flight"] = json!(sustained.peak.max(bursts.peak));
    report["passed"] =
        json!(!runner.interrupted && sustained.repeated.is_some() && bursts.repeated.is_some());
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(interrupted: bool) -> FixedRateRun {
        FixedRateRun {
            offered: 10,
            completed: 5,
            passed: 4,
            cancelled: 1,
            unsent: 4,
            reasons: BTreeMap::from([
                ("run_cancelled".into(), 3),
                ("scheduler_late".into(), 1),
                ("timeout".into(), 1),
                ("drain_timeout".into(), 1),
            ]),
            by_status: BTreeMap::from([(200, 4)]),
            no_status: 1,
            latency: Histogram::new(3).unwrap(),
            latency_max_us: 0,
            success_latency: Histogram::new(3).unwrap(),
            success_max_us: 0,
            peak_in_flight: 2,
            elapsed: Duration::from_secs(1),
            interrupted,
            signal_failed: false,
        }
    }

    #[test]
    fn fixed_rate_runs_keep_capacity_reason_names_and_count_cancelled_as_started() {
        for interrupted in [true, false] {
            let trial = Trial::from_fixed_rate(10, run(interrupted));
            assert!(!trial.passed());
            let report = trial.json("search", None, 10);
            let counts = &report["counts"];
            assert_eq!(counts["started"], 6);
            assert_eq!(counts["cancelled"], 1);
            assert_eq!(counts["failed"], 1);
            // Only an interrupted trial renames the engine's run_cancelled.
            let cancelled = if interrupted {
                "run_interrupted"
            } else {
                "run_cancelled"
            };
            assert_eq!(
                counts["reasons"],
                json!({"drain_timeout": 1, cancelled: 3, "scheduler_late": 1, "timeout": 1})
            );
        }
    }

    #[test]
    fn the_budget_counts_each_fixed_rate_trials_allowance_and_drain_margin() {
        // Warmup, 12 sustained levels and 2 confirmations are 15 fixed-rate
        // trials, each adding its allowance and the 1 s drain margin to
        // 1,000 + 14 x sustained + 18 x 100 ms.
        let plan = |sustained_ms: u64, allowance_ms: u64| -> Plan {
            serde_json::from_value(json!({
                "capacity_version": 1, "operation": "read", "actor": {},
                "request": {"method": "GET", "path": "/ready"},
                "warmup": {"duration_ms": 1000, "rate_per_sec": 1},
                "sustained": {"duration_ms": sustained_ms, "rates_per_sec": (1..=12).collect::<Vec<u32>>()},
                "bursts": {"sizes": [1]},
                "max_in_flight": 1, "timeout_ms": 100, "max_start_lag_ms": allowance_ms,
            }))
            .unwrap()
        };
        for (sustained_ms, allowance_ms, accepted) in [
            // 1,193,815 ms.
            (84_000, 1, true),
            // 1,207,815 ms; 1,192,800 without the allowance and margin.
            (85_000, 1, false),
            // 1,186,815 ms.
            (83_500, 1, true),
            // 1,201,800 ms; 1,186,800 without the allowance, and 1,199,800
            // if only 14 trials were counted.
            (83_500, 1_000, false),
        ] {
            assert_eq!(
                plan(sustained_ms, allowance_ms).validate().err(),
                (!accepted).then(|| "capacity_total_budget_exceeded".to_owned()),
                "{sustained_ms} ms trials with a {allowance_ms} ms allowance"
            );
        }
    }

    #[test]
    fn a_failed_engine_task_keeps_the_capacity_error_name() {
        assert_eq!(
            capacity_error("workload_task_failed".into()),
            "capacity_task_failed"
        );
        assert_eq!(
            capacity_error("capacity_interrupt_handler_unavailable".into()),
            "capacity_interrupt_handler_unavailable"
        );
    }
}
