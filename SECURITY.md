# Security

## Report a vulnerability privately

Use [GitHub private vulnerability reporting](https://github.com/givtaj/rusta-pitest/security/advisories/new)
for a suspected vulnerability. Do not put credentials, private response data, or
an unpatched exploit in a public issue. Include the affected version, operating
system, a minimal reproduction with synthetic data, the observed impact, and any
suggested mitigation. Avoid attaching raw benchmark reports before reviewing
URLs and other fields for sensitive data.

Ordinary bugs and usability questions belong in
[GitHub issues](https://github.com/givtaj/rusta-pitest/issues).

## Supported versions

Security fixes are made for the latest published alpha. Earlier alpha versions
may require upgrading rather than receiving a separate patch. Alpha APIs can
change, and there is no guaranteed response time or long-term support window.

## Operational scope

Run workloads only against services you own or are authorized to test. Start
with low concurrency and a small request count; repeated POSTs can mutate the
target's data. This runner does not isolate or reset the target service.

Saved request metadata omits URL credentials, query strings, fragments, and
request bodies, but URL paths remain visible. Review reports before sharing.
Terminal output and CI logs can show the path too, with any secret inside it:
`--rate` runs, the wizard and, from alpha.14, a single request print it.
Command-line arguments and terminal output can also expose values to your local
environment. From alpha.13, `get` and `post` send custom headers and cookies. A
value given with `--header` or `--cookie` stays in your shell history, so read a
secret from an environment variable or a file with `--header-env`,
`--cookie-env`, `--header-file` or `--cookie-file`. After `--header-env` and
`--cookie-env`, write the variable's name, as in `X-Api-Key=API_KEY`, never its
value or `$API_KEY`. The summary and the report of these commands list header
names only, never header or cookie values. From alpha.14, an error about a
mistyped command shows at most the name of an option or a number out of range,
never the rest of what was typed. OpenAPI suites support runtime bearer/header
API-key authentication.
From alpha.6, cookie security schemes also bind declared cookie values
through environment-variable names. It constructs one validated `Cookie`
header for each selected operation's chosen security alternative; no cookie jar,
login, or renewal is provided. Preview never reads those values, and suite
reports/diagnostics omit runtime authentication values and binding names.
Review the frozen contract before binding credentials to its operations.

If you used alpha.13 or older: an error about a mistyped command could repeat
what was typed. If that was a secret, for example a key written after
`--header-env` in place of the variable's name, it may still be in the terminal
or CI log of that run. Delete that log, and replace the secret if others could
read it.

The authored workload runner, introduced in alpha.4, binds complete header
values, including cookies and CSRF headers, through environment-variable names.
Actor credentials and bodies are immutable execution snapshots; the runner does
not update cookies, acquire credentials, or renew authentication automatically.
Workload reports omit target URLs/paths, binding names/values, headers, bodies,
and third-party error details, while keeping authored IDs and timing/outcome
evidence. Use non-sensitive IDs and review the plan and report before sharing.
These workload-report rules do not remove the direct-command argument/terminal
exposure described above. Environment access and target-service behavior remain
part of the caller's environment. See [workloads](docs/workloads.md).

The structured-query field introduced in alpha.6 stores literal names and values
in the workload plan; it does not resolve environment variables or response data.
Treat plans containing private query data as private files and review them before
sharing or committing. Query names and values are omitted from runner previews,
reports, evidence, and diagnostics, but a target or intermediary may log the
complete request URL. Do not use query parameters to transport credentials.
The runner does not control external logs, follow pagination, or redact private
data deliberately placed in visible actor/request/group/phase IDs.

The release process audits locked dependencies and verifies artifact checksums.
A passing advisory scan reflects the database checked at that time; report newly
disclosed or otherwise undetected issues through the private channel above.
