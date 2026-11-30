//! Пустая переменная окружения — это отсутствие значения, а не пустой ключ.
//!
//! `clap` с `env` не различает «переменной нет» и «переменная пустая»: во втором случае приходит
//! `Some("")`. Дальше пустая строка вела себя как названный проект, но по-разному в разных местах:
//! разрешение проекта её отбрасывало (`ls`, `show` работали), а путь аренды сравнивал напрямую и
//! отвечал `PROJECT_MISMATCH` с пустым именем в тексте. `export TASQ_PROJECT=` в скрипте даёт
//! ровно такую строку, поэтому проверяется именно она, а не выдуманное значение.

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
    let dir = std::env::temp_dir().join(format!("tasq-empty-env-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// Запуск с явно заданной переменной проекта: `None` — переменной нет, `Some("")` — она пустая.
fn run_with(dir: &Path, project: Option<&str>, args: &[&str]) -> (i32, String, String) {
    let mut command = Command::new(bin());
    command.current_dir(dir).env_remove("TASQ_PROJECT");
    // База, найденная поиском вверх от `/tmp`, сделала бы тест зависимым от чужого каталога:
    // переменная либо задана явно, либо указывает на базу этого теста.
    command.env_remove("TASQ_DB");
    if let Some(key) = project {
        command.env("TASQ_PROJECT", key);
    }
    let out = command.args(args).output().expect("run tasq");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
    run_with(dir, None, args)
}

/// Пустой `TASQ_PROJECT` не мешает закрыть аренду: раньше это был `PROJECT_MISMATCH`.
#[test]
fn an_empty_project_variable_closes_a_lease() {
    let dir = temp_dir("release");
    assert_eq!(run(&dir, &["init", "--key", "EMP"]).0, 0);
    assert_eq!(run(&dir, &["add", "проба"]).0, 0);

    let (code, stdout, stderr) = run(&dir, &["--json", "claim", "EMP-1"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let lease: Value = serde_json::from_str(&stdout).expect("lease json");
    let token = lease["token"].as_str().expect("token");

    // Собственно предмет: переменная есть, но пустая.
    let (code, stdout, stderr) = run_with(
        &dir,
        Some(""),
        &["--json", "release", token, "--outcome", "completed"],
    );
    assert_eq!(
        code, 0,
        "пустая переменная сломала закрытие: {stdout}{stderr}"
    );
    let node: Value = serde_json::from_str(&stdout).expect("node json");
    assert_eq!(node["status"], "done", "{stdout}");

    // Чтение той же пустой переменной тоже обязано работать — оно работало и до правки, и это
    // сравнение показывает, что теперь обе стороны видят одно и то же.
    let (code, stdout, stderr) = run_with(&dir, Some(""), &["--json", "ls"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let _ = fs::remove_dir_all(&dir);
}

/// Пробелы вокруг ключа снимаются: ключ проекта их не содержит, а чужой скрипт может их принести.
#[test]
fn an_untidy_project_variable_still_names_the_project() {
    let dir = temp_dir("trim");
    assert_eq!(run(&dir, &["init", "--key", "TRM"]).0, 0);
    assert_eq!(run(&dir, &["add", "проба"]).0, 0);

    let (code, stdout, stderr) = run_with(&dir, Some(" TRM "), &["--json", "ls"]);
    assert_eq!(code, 0, "ключ с пробелами не найдён: {stdout}{stderr}");
    let list: Value = serde_json::from_str(&stdout).expect("list json");
    let rows = list
        .as_array()
        .or_else(|| list["nodes"].as_array())
        .expect("строки");
    assert_eq!(rows.len(), 1, "{stdout}");
    let _ = fs::remove_dir_all(&dir);
}

// Пустой `TASQ_DB` сюда не относится: `clap` отказывает на нём сам, до разбора значения
// («a value is required for '--db <PATH>' but none was supplied», код 2). Отказ громкий и называет
// флаг, поэтому отдельной нормализации не нужно — в отличие от проекта, где пустая строка молча
// приезжала как названный ключ.
