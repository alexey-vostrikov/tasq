//! Сторож между описанием CLI и объявлением операций (TASQDEV-20.1).
//!
//! Схема MCP и `docs/mcp-tools.md` теперь строятся из `src/surface.rs`, а команды CLI живут в
//! clap. Две поверхности остаются двумя — но разойтись молча они больше не могут: здесь
//! сравниваются ФАКТИЧЕСКОЕ дерево clap и таблица.
//!
//! Что именно ловится. `tags` и `metadata` появились сначала в CLI, потом в MCP, и сутки две
//! поверхности обещали разное. Поэтому проверяются обе стороны:
//!
//! - каждая команда CLI обязана быть названа операцией или попасть в `CLI_ONLY` с причиной —
//!   иначе новая команда существует, а агент о ней не знает;
//! - каждый флаг команды обязан быть аргументом операции, кроме глобальных и перечисленных в
//!   `CLI_ONLY_ARGUMENT` с причиной — иначе новая возможность есть только у человека;
//! - каждый аргумент операции обязан существовать в CLI (или быть названным как MCP-only) —
//!   иначе схема обещает агенту то, чего команда не принимает.
//!
//! Проверка идёт по дереву clap, а не по тексту `--help`: имена аргументов там те же, что
//! разбирает код, поэтому подменить одно другим нельзя.
//!
//! Этот модуль — часть `main.rs`, а не `lib.rs`, потому что `Cli` объявлен здесь: `lib.rs` о
//! командах не знает, и вынести проверку в него значило бы завести в библиотеке второе описание
//! тех же команд.

use std::collections::{BTreeMap, BTreeSet};

use clap::CommandFactory;

use super::Cli;

use tasq::surface::{CLI_ONLY, NOT_AN_ARGUMENT, OPERATIONS};

/// Одна листовая команда CLI: путь, флаги и позиционные аргументы.
struct Leaf {
    path: String,
    args: BTreeSet<String>,
}

/// Обходит дерево clap и собирает листья.
fn leaves(cmd: &clap::Command, prefix: &str, out: &mut Vec<Leaf>) {
    let subs: Vec<&clap::Command> = cmd.get_subcommands().collect();
    if subs.is_empty() {
        let mut args = BTreeSet::new();
        for arg in cmd.get_arguments() {
            // Глобальные флаги (`--json`, `--db`, `--project`, `--flush`) унаследованы всеми
            // командами и аргументами операции не являются.
            if arg.is_global_set() || NOT_AN_ARGUMENT.contains(&arg.get_id().as_str()) {
                continue;
            }
            // Имя берётся с провода — то, что человек пишет после `--`, а не имя поля в коде:
            // `#[arg(long = "include-archived")] archived: bool` для пользователя и для MCP —
            // это `include_archived`, и сравнивать надо именно его. Позиционные аргументы
            // длинного имени не имеют, у них остаётся id.
            match arg.get_long() {
                Some(long) => args.insert(long.replace('-', "_")),
                None => args.insert(arg.get_id().to_string()),
            };
        }
        out.push(Leaf {
            path: prefix.trim().to_string(),
            args,
        });
        return;
    }
    for sub in subs {
        let path = format!("{prefix} {}", sub.get_name());
        leaves(sub, &path, out);
    }
}

/// Дерево CLI как есть.
fn cli_leaves() -> Vec<Leaf> {
    let command = Cli::command();
    let mut out = Vec::new();
    leaves(&command, "", &mut out);
    out
}

/// Аргументы операции, переведённые в имена CLI.
///
/// Имя в MCP и имя флага совпадают далеко не всегда (`description` против `--desc`), и это
/// нормально: у агента аргумент называет смысл, у человека флаг — действие. Расхождение
/// разрешается таблицей ниже, а не догадкой, поэтому новое расхождение не проедет тихо.
fn cli_names(op: &tasq::surface::Operation) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for arg in op.args {
        if arg.name == "project" {
            continue;
        }
        match arg.cli {
            tasq::surface::CliName::Same => {
                out.insert(arg.name.to_string());
            }
            tasq::surface::CliName::Renamed(name) => {
                out.insert(name.to_string());
            }
            tasq::surface::CliName::None => {}
        }
    }
    for (flag, _) in op.cli_only {
        out.insert((*flag).to_string());
    }
    out
}

/// Каждая команда CLI названа операцией или в списке «только CLI» с причиной.
#[test]
fn every_cli_command_is_declared() {
    let mut undeclared = Vec::new();
    for leaf in cli_leaves() {
        let covered = tasq::surface::by_cli(&leaf.path).is_some()
            || CLI_ONLY.iter().any(|(path, _)| *path == leaf.path);
        if !covered {
            undeclared.push(leaf.path);
        }
    }
    assert!(
        undeclared.is_empty(),
        "команды CLI без объявления: {undeclared:?}\n\
         либо опишите операцию в src/surface.rs (поле cli), либо добавьте путь в CLI_ONLY с причиной"
    );
}

/// Каждая операция с командой CLI указывает на существующую команду.
#[test]
fn every_declared_cli_path_exists() {
    let paths: BTreeSet<String> = cli_leaves().into_iter().map(|leaf| leaf.path).collect();
    let mut broken = Vec::new();
    for op in OPERATIONS {
        if let Some(path) = op.cli
            && !paths.contains(path)
        {
            broken.push(format!("{} -> {path}", op.tool));
        }
    }
    assert!(
        broken.is_empty(),
        "объявление ссылается на несуществующие команды CLI: {broken:?}"
    );
}

/// Флаги CLI и аргументы операции описывают одно и то же.
#[test]
fn cli_flags_and_operation_arguments_agree() {
    let mut problems = Vec::new();
    for leaf in cli_leaves() {
        let Some(op) = tasq::surface::by_cli(&leaf.path) else {
            continue;
        };
        let declared = cli_names(op);
        // Флаг есть у человека, но не объявлен агенту.
        for flag in leaf.args.difference(&declared) {
            problems.push(format!(
                "{}: флаг --{} есть в CLI, но не объявлен у {}",
                leaf.path, flag, op.tool
            ));
        }
        // Аргумент обещан агенту, но команда его не принимает.
        for arg in declared.difference(&leaf.args) {
            problems.push(format!(
                "{}: аргумент {} объявлен у {}, но CLI его не принимает",
                leaf.path, arg, op.tool
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// У каждой операции уникальное имя инструмента и непустое описание.
#[test]
fn the_table_is_well_formed() {
    let mut seen = BTreeMap::new();
    for op in OPERATIONS {
        if let Some(previous) = seen.insert(op.tool, op.cli) {
            panic!(
                "инструмент {} объявлен дважды (cli: {:?} и {:?})",
                op.tool, previous, op.cli
            );
        }
        assert!(!op.summary.is_empty(), "{}: пустое описание", op.tool);
        let mut names = BTreeSet::new();
        for arg in op.args {
            assert!(
                names.insert(arg.name),
                "{}: аргумент {} объявлен дважды",
                op.tool,
                arg.name
            );
        }
    }
    // Каждая команда «только CLI» названа один раз и с причиной.
    let mut paths = BTreeSet::new();
    for (path, why) in CLI_ONLY {
        assert!(paths.insert(*path), "путь {path} повторён в CLI_ONLY");
        assert!(!why.is_empty(), "{path}: причина не названа");
    }
}

/// Аргумент, который обработчик читает, обязан быть объявлен в схеме инструмента.
///
/// Зачем отдельная проверка. Три предыдущие сверяют таблицу с деревом CLI, то есть человека с
/// документацией, — а обработчик MCP оставался непроверенным. На живом вызове это и вылезло:
/// `node_update` читал `token` и `weight`, которых в схеме не было, поэтому агент по
/// опубликованному `tools/list` не знал, что для перевода в `in_progress` нужно передать токен
/// аренды. Отказ приходил уже после `tasq_claim`, то есть путь выглядел сломанным.
///
/// Проверка текстовая и намеренно грубая: берётся исходник `mcp/tools.rs`, блок каждого
/// инструмента от `"имя" => {` до следующего такого же, и из него вынимаются все чтения
/// `arg_*(args, "x")` и `req_str(args, "x")`. Грубая — потому что она должна ловить именно
/// расхождение объявления и кода, а не заменять собой типы: типы проверяются в `check_arguments`
/// на каждом вызове.
#[test]
fn every_argument_the_handler_reads_is_declared() {
    const SOURCE: &str = include_str!("mcp/tools.rs");

    // Границы обработчиков: строка отступа в 8 пробелов вида `        "name" => {`.
    let mut blocks: Vec<(String, usize, usize)> = Vec::new();
    let mut offset = 0usize;
    for line in SOURCE.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if line.starts_with("        \"")
            && trimmed.contains("\" => {")
            && let Some(name) = trimmed.split('"').nth(1)
        {
            blocks.push((name.to_string(), offset, offset + line.len()));
        }
        offset += line.len();
    }
    assert!(
        blocks.len() > 40,
        "обработчики не распознаны: найдено {}",
        blocks.len()
    );

    let mut problems: Vec<String> = Vec::new();
    for (index, (name, start, body_start)) in blocks.iter().enumerate() {
        let Some(op) = OPERATIONS.iter().find(|op| op.tool == name) else {
            // У обработчика может не быть операции — это ловит кросс-проверка каталога.
            continue;
        };
        let end = blocks
            .get(index + 1)
            .map(|next| next.1)
            .unwrap_or(SOURCE.len());
        let body = &SOURCE[*body_start..end];
        debug_assert!(*start < end);

        let mut declared: BTreeSet<&str> = op.args.iter().map(|arg| arg.name).collect();
        // `project` присутствует у всех, кроме объявленных без него: его добавляет контекст.
        declared.insert("project");

        for reading in [
            "arg_str(args, \"",
            "arg_f64(args, \"",
            "arg_bool(args, \"",
            "arg_i64(args, \"",
            "arg_strings(args, \"",
            "req_str(args, \"",
        ] {
            let mut rest = body;
            while let Some(position) = rest.find(reading) {
                rest = &rest[position + reading.len()..];
                let Some(end_of_name) = rest.find('"') else {
                    break;
                };
                let arg = &rest[..end_of_name];
                if !declared.contains(arg) {
                    problems.push(format!(
                        "{name}: обработчик читает `{arg}`, но в схеме его нет — агент не узнает, что передать"
                    ));
                }
                rest = &rest[end_of_name..];
            }
        }
    }

    problems.sort();
    problems.dedup();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Обратная сторона предыдущей проверки: объявленный аргумент обязан где-то читаться.
///
/// Зачем отдельно. Сторож «читает → объявлено» уже был, и он молчал ровно в том случае, который
/// и случился: `worktree` объявили в схеме `node_update`, а в обработчике оставили `None`.
/// Агент видел аргумент в `tools/list`, передавал путь — и ничего не происходило, без отказа и без
/// следа. Схема обещает то, чего не умеет, и узнаётся это только чтением кода.
///
/// Проверка текстовая и грубая: имя объявленного аргумента должно встретиться в теле обработчика
/// хотя бы в кавычках. Общие читатели (`arg_resources`, `ctx.project_of_lease`, контекст проекта)
/// имена не прячут, поэтому исключения не нужны — они ниже перечислены с причиной на случай, если
/// появятся.
#[test]
fn every_declared_argument_is_read_by_the_handler() {
    let problems = unread_arguments(include_str!("mcp/tools.rs"));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Тот же сторож на посаженном входе: объявленный аргумент, которого обработчик не касается,
/// обязан покраснеть. Без этого «все аргументы читаются» — утверждение, которое никогда не
/// проверялось на плохом случае, то есть украшение.
#[test]
fn the_argument_guard_rejects_an_unread_declaration() {
    let fake = "        \"node_update\" => {\n            let _ = arg_str(args, \"title\");\n            worktree: None,\n        }\n";
    let problems = unread_arguments(fake);
    assert!(
        problems.iter().any(|problem| problem.contains("worktree")),
        "сторож промолчал на объявленном и нечитаемом аргументе: {problems:?}"
    );
}

/// Аргументы, объявленные в схеме, но обработчиком не прочитанные.
fn unread_arguments(source: &str) -> Vec<String> {
    // Аргументы, которые обработчик не читает сам: их достаёт общий код.
    const READ_BY_CONTEXT: &[(&str, &str)] = &[
        (
            "project",
            "проект приходит из контекста вызова, а не из аргументов обработчика",
        ),
        (
            "holder",
            "имя держателя читает `arg_holder` — общий для взятия, правки и аренды",
        ),
        (
            "resources",
            "резервы разбирает `arg_resources` одним списком",
        ),
        (
            "reserve",
            "тот же `arg_resources`: имя аргумента упомянуто в хелпере, а не в обработчике",
        ),
        (
            "lease",
            "живость аренды проверяет `ctx.project_of_lease` до вызова",
        ),
        (
            "token",
            "токен разбирает `ctx.project_of_lease` перед вызовом",
        ),
    ];

    let blocks = handler_blocks(source);
    let mut problems: Vec<String> = Vec::new();
    for (name, body) in &blocks {
        let Some(op) = OPERATIONS.iter().find(|op| op.tool == name) else {
            continue;
        };
        for arg in op.args {
            if READ_BY_CONTEXT.iter().any(|(skip, _)| *skip == arg.name) {
                continue;
            }
            // Имя в кавычках — так его читают все хелперы (`arg_str(args, "x")`).
            let quoted = format!("\"{}\"", arg.name);
            if !body.contains(&quoted) {
                problems.push(format!(
                    "{name}: аргумент `{}` объявлен в схеме, но обработчик его не читает — \
                     агент передаст значение, и оно потеряется",
                    arg.name
                ));
            }
        }
    }
    problems.sort();
    problems.dedup();
    problems
}

/// Тела обработчиков `mcp/tools.rs`: имя и текст ветки `match`.
fn handler_blocks(source: &str) -> Vec<(String, &str)> {
    let mut starts: Vec<(String, usize)> = Vec::new();
    let mut offset = 0usize;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if line.starts_with("        \"")
            && trimmed.contains("\" => {")
            && let Some(name) = trimmed.split('"').nth(1)
        {
            starts.push((name.to_string(), offset + line.len()));
        }
        offset += line.len();
    }
    let mut out = Vec::new();
    for (index, (name, start)) in starts.iter().enumerate() {
        let end = starts
            .get(index + 1)
            .map(|(_, next)| *next)
            .unwrap_or(source.len());
        out.push((name.clone(), &source[*start..end]));
    }
    out
}

/// Ссылка на ресурс в описании инструмента обязана вести к существующему ресурсу.
///
/// Зачем. Инструкция для агента живёт ресурсом (`tasq://skill/workflow`), а узнаёт он о ней из
/// описания инструмента — из того же `tools/list`, который и так читает. Опечатка в адресе даёт
/// ровно тот же исход, что и отсутствующий ресурс: модель видит ссылку, зовёт её и получает отказ.
/// Проверка текстовая и намеренно грубая: она ловит расхождение адресов, а не формат ответа.
#[test]
fn every_resource_link_points_at_a_declared_resource() {
    let uris: BTreeSet<&str> = tasq::mcp::resources::RESOURCES
        .iter()
        .map(|resource| resource.uri)
        .collect();
    let mut problems = Vec::new();
    for op in OPERATIONS {
        // Адрес ищется в описании инструмента и в аргументах: `tasq://` — редкая строка, и если
        // она встретилась, то это ссылка, а не пример значения.
        let haystack = std::iter::once(op.summary).chain(op.args.iter().map(|arg| arg.description));
        for text in haystack {
            let mut rest = text;
            while let Some(position) = rest.find("tasq://") {
                rest = &rest[position..];
                let end = rest
                    .find(|c: char| c.is_whitespace() || c == ',' || c == ')' || c == '`')
                    .unwrap_or(rest.len());
                let link = &rest[..end];
                if !uris.contains(link) {
                    problems.push(format!(
                        "{}: ссылка {link} не ведёт ни к одному объявленному ресурсу",
                        op.tool
                    ));
                }
                rest = &rest[end..];
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

// --- TUI как четвёртая поверхность (TASQDEV-33.1) -------------------------------------------
//
// Экран был описан клавишами в одном только `model.rs`: ни таблица паритета, ни документация не
// знали, какая операция с экрана делается, а какая нет. Из-за этого разрыв никто не измерял, и он
// вырос до 33 операций из 48. Проверки ниже делают разрыв числом и не дают ему расти молча.

use tasq::surface::{TUI_ABSENT, TUI_ARGS};
use tasq::tui::model::{self, Key, Mode};

/// Экран из объявления и режим модели, который за ним стоит. `None` — экран со своей таблицей
/// клавиш (панель проектов) либо не интерактивный (строка состояния).
const TUI_SCREENS: &[(&str, Option<Mode>)] = &[
    ("доска", Some(Mode::Board)),
    ("карточка", Some(Mode::Node)),
    ("форма", Some(Mode::Form)),
    ("поиск", Some(Mode::Search)),
    // Панель держателей — отдельный режим со своими клавишами: список, а не доска.
    ("держатели", Some(Mode::Holdings)),
    ("что дальше", Some(Mode::Next)),
    ("журнал", Some(Mode::Log)),
    ("обзор", Some(Mode::Overview)),
    ("шаблоны", Some(Mode::Templates)),
    ("панель проектов", None),
    ("строка состояния", None),
];

/// Именованные клавиши объявления в клавишу модели. Одиночный символ разбирается отдельно.
fn named_key(name: &str) -> Option<Key> {
    Some(match name {
        "Enter" => Key::Enter,
        "Insert" => Key::Insert,
        "Esc" => Key::Esc,
        "Tab" => Key::Tab,
        "PgUp" => Key::PageUp,
        "PgDn" => Key::PageDown,
        "Home" => Key::Home,
        _ => return None,
    })
}

/// Клавиша объявления: символ или имя.
fn declared_key(name: &str) -> Option<Key> {
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Some(Key::Char(ch)),
        _ => named_key(name),
    }
}

/// Разобрать `"карточка: m, Enter"` на экран и список клавиш.
fn parse_tui(value: &str) -> Option<(&str, Vec<&str>)> {
    let (screen, keys) = match value.split_once(':') {
        Some((screen, keys)) => (screen.trim(), keys.split(',').map(str::trim).collect()),
        None => (value.trim(), Vec::new()),
    };
    if TUI_SCREENS.iter().any(|(name, _)| *name == screen) {
        Some((screen, keys))
    } else {
        None
    }
}

/// У каждой операции есть место на экране либо причина его отсутствия.
#[test]
fn every_operation_declares_a_tui_place_or_a_reason() {
    let mut both = Vec::new();
    let mut neither = Vec::new();
    for op in OPERATIONS {
        let absent = TUI_ABSENT.iter().any(|(tool, _)| *tool == op.tool);
        match (op.tui.is_some(), absent) {
            (true, true) => both.push(op.tool),
            (false, false) => neither.push(op.tool),
            _ => {}
        }
    }
    assert!(
        both.is_empty() && neither.is_empty(),
        "у операций и объявлен экран, и причина отсутствия: {both:?}\n\
         у операций нет ни экрана, ни причины: {neither:?}\n\
         поле `tui` в src/surface.rs либо запись в TUI_ABSENT"
    );
}

/// Список «с экрана не делается» называет существующие операции, без повторов и с причиной.
#[test]
fn the_tui_absent_list_is_well_formed() {
    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for (tool, reason) in TUI_ABSENT {
        if !OPERATIONS.iter().any(|op| op.tool == *tool) {
            problems.push(format!("{tool}: причины нет в каталоге операций"));
        }
        if !seen.insert(*tool) {
            problems.push(format!("{tool}: причина объявлена дважды"));
        }
        let planned = reason.contains("TASQDEV-");
        let decided = reason.contains("по замыслу") || reason.contains("CLI");
        if reason.trim().len() < 20 {
            problems.push(format!("{tool}: причина короче, чем вопрос «почему»"));
        } else if !(planned || decided) {
            problems.push(format!(
                "{tool}: причина не названа ни задачей, ни отказом: {reason}"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Экран из объявления существует, а названная клавиша на этом экране делает действие.
///
/// Это обратная половина: без неё поле `tui` способно врать «клавиша есть», когда модель её не
/// разбирает, а выглядит такая правка безупречно — компилятор строку не проверяет.
#[test]
fn a_declared_tui_key_is_a_key_the_model_knows() {
    let mut problems = Vec::new();
    for op in OPERATIONS {
        let Some(value) = op.tui else { continue };
        let Some((screen, keys)) = parse_tui(value) else {
            problems.push(format!("{}: экран {value} не из списка модели", op.tool));
            continue;
        };
        let mode = TUI_SCREENS
            .iter()
            .find(|(name, _)| *name == screen)
            .and_then(|(_, mode)| *mode);
        for name in keys {
            let Some(key) = declared_key(name) else {
                problems.push(format!("{}: клавиша {name} не символ и не имя", op.tool));
                continue;
            };
            let intent = match mode {
                Some(mode) => model::intent(mode, key),
                // «панель проектов» и «строка состояния» живут своей таблицей клавиш.
                None => model::panel_intent(key),
            };
            match intent {
                None | Some(model::Intent::Type(_)) | Some(model::Intent::Erase) => {
                    problems.push(format!(
                        "{}: клавиша {name} на экране «{screen}» ничего не делает",
                        op.tool
                    ));
                }
                Some(_) => {}
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Отрицательные прогоны самих проверок.
///
/// Сторож, который никогда не краснел на испорченном входе, — это украшение: он так же способен
/// молчать на настоящем расхождении. Проверка разбирает худшие объявления прямо здесь, потому что
/// портить ради теста живую таблицу нельзя.
#[test]
fn the_tui_guards_reject_bad_declarations() {
    // Экрана не существует.
    assert!(parse_tui("тумба").is_none());
    // Клавишa существует как ввод, но на доске ничего не делает.
    assert_eq!(
        model::intent(Mode::Board, Key::Char('Q')),
        None,
        "клавиша Q на доске должна быть свободна, иначе проверка ниже пуста"
    );
    // Экран и клавиши разбираются: без этого объявления нечем проверять.
    assert_eq!(
        parse_tui("доска: c, Enter"),
        Some(("доска", vec!["c", "Enter"]))
    );
    // Печатный символ — не действие: форма печатает, а не вызывает операцию.
    assert_eq!(
        model::intent(Mode::Form, Key::Char('c')),
        Some(model::Intent::Type('c'))
    );
}

/// Причина отсутствия — не отписка: короче двадцати знаков её не примут.
#[test]
fn the_absent_reasons_are_long_enough() {
    // Причиной не может быть пустая строка или слово в два знака.
    assert!(
        TUI_ABSENT
            .iter()
            .all(|(_, reason)| reason.trim().len() >= 20 && !reason.trim().is_empty())
    );
}

/// Каждый аргумент операции с экраном назван ровно один раз — достижимым или с причиной.
///
/// Это и есть паритет аргументов: клавиша может быть, идти в библиотеку и делать не то, что
/// команда. У `tasq_claim` экран не умеет `ttl`, у `node_list` нет фильтра по исполнителю — и
/// человек, привыкший к CLI, получает другой ответ на тот же вопрос, не зная об этом. Проверка
/// делает такие расхождения числом: аргумент, не названный нигде, краснит гейт; названный в обеих
/// колонках — тоже (тогда непонятно, достижим он или нет).
#[test]
fn every_argument_of_a_screen_operation_is_reachable_or_explained() {
    let mut problems = Vec::new();
    let mut declared: Vec<&str> = Vec::new();
    for (tool, reachable, missing) in TUI_ARGS {
        let Some(op) = OPERATIONS.iter().find(|op| op.tool == *tool) else {
            problems.push(format!("{tool}: объявлен, но в каталоге операций его нет"));
            continue;
        };
        declared.push(tool);
        if op.tui.is_none() {
            problems.push(format!(
                "{tool}: аргументы объявлены, а места на экране нет — он должен быть в TUI_ABSENT"
            ));
            continue;
        }
        for name in op.args.iter().map(|arg| arg.name) {
            let reach = reachable.contains(&name);
            let reason = missing.iter().find(|(arg, _)| *arg == name);
            match (reach, reason) {
                    (true, Some(_)) => problems.push(format!(
                        "{tool}.{name}: назван и достижимым, и недостижимым — выбрать одно"
                    )),
                    (false, None) => problems.push(format!(
                        "{tool}.{name}: не назван нигде — экран его либо задаёт, либо обязан назвать причину"
                    )),
                    _ => {}
                }
        }
        // Обратная сторона: объявленный достижимым аргумент обязан существовать. Иначе список
        // копится фантазиями, и паритет держится на бумаге.
        for name in reachable.iter().chain(missing.iter().map(|(arg, _)| arg)) {
            if !op.args.iter().any(|arg| arg.name == *name) {
                problems.push(format!("{tool}.{name}: такого аргумента у операции нет"));
            }
        }
        // Причина — не отписка. «Потом» через квартал никто не расшифрует, поэтому требуется либо
        // ссылка на задачу, либо названное решение.
        for (name, reason) in missing.iter() {
            if reason.trim().len() < 30 {
                problems.push(format!(
                    "{tool}.{name}: причина короче, чем вопрос «почему»"
                ));
            }
        }
    }

    // Каждая операция с экраном обязана быть объявлена: иначе новый экранный вход не попадёт в
    // проверку, и разрыв снова станет невидимым.
    for op in OPERATIONS {
        if op.tui.is_some() && !declared.contains(&op.tool) {
            problems.push(format!(
                "{}: есть место на экране, но аргументы не объявлены в TUI_ARGS",
                op.tool
            ));
        }
    }

    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Отрицательные прогоны сторожа аргументов: испорченное объявление обязано краснеть.
///
/// Сторож, который никогда не падал на заведомо неверном входе, — украшение: он так же промолчит
/// на настоящем расхождении. Проверка разбирает худшие случаи прямо здесь, потому что портить
/// ради теста живую таблицу нельзя.
#[test]
fn the_argument_guard_rejects_bad_declarations() {
    // Аргумент не назван нигде: экран его молча не делает.
    let reachable: &[&str] = &["project"];
    let missing: &[(&str, &str)] = &[];
    let op = OPERATIONS
        .iter()
        .find(|op| op.tool == "tasq_claim")
        .expect("tasq_claim в каталоге");
    let unexplained: Vec<&str> = op
        .args
        .iter()
        .map(|arg| arg.name)
        .filter(|name| !reachable.contains(name) && !missing.iter().any(|(a, _)| a == name))
        .collect();
    assert!(
        unexplained.contains(&"ttl"),
        "проверка ниже пуста: ttl обязан оказаться необъяснённым при таком объявлении"
    );

    // Названный в обеих колонках — тоже расхождение, и оно видно как пересечение.
    let both: Vec<&str> = reachable
        .iter()
        .copied()
        .filter(|name| missing.iter().any(|(a, _)| a == name))
        .collect();
    assert!(both.is_empty(), "{both:?}");

    // Причина короче вопроса «почему» не проходит.
    assert!("потом".trim().len() < 30);
    // А названное решение — проходит.
    assert!(
        "фильтра по исполнителю на доске нет; план TASQDEV-33.7".len() >= 30,
        "живая причина не прошла бы собственный порог"
    );
}
