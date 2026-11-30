# Инструменты MCP

Файл сгенерирован командой `tasq docs` из каталога самого сервера: имя, описание и схема берутся из того же кода, что отвечает на `tools/list`.

Всего инструментов: 48.

## Профили

| профиль | инструментов | бюджет, токенов | факт |
| --- | --- | --- | --- |
| `full` | 48 | 6000 | 5902 |
| `core` | 21 | 3000 | 2960 |
| `agent` | 29 | 4000 | 3708 |
| `read-only` | 18 | 2000 | 1992 |
| `migration` | 6 | 800 | 597 |

## Каталог

| инструмент | профили | токенов | обязательные аргументы | описание |
| --- | --- | --- | --- | --- |
| `tasq_init` | full, agent, migration | 102 | — | Initialise the tracker in the current directory and register a project |
| `project_create` | full, migration | 113 | `key`, `name` | Create another project in the same database |
| `project_list` | full, agent, read-only, migration | 60 | — | List projects with their node counts |
| `project_update` | full, agent | 146 | — | Rename a project or change its description and status |
| `project_delete` | full | 107 | — | Delete a project with all of its nodes, notes and history |
| `project_select` | full, agent | 84 | `key` | Switch this session to another project; every later call uses it |
| `node_create` | full, core, agent | 233 | `title` | Create a node; without parent it becomes a root epic |
| `node_get` | full, core, agent, read-only, migration | 100 | `ref` | One node with children, comments and the parent chain |
| `node_update` | full, core, agent | 279 | `ref` | Change node fields; only the given fields are touched |
| `node_list` | full, core, agent, read-only | 273 | — | List nodes in tree order with light fields |
| `node_move` | full, core | 151 | `ref` | Move a node under another parent; descendant dot-IDs change |
| `node_reorder` | full | 103 | `refs` | Set the order of siblings |
| `node_archive` | full, agent | 109 | `ref` | Archive or unarchive a subtree; nothing is deleted |
| `node_delete` | full, core | 97 | `ref` | Soft-delete a todo node; history stays in the database |
| `node_restore` | full | 92 | `ref` | Bring back a soft-deleted node |
| `tasq_context` | full, agent, read-only | 101 | `ref` | Context chain to the node; procedure in tasq://skill/workflow |
| `tasq_next` | full, core, agent, read-only | 111 | — | What to work on next, with the reason for the choice |
| `tasq_claim` | full, core, agent | 205 | `ref` | Take an expiring lease on a node; returns the token for renew and release |
| `tasq_renew` | full, core, agent | 114 | `token` | Extend a lease before it expires |
| `tasq_release` | full, core, agent | 166 | `token` | Close a lease: released, failed or completed |
| `tasq_reserve` | full | 163 | `token` | Add or drop resources on a live lease: paths, globs and logical keys |
| `tasq_holdings` | full, core, agent, read-only | 79 | — | Live leases and the resources they hold |
| `tasq_link` | full, core, agent | 139 | `from`, `to` | Link two nodes; blocks means from waits for to |
| `tasq_unlink` | full, agent | 124 | `from`, `to` | Remove a link between two nodes |
| `tasq_graph` | full, core, agent, read-only | 135 | `ref` | Neighbourhood of a node: waits for, unblocks, transitive blockers, Mermaid |
| `comment_add` | full, core, agent | 123 | `content`, `ref` | Add a comment to a node: a thread that survives sessions |
| `comment_list` | full, core, agent, read-only | 106 | `ref` | Comments of a node in chronological order |
| `comment_delete` | full | 124 | `id` | Soft-delete a comment, or restore it with restore=true |
| `comment_update` | full | 120 | `content`, `id` | Edit a comment's text; the date stays |
| `note_save` | full | 162 | — | Create or update a note: decision, context, meeting, blocker, release |
| `note_list` | full, agent, read-only | 114 | — | Notes of the project, newest first |
| `note_search` | full, agent, read-only | 88 | `query` | Search notes by keyword |
| `note_delete` | full | 88 | `id` | Delete a note |
| `template_save` | full | 134 | `name`, `tree` | Create or replace a template: a node tree with {variable} placeholders |
| `template_list` | full | 95 | — | List templates with their variables. Without a project, every template in the database is listed with its project key; global templates have no project. |
| `template_apply` | full | 122 | `name` | Create nodes from a template under a parent |
| `template_delete` | full | 88 | `name` | Delete a template |
| `activity_log` | full, core, agent, read-only | 121 | — | Recent changes: what happened and when |
| `session_diff` | full, agent, read-only | 100 | `since` | What changed since a timestamp: counts by action plus recent records |
| `node_batch_update` | full, core | 134 | `refs`, `status` | Move several nodes to one status; failures are reported per node |
| `tasq_history` | full, agent, read-only | 101 | `ref` | Status history of a node: when it changed, why, and who |
| `tasq_search` | full, agent, read-only | 106 | `query` | Full-text search across nodes and notes; without a project it searches every project |
| `tasq_dashboard` | full, core, agent, read-only | 104 | — | One-call overview: board, live leases, next candidates, at-risk nodes |
| `tasq_stats` | full, core, agent, read-only | 68 | — | Usage of this tracker: calls, timings, failures, retries |
| `tasq_burnup` | full, core, agent, read-only | 141 | — | Burn-up series and forecast by count, points or hours |
| `tasq_risk` | full, core, read-only | 97 | — | Nodes that fall behind their own due date |
| `tasq_export` | full, migration | 92 | — | Export the project as JSON with a checksum |
| `tasq_import` | full, migration | 131 | `document` | Import an export document, from tasq or from saga-mcp |
