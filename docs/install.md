# Установка и обновление

`tracker-mcp` — один бинарник: и MCP-сервер (`serve`), и CLI: `connect` и `auth` подключают клиента и сохраняют токен, `ui` меняет настройки, `call` вызывает инструменты из консоли, `tools` проверяет пользовательские инструменты. Готовые сборки есть для macOS, Linux и Windows; на других платформах соберите бинарник из исходников.

## Платформы

| Платформа | Сборка | Хранилище токенов |
| --- | --- | --- |
| macOS, Apple silicon и Intel | универсальный бинарник, подписан и нотаризован | Keychain |
| Linux x86_64 | статический бинарник (musl), без зависимостей | Secret Service |
| Linux aarch64 | статический бинарник (musl), без зависимостей | Secret Service |
| Windows x86_64 | [архив `.zip`](#windows), без зависимостей, не подписан | Credential Manager |

Linux-бинарник собран статически: ему не нужны glibc определённой версии, `libdbus-1` и другие системные библиотеки, он запускается в любом дистрибутиве, включая Alpine и slim-образы. Для HTTPS-запросов к Tracker нужны корневые сертификаты системы (пакет `ca-certificates`).

В Linux токен хранится через Secret Service (GNOME Keyring, KeePassXC, KWallet и т. п.): провайдер должен быть запущен в сессии D-Bus пользователя ([Linux без Secret Service](troubleshooting.md#linux-secret-service-недоступен)). На машине без системного хранилища используйте [HTTP-режим](http.md).

## Установочный скрипт

Одна команда для Linux (x86_64, aarch64) и macOS, Homebrew не нужен:

```bash
curl -fsSL https://codeload.github.com/filipov-dev/tracker-mcp/tar.gz/refs/heads/install | tar -xzO | sh
```

Адрес — архив ветки `install` копии репозитория на GitHub: в ней лежит только `install.sh` со списком релизов (адреса архивов и их SHA-256), его обновляет релизный конвейер. `tar -xzO` печатает этот скрипт, `sh` выполняет. Архивы релизов тоже лежат на GitHub. Прежний адрес `https://codeload.sourcecraft.tech/filipov-dev/tracker-mcp/tarball/refs/heads/install` работает и ставит те же архивы.

Что делает скрипт:

- определяет ОС и архитектуру и выбирает архив релиза (`linux-x86_64`, `linux-aarch64` или `macos-universal`);
- скачивает архив и `SHA256SUMS` релиза (через `curl` или `wget`, только HTTPS) и сверяет сумму архива с `SHA256SUMS` и со списком в скрипте; при расхождении ничего не устанавливает;
- проверяет, что скачанный бинарник запускается, и кладёт его в `~/.local/bin/tracker-mcp` без `sudo`; замена атомарная, уже запущенный сервер продолжает работать со старой копией;
- если каталога нет в `PATH`, подсказывает, как его добавить.

Повторный запуск обновляет бинарник до последней версии (если она уже стоит — ничего не скачивает). Путь не меняется, поэтому `connect` повторять не нужно.

Параметры передаются через `sh -s --`:

```bash
# Конкретная версия
curl -fsSL https://codeload.github.com/filipov-dev/tracker-mcp/tar.gz/refs/heads/install | tar -xzO | sh -s -- --version v0.1.0

# Другой каталог: бинарник попадёт в /opt/tracker/bin
curl -fsSL https://codeload.github.com/filipov-dev/tracker-mcp/tar.gz/refs/heads/install | tar -xzO | sh -s -- --prefix /opt/tracker
```

| Параметр | Что делает |
| --- | --- |
| `--version vX.Y.Z` | Версия вместо последней (с `v` или без). Список — `--list`. |
| `--prefix DIR` | Установить в `DIR/bin` (по умолчанию `~/.local`). |
| `--bin-dir DIR` | Установить ровно в `DIR` (важнее `--prefix`). |
| `--force` | Переустановить, даже если эта версия уже стоит. |
| `--list` | Показать доступные версии и выйти. |

Нужны `sh`, `tar`, `curl` или `wget`, `sha256sum` или `shasum`. Чтобы прочитать скрипт перед запуском, сохраните его в файл: `curl -fsSL https://codeload.github.com/filipov-dev/tracker-mcp/tar.gz/refs/heads/install | tar -xzO > install.sh`.

## Homebrew

```bash
brew tap filipov-dev/tap https://git.sourcecraft.dev/filipov-dev/homebrew-tap.git
brew install filipov-dev/tap/tracker-mcp
tracker-mcp --version
```

- Tap размещён на SourceCraft, а не на GitHub, поэтому `brew tap` нужен полный адрес репозитория.
- Формулу устанавливайте по полному имени `filipov-dev/tap/tracker-mcp`: так Homebrew фиксирует, что вы доверяете формуле из стороннего tap.
- В Linux формула ставит статический бинарник, зависимостей у неё нет.

Обновление и удаление:

```bash
brew update && brew upgrade filipov-dev/tap/tracker-mcp
brew uninstall filipov-dev/tap/tracker-mcp
```

`connect` и `ui` (`f`) на macOS и в Linux записывают в конфигурацию клиента ссылку Homebrew `…/bin/tracker-mcp`, а если её нет — `…/opt/tracker-mcp/bin/tracker-mcp`. После `brew upgrade` она ведёт на новую версию, повторять подключение не нужно. Если ни одна из этих ссылок не ведёт на запущенный бинарник, записывается его путь без замены.

Прежние версии в Linux записывали путь внутри `Cellar` с номером версии, который после обновления перестаёт работать. Если в записи остался такой путь, один раз повторите `connect` с теми же параметрами или нажмите `f` на вкладке Clients в `tracker-mcp ui`. Запись Claude Code с переменными окружения исправьте вручную: `connect` и `f` её не меняют, а показывают нужную команду. В записях других клиентов замените путь на тот, что печатает `command -v tracker-mcp`.

## Готовый архив

Архивы и файл `SHA256SUMS` публикуются на [странице релизов](https://github.com/filipov-dev/tracker-mcp/releases). Имя архива: `tracker-mcp-<тег>-<платформа>.tar.gz`, например `tracker-mcp-v0.1.0-linux-x86_64.tar.gz` (для Windows — `.zip`, см. [ниже](#windows)). Внутри — каталог с бинарником `tracker-mcp`, `README.md` и лицензиями.

Проверьте контрольную сумму (из каталога, куда скачаны архив и `SHA256SUMS`):

```bash
# Linux
grep linux-x86_64 SHA256SUMS | sha256sum -c -

# macOS
grep macos-universal SHA256SUMS | shasum -a 256 -c -
```

Распакуйте и установите бинарник в каталог из `PATH`:

```bash
tar -xzf tracker-mcp-v0.1.0-linux-x86_64.tar.gz
sudo install -m 0755 tracker-mcp-v0.1.0-linux-x86_64/tracker-mcp /usr/local/bin/
tracker-mcp --version
```

Чтобы обновиться, замените бинарник новым по тому же пути: конфигурацию клиентов трогать не нужно.

## Windows

Для Windows есть только архив `tracker-mcp-<тег>-windows-x86_64.zip` на [странице релизов](https://github.com/filipov-dev/tracker-mcp/releases): установочный скрипт и Homebrew Windows не поддерживают. Внутри архива — каталог с `tracker-mcp.exe`, `README.md` и лицензиями. Бинарнику не нужен Visual C++ Redistributable и другие библиотеки. Токены хранятся в Windows Credential Manager (общие учётные данные `<профиль>.dev.filipov.tracker-mcp`), настройки профилей — в `%APPDATA%\tracker-mcp\profiles.toml`.

Скачайте архив и `SHA256SUMS` в один каталог и выполните в PowerShell из него (тег замените на нужный):

```powershell
$tag = 'v0.3.0'
$zip = "tracker-mcp-$tag-windows-x86_64.zip"

# Контрольная сумма: значение должно совпасть со строкой архива в SHA256SUMS
(Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
Select-String -SimpleMatch $zip SHA256SUMS

# Распаковка и установка в профиль пользователя (права администратора не нужны)
Unblock-File $zip
Expand-Archive $zip -DestinationPath "$env:TEMP\tracker-mcp" -Force
$dir = "$env:LOCALAPPDATA\Programs\tracker-mcp"
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item "$env:TEMP\tracker-mcp\tracker-mcp-$tag-windows-x86_64\tracker-mcp.exe" $dir -Force
```

Добавьте каталог в `PATH` пользователя (один раз) и откройте новое окно терминала:

```powershell
$dir = "$env:LOCALAPPDATA\Programs\tracker-mcp"
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($path -split ';') -notcontains $dir) {
  [Environment]::SetEnvironmentVariable('Path', "$path;$dir", 'User')
}
```

```powershell
tracker-mcp --version
```

Бинарник не подписан сертификатом подписи кода. Если открыть его из Проводника или из браузера, SmartScreen может показать «Система Windows защитила ваш компьютер»: проверьте контрольную сумму и нажмите «Подробнее» → «Выполнить в любом случае». `Unblock-File` снимает с архива отметку «загружено из интернета», и распакованный бинарник её не получает. В Windows 11 со включённым Smart App Control неподписанные программы блокируются без возможности запуска — используйте другую машину или соберите бинарник из исходников.

Чтобы обновиться, замените `tracker-mcp.exe` новым по тому же пути: конфигурацию клиентов трогать не нужно. Пока MCP-клиент держит сервер запущенным, файл занят — закройте клиент или сначала переименуйте старый файл (`Rename-Item tracker-mcp.exe tracker-mcp.old.exe`; переименовать запущенный файл Windows разрешает) и удалите его после перезапуска клиента.

Особенности `connect` и Credential Manager в Windows — в разделе [Подключение к MCP-клиентам](clients.md#windows).

## Из исходников

Нужен Rust 1.88 или новее (`rustup` подхватит версию из `rust-toolchain.toml`) и C-компилятор для криптографии TLS. Системные библиотеки D-Bus и OpenSSL не нужны.

```bash
cargo build --release
```

Бинарник: `target/release/tracker-mcp` (в Windows — `target\release\tracker-mcp.exe`). Скопируйте его в каталог из `PATH` или установите сразу:

```bash
cargo install --path crates/tracker-mcp
```

На macOS собранный локально бинарник не подписан Developer ID: после каждой пересборки Keychain снова спросит разрешение на доступ к токену ([Решение проблем](troubleshooting.md#macos-keychain-спрашивает-разрешение)).

Для сборки в Windows нужны Visual Studio Build Tools с компилятором MSVC ([Разработка](development.md#windows)).

## Docker

Для [HTTP-режима](http.md#docker) в репозитории есть `Dockerfile` и `compose.yaml`: образ собирается из исходников.

## Первое подключение

После установки подключите сервер к клиенту: `tracker-mcp connect claude-code` или `tracker-mcp connect codex`. `connect` поможет создать собственное OAuth-приложение Яндекса, получить токен и зарегистрировать сервер в клиенте. Подробнее — [Подключение к MCP-клиентам](clients.md) и [OAuth-приложение и токен](oauth.md).

## Удаление

1. Отключите сервер в клиентах: `claude mcp remove --scope user tracker`, таблица `[mcp_servers.tracker]` в `~/.codex/config.toml` или запись `tracker` в конфигурации другого клиента.
2. Удалите одобрения прав, токены и настройки профилей: `tracker-mcp auth logout --profile <профиль> --forget` для каждого профиля.
3. Отзовите токены: удалите OAuth-приложения агентов на <https://oauth.yandex.ru/> ([подробнее](oauth.md#отзыв-токена)).
4. Удалите бинарник (`brew uninstall filipov-dev/tap/tracker-mcp` или файл из `PATH`) и, если осталась, папку `~/.config/tracker-mcp` (в Windows — `%APPDATA%\tracker-mcp`).
