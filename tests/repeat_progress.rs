//! Повторное «я в работе» не требует аренды; переход в работу — требует.
//!
//! Дефект, ради которого этот файл: аренда взята из CLI, узел уже `in_progress`, а вызов через MCP
//! без токена отвечал `LEASE_REQUIRED`. Отказ читался как «через MCP статус двигать нельзя», и
//! работа шла мимо доски — доска пустела при живой работе. Повторное утверждение уже стоящего
//! статуса ничего не меняет и ничего не захватывает, поэтому аренда для него не нужна.
//!
//! Защита при этом остаётся: перейти в работу без аренды по-прежнему нельзя, и это второй тест.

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
    let dir = std::env::temp_dir().join(format!("tasq-repeat-progress-{tag}-{nanos}"));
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

fn show(dir: &Path, reference: &str) -> Value {
    let (code, stdout, stderr) = run(dir, &["--json", "show", reference]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    serde_json::from_str(&stdout).expect("node json")
}

/// Число записей журнала активности по узлу: повторный вызов не должен оставлять следа.
fn activity_rows(dir: &Path, node_id: i64) -> i64 {
    let db = dir.join(".tasq").join("tasq.db");
    let conn = rusqlite::Connection::open(&db).expect("база");
    conn.query_row(
        "SELECT count(*) FROM activity_log WHERE node_id = ?1",
        rusqlite::params![node_id],
        |row| row.get(0),
    )
    .expect("count")
}

/// Аренда из CLI сделана, узел уже в работе — повторный `in_progress` без токена проходит.
#[test]
fn repeating_in_progress_on_a_working_node_is_harmless() {
    let dir = temp_dir("repeat");
    assert_eq!(run(&dir, &["init", "--key", "RPT"]).0, 0);
    assert_eq!(run(&dir, &["add", "работа"]).0, 0);

    // Аренда взята «другим процессом» — это и есть случай из отчёта.
    let (code, stdout, stderr) = run(&dir, &["--json", "claim", "RPT-1"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let before = show(&dir, "RPT-1");
    assert_eq!(before["status"], "in_progress", "{before}");
    let rows_before = activity_rows(&dir, before["id"].as_i64().expect("id"));

    // Второе «я в работе» без токена: менять нечего, отказывать не за что.
    let (code, stdout, stderr) = run(&dir, &["set", "RPT-1", "--status", "in_progress"]);
    assert_eq!(code, 0, "повторный in_progress отказал: {stdout}{stderr}");

    let after = show(&dir, "RPT-1");
    assert_eq!(after["status"], "in_progress", "{after}");
    // Аренда на месте: повтор не снял её и не переоформил.
    assert!(
        after["lease_holder"].is_string(),
        "аренда пропала после повторного вызова: {after}"
    );
    assert_eq!(
        after["lease_expires_at"], before["lease_expires_at"],
        "срок аренды изменился от вызова, который ничего не менял"
    );
    // И следа в журнале нет: «ничего не произошло» — это отсутствие записи, а не запись об этом.
    assert_eq!(
        activity_rows(&dir, before["id"].as_i64().expect("id")),
        rows_before,
        "повторный вызов записался в журнал"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Защита не снята: узел в очереди без аренды в работу не переводится.
#[test]
fn moving_into_work_without_a_lease_is_still_refused() {
    let dir = temp_dir("refuse");
    assert_eq!(run(&dir, &["init", "--key", "RFU"]).0, 0);
    assert_eq!(run(&dir, &["add", "работа"]).0, 0);
    assert_eq!(run(&dir, &["set", "RFU-1", "--status", "backlog"]).0, 0);
    assert_eq!(run(&dir, &["set", "RFU-1", "--status", "planned"]).0, 0);

    let (code, stdout, stderr) = run(&dir, &["--json", "set", "RFU-1", "--status", "in_progress"]);
    assert_eq!(
        code, 1,
        "переход в работу без аренды прошёл: {stdout}{stderr}"
    );
    let error: Value = serde_json::from_str(&stdout).expect("error json");
    assert_eq!(error["error"]["code"], "LEASE_REQUIRED", "{stdout}");
    assert_eq!(show(&dir, "RFU-1")["status"], "planned");
    let _ = fs::remove_dir_all(&dir);
}
