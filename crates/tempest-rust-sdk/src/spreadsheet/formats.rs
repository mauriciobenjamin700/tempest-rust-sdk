//! Excel number formats that render correctly under any locale: the port
//! of `tempest_fastapi_sdk.spreadsheet.formats`.
//!
//! A number format is stored in the file, not resolved from the reader's
//! machine, which is exactly why the obvious `"#,##0.00"` is a trap for a
//! Brazilian document: Excel renders that mask with the *reader's* locale,
//! so a workbook built in São Paulo shows `1.234,56` at home and
//! `1,234.56` on an en-US laptop.
//!
//! The masks here pin the convention in the mask itself: `[$-416]` is the
//! pt-BR language code (LCID `0x416`) as a leading section, which forces
//! the dot as thousands separator, the comma as decimal and the slash as
//! date separator wherever the file is opened.
//!
//! **Write numbers, not strings.** A cell holding `"R$ 1.234,56"` cannot be
//! sorted, filtered or summed; a cell holding `1234.56` with
//! [`BR_CURRENCY_FORMAT`] looks identical and stays a number.

/// Real with symbol, pinned to pt-BR: `R$ 1.234,56`.
///
/// The symbol is a quoted literal after the language code: the
/// currency-tagged `[$R$-416] #,##0.00` renders `R$ 1,234.56` under en-US.
pub const BR_CURRENCY_FORMAT: &str = "[$-416]\"R$ \"#,##0.00";

/// Real without the symbol: `1.234,56`, for a column whose header already
/// says `(R$)`.
pub const BR_CURRENCY_FORMAT_NO_SYMBOL: &str = "[$-416]#,##0.00";

/// Non-monetary quantity with two decimals: `1.234,56`.
pub const BR_QUANTITY_FORMAT: &str = "[$-416]#,##0.00";

/// Whole number with thousands grouping: `1.234`.
pub const BR_INTEGER_FORMAT: &str = "[$-416]#,##0";

/// Percentage with two decimals: `30,00%`.
///
/// Excel multiplies by 100 itself, so the cell holds the **ratio**
/// (`0.30`), never the percentage: 30 displays `3000,00%`.
pub const BR_PERCENT_FORMAT: &str = "[$-416]0.00%";

/// Date as a Brazilian document writes it: `14/08/2026`.
///
/// The `/` in a date mask is the locale's date separator, not a literal
/// slash; the language code pins it.
pub const BR_DATE_FORMAT: &str = "[$-416]DD/MM/YYYY";

/// Date and time, 24-hour: `14/08/2026 19:30`.
pub const BR_DATETIME_FORMAT: &str = "[$-416]DD/MM/YYYY HH:MM";

/// Force a cell to be read as text: a CPF with leading zeros, a process
/// number like `0001/2026`, a bank branch.
pub const TEXT_FORMAT: &str = "@";
