//! Проверка разметки перед записью: свои правила поверх своего же разбора.
//!
//! Почему не `markdownlint-cli`. Он требует Node, которого в образе сборки нет, а главное — у него
//! свой парсер. Два парсера расходятся: чужой линтер ругается на текст, который карточка рисует
//! правильно, и человек учится игнорировать замечания. Здесь правила читают те же строки, что и
//! `tui::markdown`, и проверяют ровно то, что на экране сломается.
//!
//! Замечание — не запрет. Текст задачи — содержимое, а не конфигурация: ронять сохранение значило
//! бы вынуждать обходить инструмент, а обойдённый линтер не учит ничему. Экран показывает число
//! замечаний и первый из них с номером строки; решает человек.
//!
//! Одно правило своё, которого нет ни у одного внешнего линтера: ссылка на адрес вида `RRL-3.1.5` с
//! ключом проекта этой базы, которого в базе нет. Опечатка в адресе делает ссылку бесполезной
//! молча — её видно только тем, что адрес никуда не ведёт.

use serde::Serialize;

/// Одно замечание.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// Номер строки с единицы: так человек видит его в редакторе.
    pub line: usize,
    /// Имя правила — им же фильтруют и его же пишут в отчёте.
    pub rule: &'static str,
    pub message: String,
}

/// Проверка текста. `exists` отвечает, есть ли узел с таким адресом в базе; `None` — проверку
/// ссылок не делать (например, текст ещё не привязан к проекту).
///
/// Пустой список — текст чист. Проверка идёт построчно и без regex: правила простые, а лишняя
/// зависимость в ядре стоит дороже, чем сорок строк разбора.
pub fn lint(text: &str, keys: &[&str], exists: Option<&dyn Fn(&str) -> bool>) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut fence: Option<(usize, bool)> = None;
    let mut previous_heading: Option<usize> = None;
    let mut table: Option<(usize, usize)> = None;
    let mut lines = text.lines().enumerate().peekable();

    while let Some((index, line)) = lines.next() {
        let number = index + 1;
        let trimmed = line.trim_start();

        // Блок кода: внутри него разметки нет, и правила молчат — иначе схема из пайпов давала бы
        // замечание на каждой строке.
        if trimmed.starts_with("```") {
            match fence {
                Some((opened, _)) => {
                    let _ = opened;
                    fence = None;
                }
                None => fence = Some((number, true)),
            }
            table = None;
            continue;
        }
        if let Some((opened, _)) = fence {
            // Незакрытый блок кода: проверяется на последней строке, чтобы сообщить про открытие,
            // а не про конец файла.
            if lines.peek().is_none() {
                findings.push(Finding {
                    line: opened,
                    rule: "unclosed-fence",
                    message: "блок кода открыт и не закрыт".to_string(),
                });
            }
            continue;
        }

        if let Some(level) = heading_level(trimmed) {
            if let Some(previous) = previous_heading
                && level > previous + 1
            {
                findings.push(Finding {
                    line: number,
                    rule: "heading-jump",
                    message: format!("заголовок {level} идёт сразу после {previous}"),
                });
            }
            previous_heading = Some(level);
            table = None;
        }

        // Таблица: шапка, разделитель, строки. Проверяется только число столбцов — ширина
        // столбцов важна при рисовании, а здесь текст ещё не сверстан.
        if let Some(columns) = table_columns(trimmed) {
            match table {
                None => table = Some((columns, number)),
                Some((header, _)) => {
                    if columns != header {
                        findings.push(Finding {
                            line: number,
                            rule: "table-columns",
                            message: format!(
                                "в шапке {header} столбц(ов), в этой строке {columns}"
                            ),
                        });
                    }
                }
            }
        } else if !trimmed.starts_with('|') {
            table = None;
        }

        // Непарная обратная кавычка: разметка внутри строки не закроется, и `код` останется
        // палками. Считается только вне блоков кода — внутри них кавычки ни при чём.
        let ticks = trimmed.matches('`').count();
        if ticks % 2 != 0 {
            findings.push(Finding {
                line: number,
                rule: "odd-backticks",
                message: "непарная обратная кавычка: выделение не закроется".to_string(),
            });
        }

        if line.trim_end() != line {
            findings.push(Finding {
                line: number,
                rule: "trailing-space",
                message: "пробел в конце строки".to_string(),
            });
        }

        if let Some(exists) = exists {
            for reference in addresses(line) {
                // Своим считается только адрес проекта ЭТОЙ базы: `UTF-16`, `SHA-1` и `AES-256`
                // устроены так же, но узлами не являются ни в каком проекте.
                if !keys
                    .iter()
                    .any(|key| reference.starts_with(&format!("{key}-")))
                {
                    continue;
                }
                if !exists(&reference) {
                    findings.push(Finding {
                        line: number,
                        rule: "dangling-reference",
                        message: format!("адреса {reference} нет в базе"),
                    });
                }
            }
        }
    }

    findings
}

/// Уровень заголовка: `#` от одного до шести и пробел после них.
fn heading_level(trimmed: &str) -> Option<usize> {
    let marks = trimmed.chars().take_while(|ch| *ch == '#').count();
    if !(1..=6).contains(&marks) || !trimmed[marks..].starts_with(' ') {
        return None;
    }
    Some(marks)
}

/// Число столбцов в строке таблицы; `None` — это не строка таблицы.
///
/// Считаются `|` на концах: `| a | b |` — два столбца. Строка без крайних палок таблицей не
/// считается — так её и рисует `markdown.rs`.
fn table_columns(trimmed: &str) -> Option<usize> {
    if !trimmed.starts_with('|') {
        return None;
    }
    let cells = trimmed.matches('|').count();
    Some(cells.saturating_sub(1))
}

/// Адреса узлов в строке: `КЛЮЧ-1`, `КЛЮЧ-1.2.3`.
///
/// Ищутся без regex: слово из заглавных латинских букв и цифр, дефис, затем цифры с точками. Ключ
/// проекта неизвестен линтеру заранее — его подтверждает `exists`, поэтому «ПТФ-4» в тексте
/// останется без замечания, если такого проекта нет в базе.
fn addresses(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes: Vec<char> = line.chars().collect();
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_uppercase() {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len()
            && (bytes[index].is_ascii_uppercase() || bytes[index].is_ascii_digit())
        {
            index += 1;
        }
        // Ключ должен быть буквенным: «2024-1» — это дата или номер, а не адрес.
        let key: String = bytes[start..index].iter().collect();
        if !key.chars().any(|ch| ch.is_ascii_uppercase()) || bytes.get(index) != Some(&'-') {
            continue;
        }
        let after_dash = index + 1;
        let mut end = after_dash;
        while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == '.') {
            end += 1;
        }
        let path: String = bytes[after_dash..end].iter().collect();
        // `ZSTD-1.1..1.6` — это диапазон, а не адрес: две точки подряд значат «с первого по
        // шестой», и узла с таким путём не бывает ни в каком проекте.
        let range = path.contains("..");
        if !range
            && path.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
            && path.starts_with(|ch: char| ch.is_ascii_digit())
        {
            out.push(format!("{key}-{}", path.trim_end_matches('.')));
        }
        index = end.max(index + 1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ключи проектов для проверок: адреса остальных ключей линтер не трогает.
    const KEYS: &[&str] = &["RRL"];

    fn rules(text: &str) -> Vec<&'static str> {
        lint(text, KEYS, None).into_iter().map(|f| f.rule).collect()
    }

    #[test]
    fn clean_text_has_no_findings() {
        let text = "# Итог\n\nОбычный абзац с `кодом` и [ссылкой](https://example.org).\n\n| a | b |\n|---|---|\n| 1 | 2 |\n";
        assert_eq!(rules(text), Vec::<&str>::new());
    }

    /// Схема из пайпов в блоке кода — не таблица, и замечаний давать не должна. Иначе линтер
    /// ругался бы на половину описаний в базе.
    #[test]
    fn a_pipe_diagram_inside_a_fence_is_not_a_table() {
        let text = "```\n| вход | выход |\n| a |\n| b | c | d |\n````\n";
        // Последняя строка-закрытие написана четырьмя кавычками намеренно: она закрывает блок.
        assert!(
            !rules(text).contains(&"table-columns"),
            "{:?}",
            lint(text, KEYS, None)
        );
    }

    #[test]
    fn an_unclosed_fence_is_named_at_its_opening_line() {
        let findings = lint("текст\n```\nкод без конца\n", KEYS, None);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].rule, "unclosed-fence");
        assert_eq!(
            findings[0].line, 2,
            "замечание должно указывать на открытие"
        );
    }

    #[test]
    fn a_table_row_with_another_column_count_is_named() {
        let findings = lint("| a | b |\n|---|---|\n| 1 | 2 | 3 |\n", KEYS, None);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].rule, "table-columns");
        assert_eq!(findings[0].line, 3);
        assert!(findings[0].message.contains("2"), "{}", findings[0].message);
    }

    #[test]
    fn a_heading_that_skips_a_level_is_named() {
        // Код возврата и `нет в базе` — не правила, а факты: лишних замечаний быть не должно.
        let findings = lint("# один\n\n### три\n", KEYS, None);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].rule, "heading-jump");
        assert_eq!(findings[0].line, 3);
    }

    #[test]
    fn a_lone_backtick_is_named() {
        let findings = lint("тут `код без пары\n", KEYS, None);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].rule, "odd-backticks");
    }

    #[test]
    fn trailing_space_is_named() {
        let findings = lint("строка с хвостом \nчистая\n", KEYS, None);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].rule, "trailing-space");
        assert_eq!(findings[0].line, 1);
    }

    /// Своё правило: адрес с ключом этой базы, которого в базе нет.
    #[test]
    fn a_reference_to_a_missing_node_is_named() {
        let exists = |dot: &str| dot == "RRL-1.2";
        let findings = lint("см. RRL-1.2 и RRL-1.3 и RRL-9.9.9", KEYS, Some(&exists));
        assert_eq!(findings.len(), 2, "{findings:?}");
        assert!(findings[0].message.contains("RRL-1.3"));
        assert!(findings[1].message.contains("RRL-9.9.9"));
    }

    /// Имя стандарта — не адрес: `UTF-16`, `SHA-1` и `AES-256` устроены как адрес, но узлами не
    /// являются. Правило, которое этого не знает, ругается на половину базы.
    #[test]
    fn names_of_standards_are_not_addresses() {
        let exists = |_dot: &str| false;
        let findings = lint("сравни UTF-16 и SHA-1 с AES-256", KEYS, Some(&exists));
        assert!(findings.is_empty(), "{findings:?}");

        // Адрес своего проекта при том же условии — замечание.
        let findings = lint("см. RRL-1.1", KEYS, Some(&exists));
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].rule, "dangling-reference");
    }

    /// Отрицательный прогон разбора адресов: чужие проекты, даты и версии адресами не считаются.
    #[test]
    fn addresses_are_recognised_narrowly() {
        assert_eq!(addresses("см. RRL-1.2."), vec!["RRL-1.2".to_string()]);
        assert_eq!(addresses("версия 2024-1 и 3-5"), Vec::<String>::new());
        // Диапазон — не адрес: «ZSTD-1.1..1.6» значит «с 1.1 по 1.6».
        assert_eq!(addresses("правила ZSTD-1.1..1.6"), Vec::<String>::new());
        assert_eq!(addresses("ПТФ-4 по-русски"), Vec::<String>::new());
        // Верхний узел без точки — тоже адрес: «RRL-4» это эпик, и ссылка на него законна.
        assert_eq!(
            addresses("(RRL-12.3) и [RRL-4]"),
            vec!["RRL-12.3".to_string(), "RRL-4".to_string()]
        );
    }

    /// Замечания идут по порядку строк: экран показывает первое, и оно должно быть самым ранним.
    #[test]
    fn findings_keep_the_order_of_the_text() {
        let findings = lint("| a | b |\n|---|---|\n| 1 |\n\nтут `палка\n", KEYS, None);
        let lines: Vec<usize> = findings.iter().map(|f| f.line).collect();
        assert_eq!(lines, vec![3, 5], "{findings:?}");
    }
}
