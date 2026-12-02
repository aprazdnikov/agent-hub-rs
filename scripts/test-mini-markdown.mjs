import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const assets = new URL("../crates/hub-telegram/src/mini_assets/", import.meta.url);
const browser = vm.createContext({ URL });
vm.runInContext("globalThis.window = globalThis", browser);
for (const path of ["vendor/markdown-it.min.js", "markdown.js"]) {
  vm.runInContext(readFileSync(new URL(path, assets), "utf8"), browser, { filename: path });
}
const markdown = vm.runInContext("miniMarkdown", browser);

function render(source) {
  const element = { classList: { add() {} } };
  markdown.render(element, source);
  return element.innerHTML;
}

test("renders tables, lists, quotes and code in agent replies", () => {
  const html = render([
    "## Обзор", "", "> **Важно**", "", "| Шаг | Итог |", "| --- | --- |", "| 1 | Да |", "",
    "1. Начало", "   - Вложенный", "", "```html", "  <b>текст</b>", "```",
  ].join("\n"));
  for (const tag of ["h2", "blockquote", "strong", "table", "ol", "ul"]) {
    assert.ok(html.includes("<" + tag + ">"), tag);
  }
  assert.ok(html.includes('class="language-html">  &lt;b&gt;текст&lt;/b&gt;'));
});

test("task checkboxes are read-only and escaped markers remain literal", () => {
  const html = render("- [ ] открыть\n- [x] закрыть\n- \\[x] просто текст");
  assert.equal((html.match(/<input /g) || []).length, 2);
  assert.match(html, /disabled checked/);
  assert.match(html, /<li>\[x\] просто текст<\/li>/);
});

test("keeps raw HTML as text and displays image descriptions without loading images", () => {
  const html = render("<b>текст</b>\n\n![<схема>](https://example.org/i.png)");
  assert.match(html, /&lt;b&gt;текст&lt;\/b&gt;/);
  assert.match(html, /&lt;схема&gt;/);
  assert.doesNotMatch(html, /<b>|<img\b|\bsrc=/);
});

test("links open separately for absolute HTTP(S) URLs without credentials", () => {
  const html = render("[проект](https://example.org/project)");
  assert.match(html, /href="https:\/\/example\.org\/project"/);
  assert.match(html, /rel="noopener noreferrer"/);
  assert.match(html, /target="_blank"/);
  for (const url of ["/api/tasks", "file:///tmp/report", "https://viewer@example.org/path"]) {
    assert.doesNotMatch(render("[ссылка](" + url + ")"), /<a\b/);
  }
});
