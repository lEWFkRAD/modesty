# MOD-814 — Post-install verification checklist (Microsoft Store)

Status: **checklist ready; no Store release recorded yet.** This issue is
gated by MOD-812 (Partner Center identity + pack CDN URL / pinned SHA)
and MOD-813 (`.msixupload` submission). Until those land, the "released
MOD/version" below stays `PENDING` — do not backfill it from a local build.

## Released version (fill in on completion)

| Field | Value |
|---|---|
| Released MOD | PENDING — fill in after MOD-813 certifies (e.g. `MOD-813`) |
| Store version | PENDING — 4-part MSIX version, e.g. `1.0.0.0` (must match the git tag, `v1.0.0` → `1.0.0.0`) |
| Package identity | PENDING — `__IDENTITY_NAME__` substituted by `build-msix.ps1` (see MOD-812) |
| Verified by / date | PENDING |

## Prerequisites

- [ ] MOD-812 decided: real Partner Center identity/publisher and pack CDN URL with pinned SHA.
- [ ] MOD-813 submitted the `.msixupload` and the Store listing is certified (not just uploaded).
- [ ] MOD-806 install/uninstall/reinstall test passed on a fresh profile (PR #139 merged or its checks re-run).
- [ ] Test machine is a **cold install**: Modesty not previously installed, `%LOCALAPPDATA%` / program data for Modesty cleared, no dev checkout running.
- [ ] Windows 11 (or Windows 10 ≥ 19041, per `AppxManifest.xml` `MinVersion`) with WebView2 Evergreen runtime present.

## 1. Cold install from the Store

- [ ] Install via the Microsoft Store listing (not `Add-AppxPackage` of a local file).
- [ ] App appears in Start menu as **Modesty**; launch succeeds with no missing-file / WebView2 errors.
- [ ] Run the automated pre-flight on the staged package first (Windows PowerShell):

      ```powershell
      .\deploy\windows\store\verify-store-install.ps1 -MsixPath .\deploy\windows\store\build\Modesty-<version>.msix
      ```

      It must exit 0: manifest placeholders substituted, `x.y.z.0` version, both `modesty.exe` and
      `modesty-desktop.exe` present, no bundled model pack, and no invalid `Microsoft.Web.WebView2` `PackageDependency`.

## 2. Engine download & verify

The engine (llama.cpp) is downloaded on first run — it is **not** bundled in the `.msix`
(`build-msix.ps1` fails the build if a `.basalt`/`.gguf`/`.bin`/`.onnx` file leaks into staging).

- [ ] First launch triggers the model-pack download and shows progress (no silent hang).
- [ ] Download completes and the SHA-256 digest verifies against the pinned pack SHA from MOD-812; a deliberately corrupted/mismatched pack is rejected, not silently accepted.
- [ ] After verification, the engine starts and answers a first chat request (`Engine: verified at …` in CLI first-run flow where applicable).
- [ ] Restarting the app reuses the verified pack instead of re-downloading it.

## 3. Hillclimb runs idle

There is no dedicated `hillclimb` CLI command on `main`; "hillclimb" is the
idle RSI/background improvement loop. Verify it as follows:

- [ ] Leave the app idle for one full background cycle with no user input.
- [ ] No crash, no busy-loop / excessive CPU, gateway/health endpoints still respond.
- [ ] Background work (if enabled) produces entries in the audit/history store; disabling extensions/proactivity stops it cleanly.
- [ ] A normal chat turn still works after the idle period (no wedged state).

## 4. Regression pass

- [ ] Launch, chat, and quit cleanly; relaunch restores session state.
- [ ] Uninstall from Settings → Apps removes the package; reinstall from the Store restores a working first-run flow.
- [ ] No regressions vs. the last known-good local build: check the areas touched since the previous release (see PRs merged since the previous tag).

## Recording completion

On passing all sections, update this issue's table above with the released
MOD/version, attach/summarise the `verify-store-install.ps1` output, and note
any deviations. If any box fails, file a follow-up MOD-* issue referencing
this checklist section instead of marking MOD-814 done.
