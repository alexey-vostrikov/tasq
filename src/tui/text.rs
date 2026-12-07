//! Ширина текста в клетках терминала — одна мера на весь экран.
//!
//! Почему не `chars().count()`. Знак и клетка совпадают только для латиницы и кириллицы. Иероглиф
//! занимает две клетки, эмодзи — две, комбинирующее ударение — ноль (оно дорисовывается поверх
//! предыдущего знака). Раскладка, которая считает знаки, рисует строку вдвое шире панели: при
//! ширине 4 «日本語の» выходило 8 клеток и уезжало за рамку.
//!
//! Мера одна на весь `tui`: карточка, комментарии, таблицы и редактор обязаны считать одинаково,
//! иначе одна поверхность обрезает текст там, где другая его переносит.
//!
//! Границы берутся по графемам, а не по кодовым точкам: «и» с комбинирующим ударением — один
//! видимый знак, и стирать его по половине значит оставлять на экране висящее ударение.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Ширина текста в клетках терминала.
pub fn cells(text: &str) -> usize {
    text.width()
}

/// Ширина одного знака; для комбинирующих — ноль.
pub fn char_cells(c: char) -> usize {
    c.width().unwrap_or(0)
}

/// Сколько клеток от начала занимает `count` графем.
///
/// Нужно курсору: он живёт в графемах (модель состояния), а рисуется в клетках.
pub fn cells_of_graphemes(text: &str, count: usize) -> usize {
    text.graphemes(true).take(count).map(cells).sum()
}

/// Сколько графем занимают первые `cells` клеток — без разрыва графемы.
///
/// Возвращает `(графем, клеток)`: второе может быть меньше заказанного, если следующая графема
/// шире остатка (иероглиф в одну оставшуюся клетку не влезает).
pub fn graphemes_within(text: &str, cells: usize) -> (usize, usize) {
    let mut used = 0;
    let mut count = 0;
    for grapheme in text.graphemes(true) {
        let width = cells_of_grapheme(grapheme);
        if used + width > cells {
            break;
        }
        used += width;
        count += 1;
    }
    (count, used)
}

/// Ширина одной графемы.
pub fn cells_of_grapheme(grapheme: &str) -> usize {
    grapheme.width()
}

/// Ширина первой графемы строки; у пустой строки — ноль.
pub fn first_grapheme_cells(text: &str) -> usize {
    text.graphemes(true)
        .next()
        .map(cells_of_grapheme)
        .unwrap_or(0)
}

/// Первая графема строки: то, что стоит под кареткой.
pub fn first_grapheme(text: &str) -> String {
    text.graphemes(true).next().unwrap_or_default().to_string()
}

/// Отрезать слева `cells` клеток. Возвращает остаток и сколько клеток снято.
///
/// Снимается целыми графемами: половинка иероглифа — это не «половина ширины», а мусорный
/// символ на экране.
pub fn cut_left(text: &str, cells: usize) -> (String, usize) {
    if cells == 0 {
        return (text.to_string(), 0);
    }
    let mut used = 0;
    let mut cut = text.len();
    for (index, grapheme) in text.grapheme_indices(true) {
        let width = cells_of_grapheme(grapheme);
        if used + width > cells {
            cut = index;
            break;
        }
        used += width;
    }
    (text[cut..].to_string(), used)
}

/// Взять слева `cells` клеток, не разрезая графем.
pub fn take_left(text: &str, cells: usize) -> String {
    let (count, _) = graphemes_within(text, cells);
    text.graphemes(true).take(count).collect()
}

/// Взять справа `cells` клеток, не разрезая графем.
pub fn take_right(text: &str, cells: usize) -> String {
    let mut used = 0;
    let mut start = text.len();
    for (index, grapheme) in text.grapheme_indices(true).rev() {
        let width = cells_of_grapheme(grapheme);
        if used + width > cells {
            break;
        }
        used += width;
        start = index;
    }
    text[start..].to_string()
}

/// Граница графемы не дальше `bytes` байт от начала строки.
///
/// Нужна там, где срез задан в байтах (курсор помнит позицию в знаках, а строку режут по байтам):
/// возвращает ближайшую границу слева, чтобы срез не развалил составной символ.
pub fn floor_grapheme(text: &str, bytes: usize) -> usize {
    let mut floor = 0;
    for (index, _) in text.grapheme_indices(true) {
        if index > bytes {
            break;
        }
        floor = index;
    }
    floor
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyrillic_and_latin_take_one_cell_per_character() {
        assert_eq!(cells("проекты"), 7);
        assert_eq!(cells("projects"), 8);
    }

    /// Отрицательный прогон к главной ошибке: иероглиф — это ДВЕ клетки, а не одна.
    #[test]
    fn an_ideograph_takes_two_cells_not_one() {
        assert_eq!(cells("日本語"), 6, "три иероглифа — шесть клеток");
        assert_ne!(cells("日本語"), "日本語".chars().count());
    }

    #[test]
    fn an_emoji_takes_two_cells_and_a_combining_mark_none() {
        assert_eq!(cells("🙂"), 2);
        // «и» с комбинирующим ударением — один видимый знак, одна клетка.
        let stress = "и\u{0301}";
        assert_eq!(cells(stress), 1);
        assert_eq!(stress.chars().count(), 2, "кодовых точек две");
        assert_eq!(
            cells_of_graphemes(stress, 1),
            1,
            "одна графема — одна клетка"
        );
    }

    #[test]
    fn cutting_left_stops_on_grapheme_boundaries() {
        let (rest, taken) = cut_left("日本語のテキスト", 5);
        assert_eq!(
            taken, 4,
            "снято два иероглифа: в пять клеток третий не влез"
        );
        assert_eq!(rest, "語のテキスト");
    }

    #[test]
    fn taking_left_never_splits_a_character() {
        assert_eq!(take_left("日本語", 3), "日", "полтора иероглифа — это один");
        assert_eq!(take_left("日本語", 4), "日本");
        assert_eq!(take_left("проекты", 3), "про");
    }

    #[test]
    fn taking_right_keeps_the_tail_whole() {
        assert_eq!(take_right("日本語", 3), "語");
        assert_eq!(take_right("日本語", 4), "本語");
        assert_eq!(take_right("проекты", 3), "кты");
    }

    #[test]
    fn graphemes_within_reports_what_fits() {
        assert_eq!(graphemes_within("日本語", 4), (2, 4));
        assert_eq!(graphemes_within("日本語", 5), (2, 4));
        assert_eq!(graphemes_within("abc", 10), (3, 3));
    }

    #[test]
    fn the_floor_never_lands_inside_a_grapheme() {
        let stress = "и\u{0301}кс";
        // «и» — два байта, ударение — ещё два: первая граница графемы на четвёртом байте.
        assert_eq!(
            floor_grapheme(stress, 2),
            0,
            "байт внутри составной графемы"
        );
        assert_eq!(floor_grapheme(stress, 3), 0);
        assert_eq!(floor_grapheme(stress, 4), 4, "граница графемы найдена");
    }
}
