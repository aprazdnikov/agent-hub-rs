// Входящие и первый запуск работают с данными этой вкладки.
(() => {
  const groups = [
    ['requests', 'Ждут вашего ответа'],
    ['problems', 'Нужно вмешаться'],
    ['reviews', 'Готово к проверке'],
  ];
  let project = 'Все проекты';
  let feedback = '';
  let customAnswer = false;
  let answerDraft = '';
  let setupMode = 'local';
  const setup = {root: '~/Projects', agent: 'Codex', chatId: '-1001234567890', userId: '12345', token: 'demo-token'};
  const tasks = () => window.taskPreview;

  function pending() {
    const status = id => tasks().get(id)?.status;
    const entries = [];
    if (status('report') === 'waiting' && !tasks().get('report').permissionRequested) entries.push({id: 'report', group: 'requests', project: 'Atlas', title: 'Отчёт по очереди', agent: 'Claude Code'});
    if (status('report') === 'waiting' && tasks().get('report').permissionRequested) entries.push({id: 'permission', group: 'requests', project: 'Atlas', title: 'Отчёт по очереди', agent: 'Claude Code'});
    if (status('delivery') === 'failed') entries.push({id: 'delivery', group: 'problems', project: 'Витрина', title: 'Проверка доставки', agent: 'Codex'});
    if (status('search') === 'review') entries.push({id: 'search', group: 'reviews', project: 'Витрина', title: 'Поиск по каталогу', agent: 'Codex'});
    return entries;
  }
  window.previewAttentionCount = () => pending().length;

  function el(tag, text = '', className = '') {
    const node = document.createElement(tag);
    if (text) node.textContent = text;
    if (className) node.className = className;
    return node;
  }
  function link(label, url, className = 'btn') {
    const node = el('a', label, className);
    node.href = url;
    return node;
  }
  function button(label, action, primary = false) {
    const node = el('button', label, primary ? 'btn primary' : 'btn');
    node.type = 'button';
    node.onclick = action;
    return node;
  }
  function options(values, value) {
    const node = el('select');
    values.forEach(item => node.add(new Option(item, item, false, value === item)));
    return node;
  }
  function field(text, control) {
    const label = el('label', text);
    label.append(control);
    return label;
  }

  function showSetup(route, rail, detail) {
    rail.append(el('h2', 'Первый запуск'), link('Ко входящим', '#inbox'));
    detail.append(el('h1', 'Настроить приложение'));
    if (route[1] === 'ready') {
      detail.append(el('h2', setupMode === 'local' ? 'Локальный режим готов' : 'Настройки Telegram сохранены'),
        el('p', setup.root + ' · ' + setup.agent), link('Открыть входящие', '#inbox', 'btn primary'));
      return;
    }
    const form = el('form', '', 'panel fields setup-form');
    if (route[1] !== 'configure') {
      const mode = options(['На компьютере', 'С Telegram'], setupMode === 'local' ? 'На компьютере' : 'С Telegram');
      form.append(field('Как будете работать?', mode));
      const next = el('button', 'Продолжить', 'btn primary');
      form.append(next, link('Открыть настройки', '#settings'));
      form.onsubmit = event => {
        event.preventDefault();
        setupMode = mode.value === 'На компьютере' ? 'local' : 'telegram';
        location.hash = 'inbox/setup/configure';
      };
    } else {
      function addInput(label, key, type = 'text') {
        const input = el('input');
        input.type = type;
        input.value = setup[key];
        input.required = true;
        input.oninput = () => setup[key] = input.value;
        form.append(field(label, input));
      }
      addInput('Рабочий каталог', 'root');
      const agent = options(['Claude Code', 'Codex', 'Qwen Code', 'Hermes', 'OpenCode', 'Pi'], setup.agent);
      agent.onchange = () => setup.agent = agent.value;
      form.append(field('Основной агент', agent));
      if (setupMode === 'telegram') {
        form.append(el('small', 'Для примера уже заполнены вымышленные реквизиты.'));
        addInput('Токен бота', 'token', 'password');
        addInput('chat_id группы', 'chatId');
        addInput('Разрешённые user_id', 'userId');
      }
      const message = el('p', '', 'inline-status');
      message.setAttribute('role','status');
      form.append(el('button', 'Завершить настройку', 'btn primary'), link('Назад', '#inbox/setup'), message);
      form.onsubmit = event => {
        event.preventDefault();
        const values = setupMode === 'local' ? {...setup, chatId: '', userId: '', token: ''} : {...setup};
        if (window.settingsPreview.configureDemo(values)) location.hash = 'inbox/setup/ready';
        else {
          message.textContent = 'Проверьте введённые значения и завершите редактирование настроек.';
          message.append(' ', link('Открыть настройки', '#settings', 'link'));
        }
      };
    }
    detail.append(form);
  }

  function card(entry, redraw) {
    const panel = el('section', '', 'panel inbox-card');
    panel.append(el('div', entry.project + ' / ' + entry.agent, 'kicker'), el('h3', entry.title));
    const actions = el('div', '', 'actions');
    function finish(message) {
      feedback = message;
      if (location.hash !== '#inbox') location.hash = 'inbox';
      else redraw();
      window.dispatchEvent(new Event('preview-attention-changed'));
    }
    if (entry.id === 'report') {
      const answer = text => {
        if (!text.trim()) return;
        tasks().answer('report', text.trim());
        answerDraft = '';
        customAnswer = false;
        finish('Ответ сохранён в чате «Отчёт по очереди».');
      };
      panel.append(el('p', 'Какие задачи включить в отчёт?'));
      actions.append(button('Все', () => answer('Все')), button('В очереди', () => answer('В очереди')),
        button('Свой ответ', () => { customAnswer = true; redraw(); document.getElementById('inbox-answer')?.focus(); }));
      panel.append(actions);
      if (customAnswer) {
        const form = el('form', '', 'fields');
        const input = el('textarea');
        input.id = 'inbox-answer';
        input.required = true;
        input.value = answerDraft;
        input.oninput = () => answerDraft = input.value;
        form.append(field('Ваш ответ', input), el('button', 'Отправить ответ', 'btn primary'));
        form.onsubmit = event => { event.preventDefault(); answer(input.value); };
        panel.append(form);
      }
      panel.append(link('Открыть чат', '#tasks/report', 'link'));
    } else if (entry.id === 'permission') {
      panel.append(el('p', 'Разрешить агенту прочитать docs/report.md?'));
      const details = el('details');
      details.append(el('summary', 'Подробнее о запросе'), el('p', 'Чтение файла docs/report.md в каталоге проекта Atlas. Разрешение действует один раз.'));
      panel.append(details);
      function decide(allow) {
        tasks().resolvePermission('report', allow);
        finish(allow ? 'Запрос разрешён один раз.' : 'Запрос отклонён.');
      }
      actions.append(button('Разрешить один раз', () => decide(true), true), button('Отклонить', () => decide(false)), link('Открыть чат', '#tasks/report', 'link'));
      panel.append(actions);
    } else if (entry.id === 'delivery') {
      panel.append(el('p', 'Проверка завершилась ошибкой. Откройте вывод команды, чтобы разобрать причину.'),
        link('Открыть проверку', '#tasks/delivery/result/checks'));
    } else {
      panel.append(el('p', 'После сброса фильтра курсор возвращается в поле поиска. Проверки пройдены.'),
        link('Проверить результат', '#tasks/search/result/summary', 'btn primary'));
    }
    return panel;
  }

  window.renderInboxWorkspace = function renderInboxWorkspace({route, rail, detail, focusHeading}) {
    function redraw() {
      rail.replaceChildren();
      detail.replaceChildren();
      renderInboxWorkspace({route, rail, detail, focusHeading: false});
    }
    if (route[0] === 'setup') {
      showSetup(route, rail, detail);
    } else {
      rail.append(el('h2', 'Входящие'));
      const filter = options(['Все проекты', 'Витрина', 'Atlas'], project);
      const filterLabel = field('Проект', filter);
      filterLabel.className = 'inbox-filter';
      rail.append(filterLabel);
      filter.onchange = () => {
        project = filter.value;
        feedback = '';
        if (location.hash !== '#inbox') location.hash = 'inbox';
        else redraw();
      };
      const entries = pending();
      const selected = entries.find(entry => entry.id === route[0]);
      const visible = selected ? [selected] : entries.filter(entry => project === 'Все проекты' || entry.project === project);
      if (selected) {
        filter.value = selected.project;
        rail.append(link('Все входящие', '#inbox'));
      }
      detail.append(el('h1', 'Входящие'));
      if (feedback) {
        const status = el('p', feedback, 'inline-status');
        status.setAttribute('role', 'status');
        detail.append(status);
      }
      groups.forEach(([id, title]) => {
        const items = visible.filter(entry => entry.group === id);
        if (!items.length) return;
        const section = el('section', '', 'inbox-queue');
        section.append(el('h2', title + ' · ' + items.length), ...items.map(entry => card(entry, redraw)));
        detail.append(section);
      });
      if (!visible.length) {
        detail.append(el('h2', 'Входящие разобраны'), link('К задачам проекта', '#tasks'));
        if (project !== 'Все проекты') detail.append(button('Показать все проекты', () => { project = 'Все проекты'; redraw(); }));
      }
      rail.append(link('Настроить приложение', '#inbox/setup', 'link'));
    }
    if (focusHeading) {
      const heading = detail.querySelector('h1');
      heading.tabIndex = -1;
      heading.focus({preventScroll: true});
    }
  };
})();
