//! Request headers and cookies for the direct `get` and `post` commands.
//!
//! Header and cookie values are treated as secrets: they are never echoed in
//! errors, terminal output or reports. Only lowercase header names are recorded.
//! An error names the option and its position and repeats nothing that was typed,
//! no name, variable or path either: any of them may be a misplaced secret.

use std::{collections::BTreeMap, path::Path};

use clap::Args;
use reqwest::header::{COOKIE, HeaderMap, HeaderName, HeaderValue};

use crate::{
    cookie,
    secret::{self, SecretError},
};

pub const MAX_HEADERS: usize = 64;
pub const MAX_HEADER_VALUE_BYTES: usize = 8192;
pub const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_ENV_NAME_BYTES: usize = 256;

#[derive(Args, Clone, Default)]
pub struct HeaderOptions {
    /// Send a request header, curl style: 'Name: value'. Repeat for more
    /// headers. The value stays in shell history; use --header-env for secrets
    #[arg(short = 'H', long = "header", value_name = "NAME: VALUE")]
    pub headers: Vec<String>,
    /// Send a header whose value is read from an environment variable, or
    /// from the file named by ENV_VAR_FILE when ENV_VAR is not set
    #[arg(long = "header-env", value_name = "NAME=ENV_VAR")]
    pub header_env: Vec<String>,
    /// Send a header whose value is read from a file, such as a Docker secret
    /// in /run/secrets; trailing line breaks are removed
    #[arg(long = "header-file", value_name = "NAME=PATH")]
    pub header_file: Vec<String>,
    /// Send a cookie. Repeat for more; all cookies share one Cookie header.
    /// The value stays in shell history; use --cookie-env for secrets
    #[arg(short = 'b', long = "cookie", value_name = "NAME=VALUE")]
    pub cookies: Vec<String>,
    /// Send a cookie whose value (only the value) is read from an environment
    /// variable, or from the file named by ENV_VAR_FILE when ENV_VAR is not set
    #[arg(long = "cookie-env", value_name = "NAME=ENV_VAR")]
    pub cookie_env: Vec<String>,
    /// Send a cookie whose value (only the value) is read from a file, such as
    /// a Docker secret; trailing line breaks are removed
    #[arg(long = "cookie-file", value_name = "NAME=PATH")]
    pub cookie_file: Vec<String>,
}

impl HeaderOptions {
    /// Build the request headers, reading any named environment variables and files.
    pub fn resolve(&self) -> Result<HeaderMap, String> {
        self.resolve_with(|name| std::env::var_os(name))
    }

    fn resolve_with(
        &self,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<HeaderMap, String> {
        let mut headers = Headers::default();
        for (index, header) in self.headers.iter().enumerate() {
            let position = index + 1;
            let (name, value) = header.split_once(':').ok_or_else(|| {
                format!("--header {position} must be 'Name: value' (no colon found)")
            })?;
            let name = header_name("--header", position, name.trim())?;
            let value = value.trim_matches([' ', '\t']);
            headers.insert(name, value, || format!("--header {position}"))?;
        }
        for (index, binding) in self.header_env.iter().enumerate() {
            let position = index + 1;
            let (name, variable) = split_binding("--header-env", position, binding)?;
            let name = header_name("--header-env", position, name)?;
            let value = read_env(&env, "--header-env", position, variable)?;
            headers.insert(name, &value, || format!("--header-env {position}"))?;
        }
        for (index, binding) in self.header_file.iter().enumerate() {
            let position = index + 1;
            let (name, path) = split_file_binding("--header-file", position, binding)?;
            let name = header_name("--header-file", position, name)?;
            let value = read_file("--header-file", position, path)?;
            headers.insert(name, &value, || format!("--header-file {position}"))?;
        }

        let mut cookies = BTreeMap::new();
        for (index, cookie) in self.cookies.iter().enumerate() {
            let position = index + 1;
            let (name, value) = cookie.split_once('=').ok_or_else(|| {
                format!("--cookie {position} must be NAME=VALUE; cookie files are not supported")
            })?;
            let name = cookie_name("--cookie", position, name)?;
            add_cookie(&mut cookies, "--cookie", position, name, value.to_owned())?;
        }
        for (index, binding) in self.cookie_env.iter().enumerate() {
            let position = index + 1;
            let (name, variable) = split_binding("--cookie-env", position, binding)?;
            let name = cookie_name("--cookie-env", position, name)?;
            let value = read_env(&env, "--cookie-env", position, variable)?;
            add_cookie(&mut cookies, "--cookie-env", position, name, value)?;
        }
        for (index, binding) in self.cookie_file.iter().enumerate() {
            let position = index + 1;
            let (name, path) = split_file_binding("--cookie-file", position, binding)?;
            let name = cookie_name("--cookie-file", position, name)?;
            let value = read_file("--cookie-file", position, path)?;
            add_cookie(&mut cookies, "--cookie-file", position, name, value)?;
        }
        if !cookies.is_empty() {
            if headers.map.contains_key(COOKIE) {
                return Err("use either a Cookie header or --cookie/--cookie-env, not both".into());
            }
            let joined = cookies
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join("; ");
            headers.insert(COOKIE, &joined, || "the combined Cookie header".into())?;
        }
        Ok(headers.map)
    }
}

/// Header names sent with a request, sorted and lowercase; never their values.
pub fn names(headers: &HeaderMap) -> Vec<String> {
    let mut names: Vec<String> = headers
        .keys()
        .map(|name| name.as_str().to_owned())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Headers the transport owns or that make no sense on a request.
pub fn reserved(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "proxy-authorization"
            | "proxy-connection"
            | "keep-alive"
            | "te"
            | "trailer"
            | "upgrade"
            | "set-cookie"
    )
}

/// An environment variable name a shell can export: `[A-Za-z_][A-Za-z0-9_]*`.
pub fn valid_env_name(variable: &str) -> bool {
    let mut bytes = variable.bytes();
    variable.len() <= MAX_ENV_NAME_BYTES
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[derive(Default)]
struct Headers {
    map: HeaderMap,
    bytes: usize,
}

impl Headers {
    /// Add one header. `source` names the option and position it came from.
    fn insert(
        &mut self,
        name: HeaderName,
        value: &str,
        source: impl Fn() -> String,
    ) -> Result<(), String> {
        if self.map.contains_key(&name) {
            return Err(format!("{} sets a header that is already given", source()));
        }
        if value.is_empty() {
            return Err(format!("{}: the value is empty", source()));
        }
        if value.len() > MAX_HEADER_VALUE_BYTES {
            return Err(format!(
                "{}: the value is over {MAX_HEADER_VALUE_BYTES} bytes",
                source()
            ));
        }
        let mut value = HeaderValue::from_str(value).map_err(|_| {
            format!(
                "{}: the value has characters a header cannot carry \
                 (use printable ASCII; no line breaks)",
                source()
            )
        })?;
        value.set_sensitive(true);
        self.bytes += name.as_str().len() + value.len();
        if self.map.len() >= MAX_HEADERS || self.bytes > MAX_HEADER_BYTES {
            return Err(format!(
                "at most {MAX_HEADERS} headers and {MAX_HEADER_BYTES} bytes of names and values"
            ));
        }
        self.map.insert(name, value);
        Ok(())
    }
}

fn header_name(option: &str, position: usize, name: &str) -> Result<HeaderName, String> {
    let name = HeaderName::from_bytes(name.as_bytes())
        .map_err(|_| format!("{option} {position} does not start with a valid header name"))?;
    if reserved(&name) {
        return Err(format!(
            "{option} {position} sets a header that the client manages itself"
        ));
    }
    Ok(name)
}

fn cookie_name<'a>(option: &str, position: usize, name: &'a str) -> Result<&'a str, String> {
    if cookie::valid_name(name) {
        Ok(name)
    } else {
        Err(format!(
            "{option} {position} does not start with a valid cookie name"
        ))
    }
}

fn split_binding<'a>(
    option: &str,
    position: usize,
    binding: &'a str,
) -> Result<(&'a str, &'a str), String> {
    let (name, variable) = binding
        .split_once('=')
        .ok_or_else(|| format!("{option} {position} must be NAME=ENV_VAR"))?;
    if !valid_env_name(variable) {
        return Err(format!(
            "{option} {position} must name an environment variable after '=' \
             ([A-Za-z_][A-Za-z0-9_]*), not hold the value itself"
        ));
    }
    Ok((name, variable))
}

fn split_file_binding<'a>(
    option: &str,
    position: usize,
    binding: &'a str,
) -> Result<(&'a str, &'a str), String> {
    match binding.split_once('=') {
        Some((name, path)) if !path.is_empty() => Ok((name, path)),
        _ => Err(format!("{option} {position} must be NAME=PATH")),
    }
}

fn read_env(
    env: &impl Fn(&str) -> Option<std::ffi::OsString>,
    option: &str,
    position: usize,
    variable: &str,
) -> Result<String, String> {
    secret::env_or_file_with(variable, env).map_err(|error| match error {
        SecretError::Missing => format!(
            "{option} {position}: the environment variable named after '=' is not set or is not \
             UTF-8, and the same name with _FILE is not set either; give the variable's name, \
             not its value"
        ),
        SecretError::Ambiguous => format!(
            "{option} {position}: the environment variable named after '=' and the same name \
             with _FILE are both set; set only one"
        ),
        problem => format!(
            "{option} {position}: the file named by the _FILE variable {}",
            problem.file_problem()
        ),
    })
}

fn read_file(option: &str, position: usize, path: &str) -> Result<String, String> {
    secret::read_file(Path::new(path))
        .map_err(|problem| format!("{option} {position}: the file {}", problem.file_problem()))
}

fn add_cookie(
    cookies: &mut BTreeMap<String, String>,
    option: &str,
    position: usize,
    name: &str,
    value: String,
) -> Result<(), String> {
    if !cookie::valid_value(&value) {
        return Err(format!(
            "{option} {position}: the cookie value must be nonempty and unquoted, without \
             spaces, commas, semicolons or backslashes"
        ));
    }
    if cookies.insert(name.to_owned(), value).is_some() {
        return Err(format!(
            "{option} {position} sets a cookie that is already given"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "SECRET_SENTINEL_42";

    fn options(
        headers: &[&str],
        header_env: &[&str],
        cookies: &[&str],
        cookie_env: &[&str],
    ) -> HeaderOptions {
        let owned = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect();
        HeaderOptions {
            headers: owned(headers),
            header_env: owned(header_env),
            header_file: Vec::new(),
            cookies: owned(cookies),
            cookie_env: owned(cookie_env),
            cookie_file: Vec::new(),
        }
    }

    fn fixture(name: &str, contents: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("header-unit-fixtures")
            .join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        path.to_str().unwrap().to_owned()
    }

    fn env(name: &str) -> Option<std::ffi::OsString> {
        let value = match name {
            "API_TOKEN" => SECRET.to_owned(),
            "BEARER" => format!("Bearer {SECRET}"),
            "WITH_SPACE" => format!("{SECRET} x"),
            "EMPTY" => String::new(),
            "FROM_FILE_FILE" | "BOTH_FILE" => {
                // Written once: tests run in parallel and read it concurrently.
                static FILE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                FILE.get_or_init(|| fixture("env-file", &format!("{SECRET}\n")))
                    .clone()
            }
            "BOTH" => SECRET.to_owned(),
            "UNREADABLE_FILE" => "/nonexistent/rusta-pitest/secret".to_owned(),
            _ => return None,
        };
        Some(value.into())
    }

    fn resolve(options: &HeaderOptions) -> Result<HeaderMap, String> {
        options.resolve_with(env)
    }

    #[test]
    fn headers_and_cookies_build_one_request() {
        let headers = resolve(&options(
            &["X-Tenant:  acme ", "Accept:application/json"],
            &["Authorization=BEARER"],
            &["theme=dark"],
            &["token=API_TOKEN"],
        ))
        .unwrap();
        assert_eq!(headers["x-tenant"], "acme");
        assert_eq!(headers["accept"], "application/json");
        assert_eq!(headers["authorization"], format!("Bearer {SECRET}"));
        // Cookies are ordered by name and share one header.
        assert_eq!(headers["cookie"], format!("theme=dark; token={SECRET}"));
        assert!(headers.values().all(HeaderValue::is_sensitive));
        assert_eq!(
            names(&headers),
            ["accept", "authorization", "cookie", "x-tenant"]
        );
        assert!(resolve(&HeaderOptions::default()).unwrap().is_empty());
    }

    #[test]
    fn a_cookie_header_can_be_sent_directly() {
        let headers = resolve(&options(
            &[&format!("Cookie: session={SECRET}; theme=dark")],
            &[],
            &[],
            &[],
        ))
        .unwrap();
        assert_eq!(headers["cookie"], format!("session={SECRET}; theme=dark"));
    }

    #[test]
    fn errors_never_repeat_what_was_typed() {
        let cases = [
            options(&[SECRET], &[], &[], &[]),
            options(&[&format!("{SECRET} x: y")], &[], &[], &[]),
            options(
                &[&format!("X-Key: {SECRET}\r\nX-Injected: 1")],
                &[],
                &[],
                &[],
            ),
            options(&[&format!("X-Key: {}", "a".repeat(9000))], &[], &[], &[]),
            options(&["X-Key:   "], &[], &[], &[]),
            options(&[&format!("Host: {SECRET}")], &[], &[], &[]),
            options(&[&format!("Set-Cookie: {SECRET}")], &[], &[], &[]),
            options(&[&format!("X-A: {SECRET}"), "x-a: two"], &[], &[], &[]),
            options(&[&format!("{SECRET}:")], &[], &[], &[]),
            options(
                &[&format!("{SECRET}: a"), &format!("{SECRET}: b")],
                &[],
                &[],
                &[],
            ),
            options(&[], &[&format!("X-Key={SECRET}-not-a-name")], &[], &[]),
            options(&[], &[SECRET], &[], &[]),
            options(&[], &[&format!("X-Key={SECRET}")], &[], &[]),
            options(&[], &[&format!("{SECRET}=MISSING")], &[], &[]),
            options(&[], &[&format!("{SECRET}=EMPTY")], &[], &[]),
            options(&[], &[&format!("{SECRET}=BOTH")], &[], &[]),
            options(&[], &[&format!("{SECRET}=UNREADABLE")], &[], &[]),
            options(&[], &[], &[SECRET], &[]),
            options(&[], &[], &[&format!("token={SECRET} x")], &[]),
            options(&[], &[], &[&format!("token=\"{SECRET}\"")], &[]),
            options(&[], &[], &[&format!("{SECRET};x=1")], &[]),
            options(&[], &[], &[&format!("{SECRET}=")], &[]),
            options(&[], &[], &["token=a", &format!("token={SECRET}")], &[]),
            options(
                &[],
                &[],
                &[&format!("{SECRET}=a"), &format!("{SECRET}=b")],
                &[],
            ),
            options(&[], &[], &[], &[&format!("{SECRET}=WITH_SPACE")]),
            options(&[], &[], &[], &[&format!("token={SECRET}")]),
            options(&[], &[], &[], &[&format!("{SECRET}=MISSING")]),
            options(&[], &[], &[], &[&format!("{SECRET}=EMPTY")]),
            options(&[], &[], &[], &[&format!("token={SECRET}=")]),
            options(&[&format!("Cookie: a={SECRET}")], &[], &["b=1"], &[]),
            options(&[], &[], &["token=1"], &["token=API_TOKEN"]),
        ];
        for case in cases {
            // Header names are lowercase, so the case is ignored.
            let error = resolve(&case).unwrap_err().to_lowercase();
            assert!(!error.contains(&SECRET.to_lowercase()), "{error}");
            assert!(!error.contains("aaaa"), "{error}");
        }
    }

    #[test]
    fn errors_name_the_option_and_its_position() {
        assert_eq!(
            resolve(&options(&[], &[], &[], &["token=MISSING"])).unwrap_err(),
            "--cookie-env 1: the environment variable named after '=' is not set or is not \
             UTF-8, and the same name with _FILE is not set either; give the variable's name, \
             not its value"
        );
        assert_eq!(
            resolve(&options(&["X-A: 1", "nocolon"], &[], &[], &[])).unwrap_err(),
            "--header 2 must be 'Name: value' (no colon found)"
        );
        assert_eq!(
            resolve(&options(&["Host: example.com"], &[], &[], &[])).unwrap_err(),
            "--header 1 sets a header that the client manages itself"
        );
        assert_eq!(
            resolve(&options(&[], &[], &["token=1"], &["token=API_TOKEN"])).unwrap_err(),
            "--cookie-env 1 sets a cookie that is already given"
        );
        // As in CI, where a secret that is not set arrives as an empty variable.
        assert_eq!(
            resolve(&options(&[], &["X-Key=EMPTY"], &[], &[])).unwrap_err(),
            "--header-env 1: the value is empty"
        );
        assert_eq!(
            resolve(&options(&["cookie: a=1"], &[], &["b=1"], &[])).unwrap_err(),
            "use either a Cookie header or --cookie/--cookie-env, not both"
        );
    }

    #[test]
    fn values_come_from_files_named_directly_or_by_a_file_variable() {
        let header = fixture("header-value", &format!("Bearer {SECRET}\r\n"));
        let cookie = fixture("cookie-value", &format!("{SECRET}\n"));
        let mut from_files = options(&[], &["X-Env=FROM_FILE"], &[], &["envtoken=FROM_FILE"]);
        from_files.header_file = vec![format!("Authorization={header}")];
        from_files.cookie_file = vec![format!("token={cookie}")];
        let headers = resolve(&from_files).unwrap();
        assert_eq!(headers["authorization"], format!("Bearer {SECRET}"));
        assert_eq!(headers["x-env"], SECRET);
        assert_eq!(
            headers["cookie"],
            format!("envtoken={SECRET}; token={SECRET}")
        );
        assert!(headers.values().all(HeaderValue::is_sensitive));
    }

    #[test]
    fn file_errors_name_the_option_but_not_the_path_or_value() {
        let spaced = fixture("cookie-spaced", &format!("{SECRET} x"));
        let missing = format!("/nonexistent/{SECRET}");
        let mut cases = Vec::new();
        for (header_file, cookie_file, message) in [
            (
                vec![format!("X-Key={missing}")],
                vec![],
                "--header-file 1: the file cannot be read".to_owned(),
            ),
            (
                vec![format!("X-Key={SECRET}")],
                vec![],
                "--header-file 1: the file cannot be read".to_owned(),
            ),
            (
                vec!["X-Key=".to_owned()],
                vec![],
                "--header-file 1 must be NAME=PATH".to_owned(),
            ),
            (
                vec![],
                vec![format!("token={spaced}")],
                "--cookie-file 1: the cookie value must be nonempty and unquoted, without \
                 spaces, commas, semicolons or backslashes"
                    .to_owned(),
            ),
        ] {
            let case = HeaderOptions {
                header_file,
                cookie_file,
                ..HeaderOptions::default()
            };
            cases.push((case, message));
        }
        cases.push((
            options(&[], &["X-Key=BOTH"], &[], &[]),
            "--header-env 1: the environment variable named after '=' and the same name with \
             _FILE are both set; set only one"
                .to_owned(),
        ));
        cases.push((
            options(&[], &["X-Key=UNREADABLE"], &[], &[]),
            "--header-env 1: the file named by the _FILE variable cannot be read".to_owned(),
        ));
        for (case, message) in cases {
            let error = resolve(&case).unwrap_err();
            assert_eq!(error, message);
            assert!(!error.contains(SECRET), "{error}");
        }
    }

    #[test]
    fn header_limits_are_bounded() {
        let many: Vec<String> = (0..=MAX_HEADERS)
            .map(|index| format!("x-{index}: 1"))
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(resolve(&options(&many[..MAX_HEADERS], &[], &[], &[])).is_ok());
        assert!(resolve(&options(&many, &[], &[], &[])).is_err());

        let value = "v".repeat(MAX_HEADER_VALUE_BYTES);
        let large: Vec<String> = (0..8).map(|index| format!("x-{index}: {value}")).collect();
        let large: Vec<&str> = large.iter().map(String::as_str).collect();
        assert!(resolve(&options(&large[..7], &[], &[], &[])).is_ok());
        assert!(resolve(&options(&large, &[], &[], &[])).is_err());
    }

    #[test]
    fn environment_names_follow_shell_rules() {
        for valid in ["A", "_a1", "API_TOKEN"] {
            assert!(valid_env_name(valid), "{valid}");
        }
        for invalid in ["", "1A", "A-B", "A B", "A=B", &"A".repeat(257)] {
            assert!(!valid_env_name(invalid), "{invalid}");
        }
    }
}
