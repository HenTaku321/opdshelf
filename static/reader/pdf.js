// A spread is only a view. Positions, bookmarks, and search hits always refer
// to a physical PDF page (including the right-hand page), never a spread index.
(function () {
  function spread(page, total, paired) {
    if (!paired || page === 1) return { first: page, last: page };
    const first = page - page % 2;
    return { first, last: Math.min(first + 1, total) };
  }

  function adjacent(range, direction, total, paired) {
    const n = direction > 0 ? range.last + 1 : range.first - 1;
    if (n < 1 || n > total) return null;
    const target = spread(n, total, paired);
    // Turning onto the final spread should also complete an odd-length PDF.
    return target.last === total ? target.last : target.first;
  }

  // Uniform physical scale for facing pages, including differently sized sheets.
  function fit(sizes, width, height, whole) {
    const w = sizes.reduce((sum, size) => sum + size.width, 0);
    const h = Math.max(...sizes.map((size) => size.height));
    return Math.min(Math.max(1, width) / w, whole ? Math.max(1, height) / h : Infinity);
  }

  function mount({ pdf, base, startPage, sync, paintHit, changed }) {
    const byId = (id) => document.getElementById(id);
    const pages = byId('pages');
    const view = pages.parentElement;
    const layout = byId('pdfLayout');
    const slider = byId('pageSlider');
    const fitButton = byId('fit');
    const prev = byId('prev');
    const next = byId('next');
    const total = pdf.numPages;
    const tasks = new Map();
    const scrolling = () => layout.value === 'scroll';
    const fitKey = () => scrolling() ? 'opdshelf:pdf-fit' : 'opdshelf:pdf-paged-fit';
    const preferred = storeGet('opdshelf:pdf-layout');
    if (['book', 'single', 'scroll'].includes(preferred)) layout.value = preferred;
    const preferredFit = () => (storeGet(fitKey()) || (scrolling() ? 'width' : 'page')) === 'page';
    let wholePage = preferredFit();
    let page = startPage;
    let paired, range, observer, lastTop, stride;
    let zoom = 1;

    function failed(node, error) {
      if (!node.isConnected || error.name === 'RenderingCancelledException') return;
      node.textContent = t('Cannot open this PDF: {reason}', { reason: error.message });
    }

    async function draw(wrapper, sheet, scale) {
      const viewport = sheet.getViewport({ scale });
      wrapper.style.width = viewport.width + 'px';
      wrapper.style.height = viewport.height + 'px';
      wrapper.dataset.scale = scale;
      // Bound the canvas backing store even for high-DPI screens and zoomed scans.
      const ratio = Math.min(window.devicePixelRatio || 1, 8192 / Math.max(viewport.width, viewport.height),
        Math.sqrt(8000000 / (viewport.width * viewport.height)));
      const canvas = document.createElement('canvas');
      canvas.width = Math.max(1, Math.floor(viewport.width * ratio));
      canvas.height = Math.max(1, Math.floor(viewport.height * ratio));
      const task = sheet.render({ canvasContext: canvas.getContext('2d'), viewport,
        transform: ratio === 1 ? null : [ratio, 0, 0, ratio, 0, 0] });
      tasks.set(wrapper, task);
      try {
        await task.promise;
        if (!wrapper.isConnected) return;
        wrapper.replaceChildren(canvas);
        await paintHit(wrapper);
      } finally {
        tasks.delete(wrapper);
      }
    }

    function leaf(parent, n) {
      const wrapper = document.createElement('div');
      wrapper.className = 'pdf-page';
      wrapper.dataset.page = n;
      wrapper.setAttribute('role', 'img');
      wrapper.setAttribute('aria-label', t('Page {n}', { n }));
      parent.append(wrapper);
      return wrapper;
    }

    function reset() {
      observer?.disconnect();
      for (const task of tasks.values()) task.cancel();
      pages.replaceChildren();
      pages.scrollTo(0, 0);
    }

    async function showSpread() {
      reset();
      const frame = document.createElement('div');
      frame.className = 'pdf-spread';
      pages.append(frame);
      const { first, last } = range;
      const numbers = first === last ? [first] : [first, last];
      try {
        const sheets = await Promise.all(numbers.map((n) => pdf.getPage(n)));
        // A faster turn or a resize may have replaced the entire spread.
        if (!frame.isConnected) return;
        const sizes = sheets.map((sheet) => sheet.getViewport({ scale: 1 }));
        const scale = zoom * fit(sizes, pages.clientWidth, pages.clientHeight - 24, wholePage);
        sheets.forEach((sheet, i) => {
          const wrapper = leaf(frame, numbers[i]);
          draw(wrapper, sheet, scale).catch((err) => failed(wrapper, err));
        });
        pages.classList.toggle('swipe', pages.scrollWidth <= pages.clientWidth + 1);
        alignSheet();
      } catch (err) { failed(frame, err); }
    }

    // Stable slots keep scroll positions independent of which canvases are loaded.
    // Recycle canvases outside the viewport and its immediate neighbours.
    function buildScroll() {
      reset();
      const scale = zoom * fit([base], pages.clientWidth - 32, pages.clientHeight - 32, wholePage);
      const width = Math.max(1, Math.floor(base.width * scale));
      const height = Math.max(1, Math.floor(base.height * scale));
      stride = height + 16;
      observer = new IntersectionObserver((entries) => {
        for (const { target: slot, isIntersecting } of entries) {
          if (!slot.isConnected) continue;
          if (!isIntersecting) {
            tasks.get(slot.firstChild)?.cancel();
            slot.replaceChildren();
          } else if (!slot.firstChild) {
            const n = Number(slot.dataset.slot);
            const wrapper = leaf(slot, n);
            pdf.getPage(n).then((sheet) => {
              if (!wrapper.isConnected) return;
              const size = sheet.getViewport({ scale: 1 });
              return draw(wrapper, sheet, fit([size], width, height, true));
            }).catch((err) => failed(wrapper, err));
          }
        }
      }, { root: pages, rootMargin: '100% 0px' });
      const list = document.createDocumentFragment();
      for (let n = 1; n <= total; n++) {
        const slot = document.createElement('div');
        slot.className = 'pdf-slot';
        slot.dataset.slot = n;
        slot.style.width = width + 'px';
        slot.style.height = height + 'px';
        list.append(slot);
        observer.observe(slot);
      }
      pages.append(list);
    }

    function position() {
      pages.scrollTop = (page - 1) * stride;
      lastTop = pages.scrollTop;
    }

    function alignSheet() {
      // When zoomed in, a bookmark may point to the other side of this spread.
      const sheet = pages.querySelector('[data-page="' + page + '"]');
      if (sheet) pages.scrollLeft = Math.max(0, sheet.offsetLeft - (pages.clientWidth - sheet.offsetWidth) / 2);
    }

    function reveal(mark) {
      mark.scrollIntoView({ block: 'center', inline: 'nearest' });
      // A match near the top of a sheet can centre some of the previous one
      // on screen. Don't mistake that programmatic scroll for a page turn.
      lastTop = pages.scrollTop;
    }

    function showPage() {
      const label = range.first === range.last ? page : range.first + '–' + range.last;
      byId('pageInfo').textContent = t('Page {page} of {total}', { page: label, total });
      byId('progressBar').style.width = (page / total * 100) + '%';
      slider.value = page;
      prev.disabled = range.first === 1;
      next.disabled = range.last === total;
      changed();
    }

    function goTo(number, save = true, scrolled = false) {
      const n = Math.min(total, Math.max(1, Math.round(number) || 1));
      const moved = n !== page;
      page = n;
      const old = range;
      range = spread(page, total, paired);
      if (scrolling()) {
        if (!scrolled) position();
      } else if (old.first !== range.first) showSpread();
      else if (moved) alignSheet();
      showPage();
      if (moved && save) sync.save({ progress: String(page), percentage: page / total });
    }

    pages.addEventListener('scroll', () => {
      if (!scrolling() || pages.scrollTop === lastTop) return;
      lastTop = pages.scrollTop;
      const end = pages.scrollTop + pages.clientHeight >= pages.scrollHeight - 2;
      const n = end ? total : 1 + Math.floor((pages.scrollTop + pages.clientHeight / 3) / stride);
      if (page !== n) goTo(n, true, true);
    }, { passive: true });

    let lastSize;
    function build() {
      lastSize = [view.clientWidth, view.clientHeight];
      paired = layout.value === 'book' && view.clientWidth >= 820;
      range = spread(page, total, paired);
      prev.hidden = next.hidden = scrolling();
      pages.classList.toggle('continuous', scrolling());
      pages.classList.remove('swipe');
      byId('layoutName').textContent = layout.selectedOptions[0].textContent;
      const icons = { book: 'book-open', single: 'file-lines', scroll: 'scroll' };
      layout.parentElement.firstElementChild.className = 'fas fa-' + icons[layout.value];
      const whole = wholePage && zoom === 1;
      fitButton.setAttribute('aria-pressed', whole);
      fitButton.title = whole ? t('Fit the width') : t('Fit the whole page');
      fitButton.setAttribute('aria-label', fitButton.title);
      fitButton.querySelector('i').className = whole ? 'fas fa-arrows-left-right' : 'fas fa-expand';
      if (scrolling()) { buildScroll(); position(); } else showSpread();
      showPage();
    }

    layout.onchange = () => {
      storeSet('opdshelf:pdf-layout', layout.value);
      wholePage = preferredFit();
      zoom = 1;
      build();
      pages.focus({ preventScroll: true });
    };
    fitButton.onclick = () => {
      wholePage = !wholePage || zoom !== 1;
      storeSet(fitKey(), wholePage ? 'page' : 'width');
      zoom = 1;
      build();
    };
    byId('zoomIn').onclick = () => { zoom = Math.min(3, zoom * 1.2); build(); };
    byId('zoomOut').onclick = () => { zoom = Math.max(0.4, zoom / 1.2); build(); };
    new ResizeObserver(() => {
      if (lastSize[0] !== view.clientWidth || lastSize[1] !== view.clientHeight) build();
    }).observe(view);

    function turn(direction) {
      const n = adjacent(range, direction, total, paired);
      if (n !== null) goTo(n);
    }
    prev.onclick = () => turn(-1);
    next.onclick = () => turn(1);
    slider.max = total;
    slider.disabled = total === 1;
    slider.oninput = () => goTo(Number(slider.value));
    document.addEventListener('keydown', (e) => {
      if (scrolling() || e.defaultPrevented || e.altKey || e.metaKey || e.ctrlKey ||
          e.target.closest('input, select, textarea, dialog, .notes-panel, .toc')) return;
      if (e.key === ' ' && e.target.closest('button, a')) return;
      if (['ArrowLeft', 'PageUp'].includes(e.key) || (e.key === ' ' && e.shiftKey)) turn(-1);
      else if (['ArrowRight', 'PageDown', ' '].includes(e.key)) turn(1);
      else if (e.key === 'Home') goTo(1);
      else if (e.key === 'End') goTo(total);
      else return;
      e.preventDefault();
    });
    let touch;
    pages.addEventListener('touchstart', (e) => {
      touch = e.touches.length === 1 && pages.classList.contains('swipe') ? e.touches[0] : null;
    }, { passive: true });
    pages.addEventListener('touchcancel', () => { touch = null; });
    pages.addEventListener('touchend', (e) => {
      if (!touch || window.visualViewport?.scale > 1) return;
      const dx = e.changedTouches[0].clientX - touch.clientX;
      const dy = e.changedTouches[0].clientY - touch.clientY;
      if (Math.abs(dx) > 45 && Math.abs(dx) > Math.abs(dy) * 1.5) turn(dx < 0 ? 1 : -1);
      touch = null;
    }, { passive: true });
    build();
    return { currentPage: () => page, goTo, reveal };
  }

  window.PdfReader = { spread, adjacent, fit, mount };
})();
