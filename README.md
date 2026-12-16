# Agent Hub

Настольное приложение для задач с Claude Code, Codex, Qwen Code, Hermes, OpenCode и Pi. Работайте с одним агентом или поручите задачу нескольким командам параллельно. Telegram нужен только для управления с телефона.

## Установка

**macOS · Apple Silicon и Intel** — выполните в Терминале. [Скрипт](https://github.com/aprazdnikov/agent-hub-rs/blob/main/scripts/install-macos.sh) выберет сборку, проверит SHA-256 и установит приложение в `~/Applications`.

```bash
curl -fsSL https://raw.githubusercontent.com/aprazdnikov/agent-hub-rs/main/scripts/install-macos.sh | bash
open "$HOME/Applications/agent-hub.app"
```

**Windows 10/11 x64** — [скачайте установщик](https://github.com/aprazdnikov/agent-hub-rs/releases/latest/download/agent-hub-x86_64-pc-windows-msvc-setup.exe), запустите его и откройте Agent Hub из меню «Пуск».

**Ubuntu и Debian x64** — [скачайте пакет](https://github.com/aprazdnikov/agent-hub-rs/releases/latest/download/agent-hub-x86_64-unknown-linux-gnu.deb) и выполните в папке загрузки `sudo apt install ./agent-hub-x86_64-unknown-linux-gnu.deb`.

## Первая задача

1. Установите [один из поддерживаемых CLI](https://github.com/aprazdnikov/agent-hub-rs/blob/main/docs/guide/getting-started.md#требования) и проверьте, что агент отвечает в терминале.
2. В Agent Hub выберите **Настроить приложение → На компьютере**. Укажите папку проектов и агента, сохраните настройки.
3. Откройте **Задачи → Открыть папку… → +**. Введите «Объясни, как запустить проект, ничего не меняя» и нажмите **Начать задачу**.

Для совместной работы включите **Настройки → Команды → Офис агентов (альфа)** и [запустите черновик из офиса](https://github.com/aprazdnikov/agent-hub-rs/blob/main/docs/guide/office.md).

[Сайт и скриншоты](https://aprazdnikov.github.io/agent-hub-rs/) · [Руководство](https://github.com/aprazdnikov/agent-hub-rs/tree/main/docs) · [Другие сборки и контрольные суммы](https://github.com/aprazdnikov/agent-hub-rs/releases/latest) · [Сборка из исходников](https://github.com/aprazdnikov/agent-hub-rs/blob/main/docs/development.md)
