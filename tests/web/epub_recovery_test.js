// Run: node --test tests/web/epub_recovery_test.js
const assert = require('node:assert/strict');
const { test } = require('node:test');
const fs = require('node:fs');
const path = require('node:path');
const source = fs.readFileSync(path.join(__dirname, '../../static/reader/epub.js'), 'utf8');
const window = {};
new Function('window', source)(window);

function chapter(raw, strictDoc) {
  const calls = [];
  const html = { querySelector: () => null };
  const archive = {
    request(url, type) { return this.handleResponse(raw, type); },
    handleResponse(text, type) {
      assert.equal(this, archive);
      assert.equal(text, raw);
      calls.push(type);
      return type === 'html' ? html : strictDoc;
    },
  };
  window.ReaderEpub.contentTypes({
    archive, resolve: href => '/' + href,
    packaging: { manifest: { toc: { href: '000.html', type: 'application/xhtml+xml' } } },
  });
  return { archive, calls, html };
}

test('retry broken XHTML as HTML using the original source, not the truncated error document', () => {
  const { archive, calls, html } = chapter('<html><body>Contents</body>', {
    querySelector: selector => selector === 'parsererror' ? {} : null,
  });
  assert.equal(archive.request('/000.html'), html);
  assert.deepEqual(calls, ['xhtml', 'html']);
});

test('keep well-formed XHTML and leave other archive responses alone', () => {
  const doc = { querySelector: () => null };
  const { archive, calls, html } = chapter('<html><body/></html>', doc);
  assert.equal(archive.request('/000.html'), doc);
  doc.querySelector = () => { throw new Error('only XHTML should be checked'); };
  assert.equal(archive.request('/000.html', 'html'), html);
  assert.equal(archive.request('/toc.ncx', 'ncx'), doc);
  assert.equal(archive.request('/000.html', 'blob'), doc);
  assert.deepEqual(calls, ['xhtml', 'html', 'ncx', 'blob']);
});
