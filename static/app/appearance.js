// Shared by the catalog and all four readers. Run before the first paint.
(function () {
  'use strict';
  const root = document.documentElement;
  const native = window === window.top && window.__TAURI_INTERNALS__?.invoke && window.__SHELF_DESKTOP__;
  const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
  const system = matchMedia('(prefers-color-scheme: dark)');
  const themeKey = 'opdshelf:appearance';
  let pending;

  function get(key) {
    try { return localStorage.getItem(key); } catch { return null; }
  }
  function persist() {
    if (!pending) return;
    clearTimeout(pending);
    pending = null;
    const values = {};
    for (const key of native.keys) {
      const value = get(key);
      if (value !== null && value.length <= 8192) values[key] = value;
    }
    return invoke('save_preferences', { values }).catch(console.error);
  }
  function set(key, value) {
    if (get(key) === String(value)) return;
    try { localStorage.setItem(key, value); } catch { return; }
    if (!native || !native.keys.includes(key)) return;
    clearTimeout(pending);
    pending = setTimeout(persist, 120);
  }
  if (native) {
    // Restore once per WebView, not on every navigation back from a book.
    try {
      if (!sessionStorage.getItem('shelf.boot')) {
        for (const key of native.keys) {
          if (Object.hasOwn(native.values, key)) localStorage.setItem(key, native.values[key]);
          else localStorage.removeItem(key);
        }
        sessionStorage.setItem('shelf.boot', '1');
      }
    } catch { /* localStorage may be unavailable */ }
    window.addEventListener('pagehide', persist);
    root.classList.add('native');
    document.addEventListener('DOMContentLoaded', mountWindow);
  }
  window.storeGet = get;
  window.storeSet = set;

  function applyTheme() {
    // The previous catalog wrote "dark" even when the user made no choice.
    const saved = get(themeKey);
    const mode = ['light', 'dark'].includes(saved) ? saved : 'system';
    root.classList.toggle('dark', mode === 'dark' || (mode === 'system' && system.matches));
    document.querySelectorAll('[data-appearance]').forEach((b) => {
      b.setAttribute('aria-pressed', b.dataset.appearance === mode);
    });
    document.dispatchEvent(new Event('appearancechange'));
  }
  applyTheme();
  system.addEventListener('change', applyTheme);
  window.addEventListener('storage', (e) => { if (e.key === themeKey) applyTheme(); });
  window.addEventListener('pageshow', applyTheme);
  document.addEventListener('DOMContentLoaded', () => {
    document.querySelectorAll('[data-appearance]').forEach((b) => b.addEventListener('click', () => {
      set(themeKey, b.dataset.appearance);
      applyTheme();
    }));
    applyTheme();
  });

  // Do not let reader shortcuts, search, or dialog handlers take keystrokes
  // away from the IME. Let GTK/WebKit perform the default candidate action.
  let composing = false;
  document.addEventListener('compositionstart', () => { composing = true; }, true);
  document.addEventListener('compositionend', () => { composing = false; }, true);
  window.shelfComposing = (e) => composing || !!e?.isComposing || e?.keyCode === 229;
  window.addEventListener('keydown', (e) => {
    if (window.shelfComposing(e)) e.stopImmediatePropagation();
  }, true);

  function mountWindow() {
    const header = document.querySelector('[data-titlebar]');
    if (!header) return;
    const command = (name, args) => invoke('plugin:window|' + name, args);
    const group = document.createElement('div');
    group.className = 'window-controls';
    header.append(group);
    function control(name, icon, title) {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'icon-btn window-' + name;
      b.title = title;
      b.setAttribute('aria-label', title);
      const i = document.createElement('i');
      i.className = icon;
      b.append(i);
      b.addEventListener('click', async () => {
        if (name === 'close') await persist();
        await command(name);
      });
      group.append(b);
      return b;
    }
    control('minimize', 'fas fa-minus', '最小化');
    const maximize = control('toggle_maximize', 'far fa-square', '最大化');
    control('close', 'fas fa-xmark', '关闭窗口');
    const sync = async () => {
      const full = await command('is_maximized');
      root.classList.toggle('maximized', full);
      maximize.firstChild.className = full ? 'far fa-window-restore' : 'far fa-square';
      maximize.title = full ? '还原' : '最大化';
      maximize.setAttribute('aria-label', maximize.title);
    };
    sync();
    let frame;
    window.addEventListener('resize', () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(sync);
    });
    document.addEventListener('mousedown', (e) => {
      if (e.button !== 0 || !e.target.closest('[data-titlebar], [data-drag]') ||
          e.target.closest('button, a, input, select, label, .query, .window-controls, .segmented, #controls')) return;
      e.preventDefault();
      command(e.detail === 2 ? 'toggle_maximize' : 'start_dragging');
    });
    for (const value of ['North', 'East', 'South', 'West', 'NorthEast', 'SouthEast', 'SouthWest', 'NorthWest']) {
      const edge = document.createElement('div');
      edge.className = 'resize-edge ' + value;
      edge.addEventListener('mousedown', (e) => {
        if (e.button !== 0) return;
        e.preventDefault();
        command('start_resize_dragging', { value });
      });
      document.body.append(edge);
    }
  }
})();
