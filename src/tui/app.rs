//! Состояние живого экрана: доска, курсор и перевод событий терминала в намерения.
//!
//! Между моделью (`model`) и терминалом стоит этот слой, и его границы выбраны так, чтобы
//! проверяемым осталось всё, кроме самого ввода-вывода:
//!
//! * `App` хранит прочитанную доску и состояние курсора — то, что видно на экране;
//! * `step(&mut App, Event) -> Outcome` разбирает ОДНО событие терминала и ничего не рисует;
//! * цикл в `tui.rs` остаётся тонким: нарисовать кадр, прочитать событие, отдать в `step`.
//!
//! Почему событие разбирается здесь, а не в цикле: пока разбор лежит в цикле, единственный способ
//! проверить клавишу — нажать её, а проверяется тогда то, что вспомнили нажать. Здесь же событие —
//! значение, и тест подаёт его напрямую, без псевдотерминала.

use std::collections::HashMap;

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};

use super::NEXT_LIMIT;
use super::actions;
use super::hits;
use super::model::{self, Intent, Key, Mode, Outcome, State};
use super::{AT_RISK_THRESHOLD, LOG_LIMIT};
use crate::lease::Outcome as LeaseOutcome;
use crate::overview;

/// Сводка обзора проекта — то, что показывает `I`.
///
/// Собрана из тех же чтений, что MCP-инструмент `tasq_dashboard`: счётчики из доски, находки из
/// `risk::without_dates`, риск из `burnup::at_risk`, живые аренды из `lease::holdings`. Отдельный
/// запрос под панель дал бы второй счёт, который разошёлся бы с отчётом.
#[derive(Debug, Clone, Default)]
pub struct Overview {
    /// Сколько узлов в каждом статусе, по порядку колонок доски.
    pub columns: Vec<(String, usize)>,
    /// Живых аренд.
    pub leases: usize,
    /// Узлов со сроком, которые отстают сильнее порога (`burnup::at_risk`).
    pub at_risk: Vec<(String, i64)>,
    /// Находки без дат: застой, брошенная работа, блокер без владельца, пустой контейнер.
    pub findings: Vec<String>,
    /// Живых узлов в проекте — знаменатель для «нечего проверять».
    pub nodes: usize,
}

/// Уровень сообщения в строке состояния.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Level {
    /// Справка: что произошло, но ни хорошо, ни плохо.
    #[default]
    Info,
    /// Действие удалось.
    Ok,
    /// Отказ: действие не выполнено.
    Error,
}

/// Комментарий узла для боковой панели: автор и текст отдельно.
///
/// Не одна строка «автор: текст»: панель узкая, и комментарий почти всегда переносится. Чтобы
/// продолжения стояли под текстом, а не под именем автора (иначе перенос читается как смена
/// автора), рисованию нужны обе части по отдельности — склейка уже не даёт их разделить.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    /// Идентификатор в базе: по нему открывается правка.
    pub id: i64,
    /// Номер в карточке — тот, что набран цифрой для правки. `None` — список показан без номеров.
    pub number: Option<usize>,
    pub author: String,
    pub text: String,
    /// Когда написан: карточка сравнивает его с `updated_at` узла. Комментарий `updated_at` не
    /// двигает, и без этой даты «последнее изменение» показывало бы правку описания, которой не
    /// было.
    pub created_at: String,
    /// Когда текст правили; `None` — не правили. Из журнала, а не из колонки: журнал и есть
    /// запись правок.
    pub edited_at: Option<String>,
    /// Удалён мягко. Такой комментарий карточка показывает помеченным, и его номер возвращает
    /// текст: без этого удаление с экрана было бы необратимым, а след остался бы у всех.
    pub deleted: bool,
}

/// Что карточка знает о выбранном узле помимо доски: даты и путь рабочего дерева.
///
/// Доска (`BoardRow`) этих полей не отдаёт и отдавать не должна: она публичный формат
/// `tasq board --json`, и раздувать его ради экрана значило бы менять контракт ради одного
/// потребителя.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CardMeta {
    pub created_at: String,
    pub updated_at: String,
    pub worktree: Option<String>,
    /// Когда написан последний видимый комментарий, если он новее `updated_at`.
    pub commented_at: Option<String>,
    /// Узел мягко удалён: карточка говорит это словами и не даёт с ним работать как с живым.
    pub deleted: bool,
    /// Когда истекает живая аренда; `None` — аренды нет.
    ///
    /// Нужен карточке, чтобы показать остаток: «держатель tui» без срока не отвечает на вопрос
    /// «сколько у меня времени». Считается от часов, а не от базы — аренда тикает сама.
    pub lease_expires_at: Option<String>,
}

pub struct App {
    /// Доска в том виде, в каком её отдал `overview::board`.
    pub board: overview::Board,
    /// Доска вместе с исходными узлами и точкой отсчёта по журналу — ради обновления по
    /// изменениям. `None` означает «состояния нет, следующее обновление будет полным»: так
    /// сбрасывается после собственного действия, когда проще прочитать заново, чем доказывать,
    /// что дельта учла всё.
    pub delta: Option<overview::BoardState>,
    /// Сколько раз доска читалась целиком и сколько раз — по изменениям. Числа для `--stats`.
    pub reads: crate::watch::Reads,
    /// Курсор, режим и ввод.
    pub state: State,
    /// Что сказать человеку в строке состояния (отказ последнего действия).
    pub message: Option<String>,
    /// Чем это сообщение является: отказом, подтверждением или справкой.
    ///
    /// Уровень ХРАНИТСЯ, а не выводится из текста: попытка угадать его по двоеточию в строке
    /// («тема: gruvbox» тоже с двоеточием) покрасила бы справку в цвет отказа — и человек,
    /// увидев красное, искал бы поломку там, где её нет.
    pub level: Level,
    /// Идентификатор сессии экрана: `TASQ_SESSION`, если задан, иначе свой.
    pub session: String,
    /// Все проекты базы — панель слева и переключатель в шапке.
    pub projects: Vec<crate::project::Summary>,
    /// Проект, который показан на доске. `None` — доска не загружена (экран только собран).
    pub project: Option<crate::project::Project>,
    /// Цветовая тема: её переключает `T`, и она живёт на экране, а не в константе.
    pub theme: crate::tui::theme::Theme,
    /// Карта кадра: что нарисовано где. Заполняется отрисовкой и живёт до следующего кадра.
    ///
    /// Мышь приходит координатами, а экран живёт индексами, поэтому связь хранится здесь, а не
    /// считается в обработчике заново: второй расчёт разошёлся бы с первым.
    pub hits: super::hits::Hits,
    /// Узел, для которого сейчас нарисованы панели.
    ///
    /// Нужен ровно для одного: сбросить прокрутку панелей, когда человек перешёл на другой узел.
    /// Без этого длинное описание, пролистанное до середины, осталось бы пролистанным и на
    /// следующем узле — и человек читал бы чужой текст с середины.
    pub shown: Option<String>,
    /// Описание выбранного узла: текст задачи для панели под канбаном.
    ///
    /// Читается из базы отдельным запросом при каждом перечитывании: в `overview::BoardRow`
    /// описания нет, и на доске его взять негде.
    pub detail: String,
    /// Боковая панель: цепочка контекста, заметки и комментарии выбранного узла.
    pub context: Vec<String>,
    pub comments: Vec<Comment>,
    /// Зависимости открытого узла: на кого он ждёт (прямо, с номерами для снятия) и кого держит.
    ///
    /// Из `edge::graph`, а не своим SQL: граф — это транзитивный обход с ограничением глубины,
    /// и второй его экземпляр в экране разошёлся бы с библиотекой на первом же изменении правил.
    pub blockers: Vec<(String, String)>,
    pub blocks: Vec<String>,
    pub transitive: Vec<String>,
    /// Даты и рабочее дерево выбранного узла: доска их не отдаёт (см. `CardMeta`).
    pub meta: CardMeta,
    /// Многострочный редактор: открыт поверх формы, текст едет в поле с названием ниже.
    ///
    /// `None` — редактор закрыт. Буфер живёт здесь, а не в модели: модель решает, ЧТО делать, а
    /// что набрано — состояние экрана, как и значения полей.
    pub editor: Option<super::editor::Buffer>,
    /// Название поля, в которое редактор вернёт текст.
    pub editor_field: Option<String>,
    /// Текст поля на момент открытия: по нему видно, есть ли что терять при отмене.
    pub editor_original: String,
    /// Комментарий, который правится: `None` — редактор пишет в поле формы.
    ///
    /// Отдельно от названия поля, потому что правка комментария идёт не в поле, а в базу, и её
    /// запись — `comment::edit`, а не значение формы.
    pub editor_comment: Option<i64>,
    /// Узел, для которого открыт поиск блокера. `None` — поиск обычный.
    ///
    /// Хранится отдельно от `shown`: пока идёт поиск, карточка под ним не перечитывается, и
    /// `shown` может смениться от чужой записи — привязать зависимость тогда пришлось бы не к тому
    /// узлу, который человек видел, когда нажимал `l`.
    pub link_from: Option<String>,
    /// Что покажет подтверждение переноса: старый адрес, новый и сколько узлов переедет.
    ///
    /// Хранится строкой, потому что это ответ библиотеки на конкретный вопрос, а не состояние:
    /// пересчитывать его на каждом кадре значило бы спрашивать базу ради подписи. `None` — переноса
    /// не затевалось, и `ApplyMove` без него откажет, а не перенесёт наугад.
    pub move_preview: Option<String>,
    /// Новый родитель, выбранный в поиске и ждущий подтверждения.
    pub move_to: Option<String>,
    /// Живые аренды проекта — то, что показывает панель `H`.
    ///
    /// Читается заново каждый раз, когда панель открывают, и на каждом перечитывании, пока она
    /// открыта: аренда истекает по часам, а не по событию базы, и «сколько осталось» обязан
    /// уменьшаться на экране без чужой записи.
    pub holdings: Vec<crate::lease::Holding>,
    /// Курсор панели держателей. Отдельно от `state.row`: это другой список, и общий номер
    /// означал бы, что движение в одном двигает другой.
    pub holding_row: usize,
    /// История статусов открытого узла, по возрастанию времени (`tasq history`).
    ///
    /// Читается тем же `history::timeline`, что и команда: карточка отвечает на вопрос «почему
    /// задача сейчас здесь», а выводить это правило второй раз значило бы завести два ответа.
    pub history: Vec<crate::history::Transition>,
    /// Кандидаты «что дальше» с причиной выбора (`tasq next`).
    pub next: Vec<crate::edge::Candidate>,
    /// Курсор панели «что дальше».
    pub next_row: usize,
    /// Записи журнала проекта (`tasq log`), свежие первыми.
    pub log: Vec<crate::activity::Record>,
    /// Курсор журнала.
    pub log_row: usize,
    /// Отбор журнала по узлу под курсором доски.
    ///
    /// Отдельным флагом, а не фильтром в запросе: `activity::Filter` отбирает по сущности и
    /// действию, а не по узлу, и притворяться, что он умеет третье, значило бы соврать в
    /// декларации аргументов.
    pub log_by_node: bool,
    /// Сводка обзора: счётчики проекта и текущие находки.
    pub overview: Option<Overview>,
    /// Каталог шаблонов проекта (`template ls`).
    pub templates: Vec<crate::template::Template>,
    /// Курсор каталога шаблонов.
    pub template_row: usize,
    /// Имя шаблона, который сейчас разворачивается: `Some` — форма заполняет ЕГО переменные.
    ///
    /// Отдельное поле, а не признак в режиме: форма у шаблона и форма создания выглядят
    /// одинаково, но отправка делает разное, и решать это по «есть поля» значило бы угадывать.
    pub template: Option<String>,
    /// Родитель разворачивания — узел под курсором доски в момент выбора шаблона.
    ///
    /// Снимается ДО формы: в форме курсор уже принадлежит полям, и узел, под которым развернут
    /// шаблон, иначе пришлось бы восстанавливать после закрытия формы.
    pub template_parent: Option<String>,
    /// Форма открыта ради резерва ресурса, а не ради узла.
    ///
    /// Токен аренды снимается в момент открытия формы: к моменту отправки курсор может уже
    /// стоять на другом узле, а ресурс берётся на ТОЙ аренде, с которой человек начал.
    pub reserving: Option<String>,
    /// Экран, на который вернёт закрытие редактора: форма или запись. Хранится отдельно от
    /// `state.back_to`, потому что подтверждение отказа само занимает `back_to`.
    pub editor_return: Mode,
    /// Показывать ли предпросмотр вторым столбцом. На узком экране два столбца по сорок знаков
    /// бесполезны, поэтому там предпросмотр занимает весь экран и переключается `Ctrl+P`.
    pub editor_preview: bool,
    /// Размер области редактора (ширина, высота): его выставляет отрисовка, а читает буфер, чтобы
    /// прокрутка шла за курсором. `Cell`, потому что кадр получает `&App`.
    pub editor_view: std::cell::Cell<(u16, u16)>,
    /// Родитель для формы создания: `None` — корневой эпик (`a`), `Some` — вставка рядом (`Insert`).
    ///
    /// Живёт в `App`, а не в модели: модель не знает адресов, а форма показывает родителя в
    /// заголовке, чтобы человек видел, куда вставляет.
    pub form_parent: Option<String>,
    /// Вид узла по адресу: от него зависит, какие статусы матрица разрешает (эпик не бывает
    /// `todo`, задача не бывает `planned`). Читается вместе с доской одним запросом.
    pub kinds: HashMap<String, crate::status::Kind>,
    /// Токены аренды по адресам узлов: без них `release` ответит `NOT_YOUR_ATTEMPT`.
    ///
    /// Живут в памяти и теряются при выходе — что честно: аренда всё равно истечёт, и узел
    /// освободится сам. Хранить токены в базе значило бы сделать экран единственным, кто может
    /// отпустить взятую им работу.
    pub tokens: HashMap<String, String>,
    /// Что показывать: скрыть выполненное и/или показать архив. Живёт на экране и
    /// переключается клавишами — те же два режима, что у `ls -n` и `ls -a`.
    pub board_filter: overview::BoardFilter,
    /// Счётчики сторожа за базой: сколько раз спрашивали `data_version`, сколько раз он увидел
    /// изменение и сколько было полных чтений доски.
    ///
    /// Отдаются в `--once` и в тестах: приёмка эпика — число, а не ощущение, и без счётчиков
    /// «стало легче» снова осталось бы на слово.
    pub stats: crate::watch::Stats,
    /// Последний клик по доске: ЧТО нажали (колонка и строка доски) и когда.
    ///
    /// Хранится узел, а не клетка экрана: рука между двумя нажатиями сдвигается на клетку-две, и
    /// сравнение клеток отбрасывало бы половину живых двойных кликов. После прокрутки под тем же
    /// местом оказывается другой узел, поэтому случайного открытия не будет: сравнение идёт по
    /// тому, что нажали, а не по тому, где стоял указатель.
    last_click: Option<(usize, usize, std::time::Instant)>,
    /// Полоса, которую сейчас тянут: зажатие началось на ней и ещё не отпущено.
    ///
    /// Хранится вместе с её пределами, а не пересчитывается на каждом движении: пределы знает
    /// только кадр, а кадр во время перетаскивания перерисовывается — и «пересчитать по новой
    /// карте» значило бы, что полоса уезжает из-под пальца.
    drag: Option<super::hits::Bar>,
    /// Окно поставлено мышью, и подтягивать его за курсором в этот раз не нужно.
    ///
    /// `follow_cursor` держит запас между курсором и краем: после полосы он возвращал окно назад,
    /// и полоса не двигалась вовсе. Флаг снимается в `step` сразу после решения.
    window_placed_by_hand: bool,
}

impl App {
    /// Собирает экран вокруг уже прочитанной доски.
    ///
    /// Число строк по колонкам берётся из доски, а не из `state.rows`: это одно и то же число, и
    /// второй его экземпляр неизбежно разошёлся бы с первым — ровно та ошибка, из-за которой
    /// `--json` и таблица когда-то показывали разные списки.
    pub fn new(board: overview::Board) -> Self {
        let rows = board
            .columns
            .iter()
            .map(|column| column.rows.len())
            .collect();
        Self {
            board,
            state: State::new(rows),
            message: None,
            level: Level::default(),
            session: String::new(),
            projects: Vec::new(),
            project: None,
            theme: crate::tui::theme::Theme::default(),
            hits: super::hits::Hits::default(),
            last_click: None,
            drag: None,
            window_placed_by_hand: false,
            shown: None,
            detail: String::new(),
            context: Vec::new(),
            comments: Vec::new(),
            meta: CardMeta::default(),
            editor: None,
            editor_field: None,
            editor_original: String::new(),
            editor_comment: None,
            blockers: Vec::new(),
            blocks: Vec::new(),
            transitive: Vec::new(),
            link_from: None,
            move_preview: None,
            move_to: None,
            holdings: Vec::new(),
            holding_row: 0,
            history: Vec::new(),
            next: Vec::new(),
            next_row: 0,
            log: Vec::new(),
            log_row: 0,
            log_by_node: false,
            overview: None,
            templates: Vec::new(),
            template_row: 0,
            template: None,
            template_parent: None,
            reserving: None,
            editor_return: Mode::Board,
            editor_preview: true,
            editor_view: std::cell::Cell::new((0, 0)),
            form_parent: None,
            kinds: HashMap::new(),
            tokens: HashMap::new(),
            board_filter: overview::BoardFilter::default(),
            delta: None,
            reads: crate::watch::Reads::default(),
            stats: crate::watch::Stats::default(),
        }
    }

    /// То же, но с готовым идентификатором сессии: тест не должен зависеть от окружения.
    pub fn with_session(board: overview::Board, session: impl Into<String>) -> Self {
        let mut app = Self::new(board);
        app.session = session.into();
        app
    }

    /// Экран с панелью проектов: доска активного проекта и список всех остальных.
    pub fn with_projects(
        board: overview::Board,
        session: impl Into<String>,
        projects: Vec<crate::project::Summary>,
        active: usize,
        project: crate::project::Project,
    ) -> Self {
        let mut app = Self::new(board);
        app.session = session.into();
        app.state.projects = projects.len();
        app.state.active = active;
        app.projects = projects;
        app.project = Some(project);
        app
    }

    /// Переключает доску на проект с этим номером и перечитывает её.
    ///
    /// Перечитывание обязательно и немедленное: показать чужую доску со старыми счётчиками значит
    /// выдать данные одного проекта за другой — ровно та ошибка, из-за которой проект и перестал
    /// быть «текущим каталогом» в CLI.
    pub fn switch_project(
        &mut self,
        conn: &rusqlite::Connection,
        index: usize,
    ) -> crate::Result<()> {
        let Some(summary) = self.projects.get(index) else {
            return Ok(());
        };
        let key = summary.key.clone();
        let project = crate::project::select(conn, Some(&key))?;
        self.state.active = index;
        // Курсор сбрасывается: в другом проекте те же координаты — другой узел, и «оставить как
        // было» значило бы показать курсор на случайной строке чужой доски.
        self.state.column = 0;
        self.state.row = 0;
        self.tokens.clear();
        self.project = Some(project.clone());
        self.state.rows = Vec::new();
        self.refresh(conn, &project)
    }

    /// Перечитывает активный проект: то же, что `refresh`, но проект берётся у экрана.
    ///
    /// Экран без загруженного проекта (собранный тестом вокруг доски) перечитывать нечего, и это
    /// не ошибка: `--once` рисует кадр один раз, без цикла.
    pub fn refresh_active(&mut self, conn: &rusqlite::Connection) -> crate::Result<()> {
        let Some(project) = self.project.clone() else {
            return Ok(());
        };
        self.refresh(conn, &project)
    }

    /// Ключ активного проекта — для шапки и для `--once`.
    pub fn project_key(&self) -> &str {
        self.projects
            .get(self.state.active)
            .map(|summary| summary.key.as_str())
            .unwrap_or(&self.board.project)
    }

    /// Перечитывает доску и подтягивает курсор в её новые границы.
    ///
    /// Перечитывание — отдельное действие, а не побочный эффект отрисовки: экран показывает то,
    /// что прочитано, и человек видит, когда данные обновились, а когда нет.
    ///
    /// Полное чтение заодно заводит состояние для дальнейших обновлений по изменениям: читать
    /// базу дважды (один раз «доску», другой — «узлы для дельты») значило бы платить за одно и
    /// то же дважды.
    pub fn refresh(
        &mut self,
        conn: &rusqlite::Connection,
        project: &crate::project::Project,
    ) -> crate::Result<()> {
        self.reads.full += 1;
        let state = overview::BoardState::full(conn, project, self.board_filter.clone())?;
        let board = state.board().clone();
        self.delta = Some(state);
        self.adopt(conn, project, board)
    }

    /// Обновляет доску по изменениям, не перечитывая её целиком.
    ///
    /// Это путь для чужой записи: соседний агент закрыл узел, а экран обязан показать это без
    /// полного чтения. Перечитываются затронутые узлы и их предки; если сменился проект или
    /// фильтр, честнее прочитать всё — и это делает [`overview::BoardState::refresh`] сам.
    ///
    /// Своё действие человека сюда не идёт: после него экран перечитывает доску целиком, потому
    /// что там меняются вещи, о которых журнал молчит (курсор, панели, «что показано»), и
    /// доказывать, что дельта их учла, дороже, чем прочитать.
    pub fn refresh_delta(
        &mut self,
        conn: &rusqlite::Connection,
        project: &crate::project::Project,
    ) -> crate::Result<overview::Refresh> {
        let Some(mut state) = self.delta.take() else {
            self.refresh(conn, project)?;
            return Ok(overview::Refresh::Full);
        };
        let outcome = state.refresh(conn, project, self.board_filter.clone())?;
        match outcome {
            // Ничего не изменилось: доска и курсор остаются как были.
            overview::Refresh::Nothing => {
                self.delta = Some(state);
                return Ok(outcome);
            }
            overview::Refresh::Delta { .. } => self.reads.delta += 1,
            overview::Refresh::Full => self.reads.full += 1,
        }
        let board = state.board().clone();
        self.delta = Some(state);
        self.adopt(conn, project, board)?;
        Ok(outcome)
    }

    /// Ставит новую доску и подтягивает к ней курсор, панели и боковую панель.
    ///
    /// Общий путь для полного чтения и для обновления по изменениям: курсор обязан вести себя
    /// одинаково в обоих случаях, а два экземпляра этого кода разошлись бы ровно на «после
    /// обновления курсор прыгнул на соседа».
    fn adopt(
        &mut self,
        conn: &rusqlite::Connection,
        project: &crate::project::Project,
        board: overview::Board,
    ) -> crate::Result<()> {
        // Узел под курсором запоминается ДО перечитывания и возвращается ПОСЛЕ: колонки
        // пересобираются по статусам, и узел, взятый в работу, переезжает из `todo` в
        // `in_progress`. Курсор на прежних координатах оказался бы на соседе — а следующий `r`
        // отпустил бы не тот узел (в живом прогоне это и вышло: `NOT_YOUR_ATTEMPT` на верном
        // нажатии).
        let keep = self.selected().map(|row| row.dot_id.clone());
        self.board = board;
        self.state.rows = self
            .board
            .columns
            .iter()
            .map(|column| column.rows.len())
            .collect();
        self.load_kinds(conn, project)?;
        // Курсор после перечитывания может оказаться за концом колонки: узлы закрывают, колонки
        // исчезают. Без подтягивания `Enter` открыл бы пустоту.
        if self.state.column >= self.state.rows.len() {
            self.state.column = self.state.rows.len().saturating_sub(1);
        }
        let here = self.state.rows_here();
        self.state.row = if here == 0 {
            0
        } else {
            self.state.row.min(here - 1)
        };
        // Узел нашёлся — курсор идёт за ним; не нашёлся (закрыт, отфильтрован) — остаётся
        // подтянутым к границам колонки.
        if let Some(reference) = keep {
            self.select_by_id(&reference);
        }
        self.reload_card(conn, project)?;
        Ok(())
    }

    /// Перечитывает виды узлов проекта.
    ///
    /// Запрос живёт в библиотеке (`node::kind_map`), а не здесь: экран обязан получать данные тем
    /// же путём, что CLI и MCP, иначе трактовка одного поля разойдётся по поверхностям. Полем в
    /// `BoardRow` это не сделано намеренно: доска — публичный формат `tasq board --json`.
    pub fn load_kinds(
        &mut self,
        conn: &rusqlite::Connection,
        project: &crate::project::Project,
    ) -> crate::Result<()> {
        self.kinds = crate::node::kind_map(conn, project)?;
        Ok(())
    }

    /// Читает содержимое карточки для узла под курсором.
    ///
    /// Три запроса на кадр, а не один сводный: цепочка, заметки и комментарии живут в разных
    /// модулях библиотеки (`overview::context` и `comment::list`), и собирать их
    /// одним SQL значило бы завести в интерфейсе второе правило о том, что считается контекстом.
    ///
    /// `pub`, потому что это часть контракта экрана, а не внутренняя подробность: главный цикл
    /// зовёт её после каждого кадра (`refresh_active`), и тест, проверяющий действие карточки,
    /// обязан начать с того же состояния, что и человек за экраном.
    pub fn reload_card(
        &mut self,
        conn: &rusqlite::Connection,
        project: &crate::project::Project,
    ) -> crate::Result<()> {
        self.context.clear();
        self.comments.clear();
        self.detail.clear();
        self.blockers.clear();
        self.blocks.clear();
        self.transitive.clear();
        self.history.clear();
        let reference = self.selected().map(|row| row.dot_id.clone());
        // Другой узел — текст начинается сверху. Проверка по «показанному» узлу, а не по факту
        // перечитывания: доска перечитывается на каждом тике (раз в четверть секунды), и сброс по
        // нему означал бы, что прокрутить панель невозможно вовсе.
        if self.shown != reference {
            self.state.card_scroll = 0;
            self.state.detail_scroll = 0;
            self.state.table_hscroll.clear();
            self.shown = reference.clone();
        }
        let Some(reference) = reference else {
            return Ok(());
        };
        // Описание — отдельным чтением: доска его не отдаёт, а панель под канбаном без него
        // показывает то же, что и колонка, то есть ничего нового.
        self.meta = CardMeta::default();
        // Вместе с удалёнными: карточка — единственное место, где удалённый узел можно вернуть,
        // и «узел не найден» на нём самом было бы неправдой.
        if let Ok(node) = crate::node::resolve_including_deleted(conn, project, &reference) {
            self.detail = node.description.unwrap_or_default();
            self.meta = CardMeta {
                created_at: node.created_at,
                updated_at: node.updated_at,
                worktree: node.worktree,
                commented_at: None,
                deleted: node.deleted_at.is_some(),
                lease_expires_at: node.lease_expires_at.clone(),
            };
            // История — тем же чтением, что `tasq history`: таблица переходов, а не журнал.
            // Ошибка здесь так же не должна ломать карточку, как и ошибка контекста.
            self.history = crate::history::timeline(conn, node.id).unwrap_or_default();
        }
        // Ошибка чтения панели не должна ломать доску: панель — удобство, а доска — работа.
        if let Ok(chain) = crate::overview::context(conn, project, &reference) {
            for entry in chain {
                self.context
                    .push(format!("{} {}", entry.dot_id, entry.title));
            }
        }
        // Зависимости. Прямые блокеры нумеруются — по ним снимается ребро; транзитивные идут
        // отдельным списком без номеров: снять ребро через два узла нельзя, там нет одного ребра.
        if let Ok(graph) = crate::edge::graph(conn, project, &reference, crate::edge::GRAPH_DEPTH) {
            for neighbour in &graph.blocked_by {
                self.blockers.push((
                    neighbour.dot_id.clone(),
                    format!("{} {}", neighbour.dot_id, neighbour.title),
                ));
            }
            for neighbour in &graph.blocks {
                self.blocks
                    .push(format!("{} {}", neighbour.dot_id, neighbour.title));
            }
            for neighbour in &graph.transitive_blockers {
                // Прямые уже названы выше: повторять их в «через» значило бы показать один узел
                // дважды и предложить снять несуществующее прямое ребро.
                if graph
                    .blocked_by
                    .iter()
                    .any(|direct| direct.dot_id == neighbour.dot_id)
                {
                    continue;
                }
                self.transitive.push(format!(
                    "{} {} (через {})",
                    neighbour.dot_id, neighbour.title, neighbour.distance
                ));
            }
        }
        // Удалённые читаются вместе с живыми: их всего пять в окне показа, и удалённый почти
        // всегда тот, что удалили только что. Скрывать его значило бы требовать CLI для возврата —
        // ровно та дыра, ради которой задача и заведена.
        if let Ok(comments) = crate::comment::list(conn, project, &reference, true) {
            // Комментарии идут от старых к новым в исходном списке, а карточка показывает
            // последние пять; дата «последнего» берётся ДО усечения: если в узле двадцать
            // комментариев, самый свежий всё равно последний.
            // Удалённый комментарий датой не считается: строку «комментарий …» карточка ставит
            // ради реплики, которую человек может прочитать, а удалённой реплики там нет.
            if let Some(last) = comments.iter().rev().find(|c| !c.is_deleted)
                && last.created_at > self.meta.updated_at
            {
                self.meta.commented_at = Some(last.created_at.clone());
            }
            // Номера идут по порядку показа: 1 — последний написанный. Пять последних — столько же,
            // сколько цифр на клавиатуре без риска спутать: дальше начинается «1» и «10».
            for (index, comment) in comments.into_iter().rev().take(5).enumerate() {
                self.comments.push(Comment {
                    id: comment.id,
                    number: Some(index + 1),
                    author: comment.author.unwrap_or_else(|| "-".to_string()),
                    text: comment.content,
                    created_at: comment.created_at,
                    edited_at: comment.edited_at,
                    deleted: comment.is_deleted,
                });
            }
        }
        Ok(())
    }

    /// Открывает многострочный редактор для текущего поля формы.
    ///
    /// Редактор есть только у полей, которые пишут разметку: описание узла и текст записи. Ставить
    /// его на название, приоритет и срок значило бы предложить многострочность там, где её нет в
    /// схеме, — и человек сохранил бы перевод строки в поле, которое его не примет.
    pub fn open_editor(&mut self) {
        let label = self
            .state
            .fields
            .get(self.state.field)
            .map(|field| field.label.to_string());
        let Some(label) = label else {
            self.fail("поле не выбрано");
            return;
        };
        if !matches!(label.as_str(), "описание" | "текст") {
            self.fail("многострочный редактор — для описания и текста");
            return;
        }
        let value = self.field(&label).unwrap_or_default().to_string();
        self.editor = Some(super::editor::Buffer::from_text(&value));
        self.editor_field = Some(label);
        self.editor_comment = None;
        self.editor_original = value;
        self.editor_preview = true;
        self.editor_return = self.state.mode;
        self.state.mode = Mode::Editor;
    }

    /// Открывает комментарий под номером в редакторе.
    ///
    /// Тот же экран, что и у описания: две разметки — это две разные привычки правки, и человек,
    /// научившийся одной, не должен переучиваться ради комментария.
    pub fn open_comment_editor(&mut self, index: usize) {
        let Some(comment) = self.comments.get(index) else {
            self.fail(format!("комментария №{} нет в карточке", index + 1));
            return;
        };
        let (id, text) = (comment.id, comment.text.clone());
        self.editor = Some(super::editor::Buffer::from_text(&text));
        self.editor_field = Some("комментарий".to_string());
        self.editor_comment = Some(id);
        self.editor_original = text;
        self.editor_preview = true;
        self.editor_return = self.state.mode;
        self.state.mode = Mode::Editor;
    }

    /// Удаляет комментарий под номером: мягко, как и в CLI, но с подтверждением.
    ///
    /// Мягкое удаление не значит тайное: след остаётся у всех, кто текст читал, — поэтому вопрос
    /// обязателен, а не «удаление всё равно обратимо». Обратимость видна в карточке: удалённый
    /// остаётся в окне с пометкой, и его номер возвращает текст.
    fn delete_comment(
        &mut self,
        conn: &mut rusqlite::Connection,
        project: &crate::project::Project,
        index: usize,
    ) {
        let Some(comment) = self.comments.get(index) else {
            self.fail(format!("комментария №{} нет в карточке", index + 1));
            return;
        };
        let (id, number) = (comment.id, index + 1);
        match crate::comment::delete(conn, project, id, "-", None) {
            Ok(_) => {
                self.state.card_action = model::CardAction::Edit;
                self.say(format!(
                    "комментарий {number} удалён — цифра {number} вернёт его"
                ));
                let _ = self.reload_card(conn, project);
            }
            Err(err) => self.fail(describe(&err)),
        }
    }

    /// Возвращает удалённый комментарий — без вопроса: это отмена удаления, а не потеря.
    fn restore_comment(
        &mut self,
        conn: &mut rusqlite::Connection,
        project: &crate::project::Project,
        index: usize,
    ) {
        let Some(comment) = self.comments.get(index) else {
            self.fail(format!("комментария №{} нет в карточке", index + 1));
            return;
        };
        let (id, number) = (comment.id, index + 1);
        match crate::comment::restore(conn, project, id, "-") {
            Ok(_) => {
                self.state.card_action = model::CardAction::Edit;
                self.say(format!("комментарий {number} восстановлен"));
                let _ = self.reload_card(conn, project);
            }
            Err(err) => self.fail(describe(&err)),
        }
    }

    /// Сколько строк нумерует карточка прямо сейчас — по взведённому действию.
    ///
    /// У комментариев и у зависимостей свои списки, и цифра называет строку того, который в работе.
    fn numbers_here(&self) -> usize {
        match self.state.card_action {
            model::CardAction::Unlink => self.blockers.len(),
            _ => self.comments.len(),
        }
    }

    /// Снимает зависимость под номером: узел перестаёт ждать названный.
    fn unlink_blocker(
        &mut self,
        conn: &mut rusqlite::Connection,
        project: &crate::project::Project,
        index: usize,
    ) {
        let Some((blocker, _)) = self.blockers.get(index).cloned() else {
            self.fail(format!("зависимости №{} в карточке нет", index + 1));
            return;
        };
        let Some(from) = self.shown.clone() else {
            self.fail("карточка не открыта");
            return;
        };
        match crate::edge::unlink(
            conn,
            project,
            &from,
            &blocker,
            crate::edge::Kind::Blocks,
            "-",
        ) {
            Ok(true) => {
                self.state.card_action = model::CardAction::Edit;
                self.say(format!("{from} больше не ждёт {blocker}"));
                let _ = self.reload_card(conn, project);
            }
            // `false` — ребра не было. Говорим прямо: молчаливое «готово» на несделанное
            // читается как «снял», и человек ищет, почему узел всё ещё заблокирован.
            Ok(false) => {
                self.state.card_action = model::CardAction::Edit;
                self.say(format!("{from} и так не ждал {blocker}"));
                let _ = self.reload_card(conn, project);
            }
            Err(err) => self.fail(describe(&err)),
        }
    }

    /// Создаёт зависимость `from` ждёт `to` — из поиска, открытого клавишей `l`.
    fn link_blocker(
        &mut self,
        conn: &mut rusqlite::Connection,
        project: &crate::project::Project,
        to: &str,
    ) {
        let Some(from) = self.link_from.clone() else {
            self.fail("не назван узел, которому ставится зависимость");
            return;
        };
        match crate::edge::link(conn, project, &from, to, crate::edge::Kind::Blocks, "-") {
            Ok(_) => {
                self.say(format!("{from} теперь ждёт {to}"));
                let _ = self.reload_card(conn, project);
            }
            // Цикл и ребро внутри одной ветки отказывает сама библиотека — тем же кодом, что CLI.
            // Второй проверки в экране нет намеренно: разошедшиеся правила допустили бы то, что
            // запрещает база.
            Err(err) => self.fail(describe(&err)),
        }
    }

    /// Открывает панель фильтров: поля заполнены тем, что действует сейчас.
    ///
    /// Показывать пустые поля значило бы заставлять человека вспоминать, включён ли фильтр; а
    /// снять его он мог бы только догадкой «а что если стереть». Пустое поле здесь и значит
    /// «фильтра нет» — это соглашение то же, что у `ls`: пустое значение не задаёт условие.
    fn open_filter(&mut self) {
        let filter = &self.board_filter;
        self.state.fields = vec![
            model::Field {
                label: "исполнитель".to_string(),
                value: filter.assignee.clone().unwrap_or_default(),
            },
            model::Field {
                label: "метка".to_string(),
                value: filter.tag.clone().unwrap_or_default(),
            },
            model::Field {
                label: "статус".to_string(),
                value: filter.status.clone().unwrap_or_default(),
            },
            model::Field {
                label: "поддерево".to_string(),
                value: filter.parent.clone().unwrap_or_default(),
            },
            model::Field {
                label: "только просроченные".to_string(),
                value: if filter.overdue {
                    "да".to_string()
                } else {
                    String::new()
                },
            },
        ];
        self.state.field = 0;
        self.state.mode = Mode::Filter;
    }

    /// Применяет введённые поля к фильтру доски и перечитывает её.
    ///
    /// Значение проверяется до перечитывания: неизвестный статус и несуществующий адрес дают
    /// пустую доску, которая читается как «таких узлов нет». Отказ называет поле — как в CLI.
    fn apply_filter(
        &mut self,
        conn: &mut rusqlite::Connection,
        project: &crate::project::Project,
    ) -> crate::Result<&'static str> {
        let field = |index: usize| -> Option<String> {
            self.state
                .fields
                .get(index)
                .map(|field| field.value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        let status = field(2);
        if let Some(status) = &status
            && crate::status::Status::parse(status).is_none()
        {
            return Err(crate::error::Error::InvalidValue {
                field: "status".to_string(),
                value: status.clone(),
            });
        }
        if let Some(parent) = &field(3)
            && !crate::node::address_exists(conn, parent)?
        {
            return Err(crate::error::Error::NodeNotFound(parent.clone()));
        }

        self.board_filter.assignee = field(0);
        self.board_filter.tag = field(1);
        self.board_filter.status = status;
        self.board_filter.parent = field(3);
        // Поле «только просроченные» — не текст, а выключатель: любое введённое значение, кроме
        // явного «нет»/«0», включает фильтр. Так панель не требует запоминать слово «да».
        self.board_filter.overdue =
            field(4).is_some_and(|value| !matches!(value.as_str(), "нет" | "no" | "0" | "-"));

        self.state.mode = Mode::Board;
        self.state.fields.clear();
        let note = describe_filter(&self.board_filter);
        self.reload_now(conn, project);
        Ok(note)
    }

    /// Перечитывает доску сразу, без сообщения: сообщение уже названо вызывающим.
    fn reload_now(&mut self, conn: &mut rusqlite::Connection, project: &crate::project::Project) {
        if let Err(err) = self.refresh(conn, project) {
            self.fail(describe(&err));
        }
    }

    /// Считает предпросмотр переноса и спрашивает подтверждение.
    ///
    /// Предпросмотр берётся у библиотеки, а не считается здесь: обещанный адрес обязан совпасть с
    /// тем, что запишет перенос, иначе подпись врёт. Отказ (перенос в себя, в потомка, слишком
    /// глубоко) приходит оттуда же и называется словами — до вопроса, а не после «y».
    fn prepare_move(
        &mut self,
        conn: &rusqlite::Connection,
        project: &crate::project::Project,
        to: &str,
    ) {
        let Some(from) = self.link_from.clone() else {
            self.state.mode = Mode::Node;
            self.fail("не назван узел, который переносим");
            return;
        };
        match crate::node::move_preview(conn, project, &from, Some(to)) {
            Ok(preview) => {
                let children = preview.nodes.saturating_sub(1);
                let tail = if children == 0 {
                    String::new()
                } else {
                    format!(" и ещё {children} под ним")
                };
                self.move_preview = Some(format!(
                    "{} -> {}{tail}",
                    preview.previous_dot_id, preview.dot_id
                ));
                self.move_to = Some(to.to_string());
                self.state.back_to = Some(Mode::Node);
                self.state.pending = Some(Intent::ApplyMove);
                self.state.mode = Mode::Confirm;
            }
            Err(err) => {
                self.state.mode = Mode::Node;
                self.fail(describe(&err));
            }
        }
    }

    /// Выполняет подтверждённый перенос и переводит курсор на узел по НОВОМУ адресу.
    ///
    /// Курсор ставится по адресу, а не по позиции: перенос меняет место в дереве, и «та же строка»
    /// после него — уже другой узел. Найти его по старому адресу тоже нельзя, его больше нет.
    fn apply_move(&mut self, conn: &mut rusqlite::Connection, project: &crate::project::Project) {
        let (Some(from), Some(to)) = (self.link_from.clone(), self.move_to.clone()) else {
            self.fail("перенос не подготовлен: выбери родителя клавишей p");
            return;
        };
        let preview = self.move_preview.clone().unwrap_or_default();
        match crate::node::move_node(conn, project, &from, Some(&to), false) {
            Ok(moved) => {
                let new_dot = moved.dot_id.clone();
                self.say(format!("перенесён: {preview}"));
                if let Err(err) = self.refresh(&*conn, project) {
                    self.fail(describe(&err));
                } else {
                    self.select_by_id(&new_dot);
                    self.reload_card(conn, project).ok();
                }
            }
            Err(err) => self.fail(describe(&err)),
        }
        self.link_from = None;
        self.move_to = None;
        self.move_preview = None;
    }

    /// Клавиша внутри редактора: буфер разбирает её сам, экран только исполняет исход.
    fn editor_key(
        &mut self,
        key: Key,
        conn: &mut rusqlite::Connection,
        project: &crate::project::Project,
    ) {
        // Ctrl+P переключает предпросмотр и до буфера не доходит: это вид экрана, а не текст.
        if key == Key::Ctrl('p') {
            self.editor_preview = !self.editor_preview;
            return;
        }
        let (width, height) = self.editor_view.get();
        let Some(buffer) = self.editor.as_mut() else {
            return;
        };
        buffer.set_page(usize::from(height).max(1));
        match buffer.press(key) {
            super::editor::Outcome::Continue => {
                buffer.follow(usize::from(height).max(1), usize::from(width).max(1));
            }
            super::editor::Outcome::Accept => {
                let text = buffer.text();
                // Разметка проверяется, но НЕ запирает запись: замечание — уведомление, а не гейт.
                // Текст задачи — содержимое, а не конфигурация, и вопрос «точно сохранить?» на
                // каждой незакрытой кавычке превращает линтер в помеху, которую обходят.
                //
                // Ключи проектов нужны, чтобы имена стандартов в тексте не считались адресами,
                // а `address_exists` ищет по всей базе, не только в текущем проекте.
                let keys = crate::project::keys(conn).unwrap_or_default();
                let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
                let exists = |dot: &str| crate::node::address_exists(conn, dot).unwrap_or(false);
                let findings = crate::lint::lint(&text, &key_refs, Some(&exists));
                self.save_editor_text(conn, project);
                // Сообщение о замечаниях ставится ПОСЛЕ записи и только если она прошла: иначе
                // оно перекрыло бы отказ («пустой комментарий не сохраняется»), и человек читал бы
                // про кавычки там, где ему сказали про пустой текст.
                if !findings.is_empty() && self.editor.is_none() {
                    let first = findings
                        .first()
                        .map(|finding| {
                            format!(
                                "строка {}: {}: {}",
                                finding.line, finding.rule, finding.message
                            )
                        })
                        .unwrap_or_default();
                    self.info(format!(
                        "сохранено; замечаний к разметке: {} ({first})",
                        findings.len()
                    ));
                }
            }
            super::editor::Outcome::Cancel => {
                // Esc без правок закрывает сразу: спрашивать «точно?» там, где терять нечего, —
                // лишний шаг. Изменённый текст отбивается вопросом, иначе случайный Esc стоил бы
                // абзаца работы.
                let changed = self
                    .editor
                    .as_ref()
                    .map(|buffer| buffer.text() != self.editor_original)
                    .unwrap_or(false);
                if changed {
                    self.state.back_to = Some(Mode::Editor);
                    self.state.pending = Some(Intent::EditorDiscard);
                    self.state.mode = Mode::Confirm;
                } else {
                    self.close_editor(None);
                }
            }
        }
    }

    /// Записывает текст редактора туда, откуда он открыт: в поле формы или в комментарий.
    ///
    /// Отдельным методом, потому что путей к записи два — обычный `Ctrl+S` и подтверждённый после
    /// замечаний линтера, — и второй не должен повторять разбор «куда писать».
    fn save_editor_text(
        &mut self,
        conn: &mut rusqlite::Connection,
        project: &crate::project::Project,
    ) {
        let Some(text) = self.editor.as_ref().map(|buffer| buffer.text()) else {
            return;
        };
        // Правка комментария пишется в базу сразу: у неё нет «поля формы», которое надо заполнить,
        // и откладывать запись до Enter формы значило бы держать правку в памяти экрана, где её
        // никто не видит.
        if let Some(id) = self.editor_comment {
            if text.trim().is_empty() {
                self.fail("пустой комментарий не сохраняется: удалять надо отдельно");
                return;
            }
            match crate::comment::edit(conn, project, id, text.trim_end(), "tui") {
                Ok(_) => self.close_editor(Some("комментарий".to_string())),
                Err(err) => self.fail(describe(&err)),
            }
            return;
        }
        let label = self.editor_field.clone().unwrap_or_default();
        if let Some(field) = self
            .state
            .fields
            .iter_mut()
            .find(|field| field.label == label)
        {
            field.value = text;
        }
        self.close_editor(Some(label));
    }

    /// Закрывает редактор. `saved` — название поля, куда вернулся текст, или `None` при отмене.
    fn close_editor(&mut self, saved: Option<String>) {
        self.editor = None;
        self.editor_field = None;
        self.editor_comment = None;
        self.state.mode = self.editor_return;
        match saved {
            Some(label) => self.info(format!("{label}: текст записан, Enter — сохранить")),
            None => self.info("ввод отменён, поле не изменилось"),
        }
    }

    /// Следующая тема по кругу и запоминание выбора в строке состояния.
    pub fn next_theme(&mut self) {
        self.theme = self.theme.next();
        let name = self.theme.name;
        self.info(format!("тема: {name}"));
    }

    /// Открывает форму создания узла.
    ///
    /// Поля фиксированы и идут в порядке, в котором человек о них думает: название, описание,
    /// приоритет, срок, оценка. Остальные поля `tasq add` (вес, ветка) в форме не нужны: их
    /// ставят скриптом или один раз, а не при создании на ходу.
    ///
    /// Оценка в форме есть потому, что без неё задача, заведённая на экране, не берётся в
    /// работу: гейт стоит на захвате (`ESTIMATE_REQUIRED`), и создавать узел, который нельзя
    /// начать, экран не должен.
    pub fn open_create(&mut self) {
        self.state.fields = vec![
            model::Field {
                label: "название".to_string(),
                value: String::new(),
            },
            model::Field {
                label: "описание".to_string(),
                value: String::new(),
            },
            model::Field {
                label: "приоритет".to_string(),
                value: "medium".to_string(),
            },
            model::Field {
                label: "срок".to_string(),
                value: String::new(),
            },
            model::Field {
                label: "оценка, ч".to_string(),
                value: String::new(),
            },
        ];
        self.state.field = 0;
        self.state.editing = None;
        self.state.mode = Mode::Form;
    }

    /// Открывает форму вставки узла рядом с выбранным.
    ///
    /// Родитель берётся у самого узла под курсором: на эпике вставляется задача в него, на задаче —
    /// сосед (в того же родителя). До этого форма создания всегда отдавала `parent: None`, то есть
    /// с экрана заводился только корневой эпик и ни одной задачи.
    ///
    /// Позиция в списке соседей не переставляется: новый узел встаёт последним. Порядок — отдельная
    /// операция (`node::reorder`), и делать её побочным эффектом создания значило бы менять то,
    /// чего человек не просил.
    pub fn open_insert(
        &mut self,
        conn: &rusqlite::Connection,
        project: &crate::project::Project,
    ) -> crate::Result<()> {
        let reference = self
            .selected()
            .map(|row| row.dot_id.clone())
            .ok_or_else(|| crate::error::Error::InvalidValue {
                field: "родитель".to_string(),
                value: "под курсором нет узла".to_string(),
            })?;
        let node = crate::node::resolve(conn, project, &reference)?;
        // Родитель — сам узел для эпика, иначе его родитель: вставляем «в» контейнер и «рядом» с
        // работой, как это делает человек в дереве.
        let parent = match node.kind() {
            crate::status::Kind::Epic => Some(node.dot_id.clone()),
            _ => node
                .path
                .rsplit_once('.')
                .map(|(prefix, _)| project.dot_id(prefix))
                .or_else(|| Some(node.dot_id.clone())),
        };
        self.open_create();
        self.form_parent = parent;
        Ok(())
    }

    /// Открывает форму правки выбранного узла: значения берутся из базы, а не из доски.
    ///
    /// Из базы, потому что доска показывает не всё: описания в ней нет вовсе, а приоритет и срок
    /// есть. Форма, заполненная по доске, потеряла бы описание при сохранении.
    pub fn open_edit(
        &mut self,
        conn: &rusqlite::Connection,
        project: &crate::project::Project,
    ) -> crate::Result<()> {
        let Some(reference) = self.selected().map(|row| row.dot_id.clone()) else {
            self.fail("под курсором нет узла");
            return Ok(());
        };
        let node = crate::node::resolve(conn, project, &reference)?;
        self.state.fields = vec![
            model::Field {
                label: "название".to_string(),
                value: node.title.clone(),
            },
            model::Field {
                label: "описание".to_string(),
                value: node.description.clone().unwrap_or_default(),
            },
            model::Field {
                label: "приоритет".to_string(),
                value: node.priority.clone(),
            },
            model::Field {
                label: "срок".to_string(),
                value: node.due_date.clone().unwrap_or_default(),
            },
            model::Field {
                label: "оценка, ч".to_string(),
                // Число без хвоста «.0»: ноль — это ответ «не оценивали», и он должен читаться
                // как ноль, а не как дробь.
                value: node
                    .estimated_hours
                    .map(|hours| format!("{hours}"))
                    .unwrap_or_default(),
            },
            model::Field {
                label: "worktree".to_string(),
                value: node.worktree.clone().unwrap_or_default(),
            },
            // Исполнитель и метки — те же поля, что правит CLI (`set --assignee`, `--tags`).
            // Без них экран не умел бы того, что умеет команда, и «правка узла» была бы правдой
            // наполовину: карточка показывает исполнителя и метки, а поменять их негде.
            model::Field {
                label: "исполнитель".to_string(),
                value: node.assigned_to.clone().unwrap_or_default(),
            },
            model::Field {
                label: "метки".to_string(),
                // Через запятую, а не JSON: в поле ввода человек пишет список, и разбирать его
                // будет `submit` — так же, как в `set --tags a,b`.
                value: node.tags.join(", "),
            },
        ];
        self.state.field = 0;
        self.state.editing = Some(reference);
        self.state.mode = Mode::Form;
        Ok(())
    }

    /// Открывает ввод заметки или комментария к выбранному узлу.
    pub fn open_note(&mut self, kind: &str) {
        let Some(reference) = self.selected().map(|row| row.dot_id.clone()) else {
            self.fail("под курсором нет узла");
            return;
        };
        self.state.fields = vec![model::Field {
            label: "текст".to_string(),
            value: String::new(),
        }];
        self.state.field = 0;
        // Вид записи и адрес узла едут в одной строке: отдельного поля под вид не нужно, а
        // разбирать «адрес|вид» в двух местах — лишний способ ошибиться.
        self.state.editing = Some(format!("{kind}@{reference}"));
        self.state.mode = Mode::Note;
    }

    /// Значение поля формы по подписи.
    fn field(&self, label: &str) -> Option<&str> {
        self.state
            .fields
            .iter()
            .find(|field| field.label == label)
            .map(|field| field.value.as_str())
    }

    /// Вид узла под курсором (по умолчанию — задача: неизвестный вид не должен запрещать выбор).
    pub fn kind_here(&self) -> crate::status::Kind {
        self.selected()
            .and_then(|row| self.kinds.get(&row.dot_id).copied())
            .unwrap_or(crate::status::Kind::Task)
    }

    /// Ставит курсор на узел с этим адресом, если он ещё на доске.
    ///
    /// Нужно после каждого перечитывания: узел, взятый в работу, ПЕРЕЕЗЖАЕТ в другую колонку
    /// (`in_progress`), и курсор, оставленный «на тех же координатах», оказывается на соседнем
    /// узле. Дальше человек нажимает `r` — и отпускает не то, что взял, а соседа; в живом прогоне
    /// это выглядело как `NOT_YOUR_ATTEMPT` на верном нажатии.
    pub fn select_by_id(&mut self, dot_id: &str) -> bool {
        for (column_index, column) in self.board.columns.iter().enumerate() {
            if let Some(row_index) = column.rows.iter().position(|row| row.dot_id == dot_id) {
                self.state.column = column_index;
                self.state.row = row_index;
                return true;
            }
        }
        false
    }

    /// Возвращает экран в то место, где человек его оставил при перезапуске.
    ///
    /// Порядок важен: сначала фильтр (он меняет состав доски), потом перечитывание, потом курсор по
    /// АДРЕСУ узла, потом прокрутки. Обратный порядок поставил бы курсор на номер строки, которой в
    /// отфильтрованной доске уже нет, — и человек после обновления оказался бы на чужой задаче.
    pub fn restore(
        &mut self,
        conn: &rusqlite::Connection,
        state: &crate::runtime::ScreenState,
    ) -> crate::Result<()> {
        self.board_filter.hide_done = state.hide_done;
        self.board_filter.show_archived = state.show_archived;
        self.board_filter.branch = state.branch.clone();
        if state.view == "kanban" {
            self.state.view = model::View::Kanban;
        } else if state.view == "list" {
            self.state.view = model::View::List;
        }
        let Some(project) = self.project.clone() else {
            return Ok(());
        };
        self.refresh(conn, &project)?;
        if let Some(node) = &state.node {
            self.select_by_id(node);
        }
        self.state.list_scroll = state.list_scroll;
        self.state.card_scroll = state.card_scroll;
        self.state.detail_scroll = state.detail_scroll;
        self.state.column_scroll = state.column_scroll.clone();
        // Открытую карточку возвращаем только если узел действительно нашёлся: иначе карточка
        // показала бы пустоту, а `Esc` из неё — это лишнее движение вслепую.
        self.state.mode = if state.mode == "node" && self.selected().is_some() {
            model::Mode::Node
        } else {
            model::Mode::Board
        };
        Ok(())
    }

    /// Снимок того, что человек видит сейчас: его и отдаём новому процессу при перезапуске.
    ///
    /// Экраны с вводом (форма, поиск, подтверждение) снимаются как доска: восстанавливать
    /// полунабранную строку на новом процессе — значит делать вид, что ввод не прерывался.
    pub fn snapshot(&self) -> crate::runtime::ScreenState {
        let node = self.selected().map(|row| row.dot_id.clone());
        crate::runtime::ScreenState {
            project: self.project_key().to_string(),
            view: match self.state.view {
                model::View::List => "list".to_string(),
                model::View::Kanban => "kanban".to_string(),
            },
            mode: match self.state.mode {
                model::Mode::Node => "node".to_string(),
                _ => "board".to_string(),
            },
            node,
            hide_done: self.board_filter.hide_done,
            show_archived: self.board_filter.show_archived,
            branch: self.board_filter.branch.clone(),
            theme: Some(self.theme.name.to_string()),
            list_scroll: self.state.list_scroll,
            card_scroll: self.state.card_scroll,
            detail_scroll: self.state.detail_scroll,
            column_scroll: self.state.column_scroll.clone(),
            restarts: 0,
        }
    }

    /// Строка под курсором, если она есть.
    pub fn selected(&self) -> Option<&overview::BoardRow> {
        self.board
            .columns
            .get(self.state.column)?
            .rows
            .get(self.state.row)
    }

    /// Записи журнала, которые видно на экране: все или только по узлу под курсором.
    ///
    /// Отбор по узлу делается здесь, а не в SQL, потому что `activity::Filter` отбирает по
    /// сущности и действию. Имя узла берётся у доски, а не у карточки: журнал открывают с
    /// доски, и курсор там — единственное, что человек только что выбрал.
    pub fn log_rows(&self) -> Vec<&crate::activity::Record> {
        let node = self.selected().map(|row| row.dot_id.as_str());
        self.log
            .iter()
            .filter(|record| !self.log_by_node || record.dot_id.as_deref() == node)
            .collect()
    }

    /// Значение текущей колонки в терминах статуса.
    pub fn selected_status(&self) -> Option<&str> {
        self.board
            .columns
            .get(self.state.column)
            .map(|column| column.status.as_str())
    }

    /// Название проекта — для строки состояния и заголовка.
    pub fn project(&self) -> &str {
        &self.board.project
    }

    /// Применяет одно событие терминала и отвечает, что делать циклу.
    ///
    /// Отпускание и автоповтор клавиши нажатием НЕ считаются: иначе удержанный `j` уезжает на
    /// десяток строк, и это читается как дёрганый скролл. Ресайз окна — повод перерисовать,
    /// а не сообщение об ошибке.
    pub fn step(&mut self, event: Event) -> Outcome {
        let outcome = self.handle(event);
        // Окно двигается ПОСЛЕ того, как курсор сдвинулся, и только если сдвинулся: расчёт
        // «пора прокручивать» без изменения курсора — работа впустую на каждом кадре.
        if outcome == Outcome::Redraw {
            // Полоса прокрутки ставит окно туда, куда её потянули, и запас тут не указ: он
            // существует для движения курсором, а не для мыши.
            if std::mem::take(&mut self.window_placed_by_hand) {
                self.clamp_panels();
            } else {
                self.follow_cursor();
            }
        } else {
            self.window_placed_by_hand = false;
        }
        outcome
    }

    /// Разбор события без побочного действия «подтянуть окно за курсором».
    fn handle(&mut self, event: Event) -> Outcome {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Press => Outcome::Ignored,
            Event::Key(key) => match key_of(key) {
                // Панель проектов перехватывает движение: её `j`/`k` листают проекты, а не узлы.
                // Проверка стоит ПЕРЕД общей таблицей, иначе одно нажатие делало бы два дела.
                Some(key) if self.state.focus == model::Focus::Projects => {
                    match model::panel_intent(key) {
                        Some(intent) => self.state.apply(intent),
                        None => Outcome::Ignored,
                    }
                }
                Some(key) => match model::intent(self.state.mode, key) {
                    Some(intent) => {
                        // Прокрутка панели обрабатывается здесь, а не в модели: предел и шаг знает
                        // кадр (ширина панели, перенос строк, высота окна), а модель состояния
                        // кадра не видит и знать не должна.
                        if matches!(intent, Intent::ScrollLeft | Intent::ScrollRight) {
                            // Вбок двигается только карточка: у остальных панелей строки
                            // укладываются по ширине окна, и уезжать вбок там нечему.
                            if self.state.mode != model::Mode::Node {
                                return Outcome::Ignored;
                            }
                            return self.scroll_side(intent);
                        }
                        if matches!(
                            intent,
                            Intent::ScrollDown
                                | Intent::ScrollUp
                                | Intent::ScrollPageDown
                                | Intent::ScrollPageUp
                                | Intent::ScrollTop
                        ) {
                            let target = if self.state.mode == model::Mode::Node {
                                ScrollTarget::Card
                            } else if self.state.view == model::View::Kanban {
                                ScrollTarget::Detail
                            } else {
                                // В виде списка текстовых панелей нет: прокручивать нечего.
                                return Outcome::Ignored;
                            };
                            return self.scroll(target, intent);
                        }
                        if intent == Intent::ChangeStatus {
                            self.prepare_statuses();
                        }
                        // Панель держателей — свой список со своим курсором: `j`/`k` двигают ЕЁ
                        // строку, а не доску под ней. Перехват здесь, потому что модель на
                        // `MoveDown` двигает доску сама и до исполнения намерение не доходит.
                        if matches!(
                            self.state.mode,
                            model::Mode::Holdings
                                | model::Mode::Next
                                | model::Mode::Log
                                | model::Mode::Templates
                        ) && matches!(
                            intent,
                            Intent::MoveDown
                                | Intent::MoveUp
                                | Intent::Open
                                | Intent::Cancel
                                | Intent::Back
                        ) {
                            return Outcome::Act(intent);
                        }
                        // `r` на удалённом узле возвращает его. Перехват здесь, а не в `perform`:
                        // модель на `Release` открывает экран исхода, и до действия намерение не
                        // доходит — а отпускать у следа нечего, аренды у него нет. Удалённость
                        // знает строка доски, то есть экран, а не модель.
                        if intent == Intent::Release
                            && self.selected().is_some_and(|row| row.deleted)
                        {
                            return Outcome::Act(Intent::RestoreNode);
                        }
                        self.state.apply(intent)
                    }
                    None => Outcome::Ignored,
                },
                None => Outcome::Ignored,
            },
            Event::Resize(_, _) => Outcome::Redraw,
            Event::Mouse(mouse) => self.step_mouse(mouse),
            _ => Outcome::Ignored,
        }
    }

    /// Подтягивает прокрутку панелей к пределам, измеренным последним кадром.
    ///
    /// Нужна после ресайза и после смены узла: предел мог уменьшиться, а сохранённое смещение —
    /// остаться больше него, и панель показала бы пустоту вместо текста.
    pub fn clamp_panels(&mut self) {
        self.state.card_scroll = self.state.card_scroll.min(self.hits.card.max);
        // Вбок — тот же зажим: панель могла стать шире, и за краем таблицы уже ничего нет.
        for (index, wide) in self.hits.tables_wide.iter().enumerate() {
            if let Some(slot) = self.state.table_hscroll.get_mut(index) {
                *slot = (*slot).min(*wide);
            }
        }
        self.state
            .table_hscroll
            .truncate(self.hits.tables_wide.len());
        self.state.detail_scroll = self.state.detail_scroll.min(self.hits.detail.max);
        // Список и колонки тоже зажимаются пределом, но НЕ подтягиваются к курсору: после
        // перечитывания доска могла стать короче, и окно обязано остаться в её границах. Раньше
        // это делала отрисовка через `keep_visible`, и она же мешала доехать до конца.
        self.state.list_scroll = self.state.list_scroll.min(self.hits.list.max);
        for (index, pane) in self.hits.columns.iter().enumerate() {
            if let Some(slot) = self.state.column_scroll.get_mut(index) {
                *slot = (*slot).min(pane.max);
            }
        }
    }

    /// Сдвигает окно за курсором: окно стоит, пока курсор внутри, и едет только у границы с запасом.
    ///
    /// Прежнее правило вычисляло смещение из курсора каждый кадр (`курсор − запас`) — курсор был
    /// прибит к одной строке от верха окна, и подняться по списку было нельзя: список «ехал» вместе
    /// с курсором, а сверху оставались невидимые строки. Это правило — обратное: смещение хранится,
    /// и меняется только когда курсор выходит за границу, оставляя запас между ним и краем.
    ///
    /// Размеры берутся из прошлого кадра (`hits`): высоту окна и длину списка знает только
    /// отрисовка, а модель кадра не видит. Кадр ещё не рисовался — двигать нечего, и смещение
    /// остаётся нулём, что и верно для пустого экрана.
    pub fn follow_cursor(&mut self) {
        let pane = self.hits.list;
        if pane.rows > 0 {
            let selected: usize = self
                .state
                .rows
                .iter()
                .take(self.state.column)
                .sum::<usize>()
                + self.state.row;
            self.state.list_scroll = keep_visible(selected, self.state.list_scroll, pane);
        }
        if let Some(pane) = self.hits.columns.get(self.state.column).copied()
            && pane.rows > 0
        {
            if self.state.column_scroll.len() <= self.state.column {
                self.state.column_scroll.resize(self.state.column + 1, 0);
            }
            let current = self.state.column_scroll[self.state.column];
            self.state.column_scroll[self.state.column] =
                keep_visible(self.state.row, current, pane);
        }
    }

    /// Прокрутка таблицы вбок: едет только она, текст вокруг стоит.
    ///
    /// Номер таблицы — первая, чьи строки видны в окне карточки. Если видно несколько, едет
    /// верхняя: сдвигать невидимое странно, а «выбери таблицу» — ещё одна команда, которой никто не
    /// просил.
    fn scroll_side(&mut self, intent: Intent) -> Outcome {
        const STEP: usize = 4;
        let index = match self.visible_table() {
            Some(index) => index,
            None => return Outcome::Ignored,
        };
        let limit = self.hits.tables_wide.get(index).copied().unwrap_or(0);
        if limit == 0 {
            return Outcome::Ignored;
        }
        let now = self.state.table_hscroll.get(index).copied().unwrap_or(0);
        let next = match intent {
            Intent::ScrollRight => (now + STEP).min(limit),
            _ => now.saturating_sub(STEP),
        };
        if next == now {
            return Outcome::Ignored;
        }
        if self.state.table_hscroll.len() <= index {
            self.state.table_hscroll.resize(index + 1, 0);
        }
        self.state.table_hscroll[index] = next;
        Outcome::Redraw
    }

    /// Номер первой таблицы, чьи строки видны в окне карточки.
    fn visible_table(&self) -> Option<usize> {
        let top = self.state.card_scroll;
        let bottom = top + self.hits.card.rows.max(1);
        // Сведения о строках таблиц живут в попаданиях: кадр записывает их туда же, где полосы.
        self.hits
            .table_rows
            .iter()
            .position(|span| span.end > top && span.start < bottom)
    }

    /// Прокрутка панели: `task` — текст задачи под канбаном, иначе сведения об узле справа.
    ///
    /// Предел и шаг берутся из измерений ПРОШЛОГО кадра: их сделала отрисовка, и до следующего
    /// кадра они верны — содержимое и ширина панели между двумя кадрами не меняются. Так прокрутка
    /// не может уехать за конец текста и показать пустоту даже на один тик.
    fn scroll(&mut self, target: ScrollTarget, intent: Intent) -> Outcome {
        let measured = match target {
            ScrollTarget::Card => self.hits.card,
            ScrollTarget::Detail => self.hits.detail,
        };
        let offset = match target {
            ScrollTarget::Card => &mut self.state.card_scroll,
            ScrollTarget::Detail => &mut self.state.detail_scroll,
        };
        // Шаг построчный у колеса и страничный у клавиш страницы — и это два разных шага.
        //
        // Прежний довод («строка в панели — часть абзаца, построчное движение заставляет читать по
        // одной») не выдержал встречи с сайдбаром: там пять комментариев с переносами, и страница
        // (`rows − 1`) больше половины содержимого — колесо перебрасывало с начала на середину, и
        // прочитанное терялось. Но и обратное неверно: клавиша страницы, двигающая одну строку,
        // перестаёт быть клавишей страницы. Поэтому `PageDown`/`PageUp` листают страницу (минус
        // строка-зацепка), а колесо и построчное движение — строку.
        let line = 1usize;
        let page = measured.rows.saturating_sub(1).max(1);
        let next = match intent {
            Intent::ScrollDown => (*offset + line).min(measured.max),
            Intent::ScrollUp => offset.saturating_sub(line),
            Intent::ScrollPageDown => (*offset + page).min(measured.max),
            Intent::ScrollPageUp => offset.saturating_sub(page),
            Intent::ScrollTop => 0,
            _ => return Outcome::Ignored,
        };
        if next == *offset {
            return Outcome::Ignored;
        }
        *offset = next;
        Outcome::Redraw
    }

    /// Ставит окно панели на заданное смещение.
    ///
    /// Общий путь для колеса, клавиш страниц и мыши: три места, где ползунок двигают по-разному,
    /// не должны расходиться в том, что считается пределом.
    fn scroll_to(&mut self, pane: super::hits::PaneId, offset: usize) -> Outcome {
        use super::hits::PaneId;
        // Таблица едет вбок, а не вниз: у неё свой предел и своё место, и общий путь с
        // вертикальными панелями ей не годится — там смещение строк, здесь знаков.
        if let PaneId::Table(index) = pane {
            let limit = self.hits.tables_wide.get(index).copied().unwrap_or(0);
            let next = offset.min(limit);
            if self.state.table_hscroll.len() <= index {
                self.state.table_hscroll.resize(index + 1, 0);
            }
            if self.state.table_hscroll[index] == next {
                return Outcome::Ignored;
            }
            self.state.table_hscroll[index] = next;
            return Outcome::Redraw;
        }
        let (limit, slot) = match pane {
            PaneId::List => (self.hits.list.max, &mut self.state.list_scroll),
            PaneId::Column(index) => {
                let limit = self.hits.columns.get(index).map_or(0, |value| value.max);
                let slot = self
                    .state
                    .column_scroll
                    .get_mut(index)
                    .unwrap_or(&mut self.state.list_scroll);
                (limit, slot)
            }
            PaneId::Card => (self.hits.card.max, &mut self.state.card_scroll),
            PaneId::Detail => (self.hits.detail.max, &mut self.state.detail_scroll),
            // Выше ветка вышла раньше: сюда таблица не доходит.
            PaneId::Table(_) => (0, &mut self.state.card_scroll),
        };
        let next = offset.min(limit);
        if next == *slot {
            return Outcome::Ignored;
        }
        *slot = next;
        self.window_placed_by_hand = true;
        // Курсор не должен остаться за окном: список и колонка прокручиваются вместе с ним, и
        // «прокрутил, а выделения не видно» — это экран, на котором непонятно, что откроет Enter.
        //
        // У списка и у колонки РАЗНЫЕ пространства номеров, и путать их нельзя. В колонке курсор —
        // строка этой колонки. В списке строки показаны подряд, все колонки в одну ленту, поэтому
        // окно живёт в плоских номерах: смещение 60 при трёх строках в колонке — это норма, а не
        // ошибка, и `clamp(60, …)` по строкам колонки падал с «min > max».
        match pane {
            PaneId::List => {
                let rows = self.hits.list.rows;
                let total: usize = self.state.rows.iter().sum();
                if rows > 0
                    && total > 0
                    && let Some((column, row)) =
                        super::column_row_of(&self.board, next.min(total - 1))
                {
                    self.state.column = column;
                    self.state.row = row;
                }
            }
            PaneId::Column(index) => {
                let rows = self.hits.columns.get(index).map_or(0, |value| value.rows);
                let here = self
                    .board
                    .columns
                    .get(index)
                    .map_or(0, |value| value.rows.len());
                if rows > 0 && here > 0 {
                    // Обе границы зажаты последней строкой: окно может быть прокручено дальше,
                    // чем есть строк (кадр померил по прошлому состоянию), и тогда «видимая
                    // строка» — это последняя строка, а не шестьдесят первая.
                    let low = next.min(here - 1);
                    let high = (next + rows - 1).min(here - 1);
                    self.state.row = self.state.row.clamp(low, high);
                }
            }
            _ => {}
        }
        Outcome::Redraw
    }

    /// Мышь: колесо двигает то же, что `j`/`k`, клик выбирает то, по чему попали.
    ///
    /// Колесо НЕ прокручивает окно отдельно от курсора: в этой модели прокрутка привязана к
    /// курсору, и второе смещение означало бы два разных представления о том, где человек
    /// находится — «я на пятой строке», а видно третью.
    ///
    /// Нажатия обрабатываются только левой кнопкой и только вниз: отпускание и правая кнопка
    /// ничего не значат, а реакция на отпускание превращала бы одно нажатие в два действия.
    fn step_mouse(&mut self, mouse: MouseEvent) -> Outcome {
        // Серию прерывает только ДРУГОЕ ДЕЙСТВИЕ: колесо или не левая кнопка. Движение и
        // отпускание левой кнопки — не действие, а шум, и стирать на них отметку нельзя.
        //
        // Захват мыши включает режим 1003: терминал присылает `Up` после каждого нажатия и
        // `Moved` на любое шевеление. Рука между двумя кликами сдвигается всегда, поэтому «шум
        // прерывает серию» означало бы, что двойной клик живым человеком не набирается никогда —
        // именно так и было: в юнит-тестах, где шума нет, всё проходило.
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollDown
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
                | MouseEventKind::Down(_)
                | MouseEventKind::Up(_)
        ) && !matches!(
            mouse.kind,
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
        ) {
            self.last_click = None;
        }
        match mouse.kind {
            // Колесо над панелью листает панель, над доской — курсор. Что под указателем, знает
            // карта кадра: без неё колесо над длинным описанием двигало бы выбранный узел, то есть
            // работало бы не там, куда человек смотрит.
            // Карточка занимает всю область доски, и попаданий у неё нет: колесо над ней — это
            // колесо над текстом, который она показывает. Проверка режима идёт первой, иначе
            // колесо двигало бы список под карточкой, которого не видно.
            MouseEventKind::ScrollDown if self.state.mode == model::Mode::Node => {
                self.scroll(ScrollTarget::Card, Intent::ScrollDown)
            }
            MouseEventKind::ScrollUp if self.state.mode == model::Mode::Node => {
                self.scroll(ScrollTarget::Card, Intent::ScrollUp)
            }
            MouseEventKind::ScrollDown => match self.hits.find(mouse.column, mouse.row) {
                Some(super::hits::Hit::Detail) => {
                    self.scroll(ScrollTarget::Detail, Intent::ScrollDown)
                }
                _ => match self.state.focus {
                    model::Focus::Projects => self.state.apply(Intent::ProjectDown),
                    model::Focus::Board => self.state.apply(Intent::MoveDown),
                },
            },
            MouseEventKind::ScrollUp => match self.hits.find(mouse.column, mouse.row) {
                Some(super::hits::Hit::Detail) => {
                    self.scroll(ScrollTarget::Detail, Intent::ScrollUp)
                }
                _ => match self.state.focus {
                    model::Focus::Projects => self.state.apply(Intent::ProjectUp),
                    model::Focus::Board => self.state.apply(Intent::MoveUp),
                },
            },
            // Перетаскивание полосы: тянем то, за что взялись, и по тем пределам, что были в
            // момент зажатия. Пересчёт по новому кадру уводил бы полосу из-под указателя.
            MouseEventKind::Drag(MouseButton::Left) => match self.drag {
                // У горизонтальной полосы смещение считается по столбцу, а не по строке.
                Some(bar) => match bar.pane {
                    super::hits::PaneId::Table(_) => {
                        self.scroll_to(bar.pane, bar.offset_at_x(mouse.column))
                    }
                    _ => self.scroll_to(bar.pane, bar.offset_at(mouse.row)),
                },
                None => Outcome::Ignored,
            },
            // Отпускание кончает перетаскивание. Отдельной реакции на него нет: полоса уже стоит
            // там, куда её довели.
            MouseEventKind::Up(MouseButton::Left) => {
                self.drag = None;
                Outcome::Ignored
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // Карта попаданий построена по прошлому кадру. Если она пуста (кадр ещё не
                // рисовался), клик ничего не делает: угадывать, куда он пришёлся, нельзя.
                let hit = self.hits.find(mouse.column, mouse.row);
                // Клик мимо строки прерывает серию: «строка → пустота → строка» — это не двойной
                // клик, а два разных действия с промахом между ними.
                if !matches!(hit, Some(super::hits::Hit::Row { .. })) {
                    self.last_click = None;
                }
                match hit {
                    // Клик по тексту редактора ставит курсор туда, куда указали. Строка и столбец
                    // считаются от видимой области: карта кадра помнит сдвиги, а не позицию текста.
                    Some(super::hits::Hit::EditorText {
                        text_x,
                        top,
                        scroll,
                        left,
                    }) => {
                        let row = scroll + usize::from(mouse.row.saturating_sub(top));
                        // Клик левее текста (по номерам строк) ставит в начало строки.
                        let cells = usize::from(mouse.column.saturating_sub(text_x));
                        if let Some(buffer) = self.editor.as_mut() {
                            buffer.place(row, left + cells);
                        }
                        Outcome::Redraw
                    }
                    Some(super::hits::Hit::Project(index)) => self.select_project(index),
                    Some(super::hits::Hit::Column(column)) => {
                        self.state.focus = model::Focus::Board;
                        self.state.column = column.min(self.board.columns.len().saturating_sub(1));
                        self.state.row = self
                            .board
                            .columns
                            .get(self.state.column)
                            .map_or(0, |value| {
                                self.state.row.min(value.rows.len().saturating_sub(1))
                            });
                        Outcome::Redraw
                    }
                    Some(super::hits::Hit::Row { column, row }) => {
                        self.state.focus = model::Focus::Board;
                        if self
                            .board
                            .columns
                            .get(column)
                            .is_some_and(|value| row < value.rows.len())
                        {
                            self.state.column = column;
                            self.state.row = row;
                        }
                        // Двойной клик по строке — то же, что `Enter`: открыть карточку. Один
                        // клик только ставит курсор, иначе «посмотреть, что это» и «открыть» были
                        // бы одним действием, и любой промах уводил бы с доски.
                        if self.note_click(column, row) {
                            self.state.apply(Intent::Open)
                        } else {
                            Outcome::Redraw
                        }
                    }
                    Some(super::hits::Hit::Detail) => self.state.apply(Intent::Open),
                    // Стрелка «назад» в заголовке карточки — то же, что `Esc`: уводит на доску, а
                    // не закрывает приложение. Промах мимо неё ничего не делает, поэтому её
                    // прямоугольник не расширяется на всю рамку.
                    Some(super::hits::Hit::Back) => self.state.apply(Intent::Back),
                    // Клик по полосе переносит окно на это место и запоминает полосу: если
                    // человек не отпустил кнопку, следующие движения будут тянуть её.
                    Some(super::hits::Hit::Scrollbar(bar)) => {
                        self.drag = Some(bar);
                        match bar.pane {
                            super::hits::PaneId::Table(_) => {
                                self.scroll_to(bar.pane, bar.offset_at_x(mouse.column))
                            }
                            _ => self.scroll_to(bar.pane, bar.offset_at(mouse.row)),
                        }
                    }
                    // Колесо листает панель, но клик по ней означает «открыть узел» (см. выше);
                    // для правой панели клика нет: она показывает то же, что и карточка, и
                    // отдельного действия у неё нет.
                    None => Outcome::Ignored,
                }
            }
            _ => Outcome::Ignored,
        }
    }

    /// Переключение доски на проект по номеру в панели.
    ///
    /// Тем же путём, что Enter на панели: курсор панели ставится на номер, дальше работает
    /// модель. Свой код загрузки проекта здесь означал бы вторую копию переключения.
    /// Отмечает клик по строке доски и говорит, был ли он вторым по ней же и вовремя.
    ///
    /// После двойного клика отметка снимается: третье нажатие не должно открывать карточку ещё
    /// раз — иначе дрожащая рука превращает тройное нажатие в два открытия.
    fn note_click(&mut self, column: usize, row: usize) -> bool {
        let now = std::time::Instant::now();
        let double = self.last_click.is_some_and(|(last_column, last_row, at)| {
            last_column == column && last_row == row && now.duration_since(at) <= DOUBLE_CLICK
        });
        self.last_click = if double {
            None
        } else {
            Some((column, row, now))
        };
        double
    }

    fn select_project(&mut self, index: usize) -> Outcome {
        if index >= self.projects.len() {
            return Outcome::Ignored;
        }
        self.state.active = index;
        self.state.apply(Intent::ProjectOpen)
    }

    /// Разворачивает выбранный шаблон под снятым родителем и называет, что создалось.
    ///
    /// Значения переменных берутся из полей формы: подпись поля — это и есть имя переменной,
    /// поэтому экран не заводит второго списка имён рядом с шаблоном. Пустое значение
    /// отправляется как пустое: `template::apply` сам отказывает, когда переменной не хватает,
    /// и это его правило, а не экрана.
    fn apply_template(
        &mut self,
        conn: &mut rusqlite::Connection,
        project: &crate::project::Project,
    ) -> Result<String, crate::error::Error> {
        let name = self
            .template
            .clone()
            .ok_or_else(|| crate::error::Error::InvalidValue {
                field: "template".to_string(),
                value: "шаблон не выбран".to_string(),
            })?;
        let values: Vec<(String, String)> = self
            .state
            .fields
            .iter()
            .map(|field| (field.label.clone(), field.value.trim().to_string()))
            .collect();
        let applied = crate::template::apply(
            conn,
            project,
            &name,
            self.template_parent.as_deref(),
            &values,
        )?;
        // Названы первые адреса и общее число: «создано 12» без адресов не даёт найти дерево,
        // а весь список на двадцать узлов не влез бы в строку состояния.
        let head: Vec<&str> = applied.created.iter().take(3).map(String::as_str).collect();
        let tail = if applied.created.len() > head.len() {
            format!(" и ещё {}", applied.created.len() - head.len())
        } else {
            String::new()
        };
        // Замена вида — не мелочь: шаблон объявляет `kind`, а место в дереве решает своё, и
        // без этого числа человек ищет, почему вид не тот, что он написал.
        let rekinded = match applied.rekinded {
            0 => String::new(),
            count => format!(", вид заменён у {count}"),
        };
        Ok(format!(
            "{}: создано {} под {} — {}{tail}{rekinded}",
            applied.template,
            applied.created.len(),
            applied.parent,
            head.join(", ")
        ))
    }

    /// Записывает форму: создаёт узел, правит его или добавляет заметку/комментарий.
    ///
    /// Валидация не своя: пустое название, приоритет вне списка и срок не датой отбивает
    /// библиотека (`node::create`, `node::update`), и её отказ приходит с названным полем. Своя
    /// проверка здесь означала бы второе правило о том, что такое допустимый узел.
    fn submit(
        &mut self,
        conn: &mut rusqlite::Connection,
        project: &crate::project::Project,
    ) -> Result<&'static str, crate::error::Error> {
        // Форма шаблона: поля — имена переменных, отправка разворачивает дерево, а не создаёт
        // узел. Проверка стоит первой: иначе поля «название» просто не нашлись бы, и форма
        // молча создала бы пустой узел.
        if self.state.mode == Mode::Form && self.reserving.is_some() {
            let raw = self.field("ресурс").unwrap_or_default().to_string();
            let token = self.reserving.clone().unwrap_or_default();
            // Разбор — библиотечный: экран не заводит своего списка видов ресурса.
            let resource = crate::resource::Resource::parse_spec(&raw);
            let taken = crate::lease::reserve(conn, project, &token, &[resource])?;
            self.reserving = None;
            self.state.fields.clear();
            self.state.editing = None;
            self.state.mode = Mode::Node;
            // Адреса взятых ресурсов — данные, а `submit` возвращает `&'static str`: строка
            // состояния ставится здесь, чтобы не течь памятью ради одного сообщения.
            self.say(format!("взято: {}", taken.join(", ")));
            return Ok("");
        }
        if self.state.mode == Mode::Form && self.template.is_some() {
            let note = self.apply_template(conn, project)?;
            self.template = None;
            self.template_parent = None;
            self.state.fields.clear();
            self.state.editing = None;
            self.state.mode = Mode::Board;
            // Сообщение уходит в строку состояния прямо здесь: адреса — данные из базы, а
            // `submit` возвращает `&'static str`, и укладывать их туда значило бы течь памятью
            // ради одной строки.
            self.say(note);
            return Ok("");
        }
        let title = self.field("название").unwrap_or_default().to_string();
        let description = self.field("описание").unwrap_or_default().to_string();
        let priority = self.field("приоритет").unwrap_or_default().to_string();
        let due = self.field("срок").unwrap_or_default().to_string();
        let estimate_text = self.field("оценка, ч").unwrap_or_default().to_string();
        let worktree = self.field("worktree").unwrap_or_default().to_string();
        let text = self.field("текст").unwrap_or_default().to_string();

        match self.state.mode {
            Mode::Note => {
                let spec = self.state.editing.clone().unwrap_or_default();
                let (_kind, reference) =
                    spec.split_once('@')
                        .ok_or_else(|| crate::error::Error::InvalidValue {
                            field: "note".to_string(),
                            value: "узел записи потерян".to_string(),
                        })?;
                crate::comment::add(conn, project, reference, text.trim(), "tui")?;
                self.state.mode = Mode::Board;
                self.state.fields.clear();
                self.state.editing = None;
                return Ok("комментарий добавлен");
            }
            Mode::Form => {}
            _ => return Ok(""),
        }

        // Пустое необязательное поле — это «не задано», а не пустая строка: иначе описание,
        // которого не было, стало бы пустым, и `description_locked` считал бы его заданным.
        let description = Some(description.as_str()).filter(|text| !text.trim().is_empty());
        let due = Some(due.as_str()).filter(|text| !text.trim().is_empty());
        let priority = Some(priority.as_str()).filter(|text| !text.trim().is_empty());
        // Оценка вводится текстом, поэтому разбирается здесь; отказ называет то же поле, что
        // человек видит в форме. Пустое — «не задана» при создании и «не трогать» при правке.
        let estimate = match estimate_text.trim() {
            "" => None,
            raw => Some(
                raw.parse::<f64>()
                    .map_err(|_| crate::error::Error::InvalidValue {
                        field: "оценка, ч".to_string(),
                        value: raw.to_string(),
                    })?,
            ),
        };
        // Поле формы есть всегда, поэтому пустое значение значит «снять путь», а не «не трогать»;
        // `node::update` не считает изменением пустое на пустом.
        let worktree =
            Some(worktree.trim()).filter(|path| !path.is_empty() || self.meta.worktree.is_some());

        match self.state.editing.clone() {
            None => {
                crate::node::create(
                    conn,
                    project,
                    crate::node::NewNode {
                        // Меток из формы нет: экран создаёт узел тем, что человек ввёл в поля,
                        // а метка — не поле формы, а способ отбора. Ставить их будет `set`
                        // после создания, когда появится строка в форме.
                        parent: self.form_parent.as_deref(),
                        title: &title,
                        kind: None,
                        description,
                        priority,
                        due_date: due,
                        estimated_hours: estimate,
                        weight: None,
                        source_ref: None,
                        branch: None,
                        worktree: None,
                        tags: None,
                    },
                )?;
                self.state.mode = Mode::Board;
                self.state.fields.clear();
                self.form_parent = None;
                Ok("узел создан")
            }
            Some(reference) => {
                // Исполнитель и метки правятся теми же полями `Patch`, что у CLI, но
                // передаются ТОЛЬКО когда значение изменилось: `Some("")` и `Some(&[])` — это
                // «сними», а не «не трогай». Форма показывает текущее значение, и передавать его
                // обратно значило бы писать в журнал правку, которой человек не делал (это и
                // ловил `submitting_an_unchanged_form_does_not_touch_the_node`).
                let current = crate::node::resolve(conn, project, &reference)?;
                let assignee_text = self.field("исполнитель").map(str::trim).unwrap_or_default();
                let assigned_to =
                    if current.assigned_to.as_deref().unwrap_or_default() == assignee_text {
                        None
                    } else {
                        Some(assignee_text)
                    };
                let tags_text = self.field("метки").unwrap_or_default();
                let tags: Vec<String> = tags_text
                    .split(',')
                    .map(|tag| tag.trim().to_string())
                    .filter(|tag| !tag.is_empty())
                    .collect();
                // Сравнение наборов по содержимому, а не по строке: «api,dns» и «api, dns» —
                // один набор меток, и порядок в поле ввода не должен выглядеть правкой.
                let tags_changed = {
                    let mut now: Vec<&String> = tags.iter().collect();
                    let mut was: Vec<&String> = current.tags.iter().collect();
                    now.sort();
                    was.sort();
                    now != was
                };
                let tags_patch = if tags_changed { Some(&tags[..]) } else { None };
                crate::node::update(
                    conn,
                    project,
                    &reference,
                    crate::node::Patch {
                        worktree,
                        title: Some(&title),
                        description,
                        priority,
                        due_date: due,
                        estimated_hours: estimate,
                        assigned_to,
                        tags: tags_patch,
                        actor: Some("tui"),
                        ..crate::node::Patch::default()
                    },
                )?;
                self.state.mode = Mode::Board;
                self.state.fields.clear();
                self.state.editing = None;
                Ok("узел изменён")
            }
        }
    }

    /// Ищет по всей базе тем же запросом, что `tasq find` без `--project`.
    ///
    /// По всей базе, а не по активному проекту: экран показывает все проекты, и поиск, который
    /// молча ограничен одним из них, — это ответ «не найдено» на существующий узел.
    fn run_search(&mut self, conn: &rusqlite::Connection) {
        self.state.results.clear();
        self.state.result = 0;
        let query = self.state.input.trim().to_string();
        if query.is_empty() {
            return;
        }
        match crate::overview::search_all(conn, &query) {
            Ok(hits) => {
                for hit in hits {
                    // Заметки в результатах тоже есть; перейти можно только к узлу, и это
                    // называется в строке состояния, а не молча пропускается.
                    if let Some(dot_id) = hit.dot_id {
                        self.state.results.push((dot_id, hit.title));
                    }
                }
                if self.state.results.is_empty() {
                    self.info("ничего не найдено");
                }
            }
            Err(err) => self.fail(describe(&err)),
        }
    }

    /// Открывает найденный узел: переключает проект, если узел в чужом, и ставит на него курсор.
    fn open_result(&mut self, conn: &rusqlite::Connection, project: &crate::project::Project) {
        let Some((dot_id, _)) = self.state.results.get(self.state.result).cloned() else {
            self.fail("в результатах ничего не выбрано");
            return;
        };
        // Ключ проекта — часть адреса: `TASQDEV-6` означает проект TASQDEV. Искать по нему, а не
        // по активному проекту, иначе переход в чужой проект не сработает.
        let key = dot_id.split('-').next().unwrap_or_default().to_string();
        match self.projects.iter().position(|summary| summary.key == key) {
            Some(index) if index != self.state.active => {
                if let Err(err) = self.switch_project(conn, index) {
                    self.fail(describe(&err));
                    return;
                }
            }
            Some(_) => {}
            None => {
                self.fail(format!("проект {key} не найден в базе"));
                return;
            }
        }
        if !self.select_by_id(&dot_id) {
            // Узел в другом проекте уже перечитан; если и теперь его нет — он вне доски
            // (закрыт фильтром доски, например), и об этом говорим прямо.
            self.fail(format!("{dot_id} нет на доске этого проекта"));
            return;
        }
        self.state.mode = Mode::Node;
        self.state.input.clear();
        self.state.results.clear();
        let project = self.project.clone().unwrap_or_else(|| project.clone());
        if let Err(err) = self.reload_card(conn, &project) {
            self.fail(describe(&err));
        }
    }

    /// Показывает отказ в строке состояния.
    ///
    /// Отказ, напечатанный в stdout, сломает кадр; отказ, проглоченный молча, выглядит как
    /// неработающая клавиша. Поэтому одна строка внизу экрана — и она снимается первым же
    /// успешным действием.
    /// Перечитать доску с текущими переключателями вида и сказать, что изменилось.
    ///
    /// Отдельный путь от `refresh`: переключатель — действие человека, и оно обязано быть
    /// видно в строке состояния. Молчаливое перечитывание оставило бы вопрос «а архив теперь
    /// показан или нет?» без ответа, и человек нажимал бы клавишу второй раз.
    fn reload(
        &mut self,
        conn: &mut rusqlite::Connection,
        project: &crate::project::Project,
        note: &str,
    ) -> Outcome {
        match self.refresh(&*conn, project) {
            Ok(()) => self.say(note.to_string()),
            Err(err) => self.fail(describe(&err)),
        }
        Outcome::Redraw
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.message = Some(text.into());
        self.level = Level::Ok;
    }

    /// Справка: сообщение, которое не хвалит и не ругает.
    pub fn info(&mut self, text: impl Into<String>) {
        self.message = Some(text.into());
        self.level = Level::Info;
    }

    /// Отказ: действие не выполнено.
    pub fn fail(&mut self, text: impl Into<String>) {
        self.message = Some(text.into());
        self.level = Level::Error;
    }

    /// Снимает сообщение: следующий кадр его уже не показывает.
    pub fn clear_message(&mut self) {
        self.message = None;
    }

    /// Что подтверждают прямо сейчас, если экран просит подтверждения.
    pub fn pending(&self) -> Option<Intent> {
        if self.state.mode == Mode::Confirm {
            self.state.pending
        } else {
            None
        }
    }

    /// Заполняет список допустимых переходов для текущего узла.
    ///
    /// Список берётся из матрицы (`status::allowed_next`) и вида узла: экран не решает сам, куда
    /// можно перейти, он показывает то, что разрешено. Пустой список означает «отсюда никуда» —
    /// и тогда говорим об этом прямо, вместо того чтобы открыть пустой экран.
    fn prepare_statuses(&mut self) {
        self.state.chosen_status = None;
        self.state.statuses.clear();
        let Some(current) = self.selected_status().map(str::to_string) else {
            self.fail("под курсором нет узла");
            return;
        };
        let Some(from) = crate::status::Status::parse(&current) else {
            self.fail(format!("неизвестный статус на доске: {current}"));
            return;
        };
        // Текущий статус из списка убирается: `can_transition(x, x, kind)` истинно по построению
        // (это «перехода нет», а не переход), и на экране выбора он был бы строкой, которая ничего
        // не меняет. Правило матрицы при этом не трогается — фильтр живёт в интерфейсе.
        let next: Vec<_> = crate::status::allowed_next(from, self.kind_here())
            .into_iter()
            .filter(|status| *status != from)
            .collect();
        if next.is_empty() {
            self.say(format!(
                "из статуса {current} матрица не разрешает переходов"
            ));
            return;
        }
        self.state.statuses = next
            .iter()
            .map(|status| status.as_str().to_string())
            .collect();
    }

    /// Выполняет просьбу модели против базы и перечитывает доску.
    ///
    /// Отказ не выходит из цикла: он попадает в строку состояния, экран остаётся живым. Причина
    /// простая — «узел занят» и «недопустимый переход» это не аварии, а обычные ответы системы, и
    /// человеку нужно увидеть их рядом с тем, что он нажимал.
    pub fn perform(
        &mut self,
        conn: &mut rusqlite::Connection,
        project: &crate::project::Project,
        intent: Intent,
    ) -> Outcome {
        self.clear_message();
        // Фильтр разбирается ДО выбора строки: при включённом фильтре доска бывает пустой, и
        // требовать «узел под курсором» значило бы не дать снять условие, из-за которого пусто.
        if intent == Intent::SubmitForm && self.state.mode == model::Mode::Filter {
            return match self.apply_filter(conn, project) {
                Ok(note) => {
                    self.say(note);
                    Outcome::Redraw
                }
                Err(err) => {
                    self.fail(describe(&err));
                    Outcome::Redraw
                }
            };
        }
        // Отмена снимает назначение поиска: иначе следующий `/` ставил бы зависимости вместо того,
        // чтобы искать, — а `Esc` человек нажимает именно чтобы «отменить всё».
        if matches!(intent, Intent::Cancel | Intent::Back) {
            self.link_from = None;
            self.move_to = None;
            self.move_preview = None;
            // И форма резерва: `Esc` из неё — «передумал», и токен, оставленный в памяти,
            // заставил бы следующую форму узла уйти в резерв вместо создания.
            self.reserving = None;
            self.state.search_purpose = model::SearchPurpose::Open;
        }
        // Взвод «x» снимается любым намерением, кроме цифры: клавиша, нажатая минуту назад, не
        // должна срабатывать при следующей правке.
        if !matches!(
            intent,
            Intent::ArmCard(_) | Intent::EditComment(_) | Intent::DeleteComment(_)
        ) {
            self.state.card_action = model::CardAction::Edit;
        }
        // Переключение проекта — не действие над узлом: ссылки под курсором тут нет и быть не
        // должно, поэтому оно обрабатывается до выбора строки.
        if intent == Intent::ProjectOpen {
            let index = self.state.active;
            return match self.switch_project(&*conn, index) {
                Ok(()) => Outcome::Redraw,
                Err(err) => {
                    self.fail(describe(&err));
                    Outcome::Redraw
                }
            };
        }
        // Формы открываются до выбора строки: создание узла не требует узла под курсором.
        match intent {
            // Печать в многострочное поле формы не вставляет символ: он ушёл бы в конец одной
            // строки, то есть в однострочную правку абзаца — ровно то, чего быть не должно.
            // Вместо тихой потери нажатия называется клавиша, которая действительно правит.
            Intent::Type(_)
                if self.state.mode == Mode::Form
                    && self
                        .state
                        .fields
                        .get(self.state.field)
                        .map(|field| model::field_is_multiline(&field.label))
                        .unwrap_or(false) =>
            {
                self.say("это поле правится в панели: Enter");
                return Outcome::Redraw;
            }
            Intent::Create => {
                self.open_create();
                return Outcome::Redraw;
            }
            Intent::Insert => {
                if let Err(err) = self.open_insert(&*conn, project) {
                    self.fail(describe(&err));
                }
                return Outcome::Redraw;
            }
            Intent::Edit => {
                if let Err(err) = self.open_edit(&*conn, project) {
                    self.fail(describe(&err));
                }
                return Outcome::Redraw;
            }
            Intent::AddComment => {
                self.open_note("comment");
                return Outcome::Redraw;
            }
            Intent::EditText => {
                self.open_editor();
                return Outcome::Redraw;
            }
            Intent::FieldEditor => {
                // Enter в форме значит две разные вещи, и разница видна только по текущему полю:
                // в многострочном он открывает панель правки, в однострочном — записывает форму
                // (так было и раньше, и ломать привычку незачем).
                let label = self
                    .state
                    .fields
                    .get(self.state.field)
                    .map(|field| field.label.clone());
                match label {
                    Some(label) if model::field_is_multiline(&label) => {
                        self.open_editor();
                        return Outcome::Redraw;
                    }
                    // Панель фильтров Enter'ом применяет фильтр, а не записывает базу: у неё
                    // поля короткие, и `SubmitForm` для неё значит «применить».
                    _ => return self.perform(conn, project, Intent::SubmitForm),
                }
            }
            Intent::EditComment(index) => {
                // Номер удалённого комментария возвращает текст: правки в удалённом нет, а номер
                // остаётся ровно ради возврата — иначе восстановить можно только из CLI.
                let deleted = self.comments.get(index).map(|c| c.deleted);
                match (self.state.card_action, deleted) {
                    // Номер при взведённом снятии относится к разделу «ждёт», а не к комментариям:
                    // один и тот же знак называет строку того списка, который сейчас в работе.
                    (model::CardAction::Unlink, _) => {
                        self.state.back_to = Some(model::Mode::Node);
                        self.state.pending = Some(Intent::UnlinkBlocker(index));
                        self.state.mode = model::Mode::Confirm;
                        return Outcome::Redraw;
                    }
                    (model::CardAction::Delete, _) => {
                        self.state.back_to = Some(model::Mode::Node);
                        self.state.pending = Some(Intent::DeleteComment(index));
                        self.state.mode = model::Mode::Confirm;
                        return Outcome::Redraw;
                    }
                    (_, Some(true)) => {
                        self.restore_comment(conn, project, index);
                        return Outcome::Redraw;
                    }
                    _ => {
                        self.open_comment_editor(index);
                        return Outcome::Redraw;
                    }
                }
            }
            Intent::ArmCard(action) => {
                self.state.card_action = action;
                // Подсказка называет, ЧТО и СКОЛЬКО: «какой удалить» без диапазона заставляет
                // человека угадывать, а у зависимостей диапазон свой.
                let last = self.numbers_here().min(5);
                let what = match action {
                    model::CardAction::Unlink => "какую зависимость снять",
                    _ => "какой комментарий удалить",
                };
                self.say(format!("{what}? 1-{last}, Esc — отмена"));
                return Outcome::Redraw;
            }
            Intent::DeleteComment(index) => {
                self.delete_comment(conn, project, index);
                return Outcome::Redraw;
            }
            Intent::UnlinkBlocker(index) => {
                self.unlink_blocker(conn, project, index);
                return Outcome::Redraw;
            }
            Intent::MoveNode => {
                // Тот же поиск, что и у зависимости: у него есть ввод, список результатов и выбор
                // стрелками, и второй такой экран разошёлся бы с первым.
                let Some(reference) = self.shown.clone() else {
                    self.fail("карточка не открыта: переносить нечего");
                    return Outcome::Redraw;
                };
                self.link_from = Some(reference);
                self.state.search_purpose = model::SearchPurpose::Move;
                self.state.input.clear();
                self.state.results.clear();
                self.state.result = 0;
                self.state.back_to = Some(model::Mode::Node);
                self.state.mode = model::Mode::Search;
                return Outcome::Redraw;
            }
            Intent::ApplyMove => {
                self.apply_move(conn, project);
                return Outcome::Redraw;
            }
            Intent::LinkBlocker => {
                // В карточке нет курсора, которым выбирают другой узел: текст листается, а не
                // выбирается. Поэтому зависимость назначается поиском — тем же экраном, которым
                // человек уже ищет узлы, а не вторым списком на всю базу.
                let Some(reference) = self.shown.clone() else {
                    self.fail("карточка не открыта: не к кому привязать зависимость");
                    return Outcome::Redraw;
                };
                self.link_from = Some(reference);
                self.state.search_purpose = model::SearchPurpose::Blocker;
                self.state.input.clear();
                self.state.results.clear();
                self.state.result = 0;
                self.state.back_to = Some(model::Mode::Node);
                self.state.mode = model::Mode::Search;
                return Outcome::Redraw;
            }
            Intent::SearchPurpose(purpose) => {
                self.state.search_purpose = purpose;
                return Outcome::Redraw;
            }
            Intent::EditorDiscard => {
                self.close_editor(None);
                return Outcome::Redraw;
            }
            Intent::Editor(key) => {
                self.editor_key(key, conn, project);
                return Outcome::Redraw;
            }
            Intent::NextTheme => {
                self.next_theme();
                return Outcome::Redraw;
            }
            Intent::ToggleDone => {
                // Переключатель вида, а не правка узла: курсор остаётся на том же узле, если
                // он ещё виден, иначе подтягивается к границам — это делает `refresh`.
                self.board_filter.hide_done = !self.board_filter.hide_done;
                let shown = if self.board_filter.hide_done {
                    "выполненное скрыто"
                } else {
                    "выполненное показано"
                };
                return self.reload(conn, project, shown);
            }
            Intent::ToggleArchived => {
                self.board_filter.show_archived = !self.board_filter.show_archived;
                let shown = if self.board_filter.show_archived {
                    "архив показан"
                } else {
                    "архив скрыт"
                };
                return self.reload(conn, project, shown);
            }
            Intent::ToggleDeleted => {
                self.board_filter.include_deleted = !self.board_filter.include_deleted;
                let shown = if self.board_filter.include_deleted {
                    // Подсказка называет клавишу возврата: включённый показ удалённых без неё
                    // выглядит как список того, с чем уже ничего нельзя сделать.
                    "удалённые показаны — цифра в карточке вернёт узел"
                } else {
                    "удалённые скрыты"
                };
                return self.reload(conn, project, shown);
            }
            Intent::LogOpen => {
                match crate::activity::recent(&*conn, project.id, LOG_LIMIT) {
                    Ok(records) => {
                        self.log = records;
                        self.log_row = 0;
                        self.log_by_node = false;
                        self.state.back_to = Some(Mode::Board);
                        self.state.mode = Mode::Log;
                        if self.log.is_empty() {
                            self.say("журнал пуст: в проекте ещё ничего не менялось");
                        }
                    }
                    Err(err) => self.fail(describe(&err)),
                }
                return Outcome::Redraw;
            }
            Intent::LogFilterNode => {
                // Отбор по узлу — поверх прочитанного, а не новым запросом: журнал уже в памяти,
                // и вопрос «что было с этой задачей» задают по тому узлу, что под курсором.
                self.log_by_node = !self.log_by_node;
                self.log_row = 0;
                let node = self.selected().map(|row| row.dot_id.clone());
                match (self.log_by_node, node) {
                    (true, Some(dot)) => self.say(format!("журнал: только {dot}")),
                    (true, None) => self.say("курсор не на узле: отбор не по чему"),
                    (false, _) => self.say("журнал: весь проект"),
                }
                return Outcome::Redraw;
            }
            Intent::MoveDown if self.state.mode == Mode::Log => {
                let shown = self.log_rows().len();
                if shown > 0 {
                    self.log_row = (self.log_row + 1).min(shown - 1);
                }
                return Outcome::Redraw;
            }
            Intent::MoveUp if self.state.mode == Mode::Log => {
                self.log_row = self.log_row.saturating_sub(1);
                return Outcome::Redraw;
            }
            Intent::OverviewOpen => {
                // Собирается из тех же чтений, что `tasq_dashboard`. Ошибка любого из них не
                // должна оставлять панель пустой: показывается то, что удалось прочитать, а в
                // строке состояния — что не удалось.
                let mut summary = Overview {
                    columns: self
                        .board
                        .columns
                        .iter()
                        .map(|column| (column.status.clone(), column.count))
                        .collect(),
                    ..Overview::default()
                };
                match crate::lease::holdings(&*conn, project) {
                    Ok(live) => summary.leases = live.len(),
                    Err(err) => self.fail(describe(&err)),
                }
                match crate::burnup::at_risk(&*conn, project, AT_RISK_THRESHOLD) {
                    Ok(list) => {
                        summary.at_risk = list
                            .into_iter()
                            .map(|risk| (risk.dot_id, risk.days_left))
                            .collect()
                    }
                    Err(err) => self.fail(describe(&err)),
                }
                match crate::risk::without_dates(&*conn, project, crate::risk::DEFAULT_STALE_DAYS) {
                    Ok(report) => {
                        summary.nodes = report.nodes;
                        summary.findings = report
                            .findings
                            .into_iter()
                            .map(|finding| format!("{}: {}", finding.dot_id, finding.detail))
                            .collect()
                    }
                    Err(err) => self.fail(describe(&err)),
                }
                self.overview = Some(summary);
                self.state.back_to = Some(Mode::Board);
                self.state.mode = Mode::Overview;
                return Outcome::Redraw;
            }
            Intent::ReserveOpen => {
                // Отказ приходит ДО формы, а не после ввода: человек, у которого нет аренды на
                // этот узел, не должен узнать об этом, уже набрав путь к ресурсу.
                let reference = self.selected().map(|row| row.dot_id.clone());
                let Some(reference) = reference else {
                    self.fail("курсор не на узле: ресурс берётся на аренде узла");
                    return Outcome::Redraw;
                };
                let Some(token) = self.tokens.get(&reference).cloned() else {
                    self.fail(format!(
                        "{reference}: аренда не ваша — c берёт её, потом t отдаёт ресурс"
                    ));
                    return Outcome::Redraw;
                };
                self.reserving = Some(token);
                self.state.fields = vec![model::Field {
                    label: "ресурс".to_string(),
                    value: String::new(),
                }];
                self.state.field = 0;
                self.state.editing = None;
                self.state.mode = Mode::Form;
                self.state.back_to = Some(Mode::Node);
                return Outcome::Redraw;
            }
            Intent::TemplatesOpen => {
                match crate::template::list(&*conn, project) {
                    Ok(list) => {
                        self.templates = list;
                        self.template_row = 0;
                        self.state.back_to = Some(Mode::Board);
                        self.state.mode = Mode::Templates;
                        if self.templates.is_empty() {
                            self.say("шаблонов нет: их заводят через `tasq template save`");
                        }
                    }
                    Err(err) => self.fail(describe(&err)),
                }
                return Outcome::Redraw;
            }
            Intent::Open if self.state.mode == Mode::Templates => {
                let picked = self.templates.get(self.template_row).cloned();
                let Some(template) = picked else {
                    self.fail("в каталоге ничего не выбрано");
                    return Outcome::Redraw;
                };
                // Родитель снимается здесь, пока курсор ещё на доске: в форме он уже двигает
                // поля, и узел, под которым разворачивают шаблон, потерялся бы.
                self.template_parent = self.selected().map(|row| row.dot_id.clone());
                self.template = Some(template.name.clone());
                if template.variables.is_empty() {
                    // Переменных нет — форма была бы пустой и отправка бессмысленной: сразу
                    // разворачиваем, а `apply` ниже сообщит адреса.
                    self.state.fields.clear();
                    return match self.apply_template(conn, project) {
                        Ok(note) => {
                            self.say(note);
                            if let Err(err) = self.refresh(conn, project) {
                                self.fail(describe(&err));
                            }
                            Outcome::Redraw
                        }
                        Err(err) => {
                            self.fail(describe(&err));
                            Outcome::Redraw
                        }
                    };
                }
                self.state.fields = template
                    .variables
                    .iter()
                    .map(|name| model::Field {
                        label: name.clone(),
                        value: String::new(),
                    })
                    .collect();
                self.state.field = 0;
                self.state.editing = None;
                self.state.back_to = Some(Mode::Templates);
                self.state.mode = Mode::Form;
                return Outcome::Redraw;
            }
            Intent::MoveDown if self.state.mode == Mode::Templates => {
                if !self.templates.is_empty() {
                    self.template_row = (self.template_row + 1).min(self.templates.len() - 1);
                }
                return Outcome::Redraw;
            }
            Intent::MoveUp if self.state.mode == Mode::Templates => {
                self.template_row = self.template_row.saturating_sub(1);
                return Outcome::Redraw;
            }
            Intent::NextOpen => {
                // Предел десяти: `next` отвечает «за что взяться», а не «вот весь бэклог».
                // Больше десятка человек всё равно не читает — он берёт первое.
                match crate::edge::next_candidates_on(&*conn, project, NEXT_LIMIT, None) {
                    Ok(list) => {
                        self.next = list;
                        self.next_row = 0;
                        self.state.back_to = Some(Mode::Board);
                        self.state.mode = Mode::Next;
                        if self.next.is_empty() {
                            self.say("брать нечего: всё в работе, закрыто или заблокировано");
                        }
                    }
                    Err(err) => self.fail(describe(&err)),
                }
                return Outcome::Redraw;
            }
            Intent::Open if self.state.mode == Mode::Next => {
                let target = self.next.get(self.next_row).map(|c| c.dot_id.clone());
                match target {
                    Some(dot) if self.select_by_id(&dot) => {
                        self.state.mode = Mode::Node;
                        self.state.back_to = Some(Mode::Board);
                        if let Err(err) = self.reload_card(&*conn, project) {
                            self.fail(describe(&err));
                        }
                    }
                    Some(dot) => self.fail(format!("{dot} нет на доске: он закрыт фильтром")),
                    None => self.fail("в панели ничего не выбрано"),
                }
                return Outcome::Redraw;
            }
            Intent::MoveDown if self.state.mode == Mode::Next => {
                if !self.next.is_empty() {
                    self.next_row = (self.next_row + 1).min(self.next.len() - 1);
                }
                return Outcome::Redraw;
            }
            Intent::MoveUp if self.state.mode == Mode::Next => {
                self.next_row = self.next_row.saturating_sub(1);
                return Outcome::Redraw;
            }
            Intent::Back
                if matches!(
                    self.state.mode,
                    Mode::Holdings | Mode::Next | Mode::Log | Mode::Overview | Mode::Templates
                ) =>
            {
                self.state.mode = Mode::Board;
                self.state.back_to = None;
                self.holdings.clear();
                self.next.clear();
                self.log.clear();
                self.log_by_node = false;
                self.overview = None;
                self.templates.clear();
                // Выбранный шаблон снимается вместе с каталогом: иначе следующий Enter в форме
                // создания узла развернул бы дерево вместо создания одного узла.
                self.template = None;
                self.template_parent = None;
                return Outcome::Redraw;
            }
            Intent::Cancel
                if matches!(
                    self.state.mode,
                    Mode::Holdings | Mode::Next | Mode::Log | Mode::Overview | Mode::Templates
                ) =>
            {
                self.state.mode = Mode::Board;
                self.state.back_to = None;
                self.holdings.clear();
                self.next.clear();
                self.log.clear();
                self.log_by_node = false;
                self.overview = None;
                self.templates.clear();
                self.template = None;
                self.template_parent = None;
                return Outcome::Redraw;
            }
            Intent::HoldingsOpen => {
                match crate::lease::holdings(&*conn, project) {
                    Ok(list) => {
                        self.holdings = list;
                        self.holding_row = 0;
                        self.state.back_to = Some(Mode::Board);
                        self.state.mode = Mode::Holdings;
                        if self.holdings.is_empty() {
                            self.say("живых аренд в проекте нет");
                        }
                    }
                    Err(err) => self.fail(describe(&err)),
                }
                return Outcome::Redraw;
            }
            Intent::Open if self.state.mode == Mode::Holdings => {
                // Enter на панели ведёт на узел: держателя видно, а что за работа — нет, и
                // второй экран ради одного перехода был бы лишним.
                let target = self
                    .holdings
                    .get(self.holding_row)
                    .map(|h| h.dot_id.clone());
                match target {
                    Some(dot) if self.select_by_id(&dot) => {
                        self.state.mode = Mode::Node;
                        self.state.back_to = Some(Mode::Board);
                        if let Err(err) = self.reload_card(&*conn, project) {
                            self.fail(describe(&err));
                        }
                    }
                    Some(dot) => self.fail(format!("{dot} нет на доске: он закрыт фильтром")),
                    None => self.fail("в панели ничего не выбрано"),
                }
                return Outcome::Redraw;
            }
            Intent::Back if self.state.mode == Mode::Holdings => {
                self.state.mode = Mode::Board;
                self.state.back_to = None;
                self.holdings.clear();
                return Outcome::Redraw;
            }
            Intent::Cancel if self.state.mode == Mode::Holdings => {
                self.state.mode = Mode::Board;
                self.state.back_to = None;
                self.holdings.clear();
                return Outcome::Redraw;
            }
            Intent::MoveDown if self.state.mode == Mode::Holdings => {
                if !self.holdings.is_empty() {
                    let last = self.holdings.len() - 1;
                    self.holding_row = (self.holding_row + 1).min(last);
                }
                return Outcome::Redraw;
            }
            Intent::MoveUp if self.state.mode == Mode::Holdings => {
                self.holding_row = self.holding_row.saturating_sub(1);
                return Outcome::Redraw;
            }
            Intent::FilterOpen => {
                self.open_filter();
                return Outcome::Redraw;
            }
            Intent::ToggleBranch => {
                // Ветка берётся у git в момент включения, а не при каждом перечитывании: экран
                // не должен менять содержимое от того, что человек переключил ветку в другом
                // терминале. Снять фильтр можно той же клавишей.
                if self.board_filter.branch.is_some() {
                    self.board_filter.branch = None;
                    return self.reload(conn, project, "фильтр по ветке снят");
                }
                match crate::git::current_branch() {
                    Some(branch) => {
                        self.board_filter.branch = Some(branch.clone());
                        return self.reload(conn, project, &format!("только ветка {branch}"));
                    }
                    // Вне репозитория значения нет, и подставлять `main` нельзя: фильтр
                    // показал бы чужие узлы как «свои».
                    None => {
                        self.fail("не в репозитории git: текущей ветки нет");
                        return Outcome::Redraw;
                    }
                }
            }
            Intent::SearchRun => {
                self.run_search(&*conn);
                return Outcome::Redraw;
            }
            Intent::SearchOpen => {
                match self.state.search_purpose {
                    model::SearchPurpose::Blocker => {
                        let chosen = self.state.results.get(self.state.result).cloned();
                        // Назначение снимается в любом исходе: поиск был одноразовый, и
                        // следующий `/` обязан искать, а не ставить зависимости.
                        self.state.search_purpose = model::SearchPurpose::Open;
                        self.state.mode = model::Mode::Node;
                        self.state.input.clear();
                        self.state.results.clear();
                        match chosen {
                            Some((dot_id, _)) => self.link_blocker(conn, project, &dot_id),
                            None => self.fail("в результатах ничего не выбрано"),
                        }
                        self.link_from = None;
                    }
                    model::SearchPurpose::Open => self.open_result(&*conn, project),
                    model::SearchPurpose::Move => {
                        let chosen = self.state.results.get(self.state.result).cloned();
                        self.state.search_purpose = model::SearchPurpose::Open;
                        self.state.input.clear();
                        self.state.results.clear();
                        match chosen {
                            Some((dot_id, _)) => self.prepare_move(conn, project, &dot_id),
                            None => {
                                self.state.mode = model::Mode::Node;
                                self.fail("в результатах ничего не выбрано");
                            }
                        }
                    }
                }
                return Outcome::Redraw;
            }
            Intent::ResultDown => {
                if !self.state.results.is_empty() {
                    let last = self.state.results.len() - 1;
                    self.state.result = (self.state.result + 1).min(last);
                }
                return Outcome::Redraw;
            }
            Intent::ResultUp => {
                self.state.result = self.state.result.saturating_sub(1);
                return Outcome::Redraw;
            }
            _ => {}
        }

        let (reference, row_deleted) = match self.selected() {
            Some(row) => (row.dot_id.clone(), row.deleted),
            None => {
                self.fail("под курсором нет узла");
                return Outcome::Redraw;
            }
        };

        // Удалённый узел — след, а не работа: аренда, отпускание и смена статуса на нём
        // отказывают словами. Молчаливый отказ библиотеки («узел не найден») врал бы: узел есть,
        // его видно, и человек не понял бы, почему с ним ничего нельзя сделать.
        if row_deleted {
            let allowed = matches!(
                intent,
                Intent::Open
                    | Intent::Edit
                    | Intent::AddComment
                    | Intent::EditComment(_)
                    | Intent::ArmCard(_)
                    | Intent::DeleteComment(_)
                    | Intent::RestoreNode
            );
            if !allowed {
                self.fail(
                    "узел удалён: его можно только вернуть (r) — остальное работает на живых",
                );
                return Outcome::Redraw;
            }
        }

        let result = match intent {
            Intent::RestoreNode => crate::node::restore(conn, project, &reference).map(|node| {
                self.say(format!("{} возвращён", node.dot_id));
                ""
            }),
            Intent::Claim => actions::claim(conn, project, &reference, &self.session)
                .map(|token| self.tokens.insert(reference.clone(), token))
                .map(|_| "аренда взята"),
            Intent::CompleteWork | Intent::ReleaseWork | Intent::FailWork => {
                let outcome = match intent {
                    Intent::CompleteWork => LeaseOutcome::Completed,
                    Intent::ReleaseWork => LeaseOutcome::Released,
                    _ => LeaseOutcome::Failed,
                };
                match self.tokens.remove(&reference) {
                    Some(token) => {
                        actions::release(conn, project, &token, outcome).map(|()| match outcome {
                            LeaseOutcome::Completed => "работа завершена",
                            LeaseOutcome::Released => "работа снята",
                            LeaseOutcome::Failed => "работа провалена",
                        })
                    }
                    None => Err(crate::error::Error::NotYourAttempt),
                }
            }
            Intent::ApplyStatus => {
                let Some(status) = self.state.chosen_status.clone() else {
                    return Outcome::Redraw;
                };
                let kind = self.kind_here();
                actions::next_status(self.selected_status().unwrap_or_default(), kind, &status)
                    .and_then(|status| actions::set_status(conn, project, &reference, status))
                    .map(|()| {
                        // Пометка в памяти: имя статуса нужно и после записи, а `chosen_status`
                        // забирается ниже.
                        self.state.chosen_status = None;
                        "статус изменён"
                    })
            }
            Intent::ArchiveNode => {
                // Направление берётся у самого узла, а не у фильтра показа: `A` на доске решает,
                // что ВИДНО, и не должно решать, что произойдёт с узлом.
                crate::node::resolve(conn, project, &reference).and_then(|node| {
                    let archived = node.archived_at.is_some();
                    crate::node::archive(conn, project, &reference, archived).map(|_| {
                        if archived {
                            "узел возвращён из архива"
                        } else {
                            "узел в архиве"
                        }
                    })
                })
            }
            Intent::DeleteNode => {
                crate::node::delete(conn, project, &reference).map(|()| "узел удалён")
            }
            Intent::RenewLease => match self.tokens.get(&reference) {
                Some(token) => crate::lease::renew(conn, project, token, actions::LEASE_SECONDS)
                    .map(|_| "аренда продлена"),
                // Токен живёт только у того, кто брал аренду: чужая аренда не продлевается, а
                // тихое «продлено» без токена было бы ложью.
                None => Err(crate::error::Error::NotYourAttempt),
            },
            Intent::NextTheme => {
                self.next_theme();
                Ok("")
            }
            Intent::ToggleDone
            | Intent::ToggleArchived
            | Intent::ToggleDeleted
            | Intent::ToggleBranch => Ok(""),
            Intent::SubmitForm => self.submit(conn, project),
            Intent::SearchRun | Intent::SearchOpen | Intent::ResultDown | Intent::ResultUp => {
                Ok("")
            }
            Intent::Create | Intent::Edit | Intent::AddComment => Ok(""),
            Intent::ChangeStatus | Intent::ChooseStatus(_) | Intent::ProjectOpen => Ok(""),
            _ => Ok(""),
        };

        match result {
            Ok(note) => {
                if !note.is_empty() {
                    self.say(note);
                }
            }
            Err(err) => {
                // Подсказка идёт рядом с отказом: в терминале нет места на два экрана, а без
                // подсказки `UNMET_PREREQUISITES` читается как «нельзя» без «что сделать».
                self.fail(describe(&err));
            }
        }
        // Перечитывание обязательно: иначе строка аренды останется на экране после отпускания,
        // и человек нажмёт `r` второй раз по узлу, который уже свободен. Курсор после этого
        // возвращается на тот же УЗЕЛ, а не на те же координаты: действие могло переехать его в
        // другую колонку.
        if let Err(err) = self.refresh(conn, project) {
            self.fail(describe(&err));
        } else {
            self.select_by_id(&reference);
        }
        Outcome::Redraw
    }
}

/// Название активного фильтра доски для строки состояния — словами, а не признаками.
///
/// Пустой фильтр называется «фильтры сняты», а не пустой строкой: сообщение, которое нечего
/// сказать, читается как «нажатие не сработало».
fn describe_filter(filter: &overview::BoardFilter) -> &'static str {
    let any = filter.assignee.is_some()
        || filter.tag.is_some()
        || filter.status.is_some()
        || filter.parent.is_some()
        || filter.overdue;
    if any {
        "фильтр применён — F меняет, Esc в панели отменяет"
    } else {
        "фильтры сняты"
    }
}

/// Отказ в одну строку: код, текст и подсказка.
///
/// Все три нужны и все три не влезают в одну строку по-хорошему, но порядок выбран так, чтобы
/// обрезка справа была безопасной: код различает отказы машинно, текст называет поле, подсказка
/// говорит, что делать. Показывать только код с подсказкой (как было) значило терять имя поля —
/// и `INVALID_VALUE` на пустом названии читался как «что-то не так с каким-то значением».
pub fn describe(err: &crate::error::Error) -> String {
    format!("{}: {err} — {}", err.code(), err.hint())
}

/// Клавиша терминала → клавиша модели.
///
/// `None` для всего, что модели не нужно: функциональные клавиши, Home/End, Ctrl-сочетания.
/// Отдельная функция, а не `match` в цикле: таблицу переводов проверяют тестом целиком, и
/// забытая строка видна сразу.
pub fn key_of(key: KeyEvent) -> Option<Key> {
    // Ctrl-C — обычный выход из терминального приложения; он ведёт себя как `q`, а не как
    // сигнал: raw mode выключил обработку сигналов, и без этой строки Ctrl-C просто не работает.
    if key
        .modifiers
        .contains(ratatui::crossterm::event::KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
    {
        return Some(Key::Char('q'));
    }
    let ctrl = key
        .modifiers
        .contains(ratatui::crossterm::event::KeyModifiers::CONTROL);
    let shift = key
        .modifiers
        .contains(ratatui::crossterm::event::KeyModifiers::SHIFT);
    // Ctrl+Shift+Z — возврат отменённого, и он проверяется ДО общего Ctrl: иначе сочетание ушло бы
    // в модель как Ctrl+'z' и отменяло бы вместо возврата.
    if ctrl && shift && matches!(key.code, KeyCode::Char('z') | KeyCode::Char('Z')) {
        return Some(Key::Redo);
    }
    // Остальные Ctrl-сочетания модель получает как есть: `Ctrl+S` — сохранить в редакторе,
    // `Ctrl+Z` — отменить, `Ctrl+E` — открыть редактор из формы. Гнать их через `Char` значило бы
    // не отличить `s` от `Ctrl+S` и сохранять текст на каждой букве.
    if let (true, KeyCode::Char(c)) = (ctrl, key.code) {
        return Some(Key::Ctrl(c.to_ascii_lowercase()));
    }
    match key.code {
        KeyCode::Char(c) => Some(Key::Char(c)),
        KeyCode::Enter => Some(Key::Enter),
        KeyCode::Esc => Some(Key::Esc),
        KeyCode::Tab => Some(Key::Tab),
        KeyCode::BackTab => Some(Key::BackTab),
        KeyCode::Up => Some(Key::Up),
        KeyCode::Down => Some(Key::Down),
        KeyCode::Left => Some(Key::Left),
        KeyCode::Right => Some(Key::Right),
        KeyCode::Backspace => Some(Key::Backspace),
        KeyCode::PageUp => Some(Key::PageUp),
        KeyCode::PageDown => Some(Key::PageDown),
        // Ctrl+Home/End — весь текст, а не строка: у `Home`/`End` без Ctrl другой смысл, и эти
        // строки обязаны стоять выше общих.
        KeyCode::Home if ctrl => Some(Key::DocStart),
        KeyCode::End if ctrl => Some(Key::DocEnd),
        KeyCode::Home => Some(Key::Home),
        KeyCode::End => Some(Key::End),
        // Insert — отдельная клавиша, а не буква: она не набирается в тексте и потому годится
        // для вставки и на доске, и в карточке.
        KeyCode::Insert => Some(Key::Insert),
        KeyCode::Delete => Some(Key::Delete),
        _ => None,
    }
}

/// Сколько времени два нажатия в одном месте считаются двойным кликом.
///
/// 400 мс — верхняя граница обычного двойного клика; больше — и два отдельных нажатия подряд
/// начинают открывать карточку, чего человек не просил. Своё значение, а не от системы: терминал
/// интервал не сообщает, `MouseEvent` несёт только координаты и вид нажатия.
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);

/// Какую текстовую панель листает прокрутка.
///
/// Две разные панели, а не флаг «это задача или нет»: карточка открыта поверх доски и живёт своей
/// жизнью, описание под канбаном меняется вместе с курсором. Флаг когда-то значил именно это, но
/// имя перестало отвечать смыслу, как только панелей стало две и ни одна из них не «задача».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollTarget {
    /// Карточка узла: единственный полный вид узла.
    Card,
    /// Описание задачи под канбаном.
    Detail,
}

/// Куда поставить окно, чтобы курсор в него попал, — с запасом до края.
///
/// Запас (`SCROLL_MARGIN`) не даёт курсору прилипнуть к рамке: без него видно ровно одну строку
/// впереди, и решение «ехать дальше» принимается вслепую. Запас ограничен половиной окна — в
/// панели на три строки «четыре снизу» не оставили бы места самому списку.
pub fn keep_visible(selected: usize, offset: usize, pane: hits::Pane) -> usize {
    let rows = pane.rows.max(1);
    // Запас — панели, а не правила: у таблицы строка занимает одну экранную строку, у канбана
    // карточка две, и «четыре» там и здесь означают разное расстояние до края.
    let margin = pane.margin.min(rows.saturating_sub(1) / 2);
    let mut offset = offset.min(pane.max);
    // Курсор выше видимой части (с запасом) — окно поднимается ровно настолько, чтобы запас
    // восстановился. Ниже — симметрично.
    if selected < offset + margin {
        offset = selected.saturating_sub(margin);
    }
    let above = rows - 1 - margin;
    if selected > offset + above {
        offset = selected.saturating_sub(above);
    }
    offset.min(pane.max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overview::{Board, BoardColumn, BoardRow};
    use ratatui::crossterm::event::{KeyModifiers, MouseEventKind};

    fn row(id: &str) -> BoardRow {
        BoardRow {
            dot_id: id.to_string(),
            title: format!("узел {id}"),
            priority: "medium".to_string(),
            due_date: None,
            days_overdue: 0,
            lease_holder: None,
            progress: "0%".to_string(),
            deleted: false,
        }
    }

    /// Клик левой кнопкой в точку экрана.
    fn mouse_click(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(ratatui::crossterm::event::MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Двойной клик по строке открывает карточку — то же, что `Enter`.
    ///
    /// Проверяется парой нажатий подряд, а не подделкой времени: настоящий интервал между ними
    /// заведомо меньше порога, и тест видит тот же путь, что и живой человек.
    #[test]
    fn a_double_click_on_a_row_opens_the_card() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1", "DEMO-2"])]));
        app.hits.add(
            ratatui::layout::Rect::new(10, 2, 60, 1),
            super::super::hits::Hit::Row { column: 0, row: 1 },
        );

        // Один клик — только курсор, карточка закрыта.
        assert_eq!(click(&mut app, 20, 2), Outcome::Redraw);
        assert_eq!(
            app.state.mode,
            model::Mode::Board,
            "один клик открыл карточку"
        );
        assert_eq!(app.state.row, 1, "клик не поставил курсор на строку");

        // Второй в том же месте — карточка, как по `Enter`.
        assert_eq!(click(&mut app, 20, 2), Outcome::Redraw);
        assert_eq!(
            app.state.mode,
            model::Mode::Node,
            "двойной клик не открыл карточку"
        );
    }

    /// То же работает в канбане: карточка — такая же строка, и двойной клик открывает узел.
    ///
    /// Проверяется отдельно, потому что вид — разные функции отрисовки: список и канбан строят
    /// попадания независимо, и правка в одной ветке легко не доходит до другой.
    #[test]
    fn a_double_click_on_a_kanban_card_opens_the_card() {
        let mut app = App::new(board(vec![
            ("in_progress", vec!["DEMO-3"]),
            ("todo", vec!["DEMO-1", "DEMO-2"]),
        ]));
        app.state.view = model::View::Kanban;
        // Попадание карточки второй колонки, второй строки — как его строит `draw_kanban`.
        app.hits.add(
            ratatui::layout::Rect::new(40, 4, 20, 2),
            super::super::hits::Hit::Row { column: 1, row: 1 },
        );

        assert_eq!(
            click(&mut app, 45, 5),
            Outcome::Redraw,
            "один клик не поставил курсор"
        );
        assert_eq!(
            app.state.mode,
            model::Mode::Board,
            "один клик открыл карточку"
        );
        assert_eq!(
            (app.state.column, app.state.row),
            (1, 1),
            "курсор не на карточке"
        );

        click(&mut app, 45, 5);
        assert_eq!(
            app.state.mode,
            model::Mode::Node,
            "двойной клик по карточке канбана не открыл узел"
        );
    }

    /// Движение мыши и отпускание кнопки между кликами двойной клик не отменяют.
    ///
    /// Именно так работает живой терминал: захват мыши включает режим 1003, и `Moved` приходит на
    /// любое шевеление, а `Up` — после каждого `Down`. Пока эти события считались «другим
    /// действием», двойной клик не набирался рукой никогда, хотя в тестах без шума проходил.
    #[test]
    fn the_mouse_noise_between_clicks_keeps_the_double_click() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1", "DEMO-2"])]));
        app.hits.add(
            ratatui::layout::Rect::new(10, 2, 60, 1),
            super::super::hits::Hit::Row { column: 0, row: 0 },
        );

        // Первый клик целиком, как его шлёт терминал.
        app.step(Event::Mouse(mouse_click(10, 2)));
        app.step(Event::Mouse(mouse_release(10, 2)));
        // Рука сдвинулась на клетку — `Moved` в режиме 1003.
        app.step(Event::Mouse(mouse_wheel_at(MouseEventKind::Moved, 11, 2)));
        assert_eq!(
            app.state.mode,
            model::Mode::Board,
            "шум открыл карточку раньше второго клика"
        );

        // Второй клик чуть в стороне, но в той же строке экрана.
        app.step(Event::Mouse(mouse_click(11, 2)));
        assert_eq!(
            app.state.mode,
            model::Mode::Node,
            "движение мыши между кликами сломало двойной клик"
        );
    }

    /// Правая кнопка между кликами серию прерывает: это другое действие, а не шум.
    #[test]
    fn the_right_button_between_clicks_breaks_the_double_click() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        app.hits.add(
            ratatui::layout::Rect::new(10, 2, 60, 1),
            super::super::hits::Hit::Row { column: 0, row: 0 },
        );
        app.step(Event::Mouse(mouse_click(10, 2)));
        let mut right = mouse_click(10, 2);
        right.kind = MouseEventKind::Down(MouseButton::Right);
        app.step(Event::Mouse(right));
        app.step(Event::Mouse(mouse_click(10, 2)));
        assert_eq!(
            app.state.mode,
            model::Mode::Board,
            "правая кнопка между кликами не прервала серию"
        );
    }

    /// Экран с длинным списком, нарисованный по-настоящему: карта попаданий нужна для полосы.
    fn drawn_long_board(
        rows: usize,
        height: u16,
    ) -> (App, ratatui::Terminal<ratatui::backend::TestBackend>) {
        let rows: Vec<crate::overview::BoardRow> = (1..=rows)
            .map(|n| crate::overview::BoardRow {
                dot_id: format!("DEMO-{n}"),
                title: format!("задача {n}"),
                priority: "medium".to_string(),
                due_date: None,
                days_overdue: 0,
                lease_holder: None,
                progress: "0%".to_string(),
                deleted: false,
            })
            .collect();
        let mut app = App::new(crate::overview::Board {
            project: "DEMO".to_string(),
            columns: vec![crate::overview::BoardColumn {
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
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, height))
            .expect("terminal");
        redraw(&mut app, &mut terminal);
        (app, terminal)
    }

    /// Перерисовка: попадания ставит кадр, и без него мышь работает по прошлому кадру.
    fn redraw(app: &mut App, terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>) {
        terminal
            .draw(|frame| {
                app.hits = crate::tui::draw(frame, app);
            })
            .expect("draw");
    }

    /// Клик по тексту редактора ставит курсор туда, куда указали.
    ///
    /// Проверяется через настоящий кадр: попадание строит отрисовка, и без неё тест сверял бы
    /// координаты, которых на экране нет.
    #[test]
    fn a_click_places_the_caret_where_it_landed() {
        let (mut app, _terminal) = drawn_editor("первая строка\nвторая\nтретья");

        let (text_x, top) = editor_hit(&app).expect("попадание редактора есть в кадре");
        // Четвёртая клетка второй текстовой строки: «втор|ая» — курсор после четвёртой графемы.
        app.step(Event::Mouse(mouse_click(text_x + 4, top + 1)));
        let buffer = app.editor.as_ref().expect("буфер");
        assert_eq!(buffer.row(), 1, "клик попал не во вторую строку");
        assert_eq!(buffer.col(), 4, "курсор встал не на четвёртую графему");
        assert!(
            app.state.mode == model::Mode::Editor,
            "клик закрыл редактор"
        );
    }

    /// Клик ниже последнего текста ставит курсор в конец последней строки, клик по номерам
    /// строк — в начало строки. Промах не оставляет курсор там, где он был.
    #[test]
    fn clicks_outside_the_text_land_on_a_sensible_edge() {
        let (mut app, _terminal) = drawn_editor("первая\nвторая");

        let (text_x, top) = editor_hit(&app).expect("попадание редактора есть в кадре");
        // Далеко ниже текста: курсор остаётся в тексте, в конце последней строки.
        app.step(Event::Mouse(mouse_click(text_x + 2, top + 20)));
        let buffer = app.editor.as_ref().expect("буфер");
        assert_eq!(buffer.row(), 1, "курсор ушёл за последнюю строку");
        assert_eq!(buffer.col(), 6, "курсор не в конце последней строки");

        // Левее текста, по номерам строк: начало той строки, на которой кликнули.
        app.step(Event::Mouse(mouse_click(text_x - 1, top)));
        let buffer = app.editor.as_ref().expect("буфер");
        assert_eq!(
            (buffer.row(), buffer.col()),
            (0, 0),
            "клик по номеру не дал начала строки"
        );
    }

    /// Экран с открытым редактором и нарисованным кадром: попадания ставит только отрисовка.
    fn drawn_editor(text: &str) -> (App, ratatui::Terminal<ratatui::backend::TestBackend>) {
        let mut app = App::new(crate::overview::Board {
            project: "DEMO".to_string(),
            columns: Vec::new(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        });
        app.state.fields = vec![model::Field {
            label: "описание".to_string(),
            value: text.to_string(),
        }];
        app.state.field = 0;
        app.open_editor();
        // Широкое окно: на узком редактор показывает только предпросмотр, а клик по собранной
        // разметке курсор не ставит — там его и не должно быть.
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).expect("terminal");
        redraw(&mut app, &mut terminal);
        (app, terminal)
    }

    /// Первое попадание редактора в кадре: левый край текста и верхняя видимая строка.
    fn editor_hit(app: &App) -> Option<(u16, u16)> {
        (0..30u16).find_map(|y| {
            (0..160u16).find_map(|x| match app.hits.find(x, y) {
                Some(crate::tui::Hit::EditorText { text_x, top, .. }) => Some((text_x, top)),
                _ => None,
            })
        })
    }

    /// Клик по полосе прокрутки переносит окно на это место.
    ///
    /// Полоса — обещание управления: если по ней нельзя попасть, она показывает, что прокрутить
    /// можно, но делает это только колесо, о котором надо догадаться.
    #[test]
    fn a_click_on_the_scrollbar_jumps_to_that_place() {
        let (mut app, mut terminal) = drawn_long_board(40, 20);
        let bar = app.hits.list;
        assert!(bar.max > 0, "список не прокручивается — тест бессмыслен");

        // Границы полосы берутся у самого кадра, а не считаются здесь: полоса живёт на линии
        // рамки, и её строки зависят от того, сколько места отняли шапка и нижняя строка.
        let x = 119;
        let (top, bottom) = {
            let mut found = None;
            for row in 0..20 {
                if let Some(super::super::hits::Hit::Scrollbar(_)) = app.hits.find(x, row) {
                    found = Some(match found {
                        None => (row, row),
                        Some((top, _)) => (top, row),
                    });
                }
            }
            found.expect("полосы нет в карте попаданий")
        };

        // Сначала вниз: на нуле клик по верху ничего не меняет и правильно отвечает «нечего
        // делать». Проверяется именно переход, а не подтверждение текущего положения.
        assert_eq!(click(&mut app, x, bottom), Outcome::Redraw);
        assert_eq!(app.state.list_scroll, bar.max, "низ полосы — конец списка");

        redraw(&mut app, &mut terminal);
        assert_eq!(click(&mut app, x, top), Outcome::Redraw);
        assert_eq!(app.state.list_scroll, 0, "верх полосы — начало списка");
    }

    /// Клик по полосе в списке на доске из НЕСКОЛЬКИХ колонок не падает и ставит курсор.
    ///
    /// Тут жила настоящая паника: `min > max` из `clamp`. В виде «список» строки всех колонок
    /// показаны подряд, поэтому смещение окна — плоский номер (шестьдесят первая строка доски), а
    /// курсор живёт номером внутри колонки (двадцать первая). Сравнивать их напрямую значит
    /// требовать, чтобы курсор был не меньше шестьдесят первого в колонке из тридцати строк.
    #[test]
    fn a_scrollbar_click_in_a_multi_column_list_does_not_panic() {
        let mut app = App::new(long_board(&[30, 30]));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 20)).expect("terminal");
        redraw(&mut app, &mut terminal);

        let pane = app.hits.list;
        assert!(pane.max > 0, "список не прокручивается — тест бессмыслен");

        // Низ полосы — заведомо дальше, чем строк в первой колонке: это и есть условие паники.
        let bar = (0..20)
            .rev()
            .filter_map(|row| match app.hits.find(119, row) {
                Some(super::super::hits::Hit::Scrollbar(bar)) => Some((row, bar)),
                _ => None,
            })
            .next()
            .expect("полосы нет в карте попаданий");
        assert!(
            bar.1.offset_at(bar.0) > app.state.rows_here(),
            "низ полосы не выходит за первую колонку — паника не воспроизводится"
        );

        // Паника была бы здесь: `clamp` с перевёрнутыми границами.
        app.step(Event::Mouse(mouse_click(119, bar.0)));
        assert_eq!(app.state.list_scroll, pane.max, "окно не уехало в конец");
        assert!(
            app.selected().is_some(),
            "после прокрутки полосой курсор не стоит ни на одной строке"
        );
    }

    /// Полоса колонки канбана: границы зажаты последней строкой колонки, а не плоским номером.
    #[test]
    fn a_kanban_column_scrollbar_keeps_the_cursor_inside_the_column() {
        let mut app = App::new(long_board(&[30, 1]));
        app.state.view = model::View::Kanban;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 20)).expect("terminal");
        redraw(&mut app, &mut terminal);

        let pane = app.hits.columns[0];
        assert!(pane.max > 0, "колонка не прокручивается — тест бессмыслен");
        // Где полоса колонки — знает только кадр: колонки делят ширину доски, и гадать про
        // столбец значило бы проверять свою арифметику вместо раскладки.
        let (x, bottom) = (crate::tui::PANEL_WIDTH..120)
            .flat_map(|x| (0..20).map(move |row| (x, row)))
            .filter(|(x, row)| {
                matches!(
                    app.hits.find(*x, *row),
                    Some(super::super::hits::Hit::Scrollbar(
                        super::super::hits::Bar {
                            pane: super::super::hits::PaneId::Column(0),
                            ..
                        }
                    ))
                )
            })
            .max_by_key(|(_, row)| *row)
            .expect("полосы колонки нет");

        app.step(Event::Mouse(mouse_click(x, bottom)));
        assert_eq!(app.state.column, 0, "курсор ушёл в другую колонку");
        assert!(
            app.state.row < app.state.rows[0],
            "курсор за концом колонки: {} при {} строках",
            app.state.row,
            app.state.rows[0]
        );
    }

    /// Полоса доходит до САМОГО НИЗА: последняя строка списка видна.
    ///
    /// Здесь стоял дефект: отрисовка применяла запас (`keep_visible`) к сохранённому окну, и каждый
    /// кадр отъезжала назад, чтобы оставить запас над курсором. Полоса ставила окно на конец, кадр
    /// возвращал его — и до последней строки было не доехать ни кликом, ни перетаскиванием.
    #[test]
    fn the_scrollbar_reaches_the_last_row() {
        let (mut app, mut terminal) = drawn_long_board(40, 20);
        let pane = app.hits.list;
        assert!(pane.max > 0, "список не прокручивается — тест бессмыслен");
        assert!(
            pane.rows < 40,
            "в окно влезли все строки — прокрутки нет: {}",
            pane.rows
        );

        // Самый низ полосы — последняя строка трека.
        let bottom = (0..20)
            .rev()
            .find(|row| {
                matches!(
                    app.hits.find(119, *row),
                    Some(super::super::hits::Hit::Scrollbar(_))
                )
            })
            .expect("полосы нет");
        click(&mut app, 119, bottom);
        redraw(&mut app, &mut terminal);
        assert_eq!(app.state.list_scroll, pane.max, "окно не встало на конец");

        // И та же проверка ОКНОМ: последняя строка действительно на экране.
        assert_eq!(
            last_row_in_window(&mut app, &mut terminal).as_deref(),
            Some("DEMO-40"),
            "последняя строка списка не видна после прокрутки до низа"
        );
    }

    /// То же, но перетаскиванием: довели ползунок до низа — увидели последнюю строку.
    #[test]
    fn dragging_the_scrollbar_to_the_bottom_reveals_the_last_row() {
        let (mut app, mut terminal) = drawn_long_board(40, 20);
        let bottom = (0..20)
            .rev()
            .find(|row| {
                matches!(
                    app.hits.find(119, *row),
                    Some(super::super::hits::Hit::Scrollbar(_))
                )
            })
            .expect("полосы нет");

        // Зажали в самом верху и потащили вниз до конца трека.
        app.step(Event::Mouse(mouse_click(119, 1)));
        for row in 2..=bottom {
            let mut drag = mouse_click(119, row);
            drag.kind = MouseEventKind::Drag(MouseButton::Left);
            app.step(Event::Mouse(drag));
            redraw(&mut app, &mut terminal);
        }
        app.step(Event::Mouse(mouse_release(119, bottom)));
        assert_eq!(
            app.state.list_scroll, app.hits.list.max,
            "перетаскивание не доехало до конца"
        );
        assert_eq!(
            last_row_in_window(&mut app, &mut terminal).as_deref(),
            Some("DEMO-40"),
            "последняя строка не видна после перетаскивания до низа"
        );
    }

    /// Стрелки влево-вправо в карточке двигают ТАБЛИЦУ, а не окно и не колонки доски.
    #[test]
    fn the_side_arrows_move_the_wide_table() {
        let (mut app, mut terminal) = drawn_wide_comment();
        redraw(&mut app, &mut terminal);
        assert!(
            app.hits.tables_wide.iter().any(|wide| *wide > 0),
            "таблица не шире окна — двигать нечего: {:?}",
            app.hits.tables_wide
        );

        app.step(Event::Key(KeyEvent::new(
            KeyCode::Right,
            KeyModifiers::NONE,
        )));
        assert!(
            app.state.table_hscroll.iter().any(|shift| *shift > 0),
            "стрелка вправо не сдвинула таблицу: {:?}",
            app.state.table_hscroll
        );
        assert_eq!(
            app.state.card_scroll, 0,
            "вбок поехало всё окно, а не таблица"
        );

        let moved = app.state.table_hscroll[0];
        app.step(Event::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE)));
        assert_eq!(
            app.state.table_hscroll[0],
            moved.saturating_sub(4),
            "стрелка влево не вернула таблицу"
        );
    }

    /// Клик по полосе под таблицей ставит её на нужное место, а не прокручивает карточку.
    #[test]
    fn a_click_on_the_band_moves_the_table() {
        let (mut app, mut terminal) = drawn_wide_comment();
        redraw(&mut app, &mut terminal);
        let (band_row, _) = (0..24u16)
            .find_map(|row| match app.hits.find(40, row) {
                Some(super::super::hits::Hit::Scrollbar(bar))
                    if matches!(bar.pane, super::super::hits::PaneId::Table(_)) =>
                {
                    Some((row, bar))
                }
                _ => None,
            })
            .expect("полосы под таблицей нет в карте попаданий");

        click(&mut app, 55, band_row);
        assert!(
            app.state.table_hscroll.first().copied().unwrap_or(0) > 0,
            "клик по полосе не сдвинул таблицу"
        );
        assert_eq!(
            app.state.card_scroll, 0,
            "клик по полосе прокрутил карточку"
        );
    }

    /// Карточка с комментарием, в котором таблица шире окна.
    fn drawn_wide_comment() -> (App, ratatui::Terminal<ratatui::backend::TestBackend>) {
        let mut board = long_board(&[1]);
        board.project = "DEMO".to_string();
        let mut app = App::new(board);
        app.state.mode = model::Mode::Node;
        app.comments = vec![Comment {
            id: 1,
            number: None,
            edited_at: None,
            author: "hermes".to_string(),
            text: "| ключ | инфраструктурная | ответственность |\n|---|---|---|\n| a | разработческая | эксплуатационная |".to_string(),
            created_at: "2026-12-05T10:00:00.000Z".to_string(),
                deleted: false,
        }];
        let terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 24)).expect("terminal");
        (app, terminal)
    }

    /// Последний адрес, который видно в ОКНЕ заданной высоты.
    ///
    /// Именно в окне, а не в кадре `--once`: тот строится по высоте всей доски, все строки влезают,
    /// и проверка «последняя строка видна» проходит даже с дефектом. Высота окна — часть условия.
    fn last_row_in_window(
        app: &mut App,
        terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
    ) -> Option<String> {
        redraw(app, terminal);
        let buffer = terminal.backend().buffer().clone();
        let mut found = None;
        for y in 0..buffer.area().height {
            let line: String = (0..buffer.area().width)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            if let Some(token) = line
                .split_whitespace()
                .find(|token| token.starts_with("DEMO-"))
            {
                found = Some(token.to_string());
            }
        }
        found
    }

    /// Перетаскивание тянет полосу за собой: смещение меняется на каждом движении.
    #[test]
    fn dragging_the_scrollbar_moves_the_window() {
        let (mut app, mut terminal) = drawn_long_board(40, 20);
        let x = 119;
        let (top, bottom) = (1, 17);

        // Зажали на полосе посередине и НЕ отпустили: перетаскивание — это зажатие, и отпускание
        // в конце пути, а не сразу после нажатия. `click` здесь не годится, он шлёт оба события.
        app.step(Event::Mouse(mouse_click(x, (top + bottom) / 2)));
        let middle = app.state.list_scroll;
        assert!(middle > 0, "нажатие на середине не сдвинуло окно: {middle}");

        let mut drag = mouse_click(x, bottom);
        drag.kind = MouseEventKind::Drag(MouseButton::Left);
        app.step(Event::Mouse(drag));
        redraw(&mut app, &mut terminal);
        assert!(
            app.state.list_scroll > middle,
            "перетаскивание не сдвинуло окно: было {middle}, стало {}",
            app.state.list_scroll
        );

        // Отпустили: дальнейшее движение мышью полосу больше не тянет.
        app.step(Event::Mouse(mouse_release(x, bottom)));
        let after = app.state.list_scroll;
        let mut away = mouse_click(x, top);
        away.kind = MouseEventKind::Drag(MouseButton::Left);
        app.step(Event::Mouse(away));
        assert_eq!(
            app.state.list_scroll, after,
            "после отпускания полоса продолжает ехать"
        );
    }

    /// Клик по полосе, когда прокручивать нечего, ничего не делает: полосы там и нет.
    #[test]
    fn a_click_where_there_is_nothing_to_scroll_changes_nothing() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1", "DEMO-2"])]));
        app.hits.list = super::super::hits::Pane {
            rows: 10,
            max: 0,
            margin: crate::tui::model::SCROLL_MARGIN,
        };
        app.hits.add(
            ratatui::layout::Rect::new(119, 1, 1, 10),
            super::super::hits::Hit::Scrollbar(super::super::hits::Bar {
                pane: super::super::hits::PaneId::List,
                track: ratatui::layout::Rect::new(119, 1, 1, 10),
                max: 0,
            }),
        );
        assert_eq!(click(&mut app, 119, 5), Outcome::Ignored);
        assert_eq!(app.state.list_scroll, 0);
    }

    /// Смещение по полосе считается пропорционально, с округлением к ближайшему.
    #[test]
    fn the_scrollbar_maps_rows_to_offsets_evenly() {
        use super::super::hits::Bar;
        let bar = Bar {
            pane: super::super::hits::PaneId::List,
            track: ratatui::layout::Rect::new(119, 2, 1, 11),
            max: 10,
        };
        assert_eq!(bar.offset_at(2), 0, "первая строка полосы — начало");
        assert_eq!(bar.offset_at(7), 5, "середина полосы — середина списка");
        assert_eq!(bar.offset_at(12), 10, "последняя строка — конец");
        // За пределами полосы — ближайший край, а не мусор.
        assert_eq!(bar.offset_at(0), 0);
        assert_eq!(bar.offset_at(40), 10);
    }

    /// Клик по стрелке в заголовке карточки возвращает на доску — то же, что `Esc`.
    #[test]
    fn clicking_the_back_arrow_leaves_the_card() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        app.state.mode = model::Mode::Node;
        // Стрелка живёт в заголовке карточки: первая строка, сразу за левой рамкой.
        app.hits.add(
            ratatui::layout::Rect::new(1, 1, 4, 1),
            super::super::hits::Hit::Back,
        );

        assert_eq!(click(&mut app, 2, 1), Outcome::Redraw);
        assert_eq!(
            app.state.mode,
            model::Mode::Board,
            "стрелка не вернула на доску"
        );
    }

    /// Промах мимо стрелки с карточки не уводит: клик по тексту — не «назад».
    #[test]
    fn a_click_past_the_arrow_stays_in_the_card() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        app.state.mode = model::Mode::Node;
        app.hits.add(
            ratatui::layout::Rect::new(1, 1, 4, 1),
            super::super::hits::Hit::Back,
        );

        // Точка внутри карточки, но ниже заголовка — попаданий там нет вовсе.
        assert_eq!(click(&mut app, 20, 6), Outcome::Ignored);
        assert_eq!(
            app.state.mode,
            model::Mode::Node,
            "промах мимо стрелки закрыл карточку"
        );
    }

    /// Два клика по РАЗНЫМ строкам карточку не открывают: это два выбора, а не двойной клик.
    #[test]
    fn clicks_on_different_rows_are_not_a_double_click() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1", "DEMO-2"])]));
        // Две строки — два попадания: одна область на обе сделала бы тест бессмысленным.
        app.hits.add(
            ratatui::layout::Rect::new(10, 2, 60, 1),
            super::super::hits::Hit::Row { column: 0, row: 0 },
        );
        app.hits.add(
            ratatui::layout::Rect::new(10, 3, 60, 1),
            super::super::hits::Hit::Row { column: 0, row: 1 },
        );
        click(&mut app, 20, 2);
        click(&mut app, 20, 3);
        assert_eq!(
            app.state.mode,
            model::Mode::Board,
            "разные строки открыли карточку"
        );
    }

    /// Колесо между кликами по одному месту двойного клика не делает.
    ///
    /// Колесо сдвигает содержимое: под тем же местом оказывается другая строка, и второе нажатие
    /// относится уже к ней. Без снятия отметки открывалась бы карточка узла, на который человек
    /// не наводился дважды.
    #[test]
    fn the_wheel_between_clicks_breaks_the_double_click() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1", "DEMO-2"])]));
        app.hits.add(
            ratatui::layout::Rect::new(10, 2, 60, 1),
            super::super::hits::Hit::Row { column: 0, row: 0 },
        );
        click(&mut app, 20, 2);
        app.hits.detail = super::super::hits::Pane {
            rows: 4,
            max: 9,
            margin: 0,
        };
        app.step(Event::Mouse(mouse_wheel_at(
            MouseEventKind::ScrollDown,
            20,
            2,
        )));
        click(&mut app, 20, 2);
        assert_eq!(
            app.state.mode,
            model::Mode::Board,
            "колесо между кликами не прервало серию"
        );
    }

    /// Одиночный клик по строке карточку не открывает, даже если до него кликали далеко.
    ///
    /// Порог по времени проверяется отдельно: после паузы то же место — снова один клик.
    #[test]
    fn a_click_after_a_pause_is_not_a_double_click() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        app.hits.add(
            ratatui::layout::Rect::new(10, 2, 60, 1),
            super::super::hits::Hit::Row { column: 0, row: 0 },
        );
        click(&mut app, 20, 2);
        // Двигаем отметку в прошлое — так проверяется именно порог, а не скорость теста.
        app.last_click = app.last_click.map(|(column, row, at)| {
            (
                column,
                row,
                at - DOUBLE_CLICK - std::time::Duration::from_millis(1),
            )
        });
        app.step(Event::Mouse(mouse_click(20, 2)));
        assert_eq!(
            app.state.mode,
            model::Mode::Board,
            "клик после паузы считается двойным"
        );
    }

    /// Отпускание левой кнопки в точке экрана — терминал присылает его после каждого нажатия.
    fn mouse_release(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Up(ratatui::crossterm::event::MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Настоящий клик: нажатие и отпускание, как их присылает терминал с захватом мыши.
    ///
    /// Гонять в тестах одно нажатие нельзя — так проверяется путь, которого в жизни не бывает, и
    /// ошибка «отпускание прерывает серию» остаётся невидимой.
    fn click(app: &mut App, column: u16, row: u16) -> Outcome {
        let pressed = app.step(Event::Mouse(mouse_click(column, row)));
        // Отпускание прогоняется ради побочного действия: оно не должно стирать отметку клика.
        app.step(Event::Mouse(mouse_release(column, row)));
        pressed
    }

    /// Колесо в заданной точке экрана.
    fn mouse_wheel_at(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Колесо: координаты не важны, важно направление.
    fn mouse_wheel(kind: MouseEventKind) -> MouseEvent {
        MouseEvent {
            kind,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn board(columns: Vec<(&str, Vec<&str>)>) -> Board {
        Board {
            project: "DEMO".to_string(),
            columns: columns
                .into_iter()
                .map(|(status, ids)| BoardColumn {
                    status: status.to_string(),
                    count: ids.len(),
                    rows: ids.into_iter().map(row).collect(),
                })
                .collect(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        }
    }

    /// Доска с заданным числом узлов в каждой колонке: `board` берёт список адресов, а здесь
    /// удобнее задать количество.
    fn long_board(sizes: &[usize]) -> Board {
        Board {
            project: "DEMO".to_string(),
            columns: sizes
                .iter()
                .enumerate()
                .map(|(index, size)| BoardColumn {
                    status: if index == 0 {
                        "todo".to_string()
                    } else {
                        format!("status{index}")
                    },
                    count: *size,
                    rows: (0..*size)
                        .map(|n| row(&format!("DEMO-{}", index * 100 + n)))
                        .collect(),
                })
                .collect(),
            overdue: 0,
            leased: 0,
            open: 0,
            done: 0,
            incomplete: 0,
        }
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// Курсор доски указывает на настоящую строку и на настоящий статус колонки.
    #[test]
    fn the_cursor_points_at_a_real_row_and_status() {
        let mut app = App::new(board(vec![
            ("todo", vec!["DEMO-1", "DEMO-2"]),
            ("done", vec![]),
        ]));
        assert_eq!(app.selected().map(|r| r.dot_id.as_str()), Some("DEMO-1"));
        assert_eq!(app.selected_status(), Some("todo"));

        assert_eq!(app.step(key(KeyCode::Char('j'))), Outcome::Redraw);
        assert_eq!(app.selected().map(|r| r.dot_id.as_str()), Some("DEMO-2"));

        assert_eq!(app.step(key(KeyCode::Right)), Outcome::Redraw);
        assert!(
            app.selected().is_none(),
            "в пустой колонке строки нет — и экран обязан это пережить"
        );
        assert_eq!(app.selected_status(), Some("done"));
    }

    /// Отпускание и автоповтор клавиши не двигают курсор: иначе удержание `j` уезжает на десяток
    /// строк.
    #[test]
    fn key_release_and_repeat_are_not_presses() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1", "DEMO-2", "DEMO-3"])]));
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            let event = Event::Key(KeyEvent {
                kind,
                ..KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)
            });
            assert_eq!(
                app.step(event),
                Outcome::Ignored,
                "{kind:?} сдвинуло курсор"
            );
        }
        assert_eq!(app.selected().map(|r| r.dot_id.as_str()), Some("DEMO-1"));
    }

    /// Ресайз перерисовывает кадр.
    #[test]
    fn resize_redraws() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        assert_eq!(app.step(Event::Resize(120, 40)), Outcome::Redraw);
    }

    /// Клик без карты попаданий — не нажатие: кадр ещё не рисовался, и угадывать, куда пришёлся
    /// клик, нельзя. Иначе первый клик после запуска открывал бы случайный узел.
    #[test]
    fn a_click_without_a_frame_does_nothing() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1", "DEMO-2"])]));
        assert_eq!(app.step(Event::Mouse(mouse_click(3, 3))), Outcome::Ignored);
        assert_eq!(
            app.selected().map(|row| row.dot_id.as_str()),
            Some("DEMO-1")
        );
    }

    /// Клик по строке ставит курсор на неё и забирает фокус у панели проектов: человек ткнул в
    /// доску, значит работает с доской.
    #[test]
    fn a_click_selects_the_row_under_the_pointer() {
        let mut app = App::new(board(vec![
            ("todo", vec!["DEMO-1"]),
            ("planned", vec!["DEMO-2", "DEMO-3"]),
        ]));
        app.state.focus = model::Focus::Projects;
        app.hits.add(
            ratatui::layout::Rect::new(0, 5, 40, 1),
            super::super::hits::Hit::Row { column: 1, row: 1 },
        );
        assert_eq!(app.step(Event::Mouse(mouse_click(10, 5))), Outcome::Redraw);
        assert_eq!(app.state.focus, model::Focus::Board);
        assert_eq!(app.state.column, 1);
        assert_eq!(app.state.row, 1);
        assert_eq!(
            app.selected().map(|row| row.dot_id.as_str()),
            Some("DEMO-3")
        );
    }

    /// Клик по карте в том месте, где строки нет (например, по рамке), ничего не меняет.
    #[test]
    fn a_click_between_rows_keeps_the_cursor() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1", "DEMO-2"])]));
        app.hits.add(
            ratatui::layout::Rect::new(0, 5, 40, 1),
            super::super::hits::Hit::Row { column: 0, row: 1 },
        );
        assert_eq!(app.step(Event::Mouse(mouse_click(10, 9))), Outcome::Ignored);
        assert_eq!(
            app.selected().map(|row| row.dot_id.as_str()),
            Some("DEMO-1")
        );
    }

    /// Колесо двигает то же, что `j`/`k`, и по панели проектов тоже.
    #[test]
    fn the_wheel_moves_what_the_keys_move() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1", "DEMO-2", "DEMO-3"])]));
        assert_eq!(
            app.step(Event::Mouse(mouse_wheel(MouseEventKind::ScrollDown))),
            Outcome::Redraw
        );
        assert_eq!(
            app.selected().map(|row| row.dot_id.as_str()),
            Some("DEMO-2")
        );
        assert_eq!(
            app.step(Event::Mouse(mouse_wheel(MouseEventKind::ScrollUp))),
            Outcome::Redraw
        );
        assert_eq!(
            app.selected().map(|row| row.dot_id.as_str()),
            Some("DEMO-1")
        );
    }

    /// Отпускание кнопки и правая кнопка не считаются нажатием: одно нажатие — одно действие.
    #[test]
    fn only_the_left_button_press_counts() {
        use ratatui::crossterm::event::MouseButton;
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1", "DEMO-2"])]));
        app.hits.add(
            ratatui::layout::Rect::new(0, 5, 40, 1),
            super::super::hits::Hit::Row { column: 0, row: 1 },
        );
        // Отпускание в той же точке, где было попадание.
        let mut up = mouse_click(10, 5);
        up.kind = MouseEventKind::Up(MouseButton::Left);
        assert_eq!(app.step(Event::Mouse(up)), Outcome::Ignored);
        // Правая кнопка.
        let mut right = mouse_click(10, 5);
        right.kind = MouseEventKind::Down(MouseButton::Right);
        assert_eq!(app.step(Event::Mouse(right)), Outcome::Ignored);
        assert_eq!(
            app.selected().map(|row| row.dot_id.as_str()),
            Some("DEMO-1")
        );
    }

    /// Клик по панели текста задачи открывает карточку — это то действие, которого ждут от
    /// нажатия на текст.
    #[test]
    fn a_click_on_the_task_text_opens_the_card() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        app.hits.add(
            ratatui::layout::Rect::new(0, 20, 60, 6),
            super::super::hits::Hit::Detail,
        );
        // Открытие карточки в режиме доски — переход режима, а не просьба к библиотеке: за
        // данными ходит не она, а экран.
        assert_eq!(app.step(Event::Mouse(mouse_click(5, 22))), Outcome::Redraw);
        assert_eq!(app.state.mode, Mode::Node);
    }

    /// Клик по проекту в панели переключает доску — тем же путём, что Enter на панели.
    #[test]
    fn a_click_on_a_project_switches_the_board() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        let summary = |key: &str, nodes: i64| crate::project::Summary {
            id: nodes,
            key: key.to_string(),
            name: format!("проект {key}"),
            status: "active".to_string(),
            nodes,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        };
        app.projects = vec![summary("AAA", 1), summary("BBB", 2)];
        app.state.projects = 2;
        app.hits.add(
            ratatui::layout::Rect::new(0, 2, 20, 1),
            super::super::hits::Hit::Project(1),
        );
        assert_eq!(
            app.step(Event::Mouse(mouse_click(3, 2))),
            Outcome::Act(Intent::ProjectOpen)
        );
        assert_eq!(app.state.active, 1);
    }

    /// Клик по пустой части колонки канбана ставит курсор на колонку, не меняя строку за её
    /// пределами.
    #[test]
    fn a_click_on_a_column_lands_on_it() {
        let mut app = App::new(board(vec![
            ("todo", vec!["DEMO-1", "DEMO-2"]),
            ("planned", vec![]),
        ]));
        app.state.row = 1;
        app.hits.add(
            ratatui::layout::Rect::new(50, 4, 30, 20),
            super::super::hits::Hit::Column(1),
        );
        assert_eq!(app.step(Event::Mouse(mouse_click(55, 10))), Outcome::Redraw);
        assert_eq!(app.state.column, 1);
        assert_eq!(
            app.state.row, 0,
            "в пустой колонке курсор обязан схлопнуться в ноль"
        );
    }

    /// Ctrl-C работает как `q`: raw mode выключает обработку сигналов, и без перевода сочетания
    /// в обычную клавишу выход из приложения не работает вовсе.
    #[test]
    fn ctrl_c_is_the_usual_way_out() {
        let ctrl_c = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        assert_eq!(app.step(ctrl_c), Outcome::Quit);
    }

    /// Таблица переводов проверяется целиком: забытая строка — это клавиша, которая молча не
    /// работает, и компилятор об этом не скажет.
    #[test]
    fn every_modelled_key_is_translated() {
        let table = [
            (KeyCode::Enter, Key::Enter),
            (KeyCode::Esc, Key::Esc),
            (KeyCode::Tab, Key::Tab),
            (KeyCode::BackTab, Key::BackTab),
            (KeyCode::Up, Key::Up),
            (KeyCode::Down, Key::Down),
            (KeyCode::Left, Key::Left),
            (KeyCode::Right, Key::Right),
            (KeyCode::Backspace, Key::Backspace),
            (KeyCode::Char('ж'), Key::Char('ж')),
            (KeyCode::Char('/'), Key::Char('/')),
            (KeyCode::PageUp, Key::PageUp),
            (KeyCode::PageDown, Key::PageDown),
            (KeyCode::Home, Key::Home),
            (KeyCode::End, Key::End),
            (KeyCode::Delete, Key::Delete),
        ];
        for (code, expected) in table {
            assert_eq!(
                key_of(KeyEvent::new(code, KeyModifiers::NONE)),
                Some(expected),
                "{code:?}"
            );
        }
        // Сочетания с Ctrl модель получает отдельными клавишами — кроме Ctrl-C, он выше и
        // означает выход. Функциональные клавиши не нужны ни одному экрану.
        for (code, expected) in [
            (KeyCode::Char('s'), Key::Ctrl('s')),
            (KeyCode::Char('z'), Key::Ctrl('z')),
            (KeyCode::Char('e'), Key::Ctrl('e')),
        ] {
            assert_eq!(
                key_of(KeyEvent::new(code, KeyModifiers::CONTROL)),
                Some(expected),
                "{code:?}"
            );
        }
        for code in [KeyCode::F(5), KeyCode::Null] {
            assert_eq!(
                key_of(KeyEvent::new(code, KeyModifiers::NONE)),
                None,
                "{code:?}"
            );
        }
    }

    /// После перечитывания курсор остаётся внутри колонки, даже если узлов стало меньше.
    #[test]
    fn refresh_clamps_the_cursor_into_the_new_board() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-app-{nanos}"));
        let outcome = crate::db::init(&dir, "APP", "app").expect("init");
        let conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");

        let mut app = App::new(board(vec![
            ("todo", vec!["A", "B", "C"]),
            ("done", vec!["D"]),
        ]));
        app.state.row = 2;
        app.state.column = 1;
        app.refresh(&conn, &project).expect("refresh");
        // В новой базе узлов нет вовсе: курсор обязан вернуться в ноль, а не остаться на третьей
        // строке несуществующей колонки.
        assert_eq!(
            (app.state.column, app.state.row),
            (0, 0),
            "курсор вышел за пустую доску"
        );
        assert!(app.selected().is_none());
    }

    /// Сообщение об отказе живёт до первого успешного действия и не копится.
    #[test]
    fn a_message_is_shown_until_it_is_cleared() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        assert!(app.message.is_none());
        app.say("INVALID_TRANSITION: из done только в todo");
        assert_eq!(
            app.message.as_deref(),
            Some("INVALID_TRANSITION: из done только в todo")
        );
        app.clear_message();
        assert!(app.message.is_none());
    }

    /// Подтверждение видно вызывающему только в режиме подтверждения: иначе действие выполнится
    /// дважды — по нажатию и по ответу. И `r` сперва спрашивает ИСХОД, а не подтверждение:
    /// разница между «завершено» и «снято» — это статус узла.
    #[test]
    fn pending_is_visible_only_while_confirming() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        assert_eq!(app.pending(), None);

        assert_eq!(app.step(key(KeyCode::Char('r'))), Outcome::Redraw);
        assert_eq!(app.state.mode, Mode::Outcome, "не открылся выбор исхода");
        assert_eq!(
            app.pending(),
            None,
            "подтверждение спрошено до выбора исхода"
        );

        assert_eq!(
            app.step(key(KeyCode::Char('d'))),
            Outcome::Ask(Intent::CompleteWork)
        );
        assert_eq!(app.pending(), Some(Intent::CompleteWork));

        app.step(key(KeyCode::Esc));
        assert_eq!(app.pending(), None, "отмена оставила вопрос висеть");
        assert_ne!(app.state.mode, Mode::Confirm);
    }

    /// Карточка архивирует и удаляет тем же путём, что CLI: через библиотеку, с сообщением и
    /// перечитыванием доски. Проверяется состояние БАЗЫ, а не возвращённый `Ok`.
    #[test]
    fn the_card_archives_and_deletes_through_the_library() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-card-archive-{nanos}"));
        let outcome = crate::db::init(&dir, "ARC", "arc").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        for title in ["узел в архив", "узел в удаление"] {
            crate::node::create(
                &mut conn,
                &project,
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
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-tui");

        // `A` в карточке спрашивает подтверждение, а не архивирует сразу.
        app.state.mode = Mode::Node;
        assert_eq!(
            app.step(key(KeyCode::Char('A'))),
            Outcome::Ask(Intent::ArchiveNode)
        );
        assert_eq!(
            app.perform(&mut conn, &project, Intent::ArchiveNode),
            Outcome::Redraw
        );
        assert_eq!(app.message.as_deref(), Some("узел в архиве"));
        let archived: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM nodes WHERE archived_at IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .expect("архив");
        assert_eq!(archived, 1, "архив не записан в базу");

        // Удаление возможно только до начала работы, и отказ приходит словами библиотеки.
        app.perform(&mut conn, &project, Intent::DeleteNode);
        let deleted: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM nodes WHERE deleted_at IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .expect("удаление");
        assert_eq!(deleted, 1, "удаление не записано в базу");
    }

    /// Узел по названию: адрес в тесте не угадывается, а берётся там, где его выдал трекер.
    fn by_title(
        conn: &rusqlite::Connection,
        project: &crate::project::Project,
        title: &str,
    ) -> crate::node::Node {
        crate::node::list(conn, project, &crate::node::Filter::default())
            .expect("список")
            .into_iter()
            .find(|node| node.title == title)
            .unwrap_or_else(|| panic!("узел «{title}» не создан"))
    }

    /// `R` в карточке продлевает свою аренду и отказывает на чужой: тихого «продлено» без токена
    /// быть не должно, иначе человек уйдёт работать, а аренда истечёт.
    #[test]
    fn renewing_from_the_card_needs_our_own_lease() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-renew-{nanos}"));
        let outcome = crate::db::init(&dir, "REN", "ren").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        crate::node::create(
            &mut conn,
            &project,
            crate::node::NewNode {
                parent: None,
                title: "узел",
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
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-tui");
        assert!(app.selected().is_some(), "фикстура пуста");

        // Без аренды продлевать нечего.
        app.perform(&mut conn, &project, Intent::RenewLease);
        assert!(
            app.message
                .as_deref()
                .unwrap_or_default()
                .contains("NOT_YOUR_ATTEMPT"),
            "отказ не назван: {:?}",
            app.message
        );

        // Своя аренда — продлевается, и срок сдвигается вперёд.
        app.perform(&mut conn, &project, Intent::Claim);
        let before: String = conn
            .query_row("SELECT expires_at FROM attempts", [], |row| row.get(0))
            .expect("срок");
        app.perform(&mut conn, &project, Intent::RenewLease);
        assert_eq!(app.message.as_deref(), Some("аренда продлена"));
        let after: String = conn
            .query_row("SELECT expires_at FROM attempts", [], |row| row.get(0))
            .expect("срок");
        assert!(after > before, "срок не сдвинулся: {before} -> {after}");
    }

    /// Карточка знает даты и путь дерева, а «изменён» не врёт про комментарий.
    ///
    /// `updated_at` узла комментарий не двигает, поэтому свежий комментарий обязан называться
    /// отдельной строкой — иначе человек прочитает «изменён вчера» про узел, где сегодня
    /// обсуждали решение.
    #[test]
    fn the_card_carries_dates_and_the_worktree() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-card-meta-{nanos}"));
        let outcome = crate::db::init(&dir, "META", "meta").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        let node = crate::node::create(
            &mut conn,
            &project,
            crate::node::NewNode {
                parent: None,
                title: "узел с деревом",
                kind: None,
                description: None,
                priority: None,
                due_date: None,
                estimated_hours: None,
                weight: None,
                source_ref: None,
                branch: None,
                worktree: Some("/srv/worktrees/itt-77"),
                tags: None,
            },
        )
        .expect("node");

        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-tui");
        app.reload_card(&conn, &project).expect("карточка");
        assert_eq!(
            app.meta.worktree.as_deref(),
            Some("/srv/worktrees/itt-77"),
            "путь дерева не доехал до карточки"
        );
        assert!(!app.meta.created_at.is_empty() && !app.meta.updated_at.is_empty());
        assert_eq!(app.meta.commented_at, None, "комментариев ещё нет");

        // Комментарий новее узла — карточка обязана это назвать.
        std::thread::sleep(std::time::Duration::from_millis(5));
        crate::comment::add(&mut conn, &project, &node.dot_id, "решение", "tui")
            .expect("комментарий");
        app.reload_card(&conn, &project).expect("карточка");
        let commented = app
            .meta
            .commented_at
            .as_deref()
            .expect("комментарий не замечен");
        assert!(
            commented > app.meta.updated_at.as_str(),
            "дата комментария не новее узла: {commented} против {}",
            app.meta.updated_at
        );
    }

    /// Вставка по Insert создаёт задачу под тем, на чём стоит курсор: на эпике — в него, на
    /// задаче — соседом. До этого форма всегда отдавала `parent: None`, и с экрана нельзя было
    /// завести ни одной задачи, только корневой эпик.
    #[test]
    fn insert_puts_the_new_node_where_the_cursor_is() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-insert-{nanos}"));
        let outcome = crate::db::init(&dir, "INS", "ins").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        let epic = crate::node::create(
            &mut conn,
            &project,
            crate::node::NewNode {
                parent: None,
                title: "эпик",
                kind: Some(crate::status::Kind::Epic),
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
        .expect("эпик");
        let task = crate::node::create(
            &mut conn,
            &project,
            crate::node::NewNode {
                parent: Some(epic.dot_id.as_str()),
                title: "задача",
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
        .expect("задача");

        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-tui");

        // Курсор на эпике — новый узел станет задачей в нём.
        app.select_by_id(&epic.dot_id);
        app.open_insert(&conn, &project).expect("форма");
        assert_eq!(app.form_parent.as_deref(), Some(epic.dot_id.as_str()));
        app.state.fields[0].value = "первая задача".to_string();
        app.perform(&mut conn, &project, Intent::SubmitForm);
        let child = by_title(&conn, &project, "первая задача");
        assert!(
            child.path.starts_with(&format!("{}.", epic.path)),
            "задача легла не в эпик: {} против {}",
            child.path,
            epic.path
        );

        // Курсор на задаче — новый узел станет её соседом, а не потомком.
        app.select_by_id(&task.dot_id);
        app.open_insert(&conn, &project).expect("форма");
        assert_eq!(app.form_parent.as_deref(), Some(epic.dot_id.as_str()));
        app.state.fields[0].value = "соседняя задача".to_string();
        app.perform(&mut conn, &project, Intent::SubmitForm);
        let sibling = by_title(&conn, &project, "соседняя задача");
        // Сосед — значит тот же РОДИТЕЛЬ, а не тот же адрес: нумерация выдаёт следующий номер.
        let parent_of = |path: &str| path.rsplit_once('.').map(|(head, _)| head.to_string());
        assert_eq!(
            parent_of(&sibling.path),
            parent_of(&task.path),
            "сосед получил другого родителя: {} против {}",
            sibling.path,
            task.path
        );
        assert!(
            !sibling.path.starts_with(&format!("{}.", task.path)),
            "сосед стал потомком"
        );
    }

    /// Полный круг через экран: взять узел, увидеть аренду на доске, завершить работу и увидеть
    /// закрытый узел. Проверяется не «функции вернули Ok», а состояние БАЗЫ и строка состояния:
    /// именно это видит человек.
    #[test]
    fn claim_and_complete_through_the_screen() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-act-app-{nanos}"));
        let outcome = crate::db::init(&dir, "ACT", "act").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        crate::node::create(
            &mut conn,
            &project,
            crate::node::NewNode {
                parent: None,
                title: "узел для экрана",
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

        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-tui");
        assert!(
            app.selected().is_some(),
            "в доске нет узла — фикстура пуста"
        );
        let reference = app.selected().expect("строка").dot_id.clone();

        // Взяли.
        assert_eq!(
            app.perform(&mut conn, &project, Intent::Claim),
            Outcome::Redraw
        );
        assert_eq!(app.message.as_deref(), Some("аренда взята"));
        assert!(
            app.tokens.contains_key(&reference),
            "токен аренды не запомнен: отпустить узел будет нечем"
        );
        let holder: Option<String> = conn
            .query_row(
                "SELECT lease_holder FROM v_node_effective e JOIN nodes n ON n.id = e.id
                  WHERE n.title = 'узел для экрана'",
                [],
                |row| row.get(0),
            )
            .expect("чтение аренды");
        assert_eq!(holder.as_deref(), Some("tui"), "аренда не записана в базу");

        // Завершили.
        assert_eq!(
            app.perform(&mut conn, &project, Intent::CompleteWork),
            Outcome::Redraw
        );
        assert_eq!(app.message.as_deref(), Some("работа завершена"));
        assert!(
            !app.tokens.contains_key(&reference),
            "токен остался после отпускания — второй `r` пошлёт его повторно"
        );
        let status: String = conn
            .query_row(
                "SELECT status FROM nodes WHERE title = 'узел для экрана'",
                [],
                |row| row.get(0),
            )
            .expect("статус");
        assert_eq!(status, "done", "завершение не закрыло узел");
    }

    /// Отпускание без токена — названный отказ в строке состояния, а не паника и не тишина.
    #[test]
    fn releasing_without_a_token_explains_itself() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-act-nokey-{nanos}"));
        let outcome = crate::db::init(&dir, "NOK", "nok").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        crate::node::create(
            &mut conn,
            &project,
            crate::node::NewNode {
                parent: None,
                title: "чужой узел",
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
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-tui");

        app.perform(&mut conn, &project, Intent::CompleteWork);
        let message = app.message.clone().unwrap_or_default();
        assert!(
            message.starts_with("NOT_YOUR_ATTEMPT"),
            "отказ не назван кодом: {message}"
        );
        assert!(
            message.len() > "NOT_YOUR_ATTEMPT".len() + 2,
            "у отказа нет подсказки: {message}"
        );
    }

    /// Действие при пустой доске не падает и не пишет в базу.
    #[test]
    fn acting_without_a_selected_node_says_so() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-act-empty-{nanos}"));
        let outcome = crate::db::init(&dir, "EMP", "emp").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-tui");
        assert!(app.selected().is_none(), "фикстура не пуста");

        assert_eq!(
            app.perform(&mut conn, &project, Intent::Claim),
            Outcome::Redraw
        );
        assert_eq!(app.message.as_deref(), Some("под курсором нет узла"));
        let attempts: i64 = conn
            .query_row("SELECT COUNT(*) FROM attempts", [], |row| row.get(0))
            .expect("count");
        assert_eq!(attempts, 0, "действие без узла записало аренду");
    }

    /// После действия курсор остаётся на ТОМ ЖЕ УЗЛЕ, а не на тех же координатах.
    ///
    /// Взятый в работу узел переезжает в колонку `in_progress`, и курсор, оставленный на прежних
    /// координатах, оказывается на соседе. В живом прогоне это выглядело так: человек нажимал `r`
    /// сразу после `c` и получал `NOT_YOUR_ATTEMPT` — отпускался не тот узел.
    #[test]
    fn the_cursor_follows_the_node_after_it_moves() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-act-follow-{nanos}"));
        let outcome = crate::db::init(&dir, "FLW", "flw").expect("init");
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

        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-tui");
        // Курсор на ПЕРВЫЙ узел списка.
        app.state.column = 0;
        app.state.row = 0;
        let chosen = app.selected().expect("строка").dot_id.clone();

        app.perform(&mut conn, &project, Intent::Claim);
        assert_eq!(
            app.selected().map(|row| row.dot_id.clone()),
            Some(chosen.clone()),
            "курсор уехал на другой узел после взятия в работу"
        );
        assert!(
            app.tokens.contains_key(&chosen),
            "токен записан под другим адресом"
        );

        // И отпускание работает без повторного поиска узла.
        app.perform(&mut conn, &project, Intent::CompleteWork);
        assert_eq!(app.message.as_deref(), Some("работа завершена"));
        let status: String = conn
            .query_row(
                "SELECT status FROM nodes WHERE id = (SELECT node_id FROM attempts ORDER BY id DESC LIMIT 1)",
                [],
                |row| row.get(0),
            )
            .expect("статус");
        assert_eq!(status, "done", "завершение не закрыло узел");
    }

    /// Цепочка «клавиша → намерение → действие» целиком, как в цикле: `c`, `r`, `d`, `y`.
    ///
    /// Тесты модели и тесты действий по отдельности зелёные, а связка проверяется только здесь:
    /// именно в ней жил дефект — после взятия в работу узел переезжает в другую колонку, и
    /// отпускание уходило по адресу СОСЕДА (`NOT_YOUR_ATTEMPT` на верном нажатии).
    #[test]
    fn the_key_chain_claims_and_completes_the_same_node() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-act-chain-{nanos}"));
        let outcome = crate::db::init(&dir, "CHN", "chain").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        for title in ["первый", "второй", "третий"] {
            crate::node::create(
                &mut conn,
                &project,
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
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-chain");
        app.state.column = 0;
        app.state.row = 1;
        let chosen = app.selected().expect("строка").dot_id.clone();

        // Клавиша `c`.
        assert_eq!(
            app.step(key(KeyCode::Char('c'))),
            Outcome::Act(Intent::Claim)
        );
        app.perform(&mut conn, &project, Intent::Claim);
        assert_eq!(
            app.selected().map(|row| row.dot_id.clone()),
            Some(chosen.clone()),
            "после взятия курсор ушёл с узла"
        );

        // `r` — выбор исхода, `d` — завершение, `y` — подтверждение.
        assert_eq!(app.step(key(KeyCode::Char('r'))), Outcome::Redraw);
        let ask = app.step(key(KeyCode::Char('d')));
        assert_eq!(ask, Outcome::Ask(Intent::CompleteWork));
        let act = app.step(key(KeyCode::Char('y')));
        assert_eq!(act, Outcome::Act(Intent::CompleteWork));
        app.perform(&mut conn, &project, Intent::CompleteWork);

        assert_eq!(
            app.message.as_deref(),
            Some("работа завершена"),
            "цепочка не дошла до завершения"
        );
        let status: String = conn
            .query_row(
                "SELECT status FROM nodes WHERE title = (SELECT title FROM nodes WHERE path = ?1)",
                [&chosen.split('-').next_back().expect("путь")],
                |row| row.get(0),
            )
            .unwrap_or_else(|_| {
                conn.query_row(
                    "SELECT status FROM nodes WHERE id =
                       (SELECT node_id FROM attempts WHERE token IS NOT NULL
                         ORDER BY id DESC LIMIT 1)",
                    [],
                    |row| row.get(0),
                )
                .expect("статус")
            });
        assert_eq!(status, "done", "узел не закрыт: {status}");
    }

    /// `s` на живой доске: список из матрицы, номер, подтверждение, запись в базу.
    ///
    /// Проверяется и то, что статус узла ЭПИКА не получает `todo`: вид узла приходит из базы
    /// отдельным запросом, и ошибка в нём дала бы список, которого матрица не разрешает.
    #[test]
    fn the_status_key_writes_the_chosen_status() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-status-key-{nanos}"));
        let outcome = crate::db::init(&dir, "STK", "stk").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        let created = crate::node::create(
            &mut conn,
            &project,
            crate::node::NewNode {
                parent: None,
                title: "узел со статусом",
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

        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-status");
        app.load_kinds(&conn, &project).expect("виды узлов");
        assert_eq!(
            app.kind_here(),
            crate::status::Kind::Epic,
            "корневой узел должен быть эпиком"
        );

        // Открыли выбор.
        assert_eq!(app.step(key(KeyCode::Char('s'))), Outcome::Redraw);
        assert_eq!(app.state.mode, Mode::Status);
        assert!(
            !app.state.statuses.is_empty(),
            "список допустимых переходов пуст"
        );
        // Список совпадает с матрицей минус текущий статус: экран показывает то, что разрешено
        // библиотекой, и не добавляет от себя ни одного перехода.
        let expected: Vec<String> =
            crate::status::allowed_next(crate::status::Status::Idea, crate::status::Kind::Epic)
                .into_iter()
                .filter(|status| *status != crate::status::Status::Idea)
                .map(|status| status.as_str().to_string())
                .collect();
        assert_eq!(
            app.state.statuses, expected,
            "список экрана разошёлся с матрицей"
        );

        // Выбрали первый и подтвердили.
        let first = app.state.statuses[0].clone();
        assert_eq!(
            app.step(key(KeyCode::Char('1'))),
            Outcome::Ask(Intent::ApplyStatus)
        );
        assert_eq!(
            app.step(key(KeyCode::Char('y'))),
            Outcome::Act(Intent::ApplyStatus)
        );
        app.perform(&mut conn, &project, Intent::ApplyStatus);
        assert_eq!(app.message.as_deref(), Some("статус изменён"));

        let status: String = conn
            .query_row(
                "SELECT status FROM nodes WHERE id = ?1",
                [created.id],
                |row| row.get(0),
            )
            .expect("статус");
        assert_eq!(status, first, "записан не выбранный статус");
    }

    /// Отказ перехода уходит в строку состояния, а не выходит из цикла: недопустимая пара
    /// набирается и через номер, если список устарел между чтением и нажатием.
    #[test]
    fn a_refused_transition_explains_itself() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-status-refuse-{nanos}"));
        let outcome = crate::db::init(&dir, "STR", "str").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        crate::node::create(
            &mut conn,
            &project,
            crate::node::NewNode {
                parent: None,
                title: "узел",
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
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-refuse");
        // Список, которого матрица не даёт: переход `idea → done` недопустим.
        app.state.chosen_status = Some("done".to_string());
        app.perform(&mut conn, &project, Intent::ApplyStatus);
        let message = app.message.clone().unwrap_or_default();
        assert!(
            message.starts_with("INVALID_TRANSITION"),
            "отказ не назван кодом: {message}"
        );
        assert!(
            message.len() > "INVALID_TRANSITION".len() + 2,
            "у отказа нет подсказки: {message}"
        );
    }

    /// Переключение проекта на экране: доска, счётчики и вид узлов становятся чужими.
    ///
    /// Проверяется на базе из ДВУХ проектов: на одном переключение нечем проверить — любая
    /// ошибка «взять первый» даёт верный ответ.
    #[test]
    fn switching_the_project_changes_the_board() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-switch-{nanos}"));
        let outcome = crate::db::init(&dir, "ONE", "one").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let one = crate::project::first_project(&conn).expect("project");
        create(&mut conn, &one, "узел первого");
        let second = crate::project::create(&mut conn, "TWO", Some("второй")).expect("create");
        create(&mut conn, &second, "узел второго А");
        create(&mut conn, &second, "узел второго Б");

        let projects = crate::project::list(&conn).expect("projects");
        assert_eq!(projects.len(), 2, "фикстура не из двух проектов");
        let board = crate::overview::board(&conn, &one).expect("board");
        let mut app = App::with_projects(board, "sess", projects, 0, one.clone());
        assert_eq!(app.project_key(), "ONE");
        assert_eq!(app.state.rows_here(), 1, "в первом проекте один узел");

        app.switch_project(&conn, 1).expect("switch");
        assert_eq!(app.project_key(), "TWO");
        assert_eq!(app.state.active, 1);
        assert_eq!(
            app.state.rows_here(),
            2,
            "доска второго проекта не перечитана: строк {}",
            app.state.rows_here()
        );
        assert_eq!(app.board.project, "TWO", "шапка показывает чужой проект");
        assert!(
            app.kinds.keys().all(|key| key.starts_with("TWO-")),
            "виды узлов остались от первого проекта: {:?}",
            app.kinds.keys().collect::<Vec<_>>()
        );
        assert!(
            app.tokens.is_empty(),
            "аренды первого проекта уехали во второй"
        );
        assert_eq!(
            (app.state.column, app.state.row),
            (0, 0),
            "курсор перенесён на прежние координаты чужой доски"
        );
    }

    fn create(conn: &mut rusqlite::Connection, project: &crate::project::Project, title: &str) {
        crate::node::create(
            conn,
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

    /// Переключение на несуществующий номер ничего не ломает: экран остаётся на месте.
    #[test]
    fn switching_to_a_missing_index_changes_nothing() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-switch2-{nanos}"));
        let outcome = crate::db::init(&dir, "SOLO", "solo").expect("init");
        let conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let solo = crate::project::first_project(&conn).expect("project");
        let projects = crate::project::list(&conn).expect("projects");
        let board = crate::overview::board(&conn, &solo).expect("board");
        let mut app = App::with_projects(board, "sess", projects, 0, solo);
        app.switch_project(&conn, 7)
            .expect("переключение на пустой номер");
        assert_eq!(
            app.project_key(),
            "SOLO",
            "проект сменился на несуществующий"
        );
        assert_eq!(app.state.active, 0);
    }

    /// Цепочка переключения проекта клавишами: `Tab` → `j` → `Enter` → `Act` → новая доска.
    ///
    /// Проверяется именно цепочка: `switch_project` сам по себе работает (тест выше), а вот
    /// доводит ли до него нажатие — вопрос отдельный. В живом прогоне ответ был «нет», и по
    /// кадру это не видно: экран оставался на прежнем проекте без единого сообщения.
    #[test]
    fn the_key_chain_switches_the_project() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-switch-chain-{nanos}"));
        let outcome = crate::db::init(&dir, "AAA", "aaa").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let first = crate::project::first_project(&conn).expect("project");
        create(&mut conn, &first, "узел первого");
        let second = crate::project::create(&mut conn, "BBB", Some("второй")).expect("create");
        create(&mut conn, &second, "узел второго");

        let projects = crate::project::list(&conn).expect("projects");
        let board = crate::overview::board(&conn, &first).expect("board");
        let mut app = App::with_projects(board, "sess", projects, 0, first);

        assert_eq!(app.step(key(KeyCode::Tab)), Outcome::Redraw);
        assert_eq!(
            app.state.focus,
            model::Focus::Projects,
            "Tab не перевёл фокус"
        );
        assert_eq!(app.step(key(KeyCode::Char('j'))), Outcome::Redraw);
        assert_eq!(app.state.active, 1, "j не сдвинул выбор проекта");

        let act = app.step(key(KeyCode::Enter));
        assert_eq!(
            act,
            Outcome::Act(Intent::ProjectOpen),
            "Enter на панели не попросил переключение"
        );
        let project = app.project.clone().expect("проект");
        app.perform(&mut conn, &project, Intent::ProjectOpen);
        assert_eq!(app.project_key(), "BBB", "проект не переключился");
        assert_eq!(app.board.project, "BBB");
    }

    /// Форма создаёт узел: значения из полей попадают в базу, пустое необязательное — не попадает.
    #[test]
    fn the_form_creates_a_node() {
        let (mut conn, project) = simple("form-create");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-form");
        app.open_create();
        assert_eq!(app.state.mode, Mode::Form);
        assert_eq!(app.state.fields.len(), 5, "полей в форме не пять");
        // Задача, а не эпик: именно на задаче работает гейт оценки, и проверка ниже имеет смысл
        // только для неё.
        app.form_parent = Some("EDT-1".to_string());

        // Вводим посимвольно, как человек: значение идёт в ТЕКУЩЕЕ поле.
        for c in "новая задача".chars() {
            app.state.apply(model::Intent::Type(c));
        }
        app.state.apply(model::Intent::FieldNext); // описание
        app.state.apply(model::Intent::FieldNext); // приоритет
        app.state.apply(model::Intent::FieldNext); // срок: оставляем пустым
        app.state.apply(model::Intent::FieldNext); // оценка
        assert_eq!(app.state.field, 4);
        for c in "3".chars() {
            app.state.apply(model::Intent::Type(c));
        }

        let note = app.perform(&mut conn, &project, Intent::SubmitForm);
        assert_eq!(note, Outcome::Redraw);
        assert_eq!(app.message.as_deref(), Some("узел создан"));
        assert_eq!(app.state.mode, Mode::Board, "форма не закрылась");

        let (title, description, priority, due, estimate): (
            String,
            Option<String>,
            String,
            Option<String>,
            Option<f64>,
        ) = conn
            .query_row(
                "SELECT title, description, priority, due_date, estimated_hours
                 FROM nodes WHERE title = 'новая задача'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .expect("созданный узел");
        assert_eq!(title, "новая задача");
        assert_eq!(description, None, "пустое описание записано строкой");
        assert_eq!(priority, "medium", "приоритет по умолчанию не сохранён");
        assert_eq!(due, None, "пустой срок записан");
        assert_eq!(estimate, Some(3.0), "оценка из формы не попала в базу");

        // Узел, заведённый на экране, обязан браться в работу: гейт оценки стоит на захвате.
        let dot_id: String = conn
            .query_row(
                "SELECT p.key || '-' || n.seq FROM nodes n JOIN projects p ON p.id = n.project_id
                 WHERE n.title = 'новая задача'",
                [],
                |row| row.get(0),
            )
            .expect("адрес узла");
        crate::lease::claim(
            &mut conn,
            &project,
            &dot_id,
            &crate::lease::ClaimRequest {
                holder: "tui-test",
                ttl_seconds: 60,
                steal: false,
                force: false,
                checkpoint: None,
                reservations: Vec::new(),
            },
        )
        .expect("задача с оценкой берётся в работу");
    }

    /// Редактор возвращает текст в то поле, из которого открыт, и не трогает поле при отмене.
    #[test]
    fn the_editor_returns_multiline_text_into_its_field() {
        let (mut conn, project) = simple("editor-round");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-editor");
        app.open_create();
        app.state.apply(model::Intent::FieldNext); // описание
        assert_eq!(app.state.fields[app.state.field].label, "описание");

        app.perform(&mut conn, &project, Intent::EditText);
        assert_eq!(app.state.mode, Mode::Editor, "редактор не открылся");
        assert!(
            app.editor.is_some(),
            "буфер не создан: печатать будет некуда"
        );

        for c in "первая строка".chars() {
            app.perform(&mut conn, &project, Intent::Editor(model::Key::Char(c)));
        }
        app.perform(&mut conn, &project, Intent::Editor(model::Key::Enter));
        for c in "вторая".chars() {
            app.perform(&mut conn, &project, Intent::Editor(model::Key::Char(c)));
        }
        app.perform(&mut conn, &project, Intent::Editor(model::Key::Ctrl('s')));

        assert_eq!(
            app.state.mode,
            Mode::Form,
            "после записи не вернулись в форму"
        );
        assert!(app.editor.is_none(), "буфер остался открытым");
        assert_eq!(
            app.field("описание"),
            Some("первая строка\nвторая"),
            "перевод строки потерялся по дороге"
        );

        // Отмена после правок спрашивает подтверждение: случайный Esc иначе стоил бы абзаца.
        app.perform(&mut conn, &project, Intent::EditText);
        for c in "лишнее".chars() {
            app.perform(&mut conn, &project, Intent::Editor(model::Key::Char(c)));
        }
        app.perform(&mut conn, &project, Intent::Editor(model::Key::Esc));
        assert_eq!(
            app.state.mode,
            Mode::Confirm,
            "Esc с изменениями закрыл редактор молча"
        );
        app.state.apply(model::Intent::Confirm);
        app.perform(&mut conn, &project, Intent::EditorDiscard);
        assert_eq!(app.state.mode, Mode::Form);
        assert!(app.editor.is_none(), "буфер пережил отказ");
        assert_eq!(
            app.field("описание"),
            Some("первая строка\nвторая"),
            "Esc переписал поле"
        );

        // Без правок Esc закрывает сразу: спрашивать не о чем.
        app.perform(&mut conn, &project, Intent::EditText);
        app.perform(&mut conn, &project, Intent::Editor(model::Key::Esc));
        assert_eq!(
            app.state.mode,
            Mode::Form,
            "Esc без правок потребовал подтверждения"
        );
    }

    /// Редактор не открывается на полях, которых многострочность не касается: перевод строки в
    /// названии схема не примет, и предлагать его значит вести человека к отказу.
    #[test]
    fn the_editor_refuses_a_field_that_cannot_hold_lines() {
        let (mut conn, project) = simple("editor-refuse");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-editor");
        app.open_create();
        assert_eq!(app.state.fields[app.state.field].label, "название");

        app.perform(&mut conn, &project, Intent::EditText);
        assert_eq!(app.state.mode, Mode::Form, "редактор открылся на названии");
        assert!(
            app.message
                .as_deref()
                .unwrap_or_default()
                .contains("описания и текста"),
            "отказ не назван: {:?}",
            app.message
        );
    }

    /// Комментарий правится с экрана: номер открывает редактор, Ctrl+S пишет в базу.
    ///
    /// Дата создания остаётся прежней — правка не переписывает историю, — а признак правки
    /// появляется из журнала.
    #[test]
    fn a_comment_is_edited_from_the_card() {
        let (mut conn, project) = simple("comment-edit");
        let node = crate::node::resolve(&conn, &project, "EDT-1").expect("узел");
        crate::comment::add(&mut conn, &project, &node.dot_id, "старый текст", "hermes")
            .expect("комментарий");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-comment-edit");
        app.state.mode = Mode::Node;
        app.reload_card(&conn, &project).expect("карточка");

        let before = app
            .comments
            .first()
            .expect("комментарий в карточке")
            .created_at
            .clone();
        assert_eq!(app.comments[0].number, Some(1), "номер не поставлен");

        app.perform(&mut conn, &project, Intent::EditComment(0));
        assert_eq!(app.state.mode, Mode::Editor, "редактор не открылся");
        assert_eq!(
            app.editor.as_ref().map(|buffer| buffer.text()),
            Some("старый текст".to_string()),
            "в редактор попал не тот текст"
        );

        // Дописываем в конец и сохраняем.
        app.perform(&mut conn, &project, Intent::Editor(model::Key::DocEnd));
        for c in " — правка".chars() {
            app.perform(&mut conn, &project, Intent::Editor(model::Key::Char(c)));
        }
        app.perform(&mut conn, &project, Intent::Editor(model::Key::Ctrl('s')));
        assert_eq!(
            app.state.mode,
            Mode::Node,
            "после записи не вернулись в карточку"
        );

        // В базе: текст новый, дата создания прежняя, правка в журнале.
        let comments = crate::comment::list(&conn, &project, &node.dot_id, false).expect("список");
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].content, "старый текст — правка");
        assert_eq!(
            comments[0].created_at, before,
            "правка переписала дату создания"
        );
        assert!(
            comments[0].edited_at.is_some(),
            "правка не попала в журнал: {:?}",
            comments[0]
        );

        // И в карточке он теперь помечен как правленый.
        app.reload_card(&conn, &project).expect("карточка");
        assert!(
            app.comments[0].edited_at.is_some(),
            "карточка не знает, что комментарий правили"
        );
    }

    /// Удаление с экрана: `x` спрашивает номер, подтверждение удаляет мягко, цифра возвращает.
    ///
    /// Проверяется вся цепочка, потому что порознь её половины выглядят рабочими: взвод без
    /// вопроса удалял бы с одного нажатия, а удаление без показа удалённого делало бы возврат
    /// невозможным с экрана — то есть задача сводилась бы к «удалить и пойти в CLI».
    #[test]
    fn a_comment_is_deleted_with_a_question_and_restored_by_its_number() {
        let (mut conn, project) = simple("comment-delete");
        let node = crate::node::resolve(&conn, &project, "EDT-1").expect("узел");
        crate::comment::add(&mut conn, &project, &node.dot_id, "спорный текст", "hermes")
            .expect("комментарий");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-comment-delete");
        app.state.mode = Mode::Node;
        app.reload_card(&conn, &project).expect("карточка");
        assert_eq!(app.comments.len(), 1);

        // `x` не удаляет, а спрашивает номер.
        app.perform(
            &mut conn,
            &project,
            Intent::ArmCard(model::CardAction::Delete),
        );
        assert!(
            !app.comments[0].deleted,
            "взвод удалил комментарий без цифры"
        );
        assert!(
            app.message.as_deref().unwrap_or_default().contains("1-1"),
            "подсказка не назвала номера: {:?}",
            app.message
        );

        // Цифра взводит вопрос, а не удаляет.
        app.perform(&mut conn, &project, Intent::EditComment(0));
        assert_eq!(app.state.mode, Mode::Confirm, "удаление без подтверждения");
        assert_eq!(
            app.pending(),
            Some(Intent::DeleteComment(0)),
            "подтверждается не удаление"
        );
        assert_eq!(
            crate::comment::list(&conn, &project, &node.dot_id, false)
                .expect("список")
                .len(),
            1,
            "комментарий удалён до ответа"
        );

        // `y` отвечает модели, и та возвращает намерение — его исполняет экран.
        let confirmed = app.state.apply(Intent::Confirm);
        assert_eq!(
            confirmed,
            model::Outcome::Act(Intent::DeleteComment(0)),
            "подтверждение не вернуло удаление"
        );
        app.perform(&mut conn, &project, Intent::DeleteComment(0));
        assert_eq!(
            crate::comment::list(&conn, &project, &node.dot_id, false)
                .expect("список")
                .len(),
            0,
            "живой список не опустел"
        );
        app.reload_card(&conn, &project).expect("карточка");
        assert_eq!(app.comments.len(), 1, "удалённый пропал из карточки");
        assert!(app.comments[0].deleted, "пометки «удалён» нет");
        assert_eq!(app.comments[0].number, Some(1), "номер у удалённого снят");
        assert_eq!(
            app.meta.commented_at, None,
            "удалённый комментарий остался датой в шапке карточки"
        );

        // Цифра на удалённом возвращает текст: правки в удалённом нет.
        let created = app.comments[0].created_at.clone();
        app.perform(&mut conn, &project, Intent::EditComment(0));
        let back = crate::comment::list(&conn, &project, &node.dot_id, false).expect("список");
        assert_eq!(back.len(), 1, "комментарий не вернулся");
        assert_eq!(
            back[0].content, "спорный текст",
            "текст потерян при возврате"
        );
        assert_eq!(
            back[0].created_at, created,
            "возврат переписал дату создания"
        );
        app.reload_card(&conn, &project).expect("карточка");
        assert!(!app.comments[0].deleted, "пометка осталась после возврата");
    }

    /// Взвод снимается первой же другой клавишей: иначе `x`, нажатый минуту назад, сработал бы
    /// при следующей правке — и правка стала бы удалением.
    #[test]
    fn arming_a_delete_survives_only_until_the_next_key() {
        let (mut conn, project) = simple("comment-arm");
        let node = crate::node::resolve(&conn, &project, "EDT-1").expect("узел");
        crate::comment::add(&mut conn, &project, &node.dot_id, "текст", "hermes").expect("комм.");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-comment-arm");
        app.state.mode = Mode::Node;
        app.reload_card(&conn, &project).expect("карточка");

        app.perform(
            &mut conn,
            &project,
            Intent::ArmCard(model::CardAction::Delete),
        );
        app.perform(&mut conn, &project, Intent::ScrollDown);
        assert_eq!(
            app.state.card_action,
            model::CardAction::Edit,
            "взвод пережил постороннюю клавишу"
        );

        app.perform(&mut conn, &project, Intent::EditComment(0));
        assert_eq!(
            app.state.mode,
            Mode::Editor,
            "после снятого взвода цифра не открыла правку"
        );
    }

    /// Замечание линтера — уведомление, а не гейт: текст записывается сразу, а число замечаний и
    /// первое из них называются в строке состояния.
    ///
    /// Проверяется именно ОТСУТСТВИЕ вопроса: подтверждение здесь было бы гейтом, а гейт на
    /// содержимом заставляет обходить инструмент — тогда линтер не учит ничему.
    #[test]
    fn a_lint_finding_is_reported_but_does_not_block_saving() {
        let (mut conn, project) = simple("lint-warn");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-lint");
        app.open_create();
        app.state.apply(model::Intent::Type('x')); // название, чтобы узел прошёл валидацию
        app.state.apply(model::Intent::FieldNext);
        assert_eq!(app.state.fields[app.state.field].label, "описание");
        app.perform(&mut conn, &project, Intent::EditText);

        // Незакрытый блок кода — замечание есть, и оно на второй строке.
        for c in "первая\n```\nкод".chars() {
            let key = if c == '\n' {
                model::Key::Enter
            } else {
                model::Key::Char(c)
            };
            app.perform(&mut conn, &project, Intent::Editor(key));
        }
        app.perform(&mut conn, &project, Intent::Editor(model::Key::Ctrl('s')));

        assert_eq!(
            app.state.mode,
            Mode::Form,
            "замечание заперло запись: {:?}",
            app.message
        );
        assert_eq!(
            app.field("описание"),
            Some("первая\n```\nкод"),
            "текст записан не тот"
        );
        let message = app.message.clone().unwrap_or_default();
        assert!(message.contains("замечаний"), "{message}");
        assert!(message.contains("unclosed-fence"), "{message}");
        assert!(message.contains("строка 2"), "{message}");
    }

    /// Пустой текст не сохраняется: удаление — отдельное действие, и стереть комментарий
    /// «протиранием» текста не должно получаться случайно.
    #[test]
    fn an_empty_comment_is_not_saved_from_the_editor() {
        let (mut conn, project) = simple("comment-empty");
        let node = crate::node::resolve(&conn, &project, "EDT-1").expect("узел");
        crate::comment::add(&mut conn, &project, &node.dot_id, "текст", "hermes").expect("комм");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-comment-empty");
        app.state.mode = Mode::Node;
        app.reload_card(&conn, &project).expect("карточка");
        app.perform(&mut conn, &project, Intent::EditComment(0));

        for _ in 0..5 {
            app.perform(&mut conn, &project, Intent::Editor(model::Key::Backspace));
        }
        app.perform(&mut conn, &project, Intent::Editor(model::Key::Ctrl('s')));

        assert_eq!(
            app.state.mode,
            Mode::Editor,
            "редактор закрылся на пустом тексте"
        );
        assert!(
            app.message
                .as_deref()
                .unwrap_or_default()
                .contains("пустой"),
            "отказ не назван: {:?}",
            app.message
        );
        let comments = crate::comment::list(&conn, &project, &node.dot_id, false).expect("список");
        assert_eq!(comments[0].content, "текст", "текст всё-таки переписан");
    }

    /// Запись формы без единой правки не трогает узел: `updated_at` — это «когда над задачей
    /// работали», и «нажал Enter, ничего не изменив» работой не является. Проверка через паузу:
    /// без неё тест прошёл бы и на записи, случившейся в ту же миллисекунду.
    #[test]
    fn submitting_an_unchanged_form_does_not_touch_the_node() {
        let (mut conn, project) = simple("form-nochange");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-nochange");
        app.open_edit(&conn, &project).expect("открыть правку");
        let read = |conn: &rusqlite::Connection| -> String {
            conn.query_row(
                "SELECT updated_at FROM nodes WHERE title = 'исходный узел'",
                [],
                |row| row.get(0),
            )
            .expect("updated_at")
        };
        let before = read(&conn);
        std::thread::sleep(std::time::Duration::from_millis(20));
        app.perform(&mut conn, &project, Intent::SubmitForm);
        assert_eq!(
            app.state.mode,
            Mode::Board,
            "форма не закрылась: {:?}",
            app.message
        );
        assert_eq!(read(&conn), before, "метка узла сдвинулась без правок");
    }

    /// Пустое название отбивает библиотека, и это видно в строке состояния, а запись не идёт.
    #[test]
    fn an_empty_title_is_refused_by_the_library() {
        let (mut conn, project) = simple("form-empty");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-form");
        app.open_create();
        app.perform(&mut conn, &project, Intent::SubmitForm);
        let message = app.message.clone().unwrap_or_default();
        assert!(
            message.starts_with("INVALID_VALUE"),
            "отказ не назван кодом: {message}"
        );
        assert!(
            message.contains("title"),
            "отказ не называет поле: {message}"
        );
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM nodes", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, 1, "пустой узел всё-таки записан");
        assert_eq!(app.state.mode, Mode::Form, "форма закрылась на отказе");
    }

    /// Правка берёт значения из БАЗЫ: описание, которого нет на доске, не теряется.
    #[test]
    fn editing_fills_the_form_from_the_database() {
        let (mut conn, project) = with_description("form-edit");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-form");
        app.load_kinds(&conn, &project).expect("kinds");
        app.open_edit(&conn, &project).expect("open_edit");
        assert_eq!(
            app.state.editing.as_deref().map(|s| s.to_string()),
            Some("EDT-1".to_string()),
            "форма не помнит, какой узел правит"
        );
        assert_eq!(
            app.field("описание"),
            Some("описание из базы"),
            "описание не прочитано из базы"
        );

        // Меняем только название.
        app.state.field = 0;
        app.state.fields[0].value = "переименован".to_string();
        app.perform(&mut conn, &project, Intent::SubmitForm);
        assert_eq!(app.message.as_deref(), Some("узел изменён"));

        let (title, description): (String, Option<String>) = conn
            .query_row(
                "SELECT title, description FROM nodes WHERE path = '1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("узел");
        assert_eq!(title, "переименован");
        assert_eq!(
            description.as_deref(),
            Some("описание из базы"),
            "описание потеряно при правке названия"
        );
    }

    /// Заметка и комментарий идут через библиотеку и попадают в боковую панель узла.
    #[test]
    fn notes_and_comments_land_on_the_node() {
        let (mut conn, project) = simple("note");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-note");
        app.load_kinds(&conn, &project).expect("kinds");

        app.perform(&mut conn, &project, Intent::AddComment);
        assert_eq!(app.state.mode, Mode::Note);
        for c in "первый комментарий".chars() {
            app.state.apply(model::Intent::Type(c));
        }
        app.perform(&mut conn, &project, Intent::SubmitForm);
        assert_eq!(app.message.as_deref(), Some("комментарий добавлен"));

        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM comments", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, 1, "комментарий не записан");

        // Перечитали — панель показывает его.
        app.refresh(&conn, &project).expect("refresh");
        assert_eq!(
            app.comments.len(),
            1,
            "боковая панель пуста после добавления: {:?}",
            app.comments
        );
        assert!(
            app.comments[0].text.contains("первый комментарий"),
            "в панели не тот текст: {:?}",
            app.comments
        );

        // Заметок больше нет: `n` и `Mode::Note` для них убраны вместе с таблицей (схема v15).
        // Второй комментарий идёт тем же путём, что и первый, — через `m`.
        app.perform(&mut conn, &project, Intent::AddComment);
        for c in "решение".chars() {
            app.state.apply(model::Intent::Type(c));
        }
        app.perform(&mut conn, &project, Intent::SubmitForm);
        assert_eq!(app.message.as_deref(), Some("комментарий добавлен"));
        let comments: i64 = conn
            .query_row("SELECT COUNT(*) FROM comments", [], |row| row.get(0))
            .expect("count");
        assert_eq!(comments, 2, "второй комментарий не записан");
    }

    /// Поиск находит узел ЧУЖОГО проекта и переключает на него доску.
    ///
    /// Это и есть причина, по которой поиск идёт по всей базе: экран показывает все проекты, и
    /// поиск, ограниченный активным, отвечал бы «не найдено» на существующий узел.
    #[test]
    fn search_finds_a_node_in_another_project_and_switches() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-search-{nanos}"));
        let outcome = crate::db::init(&dir, "SRC", "src").expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let first = crate::project::first_project(&conn).expect("project");
        create(&mut conn, &first, "узел первого проекта");
        let second = crate::project::create(&mut conn, "OTH", Some("другой")).expect("create");
        create(&mut conn, &second, "иголка в стоге");

        let projects = crate::project::list(&conn).expect("projects");
        let board = crate::overview::board(&conn, &first).expect("board");
        let mut app = App::with_projects(board, "sess", projects, 0, first);

        app.state.mode = Mode::Search;
        for c in "иголка".chars() {
            app.state.apply(model::Intent::Type(c));
            app.perform(
                &mut conn,
                &app.project.clone().expect("проект"),
                Intent::SearchRun,
            );
        }
        assert_eq!(
            app.state.results.len(),
            1,
            "поиск по всей базе не нашёл узел: {:?}",
            app.state.results
        );
        assert_eq!(app.state.results[0].0, "OTH-1");

        let project = app.project.clone().expect("проект");
        app.perform(&mut conn, &project, Intent::SearchOpen);
        assert_eq!(app.project_key(), "OTH", "перехода в чужой проект не было");
        assert_eq!(
            app.selected().map(|row| row.dot_id.clone()),
            Some("OTH-1".to_string()),
            "курсор не встал на найденный узел"
        );
        assert_eq!(app.state.mode, Mode::Node, "карточка не открылась");
    }

    /// Комментарий не двигает `updated_at`, но карточка называет его отдельной строкой.
    ///
    /// Зачем это отдельно. Строка «изменён» печатает `nodes.updated_at`, а `comment::add` его не
    /// трогает — так и задумано: комментарий не правка узла. Без отдельной строки карточка
    /// врала бы про время: тридцать комментариев и «изменён неделю назад». Проверяется именно
    /// пара утверждений, потому что по одному они выполняются и при сломанной второй половине.
    #[test]
    fn a_comment_shows_its_own_date_without_moving_the_update_stamp() {
        let (mut conn, project) = simple("comment-stamp");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-comment-stamp");
        app.state.mode = Mode::Node;
        app.reload_card(&conn, &project).expect("карточка");
        let before = app.meta.updated_at.clone();
        assert_eq!(
            app.meta.commented_at, None,
            "комментариев ещё нет, а строка уже есть"
        );

        // Пауза: без неё комментарий получит ту же миллисекунду, и «новее» станет неотличимо
        // от «одновременно».
        std::thread::sleep(std::time::Duration::from_millis(20));
        let node = crate::node::resolve(&conn, &project, "EDT-1").expect("узел");
        crate::comment::add(&mut conn, &project, &node.dot_id, "заметка", "agent")
            .expect("комментарий");
        app.reload_card(&conn, &project)
            .expect("карточка после комментария");

        assert_eq!(
            app.meta.updated_at, before,
            "комментарий сдвинул updated_at узла"
        );
        let commented = app
            .meta
            .commented_at
            .clone()
            .expect("карточка не назвала свежий комментарий");
        assert!(
            commented > before,
            "дата комментария не новее правки: {commented} <= {before}"
        );
    }

    fn simple(tag: &str) -> (rusqlite::Connection, crate::project::Project) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tasq-{tag}-{nanos}"));
        let outcome = crate::db::init(&dir, "EDT", tag).expect("init");
        let mut conn = crate::db::open(std::path::Path::new(&outcome.db_path)).expect("open");
        let project = crate::project::first_project(&conn).expect("project");
        create(&mut conn, &project, "исходный узел");
        (conn, project)
    }

    /// Карточка называет зависимости: «ждёт», «ждёт через» и «разблокирует».
    ///
    /// Проверяется по данным карточки, а не по кадру: разделы собираются из `edge::graph`, и
    /// ошибка тут — «показали не то ребро», её видно по составу, а не по вёрстке. Отдельно
    /// проверяется, что транзитивный блокер не повторяет прямой: иначе один узел стоял бы в двух
    /// разделах, и человек снимал бы несуществующее прямое ребро.
    #[test]
    fn the_card_shows_what_it_waits_for_and_what_it_unblocks() {
        let (mut conn, project) = simple("edges-card");
        create(&mut conn, &project, "средний узел");
        create(&mut conn, &project, "дальний узел");
        // Цепочка: 1 (исходный) ждёт 2, 2 ждёт 3. Значит у 1 прямой блокер 2 и транзитивный 3.
        crate::edge::link(
            &mut conn,
            &project,
            "EDT-1",
            "EDT-2",
            crate::edge::Kind::Blocks,
            "t",
        )
        .expect("ребро 1→2");
        crate::edge::link(
            &mut conn,
            &project,
            "EDT-2",
            "EDT-3",
            crate::edge::Kind::Blocks,
            "t",
        )
        .expect("ребро 2→3");

        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-edges-card");
        app.state.mode = Mode::Node;
        // Курсор ставится явно: доска сортирует по статусу и названию, и «первый узел» — не
        // обязательно исходный. Без этого тест проверял бы случайную строку.
        assert!(app.select_by_id("EDT-1"), "EDT-1 нет на доске");
        app.reload_card(&conn, &project).expect("карточка");

        assert_eq!(
            app.blockers.len(),
            1,
            "прямых блокеров один: {:?}",
            app.blockers
        );
        assert_eq!(app.blockers[0].0, "EDT-2", "{:?}", app.blockers);
        assert!(
            app.blockers[0].1.contains("средний узел"),
            "у блокера нет названия: {:?}",
            app.blockers
        );
        assert_eq!(app.transitive.len(), 1, "{:?}", app.transitive);
        assert!(
            app.transitive[0].contains("EDT-3") && !app.transitive[0].contains("EDT-2"),
            "транзитивный раздел повторяет прямой: {:?}",
            app.transitive
        );
        assert!(
            app.blocks.is_empty(),
            "узел 1 никого не держит: {:?}",
            app.blocks
        );

        // Обратная сторона той же цепочки: у 2 есть кого держать.
        if app.select_by_id("EDT-2") {
            app.reload_card(&conn, &project).expect("карточка 2");
            assert_eq!(app.blocks.len(), 1, "{:?}", app.blocks);
            assert!(app.blocks[0].contains("EDT-1"), "{:?}", app.blocks);
            assert_eq!(app.blockers.len(), 1, "{:?}", app.blockers);
        }
    }

    /// Зависимость ставится с экрана поиском, а снимается цифрой после `L`.
    ///
    /// Цикл проверяется тем же вызовом, что и в CLI: экран не имеет своей проверки намеренно,
    /// и тест держит именно это — отказ приходит из библиотеки, а рёбер в базе не остаётся.
    #[test]
    fn a_dependency_is_linked_from_the_search_and_unlinked_by_its_number() {
        let (mut conn, project) = simple("edges-link");
        create(&mut conn, &project, "второй узел");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-edges-link");
        app.state.mode = Mode::Node;
        assert!(app.select_by_id("EDT-1"), "EDT-1 нет на доске");
        app.reload_card(&conn, &project).expect("карточка");

        // `l` открывает поиск с назначением «зависимость», а не обычный.
        app.perform(&mut conn, &project, Intent::LinkBlocker);
        assert_eq!(app.state.mode, Mode::Search, "поиск не открылся");
        assert_eq!(
            app.state.search_purpose,
            model::SearchPurpose::Blocker,
            "поиск открылся без назначения"
        );
        assert_eq!(app.link_from.as_deref(), Some("EDT-1"));

        // Ищем второй узел и подтверждаем выбор. Ввод идёт в модель, а прогон поиска — экраном:
        // так же, как это делает главный цикл с клавиатуры.
        for c in "второй".chars() {
            app.state.apply(Intent::Type(c));
            app.perform(&mut conn, &project, Intent::SearchRun);
        }
        assert!(!app.state.results.is_empty(), "поиск ничего не нашёл");
        app.perform(&mut conn, &project, Intent::SearchOpen);
        assert_eq!(
            app.state.search_purpose,
            model::SearchPurpose::Open,
            "назначение пережило выбор"
        );
        assert_eq!(
            app.blockers.len(),
            1,
            "карточка не увидела новую зависимость: {:?} {:?}",
            app.blockers,
            app.message
        );

        // Обратное ребро — цикл. Проверяется со стороны ВТОРОГО узла: он теперь пытается ждать
        // первый, и цепочка замыкается. Тот же узел, что и «from», отвергается другой ошибкой
        // (`SELF_EDGE`), и подменять ею проверку цикла значило бы не проверить цикл вовсе.
        assert!(app.select_by_id("EDT-2"), "EDT-2 нет на доске");
        app.reload_card(&conn, &project).expect("карточка 2");
        app.perform(&mut conn, &project, Intent::LinkBlocker);
        assert_eq!(app.link_from.as_deref(), Some("EDT-2"));
        for c in "исходный".chars() {
            app.state.apply(Intent::Type(c));
            app.perform(&mut conn, &project, Intent::SearchRun);
        }
        app.perform(&mut conn, &project, Intent::SearchOpen);
        let message = app.message.clone().unwrap_or_default();
        assert!(
            message.contains("цикл") || message.contains("CYCLE"),
            "цикл не отвергнут: {:?}",
            message
        );
        let edges: i64 = conn
            .query_row("SELECT COUNT(*) FROM edges", [], |row| row.get(0))
            .expect("count");
        assert_eq!(edges, 1, "отказ цикла оставил ребро");

        // `L` и цифра: сначала вопрос, потом снятие. Карточка возвращается на первый узел — он
        // и держит ребро, которое снимается.
        assert!(app.select_by_id("EDT-1"), "EDT-1 нет на доске");
        app.reload_card(&conn, &project).expect("карточка 1");
        app.perform(
            &mut conn,
            &project,
            Intent::ArmCard(model::CardAction::Unlink),
        );
        assert!(
            app.message
                .as_deref()
                .unwrap_or_default()
                .contains("зависимость"),
            "подсказка не про зависимости: {:?}",
            app.message
        );
        app.perform(&mut conn, &project, Intent::EditComment(0));
        assert_eq!(app.state.mode, Mode::Confirm, "снятие без вопроса");
        assert_eq!(app.pending(), Some(Intent::UnlinkBlocker(0)));
        app.perform(&mut conn, &project, Intent::UnlinkBlocker(0));

        let edges: i64 = conn
            .query_row("SELECT COUNT(*) FROM edges", [], |row| row.get(0))
            .expect("count");
        assert_eq!(edges, 0, "зависимость не снята");
        assert!(app.blockers.is_empty(), "раздел «ждёт» не опустел");
        assert_eq!(
            app.state.card_action,
            model::CardAction::Edit,
            "взвод пережил снятие"
        );
    }

    /// Адреса всех строк доски — в порядке колонок.
    fn on_board(app: &App) -> Vec<String> {
        app.board
            .columns
            .iter()
            .flat_map(|column| column.rows.iter().map(|row| row.dot_id.clone()))
            .collect()
    }

    /// Фильтр доски даёт тот же набор адресов, что `ls` с теми же условиями.
    ///
    /// Это правило 3 эпика, проверенное на одной фикстуре: экран и CLI идут в одну библиотеку, но
    /// экран держит узлы БЕЗ отбора и применяет фильтр при сборке — то есть у него своя вторая
    /// половина правил, и разойтись они могут молча. Сверяются адреса, а не число: одинаковое
    /// количество при разных наборах — ровно та ошибка, которую такой тест и должен ловить.
    #[test]
    fn the_filter_gives_the_same_addresses_as_ls() {
        let (mut conn, project) = simple("filter-parity");
        create(&mut conn, &project, "второй узел");
        create(&mut conn, &project, "третий узел");
        // Разные исполнители и метки: без них фильтр нечего проверять.
        conn.execute(
            "UPDATE nodes SET assigned_to = 'agent-a', metadata = '{\"tags\":[\"api\"]}' WHERE path = '1'",
            [],
        )
        .expect("первый");
        conn.execute(
            "UPDATE nodes SET assigned_to = 'agent-b', metadata = '{\"tags\":[\"dns\"]}' WHERE path = '2'",
            [],
        )
        .expect("второй");

        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-filter-parity");

        // Исполнитель: на экране — панелью `F`, в CLI — `--assignee`.
        app.open_filter();
        app.state.fields[0].value = "agent-b".to_string();
        app.perform(&mut conn, &project, Intent::SubmitForm);

        let mut on_screen: Vec<String> = on_board(&app);
        on_screen.sort();
        let mut from_cli: Vec<String> = crate::node::list(
            &conn,
            &project,
            &crate::node::Filter {
                assignee: Some("agent-b"),
                ..crate::node::Filter::default()
            },
        )
        .expect("list")
        .into_iter()
        .map(|node| node.dot_id)
        .collect();
        from_cli.sort();
        assert_eq!(
            on_screen, from_cli,
            "фильтр по исполнителю разошёлся с `ls --assignee`"
        );
        assert_eq!(on_screen.len(), 1, "исполнитель отобрал не один узел");

        // Метка: тот же путь через панель против `--tag`.
        app.open_filter();
        app.state.fields[0].value.clear();
        app.state.fields[1].value = "api".to_string();
        app.perform(&mut conn, &project, Intent::SubmitForm);
        let mut on_screen: Vec<String> = on_board(&app);
        on_screen.sort();
        let mut from_cli: Vec<String> = crate::node::list(
            &conn,
            &project,
            &crate::node::Filter {
                tag: Some("api"),
                ..crate::node::Filter::default()
            },
        )
        .expect("list")
        .into_iter()
        .map(|node| node.dot_id)
        .collect();
        from_cli.sort();
        assert_eq!(
            on_screen, from_cli,
            "фильтр по метке разошёлся с `ls --tag`"
        );

        // Поддерево: `--parent` берёт узел и потомков, а не только точное совпадение.
        app.open_filter();
        app.state.fields[1].value.clear();
        app.state.fields[3].value = "EDT-1".to_string();
        app.perform(&mut conn, &project, Intent::SubmitForm);
        let on_screen: Vec<String> = on_board(&app);
        assert!(
            on_screen.contains(&"EDT-1".to_string()),
            "поддерево потеряло сам узел: {on_screen:?}"
        );

        // Неизвестный статус — отказ, а не пустая доска.
        app.open_filter();
        app.state.fields[3].value.clear();
        app.state.fields[2].value = "не-статус".to_string();
        app.perform(&mut conn, &project, Intent::SubmitForm);
        let message = app.message.clone().unwrap_or_default();
        assert!(
            message.contains("status") || message.contains("INVALID"),
            "неизвестный статус не назван: {message:?}"
        );
    }

    /// Панель фильтров показывает действующие условия и снимает их пустыми полями.
    #[test]
    fn the_filter_panel_shows_what_is_active_and_clears_it() {
        let (mut conn, project) = simple("filter-panel");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-filter-panel");

        app.open_filter();
        assert_eq!(app.state.mode, Mode::Filter, "панель не открылась");
        assert_eq!(app.state.fields.len(), 5, "полей фильтра не пять");

        app.state.fields[0].value = "agent-a".to_string();
        app.perform(&mut conn, &project, Intent::SubmitForm);
        assert_eq!(app.state.mode, Mode::Board, "после Enter остались в панели");
        assert_eq!(app.board_filter.assignee.as_deref(), Some("agent-a"));

        // Повторное открытие показывает ДЕЙСТВУЮЩЕЕ условие, а не пустое поле.
        app.open_filter();
        assert_eq!(
            app.state.fields[0].value, "agent-a",
            "панель не показала активный фильтр"
        );

        // Пустые поля снимают фильтр целиком.
        app.state.fields[0].value.clear();
        app.perform(&mut conn, &project, Intent::SubmitForm);
        assert!(app.board_filter.assignee.is_none(), "фильтр не снят");
        assert!(
            app.message.as_deref().unwrap_or_default().contains("снят"),
            "снятие фильтра не названо: {:?}",
            app.message
        );
    }

    /// Сколько строк на доске: у `Board` нет своего счётчика строк, и считать его в тесте
    /// приходится по колонкам — иначе проверка повторяла бы `open`, который как раз и мог
    /// посчитать удалённое работой.
    fn rows_on(app: &App) -> usize {
        app.board.columns.iter().map(|column| column.count).sum()
    }

    /// Удалённый узел виден только по `V`, помечен и возвращается той же клавишей `r`.
    ///
    /// Проверяется отрицательный прогон тоже: по умолчанию удалённого на доске НЕТ, иначе «показ
    /// удалённых» был бы всегда включён, а счётчики считали бы след работой.
    #[test]
    fn a_deleted_node_shows_up_only_after_the_toggle_and_comes_back_by_r() {
        let (mut conn, project) = simple("deleted-board");
        crate::node::delete(&mut conn, &project, "EDT-1").expect("удаление");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-deleted");

        assert_eq!(rows_on(&app), 0, "удалённый виден без переключателя");
        assert_eq!(app.board.open, 0, "удалённый посчитан открытым");

        app.perform(&mut conn, &project, Intent::ToggleDeleted);
        assert_eq!(rows_on(&app), 1, "переключатель не показал удалённый");
        let row = app.selected().expect("строка").clone();
        assert!(row.deleted, "строка не помечена удалённой");
        assert_eq!(row.dot_id, "EDT-1");
        assert_eq!(
            app.board.open, 0,
            "удалённый попал в «открыто»: след посчитан работой"
        );

        // Аренда удалённого — отказ словами, а не «узел не найден».
        app.state.mode = Mode::Board;
        app.perform(&mut conn, &project, Intent::Claim);
        let message = app.message.clone().unwrap_or_default();
        assert!(
            message.contains("удалён"),
            "отказ не назвал причину: {message:?}"
        );

        // `r` возвращает: узел жив, статус — тот, что был до удаления, аренды нет.
        //
        // Не `todo`: `node::restore` снимает `deleted_at` и не трогает статус — узел возвращается
        // таким, каким его удалили. Принудительный перевод в `todo` переписал бы историю: `idea`,
        // которую сняли, вернулась бы очередью, и человек искал бы причину в доске.
        app.perform(&mut conn, &project, Intent::RestoreNode);
        let alive = crate::node::resolve(&conn, &project, "EDT-1").expect("узел вернулся");
        assert_eq!(
            alive.status, "idea",
            "вернулся не в свой статус: {}",
            alive.status
        );
        assert!(alive.deleted_at.is_none(), "узел остался удалённым");

        // Счётчики снова считают его работой — и он виден даже с выключенным показом.
        app.perform(&mut conn, &project, Intent::ToggleDeleted);
        assert_eq!(rows_on(&app), 1, "живой узел пропал с доски");
        assert_eq!(app.board.open, 1, "живой узел не посчитан открытым");
    }

    /// Клавиша `r` на удалённом узле доходит до возврата, а не открывает выбор исхода.
    ///
    /// Проверяется путь от нажатия, а не намерение: перехват стоит в `handle` до `state.apply`, и
    /// если он сломается, экран просто покажет «завершена / снята / провалена» — то есть
    /// приглашение к работе, которой у следа нет. Такую поломку видно только с клавиши.
    #[test]
    fn the_r_key_on_a_deleted_row_returns_the_node_instead_of_opening_the_outcome_screen() {
        let (mut conn, project) = simple("deleted-key");
        crate::node::delete(&mut conn, &project, "EDT-1").expect("удаление");
        let board = crate::overview::board_with(
            &conn,
            &project,
            crate::overview::BoardFilter {
                include_deleted: true,
                ..Default::default()
            },
        )
        .expect("board");
        let mut app = App::with_session(board, "sess-deleted-key");
        assert!(app.selected().is_some_and(|row| row.deleted), "строки нет");

        let outcome = app.step(key(KeyCode::Char('r')));
        assert_eq!(
            outcome,
            model::Outcome::Act(Intent::RestoreNode),
            "r на удалённом не вернул узел"
        );
        app.perform(&mut conn, &project, Intent::RestoreNode);
        assert_eq!(
            app.state.mode,
            Mode::Board,
            "открылся экран исхода вместо возврата"
        );
        assert!(
            crate::node::resolve(&conn, &project, "EDT-1").is_ok(),
            "узел не вернулся"
        );
    }

    fn with_description(tag: &str) -> (rusqlite::Connection, crate::project::Project) {
        let (conn, project) = simple(tag);
        conn.execute(
            "UPDATE nodes SET description = 'описание из базы' WHERE path = '1'",
            [],
        )
        .expect("description");
        (conn, project)
    }

    /// Окно стоит, пока курсор внутри него, и двигается только у границы с запасом.
    ///
    /// Прежнее правило вычисляло смещение из курсора каждый кадр, и курсор всегда оказывался на
    /// одной и той же строке от верха — подняться по списку было нельзя.
    #[test]
    fn the_window_holds_still_while_the_cursor_is_inside() {
        let pane = super::hits::Pane {
            rows: 10,
            max: 30,
            margin: model::SCROLL_MARGIN,
        };
        // Окно из десяти строк, запас 4: верхняя граница — курсор на пятой строке (индекс 4),
        // нижняя — на вкладке 5 от верха окна, то есть индекс `offset + 5`.
        // Курсор внутри окна — смещение не меняется.
        assert_eq!(super::keep_visible(0, 0, pane), 0);
        assert_eq!(
            super::keep_visible(2, 0, pane),
            0,
            "курсор внутри — окно стоит"
        );
        assert_eq!(
            super::keep_visible(5, 0, pane),
            0,
            "ровно на нижней границе окно ещё стоит"
        );
        // Ниже границы — окно едет, оставляя четыре строки под курсором.
        assert_eq!(super::keep_visible(8, 0, pane), 3);
        assert_eq!(super::keep_visible(30, 0, pane), 25, "предел соблюдён");
        // Вверх: пока курсор не выше пятой строки окна, окно стоит; выше — поднимается.
        assert_eq!(super::keep_visible(1, 4, pane), 0);
        assert_eq!(
            super::keep_visible(1, 6, pane),
            0,
            "при смещении 6 курсор на седьмой строке окна — окно стоит"
        );
        assert_eq!(
            super::keep_visible(4, 6, pane),
            0,
            "курсор на пятой строке окна — предельное положение без движения"
        );
    }

    /// Стрелка вверх двигает КУРСОР, а окно стоит, пока курсор не дошёл до пятой строки.
    ///
    /// Это сторож на самый неприятный вид ошибки: окно следует за курсором каждый шаг, курсор
    /// визуально замирает на одной строке, и «прокрутка» подменяет собой перемещение по списку.
    /// Проверяется настоящим кадром: измерения окна пишет отрисовка, и без них движение окна нечем
    /// посчитать.
    #[test]
    fn the_up_arrow_moves_the_cursor_and_not_the_window() {
        let rows: Vec<crate::overview::BoardRow> = (1..=40)
            .map(|n| crate::overview::BoardRow {
                dot_id: format!("P-{n}"),
                title: format!("задача {n}"),
                priority: "medium".to_string(),
                due_date: None,
                days_overdue: 0,
                lease_holder: None,
                progress: "0%".to_string(),
                deleted: false,
            })
            .collect();
        let mut app = App::new(crate::overview::Board {
            project: "P".to_string(),
            columns: vec![crate::overview::BoardColumn {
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
        // Экран в двадцать строк: при тридцати список показывает двадцать шесть строк, и до
        // прокрутки дело не доходит. Проверяется именно прокрутка, поэтому окно должно быть
        // заведомо ниже сорока строк.
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 20)).expect("terminal");
        let draw = |app: &mut App, terminal: &mut ratatui::Terminal<_>| {
            terminal
                .draw(|frame| {
                    app.hits = crate::tui::draw(frame, app);
                })
                .expect("draw");
        };
        draw(&mut app, &mut terminal);

        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        for _ in 0..20 {
            app.step(key(KeyCode::Char('j')));
            draw(&mut app, &mut terminal);
        }
        assert_eq!(app.state.row, 20);
        let window = app.state.list_scroll;
        assert!(window > 0, "окно должно было поехать вниз: {window}");

        // Курсор ушёл с нижней границы, окно на месте: видно, что строка выше уже другая.
        app.step(key(KeyCode::Up));
        draw(&mut app, &mut terminal);
        assert_eq!(app.state.row, 19);
        assert_eq!(
            app.state.list_scroll, window,
            "окно поехало вместе с курсором — курсор остался на той же строке экрана"
        );
    }

    /// В канбане запас — одна карточка, а не четыре: карточка занимает две экранные строки.
    ///
    /// При общем запасе «четыре» канбан прокручивался бы, когда до края ещё две карточки (четыре
    /// строки) — то есть раньше, чем что-то реально ушло за край. Окно в пять карточек: пока
    /// курсор на четвёртой, окно стоит; на пятой — едет на одну.
    #[test]
    fn the_kanban_keeps_one_card_below_the_cursor() {
        let pane = super::hits::Pane {
            rows: 5,
            max: 15,
            margin: 1,
        };
        assert_eq!(super::keep_visible(0, 0, pane), 0);
        assert_eq!(
            super::keep_visible(3, 0, pane),
            0,
            "курсор на четвёртой карточке — окно ещё стоит"
        );
        assert_eq!(
            super::keep_visible(4, 0, pane),
            1,
            "на последней карточке окно едет, оставляя одну ниже"
        );
        // Вверх — симметрично: запас в одну карточку значит, что окно стоит, пока курсор на
        // второй карточке окна, и поднимается, когда он уходит выше.
        assert_eq!(
            super::keep_visible(4, 3, pane),
            3,
            "курсор на второй карточке окна — окно стоит"
        );
        assert_eq!(
            super::keep_visible(3, 3, pane),
            2,
            "выше запаса окно поднимается"
        );
    }

    /// Короткий список не прокручивается: окно всегда в начале.
    #[test]
    fn a_short_list_never_scrolls() {
        let pane = super::hits::Pane {
            rows: 20,
            max: 0,
            margin: model::SCROLL_MARGIN,
        };
        assert_eq!(super::keep_visible(0, 0, pane), 0);
        assert_eq!(super::keep_visible(19, 0, pane), 0);
    }

    /// Колесо в карточке листает карточку, а не курсор доски.
    ///
    /// Это ошибка того же рода, что и колесо над панелью: инструмент работает не там, куда человек
    /// смотрит. Проверяется режим, а не попадание — карточка занимает всю область доски, и
    /// попаданий у неё нет.
    #[test]
    fn the_wheel_over_the_card_scrolls_the_card() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1", "DEMO-2"])]));
        app.state.mode = model::Mode::Node;
        app.hits.card = super::super::hits::Pane {
            rows: 6,
            max: 20,
            margin: 0,
        };
        assert_eq!(
            app.step(Event::Mouse(mouse_wheel_at(
                MouseEventKind::ScrollDown,
                100,
                10
            ))),
            Outcome::Redraw
        );
        // Колесо двигает на строку: страница перебрасывала с начала комментариев на середину.
        assert_eq!(
            app.state.card_scroll, 1,
            "колесо сдвинуло карточку не на строку"
        );
        assert_eq!(
            app.selected().map(|row| row.dot_id.as_str()),
            Some("DEMO-1"),
            "колесо над карточкой сдвинуло курсор доски"
        );
    }

    /// Предел соблюдается: дальше конца текста панель не уезжает, и вверх она возвращается.
    #[test]
    fn the_panel_stops_at_the_end_of_the_text() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        app.hits.detail = super::super::hits::Pane {
            rows: 4,
            max: 7,
            margin: 0,
        };
        app.state.view = model::View::Kanban;
        app.hits.add(
            ratatui::layout::Rect::new(0, 20, 60, 6),
            super::super::hits::Hit::Detail,
        );
        // Колесо двигает по строке: 1, 2, 3, 4 — а предел в семь дальше не пускает.
        for expected in [1, 2, 3, 4] {
            app.step(Event::Mouse(mouse_wheel_at(
                MouseEventKind::ScrollDown,
                10,
                22,
            )));
            assert_eq!(
                app.state.detail_scroll, expected,
                "предел прокрутки нарушен"
            );
        }
        app.step(Event::Mouse(mouse_wheel_at(
            MouseEventKind::ScrollUp,
            10,
            22,
        )));
        assert_eq!(app.state.detail_scroll, 3, "вверх прокрутка идёт на шаг");
    }

    /// Клавиши страниц листают то, что видно: в карточке — карточку, на канбане — задачу.
    ///
    /// В виде списка прокручивать нечего: панели «узел» больше нет, а у доски своя прокрутка по
    /// курсору. Прежняя проверка ждала прокрутку правой панели и стала бы зелёной от того, чего
    /// на экране уже нет.
    #[test]
    fn the_page_keys_scroll_what_is_on_screen() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        app.hits.card = super::super::hits::Pane {
            rows: 10,
            max: 30,
            margin: 0,
        };
        app.hits.detail = super::super::hits::Pane {
            rows: 5,
            max: 40,
            margin: 0,
        };

        let page_down = || Event::Key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        // Список: панелей нет — страница ничего не делает и не просит перерисовку впустую.
        assert_eq!(app.step(page_down()), Outcome::Ignored);
        assert_eq!(app.state.card_scroll, 0);

        // Карточка: страница листает карточку и не трогает описание под канбаном.
        app.state.mode = model::Mode::Node;
        assert_eq!(app.step(page_down()), Outcome::Redraw);
        assert_eq!(app.state.card_scroll, 9, "страница не полистала карточку");
        assert_eq!(app.state.detail_scroll, 0, "полисталась невидимая панель");

        // Канбан: страница листает описание задачи.
        app.state.mode = model::Mode::Board;
        app.state.view = model::View::Kanban;
        app.step(page_down());
        assert_eq!(
            app.state.detail_scroll, 4,
            "на канбане страница не дошла до задачи"
        );

        let home = Event::Key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!(app.step(home), Outcome::Redraw);
        assert_eq!(app.state.detail_scroll, 0, "Home не вернул панель к началу");
        assert_eq!(
            app.step(Event::Key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE))),
            Outcome::Ignored,
            "Home в начале текста просит перерисовку впустую"
        );
    }

    /// Панель без измерений (кадр ещё не рисовался) не листается: предел неизвестен, и угадывать
    /// его нельзя — прокрутка уехала бы в пустоту.
    #[test]
    fn an_unmeasured_panel_does_not_scroll() {
        let mut app = App::new(board(vec![("todo", vec!["DEMO-1"])]));
        let page_down = Event::Key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        assert_eq!(app.step(page_down), Outcome::Ignored);
        assert_eq!(app.state.card_scroll, 0);
    }

    /// В форме правки описание занимает несколько строк экрана, а не одну.
    ///
    /// Проверяется кадром, а не полями: беда была именно в отрисовке — текст лежал в строке,
    /// уезжал за рамку, и «править абзац» означало править его невидящим.
    #[test]
    fn the_edit_form_shows_the_description_as_a_block() {
        let (mut conn, project) = simple("form-block");
        let description = "первая строка\nвторая строка\nтретья строка";
        crate::node::update(
            &mut conn,
            &project,
            "1",
            crate::node::Patch {
                description: Some(description),
                ..crate::node::Patch::default()
            },
        )
        .expect("описание");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-block");
        app.open_edit(&conn, &project).expect("открыть правку");

        let frame = crate::tui::render_once_sized(&app, 100, false);
        for line in description.lines() {
            assert!(
                frame.contains(line),
                "строка описания не видна в форме: {line:?}\n{frame}"
            );
        }
        // Отрицательный прогон внутри проверки: описание не влезло в одну строку с подписью —
        // иначе три строки текста склеились бы в строку «описание … первая».
        assert!(
            !frame.contains("описание первая строка"),
            "описание осталось однострочным полем:\n{frame}"
        );
    }

    /// Enter с многострочного поля открывает панель, с однострочного — записывает форму.
    #[test]
    fn enter_opens_the_panel_for_multiline_and_saves_for_a_single_line() {
        let (mut conn, project) = simple("form-enter");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-enter");
        app.open_edit(&conn, &project).expect("открыть правку");

        // Поле «описание» — многострочное: Enter углубляется в панель.
        app.state.field = app
            .state
            .fields
            .iter()
            .position(|field| field.label == "описание")
            .expect("поле описания");
        app.perform(&mut conn, &project, Intent::FieldEditor);
        assert_eq!(
            app.state.mode,
            Mode::Editor,
            "Enter на описании не открыл панель"
        );

        // Вторая половина проверяется на свежем экране: выход из панели сам по себе —
        // отдельное поведение (там Esc спрашивает подтверждение), и мешать его с проверкой
        // Enter значило бы получить тест, который краснеет не там, где сломалось.
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut fresh = App::with_session(board, "sess-enter-2");
        fresh.open_edit(&conn, &project).expect("открыть правку");
        // Поле «название» — однострочное: запись формы, как и раньше.
        fresh.state.field = fresh
            .state
            .fields
            .iter()
            .position(|field| field.label == "название")
            .expect("поле названия");
        fresh.perform(&mut conn, &project, Intent::FieldEditor);
        assert_eq!(
            fresh.state.mode,
            Mode::Board,
            "Enter на названии не записал форму"
        );
    }

    /// Исполнитель и метки правятся с экрана теми же полями, что `set --assignee/--tags`.
    #[test]
    fn the_edit_form_writes_the_assignee_and_the_tags() {
        let (mut conn, project) = simple("form-assignee");
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut app = App::with_session(board, "sess-assignee");
        app.open_edit(&conn, &project).expect("открыть правку");
        for (label, value) in [("исполнитель", "agent-a"), ("метки", "api, dns")] {
            let index = app
                .state
                .fields
                .iter()
                .position(|field| field.label == label)
                .unwrap_or_else(|| panic!("в форме нет поля {label}"));
            app.state.fields[index].value = value.to_string();
        }
        app.perform(&mut conn, &project, Intent::SubmitForm);

        let node = crate::node::resolve(&conn, &project, "1").expect("узел");
        assert_eq!(node.assigned_to.as_deref(), Some("agent-a"), "исполнитель");
        assert_eq!(
            node.tags,
            vec!["api".to_string(), "dns".to_string()],
            "метки"
        );

        // Отрицательный прогон: очистка полей снимает и исполнителя, и метки — «пусто в поле»
        // значит «снять», а не «оставить как было».
        let board = crate::overview::board(&conn, &project).expect("board");
        let mut again = App::with_session(board, "sess-assignee-2");
        again.open_edit(&conn, &project).expect("правка");
        for field in &mut again.state.fields {
            if field.label == "исполнитель" || field.label == "метки" {
                field.value.clear();
            }
        }
        again.perform(&mut conn, &project, Intent::SubmitForm);
        let node = crate::node::resolve(&conn, &project, "1").expect("узел");
        assert!(node.assigned_to.is_none(), "исполнитель не снят");
        assert!(node.tags.is_empty(), "метки не сняты");
    }
}
