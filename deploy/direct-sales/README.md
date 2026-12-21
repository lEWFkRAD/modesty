# Modesty Direct Sales Channel (`onyxisystems.com`)

Implements the MOD-870 Comment 2 direct-download storefront for Modesty Desktop ($15 one-time via Stripe, signed installer + published SHA-256) on top of the existing `onyxisystems` Cloudflare Worker + Static Assets deployment.

## Layout
- `site/modesty/download/index.html`: Product & direct purchase/download page matching `onyxisystems.com`'s light editorial theme and Jeff's copy rules (drop into the site's static output at `/modesty/download/index.html` and link from `/modesty/index.html`).
- `worker/src/index.mjs`: Zero-dependency Cloudflare Worker handling `/api/modesty/{release,checkout,webhook,order,download}` and falling through everything else to `env.ASSETS`.
- `worker/wrangler.toml`: Worker + `ASSETS` + `RELEASES` R2 bucket binding config.
- `tests/worker.test.mjs`: Automated Node.js test suite (`node --test tests/worker.test.mjs`).

## Go-Live Steps (when Jeff approves deploy)
1. Create the R2 bucket `onyxisystems-modesty-releases` in Cloudflare.
2. Upload the signed installer (`releases/windows-x64/Modesty-1.0.0.0.msix`) and `releases/manifest.json` (with the real byte size and SHA-256 digest) to that bucket.
3. Configure secrets on the `onyxisystems` worker:
   - `wrangler secret put STRIPE_SECRET_KEY`
   - `wrangler secret put STRIPE_WEBHOOK_SECRET`
   - `wrangler secret put DOWNLOAD_SIGNING_SECRET`
4. Copy `site/modesty/download/index.html` into the active static build directory (`preview-modesty-barbatos-20261210/out/modesty/download/index.html`), point `wrangler.toml` `[assets] directory` at it, and deploy after Jeff's sign-off.
