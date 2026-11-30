//! `release` адресован работе, а не просто узлу.
//!
//! `release` пишет статус в том же вызове, поэтому без проверки он годился на две вещи, которых
//! делать не должен: закрыть узел в обход аренды (под живой арендой перевести в `backlog`, затем
//! «закрыть» — статус менялся, хотя работы не было) и подменить узел (токен от одного узла,
//! ссылка на другой). Обе проходят молча, потому что до отказа дело не доходило.
//!
//! Проверяется отказ и его граница: отказ не пишет ничего — ни статуса, ни попытки, ни журнала;
//! узел в работе закрывается по-прежнему.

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
    let dir = std::env::temp_dir().join(format!("tasq-release-progress-{tag}-{nanos}"));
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

fn status(dir: &Path, reference: &str) -> String {
    let (code, stdout, stderr) = run(dir, &["--json", "show", reference]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let node: Value = serde_json::from_str(&stdout).expect("node json");
    node["status"].as_str().expect("status").to_string()
}

/// Узел, выведенный из работы под живой арендой, закрыть нельзя — и отказ ничего не меняет.
#[test]
fn releasing_a_node_that_is_not_in_progress_is_refused() {
    let dir = temp_dir("refused");
    assert_eq!(run(&dir, &["init", "--key", "RPR"]).0, 0);
    assert_eq!(run(&dir, &["add", "работа"]).0, 0);
    let token = claim(&dir, "RPR-1");
    assert_eq!(status(&dir, "RPR-1"), "in_progress");

    // `backlog` разрешён из `in_progress` матрицей: состояние достижимо обычным ходом, без `--force`.
    assert_eq!(run(&dir, &["set", "RPR-1", "--status", "backlog"]).0, 0);
    assert_eq!(status(&dir, "RPR-1"), "backlog");

    let (code, stdout, stderr) = run(
        &dir,
        &["--json", "release", &token, "--outcome", "completed"],
    );
    assert_eq!(code, 1, "закрытие в обход прошло: {stdout}{stderr}");
    // `--json` печатает отказ в stdout, а не в stderr: отчёт и ошибка — один машинный поток.
    let error: Value = serde_json::from_str(&stdout).expect("error json");
    assert_eq!(error["error"]["code"], "NOT_IN_PROGRESS", "{stderr}");
    // Текст называет узел и его настоящий статус — иначе «отказано» читается как поломка.
    let message = error["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("RPR-1"), "{message}");
    assert!(message.contains("backlog"), "{message}");

    // Отказ до записи: статус на месте, аренда жива.
    assert_eq!(status(&dir, "RPR-1"), "backlog", "отказ изменил статус");
    let (code, stdout, stderr) = run(&dir, &["--json", "holders"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let holders: Value = serde_json::from_str(&stdout).expect("holders json");
    let text = holders.to_string();
    assert!(text.contains("RPR-1"), "аренда снята отказом: {text:.300}");
    let _ = fs::remove_dir_all(&dir);
}

/// Обычный путь не сломан: узел в работе закрывается тем же вызовом.
#[test]
fn releasing_a_node_in_progress_still_closes_it() {
    let dir = temp_dir("closed");
    assert_eq!(run(&dir, &["init", "--key", "RPO"]).0, 0);
    assert_eq!(run(&dir, &["add", "работа"]).0, 0);
    let token = claim(&dir, "RPO-1");

    let (code, stdout, stderr) = run(
        &dir,
        &["--json", "release", &token, "--outcome", "completed"],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    let node: Value = serde_json::from_str(&stdout).expect("node json");
    assert_eq!(node["status"], "done", "{stdout}");
    assert_eq!(node["progress_done"], 1.0, "{stdout}");
    assert!(node["lease_holder"].is_null(), "аренда не снята: {stdout}");
    let _ = fs::remove_dir_all(&dir);
}
