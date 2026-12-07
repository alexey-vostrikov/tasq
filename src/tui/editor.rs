//! Многострочный ввод: текст, курсор и отмена — без единого слова о терминале.
//!
//! Почему своё, а не крейт. Kiro — проприетарный продукт AWS (AWS IP License, целиком IDE на
//! Code OSS, исходников в репозитории нет), брать оттуда код нельзя. Готовые виджеты
//! (`tui-textarea`, `edtui`, `rat-text`) сделаны как самостоятельные экраны: у каждого своя
//! таблица клавиш, своя прокрутка и свой взгляд на буфер. Нам нужно противоположное — буфер,
//! которым управляет наша же `model::intent`, чтобы клавиши оставались объявленными в одном месте
//! и проверялись сторожем паритета. Предпросмотр всё равно наш: `markdown` уже умеет разбирать и
//! красить, а чужой виджет про него ничего не знает.
//!
//! Здесь только состояние и переходы; как это выглядит — забота `tui.rs`.

use super::model::Key;
use super::text;
use unicode_segmentation::UnicodeSegmentation;

/// Глубина отмены. Текст задачи — абзац, а не роман; снимки множатся на число строк.
const UNDO_LIMIT: usize = 200;

/// Буфер: строки, курсор в координатах «символ» и стек отмены.
///
/// Позиция считается в символах, а не в байтах: кириллица занимает два байта, и курсор,
/// гуляющий по байтам, встаёт посреди буквы.
#[derive(Debug, Clone)]
pub struct Buffer {
    lines: Vec<String>,
    /// Строка и столбец курсора; столбец — в символах, 0 — начало строки.
    row: usize,
    col: usize,
    /// Смещение прокрутки: экран показывает строки `scroll..scroll + height`.
    scroll: usize,
    /// Тот же смысл по столбцу — для длинных строк без переноса.
    left: usize,
    /// Высота страницы для PgUp/PgDn; экран выставляет её перед первым нажатием.
    page: usize,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// Чем занят человек прямо сейчас: буквы или стирание. Пока занятие одно и то же, шаг отмены
    /// не начинается заново — иначе Ctrl+Z после абзаца стирал бы по букве, и «отменить набор»
    /// превращалось бы в «отменить сорок раз».
    group: Option<Group>,
}

/// Вид правки для склейки шагов отмены.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Insert,
    Erase,
}

#[derive(Debug, Clone)]
struct Snapshot {
    lines: Vec<String>,
    row: usize,
    col: usize,
}

/// Что случилось после клавиши.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Продолжаем ввод.
    Continue,
    /// Текст принят (Ctrl+S).
    Accept,
    /// Ввод отменён (Esc).
    Cancel,
}

impl Default for Buffer {
    fn default() -> Self {
        Self {
            lines: vec![String::new()],
            row: 0,
            col: 0,
            scroll: 0,
            left: 0,
            page: 10,
            undo: Vec::new(),
            redo: Vec::new(),
            group: None,
        }
    }
}

impl Buffer {
    /// Буфер из готового текста: курсор в конец, истории отмены нет — править есть что, отменять
    /// нечего.
    pub fn from_text(text: &str) -> Self {
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        let lines = if lines.is_empty() {
            vec![String::new()]
        } else {
            lines
        };
        let row = lines.len() - 1;
        let col = lines[row].graphemes(true).count();
        Self {
            lines,
            row,
            col,
            ..Self::default()
        }
    }

    /// Текст целиком. Пустые строки в конце не обрезаются: они часть того, что человек набрал,
    /// и молча их выбрасывать — значит спорить с ним о вёрстке.
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn row(&self) -> usize {
        self.row
    }

    /// Позиция курсора в графемах: «и» с ударением — один шаг, а не два.
    pub fn col(&self) -> usize {
        self.col
    }

    /// Где курсор стоит на экране, в клетках от начала строки.
    ///
    /// Курсор движется по графемам, а рисуется в клетках: иероглиф занимает две, и каретка по
    /// графемам уезжала бы от него вбок на каждом знаке.
    pub fn col_cells(&self) -> usize {
        text::cells_of_graphemes(&self.lines[self.row], self.col)
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    pub fn left(&self) -> usize {
        self.left
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Пустой ли буфер: тогда сохранять нечего и кнопку незачем предлагать.
    pub fn is_blank(&self) -> bool {
        self.lines.iter().all(|line| line.trim().is_empty())
    }

    pub fn set_page(&mut self, page: usize) {
        self.page = page.max(1);
    }

    /// Курсор подтягивается к видимой области: без этого он уезжает за нижний край, и ввод
    /// продолжается «в пустоте».
    pub fn follow(&mut self, height: usize, width: usize) {
        let height = height.max(1);
        if self.row < self.scroll {
            self.scroll = self.row;
        } else if self.row >= self.scroll + height {
            self.scroll = self.row + 1 - height;
        }
        // Сдвиг — в КЛЕТКАХ: он и рисуется в клетках, а курсор живёт в графемах.
        let width = width.max(1);
        let caret = self.col_cells();
        if caret < self.left {
            self.left = caret;
        } else if caret >= self.left + width {
            self.left = caret + 1 - width;
        }
    }

    /// Поставить курсор по клику: строка и клетка от начала видимой области.
    ///
    /// Строка зажимается в текст — клик ниже последней строки ставит в конец последней. Столбец
    /// переводится из клеток в графемы: сдвиг и ширина на экране считаются клетками, а курсор
    /// живёт в графемах.
    pub fn place(&mut self, row: usize, cells: usize) {
        self.group = None;
        if row >= self.lines.len() {
            // Клик ниже текста — это «в конец»: держать его на той клетке, куда случайно попала
            // рука, значило бы поставить курсор в середину чужой строки.
            self.row = self.lines.len() - 1;
            self.col = self.line_len();
            return;
        }
        self.row = row;
        let line = &self.lines[self.row];
        let (count, _) = text::graphemes_within(line, cells);
        self.col = count;
    }

    /// Клавиша. Возвращает, что с вводом делать дальше.
    pub fn press(&mut self, key: Key) -> Outcome {
        match key {
            Key::Char(c) => self.edit(Group::Insert, |this| this.insert(&c.to_string())),
            Key::Enter => self.edit(Group::Insert, Self::newline),
            Key::Tab => self.edit(Group::Insert, |this| this.insert("  ")),
            Key::Backspace => self.edit(Group::Erase, Self::backspace),
            Key::Delete => self.edit(Group::Erase, Self::delete),
            // Движение прерывает набор: буква после стрелки — уже другой шаг отмены, иначе Ctrl+Z
            // после правки в середине стирал бы и то, что набрано до неё.
            Key::Left => self.move_cursor(Self::step_left),
            Key::Right => self.move_cursor(Self::step_right),
            Key::Up => self.move_cursor(Self::step_up),
            Key::Down => self.move_cursor(Self::step_down),
            Key::Home => self.move_cursor(Self::home),
            Key::End => self.move_cursor(|this| this.col = this.line_len()),
            Key::PageUp => self.move_cursor(|this| this.jump(-(this.page as isize))),
            Key::PageDown => self.move_cursor(|this| this.jump(this.page as isize)),
            Key::DocStart => self.move_cursor(|this| {
                this.row = 0;
                this.col = 0;
            }),
            Key::DocEnd => self.move_cursor(|this| {
                this.row = this.lines.len() - 1;
                this.col = this.line_len();
            }),
            Key::Ctrl('s') => return Outcome::Accept,
            Key::Ctrl('z') => self.undo(),
            Key::Ctrl('y') => self.redo(),
            Key::Redo => self.redo(),
            Key::Esc => return Outcome::Cancel,
            // Остальное (`Insert`, `BackTab`, чужие Ctrl) в буфере не значит ничего.
            _ => {}
        }
        Outcome::Continue
    }

    /// Длина строки в графемах: столько шагов делает курсор от начала до конца.
    fn line_len(&self) -> usize {
        self.lines[self.row].graphemes(true).count()
    }

    /// Правка с запоминанием: снимок кладётся в стек, только если текст правда изменился, иначе
    /// Ctrl+Z после простого нажатия стрелки «отменял» бы воздух. Внутри одной серии ввода шаг не
    /// начинается заново — см. [`Group`].
    fn edit<F: FnOnce(&mut Self)>(&mut self, kind: Group, change: F) {
        let before = self.snapshot();
        change(self);
        if before.lines == self.lines {
            return;
        }
        if self.group != Some(kind) {
            self.undo.push(before);
            if self.undo.len() > UNDO_LIMIT {
                self.undo.remove(0);
            }
            self.redo.clear();
        }
        self.group = Some(kind);
    }

    /// Перемещение курсора. Отдельно от [`Self::edit`]: текст не меняется, а серия ввода рвётся.
    fn move_cursor<F: FnOnce(&mut Self)>(&mut self, step: F) {
        self.group = None;
        step(self);
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            lines: self.lines.clone(),
            row: self.row,
            col: self.col,
        }
    }

    fn insert(&mut self, text: &str) {
        let byte = self.byte_at(self.col);
        self.lines[self.row].insert_str(byte, text);
        self.col += text.graphemes(true).count();
    }

    fn newline(&mut self) {
        let byte = self.byte_at(self.col);
        let tail = self.lines[self.row].split_off(byte);
        self.row += 1;
        self.col = 0;
        self.lines.insert(self.row, tail);
    }

    fn backspace(&mut self) {
        if self.col > 0 {
            let end = self.byte_at(self.col);
            let start = self.byte_at(self.col - 1);
            self.lines[self.row].replace_range(start..end, "");
            self.col -= 1;
        } else if self.row > 0 {
            // Склейка со строкой выше: хвост переезжает туда, курсор встаёт на стык.
            let tail = self.lines.remove(self.row);
            self.row -= 1;
            self.col = self.line_len();
            self.lines[self.row].push_str(&tail);
        }
    }

    fn delete(&mut self) {
        if self.col < self.line_len() {
            let start = self.byte_at(self.col);
            let end = self.byte_at(self.col + 1);
            self.lines[self.row].replace_range(start..end, "");
        } else if self.row + 1 < self.lines.len() {
            let tail = self.lines.remove(self.row + 1);
            self.lines[self.row].push_str(&tail);
        }
    }

    /// Байтовое смещение после `col` графем — граница, по которой можно резать строку.
    ///
    /// По графемам, а не по кодовым точкам: Backspace на «и» с ударением обязан снять обе точки
    /// сразу, иначе на экране остаётся висящее ударение.
    fn byte_at(&self, col: usize) -> usize {
        let line = &self.lines[self.row];
        line.grapheme_indices(true)
            .nth(col)
            .map(|(byte, _)| byte)
            .unwrap_or(line.len())
    }

    fn step_left(&mut self) {
        if self.col > 0 {
            self.col -= 1;
        } else if self.row > 0 {
            self.row -= 1;
            self.col = self.line_len();
        }
    }

    fn step_right(&mut self) {
        if self.col < self.line_len() {
            self.col += 1;
        } else if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = 0;
        }
    }

    fn step_up(&mut self) {
        if self.row > 0 {
            self.row -= 1;
            self.col = self.col.min(self.line_len());
        }
    }

    fn step_down(&mut self) {
        if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = self.col.min(self.line_len());
        }
    }

    fn home(&mut self) {
        let first = self.lines[self.row]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .count();
        // Первое нажатие — к тексту, второе — к самому краю: так ведут себя редакторы, к которым
        // человек привык, и это дешевле, чем объяснять разницу.
        self.col = if self.col == first { 0 } else { first };
    }

    fn jump(&mut self, delta: isize) {
        let last = self.lines.len() as isize - 1;
        self.row = (self.row as isize + delta).clamp(0, last) as usize;
        self.col = self.col.min(self.line_len());
    }

    fn undo(&mut self) {
        self.group = None;
        if let Some(snapshot) = self.undo.pop() {
            let current = self.snapshot();
            self.redo.push(current);
            self.restore(snapshot);
        }
    }

    fn redo(&mut self) {
        self.group = None;
        if let Some(snapshot) = self.redo.pop() {
            let current = self.snapshot();
            self.undo.push(current);
            self.restore(snapshot);
        }
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.lines = snapshot.lines;
        self.row = snapshot.row.min(self.lines.len() - 1);
        self.col = snapshot.col.min(self.line_len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Buffer {
        let mut buffer = Buffer::default();
        for c in text.chars() {
            buffer.press(Key::Char(c));
        }
        buffer
    }

    #[test]
    fn a_cursor_counts_characters_not_bytes() {
        let mut buffer = typed("задача");
        assert_eq!(buffer.col(), 6, "шесть букв, двенадцать байт");
        buffer.press(Key::Home);
        buffer.press(Key::Right);
        buffer.press(Key::Char('X'));
        assert_eq!(
            buffer.text(),
            "зXадача",
            "правка встала после первой буквы, а не разрезала её"
        );
    }

    #[test]
    fn enter_splits_the_line_and_backspace_joins_it_back() {
        let mut buffer = typed("срок завтра");
        buffer.press(Key::Home);
        for _ in 0..5 {
            buffer.press(Key::Right);
        }
        buffer.press(Key::Enter);
        assert_eq!(buffer.text(), "срок \nзавтра");
        assert_eq!(buffer.row(), 1);
        assert_eq!(buffer.col(), 0);
        buffer.press(Key::Backspace);
        assert_eq!(buffer.text(), "срок завтра");
        assert_eq!(buffer.row(), 0);
        assert_eq!(buffer.col(), 5, "курсор на стыке");
    }

    #[test]
    fn delete_takes_the_character_under_the_cursor_and_then_the_next_line() {
        let mut buffer = Buffer::from_text("аб\nвг");
        buffer.press(Key::PageUp);
        buffer.press(Key::Home);
        buffer.press(Key::Delete);
        assert_eq!(buffer.text(), "б\nвг");
        buffer.press(Key::End);
        buffer.press(Key::Delete);
        assert_eq!(buffer.text(), "бвг", "конец строки склеился со следующей");
    }

    #[test]
    fn one_undo_step_covers_a_whole_typing_run() {
        let mut buffer = typed("план");
        buffer.press(Key::Ctrl('z'));
        assert_eq!(buffer.text(), "", "серия ввода отменяется целиком");
        buffer.press(Key::Ctrl('y'));
        assert_eq!(buffer.text(), "план", "возврат отдаёт её же");
    }

    #[test]
    fn a_movement_key_splits_the_run_instead_of_becoming_a_step() {
        let mut buffer = typed("аб");
        buffer.press(Key::Left);
        buffer.press(Key::Char('в'));
        assert_eq!(buffer.text(), "авб");
        buffer.press(Key::Ctrl('z'));
        assert_eq!(
            buffer.text(),
            "аб",
            "отменена только правка после стрелки, а не весь набор"
        );
        buffer.press(Key::Ctrl('z'));
        assert_eq!(buffer.text(), "", "затем — набор до неё");
    }

    #[test]
    fn home_stops_at_the_indent_first_and_at_the_edge_second() {
        let mut buffer = Buffer::from_text("    вложенный пункт");
        buffer.press(Key::Home);
        assert_eq!(buffer.col(), 4, "первое нажатие — к тексту");
        buffer.press(Key::Home);
        assert_eq!(buffer.col(), 0, "второе — к краю");
    }

    #[test]
    fn the_cursor_pulls_the_view_when_it_leaves_the_window() {
        let mut buffer = Buffer::from_text(&"строка\n".repeat(30));
        buffer.set_page(5);
        for _ in 0..20 {
            buffer.press(Key::Up);
        }
        buffer.follow(10, 20);
        assert!(
            buffer.scroll() <= buffer.row() && buffer.row() < buffer.scroll() + 10,
            "курсор {} вне окна {}..{}",
            buffer.row(),
            buffer.scroll(),
            buffer.scroll() + 10
        );
    }

    #[test]
    fn ctrl_home_and_ctrl_end_move_through_the_whole_text() {
        let mut buffer = Buffer::from_text("первая\nвторая\nтретья");
        buffer.press(Key::DocStart);
        assert_eq!((buffer.row(), buffer.col()), (0, 0));
        buffer.press(Key::DocEnd);
        assert_eq!(
            (buffer.row(), buffer.col()),
            (2, 6),
            "конец последней строки"
        );
    }

    #[test]
    fn ctrl_shift_z_returns_what_was_undone() {
        let mut buffer = typed("план");
        buffer.press(Key::Ctrl('z'));
        assert_eq!(buffer.text(), "");
        buffer.press(Key::Redo);
        assert_eq!(buffer.text(), "план");
    }

    /// Backspace снимает составной знак целиком: «и» с ударением — одна графема, и оставлять на
    /// экране висящее ударение нельзя.
    #[test]
    fn backspace_removes_a_whole_grapheme() {
        let mut buffer = Buffer::from_text("и\u{0301}кс");
        buffer.press(Key::DocStart);
        buffer.press(Key::Right);
        assert_eq!(
            buffer.col(),
            1,
            "курсор прошёл одну графему, а не одну кодовую точку"
        );
        buffer.press(Key::Backspace);
        assert_eq!(buffer.text(), "кс", "ударение осталось на экране висеть");
    }

    /// Курсор идёт по графемам, а каретка на экране — в клетках: иероглиф занимает две.
    #[test]
    fn the_caret_is_measured_in_cells_not_characters() {
        let mut buffer = Buffer::from_text("日本語");
        buffer.press(Key::DocStart);
        assert_eq!(buffer.col(), 0);
        assert_eq!(buffer.col_cells(), 0);
        buffer.press(Key::Right);
        assert_eq!(buffer.col(), 1, "одна графема");
        assert_eq!(buffer.col_cells(), 2, "но две клетки на экране");
        buffer.press(Key::End);
        assert_eq!(buffer.col(), 3);
        assert_eq!(buffer.col_cells(), 6);
    }

    #[test]
    fn blank_text_is_named_blank() {
        assert!(Buffer::from_text("   \n\t\n").is_blank());
        assert!(!Buffer::from_text("  пункт").is_blank());
    }
}
