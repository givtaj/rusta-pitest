//! Direct-mode accuracy: shared request budget, max and success-only latency,
//! and `--rate` running through the open-loop workload engine.
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde_json::Value;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "rusta-pitest-direct-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn report_path(&self) -> String {
        self.0.join("result.json").to_str().unwrap().to_owned()
    }

    fn report(&self) -> Value {
        serde_json::from_slice(&fs::read(self.0.join("result.json")).unwrap()).unwrap()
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

fn run(args: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rusta-pitest"))
        .args(args)
        .env("NO_PROXY", "*")
        .env("no_proxy", "*")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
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

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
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

#[test]
fn a_slow_request_does_not_strand_the_rest_of_a_counted_run() {
    // The first request stalls. With a shared budget, the other worker sends
    // every remaining request during the stall instead of a fixed half.
    let slow_pending = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(AtomicUsize::new(0));
    let during_stall = Arc::new(AtomicUsize::new(0));
    let (pending, count, overlap) = (
        Arc::clone(&slow_pending),
        Arc::clone(&seen),
        Arc::clone(&during_stall),
    );
    let server = Server::start(move |_, stream| {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            pending.store(true, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(1500));
            pending.store(false, Ordering::SeqCst);
        } else if pending.load(Ordering::SeqCst) {
            overlap.fetch_add(1, Ordering::SeqCst);
        }
        respond(stream, "200 OK");
    });
    let output = run(&[
        "get",
        &format!("{}/count", server.url),
        "-n",
        "21",
        "-c",
        "2",
    ]);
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
            thread::sleep(Duration::from_millis(400));
            respond(stream, "500 Internal Server Error");
        } else {
            respond(stream, "200 OK");
        }
    });
    let dir = TempDir::new();
    let output = run(&[
        "--output",
        &dir.report_path(),
        "get",
        &format!("{}/mixed", server.url),
        "-n",
        "10",
    ]);
    server.finish();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let text = stdout(&output);
    assert!(latency_ms(&text, "Latency:", "max") >= 400.0, "{text}");
    assert!(
        latency_ms(&text, "Success latency:", "max") < 400.0,
        "{text}"
    );
    assert!(text.contains("use --rate for latency work"), "{text}");

    let metrics = &dir.report()["runs"][0]["report"]["metrics"];
    assert_eq!(metrics["latency"]["samples"], 10);
    assert!(metrics["latency"]["max_us"].as_u64().unwrap() >= 400_000);
    assert_eq!(metrics["success_latency"]["samples"], 9);
    assert!(metrics["success_latency"]["max_us"].as_u64().unwrap() < 400_000);
    for latency in [&metrics["latency"], &metrics["success_latency"]] {
        assert!(latency["p99_us"].as_u64() <= latency["max_us"].as_u64());
    }
}

#[test]
fn rate_runs_fixed_arrivals_through_the_open_loop_engine() {
    let server = Server::start(|_, stream| respond(stream, "200 OK"));
    let base = server.url.clone();
    let dir = TempDir::new();
    let output = run(&[
        "--output",
        &dir.report_path(),
        "get",
        &format!("{base}/rated?x=1&y=two"),
        "--rate",
        "20",
        "--duration-secs",
        "1",
        "-c",
        "4",
    ]);
    let requests = server.finish();
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(requests.len(), 20);
    assert!(requests.iter().all(|request| request.method == "GET"));
    assert!(
        requests
            .iter()
            .all(|request| request.path == "/rated?x=1&y=two")
    );
    for line in [
        "Mode: HTTP/1.1, fixed rate, open loop",
        "Requested rate: 20 /s for 1 s, at most 4 in flight",
        "Offered: 20 | Started: 20 | Unsent: 0",
        "Verdict: PASS",
    ] {
        assert!(
            text.lines().any(|candidate| candidate == line),
            "{line:?} in {text}"
        );
    }
    assert!(latency_ms(&text, "Latency:", "max") > 0.0, "{text}");
    // The terminal gets a summary; the full workload report goes to --output.
    assert!(!text.contains("\"schema_version\""), "{text}");

    let report = dir.report();
    assert_eq!(report["kind"], "workload");
    assert_eq!(report["passed"], true);
    assert_eq!(report["measurement"]["load_model"], "fixed_arrival");
    assert_eq!(report["counts"]["offered"], 20);
    assert_eq!(report["direct"]["rate_per_sec"], 20);
    assert_eq!(report["direct"]["max_in_flight"], 4);
    assert_eq!(report["direct"]["url"], format!("{base}/rated"));
    assert_eq!(report["direct"]["query_redacted"], true);
}

#[test]
fn rate_post_sends_the_json_body_and_reports_failures() {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let server_bodies = Arc::clone(&bodies);
    let server = Server::start(move |request, stream| {
        server_bodies.lock().unwrap().push(request.body.clone());
        respond(stream, "503 Service Unavailable");
    });
    let output = run(&[
        "post",
        &format!("{}/write", server.url),
        "--json",
        r#"{"a":1}"#,
        "--rate",
        "10",
        "--duration-secs",
        "1",
    ]);
    let requests = server.finish();
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(requests.len(), 10);
    assert!(requests.iter().all(|request| {
        request.method == "POST"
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
            .all(|body| body == br#"{"a":1}"#)
    );
    assert!(text.contains("unexpected_status=10"), "{text}");
    assert!(text.lines().any(|line| line == "Verdict: FAIL"), "{text}");
}

#[test]
fn invalid_rate_options_fail_before_connecting() {
    let server = Server::start(|_, stream| respond(stream, "200 OK"));
    let url = format!("{}/never", server.url);
    let credentials = url.replace("http://", "http://user:secret@");
    for (args, code) in [
        (vec!["get", &url, "--rate", "10"], 2),
        (vec!["get", &url, "--rate", "0", "--duration-secs", "1"], 2),
        (
            vec!["get", &url, "--rate", "10001", "--duration-secs", "1"],
            2,
        ),
        (vec!["get", &url, "--rate", "10", "-n", "5"], 2),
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
        ),
        (
            vec!["get", &credentials, "--rate", "10", "--duration-secs", "1"],
            1,
        ),
    ] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
    }
    assert!(server.finish().is_empty());
}
