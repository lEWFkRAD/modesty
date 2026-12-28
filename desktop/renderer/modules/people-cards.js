/* People, teams and shared projects: what waits for the owner. One thing at a time right
 * above the message box of the chat, and all of it on the page of People. */
(function () {
  'use strict';
  if (typeof window === 'undefined' || typeof document === 'undefined') return;
  const SM = window.StudioModules = window.StudioModules || {};
  const Core = SM.PeopleCore;
  const board = SM.PeopleBoard;
  const { h, face, badge, words, keysFor } = SM.PeopleParts;
  let go = () => {};

  const routeOf = (card) => {
    if (card.type === 'message') return { kind: 'person', id: card.person };
    if (['draft', 'project', 'request', 'work'].includes(card.type) && card.project) return { kind: card.room ? 'team' : 'project', id: card.project };
    return card.type === 'draft' && card.person ? { kind: 'person', id: card.person } : null;
  };

  function headlineOf(card) {
    const name = card.name || 'Someone';
    switch (card.type) {
      case 'draft': return card.question ? `${card.question.name} asks you in ${card.name || card.title || 'a project'}` : `To ${card.name || card.title || 'someone'}`;
      case 'connect': return `${name} wants to connect with you`;
      case 'join': return `${name} asks you to join ${card.title || 'a project'}`;
      case 'request': return `${name} asks you`;
      case 'project': return card.tagged_by ? `${card.tagged_by} tagged you in ${card.title || 'a project'}` : card.title || 'Project';
      case 'knock': return `${name} wants to come in to ${card.title || 'your team'}`;
      case 'work': return { needs_you: `${card.title} needs you`, planned: `The plan for ${card.title} is ready` }[card.state] || `${card.title} is done`;
      default: return name;
    }
  }
  function saidOf(card) {
    if (card.type === 'message') return (card.texts || []).join('\n');
    if (card.type === 'draft') return card.question?.text || card.text || '';
    if (card.type === 'project') return card.line || '';
    return ['request', 'knock', 'work'].includes(card.type) ? card.text || '' : '';
  }

  /** One card: who, what, and the keys to deal with it. */
  function cardView(card, { others = 0 } = {}) {
    const name = card.name || 'Someone';
    const route = routeOf(card);
    const said = saidOf(card);
    const ready = card.type === 'message' ? card.answer?.text : card.question ? card.text : null;
    const text = card.type === 'message' ? ready : card.text;
    const hasGap = Core.gapsOf(text || '').length > 0;
    const keys = keysFor();
    const edit = () => { SM.PeopleSheets.change({ who: board.whoOf(card), text: text || '', send: (changed) => board.send(card, changed) }); return ''; };
    const quick = { wait: '' };
    const main = { main: true };
    if (card.type === 'message' && ready == null) keys.add('Answer', edit, { main: true, wait: '' });
    else if (card.type === 'message' || card.type === 'draft') {
      // A gap must be filled before anything goes out.
      if (hasGap) keys.add('Fill in', edit, { main: true, wait: '' });
      else {
        keys.add('Send', () => board.send(card, null), { main: true, wait: 'Sending' });
        keys.add('Change', edit, quick);
      }
      if (card.type === 'draft') keys.add('Delete', () => board.throwAway(card));
    } else if (card.type === 'work') keys.add(card.state === 'needs_you' ? 'Answer' : 'Look at it', () => { if (card.state === 'finished') board.putOff(card); go(route); return ''; }, { main: true, wait: '' });
    else if (card.type === 'project') keys.add('Open', () => { go(route); return ''; }, { main: true, wait: '' });
    else {
      keys.add({ join: 'Join', knock: 'Let in', request: 'Done' }[card.type] || 'Yes', () => board.answer(card, true), main);
      keys.add(card.type === 'request' ? 'Can\u2019t' : 'No', () => board.answer(card, false));
    }
    if (['message', 'request', 'project', 'work'].includes(card.type) || card.question) keys.add('Not now', () => { board.putOff(card); return ''; }, quick);

    const picture = card.question ? face(card.question.who || card.question.name, card.question.name, 34)
      : ['project', 'join', 'work'].includes(card.type) ? badge(card.project || name, card.title || '', card.room, null, 34) : face(card.person || name, name, 34);
    const head = [
      h('span.people-card-head', null, picture,
        h('span.people-card-who', null, h('strong', null, headlineOf(card)), others > 0 && h('small', null, `${others} more after this`)), h('time', null, Core.shortTime(card.at))),
      said && h('span.people-card-said', null, said),
    ];
    return h('article.people-card', { 'aria-label': headlineOf(card) },
      route ? h('button.people-card-top', { onclick: () => go(route) }, head) : h('div.people-card-top', null, head),
      ready != null && h('div.people-ready', null, h('small', null, hasGap ? 'Your answer, one thing is missing' : 'Your answer, ready to send'), h('p', null, words(Core.gapParts(ready)))),
      keys.slot, keys.bar);
  }

  const strip = h('div.people-strip.hidden', { id: 'people-strip', 'aria-live': 'polite' });
  let shown = '';
  /** The first thing that waits, right above the message box. Nothing is there when nothing waits. */
  function drawStrip() {
    const composer = document.getElementById('composer-card');
    if (!composer) return;
    if (strip.nextElementSibling !== composer) composer.before(strip);
    const all = board.isMissing ? [] : board.waiting();
    const now = all.length ? JSON.stringify([all[0], all.length]) : '';
    if (now === shown) return;
    shown = now;
    strip.classList.toggle('hidden', !all.length);
    strip.replaceChildren(...(all.length ? [cardView(all[0], { others: all.length - 1 })] : []));
  }

  SM.PeopleCards = { init: (goTo) => { go = goTo; }, cardView, drawStrip };
})();
