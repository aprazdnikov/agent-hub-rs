# G05 · Linux x86_64, IPC 1.6

Нужны Git, Python 3, X11 и библиотеки Desktop. Из каталога поставки
проверьте файлы и создайте отдельный профиль. Не запускайте бинарник без обёртки.

```bash
sha256sum -c DELIVERY.SHA256SUMS
python3 scripts/ferron-contract.py --validate
H=$(mktemp -d /tmp/g05.XXXXXXXX)/hub
scripts/ferron-review-stand.sh "$H"
A="$H/A/магазин"
W="$A/.agent-hub-worktrees/2"
(cd "$A" && python3 -I -B test.py)  # ожидается expected 42, got 41
scripts/ferron-review.sh "$H" start
scripts/ferron-review.sh "$H" desktop &
echo "$H/data/agent-hub/run/ferron.sock"
```

1. Выберите доверенный корень A/магазин. B/магазин с файлом marker служит контролем изоляции.
   Вызовите hello_review, запросите явно tasks.read, tasks.write, messages,
   interactions, git.prepare, review в указанном порядке, разрешите в Desktop.
   После events.subscribe выберите задачу 2 Isolated. Используйте её revision и rules_revision из
   projects.rules. Через git.preview выберите review/task-2, подтвердите git.prepare и дождитесь Ready.
   Все записи имеют разные UUID.
2. Запустите локальный тест из A. В sample.txt добавьте несохранённый текст.
   Передайте вывод ошибки и буфер отдельными sources в tasks.preview для
   tasks.start с base=prepared и mode=isolated. Проверьте actual_root W,
   подтвердите и закройте IDE при запросе разрешения. В Desktop оставьте окно доступа открытым.
   В другом терминале того же профиля выполните команду ниже, подтвердите отдельное право
   на ответы в Desktop в течение 30 секунд. При необходимости прокрутите список вниз.

```bash
scripts/ferron-review.sh "$H" allow 1
(cd "$W" && python3 -I -B test.py)
(cd "$A" && python3 -I -B test.py)  # ещё падает
git -C "$A" worktree list
```

3. Дождитесь завершения. Для холодного чтения закройте Desktop, выполните stop,
   start и desktop как выше, заново авторизуйте IDE и подпишитесь.
   Для проверки отдельно можно вызвать `scripts/ferron-review.sh "$H" read 1`.
   Получите results.get для task_id "2", run 1. Укажите его snapshot_id в
   results.diff, results.checks и results.file. Стенд перед первым замером создаёт
   независимые исходные правки в W (note.txt и label.txt). В run_delta две правки,
   в all_changes три. Для review.preview передайте два замечания из run_delta.

```json
[{"path":"price.txt","side":"new","line":1,"fragment":"42","text":"Pad price"},
 {"path":"label.txt","side":"old","line":1,"fragment":"subtotal","text":"Capitalize"}]
```

4. Покажите prompt и отдельно подтвердите tasks.rework с теми же comments,
   новым operation_id и preview_id на том же соединении. При обрыве сверяйте
   operations.get по UUID после новой привязки и подписки. При неизвестном исходе остановитесь.
   Выполните `scripts/ferron-review.sh "$H" allow 2` и одобрите доступ.
   Проверьте run 2, rework_of 1, строки 042 и Total, заново прочитайте run 1.
   После отдельного согласия tasks.accept меняет статус. Перенос блока price.txt
   в тестовую ветку делается отдельно средствами IDE. Hub не применяет patch.
   Закройте Desktop и выполните `scripts/ferron-review.sh "$H" stop`.

Автоматический прогон создаёт ещё один временный профиль, удаляет только его
тестовую копию и проверяет отказ второго блока на отдельном клоне. Требуются Xvfb и xdotool.

```bash
python3 -I -u scripts/ferron-review-tests.py "$PWD/agent-hub-review" "$PWD/review"
```

Исполнитель фиксированный и локальный. Он получает prompt через stdin, не исполняет
команды из него, исправляет два файла и запускает проверку встроенной копией test.py.
Снимки и хеш входа хранятся в $H/review под физическим ключом проекта и UUID.
Пределы стенда — 128 файлов, до 256 КиБ каждый, суммарно до 512 КиБ.
Не используйте профиль для реальных проектов. Откат — остановить сервис,
сохранить профиль целиком и вернуться к прежней сборке и её отдельному
профилю. Формат книги сохранён. Старый владелец не выдаёт снимки 1.6.

Дополнительно проверьте вложение check-*.txt с kind=output, 9 байт
«price OK» с конечным LF. Чтение по ID частями по 4 байта даёт 4, 4 и 1 байт.
Это копия из Run.files, отсутствующая в diff. Сохраните ID и проверьте после
перезапуска. При отказе второго клиента проверка и файл не создаются.
Стенд сохраняет посторонние правки note.txt и label.txt. Для полного
сценария используйте свежий профиль. Для восстановления доработки используйте
Client::recover_rework и актуальный project_id. После stale_result получите
новый просмотр. Формат и ограничения описаны в protocol/ferron/v1/README.md.

Сохраняйте профиль целиком, включая task-files/.review-sha256. Формат
книги прежний. Владелец 295bece может открыть её копию для отката,
но не проверяет целостность вложений. Не используйте его для доверенного
чтения. Для output_unavailable (пустой sha256) отключите загрузку,
для unavailable при чтении output отбросьте незавершённую загрузку.
