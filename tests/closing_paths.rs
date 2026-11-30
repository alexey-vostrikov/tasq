//! Два пути закрытия дают один результат.
//!
//! `set --status done` и `release --outcome completed` — это одно и то же событие «работа
//! закончена», записанное по-разному. Пока они расходились, первый оставлял попытку открытой: она
//! истекала через 12–33 минуты, и всё это время доска показывала аренду на закрытом узле,
//! `holders` называл держателя, а `stat` считал часы работы на сделанной задаче.
//!
//! Проверяется не «код 0 у обоих», а равенство снимка: статус, прогресс, аренда, причина
//! завершения попытки и причина перехода в истории. Расхождение в любом из них — тот же дефект
//! обратно, просто менее заметный.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tasq")
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-close-paths-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .current_dir(dir)
        .env_remove("TASQ_PROJECT")
        .env_remove("TASQ_DB")
        .args(args)
        .output()
        .expect("run tasq");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn claim(dir: &Path, reference: &str) -> String {
    let (code, stdout, stderr) = run(dir, &["--json", "claim", reference]);
    assert_eq!(code, 0, "{reference}: {stdout}{stderr}");
    let lease: Value = serde_json::from_str(&stdout).expect("lease json");
    lease["token"].as_str().expect("token").to_string()
}

fn show(dir: &Path, reference: &str) -> Value {
    let (code, stdout, stderr) = run(dir, &["--json", "show", reference]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    serde_json::from_str(&stdout).expect("node json")
}

/// Что осталось в базе про попытки этого узла: исход и время закрытия.
fn attempts(dir: &Path, node_id: i64) -> Vec<(String, bool)> {
    let db = dir.join(".tasq").join("tasq.db");
    let conn = rusqlite::Connection::open(&db).expect("база");
    let mut stmt = conn
        .prepare("SELECT COALESCE(end_reason, '-'), ended_at IS NOT NULL FROM attempts WHERE node_id = ?1 ORDER BY id")
        .expect("stmt");
    let rows = stmt
        .query_map(rusqlite::params![node_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })
        .expect("rows");
    rows.map(|row| row.expect("row")).collect()
}

/// Причина последнего перехода в историю статусов.
fn last_cause(dir: &Path, node_id: i64) -> String {
    let db = dir.join(".tasq").join("tasq.db");
    let conn = rusqlite::Connection::open(&db).expect("база");
    conn.query_row(
        "SELECT cause FROM node_status_history WHERE node_id = ?1 ORDER BY id DESC LIMIT 1",
        rusqlite::params![node_id],
        |row| row.get::<_, String>(0),
    )
    .expect("cause")
}

/// Оба пути оставляют одинаковый снимок узла и одинаковую причину завершения.
#[test]
fn both_closing_paths_leave_the_same_state() {
    let dir = temp_dir("same");
    assert_eq!(run(&dir, &["init", "--key", "CLS"]).0, 0);
    assert_eq!(run(&dir, &["add", "через set"]).0, 0);
    assert_eq!(run(&dir, &["add", "через release"]).0, 0);

    let by_set = claim(&dir, "CLS-1");
    let _ = by_set;
    let token = claim(&dir, "CLS-2");

    // Путь первый: `set --status done` под живой арендой.
    assert_eq!(run(&dir, &["set", "CLS-1", "--status", "done"]).0, 0);
    // Путь второй: `release --outcome completed`.
    let (code, stdout, stderr) = run(
        &dir,
        &["--json", "release", &token, "--outcome", "completed"],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");

    let first = show(&dir, "CLS-1");
    let second = show(&dir, "CLS-2");
    assert_eq!(first["status"], "done", "{first}");
    assert_eq!(second["status"], "done", "{second}");
    assert_eq!(
        first["progress_done"], second["progress_done"],
        "прогресс разошёлся: {first} / {second}"
    );
    assert!(
        first["lease_holder"].is_null(),
        "аренда жива после `set done`: {first}"
    );
    assert!(
        second["lease_holder"].is_null(),
        "аренда жива после `release`: {second}"
    );

    // Попытка закрыта в обоих случаях — и той же причиной. Открытая попытка на закрытом узле и
    // была дефектом: она истекала позже и превращалась в `expired`.
    let first_attempts = attempts(&dir, first["id"].as_i64().expect("id"));
    let second_attempts = attempts(&dir, second["id"].as_i64().expect("id"));
    assert_eq!(
        first_attempts,
        vec![("completed".to_string(), true)],
        "попытка после `set done` не закрыта"
    );
    assert_eq!(
        second_attempts,
        vec![("completed".to_string(), true)],
        "попытка после `release` не закрыта"
    );
    assert_eq!(
        last_cause(&dir, first["id"].as_i64().expect("id")),
        last_cause(&dir, second["id"].as_i64().expect("id")),
        "причина перехода в истории разошлась"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// После закрытия аренды нет, и второй `release` тем же токеном уже нечего закрывать.
#[test]
fn a_closed_attempt_cannot_be_released_twice() {
    let dir = temp_dir("twice");
    assert_eq!(run(&dir, &["init", "--key", "TWS"]).0, 0);
    assert_eq!(run(&dir, &["add", "работа"]).0, 0);
    let token = claim(&dir, "TWS-1");

    assert_eq!(run(&dir, &["set", "TWS-1", "--status", "done"]).0, 0);
    let (code, stdout, stderr) = run(
        &dir,
        &["--json", "release", &token, "--outcome", "completed"],
    );
    assert_eq!(code, 1, "второе закрытие прошло: {stdout}{stderr}");
    // Попытка уже закрыта — это `NOT_YOUR_ATTEMPT`, а не мнимый успех.
    let error: Value = serde_json::from_str(&stdout).expect("error json");
    assert_eq!(error["error"]["code"], "NOT_YOUR_ATTEMPT", "{stdout}");
    assert_eq!(show(&dir, "TWS-1")["status"], "done");
    let _ = fs::remove_dir_all(&dir);
}

/// Закрытие узла, который в работе не был, остаётся ручным переходом и ничего не ломает.
#[test]
fn closing_a_node_without_a_lease_stays_manual() {
    let dir = temp_dir("manual");
    assert_eq!(run(&dir, &["init", "--key", "MNL"]).0, 0);
    assert_eq!(run(&dir, &["add", "идея"]).0, 0);
    // Из `idea` в `done` перехода нет, а у эпика очередь — `planned`: именно оттуда работу можно
    // закрыть, не беря аренды (так закрывают эпик, который так и не взяли).
    assert_eq!(run(&dir, &["set", "MNL-1", "--status", "backlog"]).0, 0);
    assert_eq!(run(&dir, &["set", "MNL-1", "--status", "planned"]).0, 0);
    assert_eq!(run(&dir, &["set", "MNL-1", "--status", "done"]).0, 0);
    let node = show(&dir, "MNL-1");
    assert_eq!(node["status"], "done", "{node}");
    assert!(node["lease_holder"].is_null(), "{node}");
    assert_eq!(last_cause(&dir, node["id"].as_i64().expect("id")), "manual");
    let _ = fs::remove_dir_all(&dir);
}
