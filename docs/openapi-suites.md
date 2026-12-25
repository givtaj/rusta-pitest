# OpenAPI suites

Introduced in `v0.1.0-alpha.3`, this experimental feature generates reviewable
contract suites and executes selected GET/HEAD cases. The existing SleepAPI
profiles and benchmark report schema v1 remain supported.

Cookie security bindings described below require alpha.6 or later. Earlier
releases support bearer/header API keys only.

## Generate and review

```sh
cargo run -- openapi generate examples/widgets.openapi.yaml --out /tmp/widgets.suite.json
cargo run -- suite run /tmp/widgets.suite.json
```

`openapi generate` accepts a local filesystem path or an HTTP(S) URL to raw
OpenAPI JSON/YAML. For example:

```sh
cargo run -- openapi generate https://docs.example.test/openapi.json --out /tmp/api.suite.json
```

Supply the raw contract, rather than a Swagger UI HTML page. Only the supplied
document is downloaded; generation does not call its operations, retrieve
references or external examples, acquire tokens, or execute contract content.
Contract downloads use a five-second full-body timeout with redirects, retries,
and environment proxies disabled. URL user information and fragments are
rejected. For a private contract, download it separately and supply its local
path. Source URLs, including query values, are not stored in source metadata.

The generated JSON has `suite_version: 1`, a frozen `contract`, the original
source byte hash and OpenAPI version in `source`, and a deterministic `cases`
array. Every recognized operation remains present, including blocked writes.
The suite includes imported documentation and examples in its frozen contract;
review that content before sharing the file. Runtime credentials never enter
the generated suite. Generation does not copy credential examples into requests.

The importer supports OpenAPI 3.1 and 3.2 with any patch number. In alpha.14 and
earlier it reads only 3.1. Other versions receive an explicit error; see
[New parts of OpenAPI 3.2](#new-parts-of-openapi-32) and
[OpenAPI 3.0](#openapi-30). These are supported-subset structural and semantic
checks, not a claim to implement every OpenAPI validation rule. JSON/YAML
duplicate keys, multiple documents, non-JSON-compatible YAML, and excessive
nesting are rejected.
Alpha.3 limits contracts to 1 MiB and generated/input suites to 4 MiB.
From alpha.4, explicit byte-limit options are available:

| Command option | Default | Accepted range |
| --- | --- | --- |
| `openapi generate --max-input-bytes` | 1048576 (1 MiB) | 1–67108864 bytes |
| `openapi generate --max-suite-bytes` | 4194304 (4 MiB) | 1–67108864 bytes |
| `suite run --max-input-bytes` | 4194304 (4 MiB) | 1–67108864 bytes |

The input budget also caps the cumulative decoded UTF-8 bytes in string values
and object keys. Each occurrence of a YAML alias counts toward this budget before
the parser copies its text. Small aliases remain supported; documents whose
decoded strings and keys exceed the configured budget are rejected before a
suite is published. This budget does not describe total process memory.

These are byte budgets, not disabled validation. Structural limits are unchanged:
256 operations, 128 parameters per list, bounded nodes/nesting, local references,
and the supported serializer/schema subset still apply. A larger generated suite
may also need a matching explicit input limit when previewing or executing it:

```sh
cargo run --locked -- openapi generate examples/widgets.openapi.yaml \
  --max-input-bytes 8388608 --max-suite-bytes 16777216 \
  --out /tmp/widgets-large-budget.suite.json
cargo run --locked -- suite run /tmp/widgets-large-budget.suite.json \
  --max-input-bytes 16777216
```

### New parts of OpenAPI 3.2

| Part of a 3.2 contract | What happens |
| --- | --- |
| `query` and `additionalOperations` | Every operation is listed and blocked, like all methods but GET and HEAD. The keys of `additionalOperations` keep their capitalization. The contract is refused if a key is not a valid HTTP method or repeats a method that has its own field, such as `POST`. |
| Response without a `description` | Accepted. A 3.1 contract still needs one. |
| `$ref` to a media type, usually in `components.mediaTypes` | Followed inside the contract, in responses and request bodies. An unresolved or external one blocks the operation. |
| `itemSchema` in a response | Blocks the operation. |
| Streams such as `text/event-stream` and `application/jsonl` | Block the operation, as in 3.1. |
| `prefixEncoding` and `itemEncoding` | Belong to multipart media types, which block the operation, as in 3.1. |
| Parameters with `in: querystring` or `style: cookie` | Block the operation. |
| `allowReserved: true` on any parameter | Blocks the operation, as in 3.1. |
| Security scheme named by a URI | Blocks the operation. |
| OAuth device flow and `oauth2MetadataUrl` | Block the operation, like all OAuth, unless the contract allows a supported scheme instead. |
| References through `$self` | Count as external, like any reference out of the document. |
| The 3.2 schema dialect | Accepted. It differs from the 3.1 dialect only in annotations. |
| New names and notes on tags, servers, responses, examples and XML; `deprecated` on a security scheme; a discriminator with `defaultMapping` or without `propertyName` | Kept in the suite's copy of the contract. They change no check. |

In a 3.2 contract, a response and its media types may have only the fields that
OpenAPI defines for them. Any other field blocks the operation. It usually means
that a `$ref` leads to a schema or that `schema:` is missing, and the answer
would go unchecked.

### OpenAPI 3.0

A 3.0 contract is refused. A new version number alone is not enough: 3.1 has no
`nullable`, so a `null` that the contract allows would count as a failure.

Let your tool write 3.1 or 3.2 if it has a setting for it, for example
`OAS_VERSION` in drf-spectacular. Otherwise convert the file with the OpenAPI
Initiative's guide, <https://learn.openapis.org/upgrading/v3.0-to-v3.1.html>.
A Swagger 2.0 file has to become 3.0 first.

## Bind an environment and execute

Preview is the default. It makes no operation requests and does not read secret
environment variable values. It shows per-case reasons such as missing target,
fixture, authentication binding, or unsupported semantics. Preview success means
the plan was produced; its report has `passed: null`, not an execution pass.

To execute the example, first prepare a synthetic local API with a known widget
and a test token in `TEST_API_TOKEN`. Then explicitly select its GET operation:

```sh
cargo run -- suite run /tmp/widgets.suite.json \
  --base-url http://127.0.0.1:8080/api/v1 \
  --operation getWidget \
  --fixture getWidget.path.id=w_001 \
  --auth-env bearer=TEST_API_TOKEN \
  --execute --output /tmp/widgets.report.json
```

This sends one GET to `/api/v1/widgets/w_001`. The POST remains unexecuted.
Contract `servers` do not silently choose a target. A configured base path is
preserved; credentials, queries and fragments are not permitted in the target
base URL. Fixture values are encoded as parameter data. Dot-segment paths and
unsupported path spellings are refused.

Repeat `--operation`, `--fixture`, and `--auth-env` for multiple selections or
bindings. Bindings use `NAME=VALUE`, and authentication values name environment
variables. Required path parameters always need fixture slots named
`OPERATION_ID.path.PARAMETER_NAME`; a schema-valid example is not proof that a
resource exists. Fixture strings are validated first as strings, then as JSON
primitives/arrays when the schema requires them. Other required parameters use
bounded, schema-validated synthetic candidates; optional parameters are omitted
unless a reviewed suite supplies a candidate or fixture binding. Each
`--fixture` name must match a parameter's `fixture` slot somewhere in the
reviewed suite. Preview and execution reject unknown names before any requests.
A binding for an unselected case may be left in place.

The supported authentication schemes are HTTP bearer and API keys in headers
or cookies. Security alternatives (OR) and combined requirements (AND) are
preserved. The runner uses the first complete, supported, valid alternative in
contract order; every scheme in that alternative must be bound. Unsupported
schemes do not silently become anonymous requests. Only the chosen alternative
contributes credentials to its selected operation. Public and unselected
operations do not acquire credentials from unrelated bindings.

OAuth acquisition, login, session renewal, and certificate setup remain outside
this feature. Contract-fetch credentials are never forwarded. The separate
[workload runner](workloads.md) supports static actor cookie/header bindings;
those bindings do not configure generated suites.

### Private cookie bindings

For a contract declaring a cookie security scheme:

```yaml
components:
  securitySchemes:
    session:
      type: apiKey
      in: cookie
      name: session_id
security:
  - session: []
```

Obtain an authorized cookie value separately and place it in a private
environment variable, then name that variable with the existing `--auth-env`
option:

```sh
cargo run -- suite run /tmp/api.suite.json \
  --base-url http://127.0.0.1:8080 \
  --operation getProfile \
  --auth-env session=TEST_SESSION_VALUE \
  --execute --output /tmp/profile.report.json
```

`TEST_SESSION_VALUE` contains only the cookie value, not `session_id=value`, a
`Cookie` header, or `Set-Cookie` attributes. When `TEST_SESSION_VALUE` is not
set, `TEST_SESSION_VALUE_FILE` may name a file holding the value instead, as
Docker secrets provide; trailing line breaks are removed. The cookie name comes from the
reviewed contract. Do not put a credential value on the command line or in the
suite. Cookie environment-variable names must match
`[A-Za-z_][A-Za-z0-9_]*` and be at most 256 ASCII characters. Cookie values are
read only during execution preflight; preview validates
the binding and declared name without reading the variable. A ready preview
does not prove that a variable exists or contains a usable session.

Cookie serialization follows the unquoted
[RFC 6265 cookie grammar](https://www.rfc-editor.org/rfc/rfc6265.html#section-4.1.1):

- Names must be nonempty ASCII HTTP tokens: letters, digits, and
  `` ! # $ % & ' * + - . ^ _ ` | ~ ``.
- Values must be nonempty, unquoted ASCII cookie values. Spaces, control bytes,
  double quotes, commas, semicolons, backslashes, and non-ASCII characters are
  rejected. Characters such as `=`, `%`, `+`, and `/` are preserved verbatim.
- The runner does not trim, quote, percent-encode, or decode either field.
  Multiple cookies in one AND requirement form one `Cookie` header, ordered
  case-sensitively by cookie name and joined with `; `.
- Two schemes using the same cookie name conflict even if their values match.
  A cookie scheme combined with a header API key named `Cookie` also conflicts.
  Ordinary cookie parameters and ordinary `Cookie` header parameters remain
  unsupported.

Missing, empty, malformed, or conflicting credentials that leave a selected
operation without a valid security alternative block the entire run before
operation traffic. No cookie jar is maintained: response `Set-Cookie` headers
do not replace credentials or authenticate later operations. Authentication
values and environment-variable binding names remain absent from reports and
diagnostics.

Existing suite/report formats remain version 1, and previously supported
bearer/header API-key suites remain compatible. Regenerate older suites with
stored unsupported-authentication blockers: their diagnostic text has changed,
and validation compares stored blockers with the current importer. Editing those
blockers by hand is not a migration mechanism.

Execution checks every selected case before the first request. A missing
fixture/credential, invalid header, unsupported schema, or blocked operation
stops the entire selected run before traffic. An execution error advises using
preview for per-case details.

Each selected operation runs once, sequentially. Defaults are one request start
per second, a five-second full-response timeout, and at most 100 selected
requests. Use `--rate-per-second`, `--timeout-ms`, and `--max-requests` to change
those bounds. There is no concurrent or repeated load mode for suites. Redirects,
retries, and environment proxies are disabled; TLS verification remains enabled.
GET/HEAD still require an explicitly reviewed target and operation selection.

## Assertions and coverage

The initial request serializers support scalar path/header parameters with
`simple`, and scalar or scalar-array query parameters with `form` and either
`explode` value. Cookie parameters, object parameters, other styles,
`allowReserved: true`, and GET/HEAD bodies block the affected case. JSON request
body candidates for writes are review material only; writes cannot execute.

Response checks include:

- An explicitly documented 2xx status or `2XX` range. Documented 4xx/5xx responses
  still fail positive cases, and `default` cannot turn an unexpected success
  status into a documented positive result.
- Exact status before status-range before `default` when selecting response
  definitions for diagnostics.
- Supported JSON media types, JSON syntax, and the declared body schema. A
  missing schema is reported as `not_documented`; it gives no body-shape claim.
- Supported scalar response headers, including presence when required. String
  values are checked literally, including any quotation marks. Optional absent
  headers do not fail. Content-Type comes from the response content map.
- HEAD and bodyless statuses have no body-schema assertion. A 202 response
  checks only the immediate response, not eventual completion.

A missing or revoked session returning 401, or a wrong-user session returning
403, therefore fails a generated positive test even when that response is
documented. To assert an intentional denial as a passing result, use a separately
authored [workload expected-denial case](workloads.md); generated suites do not
infer denial scenarios.

JSON Schema Draft 2020-12 constraints and OpenAPI annotations are preserved,
including `$ref` siblings and productive recursive schemas. Only same-document
JSON Pointer references are supported; external references are never retrieved.
Custom dialects, `$id`, anchors, dynamic references, and non-descending reference
cycles block the case. Schema regular expressions use a bounded, linear-time
engine; unsupported expressions block schema compilation. `format`, `readOnly`,
`writeOnly`, and content annotations are not additional validation assertions.
Before compilation, a schema is also checked against a 10,000-visit expanded
reference budget and a depth limit of 64. Repeated references count on every
path; productive recursive back-edges stop expansion while their sibling
constraints are still checked. Over-budget schemas block the case. This is a
schema admission limit, not a wall-clock or total-memory limit on validation;
keyword costs and response size still affect validation work.
Fixture synthesis is deliberately narrower than response validation and may
leave a case blocked when it cannot construct a valid candidate.

Business meaning, real resource IDs, operation dependencies, eventual state,
setup and cleanup cannot be inferred reliably. No cleanup or arbitrary hooks
execute. Writes in generated suites, external references, an OpenAPI 3.0 adapter,
and broader property-based testing remain separate follow-on work. The separate
authored workload runner supports explicit write and expected-denial plans;
generated suites do not acquire those permissions automatically.

## Reports and editable suites

`--output` creates a separate report with `schema_version: 1` and `kind: suite`;
existing benchmark reports are unchanged. Reports record build identity, suite
and contract digests, execution settings, per-case outcomes/check coverage, and
total/selected/passed/failed/blocked/skipped counts. Unselected operations remain
visible. A successful selected run does not claim complete contract coverage.

Reports omit target URLs, fixture values, auth bindings and values, response
payloads, and third-party error details. Failures use reason codes rather than
echoing data. Operation identifiers come from the contract and remain visible.
The source byte hash describes ingestion provenance; the suite digest describes
the actual reviewed file. The contract digest describes the bundled contract.

Suites can be reviewed and candidate values or fixture slots edited. Before
running, the runner rebuilds operation assertions from the frozen contract and
rejects deleted operations, changed security/schema expectations, or removed
blockers. Use `--operation` to choose execution. Regenerate to change a contract.
The suite is local input, not a signed artifact or a trust boundary against its
author; review it before supplying credentials.

Both suite and report publication use exclusive creation. Existing destinations
are never overwritten, including a file created while a run is in progress.
An unusable report destination is rejected before requests begin. Exit status
is zero for successful generation/preview and successful selected execution;
invalid input, preflight failure, assertion failure, or output failure is nonzero.
