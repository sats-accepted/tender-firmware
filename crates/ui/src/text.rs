//! Spec 01, Screens: fitting monospace text to the screen's width.

use core::num::NonZeroUsize;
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

fn char_chunks(mut rest: &str, columns: NonZeroUsize) -> impl Iterator<Item = (&str, usize)> {
    let columns = columns.get();
    core::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut count = 0;
        let split = rest
            .char_indices()
            .find_map(|(byte, _)| {
                if count == columns {
                    Some(byte)
                } else {
                    count += 1;
                    None
                }
            })
            .unwrap_or(rest.len());
        let (piece, tail) = rest.split_at(split);
        rest = tail;
        Some((piece, count))
    })
}

/// `text` broken at spaces into lines of at most `columns` characters, words longer than a line
/// split, and cut to `rows` lines, the last ending in "..." when something was cut.
pub fn wrap(text: &str, columns: usize, rows: usize) -> Vec<String> {
    let Some(width) = NonZeroUsize::new(columns) else {
        return Vec::new();
    };
    if rows == 0 {
        return Vec::new();
    }
    let mut pieces = text
        .split_whitespace()
        .flat_map(|word| char_chunks(word, width));
    let (ControlFlow::Break((lines, _)) | ControlFlow::Continue((lines, _))) = pieces.try_fold(
        (Vec::<String>::new(), 0_usize),
        |(mut lines, last_chars), (piece, piece_chars)| {
            let fits = columns
                .checked_sub(last_chars)
                .and_then(|room| room.checked_sub(1))
                .is_some_and(|room| piece_chars <= room);
            if fits && let Some(line) = lines.last_mut() {
                line.push(' ');
                line.push_str(piece);
                ControlFlow::Continue((lines, last_chars + 1 + piece_chars))
            } else if lines.len() == rows {
                if let Some(last) = lines.last_mut() {
                    *last = ellipsized(last, columns);
                }
                ControlFlow::Break((lines, last_chars))
            } else {
                let mut line = String::with_capacity(columns.min(text.len()).max(piece.len()));
                line.push_str(piece);
                lines.push(line);
                ControlFlow::Continue((lines, piece_chars))
            }
        },
    );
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

    fn reference_wrap(text: &str, columns: usize, rows: usize) -> Vec<String> {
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

    #[test]
    fn wrap_matches_reference_across_multibyte_utf8_and_edge_cases() {
        let samples = [
            "",
            "   \t\n  ",
            "café naïve résumé über",
            "€€€€€€€€€€ €€€",
            "😀😃😄😁😆😅😂🤣 🦀🔥⚡",
            "日本語のテキストはスペースなしでとても長くなることがあります",
            "a bb ccc dddd eeeee ffffff",
        ];
        for sample in samples {
            for cols in [0, 1, 2, 3, 4, 5, 8, 12, 37] {
                for rows in [0, 1, 2, 3, 5, usize::MAX] {
                    assert_eq!(
                        wrap(sample, cols, rows),
                        reference_wrap(sample, cols, rows),
                        "sample={sample:?} cols={cols} rows={rows}"
                    );
                }
            }
        }
    }

    proptest::proptest! {
        #[test]
        fn wrap_matches_reference_over_arbitrary_utf8_and_bounds(
            text in "[a-z é€😀\\t\\n]{0,160}",
            columns in 0_usize..=40,
            rows in 0_usize..=8,
        ) {
            proptest::prop_assert_eq!(wrap(&text, columns, rows), reference_wrap(&text, columns, rows));
        }
    }
}
