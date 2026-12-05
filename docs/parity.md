# Паритет CLI, MCP и TUI

Файл сгенерирован командой `tasq docs` из `src/surface.rs`: тот же источник, из которого строится схема `tools/list` и бюджет токенов. Сторож `surface_checks` краснит операцию без места на экране и без причины, а названную клавишу сверяет с моделью.

Операций в каталоге: 48. Доступно с экрана: 15 (31 %). Недоступно с причиной: 33.

## Операции

| операция | команда CLI | профили | в TUI |
| --- | --- | --- | --- |
| `activity_log` | `log` | full, core, agent, read-only | нет: экрана журнала нет; план TASQDEV-33.6 |
| `comment_add` | `comment add` | full, core, agent | карточка: m |
| `comment_delete` | `comment rm` | full | нет: с экрана комментарий только создаётся и правится; план TASQDEV-34.4 |
| `comment_list` | `comment ls` | full, core, agent, read-only | карточка |
| `node_archive` | `archive` | full, agent | нет: `A` только показывает архив, архивировать с экрана нечем; план TASQDEV-33.3 |
| `node_batch_update` | `bulk set` | full, core | нет: пакетная правка многих узлов требует предпросмотра списка; план TASQDEV-33.3 |
| `node_create` | `add` | full, core, agent | доска: a |
| `node_delete` | `rm` | full, core | нет: удаление узла с экрана опасно без предпросмотра потомков; план TASQDEV-33.3 |
| `node_get` | `show` | full, core, agent, read-only, migration | доска: Enter |
| `node_list` | `ls` | full, core, agent, read-only | доска |
| `node_move` | `mv` | full, core | нет: экрана переноса нет; план TASQDEV-33.3 |
| `node_reorder` | — | full | нет: порядок соседей с экрана не меняется; план TASQDEV-33.3 |
| `node_restore` | `restore` | full | нет: восстановления удалённого нет; план TASQDEV-33.3 |
| `node_update` | `set` | full, core, agent | доска: s, e |
| `note_delete` | `note rm` | full | нет: заметки уходят целиком; TASQDEV-34.1 |
| `note_list` | `note ls` | full, agent, read-only | нет: заметки уходят целиком; TASQDEV-34.1 |
| `note_save` | `note save` | full | карточка: n |
| `note_search` | `note search` | full, agent, read-only | нет: заметки уходят целиком; TASQDEV-34.1 |
| `project_create` | `create project` | full, migration | нет: разовая операция с выводом, который надо читать; CLI по замыслу (docs/tui.md, «Чего в первой версии нет») |
| `project_delete` | `delete project` | full | нет: опасная разовая операция, требует `--force`; CLI по замыслу |
| `project_list` | `list projects` | full, agent, read-only, migration | панель проектов |
| `project_select` | — | full, agent | панель проектов: Enter |
| `project_update` | `update project` | full, agent | нет: переименование ключа двигает все dot-ID; её не делают вслепую; CLI по замыслу |
| `session_diff` | — | full, agent, read-only | нет: сводка между сеансами — текст для чтения, не экран; CLI |
| `tasq_burnup` | `burnup` | full, core, agent, read-only | нет: ряда и прогноза на экране нет; план TASQDEV-33.6 |
| `tasq_claim` | `claim` | full, core, agent | доска: c |
| `tasq_context` | `ctx` | full, agent, read-only | карточка |
| `tasq_dashboard` | `board` | full, core, agent, read-only | доска |
| `tasq_export` | `export` | full, migration | нет: файловая операция; CLI по замыслу |
| `tasq_graph` | `dep graph` | full, core, agent, read-only | нет: mermaid-граф на восьмидесяти колонках не читается; список блокеров — план TASQDEV-33.4 |
| `tasq_history` | `history` | full, agent, read-only | нет: истории узла на экране нет; план TASQDEV-33.6 |
| `tasq_holdings` | `holders` | full, core, agent, read-only | карточка |
| `tasq_import` | `import` | full, migration | нет: файловая операция; CLI по замыслу |
| `tasq_init` | `init` | full, agent, migration | нет: создание базы и проекта; CLI по замыслу |
| `tasq_link` | `dep add` | full, core, agent | нет: рёбер с экрана не создаёт; план TASQDEV-33.4 |
| `tasq_next` | `next` | full, core, agent, read-only | нет: экрана «что брать» нет; план TASQDEV-33.6 |
| `tasq_release` | `release` | full, core, agent | доска: r |
| `tasq_renew` | `renew` | full, core, agent | нет: аренду с экрана не продлить; план TASQDEV-33.5 |
| `tasq_reserve` | `reserve` | full | нет: резервов с экрана нет; план TASQDEV-33.5 |
| `tasq_risk` | `risk` | full, core, read-only | нет: риска на экране нет; план TASQDEV-33.6 и TASQDEV-35.4 |
| `tasq_search` | `find` | full, agent, read-only | доска: / |
| `tasq_unlink` | `dep rm` | full, agent | нет: рёбер с экрана не снимает; план TASQDEV-33.4 |
| `template_apply` | `template apply` | full | нет: шаблонов с экрана нет; план TASQDEV-33.8 |
| `template_delete` | `template rm` | full | нет: шаблонов с экрана нет; план TASQDEV-33.8 |
| `template_list` | `template ls` | full | нет: шаблонов с экрана нет; план TASQDEV-33.8 |
| `template_save` | `template save` | full | нет: шаблонов с экрана нет; план TASQDEV-33.8 |
| `tasq_stats` | `stat` | full, core, agent, read-only | нет: экран отдаёт свои счётчики флагом `--stats`, полный отчёт — в CLI |
| `comment_update` | `comment edit` | full | нет: правки комментария с экрана нет; план TASQDEV-34.4 |

## Что здесь не паритет

Флаги и возможности, которые есть у человека и которых нет у агента, перечислены в `cli_only` у каждой операции и в `CLI_ONLY` для команд без аналога в каталоге; причины — там же. Здесь сведено только то, что делается тремя способами из одного кода.
