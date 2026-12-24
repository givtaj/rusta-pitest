//! Immutable HTTP plans for explicitly selected workload requests.
//!
//! Secret material is loaded only during execution preparation. It has no
//! Debug/Serialize implementation and never appears in an outcome or error.
mod fixtures;

use fixtures::{BoundFixtures, FieldAssertion, FixtureDecl, FixtureRef, PreparedAssertion};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Component, Path},
    time::Duration,
};

use jsonschema::Validator;
use reqwest::{
    Client, Method, Request, Url,
    header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
};
use serde::Deserialize;
use serde_json::Value;

pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const MAX_BODY_BYTES: usize = 64 * 1024;
use crate::headers::{
    MAX_HEADER_BYTES, MAX_HEADER_VALUE_BYTES, MAX_HEADERS, reserved as reserved_header,
};
const MAX_PATH_BYTES: usize = 8192;
const MAX_QUERY_PAIRS: usize = 32;
const MAX_QUERY_NAME_BYTES: usize = 128;
const MAX_QUERY_VALUE_BYTES: usize = 4096;
const MAX_QUERY_BYTES: usize = 8192;

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Actor {
    #[serde(default)]
    headers_env: BTreeMap<String, String>,
    #[serde(default)]
    fixtures: BTreeMap<String, FixtureDecl>,
}

pub struct BoundActor<'a> {
    headers_env: &'a BTreeMap<String, String>,
    fixtures: BoundFixtures,
    execute: bool,
}

impl Actor {
    pub fn bind(&self, execute: bool) -> Result<BoundActor<'_>, String> {
        Ok(BoundActor {
            headers_env: &self.headers_env,
            fixtures: BoundFixtures::load(&self.fixtures, execute)?,
            execute,
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestSpec {
    pub method: String,
    path: RequestPath,
    #[serde(default)]
    query: Vec<QueryPair>,
    pub body_env: Option<String>,
    pub body_file: Option<String>,
    pub content_type: Option<String>,
    pub idempotency_key_env: Option<String>,
    pub expect_status: Option<u16>,
    pub response_schema: Option<Value>,
    #[serde(default)]
    expect_fields: Vec<FieldAssertion>,
    /// A body held in memory by a request built in process, as `--rate` builds
    /// one. Plan files cannot set it; they name `body_file` or `body_env`.
    #[serde(skip)]
    pub inline_body: Option<Vec<u8>>,
    /// Headers held in memory by a request built in process, as `--rate`
    /// builds one from `-H`/`--cookie`. Plan files cannot set them; actors
    /// name environment variables in `headers_env` instead.
    #[serde(skip)]
    pub inline_headers: HeaderMap,
}

impl RequestSpec {
    /// A request built in process with a literal path and literal query pairs.
    pub fn literal(method: &str, path: &str, query: Vec<(String, String)>) -> Self {
        Self {
            method: method.to_owned(),
            path: RequestPath::Literal(path.to_owned()),
            query: query
                .into_iter()
                .map(|(name, value)| QueryPair {
                    name,
                    value: UrlPart::Literal(value),
                })
                .collect(),
            body_env: None,
            body_file: None,
            content_type: None,
            idempotency_key_env: None,
            expect_status: None,
            response_schema: None,
            expect_fields: Vec::new(),
            inline_body: None,
            inline_headers: HeaderMap::new(),
        }
    }

    pub(super) fn has_field_assertions(&self) -> bool {
        !self.expect_fields.is_empty()
    }
}

pub(super) const FIELD_MISMATCH: &str = "response_field_mismatch";

#[derive(Clone, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum RequestPath {
    Literal(String),
    Segments { segments: Vec<UrlPart> },
}

#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum UrlPart {
    Literal(String),
    Fixture(FixtureRef),
}

impl UrlPart {
    fn resolve<'a>(
        &'a self,
        fixtures: &'a BoundFixtures,
        preview: &'static str,
    ) -> Result<Cow<'a, str>, String> {
        match self {
            Self::Literal(text) => Ok(Cow::Borrowed(text)),
            Self::Fixture(reference) => Ok(fixtures
                .scalar(reference)?
                .unwrap_or(Cow::Borrowed(preview))),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(try_from = "BTreeMap<String, UrlPart>")]
struct QueryPair {
    name: String,
    value: UrlPart,
}

impl TryFrom<BTreeMap<String, UrlPart>> for QueryPair {
    type Error = &'static str;

    fn try_from(mut fields: BTreeMap<String, UrlPart>) -> Result<Self, Self::Error> {
        // A derived struct deserializer also accepts positional arrays. A map
        // enforces object-only pairs.
        if fields.len() != 2 {
            return Err("query_pair_fields_invalid");
        }
        let Some(UrlPart::Literal(name)) = fields.remove("name") else {
            return Err("query_pair_fields_invalid");
        };
        Ok(Self {
            name,
            value: fields.remove("value").ok_or("query_pair_fields_invalid")?,
        })
    }
}

pub struct PreparedRequest {
    request: Request,
    expect_status: Option<u16>,
    response_schema: Option<Validator>,
    assertions: Vec<PreparedAssertion>,
    executable: bool,
}

pub struct Outcome {
    pub passed: bool,
    pub status: Option<u16>,
    pub reason: &'static str,
    pub response_complete: bool,
}

pub fn client(timeout_ms: u64) -> Result<Client, String> {
    if timeout_ms == 0 {
        return Err("timeout_must_be_positive".into());
    }
    Client::builder()
        .http1_only()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .map_err(|_| "http_client_configuration_invalid".into())
}

/// Check and build one request. An error is a code. One about a part of the actor
/// or of the request adds its place, such as `actor.headers_env.Cookie`, and never
/// the variable that stands there or its content.
pub fn prepare(
    base: &Url,
    actor: &BoundActor<'_>,
    spec: &RequestSpec,
    root: &Path,
    allow_writes: bool,
) -> Result<PreparedRequest, String> {
    let execute = actor.execute;
    let method = match spec.method.as_str() {
        "GET" => Method::GET,
        "HEAD" => Method::HEAD,
        "POST" | "PUT" | "PATCH" | "DELETE" if allow_writes || !execute => {
            Method::from_bytes(spec.method.as_bytes()).map_err(|_| "method_unsupported")?
        }
        "POST" | "PUT" | "PATCH" | "DELETE" => {
            return Err("write_execution_requires_opt_in".into());
        }
        _ => return Err("method_unsupported".into()),
    };
    let mut url = target_url(base, &spec.path.resolve(&actor.fixtures)?)?;
    // Keep the caller-selected origin/path fixed before attaching raw query
    // data. Validate and freeze it before loading credentials or body files.
    if let Some(query) = encode_query(&spec.query, &actor.fixtures)? {
        url.set_query(Some(&query));
    }
    let bodies = [
        spec.body_env.is_some(),
        spec.body_file.is_some(),
        spec.inline_body.is_some(),
    ]
    .into_iter()
    .filter(|bound| *bound)
    .count();
    if bodies > 1 {
        return Err("conflicting_body_bindings".into());
    }
    if (method == Method::GET || method == Method::HEAD) && bodies > 0 {
        return Err("bodyless_method_has_body".into());
    }
    if let Some(status) = spec.expect_status
        && !(100..=599).contains(&status)
    {
        return Err("expected_status_invalid".into());
    }
    let response_schema = spec
        .response_schema
        .as_ref()
        .map(|schema| {
            crate::schema::compile(schema, schema).map_err(|_| "response_schema_unsupported")
        })
        .transpose()?;
    if method == Method::HEAD && response_schema.is_some() {
        return Err("head_response_schema_unsupported".into());
    }
    let assertions = actor.fixtures.assertions(&spec.expect_fields)?;
    if method == Method::HEAD && !assertions.is_empty() {
        return Err("head_response_fields_unsupported".into());
    }
    let mut headers = HeaderMap::new();
    if actor.headers_env.len() > MAX_HEADERS {
        return Err("too_many_actor_headers: actor.headers_env".into());
    }
    let mut header_bytes = 0;
    let private_header = |variable: &str, missing: &str| {
        validate_env_name(variable)?;
        if !execute {
            return Ok(HeaderValue::from_static("preview"));
        }
        let secret = crate::secret::env_or_file(variable).map_err(|error| error.code(missing))?;
        secret_header(&secret)
    };
    for (name, variable) in actor.headers_env {
        let place = format!("actor.headers_env.{name}");
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "header_name_invalid: actor.headers_env")?;
        if reserved_header(&name) {
            return Err("header_reserved: actor.headers_env".into());
        }
        let value = private_header(variable, "header_environment_missing").map_err(at(&place))?;
        insert_header(&mut headers, name, value, &mut header_bytes)?;
    }
    for (name, value) in &spec.inline_headers {
        if reserved_header(name) {
            return Err("header_reserved".into());
        }
        let mut value = value.clone();
        value.set_sensitive(true);
        insert_header(&mut headers, name.clone(), value, &mut header_bytes)?;
    }
    if let Some(content_type) = &spec.content_type {
        let value = HeaderValue::from_str(content_type).map_err(|_| "content_type_invalid")?;
        insert_header(&mut headers, CONTENT_TYPE, value, &mut header_bytes)?;
    }
    if let Some(variable) = &spec.idempotency_key_env {
        let value = private_header(variable, "idempotency_environment_missing")
            .map_err(at("request.idempotency_key_env"))?;
        insert_header(
            &mut headers,
            HeaderName::from_static("idempotency-key"),
            value,
            &mut header_bytes,
        )?;
    }
    if let Some(variable) = &spec.body_env {
        validate_env_name(variable).map_err(at("request.body_env"))?;
    }
    if let Some(path) = &spec.body_file {
        validate_body_path(path).map_err(at("request.body_file"))?;
    }
    let mut request = Request::new(method, url);
    *request.headers_mut() = headers;
    if execute {
        let body = if let Some(variable) = &spec.body_env {
            let place = at("request.body_env");
            let body = crate::secret::env_or_file(variable)
                .map_err(|error| place(error.code("body_environment_missing")))?;
            if body.len() > MAX_BODY_BYTES {
                return Err(place("body_exceeds_65536_byte_limit".into()));
            }
            Some(body.into_bytes())
        } else if let Some(path) = &spec.body_file {
            Some(read_body(root, path).map_err(at("request.body_file"))?)
        } else if let Some(body) = &spec.inline_body {
            if body.len() > MAX_BODY_BYTES {
                return Err("body_exceeds_65536_byte_limit".into());
            }
            Some(body.clone())
        } else {
            None
        };
        if let Some(body) = body {
            *request.body_mut() = Some(body.into());
        }
    }
    Ok(PreparedRequest {
        request,
        expect_status: spec.expect_status,
        response_schema,
        assertions,
        executable: execute,
    })
}

/// Add to an error code the place of the value that it is about.
fn at(place: &str) -> impl Fn(String) -> String {
    move |code| format!("{code}: {place}")
}

fn validate_env_name(variable: &str) -> Result<(), String> {
    if !crate::headers::valid_env_name(variable) {
        return Err("environment_binding_name_invalid".into());
    }
    Ok(())
}

fn secret_header(secret: &str) -> Result<HeaderValue, String> {
    if secret.is_empty() || secret.len() > MAX_HEADER_VALUE_BYTES {
        return Err("header_value_empty_or_exceeds_limit".into());
    }
    let mut value = HeaderValue::from_str(secret).map_err(|_| "header_value_invalid")?;
    value.set_sensitive(true);
    Ok(value)
}

fn insert_header(
    headers: &mut HeaderMap,
    name: HeaderName,
    value: HeaderValue,
    total: &mut usize,
) -> Result<(), String> {
    if headers.contains_key(&name) {
        return Err("conflicting_request_headers".into());
    }
    *total += name.as_str().len() + value.as_bytes().len();
    if value.as_bytes().len() > MAX_HEADER_VALUE_BYTES
        || *total > MAX_HEADER_BYTES
        || headers.len() >= MAX_HEADERS
    {
        return Err("headers_exceed_limit".into());
    }
    headers.insert(name, value);
    Ok(())
}

/// Check the target on its own, so that an error about it blames no request.
pub fn check_base(base: &Url) -> Result<(), String> {
    if !matches!(base.scheme(), "http" | "https")
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err("base_url_invalid".into());
    }
    validate_path(base.path(), false)
}

fn target_url(base: &Url, path: &str) -> Result<Url, String> {
    check_base(base)?;
    validate_path(path, true)?;
    let prefix = base.path().trim_end_matches('/');
    let combined = format!("{prefix}{path}");
    // Parsing a complete URL preserves valid %-encoded path data. Setting path
    // segments would instead encode '%' again or permit URL-library dot removal.
    let origin = base.origin().ascii_serialization();
    let url = Url::parse(&format!("{origin}{combined}")).map_err(|_| "request_path_invalid")?;
    if url.origin() != base.origin()
        || url.path() != combined
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("request_path_invalid".into());
    }
    Ok(url)
}

impl RequestPath {
    fn resolve<'a>(&'a self, fixtures: &BoundFixtures) -> Result<Cow<'a, str>, String> {
        let segments = match self {
            Self::Literal(path) => return Ok(Cow::Borrowed(path)),
            Self::Segments { segments } => segments,
        };
        if segments.is_empty() {
            return Err("request_path_invalid".into());
        }
        let mut path = String::new();
        for segment in segments {
            let value = segment.resolve(fixtures, "x")?;
            if value.is_empty() {
                return Err("request_path_invalid".into());
            }
            path.push('/');
            append_encoded(&mut path, &value, MAX_PATH_BYTES, "request_path_invalid")?;
        }
        // target_url applies the existing decoded separator, control and dot-segment rules.
        Ok(Cow::Owned(path))
    }
}

fn unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

// Path segments and query components both use raw UTF-8 data and RFC 3986 unreserved bytes.
fn append_encoded(
    out: &mut String,
    raw: &str,
    limit: usize,
    error: &'static str,
) -> Result<(), String> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let size: usize = raw.bytes().map(|b| if unreserved(b) { 1 } else { 3 }).sum();
    if out.len() + size > limit {
        return Err(error.into());
    }
    for byte in raw.bytes() {
        if unreserved(byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    Ok(())
}

fn encode_query(pairs: &[QueryPair], fixtures: &BoundFixtures) -> Result<Option<String>, String> {
    if pairs.is_empty() {
        return Ok(None);
    }
    if pairs.len() > MAX_QUERY_PAIRS {
        return Err("query_pair_limit".into());
    }
    let mut encoded = String::new();
    for (index, pair) in pairs.iter().enumerate() {
        if pair.name.is_empty() || pair.name.len() > MAX_QUERY_NAME_BYTES {
            return Err("query_name_empty_or_exceeds_limit".into());
        }
        let value = pair.value.resolve(fixtures, "")?;
        if value.len() > MAX_QUERY_VALUE_BYTES {
            return Err("query_value_exceeds_limit".into());
        }
        if index > 0 {
            encoded.push('&');
        }
        let limit = "query_encoded_bytes_exceed_limit";
        append_encoded(&mut encoded, &pair.name, MAX_QUERY_BYTES, limit)?;
        encoded.push('=');
        append_encoded(&mut encoded, &value, MAX_QUERY_BYTES, limit)?;
    }
    Ok(Some(encoded))
}

fn validate_path(path: &str, request: bool) -> Result<(), String> {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || !path.starts_with('/')
        || path.starts_with("//")
        || path
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
        || path.contains(['\\', '?', '#'])
    {
        return Err("request_path_invalid".into());
    }
    for segment in path.split('/') {
        let bytes = segment.as_bytes();
        let mut decoded = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            let byte = if bytes[index] == b'%' {
                if index + 2 >= bytes.len() {
                    return Err("request_path_invalid".into());
                }
                let high = hex(bytes[index + 1]).ok_or("request_path_invalid")?;
                let low = hex(bytes[index + 2]).ok_or("request_path_invalid")?;
                index += 3;
                let byte = high * 16 + low;
                // Encoded separators/controls are rejected before a server can
                // reinterpret them as a new path or transport syntax.
                if matches!(byte, b'/' | b'\\') || byte.is_ascii_control() {
                    return Err("request_path_invalid".into());
                }
                byte
            } else {
                let byte = bytes[index];
                index += 1;
                byte
            };
            decoded.push(byte);
        }
        if matches!(decoded.as_slice(), b"." | b"..") {
            return Err("request_path_invalid".into());
        }
    }
    if request && path.contains("//") {
        return Err("request_path_invalid".into());
    }
    Ok(())
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn validate_body_path(path: &str) -> Result<(), String> {
    if path.is_empty()
        || Path::new(path)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("body_file_path_invalid".into());
    }
    Ok(())
}

fn read_body(root: &Path, path: &str) -> Result<Vec<u8>, String> {
    let root = root.canonicalize().map_err(|_| "body_file_unavailable")?;
    let path = root
        .join(path)
        .canonicalize()
        .map_err(|_| "body_file_unavailable")?;
    if !path.starts_with(&root) {
        return Err("body_file_outside_workload_root".into());
    }
    let metadata = path.metadata().map_err(|_| "body_file_unavailable")?;
    if !metadata.is_file() {
        return Err("body_file_must_be_regular".into());
    }
    if metadata.len() > MAX_BODY_BYTES as u64 {
        return Err("body_exceeds_65536_byte_limit".into());
    }
    let mut body = Vec::new();
    File::open(path)
        .map_err(|_| "body_file_unavailable")?
        .take(MAX_BODY_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|_| "body_file_unavailable")?;
    if body.len() > MAX_BODY_BYTES {
        return Err("body_exceeds_65536_byte_limit".into());
    }
    Ok(body)
}

pub async fn execute(client: &Client, prepared: &PreparedRequest) -> Outcome {
    if !prepared.executable {
        return failed(None, "preview_not_executable");
    }
    let Some(request) = prepared.request.try_clone() else {
        return failed(None, "request_not_replayable");
    };
    let method = request.method().clone();
    let mut response = match client.execute(request).await {
        Ok(response) => response,
        Err(error) if error.is_timeout() => return failed(None, "timeout"),
        Err(_) => return failed(None, "transport_error"),
    };
    let status = response.status().as_u16();
    if method != Method::HEAD
        && !matches!(status, 204 | 205 | 304)
        && response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return failed(Some(status), "response_exceeds_limit");
    }
    let check_json = prepared.response_schema.is_some() || !prepared.assertions.is_empty();
    let mut body = Vec::new();
    let mut body_bytes = 0usize;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if body_bytes.saturating_add(chunk.len()) <= MAX_RESPONSE_BYTES => {
                body_bytes += chunk.len();
                if check_json {
                    body.extend_from_slice(&chunk);
                }
            }
            Ok(Some(_)) => return failed(Some(status), "response_exceeds_limit"),
            Ok(None) => break,
            Err(error) if error.is_timeout() => return failed(Some(status), "timeout"),
            Err(_) => return failed(Some(status), "response_body_error"),
        }
    }
    let accepted = prepared
        .expect_status
        .map_or((200..=299).contains(&status), |expected| status == expected);
    if !accepted {
        return rejected(status, "unexpected_status");
    }
    if method == Method::HEAD || matches!(status, 204 | 205 | 304) {
        if body_bytes != 0 {
            return rejected(status, "unexpected_body");
        }
        if prepared.response_schema.is_some() {
            return rejected(status, "response_schema_body_unavailable");
        }
        if !prepared.assertions.is_empty() {
            return rejected(status, "response_field_body_unavailable");
        }
    } else if check_json {
        let Ok(value) = crate::strict_json::parse_json_with_limit(&body, MAX_RESPONSE_BYTES) else {
            return rejected(status, "response_json_invalid");
        };
        if prepared
            .response_schema
            .as_ref()
            .is_some_and(|schema| !schema.is_valid(&value))
        {
            return rejected(status, "response_schema_mismatch");
        }
        if !prepared
            .assertions
            .iter()
            .all(|assertion| assertion.matches(&value))
        {
            return rejected(status, FIELD_MISMATCH);
        }
    }
    Outcome {
        passed: true,
        status: Some(status),
        reason: "passed",
        response_complete: true,
    }
}

fn failed(status: Option<u16>, reason: &'static str) -> Outcome {
    Outcome {
        passed: false,
        status,
        reason,
        response_complete: false,
    }
}

fn rejected(status: u16, reason: &'static str) -> Outcome {
    Outcome {
        response_complete: true,
        ..failed(Some(status), reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::{TcpListener, TcpStream},
        path::PathBuf,
        process::Command,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
        },
        thread,
        time::Instant,
    };

    fn prepare(
        base: &Url,
        actor: &Actor,
        spec: &RequestSpec,
        root: &Path,
        execute: bool,
        writes: bool,
    ) -> Result<PreparedRequest, String> {
        super::prepare(base, &actor.bind(execute)?, spec, root, writes)
    }

    fn spec(method: &str, path: &str) -> RequestSpec {
        RequestSpec::literal(method, path, Vec::new())
    }

    fn actor() -> Actor {
        Actor::default()
    }

    fn base() -> Url {
        Url::parse("http://127.0.0.1:1/api/v1").unwrap()
    }

    fn preview(spec: &RequestSpec) -> Result<PreparedRequest, String> {
        prepare(&base(), &actor(), spec, Path::new("/missing"), false, false)
    }

    fn pair(name: &str, value: &str) -> QueryPair {
        QueryPair {
            name: name.into(),
            value: UrlPart::Literal(value.into()),
        }
    }

    #[test]
    fn query_encoding_preserves_origin_path_order_and_raw_utf8() {
        let mut request = spec("GET", "/widgets/red%3Bblue");
        assert!(preview(&request).unwrap().request.url().query().is_none());
        request.query = vec![
            pair("a&= +%", ":/?#[]@!$&'()*+,;=%2F "),
            pair("tag", "café/猫"),
            pair("tag", ""),
            pair("unreserved", "AZaz09-._~"),
            pair("controls", "\0\r\n\t"),
        ];
        let plan = preview(&request).unwrap();
        assert_eq!(plan.request.url().origin(), base().origin());
        assert_eq!(plan.request.url().path(), "/api/v1/widgets/red%3Bblue");
        assert_eq!(plan.request.url().fragment(), None);
        assert_eq!(
            plan.request.url().query().unwrap(),
            "a%26%3D%20%2B%25=%3A%2F%3F%23%5B%5D%40%21%24%26%27%28%29%2A%2B%2C%3B%3D%252F%20&tag=caf%C3%A9%2F%E7%8C%AB&tag=&unreserved=AZaz09-._~&controls=%00%0D%0A%09"
        );
        let decoded: Vec<_> = plan.request.url().query_pairs().collect();
        for ((name, value), original) in decoded.iter().zip(&request.query) {
            assert_eq!(name, &original.name);
            assert_eq!(
                value,
                &original
                    .value
                    .resolve(&BoundFixtures::default(), "")
                    .unwrap()
            );
        }
    }

    #[test]
    fn query_limits_include_utf8_expansion_and_separators() {
        let fixtures = BoundFixtures::default();
        let encode_query = |pairs: &[QueryPair]| super::encode_query(pairs, &fixtures);
        assert!(encode_query(&vec![pair("x", ""); MAX_QUERY_PAIRS]).is_ok());
        assert_eq!(
            encode_query(&vec![pair("x", ""); MAX_QUERY_PAIRS + 1]).unwrap_err(),
            "query_pair_limit"
        );
        assert!(encode_query(&[pair(&"é".repeat(64), "")]).is_ok());
        assert_eq!(
            encode_query(&[pair(&"é".repeat(65), "")]).unwrap_err(),
            "query_name_empty_or_exceeds_limit"
        );
        assert!(encode_query(&[pair("x", &"x".repeat(MAX_QUERY_VALUE_BYTES))]).is_ok());
        assert_eq!(
            encode_query(&[pair("x", &"x".repeat(MAX_QUERY_VALUE_BYTES + 1))]).unwrap_err(),
            "query_value_exceeds_limit"
        );
        let exact = vec![pair("x", &"x".repeat(4096)), pair("y", &"y".repeat(4091))];
        assert_eq!(
            encode_query(&exact).unwrap().unwrap().len(),
            MAX_QUERY_BYTES
        );
        let mut excessive = exact;
        excessive[1] = pair("y", &"y".repeat(4092));
        assert_eq!(
            encode_query(&excessive).unwrap_err(),
            "query_encoded_bytes_exceed_limit"
        );
        let expanded = format!("{}xx", "é".repeat(1364));
        assert_eq!(
            encode_query(&[pair("q", &expanded)])
                .unwrap()
                .unwrap()
                .len(),
            8188
        );
        assert_eq!(
            encode_query(&[pair("q", &format!("{expanded}é"))]).unwrap_err(),
            "query_encoded_bytes_exceed_limit"
        );
    }

    #[test]
    fn query_validation_precedes_runtime_secret_loading() {
        let mut request = spec("GET", "/items");
        request.query = vec![pair("", "private-query-value")];
        let actor = Actor {
            headers_env: BTreeMap::from([("Cookie".into(), "RUSTA_MISSING_QUERY_TEST".into())]),
            ..Actor::default()
        };
        assert_eq!(
            prepare(&base(), &actor, &request, Path::new("."), true, false)
                .err()
                .unwrap(),
            "query_name_empty_or_exceeds_limit"
        );
    }

    #[test]
    fn prepared_requests_can_be_shared_without_mutable_actor_state() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<PreparedRequest>();
    }

    #[test]
    fn structured_paths_require_nonempty_segments_and_preserve_path_boundaries() {
        use serde_json::json;
        for invalid in [
            json!([["x"]]),
            json!({"segments": ["x"], "extra": true}),
            json!({"segments": []}),
            json!({"segments": [""]}),
            json!({"segments": ["ok", ""]}),
            json!({"segments": ["."]}),
            json!({"segments": [".."]}),
            json!({"segments": ["a/b"]}),
            json!({"segments": ["a\\b"]}),
            json!({"segments": ["a\nb"]}),
            json!({"segments": ["a".repeat(MAX_PATH_BYTES)]}),
        ] {
            let request =
                serde_json::from_value::<RequestSpec>(json!({"method": "GET", "path": invalid}));
            if let Ok(request) = request {
                assert!(preview(&request).is_err());
            }
        }
        let request: RequestSpec = serde_json::from_value(json!({
            "method": "GET", "path": {"segments": ["items", "a b%2F?"]}
        }))
        .unwrap();
        let prepared = preview(&request).unwrap();
        assert_eq!(prepared.request.url().path(), "/api/v1/items/a%20b%252F%3F");
    }

    #[test]
    fn preview_allows_a_private_component_to_fit_at_the_size_limit() {
        use serde_json::json;
        let actor: Actor = serde_json::from_value(json!({
            "fixtures": {"v": {"env": "RUSTA_FIXTURE_BOUNDARY", "type": "string"}}
        }))
        .unwrap();
        let request: RequestSpec = serde_json::from_value(json!({
            "method":"GET",
            "path":{"segments":["x".repeat(MAX_PATH_BYTES - 3), {"fixture":"v"}]},
            "query":[{"name":"a","value":"x".repeat(4096)},{"name":"b","value":"x".repeat(4088)},
                     {"name":"v","value":{"fixture":"v"}}]
        }))
        .unwrap();
        assert!(prepare(&base(), &actor, &request, Path::new("."), false, false).is_ok());
    }

    #[test]
    fn paths_keep_base_prefix_and_encoded_data() {
        for (path, expected) in [
            ("/widgets", "/api/v1/widgets"),
            (
                "/widgets/red%3Bblue%2Cgreen",
                "/api/v1/widgets/red%3Bblue%2Cgreen",
            ),
            ("/widgets/50%25", "/api/v1/widgets/50%25"),
        ] {
            let plan = preview(&spec("GET", path)).unwrap();
            assert_eq!(plan.request.url().path(), expected);
        }
        let prefixed = Url::parse("http://127.0.0.1:1/api/v1/").unwrap();
        assert_eq!(
            target_url(&prefixed, "/widgets").unwrap().path(),
            "/api/v1/widgets"
        );
    }

    #[test]
    fn path_escape_and_ambiguous_percent_encodings_are_rejected() {
        for path in [
            "https://other.invalid/",
            "//other.invalid/",
            "relative",
            "/../escape",
            "/a/./b",
            "/%2e%2e/escape",
            "/a/.%2E/b",
            "/a/%2f/b",
            "/a/%5C/b",
            "/a\\b",
            "/a?secret=value",
            "/a#fragment",
            "/a/%00",
            "/a/%0a",
            "/a/%",
            "/a/%xy",
            "/a//b",
            "/a b",
        ] {
            assert!(preview(&spec("GET", path)).is_err(), "accepted {path}");
        }
        for url in [
            "ftp://example.invalid/",
            "http://user:pass@example.invalid/",
            "http://example.invalid/?token=x",
            "http://example.invalid/#x",
        ] {
            assert!(
                prepare(
                    &Url::parse(url).unwrap(),
                    &actor(),
                    &spec("GET", "/"),
                    Path::new("."),
                    false,
                    false
                )
                .is_err()
            );
        }
    }

    #[test]
    fn preview_does_not_read_credentials_or_body_files() {
        let actor = Actor {
            headers_env: BTreeMap::from([(
                "Cookie".into(),
                "RUSTA_NONEXISTENT_SECRET_SENTINEL".into(),
            )]),
            ..Actor::default()
        };
        let mut request = spec("POST", "/items");
        request.body_file = Some("not-created/body.bin".into());
        request.idempotency_key_env = Some("RUSTA_NONEXISTENT_KEY_SENTINEL".into());
        let plan = prepare(
            &base(),
            &actor,
            &request,
            Path::new("/missing"),
            false,
            true,
        )
        .unwrap();
        assert!(!plan.executable);
        assert!(plan.request.body().is_none());
        assert_eq!(plan.request.headers()["cookie"], "preview");
        request.body_file = None;
        request.body_env = Some("RUSTA_NONEXISTENT_BODY_SENTINEL".into());
        assert!(
            prepare(
                &base(),
                &actor,
                &request,
                Path::new("/missing"),
                false,
                true
            )
            .is_ok()
        );
    }

    #[tokio::test]
    async fn preview_plan_cannot_accidentally_execute() {
        let plan = preview(&spec("GET", "/items")).unwrap();
        let outcome = execute(&client(100).unwrap(), &plan).await;
        assert!(!outcome.passed);
        assert_eq!(outcome.status, None);
        assert_eq!(outcome.reason, "preview_not_executable");
        assert!(!outcome.response_complete);
    }

    #[test]
    fn writes_and_body_bindings_require_explicit_valid_configuration() {
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            let request = spec(method, "/items");
            assert!(preview(&request).is_ok());
            assert_eq!(
                prepare(&base(), &actor(), &request, Path::new("."), true, false)
                    .err()
                    .unwrap(),
                "write_execution_requires_opt_in"
            );
            assert!(prepare(&base(), &actor(), &request, Path::new("."), false, true).is_ok());
        }
        for method in ["CONNECT", "OPTIONS", "TRACE", "get"] {
            assert_eq!(
                preview(&spec(method, "/items")).err().unwrap(),
                "method_unsupported"
            );
        }
        let mut request = spec("GET", "/items");
        request.body_env = Some("BODY".into());
        assert_eq!(preview(&request).err().unwrap(), "bodyless_method_has_body");
        request.method = "POST".into();
        request.body_file = Some("body.bin".into());
        assert_eq!(
            prepare(&base(), &actor(), &request, Path::new("."), false, true)
                .err()
                .unwrap(),
            "conflicting_body_bindings"
        );
        // A body held in memory is a third binding and conflicts with either.
        for (body_env, body_file) in [(Some("BODY"), None), (None, Some("body.bin"))] {
            let mut request = spec("POST", "/items");
            request.body_env = body_env.map(Into::into);
            request.body_file = body_file.map(Into::into);
            request.inline_body = Some(b"{}".to_vec());
            assert_eq!(
                prepare(&base(), &actor(), &request, Path::new("."), false, true)
                    .err()
                    .unwrap(),
                "conflicting_body_bindings"
            );
        }
        let mut request = spec("GET", "/items");
        request.inline_body = Some(b"{}".to_vec());
        assert_eq!(preview(&request).err().unwrap(), "bodyless_method_has_body");
    }

    #[test]
    fn plan_files_cannot_supply_an_in_memory_body() {
        let parsed = serde_json::from_value::<RequestSpec>(serde_json::json!({
            "method": "POST", "path": "/items", "inline_body": [123, 125],
        }));
        assert!(parsed.is_err());
        let parsed: RequestSpec =
            serde_json::from_value(serde_json::json!({"method": "POST", "path": "/items"}))
                .unwrap();
        assert!(parsed.inline_body.is_none());
    }

    #[test]
    fn headers_reject_case_insensitive_collisions_and_transport_overrides() {
        for header in [
            "Host",
            "Content-Length",
            "Transfer-Encoding",
            "Connection",
            "Proxy-Authorization",
            "TE",
            "Upgrade",
            "Set-Cookie",
        ] {
            let actor = Actor {
                headers_env: BTreeMap::from([(header.into(), "TOKEN".into())]),
                ..Actor::default()
            };
            assert_eq!(
                prepare(
                    &base(),
                    &actor,
                    &spec("GET", "/"),
                    Path::new("."),
                    false,
                    false
                )
                .err()
                .unwrap(),
                "header_reserved: actor.headers_env"
            );
        }
        let actor = Actor {
            headers_env: BTreeMap::from([
                ("Cookie".into(), "ONE".into()),
                ("cookie".into(), "TWO".into()),
            ]),
            ..Actor::default()
        };
        assert_eq!(
            prepare(
                &base(),
                &actor,
                &spec("GET", "/"),
                Path::new("."),
                false,
                false
            )
            .err()
            .unwrap(),
            "conflicting_request_headers"
        );
        let actor = Actor {
            headers_env: BTreeMap::from([("Content-Type".into(), "TYPE".into())]),
            ..Actor::default()
        };
        let mut request = spec("GET", "/");
        request.content_type = Some("application/json".into());
        assert_eq!(
            prepare(&base(), &actor, &request, Path::new("."), false, false)
                .err()
                .unwrap(),
            "conflicting_request_headers"
        );
        let actor = Actor {
            headers_env: BTreeMap::from([("Idempotency-Key".into(), "ONE".into())]),
            ..Actor::default()
        };
        request.content_type = None;
        request.idempotency_key_env = Some("TWO".into());
        assert_eq!(
            prepare(&base(), &actor, &request, Path::new("."), false, false)
                .err()
                .unwrap(),
            "conflicting_request_headers"
        );
    }

    #[test]
    fn inline_headers_are_sent_hidden_and_checked_like_actor_headers() {
        let mut request = spec("POST", "/items");
        request.inline_headers.insert(
            HeaderName::from_static("cookie"),
            HeaderValue::from_static("session=synthetic"),
        );
        request.inline_body = Some(b"{}".to_vec());
        let plan = prepare(&base(), &actor(), &request, Path::new("."), true, true).unwrap();
        let sent = &plan.request.headers()["cookie"];
        assert_eq!(sent, "session=synthetic");
        assert!(sent.is_sensitive());

        // An actor binding for the same header conflicts instead of merging.
        let cookie_actor = Actor {
            headers_env: BTreeMap::from([("Cookie".into(), "RUSTA_UNUSED".into())]),
            ..Actor::default()
        };
        assert_eq!(
            prepare(
                &base(),
                &cookie_actor,
                &request,
                Path::new("."),
                false,
                true
            )
            .err()
            .unwrap(),
            "conflicting_request_headers"
        );
        // So does a Content-Type header beside the request's content type.
        request.inline_headers.clear();
        request.inline_headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/merge-patch+json"),
        );
        request.content_type = Some("application/json".into());
        assert_eq!(
            prepare(&base(), &actor(), &request, Path::new("."), true, true)
                .err()
                .unwrap(),
            "conflicting_request_headers"
        );
        request.inline_headers.clear();
        request.inline_headers.insert(
            HeaderName::from_static("host"),
            HeaderValue::from_static("example.com"),
        );
        assert_eq!(
            prepare(&base(), &actor(), &request, Path::new("."), true, true)
                .err()
                .unwrap(),
            "header_reserved"
        );
    }

    #[test]
    fn invalid_headers_and_bindings_never_show_the_variable_or_its_content() {
        let sentinel = "SECRET_SENTINEL";
        let error = secret_header(&format!("{sentinel}\r\nX-Injected: yes"))
            .err()
            .unwrap();
        assert_eq!(error, "header_value_invalid");
        assert!(!error.contains(sentinel));
        assert!(secret_header("").is_err());
        assert!(secret_header(&"x".repeat(MAX_HEADER_VALUE_BYTES + 1)).is_err());
        let actor = Actor {
            headers_env: BTreeMap::from([(
                "Cookie".into(),
                "RUSTA_NONEXISTENT_SECRET_SENTINEL".into(),
            )]),
            ..Actor::default()
        };
        let error = prepare(
            &base(),
            &actor,
            &spec("GET", "/"),
            Path::new("."),
            true,
            false,
        )
        .err()
        .unwrap();
        assert_eq!(
            error,
            "header_environment_missing: actor.headers_env.Cookie"
        );
        assert!(!error.contains(sentinel));
        let actor = Actor {
            headers_env: BTreeMap::from([("X-Bad\nName".into(), "TOKEN".into())]),
            ..Actor::default()
        };
        assert_eq!(
            prepare(
                &base(),
                &actor,
                &spec("GET", "/"),
                Path::new("."),
                false,
                false
            )
            .err()
            .unwrap(),
            "header_name_invalid: actor.headers_env"
        );
        for variable in ["", "9TOKEN", "TOKEN=value", "TOKEN\n"] {
            assert!(validate_env_name(variable).is_err());
        }
    }

    #[test]
    fn header_and_body_limits_are_bounded() {
        let actor = Actor {
            headers_env: (0..=MAX_HEADERS)
                .map(|index| (format!("X-{index}"), "TOKEN".into()))
                .collect(),
            ..Actor::default()
        };
        assert_eq!(
            prepare(
                &base(),
                &actor,
                &spec("GET", "/"),
                Path::new("."),
                false,
                false
            )
            .err()
            .unwrap(),
            "too_many_actor_headers: actor.headers_env"
        );
        let mut headers = HeaderMap::new();
        let mut total = 0;
        for index in 0..8 {
            let result = insert_header(
                &mut headers,
                HeaderName::from_bytes(format!("x-{index}").as_bytes()).unwrap(),
                HeaderValue::from_bytes(&vec![b'x'; MAX_HEADER_VALUE_BYTES]).unwrap(),
                &mut total,
            );
            assert_eq!(result.is_ok(), index < 7);
        }
        let directory = TempDir::new();
        std::fs::write(directory.0.join("large.bin"), vec![0; MAX_BODY_BYTES + 1]).unwrap();
        assert_eq!(
            read_body(&directory.0, "large.bin").err().unwrap(),
            "body_exceeds_65536_byte_limit"
        );
        for path in ["", "/absolute", "../outside", "a/../outside", "./body.bin"] {
            assert!(validate_body_path(path).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn body_file_symlinks_cannot_leave_the_workload_directory() {
        let directory = TempDir::new();
        let outside = TempDir::new();
        std::fs::write(outside.0.join("outside.bin"), b"synthetic outside data").unwrap();
        std::os::unix::fs::symlink(outside.0.join("outside.bin"), directory.0.join("body.bin"))
            .unwrap();
        assert_eq!(
            read_body(&directory.0, "body.bin").err().unwrap(),
            "body_file_outside_workload_root"
        );
    }

    #[test]
    fn response_schema_validation_uses_only_local_supported_schema() {
        let mut request = spec("GET", "/");
        request.response_schema = Some(
            serde_json::json!({"type":"object","required":["ok"],"properties":{"ok":{"type":"boolean"}}}),
        );
        assert!(preview(&request).is_ok());
        request.response_schema =
            Some(serde_json::json!({"$ref":"https://example.invalid/schema"}));
        assert_eq!(
            preview(&request).err().unwrap(),
            "response_schema_unsupported"
        );
        request.response_schema =
            Some(serde_json::json!({"$defs":{"flag":{"type":"boolean"}},"$ref":"#/$defs/flag"}));
        assert!(preview(&request).is_ok());
        request.method = "HEAD".into();
        assert_eq!(
            preview(&request).err().unwrap(),
            "head_response_schema_unsupported"
        );
    }

    #[derive(Clone)]
    struct Response {
        status: u16,
        body: Vec<u8>,
        delay_ms: u64,
        headers: &'static str,
        chunked: bool,
    }

    #[derive(Debug)]
    struct Captured {
        path: String,
        headers: BTreeMap<String, String>,
        body: Vec<u8>,
    }

    struct Server {
        url: Url,
        captured: Arc<Mutex<Vec<Captured>>>,
        stop: Arc<AtomicBool>,
        worker: Option<thread::JoinHandle<()>>,
    }

    impl Server {
        fn start(response: Response) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url =
                Url::parse(&format!("http://{}/prefix", listener.local_addr().unwrap())).unwrap();
            let captured = Arc::new(Mutex::new(Vec::new()));
            let shared = Arc::clone(&captured);
            let stop = Arc::new(AtomicBool::new(false));
            let should_stop = Arc::clone(&stop);
            let worker = thread::spawn(move || {
                let started = Instant::now();
                while !should_stop.load(Ordering::Relaxed)
                    && started.elapsed() < Duration::from_secs(10)
                {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            handle(stream, &response, &shared);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1))
                        }
                        Err(error) => panic!("loopback fixture failed: {error}"),
                    }
                }
            });
            Self {
                url,
                captured,
                stop,
                worker: Some(worker),
            }
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let joined = self.worker.take().unwrap().join();
            if !thread::panicking() {
                joined.unwrap();
            }
        }
    }

    fn handle(mut stream: TcpStream, response: &Response, captured: &Mutex<Vec<Captured>>) {
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        // A client can reject Content-Length before consuming the body. Drop
        // joins this worker on the test's current-thread Tokio runtime, so it
        // cannot rely on that runtime polling connection cleanup to unblock us.
        stream
            .set_write_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let method = line.split_whitespace().next().unwrap().to_string();
        let path = line.split_whitespace().nth(1).unwrap().to_string();
        let mut headers = BTreeMap::new();
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            headers.insert(name.to_ascii_lowercase(), value.trim().to_string());
        }
        let length = headers
            .get("content-length")
            .map_or(0, |value| value.parse().unwrap());
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        captured.lock().unwrap().push(Captured {
            path,
            headers,
            body,
        });
        thread::sleep(Duration::from_millis(response.delay_ms));
        let framing = if response.chunked {
            "Transfer-Encoding: chunked".to_string()
        } else {
            format!("Content-Length: {}", response.body.len())
        };
        let head = format!(
            "HTTP/1.1 {} Fixture\r\n{framing}\r\nConnection: close\r\n{}\r\n",
            response.status, response.headers
        );
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        if method == "HEAD" {
            return;
        }
        if response.chunked {
            for chunk in response.body.chunks(4096) {
                if write!(stream, "{:x}\r\n", chunk.len()).is_err()
                    || stream.write_all(chunk).is_err()
                    || stream.write_all(b"\r\n").is_err()
                {
                    return;
                }
            }
            let _ = stream.write_all(b"0\r\n\r\n");
        } else {
            // Early rejection, disconnect, and the bounded write timeout are
            // expected fixture outcomes; do not retry a partially sent body.
            let _ = stream.write_all(&response.body);
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "rusta-workload-http-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let mut directory = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                directory.mode(0o700);
            }
            // Atomic creation refuses an existing directory or symlink. Keep
            // fixture files inaccessible to other users even under umask 000.
            directory.create(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn fixture_directory_has_private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let directory = TempDir::new();
        assert_eq!(
            std::fs::metadata(&directory.0)
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }

    fn response(status: u16, body: &[u8]) -> Response {
        Response {
            status,
            body: body.into(),
            delay_ms: 0,
            headers: "",
            chunked: false,
        }
    }

    #[test]
    fn fixture_teardown_is_bounded_when_peer_does_not_read_response() {
        let mut fixture = response(200, b"");
        // Exceed normal socket buffers so the writer has to wait for a peer
        // which stays connected but never consumes response headers or bytes.
        fixture.body = vec![b'x'; 32 * MAX_RESPONSE_BYTES];
        let server = Server::start(fixture);
        let captured = Arc::clone(&server.captured);
        let mut peer = TcpStream::connect((
            server.url.host_str().unwrap(),
            server.url.port_or_known_default().unwrap(),
        ))
        .unwrap();
        peer.write_all(b"GET /prefix/nonreading HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let accepted_by = Instant::now() + Duration::from_secs(2);
        while captured.lock().unwrap().is_empty() && Instant::now() < accepted_by {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(captured.lock().unwrap().len(), 1);
        let (finished, completion) = std::sync::mpsc::channel();
        let teardown = thread::spawn(move || {
            drop(server);
            finished.send(()).unwrap();
        });
        let bounded = completion.recv_timeout(Duration::from_secs(5)).is_ok();
        // Also release an unfixed fixture before failing, rather than leaving
        // its blocked writer behind or hanging this regression's own cleanup.
        drop(peer);
        teardown.join().unwrap();
        assert!(bounded, "fixture teardown waited for a nonreading peer");
    }

    #[tokio::test]
    async fn explicit_denial_is_a_pass_but_is_not_the_default() {
        let server = Server::start(response(403, b"denied"));
        let mut request = spec("GET", "/denied");
        request.expect_status = Some(403);
        let plan = prepare(&server.url, &actor(), &request, Path::new("."), true, false).unwrap();
        let http = client(500).unwrap();
        let outcome = execute(&http, &plan).await;
        assert!(outcome.passed);
        assert_eq!(outcome.status, Some(403));
        assert!(outcome.response_complete);
        request.expect_status = None;
        let plan = prepare(&server.url, &actor(), &request, Path::new("."), true, false).unwrap();
        assert_eq!(execute(&http, &plan).await.reason, "unexpected_status");
        assert_eq!(server.captured.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn an_in_memory_body_is_sent_without_reading_any_file() {
        let server = Server::start(response(201, b"ok"));
        let body = br#"{"name":"caf\u00e9"}"#.to_vec();
        let mut request = RequestSpec::literal(
            "POST",
            "/items",
            vec![("k".into(), "a b".into()), ("k".into(), "".into())],
        );
        request.content_type = Some("application/json".into());
        request.inline_body = Some(body.clone());
        request.expect_status = Some(201);
        // No plan directory exists, so nothing can be read from one.
        let missing = Path::new("/missing-rusta-plan-directory");
        let plan = prepare(&server.url, &actor(), &request, missing, true, true).unwrap();
        let outcome = execute(&client(500).unwrap(), &plan).await;
        assert!(outcome.passed, "{}", outcome.reason);
        {
            let captured = server.captured.lock().unwrap();
            assert_eq!(captured.len(), 1);
            assert_eq!(captured[0].path, "/prefix/items?k=a%20b&k=");
            assert_eq!(captured[0].headers["content-type"], "application/json");
            assert_eq!(captured[0].body, body);
        }
        request.inline_body = Some(vec![b'x'; MAX_BODY_BYTES + 1]);
        assert_eq!(
            prepare(&server.url, &actor(), &request, missing, true, true)
                .err()
                .unwrap(),
            "body_exceeds_65536_byte_limit"
        );
    }

    #[tokio::test]
    async fn failed_status_and_redirect_are_never_retried_or_followed() {
        for status in [302, 503] {
            let mut response = response(status, b"private response sentinel");
            response.headers = "Location: http://127.0.0.1:1/private-token\r\n";
            let server = Server::start(response);
            let plan = prepare(
                &server.url,
                &actor(),
                &spec("GET", "/items"),
                Path::new("."),
                true,
                false,
            )
            .unwrap();
            let outcome = execute(&client(500).unwrap(), &plan).await;
            assert_eq!(outcome.reason, "unexpected_status");
            assert_eq!(outcome.status, Some(status));
            assert!(outcome.response_complete);
            assert_eq!(server.captured.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn schemas_and_response_bounds_return_safe_outcomes() {
        for (body, reason) in [
            (b"{\"ok\":true}".to_vec(), "passed"),
            (
                b"{\"ok\":\"SECRET_SENTINEL\"}".to_vec(),
                "response_schema_mismatch",
            ),
            (b"SECRET_SENTINEL".to_vec(), "response_json_invalid"),
            (vec![b'x'; MAX_RESPONSE_BYTES + 1], "response_exceeds_limit"),
        ] {
            let server = Server::start(response(200, &body));
            let mut request = spec("GET", "/items");
            request.response_schema = Some(
                serde_json::json!({"type":"object","required":["ok"],"properties":{"ok":{"type":"boolean"}}}),
            );
            let plan =
                prepare(&server.url, &actor(), &request, Path::new("."), true, false).unwrap();
            let outcome = execute(&client(500).unwrap(), &plan).await;
            assert_eq!(outcome.reason, reason);
            assert!(!outcome.reason.contains("SECRET_SENTINEL"));
            assert_eq!(
                outcome.response_complete,
                reason != "response_exceeds_limit"
            );
        }
    }

    #[tokio::test]
    async fn chunked_response_limit_is_enforced_without_a_length_header() {
        let mut fixture = response(200, &vec![b'x'; MAX_RESPONSE_BYTES + 1]);
        fixture.chunked = true;
        let server = Server::start(fixture);
        let plan = prepare(
            &server.url,
            &actor(),
            &spec("GET", "/items"),
            Path::new("."),
            true,
            false,
        )
        .unwrap();
        let outcome = execute(&client(1000).unwrap(), &plan).await;
        assert_eq!(outcome.reason, "response_exceeds_limit");
        assert!(!outcome.response_complete);
        assert_eq!(server.captured.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn body_timeout_is_counted_once_and_head_needs_no_json() {
        let mut delayed = response(200, b"ok");
        delayed.delay_ms = 200;
        let server = Server::start(delayed);
        let plan = prepare(
            &server.url,
            &actor(),
            &spec("GET", "/items"),
            Path::new("."),
            true,
            false,
        )
        .unwrap();
        assert_eq!(execute(&client(50).unwrap(), &plan).await.reason, "timeout");
        assert_eq!(server.captured.lock().unwrap().len(), 1);
        // HEAD Content-Length describes a representation, not a response body.
        let server = Server::start(response(200, &vec![b'x'; MAX_RESPONSE_BYTES + 1]));
        let plan = prepare(
            &server.url,
            &actor(),
            &spec("HEAD", "/items"),
            Path::new("."),
            true,
            false,
        )
        .unwrap();
        assert!(execute(&client(500).unwrap(), &plan).await.passed);
    }

    // Pass environment values to a child process rather than mutating the
    // multithreaded Rust test process's environment (unsafe in edition 2024).
    #[test]
    fn actor_isolation_and_exact_replay_with_runtime_bindings() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "workload_http::tests::runtime_binding_child",
                "--nocapture",
            ])
            .env("RUSTA_HTTP_TEST_CHILD", "1")
            .env("RUSTA_HTTP_COOKIE_A", "session=synthetic-actor-a")
            .env("RUSTA_HTTP_COOKIE_B", "session=synthetic-actor-b")
            .env("RUSTA_HTTP_KEY", "synthetic-logical-write-1")
            .env("RUSTA_HTTP_BODY", "synthetic body bytes")
            .env("RUSTA_HTTP_LARGE_BODY", "x".repeat(MAX_BODY_BYTES + 1))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn runtime_binding_child() {
        if std::env::var_os("RUSTA_HTTP_TEST_CHILD").is_none() {
            return;
        }
        let mut fixture = response(200, b"ok");
        fixture.headers = "Set-Cookie: session=synthetic-server-update\r\n";
        let server = Server::start(fixture);
        let directory = TempDir::new();
        let bytes = b"immutable\0body\xffbytes";
        std::fs::write(directory.0.join("body.bin"), bytes).unwrap();
        let mut request = spec("POST", "/write");
        request.query = vec![
            pair("cursor", "frozen +%2F"),
            pair("tag", ""),
            pair("tag", "b"),
        ];
        request.body_file = Some("body.bin".into());
        request.content_type = Some("application/octet-stream".into());
        request.idempotency_key_env = Some("RUSTA_HTTP_KEY".into());
        let actor_a = Actor {
            headers_env: BTreeMap::from([("Cookie".into(), "RUSTA_HTTP_COOKIE_A".into())]),
            ..Actor::default()
        };
        let actor_b = Actor {
            headers_env: BTreeMap::from([("Cookie".into(), "RUSTA_HTTP_COOKIE_B".into())]),
            ..Actor::default()
        };
        let plan_a = prepare(&server.url, &actor_a, &request, &directory.0, true, true).unwrap();
        let plan_b = prepare(&server.url, &actor_b, &request, &directory.0, true, true).unwrap();
        request.query[0] = pair("cursor", "modified after preflight");
        std::fs::write(directory.0.join("body.bin"), b"modified after preflight").unwrap();
        let http = client(500).unwrap();
        assert!(execute(&http, &plan_a).await.passed);
        assert!(execute(&http, &plan_b).await.passed);
        assert!(execute(&http, &plan_a).await.passed);
        {
            let captured = server.captured.lock().unwrap();
            assert_eq!(captured.len(), 3);
            assert_eq!(captured[0].headers["cookie"], "session=synthetic-actor-a");
            assert_eq!(captured[1].headers["cookie"], "session=synthetic-actor-b");
            assert_eq!(captured[2].headers["cookie"], "session=synthetic-actor-a");
            for captured in captured.iter() {
                assert_eq!(
                    captured.path,
                    "/prefix/write?cursor=frozen%20%2B%252F&tag=&tag=b"
                );
                assert_eq!(captured.body, bytes);
                assert_eq!(
                    captured.headers["idempotency-key"],
                    "synthetic-logical-write-1"
                );
            }
        }
        request.body_file = None;
        request.body_env = Some("RUSTA_HTTP_BODY".into());
        let plan = prepare(&server.url, &actor_a, &request, &directory.0, true, true).unwrap();
        assert!(execute(&http, &plan).await.passed);
        assert_eq!(
            server.captured.lock().unwrap()[3].body,
            b"synthetic body bytes"
        );
        request.body_env = Some("RUSTA_HTTP_LARGE_BODY".into());
        assert_eq!(
            prepare(&server.url, &actor_a, &request, &directory.0, true, true)
                .err()
                .unwrap(),
            "body_exceeds_65536_byte_limit: request.body_env"
        );
    }
}
