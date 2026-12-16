//! Remote TUI routes (`GET /tui`, `GET /api/tui/ws`).
//!
//! Streams the real Modesty TUI into a browser/WebView without exposing the
//! terminal server publicly: ttyd stays bound to loopback (127.0.0.1:7681,
//! `modesty-tui-web.service`, attaching the persistent `modesty-tui` tmux
//! session), and this gateway — already token-gated on the public host —
//! serves the terminal page and bridges its WebSocket to ttyd.
//!
//! Auth: handled by `public_host_token_gate` (see auth.rs). `/tui` and
//! `/api/tui/ws` are media paths there, so the paired gateway token may be
//! presented as `?token=` (a WebView cannot set headers on a page load or a
//! WebSocket upgrade), a Bearer header, or the session cookie.
//!
//! The browser side speaks the ttyd protocol opaquely through the bridge:
//! first frame is the init JSON `{"AuthToken":"","columns":N,"rows":M}`,
//! input frames are binary `'0' + bytes`, resize frames are text
//! `'1' + {"columns":N,"rows":M}`, and ttyd replies with frames prefixed
//! `'0'` (output), `'1'` (window title), `'2'` (preferences).
//!
//! The page is a single self-contained HTML string (no CDN, no build step —
//! same ethos as the embedded PWA). xterm.js is deliberately NOT vendored:
//! ttyd's own frontend bundle is not cleanly extractable, so the page carries
//! a small grid renderer implementing the VT subset tmux actually emits
//! (cursor addressing, erase, insert/delete char/line, scroll regions, SGR
//! incl. 256-color and truecolor, alternate screen). It is a viewer for the
//! TUI's shape, not a general-purpose terminal emulator.
//!
//! Upstream override: `MODESTY_TUI_TTYD_WS` (default `ws://127.0.0.1:7681/ws`)
//! lets per-user gateways point at their own ttyd instance.

use axum::{
    extract::ws::{CloseFrame as AxCloseFrame, Message as AxMessage, WebSocket, WebSocketUpgrade},
    http::{header::HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    protocol::{frame::coding::CloseCode as TgCloseCode, CloseFrame as TgCloseFrame},
    Message as TgMessage,
};

/// Default ttyd WebSocket endpoint (loopback only, see module docs).
const DEFAULT_TTYD_WS: &str = "ws://127.0.0.1:7681/ws";

fn ttyd_ws_url() -> String {
    std::env::var("MODESTY_TUI_TTYD_WS")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_TTYD_WS.to_string())
}

/// `GET /tui` — the self-contained terminal page.
pub(crate) async fn api_tui_page() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Html(TUI_PAGE),
    )
}

/// `GET /api/tui/ws` — WebSocket bridge to the loopback ttyd.
pub(crate) async fn api_tui_ws(ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(handle_tui_socket)
}

async fn handle_tui_socket(client: WebSocket) {
    let url = ttyd_ws_url();
    let mut request = match url.as_str().into_client_request() {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("tui bridge: bad MODESTY_TUI_TTYD_WS {url:?}: {e}");
            return;
        }
    };
    // ttyd (libwebsockets) only speaks the named "tty" subprotocol.
    request
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("tty"));
    let (upstream, _handshake) = match tokio_tungstenite::connect_async(request).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("tui bridge: cannot reach ttyd at {url}: {e}");
            return;
        }
    };

    let (mut client_tx, mut client_rx) = client.split();
    let (mut up_tx, mut up_rx) = upstream.split();

    // Browser -> ttyd (init JSON, '0'-prefixed input, '1'-prefixed resize).
    let client_to_upstream = async move {
        while let Some(Ok(msg)) = client_rx.next().await {
            let mapped = match msg {
                AxMessage::Text(t) => TgMessage::Text(t.as_str().into()),
                AxMessage::Binary(b) => TgMessage::Binary(b),
                AxMessage::Ping(p) => TgMessage::Ping(p),
                AxMessage::Pong(p) => TgMessage::Pong(p),
                AxMessage::Close(frame) => {
                    let _ = up_tx
                        .send(TgMessage::Close(frame.map(|f| TgCloseFrame {
                            code: TgCloseCode::from(f.code),
                            reason: f.reason.as_str().into(),
                        })))
                        .await;
                    break;
                }
            };
            if up_tx.send(mapped).await.is_err() {
                break;
            }
        }
    };

    // ttyd -> browser ('0' output / '1' title / '2' preferences frames).
    let upstream_to_client = async move {
        while let Some(Ok(msg)) = up_rx.next().await {
            let mapped = match msg {
                TgMessage::Text(t) => AxMessage::Text(t.as_str().into()),
                TgMessage::Binary(b) => AxMessage::Binary(b),
                TgMessage::Ping(p) => AxMessage::Ping(p),
                TgMessage::Pong(p) => AxMessage::Pong(p),
                TgMessage::Close(frame) => {
                    let _ = client_tx
                        .send(AxMessage::Close(frame.map(|f| AxCloseFrame {
                            code: u16::from(f.code),
                            reason: f.reason.as_str().into(),
                        })))
                        .await;
                    break;
                }
                // Raw frames never surface from a client-role tungstenite stream.
                TgMessage::Frame(_) => continue,
            };
            if client_tx.send(mapped).await.is_err() {
                break;
            }
        }
    };

    tokio::select! {
        _ = client_to_upstream => {},
        _ = upstream_to_client => {},
    }
}

/// The terminal page. Raw string: the JS below must not contain `"#`.
const TUI_PAGE: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, maximum-scale=1, user-scalable=no">
<meta name="color-scheme" content="dark">
<title>Modesty TUI</title>
<style>
  html, body { margin:0; padding:0; height:100%; height:100dvh; background:#171412; overflow:hidden; }
  body { display:flex; flex-direction:column; font-family: ui-monospace, Menlo, Consolas, monospace; }
  #term { flex:1 1 auto; min-height:0; overflow:hidden; padding:6px 4px; outline:none; cursor:text; }
  #term .row { white-space:pre; line-height:1.18; }
  #keys { flex:0 0 auto; display:flex; gap:6px; padding:6px; padding-bottom:calc(6px + env(safe-area-inset-bottom)); background:#201d1a; border-top:1px solid #3a352f;
          overflow-x:auto; -webkit-user-select:none; user-select:none; }
  #keys button { flex:0 0 auto; background:#2e2a26; color:#d8d4cc; border:1px solid #4a443c;
                 border-radius:8px; padding:8px 12px; font:inherit; font-size:14px; }
  #keys button.on { background:#b3543a; color:#fff; }
  #keys button:active { background:#453f38; }
  #ta { position:fixed; opacity:0; pointer-events:none; height:1px; width:1px; }
</style>
</head>
<body>
<div id="term" tabindex="0"></div>
<div id="keys">
  <button data-k="esc">esc</button>
  <button data-k="tab">tab</button>
  <button data-k="ctrl" id="ctrlBtn">ctrl</button>
  <button data-k="up">&#8593;</button>
  <button data-k="down">&#8595;</button>
  <button data-k="left">&#8592;</button>
  <button data-k="right">&#8594;</button>
  <button data-k="bs">&#9003;</button>
  <button data-k="enter">enter</button>
</div>
<textarea id="ta" autocomplete="off" autocapitalize="none" autocorrect="off" spellcheck="false"></textarea>
<script>
"use strict";
// ---------- terminal grid ----------
var termEl = document.getElementById('term');
var COLS = 80, ROWS = 24;
var grid = [], cx = 0, cy = 0, savedX = 0, savedY = 0;
var scrollTop = 0, scrollBot = 23, wrapPending = false, insertMode = false;
var cursorVisible = true, bracketedPaste = false;
var cur = freshStyle();
function freshStyle() { return {fg:null, bg:null, bold:false, dim:false, it:false, ul:false, rev:false}; }
function blankCell() { return {c:' ', s:effStyle(cur)}; }
function effStyle(s) {
  var fg = s.fg, bg = s.bg;
  if (s.rev) { var t = fg; fg = bg || '#c9c5bd'; bg = t || '#22201e'; }
  return {fg:fg, bg:bg, bold:s.bold, dim:s.dim, it:s.it, ul:s.ul};
}
function styleKey(s) { return [s.fg,s.bg,s.bold,s.dim,s.it,s.ul].join('|'); }
function blankRow() { var r = []; for (var i=0;i<COLS;i++) r.push(blankCell()); return r; }
function resetGrid() { grid = []; for (var y=0;y<ROWS;y++) grid.push(blankRow()); cx=0; cy=0; scrollTop=0; scrollBot=ROWS-1; }
resetGrid();

var PALETTE = ['#000000','#b03a2e','#3f9e4d','#b58900','#3a6fb0','#8e44ad','#2a9d8f','#c9c5bd',
               '#5a554e','#e05a4e','#57c96b','#d9a41c','#5a90cc','#b06cc9','#3fc1b0','#f2efe9'];
function color256(n) {
  if (n < 16) return PALETTE[n];
  if (n >= 232) { var v = 8 + (n-232)*10; return 'rgb('+v+','+v+','+v+')'; }
  n -= 16; var r = Math.floor(n/36), g = Math.floor(n%36/6), b = n%6;
  var f = function(x){ return x===0?0:55+x*40; };
  return 'rgb('+f(r)+','+f(g)+','+f(b)+')';
}
function charWidth(cp, ch) {
  if (cp === 0) return 0;
  if (cp < 32) return 0;
  if ((cp>=0x300 && cp<=0x36f) || (cp>=0x20d0 && cp<=0x20f0) || (cp>=0xfe00 && cp<=0xfe0f) || cp===0x200b) return 0;
  if ((cp>=0x1100 && cp<=0x115f) || (cp>=0x2e80 && cp<=0xa4cf) || (cp>=0xac00 && cp<=0xd7a3) ||
      (cp>=0xf900 && cp<=0xfaff) || (cp>=0xfe30 && cp<=0xfe4f) || (cp>=0xff00 && cp<=0xff60) ||
      (cp>=0xffe0 && cp<=0xffe6) || (cp>=0x1f300 && cp<=0x1faff) || (cp>=0x20000 && cp<=0x3fffd)) return 2;
  return 1;
}
function scrollUp(n) { for (var i=0;i<n;i++) { grid.splice(scrollTop,1); grid.splice(scrollBot,0,blankRow()); } }
function scrollDown(n) { for (var i=0;i<n;i++) { grid.splice(scrollBot,1); grid.splice(scrollTop,0,blankRow()); } }
function putChar(ch) {
  var cp = ch.codePointAt(0);
  var w = charWidth(cp, ch);
  if (w === 0) { // combining mark: glue onto previous cell
    if (cx > 0) grid[cy][cx-1].c += ch; else if (cy > 0) grid[cy-1][COLS-1].c += ch;
    return;
  }
  if (wrapPending) { cx = 0; cy++; if (cy > scrollBot) { scrollUp(1); cy = scrollBot; } wrapPending = false; }
  if (cy >= ROWS) { cy = ROWS-1; }
  if (insertMode) { grid[cy].splice(cx, 0, blankCell()); grid[cy].length = COLS; }
  grid[cy][cx] = {c:ch, s:effStyle(cur)};
  if (w === 2) { if (cx+1 < COLS) grid[cy][cx+1] = {c:'', s:effStyle(cur)}; cx++; }
  if (cx >= COLS-1) { wrapPending = true; if (cx >= COLS) cx = COLS-1; } else cx++;
}
function lineFeed() { if (cy === scrollBot) scrollUp(1); else if (cy < ROWS-1) cy++; wrapPending = false; }
function revFeed() { if (cy === scrollTop) scrollDown(1); else if (cy > 0) cy--; wrapPending = false; }

// ---------- VT parser ----------
var pState = 'ground', csiParams = '', csiPrivate = false, csiInter = '', escInter = '';
var decoder = new TextDecoder('utf-8');
function feed(str) {
  for (var i = 0; i < str.length; i++) {
    var ch = str[i], cp = str.charCodeAt(i);
    if (pState === 'ground') {
      if (ch === '\x1b') pState = 'esc';
      else if (ch === '\n' || ch === '\x0b' || ch === '\x0c') lineFeed();
      else if (ch === '\r') { cx = 0; wrapPending = false; }
      else if (ch === '\b') { if (cx > 0) cx--; wrapPending = false; }
      else if (ch === '\t') { cx = Math.min(COLS-1, (Math.floor(cx/8)+1)*8); }
      else if (cp < 32 || cp === 127) { /* ignore other C0 */ }
      else {
        // surrogate pair: take both code units as one char
        if (cp >= 0xd800 && cp <= 0xdbff && i+1 < str.length) { putChar(str.substr(i,2)); i++; }
        else putChar(ch);
      }
    } else if (pState === 'esc') {
      if (ch === '[') { pState = 'csi'; csiParams=''; csiPrivate=false; csiInter=''; }
      else if (ch === ']') pState = 'osc';
      else if (ch === '(' || ch === ')' || ch === '*' || ch === '+' || ch === '#' || ch === '%' ) pState = 'escinter';
      else if (ch === '7') { savedX=cx; savedY=cy; pState='ground'; }
      else if (ch === '8') { cx=savedX; cy=savedY; pState='ground'; }
      else if (ch === 'D') { lineFeed(); pState='ground'; }
      else if (ch === 'E') { cx=0; lineFeed(); pState='ground'; }
      else if (ch === 'M') { revFeed(); pState='ground'; }
      else if (ch === 'c') { cur=freshStyle(); resetGrid(); pState='ground'; }
      else pState = 'ground';
    } else if (pState === 'escinter') {
      pState = 'ground';
    } else if (pState === 'osc') {
      if (ch === '\x07') pState = 'ground';
      else if (ch === '\x1b') pState = 'oscEsc';
    } else if (pState === 'oscEsc') {
      pState = 'ground'; // consumed ST (ESC \)
    } else if (pState === 'csi') {
      if (ch === '?') { csiPrivate = true; }
      else if ((cp>=0x30 && cp<=0x39) || ch===';' || ch===':') csiParams += ch;
      else if (cp>=0x20 && cp<=0x2f) csiInter += ch;
      else if (cp>=0x40 && cp<=0x7e) { doCsi(ch); pState='ground'; }
      else pState = 'ground';
    }
  }
  scheduleRender();
}
function params(def) {
  if (!csiParams) return [def];
  return csiParams.split(';').map(function(p){ var n = parseInt(p,10); return isNaN(n)?def:n; });
}
function doCsi(final) {
  var p = params(0), n = (p[0]===0?1:p[0]), x, y, i, j;
  switch (final) {
    case 'A': cy = Math.max(0, cy-n); break;
    case 'B': cy = Math.min(ROWS-1, cy+n); break;
    case 'C': case 'a': cx = Math.min(COLS-1, cx+n); break;
    case 'D': cx = Math.max(0, cx-n); break;
    case 'E': cy = Math.min(ROWS-1, cy+n); cx = 0; break;
    case 'F': cy = Math.max(0, cy-n); cx = 0; break;
    case 'G': case '`': cx = Math.min(COLS-1, n-1); break;
    case 'H': case 'f': cy = Math.min(ROWS-1, (p[0]||1)-1); cx = Math.min(COLS-1, ((p.length>1&&p[1])||1)-1); break;
    case 'I': cx = Math.min(COLS-1, (Math.floor(cx/8)+n)*8); break;
    case 'Z': cx = Math.max(0, (Math.ceil(cx/8)-n)*8); break;
    case 'd': cy = Math.min(ROWS-1, n-1); break;
    case 'e': cy = Math.min(ROWS-1, cy+n); break;
    case 'J':
      if (p[0]===0) { for (x=cx;x<COLS;x++) grid[cy][x]=blankCell(); for (y=cy+1;y<ROWS;y++) grid[y]=blankRow(); }
      else if (p[0]===1) { for (x=0;x<=cx;x++) grid[cy][x]=blankCell(); for (y=0;y<cy;y++) grid[y]=blankRow(); }
      else if (p[0]===2 || p[0]===3) { for (y=0;y<ROWS;y++) grid[y]=blankRow(); }
      break;
    case 'K':
      if (p[0]===0) for (x=cx;x<COLS;x++) grid[cy][x]=blankCell();
      else if (p[0]===1) for (x=0;x<=cx;x++) grid[cy][x]=blankCell();
      else if (p[0]===2) grid[cy]=blankRow();
      break;
    case 'X': for (i=0;i<n && cx+i<COLS;i++) grid[cy][cx+i]=blankCell(); break;
    case 'P': grid[cy].splice(cx, n); while (grid[cy].length<COLS) grid[cy].push(blankCell()); break;
    case '@': for (i=0;i<n;i++) grid[cy].splice(cx,0,blankCell()); grid[cy].length=COLS; break;
    case 'L': for (i=0;i<n && cy+i<=scrollBot;i++) { grid.splice(cy,0,blankRow()); grid.splice(scrollBot+1,1); } break;
    case 'M': for (i=0;i<n && cy+i<=scrollBot;i++) { grid.splice(cy,1); grid.splice(scrollBot,0,blankRow()); } break;
    case 'S': scrollUp(n); break;
    case 'T': scrollDown(n); break;
    case 'r':
      scrollTop = Math.min(ROWS-1, (p[0]||1)-1);
      scrollBot = Math.min(ROWS-1, ((p.length>1&&p[1])||ROWS)-1);
      cx=0; cy=0; break;
    case 's': savedX=cx; savedY=cy; break;
    case 'u': cx=savedX; cy=savedY; break;
    case 'm': doSgr(); break;
    case 'h': case 'l':
      var set = (final==='h');
      if (csiPrivate) {
        for (i=0;i<p.length;i++) {
          if (p[i]===25) cursorVisible=set;
          else if (p[i]===1049 || p[i]===47 || p[i]===1047) { resetGrid(); }
          else if (p[i]===2004) bracketedPaste=set;
        }
      } else if (p[0]===4) insertMode=set;
      break;
  }
  if ('ABCD EFGHILMSTdef`ab'.indexOf(final) >= 0 || final==='H' || final==='f') wrapPending = false;
}
function doSgr() {
  var p = params(0);
  if (!csiParams) p = [0];
  for (var i=0;i<p.length;i++) {
    var v = p[i];
    if (v===0) cur = freshStyle();
    else if (v===1) cur.bold = true;
    else if (v===2) cur.dim = true;
    else if (v===3) cur.it = true;
    else if (v===4) cur.ul = true;
    else if (v===7) cur.rev = true;
    else if (v===22) { cur.bold=false; cur.dim=false; }
    else if (v===23) cur.it = false;
    else if (v===24) cur.ul = false;
    else if (v===27) cur.rev = false;
    else if (v>=30 && v<=37) cur.fg = PALETTE[v-30];
    else if (v===38 || v===48) {
      var isBg = (v===48);
      if (p[i+1]===5 && i+2<p.length) { if (isBg) cur.bg=color256(p[i+2]); else cur.fg=color256(p[i+2]); i+=2; }
      else if (p[i+1]===2 && i+4<p.length) { var c='rgb('+p[i+2]+','+p[i+3]+','+p[i+4]+')'; if (isBg) cur.bg=c; else cur.fg=c; i+=4; }
    }
    else if (v===39) cur.fg = null;
    else if (v>=40 && v<=47) cur.bg = PALETTE[v-40];
    else if (v===49) cur.bg = null;
    else if (v>=90 && v<=97) cur.fg = PALETTE[v-90+8];
    else if (v>=100 && v<=107) cur.bg = PALETTE[v-100+8];
  }
}

// ---------- render ----------
var renderQueued = false;
function scheduleRender() { if (!renderQueued) { renderQueued = true; requestAnimationFrame(render); } }
function render() {
  renderQueued = false;
  var frag = document.createDocumentFragment();
  for (var y=0;y<ROWS;y++) {
    var div = document.createElement('div'); div.className='row';
    var row = grid[y], runKey = null, runText = '', runStyle = null;
    var flush = function() {
      if (!runText) return;
      var span = document.createElement('span');
      span.textContent = runText;
      var st = runStyle, css = '';
      if (st) {
        if (st.fg) css += 'color:'+st.fg+';';
        if (st.bg) css += 'background:'+st.bg+';';
        if (st.bold) css += 'font-weight:bold;';
        if (st.dim) css += 'opacity:.65;';
        if (st.it) css += 'font-style:italic;';
        if (st.ul) css += 'text-decoration:underline;';
      }
      if (css) span.setAttribute('style', css);
      div.appendChild(span); runText='';
    };
    for (var x=0;x<COLS;x++) {
      var cell = row[x], k = styleKey(cell.s);
      if (k !== runKey) { flush(); runKey = k; runStyle = cell.s; }
      runText += (cell.c === '' ? '' : cell.c);
      if (y===cy && x===cx && cursorVisible) { /* cursor drawn by style below */ }
    }
    flush();
    if (y===cy && cursorVisible) { div.style.textDecoration = 'none'; div.dataset.cursorRow = '1'; }
    frag.appendChild(div);
  }
  termEl.innerHTML = '';
  termEl.appendChild(frag);
  // Draw the cursor as a highlighted cell overlay via a positioned span is
  // overkill for v1; the row marker keeps the eye oriented. The native TUI
  // hides its cursor in most states anyway (tmux forwards ?25l).
}

// ---------- sizing (auto-fit) ----------
// The grid always fills the visible terminal area exactly: the font size is
// chosen dynamically — the largest size in [FONT_SIZE_MIN, FONT_SIZE_MAX]
// whose measured character width keeps the column count inside
// [COLS_MIN, COLS_MAX]. Wider viewports (landscape, desktop) may exceed
// COLS_MAX at the font cap; very narrow ones may fall below COLS_MIN at the
// font floor. Rows derive from the remaining height with lineHeight =
// fontSize * 1.18, matching the .row CSS line-height.
var FONT_SIZE_MIN = 8, FONT_SIZE_MAX = 16;
var COLS_MIN = 50, COLS_MAX = 80;
var fontSize = 13;
function measureCharWidth() {
  var probe = document.createElement('span');
  probe.textContent = 'MMMMMMMMMM'; probe.style.visibility='hidden';
  probe.style.font = 'inherit'; termEl.appendChild(probe);
  var cw = probe.getBoundingClientRect().width / 10;
  termEl.removeChild(probe);
  return cw;
}
function pickFontSize(availW) {
  termEl.style.fontSize = FONT_SIZE_MAX + 'px';
  var cwMax = measureCharWidth();
  if (!(cwMax > 0)) return FONT_SIZE_MAX;
  // Character width scales linearly with font size for a monospace font, so
  // estimate each candidate's column count from the cap-size measurement.
  // Scanning down from the cap, columns only grow: the first size whose
  // count reaches COLS_MIN is the largest size inside the band.
  for (var fs = FONT_SIZE_MAX; fs >= FONT_SIZE_MIN; fs--) {
    var cols = Math.floor(availW / (cwMax * fs / FONT_SIZE_MAX));
    if (cols > COLS_MAX) return FONT_SIZE_MAX; // wide: cap the font
    if (cols >= COLS_MIN) return fs;           // largest size in the band
  }
  return FONT_SIZE_MIN; // narrow: floor the font
}
function fit() {
  var availW = Math.max(0, termEl.clientWidth - 8);   // #term padding: 4px x2
  var availH = Math.max(0, termEl.clientHeight - 12); // #term padding: 6px x2
  fontSize = pickFontSize(availW);
  termEl.style.fontSize = fontSize + 'px';
  var cw = measureCharWidth();
  if (!(cw > 0)) return;
  var lh = fontSize * 1.18;
  var nc = Math.max(20, Math.floor(availW / cw));
  var nr = Math.max(8, Math.floor(availH / lh));
  if (nc !== COLS || nr !== ROWS) {
    var old = grid; COLS = nc; ROWS = nr;
    resetGrid();
    for (var y=0;y<Math.min(ROWS, old.length);y++)
      for (var x=0;x<Math.min(COLS, old[y].length);x++) grid[y][x]=old[y][x];
    cx = Math.min(cx, COLS-1); cy = Math.min(cy, ROWS-1);
    scrollBot = ROWS-1;
    if (ws && ws.readyState === 1) sendResize();
    scheduleRender();
  }
}

// ---------- websocket / input ----------
var ws = null, ctrlSticky = false;
function wsUrl() {
  var tok = new URLSearchParams(location.search).get('token') || '';
  var proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  return proto + '//' + location.host + '/api/tui/ws' + (tok ? '?token=' + encodeURIComponent(tok) : '');
}
function sendInput(str) {
  if (!ws || ws.readyState !== 1) return;
  var data = new TextEncoder().encode(str);
  var frame = new Uint8Array(data.length + 1);
  frame[0] = 0x30; // '0' = ttyd INPUT
  frame.set(data, 1);
  ws.send(frame.buffer);
}
function sendResize() {
  ws.send(new TextEncoder().encode('1' + JSON.stringify({columns: COLS, rows: ROWS})));
}
function connect() {
  ws = new WebSocket(wsUrl());
  ws.binaryType = 'arraybuffer';
  ws.onopen = function() {
    fit();
    ws.send(new TextEncoder().encode(JSON.stringify({AuthToken:'', columns: COLS, rows: ROWS})));
    // A WebView sheet's layout can still be settling when the socket opens;
    // one delayed refit after connect guarantees the grid ends at the true
    // container size even if no resize event ever fires.
    setTimeout(scheduleFit, 300);
  };
  ws.onmessage = function(ev) {
    if (typeof ev.data === 'string') { handleFrame(new TextEncoder().encode(ev.data)); }
    else handleFrame(new Uint8Array(ev.data));
  };
  ws.onclose = function() { setTimeout(connect, 1500); };
}
function handleFrame(buf) {
  if (!buf.length) return;
  var cmd = buf[0];
  var payload = buf.subarray(1);
  if (cmd === 0x30) feed(decoder.decode(payload, {stream:true}));      // '0' output
  else if (cmd === 0x31) document.title = decoder.decode(payload);     // '1' title
  // '2' preferences: ignored
}
var KEYMAP = {
  Enter:'\r', Backspace:'\x7f', Tab:'\t', Escape:'\x1b',
  ArrowUp:'\x1b[A', ArrowDown:'\x1b[B', ArrowRight:'\x1b[C', ArrowLeft:'\x1b[D',
  Home:'\x1b[H', End:'\x1b[F', PageUp:'\x1b[5~', PageDown:'\x1b[6~',
  Insert:'\x1b[2~', Delete:'\x1b[3~',
  F1:'\x1bOP', F2:'\x1bOQ', F3:'\x1bOR', F4:'\x1bOS',
  F5:'\x1b[15~', F6:'\x1b[17~', F7:'\x1b[18~', F8:'\x1b[19~',
  F9:'\x1b[20~', F10:'\x1b[21~', F11:'\x1b[23~', F12:'\x1b[24~'
};
function applyCtrl(ch) {
  var up = ch.toUpperCase();
  var code = up.charCodeAt(0);
  if (code >= 64 && code <= 95) return String.fromCharCode(code - 64);
  return ch;
}
document.addEventListener('keydown', function(e) {
  if (e.metaKey) return;
  var k = e.key;
  if (KEYMAP[k] !== undefined) { sendInput(k === 'Tab' && e.shiftKey ? '\x1b[Z' : KEYMAP[k]); e.preventDefault(); return; }
  if (k.length === 1) {
    if (e.ctrlKey || ctrlSticky) { sendInput(applyCtrl(k)); ctrlSticky = false; syncCtrlBtn(); }
    else if (e.altKey) sendInput('\x1b' + k);
    else sendInput(k);
    e.preventDefault();
  }
});
// Mobile keyboards: harvest text from the hidden textarea.
var ta = document.getElementById('ta');
ta.addEventListener('input', function() {
  var v = ta.value; ta.value = '';
  if (!v) return;
  v = v.replace(/\n/g, '\r');
  if (ctrlSticky) { sendInput(applyCtrl(v.charAt(0))); v = v.slice(1); ctrlSticky=false; syncCtrlBtn(); }
  if (v) sendInput(v);
});
termEl.addEventListener('click', function() { ta.focus(); termEl.focus(); });
document.addEventListener('paste', function(e) {
  var text = (e.clipboardData || window.clipboardData).getData('text');
  if (text) { sendInput(bracketedPaste ? '\x1b[200~' + text + '\x1b[201~' : text); e.preventDefault(); }
});
// Special-keys bar
var ctrlBtn = document.getElementById('ctrlBtn');
function syncCtrlBtn() { ctrlBtn.className = ctrlSticky ? 'on' : ''; }
document.getElementById('keys').addEventListener('click', function(e) {
  var b = e.target.closest('button'); if (!b) return;
  var k = b.getAttribute('data-k');
  if (k==='esc') sendInput('\x1b');
  else if (k==='tab') sendInput('\t');
  else if (k==='enter') sendInput('\r');
  else if (k==='bs') sendInput('\x7f');
  else if (k==='up') sendInput('\x1b[A');
  else if (k==='down') sendInput('\x1b[B');
  else if (k==='left') sendInput('\x1b[D');
  else if (k==='right') sendInput('\x1b[C');
  else if (k==='ctrl') { ctrlSticky = !ctrlSticky; syncCtrlBtn(); }
  ta.focus();
});
// Refit (debounced ~100ms) whenever the visible area can change: window
// resizes, rotation, the visual viewport (a mobile keyboard opening/closing
// shrinks it), keys-bar size changes, and textarea focus/blur (which is what
// summons/dismisses that keyboard). fit() itself only sends the ttyd resize
// frame when cols/rows actually changed.
var fitTimer = null;
function scheduleFit() {
  if (fitTimer !== null) return;
  fitTimer = setTimeout(function() { fitTimer = null; fit(); }, 100);
}
window.addEventListener('resize', scheduleFit);
window.addEventListener('orientationchange', scheduleFit);
if (window.visualViewport) window.visualViewport.addEventListener('resize', scheduleFit);
ta.addEventListener('focus', scheduleFit);
ta.addEventListener('blur', scheduleFit);
if (window.ResizeObserver) {
  // Primary guard against the WebView failure mode: the sheet's container
  // reaches its final size AFTER the first fit, without any window resize
  // event. Observing #term itself catches exactly that — the grid refits
  // whenever the container changes size, whatever the cause.
  new ResizeObserver(scheduleFit).observe(termEl);
  new ResizeObserver(scheduleFit).observe(document.getElementById('keys'));
}
// Post-layout refits: after the first frame is laid out and once more when
// the load event completes, so a late-settling layout still converges.
requestAnimationFrame(function() { requestAnimationFrame(scheduleFit); });
window.addEventListener('load', function() { requestAnimationFrame(scheduleFit); });
fit();
connect();
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::{ttyd_ws_url, DEFAULT_TTYD_WS, TUI_PAGE};

    #[test]
    fn page_connects_to_gateway_ws_route() {
        assert!(TUI_PAGE.contains("/api/tui/ws"));
        assert!(TUI_PAGE.contains("AuthToken"));
    }

    #[test]
    fn page_auto_fits_to_phone_viewport() {
        // Layout: full dynamic-viewport height, terminal flexes above a
        // keys bar that honours the safe-area inset, no page scroll.
        assert!(TUI_PAGE.contains("100dvh"));
        assert!(TUI_PAGE.contains("min-height:0"));
        assert!(TUI_PAGE.contains("safe-area-inset-bottom"));
        // Dynamic font-size band and column band.
        assert!(TUI_PAGE.contains("FONT_SIZE_MIN = 8"));
        assert!(TUI_PAGE.contains("FONT_SIZE_MAX = 16"));
        assert!(TUI_PAGE.contains("COLS_MIN = 50"));
        assert!(TUI_PAGE.contains("COLS_MAX = 80"));
        assert!(TUI_PAGE.contains("pickFontSize"));
        // Refit triggers beyond plain window resize.
        assert!(TUI_PAGE.contains("visualViewport"));
        assert!(TUI_PAGE.contains("orientationchange"));
        assert!(TUI_PAGE.contains("scheduleFit"));
        // Container ResizeObserver (the WebView stale-fit fix) and the
        // post-layout / post-connect refits.
        assert!(TUI_PAGE.contains("observe(termEl)"));
        assert!(TUI_PAGE.contains("requestAnimationFrame"));
        assert!(TUI_PAGE.contains("setTimeout(scheduleFit, 300)"));
    }

    #[test]
    fn ttyd_upstream_defaults_to_loopback() {
        // Env override is deployment-specific; the default must stay loopback.
        assert_eq!(DEFAULT_TTYD_WS, "ws://127.0.0.1:7681/ws");
        let url = ttyd_ws_url();
        assert!(url.starts_with("ws://127.0.0.1:") || std::env::var("MODESTY_TUI_TTYD_WS").is_ok());
    }
}
