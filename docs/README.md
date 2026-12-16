# Руководство Agent Hub

Начните с [установки и первой задачи](guide/getting-started.md). Для работы на компьютере достаточно одного настроенного агента.

| Хочу | Где смотреть |
|---|---|
| Установить или обновить приложение | [macOS](guide/getting-started.md#install-macos) · [Windows](guide/getting-started.md#install-windows) · [Linux](guide/getting-started.md#install-linux) · [Обновление](guide/getting-started.md#update) |
| Выбрать агента, модель или усилие | [Настройки CLI и лимиты](guide/agents.md) · [Параметры задачи](guide/tasks.md#task-chat) |
| Запустить и проверить задачу | [Чат](guide/tasks.md#task-chat) · [Результат и доработка](guide/tasks.md#результат-и-продолжение) · [Очередь и worktree](guide/tasks.md#queue) |
| Поручить задачу нескольким командам | [Офис, передача и параллельные шаги](guide/office.md) |
| Настроить проект | [Проекты и команды](guide/projects.md) · [Правила Git](guide/tasks.md#правила-проекта) · [Проверка и ревью](guide/tasks.md#automation) |
| Получать ревью GitLab | [Боты и плагины](guide/automation.md) · [Входящие webhook](guide/automation-hooks.md) |
| Работать с телефона | [Подключить Telegram](guide/telegram.md#подключение-бота) · [Команды](guide/telegram.md#команды) · [Mini App](guide/telegram-mini-app.md) |
| Ответить агенту или передать контекст | [Разрешения и файлы](guide/messages.md) · [Сессии](guide/sessions.md) · [Общая память](guide/memory.md) |
| Изменить способ запуска | [Окно, трей и автозапуск](guide/settings.md) · [Консоль](guide/console.md) |
| Проверить доступ и данные | [Права и ограничения](guide/security.md) · [Пути к файлам](guide/settings.md#настройки-и-файлы) |

## Для разработчиков и агентов

Откройте [сборку и проверки](development.md) и раздел руководства по вашей задаче. Для изменения поведения сверяйтесь с кодом и тестами нужного пакета в [crates](../crates/).

- [Создание плагина](guide/plugin-author-quickstart.md) · [Протокол](guide/plugin-protocol.md) · [Пример](examples/review-inbox/)
- [Выпуски](releases/README.md) · [План фонового исполнения](plans/2026-12-04-background-execution.md) · [Архив решений](archive/README.md)

Описывайте каждую функцию в одном разделе руководства. Из других страниц давайте ссылку. Старые планы в архиве нужны только при разборе истории решения.
