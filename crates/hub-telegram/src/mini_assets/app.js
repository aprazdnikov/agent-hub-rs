"use strict";

const byId = id => document.getElementById(id);
const telegram = window.Telegram?.WebApp;
const stateNames = {
  question: "Ждёт ответа", review: "Нужна проверка", paused: "Очередь приостановлена",
  running: "В работе", queued: "В очереди", planned: "Запланирована"
};
const stateIcons = {
  question: "chat-circle-dots", review: "list-checks", paused: "pause-circle",
  running: "play-circle", queued: "queue", planned: "clock"
};
const backendNames = {
  claude: "Claude Code", codex: "Codex", qwen: "Qwen Code", hermes: "Hermes",
  opencode: "OpenCode", pi: "Pi"
};
const backendName = name => backendNames[name] || name;
const projectName = path => path === "." ? "Корень рабочей области" : path;
let section = "tasks";
let board = [];
let selected = null;
let task = null;
let needsRefresh = null;
let readVersion = 0;
let mutating = false;
let lastSeen = null;
let draftScope = null;
let boardLoaded = false;
let storageAvailable = true;
const draftCache = new Map();

function element(tag, text, className) {
  const item = document.createElement(tag);
  item.textContent = text;
  if (className) item.className = className;
  return item;
}

function icon(name) {
  const glyph = element("i", "", "ki ki-" + name);
  glyph.setAttribute("aria-hidden", "true");
  return glyph;
}

function agentLabel(task) {
  const label = element("span", "", "agent-meta");
  label.append(icon("robot"), backendName(task.backend));
  return label;
}

function notice(message = "", tone = "info") {
  const glyph = { info: "info", success: "check-circle", error: "warning" }[tone];
  byId("notice").replaceChildren(icon(glyph), message);
  byId("notice").dataset.tone = tone;
  byId("notice").hidden = !message;
}

function connection(label, state) {
  byId("connection").replaceChildren(icon(state === "live" ? "wifi-high" : "wifi-slash"), label);
  byId("connection").dataset.state = state;
}

function unavailable() {
  connection("Нет связи", "lost");
  return "Хаб недоступен. Проверьте соединение и обновите панель." +
    (lastSeen ? " Последнее обновление в " + lastSeen.toLocaleTimeString("ru", { hour: "2-digit", minute: "2-digit" }) + "." : "");
}

class ApiError extends Error {
  constructor(status) {
    super("HTTP " + status);
    this.status = status;
  }
}

async function api(path, body) {
  const headers = { Authorization: "tma " + telegram.initData };
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 15000);
  try {
    if (body) headers["Content-Type"] = "application/json";
    const response = await fetch(path, {
      method: body ? "POST" : "GET", headers, body: body && JSON.stringify(body),
      signal: controller.signal, credentials: "omit", cache: "no-store", redirect: "error"
    });
    if (!response.ok) throw new ApiError(response.status);
    return await response.json();
  } finally {
    clearTimeout(timeout);
  }
}

// The server authenticates every request. This key only separates local drafts
// after a successful authenticated read and contains no Telegram credentials.
function verified() {
  if (!draftScope) draftScope = "agent-hub:alpha:" + new URLSearchParams(telegram.initData).get("start_param") + ":";
  byId("sections").hidden = false;
  lastSeen = new Date();
  connection("Хаб на связи", "live");
}

function draft(id) {
  const key = draftScope + id;
  if (!draftCache.has(key)) {
    let saved;
    try {
      saved = JSON.parse(localStorage.getItem(key));
    } catch { storageAvailable = false; }
    draftCache.set(key, saved && typeof saved.text === "string" ? saved : { text: "" });
  }
  return draftCache.get(key);
}

function saveDraft(id, value) {
  const key = draftScope + id;
  draftCache.set(key, value);
  try {
    if (value.text || value.pending) localStorage.setItem(key, JSON.stringify(value));
    else localStorage.removeItem(key);
  } catch { storageAvailable = false; }
}

function handleDenied(error) {
  if (error.status !== 401 && error.status !== 403) return false;
  ++readVersion;
  emojiPicker.close();
  reviewPanel.clear();
  section = "tasks";
  showSection();
  byId("sections").hidden = true;
  selected = null;
  task = null;
  board = [];
  boardLoaded = false;
  draftScope = null;
  draftCache.clear();
  byId("detail").hidden = true;
  byId("overview").hidden = false;
  byId("board-title").hidden = false;
  byId("filter-label").hidden = true;
  byId("groups").replaceChildren();
  byId("message").value = "";
  messagePreview.open = false;
  miniMarkdown.syncPreview(messagePreview);
  for (const id of ["project", "project-name", "task-title", "metadata", "prompt", "result", "messages", "agent"]) {
    byId(id).replaceChildren();
  }
  byId("topic").removeAttribute("href");
  byId("back").hidden = byId("refresh").hidden = true;
  nativeBack()?.hide();
  connection("Нет доступа", "lost");
  notice(error.status === 401
    ? "Откройте панель заново через /task или /reviews в Telegram, чтобы обновить сеанс."
    : "Откройте свою панель из /task или /reviews в настроенной группе Telegram.", "error");
  return true;
}

function mark(target, identity) {
  const glyph = ["cube", "hexagon", "stack-simple", "diamond"][identity] ?? "folder-simple";
  target.replaceChildren(icon(glyph));
  target.dataset.tone = identity === 2 || identity === 3 ? "neutral" : "accent";
  target.setAttribute("aria-hidden", "true");
}

function status(task) {
  const label = element("span", "", "status");
  label.append(icon(stateIcons[task.state] || "info"), stateNames[task.state] || task.state);
  label.dataset.state = task.state;
  return label;
}

function taskButton(item) {
  const button = element("button", "", "row");
  button.type = "button";
  button.dataset.task = String(item.id);
  const marker = element("span", "", "project-icon");
  mark(marker, item.project_marker);
  const content = element("span", "");
  const meta = element("span", "", "row-meta");
  meta.append(status(item), agentLabel(item));
  if (item.queued_count) meta.append(element("span", "В очереди: " + item.queued_count));
  content.append(element("span", projectName(item.project), "project"), element("strong", item.title, "row-title"), meta);
  button.append(marker, content, icon("caret-right"));
  button.addEventListener("click", () => navigate(item.id));
  return button;
}

function renderBoard() {
  const filter = byId("project");
  const projects = [...new Set(board.map(item => item.project))].sort((a, b) => a.localeCompare(b, "ru"));
  const previous = filter.value;
  filter.replaceChildren(new Option("Все проекты", ""), ...projects.map(project => new Option(projectName(project), project)));
  if (projects.includes(previous)) filter.value = previous;
  byId("filter-label").hidden = projects.length < 2;
  const items = board.filter(item => !filter.value || item.project === filter.value);
  const groups = byId("groups");
  groups.replaceChildren();
  if (!items.length) groups.append(element("p", "Активных задач пока нет. Создайте задачу в хабе.", "empty"));
  for (const [title, states, attention] of [
    ["Требуют внимания", ["question", "review", "paused"], true],
    ["В работе", ["running", "queued"], false],
    ["Запланированы", ["planned"], false]
  ]) {
    const rows = items.filter(item => states.includes(item.state));
    if (!rows.length) continue;
    const section = element("section", "", attention ? "group attention" : "group");
    const heading = element("h2", title + " ");
    heading.append(element("span", rows.length, "count"));
    const list = element("div", "", "rows");
    list.append(...rows.map(taskButton));
    section.append(heading, list);
    groups.append(section);
  }
}

function fillComposer() {
  if (!task || !draftScope) return;
  const stored = draft(task.id);
  const input = byId("message");
  if (input.value !== stored.text) {
    input.value = stored.text;
    input.setCustomValidity("");
    miniMarkdown.syncPreview(messagePreview);
  }
  input.readOnly = !!stored.pending || mutating;
  messageEmoji.disabled = input.readOnly;
  byId("message-form").hidden = !task.can_queue && !stored.text && !stored.pending;
  byId("send").replaceChildren(
    icon(stored.pending ? "checks" : "list-plus"), stored.pending ? "Подтвердить отправку" : "Поставить в очередь"
  );
  byId("send").disabled = mutating || task.id === needsRefresh || !navigator.onLine ||
    !stored.text.trim() || (!task.can_queue && !stored.pending);
  let hint = "";
  if (stored.pending) hint = "Хаб ещё не подтвердил отправку. Повтор безопасен для очереди.";
  else if (!task.can_queue && stored.text) hint = "Очередь сейчас недоступна. Черновик можно скопировать.";
  else if (stored.text && !storageAvailable) hint = "Черновик доступен до закрытия панели.";
  else if (stored.text && !navigator.onLine) hint = "Черновик сохранён на устройстве. Его можно отправить после подключения.";
  if (stored.pending && !storageAvailable) hint += " Оставьте панель открытой до подтверждения.";
  byId("draft-note").textContent = hint;
  byId("draft-note").hidden = !hint;
}

function topicLink(href) {
  try {
    const url = new URL(href);
    if (url.origin === "https://t.me" && !url.username && !url.password) return url.href;
  } catch { /* No link for an unbound task. */ }
  return null;
}

function agentControl() {
  const selectedAgent = byId("agent").value;
  byId("agent").disabled = mutating;
  byId("assign").disabled = !selectedAgent || selectedAgent === (task?.next_backend || task?.backend) ||
    task?.id === needsRefresh || mutating || !navigator.onLine;
}

function renderTask(data) {
  task = data;
  needsRefresh = null;
  byId("detail").hidden = false;
  byId("task-title").textContent = data.title;
  byId("project-name").textContent = projectName(data.project);
  mark(byId("project-icon"), data.project_marker);
  byId("metadata").replaceChildren(status(data), agentLabel(data));
  if (data.next_backend && data.next_backend !== data.backend) {
    byId("metadata").append(element("span", "Следующий шаг — " + backendName(data.next_backend)));
  }
  const link = topicLink(data.topic_url);
  byId("topic").hidden = !link;
  if (link) byId("topic").href = link;
  else byId("topic").removeAttribute("href");
  byId("prompt-section").hidden = !data.prompt;
  miniMarkdown.render(byId("prompt"), data.prompt || "");
  const result = byId("result");
  byId("result-section").hidden = !data.result;
  if (data.result_is_diagnostic) {
    result.className = "prose";
    result.textContent = data.result;
  } else {
    result.className = "markdown";
    miniMarkdown.render(result, data.result || "");
  }
  byId("messages").replaceChildren(...data.messages.map(message => {
    const item = element("li", "", "markdown");
    miniMarkdown.render(item, message);
    return item;
  }));
  byId("queue-section").hidden = !data.messages.length;
  byId("queue-count").textContent = data.messages.length;
  byId("agent-form").hidden = !data.agents.length;
  byId("agent").replaceChildren(...data.agents.map(name => new Option(backendName(name), name)));
  byId("agent").value = data.next_backend || data.backend;
  agentControl();
  fillComposer();
}

function nativeBack() {
  return telegram?.isVersionAtLeast?.("6.1") ? telegram.BackButton : null;
}

async function refresh(focus = false) {
  if (mutating) return;
  if (section === "reviews") return reviewPanel.refresh(focus);
  const current = ++readVersion;
  const id = selected;
  byId("refresh").disabled = true;
  byId("refresh").setAttribute("aria-busy", "true");
  try {
    const data = await api(id === null ? "/api/tasks" : "/api/tasks/" + id);
    if (current !== readVersion) return;
    verified();
    notice();
    if (id === null) {
      board = data.tasks;
      boardLoaded = true;
      renderBoard();
    } else {
      renderTask(data);
    }
    if (focus) byId(id === null ? "board-title" : "task-title").focus();
  } catch (error) {
    if (current !== readVersion || handleDenied(error)) return;
    if (error.status === 404 && id !== null) {
      await navigate(null);
      if (draftScope && selected === null) notice("Эта задача больше недоступна на панели.", "error");
    } else {
      notice(unavailable(), "error");
    }
  } finally {
    if (current === readVersion) {
      byId("refresh").disabled = false;
      byId("refresh").removeAttribute("aria-busy");
    }
  }
}

async function navigate(id) {
  if (mutating) return;
  emojiPicker.close();
  selected = id;
  const previous = task?.id;
  task = null;
  notice();
  byId("overview").hidden = id !== null;
  byId("board-title").hidden = id !== null;
  byId("detail").hidden = true;
  byId("back").hidden = id === null;
  byId("prompt-section").open = false;
  messagePreview.open = false;
  if (id === null) {
    nativeBack()?.hide();
    if (boardLoaded) renderBoard();
  } else {
    nativeBack()?.show();
    notice("Загрузка задачи…");
  }
  window.scrollTo(0, 0);
  await refresh(true);
  if (id === null && selected === null && previous != null)
    byId("groups").querySelector('[data-task="' + previous + '"]')?.focus({ preventScroll: true });
}

function lock(value) {
  mutating = value;
  byId("back").disabled = byId("refresh").disabled = value;
  byId("tasks-tab").disabled = byId("reviews-tab").disabled = value;
  if (task) { fillComposer(); agentControl(); }
}

async function mutate(endpoint, body) {
  const id = task.id;
  const message = endpoint === "messages";
  ++readVersion;
  byId("refresh").removeAttribute("aria-busy");
  lock(true);
  notice(message ? "Ожидаем подтверждения хаба…" : "Сохраняем исполнителя…");
  try {
    const data = await api("/api/tasks/" + id + "/" + endpoint, body);
    verified();
    if (message) saveDraft(id, { text: "" });
    renderTask(data);
    notice(message ? "Хаб подтвердил добавление в очередь." : "Исполнитель следующего шага сохранён.", "success");
  } catch (error) {
    if (handleDenied(error)) return;
    if ([400, 404, 409, 413, 415, 422].includes(error.status)) {
      if (message) saveDraft(id, { text: draft(id).text });
      if (error.status === 409) needsRefresh = id;
      lock(false);
      if (error.status === 404) {
        await navigate(null);
        if (draftScope && selected === null) notice("Эта задача больше недоступна на панели.", "error");
      } else {
        const version = readVersion + 1;
        await refresh();
        if (draftScope && selected === id && version === readVersion && needsRefresh !== id) {
          const info = error.status === 409
            ? "Задача изменилась. Сверьте её состояние перед повторной отправкой."
            : "Хаб отклонил действие. Проверьте данные задачи.";
          notice(info, "error");
        }
      }
    } else {
      if (!message) needsRefresh = id;
      notice(unavailable() + (message ? " Подтвердите отправку после восстановления связи." : " Проверьте исполнителя после обновления."), "error");
    }
  } finally { lock(false); }
}

function showSection() {
  const reviews = section === "reviews";
  byId("reviews").hidden = !reviews;
  byId("tasks-tab").setAttribute("aria-pressed", String(!reviews));
  byId("reviews-tab").setAttribute("aria-pressed", String(reviews));
  const title = reviews ? "Поручения ботов" : "Задачи";
  byId("board-title").textContent = title;
  document.title = title + " · Agent Hub";
  byId("back").replaceChildren(icon("caret-left"), reviews ? "Все поручения" : "Все задачи");
}

async function switchSection(next, reviewId = null) {
  if (mutating || next === section) return;
  ++readVersion;
  emojiPicker.close();
  section = next;
  showSection();
  byId("overview").hidden = byId("detail").hidden = true;
  if (section === "reviews") return reviewPanel.open(reviewId);
  return navigate(null);
}

function backToList() {
  if (emojiPicker.close()) return;
  if (section === "reviews") return reviewPanel.back();
  if (selected !== null) return navigate(null);
}
byId("tasks-tab").addEventListener("click", () => switchSection("tasks"));
byId("reviews-tab").addEventListener("click", () => switchSection("reviews"));
const messageEmoji = emojiPicker.button(byId("message"), "Вставить эмодзи в сообщение");
byId("message-heading").append(messageEmoji);
const messagePreview = miniMarkdown.preview(byId("message"));
messagePreview.id = "message-preview";
byId("message").after(messagePreview);
reviewPanel.initialize();
byId("back").addEventListener("click", backToList);
byId("refresh").addEventListener("click", () => refresh());
byId("project").addEventListener("change", renderBoard);
byId("agent").addEventListener("change", agentControl);
byId("agent-form").addEventListener("submit", event => {
  event.preventDefault();
  if (!task || byId("assign").disabled) return;
  mutate("agent", { revision: task.revision, backend: byId("agent").value });
});
byId("message").addEventListener("input", event => {
  if (!task || mutating || draft(task.id).pending) return;
  event.target.setCustomValidity("");
  saveDraft(task.id, { text: event.target.value });
  fillComposer();
});
byId("message-form").addEventListener("submit", event => {
  event.preventDefault();
  if (!task || byId("send").disabled) return;
  const stored = draft(task.id);
  const text = stored.pending?.text ?? stored.text;
  if (new TextEncoder().encode(text).length > 16384) {
    byId("message").setCustomValidity("Сократите сообщение до 16 КБ.");
    byId("message").reportValidity();
    return;
  }
  // Save the exact command before sending. Even a reload after a lost response
  // must replay the original revision, project rules and operation identifier.
  const body = stored.pending || {
    revision: task.revision, rules_revision: task.rules_revision,
    request_id: crypto.randomUUID(), text
  };
  saveDraft(task.id, { text: stored.text, pending: body });
  mutate("messages", body);
});
byId("topic").addEventListener("click", event => {
  if (telegram?.isVersionAtLeast?.("6.1")) {
    event.preventDefault();
    telegram.openTelegramLink(event.currentTarget.href);
  }
});

function theme() {
  if (telegram?.initData && telegram.colorScheme) {
    document.documentElement.dataset.theme = telegram.colorScheme;
  } else {
    delete document.documentElement.dataset.theme;
  }
}
theme();
telegram?.onEvent?.("themeChanged", theme);
telegram?.ready();
if (telegram?.initData) {
  telegram.expand();
  nativeBack()?.onClick(backToList);
  byId("refresh").hidden = false;
  const route = new URLSearchParams(telegram.initData).get("start_param") || "";
  const review = /^r1_(inbox|[0-9a-f]{32})_[0-9a-f]{64}$/i.exec(route);
  if (review) {
    const id = review[1].toLowerCase().replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, "$1-$2-$3-$4-$5");
    switchSection("reviews", id === "inbox" ? null : id);
  } else {
    refresh();
  }
  window.addEventListener("offline", () => {
    if (!draftScope) return;
    notice(unavailable(), "error");
    if (section === "reviews") reviewPanel.offline();
    else if (task) { fillComposer(); agentControl(); }
  });
  window.addEventListener("online", () => { if (draftScope && (section !== "reviews" || reviewPanel.canRefresh())) refresh(); });
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden && draftScope && !mutating && (section !== "reviews" || reviewPanel.canRefresh())) refresh();
  });
} else {
  connection("Нужен Telegram", "lost");
  notice("Откройте Mini App кнопкой из /task или /reviews в настроенной группе Telegram.", "error");
}
