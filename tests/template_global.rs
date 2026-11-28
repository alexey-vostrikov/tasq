//! Общий шаблон — одна запись на имя: сохранение правит, а не добавляет.
//!
//! Дефект, ради которого этот набор: `UNIQUE(project_id, name)` в SQLite не действует, когда
//! `project_id IS NULL` (`NULL` не равен `NULL`). Четыре сохранения общего шаблона превратили 12
//! записей в 16, а чтение брало первую — правка выглядела успешной и не меняла ничего. Снаружи
//! это ошибка не «дубли в таблице», а «правка шаблона не применилась», и искать её в шаблонах
//! никто не станет.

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
    let dir = std::env::temp_dir().join(format!("tasq-global-template-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .current_dir(dir)
        // Окружение не должно подменять проект: проверка идёт на базе с двумя проектами.
        .env_remove("TASQ_PROJECT")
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
    let (code, _, stderr) = run(&dir, &["init", "--key", "GLOB"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["create", "project", "OTHER"]);
    assert_eq!(code, 0, "{stderr}");
    dir
}

/// Общий шаблон сохраняется дважды — запись одна, содержимое новое.
#[test]
fn saving_a_global_template_twice_keeps_one_row() {
    let dir = seeded("twice");
    let first = r#"{"nodes":[{"title":"Первый {who}"}]}"#;
    let second = r#"{"nodes":[{"title":"Второй {who}","due_in_days":7}]}"#;

    for tree in [first, second] {
        let (code, stdout, stderr) = run(
            &dir,
            &["template", "save", "shared", "--tree", tree, "--global"],
        );
        assert_eq!(code, 0, "{stdout}{stderr}");
    }

    let (code, stdout, stderr) = run(&dir, &["--json", "template", "show", "shared"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let shown: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(
        shown["tree"]["nodes"][0]["title"],
        serde_json::json!("Второй {who}"),
        "показан старый шаблон: {shown}"
    );
    assert_eq!(
        shown["tree"]["nodes"][0]["due_in_days"],
        serde_json::json!(7)
    );

    // Список не должен показывать два «shared» — именно так дефект и был замечен.
    let (code, stdout, stderr) = run(&dir, &["template", "ls"]);
    assert_eq!(code, 0, "{stderr}");
    let count = stdout
        .lines()
        .filter(|line| line.contains("shared"))
        .count();
    assert_eq!(count, 1, "шаблон задвоился:\n{stdout}");
}

/// Общий шаблон виден в любом проекте: он запись процесса, а не данные проекта.
#[test]
fn a_global_template_is_visible_in_every_project() {
    let dir = seeded("both");
    let tree = r#"{"nodes":[{"title":"Общий"}]}"#;
    let (code, _, stderr) = run(
        &dir,
        &["template", "save", "shared", "--tree", tree, "--global"],
    );
    assert_eq!(code, 0, "{stderr}");

    for project in ["GLOB", "OTHER"] {
        let (code, stdout, stderr) = run(&dir, &["--project", project, "template", "ls"]);
        assert_eq!(code, 0, "{stderr}");
        assert!(
            stdout.contains("shared"),
            "в проекте {project} общий шаблон не виден:\n{stdout}"
        );
    }
}

/// Шаблон проекта с тем же именем перекрывает общий — и перекрывает по содержимому.
#[test]
fn a_project_template_overrides_the_global_one() {
    let dir = seeded("override");
    let global = r#"{"nodes":[{"title":"Из общего"}]}"#;
    let local = r#"{"nodes":[{"title":"Из проекта"}]}"#;
    assert_eq!(
        run(
            &dir,
            &["template", "save", "shared", "--tree", global, "--global"]
        )
        .0,
        0
    );
    assert_eq!(
        run(
            &dir,
            &[
                "--project",
                "OTHER",
                "template",
                "save",
                "shared",
                "--tree",
                local
            ]
        )
        .0,
        0
    );

    let (code, stdout, stderr) = run(
        &dir,
        &["--project", "OTHER", "--json", "template", "show", "shared"],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    let shown: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(
        shown["tree"]["nodes"][0]["title"],
        serde_json::json!("Из проекта")
    );

    // В другом проекте остаётся общий: переопределение не протекает.
    let (code, stdout, stderr) = run(
        &dir,
        &["--project", "GLOB", "--json", "template", "show", "shared"],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    let shown: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(
        shown["tree"]["nodes"][0]["title"],
        serde_json::json!("Из общего")
    );
}
