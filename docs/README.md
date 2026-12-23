# Choose an API check

The commands below use the installed `rusta-pitest` on your `PATH`. From an
extracted release, open the folder containing the executable and use
`./rusta-pitest`. In a source checkout, use `cargo run --locked --` in place
of the executable. Paths beginning with `examples/` are relative to the
extracted folder or the repository root. With the [Docker image](docker.md), use
`docker run --rm rusta-pitest` in place of the executable; that page explains
how to reach a service on `127.0.0.1` and how to mount your files.

| What do you want to check? | Start here | When are requests sent? |
| --- | --- | --- |
| Does one endpoint return the expected status? | With your service running, substitute its URL in `rusta-pitest get http://127.0.0.1:8000/ --expect-status 200`. See [direct GET and POST examples](../README.md#direct-commands). | `get` and `post` send immediately. The default is one request. |
| What is wrong with my setup? | Give [`doctor`](../README.md#find-what-is-wrong-with-your-setup) the URL, the header and cookie options and the `--output` of your command. | One GET, and only if you give it a URL. It saves no report. |
| Which operations in my OpenAPI contract can I test? | [Generate and preview a suite](../README.md#openapi-contract-suites) from the bundled [widgets contract](../examples/widgets.openapi.yaml). | Both steps work offline with a local contract. A contract URL fetches that document. To call the API, use `suite run --execute` with a base URL and selected GET or HEAD operations. |
| Does my API meet thresholds under a mix of requests? | Preview the [example plan](../examples/workload.json) with `rusta-pitest workload run examples/workload.json`, then [run the same plan on localhost](workloads.md#try-a-synthetic-local-workload). | Preview reads the plan locally. Execution requires `--execute`, a base URL and selected operations. Writes also require `--allow-writes`. |
| What sustained rates and burst sizes can one read handle? | Save the [example capacity plan](workloads.md#capacity-sweeps) as `capacity.json`, then preview it with `rusta-pitest workload capacity capacity.json`. | Preview sends no traffic. Execution runs warmup, rate and burst trials against the selected GET or HEAD operation. |
| Which checks are available for Roots or SleepAPI? | List [Roots targets](roots-catalogue.md#available-presets) with `rusta-pitest catalogue`, or preview the [SleepAPI profile](sleepapi-profile.md#four-comparable-endpoints) with `rusta-pitest profile sleepapi --dry-run`. | Both commands are local. `target` sends GET requests. Running the SleepAPI profile without `--dry-run` sends POST requests to four endpoints. |

## Read the result

- **Preview.** In suite and authored workload JSON, `passed: null` means the
  runner prepared a plan. The preview can exit successfully before any endpoint
  has been checked.
- **Executed check.** Add `--output check.json` to a direct GET to save its verdict
  in a new file. If you expect 200 and receive a complete 404 response, the CLI
  exits with code 1. In the report, `passed` is false and
  `runs[0].report.metrics.unexpected_status` is 1 for that single request.
  [Direct request and profile report fields](json-reports.md#per-run-report-fields)
- **Coverage and load.** For a [suite](openapi-suites.md#reports-and-editable-suites),
  check which operations ran. For an [authored workload](workloads.md#reports-and-thresholds),
  read the failed and unsent counts alongside the threshold results. For a
  [capacity sweep](workloads.md#capacity-sweeps), look at the tested rates,
  burst sizes and the outcome of each trial.

## Ask a coding agent to preview a workload

Open the extracted binary archive in your agent and give it this task.

> Run `./rusta-pitest workload run examples/workload.json` in this folder.
> Tell me how many requests are planned, how many setup steps run first,
> and whether any endpoint has been checked. Stop after the preview.
