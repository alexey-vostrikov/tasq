//! Журнал называет тип сущности, поэтому «сколько создано» считается верно.
//!
//! Повод: `create` — одно слово и для узла, и для комментария. Замер на живой базе: в ZSTD 78
//! событий `create` на 32 узла (46 из них — комментарии), в RRL 375 на 174. Любой подсчёт по
//! `action` без типа завышен в 2–2,4 раза, и это не видно снаружи: цифра правдоподобна.
//!
//! Колонка `entity_type` в базе была всегда и заполнена во всех 1920 записях — не хватало её в
//! выдаче. Поэтому чинится не запись, а показ и фильтрация: тесты проверяют, что три создания
//! на базе с узлом и двумя комментариями различимы и считаются по отдельности.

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
    let dir = std::env::temp_dir().join(format!("tasq-entity-{tag}-{nanos}"));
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

/// База с одним узлом и двумя комментариями к нему: три события `create`, два типа.
fn seeded(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    let (code, _, stderr) = run(&dir, &["init", "--key", "ENT"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["add", "Узел"]);
    assert_eq!(code, 0, "{stderr}");
    for text in ["первый", "второй"] {
        let (code, _, stderr) = run(&dir, &["comment", "add", "ENT-1", text]);
        assert_eq!(code, 0, "{stderr}");
    }
    dir
}

fn records(dir: &Path, extra: &[&str]) -> Vec<Value> {
    let mut args = vec!["--json", "log", "--limit", "50"];
    args.extend_from_slice(extra);
    let (code, stdout, stderr) = run(dir, &args);
    assert_eq!(code, 0, "{stdout}{stderr}");
    serde_json::from_str(&stdout).expect("json")
}

/// Три создания различимы по типу, и каждое называет свою сущность.
#[test]
fn three_creations_are_told_apart_by_entity_type() {
    let dir = seeded("split");
    let all = records(&dir, &[]);
    let creates = all
        .iter()
        .filter(|record| record["action"] == json!("create"))
        .collect::<Vec<_>>();
    assert_eq!(creates.len(), 3, "три создания: {all:?}");

    let nodes = creates
        .iter()
        .filter(|record| record["entity_type"] == json!("node"))
        .count();
    let comments = creates
        .iter()
        .filter(|record| record["entity_type"] == json!("comment"))
        .count();
    assert_eq!(nodes, 1, "узел один: {creates:?}");
    assert_eq!(comments, 2, "комментария два: {creates:?}");

    let _ = fs::remove_dir_all(&dir);
}

/// Фильтр по типу отвечает на «сколько создано узлов», не требуя знания схемы.
#[test]
fn the_entity_filter_counts_only_what_was_asked() {
    let dir = seeded("filter");

    let nodes = records(&dir, &["--entity", "node", "--action", "create"]);
    assert_eq!(nodes.len(), 1, "создан один узел: {nodes:?}");
    assert_eq!(nodes[0]["entity_type"], json!("node"));

    let comments = records(&dir, &["--entity", "comment", "--action", "create"]);
    assert_eq!(comments.len(), 2, "создано два комментария: {comments:?}");
    assert!(
        comments
            .iter()
            .all(|record| record["entity_type"] == json!("comment")),
        "{comments:?}"
    );

    // Незнакомый тип — пустой список, а не полный: фильтр обязан отсекать.
    let none = records(&dir, &["--entity", "template"]);
    assert!(none.is_empty(), "шаблонов тут не было: {none:?}");

    let _ = fs::remove_dir_all(&dir);
}

/// В текстовом выводе тип виден: иначе человек читает «create» и не знает, что это.
#[test]
fn the_plain_output_names_the_entity() {
    let dir = seeded("plain");
    let (code, stdout, stderr) = run(&dir, &["log", "--limit", "10"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("comment"), "видно комментарий: {stdout}");
    assert!(stdout.contains("node"), "видно узел: {stdout}");
    let _ = fs::remove_dir_all(&dir);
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
            .args(["--project", "ENT", "mcp", "--profile", "full"])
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

    fn call(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        let response = self.request(
            id,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        );
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        serde_json::from_str(text).unwrap_or_else(|_| json!({"text": text}))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Через MCP то же самое: тип в ответе и фильтр по типу.
#[test]
fn the_mcp_activity_log_carries_the_entity_type() {
    let dir = seeded("mcp");
    let mut server = Server::start(&dir);

    let all = server.call(2, "activity_log", json!({"limit": 50}));
    let list = all.as_array().expect("массив записей");
    let creates = list
        .iter()
        .filter(|record| record["action"] == json!("create"))
        .count();
    assert_eq!(creates, 3, "{all}");

    let nodes = server.call(
        3,
        "activity_log",
        json!({"limit": 50, "entity": "node", "action": "create"}),
    );
    let list = nodes.as_array().expect("массив записей");
    assert_eq!(list.len(), 1, "{nodes}");
    assert_eq!(list[0]["entity_type"], json!("node"), "{nodes}");

    let comments = server.call(
        4,
        "activity_log",
        json!({"limit": 50, "entity": "comment", "action": "create"}),
    );
    assert_eq!(
        comments.as_array().map(Vec::len),
        Some(2),
        "два комментария: {comments}"
    );

    let _ = fs::remove_dir_all(&dir);
}
