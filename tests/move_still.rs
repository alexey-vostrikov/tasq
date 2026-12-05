//! Перенос, который ничего не переносит: `mv` в тот же родитель и `mv` корня в корень.
//!
//! Правило владельца (TASQDEV-29.1): «mv в тот же родитель ничего не меняет». Адрес — это
//! идентификатор, на который ссылаются комментарии, заметки, ветки git и чужие системы, поэтому
//! операция, не изменившая ни родителя, ни порядок, не имеет права его переписывать. Дефект был
//! не в косметике ответа: `mv TASQ-1.1 --parent TASQ-1` возвращал TASQ-1.2 и ломал ссылки молча.
//!
//! Проверяется и обратное — что правка не сделала перенос безобидным вообще: в чужой занятый
//! номер узел по-прежнему уезжает на следующий свободный, а `--renumber` меняет адрес осознанно.

use std::fs;
use std::path::PathBuf;

use rusqlite::Connection;

use tasq::db;
use tasq::node::{self, NewNode};
use tasq::project::{self, Project};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-move-still-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn fixture(tag: &str) -> (Connection, Project) {
    let dir = temp_dir(tag);
    let outcome = db::init(&dir, "TASQ", "demo").expect("init");
    let conn = db::open(std::path::Path::new(&outcome.db_path)).expect("open");
    let project = project::first_project(&conn).expect("project");
    (conn, project)
}

fn add(conn: &mut Connection, project: &Project, parent: Option<&str>, title: &str) -> node::Node {
    node::create(
        conn,
        project,
        NewNode {
            parent,
            title,
            kind: None,
            description: None,
            priority: None,
            due_date: None,
            estimated_hours: None,
            weight: None,
            source_ref: None,
            branch: None,
            worktree: None,
            tags: None,
        },
    )
    .expect("create node")
}

/// Перенос в тот же родитель: адрес, номер и время правки остаются прежними.
#[test]
fn moving_into_the_same_parent_changes_nothing() {
    let (mut conn, project) = fixture("same-parent");
    let epic = add(&mut conn, &project, None, "эпик");
    let task = add(&mut conn, &project, Some(&epic.dot_id), "задача");
    assert_eq!(task.dot_id, "TASQ-1.1");

    let moved = node::move_node(&mut conn, &project, &task.dot_id, Some(&epic.dot_id), false)
        .expect("перенос в тот же родитель — законная команда");

    assert_eq!(moved.dot_id, "TASQ-1.1", "адрес изменился");
    assert_eq!(moved.id, task.id);
    assert_eq!(moved.path, task.path);
    assert_eq!(moved.seq, task.seq);
    // Время правки не сдвинулось: «ничего не меняет» — это и запись в базе тоже.
    assert_eq!(
        moved.updated_at, task.updated_at,
        "перенос без переноса всё-таки записал узел"
    );
}

/// Корневой узел, перенесённый «в корень», остаётся с прежним адресом.
#[test]
fn moving_a_root_node_to_the_root_changes_nothing() {
    let (mut conn, project) = fixture("root");
    let first = add(&mut conn, &project, None, "первый");
    let second = add(&mut conn, &project, None, "второй");
    assert_eq!(first.dot_id, "TASQ-1");

    let moved = node::move_node(&mut conn, &project, &first.dot_id, None, false).expect("перенос");
    assert_eq!(moved.dot_id, "TASQ-1");
    assert_eq!(moved.updated_at, first.updated_at);
    // Сосед не поехал: в корне никто не переупорядочивался.
    let neighbour = node::resolve(&conn, &project, &second.dot_id).expect("сосед на месте");
    assert_eq!(neighbour.dot_id, "TASQ-2");
}

/// `--renumber` меняет адрес осознанно — это не тихий побочный эффект, а просьба.
#[test]
fn renumbering_into_the_same_parent_does_change_the_address() {
    let (mut conn, project) = fixture("renumber");
    let epic = add(&mut conn, &project, None, "эпик");
    let task = add(&mut conn, &project, Some(&epic.dot_id), "задача");
    assert_eq!(task.dot_id, "TASQ-1.1");

    let moved = node::move_node(&mut conn, &project, &task.dot_id, Some(&epic.dot_id), true)
        .expect("перенос с переименованием");
    assert_eq!(moved.dot_id, "TASQ-1.2");
    assert_eq!(moved.id, task.id, "узел тот же, изменился только адрес");
}

/// Занятый номер у настоящего нового родителя по-прежнему уводит на следующий свободный.
///
/// Это сторож против чрезмерной правки: исключив сам узел из проверки занятости, легко сделать
/// безобидными все переносы подряд, и тогда два узла получили бы один адрес.
#[test]
fn a_taken_number_under_another_parent_still_moves_aside() {
    let (mut conn, project) = fixture("taken");
    let first = add(&mut conn, &project, None, "первый");
    let second = add(&mut conn, &project, None, "второй");
    let under_first = add(&mut conn, &project, Some(&first.dot_id), "под первым");
    let visitor = add(&mut conn, &project, Some(&second.dot_id), "гость");
    assert_eq!(under_first.dot_id, "TASQ-1.1");
    assert_eq!(visitor.dot_id, "TASQ-2.1");

    let moved = node::move_node(
        &mut conn,
        &project,
        &visitor.dot_id,
        Some(&first.dot_id),
        false,
    )
    .expect("перенос под занятый родитель");
    assert_eq!(
        moved.dot_id, "TASQ-1.2",
        "номер 1.1 занят другим узлом — гость обязан уехать на свободный"
    );
}

/// На поверхности это не ошибка: `mv` в тот же родитель завершается кодом 0 и не меняет адрес.
///
/// Отказ здесь был бы неправ: команда законная, и повтор набранного `mv` — обычное дело. Но и
/// «успех с новым адресом» неправ: он ломает ссылки. Проверяется именно тройка «код 0, адрес тот
/// же, вывод называет тот же узел» — иначе правку легко сделать отказом и не заметить.
#[test]
fn a_move_into_the_same_parent_succeeds_on_the_surface() {
    use std::process::Command;
    let dir = temp_dir("cli");
    let bin = env!("CARGO_BIN_EXE_tasq");
    let run = |args: &[&str]| {
        let out = Command::new(bin)
            .current_dir(&dir)
            .args(args)
            .output()
            .expect("run tasq");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    };

    let (code, ..) = run(&["init"]);
    assert_eq!(code, 0, "init");
    let (code, out, err) = run(&["add", "эпик"]);
    assert_eq!(code, 0, "add эпик: {err}");
    assert!(out.contains("TASQ-1"), "{out}");
    let (code, out, err) = run(&["add", "задача", "--parent", "TASQ-1"]);
    assert_eq!(code, 0, "add задача: {err}");
    assert!(out.contains("TASQ-1.1"), "{out}");

    let (code, out, err) = run(&["mv", "TASQ-1.1", "--parent", "TASQ-1"]);
    assert_eq!(
        code, 0,
        "mv в тот же родитель не должен быть ошибкой: {err}"
    );
    assert!(
        out.contains("TASQ-1.1"),
        "адрес изменился от переноса, который ничего не переносил: {out}"
    );
    assert!(
        !out.contains("TASQ-1.2"),
        "узел уехал на следующий свободный номер: {out}"
    );
}
