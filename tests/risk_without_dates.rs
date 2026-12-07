//! Риск, который виден без единой даты, введённой руками.
//!
//! Причина отдельного файла. `tasq risk` считал только отставание от `due_date`, а срок ставят
//! редко, поэтому отчёт молчал на проектах, где работа стоит месяцами. Каждый тест здесь —
//! отдельный признак из тех, что уже лежат в базе: застой, брошенная работа, блокер без
//! владельца, пустой контейнер, неоценённое.
//!
//! Отдельно проверяется отрицательный случай: пустой проект должен отвечать словами
//! «проверять нечего», а не пустым списком, который читается как «всё хорошо».

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;

use tasq::db;
use tasq::edge;
use tasq::lease::{self, ClaimRequest};
use tasq::node::{self, NewNode};
use tasq::project::{self, Project};
use tasq::risk;

fn fixture(tag: &str) -> (PathBuf, Connection, Project) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir: PathBuf = std::env::temp_dir().join(format!("tasq-risk-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    let outcome = db::init(&dir, "RSK", "риск").expect("init");
    let conn = db::open(Path::new(&outcome.db_path)).expect("open");
    let project = project::first_project(&conn).expect("project");
    (dir, conn, project)
}

fn add(
    conn: &mut Connection,
    project: &Project,
    parent: Option<&str>,
    title: &str,
    hours: Option<f64>,
) -> String {
    node::create(
        conn,
        project,
        NewNode {
            parent,
            title,
            kind: None,
            description: None,
            priority: None,
            due_date: None,
            estimated_hours: hours,
            weight: None,
            source_ref: None,
            branch: None,
            worktree: None,
            tags: None,
        },
    )
    .expect("create node")
    .dot_id
}

/// Отодвигает все отметки времени узла в прошлое: другой способ проверить застой без ожидания.
fn age_node(conn: &Connection, dot_id: &str) {
    let stamp = "2020-01-01T00:00:00.000Z";
    let path = dot_id.split_once('-').expect("dot id").1.to_string();
    conn.execute(
        "UPDATE nodes SET created_at = ?1, updated_at = ?1 WHERE path = ?2",
        [stamp, &path],
    )
    .expect("age node");
    conn.execute(
        "UPDATE node_status_history SET at = ?1 WHERE node_id = (SELECT id FROM nodes WHERE path = ?2)",
        [stamp, &path],
    )
    .expect("age history");
    conn.execute(
        "UPDATE comments SET created_at = ?1 WHERE node_id = (SELECT id FROM nodes WHERE path = ?2)",
        [stamp, &path],
    )
    .expect("age comments");
}

fn findings<'a>(report: &'a risk::Report, check: &str) -> Vec<&'a risk::Finding> {
    report
        .findings
        .iter()
        .filter(|finding| finding.check == check)
        .collect()
}

/// Пустой проект: проверки прошли, находок нет, и это сказано словами.
#[test]
fn an_empty_project_says_there_was_nothing_to_check() {
    let (_dir, conn, project) = fixture("empty");
    let report = risk::without_dates(&conn, &project, 7).expect("risk");

    assert!(report.is_empty(), "{:?}", report.findings);
    assert_eq!(report.nodes, 0, "в проекте нет узлов");
    assert_eq!(
        report.checks.len(),
        5,
        "проверки обязаны быть перечислены, даже когда ничего не нашли: {:?}",
        report.checks
    );
    assert!(report.checks.iter().all(|check| check.found == 0));
}

/// Застой: живой узел, которого не касались дольше порога.
#[test]
fn a_node_untouched_for_longer_than_the_threshold_is_stale() {
    let (_dir, mut conn, project) = fixture("stale");
    let task = add(&mut conn, &project, None, "Забытая", Some(2.0));
    age_node(&conn, &task);

    let report = risk::without_dates(&conn, &project, 7).expect("risk");
    let stale = findings(&report, "stale");
    assert_eq!(stale.len(), 1, "{:?}", report.findings);
    assert_eq!(stale[0].dot_id, task);
    assert!(
        stale[0].detail.contains("30+ days") || stale[0].detail.contains("7+ days"),
        "причина застоя не названа: {}",
        stale[0].detail
    );
}

/// Свежий комментарий снимает застой: о узле помнят, даже если поля не менялись.
#[test]
fn a_recent_comment_keeps_a_node_out_of_the_stale_list() {
    let (_dir, mut conn, project) = fixture("fresh");
    let task = add(&mut conn, &project, None, "Живая", Some(2.0));
    age_node(&conn, &task);
    tasq::comment::add(&mut conn, &project, &task, "работаю над этим", "agent").expect("comment");

    let report = risk::without_dates(&conn, &project, 7).expect("risk");
    assert!(
        findings(&report, "stale").is_empty(),
        "свежий комментарий не снял застой: {:?}",
        report.findings
    );
}

/// Брошенная работа: `in_progress` без живой аренды.
#[test]
fn a_node_left_in_progress_without_a_lease_is_dangling() {
    let (_dir, mut conn, project) = fixture("dangling");
    let task = add(&mut conn, &project, None, "Брошенная", Some(2.0));
    let held = lease::claim(
        &mut conn,
        &project,
        &task,
        &ClaimRequest {
            holder: "agent-a",
            ttl_seconds: 60,
            steal: false,
            force: false,
            checkpoint: None,
            reservations: Vec::new(),
        },
    )
    .expect("claim");
    // Аренда кончается, узел остаётся `in_progress` — ровно то, что видно в базе.
    conn.execute(
        "UPDATE attempts SET expires_at = '2020-01-01T00:00:00.000Z' WHERE id = ?1",
        [held.attempt_id],
    )
    .expect("expire");

    let report = risk::without_dates(&conn, &project, 7).expect("risk");
    let dangling = findings(&report, "dangling-work");
    assert_eq!(dangling.len(), 1, "{:?}", report.findings);
    assert_eq!(dangling[0].dot_id, task);
    assert!(
        dangling[0].detail.contains("agent-a"),
        "держатель не назван: {}",
        dangling[0].detail
    );
}

/// Живая аренда — не риск: работа идёт.
#[test]
fn a_live_lease_is_not_dangling_work() {
    let (_dir, mut conn, project) = fixture("live");
    let task = add(&mut conn, &project, None, "В работе", Some(2.0));
    lease::claim(
        &mut conn,
        &project,
        &task,
        &ClaimRequest {
            holder: "agent-a",
            ttl_seconds: 3600,
            steal: false,
            force: false,
            checkpoint: None,
            reservations: Vec::new(),
        },
    )
    .expect("claim");

    let report = risk::without_dates(&conn, &project, 7).expect("risk");
    assert!(
        findings(&report, "dangling-work").is_empty(),
        "живая аренда попала в брошенные: {:?}",
        report.findings
    );
}

/// Блокер без владельца: узел ждёт другой, который никто не начал.
#[test]
fn a_blocker_nobody_started_is_reported() {
    let (_dir, mut conn, project) = fixture("blocker");
    let waiter = add(&mut conn, &project, None, "Ждёт", Some(2.0));
    let blocker = add(&mut conn, &project, None, "Не начат", Some(2.0));
    edge::link(
        &mut conn,
        &project,
        &waiter,
        &blocker,
        edge::Kind::Blocks,
        "-",
    )
    .expect("link");

    let report = risk::without_dates(&conn, &project, 7).expect("risk");
    let ownerless = findings(&report, "ownerless-blocker");
    assert_eq!(ownerless.len(), 1, "{:?}", report.findings);
    assert_eq!(ownerless[0].dot_id, waiter, "назван ждущий, а не блокер");
    assert!(
        ownerless[0].detail.contains(&blocker),
        "блокер не назван: {}",
        ownerless[0].detail
    );
}

/// Блокер, который уже в работе, — не риск: его разблокируют.
#[test]
fn a_blocker_in_progress_is_not_ownerless() {
    let (_dir, mut conn, project) = fixture("blocker-live");
    let waiter = add(&mut conn, &project, None, "Ждёт", Some(2.0));
    let blocker = add(&mut conn, &project, None, "В работе", Some(2.0));
    edge::link(
        &mut conn,
        &project,
        &waiter,
        &blocker,
        edge::Kind::Blocks,
        "-",
    )
    .expect("link");
    lease::claim(
        &mut conn,
        &project,
        &blocker,
        &ClaimRequest {
            holder: "agent-b",
            ttl_seconds: 3600,
            steal: false,
            force: false,
            checkpoint: None,
            reservations: Vec::new(),
        },
    )
    .expect("claim");

    let report = risk::without_dates(&conn, &project, 7).expect("risk");
    assert!(
        findings(&report, "ownerless-blocker").is_empty(),
        "блокер в работе попал в безвладельные: {:?}",
        report.findings
    );
}

/// Пустой контейнер: эпик без задач и слишком крупная задача без подзадач.
#[test]
fn an_epic_with_no_tasks_is_an_empty_container() {
    let (_dir, mut conn, project) = fixture("empty-epic");
    let epic = add(&mut conn, &project, None, "Пустой эпик", None);

    let report = risk::without_dates(&conn, &project, 7).expect("risk");
    let empty = findings(&report, "empty-container");
    assert_eq!(empty.len(), 1, "{:?}", report.findings);
    assert_eq!(empty[0].dot_id, epic);
    assert!(empty[0].detail.contains("no tasks"), "{}", empty[0].detail);
}

#[test]
fn a_big_task_without_subtasks_is_an_empty_container() {
    let (_dir, mut conn, project) = fixture("big");
    let epic = add(&mut conn, &project, None, "Эпик", None);
    let big = add(
        &mut conn,
        &project,
        Some(&epic),
        "Двадцать часов",
        Some(20.0),
    );
    add(&mut conn, &project, Some(&epic), "Мелкая", Some(2.0));

    let report = risk::without_dates(&conn, &project, 7).expect("risk");
    let empty = findings(&report, "empty-container");
    assert_eq!(empty.len(), 1, "{:?}", report.findings);
    assert_eq!(empty[0].dot_id, big);
    assert!(
        empty[0].detail.contains("20h") && empty[0].detail.contains("no subtasks"),
        "{}",
        empty[0].detail
    );
}

/// Мелкая задача без подзадач — норма, а не находка.
#[test]
fn a_small_task_without_subtasks_is_fine() {
    let (_dir, mut conn, project) = fixture("small");
    let epic = add(&mut conn, &project, None, "Эпик", None);
    add(&mut conn, &project, Some(&epic), "Мелкая", Some(2.0));

    let report = risk::without_dates(&conn, &project, 7).expect("risk");
    assert!(
        findings(&report, "empty-container").is_empty(),
        "{:?}",
        report.findings
    );
}

/// Неоценённое в открытой работе — фактор риска, и у контейнера считается сумма детей.
#[test]
fn open_work_without_an_estimate_is_reported() {
    let (_dir, mut conn, project) = fixture("unestimated");
    let epic = add(&mut conn, &project, None, "Эпик", None);
    let task = add(&mut conn, &project, Some(&epic), "Без оценки", None);

    let report = risk::without_dates(&conn, &project, 7).expect("risk");
    let unestimated = findings(&report, "unestimated");
    assert_eq!(unestimated.len(), 1, "{:?}", report.findings);
    assert_eq!(unestimated[0].dot_id, task);
    assert!(
        unestimated[0].detail.contains("ESTIMATE_REQUIRED"),
        "следствие не названо: {}",
        unestimated[0].detail
    );
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tasq")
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

/// Просрочка по сроку осталась отдельной проверкой и не потерялась.
#[test]
fn the_due_date_check_is_still_there_and_separate() {
    let (dir, conn, _project) = fixture("dated");
    drop(conn);
    assert_eq!(run(&dir, &["add", "Эпик"]).0, 0);
    assert_eq!(
        run(
            &dir,
            &["add", "Просрочена", "--parent", "RSK-1", "--estimate", "8"]
        )
        .0,
        0
    );
    assert_eq!(run(&dir, &["set", "RSK-1.1", "--due", "2020-01-01"]).0, 0);

    let (code, stdout, stderr) = run(&dir, &["risk"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("behind due date (1)"),
        "просрочка пропала из отчёта: {stdout}"
    );
    assert!(
        stdout.contains("RSK-1.1"),
        "адрес просроченного узла не назван: {stdout}"
    );
    assert!(
        stdout.contains("without dates"),
        "вторая половина отчёта не напечатана: {stdout}"
    );
}

/// Проект без сроков: про сроки сказано «проверять нечего», а признаки без дат всё равно ищутся.
#[test]
fn a_project_without_due_dates_still_gets_the_dateless_checks() {
    let (dir, conn, _project) = fixture("nosdates");
    drop(conn);
    assert_eq!(run(&dir, &["add", "Одинокая задача"]).0, 0);

    let (code, stdout, stderr) = run(&dir, &["risk"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("nothing was checked"),
        "молчание про отсутствие сроков: {stdout}"
    );
    assert!(
        stdout.contains("unestimated"),
        "признаки без дат не проверены: {stdout}"
    );
}

/// `--stale-days 0` — законное значение: «считать застоем всё, чего не касались сегодня».
#[test]
fn a_zero_threshold_is_accepted_and_negative_is_refused() {
    let (dir, conn, _project) = fixture("stale-days");
    drop(conn);
    assert_eq!(run(&dir, &["add", "Узел"]).0, 0);

    assert_eq!(run(&dir, &["risk", "--stale-days", "0"]).0, 0);
    let (code, _stdout, stderr) = run(&dir, &["risk", "--stale-days", "-1"]);
    assert_eq!(code, 1, "отрицательный порог прошёл: {stderr}");
    assert!(stderr.contains("stale-days"), "{stderr}");
}
