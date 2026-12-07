//! Единое объявление операций MCP — и единственное место, где описана их поверхность.
//!
//! Зачем это здесь. Каталог инструментов был описан руками в `mcp/tools.rs` (схемы аргументов,
//! 621 строка) и отдельно в документации, а команды CLI — третьим описанием, в `main.rs`. Три
//! копии одного контракта расходятся: `tags` и `metadata` появились в CLI раньше, чем в MCP, и
//! разошлись на сутки. Теперь схема на проводе, `docs/mcp-tools.md` и бюджет токенов строятся из
//! этой таблицы, а сторож в `src/surface_checks.rs` сверяет её с деревом команд CLI.
//!
//! Чего здесь нет и почему. Команда CLI описывается в `main.rs` и остаётся там: clap строит разбор
//! аргументов на этапе компиляции, и «сгенерировать clap из таблицы» означало бы переписать все
//! команды на builder ради того же результата. Вместо этого между ними стоит сторож, и он
//! двусторонний: каждая команда CLI обязана быть названа в `cli` у какой-то операции либо в
//! `CLI_ONLY` с причиной, а каждый флаг команды — объявлен аргументом либо в `cli_only` операции.
//! Новый флаг или новая команда без объявления краснеют — это и есть то, что не работало.
//!
//! Третья поверхность — экран. До TASQDEV-33.1 она описывалась клавишами только в `tui/model.rs`,
//! из-за чего никто не знал, что из 48 операций с экрана делаются 15: разрыв не измерялся, а
//! значит и не рос под контролем. Теперь у операции объявлено `tui` (экран и клавиши) либо причина
//! отсутствия в `TUI_ABSENT`, сторож сверяет названную клавишу с моделью, а `docs/parity.md`
//! печатает таблицу — число доступных с экрана становится фактом, а не оценкой.

/// Как аргумент инструмента называется в командной строке.
#[derive(Debug, Clone, Copy)]
pub enum CliName {
    /// Имя совпадает (`limit` ↔ `--limit`).
    Same,
    /// В CLI флаг называется иначе: у агента аргумент называет смысл, у человека флаг — действие.
    Renamed(&'static str),
    /// Аналога в CLI нет; причина — в `Operation::args_mcp_only` либо в `cli_only` команды.
    None,
}

/// Тип аргумента в схеме MCP. Ровно те, что встречаются в каталоге: строка, целое, число,
/// флаг, список строк, свободный объект и перечисление.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Str,
    Int,
    Number,
    Bool,
    StrList,
    Object,
    /// Замкнутый набор значений; в схеме едет как `enum`.
    Choice(&'static [&'static str]),
}

impl Kind {
    /// Имя типа JSON Schema.
    pub fn json_type(self) -> &'static str {
        match self {
            Kind::Str | Kind::Choice(_) => "string",
            Kind::Int => "integer",
            Kind::Number => "number",
            Kind::Bool => "boolean",
            Kind::StrList => "array",
            Kind::Object => "object",
        }
    }
}

/// Один аргумент вызова.
#[derive(Debug, Clone, Copy)]
pub struct Arg {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
    pub description: &'static str,
    pub cli: CliName,
}

/// Операция: инструмент MCP и (если есть) команда CLI, которая делает то же самое.
#[derive(Debug, Clone, Copy)]
pub struct Operation {
    /// Имя инструмента в `tools/list`.
    pub tool: &'static str,
    /// Описание для модели: что делает и когда этим пользоваться.
    pub summary: &'static str,
    pub args: &'static [Arg],
    /// Возможности CLI, которых у агента нет, — с причиной на каждую.
    ///
    /// Список, а не флаг «эта операция неполная»: флаг скрыл бы следующую разницу, а запись
    /// с причиной отвечает на вопрос «почему у человека это есть, а у меня нет» без чтения кода.
    pub cli_only: &'static [(&'static str, &'static str)],
    /// Ничего не меняет — профиль `read-only` такой инструмент отдаёт.
    pub read_only: bool,
    /// Может удалить или переместить данные.
    pub destructive: bool,
    /// Повторный вызов с теми же аргументами даёт то же состояние.
    pub idempotent: bool,
    /// Путь команды CLI (`"add"`, `"dep add"`) или `None` — операция есть только в MCP.
    pub cli: Option<&'static str>,
    /// Где операция доступна в TUI: экран и клавиши в форме `"доска: c"`, `"карточка"`,
    /// `"панель проектов: Enter"`. `None` — с экрана не делается, и тогда причина обязана
    /// лежать в `TUI_ABSENT`.
    ///
    /// Поле нужно, чтобы четвёртая поверхность не выпала из объявления: CLI и MCP сведены в
    /// одну таблицу именно потому, что `tags` и `metadata` появились в CLI на сутки раньше, а
    /// TUI до сих пор описывался клавишами в одном только `model.rs`. Сторож в
    /// `surface_checks.rs` сверяет эту строку с моделью: названная клавиша обязана
    /// разбираться `model::intent` на названном экране, иначе декларация врёт.
    pub tui: Option<&'static str>,
}
/// Все операции каталога.
pub const OPERATIONS: &[Operation] = &[
    Operation {
        tool: "activity_log",
        summary: "Recent changes: what happened and when",
        args: &[
            Arg {
                name: "action",
                kind: Kind::Str,
                required: false,
                description: "Only this action",
                cli: CliName::Same,
            },
            Arg {
                name: "entity",
                kind: Kind::Str,
                required: false,
                // Без этого фильтра `create` у узла и у комментария неотличимы, и подсчёт
                // «сколько создано» завышен вдвое — это и было исходной жалобой.
                description: "Only this entity, e.g. node or comment",
                cli: CliName::Same,
            },
            Arg {
                name: "limit",
                kind: Kind::Int,
                required: false,
                description: "How many records",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("log"),
        tui: Some("журнал: j, k, f, Esc"),
    },
    Operation {
        tool: "comment_add",
        summary: "Add a comment to a node: a thread that survives sessions",
        args: &[
            Arg {
                name: "content",
                kind: Kind::Str,
                required: true,
                description: "Comment text",
                cli: CliName::Same,
            },
            Arg {
                name: "holder",
                kind: Kind::Str,
                required: false,
                description: "Author name",
                cli: CliName::Renamed("author"),
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "Target node",
                cli: CliName::Renamed("reference"),
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: false,
        cli: Some("comment add"),
        tui: Some("карточка: m, Insert"),
    },
    Operation {
        tool: "comment_delete",
        summary: "Soft-delete a comment, or restore it with restore=true",
        args: &[
            Arg {
                name: "id",
                kind: Kind::Int,
                required: true,
                description: "Comment id",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "reason",
                kind: Kind::Str,
                required: false,
                description: "Why it is removed",
                cli: CliName::Same,
            },
            Arg {
                name: "restore",
                kind: Kind::Bool,
                required: false,
                description: "Bring it back instead",
                cli: CliName::None,
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: true,
        idempotent: true,
        cli: Some("comment rm"),
        // Цифра называется не здесь: она же открывает правку, и `comment_update` объявляет её
        // своим. Удаление начинается с `x`, и это единственная клавиша, которой оно своё.
        tui: Some("карточка: x"),
    },
    Operation {
        tool: "comment_list",
        summary: "Comments of a node in chronological order",
        args: &[
            Arg {
                name: "include_deleted",
                kind: Kind::Bool,
                required: false,
                description: "Show removed ones",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "Target node",
                cli: CliName::Renamed("reference"),
            },
        ],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("comment ls"),
        tui: Some("карточка"),
    },
    Operation {
        tool: "node_archive",
        summary: "Archive or unarchive a subtree; nothing is deleted",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "Subtree root",
                cli: CliName::Renamed("reference"),
            },
            Arg {
                name: "undo",
                kind: Kind::Bool,
                required: false,
                description: "Unarchive instead",
                cli: CliName::Same,
            },
        ],
        cli_only: &[
            (
                "dry_run",
                "предпросмотр массового архива — решение человека",
            ),
            (
                "status",
                "массовый архив по статусу: агент архивирует узлы по одному",
            ),
        ],
        read_only: false,
        destructive: false,
        idempotent: true,
        cli: Some("archive"),
        tui: Some("карточка: A"),
    },
    Operation {
        tool: "node_batch_update",
        summary: "Move several nodes to one status; failures are reported per node",
        args: &[
            Arg {
                name: "force",
                kind: Kind::Bool,
                required: false,
                description: "Allow guarded transitions",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "refs",
                kind: Kind::StrList,
                required: true,
                description: "Nodes to update",
                cli: CliName::Same,
            },
            Arg {
                name: "status",
                kind: Kind::Str,
                required: true,
                description: "Target status",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: false,
        cli: Some("bulk set"),
        tui: None,
    },
    Operation {
        tool: "node_create",
        summary: "Create a node; without parent it becomes a root epic",
        args: &[
            Arg {
                name: "description",
                kind: Kind::Str,
                required: false,
                description: "The specification",
                cli: CliName::Renamed("desc"),
            },
            Arg {
                name: "due_date",
                kind: Kind::Str,
                required: false,
                description: "YYYY-MM-DD",
                cli: CliName::Renamed("due"),
            },
            Arg {
                name: "estimated_hours",
                kind: Kind::Number,
                required: false,
                description: "Estimate in hours",
                cli: CliName::Renamed("estimate"),
            },
            Arg {
                name: "kind",
                kind: Kind::Choice(&["epic", "task", "subtask", "micro"]),
                required: false,
                description: "",
                cli: CliName::Same,
            },
            Arg {
                name: "parent",
                kind: Kind::Str,
                required: false,
                description: "Parent: dot-ID, path or #id",
                cli: CliName::Same,
            },
            Arg {
                name: "priority",
                kind: Kind::Choice(&["low", "medium", "high", "critical"]),
                required: false,
                description: "",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "tags",
                kind: Kind::StrList,
                required: false,
                description: "Labels (a set)",
                cli: CliName::Renamed("tag"),
            },
            Arg {
                name: "title",
                kind: Kind::Str,
                required: true,
                description: "Node title",
                cli: CliName::Same,
            },
            Arg {
                name: "weight",
                kind: Kind::Number,
                required: false,
                description: "Points for burn-up, default 1",
                cli: CliName::Same,
            },
        ],
        cli_only: &[
            (
                "branch",
                "ветка проставляется из git при заведении; инструменту она не нужна",
            ),
            (
                "no_branch",
                "отказ от автозаполнения — решение человека: агент работает в той ветке, где запущен",
            ),
            (
                "source",
                "внешняя ссылка при создании: MCP добавляет узлы без внешних ссылок",
            ),
            (
                "worktree",
                "путь дерева знает человек: агент работает в том дереве, где запущен (у node_update \
                 аргумент есть — путь меняется позже, осознанно)",
            ),
        ],
        read_only: false,
        destructive: false,
        idempotent: false,
        cli: Some("add"),
        tui: Some("доска: a, Insert"),
    },
    Operation {
        tool: "node_delete",
        summary: "Soft-delete a todo node; history stays in the database",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "Node to remove",
                cli: CliName::Renamed("reference"),
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: true,
        idempotent: true,
        cli: Some("rm"),
        tui: Some("карточка: d"),
    },
    Operation {
        tool: "node_get",
        summary: "One node with children, comments and the parent chain",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "dot-ID, path or #id",
                cli: CliName::Renamed("reference"),
            },
        ],
        cli_only: &[(
            "tree",
            "дерево поддерева — удобство экрана; агент берёт `node_list` с parent",
        )],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("show"),
        tui: Some("доска: Enter"),
    },
    Operation {
        tool: "node_list",
        summary: "List nodes in tree order with light fields",
        args: &[
            Arg {
                name: "assignee",
                kind: Kind::Str,
                required: false,
                description: "Filter by assignee",
                cli: CliName::Same,
            },
            Arg {
                name: "branch",
                kind: Kind::Str,
                required: false,
                description: "Only nodes of this git branch",
                cli: CliName::Same,
            },
            Arg {
                name: "exclude_done",
                kind: Kind::Bool,
                required: false,
                description: "Hide nodes closed as done",
                cli: CliName::Renamed("no_done"),
            },
            Arg {
                name: "exclude_projects",
                kind: Kind::StrList,
                required: false,
                description: "Projects to leave out",
                cli: CliName::Renamed("except_project"),
            },
            Arg {
                name: "fields",
                kind: Kind::StrList,
                required: false,
                description: "Return only these fields (dot_id, title, status, ...)",
                cli: CliName::Same,
            },
            Arg {
                name: "include_archived",
                kind: Kind::Bool,
                required: false,
                description: "Show archived too",
                cli: CliName::Renamed("archived"),
            },
            Arg {
                name: "limit",
                kind: Kind::Int,
                required: false,
                description: "Max rows",
                cli: CliName::Same,
            },
            Arg {
                name: "offset",
                kind: Kind::Int,
                required: false,
                description: "Skip this many rows",
                cli: CliName::Same,
            },
            Arg {
                name: "overdue",
                kind: Kind::Bool,
                required: false,
                description: "Only overdue nodes",
                cli: CliName::Same,
            },
            Arg {
                name: "parent",
                kind: Kind::Str,
                required: false,
                description: "Only this subtree",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "status",
                kind: Kind::Str,
                required: false,
                description: "Filter by effective status",
                cli: CliName::Same,
            },
            Arg {
                name: "tag",
                kind: Kind::Str,
                required: false,
                description: "Only this tag (exact)",
                cli: CliName::Same,
            },
        ],
        // Предел схемы — двенадцать параметров, и `node_list` упирался в него до этой задачи.
        // Поэтому флаг есть в CLI и на экране, а в схеме объявлен отказом: агент восстанавливает
        // узел по адресу (`node_restore`), а список следов ему нужен реже, чем стоит бюджет.
        cli_only: &[(
            "deleted",
            "предел схемы в двенадцать параметров; удалённое агент видит через node_restore, а флаг остаётся в CLI и на доске",
        )],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("ls"),
        tui: Some("доска"),
    },
    Operation {
        tool: "node_move",
        summary: "Move a node under another parent; descendant dot-IDs change",
        args: &[
            Arg {
                name: "parent",
                kind: Kind::Str,
                required: false,
                description: "New parent; omit for root",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "Node to move",
                cli: CliName::Renamed("reference"),
            },
            Arg {
                name: "renumber",
                kind: Kind::Bool,
                required: false,
                description: "Take the next free number",
                cli: CliName::Same,
            },
            Arg {
                name: "to_project",
                kind: Kind::Str,
                required: false,
                description: "Move into this project; the dot-ID is rebuilt",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: true,
        cli: Some("mv"),
        tui: Some("карточка: p"),
    },
    Operation {
        tool: "node_reorder",
        summary: "Set the order of siblings",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "refs",
                kind: Kind::StrList,
                required: true,
                description: "Siblings in the wanted order",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: true,
        cli: None,
        tui: None,
    },
    Operation {
        tool: "node_restore",
        summary: "Bring back a soft-deleted node",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "Removed node",
                cli: CliName::Renamed("reference"),
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: true,
        cli: Some("restore"),
        tui: Some("карточка: r"),
    },
    Operation {
        tool: "node_update",
        summary: "Change node fields; only the given fields are touched",
        args: &[
            Arg {
                name: "assigned_to",
                kind: Kind::Str,
                required: false,
                description: "Who works on it",
                cli: CliName::Renamed("assignee"),
            },
            Arg {
                name: "description",
                kind: Kind::Str,
                required: false,
                description: "New specification",
                cli: CliName::Renamed("desc"),
            },
            Arg {
                name: "description_locked",
                kind: Kind::Bool,
                required: false,
                description: "Freeze the description",
                cli: CliName::None,
            },
            Arg {
                name: "due_date",
                kind: Kind::Str,
                required: false,
                description: "YYYY-MM-DD",
                cli: CliName::Renamed("due"),
            },
            Arg {
                name: "priority",
                kind: Kind::Choice(&["low", "medium", "high", "critical"]),
                required: false,
                description: "",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "dot-ID, path or #id",
                cli: CliName::Renamed("reference"),
            },
            Arg {
                name: "status",
                kind: Kind::Str,
                required: false,
                description: "Target status",
                cli: CliName::Same,
            },
            Arg {
                name: "source_ref",
                kind: Kind::Str,
                required: false,
                description: "Identifier in an outside tracker",
                cli: CliName::Same,
            },
            Arg {
                name: "worktree",
                kind: Kind::Str,
                required: false,
                description: "Worktree path",
                cli: CliName::Same,
            },
            Arg {
                name: "estimated_hours",
                kind: Kind::Number,
                required: false,
                description: "Estimate in hours",
                cli: CliName::Renamed("hours"),
            },
            Arg {
                name: "tags",
                kind: Kind::StrList,
                required: false,
                description: "Replace the tag set",
                cli: CliName::Same,
            },
            Arg {
                name: "token",
                kind: Kind::Str,
                required: false,
                // Без этого аргумента путь claim → in_progress не собирается: библиотека требует
                // живую аренду именно этого узла, а агент по опубликованной схеме не знал, что её
                // надо передать. Отказ LEASE_REQUIRED приходил уже после вызова claim.
                description: "Lease token; required for in_progress",
                cli: CliName::Same,
            },
            Arg {
                name: "weight",
                kind: Kind::Number,
                required: false,
                description: "Points for burn-up",
                cli: CliName::Same,
            },
            Arg {
                name: "title",
                kind: Kind::Str,
                required: false,
                description: "New title",
                cli: CliName::Same,
            },
        ],
        cli_only: &[
            ("no_branch", "снятие ветки: см. branch"),
            (
                "branch",
                "ветку ставит git при заведении (CLI видит рабочий каталог); агенту менять её нечем",
            ),
            (
                "lock_desc",
                "замок описания — настройка человека: в CLI это два флага, агенту он не нужен",
            ),
            ("unlock_desc", "снятие замка: см. lock_desc"),
            (
                "force",
                "обход защиты описания — действие человека: агент получает отказ и просит снять замок",
            ),
            (
                "meta",
                "свободные поля из CLI задаются парами key=value; в MCP их нет намеренно",
            ),
            ("meta_remove", "снятие свободных полей: см. meta"),
            (
                "tag",
                "добавление одной метки: MCP заменяет набор целиком (`tags`)",
            ),
            ("untag", "снятие одной метки: см. tag"),
        ],
        read_only: false,
        destructive: false,
        idempotent: true,
        cli: Some("set"),
        tui: Some("доска: s, e"),
    },
    Operation {
        tool: "project_create",
        // Описания проекта здесь НЕТ намеренно: `project::create` его не принимает, у
        // `tasq create project` такого флага нет, а в базе оно пусто у всех четырёх проектов.
        // Аргумент, который обработчик не читает, — это обещание, которое теряет значение молча;
        // задать описание можно через `project update`, и там оно работает.
        summary: "Create another project in the same database",
        args: &[
            Arg {
                name: "key",
                kind: Kind::Str,
                required: true,
                description: "Unique key, A-Z and 0-9",
                cli: CliName::Same,
            },
            Arg {
                name: "name",
                kind: Kind::Str,
                required: true,
                description: "Project name",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: false,
        cli: Some("create project"),
        tui: None,
    },
    Operation {
        tool: "project_delete",
        summary: "Delete a project with all of its nodes, comments and history",
        args: &[
            Arg {
                name: "force",
                kind: Kind::Bool,
                required: false,
                description: "Delete even if it still has live nodes or is the last one",
                cli: CliName::Same,
            },
            Arg {
                name: "key",
                kind: Kind::Str,
                required: false,
                description: "Project to delete (default: this session's)",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("delete project"),
        tui: None,
    },
    Operation {
        tool: "project_list",
        summary: "List projects with their node counts",
        args: &[],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("list projects"),
        tui: Some("панель проектов"),
    },
    Operation {
        tool: "project_select",
        summary: "Switch this session to another project; every later call uses it",
        args: &[Arg {
            name: "key",
            kind: Kind::Str,
            required: true,
            description: "Project key to work in",
            cli: CliName::Same,
        }],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: false,
        cli: None,
        tui: Some("панель проектов: Enter"),
    },
    Operation {
        tool: "project_update",
        summary: "Rename a project or change its description and status",
        args: &[
            Arg {
                name: "description",
                kind: Kind::Str,
                required: false,
                description: "New description",
                cli: CliName::Same,
            },
            Arg {
                name: "key",
                kind: Kind::Str,
                required: false,
                description: "Project to change (default: this session's)",
                cli: CliName::Same,
            },
            Arg {
                name: "name",
                kind: Kind::Str,
                required: false,
                description: "New name",
                cli: CliName::Same,
            },
            Arg {
                name: "new_key",
                kind: Kind::Str,
                required: false,
                description: "New key; every dot-ID of the project changes",
                cli: CliName::Same,
            },
            Arg {
                name: "status",
                kind: Kind::Choice(&["active", "on_hold", "completed", "archived"]),
                required: false,
                description: "",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: true,
        cli: Some("update project"),
        tui: None,
    },
    Operation {
        tool: "session_diff",
        summary: "What changed since a timestamp: counts by action plus recent records",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "since",
                kind: Kind::Str,
                required: true,
                description: "ISO-8601 timestamp",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: None,
        tui: None,
    },
    Operation {
        tool: "tasq_burnup",
        summary: "Burn-up series and forecast by count, points or hours",
        args: &[
            Arg {
                name: "ascii",
                kind: Kind::Bool,
                required: false,
                description: "Include an ASCII chart",
                cli: CliName::Same,
            },
            Arg {
                name: "metric",
                kind: Kind::Choice(&["count", "points", "hours"]),
                required: false,
                description: "",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "since",
                kind: Kind::Str,
                required: false,
                description: "YYYY-MM-DD",
                cli: CliName::Same,
            },
            Arg {
                name: "until",
                kind: Kind::Str,
                required: false,
                description: "YYYY-MM-DD",
                cli: CliName::Same,
            },
        ],
        cli_only: &[
            ("snapshot", "снимок дня — служебная операция расписания"),
            (
                "width",
                "ширина ASCII-графика нужна экрану, а не ответу инструмента",
            ),
        ],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("burnup"),
        tui: None,
    },
    Operation {
        tool: "tasq_claim",
        summary: "Take an expiring lease on a node; returns the token for renew and release",
        args: &[
            Arg {
                name: "checkpoint",
                kind: Kind::Str,
                required: false,
                description: "Note for the next holder",
                cli: CliName::Same,
            },
            Arg {
                name: "force",
                kind: Kind::Bool,
                required: false,
                description: "Claim despite blockers",
                cli: CliName::Same,
            },
            Arg {
                name: "holder",
                kind: Kind::Str,
                required: false,
                description: "Agent name",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "Node to claim",
                cli: CliName::Renamed("reference"),
            },
            Arg {
                name: "reserve",
                kind: Kind::StrList,
                required: false,
                description: "Resources to reserve with the lease",
                cli: CliName::Same,
            },
            Arg {
                name: "steal",
                kind: Kind::Bool,
                required: false,
                description: "Take over a live lease",
                cli: CliName::Same,
            },
            Arg {
                name: "ttl",
                kind: Kind::Int,
                required: false,
                // Дефолт назван в описании намеренно: агент, не видящий числа, не может решить,
                // хватит ли ему времени, и узнаёт об истечении только по отказу.
                description: "Seconds, default 3600, 60..28800",
                cli: CliName::Same,
            },
        ],
        cli_only: &[
            (
                "reserve_glob",
                "в MCP резервы перечисляются одним списком с префиксом",
            ),
            ("reserve_logical", "см. reserve_glob"),
            (
                "shared",
                "совместные резервы агенту не нужны: он работает один в сеансе",
            ),
        ],
        read_only: false,
        destructive: false,
        idempotent: false,
        cli: Some("claim"),
        tui: Some("доска: c"),
    },
    Operation {
        tool: "tasq_context",
        // Ссылка на ресурс в описании инструмента: модель узнаёт о процедуре из того же
        // `tools/list`, который и так читает. Без неё ресурс существует, но о нём никто
        // не узнает — ровно тот же класс, что необъявленный аргумент.
        summary: "Context chain to the node; procedure in tasq://skill/workflow",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "Target node",
                cli: CliName::Renamed("reference"),
            },
        ],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("ctx"),
        tui: Some("карточка"),
    },
    Operation {
        tool: "tasq_dashboard",
        summary: "One-call overview: board, live leases, next candidates, at-risk nodes",
        args: &[
            Arg {
                name: "all",
                kind: Kind::Bool,
                required: false,
                description: "One section per project instead of a single project",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("board"),
        tui: Some("обзор"),
    },
    Operation {
        tool: "tasq_export",
        summary: "Export the project as JSON with a checksum",
        args: &[
            Arg {
                name: "include_deleted",
                kind: Kind::Bool,
                required: false,
                description: "Keep removed nodes",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
        ],
        cli_only: &[
            ("all", "дамп всей базы — путь переезда, а не работа агента"),
            ("format", "агент получает JSON; YAML нужен человеку"),
            ("out", "файл пишет человек; инструмент возвращает документ"),
        ],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("export"),
        tui: None,
    },
    Operation {
        tool: "tasq_graph",
        summary: "Neighbourhood of a node: waits for, unblocks, transitive blockers, Mermaid",
        args: &[
            Arg {
                name: "depth",
                kind: Kind::Int,
                required: false,
                description: "How deep to walk blockers",
                cli: CliName::Same,
            },
            Arg {
                name: "mermaid",
                kind: Kind::Bool,
                required: false,
                description: "Include a Mermaid diagram",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "Node to inspect",
                cli: CliName::Renamed("reference"),
            },
        ],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("dep graph"),
        tui: None,
    },
    Operation {
        tool: "tasq_history",
        summary: "Status history of a node: when it changed, why, and who",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "ref",
                kind: Kind::Str,
                required: true,
                description: "Target node",
                cli: CliName::Renamed("reference"),
            },
        ],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("history"),
        tui: None,
    },
    Operation {
        tool: "tasq_holdings",
        summary: "Live leases and the resources they hold",
        args: &[Arg {
            name: "project",
            kind: Kind::Str,
            required: false,
            description: "Project key; default: session",
            cli: CliName::Same,
        }],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("holders"),
        tui: Some("держатели: j, k, Enter, Esc"),
    },
    Operation {
        tool: "tasq_import",
        summary: "Import an export document, from tasq or from saga-mcp",
        args: &[
            Arg {
                name: "document",
                kind: Kind::Object,
                required: true,
                description: "Export payload",
                cli: CliName::None,
            },
            Arg {
                name: "from_saga",
                kind: Kind::Bool,
                required: false,
                description: "Read a saga tracker_export",
                cli: CliName::Same,
            },
            Arg {
                name: "mode",
                kind: Kind::Choice(&["merge", "replace"]),
                required: false,
                description: "",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
        ],
        cli_only: &[
            ("dry_run", "предпросмотр заливки — решение человека"),
            ("file", "документ передаётся телом вызова (`document`)"),
        ],
        read_only: false,
        destructive: false,
        idempotent: false,
        cli: Some("import"),
        tui: None,
    },
    Operation {
        tool: "tasq_init",
        summary: "Initialise the tracker in the current directory and register a project",
        args: &[
            Arg {
                name: "key",
                kind: Kind::Str,
                required: false,
                description: "Project key for dot-IDs, A-Z and 0-9",
                cli: CliName::Same,
            },
            Arg {
                name: "name",
                kind: Kind::Str,
                required: false,
                description: "Project name",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: false,
        cli: Some("init"),
        tui: None,
    },
    Operation {
        tool: "tasq_link",
        summary: "Link two nodes; blocks means from waits for to",
        args: &[
            Arg {
                name: "from",
                kind: Kind::Str,
                required: true,
                description: "The node that waits",
                cli: CliName::Same,
            },
            Arg {
                name: "kind",
                kind: Kind::Choice(&[
                    "blocks",
                    "related",
                    "duplicates",
                    "discovered_from",
                    "split_from",
                ]),
                required: false,
                description: "",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "to",
                kind: Kind::Str,
                required: true,
                description: "The node it waits for",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: false,
        cli: Some("dep add"),
        tui: Some("карточка: l"),
    },
    Operation {
        tool: "tasq_next",
        summary: "What to work on next, with the reason for the choice",
        args: &[
            Arg {
                name: "branch",
                kind: Kind::Str,
                required: false,
                description: "Only nodes of this git branch",
                cli: CliName::Same,
            },
            Arg {
                name: "limit",
                kind: Kind::Int,
                required: false,
                description: "How many candidates",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("next"),
        tui: Some("что дальше: j, k, Enter, Esc"),
    },
    Operation {
        tool: "tasq_release",
        summary: "Close a lease: released, failed or completed",
        args: &[
            Arg {
                name: "comment",
                kind: Kind::Str,
                required: false,
                // Итог пишется тем же вызовом, что и закрытие: отдельный `comment_add` после
                // закрытия забывается, и итога нет нигде, а узел уже закрыт.
                description: "Result of the work, written to the comment journal as the holder",
                cli: CliName::Same,
            },
            Arg {
                name: "checkpoint",
                kind: Kind::Str,
                required: false,
                description: "Note for the next holder",
                cli: CliName::Same,
            },
            Arg {
                name: "force",
                kind: Kind::Bool,
                required: false,
                description: "Finish despite open children",
                cli: CliName::Same,
            },
            Arg {
                name: "outcome",
                kind: Kind::Choice(&["released", "failed", "completed"]),
                required: false,
                // Без описания поле выглядело необязательным украшением, и агент закрывал задачу
                // через `node_update`, оставляя аренду висеть до истечения: в базе это
                // `end_reason = 'expired'` на уже закрытом узле, а доска показывала работу,
                // которой нет. Предел в 80 символов не даёт объяснить это здесь — объяснение в
                // `skills/workflow.md`, а тут назван главный случай и цена умолчания.
                description: "completed closes; failed cancels; released (default) reopens, resets progress",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Lease project; optional, must match the lease if given",
                cli: CliName::Same,
            },
            Arg {
                name: "token",
                kind: Kind::Str,
                required: true,
                description: "Lease token",
                cli: CliName::Same,
            },
        ],
        cli_only: &[(
            "token",
            "MCP берёт аренду из сеанса, токен вручную не передаётся",
        )],
        read_only: false,
        destructive: false,
        idempotent: true,
        cli: Some("release"),
        tui: Some("доска: r"),
    },
    Operation {
        tool: "tasq_renew",
        summary: "Extend a lease before it expires",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Lease project; optional, must match the lease if given",
                cli: CliName::Same,
            },
            Arg {
                name: "token",
                kind: Kind::Str,
                required: true,
                description: "Lease token",
                cli: CliName::Same,
            },
            Arg {
                name: "ttl",
                kind: Kind::Int,
                required: false,
                description: "New TTL in seconds",
                cli: CliName::Same,
            },
        ],
        cli_only: &[(
            "token",
            "MCP берёт аренду из сеанса, токен вручную не передаётся",
        )],
        read_only: false,
        destructive: false,
        idempotent: true,
        cli: Some("renew"),
        tui: Some("карточка: R"),
    },
    Operation {
        tool: "tasq_reserve",
        summary: "Add or drop resources on a live lease: paths, globs and logical keys",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Lease project; optional, must match the lease if given",
                cli: CliName::Same,
            },
            Arg {
                name: "remove",
                kind: Kind::StrList,
                required: false,
                description: "Resource values to release",
                cli: CliName::None,
            },
            Arg {
                name: "reserve",
                kind: Kind::StrList,
                required: false,
                description: "path:src/api, glob:src/**/*.rs, port:8080",
                cli: CliName::None,
            },
            Arg {
                name: "token",
                kind: Kind::Str,
                required: true,
                description: "Lease token",
                cli: CliName::Same,
            },
        ],
        cli_only: &[
            ("glob", "в MCP один список `reserve` с префиксом вида"),
            ("logical", "см. glob"),
            ("path", "см. glob"),
            ("shared", "совместные резервы агенту не нужны"),
            (
                "token",
                "MCP берёт аренду из сеанса, токен вручную не передаётся",
            ),
        ],
        read_only: false,
        destructive: false,
        idempotent: true,
        cli: Some("reserve"),
        tui: None,
    },
    Operation {
        tool: "tasq_risk",
        summary: "Nodes that fall behind their own due date",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "threshold",
                kind: Kind::Number,
                required: false,
                description: "Allowed lag, 0..1",
                cli: CliName::Same,
            },
        ],
        cli_only: &[(
            // Имя — с провода и в форме MCP (`-` → `_`), как его и сравнивает сторож поверхностей.
            "stale_days",
            "окно застоя задаёт человек: агенту хватает семи дней по умолчанию, а лишний \
             аргумент стоит токенов в профиле core, где запас три токена",
        )],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("risk"),
        tui: None,
    },
    Operation {
        tool: "tasq_search",
        summary: "Full-text search across nodes and comments; without a project it searches every project",
        args: &[
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "query",
                kind: Kind::Str,
                required: true,
                description: "Words or an FTS query",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("find"),
        tui: Some("доска: /"),
    },
    Operation {
        tool: "tasq_unlink",
        summary: "Remove a link between two nodes",
        args: &[
            Arg {
                name: "from",
                kind: Kind::Str,
                required: true,
                description: "Source node",
                cli: CliName::Same,
            },
            Arg {
                name: "kind",
                kind: Kind::Str,
                required: false,
                description: "Relation kind, default blocks",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "to",
                kind: Kind::Str,
                required: true,
                description: "Target node",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: true,
        cli: Some("dep rm"),
        tui: Some("карточка: L"),
    },
    Operation {
        tool: "template_apply",
        summary: "Create nodes from a template under a parent",
        args: &[
            Arg {
                name: "name",
                kind: Kind::Str,
                required: true,
                description: "Template name",
                cli: CliName::Same,
            },
            Arg {
                name: "parent",
                kind: Kind::Str,
                required: false,
                description: "Parent node for the roots",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "values",
                kind: Kind::Object,
                required: false,
                description: "Variable values by name",
                cli: CliName::Renamed("var"),
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: false,
        cli: Some("template apply"),
        tui: Some("шаблоны: Enter"),
    },
    Operation {
        tool: "template_delete",
        summary: "Delete a template",
        args: &[
            Arg {
                name: "name",
                kind: Kind::Str,
                required: true,
                description: "Template name",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: true,
        idempotent: true,
        cli: Some("template rm"),
        tui: None,
    },
    Operation {
        tool: "template_list",
        summary: "List templates with their variables. Without a project, every template in the database is listed with its project key; global templates have no project.",
        args: &[Arg {
            name: "project",
            kind: Kind::Str,
            required: false,
            description: "Project key; default: session",
            cli: CliName::Same,
        }],
        cli_only: &[],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("template ls"),
        tui: Some("шаблоны"),
    },
    Operation {
        tool: "template_save",
        summary: "Create or replace a template: a node tree with {variable} placeholders",
        args: &[
            Arg {
                name: "description",
                kind: Kind::Str,
                required: false,
                description: "What it is for",
                cli: CliName::Same,
            },
            Arg {
                name: "name",
                kind: Kind::Str,
                required: true,
                description: "Template name",
                cli: CliName::Same,
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
            Arg {
                name: "tree",
                kind: Kind::Object,
                required: true,
                description: "Array of nodes or {nodes: [...]}",
                cli: CliName::Same,
            },
        ],
        cli_only: &[
            (
                "file",
                "файл читает человек; агент передаёт дерево (`tree`)",
            ),
            (
                "global",
                "общий шаблон заводит человек: это решение о процессе",
            ),
        ],
        read_only: false,
        destructive: false,
        idempotent: false,
        cli: Some("template save"),
        tui: None,
    },
    Operation {
        tool: "tasq_stats",
        summary: "Usage of this tracker: calls, timings, failures, retries",
        // Аргументов нет намеренно: схема стоит около 130 токенов, а `read-only` упирается в свои
        // 2000 ровно на них (замер: 2060 с `since` и `prune`). Агенту нужен ответ «как дела за
        // сутки», и он его получает; окно и чистку выбирает человек флагами CLI, где бюджет не
        // считается.
        args: &[],
        cli_only: &[
            (
                "since",
                "окно отчёта выбирает человек; агенту по умолчанию сутки",
            ),
            ("prune", "чистка старых метрик — обслуживание, а не чтение"),
            (
                "unused",
                "отчёт «поверхность без потребителя» — вопрос к владельцу каталога, \
                 а не к агенту, который работает",
            ),
        ],
        read_only: true,
        destructive: false,
        idempotent: true,
        cli: Some("stat"),
        tui: None,
    },
    Operation {
        tool: "comment_update",
        summary: "Edit a comment's text; the date stays",
        args: &[
            Arg {
                name: "id",
                kind: Kind::Int,
                required: true,
                description: "Comment id",
                cli: CliName::Same,
            },
            Arg {
                name: "content",
                kind: Kind::Str,
                required: true,
                description: "New text",
                cli: CliName::Same,
            },
            Arg {
                name: "holder",
                kind: Kind::Str,
                required: false,
                description: "Author name",
                cli: CliName::Renamed("author"),
            },
            Arg {
                name: "project",
                kind: Kind::Str,
                required: false,
                description: "Project key; default: session",
                cli: CliName::Same,
            },
        ],
        cli_only: &[],
        read_only: false,
        destructive: false,
        idempotent: true,
        cli: Some("comment edit"),
        tui: Some("карточка: 1, 2, 3, 4, 5"),
    },
];

/// Операция по имени инструмента.
pub fn operation(tool: &str) -> Option<&'static Operation> {
    OPERATIONS.iter().find(|op| op.tool == tool)
}

/// Операция, которая делает то же, что команда CLI (по её пути).
pub fn by_cli(path: &str) -> Option<&'static Operation> {
    OPERATIONS
        .iter()
        .find(|op| op.cli.is_some_and(|cli| cli == path))
}

/// Команды CLI, которых нет в MCP, — с причиной.
///
/// Список закрытый и требует причины: «забыли» и «сознательно» выглядят одинаково, пока второе
/// не написано. Сторож `every_cli_command_is_declared` не даёт ему тихо пополниться.
pub const CLI_ONLY: &[(&str, &str)] = &[
    (
        "mcp",
        "stdio-транспорт: поднимает сервер, а не вызывает операцию",
    ),
    ("serve", "HTTP-транспорт, см. mcp"),
    ("tui", "интерактивный экран; из MCP его запускать некому"),
    (
        "docs",
        "генерация документации — забота разработчика, не агента",
    ),
    (
        "lint",
        "проверка текста: вызывает тот, у кого этот текст в руках, а инструмент MCP стоил бы \
         бюджета ради ответа, который уже даёт CLI",
    ),
    (
        "bin_up",
        "перезапуск своих процессов на новый бинарь — действие человека за терминалом",
    ),
    (
        "completions",
        "скрипт дополнения оболочки, к базе не относится",
    ),
    (
        "connect",
        "прописывает конфиг клиента в файлы — не операция над базой",
    ),
    ("tokens", "замер бюджета схем: инструмент разработчика"),
    (
        "migrate",
        "обновление схемы — действие человека, а не агента",
    ),
    (
        "compact",
        "вынос старого в архив — обслуживание базы; агент читает вынесенное прозрачно",
    ),
    (
        "doctor",
        "диагностика базы; в MCP её роль играет tasq_dashboard",
    ),
    (
        "time",
        "учёт времени по поддереву — отчёт для человека; агенту хватает tasq_dashboard",
    ),
    (
        "load",
        "заливка дампа — путь переезда; у агента tasq_import",
    ),
    (
        "unreserve",
        "снятие резерва: в MCP это tasq_reserve с аргументом remove",
    ),
    (
        "comment restore",
        "восстановление комментария: в MCP это comment_delete с restore=true",
    ),
    (
        "template show",
        "показ шаблона человеку; агент получает шаблоны через template_list",
    ),
    (
        "dep ls",
        "список рёбер: агент видит зависимости в node_get и tasq_graph",
    ),
    (
        "bulk add",
        "создание набора узлов: в MCP узлы создаются по одному, иначе непонятно, что не удалось",
    ),
    (
        "bulk rm",
        "удаление набора: агент удаляет узлы по одному, чтобы каждый отказ был адресным",
    ),
];

/// Строка объявления для [`TUI_ARGS`]: операция, что экран задаёт и что не задаёт с причиной.
pub type TuiArgs = (
    &'static str,
    &'static [&'static str],
    &'static [(&'static str, &'static str)],
);

/// Что из настроек операции достижимо с экрана — и что нет, с причиной.
///
/// Три колонки на инструмент: его имя, аргументы, которые экран действительно задаёт, и пары
/// «аргумент — почему нет» для остальных. Сторож (`surface_checks`) требует, чтобы КАЖДЫЙ аргумент
/// операции, у которой объявлено место на экране, был назван в одной из двух колонок ровно один раз.
///
/// Зачем это отдельно от `tui: Some(...)`. Тот столбец отвечает «клавиша есть», а не «делает то же»
/// — и расхождение мельче забытой операции живёт в нём молча: у `tasq_claim` экран не умеет `ttl`,
/// у `node_list` — фильтр по исполнителю, и человек, привыкший к CLI, получает другой ответ на тот
/// же вопрос, не зная об этом. Причина обязана быть проверяемой: «поле задаёт контекст курсора» —
/// да, «потом» — нет (тогда ссылка на задачу).
pub const TUI_ARGS: &[TuiArgs] = &[
    (
        "comment_add",
        &["content", "project", "ref"],
        &[(
            "holder",
            "запись подписана именем `tui`: экран один, и выбирать автора в нём нечего",
        )],
    ),
    (
        "comment_delete",
        &["id", "project", "restore"],
        &[(
            "reason",
            "причина удаления не спрашивается: экран удаляет видимое, и вопрос «почему» превратил бы удаление в анкету",
        )],
    ),
    ("comment_list", &["include_deleted", "project", "ref"], &[]),
    (
        "comment_update",
        &["content", "id", "project"],
        &[(
            "holder",
            "автор правки — `tui`, как и у добавления: сессию экрана подписывает он сам",
        )],
    ),
    ("node_archive", &["project", "ref", "undo"], &[]),
    (
        "node_create",
        &[
            "description",
            "due_date",
            "estimated_hours",
            "parent",
            "priority",
            "project",
            "title",
        ],
        &[
            (
                "kind",
                "вид узла при создании не выбирается: экран заводит задачу, а эпик — это `add --kind epic`",
            ),
            (
                "tags",
                "метки — способ отбора, а не поле формы; их ставят `set` после создания, когда строка уже есть",
            ),
            (
                "weight",
                "вес — настройка расчёта прогресса, её меняют раз в жизни узла; лишнее поле в форме, которую заполняют часто",
            ),
        ],
    ),
    ("node_delete", &["project", "ref"], &[]),
    ("node_get", &["project", "ref"], &[]),
    (
        "node_move",
        &["parent", "project", "ref"],
        &[
            (
                "renumber",
                "экран берёт номер, какой даст библиотека: `--renumber` меняет адрес насильно, и на экране это была бы кнопка «сломай ссылки»",
            ),
            (
                "to_project",
                "перенос в другой проект меняет ключ в адресе и вид узлов; с экрана он не делается — экран показывает один проект",
            ),
        ],
    ),
    (
        "node_list",
        &[
            "assignee",
            "branch",
            "exclude_done",
            "include_archived",
            "overdue",
            "parent",
            "project",
            "status",
            "tag",
        ],
        &[
            (
                "fields",
                "экран не JSON: выбор полей нужен, чтобы ответ агенту был короче, а не чтобы читать его глазами",
            ),
            (
                "limit",
                "экран листает панель до конца, а не отдаёт срез списка",
            ),
            (
                "offset",
                "то же, что `limit`: пейджинг — свойство ответа, а не вида",
            ),
            (
                "exclude_projects",
                "экран показывает один проект за раз; исключение — про обзор по всей базе",
            ),
        ],
    ),
    ("node_restore", &["project", "ref"], &[]),
    (
        "node_update",
        &[
            "description",
            "due_date",
            "estimated_hours",
            "priority",
            "project",
            "ref",
            "status",
            "title",
            "worktree",
        ],
        &[
            (
                "assigned_to",
                "исполнителя с экрана не ставят: держатель — это аренда, а не поле; план TASQDEV-33.7",
            ),
            (
                "description_locked",
                "замок описания — защита от чужих правок, её ставят осознанно и редко; CLI",
            ),
            (
                "source_ref",
                "внешняя ссылка приходит из чужого трекера, а не с экрана",
            ),
            (
                "tags",
                "метки правятся только `set`: в форме их нет, и молча стирать их при сохранении нельзя",
            ),
            (
                "weight",
                "вес меняют раз в жизни узла; в форме места ему нет",
            ),
            (
                "token",
                "аренда на экране берётся клавишей `c` и живёт в памяти экрана, а не в поле формы",
            ),
        ],
    ),
    ("project_list", &[], &[]),
    ("project_select", &["key"], &[]),
    (
        "tasq_claim",
        &["project", "ref"],
        &[
            (
                "ttl",
                "экран берёт аренду часовым сроком и продлевает её `R`: вводить минуты в карточке — лишний шаг",
            ),
            (
                "holder",
                "экран подписывает аренду постоянным `tui`: он один, и различать сессии в нём нечем",
            ),
            (
                "reserve",
                "резервов ресурсов с экрана нет; план TASQDEV-33.14",
            ),
            (
                "force",
                "принудительное завершение чужой аренды — действие, которое делают из CLI",
            ),
            (
                "steal",
                "забрать живую аренду у другого держателя с экрана нельзя намеренно: это спор, а не кнопка",
            ),
            (
                "checkpoint",
                "наследственная точка отсчёта приходит из CLI-сессии, у экрана её нет",
            ),
        ],
    ),
    ("tasq_context", &["project", "ref"], &[]),
    (
        "tasq_dashboard",
        &["project"],
        &[(
            "all",
            "сводка по всем проектам — отчёт для чтения; панель обзора показывает открытый \
             проект, а обход проектов на экране был бы сменой проекта без ответа на вопрос",
        )],
    ),
    ("tasq_holdings", &["project"], &[]),
    (
        "tasq_link",
        &["from", "project", "to"],
        &[(
            "kind",
            "экран ставит только «блокирует»: прочие виды связи заводят осознанно, и это данные, а не вид",
        )],
    ),
    (
        "tasq_release",
        &["outcome", "project", "token"],
        &[
            (
                "comment",
                "итог пишется в журнал одной строкой; развёрнутый комментарий человек пишет отдельно",
            ),
            (
                "force",
                "принудительное завершение чужой аренды — из CLI: у экрана на руках только свои токены",
            ),
            (
                "checkpoint",
                "точка отсчёта для следующей попытки — параметр CLI-сессии",
            ),
        ],
    ),
    (
        "tasq_renew",
        &["project", "token"],
        &[(
            "ttl",
            "срок продления фиксирован экраном (те же часы, что и при взятии): поле молча меняло бы аренду",
        )],
    ),
    (
        "tasq_search",
        &["query"],
        &[(
            "project",
            "поиск идёт по всей базе намеренно: экран показывает все проекты, и ограничение одним отвечало бы «не найдено» на существующий узел",
        )],
    ),
    (
        "activity_log",
        &[],
        &[
            (
                "entity",
                "отбор по сущности — вопрос отчёта («сколько создано узлов»), а не экрана: \
                 в журнале человек смотрит на всё подряд",
            ),
            (
                "action",
                "отбор по действию — то же: отчётный вопрос, экран показывает поток целиком",
            ),
            (
                "limit",
                "предел задаёт экран (пятьдесят записей): сколько строк влезает в панель — \
                 не то, что человек выбирает нажатием",
            ),
            (
                "project",
                "журнал показывает проект открытой доски: переключение проекта — команда \
                 панели проектов",
            ),
        ],
    ),
    (
        "tasq_unlink",
        &["from", "project", "to"],
        &[(
            "kind",
            "снимается то ребро, которое экран и ставит, — «блокирует»; прочие виды связи с экрана не видны",
        )],
    ),
    (
        "tasq_next",
        &[],
        &[
            (
                "branch",
                "отбор по ветке — решение о работе, а не вид доски; экран показывает все \
                 кандидаты проекта",
            ),
            (
                "limit",
                "предел задаёт экран (десять строк) — число строк панели не то, что человек \
                 выбирает нажатием",
            ),
            (
                "project",
                "панель показывает проект открытой доски: переключение проекта — команда \
                 панели проектов, а не вопрос этой панели",
            ),
        ],
    ),
    (
        "template_apply",
        &["name", "parent", "values"],
        &[(
            "project",
            "шаблон разворачивается в проект открытой доски: переключение проекта — команда \
             панели проектов, а не свойство разворачивания",
        )],
    ),
    (
        "template_list",
        &[],
        &[(
            "project",
            "каталог показывает шаблоны проекта открытой доски и общие: обход всех проектов \
             — отчётная команда, а не выбор шаблона",
        )],
    ),
];

/// Флаги CLI, которые аргументами операции не являются.
///
/// Глобальные флаги (`--json`, `--db`, `--project`, `--flush`) — настройка вывода и выбор базы,
/// а не параметр вызова; их знает каждый инструмент сразу или не знает вовсе.
/// Операции, которых с экрана нет, — с причиной на каждую.
///
/// Список существует, потому что «нет» бывает двух разных видов: не успели и не надо. Первая
/// причина обязана ссылаться на задачу, иначе через квартал никто не вспомнит, чей это план;
/// вторая называется вслух, потому что именно она отличает паритет от слепого копирования CLI
/// в терминальный экран.
pub const TUI_ABSENT: &[(&str, &str)] = &[
    (
        "node_batch_update",
        "пакетная правка многих узлов требует предпросмотра списка; план TASQDEV-33.3",
    ),
    (
        "node_reorder",
        "столбец sort_order никто не читает при показе, поэтому J/K двигали бы число, которого не видно; план TASQDEV-33.15",
    ),
    (
        "project_create",
        "разовая операция с выводом, который надо читать; CLI по замыслу (docs/tui.md, «Чего в первой версии нет»)",
    ),
    (
        "project_delete",
        "опасная разовая операция, требует `--force`; CLI по замыслу",
    ),
    (
        "project_update",
        "переименование ключа двигает все dot-ID; её не делают вслепую; CLI по замыслу",
    ),
    (
        "session_diff",
        "сводка между сеансами — текст для чтения, не экран; CLI",
    ),
    (
        "tasq_burnup",
        "ряда и прогноза на экране нет; план TASQDEV-33.6",
    ),
    ("tasq_export", "файловая операция; CLI по замыслу"),
    (
        "tasq_graph",
        "mermaid-граф в TUI не рисуется по замыслу: списки блокеров карточка показывает разделами, \
         сам граф остаётся в CLI",
    ),
    (
        "tasq_history",
        "по замыслу: истории отведён раздел в карточке (пять последних переходов), а не экран \
         со своей клавишей — второй список повторял бы то, что уже видно; полная история \
         читается командой",
    ),
    ("tasq_import", "файловая операция; CLI по замыслу"),
    ("tasq_init", "создание базы и проекта; CLI по замыслу"),
    ("tasq_reserve", "резервов с экрана нет; план TASQDEV-33.5"),
    (
        "tasq_risk",
        "риска на экране нет; план TASQDEV-33.6 и TASQDEV-35.4",
    ),
    (
        "tasq_stats",
        "экран отдаёт свои счётчики флагом `--stats`, полный отчёт — в CLI",
    ),
    (
        "template_delete",
        "по замыслу CLI: удаление шаблона — правка каталога процесса, а не работа с задачами; \
         на экране шаблон выбирают и разворачивают, но не заводят и не удаляют",
    ),
    (
        "template_save",
        "по замыслу CLI: шаблон приходит из каталога `templates/` или извне, \
         а экран его только применяет",
    ),
];

pub const NOT_AN_ARGUMENT: &[&str] = &["json", "db", "project", "flush", "help", "version"];
