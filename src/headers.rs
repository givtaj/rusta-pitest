//! Request headers and cookies for the direct `get` and `post` commands.
//!
//! Header and cookie values are treated as secrets: they are never echoed in
//! errors, terminal output or reports. Only lowercase header names are recorded.
//! Arguments are read as plain strings and checked here, because a clap value
//! parser would repeat a rejected value, credential included, in its error.

use std::collections::BTreeMap;

use clap::Args;
use reqwest::header::{COOKIE, HeaderMap, HeaderName, HeaderValue};

use crate::cookie;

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
    /// Send a header whose value is read from an environment variable
    #[arg(long = "header-env", value_name = "NAME=ENV_VAR")]
    pub header_env: Vec<String>,
    /// Send a cookie. Repeat for more; all cookies share one Cookie header.
    /// The value stays in shell history; use --cookie-env for secrets
    #[arg(short = 'b', long = "cookie", value_name = "NAME=VALUE")]
    pub cookies: Vec<String>,
    /// Send a cookie whose value (only the value) is read from an environment variable
    #[arg(long = "cookie-env", value_name = "NAME=ENV_VAR")]
    pub cookie_env: Vec<String>,
}

impl HeaderOptions {
    /// Build the request headers, reading any named environment variables.
    pub fn resolve(&self) -> Result<HeaderMap, String> {
        self.resolve_with(|name| std::env::var(name).ok())
    }

    fn resolve_with(&self, env: impl Fn(&str) -> Option<String>) -> Result<HeaderMap, String> {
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
            let value = read_env(&env, "--header-env", name.as_str(), variable)?;
            headers.insert(name, &value, || {
                format!("environment variable {variable} (--header-env)")
            })?;
        }

        let mut cookies = BTreeMap::new();
        for (index, cookie) in self.cookies.iter().enumerate() {
            let position = index + 1;
            let (name, value) = cookie.split_once('=').ok_or_else(|| {
                format!("--cookie {position} must be NAME=VALUE; cookie files are not supported")
            })?;
            let name = cookie_name("--cookie", position, name)?;
            if !cookie::valid_value(value) {
                return Err(format!(
                    "--cookie {name} needs a nonempty, unquoted value without spaces, \
                     commas, semicolons or backslashes"
                ));
            }
            add_cookie(&mut cookies, name, value.to_owned())?;
        }
        for (index, binding) in self.cookie_env.iter().enumerate() {
            let position = index + 1;
            let (name, variable) = split_binding("--cookie-env", position, binding)?;
            let name = cookie_name("--cookie-env", position, name)?;
            let value = read_env(&env, "--cookie-env", name, variable)?;
            if !cookie::valid_value(&value) {
                return Err(format!(
                    "environment variable {variable} (--cookie-env {name}) must hold only the \
                     cookie value: nonempty and unquoted, without spaces, commas, semicolons \
                     or backslashes"
                ));
            }
            add_cookie(&mut cookies, name, value)?;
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
    /// Add one header. `source` names where the value came from without
    /// repeating it.
    fn insert(
        &mut self,
        name: HeaderName,
        value: &str,
        source: impl Fn() -> String,
    ) -> Result<(), String> {
        if self.map.contains_key(&name) {
            return Err(format!("the {name} header is given more than once"));
        }
        if value.is_empty() {
            return Err(format!("{} has an empty {name} value", source()));
        }
        if value.len() > MAX_HEADER_VALUE_BYTES {
            return Err(format!(
                "{} has a {name} value over {MAX_HEADER_VALUE_BYTES} bytes",
                source()
            ));
        }
        let mut value = HeaderValue::from_str(value).map_err(|_| {
            format!(
                "{} has a {name} value with characters a header cannot carry \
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
    // An invalid name is not repeated: it may be a misplaced credential.
    let name = HeaderName::from_bytes(name.as_bytes())
        .map_err(|_| format!("{option} {position} does not start with a valid header name"))?;
    if reserved(&name) {
        return Err(format!(
            "{option} cannot set {name}; the client manages that header"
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
    // A binding names a variable; it never holds the secret itself, so a
    // value that is not a variable name is not repeated.
    if !valid_env_name(variable) {
        return Err(format!(
            "{option} {position} must name an environment variable after '=' \
             ([A-Za-z_][A-Za-z0-9_]*), not hold the value itself"
        ));
    }
    Ok((name, variable))
}

fn read_env(
    env: &impl Fn(&str) -> Option<String>,
    option: &str,
    name: &str,
    variable: &str,
) -> Result<String, String> {
    env(variable).ok_or_else(|| {
        format!("{option} {name}: environment variable {variable} is not set or is not UTF-8")
    })
}

fn add_cookie(
    cookies: &mut BTreeMap<String, String>,
    name: &str,
    value: String,
) -> Result<(), String> {
    if cookies.insert(name.to_owned(), value).is_some() {
        return Err(format!("the {name} cookie is given more than once"));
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
            cookies: owned(cookies),
            cookie_env: owned(cookie_env),
        }
    }

    fn env(name: &str) -> Option<String> {
        match name {
            "API_TOKEN" => Some(SECRET.to_owned()),
            "BEARER" => Some(format!("Bearer {SECRET}")),
            "WITH_SPACE" => Some(format!("{SECRET} x")),
            "EMPTY" => Some(String::new()),
            _ => None,
        }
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
    fn errors_never_repeat_values() {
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
            options(&[], &[&format!("X-Key={SECRET}-not-a-name")], &[], &[]),
            options(&[], &[SECRET], &[], &[]),
            options(&[], &["X-Key=MISSING"], &[], &[]),
            options(&[], &["X-Key=EMPTY"], &[], &[]),
            options(&[], &[], &[SECRET], &[]),
            options(&[], &[], &[&format!("token={SECRET} x")], &[]),
            options(&[], &[], &[&format!("token=\"{SECRET}\"")], &[]),
            options(&[], &[], &[&format!("{SECRET};x=1")], &[]),
            options(&[], &[], &["token=a", &format!("token={SECRET}")], &[]),
            options(&[], &[], &[], &["token=WITH_SPACE"]),
            options(&[], &[], &[], &["token=MISSING"]),
            options(&[], &[], &[], &["token=EMPTY"]),
            options(&[], &[], &[], &[&format!("token={SECRET}=")]),
            options(&[&format!("Cookie: a={SECRET}")], &[], &["b=1"], &[]),
            options(&[], &[], &["token=1"], &["token=API_TOKEN"]),
        ];
        for case in cases {
            let error = resolve(&case).unwrap_err();
            assert!(!error.contains(SECRET), "{error}");
            assert!(!error.contains("aaaa"), "{error}");
        }
    }

    #[test]
    fn errors_name_the_option_and_variable() {
        assert_eq!(
            resolve(&options(&[], &[], &[], &["token=MISSING"])).unwrap_err(),
            "--cookie-env token: environment variable MISSING is not set or is not UTF-8"
        );
        assert_eq!(
            resolve(&options(&["X-A: 1", "nocolon"], &[], &[], &[])).unwrap_err(),
            "--header 2 must be 'Name: value' (no colon found)"
        );
        assert_eq!(
            resolve(&options(&["Host: example.com"], &[], &[], &[])).unwrap_err(),
            "--header cannot set host; the client manages that header"
        );
        assert_eq!(
            resolve(&options(&[], &[], &["token=1"], &["token=API_TOKEN"])).unwrap_err(),
            "the token cookie is given more than once"
        );
        assert_eq!(
            resolve(&options(&["cookie: a=1"], &[], &["b=1"], &[])).unwrap_err(),
            "use either a Cookie header or --cookie/--cookie-env, not both"
        );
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
