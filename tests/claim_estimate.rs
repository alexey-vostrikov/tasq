//! Оценка как условие начала работы: `tasq claim` без неё отказывает.
//!
//! Причина гейта измерена, а не выдумана: оценок не было у 3/4 открытой работы, а часы нужны
//! там, где на них смотрят, — при выборе, что делать. Оценка проставляется в единственной
//! точке, где она ещё влияет на решение, — при взятии узла в работу; всё, что после, уже
//! считается фактом.
//!
//! Отдельно проверяется вторая половина правила: явный ноль (`--estimate 0`) — это отказ от
//! оценки, а не её отсутствие. Без него гейт выродился бы в «поставь хоть что-нибудь».

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;

use tasq::db;
use tasq::lease::{self, ClaimRequest};
use tasq::node::{self, NewNode};
use tasq::project::{self, Project};

fn fixture(tag: &str) -> (PathBuf, Connection, Project, String) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir: PathBuf = std::env::temp_dir().join(format!("tasq-est-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    let outcome = db::init(&dir, "EST", "оценки").expect("init");
    let mut conn = db::open(Path::new(&outcome.db_path)).expect("open");
    let project = project::first_project(&conn).expect("project");
    let epic = add(&mut conn, &project, None, None, "Эпик");
    (dir, conn, project, epic)
}

fn add(
    conn: &mut Connection,
    project: &Project,
    parent: Option<&str>,
    estimated_hours: Option<f64>,
    title: &str,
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
            estimated_hours,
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

fn claim(conn: &mut Connection, project: &Project, dot_id: &str) -> Result<(), tasq::error::Error> {
    lease::claim(
        conn,
        project,
        dot_id,
        &ClaimRequest {
            holder: "agent",
            ttl_seconds: 600,
            steal: false,
            force: false,
            checkpoint: None,
            reservations: Vec::new(),
        },
    )
    .map(|_| ())
}

/// Отрицательный прогон: задача без оценки не берётся, и отказ называет адрес.
#[test]
fn a_task_without_an_estimate_is_not_claimed() {
    let (_dir, mut conn, project, epic) = fixture("task");
    let task = add(&mut conn, &project, Some(&epic), None, "Задача");

    let error = claim(&mut conn, &project, &task).expect_err("без оценки работать нельзя");
    assert_eq!(error.code(), "ESTIMATE_REQUIRED");
    assert!(
        error.to_string().contains(&task),
        "отказ обязан называть узел: {error}"
    );
    // Подсказка несёт готовую команду: адрес известен, искать синтаксис читателю не нужно.
    assert!(
        error
            .hint()
            .contains(&format!("tasq set {task} --estimate")),
        "подсказка без команды: {}",
        error.hint()
    );
}

/// Оценка стоит — узел берётся.
#[test]
fn a_task_with_an_estimate_is_claimed() {
    let (_dir, mut conn, project, epic) = fixture("with");
    let task = add(&mut conn, &project, Some(&epic), Some(2.5), "Задача");
    claim(&mut conn, &project, &task).expect("оценка стоит");
}

/// Явный ноль — это отказ от оценки, а не её отсутствие: гейт пропускает и записывает ноль.
#[test]
fn an_explicit_zero_counts_as_an_answer() {
    let (_dir, mut conn, project, epic) = fixture("zero");
    let task = add(&mut conn, &project, Some(&epic), Some(0.0), "Задача");
    claim(&mut conn, &project, &task).expect("явный ноль — это ответ");

    let stored: Option<f64> = conn
        .query_row(
            "SELECT estimated_hours FROM nodes WHERE project_id = ?1 AND title = 'Задача'",
            [project.id],
            |row| row.get(0),
        )
        .expect("node");
    assert_eq!(
        stored,
        Some(0.0),
        "ноль обязан сохраниться, а не стать пустым"
    );
}

/// Подзадача — тот же уровень планирования, что и задача, и правило на неё распространяется.
#[test]
fn a_subtask_without_an_estimate_is_not_claimed() {
    let (_dir, mut conn, project, epic) = fixture("subtask");
    let task = add(&mut conn, &project, Some(&epic), Some(1.0), "Задача");
    let subtask = add(&mut conn, &project, Some(&task), None, "Подзадача");

    let error = claim(&mut conn, &project, &subtask).expect_err("подзадача без оценки");
    assert_eq!(error.code(), "ESTIMATE_REQUIRED");
    assert!(
        error.to_string().contains("subtask"),
        "отказ называет вид узла: {error}"
    );
}

/// Эпик оценивается детьми, а не собой: своя оценка была бы вторым ответом на тот же вопрос.
#[test]
fn an_epic_needs_no_own_estimate() {
    let (_dir, mut conn, project, epic) = fixture("epic");
    claim(&mut conn, &project, &epic).expect("эпик берётся без своей оценки");
}

/// Micro — шаг короче часа; оценивать его отдельно нечего.
#[test]
fn a_micro_task_needs_no_estimate() {
    let (_dir, mut conn, project, epic) = fixture("micro");
    let task = add(&mut conn, &project, Some(&epic), Some(1.0), "Задача");
    let subtask = add(&mut conn, &project, Some(&task), Some(1.0), "Подзадача");
    let micro = add(&mut conn, &project, Some(&subtask), None, "Шаг");

    claim(&mut conn, &project, &micro).expect("micro без оценки");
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

/// Через CLI отказ выглядит так же, как через библиотеку: код, узел и готовая команда.
/// Затем та же команда действительно снимает отказ — подсказка проверена исполнением.
#[test]
fn the_cli_refusal_names_the_command_that_fixes_it() {
    let (dir, conn, _project, _epic) = fixture("cli");
    drop(conn);

    assert_eq!(run(&dir, &["add", "Задача", "--parent", "EST-1"]).0, 0);
    let (code, _stdout, stderr) = run(&dir, &["claim", "EST-1.1", "--holder", "agent"]);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("ESTIMATE_REQUIRED"), "{stderr}");
    assert!(
        stderr.contains("tasq set EST-1.1 --estimate"),
        "подсказка без команды: {stderr}"
    );

    assert_eq!(
        run(&dir, &["set", "EST-1.1", "--estimate", "2"]).0,
        0,
        "команда из подсказки обязана работать"
    );
    assert_eq!(run(&dir, &["claim", "EST-1.1", "--holder", "agent"]).0, 0);
}
