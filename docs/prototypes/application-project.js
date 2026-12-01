(() => {
  'use strict';
  const projects = { shop: 'Витрина', atlas: 'Atlas' };
  const directories = { shop: '/projects/vitrina', atlas: '/projects/atlas' };
  const topics = [
    { id: 'order', number: 42, name: 'Форма заказа', project: 'shop', agent: 'Qwen Code', state: 'Работает', stage: 'Выполняется', progress: 'Проверяю оформление с доставкой и самовывозом.', session: 'demo-qwen-42', memory: 'Как в настройках' },
    { id: 'report', number: 18, name: 'Отчёт по очереди', project: 'atlas', agent: 'Claude Code', state: 'Работает', stage: 'Ожидает ответа', progress: 'Какие задачи включить в отчёт?', session: 'demo-claude-18', memory: 'Включена' },
    { id: 'search', number: 36, name: 'Поиск по каталогу', project: 'shop', agent: 'Codex', state: 'Свободна', stage: 'Завершено', progress: 'Обновил фокус после сброса фильтра. Проверки пройдены.', session: 'demo-codex-36', memory: 'Выключена' }
  ];
  const filter = { query: '', agent: '', state: '', stage: '', open: false };
  const stages = ['Нет данных', 'Подготовка', 'Выполняется', 'Ожидает разрешения', 'Ожидает ответа',
    'Фоновые задачи', 'Завершается', 'Останавливается', 'Завершено', 'Остановлено', 'Ошибка'];
  let lastProject = 'shop';
  let topicNotice = '';
  const memoryTabs = [['records', 'Записи'], ['context', 'Пакет контекста'], ['manage', 'Управление']];

  // All changes belong to this page instance, including simulated exports.
  function record(key, title, kind, texts, source) {
    return { key, title, kind, status: 'Активная', revisions: texts.map((body, i) => ({ number: i + 1, body, source })) };
  }
  function store(records) {
    return { records, query: '', filter: 'Активная', key: '', revision: 0,
      selected: new Map(), brief: {}, budget: 16384, packet: '', auto: false, snapshot: null, generation: 1 };
  }
  const memory = {
    shop: store([
      record('checkout-options', 'Доставка и самовывоз', 'Решение', ['Проверяем доставку курьером.', 'Проверяем доставку и самовывоз отдельными сценариями.'], 'Задача «Форма заказа» · обсуждение вариантов'),
      record('search-focus', 'Фокус после сброса', 'Ход работы', ['После сброса фильтра курсор остаётся в поле поиска. Проверено на двух размерах окна.'], 'Задача «Поиск по каталогу» · попытка 1')
    ]),
    atlas: store([record('queue-report', 'Состав отчёта', 'Контекст', ['Для отчёта собираем задачи проекта Atlas. Состав выборки уточняем у владельца.'], 'Задача «Отчёт по очереди» · исходное поручение')])
  };

  function node(tag, className = '', ...children) {
    const element = document.createElement(tag);
    if (className) element.className = className;
    element.append(...children);
    return element;
  }
  function heading(text) {
    const title = node('h1', '', text);
    title.tabIndex = -1;
    return title;
  }
  function link(text, href, className = 'btn', icon) {
    const a = node('a', className, text);
    if (icon) a.prepend(glyph(icon));
    a.href = href;
    return a;
  }
  function button(text, fn, primary = false) {
    const b = node('button', primary ? 'btn primary' : 'btn', text);
    b.type = 'button';
    b.onclick = fn;
    return b;
  }
  function pick(label, options, value, fn) {
    const select = node('select');
    select.setAttribute('aria-label', label);
    for (const [id, title] of options) select.add(new Option(title, id));
    select.value = value;
    select.onchange = () => fn(select.value);
    return select;
  }
  function strings(items) { return items.map(x => [x, x]); }
  function field(text, control) { return node('label', 'project-field', text, control); }
  function textBox(label, value, change) {
    const control = node('input');
    control.type = 'text';
    control.value = value;
    control.setAttribute('aria-label', label);
    control.oninput = () => change(control.value);
    return control;
  }
  function facts(pairs) {
    const list = node('dl', 'facts');
    for (const [key, value] of pairs) list.append(node('div', 'fact', node('dt', '', key), node('dd', '', value)));
    return list;
  }
  function panel(title, ...children) { return node('section', 'panel', node('h2', '', title), ...children); }
  function actions(...items) { return node('div', 'actions', ...items); }
  function disclosure(title, ...items) { return node('details', 'project-disclosure', node('summary', '', title), ...items); }
  function info() {
    const el = node('p', 'project-notice');
    el.setAttribute('role', 'status');
    return el;
  }
  function verify(slot, title, note, action, confirm = 'Подтвердить') {
    const preview = node('section', 'panel', node('h3', '', title), node('p', '', note));
    const yes = button(confirm, action);
    const cancel = button('Отмена', () => slot.replaceChildren());
    preview.append(actions(yes, cancel));
    slot.replaceChildren(preview);
    cancel.focus();
  }
  function side(rail, title, choices, current) {
    const group = node('section', 'group');
    const select = pick(title, choices, current, value => { location.hash = value; });
    select.className = 'mobile-picker';
    for (const [url, name] of choices) {
      const row = link(name, url, 'choice');
      if (url === current) row.setAttribute('aria-current', 'page');
      group.append(row);
    }
    rail.replaceChildren(node('h2', '', title), select, group);
  }
  function finish(ctx) {
    if (ctx.focusHeading) ctx.detail.querySelector('h1')?.focus({ preventScroll: true });
  }
  const css = node('style');
  css.textContent = `
    .project-field{display:flex;flex-direction:column;gap:4px;font-size:13px;font-weight:600;min-width:0}
    .project-field input,.project-field select,.project-field textarea,.project-filter{max-width:100%;font:inherit;color:var(--ink);background:var(--paper);border:1px solid var(--line);border-radius:5px;padding:7px 9px}
    .project-fields{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(150px,100%),1fr));gap:10px;margin:12px 0}
    .project-rows{display:grid;margin:10px 0}
    .project-rows .choice{padding:10px 0;border-radius:0;border-bottom:1px solid var(--line)}
    .project-disclosure{padding:9px 0;border-bottom:1px solid var(--line)}
    .project-disclosure summary{font-weight:600;color:var(--accent);cursor:pointer}
    .project-disclosure[open]>summary{margin-bottom:10px}
    .project-notice:empty{display:none}.project-notice{overflow-wrap:anywhere;color:var(--accent)}
    .project-packet{white-space:pre-wrap;overflow-wrap:anywhere;padding:12px;background:var(--rail)}
    .project-controls{margin:12px 0;display:grid;gap:7px}
    .project-rail-picker{display:block;width:100%;margin-bottom:12px}
  `;
  document.head.append(css);

  window.renderTopicsWorkspace = ctx => {
    const { rail, detail, route } = ctx;
    const topic = topics.find(x => x.id === route[0]);
    const choices = [['#topics', 'Все темы'], ...topics.map(t => ['#topics/' + t.id, projects[t.project] + ' · ' + t.name])];
    side(rail, 'Темы Telegram', choices, topic ? '#topics/' + topic.id : '#topics');
    const notice = info();
    const update = () => window.renderTopicsWorkspace({ ...ctx, focusHeading: false });
    if (topic) {
      const confirmBox = node('div');
      const setMessage = text => { notice.textContent = text; };
      const topicAddress = 'https://t.me/c/<группа>/' + topic.number;
      async function copy(text) {
        try {
          await navigator.clipboard.writeText(text);
          setMessage('Скопировано из эскиза: ' + text);
        } catch { setMessage('Текст для ручного копирования: ' + text); }
      }
      const inspect = actions(
        button('Открыть в Telegram', () => setMessage('В приложении откроется тема №' + topic.number + ' в Telegram. В эскизе используется демонстрационная группа.')),
        button('Копировать ссылку', () => copy(topicAddress)),
        button('Открыть папку', () => setMessage('Путь для файлового менеджера в приложении: ' + directories[topic.project]))
      );
      if (topic.session) inspect.append(button('Копировать ID сессии', () => copy(topic.session)));
      const lifecycle = actions();
      if (topic.state === 'Работает') {
        lifecycle.append(button('Остановить', () => {
          topic.state = 'Свободна'; topic.stage = 'Остановлено'; topic.progress = 'Выполнение в демонстрационной теме остановлено.';
          update();
        }));
      } else {
        if (topic.session) lifecycle.append(button('Сбросить сессию…', () => verify(confirmBox, 'Сбросить сессию темы?', 'Следующее поручение начнётся с новой сессии.', () => {
          topic.session = ''; topic.stage = 'Нет данных'; topic.progress = 'Сведения о запуске отсутствуют.'; update();
        }, 'Сбросить сессию')));
        lifecycle.append(button('Удалить тему…', () => verify(confirmBox, 'Удалить «' + topic.name + '» · #' + topic.number + '?', 'Будет удалена тема в демонстрационном списке. В Telegram такое действие также удалит её сообщения для всей группы.', () => {
          topics.splice(topics.indexOf(topic), 1); topicNotice = 'Тема удалена из демонстрационного списка.'; location.hash = '#topics';
        }, 'Удалить тему')));
      }
      const mode = pick('Память темы', strings(['Как в настройках', 'Включена', 'Выключена']), topic.memory, value => {
        topic.memory = value; setMessage('Параметр памяти сохранён для следующего запуска.');
      });
      detail.replaceChildren(link('Все темы', '#topics', 'link preview-back', 'caret-left'), node('div', 'kicker', projects[topic.project] + ' / #' + topic.number),
        heading(topic.name), node('p', 'lead', topic.agent + ' · ' + topic.state),
        panel('Параметры и прогресс', facts([['Последний этап', topic.stage], ['Последняя активность', topic.progress], ['Каталог проекта', directories[topic.project]], ['Сессия', topic.session || 'Ещё не создана']]),
          field('Память темы', mode), actions(link('Открыть задачу', '#tasks/' + topic.id), link('Память проекта', '#memory/records/' + topic.project))),
        panel('Действия темы', inspect, lifecycle, confirmBox), notice);
    } else {
      const results = node('div', 'project-rows');
      const count = node('p', 'lead');
      const list = () => {
        results.replaceChildren();
        const q = filter.query.trim().toLocaleLowerCase('ru');
        const found = topics.filter(t =>
          (t.name + ' ' + projects[t.project] + ' ' + directories[t.project]).toLocaleLowerCase('ru').includes(q) &&
          (!filter.agent || t.agent === filter.agent) && (!filter.state || t.state === filter.state) && (!filter.stage || t.stage === filter.stage));
        count.textContent = 'Показано тем — ' + found.length + ' из ' + topics.length;
        for (const t of found) {
          const row = link(t.name, '#topics/' + t.id, 'choice');
          row.append(node('small', '', projects[t.project] + ' · ' + t.agent + ' · ' + t.state + ' · ' + t.stage)); results.append(row);
        }
        if (!found.length) results.append(node('p', '', 'По этим условиям тем нет.'));
      };
      const q = textBox('Найти тему по названию или каталогу', filter.query, v => { filter.query = v; list(); });
      q.placeholder = 'Название темы или каталог';
      const filters = node('div', 'project-fields');
      for (const [key, label, all, values] of [
        ['agent', 'Агент', 'Все агенты', ['Claude Code', 'Codex', 'Qwen Code', 'Hermes', 'OpenCode', 'Pi']],
        ['state', 'Состояние', 'Все состояния', ['Работает', 'Свободна']],
        ['stage', 'Этап', 'Все этапы', stages]
      ]) {
        filters.append(field(label, pick(label, [['', all], ...strings(values)], filter[key], v => { filter[key] = v; list(); })));
      }
      const filterButton = button('Фильтры', () => { filter.open = !filter.open; update(); });
      filterButton.setAttribute('aria-expanded', String(filter.open));
      notice.textContent = topicNotice;
      const tools = actions(filterButton, button('Сбросить фильтры', () => {
        Object.assign(filter, { query: '', agent: '', state: '', stage: '' }); update();
      }), button('Синхронизировать', () => {
        topicNotice = 'В эскизе доступны ' + topics.length + ' темы. В приложении бот проверяет их наличие в группе.';
        notice.textContent = topicNotice;
      }));
      detail.replaceChildren(heading('Темы Telegram'), field('Поиск тем', q), tools);
      if (filter.open) detail.append(filters);
      detail.append(count, results, notice); list();
    }
    finish(ctx);
  };

  const memoryProjects = { ...projects, help: 'Справка', worktree: 'Витрина · worktree' };
  const memoryPaths = { ...directories, help: '/projects/help', worktree: '/projects/vitrina-worktree' };
  memory.worktree = store([]);
  memory.help = store([]);
  // The task catalogue and the memory sample use two spellings for the demo root.
  function projectPath(path) {
    return path.trim().replaceAll('\\', '/').replace(/^~?\/[Pp]rojects(?=\/|$)/, '/projects').replace(/\/+$/, '') || '/';
  }
  const projectIds = new Map(Object.entries(memoryPaths).map(([id, path]) => [projectPath(path), id]));
  window.previewMemoryRoute = (title, path) => {
    if (!path?.trim()) return '#memory/records/unavailable';
    const key = projectPath(path);
    let id = projectIds.get(key);
    if (!id) {
      const suffix = Array.from(crypto.getRandomValues(new Uint32Array(4)), word => word.toString(16).padStart(8, '0')).join('');
      id = 'folder-' + suffix;
      projectIds.set(key, id);
      memoryProjects[id] = title;
      memoryPaths[id] = path.trim();
      memory[id] = store([]);
    }
    return mpath('records', id);
  };
  const bindings = {};
  const memoryStatuses = ['Активная', 'Устаревшая', 'В архиве'];
  const briefFields = [['goal', 'Цель'], ['constraints', 'Ограничения'], ['state', 'Состояние'], ['next', 'Следующий шаг'], ['sources', 'Источники поручения']];
  function clearDraft(db) { db.selected.clear(); db.packet = ''; db.brief = {}; }
  function newest(item) { return item.revisions[item.revisions.length - 1]; }
  function mpath(tab, project, ...rest) { return '#memory/' + [tab, project, ...rest].join('/'); }

  function recordsView(db, project) {
    const rows = node('div', 'project-rows');
    const notice = info();
    const updateList = () => {
      rows.replaceChildren();
      const query = db.query.trim().toLocaleLowerCase('ru');
      for (const item of db.records) {
        const revision = newest(item);
        if (db.filter && db.filter !== item.status) continue;
        if (![item.key, item.title, revision.body, revision.source].join(' ').toLocaleLowerCase('ru').includes(query)) continue;
        const row = link(item.title, mpath('records', project, item.key, revision.number), 'choice');
        row.append(node('small', '', item.kind + ' · ' + item.key + ' · r' + revision.number + ' · ' + item.status)); rows.append(row);
      }
      if (!rows.childElementCount) rows.append(node('p', '', db.records.length ? 'По этим условиям записей нет.' : 'Хранилище пусто.'));
    };
    const exact = disclosure('По ключу');
    const key = textBox('Ключ записи', db.key, value => { db.key = value; });
    const revision = textBox('Ревизия, 0 — последняя', String(db.revision), value => { db.revision = value; });
    const open = () => {
      const match = db.records.find(entry => entry.key === db.key.trim());
      const number = Number(db.revision);
      const candidate = match && (number === 0 ? newest(match) : match.revisions.find(r => r.number === number));
      if (!candidate) { notice.textContent = 'Такой ключ или ревизия отсутствует в проекте.'; return; }
      location.hash = mpath('records', project, match.key, candidate.number);
    };
    exact.append(node('div', 'project-fields', field('Ключ записи', key), field('Ревизия, 0 — последняя', revision)), button('Открыть запись', open), notice);
    const q = textBox('Поиск записей', db.query, value => { db.query = value; updateList(); });
    const status = pick('Статус записи', [['', 'Все записи'], ...strings(memoryStatuses)], db.filter, v => { db.filter = v; updateList(); });
    const controls = node('div', 'project-fields', field('Найти запись', q), field('Статус', status));
    const reset = button('Сбросить поиск и статус', () => { q.value = ''; status.value = ''; db.query = ''; db.filter = ''; updateList(); });
    updateList();
    return panel('Поиск записей', controls, reset, rows, exact);
  }

  function revisionView(db, project, item, revision, update) {
    const section = panel(item.title);
    const confirmSlot = node('div');
    section.append(link('Все записи', mpath('records', project), 'link preview-back', 'caret-left'),
      facts([['Ключ', item.key], ['Категория', item.kind], ['Статус', item.status]]),
      field('История ревизий', pick('История ревизий', item.revisions.map(r => [String(r.number), 'Ревизия ' + r.number]),
        String(revision.number), value => { location.hash = mpath('records', project, item.key, value); })),
      node('h3', '', 'Содержание'), node('p', '', revision.body), node('h3', '', 'Источники'), node('p', '', revision.source));
    const added = db.selected.get(item.key) === revision.number;
    section.append(actions(button(added ? 'Открыть пакет' : 'Добавить в пакет контекста', () => {
      if (added) { location.hash = mpath('context', project); return; }
      db.selected.set(item.key, revision.number); db.packet = ''; update();
    }, true)));
    const management = disclosure('Управление записью');
    const statusActions = actions();
    for (const [status, label] of [['Активная', 'Вернуть в активные'], ['Устаревшая', 'Пометить устаревшей'], ['В архиве', 'В архив']]) {
      if (status === item.status) continue;
      statusActions.append(button(label, () => verify(confirmSlot, 'Изменить статус записи?', '«' + item.title + '» получит статус «' + status + '».', () => {
        item.status = status; db.packet = ''; update();
      })));
    }
    management.append(statusActions);
    if (revision !== newest(item)) management.append(button('Удалить эту ревизию…', () => verify(confirmSlot, 'Удалить ревизию ' + revision.number + '?', 'Последняя ревизия записи сохранится.', () => {
      item.revisions = item.revisions.filter(r => r !== revision);
      db.packet = ''; location.hash = mpath('records', project, item.key, newest(item).number);
    }, 'Удалить ревизию')));
    management.append(button('Удалить запись…', () => verify(confirmSlot, 'Удалить запись и её историю?', 'Из демонстрационной памяти будет удалён ключ ' + item.key + '.', () => {
      db.records = db.records.filter(r => r !== item); db.selected.delete(item.key); db.packet = ''; location.hash = mpath('records', project);
    }, 'Удалить запись')), confirmSlot);
    section.append(management);
    return section;
  }

  function contextView(db, project, update) {
    const selected = node('div', 'project-rows');
    for (const [key, number] of db.selected) {
      selected.append(actions(link(key + ' · r' + number, mpath('records', project, key, number), 'link'), button('Убрать', () => {
        db.selected.delete(key); db.packet = ''; update();
      })));
    }
    if (!db.selected.size) selected.append(node('p', '', 'Откройте запись и добавьте нужную ревизию.'));
    const form = node('div', 'project-fields');
    const output = node('div');
    const notice = info();
    function showPacket() {
      output.replaceChildren();
      if (!db.packet) return;
      const preview = node('pre', 'project-packet', db.packet);
      output.append(node('h3', '', 'Предварительный просмотр'), preview, button('Проверить и скопировать', async () => {
        try {
          await navigator.clipboard.writeText(db.packet);
          notice.textContent = 'Демонстрационный пакет скопирован.';
        } catch { notice.textContent = 'Браузер ограничил буфер обмена. Пакет можно выделить и скопировать вручную.'; }
      }));
    }
    for (const [key, label] of briefFields) {
      const control = node('textarea');
      control.value = db.brief[key] || ''; control.rows = 2;
      control.oninput = () => { db.brief[key] = control.value; db.packet = ''; showPacket(); notice.textContent = ''; };
      form.append(field(label, control));
    }
    const budget = node('input');
    budget.type = 'number'; budget.min = 1024; budget.max = 65536; budget.value = db.budget;
    budget.oninput = () => { db.budget = Number(budget.value); db.packet = ''; showPacket(); };
    form.append(field('Бюджет, байт', budget));
    const build = button('Собрать пакет', () => {
      if (!db.selected.size || briefFields.some(([key]) => !db.brief[key]?.trim())) {
        notice.textContent = 'Выберите ревизию и заполните все поля поручения.'; return;
      }
      const bytes = text => new TextEncoder().encode(text).length;
      const sources = db.brief.sources.split('\n').filter(line => line.trim());
      if (sources.length > 8 || sources.some(source => bytes(source) > 2048) ||
          briefFields.some(([key]) => key !== 'sources' && bytes(db.brief[key]) > 4096)) {
        notice.textContent = 'Для поручения доступны четыре поля до 4096 байт и до восьми источников по 2048 байт.'; return;
      }
      const parts = briefFields.map(([key, label]) => label + ' — ' + db.brief[key].trim());
      for (const [key, number] of db.selected) {
        const item = db.records.find(r => r.key === key);
        const rev = item?.revisions.find(r => r.number === number);
        if (!rev) { notice.textContent = 'Выбранная ревизия недоступна. Уберите её и выберите другую.'; return; }
        parts.push([item.title + ' · r' + number + (rev !== newest(item) ? ' · историческая' : ''), item.status, rev.body, rev.source].join('\n'));
      }
      const packet = parts.join('\n\n');
      if (!Number.isInteger(db.budget) || db.budget < 1024 || db.budget > 65536 || bytes(packet) > db.budget) {
        notice.textContent = 'Укажите достаточный бюджет пакета от 1024 до 65536 байт.'; return;
      }
      db.packet = packet; notice.textContent = 'Пакет готов к проверке.'; showPacket();
    }, true);
    showPacket();
    return panel('Ревизии для следующего агента', selected, link('Выбрать записи', mpath('records', project), 'link'),
      node('h3', '', 'Поручение'), form, build, notice, output,
      link('Открыть процедуру продолжения работы', '../guide/procedures/continue-work-v1.md', 'link'));
  }

  function managementView(db, project, update) {
    const notice = info();
    const confirmSlot = node('div');
    const paths = Object.keys(memoryProjects).filter(p => memory[p] === db).map(p => memoryPaths[p]);
    const box = panel('Хранилище проекта', facts([['Каталог', memoryPaths[project]], ['Активные привязки', paths.join(', ')],
      ['Записей', String(db.records.length)], ['Поколение', String(db.generation)], ['Политика очистки', db.auto ? 'Автоматическая' : 'Ручная']]));
    const lifecycle = disclosure('Политика очистки', button(db.auto ? 'Перейти на ручную очистку…' : 'Включить автоочистку…', () => {
      verify(confirmSlot, 'Изменить политику очистки?', 'Политика применяется при будущей записи. Текущие записи сохранятся.', () => { db.auto = !db.auto; update(); });
    }));
    const exportPanel = disclosure('Экспорт и импорт');
    const importPreview = node('div');
    const exportStatus = info();
    const save = () => {
      db.snapshot = structuredClone(db.records); exportStatus.textContent = 'Снимок демонстрационного проекта сохранён в этом окне.';
    };
    const importRecords = () => {
      const source = db.snapshot ?? [record('release-notes', 'Порядок выпуска', 'Решение', ['Проверять контрольные суммы установщиков после публикации.'], 'Образец импорта')];
      const missing = source.filter(x => !db.records.some(r => r.key === x.key));
      importPreview.replaceChildren(facts([['Источник', db.snapshot ? 'Последний снимок этого окна' : 'Демонстрационный экспорт'], ['Новые записи', String(missing.length)], ['Совпадающие ключи', String(source.length - missing.length)]]));
      if (missing.length) importPreview.append(button('Импортировать в проект…', () => verify(confirmSlot, 'Импортировать записи?', missing.map(x => x.title).join(', '), () => {
        db.records.push(...structuredClone(missing)); update();
      }, 'Импортировать')));
      else importPreview.append(node('p', '', 'Все ключи снимка уже присутствуют в проекте.'));
    };
    exportPanel.append(actions(button('Экспорт…', save), button('Предпросмотр импорта', importRecords)), exportStatus, importPreview);
    const binding = disclosure('Перенос проекта и общая память');
    const other = Object.keys(memoryProjects).filter(k => k !== project);
    const source = pick('Исходный каталог', other.map(k => [k, memoryPaths[k]]), other[0], () => { confirmSlot.replaceChildren(); });
    const mode = pick('Режим привязки', [['share', 'Подключить общую память'], ['move', 'Перенести привязку']], 'share', () => { confirmSlot.replaceChildren(); });
    binding.append(node('div', 'project-fields', field('Исходный каталог', source), field('Привязка', mode)), button('Проверить привязку', () => {
      const from = source.value, selectedMode = mode.value;
      if (db === memory[from] || db.records.length || bindings[project]) {
        notice.textContent = 'Назначению нужен пустой отдельный каталог. Для примера выберите проект «Витрина · worktree».';
        return;
      }
      if (!memory[from].records.length) { notice.textContent = 'У исходного каталога нет записей.'; return; }
      verify(confirmSlot, 'Подтвердить привязку памяти?', memoryPaths[from] + ' → ' + memoryPaths[project] + '. ' + mode.selectedOptions[0].text, () => {
        memory[project] = memory[from]; bindings[project] = true;
        if (selectedMode === 'move') { memory[from] = store([]); delete bindings[from]; }
        clearDraft(memory[project]); update();
      });
    }));
    const generation = disclosure('Новое поколение');
    const checks = db.records.map(item => {
      const check = node('input'); check.type = 'checkbox'; check.value = item.key; check.checked = true;
      return node('label', '', check, ' ' + item.title);
    });
    generation.append(node('p', '', 'Сохраните снимок, затем выберите записи для нового поколения.'), button('Сохранить снимок', () => {
      save(); notice.textContent = 'Снимок сохранён в памяти этого окна.';
    }), node('div', 'project-controls', ...checks), button('Проверить новое поколение', () => {
      if (!db.snapshot) { notice.textContent = 'Сначала сохраните снимок.'; return; }
      const keep = checks.filter(c => c.firstChild.checked).map(c => c.firstChild.value);
      verify(confirmSlot, 'Создать новое поколение?', 'Будет сохранено записей: ' + keep.length + ' из ' + db.records.length + '.', () => {
        db.records = db.records.filter(r => keep.includes(r.key)); db.generation++; clearDraft(db); update();
      }, 'Создать поколение');
    }));
    box.append(exportPanel, lifecycle, binding, generation, notice, confirmSlot); return box;
  }

  window.renderMemoryWorkspace = ctx => {
    const { rail, detail, route } = ctx;
    if (route[1] && !Object.hasOwn(memoryProjects, route[1])) {
      side(rail, 'Память', Object.entries(memoryProjects).map(([id, name]) => [mpath('records', id), name]), '');
      detail.replaceChildren(heading('Память проекта'), node('p', '', 'Каталог отсутствует в текущем сеансе макета. Откройте его из списка проектов.'),
        link('Открыть список проектов', '#tasks/catalog', 'link'));
      finish(ctx);
      return;
    }
    const project = route[1] || lastProject;
    if (project !== lastProject) { clearDraft(memory[lastProject]); clearDraft(memory[project]); }
    lastProject = project;
    const db = memory[project];
    const tab = memoryTabs.some(([id]) => id === route[0]) ? route[0] : 'records';
    const choices = memoryTabs.map(([id, name]) => [mpath(id, project), name]);
    side(rail, 'Память', choices, mpath(tab, project));
    const selectProject = pick('Проект', Object.entries(memoryProjects), project, value => { location.hash = mpath(tab, value); });
    selectProject.className = 'project-rail-picker project-filter';
    rail.insertBefore(field('Проект', selectProject), rail.children[1]);
    const update = () => window.renderMemoryWorkspace({ ...ctx, focusHeading: false });
    let content;
    if (tab === 'context') content = contextView(db, project, update);
    else if (tab === 'manage') content = managementView(db, project, update);
    else {
      const item = db.records.find(r => r.key === route[2]);
      const revision = item && (route[3] ? item.revisions.find(r => r.number === Number(route[3])) : newest(item));
      content = item && revision ? revisionView(db, project, item, revision, update) : recordsView(db, project);
      if (route[2] && !revision) content.prepend(node('p', '', 'Запись или выбранная ревизия недоступна. Откройте актуальную запись.'));
    }
    const title = memoryTabs.find(([id]) => id === tab)[1];
    detail.replaceChildren(node('div', 'kicker', 'Память проекта / ' + memoryProjects[project]), heading(title), content);
    finish(ctx);
  };
})();
