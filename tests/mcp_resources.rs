//! Ресурсы MCP через живой сервер: процедура едет документом, а не промптом.
//!
//! Зачем вообще ресурс. Инструкция «взять аренду → работать → закрыть» жила в четырёх местах
//! (промпт сессии, скилл, документация, описания инструментов) и расходилась. Живой случай:
//! агент звал `node_update status=in_progress` без токена и получал `LEASE_REQUIRED`.
//! Ресурс делает текст одним: файл в репозитории, вшитый в бинарь, читается по требованию.
//!
//! Проверяется не «поле есть», а поведение протокола: объявление в `capabilities`, список без
//! тел, тела по `read`, отказ на неизвестный адрес.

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
    let dir = std::env::temp_dir().join(format!("tasq-resources-{tag}-{nanos}"));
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

struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Server {
    fn start(tag: &str) -> (Self, PathBuf) {
        let dir = temp_dir(tag);
        let (code, _, stderr) = run(&dir, &["init", "--key", "RES"]);
        assert_eq!(code, 0, "{stderr}");
        let mut child = Command::new(bin())
            .current_dir(&dir)
            .args(["--project", "RES", "mcp", "--profile", "full"])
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
        (server, dir)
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
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `initialize` объявляет ресурсы наравне с инструментами.
///
/// Без объявления клиент не спросит `resources/list` вовсе: возможность есть, но о ней никто не
/// знает — тот же класс, что необъявленный аргумент инструмента.
#[test]
fn initialize_declares_the_resources_capability() {
    let (mut server, dir) = Server::start("caps");
    let response = server.request(1, "initialize", json!({}));
    let capabilities = &response["result"]["capabilities"];
    assert!(
        capabilities.get("resources").is_some(),
        "ресурсы не объявлены: {capabilities}"
    );
    assert!(
        capabilities.get("tools").is_some(),
        "инструменты обязаны остаться: {capabilities}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Список отдаёт адрес и подпись, но не тело.
#[test]
fn the_list_names_the_workflow_without_its_body() {
    let (mut server, dir) = Server::start("list");
    let response = server.request(2, "resources/list", json!({}));
    let resources = response["result"]["resources"]
        .as_array()
        .expect("список ресурсов");
    let workflow = resources
        .iter()
        .find(|resource| resource["uri"] == json!("tasq://skill/workflow"))
        .expect("процедура в списке");
    assert_eq!(workflow["mimeType"], json!("text/markdown"));
    assert!(
        workflow["description"]
            .as_str()
            .is_some_and(|text| text.len() > 10),
        "у ресурса есть описание: {workflow}"
    );
    // Тело в списке не едет: иначе список весит как вся документация.
    let flat = response.to_string();
    assert!(
        !flat.contains("Процедура для агента, подключённого"),
        "в списке оказалось тело ресурса"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Чтение по адресу отдаёт тело, и в нём есть шаги, ради которых ресурс заведён.
#[test]
fn reading_the_workflow_returns_the_procedure() {
    let (mut server, dir) = Server::start("read");
    let response = server.request(3, "resources/read", json!({"uri": "tasq://skill/workflow"}));
    let text = response["result"]["contents"][0]["text"]
        .as_str()
        .expect("тело ресурса");
    for step in ["tasq_claim", "node_update", "tasq_release", "comment_add"] {
        assert!(
            text.contains(step),
            "в процедуре нет шага {step}: {text:.200}"
        );
    }
    // Закрытие — через исход, и итог пишется тем же вызовом. Прежний текст учил «release при
    // закрытии не звать», и агент закрывал `node_update`, оставляя аренду до истечения
    // (`end_reason = 'expired'` на уже закрытом узле). Проверяется пара «вызов с исходом и
    // комментарием», а не одно слово: совет «не звать» на тему исхода тоже говорил бы и прошёл
    // проверку на одно вхождение.
    for needle in ["outcome", "comment"] {
        assert!(
            text.contains(needle),
            "процедура не говорит про {needle}: {text:.200}"
        );
    }
    assert!(
        !text.to_lowercase().contains("do not call"),
        "в процедуре остался совет закрывать в обход аренды"
    );

    // Отдаваемый документ — на английском: его читает не только владелец, а любой клиент MCP,
    // получивший бинарь. Кириллица здесь означала бы, что перевод расползся при следующей правке.
    let cyrillic: Vec<char> = text
        .chars()
        .filter(|ch| matches!(ch, '\u{0400}'..='\u{04FF}'))
        .collect();
    assert!(
        cyrillic.is_empty(),
        "в отдаваемой процедуре {} русских символов: {:?}",
        cyrillic.len(),
        cyrillic.iter().take(20).collect::<String>()
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Неизвестный адрес — отказ протокола, а не пустой документ.
#[test]
fn an_unknown_uri_is_an_error() {
    let (mut server, dir) = Server::start("missing");
    let response = server.request(4, "resources/read", json!({"uri": "tasq://nope"}));
    assert!(
        response.get("error").is_some(),
        "ожидался отказ протокола: {response}"
    );
    let _ = fs::remove_dir_all(&dir);
}
