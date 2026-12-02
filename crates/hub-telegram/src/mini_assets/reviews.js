"use strict";

const reviewPanel = (() => {
  const statuses = {
    pending: "Ожидает запуска", queued: "В очереди", running: "Агент работает", review: "Результат готов",
    publishing: "Публикуется", done: "Завершено", skipped: "Пропущено", stale: "Устарело", failed: "Ошибка"
  };
  const historyStates = new Set(["done", "skipped", "stale", "failed"]);
  const drafts = new Map();
  const encoder = new TextEncoder();
  const validBody = body => Boolean(body.trim()) && encoder.encode(body).length <= 16 * 1024;
  let selectedId = null;
  let card = null;
  let jobs = [];
  let history = false;
  let confirming = false;
  let mustRefresh = false;

  function initialize() {
    byId("review-queue").addEventListener("click", () => filter(false));
    byId("review-history").addEventListener("click", () => filter(true));
    setInterval(() => {
      if (section !== "reviews" || document.hidden || !draftScope || !navigator.onLine || mutating ||
          byId("refresh").disabled || !canRefresh() || byId("review-card").contains(document.activeElement)) return;
      if (selectedId === null || ["queued", "running", "publishing"].includes(card?.status)) refresh(false);
    }, 15000);
  }

  function clear() {
    drafts.clear();
    jobs = [];
    selectedId = card = null;
    confirming = mustRefresh = history = false;
    byId("review-card").replaceChildren();
    byId("review-list").replaceChildren();
  }

  function button(label, click, style) {
    const node = element("button", label, style);
    node.type = "button";
    node.addEventListener("click", click);
    return node;
  }

  function link(label, value) {
    if (!value) return null;
    try {
      const url = new URL(value);
      if (!["https:", "http:"].includes(url.protocol) || url.username || url.password) return null;
      const anchor = element("a", label + " ", "topic");
      anchor.href = url.href;
      anchor.rel = "noopener noreferrer";
      anchor.target = "_blank";
      anchor.append(icon("arrow-square-out"));
      return anchor;
    } catch { return null; }
  }

  function state(job) {
    const badge = element("span", statuses[job.status] || job.status, "status");
    badge.dataset.state = job.attention ? "review" : job.status;
    return badge;
  }

  function group(label, entries) {
    const group = element("section", "", "group");
    const heading = element("h2", label + " ");
    heading.append(element("span", entries.length, "count"));
    const rows = element("div", "", "rows");
    for (const job of entries) {
      const row = button("", () => open(job.id), "row");
      const marker = element("span", "", "project-icon");
      marker.append(icon(job.source_branch || job.target_branch ? "git-branch" : "robot"));
      const content = element("span", "");
      const meta = element("span", "", "row-meta");
      meta.append(state(job), element("span", job.bot_name), element("span", backendName(job.agent)));
      content.append(element("span", job.repository, "project"), element("strong", job.title, "row-title"), meta);
      row.append(marker, content, icon("caret-right"));
      rows.append(row);
    }
    group.append(heading, rows);
    return group;
  }

  function filter(value) {
    history = value;
    byId("review-queue").setAttribute("aria-pressed", String(!history));
    byId("review-history").setAttribute("aria-pressed", String(history));
    const list = byId("review-list");
    list.replaceChildren();
    if (history) {
      const finished = jobs.filter(job => historyStates.has(job.status));
      list.append(finished.length ? group("История поручений", finished) : element("p", "История пока пуста.", "empty"));
      return;
    }
    const waiting = jobs.filter(job => job.attention);
    const active = jobs.filter(job => !job.attention && !historyStates.has(job.status));
    if (waiting.length) list.append(group("Требуют решения", waiting));
    if (active.length) list.append(group("В работе", active));
    if (!waiting.length && !active.length) list.append(element("p", "В очереди нет поручений.", "empty"));
  }

  async function open(id) {
    if (mutating) return;
    selectedId = id;
    card = null;
    confirming = mustRefresh = false;
    notice();
    byId("overview").hidden = byId("detail").hidden = true;
    byId("board-title").hidden = byId("review-filters").hidden = byId("review-list").hidden = id !== null;
    byId("review-card").replaceChildren();
    byId("review-card").hidden = byId("back").hidden = id === null;
    if (id === null) {
      nativeBack()?.hide();
      filter(history);
    } else {
      nativeBack()?.show();
      notice("Загрузка поручения…");
    }
    window.scrollTo(0, 0);
    await refresh(true);
  }

  const back = () => selectedId !== null && open(null);
  const canRefresh = () => !confirming && !emojiPicker.isOpen() && !drafts.has(selectedId) &&
    !byId("review-card").querySelector(".review-finding details[open]");

  async function refresh(focus) {
    const version = ++readVersion;
    const id = selectedId;
    byId("refresh").disabled = true;
    byId("refresh").setAttribute("aria-busy", "true");
    try {
      const data = await api(id === null ? "/api/reviews" : "/api/reviews/" + encodeURIComponent(id));
      if (version !== readVersion) return;
      verified();
      notice();
      if (id === null) {
        jobs = data.reviews;
        filter(history);
      } else {
        const sameRevision = card?.revision === data.revision;
        const redraw = mustRefresh || !sameRevision ||
          card.actions.join() !== data.actions.join();
        confirming = confirming && sameRevision;
        mustRefresh = false;
        card = data;
        if (redraw) render();
      }
      if (focus) byId(id === null ? "board-title" : "review-title")?.focus();
    } catch (error) {
      if (version !== readVersion || handleDenied(error)) return;
      if (error.status === 404 && id !== null) {
        drafts.delete(id);
        await open(null);
        if (draftScope && section === "reviews" && selectedId === null) notice("Поручение больше недоступно.", "error");
      } else {
        if (id !== null) mustRefresh = true;
        if (card) render();
        notice(unavailable(), "error");
      }
    } finally {
      if (version === readVersion) {
        byId("refresh").disabled = false;
        byId("refresh").removeAttribute("aria-busy");
      }
    }
  }

  function sheet(title) {
    const node = element("section", "", "sheet");
    node.append(element("h2", title));
    return node;
  }

  function markdown(text) {
    const body = element("div", "");
    miniMarkdown.render(body, text);
    return body;
  }

  function location(finding) {
    return finding.path ? finding.path + (finding.line == null ? "" : ":" + finding.line) : "Общее замечание";
  }

  function changes() {
    const draft = drafts.get(selectedId);
    if (!draft || draft.rev !== card.revision) return [];
    return Array.from(draft.items, ([index, item]) => ({
      index, selected: item.selected, body: item.body === card.findings[index].body ? null : item.body
    }));
  }

  function setFinding(index, body, selected) {
    if (mutating || !card) return;
    const original = card.findings[index];
    let draft = drafts.get(selectedId);
    if (!draft) draft = { rev: card.revision, items: new Map() };
    if (original.body === body && original.selected === selected) draft.items.delete(index);
    else draft.items.set(index, { body, selected, where: location(original) });
    if (draft.items.size) drafts.set(selectedId, draft);
    else drafts.delete(selectedId);
    actions();
  }

  function findingRow(finding, index, editable) {
    const row = element("div", "", "review-finding");
    const label = element("label", "");
    const draft = drafts.get(selectedId);
    const edit = draft?.rev === card.revision ? draft.items.get(index) || finding : finding;
    if (editable) {
      const box = document.createElement("input");
      box.type = "checkbox";
      box.checked = edit.selected;
      const text = document.createElement("textarea");
      text.value = edit.body;
      text.rows = 3;
      text.setAttribute("aria-label", "Текст замечания " + (index + 1));
      const hint = element("p", "Введите текст замечания длиной до 16 КБ.", "hint");
      hint.id = "finding-hint-" + index;
      hint.hidden = validBody(text.value);
      text.setAttribute("aria-describedby", hint.id);
      const update = () => {
        hint.hidden = validBody(text.value);
        text.setAttribute("aria-invalid", String(!hint.hidden));
        setFinding(index, text.value, box.checked);
      };
      box.addEventListener("change", update);
      text.addEventListener("input", update);
      label.append(box, element("span", location(finding), "review-location"));
      const heading = element("div", "", "field-heading");
      heading.append(label, emojiPicker.button(text, "Вставить эмодзи в замечание " + (index + 1)));
      row.append(heading, text, hint, miniMarkdown.preview(text));
    } else {
      row.append(element("strong", location(finding), "review-location"), markdown(edit.body));
      if (finding.sent) row.append(element("span", "Опубликовано", "status"));
      else if (!edit.selected) row.append(element("span", "Не выбрано", "hint"));
    }
    const source = link("Открыть комментарий", finding.url);
    if (source) row.append(source);
    return row;
  }

  function render() {
    emojiPicker.close();
    const parent = byId("review-card");
    parent.replaceChildren();
    const header = element("header", "", "sheet task-heading");
    const title = element("h1", card.title);
    title.id = "review-title";
    title.tabIndex = -1;
    const meta = element("div", "", "metadata");
    meta.append(state(card), element("span", card.bot_name), element("span", backendName(card.agent)));
    const ref = [card.source_branch, card.target_branch].filter(Boolean).join(" → ");
    header.append(element("p", card.repository, "crumb"), title, meta);
    if (ref || card.commit) header.append(element("p", [ref, card.commit?.slice(0, 12)].filter(Boolean).join(" · "), "metadata"));
    const source = link("Открыть в источнике", card.url);
    if (source) header.append(source);
    parent.append(header);
    if (card.error) {
      const error = sheet("Ошибка");
      error.append(element("p", card.error, "prose"));
      parent.append(error);
    }
    if (card.result) {
      const result = sheet("Результат");
      result.append(markdown(card.result));
      parent.append(result);
    }
    const draft = drafts.get(selectedId);
    const staleDraft = draft && draft.rev !== card.revision;
    if (staleDraft) {
      const old = sheet("Несохранённые изменения предыдущей версии");
      for (const item of draft.items.values()) {
        old.append(element("strong", item.where), markdown(item.body));
      }
      old.append(button("Закрыть черновик", () => { drafts.delete(selectedId); render(); }));
      parent.append(old);
    }
    if (card.findings.length && !confirming) {
      const findings = sheet("Замечания · " + card.findings.length);
      const editable = card.actions.includes("edit") && !staleDraft && !mustRefresh && navigator.onLine;
      card.findings.forEach((finding, i) => findings.append(findingRow(finding, i, editable && !finding.sent)));
      parent.append(findings);
    }
    if (confirming) {
      const selection = card.findings.filter(f => f.selected && !f.sent);
      const preview = sheet("Проверка перед публикацией");
      preview.append(element("p", card.repository + " · " + card.title, "hint"));
      const list = element("ol", "", "review-preview");
      for (const finding of selection) {
        const item = element("li", "");
        item.append(element("strong", location(finding)), markdown(finding.body));
        list.append(item);
      }
      preview.append(list);
      preview.tabIndex = -1;
      preview.id = "review-preview";
      parent.append(preview);
    }
    const footer = element("div", "", "review-actions");
    footer.id = "review-actions";
    parent.append(footer);
    actions();
  }

  function actions() {
    const footer = byId("review-actions");
    if (!footer || !card) return;
    footer.replaceChildren();
    const draft = drafts.get(selectedId);
    const pending = changes();
    const editable = !draft || draft.rev === card.revision;
    const selectedCount = card.findings.reduce((count, item, i) =>
      count + Number(!item.sent && (draft?.items.get(i)?.selected ?? item.selected)), 0);
    const valid = pending.every(item => item.body === null || validBody(item.body));
    const add = (label, callback, enabled = true, style) => {
      const control = button(label, callback, style);
      control.disabled = !enabled || !editable || mutating || mustRefresh || !navigator.onLine;
      footer.append(control);
    };
    if (confirming) {
      add("Подтвердить публикацию · " + selectedCount, () => submit({ type: "publish" }), selectedCount > 0, "primary");
      footer.append(button("Отмена", () => { confirming = false; render(); }));
      return;
    }
    if (card.actions.includes("edit")) {
      add("Сохранить изменения", () => submit({ type: "edit", changes: pending }), valid && pending.length > 0);
    }
    if (card.actions.includes("publish")) {
      add("К публикации · " + selectedCount, async () => {
        if (pending.length && !await submit({ type: "edit", changes: pending })) return;
        if (!card?.actions.includes("publish") || !card.findings.some(f => f.selected && !f.sent)) return;
        confirming = true;
        render();
        byId("review-preview").focus();
      }, valid && selectedCount > 0, "primary");
    }
    const labels = {
      start: "Запустить", skip: card.status === "pending" ? "Пропустить" : "Закрыть",
      retry: card.status === "stale" ? "Сверить отправку" : "Повторить", revise: "Изменить выбор"
    };
    for (const type of card.actions) {
      if (labels[type]) add(labels[type], () => submit({ type }), !draft, type === "start" ? "primary" : "");
    }
  }

  async function submit(action) {
    if (mutating || !card || mustRefresh || !navigator.onLine || !card.actions.includes(action.type)) return false;
    const id = selectedId;
    const revision = card.revision;
    ++readVersion;
    lock(true);
    byId("review-card").inert = true;
    try {
      const updated = await api("/api/reviews/" + encodeURIComponent(id) + "/actions", { revision, action });
      verified();
      drafts.delete(id);
      confirming = false;
      card = updated;
      render();
      notice(action.type === "edit" ? "Изменения сохранены." : "Действие принято.", "success");
      return true;
    } catch (error) {
      if (handleDenied(error)) return false;
      confirming = false;
      if (error.status === 409 || error.status === 404) {
        lock(false);
        await refresh(false);
        if (draftScope && selectedId === id && section === "reviews") {
          notice("Поручение изменилось. Проверьте обновлённую карточку.", "error");
        }
      } else {
        mustRefresh = ![400, 413, 415, 422].includes(error.status);
        render();
        notice(mustRefresh ? unavailable() + " Обновите карточку, чтобы проверить результат."
          : "Хаб отклонил действие. Проверьте текст и выбор замечаний.", "error");
      }
      return false;
    } finally {
      lock(false);
      byId("review-card").inert = false;
      actions();
    }
  }

  function offline() {
    confirming = false;
    if (card) { mustRefresh = true; render(); }
  }

  return { initialize, clear, open, back, refresh, canRefresh, offline };
})();
