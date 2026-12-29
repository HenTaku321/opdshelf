// Keep the page box stable. Only the two overlays change opacity; epub.js
// must not resize the chapter when a pointer approaches a control.
(function () {
  'use strict';
  const key = 'opdshelf:bars';
  const wide = matchMedia('(min-width: 761px)');
  let pinned = storeGet(key) === '1';
  let reader, timer;
  const layers = '.typo-panel:not([hidden]), .notes-panel:not([hidden]), .sel-bar:not([hidden]), dialog[open]';
  const controls = '.reader-bar, .reader-foot';
  const tocOpen = () => document.getElementById('toc')?.hidden === false;
  const keepBars = () => pinned || tocOpen();
  const interacting = () => shelfComposing() || !!reader.querySelector(layers) ||
    reader.querySelector('.reader-bar:hover, .reader-foot:hover, .reader-bar :focus-visible, .reader-foot :focus-visible') ||
    window.getSelection()?.isCollapsed === false || [...reader.querySelectorAll('iframe')].some(frame => {
      try { return frame.contentWindow.getSelection()?.isCollapsed === false; } catch { return false; }
    });
  function hide() {
    clearTimeout(timer);
    if (keepBars()) return;
    if (interacting()) { timer = setTimeout(hide, 1200); return; }
    reader.classList.remove('bars-visible');
  }
  function show() {
    reader.classList.add('bars-visible');
    clearTimeout(timer);
    if (!keepBars()) timer = setTimeout(hide, 2800);
  }
  function keydown(e) {
    if (shelfComposing(e)) return;
    if (e.key === 'Tab') show();
    if (e.key === 'Escape' && !reader.querySelector(layers)) {
      if (!wide.matches && tocOpen()) {
        const button = document.getElementById('tocBtn');
        button.click();
        button.focus();
      } else hide();
    }
  }
  // The contents and PDF bookmarks share the same drawer. Remember explicit
  // changes on wide screens only, never the temporary state of an overlay.
  function sidebar(preference, resize) {
    const toc = document.getElementById('toc');
    const button = document.getElementById('tocBtn');
    const onePanel = matchMedia('(max-width: 1020px)');
    function set(open) {
      const wasOpen = !toc.hidden;
      toc.hidden = !open;
      button.setAttribute('aria-pressed', open);
      // Hold the bars while open and restart auto-hide on close. EPUB may
      // restore its sidebar before DOMContentLoaded initializes the reader.
      if (reader && open !== wasOpen) show();
      if (resize) requestAnimationFrame(resize);
    }
    function restore() {
      const crowded = onePanel.matches && document.querySelector('.notes-panel:not([hidden])');
      set(wide.matches && !crowded && storeGet(preference) === '1');
    }
    button.onclick = () => {
      const open = toc.hidden;
      if (open && onePanel.matches) document.dispatchEvent(new CustomEvent('readerpanel', { detail: { name: 'toc' } }));
      if (wide.matches) storeSet(preference, open ? '1' : '0');
      set(open);
    };
    document.addEventListener('readerpanel', e => {
      if (onePanel.matches && !toc.hidden && e.detail.name !== 'toc') set(false);
    });
    wide.addEventListener('change', restore);
    onePanel.addEventListener('change', restore);
    restore();
    return () => { if (!wide.matches) set(false); };
  }
  // Pointer coordinates inside a chapter are relative to the *whole* iframe,
  // which may span many columns beyond the viewport.
  function listen(doc, frame) {
    let down;
    doc.addEventListener('pointerdown', e => {
      down = e.isPrimary && e.button === 0 && doc.getSelection()?.isCollapsed &&
        !reader.querySelector(layers) && { x: e.clientX, y: e.clientY };
    }, true);
    doc.addEventListener('pointercancel', () => { down = null; });
    doc.addEventListener('click', e => {
      const start = down;
      down = null;
      if (keepBars() || !start || e.defaultPrevented || e.detail > 1 || !doc.getSelection()?.isCollapsed ||
          Math.hypot(e.clientX - start.x, e.clientY - start.y) > 7 ||
          e.target.closest('a, button, label, input, select, textarea, [contenteditable], [role=button], .notes-panel, .sel-bar') ||
          (!frame && !e.target.closest('.stage'))) return;
      const bounds = reader.querySelector('.stage').getBoundingClientRect();
      const x = e.clientX + (frame ? frame.getBoundingClientRect().left : 0) - bounds.left;
      if (x < bounds.width * .25 || x > bounds.width * .75) return;
      if (reader.classList.contains('bars-visible')) hide();
      else show();
    });
    doc.addEventListener('keydown', keydown, true);
  }
  window.ReaderChrome = {
    sidebar,
    chapter(contents) {
      const doc = contents.document;
      listen(doc, doc.defaultView.frameElement);
    },
  };
  document.addEventListener('DOMContentLoaded', () => {
    reader = document.getElementById('reader');
    // Only traverse to a known catalog in this tab. Deep links, modified clicks
    // and readers opened outside the catalog keep their normal /info/ link.
    reader.querySelector('.reader-bar a[href^="/info/"]')?.addEventListener('click', e => {
      if (e.defaultPrevented || e.button || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
      const nav = window.navigation;
      if (!nav?.currentEntry || !nav.traverseTo) return;
      const previous = nav.entries()[nav.currentEntry.index - 1];
      if (previous?.getState()?.opdshelf !== 'catalog') return;
      e.preventDefault();
      const fallback = e.currentTarget.href;
      nav.traverseTo(previous.key).committed.catch(error => {
        if (error.name !== 'AbortError') location.assign(fallback);
      });
    });
    const pin = document.getElementById('pinBars');
    pin.setAttribute('aria-pressed', pinned);
    pin.onclick = () => {
      pinned = !pinned;
      storeSet(key, pinned ? '1' : '0');
      pin.setAttribute('aria-pressed', pinned);
      show();
    };
    listen(document, null);
    document.addEventListener('pointermove', e => {
      if (e.pointerType !== 'touch' && !e.buttons && (e.clientY <= 26 || e.clientY >= innerHeight - 26)) show();
    }, { passive: true });
    document.addEventListener('focusin', e => { if (e.target.closest(controls)) show(); });
    document.addEventListener('readerpanel', show);
    if (keepBars()) show();
    reader.classList.add('immersive');
  });
})();
