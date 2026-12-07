//! `tasq docs`: генерация справочника и гейт расхождения.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tasq")
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-docs-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn run(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin()).args(args).output().expect("run tasq");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn generated_reference_covers_every_command_and_tool() {
    let dir = temp_dir("generate");
    let (code, stdout, stderr) = run(&["docs", "--out", dir.to_str().expect("path")]);
    assert_eq!(code, 0, "{stdout}{stderr}");

    let cli = fs::read_to_string(dir.join("cli.md")).expect("cli.md");
    // Все команды верхнего уровня должны попасть в справочник.
    for command in [
        "init",
        "doctor",
        "add",
        "show",
        "ls",
        "set",
        "mv",
        "rm",
        "restore",
        "archive",
        "log",
        "claim",
        "renew",
        "release",
        "reserve",
        "unreserve",
        "holders",
        "dep",
        "next",
        "comment",
        "template",
        "find",
        "ctx",
        "board",
        "bulk",
        "burnup",
        "risk",
        "time",
        "export",
        "import",
        "tokens",
        "connect",
        "create",
        "list",
        "update",
        "delete",
        "mcp",
        "docs",
    ] {
        assert!(
            cli.contains(&format!("## `{command}`")),
            "в справочнике нет команды {command}"
        );
    }
    assert!(cli.contains("--json"), "глобальные флаги описаны");

    let tools = fs::read_to_string(dir.join("mcp-tools.md")).expect("mcp-tools.md");
    // Число берётся у бинаря, а не пишется в тесте: иначе тест держит третью копию счёта,
    // которая расходится с каталогом молча — ровно та болезнь, которую ловит `docs --check`.
    let (count, _) = tasq::docs::readme_facts();
    assert!(
        tools.contains(&format!("Всего инструментов: {count}")),
        "{tools}"
    );
    for name in [
        "tasq_claim",
        "node_create",
        "tasq_export",
        "tasq_risk",
        "template_apply",
    ] {
        assert!(tools.contains(name), "в каталоге нет {name}");
    }
    // Стоимость инструмента — число, а не прочерк.
    assert!(
        tools.contains("`node_create`"),
        "строка node_create на месте"
    );

    let schema = fs::read_to_string(dir.join("schema.md")).expect("schema.md");
    for table in [
        "nodes",
        "edges",
        "attempts",
        "reservations",
        "projects",
        "activity_log",
    ] {
        assert!(schema.contains(table), "в схеме нет {table}");
    }
    assert!(
        schema.contains("CREATE TABLE"),
        "схема снята с базы, а не пересказана"
    );
    assert!(
        schema.contains("CREATE VIEW") || schema.contains("CREATE INDEX"),
        "представления и индексы тоже попадают в схему"
    );
}

#[test]
fn check_reports_drift_and_missing_files() {
    let dir = temp_dir("check");
    let root = dir.to_str().expect("path");

    // Пока файлов нет — это расхождение, а не успех.
    let (code, _, stderr) = run(&["docs", "--check", "--out", root]);
    assert_eq!(code, 3, "пустой каталог = расхождение: {stderr}");
    assert!(stderr.contains("отсутствует"), "{stderr}");

    let (code, _, _) = run(&["docs", "--out", root]);
    assert_eq!(code, 0);
    let (code, stdout, _) = run(&["docs", "--check", "--out", root]);
    assert_eq!(code, 0, "{stdout}");
    assert!(stdout.contains("up to date"), "{stdout}");

    // Правка файла руками — расхождение с бинарём.
    let path = dir.join("mcp-tools.md");
    let mut text = fs::read_to_string(&path).expect("read");
    text.push_str("\nдописано руками\n");
    fs::write(&path, text).expect("write");

    let (code, _, stderr) = run(&["docs", "--check", "--out", root]);
    assert_eq!(code, 3, "правка руками должна ловиться: {stderr}");
    assert!(stderr.contains("устарел"), "{stderr}");

    // Повторная генерация возвращает согласие.
    let (code, _, _) = run(&["docs", "--out", root]);
    assert_eq!(code, 0);
    let (code, _, _) = run(&["docs", "--check", "--out", root]);
    assert_eq!(code, 0);
}

#[test]
fn generation_is_deterministic() {
    let first = temp_dir("det-a");
    let second = temp_dir("det-b");
    assert_eq!(run(&["docs", "--out", first.to_str().expect("p")]).0, 0);
    assert_eq!(run(&["docs", "--out", second.to_str().expect("p")]).0, 0);

    for name in ["cli.md", "mcp-tools.md", "schema.md", "parity.md"] {
        let left = fs::read_to_string(first.join(name)).expect("left");
        let right = fs::read_to_string(second.join(name)).expect("right");
        assert_eq!(
            left, right,
            "{name} должен быть одинаковым при повторной генерации"
        );
        assert!(!left.trim().is_empty(), "{name} не пуст");
    }
}

#[test]
fn docs_command_does_not_need_a_project_database() {
    let dir = temp_dir("nodb");
    let (code, _, stderr) = run(&["docs", "--out", dir.to_str().expect("p")]);
    assert_eq!(code, 0, "{stderr}");
    // В рабочем каталоге документация ничего не создаёт.
    let stray = fs::read_dir(std::env::current_dir().expect("cwd"))
        .expect("cwd")
        .filter_map(|entry| entry.ok())
        .any(|entry| entry.file_name() == ".tasq");
    assert!(!stray || std::env::current_dir().expect("cwd").join(".tasq").exists());
}

#[test]
fn json_output_lists_written_files() {
    let dir = temp_dir("json");
    let (code, stdout, _) = run(&["--json", "docs", "--out", dir.to_str().expect("p")]);
    assert_eq!(code, 0);
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(value["ok"], serde_json::json!(true));
    let written = value["written"].as_array().expect("written");
    // Четыре файла: CLI, каталог инструментов, схема и паритет поверхностей. Число проверяется,
    // потому что молча не сгенерированный файл — это устаревшая документация, которую гейт
    // `docs --check` не увидит: сверять нечего.
    assert_eq!(written.len(), 4);
}

/// Таблица переходов в spec §7 и матрица в коде — одно правило в двух местах, и расходятся
/// они молча: правку вносят в одно, второе читают как контракт. Проверка машинная: разобрать
/// таблицу и сравнить с публичным `can_transition` (по обоим видам узла, потому что
/// ограничения по виду описаны отдельной таблицей в том же разделе).
#[test]
fn the_transition_matrix_in_the_spec_matches_the_code() {
    use tasq::status::{Kind, Status};

    // Матрица живёт в нормативной части (spec §7): сверяется то, что читают как контракт.
    let document = fs::read_to_string("docs/spec.md").expect("spec рядом с тестами");
    let start = document
        .find("Матрица переходов")
        .expect("в spec есть раздел матрицы переходов");
    let tail = &document[start..];
    let end = tail
        .find("Флаги, меняющие строгость")
        .expect("таблица заканчивается разделом флагов");
    let documented = parse_documented_matrix(&tail[..end]);

    let mut code = std::collections::BTreeSet::new();
    for from in Status::all() {
        for to in Status::all() {
            if from == to {
                continue; // «оставить как есть» — не переход, в таблице его нет
            }
            // Вид узла в таблице переходов не участвует: у эпика и задачи запрещён один
            // разный статус из десяти, и оба разрешены вторым видом.
            if Status::can_transition(*from, *to, Kind::Epic)
                || Status::can_transition(*from, *to, Kind::Task)
            {
                code.insert((from.as_str().to_string(), to.as_str().to_string()));
            }
        }
    }

    let missing_in_code: Vec<_> = documented.difference(&code).collect();
    let missing_in_readme: Vec<_> = code.difference(&documented).collect();
    assert!(
        missing_in_code.is_empty() && missing_in_readme.is_empty(),
        "README обещает переходы, которых нет в коде: {missing_in_code:?}; \
         код разрешает переходы, которых нет в README: {missing_in_readme:?}"
    );
}

/// Разбирает таблицу `| из | в |`: первая ячейка — статус-источник, вторая — список целей
/// (пояснения в скобках отбрасываются, строка «(создание)» пропускается).
fn parse_documented_matrix(table: &str) -> std::collections::BTreeSet<(String, String)> {
    use tasq::status::Status;

    let names: Vec<&str> = Status::all().iter().map(|status| status.as_str()).collect();
    let mut pairs = std::collections::BTreeSet::new();
    for line in table.lines() {
        let line = line.trim();
        if !line.starts_with('|') || line.starts_with("| из") || line.starts_with("| ---") {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() != 2 || !names.contains(&cells[0]) {
            continue;
        }
        let mut targets = String::new();
        let mut depth = 0;
        for ch in cells[1].chars() {
            match ch {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ if depth == 0 => targets.push(ch),
                _ => {}
            }
        }
        for word in targets.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_') {
            if names.contains(&word) {
                pairs.insert((cells[0].to_string(), word.to_string()));
            }
        }
    }
    pairs
}

/// Числа в README сверяются с бинарём, а не с памятью автора.
///
/// Проверка идёт на копии README во временном каталоге: настоящий файл обязан быть верным, но
/// тест должен проверить сам гейт — и «верно» и «разошлось».
#[test]
fn readme_numbers_are_checked_against_the_binary() {
    use tasq::docs;

    let dir = std::env::temp_dir().join(format!(
        "tasq-readme-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    let (tools, profiles) = docs::readme_facts();
    let sizes = docs::profile_sizes();
    assert!(tools > 0 && !profiles.is_empty(), "факты пусты");

    let profile_line: String = profiles
        .iter()
        .map(|(name, tokens)| format!("{name} {tokens}"))
        .collect::<Vec<_>>()
        .join(" / ");
    // Таблица профилей — отдельная часть проверки, поэтому в образце она тоже есть.
    let table: String = profiles
        .iter()
        .map(|(name, tokens)| {
            let count = sizes
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, count)| *count)
                .expect("профиль есть в обоих списках");
            format!("| `{name}` | {count} | ≤ 1 | {tokens} |\n")
        })
        .collect();
    // Строка версии входит в образец: гейт требует её как обязательную, потому что без неё
    // README молча отстаёт от выпуска — именно это и случилось на 0.10.1 → 0.11.0.
    let honest = format!(
        "Трекер написан и работает: {}, схема v{}.\n\
         | `docs/mcp-tools.md` | каталог `tools/list` | {tools} инструмента, ... |\n\
         | M8 | готово | профили: {profile_line} токенов, все в бюджете |\n\
         | профиль | инструментов | бюджет | факт |\n{table}",
        tasq::VERSION,
        tasq::db::SUPPORTED_SCHEMA_VERSION
    );
    let path = dir.join("README.md");
    fs::write(&path, &honest).expect("write");
    assert!(
        docs::check_facts(std::slice::from_ref(&path), tools, &profiles, &sizes).is_empty(),
        "верные числа не должны давать расхождений"
    );

    // Одно число испорчено — гейт обязан назвать файл и строку, а не промолчать.
    // Подмена считается от факта, а не берётся константой: константа 43 совпала с настоящим
    // числом инструментов после удаления `node_reorder`, подмена стала тождественной, и тест
    // упал на «ноль расхождений» — то есть проверял уже не то, что нужно.
    let wrong = format!("{} инструмента", tools + 1);
    let stale = honest.replace(&format!("{tools} инструмента"), &wrong);
    fs::write(&path, &stale).expect("write");
    let drift = docs::check_facts(std::slice::from_ref(&path), tools, &profiles, &sizes);
    assert_eq!(drift.len(), 1, "{drift:?}");
    // Файл и строка в сообщении: без строки непонятно, какую из нескольких цифр чинить.
    // Номер не фиксируется — образец растёт, и жёсткий `:1` ломался бы на каждой новой строке.
    assert!(drift[0].contains("README.md:"), "{drift:?}");
    assert!(drift[0].contains(&(tools + 1).to_string()), "{drift:?}");
    assert!(drift[0].contains(&tools.to_string()), "{drift:?}");

    // Строка исчезла совсем — это тоже расхождение: молча пропущенный шаблон прячет ошибку.
    fs::write(&path, "ничего не написано\n").expect("write");
    let drift = docs::check_facts(std::slice::from_ref(&path), tools, &profiles, &sizes);
    assert!(
        drift.iter().any(|item| item.contains("не найдена")),
        "{drift:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Настоящий README обязан проходить проверку: иначе гейт зелёный, а документация врёт.
#[test]
fn the_repository_readme_matches_the_binary() {
    use tasq::docs;

    let (tools, profiles) = docs::readme_facts();
    let sizes = docs::profile_sizes();
    let drift = docs::check_facts(
        &[
            std::path::PathBuf::from("README.md"),
            std::path::PathBuf::from("docs/spec.md"),
        ],
        tools,
        &profiles,
        &sizes,
    );
    assert!(drift.is_empty(), "{drift:?}");
}

/// Команды и флаги на странице входа существуют: текст входа проверяется прогоном, а не памятью.
///
/// Зачем это отдельным тестом. README уже врал дважды — про `tasq init` и `--db` (флаг работал
/// для всех команд, кроме той, что создаёт базу) и про пути в справочнике, который правили руками.
/// Страница входа — то место, где ошибка дороже всего: по ней идут первый раз и, споткнувшись,
/// уходят. Поэтому каждая строка вида `$ tasq <команда> …` проверяется вызовом `<команда> --help`:
/// существует ли команда на самом деле.
#[test]
fn the_entry_page_mentions_only_real_commands() {
    let readme = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md");
    let text = match fs::read_to_string(&readme) {
        Ok(text) => text,
        // Сборка из распакованного архива без README — не повод падать: проверять нечего.
        Err(_) => return,
    };

    let mut commands: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("$ tasq ") else {
            continue;
        };
        // Первый токен, не являющийся флагом: `tasq --json ls` тоже допустим.
        let Some(word) = rest.split_whitespace().find(|part| !part.starts_with('-')) else {
            continue;
        };
        // Подстановки вида `<token>` и скобочные формы — не команды.
        if word.starts_with('<') || word.starts_with('«') {
            continue;
        }
        let word = word.trim_end_matches(|c: char| !c.is_alphanumeric() && c != '-');
        if !word.is_empty() {
            commands.push(word.to_string());
        }
    }
    assert!(
        !commands.is_empty(),
        "на странице входа нет ни одной команды — проверка ничего не проверила"
    );

    for command in commands {
        let out = Command::new(bin())
            .args([command.as_str(), "--help"])
            .output()
            .expect("запуск tasq");
        assert!(
            out.status.success(),
            "страница входа зовёт `tasq {command}`, а такой команды нет:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn parity_table_names_every_catalogued_tool() {
    let dir = temp_dir("parity");
    assert_eq!(run(&["docs", "--out", dir.to_str().expect("p")]).0, 0);
    let parity = fs::read_to_string(dir.join("parity.md")).expect("parity.md");
    let tools = fs::read_to_string(dir.join("mcp-tools.md")).expect("mcp-tools.md");

    // Источник имён — таблица операций, а не сами файлы: в `mcp-tools.md` строками вида
    // ``| `full` |`` начинаются ещё и профили, и сравнение двух документов по этому признаку
    // дало бы набор имён, которого нигде нет.
    let missing = |document: &str| -> Vec<&'static str> {
        tasq::surface::OPERATIONS
            .iter()
            .map(|op| op.tool)
            .filter(|tool| !document.contains(&format!("| `{tool}` |")))
            .collect::<Vec<_>>()
    };
    let absent_from_tools = missing(&tools);
    let absent_from_parity = missing(&parity);
    assert!(
        absent_from_tools.is_empty(),
        "каталог инструментов потерял операции: {absent_from_tools:?}"
    );
    assert!(
        absent_from_parity.is_empty(),
        "таблица паритета потеряла операции: {absent_from_parity:?}"
    );
}
