// Run: node --test tests/web/reader_bars_test.js
const assert = require('node:assert/strict');
const { test } = require('node:test');
const fs = require('node:fs');
const path = require('node:path');
const source = fs.readFileSync(path.join(__dirname, '../../static/reader/chrome.js'), 'utf8');

function reader({ restored = false, pinned = false } = {}) {
  const document = new EventTarget();
  const window = { getSelection: () => null };
  const classes = new Set();
  const elements = {
    reader: {
      classList: { add: c => classes.add(c), remove: c => classes.delete(c) },
      querySelector: () => null, querySelectorAll: () => [],
    },
    toc: { hidden: true }, tocBtn: { setAttribute() {} }, pinBars: { setAttribute() {} },
  };
  const prefs = new Map([['toc', restored ? '1' : '0'], ['opdshelf:bars', pinned ? '1' : '0']]);
  document.getElementById = id => elements[id];
  const media = query => Object.assign(new EventTarget(), { matches: query.includes('min-width') });
  let timer;
  new Function('window', 'document', 'matchMedia', 'storeGet', 'storeSet',
    'shelfComposing', 'setTimeout', 'clearTimeout', source)(
    window, document, media, key => prefs.get(key), (key, value) => prefs.set(key, value),
    () => false, fn => (timer = fn), () => { timer = null; },
  );
  return {
    sidebar: () => window.ReaderChrome.sidebar('toc'),
    ready: () => document.dispatchEvent(new Event('DOMContentLoaded')),
    toggle: () => elements.tocBtn.onclick(), idle: () => timer?.(),
    visible: () => classes.has('bars-visible'), prefs,
  };
}

test('opening the desktop sidebar shows both bars without changing the pin preference', () => {
  const r = reader();
  r.ready();
  r.sidebar();
  assert.equal(r.visible(), false);
  r.toggle();
  assert.equal(r.visible(), true);
  r.idle();
  assert.equal(r.visible(), true);
  assert.equal(r.prefs.get('opdshelf:bars'), '0');
  r.toggle();
  r.idle();
  assert.equal(r.visible(), false);
});

test('restoring a sidebar before DOMContentLoaded respects both pin settings on close', () => {
  for (const pinned of [false, true]) {
    const r = reader({ restored: true, pinned });
    r.sidebar();
    r.ready();
    r.idle();
    assert.equal(r.visible(), true);
    r.toggle();
    r.idle();
    assert.equal(r.visible(), pinned);
  }
});
