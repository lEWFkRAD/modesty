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

Implemented as the **Rack** theme in `renderer/styles/tokens.css` plus
`--brand-*` tokens in `:root`. The desktop ships 9 curated themes: `rack`,
`nocturne`, `nocturne-paper`, `instrument`, `daylight`, `rose`, `sage`,
`classic-light`, and `oled`.

New installs start with **Sage** (soft green, Lora headings, Karla text). An
install that was there before keeps the look it had: the theme the person
picked, or Rack if they never picked one. `settle_start_theme` in
`crates/modesty-desktop/src/main.rs` decides this, and `install.sh` and
`deploy/windows/ModestyDesktop.psm1` note a new install for it.

## Icons

The mark is a faceted mouse looking up: flat, straight-edged shapes with an
orange ear and a thin blade under the chin that points forward. Keep the blade
in any new version. Jeff chose this version on 2026-12-24. It has every piece
of the previous icon, with the hairline gaps between the pieces closed.

Vector masters are in `docs/assets/brand/`. Export the PNGs from them:

| File | Master | Used for |
|---|---|---|
| `desktop/icon.png` (512) | `modesty-mark-dark.svg` | Window icon, installers, phone page |
| `desktop/icon-light.png` (512) | `modesty-mark-light.svg` | Phone page on light |
| `renderer/assets/app-icon-dark-256.png` (256) | `modesty-mark-small-dark.svg` | Topbar, sidebar and widget on dark |
| `renderer/assets/app-icon-light-256.png` (256) | `modesty-mark-small-light.svg` | Topbar, sidebar and widget on light |

- `dark` means "for dark surfaces" (cream body). `light` has a charcoal body.
- The `small` masters have a wider blade and a tighter crop, because the
  topbar, sidebar and widget show the icon at 22 to 24 px. Use them at 48 px
  and below.
- To export, use the size in the table:
  `rsvg-convert -w <size> -h <size> <master>.svg -o <file>.png`
- The Windows Store images come from `desktop/icon.png`. After changing it, run
  `python3 deploy/windows/store/make-icons.py`.

## Wordmark

The name beside the mark, on a 600x200 canvas:

| File | Master | Used for |
|---|---|---|
| `renderer/assets/wordmark-light-on-transparent.png` | `modesty-wordmark-dark.svg` | Dark surfaces |
| `renderer/assets/wordmark-dark-on-transparent.png` | `modesty-wordmark-light.svg` | Light surfaces |

To export: `rsvg-convert -w 600 -h 200 <master>.svg -o <file>.png`

A new split chat pane shows it above the heading. The main empty screen does
not, because the topbar carries the brand there. The letters are Chakra Petch
Bold, saved as outlines. Keep the mark's size and position on the canvas: the
fallback titlebar brand in `m01-pill-theme.js` crops this picture to show only
the mark. The sidebar header uses the icon art
(`renderer/assets/app-icon-dark-256.png` and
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
