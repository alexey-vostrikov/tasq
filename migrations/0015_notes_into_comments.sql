-- Заметки уезжают в комментарии: две таблицы описывали одно и то же.
--
-- Зачем. Заметка (notes) и комментарий (comments) отвечали на один вопрос — «что по этому
-- узлу сказано и решено» — и различались только типом записи. На живой базе заметок было ноль
-- на четыре проекта и пятьсот узлов, при этом они стоили четырёх инструментов MCP (452 токена
-- схемы), подкоманды с четырьмя глаголами, отдельной секции в карточке и ветки в экспорте.
-- Комментарий с поводом (эпик TASQDEV-26) закрывает то же лучше: он в треде и с датой.
--
-- Как. Заметка, привязанная к узлу, становится комментарием; тип сохраняется префиксом
-- `[decision]`, иначе решения и встречи стали бы неотличимы. Заметку без узла комментировать
-- нечем — такие считаются и называются числом в журнале, чтобы потеря не была молчаливой.

-- Миграции обязаны пережить повтор: `schema_version` откатывают назад (так проверяет
-- `tests/open_concurrency.rs` и так делает человек, откативший бинарь), и тогда таблицы может уже
-- не быть. Пустая таблица с той же формой делает остальной скрипт одинаковым на обоих путях;
-- ниже она снова удаляется.
CREATE TABLE IF NOT EXISTS notes (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id  INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  node_id     INTEGER REFERENCES nodes(id) ON DELETE CASCADE,
  title       TEXT NOT NULL,
  content     TEXT NOT NULL,
  note_type   TEXT NOT NULL DEFAULT 'general'
                CHECK (note_type IN ('general','decision','context','meeting',
                                     'technical','blocker','progress','release')),
  tags        TEXT NOT NULL DEFAULT '[]',
  metadata    TEXT NOT NULL DEFAULT '{}',
  created_at  TEXT NOT NULL,
  updated_at  TEXT NOT NULL
);

INSERT INTO comments (node_id, author, content, created_at)
SELECT node_id,
       'migrated',
       '[' || note_type || '] ' || title || char(10) || char(10) || content,
       created_at
  FROM notes
 WHERE node_id IS NOT NULL;

-- Что не переехало: по проекту, одной записью. `entity_id` = 0 — записи нет, есть факт.
INSERT INTO activity_log (project_id, node_id, entity_type, entity_id, action, summary, actor, created_at)
SELECT project_id,
       NULL,
       'note',
       0,
       'import',
       'заметок без узла не перенесено: ' || COUNT(*),
       'migrate',
       strftime('%Y-%m-%dT%H:%M:%fZ','now')
  FROM notes
 WHERE node_id IS NULL
 GROUP BY project_id;

DROP TRIGGER IF EXISTS notes_fts_ai;
DROP TRIGGER IF EXISTS notes_fts_ad;
DROP TRIGGER IF EXISTS notes_fts_au;
DROP TABLE IF EXISTS notes_fts;
DROP TABLE IF EXISTS notes;
