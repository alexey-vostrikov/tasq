//! Порядок на доске: взятое в руки — первым.
//!
//! Экран отвечает на вопрос «что происходит прямо сейчас», а справочник статусов описывает
//! жизненный цикл: идея → очередь → работа → проверка → закрыто. При порядке справочника
//! `in_progress` оказывается в середине списка, между `todo` и `blocked`, и его приходится
//! искать глазами среди идей.
//!
//! Проверяется порядок колонок и порядок строк внутри «в работе»: арендованное выше, потому что
//! живая аренда — то, что делается сейчас, а узел в работе без аренды обычно означает брошенную
//! сессию. Внутри группы порядок прежний, по адресу: адрес читают и копируют.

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
    let dir = std::env::temp_dir().join(format!("tasq-board-order-{tag}-{nanos}"));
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

fn board(dir: &Path) -> Value {
    let (code, stdout, stderr) = run(dir, &["--json", "board"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    serde_json::from_str(&stdout).expect("board json")
}

fn column<'a>(board: &'a Value, status: &str) -> Option<&'a Value> {
    board["columns"]
        .as_array()?
        .iter()
        .find(|column| column["status"] == status)
}

/// Колонка «в работе» стоит первой, даже когда есть идеи и очередь.
#[test]
fn the_in_progress_column_comes_first() {
    let dir = temp_dir("first");
    assert_eq!(run(&dir, &["init", "--key", "ORD"]).0, 0);
    for title in ["Идея", "В очереди", "В работе"] {
        assert_eq!(run(&dir, &["add", title]).0, 0);
    }
    // Корень проекта — эпик, а у эпика в жизненном цикле нет `todo` (он бывает у задач):
    // очередь эпика называется `planned`. Проверяется порядок, а не матрица, поэтому берём тот
    // статус, который матрица разрешает.
    assert_eq!(run(&dir, &["set", "ORD-2", "--status", "planned"]).0, 0);
    let (code, stdout, stderr) = run(&dir, &["--json", "claim", "ORD-3"]);
    assert_eq!(code, 0, "{stdout}{stderr}");

    let board = board(&dir);
    let statuses: Vec<&str> = board["columns"]
        .as_array()
        .expect("колонки")
        .iter()
        .filter_map(|column| column["status"].as_str())
        .collect();
    assert_eq!(
        statuses.first(),
        Some(&"in_progress"),
        "первой идёт не работа: {statuses:?}"
    );
    // Остальные сохраняют порядок справочника: идея раньше запланированного.
    let idea = statuses.iter().position(|status| *status == "idea");
    let planned = statuses.iter().position(|status| *status == "planned");
    assert!(idea < planned, "порядок справочника сломался: {statuses:?}");
    let _ = fs::remove_dir_all(&dir);
}

/// «В работе» бывает только с живой арендой — поэтому внутри колонки нечего сортировать.
///
/// Это проверка модели, а не сортировки: истёкшая аренда возвращает узел в `planned`/`todo`
/// (`v_node_effective`), и узел «в работе без держателя» увидеть нельзя. Если кто-то снимет это
/// правило, узел останется в колонке с пустым держателем, и тест скажет об этом здесь, а не
/// человек глазами на экране.
#[test]
fn every_row_in_progress_has_a_live_lease() {
    let dir = temp_dir("leased");
    assert_eq!(run(&dir, &["init", "--key", "LEA"]).0, 0);
    for title in ["Первая", "Вторая"] {
        assert_eq!(run(&dir, &["add", title]).0, 0);
    }
    let (code, stdout, stderr) = run(&dir, &["--json", "claim", "LEA-1"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    let lease: Value = serde_json::from_str(&stdout).expect("lease json");
    let token = lease["token"].as_str().expect("token");

    // Обе в работе: вторая тоже под арендой.
    assert_eq!(run(&dir, &["--json", "claim", "LEA-2"]).0, 0);

    let before = board(&dir);
    let working = column(&before, "in_progress").expect("колонка работы");
    for row in working["rows"].as_array().expect("строки") {
        assert!(
            row["lease_holder"].is_string(),
            "узел в работе без живой аренды: {row}"
        );
    }
    // Порядок внутри колонки — по адресу, а не по порядку аренды (вторая арендована позже).
    let ids: Vec<&str> = working["rows"]
        .as_array()
        .expect("строки")
        .iter()
        .filter_map(|row| row["dot_id"].as_str())
        .collect();
    assert_eq!(ids, ["LEA-1", "LEA-2"], "{ids:?}");

    // Аренду LEA-1 просрочиваем — узел обязан уйти из «в работе» в очередь для своего вида.
    let db = dir.join(".tasq").join("tasq.db");
    let conn = rusqlite::Connection::open(&db).expect("база");
    let changed = conn
        .execute(
            "UPDATE attempts SET expires_at = '2000-01-01T00:00:00.000Z' WHERE token = ?1",
            rusqlite::params![token],
        )
        .expect("просрочка аренды");
    assert_eq!(changed, 1, "аренда не нашлась по токену");
    drop(conn);

    let after = board(&dir);
    let working = column(&after, "in_progress").expect("колонка работы");
    let ids: Vec<&str> = working["rows"]
        .as_array()
        .expect("строки")
        .iter()
        .filter_map(|row| row["dot_id"].as_str())
        .collect();
    assert_eq!(
        ids,
        ["LEA-2"],
        "узел с истёкшей арендой остался в работе: {ids:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}
