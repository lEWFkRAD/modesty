/* Messages the user writes while a turn runs. The turn reads them at its next step. */
(() => {
  window.StudioModules = window.StudioModules || {};

  // Session id -> messages on screen that its turn has not read yet, oldest first.
  const unread = new Map();

  function show(sid, text, row) {
    row.classList.add('unread');
    row.title = 'Modesty reads this at its next step.';
    const list = unread.get(sid) || [];
    list.push({ text, row });
    unread.set(sid, list);
    return row;
  }

  function takeAt(sid, idx) {
    const list = unread.get(sid);
    if (!list || idx < 0) return null;
    const [entry] = list.splice(idx, 1);
    if (!list.length) unread.delete(sid);
    return entry.row;
  }

  /* The turn has read `text`. Gives its row, or null when it was written on another device.
     The gateway adds notes on attached files below what the user typed. */
  function read(sid, text) {
    const list = unread.get(sid) || [];
    const isIt = (e) => !e.text || e.text === text || String(text).startsWith(`${e.text}\n\n`);
    const row = takeAt(sid, list.findIndex(isIt));
    if (row) {
      row.classList.remove('unread');
      row.removeAttribute('title');
    }
    return row;
  }

  /* Remove one message that did not join after all. False when the turn has read it already. */
  function withdraw(sid, row) {
    const found = takeAt(sid, (unread.get(sid) || []).findIndex((e) => e.row === row));
    found?.remove();
    return Boolean(found);
  }

  function rows(sid) {
    return (unread.get(sid) || []).map((e) => e.row);
  }

  /* The turn is over. What it had not read is stored in the chat and comes back from there. */
  function forget(sid) {
    for (const row of rows(sid)) row.remove();
    unread.delete(sid);
  }

  /* Hand a message to the running turn. Gives where it went: "turn", "answer" (to an open
     question), "none" (no turn runs, so send it as a new one) or "failed" with the reason. */
  async function send(apiFetch, sid, body) {
    try {
      const res = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/add`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
      });
      const out = await res.json().catch(() => null);
      if (res.ok && out?.joined) return { went: out.joined };
      if (res.status === 409) return { went: 'none' };
      if (res.status === 404 || res.status === 405) {
        return { went: 'failed', error: 'This gateway is older and cannot take a message while it works. Press Esc to stop it first.' };
      }
      return { went: 'failed', error: out?.error || `HTTP ${res.status}` };
    } catch (err) {
      return { went: 'failed', error: err?.message || 'The gateway did not answer.' };
    }
  }

  window.StudioModules.AddedMessages = { show, read, withdraw, rows, forget, send };
})();
