# Modesty — Microsoft Store listing (MOD-813)

Source of truth for the Partner Center listing. Do not invent values here
that are still undecided in MOD-812 (Partner Center identity, publisher,
pack CDN URL / pinned SHA) — mark them `TODO(MOD-812)` and resolve before
submitting. Screenshots must be captured from a real installed build on
Windows; never fabricate them.

## App title and description

- **Title:** Modesty
- **Publisher display name:** Onyx Intelligence Systems
- **Short description (en-US):** Local-first AI agent desktop app.
- **Long description (en-US):** Modesty is a local-first AI agent desktop
  application. It runs the Modesty harness locally with a desktop UI,
  peer messaging, and tool use, without requiring a cloud account to start.
- **Category:** Productivity
- **Price:** Free
- **Age rating:** Everyone (confirm in Partner Center IARC questionnaire)
- **Support URL:** TODO(MOD-812)
- **Privacy policy URL:** TODO(MOD-812)
- **Package identity / publisher:** set by `build-msix.ps1 -Store` from the
  Partner Center reservation (MOD-812); the checked-in manifest uses
  `__IDENTITY_NAME__` / `__PUBLISHER__` placeholders.

## Screenshots

Capture at least one 1366x768 (or larger) screenshot of the installed app on
Windows 10/11, showing the main window. Add them to Partner Center as
screenshots for the submission; store any source captures under
`deploy/windows/store/screenshots/` (git-ignored until a release capture).

Required before submit:

- [ ] Main window screenshot from an installed `.msix` build
- [ ] Screenshot shows no placeholder / debug-only content

## Submission checklist

Run on Windows with the Windows SDK installed:

1. Build release binaries: `cargo build --release -p modesty-cli -p modesty-desktop`
2. Build the upload:
   `.\deploy\windows\store\build-msix.ps1 -Store -IdentityName <reserved> -Publisher CN=<publisher> -Version 1.0.0.0`
3. Validate: `python deploy/windows/store/validate_store.py --msixupload deploy/windows/store/build/Modesty-1.0.0.0.msixupload`
4. Preflight + receipt: `.\deploy\windows\store\submit-store.ps1 -IdentityName <reserved> -Publisher CN=<publisher> -Version 1.0.0.0`
5. In Partner Center: create a new submission, upload the `.msixupload`,
   paste the title/descriptions above, add screenshots, then **Submit for
   certification**. Record the submission ID/date in the receipt's
   `submission` field — certification is only done when Partner Center
   shows it submitted, not when the file is built locally.
