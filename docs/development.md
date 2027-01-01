# Разработка

Для сборки кандидата 1.7.1 в режиме release заранее задайте переменную окружения `AGENT_HUB_RELEASE_PUBLIC_KEY` с доверенным открытым ключом издателя Ed25519 (64 строчных шестнадцатеричных символа, не все нули). Без ключа используйте отладочную сборку. В CI перед упаковкой проверяется совпадение вывода `--release-public-key` с этой переменной на каждой платформе. Не запускайте непроверенные загрузки для получения ключа.


[Документация](README.md) · [О проекте](../README.md)

Сборка, проверки, устройство workspace и подготовка релизов.

Для всех новых экранов и макетов используем Kylig. Для компонентов настольного интерфейса используем `kylig-ui`, для типографики и геометрии — `kylig-style`, для пиктограмм — `kylig-icons`. Цвета обоих вариантов оформления задаёт классическая палитра Agent Hub. HTML-макеты и Telegram Mini App используют те же светлую и тёмную палитры и пиктограммы Phosphor. У интерактивного значка должно быть доступное название действия. [Галерея Kylig](https://tulios.github.io/kylig/) · [Требования к дизайну](specs/2026-12-01-visual-design.md)

Таблицы `kylig-theme.css` и `kylig-icons.css` находятся в `crates/hub-telegram/src/mini_assets/`. При изменении скопируйте их в `site/assets/`, чтобы сайт и мобильная панель использовали одну версию палитры, шрифтов и значков. Сайт можно просмотреть локально, открыв `site/index.html`.

Команда `cargo run -p hub-app --bin agent-hub` открывает рабочее приложение. Внешний вид выбирается в настройках оформления. [Как переключить дизайн](guide/settings.md#дизайн-приложения) · [Интерактивный макет с демонстрационными данными](prototypes/kylig/README.md)

## Сборка и проверки

Команды выполняются из корня репозитория. Toolchain Rust 1.98 и компоненты
`rustfmt`/`clippy` заданы в [`rust-toolchain.toml`](../rust-toolchain.toml).

```bash
cargo build -p hub-app --bin agent-hub --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all --check
cargo deny check
node --test scripts/test-macos-authorization.mjs
cargo run -p hub-app --bin agent-hub
```

Проверка скрипта авторизации macOS требует Node.js 18+ и работает на любой ОС.
Она дополняет нативный тест Service Management, который запускается только на macOS.

Живой тест с настоящим `claude` (тратит токены): `cargo test -p hub-claude -- --ignored`.
Пробы лимитов (не тратят токены): `AGENT_HUB_LIVE_CLI=1 cargo test -p hub-claude --test live -- --ignored live_usage` и `AGENT_HUB_LIVE_CODEX=1 cargo test -p hub-codex --test live -- --ignored live_usage`.
Живые тесты с `qwen` (тратят токены, нужен настроенный `qwen`):
`AGENT_HUB_LIVE_QWEN=1 cargo test -p hub-qwen --test live -- --ignored --test-threads=1`.

Для проверки полного цикла с настоящим Codex выполните `AGENT_HUB_LIVE_CODEX=1 cargo test -p hub-app --lib live_codex -- --ignored`. Тесты работают во временных репозиториях и расходуют токены. Они проверяют выполнение задачи, исправление после неудачной проверки, diff и ревью. Тест `live_parallel_catalog` также проверяет параллельные шаги команд. Для него нужен Python 3.

Для проверки доставки в Telegram задайте `AGENT_HUB_LIVE_CHAT` и `AGENT_HUB_LIVE_TOPIC` и выполните `cargo test -p hub-app --test live_telegram -- --ignored --nocapture`. Тест берёт токен из системного хранилища, отправляет одну карточку в указанную тему настроенной группы и снимает кнопки редактированием сообщения. Для проверки обработки нажатий локально выполните `cargo test -p hub-telegram --lib result_card`.

| Крейт | Что внутри |
|---|---|
| `hub-core` | Ядро без ввода-вывода: доменные типы, разбор настроек и команд, Markdown → Telegram HTML, реестры подтверждений и вопросов, формат `topics.json` |
| `hub-memory` | Общая версионируемая память проекта, межпроцессная запись и самостоятельный stdio MCP без вызовов моделей |
| `hub-agent` | Общие контракты разговора и пользователя, JSON-RPC клиент, CLI-проверки, схемы инструментов и защищённый MCP HTTP-сервер |
| `hub-claude` | Протокол `claude` CLI (stream-json): процесс, control-запросы, разрешения, вопросы, MCP-инструмент `send_file` |
| `hub-codex` | Протокол `codex app-server`: процесс, одобрения, вопросы, `send_file` |
| `hub-qwen` | Протокол `qwen --acp` (ACP): процесс, одобрения, вопросы, MCP-сервер инструментов хаба, `send_file` |
| `hub-hermes` | Протокол `hermes acp`: отдельный адаптер, восстановление, последовательные ходы, разрешения и инструменты общего слоя; не зависит от других бэкендов |
| `hub-opencode` | Протокол `opencode acp`: процесс, сессии, разрешения и инструменты хаба |
| `hub-telegram` | Бот: актор тем, команды, вложения, отправка сообщений с повтором и откатом на обычный текст |
| `hub-app` | Приложение: супервизор, хранилища, keyring, лог, окно (egui), трей, обновления |

Иконка рисуется скриптом: `python scripts/make-icon.py` → `assets/agent-hub.ico`.

Локальная упаковка macOS (нужны macOS и Python 3; версия должна совпадать с `Cargo.toml`):

```bash
cargo build --release --locked -p hub-app
version=$(cargo pkgid --locked -p hub-app | sed 's/.*[#@]//')
bash scripts/test-macos-package.sh target/release/agent-hub "$version"
bash scripts/package-macos.sh target/release/agent-hub "$version" dist/agent-hub.app
open dist/agent-hub.app
```

Скрипт не перезаписывает существующий `.app`. Smoke-тест проверяет пакет и ZIP без запуска
приложения и без обращения к пользовательским настройкам. PNG для macOS создаются из того же
рисунка командой `python3 scripts/make-icon.py --iconset OUTPUT.iconset`; `iconutil` собирает
из них `.icns`. Бинарник копируется без изменений, без добавления shell-обёртки, подписи
пакета или нотарификации. Подпись Mach-O от линкера, если она есть, сохраняется, но это не
подпись всего `.app`: полноценная проверка пакета через `codesign --verify` не проходит.

Для 1.7.1 собирайте все варианты Linux x86_64 в Ubuntu 22.04 (Jammy)
со штатным профилем release без ThinLTO. В CI и при выпуске
`test-deb-package.sh` проверяет весь распакованный пакет. Для отдельного
бинарника или дерева распакованного архива используйте
`python3 scripts/check-linux-elf.py PATH` только на доверенной сборке.
Для каждого ELF проверяется максимальная требуемая версия GLIBC
(не выше 2.35) и разрешение библиотек через системный загрузчик.
Сообщение `not found` или вывод в stderr означает отказ даже при коде 0.
Минимум libc6 в Depends вычисляет dpkg-shlibdeps в системе сборки.
Список библиотек, загружаемых во время работы, задан в package-deb.sh.

Проверка Debian-пакета на Linux x86-64 (нужны `dpkg-deb`, `dpkg-shlibdeps`,
`readelf` и Python 3; тест не устанавливает пакет):

```bash
cargo build --release --locked -p hub-app
version=$(cargo pkgid --locked -p hub-app | sed 's/.*[#@]//')
bash scripts/test-deb-package.sh target/release/agent-hub "$version"
bash scripts/package-deb.sh target/release/agent-hub "$version" dist/agent-hub.deb
```

Windows-установщик собирается из x64 PE через NSIS 3.10. На Windows скрипт
`scripts/test-windows-installer.ps1` проверяет установку, обновление и удаление
во временном каталоге и тестовом разделе HKCU.

## Выпуск релиза

[Версия, CI, тег, публикация сайта и проверка сборок](releases/README.md#порядок-выпуска)

## Проверка поставки Agent Hub для Ferron

[Права, установка и откат](guide/ferron.md). Тег vVERSION обязан совпадать с Cargo. В release.yml сборка получает только публичный ключ AGENT_HUB_RELEASE_PUBLIC_KEY (64 строчных шестнадцатеричных символа, кроме нулевого ключа). Секрет AGENT_HUB_RELEASE_PRIVATE_PEM нужен только шагу подписи. Не добавляйте стендовый ключ в штатную сборку. Подписываются точные байты JSON схемы 1, включая конечный LF. Подпись Ed25519 хранится как 64 байта без кодирования. Проверка полного каталога требует обычных файлов без ссылок и канонических пар SHA-256 с двумя пробелами и LF. Режим --fixture предназначен только для локального стенда Linux.

```sh
python3 scripts/test-release-manifest.py
python3 scripts/test-release-modes.py "$binary" "$version"
bash scripts/test-install-macos.sh
bash scripts/test-deb-package.sh "$binary" "$version"
```

Проверяйте перенаправленные потоки на каждой нативной системе. Матрица содержит отдельные задания macOS для Intel и Apple Silicon. Имитатор установщика не проверяет исполнение приложения на macOS. На Windows проверяйте чужую и собственную запись автозапуска в отдельном профиле. Для проверки перехода на Linux передайте H10_UPGRADE_FROM с путём к прежнему бинарнику и ASK=1 в изолированный запуск scripts/ferron-working.py с новым бинарником и workspace/tasks.start.
