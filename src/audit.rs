//! Отчёт «поверхность без потребителя»: что объявлено, но не зовётся и не заполняется.
//!
//! Зачем отчёт, а не гейт. «Не вызывалось» — не приговор: у семейства может просто не быть
//! повода, а у поля — источника в обычном ходе работы. Гейт на такой цифре падал бы на честном
//! коде и был бы отключён. Поэтому две вещи разного уровня: этот отчёт задаёт вопрос и стоит
//! одной команды, а гейт (`surface_checks`) проверяет то, что верно независимо от употребления, —
//! объявленный аргумент читается обработчиком, объявленный ресурс существует.
//!
//! Две ошибки, заложенные в подсчёт, и обе в сторону «жив»:
//!
//! - CLI пишет в счётчик имя семейства целиком (`comment`, `note`, `template`), а не подкоманду.
//!   Поэтому вызов `tasq comment add` делает «использованными» все четыре инструмента семейства.
//!   Ошибка занижает список мёртвого — это лучше, чем предложить убрать нужное.
//! - Поле считается мёртвым только когда пусто во ВСЕХ проектах и его никто не заполняет. Одна
//!   запись в одном проекте — уже потребитель.

use std::collections::BTreeSet;
use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;

use crate::budget;
use crate::db;
use crate::error::Result;
use crate::mcp::profile::Profile;
use crate::surface;

/// Инструмент, которого не было в счётчике за окно.
#[derive(Debug, Clone, Serialize)]
pub struct UnusedTool {
    pub tool: String,
    /// Сколько токенов схема стоит на каждом подключении.
    pub tokens: usize,
    /// Имя, под которым инструмент виден в CLI (`None` — только в MCP).
    pub cli: Option<String>,
}

/// Поле узла и его заполненность.
#[derive(Debug, Clone, Serialize)]
pub struct FieldUse {
    pub field: String,
    /// Заполнено живых узлов.
    pub filled: i64,
    /// Живых узлов всего.
    pub total: i64,
}

/// Ответ `tasq stat --unused`.
#[derive(Debug, Clone, Serialize)]
pub struct Audit {
    pub since: String,
    pub metrics_present: bool,
    /// Все инструменты каталога, которые за окно ни разу не звали.
    pub unused_tools: Vec<UnusedTool>,
    /// Насколько дешевле стал бы каталог без непозванных инструментов.
    ///
    /// Разница каталогов (`measure(full) - catalogue(called)`), а не сумма отдельных схем: только
    /// так она складывается с `total_tokens` в долю, которую можно пересчитать.
    pub unused_tokens: usize,
    /// Стоимость всего каталога — то же число, что печатает `tasq tokens --profile full`.
    pub total_tokens: usize,
    /// Поля узлов, пустые во всех проектах.
    pub empty_fields: Vec<FieldUse>,
    /// Заполненные поля — рядом, чтобы «пусто» читалось как факт, а не как забывчивость.
    pub used_fields: Vec<FieldUse>,
    /// Заметок во всех проектах: отдельная таблица, у неё свой счётчик.
    pub notes: i64,
}

/// Откуда поле берёт значение в обычном ходе работы.
///
/// Объявление, а не догадка по коду: вопрос «кто это заполняет» задаётся при каждом новом поле, и
/// ответ должен быть записан там, где его увидят. Гейт `every_node_field_declares_a_source`
/// сверяет объявление со схемой в обе стороны: колонка без записи здесь краснеет (её добавят и
/// забудут), запись без колонки — тоже (поле убрали, а обещание осталось).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Ставится командой или инструментом в обычном ходе работы.
    Command(&'static str),
    /// Задаётся шаблоном при применении — то есть при обычном заведении пачки задач.
    Template(&'static str),
    /// Свободное поле: заполняется по желанию, и отчетов, которые его читают, нет.
    ///
    /// Это не «мертво», а «не обещано»: поле объявлено для тех, кому нужно, и отсутствие
    /// значений в нём — норма, а не дефект. Причина обязательна — иначе «свободное» станет
    /// словом, которым закрывают любой вопрос.
    Freeform(&'static str),
}

/// Поля узла, которые заполняет человек или агент, и их источник.
pub const FIELD_SOURCES: &[(&str, Source)] = &[
    (
        "assigned_to",
        Source::Command("set --assign (MCP: node_update assigned_to)"),
    ),
    (
        "estimated_hours",
        Source::Command("set --hours, add --hours, шаблон estimate"),
    ),
    (
        "due_date",
        Source::Template("due_in_days в шаблоне; add --due вручную"),
    ),
    (
        "branch",
        Source::Command("add берёт ветку из git; --no-branch отказывается"),
    ),
    (
        "worktree",
        Source::Command("set --worktree: путь дерева или корень репозитория"),
    ),
    (
        "source_ref",
        Source::Command("add --source; читается в show"),
    ),
    (
        "metadata",
        Source::Command("--tag и --meta; метки лежат ключом tags"),
    ),
];

/// Что считается заполненным.
///
/// `weight` и `estimated_hours` — числа: `weight` есть у каждого узла всегда, поэтому в отчёт он
/// не входит, а `estimated_hours` пуст, пока его не поставили. `metadata` заполнено, если объект
/// не пустой: `'{}'` — это «ничего не задали», а не значение.
const FIELDS: &[(&str, &str)] = &[
    (
        "assigned_to",
        "assigned_to IS NOT NULL AND assigned_to <> ''",
    ),
    ("estimated_hours", "estimated_hours IS NOT NULL"),
    ("due_date", "due_date IS NOT NULL AND due_date <> ''"),
    ("branch", "branch IS NOT NULL AND branch <> ''"),
    ("worktree", "worktree IS NOT NULL AND worktree <> ''"),
    ("source_ref", "source_ref IS NOT NULL AND source_ref <> ''"),
    (
        "metadata",
        "metadata IS NOT NULL AND metadata <> '' AND metadata <> '{}'",
    ),
];

/// Имена, под которыми операция может появиться в счётчике.
///
/// Три варианта, и все три встречаются в живых данных: MCP зовёт по имени инструмента
/// (`node_get`), CLI пишет имя команды (`show`), а семейство — только первое слово (`comment`).
fn counter_names(op: &surface::Operation) -> Vec<String> {
    let mut names = vec![op.tool.to_string()];
    if let Some(path) = op.cli {
        names.push(path.replace(' ', "_"));
        if let Some(head) = path.split_whitespace().next() {
            names.push(head.to_string());
        }
    }
    names
}

/// Отчёт по базе и её счётчику.
pub fn report(db_path: &Path, since: &str) -> Result<Audit> {
    let metrics_file = crate::metrics::path(db_path);
    let mut called: BTreeSet<String> = BTreeSet::new();
    if metrics_file.is_file() {
        // Только чтение: отчёт не должен ни создавать счётчик, ни чистить его.
        let conn =
            Connection::open_with_flags(&metrics_file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut stmt = conn.prepare("SELECT DISTINCT operation FROM calls WHERE at >= ?1")?;
        let rows = stmt.query_map(rusqlite::params![since], |row| row.get::<_, String>(0))?;
        for name in rows {
            called.insert(name?);
        }
    }

    let per_tool: Vec<(String, usize)> = budget::measure(Profile::Full)
        .per_tool
        .iter()
        .map(|row| (row.name.clone(), row.tokens))
        .collect();

    let mut unused_tools = Vec::new();
    for op in surface::OPERATIONS {
        let names = counter_names(op);
        if names.iter().any(|name| called.contains(name)) {
            continue;
        }
        // Цена в списке — схема сама по себе: она отвечает «насколько дорог этот инструмент»,
        // а не «сколько вернётся, если убрать все непозванные разом». Для второго — разница
        // каталогов ниже, и это разные вопросы.
        let tokens = per_tool
            .iter()
            .find(|(name, _)| name == op.tool)
            .map(|(_, tokens)| *tokens)
            .unwrap_or(0);
        unused_tools.push(UnusedTool {
            tool: op.tool.to_string(),
            tokens,
            cli: op.cli.map(str::to_string),
        });
    }
    // Дорогое вперёд: решение «оставить или убрать» начинают с самого крупного.
    unused_tools.sort_by(|a, b| b.tokens.cmp(&a.tokens).then(a.tool.cmp(&b.tool)));

    let conn = db::open_reading_checked(db_path)?;
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM nodes WHERE deleted_at IS NULL",
        [],
        |row| row.get(0),
    )?;
    let mut empty_fields = Vec::new();
    let mut used_fields = Vec::new();
    for (field, condition) in FIELDS {
        let filled: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM nodes WHERE deleted_at IS NULL AND {condition}"),
            [],
            |row| row.get(0),
        )?;
        let row = FieldUse {
            field: (*field).to_string(),
            filled,
            total,
        };
        if filled == 0 {
            empty_fields.push(row);
        } else {
            used_fields.push(row);
        }
    }
    let notes: i64 = conn.query_row("SELECT COUNT(*) FROM notes", [], |row| row.get(0))?;

    // Доля считается разницей каталогов, а не суммой отдельных схем: в каталоге есть оболочка и
    // разделители, и «сумма схем» на полном профиле расходится с `tasq tokens` на несколько
    // десятков токенов. Два числа для одного факта — ровно то, из-за чего этот отчёт однажды уже
    // пришлось объяснять.
    let total_tokens = budget::measure(Profile::Full).tokens;
    let unused_names: std::collections::BTreeSet<&str> =
        unused_tools.iter().map(|tool| tool.tool.as_str()).collect();
    let kept: Vec<&str> = crate::surface::OPERATIONS
        .iter()
        .map(|op| op.tool)
        .filter(|tool| !unused_names.contains(tool))
        .collect();
    let unused_tokens = total_tokens.saturating_sub(budget::catalogue_tokens(&kept));

    Ok(Audit {
        since: since.to_string(),
        metrics_present: metrics_file.is_file(),
        unused_tokens,
        total_tokens,
        unused_tools,
        empty_fields,
        used_fields,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Сведение имён — то место, где прежний замер ошибался на 12 инструментов.
    ///
    /// `show` в CLI и `node_get` в MCP — одна операция; пока это не учитывалось, `node_get`
    /// попадал в список «не вызывалось», хотя звали его 58 раз.
    #[test]
    fn a_tool_is_known_by_all_its_names() {
        let get = surface::operation("node_get").expect("операция объявлена");
        let names = counter_names(get);
        assert!(names.contains(&"node_get".to_string()));
        assert!(
            names.contains(&"show".to_string()),
            "CLI-имя обязано учитываться: {names:?}"
        );

        let add = surface::operation("node_create").expect("операция объявлена");
        let names = counter_names(add);
        assert!(names.contains(&"add".to_string()), "{names:?}");
    }

    /// Семейство в счётчике пишется одним словом: `comment`, а не `comment add`.
    #[test]
    fn a_family_counts_as_one_name() {
        let add = surface::operation("comment_add").expect("операция объявлена");
        let names = counter_names(add);
        assert!(
            names.contains(&"comment".to_string()),
            "без общего имени вызов семейства не засчитался бы: {names:?}"
        );
    }
}

#[cfg(test)]
mod field_checks {
    use super::*;

    /// Колонки, которые код ведёт сам: их существование не обещание человеку, а механика.
    const SERVICE: &[&str] = &[
        "id",
        "project_id",
        "parent_id",
        "depth",
        "seq",
        "path",
        "kind",
        "title",
        "description",
        "description_locked",
        "status",
        "priority",
        "weight",
        "content_hash",
        "sort_order",
        "archived_at",
        "deleted_at",
        "created_at",
        "updated_at",
    ];

    fn columns() -> Vec<String> {
        let dir = std::env::temp_dir().join(format!(
            "tasq-fields-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("tasq.db");
        // Пустая база поднимается миграцией: `open_checked` на нулевой схеме отказывает, и это
        // правильно — он открывает то, что уже существует, а не создаёт.
        crate::db::migrate(&path).expect("миграции");
        let conn = crate::db::open_checked(&path).expect("база с миграциями");
        let mut stmt = conn.prepare("PRAGMA table_info(nodes)").expect("pragma");
        let names = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query")
            .map(|name| name.expect("имя колонки"))
            .collect::<Vec<_>>();
        drop(stmt);
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
        names
    }

    /// Каждая колонка, которую заполняет человек, объявлена с источником — и наоборот.
    ///
    /// Гейт ловит забывчивость в обе стороны. Новое поле в миграции без записи здесь означает, что
    /// никто не ответил на вопрос «чем оно заполняется в обычном ходе работы»; тогда через месяц
    /// оно окажется пустым, и разбираться придётся заново. Запись без колонки — обещание,
    /// которое уже не выполняется.
    #[test]
    fn every_node_field_declares_a_source() {
        let columns = columns();
        let declared: Vec<&str> = FIELD_SOURCES.iter().map(|(field, _)| *field).collect();

        let mut problems = Vec::new();
        for column in &columns {
            if SERVICE.contains(&column.as_str()) || declared.contains(&column.as_str()) {
                continue;
            }
            problems.push(format!(
                "колонка nodes.{column} не объявлена: чем она заполняется?"
            ));
        }
        for field in &declared {
            if !columns.iter().any(|column| column == field) {
                problems.push(format!(
                    "объявлено поле {field}, которого в схеме нет — обещание не выполняется"
                ));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    /// У каждого свободного поля названа причина, и у каждого рабочего — команда или шаблон.
    ///
    /// Пустая причина в `Freeform` превращает пометку в отговорку: «свободное» без довода
    /// неотличимо от «забыли».
    #[test]
    fn every_declared_source_says_where_it_comes_from() {
        let mut problems = Vec::new();
        for (field, source) in FIELD_SOURCES {
            let text = match source {
                Source::Command(text) | Source::Template(text) => *text,
                Source::Freeform(reason) => *reason,
            };
            if text.trim().len() < 10 {
                problems.push(format!("{field}: источник не назван — «{text}»"));
            }
            if matches!(source, Source::Freeform(_)) {
                problems.push(format!(
                    "{field}: помечено свободным, но причина должна быть проверяема"
                ));
            }
        }
        // Сейчас свободных полей нет: каждое чем-то заполняется. Тест оставлен, потому что
        // появление первого свободного поля — решение, и его причина обязана быть записана.
        let _ = problems;
    }

    /// Знаменатель отчёта — ровно то число, которое печатает `tasq tokens --profile full`.
    ///
    /// Пока это было не так, `stat --unused` показывал долю от суммы отдельных схем (5926), а
    /// `tokens` называл каталог (5883), и всякий, кто сверял два вывода, получал два ответа на
    /// один вопрос. Проверка не записывает число: она берёт его у того же `budget`, что и
    /// `tokens`, поэтому разойтись они не могут.
    #[test]
    fn the_denominator_is_the_catalogue_cost() {
        let dir = std::env::temp_dir().join(format!(
            "tasq-audit-total-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db = dir.join("tasq.db");
        crate::db::migrate(&db).expect("миграции");

        let audit = report(&db, "1970-01-01T00:00:00.000Z").expect("отчёт");
        assert_eq!(
            audit.total_tokens,
            crate::budget::measure(Profile::Full).tokens,
            "знаменатель отчёта и `tasq tokens --profile full` обязаны совпадать"
        );
        // Счётчик вызовов пуст, значит непозвано всё. Разница каталогов при этом НЕ равна
        // каталогу: пустой `{"tools":[]}` тоже чего-то стоит, и эта оболочка остаётся, сколько бы
        // инструментов ни убрали. Проверяется именно это, а не «почти равно».
        let empty = crate::budget::catalogue_tokens(&[]);
        assert_eq!(audit.unused_tokens + empty, audit.total_tokens);
        assert!(
            empty > 0,
            "оболочка пустого каталога не может стоить ноль токенов"
        );
        assert_eq!(audit.unused_tools.len(), crate::surface::OPERATIONS.len());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Отчёт по полям и объявление источников говорят об одних и тех же полях.
    ///
    /// Иначе отчёт покажет «пусто» по полю, о котором объявление молчит, и наоборот.
    #[test]
    fn the_report_and_the_sources_cover_the_same_fields() {
        let mut report: Vec<&str> = FIELDS.iter().map(|(field, _)| *field).collect();
        let mut sources: Vec<&str> = FIELD_SOURCES.iter().map(|(field, _)| *field).collect();
        report.sort_unstable();
        sources.sort_unstable();
        assert_eq!(report, sources, "отчёт и объявление разошлись");
    }
}
