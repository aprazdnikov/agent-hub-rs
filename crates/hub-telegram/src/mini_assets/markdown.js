"use strict";

const miniMarkdown = (() => {
  const md = window.markdownit({ html: false, breaks: true });
  const previews = new WeakMap();

  md.validateLink = href => {
    if (!/^https?:\/\//i.test(href)) return false;
    try {
      const url = new URL(href);
      return Boolean(url.hostname) && !url.username && !url.password;
    } catch { return false; }
  };
  md.renderer.rules.link_open = (tokens, index, options, env, renderer) => {
    tokens[index].attrSet("target", "_blank");
    tokens[index].attrSet("rel", "noopener noreferrer");
    return renderer.renderToken(tokens, index, options);
  };
  md.renderer.rules.image = (tokens, index, options, env, renderer) => {
    const alt = renderer.renderInlineAsText(tokens[index].children, options, env);
    return md.utils.escapeHtml(alt || "Изображение");
  };

  md.core.ruler.after("inline", "task_list", state => {
    const tokens = state.tokens;
    for (let i = 2; i < tokens.length; i++) {
      if (tokens[i - 2].type !== "list_item_open" || tokens[i - 1].type !== "paragraph_open" ||
          tokens[i].type !== "inline") continue;
      const children = tokens[i].children;
      const first = children[0];
      if (first?.type !== "text") continue;
      const mark = /^\[([ xX])\][ \t]+/.exec(first.content);
      if (!mark || !tokens[i].content.startsWith(mark[0])) continue;
      tokens[i - 2].attrSet("class", "markdown-task");
      first.content = first.content.slice(mark[0].length);
      const check = new state.Token("task_check", "", 0);
      check.meta = { checked: mark[1] !== " " };
      children.unshift(check);
    }
  });
  md.renderer.rules.task_check = (tokens, index) => tokens[index].meta.checked
    ? '<input type="checkbox" disabled checked aria-label="Выполнено"> '
    : '<input type="checkbox" disabled aria-label="Не выполнено"> ';

  function render(element, source) {
    element.classList.add("markdown");
    // Only the configured parser writes markup. Raw HTML is escaped, images render as text.
    element.innerHTML = md.render(source);
  }

  function syncPreview(details) {
    const { field, body } = previews.get(details);
    details.hidden = !field.value.trim();
    if (details.hidden) details.open = false;
    if (details.open) render(body, field.value);
    else body.replaceChildren();
  }

  function preview(field) {
    const details = document.createElement("details");
    details.className = "markdown-preview";
    const summary = document.createElement("summary");
    const icon = document.createElement("i");
    icon.className = "ki ki-caret-right";
    icon.setAttribute("aria-hidden", "true");
    summary.append(icon, "Предпросмотр");
    const body = document.createElement("div");
    details.append(summary, body);
    previews.set(details, { field, body });
    const update = () => syncPreview(details);
    field.addEventListener("input", update);
    details.addEventListener("toggle", update);
    update();
    return details;
  }

  return { render, preview, syncPreview };
})();
