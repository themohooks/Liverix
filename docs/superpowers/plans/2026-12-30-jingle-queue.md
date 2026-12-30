# План: очередь заставок

**Spec:** `docs/superpowers/specs/2026-12-30-jingle-queue-design.md`. Чужие незакоммиченные правки в рабочей копии сохраняются, коммитов нет.

- [x] **1. Планировщик** (`lvx-core/src/planner`). `PlanState::jingles: Vec<String>` — правила, вышедшие после последнего основного ролика (`""` — интро/ручная заставка). `Planner::standing()` — заставки текущего стыка; `apply_rule` пропускает, ставит или заменяет; `insert_rule -> bool` вставляет. `place_next_main` при откате возвращает хвост плана и очередь. Тесты: `planner/tests/jingles.rs`, перепланирование — `lvx-engine/src/channel/scheduler.rs`.
- [x] **2. Проверки правил** (`lvx-gui/src/logic/rule_check.rs`): `alternates`, `never_airs`, `badge`, `notes`; «Конфликт» остаётся только для рекламы и сцен.
- [x] **3. Порядок в эфире** (`lvx-gui/src/logic/jingle_order.rs`): `order(&RuleSet, &[MediaItem]) -> Vec<Option<usize>>` через `planner::plan`; карточка `jingle-order.slint` под списком и правилом.
- [x] **4. Документация**: `planning.md`, `configuration.md`, гайды правил, `CHANGELOG.md`.
- [x] **5. Проверка**: тесты рабочей области, clippy, снимки экрана в светлой и тёмной теме.
