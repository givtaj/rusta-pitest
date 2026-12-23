use std::{
    fs::{self, File, OpenOptions},
    hash::{BuildHasher, Hasher, RandomState},
    io::{self, BufWriter, IsTerminal, Write},
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::bench::Report;

/// With a requested report, a closed terminal must not interrupt measurement
/// or publication. Surface other stdout errors after the report is saved.
pub struct Terminal {
    stdout: io::Stdout,
    report_requested: bool,
    error: Option<io::Error>,
}

impl Terminal {
    pub fn new(report_requested: bool) -> Self {
        Self {
            stdout: io::stdout(),
            report_requested,
            error: None,
        }
    }

    fn write_or_defer<T>(
        &mut self,
        discarded: T,
        write: impl FnOnce(&mut io::Stdout) -> io::Result<T>,
    ) -> io::Result<T> {
        if self.error.is_some() {
            return Ok(discarded);
        }
        match write(&mut self.stdout) {
            Err(error) if self.report_requested && error.kind() != io::ErrorKind::Interrupted => {
                self.error = Some(error);
                Ok(discarded)
            }
            result => result,
        }
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.flush()?;
        match self.error {
            Some(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(error),
            _ => Ok(()),
        }
    }
}

impl Write for Terminal {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.write_or_defer(bytes.len(), |stdout| stdout.write(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.write_or_defer((), Write::flush)
    }
}

pub struct RunRecord {
    pub route: Option<&'static str>,
    pub report: Option<Report>,
}

impl RunRecord {
    pub fn passed(&self) -> bool {
        self.report.as_ref().is_some_and(Report::passed)
    }

    fn to_json(&self) -> Value {
        json!({
            "route": self.route,
            "passed": self.passed(),
            "report": self.report.as_ref().map(Report::to_json),
            // Detailed runner errors remain on stderr; do not persist URLs
            // or other request data embedded in third-party error messages.
            "error": self.report.is_none().then_some("runner_error"),
        })
    }
}

pub struct Document {
    pub kind: &'static str,
    pub profile: Option<Value>,
    pub runs: Vec<RunRecord>,
}

impl Document {
    pub fn passed(&self) -> bool {
        !self.runs.is_empty() && self.runs.iter().all(RunRecord::passed)
    }

    fn to_json(&self) -> Value {
        let revision = env!("RUSTA_GIT_REVISION");
        json!({
            "schema_version": 1,
            "runner": {
                "name": env!("CARGO_PKG_NAME"),
                "version": env!("CARGO_PKG_VERSION"),
                "git_revision": (!revision.is_empty()).then_some(revision),
                "source_dirty": match env!("RUSTA_SOURCE_DIRTY") {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                },
                "rustc_version": env!("RUSTA_RUSTC_VERSION"),
                "target": env!("RUSTA_BUILD_TARGET"),
                "build_profile": env!("RUSTA_BUILD_PROFILE"),
            },
            "kind": self.kind,
            "profile": self.profile,
            "passed": self.passed(),
            "measurement": {
                "protocol": "HTTP/1.1",
                "load_model": "closed_loop",
                "warmup": "none",
                "latency_scope": "all_attempts_through_full_body_or_failure",
                "redirects": false,
                "retries": false,
                "environment_proxies": false,
            },
            "runs": self.runs.iter().map(RunRecord::to_json).collect::<Vec<_>>(),
        })
    }
}

/// Prepare output before any traffic; publish a complete file without replacing
/// an existing report, including one created while the benchmark was running.
pub struct ReportFile {
    destination: PathBuf,
    temporary: PathBuf,
    file: Option<File>,
}

impl ReportFile {
    pub fn prepare(destination: &Path) -> io::Result<Self> {
        // Path components normalize a trailing slash or dot away, but the OS
        // still treats those spellings as directories when publishing a file.
        let spelling = destination.as_os_str().to_string_lossy();
        let filename = spelling
            .rsplit(std::path::is_separator)
            .next()
            .unwrap_or("");
        if matches!(filename, "" | "." | "..") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a report filename, not a directory",
            ));
        }
        match fs::symlink_metadata(destination) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "report already exists",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        let parent = destination.parent().unwrap_or_else(|| Path::new("."));
        for _ in 0..32 {
            // The process ID repeats from run to run in a container, so a
            // random part keeps a killed run's leftover from taking this name.
            // std seeds RandomState from the system's random source, and each
            // new one has different keys.
            let random = RandomState::new().build_hasher().finish();
            let temporary = parent.join(format!(
                ".rusta-pitest-{}-{random:016x}.tmp",
                std::process::id()
            ));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
            {
                Ok(file) => {
                    return Ok(Self {
                        destination: destination.to_owned(),
                        temporary,
                        file: Some(file),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a temporary report",
        ))
    }

    pub fn finish(mut self, document: &Document, run_id: &str) -> io::Result<()> {
        let mut value = document.to_json();
        value["run_id"] = json!(run_id);
        self.write_value(&value)?;
        eprintln!("JSON report: {}", self.destination.display());
        Ok(())
    }

    /// Publish a separate, versioned artifact without changing benchmark v1.
    pub fn finish_value(mut self, value: &Value) -> io::Result<()> {
        self.write_value(value)?;
        eprintln!("JSON output: {}", self.destination.display());
        Ok(())
    }

    fn write_value(&mut self, value: &Value) -> io::Result<()> {
        let file = self.file.take().expect("prepared report file");
        let file = write_json(file, value)?;
        file.sync_all()?;
        drop(file);
        // hard_link atomically fails if the destination now exists. Rename
        // would overwrite it on Unix. Both names are on the same filesystem.
        fs::hard_link(&self.temporary, &self.destination)?;
        Ok(())
    }
}

/// Write the document and a final newline through a buffer: serde_json writes
/// in pieces of a few bytes. Return the writer with every byte flushed to it.
fn write_json<W: Write>(writer: W, value: &Value) -> io::Result<W> {
    let mut buffer = BufWriter::new(writer);
    serde_json::to_writer_pretty(&mut buffer, value)?;
    buffer.write_all(b"\n")?;
    buffer.into_inner().map_err(io::IntoInnerError::into_error)
}

impl Drop for ReportFile {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.temporary);
    }
}

/// How long the summary waits for a log reader to drain stdout.
const LOG_SETTLE: std::time::Duration = std::time::Duration::from_millis(100);

/// One command's run: its ID and start time. Reports carry the ID, the final
/// summary line names both, and `--output` can put either in its filename.
pub struct RunStamp {
    pub id: String,
    started_ms: u64,
}

impl RunStamp {
    pub fn start() -> Self {
        let started_ms = now_ms();
        Self {
            id: format!("run-{started_ms}-{}", std::process::id()),
            started_ms,
        }
    }

    /// The last line of a run, so that a restarted container's earlier
    /// result cannot pass for a new one: `Result: PASS | run ID | started … | ended …`.
    pub fn summary(&self, result: &str) -> String {
        format!(
            "Result: {result} | run {} | started {} | ended {}",
            self.id,
            readable_utc(self.started_ms),
            readable_utc(now_ms())
        )
    }

    /// Print the summary on stderr after everything already written to stdout.
    ///
    /// Docker and most CI runners read stdout and stderr through separate
    /// pipes and timestamp each line as they read it, so a line written to
    /// stderr right after a long report on stdout can be logged before the
    /// report's last lines. When stdout is not a terminal, a short pause lets
    /// the reader finish the report first, so the summary is the last line.
    pub fn print_summary(&self, out: &mut impl Write, result: &str) {
        let _ = out.flush();
        if !io::stdout().is_terminal() {
            std::thread::sleep(LOG_SETTLE);
        }
        eprintln!("{}", self.summary(result));
    }

    /// Replace `{run_id}` and `{time}` in an `--output` path. `{time}` is the
    /// UTC start time in a filename-safe form, such as `20261214T165911Z`.
    pub fn expand(&self, path: &Path) -> Result<PathBuf, String> {
        let Some(text) = path.to_str() else {
            return Ok(path.to_owned());
        };
        let mut expanded = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            expanded.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            let name_len = after
                .bytes()
                .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                .count();
            if name_len > 0 && after.as_bytes().get(name_len) == Some(&b'}') {
                match &after[..name_len] {
                    "run_id" => expanded.push_str(&self.id),
                    "time" => expanded.push_str(&compact_utc(self.started_ms)),
                    other => {
                        return Err(format!(
                            "--output has an unknown placeholder {{{other}}}; use {{run_id}} or {{time}}"
                        ));
                    }
                }
                rest = &after[name_len + 1..];
            } else {
                expanded.push('{');
                rest = after;
            }
        }
        expanded.push_str(rest);
        Ok(PathBuf::from(expanded))
    }
}

/// `PASS`, `FAIL`, `INCONCLUSIVE` or `PREVIEW` from a JSON report's verdict,
/// falling back to `passed` for reports without one.
pub fn result_label(report: &Value) -> String {
    let label = match report["verdict"].as_str() {
        Some(verdict) => verdict.to_ascii_uppercase(),
        None => match report["passed"].as_bool() {
            Some(true) => "PASS".into(),
            Some(false) => "FAIL".into(),
            None => "PREVIEW".into(),
        },
    };
    if report["interrupted"] == true {
        format!("{label} (interrupted)")
    } else {
        label
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Calendar date and time of a Unix timestamp in UTC.
fn civil_utc(ms: u64) -> (i64, u32, u32, u64, u64, u64) {
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let of_day = secs % 86_400;
    // Days to civil date (Howard Hinnant's algorithm), valid for any Unix day.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (
        year,
        month,
        day,
        of_day / 3600,
        of_day / 60 % 60,
        of_day % 60,
    )
}

/// `2026-12-14 16:59:11 UTC`.
pub fn readable_utc(ms: u64) -> String {
    let (year, month, day, hour, minute, second) = civil_utc(ms);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// `20261214T165911Z`, for filenames.
fn compact_utc(ms: u64) -> String {
    let (year, month, day, hour, minute, second) = civil_utc(ms);
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp() -> RunStamp {
        // 2026-12-14 16:59:11.250 UTC.
        RunStamp {
            id: "run-1797267551250-7".into(),
            started_ms: 1_797_267_551_250,
        }
    }

    #[test]
    fn utc_times_are_calendar_dates() {
        assert_eq!(readable_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(readable_utc(1_797_267_551_250), "2026-12-14 16:59:11 UTC");
        // Leap day and the end of a leap year.
        assert_eq!(readable_utc(1_709_208_000_000), "2024-02-29 12:00:00 UTC");
        assert_eq!(readable_utc(1_735_689_599_999), "2024-12-31 23:59:59 UTC");
        assert_eq!(readable_utc(951_782_400_000), "2000-02-29 00:00:00 UTC");
        assert_eq!(compact_utc(1_797_267_551_250), "20261214T165911Z");
    }

    #[test]
    fn output_paths_take_the_run_id_and_start_time() {
        let stamp = stamp();
        let expand = |path: &str| stamp.expand(Path::new(path));
        assert_eq!(
            expand("reports/check-{time}.json").unwrap(),
            PathBuf::from("reports/check-20261214T165911Z.json")
        );
        assert_eq!(
            expand("{run_id}.json").unwrap(),
            PathBuf::from("run-1797267551250-7.json")
        );
        assert_eq!(
            expand("a-{time}-{run_id}.json").unwrap(),
            PathBuf::from("a-20261214T165911Z-run-1797267551250-7.json")
        );
        // Braces that are not a placeholder stay as written.
        for literal in [
            "plain.json",
            "{}.json",
            "{ x }.json",
            "a{.json",
            "{run-id}.json",
        ] {
            assert_eq!(expand(literal).unwrap(), PathBuf::from(literal));
        }
        assert_eq!(
            expand("{date}.json").unwrap_err(),
            "--output has an unknown placeholder {date}; use {run_id} or {time}"
        );
    }

    #[test]
    fn the_summary_names_result_run_and_times() {
        let line = stamp().summary("PASS");
        assert!(
            line.starts_with(
                "Result: PASS | run run-1797267551250-7 | started 2026-12-14 16:59:11 UTC | ended "
            ),
            "{line}"
        );
        assert!(line.ends_with(" UTC"), "{line}");
        for (report, label) in [
            (
                serde_json::json!({"verdict": "pass", "passed": true}),
                "PASS",
            ),
            (
                serde_json::json!({"verdict": "inconclusive"}),
                "INCONCLUSIVE",
            ),
            (
                serde_json::json!({"verdict": "preview", "passed": null}),
                "PREVIEW",
            ),
            (
                serde_json::json!({"verdict": "fail", "interrupted": true}),
                "FAIL (interrupted)",
            ),
            (serde_json::json!({"passed": false}), "FAIL"),
            (serde_json::json!({"passed": null}), "PREVIEW"),
        ] {
            assert_eq!(result_label(&report), label);
        }
    }

    /// serde_json writes a document in many small pieces. Each piece that
    /// reaches a file unbuffered is a system call of its own.
    #[test]
    fn a_large_report_is_written_complete_through_a_buffer() {
        struct CountingWriter {
            bytes: Vec<u8>,
            writes: usize,
        }
        impl Write for CountingWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let samples: Vec<u32> = (0..100_000).collect();
        let value = json!({ "samples": samples });
        let counter = CountingWriter {
            bytes: Vec::new(),
            writes: 0,
        };
        let written = write_json(counter, &value).unwrap();

        let mut expected = serde_json::to_vec_pretty(&value).unwrap();
        expected.push(b'\n');
        let (writes, size) = (written.writes, written.bytes.len());
        assert!(
            written.bytes == expected,
            "wrote {size} bytes, expected the same {} bytes",
            expected.len()
        );
        assert!(
            size / writes >= 4096,
            "{writes} write calls for {size} bytes"
        );
    }

    /// A small report fits in the buffer, so its only write is the last
    /// flush. An error there must not pass for a saved report.
    #[test]
    fn a_failed_write_is_an_error_even_at_the_last_flush() {
        #[derive(Debug)]
        struct FullDisk;
        impl Write for FullDisk {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let small = json!({ "verdict": "pass" });
        let large = json!({ "samples": vec![0; 100_000] });
        for value in [small, large] {
            let error = write_json(FullDisk, &value).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        }
    }

    /// In a container the process ID repeats from run to run, and a run that
    /// is killed leaves its temporary report behind.
    #[test]
    fn leftovers_from_an_earlier_process_with_the_same_id_do_not_block_a_report() {
        let pid = std::process::id();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("output-unit-fixtures")
            .join(pid.to_string());
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for n in 0..32 {
            fs::write(dir.join(format!(".rusta-pitest-{pid}-{n}.tmp")), "").unwrap();
        }
        let report = ReportFile::prepare(&dir.join("report.json"));
        assert!(report.is_ok(), "{:?}", report.err());
        drop(report);
        fs::remove_dir_all(&dir).unwrap();
    }
}
