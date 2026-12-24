/* Settings pages share one way to save.
 * Switches and menus outside a [data-save] block apply at once. Anything inside one waits
 * for the save bar, which appears at the bottom of the page after the first edit and goes
 * away once the change is saved or discarded. An unsaved page is never reloaded underneath
 * the edits, so moving to another page and back keeps them. */
(() => {
  'use strict';

  const dirty = new Set();
  const loaders = {};
  const nameOf = (el) => el?.closest?.('.view')?.id.replace(/^view-/, '') || '';
  const barOf = (name) => document.querySelector(`#view-${name} [data-savebar]`);

  function show(name, on) {
    barOf(name)?.classList.toggle('hidden', !on);
    document.querySelector(`.subnav-tab[data-subview="${name}"]`)?.classList.toggle('is-dirty', on);
  }

  function markDirty(name) {
    const bar = barOf(name);
    if (!bar) return;
    dirty.add(name);
    const msg = bar.querySelector('.inline-msg');
    if (msg) msg.textContent = 'Unsaved changes';
    show(name, true);
  }

  function markSaved(name) {
    dirty.delete(name);
    show(name, false);
  }

  function onEdit(e) {
    if (e.target.closest?.('[data-save]')) markDirty(nameOf(e.target));
  }

  document.addEventListener('input', onEdit);
  document.addEventListener('change', onEdit);
  document.addEventListener('click', (e) => {
    const btn = e.target.closest?.('[data-savebar-discard]');
    if (!btn) return;
    const name = nameOf(btn);
    markSaved(name);
    loaders[name]?.();
  });

  window.SettingsShell = {
    isDirty: (name) => dirty.has(name),
    markDirty,
    markSaved,
    onDiscard: (name, load) => { loaders[name] = load; },
  };
})();
