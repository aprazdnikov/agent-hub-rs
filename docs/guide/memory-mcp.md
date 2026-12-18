# MCP для памяти проекта

[Общая память проекта](memory.md) · [Руководство](../README.md)

## Память только для чтения

Для просмотра в Ferron после отдельного согласия на проект используйте

```bash
/absolute/path/agent-hub --memory-mcp --read-only --project-dir /absolute/path/project --actor ferron
```

В этом режиме доступны только `memory_search` и `memory_get`. Прямой вызов `memory_write` отклоняется. Пустое хранилище не создаётся. Действуют [явные привязки каталогов](memory.md#перенос-проекта-и-память-worktree). При запуске задачи Hub сам выбирает память исходного проекта. Самостоятельный MCP не выводит эту связь из пути worktree. Без `--read-only` по-прежнему разрешена запись.

## Инструменты

| Инструмент | Аргументы и результат |
|---|---|
| `memory_search` | `query` (пустая строка — последние записи), `limit` 1–20, `status` active/stale/archived/all (по умолчанию active); краткие результаты по последним ревизиям |
| `memory_get` | `key`, необязательный `revision`; полный текст, источники, `status`, доступные `revisions` и `history_pruned` |
| `memory_write` | `key`, `expected_revision`, `kind`, `title`, `body`, `sources`; новая ревизия |

Результат поиска имеет форму `{"hits": [...]}`; чтение и запись возвращают объект
записи. JSON доступен и в текстовом блоке MCP, и в `structuredContent`.

Для создания укажите `expected_revision: 0`. Для обновления сначала прочитайте запись
и передайте её текущую ревизию. При конфликте прочитайте новую версию и согласуйте
содержание; слепо повторять старую запись нельзя. Повтор идентичного уже выполненного
запроса не создаёт дополнительную ревизию. При занятой блокировке повторите позже.
История доступна через `memory_get` с конкретным номером ревизии.

Пример аргументов `memory_write`:

```json
{
  "key": "memory-pilot",
  "expected_revision": 0,
  "kind": "progress",
  "title": "Проверка передачи контекста",
  "body": "Codex сохранил исходные ограничения. Следующий шаг: Qwen читает запись и перечисляет продолжение работы.",
  "sources": ["user: согласование пилота в текущем диалоге"]
}
```

Лимиты на проект: 500 ключей, 32 ревизии на ключ, файл до 8 МиБ. Текст записи —
до 16384 байт UTF-8, заголовок — 256 байт, 1–8 источников до 2048 байт каждый.
Ключ — 1–64 ASCII-буквы, цифры, `_` или `-`. Поиск — до 512 байт, excerpt — до
400 символов. По умолчанию превышение лимита возвращает ошибку без удаления.
Ручное управление и явно включаемая автоматическая очистка описаны ниже.

## Подключение вне Telegram

Используйте **новую собранную версию** `agent-hub` и абсолютный путь проекта:

```bash
/absolute/path/agent-hub --memory-mcp --project-dir /absolute/path/project --actor codex
```

Это stdio MCP: программа ждёт JSON-RPC в stdin и отвечает в stdout. Окно, Telegram
и авторизация моделей для такого запуска не нужны. `--store-dir /absolute/path/store`
меняет каталог хранения; для обмена данными у клиентов должны совпадать оба каталога.

Команды регистрации ниже изменяют настройки соответствующего CLI; приложение
само их не выполняет. Имя внешнего сервера можно выбрать отдельно для каждого проекта.
Проверьте область конфигурации своего клиента, чтобы не обращаться из другого проекта
к явно закреплённой здесь памяти.

```bash
claude mcp add --transport stdio --scope project project-memory -- /absolute/path/agent-hub --memory-mcp --project-dir /absolute/path/project --actor claude

codex mcp add project-memory -- /absolute/path/agent-hub --memory-mcp --project-dir /absolute/path/project --actor codex

qwen mcp add --scope project --transport stdio project-memory /absolute/path/agent-hub --memory-mcp --project-dir /absolute/path/project --actor qwen

hermes mcp add project-memory --command /absolute/path/agent-hub --args --memory-mcp --project-dir /absolute/path/project --actor hermes
```

Синтаксис сверён с `--help` установленных CLI 2026-11-15. Hermes может выполнить
проверку сервера при добавлении. Встроенное подключение хаба использует зарезервированное
имя `agent-hub-memory`; для ручной настройки выше выбрано другое имя.
Команды с `--scope project` выполняйте из каталога нужного проекта.

Для OpenCode добавьте сервер в существующий `opencode.json` проекта, сохранив другие
настройки и серверы. Формат `mcp.servers` проверен загрузчиком OpenCode 1.19.5
без модельного запроса и соответствует [документации OpenCode](https://opencode.ai/docs/mcp-servers/#config):

```json
{
  "mcp": {
    "servers": {
      "project-memory": {
        "type": "local",
        "command": [
          "/absolute/path/agent-hub",
          "--memory-mcp",
          "--project-dir", "/absolute/path/project",
          "--actor", "opencode"
        ]
      }
    }
  }
}
```
