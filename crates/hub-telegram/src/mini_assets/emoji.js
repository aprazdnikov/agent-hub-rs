"use strict";

const emojiPicker = (() => {
  const dialog = document.getElementById("emoji-dialog");
  const grid = document.getElementById("emoji-options");
  const message = document.getElementById("emoji-status");
  let selection = null;
  let catalogRequest;

  async function loadCatalog() {
    const response = await fetch("/emoji.tsv", { credentials: "omit" });
    if (!response.ok) throw new Error("Emoji catalog unavailable");
    const rows = (await response.text()).trimEnd().split("\n");
    for (const row of rows) {
      const [glyph, name] = row.split("\t");
      const option = document.createElement("button");
      option.type = "button";
      option.textContent = glyph;
      option.setAttribute("aria-label", name);
      option.title = name;
      option.addEventListener("click", () => insert(glyph));
      grid.append(option);
    }
    message.hidden = true;
  }

  function load() {
    // Keep the loaded palette available when the user edits a draft offline.
    catalogRequest ??= loadCatalog().catch(() => {
      catalogRequest = null;
      message.textContent = "Не удалось загрузить эмодзи. Откройте палитру ещё раз.";
    });
  }

  function close() {
    if (!dialog.open) return false;
    dialog.close();
    selection = null;
    return true;
  }

  function insert(glyph) {
    if (!selection) return;
    const { field, start, end } = selection;
    close();
    if (!field.isConnected || field.readOnly || field.disabled || field.closest("[hidden], [inert]")) return;
    field.focus({ preventScroll: true });
    field.setSelectionRange(start, end);
    // Native insertion keeps the edit in the WebView's undo history.
    if (document.execCommand?.("insertText", false, glyph)) return;
    field.setRangeText(glyph, start, end, "end");
    field.dispatchEvent(new Event("input", { bubbles: true }));
  }

  function button(field, label) {
    const toggle = document.createElement("button");
    toggle.type = "button";
    toggle.className = "emoji-toggle";
    toggle.textContent = "☺";
    toggle.title = label;
    toggle.setAttribute("aria-label", label);
    toggle.setAttribute("aria-haspopup", "dialog");
    toggle.addEventListener("click", () => {
      if (field.readOnly || field.disabled) return;
      selection = { field, start: field.selectionStart, end: field.selectionEnd };
      load();
      dialog.showModal();
    });
    return toggle;
  }

  document.getElementById("emoji-close").addEventListener("click", close);
  dialog.addEventListener("cancel", () => { selection = null; });
  dialog.addEventListener("click", event => {
    if (event.target === dialog) close();
  });
  load();

  return { button, close, isOpen: () => dialog.open };
})();
