# HTTP-режим

`tracker-mcp serve --http-config <файл>` запускает тот же MCP-сервер не через stdio, а как HTTP-сервис (Streamable HTTP). Он нужен, когда:

- агент работает на машине без системного хранилища (Linux без графической сессии, где нет Keychain и Secret Service), и хранить токен в нём негде;
- MCP-клиент не запускает локальный процесс, а подключается к серверу по адресу;
- один сервер (например, в Docker) обслуживает несколько агентов, у каждого из которых свой токен.

Инструменты, уровни доступа, наборы ([MCP-инструменты](tools.md)) и вырезание учётных данных из ответов ([Безопасность](security.md#учётные-данные-в-ответах)) — те же, что у stdio-сервера. Отличается то, откуда берутся токен и организация, и то, что сервер не работает с локальными файлами.

## Токен и организация

В HTTP-режиме **нет профилей и системного хранилища**. Каждый HTTP-запрос агента несёт его токен Tracker и ID организации в заголовках:

```text
Authorization: OAuth <OAuth-токен>
X-Org-ID: <ID организации Yandex 360 для бизнеса>
```

| Заголовок | Значение |
| --- | --- |
| `Authorization: OAuth <токен>` | OAuth-токен Яндекса (как в stdio-режиме). |
| `Authorization: Bearer <токен>` | IAM-токен Yandex Cloud. В Tracker API схема `Bearer` означает именно IAM-токен, поэтому OAuth-токен с ней не подойдёт: API ответит `401`. |
| `X-Org-ID: <ID>` | Организация Yandex 360 для бизнеса. |
| `X-Cloud-Org-ID: <ID>` | Организация Yandex Cloud. |

Схема в `Authorization` — без учёта регистра. Сервер передаёт в Tracker API ровно ту схему и тот заголовок организации, которые прислал агент.

- Без заголовка `Authorization` или с некорректным заголовком (другая схема, пустой токен, два заголовка) сервер отвечает `401 Unauthorized` с `WWW-Authenticate: OAuth realm="tracker-mcp"` и `WWW-Authenticate: Bearer realm="tracker-mcp"` и не передаёт запрос в MCP.
- Без организации сервер отвечает `400 Bad Request` (`"error": "missing_organization"`). Оба заголовка сразу, повтор заголовка или недопустимый ID (допустимы 1–64 символа из `A-Z`, `a-z`, `0-9`, `-`, `_`) — тоже `400` (`invalid_organization`). Ошибка возвращается на уровне HTTP, а не как ошибка инструмента: это ошибка конфигурации клиента, и она видна сразу при подключении, а не в середине работы агента.
- Организацию можно задать и на сервере, в [файле настроек](#файл-настроек): `org_id` (Yandex 360) или `cloud_org_id` (Yandex Cloud). Тогда запросы могут её не передавать. Сервер с такой настройкой **закреплён** за организацией: запрос с той же организацией принимается, с другой — `403 Forbidden` (`organization_not_allowed`). Так оператор сервера может быть уверен, что через него не работают с другими организациями.
- Токен и организация читаются заново из каждого запроса и используются только для вызовов Tracker API, сделанных в ответ на этот запрос. Сервер не хранит их ни в памяти между запросами, ни на диске, не пишет в логи (даже на уровне `trace`) и не возвращает в ответах и ошибках (если API отразил токен в ответе, он заменяется на `***`).
- Токен уходит только в Tracker API (`https://api.tracker.yandex.net`). Редиректы на другие хосты не выполняются.
- Сервер работает без сессий: каждый запрос обрабатывается независимо, поэтому разные агенты с разными токенами и организациями могут работать с одним сервером одновременно.

### Модель угроз

Токен лежит в конфигурации MCP-клиента, и агент может его прочитать. Поэтому в HTTP-режиме:

- **настоящая граница — права токена в Tracker.** Выдавайте каждому агенту свой токен (своё OAuth-приложение с минимальными правами: `tracker:read`, а `tracker:write` — только если агенту нужна запись). Такой токен можно отозвать, не затрагивая остальных;
- уровень доступа и наборы сервера и вырезание учётных данных — **страховка от ошибок агента, а не граница безопасности**: агент, который знает токен, может обратиться к Tracker API и в обход сервера;
- сервер на loopback (по умолчанию) доступен только процессам этой машины. За её пределами токены идут открытым текстом, поэтому снаружи сервер должен быть доступен только через TLS (reverse proxy) или в доверенной сети.

Если важно, чтобы агент не видел токен, используйте stdio-сервер: там токен хранится в системном хранилище и агенту недоступен.

### Права доступа

Уровень доступа HTTP-сервера задаёт только поле `access` файла настроек; без него — только чтение. Права профиля (`allow_write`, `allow_destructive`, `allow_path`) и одобрение прав на macOS, которые ограничивают stdio-сервер ([Справочник CLI](cli.md#профили)), здесь не действуют:

- профилей нет: сервер не читает ни `profiles.toml`, ни системное хранилище и обычно работает в контейнере или на другой машине, где их и нет;
- у сервера нет своего токена, который нужно было бы защищать: токен присылает агент, и всё, что сервер может сделать, агент может сделать этим токеном и напрямую;
- одобрение на macOS защищает токен из Keychain от расширения прав без ведома владельца, а в HTTP-режиме этот токен не используется.

Поэтому уровень доступа здесь — страховка от ошибок агента, а границу задают права токена.

## Отличия от stdio

| | stdio (`serve`) | HTTP (`serve --http-config`) |
| --- | --- | --- |
| Токен | Системное хранилище, профиль `--profile` | Заголовок `Authorization` каждого запроса |
| Организация | Профиль | Заголовок запроса или `org_id` / `cloud_org_id` файла |
| Настройки | Профиль, меняются в `tracker-mcp ui`; права на macOS одобряет владелец | Файл настроек, без одобрения |
| Локальные файлы | В разрешённых каталогах (`allow_path` профиля) | Выключены |
| Пользовательские инструменты | `tools.toml` рядом с профилями и `tools_file` профиля | Только `tools_file` файла |
| Динамические наборы | `dynamic_toolsets` профиля | Нет: сервер не хранит сессий |

Локальные файлы выключены, потому что сервер работает не на машине агента: путь из аргумента указывал бы на файл сервера. Поэтому в HTTP-режиме инструменты загрузки вложений (аргумент `file`, например `post_attachment`) и скачивания файлов (аргумент `save_to`) не регистрируются; вызов такого инструмента по имени возвращает ошибку инструмента.

`--profile` вместе с `--http-config`, а также поля `allow_path`, `dynamic_toolsets` и `tokens` в файле — ошибка запуска. Фильтр `jq` работает так же, как в stdio.

## Файл настроек

Все настройки HTTP-сервера — в одном файле TOML, который читается при запуске. После изменения перезапустите сервер. Все поля необязательны: пустой файл — только чтение на `127.0.0.1:8766`. Неизвестное поле или неверное значение — ошибка запуска. Токенов в файле нет: их передают агенты.

```toml
listen = "127.0.0.1:8766"
allowed_hosts = ["mcp.example.com"]
allowed_origins = ["http://localhost:6274"]

access = "write"
toolsets = ["issues", "queues"]
tools_file = ["/etc/tracker-mcp/tools.toml"]

timeout = 60
max_response_bytes = 262144
max_request_bytes = 1048576
log_level = "info"

# Организация для всех запросов: org_id или cloud_org_id, но не оба поля сразу.
org_id = "12345"
```

| Поле | По умолчанию | Назначение |
| --- | --- | --- |
| `listen` | `127.0.0.1:8766` | IP-адрес и порт. Адрес не loopback — предупреждение в stderr: нужен TLS. |
| `allowed_hosts` | — | Дополнительные допустимые значения заголовка `Host`: `имя` (любой порт) или `имя:порт`. |
| `allowed_origins` | — | Допустимые `Origin` браузерных клиентов: `http://localhost:6274` (без порта — порт схемы по умолчанию) или `http://localhost:*` (любой порт). |
| `access` | `read` | Уровень доступа: `read`, `write` или `destructive` ([уровни доступа](tools.md#уровни-доступа)). |
| `toolsets` | `issues`, `queues`, `boards`, `users` | [Наборы инструментов](tools.md#наборы-инструментов); `["all"]` — все. |
| `tools_file` | — | Файлы [пользовательских инструментов](tools.md#пользовательские-инструменты). Относительный путь считается от рабочего каталога сервера. |
| `timeout` | `60` | Таймаут одного запроса к API в секундах. |
| `max_response_bytes` | `262144` (256 КиБ) | Предел ответа API, который возвращается агенту. |
| `max_request_bytes` | `1048576` (1 МиБ) | Предел тела запроса MCP; больший запрос — `413 Payload Too Large`. |
| `log_level` | `RUST_LOG`, без неё — `warn` | Уровень или фильтр логов в stderr. |
| `org_id` | — | Организация Yandex 360 для всех запросов (`X-Org-ID`); закрепляет сервер за ней. |
| `cloud_org_id` | — | Организация Yandex Cloud для всех запросов (`X-Cloud-Org-ID`); закрепляет сервер за ней. |

### Переход с прежних версий

Флагов для этих настроек у `serve` больше нет: запуск с `--http` или другим прежним флагом — ошибка. Перенесите флаги в файл и запускайте `tracker-mcp serve --http-config <файл>`:

| Флаг | Поле |
| --- | --- |
| `--http` | не нужен, HTTP-режим включает `--http-config` |
| `--listen` | `listen` |
| `--allowed-host` | `allowed_hosts` (список) |
| `--allowed-origin` | `allowed_origins` (список) |
| `--allow-write` | `access = "write"` |
| `--allow-destructive` | `access = "destructive"` |
| `--toolsets issues,queues` | `toolsets = ["issues", "queues"]` |
| `--tools-file` | `tools_file` (список) |
| `--timeout` | `timeout` |
| `--max-response-bytes` | `max_response_bytes` |
| `--max-request-bytes` | `max_request_bytes` |
| `--log-level` | `log_level` |
| `--org-id` | `org_id` |
| `--cloud-org-id` | `cloud_org_id` |

Если контейнер запускался с флагами после имени образа или в `command` файла `compose.yaml`, уберите их и [примонтируйте файл](#docker). Регистрации клиентов по адресу менять не нужно.

## Запуск

### Бинарник

```bash
tracker-mcp serve --http-config http.toml
# tracker-mcp: MCP endpoint http://127.0.0.1:8766/mcp
```

`http.example.toml` рассчитан на контейнер и слушает все интерфейсы. Если берёте его для запуска без Docker, уберите из него `listen`.

Эндпоинты:

- `POST /mcp` — MCP (Streamable HTTP без сессий, ответы `application/json`); нужны токен и организация. Другие методы отвечают `405`.
- `GET /health` — проверка готовности без токена: `{"status":"ok","service":"tracker-mcp",…}`.

Запрос к `/mcp` проверяется по порядку: `Host` и `Origin` (`403`), токен (`401`), организация (`400` или `403`), размер тела (`413`). Ответы с ошибкой — JSON вида `{"error": "...", "message": "..."}` (кроме `413` и ошибок самого протокола MCP); значения заголовков в них не попадают.

Сервер завершается по SIGINT и SIGTERM. Логи пишутся в stderr; уровень — `log_level`, иначе переменная `RUST_LOG`, иначе `warn`.

### Защита от DNS rebinding

- **`Host`.** Принимаются только `localhost`, `127.0.0.1`, `::1` (с любым портом), конкретный адрес из `listen` и имена из `allowed_hosts`; остальные запросы получают `403` ещё до проверки токена. За reverse proxy добавьте имя, которое proxy передаёт в `Host`.
- **`Origin`.** Запросы без `Origin` (обычные MCP-клиенты, не браузер) принимаются. Запрос из браузера с `Origin` принимается, только если origin указан в `allowed_origins`; по умолчанию такие запросы отклоняются (`403`).

### Docker

В репозитории есть `Dockerfile`: бинарник собирается в Alpine статически (musl), как бинарники релизов, без системных библиотек. Итоговый образ — минимальный `alpine`, из пакетов в нём только корневые сертификаты (`ca-certificates`) для проверки TLS Tracker API; непривилегированный пользователь (uid `10001`), порт `8766`, `HEALTHCHECK` по `/health` через `wget` из BusyBox. Токенов в образе нет.

```bash
docker build -t tracker-mcp .
docker run -d --name tracker-mcp --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  -p 127.0.0.1:8766:8766 tracker-mcp
curl http://127.0.0.1:8766/health
```

Контейнер читает настройки из `/etc/tracker-mcp/http.toml`. В образе лежит файл по умолчанию: `listen = "0.0.0.0:8766"`, только чтение. Чтобы изменить настройки, примонтируйте вместо него свой файл:

```bash
cp http.example.toml http.toml   # и измените настройки
docker run -d --name tracker-mcp --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  -v "$PWD/http.toml:/etc/tracker-mcp/http.toml:ro" \
  -p 127.0.0.1:8766:8766 tracker-mcp
```

Файл должен читаться пользователем с uid `10001` (например, права `0644`). Оставьте в нём `listen = "0.0.0.0:8766"`: на loopback контейнера снаружи не попасть. Из-за этого адреса сервер при запуске печатает предупреждение о TLS. Публикуйте порт на loopback хоста (`127.0.0.1:8766:8766`), а не на всех интерфейсах. Файлы из `tools_file` тоже нужно примонтировать.

Если к серверу обращаются другие контейнеры по имени (`http://tracker-mcp:8766/mcp`), это имя должно быть в `allowed_hosts` (в `http.example.toml` оно есть).

Порт `8766` выбран так, чтобы не пересекаться с другими MCP-серверами на той же машине; если он занят, опубликуйте другой порт хоста (`-p 127.0.0.1:<порт>:8766`) — `Host` с любым портом на loopback-именах разрешён.

### Docker Compose

`compose.yaml` в репозитории собирает образ и монтирует `http.toml` из того же каталога:

```bash
cp http.example.toml http.toml   # и измените настройки
docker compose up --build -d
docker compose logs -f tracker-mcp
```

Без `http.toml` контейнер не запустится. Порт публикуется только на loopback хоста. После изменения настроек перезапустите сервер: `docker compose restart tracker-mcp`.

### systemd

Настройки — в `/etc/tracker-mcp/http.toml` (права `0644`: сервер работает от временного пользователя). Файл `/etc/systemd/system/tracker-mcp.service` для бинарника `/usr/local/bin/tracker-mcp`:

```ini
[Unit]
Description=Yandex Tracker MCP server (HTTP)
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/tracker-mcp serve --http-config /etc/tracker-mcp/http.toml
DynamicUser=yes
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now tracker-mcp
curl http://127.0.0.1:8766/health
```

Токенов в unit-файле и в файле настроек нет: их передают агенты.

### За reverse proxy с TLS

Чтобы агенты с других машин подключались к серверу, оставьте его на loopback и поставьте перед ним reverse proxy с TLS. Пример для nginx:

```nginx
server {
    listen 443 ssl;
    server_name mcp.example.com;
    # ssl_certificate и ssl_certificate_key — ваши сертификаты

    location /mcp {
        proxy_pass http://127.0.0.1:8766;
        proxy_set_header Host $host;
        proxy_http_version 1.1;
        proxy_buffering off;
        proxy_read_timeout 120s;
    }
}
```

В файле настроек сервера нужно `allowed_hosts = ["mcp.example.com"]`. Proxy не должен логировать заголовки `Authorization`, `X-Org-ID` и `X-Cloud-Org-ID`.

## Подключение агентов

Каждому агенту — свой токен своего OAuth-приложения ([OAuth-приложение и токен](oauth.md): получить токен можно по ссылке `https://oauth.yandex.ru/authorize?response_type=token&client_id=<ClientID>`). URL — эндпоинт `/mcp`, а не `/health`.

### Claude Code

```bash
claude mcp add --transport http tracker http://127.0.0.1:8766/mcp \
  --header "Authorization: OAuth <токен>" \
  --header "X-Org-ID: <ID организации>"
```

Токен сохраняется в конфигурации Claude Code (для `--scope project` — в `.mcp.json` проекта, не коммитьте его). Проверка: `claude mcp list` или `/mcp` в сессии.

### Codex

В `~/.codex/config.toml`:

```toml
[mcp_servers.tracker]
url = "http://127.0.0.1:8766/mcp"
http_headers = { "X-Org-ID" = "<ID организации>" }
env_http_headers = { "Authorization" = "TRACKER_AUTHORIZATION" }
```

Переменная `TRACKER_AUTHORIZATION` со значением `OAuth <токен>` должна быть задана в окружении, из которого запускается Codex. `bearer_token_env_var` здесь не подходит для OAuth-токена: Codex отправит его как `Bearer`, то есть как IAM-токен. Сам `tracker-mcp` токен из окружения не читает — его отправляет Codex в заголовке.

### Другие клиенты

Укажите адрес `http://<хост>:8766/mcp` (транспорт Streamable HTTP) и заголовки `Authorization` и `X-Org-ID` (или `X-Cloud-Org-ID`). Большинство клиентов принимают такую запись:

```json
{
  "mcpServers": {
    "tracker": {
      "type": "http",
      "url": "http://127.0.0.1:8766/mcp",
      "headers": {
        "Authorization": "OAuth <токен>",
        "X-Org-ID": "<ID организации>"
      }
    }
  }
}
```

Браузерным клиентам (например, MCP Inspector) нужен ещё их origin в файле настроек, например `allowed_origins = ["http://localhost:6274"]`.

## Проблемы

| Симптом | Причина |
| --- | --- |
| `401` и `WWW-Authenticate: OAuth …` | Клиент не отправил `Authorization: OAuth <токен>` (или `Bearer <IAM-токен>`) или отправил его в другом формате. |
| `400` `missing_organization` | Нет ни `X-Org-ID`, ни `X-Cloud-Org-ID`, а в файле настроек нет `org_id` и `cloud_org_id`. |
| `400` `invalid_organization` | Оба заголовка организации сразу, повтор заголовка или недопустимый ID. |
| `403` `organization_not_allowed` | Сервер закреплён за другой организацией (`org_id`, `cloud_org_id`): уберите заголовок организации из клиента или исправьте его. |
| Инструмент вернул ошибку `HTTP 401` от Tracker | Токен отклонил Tracker: он истёк или отозван, либо OAuth-токен отправлен со схемой `Bearer`. Замените его в конфигурации клиента. |
| Инструмент вернул ошибку `HTTP 403` от Tracker | У пользователя токена нет доступа к организации или ресурсу: проверьте ID и тип организации. |
| `403` `Host header is not allowed` | Клиент или proxy обращается по имени, которого нет в списке: добавьте его в `allowed_hosts`. |
| `403` `Origin header is not allowed` | Запрос из браузера: добавьте его origin в `allowed_origins`. |
| `413` | Тело запроса больше `max_request_bytes`. |
| `405` на `/mcp` | Запрос `GET` или `DELETE`: сервер без сессий принимает только `POST`. |
| Клиент пишет `Unexpected content type` | В конфигурации указан `/health` вместо `/mcp`. |
