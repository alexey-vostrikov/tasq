//! `tasq lint`: проверка разметки до записи.
//!
//! Проверяется через бинарник, а не через библиотеку: команда нужна агенту именно как процесс —
//! код возврата 1 и построчный отчёт, — и библиотечный тест этого не показывает.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tasq")
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-lint-{tag}-{nanos}"));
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

#[test]
fn clean_text_exits_zero() {
    let dir = temp_dir("clean");
    run(&dir, &["init", "--key", "LNT", "--name", "линт"]);
    let (code, stdout, stderr) = run(
        &dir,
        &["lint", "--text", "# Итог\n\nобычный абзац с `кодом`"],
    );
    assert_eq!(code, 0, "код {code}: {stdout}{stderr}");
    assert!(stdout.contains("чистая"), "{stdout}");
}

#[test]
fn a_finding_names_its_line_its_rule_and_exits_one() {
    let dir = temp_dir("finding");
    run(&dir, &["init", "--key", "LNT", "--name", "линт"]);
    let (code, stdout, _) = run(
        &dir,
        &["lint", "--text", "| a | b |\n|---|---|\n| 1 | 2 | 3 |"],
    );
    assert_eq!(code, 1, "замечание не дало код 1: {stdout}");
    assert!(stdout.contains("строка 3"), "{stdout}");
    assert!(stdout.contains("table-columns"), "{stdout}");
}

/// Адресом считается только адрес проекта этой базы: имя стандарта в тексте — не ссылка.
#[test]
fn a_name_of_a_standard_is_not_a_reference() {
    let dir = temp_dir("standard");
    run(&dir, &["init", "--key", "LNT", "--name", "линт"]);
    let (code, stdout, _) = run(
        &dir,
        &[
            "lint",
            "--text",
            "сравни UTF-16, SHA-1 и AES-256, а также P-256",
        ],
    );
    assert_eq!(code, 0, "имена стандартов приняты за адреса: {stdout}");
}

/// Ссылка проверяется по базе: адрес, которого нет, — это опечатка.
#[test]
fn a_node_reference_is_checked_against_the_database() {
    let dir = temp_dir("ref");
    run(&dir, &["init", "--key", "LNT", "--name", "линт"]);
    let (code, stdout, _) = run(&dir, &["lint", "--text", "см. LNT-99"]);
    assert_eq!(code, 1, "{stdout}");
    assert!(stdout.contains("dangling-reference"), "{stdout}");

    run(&dir, &["add", "первый узел"]);
    let (code, stdout, _) = run(&dir, &["lint", "--text", "см. LNT-1"]);
    assert_eq!(code, 0, "существующий адрес дал замечание: {stdout}");
}

/// Текст приходит и на stdin: агенту проще отдать проверяемый текст, чем возиться с кавычками.
#[test]
fn text_can_come_from_stdin() {
    let dir = temp_dir("stdin");
    run(&dir, &["init", "--key", "LNT", "--name", "линт"]);
    let mut child = Command::new(bin())
        .current_dir(&dir)
        .args(["lint"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn");
    {
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all("тут `палка без пары".as_bytes())
            .expect("write");
    }
    let out = child.wait_with_output().expect("lint");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("odd-backticks"), "{stdout}");
}

/// JSON для агента: массив замечаний и их число.
#[test]
fn the_json_answer_has_the_findings() {
    let dir = temp_dir("json");
    run(&dir, &["init", "--key", "LNT", "--name", "линт"]);
    let (code, stdout, _) = run(&dir, &["--json", "lint", "--text", "строка \n"]);
    assert_eq!(code, 1, "{stdout}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(parsed["count"], 1, "{stdout}");
    assert_eq!(parsed["findings"][0]["rule"], "trailing-space", "{stdout}");
}

/// Описание узла проверяется по ссылке: `tasq lint RRL-1` читает то, что записано в базе.
#[test]
fn a_node_description_is_linted_by_reference() {
    let dir = temp_dir("ref-desc");
    run(&dir, &["init", "--key", "LNT", "--name", "линт"]);
    run(
        &dir,
        &[
            "add",
            "узел с плохим текстом",
            "--desc",
            "| a | b |\n|---|---|\n| 1 |",
        ],
    );
    let (code, stdout, _) = run(&dir, &["lint", "LNT-1"]);
    assert_eq!(code, 1, "{stdout}");
    assert!(stdout.contains("table-columns"), "{stdout}");
}
