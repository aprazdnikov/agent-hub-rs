// Демонстрационные данные живут только в открытой вкладке.
(() => {
  'use strict';
  const agents = ['Claude Code', 'Codex', 'Qwen Code', 'Hermes', 'OpenCode', 'Pi'];
  const labels = {
    running: 'Выполняется', waiting: 'Ждёт ответа', queued: 'В очереди на запуск', review: 'Готово к проверке',
    planned: 'Запланирована', accepted: 'Принята', interrupted: 'Прервана', failed: 'Ошибка проверки', archived: 'В архиве',
  };
  const nav = {chat: 'Чат', result: 'Результат', context: 'Параметры и контекст', rules: 'Правила проекта'};
  const resultNav = {summary: 'Сводка', changes: 'Изменения', checks: 'Проверки', files: 'Файлы', history: 'История'};
  const projects = new Map([
    ['Витрина', {path: '~/Projects/vitrina', rules: 'Проверяй сценарии доставки и самовывоза.', memory: 'Как в проекте', check: 'npm test', reviewer: 'Claude Code'}],
    ['Справка', {path: '~/Projects/help', rules: '', memory: 'Как в проекте', check: '', reviewer: 'Codex'}],
    ['Atlas', {path: '~/Projects/atlas', rules: 'Укажи источник показателей отчёта.', memory: 'Как в проекте', check: 'cargo test', reviewer: 'Codex'}],
  ]);
  const tasks = new Map();
  function addTask(id, number, project, title, prompt, current, status) {
    const task = {id, number, project, title, prompt, current, status, next: current, mode: 'Локально',
      messages: [], queue: [], draft: '', draftQuotes: [], attachments: [], promptFiles: [], runs: [], attempt: 0, file: '', allDiff: false,
      queueOpen: false, memory: 'Как в проекте', workspace: 'Рабочая копия проекта', reviseMode: false};
    tasks.set(id, task);
    return task;
  }
  const order = addTask('order', 4, 'Витрина', 'Форма заказа', 'Проверь тексты формы заказа и запусти тесты оформления покупки.', 'Qwen Code', 'running');
  order.next = 'Claude Code';
  order.messages.push(['Qwen Code', 'Обновил подписи полей. Теперь проверяю оформление с доставкой и самовывозом.']);
  order.queue.push('Проверь текст ошибки для пустого адреса.', 'Обнови пример заказа в README.');
  const search = addTask('search', 3, 'Витрина', 'Поиск по каталогу', 'После сброса фильтра верни курсор в поиск.', 'Codex', 'review');
  search.runs = [
    {summary: 'Добавлена проверка сценария сброса фильтра.', agent: 'Claude Code', check: '1 из 1 пройдена',
      files: {'tests/search.spec.ts': ['+ expect(filter.value).toBe("");']}, report: 'Проверен сброс выбранного фильтра.'},
    {summary: 'После сброса фильтра можно сразу вводить новый запрос.', agent: 'Codex', check: '2 из 2 пройдены',
      files: {'src/search.ts': ['  form.reset();', '- resetButton.focus();', '+ queryInput.focus();', '+ showAllProducts();'],
        'tests/search.spec.ts': ['+ expect(queryInput).toBeFocused();']}, report: '375 px — курсор в поле поиска.\n1280 px — курсор в поле поиска.'},
  ];
  search.messages.push(['Codex', search.runs[1].summary]); search.attempt = 1;
  const report = addTask('report', 1, 'Atlas', 'Отчёт по очереди', 'Подготовь отчёт о задачах проекта.', 'Claude Code', 'waiting');
  report.messages.push(['Claude Code', 'Какие задачи включить в отчёт?']);
  report.queue.push('Добавь краткую сводку по исполнителям.');
  const delivery = addTask('delivery', 6, 'Витрина', 'Проверка доставки', 'Проверь оформление заказа с доставкой.', 'Codex', 'failed');
  delivery.runs.push({summary: 'Тест оформления заказа не прошёл.', agent: 'Codex', check: '1 из 2 пройдена',
    files: {'tests/delivery.spec.ts': ['+ expect(order.shipping).toEqual("courier");']},
    report: 'delivery.spec.ts · FAIL\nОжидалось courier, получено pickup.'});
  delivery.messages.push(['Codex', delivery.runs[0].summary]);
  addTask('structure', 2, 'Atlas', 'Структура отчёта', 'Подготовь структуру отчёта из документации.', 'Claude Code', 'planned');
  addTask('guide', 7, 'Atlas', 'Инструкция для команды', 'Обнови инструкции по запуску проекта.', 'Codex', 'planned');
  addTask('archive-example', 5, 'Витрина', 'Текст пустой корзины', 'Уточни подсказку для пустой корзины.', 'Codex', 'archived');

  addTask('glossary', 1, 'Справка', 'Обновление терминов', 'Сверь названия разделов с интерфейсом.', 'Pi', 'planned');
  const library = {query: '', project: '', status: ''};
  let selected = 'order', previous = '', focusChat = false, activeView;
  let announce = '';
  const expandedProjects = new Set();
  const fileUrls = new WeakMap();
  function el(tag, text, cls) {
    const e = document.createElement(tag);
    if (text !== undefined && text !== null) e.textContent = text;
    if (cls) e.className = cls;
    return e;
  }
  const stack = cls => el('div', null, cls);
  function link(label, path, cls = 'btn') {
    const a = el('a', label, cls); a.href = '#tasks/' + path; return a;
  }
  function button(label, fn, cls = 'btn') {
    const b = el('button', label, cls); b.type = 'button'; b.onclick = fn; return b;
  }
  function choices(entries, value, change) {
    const select = el('select');
    for (const entry of entries) {
      const [v, name] = Array.isArray(entry) ? entry : [entry, entry];
      select.append(new Option(name, v, false, v === value));
    }
    if (change) select.onchange = () => change(select.value);
    return select;
  }
  function field(label, control) {
    const box = el('label', null, 'tw-field');
    box.append(el('span', label), control); return box;
  }
  function input(value = '', multiline = false) {
    const e = el(multiline ? 'textarea' : 'input');
    e.value = value;
    if (multiline) e.rows = 3;
    return e;
  }
  function disclosure(label, ...nodes) {
    const node = el('details', null, 'tw-disclosure');
    node.append(el('summary', label), ...nodes); return node;
  }
  function group(title, ...nodes) {
    const node = el('section', null, 'tw-section');
    node.append(el('h2', title), ...nodes); return node;
  }
  function actions(...nodes) {
    const a = stack('actions tw-actions'); a.append(...nodes); return a;
  }
  function selectTask(id) {
    location.hash = 'tasks/' + id;
  }
  function refresh(message = '') {
    announce = message;
    window.dispatchEvent(new Event('preview-attention-changed'));
    if (activeView && (!location.hash || location.hash.startsWith('#tasks'))) window.renderTaskWorkspace(activeView);
  }
  function mark(project) {
    const badge = el('span', null, 'mark' + (project === 'Atlas' ? ' atlas' : ''));
    badge.setAttribute('aria-hidden', 'true');
    badge.append(glyph(project === 'Atlas' ? 'compass' : project === 'Витрина' ? 'stack' : 'folder-simple')); return badge;
  }
  function startAttempt(task) {
    const active = [...tasks.values()].filter(t => t !== task && ['running', 'waiting'].includes(t.status));
    const sameWorkspace = active.some(t => t.project === task.project && t.workspace === 'Рабочая копия проекта' && task.workspace === t.workspace);
    task.status = active.length >= 2 || sameWorkspace ? 'queued' : 'running';
    if (task.status === 'running') task.current = task.next;
  }
  function dispatchQueue() {
    for (const task of tasks.values()) if (task.status === 'queued') startAttempt(task);
  }
  function changed() {window.dispatchEvent(new Event('preview-attention-changed'));}
  window.taskPreview = {
    get: id => tasks.get(id),
    answer(id, text) {
      const t = tasks.get(id);
      if (!t || t.status !== 'waiting' || t.permissionRequested || !text?.trim()) return false;
      t.messages.push(['Вы', text.trim()]);
      t.permissionRequested = true;
      t.messages.push([t.current, 'Запрашиваю разрешение на чтение docs/report.md.']);
      changed(); return true;
    },
    resolvePermission(id, allow) {
      const t = tasks.get(id);
      if (!t?.permissionRequested || t.status !== 'waiting') return false;
      t.messages.push(['Вы', allow ? 'Чтение docs/report.md разрешено один раз.' : 'Запрос на чтение docs/report.md отклонён.']);
      t.permissionRequested = false; t.status = 'running'; changed(); return true;
    },
    accept(id) {
      const t = tasks.get(id);
      if (t?.status !== 'review') return false;
      t.status = 'accepted'; changed(); return true;
    },
    revise(id, text) {
      const t = tasks.get(id);
      if (t?.status !== 'review' || !text?.trim()) return false;
      t.messages.push(['Вы', text.trim()]); t.reviseMode = false; startAttempt(t); changed(); return true;
    },
  };

  function showRail(rail, route) {
    rail.replaceChildren(el('h2', 'В работе'));
    const controls = actions(link('Все проекты', 'catalog'), link('Новая задача', 'new', 'btn primary'));
    const options = [['catalog', 'Все проекты и задачи'], ['new', 'Новая задача']];
    for (const project of projects.keys()) {
      const items = [...tasks.values()].filter(t => t.project === project && ['running', 'waiting', 'review', 'queued'].includes(t.status));
      if (!items.length) continue;
      const section = el('section', null, 'group'), heading = el('h3');
      heading.append(mark(project), project); section.append(heading);
      for (const t of items) {
        const path = t.status === 'review' ? t.id + '/result/summary' : t.id;
        const row = link(t.title, path, 'choice');
        if (route[0] === t.id) row.setAttribute('aria-current', 'true');
        const state = el('small');
        state.append(glyph(({running:'play-circle', waiting:'chat-circle-dots', review:'check-square', queued:'clock'})[t.status]), ' ' + t.current + ' · ' + labels[t.status]);
        row.append(state); section.append(row);
        options.push([path, project + ' / ' + t.title]);
      }
      rail.append(section);
    }
    let current = options.find(([path]) => path.split('/')[0] === route[0])?.[0];
    if (!current && tasks.has(route[0])) {
      const t = tasks.get(route[0]); current = t.id; options.push([t.id, t.project + ' / ' + t.title]);
    }
    const mobile = choices(options, current || 'catalog', selectTask);
    mobile.className = 'mobile-picker'; mobile.setAttribute('aria-label', 'Проекты и задачи');
    rail.querySelector('h2').after(mobile); rail.append(controls);
    const tree = el('section', null, 'tw-tree'); tree.append(el('h3', 'Проекты'));
    for (const [name, project] of projects) {
      const current = [...tasks.values()].filter(t => t.project === name && t.status !== 'archived');
      const branch = disclosure(name + ' · ' + current.length);
      branch.open = expandedProjects.has(name);
      branch.ontoggle = () => {
        if (!branch.isConnected) return;
        if (branch.open) expandedProjects.add(name); else expandedProjects.delete(name);
      };
      branch.append(el('small', project.path));
      for (const t of current) branch.append(link(t.title, t.id, 'choice'));
      branch.append(button('Все задачи проекта', () => {
        library.project = name; library.status = ''; library.query = '';
        if (location.hash === '#tasks/catalog') refresh(); else selectTask('catalog');
      }));
      tree.append(branch);
    }
    rail.append(tree);
    if (previous && tasks.has(route[0])) rail.append(link('Предыдущая задача', previous, 'link'));
  }
  function heading(detail, title, project, number) {
    const kicker = stack('kicker');
    if (project) kicker.append(mark(project), project + (number ? ' / #' + number : ''));
    const h = el('h1', title); h.tabIndex = -1;
    detail.append(kicker, h);
  }
  function tabs(entries, current, prefix) {
    const links = stack('tabs tw-actions');
    for (const [id, label] of Object.entries(entries)) {
      const a = link(label, prefix + id, 'btn');
      if (id === current) a.setAttribute('aria-current', 'page');
      links.append(a);
    }
    return links;
  }
  function listing(detail, archive) {
    heading(detail, 'Проекты и задачи');
    const searchBox = input(library.query); searchBox.type = 'search';
    const project = choices([['', 'Все проекты'], ...projects.keys()], library.project, value => {library.project = value; draw();});
    const states = choices([['', 'Все состояния'], ...Object.entries(labels).filter(([id]) => id !== 'archived')], library.status, value => {library.status = value; draw();});
    const controls = actions(field('Поиск', searchBox), field('Проект', project));
    if (!archive) controls.append(field('Состояние', states));
    const list = stack('tw-section');
    function draw() {
      list.replaceChildren();
      for (const name of projects.keys()) {
        const items = [...tasks.values()].filter(t => t.project === name && (!library.project || t.project === library.project)
          && (t.status === 'archived') === archive && (archive || !library.status || t.status === library.status)
          && (t.title + ' ' + t.project).toLocaleLowerCase().includes(library.query.toLocaleLowerCase()));
        if (!items.length) continue;
        const heading = el('h2'); heading.append(mark(name), ' ', name); list.append(heading);
        for (const t of items) {
          const a = link(t.title, t.id, 'choice');
          a.append(el('small', '#' + t.number + ' · ' + t.current + ' · ' + labels[t.status])); list.append(a);
        }
      }
      if (!list.childElementCount) list.append(el('p', 'Подходящих задач нет.'));
    }
    searchBox.oninput = () => {library.query = searchBox.value; draw();};
    const path = input(); path.placeholder = '~/Projects/example';
    const open = button('Открыть проект в макете', () => {
      const value = path.value.trim();
      if (!value) return path.focus();
      const name = value.split(/[\\/]/).filter(Boolean).pop();
      if (!name) return path.focus();
      if (projects.has(name) && projects.get(name).path !== value) {
        path.setCustomValidity('Имя уже используется другим каталогом.'); path.reportValidity(); return;
      }
      if (!projects.has(name)) projects.set(name, {path: value, rules: '', memory: 'Как в проекте', check: '', reviewer: 'Codex'});
      library.project = name; selectTask('new');
    });
    path.oninput = () => path.setCustomValidity('');
    detail.append(tabs({catalog:'Текущие', archive:'Архив'}, archive ? 'archive' : 'catalog', ''),
      controls, actions(link('Новая задача', 'new', 'btn primary')),
      disclosure('Открыть папку…', field('Демонстрационный путь', path), open), list);
    draw();
  }
  function create(detail) {
    heading(detail, 'Новая задача');
    const project = choices([...projects.keys()], library.project || 'Витрина');
    const mode = choices(['Локально', 'В теме Telegram'], 'Локально');
    const topic = choices(['Тема проекта'], 'Тема проекта');
    const topicField = field('Тема Telegram', topic); topicField.hidden = true;
    mode.onchange = () => {topicField.hidden = mode.value !== 'В теме Telegram';};
    const agent = choices(agents, 'Codex'), title = input(), prompt = input('', true);
    prompt.required = true;
    const pending = {attachments: []};
    const form = el('form', null, 'fields'); form.append(field('Проект', project), field('Режим', mode),
      topicField, field('Исполнитель', agent), field('Название (необязательно)', title), field('Поручение', prompt), attachmentInput(pending, prompt));
    function save(status) {
      if (!prompt.value.trim()) {prompt.focus(); prompt.reportValidity(); return;}
      const number = Math.max(...[...tasks.values()].map(t => t.number)) + 1;
      const t = addTask('task-' + number, number, project.value, title.value.trim() || prompt.value.trim().split('\n')[0],
        prompt.value.trim(), agent.value, status);
      t.mode = mode.value; t.promptFiles = pending.attachments; if (status === 'running') startAttempt(t); selectTask(t.id);
    }
    form.onsubmit = e => {e.preventDefault(); save('running');};
    form.append(actions(button('Начать задачу', () => save('running'), 'btn primary'), button('Сохранить черновик', () => save('planned')), link('К каталогу', 'catalog')));
    detail.append(form);
  }
  function controls(t, section) {
    const next = choices(agents, t.next, value => {
      t.next = value;
      if (t.status === 'planned') t.current = value;
      refresh('Следующий шаг получит ' + value + '.');
    });
    return actions(el('strong', labels[t.status]), el('span', 'Исполнитель · ' + t.current),
      field('Следующий шаг', next), section === 'chat' ? button(focusChat ? 'Выйти из фокуса' : 'Фокус на чате', () => {focusChat = !focusChat; refresh();}) : '');
  }

  function showQueue(t) {
    const list = el('ol', null, 'tw-queue');
    t.queue.forEach((message, i) => {
      const text = typeof message === 'string' ? message : message.text;
      const files = typeof message === 'string' ? [] : message.files;
      const item = el('li');
      const edit = input(text, true); edit.setAttribute('aria-label', 'Текст поручения ' + (i + 1));
      const change = button('Сохранить', () => {if (edit.value.trim() || files.length) {t.queue[i] = {text: edit.value.trim(), files, quotes: (message.quotes || []).filter(q => edit.value.includes(q.quoted))}; refresh('Поручение сохранено.');}});
      const up = button('Выше', () => { [t.queue[i-1], t.queue[i]] = [t.queue[i], t.queue[i-1]]; refresh(); }); up.disabled = i === 0;
      const down = button('Ниже', () => { [t.queue[i], t.queue[i+1]] = [t.queue[i+1], t.queue[i]]; refresh(); }); down.disabled = i === t.queue.length - 1;
      item.append(edit, fileList(files), actions(change, up, down, button('Убрать', () => {t.queue.splice(i, 1); refresh();}))); list.append(item);
    });
    const details = disclosure('В очереди · ' + t.queue.length, list);
    details.open = t.queueOpen; details.ontoggle = () => {if (details.isConnected) t.queueOpen = details.open;};
    return details;
  }
  function fileList(files, remove) {
    const list = stack('tw-file-list');
    for (const [index, file] of files.entries()) {
      const chip = stack('tw-file');
      const name = el('span', file.name);
      chip.append(name);
      if (['image/png', 'image/jpeg', 'image/webp', 'image/gif'].includes(file.type)) {
        const image = el('img');
        if (!fileUrls.has(file)) fileUrls.set(file, URL.createObjectURL(file));
        image.src = fileUrls.get(file); image.alt = file.name;
        chip.prepend(image);
      }
      if (remove) {
        const x = button('', () => remove(index), 'tw-quiet'); x.append(glyph('trash'));
        x.setAttribute('aria-label', 'Убрать ' + file.name); chip.append(x);
      } else {
        const a = el('a', 'Скачать', 'tw-quiet');
        if (!fileUrls.has(file)) fileUrls.set(file, URL.createObjectURL(file));
        a.href = fileUrls.get(file); a.download = file.name; chip.append(a);
      }
      list.append(chip);
    }
    return list;
  }
  function attachmentInput(t, draft) {
    const controls = stack('tw-attachments'), selected = stack();
    const error = el('small'); error.setAttribute('role','status');
    const picker = el('input'); picker.type = 'file'; picker.multiple = true; picker.hidden = true;
    const pick = button('Прикрепить файлы', () => picker.click()); pick.prepend(glyph('paperclip'));
    pick.setAttribute('aria-label', 'Прикрепить файлы');
    function update() {
      selected.replaceChildren(fileList(t.attachments, index => {t.attachments.splice(index, 1); update();}));
    }
    function add(files) {
      const batch = [...t.attachments, ...files], mib = 1024 * 1024;
      if (batch.length > 16 || batch.some(f => f.size > 20 * mib) || batch.reduce((sum, f) => sum + f.size, 0) > 50 * mib) {
        error.textContent = 'До 16 файлов, по 20 МиБ каждый и до 50 МиБ в одном сообщении.'; return;
      }
      error.textContent = ''; t.attachments.push(...files); update(); draft.focus();
    }
    picker.onchange = () => {add(picker.files); picker.value = '';};
    draft.onpaste = event => {
      const files = event.clipboardData?.files;
      if (files?.length) {event.preventDefault(); add(files);}
    };
    draft.ondragover = event => {
      if (event.dataTransfer?.types.includes('Files')) event.preventDefault();
    };
    draft.ondrop = event => {
      if (event.dataTransfer?.files.length) {event.preventDefault(); add(event.dataTransfer.files);}
    };
    controls.append(picker, pick, selected, error); update();
    return controls;
  }
  function renderChat(t, detail) {
    const archive = t.status === 'archived';
    const messages = stack('tw-messages');
    const draft = input(t.draft, true); draft.placeholder = 'Сообщение агенту…';
    draft.oninput = () => {t.draft = draft.value;};
    const find = input();
    find.type = 'search';
    const count = el('span', '', 'tw-match-count');
    count.setAttribute('role', 'status');
    let matches = [], matchIndex = 0;
    function nextMatch(offset = 0) {
      if (!matches.length) return;
      matches[matchIndex].classList.remove('tw-current-match');
      matchIndex = (matchIndex + offset + matches.length) % matches.length;
      const hit = matches[matchIndex];
      hit.classList.add('tw-current-match');
      hit.scrollIntoView({block: 'nearest', inline: 'nearest'});
      count.textContent = (matchIndex + 1) + ' из ' + matches.length;
    }
    function draw(filter) {
      messages.replaceChildren(); matches = []; matchIndex = 0;
      const needle = filter.toLocaleLowerCase();
      const history = [[ 'Вы', t.prompt, t.promptFiles ], ...t.messages];
      for (const [indexInChat, [author, body, files = [], quotes = []]] of history.entries()) {
        const m = el('div', null, author === 'Вы' ? 'tw-message own' : 'tw-message');
        m.dataset.messageIndex = String(indexInChat);
        const text = el('p'), folded = body.toLocaleLowerCase();
        let start = 0, index = needle ? folded.indexOf(needle) : -1;
        while (index >= 0) {
          const highlight = el('mark', body.slice(index, index + needle.length));
          text.append(body.slice(start, index), highlight); matches.push(highlight);
          start = index + needle.length; index = folded.indexOf(needle, start);
        }
        text.append(body.slice(start));
        const meta = stack('tw-meta'), copy = button('', async () => {
          try { await navigator.clipboard.writeText(body); copy.textContent = 'Скопировано'; }
          catch {
            const range = document.createRange(); range.selectNodeContents(text);
            const selection = getSelection(); selection.removeAllRanges(); selection.addRange(range);
            copy.textContent = 'Выделено для копирования';
          }
        }, 'tw-quiet');
        copy.append(glyph('copy'));
        copy.setAttribute('aria-label', 'Скопировать сообщение'); copy.title = 'Скопировать сообщение';
        const authorName = el('strong', author, 'tw-author');
        if (author !== 'Вы') authorName.prepend(glyph('robot'));
        meta.append(authorName);
        if (body) meta.append(copy);
        m.append(meta);
        for (const quote of quotes) {
          m.append(button('К источнику цитаты', () => {
            const source = messages.querySelector('[data-message-index="' + quote.index + '"]');
            if (source) {source.scrollIntoView({block: 'nearest'}); source.tabIndex = -1; source.focus({preventScroll:true});}
          }, 'tw-quiet'));
        }
        m.append(text);
        if (files.length) m.append(fileList(files));
        if (body && ['running', 'review', 'interrupted', 'failed'].includes(t.status)) {
          m.append(button('Цитировать', () => {
            const selection = getSelection();
            const excerpt = selection && text.contains(selection.anchorNode) && text.contains(selection.focusNode) && selection.toString().trim() || body;
            const quoted = '> ' + excerpt.replaceAll('\n', '\n> ');
            t.draftQuotes.push({index: indexInChat, quoted});
            t.draft += (t.draft ? '\n' : '') + quoted + '\n';
            draft.value = t.draft; draft.focus();
          }, 'tw-quiet'));
        }
        messages.append(m);
      }
      count.textContent = needle && !matches.length ? 'Совпадений нет' : '';
      if (matches.length) nextMatch();
    }
    find.oninput = () => draw(find.value);
    const findBox = disclosure('Найти в чате', field('Поиск по переписке', find),
      actions(button('Назад', () => nextMatch(-1)), button('Далее', () => nextMatch(1)), count));
    find.onkeydown = e => {
      if (e.key === 'Enter') {e.preventDefault(); nextMatch(e.shiftKey ? -1 : 1);}
      if (e.key === 'Escape') {findBox.open = false; find.value = ''; draw(''); findBox.querySelector('summary').focus();}
    };
    const stages = el('ol');
    stages.append(el('li', 'Поручение сохранено'));
    if (t.status !== 'planned') stages.append(el('li', 'Исполнитель · ' + t.current), el('li', labels[t.status]));
    detail.append(actions(findBox, disclosure('Этапы работы', stages)), messages); draw('');
    requestAnimationFrame(() => {if (messages.isConnected && !find.value) messages.scrollTop = messages.scrollHeight;});
    if (t.status === 'waiting' && t.permissionRequested) {
      const inbox = el('a', 'Рассмотреть запрос во входящих', 'btn primary'); inbox.href = '#inbox/permission';
      detail.append(group('Разрешение на чтение docs/report.md', inbox));
    }
    if (t.id === 'report' && t.status === 'waiting' && !t.permissionRequested) {
      const answer = input();
      function reply(text) { if (window.taskPreview.answer(t.id, text)) refresh('Ответ добавлен в чат.'); }
      detail.append(group('Какие задачи включить в отчёт?', actions(button('Все', () => reply('Все задачи')), button('В очереди', () => reply('Только задачи в очереди'))),
        field('Свой ответ', answer), button('Отправить ответ', () => reply(answer.value))));
    }
    if (t.runs.length) detail.append(link('Открыть результат', t.id + '/result/summary', 'link'));
    if (archive) {detail.append(button('Восстановить из архива', () => {t.status = t.beforeArchive || 'planned'; refresh('Задача восстановлена.');})); return;}
    if (t.status === 'accepted') {detail.append(el('p', 'Результат принят.')); return;}
    if (t.status === 'planned') {
      const prompt = input(t.prompt, true);
      const save = run => {if (prompt.value.trim()) {t.prompt = prompt.value.trim(); if (run) startAttempt(t); refresh();}};
      const pending = {attachments: t.promptFiles};
      detail.append(field('Исходное поручение', prompt), attachmentInput(pending, prompt),
        actions(button('Запустить', () => save(true), 'btn primary'), button('Сохранить поручение', () => save(false))));
      return;
    }
    if (t.status === 'queued') {
      detail.append(group('Ожидает свободной рабочей копии или слота',
        button('Снять с очереди запуска', () => {t.status = t.runs.length ? 'review' : 'planned'; refresh();})));
      return;
    }
    if (t.status === 'waiting') {
      if (t.queue.length) detail.append(showQueue(t));
      return;
    }
    const working = t.status === 'running';
    const attachments = attachmentInput(t, draft);
    function send() {
      const text = draft.value.trim();
      if (!text && !t.attachments.length) return draft.focus();
      const files = t.attachments;
      const quotes = t.draftQuotes.filter(q => text.includes(q.quoted));
      if (working) {t.queue.push({text, files, quotes}); t.queueOpen = true;}
      else {
        t.messages.push(['Вы', text, files, quotes]); startAttempt(t); t.reviseMode = false;
      }
      t.draft = ''; t.draftQuotes = []; t.attachments = []; refresh(working ? 'Добавлено в очередь.' : labels[t.status] + '.');
    }
    draft.onkeydown = e => {if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {e.preventDefault(); send();}};
    if (working || t.queue.length) detail.append(showQueue(t));
    const composer = stack('tw-composer');
    const tools = actions(attachments, button(working ? 'В очередь' : 'Отправить', send, 'btn primary'));
    composer.append(field(t.reviseMode ? 'Замечание к результату' : 'Следующее сообщение', draft), tools);
    detail.append(composer);
  }
  function renderResult(t, detail, tab) {
    detail.append(tabs(resultNav, tab, t.id + '/result/'));
    if (!t.runs.length) {detail.append(el('p', 'После завершения попытки здесь появится результат.')); return;}
    const run = t.runs[t.attempt];
    const attempts = t.runs.map((r, i) => [String(i), 'Попытка ' + (i + 1) + ' · ' + r.agent]);
    detail.append(field('Попытка', choices(attempts, String(t.attempt), value => {t.attempt = Number(value); t.file = ''; refresh();})));
    if (tab === 'summary') detail.append(group('Итог работы', el('p', run.summary), el('p', 'Проверки · ' + run.check)));
    if (tab === 'checks') detail.append(group('Проверки', el('p', run.check), el('pre', run.report, 'tw-code')));
    if (tab === 'history') detail.append(group('Попытка ' + (t.attempt + 1), el('p', 'Исполнитель · ' + run.agent),
      el('p', run.summary), link('Открыть изменения попытки', t.id + '/result/changes')));
    if (tab === 'files') detail.append(group('Сохранённые вложения', disclosure('Прочитать файл · отчёт.txt', el('pre', run.report, 'tw-code'))));
    if (tab === 'changes') {
      const differences = {};
      const compared = t.allDiff ? t.runs.slice(0, t.attempt + 1) : [run];
      for (const attempt of compared) for (const [file, lines] of Object.entries(attempt.files)) {
        differences[file] = [...new Set([...(differences[file] || []), ...lines])];
      }
      const paths = Object.keys(differences);
      if (!paths.length) {detail.append(el('p', 'У попытки нет сохранённых изменений.')); return;}
      const path = paths.includes(t.file) ? t.file : paths[0];
      detail.append(actions(field('Сравнение', choices(['За попытку', 'Все изменения'], t.allDiff ? 'Все изменения' : 'За попытку', value => {t.allDiff = value === 'Все изменения'; refresh();})),
        field('Файл', choices(paths, path, value => {t.file = value; refresh();}))));
      const diff = stack('tw-code tw-diff'), commentPanel = stack();
      differences[path].forEach((line, i) => {
        if (!/^[+-]/.test(line) || t.status === 'accepted') {diff.append(el('div', line)); return;}
        const number = 13 + i;
        const row = button(line, () => {
          const note = input('', true);
          const add = button('Добавить в следующий шаг', () => {
            if (!note.value.trim()) return note.focus();
            t.draft += (t.draft ? '\n' : '') + 'Попытка ' + (t.attempt + 1) + ', ' + path + ':' + number + '\n' + line + '\n' + note.value.trim();
            selectTask(t.id + '/chat');
          });
          commentPanel.replaceChildren(field('Замечание к строке ' + number, note), add); note.focus();
        }, line.startsWith('+') ? 'tw-add' : 'tw-remove');
        row.title = 'Добавить замечание к строке ' + number;
        diff.append(row);
      });
      detail.append(diff, commentPanel);
    }
    if (t.status === 'review' && t.attempt === t.runs.length - 1) {
      detail.append(actions(button('Принять результат', () => {window.taskPreview.accept(t.id); refresh('Результат принят.');}, 'btn primary'),
        button('На доработку', () => {t.reviseMode = true; selectTask(t.id + '/chat');})));
    }
    if (t.status === 'failed') detail.append(link('Подготовить повторный запуск', t.id + '/chat'));
  }

  function showParameters(t, detail) {
    const project = projects.get(t.project);
    const memory = choices(['Как в проекте', 'Включена', 'Выключена'], t.memory, value => {t.memory = value;});
    const workspace = choices(['Рабочая копия проекта', 'Отдельная копия Git'], t.workspace, value => {t.workspace = value;});
    const context = [t.prompt, ...t.messages.map(([a, msg]) => a + ': ' + msg), t.draft].filter(Boolean).join('\n\n');
    detail.append(group('Параметры запуска', el('p', t.mode + ' · ' + project.path), field('Память задачи', memory), field('Рабочая копия', workspace)),
      disclosure('Контекст следующего запуска', disclosure('Полный текст запроса', el('pre', context, 'tw-code'))),
      disclosure('Подготовка Git', el('p', 'Рабочий каталог · ' + project.path), link('Настроить Git и проверку проекта', t.id + '/rules')));
    if (['running', 'waiting'].includes(t.status)) detail.append(disclosure('Остановить локальную работу',
      button('Подтвердить остановку', () => {t.status = 'interrupted'; t.permissionRequested = false; dispatchQueue(); refresh('Демонстрационная попытка прервана.');})));
    else if (t.status !== 'archived') detail.append(disclosure('Поместить задачу в архив',
      button('Архивировать', () => {t.beforeArchive = t.status; t.status = 'archived'; window.dispatchEvent(new Event('preview-attention-changed')); selectTask('archive');})));
    else detail.append(button('Восстановить из архива', () => {t.status = t.beforeArchive || 'planned'; selectTask(t.id);}));
  }
  function showRules(t, detail) {
    const p = projects.get(t.project), rules = input(p.rules, true), check = input(p.check),
      reviewer = choices(agents, p.reviewer), remote = input(p.remote ?? 'origin'), base = input(p.base ?? 'main');
    detail.append(group('Инструкции проекта', field('Текст правил', rules)), group('Проверка и ревью', field('Команда проверки', check), field('Ревьюер', reviewer)),
      disclosure('Настройки Git', field('Remote', remote), field('Базовая ветка', base)),
      actions(button('Сохранить правила', () => {
        Object.assign(p, {rules: rules.value, check: check.value, reviewer: reviewer.value, remote: remote.value, base: base.value}); refresh('Правила проекта сохранены в макете.');
      }, 'btn primary')));
    const memory = el('a', 'Память проекта', 'link');
    const target = window.previewMemoryRoute?.(t.project, p.path);
    if (target) {memory.href = target; detail.append(memory);}
  }

  function installStyles() {
    if (document.getElementById('task-workspace-style')) return;
    const style = el('style'); style.id = 'task-workspace-style';
    style.textContent = `
      .layout:has(.tw-focus){grid-template-columns:1fr}
      .layout:has(.tw-focus)>aside{display:none}
      .tw-focus{width:100%;max-width:980px;margin:auto}
      .tw-field{display:flex;flex-direction:column;align-items:flex-start;gap:4px;margin:6px 0;max-width:100%;font-size:13px;font-weight:600}
      .tw-field input,.tw-field select,.tw-field textarea,.tw-queue textarea{box-sizing:border-box;max-width:100%;background:var(--paper);color:var(--ink);border:1px solid var(--line);border-radius:6px;padding:7px 9px;font:inherit;font-weight:400}
      .tw-field textarea,.tw-queue textarea{width:100%;min-height:55px;resize:vertical}
      .tw-actions{display:flex;align-items:center;flex-wrap:wrap;gap:7px;margin:8px 0}
      .tw-actions a[aria-current=page]{background:var(--selected);color:var(--accent);box-shadow:inset 0 -2px var(--accent)}
      .tw-section{border-top:1px solid var(--line);padding-top:12px;margin:14px 0}
      .tw-section h2{font-size:17px;margin:0 0 8px}
      .tw-disclosure{border-top:1px solid var(--line);margin:8px 0;padding:7px 0}
      .tw-disclosure summary{color:var(--accent);cursor:pointer;font-size:14px;font-weight:600}
      .tw-messages{display:grid;gap:12px;margin:16px 0;overflow-wrap:anywhere}
      .tw-message{max-width:min(65ch,95%);padding:10px 13px;border-left:3px solid var(--line)}
      .tw-message.own{border:0;border-radius:10px;background:var(--selected);justify-self:end}
      .tw-message p{margin:4px 0;white-space:pre-line}
      .tw-meta{display:flex;align-items:center;justify-content:space-between;gap:12px}
      .tw-message strong,.tw-message .tw-quiet{font-size:12px}
      .tw-quiet{background:none;border:0;color:var(--muted);padding:3px 0;cursor:pointer}
      .tw-code{background:var(--base);padding:10px;overflow:auto;white-space:pre-wrap;overflow-wrap:anywhere;font:13px/1.5 ui-monospace,monospace}
      .tw-diff button{display:block;width:100%;text-align:left;font:inherit;color:var(--ink);border:none;cursor:pointer;padding:3px 5px}
      .tw-diff button:hover{outline:1px solid var(--accent)}
      .tw-add{background:var(--selected)}.tw-remove{background:transparent}
      .tw-current-match{outline:2px solid var(--accent)}.tw-match-count{font-size:12px;color:var(--muted)}
      .tw-queue{padding-inline-start:24px}.tw-queue li{margin:8px 0}
      .tw-tree{margin:18px 0 0}.tw-tree h3{font-size:15px;margin:0 0 7px}.tw-tree .tw-disclosure{margin:0;padding:5px 0}
      .tw-file-list{display:flex;flex-wrap:wrap;gap:6px;margin:4px 0}
      .tw-file{display:inline-flex;align-items:center;gap:5px;max-width:100%;padding:4px 8px;background:var(--base);border:1px solid var(--line);border-radius:6px;overflow-wrap:anywhere;font-size:13px}
      .tw-file img{width:32px;height:26px;object-fit:contain}
      .tw-file .tw-quiet{padding:3px 4px}
      .tw-attachments{display:flex;align-items:center;gap:6px;max-width:100%;flex-wrap:wrap}
      .tw-composer{background:var(--base);border:1px solid var(--line);border-radius:8px;padding:7px 10px}
      .tw-composer .tw-field,.tw-composer .tw-actions{margin:0}
      .tw-composer textarea{min-height:44px;background:var(--paper)}
      .tw-composer .tw-actions{justify-content:space-between;margin-top:5px}
      .tw-chat>.tw-actions>.tw-disclosure{margin:0;border:0}
      .tw-chat .tw-section{margin:8px 0}
      @media(min-width:700px) and (min-height:550px){
        .layout:has(.tw-chat)>article{padding:clamp(12px,1.8vw,22px) clamp(16px,2.4vw,36px)}
        .tw-chat{display:flex;flex-direction:column;height:clamp(446px,calc(100dvh - 148px),860px)}
        .tw-chat>h1{font-size:clamp(26px,3vw,36px);margin:2px 0 6px}
        .tw-chat>.tw-actions{margin:3px 0}
        .tw-chat .tw-actions .tw-field{display:flex;flex-direction:row;align-items:center;margin:0}
        .tw-chat .tw-messages{flex:1 1 60px;min-height:46px;overflow:auto;align-content:start;margin:5px 0 9px}
        .tw-chat .tw-disclosure>.tw-queue{max-height:125px;overflow:auto}
        .tw-chat .tw-attachments .tw-file-list{max-height:60px;overflow:auto}
        .tw-message{padding:7px 10px}
      }
      .tw-status{color:var(--accent);font-weight:550;margin-top:8px}
      [hidden].tw-field{display:none}
    `;
    document.head.append(style);
  }
  function syncProfiles() {
    const paths = new Set([...projects.values()].map(project => project.path));
    for (const profile of window.settingsPreview?.projects?.() || []) {
      if (!profile.name || !profile.path || paths.has(profile.path)) continue;
      const name = projects.has(profile.name) ? profile.name + ' (' + profile.path + ')' : profile.name;
      projects.set(name, {path: profile.path, rules: '', memory: 'Как в проекте', check: '', reviewer: 'Codex'});
      paths.add(profile.path);
    }
  }
  window.renderTaskWorkspace = view => {
    installStyles(); syncProfiles();
    activeView = view;
    const {route, rail, detail, focusHeading} = view;
    const page = route[0] || selected;
    const section = Object.hasOwn(nav, route[1]) ? route[1] : 'chat';
    const result = Object.hasOwn(resultNav, route[2]) ? route[2] : 'summary';
    detail.replaceChildren(); showRail(rail, [page, ...route.slice(1)]);
    if (page === 'catalog' || page === 'archive') listing(detail, page === 'archive');
    else if (page === 'new') create(detail);
    else {
      const task = tasks.get(page);
      if (!task) {
        heading(detail, 'Задача не найдена'); detail.append(link('Все проекты', 'catalog')); return;
      }
      if (selected !== page) {previous = selected; selected = page; showRail(rail, [page]);}
      const content = stack(focusChat && section === 'chat' ? 'tw-focus' : 'tw-workspace');
      if (section === 'chat' && ['running', 'interrupted', 'failed', 'review'].includes(task.status)) content.classList.add('tw-chat');
      detail.append(content);
      heading(content, task.title, task.project, task.number);
      content.append(controls(task, section), tabs(nav, section, task.id + '/'));
      if (section === 'chat') renderChat(task, content);
      if (section === 'result') renderResult(task, content, result);
      if (section === 'context') showParameters(task, content);
      if (section === 'rules') showRules(task, content);
    }
    if (announce) {
      const status = el('p', announce, 'tw-status'); status.setAttribute('role','status');
      detail.querySelector('h1')?.after(status); announce = '';
    }
    if (focusHeading) detail.querySelector('h1')?.focus({preventScroll:true});
  };
  document.addEventListener('keydown', e => {
    if (location.hash && !/^#tasks(?:\/|$)/.test(location.hash)) return;
    if (e.ctrlKey && e.key === 'Tab' && previous) {e.preventDefault(); selectTask(previous);}
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'f') {
      const find = document.querySelector('.tw-disclosure input[type=search]');
      if (find) {e.preventDefault(); find.closest('details').open = true; find.focus();}
    }
  });
})();
