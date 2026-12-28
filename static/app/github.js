"use strict";

// Reuse the catalogue dialog and same-origin, CSRF-protected API on both clients.
(() => {
  const call = (action, args = {}) => api("github", { action, ...args });
  const size = (n) =>
    n < 1024
      ? n + " B"
      : n < 1048576
        ? Math.ceil(n / 1024) + " KiB"
        : n < 1073741824
          ? (n / 1048576).toFixed(1) + " MiB"
          : Number((n / 1073741824).toFixed(2)) + " GiB";
  const source = (data) => data.repo + " · " + data.revision.slice(0, 8);
  const check = (checked = false) =>
    Object.assign(el("input"), { type: "checkbox", checked });
  const visible = (node) => node.isConnected && $("dialog").open;
  const active = (batch) => batch && (batch.waiting || batch.running);
  let poll,
    lastLink = "";

  function progress(batch, panel) {
    const busy = active(batch);
    const completed = batch.done + batch.failed + batch.cancelled;
    const parts = ["新增 " + (batch.done - batch.reused)];
    if (batch.reused) parts.push("复用 " + batch.reused);
    if (batch.failed) parts.push("失败 " + batch.failed);
    if (batch.cancelled) parts.push("取消 " + batch.cancelled);
    const title = el("strong", "", busy ? "正在导入" : "最近一次导入");
    const count = el("span", "", completed + " / " + batch.total);
    const bar = Object.assign(el("progress"), {
      max: batch.total,
      value: completed,
    });
    bar.setAttribute("aria-label", "GitHub 导入进度");
    const expanded = panel.querySelector("details")?.open;
    panel.hidden = false;
    panel.replaceChildren(
      row(title, el("span", "spacer"), count),
      el("small", "", source(batch)),
      bar,
      el("div", "", parts.join(" · ")),
    );
    if (batch.running) panel.append(el("small", "", batch.running));
    const actions = row();
    const change = async (action, btn) => {
      btn.disabled = true;
      try {
        const result = await call(action, { id: batch.id });
        if (visible(panel)) showProgress(result);
        else watch(result);
      } finally {
        btn.disabled = false;
      }
    };
    if (busy) {
      panel.append(
        el(
          "small",
          "",
          "关闭窗口后服务器会继续导入，可随时从「导入」查看进度。",
        ),
      );
      if (batch.waiting)
        actions.append(
          button("取消剩余文件", (e) => change("cancel", e.currentTarget)),
        );
    } else {
      if (batch.failed)
        actions.append(
          button("重试失败项", (e) => change("retry", e.currentTarget)),
        );
      if (batch.done && batch.shelf)
        actions.append(
          button("查看书架", () => {
            closeDialog();
            navigate(batch.shelf, { shelf: batch.shelf });
          }),
        );
      if (batch.convert)
        panel.append(
          el("small", "", "转换进度请到「书库管理 → 桌面任务」查看。"),
        );
    }
    if (batch.errors.length) {
      const details = el("details");
      details.open = expanded ?? !busy;
      details.append(el("summary", "", "失败原因"));
      for (const entry of batch.errors)
        details.append(el("small", "", entry.path + " · " + entry.note));
      panel.append(details);
    }
    if (actions.childElementCount) panel.append(actions);
  }
  // Only poll our own server while it has work. Closing the dialog does not cancel the batch.
  function watch(batch, panel) {
    clearTimeout(poll);
    poll = undefined;
    if (panel && visible(panel)) progress(batch, panel);
    if (!active(batch)) {
      update();
      if (!$("dialog").open)
        notify(
          "GitHub 导入结束 · 成功 " + batch.done + " · 失败 " + batch.failed,
        );
      return;
    }
    const timer = setTimeout(async () => {
      try {
        const next = await call("status");
        if (timer !== poll || !next) return;
        if (panel && visible(panel) && !active(next)) showProgress(next);
        else watch(next, panel);
      } catch (err) {
        if (timer === poll && panel && visible(panel))
          panel.append(
            el("small", "", err.message),
            button("重新查看", () => openImport()),
          );
      }
    }, 1500);
    poll = timer;
  }
  function showProgress(batch) {
    const panel = el("section", "gh-progress");
    modal(
      "GitHub 导入",
      panel,
      active(batch)
        ? button("在后台继续", closeDialog)
        : row(
            button("继续导入", () => openImport(lastLink)),
            button("完成", closeDialog, "btn btn-primary"),
          ),
    );
    watch(batch, panel);
  }
  function pick(data, url) {
    const title = el("div", "", source(data));
    title.title = data.revision;
    const header = row(
      title,
      el("span", "spacer"),
      button("更换链接", () => openImport(url), "btn btn-quiet"),
    );
    const { items } = data;
    if (!items.length) {
      modal(
        "GitHub 导入",
        header,
        el(
          "small",
          "",
          "没有可导入的书籍。已跳过 " +
            data.skipped +
            " 个不支持、空白或过大的文件。",
        ),
      );
      return;
    }
    const formats = { "": "全部格式 · " + items.length };
    for (const name of new Set(items.map((f) => f.format))) {
      formats[name] =
        name + " · " + items.filter((f) => f.format === name).length;
    }
    const format = select(formats),
      query = input("", "筛选文件名");
    format.setAttribute("aria-label", "文件格式");
    query.type = "search";
    query.setAttribute("aria-label", "筛选文件名");
    const all = check(),
      counter = el("small"),
      list = el("div", "gh-list");
    const shelf = input("", "目标书架（选填，可新建）");
    shelf.setAttribute("aria-label", "目标书架");
    const choices = el("datalist");
    choices.id = "gh-shelves";
    shelf.setAttribute("list", choices.id);
    api("shelves")
      .then((shelves) => {
        for (const s of shelves)
          if (!s.rule) choices.append(new Option(s.name, s.name));
      })
      .catch(() => {});
    const convert = check(),
      subscribe = check();
    const conversion = row(label("用桌面端转 EPUB", convert));
    const hint = el(
      "small",
      "",
      "仅转换缺少 EPUB 的书，优先 DOCX，其次 HTML / HTM、PDF。原件保留，电脑离线时任务排队。",
    );
    const limit = el(
      "small",
      "gh-limit",
      "每批最多 " +
        data.maxCount +
        " 个文件、" +
        size(data.maxBytes) +
        "，请分批选择。",
    );
    const selected = new Set();
    let remaining = data.maxBytes;
    for (const f of items) {
      if (selected.size === data.maxCount) break;
      if (!f.known && f.size <= remaining) {
        selected.add(f.path);
        remaining -= f.size;
      }
    }
    let shown,
      chosen,
      submitting = false;
    const start = button(
      "确认导入",
      async () => {
        $("error").textContent = "";
        submitting = start.disabled = true;
        try {
          const batch = await call("start", {
            preview: data.preview,
            watch: subscribe.checked,
            paths: chosen.map((f) => f.path),
            shelf: shelf.value.trim(),
            convert: !conversion.hidden && convert.checked,
          });
          lastLink = url.split(/[?#]/)[0];
          if (visible(start)) showProgress(batch);
          else watch(batch);
        } finally {
          submitting = false;
          count();
        }
      },
      "btn btn-primary",
    );
    function count() {
      chosen = shown.filter((f) => selected.has(f.path));
      const bytes = chosen.reduce((n, f) => n + f.size, 0);
      all.checked = chosen.length > 0 && chosen.length === shown.length;
      all.indeterminate = chosen.length > 0 && !all.checked;
      all.disabled = !shown.length;
      counter.textContent =
        "已选 " + chosen.length + " / " + shown.length + " · " + size(bytes);
      limit.hidden = chosen.length <= data.maxCount && bytes <= data.maxBytes;
      start.disabled = submitting || !chosen.length || !limit.hidden;
      conversion.hidden = !chosen.some(convertible);
      hint.hidden = conversion.hidden || !convert.checked;
    }
    function renderList() {
      const term = query.value.trim().toLowerCase();
      shown = items.filter(
        (f) =>
          (!format.value || f.format === format.value) &&
          f.path.toLowerCase().includes(term),
      );
      list.replaceChildren();
      for (const file of shown) {
        const box = check(selected.has(file.path));
        box.onchange = () => {
          if (box.checked) selected.add(file.path);
          else selected.delete(file.path);
          count();
        };
        const line = el("label");
        line.append(
          box,
          el("span", "", file.path),
          el("small", "", file.known ? "已入库" : size(file.size)),
        );
        list.append(line);
      }
      if (!shown.length) list.append(el("small", "", "没有匹配的文件"));
      list.scrollTop = 0;
      count();
    }
    format.onchange = query.oninput = renderList;
    convert.onchange = count;
    all.onchange = () => {
      for (const f of shown)
        if (all.checked) selected.add(f.path);
        else selected.delete(f.path);
      renderList();
    };
    renderList();
    const help = el(
      "small",
      "",
      (data.skipped ? "已跳过 " + data.skipped + " 个不符合条件的文件。" : "") +
        "只导入当前筛选中勾选的文件。相同内容复用原件，同目录同名的不同格式归为一本。",
    );
    modal(
      "GitHub 导入",
      header,
      row(query, format),
      row(label("全选当前", all), el("span", "spacer"), counter),
      list,
      help,
      shelf,
      choices,
      row(label("每 6 小时自动导入已选路径的新版本（保留旧版）", subscribe)),
      conversion,
      hint,
      limit,
      start,
    );
  }
  async function openImport(value = "") {
    const local = button("选择本地文件", () => {
      closeDialog();
      $("files").click();
    });
    local.prepend(icon("folder-open"));
    const url = input(value, "https://github.com/作者/仓库");
    url.setAttribute("aria-label", "GitHub 仓库或子目录链接");
    url.type = "url";
    const panel = el("section", "gh-progress");
    panel.hidden = true;
    const preview = button(
      "预览",
      async () => {
        $("error").textContent = "";
        const link = url.value.trim();
        if (!link) {
          url.focus();
          return;
        }
        preview.disabled = url.disabled = true;
        preview.textContent = "读取中…";
        try {
          const data = await call("preview", { url: link });
          if (visible(url)) pick(data, link);
        } finally {
          preview.disabled = url.disabled = false;
          preview.textContent = "预览";
        }
      },
      "btn btn-primary",
    );
    url.onkeydown = (e) => {
      if (e.key === "Enter") preview.click();
    };
    const github = el("section", "gh-link");
    github.append(
      el("strong", "", "从 GitHub 导入"),
      row(url, preview),
      el("small", "", "粘贴公开仓库或子目录链接，确认选择后才会下载。"),
    );
    const watches = el("section", "gh-progress");
    modal("导入书籍", local, github, panel, watches);
    async function subscriptions() {
      const sources = await call("watches");
      watches.replaceChildren();
      if (sources.length) watches.append(el("strong", "", "已订阅的导入源"));
      for (const source of sources) {
        const change = async (action) => {
          await call(action, { id: source.id });
          await subscriptions();
        };
        watches.append(
          el("small", "", source.url + " · " + source.note),
          row(
            button("检查更新", () => change("refresh")),
            button("取消订阅", () => change("unwatch")),
          ),
        );
      }
    }
    subscriptions().catch((err) => (watches.textContent = err.message));
    url.focus();
    try {
      const batch = await call("status");
      if (!visible(panel) || !batch) return;
      if (active(batch)) showProgress(batch);
      else progress(batch, panel);
    } catch (err) {
      if (visible(panel)) {
        panel.hidden = false;
        panel.textContent = "无法连接书库服务器：" + err.message;
      }
    }
  }
  $("add").onclick = () => openImport();
})();
