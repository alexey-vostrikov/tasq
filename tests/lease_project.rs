//! Аренда определяется токеном: проект — свойство аренды, а не аргумент команды.
//!
//! Повод — живой отказ. `tasq_renew {token, ttl}` из MCP вернул `PROJECT_REQUIRED: no project
//! selected (known: RRL, TASQDEV, KRB, ZSTD)` и потребовал повторить вызов с `project`. В CLI та
//! же команда проходила только потому, что в окружении стоял `TASQ_PROJECT` — то есть поведение
//! зависело от переменной, а не от данных.
//!
//! Почему это не строгость, а дефект. Токен выдан на один узел одного проекта; другого прочтения
//! у него нет. Требование проекта не уточняло выбор, а создавало его: названный ключ попадал в
//! журнал, и расхождение всплыло бы чужой записью, а не отказом. Теперь проект выводится из
//! аренды, а `--project`, если он всё же назван, служит проверкой и даёт `PROJECT_MISMATCH`.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tasq")
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-lease-project-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// База с двумя проектами: без второго требование проекта не проявлялось бы вовсе — оно
/// срабатывает только там, где выбор есть.
fn two_projects(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    let (code, _, stderr) = run(&dir, &["init", "--key", "AAA"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["--project", "AAA", "add", "Задача"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["--project", "AAA", "create", "project", "BBB"]);
    assert_eq!(code, 0, "{stderr}");
    dir
}

fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .current_dir(dir)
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

fn claim(dir: &Path, project: &str) -> Value {
    let (code, stdout, stderr) = run(dir, &["--project", project, "--json", "claim", "AAA-1"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    serde_json::from_str(&stdout).expect("lease json")
}

/// CLI: продление по токену не спрашивает проект.
#[test]
fn renew_in_the_cli_needs_no_project() {
    let dir = two_projects("cli");
    let lease = claim(&dir, "AAA");
    let token = lease["token"].as_str().expect("token");

    let (code, stdout, stderr) = run(&dir, &["--json", "renew", token]);
    assert_eq!(code, 0, "продление без проекта: {stdout}{stderr}");
    let renewed: Value = serde_json::from_str(&stdout).expect("renew json");
    assert_eq!(renewed["dot_id"], json!("AAA-1"));
    assert!(
        renewed["expires_at"].as_str() > lease["expires_at"].as_str(),
        "срок не сдвинулся: {} → {}",
        lease["expires_at"],
        renewed["expires_at"]
    );
}

/// Названный чужой проект — отказ, а не продление чужой аренды.
#[test]
fn renewing_with_a_foreign_project_is_refused_and_changes_nothing() {
    let dir = two_projects("mismatch");
    let lease = claim(&dir, "AAA");
    let token = lease["token"].as_str().expect("token");

    let (code, stdout, stderr) = run(&dir, &["--project", "BBB", "renew", token]);
    assert_ne!(code, 0, "чужой проект обязан отказать: {stdout}");
    let text = format!("{stdout}{stderr}");
    assert!(text.contains("PROJECT_MISMATCH"), "{text}");
    assert!(
        text.contains("AAA") && text.contains("BBB"),
        "в отказе названы оба проекта: {text}"
    );

    // Срок не сдвинулся: отказ случился до записи, а не после.
    let (code, stdout, stderr) = run(&dir, &["--json", "show", "AAA-1"]);
    assert_eq!(code, 0, "{stderr}");
    let shown: Value = serde_json::from_str(&stdout).expect("show json");
    assert_eq!(
        shown["lease_expires_at"], lease["expires_at"],
        "отказ не должен продлевать аренду"
    );
}

struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Server {
    fn start(dir: &Path) -> Self {
        let mut child = Command::new(bin())
            .current_dir(dir)
            .args(["--project", "AAA", "mcp", "--profile", "core"])
            .env_remove("TASQ_PROJECT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut server = Self {
            child,
            stdin,
            stdout,
        };
        server.request(1, "initialize", json!({}));
        server
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        writeln!(
            self.stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .expect("write");
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("read");
        serde_json::from_str(&line).expect("json")
    }

    /// Аргументы инструмента — без `project`: токен сам называет проект.
    fn renew(&mut self, id: u64, token: &str) -> Value {
        self.request(
            id,
            "tools/call",
            json!({"name": "tasq_renew", "arguments": {"token": token}}),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// MCP: тот самый вызов, который отказывал с `PROJECT_REQUIRED`.
#[test]
fn tasq_renew_over_mcp_needs_no_project() {
    let dir = two_projects("mcp");
    let lease = claim(&dir, "AAA");
    let token = lease["token"].as_str().expect("token").to_string();

    let mut server = Server::start(&dir);
    let response = server.renew(2, &token);
    assert_eq!(
        response["result"]["isError"],
        json!(false),
        "продление без project: {response}"
    );
    let payload: Value = serde_json::from_str(
        response["result"]["content"][0]["text"]
            .as_str()
            .expect("text"),
    )
    .expect("json");
    assert_eq!(payload["dot_id"], json!("AAA-1"));
    let _ = fs::remove_dir_all(&dir);
}

/// MCP: чужой проект в аргументе — `PROJECT_MISMATCH`, а не тихое переключение.
#[test]
fn tasq_renew_over_mcp_refuses_a_foreign_project() {
    let dir = two_projects("mcp-mismatch");
    let lease = claim(&dir, "AAA");
    let token = lease["token"].as_str().expect("token").to_string();

    let mut server = Server::start(&dir);
    let response = server.request(
        3,
        "tools/call",
        json!({"name": "tasq_renew", "arguments": {"token": token, "project": "BBB"}}),
    );
    assert_eq!(response["result"]["isError"], json!(true), "{response}");
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("PROJECT_MISMATCH"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}
