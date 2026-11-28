-- Шаблон без проекта — одна запись на имя.
--
-- Почему понадобилось. Уникальность держалась на `UNIQUE(project_id, name)`, а в SQLite `NULL` не
-- равен `NULL`: для общего шаблона (project_id IS NULL) ограничение не срабатывало вовсе. Каждое
-- `template save` без проекта добавляло новую запись, а `by_name` брал первую попавшуюся —
-- то есть правка общего шаблона выглядела успешной и не меняла ничего. Обнаружено на живых
-- данных: 12 шаблонов превратились в 16 после четырёх сохранений.
--
-- Сначала схлопываются уже накопленные дубли: остаётся самая свежая запись (наибольший id), у
-- которой и `updated_at` позже. Без этого шага индекс не создастся на базе, где дубли уже есть,
-- и миграция упадёт на чужой машине вместо того, чтобы починить.
DELETE FROM templates
WHERE project_id IS NULL
  AND id NOT IN (
    SELECT MAX(id) FROM templates WHERE project_id IS NULL GROUP BY name
  );

CREATE UNIQUE INDEX IF NOT EXISTS idx_templates_global_name
  ON templates(name) WHERE project_id IS NULL;
