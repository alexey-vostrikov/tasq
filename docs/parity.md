# Паритет CLI, MCP и TUI

Файл сгенерирован командой `tasq docs` из `src/surface.rs`: тот же источник, из которого строится схема `tools/list` и бюджет токенов. Сторож `surface_checks` краснит операцию без места на экране и без причины, а названную клавишу сверяет с моделью.

Операций в каталоге: 44. Доступно с экрана: 27 (61 %). Недоступно с причиной: 17.

## Операции

| операция | команда CLI | профили | в TUI |
| --- | --- | --- | --- |
| `activity_log` | `log` | full, core, agent, read-only | журнал: j, k, f, Esc |
| `comment_add` | `comment add` | full, core, agent | карточка: m, Insert |
| `comment_delete` | `comment rm` | full | карточка: x |
| `comment_list` | `comment ls` | full, core, agent, read-only | карточка |
| `node_archive` | `archive` | full, agent | карточка: A |
| `node_batch_update` | `bulk set` | full, core | нет: пакетная правка многих узлов требует предпросмотра списка; план TASQDEV-33.3 |
| `node_create` | `add` | full, core, agent | доска: a, Insert |
| `node_delete` | `rm` | full, core | карточка: d |
| `node_get` | `show` | full, core, agent, read-only, migration | доска: Enter |
| `node_list` | `ls` | full, core, agent, read-only | доска |
| `node_move` | `mv` | full, core | карточка: p |
| `node_reorder` | — | full | нет: столбец sort_order никто не читает при показе, поэтому J/K двигали бы число, которого не видно; план TASQDEV-33.15 |
| `node_restore` | `restore` | full | карточка: r |
| `node_update` | `set` | full, core, agent | доска: s, e |
| `project_create` | `create project` | full, migration | нет: разовая операция с выводом, который надо читать; CLI по замыслу (docs/tui.md, «Чего в первой версии нет») |
| `project_delete` | `delete project` | full | нет: опасная разовая операция, требует `--force`; CLI по замыслу |
| `project_list` | `list projects` | full, agent, read-only, migration | панель проектов |
| `project_select` | — | full, agent | панель проектов: Enter |
| `project_update` | `update project` | full, agent | нет: переименование ключа двигает все dot-ID; её не делают вслепую; CLI по замыслу |
| `session_diff` | — | full, agent, read-only | нет: сводка между сеансами — текст для чтения, не экран; CLI |
| `tasq_burnup` | `burnup` | full, core, agent, read-only | нет: ряда и прогноза на экране нет; план TASQDEV-33.6 |
| `tasq_claim` | `claim` | full, core, agent | доска: c |
| `tasq_context` | `ctx` | full, agent, read-only | карточка |
| `tasq_dashboard` | `board` | full, core, agent, read-only | обзор |
| `tasq_export` | `export` | full, migration | нет: файловая операция; CLI по замыслу |
| `tasq_graph` | `dep graph` | full, core, agent, read-only | нет: mermaid-граф в TUI не рисуется по замыслу: списки блокеров карточка показывает разделами, сам граф остаётся в CLI |
| `tasq_history` | `history` | full, agent, read-only | нет: по замыслу: истории отведён раздел в карточке (пять последних переходов), а не экран со своей клавишей — второй список повторял бы то, что уже видно; полная история читается командой |
| `tasq_holdings` | `holders` | full, core, agent, read-only | держатели: j, k, Enter, Esc |
| `tasq_import` | `import` | full, migration | нет: файловая операция; CLI по замыслу |
| `tasq_init` | `init` | full, agent, migration | нет: создание базы и проекта; CLI по замыслу |
| `tasq_link` | `dep add` | full, core, agent | карточка: l |
| `tasq_next` | `next` | full, core, agent, read-only | что дальше: j, k, Enter, Esc |
| `tasq_release` | `release` | full, core, agent | доска: r |
| `tasq_renew` | `renew` | full, core, agent | карточка: R |
| `tasq_reserve` | `reserve` | full | нет: резервов с экрана нет; план TASQDEV-33.5 |
| `tasq_risk` | `risk` | full, core, read-only | нет: риска на экране нет; план TASQDEV-33.6 и TASQDEV-35.4 |
| `tasq_search` | `find` | full, agent, read-only | доска: / |
| `tasq_unlink` | `dep rm` | full, agent | карточка: L |
| `template_apply` | `template apply` | full | шаблоны: Enter под узлом курсора |
| `template_delete` | `template rm` | full | нет: по замыслу CLI: удаление шаблона — правка каталога процесса, а не работа с задачами; на экране шаблон выбирают и разворачивают, но не заводят и не удаляют |
| `template_list` | `template ls` | full | шаблоны |
| `template_save` | `template save` | full | нет: по замыслу CLI: шаблон приходит из каталога `templates/` или извне, а экран его только применяет |
| `tasq_stats` | `stat` | full, core, agent, read-only | нет: экран отдаёт свои счётчики флагом `--stats`, полный отчёт — в CLI |
| `comment_update` | `comment edit` | full | карточка: 1, 2, 3, 4, 5 |

## Аргументы операций с экраном

Тот же каталог, но глубже: клавиша может быть, идти в библиотеку и делать не то, что команда. У каждой операции с местом на экране каждый аргумент либо задаётся экраном, либо назван с причиной, почему нет; голый аргумент краснит сторож.

| операция | задаёт с экрана | не задаёт — почему |
| --- | --- | --- |
| `comment_add` | `content`, `project`, `ref` | `holder` — запись подписана именем `tui`: экран один, и выбирать автора в нём нечего |
| `comment_delete` | `id`, `project`, `restore` | `reason` — причина удаления не спрашивается: экран удаляет видимое, и вопрос «почему» превратил бы удаление в анкету |
| `comment_list` | `include_deleted`, `project`, `ref` | — |
| `comment_update` | `content`, `id`, `project` | `holder` — автор правки — `tui`, как и у добавления: сессию экрана подписывает он сам |
| `node_archive` | `project`, `ref`, `undo` | — |
| `node_create` | `description`, `due_date`, `estimated_hours`, `parent`, `priority`, `project`, `title` | `kind` — вид узла при создании не выбирается: экран заводит задачу, а эпик — это `add --kind epic`<br>`tags` — метки — способ отбора, а не поле формы; их ставят `set` после создания, когда строка уже есть<br>`weight` — вес — настройка расчёта прогресса, её меняют раз в жизни узла; лишнее поле в форме, которую заполняют часто |
| `node_delete` | `project`, `ref` | — |
| `node_get` | `project`, `ref` | — |
| `node_move` | `parent`, `project`, `ref` | `renumber` — экран берёт номер, какой даст библиотека: `--renumber` меняет адрес насильно, и на экране это была бы кнопка «сломай ссылки»<br>`to_project` — перенос в другой проект меняет ключ в адресе и вид узлов; с экрана он не делается — экран показывает один проект |
| `node_list` | `assignee`, `branch`, `exclude_done`, `include_archived`, `overdue`, `parent`, `project`, `status`, `tag` | `fields` — экран не JSON: выбор полей нужен, чтобы ответ агенту был короче, а не чтобы читать его глазами<br>`limit` — экран листает панель до конца, а не отдаёт срез списка<br>`offset` — то же, что `limit`: пейджинг — свойство ответа, а не вида<br>`exclude_projects` — экран показывает один проект за раз; исключение — про обзор по всей базе |
| `node_restore` | `project`, `ref` | — |
| `node_update` | `description`, `due_date`, `estimated_hours`, `priority`, `project`, `ref`, `status`, `title`, `worktree` | `assigned_to` — исполнителя с экрана не ставят: держатель — это аренда, а не поле; план TASQDEV-33.7<br>`description_locked` — замок описания — защита от чужих правок, её ставят осознанно и редко; CLI<br>`source_ref` — внешняя ссылка приходит из чужого трекера, а не с экрана<br>`tags` — метки правятся только `set`: в форме их нет, и молча стирать их при сохранении нельзя<br>`weight` — вес меняют раз в жизни узла; в форме места ему нет<br>`token` — аренда на экране берётся клавишей `c` и живёт в памяти экрана, а не в поле формы |
| `project_list` | — | — |
| `project_select` | `key` | — |
| `tasq_claim` | `project`, `ref` | `ttl` — экран берёт аренду часовым сроком и продлевает её `R`: вводить минуты в карточке — лишний шаг<br>`holder` — экран подписывает аренду постоянным `tui`: он один, и различать сессии в нём нечем<br>`reserve` — резервов ресурсов с экрана нет; план TASQDEV-33.14<br>`force` — принудительное завершение чужой аренды — действие, которое делают из CLI<br>`steal` — забрать живую аренду у другого держателя с экрана нельзя намеренно: это спор, а не кнопка<br>`checkpoint` — наследственная точка отсчёта приходит из CLI-сессии, у экрана её нет |
| `tasq_context` | `project`, `ref` | — |
| `tasq_dashboard` | `project` | `all` — сводка по всем проектам — отчёт для чтения; панель обзора показывает открытый проект, а обход проектов на экране был бы сменой проекта без ответа на вопрос |
| `tasq_holdings` | `project` | — |
| `tasq_link` | `from`, `project`, `to` | `kind` — экран ставит только «блокирует»: прочие виды связи заводят осознанно, и это данные, а не вид |
| `tasq_release` | `outcome`, `project`, `token` | `comment` — итог пишется в журнал одной строкой; развёрнутый комментарий человек пишет отдельно<br>`force` — принудительное завершение чужой аренды — из CLI: у экрана на руках только свои токены<br>`checkpoint` — точка отсчёта для следующей попытки — параметр CLI-сессии |
| `tasq_renew` | `project`, `token` | `ttl` — срок продления фиксирован экраном (те же часы, что и при взятии): поле молча меняло бы аренду |
| `tasq_search` | `query` | `project` — поиск идёт по всей базе намеренно: экран показывает все проекты, и ограничение одним отвечало бы «не найдено» на существующий узел |
| `activity_log` | — | `entity` — отбор по сущности — вопрос отчёта («сколько создано узлов»), а не экрана: в журнале человек смотрит на всё подряд<br>`action` — отбор по действию — то же: отчётный вопрос, экран показывает поток целиком<br>`limit` — предел задаёт экран (пятьдесят записей): сколько строк влезает в панель — не то, что человек выбирает нажатием<br>`project` — журнал показывает проект открытой доски: переключение проекта — команда панели проектов |
| `tasq_unlink` | `from`, `project`, `to` | `kind` — снимается то ребро, которое экран и ставит, — «блокирует»; прочие виды связи с экрана не видны |
| `tasq_next` | — | `branch` — отбор по ветке — решение о работе, а не вид доски; экран показывает все кандидаты проекта<br>`limit` — предел задаёт экран (десять строк) — число строк панели не то, что человек выбирает нажатием<br>`project` — панель показывает проект открытой доски: переключение проекта — команда панели проектов, а не вопрос этой панели |
| `template_apply` | `name`, `parent`, `values` | `project` — шаблон разворачивается в проект открытой доски: переключение проекта — команда панели проектов, а не свойство разворачивания |
| `template_list` | — | `project` — каталог показывает шаблоны проекта открытой доски и общие: обход всех проектов — отчётная команда, а не выбор шаблона |

## Что здесь не паритет

Флаги и возможности, которые есть у человека и которых нет у агента, перечислены в `cli_only` у каждой операции и в `CLI_ONLY` для команд без аналога в каталоге; причины — там же. Здесь сведено только то, что делается тремя способами из одного кода.
