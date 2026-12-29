# H14. Чтение проверенного результата

| ОС | Локальный клиент и владелец | Клиент моста | Удалённый владелец |
|---|---|---|---|
| Linux x86_64 | ACP через адаптер Hub, Git по правам и allowed_actions | ferron-remote 1.9 | Linux, отдельное терминальное согласие |
| macOS Intel | ACP Claude Workspace, Shared, сводка и чтение сохранённого снимка при наличии инструментов | Совместимость протокола с Linux, SSH требует проверки клиента на ОС | Закрыт |
| macOS arm64 | ACP Claude Workspace, те же условия Shared | Требуется нативная проверка клиента | Закрыт |
| Windows x64 | ACP Claude Workspace, те же условия Shared | Требуется нативная проверка клиента | Закрыт |

На macOS и Windows проверять конкретный локальный профиль и PID владельца до запроса.
Для H14 нужны IPC 1.9, local.profile, tasks.read, tasks.write, access.session,
execution.workspace, execution.shared, git.prepare, git.context, review,
review.checkout и review.snapshot.read. G13 без последнего признака поддерживает
только сводку. Workspace остаётся на tasks.get. Отдельный запрос access.session
содержит ровно **tasks.read, tasks.write, git.prepare, review** в таком порядке.
Действующее право записи обязательно по правилам G13 и включает изменение карточек.
Проверить эти права перед подтверждением. Не запрашивать их автоматически.

После projects.resolve и events.subscribe получить results.get в том же соединении.
Проверить последнюю завершённую попытку, UUID запуска, физический корень,
ветку, базу, HEAD и состояние файлов. Пустой allowed_actions сводки не разрешает
изменений. Только для Shared доступны results.diff (run_delta и all_changes)
и results.checks по тем же project_id, task_id, run и snapshot_id.
Отчёт может быть пустым. Новых проверок проекта команда не запускает.
При review.snapshot.file доступны только версии old и new из attachments этой сводки.
Client::snapshot_file сверяет смещения, длину, SHA-256 и идентификатор версии.
Владелец проверяет снимок и содержимое целиком перед каждой порцией.
Вывод агента по имени файла, принятие и rework закрыты.
После переподключения повторить согласие, подписку и получение сводки.
После потери ответа на запись искать исходный UUID через operations.get.
При отказе или смене профиля закрыть просмотр. Не повторять запись.

## Нативная проверка

В одноразовой учётной записи без сети выполнить [H11.5](FERRON-H115-NATIVE.md)
с имитатором, локальным bare origin, Git и Python. Оставить один завершённый
результат Shared в свежем проекте. Заменить параметры команды абсолютными путями
и двумя разными новыми UUID. В каждом окне согласия сверить программу, проект
и четыре права. Команды запускаются из дерева SDK с доступными зависимостями.

```text
cargo run --offline --locked -p hub-client --example workspace_result -- HUB ROOT before-get auto UUID1
cargo run --offline --locked -p hub-client --example workspace_result -- HUB ROOT snapshot auto UUID2
```

Первая команда ожидает access_denied до сводки и завершает соединение.
Вторая проверяет квитанцию, сводку, оба сравнения и отчёт, затем ожидает
stale_result при подмене одной цифры snapshot_id. Повторить с отзывом,
изменённым файлом, заменой каталога и сменой ветки. Требуется отказ без выдачи
деталей. Не включать isolated или проверки Workflow для этих платформ.

## Linux

В изолированной ВМ без сети нужны Xvfb, xdotool, Git, Python, bwrap и каталог
TMPDIR с временем создания (STATX_BTIME). Проверить ненулевой вывод
`stat -c %W "$TMPDIR"`. В ramfs без birthtime нельзя удостоверить корень,
поэтому старый результат legacy без метки непригоден для проверки снимка.

```sh
CHECK95=1 REOPEN=1 python3 -IBu scripts/ferron-working.py "$HUB" isolated/tasks.start
CHECK95=1 python3 -IBu scripts/ferron-working.py "$HUB" shared/tasks.start
python3 -IBu scripts/ferron-remote.py "$HUB"
cargo test --frozen -p hub-app --test ferron -- --ignored --exact acp_round_trip_handoff_preserves_steps_template_revision_conflict
```

Isolated требует os_readonly и отключённую сеть. Проверяются EROFS для исходника
и общей конфигурации Git, один вызов, квитанция после перезапуска, запрет
доработки и сохранность исходника. Shared сохраняет собственную проверку rework.

Мост тестируется локально через stdio с двумя профилями и отдельным терминалом.
Это не проверяет SSH-клиенты других ОС. За сверку ключа хоста до запуска моста
отвечает клиент. Смена remote.profile запрещает восстановление старого доступа.
Обычный клиент и ACP не допускаются через этот канал.

## Локальный ACP на macOS Intel, arm64 и Windows x64

Требуются запущенный владелец, IPC 1.9, acp, acp.history, acp.workspace,
execution.workspace и context.effective. В одноразовой учётной записи
используйте имитатор Claude из H11.5 и новый Workspace без Git и Workflow.
У задачи не должно быть переносов, команд, isolated или попыток вне ACP.
Запросите через access.request ровно tasks.read, tasks.write, interactions,
acp. Сохраняйте это соединение до конца работы. Отзыв или отключение
клиента прекращает доступ. Для остановки уже начатой работы используйте
session/cancel до отключения или остановку в Desktop.

1. Запустите тот же файл с --acp. Сверьте PID дочернего процесса с
   initialize._meta.hub.pid и workspace=true. Передайте в session/new или
   session/load в _meta.hub числовой owner_pid и полную строку profile
   из проверенного локального соединения вместе с binding_id и task_id.
   Сверьте ответ. Чужой PID, профиль или sessionId должны дать отказ.
2. Передайте точный текст карточки и свежий operation_id. Сверьте input_sha256,
   prompt_sha256, весь prompt с правилами и execution. Отмените план и пришлите
   запоздалое allow_once. Имитатор не должен запускаться. Запросите новый план,
   подтвердите один раз, сверьте ответ. При потере ответа проверьте operations.get
   с прежним UUID. Для следующего хода нужен новый план.
3. Повторите с отзывом, заменой CLI или рабочего каталога после preview.
   Требуется блокировка замены или отказ до запуска. Для длительного хода
   проверьте session/cancel и сохранность соседней задачи. После смены
   профиля или владельца получите новое согласие.
4. На Linux локальные проверки без сети выполняются через cargo test -p hub-app
   с фильтрами native_chat_requires, adapter_requires и foreign_session.
   Сценарий scripts/ferron-working.py HUB workspace/g06 с Xvfb проверяет
   имитатор Qwen, подтверждение, отмену и историю. Он не подтверждает
   работоспособность механизмов macOS и Windows.

Удалённый владелец требует отдельного доверенного терминала из desktop/remote.rs
и проверки пользователя, образа и физического профиля на всём сроке подключения.
Эти гарантии реализованы для Linux. Перед вводом данных обязательно проверить
ключ узла в SSH-клиенте. На мосту ACP закрыт.
