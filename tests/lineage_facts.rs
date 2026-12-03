//! Числа в `docs/lineage.md` — из кода, а не из памяти.
//!
//! Документ о наследии утверждает две вещи, которые можно проверить машиной: сколько занимает каждая
//! область и сколько у трекера команд и инструментов. Без этого фраза «ядро — треть кода» через
//! полгода станет таким же украшением, как любая цифра, переписанная руками: код вырастет, документ
//! останется.
//!
//! Разбор терпит разделитель разрядов: в документе числа читаемые (`10 328`), и наивный поиск первой
//! цифровой группы вернул бы `10`. Поэтому число собирается из подряд идущих цифр, между которыми
//! стоит только пробел.

use std::fs;
use std::path::{Path, PathBuf};

use tasq::mcp::profile::ALL_TOOLS;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn doc() -> String {
    fs::read_to_string(repo().join("docs").join("lineage.md")).expect("docs/lineage.md")
}

/// Строки файлов по списку: файл, которого нет, считается нулём — это повод для отдельного
/// разговора, но не повод падать здесь.
fn loc(files: &[&str]) -> usize {
    let root = repo().join("src");
    let mut seen: Vec<&str> = Vec::new();
    let mut sum = 0;
    for name in files {
        if seen.contains(name) {
            continue;
        }
        seen.push(name);
        let path = root.join(name);
        if path.exists() {
            sum += fs::read_to_string(&path)
                .unwrap_or_default()
                .lines()
                .count();
        }
    }
    sum
}

/// Все числа строки, с пробелом-разделителем разрядов и без.
fn numbers(line: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut pending_space = false;
    for ch in line.chars() {
        if ch.is_ascii_digit() {
            if pending_space && !current.is_empty() {
                // пробел между цифрами — разделитель разрядов, число продолжается
                pending_space = false;
                current.push(ch);
            } else {
                if pending_space && current.is_empty() {
                    pending_space = false;
                }
                current.push(ch);
            }
        } else if ch == ' ' || ch == '\u{00a0}' {
            if !current.is_empty() {
                pending_space = true;
            }
        } else {
            if !current.is_empty() {
                out.push(current.parse().unwrap_or(0));
                current.clear();
            }
            pending_space = false;
        }
    }
    if !current.is_empty() {
        out.push(current.parse().unwrap_or(0));
    }
    out
}

fn line_with<'a>(text: &'a str, marker: &str) -> &'a str {
    text.lines()
        .find(|line| line.contains(marker))
        .unwrap_or_else(|| panic!("в docs/lineage.md нет строки с «{marker}»"))
}

/// Первое число строки, где встречается маркер (для таблиц «подпись | число»).
fn number_near(text: &str, marker: &str) -> usize {
    *numbers(line_with(text, marker))
        .first()
        .unwrap_or_else(|| panic!("в строке с «{marker}» не нашлось числа"))
}

/// Число, стоящее перед маркером в той же строке: так читается проза — «48 инструментов».
fn number_before(text: &str, marker: &str) -> usize {
    let line = line_with(text, marker);
    let cut = line.find(marker).expect("маркер есть — его искали");
    *numbers(&line[..cut])
        .last()
        .unwrap_or_else(|| panic!("перед «{marker}» нет числа"))
}

/// Допуск сверки: документ описывает пропорции, а не ведёт бухгалтерию.
///
/// Точное равенство требовало переписывать числа после каждой правки кода — и сторож краснел
/// трижды за час на изменениях в десяток строк. Такой сторож учат отключать, он перестаёт
/// ловить сдвиг пропорций, ради которого написан. Два процента — это заметно меньше сдвига,
/// который стоит обсуждать, и заметно больше шума от одной правки.
const TOLERANCE: f64 = 0.02;

fn within(claimed: usize, actual: usize) -> bool {
    if actual == 0 {
        return claimed == 0;
    }
    let diff = (claimed as f64 - actual as f64).abs();
    diff / actual as f64 <= TOLERANCE
}

/// Таблица LOC: число стоит после подписи.
fn compare(marker: &str, actual: usize) {
    let claimed = number_near(&doc(), marker);
    assert!(
        within(claimed, actual),
        "docs/lineage.md: у «{marker}» записано {claimed}, в коде {actual} — расхождение больше 2 %"
    );
}

/// Проза: число стоит перед подписью.
fn compare_before(marker: &str, actual: usize) {
    let claimed = number_before(&doc(), marker);
    assert_eq!(
        claimed, actual,
        "docs/lineage.md: перед «{marker}» записано {claimed}, в коде {actual}"
    );
}

#[test]
fn the_loc_table_matches_the_code() {
    let core = &[
        "node.rs",
        "lease.rs",
        "resource.rs",
        "edge.rs",
        "status.rs",
        "tree.rs",
        "note.rs",
        "comment.rs",
        "template.rs",
        "burnup.rs",
        "overview.rs",
        "history.rs",
        "activity.rs",
        "archive.rs",
        "refs.rs",
        "meta.rs",
        "project.rs",
        "git.rs",
    ];
    let surface = &[
        "mcp/mod.rs",
        "mcp/tools.rs",
        "mcp/rpc.rs",
        "mcp/resources.rs",
        "mcp/profile.rs",
        "surface.rs",
        "surface_checks.rs",
        "budget.rs",
        "connect.rs",
    ];
    let ui = &[
        "main.rs",
        "lib.rs",
        "tui.rs",
        "tui/app.rs",
        "tui/model.rs",
        "tui/actions.rs",
        "tui/hits.rs",
        "tui/theme.rs",
    ];
    let observability = &["metrics.rs", "audit.rs", "bench.rs", "watch.rs", "docs.rs"];
    let transfer = &["transfer.rs"];

    compare("ядро трекера", loc(core));
    compare("CLI и TUI", loc(ui));
    compare("поверхность MCP", loc(surface));
    compare("наблюдаемость", loc(observability));
    compare("перенос данных", loc(transfer));

    let total = loc(core) + loc(ui) + loc(surface) + loc(observability) + loc(transfer);
    compare("**итого**", total);
}

/// Сколько команд видит человек в `tasq --help`: раздел `Commands:`, по строке на команду.
///
/// Считается запуском бинаря, а не списком в коде: документ говорит о том, что видит пользователь, и
/// расхождение между `--help` и поверхностью — отдельный дефект, который этот тест называет вслух.
fn cli_command_count() -> usize {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tasq"))
        .arg("--help")
        .output()
        .expect("tasq --help");
    let text = String::from_utf8_lossy(&out.stdout);
    let mut inside = false;
    let mut count = 0;
    for line in text.lines() {
        if line.starts_with("Commands:") {
            inside = true;
            continue;
        }
        if inside {
            if line.trim().is_empty() {
                break;
            }
            // Команда — строка с двумя пробелами отступа и именем; многострочные описания
            // начинаются с большего отступа.
            let trimmed = line.trim_start();
            if line.starts_with("  ")
                && !line.starts_with("   ")
                && trimmed.starts_with(|ch: char| ch.is_ascii_lowercase())
            {
                count += 1;
            }
        }
    }
    count
}

/// Число команд и инструментов: то, чем документ подтверждает «функциональный посыл выполнен».
#[test]
fn the_surface_figures_match() {
    compare_before("MCP-инструментов", ALL_TOOLS.len());
    // `help` — не команда, а подсказка, которую clap добавляет сам: в документе её не считают.
    compare_before("команд CLI", cli_command_count() - 1);
}
