/* People, teams and shared projects: what the gateway tells about them (/api/people), kept
 * in one place for every part of the window that shows it, and everything the owner can do. */
(function () {
  'use strict';
  if (typeof window === 'undefined' || typeof document === 'undefined') return;
  const SM = window.StudioModules = window.StudioModules || {};
  const Core = SM.PeopleCore;

  const LATER = 'modesty_people_later';
  const DRAFT = 'modesty_people_draft.';
  let host = null;
  let base = null;
  let last = '';
  let asking = null;

  const board = {
    /** Null until the first answer. */
    home: null,
    /** The gateway is older than people, or they are switched off. Then nothing of this is shown. */
    isMissing: false,
    problem: '',
    /** What each page showed last, so that it is there at once the next time. */
    talks: new Map(),
    projects: new Map(),
    later: new Set(),
  };

  function init(studioHost) {
    host = studioHost;
    try { board.later = new Set(JSON.parse(localStorage.getItem(LATER) || '[]')); } catch { board.later = new Set(); }
  }

  /** The answer, or in plain words what went wrong. */
  async function ask(path, method = 'GET', body) {
    let res;
    try {
      res = await host.apiFetch(path, method === 'GET' ? undefined : { method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body || {}) });
    } catch {
      return { status: 0, json: null, error: 'Modesty does not answer. Is it running?' };
    }
    const text = await res.text().catch(() => '');
    let json = null;
    try { json = text ? JSON.parse(text) : {}; } catch {}
    if (res.ok && json && json.ok !== false) return { status: res.status, json, error: '' };
    return { status: res.status, json: null, error: json?.error || json?.message || 'That did not work. Try it again.' };
  }
  const post = async (path, body) => (await ask(path, 'POST', body)).error;

  const seg = encodeURIComponent;
  const personPath = (id) => `/api/people/with/${seg(id)}`;
  const projectPath = (id) => `/api/people/projects/${seg(id)}`;

  /** Asks for the list again. Two calls at once share one answer. */
  function refresh() {
    asking ??= load().finally(() => { asking = null; });
    return asking;
  }

  async function load() {
    const here = host.getApi();
    if (here !== base) {
      base = here;
      last = '';
      Object.assign(board, { home: null, isMissing: false, problem: '' });
      board.talks.clear();
      board.projects.clear();
      SM.PeopleParts?.forgetPictures?.();
      changed();
    }
    const answer = await ask('/api/people');
    if (answer.json) {
      const text = JSON.stringify(answer.json);
      const wasQuiet = !board.isMissing && !board.problem;
      board.isMissing = false;
      board.problem = '';
      if (text === last && wasQuiet) return;
      last = text;
      board.home = answer.json;
      const known = new Set((answer.json.cards || []).map((c) => c.id));
      if ([...board.later].some((id) => !known.has(id))) keepLater([...board.later].filter((id) => known.has(id)));
      changed();
    } else if (answer.status === 404 || answer.status === 403) {
      if (!board.isMissing) { board.isMissing = true; board.home = null; last = ''; changed(); }
    } else if (board.problem !== answer.error) {
      board.problem = answer.error;
      changed();
    }
  }

  const changed = () => host.emit('people:changed');

  function keepLater(ids) {
    board.later = new Set(ids);
    try { localStorage.setItem(LATER, JSON.stringify([...board.later])); } catch {}
  }
  const putOff = (card) => { keepLater([...board.later, card.id]); changed(); };

  const entry = (id) => (board.home?.list || []).find((e) => e.id === id);
  const cards = () => Core.knownCards(board.home);
  /** What the chat shows: everything that was not put off. */
  const waiting = () => cards().filter((c) => !board.later.has(c.id));

  /** What was typed and not sent, kept for each person and project. */
  const draft = (id) => { try { return localStorage.getItem(DRAFT + id) || ''; } catch { return ''; } };
  function keepDraft(id, words) {
    try { if (words) localStorage.setItem(DRAFT + id, words); else localStorage.removeItem(DRAFT + id); } catch {}
  }

  // Answering a card. Each gives back an empty text, or what went wrong.

  const approve = (message, text) => post(`/api/peers/messages/${seg(message)}/approve`, text == null ? {} : { body: text });
  const reject = (message) => post(`/api/peers/messages/${seg(message)}/reject`);
  const finish = (draftId, body) => post(`/api/people/projects/drafts/${seg(draftId)}`, body);
  const whoOf = (card) => card.title || card.name || 'them';

  async function send(card, text) {
    let failed = '';
    if (card.type === 'message' && card.answer) failed = await approve(card.answer.id, text);
    else if (card.type === 'message') failed = await post(personPath(card.person), { text: text || '' });
    else if (card.project) failed = await finish(card.draft, text == null ? { send: true } : { send: true, text });
    else failed = await approve(card.draft, text);
    if (!failed) {
      host.showToast(`Sent to ${whoOf(card)}`);
      if (card.type === 'message') await post(`${personPath(card.person)}/read`, { up_to: card.up_to || card.id.replace(/^message-/, '') });
    }
    await refresh();
    return failed;
  }

  async function throwAway(card) {
    const failed = card.project ? await finish(card.draft, { send: false }) : await reject(card.draft);
    await refresh();
    return failed;
  }

  async function answer(card, yes) {
    let failed = '';
    let said = '';
    const name = card.name || 'They';
    if (card.type === 'connect') {
      const path = `/api/peers/${seg(card.person)}`;
      failed = yes ? await post(`${path}/approve`) : (await ask(path, 'DELETE')).error;
      if (yes) said = `You and ${card.name || 'they'} are connected`;
    } else if (card.type === 'join') {
      failed = await post(`${projectPath(card.project)}/answer`, { yes });
      if (yes) said = `You're in ${card.title || 'the project'}`;
    } else if (card.type === 'knock') {
      failed = await post(`${projectPath(card.project)}/knocks/${seg(card.person)}`, { yes });
      if (yes) said = `${name} came in`;
    } else if (card.type === 'request') {
      failed = await post(`${projectPath(card.project)}/requests/${seg(card.request)}`, { state: yes ? 'done' : 'declined' });
      said = `${name} can see your answer`;
    }
    if (!failed && said) host.showToast(said);
    await refresh();
    return failed;
  }

  SM.PeopleBoard = Object.assign(board, { init, ask, post, refresh, putOff, entry, cards, waiting, draft, keepDraft, approve, reject, finish, send, throwAway, answer, whoOf, personPath, projectPath, seg });
})();
