> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.

# Agent Hub

Настольное приложение для задач с Claude Code, Codex, Qwen Code, Hermes, OpenCode и Pi. Работайте с одним агентом или поручите задачу нескольким командам параллельно. Telegram нужен только для управления с телефона.

## Установка

Текущий выпуск — [Agent Hub 1.7.0](https://github.com/aprazdnikov/agent-hub-rs/releases/tag/v1.7.0).

**macOS** — [Apple Silicon](https://github.com/aprazdnikov/agent-hub-rs/releases/download/v1.7.0/agent-hub-aarch64-apple-darwin.app.zip) · [Intel](https://github.com/aprazdnikov/agent-hub-rs/releases/download/v1.7.0/agent-hub-x86_64-apple-darwin.app.zip) · [инструкция](docs/guide/getting-started.md#install-macos).

**Windows 10/11 x64** — [установщик для текущего пользователя](https://github.com/aprazdnikov/agent-hub-rs/releases/download/v1.7.0/agent-hub-x86_64-pc-windows-msvc-setup.exe) · [инструкция](docs/guide/getting-started.md#install-windows).

**Ubuntu 22.04+ и Debian x64** — [пакет DEB](https://github.com/aprazdnikov/agent-hub-rs/releases/download/v1.7.0/agent-hub-x86_64-unknown-linux-gnu.deb) · [инструкция](docs/guide/getting-started.md#install-linux).

## Первая задача

1. Установите [один из поддерживаемых CLI](https://github.com/aprazdnikov/agent-hub-rs/blob/main/docs/guide/getting-started.md#требования) и проверьте, что агент отвечает в терминале.
2. В Agent Hub выберите **Настроить приложение → На компьютере**. Укажите папку проектов и агента, сохраните настройки.
3. Откройте **Задачи → Открыть папку… → +**. Введите «Объясни, как запустить проект, ничего не меняя» и нажмите **Начать задачу**.

Для совместной работы включите **Настройки → Команды → Офис агентов (альфа)** и [запустите черновик из офиса](https://github.com/aprazdnikov/agent-hub-rs/blob/main/docs/guide/office.md).

[Сайт и скриншоты](https://aprazdnikov.github.io/agent-hub-rs/) · [Руководство](https://github.com/aprazdnikov/agent-hub-rs/tree/main/docs) · [Другие сборки и контрольные суммы](https://github.com/aprazdnikov/agent-hub-rs/releases/latest) · [Сборка из исходников](https://github.com/aprazdnikov/agent-hub-rs/blob/main/docs/development.md)

### Third-party notices

Run `agent-hub --licenses` to print the same notices included in the installers
and archives. After dependency changes, run `python3 scripts/package-licenses.py`
and review `packaging/LICENSE`. The inventory includes all Cargo targets and
development dependencies. For crates that omit license files, review the
upstream terms at the revision in `.cargo_vcs_info.json` and record the
applicable text under that revision in `packaging/upstream-licenses.json`.
