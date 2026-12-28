/* People, teams and shared projects: the small windows. A name, starting something, the
 * one link, joining with a link, changing an answer, and what can be set. */
(function () {
  'use strict';
  if (typeof window === 'undefined' || typeof document === 'undefined') return;
  const SM = window.StudioModules = window.StudioModules || {};
  const Core = SM.PeopleCore;
  const board = SM.PeopleBoard;
  const { h, icon, face, faceOf, key, row, problem, quiet, field, switchRow, sheet, keysFor } = SM.PeopleParts;
  const { copyText } = window.PanelShell;
  let host = null;
  let go = () => {};

  /** Who sees what. The same words wherever somebody joins. */
  const whoSees = (isTeam) => (isTeam ? 'Everybody in the team sees its chat and all its projects. Your chats with Modesty stay yours.'
    : 'Everybody in it sees the messages, the photos and the to-do list. Your chats with Modesty stay yours.');
  const heading = (words) => h('h4.people-title', null, words);
  const fact = (what, value) => h('div.people-fact', null, h('span', null, what), h('span', null, value));
  const active = () => (board.home?.list || []).filter((e) => e.state === 'active');
  const isPerson = (e) => e.type !== 'project';

  /** Nobody can write to anybody before they have a name. */
  function nameFirst(next) {
    if (board.home?.ready !== false) { next(); return; }
    const win = sheet('What\u2019s your name?');
    const keys = keysFor();
    const look = () => { ok.disabled = !name.value.trim(); };
    const name = field('Your name', board.home.me?.name, { onenter: () => ok.run(), oninput: look });
    const ok = keys.add('Go on', async () => {
      const failed = await board.post('/api/people/start', { name: name.value.trim() });
      if (failed) return failed;
      await board.refresh();
      win.close();
      next();
      return '';
    }, { main: true });
    look();
    win.show(quiet('Others see it when you write to them.'), name, keys.slot, keys.bar);
  }

  /** A computer with an older Modesty would keep a new name to itself. */
  const canRename = () => board.home?.ready === true && board.home.me?.can_rename === true;

  /** What others see. The new name goes to everybody the owner is connected with. */
  function myName(then = () => {}) {
    const old = board.home?.me?.name || '';
    const win = sheet('Your name');
    const keys = keysFor();
    const now = () => name.value.trim().replace(/\s+/g, ' ');
    const look = () => { ok.disabled = !now() || now() === old; };
    const name = field('Your name', old, { onenter: () => ok.run(), oninput: look });
    const ok = keys.add('Save', async () => {
      const said = now();
      const failed = await board.post('/api/people/start', { name: said });
      if (failed) return failed;
      await board.refresh();
      win.close();
      host.showToast(`Others see you as ${said} now`);
      then();
      return '';
    }, { main: true });
    look();
    win.show(quiet('Everybody you are connected with sees it, and everybody in your teams.'), name, keys.slot, keys.bar);
  }

  // ── Starting a team or a project ─────────────────────────────────────────

  /** A name, and who is in it. A team keeps the same people for everything they do. */
  const start = (kind, teamId) => nameFirst(() => {
    const isTeam = kind === 'team';
    const list = active();
    const people = teamId ? [] : list.filter(isPerson);
    const teams = isTeam || teamId ? [] : list.filter((e) => e.room);
    const inTeam = teamId && list.find((e) => e.id === teamId)?.name;
    const chosen = new Set();
    let team = null;
    const win = sheet(isTeam ? 'New team' : 'New project');
    const keys = keysFor();
    const look = () => { begin.disabled = !title.value.trim(); };
    const title = field(isTeam ? 'Name of the team' : 'Name of the project', '', { onenter: () => begin.run(), oninput: look });
    const begin = keys.add('Start', async () => {
      const name = title.value.trim();
      const into = teamId || team;
      const answer = await board.ask('/api/people/projects', 'POST', into ? { title: name, team: into } : { title: name, people: [...chosen], room: isTeam });
      if (answer.error) return answer.error;
      await board.refresh();
      win.close();
      // In somebody else's team their computer starts it. It shows there in a moment.
      if (answer.json.ready === false) host.showToast(`${name} is on its way`);
      else go({ kind: isTeam ? 'team' : 'project', id: answer.json.id });
      return '';
    }, { main: true });
    const rows = new Map();
    const tick = () => { for (const [id, el] of rows) el.setAttribute('aria-checked', String(id === team || chosen.has(id))); };
    const choice = (entry) => {
      const el = h('button.people-choice', { role: entry.room ? 'radio' : 'checkbox', onclick: () => {
        if (entry.room) { team = team === entry.id ? null : entry.id; chosen.clear(); }
        else { team = null; if (!chosen.delete(entry.id)) chosen.add(entry.id); }
        tick();
      } }, faceOf(entry, 28), h('span', null, entry.name), h('i.people-tick', { 'aria-hidden': 'true' }, icon('Check', 14)));
      rows.set(entry.id, el);
      return el;
    };
    look();
    win.show(
      isTeam ? quiet('One chat for everybody, and all your projects inside.') : inTeam && quiet(`Everybody in ${inTeam} is in it.`),
      title,
      teams.length > 0 && [heading('For a team'), h('div.people-choices', { role: 'radiogroup' }, teams.map(choice))],
      people.length > 0 && [heading(teams.length ? 'Or for these people' : 'Who is in it?'), h('div.people-choices', null, people.map(choice))],
      !teamId && quiet('You can invite more people later.'), keys.slot, keys.bar,
    );
    tick();
  });

  // ── Inviting ─────────────────────────────────────────────────────────────

  /** A code to point a phone's camera at. It comes ready drawn from the computer, and is shown as a picture. */
  const codeOf = (svg) => h('div.people-code', null, h('img', { src: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`, alt: 'Code to scan' }));

  /** The one link of a team, or a link for one new person. People the owner knows can be asked right away. */
  const invite = (p) => nameFirst(() => {
    // People come into the team, not into one of its projects.
    const place = p ? p.team?.title || p.title : '';
    const id = p ? p.team?.id || p.id : '';
    const inside = new Set((p?.people || []).map((x) => x.id));
    // Asking somebody in is for the one who started it. Everybody else gives out the link.
    const others = p && (p.may_invite ?? p.mine) ? active().filter((e) => isPerson(e) && !inside.has(e.id)) : [];
    const win = sheet(place ? `Invite to ${place}` : 'Invite someone');
    const slot = h('div.people-slot');
    const ask = (person) => {
      const add = key('Add', async () => {
        add.disabled = true;
        const failed = await board.post(`${board.projectPath(id)}/invite`, { peer_id: person.id });
        slot.replaceChildren(...(failed ? [problem(failed)] : []));
        if (failed) add.disabled = false; else add.replaceWith(h('span.people-quiet', null, 'Asked'));
      });
      return h('div.people-choice.is-plain', null, face(person.id, person.name, 28), h('span', null, person.name), add);
    };
    const link = h('div.people-linkpart');
    win.show(others.length > 0 && [h('div.people-choices', null, others.map(ask)), slot, heading('Someone new')], link);
    if (p?.link) teamLink(win, link, id, place, p.host_name);
    else onePerson(link, p, place);
  });

  /** For one new person, for one day. */
  async function onePerson(box, p, place) {
    box.replaceChildren(quiet('One moment'));
    const answer = await board.ask(`/api/people/invite${p ? `?project=${board.seg(p.id)}` : ''}`);
    if (answer.error) { box.replaceChildren(problem(answer.error)); return; }
    const words = Core.linkMessage(answer.json.link, place, true, board.home?.me?.name || '');
    box.replaceChildren(
      quiet('Send them this message, by mail or however you write to each other.'), row(copyKey('Copy the message', () => words)),
      ...(answer.json.svg ? [quiet('Or they point their phone\u2019s camera at this:'), codeOf(answer.json.svg)] : []), quiet('It works for one person, for one day.'),
    );
  }

  function copyKey(words, what) {
    const el = key(words, async () => {
      const isCopied = await copyText(what());
      el.textContent = isCopied ? 'Copied' : 'That did not work';
      setTimeout(() => { el.textContent = words; }, 2500);
    }, { main: true });
    return el;
  }

  /** One link for everybody. It opens in a browser, so nobody needs the app. */
  async function teamLink(win, box, id, title, hostName) {
    const path = `${board.projectPath(id)}/link`;
    let now = null;
    let showsCode = false;
    let isRenewing = false;
    async function set(body) {
      const answer = await board.ask(path, 'POST', body);
      if (answer.json) now = answer.json;
      isRenewing = false;
      draw(answer.error);
      return answer.error;
    }
    function draw(failed) {
      if (!now?.link) {
        box.replaceChildren(failed ? problem(failed) : quiet(now?.pending ? `Getting the link from ${hostName}\u2019s computer.` : 'One moment'));
        return;
      }
      const words = Core.linkMessage(now.link, title, now.once, board.home?.me?.name || '');
      const code = key(showsCode ? 'Hide code' : 'Show code', () => { showsCode = !showsCode; draw(); });
      box.replaceChildren(...[
        h('div.people-link-line', null, icon('Link', 18), h('span', null, now.once ? 'A link for one person' : Core.shortLink(now.link))),
        row(copyKey(now.once ? 'Copy the message' : 'Copy link', () => (now.once ? words : now.link)), now.svg && code),
        showsCode && now.svg && codeOf(now.svg),
        now.once && fact('Works for', 'One person, one day'),
        !now.once && now.mine && switchRow('I say yes first', ['On: they knock, and you let them in', 'Off: whoever has the link comes right in'], now.ask_first === true, (on) => set({ ask_first: on })),
        !now.once && !now.mine && now.ask_first && fact('Who lets people in', hostName),
        !now.once && fact('Works for', '7 days'),
        !now.once && quiet('It opens in the browser, nobody needs the app. Whoever comes in can read the whole chat.'),
        !now.once && now.mine && !isRenewing && h('button.people-link', { onclick: () => { isRenewing = true; draw(); } }, 'Make a new link'),
        isRenewing && h('p', null, 'Make a new link? This one stops working. Everybody who is in stays in.'),
        isRenewing && row(key('Make a new one', () => set({ renew: true }), { main: true }), key('Keep this one', () => { isRenewing = false; draw(); })),
        failed && problem(failed),
      ].filter(Boolean));
    }
    draw();
    // In somebody else's team the link comes from their computer.
    do {
      const answer = await board.ask(path);
      if (win.isClosed) return;
      if (answer.json) now = answer.json;
      draw(answer.error);
      if (answer.error || !now?.pending) return;
      await new Promise((done) => { setTimeout(done, 1500); });
    } while (!win.isClosed);
  }

  // ── A link somebody sent ─────────────────────────────────────────────────

  /** "I got a link": the words around it may come along. */
  function paste() {
    const win = sheet('I got a link');
    const slot = h('div.people-slot');
    const look = () => {
      const found = Core.findLink(box.value);
      if (found) { win.close(); join(found); return; }
      slot.replaceChildren(...(box.value.trim().length > 12 ? [problem('There is no invitation in this. Copy the whole message you got.')] : []));
    };
    const box = field('Paste the link or the whole message here', '', { lines: 4, oninput: look });
    win.show(box, slot);
  }

  async function join(link) {
    const asksName = board.home?.ready === false;
    const isPlain = !link.isSealed && !link.project;
    const win = sheet(link.isSealed ? 'An invitation' : link.project ? `${link.name} invites you to ${link.project}` : `${link.name} wants to connect with you`);
    const about = h('div.people-slot', null, quiet(link.isSealed ? 'Looking where it leads.' : link.project ? whoSees(link.isTeam) : 'Then you can write to each other.'));
    const keys = keysFor();
    const look = () => { yes.disabled = (asksName && !name.value.trim()) || (link.isSealed && !found); };
    const name = field('Your name', '', { onenter: () => yes.run(), oninput: look });
    let found = null;
    const yes = keys.add(isPlain ? 'Connect' : 'Join', async () => {
      const failed = asksName ? await board.post('/api/people/start', { name: name.value.trim() }) : '';
      if (failed) return failed;
      const answer = await board.ask('/api/people/join', 'POST', { link: link.raw });
      if (answer.error) return answer.error;
      const got = answer.json;
      // Without "I say yes first" a team opens by itself in a moment. With it, being connected
      // already does not open it: they still have to say yes.
      const isOpen = link.isSealed ? got.here === true || found.ask_first === false : got.known === true;
      host.showToast(isOpen ? 'You\u2019re in' : `${found?.name || link.name} only has to say yes now`);
      await board.refresh();
      win.close();
      if (isOpen && link.isSealed && got.project_id) goWhenThere(got.project_id);
      return '';
    }, { main: true });
    keys.add('No', () => { win.close(); return ''; }, { wait: '' });
    look();
    win.show(about, asksName && name, keys.slot, keys.bar);
    if (!link.isSealed) return;
    // Where the one link of a team leads. The computer looks that up.
    const answer = await board.ask('/api/people/look', 'POST', { link: link.raw });
    if (win.isClosed) return;
    if (answer.error) {
      about.replaceChildren();
      keys.say(answer.status === 404 ? 'This Modesty is too old for this link. Update it first.' : answer.error);
      return;
    }
    found = answer.json;
    win.rename(found.title);
    const more = found.count - found.people.length;
    about.replaceChildren(quiet(`${found.name} invited you. ${whoSees(found.room)}`), ...(found.people.length ? [h('div.people-faces', null,
      h('span.people-pile', null, found.people.map((x) => face(x.id, x.name, 28))), h('span', null, Core.namesOf([...found.people.map((x) => x.name), ...(more > 0 ? [`${more} more`] : [])])))] : []));
    look();
  }

  /** A team that was just joined shows up when its computer has answered. */
  async function goWhenThere(id) {
    for (let i = 0; i < 20; i++) {
      const entry = board.entry(id);
      if (entry) { go({ kind: Core.kindOf(entry), id }); return; }
      await new Promise((done) => { setTimeout(done, 1000); });
      await board.refresh();
    }
  }

  // ── Changing an answer ───────────────────────────────────────────────────

  /** The words before they go out. With a gap in them only the missing part is asked for. */
  function change({ who, text, send, drop }) {
    const gaps = Core.gapsOf(text);
    const win = sheet(`To ${who}`);
    const keys = keysFor();
    let result = () => '';
    const look = () => { out.disabled = !result().trim() || Core.gapsOf(result()).length > 0; };
    const out = keys.add('Send', async () => {
      const failed = await send(result().trim());
      if (!failed) win.close();
      return failed;
    }, { main: true, wait: 'Sending' });
    if (drop) keys.add('Delete it', async () => {
      const failed = await drop();
      if (!failed) win.close();
      return failed;
    });
    function whole(words) {
      const box = field('Your answer', words, { lines: 6, oninput: look });
      result = () => box.value;
      win.show(box, keys.slot, keys.bar);
      look();
    }
    if (!gaps.length) { whole(text); return; }
    const shown = h('p.people-answer');
    const boxes = gaps.map((gap, i) => field(`${gap.charAt(0).toUpperCase()}${gap.slice(1)}?`, '', { oninput: fill, onenter: () => (boxes[i + 1] ? boxes[i + 1].focus() : out.run()) }));
    result = () => Core.filled(text, boxes.map((b) => b.value.trim()));
    function fill() { shown.replaceChildren(...SM.PeopleParts.words(Core.gapParts(result()))); look(); }
    win.show(shown, boxes, h('button.people-link', { onclick: () => whole(result()) }, 'Write something else'), keys.slot, keys.bar);
    fill();
  }

  // ── What can be set ──────────────────────────────────────────────────────

  /** About a team or a project: its name, whether Modesty answers there, and leaving it. */
  function about(p, { reload, left }) {
    const path = board.projectPath(p.id);
    const what = p.room ? 'team' : 'project';
    const win = sheet(p.title);
    const keys = keysFor();
    const look = () => { save.classList.toggle('hidden', !title.value.trim() || title.value.trim() === p.title); };
    const title = field('Name', p.title, { oninput: look, onenter: () => save.run() });
    const save = keys.add('Save the name', async () => {
      const failed = await board.post(`${path}/rename`, { title: title.value.trim() });
      if (failed) return failed;
      await Promise.all([reload(), board.refresh()]);
      win.close();
      return '';
    }, { main: true });
    // A name is seldom changed: the window does not start with writing in it.
    title.classList.add('is-calm');
    look();
    win.show(
      p.team && quiet(`A project of ${p.team.title}. Everybody in the team is in it.`),
      p.mine && [heading(`Name of the ${what}`), title],
      p.answers != null && switchRow('My Modesty answers when tagged',
        ['On: from what everybody here can read. What only you know, it asks you first.', 'Off: you are told, and you answer.'], p.answers, async (on) => {
          const failed = await board.post(`${path}/answers`, { on });
          keys.say(failed);
          await reload();
          return failed;
        }),
      keys.slot, keys.bar,
      h('button.people-link.is-low', { onclick: () => { win.close(); leave(p, left); } }, `${p.mine ? 'End' : 'Leave'} this ${what}`),
    );
  }

  function leave(p, left) {
    const win = sheet(`${p.mine ? 'End' : 'Leave'} ${p.title}?`);
    const keys = keysFor();
    keys.add(p.mine ? 'End it' : 'Leave', async () => {
      const failed = await board.post(`${board.projectPath(p.id)}/leave`);
      if (failed) return failed;
      win.close();
      left();
      await board.refresh();
      return '';
    }, { main: true });
    keys.add('Stay', () => { win.close(); return ''; }, { wait: '' });
    win.show(h('p', null, p.room ? (p.mine ? 'It ends for everybody, with all its projects.' : 'You leave its projects too. The others go on without you.')
      : p.mine ? 'Nobody can write in it any more.' : 'The others go on without you.'), keys.slot, keys.bar);
  }

  /** Somebody in the owner's team: write to them, or take them out. */
  function member(p, person, { canWrite, takeOut }) {
    const what = p.room ? 'team' : 'project';
    const win = sheet(person.name);
    const keys = keysFor();
    if (canWrite) keys.add(`Write to ${person.name}`, () => { win.close(); go({ kind: 'person', id: person.id }); return ''; }, { main: true, wait: '' });
    keys.add(`Take out of the ${what}`, () => {
      const sure = keysFor();
      sure.add('Take out', async () => {
        const failed = await takeOut(person);
        if (!failed) win.close();
        return failed;
      }, { main: true });
      sure.add('Leave it', () => { win.close(); return ''; }, { wait: '' });
      win.rename(`Take ${person.name} out?`);
      win.show(quiet(`${person.name} can\u2019t read or write here any more. The link changes, so the old one doesn\u2019t let anybody in.`), sure.slot, sure.bar);
      return '';
    }, { wait: '' });
    win.show(quiet(person.guest ? `A guest. Sees only this ${what}, nothing else of yours.` : `Sees this ${what}, nothing else of yours.`), keys.slot, keys.bar);
  }

  /** About one person: whether Modesty may answer them, and letting them go. */
  function aboutPerson(talk, { reload, left }) {
    const path = `/api/peers/${board.seg(talk.id)}`;
    const win = sheet(talk.name);
    const slot = h('div.people-slot');
    const removing = () => {
      const keys = keysFor();
      keys.add('Remove', async () => {
        const failed = (await board.ask(path, 'DELETE')).error;
        if (failed) return failed;
        win.close();
        left();
        await board.refresh();
        return '';
      }, { main: true });
      keys.add('Keep', () => { win.close(); return ''; }, { wait: '' });
      win.rename(`Remove ${talk.name}?`);
      win.show(h('p', null, 'You can\u2019t write to each other any more. To undo it, one of you sends a new link.'), keys.slot, keys.bar);
    };
    win.show(
      talk.state === 'active' && switchRow('My Modesty answers by itself', ['On: its answers go out without asking you.', 'Off: nothing goes out before you say so.'], talk.by_itself === true, async (on) => {
        const failed = (await board.ask(path, 'PATCH', { trust_tier: on ? 'read_answer' : 'ask_first' })).error;
        slot.replaceChildren(...(failed ? [problem(failed)] : []));
        await reload();
        return failed;
      }), slot, h('button.people-link.is-low', { onclick: removing }, `Remove ${talk.name}`),
    );
  }

  /** What "New" offers. */
  const newChoices = () => [
    { text: 'Chat with Modesty', icon: 'Bubble', act: () => host.createNewChat() },
    { text: 'New team', icon: 'People', act: () => start('team') },
    { text: 'New project', icon: 'Stack', act: () => start('project') },
    { text: 'Invite someone', icon: 'Invite', act: () => invite(null) },
    { text: 'I got a link', icon: 'Link', act: paste },
    canRename() && { text: 'Change your name', icon: 'Person', act: () => myName() },
  ];

  SM.PeopleSheets = { init: (studioHost, goTo) => { host = studioHost; go = goTo; }, whoSees, canRename, myName, start, invite, paste, join, change, about, member, aboutPerson, newChoices };
})();
