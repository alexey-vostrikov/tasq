//! Прогноз по вехе: дата у корневого эпика, остаток по оценкам, скорость по факту.
//!
//! Причина отдельного файла. Срок на задаче — данные, которых не будет: `due_date` стоял у 0
//! из 499 узлов при трёх входах. Дата нужна одна на веху, а «успеем ли» — это остаток работы,
//! делённый на фактическую пропускную способность.
//!
//! Главное здесь — не формула, а честность деградации: без оценок прогноза нет, и вместо него
//! печатается доля неоценённого. Прогноз, посчитанный по половине работы, хуже отсутствующего.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;

use tasq::db;
use tasq::lease::{self, ClaimRequest, Outcome};
use tasq::node::{self, NewNode};
use tasq::project::{self, Project};
use tasq::risk;

fn fixture(tag: &str) -> (PathBuf, Connection, Project) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir: PathBuf = std::env::temp_dir().join(format!("tasq-ms-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    let outcome = db::init(&dir, "MS", "вехи").expect("init");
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
    due: Option<&str>,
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
            due_date: due,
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

/// Закрывает узел тем же путём, что человек: взять и завершить.
fn close(conn: &mut Connection, project: &Project, dot_id: &str) {
    let held = lease::claim(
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
    .expect("claim");
    lease::release(
        conn,
        project,
        &held.token,
        Outcome::Completed,
        None,
        None,
        false,
    )
    .expect("release");
}

/// Веха без срока не считается вехой: дата — то, ради чего прогноз и нужен.
#[test]
fn an_epic_without_a_due_date_is_not_a_milestone() {
    let (_dir, mut conn, project) = fixture("nodue");
    add(&mut conn, &project, None, "Эпик без даты", None, None);

    let found = risk::milestones(&conn, &project, 30).expect("milestones");
    assert!(found.is_empty(), "{found:?}");
}

/// Остаток считается по открытым листьям, а не по всему поддереву.
#[test]
fn only_open_leaves_make_up_the_remainder() {
    let (_dir, mut conn, project) = fixture("remainder");
    let epic = add(&mut conn, &project, None, "Веха", None, Some("2030-01-01"));
    let done = add(
        &mut conn,
        &project,
        Some(&epic),
        "Сделана",
        Some(10.0),
        None,
    );
    add(&mut conn, &project, Some(&epic), "Открыта", Some(4.0), None);
    close(&mut conn, &project, &done);

    let found = risk::milestones(&conn, &project, 30).expect("milestones");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].open_nodes, 1, "закрытая работа не в остатке");
    assert_eq!(
        found[0].open_hours,
        Some(4.0),
        "остаток — только открытый лист"
    );
}

/// Без оценок прогноза нет, и это сказано словами: доля неоценённого названа.
#[test]
fn without_estimates_there_is_no_forecast_only_a_share() {
    let (_dir, mut conn, project) = fixture("noest");
    let epic = add(&mut conn, &project, None, "Веха", None, Some("2030-01-01"));
    add(&mut conn, &project, Some(&epic), "Без оценки", None, None);

    let found = risk::milestones(&conn, &project, 30).expect("milestones");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].open_hours, None, "неоценённое — не ноль часов");
    assert_eq!(found[0].forecast_day, None, "прогноза быть не может");
    assert_eq!(found[0].unestimated_share, Some(1.0));
    let why = found[0].why_no_forecast.as_deref().unwrap_or_default();
    assert!(why.contains("no open leaf"), "{why}");
    assert!(why.contains("--estimate"), "причина без команды: {why}");
}

/// Без закрытий скорость не измерена — и об этом тоже словами, а не нулём.
#[test]
fn without_closures_the_throughput_is_unmeasured() {
    let (_dir, mut conn, project) = fixture("norate");
    let epic = add(&mut conn, &project, None, "Веха", None, Some("2030-01-01"));
    add(&mut conn, &project, Some(&epic), "Оценена", Some(4.0), None);

    let found = risk::milestones(&conn, &project, 30).expect("milestones");
    assert_eq!(found[0].open_hours, Some(4.0), "остаток известен");
    assert_eq!(found[0].throughput_hours_per_day, None);
    assert_eq!(found[0].forecast_day, None);
    let why = found[0].why_no_forecast.as_deref().unwrap_or_default();
    assert!(why.contains("throughput is unmeasured"), "{why}");
}

/// Оценки есть, скорость есть — прогноз считается и сравнивается со сроком.
#[test]
fn with_estimates_and_closures_the_forecast_is_a_date() {
    let (_dir, mut conn, project) = fixture("forecast");
    let epic = add(&mut conn, &project, None, "Веха", None, Some("2030-01-01"));
    let first = add(&mut conn, &project, Some(&epic), "Первая", Some(3.0), None);
    add(&mut conn, &project, Some(&epic), "Остаток", Some(6.0), None);
    close(&mut conn, &project, &first);

    let found = risk::milestones(&conn, &project, 30).expect("milestones");
    assert_eq!(found[0].open_hours, Some(6.0), "остаток — вторая задача");
    let rate = found[0]
        .throughput_hours_per_day
        .expect("скорость измерена: одна задача на 3 ч за окно");
    assert!(rate > 0.0, "{rate}");
    let day = found[0].forecast_day.as_deref().expect("прогноз есть");
    assert!(day > "2026", "прогноз в будущем: {day}");
    assert!(
        found[0].days_late.is_some(),
        "прогноз без сравнения со сроком бесполезен"
    );

    // Прогноз обязан быть позже сегодняшнего дня: остаток положительный.
    assert!(day >= "2026-12-07", "{day}");
}

/// Веха без открытой работы: прогноза нет, и причина названа — «делать нечего».
///
/// Отдельно от «всё закрыто»: эпик не закрывается сам от закрытия детей, поэтому он остаётся
/// в списке — но с нулём открытых узлов и честной причиной, а не с выдуманной датой.
#[test]
fn a_milestone_with_nothing_open_says_so_instead_of_forecasting() {
    let (_dir, mut conn, project) = fixture("done");
    let epic = add(&mut conn, &project, None, "Веха", None, Some("2030-01-01"));
    let only = add(
        &mut conn,
        &project,
        Some(&epic),
        "Единственная",
        Some(2.0),
        None,
    );
    close(&mut conn, &project, &only);

    let found = risk::milestones(&conn, &project, 30).expect("milestones");
    assert_eq!(found.len(), 1, "эпик не закрывается сам: {found:?}");
    assert_eq!(found[0].open_nodes, 0, "открытой работы нет");
    assert_eq!(found[0].open_hours, Some(0.0), "ноль часов здесь настоящий");
    assert_eq!(found[0].forecast_day, None, "прогноза нет");
    let why = found[0].why_no_forecast.as_deref().unwrap_or_default();
    assert!(why.contains("nothing is open"), "{why}");
}

/// Окно замера — параметр, и отрицательное отвергается.
#[test]
fn a_non_positive_window_is_refused() {
    let (_dir, conn, project) = fixture("window");
    let error = risk::milestones(&conn, &project, 0).expect_err("окно 0");
    assert_eq!(error.code(), "INVALID_VALUE");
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

/// Отчёт без вех говорит словами, куда ставить дату.
#[test]
fn a_project_without_milestones_says_where_the_date_belongs() {
    let (dir, conn, _project) = fixture("none");
    drop(conn);
    assert_eq!(run(&dir, &["add", "Эпик"]).0, 0);

    let (code, stdout, stderr) = run(&dir, &["risk"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("milestones: none"),
        "молчание про отсутствие вех: {stdout}"
    );
    assert!(
        stdout.contains("not on every task"),
        "не сказано, куда ставить дату: {stdout}"
    );
}

/// Веха со сроком и прогнозом печатается с остатком, сроком и скоростью.
#[test]
fn a_milestone_is_printed_with_its_forecast() {
    let (dir, mut conn, project) = fixture("print");
    let epic = add(
        &mut conn,
        &project,
        None,
        "Веха RRL",
        None,
        Some("2030-01-01"),
    );
    let first = add(&mut conn, &project, Some(&epic), "Первая", Some(4.0), None);
    add(&mut conn, &project, Some(&epic), "Остаток", Some(8.0), None);
    close(&mut conn, &project, &first);
    drop(conn);

    let (code, stdout, stderr) = run(&dir, &["risk"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("milestones (1)"), "{stdout}");
    assert!(stdout.contains("open 1 node(s)"), "{stdout}");
    assert!(stdout.contains("2030-01-01"), "{stdout}");
    assert!(
        stdout.contains("forecast 20"),
        "прогноз не напечатан: {stdout}"
    );
    assert!(stdout.contains("on time"), "{stdout}");
}
