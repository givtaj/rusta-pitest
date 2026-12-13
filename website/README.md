# Website

The static site served at <https://rusta-pitest.givtaj.workers.dev/>. It has no
build step: Cloudflare Workers Static Assets serves the files in `dist/` as
they are, using `wrangler.jsonc`.

## Preview locally

```sh
python3 website/preview.py
```

Open <http://127.0.0.1:43879/>. The server listens on loopback only.

The page's Content-Security-Policy allows scripts, styles, fonts and images
from the site itself. Keep styles and scripts in local files. Inline scripts,
inline styles and network connections are blocked. The report inspector uses
the recorded outcomes in `dist/viewer.js` and ordinary links to the original
JSON files. Selecting a result never fetches a report.

## Check the website

Run the deterministic simulation tests from the repository root with Node.js.

```sh
node --test website/tests/model.test.js
```

The five-second example in `dist/model.js` is synthetic. Requests start
on time, take 10 ms after any hold and always succeed. With the optional
freeze from 2 to 3 seconds, one waiting worker starts 400 requests and
records one delayed response. A fixed schedule of 100 requests per second
starts 500 requests and records 100 delays. The 128 available slots suffice.
The model uses nearest-rank p99. Keep the static comparison in
`dist/index.html` in sync with those assumptions.

`dist/flow.js` projects the scene onto a 2D canvas without WebGL. Moving
highlights sample the starts with stretched travel time. The points on the
service count all held requests. `dist/viewer.js` controls playback and the
latency chart. Each play runs at least one full loop, then stops on the stall
at 2.75 s so an idle page stops redrawing. With reduced motion the scene
starts paused on that frame.
Inspect the same instant in both modes by dragging the playhead or using
the arrow keys. The recorded client pause below the table is a separate
alpha.12 run.

The install section shows the full output of `rusta-pitest demo`, and
`dist/viewer.js` holds the same run with `--expect-status 204`. Record both
again when the demo's output changes. The report viewer quotes fields from the
JSON files in `dist/reports/`, and its CLI command must run as pasted against
the loopback fixture in `docs/workloads.md`.

Check mobile and desktop navigation, both stall settings, playback, keyboard
focus, and the static summary with scripts disabled. Toggle the expected
status and copy each install command. Open and download all three report
files, then compare their verdicts with the inspector. Check the console
for policy violations and verify that the simulation makes no network calls.

## Deploy

Merging to `main` does not deploy. A maintainer runs the
[Website workflow](../.github/workflows/website.yml) by hand. It always does a
Wrangler dry run, and uploads only when the `deploy` box is ticked. The upload
needs two repository secrets, `CLOUDFLARE_API_TOKEN` (a token that can edit
Workers scripts) and `CLOUDFLARE_ACCOUNT_ID`.

## When a release ships

Update the release tag in the header, the install blocks, the documentation
links and the footer of `dist/index.html`. Deploy only after the release's
archives and its container image are published, since the page links to both.
The three files under `dist/reports/` were recorded with alpha.12; replace them
and update the provenance note, commands and inspector values when you record new ones.
