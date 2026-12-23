use clap::{Args, Parser, Subcommand};
use reqwest::Url;

use crate::catalogue::{ROOTS_BASE_URL, Target, parse_base_url, parse_target};

#[derive(Parser)]
#[command(
    version,
    about = "Test HTTP APIs, generate OpenAPI suites, and measure response times",
    after_help = "For latency work, add --rate PER_SEC and --duration-secs to get, post or target: \
fixed-rate (open-loop) arrivals expose server stalls that closed-loop workers hide."
)]
pub struct Cli {
    /// Save a versioned JSON report to a new file (keeps terminal output)
    #[arg(long, global = true, value_name = "FILE")]
    pub output: Option<std::path::PathBuf>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Try one GET /health check against a temporary server on this computer
    Demo {
        /// HTTP status required to pass (the demo server returns 200)
        #[arg(long, default_value_t = 200, value_parser = parse_status)]
        expect_status: u16,
    },
    /// Say what is wrong with a setup before a first run; saves and changes nothing
    ///
    /// Give it the URL, the header and cookie options and the --output of your
    /// get or post command. It prints one line per check, with what to do about
    /// each problem, and exits 1 if it found one. With --output it checks that
    /// a report could be saved there, and saves none.
    Doctor(crate::doctor::DoctorOptions),
    /// Generate a reviewable suite from a raw OpenAPI contract
    Openapi {
        #[command(subcommand)]
        command: OpenApiCommand,
    },
    /// Preview or explicitly execute a generated contract suite
    Suite {
        #[command(subcommand)]
        command: SuiteCommand,
    },
    /// Preview or execute an authored workload with isolated actors and fixed arrivals
    Workload {
        #[command(subcommand)]
        command: WorkloadCommand,
    },
    /// Open the guided request wizard (also used when no command is given)
    Wizard,
    /// List available targets without sending requests
    #[command(alias = "catalog")]
    Catalogue,
    /// Benchmark all four SleepAPI waiting endpoints with the same workload
    Profile(crate::profile::ProfileOptions),
    /// Run a named catalogue target with its expected status
    Target {
        #[arg(value_parser = parse_target)]
        target: Target,
        /// API origin; no path, credentials, query or fragment
        #[arg(long, default_value = ROOTS_BASE_URL, value_parser = parse_base_url)]
        base_url: Url,
        #[command(flatten)]
        run: RunOptions,
    },
    /// Send GET requests
    Get(Options),
    /// Send POST requests, optionally with a JSON body
    Post {
        #[command(flatten)]
        options: Options,
        /// JSON body (sent as application/json)
        #[arg(long, value_parser = parse_json)]
        json: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum OpenApiCommand {
    /// Read OpenAPI 3.1 JSON/YAML from a local path or HTTP(S) URL
    Generate {
        source: String,
        /// Write a new suite file; existing files are never overwritten
        #[arg(long, value_name = "FILE")]
        out: std::path::PathBuf,
        /// Maximum contract bytes (1..=67108864); structural limits still apply
        #[arg(long, default_value_t = 1048576, value_parser = clap::value_parser!(u64).range(1..=67108864))]
        max_input_bytes: u64,
        /// Maximum generated suite bytes (1..=67108864)
        #[arg(long, default_value_t = 4194304, value_parser = clap::value_parser!(u64).range(1..=67108864))]
        max_suite_bytes: u64,
    },
}

#[derive(Subcommand)]
pub enum SuiteCommand {
    /// Preview by default; --execute sends selected GET/HEAD requests
    Run(SuiteOptions),
}

#[derive(Subcommand)]
pub enum WorkloadCommand {
    /// Preview by default; execution requires an explicit target and operation selection
    Run(WorkloadOptions),
    /// Preview or execute a bounded capacity sweep for one read operation
    Capacity(CapacityOptions),
}

#[derive(Args)]
pub struct WorkloadOptions {
    pub plan: std::path::PathBuf,
    #[arg(long)]
    pub execute: bool,
    #[arg(long, value_parser = parse_url)]
    pub base_url: Option<Url>,
    /// Select every request used by the plan, including setup; repeat as needed
    #[arg(long = "operation")]
    pub operations: Vec<String>,
    /// Report this pair's field assertions. Repeat for more pairs. Normal workload exit rules apply.
    #[arg(long = "report-check", value_name = "ACTOR/OPERATION")]
    pub report_checks: Vec<String>,
    /// Permit selected POST/PUT/PATCH/DELETE operations after reviewing their bodies
    #[arg(long)]
    pub allow_writes: bool,
}

#[derive(Args)]
pub struct CapacityOptions {
    pub plan: std::path::PathBuf,
    /// Send traffic after preflight
    #[arg(long)]
    pub execute: bool,
    /// Explicit API base URL, including an optional path prefix
    #[arg(long, value_parser = parse_url)]
    pub base_url: Option<Url>,
    /// Select the plan's read operation
    #[arg(long)]
    pub operation: Option<String>,
}

#[derive(Args)]
pub struct SuiteOptions {
    pub suite: std::path::PathBuf,
    /// Maximum suite bytes (1..=67108864); structural limits still apply
    #[arg(long, default_value_t = 4194304, value_parser = clap::value_parser!(u64).range(1..=67108864))]
    pub max_input_bytes: u64,
    /// Explicit API base URL, including an optional path prefix
    #[arg(long, value_parser = parse_url)]
    pub base_url: Option<Url>,
    /// Send requests after all selected cases pass preflight
    #[arg(long)]
    pub execute: bool,
    /// Select an operation ID; repeat for multiple operations
    #[arg(long = "operation")]
    pub operations: Vec<String>,
    /// Bind a fixture slot: NAME=VALUE; values are not saved in reports
    #[arg(long = "fixture", value_parser = parse_assignment)]
    pub fixtures: Vec<(String, String)>,
    /// Bind bearer/header/cookie security to an environment variable: SCHEME=ENV_NAME
    #[arg(long = "auth-env", value_parser = parse_assignment)]
    pub auth_env: Vec<(String, String)>,
    /// Timeout through the full response body
    #[arg(long, default_value_t = 5000, value_parser = clap::value_parser!(u32).range(1..))]
    pub timeout_ms: u32,
    /// Maximum request starts per second; requests execute sequentially
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..=100))]
    pub rate_per_second: u16,
    /// Refuse selections above this request budget
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(1..=1000))]
    pub max_requests: u32,
}

fn parse_assignment(input: &str) -> Result<(String, String), String> {
    let (name, value) = input.split_once('=').ok_or("expected NAME=VALUE")?;
    if name.is_empty() || value.is_empty() {
        return Err("expected a non-empty NAME and VALUE".into());
    }
    Ok((name.to_owned(), value.to_owned()))
}

#[derive(Args)]
pub struct Options {
    /// Absolute HTTP or HTTPS URL
    #[arg(value_parser = parse_url)]
    pub url: Url,
    #[command(flatten)]
    pub run: RunOptions,
    #[command(flatten)]
    pub headers: crate::headers::HeaderOptions,
}

#[derive(Args)]
pub struct RunOptions {
    /// Total requests to send; defaults to one when no duration is given
    #[arg(short = 'n', long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
    pub requests: u32,
    /// Send requests for this many seconds, then finish in-flight requests
    #[arg(long, conflicts_with = "requests", value_parser = clap::value_parser!(u32).range(1..))]
    pub duration_secs: Option<u32>,
    /// Maximum concurrent requests (default 1); with --rate, the number of request slots (default and maximum 128)
    #[arg(short = 'c', long, value_parser = clap::value_parser!(u16).range(1..))]
    pub concurrency: Option<u16>,
    /// Start requests at this fixed rate per second (open loop), whatever the
    /// server's speed; recommended for latency work. Fractions such as 0.5
    /// (one every 2 seconds) are allowed. Requires --duration-secs.
    /// A run that lost offers only to this client's scheduling exits 3
    #[arg(long, requires = "duration_secs", conflicts_with = "requests", value_name = "PER_SEC", value_parser = parse_rate)]
    pub rate: Option<crate::workload::Rate>,
    /// Per-request timeout, including the full response body
    #[arg(long, default_value_t = 5000, value_parser = clap::value_parser!(u32).range(1..))]
    pub timeout_ms: u32,
    /// Required status; defaults to the target's status, or any 2xx for get/post
    #[arg(long, value_parser = parse_status)]
    pub expect_status: Option<u16>,
}

pub(crate) fn parse_url(input: &str) -> Result<Url, String> {
    let url = Url::parse(input).map_err(|error| error.to_string())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("expected an absolute http:// or https:// URL".into());
    }
    Ok(url)
}

/// The request URL as displayed in confirmations and saved reports.
pub(crate) fn redacted_url(url: &Url) -> Url {
    let mut display = url.clone();
    let _ = display.set_username("");
    let _ = display.set_password(None);
    display.set_query(None);
    display.set_fragment(None);
    display
}

/// Checks a `--json` body with the same bounded parser as suites and contracts:
/// at most 1 MiB, limited nesting and node count, and no duplicate keys.
pub(crate) fn parse_json(input: &str) -> Result<String, String> {
    crate::strict_json::parse_json(input.as_bytes())?;
    Ok(input.to_owned())
}

/// A `--rate` value: arrivals per second above 0 and up to the engine's
/// ceiling, whole or with up to six decimal places.
pub(crate) fn parse_rate(input: &str) -> Result<crate::workload::Rate, String> {
    crate::workload::Rate::parse(input)
        .filter(|rate| !rate.is_zero() && !rate.exceeds(crate::rate::MAX_RATE))
        .ok_or_else(|| {
            format!(
                "expected requests per second above 0 and up to {}, with at most 6 decimal \
                 places, such as 20 or 0.5 (one every 2 seconds)",
                crate::rate::MAX_RATE
            )
        })
}

pub(crate) fn parse_status(input: &str) -> Result<u16, String> {
    input
        .parse::<u16>()
        .ok()
        .filter(|status| (100..600).contains(status))
        .ok_or_else(|| "expected an HTTP status from 100 to 599".into())
}
