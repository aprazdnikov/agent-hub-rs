#!/usr/bin/env bash
# Manual installation from a reviewed script. Supply the digest independently,
# e.g. from a verified signed manifest for the selected version and architecture.
# AGENT_HUB_APP_SHA256=... bash scripts/install-macos.sh v1.6.0
set -euo pipefail

fail() { printf 'install-macos: %s\n' "$*" >&2; exit 1; }
note() { printf 'install-macos: %s\n' "$*"; }

[[ $(uname -s) == Darwin ]] || fail 'только для macOS (используйте архивы релизов на других системах)'
command -v curl >/dev/null || fail 'нужен curl'
command -v shasum >/dev/null || fail 'нужен shasum (входит в macOS)'
command -v ditto >/dev/null || fail 'нужен ditto (входит в macOS)'
command -v ruby >/dev/null || fail 'нужен ruby (входит в macOS)'

[[ ${AGENT_HUB_APP_SHA256:-} =~ ^[0-9a-f]{64}$ ]] || fail 'задайте доверенную сумму AGENT_HUB_APP_SHA256 для выбранного архива'
repo='aprazdnikov/agent-hub-rs'
apps_dir=${APPS_DIR:-"$HOME/Applications"}
tag=${1:-${TAG:-}}
[[ $apps_dir == /* && $apps_dir != / && $apps_dir != */ && $apps_dir != *//* &&
   $apps_dir/ != */./* && $apps_dir/ != */../* && $apps_dir != *$'\n'* ]] || fail 'нужен абсолютный физический каталог приложений'
check_parent() {
  local dir=$apps_dir
  while [[ $dir != / ]]; do
    [[ ! -L $dir && ( ! -e $dir || -d $dir ) ]] || fail 'подмена каталога приложений'
    dir=${dir%/*}
    [[ -n $dir ]] || dir=/
  done
}
check_parent
check_bundle() {
  local root=$1 info=$1/Contents/Info.plist cli=$1/Contents/MacOS/agent-hub foreign
  for dir in "$root" "$root/Contents" "$root/Contents/MacOS"; do
    [[ -d $dir && ! -L $dir && -O $dir ]] || fail 'чужой каталог бандла или ссылка'
  done
  [[ -f $cli && ! -L $cli && -x $cli && -O $cli && -f $info && ! -L $info && -O $info ]] || fail 'некорректный бандл'
  foreign=$(find "$root" \( -type l -o ! \( -type f -o -type d \) -o \( -type f -links +1 \) -o ! -user "$(id -u)" \) -print) || fail 'проверка бандла не удалась'
  [[ -z $foreign ]] || fail 'небезопасное содержимое бандла'
  [[ $(plutil -extract CFBundleIdentifier raw "$info") == io.github.aprazdnikov.agent-hub &&
     $(plutil -extract CFBundleExecutable raw "$info") == agent-hub &&
     $(plutil -extract CFBundlePackageType raw "$info") == APPL ]] || fail 'это не Agent Hub'
}


case $(uname -m) in
  arm64) target=aarch64-apple-darwin ;;
  x86_64) target=x86_64-apple-darwin ;;
  *) fail 'неизвестная архитектура: '"$(uname -m)" ;;
esac

if [[ -z $tag ]]; then
  tag=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${repo}/releases/latest")
  tag=${tag##*/}
fi
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "не понятен тег релиза: ${tag}"

name="agent-hub-${target}"
base="https://github.com/${repo}/releases/download/${tag}"
note "${tag} · ${target}"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
curl -fsSL --output "${name}.app.zip" "${base}/${name}.app.zip" || fail 'не удалось скачать архив'
curl -fsSL --output "${name}.app.zip.sha256" "${base}/${name}.app.zip.sha256" || fail 'не удалось скачать контрольную сумму'
awk -v name="${name}.app.zip" '
  NR == 1 {
    hash = substr($0, 1, 64)
    rest = substr($0, 65)
    valid = length(hash) == 64 && hash ~ /^[0-9a-fA-F]+$/ && (rest == "  " name || rest == " *" name)
  }
  END { exit !(NR == 1 && valid) }
' "${name}.app.zip.sha256" || fail 'неверный файл контрольной суммы'
[[ $(cut -c1-64 "${name}.app.zip.sha256") == "$AGENT_HUB_APP_SHA256" ]] || fail 'сумма не совпала с доверенной'
shasum -a 256 -c "${name}.app.zip.sha256" >/dev/null || fail 'контрольная сумма не совпала — загрузку не устанавливаем'

ditto -x -k "${name}.app.zip" unpack
[[ -x unpack/agent-hub.app/Contents/MacOS/agent-hub ]] || fail 'в архиве нет исполняемого файла бандла'
[[ -f unpack/agent-hub.app/Contents/Info.plist ]] || fail 'в архиве нет Info.plist'

require_idle() {
  if pgrep -f 'agent-hub\.app/Contents/MacOS/agent-hub' >/dev/null 2>&1; then
    fail 'agent-hub запущен — выйдите из него и повторите'
  else
    [[ $? == 1 ]] || fail 'не удалось проверить запущенные процессы, установка отложена'
  fi
}
require_idle

check_bundle "$work/unpack/agent-hub.app"
check_parent
mkdir -p "$apps_dir"
check_parent
[[ -O $apps_dir ]] || fail 'чужой каталог приложений'
cd -P "$apps_dir"
[[ $PWD == "$apps_dir" ]] || fail 'каталог приложений перенаправлен'

app=./agent-hub.app
backup="${app}.old"
stage=$(mktemp -d "./.agent-hub-install.XXXXXXXX") || fail 'не удалось подготовить папку установки'
cleanup() {
  rm -rf "$stage"
  [[ -z ${backup_owned:-} ]] || rmdir "$backup" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT
ditto "$work/unpack/agent-hub.app" "$stage/agent-hub.app" || fail 'не удалось подготовить бандл'

# macOS mv -n checks with access() before rename(), so it can replace a dangling
# symlink or a destination created concurrently. Ruby's Fiddle calls the system
# renamex_np with RENAME_EXCL (4); unsupported filesystems fail before backup.
rename_exclusive() {
  ruby -rfiddle -e '
    rename = Fiddle::Function.new(Fiddle::Handle::DEFAULT["renamex_np"],
      [Fiddle::TYPE_VOIDP, Fiddle::TYPE_VOIDP, Fiddle::TYPE_INT], Fiddle::TYPE_INT)
    exit(rename.call(ARGV[0], ARGV[1], 4) == 0 ? 0 : 1)
  ' "$1" "$2"
}
: > "$stage/check"
: > "$stage/checked"
if rename_exclusive "$stage/check" "$stage/checked"; then
  fail 'файловая система не поддерживает безопасное перемещение'
fi
[[ -f "$stage/check" && -f "$stage/checked" ]] || fail 'не удалось проверить безопасное перемещение'
rm "$stage/checked"
rename_exclusive "$stage/check" "$stage/checked" || fail 'файловая система не поддерживает безопасное перемещение'
rm "$stage/checked"

# Резервная папка служит блокировкой и никогда не заменяет существующий путь.
mkdir -m 700 "$backup" 2>/dev/null || fail "резервная копия уже существует или недоступна: ${backup}"
backup_owned=1
check_bundle "$stage/agent-hub.app"
if [[ -e $app || -L $app ]]; then check_bundle "$app"; fi
# Use the same probe state for both process checks.
(cd "$work"; require_idle)
check_parent
[[ . -ef $apps_dir ]] || fail 'каталог приложений заменён'
if [[ -e $app || -L $app ]]; then
  check_bundle "$app"
  rename_exclusive "$app" "$backup/agent-hub.app" || fail 'не удалось сохранить старую версию'
  [[ -e "$backup/agent-hub.app" || -L "$backup/agent-hub.app" ]] || fail 'не удалось сохранить старую версию'
fi

# Перемещение внутри одной файловой системы не заменяет существующий путь.
if ! rename_exclusive "$stage/agent-hub.app" "$app"; then
  if [[ -e "$backup/agent-hub.app" || -L "$backup/agent-hub.app" ]]; then
    rename_exclusive "$backup/agent-hub.app" "$app" || true
    if [[ -e "$backup/agent-hub.app" || -L "$backup/agent-hub.app" ]]; then
      fail "не удалось установить бандл — старая версия сохранена в ${backup}/agent-hub.app"
    fi
    fail 'не удалось установить бандл — старая версия возвращена'
  fi
  fail 'не удалось установить бандл'
fi
if [[ -d "$backup/agent-hub.app" ]]; then
  # Keep the entire old tree, including any user files, outside the lock path.
  saved=$(mktemp -d "./agent-hub-rollback.XXXXXXXX") || fail 'старая версия в agent-hub.app.old'
  rename_exclusive "$backup/agent-hub.app" "$saved/agent-hub.app" || fail 'старая версия в agent-hub.app.old'
fi
check_parent
[[ . -ef $apps_dir ]] || fail 'каталог приложений перемещён при установке, проверьте резервную копию вручную'
check_bundle "$app"
check_parent
[[ . -ef $apps_dir ]] || fail 'каталог приложений заменён при проверке'
if [[ -n ${saved:-} ]]; then
  note "резервная копия: $apps_dir/$saved/agent-hub.app"
fi

note 'готово'
printf 'Установлено: %s (%s) в %s\n' "$tag" "$target" "$apps_dir/agent-hub.app"
printf 'Запуск:      open "%s"\n' "$apps_dir/agent-hub.app"
