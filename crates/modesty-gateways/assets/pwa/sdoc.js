function isSdocBlockHeader(trimmed) {
  return /^@[a-z][a-z0-9_-]*(?:\s|$)/.test(trimmed) && trimmed !== '@end';
}
function isSdocDocHeader(trimmed) {
  return trimmed === '@doc' || /^@doc\s/.test(trimmed);
}
function parseSdocHeader(trimmed) {
  const m = trimmed.match(/^@([a-z][a-z0-9_-]*)(?:\s+(.*))?$/);
  if (!m || m[1] === 'end') return null;
  const blockType = m[1];
  const attrs = [];
  const rest = (m[2] || '').trim();
  let i = 0;
  while (i < rest.length) {
    while (i < rest.length && /\s/.test(rest[i])) i++;
    if (i >= rest.length) break;
    const ks = i;
    while (i < rest.length && rest[i] !== '=' && !/\s/.test(rest[i])) i++;
    if (i >= rest.length || rest[i] !== '=') {
      while (i < rest.length && !/\s/.test(rest[i])) i++;
      continue;
    }
    const key = rest.slice(ks, i);
    i++;
    let val = '';
    if (i < rest.length && rest[i] === '"') {
      i++;
      while (i < rest.length) {
        if (rest[i] === '\\' && i + 1 < rest.length) {
          const n = rest[i + 1];
          val += n === 'n' ? '\n' : n === 't' ? '\t' : (n === '"' || n === '\\') ? n : ('\\' + n);
          i += 2;
        } else if (rest[i] === '"') {
          i++;
          break;
        } else {
          val += rest[i++];
        }
      }
    } else {
      const vs = i;
      while (i < rest.length && !/\s/.test(rest[i])) i++;
      val = rest.slice(vs, i);
    }
    if (key) attrs.push([key, val]);
  }
  return { type: blockType, attrs, lines: [] };
}
function parseStructDoc(raw) {
  const blocks = [];
  let cur = null;
  const lines = String(raw || '').replace(/\r\n/g, '\n').replace(/\r/g, '\n').split('\n');
  for (const line of lines) {
    const trimmed = line.trim();
    if (cur) {
      if (trimmed === '@end') {
        blocks.push(cur);
        cur = null;
      } else if (cur.type === 'code' || cur.type === 'diagram') {
        cur.lines.push(line);
      } else {
        cur.lines.push(trimmed);
      }
    } else {
      if (!trimmed) continue;
      const hdr = parseSdocHeader(trimmed);
      if (!hdr) break;
      if (!blocks.length && hdr.type !== 'doc') return null;
      cur = hdr;
    }
  }
  if (cur) blocks.push(cur);
  if (!blocks.length || blocks[0].type !== 'doc') return null;
  return blocks;
}
function sdocAttr(blk, key) {
  const hit = blk.attrs.find(a => a[0] === key);
  return hit ? hit[1] : null;
}
function sdocField(blk, key) {
  const a = sdocAttr(blk, key);
  if (a) return a;
  for (const l of blk.lines) {
    const idx = l.indexOf(':');
    if (idx > 0 && l.slice(0, idx).trim() === key) {
      const v = l.slice(idx + 1).trim();
      if (v) return v;
    }
  }
  return null;
}
function sdocTags(blk) {
  const out = [];
  for (const [k, v] of blk.attrs) { if (k === 'tag' && v) out.push(v); }
  for (const l of blk.lines) {
    const t = l.trim();
    if (t.startsWith('tag=')) {
      const v = t.slice(4).trim().replace(/^"|"$/g, '');
      if (v) out.push(v);
    }
  }
  return out;
}
function renderSdocInline(text) {
  const s = String(text || '');
  let out = '';
  let i = 0;
  const isWord = (c) => !!c && /[\p{L}\p{N}]/u.test(c);
  while (i < s.length) {
    const ch = s[i];
    if (ch === '\\' && i + 1 < s.length && '*_`[]\\'.includes(s[i + 1])) {
      out += esc(s[i + 1]);
      i += 2;
      continue;
    }
    if (ch === '`') {
      const end = s.indexOf('`', i + 1);
      if (end > i + 1) {
        out += `<code>${esc(s.slice(i + 1, end))}</code>`;
        i = end + 1;
        continue;
      }
    }
    if (ch === '[') {
      const cb = s.indexOf(']', i + 1);
      if (cb > i + 1 && s[cb + 1] === '(') {
        let depth = 0, cp = -1;
        for (let j = cb + 1; j < s.length; j++) {
          if (s[j] === '(') depth++;
          else if (s[j] === ')') { depth--; if (depth === 0) { cp = j; break; } }
        }
        if (cp > cb + 2) {
          const label = s.slice(i + 1, cb);
          const href = s.slice(cb + 2, cp).trim();
          const safe = safeHref(href);
          out += safe
            ? `<a href="${safe}" target="_blank" rel="noopener noreferrer">${esc(label)}</a>`
            : esc(label);
          i = cp + 1;
          continue;
        }
      }
    }
    if (ch === '*' && i + 1 < s.length && !/\s/.test(s[i + 1]) && s[i + 1] !== '*') {
      let end = -1;
      for (let j = i + 1; j < s.length; j++) {
        if (s[j] === '*' && !/\s/.test(s[j - 1])) { end = j; break; }
      }
      if (end > i + 1) {
        out += `<strong>${esc(s.slice(i + 1, end))}</strong>`;
        i = end + 1;
        continue;
      }
    }
    if (ch === '_' && !(i > 0 && isWord(s[i - 1])) && i + 1 < s.length && !/\s/.test(s[i + 1]) && s[i + 1] !== '_') {
      let end = -1;
      for (let j = i + 1; j < s.length; j++) {
        if (s[j] === '_' && !/\s/.test(s[j - 1]) && !(j + 1 < s.length && isWord(s[j + 1]))) { end = j; break; }
      }
      if (end > i + 1) {
        out += `<em>${esc(s.slice(i + 1, end))}</em>`;
        i = end + 1;
        continue;
      }
    }
    out += esc(ch);
    i++;
  }
  return out;
}
function renderStructDocHtml(raw) {
  const blocks = parseStructDoc(raw);
  if (!blocks) return `<pre><code>${esc(raw)}</code></pre>`;
  let out = '<article class="sdoc-doc">';
  for (const b of blocks) {
    const body = b.lines.join('\n').trim();
    if (b.type === 'doc') {
      const title = sdocField(b, 'title') || 'Structured Doc';
      const author = sdocField(b, 'author');
      const tags = sdocTags(b);
      out += `<header class="sdoc-header"><h1>${renderSdocInline(title)}</h1>`;
      if (author || tags.length) {
        out += '<div class="sdoc-meta">';
        if (author) out += `<span class="sdoc-author">${esc(author)}</span>`;
        for (const t of tags) out += `<span class="sdoc-tag">#${esc(t)}</span>`;
        out += '</div>';
      }
      out += '</header>';
    } else if (b.type === 'summary') {
      out += `<section class="sdoc-summary"><p>${renderSdocInline(body)}</p></section>`;
    } else if (b.type === 'section') {
      const t = sdocAttr(b, 'title');
      out += `<section class="sdoc-section">${t ? `<h2>${renderSdocInline(t)}</h2>` : ''}<p>${renderSdocInline(body)}</p></section>`;
    } else if (b.type === 'facts') {
      out += '<dl class="sdoc-facts">';
      for (const l of b.lines) {
        const idx = l.indexOf(':');
        if (idx > 0) out += `<div class="sdoc-fact"><dt>${esc(l.slice(0, idx).trim())}</dt><dd>${renderSdocInline(l.slice(idx + 1).trim())}</dd></div>`;
      }
      out += '</dl>';
    } else if (b.type === 'table') {
      const rows = b.lines.filter(l => l.trim()).map(l => l.split('|').map(c => c.trim()));
      if (rows.length) {
        out += '<div class="sdoc-table-wrap"><table class="sdoc-table"><thead><tr>' + rows[0].map(c => `<th>${renderSdocInline(c)}</th>`).join('') + '</tr></thead><tbody>';
        for (const r of rows.slice(1)) {
          out += '<tr>' + r.map(c => `<td>${renderSdocInline(c)}</td>`).join('') + '</tr>';
        }
        out += '</tbody></table></div>';
      }
    } else if (b.type === 'code') {
      const lang = sdocAttr(b, 'lang') || 'text';
      out += `<div class="sdoc-code"><div class="sdoc-code-lang">${esc(lang)}</div><pre><code>${esc(b.lines.join('\n'))}</code></pre></div>`;
    } else if (b.type === 'list') {
      out += '<ul class="sdoc-list">' + b.lines.map(l => l.trim().replace(/^[-*]\s+/, '')).filter(Boolean).map(item => `<li>${renderSdocInline(item)}</li>`).join('') + '</ul>';
    } else if (b.type === 'quote') {
      const src = sdocAttr(b, 'source');
      out += `<blockquote class="sdoc-quote"><p>${renderSdocInline(body)}</p>${src ? `<cite>— ${esc(src)}</cite>` : ''}</blockquote>`;
    } else if (b.type === 'decision' || b.type === 'question') {
      const t = sdocAttr(b, 'title');
      out += `<aside class="sdoc-callout sdoc-${b.type}"><div class="sdoc-eyebrow">${b.type.toUpperCase()}</div>${t ? `<h3>${renderSdocInline(t)}</h3>` : ''}<p>${renderSdocInline(body)}</p></aside>`;
    } else if (b.type === 'diagram') {
      out += `<pre class="sdoc-diagram">${esc(b.lines.join('\n'))}</pre>`;
    } else if (b.type === 'status') {
      const rawLvl = (sdocAttr(b, 'level') || 'info').toLowerCase();
      const lvl = ['ok', 'warn', 'error', 'info'].includes(rawLvl) ? rawLvl : 'info';
      out += `<div class="sdoc-status sdoc-status-${lvl}"><span class="sdoc-status-badge">${lvl.toUpperCase()}</span><span>${renderSdocInline(body)}</span></div>`;
    } else if (b.type === 'metric') {
      out += '<div class="sdoc-metrics">';
      for (const l of b.lines) {
        const p = l.split('|').map(x => x.trim());
        if (p.length >= 2) {
          const lvl = (p[3] || 'info').toLowerCase();
          out += `<div class="sdoc-metric lvl-${esc(lvl)}"><div class="sdoc-metric-lbl">${esc(p[0])}</div><div class="sdoc-metric-val">${esc(p[1])}</div>${p[2] ? `<div class="sdoc-metric-delta">${esc(p[2])}</div>` : ''}</div>`;
        }
      }
      out += '</div>';
    } else if (b.type === 'chart') {
      const title = sdocAttr(b, 'title') || 'Chart';
      const unit = sdocAttr(b, 'unit') || '';
      const rows = b.lines.map(l => { const p = l.split('|').map(x => x.trim()); const n = Number(p[1]); return (p.length >= 2 && !Number.isNaN(n)) ? { lbl: p[0], val: n, lvl: (p[2] || 'info').toLowerCase() } : null; }).filter(Boolean);
      const maxV = Math.max(...rows.map(r => r.val), 1);
      out += `<div class="sdoc-chart"><h3>${esc(title)}</h3>`;
      for (const r of rows) {
        const pct = Math.max(3, Math.min(100, (r.val / maxV) * 100));
        out += `<div class="sdoc-bar-row"><span>${esc(r.lbl)}</span><div class="sdoc-bar-track"><div class="sdoc-bar-fill lvl-${esc(r.lvl)}" style="width:${pct.toFixed(1)}%"></div></div><strong style="text-align:right;font-family:var(--mono)">${esc(r.val + unit)}</strong></div>`;
      }
      out += '</div>';
    } else if (b.type === 'timeline') {
      const title = sdocAttr(b, 'title') || 'Timeline';
      out += `<div class="sdoc-timeline"><h3>${esc(title)}</h3>`;
      for (const l of b.lines) {
        const p = l.split('|').map(x => x.trim());
        if (p.length >= 2) out += `<div class="sdoc-tl-row"><time>${esc(p[0])}</time><span>${renderSdocInline(p.length >= 3 ? p.slice(2).join(' | ') : p[1])}</span></div>`;
      }
      out += '</div>';
    } else if (b.type === 'tasks') {
      const title = sdocAttr(b, 'title') || 'Tasks';
      out += `<div class="sdoc-tasks"><h3>${esc(title)}</h3>`;
      for (const l of b.lines) {
        const tr = l.trim();
        if (!tr) continue;
        const done = tr.startsWith('[x]') || tr.startsWith('[X]');
        const mark = done ? '✓' : tr.startsWith('[~]') ? '◐' : tr.startsWith('[-]') ? '✕' : '☐';
        const txt = tr.replace(/^\[.\]\s*/, '').split('|')[0].trim();
        out += `<div class="sdoc-task-item" style="${done ? 'opacity:.6;text-decoration:line-through' : ''}"><span>${mark}</span><span>${renderSdocInline(txt)}</span></div>`;
      }
      out += '</div>';
    } else if (b.type === 'action') {
      const title = sdocField(b, 'title') || 'Action';
      const target = sdocAttr(b, 'target') || 'local';
      const risk = (sdocAttr(b, 'risk') || 'med').toLowerCase();
      const cmd = sdocField(b, 'cmd') || body;
      out += `<aside class="sdoc-callout sdoc-action-card risk-${esc(risk)}"><div class="sdoc-eyebrow">ACTION · ${esc(target)} · RISK ${esc(risk.toUpperCase())}</div><h3>${renderSdocInline(title)}</h3><pre style="margin:6px 0 0;padding:8px;border-radius:8px;background:var(--bg-deep);overflow-x:auto;font-family:var(--mono);font-size:.76rem"><code>${esc(cmd)}</code></pre></aside>`;
    } else if (b.type === 'answer') {
      const by = sdocAttr(b, 'by') || 'Jeff';
      const ref = sdocAttr(b, 'ref') || '';
      out += `<div class="sdoc-status sdoc-status-ok"><span class="sdoc-status-badge">ANSWER · ${esc(by)}${ref ? ' · ' + esc(ref) : ''}</span><span>${renderSdocInline(body)}</span></div>`;
    } else {
      out += `<section class="sdoc-section"><div class="sdoc-eyebrow">${esc(b.type)}</div><p>${renderSdocInline(body)}</p></section>`;
    }
  }
  return out + '</article>';
}
function renderStructDocCard(code) {
  return `<div class="code-block html-card sdoc-card"><div class="code-head"><span>SDOC</span><span class="html-tabs"><button type="button" class="html-tab active" data-mode="preview">Rendered</button><button type="button" class="html-tab" data-mode="source">Source</button><button type="button" class="code-copy">Copy</button><button type="button" class="html-close" title="Collapse document">✕</button></span></div><div class="html-preview sdoc-body">${renderStructDocHtml(code)}</div><div class="html-source sdoc-source hidden"><pre><code>${esc(code)}</code></pre></div></div>`;
}
function liftRawSdocs(text, blocks) {
  const lines = text.split('\n');
  const out = [];
  let i = 0;
  while (i < lines.length) {
    if (isSdocDocHeader(lines[i].trim())) {
      const start = i;
      let inBlk = false;
      let lastEnd = -1;
      let j = i;
      while (j < lines.length) {
        const tr = lines[j].trim();
        if (inBlk) {
          if (tr === '@end') { inBlk = false; lastEnd = j; }
          j++;
        } else if (!tr) {
          j++;
        } else if (isSdocBlockHeader(tr)) {
          inBlk = true;
          j++;
        } else {
          break;
        }
      }
      if (lastEnd >= start || (livePaint && j > start)) {
        const endIdx = lastEnd >= start ? lastEnd : (j - 1);
        const docText = lines.slice(start, endIdx + 1).join('\n');
        const id = blocks.length;
        blocks.push(renderStructDocCard(docText));
        out.push(`\u0000B${id}\u0000`);
        i = endIdx + 1;
        continue;
      }
    }
    out.push(lines[i]);
    i++;
  }
  return out.join('\n');
}

function renderCodeBlock(lang, code, closed) {
  const l = (lang || '').trim().toLowerCase();
  if (l === 'sdoc' || l === 'structdoc' || (!l && parseStructDoc(code))) {
    return renderStructDocCard(code);
  }
  if ((l === 'html' || l === 'htm') && closed !== false) {
    const preview = livePaint
      ? `<div class="html-wait">Preview renders when the reply finishes…</div>`
      : `<iframe class="html-frame" sandbox="allow-scripts" srcdoc="${escAttr(wrapSandboxedSrcdoc(code))}"></iframe>`;
    return `<div class="code-block html-card"><div class="code-head"><span>HTML</span><span class="html-tabs"><button type="button" class="html-tab active" data-mode="preview">Preview</button><button type="button" class="html-tab" data-mode="source">Source</button><button type="button" class="code-copy">Copy</button><button type="button" class="html-close" title="Close artifact">✕</button></span></div><div class="html-preview">${preview}</div><div class="html-source hidden"><pre><code>${esc(code)}</code></pre></div></div>`;
  }
  const lbl = esc((lang || 'code').trim() || 'code');
  return `<div class="code-block"><div class="code-head"><span>${lbl}</span><button type="button" class="code-copy">Copy</button></div><pre><code>${esc(code)}</code></pre></div>`;
}

function wireHtmlCards(root) {
  root.querySelectorAll('.html-card').forEach(card => {
    card.querySelectorAll('.html-tab').forEach(tab => {
      if (tab.dataset.wired) return;
      tab.dataset.wired = '1';
      tab.onclick = () => {
        const mode = tab.dataset.mode;
        card.querySelectorAll('.html-tab').forEach(t => t.classList.toggle('active', t === tab));
        card.querySelector('.html-preview')?.classList.toggle('hidden', mode !== 'preview');
        card.querySelector('.html-source')?.classList.toggle('hidden', mode !== 'source');
        haptic(8);
      };
    });
    const closeBtn = card.querySelector('.html-close');
    if (closeBtn && !closeBtn.dataset.wired) {
      closeBtn.dataset.wired = '1';
      closeBtn.onclick = () => {
        const collapsed = card.classList.toggle('collapsed');
        closeBtn.textContent = collapsed ? 'Open' : '✕';
        closeBtn.title = collapsed ? 'Open artifact' : 'Close artifact';
        haptic(8);
      };
    }
  });
}

function renderMd(raw) {
  if (!raw) return '';
  const blocks = [];
  let text = String(raw).replace(/\u0000/g, '').replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  text = text.replace(/```([^\n]*)\n([\s\S]*?)```/g, (_, info, code) => {
    const lang = String(info || '').trim().split(/\s+/)[0] || '';
    const id = blocks.length;
    blocks.push(renderCodeBlock(lang, code, true));
    return `\n\u0000B${id}\u0000\n`;
  });
  const liftDoc = (doc) => {
    const id = blocks.length;
    blocks.push(renderCodeBlock('html', doc, true));
    return `\n\u0000B${id}\u0000\n`;
  };
  text = text.replace(/<!DOCTYPE html[\s\S]*?<\/html>/gi, liftDoc);
  text = text.replace(/<html[\s\S]*?<\/html>/gi, liftDoc);
  text = liftRawSdocs(text, blocks);
  const openFence = text.match(/```([^\n]*)\n([\s\S]*)$/);
  if (openFence) {
    const lang = String(openFence[1] || '').trim().split(/\s+/)[0] || '';
    const id = blocks.length;
    blocks.push(renderCodeBlock(lang, openFence[2], false));
    text = text.slice(0, openFence.index) + `\n\u0000B${id}\u0000\n`;
  }
  const inline = s => {
    const spans = [];
    const stash = (html) => {
      const idx = spans.length;
      spans.push(html);
      return `\u0000S${idx}\u0000`;
    };
    const emph = (part) => esc(part)
      .replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>')
      .replace(/\*([^*\n]+)\*/g, '<em>$1</em>');
    let cur = String(s).replace(/`([^`\n]+)`/g, (_, code) => stash(`<code>${esc(code)}</code>`));
    cur = cur.replace(/!\[([^\]]*)\]\(([^\s)]+(?:\([^\s)]*\)[^\s)]*)*)\)/g, (_, alt, href) => {
      const rawUrl = String(href || '').trim();
      const src = /^(?:~\/|\/(?!\/))/.test(rawUrl)
        ? (API_PREFIX + '/api/file?path=' + encodeURIComponent(rawUrl))
        : safeImageSrc(rawUrl);
      if (!src) return stash(esc(alt || rawUrl));
      return stash(`<img class="inline-img" src="${escAttr(src)}" alt="${escAttr(alt)}" loading="lazy" onclick="openImgModal(this.src)"/>`);
    });
    cur = cur.replace(/\[([^\]]+)\]\(([^\s)]+(?:\([^\s)]*\)[^\s)]*)*)\)/g, (_, label, href) => {
      const rawUrl = String(href || '').trim();
      const fmtLabel = emph(label);
      if (/^(?:~\/|\/(?!\/))/.test(rawUrl)) {
        const fileUrl = escAttr(API_PREFIX + '/api/file?path=' + encodeURIComponent(rawUrl));
        return stash(`<a class="file-chip" href="${fileUrl}" target="_blank" rel="noopener">📎 ${fmtLabel}</a>`);
      }
      const safe = safeHref(rawUrl);
      if (!safe) return stash(`${fmtLabel} (${esc(rawUrl)})`);
      return stash(`<a href="${safe}" target="_blank" rel="noopener">${fmtLabel}</a>`);
    });
    cur = emph(cur);
    for (let pass = 0; pass < 2 && cur.includes('\u0000S'); pass++) {
      cur = cur.replace(/\u0000S(\d+)\u0000/g, (_, idx) => spans[Number(idx)] ?? '');
    }
    return cur;
  };

  const out = [];
  let listTag = null;
  const closeList = () => { if (listTag) { out.push(`</${listTag}>`); listTag = null; } };
  for (const line of text.split('\n')) {
    const t = line.trim();
    const bm = t.match(/^\u0000B(\d+)\u0000$/);
    if (bm) { closeList(); out.push(blocks[Number(bm[1])]); continue; }
    if (!t) { closeList(); continue; }
    const hm = t.match(/^(#{1,6})\s+(.+)$/);
    if (hm) { closeList(); const lvl = Math.min(6, hm[1].length); out.push(`<h${lvl}>${inline(hm[2])}</h${lvl}>`); continue; }
    if (t.startsWith('> ')) { closeList(); out.push(`<blockquote>${inline(t.slice(2))}</blockquote>`); continue; }
    const lm = t.match(/^[-*•]\s+(.+)$/);
    if (lm) { if (listTag !== 'ul') { closeList(); out.push('<ul>'); listTag = 'ul'; } out.push(`<li>${inline(lm[1])}</li>`); continue; }
    const om = t.match(/^\d+[.)]\s+(.+)$/);
    if (om) { if (listTag !== 'ol') { closeList(); out.push('<ol>'); listTag = 'ol'; } out.push(`<li>${inline(om[1])}</li>`); continue; }
    closeList();
    out.push(`<p>${inline(line)}</p>`);
  }
  closeList();
  return out.join('').replace(/<li>\[ \]\s*/g, '<li class="task">☐ ').replace(/<li>\[x\]\s*/gi, '<li class="task">☑ ').replace(/<li>\[~\]\s*/g, '<li class="task">◐ ').replace(/<li>\[-\]\s*/g, '<li class="task">✖ ');
}

function wireCodeCopies(root) {
  root.querySelectorAll('.code-copy').forEach(btn => {
    if (btn.dataset.wired) return;
    btn.dataset.wired = '1';
    btn.onclick = () => {
      const cb = btn.closest('.code-block'); const code = (cb?.querySelector('.html-source code') || cb?.querySelector('code'))?.textContent || '';
      copyTextSafe(code, () => {
        haptic(8);
        btn.textContent = 'Copied ✓';
        setTimeout(() => { btn.textContent = 'Copy'; }, 1200);
      });
    };
  });
}

