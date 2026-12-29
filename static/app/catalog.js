"use strict";
const $ = (id) => document.getElementById(id),
  root = document.documentElement,
  desktop = root.dataset.mode === "desktop";
const csrf = document.querySelector("meta[name=csrf]").content;
const states = {
  unread: "未读",
  want: "想读",
  reading: "在读",
  paused: "暂停",
  finished: "已读完",
  abandoned: "弃读",
};
const fields = {
  title: "书名",
  authors: "作者",
  identifier: "ISBN / 标识符",
  language: "语言",
  publisher: "出版社",
  date: "出版日期",
  series: "系列",
  series_index: "卷号",
  tags: "标签",
  shelves: "书架",
  rating: "评分",
  status: "阅读状态",
  description: "简介",
  cover_url: "封面网址",
};
const groups = ["tags", "authors", "shelves"];
const health = {
  ok: "正常",
  pending: "待校验",
  encrypted: "已加密",
  truncated: "疑似截断",
  invalid_epub: "EPUB 结构异常",
  invalid_pdf: "PDF 结构异常",
  hashed: "已计算哈希",
  hash_changed: "哈希变化",
  unavailable: "暂不可用",
  pdf_warning: "PDF 警告",
};
const query = { page: 1 },
  selection = new Set();
let books = [],
  choosing = false,
  seq = 0,
  timer;
const expandedWorks = new Set();
const navKey = "catalog.navigation.v2";
const scope = () => $("scope").querySelector('input:checked').value;
let navSeq = 0;
let navScroll = Number(storeGet(navKey + ".scroll")) || 0;
let textAfter = [0], nextHit = null, catalogHeading = '全部书籍';
let resultScroll = 0;
let currentPage, currentNav;
let scanTimer, indexTimer;
function remember() {
  const view = JSON.stringify({
    query, heading: catalogHeading, sort: $("sort").value,
    q: $("q").value, scope: scope(),
    cursors: scope() === "text" ? textAfter.slice(0, query.page) : undefined,
  });
  storeSet(navKey, view);
  return view;
}
function restore() {
  try {
    const saved = JSON.parse(storeGet(navKey));
    if (saved && Number.isSafeInteger(saved.query?.page) && saved.query.page > 0) {
      for (const key of ["page", "filter", "shelf", "missing"])
        if (Object.hasOwn(saved.query, key)) query[key] = saved.query[key];
      catalogHeading = saved.heading || "全部书籍";
      $("q").value = saved.q || "";
      if (saved.scope === 'text') {
        $("scope").querySelector('[value=text]').checked = true;
        if (Array.isArray(saved.cursors) && saved.cursors.length >= query.page && saved.cursors.every(Number.isSafeInteger)) textAfter = saved.cursors;
        else query.page = 1;
      }
      if ([...$("sort").options].some(o => o.value === saved.sort)) $("sort").value = saved.sort;
    }
  } catch { localStorage.removeItem(navKey); }
}
$("nav").onscroll = () => {
  navScroll = $("nav").scrollTop;
  storeSet(navKey + ".scroll", String(navScroll));
};
try { resultScroll = Number(sessionStorage.getItem(navKey + '.results')) || 0; } catch { }
window.addEventListener('pagehide', () => {
  try { sessionStorage.setItem(navKey + '.results', String($("results").scrollTop)); } catch { }
});
const el = (type, cls = "", text = "") =>
  Object.assign(document.createElement(type), {
    className: cls,
    textContent: text,
  });
const icon = (name) => el("i", "fas fa-" + name);
const row = (...nodes) => {
  const e = el("div", "field-row");
  e.append(...nodes);
  return e;
};
const button = (label, fn, cls = "btn") =>
  Object.assign(el("button", cls, label), { type: "button", onclick: fn });
const input = (value = "", placeholder = "") =>
  Object.assign(el("input", "input"), { value, placeholder });
const select = (dict, value) => {
  const s = el("select", "input");
  for (const [k, v] of Object.entries(dict)) s.add(new Option(v, k));
  if (value != null) s.value = value;
  return s;
};
const label = (text, e) => {
  const l = el("label", "", text);
  l.append(e);
  return l;
};
function notify(message, undo) {
  clearTimeout(timer);
  const t = $("toast");
  t.hidden = false;
  t.replaceChildren(message);
  if (undo)
    t.append(
      button(
        "撤销",
        async () => {
          await api("edit", { undo });
          notify("已撤销");
          await update();
        },
        "",
      ),
    );
  timer = setTimeout(() => (t.hidden = true), 5500);
}
function problem(e) {
  const msg = e.message || String(e);
  if ($("dialog").open) $("error").textContent = msg;
  else notify(msg);
}
window.addEventListener("unhandledrejection", (e) => problem(e.reason));
async function api(path, data) {
  const upload = data instanceof File;
  const r = await fetch("/api/v1/" + path, {
    method: upload ? "PUT" : data ? "POST" : "GET",
    headers: {
      "x-csrf-token": csrf,
      "content-type": upload ? "application/octet-stream" : "application/json",
    },
    body: upload ? data : JSON.stringify(data),
  });
  if (r.status === 401) {
    location.assign("/user/login");
    throw Error("请重新登录");
  }
  if (!r.ok)
    throw Error(
      (await r.json().catch(() => ({}))).error || "请求失败 " + r.status,
    );
  return r.json();
}
function modal(title, ...nodes) {
  $("error").textContent = "";
  $("caption").textContent = title;
  $("body").replaceChildren(...nodes);
  if (!$("dialog").open) $("dialog").showModal();
  $("dialog").scrollTop = 0;
  return $("body");
}
const closeDialog = () => $("dialog").close();
$("close").onclick = closeDialog;
$("dialog").onclick = (e) => {
  if (e.target === $("dialog")) closeDialog();
};
const compact = matchMedia('(max-width: 760px)');
function sidebar(show) {
  $("shelf").classList.toggle("open", compact.matches && show);
  $("shelf").classList.toggle("collapsed", !compact.matches && !show);
  $("menu").setAttribute("aria-expanded", String(show));
  $("shelf").querySelector('main').inert = compact.matches && show;
  if (show) {
    $("nav").scrollTop = navScroll;
    if (compact.matches) $("closeNav").focus();
  }
}
function restoreSidebar() {
  sidebar(!compact.matches && storeGet('catalog.collapsed') !== 'true');
}
restoreSidebar();
compact.addEventListener('change', restoreSidebar);
$("menu").onclick = () => {
  const show = $("menu").getAttribute('aria-expanded') !== 'true';
  if (!compact.matches) storeSet('catalog.collapsed', !show);
  sidebar(show);
};
$("scrim").onclick = $("closeNav").onclick = () => {
  if (!compact.matches) return;
  sidebar(false);
  $("menu").focus();
};
document.addEventListener('keydown', e => {
  if (e.key === 'Escape' && $("shelf").classList.contains('open') && !$("dialog").open) $("closeNav").click();
});
function navigate(name, params = {}) {
  clearTimeout(delay);
  catalogHeading = name;
  $("scope").querySelector('[value=catalog]').checked = true;
  setScope();
  for (const key of Object.keys(query)) delete query[key];
  Object.assign(query, params, { page: 1 });
  $("heading").textContent = name;
  $("q").value = "";
  $("closeNav").click();
  choose(false);
  update();
}
async function nav() {
  const myNav = ++navSeq;
  const [stats, shelves, tags, authors] = await Promise.all([
    api("stats"),
    api("shelves"),
    api("tags"),
    api("authors"),
  ]);
  if (myNav !== navSeq || document.activeElement?.id === 'authorQuery') return;
  if (query.shelf && !shelves.some(s => s.name === query.shelf)) {
    return navigate("全部书籍");
  }
  const { busy, message, pending } = stats;
  showNav([{ busy, message, pending, states: stats.states }, shelves, tags, authors]);
}
function showNav(data) {
  currentNav = data;
  const [stats, shelves, tags, authors] = data;
  const n = $("nav");
  const term = $("authorQuery")?.value ?? storeGet(navKey + ".author") ?? "";
  n.replaceChildren();
  const counts = Object.fromEntries(stats.states);
  function item(name, image, params = {}, count = "", parent = n) {
    const b = button("", () => navigate(name, params), "nav-item");
    b.append(
      icon(image),
      el("span", "label", name),
      el("span", "count", count),
    );
    b.title = name;
    b.setAttribute("aria-current", String(catalogHeading === name &&
      query.shelf === params.shelf && JSON.stringify(query.filter) === JSON.stringify(params.filter)));
    parent.append(b);
  }
  item(
    "全部书籍",
    "book",
    {},
    Object.values(counts).reduce((n, v) => n + v, 0),
  );
  item("收藏", "star", { filter: { field: "favorite", value: true } });
  for (const [k, fa] of Object.entries({
    want: "bookmark",
    reading: "book-open-reader",
    finished: "circle-check",
    unread: "book-open",
    paused: "pause",
    abandoned: "ban",
  }))
    item(
      states[k],
      fa,
      { filter: { field: "status", value: k } },
      counts[k] || "",
    );
  n.append(el("h2", "", "正文语言"));
  item("中文书", "language", {filter:{field:"language",op:"primary",value:"zh"}});
  item("英文书", "language", {filter:{field:"language",op:"primary",value:"en"}});
  const group = el("details", "authors");
  const toggle = el("summary", "nav-item");
  toggle.append(icon("user-pen"), el("span", "label", "按作者"), el("span", "count", authors.length), icon("chevron-down"));
  const authorQ = input(term, "查找作者");
  authorQ.id = "authorQuery";
  authorQ.setAttribute("aria-label", "查找作者");
  const authorList = el("div", "author-list");
  const drawAuthors = () => {
    const key = authorQ.value.trim().toLowerCase();
    authorList.replaceChildren();
    for (const a of authors) if (a.name.toLowerCase().includes(key))
      item(a.name, "user", {filter:{field:"authors",value:a.name}}, a.count, authorList);
    if (!authorList.childElementCount) authorList.append(el("small", "", "没有匹配的作者"));
  };
  authorQ.oninput = authorQ.oncompositionend = (e) => {
    if (shelfComposing(e) || storeGet(navKey + '.author') === authorQ.value) return;
    storeSet(navKey + ".author", authorQ.value);
    drawAuthors();
  };
  group.append(toggle, authorQ, authorList);
  group.open = storeGet(navKey + ".expanded") === "true";
  if (group.open) drawAuthors();
  group.ontoggle = () => {
    if (!group.isConnected) return;
    if (group.open && !authorList.childElementCount) drawAuthors();
    storeSet(navKey + ".expanded", String(group.open));
  };
  n.append(group, el("h2", "", "我的书架"));
  for (const s of shelves)
    item(s.name, s.rule ? "wand-magic-sparkles" : "layer-group", {
      shelf: s.name,
    });
  n.append(button("＋ 新建书架", () => createShelf(), "nav-item"));
  if (tags.length) n.append(el("h2", "", "标签"));
  for (const t of tags)
    item(t.name, "tag", { filter: { field: "tags", value: t.name } }, t.count);
  n.scrollTop = navScroll;
  $("sync").textContent = stats.busy
    ? "正在扫描…"
    : (stats.message || "正在准备书库") +
      (stats.pending ? " · " + stats.pending + " 项待同步" : "");
  clearTimeout(scanTimer);
  if (stats.busy) scanTimer = setTimeout(refresh, 1800);
}
function choose(value) {
  choosing = value;
  selection.clear();
  $("bulk").hidden = !value;
  $("continue").hidden = !showRecent() || !$("recent").childElementCount;
  $("select").textContent = value ? "取消" : "选择";
  render();
}
const readable = (f) =>
  f.present && ["EPUB", "KEPUB", "PDF", "TXT", "CBZ"].includes(f.format);
function workTitle(title) {
  const normalized = title
    .replace(
      /[（(]\s*(?:[^）)]*(?:译者|译本|译|英文版|德文版|法文版|原版|原著|英译本|中德对照|中英对照)[^）)]*)[）)]\s*$/g,
      "",
    )
    .replace(/[\s　]+/g, " ")
    .replace(/[：:，,。.!！?？、]/g, "")
    .trim();
  // 两种常见中文译名指向同一版《蓝皮书和棕皮书》。
  return normalized.replace(/^蓝皮书和褐皮书$/, "蓝皮书和棕皮书");
}
function workGroups(items) {
  const groups = new Map();
  for (const book of items) {
    const title = book.meta.title || "";
    // Do not hide translations inside a foreign-language card or vice versa.
    const language = (book.meta.language || "").toLowerCase().split(/[-_]/)[0];
    const key = JSON.stringify([language, book.meta.authors, /AI 翻译/.test(title), workTitle(title) || book.id]);
    const group = groups.get(key) || [];
    group.push(book);
    groups.set(key, group);
  }
  return [...groups.values()].map((versions) => ({
    id: versions[0].id,
    meta: versions[0].meta,
    files: versions.flatMap((v) => v.files),
    versions,
  }));
}
const recent = (book) =>
  book.meta.status === "unread"
    ? 0
    : Math.max(0, ...book.files.map((file) => Number(file.last_read) || 0));
function moreButton(book) {
  const more = button("", () => detail(book), "icon-btn book-more");
  more.title = "更多操作 · " + book.meta.title;
  more.setAttribute("aria-label", more.title);
  more.setAttribute("aria-haspopup", "dialog");
  more.append(icon("ellipsis"));
  return more;
}
function readLink(book, file, cls, text) {
  const link = Object.assign(el("a", cls, text), {
    href: "/read/" + file.id,
    title: "阅读 " + book.meta.title,
  });
  if (book.files.length > 1)
    link.onclick = () =>
      localStorage.setItem("catalog.file:" + book.id, file.id);
  return link;
}
// Request physical pixels, not CSS pixels. WebKitGTK's downsampling otherwise
// loses thin strokes, especially on the smaller Continue Reading cards.
function sizeCover(img) {
  const box = img.getBoundingClientRect();
  const px = n => Math.round(n * window.devicePixelRatio);
  const w = px(box.right) - px(box.left), h = px(box.bottom) - px(box.top);
  if (!w || !h) return;
  const url = img.dataset.thumb + '?v=2&w=' + w + '&h=' + h;
  if (img.getAttribute('src') !== url) img.src = url;
}
// Native lazy loading may fetch several screens at once. Only size and request
// visible cards and the next row, including after restoring the scroll offset.
const nearbyCovers = typeof IntersectionObserver === 'undefined' ? null :
  new IntersectionObserver(entries => {
    const view = $('results').getBoundingClientRect();
    for (const { target, isIntersecting, boundingClientRect: box } of entries) {
      if (!isIntersecting || !target.isConnected) continue;
      target.fetchPriority = box.bottom > view.top && box.top < view.bottom ? 'high' : 'low';
      sizeCover(target);
      nearbyCovers.unobserve(target);
    }
  }, { root: $('results'), rootMargin: '200px 0px' });
function watchCovers() {
  nearbyCovers?.disconnect();
  for (const img of $('results').querySelectorAll('img[data-thumb]')) {
    if (nearbyCovers) nearbyCovers.observe(img);
    else sizeCover(img);
  }
}
let resizeCovers;
function scheduleCovers() {
  clearTimeout(resizeCovers);
  resizeCovers = setTimeout(watchCovers, 150);
}
new ResizeObserver(scheduleCovers).observe($('results'));
window.addEventListener('resize', scheduleCovers);

function bookCover(meta, embedded) {
  const cover = el('div', 'thumb');
  const fallback = () => {
    cover.replaceChildren();
    placeholderCover(cover, meta.title, (meta.authors || []).join('、'));
  };
  if (meta.cover_url || embedded) {
    const img = Object.assign(el('img'), {
      loading: 'lazy', decoding: 'async', alt: '', referrerPolicy: 'no-referrer',
      onerror: () => {
        if (!embedded || !meta.cover_url) return fallback();
        img.onerror = fallback;
        img.dataset.thumb = '/thumb/' + embedded;
        sizeCover(img);
      },
    });
    const src = meta.cover_url || '/thumb/' + embedded;
    if (src.startsWith('/thumb/')) img.dataset.thumb = src;
    else img.src = src;
    cover.append(img);
  } else fallback();
  return cover;
}

const showRecent = () => !choosing && query.page === 1 && !query.filter && !query.shelf &&
  !query.missing && scope() === 'catalog' && !$("q").value.trim();
const rail = $("recent");
$("results").addEventListener('scroll', () => {
  $("results").parentElement.classList.toggle('scrolled', $("results").scrollTop > 1);
});
function railButtons() {
  const end = rail.scrollWidth - rail.clientWidth;
  $("recentPrev").hidden = $("recentNext").hidden = end < 2;
  $("recentPrev").disabled = rail.scrollLeft <= 1;
  $("recentNext").disabled = rail.scrollLeft >= end - 1;
}
rail.onscroll = railButtons;
new ResizeObserver(railButtons).observe(rail);
$("recentPrev").onclick = () => rail.scrollBy({ left: -rail.clientWidth * .85 });
$("recentNext").onclick = () => rail.scrollBy({ left: rail.clientWidth * .85 });
$("allReading").onclick = () => navigate('在读', { filter: { field: 'status', value: 'reading' } });
let lastRail;
function continueReading(items) {
  $("continue").hidden = !showRecent() || !items.length;
  const key = JSON.stringify(items);
  if (key === lastRail) return;
  lastRail = key;
  rail.replaceChildren();
  for (const item of items) {
    const link = el('a', 'resume');
    link.href = '/read/' + item.file;
    link.title = '继续阅读 · ' + item.title;
    link.onclick = () => storeSet('catalog.file:' + item.id, item.file);
    const info = el('div', 'resume-info');
    const meter = el('progress');
    meter.value = item.progress;
    meter.setAttribute('aria-label', '阅读进度');
    const percent = item.progress < .005 ? '<1%' : Math.round(item.progress * 100) + '%';
    info.append(el('strong', '', item.title), el('small', '', (item.authors || []).join('、') || '未知作者'),
      el('span', 'resume-status', item.format + ' · 已读 ' + percent), meter);
    link.append(bookCover(item, item.cover), info);
    rail.append(link);
  }
  railButtons();
}

// Keep decoded covers and focus on unchanged cards when revalidating a restored
// page. Book revisions cover metadata; file availability and preferences can
// also change independently. Selection controls are always rebuilt.
const cardKeys = new WeakMap();
function render() {
  const list = $("list");
  let index = 0;
  $("empty").hidden = !!books.length;
  $("selected").textContent = selection.size + " 本";
  for (const b of workGroups(books)) {
    const m = b.meta,
      files = b.files.filter((f) => f.present),
      formats = files.filter(readable),
      last = formats.length > 1 && storeGet("catalog.file:" + b.id),
      f = formats.find((file) => file.id === last) || formats[0],
      multiple = b.versions.length > 1,
      isExpanded = expandedWorks.has(b.id),
      chosen = b.versions.some((v) => selection.has(v.id));
    const previous = list.children[index++];
    const key = !choosing && JSON.stringify([
      b.versions.map(v => [v.id, v.rev]), b.files, f?.id, isExpanded,
    ]);
    if (key && cardKeys.get(previous) === key) continue;
    const card = el(
      "article",
      "book work-card" +
        (chosen ? " selected" : "") +
        (isExpanded ? " expanded" : ""),
    );
    card.setAttribute("aria-label", m.title);
    const cover = bookCover(m, files.find((file) => file.cover)?.id);
    const name = el("div", "name"),
      title = el("div", "book-title");
    if (choosing) {
      const box = Object.assign(el("input", "check"), {
        type: "checkbox",
        checked: chosen,
      });
      box.onchange = () => {
        for (const version of b.versions) {
          if (box.checked) selection.add(version.id);
          else selection.delete(version.id);
        }
        card.classList.toggle("selected", box.checked);
        $("selected").textContent = selection.size + " 本";
      };
      const choice = el("label", "book-open", m.title);
      choice.append(box);
      title.append(choice);
    } else {
      const open = multiple
        ? button(
            m.title,
            () => {
              if (isExpanded) expandedWorks.delete(b.id);
              else expandedWorks.add(b.id);
              render();
            },
            "book-open work-toggle",
          )
        : f
          ? readLink(b, f, "book-open", m.title)
          : button(m.title, () => detail(b), "book-open");
      if (multiple) {
        open.title = isExpanded ? "收起译本" : "展开并选择译本";
        open.setAttribute("aria-expanded", String(isExpanded));
      }
      if (f) open.setAttribute("aria-label", open.title);
      title.append(open, moreButton(b.versions[0]));
      if (multiple) {
        const hint = el("small", "edition-hint", `${b.versions.length} 个译本`);
        title.append(hint);
      }
    }
    name.append(
      title,
      el("small", "", (m.authors || []).join("、") || "未知作者"),
    );
    const links = el("div", "actions");
    links.append(
      el(
        "small",
        "",
        (m.favorite ? "★  " : "") +
          (files.map((a) => a.format).join(" · ") || "文件缺失") +
          (m.status !== "unread" && m.progress ? "  " + Math.round(m.progress * 100) + "%" : ""),
      ),
    );
    card.append(cover, name, links);
    if (multiple && !choosing) {
      const editions = el("div", "edition-list");
      editions.inert = !isExpanded;
      editions.setAttribute("aria-label", "选择译本");
      for (const version of [...b.versions].sort(
        (a, c) => recent(c) - recent(a),
      )) {
        const available = version.files.filter(
          (file) => file.present && readable(file),
        );
        const versionName = version.meta.title || "未命名译本";
        const row = el("div", "edition-row");
        const label = el("div", "edition-name");
        label.append(
          el("strong", "", versionName),
          el(
            "small",
            "",
            (version.meta.authors || []).join("、") || "未知作者",
          ),
        );
        if (recent(version))
          label.append(el("small", "edition-recent", "最近读过"));
        row.append(label);
        if (available.length) {
          const read = readLink(
            version,
            available[0],
            "btn btn-primary",
            "阅读",
          );
          read.onclick = () =>
            localStorage.setItem("catalog.file:" + version.id, available[0].id);
          row.append(read);
        } else row.append(el("small", "", "文件缺失"));
        row.append(moreButton(version));
        editions.append(row);
      }
      card.append(editions);
    }
    if (key) cardKeys.set(card, key);
    if (previous) previous.replaceWith(card);
    else list.append(card);
  }
  while (list.childElementCount > index) list.lastElementChild.remove();
  watchCovers();
}
function searchHint() {
  const text = scope() === 'text';
  const q = $("q");
  q.title = text ? '搜索全库 EPUB 正文' : '搜索书名、作者、ISBN 或文件名';
  q.placeholder = q.clientWidth >= 210 ? q.title : text ? '搜索正文' : '搜索书库';
}
new ResizeObserver(searchHint).observe($("q"));
function setScope() {
  const textMode = scope() === "text";
  $("heading").textContent = textMode ? '全库正文' : catalogHeading;
  for (const id of ["filter", "view", "select"]) $(id).hidden = textMode;
  $("sort").parentElement.hidden = textMode;
  $("results").classList.toggle("passages", textMode);
  searchHint();
  $("q").maxLength = textMode ? 96 : 1024;
  if (textMode) $("q").value = Array.from($("q").value).slice(0, 96).join('');
}
$("scope").onchange = () => {
  clearTimeout(delay);
  choose(false);
  setScope();
  query.page = 1;
  load();
  if (!document.activeElement?.matches('#scope input:focus-visible')) $("q").focus();
};
async function searchText(mySeq, background) {
  const q = $("q").value.trim();
  if (query.page === 1) textAfter = [0];
  if (!background) {
    $("pager").hidden = true;
    $("count").textContent = "正在检索…";
    $("list").replaceChildren();
    $("empty").hidden = true;
  }
  const result = await api("fulltext", { q, after: textAfter[query.page - 1] });
  if (mySeq !== seq) return;
  if (result.ready + result.failed < result.total) {
    indexTimer = setTimeout(() => {
      if (mySeq === seq && !document.hidden) refresh();
    }, 10000);
  }
  nextHit = result.next;
  $("count").textContent = "全库 EPUB · 已索引 " + result.ready + "/" + result.total + (result.failed ? " · 未能索引 " + result.failed : "");
  $("pages").textContent = "第 " + query.page + " 页";
  $("pager").hidden = !nextHit && query.page === 1;
  $("prev").disabled = query.page === 1;
  $("next").disabled = !nextHit;
  $("empty").hidden = !!result.items.length;
  $("empty").textContent = !q ? "输入词语或短语，搜索所有已索引的 EPUB。" : "已索引的正文中没有匹配内容";
  const passages = document.createDocumentFragment();
  for (const item of result.items) {
    const link = el("a", "passage");
    const excerpt = el("p");
    const parts = item.snippet.split(/[\x01\x02]/);
    parts.forEach((part, i) => excerpt.append(i % 2 ? el("mark", "", part) : part));
    link.href = "/read/" + item.file + "#" + new URLSearchParams({
      section: item.section, hit: parts[1] || q,
      before: parts[0].replace(/^…/, '').slice(-32), after: (parts[2] || '').replace(/…$/, '').slice(0, 32),
    });
    link.append(el("strong", "", item.title), el("small", "", (item.authors || []).join("、") + " · 第 " + (item.section + 1) + " 节"), excerpt);
    passages.append(link);
  }
  $("list").replaceChildren(passages);
  if (!background) restoreScroll();
}
function restoreScroll() {
  $("results").scrollTop = resultScroll;
  resultScroll = 0;
}
async function load(background = false) {
  clearTimeout(indexTimer);
  const mySeq = ++seq;
  const view = remember();
  if (!showRecent()) $("continue").hidden = true;
  if (scope() === "text") return searchText(mySeq, background);
  $("empty").textContent = "没找到书籍";
  const [result, ongoing] = await Promise.all([
    api("catalog", { ...query, limit: 100, q: $("q").value, sort: $("sort").value }),
    showRecent() ? api('continue-reading').catch(() => background ? currentPage?.ongoing : null) : null,
  ]).catch(error => {
    if (mySeq === seq && !currentPage) {
      $("list").replaceChildren();
      $("count").textContent = "书库加载失败";
    }
    throw error;
  });
  if (mySeq !== seq) return;
  const lastPage = Math.max(1, Math.ceil(result.total / result.limit));
  if (query.page > lastPage) {
    query.page = lastPage;
    return load();
  }
  showPage({ view, result, ongoing, lastPage }, background);
}
function showPage(page, background) {
  currentPage = page;
  const { result, ongoing, lastPage } = page;
  if (showRecent()) continueReading(ongoing?.items || []);
  books = result.items;
  $("count").textContent = result.total + " 本";
  $("pages").textContent = query.page + " / " + lastPage;
  $("pager").hidden = lastPage <= 1;
  $("prev").disabled = query.page <= 1;
  $("next").disabled = query.page >= lastPage;
  $("filter").classList.toggle("active", !!query.filter);
  render();
  if (!background) restoreScroll();
}
const update = (background = false) => Promise.all([load(background), nav()]);
function refresh() {
  if (shelfComposing() || document.activeElement?.id === 'authorQuery') {
    clearTimeout(scanTimer);
    scanTimer = setTimeout(refresh, 1800);
    return;
  }
  return update(true);
}
let delay;
$("q").oncompositionstart = () => clearTimeout(delay);
$("q").oninput = $("q").oncompositionend = (e) => {
  clearTimeout(delay);
  if (shelfComposing(e)) return;
  delay = setTimeout(() => {
    query.page = 1;
    load();
  }, 240);
};
$("sort").onchange = () => {
  query.page = 1;
  load();
};
$("prev").onclick = () => {
  query.page--;
  load();
};
$("next").onclick = () => {
  if (scope() === "text") textAfter[query.page] = nextHit;
  query.page++;
  load();
};
function view(grid) {
  $("results").classList.toggle("grid", grid);
  scheduleCovers();
  $("view").replaceChildren(icon(grid ? "list" : "grip"));
  storeSet("catalog.grid", grid);
}
$("view").onclick = () => view(!$("results").classList.contains("grid"));
view(storeGet("catalog.grid") !== "false");
$("select").onclick = () => choose(!choosing);
$("checkPage").onclick = () => {
  for (const b of books) selection.add(b.id);
  render();
};
$("batch").onclick = () => {
  if (!selection.size) return notify("请先选择书籍");
  editor([...selection]);
};
const convertible = (f) => ["PDF", "DOCX", "HTM", "HTML"].includes(f.format);
$("files").onchange = async (e) => {
  const files = [...e.target.files];
  e.target.value = "";
  let ok = 0;
  const fail = [];
  for (const file of files) {
    notify("正在导入 " + file.name);
    try {
      await api("upload/" + encodeURIComponent(file.name), file);
      ok++;
    } catch (err) {
      fail.push(file.name + " · " + err.message);
    }
  }
  await update();
  notify("已导入 " + ok + " 本 " + fail.join("、"));
};
async function save(ids, patch, options = {}) {
  const r = await api("edit", { ids, patch, ...options });
  closeDialog();
  choose(false);
  await update();
  notify(patch.status === "unread" ? "已标为未读，保留上次阅读位置" : "已保存", r.undo);
}
function linkMissing(b, f) {
  const term = input("", "按新路径筛选"),
    results = el("div");
  const search = async () => {
    const items = await api("relink", {
      action: "candidates",
      file: f.id,
      q: term.value,
    });
    results.replaceChildren(
      el("small", "", "同格式、同大小候选（最多 50 项）：" + items.length),
    );
    for (const item of items) {
      results.append(
        row(
          el(
            "span",
            "",
            item.title +
              " · " +
              item.path +
              (item.verified ? " · 哈希一致" : " · 内容未验证"),
          ),
          button("选择", () =>
            modal(
              "确认合并到「" + b.meta.title + "」",
              el(
                "p",
                "",
                item.path +
                  " → " +
                  f.path +
                  "（缺失）。仅更改新文件的书目归属，不覆盖旧书目资料，不移动网盘原件。未验证时请自行核对内容。",
              ),
              button("返回", () => linkMissing(b, f)),
              button("确认合并", async () => {
                await api("relink", {
                  action: "link",
                  missing: f.id,
                  file: item.file,
                  from: item.book,
                  to: b.id,
                  path: item.path,
                });
                closeDialog();
                await load();
                notify("已合并，可在目标书目详情撤销");
              }),
            ),
          ),
        ),
      );
    }
  };
  modal(
    "匹配网盘文件",
    el("p", "", f.path),
    row(term, button("查找", search)),
    results,
  );
  return search();
}
function detail(b) {
  const m = b.meta;
  const body = modal(
    m.title,
    el(
      "small",
      "",
      [m.authors?.join("、"), m.publisher, m.language, m.date]
        .filter(Boolean)
        .join(" · "),
    ),
  );
  if (m.status !== "unread") {
    body.append(row(
      button("标为未读", () => save([b.id], { status: "unread" })),
      el("small", "", "保留上次阅读位置、书签和笔记"),
    ));
  }
  for (const f of b.files) {
    const r = row();
    if (!desktop && f.source === "dav") {
      if (f.linked)
        r.append(
          button("撤销合并", async () => {
            await api("relink", { action: "undo", file: f.id });
            closeDialog();
            await load();
          }),
        );
      else if (!f.present)
        r.append(button("匹配网盘文件", () => linkMissing(b, f)));
    }
    if (f.present) {
      if (readable(f))
        r.append(readLink(b, f, "btn btn-primary", "阅读 " + f.format));
      r.append(
        Object.assign(el("a", "btn", "下载"), {
          href: "/download/" + f.id,
          download: f.path.split("/").pop(),
        }),
      );
      if (
        navigator.userAgent.includes("OPDShelf-iOS") &&
        ["PDF", "EPUB", "KEPUB"].includes(f.format)
      )
        r.append(
          Object.assign(el("a", "btn", "保存到离线书架"), {
            href: "/download/" + f.id + "?offline=1",
          }),
        );
      if (desktop)
        r.append(
          button(f.pinned ? "取消固定" : "固定离线", async () => {
            await api("sync", { file: f.id, pin: !f.pinned });
            closeDialog();
            await load();
            notify("离线设置已保存");
          }),
        );
      for (const kind of convertible(f) ? ["convert", "check"] : ["check"])
        r.append(
          button(kind === "convert" ? "转 EPUB" : "深度检查", async () => {
            await api("jobs", { action: "create", kind, file: f.id });
            closeDialog();
            notify("已加入桌面任务队列");
          }),
        );
    }
    body.append(
      el(
        "small",
        "",
        f.path +
          " · " +
          Math.ceil(f.size / 1024) +
          " KiB · " +
          (f.present ? health[f.health] || f.health : "文件缺失"),
      ),
      r,
    );
    if (f.sha) {
      const d = el("details");
      d.append(el("summary", "", "SHA-256"), el("small", "", f.sha));
      body.append(d);
    }
  }
  body.append(
    row(
      button("编辑", () => editor([b.id], m)),
      button("搜索元数据", () => lookup(b)),
      button(m.favorite ? "取消收藏" : "收藏", () =>
        save([b.id], { favorite: !m.favorite }),
      ),
    ),
    el(
      "small",
      "",
      [states[m.status], m.series, m.tags?.join(" · "), m.shelves?.join(" · ")]
        .filter(Boolean)
        .join("  /  "),
    ),
    el("p", "", m.description || ""),
  );
}
function editor(ids, meta) {
  const body = modal(
    meta ? "编辑书目" : "批量编辑 · " + ids.length + " 本",
    el(
      "small",
      "",
      meta
        ? "多个作者、标签、书架用顿号分隔。"
        : "留空表示不修改。标签和书架会追加。",
    ),
  );
  const controls = {};
  for (const [k, title] of Object.entries(fields)) {
    if (
      !meta &&
      ["title", "identifier", "description", "cover_url"].includes(k)
    )
      continue;
    const before = meta?.[k] ?? "";
    const c =
      k === "status"
        ? select({ "": "保持原样", ...states }, before)
        : k === "description"
          ? Object.assign(el("textarea", "input"), { value: before })
          : input(Array.isArray(before) ? before.join("、") : before);
    controls[k] = [c, c.value];
    body.append(label(title, c));
  }
  body.append(
    button(
      "保存修改",
      async () => {
        const patch = {};
        for (const [k, [c, old]] of Object.entries(controls)) {
          const v = c.value.trim();
          if (v === old || (!meta && !v) || (!v && k === "status")) continue;
          patch[k] = groups.includes(k)
            ? v
                .split(/[、,，]/)
                .map((x) => x.trim())
                .filter(Boolean)
            : k === "rating"
              ? Number(v)
              : v;
        }
        for (const name of patch.shelves || []) {
          if (!(await api("shelves")).some((s) => s.name === name))
            await api("shelves", { name });
        }
        await save(ids, patch, { append: !meta });
      },
      "btn btn-primary",
    ),
  );
}
function lookup(b) {
  const q = input(b.meta.title, "书名、作者、ISBN 或文件名");
  const results = el("div");
  const search = async () => {
    results.textContent = "正在查询…";
    const r = await api("metadata", { q: q.value, target: b.meta });
    results.replaceChildren(
      el(
        "small",
        "",
        r.items.length +
          " 条候选" +
          (r.failed.length ? " · 暂不可用 " + r.failed.join("、") : ""),
      ),
    );
    for (const x of r.items) {
      const m = x.meta;
      const btn = button(
        "",
        () => {
          const body = modal(
            "选择需要写入的字段",
            el("small", "", x.source + " · " + x.score + " 分"),
          );
          const patch = {};
          for (const [k, v] of Object.entries(m)) {
            const box = Object.assign(el("input"), {
              type: "checkbox",
              checked: !b.meta[k]?.length,
            });
            const sync = () => {
              if (box.checked) patch[k] = v;
              else delete patch[k];
            };
            box.onchange = sync;
            sync();
            body.append(row(label(fields[k], box), el("span", "", String(v))));
          }
          body.append(
            button(
              "应用所选字段",
              () => save([b.id], patch),
              "btn btn-primary",
            ),
          );
        },
        "source",
      );
      if (m.cover_url)
        btn.append(
          Object.assign(el("img"), {
            src: m.cover_url,
            referrerPolicy: "no-referrer",
            loading: "lazy",
            alt: "",
          }),
        );
      const info = el("div", "", m.title);
      info.append(
        el(
          "small",
          "",
          [m.authors?.join("、"), m.publisher, m.identifier]
            .filter(Boolean)
            .join(" · "),
        ),
        el("small", "", x.source + " · " + x.match + " · " + x.score + " 分"),
      );
      btn.append(info);
      results.append(btn);
    }
  };
  modal("多源匹配", row(q, button("搜索", search)), results);
  q.onkeydown = (e) => {
    if (e.key === "Enter") search();
  };
  search();
}
$("fill").onclick = async () => {
  if (!selection.size) return notify("请先选择书籍");
  const targets = books.filter((b) => selection.has(b.id));
  if (targets.length !== selection.size) return notify("请在同一页选择要联网补齐书目信息的书");
  const log = modal(
    "联网补齐所选书籍的书目信息",
    el(
      "small",
      "",
      "只填写缺失的作者、出版社、简介等，不覆盖已有资料。仅采用 ISBN 一致或书名与作者均匹配的结果。关闭窗口可停止后续查询。",
    ),
  );
  for (const b of targets) {
    if (!$("dialog").open || !log.isConnected) break;
    const r = await api("metadata", { q: b.meta.title, target: b.meta });
    const x = r.items[0];
    if (!x || x.score < 90) {
      log.append(el("small", "", b.meta.title + " · 跳过"));
      continue;
    }
    const result = await api("edit", {
      ids: [b.id],
      fill: true,
      patch: x.meta,
    });
    log.append(
      row(
        b.meta.title + " · " + x.source,
        button("撤销", async (e) => {
          await api("edit", { undo: result.undo });
          e.target.disabled = true;
          await update();
        }),
      ),
    );
    await new Promise((resolve) => setTimeout(resolve, 1000));
  }
  await update();
};
function createShelf(rule = null) {
  const name = input("", "书架名称");
  modal(
    rule ? "保存智能书架" : "新建书架",
    name,
    el(
      "small",
      "",
      rule
        ? "符合本次筛选的书会自动加入。"
        : "在编辑书目中填写书架名即可加入，同一本书可放到多个书架。",
    ),
    button(
      "创建",
      async () => {
        await api("shelves", { name: name.value, rule });
        closeDialog();
        await nav();
        notify("书架已创建");
      },
      "btn btn-primary",
    ),
  );
  name.focus();
}
function rules(initial) {
  const node = el("div", "rule"),
    op = select(
      { and: "全部符合", or: "任一符合", not: "排除以下条件" },
      initial?.rules ? initial.op : "and",
    ),
    children = el("div", "rule");
  function add(v) {
    let r;
    if (v.rules) {
      r = rules(v);
    } else {
      const k = select(
        {
          ...fields,
          format: "格式",
          size: "字节数",
          health: "健康状态",
          added: "加入时间",
          modified: "修改时间",
          progress: "进度 %",
          path: "文件路径",
          favorite: "收藏",
        },
        v.field || "authors",
      );
      const cmp = select(
        {
          contains: "包含",
          eq: "等于",
          gt: "大于",
          lt: "小于",
          ge: "至少",
          le: "至多",
        },
        v.op || (v.field ? "eq" : "contains"),
      );
      let val = input();
      const change = () => {
        if (k.value === "language" && !cmp.querySelector('[value="primary"]')) {
          cmp.add(new Option("主语言是", "primary"));
          if (v.op === "primary") cmp.value = "primary";
        } else if (k.value !== "language") {
          cmp.querySelector('[value="primary"]')?.remove();
        }
        const options = {
          status: states,
          health,
          favorite: { 1: "是", 0: "否" },
        }[k.value];
        const next = options
          ? select(options, v.value === true ? "1" : v.value)
          : input(v.value ?? "", "条件值");
        if (options) cmp.value = "eq";
        if (
          ["added", "modified", "size", "progress", "rating"].includes(
            k.value,
          ) &&
          cmp.value === "contains"
        )
          cmp.value = "ge";
        if (k.value === "progress" && typeof v.value === "number")
          next.value = String(100 * v.value);
        if (["size", "rating", "progress"].includes(k.value))
          next.type = "number";
        if (["added", "modified"].includes(k.value)) {
          next.type = "date";
          if (typeof v.value === "number") next.valueAsNumber = v.value * 1000;
        }
        val.replaceWith(next);
        val = next;
      };
      r = row(k, cmp, val);
      k.onchange = change;
      change();
      r.read = () => {
        let value = val.value;
        if (["size", "rating", "progress", "favorite"].includes(k.value))
          value = Number(value);
        if (k.value === "progress") value /= 100;
        if (val.type === "date") value = val.valueAsNumber / 1000;
        return { field: k.value, op: cmp.value, value };
      };
    }
    r.append(button("×", () => r.remove(), "icon-btn"));
    children.append(r);
  }
  node.append(
    row(
      op,
      button("＋ 条件", () => add({})),
      button("＋ 分组", () => add({ op: "and", rules: [{}] })),
    ),
    children,
  );
  (initial?.rules || [initial || {}]).forEach(add);
  node.read = () => {
    const parts = [...children.children].map((c) => c.read());
    return {
      op: op.value,
      rules:
        op.value === "not" && parts.length > 1
          ? [{ op: "and", rules: parts }]
          : parts,
    };
  };
  return node;
}
$("filter").onclick = () => {
  const r = rules(query.filter);
  modal(
    "高级筛选",
    r,
    row(
      button(
        "应用",
        async () => {
          const filter = r.read();
          await api("filters", { filter, limit: 1 });
          closeDialog();
          navigate("筛选结果", { filter });
        },
        "btn btn-primary",
      ),
      button("另存为智能书架", () => createShelf(r.read())),
      button("清除", () => {
        closeDialog();
        navigate("全部书籍");
      }),
    ),
  );
};
async function manage() {
  const body = modal("书库管理");
  const stats = await api("stats");
  body.append(el("small", "", stats.message || ""));
  if (!desktop)
    body.append(
      row(
        button("重新扫描目录", async () => {
          await api("scan", {});
          closeDialog();
          notify("已开始扫描");
          setTimeout(update, 500);
        }),
        button("文件检查与查重", checks),
        button("查看缺失", () => {
          closeDialog();
          navigate("缺失文件", { missing: true });
        }),
      ),
    );
  body.append(
    row(
      button("桌面任务", async () => {
        const j = modal(
          "桌面任务",
          el("small", "", "桌面端上线后自动领取，原件始终保留。"),
        );
        for (const t of await api("jobs")) {
          j.append(
            el("div", "", t.path),
            el(
              "small",
              "",
              (t.kind === "check" ? "深度检查" : "转 EPUB") +
                " · " +
                {
                  waiting: "排队中",
                  running: "进行中",
                  done: "已完成",
                  failed: "失败",
                }[t.state] +
                (t.result === "needs_ocr" ? " · 需要 OCR" : ""),
            ),
          );
        }
      }),
      button("新建书架", () => createShelf()),
    ),
  );
  for (const x of stats.conflicts)
    body.append(
      row(
        "同步冲突 · " + (fields[x.field] || x.field),
        button("本机 " + x.mine, () => resolve(x, true)),
        button("服务器 " + x.theirs, () => resolve(x, false)),
      ),
    );
  const lang = select(
    { zh: "简体中文", en: "English", es: "Español" },
    localStorage.getItem("reader.lang") || "zh",
  );
  lang.onchange = () => {
    storeSet("reader.lang", lang.value);
    language();
  };
  body.append(label("阅读器语言", lang));
  if (root.dataset.login === "1")
    body.append(button("退出登录", () => $("logout").submit()));
}
async function resolve(x, mine) {
  await api("sync", { resolve: x.book, field: x.field, mine });
  closeDialog();
  await update();
}
async function checks() {
  const r = await api("maintenance");
  const box = modal(
    "文件检查与查重",
    el(
      "small",
      "",
      "今日后台已读 " +
        (Number(r.bytes) / 1048576).toFixed(2) +
        " MiB。重复文件只报告，不会自动删除。",
    ),
  );
  const act = async (action) => {
    await api("maintenance", { action });
    checks();
  };
  box.append(
    row(
      button(r.paused ? "继续校验" : "暂停校验", () =>
        act(r.paused ? "resume" : "pause"),
      ),
      button("重新校验", () => act("recheck")),
      button("刷新", checks),
    ),
  );
  for (const [k, n] of r.counts)
    box.append(el("small", "", (health[k] || k) + " · " + n + " 个文件"));
  box.append(el("h3", "", "完全重复 · " + r.duplicates.length + " 组"));
  for (const d of r.duplicates) box.append(el("small", "", d.paths));
  for (const [t, n] of r.similar)
    box.append(el("small", "", "疑似重复 · " + t + " × " + n));
  for (const [p, h] of r.problems)
    box.append(el("small", "", p + " · " + (health[h] || h)));
}
$("manage").onclick = manage;
function language() {
  document.cookie =
    "opdshelf_lang=" +
    (storeGet("reader.lang") || "zh") +
    "; Path=/; Max-Age=31536000; SameSite=Lax";
}
// A large book can evict the entire page from WebKit's back/forward cache.
// Keep at most one catalog response in this tab, never in desktop preferences.
// Don't cache authenticated libraries, search passages, or conflict records.
const returnKey = navKey + '.return';
const catalogEntry = window.navigation?.currentEntry;
function saveReturnView(e) {
  if (root.dataset.login !== '0' || scope() !== 'catalog' || !currentPage || !currentNav ||
      !e.destination.url?.startsWith(location.origin + '/read/')) return;
  try {
    const data = JSON.stringify({ entry: catalogEntry.key, time: Date.now(), page: currentPage, nav: currentNav });
    if (data.length <= 512 * 1024) sessionStorage.setItem(returnKey, data);
  } catch { /* Optional: storage may be disabled or full. */ }
}
function restoreReturnView() {
  if (!catalogEntry) return false;
  try {
    const data = sessionStorage.getItem(returnKey);
    sessionStorage.removeItem(returnKey);
    if (!data || root.dataset.login !== '0' || scope() !== 'catalog' ||
        performance.getEntriesByType('navigation')[0]?.type !== 'back_forward') return false;
    const saved = JSON.parse(data);
    if (saved.entry !== catalogEntry.key || !Number.isFinite(saved.time) || Date.now() - saved.time > 6 * 3600000 ||
        saved.page.view !== storeGet(navKey)) return false;
    showNav(saved.nav);
    showPage(saved.page, false);
    return true;
  } catch { return false; }
}
// /admin uses no-referrer, so only the explicit marker identifies our entry
// to the reader. No credentials, queries or book data go into history.
if (catalogEntry) {
  try {
    window.navigation.updateCurrentEntry({ state: { opdshelf: 'catalog' } });
    window.navigation.addEventListener('navigate', saveReturnView);
  } catch { /* The ordinary reader link still works without history state. */ }
}
language();
restore();
setScope();
const restored = restoreReturnView();
if (!restored && scope() === 'catalog') {
  // Direct visits and private libraries have no previous page to paint.
  $('count').textContent = '正在加载…';
  const card = el('div', 'book work-card');
  card.inert = true;
  card.append(el('div', 'thumb'));
  for (let i = 0; i < 16; i++) $('list').append(card.cloneNode(true));
}
update(restored);
window.addEventListener('pageshow', (e) => {
  if (!e.persisted) return;
  try { sessionStorage.removeItem(returnKey); } catch { }
  refresh();
});
if (desktop)
  setInterval(() => {
    if (!$("dialog").open && !choosing && !document.hidden) {
      refresh();
    }
  }, 15000);
