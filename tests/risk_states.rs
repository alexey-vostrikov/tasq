//! `risk`: три состояния вместо одного.
//!
//! Отчёт отвечал «no node is behind its own deadline» и когда всё было в срок, и когда сроков не было
//! ни у кого — на живой базе второе выдавалось за первое (due_date пуст во всех 343 узлах). Ложная
//! зелень хуже отсутствия отчёта, потому что её принимают за сигнал. Здесь закреплены все три
//! состояния: нечего проверять, проверено и чисто, проверено и есть отстающие.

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
    let dir = std::env::temp_dir().join(format!("tasq-risk-{tag}-{nanos}"));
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
    let (code, _, stderr) = run(dir, &["init", "--key", "RISK"]);
    assert_eq!(code, 0, "{stderr}");
}

fn risk_json(dir: &Path) -> Value {
    let (code, stdout, stderr) = run(dir, &["--json", "risk"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    serde_json::from_str(&stdout).expect("json")
}

/// Сроков нет — отчёт обязан сказать, что ничего не проверено, и подсказать, что делать.
#[test]
fn without_deadlines_the_report_says_it_checked_nothing() {
    let dir = temp_dir("none");
    init(&dir);
    run(&dir, &["add", "Эпик без срока"]);
    run(&dir, &["add", "Задача без срока", "--parent", "RISK-1"]);

    let (code, stdout, stderr) = run(&dir, &["risk"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("nothing was checked"),
        "пустые сроки обязаны называться: {stdout}"
    );
    assert!(
        stdout.contains("0 of 2"),
        "число живых узлов должно быть в ответе: {stdout}"
    );
    assert!(
        stdout.contains("--due"),
        "подсказка должна называть флаг, который ставит срок: {stdout}"
    );
    // Прежняя формулировка читается как подтверждение — её здесь быть не должно.
    assert!(
        !stdout.contains("none is behind schedule"),
        "нельзя утверждать благополучие без проверки: {stdout}"
    );

    let report = risk_json(&dir);
    assert_eq!(report["checked"], serde_json::json!(false), "{report}");
    assert_eq!(report["dated"], serde_json::json!(0), "{report}");
    assert_eq!(report["total"], serde_json::json!(2), "{report}");
    assert_eq!(report["at_risk"], serde_json::json!([]), "{report}");

    let _ = fs::remove_dir_all(&dir);
}

/// Сроки есть, отстающих нет — это уже настоящее подтверждение, и оно называет объём проверки.
#[test]
fn with_deadlines_and_no_lag_the_report_confirms_after_checking() {
    let dir = temp_dir("clean");
    init(&dir);
    run(&dir, &["add", "Далёкая задача", "--due", "2099-01-01"]);

    let (code, stdout, stderr) = run(&dir, &["risk"]);
    assert_eq!(code, 0, "{stderr}");
    // Формулировка сменилась, когда отчёт разделился на две группы проверок (срок и признаки без
    // дат): теперь он называет и то, сколько узлов со сроком, и то, что за ними проверили.
    assert!(
        stdout.contains("none of 1 dated node(s), 1 live in the project"),
        "ответ обязан назвать, сколько проверено: {stdout}"
    );
    assert!(
        stdout.contains("behind due date"),
        "чистая проверка говорит об этом прямо: {stdout}"
    );

    let report = risk_json(&dir);
    assert_eq!(report["checked"], serde_json::json!(true), "{report}");
    assert_eq!(report["dated"], serde_json::json!(1), "{report}");

    let _ = fs::remove_dir_all(&dir);
}

/// Срок в прошлом и ничего не сделано — узел обязан попасть в отчёт.
///
/// Проверяются два случая, и второй — дефект, найденный этим тестом: узел, созданный уже с
/// просроченным сроком, раньше не попадал в отчёт вовсе, потому что доля прошедшего времени
/// считалась от даты создания и получалась нулевой.
#[test]
fn a_overdue_node_is_reported() {
    let dir = temp_dir("late");
    init(&dir);
    run(&dir, &["add", "Просроченная", "--due", "2001-01-01"]);

    let (code, stdout, stderr) = run(&dir, &["risk", "--threshold", "0"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("RISK-1"),
        "узел должен быть в таблице: {stdout}"
    );
    assert!(stdout.contains("overdue"), "остаток в днях: {stdout}");

    let report = risk_json(&dir);
    assert_eq!(report["checked"], serde_json::json!(true), "{report}");
    assert_eq!(
        report["at_risk"].as_array().map(|rows| rows.len()),
        Some(1),
        "{report}"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Узел, созданный со сроком в прошлом, виден сразу — без ожидания, что «время пройдёт».
///
/// Отдельный тест, потому что это другой путь в той же формуле: окно «создан → срок» отрицательное.
#[test]
fn a_node_born_overdue_is_visible_immediately() {
    let dir = temp_dir("born-late");
    init(&dir);
    run(
        &dir,
        &["add", "Заведена задним числом", "--due", "2001-01-01"],
    );

    let report = risk_json(&dir);
    let rows = report["at_risk"].as_array().expect("массив");
    assert_eq!(
        rows.len(),
        1,
        "родившийся просроченным обязан быть в отчёте: {report}"
    );
    assert!(
        rows[0]["days_left"].as_i64().unwrap_or(0) < 0,
        "остаток отрицательный: {report}"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Пустой проект: сроков нет и узлов нет — это тоже «нечего проверять», а не успех.
#[test]
fn an_empty_project_is_not_a_success() {
    let dir = temp_dir("empty");
    init(&dir);

    let report = risk_json(&dir);
    assert_eq!(report["checked"], serde_json::json!(false), "{report}");
    assert_eq!(report["total"], serde_json::json!(0), "{report}");

    let _ = fs::remove_dir_all(&dir);
}

/// MCP отвечает тем же контрактом: агент не должен принять пустоту за благополучие.
#[test]
fn the_mcp_tool_carries_the_same_flag() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let dir = temp_dir("mcp");
    init(&dir);
    run(&dir, &["add", "Без срока"]);

    let mut child = Command::new(bin())
        .current_dir(&dir)
        .args(["--project", "RISK", "mcp", "--profile", "read-only"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mcp");
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})
        )
        .expect("init");
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
                               "params":{"name":"tasq_risk","arguments":{}}})
        )
        .expect("call");
    }
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("initialize");
    line.clear();
    reader.read_line(&mut line).expect("call");
    let response: Value = serde_json::from_str(&line).expect("json");
    let _ = child.kill();
    let _ = child.wait();

    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("текст");
    let report: Value = serde_json::from_str(text).expect("json внутри текста");
    assert_eq!(report["checked"], serde_json::json!(false), "{report}");
    assert_eq!(report["at_risk"], serde_json::json!([]), "{report}");

    let _ = fs::remove_dir_all(&dir);
}
