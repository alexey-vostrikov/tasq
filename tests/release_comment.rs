//! Итог работы пишется тем же вызовом, что и закрытие.
//!
//! Отдельный `comment add` после `release` — два шага на одно событие, и между ними узел уже
//! закрыт: забытый или упавший второй вызов оставляет закрытую задачу без итога, а переоткрыть её
//! нечем. Комментарий пишется в транзакции закрытия, автором — держатель аренды.
//!
//! Проверяется и обратное: отказ по причине (незакрытые дети) не оставляет половины — комментария
//! без закрытия быть не должно, иначе журнал говорит «сделано», а узел открыт.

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
    let dir = std::env::temp_dir().join(format!("tasq-release-comment-{tag}-{nanos}"));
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

fn comments(dir: &Path, reference: &str) -> Vec<Value> {
    let (code, stdout, stderr) = run(dir, &["--json", "comment", "ls", reference]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    serde_json::from_str(&stdout).expect("comments json")
}

/// Комментарий при закрытии: один вызов, автор — держатель, узел закрыт.
#[test]
fn a_comment_is_written_with_the_close() {
    let dir = temp_dir("with");
    assert_eq!(run(&dir, &["init", "--key", "RCM"]).0, 0);
    assert_eq!(run(&dir, &["add", "работа"]).0, 0);
    let token = claim(&dir, "RCM-1");

    let (code, stdout, stderr) = run(
        &dir,
        &[
            "--json",
            "release",
            &token,
            "--outcome",
            "completed",
            "--comment",
            "сделано: запас прокрутки 4 строки, гейт 91",
        ],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    let node: Value = serde_json::from_str(&stdout).expect("node json");
    assert_eq!(node["status"], "done", "{stdout}");

    let written = comments(&dir, "RCM-1");
    assert_eq!(written.len(), 1, "комментарий не записан: {written:?}");
    assert_eq!(
        written[0]["content"], "сделано: запас прокрутки 4 строки, гейт 91",
        "{written:?}"
    );
    // Автор — держатель аренды, а не «-» и не пустая строка: иначе на вопрос «кто закрыл» отвечать
    // нечем.
    assert_eq!(
        written[0]["author"],
        node["lease_holder"].as_str().unwrap_or("cli").to_string(),
        "{written:?}"
    );
    assert_eq!(written[0]["author"], "cli", "{written:?}");
    let _ = fs::remove_dir_all(&dir);
}

/// Без комментария журнал не трогается: закрытие не обязано нести текст.
#[test]
fn a_close_without_a_comment_writes_nothing() {
    let dir = temp_dir("without");
    assert_eq!(run(&dir, &["init", "--key", "RCN"]).0, 0);
    assert_eq!(run(&dir, &["add", "работа"]).0, 0);
    let token = claim(&dir, "RCN-1");

    let (code, stdout, stderr) = run(
        &dir,
        &["--json", "release", &token, "--outcome", "completed"],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert!(
        comments(&dir, "RCN-1").is_empty(),
        "появился комментарий, которого не просили"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Пустой текст — не комментарий: строка из пробелов не должна попадать в журнал.
#[test]
fn an_empty_comment_is_refused() {
    let dir = temp_dir("empty");
    assert_eq!(run(&dir, &["init", "--key", "RCE"]).0, 0);
    assert_eq!(run(&dir, &["add", "работа"]).0, 0);
    let token = claim(&dir, "RCE-1");

    let (code, stdout, stderr) = run(&dir, &["--json", "release", &token, "--comment", "   "]);
    assert_eq!(code, 1, "пустой комментарий принят: {stdout}{stderr}");
    let error: Value = serde_json::from_str(&stdout).expect("error json");
    assert_eq!(error["error"]["code"], "INVALID_VALUE", "{stdout}");
    // Отказ до записи: узел в работе, комментариев нет.
    let (code, stdout, _) = run(&dir, &["--json", "show", "RCE-1"]);
    assert_eq!(code, 0);
    let node: Value = serde_json::from_str(&stdout).expect("node json");
    assert_eq!(node["status"], "in_progress", "{node}");
    assert!(comments(&dir, "RCE-1").is_empty(), "половина записана");
    let _ = fs::remove_dir_all(&dir);
}

/// Отказ по причине не оставляет комментария: журнал не говорит «сделано» над открытым узлом.
#[test]
fn a_refused_close_writes_no_comment() {
    let dir = temp_dir("refused");
    assert_eq!(run(&dir, &["init", "--key", "RCR"]).0, 0);
    // Отказ даёт не открытый ребёнок (закрытие с детьми разрешено намеренно: недоведённость
    // покажет вычисленный `incomplete`), а открытый блокер — ребро `blocks`.
    assert_eq!(run(&dir, &["add", "работа"]).0, 0);
    assert_eq!(run(&dir, &["add", "блокер"]).0, 0);
    // Аренда берётся ДО ребра: блокированный узел не захватывается (`NODE_BLOCKED`), а отказ
    // должен случиться на закрытии, а не на захвате.
    let token = claim(&dir, "RCR-1");
    let (code, stdout, stderr) = run(&dir, &["dep", "add", "RCR-1", "RCR-2"]);
    assert_eq!(code, 0, "{stdout}{stderr}");

    let (code, stdout, stderr) = run(
        &dir,
        &[
            "--json",
            "release",
            &token,
            "--outcome",
            "completed",
            "--comment",
            "закрываю работу",
        ],
    );
    assert_eq!(code, 1, "отказ не сработал: {stdout}{stderr}");
    assert!(
        comments(&dir, "RCR-1").is_empty(),
        "комментарий записан, хотя закрытие отказано"
    );
    let _ = fs::remove_dir_all(&dir);
}
