// Sandboxed HTML/SVG Preview & Block Markdown Renderer — loaded before app.js.
function normalizeInlineViewportUnits(html, vhPx = 6.8) {
  // Prevent runaway iframe height loops when generated HTML uses `100vh`/`60vh`
  // inside an auto-sized inline frame (e.g. `60vh` -> `408px`).
  const replaceVh = (css) =>
    css.replace(/(\d+(?:\.\d+)?)\s*[dsl]?vh\b/gi, (_m, n) => `${Math.round(parseFloat(n) * vhPx)}px`);
  return String(html || '')
    .replace(/(<style\b[^>]*>)([\s\S]*?)(<\/style>)/gi, (_m, open, body, close) => open + replaceVh(body) + close)
    .replace(/(\bstyle\s*=\s*["'])([^"']*)(["'])/gi, (_m, open, body, close) => open + replaceVh(body) + close);
}

function buildSandboxedSrcdoc(htmlCode, frameId, isSvg) {
  const cs = typeof getComputedStyle === 'function' ? getComputedStyle(document.documentElement) : null;
  const fg = (cs?.getPropertyValue('--text') || '#efe6dd').trim() || '#efe6dd';
  const accent = (cs?.getPropertyValue('--accent') || '#e09b52').trim() || '#e09b52';
  const border = (cs?.getPropertyValue('--border') || 'rgba(255,255,255,0.12)').trim() || 'rgba(255,255,255,0.12)';
  const resizeScript = `<script>
(function(){
  var id = ${JSON.stringify(frameId)};
  var last = 0;
  var posts = 0;
  function measure(){
    var b = document.body;
    if (!b) return 0;
    var h = Math.ceil(b.getBoundingClientRect().height);
    var sh = b.scrollHeight || 0;
    return Math.max(h, sh);
  }
  function send(){
    if (posts > 40) return;
    var h = measure();
    if (h > 0 && Math.abs(h - last) > 2) {
      last = h;
      posts++;
      parent.postMessage({ __modestyFrameId: id, height: h }, '*');
    }
  }
  window.addEventListener('load', send);
  window.addEventListener('resize', function(){ posts = Math.min(posts, 30); send(); });
  if (typeof ResizeObserver !== 'undefined' && document.body) {
    new ResizeObserver(send).observe(document.body);
  }
  if (typeof MutationObserver !== 'undefined' && document.body) {
    new MutationObserver(send).observe(document.body, { childList: true, subtree: true });
  }
  setTimeout(send, 40);
  setTimeout(send, 180);
  setTimeout(send, 480);
})();
<` + `/script>`;

  const innerCsp = `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:;">`;
  const trimmed = normalizeInlineViewportUnits(String(htmlCode || '').trim(), 6.8);
  if (isSvg && !/^<!doctype|<html/i.test(trimmed)) {
    return `<!doctype html><html><head><meta charset="utf-8">${innerCsp}<style>html,body{margin:0;padding:4px 0;background:transparent;color:${fg};display:flex;justify-content:center;align-items:center;font-family:Inter,system-ui,sans-serif;overflow:hidden;}svg{max-width:100%;height:auto;display:block;}</style></head><body>${trimmed}${resizeScript}</body></html>`;
  }
  if (/^<!doctype|<html/i.test(trimmed)) {
    const flowCss = `<style>html,body{overflow-x:hidden;height:auto!important;min-height:0!important;}</style>`;
    let doc = trimmed;
    if (/<head\b[^>]*>/i.test(doc)) {
      doc = doc.replace(/<head\b[^>]*>/i, (m) => m + innerCsp);
    } else if (/<html\b[^>]*>/i.test(doc)) {
      doc = doc.replace(/<html\b[^>]*>/i, (m) => `${m}<head>${innerCsp}</head>`);
    } else {
      doc = innerCsp + doc;
    }
    doc = /<\/head>/i.test(doc) ? doc.replace(/<\/head>/i, flowCss + '</head>') : flowCss + doc;
    if (/<\/body>/i.test(doc)) {
      return doc.replace(/<\/body>/i, resizeScript + '</body>');
    }
    return doc + resizeScript;
  }
  return `<!doctype html><html><head><meta charset="utf-8">${innerCsp}<style>html,body{margin:0;padding:2px 0;background:transparent;color:${fg};font-family:Inter,-apple-system,Segoe UI,sans-serif;line-height:1.55;overflow:hidden;height:auto!important;}a{color:${accent};}table{border-collapse:collapse;width:100%;}th,td{border:1px solid ${border};padding:6px 10px;text-align:left;}img,svg,canvas{max-width:100%;height:auto;}</style></head><body>${trimmed}${resizeScript}</body></html>`;
}

// A page or picture in the chat is a chip that opens it on the stage beside the chat.
// The source stays in the card (hidden) for Copy, Source and the library.
function renderHtmlCard(lang, code, streaming) {
  const id = 'html_' + (++frameSeq) + '_' + Math.random().toString(36).slice(2, 6);
  const isSvg = lang.toLowerCase() === 'svg';
  const kind = isSvg ? 'svg' : 'html';
  const label = isSvg ? 'Picture' : 'Page';
  if (streaming) {
    const lines = String(code || '').split('\n').length;
    return `<div class="html-card seamless-artifact stage-ref is-streaming">
      <div class="stage-chip is-building"><span class="stage-led is-busy" aria-hidden="true"></span><span class="stage-chip-title">${isSvg ? 'Drawing…' : 'Building…'}</span><span class="stage-chip-kind">${label} · ${lines} lines</span></div>
      <pre class="html-source-pre hidden"><code class="language-${kind}">${escHtml(code)}</code></pre>
    </div>`;
  }
  const title = window.StudioModules?.AssetStage?.titleFromMarkup?.(code) || label;
  return `<div class="html-card seamless-artifact stage-ref" data-html-card="${id}">
    <div class="stage-chip-row">
      <button type="button" class="stage-chip" data-stage-open="${id}" data-stage-kind="${kind}" title="Open beside the chat">
        <span class="stage-led" aria-hidden="true"></span><span class="stage-chip-title">${escHtml(title)}</span><span class="stage-chip-kind">${label}</span><span class="stage-chip-go">Open</span>
      </button>
      <button type="button" class="stage-chip-tool" data-stage-source="${id}" aria-expanded="false">Source</button>
      <button type="button" class="stage-chip-tool copy-btn" data-copy="src_${id}">Copy</button>
    </div>
    <div class="html-source-pane hidden" id="srcwrap_${id}">
      <pre><code id="src_${id}" class="language-${kind}">${escHtml(code)}</code></pre>
    </div>
  </div>`;
}

function highlightCode(code, lang) {
  let s = escHtml(String(code ?? '').replace(/\u0000/g, ''));
  const l = String(lang || '').toLowerCase();
  if (!['rust', 'rs', 'python', 'py', 'js', 'javascript', 'ts', 'typescript', 'bash', 'sh', 'json', 'toml', 'sql', 'css'].includes(l)) {
    return s;
  }
  const tokens = [];
  const stash = (cls, match) => {
    const idx = tokens.length;
    tokens.push(`<span class="tok-${cls}">${match}</span>`);
    return `\u0000TOK${idx}\u0000`;
  };
  if (['python', 'py', 'bash', 'sh', 'toml'].includes(l)) {
    s = s.replace(/(#[^\n]*)/g, (m) => stash('com', m));
  } else if (['rust', 'rs', 'js', 'javascript', 'ts', 'typescript', 'css'].includes(l)) {
    s = s.replace(/(\/\/[^\n]*|\/\*[\s\S]*?\*\/)/g, (m) => stash('com', m));
  } else if (l === 'sql') {
    s = s.replace(/(--[^\n]*)/g, (m) => stash('com', m));
  }
  s = s.replace(/(&quot;(?:\\.|[^&\n]|&(?!quot;))*?&quot;|&#39;(?:\\.|[^&\n]|&(?!#39;))*?&#39;|"(?:\\.|[^"\n])*"|'(?:\\.|[^'\n])*')/g, (m) => stash('str', m));
  if (l === 'json') {
    s = s.replace(/\b(true|false|null)\b/g, (m) => stash('kw', m));
  } else {
    s = s.replace(/\b(fn|let|mut|pub|struct|enum|impl|async|await|match|if|else|for|while|loop|return|use|mod|const|type|trait|where|def|class|import|from|try|except|finally|with|as|pass|raise|yield|lambda|None|True|False|function|var|export|default|new|throw|catch|SELECT|FROM|WHERE|INSERT|INTO|UPDATE|DELETE|CREATE|TABLE|ORDER|BY|GROUP|JOIN|LEFT|LIMIT|true|false|null|undefined)\b/g, (m) => stash('kw', m));
  }
  s = s.replace(/\b(\d+(?:\.\d+)?)\b/g, (m) => stash('num', m));
  return s.replace(/\u0000TOK(\d+)\u0000/g, (_m, i) => tokens[Number(i)]);
}

let streamHighlightCache = { lang: '', prefix: '', html: '' };

function highlightCodeStreaming(code, lang) {
  const src = String(code ?? '');
  const l = String(lang || '').toLowerCase();
  if (src.length < 256 || src.includes('/*')) {
    return highlightCode(src, l);
  }
  const lastNl = src.lastIndexOf('\n');
  if (lastNl < 0) {
    return highlightCode(src, l);
  }
  const stablePrefix = src.slice(0, lastNl + 1);
  const liveLine = src.slice(lastNl + 1);
  let prefixHtml;
  if (
    streamHighlightCache.lang === l &&
    stablePrefix.length >= streamHighlightCache.prefix.length &&
    stablePrefix.startsWith(streamHighlightCache.prefix)
  ) {
    const delta = stablePrefix.slice(streamHighlightCache.prefix.length);
    prefixHtml = delta
      ? streamHighlightCache.html + highlightCode(delta, l)
      : streamHighlightCache.html;
  } else {
    prefixHtml = highlightCode(stablePrefix, l);
  }
  streamHighlightCache = { lang: l, prefix: stablePrefix, html: prefixHtml };
  return liveLine ? prefixHtml + highlightCode(liveLine, l) : prefixHtml;
}

function renderMarkdown(raw, streaming = false) {
  let text = String(raw || '').replace(/\r\n/g, '\n');
  if (!streaming && !text.includes('```')) {
    if (/^\s*(?:<!doctype\s+html|<html[\s>])/i.test(text)) {
      return renderHtmlCard('html', text, false);
    }
    text = text.replace(/(<svg[\s\S]*?<\/svg>)/gi, '\n```svg\n$1\n```\n');
  }

  let trailingFenceHtml = '';
  const openFenceMatch = streaming ? text.match(/```([a-zA-Z0-9_+-]*)[ \t]*\n([\s\S]*)$/) : null;
  if (openFenceMatch && (text.match(/```/g) || []).length % 2 === 1) {
    text = text.slice(0, openFenceMatch.index);
    const flang = (openFenceMatch[1] || 'text').toLowerCase();
    const fcode = openFenceMatch[2] || '';
    if (flang === 'html' || flang === 'htm' || flang === 'svg') {
      trailingFenceHtml = renderHtmlCard(flang, fcode, true);
    } else {
      trailingFenceHtml = `<div class="code-wrap"><div class="code-head"><span>${escHtml(flang)}</span></div><pre><code class="language-${escAttr(flang || 'text')}">${highlightCodeStreaming(fcode, flang)}</code></pre></div>`;
    }
  }

  const parts = text.split(/```([a-zA-Z0-9_+-]*)[ \t]*\n([\s\S]*?)```/g);
  let html = '';
  for (let i = 0; i < parts.length; i += 3) {
    html += renderProse(parts[i] || '');
    if (i + 2 < parts.length) {
      const lang = (parts[i + 1] || 'text').trim();
      const langLow = lang.toLowerCase();
      const code = (parts[i + 2] || '').replace(/\n$/, '');
      if (langLow === 'html' || langLow === 'htm' || langLow === 'svg') {
        html += renderHtmlCard(langLow, code, false);
      } else {
        const id = 'code_' + Math.random().toString(36).slice(2, 9);
        const inspectBtn = langLow === 'diff'
          ? `<button class="html-action" data-inspect-diff="${id}">Inspector</button>`
          : '';
        const highlighted = (!streaming && code.length >= 256 && !code.includes('/*') &&
          streamHighlightCache.lang === langLow &&
          streamHighlightCache.prefix.length > 0 &&
          code.startsWith(streamHighlightCache.prefix))
          ? streamHighlightCache.html + highlightCode(code.slice(streamHighlightCache.prefix.length), langLow)
          : highlightCode(code, langLow);
        html += `<div class="code-wrap"><div class="code-head"><span>${escHtml(lang || 'text')}</span><div class="code-head-btns">${inspectBtn}<button class="copy-btn" data-copy="${id}">Copy</button></div></div><pre><code id="${id}" class="language-${escAttr(langLow || 'text')}">${highlighted}</code></pre></div>`;
      }
    }
  }
  return (html + trailingFenceHtml) || '<p></p>';
}

function isBlockStart(lines, i) {
  const line = lines[i];
  const t = line.trim();
  if (!t) return true;
  if (/^#{1,4}\s+/.test(t)) return true;
  if (/^(?:---+|\*\*\*+|___+)$/.test(t)) return true;
  if (/^>\s?/.test(t)) return true;
  if (/^\s*[-*•]\s+/.test(line)) return true;
  if (/^\s*\d+[.)]\s+/.test(line)) return true;
  if (/^!\[([^\]]*)\]\(([^)]+)\)$/.test(t)) return true;
  if (t.startsWith('|') && i + 1 < lines.length && /^\s*\|?[\s:-]+\|[\s|:-]+\s*$/.test(lines[i + 1])) return true;
  return false;
}

function renderProse(text) {
  const lines = text.split('\n');
  let out = '';
  let i = 0;

  while (i < lines.length) {
    const line = lines[i].trimEnd();
    const trimmed = line.trim();
    if (!trimmed) { i++; continue; }

    if (/^(?:---+|\*\*\*+|___+)$/.test(trimmed)) {
      out += '<hr />';
      i++;
      continue;
    }

    const hMatch = trimmed.match(/^(#{1,4})\s+(.*)$/);
    if (hMatch) {
      const lvl = hMatch[1].length;
      out += `<h${lvl}>${inlineMd(hMatch[2])}</h${lvl}>`;
      i++;
      continue;
    }

    if (
      trimmed.startsWith('|') &&
      i + 1 < lines.length &&
      /^\s*\|?[\s:-]+\|[\s|:-]+\s*$/.test(lines[i + 1])
    ) {
      const parseRow = (r) => r.trim().replace(/^\|/, '').replace(/\|$/, '').split('|').map((c) => c.trim());
      const headers = parseRow(line);
      const aligns = parseRow(lines[i + 1]).map((sep) => {
        if (sep.startsWith(':') && sep.endsWith(':')) return 'center';
        if (sep.endsWith(':')) return 'right';
        return 'left';
      });
      i += 2;
      out += '<div class="table-wrap"><table><thead><tr>' +
        headers.map((h, idx) => `<th style="text-align:${aligns[idx] || 'left'}">${inlineMd(h)}</th>`).join('') +
        '</tr></thead><tbody>';
      while (i < lines.length && lines[i].trim().startsWith('|')) {
        const cells = parseRow(lines[i]);
        out += '<tr>' + headers.map((_h, idx) => `<td style="text-align:${aligns[idx] || 'left'}">${inlineMd(cells[idx] ?? '')}</td>`).join('') + '</tr>';
        i++;
      }
      out += '</tbody></table></div>';
      continue;
    }

    const imgMatch = trimmed.match(/^!\[([^\]]*)\]\(([^)]+)\)$/);
    if (imgMatch) {
      const alt = imgMatch[1] || 'Image';
      const src = resolveAssetSrc(imgMatch[2]);
      out += `<figure class="inline-img-card"><img class="inline-img" src="${escAttr(src)}" alt="${escAttr(alt)}" data-fullsrc="${escAttr(src)}" data-caption="${escAttr(alt)}" loading="lazy" />${alt ? `<figcaption>${escHtml(alt)}</figcaption>` : ''}</figure>`;
      i++;
      continue;
    }

    if (/^>\s?/.test(trimmed)) {
      const bqLines = [];
      while (i < lines.length && /^>\s?/.test(lines[i].trim())) {
        bqLines.push(lines[i].trim().replace(/^>\s?/, ''));
        i++;
      }
      out += `<blockquote>${renderProse(bqLines.join('\n'))}</blockquote>`;
      continue;
    }

    const listMatch = line.match(/^(\s*)(?:([-*•])|(\d+)[.)])\s+(.*)$/);
    if (listMatch) {
      const tag = listMatch[3] ? 'ol' : 'ul';
      const baseIndent = listMatch[1].length;
      out += `<${tag}>`;
      while (i < lines.length) {
        const cur = lines[i].trimEnd();
        const m = cur.match(/^(\s*)(?:([-*•])|(\d+)[.)])\s+(.*)$/);
        if (!m) break;
        const curTag = m[3] ? 'ol' : 'ul';
        const indent = m[1].length;
        if (indent < baseIndent || (indent === baseIndent && curTag !== tag)) break;

        if (indent > baseIndent) {
          const subLines = [];
          while (i < lines.length) {
            const sl = lines[i].trimEnd();
            const sm = sl.match(/^(\s*)(?:[-*•]|\d+[.)])\s+/);
            if (sm && sm[1].length > baseIndent) {
              subLines.push(sl.slice(indent));
              i++;
            } else {
              break;
            }
          }
          if (out.endsWith('</li>')) {
            out = out.slice(0, -5) + renderProse(subLines.join('\n')) + '</li>';
          } else {
            out += renderProse(subLines.join('\n'));
          }
          continue;
        }

        let itemBody = m[4];
        i++;
        while (i < lines.length) {
          const nxt = lines[i].trimEnd();
          if (!nxt.trim() || /^\s*(?:[-*•]|\d+[.)])\s+/.test(nxt)) break;
          if (/^\s{2,}/.test(nxt)) {
            itemBody += ' ' + nxt.trim();
            i++;
          } else {
            break;
          }
        }
        const cb = itemBody.match(/^\[([ xX])\]\s+(.*)$/);
        if (cb) {
          const checked = cb[1].toLowerCase() === 'x';
          out += `<li class="task-li"><span class="task-box ${checked ? 'checked' : ''}">${checked ? '✓' : ''}</span><span>${inlineMd(cb[2])}</span></li>`;
        } else {
          out += `<li>${inlineMd(itemBody)}</li>`;
        }
      }
      out += `</${tag}>`;
      continue;
    }

    const paraLines = [];
    while (i < lines.length) {
      const cur = lines[i].trimEnd();
      if (paraLines.length > 0 && isBlockStart(lines, i)) break;
      paraLines.push(cur.trim());
      i++;
    }
    out += `<p>${paraLines.map((pl) => inlineMd(pl)).join('<br />')}</p>`;
  }

  return out;
}

