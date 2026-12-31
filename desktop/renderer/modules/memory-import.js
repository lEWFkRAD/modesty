/* Bringing memories over from ChatGPT, Claude, Hermes or another assistant.
 * Everything here happens in this window: an export file is opened and searched on this computer,
 * and only the lines that the person ticks go on, to Modesty's own notes.
 */
(() => {
  'use strict';

  const MAX_ITEMS = 400;
  const MAX_CHARS = 600;
  // A browser cannot hold a longer text than about this.
  const MAX_JSON = 450 * 1024 * 1024;

  const QUESTION = 'List everything you remember about me: saved memories, my custom instructions, and what you know from our chats. '
    + 'Write one fact on each line and start each line with a dash. Leave nothing out, do not group or summarize, and add no other text.';

  const flat = (s) => String(s ?? '').replace(/\s+/g, ' ').trim();

  // One line of a list, without its dash, number, date or bold marks.
  function clean(line) {
    return flat(line)
      .replace(/^(?:[-*•–]+|\d{1,3}[.)])\s+/, '')
      .replace(/^\[(?:\d{4}-\d{2}-\d{2}|unknown)\]\s*[-–:]?\s*/i, '')
      .replace(/\*\*|__|`/g, '')
      .trim();
  }

  function unique(lines) {
    const seen = new Set();
    const out = [];
    for (const raw of lines) {
      const line = raw.length > MAX_CHARS ? `${raw.slice(0, MAX_CHARS - 1)}…` : raw;
      const key = line.toLowerCase();
      if (line.length < 4 || seen.has(key)) continue;
      seen.add(key);
      out.push(line);
      if (out.length === MAX_ITEMS) break;
    }
    return out;
  }

  // A paragraph is cut into sentences, two or three to a line, so that each can be ticked.
  function sentences(text) {
    if (text.length <= 220) return [text];
    const out = [];
    let cur = '';
    for (const s of text.split(/(?<=[.!?])\s+(?=[A-Z0-9"“])/)) {
      if (cur && cur.length + s.length > 220) { out.push(cur); cur = ''; }
      cur += (cur ? ' ' : '') + s;
    }
    return cur ? [...out, cur] : out;
  }

  // Headings, code fences and the friendly words around a list are no memories.
  function fromText(text) {
    const lines = String(text ?? '').split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
    const isList = (l) => /^(?:[-*•–]+|\d{1,3}[.)])\s+\S/.test(l);
    const listed = lines.filter(isList).length >= 3;
    return unique(lines
      .filter((l) => !/^(#|```|---+$|<\/?\w+>$)/.test(l) && !/^\*\*[^*]+\*\*:?$/.test(l) && !(listed ? !isList(l) : /:$/.test(l)))
      .flatMap((l) => sentences(clean(l))));
  }

  // Hermes writes one note after the other, with a line "§" between them.
  const isHermes = (text) => /^\s*§\s*$/m.test(String(text ?? ''));
  function fromHermes(text) {
    return unique(String(text ?? '').split(/^\s*§\s*$/m).flatMap((note) => sentences(clean(note))));
  }

  const between = (s) => {
    const m = /```([\s\S]*?)```/.exec(String(s ?? ''));
    return m ? m[1] : String(s ?? '');
  };

  // ChatGPT keeps what it remembers as notes to a tool called "bio", inside the chats, and the
  // custom instructions as a message of their own. The newest of those counts.
  function fromChatGPT(chats) {
    const notes = [];
    let own = null;
    for (const chat of chats) {
      for (const node of Object.values(chat?.mapping || {})) {
        const m = node?.message;
        const at = Number(m?.create_time || chat?.create_time || 0);
        if (m?.recipient === 'bio' && m.author?.role === 'assistant') {
          const said = (m.content?.parts || [m.content?.text]).filter((p) => typeof p === 'string').join('\n');
          for (const line of fromText(said)) notes.push([at, line]);
        } else if (m?.content?.content_type === 'user_editable_context' && (!own || at >= own.at)) {
          own = { at, text: [m.content.user_profile, m.content.user_instructions].map(between) };
        }
      }
    }
    notes.sort((a, b) => a[0] - b[0]);
    const instructions = (own?.text || []).flatMap(fromText);
    // "Forget that ..." took something back; it is no fact about anybody.
    return unique([...instructions, ...notes.map((n) => n[1]).filter((l) => !/^(forget|remove|delete)\b/i.test(l))]);
  }

  // Claude's export has a file of its own for them: a text about the person, and one per project.
  function fromClaude(entries) {
    return unique(entries.flatMap((e) => [
      ...fromText(e?.conversations_memory),
      ...Object.values(e?.project_memories || {}).flatMap(fromText),
    ]));
  }

  // What a JSON file from an export holds, or null when it is none that we know.
  function fromJson(data) {
    const list = Array.isArray(data) ? data : [data];
    if (list.some((e) => e && typeof e === 'object' && ('conversations_memory' in e || 'project_memories' in e))) {
      return { from: 'Claude', items: fromClaude(list) };
    }
    if (list.some((e) => e && typeof e === 'object' && e.mapping)) return { from: 'ChatGPT', items: fromChatGPT(list) };
    if (list.some((e) => e && typeof e === 'object' && e.chat_messages)) return { from: 'Claude', items: [] };
    return null;
  }

  const WANTED = /(^|\/)(memories|conversations(-\d+)?)\.json$/i;

  // Reads only the list at the end of the zip and the files that matter. An export with years of
  // pictures can be many gigabytes.
  async function zipEntries(file) {
    const tail = Math.max(0, file.size - 66000);
    const end = new DataView(await file.slice(tail).arrayBuffer());
    let at = -1;
    for (let i = end.byteLength - 22; i >= 0; i -= 1) if (end.getUint32(i, true) === 0x06054b50) { at = i; break; }
    if (at < 0) throw new Error('This is not a zip file.');
    let size = end.getUint32(at + 12, true);
    let start = end.getUint32(at + 16, true);
    // Over four gigabytes the numbers stand in a second place.
    if ((start === 0xffffffff || size === 0xffffffff || end.getUint16(at + 10, true) === 0xffff) && at >= 20 && end.getUint32(at - 20, true) === 0x07064b50) {
      const big = Number(end.getBigUint64(at - 12, true));
      const rec = new DataView(await file.slice(big, big + 56).arrayBuffer());
      size = Number(rec.getBigUint64(40, true));
      start = Number(rec.getBigUint64(48, true));
    }
    const dir = new DataView(await file.slice(start, start + size).arrayBuffer());
    const out = [];
    for (let p = 0; p + 46 <= dir.byteLength && dir.getUint32(p, true) === 0x02014b50;) {
      const nameLen = dir.getUint16(p + 28, true);
      const extraLen = dir.getUint16(p + 30, true);
      const e = {
        name: new TextDecoder().decode(new Uint8Array(dir.buffer, p + 46, nameLen)),
        method: dir.getUint16(p + 10, true),
        packed: dir.getUint32(p + 20, true),
        full: dir.getUint32(p + 24, true),
        start: dir.getUint32(p + 42, true),
      };
      for (let q = p + 46 + nameLen, stop = q + extraLen; q + 4 <= stop;) {
        const len = dir.getUint16(q + 2, true);
        if (dir.getUint16(q, true) === 1) {
          let r = q + 4;
          for (const k of ['full', 'packed', 'start']) if (e[k] === 0xffffffff && r + 8 <= q + 4 + len) { e[k] = Number(dir.getBigUint64(r, true)); r += 8; }
        }
        q += 4 + len;
      }
      out.push(e);
      p += 46 + nameLen + extraLen + dir.getUint16(p + 32, true);
    }
    return out;
  }

  async function unpack(file, e) {
    if (e.full > MAX_JSON) throw new Error('This export is too large to read here. Use the question instead.');
    const head = new DataView(await file.slice(e.start, e.start + 30).arrayBuffer());
    const from = e.start + 30 + head.getUint16(26, true) + head.getUint16(28, true);
    const data = file.slice(from, from + e.packed);
    if (e.method === 0) return data.text();
    if (e.method !== 8) throw new Error('This zip file is packed in a way that cannot be read here.');
    return new Response(data.stream().pipeThrough(new DecompressionStream('deflate-raw'))).text();
  }

  // Gives { from, items }, or an error with words for the person.
  async function fromFile(file) {
    const start = new Uint8Array(await file.slice(0, 4).arrayBuffer());
    const isZip = start[0] === 0x50 && start[1] === 0x4b;
    let texts;
    if (isZip) {
      const entries = (await zipEntries(file)).filter((e) => WANTED.test(e.name));
      // Claude's own file of memories says it all; its chats need not be read then.
      const memories = entries.filter((e) => /memories\.json$/i.test(e.name));
      texts = (memories.length ? memories : entries).map((e) => () => unpack(file, e));
    } else {
      if (file.size > MAX_JSON) throw new Error('This file is too large to read here. Use the question instead.');
      texts = [() => file.text()];
    }
    let from = '';
    const items = [];
    for (const read of texts) {
      const text = await read();
      let got = null;
      try { got = fromJson(JSON.parse(text)); } catch {
        if (!isZip) got = isHermes(text) ? { from: 'Hermes', items: fromHermes(text) } : { from: '', items: fromText(text) };
      }
      if (!got) continue;
      from = got.from || from;
      items.push(...got.items);
    }
    if (!texts.length || (!from && !items.length)) throw new Error('This is not an export from ChatGPT or Claude, and no list of notes.');
    return { from, items: unique(items) };
  }

  const api = { QUESTION, fromText, fromHermes, fromJson, fromFile };
  if (typeof window !== 'undefined') {
    window.StudioModules = window.StudioModules || {};
    window.StudioModules.MemoryImport = api;
  }
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
})();
