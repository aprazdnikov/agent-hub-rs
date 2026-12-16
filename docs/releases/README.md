# Выпуски Agent Hub

[Последний выпуск и сборки](https://github.com/aprazdnikov/agent-hub-rs/releases/latest) · [Все версии](https://github.com/aprazdnikov/agent-hub-rs/releases) · [Сборка и проверки](../development.md)

Файл `vX.Y.Z.md` служит описанием соответствующего выпуска на GitHub. По нему можно узнать об изменениях, а статус публикации и состав сборок проверяйте на странице выпуска.

## Порядок выпуска

1. Сверьте последнюю опубликованную версию и теги. Обновите версию workspace в `Cargo.toml`, пакеты проекта в `Cargo.lock` и текст `docs/releases/vX.Y.Z.md`.
2. Проверьте инструкции и ссылки на скачивание в README и на сайте. Пройдите [локальные проверки](../development.md#сборка-и-проверки).
3. После слияния в `main` дождитесь успешного CI на итоговом коммите. Сверьте версию и описание, создайте аннотированный тег `vX.Y.Z` на этом коммите и отправьте тег в `origin`.
4. [Release](../../.github/workflows/release.yml) собирает Windows x64, Linux x64 и macOS для Intel и Apple Silicon. Проверьте цель тега, описание и контрольные суммы всех опубликованных файлов. Убедитесь, что `releases/latest` ведёт на нужную версию.
5. Если менялся сайт, проверьте отдельно [Pages](../../.github/workflows/pages.yml) и [публичную страницу](https://aprazdnikov.github.io/agent-hub-rs/).

[Журнал предыдущих публикаций](../archive/releases/README.md)
