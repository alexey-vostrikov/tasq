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
