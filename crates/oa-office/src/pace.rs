//! Output speed limits (user decision 2026-09-26).
//!
//! The user watches the agent write. Instant output ("flashes in all at once", decision #8) made
//! long documents appear in one jump; the limits below cap how fast any window may fill. They are
//! ceilings only: output that is already slower is never delayed.
//!
//! "One page" per format:
//! - Word: an A4 page at the default size (五号, 10.5 pt) holds about 39 lines × 38 characters.
//! - Excel: one printed page, about 50 rows × 10 columns.
//! - PowerPoint: one slide.

/// Word (and PowerPoint text): characters per second — one page.
pub const WORD_PAGE_CHARS_PER_SEC: u32 = 1_500;
/// Excel: cells per second — one printed page.
pub const EXCEL_PAGE_CELLS_PER_SEC: usize = 500;
/// PowerPoint: shortest time between two new slides, in milliseconds.
pub const SLIDE_INTERVAL_MS: u64 = 1_000;
/// Text files (txt, Markdown, CSV, HTML, JSON…): characters per second.
pub const TEXT_CHARS_PER_SEC: u32 = 1_000;
/// Pacing granularity: output is released in slices this long.
pub const TICK_MS: u64 = 100;

/// Characters released per tick at `per_sec` characters per second (at least 1).
pub fn chars_per_tick(per_sec: u32) -> usize {
    usize::try_from((u64::from(per_sec) * TICK_MS / 1_000).max(1)).unwrap_or(1)
}

/// Rows of an Excel block written per second so that at most [`EXCEL_PAGE_CELLS_PER_SEC`] cells
/// appear each second (at least one row).
pub fn excel_rows_per_sec(cols: usize) -> usize {
    (EXCEL_PAGE_CELLS_PER_SEC / cols.max(1)).max(1)
}

/// How long writing `chars` characters must take at `per_sec` characters per second, in ms.
pub fn min_duration_ms(chars: usize, per_sec: u32) -> u64 {
    (chars as u64).saturating_mul(1_000) / u64::from(per_sec.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_page_is_released_in_tenths() {
        assert_eq!(chars_per_tick(WORD_PAGE_CHARS_PER_SEC), 150);
        assert_eq!(chars_per_tick(TEXT_CHARS_PER_SEC), 100);
        assert_eq!(chars_per_tick(3), 1, "never zero");
    }

    #[test]
    fn an_excel_page_is_about_500_cells() {
        assert_eq!(excel_rows_per_sec(10), 50);
        assert_eq!(excel_rows_per_sec(4), 125);
        assert_eq!(
            excel_rows_per_sec(2_000),
            1,
            "a very wide sheet still moves a row at a time"
        );
    }

    #[test]
    fn text_files_take_a_second_per_thousand_characters() {
        assert_eq!(min_duration_ms(1_000, TEXT_CHARS_PER_SEC), 1_000);
        assert_eq!(min_duration_ms(250, TEXT_CHARS_PER_SEC), 250);
    }
}
