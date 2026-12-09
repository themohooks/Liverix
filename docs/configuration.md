# Конфигурация

## Структура проекта

```
<проект>/
  liverix.toml                 системные параметры (FFmpeg, API, журнал, уведомления)
  channels/<id>/
    channel.toml                 формат видео/аудио, кодирование, выходы, запись, резерв
    library.json                 медиатека
    playlists/<id>.json          плейлисты
    schedule.toml                сетка вещания (шаблоны дней, неделя, исключения)
    rules.toml                   правила заставок, рекламы, анонсов, заполнения
    graphics.toml                экранная графика и правила её показа
    state/                       служебное: восстановление после сбоя, блокировка
    asrun/YYYY-MM-DD.jsonl       журнал фактического эфира
  logs/                          журнал программы (ежедневные файлы)
```

Пользовательские настройки (медиатека, плейлисты, сетка, правила, графика) хранятся отдельно от системных параметров (`liverix.toml`, `channel.toml`) и от служебного состояния (`state/`). Все файлы пишутся атомарно: сначала во временный файл, затем переименование.

### Длительности

Везде, где ожидается длительность, допускаются форматы: число секунд (`90`, `2.5`), `"HH:MM:SS[.mmm]"`, `"MM:SS"` и строки с единицами (`"1h30m"`, `"45s"`, `"500ms"`).

### Пути

Пути пишутся относительно корня проекта (`media/news.mp4`) или абсолютно (`D:/video/a.mp4`, `/srv/video/a.mp4`). Можно указывать URL потоков: `http(s)://`, `rtmp://`, `srt://`, `udp://`.

## liverix.toml

```toml
channels = []            # какие каналы загружать; пусто = все из channels/

[ffmpeg]
ffmpeg = "ffmpeg"        # путь или имя в PATH
ffprobe = "ffprobe"
loglevel = "warning"

[api]
enabled = true
bind = "127.0.0.1:8787"  # 0.0.0.0:8787 — доступ из сети (обязательно задайте токены)
# без токенов доступ есть только с этого компьютера (loopback), с правами admin
[[api.tokens]]
name = "operator"
token = "длинная-случайная-строка"
role = "operator"        # viewer | operator | admin

[log]
level = "info"           # error | warn | info | debug | trace
dir = "logs"

[notify]                 # уведомления о критических событиях
webhook = "https://example.com/hook"   # POST JSON события
command = "notify.cmd"                 # команда; событие в переменной окружения LVX_EVENT
```

### Автоматические резервные копии

```toml
[backup]
enabled = false          # включить копии по таймеру
interval_hours = 24      # как часто, 1…720 часов
keep = 7                 # сколько автоматических копий хранить, 1…365
dir = "backups"          # папка; относительно корня проекта или абсолютный путь
```

В копию входят те же файлы, что и в `liverix backup`: `liverix.toml`, настройки, библиотеки, сетки, правила, графика, плейлисты и состояние каналов. Медиа, записи и журналы в неё не входят. Автоматические копии называются `auto-ГГГГММДД-ЧЧММСС.zip`. Лишние удаляются после каждой новой копии, начиная с самых старых. Копии, сделанные вручную (`backup-….zip`), не удаляются. Проверка идёт раз в минуту, поэтому первая копия появляется вскоре после запуска, если в папке нет более свежей автоматической. Настройки можно менять на ходу через [API](api.md#обслуживание-сервера) (`PUT /server/settings`): они сразу записываются в этот файл.

### Хранение служебных файлов

```toml
[retention]              # 0 — хранить всегда; не больше 3650 дней
asrun_days = 0           # журнал эфира (asrun/ГГГГ-ММ-ДД.jsonl каждого канала)
log_days = 90            # журналы программы (папка [log] dir)
cache_days = 30          # миниатюры в cache/ (создаются заново при необходимости)
```

Раз в час сервер удаляет файлы старше этих сроков. Возраст журнала эфира определяется по дате в имени файла, остальных файлов — по времени изменения. Файлы за сегодня не удаляются. Журнал эфира нужен для [отчётов](guides/statistics.md) и для правил повторов, поэтому не делайте срок короче периода, за который нужны отчёты. Записи эфира хранятся по своим правилам (`[record]` канала), резервные копии — по `[backup] keep`.

## channel.toml

```toml
id = "main"
name = "LIVERIX TV"
enabled = true
autostart = true                 # начать эфир при запуске движка

[video]
width = 1280
height = 720
fps = 25.0
scale = "fit"                    # fit (поля) | fill (обрезка) | stretch
background = "#000000"           # цвет полей и заглушки

[audio]
sample_rate = 48000
channels = 2
volume_db = 0.0                  # общая громкость
normalize = false                # выравнивание громкости EBU R128 (loudnorm)
# preferred_lang = "ru"          # язык звука для файлов с несколькими дорожками (ru, rus, en…), если у ролика не выбрана своя

[encoder]
video_codec = "libx264"          # auto | libx264 | h264_nvenc | h264_qsv | h264_amf | h264_vaapi
preset = "veryfast"
video_bitrate = "3000k"
# maxrate = "3000k"
# bufsize = "6000k"
gop_seconds = 2.0
audio_codec = "aac"
audio_bitrate = "160k"
extra_args = []                  # дополнительные аргументы ffmpeg для выхода
rate_control = "cbr"             # cbr — постоянный битрейт | vbr — переменный (пики до maxrate) | quality — постоянное качество
crf = 23                         # качество для rate_control = "quality": 0..51, меньше — лучше (maxrate ограничивает поток)
# profile = "high"               # baseline | main | high; пусто — по умолчанию кодировщика
# level = "4.1"                  # пусто — автоматически
tune = "zerolatency"             # только libx264/libx265; "" — без tune
# bframes = 2                    # B-кадры 0..16; не задано — по умолчанию кодировщика
scene_cut = false                # ключевые кадры на смене сцены (выкл.: строго ровный GOP для HLS и платформ)
threads = 0                      # потоки кодирования; 0 — автоматически
pix_fmt = "yuv420p"              # формат пикселей выхода

[[outputs]]
name = "youtube"
url = "rtmp://a.rtmp.youtube.com/live2/КЛЮЧ"
enabled = true
# format = "flv"                 # определяется по URL: rtmp→flv, srt/udp→mpegts, .m3u8→hls

[[outputs]]
name = "vk"
url = "rtmp://ovsu.mycdn.me/input/КЛЮЧ"
[outputs.profile]                # своё качество: эта точка кодируется отдельно
height = 720                     # высота кадра, ширина — по пропорциям канала; 0 — как у канала
video_bitrate = "2000k"          # пусто — как у кодировщика
# audio_bitrate = "128k"

[[outputs]]
name = "hls"
url = "output/hls/live.m3u8"
# hls = { segment_secs = 4, list_size = 8 }   # длина сегмента, сегментов в плейлисте

[local_hls]                      # просмотр эфира в локальной сети: http://<адрес>:<port>/index.m3u8
enabled = false
port = 8788
segment_secs = 4
list_size = 8
# variants = [{ height = 720, video_bitrate = "2500k" }, { height = 480, video_bitrate = "1000k" }]

[record]                         # запись эфира в файлы (с графикой и звуком)
enabled = false
dir = "recordings"               # полный путь или папка внутри папки канала
format = "mp4"                   # mp4 (фрагментированный, читается и после сбоя) | mkv | ts
segment = "01:00:00"             # длина одного файла
# max_file_mb = 2000             # максимальный размер файла: длина сокращается по битрейту кодировщика
# keep_days = 30                 # удалять записи старше N дней
# max_total_gb = 500             # держать все записи канала в этом объёме, удаляя самые старые
# prefix = "liverix"               # имя файла: <prefix>-ГГГГММДД-ЧЧММСС.<ext>; по умолчанию id канала

[preview]                        # превью для GUI/API (JPEG)
enabled = true
width = 480
fps = 15.0                       # кадров в секунду (не меньше 10)

[fallback]
image = "media/standby.png"      # картинка для заглушки (иначе цвет background)
media = "promo-channel"          # резервный ролик из медиатеки, если в эфире ничего нет
# playlist = "standby"           # плейлист на время сбоя потока (id или имя); не задан — заставка
stall_secs = 10                  # поток без данных столько секунд считается пропавшим
retry_primary_secs = 60          # как часто проверять, вернулся ли основной адрес потока

[planning]
mode = "grid"                    # grid | sequential
# playlist = "main"              # для mode = "sequential"
horizon = "24:00:00"             # насколько вперёд считать рундаун
seed = 0                         # зерно для случайного порядка (детерминированный план)
history = "336:00:00"            # сколько истории учитывать (лимиты рекламы, исключение повторов)

[graphics]
enabled = true
fps = 10.0                       # устарело: графика всегда рисуется с частотой видео
# profile = "evening"            # активный профиль оформления

[epg]                            # программа передач (XMLTV) для IPTV‑плееров и сайтов
enabled = false                  # перезаписывать файл автоматически
path = "epg.xml"                 # от папки канала или полный путь; расширение .json — JSON
days = 3                         # дней вперёд (1–14)
refresh = "00:30:00"             # как часто обновлять (не чаще раза в минуту)
mode = "auto"                    # auto | blocks | items: передача — блок сетки или каждый ролик
lang = "ru"                      # язык названий в XMLTV

[[watch]]                        # отслеживаемая папка (их может быть несколько)
path = "D:/inbox/news"           # папка на сервере: полный путь или от папки проекта
enabled = true
recursive = true                 # с вложенными папками
# kind = "program"               # тип новых роликов; без него — по файлу
# category = "Новости"
folder = "Входящие"              # папка медиатеки
# playlist = "news"              # добавлять в конец этого плейлиста
settle = "00:00:10"              # файл берётся, когда его размер не меняется столько времени

[subtitles]
# lang = "ru"                    # язык субтитров по умолчанию; не задан — только там, где выбраны в карточке ролика
burn = true                      # вшивать в картинку (видно на всех выходах)
webvtt = true                    # отдельная дорожка WebVTT в локальном HLS
font = "Arial"                   # шрифт (ищется и в fonts/ проекта и канала)
size = 48                        # размер в пикселях кадра высотой 1080
color = "#FFFFFF"
outline = 2.0                    # обводка, пикс.
background = false               # тёмная подложка вместо обводки
margin_v = 60                    # отступ снизу, пикс.

[monitor]                        # контроль выхода: тишина, чёрный кадр, стоп-кадр, громкость
enabled = true
silence_db = -50.0               # тише этого уровня (дБFS) — тишина
silence_secs = 5.0               # сколько секунд тишины до тревоги
black_secs = 5.0                 # сколько секунд чёрного кадра до тревоги
freeze_secs = 10.0               # сколько секунд неподвижной картинки до тревоги
```

Программа передач собирается из журнала эфира (что уже прошло сегодня) и свежего прогноза. В режиме `auto` передача — это блок сетки, а в последовательном режиме (`planning.mode = "sequential"`) — каждый ролик. Название берётся из названия блока, описание — из `meta.description` блока или ролика, жанр — из категории блока или ролика. Рекламные вставки внутри блока отдельными передачами не показываются. При включённой ретрансляции HLS файл доступен плеерам по адресу `http://<компьютер>:<порт>/epg.xml` (и `/epg.json`).

Отслеживаемые папки проверяются каждые 15 секунд. Новый файл добавляется в медиатеку на месте, без копирования (как импорт с выключенным «Копировать в хранилище канала»), получает дату добавления — смарт‑плейлисты подхватывают его сами — и, если указан `playlist`, встаёт в конец этого плейлиста. Файл, который ещё копируется, ждёт, пока его размер перестанет меняться. Файлы, уже лежащие в папке, когда её начали отслеживать, тоже добавляются. Файл, который не удалось прочитать, повторно проверяется только после того, как он изменится. В окне программы папки настраиваются в медиатеке: «Добавить» → «Отслеживаемые папки…».

Контроль выхода (`[monitor]`) анализирует то, что кодировщик отдаёт в эфир: уменьшенную копию кадра дважды в секунду и звук. О тишине, чёрном кадре и стоп-кадре приходят события `signal_problem` и `signal_restored` (журнал, уведомления), над монитором эфира появляется метка проблемы, рядом показана громкость (EBU R128, LUFS). Стоп-кадр не считается проблемой, пока в эфире картинка, сцена или заставка. Изменение настроек перезапускает кодировщик.

Точки вещания без `profile` получают один общий поток кодировщика (`[encoder]`). Точка с `profile` кодируется отдельно тем же кодеком и пресетом, но со своим размером кадра и битрейтом — это дополнительная нагрузка на процессор или видеокарту.

Локальный HLS (`[local_hls]`) всегда отдаёт полное качество (`live.m3u8`); каждое из `variants` добавляет ещё одно (`live_720.m3u8`…). Плееры открывают главный плейлист `index.m3u8`, где перечислены все качества (и дорожка субтитров, см. ниже), и сами переключаются по скорости сети.

Если поток в эфире пропадает (ошибка или нет данных `[fallback] stall_secs` секунд), канал не уходит к следующей передаче, а держит её время: переключается на резервные адреса потока (`backup_urls` в library.json) по порядку, затем ставит ролики плейлиста `[fallback] playlist`, а без него — заставку. Раз в `retry_primary_secs` секунд проверяется основной адрес; как только он отвечает, эфир возвращается к нему. Каждое переключение пишется в журнал.

### Сообщения в Telegram

```toml
[telegram]
enabled = true
token = "123456789:AA…"          # токен бота от @BotFather
chats = [
  { id = "-1001234567890", name = "Дежурные" },   # группа или канал: бот должен быть в нём (в канале — администратором)
  { id = "@my_channel", name = "Анонсы" },
]

[[telegram.rules]]
id = "now"
trigger = "program_started"      # program_started | item_started | before_program | air_started | air_stopped
                                 # encoder_down | encoder_restored | signal_problem | critical | manual
text = "▶ {channel}: в эфире «{title}»"
# chats = ["@my_channel"]        # куда; не задано — во все чаты
# lead_min = 5                   # для before_program: за сколько минут
# cooldown_s = 600               # не чаще раза в N секунд
# html = true                    # разметка Telegram HTML (<b>, <i>, <a href>)
# silent = true                  # без звука у получателей

[telegram.rules.card]            # картинка к сообщению; без неё — только текст
width = 1280
height = 720
background = "#101828"
layers = [
  { kind = "frame" },                                              # кадр эфира на весь размер (или x, y, w, h)
  { kind = "rect", y = 520, w = 1280, h = 200, color = "#000000B0" },
  { kind = "text", text = "{title}", x = 48, y = 596, size = 64, bold = true },
  { kind = "image", path = "logo.png", x = 1100, y = 40, w = 140, h = 140 },
]
```

Сообщения отправляет сервер: окно программы для этого не нужно. Переменные текста и картинки — те же, что у графики (`{title}`, `{channel}`, `{time}`, `{date}`, `{next_program_title}`, `{next_program_start}`, `{minutes_to_next_program}`, `{block}` …), плюс `{event}` (что случилось), `{problem}` и `{error}` (для сбоев), `{fps}`, `{bitrate}`, `{dropped}`. Слой `text` поддерживает несколько строк (`
`), `align = "left" | "center" | "right"` (для `right` координата `x` — правый край), `font`, `color`, `size`, `bold`; `rect` — `color` и `radius`; `image` — файл PNG/JPEG/WebP (путь относительно папки канала или полный). Ошибки доставки пишутся в журнал канала. В окне программы — «Настройки» → «Telegram»: токен с проверкой, поиск чатов, правила, конструктор картинки с предпросмотром и кнопка проверочного сообщения.

`video_codec = "auto"` выбирает первый рабочий аппаратный энкодер (NVENC, QSV, AMF, VideoToolbox, VAAPI). Если ни один не работает, используется libx264.

## library.json

```json
{ "items": [
  { "id": "news", "path": "media/news.mp4", "title": "Новости", "kind": "program",
    "category": "news", "duration": "00:00:30",
    "in_point": "00:00:02", "out_point": "00:00:28",
    "volume_db": 0.0, "weight": 1.0,
    "meta": { "presenter": "Лаура" },
    "promo": null, "enabled": true }
]}
```

| Поле | Описание |
|---|---|
| `kind` | `program`, `jingle` (заставка), `ad`, `promo`, `filler`, `image`, `stream` |
| `in_point` / `out_point` | заданная вручную обрезка (это явное разрешение резать) |
| `weight` | вес при случайном выборе |
| `meta` | произвольные поля, доступны в шаблонах графики (`{presenter}`) |
| `promo` | для анонсов: `{"block": "evening"}`, `{"category": "movies"}` или `{"media": "id"}` |
| `display` | как показывать картинку (необязательно), см. ниже |
| `audio_track` | звуковая дорожка файла для эфира: номер среди звуковых дорожек с нуля (`0:a:N`). Не задано — дорожка на языке `[audio] preferred_lang` канала, иначе основная дорожка файла |
| `probe.audio_streams` | звуковые дорожки файла (заполняется при анализе): `{"index", "lang", "title", "channels", "codec", "default"}` |
| `probe.subtitle_streams` | встроенные субтитры файла: `{"index", "lang", "title", "codec", "default", "forced"}` |
| `backup_urls` | для потоков: резервные адреса (`["srt://backup:9000", "rtmp://…"]`), по порядку; см. `[fallback]` |

Настройки показа `display` (всё необязательно, по умолчанию — как есть):

```json
"display": {
  "scale": "stretch",        // fit | fill | stretch | blur; по умолчанию — как в канале
  "aspect": "4:3",           // считать исходник таким по пропорциям (неверные флаги, анаморф)
  "crop": { "left": 0, "top": 0, "right": 0, "bottom": 5 },   // обрезка краёв, % исходника
  "deinterlace": true,
  "rotate": "cw90",          // none | cw90 | r180 | ccw90
  "flip_h": false, "flip_v": false,
  "brightness": 0.0,         // -1…1
  "contrast": 1.0,           // 0…2
  "saturation": 1.0,         // 0 — чёрно-белое … 3
  "gamma": 1.0,
  "sharpen": 0.0,            // 0…2
  "denoise": 0.0             // 0…10
}
```

`stretch` растягивает ролик 4:3 на весь экран 16:9; `blur` вписывает его, а поля заполняет размытой копией картинки. Режим `blur` можно задать и всему каналу (`[video] scale = "blur"`).

Длительность и параметры потока заполняются автоматически при `liverix media add`. Списки дорожек у элементов, добавленных старыми версиями, появляются после проверки файлов (`liverix media check`, `POST /media/check` или «Проверить файлы» в медиатеке).

Выбранная дорожка действует и в эфире, и в монтаже (новый файл получает только её), и для музыки сцен.

#### Субтитры

| Поле | Описание |
|---|---|
| `subtitles` | файлы субтитров ролика: `[{"path": "media/film.rus.srt", "lang": "rus"}]`. Файлы `.srt`, `.vtt`, `.ass`, `.ssa` с тем же именем, что у медиафайла (`film.srt`, `film.rus.srt`), находятся сами при добавлении и при проверке файлов; при копировании в хранилище канала копируются вместе с роликом |
| `subtitle` | что показывать в эфире: `{"file": "<path из subtitles>"}`, `{"stream": N}` (текстовые субтитры внутри файла, `0:s:N`) или `"off"`. Не задано — субтитры на языке `[subtitles] lang` канала, если он задан |

Субтитры вшиваются в картинку (libass, `[subtitles] burn`) и/или отдаются отдельной дорожкой WebVTT в локальном HLS (`[subtitles] webvtt`): плееры открывают `index.m3u8` — главный плейлист с видео (`live.m3u8`) и дорожкой `subs.m3u8`. Если субтитры вшиты, дорожка WebVTT по умолчанию выключена в плеере, чтобы текст не дублировался. Стиль канала применяется к SubRip и WebVTT; у ASS/SSA остаётся собственное оформление. Субтитры-картинки (PGS, DVB) не поддерживаются. Время дорожки WebVTT считается по часам сервера, точность — около полсекунды.

### Сцены

Сцена — элемент медиатеки без файла (`path` пустой): кадр собирается в эфире из фона и музыки. Сцену ставят в плейлисты и сетку как обычный ролик; экранная графика показывается поверх неё по обычным правилам (по `kind`, категории или `conditions.media = ["id сцены"]`).

```json
{ "id": "scene-clock", "path": "", "title": "Эфирные часы", "kind": "filler", "duration": "00:01:00",
  "folder": "Сцены",
  "scene": {
    "background": { "type": "media", "media": "loop-aurora" },
    "music": [
      { "name": "Ночью", "folder": "Музыка/Спокойная", "order": "shuffle", "volume_db": -6,
        "conditions": { "from": "22:00:00", "to": "06:00:00" } },
      { "name": "Днём", "tracks": ["track-1", "track-2"], "order": "sequential",
        "fade_in": "00:00:02", "fade_out": "00:00:03", "random_start": false }
    ]
  } }
```

| Поле | Описание |
|---|---|
| `background` | `{"type": "color", "color": "#0B1020"}` или `{"type": "media", "media": "id"}` — картинка или видео из медиатеки (видео повторяется по кругу, его звук не используется) |
| `music` | правила проверяются сверху вниз: играет первое включённое, чьи `conditions` (`weekdays`, `from`, `to`) подходят ко времени начала сцены; если ни одно не подошло — тишина |
| `tracks` / `folder` / `category` | откуда брать треки: перечисленные элементы, все элементы папки (с подпапками) или категории |
| `order` | `sequential` — по порядку, `shuffle` — перемешать заново при каждом показе, `random` — один случайный трек |
| `volume_db`, `fade_in`, `fade_out` | громкость музыки, её нарастание и затухание в начале и в конце сцены |
| `random_start` | начинать первый трек со случайного места (для длинных миксов) |

Треки идут друг за другом и повторяются по кругу, если сцена длиннее. Перезапуск и перемотка сцены продолжают ту же музыку.

### Готовые фоны

Каждый канал получает набор фонов: 16 картинок (`media/backgrounds/bg-*.jpg`, папка медиатеки «Фоны/Картинки»), 10 бесшовных видеорядов по 20 секунд (`loop-*.mp4`, «Фоны/Видео») и 12 текстур для плашек (`graphics/backgrounds/plate-*.png`, кнопка «Готовые фоны для плашек» у картинки-фона фигуры). Файлы входят в программу (1920×1080, 25 кадров/с): сервер ничего не генерирует, а только копирует их в канал — при создании канала, а для старых каналов — при первом запуске. Разработчикам: файлы лежат в `crates/lvx-engine/assets/backgrounds/`, пересоздаются командой `cargo xtask backgrounds --force` (нужен FFmpeg).

## playlists/<id>.json

```json
{ "id": "shows", "name": "Дневные передачи", "loop": true, "shuffle": false,
  "entries": [ { "media": "show-1", "pinned": true }, { "media": "show-2" }, { "media": "show-3", "disabled": true } ] }
```

- `pinned` закрепляет элемент на его позиции при перемешивании.
- В режиме `shuffle` порядок перемешивается заново на каждом круге. Один и тот же ролик не попадает в эфир дважды подряд на стыке кругов.
- Позиция в плейлисте сохраняется между блоками и перезапусками, так что сериалы продолжаются с нужной серии.

### Смарт‑плейлисты

Вместо списка роликов — условия отбора из медиатеки. Они применяются при каждом расчёте эфира, поэтому новые подходящие ролики попадают в ротацию сами, без правки плейлиста. Поле `entries` у такого плейлиста не используется.

```json
{ "id": "new-films", "name": "Новые фильмы", "loop": true,
  "smart": {
    "kinds": ["program"],              // пусто — только передачи
    "categories": ["Кино"],            // любая из
    "tags_any": ["комедия", "драма"],  // хотя бы один тег
    "tags_all": ["HD"],                // все теги сразу
    "folder": "Фильмы",                // папка медиатеки вместе с вложенными
    "text": "сезон",                   // слова в названии
    "min_duration": "00:20:00", "max_duration": "03:00:00",
    "added_within": "720:00:00",       // добавлены за последние 30 дней
    "exclude_recent": "48:00:00",      // не выходили в эфир последние 48 часов
    "order": "newest",                 // random | newest | oldest | least_played | title
    "limit": 50
  } }
```

Дата добавления (`added_at`) записывается роликам, добавленным начиная с этой версии; у более старых она неизвестна, и условие `added_within` их не берёт, а в порядке `newest`/`oldest` они идут последними. В порядке `random` список перемешивается заново на каждом круге, как у обычного плейлиста с `shuffle`.

## schedule.toml

```toml
[[schedules]]
id = "main"
name = "Основная сетка"
enabled = true
# activate_at = "2026-11-01T06:00:00"   # заранее подготовленная сетка включится в это время

[schedules.week]                        # шаблон по дням недели
sat = "weekend"
sun = "weekend"
default = "weekday"

[[schedules.exceptions]]                # исключения по датам
date = "2026-12-31"
template = "new-year"                   # отсутствие template = без сетки (заглушка)

[[schedules.templates]]
id = "weekday"

[[schedules.templates.blocks]]
id = "morning"
title = "Утренний эфир"
start = "06:00:00"                      # фиксированное начало; без start — блок идёт следом
late_policy = "strict"                  # strict | finish | truncate
allow_truncate = false                  # явное разрешение обрезать ролик ради следующего блока
category = "shows"                      # категория для правил и графики
max_items = 10                          # ограничения блока (необязательно)
max_duration = "02:00:00"
exclude_recent = "06:00:00"             # не повторять показанное за этот период
rules = true                            # применять правила вставок
fill_gap = true                         # заполнять пустоту перед следующим фиксированным блоком
intro = "jingle-morning"                # заставка начала блока (id медиа)
outro = "jingle-end"
meta = { presenter = "Анна" }

[schedules.templates.blocks.source]
type = "playlist"                       # playlist | media | category | ad_break
playlist = "morning"
restart = false                         # true — каждый раз с начала плейлиста
```

Варианты источника блока:

```toml
source = { type = "media", items = ["news"] }
source = { type = "category", category = "films", kind = "program" }
source = { type = "ad_break", ad_break = "noon" }
```

## rules.toml

```toml
[[rules]]
id = "ads"
name = "Реклама каждые 20 минут"
enabled = true
priority = 5
group = "between"            # из правил одной группы в одной точке срабатывает одно, с наибольшим приоритетом
optional = true              # можно выкинуть ради точного начала следующей передачи
probability = 1.0
select = "random"            # sequential | random
no_repeat = true
skip_on_manual = true
trigger = { type = "every_minutes", minutes = 20 }
action = { type = "ad_break", ad_break = "regular" }
[rules.conditions]
exclude_categories = ["news"]
weekdays = [1, 2, 3, 4, 5]   # 1 = пн … 7 = вс
from = "08:00:00"
to = "23:00:00"
```

Триггеры:

- `every_n_items { n }` — после каждых N роликов блока;
- `every_minutes { minutes }` — не чаще чем раз в N минут;
- `block_start`, `block_end` — в начале и в конце блока;
- `between_blocks` — между блоками;
- `after_category { category }` и `before_category { category }` — после или перед роликом категории;
- `after_media { items }` — после любого из этих роликов;
- `after_playlist { playlist }` — после последнего ролика плейлиста (каждый раз, когда проход плейлиста заканчивается);
- `at_times { times }` — в заданное время: после первого ролика, который закончится в это время или позже (`times = ["12:00:00", "18:30:00"]`).

Действия:

- `jingle { category | items }` — заставка;
- `ad_break { ad_break }` — рекламный блок;
- `promos { count, category }` — анонсы;
- `media { items }` — конкретные ролики;
- `scene { items, duration }` — сцена (одна из `items`; пусто — любая сцена медиатеки) на `duration` (`"00:02:00"`; без него — своя длительность сцены). В интерфейсе — «Сцены» → «Правила вставки».

Условия `conditions`: `categories`, `exclude_categories`, `playlists`, `blocks`, `media`, `exclude_media`, `kinds`, `weekdays`, `from`, `to`.

```toml
[[ad_breaks]]
id = "regular"
category = "commercials"     # или items = ["ad-1", "ad-2"]
order = "least_played"       # listed | random | least_played
max_spots = 3
duration = "00:02:00"        # фиксированная длительность (добор заполнителями и заглушкой)
intro = "jingle-ads-in"
outro = "jingle-ads-out"
fill_category = "fillers"

[ads]
max_per_day = 48             # лимит показов одного ролика в сутки
min_interval = "00:30:00"    # не повторять ролик чаще

[promos]
lookahead = "24:00:00"       # анонсировать только то, что начнётся в этом окне
min_interval = "01:00:00"

[filler]
categories = ["fillers"]
use_promos = true
min_fill = "00:00:03"        # пустоты короче закрываются заглушкой
min_interval = "00:30:00"
scenes = ["clock-scene"]     # сцены закрывают остаток пустоты вместо заглушки (растягиваются до передачи)
scenes_first = false         # true — сцена занимает всю пустоту, без заполнителей и анонсов

[transitions]
fade = 300                   # затемнение в начале и в конце ролика, мс
kinds = ["program"]
```

## graphics.toml

```toml
vars = { ticker = "Добро пожаловать!" }   # переменные шаблонов по умолчанию

[[layers]]
id = 20
name = "Плашки"
exclusive = true             # на слое одновременно показывается один элемент (с наибольшим приоритетом)
# enabled = false            # слой выключен в эфире: его элементы не показываются по правилам (ручной показ работает)

[[elements]]
id = "logo"
type = "image"
path = "media/logo.png"
layer = 10
opacity = 0.85
placement = { anchor = "top_right", x = 30, y = 30, width = 160 }

[[elements]]
id = "next-up"
type = "text"
text = "Далее: {next_title} в {next_start}"
layer = 20
placement = { anchor = "bottom_right", x = 60, y = 110 }
animation = { in = "slide_left", out = "fade", duration = "500ms" }
[elements.style]
font = "Arial"               # системный шрифт или путь к .ttf/.otf
size = 28
color = "#FFFFFF"
outline_color = "#000000"
outline_width = 2
shadow_color = "#00000080"
shadow_offset = [2, 2]
background = "#C0182BE0"
padding = 12
corner_radius = 6

[[rules]]
id = "next-up"
element = "next-up"
priority = 5
timing = { last = "20s", before_end = "1s" }   # последние 20 секунд ролика
conditions = { kinds = ["program"] }
```

Слои — логические группы элементов: `id` задаёт высоту (больший рисуется поверх), `name` — название в редакторе. Новый элемент попадает в слой своего типа: 10 «Фон и подложки», 20 «Плашки и титры», 30 «Бегущие строки», 40 «Логотип, часы и таймеры»; 50 «Сцены» — для графики, которая показывается только на сценах. В редакторе слои сворачиваются, включаются и выключаются в эфире, переименовываются и меняются местами; кнопка «Разложить по слоям» переносит все элементы в слои их типов, фильтр «Все / Общие / Сцены» отделяет графику сцен.

Типы элементов:

- `image` — изображение;
- `text` — текстовая плашка;
- `ticker` — бегущая строка (`speed` в пикселях в секунду);
- `clock` — часы и дата (`format` в формате strftime, например `"%H:%M"` или `"%d.%m.%Y"`);
- `countdown` — таймер (`target = "item_remaining" | "next_program" | "program_remaining"`; `format = "auto" | "hh_mm_ss" | "mm_ss" | "minutes"`). `program_remaining` — время до конца передачи: блока сетки, в котором идёт текущий ролик; `exclude = ["ad", "promo"]` — типы контента, которые не входят в отсчёт (реклама и анонсы внутри передачи);
- `progress` — прогресс-бар передачи, заполняется по мере её хода: `width`, `height`, `color` (заполнение), `gradient` (второй цвет заполнения), `track` (цвет полосы), `radius`, `target = "program" | "item"`, `exclude` (как у таймера), `direction = "left_to_right" | "right_to_left" | "bottom_to_top" | "top_to_bottom"`, оформление полосы в `shape` (рамка, тень, наклон, текстура);
- `stats` — статистика эфира для инженера: значения и графики в реальном времени. `fields` — что показать: `fps`, `bitrate`, `speed`, `frames`, `dropped`, `duplicated`, `lag`, `loudness`, `cpu`, `memory`, `uptime`, `resolution`, `codec`, `outputs`, `restarts`; `graphs` — графики (для `fps`, `bitrate`, `speed`, `lag`, `loudness`, `cpu`, `memory`, `dropped`, `duplicated`); `window_s` — сколько секунд истории на графике (10–600); `width`, `height`, `background`, `accent` (цвет графиков), `radius`, стиль текста в `style`. Значения обновляются раз в секунду, пока идёт эфир; в редакторе показан пример данных. Те же значения доступны в тексте как переменные `{stats_fps}`, `{stats_bitrate}`, `{stats_cpu}` …;
- `rect` — фигура (`color`, `width`, `height`, `radius`, оформление в `shape`);
- `plate` — плашка с несколькими строками текста, растущая по тексту (см. ниже);
- `group` — композиция из `children`.

Стиль текста (`style`): `font` — имя системного шрифта или путь к файлу `.ttf`/`.otf` (свои шрифты канала лежат в `channels/<id>/fonts/`), `bold`, `italic`, `size`, `color`, `outline_color`/`outline_width`, `shadow_color`/`shadow_offset`, `background`, `padding`, `corner_radius`.

Плашка:

```toml
[[elements]]
id = "lower-third"
type = "plate"
color = "#101828E0"        # фон (начало градиента)
radius = 8.0
min_width = 520.0          # width = … — фиксированная ширина; без неё — по тексту
padding_x = 24.0
padding_y = 12.0
spacing = 2.0              # между строками
align = "left"             # left | center | right
layout = "column"          # column — строки друг под другом, row — в один ряд («ПРЯМОЙ ЭФИР | Заголовок»)
valign = "center"          # top | center | bottom — где текст, если плашка выше него
fit = true                 # при заданной width длинные строки уменьшаются, а не растягивают плашку
icon = { path = "media/guest.jpg", size = 72.0, side = "left", gap = 16.0, radius = 36.0 }   # картинка в плашке (фото, логотип)

[elements.shape]           # оформление (так же у rect)
gradient = "#1E3A8AE0"     # второй цвет градиента
gradient_angle = 0.0       # 0 — слева направо, 90 — сверху вниз
border_color = "#FFFFFF"
border_width = 2.0
corners = [16.0, 0.0, 16.0, 0.0]   # углы: лв, пв, пн, лн
skew = -12.0               # наклон, градусы
shadow_color = "#00000080"
shadow_blur = 12.0
shadow_offset = [0.0, 4.0]
image = "media/texture.png"        # картинка внутри фигуры
accent = { side = "left", size = 10.0, color = "#C0182B" }

[[elements.fields]]
label = "Имя"              # для оператора
text = "{presenter}"
style = { size = 40.0, bold = true }

[[elements.fields]]
label = "Должность"
text = "{title}"
style = { size = 24.0, color = "#FFD166", uppercase = true, letter_spacing = 1.5 }
align = "right"            # своё выравнивание строки (без него — как у плашки)
gap_before = 6.0           # дополнительный отступ перед строкой
```

Пустая после подстановки строка не показывается, плашка становится ниже. `uppercase` (все заглавные) и `letter_spacing` (межбуквенный интервал, пикселей) есть в стиле любого текста; `background` в стиле строки — её собственная лента-подложка.

В редакторе у плашки есть «Расширенный редактор»: большое точное превью, 8 готовых стилей («Новости», «Срочно», «Спорт», «Минимал», «Стекло», «Две ленты», «Прямой эфир», «По центру» — меняют оформление, текст строк остаётся), строки и их стиль, раскладка, картинка и оформление фона.

Привязка `anchor`: `top_left`, `top_center`, `top_right`, `center_left`, `center`, `center_right`, `bottom_left`, `bottom_center`, `bottom_right`.

Анимации (`in` — появление, `out` — исчезновение; направление — это направление движения, `slide_left` въезжает справа и уезжает влево):

| Значение | Что происходит |
|---|---|
| `none` | без анимации |
| `fade` | растворение |
| `slide_left`, `slide_right`, `slide_up`, `slide_down` | въезд / уезд на полный размер элемента |
| `fade_left`, `fade_right`, `fade_up`, `fade_down` | короткий сдвиг с растворением |
| `zoom_in`, `zoom_out` | приближение / отдаление с растворением |
| `pop` | появление с «пружиной» (лёгкий перелёт размера) |
| `wipe_left`, `wipe_right`, `wipe_up`, `wipe_down` | шторка: элемент открывается от края |
| `stretch_x`, `stretch_y` | раскрытие от середины по ширине / высоте |
| `bounce_up`, `drop_down` | прыжок снизу / падение сверху с отскоком |
| `spin` | поворот на место с четверти оборота |
| `flicker` | мерцание перед появлением |

На выходе анимации проигрываются в обратную сторону (`zoom_in` уменьшает элемент, `pop` сжимает).

Шрифт `style.font` — имя семейства (системного, из папки `fonts/` проекта или канала, в том числе скачанного из Google Fonts: `"font": "PT Sans"`) или путь к файлу `.ttf` / `.otf`. Скачанные семейства лежат в `channels/<id>/fonts/google/<Семейство>/` (обычное, жирное, курсив) и переносятся вместе с каналом при экспорте.

Переменные следующей передачи для плашек «Далее»: `{next_program}`, `{next_program_title}`, `{next_program_start}`, `{next_program_end}`, `{next_program_duration}`, `{next_program_date}`, `{next_program_category}`, `{next_program_block}` и поля `meta` её ролика и блока с приставкой `next_program_` (`{next_program_presenter}`). Для следующего элемента эфира — то же с приставкой `next_` (`{next_category}`, `{next_kind}`, `{next_end}` …).

Параметры показа `timing`:

- `at = ["12:00:00"]` + `duration` — в заданное время суток;
- `after_start` — через N после начала ролика;
- `duration` — сколько показывать;
- `before_end` — скрыть за N до конца;
- `last` — показывать только последние N секунд;
- `every` — повторять с периодом.

Свой текст правила: одна плашка-шаблон может показывать разный текст в разных правилах. `texts` задаёт строки плашки по порядку (у `text` и `ticker` — первая строка); пустая строка оставляет текст из дизайна элемента. `hide_if_empty = true` — не показывать элемент, если весь текст после подстановки переменных пустой (например, `{presenter}` у ролика без ведущего).

```toml
[[rules]]
id = "presenter"
element = "lower-third"
texts = ["{presenter}", "ведущая программы «{block}»"]
hide_if_empty = true
timing = { after_start = "00:00:05", duration = "00:00:10" }
conditions = { categories = ["news"] }
```

`profiles = ["evening"]` у элемента или правила ограничивает его профилем оформления.

Переменные в текстах:

- `{title}`, `{category}`, `{block}`, `{channel}`;
- `{next_title}`, `{next_start}`, `{next_program}`, `{next_program_title}`, `{next_program_start}`;
- поля `meta` ролика и блока, например `{presenter}`;
- переменные из `vars` и заданные оператором через `ctl var` или API.
