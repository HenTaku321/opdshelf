// Run: node --test tests/web/reader_return_test.js
const assert = require('node:assert/strict');
const { test } = require('node:test');
const fs = require('node:fs');
const path = require('node:path');
const source = fs.readFileSync(path.join(__dirname, '../../static/reader/chrome.js'), 'utf8');

function reader(navigation) {
  const document = new EventTarget();
  const link = Object.assign(new EventTarget(), { href: '/info/book' });
  const panel = { querySelector: () => link, classList: { add() {} } };
  document.getElementById = id => id === 'reader' ? panel : { setAttribute() {} };
  const redirects = [];
  new Function('window', 'document', 'location', 'matchMedia', 'storeGet', source)(
    { navigation }, document, { assign: url => redirects.push(url) }, () => ({}), () => null,
  );
  document.dispatchEvent(new Event('DOMContentLoaded'));
  const click = (options = {}) => link.dispatchEvent(Object.assign(new Event('click', { cancelable: true }), options));
  return { click, redirects };
}

const catalog = { key: 'shelf', url: null, getState: () => ({ opdshelf: 'catalog' }) };
const other = { key: 'other', getState: () => undefined };

test('only an adjacent, marked catalog can replace the native return link', () => {
  const visits = [];
  const nav = {
    currentEntry: { index: 1 },
    entries: () => [catalog, other, other],
    traverseTo(key) { visits.push(key); return { committed: Promise.resolve() }; },
  };
  const { click } = reader(nav);
  assert.equal(click(), false);
  for (const key of ['metaKey', 'ctrlKey', 'shiftKey', 'altKey']) assert.equal(click({ [key]: true }), true);
  assert.equal(click({ button: 1 }), true);
  nav.currentEntry.index = 2;
  assert.equal(click(), true);
  nav.currentEntry.index = 0;
  assert.equal(click(), true);
  assert.equal(reader(undefined).click(), true);
  assert.deepEqual(visits, ['shelf']);
});

test('a failed traversal falls back to the original link, but never overrides a canceled navigation', async () => {
  const { click, redirects } = reader({
    currentEntry: { index: 1 }, entries: () => [catalog, other],
    traverseTo: () => ({ committed: Promise.reject(error) }),
  });
  let error = new DOMException('superseded', 'AbortError');
  click();
  await Promise.resolve();
  assert.deepEqual(redirects, []);
  error = new Error('entry unavailable');
  click();
  await Promise.resolve();
  assert.deepEqual(redirects, ['/info/book']);
});
