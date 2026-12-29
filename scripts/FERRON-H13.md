# H13. Локальный запуск из IDE и Workflow

Область проверки — одна задача, локальный рабочий владелец, IPC 1.9.
Таблица описывает возможность допуска. Статус установленного CLI и разрешение
на конкретное действие нужно проверять отдельно. W означает Workspace,
S — подготовленную общую копию Git, I — подготовленную isolated.
В W и S возможна запись в исходник. Сеть там не запрещена.
В I модель должна работать автономно. API провайдера и локальные сокеты
из песочницы недоступны. Поддержка запуска процесса не гарантирует ответ модели.

| ОС | Исполнитель | Допуск и настройки | Workflow | Доказательство H13 |
|---|---|---|---|---|
| Linux x86_64 | Claude Code | W/S/I, модель, permission mode, усилие | одна команда | нативный имитатор в I, argv и потомок |
| Linux x86_64 | Codex | W/S/I, модель, sandbox, approval, усилие | одна команда | нативный имитатор в I, argv и потомок |
| Linux x86_64 | Qwen Code | W/S/I, модель, approval, усилие | одна команда | нативный имитатор в I, argv и потомок |
| Linux x86_64 | Hermes | W/S/I, модель, approval, усилие | одна команда | нативный имитатор в I, argv и потомок |
| Linux x86_64 | OpenCode | W/S/I, модель, режим, усилие | одна команда | нативный имитатор в I, argv и потомок |
| Linux x86_64 | Pi | W/S/I, модель, thinking и отдельный PiApproval | одна команда | нативный имитатор в I, argv и потомок |
| macOS Intel/Apple Silicon | Claude Code | W/S, модель, permission mode, усилие | нет, A | код, без нативного запуска |
| macOS Intel/Apple Silicon | Codex | карточка, B | нет, A | код |
| macOS Intel/Apple Silicon | Qwen Code | карточка, B | нет, A | код |
| macOS Intel/Apple Silicon | Hermes | карточка, B | нет, A | код |
| macOS Intel/Apple Silicon | OpenCode | карточка, B | нет, A | код |
| macOS Intel/Apple Silicon | Pi | карточка, B | нет, A | код |
| Windows x64 | Claude Code | W/S, exe, модель, permission mode, усилие | нет, A | код, без нативного запуска |
| Windows x64 | Codex | карточка, B | нет, A | код |
| Windows x64 | Qwen Code | карточка, B | нет, A | код |
| Windows x64 | Hermes | карточка, B | нет, A | код |
| Windows x64 | OpenCode | карточка, B | нет, A | код |
| Windows x64 | Pi | карточка, B | нет, A | код |

A. Вне Linux владелец отклоняет весь запуск при настроенном Workflow.
Для shell нет подтверждённой защиты. Для I нет защиты исходника на всё
дерево процессов. S требует доступных Git и инструментов снимка.
B. Вне Linux проверенный путь запуска из IDE ограничен Claude.
Для остальных не подтверждена безопасная привязка цели и CLI на всём пути.
Параметры карточки не дают права на запуск. На Windows cmd не заменяет exe.
Второе мнение имеет отдельный допуск и не расширяет таблицу.

Для Claude доступны default, acceptEdits, plan, bypassPermissions.
У Codex режим песочницы и запрос согласия образуют пару. У Qwen различаются
plan, default, auto-edit, auto и yolo. У Hermes различайте default, accept_edits,
dont_ask и yolo даже при совпадении режима ACP. У OpenCode режим default,
build или plan, согласие provider. У Pi thinking от off до max и независимое
default/yolo. Проверяйте поддержку значения адаптером. Итоговый выбор учитывает
настройки проекта и карточки. См. hub-protocol/src/effective.rs и
hub-app/src/supervisor/writes/selection.rs в crates.

## Проверки до запуска

* Для старта и постановки в очередь сверяйте выбранное действие, права,
  context.confirm, context.snapshot, context.effective, точную цель, CLI,
  модель, режим, согласие, усилие и команду. При I дополнительно требуются
  context.isolated.source_readonly, source_protection=os_readonly,
  network=false и source_writable=false. При отсутствии признаков у старой
  пары остановитесь. Автоматического перехода в S или W нет.
* Билет в service/headless/context.rs повторно проверяет выбор исполнителя,
  ревизии, правила с Workflow, отпечатки входов и привязку каталога.
  Проверка очереди учитывает выбранную копию до claim и режим после него.
  Изменённый план требует нового просмотра. Отказ до допуска не расходует
  попытку. Потеря защиты после начала попытки может завершить её ошибкой.
* В supervisor/writes/followup.rs повтор через tasks.retry и продолжение
  queue.resume требуют нового билета и актуальной попытки. Путь ограничен W
  без Git. Снимок followup.v1 сохраняет совместимость, полная политика
  привязана к билету владельца через Selection и правила.
* Workflow запускает подтверждённую строку через /bin/sh -c. В IPC нет
  автоматического ремонта или рецензента. Для I перед каждым exec, включая
  Workflow, сверяются имя и удерживаемый каталог, режимы монтирования и дерево
  файлов. Временный каталог 0700 создаётся в частном /dev/shm внутри нового
  /dev bwrap. TMPDIR, TEMP и TMP наследуются потомками. Следующая команда
  получает другой каталог. Жёстко заданный /tmp не перенаправляется.
  Выход или отмена уничтожают временный том. Файлы для следующего шага
  нужно сохранять в копии. Команды агентов и несколько копий сюда не входят.

## Повтор без провайдеров

Используйте временный HOME и заполненный кэш Cargo. Нужны Linux x86_64,
Python 3, Git, setpriv, bwrap с bind-fd, user namespaces и seccomp.
В строгом режиме ошибка пробного запуска проваливает положительный тест.

```bash
python3 -IB scripts/test-isolated-linux.py
H13_REQUIRE_ISOLATION=1 cargo test --locked --offline -j3 -p hub-telegram --lib isolated_adapter
H13_REQUIRE_ISOLATION=1 cargo test --locked --offline -j3 -p hub-app --lib isolated_workflow
H13_REQUIRE_ISOLATION=1 cargo test --locked --offline -j2 -p hub-qwen --lib -- isolated_ process_gets_its_mode_model_and_key
cargo test --locked --offline -j2 -p hub-protocol --test g096 --test h116
cargo test --locked --offline -j2 -p hub-claude -p hub-codex -p hub-hermes -p hub-opencode -p hub-pi --lib -- cli_args new_session_starts_a_thread_with_hub_tools advertised_mode a_fresh_session_names_the_model mode_is model_is approval_mode approval_wait_is_bounded closed_gate_cannot coalesced_updates
```

QwenProcess запускает локальный сценарий и сверяет argv с
`--acp --approval-mode auto-edit -m lab-model`. Проверяется запуск процесса,
без полного диалога ACP. Тест использует тот же owned_shell, что actions::run.
После успешной проверки добавляется жёсткая ссылка перед повтором shell.
Отдельно проверяется отказ при смене каталога. Python проверяет Git, прямую
запись, ссылку, потомка, запрет сокета, отмену и отсутствие изменений статуса
Git из-за временных файлов. Тест g096 меняет команду, CLI, агента, модель,
режим и цель у повтора и продолжения очереди.
Шесть тестов HubAgents::execute подставляют исполняемый файл во временном
каталоге. Имитатор пишет argv в копию и запускает потомка. Тест сверяет
характерный аргумент каждого адаптера, наследование TMPDIR и отказ записи
за пределами копии. Имитатор намеренно завершает работу с кодом 23 до
обмена с моделью. Полный протокол ответа и UI IDE эти тесты не проверяют.

Тест actions::run проверяет команду Workflow, остановку после появления
маркера потомка и отказ следующего запуска после добавления жёсткой ссылки.
Для проверки отказа при недоступности user namespaces повторите тесты
без H13_REQUIRE_ISOLATION в окружении с запретом вложенного bwrap.
