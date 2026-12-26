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

В этом порядке Desktop открывает панель разрешений уже работающего сервиса.
Закрытие панели оставляет владельца в фоне. При самостоятельном запуске
Desktop до сервиса остаётся штатное приложение, для этого сценария сначала
завершите его. Пустая конфигурация не запускает Telegram. Подтверждённый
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
