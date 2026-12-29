// Compatibility with the archive loader and navigation in epub.js 0.3.
(() => {
  'use strict';
  const root = new URL('https://epub.invalid/');
  const key = url => {
    try { return decodeURIComponent(url.pathname); } catch { return url.pathname; }
  };
  // Resolve relative to the nav/NCX, then give epub.js its exact OPF href.
  function navigation(packaging, spine) {
    const base = new URL(packaging.navPath || packaging.ncxPath || '', root);
    const paths = new Map(), files = new Map();
    for (const section of spine.spineItems) {
      const path = key(new URL(section.href, root));
      const file = path.split('/').pop();
      paths.set(path, section);
      files.set(file, files.has(file) ? null : section);
    }
    return href => {
      if (!href) return null;
      try {
        const url = new URL(href, base);
        if (url.origin !== root.origin) return null;
        const path = key(url);
        const section = paths.get(path) || paths.get(key(new URL(href, root))) || files.get(path.split('/').pop());
        if (!section) return null;
        let hash = url.hash;
        try { hash = decodeURIComponent(hash); } catch { /* use raw fragment */ }
        return { index: section.index, href: section.href + hash };
      } catch { return null; }
    };
  }

  // Archive.request guesses by extension. Dotless XHTML otherwise arrives
  // as a string and has no documentElement, including in locations and search.
  function contentTypes(book) {
    const archive = book.archive;
    if (!archive) return;
    const types = new Map();
    for (const item of Object.values(book.packaging.manifest)) {
      if (item.type === 'application/xhtml+xml' || item.type === 'text/html') {
        types.set(book.resolve(item.href), item.type === 'text/html' ? 'html' : 'xhtml');
      }
    }
    const request = archive.request.bind(archive);
    archive.request = (url, type) => request(url, type || types.get(url));

    // Malformed XHTML can produce a partial document with a parsererror node.
    // Reparse the original text before rendering, search or locations use it.
    if (typeof archive.handleResponse !== 'function') return;
    const parse = archive.handleResponse.bind(archive);
    archive.handleResponse = (source, type) => {
      const doc = parse(source, type);
      if (type === 'xhtml' && doc.querySelector('parsererror')) return parse(source, 'html');
      return doc;
    };
  }

  // Locations.generate unloads the shared section while the renderer or the
  // in-book search can still need it. Parse a separate document at idle time.
  async function locations(book) {
    const positions = [];
    for (const section of book.spine.spineItems) {
      if (!section.linear) continue;
      await new Promise(resolve => {
        if (window.requestIdleCallback) window.requestIdleCallback(resolve, { timeout: 200 });
        else setTimeout(resolve, 16);
      });
      try {
        const doc = await book.load(section.url);
        if (!doc?.documentElement || !doc.querySelector('body')) continue;
        for (const cfi of book.locations.parse(doc.documentElement, section.cfiBase, 1600)) positions.push(cfi);
      } catch (e) { console.warn('EPUB: skipped location map for section', section.index, e); }
    }
    if (positions.length) book.locations.load(positions);
    return positions.length > 0;
  }

  // Nearby text disambiguates repeated phrases. Whitespace between blocks
  // can differ from the server's text; offsets must refer to the original.
  function match(text, hit, before, after) {
    const compact = s => s.replace(/[\s\u200b]/g, '');
    const needle = compact(hit);
    if (!needle) return null;
    const left = compact(before).slice(-16), right = compact(after).slice(0, 16);
    const source = compact(text);
    let at = source.indexOf(left + needle + right);
    at = at < 0 ? source.indexOf(needle) : at + left.length;
    if (at < 0) return null;
    let start = -1;
    for (let i = 0, n = 0; i < text.length; i++) {
      if (/[\s\u200b]/.test(text[i])) continue;
      if (n === at) start = i;
      if (++n === at + needle.length) return { start, end: i + 1 };
    }
    return null;
  }
  window.ReaderEpub = { navigation, contentTypes, locations, match };
})();
