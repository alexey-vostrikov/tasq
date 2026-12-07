//! Архивный узел остаётся читаемым деревом.
//!
//! Дефект, ради которого набор: `node_get` строил фильтр детей по умолчанию, а тот скрывает
//! архивные. После `archive --status done` эпик отдавался с `children: []` при двенадцати закрытых
//! задачах внутри — то есть «эпик без задач». Это хуже, чем отсутствие данных: отсутствие видно,
//! а пустой список выглядит ответом. Обнаружено на живой базе сразу после архивации проекта.
//!
//! Обратное свойство тоже проверяется: у ЖИВОГО узла архивный ребёнок остаётся скрытым, иначе
//! архив протекал бы в обычную работу и `ls` снова показывал бы закрытое.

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
    let dir = std::env::temp_dir().join(format!("tasq-archived-tree-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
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

struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Server {
    fn start(dir: &Path) -> Self {
        let mut child = Command::new(bin())
            .current_dir(dir)
            .args(["mcp", "--profile", "core"])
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

    /// `node_get` и разобранный текст ответа — как его читает агент.
    fn node_get(&mut self, id: u64, reference: &str) -> Value {
        let response = self.request(
            id,
            "tools/call",
            json!({"name": "node_get", "arguments": {"ref": reference}}),
        );
        assert_eq!(
            response["result"]["isError"],
            json!(false),
            "node_get отказал: {response}"
        );
        serde_json::from_str(
            response["result"]["content"][0]["text"]
                .as_str()
                .expect("text"),
        )
        .expect("json")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Закрыть узел так, как это делает работа: взять аренду и отпустить с исходом `completed`.
fn close(dir: &Path, reference: &str) {
    let (code, stdout, stderr) = run(dir, &["--json", "claim", reference]);
    assert_eq!(code, 0, "аренда {reference}: {stdout}{stderr}");
    let lease: Value = serde_json::from_str(&stdout).expect("lease json");
    let token = lease["token"].as_str().expect("token");
    let (code, stdout, stderr) = run(dir, &["release", token, "--outcome", "completed"]);
    assert_eq!(code, 0, "закрытие {reference}: {stdout}{stderr}");
}

/// Эпик с двумя задачами, все закрыты и заархивированы.
fn archived_epic(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    let (code, _, stderr) = run(&dir, &["init", "--key", "ARC"]);
    assert_eq!(code, 0, "{stderr}");
    // Без `--parent` узел становится корневым эпиком, поэтому задачи создаются сразу под эпиком:
    // иначе `ARC-1.1` не существует и проверка «дети видны» проверяла бы пустоту.
    assert_eq!(run(&dir, &["add", "Эпик"]).0, 0);
    for title in ["Первая", "Вторая"] {
        let (code, _, stderr) = run(
            &dir,
            &["add", title, "--parent", "ARC-1", "--estimate", "1"],
        );
        assert_eq!(code, 0, "задача {title}: {stderr}");
    }
    // Закрытие — обычным путём: аренда, затем `release --outcome completed`. Матрица переходов не
    // пускает из `idea`/`todo` прямо в `done`, а `--force` снимает только защитные проверки, не
    // матрицу. Подделывать статус в фикстуре значило бы проверять архив на состоянии, до которого
    // работа не доходит.
    for reference in ["ARC-1.1", "ARC-1.2", "ARC-1"] {
        close(&dir, reference);
    }
    let (code, _, stderr) = run(&dir, &["archive", "--status", "done"]);
    assert_eq!(code, 0, "{stderr}");
    dir
}

/// Архивный эпик отдаёт своих детей, а не пустой список.
#[test]
fn an_archived_epic_still_shows_its_children() {
    let dir = archived_epic("shows");
    let mut server = Server::start(&dir);
    let payload = server.node_get(2, "ARC-1");

    let archived = payload["node"]["archived_at"]
        .as_str()
        .expect("узел заархивирован");
    assert!(!archived.is_empty());

    let children = payload["children"].as_array().expect("список детей");
    assert_eq!(
        children.len(),
        2,
        "архивный эпик показал {} детей вместо двух: {payload}",
        children.len()
    );
    let titles: Vec<&str> = children
        .iter()
        .filter_map(|child| child["title"].as_str())
        .collect();
    assert!(
        titles.contains(&"Первая") && titles.contains(&"Вторая"),
        "{titles:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// У живого узла архивный ребёнок остаётся скрытым.
///
/// Без этого свойства архив протекал бы в обычную работу: `ls` и `node_get` снова показывали бы
/// закрытое, и архивация была бы бесполезной.
#[test]
fn a_live_node_hides_archived_children() {
    let dir = temp_dir("hides");
    assert_eq!(run(&dir, &["init", "--key", "LIV"]).0, 0);
    assert_eq!(run(&dir, &["add", "Эпик"]).0, 0);
    for title in ["Живая", "Закрытая"] {
        assert_eq!(
            run(
                &dir,
                &["add", title, "--parent", "LIV-1", "--estimate", "1"]
            )
            .0,
            0,
            "{title}"
        );
    }
    close(&dir, "LIV-1.2");
    // Архивируется только закрытая задача, эпик остаётся живым.
    assert_eq!(run(&dir, &["archive", "LIV-1.2"]).0, 0);

    let mut server = Server::start(&dir);
    let payload = server.node_get(3, "LIV-1");
    let children = payload["children"].as_array().expect("список детей");
    assert_eq!(
        children.len(),
        1,
        "живой эпик показал архивного ребёнка: {payload}"
    );
    assert_eq!(children[0]["title"], json!("Живая"));
    let _ = fs::remove_dir_all(&dir);
}
