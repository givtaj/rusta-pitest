use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU32, Ordering},
    thread::{self, JoinHandle},
};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "rusta-pitest-doctor-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    /// Every path below the folder, sorted.
    fn files(&self) -> Vec<String> {
        fn walk(folder: &Path, root: &Path, found: &mut Vec<String>) {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                found.push(path.strip_prefix(root).unwrap().display().to_string());
                if path.is_dir() {
                    walk(&path, root, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.0, &self.0, &mut found);
        found.sort();
        found
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn doctor(directory: &TempDir, args: &[&str]) -> Output {
    doctor_with_env(directory, args, &[])
}

fn doctor_with_env(directory: &TempDir, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rusta-pitest"))
        .current_dir(&directory.0)
        .arg("doctor")
        .args(args)
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

fn lines(output: &Output) -> Vec<String> {
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Answer connections with one fixed response until a test asks for the
/// requests: the head of each one, lowercase.
fn serve(response: &'static str) -> (String, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        let mut heads = Vec::new();
        loop {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = String::new();
            for line in BufReader::new(&stream).lines() {
                let line = line.unwrap();
                if line == "stop" {
                    return heads;
                }
                if line.is_empty() {
                    break;
                }
                head.push_str(&line.to_ascii_lowercase());
                head.push('\n');
            }
            heads.push(head);
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    (origin, worker)
}

fn requests(origin: &str, worker: JoinHandle<Vec<String>>) -> Vec<String> {
    let address = origin.strip_prefix("http://").unwrap();
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    stream.write_all(b"stop\n").unwrap();
    worker.join().unwrap()
}

/// An address on this computer where nothing listens.
fn closed_port() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().to_string()
}

#[test]
fn a_sound_setup_passes_with_one_get_and_no_file_written() {
    let directory = TempDir::new();
    fs::create_dir(directory.0.join("reports")).unwrap();
    fs::write(directory.0.join("cookie.txt"), "cookie-secret\n").unwrap();
    let before = directory.files();
    let (origin, worker) =
        serve("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let url = format!("{origin}/orders?key=query-secret");
    let output = doctor_with_env(
        &directory,
        &[
            &url,
            "--header-env",
            "X-Key=RUSTA_DOCTOR_KEY",
            "--cookie-file",
            "token=cookie.txt",
            "--output",
            "reports/check-{time}.json",
        ],
        &[("RUSTA_DOCTOR_KEY", "header-secret")],
    );
    let requests = requests(&origin, worker);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        lines(&output),
        [
            "PASS — HTTP client: starts".to_owned(),
            "PASS — Report file: the name is free and its folder is writable".to_owned(),
            "PASS — Headers and cookies: cookie, x-key can be sent".to_owned(),
            format!("PASS — Target: {origin} answered one GET with status 401"),
        ]
    );
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(directory.files(), before);
    // The request is the URL alone: no credential leaves for a setup check.
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(requests[0].starts_with("get /orders?key=query-secret http/1.1\n"));
    for name in ["x-key", "cookie"] {
        assert!(!requests[0].contains(name), "{requests:?}");
    }
}

#[test]
fn every_problem_is_one_line_with_its_fix_and_the_exit_code_is_1() {
    let directory = TempDir::new();
    fs::write(directory.0.join("check.json"), "sentinel").unwrap();
    let address = closed_port();
    let output = doctor(
        &directory,
        &[
            &format!("http://{address}/orders"),
            "--cookie-env",
            "token=RUSTA_DOCTOR_UNSET",
            "--output",
            "check.json",
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let lines = lines(&output);
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(lines[0], "PASS — HTTP client: starts");
    assert_eq!(
        lines[1],
        "FAIL — Report file: report already exists. Choose a new file name, such as \
         check-{time}.json."
    );
    assert_eq!(
        lines[2],
        "FAIL — Headers and cookies: --cookie-env token: environment variable \
         RUSTA_DOCTOR_UNSET is not set or is not UTF-8, and RUSTA_DOCTOR_UNSET_FILE does not \
         name a file. Correct the option, or the variable or file it names."
    );
    assert!(
        lines[3].starts_with(&format!(
            "FAIL — Target: no answer from http://{address}: Connection refused"
        )),
        "{lines:?}"
    );
    assert!(
        lines[3].ends_with(
            "Start the service or correct the port; inside a container, 127.0.0.1 is the \
             container itself."
        ),
        "{lines:?}"
    );
    assert_eq!(
        fs::read_to_string(directory.0.join("check.json")).unwrap(),
        "sentinel"
    );
}

#[test]
fn without_arguments_it_says_what_it_could_check() {
    let directory = TempDir::new();
    let output = doctor(&directory, &[]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        lines(&output),
        [
            "PASS — HTTP client: starts",
            "SKIP — Report file: add --output FILE to check where a report would go",
            "SKIP — Headers and cookies: add the header and cookie options of your command",
            "SKIP — Target: add a URL to send it one GET",
        ]
    );
    assert!(directory.files().is_empty());
}

#[test]
fn a_destination_that_a_run_would_refuse_fails_without_a_write() {
    let directory = TempDir::new();
    fs::write(directory.0.join("existing.json"), "sentinel").unwrap();
    fs::create_dir(directory.0.join("folder")).unwrap();
    let before = directory.files();
    for (destination, advice) in [
        ("existing.json", "Choose a new file name"),
        ("folder", "Choose a new file name"),
        ("folder/", "Choose a new file name"),
        ("missing/result.json", "Create the folder first"),
        (
            "existing.json/result.json",
            "Choose a folder this user can write to",
        ),
    ] {
        let output = doctor(&directory, &["--output", destination]);
        assert_eq!(output.status.code(), Some(1), "{destination:?}: {output:?}");
        let line = &lines(&output)[1];
        assert!(line.starts_with("FAIL — Report file: "), "{line}");
        assert!(line.contains(advice), "{destination:?}: {line}");
    }
    let output = doctor(&directory, &["--output", "check-{date}.json"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(directory.files(), before);
}

#[cfg(unix)]
#[test]
fn a_folder_this_user_cannot_write_to_fails() {
    use std::os::unix::fs::PermissionsExt;

    let directory = TempDir::new();
    let blocked = directory.0.join("blocked");
    fs::create_dir(&blocked).unwrap();
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o500)).unwrap();
    // A privileged test process can bypass directory write permissions.
    let privileged = fs::write(blocked.join("probe"), "").is_ok();
    let output = doctor(&directory, &["--output", "blocked/result.json"]);
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700)).unwrap();
    if privileged {
        return;
    }
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let line = &lines(&output)[1];
    assert!(
        line.starts_with("FAIL — Report file: Permission denied")
            && line.ends_with("Choose a folder this user can write to."),
        "{line}"
    );
    assert_eq!(fs::read_dir(blocked).unwrap().count(), 0);
}

#[test]
fn no_check_repeats_a_secret() {
    let directory = TempDir::new();
    fs::write(directory.0.join("spaced"), "file-secret x").unwrap();
    let refused = format!(
        "http://user-secret:pass-secret@{}/path-secret?key=query-secret#part-secret",
        closed_port()
    );
    let (origin, worker) = serve("not http\r\n\r\n");
    let odd_answer = origin.replace("http://", "http://user-secret:pass-secret@")
        + "/path-secret?key=query-secret";
    let cases: Vec<Vec<&str>> = vec![
        vec![&refused],
        vec![&odd_answer],
        vec!["http://user:pass-secret@name.invalid/path-secret?key=query-secret"],
        vec!["http://user:pass-secret@127.0.0.1:port-secret/"],
        vec!["ftp://user:pass-secret@127.0.0.1/?key=query-secret"],
        vec!["user-secret:pass-secret"],
        vec!["-H", "no-colon-secret"],
        vec!["-H", "X-Key: line-secret\r\nX-Injected: 1"],
        vec!["--header-env", "X-Key=value-secret"],
        vec!["--header-env", "X-Key=RUSTA_DOCTOR_LINES"],
        vec!["--header-file", "X-Key=missing-secret"],
        vec!["--cookie", "token=\"quoted-secret\""],
        vec!["--cookie-env", "token=RUSTA_DOCTOR_LINES"],
        vec!["--cookie-file", "token=spaced"],
    ];
    for args in cases {
        let output = doctor_with_env(
            &directory,
            &args,
            &[("RUSTA_DOCTOR_LINES", "first-secret\nsecond-secret")],
        );
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        let text =
            String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
        assert_eq!(text.matches("FAIL — ").count(), 1, "{args:?}: {text}");
        assert!(
            !text.contains("secret"),
            "{args:?} repeated a value: {text}"
        );
    }
    // Values that can be sent are not shown either.
    let output = doctor(
        &directory,
        &["-H", "X-Key: sent-secret", "-b", "a=sent-secret"],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(!format!("{output:?}").contains("secret"), "{output:?}");
    requests(&origin, worker);
}

#[test]
fn https_to_a_plain_http_port_says_so() {
    let directory = TempDir::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    // A plain HTTP server answers a TLS handshake with text.
    let worker = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        assert!(stream.read(&mut [0; 4096]).unwrap() > 0);
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
    });
    let output = doctor(&directory, &[&url]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let line = &lines(&output)[3];
    assert!(
        line.starts_with(&format!("FAIL — Target: no answer from {url}: "))
            && line.ends_with(
                "Check that this port serves HTTPS and that this computer trusts its certificate."
            ),
        "{line}"
    );
    worker.join().unwrap();
}

/// Linux reads CA certificates from files, which a small container image may
/// not have. Every command then stops before its first request.
#[cfg(target_os = "linux")]
#[test]
fn a_computer_without_ca_certificates_fails_before_the_target_is_tried() {
    let directory = TempDir::new();
    let url = format!("http://{}", closed_port());
    let output = doctor_with_env(
        &directory,
        &[&url],
        &[
            ("SSL_CERT_FILE", "/nonexistent/ca.pem"),
            ("SSL_CERT_DIR", "/nonexistent"),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let lines = lines(&output);
    assert_eq!(
        lines[0],
        "FAIL — HTTP client: unexpected error: No CA certificates were loaded from the system. \
         Install the ca-certificates package, or correct SSL_CERT_FILE and SSL_CERT_DIR if they \
         are set."
    );
    assert_eq!(
        lines[3],
        "SKIP — Target: not tried, because the HTTP client does not start"
    );
}
