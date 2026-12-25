//! Reviewed, bounded open-loop workloads. Existing benchmark/suite semantics stay separate.
mod checks;
mod rates;
use checks::ReportChecks;
pub(crate) use rates::Rate;
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    fs::File,
    future::Future,
    io::Read,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use hdrhistogram::Histogram;
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{task::JoinSet, time::Instant};

use crate::workload_http::{self, Actor, Outcome, PreparedRequest, RequestSpec};

const MAX_PLAN_BYTES: u64 = 1024 * 1024;
const MAX_OFFERS: u64 = 1_000_000;
const MAX_SERIES: usize = 512;
const MAX_PREPARED_PAIRS: usize = 512;
/// The highest accepted arrival rate per group. Real-time tests check it: a
/// unit test runs the scheduler alone at this rate with the HTTP call replaced
/// by a stub, and tests/calibration.rs sends real requests at this rate to a
/// loopback server through `workload run` and `--rate`, requiring 99.9% of
/// offers to start within its start-lag bounds. That file also fails if this
/// value rises above the rate it tests. It is not a claim about any target.
pub(crate) const MAX_RATE: u32 = 2_000;
/// A fixed-rate trial's drain bound is its HTTP timeout plus this margin, so
/// every admitted request ends under its own timeout first.
pub(crate) const FIXED_RATE_DRAIN_MARGIN_MS: u64 = 1_000;
/// An offer started this far behind schedule means the generator itself
/// paused. Healthy start lag on a loopback target was 1.5–2 ms at p95 and
/// 2–8 ms at p99, so 5 ms rarely trips on an ordinary timer tick.
const CATCH_UP_LAG: Duration = Duration::from_millis(5);

pub struct Options {
    pub plan: PathBuf,
    pub execute: bool,
    pub base_url: Option<Url>,
    pub operations: Vec<String>,
    pub report_checks: Vec<String>,
    pub require_checks: bool,
    pub allow_writes: bool,
    /// Names the run in its report and the command's final summary line.
    pub run_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    workload_version: u32,
    actors: BTreeMap<String, Actor>,
    requests: BTreeMap<String, RequestSpec>,
    groups: BTreeMap<String, Group>,
    phases: Vec<Phase>,
    #[serde(default)]
    setup: Vec<SetupStep>,
    #[serde(default = "default_capacity")]
    max_in_flight: usize,
    #[serde(default = "default_timeout")]
    timeout_ms: u64,
    #[serde(default = "default_lag")]
    max_start_lag_ms: u64,
    #[serde(default = "default_timeout")]
    drain_timeout_ms: u64,
    #[serde(default)]
    thresholds: Vec<Threshold>,
    #[serde(default)]
    evidence: EvidenceOptions,
}

fn default_capacity() -> usize {
    16
}
fn default_timeout() -> u64 {
    5000
}
fn default_lag() -> u64 {
    20
}
fn default_records() -> usize {
    10_000
}
fn default_bytes() -> usize {
    2 * 1024 * 1024
}
fn default_samples() -> u64 {
    1
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    actors: Vec<String>,
    max_in_flight: usize,
    #[serde(default)]
    requests: Vec<String>,
    #[serde(default)]
    sequence: Vec<Step>,
    /// Set only by `workload capacity`, never by a plan file: its actors are
    /// copies of one credential, so any free one may take an arrival.
    #[serde(skip)]
    interchangeable_actors: bool,
}

impl Group {
    fn operations(&self) -> impl Iterator<Item = &String> {
        self.requests
            .iter()
            .chain(self.sequence.iter().map(|step| &step.request))
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    request: String,
    replay_of: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupStep {
    actor: String,
    request: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Phase {
    name: String,
    duration_ms: u64,
    rates: BTreeMap<String, Rate>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Threshold {
    metric: String,
    maximum: f64,
    #[serde(default = "default_samples")]
    min_samples: u64,
    request: Option<String>,
    group: Option<String>,
    phase: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvidenceOptions {
    #[serde(default = "default_records")]
    max_records: usize,
    #[serde(default = "default_bytes")]
    max_bytes: usize,
}

impl Default for EvidenceOptions {
    fn default() -> Self {
        Self {
            max_records: default_records(),
            max_bytes: default_bytes(),
        }
    }
}

#[derive(Clone, Default)]
struct Counts {
    offered: u64,
    started: u64,
    completed: u64,
    passed: u64,
    failed: u64,
    cancelled: u64,
    unsent: u64,
    complete_http_responses: u64,
    reasons: BTreeMap<String, u64>,
    /// Status detail for `workload capacity`; workload reports omit it.
    by_status: BTreeMap<u16, u64>,
    no_status: u64,
}

impl Counts {
    fn merge(&mut self, other: &Self) {
        self.offered += other.offered;
        self.started += other.started;
        self.completed += other.completed;
        self.passed += other.passed;
        self.failed += other.failed;
        self.cancelled += other.cancelled;
        self.unsent += other.unsent;
        self.complete_http_responses += other.complete_http_responses;
        for (key, count) in &other.reasons {
            *self.reasons.entry(key.clone()).or_default() += count;
        }
        for (status, count) in &other.by_status {
            *self.by_status.entry(*status).or_default() += count;
        }
        self.no_status += other.no_status;
    }

    fn json(&self) -> Value {
        json!({
            "offered":self.offered,"started":self.started,"completed":self.completed,
            "passed":self.passed,"failed":self.failed,"cancelled":self.cancelled,
            "unsent":self.unsent,"in_flight":self.started-self.completed-self.cancelled,
            "complete_http_responses":self.complete_http_responses,"reasons":self.reasons,
        })
    }
}

struct Metrics {
    counts: Counts,
    latency: Histogram<u64>,
    /// Passing attempts only, for `workload capacity`; workload reports omit it.
    success_latency: Histogram<u64>,
    lag: Histogram<u64>,
    scheduled_latency: Histogram<u64>,
    latency_max_us: u64,
    success_max_us: u64,
    lag_max_us: u64,
    scheduled_max_us: u64,
}

impl Metrics {
    fn new() -> Self {
        Self {
            counts: Counts::default(),
            latency: Histogram::new(3).expect("valid precision"),
            success_latency: Histogram::new(3).expect("valid precision"),
            lag: Histogram::new(3).expect("valid precision"),
            scheduled_latency: Histogram::new(3).expect("valid precision"),
            latency_max_us: 0,
            success_max_us: 0,
            lag_max_us: 0,
            scheduled_max_us: 0,
        }
    }
    fn merge(&mut self, other: &Self) {
        self.counts.merge(&other.counts);
        self.latency
            .add(&other.latency)
            .expect("matching histograms");
        self.success_latency
            .add(&other.success_latency)
            .expect("matching histograms");
        self.lag.add(&other.lag).expect("matching histograms");
        self.scheduled_latency
            .add(&other.scheduled_latency)
            .expect("matching histograms");
        self.latency_max_us = self.latency_max_us.max(other.latency_max_us);
        self.success_max_us = self.success_max_us.max(other.success_max_us);
        self.lag_max_us = self.lag_max_us.max(other.lag_max_us);
        self.scheduled_max_us = self.scheduled_max_us.max(other.scheduled_max_us);
    }
    fn json(&self) -> Value {
        json!({"counts":self.counts.json(),"latency":hist_json(&self.latency,self.latency_max_us),
            "start_lag":hist_json(&self.lag,self.lag_max_us),"scheduled_to_terminal":hist_json(&self.scheduled_latency,self.scheduled_max_us)})
    }
}

pub(crate) fn hist_json(hist: &Histogram<u64>, maximum_us: u64) -> Value {
    if hist.is_empty() {
        return json!({"samples":0,"p50_ms":null,"p95_ms":null,"p99_ms":null,"max_ms":null});
    }
    json!({"samples":hist.len(),"p50_ms":hist.value_at_quantile(0.5) as f64/1000.0,
        "p95_ms":hist.value_at_quantile(0.95) as f64/1000.0,
        "p99_ms":hist.value_at_quantile(0.99) as f64/1000.0,"max_ms":maximum_us as f64/1000.0})
}

type SeriesKey = (String, String, String); // request, group, phase
type Prepared = BTreeMap<(String, String), Arc<PreparedRequest>>;

struct Capture {
    records: Vec<Value>,
    bytes: usize,
    dropped: u64,
    max_records: usize,
    max_bytes: usize,
    exhausted: bool,
}

impl Capture {
    fn new(options: &EvidenceOptions) -> Self {
        Self {
            records: Vec::new(),
            bytes: 0,
            dropped: 0,
            max_records: options.max_records,
            max_bytes: options.max_bytes,
            exhausted: false,
        }
    }
    fn can_record(&self) -> bool {
        !self.exhausted && self.records.len() < self.max_records && self.bytes < self.max_bytes
    }
    fn record(&mut self, value: Value) {
        if !self.can_record() {
            self.dropped += 1;
            return;
        }
        let bytes = serde_json::to_vec(&value).expect("JSON record").len() + 1;
        if self.records.len() >= self.max_records
            || self.bytes.saturating_add(bytes) > self.max_bytes
        {
            self.dropped += 1;
            self.exhausted = true;
        } else {
            self.bytes += bytes;
            self.records.push(value);
        }
    }
    fn json(self, interrupted: bool) -> Value {
        json!({"enabled":self.max_records>0&&self.max_bytes>0,"complete":!interrupted&&self.dropped==0,
            "captured_records":self.records.len(),"dropped_records":self.dropped,
            "encoded_records_bytes":self.bytes,"byte_scope":"compact_records_plus_one_delimiter_each_excluding_report_envelope","max_records":self.max_records,"max_bytes":self.max_bytes,
            "retention":"prefix_until_first_limit","records":self.records})
    }
}

struct Cursor {
    group: String,
    phase: String,
    phase_start_ns: u64,
    rate: Rate,
    next: u64,
    total: u64,
}

impl Cursor {
    fn offset_ns(&self) -> u64 {
        self.phase_start_ns + self.rate.offset_ns(self.next)
    }
}

struct Active {
    actor: String,
    group: String,
    phase: String,
    scheduled: Instant,
    /// The first request must start by this instant: `scheduled` plus the
    /// start-lag allowance, the only rule that skips an offer for lateness.
    start_by: Instant,
    actual_started: Arc<Mutex<Option<Instant>>>,
    steps: Vec<Step>,
    step: usize,
    sequence: Option<String>,
    request_id: String,
    /// When the first step started and the latest step ended, which together
    /// time a whole sequence.
    first_started: Option<Instant>,
    last_finished: Option<Instant>,
}

enum TaskResult {
    Completed {
        id: u64,
        outcome: Outcome,
        started: Instant,
        finished: Instant,
    },
    StartLagExpired {
        id: u64,
    },
}

impl TaskResult {
    fn record(
        self,
        active: &mut BTreeMap<u64, Active>,
        recorder: &mut Recorder,
        sequences: &mut Counts,
    ) -> (Active, Option<Outcome>) {
        match self {
            Self::Completed {
                id,
                outcome,
                started,
                finished,
            } => {
                let mut request = active.remove(&id).expect("tracked request");
                recorder.finish(&request, &outcome, started, finished);
                request.first_started.get_or_insert(started);
                request.last_finished = Some(finished);
                (request, Some(outcome))
            }
            Self::StartLagExpired { id } => {
                let request = active.remove(&id).expect("tracked request");
                // Dispatch reserved a slot, but the executor was never called.
                recorder
                    .series(&request.steps[0].request, &request.group, &request.phase)
                    .counts
                    .started -= 1;
                recorder.unsent(&request, 0, "scheduler_late");
                if request.sequence.is_some() {
                    sequences.started -= 1;
                    sequences.unsent += 1;
                }
                (request, None)
            }
        }
    }
}

/// Requests from their first poll until their terminal outcome.
#[derive(Default)]
struct Gauge {
    current: AtomicUsize,
    peak: AtomicUsize,
}

struct Running(Arc<Gauge>);

impl Running {
    fn new(gauge: Arc<Gauge>) -> Self {
        let current = gauge.current.fetch_add(1, Relaxed) + 1;
        gauge.peak.fetch_max(current, Relaxed);
        Self(gauge)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.current.fetch_sub(1, Relaxed);
    }
}

/// Whole-sequence durations for one group and phase.
struct SequenceTimes {
    latency: Histogram<u64>,
    max_us: u64,
}

impl SequenceTimes {
    fn new() -> Self {
        Self {
            latency: Histogram::new(3).expect("valid precision"),
            max_us: 0,
        }
    }
}

struct Recorder {
    origin: Instant,
    checks: ReportChecks,
    metrics: BTreeMap<SeriesKey, Metrics>,
    /// Completed sequences by (group, phase), from first step start to last step end.
    sequences: BTreeMap<(String, String), SequenceTimes>,
    capture: Capture,
    next_request: u64,
    in_flight: Arc<Gauge>,
}

impl Recorder {
    fn new(origin: Instant, checks: ReportChecks, evidence: &EvidenceOptions) -> Self {
        Self {
            origin,
            checks,
            metrics: BTreeMap::new(),
            sequences: BTreeMap::new(),
            capture: Capture::new(evidence),
            next_request: 0,
            in_flight: Arc::default(),
        }
    }

    /// Time a sequence that reached a terminal outcome: passed through its
    /// last step, or failed at one. Failures count, as in per-request latency.
    fn sequence_completed(&mut self, active: &Active) {
        let (Some(started), Some(finished)) = (active.first_started, active.last_finished) else {
            return;
        };
        let duration = micros(finished.saturating_duration_since(started));
        let times = self
            .sequences
            .entry((active.group.clone(), active.phase.clone()))
            .or_insert_with(SequenceTimes::new);
        times.latency.record(duration).expect("bounded duration");
        times.max_us = times.max_us.max(duration);
    }

    fn series(&mut self, request: &str, group: &str, phase: &str) -> &mut Metrics {
        self.metrics
            .entry((request.into(), group.into(), phase.into()))
            .or_insert_with(Metrics::new)
    }

    fn start(&mut self, active: &mut Active) {
        self.next_request += 1;
        active.request_id = format!("request-{}", self.next_request);
        self.series(
            &active.steps[active.step].request,
            &active.group,
            &active.phase,
        )
        .counts
        .started += 1;
    }

    fn unsent(&mut self, active: &Active, first_step: usize, reason: &str) {
        for step in first_step..active.steps.len() {
            let request = &active.steps[step].request;
            let counts = &mut self.series(request, &active.group, &active.phase).counts;
            counts.unsent += 1;
            *counts.reasons.entry(reason.into()).or_default() += 1;
            self.checks.record(&active.actor, request, reason);
            self.unsent_event(active, step, reason);
        }
    }

    fn unsent_event(&mut self, active: &Active, step: usize, reason: &str) {
        self.next_request += 1;
        if !self.capture.can_record() {
            self.capture.dropped += 1;
            return;
        }
        self.capture.record(json!({"request_id":format!("request-{}",self.next_request),
                "operation":active.steps[step].request,"actor":active.actor,"group":active.group,"phase":active.phase,
                "sequence_id":active.sequence,"step":step,"replay_of":active.steps[step].replay_of,
                "scheduled_ms":offset_ms(active.scheduled,self.origin),"started_ms":null,
                "completed_ms":null,"outcome":"unsent","reason":reason}));
    }

    /// Account future arrivals without building one object per planned request.
    /// Return the number of event objects constructed, for bounded-work tests.
    /// Selected checks don't count them: only a stopped run has arrivals left,
    /// and it fails whatever its checks say.
    fn bulk_unsent(&mut self, plan: &Plan, cursor: &mut Cursor, reason: &str) -> u64 {
        let group = &plan.groups[&cursor.group];
        let remaining = cursor.total - cursor.next;
        if remaining == 0 {
            return 0;
        }
        let request_count = remaining * group.sequence.len().max(1) as u64;
        if group.sequence.is_empty() {
            let length = group.requests.len() as u64;
            for (index, request) in group.requests.iter().enumerate() {
                let count = cycle_count(cursor.total, length, index as u64)
                    - cycle_count(cursor.next, length, index as u64);
                let counts = &mut self.series(request, &cursor.group, &cursor.phase).counts;
                counts.unsent += count;
                *counts.reasons.entry(reason.into()).or_default() += count;
            }
        } else {
            for step in &group.sequence {
                let counts = &mut self
                    .series(&step.request, &cursor.group, &cursor.phase)
                    .counts;
                counts.unsent += remaining;
                *counts.reasons.entry(reason.into()).or_default() += remaining;
            }
        }
        let mut materialized = 0u64;
        while cursor.next < cursor.total && self.capture.can_record() {
            let request = arrival(plan, cursor, self.origin);
            for step in 0..request.steps.len() {
                if !self.capture.can_record() {
                    break;
                }
                self.unsent_event(&request, step, reason);
                materialized += 1;
            }
            cursor.next += 1;
        }
        let omitted = request_count - materialized;
        self.next_request += omitted;
        self.capture.dropped += omitted;
        cursor.next = cursor.total;
        materialized
    }

    fn finish(&mut self, active: &Active, outcome: &Outcome, started: Instant, finished: Instant) {
        self.checks.record(
            &active.actor,
            &active.steps[active.step].request,
            outcome.reason,
        );
        let metrics = self.series(
            &active.steps[active.step].request,
            &active.group,
            &active.phase,
        );
        metrics.counts.completed += 1;
        let latency = micros(finished.saturating_duration_since(started));
        if outcome.passed {
            metrics.counts.passed += 1;
            metrics
                .success_latency
                .record(latency)
                .expect("bounded duration");
            metrics.success_max_us = metrics.success_max_us.max(latency);
        } else {
            metrics.counts.failed += 1;
        }
        match outcome.status {
            Some(status) => *metrics.counts.by_status.entry(status).or_default() += 1,
            None => metrics.counts.no_status += 1,
        }
        if outcome.response_complete {
            metrics.counts.complete_http_responses += 1;
        }
        *metrics
            .counts
            .reasons
            .entry(outcome.reason.into())
            .or_default() += 1;
        metrics
            .latency
            .record(micros(finished.saturating_duration_since(started)))
            .expect("bounded duration");
        metrics
            .lag
            .record(micros(started.saturating_duration_since(active.scheduled)))
            .expect("bounded duration");
        metrics
            .scheduled_latency
            .record(micros(finished.saturating_duration_since(active.scheduled)))
            .expect("bounded duration");
        metrics.latency_max_us = metrics
            .latency_max_us
            .max(micros(finished.saturating_duration_since(started)));
        metrics.lag_max_us = metrics
            .lag_max_us
            .max(micros(started.saturating_duration_since(active.scheduled)));
        metrics.scheduled_max_us = metrics
            .scheduled_max_us
            .max(micros(finished.saturating_duration_since(active.scheduled)));
        self.capture.record(json!({"request_id":active.request_id,"operation":active.steps[active.step].request,
            "actor":active.actor,"group":active.group,"phase":active.phase,"sequence_id":active.sequence,
            "step":active.step,"replay_of":active.steps[active.step].replay_of,
            "scheduled_ms":offset_ms(active.scheduled,self.origin),"started_ms":offset_ms(started,self.origin),
            "completed_ms":offset_ms(finished,self.origin),"outcome":if outcome.passed {"passed"} else {"failed"},
            "status":outcome.status,"reason":outcome.reason}));
    }

    fn cancel(&mut self, active: &Active) -> bool {
        let actual_started = *active.actual_started.lock().expect("start timestamp lock");
        let metrics = self.series(
            &active.steps[active.step].request,
            &active.group,
            &active.phase,
        );
        if actual_started.is_none() {
            // Dispatch is provisional until the HTTP task actually starts polling.
            metrics.counts.started -= 1;
            self.unsent(active, active.step, "run_cancelled");
            return false;
        }
        metrics.counts.cancelled += 1;
        *metrics
            .counts
            .reasons
            .entry("drain_timeout".into())
            .or_default() += 1;
        self.capture.record(json!({"request_id":active.request_id,"operation":active.steps[active.step].request,
            "actor":active.actor,"group":active.group,"phase":active.phase,"sequence_id":active.sequence,
            "step":active.step,"replay_of":active.steps[active.step].replay_of,
            "scheduled_ms":offset_ms(active.scheduled,self.origin),"started_ms":actual_started.map(|at|offset_ms(at,self.origin)),
            "completed_ms":offset_ms(Instant::now(),self.origin),"outcome":"cancelled","reason":"drain_timeout"}));
        true
    }
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros())
        .unwrap_or(u64::MAX)
        .max(1)
}
fn offset_ms(at: Instant, origin: Instant) -> f64 {
    at.saturating_duration_since(origin).as_secs_f64() * 1000.0
}

pub(crate) fn safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(crate) fn offers(duration_ms: u64, rate: u32) -> u64 {
    Rate::per_sec(rate).offers(duration_ms)
}

fn cycle_count(end: u64, length: u64, index: u64) -> u64 {
    if end <= index {
        0
    } else {
        (end - 1 - index) / length + 1
    }
}

pub(crate) fn load_plan_json(path: &std::path::Path) -> Result<Value, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| "cannot_open_workload")?
        .take(MAX_PLAN_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot_read_workload")?;
    crate::strict_json::parse_json_with_limit(&bytes, MAX_PLAN_BYTES as usize)
}

fn load(path: &std::path::Path) -> Result<Plan, String> {
    crate::plan_error::deserialize(load_plan_json(path)?, "invalid_workload_structure")
}

/// Threshold metrics a plan may name.
const THRESHOLD_METRICS: [&str; 6] = [
    "p95_ms",
    "max_ms",
    "start_lag_p95_ms",
    "scheduled_p95_ms",
    "error_rate",
    "unsent_rate",
];
const ID_RULE: &str = "1-64 ASCII letters, digits, _, - or .";

/// A validation error: a stable code, then the field and what it accepts.
fn invalid(code: &str, detail: impl std::fmt::Display) -> String {
    format!("{code}: {detail}")
}

/// An authored ID inside a message; IDs are visible in reports, so only
/// control characters and length are guarded against.
fn quoted(id: &str) -> String {
    let shown: String = id.chars().take(64).collect();
    format!("{shown:?}")
}

fn within(
    code: &str,
    field: &str,
    value: u64,
    range: std::ops::RangeInclusive<u64>,
) -> Result<(), String> {
    if range.contains(&value) {
        Ok(())
    } else {
        Err(invalid(
            code,
            format!("{field} must be from {} to {}", range.start(), range.end()),
        ))
    }
}

fn validate(plan: &Plan) -> Result<(), String> {
    if plan.workload_version != 1 {
        return Err(invalid(
            "unsupported_workload_version",
            "workload_version must be 1",
        ));
    }
    const COLLECTIONS: &str = "workload_collection_limit";
    for (field, len, range) in [
        ("actors", plan.actors.len(), 1..=128),
        ("requests", plan.requests.len(), 1..=128),
        ("groups", plan.groups.len(), 1..=32),
        ("phases", plan.phases.len(), 1..=16),
        ("setup", plan.setup.len(), 0..=64),
        ("thresholds", plan.thresholds.len(), 0..=128),
    ] {
        if !range.contains(&len) {
            return Err(invalid(
                COLLECTIONS,
                format!(
                    "{field} must have from {} to {} entries",
                    range.start(),
                    range.end()
                ),
            ));
        }
    }
    const CONFIGURATION: &str = "workload_configuration_limit";
    within(
        CONFIGURATION,
        "max_in_flight",
        plan.max_in_flight as u64,
        1..=256,
    )?;
    within(CONFIGURATION, "timeout_ms", plan.timeout_ms, 1..=300_000)?;
    within(
        CONFIGURATION,
        "drain_timeout_ms",
        plan.drain_timeout_ms,
        1..=300_000,
    )?;
    within(
        CONFIGURATION,
        "max_start_lag_ms",
        plan.max_start_lag_ms,
        1..=60_000,
    )?;
    within(
        CONFIGURATION,
        "evidence.max_records",
        plan.evidence.max_records as u64,
        0..=100_000,
    )?;
    within(
        CONFIGURATION,
        "evidence.max_bytes",
        plan.evidence.max_bytes as u64,
        0..=64 * 1024 * 1024,
    )?;
    for (field, ids) in [
        ("actors", plan.actors.keys().collect::<Vec<_>>()),
        ("requests", plan.requests.keys().collect()),
        ("groups", plan.groups.keys().collect()),
    ] {
        if let Some(id) = ids.into_iter().find(|id| !safe_id(id)) {
            return Err(invalid(
                "workload_identifier_invalid",
                format!("{field} ID {} must be {ID_RULE}", quoted(id)),
            ));
        }
    }
    let mut reserved = 0usize;
    let mut actor_groups = BTreeMap::new();
    for (id, group) in &plan.groups {
        const GROUP: &str = "workload_group_invalid";
        let field = format!("groups.{id}");
        within(
            GROUP,
            &format!("{field}.actors count"),
            group.actors.len() as u64,
            1..=128,
        )?;
        if group.max_in_flight == 0 || group.max_in_flight > group.actors.len() {
            return Err(invalid(
                GROUP,
                format!(
                    "{field}.max_in_flight must be from 1 to the group's actor count ({})",
                    group.actors.len()
                ),
            ));
        }
        if group.requests.is_empty() == group.sequence.is_empty() {
            return Err(invalid(
                GROUP,
                format!("{field} must have exactly one of requests or sequence, not empty"),
            ));
        }
        within(
            GROUP,
            &format!("{field}.requests count"),
            group.requests.len() as u64,
            0..=128,
        )?;
        within(
            GROUP,
            &format!("{field}.sequence count"),
            group.sequence.len() as u64,
            0..=64,
        )?;
        reserved += group.max_in_flight;
        let mut unique = BTreeSet::new();
        for actor in &group.actors {
            const ONE_GROUP: &str = "actors_must_belong_to_one_group";
            if !plan.actors.contains_key(actor) {
                return Err(invalid(
                    ONE_GROUP,
                    format!(
                        "{field}.actors names {}, which is not in actors",
                        quoted(actor)
                    ),
                ));
            }
            if !unique.insert(actor) {
                return Err(invalid(
                    ONE_GROUP,
                    format!("{field}.actors lists {} more than once", quoted(actor)),
                ));
            }
            if let Some(other) = actor_groups.insert(actor, id) {
                return Err(invalid(
                    ONE_GROUP,
                    format!(
                        "actor {} is in groups {} and {}; each actor belongs to one group",
                        quoted(actor),
                        quoted(other),
                        quoted(id)
                    ),
                ));
            }
        }
        for request in &group.requests {
            if !plan.requests.contains_key(request) {
                return Err(invalid(
                    "unknown_workload_request",
                    format!(
                        "{field}.requests names {}, which is not in requests",
                        quoted(request)
                    ),
                ));
            }
        }
        for (index, step) in group.sequence.iter().enumerate() {
            let spec = plan.requests.get(&step.request).ok_or_else(|| {
                invalid(
                    "unknown_workload_request",
                    format!(
                        "{field}.sequence[{index}].request names {}, which is not in requests",
                        quoted(&step.request)
                    ),
                )
            })?;
            if let Some(previous) = step.replay_of
                && (previous >= index
                    || group.sequence[previous].request != step.request
                    || spec.idempotency_key_env.is_none())
            {
                return Err(invalid(
                    "replay_requires_an_identical_prior_request_and_idempotency_key",
                    format!(
                        "{field}.sequence[{index}].replay_of must be the zero-based index of an \
                         earlier step with the same request, and that request needs \
                         idempotency_key_env"
                    ),
                ));
            }
        }
    }
    if reserved > plan.max_in_flight {
        return Err(invalid(
            "group_reservations_exceed_global_capacity",
            format!(
                "the groups' max_in_flight values add up to {reserved}, above the plan's \
                 max_in_flight of {}",
                plan.max_in_flight
            ),
        ));
    }
    let mut phase_names = BTreeSet::new();
    let mut total_duration = 0u64;
    let mut total_requests = 0u64;
    let mut series_count = 0usize;
    for (index, phase) in plan.phases.iter().enumerate() {
        const PHASE: &str = "workload_phase_invalid";
        let field = format!("phases[{index}]");
        if !safe_id(&phase.name) {
            return Err(invalid(PHASE, format!("{field}.name must be {ID_RULE}")));
        }
        if !phase_names.insert(&phase.name) {
            return Err(invalid(
                PHASE,
                format!(
                    "{field}.name {} is used by an earlier phase",
                    quoted(&phase.name)
                ),
            ));
        }
        within(
            PHASE,
            &format!("{field}.duration_ms"),
            phase.duration_ms,
            1..=3_600_000,
        )?;
        total_duration += phase.duration_ms;
        for (name, rate) in &phase.rates {
            let group = plan.groups.get(name).ok_or_else(|| {
                invalid(
                    "unknown_workload_group",
                    format!(
                        "{field}.rates names {}, which is not in groups",
                        quoted(name)
                    ),
                )
            })?;
            if rate.exceeds(MAX_RATE) {
                return Err(invalid(
                    "workload_rate_limit",
                    format!("{field}.rates.{name} must be {}", rates::RATE_RULE),
                ));
            }
            total_requests += rate.offers(phase.duration_ms) * group.sequence.len().max(1) as u64;
            if !rate.is_zero() {
                let ids: BTreeSet<_> = group
                    .requests
                    .iter()
                    .chain(group.sequence.iter().map(|step| &step.request))
                    .collect();
                series_count += ids.len();
            }
        }
    }
    const TOTAL: &str = "workload_total_limit";
    if total_duration > 86_400_000 {
        return Err(invalid(
            TOTAL,
            "the phases' duration_ms values add up to more than 86400000 (24 hours)",
        ));
    }
    if total_requests == 0 {
        return Err(invalid(
            TOTAL,
            "the plan offers no requests; give at least one group a rate above 0 in a phase",
        ));
    }
    if total_requests > MAX_OFFERS {
        return Err(invalid(
            TOTAL,
            format!(
                "the plan offers {total_requests} requests in total (rate × duration, times \
                 each sequence's length); the limit is {MAX_OFFERS}"
            ),
        ));
    }
    if series_count > MAX_SERIES {
        return Err(invalid(
            TOTAL,
            format!(
                "the plan measures {series_count} request/group/phase series; the limit is \
                 {MAX_SERIES}"
            ),
        ));
    }
    for (index, step) in plan.setup.iter().enumerate() {
        if !plan.actors.contains_key(&step.actor) {
            return Err(invalid(
                "unknown_setup_binding",
                format!(
                    "setup[{index}].actor names {}, which is not in actors",
                    quoted(&step.actor)
                ),
            ));
        }
        if !plan.requests.contains_key(&step.request) {
            return Err(invalid(
                "unknown_setup_binding",
                format!(
                    "setup[{index}].request names {}, which is not in requests",
                    quoted(&step.request)
                ),
            ));
        }
    }
    for (index, threshold) in plan.thresholds.iter().enumerate() {
        const THRESHOLD: &str = "workload_threshold_invalid";
        let field = format!("thresholds[{index}]");
        if !THRESHOLD_METRICS.contains(&threshold.metric.as_str()) {
            return Err(invalid(
                THRESHOLD,
                format!(
                    "{field}.metric must be one of {}",
                    THRESHOLD_METRICS.join(", ")
                ),
            ));
        }
        let is_rate = threshold.metric.ends_with("rate");
        if !threshold.maximum.is_finite()
            || threshold.maximum < 0.0
            || (is_rate && threshold.maximum > 1.0)
        {
            return Err(invalid(
                THRESHOLD,
                if is_rate {
                    format!(
                        "{field}.maximum must be a fraction from 0 to 1 for {}",
                        threshold.metric
                    )
                } else {
                    format!("{field}.maximum must be 0 or more milliseconds")
                },
            ));
        }
        within(
            THRESHOLD,
            &format!("{field}.min_samples"),
            threshold.min_samples,
            1..=MAX_OFFERS,
        )?;
        for (scope, id, known) in [
            (
                "request",
                &threshold.request,
                plan.requests
                    .contains_key(threshold.request.as_deref().unwrap_or("")),
            ),
            (
                "group",
                &threshold.group,
                plan.groups
                    .contains_key(threshold.group.as_deref().unwrap_or("")),
            ),
            (
                "phase",
                &threshold.phase,
                phase_names.contains(threshold.phase.as_ref().unwrap_or(&String::new())),
            ),
        ] {
            if let Some(id) = id
                && !known
            {
                return Err(invalid(
                    THRESHOLD,
                    format!(
                        "{field}.{scope} names {}, which is not a {scope} in this plan",
                        quoted(id)
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn required_pairs(plan: &Plan) -> BTreeSet<(String, String)> {
    let mut pairs = BTreeSet::new();
    for group in plan.groups.values() {
        for actor in &group.actors {
            for request in group.operations() {
                pairs.insert((actor.clone(), request.clone()));
            }
        }
    }
    pairs.extend(
        plan.setup
            .iter()
            .map(|step| (step.actor.clone(), step.request.clone())),
    );
    pairs
}

fn prepare(plan: &Plan, options: &Options) -> Result<Prepared, String> {
    let pairs = required_pairs(plan);
    if pairs.len() > MAX_PREPARED_PAIRS {
        return Err("workload_prepared_request_limit".into());
    }
    let operations: BTreeSet<_> = options.operations.iter().cloned().collect();
    if operations.len() != options.operations.len()
        || operations.iter().any(|id| !plan.requests.contains_key(id))
    {
        return Err("workload_operation_selection_invalid".into());
    }
    if options.execute
        && (options.base_url.is_none()
            || pairs
                .iter()
                .any(|(_, request)| !operations.contains(request)))
    {
        return Err("execution_requires_explicit_base_url_and_every_referenced_operation".into());
    }
    let placeholder = Url::parse("http://preview.invalid/").expect("static URL");
    let base = options.base_url.as_ref().unwrap_or(&placeholder);
    let root = options
        .plan
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut actors = BTreeMap::new();
    let mut prepared = Prepared::new();
    for (actor, request) in pairs {
        let actor_bindings = match actors.entry(actor.clone()) {
            Entry::Vacant(entry) => entry.insert(plan.actors[&actor].bind(options.execute)?),
            Entry::Occupied(entry) => entry.into_mut(),
        };
        let operation = workload_http::prepare(
            base,
            actor_bindings,
            &plan.requests[&request],
            root,
            options.allow_writes || !options.execute,
        )?;
        prepared.insert((actor, request), Arc::new(operation));
    }
    Ok(prepared)
}

fn cursors(plan: &Plan) -> Vec<Cursor> {
    let mut result = Vec::new();
    let mut phase_start_ns = 0;
    for phase in &plan.phases {
        for (group, rate) in &phase.rates {
            if !rate.is_zero() {
                result.push(Cursor {
                    group: group.clone(),
                    phase: phase.name.clone(),
                    phase_start_ns,
                    rate: *rate,
                    next: 0,
                    total: rate.offers(phase.duration_ms),
                });
            }
        }
        phase_start_ns += phase.duration_ms * 1_000_000;
    }
    result
}

fn initialize_metrics(plan: &Plan, cursors: &[Cursor], recorder: &mut Recorder) {
    for cursor in cursors {
        let group = &plan.groups[&cursor.group];
        if !group.sequence.is_empty() {
            for step in &group.sequence {
                recorder
                    .series(&step.request, &cursor.group, &cursor.phase)
                    .counts
                    .offered += cursor.total;
            }
        } else {
            let length = group.requests.len() as u64;
            for (index, request) in group.requests.iter().enumerate() {
                let count =
                    cursor.total / length + u64::from((index as u64) < cursor.total % length);
                recorder
                    .series(request, &cursor.group, &cursor.phase)
                    .counts
                    .offered += count;
            }
        }
    }
}

fn arrival(plan: &Plan, cursor: &Cursor, origin: Instant) -> Active {
    let group = &plan.groups[&cursor.group];
    let steps = if group.sequence.is_empty() {
        vec![Step {
            request: group.requests[cursor.next as usize % group.requests.len()].clone(),
            replay_of: None,
        }]
    } else {
        group.sequence.clone()
    };
    let scheduled = origin + Duration::from_nanos(cursor.offset_ns());
    Active {
        actor: group.actors[cursor.next as usize % group.actors.len()].clone(),
        group: cursor.group.clone(),
        phase: cursor.phase.clone(),
        scheduled,
        start_by: scheduled + Duration::from_millis(plan.max_start_lag_ms),
        actual_started: Arc::new(Mutex::new(None)),
        steps,
        step: 0,
        sequence: (!group.sequence.is_empty())
            .then(|| format!("{}.{}.{}", cursor.phase, cursor.group, cursor.next)),
        request_id: String::new(),
        first_started: None,
        last_finished: None,
    }
}

type ExecuteFuture = Pin<Box<dyn Future<Output = Outcome> + Send>>;
type Executor = fn(String, Client, Arc<PreparedRequest>) -> ExecuteFuture;

fn execute_http(_group: String, client: Client, request: Arc<PreparedRequest>) -> ExecuteFuture {
    Box::pin(async move { workload_http::execute(&client, &request).await })
}

async fn finish_drain(
    tasks: &mut JoinSet<TaskResult>,
    active: &mut BTreeMap<u64, Active>,
    recorder: &mut Recorder,
    sequence_counts: &mut Counts,
) -> Result<bool, String> {
    // Completed tasks stay in JoinSet until collected; abort_all cannot undo
    // their outcomes. Abort pending work first and preserve every completed join.
    tasks.abort_all();
    let mut incomplete = false;
    let mut task_failed = false;
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok(result) => {
                let (request, outcome) = result.record(active, recorder, sequence_counts);
                let Some(outcome) = outcome else { continue };
                let remaining = request.step + 1 < request.steps.len();
                if remaining {
                    recorder.unsent(
                        &request,
                        request.step + 1,
                        if outcome.passed {
                            "drain_timeout"
                        } else {
                            "dependency_failed"
                        },
                    );
                }
                if request.sequence.is_some() {
                    if !outcome.passed {
                        sequence_counts.completed += 1;
                        sequence_counts.failed += 1;
                        recorder.sequence_completed(&request);
                    } else if remaining {
                        sequence_counts.cancelled += 1;
                        incomplete = true;
                    } else {
                        sequence_counts.completed += 1;
                        sequence_counts.passed += 1;
                        recorder.sequence_completed(&request);
                    }
                }
            }
            Err(error) => {
                task_failed |= !error.is_cancelled();
            }
        }
    }
    incomplete |= !active.is_empty();
    for request in active.values() {
        if recorder.cancel(request) {
            recorder.unsent(request, request.step + 1, "run_cancelled");
        }
        if request.sequence.is_some() {
            sequence_counts.cancelled += 1;
        }
    }
    active.clear();
    if task_failed {
        Err("workload_task_failed".into())
    } else {
        Ok(incomplete)
    }
}

fn spawn(
    active: &mut Active,
    id: u64,
    prepared: &Prepared,
    client: &Client,
    recorder: &mut Recorder,
    tasks: &mut JoinSet<TaskResult>,
    executor: Executor,
) {
    recorder.start(active);
    active.actual_started = Arc::new(Mutex::new(None));
    let actual_started = active.actual_started.clone();
    let request = prepared[&(
        active.actor.clone(),
        active.steps[active.step].request.clone(),
    )]
        .clone();
    let client = client.clone();
    let group = active.group.clone();
    let gauge = recorder.in_flight.clone();
    // Dispatch is provisional: a first request whose task is polled after its
    // start-lag allowance is reported late instead of being sent.
    let start_by = (active.step == 0).then_some(active.start_by);
    tasks.spawn(async move {
        let started = Instant::now();
        if start_by.is_some_and(|deadline| started > deadline) {
            return TaskResult::StartLagExpired { id };
        }
        *actual_started.lock().expect("start timestamp lock") = Some(started);
        let _running = Running::new(gauge);
        let outcome = executor(group, client, request).await;
        TaskResult::Completed {
            id,
            outcome,
            started,
            finished: Instant::now(),
        }
    });
}

/// The unsent reason for offers the load generator could not start on time.
/// It describes the client, never the target.
pub(crate) const GENERATOR_LATE: &str = "scheduler_late";

/// Copies the series as if offers lost to [`GENERATOR_LATE`] were never planned.
fn without_generator_losses(series: &BTreeMap<SeriesKey, Metrics>) -> BTreeMap<SeriesKey, Metrics> {
    series
        .iter()
        .map(|(key, metrics)| {
            let mut sent = Metrics::new();
            sent.merge(metrics);
            if let Some(late) = sent.counts.reasons.remove(GENERATOR_LATE) {
                sent.counts.unsent -= late;
                sent.counts.offered -= late;
            }
            (key.clone(), sent)
        })
        .collect()
}

/// `pass`, `fail`, or `inconclusive` when only generator losses kept the run
/// from passing. Target evidence of failure always wins over generator losses.
fn run_verdict(
    passed: bool,
    generator_late: u64,
    target_passed: impl FnOnce() -> bool,
) -> &'static str {
    if passed {
        "pass"
    } else if generator_late > 0 && target_passed() {
        "inconclusive"
    } else {
        "fail"
    }
}

fn scoped_metrics(series: &BTreeMap<SeriesKey, Metrics>, threshold: &Threshold) -> Metrics {
    let mut aggregate = Metrics::new();
    for (key, metrics) in series {
        if threshold_matches(threshold, key) {
            aggregate.merge(metrics);
        }
    }
    aggregate
}

fn threshold_matches(threshold: &Threshold, key: &SeriesKey) -> bool {
    threshold.request.as_ref().is_none_or(|id| id == &key.0)
        && threshold.group.as_ref().is_none_or(|id| id == &key.1)
        && threshold.phase.as_ref().is_none_or(|id| id == &key.2)
}

fn failures_have_allowances(
    series: &BTreeMap<SeriesKey, Metrics>,
    thresholds: &[Threshold],
) -> bool {
    series.iter().all(|(key, metrics)| {
        (metrics.counts.failed == 0
            || thresholds.iter().any(|threshold| {
                threshold.metric == "error_rate" && threshold_matches(threshold, key)
            }))
            && (metrics.counts.unsent == 0
                || thresholds.iter().any(|threshold| {
                    threshold.metric == "unsent_rate" && threshold_matches(threshold, key)
                }))
    })
}

/// A threshold's observed value and the number of samples behind it.
fn measure(threshold: &Threshold, metrics: &Metrics) -> (f64, u64) {
    match threshold.metric.as_str() {
        "p95_ms" => (
            metrics.latency.value_at_quantile(0.95) as f64 / 1000.0,
            metrics.latency.len(),
        ),
        "max_ms" => (
            metrics.latency_max_us as f64 / 1000.0,
            metrics.latency.len(),
        ),
        "start_lag_p95_ms" => (
            metrics.lag.value_at_quantile(0.95) as f64 / 1000.0,
            metrics.lag.len(),
        ),
        "scheduled_p95_ms" => (
            metrics.scheduled_latency.value_at_quantile(0.95) as f64 / 1000.0,
            metrics.scheduled_latency.len(),
        ),
        "error_rate" => (
            metrics.counts.failed as f64 / metrics.counts.completed.max(1) as f64,
            metrics.counts.completed,
        ),
        "unsent_rate" => (
            metrics.counts.unsent as f64 / metrics.counts.offered.max(1) as f64,
            metrics.counts.offered,
        ),
        _ => unreachable!("validated metric"),
    }
}

/// Whether the target met a threshold on the offers that were actually sent.
/// A breach seen on sent offers is target evidence, however few samples it
/// rests on. Too few samples counts as missing evidence only when the offers
/// the generator lost in the threshold's scope could have supplied them.
fn target_meets(
    threshold: &Threshold,
    series: &BTreeMap<SeriesKey, Metrics>,
    sent: &BTreeMap<SeriesKey, Metrics>,
) -> bool {
    let (actual, samples) = measure(threshold, &scoped_metrics(sent, threshold));
    let lost: u64 = series
        .iter()
        .filter(|(key, _)| threshold_matches(threshold, key))
        .filter_map(|(_, metrics)| metrics.counts.reasons.get(GENERATOR_LATE))
        .sum();
    (samples == 0 || actual <= threshold.maximum) && samples + lost >= threshold.min_samples
}

fn evaluate(threshold: &Threshold, metrics: &Metrics) -> Value {
    let (actual, samples) = measure(threshold, metrics);
    let enough = samples >= threshold.min_samples;
    json!({"metric":threshold.metric,"maximum":threshold.maximum,"min_samples":threshold.min_samples,
        "scope":{"request":threshold.request,"group":threshold.group,"phase":threshold.phase},
        "actual":if samples==0 {None} else {Some(actual)},"samples":samples,
        "passed":enough&&actual<=threshold.maximum,"reason":if !enough {"insufficient_samples"} else if actual>threshold.maximum {"maximum_exceeded"} else {"passed"}})
}

pub(crate) fn runner_metadata() -> Value {
    let revision = env!("RUSTA_GIT_REVISION");
    json!({
        "name":env!("CARGO_PKG_NAME"),"version":env!("CARGO_PKG_VERSION"),
        "git_revision":(!revision.is_empty()).then_some(revision),
        "source_dirty":match env!("RUSTA_SOURCE_DIRTY") { "true"=>Some(true),"false"=>Some(false),_=>None },
        "target":env!("RUSTA_BUILD_TARGET"),"rustc_version":env!("RUSTA_RUSTC_VERSION"),
        "build_profile":env!("RUSTA_BUILD_PROFILE"),
    })
}

pub async fn run(options: Options) -> Result<Value, String> {
    run_with_executor(options, execute_http).await
}

/// One request offered at a fixed rate, as `get`, `post` and `target` run it
/// with `--rate`. The plan is built in memory, so nothing is written to disk.
pub struct Direct {
    /// Carries any body it sends in memory; it cannot name a body file.
    pub request: RequestSpec,
    pub base_url: Url,
    pub allow_writes: bool,
    pub rate: Rate,
    pub duration_ms: u64,
    /// Request slots: one actor each, holding at most one request at a time.
    pub slots: usize,
    pub timeout_ms: u64,
    pub run_id: String,
}

/// Run a [`Direct`] request with the same validation and scheduler as a plan
/// file. Its group and request are named `direct` and its phase `rate`.
pub async fn run_direct(direct: Direct) -> Result<Value, String> {
    let (plan, options) = direct_plan(direct)?;
    run_plan(plan, options, execute_http).await
}

fn direct_plan(direct: Direct) -> Result<(Plan, Options), String> {
    const ID: &str = "direct";
    // With no plan file there is no directory to resolve a body file against.
    if direct.request.body_file.is_some() {
        return Err("direct_request_cannot_read_body_files".into());
    }
    let actors: Vec<String> = (0..direct.slots)
        .map(|slot| format!("a{slot:03}"))
        .collect();
    let plan = Plan {
        workload_version: 1,
        actors: actors
            .iter()
            .map(|actor| (actor.clone(), Actor::default()))
            .collect(),
        requests: BTreeMap::from([(ID.to_owned(), direct.request)]),
        groups: BTreeMap::from([(
            ID.to_owned(),
            Group {
                actors,
                max_in_flight: direct.slots,
                requests: vec![ID.to_owned()],
                sequence: Vec::new(),
                interchangeable_actors: false,
            },
        )]),
        phases: vec![Phase {
            name: "rate".into(),
            duration_ms: direct.duration_ms,
            rates: BTreeMap::from([(ID.to_owned(), direct.rate)]),
        }],
        setup: Vec::new(),
        max_in_flight: direct.slots,
        timeout_ms: direct.timeout_ms,
        max_start_lag_ms: default_lag(),
        drain_timeout_ms: direct.timeout_ms,
        thresholds: Vec::new(),
        evidence: EvidenceOptions {
            max_records: default_records(),
            max_bytes: default_bytes(),
        },
    };
    let options = Options {
        // Never read: the plan is already in memory and names no body file.
        plan: PathBuf::new(),
        execute: true,
        base_url: Some(direct.base_url),
        operations: vec![ID.to_owned()],
        report_checks: Vec::new(),
        require_checks: false,
        allow_writes: direct.allow_writes,
        run_id: direct.run_id,
    };
    Ok((plan, options))
}

async fn run_with_executor(options: Options, executor: Executor) -> Result<Value, String> {
    run_plan(load(&options.plan)?, options, executor).await
}

async fn run_plan(plan: Plan, options: Options, executor: Executor) -> Result<Value, String> {
    validate(&plan)?;
    let checks = ReportChecks::select(&plan, &options.report_checks, options.require_checks)?;
    let prepared = prepare(&plan, &options)?;
    let required: BTreeSet<_> = required_pairs(&plan)
        .into_iter()
        .map(|(_, request)| request)
        .collect();
    let writes = required
        .iter()
        .any(|id| !matches!(plan.requests[id].method.as_str(), "GET" | "HEAD"));
    if !options.execute {
        let selected: BTreeSet<_> = options.operations.iter().cloned().collect();
        let missing: Vec<_> = required.difference(&selected).cloned().collect();
        return Ok(checks.attach(
            json!({"schema_version":2,"kind":"workload","workload_version":1,"mode":"preview","runner":runner_metadata(),
            "executed":false,"passed":null,"verdict":"preview","ready":options.base_url.is_some()&&(!writes||options.allow_writes)&&missing.is_empty(),
            "required_operations":required,"missing_operations":missing,"requires_write_opt_in":writes,"runtime_secrets_loaded":false,
            "planned_requests":planned_requests(&plan),"groups":plan.groups.iter().map(|(id,group)|json!({"id":id,
                "arrival_unit":if group.sequence.is_empty(){"request"}else{"sequence"},"reserved_capacity":group.max_in_flight})).collect::<Vec<_>>(),
            "phases":plan.phases.iter().map(|phase|json!({"name":phase.name,"duration_ms":phase.duration_ms,"rates":phase.rates})).collect::<Vec<_>>(),
            "setup_steps":plan.setup.len()}),
            false,
        ));
    }
    let client = workload_http::client(plan.timeout_ms)?;
    let mut signal = stop_signal();
    let mut setup_rows = Vec::new();
    let mut setup_failed = false;
    let mut interrupted = false;
    for step in &plan.setup {
        let request = &prepared[&(step.actor.clone(), step.request.clone())];
        let outcome = tokio::select! {
            outcome=workload_http::execute(&client,request)=>Some(outcome),
            _=&mut signal=>{interrupted=true;None},
        };
        let Some(outcome) = outcome else {
            break;
        };
        setup_rows.push(json!({"actor":step.actor,"operation":step.request,"passed":outcome.passed,"status":outcome.status,"reason":outcome.reason}));
        if !outcome.passed {
            setup_failed = true;
            break;
        }
    }
    let origin = Instant::now();
    let wall_anchor = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let run_id = &options.run_id;
    let engine = Engine {
        plan: &plan,
        prepared: &prepared,
        client: &client,
        executor,
    };
    let Drive {
        recorder,
        sequence_counts,
        elapsed,
        interrupted,
        capture_incomplete,
        ..
    } = drive(
        &engine,
        &mut signal,
        Recorder::new(origin, checks, &plan.evidence),
        setup_failed,
        interrupted,
    )
    .await?;
    // Report generation must not change elapsed time or completed throughput.
    let elapsed = elapsed.as_secs_f64();
    #[cfg(test)]
    tests::advance_reporting_clock().await;
    let mut aggregate = Metrics::new();
    for metrics in recorder.metrics.values() {
        aggregate.merge(metrics);
    }
    let thresholds: Vec<_> = plan
        .thresholds
        .iter()
        .map(|threshold| evaluate(threshold, &scoped_metrics(&recorder.metrics, threshold)))
        .collect();
    let thresholds_passed = thresholds.iter().all(|row| row["passed"] == true);
    // Only matching error/unsent thresholds can relax the strict default for a
    // series. Every supplied threshold, including overlapping scopes, must pass.
    let failures_allowed = failures_have_allowances(&recorder.metrics, &plan.thresholds);
    let passed = !setup_failed
        && !interrupted
        && !capture_incomplete
        && aggregate.counts.started > 0
        && aggregate.counts.cancelled == 0
        && failures_allowed
        && thresholds_passed
        && recorder.checks.met(false);
    let generator_late = aggregate
        .counts
        .reasons
        .get(GENERATOR_LATE)
        .copied()
        .unwrap_or(0);
    // A run that only failed because the generator missed its own schedule says
    // nothing about the target. Judge the target on the offers that were sent.
    let target_passed = || {
        let sent = without_generator_losses(&recorder.metrics);
        !setup_failed
            && !interrupted
            && !capture_incomplete
            && aggregate.counts.cancelled == 0
            && failures_have_allowances(&sent, &plan.thresholds)
            && plan
                .thresholds
                .iter()
                .all(|threshold| target_meets(threshold, &recorder.metrics, &sent))
            && recorder.checks.met(true)
    };
    let verdict = run_verdict(passed, generator_late, target_passed);
    let series:Vec<_>=recorder.metrics.iter().map(|((request,group,phase),metrics)|json!({"request":request,"group":group,"phase":phase,"metrics":metrics.json()})).collect();
    // Whole sequences, beside the per-step series: overall and per group and phase.
    let mut all_sequences = SequenceTimes::new();
    let sequence_series: Vec<_> = cursors(&plan)
        .iter()
        .filter(|cursor| !plan.groups[&cursor.group].sequence.is_empty())
        .map(|cursor| {
            let key = (cursor.group.clone(), cursor.phase.clone());
            let latency = recorder.sequences.get(&key).map_or_else(
                || hist_json(&SequenceTimes::new().latency, 0),
                |times| {
                    all_sequences
                        .latency
                        .add(&times.latency)
                        .expect("matching histograms");
                    all_sequences.max_us = all_sequences.max_us.max(times.max_us);
                    hist_json(&times.latency, times.max_us)
                },
            );
            json!({"group": cursor.group, "phase": cursor.phase, "latency": latency})
        })
        .collect();
    let sequence_latency = hist_json(&all_sequences.latency, all_sequences.max_us);
    let arrival_window_secs = plan
        .phases
        .iter()
        .map(|phase| phase.duration_ms)
        .sum::<u64>() as f64
        / 1000.0;
    Ok(recorder.checks.attach(
        json!({"schema_version":2,"kind":"workload","workload_version":1,"mode":"execute","executed":true,"passed":passed,"verdict":verdict,
        "generator":{"limited":generator_late>0,"scheduler_late_unsent":generator_late},"runner":runner_metadata(),
        "run_id":run_id,"wall_anchor_unix_ms":wall_anchor,"elapsed_secs":elapsed,"interrupted":interrupted,"setup_failed":setup_failed,
        "measurement":{"load_model":"fixed_arrival","clock":"monotonic_offsets_from_wall_anchor","latency_scope":"full_response_and_assertions_or_failure",
            "sequence_child_schedule":"sequence_offer_including_dependency_wait","retries":false,"redirects":false,"environment_proxies":false,
            "group_capacity":"reserved_no_borrowing","late_policy":"catch_up_within_start_lag_allowance","max_start_lag_ms":plan.max_start_lag_ms,
            "error_rate_denominator":"completed","unsent_rate_denominator":"offered","completed_definition":"terminal_attempts_excluding_cancelled",
            "http_response_count_definition":"fully_consumed_response_bodies","max_in_flight":plan.max_in_flight,"timeout_ms":plan.timeout_ms,"drain_timeout_ms":plan.drain_timeout_ms},
        "counts":aggregate.counts.json(),"metrics":aggregate.json(),"series":series,"sequence_counts":sequence_counts.json(),
        "sequence_latency":sequence_latency,"sequence_series":sequence_series,
        "rates":{"arrival_window_secs":arrival_window_secs,"offered_per_sec":aggregate.counts.offered as f64/arrival_window_secs,"started_per_sec":aggregate.counts.started as f64/arrival_window_secs,
            "offered_and_started_denominator":"planned_arrival_window","completed_denominator":"elapsed_including_drain",
            "completed_per_sec":aggregate.counts.completed as f64/elapsed.max(f64::EPSILON)},
        "phases":plan.phases.iter().map(|phase|json!({"name":phase.name,"duration_ms":phase.duration_ms,"rates":phase.rates})).collect::<Vec<_>>(),
        "setup":{"measured":false,"planned":plan.setup.len(),"results":setup_rows},"thresholds":thresholds,
        "evidence":recorder.capture.json(capture_incomplete)}),
        true,
    ))
}

pub(crate) type Signal = Pin<Box<dyn Future<Output = std::io::Result<()>> + Send>>;

/// Ctrl-C or SIGTERM: either one stops a run early, and the run keeps its
/// report. `kill`, `timeout` and most process managers send SIGTERM.
pub(crate) fn stop_signal() -> Signal {
    Box::pin(async {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut terminate = signal(SignalKind::terminate())?;
            tokio::select! {
                result = tokio::signal::ctrl_c() => result,
                _ = terminate.recv() => Ok(()),
            }
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await
    })
}

/// What the open-loop engine needs to run a validated plan.
struct Engine<'a> {
    plan: &'a Plan,
    prepared: &'a Prepared,
    client: &'a Client,
    executor: Executor,
}

/// The engine's accounting, before a command builds its report from it.
struct Drive {
    recorder: Recorder,
    sequence_counts: Counts,
    /// From the first arrival through the drain, excluding report processing.
    elapsed: Duration,
    interrupted: bool,
    /// The interrupt handler failed; the run stopped as if interrupted.
    signal_failed: bool,
    capture_incomplete: bool,
}

/// The one open-loop scheduler. `workload run` and the sustained trials of
/// `workload capacity` both offer their fixed arrivals here.
async fn drive(
    engine: &Engine<'_>,
    signal: &mut Signal,
    mut recorder: Recorder,
    setup_failed: bool,
    mut interrupted: bool,
) -> Result<Drive, String> {
    let Engine {
        plan,
        prepared,
        client,
        executor,
    } = *engine;
    let origin = recorder.origin;
    let mut signal_failed = false;
    let mut cursors = cursors(plan);
    initialize_metrics(plan, &cursors, &mut recorder);
    let mut sequence_counts = Counts::default();
    for cursor in &cursors {
        if !plan.groups[&cursor.group].sequence.is_empty() {
            sequence_counts.offered += cursor.total;
        }
    }
    let end =
        origin + Duration::from_millis(plan.phases.iter().map(|phase| phase.duration_ms).sum());
    let mut stopping = setup_failed || interrupted;
    let mut drain_end = if stopping {
        Some(origin + Duration::from_millis(plan.drain_timeout_ms))
    } else {
        None
    };
    let mut active = BTreeMap::<u64, Active>::new();
    let mut group_active = BTreeMap::<String, usize>::new();
    let mut actor_active = BTreeSet::<String>::new();
    let mut tasks = JoinSet::<TaskResult>::new();
    let mut next_task = 0u64;
    let mut capture_incomplete = interrupted;
    // Groups whose catch-up has started an offer more than `CATCH_UP_LAG`
    // behind schedule, kept until no offer is overdue. The pause made that
    // burst, so the group's refusals in the meantime are attributed to the
    // generator, not the target or the plan's sizing, even the few that would
    // also have been refused on time. A group whose catch-up started nothing
    // keeps `capacity` and `actor_busy`: the burst took none of its slots, and
    // slots and actors belong to one group.
    let mut catch_up_groups = BTreeSet::<String>::new();
    loop {
        let now = Instant::now();
        let next = cursors
            .iter()
            .enumerate()
            .filter(|(_, cursor)| cursor.next < cursor.total)
            .min_by_key(|(_, cursor)| cursor.offset_ns())
            .map(|(index, cursor)| (index, origin + Duration::from_nanos(cursor.offset_ns())));
        if next.is_none_or(|(_, at)| at > now) {
            catch_up_groups.clear();
        }
        // Every offer is due before the window end. Offers still pending at
        // that point are dispatched or marked late at once, by their own
        // start-lag allowance, before the drain begins.
        if !stopping && now >= end && next.is_none() {
            stopping = true;
            drain_end = Some(now + Duration::from_millis(plan.drain_timeout_ms));
        }
        if stopping {
            // Finish/abort active HTTP first. Future-offer bookkeeping cannot
            // postpone the drain deadline or turn completed work into cancellation.
            if active.is_empty() {
                break;
            }
            if drain_end.is_some_and(|deadline| now >= deadline) {
                capture_incomplete |=
                    finish_drain(&mut tasks, &mut active, &mut recorder, &mut sequence_counts)
                        .await?;
                break;
            }
        }
        let wake = if stopping {
            drain_end.expect("drain deadline")
        } else {
            next.map_or(end, |(_, at)| at.min(end))
        };
        tokio::select! {
            biased;
            completion=tasks.join_next(),if !tasks.is_empty()=>{
                let result = completion.expect("pending task").map_err(|_| "workload_task_failed")?;
                let (mut request, outcome) = result.record(&mut active, &mut recorder, &mut sequence_counts);
                if let Some(outcome) = outcome {
                    let next_step = request.step + 1;
                    let remaining = next_step < request.steps.len();
                    if remaining && outcome.passed && !interrupted && !setup_failed {
                        request.step = next_step;
                        next_task += 1;
                        spawn(&mut request, next_task, prepared, client, &mut recorder, &mut tasks, executor);
                        active.insert(next_task, request);
                        continue;
                    }
                    if remaining {
                        recorder.unsent(&request, next_step, if interrupted || setup_failed { "run_cancelled" } else { "dependency_failed" });
                    }
                    if request.sequence.is_some() {
                        if (interrupted || setup_failed) && remaining {
                            sequence_counts.cancelled += 1;
                        } else {
                            sequence_counts.completed += 1;
                            if outcome.passed { sequence_counts.passed += 1; } else { sequence_counts.failed += 1; }
                            recorder.sequence_completed(&request);
                        }
                    }
                }
                *group_active.get_mut(&request.group).expect("group reservation") -= 1;
                actor_active.remove(&request.actor);
            },
            result=&mut *signal,if !interrupted=>{
                signal_failed|=result.is_err();
                interrupted=true;capture_incomplete=true;stopping=true;
                // An interrupt during the drain must not extend its deadline.
                let deadline=Instant::now()+Duration::from_millis(plan.drain_timeout_ms);
                drain_end=Some(drain_end.map_or(deadline,|current| current.min(deadline)));
            },
            // An offer that is already due needs no timer tick.
            _ = async {
                if wake > now {
                    tokio::time::sleep_until(wake).await;
                }
            } => {
                if stopping { continue; }
                let Some((index, _)) = next else { continue };
                let cursor = &mut cursors[index];
                let mut request = arrival(plan, cursor, origin);
                let group = &plan.groups[&request.group];
                if group.interchangeable_actors
                    && actor_active.contains(&request.actor)
                    && let Some(free) = group.actors.iter().find(|actor| !actor_active.contains(*actor))
                {
                    request.actor = free.clone();
                }
                let now = Instant::now();
                // The start-lag allowance is the only rule that skips an offer
                // for lateness, including across phase boundaries and the
                // window end. A due backlog is caught up within it, so a late
                // timer tick costs no offer.
                let expired = now > request.start_by;
                let caught_up = catch_up_groups.contains(&request.group);
                let reason = if expired {
                    Some("scheduler_late")
                } else if group_active.get(&request.group).copied().unwrap_or(0) >= plan.groups[&request.group].max_in_flight {
                    Some(if caught_up { "scheduler_late" } else { "capacity" })
                } else if actor_active.contains(&request.actor) {
                    Some(if caught_up { "scheduler_late" } else { "actor_busy" })
                } else {
                    None
                };
                if let Some(reason) = reason {
                    recorder.unsent(&request, 0, reason);
                    if request.sequence.is_some() { sequence_counts.unsent += 1; }
                } else {
                    if now.saturating_duration_since(request.scheduled) > CATCH_UP_LAG {
                        catch_up_groups.insert(request.group.clone());
                    }
                    if request.sequence.is_some() { sequence_counts.started += 1; }
                    *group_active.entry(request.group.clone()).or_default() += 1;
                    actor_active.insert(request.actor.clone());
                    next_task += 1;
                    spawn(&mut request, next_task, prepared, client, &mut recorder, &mut tasks, executor);
                    active.insert(next_task, request);
                }
                cursor.next += 1;
            }
        }
    }
    // The measured window includes the drain. Final accounting and report
    // generation must not change elapsed time or completed throughput.
    let elapsed = origin.elapsed();
    let remaining_reason = if setup_failed {
        "setup_failed"
    } else if interrupted {
        "run_cancelled"
    } else {
        "scheduler_late"
    };
    for cursor in &mut cursors {
        if !plan.groups[&cursor.group].sequence.is_empty() {
            sequence_counts.unsent += cursor.total - cursor.next;
        }
        recorder.bulk_unsent(plan, cursor, remaining_reason);
    }
    Ok(Drive {
        recorder,
        sequence_counts,
        elapsed,
        interrupted,
        signal_failed,
        capture_incomplete,
    })
}

/// One fixed-rate trial of a single prepared read for `workload capacity`.
pub(crate) struct FixedRate<'a> {
    pub operation: &'a str,
    pub request: &'a RequestSpec,
    pub prepared: &'a Arc<PreparedRequest>,
    pub duration_ms: u64,
    pub rate: u32,
    /// Client slots; any free slot may take an arrival.
    pub max_in_flight: usize,
    pub timeout_ms: u64,
    pub max_start_lag_ms: u64,
}

/// A fixed-rate trial's accounting, as `workload capacity` reports it.
pub(crate) struct FixedRateRun {
    pub offered: u64,
    pub completed: u64,
    pub passed: u64,
    pub cancelled: u64,
    pub unsent: u64,
    /// Failure, cancellation and unsent reasons; passing attempts are omitted.
    pub reasons: BTreeMap<String, u64>,
    pub by_status: BTreeMap<u16, u64>,
    pub no_status: u64,
    pub latency: Histogram<u64>,
    pub latency_max_us: u64,
    pub success_latency: Histogram<u64>,
    pub success_max_us: u64,
    pub peak_in_flight: usize,
    pub elapsed: Duration,
    pub interrupted: bool,
    pub signal_failed: bool,
}

/// Run one capacity trial on the workload engine, so both commands share one
/// scheduler and one lateness rule.
pub(crate) async fn fixed_rate(
    trial: FixedRate<'_>,
    client: &Client,
    signal: &mut Signal,
) -> Result<FixedRateRun, String> {
    fixed_rate_with_executor(trial, client, signal, execute_http).await
}

async fn fixed_rate_with_executor(
    trial: FixedRate<'_>,
    client: &Client,
    signal: &mut Signal,
    executor: Executor,
) -> Result<FixedRateRun, String> {
    const GROUP: &str = "capacity";
    let slots: Vec<String> = (0..trial.max_in_flight)
        .map(|slot| format!("slot-{slot}"))
        .collect();
    let plan = Plan {
        workload_version: 1,
        actors: slots
            .iter()
            .map(|slot| (slot.clone(), Actor::default()))
            .collect(),
        requests: BTreeMap::from([(trial.operation.to_owned(), trial.request.clone())]),
        groups: BTreeMap::from([(
            GROUP.to_owned(),
            Group {
                actors: slots.clone(),
                max_in_flight: trial.max_in_flight,
                requests: vec![trial.operation.to_owned()],
                sequence: Vec::new(),
                interchangeable_actors: true,
            },
        )]),
        phases: vec![Phase {
            name: "trial".into(),
            duration_ms: trial.duration_ms,
            rates: BTreeMap::from([(GROUP.to_owned(), Rate::per_sec(trial.rate))]),
        }],
        setup: Vec::new(),
        max_in_flight: trial.max_in_flight,
        timeout_ms: trial.timeout_ms,
        max_start_lag_ms: trial.max_start_lag_ms,
        drain_timeout_ms: trial.timeout_ms + FIXED_RATE_DRAIN_MARGIN_MS,
        thresholds: Vec::new(),
        evidence: EvidenceOptions {
            max_records: 0,
            max_bytes: 0,
        },
    };
    validate(&plan)?;
    let prepared: Prepared = slots
        .iter()
        .map(|slot| {
            (
                (slot.clone(), trial.operation.to_owned()),
                trial.prepared.clone(),
            )
        })
        .collect();
    let engine = Engine {
        plan: &plan,
        prepared: &prepared,
        client,
        executor,
    };
    let recorder = Recorder::new(Instant::now(), ReportChecks::default(), &plan.evidence);
    let run = drive(&engine, signal, recorder, false, false).await?;
    let mut total = Metrics::new();
    for metrics in run.recorder.metrics.values() {
        total.merge(metrics);
    }
    let mut counts = total.counts;
    counts.reasons.remove("passed");
    Ok(FixedRateRun {
        offered: counts.offered,
        completed: counts.completed,
        passed: counts.passed,
        cancelled: counts.cancelled,
        unsent: counts.unsent,
        reasons: counts.reasons,
        by_status: counts.by_status,
        no_status: counts.no_status,
        latency: total.latency,
        latency_max_us: total.latency_max_us,
        success_latency: total.success_latency,
        success_max_us: total.success_max_us,
        peak_in_flight: run.recorder.in_flight.peak.load(Relaxed),
        elapsed: run.elapsed,
        interrupted: run.interrupted,
        signal_failed: run.signal_failed,
    })
}

fn planned_requests(plan: &Plan) -> u64 {
    cursors(plan)
        .iter()
        .map(|cursor| cursor.total * plan.groups[&cursor.group].sequence.len().max(1) as u64)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn plan() -> Plan {
        serde_json::from_value(json!({"workload_version":1,"actors":{"a":{}},"requests":{"read":{"method":"GET","path":"/ok"}},
            "groups":{"load":{"actors":["a"],"max_in_flight":1,"requests":["read"]}},
            "phases":[{"name":"normal","duration_ms":60_000,"rates":{"load":10}}]})).unwrap()
    }

    #[test]
    fn integer_arrivals_are_fixed_and_exclude_window_end() {
        let plan = plan();
        validate(&plan).unwrap();
        let mut cursors = cursors(&plan);
        let cursor = &mut cursors[0];
        assert_eq!(cursor.total, 600);
        assert_eq!(cursor.offset_ns(), 0);
        cursor.next = 599;
        assert_eq!(cursor.offset_ns(), 59_900_000_000);
        assert_eq!(offers(1, 1), 1);
        assert_eq!(offers(1000, 3), 3);
    }

    #[test]
    fn mix_counts_and_sequence_children_are_exact() {
        let mut plan = plan();
        let group = plan.groups.get_mut("load").unwrap();
        group.requests = vec!["read".into(); 3];
        let origin = Instant::now();
        let mut recorder =
            Recorder::new(origin, ReportChecks::default(), &EvidenceOptions::default());
        initialize_metrics(&plan, &cursors(&plan), &mut recorder);
        assert_eq!(
            recorder
                .metrics
                .values()
                .map(|metrics| metrics.counts.offered)
                .sum::<u64>(),
            600
        );
    }

    #[test]
    fn evidence_stays_bounded_and_reports_every_drop() {
        let mut capture = Capture::new(&EvidenceOptions {
            max_records: 2,
            max_bytes: 1024,
        });
        for _ in 0..5 {
            capture.record(json!({"outcome":"unsent"}));
        }
        let report = capture.json(false);
        assert_eq!(report["captured_records"], 2);
        assert_eq!(report["dropped_records"], 3);
        assert_eq!(report["complete"], false);
        let mut capture = Capture::new(&EvidenceOptions {
            max_records: 100,
            max_bytes: 2,
        });
        capture.record(json!({"outcome":"passed"}));
        assert_eq!(capture.records.len(), 0);
        assert_eq!(capture.dropped, 1);
    }

    #[test]
    fn cancelling_a_million_offers_without_capture_materializes_no_events() {
        let mut plan = plan();
        let request = plan.requests["read"].clone();
        plan.requests.insert("second".into(), request.clone());
        plan.requests.insert("third".into(), request);
        plan.groups.get_mut("load").unwrap().requests =
            vec!["read".into(), "second".into(), "third".into()];
        plan.phases[0].duration_ms = 500_000;
        plan.phases[0]
            .rates
            .insert("load".into(), Rate::per_sec(MAX_RATE));
        plan.evidence = EvidenceOptions {
            max_records: 0,
            max_bytes: 0,
        };
        validate(&plan).unwrap();
        let origin = Instant::now();
        let mut recorder = Recorder::new(origin, ReportChecks::default(), &plan.evidence);
        let mut cursors = cursors(&plan);
        initialize_metrics(&plan, &cursors, &mut recorder);
        assert_eq!(
            recorder.bulk_unsent(&plan, &mut cursors[0], "run_cancelled"),
            0
        );
        assert_eq!(recorder.capture.dropped, 1_000_000);
        assert_eq!(recorder.capture.records.len(), 0);
        assert_eq!(recorder.next_request, 1_000_000);
        assert_eq!(cursors[0].next, 1_000_000);
        let mut aggregate = Metrics::new();
        for metrics in recorder.metrics.values() {
            aggregate.merge(metrics);
        }
        assert_eq!(aggregate.counts.offered, 1_000_000);
        assert_eq!(aggregate.counts.unsent, 1_000_000);
        assert_eq!(aggregate.counts.started, 0);
        for (id, expected) in [("read", 333_334), ("second", 333_333), ("third", 333_333)] {
            let counts = &recorder.metrics[&(id.into(), "load".into(), "normal".into())].counts;
            assert_eq!(counts.unsent, expected);
            assert_eq!(counts.reasons["run_cancelled"], expected);
        }
    }

    #[test]
    fn bulk_cancellation_preserves_partial_cycles_and_only_materializes_retained_prefix() {
        let mut plan = plan();
        plan.requests
            .insert("second".into(), plan.requests["read"].clone());
        plan.groups.get_mut("load").unwrap().requests =
            vec!["read".into(), "second".into(), "read".into()];
        plan.phases[0].duration_ms = 1000;
        let origin = Instant::now();
        let mut recorder = Recorder::new(
            origin,
            ReportChecks::default(),
            &EvidenceOptions {
                max_records: 3,
                max_bytes: 4096,
            },
        );
        let mut cursor = cursors(&plan).remove(0);
        cursor.next = 4;
        assert_eq!(recorder.bulk_unsent(&plan, &mut cursor, "run_cancelled"), 3);
        assert_eq!(recorder.capture.records.len(), 3);
        assert_eq!(recorder.capture.dropped, 3);
        assert_eq!(recorder.next_request, 6);
        assert_eq!(recorder.capture.records[0]["operation"], "second");
        assert_eq!(recorder.capture.records[0]["scheduled_ms"], 400.0);
        assert_eq!(
            recorder.metrics[&("read".into(), "load".into(), "normal".into())]
                .counts
                .unsent,
            4
        );
        assert_eq!(
            recorder.metrics[&("second".into(), "load".into(), "normal".into())]
                .counts
                .unsent,
            2
        );
    }

    #[test]
    fn bulk_sequence_cancellation_counts_every_child_and_repeated_operation() {
        let mut plan = plan();
        let group = plan.groups.get_mut("load").unwrap();
        group.requests.clear();
        group.sequence = vec![
            Step {
                request: "read".into(),
                replay_of: None,
            },
            Step {
                request: "read".into(),
                replay_of: None,
            },
        ];
        let origin = Instant::now();
        let mut recorder = Recorder::new(
            origin,
            ReportChecks::default(),
            &EvidenceOptions {
                max_records: 1,
                max_bytes: 4096,
            },
        );
        let mut cursor = cursors(&plan).remove(0);
        cursor.next = 1;
        assert_eq!(recorder.bulk_unsent(&plan, &mut cursor, "run_cancelled"), 1);
        assert_eq!(
            recorder.metrics[&("read".into(), "load".into(), "normal".into())]
                .counts
                .unsent,
            1198
        );
        assert_eq!(recorder.capture.dropped, 1197);
        assert_eq!(recorder.next_request, 1198);
        assert_eq!(recorder.capture.records[0]["sequence_id"], "normal.load.1");
    }

    #[test]
    fn threshold_equality_passes_and_insufficient_samples_fail() {
        let threshold: Threshold =
            serde_json::from_value(json!({"metric":"error_rate","maximum":0.25,"min_samples":4}))
                .unwrap();
        let mut metrics = Metrics::new();
        metrics.counts.completed = 4;
        metrics.counts.failed = 1;
        assert_eq!(evaluate(&threshold, &metrics)["passed"], true);
        metrics.counts.failed = 2;
        assert_eq!(evaluate(&threshold, &metrics)["passed"], false);
        metrics.counts.completed = 3;
        assert_eq!(
            evaluate(&threshold, &metrics)["reason"],
            "insufficient_samples"
        );
    }

    #[test]
    fn independent_groups_require_reserved_capacity_and_distinct_actors() {
        let mut plan = plan();
        plan.groups.insert(
            "canary".into(),
            Group {
                actors: vec!["a".into()],
                max_in_flight: 1,
                requests: vec!["read".into()],
                sequence: vec![],
                interchangeable_actors: false,
            },
        );
        assert_eq!(
            validate(&plan).unwrap_err(),
            "actors_must_belong_to_one_group: actor \"a\" is in groups \"canary\" and \"load\"; \
             each actor belongs to one group"
        );
        plan.actors.insert("b".into(), Actor::default());
        plan.groups.get_mut("canary").unwrap().actors = vec!["b".into()];
        plan.max_in_flight = 1;
        assert_eq!(
            validate(&plan).unwrap_err(),
            "group_reservations_exceed_global_capacity: the groups' max_in_flight values add up \
             to 2, above the plan's max_in_flight of 1"
        );
        plan.max_in_flight = 2;
        validate(&plan).unwrap();
    }

    #[test]
    fn replay_requires_same_request_and_runtime_idempotency_key() {
        let mut plan = plan();
        let group = plan.groups.get_mut("load").unwrap();
        group.requests.clear();
        group.sequence = vec![
            Step {
                request: "read".into(),
                replay_of: None,
            },
            Step {
                request: "read".into(),
                replay_of: Some(0),
            },
        ];
        assert!(validate(&plan).is_err());
        plan.requests.get_mut("read").unwrap().idempotency_key_env = Some("TEST_KEY".into());
        validate(&plan).unwrap();
        plan.groups.get_mut("load").unwrap().sequence[1].replay_of = Some(1);
        assert!(validate(&plan).is_err());
    }

    #[test]
    fn lifecycle_counts_reconcile_for_completed_cancelled_and_unsent() {
        let mut counts = Counts {
            offered: 10,
            started: 7,
            completed: 5,
            passed: 4,
            failed: 1,
            cancelled: 2,
            unsent: 3,
            ..Counts::default()
        };
        assert_eq!(counts.offered, counts.started + counts.unsent);
        assert_eq!(counts.started, counts.completed + counts.cancelled);
        assert_eq!(counts.completed, counts.passed + counts.failed);
        assert_eq!(counts.json()["in_flight"], 0);
        counts.merge(&Counts::default());
        assert_eq!(counts.json()["offered"], 10);
    }

    fn write_new_plan(path: &std::path::Path, value: &Value) -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new();
        file.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            file.mode(0o600);
        }
        // create_new refuses both existing files and symlinks atomically.
        let file = file.open(path)?;
        serde_json::to_writer(file, value).map_err(std::io::Error::other)
    }

    fn options(value: Value) -> Options {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
        let root = target.join("workload-unit-fixtures");
        let mut directory = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        for parent in [&target, &root] {
            directory.recursive(true).create(parent).unwrap();
            let metadata = std::fs::symlink_metadata(parent).unwrap();
            assert!(metadata.is_dir(), "fixture parent must be a real directory");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(metadata.permissions().mode() & 0o022, 0);
            }
        }
        for _ in 0..64 {
            let path = root.join(format!(
                "rusta-workload-unit-{}-{}.json",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match write_new_plan(&path, &value) {
                Ok(()) => {
                    return Options {
                        plan: path,
                        execute: true,
                        base_url: Some(Url::parse("http://127.0.0.1:1").unwrap()),
                        operations: vec!["read".into()],
                        report_checks: vec![],
                        require_checks: false,
                        allow_writes: false,
                        run_id: "run-unit-test".into(),
                    };
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create unit-test plan: {error}"),
            }
        }
        panic!("cannot reserve a new unit-test plan filename");
    }

    #[test]
    fn unit_plan_creation_preserves_preexisting_files_and_symlinks() {
        let options = options(minimal_value());
        let path = options.plan;
        assert_eq!(
            path.parent().unwrap(),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/workload-unit-fixtures")
        );
        let original = std::fs::read(&path).unwrap();
        assert_eq!(
            write_new_plan(&path, &json!({"replacement":true}))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
                0
            );
            let symlink = path.with_extension("symlink.json");
            std::os::unix::fs::symlink(&path, &symlink).unwrap();
            assert_eq!(
                write_new_plan(&symlink, &json!({"replacement":true}))
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::AlreadyExists
            );
            assert_eq!(std::fs::read(&path).unwrap(), original);
            std::fs::remove_file(symlink).unwrap();
        }
        std::fs::remove_file(path).unwrap();
    }

    fn fake_http(group: String, _client: Client, _request: Arc<PreparedRequest>) -> ExecuteFuture {
        Box::pin(async move {
            let delay = match group.as_str() {
                "bulk" => 250,
                "canary" => 1,
                "sequence" => 150,
                "slow" => 1000,
                _ => 10,
            };
            tokio::time::sleep(Duration::from_millis(delay)).await;
            Outcome {
                passed: true,
                status: Some(200),
                reason: "passed",
                response_complete: true,
            }
        })
    }

    fn failing_http(
        _group: String,
        _client: Client,
        _request: Arc<PreparedRequest>,
    ) -> ExecuteFuture {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(1)).await;
            Outcome {
                passed: false,
                status: Some(500),
                reason: "unexpected_status",
                response_complete: true,
            }
        })
    }

    /// A complete response whose fields are not the expected ones.
    fn mismatching_http(
        group: String,
        client: Client,
        request: Arc<PreparedRequest>,
    ) -> ExecuteFuture {
        Box::pin(async move {
            Outcome {
                status: Some(200),
                reason: workload_http::FIELD_MISMATCH,
                ..failing_http(group, client, request).await
            }
        })
    }

    static COUNTED_ATTEMPTS: AtomicU64 = AtomicU64::new(0);

    fn counted_http(
        _group: String,
        _client: Client,
        _request: Arc<PreparedRequest>,
    ) -> ExecuteFuture {
        COUNTED_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(5)).await;
            Outcome {
                passed: true,
                status: Some(200),
                reason: "passed",
                response_complete: true,
            }
        })
    }

    fn instant_http(
        _group: String,
        _client: Client,
        _request: Arc<PreparedRequest>,
    ) -> ExecuteFuture {
        Box::pin(async move {
            Outcome {
                passed: true,
                status: Some(200),
                reason: "passed",
                response_complete: true,
            }
        })
    }

    /// Real time, not paused: late timer wake-ups and runtime pauses happen
    /// here as they do in a run. Only the HTTP call is replaced. A host stall
    /// longer than the allowance can still skip offers, so the test allows
    /// three attempts. The removed supersede rule lost about a fifth of the
    /// offers at this rate in every attempt.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn accepted_rate_ceiling_starts_every_offer_in_real_time() {
        let mut value = minimal_value();
        let actors: Vec<_> = (0..128).map(|index| format!("a{index}")).collect();
        value["actors"] = actors
            .iter()
            .map(|name| (name.clone(), json!({})))
            .collect();
        value["groups"]["load"] = json!({"actors":actors,"max_in_flight":128,"requests":["read"]});
        value["max_in_flight"] = json!(128);
        value["phases"] = json!([{"name":"ceiling","duration_ms":1000,"rates":{"load":MAX_RATE}}]);
        value["evidence"] = json!({"max_records":0,"max_bytes":0});
        let mut attempts = Vec::new();
        for _ in 0..3 {
            let options = options(value.clone());
            let path = options.plan.clone();
            let report = run_with_executor(options, instant_http).await.unwrap();
            std::fs::remove_file(path).unwrap();
            let counts = report["counts"].clone();
            assert_eq!(counts["offered"], u64::from(MAX_RATE), "{counts}");
            if counts["started"] == counts["offered"] && counts["unsent"] == 0 {
                if !attempts.is_empty() {
                    // Only visible with --nocapture, as when checking it locally.
                    eprintln!("the ceiling test passed after failed attempts: {attempts:?}");
                }
                return;
            }
            attempts.push(counts);
        }
        panic!("no attempt started every offer: {attempts:?}");
    }

    static SLOW_FIRST_ATTEMPTS: AtomicU64 = AtomicU64::new(0);

    fn slow_first_http(
        _group: String,
        _client: Client,
        _request: Arc<PreparedRequest>,
    ) -> ExecuteFuture {
        let slow = SLOW_FIRST_ATTEMPTS.fetch_add(1, Ordering::Relaxed) == 0;
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(if slow { 250 } else { 10 })).await;
            Outcome {
                passed: true,
                status: Some(200),
                reason: "passed",
                response_complete: true,
            }
        })
    }

    /// One capacity trial of `GET /ready` with two client slots and a 20 ms
    /// allowance.
    async fn ready_trial(
        rate: u32,
        duration_ms: u64,
        timeout_ms: u64,
        mut signal: Signal,
        executor: Executor,
    ) -> FixedRateRun {
        let request: RequestSpec =
            serde_json::from_value(json!({"method":"GET","path":"/ready"})).unwrap();
        let prepared = Arc::new(
            workload_http::prepare(
                &Url::parse("http://preview.invalid/").unwrap(),
                &Actor::default().bind(false).unwrap(),
                &request,
                std::path::Path::new("."),
                false,
            )
            .unwrap(),
        );
        fixed_rate_with_executor(
            FixedRate {
                operation: "ready",
                request: &request,
                prepared: &prepared,
                duration_ms,
                rate,
                max_in_flight: 2,
                timeout_ms,
                max_start_lag_ms: 20,
            },
            &workload_http::client(timeout_ms).unwrap(),
            &mut signal,
            executor,
        )
        .await
        .unwrap()
    }

    fn no_interrupt() -> Signal {
        Box::pin(std::future::pending())
    }

    fn interrupt_after(ms: u64) -> Signal {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            Ok(())
        })
    }

    fn stuck_http(
        _group: String,
        _client: Client,
        _request: Arc<PreparedRequest>,
    ) -> ExecuteFuture {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Outcome {
                passed: true,
                status: Some(200),
                reason: "passed",
                response_complete: true,
            }
        })
    }

    #[tokio::test(start_paused = true)]
    async fn capacity_trials_run_on_the_workload_engine_with_interchangeable_slots() {
        // Offers at 0, 100 and 200 ms. The first holds slot-0 until 250 ms, so
        // round-robin would refuse the third; any free slot takes it instead.
        let run = ready_trial(10, 300, 1000, no_interrupt(), slow_first_http).await;
        assert_eq!(
            (run.offered, run.completed, run.passed, run.unsent),
            (3, 3, 3, 0)
        );
        assert_eq!((run.cancelled, run.no_status), (0, 0));
        assert!(run.reasons.is_empty(), "{:?}", run.reasons);
        assert_eq!(run.by_status, BTreeMap::from([(200, 3)]));
        assert_eq!(run.success_latency.len(), 3);
        assert_eq!(run.success_max_us, 250_000);
        assert_eq!(run.latency_max_us, 250_000);
        assert_eq!(run.peak_in_flight, 2);
        assert_eq!(run.elapsed, Duration::from_millis(300));
        assert!(!run.interrupted && !run.signal_failed);
    }

    #[tokio::test(start_paused = true)]
    async fn capacity_trial_interrupt_stops_admission_and_leaves_later_offers_unsent() {
        // Offers every 100 ms take 10 ms each, so two finish before 150 ms.
        let run = ready_trial(10, 1000, 1000, interrupt_after(150), fake_http).await;
        assert_eq!(
            (run.offered, run.completed, run.passed, run.cancelled),
            (10, 2, 2, 0)
        );
        assert_eq!(run.unsent, 8);
        assert_eq!(run.reasons, BTreeMap::from([("run_cancelled".into(), 8)]));
        assert!(run.interrupted && !run.signal_failed);
        assert_eq!(run.elapsed, Duration::from_millis(150));
    }

    #[tokio::test(start_paused = true)]
    async fn capacity_trial_without_an_interrupt_handler_sends_nothing() {
        let signal: Signal = Box::pin(async { Err(std::io::Error::other("no handler")) });
        let run = ready_trial(10, 1000, 1000, signal, fake_http).await;
        assert_eq!((run.offered, run.completed, run.unsent), (10, 0, 10));
        assert!(run.interrupted && run.signal_failed);
    }

    #[tokio::test(start_paused = true)]
    async fn capacity_drain_cancels_at_its_bound_and_an_interrupt_cannot_extend_it() {
        // One offer at 0 ms that never answers. The window ends at 100 ms and
        // the drain bound, a 50 ms timeout plus the margin, at 1,150 ms. An
        // interrupt at 500 ms would otherwise restart it and end at 1,550 ms.
        for interrupt in [None, Some(500)] {
            let signal = interrupt.map_or_else(no_interrupt, interrupt_after);
            let run = ready_trial(10, 100, 50, signal, stuck_http).await;
            assert_eq!(
                (run.offered, run.completed, run.cancelled, run.unsent),
                (1, 0, 1, 0),
                "{interrupt:?}"
            );
            assert_eq!(run.elapsed, Duration::from_millis(1150), "{interrupt:?}");
            assert_eq!(run.interrupted, interrupt.is_some());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_tick_starts_every_offer_still_within_the_allowance() {
        // The removed supersede rule skipped every due offer except the newest,
        // so one 10 ms pause at 1,000/s lost nine offers. Past the default
        // 20 ms allowance, offers are still skipped.
        let mut value = minimal_value();
        let actors: Vec<_> = (0..64).map(|index| format!("a{index}")).collect();
        value["actors"] = actors
            .iter()
            .map(|name| (name.clone(), json!({})))
            .collect();
        value["groups"]["load"] = json!({"actors":actors,"max_in_flight":64,"requests":["read"]});
        value["max_in_flight"] = json!(64);
        value["phases"] = json!([{"name":"late_tick","duration_ms":100,"rates":{"load":1000}}]);
        for (pause_ms, late) in [(10, 0), (30, 9)] {
            let options = options(value.clone());
            let path = options.plan.clone();
            let handle = tokio::spawn(run_with_executor(options, fake_http));
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_millis(pause_ms)).await;
            let report = handle.await.unwrap().unwrap();
            std::fs::remove_file(path).unwrap();
            let counts = &report["counts"];
            assert_eq!(counts["offered"], 100, "{counts}");
            assert_eq!(counts["started"], 100 - late, "{counts}");
            assert_eq!(counts["unsent"], late, "{counts}");
            assert_eq!(
                counts["reasons"]["scheduler_late"].as_u64().unwrap_or(0),
                late,
                "{counts}"
            );
        }
    }

    /// Spawn a run, let it reach its timers, then stop its clock for `pause`.
    /// A zero `settle` yields once, so only the offer at 0 ms is dispatched
    /// before the pause; otherwise every offer due before `settle` is
    /// dispatched on time first.
    async fn run_with_pause(value: &Value, settle: Duration, pause: Duration) -> Value {
        let options = options(value.clone());
        let path = options.plan.clone();
        let handle = tokio::spawn(run_with_executor(options, fake_http));
        if settle.is_zero() {
            tokio::task::yield_now().await;
        } else {
            tokio::time::sleep(settle).await;
        }
        tokio::time::advance(pause).await;
        let report = handle.await.unwrap().unwrap();
        std::fs::remove_file(path).unwrap();
        report
    }

    #[tokio::test(start_paused = true)]
    async fn refusals_during_catch_up_are_scheduler_late_and_on_time_refusals_stay_capacity() {
        // Four slots, each held for 1,000 ms, so no slot frees in the window.
        let mut value = minimal_value();
        let actors: Vec<_> = (0..4).map(|index| format!("a{index}")).collect();
        value["actors"] = actors
            .iter()
            .map(|name| (name.clone(), json!({})))
            .collect();
        value["groups"] = json!({"slow":{"actors":actors,"max_in_flight":4,"requests":["read"]}});
        value["max_in_flight"] = json!(4);
        value["max_start_lag_ms"] = json!(200);
        value["drain_timeout_ms"] = json!(2000);
        value["phases"] = json!([{"name":"catch_up","duration_ms":300,"rates":{"slow":1000}}]);
        let ms = Duration::from_millis;
        // 1. A 150 ms pause after the first offer: offers 1-3 start up to
        //    149 ms late and take the free slots, so 4-150 are refused because
        //    of the pause, including the newest ones whose own lag is under
        //    5 ms. Offers 151-299 are refused on time.
        // 2. No pause: every refusal is on time.
        // 3. The slots fill on time, then the same pause: the catch-up starts
        //    nothing, so its refusals would have happened on time too.
        for (case, settle, pause, late, capacity, max_lag_ms) in [
            (1, ms(0), ms(150), 147, 149, 149.0),
            (2, ms(0), ms(0), 0, 296, 0.0),
            (3, Duration::from_micros(3500), ms(150), 0, 296, 0.0),
        ] {
            let report = run_with_pause(&value, settle, pause).await;
            let counts = &report["counts"];
            let reason = |name: &str| counts["reasons"][name].as_u64().unwrap_or(0);
            // The slots stay full on time too, so the target is judged.
            assert_eq!(report["verdict"], "fail", "case {case}");
            assert_eq!(
                (counts["offered"].as_u64(), counts["started"].as_u64()),
                (Some(300), Some(4)),
                "case {case}: {counts}"
            );
            assert_eq!(
                (
                    reason("scheduler_late"),
                    reason("capacity"),
                    reason("actor_busy")
                ),
                (late, capacity, 0),
                "case {case}: {counts}"
            );
            let lag = report["metrics"]["start_lag"]["max_ms"].as_f64().unwrap();
            assert!(
                (max_lag_ms..=max_lag_ms + 1.0).contains(&lag),
                "case {case}: {lag}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_actor_refusal_during_catch_up_is_scheduler_late() {
        // Four actors in turn and four slots, each request held 1,000 ms, one
        // offer every 10 ms. After a 150 ms pause, offers 1-5 are past the
        // 100 ms allowance, and offers 6, 7 and 9 start late on free actors.
        // Offer 8 finds its actor busy (a0, held by offer 0) with a slot
        // still free, and offers 10-15 find no slot. Offers 16-59 come on time.
        let mut value = minimal_value();
        let actors: Vec<_> = (0..4).map(|index| format!("a{index}")).collect();
        value["actors"] = actors
            .iter()
            .map(|name| (name.clone(), json!({})))
            .collect();
        value["groups"] = json!({"slow":{"actors":actors,"max_in_flight":4,"requests":["read"]}});
        value["max_in_flight"] = json!(4);
        value["max_start_lag_ms"] = json!(100);
        value["drain_timeout_ms"] = json!(2000);
        value["phases"] = json!([{"name":"actors","duration_ms":600,"rates":{"slow":100}}]);
        let report =
            run_with_pause(&value, Duration::from_millis(5), Duration::from_millis(150)).await;
        let counts = &report["counts"];
        let reason = |name: &str| counts["reasons"][name].as_u64().unwrap_or(0);
        assert_eq!(
            (counts["offered"].as_u64(), counts["started"].as_u64()),
            (Some(60), Some(4)),
            "{counts}"
        );
        assert_eq!(
            (
                reason("scheduler_late"),
                reason("capacity"),
                reason("actor_busy")
            ),
            (12, 44, 0),
            "{counts}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_generator_leaves_the_run_inconclusive_not_failed() {
        // Two slots and a target that answers in 1 ms, one offer every 20 ms.
        // A 150 ms pause after the first offer makes offers 1-7 overdue:
        // offers 1 and 2 take the free slots, and 3-7 are refused only
        // because the catch-up burst took them. Every later offer finds a
        // free slot, so the target never refused or failed anything.
        let mut value = minimal_value();
        value["actors"] = json!({"c0":{},"c1":{}});
        value["groups"] =
            json!({"canary":{"actors":["c0","c1"],"max_in_flight":2,"requests":["read"]}});
        value["max_in_flight"] = json!(2);
        value["max_start_lag_ms"] = json!(200);
        value["phases"] = json!([{"name":"stall","duration_ms":300,"rates":{"canary":50}}]);
        let report = run_with_pause(&value, Duration::ZERO, Duration::from_millis(150)).await;
        let counts = &report["counts"];
        assert_eq!(
            (
                counts["offered"].as_u64(),
                counts["started"].as_u64(),
                counts["failed"].as_u64()
            ),
            (Some(15), Some(10), Some(0)),
            "{counts}"
        );
        assert_eq!(counts["reasons"]["scheduler_late"], 5, "{counts}");
        assert_eq!(counts["reasons"].get("capacity"), None, "{counts}");
        assert_eq!(counts["reasons"].get("actor_busy"), None, "{counts}");
        assert_eq!(report["passed"], false);
        assert_eq!(report["verdict"], "inconclusive");
        assert_eq!(report["generator"]["scheduler_late_unsent"], 5);
    }

    #[tokio::test(start_paused = true)]
    async fn a_catch_up_in_one_group_does_not_relabel_refusals_in_another() {
        // Both groups offer every 10 ms. The slow group's four slots fill on
        // time and stay held; the canary answers in 1 ms. After a 150 ms
        // pause the canary starts its 15 overdue offers, which cannot take the
        // slow group's reserved slots, so the slow group's refusals stay
        // capacity.
        let mut value = minimal_value();
        let slow: Vec<_> = (0..4).map(|index| format!("s{index}")).collect();
        let canary: Vec<_> = (0..16).map(|index| format!("c{index}")).collect();
        value["actors"] = slow
            .iter()
            .chain(&canary)
            .map(|name| (name.clone(), json!({})))
            .collect();
        value["groups"] = json!({"slow":{"actors":slow,"max_in_flight":4,"requests":["read"]},
            "canary":{"actors":canary,"max_in_flight":16,"requests":["read"]}});
        value["max_in_flight"] = json!(20);
        value["max_start_lag_ms"] = json!(200);
        value["drain_timeout_ms"] = json!(2000);
        value["phases"] =
            json!([{"name":"two_groups","duration_ms":300,"rates":{"slow":100,"canary":100}}]);
        let report = run_with_pause(
            &value,
            Duration::from_millis(45),
            Duration::from_millis(150),
        )
        .await;
        let counts = &report["counts"];
        assert_eq!(
            (counts["offered"].as_u64(), counts["started"].as_u64()),
            (Some(60), Some(34)),
            "{counts}"
        );
        assert_eq!(counts["reasons"]["capacity"], 26, "{counts}");
        assert_eq!(counts["reasons"].get("scheduler_late"), None, "{counts}");
        let lag = report["metrics"]["start_lag"]["max_ms"].as_f64().unwrap();
        assert!((145.0..=146.0).contains(&lag), "{lag}");
    }

    #[test]
    fn rates_above_the_accepted_ceiling_are_rejected() {
        let mut plan = plan();
        plan.phases[0]
            .rates
            .insert("load".into(), Rate::per_sec(MAX_RATE));
        validate(&plan).unwrap();
        plan.phases[0]
            .rates
            .insert("load".into(), Rate::per_sec(MAX_RATE + 1));
        assert_eq!(
            validate(&plan).unwrap_err(),
            format!(
                "workload_rate_limit: phases[0].rates.load must be {}",
                rates::RATE_RULE
            )
        );
        // Fractions below one arrival per second are accepted.
        plan.phases[0]
            .rates
            .insert("load".into(), Rate::from_f64(0.25).unwrap());
        validate(&plan).unwrap();
    }

    #[test]
    fn the_start_lag_allowance_is_one_to_sixty_thousand_ms() {
        let mut plan = plan();
        for (allowance, accepted) in [(0, false), (1, true), (60_000, true), (60_001, false)] {
            plan.max_start_lag_ms = allowance;
            assert_eq!(
                validate(&plan).err(),
                (!accepted).then(|| {
                    "workload_configuration_limit: max_start_lag_ms must be from 1 to 60000"
                        .to_owned()
                }),
                "{allowance}"
            );
        }
    }

    fn minimal_value() -> Value {
        json!({"workload_version":1,"actors":{"a":{}},"requests":{"read":{"method":"GET","path":"/synthetic"}},
            "groups":{"load":{"actors":["a"],"max_in_flight":1,"requests":["read"]}},
            "phases":[{"name":"normal","duration_ms":1000,"rates":{"load":10}}]})
    }

    #[tokio::test]
    async fn preview_readiness_requires_every_referenced_operation_but_not_unused_specs() {
        let mut value = minimal_value();
        value["requests"]["unused_write"] = json!({"method":"DELETE","path":"/unselected"});
        for selected in [false, true] {
            let mut options = options(value.clone());
            let path = options.plan.clone();
            options.execute = false;
            if !selected {
                options.operations.clear();
            }
            let report = run(options).await.unwrap();
            std::fs::remove_file(path).unwrap();
            assert_eq!(report["executed"], false);
            assert_eq!(report["ready"], selected);
            assert_eq!(report["required_operations"], json!(["read"]));
            assert_eq!(
                report["missing_operations"],
                if selected { json!([]) } else { json!(["read"]) }
            );
            assert_eq!(report["requires_write_opt_in"], false);
            assert_eq!(report["runtime_secrets_loaded"], false);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn direct_rate_runs_from_memory_through_the_plan_checks() {
        let direct = |request| Direct {
            request,
            base_url: Url::parse("http://127.0.0.1:1/").unwrap(),
            allow_writes: true,
            rate: Rate::per_sec(10),
            duration_ms: 1000,
            slots: 4,
            timeout_ms: 500,
            run_id: "run-direct-test".into(),
        };
        let mut request = RequestSpec::literal("POST", "/write", vec![("k".into(), "v".into())]);
        request.content_type = Some("application/json".into());
        request.inline_body = Some(b"{}".to_vec());
        let (plan, options) = direct_plan(direct(request)).unwrap();
        assert_eq!(plan.actors.len(), 4);
        assert_eq!(plan.groups["direct"].max_in_flight, 4);
        assert_eq!(plan.max_in_flight, 4);
        assert_eq!(plan.drain_timeout_ms, 500);
        assert_eq!(options.operations, ["direct"]);
        let report = run_plan(plan, options, fake_http).await.unwrap();
        assert_eq!(report["counts"]["offered"], 10);
        assert_eq!(report["counts"]["passed"], 10);
        assert_eq!(report["passed"], true);
        let series = report["series"].as_array().unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0]["request"], "direct");
        assert_eq!(series[0]["group"], "direct");
        assert_eq!(series[0]["phase"], "rate");

        // The engine's own limits still apply to a plan built in memory.
        let mut long = direct(RequestSpec::literal("GET", "/read", Vec::new()));
        long.rate = Rate::per_sec(1_000);
        long.duration_ms = 3_600_000;
        let (plan, options) = direct_plan(long).unwrap();
        assert!(
            run_plan(plan, options, fake_http)
                .await
                .err()
                .unwrap()
                .starts_with("workload_total_limit: the plan offers 3600000 requests")
        );
        // Writes still need the opt-in, and a body file has no directory.
        let mut refused = direct(RequestSpec::literal("POST", "/write", Vec::new()));
        refused.allow_writes = false;
        let (plan, options) = direct_plan(refused).unwrap();
        assert_eq!(
            run_plan(plan, options, fake_http).await.err().unwrap(),
            "write_execution_requires_opt_in"
        );
        let mut file = RequestSpec::literal("POST", "/write", Vec::new());
        file.body_file = Some("body.json".into());
        assert_eq!(
            direct_plan(direct(file)).err().unwrap(),
            "direct_request_cannot_read_body_files"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn scheduler_keeps_canaries_independent_when_bulk_capacity_is_full() {
        let mut value = minimal_value();
        value["actors"] = json!({"a":{},"b":{}});
        value["max_in_flight"] = json!(2);
        value["groups"] = json!({"bulk":{"actors":["a"],"max_in_flight":1,"requests":["read"]},
            "canary":{"actors":["b"],"max_in_flight":1,"requests":["read"]}});
        value["phases"][0]["rates"] = json!({"bulk":10,"canary":10});
        value["thresholds"] = json!([{"metric":"unsent_rate","group":"bulk","maximum":0.6}]);
        let options = options(value);
        let path = options.plan.clone();
        let report = run_with_executor(options, fake_http).await.unwrap();
        std::fs::remove_file(path).unwrap();
        let bulk = report["series"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["group"] == "bulk")
            .unwrap();
        let canary = report["series"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["group"] == "canary")
            .unwrap();
        assert_eq!(bulk["metrics"]["counts"]["offered"], 10);
        assert_eq!(bulk["metrics"]["counts"]["started"], 4);
        assert_eq!(bulk["metrics"]["counts"]["unsent"], 6);
        assert_eq!(canary["metrics"]["counts"]["completed"], 10);
        assert_eq!(canary["metrics"]["counts"]["unsent"], 0);
        assert_eq!(report["counts"]["offered"], 20);
        assert_eq!(report["counts"]["started"], 14);
        assert_eq!(report["counts"]["in_flight"], 0);
        assert_eq!(report["passed"], true);
    }

    #[tokio::test(start_paused = true)]
    async fn scoped_failure_allowance_does_not_cover_another_series() {
        for include_uncovered in [false, true] {
            let mut value = minimal_value();
            value["phases"][0]["duration_ms"] = json!(100);
            value["phases"][0]["rates"] = json!({"load":1});
            value["thresholds"] = json!([{"metric":"error_rate","group":"load","maximum":1.0}]);
            if include_uncovered {
                value["actors"]["b"] = json!({});
                value["groups"]["other"] =
                    json!({"actors":["b"],"max_in_flight":1,"requests":["read"]});
                value["phases"][0]["rates"]["other"] = json!(1);
            }
            let options = options(value);
            let path = options.plan.clone();
            let report = run_with_executor(options, failing_http).await.unwrap();
            std::fs::remove_file(path).unwrap();
            assert_eq!(report["thresholds"][0]["passed"], true);
            assert_eq!(report["passed"], !include_uncovered);
            assert_eq!(
                report["counts"]["failed"],
                if include_uncovered { 2 } else { 1 }
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn overlapping_global_and_scoped_thresholds_must_all_pass() {
        for global_maximum in [0.5, 1.0] {
            let mut value = minimal_value();
            value["phases"][0]["duration_ms"] = json!(100);
            value["phases"][0]["rates"] = json!({"load":1});
            value["thresholds"] = json!([
                {"metric":"error_rate","group":"load","maximum":1.0},
                {"metric":"error_rate","maximum":global_maximum}
            ]);
            let options = options(value);
            let path = options.plan.clone();
            let report = run_with_executor(options, failing_http).await.unwrap();
            std::fs::remove_file(path).unwrap();
            assert_eq!(report["thresholds"][0]["passed"], true);
            assert_eq!(report["thresholds"][1]["passed"], global_maximum == 1.0);
            assert_eq!(report["passed"], global_maximum == 1.0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn acceptance_schedules_600_requests_over_60_seconds_across_three_routes() {
        COUNTED_ATTEMPTS.store(0, Ordering::Relaxed);
        let mut value = minimal_value();
        value["requests"]["second"] = json!({"method":"GET","path":"/second"});
        value["requests"]["third"] = json!({"method":"GET","path":"/third"});
        value["groups"]["load"]["requests"] = json!(["read", "second", "third"]);
        value["phases"][0]["duration_ms"] = json!(60_000);
        value["phases"][0]["rates"] = json!({"load":10});
        let mut options = options(value);
        let path = options.plan.clone();
        options.operations = vec!["read".into(), "second".into(), "third".into()];
        let report = run_with_executor(options, counted_http).await.unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(report["passed"], true);
        assert_eq!(COUNTED_ATTEMPTS.load(Ordering::Relaxed), 600);
        for field in ["offered", "started", "completed", "passed"] {
            assert_eq!(report["counts"][field], 600);
        }
        for field in ["failed", "unsent", "cancelled", "in_flight"] {
            assert_eq!(report["counts"][field], 0);
        }
        assert_eq!(report["series"].as_array().unwrap().len(), 3);
        for series in report["series"].as_array().unwrap() {
            for field in ["offered", "started", "completed"] {
                assert_eq!(series["metrics"]["counts"][field], 200);
            }
        }
        let records = report["evidence"]["records"].as_array().unwrap();
        assert_eq!(records.len(), 600);
        for (index, record) in records.iter().enumerate() {
            let scheduled = record["scheduled_ms"].as_f64().unwrap();
            assert!((scheduled - index as f64 * 100.0).abs() < 0.000_001);
            let started = record["started_ms"].as_f64().unwrap();
            assert!((0.0..=20.0).contains(&(started - scheduled)));
            assert_eq!(record["outcome"], "passed");
        }
        assert!((report["elapsed_secs"].as_f64().unwrap() - 60.0).abs() < 0.001);
        assert_eq!(report["rates"]["offered_per_sec"], 10.0);
        assert_eq!(report["evidence"]["complete"], true);
    }

    #[tokio::test(start_paused = true)]
    async fn admitted_sequence_finishes_during_drain_after_arrivals_close() {
        let mut value = minimal_value();
        value["groups"] = json!({"sequence":{"actors":["a"],"max_in_flight":1,
            "sequence":[{"request":"read"},{"request":"read"}]}});
        value["phases"][0]["duration_ms"] = json!(100);
        value["phases"][0]["rates"] = json!({"sequence":1});
        let options = options(value);
        let path = options.plan.clone();
        let report = run_with_executor(options, fake_http).await.unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(report["passed"], true);
        assert_eq!(report["counts"]["offered"], 2);
        assert_eq!(report["counts"]["completed"], 2);
        assert_eq!(report["counts"]["unsent"], 0);
        assert_eq!(report["sequence_counts"]["completed"], 1);
        assert!(report["elapsed_secs"].as_f64().unwrap() >= 0.300);
        // Each step takes 150 ms, so the whole sequence takes about 300 ms.
        let whole = &report["sequence_latency"];
        assert_eq!(whole["samples"], 1);
        let max = whole["max_ms"].as_f64().unwrap();
        assert!((300.0..305.0).contains(&max), "{whole}");
        let step = &report["series"][0]["metrics"]["latency"];
        assert_eq!(step["samples"], 2);
        assert!(step["max_ms"].as_f64().unwrap() < 155.0, "{step}");
        let series = report["sequence_series"].as_array().unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0]["group"], "sequence");
        assert_eq!(series[0]["phase"], report["phases"][0]["name"]);
        assert_eq!(&series[0]["latency"], whole);
    }

    #[tokio::test(start_paused = true)]
    async fn whole_sequence_times_cover_completed_sequences_by_group_and_phase() {
        let mut value = minimal_value();
        value["actors"] = json!({"a":{},"b":{}});
        value["max_in_flight"] = json!(2);
        value["groups"] = json!({
            "sequence":{"actors":["a"],"max_in_flight":1,
                "sequence":[{"request":"read"},{"request":"read"},{"request":"read"}]},
            "plain":{"actors":["b"],"max_in_flight":1,"requests":["read"]}
        });
        value["phases"] = json!([
            {"name":"first","duration_ms":1000,"rates":{"sequence":2,"plain":1}},
            {"name":"idle","duration_ms":100,"rates":{"plain":1}},
            {"name":"second","duration_ms":1000,"rates":{"sequence":1}}
        ]);
        let options = options(value);
        let path = options.plan.clone();
        let report = run_with_executor(options, fake_http).await.unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(report["passed"], true, "{report}");
        assert_eq!(report["sequence_counts"]["completed"], 3);
        let whole = &report["sequence_latency"];
        assert_eq!(whole["samples"], 3);
        // Three 150 ms steps: about 450 ms per sequence.
        for key in ["p50_ms", "p95_ms", "max_ms"] {
            let value = whole[key].as_f64().unwrap();
            assert!((450.0..460.0).contains(&value), "{key}: {whole}");
        }
        // Only sequence groups appear, one row per phase they run in.
        let series = report["sequence_series"].as_array().unwrap();
        let rows: Vec<_> = series
            .iter()
            .map(|row| {
                (
                    row["group"].as_str().unwrap(),
                    row["phase"].as_str().unwrap(),
                    row["latency"]["samples"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(rows, [("sequence", "first", 2), ("sequence", "second", 1)]);
    }

    #[tokio::test(start_paused = true)]
    async fn phase_end_does_not_shorten_the_start_lag_allowance() {
        for (allowance_ms, starts) in [(100, true), (10, true), (9, false)] {
            for with_next_phase in [false, true] {
                let mut value = minimal_value();
                value["actors"] = json!({"a":{},"b":{}});
                value["max_in_flight"] = json!(2);
                value["groups"]["other"] =
                    json!({"actors":["b"],"max_in_flight":1,"requests":["read"]});
                value["phases"] = json!([
                    {"name":"idle","duration_ms":10,"rates":{}},
                    {"name":"expiring","duration_ms":10,"rates":{"load":1}}
                ]);
                if with_next_phase {
                    value["phases"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"name":"next","duration_ms":100,"rates":{"other":1}}));
                }
                value["max_start_lag_ms"] = json!(allowance_ms);
                let options = options(value);
                let path = options.plan.clone();
                // Register the 10 ms offer timer, then wake it at 20 ms, the
                // end of its phase. Only its 10 ms start lag can make it late.
                let (report, ()) = tokio::join!(
                    biased;
                    run_with_executor(options, fake_http),
                    tokio::time::advance(Duration::from_millis(20)),
                );
                let report = report.unwrap();
                std::fs::remove_file(path).unwrap();

                let offered = 1 + u64::from(with_next_phase);
                let started = u64::from(starts) + u64::from(with_next_phase);
                assert_eq!(report["counts"]["offered"], offered);
                assert_eq!(report["counts"]["started"], started);
                assert_eq!(report["counts"]["completed"], started);
                assert_eq!(report["counts"]["unsent"], offered - started);
                // Nothing the target answered failed: a run that lost its
                // offer to the generator is inconclusive, not failed.
                assert_eq!(
                    report["verdict"],
                    if starts { "pass" } else { "inconclusive" }
                );
                let records = report["evidence"]["records"].as_array().unwrap();
                let record = |phase: &str| {
                    records
                        .iter()
                        .find(|record| record["phase"] == phase)
                        .unwrap()
                };
                let late = record("expiring");
                assert_eq!(late["scheduled_ms"], 10.0);
                if starts {
                    assert_eq!(late["started_ms"], 20.0);
                    assert_eq!(late["outcome"], "passed");
                } else {
                    assert!(late["started_ms"].is_null());
                    assert_eq!(late["reason"], "scheduler_late");
                }
                if with_next_phase {
                    assert_eq!(record("next")["scheduled_ms"], 20.0);
                    assert_eq!(record("next")["outcome"], "passed");
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn generator_losses_are_inconclusive_unless_the_target_also_failed() {
        for (executor, verdict) in [
            (fake_http as Executor, "inconclusive"),
            (failing_http as Executor, "fail"),
        ] {
            let report = run_with_late_start(options(minimal_value()), executor).await;
            let late = report["counts"]["reasons"]["scheduler_late"]
                .as_u64()
                .unwrap();
            assert!(late >= 3);
            assert_eq!(report["passed"], false);
            assert_eq!(report["verdict"], verdict);
            assert_eq!(report["generator"]["limited"], true);
            assert_eq!(report["generator"]["scheduler_late_unsent"], late);
        }
    }

    /// Runs a plan whose first offers are late: the paused clock jumps 350 ms
    /// before the dispatcher wakes for them.
    async fn run_with_late_start(options: Options, executor: Executor) -> Value {
        let path = options.plan.clone();
        let handle = tokio::spawn(run_with_executor(options, executor));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(350)).await;
        let report = handle.await.unwrap().unwrap();
        std::fs::remove_file(path).unwrap();
        report
    }

    #[tokio::test(start_paused = true)]
    async fn thresholds_judge_the_target_only_on_sent_offers() {
        let cases = [
            // A breach on sent offers fails, however few samples it rests on.
            (
                failing_http as Executor,
                "load",
                json!({"metric":"error_rate","maximum":0.01,"min_samples":1000}),
                "fail",
            ),
            // Late offers alone pushed unsent_rate over its maximum.
            (
                fake_http as Executor,
                "load",
                json!({"metric":"unsent_rate","maximum":0.1,"min_samples":10}),
                "inconclusive",
            ),
            // A slow target refuses sent offers for capacity: that is a breach.
            (
                fake_http as Executor,
                "bulk",
                json!({"metric":"unsent_rate","maximum":0.1,"min_samples":10}),
                "fail",
            ),
            // The late offers could have supplied the missing samples.
            (
                fake_http as Executor,
                "load",
                json!({"metric":"p95_ms","maximum":1000.0,"min_samples":10}),
                "inconclusive",
            ),
            // Ten planned offers can never supply eleven samples.
            (
                fake_http as Executor,
                "load",
                json!({"metric":"p95_ms","maximum":1000.0,"min_samples":11}),
                "fail",
            ),
        ];
        for (executor, group, threshold, verdict) in cases {
            let mut value = minimal_value();
            if group == "bulk" {
                // fake_http answers the bulk group in 250 ms, so its one slot is busy.
                value["groups"] =
                    json!({"bulk":{"actors":["a"],"max_in_flight":1,"requests":["read"]}});
                value["phases"][0]["rates"] = json!({"bulk":10});
            }
            value["thresholds"] = json!([threshold]);
            let report = run_with_late_start(options(value), executor).await;
            let reasons = &report["counts"]["reasons"];
            assert_eq!(reasons["scheduler_late"], 3, "{reasons}");
            if group == "bulk" {
                assert_eq!(reasons["capacity"], 4, "{reasons}");
            }
            assert_eq!(report["passed"], false);
            assert_eq!(
                report["verdict"], verdict,
                "{threshold} {}",
                report["thresholds"]
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_required_check_is_excused_only_if_all_its_own_offers_were_late() {
        // A group's first offer is sent on time, and its other two are late.
        let sequence = json!([{"request":"read"},{"request":"list"}]);
        let cases: [(Executor, Value, &str, &str); 7] = [
            // The target was never asked for the list, only for a read.
            (
                fake_http,
                json!({"actors":["a"],"requests":["read","list"]}),
                "a/list",
                "inconclusive",
            ),
            // It rejected actor b, and never heard from actor a.
            (
                failing_http,
                json!({"actors":["b","a"],"sequence":sequence}),
                "a/list",
                "inconclusive",
            ),
            // It rejected actor a. Later offers of the same check were late.
            (
                failing_http,
                json!({"actors":["a"],"requests":["read"]}),
                "a/read",
                "fail",
            ),
            // The same, but the late offers are those of other actors.
            (
                failing_http,
                json!({"actors":["a","b","c"],"requests":["read"]}),
                "a/read",
                "fail",
            ),
            // It failed the first step, so the second one was not sent.
            (
                failing_http,
                json!({"actors":["a"],"sequence":sequence}),
                "a/list",
                "fail",
            ),
            // A mismatch fails the run, however many other offers were late.
            (
                mismatching_http,
                json!({"actors":["a"],"requests":["read"]}),
                "a/read",
                "fail",
            ),
            // The plan never offers this pair, so nothing late could measure it.
            (
                fake_http,
                json!({"actors":["a","b"],"requests":["read","list"]}),
                "a/list",
                "fail",
            ),
        ];
        for (executor, group, check, verdict) in cases {
            let mut value = minimal_value();
            // Field checks need a fixture. Cargo sets this variable for every
            // test it runs, and a version's major number is valid JSON.
            let actor =
                json!({"fixtures":{"id":{"env":"CARGO_PKG_VERSION_MAJOR","type":"integer"}}});
            value["actors"] = json!({"a":actor,"b":actor,"c":actor});
            value["requests"]["read"]["expect_fields"] =
                json!([{"pointer":"/id","equals":{"fixture":"id"}}]);
            value["requests"]["list"] = value["requests"]["read"].clone();
            value["groups"]["load"] = group;
            value["groups"]["load"]["max_in_flight"] = json!(1);
            value["phases"][0]["duration_ms"] = json!(300);
            value["thresholds"] =
                json!([{"metric":"error_rate","maximum":1},{"metric":"unsent_rate","maximum":1}]);
            // The thresholds allow every loss, so the same run passes when the
            // check is only reported.
            for (require_checks, verdict) in [(false, "pass"), (true, verdict)] {
                let mut options = options(value.clone());
                options.operations.push("list".into());
                options.report_checks = vec![check.into()];
                options.require_checks = require_checks;
                let report = run_with_late_start(options, executor).await;
                assert_eq!(
                    (
                        &report["counts"]["started"],
                        &report["passed"],
                        &report["verdict"]
                    ),
                    (&json!(1), &json!(verdict == "pass"), &json!(verdict)),
                    "{check} in {}: {}",
                    value["groups"]["load"],
                    report["check_verdict"]
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_sequence_loses_every_child_to_the_generator() {
        let mut value = minimal_value();
        value["groups"]["load"] = json!({"actors":["a"],"max_in_flight":1,
            "sequence":[{"request":"read"},{"request":"read"}]});
        let report = run_with_late_start(options(value), fake_http).await;
        let late_sequences = report["sequence_counts"]["unsent"].as_u64().unwrap();
        assert!(late_sequences >= 3);
        assert_eq!(
            report["generator"]["scheduler_late_unsent"],
            2 * late_sequences
        );
        assert_eq!(report["counts"]["failed"], 0);
        assert_eq!(report["passed"], false);
        assert_eq!(report["verdict"], "inconclusive");
    }

    #[test]
    fn run_verdict_only_judges_the_target_when_the_generator_lost_offers() {
        let unreachable = || -> bool { panic!("target is judged only after generator losses") };
        assert_eq!(run_verdict(true, 5, unreachable), "pass");
        assert_eq!(run_verdict(false, 0, unreachable), "fail");
        assert_eq!(run_verdict(false, 5, || true), "inconclusive");
        assert_eq!(run_verdict(false, 5, || false), "fail");
    }

    #[test]
    fn generator_losses_are_removed_from_offered_and_unsent() {
        let mut series = BTreeMap::new();
        let mut metrics = Metrics::new();
        metrics.counts.offered = 10;
        metrics.counts.started = 6;
        metrics.counts.unsent = 4;
        metrics.counts.reasons.insert("scheduler_late".into(), 3);
        metrics.counts.reasons.insert("capacity".into(), 1);
        series.insert(("read".into(), "load".into(), "normal".into()), metrics);
        let sent = without_generator_losses(&series);
        let counts = &sent.values().next().unwrap().counts;
        assert_eq!((counts.offered, counts.started, counts.unsent), (7, 6, 1));
        assert_eq!(counts.reasons.get("scheduler_late"), None);
        assert_eq!(counts.reasons["capacity"], 1);
        // The original series still reports every loss.
        assert_eq!(series.values().next().unwrap().counts.unsent, 4);
    }

    #[test]
    fn only_late_offers_in_a_thresholds_scope_excuse_its_sample_shortfall() {
        let mut series = BTreeMap::new();
        // Phase a lost three of ten offers; phase b only ever planned seven.
        for (phase, offered, late) in [("a", 10, 3), ("b", 7, 0)] {
            let mut metrics = Metrics::new();
            metrics.counts.offered = offered;
            metrics.counts.started = 7;
            metrics.counts.completed = 7;
            metrics.counts.passed = 7;
            metrics.counts.unsent = late;
            if late > 0 {
                metrics.counts.reasons.insert("scheduler_late".into(), late);
            }
            for _ in 0..7 {
                metrics.latency.record(1_000).unwrap();
            }
            series.insert(("read".into(), "load".into(), phase.into()), metrics);
        }
        let sent = without_generator_losses(&series);
        let threshold = |phase: &str, maximum: f64| Threshold {
            metric: "p95_ms".into(),
            maximum,
            min_samples: 10,
            request: None,
            group: None,
            phase: Some(phase.into()),
        };
        // Phase a's late offers could have supplied its missing samples.
        assert!(target_meets(&threshold("a", 1000.0), &series, &sent));
        // Late offers in phase a do not excuse phase b's shortfall.
        assert!(!target_meets(&threshold("b", 1000.0), &series, &sent));
        // A breach on sent offers fails however the shortfall arose.
        assert!(!target_meets(&threshold("a", 0.5), &series, &sent));
    }

    #[tokio::test(start_paused = true)]
    async fn offers_older_than_the_allowance_are_unsent_after_a_pause() {
        let options = options(minimal_value());
        let path = options.plan.clone();
        let handle = tokio::spawn(run_with_executor(options, fake_http));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(350)).await;
        let report = handle.await.unwrap().unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(report["counts"]["unsent"].as_u64().unwrap() >= 3);
        assert!(
            report["counts"]["reasons"]["scheduler_late"]
                .as_u64()
                .unwrap()
                >= 3
        );
        for record in report["evidence"]["records"].as_array().unwrap() {
            if let Some(started) = record["started_ms"].as_f64() {
                assert!(!(100.0..400.0).contains(&started));
            }
        }
        assert_eq!(report["counts"]["in_flight"], 0);
    }

    #[tokio::test(start_paused = true)]
    async fn drain_timeout_produces_cancelled_accounting_and_incomplete_evidence() {
        let mut value = minimal_value();
        value["groups"] = json!({"slow":{"actors":["a"],"max_in_flight":1,"requests":["read"]}});
        value["phases"][0]["duration_ms"] = json!(100);
        value["phases"][0]["rates"] = json!({"slow":1});
        value["drain_timeout_ms"] = json!(50);
        let options = options(value);
        let path = options.plan.clone();
        let report = run_with_executor(options, fake_http).await.unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(report["passed"], false);
        assert_eq!(report["counts"]["offered"], 1);
        assert_eq!(report["counts"]["started"], 1);
        assert_eq!(report["counts"]["cancelled"], 1);
        assert_eq!(report["counts"]["completed"], 0);
        assert_eq!(report["counts"]["in_flight"], 0);
        assert_eq!(report["evidence"]["complete"], false);
        assert!(
            report["evidence"]["records"][0]["started_ms"]
                .as_f64()
                .is_some()
        );
    }

    tokio::task_local! {
        static REPORTING_DELAY: Duration;
    }

    pub(super) async fn advance_reporting_clock() {
        if let Ok(delay) = REPORTING_DELAY.try_with(|delay| *delay) {
            tokio::time::advance(delay).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn completed_rate_includes_drain_and_excludes_report_processing() {
        let mut value = minimal_value();
        value["groups"] = json!({"slow":{"actors":["a"],"max_in_flight":1,"requests":["read"]}});
        value["phases"][0]["duration_ms"] = json!(100);
        value["phases"][0]["rates"] = json!({"slow":1});
        let options = options(value);
        let path = options.plan.clone();

        let before = Instant::now();
        let reporting_delay = Duration::from_secs(5);
        let report = REPORTING_DELAY
            .scope(reporting_delay, run_with_executor(options, fake_http))
            .await
            .unwrap();
        std::fs::remove_file(path).unwrap();

        // The one-second request finishes during drain, after the 100 ms phase.
        let completed_at = report["evidence"]["records"][0]["completed_ms"]
            .as_f64()
            .unwrap();
        assert!(completed_at >= 1000.0);
        assert_eq!(report["counts"]["completed"], 1);
        let measured = (before.elapsed() - reporting_delay).as_secs_f64();
        assert_eq!(measured * 1000.0, completed_at);
        assert_eq!(report["elapsed_secs"], measured);
        assert_eq!(report["rates"]["completed_per_sec"], 1.0 / measured);
        assert_eq!(report["rates"]["offered_per_sec"], 10.0);
        assert_eq!(report["rates"]["started_per_sec"], 10.0);
    }

    #[tokio::test(start_paused = true)]
    async fn first_worker_poll_after_the_lag_allowance_leaves_the_sequence_unsent() {
        let mut value = minimal_value();
        value["groups"]["load"] = json!({"actors":["a"], "max_in_flight":1,
            "sequence":[{"request":"read"},{"request":"read"}]});
        value["phases"] = json!([{"name":"normal","duration_ms":10,"rates":{"load":1}}]);
        let plan: Plan = serde_json::from_value(value.clone()).unwrap();
        let options = options(value);
        let prepared = prepare(&plan, &options).unwrap();
        std::fs::remove_file(options.plan).unwrap();
        let origin = Instant::now();
        let cursors = cursors(&plan);
        let mut recorder = Recorder::new(origin, ReportChecks::default(), &plan.evidence);
        initialize_metrics(&plan, &cursors, &mut recorder);
        let mut request = arrival(&plan, &cursors[0], origin);
        let mut tasks = JoinSet::new();
        spawn(
            &mut request,
            1,
            &prepared,
            &workload_http::client(100).unwrap(),
            &mut recorder,
            &mut tasks,
            |_, _, _| panic!("expired arrival invoked the HTTP executor"),
        );
        // The current-thread runtime cannot poll the spawned task until we
        // yield. The first poll comes 1 ms after the 20 ms default allowance.
        tokio::time::advance(Duration::from_millis(21)).await;
        let result = tasks.join_next().await.unwrap().unwrap();
        let mut active = BTreeMap::from([(1, request)]);
        let mut sequences = Counts {
            offered: 1,
            started: 1,
            ..Counts::default()
        };
        let (request, outcome) = result.record(&mut active, &mut recorder, &mut sequences);
        assert!(request.actual_started.lock().unwrap().is_none());
        assert!(outcome.is_none() && active.is_empty());
        assert_eq!(
            (sequences.offered, sequences.started, sequences.unsent),
            (1, 0, 1)
        );
        let metrics = &recorder.metrics[&("read".into(), "load".into(), "normal".into())];
        assert_eq!(
            (
                metrics.counts.offered,
                metrics.counts.started,
                metrics.counts.unsent
            ),
            (2, 0, 2)
        );
        assert!(metrics.latency.is_empty());
        assert_eq!(recorder.capture.records.len(), 2);
        for record in &recorder.capture.records {
            assert_eq!(record["reason"], "scheduler_late");
            assert!(record["started_ms"].is_null());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn drain_preserves_success_that_completed_before_it_was_collected() {
        let plan = plan();
        let origin = Instant::now();
        let cursor = cursors(&plan).remove(0);
        let mut recorder =
            Recorder::new(origin, ReportChecks::default(), &EvidenceOptions::default());
        let mut request = arrival(&plan, &cursor, origin);
        recorder.series("read", "load", "normal").counts.offered = 1;
        recorder.start(&mut request);
        *request.actual_started.lock().unwrap() = Some(origin);
        let mut active = BTreeMap::from([(1, request)]);
        let mut tasks = JoinSet::new();
        let handle = tasks.spawn(async move {
            TaskResult::Completed {
                id: 1,
                outcome: Outcome {
                    passed: true,
                    status: Some(200),
                    reason: "passed",
                    response_complete: true,
                },
                started: origin,
                finished: Instant::now(),
            }
        });
        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_millis(2)).await;
        let mut sequences = Counts::default();
        let incomplete = finish_drain(&mut tasks, &mut active, &mut recorder, &mut sequences)
            .await
            .unwrap();
        let counts = &recorder.metrics[&("read".into(), "load".into(), "normal".into())].counts;
        assert_eq!(counts.completed, 1);
        assert_eq!(counts.passed, 1);
        assert_eq!(counts.complete_http_responses, 1);
        assert_eq!(counts.cancelled, 0);
        assert!(!incomplete);
        assert!(active.is_empty() && tasks.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn drain_preserves_failure_and_cancels_only_unfinished_sequence_requests() {
        let mut plan = plan();
        let group = plan.groups.get_mut("load").unwrap();
        group.requests.clear();
        group.sequence = vec![
            Step {
                request: "read".into(),
                replay_of: None,
            },
            Step {
                request: "read".into(),
                replay_of: None,
            },
        ];
        let origin = Instant::now();
        let cursor = cursors(&plan).remove(0);
        let mut recorder =
            Recorder::new(origin, ReportChecks::default(), &EvidenceOptions::default());
        recorder.series("read", "load", "normal").counts.offered = 4;
        let mut active = BTreeMap::new();
        for id in 1..=2 {
            let mut request = arrival(&plan, &cursor, origin);
            recorder.start(&mut request);
            *request.actual_started.lock().unwrap() = Some(origin);
            active.insert(id, request);
        }
        let mut tasks = JoinSet::new();
        let handle = tasks.spawn(async move {
            TaskResult::Completed {
                id: 1,
                outcome: Outcome {
                    passed: false,
                    status: Some(500),
                    reason: "unexpected_status",
                    response_complete: true,
                },
                started: origin,
                finished: Instant::now(),
            }
        });
        tasks.spawn(std::future::pending());
        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }
        let mut sequences = Counts {
            offered: 2,
            started: 2,
            ..Counts::default()
        };
        assert!(
            finish_drain(&mut tasks, &mut active, &mut recorder, &mut sequences)
                .await
                .unwrap()
        );
        let counts = &recorder.metrics[&("read".into(), "load".into(), "normal".into())].counts;
        assert_eq!(counts.offered, 4);
        assert_eq!(counts.started, 2);
        assert_eq!(counts.completed, 1);
        assert_eq!(counts.failed, 1);
        assert_eq!(counts.cancelled, 1);
        assert_eq!(counts.unsent, 2);
        assert_eq!(counts.complete_http_responses, 1);
        assert_eq!(counts.reasons["dependency_failed"], 1);
        assert_eq!(sequences.completed, 1);
        assert_eq!(sequences.failed, 1);
        assert_eq!(sequences.cancelled, 1);
        assert_eq!(counts.json()["in_flight"], 0);
        assert!(active.is_empty() && tasks.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn drain_preserves_completed_sequence_child_and_marks_only_its_tail_unsent() {
        let mut plan = plan();
        let group = plan.groups.get_mut("load").unwrap();
        group.requests.clear();
        group.sequence = vec![
            Step {
                request: "read".into(),
                replay_of: None,
            },
            Step {
                request: "read".into(),
                replay_of: None,
            },
        ];
        let origin = Instant::now();
        let cursor = cursors(&plan).remove(0);
        let mut recorder =
            Recorder::new(origin, ReportChecks::default(), &EvidenceOptions::default());
        recorder.series("read", "load", "normal").counts.offered = 2;
        let mut request = arrival(&plan, &cursor, origin);
        recorder.start(&mut request);
        *request.actual_started.lock().unwrap() = Some(origin);
        let mut active = BTreeMap::from([(1, request)]);
        let mut tasks = JoinSet::new();
        let handle = tasks.spawn(async move {
            TaskResult::Completed {
                id: 1,
                outcome: Outcome {
                    passed: true,
                    status: Some(200),
                    reason: "passed",
                    response_complete: true,
                },
                started: origin,
                finished: Instant::now(),
            }
        });
        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }
        let mut sequences = Counts {
            offered: 1,
            started: 1,
            ..Counts::default()
        };
        assert!(
            finish_drain(&mut tasks, &mut active, &mut recorder, &mut sequences)
                .await
                .unwrap()
        );
        let counts = &recorder.metrics[&("read".into(), "load".into(), "normal".into())].counts;
        assert_eq!(counts.completed, 1);
        assert_eq!(counts.passed, 1);
        assert_eq!(counts.cancelled, 0);
        assert_eq!(counts.unsent, 1);
        assert_eq!(counts.reasons["drain_timeout"], 1);
        assert_eq!(sequences.cancelled, 1);
        assert_eq!(sequences.completed, 0);
        assert_eq!(counts.json()["in_flight"], 0);
    }
}
