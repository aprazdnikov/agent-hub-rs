// The prototype edits a shared draft for all eight pages. Refreshing the page resets the fixtures.
(() => {
  'use strict';

  const groups = [
    ['Подключения', [['telegram', 'Telegram и доступ'], ['workspace', 'Рабочие каталоги'], ['agents', 'Агенты']]],
    ['Рабочие процессы', [['projects', 'Проекты'], ['actions', 'Действия'], ['speech', 'Голосовые сообщения']]],
    ['Приложение', [['application', 'Запуск и обновления'], ['diagnostics', 'Диагностика']]]
  ];
  const sectionTitles = Object.fromEntries(groups.flatMap(([, sections]) => sections));
  const names = {claude: 'Claude Code', codex: 'Codex', qwen: 'Qwen Code', hermes: 'Hermes', opencode: 'OpenCode', pi: 'Pi'};
  const agentOptions = Object.entries(names);
  const modes = {
    claude: ['default', 'acceptEdits', 'plan', 'bypassPermissions'],
    codex: ['read-only', 'workspace-write', 'danger-full-access'],
    qwen: ['plan', 'default', 'auto-edit', 'yolo'],
    hermes: ['default', 'accept_edits', 'dont_ask', 'yolo'],
    pi: ['off', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max']
  };
  const approvals = ['untrusted', 'on-request', 'never'];
  const defaultSettings = {
    telegram: {token: 'demo-token', chat: '-100123450001', users: '73011', progress: 'Компактный', miniApp: false, port: '8787'},
    workspace: {root: '~/Projects', snapshots: '~/.agent-hub'},
    roles: {topics: 'claude', implementer: 'codex', reviewer: 'claude', approval: '600', background: '1800'},
    agents: {
      claude: {path: 'claude', model: '', mode: 'default', budget: ''},
      codex: {path: 'codex', model: '', mode: 'workspace-write', approval: 'on-request', key: ''},
      qwen: {path: 'qwen', model: '', mode: 'default', endpoint: '', key: ''},
      hermes: {path: 'hermes', model: '', profile: '', mode: 'default'},
      opencode: {path: 'opencode', model: ''},
      pi: {path: 'pi', model: '', thinking: 'medium', mode: 'default'}
    },
    projects: [
      {id: 'vitrina', name: 'Витрина', cwd: 'vitrina', agent: 'qwen', model: '', mode: '', actions: ['build'], checks: [{type: 'HTTP', name: 'Витрина', address: 'http://localhost:3000', value: '200'}]},
      {id: 'atlas', name: 'Atlas', cwd: 'atlas', agent: 'claude', model: '', mode: '', actions: [], checks: []}
    ],
    actions: [{id: 'build', name: 'Проверить сборку', command: 'cargo check --locked', cwd: '~/Projects/vitrina'}],
    speech: {provider: 'local', whisper: 'whisper-cli', model: '~/Models/ggml-base.bin', ffmpeg: 'ffmpeg', url: '', apiModel: '', key: ''},
    application: {autoUpdate: true}
  };
  const clone = obj => JSON.parse(JSON.stringify(obj));
  let saved = clone(defaultSettings);
  let draft = clone(saved);
  // These controls are immediate system actions in the desktop app and independent of the draft.
  const system = {scale: '100', savedScale: '100', bot: true, follow: true, autostart: false, update: '', diagnostics: '', logLevel: 'Все', search: '', preview: ''};
  const logs = [
    ['11:21:02', 'INFO', 'telegram', 'Бот подключён к группе -100123450001.'],
    ['11:21:10', 'WARN', 'group', 'Запрос отклонён. Группа -100123450002 отличается от настроенной.'],
    ['11:21:34', 'WARN', 'access', 'Запрос отклонён. Пользователь 73012 отсутствует в списке доступа.'],
    ['11:22:05', 'INFO', 'tasks', 'Витрина · Задача #4 запущена через Qwen Code.'],
    ['11:23:15', 'ERROR', 'doctor', 'HTTP-проверка демонстрационного ресурса вернула 503.']
  ];
  let serial = 0;
  let message = '';
  let context;
  let controls = null;

  function el(tag, text, cls) {
    const node = document.createElement(tag);
    if (text !== undefined) node.textContent = text;
    if (cls) node.className = cls;
    return node;
  }
  function options(select, choices) {
    for (const item of choices) {
      const [value, label] = Array.isArray(item) ? item : [item, item];
      select.append(new Option(label, value));
    }
  }
  function href(route, label, cls, current = false) {
    const a = el('a', label, cls);
    a.href = '#settings/' + route;
    if (current) a.setAttribute('aria-current', 'page');
    return a;
  }
  function button(label, fn, primary = false) {
    const b = el('button', label, 'btn' + (primary ? ' primary' : ''));
    b.type = 'button';
    b.onclick = fn;
    return b;
  }
  function note(parent, text) { parent.append(el('p', text, 'settings-note')); }
  function box(title) {
    const p = el('section', undefined, 'settings-panel panel');
    if (title) p.append(el('h2', title));
    context.detail.append(p);
    return p;
  }
  function actions(parent, ...items) {
    const row = el('div', undefined, 'settings-actions actions');
    row.append(...items);
    parent.append(row);
    return row;
  }
  function field(parent, label, object, key, config = {}) {
    const wrapper = el('label', undefined, 'settings-field');
    wrapper.append(el('span', label));
    let input;
    if (config.choices) {
      input = el('select');
      options(input, config.choices);
    } else if (config.area) {
      input = el('textarea');
      input.rows = 3;
    } else {
      input = el('input');
      input.type = config.type || 'text';
      if (config.placeholder) input.placeholder = config.placeholder;
      if (input.type === 'password') input.autocomplete = 'off';
    }
    input.value = object[key] ?? '';
    const changed = () => {
      object[key] = input.value;
      message = '';
      if (config.change) config.change(input.value);
      syncBar();
    };
    input.addEventListener(config.choices ? 'change' : 'input', changed);
    wrapper.append(input);
    parent.append(wrapper);
    return input;
  }
  function pathField(parent, label, object, key, samples) {
    const input = field(parent,label,object,key);
    const chooser = button('Выбрать…', () => {
      const modal = el('dialog',undefined,'settings-dialog');
      const heading = el('h2',label); heading.id = 'settings-path-title';
      modal.setAttribute('aria-labelledby',heading.id); modal.append(heading);
      note(modal,'Выберите пример пути или введите свой прямо в форме.');
      const paths = [...new Set([input.value,...samples].filter(Boolean))];
      const selection = {path: paths[0]};
      field(modal,'Демонстрационные пути',selection,'path',{choices: paths});
      actions(modal,button('Отмена',()=>modal.close()),button('Выбрать',()=>{
        input.value = selection.path;
        input.dispatchEvent(new Event('input',{bubbles:true}));
        modal.close(); input.focus();
      },true));
      document.body.append(modal);
      modal.addEventListener('close',()=>modal.remove(),{once:true});
      modal.showModal();
    });
    chooser.setAttribute('aria-label','Выбрать путь · ' + label);
    const row = el('div',undefined,'settings-path');
    input.id = 'settings-path-' + ++serial;
    input.parentElement.htmlFor = input.id;
    input.parentElement.insertAdjacentElement('afterend',row);
    row.append(input,chooser);
  }
  function check(parent, label, checked, onChange) {
    const row = el('label', undefined, 'settings-check');
    const input = el('input');
    input.type = 'checkbox';
    input.checked = checked;
    input.onchange = () => { onChange(input.checked); syncBar(); };
    row.append(input, document.createTextNode(label));
    parent.append(row);
  }
  function switcher(parent, values, active, prefix) {
    const list = el('div', undefined, 'settings-tabs tabs');
    for (const [id, label] of values) list.append(href(prefix + '/' + id, label, 'btn', id === active));
    parent.append(list);
  }
  function redraw() { if (location.hash.startsWith('#settings')) render({...context, focusHeading: false}); }
  function announce(text) { message = text; syncBar(); }
  function dialog(title, explanation, confirmLabel, operation, typedName = null) {
    const modal = el('dialog', undefined, 'settings-dialog');
    const heading = el('h2', title);
    heading.id = 'settings-dialog-title';
    modal.setAttribute('aria-labelledby', heading.id);
    modal.append(heading, el('p', explanation));
    const submit = button(confirmLabel, () => { modal.close(); operation(); }, true);
    if (typedName !== null) {
      const input = field(modal, 'Название для подтверждения', {value: ''}, 'value');
      submit.disabled = true;
      input.addEventListener('input', () => { submit.disabled = input.value !== typedName; });
    }
    const cancel = button('Отмена', () => modal.close());
    actions(modal, cancel, submit);
    document.body.append(modal);
    modal.addEventListener('close', () => modal.remove(), {once: true});
    modal.showModal();
    cancel.focus();
  }
  function validation() {
    const t = draft.telegram;
    const values = [t.token.trim(), t.chat.trim(), t.users.trim()];
    if (values.some(Boolean) && (!values.every(Boolean) || !/^-\d+$/.test(t.chat.trim()) || !/^\d+(?:[ ,\n]+\d+)*$/.test(t.users.trim()))) {
      return ['telegram', 'Проверьте токен, числовой chat_id группы и список user_id. Для локальной работы очистите все три поля.'];
    }
    if (!draft.workspace.root.trim()) return ['workspace', 'Укажите корень рабочих каталогов.'];
    if (t.miniApp && (!/^\d+$/.test(t.port) || Number(t.port) < 1 || Number(t.port) > 65535))
      return ['telegram', 'Укажите порт от 1 до 65535.'];
    if (![draft.roles.approval, draft.roles.background].every(v => /^\d+$/.test(v) && Number(v) > 0)) return ['agents/general', 'Укажите положительное время ожидания.'];
    for (const project of draft.projects) {
      if (!project.name.trim() || !project.cwd.trim()) return ['projects/' + project.id, 'Укажите название проекта и рабочий каталог.'];
      if (project.checks.some(c => !c.name.trim() || !c.address.trim() || !/^\d+$/.test(c.value))) return ['projects/' + project.id, 'Заполните название, адрес и числовой параметр проверки.'];
    }
    for (const action of draft.actions) {
      if (!action.name.trim() || !action.command.trim()) return ['actions/' + action.id, 'Укажите название действия и команду.'];
    }
    return null;
  }
  function save() {
    const issue = validation();
    if (issue) { announce(issue[1]); location.hash = 'settings/' + issue[0]; return; }
    const complete = () => { if (credentialsChanged) system.bot = Boolean(draft.telegram.token); saved = clone(draft); announce('Настройки сохранены в макете'); };
    const credentialsChanged = ['token','chat','users'].some(k => saved.telegram[k] !== draft.telegram[k]);
    if (credentialsChanged && saved.telegram.token && system.bot) dialog('Сохранить настройки Telegram?', 'В приложении изменение доступа перезапустит бота и остановит текущие сессии. В макете изменятся демонстрационные настройки.', 'Сохранить и перезапустить', complete);
    else complete();
  }
  function syncBar() {
    if (!controls) return;
    const dirty = JSON.stringify(draft) !== JSON.stringify(saved);
    controls.save.disabled = !dirty;
    controls.cancel.disabled = !dirty;
    controls.state.textContent = message || (dirty ? 'Есть несохранённые изменения' : 'Все изменения сохранены');
  }
  function saveBar(parent) {
    const state = el('span', undefined, 'settings-note');
    state.setAttribute('role','status');
    controls = {
      state, save: button('Сохранить', save, true),
      cancel: button('Отменить изменения', () => { draft = clone(saved); message = 'Изменения отменены'; redraw(); })
    };
    actions(parent, controls.save, controls.cancel, state);
    syncBar();
  }
  function telegram() {
    const p = box('Подключение бота');
    field(p, 'Токен бота', draft.telegram, 'token', {type: 'password'});
    field(p, 'chat_id группы', draft.telegram, 'chat');
    field(p, 'Разрешённые user_id', draft.telegram, 'users');
    field(p, 'Прогресс задач в Telegram', draft.telegram, 'progress', {choices: ['Компактный', 'Подробный']});
    check(p, 'Telegram Mini App · альфа', draft.telegram.miniApp, enabled => {
      draft.telegram.miniApp = enabled;
      if (!enabled) draft.telegram.port = '8787';
      redraw();
    });
    if (draft.telegram.miniApp) {
      const port = field(p, 'Порт на 127.0.0.1', draft.telegram, 'port', {type: 'number'});
      port.min = 1;
      port.max = 65535;
    }
    note(p, 'Используйте вымышленные данные. Для локального режима оставьте реквизиты подключения пустыми.');
    actions(p, button('Очистить настройки Telegram', () => dialog('Очистить настройки Telegram?', 'Токен, группа и разрешённые пользователи будут очищены в черновике.', 'Очистить', () => {
      Object.assign(draft.telegram, {token: '',chat: '',users: '',miniApp: false,port: '8787'}); message = ''; redraw();
    })));
  }
  function workspace() {
    const p = box('Каталоги хаба');
    pathField(p, 'Корень рабочих каталогов', draft.workspace, 'root', ['~/Projects','~/Work']);
    pathField(p, 'Каталог снимков', draft.workspace, 'snapshots', ['~/.agent-hub','~/Backups/agent-hub']);
    note(p, 'Для макета доступны демонстрационные пути. В приложении откроется системный выбор каталога.');
  }
  function agents(id) {
    if (!Object.hasOwn(names, id)) id = 'general';
    switcher(context.detail, [['general', 'Общие'], ...agentOptions], id, 'agents');
    if (id === 'general') {
      const p = box('Распределение ролей');
      const warning = el('p', undefined, 'settings-note');
      const update = () => { warning.textContent = draft.roles.implementer === draft.roles.reviewer ? 'Один агент выполняет задачу и проверяет результат.' : ''; };
      for (const [key,label] of [['topics','Агент для новых тем'],['implementer','Исполнитель по умолчанию'],['reviewer','Ревьюер по умолчанию']]) {
        field(p, label, draft.roles, key, {choices: agentOptions, change: update});
      }
      p.append(warning); update();
      const limits = box('Время ожидания');
      field(limits, 'Ожидание подтверждения, с', draft.roles, 'approval', {type: 'number'});
      field(limits, 'Фоновые задачи, с', draft.roles, 'background', {type: 'number'});
      return;
    }
    const p = box(names[id]);
    const settings = draft.agents[id];
    pathField(p, 'Путь к ' + id, settings, 'path', [id, '/usr/local/bin/' + id]);
    if (id === 'hermes') field(p, 'Профиль', settings, 'profile', {placeholder: 'активный профиль Hermes'});
    field(p, 'Модель', settings, 'model', {placeholder: 'Из настроек ' + names[id]});
    switch (id) {
      case 'claude':
        field(p, 'Режим разрешений', settings, 'mode', {choices: modes.claude});
        field(p, 'Лимит на задачу, $', settings, 'budget', {type: 'number', placeholder: 'Без лимита'});
        break;
      case 'codex':
        field(p, 'Песочница', settings, 'mode', {choices: modes.codex});
        field(p, 'Одобрения', settings, 'approval', {choices: approvals});
        field(p, 'API-ключ OpenAI', settings, 'key', {type: 'password', placeholder: 'Вход через codex login'});
        break;
      case 'qwen':
        field(p, 'Одобрения', settings, 'mode', {choices: modes.qwen});
        field(p, 'Базовый URL API', settings, 'endpoint', {placeholder: 'Из настроек Qwen'});
        field(p, 'API-ключ Qwen', settings, 'key', {type: 'password'});
        break;
      case 'hermes':
        field(p, 'Одобрения', settings, 'mode', {choices: modes.hermes});
        break;
      case 'opencode': note(p, 'В приложении вход и провайдеры настраиваются через opencode auth login.'); break;
      case 'pi':
        field(p, 'Уровень размышлений', settings, 'thinking', {choices: modes.pi});
        field(p, 'Одобрения', settings, 'mode', {choices: ['default','yolo']});
        break;
    }
    const hint = el('p',undefined,'settings-note');
    const syncPermissions = () => {
      const hints = [];
      if (settings.mode === 'bypassPermissions' || settings.mode === 'yolo') hints.push('Этот режим разрешает агенту выполнять действия без обычного подтверждения.');
      if (id === 'codex' && settings.mode === 'danger-full-access') hints.push('Команды выполняются без песочницы ОС.');
      if (id === 'codex' && settings.approval === 'never') hints.push('Codex не запросит подтверждение.');
      if (id === 'pi' && settings.mode === 'default') hints.push('Хаб запрашивает подтверждение для bash, edit и write.');
      hint.textContent = hints.join(' ');
    };
    p.append(hint);
    p.addEventListener('change',syncPermissions);
    syncPermissions();
  }
  function projectModeChoices(agent) {
    if (agent === 'codex') return modes.codex.flatMap(mode => approvals.map(approval => mode + '/' + approval));
    return modes[agent] || [];
  }
  function relationList(parent, choices, selected, onToggle, emptyText) {
    if (!choices.length) note(parent, emptyText);
    for (const [id,label] of choices) check(parent, label, selected.includes(id), value => onToggle(id,value));
  }
  function projects(id) {
    const index = box('Профили проектов');
    switcher(index, draft.projects.map(p => [p.id, p.name || 'Новый проект']), id || draft.projects[0]?.id, 'projects');
    actions(index, button('Добавить проект', () => {
      const project = {id: 'demo-project-' + ++serial, name: 'Новый проект', cwd: '', agent: 'codex', model: '', mode: '',actions: [], checks: []};
      draft.projects.push(project); message = ''; location.hash = 'settings/projects/' + project.id;
    }));
    const project = draft.projects.find(p => p.id === id) || draft.projects[0];
    if (!project) return;
    const p = box('Параметры проекта');
    field(p, 'Название проекта', project, 'name');
    pathField(p, 'Каталог проекта', project, 'cwd', ['vitrina','atlas','lab']);
    field(p, 'Агент проекта', project, 'agent', {choices: agentOptions, change() { project.model = ''; project.mode = ''; redraw(); }});
    field(p, 'Модель', project, 'model', {placeholder: 'Из общих настроек'});
    const available = projectModeChoices(project.agent);
    if (available.length) field(p, 'Режим', project, 'mode', {choices: [['','Общие настройки'], ...available]});
    else note(p, 'Режим задаётся самим OpenCode CLI.');
    const links = box('Связанные действия');
    relationList(links, draft.actions.map(a => [a.id,a.name]), project.actions,
      (actionId, link) => { project.actions = project.actions.filter(id => id !== actionId); if (link) project.actions.push(actionId); },
      'Именованные команды можно добавить в разделе «Действия».');
    const checks = box('Проверки ресурсов для /doctor');
    for (const c of project.checks) {
      const block = el('fieldset'); block.append(el('legend',c.type));
      field(block, 'Название проверки ' + c.type, c, 'name');
      field(block, c.type === 'HTTP' ? 'URL' : 'Хост', c, 'address');
      field(block, c.type === 'HTTP' ? 'Ожидаемый HTTP-статус' : 'Порт', c, 'value', {type: 'number'});
      actions(block, button('Убрать проверку', () => { project.checks.splice(project.checks.indexOf(c),1); message = ''; redraw(); }));
      checks.append(block);
    }
    function addCheck(type) {
      project.checks.push({type, name: '', address: type === 'HTTP' ? 'http://localhost:3000' : 'localhost', value: type === 'HTTP' ? '200' : '5432'});
      message = ''; redraw();
    }
    actions(checks, button('Добавить HTTP', () => addCheck('HTTP')), button('Добавить TCP', () => addCheck('TCP')));
    actions(p, button('Удалить проект…', () => dialog('Удалить проект «' + project.name + '»?', 'На ПК удаляются профиль, задачи, правила, память проекта и привязки к темам. Файлы, сессии и сами темы сохраняются. В этом макете удаляется только профиль из списка настроек.', 'Удалить проект', () => {
      draft.projects = draft.projects.filter(p => p.id !== project.id);
      if (location.hash === '#settings/projects') redraw(); else location.hash = 'settings/projects';
    }, project.name)));
  }
  function actionList(id) {
    const current = draft.actions.find(a => a.id === id) || draft.actions[0];
    const p = box('Действия в Telegram');
    switcher(p, [['edit','Команды'],['menu','Меню /actions']], id === 'menu' ? 'menu' : 'edit', 'actions');
    if (id === 'menu') {
      const menu = box('Предпросмотр Telegram');
      note(menu, 'Запуск и остановка моделируются в этой вкладке.');
      if (!draft.actions.length) note(menu,'В меню пока нет команд.');
      for (const a of draft.actions) {
        const playing = system.preview === a.id;
        actions(menu, button((playing ? 'Остановить · ' : 'Запустить · ') + a.name, () => {
          system.preview = playing ? '' : a.id; message = playing ? 'Предпросмотр остановлен' : 'Предпросмотр запуска'; redraw();
        }));
      }
      return;
    }
    switcher(p, draft.actions.map(a => [a.id,a.name || 'Новое действие']), current?.id, 'actions');
    actions(p, button('Добавить действие', () => {
      const a = {id: 'demo-action-' + ++serial, name: 'Новое действие', command: '', cwd: ''};
      draft.actions.push(a); message = ''; location.hash = 'settings/actions/' + a.id;
    }));
    if (!current) return;
    const edit = box('Параметры команды');
    field(edit, 'Название действия', current, 'name');
    field(edit, 'Команда', current, 'command', {area: true});
    pathField(edit, 'Рабочий каталог', current, 'cwd', ['~/Projects/vitrina','~/Projects/atlas']);
    const linked = box('Связанные проекты');
    for (const project of draft.projects) check(linked, project.name, project.actions.includes(current.id), on => {
      project.actions = project.actions.filter(id => id !== current.id);
      if (on) project.actions.push(current.id);
    });
    actions(edit, button('Убрать действие', () => dialog('Убрать действие «' + current.name + '»?', 'Кнопка исчезнет из демонстрационного меню /actions.', 'Убрать действие', () => {
      draft.actions = draft.actions.filter(a => a.id !== current.id);
      for (const project of draft.projects) project.actions = project.actions.filter(id => id !== current.id);
      if (location.hash === '#settings/actions') redraw(); else location.hash = 'settings/actions';
    })));
  }
  function speech() {
    const p = box('Распознавание голоса');
    const s = draft.speech;
    field(p, 'Способ распознавания', s, 'provider', {choices: [['off','Выключено'],['local','Локально — Whisper.cpp'],['api','OpenAI-совместимый API']], change: redraw});
    if (s.provider === 'local') {
      pathField(p, 'Путь к whisper-cli', s, 'whisper', ['whisper-cli','/usr/local/bin/whisper-cli']);
      pathField(p, 'Файл модели Whisper.cpp', s, 'model', ['~/Models/ggml-base.bin','~/Models/ggml-small.bin']);
      pathField(p, 'Путь к ffmpeg', s, 'ffmpeg', ['ffmpeg','/usr/bin/ffmpeg']);
    } else if (s.provider === 'api') {
      field(p, 'Базовый URL API', s, 'url', {placeholder: 'https://api.example.com/v1'});
      field(p, 'Модель распознавания', s, 'apiModel', {placeholder: 'whisper-1'});
      field(p, 'API-ключ распознавания', s, 'key', {type: 'password'});
    } else note(p, 'Распознавание голосовых сообщений выключено.');
  }
  function application() {
    const p = box('Оформление');
    const styleTitle = el('div', 'Стиль интерфейса');
    styleTitle.id = 'design-label';
    const styles = el('div', undefined, 'preview-segment');
    styles.setAttribute('role','group'); styles.setAttribute('aria-labelledby', styleTitle.id);
    for (const [value, name] of [['classic','Классический'], ['kylig','Kylig · новый']]) {
      const choice = el('button', name);
      choice.type = 'button'; choice.dataset.value = value;
      choice.setAttribute('aria-pressed', String(document.documentElement.dataset.design === value));
      choice.onclick = () => {
        setPreviewDesign(value);
        for (const b of styles.children) b.setAttribute('aria-pressed', String(b === choice));
      };
      styles.append(choice);
    }
    p.append(styleTitle, styles);
    const label = el('label', undefined, 'settings-field');
    const caption = el('span', 'Масштаб интерфейса · ' + system.scale + '%');
    const range = el('input'); Object.assign(range, {type: 'range', min: '75', max: '150', step: '5', value: system.scale});
    const sample = el('p','Пример текста интерфейса');
    const saveScale = button('Сохранить масштаб', () => { system.savedScale = system.scale; message = 'Масштаб сохранён в макете'; redraw(); });
    const undoScale = button('Отменить масштаб', () => { system.scale = system.savedScale; redraw(); });
    const updateSample = () => {
      caption.textContent = 'Масштаб интерфейса · ' + system.scale + '%';
      sample.style.fontSize = (Number(system.scale) * 0.16) + 'px';
      saveScale.disabled = undoScale.disabled = system.scale === system.savedScale;
    };
    range.oninput = () => { system.scale = range.value; updateSample(); };
    label.append(caption,range); p.append(label,sample); updateSample();
    actions(p, button('Сбросить до 100%', () => { system.scale = '100'; redraw(); }), saveScale, undoScale);
    note(p, 'На этой странице масштаб, автозапуск и обновления используют демонстрационное состояние.');
    const launch = box('Автозапуск при входе');
    note(launch, system.autostart ? 'Включён в макете' : 'Выключен в макете');
    actions(launch, button(system.autostart ? 'Выключить' : 'Включить', () => { system.autostart = !system.autostart; redraw(); }));
    actions(launch, button('Проверить состояние', () => announce(system.autostart ? 'Демонстрационный автозапуск включён' : 'Демонстрационный автозапуск выключен')));
    const updates = box('Обновления');
    check(updates, 'Автоматически проверять обновления', draft.application.autoUpdate, enable => { draft.application.autoUpdate = enable; });
    if (system.update === 'available') {
      note(updates, 'Для примера доступна демонстрационная сборка.');
      actions(updates,button('Установить',()=>dialog('Установить демонстрационное обновление?', 'Макет покажет шаг перезапуска. Скачивания файлов и установки в систему не будет.', 'Установить',()=>{
        system.update = 'installed'; redraw();
      })));
    } else if (system.update === 'installed') {
      note(updates, 'Демонстрационная сборка готова к перезапуску.');
      actions(updates,button('Перезапустить',()=>dialog('Перезапустить демонстрационную сборку?', 'Состояние макета будет сохранено в текущей вкладке.', 'Перезапустить',()=>{
        system.update = 'current'; redraw();
      })));
    } else {
      note(updates, system.update === 'current' ? 'Проверка завершена. Демонстрационная сборка актуальна.' : 'Версия 1.3.2');
      actions(updates, button(system.update === 'current' ? 'Проверить снова' : 'Проверить обновления', () => { system.update = 'available'; redraw(); }));
    }
  }
  function diagnostics(tab) {
    const showLog = tab === 'log';
    switcher(context.detail, [['status','Состояние'],['log','Журнал']], showLog ? 'log' : 'status', 'diagnostics');
    if (!showLog) {
      const bot = box('Telegram-бот');
      note(bot, !saved.telegram.token ? 'Локальный режим' : system.bot ? 'Бот запущен · 2 темы' : 'Бот остановлен');
      if (saved.telegram.token) {
        const toggle = () => { system.bot = !system.bot; message = system.bot ? 'Демонстрационный бот запущен' : 'Демонстрационный бот остановлен'; redraw(); };
        actions(bot, button(system.bot ? 'Остановить бота' : 'Запустить бота', () => {
          if (system.bot) dialog('Остановить бота?', 'В макете изменится состояние подключения.', 'Остановить', toggle);
          else toggle();
        }));
      }
      const p = box('Проверка сохранённых настроек');
      note(p, 'Демонстрационные результаты проверки подключений и установленных CLI.');
      if (JSON.stringify(draft) !== JSON.stringify(saved)) note(p, 'Проверяются сохранённые параметры. В форме есть правки.');
      const list = el('dl', undefined, 'facts');
      for (const [title,value] of [['Бот',system.bot && saved.telegram.token ? 'Подключён' : 'Выключен'],['Каталог проектов',saved.workspace.root], ...agentOptions.map(([id,name]) => [name, saved.agents[id].path || id])]) {
        const row = el('div', undefined, 'fact'); row.append(el('dt',title),el('dd',value)); list.append(row);
      }
      p.append(list);
      note(p, 'Недоставленные ответы · очередь пуста');
      actions(p, button(system.diagnostics ? 'Повторить проверку' : 'Проверить настройки', () => { system.diagnostics = 'Результаты демонстрационной проверки обновлены'; redraw(); }),
        href('telegram','Открыть настройки доступа','btn'));
      if (system.diagnostics) note(p,system.diagnostics);
      return;
    }
    const p = box('Журнал');
    const back = href('diagnostics/status','Диагностика','btn'); back.prepend(glyph('caret-left'));
    actions(p, back);
    check(p,'Автопрокрутка',system.follow,on => { system.follow = on; if (on) list.scrollTop = list.scrollHeight; });
    const logLevels = ['ERROR','WARN','INFO','DEBUG','TRACE'];
    const level = field(p,'Уровень',system,'logLevel',{choices: ['Все',...logLevels]});
    const query = field(p, 'Поиск по тексту, времени или ID', system, 'search');
    const list = el('div', undefined, 'settings-events'); p.append(list);
    function filtered() {
      const needle = system.search.toLocaleLowerCase().trim();
      return logs.filter(log => (system.logLevel === 'Все' || logLevels.indexOf(log[1]) <= logLevels.indexOf(system.logLevel)) && log.join(' ').toLocaleLowerCase().includes(needle));
    }
    function drawResults() {
      list.replaceChildren();
      for (const log of filtered()) {
        const item = el('div', undefined, 'settings-event');
        item.append(el('small', log.slice(0,3).join(' · ')), el('p',log[3]));
        if (log[2] === 'group') {
          actions(item, button('Использовать chat_id', () => {
            draft.telegram.chat = '-100123450002';
            message = 'Проверьте группу и сохраните настройки'; location.hash = 'settings/telegram';
          }));
        }
        if (log[2] === 'access') {
          actions(item, button('Добавить user_id 73012 в черновик', () => {
            const ids = draft.telegram.users.split(/[ ,\n]+/).filter(Boolean);
            draft.telegram.users = [...new Set([...ids,'73012'])].join(', ');
            message = 'Проверьте разрешённых пользователей и сохраните настройки'; location.hash = 'settings/telegram';
          }));
        }
        list.append(item);
      }
      if (!list.childElementCount) note(list, 'Подходящих событий нет.');
    }
    level.addEventListener('change',drawResults); query.addEventListener('input',drawResults); drawResults();
    actions(p, button('Папка журналов', () => announce('В приложении будет открыта папка, содержащая agent-hub.log.')),
      button('Копировать видимые строки', async () => {
      const text = filtered().map(row => row.join(' · ')).join('\n');
      if (!text) { announce('Нет строк для копирования'); return; }
      try { await navigator.clipboard.writeText(text); announce('Видимые строки скопированы'); }
      catch { const t = el('textarea'); t.value = text; t.readOnly = true; t.setAttribute('aria-label','Строки журнала для копирования'); list.replaceChildren(t); t.focus(); t.select(); announce('Строки выделены для копирования'); }
    }));
  }
  function render({route = [], rail, detail, focusHeading = false}) {
    context = {route,rail,detail};
    const [page, sub] = route;
    const section = Object.hasOwn(sectionTitles,page) ? page : 'telegram';
    rail.replaceChildren(el('h2','Настройки'));
    const picker = el('select', undefined, 'mobile-picker');
    picker.setAttribute('aria-label','Раздел настроек');
    for (const [title,pages] of groups) {
      const group = el('section',undefined,'group');
      group.append(el('h3',title));
      for (const [key,label] of pages) group.append(href(key,label,'choice',key === section));
      const optgroup = el('optgroup'); optgroup.label = title; options(optgroup,pages); picker.append(optgroup);
      rail.append(group);
    }
    picker.value = section;
    picker.onchange = () => { location.hash = 'settings/' + picker.value; };
    rail.append(picker);
    const heading = el('h1',sectionTitles[section]); heading.tabIndex = -1;
    detail.replaceChildren(el('div','Настройки','kicker'),heading);
    const body = el('div',undefined,'settings-workspace');
    detail.append(body);
    context.detail = body;
    saveBar(body);
    switch (section) {
      case 'telegram': telegram(); break;
      case 'workspace': workspace(); break;
      case 'agents': agents(sub); break;
      case 'projects': projects(sub); break;
      case 'actions': actionList(sub); break;
      case 'speech': speech(); break;
      case 'application': application(); break;
      case 'diagnostics': diagnostics(sub); break;
    }
    // Keep the host element for local rerenders, not the inner wrapper.
    context.detail = detail;
    if (focusHeading) heading.focus({preventScroll: true});
  }
  const styles = document.createElement('style');
  styles.textContent = `
    .settings-workspace { min-width:0; }
    .settings-panel { margin:22px 0 0; border-top:1px solid var(--line); padding-top:16px; }
    .settings-panel h2,.settings-dialog h2 { font-size:18px; margin:0 0 12px; }
    .settings-field { display:grid; gap:4px; max-width:32rem; margin:10px 0; font-size:14px; }
    .settings-field input,.settings-field select,.settings-field textarea,.settings-events textarea { box-sizing:border-box; width:100%; min-width:0; font:inherit; border:1px solid var(--line); color:var(--ink); background:var(--paper); border-radius:6px; padding:8px; }
    .settings-check { display:flex; align-items:center; gap:8px; margin:10px 0; }
    .settings-actions,.settings-tabs { display:flex; flex-wrap:wrap; align-items:center; gap:6px; margin:10px 0; }
    .settings-workspace .btn,.settings-dialog .btn { display:inline-block; padding:7px 10px; border:1px solid var(--line); border-radius:6px; background:var(--paper); color:var(--ink); text-decoration:none; cursor:pointer; font:inherit; font-size:14px; }
    .settings-workspace .btn[aria-current],.settings-workspace .primary,.settings-dialog .primary { background:var(--accent); color:var(--ky-on-accent); }
    .settings-workspace .btn:disabled,.settings-dialog .btn:disabled { opacity:.5; cursor:default; }
    .settings-workspace fieldset { border:1px solid var(--line); border-radius:6px; padding:10px; margin:8px 0; min-width:0; }
    .settings-path { display:flex; gap:5px; max-width:32rem; margin:-6px 0 12px; }
    .settings-path input { min-width:0; flex:1; padding:8px; border:1px solid var(--line); background:var(--paper); color:var(--ink); border-radius:6px; font:inherit; font-size:14px; }
    .settings-note { color:var(--muted); font-size:13px; max-width:65ch; }
    .settings-note:empty { display:none; }
    .settings-dialog { border:1px solid var(--line); border-radius:10px; padding:20px; background:var(--paper); color:var(--ink); width:min(30rem,80%); }
    .settings-dialog::backdrop { background:var(--ky-backdrop); }
    .settings-event { border-bottom:1px solid var(--line); padding:10px 0; }
    .settings-event small { color:var(--muted); }
    .settings-event p { margin:3px 0; overflow-wrap:anywhere; }
    .layout:has(.settings-events) { grid-template-columns:1fr; }
    .layout:has(.settings-events) > aside { display:none; }
  `;
  document.head.append(styles);
  window.renderSettingsWorkspace = render;
  function projectPath(root, configured) {
    const cwd = configured.trim();
    if (/^(?:~(?:[\\/]|$)|[A-Za-z]:[\\/]|[\\/]{2})/.test(cwd)) return cwd;
    const base = root.trim();
    const drive = base.match(/^[A-Za-z]:/);
    if (cwd.startsWith('/')) return cwd;
    if (drive && cwd.startsWith('\\')) return drive[0] + cwd;
    const separator = base.includes('\\') ? '\\' : '/';
    const relative = separator === '\\' ? cwd.replaceAll('/', '\\') : cwd;
    return base.replace(/[\\/]+$/, '') + separator + relative;
  }
  window.settingsPreview = {
    projects() {
      return saved.projects.map(project => ({
        name: project.name,
        path: projectPath(saved.workspace.root, project.cwd)
      }));
    },
    configureDemo({root, agent, chatId = '', userId = '', token = ''}) {
      if (JSON.stringify(draft) !== JSON.stringify(saved)) return false;
      const selectedAgent = Object.hasOwn(names,agent) ? agent : agentOptions.find(([,label]) => label === agent)?.[0];
      if (!selectedAgent || typeof root !== 'string' || !root.trim()) return false;
      saved.workspace.root = root;
      saved.roles.topics = selectedAgent;
      Object.assign(saved.telegram,{chat:String(chatId), users:String(userId), token:String(token)});
      system.bot = Boolean(token);
      draft = clone(saved);
      if (location.hash.startsWith('#settings')) redraw();
      return true;
    }
  };
})();
