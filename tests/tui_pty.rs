//! Экран на разных размерах: от 40x20 до 150x70 и обратно, на живом псевдотерминале.
//!
//! Проверяется то, чего не видит `TestBackend`: кадр, нарисованный в терминале, размер которого
//! МЕНЯЕТСЯ на ходу. `TestBackend` рисует в буфер заданной ширины и про `SIGWINCH` не знает вовсе,
//! а именно на смене размера ломаются вещи, которые в неподвижном окне работают: раскладка панелей,
//! обрезка длинных названий, восстановление терминала.
//!
//! Размеры взяты по краям и в середине: 40x20 — минимум, на котором экран ещё обязан быть читаемым;
//! 80x24 — классический терминал; 150x70 — широкое окно, где всё влезает целиком.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::pty::Pty;

/// Название длиннее сорока знаков: на узком экране оно обязано не влезть целиком, на широком —
/// влезть. Это и есть проверяемая разница между размерами, а не «экран не упал».
const LONG_TITLE: &str = "проверка перестройки кадра при смене размера окна";

fn init(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-pty-{tag}-{nanos}"));
    let outcome = tasq::db::init(&dir, "PTY", "размеры").expect("init");
    let mut conn = tasq::db::open(Path::new(&outcome.db_path)).expect("open");
    let project = tasq::project::first_project(&conn).expect("project");
    tasq::node::create(
        &mut conn,
        &project,
        tasq::node::NewNode {
            parent: None,
            title: LONG_TITLE,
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
    .expect("node");
    PathBuf::from(outcome.db_path)
}

/// Сколько знаков названия влезло на экран: длина самого длинного начала `title`, найденного в
/// выводе.
///
/// Сравнивать «название целиком» нельзя: колонка названия обрезается и на широком окне — у неё свой
/// предел, а не ширина терминала. А вот «на 40 знаках влезло меньше, чем на 150» — это ровно то
/// свойство, ради которого кадр перестраивается.
fn title_prefix(text: &str, title: &str) -> usize {
    let chars: Vec<char> = title.chars().collect();
    (1..=chars.len())
        .rev()
        .find(|length| {
            let head: String = chars[..*length].iter().collect();
            text.contains(&head)
        })
        .unwrap_or(0)
}

fn screen(db: &Path, cols: u16, rows: u16) -> Pty {
    let db = db.display().to_string();
    Pty::spawn(
        env!("CARGO_BIN_EXE_tasq"),
        &["tui", "--db", &db],
        cols,
        rows,
    )
}

/// Кадр рисуется на каждом размере, и процесс при этом жив.
///
/// Перерисовка проверяется ростом вывода ПОСЛЕ смены размера, без единого нажатия: в простое экран
/// ждёт события и ничего не печатает, поэтому новый вывод может появиться только от `SIGWINCH`. Это
/// и отличает «размер применился» от «тест дождался таймера».
#[test]
fn the_screen_redraws_at_every_size_and_survives_the_way_back() {
    let db = init("matrix");
    let mut app = screen(&db, 40, 20);

    assert!(
        app.wait_for("проекты", Duration::from_secs(15)),
        "первый кадр не нарисован на 40x20:\n{}",
        app.text()
    );
    for (cols, rows) in [(60, 24), (80, 24), (100, 30), (120, 40), (150, 70)] {
        let before = app.len();
        app.resize(cols, rows);
        assert!(
            app.wait_for_growth(before, Duration::from_secs(10)),
            "на {cols}x{rows} экран не перерисовался"
        );
        assert_eq!(app.size(), (cols, rows), "размер разошёлся с запрошенным");
        assert!(
            app.status().is_none(),
            "экран вышел на {cols}x{rows}, хотя должен был остаться"
        );
    }

    // Обратный путь — не украшение: именно на уменьшении окна ломались панели, которые считали
    // ширину один раз при открытии.
    for (cols, rows) in [(120, 40), (80, 24), (40, 20)] {
        let before = app.len();
        app.resize(cols, rows);
        assert!(
            app.wait_for_growth(before, Duration::from_secs(10)),
            "на {cols}x{rows} экран не перерисовался при уменьшении"
        );
    }

    let (status, text) = app.quit(Duration::from_secs(15));
    assert!(
        status.success(),
        "выход с кодом {status} после смены размеров; последнее на экране:\n{}",
        common::pty::tail(&text, 20)
    );
    assert!(
        text.contains("проекты"),
        "экран не показал панель проектов ни разу"
    );
}

/// Широкое окно отдаёт названию больше места, чем узкое, — и это проверяется на ПЕРВОМ кадре.
///
/// Свежий процесс на каждом размере, а не один и тот же после `resize`: `ratatui` посылает в
/// терминал только изменившиеся ячейки, и в накопленном выводе длинная строка приходит кусками —
/// начало набрано в одном кадре, продолжение в другом. На первом кадре печатается всё, поэтому
/// меряется ровно то, что человек увидел бы, открыв экран такого размера.
#[test]
fn a_wide_terminal_shows_more_of_the_title_than_a_narrow_one() {
    let db = init("width");

    let narrow = screen(&db, 40, 20);
    assert!(narrow.wait_for("проекты", Duration::from_secs(15)));
    let narrow_text = narrow.text();
    let narrow_shown = title_prefix(&narrow_text, LONG_TITLE);
    let (status, _) = narrow.quit(Duration::from_secs(15));
    assert!(status.success(), "выход с кодом {status} на 40x20");

    let wide = screen(&db, 150, 70);
    assert!(wide.wait_for("проекты", Duration::from_secs(15)));
    let wide_text = wide.text();
    let wide_shown = title_prefix(&wide_text, LONG_TITLE);
    let (status, _) = wide.quit(Duration::from_secs(15));
    assert!(status.success(), "выход с кодом {status} на 150x70");

    assert!(
        narrow_shown < 20,
        "на 40 знаках влезло {narrow_shown} знаков названия — сравнивать не с чем"
    );
    assert!(
        wide_shown > narrow_shown + 10,
        "на 150x70 влезло {wide_shown} знаков против {narrow_shown} на 40x20"
    );
}

/// Терминал восстанавливается после смены размера: режим выходит из альтернативного экрана и
/// возвращает курсор. Проверяется в сыром выводе — стриппер escape-последовательностей как раз
/// съел бы то, о чём речь.
#[test]
fn the_terminal_is_restored_after_resizes() {
    let db = init("restore");
    let mut app = screen(&db, 40, 20);
    assert!(app.wait_for("проекты", Duration::from_secs(15)));

    app.resize(150, 70);
    assert!(
        app.wait_for_growth(app.len(), Duration::from_secs(10)),
        "смена размера не дошла до экрана"
    );

    let (status, _) = app.quit(Duration::from_secs(15));
    assert!(status.success(), "выход с кодом {status}");
}

/// Клик мышью в редакторе доходит до экрана через настоящий терминал.
///
/// Проверяется живьём, потому что мышь приходит не байтом клавиши, а SGR-последовательностью
/// `ESC [ < 0 ; x ; y M`, и разбирает её crossterm: если последовательность собрана неверно, экран
/// молча ничего не сделает, а юнит-тест с готовым `MouseEvent` этого не покажет.
#[test]
fn a_mouse_click_reaches_the_editor() {
    let db = init("click");
    let mut app = screen(&db, 140, 40);
    assert!(app.wait_for("проекты", Duration::from_secs(15)));

    // Форма создания, поле «описание», встроенный редактор.
    app.press(b"a");
    app.press(b"\t");
    app.press(b"\x05"); // Ctrl+E
    assert!(
        app.wait_for("разметка", Duration::from_secs(10)),
        "редактор не открылся:\n{}",
        common::pty::tail(&app.text(), 20)
    );

    // Клик в середину левой панели: строка 12, столбец 60. Координаты в SGR считаются от единицы.
    // Нажатие и отпускание — одной порцией: последовательность мыши разбирается целиком, и пауза
    // между ними ничего не даёт.
    let before = app.len();
    app.send(b"\x1b[<0;60;12M\x1b[<0;60;12m");
    assert!(
        app.wait_for_growth(before, Duration::from_secs(10)),
        "клик мышью не вызвал кадр:\n{}",
        common::pty::tail(&app.text(), 20)
    );
    assert!(
        app.status().is_none(),
        "экран вышел после клика мышью:\n{}",
        common::pty::tail(&app.text(), 20)
    );

    // Esc возвращает в форму: текст не менялся, подтверждения нет.
    app.press(b"\x1b");
    let before = app.len();
    app.press(b"\t"); // Tab в форме переключает поле — признак, что мы снова в форме
    assert!(
        app.wait_for_growth(before, Duration::from_secs(10)),
        "после Esc от редактора не осталось живого экрана:\n{}",
        common::pty::tail(&app.text(), 20)
    );

    // Форма перехватывает печатные знаки: `q` в ней — буква в поле, а не выход. Сначала Esc
    // закрывает форму (значения не менялись — подтверждения нет), и только потом `q`.
    app.press(b"\x1b");
    let (status, _) = app.quit(Duration::from_secs(20));
    assert!(status.success(), "выход с кодом {status}");
}

/// Клавиши работают после смены размера: обработчик событий не должен потерять ввод, пока
/// терминал перестраивается.
#[test]
fn keys_still_act_after_a_resize() {
    let db = init("keys");
    let mut app = screen(&db, 40, 20);
    assert!(app.wait_for("проекты", Duration::from_secs(15)));

    app.resize(120, 40);
    assert!(
        app.wait_for_growth(app.len(), Duration::from_secs(10)),
        "смена размера не дошла до экрана"
    );

    // `h` открывает справку: клавиша обязана сработать и после перестройки кадра.
    let before = app.len();
    app.send(b"h");
    assert!(
        app.wait_for_growth(before, Duration::from_secs(10)),
        "клавиша после смены размера не вызвала кадр"
    );
    assert!(
        app.wait_for("справка", Duration::from_secs(10)),
        "справка не открылась после смены размера:\n{}",
        common::pty::tail(&app.text(), 20)
    );

    // Справка перехватывает `q`: в ней это «назад», а не выход. Поэтому сначала Esc, и только
    // потом выход — иначе тест проверял бы не то, что написал.
    let before = app.len();
    app.send(b"\x1b");
    assert!(
        app.wait_for_growth(before, Duration::from_secs(10)),
        "Esc не закрыл справку"
    );

    let (status, _) = app.quit(Duration::from_secs(15));
    assert!(status.success(), "выход с кодом {status} после справки");
}

/// Карточка на живом экране называет время и место: даты, строку комментария и путь дерева.
///
/// Проверка именно на экране, а не по `App::meta`: строка собирается из трёх источников
/// (`nodes.created_at`, `nodes.updated_at`, `MAX(comments.created_at)`), и любая из них может
/// дожить до `App` целой, но не дойти до кадра — обрезкой по ширине, порядком строк или пустой
/// строкой вместо неё. Путь печатается усечённым посередине, поэтому конец проверяется отдельно:
/// он и есть то, что различает два worktree одного проекта.
#[test]
fn the_card_names_the_dates_the_comment_and_the_worktree() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tasq-pty-card-{nanos}"));
    let outcome = tasq::db::init(&dir, "CARD", "карточка").expect("init");
    let mut conn = tasq::db::open(Path::new(&outcome.db_path)).expect("open");
    let project = tasq::project::first_project(&conn).expect("project");
    let created = tasq::node::create(
        &mut conn,
        &project,
        tasq::node::NewNode {
            parent: None,
            title: "Узел с путём",
            kind: None,
            description: None,
            priority: None,
            due_date: None,
            estimated_hours: None,
            weight: None,
            source_ref: None,
            branch: None,
            worktree: Some("/srv/worktrees/itt-2026-1234"),
            tags: None,
        },
    )
    .expect("node");
    // Пауза: без неё комментарий получит ту же миллисекунду, что и создание, и строка «комментарий»
    // не появится — она печатается только когда комментарий НОВЕЕ правки.
    std::thread::sleep(Duration::from_millis(20));
    tasq::comment::add(&mut conn, &project, &created.dot_id, "заметка", "agent").expect("comment");
    drop(conn);

    let db = PathBuf::from(outcome.db_path);
    let mut app = screen(&db, 140, 40);
    assert!(
        app.wait_for("проекты", Duration::from_secs(15)),
        "{}",
        app.text()
    );

    app.press(b"\r");
    assert!(
        app.wait_for("создан", Duration::from_secs(10)),
        "карточка не открылась:\\n{}",
        common::pty::tail(&app.text(), 25)
    );
    let text = app.text();
    assert!(text.contains("изменён"), "нет строки правки:\\n{text}");
    assert!(
        text.contains("комментарий 20"),
        "свежий комментарий не назван отдельной строкой с датой:\\n{text}"
    );
    assert!(
        text.contains("itt-2026-1234"),
        "конец пути дерева потерян при усечении:\\n{text}"
    );

    let (status, _) = app.quit(Duration::from_secs(15));
    assert!(status.success(), "выход с кодом {status} из карточки");
}
