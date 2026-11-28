//! Срок аренды по умолчанию: час, и об этом знает агент.
//!
//! Повод — замер 188 закрытых аренд в четырёх проектах: медиана шесть секунд, но p95 43,7 мин
//! и максимум 116 мин. Пятнадцати минут не хватало 13 % работ, а продление за всю историю
//! вызвали дважды на 344 аренды — то есть рассчитывать на `renew` нельзя, срок должен быть
//! достаточным сам по себе.
//!
//! Вторая половина проверки — про незнание: агент, не видящий дефолта, не может решить, хватит
//! ли ему времени, и узнаёт об истечении только по отказу. Поэтому дефолт назван в описании
//! аргумента, а не только в коде.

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
    let dir = std::env::temp_dir().join(format!("tasq-ttl-{tag}-{nanos}"));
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
    let (code, _, stderr) = run(&dir, &["init", "--key", "TTL"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr) = run(&dir, &["add", "Задача"]);
    assert_eq!(code, 0, "{stderr}");
    dir
}

/// `claim` без `--ttl` берёт час, а не пятнадцать минут.
#[test]
fn the_default_lease_lasts_an_hour() {
    let dir = seeded("default");
    let (code, stdout, stderr) = run(&dir, &["--json", "claim", "TTL-1"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let claim: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(
        claim["ttl_seconds"],
        json!(3600),
        "по умолчанию час: {claim}"
    );

    // Явный срок по-прежнему главнее: короткая правка не должна занимать узел на час.
    let (code, _, stderr) = run(&dir, &["release", claim["token"].as_str().expect("токен")]);
    assert_eq!(code, 0, "{stderr}");
    let (code, stdout, stderr) = run(&dir, &["--json", "claim", "TTL-1", "--ttl", "120"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let claim: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(claim["ttl_seconds"], json!(120), "явный срок уважается");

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
            .args(["--project", "TTL", "mcp", "--profile", "full"])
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

/// Через MCP срок тоже час, и дефолт назван в описании аргумента.
///
/// Проверка описания не косметическая: именно незнание дефолта приводило к тому, что аренда
/// тихо истекала в середине работы, а агент узнавал об этом по отказу.
#[test]
fn the_mcp_claim_defaults_to_an_hour_and_says_so() {
    let dir = seeded("mcp");
    let mut server = Server::start(&dir);

    let response = server.request(2, "tools/list", json!({}));
    let claim = response["result"]["tools"]
        .as_array()
        .expect("каталог")
        .iter()
        .find(|tool| tool["name"] == json!("tasq_claim"))
        .expect("tasq_claim в каталоге");
    let ttl = &claim["inputSchema"]["properties"]["ttl"];
    let description = ttl["description"].as_str().unwrap_or_default();
    assert!(
        description.contains("3600"),
        "описание обязано называть дефолт: {description}"
    );
    assert!(
        description.contains("28800"),
        "верхняя граница тоже нужна — по ней выбирают: {description}"
    );

    let held = server.call(3, "tasq_claim", json!({"ref": "TTL-1"}));
    assert_eq!(held["ttl_seconds"], json!(3600), "{held}");

    let _ = fs::remove_dir_all(&dir);
}
