//! Direct-mode accuracy: shared request budget, max and success-only latency,
//! and `--rate` running through the open-loop workload engine.
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde_json::Value;

/// A private fixture directory under target/. Its `tmp` folder is the CLI's
/// temporary directory, so tests can see that `--rate` writes nothing there.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // Runtime TMPDIR cannot redirect synthetic fixture paths.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("direct-mode-test-fixtures");
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.recursive(true).create(&root).unwrap();
        let metadata = fs::symlink_metadata(&root).unwrap();
        assert!(
            metadata.is_dir(),
            "test fixture root must be a real directory"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Refuse parents that let another user replace private fixtures.
            // Existing directories are checked, never chmodded by the tests.
            let target = fs::metadata(root.parent().unwrap()).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o022, 0);
            assert_eq!(target.permissions().mode() & 0o022, 0);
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
        if !path.starts_with(&root) || path.parent() != Some(root.as_path()) {
            panic!("test fixture directory escaped its root");
        }
        directory.create(path.join("tmp")).unwrap();
        Self(path)
    }

    /// The CLI's temporary directory (`TMPDIR`) for this fixture.
    fn tmp(&self) -> PathBuf {
        self.0.join("tmp")
    }

    /// Everything currently in the CLI's temporary directory.
    fn temporary_files(&self) -> Vec<PathBuf> {
        fs::read_dir(self.tmp())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect()
    }

    fn report_path(&self) -> String {
        self.0.join("result.json").to_str().unwrap().to_owned()
    }

    fn report_text(&self) -> String {
        fs::read_to_string(self.0.join("result.json")).unwrap()
    }

    fn report(&self) -> Value {
        serde_json::from_str(&self.report_text()).unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug)]
struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// One thread per connection; every response closes its connection.
struct Server {
    url: String,
    stop: Arc<AtomicBool>,
    worker: JoinHandle<Vec<Request>>,
}

impl Server {
    fn start(handler: impl Fn(&Request, &mut TcpStream) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);
        let handler = Arc::new(handler);
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut workers = Vec::new();
            while !server_stop.load(Ordering::Relaxed) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let handler = Arc::clone(&handler);
                        workers.push(thread::spawn(move || {
                            stream
                                .set_read_timeout(Some(Duration::from_secs(2)))
                                .unwrap();
                            let request = read_request(&mut stream)?;
                            handler(&request, &mut stream);
                            Some(request)
                        }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => panic!("test server accept failed: {error}"),
                }
            }
            workers
                .into_iter()
                .filter_map(|worker| worker.join().unwrap())
                .collect()
        });
        Self { url, stop, worker }
    }

    fn finish(self) -> Vec<Request> {
        self.stop.store(true, Ordering::Relaxed);
        self.worker.join().unwrap()
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut start = line.split_whitespace();
    let method = start.next()?.to_owned();
    let path = start.next()?.to_owned();
    let mut headers = Vec::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim_end().split_once(':')?;
        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .map_or(0, |(_, value)| value.parse::<usize>().unwrap());
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        path,
        headers,
        body,
    })
}

fn respond(stream: &mut TcpStream, status: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
    );
}

/// The CLI with piped output. Its temporary directory is the fixture's `tmp`
/// folder, so a test can check that nothing was written there.
fn cli(args: &[&str], tmp: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rusta-pitest"));
    command
        .args(args)
        .env("NO_PROXY", "*")
        .env("no_proxy", "*")
        .env("TMPDIR", tmp.tmp())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Kills the child if the test fails before it is waited for.
struct KillOnDrop(Option<Child>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait(mut child: Child) -> Output {
    let deadline = Instant::now() + Duration::from_secs(8);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!("CLI did not finish within eight seconds: {output:?}");
        }
        thread::sleep(Duration::from_millis(5));
    }
    child.wait_with_output().unwrap()
}

fn run(args: &[&str], tmp: &TempDir) -> Output {
    wait(cli(args, tmp).spawn().unwrap())
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|candidate| candidate == line)
}

/// The milliseconds after `label` on the latency line following `heading`.
fn latency_ms(stdout: &str, heading: &str, label: &str) -> f64 {
    let mut lines = stdout.lines();
    lines.find(|line| line.starts_with(heading)).unwrap();
    let line = lines.next().unwrap();
    let field = line
        .split('|')
        .find_map(|field| field.trim().strip_prefix(label))
        .unwrap_or_else(|| panic!("no {label} in {line:?}"));
    field
        .trim()
        .trim_end_matches(" ms")
        .trim_start_matches(':')
        .trim()
        .parse()
        .unwrap()
}

/// Started and unsent offers from a saved `--rate` report, after checking
/// that every offer is accounted for and the server saw every started one.
fn rate_counts(report: &Value, offered: u64, requests: &[Request]) -> (u64, u64) {
    let counts = &report["counts"];
    let started = counts["started"].as_u64().unwrap();
    let unsent = counts["unsent"].as_u64().unwrap();
    assert_eq!(counts["offered"].as_u64(), Some(offered), "{report}");
    assert_eq!(started + unsent, offered, "{report}");
    assert_eq!(requests.len() as u64, started, "{report}");
    (started, unsent)
}

/// A run with no unsent offer must pass; one with an unsent offer must not.
/// The exact failing label and exit code are left to the engine's verdict.
fn assert_passes_unless_unsent(output: &Output, report: &Value, unsent: u64) {
    let text = stdout(output);
    if unsent == 0 {
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(has_line(&text, "Verdict: PASS"), "{text}");
        assert_eq!(report["passed"], true);
        assert_eq!(report["verdict"], "pass");
        assert_eq!(report["generator"]["limited"], false);
    } else {
        assert_ne!(output.status.code(), Some(0), "{output:?}");
        assert!(!has_line(&text, "Verdict: PASS"), "{text}");
        // Losses only to this client's scheduling are inconclusive, exit 3.
        if report["generator"]["limited"] == true && report["verdict"] == "inconclusive" {
            assert_eq!(output.status.code(), Some(3), "{output:?}");
            assert!(has_line(&text, "Verdict: INCONCLUSIVE"), "{text}");
        }
    }
}

#[test]
fn a_slow_request_does_not_strand_the_rest_of_a_counted_run() {
    // The first request stalls. With a shared budget, the other worker sends
    // every remaining request during the stall instead of a fixed half.
    let slow_done = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(AtomicUsize::new(0));
    let during_stall = Arc::new(AtomicUsize::new(0));
    let (done, count, overlap) = (
        Arc::clone(&slow_done),
        Arc::clone(&seen),
        Arc::clone(&during_stall),
    );
    let server = Server::start(move |_, stream| {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            thread::sleep(Duration::from_millis(1500));
            done.store(true, Ordering::SeqCst);
        } else if !done.load(Ordering::SeqCst) {
            overlap.fetch_add(1, Ordering::SeqCst);
        }
        respond(stream, "200 OK");
    });
    let dir = TempDir::new();
    let output = run(
        &[
            "get",
            &format!("{}/count", server.url),
            "-n",
            "21",
            "-c",
            "2",
        ],
        &dir,
    );
    let requests = server.finish();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(requests.len(), 21);
    assert_eq!(
        during_stall.load(Ordering::SeqCst),
        20,
        "{}",
        stdout(&output)
    );
}

#[test]
fn direct_runs_report_the_maximum_and_a_success_only_latency() {
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = Arc::clone(&calls);
    let server = Server::start(move |_, stream| {
        if server_calls.fetch_add(1, Ordering::SeqCst) == 3 {
            thread::sleep(Duration::from_millis(1500));
            respond(stream, "500 Internal Server Error");
        } else {
            respond(stream, "200 OK");
        }
    });
    let dir = TempDir::new();
    let output = run(
        &[
            "--output",
            &dir.report_path(),
            "get",
            &format!("{}/mixed", server.url),
            "-n",
            "10",
        ],
        &dir,
    );
    server.finish();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let text = stdout(&output);
    assert!(latency_ms(&text, "Latency:", "max") >= 1500.0, "{text}");
    assert!(
        latency_ms(&text, "Success latency:", "max") < 1500.0,
        "{text}"
    );
    assert!(
        text.contains(
            "For latency work, rerun with get, post or target and --rate PER_SEC --duration-secs N."
        ),
        "{text}"
    );

    let metrics = &dir.report()["runs"][0]["report"]["metrics"];
    assert_eq!(metrics["latency"]["samples"], 10);
    assert!(metrics["latency"]["max_us"].as_u64().unwrap() >= 1_500_000);
    assert_eq!(metrics["success_latency"]["samples"], 9);
    assert!(metrics["success_latency"]["max_us"].as_u64().unwrap() < 1_500_000);
    for latency in [&metrics["latency"], &metrics["success_latency"]] {
        assert!(latency["p99_us"].as_u64() <= latency["max_us"].as_u64());
    }
}

#[test]
fn rate_runs_fixed_arrivals_through_the_open_loop_engine() {
    let server = Server::start(|_, stream| respond(stream, "200 OK"));
    let base = server.url.clone();
    let dir = TempDir::new();
    let output = run(
        &[
            "--output",
            &dir.report_path(),
            "get",
            &format!("{base}/rated?x=1&y=GETMARK"),
            "--rate",
            "20",
            "--duration-secs",
            "1",
            "-c",
            "20",
        ],
        &dir,
    );
    let requests = server.finish();
    let text = stdout(&output);
    let report = dir.report();
    let (started, unsent) = rate_counts(&report, 20, &requests);
    // Each offer has its own slot, so only this client's own scheduling can leave one unsent.
    for reason in report["counts"]["reasons"].as_object().unwrap().keys() {
        assert!(
            ["passed", "scheduler_late"].contains(&reason.as_str()),
            "{reason}: {text}"
        );
    }
    assert!(started >= 1, "{text}");
    assert!(requests.iter().all(|request| request.method == "GET"));
    assert!(
        requests
            .iter()
            .all(|request| request.path == "/rated?x=1&y=GETMARK")
    );
    for line in [
        "Mode: HTTP/1.1, fixed rate, open loop",
        &format!("GET {base}/rated (query redacted)"),
        "Requested rate: 20 /s for 1 s, at most 20 in flight",
        &format!("Offered: 20 | Started: {started} | Unsent: {unsent}"),
    ] {
        assert!(has_line(&text, line), "{line:?} in {text}");
    }
    assert_passes_unless_unsent(&output, &report, unsent);
    assert!(latency_ms(&text, "Latency:", "max") > 0.0, "{text}");
    for heading in ["Latency:", "Start lag:"] {
        let max = latency_ms(&text, heading, "max");
        for label in ["p50", "p95", "p99"] {
            assert!(latency_ms(&text, heading, label) <= max, "{text}");
        }
    }
    // The terminal gets a summary; the full workload report goes to --output.
    assert!(!text.contains("\"schema_version\""), "{text}");

    assert_eq!(report["kind"], "workload");
    assert_eq!(report["measurement"]["load_model"], "fixed_arrival");
    assert_eq!(report["direct"]["rate_per_sec"], 20);
    assert_eq!(report["direct"]["max_in_flight"], 20);
    assert_eq!(report["direct"]["url"], format!("{base}/rated"));
    assert_eq!(report["direct"]["query_redacted"], true);
    // Query values stay out of the terminal and the saved report.
    for printed in [text, stderr(&output), dir.report_text()] {
        assert!(!printed.contains("GETMARK"), "{printed}");
    }
    // The plan is built in memory; nothing goes to the temporary directory.
    assert!(
        dir.temporary_files().is_empty(),
        "{:?}",
        dir.temporary_files()
    );
}

#[test]
fn rate_accepts_fractions_of_one_request_per_second() {
    let server = Server::start(|_, stream| respond(stream, "200 OK"));
    let dir = TempDir::new();
    let output = run(
        &[
            "--output",
            &dir.report_path(),
            "get",
            &format!("{}/slow-rate", server.url),
            "--rate",
            "2.5",
            "--duration-secs",
            "2",
        ],
        &dir,
    );
    let requests = server.finish();
    let text = stdout(&output);
    let report = dir.report();
    // 2.5 per second for 2 seconds is five offers, 400 ms apart.
    let (_, unsent) = rate_counts(&report, 5, &requests);
    assert!(
        has_line(
            &text,
            "Requested rate: 2.5 /s for 2 s, at most 128 in flight"
        ),
        "{text}"
    );
    assert_eq!(report["direct"]["rate_per_sec"], 2.5);
    assert_eq!(report["phases"][0]["rates"]["direct"], 2.5);
    let scheduled: Vec<f64> = report["evidence"]["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["scheduled_ms"].as_f64().unwrap())
        .collect();
    assert_eq!(scheduled, [0.0, 400.0, 800.0, 1200.0, 1600.0], "{report}");
    assert_passes_unless_unsent(&output, &report, unsent);
    // The last line names the result and the run the saved report carries.
    let errors = stderr(&output);
    let last = errors.lines().last().unwrap();
    let result = report["verdict"].as_str().unwrap().to_ascii_uppercase();
    let prefix = format!(
        "Result: {result} | run {} | started ",
        report["run_id"].as_str().unwrap()
    );
    assert!(last.starts_with(&prefix), "{last}");
}

#[test]
fn rate_post_sends_the_json_body_and_reports_failures() {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let server_bodies = Arc::clone(&bodies);
    let server = Server::start(move |request, stream| {
        server_bodies.lock().unwrap().push(request.body.clone());
        respond(stream, "503 Service Unavailable");
    });
    let dir = TempDir::new();
    let output = run(
        &[
            "--output",
            &dir.report_path(),
            "post",
            &format!("{}/write?k=QUERYMARK", server.url),
            "--json",
            r#"{"a":"BODYMARK"}"#,
            "--rate",
            "10",
            "--duration-secs",
            "1",
        ],
        &dir,
    );
    let requests = server.finish();
    let text = stdout(&output);
    let report = dir.report();
    let (started, _) = rate_counts(&report, 10, &requests);
    assert!(started >= 1, "{text}");
    assert_ne!(output.status.code(), Some(0), "{output:?}");
    assert!(requests.iter().all(|request| {
        request.method == "POST"
            && request.path == "/write?k=QUERYMARK"
            && request
                .headers
                .iter()
                .any(|(name, value)| name == "content-type" && value == "application/json")
    }));
    assert!(
        bodies
            .lock()
            .unwrap()
            .iter()
            .all(|body| body == br#"{"a":"BODYMARK"}"#)
    );
    assert!(
        text.contains(&format!("unexpected_status={started}")),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "Note: {started} of {started} completed attempts failed and are included above"
        )),
        "{text}"
    );
    assert!(!has_line(&text, "Verdict: PASS"), "{text}");
    // Neither the query value nor the body reaches the terminal or the report.
    for printed in [text, stderr(&output), dir.report_text()] {
        assert!(!printed.contains("QUERYMARK"), "{printed}");
        assert!(!printed.contains("BODYMARK"), "{printed}");
    }
    assert!(
        dir.temporary_files().is_empty(),
        "{:?}",
        dir.temporary_files()
    );
}

#[test]
fn rate_counts_offers_a_busy_slot_could_not_start() {
    let server = Server::start(|_, stream| {
        thread::sleep(Duration::from_millis(300));
        respond(stream, "200 OK");
    });
    let dir = TempDir::new();
    let output = run(
        &[
            "--output",
            &dir.report_path(),
            "get",
            &format!("{}/busy", server.url),
            "--rate",
            "20",
            "--duration-secs",
            "1",
            "-c",
            "1",
        ],
        &dir,
    );
    let requests = server.finish();
    let text = stdout(&output);
    let (_, unsent) = rate_counts(&dir.report(), 20, &requests);
    assert!(unsent > 0, "{text}");
    assert!(
        has_line(&text, "Note: unsent offers were never measured."),
        "{text}"
    );
    assert_ne!(output.status.code(), Some(0), "{output:?}");
    assert!(!has_line(&text, "Verdict: PASS"), "{text}");
}

#[test]
fn rate_applies_the_expected_status() {
    let server = Server::start(|_, stream| respond(stream, "503 Service Unavailable"));
    let dir = TempDir::new();
    let output = run(
        &[
            "--output",
            &dir.report_path(),
            "get",
            &format!("{}/down", server.url),
            "--rate",
            "5",
            "--duration-secs",
            "1",
            "--expect-status",
            "503",
        ],
        &dir,
    );
    let requests = server.finish();
    let text = stdout(&output);
    let report = dir.report();
    let (_, unsent) = rate_counts(&report, 5, &requests);
    assert_eq!(report["direct"]["expect_status"], 503);
    assert!(!text.contains("unexpected_status"), "{text}");
    assert_passes_unless_unsent(&output, &report, unsent);
}

#[test]
fn rate_sends_headers_and_cookies_without_saving_their_values() {
    let server = Server::start(|_, stream| respond(stream, "200 OK"));
    let dir = TempDir::new();
    let output = wait(
        cli(
            &[
                "--output",
                &dir.report_path(),
                "post",
                &format!("{}/private", server.url),
                "--rate",
                "5",
                "--duration-secs",
                "1",
                "--json",
                "{}",
                "-H",
                "Content-Type: application/merge-patch+json",
                "--header-env",
                "Authorization=RUSTA_RATE_AUTH",
                "--cookie-env",
                "session=RUSTA_RATE_SESSION",
            ],
            &dir,
        )
        .env("RUSTA_RATE_AUTH", "Bearer rate-header-secret")
        .env("RUSTA_RATE_SESSION", "rate-cookie-secret")
        .spawn()
        .unwrap(),
    );
    let requests = server.finish();
    let text = stdout(&output);
    let report = dir.report();
    let (started, unsent) = rate_counts(&report, 5, &requests);
    assert!(started >= 1, "{text}");
    for request in &requests {
        let values = |wanted: &str| -> Vec<&str> {
            request
                .headers
                .iter()
                .filter(|(name, _)| name == wanted)
                .map(|(_, value)| value.as_str())
                .collect()
        };
        assert_eq!(values("authorization"), ["Bearer rate-header-secret"]);
        assert_eq!(values("cookie"), ["session=rate-cookie-secret"]);
        // An explicit Content-Type replaces the --json default.
        assert_eq!(values("content-type"), ["application/merge-patch+json"]);
        assert_eq!(request.body, b"{}");
    }
    assert!(
        has_line(
            &text,
            "Headers sent: authorization, content-type, cookie (values hidden)"
        ),
        "{text}"
    );
    assert_eq!(
        report["direct"]["header_names"],
        serde_json::json!(["authorization", "content-type", "cookie"])
    );
    assert_passes_unless_unsent(&output, &report, unsent);
    for printed in [text, stderr(&output), dir.report_text()] {
        for secret in ["rate-header-secret", "rate-cookie-secret"] {
            assert!(!printed.contains(secret), "{printed}");
        }
    }
}

#[test]
fn header_and_cookie_values_can_come_from_files() {
    let server = Server::start(|_, stream| respond(stream, "200 OK"));
    let url = server.url.clone();
    let dir = TempDir::new();
    // Docker secrets end with a line break when written with echo or an editor.
    let header_file = dir.0.join("authorization");
    let cookie_file = dir.0.join("session");
    let named_file = dir.0.join("tenant");
    fs::write(&header_file, "Bearer file-header-private\n").unwrap();
    fs::write(&cookie_file, "file-cookie-private\r\n").unwrap();
    fs::write(&named_file, "file-tenant-private\n").unwrap();
    let output = wait(
        cli(
            &[
                "--output",
                &dir.report_path(),
                "get",
                &format!("{}/private", server.url),
                "--header-file",
                &format!("Authorization={}", header_file.display()),
                "--cookie-file",
                &format!("session={}", cookie_file.display()),
                "--header-env",
                "X-Tenant=RUSTA_TENANT",
            ],
            &dir,
        )
        .env_remove("RUSTA_TENANT")
        .env("RUSTA_TENANT_FILE", &named_file)
        .spawn()
        .unwrap(),
    );
    let requests = server.finish();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(requests.len(), 1);
    let values = |wanted: &str| -> Vec<&str> {
        requests[0]
            .headers
            .iter()
            .filter(|(name, _)| name == wanted)
            .map(|(_, value)| value.as_str())
            .collect()
    };
    assert_eq!(values("authorization"), ["Bearer file-header-private"]);
    assert_eq!(values("cookie"), ["session=file-cookie-private"]);
    assert_eq!(values("x-tenant"), ["file-tenant-private"]);
    let report = dir.report();
    assert_eq!(
        report["runs"][0]["report"]["request"]["header_names"],
        serde_json::json!(["authorization", "cookie", "x-tenant"])
    );
    for printed in [stdout(&output), stderr(&output), dir.report_text()] {
        for private in [
            "file-header-private",
            "file-cookie-private",
            "file-tenant-private",
        ] {
            assert!(!printed.contains(private), "{printed}");
        }
    }

    // A file that cannot be read stops the run before any request.
    let output = run(
        &[
            "get",
            &format!("{url}/never"),
            "--header-file",
            "Authorization=/nonexistent/file-path-private",
        ],
        &dir,
    );
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let error = stderr(&output);
    assert!(
        error.contains("--header-file authorization: the file cannot be read"),
        "{error}"
    );
    assert!(!error.contains("file-path-private"), "{error}");
}

/// `--rate` holds its plan and JSON body in memory: nothing appears in the
/// CLI's temporary directory while a POST run is in flight. SIGTERM stops the
/// run as Ctrl-C does: it drains, saves an interrupted report and leaves no
/// temporary file behind. (SIGHUP is not tested: a runner started under
/// `nohup` passes it on as ignored.)
#[cfg(unix)]
#[test]
fn rate_writes_nothing_to_disk_and_saves_an_interrupted_report_when_terminated() {
    let arrived = Arc::new(AtomicUsize::new(0));
    let server_arrived = Arc::clone(&arrived);
    let server = Server::start(move |_, stream| {
        server_arrived.fetch_add(1, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(200));
        respond(stream, "200 OK");
    });
    let dir = TempDir::new();
    let mut child = KillOnDrop(Some(
        cli(
            &[
                "--output",
                &dir.report_path(),
                "post",
                &format!("{}/slow?token=QUERYMARK", server.url),
                "--json",
                r#"{"password":"BODYMARK"}"#,
                "--rate",
                "2",
                "--duration-secs",
                "4",
            ],
            &dir,
        )
        .spawn()
        .unwrap(),
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    while arrived.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "no request arrived in time");
        thread::sleep(Duration::from_millis(5));
    }
    // The run is under way with its body loaded.
    assert!(
        dir.temporary_files().is_empty(),
        "{:?}",
        dir.temporary_files()
    );

    let pid = child.0.as_ref().unwrap().id().to_string();
    let killed = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("this test needs the kill command");
    assert!(killed.success());
    let output = wait(child.0.take().unwrap());
    server.finish();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(dir.report()["interrupted"], true);
    assert!(
        dir.temporary_files().is_empty(),
        "{:?}",
        dir.temporary_files()
    );
    let leftovers: Vec<_> = fs::read_dir(&dir.0)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn invalid_rate_options_fail_before_connecting() {
    let server = Server::start(|_, stream| respond(stream, "200 OK"));
    let url = format!("{}/never", server.url);
    let credentials = url.replace("http://", "http://user:secret@");
    let flag = format!("{url}?flagMARK");
    let slash = format!("{}/c%2Fd", server.url);
    let body = format!(r#"{{"a":"{}"}}"#, "x".repeat(70_000));
    let dir = TempDir::new();
    for (args, code, message) in [
        (vec!["get", &url, "--rate", "10"], 2, "--duration-secs"),
        (
            vec!["get", &url, "--rate", "0", "--duration-secs", "1"],
            2,
            "expected requests per second above 0 and up to 2000",
        ),
        (
            vec!["get", &url, "--rate", "2001", "--duration-secs", "1"],
            2,
            "expected requests per second above 0 and up to 2000",
        ),
        (
            vec!["get", &url, "--rate", "0.1234567", "--duration-secs", "1"],
            2,
            "with at most 6 decimal places",
        ),
        (
            vec!["get", &url, "--rate=-1", "--duration-secs", "1"],
            2,
            "expected requests per second above 0 and up to 2000",
        ),
        (
            vec!["get", &url, "--rate", "10", "-n", "5"],
            2,
            "--requests",
        ),
        (
            vec![
                "get",
                &url,
                "--rate",
                "10",
                "--duration-secs",
                "1",
                "-c",
                "129",
            ],
            1,
            "--rate allows at most 128 request slots (--concurrency)",
        ),
        (
            vec!["get", &credentials, "--rate", "10", "--duration-secs", "1"],
            1,
            "--rate does not send credentials embedded in the URL",
        ),
        (
            vec!["get", &flag, "--rate", "10", "--duration-secs", "1"],
            1,
            "--rate cannot send this query unchanged",
        ),
        (
            vec!["get", &url, "--rate", "2000", "--duration-secs", "501"],
            1,
            "--rate times --duration-secs may offer at most 1,000,000 requests",
        ),
        (
            vec!["get", &url, "--rate", "1", "--duration-secs", "3601"],
            1,
            "--rate allows --duration-secs of at most 3600",
        ),
        (
            vec![
                "get",
                &url,
                "--rate",
                "1",
                "--duration-secs",
                "1",
                "--timeout-ms",
                "300001",
            ],
            1,
            "--rate allows --timeout-ms of at most 300000",
        ),
        (
            vec![
                "post",
                &url,
                "--json",
                &body,
                "--rate",
                "1",
                "--duration-secs",
                "1",
            ],
            1,
            "--rate allows a --json body of at most 65536 bytes",
        ),
        (
            vec!["get", &slash, "--rate", "1", "--duration-secs", "1"],
            1,
            "--rate does not accept this URL path",
        ),
    ] {
        let output = run(&args, &dir);
        assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
        let error = stderr(&output);
        assert!(error.contains(message), "{message:?} in {error}");
        // Errors never echo credentials or query values.
        assert!(!error.contains("secret"), "{error}");
        assert!(!error.contains("MARK"), "{error}");
    }
    assert!(server.finish().is_empty());
    // Nothing reaches the temporary directory, even when the engine refuses a path.
    assert!(
        dir.temporary_files().is_empty(),
        "{:?}",
        dir.temporary_files()
    );
}
