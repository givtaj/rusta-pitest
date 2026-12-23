//! Checks of a setup before a first run. They write no file, and only a URL
//! given on the command line gets a request: one GET.
//!
//! A finding never repeats a header or cookie value, a file's path, or more of
//! a URL than its scheme, host and port.

use std::{
    error::Error,
    io::{self, Write},
    path::Path,
    process::ExitCode,
    time::Duration,
};

use clap::Args;
use reqwest::Client;

use crate::{
    bench,
    cli::parse_url,
    headers::{self, HeaderOptions},
    output::ReportFile,
};

/// The default `--timeout-ms` of a run.
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Args)]
pub struct DoctorOptions {
    /// URL to try with one GET, sent without your headers and cookies; any
    /// HTTP status counts as an answer
    // Checked here: a clap value parser would repeat a rejected URL,
    // credentials included, in its error.
    url: Option<String>,
    #[command(flatten)]
    headers: HeaderOptions,
}

enum Finding {
    Pass(String),
    /// What is wrong, and the one thing to do about it.
    Fail(String, &'static str),
    Skip(&'static str),
}
use Finding::{Fail, Pass, Skip};

/// Print one line per check. The exit code is 1 when any of them failed.
pub async fn run(
    options: DoctorOptions,
    destination: Option<&Path>,
    out: &mut impl Write,
) -> io::Result<ExitCode> {
    let client = bench::client_builder(TIMEOUT).build();
    let findings = [
        ("HTTP client", check_client(&client)),
        ("Report file", check_report(destination)),
        ("Headers and cookies", check_headers(&options.headers)),
        ("Target", check_target(client.ok(), options.url).await),
    ];
    let mut code = ExitCode::SUCCESS;
    for (name, finding) in findings {
        match finding {
            Pass(result) => writeln!(out, "PASS — {name}: {result}")?,
            Skip(reason) => writeln!(out, "SKIP — {name}: {reason}")?,
            Fail(problem, fix) => {
                code = ExitCode::FAILURE;
                writeln!(out, "FAIL — {name}: {problem}. {fix}.")?;
            }
        }
    }
    Ok(code)
}

fn check_client(client: &reqwest::Result<Client>) -> Finding {
    match client {
        Ok(_) => Pass("starts".into()),
        Err(error) => Fail(
            root_cause(error).to_string(),
            "Install the ca-certificates package, or correct SSL_CERT_FILE and SSL_CERT_DIR \
             if they are set",
        ),
    }
}

fn check_report(destination: Option<&Path>) -> Finding {
    let Some(destination) = destination else {
        return Skip("add --output FILE to check where a report would go");
    };
    match ReportFile::folder(destination).and_then(may_create_files) {
        Ok(()) => Pass("the name is free and its folder is writable".into()),
        Err(error) => {
            let fix = match error.kind() {
                io::ErrorKind::AlreadyExists | io::ErrorKind::InvalidInput => {
                    "Choose a new file name, such as check-{time}.json"
                }
                io::ErrorKind::NotFound => "Create the folder first",
                _ => "Choose a folder this user can write to",
            };
            Fail(error.to_string(), fix)
        }
    }
}

/// Ask the system whether this user may create files in a folder. Creating one
/// to find out would be a write.
#[cfg(unix)]
fn may_create_files(folder: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;

    let folder = std::ffi::CString::new(folder.as_os_str().as_bytes())?;
    // SAFETY: `folder` is a NUL-terminated string that outlives the call.
    if unsafe { libc::access(folder.as_ptr(), libc::W_OK | libc::X_OK) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn may_create_files(folder: &Path) -> io::Result<()> {
    std::fs::metadata(folder).map(|_| ())
}

fn check_headers(options: &HeaderOptions) -> Finding {
    match options.resolve() {
        Ok(headers) if headers.is_empty() => {
            Skip("add the header and cookie options of your command")
        }
        Ok(headers) => Pass(format!(
            "{} can be sent",
            headers::names(&headers).join(", ")
        )),
        Err(error) => Fail(
            error,
            "Correct the option, or the variable or file it names",
        ),
    }
}

async fn check_target(client: Option<Client>, url: Option<String>) -> Finding {
    let Some(url) = url else {
        return Skip("add a URL to send it one GET");
    };
    let url = match parse_url(&url) {
        Ok(url) => url,
        Err(error) => {
            return Fail(
                error,
                "Give an absolute URL, such as http://127.0.0.1:8000/health",
            );
        }
    };
    let Some(client) = client else {
        return Skip("not tried, because the HTTP client does not start");
    };
    let origin = url.origin().ascii_serialization();
    let https = url.scheme() == "https";
    match client.get(url).send().await {
        Ok(response) => Pass(format!(
            "{origin} answered one GET with status {}",
            response.status().as_u16()
        )),
        Err(error) => {
            // reqwest's own message repeats the whole URL; its cause does not.
            let error = error.without_url();
            Fail(
                format!("no answer from {origin}: {}", root_cause(&error)),
                target_fix(&error, https),
            )
        }
    }
}

fn target_fix(error: &reqwest::Error, https: bool) -> &'static str {
    if error.is_timeout() {
        return "Check the host and port, and that no firewall drops the connection";
    }
    // The HTTP library wraps the TLS layer's I/O error in one of its own.
    let mut io = causes(error).find_map(|cause| cause.downcast_ref::<io::Error>());
    while let Some(inner) = io.and_then(|io| io.get_ref()?.downcast_ref::<io::Error>()) {
        io = Some(inner);
    }
    match io.map(io::Error::kind) {
        Some(io::ErrorKind::ConnectionRefused) => {
            "Start the service or correct the port; inside a container, 127.0.0.1 is the \
             container itself"
        }
        // How the TLS layer reports a bad certificate or an answer that is not TLS.
        Some(io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) if https => {
            "Check that this port serves HTTPS and that this computer trusts its certificate"
        }
        _ => {
            "Check the scheme, host and port; rusta-pitest does not use the HTTP_PROXY and \
             HTTPS_PROXY variables"
        }
    }
}

fn causes<'a>(error: &'a (dyn Error + 'static)) -> impl Iterator<Item = &'a (dyn Error + 'static)> {
    std::iter::successors(Some(error), |&cause| cause.source())
}

fn root_cause<'a>(error: &'a (dyn Error + 'static)) -> &'a (dyn Error + 'static) {
    causes(error).last().expect("starts with the error itself")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_target_that_accepts_but_never_answers_is_a_timeout() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let client = bench::client_builder(Duration::from_millis(100))
            .build()
            .unwrap();
        let url = format!("{origin}/path-secret?key=query-secret");
        let Fail(problem, fix) = check_target(Some(client), Some(url)).await else {
            panic!("a silent target must fail");
        };
        assert_eq!(
            problem,
            format!("no answer from {origin}: operation timed out")
        );
        assert!(fix.contains("firewall"), "{fix}");
    }
}
