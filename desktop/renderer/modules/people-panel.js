/* People, teams and shared projects: the pages. A front page with what waits and every
 * chat, a page for one person, and one for a team or a project. What the rest of the
 * window needs is in `StudioModules.People` at the end. */
(function () {
  'use strict';
  if (typeof window === 'undefined' || typeof document === 'undefined') return;
  const SM = window.StudioModules = window.StudioModules || {};
  const Core = SM.PeopleCore;
  const board = SM.PeopleBoard;
  const Sheets = SM.PeopleSheets;
  const { h, sync, icon, face, badge, faceOf, key, plainKey, problem, quiet, field, menu, talkLine, paleLine, talkBox, readyFile, base64, isPicture, pictureOf, pictureNow, fileLine } = SM.PeopleParts;

  let host = null;
  let root = null;
  /** The way here: what "back" goes back through. Empty on the front page. */
  let way = [];
  let page = null;
  let isLate = { list: 0, page: 0 };

  const route = () => way[way.length - 1] || null;
  const isHere = () => document.body.dataset.activeView === 'people';
  /** Somebody looks at it. Only then something counts as read. */
  const isSeen = () => isHere() && !document.hidden && document.hasFocus();

  // ── Going somewhere ──────────────────────────────────────────────────────

  /** From inside People: "back" comes back here. */
  function go(next) {
    if (!next) return;
    const now = route();
    if (!isHere()) way = [];
    if (now?.id !== next.id || !isHere()) way = [...way, next];
    show();
  }
  /** From anywhere else in the window. */
  function open(next) {
    way = next?.id ? [{ kind: next.kind, id: next.id }] : [];
    show();
  }
  function back() {
    way = way.slice(0, -1);
    show();
  }
  /** Out of something that is over, unless the owner is elsewhere by now. */
  function leftOf(id) {
    way = way.filter((r) => r.id !== id);
    if (isHere()) show();
  }

  function show() {
    const now = route();
    if (page?.id !== (now?.id || '')) {
      page = !now ? frontPage() : now.kind === 'person' ? personPage(now.id) : groupPage(now.id);
      root.replaceChildren(page.el);
    }
    if (!isHere()) host.switchView('people');
    mark();
    page.draw();
    isLate.page = 0;
    beat();
    if (page.focus) requestAnimationFrame(() => page?.focus?.());
  }

  function mark() {
    const now = isHere() ? route() : null;
    if (now) document.body.dataset.peopleOpen = `${now.kind}:${now.id}`;
    else delete document.body.dataset.peopleOpen;
  }

  // ── Asking again ─────────────────────────────────────────────────────────

  function beat() {
    const now = Date.now();
    if (now >= isLate.list) {
      isLate.list = now + (board.isMissing ? 60000 : document.hidden ? 30000 : isHere() ? 3000 : 8000);
      board.refresh();
    }
    if (isHere() && !document.hidden && page?.load && now >= isLate.page) {
      isLate.page = now + 2000;
      page.load();
    }
  }
  function lookNow() {
    isLate = { list: 0, page: 0 };
    beat();
  }

  // ── Parts of a page ──────────────────────────────────────────────────────

  /** Keeps what looks the same, so that nothing flickers and nothing typed is lost. */
  function keeper() {
    let kept = new Map();
    return {
      make(items) {
        const next = new Map();
        const all = items.filter(Boolean).map(([id, what, build]) => {
          const old = kept.get(id);
          const sig = JSON.stringify(what);
          const one = old?.sig === sig ? old : { sig, el: build() };
          next.set(id, one);
          return one.el;
        });
        kept = next;
        return all;
      },
    };
  }

  const note = (title, words, ...keys) => h('div.people-note', null, h('h3', null, title), h('p', null, words), keys.length > 0 && h('div.people-keys', null, keys));
  const plusRow = (words, act) => h('button.people-plus', { onclick: act }, icon('Plus', 18), h('span', null, words));
  const news = (entry) => (entry.unread > 0 ? h('b.people-news', { 'aria-label': `${entry.unread} new` }, Core.badgeOf(entry)) : null);

  function chatRow(entry, { isInside = false, isNew = entry.unread > 0, size = 34 } = {}) {
    return h(`button.people-row${isInside ? '.is-inside' : ''}${isNew ? '.is-new' : ''}`, { onclick: () => go({ kind: Core.kindOf(entry), id: entry.id }) },
      faceOf(entry, size),
      h('span.people-row-main', null, h('span.people-row-top', null, h('strong', null, entry.name), h('time', null, Core.listTime(entry.at))), h('span.people-row-line', null, h('span', null, Core.lineOf(entry)), news(entry))));
  }

  /** The conversation: starts at its end, and stays there while somebody is at the end. */
  function talkArea() {
    const inside = h('div.people-talk');
    const el = h('div.people-scroll', { tabindex: '-1' }, inside);
    const keep = keeper();
    let atEnd = true;
    let put = 0;
    const toEnd = () => { atEnd = true; el.scrollTop = el.scrollHeight; put = el.scrollTop; };
    // Where this put it is no wish to stay there: the box below may only just have come.
    el.addEventListener('scroll', () => { atEnd = el.scrollHeight - el.scrollTop - el.clientHeight < 60 || (atEnd && el.scrollTop === put); }, { passive: true });
    const sizes = new ResizeObserver(() => { if (atEnd) toEnd(); });
    sizes.observe(el);
    sizes.observe(inside);
    return {
      el,
      draw(items) {
        sync(inside, keep.make(items));
        if (atEnd) toEnd();
      },
      toEnd,
    };
  }

  function headOf({ mark: facePart, title, note: line, actions }) {
    return h('header.people-head', null, plainKey('Back', 'Back', back), facePart, h('div.people-head-main', null, h('h2', null, title), line && h('small', null, line)), actions);
  }

  // ── The front page ───────────────────────────────────────────────────────

  function frontPage() {
    const cards = h('div.people-cards');
    const rows = h('div.people-rows');
    const slot = h('div.people-slot');
    const keepCards = keeper();
    const keepRows = keeper();
    const start = h('button.people-key.btn-primary', { onclick: () => menu(start, Sheets.newChoices()) }, 'New');
    const el = h('div.people-page.is-front', null, h('header.people-head', null, h('div.people-head-main', null, h('h2', null, 'People')), start), h('div.people-scroll', null, h('div.people-front', null, slot, cards, rows)));
    return {
      id: '',
      el,
      draw() {
        const home = board.home;
        start.disabled = !home;
        const wrong = board.isMissing ? 'This Modesty is too old for People. Update it first.' : board.problem;
        sync(slot, wrong ? [problem(wrong)] : home ? [] : [quiet('One moment')]);
        // Who wants in stays until there is an answer. Everything else can be put off.
        const all = board.isMissing ? [] : board.cards().filter((c) => ['connect', 'join', 'knock'].includes(c.type) || !board.later.has(c.id));
        // What Modesty finished waits for nothing. Its row says so, and stands out until the owner looked.
        const isDone = (c) => c.type === 'work' && c.state === 'finished';
        const waiting = all.filter((c) => !isDone(c));
        const fresh = new Set(all.filter(isDone).map((c) => c.project));
        sync(cards, keepCards.make([...waiting.map((card) => [card.id, card, () => SM.PeopleCards.cardView(card)]),
          // Only next to the open list of chats, which says the rest already.
          home?.list.length > 0 && !waiting.length && ['calm', 0, () => h('div.people-calm', null, note('Nothing waits for you', 'Pick a chat on the left, or start something new.'))]]));
        const list = (home?.list || []).filter((e) => e.state !== 'asks');
        sync(rows, keepRows.make([
          ...Core.arrangeRows(list).map(({ entry, isInside }) => [entry.id, [entry, isInside, Core.listTime(entry.at), fresh.has(entry.id)], () => chatRow(entry, { isInside, isNew: entry.unread > 0 || fresh.has(entry.id) })]),
          home && !list.length && ['none', 0, () => note('Nobody here yet', 'Your family, a club, the office: one chat for everybody, and all your projects inside.',
            key('New team', () => Sheets.start('team'), { main: true }), key('Invite someone', () => Sheets.invite(null)), key('I got a link', Sheets.paste))],
        ]));
      },
    };
  }

  // ── One person ───────────────────────────────────────────────────────────

  function personPage(id) {
    const area = talkArea();
    const head = h('div');
    const slot = h('div.people-slot.is-foot');
    const foot = h('div');
    const el = h('div.people-page', null, head, h('div.people-main', null, area.el, slot, foot));
    const sending = [];
    let talk = board.talks.get(id) || null;
    let box = null;
    let wrong = '';
    // Stays until the next try: the page asks the computer again and again.
    let fileWrong = '';
    let uploading = '';
    let readTo = '';
    const nameNow = () => talk?.name || board.entry(id)?.name || '';

    async function load() {
      const answer = await board.ask(board.personPath(id));
      if (!answer.json) {
        if (answer.status === 404 && talk) { leftOf(id); return; }
        if (!talk) wrong = answer.error;
      } else {
        talk = answer.json;
        board.talks.set(id, talk);
        if (!sending.length) wrong = '';
        if (talk.up_to && talk.up_to !== readTo && isSeen()) {
          if (!await board.post(`${board.personPath(id)}/read`, { up_to: talk.up_to })) readTo = talk.up_to;
          board.refresh();
        }
      }
      draw();
    }
    async function finish(work) {
      const failed = await work;
      await load();
      board.refresh();
      return failed;
    }
    async function send(text) {
      sending.push(text);
      area.toEnd();
      draw();
      const failed = await board.post(board.personPath(id), { text });
      await load();
      sending.splice(sending.indexOf(text), 1);
      wrong = failed;
      draw();
      return failed;
    }
    async function files(list) {
      if (talk?.state !== 'active') return;
      if (!talk.files) { host.showToast('Your computer needs an update to send files to one person.', 'warn'); return; }
      for (const file of list) {
        const ready = await readyFile(file);
        fileWrong = ready.error || '';
        if (ready.error) { draw(); continue; }
        uploading = Core.readable(ready.name);
        area.toEnd();
        draw();
        fileWrong = await board.post(`${board.personPath(id)}/pieces`, { name: ready.name, data: await base64(ready.blob) }) || '';
        uploading = '';
        await load();
      }
    }
    const pick = (accept) => {
      const input = h('input', { type: 'file', accept, multiple: true, onchange: () => files([...input.files]) });
      input.click();
    };
    const additions = () => [
      { text: 'A photo', icon: 'Photo', act: () => pick('image/*') },
      { text: 'A file', icon: 'File', act: () => pick('') },
    ];
    const pale = (ready, words) => paleLine(ready.text, words, {
      send: async () => { wrong = await finish(board.approve(ready.id)); draw(); },
      change: () => Sheets.change({ who: nameNow(), text: ready.text, send: (text) => finish(board.approve(ready.id, text)), drop: () => finish(board.reject(ready.id)) }),
    });

    function draw() {
      const name = nameNow();
      sync(head, keepHead.make([['head', [name, talk?.state], () => headOf({
        mark: face(id, name, 34), title: name, note: talk?.state === 'waiting' && 'Has not said yes yet',
        actions: talk && plainKey('Info', `About ${name}`, () => Sheets.aboutPerson(talk, { reload: load, left: () => leftOf(id) })),
      })]]));
      const lines = talk ? Core.personLines(talk, sending) : [];
      area.draw([
        !talk && !wrong && ['wait', 0, () => quiet('One moment')],
        talk && !lines.length && !uploading && ['hello', name, () => note('Say hello', `Only you and ${name} see what you write here.`)],
        ...lines.map((l) => [l.id, l, () => talkLine(l)]),
        uploading && ['uploading', uploading, () => talkLine({ id: 'uploading', kind: 'said', by: 'me', name: '', mine: true, text: uploading, tags: [], status: 'Sending', isFirst: true, isLast: true })],
        talk?.answer && [talk.answer.id, talk.answer, () => pale(talk.answer, 'Modesty\u2019s idea.')],
        ...(talk?.drafts || []).map((d) => [d.id, d, () => pale(d, 'Not sent yet.')]),
      ]);
      sync(slot, wrong || fileWrong ? [problem(wrong || fileWrong)] : []);
      // An older computer sends one person words only: then there is no plus key.
      if (talk?.state === 'active' && !box) box = talkBox({ hint: `Message ${name}`, id, add: talk.files ? additions : undefined, send, files });
      sync(foot, talk?.state === 'active' ? [box.el] : []);
    }
    const keepHead = keeper();
    return { id, el, draw, load, focus: () => box?.focus(), files };
  }

  // ── A team or a project ──────────────────────────────────────────────────

  function groupPage(id) {
    const path = board.projectPath(id);
    const area = talkArea();
    const head = h('div');
    const tabs = h('div.people-tabs', { role: 'tablist' });
    const next = h('div.people-nextslot');
    const slot = h('div.people-slot.is-foot');
    const foot = h('div');
    const side = h('aside.people-side');
    const el = h('div.people-page.is-group', { 'data-tab': 'chat' }, head, tabs, next, h('div.people-cols', null, h('div.people-main', null, area.el, slot, foot), side));
    /** To-dos that Modesty works on stand on the page of the work already. */
    const isStep = (t) => p.work?.steps.some((s) => s.id === t.id) === true;
    const keepHead = keeper();
    const keepTabs = keeper();
    const keepNext = keeper();
    const parts = [todoPart(), projectsPart(), piecesPart(), membersPart()];
    const work = SM.PeopleWork.workPart({ id, keeper, host, post });
    /** Opens at the work, or at the chat when somebody wrote. After that it stays where the owner goes. */
    let isPlaced = false;
    const sending = [];
    let p = board.projects.get(id) || null;
    let box = null;
    let wrong = '';
    let uploading = '';
    let readTo = -1;
    let isGone = false;

    async function load() {
      const answer = await board.ask(path);
      if (!answer.json) {
        // Removed, or ended by the one who started it.
        if (answer.status === 404 && p && !isGone) { isGone = true; board.projects.delete(id); if (route()?.id === id) host.showToast(`${p.title} has ended`); leftOf(id); board.refresh(); return; }
        if (!p) wrong = answer.error;
      } else {
        if (!p) wrong = '';
        p = answer.json;
        board.projects.set(id, p);
        if (p.up_to > readTo && p.state === 'active' && isSeen()) {
          if (p.unread > 0) {
            if (!await board.post(`${path}/read`, { up_to: p.up_to })) readTo = p.up_to;
            board.refresh();
          } else readTo = p.up_to;
        }
      }
      draw();
    }
    async function post(rest, body) {
      const failed = await board.post(path + rest, body);
      await load();
      return failed;
    }
    /** The same, for keys without a place of their own to say what went wrong. */
    async function tell(work) {
      wrong = await work;
      draw();
      return wrong;
    }
    async function finish(draft, body) {
      const failed = await board.finish(draft, body);
      await load();
      board.refresh();
      return failed;
    }
    async function send(text) {
      sending.push(text);
      area.toEnd();
      draw();
      const failed = await post('/messages', { text });
      sending.splice(sending.indexOf(text), 1);
      wrong = failed;
      draw();
      return failed;
    }
    async function files(list) {
      if (p?.state !== 'active') return;
      setTab('chat');
      for (const file of list) {
        const ready = await readyFile(file);
        if (ready.error) { await tell(ready.error); continue; }
        uploading = Core.readable(ready.name);
        area.toEnd();
        draw();
        const failed = await board.post(`${path}/pieces`, { name: ready.name, data: await base64(ready.blob) });
        uploading = '';
        await load();
        await tell(failed);
      }
    }
    const pick = (accept) => {
      const input = h('input', { type: 'file', accept, multiple: true, onchange: () => files([...input.files]) });
      input.click();
    };
    const setTodo = (todo, body) => tell(post(`/todos/${board.seg(todo.id)}`, body));
    async function takeOut(person) {
      const failed = await post(`/people/${board.seg(person.id)}/remove`);
      if (!failed) host.showToast(`${person.name} is out`);
      return failed;
    }
    const me = () => p?.people.find((x) => x.you)?.id;
    const canInvite = () => p.link === true || (p.may_invite ?? p.mine);
    /** Only somebody the owner is connected with can be written to: not everybody in a team is. */
    const canWrite = (person) => !person.you && board.entry(person.id)?.state === 'active';
    const entry = () => board.entry(id);

    function additions() {
      const canTag = (p.can_tag || []).length > 0;
      return [
        { text: 'A photo', icon: 'Photo', act: () => pick('image/*') },
        { text: 'A file', icon: 'File', act: () => pick('') },
        canTag && { text: 'Tag someone', icon: 'At', act: () => box.write('@') },
        { text: p.room ? 'Ask Modesty about this team' : 'Ask Modesty about this project', icon: 'Bubble', act: () => box.write(box.text.value.trim() ? '' : canTag ? '@Modesty ' : 'Modesty, ') },
      ];
    }
    function setTab(tab) { isPlaced = true; el.dataset.tab = tab; drawTabs(); }
    async function handOver(t) {
      const failed = await tell(post(`/work/steps/${board.seg(t.id)}`, { what: 'take', text: t.text }));
      if (!failed) setTab('work');
    }

    // What stands beside the chat. Each part is made once and then only changed.

    function part(name, title) {
      const list = h('div.people-list');
      return { name, list, el: h('section.people-part', { 'data-part': name }, h('h3', null, title), list), keep: keeper() };
    }

    function todoPart() {
      const one = part('todo', 'To do');
      const open = h('div');
      const done = h('div');
      const keepDone = keeper();
      let showsDone = false;
      const add = field('Add something', '', { onenter: save });
      const toggle = h('button.people-link', { onclick: () => { showsDone = !showsDone; one.draw(); } });
      async function save() {
        const text = add.value.trim();
        if (!text) return;
        add.value = '';
        // Nothing typed may get lost.
        if (await tell(post('/todos', { text }))) add.value ||= text;
      }
      const todoRow = (t) => {
        const who = h(`button.people-who${t.who ? '' : '.is-open'}`, { 'aria-label': `Who does ${t.text}: ${t.who_name || 'nobody yet'}`, onclick: () => menu(who, [
          ...p.people.filter((x) => x.joined).map((x) => ({ text: x.you ? 'I do it' : `${x.name} does it`, act: () => setTodo(t, { who: x.id }) })),
          p.can_work && p.work?.state !== 'planning' && { text: 'Modesty does it', act: () => handOver(t) },
          t.who && { text: 'Nobody yet', act: () => setTodo(t, { who: '' }) },
          { text: 'Take it off the list', act: () => setTodo(t, { removed: true }) },
        ]) }, t.who_name || 'Who?');
        const tick = h('button.people-todo-tick', { role: 'checkbox', 'aria-checked': String(t.done), onclick: () => { tick.setAttribute('aria-checked', String(!t.done)); setTodo(t, { done: !t.done }); } },
          h('i.people-tick', { 'aria-hidden': 'true' }, icon('Check', 14)), h('span', null, t.text));
        return h(`div.people-todo${t.done ? '.is-done' : ''}`, null, tick, who);
      };
      one.list.append(open, h('div.people-add', null, icon('Plus', 18), add), toggle, done);
      one.draw = () => {
        const all = (p.todos || []).filter((t) => !isStep(t));
        const finished = all.filter((t) => t.done);
        const people = [p.can_work, p.work?.state === 'planning', ...p.people.map((x) => [x.id, x.joined])];
        // A team shows its own list only when there is one.
        one.el.hidden = p.room && !all.length;
        one.el.firstChild.textContent = p.room ? 'For the whole team' : 'To do';
        sync(open, one.keep.make(all.filter((t) => !t.done).map((t) => [t.id, [t, people], () => todoRow(t)])));
        toggle.hidden = !finished.length;
        toggle.textContent = showsDone ? 'Hide what\u2019s done' : 'Show what\u2019s done';
        sync(done, showsDone ? keepDone.make(finished.map((t) => [t.id, [t, people], () => todoRow(t)])) : []);
      };
      return one;
    }

    function projectsPart() {
      const one = part('projects', 'Projects');
      one.draw = () => {
        one.el.hidden = !p.room;
        if (!p.room) return;
        sync(one.list, one.keep.make([
          ['new', 0, () => plusRow('New project', () => Sheets.start('project', id))],
          ...(p.starting || []).map((name) => [`starting-${name}`, name, () => h('div.people-row.is-waiting', null, badge(name, name, false, null, 34), h('span.people-row-main', null, h('strong', null, name), h('span.people-row-line', null, 'On its way')))]),
          ...(p.projects || []).map((e) => [e.id, [e, Core.listTime(e.at)], () => chatRow({ ...e, type: 'project' })]),
        ]));
      };
      return one;
    }

    function piecesPart() {
      const one = part('photos', 'Photos and files');
      const shots = h('div.people-shots');
      const names = h('div');
      const keepNames = keeper();
      one.list.append(plusRow('Add a photo or a file', () => pick('')), shots, names);
      one.draw = () => {
        const all = p.pieces || [];
        one.el.hidden = p.room && !all.length;
        const looks = all.filter((x) => isPicture(x) && x.path);
        sync(shots, one.keep.make(looks.map((x) => [x.id, x, () => pictureOf(x, 'people-thumb')])));
        // A page somebody else made runs only when it is opened, never by itself.
        sync(names, keepNames.make([
          ...all.filter((x) => !looks.includes(x)).map((x) => [x.id, x, () => fileLine(x)]),
          !all.length && ['none', 0, () => quiet('What you share in the chat shows here too.')],
        ]));
      };
      return one;
    }

    function membersPart() {
      const one = part('people', 'People');
      one.draw = () => {
        sync(one.list, one.keep.make([
          canInvite() && ['invite', 0, () => plusRow('Invite people', () => Sheets.invite(p))],
          ...p.people.map((x) => {
            const isKnown = canWrite(x);
            // People come into a team and leave it, not one of its projects.
            const canTakeOut = p.mine && p.link === true && !p.team && !x.you;
            const canRename = x.you && Sheets.canRename();
            const line = Core.lineAbout(p, x, canRename);
            return [x.id, [x, isKnown, canTakeOut, line], () => {
              const inside = [face(x.id, x.name, 34), h('span.people-row-main', null, h('strong', null, x.you ? 'You' : x.name), line && h('span.people-row-line', null, line)), isKnown && icon('Bubble', 16), canRename && h('span.people-row-act', null, 'Change')];
              if (canRename) return h('button.people-row', { title: 'Change your name', onclick: () => Sheets.myName(load) }, inside);
              if (canTakeOut) return h('button.people-row', { title: 'Show what you can do', onclick: () => Sheets.member(p, x, { canWrite: isKnown, takeOut }) }, inside);
              return isKnown ? h('button.people-row', { title: 'Open your chat', onclick: () => go({ kind: 'person', id: x.id }) }, inside) : h('div.people-row', null, inside);
            }];
          }),
        ]));
      };
      return one;
    }

    // Drawing it all

    function drawTabs() {
      const open = (p?.todos || []).filter((t) => !t.done && !isStep(t)).length;
      const stuck = (p?.work?.steps || []).filter((s) => s.state === 'stuck').length;
      const all = p?.state !== 'active' ? [] : p.room ? [['chat', 'Chat'], ['projects', 'Projects', (p.projects || []).length], ['people', 'People']]
        : [p.can_work && ['work', 'Work', stuck], ['chat', 'Chat'], ['todo', 'To do', open], ['photos', 'Photos'], ['people', 'People']];
      sync(tabs, keepTabs.make(all.filter(Boolean).map(([tab, words, count]) => [tab, [words, count, el.dataset.tab === tab], () => h(`button.people-tab${['work', 'chat'].includes(tab) ? '' : '.is-beside'}`, { role: 'tab', 'aria-selected': String(el.dataset.tab === tab), onclick: () => setTab(tab) }, words, count > 0 && h('small', null, count))])));
    }

    function chatItems() {
      const all = Core.projectLines({ ...p, projects: p.projects || [], sending: [...p.sending, ...sending.map((text, i) => ({ id: `mine-${i}`, type: 'message', text }))] });
      // A new team holds nothing but "You joined". Then it says what to do instead.
      const isNew = p.people.length === 1 && !all.some((l) => l.kind === 'said');
      const lines = isNew ? [] : all;
      const goTo = (project) => go({ kind: 'project', id: project });
      return [
        !lines.length && ['hello', isNew, () => note('Say hello', p.room ? 'Everybody in the team sees what you write here.' : 'Everybody in it sees what you write here.',
          ...(isNew && canInvite() && !p.team ? [key('Invite people', () => Sheets.invite(p), { main: true })] : []))],
        ...lines.map((l) => [l.id, l.kind === 'time' ? [l, new Date().toDateString()] : l, () => talkLine(l, { isGroup: true, go: goTo })]),
        p.modesty_writes && ['writes', 0, () => talkLine({ id: 'writes', kind: 'said', by: 'modesty:', modesty: true, name: 'Modesty', mine: false, text: '\u2026', tags: [], isFirst: true, isLast: true }, { isGroup: true })],
        uploading && ['uploading', uploading, () => talkLine({ id: 'uploading', kind: 'said', by: 'me', name: '', mine: true, text: uploading, tags: [], status: 'Sending', isFirst: true, isLast: true })],
        ...p.drafts.map((d) => {
          const asker = p.talk.find((l) => l.id === d.about)?.by_name;
          return [d.id, [d, asker], () => paleLine(d.text, asker ? `For ${asker}. Only you can say it.` : 'Not sent yet.', {
            send: () => tell(finish(d.id, { send: true })),
            change: () => Sheets.change({ who: p.title, text: d.text, send: (text) => finish(d.id, { send: true, text }), drop: () => finish(d.id, { send: false }) }),
          })];
        }),
      ];
    }

    function draw() {
      const known = entry();
      const title = p?.title || known?.name || '';
      const isTeam = p ? p.room : known?.room === true;
      const isActive = p?.state === 'active';
      const newest = isTeam ? null : (p?.pieces || []).find((x) => isPicture(x) && x.path)?.path || known?.picture;
      sync(head, keepHead.make([['head', [title, isTeam, newest, p && Core.whoIsIn(p), p && canInvite(), p?.state, p?.mine, p?.answers, p?.team], () => headOf({
        mark: badge(id, title, isTeam, newest, 34), title, note: p && [Core.whoIsIn(p), p.team && `in ${p.team.title}`].filter(Boolean).join(' \u00b7 '),
        actions: isActive && [canInvite() && h('button.people-key.btn-secondary.has-icon', { onclick: () => Sheets.invite(p) }, icon('Invite', 17), 'Invite'),
          plainKey('Info', `About this ${isTeam ? 'team' : 'project'}`, () => Sheets.about(p, { reload: load, left: () => leftOf(id) }))],
      })]]));
      if (isActive && !isPlaced) {
        isPlaced = true;
        const isNew = p.people.length === 1 && !p.talk.some((l) => l.type === 'message' || l.type === 'piece');
        if (p.can_work && !p.unread && (p.work || isNew)) el.dataset.tab = 'work';
      }
      drawTabs();
      el.classList.toggle('is-open', isActive);
      el.classList.toggle('can-work', isActive && p.can_work === true);
      const mine = isActive ? p.todos.find((t) => t.who === me() && !t.done && !isStep(t)) : null;
      sync(next, keepNext.make([mine && [mine.id, mine, () => h('div.people-next', null,
        h('button.people-todo-tick', { role: 'checkbox', 'aria-checked': 'false', 'aria-label': `${mine.text} is done`, onclick: () => setTodo(mine, { done: true }) }, h('i.people-tick', { 'aria-hidden': 'true' }, icon('Check', 14))),
        h('div', null, h('small', null, 'Next for you'), h('span', null, mine.text)))]]));
      sync(slot, wrong ? [problem(wrong)] : []);
      if (!p) { area.draw([!wrong && ['wait', 0, () => quiet('One moment')]]); return; }
      if (!isActive) {
        sync(foot, []);
        area.draw([p.state === 'joining' ? ['joining', p.host_name, () => note('You\u2019re in', `Getting everything from ${p.host_name}\u2019s computer.`)]
          : ['asked', [p.host_name, p.room], () => note(`${p.host_name} asks you to join`, Sheets.whoSees(p.room), key('Join', () => answer(true), { main: true }), key('No', () => answer(false)))]]);
        return;
      }
      sync(side, parts.map((one) => one.el));
      for (const one of parts) one.draw();
      if (p.can_work) { if (!work.el.isConnected) side.before(work.el); work.draw(p.work); } else work.el.remove();
      area.draw(chatItems());
      // Who looks at what came out of it has got the news.
      if (p.work?.state === 'finished' && el.dataset.tab === 'work' && el.checkVisibility()) {
        const news = board.waiting().find((c) => c.type === 'work' && c.project === id && c.state === 'finished');
        if (news) board.putOff(news);
      }
      box ??= talkBox({ hint: isTeam ? 'Message the team' : 'Message everybody', id, choices: () => p.can_tag || [], add: additions, send, files });
      sync(foot, [box.el]);
    }
    async function answer(yes) {
      const failed = await tell(post('/answer', { yes }));
      board.refresh();
      if (!yes && !failed) leftOf(id);
    }
    return { id, el, draw, load, files, focus: () => box?.focus() };
  }

  // ── Setting it up ────────────────────────────────────────────────────────

  /** Files dropped on a chat go into it. The rest of the window would give them to Modesty. */
  function takeDrops() {
    const isFile = (e) => [...(e.dataTransfer?.types || [])].includes('Files');
    for (const type of ['dragenter', 'dragover', 'dragleave', 'drop']) root.addEventListener(type, (e) => {
      if (!isFile(e)) return;
      e.preventDefault();
      e.stopPropagation();
      if (type === 'dragover') root.classList.add('is-dropping');
      else if (type === 'drop' || !root.contains(e.relatedTarget)) root.classList.remove('is-dropping');
      if (type === 'drop' && e.dataTransfer.files.length) page?.files?.([...e.dataTransfer.files]);
    });
  }

  function init(studioHost) {
    host = studioHost;
    root = document.getElementById('view-people');
    if (!root) return;
    board.init(host);
    SM.PeopleParts.init(host);
    Sheets.init(host, go);
    SM.PeopleCards.init(go);
    takeDrops();
    host.on('people:changed', () => {
      SM.PeopleCards.drawStrip();
      if (isHere()) page?.draw();
    });
    new MutationObserver(() => {
      mark();
      if (isHere()) { if (!page) show(); else lookNow(); }
    }).observe(document.body, { attributes: true, attributeFilter: ['data-active-view'] });
    document.addEventListener('visibilitychange', () => { if (!document.hidden) lookNow(); });
    window.addEventListener('focus', () => { if (isHere()) lookNow(); });
    setInterval(beat, 1000);
    lookNow();
  }

  const told = () => host.emit('people:changed');
  /** The picture of a row as text, for lists that are written that way. Every word in it is escaped. */
  function avatarOf(entry) {
    const el = faceOf({ ...entry, picture: null }, 34);
    const url = entry.type === 'project' && !entry.room && entry.picture ? pictureNow(entry.picture, told) : '';
    if (url) el.append(h('img', { src: url, alt: '' }));
    return el.outerHTML;
  }

  SM.People = {
    init,
    /** The gateway knows people. Without it nothing of this shows. */
    isThere: () => board.home !== null,
    unread: () => (board.home ? Core.newsCount(board.home) : 0),
    rows: () => Core.arrangeRows((board.home?.list || []).filter((e) => e.state !== 'asks')).map(({ entry, isInside }) => ({
      kind: Core.kindOf(entry), id: entry.id, title: entry.name, line: Core.lineOf(entry), at: entry.at * 1000, unread: entry.unread, parent: isInside ? entry.team : null,
      avatar: avatarOf(entry), badge: Core.badgeOf(entry), state: entry.state,
    })),
    open,
    startNew: (anchor) => menu(anchor, Sheets.newChoices()),
  };
})();
