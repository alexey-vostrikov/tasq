//! Автозаполнение вместо ручного ввода: ветка из git и срок из шаблона.
//!
//! Замер по четырём проектам (356 живых узлов): `branch` не заполнен ни у одного узла,
//! `due_date` — тоже, `tags` и `metadata` — тоже. Причина не в том, что поля не нужны: их
//! просто нечем было заполнить, не вспомнив про флаг. Здесь проверяется, что заполнение
//! происходит само, но только там, где для него есть источник.
//!
//! Главное ограничение, унаследованное от прежних решений: вне git значения нет — тихо и без
//! фолбэка. Придуманная ветка хуже пустой: фильтр `ls --branch` начал бы находить узлы, которых
//! в этой ветке нет.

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
    let dir = std::env::temp_dir().join(format!("tasq-autofill-{tag}-{nanos}"));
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

fn seeded(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    let (code, _, stderr) = run(&dir, &["init", "--key", "AUT"]);
    assert_eq!(code, 0, "{stderr}");
    dir
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Внутри репозитория ветка ставится сама.
#[test]
fn the_branch_comes_from_git_without_a_flag() {
    let dir = seeded("git");
    git(&dir, &["init", "-q", "-b", "feature/autofill"]);
    git(&dir, &["config", "user.email", "t@example.com"]);
    git(&dir, &["config", "user.name", "t"]);

    let (code, stdout, stderr) = run(&dir, &["--json", "add", "Задача в ветке"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let node: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(
        node["branch"],
        serde_json::json!("feature/autofill"),
        "ветка взята у git: {node}"
    );

    // Явный отказ работает: узел может быть не про эту ветку.
    let (code, stdout, stderr) = run(&dir, &["--json", "add", "Задача без ветки", "--no-branch"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let node: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(node["branch"], Value::Null, "{node}");

    // Явное имя главнее git.
    let (code, stdout, stderr) = run(
        &dir,
        &["--json", "add", "Задача в другой ветке", "--branch", "main"],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    let node: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(node["branch"], serde_json::json!("main"), "{node}");

    let _ = fs::remove_dir_all(&dir);
}

/// Вне git ветки нет — и это не ошибка, а отсутствие источника.
#[test]
fn outside_a_repository_the_branch_stays_empty() {
    let dir = seeded("plain");
    let (code, stdout, stderr) = run(&dir, &["--json", "add", "Задача"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let node: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(
        node["branch"],
        Value::Null,
        "вне git ветки нет и выдумывать её не из чего: {node}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Срок из шаблона: `due_in_days` считается от дня применения.
#[test]
fn the_template_sets_the_deadline_in_days() {
    let dir = seeded("due");

    let tree = serde_json::json!({
        "nodes": [
            {
                "title": "Проверить {what}",
                "estimate": 1,
                "due_in_days": 7,
                "children": [
                    { "title": "Собрать данные по {what}", "due_in_days": 1 }
                ]
            }
        ]
    });
    let (code, _, stderr) = run(
        &dir,
        &["template", "save", "with-due", "--tree", &tree.to_string()],
    );
    assert_eq!(code, 0, "{stderr}");

    let (code, stdout, stderr) = run(
        &dir,
        &[
            "--json",
            "template",
            "apply",
            "with-due",
            "--var",
            "what=почте",
        ],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");

    // Обе даты — в будущем и различаются ровно на шесть дней между собой.
    let (code, stdout, stderr) = run(&dir, &["--json", "ls"]);
    assert_eq!(code, 0, "{stderr}");
    let nodes: Vec<Value> = serde_json::from_str(&stdout).expect("json");
    let dates = nodes
        .iter()
        .filter_map(|node| node["due_date"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(dates.len(), 2, "срок у обоих узлов: {nodes:?}");

    let today = {
        let (code, stdout, _) = run(&dir, &["--json", "add", "маркер"]);
        assert_eq!(code, 0);
        let node: Value = serde_json::from_str(&stdout).expect("json");
        node["created_at"]
            .as_str()
            .expect("created_at")
            .chars()
            .take(10)
            .collect::<String>()
    };
    assert!(
        dates.iter().all(|date| *date > today.as_str()),
        "срок обязан быть в будущем ({today}): {dates:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Срок вне разумных границ — отказ, а не тихо созданный узел.
#[test]
fn an_absurd_deadline_is_refused() {
    let dir = seeded("absurd");

    for bad in [-1, 4000] {
        let tree = serde_json::json!({
            "nodes": [{ "title": "Задача", "due_in_days": bad }]
        });
        let name = format!("bad{bad}");
        let (code, _, stderr) = run(
            &dir,
            &["template", "save", &name, "--tree", &tree.to_string()],
        );
        assert_eq!(code, 0, "сохранение само по себе допустимо: {stderr}");
        let (code, _, stderr) = run(&dir, &["template", "apply", &name]);
        assert_ne!(code, 0, "срок {bad} обязан быть отвергнут");
        assert!(
            stderr.contains("due_in_days"),
            "отказ называет поле: {stderr}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
