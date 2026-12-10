'use strict';
// Appearance (font, size, theme). Loaded in <head> so the first paint already uses the saved
// look; kept in localStorage because it must be available synchronously.
(() => {
  const KEY = 'omf.ui';
  const DEF = { font: '', size: 13, theme: 'system' };
  const SIZES = [12, 13, 14, 15, 16, 18];
  const root = document.documentElement;
  const mq = window.matchMedia('(prefers-color-scheme: dark)');

  const clean = (v) => {
    const o = Object.assign({}, DEF, v || {});
    o.font = String(o.font || '').replace(/["'\\;{}<>]/g, '').trim().slice(0, 80);
    o.size = Math.min(20, Math.max(10, Math.round(Number(o.size) || DEF.size)));
    o.theme = ['light', 'dark'].includes(o.theme) ? o.theme : 'system';
    return o;
  };

  function load() {
    try {
      return clean(JSON.parse(localStorage.getItem(KEY) || '{}'));
    } catch {
      return clean();
    }
  }

  let saved = load();
  let cur = saved;

  function apply(v) {
    cur = clean(v);
    root.dataset.theme = cur.theme === 'dark' || (cur.theme === 'system' && mq.matches) ? 'dark' : 'light';
    root.style.setProperty('--fs', `${cur.size}px`);
    root.style.setProperty('--row-h', `${Math.round(cur.size * 2)}px`);
    if (cur.font) root.style.setProperty('--font', `"${cur.font}", var(--font-base)`);
    else root.style.removeProperty('--font');
    window.dispatchEvent(new CustomEvent('omf-ui', { detail: cur }));
  }

  mq.addEventListener('change', () => apply(cur));

  window.__omfUi = {
    DEF,
    SIZES,
    saved: () => Object.assign({}, saved),
    current: () => Object.assign({}, cur),
    preview: apply,
    revert: () => apply(saved),
    save(v) {
      saved = clean(v);
      try {
        localStorage.setItem(KEY, JSON.stringify(saved));
      } catch {}
      apply(saved);
    },
  };

  apply(cur);
})();
