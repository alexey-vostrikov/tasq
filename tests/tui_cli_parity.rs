//! Равенство результата: экран делает действие — CLI делает то же на такой же базе.
//!
//! Три сторожа паритета (`surface_checks`) отвечают, что клавиша есть, названа и идёт в
//! библиотеку. Совпадения результата они не обещают: экран и `ls` могут позвать `node::list` с
//! разными полями, и оба будут «работать». Здесь это проверяется на ОДНОЙ фикстуре: две базы
//! наполняются одинаково, на первой действует экран, на второй — одноимённая команда CLI, и
//! сравниваются снимки, а не тексты.
//!
//! Почему две базы, а не одна с откатом: откат пришлось бы писать руками и он проверял бы сам
//! себя. Две базы из одной функции-наполнителя — это ровно то условие, которое нужно: различие
//! может прийти только от проверяемого действия.
//!
//! Снимок — намеренно НЕ текстовый вывод: `--json` у CLI и `Node` у экрана описывают одни и те же
//! поля, но перечисляют их в разном порядке, и сравнение строк ловило бы форматирование. Сверяются
//! адрес, название, хранимый статус и признак архива.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tasq::tui::app::App;
use tasq::tui::model::{Intent, Mode};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tasq")
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-parity-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run tasq");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// Одна и та же фикстура для обеих половин: проект PAR, три узла с разными статусами,
/// исполнителями и метками.
///
/// Наполнение детерминировано по значимым полям (адрес, название, статус, исполнитель, метка);
/// время создания у двух баз разное, и это правильно — снимок его не сверяет.
fn seed(dir: &Path) {
    let outcome = tasq::db::init(dir, "PAR", "паритет").expect("init");
    let mut conn = tasq::db::open(Path::new(&outcome.db_path)).expect("open");
    let project = tasq::project::first_project(&conn).expect("project");
    for title in ["первый узел", "второй узел", "третий узел"] {
        tasq::node::create(
            &mut conn,
            &project,
            tasq::node::NewNode {
                parent: None,
                title,
                kind: None,
                description: None,
                priority: None,
                due_date: None,
                estimated_hours: None,
                weight: None,
                source_ref: None,
                branch: None,
                worktree: None,
                tags: None,
            },
        )
        .expect("узел");
    }
    conn.execute(
        "UPDATE nodes SET assigned_to = 'agent-a', metadata = '{\"tags\":[\"api\"]}' WHERE path = '1'",
        [],
    )
    .expect("первый");
    conn.execute(
        "UPDATE nodes SET assigned_to = 'agent-b', metadata = '{\"tags\":[\"dns\"]}' WHERE path = '2'",
        [],
    )
    .expect("второй");
    conn.execute("UPDATE nodes SET status = 'done' WHERE path = '3'", [])
        .expect("третий");
}

/// Перенос с экрана даёт тот же результат, что `tasq mv`, — включая адрес узла и потомка.
///
/// Это то действие, которое человеку страшнее всего делать вслепую: меняется dot-ID, а на него
/// ссылаются комментарии и чужие системы. Поэтому сравнивается не только «узел переехал», но и
/// КАЖДЫЙ адрес после переноса.
#[test]
fn moving_from_the_card_matches_the_cli() {
    let screen_dir = temp_dir("move-screen");
    let cli_dir = temp_dir("move-cli");
    seed(&screen_dir);
    seed(&cli_dir);

    // Потомок у первого узла: перенос обязан увезти его вместе с родителем и переписать адрес.
    for dir in [&screen_dir, &cli_dir] {
        let (code, _out, err) = run(dir, &["add", "потомок", "--parent", "PAR-1"]);
        assert_eq!(code, 0, "подготовка: {err}");
    }

    let (mut conn, project, mut app) = open_app(&screen_dir);
    assert!(app.select_by_id("PAR-1"), "курсор не встал");
    app.state.mode = Mode::Node;
    // Карточка обязана быть перечитана: `p` берёт переносимый узел из `shown`, а он ставится
    // при перечитывании карточки, а не при движении курсора.
    app.reload_card(&conn, &project).expect("карточка");
    app.perform(&mut conn, &project, Intent::MoveNode);
    assert_eq!(app.state.mode, Mode::Search, "поиск не открылся");
    assert_eq!(
        app.state.search_purpose,
        tasq::tui::model::SearchPurpose::Move
    );
    for c in "третий".chars() {
        app.state.apply(Intent::Type(c));
        app.perform(&mut conn, &project, Intent::SearchRun);
    }
    assert!(!app.state.results.is_empty(), "поиск ничего не нашёл");
    app.perform(&mut conn, &project, Intent::SearchOpen);
    assert_eq!(
        app.state.mode,
        Mode::Confirm,
        "перенос пошёл без предпросмотра: {:?}",
        app.message
    );
    let preview = app.move_preview.clone().unwrap_or_default();
    assert!(
        preview.contains("PAR-1") && preview.contains("PAR-3"),
        "предпросмотр не назвал оба адреса: {preview:?}"
    );
    assert!(
        preview.contains("под ним"),
        "предпросмотр не сказал про потомка: {preview:?}"
    );

    app.perform(&mut conn, &project, Intent::ApplyMove);

    let (code, _out, err) = run(&cli_dir, &["mv", "PAR-1", "--parent", "PAR-3"]);
    assert_eq!(code, 0, "CLI отказал: {err}");

    let from_screen = snapshot(&screen_dir);
    let from_cli = snapshot(&cli_dir);
    assert_eq!(from_screen, from_cli, "перенос с экрана разошёлся с `mv`");
    assert!(
        from_screen
            .iter()
            .any(|(dot, ..)| dot.starts_with("PAR-3.")),
        "узел не переехал под нового родителя: {from_screen:?}"
    );
    // Потомок переехал ВМЕСТЕ с родителем: два узла с адресом под PAR-3.
    assert_eq!(
        from_screen
            .iter()
            .filter(|(dot, ..)| dot.starts_with("PAR-3."))
            .count(),
        2,
        "потомок потерялся при переносе: {from_screen:?}"
    );
}

/// Перенос внутрь собственного потомка отказывает — тем же кодом, что и CLI, и до вопроса.
///
/// Экран обязан отказать ДО подтверждения: «y» на запрещённом переносе — это тупик, из которого
/// человек выходит Esc и не понимает, что произошло.
#[test]
fn moving_a_node_into_its_own_descendant_refuses() {
    let dir = temp_dir("move-cycle");
    seed(&dir);
    let (code, _out, err) = run(&dir, &["add", "потомок", "--parent", "PAR-1"]);
    assert_eq!(code, 0, "подготовка: {err}");

    let (mut conn, project, mut app) = open_app(&dir);

    assert!(app.select_by_id("PAR-1"), "курсор не встал");
    app.state.mode = Mode::Node;
    app.reload_card(&conn, &project).expect("карточка");
    app.perform(&mut conn, &project, Intent::MoveNode);
    // Ищем по НАЗВАНИЮ: поиск идёт по тексту, а не по адресу, и адрес потомка в него не попадает.
    for c in "потомок".chars() {
        app.state.apply(Intent::Type(c));
        app.perform(&mut conn, &project, Intent::SearchRun);
    }
    assert!(!app.state.results.is_empty(), "поиск не нашёл потомка");
    app.perform(&mut conn, &project, Intent::SearchOpen);

    assert_eq!(
        app.state.mode,
        Mode::Node,
        "экран открыл подтверждение запрещённого переноса"
    );
    let message = app.message.clone().unwrap_or_default();
    assert!(
        message.contains("MOVE_INTO_SELF") || message.contains("сам"),
        "отказ не назван: {message:?}"
    );
    // Дерево не поехало: адрес узла прежний.
    let after = tasq::node::resolve(&conn, &project, "PAR-1").expect("узел");
    assert_eq!(after.dot_id, "PAR-1", "отказ всё-таки перенёс узел");
}

/// Снимок базы: адрес, название, хранимый статус, признак архива.
///
/// Порядок сортируется: доска переставляет строки по статусу и названию, а сравнение наборов не
/// должно зависеть от порядка показа.
fn snapshot(dir: &Path) -> Vec<(String, String, String, bool)> {
    let db = dir.join(".tasq").join("tasq.db");
    let conn = tasq::db::open(&db).expect("open");
    let project = tasq::project::first_project(&conn).expect("project");
    let nodes = tasq::node::list(
        &conn,
        &project,
        &tasq::node::Filter {
            include_archived: true,
            include_deleted: true,
            ..tasq::node::Filter::default()
        },
    )
    .expect("list");
    let mut out: Vec<(String, String, String, bool)> = nodes
        .into_iter()
        .map(|node| {
            (
                node.dot_id,
                node.title,
                node.status,
                node.archived_at.is_some(),
            )
        })
        .collect();
    out.sort();
    out
}

fn open_app(dir: &Path) -> (rusqlite::Connection, tasq::project::Project, App) {
    let db = dir.join(".tasq").join("tasq.db");
    let conn = tasq::db::open(&db).expect("open");
    let project = tasq::project::first_project(&conn).expect("project");
    let board = tasq::overview::board(&conn, &project).expect("board");
    let app = App::with_session(board, "sess-parity");
    (conn, project, app)
}

/// Вставка с экрана кладёт узел туда же и с теми же полями, что `add` из CLI.
///
/// Проверяется не только появление узла, но и его место в дереве: форма при открытии запоминает
/// родителя, и забыть его — ровно та поломка, которую экранный тест внутри `App` не увидит, потому
/// что сравнивает сам с собой.
#[test]
fn an_insert_from_the_screen_lands_where_add_lands() {
    let screen_dir = temp_dir("add-screen");
    let cli_dir = temp_dir("add-cli");
    seed(&screen_dir);
    seed(&cli_dir);

    let (mut conn, project, mut app) = open_app(&screen_dir);
    assert!(app.select_by_id("PAR-1"), "курсор не встал");
    app.perform(&mut conn, &project, Intent::Insert);
    assert_eq!(app.state.mode, Mode::Form, "форма не открылась");
    app.state.fields[0].value = "узел из формы".to_string();
    app.perform(&mut conn, &project, Intent::SubmitForm);

    let (code, _stdout, stderr) = run(&cli_dir, &["add", "узел из формы", "--parent", "PAR-1"]);
    assert_eq!(code, 0, "CLI отказал: {stderr}");

    let mut from_screen = snapshot(&screen_dir);
    let mut from_cli = snapshot(&cli_dir);
    // Время создания и путь проекта у двух баз разные, но адреса и поля обязаны совпасть целиком.
    from_screen.sort();
    from_cli.sort();
    assert_eq!(
        from_screen, from_cli,
        "вставка с экрана разошлась с `add --parent`"
    );
    assert!(
        from_screen
            .iter()
            .any(|(dot, ..)| dot.starts_with("PAR-1.")),
        "новый узел не лёг под курсор: {from_screen:?}"
    );
}

/// Архив с карточки совпадает с `archive` из CLI — включая обратный ход.
#[test]
fn archiving_from_the_card_matches_the_cli() {
    let screen_dir = temp_dir("arch-screen");
    let cli_dir = temp_dir("arch-cli");
    seed(&screen_dir);
    seed(&cli_dir);

    let (mut conn, project, mut app) = open_app(&screen_dir);
    assert!(app.select_by_id("PAR-2"), "курсор не встал");
    app.state.mode = Mode::Node;
    app.perform(&mut conn, &project, Intent::ArchiveNode);

    let (code, _stdout, stderr) = run(&cli_dir, &["archive", "PAR-2"]);
    assert_eq!(code, 0, "CLI отказал: {stderr}");

    assert_eq!(
        snapshot(&screen_dir),
        snapshot(&cli_dir),
        "архив с экрана разошёлся с `archive`"
    );

    // Обратный ход: `A` в карточке снимает архив, `archive --undo` — тоже.
    //
    // Показ архива включается намеренно: после первой архивации узел уходит с доски, и курсор
    // подтягивается к соседней строке — второе нажатие `A` архивировало бы ДРУГОЙ узел. Это
    // поведение экрана, а не ошибка, но тест обязан ставить курсор заново, иначе проверял бы
    // не то, что написал.
    app.perform(&mut conn, &project, Intent::ToggleArchived);
    assert!(app.select_by_id("PAR-2"), "архивный узел не виден");
    app.state.mode = Mode::Node;
    app.perform(&mut conn, &project, Intent::ArchiveNode);
    let (code, _stdout, stderr) = run(&cli_dir, &["archive", "PAR-2", "--undo"]);
    assert_eq!(code, 0, "CLI отказал: {stderr}");
    assert_eq!(
        snapshot(&screen_dir),
        snapshot(&cli_dir),
        "снятие архива с экрана разошлось с `archive --undo`"
    );
}

/// Аренда с доски совпадает с `claim`: узел переходит в `in_progress`, держатель тот же.
#[test]
fn claiming_from_the_board_matches_the_cli() {
    let screen_dir = temp_dir("claim-screen");
    let cli_dir = temp_dir("claim-cli");
    seed(&screen_dir);
    seed(&cli_dir);

    let (mut conn, project, mut app) = open_app(&screen_dir);
    assert!(app.select_by_id("PAR-1"), "курсор не встал");
    app.perform(&mut conn, &project, Intent::Claim);

    let (code, _stdout, stderr) = run(
        &cli_dir,
        &["claim", "PAR-1", "--holder", "sess-parity", "--ttl", "3600"],
    );
    assert_eq!(code, 0, "CLI отказал: {stderr}");

    // Эффективный статус виден только через представление, поэтому сравнивается он, а не
    // хранимый: `claim` не переписывает `status`, он заводит аренду.
    //
    // Держатель сравнивается по ФАКТУ, а не по имени: экран подписывает аренду постоянным
    // `tui` (он один, и различать сессии в нём нечем), CLI — тем, что дали флагом. Это
    // осознанное различие, и подменять его совпадением значило бы требовать от экрана имени,
    // которого у него нет.
    let held = |dir: &Path| -> Vec<(String, String, bool)> {
        let db = dir.join(".tasq").join("tasq.db");
        let conn = tasq::db::open(&db).expect("open");
        let project = tasq::project::first_project(&conn).expect("project");
        let mut rows: Vec<(String, String, bool)> =
            tasq::node::list(&conn, &project, &tasq::node::Filter::default())
                .expect("list")
                .into_iter()
                .map(|node| {
                    (
                        node.dot_id,
                        node.effective_status,
                        node.lease_holder.is_some(),
                    )
                })
                .collect();
        rows.sort();
        rows
    };
    assert_eq!(
        held(&screen_dir),
        held(&cli_dir),
        "аренда с экрана разошлась с `claim`"
    );
}

/// Журнал проекта в панели — тот же, что `tasq log --json`.
///
/// Сверяются идентификаторы записей, а не текст строк: порядок и набор обязаны совпасть, а
/// форматирование — дело экрана.
#[test]
fn the_log_panel_matches_the_log_command() {
    let dir = temp_dir("log");
    seed(&dir);
    let (mut conn, project, mut app) = open_app(&dir);
    // Событие делаем настоящим путём, иначе журнал на пустой фикстуре пуст и сверять нечего.
    tasq::node::update(
        &mut conn,
        &project,
        "1",
        tasq::node::Patch {
            title: Some("первый узел, переименован"),
            ..Default::default()
        },
    )
    .expect("правка");
    app.perform(&mut conn, &project, Intent::LogOpen);
    assert_eq!(app.state.mode, Mode::Log, "журнал не открылся");
    let from_screen: Vec<i64> = app.log_rows().iter().map(|r| r.id).collect();
    assert!(!from_screen.is_empty(), "журнал пуст на фикстуре");

    let (code, stdout, stderr) = run(&dir, &["log", "--json", "--limit", "50"]);
    assert_eq!(code, 0, "CLI отказал: {stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    let from_cli: Vec<i64> = value
        .as_array()
        .expect("массив")
        .iter()
        .map(|row| row["id"].as_i64().expect("id"))
        .collect();
    assert_eq!(from_screen, from_cli, "журнал панели разошёлся с `log`");

    // Отрицательный прогон: отбор по узлу обязан сократить список и не оставить чужих записей.
    app.perform(&mut conn, &project, Intent::LogFilterNode);
    assert!(app.log_by_node, "отбор по узлу не включился");
    let by_node: Vec<i64> = app.log_rows().iter().map(|r| r.id).collect();
    assert!(
        by_node.len() < from_screen.len(),
        "отбор по узлу ничего не отсеял: {} из {}",
        by_node.len(),
        from_screen.len()
    );
    assert!(
        app.log_rows()
            .iter()
            .all(|record| record.dot_id.as_deref() == Some("PAR-1")),
        "в отборе по узлу остались чужие записи"
    );
}

/// Обзор проекта называет те же числа, что `tasq dashboard` через MCP.
///
/// Сверяется не текст, а числа: счётчики по статусам, живые аренды и находки без дат. Второй
/// счёт в интерфейсе разошёлся бы с отчётом, и спорить было бы нечем.
#[test]
fn the_overview_panel_counts_the_same_as_the_dashboard() {
    let dir = temp_dir("overview");
    seed(&dir);
    let (mut conn, project, mut app) = open_app(&dir);
    tasq::lease::claim(
        &mut conn,
        &project,
        "PAR-1",
        &tasq::lease::ClaimRequest::new("agent-a"),
    )
    .expect("claim");
    app.perform(&mut conn, &project, Intent::OverviewOpen);
    assert_eq!(app.state.mode, Mode::Overview, "обзор не открылся");
    let summary = app.overview.as_ref().expect("сводка");

    // Знаменатель и аренды сверяются с библиотекой напрямую: у `dashboard` нет CLI-команды,
    // он MCP-инструмент, и его числа приходят из тех же трёх функций.
    let live = tasq::lease::holdings(&conn, &project).expect("holdings");
    assert_eq!(summary.leases, live.len(), "аренды в обзоре разошлись");
    let report =
        tasq::risk::without_dates(&conn, &project, tasq::risk::DEFAULT_STALE_DAYS).expect("report");
    assert_eq!(summary.nodes, report.nodes, "знаменатель разошёлся");
    assert_eq!(
        summary.findings.len(),
        report.findings.len(),
        "находки без дат разошлись"
    );

    // Счётчики колонок — сумма узлов доски. Проверяется равенство сумм, а не каждая колонка:
    // колонки приходят из той же доски, и сравнивать их с ней же значило бы сверять себя с собой,
    // а вот потерять узлы при сборке сводки — реальная ошибка.
    let total: usize = summary.columns.iter().map(|(_, count)| count).sum();
    let board_total: usize = app.board.columns.iter().map(|column| column.count).sum();
    assert_eq!(total, board_total, "счётчики обзора потеряли узлы");
}

/// Шаблон, развёрнутый с экрана, создаёт ровно то же дерево, что `template apply` из CLI.
///
/// Сверяются адреса созданных узлов и их заголовки: шаблон подставляет `{переменные}` из полей
/// формы, и разойтись подстановка может молча — узлы появятся, а текст в них будет не тот.
#[test]
fn applying_a_template_from_the_screen_matches_the_cli() {
    let screen_dir = temp_dir("tpl-screen");
    let cli_dir = temp_dir("tpl-cli");
    seed(&screen_dir);
    seed(&cli_dir);
    let tree = r#"[{"title":"{feature}: макет","children":[{"title":"{feature}: проверка"}]}]"#;

    let (mut conn, project, mut app) = open_app(&screen_dir);
    tasq::template::save(&mut conn, Some(&project), "фича", None, tree, "test").expect("шаблон");
    {
        let db = cli_dir.join(".tasq").join("tasq.db");
        let mut cli_conn = tasq::db::open(&db).expect("open");
        let cli_project = tasq::project::first_project(&cli_conn).expect("project");
        tasq::template::save(
            &mut cli_conn,
            Some(&cli_project),
            "фича",
            None,
            tree,
            "test",
        )
        .expect("шаблон");
    }

    // Курсор ставится на узел доски ДО выбора шаблона: разворачивание идёт под курсором, и
    // второй путь (CLI) получает того же родителя флагом `--parent`.
    app.select_by_id("PAR-1");
    app.perform(&mut conn, &project, Intent::TemplatesOpen);
    assert_eq!(app.state.mode, Mode::Templates, "каталог не открылся");
    assert_eq!(
        app.state.fields.len(),
        0,
        "форма открылась до выбора шаблона"
    );
    app.perform(&mut conn, &project, Intent::Open);
    assert_eq!(app.state.mode, Mode::Form, "форма переменных не открылась");
    let variable = app
        .state
        .fields
        .iter()
        .position(|field| field.label == "feature")
        .expect("переменная feature не спрошена");
    app.state.fields[variable].value = "оплата".to_string();
    app.perform(&mut conn, &project, Intent::SubmitForm);
    assert_eq!(app.state.mode, Mode::Board, "экран не вернулся на доску");

    // Из CLI — на второй базе, с тем же родителем.
    let (code, _stdout, stderr) = run(
        &cli_dir,
        &[
            "template",
            "apply",
            "фича",
            "--parent",
            "PAR-1",
            "--var",
            "feature=оплата",
        ],
    );
    assert_eq!(code, 0, "CLI отказал: {stderr}");

    let read = |conn: &rusqlite::Connection| -> Vec<(String, String)> {
        let mut stmt = conn
            .prepare("SELECT path, title FROM nodes WHERE title LIKE '%оплата%' ORDER BY path")
            .expect("stmt");
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("rows");
        rows.map(|row| row.expect("row")).collect()
    };
    let from_screen = read(&conn);
    let cli_conn = tasq::db::open(&cli_dir.join(".tasq").join("tasq.db")).expect("open");
    let from_cli = read(&cli_conn);
    assert_eq!(from_screen.len(), 2, "экран создал не два узла");
    assert_eq!(from_screen, from_cli, "дерево с экрана разошлось с CLI");

    // Отрицательный прогон: форма обязана спрашивать РОВНО те имена, что объявлены в шаблоне.
    // Экран, который спросит не то имя, отправит значение под чужим ключом — и `apply` откажет
    // «не хватает значений», оставив форму открытой. Проверяется это, а не пустое значение:
    // пустое — законная подстановка, а промах в имени — ошибка экрана.
    let (mut conn2, project2, mut app2) = open_app(&screen_dir);
    app2.perform(&mut conn2, &project2, Intent::TemplatesOpen);
    app2.perform(&mut conn2, &project2, Intent::Open);
    let asked: Vec<String> = app2
        .state
        .fields
        .iter()
        .map(|field| field.label.clone())
        .collect();
    let declared = app2
        .templates
        .first()
        .map(|template| template.variables.clone())
        .expect("шаблон в каталоге");
    assert_eq!(asked, declared, "форма спрашивает не те имена");
    for field in &mut app2.state.fields {
        field.label = "чужое-имя".to_string();
    }
    app2.perform(&mut conn2, &project2, Intent::SubmitForm);
    assert_eq!(
        app2.state.mode,
        Mode::Form,
        "отказ на неизвестной переменной не удержал форму"
    );
    let created: i64 = conn2
        .query_row(
            "SELECT COUNT(*) FROM nodes WHERE title LIKE '%чужое-имя%' OR title LIKE '%{feature}%'",
            [],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(created, 0, "отказ всё-таки создал узлы");
}

/// Ресурс, взятый с экрана, виден в `tasq holders` и совпадает с CLI.
///
/// Проверяется не вызов библиотеки, а состояние базы после экранного действия: `t` мог бы
/// открыть форму, записать что-то в память и не позвать `lease::reserve` — и экранный тест
/// внутри `App` этого не увидел бы, потому что сравнивал бы себя с собой.
#[test]
fn reserving_from_the_card_matches_the_cli() {
    let screen_dir = temp_dir("reserve-screen");
    let cli_dir = temp_dir("reserve-cli");
    seed(&screen_dir);
    seed(&cli_dir);

    // Экран: взять аренду узла и ресурс через форму.
    let (mut conn, project, mut app) = open_app(&screen_dir);
    assert!(app.select_by_id("PAR-1"), "курсор не встал");
    app.perform(&mut conn, &project, Intent::Claim);
    app.perform(&mut conn, &project, Intent::ReserveOpen);
    assert_eq!(app.state.mode, Mode::Form, "форма резерва не открылась");
    assert_eq!(
        app.state.fields.len(),
        1,
        "у формы резерва одно поле — ресурс"
    );
    app.state.fields[0].value = "path:src/api".to_string();
    app.perform(&mut conn, &project, Intent::SubmitForm);
    assert_eq!(app.state.mode, Mode::Node, "экран не вернулся в карточку");

    // CLI — на своей базе, тем же порядком и с тем же значением.
    let (code, stdout, stderr) = run(
        &cli_dir,
        &[
            "claim",
            "PAR-1",
            "--holder",
            "agent-cli",
            "--ttl",
            "3600",
            "--json",
        ],
    );
    assert_eq!(code, 0, "CLI отказал на аренде: {stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    let token = value["token"].as_str().expect("токен аренды").to_string();
    let (code, _stdout, stderr) = run(&cli_dir, &["reserve", &token, "--path", "src/api"]);
    assert_eq!(code, 0, "CLI отказал на резерве: {stderr}");

    let resources = |dir: &Path| -> Vec<String> {
        let db = dir.join(".tasq").join("tasq.db");
        let conn = tasq::db::open(&db).expect("open");
        let project = tasq::project::first_project(&conn).expect("project");
        let mut all: Vec<String> = tasq::lease::holdings(&conn, &project)
            .expect("holdings")
            .into_iter()
            .flat_map(|holding| holding.reservations)
            .collect();
        all.sort();
        all
    };
    let from_screen = resources(&screen_dir);
    let from_cli = resources(&cli_dir);
    assert_eq!(from_screen, from_cli, "резерв с экрана разошёлся с CLI");
    assert_eq!(
        from_screen,
        vec!["path:src/api".to_string()],
        "с экрана взят не тот ресурс"
    );

    // Отрицательный прогон: тот же ресурс на второй аренде обязан получить отказ, и отказ
    // обязан назвать держателя — иначе человек ищет, кто занял, вручную.
    let second = tasq::lease::claim(
        &mut conn,
        &project,
        "PAR-2",
        &tasq::lease::ClaimRequest::new("agent-b"),
    )
    .expect("вторая аренда");
    let refused = tasq::lease::reserve(
        &mut conn,
        &project,
        &second.token,
        &[tasq::resource::Resource::parse_spec("path:src/api")],
    )
    .expect_err("занятый ресурс обязан отказать");
    let text = refused.to_string();
    assert!(
        text.contains("PAR-1") || text.contains("tui"),
        "отказ не назвал держателя: {text}"
    );
}

/// Панель «что дальше» и `tasq next` называют одни и те же узлы в одном порядке.
///
/// Сверяется не вызов библиотеки, а то, что попало в панель: экран мог бы звать `next` с другим
/// пределом или другим проектом, и экранный тест внутри `App` этого не поймал бы.
#[test]
fn the_next_panel_matches_the_next_command() {
    let screen_dir = temp_dir("next-screen");
    let cli_dir = temp_dir("next-cli");
    seed(&screen_dir);
    seed(&cli_dir);

    let (mut conn, project, mut app) = open_app(&screen_dir);
    // `next` отдаёт узлы в очереди (`todo`, `planned`, `review`) — и только они бывают
    // кандидатами. Узлы `seed` — корневые (`epic`), и эпик в очередь не встаёт: `update`
    // справедливо отказывает переходом `InvalidTransition`. Поэтому кандидатом заводится
    // подзадача, как её завёл бы человек, и статус ставится библиотечной правкой, а не SQL.
    tasq::node::create(
        &mut conn,
        &project,
        tasq::node::NewNode {
            parent: Some("1"),
            title: "кандидат в работу",
            kind: Some(tasq::status::Kind::Task),
            description: None,
            priority: Some("high"),
            due_date: None,
            // Оценка обязательна: `claim` с 35-го эпика отказывает без неё
            // (`EstimateRequired`), и фикстура должна проходить тот же гейт, что и человек.
            estimated_hours: Some(2.0),
            weight: None,
            source_ref: None,
            branch: None,
            worktree: None,
            tags: None,
        },
    )
    .expect("кандидат");
    tasq::node::update(
        &mut conn,
        &project,
        "1.1",
        tasq::node::Patch {
            status: Some(tasq::status::Status::Todo),
            ..Default::default()
        },
    )
    .expect("статус");
    // То же на базе CLI: иначе `next` там отвечал бы «брать нечего», и сравнение ловило бы
    // разницу фикстур, а не разницу путей.
    {
        let db = cli_dir.join(".tasq").join("tasq.db");
        let mut cli_conn = tasq::db::open(&db).expect("open");
        let cli_project = tasq::project::first_project(&cli_conn).expect("project");
        tasq::node::create(
            &mut cli_conn,
            &cli_project,
            tasq::node::NewNode {
                parent: Some("1"),
                title: "кандидат в работу",
                kind: Some(tasq::status::Kind::Task),
                description: None,
                priority: Some("high"),
                due_date: None,
                estimated_hours: Some(2.0),
                weight: None,
                source_ref: None,
                branch: None,
                worktree: None,
                tags: None,
            },
        )
        .expect("кандидат");
        tasq::node::update(
            &mut cli_conn,
            &cli_project,
            "1.1",
            tasq::node::Patch {
                status: Some(tasq::status::Status::Todo),
                ..Default::default()
            },
        )
        .expect("статус");
    }
    app.perform(&mut conn, &project, Intent::NextOpen);
    assert_eq!(app.state.mode, Mode::Next, "панель не открылась");
    let from_screen: Vec<String> = app.next.iter().map(|c| c.dot_id.clone()).collect();
    assert!(!from_screen.is_empty(), "панель пуста на фикстуре");

    let (code, stdout, stderr) = run(&cli_dir, &["next", "--json", "--limit", "10"]);
    assert_eq!(code, 0, "CLI отказал: {stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    let from_cli: Vec<String> = value
        .as_array()
        .expect("массив")
        .iter()
        .map(|row| row["dot_id"].as_str().expect("dot_id").to_string())
        .collect();

    // Порядок сравнивается тоже: он и есть ответ `next`, а совпадение множества при разном
    // порядке означало бы, что экран советует браться за другое.
    assert_eq!(from_screen, from_cli, "панель разошлась с `next`");

    // Отрицательный прогон: взятый в работу узел обязан уйти из панели. Без него проверка выше
    // проходила бы и на панели, которая показывает весь бэклог независимо от занятости.
    let taken = from_screen[0].clone();
    tasq::lease::claim(
        &mut conn,
        &project,
        &taken,
        &tasq::lease::ClaimRequest::new("agent-a"),
    )
    .expect("claim");
    app.perform(&mut conn, &project, Intent::NextOpen);
    assert!(
        !app.next.iter().any(|c| c.dot_id == taken),
        "узел в работе остался в «что дальше»: {taken}"
    );
}

/// История статусов в карточке — та же, что `tasq history` отдаёт JSON-ом.
///
/// Карточка показывает хвост из пяти переходов, поэтому сверяется не число строк на экране, а
/// прочитанная история: экран и команда обязаны видеть один и тот же список переходов, а
/// сколько из них влезло в карточку — вопрос места, а не данных.
#[test]
fn the_card_history_matches_the_history_command() {
    let dir = temp_dir("history");
    seed(&dir);
    let (mut conn, project, mut app) = open_app(&dir);
    // Переход делаем настоящим путём: аренда даёт `in_progress`, релиз — `todo`.
    let lease = tasq::lease::claim(
        &mut conn,
        &project,
        "PAR-1",
        &tasq::lease::ClaimRequest::new("agent-a"),
    )
    .expect("claim");
    tasq::lease::release(
        &mut conn,
        &project,
        &lease.token,
        tasq::lease::Outcome::Released,
        None,
        None,
        false,
    )
    .expect("release");
    app.select_by_id("PAR-1");
    app.reload_card(&conn, &project).expect("reload");
    assert!(!app.history.is_empty(), "история в карточке пуста");

    let (code, stdout, stderr) = run(&dir, &["history", "PAR-1", "--json"]);
    assert_eq!(code, 0, "CLI отказал: {stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    let from_cli: Vec<(String, String, String)> = value["transitions"]
        .as_array()
        .expect("массив")
        .iter()
        .map(|row| {
            (
                row["at"].as_str().expect("at").to_string(),
                row["to"].as_str().expect("to").to_string(),
                row["cause"].as_str().expect("cause").to_string(),
            )
        })
        .collect();
    let from_card: Vec<(String, String, String)> = app
        .history
        .iter()
        .map(|t| (t.at.clone(), t.to.clone(), t.cause.clone()))
        .collect();
    assert_eq!(
        from_card, from_cli,
        "история карточки разошлась с `history`"
    );
}

/// Панель держателей показывает то же, что `tasq holders`: те же узлы и держатели.
///
/// Держателей берут на ОБЕИХ базах одним кодом, но сверяется не вызов библиотеки, а то, что попало
/// в панель: `H` мог бы прочитать `lease::holdings` и потерять половину строк на своём отборе, и
/// экранный тест внутри `App` этого не увидел бы.
#[test]
fn the_holders_panel_matches_the_holders_command() {
    let screen_dir = temp_dir("hold-screen");
    let cli_dir = temp_dir("hold-cli");
    seed(&screen_dir);
    seed(&cli_dir);

    let (mut conn, project, mut app) = open_app(&screen_dir);
    let mut tokens = Vec::new();
    for reference in ["PAR-1", "PAR-2"] {
        let lease = tasq::lease::claim(
            &mut conn,
            &project,
            reference,
            &tasq::lease::ClaimRequest::new("agent-a"),
        )
        .expect("claim");
        tokens.push(lease.token);
    }
    // База CLI наполняется тем же кодом: иначе сравнение ловило бы разницу фикстур.
    {
        let db = cli_dir.join(".tasq").join("tasq.db");
        let mut cli_conn = tasq::db::open(&db).expect("open");
        let cli_project = tasq::project::first_project(&cli_conn).expect("project");
        for reference in ["PAR-1", "PAR-2"] {
            tasq::lease::claim(
                &mut cli_conn,
                &cli_project,
                reference,
                &tasq::lease::ClaimRequest::new("agent-a"),
            )
            .expect("claim");
        }
    }

    app.perform(&mut conn, &project, Intent::HoldingsOpen);
    assert_eq!(app.state.mode, Mode::Holdings, "панель не открылась");
    let from_screen: Vec<(String, String)> = app
        .holdings
        .iter()
        .map(|holding| (holding.dot_id.clone(), holding.holder.clone()))
        .collect();

    let (code, stdout, stderr) = run(&cli_dir, &["holders", "--json"]);
    assert_eq!(code, 0, "CLI отказал: {stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    let from_cli: Vec<(String, String)> = value
        .as_array()
        .expect("массив")
        .iter()
        .map(|row| {
            (
                row["dot_id"].as_str().expect("dot_id").to_string(),
                row["holder"].as_str().expect("holder").to_string(),
            )
        })
        .collect();

    assert_eq!(from_screen, from_cli, "панель разошлась с `tasq holders`");
    assert_eq!(app.holdings.len(), 2, "панель потеряла аренду");

    // Отрицательный прогон: освобождённая аренда обязана исчезнуть из панели. Без него проверка
    // выше проходила бы и на панели, которая читает аренды один раз и больше никогда.
    tasq::lease::release(
        &mut conn,
        &project,
        &tokens[0],
        tasq::lease::Outcome::Released,
        None,
        None,
        false,
    )
    .expect("release");
    app.perform(&mut conn, &project, Intent::HoldingsOpen);
    assert_eq!(
        app.holdings.len(),
        1,
        "освобождённая аренда осталась на панели"
    );
}

/// Фильтр доски и `ls` с теми же условиями дают один набор адресов.
///
/// Это то же правило, что проверено внутри `App` (33.7), но здесь оно проверено ЧЕРЕЗ CLI: раньше
/// экран сверялся с `node::list` напрямую, то есть с той половиной, которую сам и вызывает.
#[test]
fn the_board_filter_matches_ls_by_status_and_tag() {
    let screen_dir = temp_dir("filter-screen");
    let cli_dir = temp_dir("filter-cli");
    seed(&screen_dir);
    seed(&cli_dir);

    let (mut conn, project, mut app) = open_app(&screen_dir);
    // Метка `api` стоит только у первого узла.
    app.perform(&mut conn, &project, Intent::FilterOpen);
    assert_eq!(app.state.mode, Mode::Filter, "панель не открылась");
    app.state.fields[1].value = "api".to_string();
    app.perform(&mut conn, &project, Intent::SubmitForm);
    let mut from_screen: Vec<String> = app
        .board
        .columns
        .iter()
        .flat_map(|column| column.rows.iter().map(|row| row.dot_id.clone()))
        .collect();
    from_screen.sort();

    let (code, stdout, stderr) = run(&cli_dir, &["ls", "--tag", "api", "--json"]);
    assert_eq!(code, 0, "CLI отказал: {stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    let mut from_cli: Vec<String> = value
        .as_array()
        .expect("массив")
        .iter()
        .map(|row| row["dot_id"].as_str().expect("dot_id").to_string())
        .collect();
    from_cli.sort();

    assert_eq!(from_screen, from_cli, "фильтр доски разошёлся с `ls --tag`");
    assert_eq!(
        from_screen,
        vec!["PAR-1".to_string()],
        "фильтр взял не тот узел"
    );

    // Отрицательный прогон внутри проверки: другая метка обязана дать ДРУГОЙ набор. Без этого
    // сравнение выше проходило бы и на фильтре, который ничего не отбирает.
    app.perform(&mut conn, &project, Intent::FilterOpen);
    app.state.fields[1].value = "dns".to_string();
    app.perform(&mut conn, &project, Intent::SubmitForm);
    let other: Vec<String> = app
        .board
        .columns
        .iter()
        .flat_map(|column| column.rows.iter().map(|row| row.dot_id.clone()))
        .collect();
    assert_eq!(
        other,
        vec!["PAR-2".to_string()],
        "смена метки не сменила набор — сравнение нечувствительно"
    );
}

/// Отрицательный прогон: сравнение снимков ловит расхождение.
///
/// Без него сторожа выше можно было бы «починить» сравнением пустого с пустым: тогда любой
/// разошедшийся фильтр проходил бы зелёным. Здесь две заведомо разные базы обязаны дать разные
/// снимки, и разница обязана быть в адресах, а не в форматировании.
#[test]
fn the_comparison_actually_notices_a_difference() {
    let left = temp_dir("neg-left");
    let right = temp_dir("neg-right");
    seed(&left);
    seed(&right);

    // На правой базе узел уходит в архив: снимки обязаны разойтись ровно на нём.
    let (code, _stdout, stderr) = run(&right, &["archive", "PAR-3"]);
    assert_eq!(code, 0, "CLI отказал: {stderr}");

    let a = snapshot(&left);
    let b = snapshot(&right);
    assert_ne!(a, b, "снимок не заметил архива — сравнение пустое");
    let differing: Vec<_> = a
        .iter()
        .zip(b.iter())
        .filter(|(one, two)| one != two)
        .collect();
    assert_eq!(differing.len(), 1, "разошлось не одно поле: {differing:?}");
}
