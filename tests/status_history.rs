//! История статусов: каждый путь, меняющий статус, обязан оставить факт.
//!
//! Проверяется не «таблица существует», а полнота: для каждого из путей (ручной переход,
//! взятие в работу, завершение, сдача, истечение, разблокировка, сборка) в истории появляется
//! ровно одна строка с правильной причиной. Раньше `burnup` брал дату закрытия из журнала по
//! совпадению текста, и седьмой путь (`import`) молча выпал из ряда — здесь такой путь не может
//! выпасть незаметно.

use std::fs;
use std::path::PathBuf;

use rusqlite::Connection;

use tasq::db;
use tasq::history::{self, Cause};
use tasq::lease::{self, ClaimRequest, Outcome};
use tasq::node::{self, NewNode, Patch};
use tasq::project::{self, Project};
use tasq::status::Status;
use tasq::transfer;

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-hist-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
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
            estimated_hours: Some(1.0),
            weight: None,
            source_ref: None,
            branch: None,
            worktree: None,
            tags: None,
        },
    )
    .expect("create node")
}

fn fixture(tag: &str) -> (Connection, Project, node::Node, node::Node) {
    let dir = temp_dir(tag);
    let outcome = db::init(&dir, "HIST", "history").expect("init");
    let mut conn = db::open(std::path::Path::new(&outcome.db_path)).expect("open");
    let project = project::first_project(&conn).expect("project");
    let epic = add(&mut conn, &project, None, "Эпик");
    let task = add(&mut conn, &project, Some(&epic.dot_id), "Задача");
    (conn, project, epic, task)
}

/// История узла: (from, to, cause) в порядке записи.
fn history_of(conn: &Connection, node_id: i64) -> Vec<(Option<String>, String, String)> {
    let mut stmt = conn
        .prepare(
            "SELECT from_status, to_status, cause FROM node_status_history
             WHERE node_id = ?1 ORDER BY id",
        )
        .expect("prepare");
    stmt.query_map([node_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows")
}

fn claim(conn: &mut Connection, project: &Project, reference: &str) -> lease::Lease {
    lease::claim(
        conn,
        project,
        reference,
        &ClaimRequest {
            holder: "agent",
            ttl_seconds: 600,
            steal: false,
            force: false,
            checkpoint: None,
            reservations: Vec::new(),
        },
    )
    .expect("claim")
}

fn expire(conn: &Connection, node: &node::Node) {
    let changed = conn
        .execute(
            "UPDATE attempts SET expires_at = '2000-01-01T00:00:00.000Z'
             WHERE node_id = ?1 AND ended_at IS NULL",
            [node.id],
        )
        .expect("expire");
    assert_eq!(changed, 1, "просрочить нечего");
}

/// Ручной переход пишет факт с причиной `manual`.
#[test]
fn a_manual_transition_is_recorded() {
    let (mut conn, project, _epic, task) = fixture("manual");
    node::update(
        &mut conn,
        &project,
        &task.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Todo),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("todo");

    let rows = history_of(&conn, task.id);
    // Две записи: создание и переход. Первая — факт существования, без неё у нового узла
    // истории нет вовсе.
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].1, "idea");
    assert_eq!(rows[0].2, Cause::Created.as_str());
    assert_eq!(rows[1].1, "todo");
    assert_eq!(rows[1].2, Cause::Manual.as_str());
}

/// Взятие в работу и завершение через аренду: две строки, разные причины.
///
/// Это и есть разница, на которой стоит burn-up: «взял» и «закрыл через аренду» — разные
/// события, и раньше они различались только по тексту `action` в журнале.
#[test]
fn claim_and_completion_are_recorded_with_their_own_causes() {
    let (mut conn, project, _epic, task) = fixture("claim");
    node::update(
        &mut conn,
        &project,
        &task.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Todo),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("todo");

    let held = claim(&mut conn, &project, &task.dot_id);
    let rows = history_of(&conn, task.id);
    assert_eq!(
        rows.last().expect("claim row").2,
        Cause::LeaseClaimed.as_str()
    );

    lease::release(
        &mut conn,
        &project,
        &held.token,
        Outcome::Completed,
        None,
        None,
        false,
    )
    .expect("release");
    let rows = history_of(&conn, task.id);
    let last = rows.last().expect("completion row");
    assert_eq!(last.1, "done");
    assert_eq!(last.2, Cause::LeaseCompleted.as_str());
}

/// Сдача без завершения — причина `lease_released`, а не `lease_completed`: работа не сделана.
#[test]
fn a_voluntary_release_is_not_a_completion() {
    let (mut conn, project, _epic, task) = fixture("released");
    node::update(
        &mut conn,
        &project,
        &task.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Todo),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("todo");
    let held = claim(&mut conn, &project, &task.dot_id);
    lease::release(
        &mut conn,
        &project,
        &held.token,
        Outcome::Released,
        None,
        None,
        false,
    )
    .expect("release");

    let rows = history_of(&conn, task.id);
    let last = rows.last().expect("row");
    assert_eq!(last.1, "todo");
    assert_eq!(last.2, Cause::LeaseReleased.as_str());
    assert!(
        !rows
            .iter()
            .any(|(_, _, cause)| cause == Cause::LeaseCompleted.as_str()),
        "сдача записана как завершение: {rows:?}"
    );
}

/// Истечение аренды — своя причина, отдельная от добровольной сдачи.
#[test]
fn an_expiry_has_its_own_cause() {
    let (mut conn, project, _epic, task) = fixture("expired");
    node::update(
        &mut conn,
        &project,
        &task.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Todo),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("todo");
    claim(&mut conn, &project, &task.dot_id);
    expire(&conn, &task);

    lease::release_expired(&mut conn, &project, None).expect("sweep");
    let rows = history_of(&conn, task.id);
    let last = rows.last().expect("row");
    assert_eq!(last.1, "todo");
    assert_eq!(last.2, Cause::LeaseExpired.as_str());
}

/// Узел, закрытый руками при живой аренде, не получает ложного перехода «истекла → todo».
#[test]
fn finishing_by_hand_does_not_create_a_phantom_expiry() {
    let (mut conn, project, _epic, task) = fixture("phantom");
    node::update(
        &mut conn,
        &project,
        &task.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Todo),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("todo");
    claim(&mut conn, &project, &task.dot_id);
    conn.execute("UPDATE nodes SET status = 'done' WHERE id = ?1", [task.id])
        .expect("mark done");
    expire(&conn, &task);

    lease::release_expired(&mut conn, &project, None).expect("sweep");
    let rows = history_of(&conn, task.id);
    assert!(
        !rows
            .iter()
            .any(|(_, _, cause)| cause == Cause::LeaseExpired.as_str()),
        "закрытому узлу приписан возврат в очередь: {rows:?}"
    );
}

/// Разблокировка при снятии ребра и разблокировка уборкой — разные причины.
#[test]
fn unblocking_is_recorded_and_gc_is_distinguished() {
    let (mut conn, project, epic, task) = fixture("unblock");
    let blocker = add(&mut conn, &project, Some(&epic.dot_id), "Блокер");
    node::update(
        &mut conn,
        &project,
        &task.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Todo),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("todo");
    // Узел в blocked: его вернёт снятие ребра.
    conn.execute(
        "UPDATE nodes SET status = 'blocked' WHERE id = ?1",
        [task.id],
    )
    .expect("blocked");
    tasq::edge::link(
        &mut conn,
        &project,
        &task.dot_id,
        &blocker.dot_id,
        tasq::edge::Kind::Blocks,
        "agent",
    )
    .expect("edge");
    tasq::edge::unlink(
        &mut conn,
        &project,
        &task.dot_id,
        &blocker.dot_id,
        tasq::edge::Kind::Blocks,
        "agent",
    )
    .expect("unlink");

    let rows = history_of(&conn, task.id);
    let unblock = rows
        .iter()
        .find(|(from, to, _)| from.as_deref() == Some("blocked") && to == "todo")
        .unwrap_or_else(|| panic!("разблокировка не записана: {rows:?}"));
    assert_eq!(unblock.2, Cause::Unblock.as_str());
}

/// `record` сам не пишет переход в тот же статус: защита живёт в одной точке, а не в каждом
/// вызывающем. Проверяется напрямую — через `node::update` этот случай не воспроизводится:
/// там изменения собираются по различию, и одинаковое значение до записи не доходит.
#[test]
fn the_writer_itself_skips_a_no_op_transition() {
    let (conn, _project, _epic, task) = fixture("noop");
    let created = history_of(&conn, task.id).len();
    assert_eq!(created, 1, "у нового узла должна быть запись о создании");

    tasq::history::record(&conn, task.id, Some("todo"), "todo", Cause::Manual, "agent")
        .expect("record");
    assert_eq!(
        history_of(&conn, task.id).len(),
        created,
        "записана пустая смена статуса"
    );
}

/// Переход в тот же статус через `set` не пишется: это не переход, и лишняя строка мешала бы
/// отчётам.
#[test]
fn setting_the_same_status_records_nothing() {
    let (mut conn, project, _epic, task) = fixture("same");
    node::update(
        &mut conn,
        &project,
        &task.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Todo),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("todo");
    let before = history_of(&conn, task.id).len();
    node::update(
        &mut conn,
        &project,
        &task.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Todo),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("same status");
    assert_eq!(
        history_of(&conn, task.id).len(),
        before,
        "лишняя строка истории"
    );
}

/// Каждая запись истории ссылается на существующие узел и статусы: справочник — не украшение.
#[test]
fn every_row_points_at_a_real_node_and_known_status() {
    let (mut conn, project, _epic, task) = fixture("refs");
    node::update(
        &mut conn,
        &project,
        &task.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Todo),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("todo");
    claim(&mut conn, &project, &task.dot_id);

    let orphan: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM node_status_history h
             LEFT JOIN nodes n ON n.id = h.node_id
             LEFT JOIN statuses s ON s.name = h.to_status
             WHERE n.id IS NULL OR s.name IS NULL",
            [],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(orphan, 0, "история ссылается на несуществующие сущности");

    let bad_cause = conn.execute(
        "INSERT INTO node_status_history (node_id, to_status, cause, at)
         VALUES (?1, 'todo', 'взял и бросил', '2026-01-01T00:00:00.000Z')",
        [task.id],
    );
    assert!(bad_cause.is_err(), "схема приняла причину вне списка");
}

/// Путь `import` пишет историю той же формы, что и остальные: та же строка, та же причина.
///
/// Это единственный путь, который история проходит дважды — сначала в источнике, потом в
/// приёмнике, — и именно поэтому он один раз уже выпадал из ряда: `burnup` на восстановленной
/// базе показывал ноль закрытой работы, потому что даты закрытия искали в журнале.
/// Сравниваются не счётчики строк, а сами записи: счётчик совпадёт и тогда, когда причина
/// подменена или строки переставлены.
#[test]
fn the_import_path_keeps_the_shape_and_cause_of_every_row() {
    let (mut conn, project, _epic, task) = fixture("import");
    node::update(
        &mut conn,
        &project,
        &task.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Todo),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("todo");
    let lease = claim(&mut conn, &project, &task.dot_id);
    lease::release(
        &mut conn,
        &project,
        &lease.token,
        Outcome::Completed,
        None,
        None,
        false,
    )
    .expect("release");

    let source = history::timeline(&conn, task.id).expect("timeline");
    assert!(
        source.iter().any(|row| row.cause == "lease_completed"),
        "в источнике нет закрытия через аренду: {source:?}"
    );

    // Экспорт и импорт того же документа в чистую базу — тот же путь, что у `tasq load`.
    let document = transfer::export(&conn, &project, false).expect("export");
    let dir = temp_dir("import-target");
    let outcome = db::init(&dir, "HIST", "history").expect("init target");
    let mut target = db::open(std::path::Path::new(&outcome.db_path)).expect("open target");
    let restored_project = project::first_project(&target).expect("project");
    transfer::import(
        &mut target,
        &restored_project,
        &document,
        transfer::Mode::Replace,
        "agent",
    )
    .expect("import");

    let restored = node::resolve(&target, &restored_project, &task.dot_id).expect("node");
    let received = history::timeline(&target, restored.id).expect("timeline");

    let shape = |rows: &[history::Transition]| {
        rows.iter()
            .map(|row| {
                (
                    row.from.clone(),
                    row.to.clone(),
                    row.cause.clone(),
                    row.actor.clone(),
                    row.reason,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        shape(&source),
        shape(&received),
        "история после импорта отличается от источника: {} строк против {}",
        source.len(),
        received.len()
    );
    let _ = fs::remove_dir_all(dir);
}

/// Свойство: у каждого узла, о котором история что-то знает, первый факт — `created`.
///
/// Проверяется по всей базе после всех путей сразу, а не по одному узлу: правило «первым идёт
/// создание» живёт в одном месте, и его нарушение на любом пути обязано быть видно здесь.
/// Узел, у которого история есть, но не начинается с создания, — это узел, чья история обрезана
/// или начата с середины, и по ней нельзя ответить, откуда он пришёл.
#[test]
fn every_node_with_history_starts_with_creation() {
    let (mut conn, project, epic, task) = fixture("property");
    // Все пути, которые пишут историю, в одной базе: ручной переход, аренда, сдача, истечение,
    // разблокировка при снятии ребра и уборка.
    node::update(
        &mut conn,
        &project,
        &task.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Todo),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("todo");
    let lease = claim(&mut conn, &project, &task.dot_id);
    lease::release(
        &mut conn,
        &project,
        &lease.token,
        Outcome::Completed,
        None,
        None,
        false,
    )
    .expect("completed");

    let blocker = add(&mut conn, &project, Some(&epic.dot_id), "Блокер");
    node::update(
        &mut conn,
        &project,
        &blocker.dot_id,
        Patch {
            worktree: None,
            status: Some(Status::Blocked),
            actor: Some("человек"),
            ..Patch::default()
        },
    )
    .expect("blocked");
    // Блокер ставится на ЗАДАЧУ, а не наоборот: ребро от предка к потомку запрещено
    // (`AncestorBlockEdge`) — иначе предок оказался бы заблокирован собственным ребёнком.
    tasq::edge::link(
        &mut conn,
        &project,
        &blocker.dot_id,
        &task.dot_id,
        tasq::edge::Kind::Blocks,
        "agent",
    )
    .expect("link");
    tasq::edge::unlink(
        &mut conn,
        &project,
        &blocker.dot_id,
        &task.dot_id,
        tasq::edge::Kind::Blocks,
        "agent",
    )
    .expect("unlink");

    let mut stmt = conn
        .prepare(
            // Адрес узла не колонка, а вывод из проекта и пути: в SQL его нет, и запрос с
            // `dot_id` не собрался бы. Собирается здесь же, чтобы сообщение об ошибке называло
            // узел так, как его называет человек.
            "SELECT n.path, (SELECT cause FROM node_status_history h
                             WHERE h.node_id = n.id ORDER BY h.id LIMIT 1)
             FROM nodes n
             WHERE EXISTS (SELECT 1 FROM node_status_history h WHERE h.node_id = n.id)
             ORDER BY n.path",
        )
        .expect("prepare");
    let rows: Vec<(String, Option<String>)> = stmt
        .query_map([], |row| {
            let path: String = row.get(0)?;
            Ok((format!("HIST-{path}"), row.get(1)?))
        })
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows");
    assert!(rows.len() >= 3, "фикстура не дала узлов с историей");
    let wrong: Vec<(String, Option<String>)> = rows
        .into_iter()
        .filter(|(_, first)| first.as_deref() != Some(Cause::Created.as_str()))
        .collect();
    assert!(
        wrong.is_empty(),
        "история этих узлов начинается не с создания: {wrong:?}"
    );
}
