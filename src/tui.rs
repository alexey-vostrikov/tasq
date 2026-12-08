//! TUI: доска в терминале.
//!
//! Экран не зависит от `--project`: слева панель со всеми проектами базы, в шапке доски —
//! переключатель, и переключение не требует выхода. `--project` остался подсказкой «с какого
//! проекта открыться» — то же правило, что у остальных команд обзора.
//!
//! Два вида одной доски: список (таблица) и канбан (колонки статусов рядом). Данные у них одни
//! и те же — `overview::board`, — поэтому переключение вида не перечитывает базу.
//!
//! Источник данных — `overview::board`, то же, что у `tasq board`: экран не имеет права
//! считать статусы, аренды и просрочку по-своему, иначе доска и TUI разойдутся в числах.

pub mod actions;
pub mod app;
pub mod editor;
pub mod hits;
pub mod markdown;
pub mod model;
pub mod text;
pub mod theme;

use std::time::Duration;

use hits::{Hit, Hits, Pane, PaneId};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::{execute, terminal};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation, ScrollbarState,
    Table,
};
use rusqlite::Connection;

use crate::error::Result;
use crate::overview;

/// Ширина кадра в режиме `--once`.
///
/// Фиксированная, а не по размеру терминала: у CI и у файла с картинкой размера нет, а кадр,
/// зависящий от окна, нельзя сравнить в тесте. Сто символов — столько влезает в обычный
/// терминал без переносов.
/// Ширина по умолчанию для `--once`: сто сорок, а не сто.
///
/// Слева панель проектов (24), справа сведения об узле (32), и в сотне на таблицу остаётся 44
/// знака — заголовок и адрес в неё не влезают и молча обрезаются. Применяется, только когда
/// ширину неоткуда взять: у терминала она своя (см. [`once_width`]).
pub const ONCE_WIDTH: u16 = 140;

/// Как долго ждать письма, прежде чем проверить сигнал.
///
/// Нажатие и изменение в базе приходят письмом (`crate::wake`), поэтому эта пауза больше НЕ
/// задаёт ни задержку реакции, ни цену простоя: она нужна, чтобы цикл замечал `SIGTERM` без
/// задержки. Секунда — цена одного `recv_timeout`, который просыпается вхолостую.
const TICK: Duration = Duration::from_secs(1);

/// Как часто перерисовывать кадр без повода, только ради времени.
///
/// Кадр не бесплатен: на десяти тысячах узлов он стоит около 27 мс, и перерисовка раз в секунду
/// стоила 3,4 % ядра за ничто — это и было всё, что осталось от прежних 70 %. Меняется в кадре
/// от времени ровно две вещи: наступление просрочки (считается днями) и «аренда до HH:MM»
/// (минутами). Полминуты — точность, которая этих данных не искажает, и за этот период
/// бесполезных кадров не бывает вовсе.
const REDRAW_EVERY: Duration = Duration::from_secs(30);

/// Ширина панели проектов.
///
/// Двадцать четыре знака: ключ проекта до восьми (таков предел в схеме), остальное — счётчик
/// узлов. Шире не нужно, уже начинает резать длинные ключи.
pub const PANEL_WIDTH: u16 = 24;

/// Экран без `--project`.
///
/// Проект больше не аргумент, а состояние экрана: слева панель со всеми проектами базы, в шапке
/// доски — переключатель. `start` — необязательный НАЧАЛЬНЫЙ выбор (`--project` остался, но стал
/// подсказкой «с какого проекта открыться», а не требованием). Это то же правило, что у остальных
/// команд обзора: работа по всем проектам без селектора.
///
/// `once` — один кадр в обычный вывод и выход: так TUI проверяется в CI, где нет терминала, и так
/// же снимается картинка для документации.
///
/// Соединение берётся изменяемым: экран не только читает, но и пишет (аренда, статус), и второе
/// соединение «на запись» рядом с читающим — это два разных представления об одной базе и лишний
/// способ с ней разойтись. Запись идёт теми же транзакциями, что у CLI и MCP.
pub fn run(
    conn: &mut Connection,
    start: Option<&str>,
    theme: Option<&str>,
    once: bool,
    color: bool,
    stats: bool,
) -> Result<()> {
    // Место прошлой сессии: файл кладёт прежний процесс перед `exec`, а путь — в окружении.
    // Проект и тема берутся из него, а не из аргументов: после обновления человек ждёт увидеть
    // ту же доску, а не ту, что была в командной строке при первом запуске.
    let resume = crate::runtime::ScreenState::from_env()
        .and_then(|path| crate::runtime::ScreenState::read(&path));
    let start_key = resume.as_ref().map(|state| state.project.clone());
    let theme_name = resume.as_ref().and_then(|state| state.theme.clone());
    let mut app = build(
        conn,
        start_key.as_deref().or(start),
        theme_name.as_deref().or(theme),
    )?;
    if let Some(state) = &resume {
        app.restore(conn, state)?;
    }

    if once {
        // Ширина берётся у терминала, если он есть: `--once` чаще печатают руками, чем в лог, и
        // кадр под фиксированные 140 знаков рассыпается переносами посреди рамки.
        print!("{}", render_once_sized(&app, once_width(), color));
        return Ok(());
    }

    // Восстановление терминала живёт в сторожа внутри цикла, а обработчик паники — здесь:
    // паника в `perform` (например, из библиотеки) не должна оставлять мышь захваченной и экран
    // в чужом буфере. Прежний обработчик сохраняется и вызывается после восстановления — иначе
    // сообщение о панике пропало бы, а вместе с ним и место, где искать причину.
    //
    // Прежний обработчик держится в `Arc`: его надо и вызвать из нового (иначе сообщение о
    // панике пропало бы), и вернуть на место после выхода — а `Box` не даёт и то и другое сразу.
    type Hook = dyn Fn(&std::panic::PanicHookInfo<'_>) + Send + Sync;
    let previous: std::sync::Arc<Hook> = std::sync::Arc::from(std::panic::take_hook());
    let chained = std::sync::Arc::clone(&previous);
    std::panic::set_hook(Box::new(move |info| {
        // Сначала терминал, потом сообщение: иначе текст паники приедет в чужой буфер и
        // исчезнет вместе с ним при выходе из программы.
        restore_terminal();
        chained(info);
    }));
    let outcome = event_loop(std::io::stdout(), conn, &mut app, stats, resume.is_some());
    // Обработчик снимается при обычном выходе: иначе он остался бы висеть на процесс, который
    // дальше живёт своей жизнью (MCP-сервер, тесты в одном бинаре).
    let _ = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| previous(info)));

    match outcome? {
        Finish::Quit => Ok(()),
        Finish::Reload { restarts } => {
            // Терминал к этому моменту уже возвращён сторожем: `exec` не запускает деструкторы,
            // поэтому снимать состояние экрана позже было бы нечем.
            let state = app.snapshot();
            let registry = crate::runtime::Registry::default();
            let resume_file = state.save(&registry);
            let Some(binary) = crate::runtime::replacement() else {
                return Err(crate::error::Error::ReloadFailed {
                    reason: "файл бинаря исчез между проверкой и перезапуском".to_string(),
                });
            };
            // Мышь и чужой экран снимаются ЕЩЁ РАЗ, прямо перед подменой образа. Сторож сделал это
            // выше, и повтор безвреден — но требование жёсткое: `exec` не запускает деструкторы, и
            // если хоть один путь к нему пройдёт мимо сторожа, терминал останется с захваченной
            // мышью, а следом новый образ включит её второй раз. Новый процесс включает захват
            // сам, при входе (`ScreenGuard::enter`) — то есть «выключить до, включить после».
            restore_terminal();

            // Ошибка `exec` означает, что образа мы не заменили и терминал уже вернули: вернуться
            // к рисованию нельзя, поэтому отказ громкий и с кодом, а не тихий выход.
            let error = crate::runtime::exec_new(&binary, resume_file.as_deref(), restarts);
            Err(crate::error::Error::ReloadFailed {
                reason: format!("{}: {error}", binary.display()),
            })
        }
    }
}

/// Чем кончился цикл экрана.
///
/// Отдельный тип, а не `bool`: выход и перезапуск — разные последствия, и «перезапуститься»
/// значит вернуть терминал, сохранить место и вызвать `exec`, а не просто уйти.
enum Finish {
    /// Обычный выход: `q`, сигнал завершения, конец ввода.
    Quit,
    /// `SIGUSR2` и на диске новый бинарь: перезапуститься, сохранив место.
    Reload { restarts: u32 },
}

/// Собирает экран: список проектов, доска активного, виды узлов.
///
/// `start` — ключ проекта из `--project` (или `TASQ_PROJECT`). Неизвестный ключ — отказ с
/// названным полем, а не молчаливый переход на первый проект: молчание здесь означало бы «показал
/// не то, что просили».
fn build(conn: &Connection, start: Option<&str>, theme: Option<&str>) -> Result<app::App> {
    let projects = crate::project::list(conn)?;
    if projects.is_empty() {
        return Err(crate::error::Error::NoProject);
    }
    let index = match start.map(str::trim).filter(|key| !key.is_empty()) {
        Some(key) if key.eq_ignore_ascii_case("all") => 0,
        Some(key) => projects
            .iter()
            .position(|summary| summary.key == key)
            .ok_or_else(|| crate::error::Error::ProjectNotFound {
                key: key.to_string(),
                known: projects
                    .iter()
                    .map(|summary| summary.key.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            })?,
        None => 0,
    };
    let project = crate::project::select(conn, Some(&projects[index].key))?;
    // Доска берётся у состояния, а не отдельным чтением: начальная сборка — это и есть первый
    // полный снимок, и второе чтение тех же строк только ради того, чтобы «завести состояние»,
    // было бы платой за одно и то же дважды.
    let state = overview::BoardState::full(conn, &project, overview::BoardFilter::default())?;
    let board = state.board().clone();
    let session = actions::session_id()?;
    let mut app = app::App::with_projects(board, session, projects, index, project.clone());
    app.delta = Some(state);
    // Неизвестное имя темы — отказ с названным полем, а не тихий переход на умолчание:
    // «я просил nord, а получил gruvbox» — это ответ, которого человек не заметит.
    if let Some(name) = theme.map(str::trim).filter(|name| !name.is_empty()) {
        app.theme =
            theme::Theme::by_name(name).ok_or_else(|| crate::error::Error::InvalidValue {
                field: "theme".to_string(),
                value: format!("{name} (allowed: {})", theme::Theme::names()),
            })?;
    }
    app.load_kinds(conn, &project)?;
    Ok(app)
}

/// Цикл: кадр → событие → решение. Тело решения в `App::step`, здесь только ввод-вывод.
fn event_loop<W>(
    mut out: W,
    conn: &mut Connection,
    app: &mut app::App,
    stats: bool,
    // Восстановлено ли место прошлой сессии: попадает в реестр для отчёта `bin_up`.
    resumed: bool,
) -> Result<Finish>
where
    W: std::io::Write,
{
    // Порядок важен: сначала терминал приводится в состояние «чужой экран, мышь наша», потом
    // ставится сторож. Сторож снимает ЭТО состояние, поэтому он должен появиться после того, как
    // что снимать, и исчезнуть раньше, чем состояние снимут вручную.
    terminal::enable_raw_mode().map_err(|err| crate::error::Error::NoTerminal {
        reason: err.to_string(),
    })?;
    let mut guard = ScreenGuard::enter(&mut out)?;
    let signals = SignalWatch::install();

    let backend = CrosstermBackend::new(out);
    let mut terminal = Terminal::new(backend)?;

    // Сторож за базой объявлен ДО цикла, хотя нужен только внутри: счётчики печатаются после
    // выхода из него, а экран к этому моменту уже восстановлен — иначе строка уехала бы в чужой
    // буфер и исчезла вместе с ним.
    let mut watch = crate::watch::Watch::new(conn)?;
    // Чем кончилось последнее обновление по изменению: печатается в `--stats` вместе с
    // остальными числами, чтобы «дельта работает» было видно, а не подразумевалось.
    let mut last_refresh: Option<crate::overview::Refresh> = None;

    // Почтовый ящик цикла: поток ввода и наблюдение за каталогом базы. Пока он жив, цикл спит в
    // ожидании письма — ни опроса терминала, ни опроса базы по таймеру.
    let inbox = crate::wake::Inbox::start(crate::wake::database_path(conn).as_deref())?;

    // Запись о себе для `tasq bin_up`: pid, версия, проект и вид. Живёт ровно столько, сколько
    // живёт экран, — на ней и построен отчёт о том, кого удалось перезапустить.
    let mut registration = crate::runtime::Registration::start(
        crate::runtime::Registry::default(),
        crate::runtime::Role::Tui,
        resumed,
    );

    // Нужен ли кадр. Поднимается письмом (нажатие, изменение в базе) и опускается после
    // отрисовки; без повода кадр обновляется раз в `REDRAW_EVERY` — только ради времени.
    let mut redraw = true;
    let mut clock = std::time::Instant::now();

    let result = (|| -> Result<Finish> {
        loop {
            if redraw || clock.elapsed() >= REDRAW_EVERY {
                // Карта попаданий строится там же, где кадр: отрисовка — единственное место,
                // которое знает, сколько строк влезло и с каким смещением.
                let mut hits = Hits::default();
                terminal.draw(|frame| hits = draw(frame, app))?;
                app.hits = hits;
                // Что показано — в реестр: `bin_up` читает это, чтобы сказать, какое место
                // сохранилось. Запись дешёвая: переписывается только при смене проекта или вида.
                registration.note_view(
                    app.project_key(),
                    match app.state.view {
                        crate::tui::model::View::List => "list",
                        crate::tui::model::View::Kanban => "kanban",
                    },
                );
                // Пределы прокрутки уменьшились — окно могло стать выше, узел сменился, текст
                // стал короче. Прокрутка подтягивается к новому пределу здесь, а не в момент
                // нажатия: иначе первый же кадр после ресайза показал бы пустую панель.
                app.clamp_panels();
                redraw = false;
                clock = std::time::Instant::now();
            }
            // Сигнал `kill` или закрытие терминала не должны оставить мышь захваченной: флаг
            // снимается здесь, а не в обработчике, потому что обработчик сигнала не имеет права
            // ни печатать, ни брать блокировки.
            if signals.received() {
                return Ok(Finish::Quit);
            }
            // `tasq bin_up` просит перезапуститься. Если файл на диске тот же — не делаем ничего и
            // говорим об этом одной строкой: `exec` ради того же самого образа только сбросил бы
            // экран человеку, который ничего не менял.
            if signals.reload_requested() {
                match crate::runtime::replacement() {
                    None => {
                        app.info("бинарь не изменён: уже новый");
                        redraw = true;
                    }
                    Some(_) => {
                        return Ok(Finish::Reload {
                            restarts: registration.entry().restarts.saturating_add(1),
                        });
                    }
                }
            }

            let mail = inbox.wait(TICK);
            // Письма нет: пауза нужна была только чтобы заметить сигнал (проверяется в начале
            // круга). Кадр при этом не рисуется — следующая итерация сама решит по `REDRAW_EVERY`.
            let Some(mail) = mail else {
                continue;
            };

            // Любое письмо — повод показать кадр: нажатие, изменение в базе, ресайз. Отдельно
            // их перечислять значило бы завести список, который разойдётся с клавишами.
            redraw = true;
            match mail {
                crate::wake::Mail::InputFailed(reason) => {
                    return Err(crate::error::Error::NoTerminal { reason });
                }
                // Файл тронут — но тронуть его мог и `-wal` при нашем же чтении, и соседний
                // процесс, ничего не записавший. Подтверждение берётся у базы: `data_version`
                // растёт только на коммит ЧУЖОГО соединения.
                crate::wake::Mail::DbTouched => {
                    match watch.changed(&*conn) {
                        Ok(true) => {
                            // Изменение пришло ИЗВНЕ, поэтому читаем не всю доску, а затронутые
                            // узлы и их предков: при работе нескольких агентов доска меняется
                            // часто, а меняется в ней одна-две строки.
                            let outcome = match app.project.clone() {
                                Some(project) => app.refresh_delta(&*conn, &project),
                                None => Ok(crate::overview::Refresh::Nothing),
                            };
                            match outcome {
                                Ok(outcome) => last_refresh = Some(outcome),
                                Err(err) => app.fail(app::describe(&err)),
                            }
                        }
                        // Событие было на файл, которого база не заметила (открытие, чтение,
                        // снятая блокировка). Делать нечего, и это не ошибка.
                        Ok(false) => {}
                        Err(err) => app.fail(app::describe(&err)),
                    }
                    app.stats = watch.stats();
                }
                crate::wake::Mail::Input(event) => match app.step(event) {
                    model::Outcome::Quit => return Ok(Finish::Quit),
                    // `Act` — просьба модели. Здесь она превращается в вызов библиотеки: экран
                    // не знает, что такое аренда, он знает, что человек нажал `c`.
                    model::Outcome::Act(intent) => {
                        let Some(project) = app.project.clone() else {
                            app.fail("проект не загружен");
                            continue;
                        };
                        app.perform(conn, &project, intent);
                    }
                    model::Outcome::Redraw | model::Outcome::Ask(_) => {
                        if let Err(err) = app.refresh_active(&*conn) {
                            app.fail(app::describe(&err));
                        }
                        // Перечитывание по действию человека: `data_version` СВОЮ запись не видит
                        // никогда, поэтому такие чтения учитываются отдельно и не считаются
                        // работой в простое.
                        watch.note_refresh();
                        app.stats = watch.stats();
                    }
                    model::Outcome::Ignored => {}
                },
            }
        }
    })();

    // Восстановление терминала идёт через сторожа, а не отдельным вызовом: так оно случается и
    // при ошибке отрисовки, и при панике в `perform`, и при обычном выходе — один путь вместо
    // трёх, где один из трёх забывают.
    guard.restore();
    drop(guard);
    signals.remove();
    if stats {
        // Число, а не ощущение: приёмка «в простое не читаем доску» проверяется этой строкой и
        // тестом на псевдотерминале, а не глазами по загрузке процессора.
        let counts = watch.stats();
        println!(
            "watch: {} checks, {} board reads on change, {} board reads by hand, {} idle, \
             {} full reads, {} delta reads, last {}",
            counts.checks,
            counts.changes,
            counts.refreshes.saturating_sub(counts.changes),
            counts.idle_refreshes(),
            app.reads.full,
            app.reads.delta,
            match last_refresh {
                Some(crate::overview::Refresh::Delta { nodes }) =>
                    format!("delta of {nodes} node(s)"),
                Some(crate::overview::Refresh::Full) => "full".to_string(),
                Some(crate::overview::Refresh::Nothing) | None => "nothing".to_string(),
            },
        );
    }
    result
}

/// Восстановление терминала: мышь выключить, чужой экран покинуть, raw mode снять.
///
/// Отдельная функция от [`ScreenGuard`], потому что её вызывает ещё и обработчик паники, у
/// которого нет доступа к сторожу. Ошибки намеренно глотаются: восстановление вызывается в том
/// числе из места, где уже случилась беда, и вторая ошибка там только помешает прочитать первую.
fn restore_terminal() {
    let mut out = std::io::stdout();
    let _ = restore_terminal_to(&mut out);
}

/// То же, но с явным приёмником — чтобы проверялось тестом, а не глазами в терминале.
fn restore_terminal_to<W: std::io::Write>(out: &mut W) -> std::io::Result<()> {
    use ratatui::crossterm::event;
    // Мышь выключается ДО выхода из чужого экрана: иначе состояние «мышь наша» останется
    // включённым уже в обычном экране оболочки, и человек получит вместо выделения текста
    // последовательности `\x1b[<0;…M` в командной строке.
    execute!(
        out,
        event::DisableMouseCapture,
        terminal::LeaveAlternateScreen
    )?;
    terminal::disable_raw_mode()
}

/// Сторож терминала: возвращает его в нормальное состояние при выходе по любой причине.
///
/// `Drop` срабатывает и при обычном возврате, и при панике с размоткой стека; отдельный
/// обработчик паники нужен для случая `panic = abort`, когда размотки нет вовсе. Оба пути ведут
/// в одну функцию [`restore_terminal_to`], и оба идемпотентны: повторное выключение мыши, которой
/// не пользуются, терминал не портит.
struct ScreenGuard {
    active: bool,
}

impl ScreenGuard {
    fn enter<W: std::io::Write>(out: &mut W) -> Result<Self> {
        // Мышь включается вместе с чужим экраном: пока экран жив, события мыши нужны, а в обычной
        // оболочке они мешают выделять текст.
        execute!(
            out,
            terminal::EnterAlternateScreen,
            ratatui::crossterm::event::EnableMouseCapture
        )?;
        Ok(Self { active: true })
    }

    /// Снимает состояние сейчас. Повторный вызов ничего не делает.
    fn restore(&mut self) {
        if self.active {
            restore_terminal();
            self.active = false;
        }
    }
}

impl Drop for ScreenGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Сторож сигналов: `SIGTERM`, `SIGINT`, `SIGHUP` просят цикл выйти штатно.
///
/// Без него `kill` оставлял бы терминал в raw mode с захваченной мышью: размотки стека при
/// сигнале нет, `Drop` не вызывается, и человеку приходилось бы спасать сессию `reset`.
struct SignalWatch {
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Отдельный флаг для `SIGUSR2`: перезапуск — не выход, и смешивать их значило бы гасить
    /// экран тогда, когда просили только обновиться.
    reload: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ids: Vec<signal_hook::SigId>,
}

impl SignalWatch {
    fn install() -> Self {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        let flag = Arc::new(AtomicBool::new(false));
        let reload = Arc::new(AtomicBool::new(false));
        let mut ids = Vec::new();
        for signal in [
            signal_hook::consts::SIGTERM,
            signal_hook::consts::SIGINT,
            signal_hook::consts::SIGHUP,
        ] {
            // Флаг вместо действия в обработчике: обработчик сигнала обязан быть
            // async-signal-safe, и печатать escape-последовательности из него нельзя.
            if let Ok(id) = signal_hook::flag::register(signal, Arc::clone(&flag)) {
                ids.push(id);
            }
        }
        // `SIGUSR2` — просьба перезапуститься на новый бинарь (`tasq bin_up`). Тот же приём с
        // флагом: сам обработчик только поднимает бит.
        if let Ok(id) =
            signal_hook::flag::register(signal_hook::consts::SIGUSR2, Arc::clone(&reload))
        {
            ids.push(id);
        }
        Self { flag, reload, ids }
    }

    fn received(&self) -> bool {
        self.flag.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Просят перезапуститься. Флаг снимается сразу: сигнал обработан, и второй `exec` по тому же
    /// флагу не должен случиться.
    fn reload_requested(&self) -> bool {
        self.reload
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    fn remove(self) {
        for id in self.ids {
            signal_hook::low_level::unregister(id);
        }
    }
}

/// Ширина кадра для `--once`.
///
/// Три источника по порядку достоверности:
///
/// 1. **Размер терминала**, если вывод идёт в него: `--once` печатают руками чаще, чем в лог, и
///    кадр, свёрстанный под 140 знаков, «рассыпается» — человек видит переносы посреди рамки.
/// 2. **`COLUMNS`**, если терминала нет, но переменную выставила оболочка или CI: это ровно то, что
///    человек имеет в виду, когда перенаправляет вывод в файл, а потом читает его в `less -S`.
/// 3. **`ONCE_WIDTH`**, если нет ни того ни другого. Не «девяносто по умолчанию», а 140: у экрана
///    слева панель проектов (24) и справа сведения об узле (32), и при узкой ширине таблица
///    обрезает адреса и названия посреди слова.
///
/// Нижняя граница — 60 знаков: уже этого панель и доска не помещаются вместе, и усечение
/// осмысленнее сделать один раз здесь, чем показывать человеку кашу из трёх обрезков.
pub fn once_width() -> u16 {
    terminal::size()
        .ok()
        .map(|(width, _)| width)
        .or_else(|| parse_width(std::env::var("COLUMNS").ok().as_deref()))
        .unwrap_or(ONCE_WIDTH)
        .max(MIN_ONCE_WIDTH)
}

/// Разбор ширины из строки: мусор и всё, что уже минимума, читается как «не задано».
///
/// Отдельная функция, потому что `std::env` в тестах общий: проверять разбор через подмену
/// `COLUMNS` значило бы ломать соседние тесты того же бинаря.
pub fn parse_width(value: Option<&str>) -> Option<u16> {
    value
        .and_then(|value| value.trim().parse::<u16>().ok())
        .filter(|width| *width >= MIN_ONCE_WIDTH)
}

/// Снимает все escape-последовательности: нужен, чтобы сверить текст цветного кадра с обычным.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        // ESC '[' … финальный байт в диапазоне @–~ ; всё прочее после ESC тоже пропускаем.
        if chars.next() == Some('[') {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
    }
    out
}

/// Меньше этого `--once` не верстает: панель проектов и доска вместе не влезают.
pub const MIN_ONCE_WIDTH: u16 = 60;

/// Кадр в виде текста, без терминала.
///
/// Рисуется в буфер памяти (`TestBackend`), а не в stdout: у `--once` нет терминала, из которого
/// можно взять размер, и ждать `tty` от CI нечего. Заодно это единственный способ проверить
/// вывод кадра тестом — сравнить строки, а не перехватывать поток.
///
/// Без цвета: так кадр сравнивается в гейте (`make smoke`, CI) строками. Цветной кадр — отдельная
/// функция, потому что сравнение с escape-последовательностями проверяло бы не экран, а
/// сериализатор.
pub fn render_once(app: &app::App) -> String {
    render_once_sized(app, ONCE_WIDTH, false)
}

/// Кадр заданной ширины, с цветом или без.
pub fn render_once_sized(app: &app::App, width: u16, color: bool) -> String {
    let width = width.max(MIN_ONCE_WIDTH);
    let height = frame_height_for(app);
    // Буфер в памяти отказать не может: его `Error` — `Infallible`. Поэтому `render_once` не
    // возвращает `Result`: ошибка, которой нельзя случиться, в подписи была бы ложью, и
    // вызывающий писал бы `?` там, где нечего обрабатывать.
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(width, height))
        .expect("рисование в буфер памяти не может отказать");
    terminal
        .draw(|frame| {
            draw(frame, app);
        })
        .expect("рисование в буфер памяти не может отказать");
    let buffer = terminal.backend().buffer().clone();
    if color {
        buffer_ansi(&buffer, width)
    } else {
        buffer_lines(&buffer, width)
    }
}

/// Буфер кадра → текст с ANSI-цветами.
///
/// Своя сериализация, а не `CrosstermBackend`: тот спрашивает размер у терминала, а у `--once`
/// терминала может не быть вовсе. Здесь же буфер уже нарисован нужной ширины, и остаётся
/// превратить стили в escape-последовательности.
///
/// Хвостовые пробелы срезаются ДО добавления escape: иначе строка заканчивалась бы «цвет + сорок
/// пробелов + сброс», и файл с кадром весил бы втрое больше нужного.
fn buffer_ansi(buffer: &ratatui::buffer::Buffer, width: u16) -> String {
    let area = buffer.area();
    let mut text = String::new();
    for y in 0..area.height {
        // Последняя непустая клетка: дальше пробелы, которые в текст не идут.
        let last = (0..width).rev().find(|x| buffer[(*x, y)].symbol() != " ");
        let Some(last) = last else {
            text.push('\n');
            continue;
        };
        let mut current: Option<Style> = None;
        for x in 0..=last {
            let cell = &buffer[(x, y)];
            let style = cell.style();
            if current != Some(style) {
                text.push_str(&sgr(style));
                current = Some(style);
            }
            text.push_str(cell.symbol());
        }
        // Сброс в конце строки, а не в начале следующей: строка без сброса «протекает» на
        // терминал, и всё, что человек напечатает после кадра, окажется цветным.
        text.push_str("\x1b[0m");
        text.push('\n');
    }
    text
}

/// Стиль → escape-последовательности SGR.
///
/// Порядок «сброс, затем цвет, затем модификаторы» выбран потому, что так одна и та же функция
/// годится и для первой установки, и для смены стиля посреди строки: без сброса пришлось бы
/// считать разницу между стилями, а это второй способ ошибиться в том же месте.
fn sgr(style: Style) -> String {
    // `Color::Reset` означает «цвет по умолчанию», и в буфере `TestBackend` он стоит почти в
    // каждой клетке. Как код SGR он бессмысленен: сброс уже сделан первым элементом списка, и
    // от него в строке оставалось `0;0` — лишние байты в каждом кадре и шум в `git diff`.
    let fg = style.fg.filter(|color| *color != Color::Reset);
    let bg = style.bg.filter(|color| *color != Color::Reset);
    let mut codes: Vec<String> = vec!["0".to_string()];
    if let Some(color) = fg {
        codes.push(color_code(color, false));
    }
    if let Some(color) = bg {
        codes.push(color_code(color, true));
    }
    let modifier = style.add_modifier;
    for (flag, code) in [
        (Modifier::BOLD, "1"),
        (Modifier::DIM, "2"),
        (Modifier::ITALIC, "3"),
        (Modifier::UNDERLINED, "4"),
        (Modifier::SLOW_BLINK, "5"),
        (Modifier::REVERSED, "7"),
        (Modifier::CROSSED_OUT, "9"),
    ] {
        if modifier.contains(flag) {
            codes.push(code.to_string());
        }
    }
    format!("\x1b[{}m", codes.join(";"))
}

/// Цвет → код SGR. `background` сдвигает обычные коды на десять, как и в стандарте.
fn color_code(color: Color, background: bool) -> String {
    let base = if background { 10 } else { 0 };
    match color {
        Color::Reset => format!("{}", 39 + base),
        Color::Black => format!("{}", 30 + base),
        Color::Red => format!("{}", 31 + base),
        Color::Green => format!("{}", 32 + base),
        Color::Yellow => format!("{}", 33 + base),
        Color::Blue => format!("{}", 34 + base),
        Color::Magenta => format!("{}", 35 + base),
        Color::Cyan => format!("{}", 36 + base),
        Color::Gray => format!("{}", 37 + base),
        Color::DarkGray => format!("{}", 90 + base),
        Color::LightRed => format!("{}", 91 + base),
        Color::LightGreen => format!("{}", 92 + base),
        Color::LightYellow => format!("{}", 93 + base),
        Color::LightBlue => format!("{}", 94 + base),
        Color::LightMagenta => format!("{}", 95 + base),
        Color::LightCyan => format!("{}", 96 + base),
        Color::White => format!("{}", 97 + base),
        Color::Rgb(r, g, b) => {
            let prefix = if background { "48" } else { "38" };
            format!("{prefix};2;{r};{g};{b}")
        }
        Color::Indexed(index) => {
            let prefix = if background { "48" } else { "38" };
            format!("{prefix};5;{index}")
        }
    }
}

/// Высота кадра: всё, что рисуется, по строкам.
///
/// Считается здесь, а не берётся из терминала: в `--once` терминала нет. Пропущенная строка в этом
/// счёте не «обрежет» кадр на один ряд — она сдвигает раскладку, и данные вытесняются служебными
/// строками. Именно так и вышло, когда появились строки режима и подсказки: таблица ужалась до
/// рамки, и узел пропал из кадра, оставаясь в данных.
fn frame_height(board: &overview::Board) -> u16 {
    let rows: usize = board.columns.iter().map(|column| column.rows.len()).sum();
    // 2 — рамка таблицы, 1 — её заголовок. Служебной строки внизу нет: счётчики и сообщение стоят
    // в нижней границе панели, то есть на той же рамке, что уже посчитана.
    let height = 2 + 1 + rows;
    u16::try_from(height).unwrap_or(u16::MAX)
}

/// Высота кадра для того режима, который сейчас на экране.
///
/// Форма и поиск рисуются в основной области и своей высоты не требуют — им хватает места
/// таблицы; но форма из четырёх полей в кадре на три строки обрезалась бы молча. Поэтому при
/// открытой форме высота не меньше, чем нужно ей.
fn frame_height_for(app: &app::App) -> u16 {
    let base = frame_height(&app.board);
    let needed = match app.state.mode {
        model::Mode::Form | model::Mode::Note => 4 + app.state.fields.len() as u16 + 6,
        model::Mode::Filter => 4 + app.state.fields.len() as u16 + 5,
        // Держатели — строка на аренду плюс рамка и подсказка; ниже пяти строк панель
        // превращалась бы в одну строку заголовка.
        model::Mode::Holdings => 4 + app.holdings.len() as u16 + 5,
        model::Mode::Next => 4 + app.next.len() as u16 + 5,
        model::Mode::Log => 4 + app.log_rows().len() as u16 + 5,
        model::Mode::Overview => 24,
        model::Mode::Templates => 4 + app.templates.len() as u16 + 5,
        // Редактор — две панели рядом и строка подсказки: ниже двадцати строк предпросмотр
        // показывает заголовок и ничего больше, и судить о разметке по нему нельзя.
        model::Mode::Editor => 20,
        _ => base,
    };
    base.max(needed)
}

/// Буфер кадра → текст: по строке на ряд, хвостовые пробелы срезаны.
///
/// Срезать обязательно: рамка рисуется на всю ширину, и без этого каждая строка несёт десятки
/// пробелов, которые ломают сравнение в тесте и `git diff` картинки в документации.
fn buffer_lines(buffer: &ratatui::buffer::Buffer, width: u16) -> String {
    let area = buffer.area();
    let mut text = String::new();
    for y in 0..area.height {
        let mut line = String::new();
        for x in 0..width {
            line.push_str(buffer[(x, y)].symbol());
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

/// Кадр: панель проектов слева, доска справа, строки режима и подсказки внизу.
///
/// Пометка курсора идёт ЗДЕСЬ, а не в модели: модель про вид ничего не знает, и это правильно —
/// иначе вид стал бы частью решения.
fn draw(frame: &mut ratatui::Frame<'_>, app: &app::App) -> Hits {
    let mut hits = Hits::default();
    // Весь кадр — на фоне ТЕМЫ. Иначе панели показывают фон терминала: он свой у каждого и с темой
    // не согласован, а оттенки зебры (±5 % от основы) считаются от `theme.background` и на чужом
    // фоне читаются как цветные пятна. Разница между участками экрана должна быть такой же, как
    // между соседними строками таблицы, — то есть в пределах пяти процентов, и не больше.
    frame.render_widget(
        Block::default().style(Style::default().bg(app.theme.background)),
        frame.area(),
    );
    // Отдельной служебной строки внизу БОЛЬШЕ НЕТ: счётчики и сообщение стоят в нижней границе
    // панели. Строка отнимала у доски ряд всегда, а показывала итог, который нужен изредка;
    // граница же — подпись панели, и она уже есть на экране.
    let [body] = Layout::vertical([Constraint::Min(0)]).areas(frame.area());
    // Панель проектов слева, доска справа — на всю оставшуюся ширину. Панели «узел» здесь больше
    // нет: полный вид узла — карточка (Enter), и держать второй такой же вид сбоку значило бы
    // показывать одно и то же в двух местах и расходиться в них при первой правке.
    let [panel, main] =
        Layout::horizontal([Constraint::Length(PANEL_WIDTH), Constraint::Min(20)]).areas(body);
    hits.absorb(draw_panel(frame, app, panel));

    let status = Status::of(app);
    let content = main;

    // Форма, поиск и карточка занимают основную область: это временные режимы, и человек
    // смотрит в них, а не в доску. Доска остаётся под ними — Esc возвращает её же.
    // Временные режимы попаданий не получают: клик по форме означает «поставить курсор в поле», а
    // это отдельная работа с координатами ввода, и делать её наполовину хуже, чем не делать.
    match app.state.mode {
        model::Mode::Form | model::Mode::Note => draw_form(frame, app, content, &status),
        model::Mode::Filter => draw_filter(frame, app, content, &status),
        model::Mode::Holdings => draw_holdings(frame, app, content, &status),
        model::Mode::Next => draw_next(frame, app, content, &status),
        model::Mode::Log => draw_log(frame, app, content, &status),
        model::Mode::Overview => draw_overview(frame, app, content, &status),
        model::Mode::Templates => draw_templates(frame, app, content, &status),
        // У редактора попадание одно — текстовое поле: клик по нему ставит курсор.
        model::Mode::Editor => hits.absorb(draw_editor(frame, app, content, &status)),
        model::Mode::Search => draw_search(frame, app, content, &status),
        model::Mode::Node => hits.absorb(draw_card(frame, app, content, &status)),
        _ => match app.state.view {
            model::View::List => hits.absorb(draw_list(frame, app, content, &status)),
            model::View::Kanban => hits.absorb(draw_kanban(frame, app, content, &status)),
        },
    }
    // Справка — поверх всего и по центру: она не отнимает места у доски и не мешает работать,
    // пока её не открыли. Любой клик по ней закрывает её же — попадание одно на всё окно, потому
    // что под ним карта кадра уже устарела.
    if app.state.mode == model::Mode::Help {
        hits = Hits::default();
        let area = help_area(frame.area());
        hits.add(frame.area(), Hit::Back);
        draw_help(frame, app, area);
    }
    hits
}

/// Добавить статус в нижнюю границу панели, если показывать есть что.
///
/// Отдельной функцией, а не `.title_bottom(status.border(...))`: `title_bottom` ждёт `Line`, а
/// пустой статус — это `None`, и подставлять пустую строку значило бы рисовать подпись, которой
/// нет.
fn with_status(
    block: Block<'static>,
    status: &Status,
    width: u16,
    theme: crate::tui::theme::Theme,
    with_counters: bool,
) -> Block<'static> {
    match status.border(width, theme, with_counters) {
        Some(line) => block.title_bottom(line),
        None => block,
    }
}

/// Что показать в нижней границе панели: счётчики слева, сообщение справа.
///
/// Отдельной строки внизу экрана нет: она отнимала ряд у доски всегда, а показывала итог, который
/// нужен изредка. Граница панели — уже существующая подпись, и статус в ней не стоит ничего.
struct Status {
    counters: String,
    /// Сообщение или подсказка режима. `None` — показывать нечего.
    message: Option<(String, Style)>,
}

impl Status {
    fn of(app: &app::App) -> Status {
        let theme = app.theme;
        let board = &app.board;
        let counters = if board.incomplete > 0 {
            // «Закрыто, но не доведено» называется отдельно и только когда оно есть: постоянный
            // ноль в подписи — шум, а спрятать ненулевое значение — врать про состояние доски.
            format!(
                "открыто {}  закрыто {}  не доведено {}  просрочено {}  в аренде {}",
                board.open, board.done, board.incomplete, board.overdue, board.leased
            )
        } else {
            format!(
                "открыто {}  закрыто {}  просрочено {}  в аренде {}",
                board.open, board.done, board.overdue, board.leased
            )
        };
        // Отказ и подтверждение отличаются ЦВЕТОМ, пока человек не прочитал текст: отказ красный,
        // успех зелёный, подсказка приглушена. Цвет — подсказка, смысл остаётся в словах.
        let message = match &app.message {
            Some(text) => Some((
                text.clone(),
                match app.level {
                    app::Level::Error => theme.error_style(),
                    app::Level::Ok => theme.ok_style(),
                    app::Level::Info => theme.dim_style(),
                },
            )),
            None => {
                let text = mode_text(app);
                (!text.is_empty()).then(|| (text, theme.text_style()))
            }
        };
        Status { counters, message }
    }

    /// Строка для нижней границы панели шириной `width`.
    ///
    /// Счётчики слева, сообщение справа: неизменный итог против того, что случилось сейчас. Если
    /// места не хватает, ужимаются счётчики — сообщение об отказе важнее итога, и обрезать его
    /// значит скрыть причину.
    fn border(
        &self,
        width: u16,
        theme: crate::tui::theme::Theme,
        with_counters: bool,
    ) -> Option<Line<'static>> {
        // Пробелы по краям: подпись, приклеенная к углу рамки, читается как часть линии, а не
        // как текст. По одному знаку с каждой стороны — этого хватает, чтобы отделить её от углов.
        let edge = 1usize;
        let room = usize::from(width.saturating_sub(2));
        let inner = room.saturating_sub(edge * 2);
        let message = self.message.as_ref().filter(|(text, _)| !text.is_empty());
        // Счётчики — про доску, и стоят там, где доска и есть: на «доске» и на «задаче». В форме,
        // поиске и карточке человек смотрит не на итоги, а на узел, и место там дороже.
        let counters = if with_counters {
            self.counters.as_str()
        } else {
            ""
        };
        // Справа — то, что случилось сейчас; если не случилось ничего и счётчики есть, то подсказка
        // о справке. Без неё нижняя граница показывает только итог, и про клавишу `h` ниоткуда не
        // узнать: справка есть, а входа в неё на экране нет.
        let (text, style) = match message {
            Some((text, style)) => (text.as_str(), *style),
            None if !counters.is_empty() => ("h — help", theme.dim_style()),
            None => return None,
        };
        if inner == 0 {
            return None;
        }

        // Режется по клеткам: строка состояния — тоже текст, и иероглиф в ней занимает две.
        let right: String = if text::cells(text) > inner {
            let mut cut = text::take_left(text, inner.saturating_sub(1));
            cut.push('…');
            cut
        } else {
            text.to_string()
        };
        let right_len = text::cells(&right);
        let gap = 1usize;
        let left_room = inner.saturating_sub(right_len + gap);
        let left: String = if counters.is_empty() || left_room < 8 {
            // Меньше восьми знаков от счётчиков — это «откры», и оно только мешает сообщению.
            // Пусть сообщение стоит одно.
            String::new()
        } else {
            text::take_left(counters, left_room)
        };
        let pad = inner
            .saturating_sub(text::cells(&left))
            .saturating_sub(right_len);
        let spans = vec![
            Span::styled(" ".repeat(edge), theme.dim_style()),
            Span::styled(left, theme.dim_style()),
            Span::styled(" ".repeat(pad), theme.dim_style()),
            Span::styled(right, style),
            Span::styled(" ".repeat(edge), theme.dim_style()),
        ];
        Some(Line::from(spans))
    }
}

/// Ключи, о которых рассказывает справка, — по строкам.
///
/// Один список на оба экрана, а не два: доска и карточка отличаются немногим, и вторая копия
/// разошлась бы с первой при первой же новой клавише. Различия названы отдельной строкой.
const HELP_LINES: &[(&str, &str)] = &[
    ("h, ?", "эта справка: открыть и закрыть"),
    ("j / k", "строка вниз / вверх"),
    ("← / →", "колонка влево / вправо"),
    ("Enter", "открыть карточку"),
    ("Esc", "назад: из карточки на доску"),
    ("Tab", "фокус: доска / панель проектов"),
    ("/", "поиск"),
    ("a / e", "создать / правка"),
    ("c / r", "взять в аренду / отпустить"),
    ("s", "сменить статус"),
    ("v", "вид: список или канбан"),
    ("D / A", "скрыть выполненное / архив"),
    ("B", "ветка"),
    ("V / F", "удалённые / фильтры доски"),
    ("N / L", "что дальше / кто что держит"),
    ("G / I", "журнал изменений / обзор проекта"),
    ("P", "шаблоны: развернуть дерево под узлом"),
    ("T", "тема"),
    ("PgUp/PgDn", "страница: панель или карточка"),
    ("q", "выход"),
];

/// В карточке те же клавиши значат другое — об этом одна строка, а не второй список.
const HELP_CARD_NOTE: &str = "в карточке: j/k и PgUp/PgDn листают текст, m — новый комментарий, 1-5 — правка \
     показанного, x — удаление (потом цифра, затем y), цифра на удалённом возвращает его. l — поставить \
     зависимость (поиск узла), L — снять (потом цифра раздела «ждёт»). t — взять ресурс на своей аренде \
     (path:src/api, glob:…, port:8080). Ctrl+E открывает многострочный \
     редактор с предпросмотром: Ctrl+S — записать, Esc — отменить";

/// Прямоугольник справки: по центру экрана, не больше содержимого.
///
/// Ширина ограничена, а не взята «во всю ширину»: строка вида «ключ — описание», растянутая на
/// двести знаков, читается хуже короткой, потому что глаз теряет связь между половинами.
fn help_area(area: ratatui::layout::Rect) -> ratatui::layout::Rect {
    let needed = u16::try_from(HELP_LINES.len())
        .unwrap_or(u16::MAX)
        .saturating_add(4);
    let width = area.width.saturating_sub(8).min(64);
    let height = needed.min(area.height);
    ratatui::layout::Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    )
}

/// Окно справки поверх доски.
fn draw_help(frame: &mut ratatui::Frame<'_>, app: &app::App, area: ratatui::layout::Rect) {
    let theme = app.theme;
    let mut lines: Vec<Line<'_>> = Vec::new();
    for (key, meaning) in HELP_LINES {
        lines.push(Line::from(vec![
            Span::styled(format!("{key:>10}  "), theme.header_style()),
            Span::styled(*meaning, theme.text_style()),
        ]));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(HELP_CARD_NOTE).style(theme.dim_style()));
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.focus_style())
                .title(" справка "),
        ),
        area,
    );
}

/// Строка режима: выбор статуса, подтверждение — или пусто.
fn mode_text(app: &app::App) -> String {
    match app.state.mode {
        model::Mode::Status => {
            let mut text = String::from("новый статус:  ");
            for (index, status) in app.state.statuses.iter().enumerate() {
                text.push_str(&format!("{} {status}   ", index + 1));
            }
            text.push_str("Esc — отмена");
            text
        }
        _ => match app.pending() {
            // Вопрос называется словами, а не именем намерения: «подтвердить DeleteComment(2)»
            // не отвечает на то, что человек сейчас сделает.
            Some(model::Intent::DeleteComment(index)) => {
                format!("удалить комментарий {}?  y / n", index + 1)
            }
            Some(model::Intent::UnlinkBlocker(index)) => {
                format!("снять зависимость {}?  y / n", index + 1)
            }
            // Перенос называет оба адреса: вопрос «перенести?» без адресов заставляет вспоминать,
            // куда именно человек нажал, а ошибка здесь меняет dot-ID всего поддерева.
            Some(model::Intent::ApplyMove) => format!(
                "перенести {}?  y / n",
                app.move_preview.clone().unwrap_or_default()
            ),
            Some(intent) => format!("подтвердить {intent:?}?  y / n"),
            None => String::new(),
        },
    }
}

/// Смещение прокрутки панели в виде, который принимает `Paragraph::scroll`.
///
/// Порядок кортежа у виджета — `(вертикаль, горизонталь)`, и это единственное место в программе,
/// где он перевёрнут относительно привычного: горизонтальная составляющая всегда ноль, панели
/// переносят строки по словам, и уехать вбок в них нечего.
fn offset_of(offset: usize) -> u16 {
    u16::try_from(offset).unwrap_or(u16::MAX)
}

/// Сколько строк займёт текст в колонке заданной ширины, с переносом по словам.
///
/// Своя мера вместо `Paragraph::line_count`: в ratatui 0.30 тот закрыт как нестабильный API, а без
/// меры прокрутка не имеет предела — колесо уводило бы панель в пустоту и возвращаться пришлось
/// бы столько же раз. Считается построчно, потому что `Paragraph` переносит каждую `Line`
/// отдельно и не склеивает соседние.
fn wrapped_height(lines: &[Line<'_>], width: usize) -> usize {
    let width = width.max(1);
    lines
        .iter()
        .map(|line| {
            let text: String = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            words_height(&text, width)
        })
        .sum()
}

/// Комментарий, разложенный по визуальным строкам; последняя подчёркнута.
///
/// Зачем свой перенос, если виджет умеет `Wrap`. Подчеркнуть нужно именно последнюю строку, а
/// до переноса неизвестно, какая она: у комментария в три слова последняя и первая совпадают, у
/// комментария на двадцать слов — нет. Атрибут на весь блок подчёркивал бы каждую строку и
/// граница превратилась бы в подчёркнутый абзац. Поэтому строки считаются здесь, а виджет
/// получает уже готовые — и `Wrap` для них становится пустым действием.
///
/// Подчёркивание тянется до правого края, а не по длине текста: обрывок под словом читается как
/// случайность, а линия до края — как граница.
///
/// Разметка (`markdown`) — часть этого же прохода: комментарий читают в панели карточки, и таблица,
/// заголовок и жирный обязаны быть видны так же, как в тексте, который человек набирал.
fn comment_lines(
    comment: &app::Comment,
    width: u16,
    style: Style,
    highlight: Style,
    zebra: &dyn Fn(usize) -> Color,
    shift: &dyn Fn(usize) -> usize,
    first_table: usize,
) -> (Vec<Line<'static>>, Vec<markdown::TableSpan>) {
    let width = usize::from(width).max(1);
    let blocks = markdown::parse(&comment.text, style, highlight);
    // Автор встаёт в начало первой строки, если она текстовая: «  hermes: смотри таблицу» читается
    // как реплика. Перед таблицей и заголовком он идёт отдельной строкой — иначе сетка начинается
    // с чужого имени и первая строка таблицы сдвинута на его длину.
    // Номер в начале — вход в правку: цифру видно, и по ней открывается редактор. Без него
    // правка существующего комментария была бы недостижима с экрана вовсе.
    // Правленый комментарий помечается: иначе исправленная реплика читается как исходная, и
    // спорят с текстом, которого уже не было.
    // Удалённый помечается ОТДЕЛЬНОЙ пометкой, а не той же, что правленый: «изменён» про текст,
    // «удалён» — про то, что перед человеком след, а не действующая реплика.
    let mark = if comment.deleted {
        " (удалён)"
    } else if comment.edited_at.is_some() {
        " (изменён)"
    } else {
        ""
    };
    let head = match comment.number {
        Some(number) => format!("{} {}{mark}: ", number, comment.author),
        None => format!("  {}{mark}: ", comment.author),
    };
    let compact = matches!(blocks.first(), None | Some(markdown::Block::Paragraph(_)));
    // В клетках: автор с иероглифами в имени занял бы вдвое больше, чем «столько же знаков».
    let budget = compact.then(|| width.saturating_sub(text::cells(&head)).max(4));
    let rendered = markdown::render(
        &blocks,
        &markdown::Look {
            width,
            base: style,
            highlight,
            first_budget: budget,
            zebra,
            shift,
            first_table,
        },
    );
    let mut rows = rendered.lines;
    // Сдвиг таблицы меняет её строки, но не номер полосы: он считается внутри `render`.
    let tables = rendered.tables;
    if compact {
        if rows.is_empty() {
            rows.push(Line::from(""));
        }
        let mut spans = vec![Span::styled(
            head.clone(),
            style.add_modifier(Modifier::BOLD),
        )];
        spans.extend(rows[0].spans.iter().cloned());
        rows[0] = Line::from(spans);
    } else {
        rows.insert(
            0,
            Line::from(Span::styled(
                match comment.number {
                    Some(number) => format!("{} {}{mark}", number, comment.author),
                    None => format!("  {}{mark}:", comment.author),
                },
                style.add_modifier(Modifier::BOLD),
            )),
        );
    }

    // Вставка строки автора сдвигает все номера на единицу — сведения о таблицах тоже.
    let tables: Vec<markdown::TableSpan> = tables
        .into_iter()
        .map(|span| {
            let shift = usize::from(!compact);
            markdown::TableSpan {
                rows: (span.rows.start + shift)..(span.rows.end + shift),
                band: span.band.map(|index| index + shift),
                width: span.width,
            }
        })
        .collect();

    let last = rows.len().saturating_sub(1);
    let rows: Vec<Line<'static>> = rows
        .into_iter()
        .enumerate()
        .map(|(index, mut line)| {
            if index == last {
                // Подчёркивание тянется до правого края: обрывок под словом читается как
                // случайность, а линия до края — как граница между комментариями.
                let len = markdown::line_cells(&line);
                if len < width {
                    line.spans.push(Span::styled(
                        " ".repeat(width - len),
                        line.spans.first().map_or(style, |span| span.style),
                    ));
                }
                line = line.style(style.add_modifier(Modifier::UNDERLINED));
            }
            line
        })
        .collect();
    (rows, tables)
}

/// Строк в одном абзаце: слова укладываются жадно, как это делает виджет.
///
/// Слово длиннее ширины занимает несколько строк — иначе длинный адрес или слово без пробелов
/// считались бы одной строкой, и предел прокрутки оказался бы меньше настоящего.
fn words_height(text: &str, width: usize) -> usize {
    // Защита внутри, а не только у вызывающего: функция публичная для тестов, и деление на ноль
    // здесь было бы паникой на ровном месте.
    let width = width.max(1);
    if text.trim().is_empty() {
        return 1;
    }
    let mut lines = 1usize;
    let mut used = 0usize;
    for word in text.split_whitespace() {
        let len = text::cells(word);
        let fits = if used == 0 {
            len <= width
        } else {
            used + 1 + len <= width
        };
        if fits {
            used = if used == 0 { len } else { used + 1 + len };
            continue;
        }
        if used != 0 {
            lines += 1;
        }
        // Слово начинается с новой строки; если оно шире панели, оно займёт несколько. `used`
        // здесь означает «сколько знаков слова уже занято на этой строке» — он же становится
        // остатком, поэтому обнулять его перед этим не нужно.
        let extra = len.div_ceil(width);
        lines += extra - 1;
        used = len - (extra - 1) * width;
    }
    lines
}

/// Панель проектов: ключ, счётчик узлов, пометка активного и курсора панели.
fn draw_panel(frame: &mut ratatui::Frame<'_>, app: &app::App, area: ratatui::layout::Rect) -> Hits {
    let theme = app.theme;
    let mut hits = Hits::default();
    let mut lines: Vec<Line<'_>> = Vec::new();
    for (index, project) in app.projects.iter().enumerate() {
        // Попадание считается от первой строки внутри рамки: сверху рамка, дальше по строке на
        // проект. Проекты, не влезшие в панель, попаданий не получают — кликнуть по ним нельзя,
        // и «попадание в невидимое» было бы ложью.
        let y = area.y + 1 + index as u16;
        if y + 1 < area.y + area.height {
            hits.add(
                ratatui::layout::Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1),
                Hit::Project(index),
            );
        }
        let active = index == app.state.active;
        let text = format!("{:<8} {:>4}", project.key, project.nodes);
        let mut line = Line::from(text);
        if active {
            // Активный проект — акцентом; курсор панели — фоном выделения. Две разные вещи:
            // «на какой доске я сейчас» и «на что переключит Enter».
            line = line.style(theme.focus_style().add_modifier(Modifier::BOLD));
        } else {
            line = line.style(theme.dim_style());
        }
        if active && app.state.focus == model::Focus::Projects {
            // Курсор панели — как соседняя строка таблицы: фон отступает от основы темы на те же
            // пять процентов, что и зебра, а не заливает строку обратным цветом. Обратная заливка
            // (#ebdbb2 в gruvbox) отличается от основы почти на всю яркость, и панель читалась
            // как кусок чужой темы. Видно курсор и так: текст идёт акцентом и полужирным.
            line = line.style(
                theme
                    .focus_style()
                    .bg(theme.zebra(index))
                    .add_modifier(Modifier::BOLD),
            );
        }
        lines.push(line);
    }
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_for(app, model::Focus::Projects))
                .title(" проекты "),
        ),
        area,
    );
    hits
}

/// Рамка панели: в фокусе — акцент темы, без фокуса — обычная рамка.
fn border_for(app: &app::App, panel: model::Focus) -> Style {
    if app.state.focus == panel {
        app.theme.focus_style()
    } else {
        app.theme.border_style()
    }
}

/// Форма узла: поля по одному, текущее помечено.
///
/// Показываются ВСЕ поля сразу, а не одно: человек должен видеть, что он уже ввёл, иначе
/// исправление опечатки в третьем поле требует помнить первые два.
fn draw_form(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) {
    let theme = app.theme;
    // Заголовок называет родителя: без него вставка по Insert выглядит как создание ещё одного
    // корневого эпика, и человек узнаёт, куда попал узел, только после записи.
    //
    // Три формы делят один экран, и заголовок обязан назвать, какая из них открыта: у формы
    // резерва поля не «название» и «описание», а одно — ресурс, и по подписи это неочевидно.
    let title: String = if app.reserving.is_some() {
        " взять ресурс (path:src/api, glob:…, port:8080) ".to_string()
    } else if app.template.is_some() {
        match app.template.as_deref() {
            Some(name) => format!(" шаблон {name} "),
            None => " шаблон ".to_string(),
        }
    } else if app.state.editing.is_some() {
        " правка узла ".to_string()
    } else {
        match &app.form_parent {
            Some(parent) => format!(" новый узел в {parent} "),
            None => " новый узел ".to_string(),
        }
    };
    let mut lines: Vec<Line<'_>> = Vec::new();
    for (index, field) in app.state.fields.iter().enumerate() {
        let chosen = index == app.state.field;
        let marker = if chosen { ">" } else { " " };
        if model::field_is_multiline(&field.label) {
            // Многострочное значение — блоком, а не строкой. Показывать описание в одну строку
            // значит показывать переносы вместо текста, и править в такой строке абзац нельзя:
            // курсор уходит вправо за рамку, а Enter, набранный в однострочном поле, вставки не
            // делает. Панель правки открывается Enter с этого поля.
            let mut head = Line::from(format!("{marker} {}", field.label));
            head = if chosen {
                head.style(theme.selected_style())
            } else {
                head.style(theme.header_style())
            };
            lines.push(head);
            let rows: Vec<&str> = if field.value.is_empty() {
                vec![""]
            } else {
                field.value.lines().collect()
            };
            let shown = rows.len().min(BLOCK_ROWS);
            let body = if chosen {
                theme.text_style()
            } else {
                theme.dim_style()
            };
            for row in &rows[..shown] {
                lines.push(Line::from(format!("    │ {row}")).style(body));
            }
            if rows.len() > shown {
                // Хвост называется числом, а не обрезается молча: иначе «текст кончился» и
                // «текст не влез» выглядят одинаково, и человек правит по неполной картине.
                lines.push(
                    Line::from(format!(
                        "    │ … ещё {} строк — Enter откроет панель",
                        rows.len() - shown
                    ))
                    .style(theme.dim_style()),
                );
            }
            continue;
        }
        let mut line = Line::from(format!("{marker} {:<11} {}", field.label, field.value));
        line = if chosen {
            line.style(theme.selected_style())
        } else {
            line.style(theme.text_style())
        };
        lines.push(line);
    }
    lines.push(Line::from(""));
    lines.push(
        Line::from(
            "Tab — следующее поле, Enter — панель многострочного, Ctrl+S — записать, Esc — отменить",
        )
        .style(theme.dim_style()),
    );
    frame.render_widget(
        Paragraph::new(lines).block(with_status(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.focus_style())
                .title(title),
            status,
            area.width,
            theme,
            false,
        )),
        area,
    );
}

/// Каталог шаблонов: из чего развернуть ветку узлов.
///
/// Число узлов и имена переменных печатаются рядом с названием: без них выбор шаблона — это
/// выбор по имени, а «сколько создастся» и «что придётся вписать» человек узнаёт уже после
/// нажатия, когда дерево появилось.
fn draw_templates(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) {
    let theme = app.theme;
    let mut lines: Vec<Line<'_>> = Vec::new();
    if app.templates.is_empty() {
        lines.push(
            Line::from("  шаблонов нет: их заводят через `tasq template save`")
                .style(theme.dim_style()),
        );
    }
    for (index, template) in app.templates.iter().enumerate() {
        let nodes = template.tree.count();
        let vars = if template.variables.is_empty() {
            "без переменных".to_string()
        } else {
            format!("переменные: {}", template.variables.join(", "))
        };
        let scope = match template.project.as_deref() {
            Some(key) => format!(" [{key}]"),
            None => " [общий]".to_string(),
        };
        let text = format!("{:<24}{scope} {nodes} узл.  {vars}", template.name);
        let mut line = Line::from(text);
        line = if index == app.template_row {
            line.style(theme.selected_style())
        } else {
            line.style(theme.text_style())
        };
        lines.push(line);
    }
    frame.render_widget(
        Paragraph::new(lines).block(with_status(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.border_style())
                .title(" шаблоны (Enter — развернуть под узлом курсора, Esc — назад) "),
            status,
            area.width,
            theme,
            false,
        )),
        area,
    );
}

/// Журнал проекта: что произошло и когда (`tasq log`).
///
/// Сущность печатается отдельной колонкой: без неё `create` у узла и у комментария — одна и та
/// же строка, и по журналу нельзя понять, что именно создано. Это та же причина, по которой
/// колонка есть в CLI.
fn draw_log(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) {
    let theme = app.theme;
    let rows = app.log_rows();
    let mut lines: Vec<Line<'_>> = Vec::new();
    if rows.is_empty() {
        let text = if app.log_by_node {
            "  по этому узлу записей нет".to_string()
        } else {
            "  журнал пуст".to_string()
        };
        lines.push(Line::from(text).style(theme.dim_style()));
    }
    for (index, record) in rows.iter().enumerate() {
        let target = record.dot_id.as_deref().unwrap_or("-");
        let change = match (&record.old_value, &record.new_value) {
            (Some(old), Some(new)) => format!(" [{old} -> {new}]"),
            (None, Some(new)) => format!(" [-> {new}]"),
            (Some(old), None) => format!(" [{old} ->]"),
            (None, None) => String::new(),
        };
        let detail = match record.summary.as_deref() {
            Some(summary) => format!(" {summary}{change}"),
            None => change,
        };
        let text = format!(
            "{} {:<8} {:<10} {:<12}{}",
            stamp(&record.created_at),
            record.entity_type,
            record.action,
            target,
            detail
        );
        let mut line = Line::from(text);
        line = if index == app.log_row {
            line.style(theme.selected_style())
        } else {
            line.style(theme.text_style())
        };
        lines.push(line);
    }
    let title = if app.log_by_node {
        " журнал (f — весь проект, Esc — назад) "
    } else {
        " журнал (f — только этот узел, Esc — назад) "
    };
    frame.render_widget(
        Paragraph::new(lines).block(with_status(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.border_style())
                .title(title),
            status,
            area.width,
            theme,
            false,
        )),
        area,
    );
}

/// Обзор проекта: счётчики, что под угрозой, что без дат (`tasq_dashboard`).
fn draw_overview(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) {
    let theme = app.theme;
    let mut lines: Vec<Line<'_>> = Vec::new();
    let Some(summary) = app.overview.as_ref() else {
        lines.push(Line::from("  сводки нет").style(theme.dim_style()));
        frame.render_widget(
            Paragraph::new(lines).block(with_status(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(theme.border_style())
                    .title(" обзор (Esc — назад) "),
                status,
                area.width,
                theme,
                false,
            )),
            area,
        );
        return;
    };
    let heading = |text: &'static str| Line::from(text).style(theme.header_style());
    let counts: Vec<String> = summary
        .columns
        .iter()
        .map(|(status, count)| format!("{status} {count}"))
        .collect();
    lines.push(Line::from(format!(
        "узлов {:<6} аренд {:<6} со сроком под угрозой {}",
        summary.nodes,
        summary.leases,
        summary.at_risk.len()
    )));
    lines.push(Line::from(counts.join("   ")));
    if summary.at_risk.is_empty() {
        lines.push(
            Line::from("под угрозой никого: либо всё в срок, либо сроков нет")
                .style(theme.dim_style()),
        );
    } else {
        lines.push(heading("под угрозой"));
        for (dot_id, days_left) in summary.at_risk.iter().take(5) {
            let when = match days_left {
                days if *days < 0 => format!("просрочен на {} дн", -days),
                0 => "срок сегодня".to_string(),
                days => format!("{days} дн до срока"),
            };
            lines.push(Line::from(format!("{dot_id:<14} {when}")));
        }
    }
    if !summary.findings.is_empty() {
        lines.push(heading("без дат"));
        for finding in summary.findings.iter().take(5) {
            lines.push(Line::from(format!("· {finding}")));
        }
    }
    frame.render_widget(
        Paragraph::new(lines).block(with_status(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.border_style())
                .title(" обзор (Esc — назад) "),
            status,
            area.width,
            theme,
            false,
        )),
        area,
    );
}

/// Панель «что дальше»: кандидаты с причиной выбора, как их отдаёт `tasq next`.
///
/// Причина печатается всегда: без неё это просто отсортированный список, и человек не может ни
/// согласиться с порядком, ни возразить ему. Срок и разблокировка — те же поля, по которым
/// считается оценка, поэтому они видны, а не спрятаны в числе `score`.
fn draw_next(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) {
    let theme = app.theme;
    let mut lines: Vec<Line<'_>> = Vec::new();
    if app.next.is_empty() {
        lines.push(Line::from("  брать нечего").style(theme.dim_style()));
    }
    for (index, candidate) in app.next.iter().enumerate() {
        let due = match (&candidate.due_date, candidate.days_overdue) {
            (_, days) if days > 0 => format!("просрочен на {days} дн"),
            (Some(date), _) => format!("срок {date}"),
            (None, _) => String::new(),
        };
        let unblocks = match candidate.unblocks {
            0 => String::new(),
            1 => "разблокирует 1".to_string(),
            count => format!("разблокирует {count}"),
        };
        let text = format!(
            "{:<14} {:<8} {:<24} {} {}",
            candidate.dot_id, candidate.priority, candidate.reason, due, unblocks
        );
        let mut line = Line::from(text.trim_end().to_string());
        // Курсор — фоном, состояние — цветом текста: так же, как на доске и у держателей.
        line = if index == app.next_row {
            line.style(theme.selected_style())
        } else {
            line.style(theme.text_style())
        };
        lines.push(line);
    }
    frame.render_widget(
        Paragraph::new(lines).block(with_status(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.border_style())
                .title(" что дальше (Enter — узел, Esc — назад) "),
            status,
            area.width,
            theme,
            false,
        )),
        area,
    );
}

/// Панель держателей: кто что держит, сколько осталось и какие ресурсы заняты.
///
/// Только чтение. Остаток считается от часов на каждом кадре, а не берётся из базы: аренда истекает
/// сама, и «осталось 40 мин» обязано уменьшаться, даже если в базе ничего не произошло.
fn draw_holdings(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) {
    let theme = app.theme;
    let now = time::OffsetDateTime::now_utc();
    let mut lines: Vec<Line<'_>> = Vec::new();
    if app.holdings.is_empty() {
        lines.push(Line::from("  живых аренд нет").style(theme.dim_style()));
    }
    for (index, holding) in app.holdings.iter().enumerate() {
        let resources = if holding.reservations.is_empty() {
            String::new()
        } else {
            format!("  ресурсы: {}", holding.reservations.join(", "))
        };
        let text = format!(
            "{:<14} {:<12} осталось {:<10} попытка {}{resources}",
            holding.dot_id,
            holding.holder,
            remaining(&holding.expires_at, now),
            holding.attempt_no
        );
        let mut line = Line::from(text);
        // Истёкшая аренда показывается тускло, но остаётся в списке: `holdings` отдаёт только
        // живые, поэтому истёкшая тут — та, что истекла за время просмотра. Прятать её значило бы
        // менять список под руками без объяснения.
        // (Пометка отдельная от выбора: выбор — фон, состояние — цвет текста.)
        line = if index == app.holding_row {
            line.style(theme.selected_style())
        } else if remaining(&holding.expires_at, now) == "истекла" {
            line.style(theme.dim_style())
        } else {
            line.style(theme.text_style())
        };
        lines.push(line);
    }
    frame.render_widget(
        Paragraph::new(lines).block(with_status(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.border_style())
                .title(" держатели (Enter — узел, Esc — назад) "),
            status,
            area.width,
            theme,
            false,
        )),
        area,
    );
}

/// Панель фильтров доски: поля, которые `ls` принимает флагами.
///
/// Отдельная от формы не ради вида, а ради подсказки: `Ctrl+E` в фильтре не работает, и
/// приглашение «Enter — записать узел» здесь было бы ложью. Пустое поле — «условия нет», и это
/// сказано в заголовке: иначе человек ищет, чем снять фильтр.
fn draw_filter(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) {
    let theme = app.theme;
    let mut lines: Vec<Line<'_>> = Vec::new();
    for (index, field) in app.state.fields.iter().enumerate() {
        let marker = if index == app.state.field { ">" } else { " " };
        let mut line = Line::from(format!("{marker} {:<20} {}", field.label, field.value));
        line = if index == app.state.field {
            line.style(theme.selected_style())
        } else {
            line.style(theme.text_style())
        };
        lines.push(line);
    }
    lines.push(Line::from(""));
    lines.push(
        Line::from(
            "Tab — следующее поле, Enter — применить, Esc — отменить; пусто значит «без условия»",
        )
        .style(theme.dim_style()),
    );
    frame.render_widget(
        Paragraph::new(lines).block(with_status(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.focus_style())
                .title(" фильтры доски "),
            status,
            area.width,
            theme,
            false,
        )),
        area,
    );
}

/// Многострочный редактор: слева текст с курсором, справа — как он будет выглядеть.
///
/// Две панели, а не переключение «текст/вид»: предпросмотр нужен, чтобы писать разметку, не
/// угадывая, — и он бесполезен, если ради него надо уйти с того места, где правишь.
fn draw_editor(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) -> Hits {
    let mut hits = Hits::default();
    let theme = app.theme;
    let Some(buffer) = &app.editor else {
        return hits;
    };
    let [body, hint] = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(area);
    // На узком экране два столбца дают по сорок знаков — по такому не пишут и не читают. Там
    // панель одна, и `Ctrl+P` переключает её между текстом и разметкой.
    // `editor_preview` — единственный переключатель: он же решает, что показать на узком экране,
    // где обе панели сразу не влезают.
    let side_by_side = area.width >= NARROW_EDITOR && app.editor_preview;
    let preview_only = area.width < NARROW_EDITOR && app.editor_preview;
    let (left, right) = if side_by_side {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(50), Constraint::Min(20)]).areas(body);
        (left, Some(right))
    } else {
        (body, None)
    };
    if preview_only {
        // Предпросмотр — не текст: ставить по нему курсор значило бы угадывать, какой исходный
        // знак нарисован в этой клетке. Клик по нему не делает ничего.
        draw_preview(frame, app, left, " разметка · Ctrl+P — текст ");
        draw_editor_hint(frame, app, hint);
        return hits;
    }
    // Номера строк отнимают у текста свою ширину: без этого длинная строка уезжала бы под них.
    let gutter = line_numbers_width(buffer.lines().len());
    let width = usize::from(left.width.saturating_sub(2 + gutter as u16)).max(1);
    let height = usize::from(left.height.saturating_sub(2)).max(1);
    // Размер области запоминается ДО отрисовки: буфер читает его на следующем нажатии, и порядок
    // «нарисовали — нажали» тут единственный, при котором прокрутка поспевает за курсором.
    app.editor_view.set((
        u16::try_from(width).unwrap_or(1),
        u16::try_from(height).unwrap_or(1),
    ));

    let row = buffer.row();
    let offset = buffer.scroll();
    let mut lines: Vec<Line<'_>> = Vec::with_capacity(height);
    for index in offset..offset + height {
        let some = buffer.lines().get(index);
        let text = some.map(String::as_str).unwrap_or("");
        // Номер строки нужен не для навигации (её нет), а чтобы `Ctrl+Home` и `PgDn` не теряли
        // место: по номеру видно, где ты в тексте.
        let number = if some.is_some() {
            format!("{:>gutter$} ", index + 1)
        } else {
            " ".repeat(gutter + 1)
        };
        let mut line = Line::from(Span::styled(number, theme.dim_style()));
        if index != row {
            // Сдвиг и обрезка — в клетках: иероглиф занимает две, и строка, обрезанная «по знакам»,
            // вылезала бы за панель вдвое.
            let (shown, _) = text::cut_left(text, buffer.left());
            line.push_span(Span::styled(shown, theme.text_style()));
            lines.push(line);
            continue;
        }
        // Строка под курсором собирается из трёх частей: до курсора, символ под ним и остаток.
        // Символ рисуется инверсией — единственный способ показать место ввода в терминале, где
        // нет отдельного значка каретки.
        // Три части строки считаются в клетках, а режутся по графемам: на экране важно, сколько
        // места занято, а разрезать иероглиф или составной знак пополам нельзя.
        let caret = buffer.col_cells();
        let (visible, skipped) = text::cut_left(text, buffer.left());
        let before = text::take_left(&visible, caret.saturating_sub(skipped));
        let rest = &visible[before.len()..];
        let under = text::first_grapheme(rest);
        let after = text::take_left(
            &rest[under.len()..],
            width.saturating_sub(text::cells(&before) + text::cells(&under)),
        );
        line.push_span(Span::styled(before, theme.text_style()));
        if under.is_empty() {
            line.push_span(Span::styled(" ", theme.selected_style()));
        } else {
            line.push_span(Span::styled(under, theme.selected_style()));
        }
        line.push_span(Span::styled(after, theme.text_style()));
        lines.push(line);
    }
    frame.render_widget(
        Paragraph::new(lines).block(with_status(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.focus_style())
                .title(format!(
                    " {} ",
                    app.editor_field.as_deref().unwrap_or("текст")
                )),
            status,
            left.width,
            theme,
            false,
        )),
        left,
    );

    if let Some(right) = right {
        draw_preview(frame, app, right, " разметка ");
    }
    // Текстовая область — внутренняя часть рамки за номерами строк. Клик по номерам попадает сюда
    // же: ставить курсор в начало строки по клику на её номер — обычное дело.
    let text_area = ratatui::layout::Rect {
        x: left.x + 1,
        y: left.y + 1,
        width: left.width.saturating_sub(2),
        height: left.height.saturating_sub(2),
    };
    if text_area.width > 0 && text_area.height > 0 {
        hits.add(
            text_area,
            Hit::EditorText {
                // Номер плюс пробел после него: текст начинается за ними обоими.
                text_x: left.x + 1 + gutter as u16 + 1,
                top: left.y + 1,
                scroll: buffer.scroll(),
                left: buffer.left(),
            },
        );
    }
    draw_editor_hint(frame, app, hint);
    hits
}

/// Правая панель редактора: разметка, собранная тем же кодом, что и карточка.
///
/// Прокрутка ведётся за курсором, и точка отсчёта считается ЧЕСТНО: разметка до курсора
/// рендерится тем же кодом, и её высота — это строка, на которой стоит курсор. Считать «строка в
/// строку» было бы догадкой: заголовок и таблица занимают больше одной строки, и предпросмотр
/// уезжал бы от того места, где человек правит.
fn draw_preview(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    title: &str,
) {
    let theme = app.theme;
    let Some(buffer) = &app.editor else {
        return;
    };
    let width = usize::from(area.width.saturating_sub(2)).max(1);
    let rendered = markdown::render(
        &markdown::parse(&buffer.text(), theme.text_style(), comment_highlight(theme)),
        &markdown::Look {
            width,
            base: theme.text_style(),
            highlight: comment_highlight(theme),
            first_budget: None,
            zebra: &|index| theme.zebra(index),
            shift: &|_| 0,
            first_table: 0,
        },
    );
    let anchor = preview_anchor(buffer, width);
    let visible = usize::from(area.height.saturating_sub(2)).max(1);
    let shift = anchor.saturating_sub(visible.saturating_sub(1));
    frame.render_widget(
        Paragraph::new(rendered.lines)
            .scroll((u16::try_from(shift).unwrap_or(0), 0))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(theme.border_style())
                    .title(title),
            ),
        area,
    );
}

/// Строка подсказки под панелями.
fn draw_editor_hint(frame: &mut ratatui::Frame<'_>, app: &app::App, area: ratatui::layout::Rect) {
    frame.render_widget(
        Paragraph::new(Line::from(
            "Ctrl+S — записать в поле, Esc — отменить, Ctrl+P — текст или разметка",
        ))
        .style(app.theme.dim_style()),
        area,
    );
}

/// Ширина колонки номеров: по числу строк, но не больше четырёх знаков.
fn line_numbers_width(lines: usize) -> usize {
    lines.to_string().len().min(4)
}

/// Порог, ниже которого две панели рядом бесполезны: по сорок знаков не читают.
const NARROW_EDITOR: u16 = 110;

/// Строка предпросмотра, на которой стоит курсор: высота разметки до курсора.
///
/// Очень длинный текст (свыше [`ANCHOR_LIMIT`]) считается без этой точки: разбирать мегабайт на
/// каждое нажатие дороже, чем польза от точной прокрутки, а такой текст в поле описания не пишут.
fn preview_anchor(buffer: &editor::Buffer, width: usize) -> usize {
    if buffer.text().len() > ANCHOR_LIMIT {
        return buffer.row();
    }
    let mut prefix: String = buffer
        .lines()
        .iter()
        .take(buffer.row())
        .map(|line| format!("{line}\n"))
        .collect();
    if let Some(line) = buffer.lines().get(buffer.row()) {
        prefix.extend(line.chars().take(buffer.col()));
    }
    let look = markdown::Look {
        width,
        base: Style::default(),
        highlight: Style::default(),
        first_budget: None,
        zebra: &|_| Color::Reset,
        shift: &|_| 0,
        first_table: 0,
    };
    markdown::render(
        &markdown::parse(&prefix, Style::default(), Style::default()),
        &look,
    )
    .lines
    .len()
}

/// Порог, после которого прокрутка предпросмотра считается по строке, а не по разметке.
const ANCHOR_LIMIT: usize = 20_000;

/// Поиск: строка запроса и результаты.
fn draw_search(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) {
    let theme = app.theme;
    let [query, results] =
        Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(area);
    // Заголовок называет назначение: поиск, открытый клавишей `l`, ставит зависимость, и Enter в
    // нём не «открывает узел». Один экран с двумя исходами обязан сказать, какой исход будет.
    let (title, hint) = match app.state.search_purpose {
        model::SearchPurpose::Blocker => (
            " зависимость: кого ждёт ",
            " результат (Enter — сделать зависимостью, Esc — назад) ",
        ),
        model::SearchPurpose::Move => (
            " перенос: новый родитель ",
            " результат (Enter — предпросмотр переноса, Esc — назад) ",
        ),
        model::SearchPurpose::Open => (" поиск ", " результат (Enter — открыть, Esc — назад) "),
    };
    frame.render_widget(
        Paragraph::new(Line::from(format!("/{}", app.state.input)).style(theme.text_style()))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(theme.focus_style())
                    .title(title),
            ),
        query,
    );
    let mut lines: Vec<Line<'_>> = Vec::new();
    for (index, (dot_id, title)) in app.state.results.iter().enumerate() {
        let mut line = Line::from(format!("{:<14} {title}", dot_id));
        line = if index == app.state.result {
            line.style(theme.selected_style())
        } else {
            line.style(theme.text_style())
        };
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(Line::from("  введите запрос").style(theme.dim_style()));
    }
    frame.render_widget(
        Paragraph::new(lines).block(with_status(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.border_style())
                .title(hint),
            status,
            results.width,
            theme,
            false,
        )),
        results,
    );
}
/// Дата-время из базы в виде, пригодном для чтения человеком: `2026-12-05 20:33`.
///
/// В базе время лежит строкой RFC 3339 (`2026-12-05T20:33:48.249Z`). Печатать её как есть
/// значило бы тратить колонку на `T` и миллисекунды, которых никто не читает; часовой пояс не
/// пересчитывается — экран показывает то же время, что и `ls --json`, иначе два ответа на один
/// вопрос разошлись бы.
fn stamp(iso: &str) -> String {
    match iso.split_once('T') {
        Some((date, rest)) if rest.len() >= 5 => format!("{date} {}", &rest[..5]),
        _ => iso.to_string(),
    }
}

/// Возраст строки времени словами: «2 ч назад».
///
/// Часы и дни считаются по UTC, как и всё время в базе. Врут они только при расхождении часов
/// машины с базой, и тогда разница видна сразу: отрицательный возраст печатается как «сейчас».
fn age(iso: &str, now: time::OffsetDateTime) -> String {
    use time::format_description::well_known::Rfc3339;
    let Ok(then) = time::OffsetDateTime::parse(iso, &Rfc3339) else {
        return String::new();
    };
    let seconds = (now - then).whole_seconds();
    match seconds {
        s if s < 60 => "сейчас".to_string(),
        s if s < 3_600 => format!("{} мин назад", s / 60),
        s if s < 86_400 => format!("{} ч назад", s / 3_600),
        s => format!("{} дн назад", s / 86_400),
    }
}

/// Сколько осталось до момента — словами, и «истекла» вместо отрицательного числа.
///
/// Считается от часов, а не от событий базы: аренда тикает сама, и остаток обязан уменьшаться на
/// экране, даже если в базе ничего не произошло. Отрицательный остаток не печатается числом: «-3
/// мин» читается как ошибка, а не как «аренда кончилась».
fn remaining(iso: &str, now: time::OffsetDateTime) -> String {
    use time::format_description::well_known::Rfc3339;
    let Ok(then) = time::OffsetDateTime::parse(iso, &Rfc3339) else {
        return String::new();
    };
    let seconds = (then - now).whole_seconds();
    match seconds {
        s if s <= 0 => "истекла".to_string(),
        s if s < 60 => format!("{s} с"),
        s if s < 3_600 => format!("{} мин", s / 60),
        s => format!("{} ч {} мин", s / 3_600, s % 3_600 / 60),
    }
}

/// Путь, усечённый посередине: `/srv/…/itt-1234`.
///
/// Вбок путь не прокрутить: карточка рисует строку целиком. Обрезать хвост значило бы потерять
/// имя дерева — единственное, что различает два worktree одного проекта, поэтому усекается
/// середина, а начало и конец остаются.
fn short_path(path: &str, width: usize) -> String {
    // Меряется в клетках и режется по графемам: путь с именем каталога на иероглифах — редкость,
    // но резать составной знак или иероглиф пополам нельзя ни в каком случае.
    if text::cells(path) <= width || width < 8 {
        return path.to_string();
    }
    let keep = width.saturating_sub(1);
    let head = keep / 2;
    let left = text::take_left(path, head);
    let right = text::take_right(&path[left.len()..], keep - head);
    format!("{left}…{right}")
}

/// Карточка узла: единственный полный вид узла — метаданные, контекст, описание, заметки,
/// комментарии, с прокруткой по строкам и полосой на границе.
///
/// Панели «узел» справа больше нет: она показывала то же самое, только в виде списка и на широком
/// окне, и комментарии были доступны лишь там — то есть в канбане их не было вовсе. Два вида
/// одного узла расходятся при первой правке, и человек не знает, какому верить.
fn draw_card(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) -> Hits {
    let theme = app.theme;
    let mut hits = Hits::default();
    let Some(row) = app.selected() else {
        frame.render_widget(
            Paragraph::new("узел не выбран")
                .style(theme.dim_style().bg(theme.background))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(theme.border_style())
                        .title(CARD_TITLE)
                        .title_bottom(
                            status
                                .border(area.width, theme, false)
                                .unwrap_or_else(|| card_hint(area, theme)),
                        ),
                ),
            area,
        );
        hits.add(card_back(area), Hit::Back);
        return hits;
    };
    let node_status = app.selected_status().unwrap_or("-");
    let width = usize::from(area.width.saturating_sub(2)).max(1);
    let heading = |text: &'static str| Line::from(text).style(theme.header_style());
    let mut lines: Vec<Line<'static>> = vec![
        Line::from(if row.deleted {
            format!("{}   (удалён — r вернёт)", row.dot_id)
        } else {
            row.dot_id.clone()
        })
        .style(if row.deleted {
            theme.dim_style()
        } else {
            theme.header_style()
        }),
        Line::from(row.title.clone()).style(theme.text_style()),
        Line::from(""),
        Line::from(format!(
            "статус {}   приоритет {}   прогресс {}",
            node_status, row.priority, row.progress
        ))
        .style(Style::default().fg(theme.status(node_status))),
        Line::from(format!(
            "покрыто {}   срок {}",
            row.progress,
            row.due_date.as_deref().unwrap_or("-")
        ))
        .style(theme.dim_style()),
        match &row.lease_holder {
            Some(holder) => {
                // Остаток рядом с держателем: без срока «держатель tui» не отвечает на вопрос
                // «сколько у меня времени». Пустое значение не печатается — строка не должна
                // заканчиваться словом «осталось».
                let left = app
                    .meta
                    .lease_expires_at
                    .as_deref()
                    .map(|at| {
                        format!(
                            "   осталось {}",
                            remaining(at, time::OffsetDateTime::now_utc())
                        )
                    })
                    .unwrap_or_default();
                Line::from(format!("держатель {holder}{left}"))
                    .style(Style::default().fg(theme.leased))
            }
            None => Line::from("держатель -").style(theme.dim_style()),
        },
        // Даты и дерево. `изменён` — это `updated_at` узла; комментарий его не двигает, поэтому
        // свежий комментарий называется отдельной строкой, иначе строка «изменён» врала бы про
        // то, что изменилось.
        Line::from({
            let now = time::OffsetDateTime::now_utc();
            format!(
                "создан {} ({})   изменён {} ({})",
                stamp(&app.meta.created_at),
                age(&app.meta.created_at, now),
                stamp(&app.meta.updated_at),
                age(&app.meta.updated_at, now)
            )
        })
        .style(theme.dim_style()),
        match &app.meta.commented_at {
            Some(at) => Line::from(format!(
                "комментарий {} ({})",
                stamp(at),
                age(at, time::OffsetDateTime::now_utc())
            ))
            .style(theme.dim_style()),
            None => Line::from(""),
        },
        Line::from(match &app.meta.worktree {
            Some(path) => format!("worktree {}", short_path(path, width)),
            None => "worktree -".to_string(),
        })
        .style(theme.dim_style()),
    ];

    // Текст переносится ЗАРАНЕЕ, а не виджетом: `Wrap` включён быть не может. Он переносил бы
    // строки таблицы в комментарии, и горизонтальная прокрутка показывала бы то же самое, что и
    // без неё. Раз строки готовит кадр, высота панели и предел прокрутки считаются по ним же.
    let block = |text: &str, style: Style, indent: usize, out: &mut Vec<Line<'static>>| {
        for paragraph in text.split('\n') {
            if paragraph.trim().is_empty() {
                continue;
            }
            let mut wrapped =
                markdown::wrap_plain(paragraph, width.saturating_sub(indent).max(1), style);
            if let Some(first) = wrapped.first_mut() {
                let mut spans = vec![Span::raw(" ".repeat(indent))];
                spans.append(&mut first.spans);
                *first = Line::from(spans);
            }
            out.extend(wrapped);
        }
    };

    if !app.context.is_empty() {
        lines.push(Line::from(""));
        lines.push(heading("контекст"));
        for entry in &app.context {
            block(entry, theme.text_style(), 2, &mut lines);
        }
    }
    // Зависимости: «ждёт» с номерами (по номеру снимается) и «разблокирует» без них — снять
    // можно только то, что узел ждёт сам; обратное ребро принадлежит другому узлу.
    if !app.blockers.is_empty() {
        lines.push(Line::from(""));
        lines.push(heading("ждёт"));
        for (index, (_, text)) in app.blockers.iter().enumerate() {
            // Номер только пока взвод снятия: в обычном виде он значил бы «правка комментария»,
            // и человек нажал бы цифру, ожидая зависимость.
            let number = match app.state.card_action {
                model::CardAction::Unlink => format!("{} ", index + 1),
                _ => String::new(),
            };
            block(
                &format!("{number}{text}"),
                theme.text_style(),
                2,
                &mut lines,
            );
        }
    }
    if !app.transitive.is_empty() {
        lines.push(Line::from(""));
        lines.push(heading("ждёт через"));
        for entry in &app.transitive {
            block(entry, theme.dim_style(), 2, &mut lines);
        }
    }
    if !app.blocks.is_empty() {
        lines.push(Line::from(""));
        lines.push(heading("разблокирует"));
        for entry in &app.blocks {
            block(entry, theme.text_style(), 2, &mut lines);
        }
    }
    let mut table_spans: Vec<markdown::TableSpan> = Vec::new();
    if !app.detail.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(heading("описание"));
        // Описание — тоже разметка, а не простой текст: его пишут там же, где и комментарии, и
        // таблица в описании — обычное дело. Раньше здесь был простой перенос, и `| a | b |` в
        // описании оставался палками, хотя в комментарии под ним рисовался сеткой — две
        // поверхности одного текста вели себя по-разному.
        let rendered = markdown::render(
            &markdown::parse(
                app.detail.trim_end(),
                theme.text_style(),
                comment_highlight(theme),
            ),
            &markdown::Look {
                width,
                base: theme.text_style(),
                highlight: comment_highlight(theme),
                first_budget: None,
                zebra: &|index| theme.zebra(index),
                shift: &|index| app.state.table_hscroll.get(index).copied().unwrap_or(0),
                first_table: table_spans.len(),
            },
        );
        let base = lines.len();
        for mut span in rendered.tables {
            span.rows = (span.rows.start + base)..(span.rows.end + base);
            span.band = span.band.map(|index| index + base);
            table_spans.push(span);
        }
        lines.extend(rendered.lines);
    }
    if !app.comments.is_empty() {
        lines.push(Line::from(""));
        lines.push(heading("комментарии"));
        for comment in &app.comments {
            // Подчёркивание последней визуальной строки вместо разделителя: граница стоила бы
            // целой строки экрана, а атрибут ячейки места не занимает.
            let (rows, tables) = comment_lines(
                comment,
                area.width.saturating_sub(2),
                theme.dim_style(),
                comment_highlight(theme),
                &|index| theme.zebra(index),
                &|index| app.state.table_hscroll.get(index).copied().unwrap_or(0),
                table_spans.len(),
            );
            // Номера строк таблиц склеиваются между комментариями: комментариев несколько, а
            // таблица в карточке нумеруется сквозняком — по этому номеру она и едет.
            let base = lines.len();
            for mut span in tables {
                span.rows = (span.rows.start + base)..(span.rows.end + base);
                span.band = span.band.map(|index| index + base);
                table_spans.push(span);
            }
            lines.extend(rows);
        }
    }
    // История статусов: ответ на вопрос «почему задача сейчас здесь». Последние сверху —
    // свежее важнее давнего, а ответ «как мы сюда пришли» нужен первым. Полная история в
    // карточке была бы логом в логе, поэтому хвост называет число и команду, где он весь.
    if !app.history.is_empty() {
        lines.push(Line::from(""));
        lines.push(heading("история"));
        for transition in app.history.iter().rev().take(HISTORY_IN_CARD) {
            let from = transition.from.as_deref().unwrap_or("создан");
            // Исполнитель печатается только когда он есть: у переходов по аренде он бывает
            // пустым, и «()» в строке читалось бы как пропавшее имя.
            let actor = transition
                .actor
                .as_deref()
                .map(|who| format!(" · {who}"))
                .unwrap_or_default();
            lines.push(Line::from(format!(
                "{} {from} -> {} — {}{actor}",
                stamp(&transition.at),
                transition.to,
                transition.reason
            )));
        }
        if app.history.len() > HISTORY_IN_CARD {
            lines.push(
                Line::from(format!(
                    "ещё {} — `tasq history`",
                    app.history.len() - HISTORY_IN_CARD
                ))
                .style(theme.dim_style()),
            );
        }
    }
    // Подсказки здесь больше нет: она стоит в НИЖНЕЙ РАМКЕ карточки. Рамка — подпись панели, а не
    // содержимое: в содержимом подсказка занимала строку, уезжала при прокрутке и исчезала с
    // длинным текстом, а её место — то, что видно всегда.

    // Предел прокрутки — в строках после переноса: длинное описание переносится, и предел по
    // числу абзацев останавливал бы листание на середине абзаца.
    let rows = usize::from(area.height.saturating_sub(2)).max(1);
    let height = wrapped_height(&lines, width);
    let pane = Pane {
        rows,
        max: height.saturating_sub(rows),
        // Карточка — текст: элемент здесь строка текста, запас как у панелей.
        margin: 0,
    };
    hits.card = pane;
    // Сколько знаков не влезло по ширине: это предел горизонтальной прокрутки. Считается по
    // строкам, а не по самому широкому блоку: сумма переносов не важна, важно, насколько самая
    // длинная строка вышла за панель.
    let widest = lines.iter().map(markdown::line_cells).max().unwrap_or(0);
    let _ = widest;
    let offset = app.state.card_scroll.min(pane.max);
    // Полосы под таблицами: только у тех, что шире панели, и только пока их строка в окне.
    hits.tables_wide = table_spans
        .iter()
        .map(|span| span.width.saturating_sub(width))
        .collect();
    hits.table_rows = table_spans.iter().map(|span| span.rows.clone()).collect();
    for (index, span) in table_spans.iter().enumerate() {
        let Some(band) = span.band else {
            continue;
        };
        if band < offset || band >= offset + rows {
            continue;
        }
        let y = area.y + 1 + u16::try_from(band - offset).unwrap_or(0);
        let track = ratatui::layout::Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1);
        hits.add(
            track,
            Hit::Scrollbar(hits::Bar {
                pane: PaneId::Table(index),
                track,
                max: span.width.saturating_sub(width),
            }),
        );
    }
    // Фон панели — фон ТЕМЫ, а не терминала. Зебра таблиц считается от `theme.background` (полосы
    // на 5 % темнее и светлее основы), и без закрашенной основы полосы висели цветными
    // прямоугольниками на чужом фоне: цифры были из темы, а вокруг стоял цвет терминала.
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(theme.background))
            .scroll((offset_of(offset), 0))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(theme.focus_style())
                    .title(CARD_TITLE)
                    .title_bottom(
                        status
                            .border(area.width, theme, false)
                            .unwrap_or_else(|| card_hint(area, theme)),
                    ),
            ),
        area,
    );
    // Стрелка — то же, что `Esc`: уводит с карточки на доску. Отдельное попадание, а не вся
    // рамка: рамка — граница панели, и клик по ней где угодно уводил бы с карточки, хотя человек
    // мог просто промахнуться мимо ссылки.
    hits.add(card_back(area), Hit::Back);
    if let Some((rect, hit)) = scrollbar_hit(frame, theme, area, pane, offset, PaneId::Card) {
        hits.add(rect, hit);
    }
    hits
}

/// Чем подсвечивается `**жирный**` в комментарии.
///
/// Цвет ОСНОВНОГО текста: комментарий набран приглушённым оттенком того же тона, и важное слово
/// отличается от него яркостью, а не чужим цветом. Раньше здесь стоял `theme.header` — цвет шапки
/// таблиц; в gruvbox и nord он голубой, и подсветка читалась как взятая из другой палитры.
fn comment_highlight(theme: crate::tui::theme::Theme) -> Style {
    Style::default().fg(theme.text)
}

/// Клавиши карточки — подписью в нижней границе рамки.
///
/// Обрезается по ширине панели: подпись длиннее рамки вылезла бы за неё и легла поверх соседней
/// панели или за край экрана. Многоточие ставится, только если что-то действительно отрезали —
/// «обрывок без знака» читается как опечатка.
fn card_hint(area: ratatui::layout::Rect, theme: crate::tui::theme::Theme) -> Line<'static> {
    const HINT: &str =
        " m — комментарий, 1-5 — правка, x — удалить, l/L — зависимости, e — узел, Esc — назад ";
    let room = usize::from(area.width.saturating_sub(2)).max(1);
    let text: String = if text::cells(HINT) <= room {
        HINT.to_string()
    } else {
        let mut cut = text::take_left(HINT, room.saturating_sub(1));
        cut.push('…');
        cut
    };
    Line::from(text).style(theme.dim_style())
}

/// Доска списком: строка на узел.
/// Полоса прокрутки на правой границе окна — только если прокручивать есть что.
///
/// «Есть что» — это `max > 0`, то есть содержимое не влезло. Полоса на коротком списке хуже
/// отсутствующей: она обещает движение, которого нет, и человек ищет, что он упустил.
///
/// Полоса стоит НА линии рамки (`width − 1`), а не рядом с ней: рамка — это и есть граница окна,
/// и полоса внутри читалась бы как ещё один столбец текста, отнимая место у содержимого.
/// Поэтому трек рисуется символом рамки: где прокручивать нечего, линия остаётся прежней.
fn draw_scrollbar(
    frame: &mut ratatui::Frame<'_>,
    theme: crate::tui::theme::Theme,
    area: ratatui::layout::Rect,
    pane: Pane,
    offset: usize,
) -> Option<hits::Bar> {
    if pane.max == 0 || area.width < 2 || area.height < 3 {
        return None;
    }
    let track = ratatui::layout::Rect::new(
        area.x + area.width - 1,
        area.y + 1,
        1,
        area.height.saturating_sub(2),
    );
    let mut state = ScrollbarState::new(pane.max).position(offset);
    let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(Some("│"))
        .thumb_symbol("┃")
        .style(theme.border_style())
        .thumb_style(Style::default().fg(theme.text));
    frame.render_stateful_widget(bar, track, &mut state);
    Some(hits::Bar {
        // Панель подставляет вызывающий: у четырёх полос разные смещения, и угадывать, чья это,
        // по координатам значило бы завести второе правило раскладки.
        pane: hits::PaneId::List,
        track,
        max: pane.max,
    })
}

/// Полоса прокрутки плюс попадание на ней.
///
/// Полоса — не украшение: если по ней нельзя попасть, она обещает управление, которого нет, и
/// человек пробует мышью именно её, а не колесо.
fn scrollbar_hit(
    frame: &mut ratatui::Frame<'_>,
    theme: crate::tui::theme::Theme,
    area: ratatui::layout::Rect,
    pane: Pane,
    offset: usize,
    id: hits::PaneId,
) -> Option<(ratatui::layout::Rect, Hit)> {
    let bar = draw_scrollbar(frame, theme, area, pane, offset)?;
    let bar = hits::Bar { pane: id, ..bar };
    Some((bar.track, Hit::Scrollbar(bar)))
}

fn draw_list(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) -> Hits {
    let theme = app.theme;
    let mut hits = Hits::default();
    let selected_flat = selected_index(&app.board, app.state.column, app.state.row);
    let mut rows: Vec<Row<'_>> = Vec::new();
    let mut offset = 0usize;
    for column in &app.board.columns {
        for (index, row) in column.rows.iter().enumerate() {
            // Выделение красит ЯЧЕЙКИ, а не только строку: `Cell::style` заменяет `Row::style`
            // для занятых знаком мест, поэтому фон выделения сам по себе оставлял у текста
            // прежний цвет — в gruvbox адрес и название совпадали с фоном (контраст 1.0),
            // приглушённые колонки давали 3:1. Смысловые цвета на выделенной строке уступают
            // читаемости: статус в ней всё равно написан словом.
            let selected = Some(offset + index) == selected_flat;
            let paint = |style: Style| {
                if selected {
                    theme.selected_style()
                } else {
                    style
                }
            };
            let holder = match &row.lease_holder {
                Some(holder) => {
                    Cell::from(holder.clone()).style(paint(Style::default().fg(theme.leased)))
                }
                None => Cell::from("-").style(paint(theme.dim_style())),
            };
            // Просрочка — отдельным флагом в названии: цвет строки уже занят статусом, и
            // второй цвет на той же строке читался бы как «и то, и это».
            let mut title = row.title.clone();
            // Пометка словами, а не только цветом: цвет строки уже занят статусом и просрочкой,
            // а «тускло» на светлой теме читается как обычная строка.
            if row.deleted {
                title.push_str("  (удалён)");
            }
            if row.days_overdue > 0 {
                title.push_str(&format!("  просрочено {}", row.days_overdue));
            }
            let mut line = Row::new(vec![
                Cell::from(column.status.clone())
                    .style(paint(Style::default().fg(theme.status(&column.status)))),
                Cell::from(row.dot_id.clone()).style(paint(theme.text_style())),
                Cell::from(row.priority.clone()).style(paint(theme.dim_style())),
                Cell::from(row.progress.clone()).style(paint(theme.dim_style())),
                holder,
                Cell::from(title).style(paint(if row.deleted {
                    theme.dim_style()
                } else if row.days_overdue > 0 {
                    Style::default().fg(theme.overdue)
                } else {
                    theme.text_style()
                })),
            ]);
            // Зебра от фона темы: у светлых тем полосы светлее основы, у тёмных — темнее.
            // Фон выделенной строки закрашивает её целиком — до края, за последнюю колонку.
            line = line.style(Style::default().bg(if selected {
                theme.selected_bg
            } else {
                theme.zebra(index)
            }));
            rows.push(line);
        }
        offset += column.rows.len();
    }

    let header = Row::new(vec![
        "status",
        "id",
        "prio",
        "покрыто",
        "держатель",
        "название",
    ])
    .style(theme.header_style());

    // Прокрутка: до этого таблица рисовала ВСЕ строки, и на доске длиннее экрана курсор уходил
    // за нижний край — клавиши двигали его, а видно было только начало. `visible` — сколько строк
    // влезает: рамка сверху и снизу плюс строка шапки.
    //
    // `Table` сам окно не двигает: смещение живёт в `TableState`, поэтому таблица рисуется
    // состоятельной. Состояние создаётся на каждый кадр — держать его в `App` значило бы
    // синхронизировать два источника одного числа (смещение я считаю из курсора и высоты), а
    // рассинхрон здесь выглядит как «список уехал и курсора не видно».
    let visible = usize::from(area.height.saturating_sub(3)).max(1);
    let total: usize = app
        .board
        .columns
        .iter()
        .map(|column| column.rows.len())
        .sum();
    // Смещение берётся из состояния и подтягивается к курсору той же функцией, что и при движении.
    //
    // Хранится оно в состоянии, потому что «окно стоит, пока курсор внутри» — свойство состояния, а
    // не кадра. Но кадр обязан показать курсор, даже если состояние отстало: первый шаг может
    // случиться до первого кадра, когда окно ещё нечем измерять, а окно изменило размер — предел
    // стал меньше сохранённого. Подтягивание здесь не прибивает курсор к строке (это делала прежняя
    // формула `курсор − запас`): оно двигает окно только когда курсор вышел за границу с запасом.
    let pane = Pane {
        rows: visible,
        max: total.saturating_sub(visible),
        // Строка таблицы занимает одну экранную строку — запас как в списке.
        margin: model::SCROLL_MARGIN,
    };
    // Кадр рисует ОКНО, а не курсор: смещение — состояние, и трогать его отрисовка не имеет права.
    // Здесь стоял `keep_visible`, и он перебивал сделанное руками: полоса ставила окно на конец
    // списка, а следующий кадр отъезжал назад, чтобы оставить запас над курсором, — до последней
    // строки было не доехать ни мышью, ни перетаскиванием.
    let scroll = app.state.list_scroll.min(pane.max);
    hits.list = pane;
    // Строки экрана: первая — под рамкой (1) и шапкой таблицы (1), дальше по строке на узел.
    // Плоский индекс переводится в пару «колонка, строка» той же нумерацией, что у `offset` выше,
    // иначе клик открывал бы соседа из другой колонки.
    for step in 0..visible {
        let y = area.y + 2 + step as u16;
        if y + 1 >= area.y + area.height {
            break;
        }
        let Some((column, row)) = column_row_of(&app.board, scroll + step) else {
            break;
        };
        hits.add(
            ratatui::layout::Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1),
            Hit::Row { column, row },
        );
    }
    let mut table_state = ratatui::widgets::TableState::default();
    *table_state.offset_mut() = scroll;

    frame.render_stateful_widget(
        Table::new(
            rows,
            [
                Constraint::Length(11),
                Constraint::Length(14),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(12),
                Constraint::Min(10),
            ],
        )
        .header(header)
        .block(with_status(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_for(app, model::Focus::Board))
                .title(" доска "),
            status,
            area.width,
            theme,
            true,
        )),
        area,
        &mut table_state,
    );
    if let Some((rect, hit)) = scrollbar_hit(frame, theme, area, hits.list, scroll, PaneId::List) {
        hits.add(rect, hit);
    }
    hits
}

/// Доска канбаном: колонки статусов рядом, узлы внутри колонки, внизу — текст задачи.
///
/// Тот же курсор, что у списка: `h`/`l` ходят по колонкам, `j`/`k` — по строкам внутри. На
/// нескольких колонках это единственное осмысленное соответствие, и оно делает переключение вида
/// безболезненным — курсор остаётся на том же узле.
///
/// Нижние 20 % экрана отданы тексту выбранной задачи. В колонке шириной в десять знаков от
/// названия остаётся «TUI: инт…», и без панели канбан показывает адреса, а не работу.
fn draw_kanban(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) -> Hits {
    let theme = app.theme;
    let mut hits = Hits::default();
    // Панель текста — пятая часть экрана ПЛЮС одна строка, но не меньше трёх строк и не больше
    // половины: пятая часть от двадцати строк даёт четыре, а текст задачи в четыре строки обычно
    // не влезает и обрывается на середине фразы. Лишняя строка берётся у доски — там она стоит
    // дешевле: карточка канбана и так занимает две строки, и одна отнятая строка видна как «на
    // одну карточку меньше», а не как «текст оборван».
    //
    // Раньше здесь стояли проценты (80/20): их результат зависел от размера окна округлением, и
    // панель то влезала, то нет при изменении окна на строку. Длина в строках считается здесь же
    // и от окна не плывёт.
    let detail_rows = (area.height / 5 + 1).max(3).min(area.height / 2).max(1);
    // Десять строк — минимум, при котором доске остаётся хоть что-то: ниже этого панель текста
    // съела бы половину, и доска превратилась бы в заголовок.
    let [board_area, detail_area] = if area.height >= 10 {
        [
            ratatui::layout::Rect {
                height: area.height - detail_rows,
                ..area
            },
            ratatui::layout::Rect {
                y: area.y + area.height - detail_rows,
                height: detail_rows,
                ..area
            },
        ]
    } else {
        [area, ratatui::layout::Rect::default()]
    };

    if app.board.columns.is_empty() {
        frame.render_widget(
            Paragraph::new("в проекте нет узлов")
                .style(theme.dim_style())
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(theme.border_style())
                        .title(" канбан "),
                ),
            board_area,
        );
        hits.absorb(draw_detail(frame, app, detail_area, status));
        return hits;
    }

    let constraints: Vec<Constraint> = app
        .board
        .columns
        .iter()
        .map(|_| Constraint::Ratio(1, app.board.columns.len() as u32))
        .collect();
    let chunks = Layout::horizontal(constraints).split(board_area);

    for (column_index, column) in app.board.columns.iter().enumerate() {
        // В колонке на узел приходится ДВЕ строки (адрес и название), поэтому влезает вдвое
        // меньше узлов, чем строк по высоте; две строки при этом заняты рамкой.
        let visible = (usize::from(chunks[column_index].height.saturating_sub(2)) / 2).max(1);
        let max = column.rows.len().saturating_sub(visible);
        // Карточка канбана занимает две строки (адрес и название), поэтому запас — одна
        // карточка: четыре означали бы восемь экранных строк, то есть почти весь экран.
        let pane = Pane {
            rows: visible,
            max,
            margin: 1,
        };
        let selected = if column_index == app.state.column {
            app.state.row
        } else {
            // Колонка не под курсором — её окно не притягивается к чужой строке, а только
            // зажимается пределом: иначе переключение колонки дёргало бы соседние.
            app.state
                .column_scroll
                .get(column_index)
                .copied()
                .unwrap_or(0)
                .min(max)
        };
        // Как и у списка: кадр рисует сохранённое окно. Курсор за курсором двигает `follow_cursor`,
        // а полоса — она сама; отрисовка в это не вмешивается.
        let scroll = selected;
        hits.columns.push(pane);
        // Вся колонка — попадание «колонка»: клик ниже последней карточки ставит на неё курсор.
        // Карточки добавляются следом, поэтому клик по ним попадает в карточку, а не в колонку.
        hits.add(chunks[column_index], Hit::Column(column_index));
        for step in 0..visible {
            let row_index = scroll + step;
            if row_index >= column.rows.len() {
                break;
            }
            // Внутри рамки по две строки на карточку: адрес и название.
            let y = chunks[column_index].y + 1 + (step as u16) * 2;
            if y + 2 > chunks[column_index].y + chunks[column_index].height - 1 {
                break;
            }
            hits.add(
                ratatui::layout::Rect::new(
                    chunks[column_index].x + 1,
                    y,
                    chunks[column_index].width.saturating_sub(2),
                    2,
                ),
                Hit::Row {
                    column: column_index,
                    row: row_index,
                },
            );
        }

        let mut lines: Vec<Line<'_>> = Vec::new();
        for (row_index, row) in column.rows.iter().enumerate().skip(scroll).take(visible) {
            let holder = match row.lease_holder.as_deref() {
                Some(holder) => format!(" [{holder}]"),
                None => String::new(),
            };
            let selected = column_index == app.state.column && row_index == app.state.row;
            let mut line = Line::from(format!("{}{holder}", row.dot_id));
            line = if selected {
                line.style(theme.selected_style())
            } else {
                line.style(theme.text_style())
            };
            lines.push(line);
            // Название — второй строкой: в колонке шириной в десять знаков оно не влезает рядом
            // с адресом, а обрезать название до «TUI: инт…» бессмысленно.
            let title_text = if row.deleted {
                format!("  {} (удалён)", row.title)
            } else {
                format!("  {}", row.title)
            };
            let mut title = Line::from(title_text);
            title = if selected {
                title.style(theme.selected_style())
            } else if row.deleted {
                title.style(theme.dim_style())
            } else if row.days_overdue > 0 {
                title.style(Style::default().fg(theme.overdue))
            } else {
                title.style(theme.dim_style())
            };
            lines.push(title);
        }
        frame.render_widget(
            Paragraph::new(lines).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(if column_index == app.state.column {
                        Style::default().fg(theme.status(&column.status))
                    } else {
                        theme.border_style()
                    })
                    .title(Span::styled(
                        format!(" {} ({}) ", column.status, column.count),
                        Style::default()
                            .fg(theme.status(&column.status))
                            .add_modifier(Modifier::BOLD),
                    )),
            ),
            chunks[column_index],
        );
        if let Some((rect, hit)) = scrollbar_hit(
            frame,
            theme,
            chunks[column_index],
            hits.columns[column_index],
            scroll,
            PaneId::Column(column_index),
        ) {
            hits.add(rect, hit);
        }
    }

    hits.absorb(draw_detail(frame, app, detail_area, status));
    hits
}

/// Заголовок карточки: слева стрелка «назад», справа слово.
///
/// Пробелы с обеих сторон у стрелки — не украшение: без них `<- карточка` читается одним
/// словом-ребусом, а с ними видно отдельный элемент, по которому можно попасть мышью.
const CARD_TITLE: &str = " <- карточка ";

/// Сколько кандидатов «что дальше» показывать.
///
/// Десять — потому что `next` отвечает «за что взяться», а не «вот весь бэклог»: человек читает
/// первые строки, остальные только занимают экран.
const NEXT_LIMIT: usize = 10;

/// Сколько записей журнала читать в панель `G`.
///
/// Пятьдесят: журнал нужен, чтобы понять «что тут происходило», а не чтобы его весь пролистать.
/// Дальше — `tasq log` с фильтрами и своим `--limit`.
const LOG_LIMIT: i64 = 50;

/// Порог «под угрозой» для обзора — 0.2 из spec §11, тот же, что у `tasq_dashboard`.
///
/// Не своё число: панель обзора и отчёт обязаны считать одинаково, иначе два экрана назовут
/// разные узлы рисковыми.
const AT_RISK_THRESHOLD: f64 = 0.2;

/// Сколько переходов истории показывать в карточке.
///
/// Пять — потому что это ответ на «почему задача здесь», а не отчёт: полная история живёт в
/// `tasq history`, и она же остаётся единственным местом, где видно всё.
const HISTORY_IN_CARD: usize = 5;

/// Сколько строк многострочного значения показывать в форме правки.
///
/// Шесть: столько влезает в форму вместе с остальными полями на обычном терминале. Остаток
/// называется числом, а полный текст показывает панель правки — та же, что у описания в карточке.
const BLOCK_ROWS: usize = 6;

/// Прямоугольник стрелки в заголовке.
///
/// Считается из той же строки, что и заголовок: рамка ставит текст начиная с `x + 1`, и стрелка
/// занимает там первые знаки. Держать это число отдельно от строки значило бы разойтись с ней при
/// первой правке заголовка — и тогда клик открывал бы «назад» на пустом месте.
///
/// Ширина со запасом: попасть в два знака мышью трудно, а пробел рядом со стрелкой ничего другого
/// не значит, поэтому весь участок « <- » — это она.
fn card_back(area: ratatui::layout::Rect) -> ratatui::layout::Rect {
    let inside = area.width.saturating_sub(2);
    ratatui::layout::Rect::new(
        area.x.saturating_add(1),
        area.y,
        inside.min(CARD_TITLE.chars().count() as u16).min(4),
        1,
    )
}

/// Панель текста выбранной задачи под канбаном.
///
/// Описание берётся из базы (`App::detail`), а не из доски: в `overview::board` его нет вовсе, и
/// панель, собранная из доски, показывала бы только заголовок — то же, что видно в колонке.
fn draw_detail(
    frame: &mut ratatui::Frame<'_>,
    app: &app::App,
    area: ratatui::layout::Rect,
    status: &Status,
) -> Hits {
    let mut hits = Hits::default();
    if area.height == 0 {
        return hits;
    }
    // Клик по панели открывает карточку узла: панель показывает текст, а карточка — всё
    // остальное, и это то действие, которое человек ждёт от нажатия на текст задачи.
    hits.add(area, Hit::Detail);
    let theme = app.theme;
    let mut lines: Vec<Line<'_>> = Vec::new();
    match app.selected() {
        Some(row) => {
            lines.push(
                Line::from(format!(
                    "{}   {}   {}",
                    row.dot_id, row.priority, row.progress
                ))
                .style(theme.header_style()),
            );
            lines.push(Line::from(row.title.clone()).style(theme.text_style()));
            if app.detail.trim().is_empty() {
                lines.push(Line::from("описания нет").style(theme.dim_style()));
            } else {
                // Описание многострочное: каждая строка отдельной `Line`, иначе переносы съест
                // `Paragraph` и абзацы склеятся в один.
                for line in app.detail.lines() {
                    lines.push(Line::from(line.to_string()).style(theme.dim_style()));
                }
            }
        }
        None => lines.push(Line::from("узел не выбран").style(theme.dim_style())),
    }
    // Тот же предел, что у панели узла: в строках после переноса. Описание задачи — это абзацы,
    // и «прокрутить на запись» в нём не значит ничего.
    let width = area.width.saturating_sub(2).max(1);
    let rows = usize::from(area.height.saturating_sub(2)).max(1);
    let height = wrapped_height(&lines, usize::from(width));
    let paragraph = Paragraph::new(lines).block(with_status(
        Block::default()
            .borders(Borders::ALL)
            .border_style(theme.border_style())
            .title(" задача "),
        status,
        area.width,
        theme,
        true,
    ));
    hits.detail = hits::Pane {
        rows,
        max: height.saturating_sub(rows),
        margin: 0,
    };
    frame.render_widget(
        paragraph.scroll((offset_of(app.state.detail_scroll), 0)),
        area,
    );
    if let Some((rect, hit)) = scrollbar_hit(
        frame,
        theme,
        area,
        hits.detail,
        usize::from(offset_of(app.state.detail_scroll)),
        PaneId::Detail,
    ) {
        hits.add(rect, hit);
    }
    hits
}

/// Обратный перевод: плоский номер → колонка и строка в ней.
///
/// Нужен мыши: кадр знает, на какой высоте нарисована строка, а экран хранит курсор парой
/// «колонка, строка». Без этого перевода клик приходилось бы считать второй раз, в другом месте и
/// по-другому — и он попадал бы в соседа из следующей колонки.
fn column_row_of(board: &overview::Board, flat: usize) -> Option<(usize, usize)> {
    let mut offset = 0;
    for (column, value) in board.columns.iter().enumerate() {
        if flat < offset + value.rows.len() {
            return Some((column, flat - offset));
        }
        offset += value.rows.len();
    }
    None
}

/// Номер строки в плоском списке всех строк доски.
///
/// `None`, если колонки или строки с такими номерами нет: тогда ни одна строка не помечена, и
/// это верно — помечать «первую попавшуюся» вместо несуществующей значит показать курсор там,
/// где его нет.
fn selected_index(board: &overview::Board, column: usize, row: usize) -> Option<usize> {
    let body = board.columns.get(column)?;
    if row >= body.rows.len() {
        return None;
    }
    let before: usize = board
        .columns
        .iter()
        .take(column)
        .map(|c| c.rows.len())
        .sum();
    Some(before + row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    /// Путь усекается посередине: конец — имя дерева, единственное, что различает два worktree
    /// одного проекта, и терять его нельзя.
    #[test]
    fn a_long_path_is_cut_in_the_middle() {
        let path = "/home/avostrikov/DevOps/worktrees/itt-2026-1234";
        let cut = short_path(path, 20);
        assert_eq!(cut.chars().count(), 20, "ширина не та: {cut}");
        assert!(cut.starts_with("/home/avo"), "потеряно начало: {cut}");
        assert!(cut.ends_with("-1234"), "потеряно имя дерева: {cut}");
        assert!(cut.contains('…'), "усечение не показано: {cut}");
        // Короткий путь не трогается вовсе: усечение ради усечения портит читаемость.
        assert_eq!(short_path("/srv/wt", 20), "/srv/wt");
    }

    /// Дата печатается без `T` и миллисекунд, а возраст — словами.
    #[test]
    fn a_stamp_and_its_age_read_like_a_person_wrote_them() {
        assert_eq!(stamp("2026-12-05T20:33:48.249Z"), "2026-12-05 20:33");
        let now = time::OffsetDateTime::parse(
            "2026-12-05T22:33:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .expect("время");
        assert_eq!(age("2026-12-05T20:33:00Z", now), "2 ч назад");
        assert_eq!(age("2026-12-03T20:33:00Z", now), "2 дн назад");
        assert_eq!(age("2026-12-05T22:32:40Z", now), "сейчас");
        // Мусор не печатается словами «0 с назад»: пустая строка честнее выдуманного возраста.
        assert_eq!(age("не время", now), "");
    }

    /// Каждый экран-панель рисуется и называет себя заголовком.
    ///
    /// Проверяется кадром, а не полями: панель без отрисовки — это клавиша, которая открывает
    /// пустоту. Один тест на пять экранов, потому что проверка одна и та же («кадр содержит
    /// заголовок») и второй такой же тест ничего не добавил бы.
    #[test]
    fn every_panel_draws_its_own_title() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "первая задача".to_string(),
                    priority: "high".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 0,
            open: 1,
            done: 0,
            incomplete: 0,
        };
        for (mode, title) in [
            (model::Mode::Holdings, "держатели"),
            (model::Mode::Next, "что дальше"),
            (model::Mode::Log, "журнал"),
            (model::Mode::Overview, "обзор"),
            (model::Mode::Templates, "шаблоны"),
        ] {
            let mut app = app::App::new(board.clone());
            app.state.mode = mode;
            let frame = render_once_sized(&app, 100, false);
            assert!(
                frame.contains(title),
                "панель {mode:?} не назвала себя в кадре:\n{frame}"
            );
        }
    }

    /// Пустые панели говорят «пусто» словами, а не показывают пустоту.
    ///
    /// Разница практическая: пустой кадр без подписи читается как «нажатие не сработало», и
    /// человек жмёт второй раз.
    #[test]
    fn an_empty_panel_says_why_it_is_empty() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: Vec::new(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        };
        for (mode, phrase) in [
            (model::Mode::Holdings, "живых аренд нет"),
            (model::Mode::Next, "брать нечего"),
            (model::Mode::Log, "журнал пуст"),
            (model::Mode::Templates, "шаблонов нет"),
        ] {
            let mut app = app::App::new(board.clone());
            app.state.mode = mode;
            let frame = render_once_sized(&app, 100, false);
            assert!(
                frame.contains(phrase),
                "пустая панель {mode:?} не объяснила пустоту:\n{frame}"
            );
        }
    }

    /// Панель держателей показывает остаток аренды словами, а истёкшую — словом «истекла».
    ///
    /// Остаток считается от часов, поэтому фиксируется не число, а то, что строка вообще есть и
    /// что просроченная аренда не печатается отрицательным числом: «-3 мин» читается как ошибка.
    #[test]
    fn the_holders_panel_speaks_about_the_time_left() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: Vec::new(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        };
        let mut app = app::App::new(board);
        let future = crate::db::iso_at(time::OffsetDateTime::now_utc() + time::Duration::hours(2));
        let past = crate::db::iso_at(time::OffsetDateTime::now_utc() - time::Duration::hours(1));
        app.holdings = vec![
            crate::lease::Holding {
                dot_id: "DEMO-1".to_string(),
                holder: "agent-a".to_string(),
                attempt_no: 1,
                started_at: past.clone(),
                expires_at: future,
                ttl_seconds: 7200,
                reservations: vec!["path:src/api".to_string()],
            },
            crate::lease::Holding {
                dot_id: "DEMO-2".to_string(),
                holder: "agent-b".to_string(),
                attempt_no: 2,
                started_at: past.clone(),
                expires_at: past,
                ttl_seconds: 3600,
                reservations: Vec::new(),
            },
        ];
        app.state.mode = model::Mode::Holdings;
        let frame = render_once_sized(&app, 120, false);
        assert!(frame.contains("осталось"), "остаток не назван:\n{frame}");
        assert!(
            frame.contains("истекла"),
            "истёкшая аренда не названа:\n{frame}"
        );
        assert!(
            !frame.contains("осталось -"),
            "истёкшая аренда напечатана отрицательным числом:\n{frame}"
        );
        assert!(
            frame.contains("path:src/api"),
            "ресурсы не показаны:\n{frame}"
        );
    }

    /// Кадр действительно содержит доску: ключ проекта, шапку и строку узла.
    ///
    /// Проверяется по буферу, а не по пикселям: раскладку смотреть глазами, а утверждать надо
    /// то, что легко потерять молча, — что таблица вообще нарисована и что в неё попали
    /// данные, а не пустой набор.
    #[test]
    fn the_frame_carries_the_board() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "первая задача".to_string(),
                    priority: "high".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: Some("hermes".to_string()),
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 1,
            open: 1,
            done: 0,
            incomplete: 0,
        };

        let mut terminal = Terminal::new(TestBackend::new(80, 12)).expect("terminal");
        let app = app::App::new(board.clone());
        terminal
            .draw(|frame| {
                draw(frame, &app);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let text: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(text.contains("DEMO-1"), "строки узла нет в кадре: {text}");
        assert!(text.contains("hermes"), "держатель не показан: {text}");
        assert!(text.contains("открыто 1"), "счётчики не показаны: {text}");
        assert!(text.contains("доска"), "заголовок таблицы потерян: {text}");
    }

    /// Редактор: слева набранный текст с кареткой, справа — та же разметка уже собранной.
    ///
    /// Проверяется кадром, а не буфером: смысл экрана в том, что оба вида стоят рядом, и
    /// «предпросмотр есть» без второй панели было бы правдой лишь наполовину.
    #[test]
    fn the_editor_shows_the_text_and_its_rendered_form_side_by_side() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: Vec::new(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        };
        let mut app = app::App::new(board);
        app.state.fields = vec![model::Field {
            label: "описание".to_string(),
            value: "# план\n\nстрока **жирным**".to_string(),
        }];
        app.state.field = 0;
        app.open_editor();
        assert_eq!(app.state.mode, model::Mode::Editor);

        // Широкий экран: две панели рядом (160 минус панель проектов — это 138 знаков).
        let frame = render_once_sized(&app, 160, false);
        assert!(
            frame.contains("описание"),
            "заголовок поля потерян:\n{frame}"
        );
        assert!(frame.contains("разметка"), "второй панели нет:\n{frame}");
        assert!(frame.contains("# план"), "текст не показан:\n{frame}");
        assert!(
            frame.contains("Ctrl+S"),
            "подсказка о сохранении потеряна:\n{frame}"
        );
        // Справа разметка СОБРАНА: звёздочки выделения ушли, текст остался. Копия исходника
        // тоже содержала бы «строка», поэтому проверяется именно отсутствие палок.
        assert!(
            frame.contains("строка жирным"),
            "предпросмотр не собрал выделение:\n{frame}"
        );
        assert!(
            frame.contains("строка **жирным**"),
            "исходник пропал из левой панели:\n{frame}"
        );

        // Узкий экран: панель одна. По умолчанию — разметка, `Ctrl+P` отдаёт её тексту.
        let narrow = render_once_sized(&app, 90, false);
        assert!(
            narrow.contains("Ctrl+P"),
            "на узком экране нет подсказки о переключении:\n{narrow}"
        );
        assert!(
            !narrow.contains("# план"),
            "на узком экране стоят обе панели сразу:\n{narrow}"
        );
        let mut text_only = app::App::new(overview::Board {
            project: "DEMO".to_string(),
            columns: Vec::new(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        });
        text_only.state.fields = vec![model::Field {
            label: "описание".to_string(),
            value: "# план\n\nстрока".to_string(),
        }];
        text_only.open_editor();
        text_only.editor_preview = false;
        let narrow = render_once_sized(&text_only, 90, false);
        assert!(
            narrow.contains("# план"),
            "Ctrl+P не вернул текст:\n{narrow}"
        );
        assert!(
            narrow.contains("1 "),
            "номера строк не нарисованы:\n{narrow}"
        );
    }

    /// Комментарии разделяются подчёркиванием последней строки, и только её.
    ///
    /// Проверяется буфером, потому что «видно границу» — утверждение о ячейках, а не о строках
    /// данных: подчёркивание, поставленное на весь блок, выглядело бы как подчёркнутый абзац и
    /// утверждение «граница видна» проходило бы, хотя границы нет.
    #[test]
    fn comments_underline_only_their_last_line() {
        // Карточка требует выбранного узла: без строки она рисует «узел не выбран».
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "узел".to_string(),
                    priority: "medium".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 0,
            open: 1,
            done: 0,
            incomplete: 0,
        };
        let mut app = app::App::new(board);
        app.state.mode = model::Mode::Node;
        // Два комментария ОДНОГО автора: именно этот случай сейчас невидим — без границы два
        // сообщения подряд читаются как одно.
        app.comments = vec![
            app::Comment {
                id: 1,
                number: None,
                edited_at: None,
                deleted: false,
                author: "hermes".to_string(),
                text: "первый комментарий, длинный настолько, что переносится".to_string(),
                created_at: "2026-12-05T10:00:00.000Z".to_string(),
            },
            app::Comment {
                id: 1,
                number: None,
                edited_at: None,
                deleted: false,
                author: "hermes".to_string(),
                text: "второй".to_string(),
                created_at: "2026-12-05T10:00:00.000Z".to_string(),
            },
        ];

        let area = ratatui::layout::Rect::new(0, 0, 40, 20);
        let mut terminal = Terminal::new(TestBackend::new(40, 20)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_card(frame, &app, area, &Status::of(&app));
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();

        // Подчёркнутые строки — по одной на комментарий.
        let underlined_rows: Vec<usize> = (0..20)
            .filter(|y| {
                (0..40).any(|x| {
                    buffer
                        .cell((x, *y as u16))
                        .is_some_and(|cell| cell.modifier.contains(Modifier::UNDERLINED))
                })
            })
            .collect();
        assert_eq!(
            underlined_rows.len(),
            2,
            "подчёркнутых строк {underlined_rows:?}, ожидалось две (по одной на комментарий)"
        );

        // Подчёркивание идёт до правого края панели, а не обрывается под словом.
        let last = *underlined_rows.last().expect("строка");
        for x in 1..39 {
            let cell = buffer.cell((x, last as u16)).expect("ячейка");
            assert!(
                cell.modifier.contains(Modifier::UNDERLINED),
                "подчёркивание оборвалось на колонке {x}: строка не доходит до края"
            );
        }

        // Текст обоих комментариев на месте и не слипся.
        let text: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("первый комментарий"), "{text}");
        assert!(text.contains("второй"), "{text}");
        assert_eq!(
            text.matches("hermes:").count(),
            2,
            "автор напечатан не дважды — комментарии слились: {text}"
        );
    }

    /// Перенос комментария начинается с нуля: отступ только у первой строки.
    ///
    /// Выравнивание продолжений под текстом выглядело как второй отступ — в панели шириной
    /// сорок колонок это десять столбцов пустоты на каждой перенесённой строке.
    /// Карточка показывает номер и признак правки: по номеру открывается редактор, а пометка
    /// отделяет исправленную реплику от исходной.
    #[test]
    fn a_comment_carries_its_number_and_the_edit_mark() {
        let edited = app::Comment {
            id: 7,
            number: Some(2),
            edited_at: Some("2026-12-06T10:00:00.000Z".to_string()),
            deleted: false,
            author: "hermes".to_string(),
            text: "исправлено".to_string(),
            created_at: "2026-12-05T10:00:00.000Z".to_string(),
        };
        let (lines, _) = comment_lines(
            &edited,
            40,
            Style::default(),
            Style::default(),
            &|_| Color::Reset,
            &|_| 0,
            0,
        );
        let first: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(first.starts_with("2 hermes (изменён): "), "{first:?}");

        let clean = app::Comment {
            id: 8,
            number: Some(1),
            edited_at: None,
            deleted: false,
            author: "hermes".to_string(),
            text: "как было".to_string(),
            created_at: "2026-12-05T10:00:00.000Z".to_string(),
        };
        let (lines, _) = comment_lines(
            &clean,
            40,
            Style::default(),
            Style::default(),
            &|_| Color::Reset,
            &|_| 0,
            0,
        );
        let first: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            first.starts_with("1 hermes: "),
            "пометка у неправленого: {first:?}"
        );
    }

    #[test]
    fn a_wrapped_comment_starts_continuations_at_the_edge() {
        let comment = app::Comment {
            id: 1,
            number: None,
            edited_at: None,
            deleted: false,
            author: "hermes".to_string(),
            text: "одно два три четыре пять шесть семь восемь девять десять".to_string(),
            created_at: "2026-12-05T10:00:00.000Z".to_string(),
        };
        let (lines, _) = comment_lines(
            &comment,
            30,
            Style::default(),
            Style::default(),
            &|_| Color::Reset,
            &|_| 0,
            0,
        );
        assert!(
            lines.len() > 1,
            "комментарий не перенёсся: {} строк",
            lines.len()
        );
        let first: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            first.starts_with("  hermes: "),
            "первая строка без автора: {first:?}"
        );
        let second: String = lines[1].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            !second.starts_with(' '),
            "продолжение снова с отступом: {second:?}"
        );
    }

    /// Пустой комментарий всё равно даёт строку: иначе он исчез бы молча.
    #[test]
    fn an_empty_comment_still_takes_one_underlined_line() {
        let comment = app::Comment {
            id: 1,
            number: None,
            edited_at: None,
            deleted: false,
            author: "hermes".to_string(),
            text: String::new(),
            created_at: "2026-12-05T10:00:00.000Z".to_string(),
        };
        let (lines, _) = comment_lines(
            &comment,
            30,
            Style::default(),
            Style::default(),
            &|_| Color::Reset,
            &|_| 0,
            0,
        );
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].style.add_modifier.contains(Modifier::UNDERLINED),
            "единственная строка пустого комментария не подчёркнута"
        );
    }

    /// Карточка с одним узлом и одним комментарием: общая заготовка сторожей разметки.
    fn card_with_comment(text: &str) -> app::App {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "узел".to_string(),
                    priority: "medium".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 0,
            open: 1,
            done: 0,
            incomplete: 0,
        };
        let mut app = app::App::new(board);
        app.state.mode = model::Mode::Node;
        app.comments = vec![app::Comment {
            id: 1,
            number: None,
            edited_at: None,
            deleted: false,
            author: "hermes".to_string(),
            text: text.to_string(),
            created_at: "2026-12-05T10:00:00.000Z".to_string(),
        }];
        app
    }

    /// Текст карточки, как он лёг в буфер: разметка проверяется на экране, а не в данных.
    fn card_text(app: &app::App, width: u16, height: u16) -> String {
        let area = ratatui::layout::Rect::new(0, 0, width, height);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_card(frame, app, area, &Status::of(app));
            })
            .expect("draw");
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    /// Таблица в комментарии видна сеткой: перекрёсток в черте, столбцы на месте, палок нет.
    #[test]
    fn a_comment_table_is_drawn_as_a_grid_in_the_card() {
        let app = card_with_comment(
            "| статус | смысл |\n|---|---|\n| done | готово |\n| todo | в работе |",
        );
        let text = card_text(&app, 60, 30);
        assert!(
            text.contains("статус") && text.contains("смысл") && text.contains("готово"),
            "ячейки потеряны: {text}"
        );
        assert!(
            !text.contains("|---"),
            "разделительная строка попала в текст: {text}"
        );
        assert!(
            !text.contains("| статус"),
            "таблица осталась палками: {text}"
        );
        // Символьную черту внутри таблицы проверяет сторож разметки: в кадре есть рамка
        // карточки, и она тоже из `─`, так что здесь такая проверка ловила бы её.
        // Шапка подчёркнута, тело таблицы идёт сразу за ней: линия между строками — атрибут, а не
        // отдельная строка символов. Проверяется буфером: о начертании текст ничего не говорит.
        let area = ratatui::layout::Rect::new(0, 0, 60, 30);
        let mut terminal = Terminal::new(TestBackend::new(60, 30)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_card(frame, &app, area, &Status::of(&app));
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let mut header_row = None;
        for y in 0..30u16 {
            let line: String = (0..60u16).map(|x| buffer[(x, y)].symbol()).collect();
            if line.contains("статус") && line.contains("смысл") {
                header_row = Some(y);
            }
        }
        let row = header_row.expect("шапки таблицы нет");
        let underlined = (1..59u16)
            .filter(|x| buffer[(*x, row)].modifier.contains(Modifier::UNDERLINED))
            .count();
        assert!(
            underlined > 10,
            "шапка таблицы не подчёркнута: {underlined} ячеек"
        );
        let next: String = (0..60u16).map(|x| buffer[(x, row + 1)].symbol()).collect();
        assert!(
            next.contains("done"),
            "строка тела не сразу под шапкой: {next:?}"
        );
    }

    /// Жирный и заголовок теряют звёздочки и решётки прямо на экране.
    #[test]
    fn comment_marks_do_not_reach_the_screen() {
        let app = card_with_comment("## итог\nтут **важно** слово");
        let text = card_text(&app, 60, 30);
        assert!(text.contains("итог"), "заголовок потерян: {text}");
        assert!(text.contains("важно"), "жирное слово потеряно: {text}");
        assert!(!text.contains('*'), "звёздочки остались на экране: {text}");
        assert!(!text.contains("## "), "решётки остались на экране: {text}");
    }

    /// Жирный подсвечен цветом ОСНОВНОГО текста, а не шапки: комментарий набран приглушённым
    /// оттенком того же тона, и важное отличается от него яркостью, а не чужим цветом.
    ///
    /// В gruvbox и nord «шапка» — голубая, и подсветка выглядела взятой из другой палитры.
    #[test]
    fn the_bold_highlight_uses_the_main_text_colour() {
        let theme = crate::tui::theme::Theme::GRUVBOX;
        assert_eq!(
            comment_highlight(theme).fg,
            Some(theme.text),
            "подсветка не цветом основного текста"
        );
        assert_ne!(
            comment_highlight(theme).fg,
            Some(theme.header),
            "подсветка цветом шапки — тем самым голубым"
        );

        // И на экране: само слово набрано этим цветом и жирным. Разделы карточки тоже жирные и
        // своего цвета, поэтому проверяется именно слово из комментария.
        let mut app = card_with_comment("тут **важно** слово");
        app.theme = theme;
        let area = ratatui::layout::Rect::new(0, 0, 60, 26);
        let mut terminal = Terminal::new(TestBackend::new(60, 26)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_card(frame, &app, area, &Status::of(&app));
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let mut hit = None;
        for y in 0..26u16 {
            let line: String = (0..60u16).map(|x| buffer[(x, y)].symbol()).collect();
            if let Some(at) = line.find("важно") {
                hit = Some((u16::try_from(at).unwrap_or(0), y));
            }
        }
        let (x, y) = hit.expect("слова «важно» нет в кадре");
        let cell = &buffer[(x, y)];
        assert_eq!(cell.fg, theme.text, "слово не цветом основного текста");
        assert!(cell.modifier.contains(Modifier::BOLD), "слово не жирное");
    }

    /// Фон карточки — фон ТЕМЫ, а полосы таблицы — от него же.
    ///
    /// Проверяется буфером: зебра считается от `theme.background` (полосы на 5 % темнее и светлее
    /// основы), и пока тело панели не закрашено, полосы висят цветными прямоугольниками на фоне
    /// терминала — цифры из темы, а вокруг чужой цвет. Это и было «цвета таблиц не соответствуют
    /// теме».
    #[test]
    fn the_card_background_comes_from_the_theme() {
        let app = card_with_comment(
            "| статус | смысл |\n|---|---|\n| done | готово |\n| todo | в работе |",
        );
        let area = ratatui::layout::Rect::new(0, 0, 50, 26);
        let mut terminal = Terminal::new(TestBackend::new(50, 26)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_card(frame, &app, area, &Status::of(&app));
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let theme = app.theme;

        // Внутри панели нет ячейки с фоном терминала: основа закрашена темой.
        for y in 1..25u16 {
            for x in 1..49u16 {
                let cell = &buffer[(x, y)];
                assert_ne!(
                    cell.bg,
                    Color::Reset,
                    "ячейка ({x},{y}) без фона темы: {:?}",
                    cell.symbol()
                );
            }
        }

        // И среди фонов есть И основа темы, И обе полосы зебры — иначе чередования нет.
        let mut backgrounds: Vec<Color> = (1..25u16)
            .flat_map(|y| (1..49u16).map(move |x| (x, y)))
            .map(|(x, y)| buffer[(x, y)].bg)
            .collect();
        backgrounds.sort_by_key(|color| match color {
            Color::Rgb(r, g, b) => u32::from(*r) << 16 | u32::from(*g) << 8 | u32::from(*b),
            _ => 0,
        });
        backgrounds.dedup();
        assert!(
            backgrounds.contains(&theme.background),
            "основа темы не закрашена: {backgrounds:?}"
        );
        assert!(
            backgrounds.contains(&theme.zebra(0)) && backgrounds.contains(&theme.zebra(1)),
            "полос зебры нет: {backgrounds:?}"
        );
    }

    /// Отличие любого участка экрана от основы темы — не сильнее, чем у соседних строк таблицы.
    ///
    /// Панель «проекты» показывала фон ТЕРМИНАЛА (у каждого свой и с темой не согласован), а курсор
    /// активного проекта заливался обратным цветом — отступ почти на всю яркость. И то и другое
    /// читается как кусок чужой темы. Здесь проверяется всё поле: основа, зебра ±5 %, и ничего
    /// больше — кроме текста, которому цвет фона не задаётся вовсе.
    #[test]
    fn no_panel_differs_from_the_theme_more_than_the_zebra_does() {
        // Панель проектов — с настоящими строками: без них проверять нечего. Курсор красится
        // только при фокусе на панели, поэтому фокус тоже переводим туда.
        let base = card_with_comment("тут **важно** слово");
        let projects: Vec<crate::project::Summary> = ["DEMO", "OTHER"]
            .iter()
            .enumerate()
            .map(|(index, key)| crate::project::Summary {
                id: index as i64 + 1,
                key: (*key).to_string(),
                name: (*key).to_string(),
                status: "active".to_string(),
                nodes: 3,
                created_at: String::new(),
            })
            .collect();
        let mut app = app::App::with_projects(
            base.board,
            "test",
            projects,
            0,
            crate::project::Project {
                id: 1,
                key: "DEMO".to_string(),
                name: "DEMO".to_string(),
                status: "active".to_string(),
                reopen: crate::status::Reopen::default(),
            },
        );
        app.theme = crate::tui::theme::Theme::GRUVBOX;
        app.state.mode = model::Mode::Board;
        app.state.focus = model::Focus::Projects;
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
        terminal
            .draw(|frame| {
                let _ = crate::tui::draw(frame, &app);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let theme = app.theme;

        let step = |a: Color, b: Color| -> u8 {
            match (a, b) {
                (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => [r1, g1, b1]
                    .iter()
                    .zip([r2, g2, b2])
                    .map(|(x, y)| x.abs_diff(y))
                    .max()
                    .unwrap_or(0),
                _ => 0,
            }
        };
        // Отступ зебры — эталон: ровно столько позволено любому участку.
        let allowed =
            step(theme.background, theme.zebra(0)).max(step(theme.background, theme.zebra(1)));

        // Только панель проектов: о ней и было замечание. Курсор строки на самой доске пока
        // заливается обратным цветом — это отдельный разговор, и молча его менять нельзя.
        for y in 0..24u16 {
            for x in 0..PANEL_WIDTH {
                let cell = &buffer[(x, y)];
                if cell.bg == Color::Reset {
                    continue;
                }
                assert!(
                    step(cell.bg, theme.background) <= allowed,
                    "панель проектов, ячейка ({x},{y}) отличается от основы сильнее зебры: {:?} на фоне {:?}",
                    cell.symbol(),
                    cell.bg
                );
            }
        }

        // И основа закрашена на всей панели проектов, а не только на доске.
        assert_eq!(
            buffer[(3, 3)].bg,
            theme.background,
            "панель проектов на чужом фоне"
        );
    }

    /// Подсказка живёт В НИЖНЕЙ РАМКЕ, а не в последней строке содержимого.
    ///
    /// В содержимом она уезжала при прокрутке и исчезала за длинным текстом, хотя нужна всегда.
    /// Проверяется буфером: подпись рамки — это ячейки на линии рамки, а не строка текста.
    #[test]
    fn the_hint_sits_on_the_bottom_border_not_in_the_content() {
        let app = card_with_comment("короткий комментарий");
        let area = ratatui::layout::Rect::new(0, 0, 60, 24);
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_card(frame, &app, area, &Status::of(&app));
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();

        // Нижняя линия рамки — последняя строка панели.
        let border: String = (0..60u16).map(|x| buffer[(x, 23)].symbol()).collect();
        assert!(
            border.contains("m — комментарий"),
            "подсказки нет в нижней рамке: {border:?}"
        );

        // И её нет в содержимом: иначе она стояла бы дважды.
        let content: String = (1..23u16)
            .map(|y| {
                (0..60u16)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        assert!(
            !content.contains("m — комментарий"),
            "подсказка осталась строкой содержимого: {content:?}"
        );
    }

    /// Узкая карточка: подпись обрезается, а не вылезает за рамку.
    #[test]
    fn a_narrow_card_truncates_the_hint() {
        let app = card_with_comment("x");
        let area = ratatui::layout::Rect::new(0, 0, 30, 20);
        let mut terminal = Terminal::new(TestBackend::new(30, 20)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_card(frame, &app, area, &Status::of(&app));
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let border: String = (0..30u16).map(|x| buffer[(x, 19)].symbol()).collect();
        assert!(
            border.chars().count() == 30,
            "подпись сломала рамку: {border:?}"
        );
        assert!(
            border.contains('…'),
            "обрезанная подпись без многоточия: {border:?}"
        );
        assert!(
            border.starts_with('└') && border.ends_with('┘'),
            "рамка не замкнута: {border:?}"
        );
    }

    /// Комментарий, начинающийся с таблицы: автор идёт своей строкой, сетка — со своей.
    ///
    /// Иначе первая строка таблицы начинается с чужого имени и сдвинута на его длину — шапка
    /// перестаёт стоять над своими столбцами.
    #[test]
    fn a_comment_starting_with_a_table_puts_the_author_on_its_own_line() {
        let app = card_with_comment("| a | b |\n|---|---|\n| 1 | 2 |");
        let text = card_text(&app, 60, 30);
        assert!(
            text.contains("  hermes:"),
            "автор не отделён от таблицы: {text}"
        );
        assert!(
            !text.contains("hermes: a"),
            "шапка таблицы стоит в строке автора: {text}"
        );
    }

    /// Пустая доска рисуется без строк и без паники: `TestBackend` 1×1 — самый узкий случай.
    #[test]
    fn an_empty_board_draws_in_a_one_cell_terminal() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: Vec::new(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        };
        let mut terminal = Terminal::new(TestBackend::new(1, 1)).expect("terminal");
        let app = app::App::new(board.clone());
        terminal
            .draw(|frame| {
                draw(frame, &app);
            })
            .expect("кадр 1x1 должен рисоваться, а не падать на усечении");
    }

    /// Кадр из настоящей базы: чтение → доска → текст. Проверяется сквозной путь, а не
    /// собранная руками структура, — иначе тест не поймал бы расхождение между `overview::board`
    /// и тем, что экран показывает.
    #[test]
    fn the_once_frame_comes_from_the_database() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-tui-{nanos}"));
        let outcome = crate::db::init(&dir, "SMOKE", "smoke").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        crate::node::create(
            &mut conn,
            &project,
            crate::node::NewNode {
                parent: None,
                title: "виден на доске",
                kind: None,
                description: None,
                priority: Some("high"),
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

        let board = overview::board(&conn, &project).expect("board");
        let frame = render_once(&app::App::new(board.clone()));

        assert!(
            frame.contains("SMOKE"),
            "ключ проекта не попал в кадр:\n{frame}"
        );
        assert!(frame.contains("SMOKE-1"), "узел не попал в кадр:\n{frame}");
        assert!(
            frame.contains("виден на доске"),
            "название не попало в кадр:\n{frame}"
        );
        assert!(
            !frame.lines().any(|line| line.ends_with(' ')),
            "в кадре остались хвостовые пробелы — сравнение и diff будут шуметь"
        );
    }

    /// Высота кадра вмещает все строки доски: ряд, не влезший в буфер, — это молча потерянный
    /// узел, а не «слишком длинный экран».
    #[test]
    fn the_frame_height_fits_every_row() {
        let mut board = overview::Board {
            project: "DEMO".to_string(),
            columns: Vec::new(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        };
        board.columns.push(overview::BoardColumn {
            status: "todo".to_string(),
            count: 5,
            rows: (1..=5)
                .map(|n| overview::BoardRow {
                    dot_id: format!("DEMO-{n}"),
                    title: format!("задача {n}"),
                    priority: "medium".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                })
                .collect(),
        });
        let frame = render_once(&app::App::new(board.clone()));
        for n in 1..=5 {
            assert!(
                frame.contains(&format!("DEMO-{n}")),
                "строка DEMO-{n} не влезла в кадр:\n{frame}"
            );
        }
    }

    /// `run(.., once = true)` — путь, которым пользуется CI и документация: доска читается из
    /// базы, кадр печатается, функция возвращается без терминала. Без этого теста сам вход в
    /// режим не исполнялся ни разу: `--once` проверялся на живом бинаре, а код — нет.
    #[test]
    fn run_once_reads_the_board_and_returns() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-tui-run-{nanos}"));
        let outcome = crate::db::init(&dir, "RUN", "run").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        run(&mut conn, None, None, true, false, false)
            .expect("один кадр в обычный вывод без --project");
    }

    /// Курсор ВИДЕН: строка под ним помечена реверсом, и помечена ровно одна.
    ///
    /// Проверяется по буферу кадра, а не по коду: подсветка — это то, что человек видит, и
    /// ошибка здесь не ломает ни один тест модели. Именно так и было, пока счётчик строк считался
    /// в замыкании `map(move ...)`: он копировался в каждое замыкание, и подсветка пропадала
    /// целиком при зелёных тестах.
    #[test]
    fn exactly_one_row_is_highlighted_and_it_follows_the_cursor() {
        let mut board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![
                overview::BoardColumn {
                    status: "todo".to_string(),
                    count: 3,
                    rows: (1..=3)
                        .map(|n| overview::BoardRow {
                            dot_id: format!("DEMO-{n}"),
                            title: format!("задача {n}"),
                            priority: "medium".to_string(),
                            due_date: None,
                            days_overdue: 0,
                            lease_holder: None,
                            progress: "0%".to_string(),
                            deleted: false,
                        })
                        .collect(),
                },
                overview::BoardColumn {
                    status: "done".to_string(),
                    count: 2,
                    rows: (4..=5)
                        .map(|n| overview::BoardRow {
                            dot_id: format!("DEMO-{n}"),
                            title: format!("задача {n}"),
                            priority: "medium".to_string(),
                            due_date: None,
                            days_overdue: 0,
                            lease_holder: None,
                            progress: "100%".to_string(),
                            deleted: false,
                        })
                        .collect(),
                },
            ],
            overdue: 0,
            leased: 0,
            open: 3,
            done: 2,
            incomplete: 0,
        };

        let highlighted = |board: &overview::Board, column: usize, row: usize| -> Option<String> {
            let mut app = app::App::new(board.clone());
            app.state.column = column;
            app.state.row = row;
            let height = frame_height(board);
            let mut terminal =
                Terminal::new(TestBackend::new(ONCE_WIDTH, height)).expect("terminal");
            terminal
                .draw(|frame| {
                    draw(frame, &app);
                })
                .expect("draw");
            let buffer = terminal.backend().buffer().clone();
            let mut found: Vec<String> = Vec::new();
            // Выделение задаёт ТЕМА (цвет текста и фона), а не модификатор: иначе на терминале
            // без поддержки реверса курсор был бы невидим, а на цветной теме — неотличим от
            // обычной строки. Поэтому ищем строки с фоном выделения.
            let selected_bg = app.theme.selected_bg;
            for y in 0..buffer.area().height {
                let mut line = String::new();
                let mut marked = false;
                for x in 0..ONCE_WIDTH {
                    let cell = &buffer[(x, y)];
                    line.push_str(cell.symbol());
                    if cell.style().bg == Some(selected_bg) {
                        marked = true;
                        // И текст под курсором — цветом выделения. Проставленный на `Cell`
                        // цвет статуса перекрывает строку (`Cell::style` сильнее `Row::style`),
                        // и раньше в gruvbox адрес узла совпадал с фоном выделения: строка
                        // находилась, но прочитать её было нельзя.
                        if cell.symbol().trim().is_empty() {
                            continue;
                        }
                        assert_eq!(
                            cell.style().fg,
                            Some(app.theme.selected_fg),
                            "символ {:?} на строке курсора окрашен в {:?}, а не в цвет выделения",
                            cell.symbol(),
                            cell.style().fg
                        );
                    }
                }
                if marked {
                    found.push(line);
                }
            }
            assert!(found.len() <= 1, "помечено больше одной строки: {found:?}");
            found.pop()
        };

        // Первая строка первой колонки.
        let first = highlighted(&board, 0, 0).expect("курсор не помечен вовсе");
        assert!(first.contains("DEMO-1"), "помечена не та строка: {first}");

        // Третья строка первой колонки.
        let third = highlighted(&board, 0, 2).expect("курсор не помечен");
        assert!(third.contains("DEMO-3"), "помечена не та строка: {third}");

        // Первая строка ВТОРОЙ колонки: счёт идёт по плоскому списку, и здесь легко ошибиться
        // на всю длину предыдущей колонки.
        let other = highlighted(&board, 1, 0).expect("курсор не помечен");
        assert!(other.contains("DEMO-4"), "помечена не та строка: {other}");

        // Пустой доска: помечать нечего, и это не паника.
        board.columns[1].rows.clear();
        board.columns[1].count = 0;
        assert!(
            highlighted(&board, 1, 0).is_none(),
            "в пустой колонке что-то помечено"
        );
    }

    /// Канбан красит карточку под курсором той же парой «текст + фон», что и список:
    /// читаемость не должна зависеть от вида доски.
    #[test]
    fn the_kanban_card_under_the_cursor_is_readable() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![
                overview::BoardColumn {
                    status: "todo".to_string(),
                    count: 2,
                    rows: (1..=2)
                        .map(|n| overview::BoardRow {
                            dot_id: format!("DEMO-{n}"),
                            title: format!("задача {n}"),
                            priority: "medium".to_string(),
                            due_date: None,
                            days_overdue: 0,
                            lease_holder: None,
                            progress: "0%".to_string(),
                            deleted: false,
                        })
                        .collect(),
                },
                overview::BoardColumn {
                    status: "done".to_string(),
                    count: 1,
                    rows: vec![overview::BoardRow {
                        dot_id: "DEMO-3".to_string(),
                        title: "задача 3".to_string(),
                        priority: "medium".to_string(),
                        due_date: None,
                        days_overdue: 0,
                        lease_holder: None,
                        progress: "100%".to_string(),
                        deleted: false,
                    }],
                },
            ],
            overdue: 0,
            leased: 0,
            open: 2,
            done: 1,
            incomplete: 0,
        };
        let mut app = app::App::new(board);
        app.state.view = model::View::Kanban;
        app.state.column = 0;
        app.state.row = 1;
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).expect("terminal");
        terminal
            .draw(|frame| {
                draw(frame, &app);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let mut text = String::new();
        for y in 0..buffer.area().height {
            for x in 0..buffer.area().width {
                let cell = &buffer[(x, y)];
                if cell.style().bg != Some(app.theme.selected_bg) {
                    continue;
                }
                text.push_str(cell.symbol());
                if cell.symbol().trim().is_empty() {
                    continue;
                }
                assert_eq!(
                    cell.style().fg,
                    Some(app.theme.selected_fg),
                    "канбан: {:?} на карточке курсора окрашен в {:?}",
                    cell.symbol(),
                    cell.style().fg
                );
            }
        }
        assert!(
            text.contains("DEMO-2"),
            "в канбане помечена не та карточка: {text:?}"
        );
        assert!(
            text.contains("задача 2"),
            "название карточки не выделено: {text:?}"
        );
        assert!(
            !text.contains("DEMO-1"),
            "выделены две карточки сразу: {text:?}"
        );
    }

    /// Кадр без `--project`: панель со ВСЕМИ проектами и переключатель в шапке.
    ///
    /// Проверяется по буферу: ключи обоих проектов, метка активного и слово «проект» в шапке —
    /// то, без чего человек не поймёт, что можно переключиться.
    #[test]
    fn the_frame_shows_the_panel_and_the_switcher() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-panel-{nanos}"));
        let outcome = crate::db::init(&dir, "FIRST", "first").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let first = crate::project::first_project(&conn).expect("project");
        let second = crate::project::create(&mut conn, "SECOND", Some("второй")).expect("create");
        for (project, title) in [(&first, "узел первого"), (&second, "узел второго")]
        {
            crate::node::create(
                &mut conn,
                project,
                crate::node::NewNode {
                    parent: None,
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
            .expect("node");
        }

        let projects = crate::project::list(&conn).expect("projects");
        let board = overview::board(&conn, &first).expect("board");
        let app = app::App::with_projects(board, "sess", projects, 0, first);
        let frame = render_once(&app);

        assert!(frame.contains("проекты"), "панели проектов нет:\n{frame}");
        assert!(
            frame.contains("FIRST"),
            "первый проект не в панели:\n{frame}"
        );
        assert!(
            frame.contains("SECOND"),
            "второй проект не в панели — переключаться не на что:\n{frame}"
        );
        // Переключателя в шапке больше нет: выбор проекта — панель слева, и второго способа
        // делать то же самое на экране не остаётся.
        assert!(
            !frame.contains("проект:"),
            "в шапке остался переключатель проекта:\n{frame}"
        );
        assert!(
            frame.contains("узел первого") && !frame.contains("узел второго"),
            "на доске узлы чужого проекта:\n{frame}"
        );
    }

    /// Канбан: колонки статусов рядом, узлы внутри, курсор на выбранном узле.
    #[test]
    fn the_kanban_view_draws_one_column_per_status() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![
                overview::BoardColumn {
                    status: "todo".to_string(),
                    count: 2,
                    rows: vec![
                        overview::BoardRow {
                            dot_id: "DEMO-1".to_string(),
                            title: "первая".to_string(),
                            priority: "medium".to_string(),
                            due_date: None,
                            days_overdue: 0,
                            lease_holder: None,
                            progress: "0%".to_string(),
                            deleted: false,
                        },
                        overview::BoardRow {
                            dot_id: "DEMO-2".to_string(),
                            title: "вторая".to_string(),
                            priority: "medium".to_string(),
                            due_date: None,
                            days_overdue: 0,
                            lease_holder: None,
                            progress: "0%".to_string(),
                            deleted: false,
                        },
                    ],
                },
                overview::BoardColumn {
                    status: "done".to_string(),
                    count: 1,
                    rows: vec![overview::BoardRow {
                        dot_id: "DEMO-3".to_string(),
                        title: "третья".to_string(),
                        priority: "medium".to_string(),
                        due_date: None,
                        days_overdue: 0,
                        lease_holder: None,
                        progress: "100%".to_string(),
                        deleted: false,
                    }],
                },
            ],
            overdue: 0,
            leased: 0,
            open: 2,
            done: 1,
            incomplete: 0,
        };
        let mut app = app::App::new(board);
        app.state.view = model::View::Kanban;
        // Канбан выше списка: каждая строка занимает две строки (адрес и название).
        let height = frame_height(&app.board) + 4;
        let mut terminal = Terminal::new(TestBackend::new(ONCE_WIDTH, height)).expect("terminal");
        terminal
            .draw(|frame| {
                draw(frame, &app);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let mut text = String::new();
        for y in 0..buffer.area().height {
            for x in 0..ONCE_WIDTH {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }

        assert!(
            text.contains("todo (2)"),
            "нет заголовка колонки todo:\n{text}"
        );
        assert!(
            text.contains("done (1)"),
            "нет заголовка колонки done:\n{text}"
        );
        for id in ["DEMO-1", "DEMO-3"] {
            assert!(text.contains(id), "узел {id} не попал в канбан:\n{text}");
        }
        assert!(
            text.contains("первая") && text.contains("третья"),
            "названия не показаны вторыми строками:\n{text}"
        );
    }

    /// Ширина: `COLUMNS` уважается, мусор в ней читается как «не задана», и ниже минимума кадр
    /// не верстается.
    ///
    /// Проверяется на функции с явными входами, а не на окружении процесса: `std::env` в тестах
    /// общий, и подмена `COLUMNS` ломала бы соседние тесты того же бинаря.
    #[test]
    fn the_width_comes_from_the_environment_when_valid() {
        assert_eq!(parse_width(Some("120")), Some(120));
        assert_eq!(parse_width(Some(" 100 ")), Some(100));
        assert_eq!(parse_width(Some("")), None, "пустая — это не ширина");
        assert_eq!(parse_width(Some("широко")), None, "мусор — это не ширина");
        assert_eq!(parse_width(Some("0")), None, "ноль колонок — не ширина");
        assert_eq!(
            parse_width(Some("20")),
            None,
            "уже минимума: панель и доска не влезают вместе"
        );
        assert_eq!(parse_width(None), None);
    }

    /// Цветной кадр содержит escape-последовательности, а обычный — нет, и оба несут один текст.
    ///
    /// Утверждение про ТЕКСТ важно: цветной кадр с другим содержимым означал бы, что гейт
    /// (`make smoke`, CI) проверяет не тот экран, который видит человек.
    #[test]
    fn the_coloured_frame_carries_the_same_text_and_adds_escapes() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "задача".to_string(),
                    priority: "high".to_string(),
                    due_date: None,
                    days_overdue: 3,
                    lease_holder: Some("hermes".to_string()),
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 1,
            leased: 1,
            open: 1,
            done: 0,
            incomplete: 0,
        };
        let app = app::App::new(board);
        let plain = render_once_sized(&app, 120, false);
        let coloured = render_once_sized(&app, 120, true);

        assert!(
            !plain.contains("\x1b["),
            "в обычном кадре появились escape-последовательности"
        );
        assert!(
            coloured.contains("\x1b["),
            "цветной кадр нарисован без цвета"
        );
        // Снимаем escape и сверяем текст построчно: цвет не должен менять содержимое.
        let stripped = strip_ansi(&coloured);
        assert_eq!(
            stripped, plain,
            "цветной кадр отличается текстом от обычного"
        );
        assert!(stripped.contains("DEMO-1"), "узла нет в кадре");
    }

    /// Каждая строка цветного кадра заканчивается сбросом: без него цвет «протекает» на всё, что
    /// человек напечатает после кадра.
    #[test]
    fn every_coloured_line_resets_the_style() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: Vec::new(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        };
        let app = app::App::new(board);
        let coloured = render_once_sized(&app, 100, true);
        for (number, line) in coloured.lines().enumerate() {
            if !line.contains("\x1b[") {
                continue;
            }
            assert!(
                line.ends_with("\x1b[0m"),
                "строка {} не сбрасывает стиль: {line:?}",
                number + 1
            );
        }
    }

    /// Ширина кадра уважается: узкая не паникует, широкая не добавляет пустых знаков в конце.
    #[test]
    fn the_frame_honours_the_requested_width() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: Vec::new(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        };
        let app = app::App::new(board);
        for width in [MIN_ONCE_WIDTH, 80, 140, 200] {
            let frame = render_once_sized(&app, width, false);
            for line in frame.lines() {
                // Клетки, а не знаки: иероглиф занимает две, и строка из них при проверке «по
                // знакам» прошла бы, вылезая за кадр вдвое.
                let length = text::cells(line);
                assert!(
                    length <= usize::from(width),
                    "строка шире кадра ({length} > {width}): {line:?}"
                );
                assert!(
                    !line.ends_with(' '),
                    "в строке остались хвостовые пробелы: {line:?}"
                );
            }
        }
    }

    /// Описание из иероглифов: кадр не шире окна и текст не теряется.
    ///
    /// Раньше ширина считалась в знаках, и такая панель рисовала строку вдвое шире окна: хвост
    /// уезжал за край, а `Paragraph` молча его обрезал. Проверка в клетках ловит это, проверка в
    /// знаках — нет, потому что по знакам строка «влезает».
    #[test]
    fn a_description_of_ideographs_fits_the_frame_and_keeps_its_text() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "задача".to_string(),
                    priority: "medium".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 0,
            open: 1,
            done: 0,
            incomplete: 0,
        };
        let mut app = app::App::new(board);
        // Карточка, а не панель под канбаном: описание в ней раскладывается тем же
        // `markdown::render`, и именно там ширина в клетках видна.
        app.state.mode = model::Mode::Node;
        app.detail = "日本語のテキストを二列に並べるときの幅を確かめる説明文です".to_string();

        // Терминал задаётся высоким вручную: панель под канбаном занимает пятую часть высоты, и в
        // кадре на четыре строки её просто нет — проверять было бы нечего.
        let width = 80u16;
        let mut terminal = Terminal::new(TestBackend::new(width, 30)).expect("terminal");
        terminal
            .draw(|frame| {
                draw(frame, &app);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let mut drawn = String::new();
        for y in 0..buffer.area().height {
            for x in 0..width {
                drawn.push_str(buffer[(x, y)].symbol());
            }
            drawn.push('\n');
        }
        // Ширину собранной строки мерить нельзя: в буфере широкий знак стоит в первой клетке, а
        // вторая — заполнитель, и склейка выглядит вдвое шире, чем есть. Проверяется то, что
        // действительно может сломаться: широкий знак не разрезан правым краем — иначе на экране
        // остаётся половина иероглифа.
        for y in 0..buffer.area().height {
            let last = buffer[(width - 1, y)].symbol();
            assert!(
                text::cells(last) < 2,
                "широкий знак {last:?} разрезан правым краем в строке {y}: строка {:?}",
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            );
        }
        let frame = drawn;
        // Ничего не потеряно: первый и последний знаки описания дошли до кадра. Пробелы вон —
        // в буфере вторая клетка широкого знака заполняется пробелом, и склейка выглядит как
        // «日 本 語», хотя на экране это одно слово.
        // Рамки тоже вон: между строками панели стоят `│`, и без этого «説明文» и «です» из
        // соседних строк не склеились бы.
        const FRAME: &str = "│┌┐└┘├┤┬┴┼─";
        let compact: String = frame
            .chars()
            .filter(|c| !c.is_whitespace() && !FRAME.contains(*c))
            .collect();
        assert!(
            compact.contains("日本語のテキスト"),
            "начало описания потеряно:\n{frame}"
        );
        assert!(
            compact.contains("説明文です"),
            "конец описания потерян:\n{frame}"
        );
    }

    /// Длинный список: прокрутка реально применяется, и выбранная строка попадает в кадр.
    ///
    /// Проверяется по буферу, а не по числу: ошибка здесь не ломает ни модель, ни сборку — она
    /// просто перестаёт показывать строку, которую человек выбрал.
    #[test]
    fn a_long_list_scrolls_to_the_selected_row() {
        let rows: Vec<overview::BoardRow> = (1..=40)
            .map(|n| overview::BoardRow {
                dot_id: format!("LONG-{n}"),
                title: format!("задача {n}"),
                priority: "medium".to_string(),
                due_date: None,
                days_overdue: 0,
                lease_holder: None,
                progress: "0%".to_string(),
                deleted: false,
            })
            .collect();
        let mut app = app::App::new(overview::Board {
            project: "LONG".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: rows.len(),
                rows,
            }],
            overdue: 0,
            leased: 0,
            open: 40,
            done: 0,
            incomplete: 0,
        });
        // Курсор двигается ДВИЖЕНИЕМ, а не присваиванием: окно теперь состояние, и оно следует за
        // шагом. Присвоение `state.row` его не тронуло бы — и это правильное поведение, не дефект.
        // Первый кадр ДО клавиш: высоту окна и длину списка знает только отрисовка, и без
        // измерений шаг курсора нечего двигать. В живом цикле кадр рисуется до приёма ввода —
        // тест повторяет тот же порядок, а не полагается на то, что отрисовка сама подтянет окно.
        let down = || Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        let redraw = |app: &mut app::App, terminal: &mut Terminal<TestBackend>| {
            terminal
                .draw(|frame| {
                    app.hits = draw(frame, app);
                })
                .expect("draw");
        };
        let mut first = Terminal::new(TestBackend::new(ONCE_WIDTH, 14)).expect("terminal");
        redraw(&mut app, &mut first);
        for _ in 0..35 {
            app.step(down());
            redraw(&mut app, &mut first);
        }
        assert_eq!(app.state.row, 35);

        // Кадр на четырнадцать строк: под таблицу остаётся одиннадцать.
        let mut terminal = Terminal::new(TestBackend::new(ONCE_WIDTH, 14)).expect("terminal");
        terminal
            .draw(|frame| {
                draw(frame, &app);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let mut text = String::new();
        for y in 0..buffer.area().height {
            for x in 0..ONCE_WIDTH {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(
            text.contains("LONG-36"),
            "выбранная строка не попала в кадр:\n{text}"
        );
        assert!(
            !text.contains("LONG-1 "),
            "первая строка осталась на экране, прокрутки нет:\n{text}"
        );

        // Курсор вернулся в начало — окно тоже.
        let up = || Event::Key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        for _ in 0..35 {
            app.step(up());
        }
        assert_eq!(app.state.row, 0);
        let mut terminal = Terminal::new(TestBackend::new(ONCE_WIDTH, 14)).expect("terminal");
        terminal
            .draw(|frame| {
                draw(frame, &app);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let mut text = String::new();
        for y in 0..buffer.area().height {
            for x in 0..ONCE_WIDTH {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(
            text.contains("LONG-1 "),
            "список не вернулся к началу:\n{text}"
        );
    }

    /// Полоса прокрутки появляется только тогда, когда содержимое не влезло.
    ///
    /// Полоса на коротком списке хуже отсутствующей: она обещает движение, которого нет, и человек
    /// ищет, что упустил. Поэтому проверяются оба случая — с чем прокручивать и без.
    #[test]
    fn the_scrollbar_appears_only_when_there_is_what_to_scroll() {
        let board = |count: usize| overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count,
                rows: (1..=count)
                    .map(|number| overview::BoardRow {
                        dot_id: format!("DEMO-{number}"),
                        title: format!("задача {number}"),
                        priority: "medium".to_string(),
                        due_date: None,
                        days_overdue: 0,
                        lease_holder: None,
                        progress: "0%".to_string(),
                        deleted: false,
                    })
                    .collect(),
            }],
            overdue: 0,
            leased: 0,
            open: count,
            done: 0,
            incomplete: 0,
        };

        let draw_frame = |app: &app::App| {
            let mut terminal = Terminal::new(TestBackend::new(140, 14)).expect("terminal");
            terminal
                .draw(|frame| {
                    draw(frame, app);
                })
                .expect("draw");
            let buffer = terminal.backend().buffer();
            let mut text = String::new();
            for y in 0..buffer.area().height {
                for x in 0..140 {
                    text.push_str(buffer[(x, y)].symbol());
                }
                text.push('\n');
            }
            text
        };

        let long = draw_frame(&app::App::new(board(40)));
        assert!(
            long.contains('┃'),
            "длинный список без полосы прокрутки:\n{long}"
        );
        // Полоса стоит на линии рамки, а не рядом с ней: каждый её символ — последний знак своей
        // строки, то есть столбец, где была бы вертикальная черта. Внутри рамки она отнимала бы
        // столбец у содержимого.
        for line in long.lines().filter(|line| line.contains('┃')) {
            assert!(
                line.ends_with('┃'),
                "полоса прокрутки не на границе окна: {line:?}"
            );
        }

        let short = draw_frame(&app::App::new(board(3)));
        assert!(
            !short.contains('┃'),
            "короткий список не должен обещать прокрутку:\n{short}"
        );
    }

    /// Панель «задача» занимает пятую часть экрана ПЛЮС строку, и эта строка взята у канбана.
    ///
    /// Проверяется числом, а не «панель есть»: пятая часть от двадцати одной строки — четыре, и
    /// текст задачи в них обрывался на середине фразы. Одна строка разницы — это как раз разница
    /// между «видно фразу» и «видно половину фразы», и потерять её молча легко.
    #[test]
    fn the_task_panel_takes_one_row_more_than_a_fifth() {
        let mut app = app::App::new(overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "узел".to_string(),
                    priority: "medium".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 0,
            open: 1,
            done: 0,
            incomplete: 0,
        });
        app.state.view = model::View::Kanban;
        app.state.row = 0;

        // Окно в двадцать четыре строки: одна под счётчики и сообщение — доске с панелью
        // остаётся двадцать три. Пятая часть — четыре, панель берёт пять.
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("terminal");
        let mut hits = Hits::default();
        terminal
            .draw(|frame| {
                hits = draw(frame, &app);
            })
            .expect("draw");
        assert_eq!(
            hits.detail.rows, 3,
            "панель текста не той высоты: две строки рамки и три строки содержимого"
        );

        // Доска получила остальное: двадцать три строки минус пять под панель — восемнадцать, и
        // карточка занимает две строки при рамке в две: (18 − 2) / 2 = 8.
        assert_eq!(
            hits.columns[0].rows, 8,
            "канбан отдал панели не ровно одну строку"
        );
    }

    /// Канбан: нижние 20 % экрана — текст задачи, и это описание из базы, а не заголовок.
    #[test]
    fn the_kanban_shows_the_task_text_at_the_bottom() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "короткое имя".to_string(),
                    priority: "high".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 0,
            open: 1,
            done: 0,
            incomplete: 0,
        };
        let mut app = app::App::new(board);
        app.state.view = model::View::Kanban;
        app.detail = "Подробности задачи: сроки, зависимости и договорённости.".to_string();

        let mut terminal = Terminal::new(TestBackend::new(ONCE_WIDTH, 30)).expect("terminal");
        terminal
            .draw(|frame| {
                draw(frame, &app);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let mut text = String::new();
        for y in 0..buffer.area().height {
            for x in 0..ONCE_WIDTH {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(text.contains("задача"), "панели текста задачи нет:\n{text}");
        assert!(
            text.contains("Подробности задачи"),
            "описание не показано:\n{text}"
        );
        // Колонка канбана на месте: панель не вытеснила доску.
        assert!(text.contains("todo (1)"), "колонка пропала:\n{text}");
        assert!(text.contains("DEMO-1"), "адрес узла пропал:\n{text}");
    }

    /// Пустая доска в канбане тоже рисует панель: «узел не выбран» — это ответ, а не пустота.
    #[test]
    fn the_kanban_detail_panel_survives_an_empty_board() {
        let app = app::App::new(overview::Board {
            project: "DEMO".to_string(),
            columns: Vec::new(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        });
        let mut terminal = Terminal::new(TestBackend::new(ONCE_WIDTH, 30)).expect("terminal");
        let mut app = app;
        app.state.view = model::View::Kanban;
        terminal
            .draw(|frame| {
                draw(frame, &app);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let mut text = String::new();
        for y in 0..buffer.area().height {
            for x in 0..ONCE_WIDTH {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(
            text.contains("узел не выбран"),
            "панель на пустой доске ничего не сказала:\n{text}"
        );
    }

    /// Восстановление терминала: мышь выключается и чужой экран покидается, причём мышь — ПЕРВОЙ.
    ///
    /// Порядок проверяется не из любви к порядку: если выйти из чужого экрана, оставив мышь
    /// включённой, оболочка получит поток `\x1b[<0;…M` вместо выделения текста, и человек решит,
    /// что сломался терминал.
    #[test]
    fn the_restore_sequence_turns_the_mouse_off_first() {
        let mut out: Vec<u8> = Vec::new();
        restore_terminal_to(&mut out).expect("восстановление в буфер не может отказать");
        let text = String::from_utf8_lossy(&out).to_string();
        let mouse_off = text
            .find("\x1b[?1006l")
            .or_else(|| text.find("\x1b[?1000l"))
            .expect("мышь не выключена");
        let screen_left = text.find("\x1b[?1049l").expect("чужой экран не покинут");
        assert!(
            mouse_off < screen_left,
            "мышь выключается после выхода из чужого экрана: {text:?}"
        );
    }

    /// Сторож снимает состояние при выходе — и повторное снятие ничего не ломает.
    ///
    /// `Drop` вызывается и при обычном возврате, и при размотке стека; второй путь важен потому,
    /// что паника в библиотеке не должна оставлять терминал в raw mode.
    #[test]
    fn the_guard_restores_once_and_is_idempotent() {
        let mut guard = ScreenGuard { active: true };
        guard.restore();
        assert!(
            !guard.active,
            "сторож остался активным после восстановления"
        );
        // Повторный вызов не паникует и не включает состояние обратно.
        guard.restore();
        assert!(!guard.active);
    }

    /// Кадр размечен: клик по строке доски попадает в ту же строку, что нарисована.
    ///
    /// Проверяется связка «отрисовка → карта → попадание», а не каждая часть отдельно: ошибка
    /// здесь не ломает ни сборку, ни модель — она просто заставляет клик открывать соседа.
    #[test]
    fn the_frame_map_points_at_the_drawn_rows() {
        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 2,
                rows: vec![
                    overview::BoardRow {
                        dot_id: "DEMO-1".to_string(),
                        title: "первый".to_string(),
                        priority: "high".to_string(),
                        due_date: None,
                        days_overdue: 0,
                        lease_holder: None,
                        progress: "0%".to_string(),
                        deleted: false,
                    },
                    overview::BoardRow {
                        dot_id: "DEMO-2".to_string(),
                        title: "второй".to_string(),
                        priority: "low".to_string(),
                        due_date: None,
                        days_overdue: 0,
                        lease_holder: None,
                        progress: "0%".to_string(),
                        deleted: false,
                    },
                ],
            }],
            overdue: 0,
            leased: 0,
            open: 2,
            done: 0,
            incomplete: 0,
        };
        // Панель проектов рисуется, только когда проекты есть: без них размечать нечего.
        let summary = |key: &str| crate::project::Summary {
            id: 1,
            key: key.to_string(),
            name: format!("проект {key}"),
            status: "active".to_string(),
            nodes: 2,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        };
        let app = app::App::with_projects(
            board,
            "test",
            vec![summary("DEMO"), summary("OTHER")],
            0,
            crate::project::Project {
                id: 1,
                key: "DEMO".to_string(),
                name: "проект DEMO".to_string(),
                status: "active".to_string(),
                reopen: crate::status::Reopen::default(),
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(120, 20)).expect("terminal");
        let mut hits = Hits::default();
        terminal
            .draw(|frame| {
                hits = draw(frame, &app);
            })
            .expect("draw");
        assert!(
            !hits.is_empty(),
            "кадр не размечен: клик не найдёт ни строки, ни колонки"
        );
        // Первая строка таблицы — под рамкой доски (1) и шапкой таблицы (1). Счётчики уехали под
        // доску: сверху они отодвигали таблицу на три строки ради рамки вокруг четырёх слов.
        assert_eq!(
            hits.find(60, 2),
            Some(Hit::Row { column: 0, row: 0 }),
            "первая строка доски не там, где нарисована"
        );
        assert_eq!(
            hits.find(60, 3),
            Some(Hit::Row { column: 0, row: 1 }),
            "вторая строка доски не там, где нарисована"
        );
        // Панель проектов слева — попадание в проект, а не в доску: первая строка внутри рамки.
        assert_eq!(
            hits.find(3, 1),
            Some(Hit::Project(0)),
            "первая строка панели проектов не размечена"
        );
        assert_eq!(
            hits.find(3, 2),
            Some(Hit::Project(1)),
            "вторая строка панели проектов не размечена"
        );
    }

    /// Перенос по словам: сколько строк займёт абзац в узкой колонке.
    ///
    /// Мера своя, потому что `Paragraph::line_count` в ratatui 0.30 закрыт. Проверяются края, на
    /// которых она врёт: пустая строка, ровно по ширине, слово длиннее колонки.
    #[test]
    fn the_wrapped_height_counts_words_and_long_words() {
        // Пустая строка занимает строку: она тоже место на экране.
        assert_eq!(words_height("", 10), 1);
        assert_eq!(words_height("   ", 10), 1);
        // Ровно по ширине — одна строка, на знак больше — две.
        assert_eq!(words_height("1234567890", 10), 1);
        assert_eq!(words_height("12345678901", 10), 2);
        // Слова укладываются жадно: "три четыре" при ширине 9 влезает ("3+1+6=10"? нет — 10 > 9).
        assert_eq!(words_height("три четыре", 9), 2);
        assert_eq!(words_height("три пять", 9), 1);
        // Слово шире колонки занимает несколько строк: адрес без пробелов не должен считаться
        // одной строкой, иначе предел прокрутки окажется меньше настоящего.
        assert_eq!(words_height("abcdefghijklmnopqrstuvwxyz", 10), 3);
        // Пустой вход и нулевая ширина не делят на ноль.
        assert_eq!(words_height("x", 0), 1);
    }

    /// Карточка измеряется кадром: длинное содержимое даёт ненулевой предел прокрутки, короткое —
    /// нулевой. Это единственное место, где предел вообще известен: ширину знает раскладка, а
    /// перенос строк — виджет.
    #[test]
    fn the_card_reports_its_scroll_limit() {
        let mut app = app::App::new(overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "узел".to_string(),
                    priority: "medium".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 0,
            open: 1,
            done: 0,
            incomplete: 0,
        });
        app.state.mode = model::Mode::Node;
        let mut terminal = Terminal::new(TestBackend::new(120, 20)).expect("terminal");
        let mut hits = Hits::default();
        app.context = (1..=40).map(|n| format!("DEMO-{n} узел {n}")).collect();
        terminal
            .draw(|frame| {
                hits = draw(frame, &app);
            })
            .expect("draw");
        assert!(hits.card.rows > 0, "высота карточки не измерена");
        assert!(
            hits.card.max > 0,
            "длинное содержимое дало предел прокрутки ноль"
        );

        // Короткое содержимое прокручивать некуда.
        app.context = vec!["DEMO-1 единственный".to_string()];
        terminal
            .draw(|frame| {
                hits = draw(frame, &app);
            })
            .expect("draw");
        assert_eq!(
            hits.card.max, 0,
            "короткое содержимое объявлено прокручиваемым"
        );
    }

    /// Смещение карточки действительно двигает текст: первая видимая строка меняется.
    ///
    /// Без этого сторожа прокрутка могла бы считаться работающей по одному только числу в
    /// состоянии, а на экране текст стоял бы на месте.
    #[test]
    fn the_card_offset_moves_the_text() {
        let mut app = app::App::new(overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "узел".to_string(),
                    priority: "medium".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 0,
            open: 1,
            done: 0,
            incomplete: 0,
        });
        app.state.mode = model::Mode::Node;
        app.context = (1..=40).map(|n| format!("DEMO-{n}")).collect();

        let frame_text = |app: &app::App| -> String {
            let mut terminal = Terminal::new(TestBackend::new(60, 16)).expect("terminal");
            terminal
                .draw(|frame| {
                    draw(frame, app);
                })
                .expect("draw");
            let buffer = terminal.backend().buffer().clone();
            (0..16u16)
                .map(|y| {
                    (0..60u16)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let top = frame_text(&app);
        assert!(top.contains("контекст"), "верх карточки: {top}");
        app.state.card_scroll = 6;
        let scrolled = frame_text(&app);
        assert_ne!(scrolled, top, "смещение не сдвинуло текст карточки");
    }

    /// Карточка показывает зависимости разделами, а номера в «ждёт» — только при взводе снятия.
    ///
    /// Номер в обычном виде значил бы «правка комментария»: человек нажал бы цифру, ожидая
    /// зависимость, и открыл чужой текст. Поэтому проверяются оба состояния кадра.
    #[test]
    fn the_card_prints_its_dependencies_and_numbers_them_only_when_asked() {
        let mut app = app::App::new(overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "узел".to_string(),
                    priority: "medium".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 0,
            open: 1,
            done: 0,
            incomplete: 0,
        });
        app.state.mode = model::Mode::Node;
        app.blockers = vec![("DEMO-2".to_string(), "DEMO-2 собрать образ".to_string())];
        app.transitive = vec!["DEMO-3 дальний узел (через 2)".to_string()];
        app.blocks = vec!["DEMO-4 ждёт меня".to_string()];

        // Свой кадр, а не `render_once_sized`: карточка длиннее короткого буфера, и проверять
        // разделы на кадре, где они не влезли, значило бы проверять обрезку, а не разделы.
        let frame_text = |app: &app::App| -> String {
            let mut terminal = Terminal::new(TestBackend::new(100, 40)).expect("terminal");
            terminal
                .draw(|frame| {
                    draw(frame, app);
                })
                .expect("draw");
            let buffer = terminal.backend().buffer().clone();
            (0..40u16)
                .map(|y| {
                    (0..100u16)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let plain = frame_text(&app);
        assert!(plain.contains("ждёт "), "раздела «ждёт» нет:\n{plain}");
        assert!(
            plain.contains("собрать образ"),
            "блокер не назван:\n{plain}"
        );
        assert!(
            plain.contains("ждёт через"),
            "раздела «через» нет:\n{plain}"
        );
        assert!(
            plain.contains("разблокирует"),
            "раздела «разблокирует» нет:\n{plain}"
        );
        assert!(
            !plain.contains("1 DEMO-2"),
            "номер стоит в обычном виде — цифра обманет:\n{plain}"
        );

        app.state.card_action = model::CardAction::Unlink;
        let armed = frame_text(&app);
        assert!(
            armed.contains("1 DEMO-2"),
            "после `L` номер не появился:\n{armed}"
        );
    }

    /// Подсказок по клавишам на экране больше нет: их место — окно справки.
    ///
    /// Сторож на то, чтобы строка не вернулась: она отнимала у доски строку всегда, а читают её
    /// один раз. Проверяется кадр, а не константа: подсказка могла вернуться другим текстом.
    #[test]
    fn the_board_has_no_hint_line() {
        let app = app::App::new(board_with_rows(3));
        let frame = render_once_sized(&app, 120, false);
        assert!(
            !frame.contains("h/l"),
            "подсказка по клавишам вернулась в кадр:\n{frame}"
        );
        assert!(
            !frame.contains("выход"),
            "в кадре осталась строка с клавишами:\n{frame}"
        );
        // Нижняя строка занята счётчиками — она и должна быть последней содержательной.
        let last = frame
            .lines()
            .rfind(|line| !line.trim().is_empty())
            .unwrap_or_default();
        assert!(
            last.contains("открыто"),
            "нижняя строка не счётчики: {last}"
        );
    }

    /// Сообщение стоит в ТОЙ ЖЕ строке, что счётчики, справа от них.
    ///
    /// Порознь это две служебные строки на экране, и вторая почти всегда пустая. Проверяется
    /// именно место: одна строка, сообщение правее счётчиков.
    #[test]
    fn the_message_sits_to_the_right_of_the_counters() {
        let mut app = app::App::new(board_with_rows(3));
        app.fail("не удалось взять в аренду");
        let frame = render_once_sized(&app, 120, false);
        let row = frame
            .lines()
            .find(|line| line.contains("открыто"))
            .unwrap_or_else(|| panic!("строки счётчиков нет:\n{frame}"));
        let at_counters = row.find("открыто").expect("счётчики");
        let at_message = row
            .find("не удалось взять в аренду")
            .unwrap_or_else(|| panic!("сообщение не в строке счётчиков: {row}"));
        assert!(
            at_message > at_counters,
            "сообщение не правее счётчиков: {row}"
        );
    }

    /// Подпись на границе отделена от углов пробелами, и в ней видно, как открыть справку.
    ///
    /// Подпись, приклеенная к углу, читается как продолжение линии рамки, а не как текст. И без
    /// подсказки `h — help` справка есть, но входа в неё на экране нет: человек видит только итоги.
    #[test]
    fn the_border_label_is_inset_and_names_the_help_key() {
        let app = app::App::new(board_with_rows(3));
        let frame = render_once_sized(&app, 120, false);
        let row = frame
            .lines()
            .find(|line| line.contains("открыто"))
            .unwrap_or_else(|| panic!("строки счётчиков нет:\n{frame}"));

        assert!(
            row.contains("h — help"),
            "в нижней границе нет подсказки о справке: {row}"
        );
        // Подпись не начинается сразу за углом и не упирается в противоположный угол.
        assert!(
            row.contains(" открыто"),
            "подпись приклеена к левому углу: {row}"
        );
        assert!(
            !row.contains("help┘") && !row.contains("помощь┘"),
            "подпись упирается в правый угол: {row}"
        );
    }

    /// Справка открывается по `h`, рисуется по центру и занимает только часть экрана.
    #[test]
    fn the_help_window_is_centred_and_covers_part_of_the_screen() {
        let mut app = app::App::new(board_with_rows(3));
        app.state.mode = model::Mode::Help;
        let frame = render_once_sized(&app, 120, false);
        assert!(frame.contains("справка"), "заголовка справки нет:\n{frame}");
        assert!(
            frame.contains("эта справка"),
            "строки про `h` нет:\n{frame}"
        );
        assert!(
            frame.contains("открыть карточку"),
            "описания клавиш нет:\n{frame}"
        );

        // Окно по центру: слева и справа от него доска, то есть отступ есть с обеих сторон.
        let row = frame
            .lines()
            .find(|line| line.contains("справка"))
            .expect("строка заголовка справки");
        let at = row.find("справка").expect("заголовок");
        assert!(at > 4, "справка прижата к левому краю: {row}");
        assert!(
            row.len() > at + 10,
            "справка не по центру, справа пусто: {row}"
        );
    }

    /// Клавиша `h` открывает и закрывает справку, а `Esc` из неё возвращает на доску.
    #[test]
    fn h_toggles_the_help_and_esc_leaves_it() {
        let mut state = model::State::new(vec![1]);
        assert_eq!(state.mode, model::Mode::Board);

        assert_eq!(
            state.apply(model::Intent::Help),
            model::Outcome::Redraw,
            "справка не открылась"
        );
        assert_eq!(state.mode, model::Mode::Help);

        assert_eq!(state.apply(model::Intent::Back), model::Outcome::Redraw);
        assert_eq!(state.mode, model::Mode::Board, "справка не закрылась");
    }

    /// Доска с заданным числом строк — одна колонка, без лишних полей.
    fn board_with_rows(count: usize) -> overview::Board {
        let rows = (1..=count)
            .map(|n| overview::BoardRow {
                dot_id: format!("DEMO-{n}"),
                title: format!("задача {n}"),
                priority: "medium".to_string(),
                due_date: None,
                days_overdue: 0,
                lease_holder: None,
                progress: "0%".to_string(),
                deleted: false,
            })
            .collect::<Vec<_>>();
        overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count,
                rows,
            }],
            overdue: 0,
            leased: 0,
            open: count,
            done: 0,
            incomplete: 0,
        }
    }

    /// В заголовке карточки слева стоит стрелка с пробелами вокруг, и она попадается мышью.
    ///
    /// Проверяются обе половины: как заголовок выглядит и что за ним лежит попадание. Порознь они
    /// разошлись бы — стрелка на экране и «назад» в карте рисовались бы в разных местах.
    #[test]
    fn the_card_heading_has_a_back_arrow_that_is_clickable() {
        // Пробелы вокруг — часть требования: без них `<` слипается со словом в ребус.
        assert_eq!(super::CARD_TITLE, " <- карточка ");
        assert!(CARD_TITLE.starts_with(" <- "), "стрелка без пробела слева");
        assert!(CARD_TITLE.ends_with(" "), "заголовок без пробела справа");

        let board = overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "первая задача".to_string(),
                    priority: "high".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 0,
            open: 1,
            done: 0,
            incomplete: 0,
        };
        let mut app = app::App::new(board);
        app.state.mode = model::Mode::Node;

        let area = ratatui::layout::Rect::new(4, 2, 40, 10);
        let mut hits = Hits::default();
        let mut terminal = Terminal::new(TestBackend::new(60, 14)).expect("terminal");
        terminal
            .draw(|frame| hits = draw_card(frame, &app, area, &Status::of(&app)))
            .expect("draw");

        // Рамка ставит заголовок с `x + 1`, значит `<` стоит на `x + 2`, а попадание начинается
        // с пробела перед ним — чтобы в стрелку можно было попасть мышью.
        let back = super::card_back(area);
        assert_eq!(back.x, area.x + 1, "попадание не на стрелке");
        assert_eq!(back.y, area.y);
        assert!(back.width >= 3, "в стрелку не попасть");
        assert_eq!(
            hits.find(back.x + 1, back.y),
            Some(Hit::Back),
            "клик по стрелке не размечен как возврат"
        );

        // Слово «карточка» и текст ниже — не ссылка: промах мимо стрелки не уводит с карточки.
        assert_ne!(hits.find(area.x + 8, area.y), Some(Hit::Back));
        assert_ne!(hits.find(area.x + 5, area.y + 3), Some(Hit::Back));

        // И на экране стрелка стоит именно там, где размечена.
        let buffer = terminal.backend().buffer().clone();
        let row: String = (0..buffer.area.width)
            .map(|x| buffer[(x, area.y)].symbol())
            .collect();
        assert!(row.contains(" <- "), "стрелки нет в заголовке кадра: {row}");
    }

    /// Панель задачи под канбаном тоже листается: предел считается по её собственной ширине.
    #[test]
    fn the_task_panel_reports_its_scroll_limit() {
        let mut app = app::App::new(overview::Board {
            project: "DEMO".to_string(),
            columns: vec![overview::BoardColumn {
                status: "todo".to_string(),
                count: 1,
                rows: vec![overview::BoardRow {
                    dot_id: "DEMO-1".to_string(),
                    title: "длинное описание".to_string(),
                    priority: "high".to_string(),
                    due_date: None,
                    days_overdue: 0,
                    lease_holder: None,
                    progress: "0%".to_string(),
                    deleted: false,
                }],
            }],
            overdue: 0,
            leased: 0,
            open: 1,
            done: 0,
            incomplete: 0,
        });
        app.state.view = model::View::Kanban;
        app.detail = (1..=30)
            .map(|n| format!("строка описания номер {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).expect("terminal");
        let mut hits = Hits::default();
        terminal
            .draw(|frame| {
                hits = draw(frame, &app);
            })
            .expect("draw");
        assert!(hits.detail.rows > 0, "высота панели задачи не измерена");
        assert!(
            hits.detail.max > 0,
            "длинное описание дало предел прокрутки ноль"
        );
    }

    /// Переход на другой узел возвращает панели к началу.
    ///
    /// Иначе пролистанное описание первого узла осталось бы пролистанным и на втором: человек
    /// читал бы чужой текст с середины и не понял бы, почему он начинается не сначала.
    #[test]
    fn another_node_resets_the_panel_scroll() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-tui-scroll-{nanos}"));
        let outcome = crate::db::init(&dir, "SCROLL", "scroll").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        for title in ["первый", "второй"] {
            crate::node::create(
                &mut conn,
                &project,
                crate::node::NewNode {
                    parent: None,
                    title,
                    kind: None,
                    description: Some("описание задачи, достаточно длинное для прокрутки"),
                    priority: Some("medium"),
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
        }

        let board = overview::board(&conn, &project).expect("board");
        let mut app = app::App::new(board);
        app.refresh(&conn, &project).expect("refresh");
        app.state.detail_scroll = 3;
        app.state.card_scroll = 2;

        // Курсор на второй узел и перечитывание — как после `j`.
        app.state.row = 1;
        app.refresh(&conn, &project).expect("refresh");
        assert_eq!(app.state.detail_scroll, 0, "описание осталось пролистанным");
        assert_eq!(
            app.state.card_scroll, 0,
            "карточка осталась пролистанной на чужом тексте"
        );
    }
}
