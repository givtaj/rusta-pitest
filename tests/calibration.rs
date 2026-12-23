//! Real-time calibration tests against loopback fixture servers.
//!
//! These tests check that the numbers the runner reports match what a fixture
//! server with known behaviour actually did: how many scheduled offers really
//! start, whether a fixed server delay is measured as that delay, and whether a
//! server stall is visible in the reported tail and maximum.
//!
//! They run on the wall clock, so each one takes a few seconds and they are
//! serialized (see `exclusive`). Tolerances are stated next to each assertion.
//! A failure on a machine busy with other builds can be noise: rerun on a quiet
//! machine before treating it as a regression, and do not loosen a tolerance
//! or ignore a test without saying why in the same change.
//!
//! The three tests that require 99.9% of offers to start get up to three tries
//! on GitHub's hosted Macs, and one try everywhere else (`retry_timing_misses`).
//! Those Macs now and then lose or delay a short stretch of offers, as if the
//! machine had paused: of the first 32 finished macOS jobs that ran all three,
//! from 12 to 23 December 2026, 12 failed on them, and none of the first 30 on
//! Linux. A pause can only make a run worse, so one clean run shows that
//! rusta-pitest holds the rate. A version that is clearly too slow misses every
//! try; one that misses only now and then on these Macs can pass.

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
/// test host costs start lag, not offers. The offer tests check that every
/// offer starts, and the 1,000 rps and ceiling tests bound start lag
/// separately.
///
/// A pause can still cost offers another way. Offers take the group's actors
/// in turn, so a catch-up burst of more than `actors` offers comes round to an
/// actor that may still be busy, and that offer is unsent as `scheduler_late`.
/// The 100 offers/s tests therefore use 128 actors, which covers the largest
/// burst the 1 s allowance permits (100 offers). The 1,000 rps and ceiling
/// tests are at the plan maximum of 128 actors, so a pause from about 130 ms
/// (65 ms at the ceiling) may cost them offers.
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
    let report: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("workload JSON report\n{}", describe(&output)));
    assert_verdict_is_consistent(&report, &output);
    report
}

/// Every executed report must agree with itself and with the exit status
/// (docs/workloads.md, "Generator limits and inconclusive runs"): `pass` exits
/// 0, `fail` 1 and `inconclusive` 3; `passed` is true exactly for `pass`; and
/// `generator` counts the offers unsent as `scheduler_late`.
fn assert_verdict_is_consistent(report: &Value, output: &Output) {
    let verdict = report["verdict"]
        .as_str()
        .unwrap_or_else(|| panic!("report has no verdict: {report}"));
    let exit = match verdict {
        "pass" => 0,
        "fail" => 1,
        "inconclusive" => 3,
        other => panic!("executed run has verdict {other:?}: {report}"),
    };
    assert_eq!(output.status.code(), Some(exit), "{}", describe(output));
    assert_eq!(report["passed"], verdict == "pass", "{report}");
    let late = report["counts"]["reasons"]["scheduler_late"]
        .as_u64()
        .unwrap_or(0);
    let generator = &report["generator"];
    assert_eq!(
        count(generator, "scheduler_late_unsent"),
        late,
        "{generator}"
    );
    assert_eq!(generator["limited"], late > 0, "{generator}");
}

/// The open-loop runs at 100 offers/s have nothing to lose and a target that
/// answers every request, so they must pass outright, with no generator loss.
fn assert_passes(report: &Value) {
    assert_eq!(report["verdict"], "pass", "{report}");
    assert_eq!(
        report["generator"]["limited"], false,
        "{}",
        report["generator"]
    );
}

/// Runs the binary with `args` and `--output FILE` in a private directory and
/// returns the saved document with the process output. The exit status is not
/// checked: callers judge the report.
fn saved_report(args: &[String]) -> (Value, Output) {
    let temp = Temp::new();
    let saved = temp.0.join("report.json");
    let output = Command::new(env!("CARGO_BIN_EXE_rusta-pitest"))
        .current_dir(&temp.0)
        .args(args)
        .arg("--output")
        .arg(&saved)
        .output()
        .unwrap();
    let document: Value = serde_json::from_slice(
        &fs::read(&saved).unwrap_or_else(|_| panic!("saved report\n{}", describe(&output))),
    )
    .unwrap_or_else(|error| panic!("saved report is not JSON: {error}\n{}", describe(&output)));
    (document, output)
}

/// One closed-loop direct run: `get URL --duration-secs D --concurrency C`.
/// Returns the saved run report (`runs[0].report`).
fn direct(server: &Server, duration_secs: u32, concurrency: u16) -> Value {
    let (document, output) = saved_report(&[
        "get".into(),
        format!("{}/calibrate", server.url),
        "--duration-secs".into(),
        duration_secs.to_string(),
        "--concurrency".into(),
        concurrency.to_string(),
    ]);
    let report = document["runs"][0]["report"].clone();
    assert!(
        report.is_object(),
        "saved document has no runs[0].report: {document}\n{}",
        describe(&output)
    );
    report
}

/// One fixed-rate direct run: `get URL --rate R --duration-secs D -c SLOTS`.
/// Returns the saved workload report, whose verdict must agree with the exit
/// status (see `assert_verdict_is_consistent`).
fn rate(server: &Server, per_sec: u32, duration_secs: u32, slots: u16) -> Value {
    let (report, output) = saved_report(&[
        "get".into(),
        format!("{}/calibrate", server.url),
        "--rate".into(),
        per_sec.to_string(),
        "--duration-secs".into(),
        duration_secs.to_string(),
        "--concurrency".into(),
        slots.to_string(),
    ]);
    assert!(
        report["metrics"]["latency"].is_object(),
        "saved --rate report has no metrics.latency: {report}\n{}",
        describe(&output)
    );
    assert_verdict_is_consistent(&report, &output);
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

/// Stated tolerances for on-time starts in the offer-start tests (1,000 rps and
/// the accepted ceiling): 95% of started offers must start within 10 ms of
/// their scheduled time (half the default `max_start_lag_ms` of 20) and 99%
/// within 50 ms.
///
/// Timers fire on millisecond ticks, so 1-2 ms of start lag is normal
/// (docs/workloads.md). Measured on a quiet 10-core Mac, release and debug:
/// p50 about 0.9 ms, p99 2.1-2.2 ms, max 2.3-7.4 ms. These bounds have not
/// been measured on the CI runners, where macOS VMs have woken sleeping
/// threads 10-55 ms late (see `wait_until`).
///
/// The p99 bound is looser than the p95 bound on purpose. At 1,000 offers/s
/// one pause of the test host of L ms starts about L - 10 offers more than
/// 10 ms late, so a 10 ms bound at p99 (50 of 5,000 offers) would fail on a
/// single 60 ms pause, which is not a scheduler error. A scheduler that starts
/// offers in late bursts as a habit moves p95, and one pause longer than about
/// 100 ms still fails the p99 bound.
const START_LAG_P95_MS: f64 = 10.0;
const START_LAG_P99_MS: f64 = 50.0;

/// At 1,000 offers/s for 5 s against an instant server, the scheduler must
/// start at least 99.9% of offers (at most 5 of 5,000 skipped). The server has
/// spare capacity (128 actors, sub-millisecond replies), so a skipped offer
/// comes from the runner or a pause of the machine, not from back-pressure.
///
/// Starting is not enough: late offers are caught up, not skipped, and the plan
/// allows 1 s of start lag (see `workload`), so the test also bounds
/// `start_lag` p95 and p99. A run that starts every offer but starts many of
/// them late must not pass.
#[test]
fn open_loop_starts_999_per_mille_of_offers_at_1000_rps() {
    let _guard = exclusive();
    retry_timing_misses(|| {
        let server = Server::start(Behaviour::Fast);
        let report = workload(&server, 1000, 5000, 128);
        starts_999_per_mille(&server, &report, 5000)
    });
}

/// The highest arrival rate `workload run` and `--rate` accept (`MAX_RATE` in
/// src/workload.rs). The two ceiling tests below send real requests at this
/// rate, and `the_accepted_rate_ceiling_is_the_rate_tested_here` fails if the
/// binary accepts a higher one, so the limit cannot rise past what this file
/// checks.
const ACCEPTED_RATE_CEILING: u32 = 2_000;

/// The 1,000 rps test at the accepted ceiling: 2,000 offers/s for 5 s against
/// an instant server, with the same 99.9% start and start-lag bounds. Offers
/// are 0.5 ms apart and take the 128 actors in turn, so each actor is reused
/// every 64 ms; a pause of the test host from about 65 ms may cost offers.
///
/// Measured on a 4-core Linux VM with a debug build: every offer started in
/// each of 6 runs of this test and of the `--rate` one below, with start lag
/// p99 0.9-1.7 ms and max 2.3-3.9 ms. With all four cores kept busy by other
/// processes, every offer still started, with p99 6-7 ms and max 11-16 ms.
#[test]
fn open_loop_starts_999_per_mille_of_offers_at_the_accepted_ceiling() {
    let _guard = exclusive();
    retry_timing_misses(|| {
        let server = Server::start(Behaviour::Fast);
        let report = workload(&server, ACCEPTED_RATE_CEILING, 5000, 128);
        starts_999_per_mille(&server, &report, 5 * u64::from(ACCEPTED_RATE_CEILING))
    });
}

/// `get --rate` at the accepted ceiling with its defaults (128 slots and the
/// default 20 ms start-lag allowance), the way a user runs it.
#[test]
fn rate_mode_starts_999_per_mille_of_offers_at_the_accepted_ceiling() {
    let _guard = exclusive();
    retry_timing_misses(|| {
        let server = Server::start(Behaviour::Fast);
        let report = rate(&server, ACCEPTED_RATE_CEILING, 5, 128);
        starts_999_per_mille(&server, &report, 5 * u64::from(ACCEPTED_RATE_CEILING))
    });
}

/// Ties `ACCEPTED_RATE_CEILING` to the binary: a plan at the ceiling passes
/// validation, one offer per second more is refused, and `--rate` refuses the
/// same rate. Nothing is sent: the plan is only previewed.
#[test]
fn the_accepted_rate_ceiling_is_the_rate_tested_here() {
    // Brief, but it starts processes; keep it out of the timed tests' way.
    let _guard = exclusive();
    let preview = |rate: u32| {
        let temp = Temp::new();
        let plan = json!({
            "workload_version": 1,
            "actors": {"a0": {}},
            "requests": {"read": {"method": "GET", "path": "/calibrate"}},
            "groups": {"load": {"actors": ["a0"], "max_in_flight": 1, "requests": ["read"]}},
            "phases": [{"name": "measured", "duration_ms": 1000, "rates": {"load": rate}}],
        });
        let path = temp.0.join("plan.json");
        serde_json::to_writer(fs::File::create_new(&path).unwrap(), &plan).unwrap();
        Command::new(env!("CARGO_BIN_EXE_rusta-pitest"))
            .current_dir(&temp.0)
            .args(["workload", "run"])
            .arg(&path)
            .output()
            .unwrap()
    };
    let accepted = preview(ACCEPTED_RATE_CEILING);
    assert!(accepted.status.success(), "{}", describe(&accepted));
    let refused = preview(ACCEPTED_RATE_CEILING + 1);
    assert_eq!(refused.status.code(), Some(1), "{}", describe(&refused));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("workload_rate_limit"),
        "{}",
        describe(&refused)
    );
    // Port 9 (discard) is never contacted: clap refuses the value first.
    let refused = Command::new(env!("CARGO_BIN_EXE_rusta-pitest"))
        .args(["get", "http://127.0.0.1:9/never", "--rate"])
        .arg((ACCEPTED_RATE_CEILING + 1).to_string())
        .args(["--duration-secs", "1"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2), "{}", describe(&refused));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains(&format!(
            "expected requests per second above 0 and up to {ACCEPTED_RATE_CEILING}"
        )),
        "{}",
        describe(&refused)
    );
}

/// Runs one offer-start test: up to three tries on GitHub's hosted Macs, one
/// everywhere else (the reason is at the top of this file). The lines go to the
/// stdout handle because `cargo test` hides what a passing test `println!`s.
fn retry_timing_misses(attempt: impl FnMut() -> Result<(), String>) {
    let github_mac = cfg!(target_os = "macos") && std::env::var_os("GITHUB_ACTIONS").is_some();
    let tries = if github_mac { 3 } else { 1 };
    let mut stdout = std::io::stdout();
    let say = |line: String| writeln!(stdout, "{line}").unwrap();
    first_clean_run(tries, say, attempt).unwrap_or_else(|miss| panic!("{miss}"));
}

/// Calls `attempt` until it is clean, at most `tries` times, and returns the
/// last miss if none was. `say` gets a line for each miss that is tried again
/// and, as a GitHub warning, one for a pass that needed more than one try.
fn first_clean_run(
    tries: u32,
    mut say: impl FnMut(String),
    mut attempt: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    let thread = thread::current();
    let test = thread.name().unwrap_or("timing test");
    let mut number = 1;
    while let Err(miss) = attempt() {
        let miss = format!("{test} missed try {number} of {tries}: {miss}");
        if number == tries {
            return Err(miss);
        }
        say(miss);
        number += 1;
    }
    if number > 1 {
        say(format!(
            "::warning::{test} passed on try {number} of {tries}"
        ));
    }
    Ok(())
}

#[test]
fn a_timing_miss_is_tried_again_while_tries_are_left() {
    // The first `misses` tries miss. Returns the result, the number of tries
    // made and the lines said.
    let play = |tries: u32, misses: u32| {
        let (mut made, mut lines) = (0, Vec::new());
        let result = first_clean_run(
            tries,
            |line| lines.push(line),
            || {
                made += 1;
                if made <= misses {
                    Err(format!("miss {made}"))
                } else {
                    Ok(())
                }
            },
        );
        (result, made, lines)
    };
    assert_eq!(play(3, 0), (Ok(()), 1, vec![]));
    let (result, made, lines) = play(3, 1);
    assert_eq!((result, made, lines.len()), (Ok(()), 2, 2), "{lines:?}");
    assert!(lines[0].ends_with(" missed try 1 of 3: miss 1"));
    assert!(lines[1].starts_with("::warning::") && lines[1].ends_with(" passed on try 2 of 3"));
    let (result, made, lines) = play(3, 3);
    assert_eq!((made, lines.len()), (3, 2), "{lines:?}");
    assert!(result.unwrap_err().ends_with(" missed try 3 of 3: miss 3"));
    let (result, made, lines) = play(1, 1);
    assert_eq!((made, lines.len()), (1, 0), "{lines:?}");
    assert!(result.unwrap_err().ends_with(" missed try 1 of 1: miss 1"));
}

/// At least 99.9% of `offered` started, all of those passed, the server saw
/// them, the verdict is `pass` (or `inconclusive` when only the generator lost
/// offers), and start lag stays within the stated bounds.
///
/// Too few starts, an offer refused because its actor or slot was busy, and too
/// much start lag are timing misses, returned as `Err` so that
/// `retry_timing_misses` may try again. Every other failed check panics, which
/// ends the test at once.
fn starts_999_per_mille(server: &Server, report: &Value, offered: u64) -> Result<(), String> {
    let counts = &report["counts"];
    let started = count(counts, "started");
    assert_eq!(count(counts, "offered"), offered, "{counts}");
    assert_eq!(count(counts, "passed"), started, "{counts}");
    assert!(
        server.served() >= started.saturating_sub(5),
        "server saw {} requests for {started} started offers: {counts}",
        server.served()
    );
    // Every started request passed, so the verdict follows from the offers that
    // did not start. The runner counts a busy actor or slot against the target,
    // but this target answers instantly, and a pause can keep one busy.
    let refused: u64 = ["actor_busy", "capacity"]
        .iter()
        .map(|reason| counts["reasons"][reason].as_u64().unwrap_or(0))
        .sum();
    let expected = if refused > 0 {
        "fail"
    } else if report["generator"]["limited"] == true {
        "inconclusive"
    } else {
        "pass"
    };
    assert_eq!(report["verdict"], expected, "{counts}");
    if started * 1000 < offered * 999 {
        return Err(format!(
            "only {started}/{offered} offers started; unsent reasons: {}",
            counts["reasons"]
        ));
    }
    if refused > 0 {
        return Err(format!(
            "{started}/{offered} offers started, but {refused} found their actor or slot busy; \
             unsent reasons: {}",
            counts["reasons"]
        ));
    }
    let lag = &report["metrics"]["start_lag"];
    let lag_p95 = ms(&lag["p95_ms"], "start_lag p95_ms");
    let lag_p99 = ms(&lag["p99_ms"], "start_lag p99_ms");
    eprintln!(
        "offer starts: {started}/{offered} started, start_lag p50 {} p95 {lag_p95} p99 {lag_p99} max {} ms, reasons {}",
        lag["p50_ms"], lag["max_ms"], counts["reasons"]
    );
    for (name, value, bound) in [
        ("p95", lag_p95, START_LAG_P95_MS),
        ("p99", lag_p99, START_LAG_P99_MS),
    ] {
        if value > bound {
            return Err(format!(
                "offers started late: start_lag {name} {value} ms > {bound} ms: {lag}"
            ));
        }
    }
    Ok(())
}

/// At 100 offers/s (10 ms apart) against an instant server with 128 idle
/// actors (more than the 100 offers a catch-up burst can hold), every offer
/// must start: an offer that is late but still within
/// `max_start_lag_ms` (1 s here) starts instead of being skipped
/// (docs/workloads.md, `catch_up_within_start_lag_allowance`).
#[test]
fn open_loop_starts_every_offer_at_100_rps() {
    let _guard = exclusive();
    let server = Server::start(Behaviour::Fast);
    let report = workload(&server, 100, 3000, 128);
    let counts = &report["counts"];
    assert_eq!(counts["offered"], 300, "{counts}");
    assert_eq!(counts["started"], 300, "{counts}");
    assert_eq!(counts["passed"], 300, "{counts}");
    assert_passes(&report);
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
    // 100 offers/s with ~2 in flight. 128 actors cover the largest catch-up
    // burst the 1 s start-lag allowance permits (100 offers), so a pause of the
    // test host costs start lag, not offers; idle actors do not change the
    // measured delay.
    let report = workload(&server, 100, 3000, 128);
    let passed = count(&report["counts"], "passed");
    assert_eq!(passed, 300, "{}", report["counts"]);
    assert_passes(&report);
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
const STALL_LENGTH: Duration = Duration::from_secs(1);
const STALL: Behaviour = Behaviour::Stall {
    after: Duration::from_secs(2),
    length: STALL_LENGTH,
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
    assert_eq!(counts["started"], 500, "{counts}");
    // A 1 s stall is well inside the 5 s request timeout, so a slow answer is
    // still an answer: the run passes, and the stall shows in the latency.
    assert_passes(&report);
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
/// ~1 s. Closed-loop percentiles cannot show it (the p99 of more than 100,000
/// fast samples is a fast sample), so the report's maximum must.
#[test]
fn direct_mode_reports_a_one_second_stall_in_max() {
    let _guard = exclusive();
    let server = Server::start(STALL);
    let report = direct(&server, 5, 1);
    let latency = &report["metrics"]["latency"];
    let max = direct_ms(latency, "max_us");
    assert!(
        max >= STALL_VISIBLE_MS,
        "max {max} ms hides the 1 s stall: {latency}"
    );
    assert!(
        max < 1500.0,
        "max {max} ms is longer than the stall: {latency}"
    );
}

/// `--rate` offers per second for the coordinated-omission test, and its
/// request slots (`-c`). Each slot holds one request and offers take the slots
/// in turn, so a slot is reused every slots ÷ rate seconds. That must be longer
/// than the stall plus a response, or offers made during the stall find their
/// slot still held and go unsent as `actor_busy` instead of being measured.
const RATE_PER_SEC: u32 = 100;
const RATE_SLOTS: u16 = 128;
// 128 slots at 100/s reuse a slot after 1.28 s, against a 1 s stall.
const _: () =
    assert!(RATE_SLOTS as u128 * 1000 > RATE_PER_SEC as u128 * (STALL_LENGTH.as_millis() + 100));

/// Coordinated omission. A closed-loop worker stops sending while the server is
/// frozen, so the frozen 20% of the run contributes one sample and the
/// closed-loop p99 stays under 1 ms: it describes the requests that were sent
/// (closed-loop service time; the max test above shows the stall). A `--rate`
/// run keeps offering on schedule, so about 20% of its requests wait in the
/// stall, and its p99 must show it: with a uniform 0-1 s wait for those, the
/// true p99 is about 950 ms, and the test requires 500 ms. It judges the
/// latency fields and does not require a particular verdict.
#[test]
fn rate_mode_p99_shows_a_server_frozen_20_percent_of_the_run() {
    let _guard = exclusive();
    let server = Server::start(STALL);
    let report = rate(&server, RATE_PER_SEC, 5, RATE_SLOTS);
    let latency = &report["metrics"]["latency"];
    let p99 = ms(&latency["p99_ms"], "p99_ms");
    let max = ms(&latency["max_ms"], "max_ms");
    assert!(
        p99 >= 500.0,
        "--rate p99 {p99} ms hides a server frozen 20% of the run: {latency}"
    );
    assert!(
        max >= STALL_VISIBLE_MS,
        "--rate max {max} ms hides the 1 s stall: {latency}"
    );
}
