# Linux · Agent Hub IPC 1.6 · обычная сборка

Сначала запустите владельца из нового обычного профиля. Нужны Linux с X11,
Git, /usr/bin/python3 и доступный в PATH CLI. Команды для Bash из поставки

    sha256sum --quiet -c DELIVERY.SHA256SUMS
    sha256sum --quiet -c CLIENT.SHA256SUMS
    HUB=$PWD/agent-hub
    P=$(mktemp -d)
    unset AGENT_HUB_ISOLATED_PROFILE AGENT_HUB_FIXTURE AGENT_HUB_G03
    export HOME=$P XDG_DATA_HOME=$P/data XDG_CONFIG_HOME=$P/config XDG_CACHE_HOME=$P/cache
    "$HUB" --start-service
    "$HUB" &

При уже настроенном Codex координатор может передать **только процессу
владельца** CODEX_HOME с абсолютным путём к настроенному каталогу, например
`CODEX_HOME="$CONFIGURED_CODEX_DIR" "$HUB" --start-service` вместо первой
команды запуска. Не копируйте ключи в профиль или IDE. CLI может записывать
историю в свой каталог. Не используйте личный профиль для испытаний.

Desktop запускает тот же сервис, если владелец ещё не запущен. Закрытие окна
оставляет владельца в фоне. Пустая конфигурация не запускает Telegram. Подтверждённый
контекст исполняется без добавления памяти. Остановка свободного владельца
через `"$HUB" --stop-idle-service`. Профиль выбирается окружением процесса.

Пользователь задаёт правила через локальный административный канал. Пример
для абсолютного пути A к корню доверенного тестового репозитория с
локальным origin и доступным refs/remotes/origin/main

    "$HUB" --project-rules "$A" '{"revision":0,"enabled":false,"text":"","git":{"remote":"origin","base":"main"},"workflow":{"command":"python3 -I -B test.py"}}'

Укажите действующую revision. Команда проверки выполняется на хосте один
раз после успешного CLI. Автоматический вызов рецензента или повторного
исправления не разрешён. Для сценария без Git опустите git и git_mode.
Не запускайте эту команду от имени рабочего пространства автоматически.

Сокет `$XDG_DATA_HOME/agent-hub/run/ferron.sock`, тот же UID, проверяйте
SO_PEERCRED и /proc/PID/exe. Запросить доступ к A через access.request,
явно одобрить в Desktop, access.status, events.subscribe, projects.resolve.
После рестарта новая привязка. Права tasks.read, tasks.write, git.prepare,
review, при необходимости interactions. agents.list указывает найденные
исполняемые файлы. unknown не подтверждает авторизацию. См.
protocol/ferron/agents-select.md и protocol/ferron/v1/README.md. Для Git
нужны три согласия и три UUID для создания, подготовки и запуска или очереди.
До отправки сверить CLI в context.access.cli, модель, правила и путь.
Команда проверки и исполнитель должны быть доверенными.

Снимок ограничен 128 изменёнными путями и 512 КиБ содержимого каждой
стороны, 256 КиБ на файл. При недоступном снимке не дополнять его из
текущих файлов. Для отката остановить сервис и сохранить весь профиль
с task-files, включая скрытые файлы, и Git отдельно. Прежняя версия
читает книгу, но обычный владелец прежней версии не обслуживает этот IPC.

Автономная проверка с Xvfb и xdotool подменяет qwen локальным процессом
ACP в частном PATH. Сетевых AI-запросов нет.

    python3 -I -u scripts/ferron-working.py "$HUB" isolated/tasks.start shared/tasks.start isolated/queue.enqueue shared/queue.enqueue

## Сверка SDK и владельца

Используйте клиент и владельца одной поставки. Согласуйте 1.6 и agents.select,
получите tasks.read и tasks.write и подпишитесь на проект. В agents.list
доступный агент сообщает cli. В tasks.get верхние поля backend и git_mode
описывают карточку. Для обычной задачи git_mode равен workspace, при создании
передайте None. Для Git доступны shared и isolated. Нужен отдельный git.prepare.
При options.model=null применяется модель профиля проекта, затем глобальная.
Показывайте model из ответа. При отсутствии модели её выбирает провайдер.
Для запуска без фрагментов передайте sources=[] с непустым поручением.

Для configured в позиции 9 массива hub.snapshot.v1 используется model ответа.
В конце после возможных branch и sha добавлен объект с полями access,
verification, rules и options из context, а также policy, model и provider
из плана. Ключи объектов сортируются рекурсивно. Применяется компактный
JSON UTF-8. Используйте confirm из SDK. Для offline расчёт сохранён.

В review.preview поле execution содержит agent, cli, model, policy,
approval, network, checks. Без него исключите подтверждение при agents.select.
При results.get сверяйте сохранённый root_identity с текущими метаданными
каталога. device, inode и birth_ns передаются десятичными строками, время
создания в наносекундах от UNIX_EPOCH. Если метаданные неизвестны или
отличаются, используйте только сохранённые результаты. Сверяйте также
проект, регистрацию worktree, путь, ветку и SHA.

В рабочем профиле обычный tasks.preview без параметров контекста не даёт
разрешения на запуск. Для задачи без фрагментов передайте sources=[],
agent, options и confirm_method через SDK. При settings_invalid исправьте
настройки до нового просмотра.

В run_delta и all_changes заголовки new file mode и deleted file mode
содержат 100644 или 100755, в том числе для пустого файла. При смене режима
используются old mode и new mode. Проверяйте исходный режим до переноса.
Если перенести режим нельзя, отклоните операцию до любой записи.

Для автономных проверок из каталога пакета на Linux с Xvfb и xdotool
выполните следующие команды. В последней пробе барьер приостанавливает
процесс снимка одноразового сервиса и заменяет локальный имитатор CLI.

```bash
export SDK_REPLAY="$PWD/working"
python3 -I scripts/ferron-working.py "$PWD/agent-hub" workspace/tasks.start workspace/queue.enqueue
DESKTOP_FIRST=1 ASK=1 python3 -I scripts/ferron-working.py "$PWD/agent-hub" isolated/queue.enqueue
CHANGE_CLI=1 python3 -I scripts/ferron-working.py "$PWD/agent-hub" isolated/tasks.start
```

### Повторное открытие и остановка

На Linux в обычной сборке закрытие окна оставляет владельца работающим.
Откройте тот же бинарник для управления автоматизациями, плагинами и
входящими. Явный выход и перезапуск требуют свободного сервиса. Сначала
отключите ботов и завершите активные задания. При отказе окно остаётся
доступным. Через публичный ferron.sock команды автоматизаций не передаются.

Для повторного доступа до первого запуска Git-задачи см. пример в конце
protocol/ferron/agents-select.md. Воспроизведение на временном профиле

```bash
REOPEN=1 SDK_REPLAY=$PWD/working python3 -I scripts/ferron-working.py "$PWD/agent-hub" isolated/tasks.start shared/queue.enqueue
```
