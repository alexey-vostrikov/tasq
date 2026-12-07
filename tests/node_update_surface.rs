//! Поверхность `node_update` и `node_create`: то, что обработчик умеет, обязано быть объявлено.
//!
//! Поводом стал живой случай: агент сделал `tasq_claim`, затем `node_update status=in_progress` и
//! получил `LEASE_REQUIRED`. Обработчик читал токен аренды, но в опубликованной схеме аргумента
//! `token` не было — значит по `tools/list` нельзя было узнать, что его нужно передать. Тот же
//! класс: `weight`, `estimated_hours`, `branch`, `source_ref` и `description_locked` обработчик
//! читал, а схема о них молчала.
//!
//! Проверка идёт по настоящему серверу: схема читается из `tools/list`, вызовы делаются по ней.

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
    let dir = std::env::temp_dir().join(format!("tasq-surface-update-{tag}-{nanos}"));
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

/// Живой MCP-сервер: схема и вызовы по ней, без догадок о форме аргументов.
struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Server {
    fn start(dir: &Path, project: &str) -> Self {
        let mut child = Command::new(bin())
            .current_dir(dir)
            .args(["--project", project, "mcp", "--profile", "full"])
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
        if response["result"]["isError"] == json!(true) {
            return json!({"is_error": true, "text": text});
        }
        serde_json::from_str(text).unwrap_or_else(|_| json!({"text": text}))
    }

    fn schema(&mut self, id: u64, name: &str) -> Value {
        let response = self.request(id, "tools/list", json!({}));
        response["result"]["tools"]
            .as_array()
            .expect("каталог")
            .iter()
            .find(|tool| tool["name"] == json!(name))
            .expect("инструмент в каталоге")["inputSchema"]
            .clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Все аргументы, которые обработчик читает, видны в схеме.
///
/// Список намеренно конкретный: если поле уберут из схемы, тест назовёт именно его, а не «схема
/// изменилась».
/// Объявленный аргумент обязан работать, а не только быть в схеме.
///
/// Повод живой: `worktree` стоял в схеме `node_update`, а обработчик передавал `None`. Агент видел
/// аргумент в `tools/list`, передавал путь — и путь исчезал без отказа. Сторож в `surface_checks`
/// теперь ловит такое по исходнику; этот тест ловит то же по поведению, через настоящий вызов.
#[test]
fn an_update_writes_the_worktree_it_was_given() {
    let dir = temp_dir("worktree");
    let (code, _, stderr) = run(&dir, &["init", "--key", "SUR"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["add", "узел с деревом"]);
    assert_eq!(code, 0, "{stderr}");

    let mut server = Server::start(&dir, "SUR");
    let updated = server.call(
        10,
        "node_update",
        json!({"ref": "SUR-1", "worktree": "/home/dev/wt-1234"}),
    );
    assert!(
        updated["worktree"] == json!("/home/dev/wt-1234"),
        "аргумент не дошёл до узла: {updated}"
    );

    // `node_get` отдаёт узел вложенным: `{"node": {...}, "parent": ...}`.
    let read = server.call(11, "node_get", json!({"ref": "SUR-1"}));
    assert_eq!(
        read["node"]["worktree"],
        json!("/home/dev/wt-1234"),
        "worktree не сохранён: {read}"
    );

    // Пустая строка снимает путь — то же правило, что у `--branch`.
    let cleared = server.call(12, "node_update", json!({"ref": "SUR-1", "worktree": ""}));
    assert!(
        cleared["worktree"].is_null(),
        "пустая строка не сняла путь: {cleared}"
    );
}

#[test]
fn the_schema_declares_what_the_handler_reads() {
    let dir = temp_dir("schema");
    let (code, _, stderr) = run(&dir, &["init", "--key", "SUR"]);
    assert_eq!(code, 0, "{stderr}");

    let mut server = Server::start(&dir, "SUR");
    let create = server.schema(2, "node_create");
    let update = server.schema(3, "node_update");

    let props = |schema: &Value| -> Vec<String> {
        schema["properties"]
            .as_object()
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default()
    };
    let create_args = props(&create);
    let update_args = props(&update);

    // В создании остаются только поля, которые нужны в момент заведения: длинная схема путает
    // модель. Ветка и внешний идентификатор ставятся после создания — через node_update, где они
    // объявлены, — поэтому у create их нет.
    for expected in ["estimated_hours", "weight", "title", "kind"] {
        assert!(
            create_args.contains(&expected.to_string()),
            "node_create не объявляет {expected}: {create_args:?}"
        );
    }
    // Предел считается без общего селектора project: он есть у всех и в счёт не входит.
    let own = create_args.iter().filter(|name| *name != "project").count();
    assert!(
        own <= 10,
        "node_create разросся до {own} параметров: {create_args:?}"
    );
    for expected in [
        "token",
        "weight",
        "estimated_hours",
        "source_ref",
        "description_locked",
    ] {
        assert!(
            update_args.contains(&expected.to_string()),
            "node_update не объявляет {expected}: {update_args:?}"
        );
    }

    // Обход защиты описания (`force`) в MCP не объявлен: это действие человека, агенту он не
    // нужен — при закрытом описании он получает отказ с подсказкой. Ветка — тоже: её ставит git.
    // Проверяем обратное, иначе схема снова обещает лишнее.
    for absent in ["force", "branch"] {
        assert!(
            !update_args.contains(&absent.to_string()),
            "node_update не должен объявлять {absent}: {update_args:?}"
        );
    }
    assert_eq!(
        update["properties"]["description_locked"]["type"],
        json!("boolean"),
        "{update}"
    );
    assert_eq!(
        update["properties"]["estimated_hours"]["type"],
        json!("number"),
        "{update}"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Полный путь через MCP: claim → in_progress с токеном → правка часов и веса → done.
///
/// Именно этот путь не собирался: без `token` в схеме второй шаг отказывал `LEASE_REQUIRED`.
#[test]
fn claim_then_in_progress_works_through_the_published_schema() {
    let dir = temp_dir("flow");
    let (code, _, stderr) = run(&dir, &["init", "--key", "FLOW"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["add", "Задача под аренду", "--weight", "2"]);
    assert_eq!(code, 0, "{stderr}");

    let mut server = Server::start(&dir, "FLOW");

    // Узел сначала выводится в очередь: `idea` в работу не переводится матрицей, а нам нужен
    // именно ПЕРЕХОД в работу — на нём и проверяется требование аренды.
    let queued = server.call(
        1,
        "node_update",
        json!({"ref": "FLOW-1", "status": "backlog"}),
    );
    assert_eq!(queued["status"], json!("backlog"), "{queued}");
    let queued = server.call(
        2,
        "node_update",
        json!({"ref": "FLOW-1", "status": "planned"}),
    );
    assert_eq!(queued["status"], json!("planned"), "{queued}");

    // Без токена переход в работу отказывает: иначе любой перевод обходил бы аренду.
    let without = server.call(
        3,
        "node_update",
        json!({"ref": "FLOW-1", "status": "in_progress"}),
    );
    assert_eq!(without["is_error"], json!(true), "{without}");
    assert!(
        without["text"]
            .as_str()
            .unwrap_or_default()
            .contains("LEASE_REQUIRED"),
        "без токена обязан быть LEASE_REQUIRED: {without}"
    );

    // Аренда переводит узел в работу сама — токен для этого не нужен.
    // Ответ `claim` — это аренда, а не снимок узла: статус проверяется запросом узла.
    let claim = server.call(4, "tasq_claim", json!({"ref": "FLOW-1"}));
    let token = claim["token"].as_str().expect("токен аренды").to_string();
    let after_claim = server.call(41, "node_get", json!({"ref": "FLOW-1"}));
    assert_eq!(
        after_claim["node"]["status"],
        json!("in_progress"),
        "{after_claim}"
    );

    // Повторное «я в работе» без токена безобидно: менять нечего, отказывать не за что.
    // Именно этот отказ раньше читался как «через MCP статус двигать нельзя».
    let again = server.call(
        5,
        "node_update",
        json!({"ref": "FLOW-1", "status": "in_progress"}),
    );
    assert_ne!(again["is_error"], json!(true), "повтор отказал: {again}");
    assert_eq!(again["status"], json!("in_progress"), "{again}");

    // С токеном переход вперёд (в проверку) проходит: токен всё ещё нужен для шагов вперёд.
    let moved = server.call(
        6,
        "node_update",
        json!({"ref": "FLOW-1", "status": "review", "token": token}),
    );
    assert_eq!(moved["status"], json!("review"), "{moved}");

    // Часы и вес меняются после создания — раньше это было возможно только через CLI.
    let edited = server.call(
        7,
        "node_update",
        json!({"ref": "FLOW-1", "estimated_hours": 5.0, "weight": 3.0}),
    );
    assert_eq!(edited["estimated_hours"], json!(5.0), "{edited}");
    assert_eq!(edited["weight"], json!(3.0), "{edited}");

    let done = server.call(8, "node_update", json!({"ref": "FLOW-1", "status": "done"}));
    assert_eq!(done["status"], json!("done"), "{done}");

    let _ = fs::remove_dir_all(&dir);
}

/// CLI принимает те же поля: `set --hours`, `set --source-ref`, `set --token`.
///
/// Проверка нужна потому, что гейт поверхности сверяет объявление с деревом clap, а не с реальным
/// разбором: флаг может быть объявлен и проигнорирован обработчиком.
#[test]
fn the_cli_set_accepts_hours_source_ref_and_token() {
    let dir = temp_dir("cli");
    let (code, _, stderr) = run(&dir, &["init", "--key", "CLI"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["add", "Задача"]);
    assert_eq!(code, 0, "{stderr}");

    let (code, stdout, stderr) = run(
        &dir,
        &[
            "--json",
            "set",
            "CLI-1",
            "--hours",
            "4",
            "--source-ref",
            "JIRA-7",
        ],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    let node: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(node["estimated_hours"], json!(4.0), "{node}");
    assert_eq!(node["source_ref"], json!("JIRA-7"), "{node}");

    // Переход в работу без токена отказывает — узел ещё в очереди, аренды нет.
    let (code, _, stderr) = run(&dir, &["set", "CLI-1", "--status", "backlog"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["set", "CLI-1", "--status", "planned"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["set", "CLI-1", "--status", "in_progress"]);
    assert_ne!(code, 0, "без токена переход обязан отказать");
    assert!(stderr.contains("LEASE_REQUIRED"), "{stderr}");

    // claim выдаёт токен и сам переводит узел в работу.
    let (code, claim, stderr) = run(&dir, &["--json", "claim", "CLI-1"]);
    assert_eq!(code, 0, "{stderr}");
    let token = serde_json::from_str::<Value>(&claim).expect("json")["token"]
        .as_str()
        .expect("токен")
        .to_string();

    // Повторное «я в работе» без токена ничего не меняет и не отказывает.
    let (code, _, stderr) = run(&dir, &["set", "CLI-1", "--status", "in_progress"]);
    assert_eq!(code, 0, "повторный in_progress отказал: {stderr}");

    let (code, stdout, stderr) = run(
        &dir,
        &[
            "--json",
            "set",
            "CLI-1",
            "--status",
            "in_progress",
            "--token",
            &token,
        ],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    let node: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(node["status"], json!("in_progress"), "{node}");

    let _ = fs::remove_dir_all(&dir);
}
