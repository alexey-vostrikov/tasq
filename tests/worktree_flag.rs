//! `--worktree` в CLI: что пишется, что снимается и где флаг отказывает.
//!
//! Причина отдельного файла. Поле `worktree` появилось в схеме v14, но у флага без значения
//! был мягкий фолбэк: вне репозитория он молча писал пустую строку, а пустая строка в базе
//! значит «не задано». Человек ставил флаг и не получал ничего — ровно та же история, что у
//! `branch`, у которого ноль заполнений на 356 узлов. Теперь флаг без значения отказывает,
//! называя себя, а снять путь можно явно: `--worktree ""`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tasq")
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-wt-{tag}-{nanos}"));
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

fn init(dir: &Path) {
    assert_eq!(run(dir, &["init", "--key", "WT"]).0, 0);
}

/// `git init`: репозиторий без коммитов достаточен — `rev-parse --show-toplevel` работает и так.
fn git_init(dir: &Path) -> bool {
    Command::new("git")
        .current_dir(dir)
        .args(["init", "--quiet"])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn worktree_of(dir: &Path, reference: &str) -> Option<String> {
    let (code, stdout, stderr) = run(dir, &["--json", "show", reference]);
    assert_eq!(code, 0, "{stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    value["worktree"].as_str().map(str::to_string)
}

/// `add --worktree PATH` пишет путь при создании — иначе поле приходилось бы ставить вторым
/// вызовом, а «сначала завести, потом поправить» не делает никто.
#[test]
fn add_writes_the_worktree_it_was_given() {
    let dir = temp_dir("add-path");
    init(&dir);
    let (code, _stdout, stderr) = run(&dir, &["add", "Узел", "--worktree", "/srv/wt-42"]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(worktree_of(&dir, "WT-1").as_deref(), Some("/srv/wt-42"));
}

/// Без значения внутри репозитория — корень этого репозитория: путь, который человек и имеет
/// в виду, когда пишет флаг без аргумента.
#[test]
fn add_without_a_value_takes_the_repository_root() {
    let dir = temp_dir("add-root");
    if !git_init(&dir) {
        eprintln!("git недоступен — проверка корня репозитория пропущена");
        return;
    }
    init(&dir);
    let (code, _stdout, stderr) = run(&dir, &["add", "Узел", "--worktree"]);
    assert_eq!(code, 0, "{stderr}");

    let stored = worktree_of(&dir, "WT-1").expect("путь записан");
    let root = fs::canonicalize(&dir).expect("канон");
    assert_eq!(
        fs::canonicalize(&stored).expect("путь существует"),
        root,
        "записан не корень репозитория: {stored}"
    );
}

/// Вне репозитория флаг без значения отказывает и называет себя.
#[test]
fn add_without_a_value_outside_a_repository_refuses() {
    let dir = temp_dir("add-refuse");
    init(&dir);
    let (code, _stdout, stderr) = run(&dir, &["add", "Узел", "--worktree"]);
    assert_eq!(code, 1, "мягкий фолбэк вместо отказа: {stderr}");
    assert!(
        stderr.contains("INVALID_VALUE") && stderr.contains("worktree"),
        "отказ не называет поле: {stderr}"
    );
    assert!(
        stderr.contains("--worktree"),
        "отказ не называет флаг и способ снять путь: {stderr}"
    );
    // Ничего не создано: отказ на входе, а не после записи.
    assert_eq!(run(&dir, &["--json", "show", "WT-1"]).0, 1);
}

/// `set --worktree` без значения вне репозитория отказывает так же: правило одно на оба входа.
#[test]
fn set_without_a_value_outside_a_repository_refuses() {
    let dir = temp_dir("set-refuse");
    init(&dir);
    assert_eq!(run(&dir, &["add", "Узел"]).0, 0);

    let (code, _stdout, stderr) = run(&dir, &["set", "WT-1", "--worktree"]);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("worktree"), "{stderr}");
    assert_eq!(
        worktree_of(&dir, "WT-1"),
        None,
        "отказ не должен ничего записывать"
    );
}

/// Пустая строка — явный способ снять путь, и он работает там, где флаг без значения отказал бы.
#[test]
fn an_empty_value_clears_the_path() {
    let dir = temp_dir("clear");
    init(&dir);
    assert_eq!(run(&dir, &["add", "Узел", "--worktree", "/srv/wt-1"]).0, 0);
    assert_eq!(worktree_of(&dir, "WT-1").as_deref(), Some("/srv/wt-1"));

    let (code, _stdout, stderr) = run(&dir, &["set", "WT-1", "--worktree", ""]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(worktree_of(&dir, "WT-1"), None, "путь не снят");
}

/// Без флага поле не трогается: правка заголовка не должна стирать путь.
#[test]
fn a_change_without_the_flag_keeps_the_path() {
    let dir = temp_dir("keep");
    init(&dir);
    assert_eq!(run(&dir, &["add", "Узел", "--worktree", "/srv/wt-9"]).0, 0);
    assert_eq!(run(&dir, &["set", "WT-1", "--title", "Новое имя"]).0, 0);
    assert_eq!(
        worktree_of(&dir, "WT-1").as_deref(),
        Some("/srv/wt-9"),
        "путь потерян при правке другого поля"
    );
}
