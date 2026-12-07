//! Модель экрана: состояние, клавиши и решения — без терминала.
//!
//! Здесь нет ни одного вызова crossterm и ни одного кадра. Причина разделения: пока разбор
//! нажатий живёт в цикле отрисовки, проверить его можно только живым терминалом, и проверяется
//! он тогда глазами. Здесь нажатие — значение, решение — значение, а терминал остаётся тонким
//! слоем: прочитать событие, отдать в `apply`, нарисовать кадр.
//!
//! Три правила, которые задают форму кода:
//!
//! * **Клавиша — данные.** Таблица «режим + клавиша → намерение» целиком проверяется тестом,
//!   потому что забытая строка — это молча неработающая клавиша, а не ошибка сборки.
//! * **Нажатие — не отпускание.** Автоповтор и отпускание клавиши нажатием не считаются:
//!   иначе удержанный `j` уезжает на десяток строк и читается как дёрганый скролл.
//! * **Выход — значением.** Решение вернуть `Quit` приходит вызывающему как `Outcome::Quit`, а
//!   не как `return` из середины обработчика: иначе ветку нельзя вынести в функцию, не меняя
//!   поведения.

/// Как показана доска: списком строк или колонками статусов.
///
/// Два вида одной и той же доски, а не два экрана: данные те же (`overview::board`), отличается
/// только раскладка. Поэтому переключение не перечитывает базу и не сбрасывает курсор.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    /// Таблица: строка на узел, статус колонкой.
    #[default]
    List,
    /// Канбан: колонки статусов рядом, узлы внутри.
    Kanban,
}

impl View {
    pub fn title(self) -> &'static str {
        match self {
            View::List => "список",
            View::Kanban => "канбан",
        }
    }
}

/// Куда направлены клавиши движения: на список узлов или на панель проектов.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Focus {
    #[default]
    Board,
    Projects,
}

/// Экран, на котором находится человек.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Доска: колонки статусов и строки узлов.
    #[default]
    Board,
    /// Карточка узла.
    Node,
    /// Выбор исхода работы: завершена, снята, провалена.
    Outcome,
    /// Выбор нового статуса из того, что разрешает матрица.
    Status,
    /// Ввод заметки или комментария к узлу.
    Note,
    /// Подтверждение опасного действия.
    Confirm,
    /// Форма узла: создание или правка.
    Form,
    /// Панель фильтров доски: исполнитель, метка, статус, поддерево, просрочка.
    ///
    /// Отдельный режим, а не форма: поля те же (`state.fields`), но применение идёт в фильтр
    /// доски, а не в узел. Слить их значило бы решать по одному признаку — «есть `editing`» —
    /// куда писать результат, и однажды записать фильтр в узел.
    Filter,
    /// Панель держателей: кто сейчас что держит в проекте и сколько осталось.
    ///
    /// Только чтение, кроме перехода на узел: аренду берут клавишей на доске, а не отсюда — иначе
    /// на одном экране оказались бы «посмотреть» и «взять», и промах мышью менял бы состояние.
    Holdings,
    /// Панель «что дальше»: кандидаты с причиной выбора (`tasq next`).
    ///
    /// Отдельный экран, а не строка на доске: доска отвечает «что есть», а `next` — «за что
    /// браться», и второе считается по срокам, приоритету и разблокировке, а не по расположению.
    Next,
    /// Журнал изменений проекта (`tasq log`): что произошло и когда.
    ///
    /// Не история узла: журнал отвечает «что менялось в проекте», история — «когда этот узел
    /// стал `done`». Разные вопросы, разные таблицы, и сводить их в один экран значило бы
    /// отвечать на оба неточно.
    Log,
    /// Обзор проекта (`tasq_dashboard`): счётчики, что под угрозой, что без дат.
    ///
    /// Числа берутся те же, что у MCP-инструмента: второй счёт в интерфейсе разошёлся бы с
    /// отчётом, и спорить было бы нечем.
    Overview,
    /// Поиск по базе.
    Search,
    /// Справка по клавишам.
    Help,
    /// Многострочный ввод с предпросмотром разметки.
    Editor,
}

impl Mode {
    /// Название для строки состояния — оно же попадает в подсказку внизу экрана.
    pub fn title(self) -> &'static str {
        match self {
            Mode::Board => "доска",
            Mode::Node => "узел",
            Mode::Outcome => "исход работы",
            Mode::Status => "новый статус",
            Mode::Note => "текст к узлу",
            Mode::Confirm => "подтверждение",
            Mode::Form => "форма",
            Mode::Filter => "фильтр",
            Mode::Holdings => "держатели",
            Mode::Next => "что дальше",
            Mode::Log => "журнал",
            Mode::Overview => "обзор",
            Mode::Search => "поиск",
            Mode::Help => "справка",
            Mode::Editor => "редактор",
        }
    }
}

/// Клавиша в терминах модели.
///
/// Отдельный тип, а не `crossterm::event::KeyCode`: терминальная библиотека приносит вместе с
/// кодом вид события и модификаторы, и тащить её в модель значило бы проверять клавиши только
/// через живой терминал. Перевод — одна функция на границе (`key_of`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Esc,
    Tab,
    BackTab,
    Up,
    Down,
    Left,
    Right,
    Backspace,
    /// Прокрутка панели: страница вверх/вниз и возврат к началу.
    PageUp,
    PageDown,
    Home,
    End,
    /// Ctrl+Home / Ctrl+End — начало и конец всего текста, а не строки.
    DocStart,
    DocEnd,
    /// Ctrl+Shift+Z — вернуть отменённое.
    Redo,
    /// Клавиша Insert: вставить узел рядом с курсором или комментарий в карточке.
    Insert,
    /// Delete: стереть символ под курсором (в буфере редактора).
    Delete,
    /// Управляющая клавиша: `Ctrl('s')` — сохранить, `Ctrl('z')` — отменить.
    Ctrl(char),
}

/// Что человек попросил сделать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    MoveDown,
    MoveUp,
    ColumnLeft,
    ColumnRight,
    Open,
    Back,
    Help,
    Claim,
    Release,
    ChangeStatus,
    Create,
    Edit,
    AddComment,
    Search,
    Quit,
    FieldNext,
    FieldPrev,
    Confirm,
    Cancel,
    Type(char),
    Erase,
    /// Работа завершена: узел закрывается как сделанный.
    CompleteWork,
    /// Работа снята без результата: узел возвращается в `todo`.
    ReleaseWork,
    /// Работа провалена: узел возвращается в `todo`, причина в чекпойнте.
    FailWork,
    /// Вставить задачу под узлом (на доске) или комментарий (в карточке).
    Insert,
    /// Продлить аренду узла (`renew`): экран берёт себе десять минут, работа идёт дольше.
    RenewLease,
    /// Узел уходит в архив или возвращается из него (`archive`, `archive --undo`).
    ArchiveNode,
    /// Узел удаляется мягко (`rm`): только до начала работы, история остаётся.
    DeleteNode,
    /// Фокус на панель проектов и обратно.
    FocusNext,
    /// Другой вид доски: список или канбан.
    ToggleView,
    /// Проект выше в панели.
    ProjectUp,
    /// Проект ниже в панели.
    ProjectDown,
    /// Переключиться на выбранный проект.
    ProjectOpen,
    /// Следующая цветовая тема.
    NextTheme,
    /// Скрыть или показать выполненное (`ls -n`): недоведённое остаётся на экране.
    ToggleDone,
    /// Показать или скрыть архив (`ls -a`).
    ToggleArchived,
    /// Показать или скрыть мягко удалённые узлы (`ls --deleted`).
    ToggleDeleted,
    /// Вернуть мягко удалённый узел (`node::restore`).
    ///
    /// Отдельным намерением, а не «отпусканием»: отпускать у следа нечего, аренды у него нет.
    /// Клавиша та же (`r`), но выбор между ними делает экран, у которого есть сама строка: у
    /// модели нет базы, и знать, удалён ли узел под курсором, она не может.
    RestoreNode,
    /// Включить или снять фильтр по текущей ветке git (`ls --branch`).
    ToggleBranch,
    /// Открыть панель фильтров доски (`ls --assignee/--tag/--status/--parent/--overdue`).
    FilterOpen,
    /// Открыть панель держателей (`tasq holders`): кто что держит и сколько осталось.
    HoldingsOpen,
    /// Открыть панель «что дальше» (`tasq next`): кандидаты с причиной выбора.
    NextOpen,
    /// Открыть журнал изменений проекта (`tasq log`).
    LogOpen,
    /// Открыть обзор проекта (`tasq_dashboard`).
    OverviewOpen,
    /// В журнале — отбор по узлу под курсором доски, вкл/выкл.
    LogFilterNode,
    /// Прокрутка панели под канбаном или справа: страница вниз, вверх, к началу.
    ///
    /// Панель — не доска: у неё нет курсора, и двигать там нечего. Поэтому прокручивается само
    /// окно текста, а не выбор в нём; на списке это правая панель, на канбане — панель задачи.
    /// Колесо мыши и построчное движение: одна строка за раз.
    ScrollDown,
    ScrollUp,
    /// `PageDown`/`PageUp`: страница за раз. Отдельный интент, а не тот же `ScrollDown`, потому что
    /// клавиша страницы обещает страницу — иначе она ведёт себя как колесо и перестаёт быть нужной.
    ScrollPageDown,
    ScrollPageUp,
    ScrollTop,
    /// Горизонтальная прокрутка карточки: таблица в комментарии бывает шире панели.
    ///
    /// Не подгонять таблицу под ширину — её сжимали бы переносами внутри ячеек, и строка таблицы
    /// переставала бы быть строкой. Шаг — несколько знаков, а не один: слово в таблице занимает
    /// шесть-десять, и по знаку за нажатие клавишу пришлось бы жать десятки раз.
    ScrollLeft,
    ScrollRight,
    /// Запустить поиск по введённому запросу.
    SearchRun,
    /// Открыть найденный узел.
    SearchOpen,
    /// Записать форму (создать или изменить узел).
    SubmitForm,
    /// Результат поиска выше/ниже.
    ResultDown,
    ResultUp,
    /// Выбран статус под номером: буква — это позиция в списке допустимых.
    ChooseStatus(char),
    /// Подтверждённый переход в выбранный статус.
    ApplyStatus,
    /// Открыть многострочный редактор для текущего поля (Ctrl+E в форме).
    EditText,
    /// Клавиша внутри редактора: буфер разбирает её сам.
    Editor(Key),
    /// Отказ от набранного в редакторе, подтверждённый человеком.
    EditorDiscard,
    /// Правка комментария под номером в карточке (1 — последний написанный).
    ///
    /// Номер удалённого комментария сюда же: что с ним делать — править или вернуть, — решает
    /// экран по самому комментарию, у модели о базе нечего знать.
    EditComment(usize),
    /// Взвести действие для следующей цифры: `x` спрашивает «какой удалить».
    ArmCard(CardAction),
    /// Удаление комментария под номером — после подтверждения.
    DeleteComment(usize),
    /// Снять зависимость под номером из раздела «ждёт».
    UnlinkBlocker(usize),
    /// Открыть поиск узла, от которого этот узел будет зависеть.
    LinkBlocker,
    /// Открыть поиск нового родителя: найденный узел станет местом переноса.
    MoveNode,
    /// Подтверждённый перенос — после предпросмотра.
    ApplyMove,
    /// Поиск с назначением: найденный узел станет блокером текущего.
    ///
    /// Не отдельный режим, а та же строка поиска: у неё уже есть ввод, список результатов и
    /// выбор стрелками, и второй такой экран разошёлся бы с первым при первой же правке.
    SearchPurpose(SearchPurpose),
}

/// Зачем открыт поиск.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchPurpose {
    /// Открыть найденный узел — обычное поведение.
    #[default]
    Open,
    /// Сделать найденный узел блокером того, что открыт в карточке.
    Blocker,
    /// Перенести открытый узел внутрь найденного.
    Move,
}

/// Что сделает цифра в карточке, когда её нажмут.
///
/// Цифры одни на все действия, поэтому действие взводится отдельной клавишей: `x` — удалить
/// комментарий, `L` — снять зависимость. Иначе `1` значило бы «правь», «удали» и «сними» сразу.
/// Взвод снимается первой же цифрой, `Esc` и любым посторонним нажатием — иначе клавиша, нажатая
/// минуту назад, сработала бы при следующей правке.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CardAction {
    #[default]
    Edit,
    Delete,
    Unlink,
}

/// Намерение по режиму и клавише; `None` — клавиша здесь ничего не значит.
///
/// Таблица, а не цепочка `if`: её видно целиком и её же удобно сверять тестом по всем строкам.
/// Неизвестная клавиша молчит осознанно — сообщать о ней в строке состояния значило бы спорить
/// с человеком на каждое нажатие стрелки, которую экран и так не использует.
pub fn intent(mode: Mode, key: Key) -> Option<Intent> {
    use Intent as I;
    use Key as K;

    // В форме и поиске печатный символ — это ВВОД, поэтому общая таблица к ним не применяется:
    // `q` в поле названия — буква, а не выход.
    match mode {
        Mode::Note => {
            return match key {
                // До таблицы печатных символов: иначе `e` стала бы буквой в тексте.
                K::Ctrl('e') => Some(I::EditText),
                K::Char(c) => Some(I::Type(c)),
                K::Backspace => Some(I::Erase),
                K::Enter => Some(I::SubmitForm),
                K::Esc => Some(I::Cancel),
                _ => None,
            };
        }
        Mode::Form | Mode::Filter => {
            // Панель фильтров вводит те же клавиши, что форма: текст, Backspace, Tab между полями,
            // Enter — применить, Esc — отменить. Отличие только в том, КУДА экран запишет ответ,
            // и его решает `App` по режиму: у модели о базе и фильтре доски знать нечего.
            return match key {
                // Ctrl+E до таблицы печатных символов: иначе `e` ушла бы в поле как буква.
                // В панели фильтров его нет: поля короткие, а многострочный редактор в фильтре
                // (по исполнителю или метке) обещал бы то, чего фильтр не примет.
                K::Ctrl('e') if mode == Mode::Form => Some(I::EditText),
                K::Char(c) => Some(I::Type(c)),
                K::Backspace => Some(I::Erase),
                K::Tab | K::Down => Some(I::FieldNext),
                K::BackTab | K::Up => Some(I::FieldPrev),
                K::Enter => Some(I::SubmitForm),
                K::Esc => Some(I::Cancel),
                _ => None,
            };
        }
        Mode::Search => {
            // В поиске стрелки листают РЕЗУЛЬТАТЫ, а не поля: поле здесь одно, и движение по нему
            // ничего не значит. Ввод идёт в строку запроса.
            return match key {
                K::Char(c) => Some(I::Type(c)),
                K::Backspace => Some(I::Erase),
                K::Down => Some(I::ResultDown),
                K::Up => Some(I::ResultUp),
                K::Enter => Some(I::SearchOpen),
                K::Esc => Some(I::Cancel),
                _ => None,
            };
        }
        Mode::Status => {
            // Номера, а не буквы: список допустимых переходов приходит из матрицы и меняется от
            // узла к узлу, поэтому фиксированной таблицы клавиш здесь быть не может.
            return match key {
                K::Char(c @ '1'..='9') => Some(I::ChooseStatus(c)),
                K::Esc => Some(I::Cancel),
                _ => None,
            };
        }
        Mode::Outcome => {
            // Три исхода — три клавиши, и ни одна не совпадает с теми, что двигают курсор:
            // случайное нажатие в этом режиме не должно закрывать узел.
            return match key {
                K::Char('d') | K::Char('D') => Some(I::CompleteWork),
                K::Char('x') | K::Char('X') => Some(I::ReleaseWork),
                K::Char('f') | K::Char('F') => Some(I::FailWork),
                K::Esc => Some(I::Cancel),
                _ => None,
            };
        }
        Mode::Confirm => {
            return match key {
                K::Char('y') | K::Char('Y') | K::Enter => Some(I::Confirm),
                K::Char('n') | K::Char('N') | K::Esc => Some(I::Cancel),
                _ => None,
            };
        }
        Mode::Help => {
            return match key {
                K::Esc | K::Char('q') | K::Char('h') | K::Char('H') | K::Char('?') | K::Enter => {
                    Some(I::Back)
                }
                _ => None,
            };
        }
        Mode::Holdings => {
            // Панель держателей — список, поэтому стрелки двигают выбор, а Enter ведёт на узел.
            // `r` здесь не отпускает аренду: отпускание — действие доски, а на панели человек
            // смотрит чужое, и одно нажатие не должно закрывать чужую работу.
            return match key {
                K::Char('j') | K::Down => Some(I::MoveDown),
                K::Char('k') | K::Up => Some(I::MoveUp),
                K::Enter => Some(I::Open),
                K::Esc | K::Char('q') => Some(I::Back),
                _ => None,
            };
        }
        Mode::Next => {
            // Клавиши те же, что у держателей: обе панели — список, и разница в одну клавишу
            // заставляла бы помнить, на каком экране я сейчас.
            return match key {
                K::Char('j') | K::Down => Some(I::MoveDown),
                K::Char('k') | K::Up => Some(I::MoveUp),
                K::Enter => Some(I::Open),
                K::Esc | K::Char('q') => Some(I::Back),
                _ => None,
            };
        }
        Mode::Log => {
            // `f` — отбор «только этот узел»: журнал проекта длинный, и вопрос «что было с
            // этой задачей» задают чаще, чем «что было вообще». Отбор идёт по узлу под
            // курсором доски — того, с которого журнал открыли.
            return match key {
                K::Char('j') | K::Down => Some(I::MoveDown),
                K::Char('k') | K::Up => Some(I::MoveUp),
                K::Char('f') => Some(I::LogFilterNode),
                K::Esc | K::Char('q') => Some(I::Back),
                _ => None,
            };
        }
        Mode::Overview => {
            // Обзор — сводка, а не список: двигать в нём нечего, только читать и закрыть.
            return match key {
                K::Esc | K::Char('q') | K::Enter => Some(I::Back),
                _ => None,
            };
        }
        Mode::Editor => {
            // В буфере печатный символ — буква, а не команда, поэтому общая таблица сюда не
            // применяется: все клавиши уходят в буфер как есть.
            return Some(I::Editor(key));
        }
        // Карточка узла — единственный полный вид узла, и прокручивается она, а не курсор: узел
        // уже выбран, двигать выбор некуда. Поэтому `j`/`k` и стрелки листают текст построчно, как
        // колесо, а страницы — страницами.
        //
        // Переопределяется ТОЛЬКО это. Остальное (`m`, `n`, `e`, `c`, `r`, `s`, `q`, `Tab`, `Esc`)
        // идёт общей таблицей: список разрешённых клавиш пришлось бы держать в двух местах, и они
        // разошлись бы — первая же новая клавиша работала бы на доске и молчала в карточке.
        Mode::Node => {
            let remapped = match key {
                K::Char('j') | K::Down => Some(I::ScrollDown),
                K::Char('k') | K::Up => Some(I::ScrollUp),
                K::PageDown => Some(I::ScrollPageDown),
                K::PageUp => Some(I::ScrollPageUp),
                K::Home => Some(I::ScrollTop),
                // Вбок двигается сама карточка: в панели таблица может быть шире окна. На доске
                // эти же стрелки переключают колонки, но там карточка не открыта.
                K::Left => Some(I::ScrollLeft),
                K::Right => Some(I::ScrollRight),
                // Архив и удаление — действия карточки: на доске `A` переключает ПОКАЗ архива,
                // и одно нажатие не должно значить двух разных вещей в зависимости от экрана.
                K::Char('A') => Some(I::ArchiveNode),
                K::Char('d') => Some(I::DeleteNode),
                // Продление аренды: сроки экрана короткие (десять минут), а `make all` в контейнере
                // идёт восемь — без этой клавиши аренда истекает посреди проверки.
                K::Char('R') => Some(I::RenewLease),
                // Insert в карточке — новый комментарий: клавиша одна и та же на обоих экранах,
                // разница только в том, что вставляется.
                K::Insert => Some(I::AddComment),
                // `x` взводит удаление: цифры одни на все действия комментария, поэтому само
                // действие называется заранее и снимается первой же цифрой.
                K::Char('x') => Some(I::ArmCard(CardAction::Delete)),
                // Цифра открывает комментарий под этим номером на правку. Цифры свободны: статус
                // выбирается ими только на своём экране (`Mode::Status`), и здесь они ничего не
                // значили.
                K::Char(d @ '1'..='5') => Some(I::EditComment(d as usize - '1' as usize)),
                // `l` — добавить зависимость: узел, который открыт, начинает ждать выбранный.
                // `L` — снять: цифра назовёт, какую из перечисленных в разделе «ждёт».
                K::Char('l') => Some(I::LinkBlocker),
                K::Char('L') => Some(I::ArmCard(CardAction::Unlink)),
                // `p` — перенос: адрес узла сменится, и это то, что страшнее всего делать
                // вслепую из CLI. `m` занято комментарием, `M` — свободна, но перенос это
                // действие, а не вид, и строчная читается как «перенести».
                K::Char('p') => Some(I::MoveNode),
                _ => None,
            };
            if let Some(intent) = remapped {
                return Some(intent);
            }
        }
        Mode::Board => {}
    }

    match key {
        K::Char('j') | K::Down => Some(I::MoveDown),
        K::Char('k') | K::Up => Some(I::MoveUp),
        // Колонки двигаются СТРЕЛКАМИ, а не `h`/`l`: `h` занят справкой, и оставлять соседнюю
        // клавишу `l` одной значило бы, что половина привычной пары работает, а половина нет.
        K::Left => Some(I::ColumnLeft),
        K::Right => Some(I::ColumnRight),
        K::Enter => Some(I::Open),
        K::Esc => Some(I::Back),
        K::Char('h') | K::Char('H') | K::Char('?') => Some(I::Help),
        K::Char('c') => Some(I::Claim),
        K::Char('r') => Some(I::Release),
        K::Char('s') => Some(I::ChangeStatus),
        K::Char('a') => Some(I::Create),
        K::Char('e') => Some(I::Edit),
        K::Char('m') => Some(I::AddComment),
        // Insert на доске вставляет задачу рядом с курсором: родитель берётся по самому узлу.
        K::Insert => Some(I::Insert),
        K::Char('/') => Some(I::Search),
        K::Char('v') => Some(I::ToggleView),
        K::Char('T') => Some(I::NextTheme),
        // Переключатели вида доски: те же два, что у `ls -n` и `ls -a`. Заглавные, потому что
        // строчные заняты: `a` создаёт узел, `n` пишет заметку.
        K::Char('D') => Some(I::ToggleDone),
        K::Char('A') => Some(I::ToggleArchived),
        // `V` — удалённые. Заглавная, потому что строчная `v` переключает вид доски, а ряд
        // переключателей вида (`D`, `A`, `B`) держится вместе.
        K::Char('V') => Some(I::ToggleDeleted),
        // `F` — панель фильтров: `f` свободна, но ряд заглавных переключателей вида (`D`, `A`,
        // `B`, `V`) держится вместе, и шестой в нём читается как «остальные настройки вида».
        K::Char('F') => Some(I::FilterOpen),
        // `L` — держатели (leases). Не `H`: заглавная `H` уже открывает справку вместе со строчной,
        // и вторая её же роль означала бы, что одна клавиша делает два разных дела.
        K::Char('L') => Some(I::HoldingsOpen),
        // `N` — «что дальше» (`next`). Заглавная, потому что строчная `n` принадлежит
        // подтверждению («нет»), и делать её же открытием панели значило бы, что отказ и переход
        // в один экран делят клавишу.
        K::Char('N') => Some(I::NextOpen),
        // `G` — журнал (`log` → журнал). Не `L`: `L` уже держатели, а `J` рядом с `j`/`k`
        // читалась бы как движение.
        K::Char('G') => Some(I::LogOpen),
        // `I` — обзор (`info`). Свободна: `i` не занята ничем, и заглавная читается как
        // «сведения о проекте».
        K::Char('I') => Some(I::OverviewOpen),
        // `B` — ветка: строчная `b` свободна, но заглавная держит ряд переключателей вида
        // (`D`, `A`, `T`) вместе, и человек ищет их рядом.
        K::Char('B') => Some(I::ToggleBranch),
        K::Tab => Some(I::FocusNext),
        // Клавиша страницы листает страницу: это её обещание. Построчно двигает колесо.
        K::PageDown => Some(I::ScrollPageDown),
        K::PageUp => Some(I::ScrollPageUp),
        K::Home => Some(I::ScrollTop),
        K::Char('q') => Some(I::Quit),
        _ => None,
    }
}

/// Клавиши панели проектов.
///
/// Отдельная таблица, а не ветка в общей: на панели `j`/`k` двигают проекты, а не узлы, и путать
/// эти два движения нельзя — иначе человек переключает проект, думая, что листает задачи.
pub fn panel_intent(key: Key) -> Option<Intent> {
    use Intent as I;
    use Key as K;
    match key {
        K::Char('j') | K::Down => Some(I::ProjectDown),
        K::Char('k') | K::Up => Some(I::ProjectUp),
        K::Enter => Some(I::ProjectOpen),
        K::Esc | K::Tab => Some(I::FocusNext),
        _ => None,
    }
}

/// Что модели нужно от вызывающего.
///
/// `Act` — не действие, а просьба: узел, аренду и статус делает библиотека, модель про них
/// ничего не знает и знать не должна.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Ничего не изменилось; перерисовывать не нужно.
    Ignored,
    /// Изменилось состояние экрана: перерисовать.
    Redraw,
    /// Спросить подтверждение (текст — что именно подтверждают).
    Ask(Intent),
    /// Выполнить просьбу модели.
    Act(Intent),
    /// Выйти из TUI.
    Quit,
}

/// Сколько строк остаётся между курсором и границей окна, когда окно начинает двигаться.
///
/// Четыре сверху и четыре снизу — симметрично: при чтении вверх над курсором помещается примерно
/// столько же. Живёт в модели, потому что запас — часть правила движения, а не раскладки: его
/// применяет и прокрутка панелей, и окно списка.
pub const SCROLL_MARGIN: usize = 4;

/// Состояние экрана.
///
/// Размеры колонок — числа, а не данные: модели нужно только знать, докуда можно двигать курсор.
/// Сами строки живут у вызывающего, и это ещё одна причина, по которой модель проверяема без базы.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct State {
    pub mode: Mode,
    /// Сколько строк в каждой колонке — граница движения по вертикали.
    pub rows: Vec<usize>,
    pub column: usize,
    pub row: usize,
    /// Введённый текст поиска или формы.
    pub input: String,
    /// Экран, на который вернёт `Back` (из справки — туда, откуда пришли).
    pub back_to: Option<Mode>,
    /// Что подтверждают, пока экран `Confirm`.
    pub pending: Option<Intent>,
    /// Взведённое действие для цифры в карточке; `Edit` по умолчанию и после каждой цифры.
    pub card_action: CardAction,
    /// Зачем открыт поиск; `Open` по умолчанию.
    pub search_purpose: SearchPurpose,
    /// Допустимые переходы из текущего статуса — их нумерует экран выбора.
    ///
    /// Заполняется вызывающим перед открытием выбора: матрица и вид узла живут в библиотеке, и
    /// второй их экземпляр в модели разошёлся бы с первым.
    pub statuses: Vec<String>,
    /// Статус, выбранный под номером и ждущий подтверждения.
    pub chosen_status: Option<String>,
    /// Вид доски: список или канбан.
    pub view: View,
    /// Прокрутка текстовых панелей: карточки узла и описания под канбаном.
    ///
    /// Отдельно от курсора, потому что панель — это текст, а не список выбора: у неё нет строки,
    /// на которую можно встать, и «двигать выбор» в ней нечего. И отдельно друг от друга, потому
    /// что это две разные панели: карточка открыта поверх доски, а описание под канбаном меняется
    /// с движением курсора, и пролистанное в одной не должно уводить другую.
    pub card_scroll: usize,
    pub detail_scroll: usize,
    /// Сдвиг КАЖДОЙ таблицы карточки вбок, по порядку таблиц.
    ///
    /// Отдельно от `card_scroll`: вбок едет только таблица, а текст вокруг стоит. Вектор, а не
    /// одно число — в карточке бывает несколько таблиц, и каждая едет своим ходом.
    pub table_hscroll: Vec<usize>,
    /// Смещение окна списка: сколько строк прокручено сверху.
    ///
    /// Хранится, а не выводится из курсора. Пока окно вычислялось как `курсор − запас`, курсор
    /// стоял на одной и той же строке от верха, и при движении вверх «ехало» всё вместе с ним:
    /// подняться по списку было нельзя, хотя видно было, что сверху есть строки. Теперь окно стоит,
    /// пока курсор внутри него, и двигается, только когда курсор упирается в границу с запасом.
    pub list_scroll: usize,
    /// То же по колонкам канбана: у каждой колонки своё смещение и своя высота.
    pub column_scroll: Vec<usize>,
    /// Что получает движение: узлы или панель проектов.
    pub focus: Focus,
    /// Сколько проектов в базе — граница движения по панели.
    pub projects: usize,
    /// Номер проекта, который показан на доске.
    pub active: usize,
    /// Поля формы: подпись и значение. Заполняется вызывающим перед открытием формы.
    pub fields: Vec<Field>,
    /// Номер поля, в которое идёт ввод.
    pub field: usize,
    /// Что делаем формой: создать узел (`None`) или править этот узел (`Some(адрес)`).
    pub editing: Option<String>,
    /// Найденные узлы: адрес и название — то, что видно в списке результатов.
    pub results: Vec<(String, String)>,
    /// Номер выбранного результата поиска.
    pub result: usize,
}

/// Поле формы: подпись для экрана и значение.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Field {
    pub label: &'static str,
    pub value: String,
}

impl State {
    /// Поле, в которое идёт ввод: у формы — текущее, у поиска — строка запроса.
    fn editing_field(&mut self) -> Option<&mut String> {
        if matches!(self.mode, Mode::Form | Mode::Note | Mode::Filter) {
            self.fields
                .get_mut(self.field)
                .map(|field| &mut field.value)
        } else {
            Some(&mut self.input)
        }
    }
}

impl State {
    /// Состояние доски с известным числом строк по колонкам.
    pub fn new(rows: Vec<usize>) -> Self {
        Self {
            rows,
            ..Self::default()
        }
    }

    /// Сколько строк в текущей колонке.
    pub fn rows_here(&self) -> usize {
        self.rows.get(self.column).copied().unwrap_or(0)
    }

    /// Применяет намерение и отвечает, что делать дальше.
    ///
    /// Метод меняет только состояние экрана: ни база, ни терминал здесь не участвуют.
    pub fn apply(&mut self, intent: Intent) -> Outcome {
        use Intent as I;
        use Outcome as O;

        // Подтверждение разбирается первым: на экране `Confirm` любое намерение означает ответ,
        // а не новое действие — иначе `y` ушло бы в доску как обычная клавиша.
        if self.mode == Mode::Confirm {
            return match intent {
                I::Confirm => {
                    let pending = self.pending.take().unwrap_or(I::Cancel);
                    self.mode = self.back_to.unwrap_or(Mode::Board);
                    self.back_to = None;
                    O::Act(pending)
                }
                I::Cancel => {
                    self.pending = None;
                    self.mode = self.back_to.unwrap_or(Mode::Board);
                    self.back_to = None;
                    O::Redraw
                }
                _ => O::Ignored,
            };
        }

        match intent {
            // Редактор многострочного текста живёт на экране (`App`): у модели нет ни буфера, ни
            // решения, что делать с нажатием, — её дело назвать намерение, а не исполнять его.
            I::EditText
            | I::Editor(_)
            | I::EditorDiscard
            | I::EditComment(_)
            | I::ArmCard(_)
            | I::DeleteComment(_)
            | I::UnlinkBlocker(_)
            | I::LinkBlocker
            | I::MoveNode
            | I::ApplyMove
            | I::SearchPurpose(_) => O::Act(intent),
            I::MoveDown => self.step(1),
            I::MoveUp => self.step(-1),
            I::ColumnRight => self.shift_column(1),
            I::ColumnLeft => self.shift_column(-1),
            I::Open => match self.mode {
                Mode::Board => {
                    self.mode = Mode::Node;
                    O::Redraw
                }
                _ => O::Act(I::Open),
            },
            I::Back => match self.mode {
                Mode::Board => O::Ignored,
                Mode::Search => {
                    self.input.clear();
                    // Поиск мог быть открыт из карточки (назначить зависимость) — тогда возврат
                    // идёт туда, откуда пришли, а не на доску. Доска остаётся исходом по умолчанию.
                    self.search_purpose = SearchPurpose::Open;
                    self.mode = self.back_to.take().unwrap_or(Mode::Board);
                    O::Redraw
                }
                _ => {
                    self.mode = self.back_to.take().unwrap_or(Mode::Board);
                    O::Redraw
                }
            },
            I::Help => {
                if self.mode == Mode::Help {
                    return O::Ignored;
                }
                self.back_to = Some(self.mode);
                self.mode = Mode::Help;
                O::Redraw
            }
            I::Search => {
                self.input.clear();
                self.mode = Mode::Search;
                O::Redraw
            }
            I::Type(c) => {
                if let Some(text) = self.editing_field() {
                    text.push(c);
                }
                // В поиске ввод меняет запрос, а значит и результаты: об этом сообщается
                // вызывающему, иначе список остался бы от предыдущей буквы.
                if self.mode == Mode::Search {
                    return O::Act(I::SearchRun);
                }
                O::Redraw
            }
            I::Erase => {
                if let Some(text) = self.editing_field() {
                    text.pop();
                }
                if self.mode == Mode::Search {
                    return O::Act(I::SearchRun);
                }
                O::Redraw
            }
            I::FieldNext => {
                if matches!(self.mode, Mode::Form | Mode::Filter) {
                    // По кругу: из последнего поля Tab ведёт в первое, и выйти из формы можно
                    // только Esc или записью — «Tab в никуда» читается как зависание.
                    let count = self.fields.len();
                    if count > 0 {
                        self.field = (self.field + 1) % count;
                        return O::Redraw;
                    }
                }
                O::Act(I::FieldNext)
            }
            I::FieldPrev => {
                if matches!(self.mode, Mode::Form | Mode::Filter) {
                    let count = self.fields.len();
                    if count > 0 {
                        self.field = (self.field + count - 1) % count;
                        return O::Redraw;
                    }
                }
                O::Act(I::FieldPrev)
            }
            I::Quit => {
                // Незаписанный ввод терять молча нельзя: `q` в форме — это вопрос, а не выход.
                if !self.input.is_empty() {
                    self.back_to = Some(self.mode);
                    self.pending = Some(I::Quit);
                    self.mode = Mode::Confirm;
                    O::Ask(I::Quit)
                } else {
                    O::Quit
                }
            }
            I::Release => {
                // Отпускание аренды — не одно действие, а три разных, и разница между ними в
                // СТАТУСЕ узла: завершённая работа закрывает его, снятая и проваленная
                // возвращают в `todo`. Поэтому сперва выбор исхода, потом подтверждение: одно
                // нажатие не должно решать за человека, закрыта задача или нет.
                self.mode = Mode::Outcome;
                O::Redraw
            }
            I::ArchiveNode | I::DeleteNode => {
                // Оба действия убирают узел с экрана (архив скрывает, удаление исключает), и оба
                // необратимы одним нажатием, поэтому идут через подтверждение, а после — на доску.
                self.back_to = Some(Mode::Board);
                self.pending = Some(intent);
                self.mode = Mode::Confirm;
                O::Ask(intent)
            }
            I::CompleteWork | I::ReleaseWork | I::FailWork => {
                self.back_to = Some(Mode::Board);
                self.pending = Some(intent);
                self.mode = Mode::Confirm;
                O::Ask(intent)
            }
            I::ChangeStatus => {
                // Не свободный ввод, а список из матрицы: набрать недопустимый статус руками
                // нельзя, и отказ приходит не из глубины SQL.
                // Пустой список — это «отсюда никуда нельзя»: экран выбора не открывается, а
                // что сказать человеку, решает вызывающий (у модели нет строки состояния).
                if self.statuses.is_empty() {
                    return O::Ignored;
                }
                self.mode = Mode::Status;
                O::Redraw
            }
            I::ChooseStatus(digit) => {
                let index = (digit as u8).wrapping_sub(b'1') as usize;
                let Some(status) = self.statuses.get(index).cloned() else {
                    return O::Ignored;
                };
                self.chosen_status = Some(status);
                self.pending = Some(I::ApplyStatus);
                self.back_to = Some(Mode::Board);
                self.mode = Mode::Confirm;
                O::Ask(I::ApplyStatus)
            }
            I::Cancel => {
                // Отмена в выборе (исхода, статуса, формы) возвращает на доску: иначе экран
                // остаётся в режиме, из которого нет выхода, кроме выбора.
                if matches!(
                    self.mode,
                    Mode::Outcome | Mode::Status | Mode::Form | Mode::Note | Mode::Filter
                ) {
                    self.mode = Mode::Board;
                    self.fields.clear();
                    self.field = 0;
                    self.editing = None;
                    O::Redraw
                } else {
                    O::Ignored
                }
            }
            I::NextTheme => O::Act(I::NextTheme),
            I::ToggleDone => O::Act(I::ToggleDone),
            I::ToggleArchived => O::Act(I::ToggleArchived),
            I::ToggleDeleted => O::Act(I::ToggleDeleted),
            I::RestoreNode => O::Act(I::RestoreNode),
            I::ToggleBranch => O::Act(I::ToggleBranch),
            I::FilterOpen => O::Act(I::FilterOpen),
            I::HoldingsOpen => O::Act(I::HoldingsOpen),
            I::NextOpen => O::Act(I::NextOpen),
            I::LogOpen => O::Act(I::LogOpen),
            I::OverviewOpen => O::Act(I::OverviewOpen),
            I::LogFilterNode => O::Act(I::LogFilterNode),
            // Панели листает экран, а не модель: предел прокрутки и высоту панели знает кадр.
            // Здесь эти намерения — «ничего не знаю», а не ошибка.
            // Прокрутку двигает приложение: предел и шаг знает кадр, а модель состояния кадра не
            // видит. Здесь она только названа, чтобы у каждой ветки был ответ.
            I::ScrollDown
            | I::ScrollUp
            | I::ScrollPageDown
            | I::ScrollPageUp
            | I::ScrollTop
            | I::ScrollLeft
            | I::ScrollRight => O::Ignored,
            I::ToggleView => {
                self.view = match self.view {
                    View::List => View::Kanban,
                    View::Kanban => View::List,
                };
                O::Redraw
            }
            I::FocusNext => {
                // Без проектов панель пуста, и фокус на ней означал бы, что клавиши движения
                // перестали двигать то, что видно.
                if self.projects == 0 {
                    return O::Ignored;
                }
                self.focus = match self.focus {
                    Focus::Board => Focus::Projects,
                    Focus::Projects => Focus::Board,
                };
                O::Redraw
            }
            I::ProjectUp => self.step_project(-1),
            I::ProjectDown => self.step_project(1),
            I::ProjectOpen => {
                self.focus = Focus::Board;
                O::Act(I::ProjectOpen)
            }
            I::SearchRun | I::SearchOpen | I::SubmitForm | I::ResultDown | I::ResultUp => {
                O::Act(intent)
            }
            I::Confirm | I::ApplyStatus => O::Ignored,
            I::Claim | I::Create | I::Insert | I::Edit | I::AddComment | I::RenewLease => {
                O::Act(intent)
            }
        }
    }

    /// Движение по панели проектов.
    ///
    /// Курсор проекта НЕ подтягивается к границам молча: на панели из одного проекта движение
    /// ничего не меняет и отвечает «нечего делать», а не перерисовывает тот же кадр.
    fn step_project(&mut self, delta: isize) -> Outcome {
        if self.projects == 0 {
            return Outcome::Ignored;
        }
        let next = self.active as isize + delta;
        let clamped = next.clamp(0, self.projects as isize - 1) as usize;
        if clamped == self.active {
            Outcome::Ignored
        } else {
            self.active = clamped;
            Outcome::Redraw
        }
    }

    /// Движение по строкам сквозь группы состояний.
    ///
    /// В виде «список» строки идут подряд: за последней строкой группы сразу начинается следующая
    /// группа. Курсор, упирающийся в границу, заставлял бы жать `l` там, где взгляд уже читает
    /// следующую группу, и в канбане то же движение вниз читается как переход к следующей
    /// колонке. Пустые группы пропускаются: в них нечего выбрать, а `Enter` на пустой строке
    /// открыл бы узел чужого столбца.
    fn step(&mut self, delta: isize) -> Outcome {
        if self.rows.is_empty() {
            return Outcome::Ignored;
        }
        let len = self.rows_here();
        let next = self.row as isize + delta;
        if next >= 0 && (next as usize) < len {
            self.row = next as usize;
            return Outcome::Redraw;
        }
        // Граница группы: ищем ближайшую непустую в ту же сторону.
        match self.neighbour_column(delta) {
            Some((column, row)) => {
                self.column = column;
                self.row = row;
                Outcome::Redraw
            }
            None => {
                // Край доски: курсор остаётся там, где был, но пустая строка не остаётся
                // выбранной — иначе переход к следующей колонке открыл бы чужой узел.
                if len == 0 {
                    self.row = 0;
                }
                Outcome::Ignored
            }
        }
    }

    /// Ближайшая непустая колонка в сторону `delta` и строка, с которой в неё входят: сверху —
    /// первая, снизу — последняя.
    fn neighbour_column(&self, delta: isize) -> Option<(usize, usize)> {
        let mut column = self.column as isize + delta;
        while column >= 0 && (column as usize) < self.rows.len() {
            let len = self.rows[column as usize];
            if len > 0 {
                let row = if delta > 0 { 0 } else { len - 1 };
                return Some((column as usize, row));
            }
            column += delta;
        }
        None
    }

    /// Переход между колонками: курсор остаётся в пределах новой колонки.
    fn shift_column(&mut self, delta: isize) -> Outcome {
        if self.rows.is_empty() {
            return Outcome::Ignored;
        }
        let next = self.column as isize + delta;
        let clamped = next.clamp(0, self.rows.len() as isize - 1) as usize;
        if clamped == self.column {
            return Outcome::Ignored;
        }
        self.column = clamped;
        // Строка не переносится «как была»: в новой колонке строк может быть меньше, и курсор
        // обязан остаться внутри неё, иначе `Enter` откроет узел из чужого столбца.
        let len = self.rows_here();
        self.row = if len == 0 { 0 } else { self.row.min(len - 1) };
        Outcome::Redraw
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Intent as I;
    use Key as K;

    /// Таблица клавиш проверяется ЦЕЛИКОМ: каждая строка — отдельное утверждение, иначе
    /// забытая строка (например `?` в карточке) проходит незамеченной, а на экране это клавиша,
    /// которая молчит.
    #[test]
    fn every_board_key_maps_to_its_intention() {
        let table = [
            (K::Char('j'), I::MoveDown),
            (K::Down, I::MoveDown),
            (K::Char('k'), I::MoveUp),
            (K::Up, I::MoveUp),
            // Колонки — только стрелками: `h` занят справкой, и пара `h`/`l` разъехалась бы.
            (K::Left, I::ColumnLeft),
            (K::Right, I::ColumnRight),
            (K::Enter, I::Open),
            (K::Esc, I::Back),
            (K::Char('h'), I::Help),
            (K::Char('?'), I::Help),
            (K::Char('c'), I::Claim),
            (K::Char('r'), I::Release),
            (K::Char('s'), I::ChangeStatus),
            (K::Char('a'), I::Create),
            (K::Char('e'), I::Edit),
            (K::Char('m'), I::AddComment),
            (K::Char('/'), I::Search),
            (K::Char('q'), I::Quit),
        ];
        for (key, expected) in table {
            assert_eq!(intent(Mode::Board, key), Some(expected), "на доске {key:?}");
            // В карточке отличается только движение: там листают текст, а не выбор. Всё остальное
            // обязано совпадать с доской — иначе клавиша работает в одном виде и молчит в другом.
            // Стрелки влево-вправо в карточке листают её вбок (таблица шире панели), а на доске
            // переключают колонки: это тоже «движение», но по другой оси.
            let moved = matches!(
                key,
                K::Char('j')
                    | K::Char('k')
                    | K::Down
                    | K::Up
                    | K::PageDown
                    | K::PageUp
                    | K::Home
                    | K::Left
                    | K::Right
            );
            if moved {
                assert!(
                    matches!(
                        intent(Mode::Node, key),
                        Some(
                            I::ScrollDown
                                | I::ScrollUp
                                | I::ScrollPageDown
                                | I::ScrollPageUp
                                | I::ScrollTop
                                | I::ScrollLeft
                                | I::ScrollRight
                        )
                    ),
                    "в карточке узла {key:?} должно листать текст, а не двигать выбор"
                );
            } else {
                assert_eq!(
                    intent(Mode::Node, key),
                    Some(expected),
                    "в карточке узла {key:?}"
                );
            }
        }
    }

    /// В полях ввода печатный символ — это буква, а не команда: `q` в названии узла не выходит.
    #[test]
    fn typing_in_a_field_is_text_not_a_command() {
        for mode in [Mode::Form, Mode::Search] {
            assert_eq!(intent(mode, K::Char('q')), Some(I::Type('q')), "{mode:?}");
            assert_eq!(intent(mode, K::Char('c')), Some(I::Type('c')), "{mode:?}");
            assert_eq!(intent(mode, K::Char('?')), Some(I::Type('?')), "{mode:?}");
            assert_eq!(intent(mode, K::Backspace), Some(I::Erase), "{mode:?}");
            // Enter в форме записывает, в поиске — открывает выбранный результат: одно и то же
            // нажатие в двух режимах значит разное, и это правило живёт в таблице, а не в коде.
            let expected = if mode == Mode::Search {
                I::SearchOpen
            } else {
                I::SubmitForm
            };
            assert_eq!(intent(mode, K::Enter), Some(expected), "{mode:?}");
            assert_eq!(intent(mode, K::Esc), Some(I::Cancel), "{mode:?}");
            // Tab между полями есть только в форме: в поиске поле одно, и движение по нему
            // ничего не значит — там стрелки листают РЕЗУЛЬТАТЫ.
            if mode == Mode::Form {
                assert_eq!(intent(mode, K::Tab), Some(I::FieldNext), "{mode:?}");
                assert_eq!(intent(mode, K::BackTab), Some(I::FieldPrev), "{mode:?}");
            } else {
                assert_eq!(intent(mode, K::Tab), None, "{mode:?}");
                assert_eq!(intent(mode, K::Down), Some(I::ResultDown), "{mode:?}");
                assert_eq!(intent(mode, K::Up), Some(I::ResultUp), "{mode:?}");
            }
        }
    }

    /// Архив и удаление — действия карточки; на доске те же клавиши значат другое.
    #[test]
    fn the_card_archives_and_deletes_while_the_board_only_filters() {
        assert_eq!(intent(Mode::Node, K::Char('A')), Some(I::ArchiveNode));
        assert_eq!(intent(Mode::Node, K::Char('d')), Some(I::DeleteNode));
        // На доске `A` — показ архива, `d` свободна: одно нажатие не может значить двух вещей.
        assert_eq!(intent(Mode::Board, K::Char('A')), Some(I::ToggleArchived));
        assert_eq!(intent(Mode::Board, K::Char('d')), None);

        // Оба действия спрашивают подтверждение: узел уходит с экрана, и это необратимо.
        for wanted in [I::ArchiveNode, I::DeleteNode] {
            let mut state = State::new(vec![1]);
            state.mode = Mode::Node;
            assert_eq!(state.apply(wanted), Outcome::Ask(wanted), "{wanted:?}");
            assert_eq!(state.mode, Mode::Confirm, "{wanted:?} без вопроса");
            assert_eq!(
                state.pending,
                Some(wanted),
                "{wanted:?} потерян в подтверждении"
            );
        }
    }

    /// Insert вставляет: на доске задачу, в карточке комментарий. Клавиша одна, смысл зависит
    /// от экрана — и оба пути обязаны быть объявлены в таблице `surface.rs`.
    #[test]
    fn insert_means_task_on_the_board_and_comment_in_the_card() {
        assert_eq!(intent(Mode::Board, K::Insert), Some(I::Insert));
        assert_eq!(intent(Mode::Node, K::Insert), Some(I::AddComment));

        // Модель получает намерение уже разобранным по экрану: `I::Insert` до неё доходит только
        // с доски, в карточке та же клавиша приходит как `I::AddComment`.
        let mut state = State::new(vec![1]);
        assert_eq!(state.apply(I::Insert), Outcome::Act(I::Insert));
        state.mode = Mode::Node;
        assert_eq!(state.apply(I::AddComment), Outcome::Act(I::AddComment));
    }

    /// Цифра в карточке открывает комментарий под этим номером; на доске цифры свободны.
    ///
    /// Проверяются обе стороны: и что нажатие доходит до правки, и что на доске оно молчит —
    /// иначе цифра начнёт открывать комментарий там, где комментариев нет.
    #[test]
    fn a_digit_in_the_card_opens_that_comment() {
        for (digit, index) in [('1', 0), ('2', 1), ('5', 4)] {
            assert_eq!(
                intent(Mode::Node, K::Char(digit)),
                Some(I::EditComment(index)),
                "{digit}"
            );
        }
        // Шестёрка и дальше номеров не имеет: карточка показывает пять последних.
        assert_eq!(intent(Mode::Node, K::Char('6')), None);
        assert_eq!(intent(Mode::Board, K::Char('1')), None);

        let mut state = State::new(vec![1]);
        state.mode = Mode::Node;
        assert_eq!(
            state.apply(I::EditComment(2)),
            Outcome::Act(I::EditComment(2))
        );
    }

    /// `x` в карточке взводит удаление, но цифра остаётся цифрой: что она значит, решает экран,
    /// у которого есть сам комментарий. Модель, знающая о базе, разошлась бы с ней.
    #[test]
    fn x_arms_the_delete_while_a_digit_stays_a_digit() {
        assert_eq!(
            intent(Mode::Node, K::Char('x')),
            Some(I::ArmCard(CardAction::Delete)),
            "x не взводит удаление"
        );
        assert_eq!(
            intent(Mode::Node, K::Char('3')),
            Some(I::EditComment(2)),
            "цифра перестала быть номером комментария"
        );
        // На доске `x` свободен: удаление комментария там не к чему отнести.
        assert_eq!(intent(Mode::Board, K::Char('x')), None);
    }

    /// `l`/`L` привязывают и снимают зависимость только в карточке.
    ///
    /// На доске `l` свободен: там нет узла, к которому привязывать зависимость, и молчаливое
    /// действие по этой клавише было бы худшим — человек ждёт список, а получает связь. Заглавная
    /// `L` на доске занята панелью держателей, поэтому проверяется именно `l`.
    #[test]
    fn l_links_and_shift_l_arms_the_unlink_in_the_card_only() {
        assert_eq!(intent(Mode::Node, K::Char('l')), Some(I::LinkBlocker));
        assert_eq!(
            intent(Mode::Node, K::Char('L')),
            Some(I::ArmCard(CardAction::Unlink)),
            "L не взводит снятие зависимости"
        );
        assert_eq!(intent(Mode::Board, K::Char('l')), None);
    }

    /// `V` показывает удалённые и не спорит с соседями: `v` — вид доски, `D` — выполненное,
    /// `A` — архив, `B` — ветка. Пять переключателей вида живут одним рядом.
    #[test]
    fn shift_v_toggles_deleted_apart_from_its_neighbours() {
        assert_eq!(intent(Mode::Board, K::Char('V')), Some(I::ToggleDeleted));
        assert_eq!(intent(Mode::Board, K::Char('v')), Some(I::ToggleView));
        assert_eq!(intent(Mode::Board, K::Char('D')), Some(I::ToggleDone));
        assert_eq!(intent(Mode::Board, K::Char('A')), Some(I::ToggleArchived));
        assert_eq!(intent(Mode::Board, K::Char('B')), Some(I::ToggleBranch));
    }

    /// `F` открывает панель фильтров, а панель вводит те же клавиши, что форма, кроме Ctrl+E.
    #[test]
    fn shift_f_opens_the_filter_panel_which_types_like_a_form() {
        assert_eq!(intent(Mode::Board, K::Char('F')), Some(I::FilterOpen));
        // Соседи по ряду не тронуты.
        assert_eq!(intent(Mode::Board, K::Char('D')), Some(I::ToggleDone));
        assert_eq!(intent(Mode::Board, K::Char('V')), Some(I::ToggleDeleted));
        assert_eq!(intent(Mode::Board, K::Char('B')), Some(I::ToggleBranch));
        // Печатный символ в панели — ввод, а не команда: `q` там буква, а не выход.
        assert_eq!(intent(Mode::Filter, K::Char('q')), Some(I::Type('q')));
        assert_eq!(intent(Mode::Filter, K::Enter), Some(I::SubmitForm));
        assert_eq!(intent(Mode::Filter, K::Esc), Some(I::Cancel));
        // Многострочный редактор фильтру не нужен: поля короткие.
        assert_eq!(intent(Mode::Filter, K::Ctrl('e')), None);
        assert_eq!(intent(Mode::Form, K::Ctrl('e')), Some(I::EditText));
    }

    /// `p` открывает перенос, `L`/`l` — зависимости: клавиши карточки не спорят между собой.
    #[test]
    fn p_opens_the_move_and_does_not_take_another_card_key() {
        assert_eq!(intent(Mode::Node, K::Char('p')), Some(I::MoveNode));
        assert_eq!(intent(Mode::Node, K::Char('l')), Some(I::LinkBlocker));
        assert_eq!(
            intent(Mode::Node, K::Char('L')),
            Some(I::ArmCard(CardAction::Unlink))
        );
        assert_eq!(intent(Mode::Node, K::Char('m')), Some(I::AddComment));
        // На доске `p` свободна: переносить там нечего, курсор — не открытый узел.
        assert_eq!(intent(Mode::Board, K::Char('p')), None);
    }

    /// `L` открывает держателей, и это не `H`/`h` (справка) и не `r` (снять аренду).
    ///
    /// Проверка не косметическая: первая попытка взять `H` сделала ветку недостижимой, потому что
    /// `H` уже открывал справку, и предупреждение компилятора это поймало. Тест держит выбор ключа.
    #[test]
    fn l_opens_the_holders_panel_without_touching_help_or_release() {
        assert_eq!(intent(Mode::Board, K::Char('L')), Some(I::HoldingsOpen));
        assert_eq!(intent(Mode::Board, K::Char('H')), Some(I::Help));
        assert_ne!(intent(Mode::Board, K::Char('r')), Some(I::HoldingsOpen));
    }

    /// `N` открывает «что дальше» и не спорит с `n` (отказ в подтверждении).
    ///
    /// Соседство не случайное: строчная `n` — это «нет» в диалоге подтверждения, и открытие
    /// панели той же клавишей означало бы, что отказ и переход живут на одной кнопке.
    #[test]
    fn shift_n_opens_the_next_panel_apart_from_the_no_answer() {
        assert_eq!(intent(Mode::Board, K::Char('N')), Some(I::NextOpen));
        assert_ne!(intent(Mode::Board, K::Char('n')), Some(I::NextOpen));
        // На самой панели клавиши те же, что у держателей: обе — список.
        assert_eq!(intent(Mode::Next, K::Char('j')), Some(I::MoveDown));
        assert_eq!(intent(Mode::Next, K::Enter), Some(I::Open));
        assert_eq!(intent(Mode::Next, K::Esc), Some(I::Back));
    }

    /// `G` и `I` открывают журнал и обзор и не спорят с `j`/`k` и с `H` (справка).
    ///
    /// `J` рядом с `j`/`k` читалась бы как движение по списку, а `H` уже занята справкой;
    /// поэтому журнал — `G` (`log` → журнал), обзор — `I` (сведения).
    #[test]
    fn shift_g_and_shift_i_open_the_log_and_the_overview() {
        assert_eq!(intent(Mode::Board, K::Char('G')), Some(I::LogOpen));
        assert_eq!(intent(Mode::Board, K::Char('I')), Some(I::OverviewOpen));
        assert_eq!(intent(Mode::Board, K::Char('H')), Some(I::Help));
        assert_ne!(intent(Mode::Board, K::Char('j')), Some(I::LogOpen));
        // В журнале `f` переключает отбор по узлу, в обзоре двигать нечего.
        assert_eq!(intent(Mode::Log, K::Char('f')), Some(I::LogFilterNode));
        assert_eq!(intent(Mode::Overview, K::Char('j')), None);
        assert_eq!(intent(Mode::Overview, K::Esc), Some(I::Back));
    }

    /// Подтверждение отвечает только на `y` и `n`; остальные клавиши его не закрывают.
    #[test]
    fn confirm_answers_only_yes_and_no() {
        for key in [K::Char('y'), K::Char('Y'), K::Enter] {
            assert_eq!(intent(Mode::Confirm, key), Some(I::Confirm), "{key:?}");
        }
        for key in [K::Char('n'), K::Char('N'), K::Esc] {
            assert_eq!(intent(Mode::Confirm, key), Some(I::Cancel), "{key:?}");
        }
        for key in [K::Char('j'), K::Char('q'), K::Tab, K::Down] {
            assert_eq!(intent(Mode::Confirm, key), None, "{key:?} закрыл вопрос");
        }
    }

    /// Неизвестная клавиша молчит, а не делает что-то «по умолчанию».
    #[test]
    fn an_unbound_key_does_nothing() {
        for key in [K::Char('z'), K::Char('ы'), K::Backspace] {
            assert_eq!(intent(Mode::Board, key), None, "{key:?}");
        }
    }

    /// Панель проектов и второй вид доски привязаны к клавишам, и это проверяется отдельно:
    /// пока клавиша не привязана, о ней молчат и тест «неизвестная молчит», и тест таблицы —
    /// получается функция, которой нет.
    #[test]
    fn the_project_panel_and_the_view_switch_have_their_keys() {
        assert_eq!(intent(Mode::Board, K::Tab), Some(I::FocusNext));
        assert_eq!(intent(Mode::Board, K::Char('v')), Some(I::ToggleView));

        assert_eq!(panel_intent(K::Char('j')), Some(I::ProjectDown));
        assert_eq!(panel_intent(K::Down), Some(I::ProjectDown));
        assert_eq!(panel_intent(K::Char('k')), Some(I::ProjectUp));
        assert_eq!(panel_intent(K::Enter), Some(I::ProjectOpen));
        assert_eq!(panel_intent(K::Tab), Some(I::FocusNext));
        assert_eq!(panel_intent(K::Esc), Some(I::FocusNext));
        // На панели `q` не выходит: выход — общая клавиша, и панель её не перехватывает.
        assert_eq!(panel_intent(K::Char('q')), None);
    }

    /// `v` переключает вид и обратно, `Tab` — фокус; без проектов фокус на панель не уходит.
    #[test]
    fn the_view_switches_and_focus_needs_projects() {
        let mut state = State::new(vec![1]);
        assert_eq!(state.view, View::List);
        assert_eq!(state.apply(I::ToggleView), Outcome::Redraw);
        assert_eq!(state.view, View::Kanban);
        assert_eq!(state.apply(I::ToggleView), Outcome::Redraw);
        assert_eq!(state.view, View::List);

        // Проектов нет — панели нет, и фокус остался бы на пустоте.
        assert_eq!(state.apply(I::FocusNext), Outcome::Ignored);
        assert_eq!(state.focus, Focus::Board);

        state.projects = 3;
        assert_eq!(state.apply(I::FocusNext), Outcome::Redraw);
        assert_eq!(state.focus, Focus::Projects);
        assert_eq!(state.apply(I::FocusNext), Outcome::Redraw);
        assert_eq!(state.focus, Focus::Board);
    }

    /// Курсор панели ходит по проектам и не выходит за границы; `Enter` просит переключение.
    #[test]
    fn the_project_cursor_stays_within_the_panel() {
        let mut state = State::new(vec![1]);
        state.projects = 3;
        assert_eq!(state.apply(I::ProjectUp), Outcome::Ignored, "уже на первом");
        assert_eq!(state.apply(I::ProjectDown), Outcome::Redraw);
        assert_eq!(state.active, 1);
        assert_eq!(state.apply(I::ProjectDown), Outcome::Redraw);
        assert_eq!(state.active, 2);
        assert_eq!(state.apply(I::ProjectDown), Outcome::Ignored, "край панели");

        assert_eq!(state.apply(I::ProjectOpen), Outcome::Act(I::ProjectOpen));
        assert_eq!(state.focus, Focus::Board, "после выбора фокус не вернулся");
    }

    /// Курсор не выходит за доску ни вверх, ни вниз, и на пустой колонке не двигается.
    ///
    /// Вниз с последней строки он уходит в следующую группу, но здесь следующая колонка пуста —
    /// значит двигаться некуда, и это тоже проверяется.
    #[test]
    fn the_cursor_stays_inside_the_list() {
        let mut state = State::new(vec![3, 0]);
        assert_eq!(
            state.apply(I::MoveUp),
            Outcome::Ignored,
            "уже на первой строке"
        );
        assert_eq!(state.apply(I::MoveDown), Outcome::Redraw);
        assert_eq!(state.row, 1);
        assert_eq!(state.apply(I::MoveDown), Outcome::Redraw);
        assert_eq!(state.row, 2);
        assert_eq!(
            state.apply(I::MoveDown),
            Outcome::Ignored,
            "на последней строке движение вниз ничего не меняет"
        );
        assert_eq!(state.row, 2, "курсор уехал за последнюю строку");
        assert_eq!(
            state.apply(I::ColumnRight),
            Outcome::Redraw,
            "вторая колонка существует"
        );
        assert_eq!(
            (state.column, state.row),
            (1, 0),
            "пустая колонка ставит курсор в 0"
        );
        assert_eq!(
            state.apply(I::MoveDown),
            Outcome::Ignored,
            "в пустой колонке двигаться некуда"
        );
        assert_eq!(state.row, 0);
    }

    /// Курсор идёт по строкам сквозь группы: за последней строкой — первая строка следующей.
    ///
    /// В виде «список» строки идут подряд, и остановка на границе группы заставляла бы жать `l`
    /// там, где взгляд уже читает следующую группу.
    #[test]
    fn the_cursor_crosses_into_the_next_group() {
        let mut state = State::new(vec![2, 2, 1]);
        assert_eq!(state.apply(I::MoveDown), Outcome::Redraw);
        assert_eq!((state.column, state.row), (0, 1));

        assert_eq!(
            state.apply(I::MoveDown),
            Outcome::Redraw,
            "за границей группы есть продолжение"
        );
        assert_eq!(
            (state.column, state.row),
            (1, 0),
            "курсор не перешёл в следующую группу"
        );
        assert_eq!(state.apply(I::MoveDown), Outcome::Redraw);
        assert_eq!((state.column, state.row), (1, 1));
        assert_eq!(state.apply(I::MoveDown), Outcome::Redraw);
        assert_eq!((state.column, state.row), (2, 0));

        // Край доски: дальше строк нет, и курсор остаётся на месте.
        assert_eq!(state.apply(I::MoveDown), Outcome::Ignored);
        assert_eq!((state.column, state.row), (2, 0));

        // Вверх — обратно, на последнюю строку предыдущей группы.
        assert_eq!(state.apply(I::MoveUp), Outcome::Redraw);
        assert_eq!(
            (state.column, state.row),
            (1, 1),
            "вверх входит в предыдущую группу снизу"
        );
    }

    /// Пустые группы пропускаются: курсор не встаёт на строку, которой нет.
    ///
    /// `Enter` на такой строке открыл бы узел соседнего столбца — ровно то, от чего защищает
    /// `switching_columns_clamps_the_row`.
    #[test]
    fn the_cursor_skips_empty_groups() {
        let mut state = State::new(vec![1, 0, 0, 2]);
        assert_eq!(state.apply(I::MoveDown), Outcome::Redraw);
        assert_eq!(
            (state.column, state.row),
            (3, 0),
            "пустые группы не приняли курсор"
        );
        assert_eq!(state.apply(I::MoveDown), Outcome::Redraw);
        assert_eq!((state.column, state.row), (3, 1));
        assert_eq!(state.apply(I::MoveDown), Outcome::Ignored);

        assert_eq!(state.apply(I::MoveUp), Outcome::Redraw);
        assert_eq!((state.column, state.row), (3, 0));
        assert_eq!(state.apply(I::MoveUp), Outcome::Redraw);
        assert_eq!(
            (state.column, state.row),
            (0, 0),
            "вверх пустые группы тоже пропускаются"
        );
        assert_eq!(state.apply(I::MoveUp), Outcome::Ignored);
    }

    /// Переход в узкую колонку подтягивает курсор: иначе `Enter` открыл бы узел чужого столбца.
    #[test]
    fn switching_columns_clamps_the_row() {
        let mut state = State::new(vec![10, 2]);
        for _ in 0..9 {
            state.apply(I::MoveDown);
        }
        assert_eq!(state.row, 9);
        state.apply(I::ColumnRight);
        assert_eq!(
            (state.column, state.row),
            (1, 1),
            "курсор обязан войти в новую колонку"
        );
    }

    /// `q` в непустом поле спрашивает, а не выходит: незаписанный ввод не теряется молча.
    #[test]
    fn quitting_asks_when_the_input_is_not_empty() {
        let mut state = State::new(vec![1]);
        state.mode = Mode::Search;
        state.input = "половина запроса".to_string();
        assert_eq!(state.apply(I::Quit), Outcome::Ask(I::Quit));
        assert_eq!(state.mode, Mode::Confirm);

        assert_eq!(state.apply(I::Cancel), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Search, "отмена вернула в поиск");
        assert_eq!(state.input, "половина запроса", "отмена не стёрла ввод");

        assert_eq!(state.apply(I::Quit), Outcome::Ask(I::Quit));
        assert_eq!(
            state.apply(I::Confirm),
            Outcome::Act(I::Quit),
            "подтвердили выход"
        );
        assert_eq!(state.mode, Mode::Search, "доска ждёт решения вызывающего");
    }

    /// Пустое поле выходит сразу: спрашивать не о чем.
    #[test]
    fn quitting_with_an_empty_field_exits_at_once() {
        let mut state = State::new(vec![1]);
        assert_eq!(state.apply(I::Quit), Outcome::Quit);
    }

    /// Опасные действия спрашивают подтверждение, безопасные — нет.
    #[test]
    fn risky_actions_ask_and_safe_ones_do_not() {
        // Смена статуса открывает ВЫБОР из матрицы, а подтверждение спрашивается после выбора
        // (см. `status_choice_lists_the_matrix_and_confirms`). Пустой список допустимых —
        // «отсюда никуда», и экран не открывается.
        let mut state = State::new(vec![1]);
        assert_eq!(state.apply(I::ChangeStatus), Outcome::Ignored);
        assert_eq!(
            state.mode,
            Mode::Board,
            "открылся выбор без допустимых статусов"
        );

        state.statuses = vec!["todo".to_string(), "in_progress".to_string()];
        assert_eq!(state.apply(I::ChangeStatus), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Status);
        for intent in [I::Claim, I::Create, I::Edit, I::AddComment] {
            let mut state = State::new(vec![1]);
            assert_eq!(
                state.apply(intent),
                Outcome::Act(intent),
                "{intent:?} спрашивает лишнее"
            );
        }
        // `Enter` на доске — не просьба к вызывающему, а переход режима: карточка строится из
        // уже прочитанного, второй раз в базу за ней не ходят.
        let mut state = State::new(vec![1]);
        assert_eq!(state.apply(I::Open), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Node);
    }

    /// Справка возвращает туда, откуда пришли, а не всегда на доску.
    #[test]
    fn help_returns_to_where_it_was_called() {
        let mut state = State::new(vec![1]);
        state.mode = Mode::Node;
        assert_eq!(state.apply(I::Help), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Help);
        assert_eq!(state.apply(I::Back), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Node, "справка вернула не туда");
    }

    /// Ввод и стирание: печатный символ добавляется, Backspace убирает последний, на пустом
    /// вводе стирание не паникует.
    #[test]
    fn typing_and_erasing_shape_the_input() {
        let mut state = State::new(vec![1]);
        state.mode = Mode::Search;
        // В поиске ввод ЗАПУСКАЕТ поиск: без этого список результатов остался бы от предыдущей
        // буквы, и «н» показывал бы ответ на «на».
        for c in "abc".chars() {
            assert_eq!(state.apply(I::Type(c)), Outcome::Act(I::SearchRun));
        }
        assert_eq!(state.input, "abc");
        assert_eq!(state.apply(I::Erase), Outcome::Act(I::SearchRun));
        assert_eq!(state.input, "ab");
        state.input.clear();
        assert_eq!(state.apply(I::Erase), Outcome::Act(I::SearchRun));
        assert_eq!(
            state.input, "",
            "стирание на пустом вводе ничего не добавило"
        );
    }

    /// `Esc` в поиске гасит запрос, а не оставляет его висеть на экране.
    #[test]
    fn leaving_search_clears_the_query() {
        let mut state = State::new(vec![1]);
        state.apply(I::Search);
        state.apply(I::Type('x'));
        assert_eq!(state.apply(I::Back), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Board);
        assert_eq!(state.input, "");
    }

    /// Открытие карточки и возврат из неё — два перехода режима, и оба видны вызывающему.
    #[test]
    fn the_card_opens_and_closes() {
        let mut state = State::new(vec![1]);
        assert_eq!(state.apply(I::Open), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Node);
        assert_eq!(state.apply(I::Back), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Board);
    }

    /// Отпускание аренды спрашивает ИСХОД, и только потом подтверждение: разница между исходами
    /// в статусе узла, и одно нажатие не должно решать за человека, закрыта задача или нет.
    #[test]
    fn releasing_asks_for_the_outcome_first() {
        let mut state = State::new(vec![1]);
        assert_eq!(state.apply(I::Release), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Outcome, "не открылся выбор исхода");
        assert_eq!(
            state.pending, None,
            "вопрос о исхоте поставлен раньше времени"
        );

        for (key, work) in [
            (K::Char('d'), I::CompleteWork),
            (K::Char('x'), I::ReleaseWork),
            (K::Char('f'), I::FailWork),
        ] {
            let mut state = State::new(vec![1]);
            state.apply(I::Release);
            assert_eq!(intent(Mode::Outcome, key), Some(work), "{key:?}");
            assert_eq!(state.apply(work), Outcome::Ask(work), "{work:?}");
            assert_eq!(state.pending, Some(work));
            assert_eq!(state.mode, Mode::Confirm);
            assert_eq!(
                state.apply(I::Confirm),
                Outcome::Act(work),
                "{work:?}: подтверждение не сработало"
            );
        }
    }

    /// В выборе исхода нажатие мимо не закрывает узел: только три названные клавиши.
    #[test]
    fn only_the_three_outcome_keys_do_anything() {
        for key in [K::Char('j'), K::Char('q'), K::Char('r'), K::Tab, K::Enter] {
            assert_eq!(
                intent(Mode::Outcome, key),
                None,
                "{key:?} принята как исход"
            );
        }
        assert_eq!(
            intent(Mode::Outcome, K::Esc),
            Some(I::Cancel),
            "выйти из выбора исхода нечем"
        );
    }

    /// Отмена в выборе исхода возвращает на доску, а не оставляет экран без выхода.
    #[test]
    fn cancelling_the_outcome_returns_to_the_board() {
        let mut state = State::new(vec![1]);
        state.apply(I::Release);
        assert_eq!(state.apply(I::Cancel), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Board);
        assert_eq!(state.pending, None);
    }

    /// Выбор статуса: список приходит из матрицы, номер выбирает, подтверждение — после.
    #[test]
    fn status_choice_lists_the_matrix_and_confirms() {
        let mut state = State::new(vec![1]);
        state.statuses = vec![
            "todo".to_string(),
            "in_progress".to_string(),
            "done".to_string(),
        ];
        assert_eq!(state.apply(I::ChangeStatus), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Status);

        assert_eq!(
            intent(Mode::Status, K::Char('2')),
            Some(I::ChooseStatus('2'))
        );
        assert_eq!(
            state.apply(I::ChooseStatus('2')),
            Outcome::Ask(I::ApplyStatus)
        );
        assert_eq!(state.chosen_status.as_deref(), Some("in_progress"));
        assert_eq!(state.mode, Mode::Confirm);

        assert_eq!(state.apply(I::Confirm), Outcome::Act(I::ApplyStatus));
        assert_eq!(
            state.mode,
            Mode::Board,
            "после подтверждения экран не вернулся на доску"
        );
        assert_eq!(
            state.chosen_status.as_deref(),
            Some("in_progress"),
            "выбранный статус потерян до записи"
        );
    }

    /// Номер за пределами списка ничего не выбирает: иначе `9` при двух допустимых переходах
    /// подставил бы несуществующий статус.
    #[test]
    fn a_number_outside_the_list_chooses_nothing() {
        let mut state = State::new(vec![1]);
        state.statuses = vec!["todo".to_string()];
        state.apply(I::ChangeStatus);
        assert_eq!(state.apply(I::ChooseStatus('5')), Outcome::Ignored);
        assert_eq!(state.chosen_status, None);
        assert_eq!(state.mode, Mode::Status, "выбор закрылся без выбора");
    }

    /// В выборе статуса работают только цифры и Esc: `q` не выходит, `j` не двигает курсор —
    /// иначе случайное нажатие сменило бы статус узла.
    #[test]
    fn only_digits_and_escape_in_the_status_chooser() {
        for key in [K::Char('q'), K::Char('j'), K::Enter, K::Tab, K::Char('0')] {
            assert_eq!(intent(Mode::Status, key), None, "{key:?} принята как выбор");
        }
        assert_eq!(intent(Mode::Status, K::Esc), Some(I::Cancel));
        assert_eq!(
            intent(Mode::Status, K::Char('1')),
            Some(I::ChooseStatus('1'))
        );
        assert_eq!(
            intent(Mode::Status, K::Char('9')),
            Some(I::ChooseStatus('9'))
        );
    }

    /// Отмена после выбранного статуса его не применяет: экран возвращается на доску, а узел
    /// остаётся как был.
    #[test]
    fn cancelling_the_confirmation_drops_the_chosen_status() {
        let mut state = State::new(vec![1]);
        state.statuses = vec!["in_progress".to_string()];
        state.apply(I::ChangeStatus);
        state.apply(I::ChooseStatus('1'));
        assert_eq!(state.mode, Mode::Confirm);
        assert_eq!(state.apply(I::Cancel), Outcome::Redraw);
        assert_eq!(state.mode, Mode::Board);
        assert_eq!(
            state.apply(I::ApplyStatus),
            Outcome::Ignored,
            "отменённый переход всё равно применился"
        );
    }
}
