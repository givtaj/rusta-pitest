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
from the site itself and nothing else, so keep styles in `dist/style.css` and
scripts in `dist/viewer.js`. Inline `style` attributes and inline scripts are
blocked.

## Deploy

Merging to `main` does not deploy. A maintainer runs the
[Website workflow](../.github/workflows/website.yml) by hand. It always does a
Wrangler dry run, and uploads only when the `deploy` box is ticked. The upload
needs two repository secrets, `CLOUDFLARE_API_TOKEN` (a token that can edit
Workers scripts) and `CLOUDFLARE_ACCOUNT_ID`.

## When a release ships

Update the release tag in the hero, the install blocks, the documentation
links and the footer of `dist/index.html`. Deploy only after the release's
archives and its container image are published, since the page links to both.
The three files under `dist/reports/` were recorded with alpha.12; replace them
and the note beside the report viewer when you record new ones.
