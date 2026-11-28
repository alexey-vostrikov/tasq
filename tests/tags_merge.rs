//! Миграция v11 → v12: теги уезжают в `metadata`, вторая колонка исчезает.
//!
//! Зачем проверять перенос, если на живой базе тегов нет. Потому что «нет на моей базе» — не
//! свойство миграции: у другого пользователя они есть, и молча потерять их значило бы потерять
//! данные без сообщения. Здесь теги кладутся в v11 руками и проверяется, что после миграции они
//! читаются теми же командами.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;
use serde_json::Value;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tasq")
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-v12-{tag}-{nanos}"));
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

/// База схемы v11 с тегами и свободными полями — «как у пользователя до обновления».
fn seed_v11(dir: &Path) -> PathBuf {
    let db_path = dir.join(".tasq/tasq.db");
    fs::create_dir_all(db_path.parent().expect("dir")).expect("dir");
    let conn = Connection::open(&db_path).expect("v11");

    let migrations: &[&str] = &[
        include_str!("../migrations/0001_init.sql"),
        include_str!("../migrations/0002_search_and_time.sql"),
        include_str!("../migrations/0003_status_funnel.sql"),
        include_str!("../migrations/0004_status_registry.sql"),
        include_str!("../migrations/0005_expired_lease.sql"),
        include_str!("../migrations/0006_history_cause.sql"),
        include_str!("../migrations/0007_history_created.sql"),
        include_str!("../migrations/0008_progress_cycle_guard.sql"),
        include_str!("../migrations/0009_sibling_uniqueness.sql"),
        include_str!("../migrations/0010_progress_budget.sql"),
        include_str!("../migrations/0011_comments_search.sql"),
    ];
    for sql in migrations {
        // Десятая миграция подставляет предел глубины; в фикстуре он совпадает с кодом.
        let text = sql.replace("__MAX_DEPTH__", &tasq::node::MAX_DEPTH.to_string());
        conn.execute_batch(&text).expect("migration");
    }
    conn.execute_batch(
        "INSERT INTO meta (key, value) VALUES ('schema_version', '11');
         INSERT INTO meta (key, value) VALUES ('user_version', '11');
         INSERT INTO projects (id, key, name, status, timezone, tags, metadata, created_at, updated_at)
           VALUES (1, 'V12', 'Теги', 'active', 'UTC', '[]', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
         INSERT INTO nodes (id, project_id, parent_id, depth, seq, path, kind, title, status,
                            priority, weight, tags, metadata, sort_order, created_at, updated_at)
           VALUES (1, 1, NULL, 1, 1, '1', 'epic', 'С тегами', 'idea', 'medium', 1.0,
                   '[\"api\",\"dns\"]', '{\"saga_id\":\"x\"}', 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
         INSERT INTO nodes (id, project_id, parent_id, depth, seq, path, kind, title, status,
                            priority, weight, tags, metadata, sort_order, created_at, updated_at)
           VALUES (2, 1, NULL, 1, 2, '2', 'epic', 'Без тегов', 'idea', 'medium', 1.0,
                   '[]', '{}', 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
    )
    .expect("fixture");
    db_path
}

/// Теги переносятся, колонка исчезает, значение читается обратно.
#[test]
fn tags_move_into_metadata_and_the_column_goes_away() {
    let dir = temp_dir("move");
    let db_path = seed_v11(&dir);

    let (code, stdout, stderr) = run(&dir, &["migrate"]);
    assert_eq!(code, 0, "{stdout}{stderr}");

    let conn = Connection::open(&db_path).expect("open");
    let columns: Vec<String> = conn
        .prepare("PRAGMA table_info(nodes)")
        .expect("pragma")
        .query_map([], |row| row.get::<_, String>(1))
        .expect("rows")
        .collect::<rusqlite::Result<_>>()
        .expect("collect");
    assert!(
        !columns.contains(&"tags".to_string()),
        "колонки tags нет: {columns:?}"
    );

    let metadata: String = conn
        .query_row("SELECT metadata FROM nodes WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("metadata");
    let parsed: Value = serde_json::from_str(&metadata).expect("json");
    assert_eq!(
        parsed["tags"],
        serde_json::json!(["api", "dns"]),
        "теги лежат в metadata массивом: {metadata}"
    );
    assert_eq!(parsed["saga_id"], serde_json::json!("x"), "остальное цело");

    // Пустые теги не создают ключа: иначе metadata каждого узла содержала бы «tags: []» и
    // «пусто» стало бы неотличимо от «поле есть, но пустое».
    let empty: String = conn
        .query_row("SELECT metadata FROM nodes WHERE id = 2", [], |row| {
            row.get(0)
        })
        .expect("metadata");
    assert_eq!(empty, "{}", "{empty}");

    drop(conn);
    let _ = fs::remove_dir_all(&dir);
}

/// После миграции те же команды работают: чтение, фильтр, добавление и снятие.
#[test]
fn the_commands_still_work_after_the_merge() {
    let dir = temp_dir("work");
    seed_v11(&dir);

    let (code, stdout, stderr) = run(&dir, &["migrate"]);
    assert_eq!(code, 0, "{stdout}{stderr}");

    let (code, stdout, stderr) = run(&dir, &["--json", "show", "V12-1"]);
    assert_eq!(code, 0, "{stderr}");
    let node: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(
        node["tags"],
        serde_json::json!(["api", "dns"]),
        "перенесённые теги видны: {node}"
    );
    assert_eq!(
        node["metadata"],
        serde_json::json!({"saga_id": "x"}),
        "свободные поля отдельно от тегов: {node}"
    );

    let (code, stdout, _) = run(&dir, &["ls", "--tag", "dns", "--json"]);
    assert_eq!(code, 0);
    let found: Vec<Value> = serde_json::from_str(&stdout).expect("json");
    assert_eq!(found.len(), 1, "фильтр по перенесённому тегу: {found:?}");

    // Снятие тега и добавление нового — через ту же колонку, что и свободные поля.
    let (code, _, stderr) = run(&dir, &["set", "V12-1", "--untag", "dns", "--tag", "net"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, stdout, _) = run(&dir, &["--json", "show", "V12-1"]);
    assert_eq!(code, 0);
    let node: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(node["tags"], serde_json::json!(["api", "net"]), "{node}");

    // Свободное поле не затирает теги при своей правке.
    let (code, _, stderr) = run(&dir, &["set", "V12-1", "--meta", "owner=team"]);
    assert_eq!(code, 0, "{stderr}");
    let (code, stdout, _) = run(&dir, &["--json", "show", "V12-1"]);
    assert_eq!(code, 0);
    let node: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(
        node["tags"],
        serde_json::json!(["api", "net"]),
        "теги целы: {node}"
    );
    assert_eq!(
        node["metadata"]["owner"],
        serde_json::json!("team"),
        "{node}"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Зарезервированный ключ нельзя задать через `--meta`: теги пишутся только `--tag`.
///
/// Иначе получилось бы два формата одного поля — ровно то, от чего избавлялись слиянием колонок:
/// `--meta tags=api` записал бы строку, а читатель ждёт массив.
#[test]
fn the_reserved_tags_key_is_not_settable_as_plain_metadata() {
    let dir = temp_dir("reserved");
    seed_v11(&dir);
    let (code, _, stderr) = run(&dir, &["migrate"]);
    assert_eq!(code, 0, "{stderr}");

    let (code, _, stderr) = run(&dir, &["set", "V12-1", "--meta", "tags=api"]);
    assert_ne!(code, 0, "запись тегов через --meta обязана отказать");
    assert!(
        stderr.contains("reserved"),
        "отказ называет причину: {stderr}"
    );

    // Своя команда при этом работает.
    let (code, _, stderr) = run(&dir, &["set", "V12-1", "--tag", "api"]);
    assert_eq!(code, 0, "{stderr}");

    let _ = fs::remove_dir_all(&dir);
}

/// Дамп после слияния остаётся читаемым: теги в файле — отдельное поле.
#[test]
fn the_dump_keeps_tags_as_a_separate_field() {
    let dir = temp_dir("dump");
    seed_v11(&dir);
    let (code, _, stderr) = run(&dir, &["migrate"]);
    assert_eq!(code, 0, "{stderr}");

    let (code, stdout, stderr) = run(&dir, &["export"]);
    assert_eq!(code, 0, "{stderr}");
    let dump: Value = serde_json::from_str(&stdout).expect("json");
    let nodes = dump["data"]["nodes"].as_array().expect("узлы");
    let with_tags = nodes
        .iter()
        .find(|node| node["path"] == serde_json::json!("1"))
        .expect("первый узел");
    assert_eq!(
        with_tags["tags"],
        serde_json::json!(["api", "dns"]),
        "в файле теги отдельным полем: {with_tags}"
    );
    assert_eq!(
        with_tags["metadata"]["saga_id"],
        serde_json::json!("x"),
        "{with_tags}"
    );

    let _ = fs::remove_dir_all(&dir);
}
