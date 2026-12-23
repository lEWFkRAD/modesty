# Modesty Desktop: Variation 6 Brand

Applied 2026-12-04 from Jeff's Variation 6 "Modular Rack & Circuit Grid"
brand (assets: `~/workspace/modesty-brand/variation-6/`). The desktop UI
is rendered by the native Rust WebView shell (`crates/modesty-desktop`,
built on `tao` and `wry`); it runs without a separate browser runtime.

## Palette (from the brand sheet)

| Token | Swatch | Hex |
|---|---|---|
| Charcoal N-01 | base / panels | `#26262A` / `#1B1B1F` / `#2E2E33` |
| Steel Gray S-02 | muted metal | `#82868B` |
| Off-White W-03 | text | `#E9E6DD` |
| Coral Orange C-04 | primary accent | `#FF6556` |
| LED Teal T-05 | secondary accent | `#3FBDB6` |

Implemented as the **Rack** theme in `renderer/styles.css` (the default for
fresh installs; existing users keep their saved theme) plus `--brand-*`
tokens in `:root`. The desktop ships 6 curated themes: `rack`, `nocturne`,
`nocturne-paper`, `instrument`, `daylight`, and `oled`.

## Icons

Hyper-realistic CNC hardware emblem icons (red tactile button, amber LED,
and sapphire cyan side meter, 3 Torx screws) ship in paired Light and Dark
editions:

- **Light Mode:** Raw Aerospace Titanium (`desktop/icon-light.png`,
  `renderer/assets/app-icon-light-256.png`).
- **Dark Mode:** Stealth Obsidian DLC (`desktop/icon.png`,
  `renderer/assets/app-icon-dark-256.png`).
- The native desktop shell (`crates/modesty-desktop/src/main.rs`) loads
  `desktop/icon.png` as the window icon, and the renderer and floating
  widget swap sidebar brand icons by the active light or dark theme.

## Wordmark

`renderer/assets/wordmark-light-on-transparent.png` (dark surfaces) and
`renderer/assets/wordmark-dark-on-transparent.png` (light surfaces) are not
shown in the app: the exported art crops the final "y". Re-export both before
using them. The topbar carries the brand instead. The sidebar header uses the V6 icon
art (`renderer/assets/app-icon-dark-256.png` and
`renderer/assets/app-icon-light-256.png`) next to the "Modesty" name.

## Font: stand-in

The brand sheet's typeface is a generated specimen, not a real font.
**Chakra Petch** (Medium/SemiBold/Bold, `renderer/assets/fonts/`) is the
stand-in: bold geometric sans with squared, angular cuts, the closest
freely licensed match among Chakra Petch, Michroma, Orbitron, and Audiowide
(Michroma is single-weight and far wider; Orbitron is rounder and more
sci-fi; Audiowide is curved). License: SIL Open Font License 1.1
(`renderer/assets/fonts/OFL.txt`). Applied via `--font-display` to the
brand name, headings, topbar title, and theme-card names. Replace with the
custom-cut brand font when one exists.
