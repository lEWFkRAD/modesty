// The grain and vignette layer covers the whole window. A piece on the stage is
// its own surface (a page, a picture), so the layer is cut away over it: a white
// page stays white instead of turning grey towards the edges.
(function () {
  'use strict';

  const PIECE = '#split-inspector:not(.hidden) .stage-piece';
  const OWN_SURFACE = '.stage-frame, .stage-media img, .stage-media video';
  let queued = false;
  let last = '';

  function holeRect() {
    const piece = document.querySelector(PIECE);
    if (!piece || !piece.querySelector(OWN_SURFACE)) return null;
    const r = piece.getBoundingClientRect();
    if (r.width < 1 || r.height < 1) return null;
    return r;
  }

  function apply() {
    queued = false;
    const stack = document.getElementById('m01-postfx-stack');
    if (!stack) return;
    const r = holeRect();
    const key = r ? [r.left, r.top, r.width, r.height].map(Math.round).join(',') : '';
    if (key === last && stack.classList.contains('has-hole') === Boolean(r)) return;
    last = key;
    stack.classList.toggle('has-hole', Boolean(r));
    if (!r) return;
    stack.style.setProperty('--pp-hole-x', Math.round(r.left) + 'px');
    stack.style.setProperty('--pp-hole-y', Math.round(r.top) + 'px');
    stack.style.setProperty('--pp-hole-w', Math.round(r.width) + 'px');
    stack.style.setProperty('--pp-hole-h', Math.round(r.height) + 'px');
  }

  function queue() {
    if (queued) return;
    queued = true;
    requestAnimationFrame(apply);
  }

  function start() {
    const panel = document.getElementById('split-inspector');
    if (!panel) return;
    new MutationObserver(queue).observe(panel, { childList: true, subtree: true, attributes: true, attributeFilter: ['class', 'style'] });
    if (typeof ResizeObserver === 'function') new ResizeObserver(queue).observe(panel);
    window.addEventListener('resize', queue);
    // The panel slides in; measure again once it has settled.
    panel.addEventListener('animationend', queue);
    panel.addEventListener('transitionend', queue);
    queue();
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start);
  else start();
})();
