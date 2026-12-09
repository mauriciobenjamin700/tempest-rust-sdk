//! Visual theme for a generated worksheet, as plain data: the port of
//! `tempest_fastapi_sdk.spreadsheet.styles`.
//!
//! Colours are hex strings (`RRGGBB`, or `AARRGGBB` whose alpha is
//! ignored), sizes are points; [`SheetWriter`](super::SheetWriter) turns
//! them into cell formats.

/// Colours, sizes and emphasis for the rows a writer produces:
/// `SheetStyle`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetStyle {
    /// Point size of the merged title block.
    pub title_size: u16,
    /// Fill behind the column-header row.
    pub header_background: String,
    /// Text colour of the column-header row.
    pub header_foreground: String,
    /// Point size of header and body text.
    pub header_size: u16,
    /// Fill behind a group row: a subheading inside the table.
    pub group_background: String,
    /// Fill behind a total row.
    pub total_background: String,
    /// Colour of the thin grid drawn around cells.
    pub border_color: String,
    /// Typeface for every cell. `None` keeps the workbook default.
    pub font_name: Option<String>,
}

impl Default for SheetStyle {
    /// `DEFAULT_SHEET_STYLE`: dark navy header with white text, pale blue
    /// group rows, pale amber totals; legible in print and in grayscale.
    fn default() -> Self {
        Self {
            title_size: 12,
            header_background: "1F3864".to_owned(),
            header_foreground: "FFFFFF".to_owned(),
            header_size: 10,
            group_background: "D9E2F3".to_owned(),
            total_background: "FFF2CC".to_owned(),
            border_color: "BFBFBF".to_owned(),
            font_name: None,
        }
    }
}
