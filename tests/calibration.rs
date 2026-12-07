//! Real-time calibration tests against loopback fixture servers.
//!
//! These tests check that the numbers the runner reports match what a fixture
//! server with known behaviour actually did: how many scheduled offers really
//! start, whether a fixed server delay is measured as that delay, and whether a
//! server stall is visible in the reported tail and maximum.
//!
//! They run on the wall clock, so each one takes a few seconds and they are
//! serialized (see `exclusive`). Tolerances are stated next to each assertion.
//!
//! Tests marked `#[ignore = "KNOWN GAP: ..."]` describe behaviour the runner
//! does not have yet. They fail today, one of them only intermittently, and
//! stay ignored so CI is green; run them with:
//!
//! ```sh
//! cargo test --locked --release --test calibration -- --include-ignored --test-threads 1
//! ```
//!
//! When a fix lands, remove its `ignore` attribute in the same change (adapting
//! the test if the fix changes the interface). Until then the ignored tests
//! count against the zero-ignored threshold in docs/release-policy.md.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

/// Real-time tests share the CPU and the loopback interface; running two at
/// once would make each other's timing wrong.
fn exclusive() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Loopback fixture server
// ---------------------------------------------------------------------------

/// What the fixture server does before answering each request.
#[derive(Clone, Copy)]
enum Behaviour {
    /// Answer immediately.
    Fast,
    /// Wait a fixed time, then answer.
    Delay(Duration),
    /// Answer immediately, except that the whole server is frozen during
    /// `[first request + after, first request + after + length)`. A request
    /// that arrives in that window is answered when the window ends.
    Stall { after: Duration, length: Duration },
}

struct Server {
    url: String,
    served: Arc<AtomicU64>,
    /// Server-side time from reading the request line to finishing the write.
    held_us: Arc<Mutex<Vec<u64>>>,
    stop: Arc<AtomicBool>,
    acceptor: Option<JoinHandle<()>>,
}

impl Server {
    fn start(behaviour: Behaviour) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let served = Arc::new(AtomicU64::new(0));
        let held_us = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let first_request = Arc::new(OnceLock::<Instant>::new());
        let (counter, stopping, held) = (served.clone(), stop.clone(), held_us.clone());
        let acceptor = thread::spawn(move || {
            let mut accept_errors = 0u64;
            while !stopping.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let (counter, stopping, first_request, held) = (
                            counter.clone(),
                            stopping.clone(),
                            first_request.clone(),
                            held.clone(),
                        );
                        // Connection threads are detached; they exit on EOF,
                        // on the read timeout, or when `stop` is set.
                        thread::spawn(move || {
                            serve(
                                stream,
                                behaviour,
                                &counter,
                                &held,
                                &stopping,
                                &first_request,
                            )
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_micros(200))
                    }
                    Err(error) => {
                        // Not fatal (e.g. ECONNABORTED), but say so once: a fixture
                        // that cannot accept shows up later as a confusing count
                        // mismatch.
                        if accept_errors == 0 {
                            eprintln!("calibration fixture: accept failed: {error}");
                        }
                        accept_errors += 1;
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            }
            if accept_errors > 1 {
                eprintln!("calibration fixture: accept failed {accept_errors} times in total");
            }
        });
        Self {
            url,
            served,
            held_us,
            stop,
            acceptor: Some(acceptor),
        }
    }

    fn served(&self) -> u64 {
        self.served.load(Ordering::SeqCst)
    }

    /// The server's own view of how long it held requests, in ms:
    /// (p50, p95, p99, max). This is the ground truth reported latency is
    /// compared against.
    fn held_ms(&self) -> (f64, f64, f64, f64) {
        let mut held = self.held_us.lock().unwrap().clone();
        assert!(!held.is_empty(), "the fixture served no requests");
        held.sort_unstable();
        // Same rank rule as HdrHistogram's value_at_quantile, which the runner
        // reports: the value at 1-based rank ceil(q * n).
        let at = |q: f64| {
            let rank = ((q * held.len() as f64).ceil() as usize).clamp(1, held.len());
            held[rank - 1] as f64 / 1000.0
        };
        (
            at(0.5),
            at(0.95),
            at(0.99),
            *held.last().unwrap() as f64 / 1000.0,
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.acceptor.take().unwrap().join();
    }
}

/// HTTP/1.1 keep-alive handler: GET requests with no body, `ok` replies.
fn serve(
    stream: TcpStream,
    behaviour: Behaviour,
    served: &AtomicU64,
    held_us: &Mutex<Vec<u64>>,
    stop: &AtomicBool,
    first_request: &OnceLock<Instant>,
) {
    stream.set_nonblocking(false).unwrap();
    stream.set_nodelay(true).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        // Request line, tolerating idle keep-alive connections.
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return,
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                continue;
            }
            Err(_) => return,
        }
        let arrived = Instant::now();
        // Headers; the runner sends no body for GET.
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            if line == "\r\n" {
                break;
            }
        }
        match behaviour {
            Behaviour::Fast => {}
            Behaviour::Delay(delay) => wait_until(arrived + delay, delay),
            Behaviour::Stall { after, length } => {
                let start = *first_request.get_or_init(|| arrived) + after;
                let end = start + length;
                if arrived >= start && arrived < end {
                    // About 100 connections wait here at once; they must not
                    // spin for the whole second.
                    wait_until(end, Duration::from_millis(5));
                }
            }
        }
        // Writing through the reader's stream leaves its read buffer alone and
        // needs no second descriptor per connection.
        if reader
            .get_mut()
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\nok",
            )
            .is_err()
        {
            return;
        }
        held_us
            .lock()
            .unwrap()
            .push(arrived.elapsed().as_micros() as u64);
        served.fetch_add(1, Ordering::SeqCst);
    }
}

/// Wait until `deadline`: sleep until `spin` before it, then yield-spin.
/// Timers are not accurate enough for a calibration fixture: a 20 ms sleep
/// returned after about 25 ms on a busy Mac, and on a GitHub macos-15 runner
/// sleeping 15 ms then spinning 5 ms held requests 31-41 ms at p50 and about
/// 75 ms at p99. With `spin` at least the whole wait, no timer is used.
fn wait_until(deadline: Instant, spin: Duration) {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let left = deadline - now;
        if left > spin {
            thread::sleep(left - spin);
        } else {
            thread::yield_now();
        }
    }
}

// ---------------------------------------------------------------------------
// Running the binary
// ---------------------------------------------------------------------------

struct Temp(PathBuf);

impl Temp {
    /// A private fixture directory, hardened like the other integration tests'
    /// (see docs/codeql-alpha4-review.md).
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // Runtime TMPDIR cannot redirect synthetic fixture paths.
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        let root = target.join("calibration-test-fixtures");
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.recursive(true).create(&root).unwrap();
        assert!(fs::symlink_metadata(&root).unwrap().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [&root, &target] {
                assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o022, 0);
            }
        }
        let root = root.canonicalize().unwrap();
        let path = root.join(format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // Atomic creation refuses pre-existing paths, including symlinks.
        directory.recursive(false).create(&path).unwrap();
        let path = path.canonicalize().unwrap();
        assert_eq!(path.parent(), Some(root.as_path()));
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn describe(output: &Output) -> String {
    format!(
        "status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// One open-loop workload: a single GET to `/calibrate` from one group whose
/// `actors` actors may all be in flight at once, at `rate` offers per second.
///
/// `max_start_lag_ms` is 1000, not the default 20, so that a brief pause of the
/// test host does not expire offers by age; the offer tests therefore measure
/// the scheduler's own skip rule, and the 1,000 rps test bounds start lag
/// separately.
fn workload(server: &Server, rate: u32, duration_ms: u64, actors: usize) -> Value {
    let temp = Temp::new();
    let names: Vec<String> = (0..actors).map(|index| format!("a{index}")).collect();
    let plan = json!({
        "workload_version": 1,
        "actors": names.iter().map(|name| (name.clone(), json!({}))).collect::<serde_json::Map<_, _>>(),
        "requests": {"read": {"method": "GET", "path": "/calibrate"}},
        "groups": {"load": {"actors": names, "max_in_flight": actors, "requests": ["read"]}},
        "phases": [{"name": "measured", "duration_ms": duration_ms, "rates": {"load": rate}}],
        "max_in_flight": actors,
        "max_start_lag_ms": 1000,
        "timeout_ms": 5000,
        "drain_timeout_ms": 5000,
        "evidence": {"max_records": 0, "max_bytes": 0},
    });
    let path = temp.0.join("plan.json");
    serde_json::to_writer(fs::File::create_new(&path).unwrap(), &plan).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rusta-pitest"))
        .current_dir(&temp.0)
        .args(["workload", "run"])
        .arg(&path)
        .args([
            "--execute",
            "--base-url",
            &server.url,
            "--operation",
            "read",
        ])
        .output()
        .unwrap();
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("workload JSON report\n{}", describe(&output)))
}

/// One closed-loop direct run: `get URL --duration-secs D --concurrency C`.
/// Returns the saved run report (`runs[0].report`).
fn direct(server: &Server, duration_secs: u32, concurrency: u16) -> Value {
    let temp = Temp::new();
    let saved = temp.0.join("report.json");
    let output = Command::new(env!("CARGO_BIN_EXE_rusta-pitest"))
        .current_dir(&temp.0)
        .arg("get")
        .arg(format!("{}/calibrate", server.url))
        .args(["--duration-secs", &duration_secs.to_string()])
        .args(["--concurrency", &concurrency.to_string()])
        .arg("--output")
        .arg(&saved)
        .output()
        .unwrap();
    let document: Value = serde_json::from_slice(
        &fs::read(&saved).unwrap_or_else(|_| panic!("saved report\n{}", describe(&output))),
    )
    .unwrap_or_else(|error| panic!("saved report is not JSON: {error}\n{}", describe(&output)));
    let report = document["runs"][0]["report"].clone();
    assert!(
        report.is_object(),
        "saved document has no runs[0].report: {document}\n{}",
        describe(&output)
    );
    report
}

fn ms(value: &Value, what: &str) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("{what} is missing or not a number: {value}"))
}

fn count(object: &Value, key: &str) -> u64 {
    object[key]
        .as_u64()
        .unwrap_or_else(|| panic!("{key} is missing or not an integer: {object}"))
}

/// Direct reports carry microseconds; convert to milliseconds.
fn direct_ms(latency: &Value, key: &str) -> f64 {
    ms(&latency[key], key) / 1000.0
}

// ---------------------------------------------------------------------------
// Offer accuracy
// ---------------------------------------------------------------------------

/// Stated tolerance for on-time starts in the 1,000 rps test: 99% of started
/// offers must start within 10 ms of their scheduled time (ten offer
/// intervals, half the default `max_start_lag_ms` of 20). Not yet measured
/// against a fixed scheduler; the scheduler change that removes the `ignore`
/// must confirm it on CI and justify any change here.
const START_LAG_P99_MS: f64 = 10.0;

/// At 1,000 offers/s for 5 s against an instant server, the scheduler must
/// start at least 99.9% of offers (at most 5 of 5,000 skipped). The server has
/// spare capacity (128 actors, sub-millisecond replies), so every skipped
/// offer is the runner's own fault, not back-pressure. The 5-offer allowance
/// also covers the last offer of the phase (scheduled 1 ms before the phase
/// end), which is reported as scheduler_late if it cannot start before the
/// phase ends.
///
/// Starting is not enough: the plan allows 1 s of start lag (see `workload`),
/// so the test also bounds `start_lag` p99. A fix that turns skipped offers
/// into a late catch-up burst must not pass.
#[test]
#[ignore = "KNOWN GAP: by the documented skip rule (docs/workloads.md: an arrival \
            'already superseded by its next scheduled arrival' is unsent) an \
            offer is dropped as scheduler_late once the next offer is due; the \
            timer has 1 ms resolution, so at 1,000 rps a wake-up one tick late \
            drops the offer and about 9-51% are lost (measured on a loaded \
            machine). Needs the scheduler fix, which must also update that doc \
            passage and the unit test expired_slots_are_unsent_without_a_catch_up_burst"]
fn open_loop_starts_999_per_mille_of_offers_at_1000_rps() {
    let _guard = exclusive();
    let server = Server::start(Behaviour::Fast);
    let report = workload(&server, 1000, 5000, 128);
    let counts = &report["counts"];
    let offered = count(counts, "offered");
    let started = count(counts, "started");
    assert_eq!(offered, 5000, "{counts}");
    assert!(
        started * 1000 >= offered * 999,
        "only {started}/{offered} offers started; unsent reasons: {}",
        counts["reasons"]
    );
    assert!(
        server.served() >= started.saturating_sub(5),
        "server saw {} requests for {started} started offers: {counts}",
        server.served()
    );
    let lag = &report["metrics"]["start_lag"];
    let lag_p99 = ms(&lag["p99_ms"], "start_lag p99_ms");
    assert!(
        lag_p99 <= START_LAG_P99_MS,
        "offers started late: start_lag p99 {lag_p99} ms > {START_LAG_P99_MS} ms: {lag}"
    );
}

/// At 100 offers/s (10 ms apart) against an instant server with 32 idle
/// actors, every offer must start. The requirement this encodes: an offer
/// that is late but still within `max_start_lag_ms` (1 s here) starts; it is
/// not dropped because the next offer has become due. That is a change to the
/// documented skip rule (docs/workloads.md, "already superseded by its next
/// scheduled arrival"), so the scheduler fix must update that passage too.
#[test]
#[ignore = "KNOWN GAP: at 100 rps a wake-up more than 10 ms late drops the offer \
            as scheduler_late (1-4 of 300 in about 2 of 5 runs on a loaded \
            machine; one offer was also lost at 100 rps on a hosted macOS \
            runner); flaky today, not a constant failure; needs the scheduler fix"]
fn open_loop_starts_every_offer_at_100_rps() {
    let _guard = exclusive();
    let server = Server::start(Behaviour::Fast);
    let report = workload(&server, 100, 3000, 32);
    let counts = &report["counts"];
    assert_eq!(counts["offered"], 300, "{counts}");
    assert_eq!(counts["started"], 300, "{counts}");
    assert_eq!(counts["passed"], 300, "{counts}");
}

// ---------------------------------------------------------------------------
// Fixed-delay accuracy
// ---------------------------------------------------------------------------

/// Stated tolerance for a fixed 20 ms server delay over loopback.
///
/// The reference is the fixture's own record of how long it held each request
/// (`Server::held_ms`), not the nominal 20 ms. The fixture yield-spins through
/// the delay, so it normally holds 20.0-20.1 ms, but a busy machine can still
/// hold it up, and that is not the runner's error. Against that record:
///
/// - the reported p50 must be no more than 0.5 ms below the server's p50 (a
///   response cannot arrive before it is sent; 0.5 ms covers histogram
///   rounding) and at most 5 ms above it (client, loopback and wake-up
///   overhead; the largest difference seen on CI was 1.9 ms, on a macOS VM
///   with a debug build);
/// - the reported p95 must be within 0.5 ms below to 5 ms above the server's
///   p95;
/// - the reported p99 must be no more than 0.5 ms below and no more than 20 ms
///   above the server's p99: with about 300 samples p99 is the third or fourth
///   largest sample, so it only gets a loose upper bound.
///
/// There is no absolute upper bound: a fixture that overshoots is not a runner
/// error, so the test prints a note instead.
const DELAY: Duration = Duration::from_millis(20);
const MEDIAN_OVERHEAD_MS: f64 = 5.0;
const P95_OVERHEAD_MS: f64 = 5.0;
const P99_OVERHEAD_MS: f64 = 20.0;
const HISTOGRAM_ROUNDING_MS: f64 = 0.5;

fn assert_measures_delay(server: &Server, p50: f64, p95: f64, p99: f64, report: &Value) {
    let nominal = DELAY.as_secs_f64() * 1000.0;
    let (held_p50, held_p95, held_p99, held_max) = server.held_ms();
    let context = format!(
        "reported p50={p50} p95={p95} p99={p99} ms; server held p50={held_p50} \
         p95={held_p95} p99={held_p99} max={held_max} ms; report {report}"
    );
    assert!(
        held_p50 >= nominal,
        "fixture bug: it answered before its {nominal} ms delay: {context}"
    );
    if held_p99 > nominal + 5.0 {
        eprintln!(
            "note: the fixture itself held requests longer than {} ms at p99 \
             (machine noise); the checks below compare with what it actually \
             did: {context}",
            nominal + 5.0
        );
    }
    assert!(
        p50 >= held_p50 - HISTOGRAM_ROUNDING_MS && p50 <= held_p50 + MEDIAN_OVERHEAD_MS,
        "p50 is not within [-{HISTOGRAM_ROUNDING_MS}, +{MEDIAN_OVERHEAD_MS}] ms of the \
         server's own p50: {context}"
    );
    assert!(
        p95 >= held_p95 - HISTOGRAM_ROUNDING_MS && p95 <= held_p95 + P95_OVERHEAD_MS,
        "p95 is not within [-{HISTOGRAM_ROUNDING_MS}, +{P95_OVERHEAD_MS}] ms of the \
         server's own p95: {context}"
    );
    assert!(
        p99 >= held_p99 - HISTOGRAM_ROUNDING_MS,
        "p99 is more than {HISTOGRAM_ROUNDING_MS} ms below the server's own p99: {context}"
    );
    assert!(
        p99 <= held_p99 + P99_OVERHEAD_MS,
        "p99 is more than {P99_OVERHEAD_MS} ms above the server's own p99: {context}"
    );
}

#[test]
fn open_loop_measures_a_fixed_20ms_delay_as_20ms() {
    let _guard = exclusive();
    let server = Server::start(Behaviour::Delay(DELAY));
    // 100 offers/s with ~2 in flight; 16 actors leave ample headroom.
    let report = workload(&server, 100, 3000, 16);
    // Allowance for the scheduler KNOWN GAP (see
    // `open_loop_starts_every_offer_at_100_rps`): this test is about the
    // measured delay, so it only needs enough samples for the percentiles.
    // Make this `== 300` in the change that removes that `ignore`.
    let passed = count(&report["counts"], "passed");
    assert!(
        passed >= 270,
        "fewer than 90% of offers passed: {}",
        report["counts"]
    );
    if passed < 300 {
        eprintln!(
            "note: {} of 300 offers did not pass: {}",
            300 - passed,
            report["counts"]
        );
    }
    let latency = &report["metrics"]["latency"];
    assert_eq!(count(latency, "samples"), passed, "{latency}");
    assert_measures_delay(
        &server,
        ms(&latency["p50_ms"], "p50_ms"),
        ms(&latency["p95_ms"], "p95_ms"),
        ms(&latency["p99_ms"], "p99_ms"),
        latency,
    );
}

#[test]
fn direct_mode_measures_a_fixed_20ms_delay_as_20ms() {
    let _guard = exclusive();
    let server = Server::start(Behaviour::Delay(DELAY));
    let report = direct(&server, 3, 2);
    let latency = &report["metrics"]["latency"];
    let samples = count(latency, "samples");
    assert!(
        samples >= 60,
        "too few samples for p95/p99 to mean anything: {latency}"
    );
    assert_measures_delay(
        &server,
        direct_ms(latency, "p50_us"),
        direct_ms(latency, "p95_us"),
        direct_ms(latency, "p99_us"),
        latency,
    );
}

// ---------------------------------------------------------------------------
// Stall visibility
// ---------------------------------------------------------------------------

/// The server freezes for 1 s, starting 2 s into a 5 s run (20% of the run).
const STALL: Behaviour = Behaviour::Stall {
    after: Duration::from_secs(2),
    length: Duration::from_secs(1),
};
/// A request that hits the start of the stall waits close to the full second;
/// allow 50 ms for where exactly the first in-stall request lands.
const STALL_VISIBLE_MS: f64 = 950.0;

/// Open loop at 100 offers/s: the ~100 offers that fall inside the stall all
/// start (128 actors), wait 0-1 s, and must show in max and p99. With 20% of
/// offers delayed by a uniform 0-1 s, the true p99 is about 950 ms; requiring
/// 500 ms leaves wide room for scheduling noise while still failing any
/// report that hides the stall.
#[test]
fn open_loop_reports_a_one_second_stall_in_max_and_p99() {
    let _guard = exclusive();
    let server = Server::start(STALL);
    let report = workload(&server, 100, 5000, 128);
    let counts = &report["counts"];
    assert_eq!(counts["offered"], 500, "{counts}");
    // Allowance for the scheduler KNOWN GAP (see the offer tests): require only
    // that 90% of offers started. Make this `== 500` when that ignore is removed.
    let started = count(counts, "started");
    assert!(started >= 450, "fewer than 90% of offers started: {counts}");
    if started < 500 {
        eprintln!(
            "note: {} of 500 offers did not start: {counts}",
            500 - started
        );
    }
    for metric in ["latency", "scheduled_to_terminal"] {
        let hist = &report["metrics"][metric];
        let max = ms(&hist["max_ms"], "max_ms");
        let p99 = ms(&hist["p99_ms"], "p99_ms");
        assert!(
            max >= STALL_VISIBLE_MS,
            "{metric} max {max} ms hides the 1 s stall: {hist}"
        );
        assert!(
            max < 1500.0,
            "{metric} max {max} ms is longer than the stall: {hist}"
        );
        assert!(
            p99 >= 500.0,
            "{metric} p99 {p99} ms hides a 20% stall: {hist}"
        );
    }
}

/// Closed loop, one worker, 5 s. The one request caught by the stall takes
/// ~1 s; the report must expose a maximum so that stall can be seen at all.
/// Today the direct report has p50/p95/p99 only, and the p99 of more than
/// 100,000 fast samples cannot show one slow one.
///
/// `max_us` is the proposed field name, following `p50_us`/`p95_us`/`p99_us`;
/// the direct-mode change owns the schema and may rename it here.
#[test]
#[ignore = "KNOWN GAP: direct-mode reports have no latency max (p50/p95/p99 only), \
            so a 1 s stall is invisible; needs the direct-mode reporting fix"]
fn direct_mode_reports_a_one_second_stall_in_max() {
    let _guard = exclusive();
    let server = Server::start(STALL);
    let report = direct(&server, 5, 1);
    let latency = &report["metrics"]["latency"];
    let max_us = latency
        .get("max_us")
        .unwrap_or_else(|| panic!("direct report has no latency max_us: {latency}"));
    let max = ms(max_us, "max_us") / 1000.0;
    assert!(
        max >= STALL_VISIBLE_MS,
        "max {max} ms hides the 1 s stall: {latency}"
    );
}

/// Coordinated omission: a closed-loop worker stops sending while the server is
/// frozen, so the frozen 20% of the run contributes one sample instead of the
/// ~20% of requests a fixed-rate client would have sent into it. The saved
/// document already declares `measurement.load_model = "closed_loop"`, and a
/// sub-millisecond p99 is a true statement about the requests that were sent.
/// The gap is that no latency figure in the report lets a reader see that the
/// server was unavailable for a fifth of the run.
///
/// This test encodes ONE acceptable fix: the default `p99_us` is corrected for
/// the omitted requests. The other acceptable fix leaves `p99_us` as
/// closed-loop service time and reports the stall-aware tail elsewhere (a
/// separately named corrected percentile, or a fixed-rate option). If the
/// direct-mode change takes that route, retarget the assertion below at that
/// field or flag in the same change; do not back-fill `p99_us` only to make
/// this test pass.
#[test]
#[ignore = "KNOWN GAP: closed-loop direct mode suffers coordinated omission; no \
            latency figure in the report shows a server frozen 20% of the run \
            (p99 stays under 1 ms); needs the direct-mode fix. The p99_us \
            assertion is provisional: see the test comment"]
fn direct_mode_p99_does_not_hide_a_server_frozen_20_percent_of_the_run() {
    let _guard = exclusive();
    let server = Server::start(STALL);
    let report = direct(&server, 5, 1);
    let latency = &report["metrics"]["latency"];
    let p99 = direct_ms(latency, "p99_us");
    assert!(
        p99 >= 500.0,
        "reported p99 {p99} ms for a server frozen 20% of the run: {latency}"
    );
}
