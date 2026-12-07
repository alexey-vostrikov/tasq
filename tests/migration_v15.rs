//! Миграция v14 → v15: заметки уезжают в комментарии, таблица `notes` уходит.
//!
//! Проверяется то, ради чего миграция делается: ни одна заметка, привязанная к узлу, не
//! теряется и остаётся узнаваемой (тип — префиксом), заметка без узла называется числом в
//! журнале вместо тихой потери, а повторный прогон миграций на той же базе ничего не меняет.

use std::fs;
use std::path::PathBuf;

use rusqlite::Connection;

use tasq::db;

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-v15-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// База «как до обновления»: схема v14 и заметки обоих видов — привязанная к узлу и без него.
fn seed_v14(db_path: &std::path::Path) {
    fs::create_dir_all(db_path.parent().expect("db dir")).expect("db dir");
    let conn = Connection::open(db_path).expect("create v14 db");
    // Схему собираем теми же файлами миграций, что и продукт, до 14-й включительно.
    for sql in [
        include_str!("../migrations/0001_init.sql"),
        include_str!("../migrations/0002_search_and_time.sql"),
        include_str!("../migrations/0003_status_funnel.sql"),
        include_str!("../migrations/0004_status_registry.sql"),
        include_str!("../migrations/0005_expired_lease.sql"),
        include_str!("../migrations/0006_history_cause.sql"),
        include_str!("../migrations/0007_history_created.sql"),
        include_str!("../migrations/0008_progress_cycle_guard.sql"),
        include_str!("../migrations/0009_sibling_uniqueness.sql"),
        include_str!("../migrations/0011_comments_search.sql"),
        include_str!("../migrations/0012_tags_into_metadata.sql"),
        include_str!("../migrations/0013_global_template_unique.sql"),
        include_str!("../migrations/0014_worktree.sql"),
    ] {
        conn.execute_batch(sql).expect("шаг схемы");
    }
    // v10 несёт подстановку предела глубины — как в `db::migrations`.
    conn.execute_batch(
        &include_str!("../migrations/0010_progress_budget.sql")
            .replace("__MAX_DEPTH__", &tasq::node::MAX_DEPTH.to_string()),
    )
    .expect("v10");
    conn.execute_batch(
        r#"
        INSERT INTO meta (key, value) VALUES ('schema_version', '14');
        INSERT INTO projects (id, key, name, status, timezone, tags, metadata, created_at, updated_at)
          VALUES (1, 'V14DC', 'до миграции', 'active', 'UTC', '[]', '{}',
                  '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
        INSERT INTO nodes (id, project_id, parent_id, depth, seq, path, kind, title, status,
                           weight, created_at, updated_at)
          VALUES (1, 1, NULL, 1, 1, '1', 'epic', 'Эпик', 'todo', 1,
                  '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
        -- Привязанная заметка: она обязана стать комментарием.
        INSERT INTO notes (project_id, node_id, title, content, note_type, created_at, updated_at)
          VALUES (1, 1, 'Выбрали WAL', 'параллельные читатели', 'decision',
                  '2026-01-02T10:00:00.000Z', '2026-01-02T10:00:00.000Z');
        -- Заметка без узла: комментировать нечего, но потеря должна быть названа.
        INSERT INTO notes (project_id, node_id, title, content, note_type, created_at, updated_at)
          VALUES (1, NULL, 'Общая', 'без узла', 'general',
                  '2026-01-03T10:00:00.000Z', '2026-01-03T10:00:00.000Z');
        "#,
    )
    .expect("данные v14");
}

#[test]
fn notes_become_comments_and_the_table_goes() {
    let dir = temp_dir("move");
    let path = dir.join("tasq.db");
    seed_v14(&path);

    let outcome = db::migrate(&path).expect("migrate");
    // До поддерживаемой, а не до 15: миграция v15 — один шаг, и следующая за ней (v16) обязана
    // примениться тем же прогоном. Число шагов здесь не проверяется, проверяется результат.
    assert_eq!(
        outcome.to,
        db::SUPPORTED_SCHEMA_VERSION,
        "схема не поднялась до поддерживаемой версии"
    );
    assert!(outcome.to >= 15, "v15 не применена");

    let conn = Connection::open(&path).expect("open");
    // Заметки с узлом стали комментариями, тип сохранён префиксом, дата — исходная.
    let (author, content, created): (String, String, String) = conn
        .query_row(
            "SELECT author, content, created_at FROM comments ORDER BY id LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("комментарий из заметки");
    assert_eq!(author, "migrated");
    assert!(content.starts_with("[decision] Выбрали WAL"), "{content}");
    assert!(content.contains("параллельные читатели"), "{content}");
    assert_eq!(created, "2026-01-02T10:00:00.000Z", "дата не сохранена");

    // Заметка без узла не породила комментарий, но названа в журнале.
    let comments: i64 = conn
        .query_row("SELECT COUNT(*) FROM comments", [], |row| row.get(0))
        .expect("счёт комментариев");
    assert_eq!(comments, 1, "комментарий без узла создать нельзя");
    let summary: String = conn
        .query_row(
            "SELECT summary FROM activity_log WHERE entity_type = 'note' AND action = 'import'",
            [],
            |row| row.get(0),
        )
        .expect("запись о потерянной заметке");
    assert!(
        summary.contains("1"),
        "число потерянных не названо: {summary}"
    );

    // Таблицы больше нет — и её индекса тоже.
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('notes','notes_fts')",
            [],
            |row| row.get(0),
        )
        .expect("схема");
    assert_eq!(tables, 0, "таблица notes осталась в схеме");
}

#[test]
fn a_second_migrate_changes_nothing() {
    let dir = temp_dir("again");
    let path = dir.join("tasq.db");
    seed_v14(&path);
    db::migrate(&path).expect("первая миграция");

    let before: String = {
        let conn = Connection::open(&path).expect("open");
        conn.query_row("SELECT content FROM comments", [], |row| row.get(0))
            .expect("комментарий")
    };
    let outcome = db::migrate(&path).expect("вторая миграция");
    assert!(!outcome.applied, "повторный прогон что-то применил");

    let conn = Connection::open(&path).expect("open");
    let after: String = conn
        .query_row("SELECT content FROM comments", [], |row| row.get(0))
        .expect("комментарий");
    assert_eq!(before, after, "повторный прогон переписал данные");
    let comments: i64 = conn
        .query_row("SELECT COUNT(*) FROM comments", [], |row| row.get(0))
        .expect("счёт");
    assert_eq!(comments, 1, "комментарий задвоился");
}
