//! Spec 01, Screens: fitting monospace text to the screen's width.

use core::ops::ControlFlow;

use embedded_graphics::mono_font::MonoFont;

/// How many characters of `font` fit in `width` pixels: glyphs and the spacing between them.
pub fn columns(font: &MonoFont<'_>, width: u32) -> usize {
    let advance = font.character_size.width + font.character_spacing;
    usize::try_from((width + font.character_spacing) / advance).unwrap_or(usize::MAX)
}

/// The first of `fonts` that fits `text` in `width` pixels, else `fallback`.
pub fn fitting<'a>(
    text: &str,
    width: u32,
    fonts: &[&'a MonoFont<'a>],
    fallback: &'a MonoFont<'a>,
) -> &'a MonoFont<'a> {
    let chars = text.chars().count();
    fonts
        .iter()
        .copied()
        .find(|font| chars <= columns(font, width))
        .unwrap_or(fallback)
}

/// `text` broken at spaces into lines of at most `columns` characters, words longer than a line
/// split, and cut to `rows` lines, the last ending in "..." when something was cut.
pub fn wrap(text: &str, columns: usize, rows: usize) -> Vec<String> {
    if columns == 0 {
        return Vec::new();
    }
    let mut pieces = text.split_whitespace().flat_map(|word| {
        let mut chars = word.chars();
        core::iter::from_fn(move || {
            let piece: String = chars.by_ref().take(columns).collect();
            (!piece.is_empty()).then_some(piece)
        })
    });
    let (ControlFlow::Break(mut lines) | ControlFlow::Continue(mut lines)) =
        pieces.try_fold(Vec::<String>::new(), |mut lines, piece| {
            match lines.last_mut() {
                Some(line) if line.chars().count() + 1 + piece.chars().count() <= columns => {
                    line.push(' ');
                    line.push_str(&piece);
                }
                _ => lines.push(piece),
            }
            if lines.len() > rows {
                ControlFlow::Break(lines)
            } else {
                ControlFlow::Continue(lines)
            }
        });
    if lines.len() > rows {
        lines.truncate(rows);
        if let Some(last) = lines.last_mut() {
            *last = ellipsized(last, columns);
        }
    }
    lines
}

/// `line` as it is if it fits `columns`, else cut to end in "...".
pub fn cut(line: &str, columns: usize) -> String {
    if line.chars().count() <= columns {
        line.to_owned()
    } else {
        ellipsized(line, columns)
    }
}

/// `line` ending in "...", within `columns`, cut further only if it must be.
fn ellipsized(line: &str, columns: usize) -> String {
    let kept = columns.saturating_sub(ELLIPSIS.len());
    let line: String = line.chars().take(kept).collect();
    line.trim_end()
        .chars()
        .chain(ELLIPSIS.chars())
        .take(columns)
        .collect()
}

const ELLIPSIS: &str = "...";

#[cfg(test)]
mod tests {
    use super::*;
    use profont::{PROFONT_12_POINT, PROFONT_18_POINT, PROFONT_24_POINT};

    #[test]
    fn the_largest_font_that_fits_is_chosen() {
        assert_eq!(
            ["1,234 sat", "2,100,000,000,000,000 sat", &"x".repeat(1_000)].map(|text| {
                fitting(
                    text,
                    296,
                    &[&PROFONT_24_POINT, &PROFONT_18_POINT],
                    &PROFONT_12_POINT,
                )
                .character_size
                .width
            }),
            [16, 7, 7]
        );
    }

    #[test]
    fn columns_count_the_spacing_between_glyphs() {
        let advance = PROFONT_12_POINT.character_size.width + PROFONT_12_POINT.character_spacing;
        assert_eq!(
            [
                advance * 10 - PROFONT_12_POINT.character_spacing,
                advance * 10 - 1 - PROFONT_12_POINT.character_spacing
            ]
            .map(|width| columns(&PROFONT_12_POINT, width)),
            [10, 9]
        );
    }

    #[test]
    fn lines_break_at_spaces() {
        assert_eq!(
            wrap("one two three four", 9, 10),
            ["one two", "three", "four"]
        );
    }

    #[test]
    fn words_longer_than_a_line_are_split() {
        assert_eq!(wrap("abcdefghij k", 4, 10), ["abcd", "efgh", "ij k"]);
    }

    #[test]
    fn text_past_the_last_row_is_cut_with_an_ellipsis() {
        assert_eq!(wrap("aaaa bbbb cccc dddd", 6, 2), ["aaaa", "bbb..."]);
    }

    #[test]
    fn an_ellipsis_keeps_what_fits_and_no_trailing_space() {
        assert_eq!(
            [wrap("ab cdefg", 5, 1), wrap("aaaa bbb cccccccc", 8, 1)],
            [["ab..."], ["aaaa..."]]
        );
    }

    #[test]
    fn lines_never_exceed_the_columns() {
        assert!([0, 1, 2, 3, 4].into_iter().all(|columns| {
            wrap("abcdefgh ij", columns, 1)
                .iter()
                .all(|line| line.chars().count() <= columns)
        }));
    }

    #[test]
    fn no_text_is_no_lines() {
        assert_eq!(wrap(" ", 10, 3), Vec::<String>::new());
    }
}
