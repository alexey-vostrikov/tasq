#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use rusqlite::Connection;

use clap::CommandFactory;
use tasq::audit;
use tasq::connect;
use tasq::docs;
use tasq::edge;
use tasq::error::{Error, Result};
use tasq::git;
use tasq::lease;
use tasq::lint;
use tasq::mcp;
use tasq::metrics;
use tasq::node::{self, Filter, NewNode, Node, Patch};
use tasq::project::{self, Project};
use tasq::resource;
use tasq::runtime;
use tasq::session;
use tasq::status::{Kind, Status};
use tasq::tui;
use tasq::{activity, archive, budget, burnup, comment, db, history, overview, template, transfer};

#[cfg(test)]
#[path = "surface_checks.rs"]
mod surface_checks;

#[derive(Parser)]
#[command(
    name = "tasq",
    version,
    about = "Local-first task tracker for AI agents",
    long_about = None
)]
struct Cli {
    /// Path to the database; overrides the upward search for .tasq/tasq.db
    #[arg(long, global = true, value_name = "PATH", env = "TASQ_DB")]
    db: Option<PathBuf>,

    /// Machine-readable output
    #[arg(long, global = true)]
    json: bool,

    /// Project key to work in; required when the database holds more than one project
    #[arg(long, global = true, value_name = "KEY", env = "TASQ_PROJECT")]
    project: Option<String>,

    /// Max seconds data may stay unwritten on the mcp server (0 disables the flush)
    #[arg(
        long,
        global = true,
        value_name = "SECS",
        env = "TASQ_FLUSH_SECONDS",
        default_value_t = 3
    )]
    flush: u64,

    #[command(subcommand)]
    command: Command,
}

impl Cli {
    /// Пустая переменная — это отсутствие значения, а не пустой ключ.
    ///
    /// `clap` с `env` не различает «переменной нет» и «переменная пустая»: во втором случае
    /// приходит `Some("")`. Дальше пустая строка ведёт себя как названный проект — но по-разному в
    /// разных местах: разрешение проекта её отбрасывает (`ls`, `show` работают), а путь аренды
    /// сравнивает напрямую и отвечает `PROJECT_MISMATCH` с пустым именем в тексте. `export
    /// TASQ_PROJECT=` в скрипте даёт именно пустую строку, поэтому нормализация идёт сразу после
    /// разбора, до первой команды, и все места видят одно и то же.
    ///
    /// Пробелы вокруг ключа снимаются по той же причине: ключ проекта их не содержит, а
    /// `TASQ_PROJECT=" TASQ "` из чужого скрипта иначе стал бы неизвестным проектом.
    fn normalize(mut self) -> Self {
        self.project = self
            .project
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty());
        self
    }
}

#[derive(Subcommand)]
enum Command {
    /// Create .tasq/tasq.db in the current directory and register a project
    Init {
        /// Project key used in dot-notation IDs ([A-Z0-9]{2,8})
        #[arg(long, default_value = "TASQ")]
        key: String,
        /// Project name
        #[arg(long)]
        name: Option<String>,
    },
    /// Show how the tracker has actually been used: calls, timings, failure codes, retries
    ///
    /// Read from the sidecar metrics file, never from the database: tracking work must not write to
    /// the data it tracks (that is what keeps a hundred readers from fighting over a write lock).
    Stat {
        /// Window to report on: `24h`, `7d`, `30d`, or an RFC 3339 timestamp; default is 24h
        #[arg(long, value_name = "WINDOW")]
        since: Option<String>,
        /// Also drop entries older than the retention horizon (30 days)
        #[arg(long)]
        prune: bool,
        /// Show declared tools and fields that were never used in the window
        #[arg(long)]
        unused: bool,
    },

    /// Move journal and status history older than a horizon into a sibling archive file
    ///
    /// The rows are not deleted: they move to `NAME-archive.db` and stay readable through the same
    /// commands (the archive is attached automatically). Without this the two append-only tables
    /// grow forever: on a ten-thousand-node fixture the status history alone is 43% of the file.
    Compact {
        /// Everything older than this date (YYYY-MM-DD) or timestamp moves; default is a year ago
        #[arg(long, value_name = "DATE")]
        before: Option<String>,
        /// Only report what would move, change nothing
        #[arg(long)]
        dry_run: bool,
    },

    /// Bring the database schema up to the version this binary supports
    ///
    /// Opening a database never rewrites its schema: a hundred commands started at once against a
    /// stale file would all try to migrate, and all but one would lose the write lock. Upgrading is
    /// a decision with its own command and its own confirmation in the output.
    Migrate,

    /// Serve MCP over HTTP instead of stdio (loopback only, off by default)
    ///
    /// The flag is required on purpose: an open port is a surface this tool does not open without
    /// being asked. TLS is not terminated here — the address must be loopback, and `https://` is
    /// refused with the reason rather than half-implemented.
    Serve {
        /// Address to listen on, for example 127.0.0.1:8787 (0 picks a free port)
        #[arg(long, value_name = "ADDR")]
        http: Option<String>,
        /// Tool profile: full | agent | read-only | migration
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
    },

    /// Check database integrity, schema version and lease hygiene
    Doctor {
        /// Only check, never modify (currently the default behaviour)
        #[arg(long)]
        check: bool,
        /// Close expired attempts and release their reservations
        #[arg(long)]
        gc: bool,
    },
    /// Create a node; without --parent it becomes a root epic
    Add {
        /// Node title
        title: String,
        /// Parent node: dot-ID, bare path or #id
        #[arg(long, value_name = "REF")]
        parent: Option<String>,
        /// Node kind: epic | task | subtask | micro (default: from depth)
        #[arg(long)]
        kind: Option<String>,
        /// Description (the node's specification)
        #[arg(long)]
        desc: Option<String>,
        /// Priority: low | medium | high | critical
        #[arg(long)]
        priority: Option<String>,
        /// Due date, YYYY-MM-DD
        #[arg(long)]
        due: Option<String>,
        /// Weight for burn-up, default 1
        #[arg(long)]
        weight: Option<f64>,
        /// Estimated hours
        #[arg(long)]
        estimate: Option<f64>,
        /// Reference to the code this work touches
        #[arg(long)]
        source: Option<String>,
        /// Git branch this node belongs to; defaults to the current branch
        #[arg(long, value_name = "NAME", num_args = 0..=1)]
        branch: Option<Option<String>>,
        /// Leave the branch empty even inside a repository
        #[arg(long, conflicts_with = "branch")]
        no_branch: bool,
        /// Worktree this node is worked in; without a value — the repository root.
        /// Out of a repository the flag refuses: an empty path is not a guess worth making.
        #[arg(long, value_name = "PATH", num_args = 0..=1)]
        worktree: Option<Option<String>>,
        /// Tag; repeatable (`--tag api --tag dns`)
        #[arg(long = "tag", value_name = "NAME")]
        tags: Vec<String>,
    },
    /// Show a node, optionally with its subtree
    Show {
        /// Node reference
        reference: String,
        /// Include the whole subtree
        #[arg(long)]
        tree: bool,
    },
    /// List nodes in tree order
    Ls {
        /// Only this subtree
        #[arg(long, value_name = "REF")]
        parent: Option<String>,
        /// Filter by effective status
        #[arg(long)]
        status: Option<String>,
        /// Filter by assignee
        #[arg(long)]
        assignee: Option<String>,
        /// Only overdue nodes
        #[arg(long)]
        overdue: bool,
        /// Include archived nodes
        #[arg(short = 'a', long)]
        archived: bool,
        /// Include soft-deleted nodes; they print with `deleted_at` filled
        #[arg(long)]
        deleted: bool,
        /// Hide nodes closed as done
        #[arg(short = 'n', long = "no-done")]
        no_done: bool,
        /// Project to leave out of the listing (repeatable); unknown keys are refused
        #[arg(long = "except-project", value_name = "KEY")]
        except_project: Vec<String>,
        /// Only nodes of this branch; without a value — the current branch
        #[arg(long, value_name = "NAME", num_args = 0..=1)]
        branch: Option<Option<String>>,
        /// Only nodes with this tag (exact match)
        #[arg(long, value_name = "NAME")]
        tag: Option<String>,
        /// Print only these fields, comma-separated (dot_id,title,status,...)
        #[arg(long, value_name = "LIST")]
        fields: Option<String>,
        /// Skip this many nodes after sorting (paging with --limit)
        #[arg(long, value_name = "N")]
        offset: Option<i64>,
        /// Print at most this many nodes
        #[arg(long, value_name = "N")]
        limit: Option<i64>,
    },
    /// Change node fields; only the given fields are touched
    Set {
        /// Node reference
        reference: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        desc: Option<String>,
        /// Target status
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        priority: Option<String>,
        #[arg(long)]
        due: Option<String>,
        #[arg(long)]
        assignee: Option<String>,
        #[arg(long)]
        weight: Option<f64>,
        /// Estimate in hours
        #[arg(long, visible_alias = "estimate")]
        hours: Option<f64>,
        /// Identifier in an outside tracker; empty string clears it
        #[arg(long = "source-ref")]
        source_ref: Option<String>,
        /// Lease token: required to move the node into in_progress
        #[arg(long, env = "TASQ_TOKEN")]
        token: Option<String>,
        /// Git branch this node belongs to; without a value — the current branch
        #[arg(long, value_name = "NAME", num_args = 0..=1)]
        branch: Option<Option<String>>,
        /// Clear the branch
        #[arg(long = "no-branch", conflicts_with = "branch")]
        no_branch: bool,
        /// Worktree this node is worked in; without a value — the repository root.
        /// Out of a repository the flag refuses: an empty path is not a guess worth making.
        #[arg(long, value_name = "PATH", num_args = 0..=1)]
        worktree: Option<Option<String>>,
        /// Allow guarded transitions (reopen a closed node, finish with open children)
        #[arg(long)]
        force: bool,
        /// Protect the description from rewrites
        #[arg(long = "lock-desc", conflicts_with = "unlock_desc")]
        lock_desc: bool,
        /// Allow the description to change again
        #[arg(long = "unlock-desc")]
        unlock_desc: bool,
        /// Add a tag; repeatable
        #[arg(long = "tag", value_name = "NAME")]
        tag: Vec<String>,
        /// Remove a tag; repeatable
        #[arg(long = "untag", value_name = "NAME")]
        untag: Vec<String>,
        /// Replace the whole tag set (comma-separated)
        #[arg(long = "tags", value_name = "LIST", conflicts_with_all = ["tag", "untag"])]
        tags: Option<String>,
        /// Set a free-form field: key=value; repeatable
        #[arg(long = "meta", value_name = "KEY=VALUE")]
        meta: Vec<String>,
        /// Remove a free-form field by key; repeatable
        #[arg(long = "meta-remove", value_name = "KEY")]
        meta_remove: Vec<String>,
    },
    /// Move a node under another parent; descendant paths follow
    Mv {
        /// Node reference
        reference: String,
        /// New parent; omit to move to the project root
        #[arg(long, value_name = "REF")]
        parent: Option<String>,
        /// Move the subtree into another project; the dot-ID is rebuilt there
        #[arg(long = "to-project", value_name = "KEY")]
        to_project: Option<String>,
        /// Take the next free number among the new siblings
        #[arg(long)]
        renumber: bool,
    },
    /// Soft-delete a todo node
    Rm {
        /// Node reference
        reference: String,
    },
    /// Bring back a soft-deleted node
    Restore {
        /// Node reference
        reference: String,
    },
    /// Archive a subtree, or every node in one status across a project
    Archive {
        /// Node reference; omit it when using --status
        reference: Option<String>,
        /// Undo the archive
        #[arg(long)]
        undo: bool,
        /// Archive every node in this effective status (only the topmost node of each subtree)
        #[arg(long, value_name = "STATUS")]
        status: Option<String>,
        /// Only show what would be archived; change nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Check a text for markdown that will not render: fences, tables, headings, dangling addresses
    Lint {
        /// Node whose description to check
        reference: Option<String>,
        /// Check this text instead (the project still comes from the database)
        #[arg(long, value_name = "TEXT")]
        text: Option<String>,
    },
    /// Show recent activity
    Log {
        /// How many records to show
        #[arg(long, default_value_t = 20)]
        limit: i64,
        /// Only this entity: node, comment, template, batch, import
        #[arg(long)]
        entity: Option<String>,
        /// Only this action: create, update, transition, claim, release, ...
        #[arg(long)]
        action: Option<String>,
    },
    /// Status history of one node: when it changed and why
    History {
        /// Node reference
        reference: String,
    },
    /// Take a lease on a node and print its token
    Claim {
        /// Node reference
        reference: String,
        /// Who takes the lease (agent name); defaults to $TASQ_HOLDER or `cli`
        #[arg(long, env = "TASQ_HOLDER")]
        holder: Option<String>,
        /// Lease time to live in seconds
        #[arg(long, default_value_t = tasq::lease::DEFAULT_TTL)]
        ttl: i64,
        /// Take over a live lease (the previous attempt is recorded as superseded)
        #[arg(long)]
        steal: bool,
        /// Claim despite unfinished blockers
        #[arg(long)]
        force: bool,
        /// Checkpoint to store for the next holder
        #[arg(long)]
        checkpoint: Option<String>,
        /// Take a file or directory (repeatable): --reserve src/api
        #[arg(long, value_name = "PATH")]
        reserve: Vec<String>,
        /// Take a glob pattern (repeatable): --reserve-glob 'src/**/*.rs'
        #[arg(long = "reserve-glob", value_name = "GLOB")]
        reserve_glob: Vec<String>,
        /// Take a logical key (repeatable): --reserve-logical port:8080
        #[arg(long = "reserve-logical", value_name = "KEY")]
        reserve_logical: Vec<String>,
        /// Share instead of locking exclusively (applies to the reservations of this call)
        #[arg(long)]
        shared: bool,
    },
    /// Add reservations to a live lease
    Reserve {
        /// Lease token printed by `tasq claim`
        token: String,
        /// File or directory (repeatable)
        #[arg(long, value_name = "PATH")]
        path: Vec<String>,
        /// Glob pattern (repeatable)
        #[arg(long, value_name = "GLOB")]
        glob: Vec<String>,
        /// Logical key (repeatable)
        #[arg(long, value_name = "KEY")]
        logical: Vec<String>,
        /// Shared reservation instead of exclusive
        #[arg(long)]
        shared: bool,
    },
    /// Drop reservations of a live lease (all of them without arguments)
    Unreserve {
        /// Lease token printed by `tasq claim`
        token: String,
        /// File or directory (repeatable)
        #[arg(long, value_name = "PATH")]
        path: Vec<String>,
        /// Glob pattern (repeatable)
        #[arg(long, value_name = "GLOB")]
        glob: Vec<String>,
        /// Logical key (repeatable)
        #[arg(long, value_name = "KEY")]
        logical: Vec<String>,
    },
    /// Extend a lease before it expires
    Renew {
        /// Lease token printed by `tasq claim`
        token: String,
        /// New time to live in seconds
        #[arg(long, default_value_t = tasq::lease::DEFAULT_TTL)]
        ttl: i64,
    },
    /// Close a lease: released | failed | completed
    Release {
        /// Lease token printed by `tasq claim`
        token: String,
        /// What happened to the work
        #[arg(long, default_value = "released")]
        outcome: String,
        /// Checkpoint for whoever picks the node up next
        #[arg(long)]
        checkpoint: Option<String>,
        /// Result of the work, written to the comment journal
        #[arg(long)]
        comment: Option<String>,
        /// Finish despite unfinished children or blockers
        #[arg(long)]
        force: bool,
    },
    /// Live leases: who holds what and until when
    Holders,
    /// Dependencies between nodes: add, remove, list, graph
    Dep {
        #[command(subcommand)]
        command: DepCommand,
    },
    /// What to work on next, with the reason for the choice
    Next {
        /// How many candidates to show
        #[arg(long, default_value_t = 3)]
        limit: usize,
        /// Only nodes of this branch; without a value — the current branch
        #[arg(long, value_name = "NAME", num_args = 0..=1)]
        branch: Option<Option<String>>,
    },
    /// Comments on a node: a chronological thread
    Comment {
        #[command(subcommand)]
        command: CommentCommand,
    },
    /// Task templates with {variable} placeholders
    Template {
        #[command(subcommand)]
        command: TemplateCommand,
    },
    /// Full-text search across nodes and comments
    Find {
        /// Query; supports FTS syntax (prefix `migr*`, phrases, OR)
        query: String,
    },
    /// Context chain from the root epic down to the node
    Ctx { reference: String },
    /// Board: nodes grouped by status, with overdue and live leases
    Board {
        /// One section per project instead of a single project
        #[arg(long)]
        all: bool,
    },
    /// Hours: estimate against the time actually spent in attempts
    Time {
        /// Only this subtree
        #[arg(long, value_name = "REF")]
        parent: Option<String>,
    },
    /// Batch operations
    Bulk {
        #[command(subcommand)]
        command: BulkCommand,
    },
    /// Burn-up: scope against completed work, with a forecast
    Burnup {
        /// Metric: count | points | hours
        #[arg(long, default_value = "count")]
        metric: String,
        /// Start day, YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// End day, YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        /// Draw an ASCII chart
        #[arg(long)]
        ascii: bool,
        /// Write snapshots for the whole series
        #[arg(long)]
        snapshot: bool,
        /// Chart width in columns
        #[arg(long, default_value_t = 70)]
        width: usize,
    },
    /// Nodes at risk: behind their own due date, and stalled without any date at all
    Risk {
        /// Allowed lag between elapsed time and completed work, 0..1
        #[arg(long, default_value_t = 0.2)]
        threshold: f64,
        /// Days without a status change, a comment or an edit before a node counts as stalled
        #[arg(long, default_value_t = tasq::risk::DEFAULT_STALE_DAYS, allow_hyphen_values = true)]
        stale_days: i64,
    },
    /// Export the project as JSON with a checksum
    Export {
        /// Write to a file instead of stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
        /// Include soft-deleted nodes
        #[arg(long)]
        include_deleted: bool,
        /// Dump the whole database: every project and every table, with the schema version
        #[arg(long)]
        all: bool,
        /// Document format: json (default) or yaml; defaults to the format of `--out` by extension
        #[arg(long, value_name = "FORMAT")]
        format: Option<String>,
    },
    /// Import a project from JSON
    Import {
        /// Path to the export file
        file: PathBuf,
        /// merge (add missing nodes) or replace (wipe and load)
        #[arg(long, default_value = "merge")]
        mode: String,
        /// Read a saga-mcp tracker_export file
        #[arg(long)]
        from_saga: bool,
        /// Validate and report without writing
        #[arg(long)]
        dry_run: bool,
    },
    /// Load a whole database from a dump (JSON or YAML by extension)
    ///
    /// Отдельное имя от `restore`: `restore` уже занято возвратом мягко удалённого узла,
    /// и один глагол на два разных действия («верни строку» и «залей базу») — источник
    /// дорогих опечаток.
    Load {
        /// Dump file: `.json` or `.yaml`/`.yml`
        file: PathBuf,
        /// Load into a database that already has nodes
        #[arg(long)]
        force: bool,
    },
    /// Board in the terminal: status columns, leases, progress
    Tui {
        /// Draw one frame to standard output and exit (for CI and documentation)
        #[arg(long)]
        once: bool,
        /// Colour theme: default, default-light, gruvbox, gruvbox-light, nord, nord-light
        #[arg(long, value_name = "NAME", env = "TASQ_THEME")]
        theme: Option<String>,
        /// With --once: print the frame with ANSI colours (the width follows the terminal)
        #[arg(long)]
        color: bool,
        /// On exit: print how often the screen asked the database whether anything changed
        #[arg(long)]
        stats: bool,
    },
    /// Restart every running `tasq` of this user on the installed binary
    ///
    /// Экран и MCP-сервер держат в памяти свой образ: после `make install` они продолжают
    /// работать старым кодом, и об этом легко забыть — именно так MCP отвечал старым поведением
    /// сутки. Команда находит свои процессы, шлёт им `SIGUSR2` и показывает, кто перезапустился,
    /// с какой версии на какую и сохранил ли место (у экрана — проект, вид и курсор).
    ///
    /// Процесс, который уже работает на установленном файле, не трогается: перезапуск ради того
    /// же образа сбросил бы человеку экран без причины, и в отчёте он отмечен «уже новый».
    #[command(name = "bin_up")]
    BinUp {
        /// How long to wait for each process to answer, in milliseconds
        #[arg(long, value_name = "MS", default_value_t = 3000)]
        wait_ms: u64,
    },
    /// Run the MCP server over stdio
    Mcp {
        /// Tool profile: full | agent | read-only | migration
        #[arg(long, default_value = "full")]
        profile: String,
    },
    /// Create something: a project
    Create {
        #[command(subcommand)]
        what: CreateWhat,
    },
    /// List things: projects
    List {
        #[command(subcommand)]
        what: ListWhat,
    },
    /// Change something: a project
    Update {
        #[command(subcommand)]
        what: UpdateWhat,
    },
    /// Delete something: a project, with all of its content
    Delete {
        #[command(subcommand)]
        what: DeleteWhat,
    },
    /// Generate the reference documentation from the binary itself
    Docs {
        /// Where to write (default: docs)
        #[arg(long, value_name = "DIR", default_value = "docs")]
        out: PathBuf,
        /// Only compare with what is on disk; exit 3 on drift
        #[arg(long)]
        check: bool,
    },
    /// Measure the MCP tool schemas in tokens against the budget
    Tokens {
        /// Only this profile
        #[arg(long)]
        profile: Option<String>,
        /// Fail (exit 1) if a profile exceeds this many tokens
        #[arg(long, value_name = "N")]
        max: Option<usize>,
        /// Show the cost of each tool
        #[arg(long)]
        per_tool: bool,
    },
    /// Register the MCP server in a client's config
    Connect {
        /// Client id; without it the command only lists candidates
        client: Option<String>,
        /// Where to write: user | project
        #[arg(long)]
        scope: Option<String>,
        /// HTTP endpoint instead of stdio (loopback only)
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Only show what would change
        #[arg(long)]
        dry_run: bool,
        /// Remove the entry instead of adding it
        #[arg(long)]
        remove: bool,
        /// Check the recorded config and exit 1 if it is wrong
        #[arg(long)]
        check: bool,
    },
    /// Print a shell completion script for `tasq`
    #[command(alias = "completion")]
    Completions {
        /// Shell to generate the script for
        #[arg(value_enum)]
        shell: clap_complete::Shell,
        /// Write the script to a file instead of stdout
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
}

impl Command {
    /// Имя команды для метрики: одно слово, без значений аргументов.
    ///
    /// Выписано руками, а не выведено из `Debug`: `format!("{:?}")` дал бы всю структуру с
    /// параметрами, а метрика обязана складываться по команде — иначе `ls --limit 5` и `ls --tag x`
    /// станут разными операциями, и перцентили посчитаются по одной строке.
    ///
    /// Проверка на полноту — в тесте `surface_checks`: у каждой команды обязано быть имя, иначе
    /// метрика молча начнёт складывать всё в одну строку.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Init { .. } => "init",
            Command::Compact { .. } => "compact",
            Command::Stat { .. } => "stat",
            Command::Migrate => "migrate",
            Command::Serve { .. } => "serve",
            Command::Doctor { .. } => "doctor",
            Command::Add { .. } => "add",
            Command::Show { .. } => "show",
            Command::Ls { .. } => "ls",
            Command::Set { .. } => "set",
            Command::Mv { .. } => "mv",
            Command::Rm { .. } => "rm",
            Command::Restore { .. } => "restore",
            Command::Archive { .. } => "archive",
            Command::Lint { .. } => "lint",
            Command::Log { .. } => "log",
            Command::History { .. } => "history",
            Command::Claim { .. } => "claim",
            Command::Reserve { .. } => "reserve",
            Command::Unreserve { .. } => "unreserve",
            Command::Renew { .. } => "renew",
            Command::Release { .. } => "release",
            Command::Holders => "holders",
            Command::Dep { .. } => "dep",
            Command::Next { .. } => "next",
            Command::Comment { .. } => "comment",
            Command::Template { .. } => "template",
            Command::Find { .. } => "find",
            Command::Ctx { .. } => "ctx",
            Command::Board { .. } => "board",
            Command::Time { .. } => "time",
            Command::Bulk { .. } => "bulk",
            Command::Burnup { .. } => "burnup",
            Command::Risk { .. } => "risk",
            Command::Export { .. } => "export",
            Command::Import { .. } => "import",
            Command::Load { .. } => "load",
            Command::Tui { .. } => "tui",
            Command::BinUp { .. } => "bin_up",
            Command::Mcp { .. } => "mcp",
            Command::Create { .. } => "create",
            Command::List { .. } => "list",
            Command::Update { .. } => "update",
            Command::Delete { .. } => "delete",
            Command::Docs { .. } => "docs",
            Command::Tokens { .. } => "tokens",
            Command::Connect { .. } => "connect",
            Command::Completions { .. } => "completions",
        }
    }
}

/// Что создаётся командой `tasq create`.
#[derive(Subcommand)]
enum CreateWhat {
    /// Create a project in the current database
    Project {
        /// Project key used in dot-notation IDs ([A-Z0-9]{2,8}); case is normalised
        key: String,
        /// Human-readable name (default: the key)
        #[arg(long)]
        name: Option<String>,
    },
}

/// Что перечисляет команда `tasq list`.
#[derive(Subcommand)]
enum ListWhat {
    /// Projects of the current database, with live node counts
    Projects,
}

/// Что меняет команда `tasq update`.
#[derive(Subcommand)]
enum UpdateWhat {
    /// Rename or re-status a project
    Project {
        /// Project to change (default: the --project value, else the first one)
        key: Option<String>,
        /// New human-readable name
        #[arg(long)]
        name: Option<String>,
        /// New description
        #[arg(long)]
        description: Option<String>,
        /// New status: active, on_hold, completed, archived
        #[arg(long)]
        status: Option<String>,
        /// New key; every dot-ID of the project changes with it
        #[arg(long, value_name = "KEY")]
        new_key: Option<String>,
    },
}

/// Что удаляет команда `tasq delete`.
#[derive(Subcommand)]
enum DeleteWhat {
    /// Delete a project with all of its nodes, comments and history
    Project {
        /// Project to delete (default: the --project value, else the first one)
        key: Option<String>,
        /// Delete even when the project still has live nodes or is the last one
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum CommentCommand {
    /// Add a comment to a node
    Add {
        reference: String,
        content: String,
        /// Author name; defaults to $TASQ_HOLDER or `cli`
        #[arg(long, env = "TASQ_HOLDER")]
        author: Option<String>,
    },
    /// List comments of a node
    Ls {
        reference: String,
        /// Show soft-deleted comments with their reasons
        #[arg(long)]
        include_deleted: bool,
    },
    /// Rewrite a comment's text; the old text stays in the journal
    Edit {
        id: i64,
        content: String,
        /// Author name; defaults to $TASQ_HOLDER or `cli`
        #[arg(long, env = "TASQ_HOLDER")]
        author: Option<String>,
    },
    /// Soft-delete a comment; the row stays for the audit trail
    Rm {
        id: i64,
        /// Why it is removed
        #[arg(long)]
        reason: Option<String>,
    },
    /// Bring a soft-deleted comment back
    Restore { id: i64 },
}

#[derive(Subcommand)]
enum TemplateCommand {
    /// Save a template from a JSON file or inline JSON
    Save {
        name: String,
        /// Path to a JSON file with the template tree
        #[arg(long, value_name = "PATH")]
        file: Option<String>,
        /// Inline JSON (array of nodes or {"nodes": [...]})
        #[arg(long = "tree", value_name = "JSON")]
        tree: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// Template for the whole database, not for one project
        #[arg(long)]
        global: bool,
    },
    /// List templates with their variables
    Ls,
    /// Show one template with its tree
    Show { name: String },
    /// Create nodes from a template
    Apply {
        name: String,
        /// Parent node; without it the roots land at the project top level
        #[arg(long, value_name = "REF")]
        parent: Option<String>,
        /// Variable value as name=value (repeatable)
        #[arg(long = "var", value_name = "NAME=VALUE")]
        vars: Vec<String>,
    },
    /// Delete a template
    Rm { name: String },
}

#[derive(Subcommand)]
enum BulkCommand {
    /// Move several nodes to one status; failures are reported per node
    Set {
        /// Target status
        #[arg(long)]
        status: String,
        /// Node references
        #[arg(required = true, value_name = "REF")]
        refs: Vec<String>,
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum DepCommand {
    /// Add a link: `tasq dep add A B` means A waits for B
    Add {
        /// The node that waits
        from: String,
        /// The node it waits for (or the target of the relation)
        to: String,
        /// Relation kind: blocks | related | duplicates | discovered_from | split_from
        #[arg(long, default_value = "blocks")]
        kind: String,
    },
    /// Remove a link
    Rm {
        from: String,
        to: String,
        #[arg(long, default_value = "blocks")]
        kind: String,
    },
    /// List links of the project
    Ls {
        /// Only this kind
        #[arg(long)]
        kind: Option<String>,
    },
    /// Neighbourhood of a node: what it waits for, what it unblocks, Mermaid
    Graph {
        reference: String,
        /// How deep to walk the blockers chain
        #[arg(long, default_value_t = crate::edge::GRAPH_DEPTH)]
        depth: i64,
        /// Print a Mermaid diagram instead of a table
        #[arg(long)]
        mermaid: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse().normalize();
    // Замер вокруг всей работы: длительность и исход одной цифрой. Метрика пишется после того,
    // как ответ уже отдан, и её сбой не влияет на код возврата.
    let started = std::time::Instant::now();
    let result = run(&cli);
    record_call(&cli, started.elapsed(), result.as_ref().err());
    match result {
        Ok(code) => code,
        Err(err) => {
            report_error(&err, cli.json);
            ExitCode::from(1)
        }
    }
}

/// Записать метрику вызова: имя команды, длительность, исход и число повторов.
///
/// Путь к базе ищется заново: `run` мог его не найти вовсе (команда до `init`), и тогда метрики
/// просто не будет — это не ошибка. Файл метрик лежит рядом с базой (`metrics::path`), поэтому
/// запись не трогает основную базу и не мешает чтению.
fn record_call(cli: &Cli, elapsed: std::time::Duration, error: Option<&Error>) {
    let db_path = match &cli.db {
        Some(path) => path.clone(),
        None => match std::env::current_dir() {
            Ok(cwd) => match db::discover(&cwd, None) {
                Ok(path) => path,
                Err(_) => return,
            },
            Err(_) => return,
        },
    };
    let outcome = match error {
        Some(err) => err.code().to_string(),
        None => "ok".to_string(),
    };
    metrics::record(
        &db_path,
        cli.command.name(),
        elapsed,
        &outcome,
        metrics::take_retries(),
    );
}

/// Открывает базу и проект; нужен почти каждой команде.
///
/// Проект выбирается по `--project`/`TASQ_PROJECT`, иначе берётся первый по порядку
/// создания — так работают существующие базы и скрипты.
/// Соединение и проект, если он назван или единственный в базе.
///
/// `None` — проектов несколько и ни один не назван. Это законное состояние для команд, которые
/// умеют работать по всей базе (`template ls`: список по проектам и общие), и недопустимое для
/// тех, кто пишет внутрь проекта. Различать эти два случая должен вызывающий, а не `open`: он
/// отвечает за соединение, а не за политику команды.
fn open_optional(
    db_path: Option<&std::path::Path>,
    project_key: Option<&str>,
) -> Result<(Connection, Option<Project>)> {
    let cwd = std::env::current_dir()?;
    let path = db::discover(&cwd, db_path)?;
    let conn = db::open_checked(&path)?;
    let project = match project_key {
        Some(key) => Some(project::select(&conn, Some(key))?),
        None => project::first_project_if_single(&conn)?,
    };
    Ok((conn, project))
}

fn open(
    db_path: Option<&std::path::Path>,
    project_key: Option<&str>,
) -> Result<(Connection, Project)> {
    let cwd = std::env::current_dir()?;
    let path = db::discover(&cwd, db_path)?;
    let conn = db::open_checked(&path)?;
    let project = project::select(&conn, project_key)?;
    Ok((conn, project))
}

/// То же, что `open`, но соединение только для чтения.
///
/// Нужно командам, которые ничего не меняют: `ls`, `show`, `board`, `next`, `find` и подобным.
/// Разница видна при запуске волной — сто одновременных чтений против базы, которой нужна
/// миграция, теряли треть команд на «database is locked», потому что каждая бралась обновлять
/// схему. Соединение только для чтения такой возможности не имеет.
fn open_reading(
    db_path: Option<&std::path::Path>,
    project_key: Option<&str>,
) -> Result<(Connection, Project)> {
    let cwd = std::env::current_dir()?;
    let path = db::discover(&cwd, db_path)?;
    let conn = db::open_reading_checked(&path)?;
    let project = project::select(&conn, project_key)?;
    Ok((conn, project))
}

/// Соединение и проект, выведенный из аренды по токену, — для `renew` и `reserve`.
///
/// Названный `--project` здесь проверка, а не выбор: если он расходится с проектом аренды, это
/// ошибка (`PROJECT_MISMATCH`), а не переключение. Токен выдан на узел одного проекта, и другого
/// прочтения у него нет.
fn open_by_token(
    db_path: Option<&std::path::Path>,
    project_key: Option<&str>,
    token: &str,
) -> Result<(Connection, Project)> {
    let cwd = std::env::current_dir()?;
    let path = db::discover(&cwd, db_path)?;
    let conn = db::open_checked(&path)?;
    let project = lease::project_of(&conn, token)?;
    if let Some(named) = project_key
        && !named.eq_ignore_ascii_case(&project.key)
    {
        return Err(Error::ProjectMismatch {
            named: named.to_string(),
            actual: project.key.clone(),
        });
    }
    Ok((conn, project))
}

/// Соединение только для чтения и проект по ссылке на узел — для `show`, `history`, `ctx`, `time`.
fn open_ref_reading(
    db_path: Option<&std::path::Path>,
    project_key: Option<&str>,
    reference: &str,
) -> Result<(Connection, Project)> {
    let cwd = std::env::current_dir()?;
    let path = db::discover(&cwd, db_path)?;
    let conn = db::open_reading_checked(&path)?;
    let project = project::for_reference(&conn, project_key, reference)?;
    Ok((conn, project))
}

/// Горизонт хранения: момент, до которого строки считаются старыми.
///
/// Принимается дата (`2025-11-27`) или полная метка времени; дата трактуется как начало суток
/// UTC, потому что «старше года» — это про день, а не про час. Без аргумента — год назад
/// (`archive::DEFAULT_HORIZON_DAYS`): умолчание должно быть безопасным, а год — это горизонт, за
/// которым история перестаёт быть историей.
fn horizon(value: Option<&str>) -> Result<String> {
    match value {
        None => {
            let moment = time::OffsetDateTime::now_utc()
                - time::Duration::days(archive::DEFAULT_HORIZON_DAYS);
            Ok(db::iso_at(moment))
        }
        Some(text) => {
            let text = text.trim();
            // Дата без времени — начало суток; полная метка проверяется на разбор, чтобы
            // опечатка не превратилась в «перенести всё».
            if text.len() == 10 {
                // Разбор вручную: макросы `time` не включены в зависимостях, а тянуть их ради
                // одной даты незачем — формат фиксирован и проверяется по частям.
                let mut parts = text.split('-');
                let (Some(year), Some(month), Some(day), None) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    return Err(Error::InvalidValue {
                        field: "before".to_string(),
                        value: format!("{text} (expected YYYY-MM-DD)"),
                    });
                };
                let number = |part: &str| part.parse::<i32>().ok();
                let date = match (number(year), number(month), number(day)) {
                    (Some(y), Some(m), Some(d)) => time::Date::from_calendar_date(
                        y,
                        time::Month::try_from(u8::try_from(m).unwrap_or(0)).map_err(|_| {
                            Error::InvalidValue {
                                field: "before".to_string(),
                                value: format!("{text} (month out of range)"),
                            }
                        })?,
                        u8::try_from(d).unwrap_or(0),
                    )
                    .ok(),
                    _ => None,
                };
                let Some(date) = date else {
                    return Err(Error::InvalidValue {
                        field: "before".to_string(),
                        value: format!("{text} (not a valid date)"),
                    });
                };
                return Ok(db::iso_at(date.midnight().assume_utc()));
            }
            match time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
            {
                Ok(moment) => Ok(db::iso_at(moment)),
                Err(_) => Err(Error::InvalidValue {
                    field: "before".to_string(),
                    value: format!("{text} (expected YYYY-MM-DD or an RFC 3339 timestamp)"),
                }),
            }
        }
    }
}

/// Формат выходного документа: флаг → расширение `--out` → JSON.
///
/// Явный флаг важнее расширения (файл без расширения — обычное дело), расширение важнее
/// умолчания: `--out dump.yaml` без флага должен дать YAML, иначе расширение врёт. Неизвестное
/// значение — отказ, а не молчаливый JSON: пользователь просил конкретный формат.
fn export_format(flag: Option<&str>, out: Option<&std::path::Path>) -> Result<&'static str> {
    if let Some(value) = flag {
        return match value.trim().to_ascii_lowercase().as_str() {
            "json" => Ok("json"),
            "yaml" | "yml" => Ok("yaml"),
            other => Err(Error::InvalidValue {
                field: "format".to_string(),
                value: other.to_string(),
            }),
        };
    }
    let by_extension = out
        .and_then(|path| path.extension())
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    Ok(match by_extension.as_deref() {
        Some("yaml" | "yml") => "yaml",
        _ => "json",
    })
}

/// Текст документа в выбранном формате.
fn render_document(document: &serde_json::Value, format: &str) -> Result<String> {
    match format {
        "yaml" => transfer::dump_yaml(document),
        _ => Ok(serde_json::to_string_pretty(document).expect("serialisable")),
    }
}

/// Соединение и проект для команды, работающей со ссылкой на узел.
///
/// Отличие от `open`: селектора может не быть вовсе — тогда проект берётся из ключа в самой
/// ссылке (`DEV-1.1` ведёт в DEV). Без этого адреса, которые выдаёт обзор по всем проектам,
/// нельзя было бы открыть: `show DEV-1.1` отвечал бы PROJECT_REQUIRED.
fn open_ref(
    db_path: Option<&std::path::Path>,
    project_key: Option<&str>,
    reference: &str,
) -> Result<(Connection, Project)> {
    let cwd = std::env::current_dir()?;
    let path = db::discover(&cwd, db_path)?;
    let conn = db::open_checked(&path)?;
    let project = project::for_reference(&conn, project_key, reference)?;
    Ok((conn, project))
}

fn parse_status(value: &str) -> Result<Status> {
    Status::parse(value).ok_or_else(|| Error::InvalidValue {
        field: "status".to_string(),
        value: value.to_string(),
    })
}

fn parse_kind(value: &str) -> Result<Kind> {
    Kind::parse(value).ok_or_else(|| Error::InvalidValue {
        field: "kind".to_string(),
        value: value.to_string(),
    })
}

/// Собирает резервы из аргументов CLI в одном порядке: пути, шаблоны, логические ключи.
fn collect_resources(
    paths: &[String],
    globs: &[String],
    logical: &[String],
    shared: bool,
) -> Vec<resource::Resource> {
    let mut items: Vec<resource::Resource> = Vec::new();
    for value in paths {
        items.push(resource::Resource::path(value));
    }
    for value in globs {
        items.push(resource::Resource::glob(value));
    }
    for value in logical {
        items.push(resource::Resource::logical(value));
    }
    if shared {
        items = items.into_iter().map(|item| item.shared()).collect();
    }
    items
}

/// `tasq connect` — прописка сервера в конфиг клиента.
#[allow(clippy::too_many_arguments)]
fn run_connect(
    cli: &Cli,
    client: Option<&str>,
    scope: Option<&str>,
    url: Option<&str>,
    dry_run: bool,
    remove: bool,
    check: bool,
) -> Result<ExitCode> {
    let cwd = std::env::current_dir()?;

    // Без идентификатора клиента команда ничего не пишет: сначала показываем,
    // у кого вообще есть конфиг, иначе `connect` норовил бы создать файлы всем подряд.
    let Some(client_id) = client else {
        let states = connect::states(&cwd);
        if cli.json {
            print_json(&states);
        } else {
            println!(
                "{:<16} {:<8} {:<5} {:<5} path",
                "client", "scope", "file", "tasq"
            );
            for state in &states {
                println!(
                    "{:<16} {:<8} {:<5} {:<5} {}",
                    state.client,
                    state.scope,
                    if state.file_exists { "yes" } else { "no" },
                    if state.configured { "yes" } else { "no" },
                    state.path
                );
            }
            println!();
            println!("ничего не записано: укажите клиента, например `tasq connect claude-code`");
        }
        return Ok(ExitCode::SUCCESS);
    };

    let client = connect::client(client_id).ok_or_else(|| Error::InvalidValue {
        field: "client".to_string(),
        value: format!(
            "{client_id} (known: {})",
            connect::CLIENTS
                .iter()
                .map(|client| client.id)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })?;

    let scope = match scope {
        Some(value) => connect::Scope::parse(value).ok_or_else(|| Error::InvalidValue {
            field: "scope".to_string(),
            value: format!("{value} (allowed: user, project)"),
        })?,
        None => client.default_scope,
    };

    if check {
        let ok = connect::verify(client, scope, &cwd)?;
        let path = connect::path_for(client, scope, &cwd)?;
        if cli.json {
            print_json(&serde_json::json!({
                "client": client.id,
                "path": path.display().to_string(),
                "configured": ok,
            }));
        } else if ok {
            println!("{}: tasq is configured in {}", client.id, path.display());
        } else {
            println!("{}: tasq is missing from {}", client.id, path.display());
        }
        return Ok(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        });
    }

    let transport = match url {
        Some(url) => {
            // HTTP-транспорт разрешён только на петле: наружу MCP-сервер не отдаётся молча.
            let loopback = url.starts_with("http://127.0.0.1")
                || url.starts_with("http://localhost")
                || url.starts_with("http://[::1]")
                || url.starts_with("https://127.0.0.1");
            if !loopback {
                return Err(Error::InvalidValue {
                    field: "url".to_string(),
                    value: format!("{url} (loopback address required)"),
                });
            }
            connect::Transport::Http {
                url: url.to_string(),
            }
        }
        None => connect::Transport::Stdio {
            command: std::env::current_exe()?.display().to_string(),
            args: vec!["mcp".to_string()],
        },
    };

    // Удаление и правка требуют существующего файла: создавать его ради удаления бессмысленно.
    let path = connect::path_for(client, scope, &cwd)?;
    if (remove || !dry_run) && !path.is_file() && client.created_by_client {
        return Err(connect::missing_file(client, &path));
    }

    let outcome = connect::apply(client, scope, &cwd, &transport, dry_run, remove)?;

    let code = match outcome.action.as_str() {
        "manual" | "unparsable" => ExitCode::from(3),
        _ => ExitCode::SUCCESS,
    };

    if cli.json {
        print_json(&outcome);
        return Ok(code);
    }

    match outcome.action.as_str() {
        "written" => println!("{}: written to {}", outcome.client, outcome.path),
        "removed" => println!("{}: removed from {}", outcome.client, outcome.path),
        "would-write" => println!("{}: would write to {}", outcome.client, outcome.path),
        "would-remove" => println!("{}: would remove from {}", outcome.client, outcome.path),
        "unchanged" => println!("{}: already configured in {}", outcome.client, outcome.path),
        "manual" | "unparsable" => {
            println!("{}: {} not touched", outcome.client, outcome.path);
            println!("причина: формат не позволяет безопасную правку");
            if let Some(snippet) = &outcome.snippet {
                println!("{snippet}");
            }
        }
        other => println!("{}: {other} ({})", outcome.client, outcome.path),
    }
    if let Some(backup) = &outcome.backup {
        println!("backup: {backup}");
    }
    Ok(code)
}

/// Скрипт автодополнения из описания CLI.
///
/// Источник — `Cli::command()`, то есть те же определения, что разбирают аргументы: скрипт
/// не может разойтись с интерфейсом, как разошёлся бы написанный руками. Каталог для `--out`
/// создаётся сам: у bash-дополнений путь вида `~/.local/share/bash-completion/completions/tasq`
/// на чистой машине ещё не существует, и падение на этом читалось бы как поломка команды.
fn run_completions(shell: clap_complete::Shell, out: Option<&std::path::Path>) -> Result<ExitCode> {
    let mut command = Cli::command();
    let mut script: Vec<u8> = Vec::new();
    clap_complete::generate(shell, &mut command, "tasq", &mut script);

    match out {
        Some(path) => {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, &script)?;
            println!("{}", path.display());
        }
        None => print!("{}", String::from_utf8_lossy(&script)),
    }
    Ok(ExitCode::SUCCESS)
}

/// Печать «что делать дальше» с указанием, откуда взялся кандидат.
///
/// Пометка нужна, чтобы переход «в своём проекте брать нечего, предлагаю чужой» не выглядел как
/// обычная выдача: иначе человек не понимает, почему ему подсунули задачу из другого проекта,
/// и решает, что фильтр сломан.
fn print_candidates(candidates: &[edge::Candidate], origin: &[(String, edge::Origin)]) {
    if candidates.is_empty() {
        println!("nothing to pick up: every open node is blocked or leased");
        return;
    }
    let fallback: Vec<&str> = origin
        .iter()
        .filter(|(_, place)| *place == edge::Origin::Fallback)
        .map(|(key, _)| key.as_str())
        .collect();
    if !fallback.is_empty() {
        println!(
            "nothing to pick up in your project; showing the rest: {}",
            fallback.join(", ")
        );
    }
    for (index, candidate) in candidates.iter().enumerate() {
        println!(
            "{}. {:<18} {:<8} {}",
            index + 1,
            candidate.dot_id,
            candidate.priority,
            candidate.title
        );
        println!("   because {}", candidate.reason);
    }
}

/// Печать одной доски. Отдельно от `Command::Board`, потому что тем же видом печатаются
/// секции обзора по всем проектам — иначе два вида «одного и того же» расходятся.
fn print_board(board: &overview::Board) {
    // «Не доведено» печатается только когда оно есть: строка с постоянным нулём — шум.
    let incomplete_note = if board.incomplete > 0 {
        format!("  incomplete {}", board.incomplete)
    } else {
        String::new()
    };
    println!(
        "{}  open {}  done {}{incomplete_note}  overdue {}  leased {}",
        board.project, board.open, board.done, board.overdue, board.leased
    );
    for column in &board.columns {
        println!("\n{} ({})", column.status, column.count);
        for row in &column.rows {
            let mut flags = String::new();
            if row.days_overdue > 0 {
                flags.push_str(&format!(" OVERDUE {}d", row.days_overdue));
            }
            if let Some(holder) = &row.lease_holder {
                flags.push_str(&format!(" [{holder}]"));
            }
            let due = row.due_date.as_deref().unwrap_or("");
            println!(
                "  {:<14} {:<8} {:>5} {:<10} {}{}",
                row.dot_id, row.priority, row.progress, due, row.title, flags
            );
        }
    }
}

/// Отчёт «поверхность без потребителя» человеку.
///
/// Сначала вопрос, потом цифры: список инструментов и полей — это приглашение решить, а не
/// приговор. Поэтому в шапке стоит окно и оговорка про семейства, иначе «23 инструмента не
/// звались» читается как «23 лишних».
fn print_audit(audit: &audit::Audit) {
    // Знаменатель — стоимость каталога, то же число, что печатает `tasq tokens --profile full`.
    // Числитель — насколько каталог стал бы дешевле без этих инструментов. Оба из одного замера,
    // поэтому доля пересчитывается вручную и не расходится с `tokens`.
    println!(
        "window {}: the catalogue would be {} of {} tokens cheaper without them ({:.0}%)",
        audit.since,
        audit.unused_tokens,
        audit.total_tokens,
        share_percent(audit)
    );
    if !audit.metrics_present {
        // Без счётчика «не вызывалось» означало бы «не вызывало на этой машине ни разу за всё
        // время» — это другой вопрос, и путать его с окном нельзя.
        println!("no call counter yet: every tool looks unused");
    }
    if !audit.unused_tools.is_empty() {
        println!("\ntools without calls:");
        println!("  {:>6}  {:<24} cli", "tokens", "tool");
        for tool in &audit.unused_tools {
            println!(
                "  {:>6}  {:<24} {}",
                tool.tokens,
                tool.tool,
                tool.cli.as_deref().unwrap_or("-")
            );
        }
    }
    if !audit.unused_tools.is_empty() {
        // Два разных вопроса рядом, и без этой строки они читаются как один: цена в списке — сама
        // схема, а доля в шапке — разница каталогов. Сумма столбца не равна числителю, и это не
        // ошибка сложения.
        println!(
            "  (a token count is the schema alone; the share above is the catalogue difference)"
        );
    }
    if !audit.empty_fields.is_empty() {
        println!("\nfields empty in every project:");
        for field in &audit.empty_fields {
            println!("  {:<18} 0 of {}", field.field, field.total);
        }
    }
    if !audit.used_fields.is_empty() {
        println!("\nfields in use:");
        for field in &audit.used_fields {
            println!("  {:<18} {} of {}", field.field, field.filled, field.total);
        }
    }
    println!(
        "\n«never used» is a question, not a verdict: a family may simply have no occasion yet."
    );
}

/// Доля непозванного в каталоге, в процентах. Отдельной функцией, потому что делить на ноль
/// в форматной строке нельзя, а `total_tokens == 0` бывает на пустом каталоге.
fn share_percent(audit: &audit::Audit) -> f64 {
    if audit.total_tokens == 0 {
        0.0
    } else {
        100.0 * audit.unused_tokens as f64 / audit.total_tokens as f64
    }
}

fn print_json<T: serde::Serialize>(value: &T) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).expect("serialisable")
    );
}

fn progress(node: &Node) -> String {
    if node.progress_total <= 0.0 {
        return "-".to_string();
    }
    let percent = (node.progress_done / node.progress_total * 100.0).round() as i64;
    format!("{percent}%")
}

/// Путь рабочего дерева из флага `--worktree`: без значения — корень текущего репозитория.
///
/// Вне репозитория флаг БЕЗ значения отказывает, а не пишет пустую строку. Пустой путь в базе
/// неотличим от «не задано», и человек, поставивший флаг, получил бы молчаливое «ничего» —
/// то есть тот самый мягкий фолбэк, из-за которого у поля `branch` ноль заполнений на 356
/// узлов. Снять путь по-прежнему можно явно: `--worktree ""`.
fn worktree_flag(value: &Option<Option<String>>) -> Result<Option<String>> {
    match value {
        None => Ok(None),
        Some(Some(path)) => Ok(Some(path.clone())),
        Some(None) => match git::current_root() {
            Some(root) => Ok(Some(root)),
            None => Err(Error::InvalidValue {
                field: "worktree".to_string(),
                value: "no value, and this is not a git repository: pass a path, \
                        or `--worktree \"\"` to clear it"
                    .to_string(),
            }),
        },
    }
}

/// Строка без хвоста «.0»: `12` читается как двенадцать часов, `12.0` — как дробь.
fn hours_text(hours: f64) -> String {
    if (hours.fract()).abs() < f64::EPSILON {
        format!("{hours:.0}")
    } else {
        format!("{hours:.1}")
    }
}

fn line(node: &Node, indent: usize) -> String {
    let status = &node.effective_status;
    let due = node.due_date.as_deref().unwrap_or("-");
    let assignee = node.assigned_to.as_deref().unwrap_or("-");
    format!(
        "{:indent$}{:<18} {:<11} {:<8} {:<10} {:>5} {:<12} {}",
        "",
        node.dot_id,
        status,
        node.priority,
        due,
        progress(node),
        assignee,
        node.title,
        indent = indent
    )
}

fn run(cli: &Cli) -> Result<ExitCode> {
    // `connect` работает с конфигами клиентов и не требует базы: его можно запускать
    // в проекте, где `tasq init` ещё не делали.
    // `docs` тоже не нуждается в базе проекта: схема снимается с пустой временной базы.
    if let Command::Docs { out, check } = &cli.command {
        let files = docs::generate(&Cli::command())?;
        if *check {
            let mut drift = docs::check(out, &files)?;
            // Числа в документации проверяются тем же гейтом: «сколько инструментов» и «сколько
            // токенов» известны бинарю, и разойтись с ним они не имеют права. Смотрим оба файла:
            // вход (README) и нормативную часть (docs/spec.md) — числа живут и там, и там.
            let root = out
                .parent()
                .map(|dir| dir.to_path_buf())
                .unwrap_or_else(|| PathBuf::from("."));
            let readme = root.join("README.md");
            // Нормативная часть лежит рядом со справочниками, в том же каталоге, что и они.
            let spec = out.join("spec.md");
            let (tool_count, profiles) = docs::readme_facts();
            let profile_sizes = docs::profile_sizes();
            let files: Vec<PathBuf> = [readme.clone(), spec.clone()]
                .into_iter()
                .filter(|path| path.is_file())
                .collect();
            if !files.is_empty() {
                drift.extend(docs::check_facts(
                    &files,
                    tool_count,
                    &profiles,
                    &profile_sizes,
                ));
            } else if !cli.json {
                // Не молчание: при `--out` в чужой каталог README рядом нет, и это стоит
                // назвать вслух — иначе непонятно, почему числа остались непроверенными.
                eprintln!(
                    "note: {} not found next to {}, README numbers are not checked",
                    readme.display(),
                    out.display()
                );
            }
            if !drift.is_empty() {
                if cli.json {
                    print_json(&serde_json::json!({"ok": false, "drift": drift}));
                } else {
                    for item in &drift {
                        eprintln!("{item}");
                    }
                    eprintln!("run `tasq docs` to regenerate");
                }
                return Ok(ExitCode::from(3));
            }
            if cli.json {
                print_json(&serde_json::json!({
                    "ok": true,
                    "out": out.display().to_string(),
                    "files": files.len(),
                }));
            } else {
                println!("docs: up to date ({})", out.display());
            }
            return Ok(ExitCode::SUCCESS);
        }
        let written = docs::write(out, &files)?;
        if cli.json {
            let names: Vec<String> = written
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            print_json(&serde_json::json!({"ok": true, "written": names}));
            return Ok(ExitCode::SUCCESS);
        }
        for path in &written {
            println!("{}", path.display());
        }
        return Ok(ExitCode::SUCCESS);
    }

    // `completions` тоже не нуждается в базе: дополнение настраивают один раз на машине,
    // в том числе до `tasq init`, а скрипт собирается из описания CLI (clap), не из данных.
    // `bin_up` про процессы, а не про задачи: базу проекта она не открывает, и запускать её
    // можно где угодно — как раз в тот момент, когда в текущем каталоге базы нет.
    if let Command::BinUp { wait_ms } = &cli.command {
        let report = runtime::upgrade(
            &runtime::Registry::default(),
            std::time::Duration::from_millis(*wait_ms),
        );
        if cli.json {
            print_json(&report);
        } else {
            println!("{}", report.text());
        }
        // Ненулевой код, если хоть один процесс не поднялся: «обновилось не всё» — это отказ, и
        // скрипт, который ждёт обновления, обязан его увидеть.
        return Ok(if report.failed() == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        });
    }

    if let Command::Completions { shell, out } = &cli.command {
        return run_completions(*shell, out.as_deref());
    }

    if let Command::Connect {
        client,
        scope,
        url,
        dry_run,
        remove,
        check,
    } = &cli.command
    {
        return run_connect(
            cli,
            client.as_deref(),
            scope.as_deref(),
            url.as_deref(),
            *dry_run,
            *remove,
            *check,
        );
    }

    match &cli.command {
        Command::Init { key, name } => {
            let cwd = std::env::current_dir()?;
            let name = name.clone().unwrap_or_else(|| key.clone());
            // Явный путь (`--db` или `TASQ_DB`) уважается и здесь: иначе флаг работал бы
            // для всех команд, кроме той, которая создаёт базу.
            let outcome = match cli.db.as_deref() {
                Some(path) => {
                    let path = if path.is_absolute() {
                        path.to_path_buf()
                    } else {
                        cwd.join(path)
                    };
                    db::init_at(&path, key, &name)?
                }
                None => db::init(&cwd, key, &name)?,
            };
            if cli.json {
                print_json(&outcome);
            } else {
                println!("database: {}", outcome.db_path);
                println!("schema:   v{}", outcome.schema_version);
                println!(
                    "project:  {} ({})",
                    outcome.project_key,
                    if outcome.project_created {
                        "created"
                    } else {
                        "already present"
                    }
                );
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Create { what } => match what {
            CreateWhat::Project { key, name } => {
                let cwd = std::env::current_dir()?;
                let path = db::discover(&cwd, cli.db.as_deref())?;
                let mut conn = db::open_checked(&path)?;
                let project = project::create(&mut conn, key, name.as_deref())?;
                if cli.json {
                    print_json(&project);
                } else {
                    println!("created project {} ({})", project.key, project.name);
                    println!();
                    println!("to work in it, pass the key explicitly:");
                    println!("  tasq --project {} ls", project.key);
                    println!("  export TASQ_PROJECT={}", project.key);
                }
                Ok(ExitCode::SUCCESS)
            }
        },

        Command::List { what } => match what {
            ListWhat::Projects => {
                let cwd = std::env::current_dir()?;
                let path = db::discover(&cwd, cli.db.as_deref())?;
                let conn = db::open_reading_checked(&path)?;
                let projects = project::list(&conn)?;
                if cli.json {
                    print_json(&projects);
                    return Ok(ExitCode::SUCCESS);
                }
                if projects.is_empty() {
                    println!("no projects; create one with `tasq create project KEY`");
                    return Ok(ExitCode::SUCCESS);
                }
                // Пометка активного проекта: иначе список не отвечает на вопрос,
                // в каком проекте пройдёт следующая команда.
                let active = project::select(&conn, cli.project.as_deref()).ok();
                println!(
                    "{:<4} {:<10} {:<10} {:>5}  name",
                    "", "key", "status", "nodes"
                );
                for item in &projects {
                    let mark = match &active {
                        Some(current) if current.id == item.id => "*",
                        _ => " ",
                    };
                    println!(
                        "{mark:<4} {:<10} {:<10} {:>5}  {}",
                        item.key, item.status, item.nodes, item.name
                    );
                }
                Ok(ExitCode::SUCCESS)
            }
        },

        Command::Update { what } => match what {
            UpdateWhat::Project {
                key,
                name,
                description,
                status,
                new_key,
            } => {
                let cwd = std::env::current_dir()?;
                let path = db::discover(&cwd, cli.db.as_deref())?;
                let mut conn = db::open_checked(&path)?;
                // Порядок: явный ключ, затем глобальный --project, затем проект по умолчанию.
                let target = key.as_deref().or(cli.project.as_deref());
                let patch = project::Patch {
                    name: name.as_deref(),
                    description: description.as_deref(),
                    status: status.as_deref(),
                    key: new_key.as_deref(),
                };
                let (updated, previous_key) = project::update(&mut conn, target, &patch)?;
                if cli.json {
                    print_json(&serde_json::json!({
                        "project": updated,
                        "previous_key": previous_key,
                        "nodes": project::live_nodes(&conn, &updated)?,
                    }));
                    return Ok(ExitCode::SUCCESS);
                }
                if updated.key == previous_key {
                    println!("updated project {} ({})", updated.key, updated.name);
                } else {
                    let nodes = project::live_nodes(&conn, &updated)?;
                    println!(
                        "project {} renamed to {} ({}, {} node(s))",
                        previous_key, updated.key, updated.name, nodes
                    );
                    if nodes > 0 {
                        // Ключ входит в dot-ID, поэтому переименование ключа меняет все адреса.
                        println!(
                            "all dot-IDs of this project now start with {}-",
                            updated.key
                        );
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
        },

        Command::Delete { what } => match what {
            DeleteWhat::Project { key, force } => {
                let cwd = std::env::current_dir()?;
                let path = db::discover(&cwd, cli.db.as_deref())?;
                let mut conn = db::open_checked(&path)?;
                let target = key.as_deref().or(cli.project.as_deref());
                let nodes = {
                    let project = project::select(&conn, target)?;
                    project::live_nodes(&conn, &project)?
                };
                let removed = project::delete(&mut conn, target, *force)?;
                if cli.json {
                    print_json(&serde_json::json!({
                        "deleted": removed.key,
                        "name": removed.name,
                        "nodes": nodes,
                    }));
                    return Ok(ExitCode::SUCCESS);
                }
                println!(
                    "deleted project {} ({}) with {} live node(s)",
                    removed.key, removed.name, nodes
                );
                println!("remaining: {}", project::known_keys(&conn)?);
                Ok(ExitCode::SUCCESS)
            }
        },

        Command::Stat {
            since,
            prune,
            unused,
        } => {
            let cwd = std::env::current_dir()?;
            let path = db::discover(&cwd, cli.db.as_deref())?;
            let since = metrics::parse_window(since.as_deref())?;
            if *unused {
                let audit = audit::report(&path, &since)?;
                if cli.json {
                    print_json(&audit);
                } else {
                    print_audit(&audit);
                }
                return Ok(ExitCode::SUCCESS);
            }
            let report = metrics::report(&path, &since, *prune)?;
            if cli.json {
                print_json(&report);
                return Ok(ExitCode::SUCCESS);
            }
            if !report.present {
                // Пустой отчёт — ответ, а не ошибка: метрик ещё не было.
                println!("no metrics yet ({})", report.metrics_path);
                return Ok(ExitCode::SUCCESS);
            }
            println!(
                "since {}: {} call(s), {} failure(s), {} lock retry(ies), {} мс всего",
                report.since, report.calls, report.failures, report.retries, report.total_ms
            );
            if report.pruned > 0 {
                println!(
                    "pruned: {} row(s) older than {} days",
                    report.pruned,
                    metrics::KEEP_DAYS
                );
            }
            if report.interactive_runs > 0 {
                // Отдельной строкой и без миллисекунд: это число запусков программы, а не вызовов
                // трекера, и складывать его с ними нельзя.
                println!(
                    "interactive: {} run(s), duration not measured (time spent at the screen)",
                    report.interactive_runs
                );
            }
            if !report.by_outcome.is_empty() {
                println!("\noutcomes:");
                for row in &report.by_outcome {
                    println!("  {:<28} {:>6}", row.outcome, row.calls);
                }
            }
            if let Some(leases) = &report.leases {
                // Доля идёт рядом с абсолютным числом: «10 истекло» читается как норма при сотне
                // закрытий и как тревога при пятнадцати, и без знаменателя эти случаи неотличимы.
                let share = match leases.expired_share {
                    Some(value) => format!(" ({value:.0}% of closed)"),
                    None => String::new(),
                };
                println!(
                    "leases:    {} live, {} expired open, {} expired in window{}, {} reservation(s); journal {} КБ",
                    leases.live,
                    leases.expired_open,
                    leases.expired_in_window,
                    share,
                    leases.reservations,
                    leases.journal_bytes / 1024
                );
            }
            if !report.by_operation.is_empty() {
                println!("\noperations:");
                println!(
                    "  {:<20} {:>6} {:>8} {:>8} {:>8} {:>8}",
                    "operation", "calls", "p50", "p95", "max", "failed"
                );
                for row in &report.by_operation {
                    println!(
                        "  {:<20} {:>6} {:>8} {:>8} {:>8} {:>8}",
                        row.operation, row.calls, row.p50_ms, row.p95_ms, row.max_ms, row.failures
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Compact { before, dry_run } => {
            let cwd = std::env::current_dir()?;
            let path = db::discover(&cwd, cli.db.as_deref())?;
            let cutoff = horizon(before.as_deref())?;
            let mut conn = db::open_checked(&path)?;
            let report = archive::compact(&mut conn, &path, &cutoff, *dry_run)?;
            if cli.json {
                print_json(&report);
                return Ok(ExitCode::SUCCESS);
            }
            let verb = if report.dry_run {
                "would move"
            } else {
                "moved"
            };
            println!(
                "{verb}: {} history row(s), {} log row(s) older than {}",
                report.history_rows, report.log_rows, report.before
            );
            if report.dry_run {
                println!(
                    "database: {} ({} КБ), estimate after: {} КБ",
                    report.db_path,
                    report.bytes_before / 1024,
                    report.bytes_after / 1024
                );
                println!(
                    "run without --dry-run to move them into {}",
                    report.archive_path
                );
            } else {
                println!(
                    "database: {} КБ -> {} КБ (freed {} КБ), archive: {} КБ",
                    report.bytes_before / 1024,
                    report.bytes_after / 1024,
                    report.freed() / 1024,
                    report.archive_bytes / 1024
                );
                println!("archive: {}", report.archive_path);
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Migrate => {
            let cwd = std::env::current_dir()?;
            let path = db::discover(&cwd, cli.db.as_deref())?;
            let outcome = db::migrate(&path)?;
            if cli.json {
                print_json(&outcome);
                return Ok(ExitCode::SUCCESS);
            }
            if outcome.applied {
                println!(
                    "schema: v{} -> v{} ({})",
                    outcome.from, outcome.to, outcome.db_path
                );
            } else {
                // Второй запуск в скрипте обновления — обычное дело, и он не должен выглядеть
                // как работа: «ничего не делал» — это тоже ответ.
                println!(
                    "schema: v{}, nothing to do ({})",
                    outcome.to, outcome.db_path
                );
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Doctor { check: _, gc } => {
            let cwd = std::env::current_dir()?;
            let path = db::discover(&cwd, cli.db.as_deref())?;
            let report = db::doctor(&path)?;
            // С `--gc --json` отчёт и итог уборки печатаются ОДНИМ документом: два JSON
            // подряд — не JSON, и потребитель ломается на разборе.
            let mut gc_outcome: Option<(usize, usize)> = None;
            if cli.json && !*gc {
                print_json(&report);
            } else if !cli.json {
                println!("database:  {}", report.db_path);
                println!(
                    "schema:    v{} (supported v{}){}",
                    report.schema_version,
                    report.supported_version,
                    if report.schema_outdated {
                        " — outdated, run `tasq migrate`"
                    } else {
                        ""
                    }
                );
                println!("integrity: {}", report.integrity);
                println!(
                    "foreign keys: {} violation(s)",
                    report.foreign_key_violations
                );
                println!(
                    "data:      {} project(s), {} node(s), {} live lease(s)",
                    report.projects, report.nodes, report.live_attempts
                );
                if report.metrics_bytes > 0 {
                    println!(
                        "metrics:   {} КБ (tasq stat — что и сколько раз звали)",
                        report.metrics_bytes / 1024
                    );
                }
                if report.archive.present {
                    println!(
                        "archive:   {} ({} КБ, {} history row(s), {} log row(s) moved out)",
                        report.archive.archive_path,
                        report.archive.bytes / 1024,
                        report.archive.history_rows,
                        report.archive.log_rows
                    );
                }
                if report.expired_attempts > 0 {
                    println!(
                        "stale:     {} expired attempt(s), {} orphan reservation(s)",
                        report.expired_attempts, report.orphan_reservations
                    );
                }
                // Глубина: узлы за пределом не чинятся молча — их называет отчёт.
                if report.nodes_beyond_depth > 0 {
                    println!(
                        "deep:      {} node(s) deeper than {} level(s); progress counts them to {} levels only",
                        report.nodes_beyond_depth,
                        tasq::node::MAX_DEPTH,
                        tasq::node::MAX_DEPTH
                    );
                }
                println!(
                    "progress:  scan bound {} row(s) = {} node(s) x {} level(s) plus self",
                    report.progress_scan_bound,
                    report.nodes,
                    tasq::node::MAX_DEPTH
                );
                println!("status:    {}", if report.ok { "ok" } else { "FAILED" });
            }
            if *gc {
                let cwd = std::env::current_dir()?;
                let path = db::discover(&cwd, cli.db.as_deref())?;
                let mut conn = db::open_checked(&path)?;
                // `doctor` смотрит базу целиком, поэтому и уборка идёт по всем проектам.
                //
                // Раньше здесь стоял `project::select`, и в базе с двумя проектами
                // `doctor --gc` без `--project` отказывал PROJECT_REQUIRED — то есть
                // глобальная проверка требовала выбрать один проект, чтобы прибрать мусор
                // во всех. Явный `--project` по-прежнему сужает уборку до одного.
                let projects = match cli.project.as_deref() {
                    Some(key) => vec![project::select(&conn, Some(key))?],
                    None => {
                        let listed = project::list(&conn)?;
                        let mut projects = Vec::with_capacity(listed.len());
                        for summary in &listed {
                            projects.push(project::by_key(&conn, &summary.key)?.ok_or_else(
                                || {
                                    Error::ProjectNotFound {
                                        key: summary.key.clone(),
                                        known: project::known_keys(&conn)
                                            .unwrap_or_else(|_| "unknown".to_string()),
                                    }
                                },
                            )?);
                        }
                        projects
                    }
                };
                let mut closed = 0;
                let mut unblocked = 0;
                for project in &projects {
                    closed += lease::gc(&mut conn, project)?;
                    unblocked += edge::clear_stale_blocked(&mut conn, project)?;
                }
                gc_outcome = Some((closed, unblocked));
            }
            if let Some((closed, unblocked)) = gc_outcome {
                if cli.json {
                    print_json(&serde_json::json!({
                        "report": report,
                        "expired_attempts_closed": closed,
                        "stale_blocked_cleared": unblocked,
                    }));
                } else {
                    println!("closed {closed} expired attempt(s)");
                    if unblocked > 0 {
                        println!("returned {unblocked} node(s) from blocked to todo");
                    }
                }
            }
            Ok(if report.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }

        Command::Add {
            title,
            parent,
            kind,
            desc,
            priority,
            due,
            weight,
            estimate,
            source,
            branch,
            no_branch,
            worktree,
            tags,
        } => {
            let (mut conn, project) = open(cli.db.as_deref(), cli.project.as_deref())?;
            let kind = match kind {
                Some(value) => Some(parse_kind(value)?),
                None => None,
            };
            // Ветка ставится сама, если процесс внутри репозитория: замер по четырём проектам
            // показал ноль заполнений из 356 узлов — флаг `--branch` никто не помнит, а поле
            // при этом связано с фильтром `ls --branch`. Вне git значения нет, и это не ошибка:
            // придумывать ветку там не из чего. `--no-branch` — явный отказ.
            let branch_value = if *no_branch {
                None
            } else {
                git::resolve(branch.as_ref()).or_else(git::current_branch)
            };
            // Путь дерева: флаг без значения — корень репозитория, вне git — отказ с названным
            // флагом. Пустая строка при создании значит «не задано», поэтому молчаливое «ничего
            // не записалось» читалось бы как «путь уже стоит».
            let worktree_value = worktree_flag(worktree)?;
            let created = node::create(
                &mut conn,
                &project,
                NewNode {
                    parent: parent.as_deref(),
                    title,
                    kind,
                    description: desc.as_deref(),
                    priority: priority.as_deref(),
                    due_date: due.as_deref(),
                    estimated_hours: *estimate,
                    weight: *weight,
                    source_ref: source.as_deref(),
                    branch: branch_value.as_deref(),
                    worktree: worktree_value.as_deref(),
                    tags: (!tags.is_empty()).then_some(tags.as_slice()),
                },
            )?;
            if cli.json {
                print_json(&created);
            } else {
                println!("{}", line(&created, 0));
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Show { reference, tree } => {
            let (conn, project) =
                open_ref_reading(cli.db.as_deref(), cli.project.as_deref(), reference)?;
            if *tree {
                let nodes = node::subtree(&conn, &project, reference)?;
                let root_depth = nodes.first().map(|n| n.depth).unwrap_or(0);
                if cli.json {
                    print_json(&nodes);
                } else {
                    for node in &nodes {
                        let indent = ((node.depth - root_depth) as usize) * 2;
                        println!("{}", line(node, indent));
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }
            let (_, node) = node::resolve_shown(&conn, &project, reference)?;
            if cli.json {
                print_json(&node);
                return Ok(ExitCode::SUCCESS);
            }
            println!("{}", node.dot_id);
            println!("title     {}", node.title);
            println!("kind      {}", node.kind);
            println!(
                "status    {} (stored {})",
                node.effective_status, node.status
            );
            println!("priority  {}", node.priority);
            if let Some(due) = &node.due_date {
                println!("due       {due}");
            }
            if let Some(assignee) = &node.assigned_to {
                println!("assignee  {assignee}");
            }
            println!(
                "progress  {}/{} ({})",
                node.progress_done,
                node.progress_total,
                progress(&node)
            );
            // Оценка контейнера — из детей: печатать своё значение рядом с суммой значило бы
            // дать два ответа на один вопрос. Остаток назван отдельно, потому что сумма —
            // входной факт, а не «сколько осталось».
            if node.estimate_is_derived() {
                println!(
                    "estimate  {}h из детей (открыто {}h)",
                    hours_text(node.child_hours.unwrap_or(0.0)),
                    hours_text(node.estimate_open().unwrap_or(0.0)),
                );
                if let Some(own) = node.estimated_hours {
                    println!("          своя {own}h не в счёте: у узла есть дети");
                }
            } else if let Some(hours) = node.estimated_hours {
                println!("estimate  {hours}h");
            }
            if let Some(source) = &node.source_ref {
                println!("source    {source}");
            }
            if let Some(branch) = &node.branch {
                println!("branch    {branch}");
            }
            // Метки и свободные поля печатаются, только когда они есть: пустая строка «tags -»
            // в каждой карточке — шум, из-за которого перестают читать остальные строки.
            if !node.tags.is_empty() {
                println!("tags      {}", node.tags.join(", "));
            }
            if !node.metadata.is_empty() {
                let pairs = node
                    .metadata
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("meta      {pairs}");
            }
            if let Some(lease) = &node.lease_holder {
                println!(
                    "lease     {lease} until {}",
                    node.lease_expires_at.as_deref().unwrap_or("?")
                );
            }
            if node.description_locked {
                println!("desc      (locked)");
            }
            // Почему узел заблокирован. Раньше это знание жило только в `dep graph`: карточка
            // говорила «blocked» и молчала о виновнике, поэтому причину приходилось искать
            // отдельной командой — или не искать вовсе.
            let blocked_by = edge::graph(&conn, &project, &node.dot_id, 1)?.blocked_by;
            if !blocked_by.is_empty() {
                println!("blocked by");
                for blocker in blocked_by {
                    println!(
                        "          {} {} ({})",
                        blocker.dot_id, blocker.title, blocker.status
                    );
                }
            }
            if let Some(description) = &node.description {
                println!("--- description ---");
                println!("{description}");
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Ls {
            parent,
            status,
            assignee,
            overdue,
            archived,
            deleted,
            no_done,
            except_project,
            branch,
            tag,
            fields,
            offset,
            limit,
        } => {
            // `ls` — обзорная команда: без селектора в базе с несколькими проектами
            // показываются все (узел опознаётся по ключу в dot-ID), `--project all` — явно.
            let cwd = std::env::current_dir()?;
            let path = db::discover(&cwd, cli.db.as_deref())?;
            let conn = db::open_reading_checked(&path)?;
            // Незнакомое значение фильтра — отказ: молча выданный полный список читается
            // как «таких узлов нет» и уводит в сторону.
            if let Some(value) = status {
                parse_status(value)?;
            }
            // Опечатка в ключе исключения иначе выглядит как «проект и так не показывался»:
            // отказ до чтения узлов.
            for key in except_project {
                if project::by_key(&conn, key)?.is_none() {
                    return Err(Error::ProjectNotFound {
                        key: key.clone(),
                        known: project::known_keys(&conn)?,
                    });
                }
            }
            let excluded: Vec<String> = except_project.clone();
            // Пустое значение `--branch` — это текущая ветка из git. Вне репозитория значения
            // нет: фильтр не включается, и об этом говорится прямо — молча выданный полный
            // список читался бы как «в этой ветке лежит весь проект».
            let branch_filter = git::resolve(branch.as_ref());
            // Замечание печатается и в `--json`: поток ошибок не портит документ, а молчание
            // в этом месте оставило бы человека с полным списком и без объяснения, почему
            // фильтр не сработал.
            if matches!(branch, Some(None)) && branch_filter.is_none() {
                eprintln!("note: --branch without a value and no git branch here; filter is off");
            }
            let nodes = match project::scope(&conn, cli.project.as_deref())? {
                project::Scope::One(project) => node::list(
                    &conn,
                    &project,
                    &Filter {
                        parent: parent.as_deref(),
                        status: status.as_deref(),
                        exclude_projects: &excluded,
                        exclude_done: *no_done,
                        assignee: assignee.as_deref(),
                        branch: branch_filter.as_deref(),
                        tag: tag.as_deref(),
                        overdue: *overdue,
                        include_archived: *archived,
                        include_deleted: *deleted,
                        limit: *limit,
                        offset: *offset,
                    },
                )?,
                project::Scope::All => node::list_all(
                    &conn,
                    &Filter {
                        parent: parent.as_deref(),
                        status: status.as_deref(),
                        exclude_projects: &excluded,
                        exclude_done: *no_done,
                        assignee: assignee.as_deref(),
                        branch: branch_filter.as_deref(),
                        tag: tag.as_deref(),
                        overdue: *overdue,
                        include_archived: *archived,
                        include_deleted: *deleted,
                        limit: *limit,
                        offset: *offset,
                    },
                )?,
            };
            let selected = match fields {
                Some(raw) => Some(node::parse_fields(raw)?),
                None => None,
            };
            if cli.json {
                match &selected {
                    Some(fields) => {
                        let rows: Vec<serde_json::Value> = nodes
                            .iter()
                            .map(|node| node::project_json(node, fields))
                            .collect();
                        print_json(&rows);
                    }
                    None => print_json(&nodes),
                }
                return Ok(ExitCode::SUCCESS);
            }
            if nodes.is_empty() {
                println!("no nodes; create one with `tasq add \"title\"`");
                return Ok(ExitCode::SUCCESS);
            }
            let mut current_root = String::new();
            for node in &nodes {
                let indent = ((node.depth - 1) as usize) * 2;
                if node.depth == 1 {
                    current_root = node.path.clone();
                }
                let _ = &current_root;
                println!("{}", line(node, indent));
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Set {
            reference,
            title,
            desc,
            status,
            priority,
            due,
            assignee,
            weight,
            hours,
            source_ref,
            token,
            branch,
            no_branch,
            worktree,
            force,
            lock_desc,
            unlock_desc,
            tag,
            untag,
            tags,
            meta,
            meta_remove,
        } => {
            let (mut conn, project) =
                open_ref(cli.db.as_deref(), cli.project.as_deref(), reference)?;
            let status = match status {
                Some(value) => Some(parse_status(value)?),
                None => None,
            };
            let description_locked = if *lock_desc {
                Some(true)
            } else if *unlock_desc {
                Some(false)
            } else {
                None
            };
            // Три состояния ветки, и все три значат разное: не трогать, поставить (пустое
            // значение — текущая ветка из git), снять. Пустая строка вместо «снять» была бы
            // молчаливой записью пустоты в поле, которое потом никто не отличит от непустого.
            let branch_value: Option<String> = if *no_branch {
                Some(String::new())
            } else {
                git::resolve(branch.as_ref())
            };
            // Метки: `--tags` заменяет набор, `--tag`/`--untag` правят поштучно. Разбор `--meta`
            // здесь, а не в библиотеке: `set` — единственное место, где ключ приходит строкой
            // «key=value», и второй разбор в библиотеке разошёлся бы с этим.
            let mut meta_set: Vec<(String, String)> = Vec::new();
            for pair in meta {
                let (key, value) = pair.split_once('=').ok_or_else(|| Error::InvalidValue {
                    field: "--meta".to_string(),
                    value: format!("{pair}: expected key=value"),
                })?;
                meta_set.push((key.trim().to_string(), value.to_string()));
            }
            let tags_set: Option<Vec<String>> = tags.as_ref().map(|list| {
                list.split(',')
                    .map(|tag| tag.trim().to_string())
                    .filter(|tag| !tag.is_empty())
                    .collect()
            });
            // Право аренды проверяется до записи: токен обязан быть живым и указывать на этот же
            // узел, иначе любой `--token` разрешал бы ставить в работу чужую задачу.
            let lease_node = match token.as_deref() {
                Some(value) => crate::lease::live_node(&conn, &project, value)?,
                None => None,
            };
            // Путь дерева считаем до `Patch`: строку надо держать, пока живёт заимствование.
            let worktree_value: Option<String> = worktree_flag(worktree)?;
            let updated = node::update(
                &mut conn,
                &project,
                reference,
                Patch {
                    // Без значения — корень текущего репозитория: путь, который человек почти
                    // всегда имеет в виду. Вне репозитория — явная пустая строка, а не догадка.
                    // `Some(None)` — флаг без значения: корень текущего репозитория. Вне git
                    // это пустая строка, то есть явное «снять путь», а не догадка о каталоге.
                    worktree: worktree_value.as_deref(),
                    title: title.as_deref(),
                    description: desc.as_deref(),
                    status,
                    priority: priority.as_deref(),
                    assigned_to: assignee.as_deref(),
                    due_date: due.as_deref(),
                    weight: *weight,
                    estimated_hours: *hours,
                    source_ref: source_ref.as_deref(),
                    branch: branch_value.as_deref(),
                    tag_add: tag,
                    tag_remove: untag,
                    tags: tags_set.as_deref(),
                    meta_set: &meta_set,
                    meta_remove,
                    force: *force,
                    description_locked,
                    lease: lease_node,
                    actor: None,
                },
            )?;
            if cli.json {
                print_json(&updated);
            } else {
                println!("{}", line(&updated, 0));
            }
            // Предупреждение, а не отказ: значение сохраняется (человек мог выставить его
            // раньше, чем завёл детей), но показано не будет — оценка контейнера считается
            // из детей. Молча принять цифру и не показать её — худший из вариантов.
            if hours.is_some() && updated.estimate_is_derived() && !cli.json {
                eprintln!(
                    "note: у {} есть дети — оценка считается из них ({}h); своё значение сохранено, \
                     но не показывается",
                    updated.dot_id,
                    hours_text(updated.child_hours.unwrap_or(0.0))
                );
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Mv {
            reference,
            parent,
            to_project,
            renumber,
        } => {
            let (mut conn, project) =
                open_ref(cli.db.as_deref(), cli.project.as_deref(), reference)?;
            // Два вида переноса — два разных ответа, поэтому и ветки разные: обычный `mv`
            // возвращает узел, перенос в проект возвращает ОТЧЁТ (прежний адрес, новый адрес,
            // сколько ссылок переписано). Один общий ответ заставил бы гадать, что произошло.
            if let Some(key) = to_project {
                let report = node::move_to_project(
                    &mut conn,
                    &project,
                    reference,
                    key,
                    parent.as_deref(),
                    *renumber,
                )?;
                if cli.json {
                    print_json(&report);
                    return Ok(ExitCode::SUCCESS);
                }
                println!(
                    "{} -> {}   {} node(s), {} re-kinded, references updated: {} node(s), \
                     {} comment(s)",
                    report.previous_dot_id,
                    report.dot_id,
                    report.nodes,
                    report.rekinded,
                    report.references.nodes,
                    report.references.comments,
                );
                return Ok(ExitCode::SUCCESS);
            }
            let moved =
                node::move_node(&mut conn, &project, reference, parent.as_deref(), *renumber)?;
            if cli.json {
                print_json(&moved);
            } else {
                println!("{}", line(&moved, 0));
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Rm { reference } => {
            let (mut conn, project) =
                open_ref(cli.db.as_deref(), cli.project.as_deref(), reference)?;
            node::delete(&mut conn, &project, reference)?;
            if cli.json {
                print_json(&serde_json::json!({ "deleted": true, "ref": reference }));
            } else {
                println!("removed {reference}");
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Restore { reference } => {
            let (mut conn, project) =
                open_ref(cli.db.as_deref(), cli.project.as_deref(), reference)?;
            let restored = node::restore(&mut conn, &project, reference)?;
            if cli.json {
                print_json(&restored);
            } else {
                println!("restored {}", restored.dot_id);
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Archive {
            reference,
            undo,
            status,
            dry_run,
        } => {
            match (reference.as_deref(), status.as_deref()) {
                (Some(_), Some(_)) => Err(Error::InvalidValue {
                    field: "reference".to_string(),
                    value: "give a reference or --status, not both".to_string(),
                }),
                (None, None) => Err(Error::InvalidValue {
                    field: "reference".to_string(),
                    value: "give a reference or --status".to_string(),
                }),
                (Some(reference), None) => {
                    if *dry_run {
                        // У ссылки «что было бы» — это размер поддерева, то есть число, которое
                        // человек и так видит в `show --tree`. Отказ честнее, чем флаг, который
                        // ничего не меняет, но и ничего не добавляет.
                        return Err(Error::InvalidValue {
                            field: "--dry-run".to_string(),
                            value: "only works with --status".to_string(),
                        });
                    }
                    let (mut conn, project) =
                        open_ref(cli.db.as_deref(), cli.project.as_deref(), reference)?;
                    let affected = node::archive(&mut conn, &project, reference, *undo)?;
                    if cli.json {
                        print_json(&serde_json::json!({
                            "affected": affected,
                            "archived": !*undo,
                            "ref": reference,
                        }));
                    } else {
                        println!(
                            "{} {affected} node(s)",
                            if *undo { "unarchived" } else { "archived" }
                        );
                    }
                    Ok(ExitCode::SUCCESS)
                }
                (None, Some(status)) => {
                    let wanted = parse_status(status)?;
                    let cwd = std::env::current_dir()?;
                    let path = db::discover(&cwd, cli.db.as_deref())?;
                    let mut conn = db::open_checked(&path)?;
                    let projects = match project::scope(&conn, cli.project.as_deref())? {
                        project::Scope::One(project) => vec![project],
                        project::Scope::All => project::list(&conn)?
                            .into_iter()
                            .map(|summary| project::select(&conn, Some(&summary.key)))
                            .collect::<Result<Vec<_>>>()?,
                    };
                    let mut reports = Vec::new();
                    for project in &projects {
                        reports.push(node::archive_batch(
                            &mut conn, project, &wanted, *undo, *dry_run,
                        )?);
                    }
                    if cli.json {
                        print_json(&reports);
                    } else {
                        for report in &reports {
                            println!(
                                "{} {}: {} node(s) in {} subtree(s){}",
                                if report.archived {
                                    if report.dry_run {
                                        "would archive"
                                    } else {
                                        "archived"
                                    }
                                } else if report.dry_run {
                                    "would unarchive"
                                } else {
                                    "unarchived"
                                },
                                report.project,
                                report.affected,
                                report.refs.len(),
                                if report.refs.is_empty() {
                                    " (nothing matched)"
                                } else {
                                    ""
                                }
                            );
                            for reference in &report.refs {
                                println!("  {reference}");
                            }
                        }
                    }
                    Ok(ExitCode::SUCCESS)
                }
            }
        }

        // Проверка текста перед записью. Кода возврата мало: агент читает замечания, а человек —
        // номер строки, поэтому печатается и то и другое, а код 1 значит «есть замечания».
        Command::Lint { reference, text } => {
            let (conn, project) = match reference.as_deref() {
                Some(reference) => {
                    open_ref_reading(cli.db.as_deref(), cli.project.as_deref(), reference)?
                }
                None => open_reading(cli.db.as_deref(), cli.project.as_deref())?,
            };
            let body = match (text.as_deref(), reference.as_deref()) {
                (Some(text), Some(_)) | (Some(text), None) => text.to_string(),
                (None, Some(reference)) => node::resolve(&conn, &project, reference)?
                    .description
                    .unwrap_or_default(),
                (None, None) => {
                    use std::io::Read;
                    let mut buffer = String::new();
                    std::io::stdin().read_to_string(&mut buffer)?;
                    buffer
                }
            };
            // Ссылки проверяются по базе: адрес, которого нет, — это опечатка, а не стиль.
            // Ключи проектов передаются линтеру, чтобы `UTF-16` в тексте не считалось ссылкой.
            let keys = project::keys(&conn)?;
            let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
            let exists = |dot: &str| node::address_exists(&conn, dot).unwrap_or(false);
            let findings = lint::lint(&body, &key_refs, Some(&exists));
            if cli.json {
                print_json(&serde_json::json!({
                    "findings": findings,
                    "count": findings.len(),
                }));
            } else if findings.is_empty() {
                println!("разметка чистая");
            } else {
                for finding in &findings {
                    println!(
                        "строка {}: {}: {}",
                        finding.line, finding.rule, finding.message
                    );
                }
                println!("замечаний: {}", findings.len());
            }
            Ok(if findings.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }

        Command::Log {
            limit,
            entity,
            action,
        } => {
            let (conn, project) = open_reading(cli.db.as_deref(), cli.project.as_deref())?;
            let records = activity::recent_filtered(
                &conn,
                project.id,
                *limit,
                activity::Filter {
                    entity: entity.as_deref(),
                    action: action.as_deref(),
                },
            )?;
            if cli.json {
                print_json(&records);
                return Ok(ExitCode::SUCCESS);
            }
            for record in &records {
                let target = record.dot_id.as_deref().unwrap_or("-");
                let change = match (&record.old_value, &record.new_value) {
                    (Some(old), Some(new)) => format!("{old} -> {new}"),
                    (None, Some(new)) => format!("-> {new}"),
                    (Some(old), None) => format!("{old} ->"),
                    (None, None) => String::new(),
                };
                let detail = match (record.summary.as_deref(), change.is_empty()) {
                    (Some(summary), false) => format!("{summary}  [{change}]"),
                    (Some(summary), true) => summary.to_string(),
                    (None, _) => change,
                };
                // Сущность отдельной колонкой: без неё `create` у узла и у комментария —
                // одна и та же строка, и по логу нельзя посчитать ни то, ни другое.
                println!(
                    "{} {:<8} {:<10} {:<12} {}",
                    record.created_at, record.entity_type, record.action, target, detail
                );
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::History { reference } => {
            let (conn, project) =
                open_ref_reading(cli.db.as_deref(), cli.project.as_deref(), reference)?;
            let (_, node) = node::resolve_shown(&conn, &project, reference)?;
            let timeline = history::timeline(&conn, node.id)?;
            if cli.json {
                print_json(&serde_json::json!({
                    "dot_id": node.dot_id,
                    "status": node.status,
                    "transitions": timeline,
                }));
                return Ok(ExitCode::SUCCESS);
            }
            if timeline.is_empty() {
                // Пустая история — не «ничего не было», а «мы не знаем»: у узла, созданного
                // до схемы v4, истории нет вовсе, и сказать об этом честнее, чем напечатать
                // пустоту, которую прочтут как «статус не менялся».
                println!("{}: status history is unknown (no records)", node.dot_id);
                return Ok(ExitCode::SUCCESS);
            }
            println!("{}  {}", node.dot_id, node.status);
            for transition in &timeline {
                let from = transition.from.as_deref().unwrap_or("-");
                println!(
                    "  {}  {:<12} -> {:<12}  {:<28} {}",
                    transition.at,
                    from,
                    transition.to,
                    transition.reason,
                    transition.actor.as_deref().unwrap_or("-")
                );
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Claim {
            reference,
            holder,
            ttl,
            steal,
            force,
            checkpoint,
            reserve,
            reserve_glob,
            reserve_logical,
            shared,
        } => {
            let (mut conn, project) =
                open_ref(cli.db.as_deref(), cli.project.as_deref(), reference)?;
            let holder = holder.clone().unwrap_or_else(|| "cli".to_string());
            let resources = collect_resources(reserve, reserve_glob, reserve_logical, *shared);
            // Сессия — из `TASQ_SESSION`: CLI не имеет собственной идентичности, и придумывать
            // её здесь значило бы делать новую сессию на каждый вызов (привязки тогда нет).
            let session_id = session::from_env();
            let lease = lease::claim_as(
                &mut conn,
                &project,
                reference,
                &lease::ClaimRequest {
                    holder: &holder,
                    ttl_seconds: *ttl,
                    steal: *steal,
                    force: *force,
                    checkpoint: checkpoint.as_deref(),
                    reservations: resources,
                },
                session_id.as_deref(),
            )?;
            if cli.json {
                print_json(&lease);
                return Ok(ExitCode::SUCCESS);
            }
            println!("{}", lease.dot_id);
            println!("token      {}", lease.token);
            println!("holder     {} (attempt {})", lease.holder, lease.attempt_no);
            println!(
                "expires    {} (ttl {}s)",
                lease.expires_at, lease.ttl_seconds
            );
            if let Some(attempt) = lease.superseded_attempt {
                println!("superseded attempt #{attempt}");
            }
            if !lease.reservations.is_empty() {
                println!("reserved   {}", lease.reservations.join(", "));
            }
            if let Some(note) = &lease.inherited_checkpoint {
                println!("--- checkpoint from the previous attempt ---");
                println!("{note}");
            }
            println!();
            println!("keep the token: renew and release need it");
            Ok(ExitCode::SUCCESS)
        }

        Command::Reserve {
            token,
            path,
            glob,
            logical,
            shared,
        } => {
            let (mut conn, project) =
                open_by_token(cli.db.as_deref(), cli.project.as_deref(), token)?;
            let resources = collect_resources(path, glob, logical, *shared);
            let held = lease::reserve(&mut conn, &project, token, &resources)?;
            if cli.json {
                print_json(&held);
            } else {
                println!("held: {}", held.join(", "));
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Unreserve {
            token,
            path,
            glob,
            logical,
        } => {
            let (mut conn, project) =
                open_by_token(cli.db.as_deref(), cli.project.as_deref(), token)?;
            let resources = collect_resources(path, glob, logical, false);
            let requested = if resources.is_empty() {
                None
            } else {
                Some(resources.as_slice())
            };
            let removed = lease::unreserve(&mut conn, &project, token, requested)?;
            if cli.json {
                print_json(&serde_json::json!({ "released": removed }));
            } else {
                println!("released {removed} reservation(s)");
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Renew { token, ttl } => {
            let (mut conn, project) =
                open_by_token(cli.db.as_deref(), cli.project.as_deref(), token)?;
            let lease = lease::renew(&mut conn, &project, token, *ttl)?;
            if cli.json {
                print_json(&lease);
            } else {
                println!("{} renewed until {}", lease.dot_id, lease.expires_at);
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Release {
            token,
            outcome,
            checkpoint,
            comment,
            force,
        } => {
            let (mut conn, project) =
                open_by_token(cli.db.as_deref(), cli.project.as_deref(), token)?;
            let outcome = lease::Outcome::parse(outcome).ok_or_else(|| Error::InvalidValue {
                field: "outcome".to_string(),
                value: outcome.clone(),
            })?;
            let node = lease::release(
                &mut conn,
                &project,
                token,
                outcome,
                checkpoint.as_deref(),
                comment.as_deref(),
                *force,
            )?;
            if cli.json {
                print_json(&node);
            } else {
                println!("{} -> {}", node.dot_id, node.status);
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Holders => {
            let (conn, project) = open_reading(cli.db.as_deref(), cli.project.as_deref())?;
            let live = lease::holdings(&conn, &project)?;
            if cli.json {
                print_json(&live);
                return Ok(ExitCode::SUCCESS);
            }
            if live.is_empty() {
                println!("no live leases");
                return Ok(ExitCode::SUCCESS);
            }
            for holding in &live {
                println!(
                    "{:<18} {:<14} attempt {} until {} (ttl {}s)",
                    holding.dot_id,
                    holding.holder,
                    holding.attempt_no,
                    holding.expires_at,
                    holding.ttl_seconds
                );
                for reservation in &holding.reservations {
                    println!("{:<18}   holds {reservation}", "");
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Dep { command } => match command {
            DepCommand::Add { from, to, kind } => {
                let kind = parse_edge_kind(kind)?;
                let (mut conn, project) = open(cli.db.as_deref(), cli.project.as_deref())?;
                let edge = edge::link(&mut conn, &project, from, to, kind, "-")?;
                if cli.json {
                    print_json(&edge);
                } else {
                    println!("{} {} {}", edge.from, edge.kind, edge.to);
                }
                Ok(ExitCode::SUCCESS)
            }
            DepCommand::Rm { from, to, kind } => {
                let kind = parse_edge_kind(kind)?;
                let (mut conn, project) = open(cli.db.as_deref(), cli.project.as_deref())?;
                let removed = edge::unlink(&mut conn, &project, from, to, kind, "-")?;
                if cli.json {
                    // Пустой stdout в машиночитаемом режиме неотличим от «ничего не сделано».
                    print_json(&serde_json::json!({
                        "removed": removed,
                        "from": from,
                        "to": to,
                        "kind": kind.as_str(),
                    }));
                } else if removed {
                    println!("removed {} {} {}", from, kind.as_str(), to);
                } else {
                    println!("no such link: {} {} {}", from, kind.as_str(), to);
                }
                Ok(if removed {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                })
            }
            DepCommand::Ls { kind } => {
                let kind = match kind {
                    Some(value) => Some(parse_edge_kind(value)?),
                    None => None,
                };
                let (conn, project) = open(cli.db.as_deref(), cli.project.as_deref())?;
                let links = edge::list(&conn, &project, kind)?;
                if cli.json {
                    print_json(&links);
                    return Ok(ExitCode::SUCCESS);
                }
                if links.is_empty() {
                    println!("no links; add one with `tasq dep add A B`");
                    return Ok(ExitCode::SUCCESS);
                }
                for link in &links {
                    println!("{:<16} {} -> {}", link.kind, link.from, link.to);
                }
                Ok(ExitCode::SUCCESS)
            }
            DepCommand::Graph {
                reference,
                depth,
                mermaid,
            } => {
                let (conn, project) =
                    open_ref(cli.db.as_deref(), cli.project.as_deref(), reference)?;
                let graph = edge::graph(&conn, &project, reference, *depth)?;
                if cli.json {
                    // `--mermaid` и `--json` вместе: отдаём оба вида, иначе флаг молча
                    // игнорируется в машиночитаемом режиме и Mermaid не получить никак.
                    if *mermaid {
                        print_json(&serde_json::json!({
                            "graph": graph,
                            "mermaid": graph.to_mermaid(),
                        }));
                    } else {
                        print_json(&graph);
                    }
                    return Ok(ExitCode::SUCCESS);
                }
                if *mermaid {
                    println!("{}", graph.to_mermaid());
                    return Ok(ExitCode::SUCCESS);
                }
                println!("{}", graph.node);
                if graph.blocked_by.is_empty() {
                    println!("waits for   nothing");
                }
                for neighbour in &graph.blocked_by {
                    println!(
                        "waits for   {} ({}) {}",
                        neighbour.dot_id, neighbour.status, neighbour.title
                    );
                }
                if graph.blocks.is_empty() {
                    println!("unblocks    nothing");
                }
                for neighbour in &graph.blocks {
                    println!(
                        "unblocks    {} ({}) {}",
                        neighbour.dot_id, neighbour.status, neighbour.title
                    );
                }
                if graph.unblocks_total > 0 {
                    println!("transitively unblocks {} node(s)", graph.unblocks_total);
                }
                if graph.critical_chain.len() > 1 {
                    println!("chain       {}", graph.critical_chain.join(" -> "));
                }
                if let Some(blocker) = graph
                    .transitive_blockers
                    .iter()
                    .find(|neighbour| !neighbour.terminal)
                {
                    println!(
                        "next blocker {} ({} away) {}",
                        blocker.dot_id, blocker.distance, blocker.title
                    );
                }
                for link in &graph.related {
                    println!("{:<16} {} -> {}", link.kind, link.from, link.to);
                }
                Ok(ExitCode::SUCCESS)
            }
        },

        Command::Next { limit, branch } => {
            let branch_filter = git::resolve(branch.as_ref());
            // Явный `--project` сильнее привязки: «покажи только этот проект» — осознанный
            // запрос, и подмешивать к нему чужие задачи значило бы не выполнить его.
            if let Some(key) = cli.project.as_deref() {
                let (conn, project) = open(cli.db.as_deref(), Some(key))?;
                let candidates =
                    edge::next_candidates_on(&conn, &project, *limit, branch_filter.as_deref())?;
                if cli.json {
                    print_json(&candidates);
                    return Ok(ExitCode::SUCCESS);
                }
                print_candidates(
                    &candidates,
                    &[(project.key.clone(), edge::Origin::Affinity)],
                );
                return Ok(ExitCode::SUCCESS);
            }

            let cwd = std::env::current_dir()?;
            let path = db::discover(&cwd, cli.db.as_deref())?;
            let conn = db::open_reading_checked(&path)?;
            // Привязка берётся из сессии; нет сессии — нет привязки, и проекты перечислены
            // как есть (пометки «свой» тогда не существует).
            let session_id = session::from_env();
            let affinity = match &session_id {
                Some(id) => session::affinity(&conn, id)?,
                None => None,
            };
            let next =
                edge::next_across_on(&conn, affinity.as_deref(), *limit, branch_filter.as_deref())?;
            if cli.json {
                print_json(&next.candidates);
                return Ok(ExitCode::SUCCESS);
            }
            print_candidates(&next.candidates, &next.origin);
            Ok(ExitCode::SUCCESS)
        }

        Command::Comment { command } => {
            let (mut conn, project) = open(cli.db.as_deref(), cli.project.as_deref())?;
            match command {
                CommentCommand::Add {
                    reference,
                    content,
                    author,
                } => {
                    let author = author.clone().unwrap_or_else(|| "cli".to_string());
                    let comment = comment::add(&mut conn, &project, reference, content, &author)?;
                    if cli.json {
                        print_json(&comment);
                    } else {
                        println!("#{} {}: {}", comment.id, comment.dot_id, comment.content);
                    }
                    Ok(ExitCode::SUCCESS)
                }
                CommentCommand::Edit {
                    id,
                    content,
                    author,
                } => {
                    let actor = author.clone().unwrap_or_else(|| "cli".to_string());
                    let comment = comment::edit(&mut conn, &project, *id, content, &actor)?;
                    if cli.json {
                        print_json(&comment);
                    } else {
                        println!("#{} {}: {}", comment.id, comment.dot_id, comment.content);
                    }
                    Ok(ExitCode::SUCCESS)
                }
                CommentCommand::Ls {
                    reference,
                    include_deleted,
                } => {
                    let comments = comment::list(&conn, &project, reference, *include_deleted)?;
                    if cli.json {
                        print_json(&comments);
                        return Ok(ExitCode::SUCCESS);
                    }
                    if comments.is_empty() {
                        println!("no comments");
                        return Ok(ExitCode::SUCCESS);
                    }
                    for comment in &comments {
                        let author = comment.author.as_deref().unwrap_or("-");
                        let mark = if comment.is_deleted { " (removed)" } else { "" };
                        println!(
                            "#{} {} {}:{mark} {}",
                            comment.id, comment.created_at, author, comment.content
                        );
                        if let Some(reason) = &comment.delete_reason {
                            println!("      reason: {reason}");
                        }
                    }
                    Ok(ExitCode::SUCCESS)
                }
                CommentCommand::Rm { id, reason } => {
                    let comment =
                        comment::delete(&mut conn, &project, *id, "-", reason.as_deref())?;
                    if cli.json {
                        print_json(&comment);
                    } else {
                        println!("removed comment #{} (kept for the audit trail)", comment.id);
                    }
                    Ok(ExitCode::SUCCESS)
                }
                CommentCommand::Restore { id } => {
                    let comment = comment::restore(&mut conn, &project, *id, "-")?;
                    if cli.json {
                        print_json(&comment);
                    } else {
                        println!("restored comment #{}", comment.id);
                    }
                    Ok(ExitCode::SUCCESS)
                }
            }
        }

        Command::Find { query } => {
            // Поиск не требует одного проекта: без селектора ищем по всей базе. Искать «в первом
            // проекте по порядку» значит отвечать «не найдено» на существующую задачу, причём
            // уверенным тоном.
            let cwd = std::env::current_dir()?;
            let path = db::discover(&cwd, cli.db.as_deref())?;
            let conn = db::open_reading_checked(&path)?;
            let found = match project::scope(&conn, cli.project.as_deref())? {
                project::Scope::One(project) => overview::search(&conn, &project, query)?,
                project::Scope::All => overview::search_all(&conn, query)?,
            };
            if cli.json {
                print_json(&found);
                return Ok(ExitCode::SUCCESS);
            }
            // Отступление от индекса называется ДО находок: иначе человек читает другой ответ и
            // не знает, что он другой. В stdout оно не идёт — там только находки; в stderr его
            // видно и в терминале, и в гейте, который сравнивает вывод.
            for note in &found.degraded {
                eprintln!("{}", note.note);
            }
            if found.hits.is_empty() {
                println!("nothing found for {query:?}");
                return Ok(ExitCode::SUCCESS);
            }
            for hit in &found.hits {
                let target = hit.dot_id.as_deref().unwrap_or("-");
                println!("{:<6} {:<14} {}", hit.entity, target, hit.title);
                if !hit.snippet.is_empty() {
                    println!("       {}", hit.snippet);
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Ctx { reference } => {
            let (conn, project) =
                open_ref_reading(cli.db.as_deref(), cli.project.as_deref(), reference)?;
            let chain = overview::context(&conn, &project, reference)?;
            if cli.json {
                print_json(&chain);
                return Ok(ExitCode::SUCCESS);
            }
            let last = chain.len().saturating_sub(1);
            for (index, entry) in chain.iter().enumerate() {
                let marker = if index == last { "->" } else { "  " };
                println!(
                    "{marker} {:<14} {:<9} {:<11} {}",
                    entry.dot_id, entry.kind, entry.status, entry.title
                );
                if let Some(description) = &entry.description {
                    for line in description.lines().take(6) {
                        println!("       {line}");
                    }
                }
                if let Some(due) = &entry.due_date {
                    println!("       due {due}");
                }
                if let Some(holder) = &entry.lease_holder {
                    println!("       held by {holder}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Board { all } => {
            if *all {
                let cwd = std::env::current_dir()?;
                let path = db::discover(&cwd, cli.db.as_deref())?;
                let conn = db::open_reading_checked(&path)?;
                let boards = overview::board_all(&conn)?;
                if cli.json {
                    print_json(&boards);
                    return Ok(ExitCode::SUCCESS);
                }
                if boards.is_empty() {
                    println!("no projects with nodes yet");
                    return Ok(ExitCode::SUCCESS);
                }
                for (index, board) in boards.iter().enumerate() {
                    if index > 0 {
                        println!();
                    }
                    print_board(board);
                }
                return Ok(ExitCode::SUCCESS);
            }

            let (conn, project) = open(cli.db.as_deref(), cli.project.as_deref())?;
            let board = overview::board(&conn, &project)?;
            if cli.json {
                print_json(&board);
                return Ok(ExitCode::SUCCESS);
            }
            print_board(&board);
            Ok(ExitCode::SUCCESS)
        }

        Command::Tui {
            once,
            theme,
            color,
            stats,
        } => {
            // Проект здесь не обязателен: `open` требует `--project` при нескольких проектах, а
            // экран сам показывает все и даёт переключатель. База находится там же, где у
            // остальных команд.
            let cwd = std::env::current_dir()?;
            let path = db::discover(&cwd, cli.db.as_deref())?;
            let mut conn = db::open_checked(&path)?;
            // `--color` без `--once` бессмыслен: интерактивный экран и так цветной.
            // `--stats` без интерактивного экрана бессмыслен: один кадр `--once` не живёт ни
            // одного тика, и сторожу нечего считать.
            if *stats && *once {
                return Err(Error::InvalidValue {
                    field: "--stats".to_string(),
                    value: "only works without --once".to_string(),
                });
            }
            if *color && !*once {
                return Err(Error::InvalidValue {
                    field: "--color".to_string(),
                    value: "only works with --once".to_string(),
                });
            }
            tui::run(
                &mut conn,
                cli.project.as_deref(),
                theme.as_deref(),
                *once,
                *color,
                *stats,
            )?;
            Ok(ExitCode::SUCCESS)
        }

        Command::Time { parent } => {
            let (conn, project) = open_ref_reading(
                cli.db.as_deref(),
                cli.project.as_deref(),
                parent.as_deref().unwrap_or(""),
            )?;
            let rows = overview::time_report(&conn, &project, parent.as_deref())?;
            if cli.json {
                print_json(&rows);
                return Ok(ExitCode::SUCCESS);
            }
            let mut total_estimate = 0.0;
            let mut total_actual = 0.0;
            let mut any = false;
            for row in &rows {
                if row.attempts == 0 && row.estimated_hours.is_none() {
                    continue;
                }
                any = true;
                let estimate = row
                    .estimated_hours
                    .map(|value| format!("{value:.1}h"))
                    .unwrap_or_else(|| "-".to_string());
                println!(
                    "{:<14} {:>7} est  {:>7} fact  {} attempt(s)  {}",
                    row.dot_id,
                    estimate,
                    format!("{:.2}h", row.actual_hours),
                    row.attempts,
                    row.title
                );
                total_estimate += row.estimated_hours.unwrap_or(0.0);
                total_actual += row.actual_hours;
            }
            if !any {
                println!("no tracked work yet: claim a node to start the clock");
            } else {
                println!(
                    "\ntotal: {:.1}h estimated, {:.2}h actual",
                    total_estimate, total_actual
                );
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Bulk { command } => match command {
            BulkCommand::Set {
                status,
                refs,
                force,
            } => {
                let target = parse_status(status)?;
                let (mut conn, project) = open(cli.db.as_deref(), cli.project.as_deref())?;
                let result = overview::bulk_status(&mut conn, &project, refs, target, *force, "-")?;
                overview::log_bulk(
                    &conn,
                    &project,
                    "bulk",
                    &format!(
                        "{} node(s) -> {}; {} failed",
                        result.updated.len(),
                        target.as_str(),
                        result.failed.len()
                    ),
                    "-",
                )?;
                if cli.json {
                    print_json(&result);
                } else {
                    for dot in &result.updated {
                        println!("{dot} -> {}", target.as_str());
                    }
                    for failure in &result.failed {
                        println!("{}: {} ({})", failure.dot_id, failure.message, failure.code);
                    }
                    println!(
                        "updated {}, failed {}",
                        result.updated.len(),
                        result.failed.len()
                    );
                }
                Ok(if result.failed.is_empty() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                })
            }
        },

        Command::Burnup {
            metric,
            since,
            until,
            ascii,
            snapshot,
            width,
        } => {
            let metric = burnup::Metric::parse(metric).ok_or_else(|| Error::InvalidValue {
                field: "metric".to_string(),
                value: format!("{metric} (allowed: count, points, hours)"),
            })?;
            let (mut conn, project) = open(cli.db.as_deref(), cli.project.as_deref())?;
            let series =
                burnup::series(&conn, &project, metric, since.as_deref(), until.as_deref())?;

            if *snapshot {
                let written = burnup::snapshot_all(&mut conn, &project, metric)?;
                if !cli.json {
                    println!("snapshots written: {written}\n");
                }
            }

            if cli.json {
                print_json(&series);
                return Ok(ExitCode::SUCCESS);
            }

            println!(
                "{}  metric {}  scope {:.1}  done {:.1}  added {:.1}",
                series.project,
                series.metric,
                series.scope_total,
                series.scope_done,
                series.scope_added
            );
            // Узлы без истории называются словами, а не нулём: «неизвестно» и «не закрыто» —
            // разные факты, и молчаливый ноль в `done` выдавал одно за другое.
            if series.scope_unknown > 0.0 {
                println!(
                    "history:   unknown for {:.1} of {:.1} (imported without history or older than v4)",
                    series.scope_unknown, series.scope_total
                );
            }
            if let Some(days) = series.days_left {
                if days < 0 {
                    println!("deadline passed {} day(s) ago", -days);
                } else {
                    println!("deadline in {days} day(s)");
                }
            }
            if let Some(forecast) = &series.forecast {
                let tail = match forecast.days_late {
                    Some(late) if late > 0 => format!(", {late} day(s) late"),
                    Some(late) if late < 0 => format!(", {} day(s) early", -late),
                    Some(_) => ", on time".to_string(),
                    None => String::new(),
                };
                println!(
                    "forecast {} at {:.2}/day over {} day(s){tail}",
                    forecast.day, forecast.rate_per_day, forecast.window_days
                );
            } else if series.scope_done < series.scope_total {
                println!("forecast: no completed work in the window, cannot extrapolate");
            }

            if *ascii {
                println!();
                print!("{}", burnup::ascii(&series, *width));
            } else {
                // Без графика — компактная таблица последних точек.
                let tail = series.points.iter().rev().take(7).collect::<Vec<_>>();
                for point in tail.iter().rev() {
                    println!(
                        "  {}  total {:>6.1}  done {:>6.1}  added {:>5.1}",
                        point.day, point.total, point.done, point.added
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Risk {
            threshold,
            stale_days,
        } => {
            if !(0.0..=1.0).contains(threshold) {
                return Err(Error::InvalidValue {
                    field: "threshold".to_string(),
                    value: format!("{threshold} (expected 0..1)"),
                });
            }
            let (conn, project) = open_reading(cli.db.as_deref(), cli.project.as_deref())?;
            let risky = burnup::at_risk(&conn, &project, *threshold)?;
            let deadlines = burnup::deadlines(&conn, &project)?;
            // Вторая половина отчёта — признаки, которым дата не нужна. Считаются всегда: отчёт,
            // который молчит, пока не завели срок, бесполезен именно на проектах без сроков.
            let stalled = tasq::risk::without_dates(&conn, &project, *stale_days)?;
            // Вехи: корневой эпик со сроком и прогноз по остатку оценок и фактической
            // пропускной способности. Отдельным блоком от просрочки: здесь сравнивается
            // «успеем ли», а не «сколько прошло от срока».
            let milestones =
                tasq::risk::milestones(&conn, &project, tasq::risk::DEFAULT_WINDOW_DAYS)?;
            if cli.json {
                // Объект, а не массив: пустой массив читается и как «всё в срок», и как «проверять
                // было нечего», и различить их снаружи невозможно. `checked` называет это прямо.
                print_json(&serde_json::json!({
                    "checked": deadlines.checked(),
                    "dated": deadlines.dated,
                    "total": deadlines.total,
                    "at_risk": risky,
                    "without_dates": stalled,
                    "milestones": milestones,
                }));
                return Ok(ExitCode::SUCCESS);
            }

            // Просрочка — отдельным блоком: «срок прошёл» и «работа стоит» — разные основания,
            // и сводить их в один список значило бы потерять разницу в одной цифре.
            if risky.is_empty() {
                if deadlines.checked() {
                    println!(
                        "behind due date: none of {} dated node(s), {} live in the project",
                        deadlines.dated, deadlines.total
                    );
                } else {
                    // Не «всё хорошо», а «проверять нечего» — и что именно сделать, чтобы стало что
                    // проверять. Формулировка «no node is behind» на пустых сроках была ложной
                    // зелёнью: она читается как подтверждение, ничего не подтверждая.
                    println!(
                        "behind due date: nothing was checked — no live node in this project has a \
                         due date (0 of {})",
                        deadlines.total
                    );
                    println!(
                        "hint: set one with `tasq set <ref> --due YYYY-MM-DD`, or start the project \
                         from a template that carries deadlines"
                    );
                }
            } else {
                println!("behind due date ({}):", risky.len());
                for node in &risky {
                    let left = if node.days_left < 0 {
                        format!("{}d overdue", -node.days_left)
                    } else {
                        format!("{}d left", node.days_left)
                    };
                    println!(
                        "  {:<14} {:<10} done {:>3.0}% elapsed {:>3.0}% gap {:>3.0}%  {}",
                        node.dot_id,
                        left,
                        node.done * 100.0,
                        node.elapsed * 100.0,
                        node.gap * 100.0,
                        node.title
                    );
                }
            }

            // Проверки без дат: каждая названа, и у каждой — сколько смотрели. Ноль без
            // знаменателя читается как «не смотрели», и именно так отчёт и понимали.
            if stalled.is_empty() {
                println!(
                    "without dates: nothing found in {} live node(s), {} check(s) ran \
                     (stale after {} days)",
                    stalled.nodes,
                    stalled.checks.len(),
                    stalled.stale_days
                );
            } else {
                println!("without dates ({}):", stalled.findings.len());
                for check in &stalled.checks {
                    if check.found == 0 {
                        println!(
                            "  {:<18} none of {} node(s) examined",
                            check.check, check.looked_at
                        );
                        continue;
                    }
                    println!("  {} ({}):", check.check, check.found);
                    for finding in stalled
                        .findings
                        .iter()
                        .filter(|finding| finding.check == check.check)
                    {
                        println!(
                            "    {:<14} {} — {}",
                            finding.dot_id, finding.title, finding.detail
                        );
                    }
                }
            }

            // Вехи: дата у корневого эпика и прогноз по остатку оценок. Пропускная способность
            // берётся по проекту за окно: внутри одной вехи закрытий за месяц может быть два, и
            // «скорость» из двух точек — шум, выданный за измерение.
            if milestones.is_empty() {
                println!(
                    "milestones: none — no root epic in this project has a due date; \
                     put one on the milestone, not on every task"
                );
            } else {
                println!("milestones ({}):", milestones.len());
                for milestone in &milestones {
                    let left = if milestone.days_left < 0 {
                        format!("{}d overdue", -milestone.days_left)
                    } else {
                        format!("{}d left", milestone.days_left)
                    };
                    println!(
                        "  {:<14} {:<12} open {} node(s)  {}  {}",
                        milestone.dot_id,
                        left,
                        milestone.open_nodes,
                        milestone.due_date,
                        milestone.title
                    );
                    match (&milestone.forecast_day, milestone.days_late) {
                        (Some(day), Some(late)) if late > 0 => println!(
                            "                 forecast {day}: {} day(s) late at {:.1}h/day",
                            late,
                            milestone.throughput_hours_per_day.unwrap_or(0.0)
                        ),
                        (Some(day), Some(_)) => println!(
                            "                 forecast {day}: on time at {:.1}h/day",
                            milestone.throughput_hours_per_day.unwrap_or(0.0)
                        ),
                        _ => println!(
                            "                 forecast: none — {}",
                            milestone
                                .why_no_forecast
                                .as_deref()
                                .unwrap_or("no reason recorded")
                        ),
                    }
                    if let Some(share) = milestone.unestimated_share
                        && share > 0.0
                    {
                        println!(
                            "                 {:.0}% of the open work has no estimate: the forecast \
                             is only as good as that",
                            share * 100.0
                        );
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Export {
            out,
            include_deleted,
            all,
            format,
        } => {
            // Формат — из флага, иначе из расширения `--out`, иначе JSON. Догадываться по
            // СОДЕРЖИМОМУ файла нельзя: дамп — состояние, а не конфиг.
            let format = export_format(format.as_deref(), out.as_deref())?;
            // Дамп всей базы не требует проекта: он берёт все, что есть в файле.
            if *all {
                let cwd = std::env::current_dir()?;
                let path = db::discover(&cwd, cli.db.as_deref())?;
                let conn = db::open_reading_checked(&path)?;
                let document = transfer::dump(&conn)?;
                let text = render_document(&document, format)?;
                match out {
                    Some(target) => {
                        std::fs::write(target, &text)?;
                        if !cli.json {
                            println!(
                                "dumped to {}: {} project(s), {} node(s), {} attempt(s), \
                                 {} activity record(s), schema v{}",
                                target.display(),
                                document["counts"]["projects"],
                                document["counts"]["nodes"],
                                document["counts"]["attempts"],
                                document["counts"]["activity_log"],
                                document["schema_version"]
                            );
                            println!(
                                "sha256 {}",
                                document
                                    .get("sha256")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("-")
                            );
                        }
                    }
                    None => println!("{text}"),
                }
                return Ok(ExitCode::SUCCESS);
            }
            let (conn, project) = open_reading(cli.db.as_deref(), cli.project.as_deref())?;
            let document = transfer::export(&conn, &project, *include_deleted)?;
            let text = render_document(&document, format)?;
            match out {
                Some(path) => {
                    std::fs::write(path, &text)?;
                    if !cli.json {
                        let summary = transfer::describe(&document);
                        println!(
                            "exported to {}: {} node(s), {} link(s), {} comment(s), {} note(s), {} template(s)",
                            path.display(),
                            summary["nodes"],
                            summary["edges"],
                            summary["comments"],
                            summary["notes"],
                            summary["templates"]
                        );
                        println!(
                            "sha256 {}",
                            document
                                .get("sha256")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("-")
                        );
                    }
                }
                None => println!("{text}"),
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Load { file, force } => {
            let raw = std::fs::read_to_string(file)?;
            // Формат чужого файла определяется расширением: дамп — состояние, и читать его
            // «на угад» (то JSON, то YAML) значило бы принимать опечатку в имени за формат.
            let document: serde_json::Value = match file.extension().and_then(|e| e.to_str()) {
                Some("yaml" | "yml") => transfer::read_yaml(&raw)?,
                _ => serde_json::from_str(&raw).map_err(|err| Error::InvalidValue {
                    field: "file".to_string(),
                    value: format!("not valid JSON: {err} (для YAML переименуйте файл в .yaml)"),
                })?,
            };

            // База создаётся по явному `--db`; без него — `.tasq/tasq.db` в текущем каталоге.
            // Поиск вверх здесь не годится: восстановление не должно молча переписать чужую
            // базу, найденную выше по дереву.
            let path = match cli.db.as_deref() {
                Some(explicit) => explicit.to_path_buf(),
                None => db::db_path_in(&std::env::current_dir()?),
            };
            if path.is_file() && !*force {
                let conn = db::open_checked(&path)?;
                let nodes: i64 =
                    conn.query_row("SELECT COUNT(*) FROM nodes", [], |row| row.get(0))?;
                if nodes > 0 {
                    return Err(Error::InvalidValue {
                        field: "db".to_string(),
                        value: format!(
                            "{} уже содержит {nodes} узел(ов); восстановление затрёт их — \
                             укажите другой --db или --force",
                            path.display()
                        ),
                    });
                }
            }

            let mut conn = db::create_current(&path)?;
            let report = transfer::restore(&mut conn, &document)?;
            if cli.json {
                print_json(&report);
            } else {
                println!(
                    "restore v{} -> v{}: {}",
                    report.schema_from,
                    report.schema_to,
                    if report.committed {
                        "committed"
                    } else {
                        "rolled back"
                    }
                );
                for table in &report.tables {
                    if table.in_dump > 0 {
                        println!(
                            "  {:<14} {:>5} in dump  {:>5} inserted  {:>4} skipped",
                            table.table, table.in_dump, table.inserted, table.skipped
                        );
                    }
                }
                if report.has_losses() {
                    println!("  losses ({}):", report.losses.len());
                    for loss in &report.losses {
                        match &loss.address {
                            Some(address) => {
                                println!("    {:<14} {:<16} {}", loss.table, address, loss.reason)
                            }
                            None => println!("    {:<14} {:<16} {}", loss.table, "-", loss.reason),
                        }
                    }
                }
            }
            // 3 — «данные не поместились целиком»: отличается от 1 (ошибка вызова) и от 0
            // (всё перенесено), чтобы скрипт мог решить, продолжать ли редизайн.
            Ok(if report.has_losses() {
                ExitCode::from(3)
            } else {
                ExitCode::SUCCESS
            })
        }

        Command::Import {
            file,
            mode,
            from_saga,
            dry_run,
        } => {
            let mode_value = transfer::Mode::parse(mode).ok_or_else(|| Error::InvalidValue {
                field: "mode".to_string(),
                value: format!("{mode} (allowed: merge, replace)"),
            })?;
            let raw = std::fs::read_to_string(file)?;
            let document: serde_json::Value =
                serde_json::from_str(&raw).map_err(|err| Error::InvalidValue {
                    field: "file".to_string(),
                    value: format!("not valid JSON: {err}"),
                })?;

            let (mut conn, project) = open(cli.db.as_deref(), cli.project.as_deref())?;
            let result = if *from_saga {
                if *dry_run {
                    let nodes = document
                        .get("project")
                        .and_then(|value| value.get("epics"))
                        .and_then(serde_json::Value::as_array)
                        .map(Vec::len)
                        .unwrap_or(0);
                    transfer::Imported {
                        mode: "saga dry-run".to_string(),
                        nodes_created: nodes,
                        nodes_skipped: 0,
                        edges: 0,
                        comments: 0,
                        notes: 0,
                        notes_without_node: 0,
                        templates: 0,
                        // Saga истории не несёт — будет по одной записи `import` на узел.
                        history: Some(nodes),
                        checksum_verified: false,
                    }
                } else {
                    transfer::import_saga(&mut conn, &project, &document, mode_value, "-")?
                }
            } else if *dry_run {
                transfer::dry_run(&conn, &project, &document)?
            } else {
                transfer::import(&mut conn, &project, &document, mode_value, "-")?
            };

            if cli.json {
                print_json(&result);
                return Ok(ExitCode::SUCCESS);
            }
            println!(
                "{}: {} node(s) created, {} skipped, {} link(s), {} comment(s), {} note(s), {} template(s)",
                result.mode,
                result.nodes_created,
                result.nodes_skipped,
                result.edges,
                result.comments,
                result.notes,
                result.templates
            );
            if result.checksum_verified {
                println!("checksum verified");
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Tokens {
            profile,
            max,
            per_tool,
        } => {
            let reports = match profile {
                Some(value) => {
                    let profile =
                        mcp::profile::Profile::parse(value).ok_or_else(|| Error::InvalidValue {
                            field: "profile".to_string(),
                            value: format!(
                                "{value} (allowed: {})",
                                tasq::mcp::profile::Profile::names_hint()
                            ),
                        })?;
                    vec![budget::measure(profile)]
                }
                None => budget::measure_all(),
            };

            if cli.json {
                print_json(&reports);
            } else {
                for report in &reports {
                    let mark = if report.within_budget { "ok" } else { "OVER" };
                    println!(
                        "{:<10} {:>3} tool(s)  {:>5} tokens  budget {:>5}  headroom {:>5}  {mark}",
                        report.profile, report.tools, report.tokens, report.budget, report.headroom
                    );
                    if *per_tool {
                        for cost in report.per_tool.iter().take(10) {
                            println!("    {:>5}  {}", cost.tokens, cost.name);
                        }
                    }
                }
            }

            // Гейт: `--max` проверяет каждый показанный профиль.
            let over: Vec<&budget::Report> = match max {
                Some(limit) => reports
                    .iter()
                    .filter(|report| report.tokens > *limit)
                    .collect(),
                None => reports.iter().filter(|r| !r.within_budget).collect(),
            };
            if !over.is_empty() {
                if !cli.json {
                    for report in &over {
                        eprintln!(
                            "budget exceeded: {} has {} tokens (limit {})",
                            report.profile,
                            report.tokens,
                            max.map(|value| value.to_string())
                                .unwrap_or_else(|| report.budget.to_string())
                        );
                    }
                }
                return Ok(ExitCode::from(1));
            }
            Ok(ExitCode::SUCCESS)
        }

        Command::Connect { .. } => unreachable!("обработан до открытия базы"),
        Command::Docs { .. } => unreachable!("обработан до открытия базы"),
        Command::BinUp { .. } => unreachable!("обработан до открытия базы"),
        Command::Completions { .. } => unreachable!("обработан до открытия базы"),

        Command::Serve { http, profile } => {
            // Без флага — отказ, а не «поднимем на всякий случай»: у инструмента с одним файлом
            // нет причин открывать порт, если об этом не попросили явно.
            let addr = http.as_deref().ok_or_else(|| Error::InvalidValue {
                field: "http".to_string(),
                value: "tasq serve needs --http ADDR (for example 127.0.0.1:8787); stdio is the default transport, use `tasq mcp`"
                    .to_string(),
            })?;
            let profile = match profile {
                Some(value) => {
                    mcp::profile::Profile::parse(value).ok_or_else(|| Error::InvalidValue {
                        field: "profile".to_string(),
                        value: format!(
                            "{value} (allowed: {})",
                            tasq::mcp::profile::Profile::names_hint()
                        ),
                    })?
                }
                // HTTP открывает тот же каталог, что stdio, но профиль по умолчанию здесь
                // скромнее: наружу отдаётся то, что нужно для работы, а не всё подряд.
                None => mcp::profile::Profile::Agent,
            };
            let cwd = std::env::current_dir()?;
            let flush = if cli.flush == 0 {
                None
            } else {
                Some(std::time::Duration::from_secs(cli.flush))
            };
            mcp::serve_http(
                &cwd,
                cli.db.as_deref(),
                profile,
                cli.project.as_deref(),
                flush,
                addr,
            )?;
            Ok(ExitCode::SUCCESS)
        }

        Command::Mcp { profile } => {
            let profile =
                mcp::profile::Profile::parse(profile).ok_or_else(|| Error::InvalidValue {
                    field: "profile".to_string(),
                    value: format!(
                        "{profile} (allowed: {})",
                        tasq::mcp::profile::Profile::names_hint()
                    ),
                })?;
            let cwd = std::env::current_dir()?;
            let flush = if cli.flush == 0 {
                None
            } else {
                Some(std::time::Duration::from_secs(cli.flush))
            };
            mcp::serve(
                &cwd,
                cli.db.as_deref(),
                profile,
                cli.project.as_deref(),
                flush,
            )?;
            Ok(ExitCode::SUCCESS)
        }

        Command::Template { command } => {
            // Проект здесь необязателен: `ls` без проекта показывает всё по проектам и общие,
            // `rm` умеет удалять общий. Команды, создающие узлы (`apply`), требуют проект сами —
            // и отказывают словами, а не «проект не найден» посередине работы.
            let (mut conn, project) = open_optional(cli.db.as_deref(), cli.project.as_deref())?;
            match command {
                TemplateCommand::Save {
                    name,
                    file,
                    tree,
                    description,
                    global,
                } => {
                    let raw = match (file, tree) {
                        (Some(path), _) => std::fs::read_to_string(path)?,
                        (None, Some(inline)) => inline.clone(),
                        (None, None) => {
                            return Err(Error::InvalidValue {
                                field: "template".to_string(),
                                value: "pass --file or --tree".to_string(),
                            });
                        }
                    };
                    // `--global` — шаблон всей базы, без проекта. Без флага проект обязателен:
                    // молча создать шаблон «в первом по порядку» значило бы положить его не туда.
                    let scope = if *global {
                        None
                    } else {
                        Some(project.as_ref().ok_or_else(|| {
                            Error::InvalidValue {
                            field: "template".to_string(),
                            value: "name the project, or pass --global for a database-wide template"
                                .to_string(),
                        }
                        })?)
                    };
                    let saved =
                        template::save(&mut conn, scope, name, description.as_deref(), &raw, "-")?;
                    if cli.json {
                        print_json(&saved);
                    } else {
                        println!(
                            "template {}: {} root node(s), variables: {}",
                            saved.name,
                            saved.tree.nodes.len(),
                            if saved.variables.is_empty() {
                                "-".to_string()
                            } else {
                                saved
                                    .variables
                                    .iter()
                                    .map(|v| format!("{{{v}}}"))
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            }
                        );
                    }
                    Ok(ExitCode::SUCCESS)
                }
                TemplateCommand::Ls => {
                    let templates = match &project {
                        Some(project) => template::list(&conn, project)?,
                        None => template::list_all(&conn)?,
                    };
                    if cli.json {
                        print_json(&templates);
                        return Ok(ExitCode::SUCCESS);
                    }
                    if templates.is_empty() {
                        println!("no templates");
                        return Ok(ExitCode::SUCCESS);
                    }
                    for template in &templates {
                        // Проект печатается всегда, когда его нет у шаблона или когда список
                        // смешанный: имя уникально внутри проекта, и два одноимённых шаблона в
                        // разных проектах иначе выглядели бы дублем.
                        let owner = match (&template.project, &project) {
                            (Some(key), _) => key.as_str(),
                            (None, _) => "(global)",
                        };
                        println!(
                            "{:<24} {:<10} {:>2} root(s)  {}",
                            template.name,
                            owner,
                            template.tree.nodes.len(),
                            template.variables.join(" ")
                        );
                    }
                    Ok(ExitCode::SUCCESS)
                }
                TemplateCommand::Show { name } => {
                    let template = template::by_name(&conn, project.as_ref(), name)?;
                    if cli.json {
                        print_json(&template);
                        return Ok(ExitCode::SUCCESS);
                    }
                    println!("{}", template.name);
                    if let Some(description) = &template.description {
                        println!("description {description}");
                    }
                    if !template.variables.is_empty() {
                        println!(
                            "variables   {}",
                            template
                                .variables
                                .iter()
                                .map(|v| format!("{{{v}}}"))
                                .collect::<Vec<_>>()
                                .join(" ")
                        );
                    }
                    print_template_nodes(&template.tree.nodes, 0);
                    Ok(ExitCode::SUCCESS)
                }
                TemplateCommand::Apply { name, parent, vars } => {
                    let mut values = Vec::new();
                    for pair in vars {
                        let (key, value) =
                            pair.split_once('=').ok_or_else(|| Error::InvalidValue {
                                field: "--var".to_string(),
                                value: format!("{pair}: expected name=value"),
                            })?;
                        values.push((key.trim().to_string(), value.to_string()));
                    }
                    // Применение создаёт узлы, а узел живёт в проекте: без проекта здесь нечего
                    // делать, и отказ приходит до чтения шаблона.
                    let project = project.as_ref().ok_or_else(|| Error::InvalidValue {
                        field: "template".to_string(),
                        value: "name the project: applying creates nodes inside it".to_string(),
                    })?;
                    let applied =
                        template::apply(&mut conn, project, name, parent.as_deref(), &values)?;
                    if cli.json {
                        print_json(&applied);
                    } else {
                        println!(
                            "applied {}: {} node(s)",
                            applied.template,
                            applied.created.len()
                        );
                        // Вид в шаблоне — подсказка о замысле, а место в дереве решает. Когда
                        // они расходятся, об этом говорится числом: молчаливая подмена вида
                        // выглядит как «шаблон применился неправильно».
                        if applied.rekinded > 0 {
                            println!(
                                "  {} declared kind(s) follow the depth instead: the template \
                                 was written for another level",
                                applied.rekinded
                            );
                        }
                        for dot in &applied.created {
                            println!("  {dot}");
                        }
                    }
                    Ok(ExitCode::SUCCESS)
                }
                TemplateCommand::Rm { name } => {
                    template::delete(&mut conn, project.as_ref(), name, "-")?;
                    if cli.json {
                        print_json(&serde_json::json!({ "removed": true, "name": name }));
                    } else {
                        println!("removed template {name}");
                    }
                    Ok(ExitCode::SUCCESS)
                }
            }
        }
    }
}

fn print_template_nodes(nodes: &[template::TemplateNode], indent: usize) {
    for node in nodes {
        let kind = node.kind.as_deref().unwrap_or("auto");
        let priority = node.priority.as_deref().unwrap_or("-");
        println!(
            "{:indent$}{:<8} {:<8} {}",
            "",
            kind,
            priority,
            node.title,
            indent = indent
        );
        print_template_nodes(&node.children, indent + 2);
    }
}

fn parse_edge_kind(value: &str) -> Result<edge::Kind> {
    edge::Kind::parse(value).ok_or_else(|| Error::InvalidValue {
        field: "kind".to_string(),
        value: format!(
            "{value} (allowed: blocks, related, duplicates, discovered_from, split_from)"
        ),
    })
}

fn report_error(err: &Error, json: bool) {
    if json {
        print_json(&err.to_json());
    } else {
        eprintln!("error[{}]: {}", err.code(), err);
        eprintln!("hint: {}", err.hint());
    }
}
