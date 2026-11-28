//! Причина блокировки приходит вместе с узлом, а не отдельной командой.
//!
//! Повод: две задачи числились `blocked`, и ни в карточке, ни в `node_get` не было сказано, кто
//! их держит. Знание лежало в `tasq_graph`, куда за ним никто не ходил, — то есть блокировка
//! выглядела как ручное решение без причины. Теперь `show` и `node_get` называют виновника.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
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
    let dir = std::env::temp_dir().join(format!("tasq-blocked-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn run(dir: &PathBuf, args: &[&str]) -> (i32, String, String) {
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
    let (code, _, stderr) = run(&dir, &["init", "--key", "BLK"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["add", "Ждёт"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["add", "Держит"]);
    assert_eq!(code, 0, "{stderr}");
    // `dep add A B` — A ждёт B.
    let (code, stdout, stderr) = run(&dir, &["dep", "add", "BLK-1", "BLK-2"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    dir
}

#[test]
fn show_names_the_blocker() {
    let dir = seeded("cli");
    let (code, stdout, stderr) = run(&dir, &["show", "BLK-1"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("blocked"), "{stdout}");
    assert!(
        stdout.contains("blocked by"),
        "карточка обязана назвать виновника:\n{stdout}"
    );
    assert!(stdout.contains("BLK-2"), "{stdout}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_unblocked_node_has_no_blocked_line() {
    let dir = seeded("free");
    let (code, stdout, _) = run(&dir, &["show", "BLK-2"]);
    assert_eq!(code, 0);
    assert!(
        !stdout.contains("blocked by"),
        "свободный узел не должен печатать пустую причину:\n{stdout}"
    );
    let _ = fs::remove_dir_all(&dir);
}

struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Server {
    fn start(dir: &PathBuf) -> Self {
        let mut child = Command::new(bin())
            .current_dir(dir)
            .args(["--project", "BLK", "mcp", "--profile", "full"])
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

#[test]
fn node_get_returns_the_blockers() {
    let dir = seeded("mcp");
    let mut server = Server::start(&dir);

    let blocked = server.call(2, "node_get", json!({"ref": "BLK-1"}));
    let blockers = blocked["blocked_by"].as_array().expect("поле blocked_by");
    assert_eq!(blockers.len(), 1, "{blocked}");
    assert_eq!(blockers[0]["dot_id"], json!("BLK-2"), "{blocked}");
    assert_eq!(blockers[0]["title"], json!("Держит"), "{blocked}");
    assert_eq!(blockers[0]["status"], json!("idea"), "{blocked}");

    let free = server.call(3, "node_get", json!({"ref": "BLK-2"}));
    assert_eq!(
        free["blocked_by"].as_array().map(Vec::len),
        Some(0),
        "у свободного узла список пуст, но поле есть: {free}"
    );

    let _ = fs::remove_dir_all(&dir);
}
