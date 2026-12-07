//! Разметка в комментариях: абзацы, заголовки, жирный, таблицы.
//!
//! Зачем своя разметка, а не готовая библиотека. Нужны четыре конструкции, и все четыре — про
//! терминал, а не про документ: строка сама не переносится, ширина известна только в кадре, а
//! таблица обязана влезть в узкую панель карточки. Библиотеки markdown строят дерево под
//! браузерную ширину и тянут за собой полспецификации (ссылки, картинки, вложенные списки);
//! ради четырёх конструкций это лишний вес и лишняя зависимость.
//!
//! Что поддерживается и почему именно это:
//!
//! * `## заголовок` — **начало абзаца**. Заголовок отбивается пустой строкой и теряет решётки:
//!   в узкой панели `##` — два столбца, отнятых у текста, а смысл несёт отбивка, а не значки.
//! * `**жирный**` — **подсветка**: цвет и начертание, звёздочек на экране нет.
//! * `| таблица |` — сетка с общей шириной по панели; ячейки переносятся внутри столбца, чтобы
//!   длинная фраза не рвала таблицу.
//! * выравнивание по ширине: промежутки между словами тянутся до правого края, кроме последней
//!   строки абзаца. Последняя строка остаётся рваной намеренно — растянутая, она читается как
//!   отдельный абзац.

use super::text;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

/// Меньше этого столбец таблицы не сжимается: три знака — это уже не текст, а многоточие.
const MIN_COLUMN: usize = 3;

/// Больше этого пробела между словами — не выравнивание, а река: строка рассыпается на острова.
const MAX_GAP: usize = 4;

/// Разделитель столбцов таблицы. Пробелы вокруг черты обязательны: без них соседние ячейки
/// слипаются в одно слово, и глаз не находит границу.
const SEPARATOR: &str = " │ ";

/// Кусок текста с одним начертанием внутри слова.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub text: String,
    pub style: Style,
}

/// Слово: одно или несколько начертаний без пробелов внутри.
///
/// Слово, а не строка, потому что перенос и выравнивание работают по словам: `**два слова**`
/// остаётся двумя словами с общим начертанием, и промежуток между ними тянется вместе с
/// остальными.
pub type Word = Vec<Run>;

/// Ячейка таблицы: слова, которые переносятся внутри столбца.
pub type Cell = Vec<Word>;

/// Блок разметки: то, что рисуется целиком.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Paragraph(Vec<Word>),
    Heading(Vec<Word>),
    Table(Table),
}

/// Таблица: шапка и строки.
///
/// Ширина столбцов — по содержимому, а не по панели: таблица шире окна рассматривается
/// горизонтальной прокруткой. Ужать её значит спрятать текст в переносы, а таблицу читают
/// построчно — сравнивая колонки, а не абзацы.
#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub header: Vec<Cell>,
    pub rows: Vec<Vec<Cell>>,
}

/// Разобрать текст комментария на блоки.
pub fn parse(source: &str, base: Style, highlight: Style) -> Vec<Block> {
    let raw: Vec<&str> = source.lines().collect();
    let mut blocks = Vec::new();
    let mut index = 0usize;
    while index < raw.len() {
        let line = raw[index];
        if line.trim().is_empty() {
            index += 1;
            continue;
        }
        if let Some(title) = heading(line) {
            blocks.push(Block::Heading(inline(title, base, highlight)));
            index += 1;
            continue;
        }
        if let Some((table, next)) = table_at(&raw, index, base, highlight) {
            blocks.push(Block::Table(table));
            index = next;
            continue;
        }
        // Абзац: строки до пустой, до заголовка и до таблицы. Строки склеиваются пробелом:
        // перенос в исходнике — это перенос набора, а не разрыв фразы.
        let start = index;
        index += 1;
        while index < raw.len() {
            let next = raw[index];
            if next.trim().is_empty()
                || heading(next).is_some()
                || table_at(&raw, index, base, highlight).is_some()
            {
                break;
            }
            index += 1;
        }
        let text = raw[start..index].join(" ");
        blocks.push(Block::Paragraph(inline(&text, base, highlight)));
    }
    blocks
}

/// Что кадр узнал о таблице: где её строки и насколько она шире окна.
#[derive(Debug, Clone, PartialEq)]
pub struct TableSpan {
    /// Строки таблицы в общем списке: от первой до последней включительно.
    pub rows: std::ops::Range<usize>,
    /// Строка горизонтальной полосы — сразу под таблицей. `None`, если прокручивать нечего.
    pub band: Option<usize>,
    /// Полная ширина таблицы в знаках.
    pub width: usize,
}

/// Готовый кадр карточки: строки и сведения о таблицах.
#[derive(Debug, Clone, Default)]
pub struct Rendered {
    pub lines: Vec<Line<'static>>,
    pub tables: Vec<TableSpan>,
}

/// Сдвиг таблицы вбок: сколько знаков слева ушло за край.
///
/// Сдвигается ТОЛЬКО таблица: заголовок, абзацы и соседние комментарии стоят на месте. Сдвиг
/// всего окна уносил бы с собой и их, и в карточке было бы непонятно, что именно читаешь.
fn shift_line(line: Line<'static>, shift: usize) -> Line<'static> {
    if shift == 0 {
        return line;
    }
    let mut left = shift;
    let mut spans: Vec<Span<'static>> = Vec::new();
    for span in line.spans {
        let len = text::cells(&span.content);
        if left >= len {
            left -= len;
            continue;
        }
        let (rest, taken) = text::cut_left(&span.content, left);
        left -= taken;
        spans.push(Span::styled(rest, span.style));
    }
    Line::from(spans)
}

/// Разложить блоки по строкам экрана.
///
/// `first_budget` — сколько столбцов отдано первой строке. Им пользуется комментарий: в начало
/// первой строки встаёт «  автор: », и без уменьшенного бюджета первая строка вылезла бы за рамку.
///
/// `shift` — сдвиг таблицы вбок по её номеру в карточке. `width` — ширина панели: по ней решается,
/// нужна ли полоса прокрутки и сколько знаков она занимает.
/// Как рисовать: ширина, стили и то, что решает кадр, а не текст.
///
/// Собрано в структуру, а не в восемь аргументов: половина из них — то, что знает только кадр
/// (ширина панели, фон зебры, сдвиг таблиц), и передавать их по одному значило бы держать
/// длинный список в каждом вызове и путать порядок.
pub struct Look<'a> {
    pub width: usize,
    pub base: Style,
    pub highlight: Style,
    /// Сколько столбцов отдано первой строке: в начало встаёт «  автор: ».
    pub first_budget: Option<usize>,
    /// Фон чётных и нечётных строк таблицы.
    pub zebra: &'a dyn Fn(usize) -> ratatui::style::Color,
    /// Сдвиг таблицы вбок по её номеру в карточке.
    pub shift: &'a dyn Fn(usize) -> usize,
    /// Номер первой таблицы в карточке: таблиц бывает несколько, и нумеруются они сквозняком.
    pub first_table: usize,
}

pub fn render(blocks: &[Block], look: &Look<'_>) -> Rendered {
    let Look {
        width,
        base,
        highlight,
        first_budget,
        zebra,
        shift,
        first_table,
    } = *look;
    let width = width.max(1);
    let mut out = Rendered::default();
    let mut budget = first_budget.map(|value| value.max(1));
    let mut table_index = first_table;
    for (index, block) in blocks.iter().enumerate() {
        // Блоки разделяются пустой строкой: абзац, заголовок и таблица — разные вещи, и слипшиеся
        // они читаются как одна. Пустая строка дешевле, чем строка-разделитель с чертой.
        if index > 0 {
            out.lines.push(Line::from(""));
        }
        match block {
            Block::Paragraph(words) => {
                out.lines.extend(layout(words, width, budget, true, base));
                budget = None;
            }
            Block::Heading(words) => {
                let style = base.patch(highlight).add_modifier(Modifier::BOLD);
                out.lines.extend(layout(words, width, budget, false, style));
                budget = None;
            }
            Block::Table(table) => {
                let mut drawn = table_lines(table, width, base, highlight, zebra);
                let full = drawn
                    .iter()
                    .map(|line| line_length(line))
                    .max()
                    .unwrap_or(0);
                // Уже окна — по центру: таблица, прижатая к левому краю, читается как обычный
                // абзац, а её столбцы теряются среди текста. Широкая таблица центрируется
                // отрицательным отступом нельзя — она едет полосой.
                if full < width {
                    let ahead = (width - full) / 2;
                    if ahead > 0 {
                        let pad = Span::styled(" ".repeat(ahead), base);
                        for line in &mut drawn {
                            let mut spans = vec![pad.clone()];
                            spans.append(&mut line.spans);
                            *line = Line::from(spans);
                        }
                    }
                }
                let offset = shift(table_index);
                let start = out.lines.len();
                let shift = offset.min(full.saturating_sub(width));
                for line in drawn {
                    out.lines.push(if shift == 0 {
                        line
                    } else {
                        shift_line(line, shift)
                    });
                }
                let rows = start..out.lines.len();
                let band = if full > width {
                    out.lines.push(band_line(width, full, offset));
                    Some(out.lines.len() - 1)
                } else {
                    None
                };
                out.tables.push(TableSpan {
                    rows,
                    band,
                    width: full,
                });
                table_index += 1;
                budget = None;
            }
        }
    }
    out
}

/// Полоса прокрутки под таблицей: трек и ползунок, ползунок в тех же пропорциях, что и сдвиг.
fn band_line(width: usize, full: usize, offset: usize) -> Line<'static> {
    let track = width.max(2);
    // Ползунок не короче двух знаков: один знак не видно, и полоса выглядела бы пустой.
    let thumb = ((track * track) / full.max(1)).clamp(2, track);
    let room = track - thumb;
    let at = if full > track {
        (offset * room + (full - width).max(1) / 2) / (full - width).max(1)
    } else {
        0
    }
    .min(room);
    let mut text = String::new();
    text.extend(std::iter::repeat_n('─', at));
    text.extend(std::iter::repeat_n('━', thumb));
    text.extend(std::iter::repeat_n('─', room - at));
    Line::from(Span::styled(
        text,
        Style::default().add_modifier(Modifier::DIM),
    ))
}

/// Длина готовой строки кадра в клетках.
///
/// Публичная, потому что нужна и вне раскладки: нижняя граница панели и разделитель комментариев
/// меряют ту же ширину и обязаны мерить её так же, иначе линия обрывается на иероглифе.
pub fn line_cells(line: &Line<'_>) -> usize {
    line_length(line)
}

/// Длина строки в клетках терминала.
///
/// Клетки, а не знаки: иероглиф занимает две, и строка из десяти иероглифов на экране вдвое шире,
/// чем «десять знаков». Раскладка, которая считает знаки, рисует её за рамкой.
fn line_length(line: &Line<'_>) -> usize {
    text::cells(
        &line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>(),
    )
}

/// Заголовок: `#` от одного до шести и пробел после них.
fn heading(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let marks = trimmed.chars().take_while(|ch| *ch == '#').count();
    if !(1..=6).contains(&marks) {
        return None;
    }
    let rest = trimmed[marks..].strip_prefix(' ')?;
    Some(rest.trim())
}

/// Таблица с этой строки, если она там есть.
///
/// Признак — разделительная строка (`|---|:--:|`) во второй строке: без неё `| a | b |` в тексте
/// комментария встречается как обычная запись, и превращать её в сетку значило бы переписывать
/// за человеком то, чего он не писал.
fn table_at(raw: &[&str], index: usize, base: Style, highlight: Style) -> Option<(Table, usize)> {
    let header = raw.get(index)?;
    if !header.trim_start().starts_with('|') || cells(header).len() < 2 {
        return None;
    }
    if !is_delimiter(raw.get(index + 1)?) {
        return None;
    }
    let columns = cells(header).len();
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut next = index + 2;
    while let Some(line) = raw.get(next) {
        if !line.trim_start().starts_with('|') {
            break;
        }
        let mut row: Vec<Cell> = cells(line)
            .iter()
            .map(|cell| inline(cell.trim(), base, highlight))
            .collect();
        // Строка короче шапки — добиваем пустыми ячейками: сетка не должна рваться из-за
        // пропущенной черты в конце.
        while row.len() < columns {
            row.push(Vec::new());
        }
        row.truncate(columns);
        rows.push(row);
        next += 1;
    }
    let header = cells(header)
        .iter()
        .map(|cell| inline(cell.trim(), base, highlight))
        .collect();
    Some((Table { header, rows }, next))
}

/// Разделительная строка таблицы: у каждой ячейки только дефисы и, может быть, двоеточия.
fn is_delimiter(line: &str) -> bool {
    if !line.trim_start().starts_with('|') {
        return false;
    }
    let cells = cells(line);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let cell = cell.trim();
            let core = cell.trim_start_matches(':').trim_end_matches(':');
            !core.is_empty() && core.chars().all(|ch| ch == '-')
        })
}

/// Ячейки строки таблицы: без крайних черт.
fn cells(line: &str) -> Vec<&str> {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('|').unwrap_or(trimmed);
    trimmed.split('|').collect()
}

/// Разметка внутри строки: `**жирный**` и обычный текст.
///
/// Нечётное число `**` считается обычным текстом: незакрытая пара — это опечатка в тексте, а не
/// команда, и подсвечивать ею половину абзаца значит переписывать за человеком.
pub fn inline(text: &str, base: Style, highlight: Style) -> Vec<Word> {
    let strong = base.patch(highlight).add_modifier(Modifier::BOLD);
    let balanced = text.matches("**").count().is_multiple_of(2);
    let mut words: Vec<Word> = Vec::new();
    let mut word: Word = Vec::new();
    let mut run = String::new();
    let mut is_strong = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if balanced && ch == '*' && chars.peek() == Some(&'*') {
            chars.next();
            if !run.is_empty() {
                word.push(Run {
                    text: std::mem::take(&mut run),
                    style: if is_strong { strong } else { base },
                });
            }
            is_strong = !is_strong;
            continue;
        }
        if ch.is_whitespace() {
            if !run.is_empty() {
                word.push(Run {
                    text: std::mem::take(&mut run),
                    style: if is_strong { strong } else { base },
                });
            }
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            continue;
        }
        run.push(ch);
    }
    if !run.is_empty() {
        word.push(Run {
            text: run,
            style: if is_strong { strong } else { base },
        });
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Ширина слова в клетках терминала.
pub fn word_width(word: &[Run]) -> usize {
    word.iter().map(|run| text::cells(&run.text)).sum()
}

/// Слово шире полосы режется: длинный адрес без пробелов иначе уехал бы за рамку.
///
/// Режется по знакам, а не по словам: резать больше нечего, а оставить как есть — потерять хвост
/// за границей панели молча.
fn fit_words(words: &[Word], width: usize) -> Vec<Word> {
    let width = width.max(1);
    let mut out = Vec::new();
    for word in words {
        if word_width(word) <= width {
            out.push(word.clone());
            continue;
        }
        let mut rest = word.clone();
        while word_width(&rest) > width {
            let (head, tail) = cut_word(&rest, width);
            out.push(head);
            rest = tail;
        }
        if !rest.is_empty() {
            out.push(rest);
        }
    }
    out
}

/// Отрезать от слова первые `width` знаков.
fn cut_word(word: &[Run], width: usize) -> (Word, Word) {
    let mut head: Word = Vec::new();
    let mut tail: Word = Vec::new();
    let mut left = width;
    for run in word {
        let len = text::cells(&run.text);
        if left == 0 {
            tail.push(run.clone());
            continue;
        }
        if len <= left {
            head.push(run.clone());
            left -= len;
            continue;
        }
        // Режется по КЛЕТКАМ и по границам графем: половинка иероглифа на экране — мусорный знак,
        // а не «половина ширины».
        let mut first = text::take_left(&run.text, left);
        if first.is_empty() {
            // Слово не влезает целиком, а первая графема шире всего остатка: берём её одну, иначе
            // `fit_words` крутился бы вечно, отрезая пустоту. Строка окажется на клетку шире — это
            // видно и поправимо, в отличие от зависания.
            first = run
                .text
                .graphemes(true)
                .next()
                .unwrap_or_default()
                .to_string();
        }
        let rest = &run.text[first.len()..];
        head.push(Run {
            text: first.to_string(),
            style: run.style,
        });
        tail.push(Run {
            text: rest.to_string(),
            style: run.style,
        });
        left = 0;
    }
    (head, tail)
}

/// Уложить слова в строки и, если просят, растянуть промежутки до правого края.
fn layout(
    words: &[Word],
    width: usize,
    first_budget: Option<usize>,
    justify: bool,
    base: Style,
) -> Vec<Line<'static>> {
    let width = width.max(1);
    let start = first_budget.unwrap_or(width).max(1);
    let words = fit_words(words, start);
    let mut rows: Vec<(usize, Vec<Word>)> = Vec::new();
    let mut current: Vec<Word> = Vec::new();
    let mut used = 0usize;
    let mut budget = start;
    for word in &words {
        let own = word_width(word);
        loop {
            let need = if current.is_empty() { own } else { 1 + own };
            if used + need <= budget {
                used += need;
                current.push(word.clone());
                break;
            }
            if current.is_empty() {
                // Сюда попадает только слово ровно по ширине: `fit_words` уже порезал остальные.
                used = own;
                current.push(word.clone());
                break;
            }
            rows.push((budget, std::mem::take(&mut current)));
            used = 0;
            budget = width;
        }
    }
    if !current.is_empty() {
        rows.push((budget, current));
    }

    let last = rows.len().saturating_sub(1);
    rows.into_iter()
        .enumerate()
        .map(|(index, (budget, words))| {
            let gaps = words.len().saturating_sub(1);
            let used: usize = words.iter().map(|word| word_width(word)).sum::<usize>() + gaps;
            let extra = budget.saturating_sub(used);
            // Последняя строка абзаца остаётся рваной: растянутая, она читается как отдельный
            // абзац. Одиночное слово тоже не тянем — промежутка нет вовсе.
            let pad = if justify && index != last && gaps > 0 && extra / gaps <= MAX_GAP {
                extra / gaps
            } else {
                0
            };
            let mut remainder = if pad > 0 { extra - pad * gaps } else { 0 };
            let mut spans: Vec<Span<'static>> = Vec::new();
            for (position, word) in words.iter().enumerate() {
                if position > 0 {
                    let mut count = 1 + pad;
                    if remainder > 0 {
                        count += 1;
                        remainder -= 1;
                    }
                    let style = words[position - 1]
                        .last()
                        .map(|run| run.style)
                        .unwrap_or(base);
                    spans.push(Span::styled(" ".repeat(count), style));
                }
                for run in word {
                    spans.push(Span::styled(run.text.clone(), run.style));
                }
            }
            Line::from(spans)
        })
        .collect()
}

/// Таблица сеткой: шапка, черта под ней, строки.
///
/// Столбцы сжимаются, чтобы сетка влезла в панель, но не ниже своего пола — самого длинного слова
/// в столбце. Если и в полу не влезает, таблица остаётся шире окна, и её хвост достаётся
/// горизонтальной прокрутке карточки.
/// Ячейка, которой не хватило столбца, переносится внутри него: строка таблицы становится выше,
/// но остаётся одной строкой таблицы, и колонки по-прежнему можно сравнивать.
fn table_lines(
    table: &Table,
    width: usize,
    base: Style,
    highlight: Style,
    zebra: &dyn Fn(usize) -> ratatui::style::Color,
) -> Vec<Line<'static>> {
    let columns = table.header.len().max(1);
    let desired: Vec<usize> = (0..columns)
        .map(|column| {
            let mut want = table.header.get(column).map_or(0, cell_width);
            for row in &table.rows {
                want = want.max(row.get(column).map_or(0, cell_width));
            }
            want
        })
        .collect();
    // Пол столбца — самое длинное СЛОВО в нём: уже него столбец рвёт слова пополам, и «объяснение»
    // превращается в «объяснен» и «ие». Сжать можно, пережать нельзя — а пережать здесь значит
    // разрезать слово.
    let floor: Vec<usize> = (0..columns)
        .map(|column| {
            let mut longest = table.header.get(column).map_or(0, longest_word);
            for row in &table.rows {
                longest = longest.max(row.get(column).map_or(0, longest_word));
            }
            longest.max(MIN_COLUMN)
        })
        .collect();
    let separators = SEPARATOR.chars().count() * columns.saturating_sub(1);
    let available = width.saturating_sub(separators);
    let mut widths = desired.clone();
    // Отнимаем знак у самого широкого: узкая панель должна отнимать место у того, кому его
    // больше всех, а не у последнего столбца.
    while widths.iter().sum::<usize>() > available {
        let Some((index, _)) = widths.iter().enumerate().max_by_key(|(_, w)| **w) else {
            break;
        };
        if widths[index] <= floor[index] {
            break;
        }
        widths[index] -= 1;
    }
    for (index, width) in widths.iter_mut().enumerate() {
        *width = (*width).max(floor[index]);
    }

    // Линии между строками — подчёркивание, а не строка символов: атрибут ячейки места не
    // занимает, а черта стоила бы строку экрана на каждую границу. В карточке каждая строка на
    // счету — и это то же решение, что у границы между комментариями.
    let mut out = Vec::with_capacity(table.rows.len() + 1);
    out.extend(table_row(
        &table.header,
        &widths,
        base,
        highlight,
        true,
        None,
    ));
    // Тело — в зебру: строки одной ширины и без границ сливались бы в сплошной блок, и глаз
    // терял строку при чтении длинной таблицы. Фон считается от фона темы, как у доски.
    for (index, row) in table.rows.iter().enumerate() {
        out.extend(table_row(
            row,
            &widths,
            base,
            highlight,
            false,
            Some(zebra(index)),
        ));
    }
    out
}

/// Строка таблицы: ячейки переносятся внутри столбца, высота строки — по самой высокой ячейке.
///
/// Добивка пробелами обязательна и у последнего столбца: без неё строки кончаются раньше черты
/// под шапкой, и низ таблицы выглядит обкусанным.
fn table_row(
    cells: &[Cell],
    widths: &[usize],
    base: Style,
    highlight: Style,
    header: bool,
    background: Option<ratatui::style::Color>,
) -> Vec<Line<'static>> {
    let wrapped: Vec<Vec<Vec<Run>>> = widths
        .iter()
        .enumerate()
        .map(|(index, width)| {
            cells
                .get(index)
                .map_or_else(Vec::new, |cell| wrap_cell(cell, *width))
        })
        .collect();
    let height = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
    // Фон зебры ложится на все ячейки строки, включая разделители и добивку: полоса в половину
    // строки читалась бы как ошибка раскраски.
    let paint = |style: Style| match background {
        Some(color) => style.bg(color),
        None => style,
    };
    let style = paint(if header {
        base.patch(highlight).add_modifier(Modifier::BOLD)
    } else {
        base
    });
    // Подчёркивание — граница СТРОКИ таблицы, а не каждой её линии. Ячейка, перенесённая на две
    // линии, рисовалась подчёркнутой на обеих, и черта под первым словом читалась как граница
    // строк, хотя строка одна: так в карточке ZSTD-2.11 появлялась черта посреди шапки.
    let up = |style: Style, last: bool| {
        if last {
            style.add_modifier(Modifier::UNDERLINED)
        } else {
            style
        }
    };
    let mut out = Vec::with_capacity(height);
    for line in 0..height {
        let last = line + 1 == height;
        let mut spans: Vec<Span<'static>> = Vec::new();
        for (column, runs) in wrapped.iter().enumerate() {
            if column > 0 {
                // Разделитель тоже подчёркнут: разрыв в линии читался бы как конец таблицы.
                spans.push(Span::styled(SEPARATOR, paint(up(base, last))));
            }
            let cell = runs.get(line);
            let used = cell.map_or(0, |runs| {
                runs.iter().map(|run| text::cells(&run.text)).sum()
            });
            if let Some(runs) = cell {
                for run in runs {
                    spans.push(Span::styled(
                        run.text.clone(),
                        paint(if header {
                            up(style, last)
                        } else {
                            up(run.style, last)
                        }),
                    ));
                }
            }
            let pad = widths[column].saturating_sub(used);
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), paint(up(base, last))));
            }
        }
        out.push(Line::from(spans));
    }
    out
}

/// Разложить ячейку по столбцу: слова переносятся, слишком длинное слово режется.
fn wrap_cell(cell: &[Word], width: usize) -> Vec<Vec<Run>> {
    let width = width.max(1);
    let mut lines: Vec<Vec<Run>> = Vec::new();
    let mut current: Vec<Run> = Vec::new();
    let mut used = 0usize;
    for word in cell {
        for piece in fit_words(std::slice::from_ref(word), width) {
            let own = word_width(&piece);
            if used + 1 + own > width && !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                used = 0;
            }
            if !current.is_empty() {
                current.push(Run {
                    text: " ".to_string(),
                    style: piece.first().map(|run| run.style).unwrap_or_default(),
                });
                used += 1;
            }
            current.extend(piece);
            used += own;
        }
    }
    lines.push(current);
    lines
}

/// Самое длинное слово ячейки: пол, ниже которого столбец не сжимается.
fn longest_word(cell: &Cell) -> usize {
    cell.iter().map(|word| word_width(word)).max().unwrap_or(0)
}

/// Ширина ячейки: по самой длинной строке, если ячейку уже переносили.
fn cell_width(cell: &Cell) -> usize {
    if cell.is_empty() {
        return 0;
    }
    let mut total = cell.iter().map(|word| word_width(word)).sum::<usize>();
    total += cell.len().saturating_sub(1);
    total
}

/// Разложить простой текст по ширине, без разметки.
///
/// Нужен карточке: описание, заметки и цепочка контекста приходят обычным текстом. Панель
/// рисуется без `Wrap` — иначе виджет переносил бы строки таблицы, и горизонтальная прокрутка
/// показывала бы то же самое, что и без неё, — значит строки должны быть готовы заранее.
pub fn wrap_plain(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let words: Vec<Word> = text
        .split_whitespace()
        .map(|word| {
            vec![Run {
                text: word.to_string(),
                style,
            }]
        })
        .collect();
    layout(&words, width, None, false, style)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Заглушка зебры: фон в этих проверках не важен.
    fn no_zebra(_: usize) -> ratatui::style::Color {
        ratatui::style::Color::Reset
    }

    /// Заглушка сдвига: таблицы в этих проверках стоят на месте.
    fn no_shift(_: usize) -> usize {
        0
    }

    /// Как рисовать в проверках: обычные стили, заданная ширина, прочее — заглушки.
    fn look<'a>(
        width: usize,
        first_budget: Option<usize>,
        zebra: &'a dyn Fn(usize) -> ratatui::style::Color,
        shift: &'a dyn Fn(usize) -> usize,
        first_table: usize,
    ) -> Look<'a> {
        Look {
            width,
            base: Style::default(),
            highlight: Style::default(),
            first_budget,
            zebra,
            shift,
            first_table,
        }
    }

    fn text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// Иероглиф занимает ДВЕ клетки: строка из них не должна вылезти за панель.
    ///
    /// Проверка в клетках, а не в знаках: старая раскладка считала знаки, и «日本語の» при ширине 4
    /// давала строку в 8 клеток — вдвое шире панели. Ради этого случая ширина и переехала в клетки.
    #[test]
    fn wide_characters_do_not_overflow_the_pane() {
        let blocks = parse(
            "日本語のテキストを並べる",
            Style::default(),
            Style::default(),
        );
        let width = 10;
        let lines = render(&blocks, &look(width, None, &no_zebra, &no_shift, 0)).lines;
        assert!(lines.len() > 1, "строка не перенеслась вовсе");
        for line in &lines {
            let shown = text(line);
            assert!(
                text::cells(&shown) <= width,
                "строка из иероглифов шире панели: {:?} занимает {} клеток при ширине {width}",
                shown,
                text::cells(&shown)
            );
        }
    }

    /// Отрицательный прогон к главной ошибке: «日本語» — это шесть клеток, а не три.
    #[test]
    fn a_word_of_ideographs_is_measured_in_cells() {
        let word = vec![Run {
            text: "日本語".to_string(),
            style: Style::default(),
        }];
        assert_eq!(word_width(&word), 6);
        assert_ne!(word_width(&word), "日本語".chars().count());
    }

    /// Длинное слово из иероглифов режется по графемам, а не посередине знака.
    #[test]
    fn an_unbreakable_word_of_ideographs_is_cut_between_graphemes() {
        let word = vec![Run {
            text: "日本語のテキスト".to_string(),
            style: Style::default(),
        }];
        let fitted = fit_words(&[word], 4);
        let joined: String = fitted
            .iter()
            .flat_map(|word| word.iter().map(|run| run.text.clone()))
            .collect();
        assert_eq!(joined, "日本語のテキスト", "знаки потерялись при резке");
        for part in &fitted {
            assert!(
                word_width(part) <= 4,
                "кусок шире полосы: {:?}",
                part.iter().map(|run| run.text.as_str()).collect::<String>()
            );
        }
    }

    /// Заголовок теряет решётки и получает пустую строку перед собой.
    #[test]
    fn a_heading_opens_a_paragraph_without_its_marks() {
        let blocks = parse(
            "первый\n## итог\nвторой",
            Style::default(),
            Style::default(),
        );
        assert_eq!(blocks.len(), 3, "заголовок не отделился от абзацев");
        let lines = render(&blocks, &look(30, None, &no_zebra, &no_shift, 0)).lines;
        let rendered: Vec<String> = lines.iter().map(text).collect();
        assert_eq!(rendered[0], "первый");
        assert_eq!(rendered[1], "", "заголовок не отбит пустой строкой");
        assert_eq!(rendered[2], "итог", "решётки остались в тексте");
        assert_eq!(rendered[3], "", "заголовок не отбит от следующего абзаца");
        assert_eq!(rendered[4], "второй");
    }

    /// Жирный — это начертание, а не звёздочки.
    #[test]
    fn bold_loses_its_stars_and_keeps_a_modifier() {
        let blocks = parse("тут **важно** слово", Style::default(), Style::default());
        let lines = render(&blocks, &look(40, None, &no_zebra, &no_shift, 0)).lines;
        let rendered = text(&lines[0]);
        assert_eq!(rendered, "тут важно слово");
        // Пробел после слова наследует его начертание — это нормально: он часть промежутка.
        // Проверяется текст, а не число отрезков.
        let bold: String = lines[0]
            .spans
            .iter()
            .filter(|span| span.style.add_modifier.contains(Modifier::BOLD))
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(bold.trim(), "важно", "подсвечено не то: {bold:?}");
    }

    /// Незакрытая пара звёздочек остаётся текстом: это опечатка, а не команда.
    #[test]
    fn an_unbalanced_bold_mark_stays_literal() {
        let words = inline("тут **важно", Style::default(), Style::default());
        let rendered: String = words
            .iter()
            .flat_map(|word| word.iter())
            .map(|run| run.text.clone())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(rendered, "тут **важно");
    }

    /// Таблица рисуется сеткой: шапка и строки через разделитель, без палок в тексте.
    #[test]
    fn a_table_is_drawn_as_a_grid() {
        let source = "| статус | смысл |\n|---|---|\n| done | готово |\n| todo | в работе |";
        let blocks = parse(source, Style::default(), Style::default());
        assert!(
            matches!(blocks.first(), Some(Block::Table(_))),
            "таблица не распознана"
        );
        let lines = render(&blocks, &look(40, None, &no_zebra, &no_shift, 0)).lines;
        // Таблица уже окна — она по центру: отступ слева законный, сравнивается содержимое.
        let rendered: Vec<String> = lines
            .iter()
            .map(|line| text(line).trim().to_string())
            .collect();
        assert_eq!(rendered[0], "статус │ смысл");
        assert_eq!(rendered[1], "done   │ готово");
        assert_eq!(rendered[2], "todo   │ в работе");
        assert_eq!(
            rendered.len(),
            3,
            "лишняя строка между шапкой и телом: {rendered:?}"
        );
        assert!(
            lines.iter().all(|line| !text(line).contains('|')),
            "палки остались в сетке: {rendered:?}"
        );
    }

    /// Линии между строками — подчёркивание, а не строка символов.
    ///
    /// Черта занимала строку экрана на каждую границу; подчёркивание — атрибут ячейки и места не
    /// занимает. Проверяется буфером: утверждение о начертании нельзя сделать по тексту строки.
    #[test]
    fn table_rows_are_underlined_instead_of_separated_by_a_rule() {
        let source = "| статус | смысл |\n|---|---|\n| done | готово |";
        let blocks = parse(source, Style::default(), Style::default());
        let lines = render(&blocks, &look(30, None, &no_zebra, &no_shift, 0)).lines;
        assert_eq!(lines.len(), 2, "между шапкой и телом осталась строка-черта");
        for line in &lines {
            assert!(
                !text(line).contains('─'),
                "в таблице осталась символьная черта: {:?}",
                text(line)
            );
            // Подчёркивание обязано идти по ВСЕЙ строке, включая разделитель и добивку: разрыв
            // в линии читался бы как конец таблицы.
            // Отступ центрирования подчёркиванию не подлежит: линия — граница таблицы, а не
            // панели. Сравниваются только знаки самой таблицы.
            let visible: usize = line
                .spans
                .iter()
                .filter(|span| !span.content.trim().is_empty())
                .map(|span| span.content.chars().count())
                .sum();
            let underlined: usize = line
                .spans
                .iter()
                .filter(|span| !span.content.trim().is_empty())
                .filter(|span| span.style.add_modifier.contains(Modifier::UNDERLINED))
                .map(|span| span.content.chars().count())
                .sum();
            assert_eq!(
                underlined,
                visible,
                "линия оборвалась внутри строки: {:?}",
                text(line)
            );
        }
    }

    /// Внутри ячейки черты нет: подчёркивание — граница СТРОКИ таблицы, а не каждой её линии.
    ///
    /// Ячейка в две линии (`прежний порядок` в узкой панели) рисовалась подчёркнутой на обеих, и
    /// линия под первым словом читалась как граница строк — хотя строка одна. В карточке
    /// ZSTD-2.11 это выглядело как черта посреди шапки.
    #[test]
    fn a_wrapped_cell_is_not_split_by_a_rule() {
        let source = "| прежний порядок | C |\n|---|---:|\n| 1 | 24510 |";
        let blocks = parse(source, Style::default(), Style::default());
        let lines = render(&blocks, &look(22, None, &no_zebra, &no_shift, 0)).lines;
        assert!(
            lines.len() >= 3,
            "шапка не перенеслась, проба ничего не проверяет: {:?}",
            lines.iter().map(text).collect::<Vec<_>>()
        );

        let underlined = |line: &Line<'_>| -> usize {
            line.spans
                .iter()
                .filter(|span| !span.content.trim().is_empty())
                .filter(|span| span.style.add_modifier.contains(Modifier::UNDERLINED))
                .map(|span| span.content.chars().count())
                .sum()
        };
        assert_eq!(
            underlined(&lines[0]),
            0,
            "первая линия двухстрочной шапки подчёркнута — это черта внутри ячейки: {:?}",
            text(&lines[0])
        );
        // А граница строки осталась: под последней линией шапки черта обязана быть.
        assert!(
            underlined(&lines[1]) > 0,
            "пропала граница шапки: {:?}",
            text(&lines[1])
        );
    }

    /// Широкая таблица сжимается до панели: столбцы отдают место, ячейки переносятся.
    #[test]
    fn a_wide_table_shrinks_to_fit_the_pane() {
        let source = "| ключ | очень длинное объяснение |\n|---|---|\n| a | раз два три четыре пять шесть семь |";
        let blocks = parse(source, Style::default(), Style::default());
        let width = 24;
        let lines = render(&blocks, &look(width, None, &no_zebra, &no_shift, 0)).lines;
        for line in &lines {
            assert!(
                text(line).chars().count() <= width,
                "строка таблицы шире панели: {:?}",
                text(line)
            );
        }
        assert!(
            lines.len() > 3,
            "длинная ячейка не перенеслась: строк {}",
            lines.len()
        );
        let joined: String = lines
            .iter()
            .map(|line| text(line))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(joined.contains("пять"), "хвост ячейки потерян: {joined:?}");
        assert!(joined.contains("объяснение"), "слово разорвано: {joined:?}");
    }

    /// Столбец не сжимается ниже самого длинного своего слова: слово не режется.
    ///
    /// Если сетка из таких столбцов всё равно шире панели, она остаётся шире — хвост достаётся
    /// горизонтальной прокрутке. Пережать столбец значило бы разрезать слово пополам.
    #[test]
    fn a_column_never_narrower_than_its_longest_word() {
        let source = "| статус | смысл |\n|---|---|\n| done | готово |";
        let blocks = parse(source, Style::default(), Style::default());
        let width = 12;
        let lines = render(&blocks, &look(width, None, &no_zebra, &no_shift, 0)).lines;
        let joined: String = lines
            .iter()
            .map(|line| text(line))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            joined.contains("статус"),
            "слово шапки разрезано: {joined:?}"
        );
        assert!(
            joined.contains("готово"),
            "слово ячейки разрезано: {joined:?}"
        );
        assert!(
            lines.iter().any(|line| text(line).chars().count() > width),
            "таблица сжалась ниже своих слов вместо того, чтобы остаться шире: {}",
            lines.len()
        );
    }

    /// Строки тела идут в зебру: одинаковые строки без границ сливались бы в сплошной блок.
    #[test]
    fn table_body_rows_alternate_their_background() {
        let source = "| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n| 5 | 6 |";
        let blocks = parse(source, Style::default(), Style::default());
        let zebra = |index: usize| {
            if index.is_multiple_of(2) {
                ratatui::style::Color::Rgb(1, 1, 1)
            } else {
                ratatui::style::Color::Rgb(2, 2, 2)
            }
        };
        let lines = render(&blocks, &look(20, None, &zebra, &no_shift, 0)).lines;
        // Строка 0 — шапка, дальше тело по порядку.
        // Фон берётся у ячейки, а не у первого спана: первым может стоять отступ центрирования.
        let backgrounds: Vec<Option<ratatui::style::Color>> = lines
            .iter()
            .skip(1)
            .map(|line| {
                line.spans
                    .iter()
                    .find(|span| !span.content.trim().is_empty())
                    .and_then(|span| span.style.bg)
            })
            .collect();
        assert_eq!(
            backgrounds,
            vec![
                Some(ratatui::style::Color::Rgb(1, 1, 1)),
                Some(ratatui::style::Color::Rgb(2, 2, 2)),
                Some(ratatui::style::Color::Rgb(1, 1, 1)),
            ],
            "фон строк не чередуется: {backgrounds:?}"
        );
        // Зебра ложится на ВСЮ строку: полоса в половину читалась бы как ошибка раскраски.
        for line in lines.iter().skip(1) {
            for span in &line.spans {
                if span.content.trim().is_empty() && span.content.chars().all(|ch| ch == ' ') {
                    // Отступ центрирования — вне таблицы, у него фона нет и быть не должно.
                    continue;
                }
                assert!(
                    span.style.bg.is_some(),
                    "ячейка без фона в полосатой строке: {:?}",
                    span.content
                );
            }
        }
    }

    /// Широкая таблица получает полосу под собой, и сдвиг двигает ТОЛЬКО её строки.
    ///
    /// Сдвиг всего окна уносил бы с собой заголовок и соседние абзацы — в карточке было бы
    /// непонятно, что именно читаешь. Поэтому сдвиг применяется к строкам таблицы, а полоса
    /// сообщает, куда её можно двигать.
    #[test]
    fn a_wide_table_gets_a_band_and_moves_alone() {
        let source =
            "## до\n| ключ | инфраструктурная |\n|---|---|\n| a | разработческая |\n## после";
        let blocks = parse(source, Style::default(), Style::default());
        let width = 20;
        let still = render(&blocks, &look(width, None, &no_zebra, &no_shift, 0));
        assert_eq!(still.tables.len(), 1, "таблица не найдена");
        let span = still.tables[0].clone();
        assert!(
            span.band.is_some(),
            "у широкой таблицы нет полосы под собой: ширина {}",
            span.width
        );
        assert!(span.width > width, "таблица не шире окна: {}", span.width);
        let band = span.band.expect("полоса");
        assert!(
            text(&still.lines[band]).contains('━'),
            "в полосе нет ползунка: {:?}",
            text(&still.lines[band])
        );

        // Сдвиг на десять знаков: строки таблицы уехали, всё остальное на месте.
        let moved = render(&blocks, &look(width, None, &no_zebra, &|_| 10, 0));
        for (index, line) in moved.lines.iter().enumerate() {
            if span.rows.contains(&index) || Some(index) == span.band {
                continue;
            }
            assert_eq!(
                text(line),
                text(&still.lines[index]),
                "сдвиг таблицы увёз чужую строку {index}"
            );
        }
        assert_ne!(
            text(&moved.lines[span.rows.start]),
            text(&still.lines[span.rows.start]),
            "строка таблицы не сдвинулась"
        );
    }

    /// Полоса под таблицей не появляется, когда таблица влезла: обещать движение, которого нет,
    /// хуже, чем не показывать полосу.
    #[test]
    fn a_narrow_table_has_no_band() {
        let source = "| a | b |\n|---|---|\n| 1 | 2 |";
        let blocks = parse(source, Style::default(), Style::default());
        let rendered = render(&blocks, &look(40, None, &no_zebra, &no_shift, 0));
        assert_eq!(rendered.tables.len(), 1);
        assert!(
            rendered.tables[0].band.is_none(),
            "полоса появилась у таблицы, которая влезла целиком"
        );
    }

    /// Широкая после сжатия таблица обязана получить полосу: иначе её хвост недостижим.
    #[test]
    fn a_table_wider_than_its_floor_gets_a_band() {
        let source = "| инфраструктурная | эксплуатационная | разработческая |\n|---|---|---|\n| a | b | c |";
        let blocks = parse(source, Style::default(), Style::default());
        let rendered = render(&blocks, &look(40, None, &no_zebra, &no_shift, 0));
        let span = &rendered.tables[0];
        assert!(
            span.width > 40,
            "таблица не шире окна: {} при 40",
            span.width
        );
        assert!(
            span.band.is_some(),
            "у таблицы {} знаков при окне 40 нет полосы",
            span.width
        );
    }

    /// Узкая панель не превращает таблицу в палки: сетка остаётся сеткой, шире окна — и всё.
    #[test]
    fn a_narrow_pane_keeps_the_grid() {
        let source = "| ключ | смысл |\n|---|---|\n| a | b |";
        let blocks = parse(source, Style::default(), Style::default());
        let lines = render(&blocks, &look(8, None, &no_zebra, &no_shift, 0)).lines;
        let rendered: Vec<String> = lines.iter().map(|line| text(line)).collect();
        assert!(
            rendered.iter().any(|line| line.contains('│')),
            "разделитель столбцов пропал в узкой панели: {rendered:?}"
        );
        assert!(
            rendered.iter().all(|line| !line.contains('|')),
            "таблица откатилась к палкам: {rendered:?}"
        );
        assert!(
            lines[0]
                .spans
                .iter()
                .all(|span| span.style.add_modifier.contains(Modifier::UNDERLINED)),
            "шапка без подчёркивания: {rendered:?}"
        );
    }

    /// Выравнивание по ширине: промежутки тянутся, последняя строка остаётся рваной.
    #[test]
    fn paragraphs_are_justified_except_the_last_line() {
        let source = "одно два три четыре пять шесть семь восемь девять десять одиннадцать";
        let blocks = parse(source, Style::default(), Style::default());
        let width = 30;
        let lines = render(&blocks, &look(width, None, &no_zebra, &no_shift, 0)).lines;
        assert!(lines.len() > 1, "абзац не перенёсся");
        for line in &lines[..lines.len() - 1] {
            assert_eq!(
                text(line).chars().count(),
                width,
                "строка не растянута по ширине: {:?}",
                text(line)
            );
            assert!(
                !text(line).ends_with(' '),
                "выравнивание добавило пробел справа: {:?}",
                text(line)
            );
        }
        assert!(
            text(lines.last().unwrap()).chars().count() < width,
            "последняя строка растянута: {:?}",
            text(lines.last().unwrap())
        );
    }

    /// Узкая панель не превращает строку в реку: промежуток больше трёх пробелов не тянется.
    #[test]
    fn a_narrow_pane_does_not_stretch_words_into_a_river() {
        let blocks = parse("один два", Style::default(), Style::default());
        let lines = render(&blocks, &look(40, None, &no_zebra, &no_shift, 0)).lines;
        let rendered = text(&lines[0]);
        assert_eq!(
            rendered, "один два",
            "короткая строка растянута: {rendered:?}"
        );
    }

    /// Бюджет первой строки: автор в начале съедает место, и строка не вылезает за ширину.
    #[test]
    fn the_first_line_budget_shortens_only_the_first_line() {
        let blocks = parse(
            "одно два три четыре пять шесть",
            Style::default(),
            Style::default(),
        );
        let width = 20;
        let lines = render(
            &blocks,
            &look(width, Some(width - 10), &no_zebra, &no_shift, 0),
        )
        .lines;
        assert!(
            text(&lines[0]).chars().count() <= width - 10,
            "первая строка не учла бюджет: {:?}",
            text(&lines[0])
        );
        assert!(
            lines[1..]
                .iter()
                .all(|line| text(line).chars().count() <= width),
            "остальные строки вылезли за ширину"
        );
    }

    /// Обычная строка без разметки остаётся одной строкой: разметка не должна ломать простой текст.
    #[test]
    fn plain_text_keeps_its_words() {
        let blocks = parse("просто текст", Style::default(), Style::default());
        let lines = render(&blocks, &look(40, None, &no_zebra, &no_shift, 0)).lines;
        assert_eq!(lines.len(), 1);
        assert_eq!(text(&lines[0]), "просто текст");
    }

    /// Пустой текст не даёт ни одного блока: «нет текста» и «текст из пробелов» — одно и то же.
    #[test]
    fn an_empty_text_gives_no_blocks() {
        assert!(parse("", Style::default(), Style::default()).is_empty());
        assert!(parse("   \n\n  ", Style::default(), Style::default()).is_empty());
    }
}
