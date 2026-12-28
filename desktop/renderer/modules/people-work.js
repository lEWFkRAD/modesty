/* People: what Modesty does in a project. The goal, the plan, every step with the helper on
 * it, and what waits for the owner. Only the owner sees this. The others see the to-dos. */
(function () {
  'use strict';
  if (typeof window === 'undefined' || typeof document === 'undefined') return;
  const SM = window.StudioModules = window.StudioModules || {};
  const Core = SM.PeopleCore;
  const board = SM.PeopleBoard;
  const { h, sync, icon, field, keysFor, quiet } = SM.PeopleParts;

  /** The page of the work in one project. `post` sends something to it and shows how it stands then. */
  function workPart({ id, post, keeper, host }) {
    const inside = h('div.people-work-in');
    const el = h('div.people-scroll.people-work', null, inside);
    const keepTop = keeper();
    const keepSteps = keeper();
    const keepNotes = keeper();
    const top = h('div');
    const steps = h('div.people-steps');
    const notes = h('div.people-worknotes');
    const open = new Set();
    let work = null;
    /** The form is open to change the goal or to go on with something new. */
    let isAsking = '';

    const asSentence = (words) => words && words.charAt(0).toUpperCase() + words.slice(1);
    /** Sends it. Gives back what went wrong. */
    const send = async (path, body) => asSentence(await post(path, body));
    const again = () => send('/work', { goal: work.goal, folder: work.folder, check: work.check });

    // ── The goal ───────────────────────────────────────────────────────────

    function form(old) {
      const draft = `work-${id}`;
      const goal = field(isAsking === 'new' ? 'For example: the same page in Spanish' : 'For example: a page with our prices that I can print', board.draft(draft) || old.goal, { lines: 4, oninput: () => board.keepDraft(draft, goal.value) });
      const folder = field('Leave this empty for a new folder', old.folder);
      const check = field('For example: npm test', old.check);
      goal.maxLength = 4000;
      folder.maxLength = 1000;
      check.maxLength = 500;
      const more = h('div.people-work-more', { hidden: !old.check }, h('label', null, 'A command that has to end well before a step counts', check));
      const toggle = h('button.people-link', { hidden: Boolean(old.check), onclick: () => { more.hidden = false; toggle.hidden = true; check.focus(); } }, 'Add a command that tests the result');
      const keys = keysFor();
      keys.add('Make a plan', async () => {
        if (!goal.value.trim()) { goal.focus(); return 'Say first what you want to have.'; }
        const failed = await send('/work', { goal: goal.value, folder: folder.value.trim(), check: check.value.trim() });
        if (!failed) { board.keepDraft(draft, ''); isAsking = ''; draw(work); }
        return failed;
      }, { main: true });
      if (isAsking) keys.add('Cancel', () => { board.keepDraft(draft, ''); isAsking = ''; draw(work); return ''; }, { wait: '' });
      return h('div.people-work-form', null,
        h('h3', null, isAsking === 'new' ? 'What comes next?' : 'What do you want to have at the end?'),
        goal, h('label', null, 'Folder on this computer', folder), toggle, more,
        quiet('Modesty makes a plan first. Nothing starts before you say so.'), keys.slot, keys.bar);
    }

    function head() {
      const w = work;
      const keys = keysFor();
      const ask = (how) => () => { isAsking = how; draw(work); return ''; };
      const main = { main: true };
      const quick = { wait: '' };
      const hasPlan = w.all > 0;
      const isUnderWay = hasPlan && !['planned', 'finished'].includes(w.state);
      if (w.state === 'planning') keys.add('Stop', () => send('/work/pause'));
      if (w.state === 'planned') keys.add('Start', () => send('/work/go'), main);
      if (w.state === 'working') keys.add('Pause', () => send('/work/pause'));
      if (w.state === 'paused' && hasPlan) keys.add('Go on', () => send('/work/go'), main);
      if (['paused', 'needs_you'].includes(w.state) && !hasPlan) keys.add('Try again', again, main);
      if (w.can_take_over) {
        keys.add('Put the changes in my folder', async () => {
          const failed = await send('/work/take-over');
          if (!failed) host.showToast('The changes are in your folder');
          return failed;
        }, { main: w.state === 'finished' });
      }
      if (w.state === 'finished') keys.add('Do something more', ask('new'), quick);
      else if (!['planning', 'working'].includes(w.state)) keys.add('Change the goal', ask('change'), quick);
      const done = h('i');
      done.style.width = `${w.all ? Math.round((100 * w.done) / w.all) : 0}%`;
      return h('div.people-work-top', { 'data-state': w.state }, h('p.people-work-goal', null, w.goal),
        h('div.people-work-state', null, h('strong', null, Core.workWords(w)), isUnderWay && h('span', null, `${w.done} of ${w.all} done`)),
        isUnderWay && h('div.people-bar', { 'aria-hidden': 'true' }, done),
        w.note && h('p.people-work-note', null, w.note),
        h('p.people-quiet.people-work-place', null, `${w.branch ? 'Works on a copy of' : 'Works in'} ${w.folder}`),
        keys.slot, keys.bar);
    }

    // ── The steps ──────────────────────────────────────────────────────────

    function stepView(s) {
      const isOpen = open.has(s.id);
      const line = Core.stepLine(s, work.steps);
      const mark = h('i.people-step-mark', { 'aria-hidden': 'true' }, s.state === 'done' && icon('Check', 13), s.state === 'stuck' && '!');
      const has = [s.detail, s.result, s.files.length > 0].some(Boolean);
      const row = h('button.people-step-row', { 'aria-expanded': String(isOpen), disabled: !has, onclick: () => { if (isOpen) open.delete(s.id); else open.add(s.id); draw(work); } },
        mark, h('span.people-step-words', null, h('strong', null, s.title), line && h('small', null, line)));
      return h('article.people-step', { 'data-state': s.state }, row,
        s.state === 'stuck' && question(s),
        isOpen && h('div.people-step-more', null, s.result && h('p', null, Core.bareText(s.result)),
          s.files.length > 0 && [h('h4', null, 'Files'), h('p.people-step-files', null, s.files.join('\n'))],
          s.detail && [(s.result || s.files.length > 0) && h('h4', null, 'What it had to do'), h('p', null, Core.bareText(s.detail))]));
    }

    /** What the helper wants to know. The answer goes to it, and it goes on where it was. */
    function question(s) {
      const draft = `step-${s.id}`;
      const text = field('Your answer', board.draft(draft), { lines: 2, oninput: () => board.keepDraft(draft, text.value) });
      const keys = keysFor();
      const tell = (what) => async () => {
        const failed = await send(`/work/steps/${board.seg(s.id)}`, { what, text: text.value.trim() });
        if (!failed) board.keepDraft(draft, '');
        return failed;
      };
      keys.add('Go on', tell('again'), { main: true });
      keys.add('Leave it out', tell('skip'));
      return h('div.people-step-ask', null, h('p', null, asSentence(s.problem)), text, keys.slot, keys.bar);
    }

    // ── All of it ──────────────────────────────────────────────────────────

    function draw(now) {
      work = now;
      const isForm = !work || isAsking;
      const from = isAsking === 'new' ? { goal: '', folder: work.folder, check: work.check } : work || { goal: '', folder: '', check: '' };
      sync(top, keepTop.make([isForm ? ['form', isAsking, () => form(from)]
        : ['top', [work.goal, work.folder, work.check, work.state, work.note, work.branch, work.done, work.all, work.can_take_over], head]]));
      const all = isForm ? [] : work.steps;
      sync(steps, keepSteps.make([
        !isForm && work.state === 'planning' && ['wait', 0, () => quiet('A helper looks at the folder and splits the goal into steps. This takes a minute or two.')],
        ...(work?.state === 'planning' ? all.filter((s) => s.state === 'done') : all).map((s) => [s.id, [s, open.has(s.id), Core.stepLine(s, work.steps)], () => stepView(s)]),
      ]));
      const said = isForm ? [] : [...work.notes].reverse();
      sync(notes, keepNotes.make([
        said.length > 0 && ['title', 0, () => h('h3', null, 'What the helpers told each other')],
        ...said.map((n, i) => [`${n.at}-${i}`, n, () => h('p.people-worknote', null, n.text, h('small', null, n.from || 'You'))]),
      ]));
      sync(inside, [top, steps, notes]);
    }

    return { el, draw };
  }

  SM.PeopleWork = { workPart };
})();
