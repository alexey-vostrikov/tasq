//! Оценка контейнера — из детей, а не из своей колонки.
//!
//! Два числа об одном и том же (руками выставленное у эпика и сумма детей) — это две версии
//! ответа, и в план попадала та, которая случайно лежала в колонке: открытая работа RRL — 9
//! эпиков на 40 ч против 47 задач на 285 ч.
//!
//! Проверяется, что сумма следует за деревом: после переноса узла в другой эпик, после
//! архивации ветки и после мягкого удаления. Считать её в колонке нельзя — она разошлась бы с
//! детьми после первого же переноса, и расхождение никто бы не заметил.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;

use tasq::db;
use tasq::lease::{self, Outcome};
use tasq::node::{self, NewNode};
use tasq::project::{self, Project};

fn fixture(tag: &str) -> (PathBuf, Connection, Project) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir: PathBuf = std::env::temp_dir().join(format!("tasq-est-child-{tag}-{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    let outcome = db::init(&dir, "EST", "оценки из детей").expect("init");
    let conn = db::open(Path::new(&outcome.db_path)).expect("open");
    let project = project::first_project(&conn).expect("project");
    (dir, conn, project)
}

fn add(
    conn: &mut Connection,
    project: &Project,
    parent: Option<&str>,
    title: &str,
    hours: Option<f64>,
) -> String {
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
            estimated_hours: hours,
            weight: None,
            source_ref: None,
            branch: None,
            worktree: None,
            tags: None,
        },
    )
    .expect("create node")
    .dot_id
}

fn reread(conn: &Connection, project: &Project, reference: &str) -> node::Node {
    node::resolve(conn, project, reference).expect("node")
}

/// Лист без детей: своя оценка — и есть оценка.
#[test]
fn a_leaf_uses_its_own_estimate() {
    let (_dir, mut conn, project) = fixture("leaf");
    let epic = add(&mut conn, &project, None, "Эпик", None);
    let task = add(&mut conn, &project, Some(&epic), "Задача", Some(6.5));

    let node = reread(&conn, &project, &task);
    assert!(!node.estimate_is_derived(), "у листа нет детей");
    assert_eq!(node.estimate(), Some(6.5));
    assert_eq!(node.child_hours, None, "нет детей — нет и суммы");
}

/// Контейнер: сумма детей, а своё значение не показывается.
#[test]
fn an_epic_sums_its_children_and_ignores_its_own_number() {
    let (_dir, mut conn, project) = fixture("sum");
    let epic = add(&mut conn, &project, None, "Эпик", Some(99.0));
    add(&mut conn, &project, Some(&epic), "Первая", Some(2.0));
    add(&mut conn, &project, Some(&epic), "Вторая", Some(3.5));

    let node = reread(&conn, &project, &epic);
    assert!(node.estimate_is_derived());
    assert_eq!(node.estimate(), Some(5.5), "сумма детей, а не 99");
    assert_eq!(
        node.estimated_hours,
        Some(99.0),
        "своё значение остаётся в базе: экран его не показывает, но и не стирает"
    );
}

/// Дети без оценок: сумма — ноль, и это отличается от «детей нет».
#[test]
fn children_without_estimates_sum_to_zero_not_to_nothing() {
    let (_dir, mut conn, project) = fixture("zero");
    let epic = add(&mut conn, &project, None, "Эпик", None);
    add(&mut conn, &project, Some(&epic), "Без оценки", None);

    let node = reread(&conn, &project, &epic);
    assert_eq!(
        node.child_hours,
        Some(0.0),
        "дети есть, ни один не оценён — это ноль, а не отсутствие"
    );
    assert_eq!(node.estimate(), Some(0.0));
}

/// Перенос узла между эпиками: сумма следует за деревом, а не остаётся на старом месте.
#[test]
fn a_move_takes_the_hours_with_it() {
    let (_dir, mut conn, project) = fixture("move");
    let first = add(&mut conn, &project, None, "Первый", None);
    let second = add(&mut conn, &project, None, "Второй", None);
    let task = add(&mut conn, &project, Some(&first), "Задача", Some(4.0));

    assert_eq!(reread(&conn, &project, &first).estimate(), Some(4.0));
    assert_eq!(reread(&conn, &project, &second).child_hours, None);

    node::move_node(&mut conn, &project, &task, Some(&second), false).expect("перенос");

    assert_eq!(
        reread(&conn, &project, &first).child_hours,
        None,
        "у первого эпика детей не осталось"
    );
    assert_eq!(
        reread(&conn, &project, &second).estimate(),
        Some(4.0),
        "часы уехали вместе с задачей"
    );
}

/// Архивация ветки: работа не удалена, поэтому и часы остаются в сумме.
#[test]
fn archiving_a_branch_keeps_its_hours() {
    let (_dir, mut conn, project) = fixture("archive");
    let epic = add(&mut conn, &project, None, "Эпик", None);
    let task = add(&mut conn, &project, Some(&epic), "Задача", Some(7.0));

    node::archive(&mut conn, &project, &task, false).expect("архив");
    assert_eq!(
        reread(&conn, &project, &epic).estimate(),
        Some(7.0),
        "архив — это «не работаем сейчас», а не «работы не было»"
    );
}

/// Мягкое удаление: узел перестаёт быть частью поддерева, и часы уходят из суммы.
#[test]
fn a_soft_deleted_child_leaves_the_sum() {
    let (_dir, mut conn, project) = fixture("delete");
    let epic = add(&mut conn, &project, None, "Эпик", None);
    let keep = add(&mut conn, &project, Some(&epic), "Остаётся", Some(1.5));
    let gone = add(&mut conn, &project, Some(&epic), "Удаляется", Some(8.0));

    node::delete(&mut conn, &project, &gone).expect("удаление");

    let node = reread(&conn, &project, &epic);
    assert_eq!(node.estimate(), Some(1.5), "в сумме только живой узел");
    assert_eq!(
        reread(&conn, &project, &keep).estimate(),
        Some(1.5),
        "живой ребёнок считает по себе"
    );
}

/// Закрытая часть названа отдельно: сумма — входной факт, остаток — арифметика из него.
#[test]
fn the_open_part_is_named_next_to_the_total() {
    let (_dir, mut conn, project) = fixture("open");
    let epic = add(&mut conn, &project, None, "Эпик", None);
    let done = add(&mut conn, &project, Some(&epic), "Закрыта", Some(2.0));
    add(&mut conn, &project, Some(&epic), "Открыта", Some(3.0));

    // Закрытие идёт тем же путём, что у человека: взять и завершить. Матрица переходов
    // запрещает `idea → done`, и обходить её в тесте ради удобства значило бы проверять
    // состояние, которого в базе не бывает.
    let held = lease::claim(
        &mut conn,
        &project,
        &done,
        &lease::ClaimRequest {
            holder: "agent",
            ttl_seconds: 600,
            steal: false,
            force: false,
            checkpoint: None,
            reservations: Vec::new(),
        },
    )
    .expect("взять в работу");
    lease::release(
        &mut conn,
        &project,
        &held.token,
        Outcome::Completed,
        None,
        None,
        false,
    )
    .expect("закрыть");

    let node = reread(&conn, &project, &epic);
    assert_eq!(node.child_hours, Some(5.0), "сумма по всему поддереву");
    assert_eq!(node.child_done_hours, Some(2.0));
    assert_eq!(node.estimate_open(), Some(3.0), "остаток — разность фактов");
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tasq")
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

/// `show` говорит, откуда цифра, и не печатает своё значение рядом с суммой.
#[test]
fn show_names_the_children_as_the_source() {
    let (dir, conn, _project) = fixture("show");
    drop(conn);
    assert_eq!(run(&dir, &["add", "Эпик", "--estimate", "99"]).0, 0);
    assert_eq!(
        run(
            &dir,
            &["add", "Задача", "--parent", "EST-1", "--estimate", "2"]
        )
        .0,
        0
    );
    assert_eq!(
        run(
            &dir,
            &["add", "Вторая", "--parent", "EST-1", "--estimate", "3.5"]
        )
        .0,
        0
    );

    let (code, stdout, stderr) = run(&dir, &["show", "EST-1"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("estimate  5.5h из детей"),
        "сумма детей не названа: {stdout}"
    );
    assert!(
        !stdout.contains("estimate  99h"),
        "своё значение показано рядом с суммой: {stdout}"
    );
    assert!(
        stdout.contains("99h не в счёте"),
        "молчание о своём значении скрывает, что оно есть: {stdout}"
    );
}

/// `set --estimate` на узле с детьми предупреждает: значение сохранится, но не покажется.
#[test]
fn setting_an_estimate_on_a_container_warns_instead_of_lying() {
    let (dir, conn, _project) = fixture("warn");
    drop(conn);
    assert_eq!(run(&dir, &["add", "Эпик"]).0, 0);
    assert_eq!(
        run(
            &dir,
            &["add", "Задача", "--parent", "EST-1", "--estimate", "2"]
        )
        .0,
        0
    );

    let (code, _stdout, stderr) = run(&dir, &["set", "EST-1", "--estimate", "40"]);
    assert_eq!(code, 0, "это не отказ: значение сохраняется");
    assert!(
        stderr.contains("есть дети"),
        "предупреждения нет, цифра принята молча: {stderr}"
    );
    assert!(
        stderr.contains("2h"),
        "не названа настоящая сумма: {stderr}"
    );
}

/// Лист предупреждения не получает: у него своё значение и есть истина.
#[test]
fn setting_an_estimate_on_a_leaf_is_silent() {
    let (dir, conn, _project) = fixture("leaf-set");
    drop(conn);
    assert_eq!(run(&dir, &["add", "Эпик"]).0, 0);
    assert_eq!(run(&dir, &["add", "Задача", "--parent", "EST-1"]).0, 0);

    let (code, _stdout, stderr) = run(&dir, &["set", "EST-1.1", "--estimate", "2"]);
    assert_eq!(code, 0);
    assert!(!stderr.contains("есть дети"), "{stderr}");
}
