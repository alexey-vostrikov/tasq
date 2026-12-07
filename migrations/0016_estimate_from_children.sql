-- Оценка эпика — из детей, а не из головы.
--
-- Зачем. Эпики оценивались руками: 14 из 58, средняя 21,6 ч, и эта цифра ничем не была
-- связана с суммой детей (открытая работа RRL: 9 эпиков на 40 ч против 47 задач на 285 ч).
-- Два числа об одном и том же — это не оценка, а две версии ответа, и в план попадала та,
-- которая случайно оказалась в колонке.
--
-- Решение. Ручная оценка остаётся только у узлов БЕЗ детей. У узла с детьми оценка
-- производная — сумма оценок потомков, считается на лету здесь, рядом с `v_node_progress`,
-- и тем же обходом дерева. Хранить её в колонке нельзя: тогда она разошлась бы с детьми
-- после первого же переноса узла.
--
-- Почему потомки, а не поддерево вместе с собой: своя оценка у эпика — та самая «из головы»,
-- и складывать её с детьми значило бы считать одно и то же дважды.
--
-- Что значит «открытая». `child_hours` — сумма по всему поддереву (входной факт: сколько
-- работы заведено), `child_done_hours` — сколько из неё уже закрыто. Остаток — их разность,
-- и она не хранится: это арифметика, а не факт.
--
-- `child_count = 0` — детей нет, и `child_hours` тогда NULL, а не ноль: ноль значил бы
-- «дети есть, но ни один не оценён», и лист с пустой оценкой читался бы как оценённый в ноль.
--
-- Идемпотентность: миграция обязана пережить повторный прогон после отката `schema_version`
-- (так делают `tests/open_concurrency.rs` и откат бинаря), поэтому `DROP VIEW IF EXISTS`.

DROP VIEW IF EXISTS v_node_progress;

CREATE VIEW v_node_progress AS
WITH RECURSIVE tree(ancestor_id, node_id, steps) AS (
  SELECT id, id, 0 FROM nodes
  UNION ALL
  SELECT t.ancestor_id, n.id, t.steps + 1
  FROM tree t
  JOIN nodes n ON n.parent_id = t.node_id
  -- Сторож: на цикле или на дереве глубже предела обход прекращается, а не идёт по кругу.
  -- Заглушку `__MAX_DEPTH__` подставляет db.rs из `node::MAX_DEPTH`: предел глубины живёт
  -- одним числом в коде, а не вторым литералом в SQL (это уже расходилось в v8: 64 против 16).
  WHERE t.steps < __MAX_DEPTH__
)
SELECT
  t.ancestor_id                                                       AS node_id,
  COUNT(*)                                                            AS total_count,
  SUM(CASE WHEN n.status = 'done' THEN 1 ELSE 0 END)                  AS done_count,
  SUM(n.weight)                                                       AS total_weight,
  SUM(CASE WHEN n.status = 'done' THEN n.weight ELSE 0 END)           AS done_weight,
  SUM(CASE WHEN t.steps > 0 THEN 1 ELSE 0 END)                        AS child_count,
  SUM(CASE WHEN t.steps > 0 THEN COALESCE(n.estimated_hours, 0) END)  AS child_hours,
  SUM(CASE WHEN t.steps > 0 AND n.status = 'done'
           THEN COALESCE(n.estimated_hours, 0) ELSE 0 END)            AS child_done_hours
FROM tree t
JOIN nodes n ON n.id = t.node_id AND n.deleted_at IS NULL
GROUP BY t.ancestor_id;
