//! Дисциплина экрана: TUI не имеет своей половины правил.
//!
//! Экран — четвёртая поверхность того же трекера (рядом с CLI и MCP). Пока он читает базу теми
//! же библиотечными функциями, поверхности согласованы по построению: правка `node::list` или
//! `overview::board` доходит до всех одновременно. Как только в экране появляется собственный SQL, там заводится ВТОРОЕ определение тех же правил — и при следующей правке вьюхи
//! или набора статусов экран начнёт врать молча: тесты CLI и MCP его запрос не исполняют.
//!
//! Живой пример того, куда это ведёт, уже разобран в `docs/lineage.md`: `tags` и `metadata`
//! появились сначала в CLI, и две поверхности сутки обещали разное.

use std::fs;
use std::path::Path;

/// Файлы экрана.
const FILES: &[&str] = &[
    "src/tui.rs",
    "src/tui/app.rs",
    "src/tui/actions.rs",
    "src/tui/hits.rs",
    "src/tui/markdown.rs",
    "src/tui/model.rs",
    "src/tui/theme.rs",
];

/// Что считается самостоятельным обращением к базе.
const MARKERS: &[&str] = &[
    "SELECT ",
    "UPDATE ",
    "INSERT ",
    "DELETE FROM",
    ".prepare(",
    ".execute(",
    ".query_row(",
    ".query_map(",
];

/// Производящая часть файла: всё до первого `#[cfg(test)]`.
///
/// Граница берётся по первому вхождению, потому что тестовые модули в этих файлах стоят в конце.
/// Если кто-то вставит тест в середину файла, проверка не ослабнет: она просто перестанет видеть
/// код после границы, а такое изменение само по себе видно в дифе.
fn production(text: &str) -> &str {
    match text.find("#[cfg(test)]") {
        Some(cut) => &text[..cut],
        None => text,
    }
}

/// Что в тексте является самостоятельным SQL.
fn hits(text: &str) -> Vec<(usize, &'static str)> {
    let mut out = Vec::new();
    for (number, line) in production(text).lines().enumerate() {
        let code = line.split("//").next().unwrap_or(line);
        for marker in MARKERS {
            if code.contains(marker) {
                out.push((number + 1, *marker));
                break;
            }
        }
    }
    out
}

#[test]
fn the_screen_reads_the_database_only_through_the_library() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut problems = Vec::new();
    for file in FILES {
        let text = fs::read_to_string(root.join(file))
            .unwrap_or_else(|err| panic!("{file} не читается: {err}"));
        for (line, marker) in hits(&text) {
            problems.push(format!("{file}:{line}: {marker}"));
        }
    }
    assert!(
        problems.is_empty(),
        "экран ходит в базу сам, минуя библиотеку:\n{}\n\
         правильное место для запроса — `node.rs`, `overview.rs` или `activity.rs`, где он есть \
         у CLI и MCP тоже",
        problems.join("\n")
    );
}

/// Сторож обязан краснеть на испорченном входе, иначе он украшение.
#[test]
fn the_guard_sees_a_planted_query() {
    let planted = "\
pub fn load(conn: &Connection) -> Result<()> {
    let holder = conn.query_row(\"SELECT holder FROM attempts\", [], |row| row.get(0))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    fn this_is_not_production() {
        let _ = \"SELECT 1\";
    }
}
";
    let found = hits(planted);
    assert_eq!(found.len(), 1, "посаженный запрос не замечен: {found:?}");
    assert_eq!(found[0].0, 2, "названа не та строка");
    // Тестовая часть под проверкой не числится: ей читать базу можно.
    assert!(!found.iter().any(|(line, _)| *line > 5));
}
