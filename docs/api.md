# API

Локальный HTTP API для управления эфиром, интеграции с внешними системами и панелями. По умолчанию слушает `127.0.0.1:8787` (`[api] bind` в `liverix.toml`). Все пути начинаются с `/api/v1`, данные передаются в JSON.

## Аутентификация и роли

- Если токены не заданы, доступ разрешён только с этого компьютера (loopback) с правами `admin`.
- С токенами: заголовок `Authorization: Bearer <токен>` (для WebSocket тоже; параметр `?token=<токен>` оставлен для совместимости).
- На сервере `liverix-server` токен выдаётся при входе по логину и паролю (`POST /auth/login`), а роль назначается для каждого канала отдельно.

| Роль | Права |
|---|---|
| `viewer` | чтение: состояние, рундаун, план, медиатека, отчёты, события |
| `operator` | + управление эфиром, графикой, правка медиатеки, плейлистов, сетки, правил, графики |
| `admin` | + параметры канала (`/config`, где хранятся ключи трансляций) |

Ошибки возвращаются как `{"error": "текст"}` с кодами 400, 401, 403, 404, 409 или 500.

## Общие

| Метод | Путь | Описание |
|---|---|---|
| GET | `/version` | версия |
| POST | `/telegram/bot` | проверить токен бота (admin): `{"token"}` → `{"name": "@bot"}` |
| POST | `/telegram/chats` | чаты, где бот недавно получал сообщения (admin): `{"token"}` → `[{"id", "name"}]` |
| GET | `/system` | загрузка компьютера: процессор (общая и по ядрам), память, файл подкачки, диски (место, чтение/запись в секунду), сеть, время работы, процессы Liverix и FFmpeg |
| GET | `/channels` | состояние всех каналов; у перенесённого на сервер есть `remote`: `{"url", "label", "channel", "on_air", "synced_at"}` |
| POST | `/channels` | создать канал (admin): `{"id", "name", "copy_from", "directory", "empty"}` — `empty: true` создаёт канал без готовых фонов; настройки копируются без выходов, автозапуск выключен; необязательный `directory` — абсолютный путь существующей родительской папки на сервере, внутри создаётся `<id>` |
| GET | `/events` | WebSocket: события всех каналов |
| GET | `/shared` | общая медиатека проекта: `{"exists", "folder", "items", "default", "access", "channels": [{"id", "name", "access"}]}`; `access` — `none` / `use` (только эфир) / `edit` (эфир и правка) |
| PUT | `/shared` | создать общую медиатеку или изменить доступ (admin): `{"default", "access": {"<канал>": "use"}}`; каналы перечитывают её сразу. Ролики общей медиатеки меняются через `/channels/{id}/media` канала с доступом `edit` (папка «Общая медиатека…»); у канала с `use` такое изменение отклоняется с 400 и не сохраняется |
| GET | `/logs?lines=N` | хвост журнала программы (текст) |
| POST | `/archives/inspect` | содержимое архива канала (admin): `{"path"}` → `manifest` (канал, части, число и объём файлов) |
| POST | `/archives/import` | импорт канала из архива (admin, фоновая задача): `{"path", "id", "name", "directory"}` — `id` по умолчанию из архива; необязательный `directory` задаёт родительскую папку на сервере; канал создаётся без автозапуска |
| GET | `/jobs`, `/jobs/{job}` | фоновые задачи (копирование медиа, экспорт и импорт каналов): `state` = `running`/`done`/`failed`/`cancelled`, `progress` 0…1, `message`, `result` |
| DELETE | `/jobs/{job}` | отменить идущую задачу или убрать завершённую из списка |
| GET | `/tools/ffmpeg` | есть ли FFmpeg: `available`, `version`, `path`, `can_install` (для этой платформы есть сборка), `installed_by_us` |
| POST | `/tools/ffmpeg/install` | (Admin) скачать FFmpeg в `tools/ffmpeg` проекта — фоновая задача `install_ffmpeg`; ответ `{"job": id}` |

## Обслуживание сервера

Только для admin.

| Метод | Путь | Описание |
|---|---|---|
| GET | `/server/settings` | настройки, меняющиеся на ходу: `{"backup": {"enabled", "interval_hours", "keep", "dir"}, "backup_dir", "retention": {"asrun_days", "log_days", "cache_days"}}`. В `backup_dir` — абсолютный путь папки копий |
| PUT | `/server/settings` | изменить: передаются только меняемые части (`{"backup": {...}}`, `{"retention": {...}}`). Значения проверяются: неверные дают 400, и тогда ничего не записывается. Изменения записываются в `liverix.toml` |
| POST | `/server/backup` | сделать копию конфигурации сейчас; в ответе файл: `name`, `path`, `size`, `created`, `auto` |
| GET | `/server/backups` | копии в папке, сначала новые: `{"dir", "items": [...]}` |
| GET | `/server/storage` | место на диске: `asrun`, `logs`, `cache`, `backups`, у каждого `{"files", "bytes"}` |
| POST | `/server/storage/sweep` | сразу удалить файлы старше сроков `[retention]` (сервер и так делает это раз в час); ответ `{"files", "bytes"}` |
| POST | `/server/cache/clear` | очистить кэш миниатюр; ответ `{"files", "bytes"}` |

## Канал `/channels/{id}`

| Метод | Путь | Описание |
|---|---|---|
| PUT | `` (сам канал) | изменить канал (admin): `{"name", "id", "autostart"}` — пустые поля не меняются; новый `id` (имя папки) — только при остановленном эфире, пути к собственным файлам канала переписываются |
| DELETE | `?purge=false` | удалить канал (admin): папка переносится в `deleted/<id>-<время>`, с `purge=true` — стирается |
| POST | `/export` | экспорт в ZIP (admin, фоновая задача): `{"path": "D:/backup/main.zip", "parts": {"settings": true, "outputs": false, "library": true, "media": true, "playlists": true, "schedules": true, "rules": true, "graphics": true, "history": false}}` — `media` кладёт в архив сами файлы (и копии канала, и файлы из других папок), `outputs` — выходы с ключами трансляций |
| POST | `/duplicate` | копия канала со всем содержимым (admin): `{"id", "name"}` — без выходов и журналов, автозапуск выключен |
| GET | `/status` | эфир сейчас и далее, отсчёты, энкодер, графика, ошибки |
| GET | `/rundown?limit=N` | ближайший эфир с расчётным временем |
| GET | `/plan?from=…&hours=N` | прогноз на произвольный период (до 14 суток) |
| POST | `/plan` | то же по черновику: `{"from": "…", "hours": 24, "rules": {…}, "schedules": {…}}` — `rules`/`schedules` (необязательные) подменяют сохранённые только для этого расчёта, ничего не сохраняется |
| GET | `/epg?days=N&format=xmltv\|json&mode=auto\|blocks\|items` | программа передач: прошедшее сегодня из журнала эфира и прогноз на `days` суток вперёд (1–14, по умолчанию из настроек канала); XMLTV или JSON |
| GET | `/preview.jpg` | последний кадр превью |
| GET | `/monitor.pcm` | звук эфира без сжатия, пока клиент читает: PCM s16le, 48 кГц, стерео (заголовок `x-lvx-pcm`); когда звука нет дольше секунды, идёт тишина; роль viewer |
| GET | `/validate` | проверка конфигурации и медиа |
| GET | `/night` | последний утренний отчёт ночной проверки (`null` — проверки ещё не было): `{"at", "from", "to", "files", "probed", "items", "slate_ms", "missing", "broken", "short", "sync", "picture", "rights", "warnings", "config"}`; в `missing`, `broken`, `short`, `sync` (звук не в такт), `picture` (соотношение сторон, разрешение), `rights` (права истекают за 7 дней) — `{"media", "title", "message", "airs"}` (`airs` — когда ролик впервые выходит в проверенном плане) |
| POST | `/night` | проверить сейчас (operator): файлы медиатеки на месте, запланированные на сутки файлы и файлы с прошлыми ошибками перечитываются, план на 24 часа прогоняется (пропуски на заставку, предупреждения планировщика, ошибки настроек). Отчёт сохраняется в `reports/morning-<дата>.json` канала (30 последних) и объявляется событием `message` (предупреждение, если есть проблемы). По расписанию — `[night]` в channel.toml: `enabled`, `at = "04:30"` |
| GET | `/automation` | автоматизация канала (`automation.json`): кнопки, сценарии, действия по расписанию, премьеры |
| PUT | `/automation` | сохранить автоматизацию (operator) |
| GET | `/simulcast` | одновременный показ: `{"channels": [{"id", "name", "elements": [{"id", "name"}]}], "incoming": [...], "outgoing": [...]}`. `channels` — другие каналы проекта и их элементы графики (для выбора отсчёта). `incoming` — премьеры других каналов, которые выходят и здесь: `{"origin", "origin_name", "id", "title", "at", "media", "enabled", "interrupt", "media_found", "countdown_element", "countdown_min"}`. `outgoing` — куда уходят премьеры этого канала: `{"id", "targets": [{"channel", "found", "media_found", "countdown_element"}]}` |
| GET | `/journal?limit=N` | журнал действий канала, новые сверху (viewer): `[{"id", "at", "who", "kind": "action"/"undo"/"note", "action", "detail", "files"}]`. Каждое успешное изменение через API записывается с автором (имя токена, `local` для своего компьютера) и состоянием файлов канала до него; хранится 60 дней в `.journal/` канала |
| POST | `/journal/note` | заметка смены (operator): `{"text": "…"}`; с `"handover": true` — передача смены: к тексту (можно пустому) добавляется итог с прошлой передачи — сколько изменений и заметок, с какого времени, кто работал |
| POST | `/journal/{entry}/undo` | откат (admin): файлы канала возвращаются в состояние до этого изменения (вместе со всеми более поздними правками тех же файлов); сам откат тоже записывается и отменяется так же |
| GET | `/proposals` | предложения на одобрение (viewer), ожидающие сверху: `[{"id", "at", "who", "action", "method", "path", "status": "pending"/"approved"/"rejected"/"withdrawn", "decided_by", "decided_at", "note"}]` |
| POST | `/proposals/{id}/approve` | одобрить (admin, `{"note"}` необязателен): запрос автора выполняется от имени одобрившего, в журнале — «предложение … от X одобрено». Если изменение уже не применяется (например, файл удалён), ответ 400 и предложение остаётся ждать |
| POST | `/proposals/{id}/reject` | отклонить (admin): `{"note": "причина"}` |
| POST | `/proposals/{id}/withdraw` | отозвать (автор или admin) |
| GET | `/events` | WebSocket: события канала |
| POST | `/command` | команда (см. ниже) |
| POST | `/start`, `/stop`, `/skip` | короткие формы команд |
| PUT | `/var/{key}` | `{"value": "…"}` — переменная графики (`null` — удалить) |
| GET, POST | `/media` | список; добавить или заменить элемент (`MediaItem`, в том числе сцену — см. configuration.md) |
| GET, PUT, DELETE | `/media/{media}` | элемент; при удалении копия файла в хранилище канала тоже удаляется. Поля `probe.audio_streams` и `probe.subtitle_streams` заполняет анализ файла; выбор оператора — `audio_track` (номер звуковой дорожки, `0:a:N`) и `subtitle` (`"off"`, `{"file": "путь"}` или `{"stream": N}`); `subtitles` — найденные рядом файлы субтитров; у потоков `backup_urls` — резервные адреса |
| POST | `/media/{media}/preview.jpg?w=480` | кадр ролика так, как он выйдет в эфир с настройками показа из тела запроса (`display`, см. library.json); не кэшируется |
| GET | `/media/{media}/thumb.jpg?w=320` | миниатюра (JPEG, кадр на 10 % длительности, ширина 32…1280). Кэшируется в `<проект>/cache/thumbs/<канал>/`, не более двух ffmpeg одновременно; 404 для потоков, аудио и отсутствующих файлов |
| POST | `/media/import` | `{"paths": [...], "kind": "ad", "category": "x", "recursive": true, "folder": "Фильмы", "copy": true}` — импорт с анализом. С `copy` файлы копируются в `channels/<id>/media/<uuid>.<ext>` фоновой задачей (ответ `{"job": id}`), исходное имя сохраняется в `original_name` |
| GET / PUT / DELETE | `/avatar.png`, `/avatar` | аватар канала: `GET /avatar.png` — PNG 256×256 (404 без аватара); `PUT /avatar` — тело запроса — картинка PNG / JPEG / WebP до 20 МБ (обрезается по центру в квадрат), админ; `DELETE /avatar` — убрать. Версия аватара — поле `avatar` в статусе канала |
| GET | `/graphics/backgrounds` | текстуры для плашек: `[{"path", "title", "file"}]` (копируются в канал при первом запросе) |
| GET | `/graphics/backgrounds/{file}` | файл текстуры (PNG) |
| GET | `/media/folders` | все папки медиатеки |
| POST | `/media/folders` | `{"op": "create"/"rename"/"delete"/"move"/"icon", "path", "to", "ids", "icon"}` — папки виртуальные: файлы на диске не перемещаются; при удалении содержимое переходит в родительскую папку; `icon` задаёт значок папки (имя Material Symbols, `""` — обычная папка) |
| GET | `/media/folder-icons` | значки папок: `{"путь": "имя значка"}` |
| GET | `/media/categories` | все категории медиатеки — созданные пользователем и встречающиеся у роликов: `[{"name", "icon"}]` по алфавиту |
| POST | `/media/categories` | `{"op": "create"/"rename"/"delete"/"icon", "name", "to", "icon"}` — свои категории со значками; переименование и удаление меняют категорию у собственных роликов канала (удаление оставляет их без категории), ролики общей медиатеки не трогаются; роль operator |
| GET | `/media/{media}/play/audio.pcm?at=мс` | предпросмотр звука файла с позиции `at`: PCM s16le, 48 кГц, стерео (как `monitor.pcm`), пока клиент читает; дорожка — та, что пошла бы в эфир; 404 для потоков и файлов без звука; не больше восьми процессов предпросмотра на сервере (иначе 503); роль viewer |
| GET | `/media/{media}/play/video.mjpeg?at=мс&w=640&fps=12` | предпросмотр картинки: JPEG-кадры подряд без контейнера, `fps` кадров в секунду (1…25), ширина 64…1280 (заголовок `x-lvx-mjpeg`); роль viewer |
| GET | `/media/{media}/play/waveform.png` | волна звука любого файла со звуком (и музыки без видео), PNG 1600×160; роль viewer |
| POST | `/media/check` | перепроверка всех файлов (заодно заново читаются дорожки звука и субтитров и файлы субтитров рядом) |
| GET, POST | `/playlists` | список (с длительностями); создать |
| GET, PUT, DELETE | `/playlists/{pl}` | плейлист |
| POST | `/playlists/{pl}/entries` | `{"media": "id", "index": 0, "pinned": false}` |
| DELETE | `/playlists/{pl}/entries/{n}` | удалить позицию |
| POST | `/playlists/{pl}/move` | `{"from": 3, "to": 0}` |
| GET, POST | `/playlists/{pl}/m3u` | экспорт и импорт M3U (тело — текст M3U) |
| GET, POST | `/videos` | видеоролики канала (`videos.json`); создать (operator): `{"id", "name", "playlist", "start": "19:00:00", "channel_rules": false, "skipped_rules": ["promo"], "block": "news", "channel_graphics": true, "hidden_rules": ["ticker"], "profile", "graphics": GraphicsConfig, "format", "to_library"}`. `channel_rules` — вставки по правилам канала, кроме `skipped_rules`; `block` — блок сетки, как который собирается ролик |
| GET, PUT, DELETE | `/videos/{video}` | ролик; `PUT` создаёт, если его нет |
| GET, POST | `/videos/{video}/plan` | состав: `{"start", "duration_ms", "items": [{"media", "title", "origin", "at_ms", "duration_ms"}], "warnings"}`, `origin` — `main` для элементов плейлиста, иначе вставка (`rule`, `block_bookend`, `filler`); `POST` — то же для несохранённого ролика из тела запроса (operator) |
| GET, POST | `/videos/{video}/frame.jpg?at=мс&w=960` | кадр ролика с графикой (ширина 32…1920); `POST` — для несохранённого ролика из тела (operator) |
| POST | `/videos/{video}/render` | собрать видео (operator): ответ `{"job": id}`, задача `render_video` |
| POST | `/export/air/preview` | состав отрезка эфира: `{"from", "to", "fast", "format", "title", "to_library"}` → `{"spans": [{"from", "to", "source", "title"}], "duration_ms", "recorded_ms", "rebuilt_ms", "planned_ms", "missing_ms", "fast", "warnings"}`; `fast` в ответе — можно ли резать без перекодирования |
| POST | `/export/air` | экспорт отрезка (operator, тело то же, не больше 7 суток): `{"job": id}`, задача `export_air` |
| GET | `/exports` | готовые видеофайлы: `[{"name", "path", "size", "created"}]` |
| GET, DELETE | `/exports/{file}` | скачать; удалить (operator) |
| GET | `/playlists/{pl}/preview` | смарт‑плейлист: какие ролики подходят сейчас (`count`, `duration_ms`, первые 500 в `items`) |
| POST | `/smart/preview` | то же для черновика условий (тело — объект `smart`), ничего не сохраняется |
| GET, PUT | `/schedules` | сетка (`ScheduleSet`) целиком |
| GET, PUT | `/rules` | правила (`RuleSet`) целиком |
| GET, PUT | `/graphics` | графика (`GraphicsConfig`) целиком |
| POST | `/graphics/render` | PNG с прозрачностью: `{"config": GraphicsConfig, "vars": {…}, "t_ms": 250, "width": 1280, "elements": ["id", …]}` — черновик рисуется тем же компоновщиком, что и эфир, в размере кадра канала. `t_ms` — время с момента появления (анимация; по умолчанию элементы показаны полностью), `width` — уменьшить кадр, `elements` — какие элементы (по умолчанию все верхнего уровня). Переменные — живые (`{title}`, `{next_title}` …) плюс `vars`. Ничего не сохраняется |
| GET | `/graphics/live` | `{"width", "height", "vars": {…}, "remaining_ms", "next_program_ms", "program"}` — размер кадра, живые переменные и часы эфира: с ними интерфейс на том же компьютере рисует черновик графики сам, без запроса на каждое изменение |
| GET, POST | `/fonts` | шрифты сервера, файлы шрифтов канала и скачанные семейства всех каналов проекта (`{"system", "files", "families", "google"}`, `google` — имена семейств Google Fonts); добавить файл `{"path"}` |
| POST | `/fonts/google` | скачать семейство Google Fonts в канал: `{"family": "PT Sans"}` (обычное, жирное, курсив) |
| GET, PUT | `/config` | параметры канала (admin) |
| POST | `/telegram/test` | отправить сообщение правила сейчас (admin): `{"rule": TelegramRule, "telegram": TelegramConfig}` — `telegram` необязателен (по умолчанию сохранённые настройки). Ответ `{"ok", "errors": […]}` |
| POST | `/telegram/card.png` | PNG картинки правила с живыми переменными и кадром эфира (admin): `{"card": TelegramCard}` |
| GET | `/asrun?from=YYYY-MM-DD&to=…&format=json\|csv` | журнал фактического эфира |
| GET | `/stats?from=…&to=…&format=json\|csv` | статистика: показы, реклама, анонсы, отклонения |

Для интерактивного холста `/graphics/render` принимает `interactive: true` (не ждать запуска HTML/SWF) и `edit_layer: "id"`. Для выбранного элемента верхнего уровня PNG содержит три вертикально расположенные плоскости одинакового размера: графика под ним, сам элемент, графика над ним. Это позволяет перемещать и масштабировать выбранный слой локально. Если элемент не найден среди верхнего уровня, возвращается обычный PNG. Заголовок `x-lvx-preview-pending: 1` означает, что первый кадр HTML/SWF ещё загружается и предпросмотр следует запросить повторно. `refresh: true` сбрасывает кэш предпросмотра, например после замены файла по тому же пути. `whole: true` вместе с одной плашкой в `elements` возвращает только её картинку целиком, включая то, что не поместилось в кадр (`width` не учитывается). Остальные запросы сохраняют обычный формат PNG.

**Одобрение правок.** С `approvals = true` в channel.toml изменения оператора (роль operator) — расписание, правила, графика, плейлисты, правка и удаление роликов, настройки — не применяются сразу: ответ `202 {"proposal": id, "message": "Изменение отправлено на одобрение"}`, предложение ждёт решения администратора (`/proposals`). Работа в эфире (команды, запуск, остановка, макросы, переменные графики) и пополнение медиатеки одобрения не требуют.

Изменения (`PUT`/`POST`) проверяются валидатором. Документ с ошибками отклоняется с кодом 400. Принятые изменения сохраняются на диск, и канал перечитывает конфигурацию.

Формат видео (`format` у роликов и экспорта эфира): `{"container": "mp4"/"mkv"/"mov", "codec": "h264"/"h265", "device": "cpu"/"gpu", "width": 0, "height": 0, "fps": 0, "crf": 20, "preset": "veryfast", "audio_bitrate": "192k"}`; нули — как у канала. `"gpu"` — первый работающий кодировщик видеокарты; если его нет или он отказал, файл делает процессор, а причина попадает в `warnings`. Результат обеих задач: `{"file", "path", "media", "warnings"}`, файл лежит в `channels/<id>/exports/`.

## Команды `POST /channels/{id}/command`

```json
{"cmd": "start"}
{"cmd": "stop"}
{"cmd": "skip"}
{"cmd": "restart"}
{"cmd": "restart_schedule"}
{"cmd": "restart_encoder"}
{"cmd": "seek", "by_ms": -10000}
{"cmd": "seek", "to_ms": 750000}
{"cmd": "manual", "enabled": true}
{"cmd": "standby"}
{"cmd": "play_now", "media": "breaking-news"}
{"cmd": "queue", "media": "promo-1"}
{"cmd": "play_item", "uid": "<uid элемента рундауна>"}
{"cmd": "skip_item", "uid": "<uid элемента рундауна>"}
{"cmd": "maintenance", "media": "tech-break"}
{"cmd": "resume", "media": "evening-show"}
{"cmd": "clear_queue"}
{"cmd": "ad_break", "ad_break": "regular", "now": false}
{"cmd": "graphic", "element": "logo", "action": "hide"}
{"cmd": "graphic_auto", "element": "logo"}
{"cmd": "set_var", "key": "ticker", "value": "Текст"}
{"cmd": "switch_schedule", "schedule": "holiday"}
{"cmd": "reload"}
```

`seek` перематывает текущий ролик: `by_ms` — относительно текущего места (отрицательное — назад), `to_ms` — от начала ролика. Потоки и картинки не перематываются.

`standby` прерывает текущий ролик и выводит в эфир заставку ожидания (резервный ролик канала или сгенерированную заставку), ставя расписание на паузу; вернуться к расписанию — `{"cmd": "manual", "enabled": false}`. Очередь, если она есть, играет после текущего фрагмента заставки.

`skip_item` убирает из ближайшего эфира ролик очереди или рундауна, который ещё не начался: он не будет показан, остальные сдвигаются вперёд.

`maintenance` экстренно прерывает эфир на профилактику: в эфир идёт заставка `media` (без неё — резервный ролик канала или сгенерированная заставка), расписание и очередь стоят. Состояние видно в `status.maintenance` и переживает перезапуск. `resume` возвращает эфир: с `media` — с указанной сцены или передачи, затем по расписанию; без него — сразу по расписанию.

`restart_schedule` запускает сетку с самого начала: сейчас выходит первый блок сегодняшней сетки, плейлисты — с первой строки, за ним по порядку блоки, время которых уже прошло. Следующий блок с фиксированным временем начинается вовремя. Ручной режим и профилактика заканчиваются, очередь оператора очищается; остановленный канал выходит в эфир. В последовательном режиме плейлист начинается с первой строки.

`restart` повторяет текущий ролик с начала. `restart_encoder` перезапускает кодировщик с продолжением ролика с текущей позиции; если канал остановлен, предпринимает новый запуск вещания.

Ответ: `{"ok": true, "message": "…"}`.

## События (WebSocket)

Каждое сообщение — JSON с полями `channel`, `at`, `level` (`info` | `warning` | `critical`) и `type`:

| `type` | Данные |
|---|---|
| `started`, `stopped` | — |
| `item_started` | `item` (элемент рундауна) |
| `item_ended` | `record` (запись журнала эфира: план и факт, статус) |
| `rundown_changed` | `items`, `warnings` |
| `mode_changed` | `manual` |
| `schedule_switched` | `schedule` |
| `encoder_started` / `encoder_stopped` | `codec` / `error` |
| `graphics_changed` | — |
| `channel_reloaded` | — (канал принял новые данные: медиатеку, плейлисты, сетку, правила…; пора перечитать документы) |
| `media_watched` | `media` (id новых роликов), `folder` (отслеживаемая папка), `playlist` (куда добавлены или `null`) |
| `message` | `text` (пропущенные файлы, сбои декодера, сторожевой таймер) |
| `signal_problem` | `problem`: `silence` \| `black` \| `freeze` — проблема сигнала на выходе (`[monitor]`) |
| `signal_restored` | `problem`, `secs` — проблема прошла через `secs` секунд |

Раз в секунду также приходит `{"type": "status", "channel": "…", "status": {...}}`. В `status.output.alarms` — текущие проблемы сигнала, в `status.output.stats.signal` — измерения: `momentary_lufs`, `short_lufs`, `integrated_lufs` (громкость), `silence`, `frozen`, `black_secs`.

## Удалённая работа

Эти маршруты нужны окну программы, которое подключено к серверу на другом компьютере. Какие возможности есть у сервера, видно в `GET /version` → `features`: `uploads`, `fs_browse`, `downloads`, `templates`, `revisions`, `preview_resize`, `channel_mirror`. Сервер со входом по паролю (`liverix-server`) дополнительно сообщает `login`. Кроме того, `/version` возвращает `api_level` и постоянный `server_id`.

| Метод | Путь | Описание |
|---|---|---|
| POST | `/channels/{id}/uploads`, `/uploads` | начать загрузку файла: `{"kind": "media"\|"font"\|"asset"\|"archive"\|"mirror", "name", "size"}` → `{"id", "offset"}`. Для `archive` используется путь без канала. |
| PUT | `/uploads/{up}?offset=N` | следующая часть файла (до 64 МиБ), тело — байты. Ответ: `{"offset"}`. |
| GET / DELETE | `/uploads/{up}` | сколько байт уже принято (для продолжения после обрыва) / отменить загрузку |
| POST | `/uploads/{up}/finish` | завершить загрузку. `media`: `{"kind", "category", "folder"}`, ответ `{"job"}` — импорт выполняется как фоновая задача. `font`, `asset`: ответ `{"path"}` в папке канала. `archive`: ответ `{"path"}` для `/archives/inspect` и `/archives/import`. |
| GET | `/fs/list?path=` | содержимое папки сервера (admin), только внутри `[api] browse_roots` (по умолчанию — папка проекта); без `path` возвращает список корней |
| POST | `/fs/mkdir` | создать папку (admin): `{"parent", "name"}` |
| POST | `/channels/{id}/export` | с `"download": true` архив пишется на сервер; ответ `{"job", "download"}` |
| GET | `/downloads/{file}` | скачать готовый архив (admin); архивы хранятся сутки |
| GET | `/graphics/templates` | общие шаблоны оформления: `[{"name", "data"}]` |
| PUT / DELETE | `/graphics/templates/{name}` | сохранить / удалить шаблон (operator) |
| GET | `/channels/{id}/preview.jpg?w=1280&q=75` | кадр эфира, уменьшенный до ширины `w` с качеством JPEG `q` |

**Ревизии документов.** Ответы GET и PUT для `/schedules`, `/rules`, `/graphics` и `/config` содержат заголовок `ETag`. Если PUT отправлен с `If-Match` и документ за это время изменил другой оператор, сервер отвечает **409**, и чужие правки не затираются. Без `If-Match` запрос работает как раньше.

### Перенос и синхронизация канала

Все маршруты требуют роль admin: документы содержат ключи трансляций. Канал делится на разделы (`config`, `item/<id>`, `playlist/<id>`, `schedules`, `rules`, `graphics` и другие), у каждого есть хеш. Пути к файлам переносимые: относительно папки канала.

| Метод | Путь | Описание |
|---|---|---|
| GET | `/channels/{id}/mirror` | `version`, хеши разделов `sections`, список `files` (`path`, `size`, `modified`, `linked`, `missing`), время `now`, свободное место `free` |
| POST | `/channels/{id}/mirror/read` | содержимое разделов: `{"keys": […]}` → `{"sections", "hashes"}` |
| PUT | `/channels/{id}/mirror` | записать разделы: `{"changes": [{"key", "expected", "value"}]}`; без `value` раздел удаляется. Если хеш раздела уже не `expected` — **409**, и ничего не записано. Ответ содержит новые `hashes` |
| POST | `/channels/{id}/mirror/files` | размер и время файлов: `{"paths": […]}` |
| GET | `/channels/{id}/mirror/file?path=&offset=` | содержимое файла с позиции `offset`. Принимаются файлы обычной загрузкой вида `mirror`, где `name` — путь файла |
| GET / PUT | `/channels/{id}/mirror/air` | место в эфире остановленного канала: прочитать / принять |
| GET / PUT / DELETE | `/channels/{id}/mirror/remote` | связь канала с сервером. Пока в ней `on_air: true`, канал здесь не запускается |

**Токен для WebSocket** передаётся в заголовке `Authorization: Bearer …`. Параметр `?token=` по-прежнему принимается.

## Примеры

```bash
curl -s http://127.0.0.1:8787/api/v1/channels/main/status
```

```bash
curl -s -X POST -H "Content-Type: application/json" -d "{\"cmd\":\"skip\"}" http://127.0.0.1:8787/api/v1/channels/main/command
```

```bash
curl -s -H "Authorization: Bearer $TOKEN" "http://tv-server:8787/api/v1/channels/main/stats?from=2026-10-01&to=2026-10-31&format=csv" -o stats.csv
```
