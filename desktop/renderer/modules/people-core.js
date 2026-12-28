/* People, teams and shared projects: how their lists and conversations are put together.
 * Nothing of the page in here, so the tests can run it. The phones do the same in
 * `TalkLayout.kt` and `TalkLayout.swift`; the words are the same too. */
(function (root) {
  'use strict';

  // ── Names in a text ──────────────────────────────────────────────────────

  const isOpening = (c) => /[\s([{"'\u201C\u201E\u2018,:;!?]/.test(c);
  const plain = (s) => String(s ?? '').replace(/\u2019/g, "'").normalize('NFD').replace(/\p{Mn}+/gu, '').toLowerCase();

  /** The name being written behind an "@", right before the cursor. */
  function tagStart(text, cursor = text.length) {
    const before = text.slice(0, cursor);
    const at = before.lastIndexOf('@');
    if (at < 0 || (at > 0 && !isOpening(before[at - 1]))) return null;
    const query = before.slice(at + 1);
    return query.length > 40 || query.includes('\n') ? null : { at, query };
  }

  /** The choices that go with what is written so far, by the start of any word of a name. */
  function tagOffers(start, choices) {
    if (!start) return [];
    const wanted = plain(start.query);
    // Somebody who has written the whole name and goes on does not need the list any more.
    if (start.query.endsWith(' ') && choices.some((c) => plain(c.text.slice(1)) === wanted.trim())) return [];
    return choices.filter((c) => {
      const name = plain(c.name);
      return name.startsWith(wanted) || name.split(' ').some((word) => word.startsWith(wanted));
    });
  }

  const tagNote = (kind) => ({ mine: 'Yours', guest: 'Guest' })[kind] || '';

  /** Where each name stands. A long name comes before a short one inside it. */
  function tagPlaces(text, tags) {
    const found = [];
    const low = text.toLowerCase();
    for (const tag of [...(tags || [])].sort((a, b) => b.text.length - a.text.length)) {
      if (!tag.text) continue;
      const wanted = tag.text.toLowerCase();
      for (let from = low.indexOf(wanted); from >= 0; from = low.indexOf(wanted, from + wanted.length)) {
        const to = from + wanted.length;
        const isOwnWord = (from === 0 || isOpening(text[from - 1])) && (to === text.length || !/[\p{L}\p{N}_]/u.test(text[to]));
        if (isOwnWord && !found.some((f) => from < f.to && f.from < to)) found.push({ from, to, tag });
      }
    }
    return found;
  }

  /** Addresses of pages in what somebody wrote. Nothing else opens with a click. */
  function linkPlaces(text) {
    const out = [];
    for (const hit of text.matchAll(/(?:https?:\/\/|www\.)[^\s<>"]+/gi)) {
      let found = hit[0].replace(/[.,;:!?'\]}]+$/, '');
      const count = (c) => found.split(c).length - 1;
      // A bracket belongs to the address only when it was opened in it.
      while (found.endsWith(')') && count(')') > count('(')) found = found.slice(0, -1).replace(/[.,]+$/, '');
      if (found.replace(/^https?:\/\//i, '').replace(/^[w.]+/i, '').length < 3) continue;
      out.push({ from: hit.index, to: hit.index + found.length, url: /^www\./i.test(found) ? `https://${found}` : found });
    }
    return out;
  }

  /** A message in parts: plain words, addresses, and names that were tagged. */
  function wordParts(text, tags) {
    const links = linkPlaces(text);
    const names = tagPlaces(text, tags).filter((t) => !links.some((l) => t.from < l.to && l.from < t.to));
    const out = [];
    let at = 0;
    for (const place of [...links, ...names].sort((a, b) => a.from - b.from)) {
      if (place.from > at) out.push({ text: text.slice(at, place.from) });
      out.push({ text: text.slice(place.from, place.to), ...(place.url ? { url: place.url } : { tag: place.tag }) });
      at = place.to;
    }
    if (at < text.length) out.push({ text: text.slice(at) });
    return out;
  }

  /** What a Modesty wrote: bold words and code, besides addresses. */
  function markedParts(text) {
    return text.split(/(\*\*[^*\n]+\*\*|`[^`\n]+`)/).flatMap((part) => {
      if (/^\*\*[^*]+\*\*$/.test(part)) return [{ text: part.slice(2, -2), bold: true }];
      if (/^`[^`]+`$/.test(part)) return [{ text: part.slice(1, -1), code: true }];
      return part ? wordParts(part) : [];
    });
  }

  // ── Gaps ─────────────────────────────────────────────────────────────────

  /** Modesty leaves a gap where only the owner knows the answer: "They come on [day]." */
  function gapParts(text) {
    const out = [];
    let rest = String(text ?? '');
    for (;;) {
      const open = rest.indexOf('[');
      const close = open < 0 ? -1 : rest.indexOf(']', open);
      if (close < 0) break;
      const inside = rest.slice(open + 1, close);
      if (!inside || inside.length > 40 || /[[\n]/.test(inside)) {
        out.push({ text: rest.slice(0, open + 1) });
        rest = rest.slice(open + 1);
        continue;
      }
      if (open > 0) out.push({ text: rest.slice(0, open) });
      out.push({ text: inside, gap: true });
      rest = rest.slice(close + 1);
    }
    if (rest) out.push({ text: rest });
    return out;
  }
  const gapsOf = (text) => gapParts(text).filter((p) => p.gap).map((p) => p.text);
  function filled(text, words) {
    let n = 0;
    return gapParts(text).map((p) => (p.gap ? words[n++] || `[${p.text}]` : p.text)).join('');
  }

  // ── Lists ────────────────────────────────────────────────────────────────

  /**
   * The newest first. A team stands where its latest news puts it, also when that news is
   * in one of its projects, and its projects follow right behind it.
   */
  function arrangeRows(list) {
    const ids = new Set(list.map((e) => e.id));
    const inside = list.filter((e) => e.team && ids.has(e.team));
    const newest = (top) => Math.max(top.at, ...inside.filter((e) => e.team === top.id).map((e) => e.at));
    const order = (at) => (a, b) => at(b) - at(a) || (a.id < b.id ? -1 : 1);
    return list.filter((e) => !inside.includes(e)).sort(order(newest)).flatMap((top) => {
      const own = inside.filter((e) => e.team === top.id).sort(order((e) => e.at));
      return [{ entry: top, isInside: false, isLast: !own.length }, ...own.map((entry, i) => ({ entry, isInside: true, isLast: i === own.length - 1 }))];
    });
  }

  const kindOf = (entry) => (entry.type !== 'project' ? 'person' : entry.room ? 'team' : 'project');
  const badgeOf = (entry) => (!entry.unread ? '' : (entry.tagged ? '@ ' : '') + (entry.unread > 99 ? '99+' : entry.unread));
  const WORK = { planning: 'Making a plan', planned: 'The plan is ready', working: 'Working', paused: 'Paused', needs_you: 'Needs you', finished: 'Done' };
  /** How the work of Modesty in a project stands. */
  const workWords = (work) => WORK[work.state] || '';
  /** The same for a list. */
  const workLine = (work) => (!work ? '' : work.state === 'working' ? `Working, ${work.done} of ${work.all} done` : workWords(work));
  /** What stands under a step. */
  /** Without the marks of a list, a title or a piece of code. */
  const bareText = (text) => String(text || '').replace(/`|\*\*|^#+ /gm, '');
  function stepLine(step, steps) {
    const first = (text) => bareText(text).split('\n').map((l) => l.trim()).find(Boolean) || '';
    switch (step.state) {
      case 'working': return (step.doing && root.ModestyOutputMode?.narrateToolPlain(step.doing.tool, step.doing.what)) || 'A helper works on it';
      case 'checking': return 'A second helper checks it';
      case 'done': return first(step.result);
      case 'stuck': return 'Needs you';
      case 'skipped': return 'Left out';
      default: {
        const open = step.needs.filter((name) => steps.some((s) => s.title === name && !['done', 'skipped'].includes(s.state)));
        return open.length ? `After \u201C${open[0]}\u201D${open.length > 1 ? ` and ${open.length - 1} more` : ''}` : '';
      }
    }
  }
  const lineOf = (entry) => (entry.state === 'waiting' && entry.type !== 'project' ? 'Waiting for a yes' : (!entry.unread && !(entry.work?.state === 'finished' && entry.at > entry.work.at) && workLine(entry.work)) || entry.line || '');
  const CARDS = new Set(['message', 'draft', 'connect', 'join', 'project', 'request', 'knock', 'work']);
  /** A kind this version does not know is not shown. */
  const knownCards = (home) => (home?.cards || []).filter((c) => CARDS.has(c.type));
  /** How many chats have something new, and what else waits for a yes. */
  const newsCount = (home) => (home?.list || []).filter((e) => e.unread > 0).length
    + knownCards(home).filter((c) => ['connect', 'join', 'knock'].includes(c.type) || (c.type === 'work' && c.state === 'needs_you')).length;

  // ── A conversation ───────────────────────────────────────────────────────

  const dayOf = (at) => new Date(at * 1000).toDateString();

  /** Puts times in, and marks where somebody starts and stops talking. */
  function arrangeTalk(items) {
    const out = [];
    let before = null;
    for (const item of items) {
      if (before === null || item.at - before > 3600 || dayOf(before) !== dayOf(item.at)) out.push({ id: `time-${item.id}`, at: item.at, kind: 'time' });
      before = item.at;
      const above = out[out.length - 1];
      if (item.kind === 'joined' && above.kind === 'joined') above.names = [...above.names, ...item.names];
      else if (item.kind === 'said' && above.kind === 'said' && above.by === item.by && above.mine === item.mine) {
        above.isLast = false;
        out.push({ ...item, isFirst: false, isLast: true });
      } else out.push(item.kind === 'said' ? { ...item, isFirst: true, isLast: true } : { ...item });
    }
    return out;
  }

  /** "kitchen_plan.png" reads better as "Kitchen plan". */
  function readable(name) {
    const text = String(name ?? '');
    const dot = text.lastIndexOf('.');
    if (dot < 0 || dot === text.length - 1 || text.length - dot > 6 || text.includes(' ')) return text;
    const words = text.slice(0, dot).replace(/[-_]/g, ' ');
    return words.charAt(0).toUpperCase() + words.slice(1);
  }

  function projectLines(p, now = Date.now()) {
    const mineLast = [...p.talk].reverse().find((l) => l.mine && !l.by_modesty && (l.type === 'message' || l.type === 'piece'))?.id;
    const me = p.people.find((x) => x.you)?.id || 'me';
    const guests = new Set(p.people.filter((x) => x.guest).map((x) => x.id));
    const soon = Math.max(Math.floor(now / 1000), p.talk[p.talk.length - 1]?.at || 0);
    const lines = p.talk.map((l) => {
      const said = {
        id: l.id, at: l.at, kind: 'said', by: l.by, name: guests.has(l.by) ? `${l.by_name}, guest` : l.by_name, mine: l.mine,
        text: l.text || '', tags: l.tags || [], status: l.id === mineLast && !p.sending.length ? 'Sent' : '',
      };
      switch (l.type) {
        case 'message': return l.by_modesty ? { ...said, by: `modesty:${l.by}`, modesty: true, name: l.mine ? 'Modesty' : `${l.by_name}'s Modesty`, mine: false } : said;
        case 'request': return l.mine ? { ...said, status: `You asked ${l.who_name || 'someone'}` }
          : { ...said, name: `${l.by_name} asks ${l.who_name === 'You' ? 'you' : l.who_name || 'someone'}` };
        case 'piece': return { ...said, piece: l.piece || null, text: l.piece ? readable(l.piece.name) : 'Something' };
        case 'joined': return { id: l.id, at: l.at, kind: 'joined', names: [l.by_name] };
        case 'left': return { id: l.id, at: l.at, kind: 'note', text: `${l.by_name} left` };
        case 'named': return l.text ? { id: l.id, at: l.at, kind: 'note', text: l.text } : null;
        case 'renamed': return { id: l.id, at: l.at, kind: 'note', text: `Now called ${l.text}` };
        case 'started': return { id: l.id, at: l.at, kind: 'note', text: `${l.by_name} started ${l.text || 'a project'}`, project: p.projects.some((x) => x.id === l.project) ? l.project : null };
        default: return null;
      }
    }).filter(Boolean);
    const going = p.sending.map((s) => ({ id: s.id, at: soon, kind: 'said', by: me, name: '', mine: true, text: s.type === 'piece' ? readable(s.text) : s.text, tags: [], status: 'Sending' }));
    return arrangeTalk([...lines, ...going]);
  }

  function personLines(talk, sending = [], now = Date.now()) {
    const mineLast = [...talk.messages].reverse().find((l) => l.mine)?.id;
    const soon = Math.max(Math.floor(now / 1000), talk.messages[talk.messages.length - 1]?.at || 0);
    return arrangeTalk([
      ...talk.messages.map((l) => ({ id: l.id, at: l.at, kind: 'said', by: l.mine ? 'me' : talk.id, name: talk.name, mine: l.mine, text: l.piece ? readable(l.piece.name) : l.text, piece: l.piece || null, tags: [], status: l.id === mineLast && !sending.length ? 'Sent' : '' })),
      ...sending.map((text, i) => ({ id: `sending-${i}`, at: soon, kind: 'said', by: 'me', name: '', mine: true, text, tags: [], status: 'Sending' })),
    ]);
  }

  // ── Words ────────────────────────────────────────────────────────────────

  const namesOf = (names) => (names.length < 2 ? names.join('') : `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`);

  function whoIsIn(p) {
    if (p.state !== 'active') return '';
    const others = p.people.filter((x) => !x.you && x.joined).map((x) => x.name);
    if (!others.length) return 'Only you so far';
    if (p.room) return `Team, ${others.length + 1} people`;
    return namesOf(['You', ...others.slice(0, 3), ...(others.length > 3 ? [`${others.length - 3} more`] : [])]);
  }

  /** What stands under a name, when there is something to say. */
  function lineAbout(p, person, canRename = false) {
    if (person.you && canRename) return `Others see you as ${person.name}`;
    if (!person.joined) return 'Asked';
    if (person.guest) return 'Guest, came with the link';
    if (person.you ? p.mine : person.name === p.host_name) return p.room ? 'Started the team' : 'Started it';
    return '';
  }

  const clock = (at) => new Date(at * 1000).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  /** When, for a list: the time today, then the day. */
  function listTime(at, now = Date.now()) {
    const start = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
    const then = new Date(at * 1000);
    const days = Math.round((start(new Date(now)) - start(then)) / 86400000);
    if (days <= 0) return clock(at);
    if (days === 1) return 'Yesterday';
    if (days < 7) return then.toLocaleDateString([], { weekday: 'short' });
    return then.toLocaleDateString([], { day: 'numeric', month: 'short' });
  }
  /** How long ago, for what waits for an answer. */
  function shortTime(at, now = Date.now()) {
    const minutes = Math.floor((now - at * 1000) / 60000);
    return minutes < 1 ? 'now' : minutes < 60 ? `${minutes} min` : listTime(at, now);
  }
  /** Day and time, for the line inside a conversation. */
  const lineTime = (at, now = Date.now()) => (dayOf(at) === new Date(now).toDateString() ? `Today ${clock(at)}` : `${listTime(at, now)} ${clock(at)}`);

  const SYMBOLS = {
    Home: 'house home family flat apartment', Soccer: 'soccer football', Basketball: 'basketball', Baseball: 'baseball softball', Tennis: 'tennis',
    Running: 'running runners marathon gym fitness', School: 'school class teachers parents study homework', Briefcase: 'office work firm company business clients',
    Cart: 'shop store market', Leaf: 'garden yard farm', Plane: 'trip travel vacation holiday holidays', Music: 'band music choir song songs', Book: 'book books reading',
    Games: 'game games gaming', Paw: 'dog dogs cat cats pet pets', Kitchen: 'kitchen cooking dinner food recipes', Car: 'car cars', Gift: 'birthday party wedding',
    CameraFull: 'photo photos pictures', Money: 'money taxes tax budget',
  };
  /** A picture for a team or a project, guessed from its name. */
  function symbolFor(title, isTeam) {
    for (const word of String(title ?? '').toLowerCase().split(/[^\p{L}]+/u)) {
      if (!word) continue;
      const hit = Object.keys(SYMBOLS).find((k) => SYMBOLS[k].split(' ').includes(word));
      if (hit) return hit;
    }
    return isTeam ? 'People' : 'Stack';
  }

  const COLOURS = ['#f2c76b', '#8fd1c2', '#baa6f5', '#a6c7f7', '#f5b3a8', '#b8d98c'];
  /** The same colour for somebody everywhere, on the phones too. */
  function colourOf(id) {
    let sum = 7;
    for (let i = 0; i < id.length; i++) sum = (sum * 31 + id.charCodeAt(i)) & 0xffff;
    return COLOURS[sum % COLOURS.length];
  }

  // ── Links ────────────────────────────────────────────────────────────────

  /** Finds the link in whatever was pasted: people copy the words around it too. */
  function findLink(text) {
    const sealed = String(text ?? '').match(/https?:\/\/[^\s/]+\/join\/[^\s#]+#[A-Za-z0-9_-]{16,}(\.[A-Za-z0-9_-]+)?/);
    // Only the computer can open the link of a team and say where it leads.
    if (sealed) return { raw: sealed[0], name: '', project: '', isTeam: false, isSealed: true };
    const plainLink = String(text ?? '').match(/modesty:\/\/peer\?[^\s]*/i);
    if (!plainLink) return null;
    const query = new URLSearchParams(plainLink[0].slice(plainLink[0].indexOf('?') + 1));
    const said = (key) => (query.get(key) || '').trim().slice(0, 60);
    return { raw: String(text), name: said('name') || 'Someone', project: said('project'), isTeam: query.get('team') === '1', isSealed: false };
  }
  /** The part a person can read. The rest is the key, which nobody should read out. */
  const shortLink = (link) => String(link).split('#')[0].replace(/^[a-z]+:\/\//i, '');
  const HOW_TO = 'Copy this whole message. Then open Modesty, go to Chats, then New, and \u201CI got a link\u201D.';
  function linkMessage(link, title, once, myName) {
    if (!title) return `${myName} wants to connect with you in Modesty.\n\n${HOW_TO}\n\n${link}`;
    return once ? `${myName} invites you to \u201C${title}\u201D in Modesty.\n\n${HOW_TO}\n\n${link}` : `Come in to \u201C${title}\u201D: ${link}`;
  }

  const api = {
    tagStart, tagOffers, tagNote, tagPlaces, linkPlaces, wordParts, markedParts, gapParts, gapsOf, filled, arrangeRows, kindOf, badgeOf, workWords, workLine, bareText, stepLine, lineOf, knownCards, newsCount,
    arrangeTalk, readable, projectLines, personLines, namesOf, whoIsIn, lineAbout, clock, listTime, shortTime, lineTime, symbolFor, colourOf, findLink, shortLink, linkMessage,
  };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  if (typeof window === 'undefined') return;
  root.StudioModules = root.StudioModules || {};
  root.StudioModules.PeopleCore = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
