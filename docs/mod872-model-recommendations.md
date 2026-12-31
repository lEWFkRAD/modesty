# MOD-872 — Model-per-hardware recommendation dataset

The installer's model presentation is driven by **data, not app code**.
Changing a recommendation is a reviewed edit to one repo file — no app
release is required for a shipped build to pick it up.

## The dataset

| File | Purpose |
|---|---|
| `data/model-recommendations.v2.json` | The versioned dataset. Human-editable, reviewable in a normal PR. |
| `data/model-recommendations.schema.v2.json` | JSON Schema for the dataset (schema_version 2). |

Each entry maps a hardware class (GPU pattern / VRAM tier / Mac silicon
tier) to recommended models, with size, minimum VRAM/RAM,
and a plain-language note per pack. The same file is compiled into the
binary (`include_str!` in `crates/modesty-core/src/recommendations.rs`) as
the offline baseline, so a fresh install always has recommendations even
before any network contact.

`min_unified_gib` is optional. It sets the minimum memory on machines where
the CPU and GPU share one pool, such as Apple Silicon Macs, and replaces the
`min_vram_gib` check there.

When no pack fits, `evaluate_hardware_recommendations` returns
`no_fit_message`. It states what the smallest pack in the dataset needs and
points to another OpenAI-compatible server or Modesty Pro. The setup wizard
and `modesty setup` show it. The numbers come from the dataset, so they
follow a data change.

## Engines

`engine` says which program runs a pack.

- `llama_cpp`: what setup installs. Such a pack names its own Hugging Face repo
  (`hf_repo`), the full commit (`hf_revision`), and the size and SHA-256 of
  every file. `vision` is the second file that lets the model look at pictures.
  `llama` holds the context size, the number of chats at once and the cache
  type. These are checked values with limits. The list comes from the network,
  so it cannot hold a command line or name a program.
- `barbatos`: the default when `engine` is missing. The shipped list has no such
  pack now. The code still installs them, and
  `crates/modesty-core/testdata/barbatos-recommendations.json` keeps the last
  Barbatos list for the tests.

The llama.cpp server itself is one official release build. Its archives are
pinned by name, size and SHA-256 in `crates/modesty-core/src/llama_engine.rs`,
so a new llama.cpp version needs a new Modesty release. RTX 50 cards and DGX
Spark get the CUDA 13 build, older NVIDIA cards CUDA 12, Macs Metal. Setup
checks the NVIDIA driver before the download.

Setup writes `managed_engine` to `first_run_state.json`. While Modesty runs, it
starts that model whenever it is not running, unless Modesty was connected to
another server. A computer without `managed_engine` is left alone. The model
runs under `modesty engine-guard`, which stops it when Modesty goes away, also
when Modesty is killed. Its output is in `<data_dir>/logs/engine.log`.

The server listens on `127.0.0.1` only. Any web page open in a browser on the
same computer could still call it, so it runs with a random key and refuses
other origins. The key is in the vault as `secret://local_model/api_key`,
`config.toml` only names it, and the server gets it through its environment.
Without the key it answers nothing but `/health`.

A message sent while the model is loading waits for it instead of failing.

Schema version 1 only knew Barbatos packs and lived in
`model-recommendations.v1.json`. Builds from that time refuse version 2 and keep
the list they were built with.

## Refresh mechanism

- **Weekly, Wi-Fi only.** `maybe_refresh_recommendations` runs at most
  once per `WEEKLY_REFRESH_SECS` (604_800 s) unless forced
  (`?refresh=1` on `GET /api/setup/recommendations`, or the CLI
  `--refresh`). Metered connections skip the fetch entirely.
- **Plain HTTPS GET, no account, no subscription.** Default source is
  `DEFAULT_RECOMMENDATIONS_URL` in `crates/modesty-core/src/config.rs`
  (raw GitHub copy of this repo's `main`), overridable via config or
  `MODESTY_RECOMMENDATIONS_URL`. Conditional requests use the stored
  ETag (`If-None-Match`); a 304 keeps the cached copy.
- **Atomic, validated updates.** A fetched dataset must parse and pass
  `validate_dataset` (unique pack ids, safe filenames/subpaths, sane
  versions) before it replaces the cache. Writes go through temp-file +
  rename, so a crash mid-fetch never leaves a half-written cache.
- **Never older.** A fetched dataset whose `dataset_version` is older than
  the one in use is ignored, so a public copy that lags behind the app
  cannot bring back a retired pack.
- **Offline-first.** With no network, `MODESTY_OFFLINE=1`, or an
  unreachable host, the last fetched copy (or the bundled baseline) is
  used with no error surfaced. The app works fully offline.

Cached state lives in the data dir as `model-recommendations.json` plus
`model-recommendations-meta.json` (last-checked timestamp, ETag,
dataset version, source URL).

## Updating a recommendation (data change only)

1. Edit `data/model-recommendations.v2.json` (pack note, tier mapping,
   sizes, …).
2. Bump `dataset_version` (dotted numeric, e.g. `2026.12.21.1` →
   `2026.12.28.1`) and update `updated_at`. The version gate in
   `load_recommendations` prefers a cached copy whose version is not
   older than the bundled one, so a newer fetched dataset wins over an
   older bundled baseline.
   Keep at least one pack in every tier's `recommended_pack_ids`: apps
   already installed reject the whole dataset if a tier is empty. To retire
   a tier's only pack, remove the tier or list the smallest pack that
   remains. A pack that does not fit is never recommended.
3. Open a PR; CI validates the dataset and the refresh/offline tests.
4. Merge to `main`. Shipped builds pick the change up on their next
   weekly (or forced) refresh — no app update.

## Acceptance proof

Covered by unit tests in `crates/modesty-core/src/recommendations.rs`:

- `weekly_wifi_refresh_updates_without_rebuild` — a changed
  `dataset_version` + `plain_note` served from a mock server replaces the
  bundled copy without a rebuild; metered connections skip.
- `offline_launch_uses_last_fetched_copy_without_errors` — with
  `MODESTY_OFFLINE=1` or an unreachable host, the last fetched copy is
  used cleanly.
- `older_published_dataset_does_not_replace_a_newer_bundled_one`: an older
  dataset served from a mock server is ignored.
- `small_machines_get_a_message_instead_of_a_pack`: machines below every
  pack's minimum get `no_fit_message` and no compatible pack.
- `llama_packs_need_pinned_files_and_plain_settings`: a llama.cpp pack without
  pinned files or with unusual values is refused.
- `corrupted_cache_ignores_stale_etag_and_refetches` — a corrupt cache
  does not poison the ETag check.

Gateway-level coverage (refresh → cache → recommendations endpoint) is
in `crates/modesty-gateways/tests/mod870_e2e.rs`.

Run: `cargo test -p modesty-core --lib recommendations`
