# Agent Hub

Agent Hub помогает вести несколько проектов с Claude Code, Codex, Qwen Code, Hermes, OpenCode и Pi. Откройте две независимые задачи, назначьте каждой своего агента и переключайтесь между их чатами. В Telegram команда `/task` показывает активные задачи всех проектов в одном сообщении.

**[Скачать для Windows, macOS и Linux](https://github.com/aprazdnikov/agent-hub-rs/releases/latest)** · [Что нового в 1.3.2](https://github.com/aprazdnikov/agent-hub-rs/releases/tag/v1.3.2) · [Полное руководство](https://github.com/aprazdnikov/agent-hub-rs/blob/v1.3.2/docs/README.md) · [Сайт](https://aprazdnikov.github.io/agent-hub-rs/)

![В списке «В работе» видны задачи Atlas и Витрины. В чате формы заказа открыт выбор агента следующего шага](site/screenshots/active-projects.png)

## Первая задача на компьютере

1. Установите приложение и войдите в CLI хотя бы одного агента. Подойдут Windows x64, macOS на Apple Silicon или Intel и Linux x64. [Инструкция по установке и требования](https://github.com/aprazdnikov/agent-hub-rs/blob/v1.3.2/docs/guide/getting-started.md)
2. В хабе нажмите «Открыть папку…», выберите проект и нажмите «Новая задача». Выберите «Локально» и агента. Для первого запуска подойдёт поручение «Прочитай README и объясни, как запустить проект». Нажмите «Начать задачу».
3. Ответьте агенту во «Входящих». Когда появится результат, нажмите «Проверить», посмотрите ответ, файлы и изменения. Дальше можно принять результат или отправить замечание в чат. [Подробнее о задачах](https://github.com/aprazdnikov/agent-hub-rs/blob/v1.3.2/docs/guide/tasks.md)

Чтобы говорить с агентом в терминале — на сервере, по SSH или на Raspberry Pi — запустите `agent-hub --cli`. [Консольный режим](docs/guide/console.md)

## Несколько проектов и работа с телефона

- **На компьютере.** Хаб может выполнять две задачи одновременно в независимых проектах или отдельных Git worktree. В списке «В работе» нажмите на задачу, чтобы открыть её чат или результат. Ctrl+Tab вернёт к предыдущей задаче.
- **Смена агента.** Нажмите имя исполнителя в шапке чата. Если попытка уже идёт, выбранный агент получит следующий шаг. История останется в задаче.
- **В Telegram.** Подключите бота к группе с темами и оставьте хаб запущенным. Откройте `/task`, выберите задачу и при первом подключении создайте или укажите её тему. Там можно ответить агенту, проверить результат или отправить следующий шаг. Связь с темой сохраняется после перезапуска. [Настройка бота](docs/guide/getting-started.md#telegram) · [Панель задач](docs/guide/telegram.md#задачи-всех-проектов)

## Работа в чате

- Приложите файл скрепкой или перетащите его в сообщение. Скриншот из буфера можно вставить через Ctrl+V или ⌘V. Черновик следующего сообщения сохранится после перезапуска.
- Пока агент занят, откройте «Этапы работы» или добавьте следующее поручение кнопкой «В очередь». Ожидающие сообщения можно редактировать и менять местами. Когда агент завершит задачу или запросит решение, появится системное уведомление.
- Ответы поддерживают Markdown, таблицы и подсветку кода, включая Java. Ctrl+F или ⌘F ищет по переписке. Чтобы ответить на конкретный фрагмент, выделите текст и нажмите «Цитировать выделенное».

<details>
<summary>Посмотреть этапы работы и очередь сообщений</summary>

![В чате формы заказа работает Qwen Code, на следующий шаг назначен Claude Code, а в очереди два поручения](site/screenshots/chat-queue.png)

</details>

## Что ещё умеет хаб

| Что вы хотите сделать | Где посмотреть |
|---|---|
| После изменений запустить тесты и передать результат агенту-ревьюеру | [Правила проекта и автоматические проверки](https://github.com/aprazdnikov/agent-hub-rs/blob/v1.3.2/docs/guide/tasks.md#automation) |
| Поставить задачи в очередь или параллельно работать в отдельных Git worktree | [Очередь и рабочие копии](https://github.com/aprazdnikov/agent-hub-rs/blob/v1.3.2/docs/guide/tasks.md#queue) |
| Передать решения и контекст между агентами, включить память для задачи или темы | [Память проекта](https://github.com/aprazdnikov/agent-hub-rs/blob/v1.3.2/docs/guide/memory.md) |
| Отправлять файлы и голосовые, восстановить сессию или посмотреть журнал | [Каталог руководств](https://github.com/aprazdnikov/agent-hub-rs/blob/v1.3.2/docs/README.md) |
| Говорить с агентом в терминале без окна — сервер, SSH, Raspberry Pi | [Консольный режим](docs/guide/console.md) |

Агенты работают с правами вашей учётной записи. Доступные файлы и действия зависят от настроек CLI и проекта. [Права доступа и хранение данных](https://github.com/aprazdnikov/agent-hub-rs/blob/v1.3.2/docs/guide/security.md)

[Сборка из исходников и разработка](https://github.com/aprazdnikov/agent-hub-rs/blob/v1.3.2/docs/development.md) · [Лицензия MIT](https://github.com/aprazdnikov/agent-hub-rs/blob/v1.3.2/LICENSE)

[![Architecture diagram](https://gitdiagram.com/diagram-badge.svg)](https://gitdiagram.com/aprazdnikov/agent-hub-rs?utm_source=readme&utm_medium=badge)
[![XERJ Corpus Hub contributor](https://hub.xerj.org/contributors/aprazdnikov/badge.svg)](https://hub.xerj.org/contributors/aprazdnikov)
