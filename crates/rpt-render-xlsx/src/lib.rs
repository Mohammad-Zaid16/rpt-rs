//! # rpt-render-xlsx — Excel (`.xlsx`) output for the Page IR
//!
//! Turns a laid-out [`PagedDocument`] — the same pages the PDF backend draws — into one worksheet of
//! **editable, typed cells**. Because it consumes the layout engine's output rather than re-running a
//! pipeline of its own, the workbook shows exactly the rows, groups, totals and headings the PDF
//! shows, from the same fetch.
//!
//! ## How the grid is built
//!
//! A report page is free-form: objects sit at arbitrary twip positions. The worksheet grid is derived
//! from those positions the way a report-to-spreadsheet export conventionally does it:
//!
//! - **Columns** are the distinct left edges of every text/field object in the document (edges closer
//!   than [`COLUMN_TOLERANCE`] collapse into one). Each column is as wide as the gap to the next edge,
//!   so the sheet keeps the report's proportions.
//! - **Rows** are the bands' printed lines: objects whose tops are within half an object height of each
//!   other form one row. Pages are appended in order.
//! - An object wider than its column **spans** (merges) the columns it covers up to the next occupied
//!   one, so titles and long labels stay readable.
//! - Page headers are kept from the first page only and page footers from the last, so a 40-page
//!   report does not repeat its column headings 40 times between data rows.
//!
//! ## Cell types
//!
//! The Page IR carries *formatted* text. A field's declared type comes from the report model
//! ([`rpt_model::field_object_value_type`]), and the text is parsed back with the render [`Locale`]:
//! numeric fields become numbers and date/time fields become Excel dates, each with a number format
//! rebuilt from the printed text (decimals, grouping, currency symbol, parentheses, percent, the
//! date's component order and separators) so the cell *looks* as it does in the PDF while holding a
//! real value. Anything that does not parse unambiguously stays text — a wrong number is worse than a
//! string.
//!
//! ## Not exported
//!
//! Pictures and charts (there is no cell to put them in), and free lines and boxes other than
//! horizontal rules and filled backgrounds. [`XlsxSummary::skipped_graphics`] counts what was left
//! out so a caller can say so.

use std::collections::{BTreeMap, HashMap};

use rpt_format_value::{DateOrder, Locale};
use rpt_model::{AreaSectionKind, Color, FieldValueType, Report, ReportObjectKind};
use rpt_pages::{DrawOp, FontSpec, LineStyle, ObjectKind, PagedDocument, TextAlign};
use rust_xlsxwriter::{
    ExcelDateTime, Format, FormatAlign, FormatBorder, FormatUnderline, Workbook, Worksheet,
};

/// Left edges closer than this (twips, ~0.03in) are the same column.
pub const COLUMN_TOLERANCE: i32 = 45;

/// The smallest vertical slack (twips) two objects may differ by and still share a row.
const ROW_TOLERANCE: i32 = 40;

/// How far (twips) a horizontal rule may sit from the row it underlines or overlines.
const RULE_REACH: i32 = 300;

/// Excel's own sheet limits.
const MAX_ROWS: usize = 1_048_576;
const MAX_COLS: usize = 16_384;

/// Excel stores 15 significant digits; a longer printed number (an account or card number) would
/// silently lose its tail as a number, so it stays text.
const MAX_SIGNIFICANT_DIGITS: usize = 15;

/// Why a workbook could not be produced.
#[derive(Debug, thiserror::Error)]
pub enum XlsxError {
    /// The report lays out wider or longer than one worksheet can hold.
    #[error("the report does not fit in one worksheet: {0}")]
    TooLarge(String),
    /// The XLSX writer rejected the workbook.
    #[error("cannot build the Excel workbook")]
    Writer(#[from] rust_xlsxwriter::XlsxError),
}

/// What went into the workbook, for the caller's log line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct XlsxSummary {
    /// Rows written.
    pub rows: usize,
    /// Columns in the derived grid.
    pub columns: usize,
    /// Cells written as numbers.
    pub numbers: usize,
    /// Cells written as dates/times.
    pub dates: usize,
    /// Cells written as text.
    pub texts: usize,
    /// Pictures, charts and other graphics that have no cell representation and were left out.
    pub skipped_graphics: usize,
}

/// Options for [`render_xlsx`].
#[derive(Debug, Clone, Default)]
pub struct XlsxOptions {
    /// The locale the document was rendered with: its separators and month names are how printed
    /// numbers and dates are read back into values.
    pub locale: Locale,
    /// The worksheet's name (sanitized to Excel's rules); `None` uses `Report`.
    pub sheet_name: Option<String>,
}

/// Render `doc` (laid out from `report`) as an `.xlsx` workbook.
///
/// `report` supplies each field object's declared type; it must be the report `doc` was rendered
/// from.
///
/// # Errors
/// [`XlsxError::TooLarge`] when the grid exceeds Excel's row/column limits, and
/// [`XlsxError::Writer`] when the workbook writer fails.
pub fn render_xlsx(
    doc: &PagedDocument,
    report: &Report,
    opts: &XlsxOptions,
) -> Result<(Vec<u8>, XlsxSummary), XlsxError> {
    let types = field_types(report);
    let mut extracted = extract(doc);
    let grid = Grid::build(&mut extracted.items);
    if grid.edges.len() > MAX_COLS {
        return Err(XlsxError::TooLarge(format!(
            "{} columns (Excel allows {MAX_COLS})",
            grid.edges.len()
        )));
    }
    if grid.rows.len() > MAX_ROWS {
        return Err(XlsxError::TooLarge(format!(
            "{} rows (Excel allows {MAX_ROWS})",
            grid.rows.len()
        )));
    }

    let mut cells = place_cells(&extracted.items, &grid, &types, &opts.locale);
    apply_rules(&mut cells, &grid, &extracted.rules);
    apply_backgrounds(&mut cells, &grid, &extracted.backgrounds);

    let mut summary = XlsxSummary {
        rows: grid.rows.len(),
        columns: grid.edges.len(),
        skipped_graphics: extracted.skipped_graphics,
        ..XlsxSummary::default()
    };

    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.set_name(sheet_name(opts.sheet_name.as_deref()))?;
    setup_sheet(sheet, doc, &grid)?;
    write_cells(sheet, &cells, &mut summary)?;
    let bytes = workbook.save_to_buffer()?;
    Ok((bytes, summary))
}

// ---------------------------------------------------------------------------------------------------
// Field types
// ---------------------------------------------------------------------------------------------------

/// Object name → declared value type, over the main report and every subreport. A name that two
/// scopes use with different types maps to `Unknown` (kept as text) rather than to either guess.
fn field_types(report: &Report) -> HashMap<String, FieldValueType> {
    let mut out: HashMap<String, FieldValueType> = HashMap::new();
    collect_field_types(report, &mut out);
    out
}

fn collect_field_types(report: &Report, out: &mut HashMap<String, FieldValueType>) {
    for obj in rpt_model::area_objects(&report.report_definition.areas) {
        if let ReportObjectKind::Field(f) = &obj.kind {
            let ty = rpt_model::field_object_value_type(report, f);
            out.entry(obj.name.clone())
                .and_modify(|seen| {
                    if *seen != ty {
                        *seen = FieldValueType::Unknown;
                    }
                })
                .or_insert(ty);
        }
    }
    for sub in &report.subreports {
        collect_field_types(&sub.report, out);
    }
}

// ---------------------------------------------------------------------------------------------------
// Extraction: draw-ops → placed text items, rules and backgrounds
// ---------------------------------------------------------------------------------------------------

/// One placed text/field object (all its wrapped lines and tab segments).
#[derive(Debug, Clone)]
struct Item {
    page: usize,
    top: i32,
    left: i32,
    right: i32,
    bottom: i32,
    /// `(top, left, text)` per run, sorted into reading order before joining.
    runs: Vec<(i32, i32, String)>,
    font: FontSpec,
    color: Color,
    align: TextAlign,
    kind: ObjectKind,
    object_name: Option<String>,
    border: Option<LineStyle>,
    fill: Option<Color>,
    /// Assigned by [`Grid::build`].
    row: usize,
}

impl Item {
    /// The object's text: runs on one line joined by a space (tab segments), lines by a newline.
    fn text(&self) -> String {
        let mut runs = self.runs.clone();
        runs.sort_by_key(|(top, left, _)| (*top, *left));
        let mut out = String::new();
        let mut line_top: Option<i32> = None;
        for (top, _, text) in runs {
            match line_top {
                None => {}
                Some(t) if (top - t).abs() <= ROW_TOLERANCE => out.push(' '),
                Some(_) => out.push('\n'),
            }
            line_top = Some(top);
            out.push_str(&text);
        }
        out
    }

    fn height(&self) -> i32 {
        (self.bottom - self.top).max(1)
    }
}

/// A horizontal rule (line object or a box edge drawn as a line).
#[derive(Debug, Clone, Copy)]
struct Rule {
    page: usize,
    y: i32,
    x1: i32,
    x2: i32,
    style: LineStyle,
}

/// A filled rectangle not owned by a text object (a box or section background behind a band).
#[derive(Debug, Clone, Copy)]
struct Background {
    page: usize,
    top: i32,
    left: i32,
    right: i32,
    bottom: i32,
    color: Color,
}

#[derive(Debug, Default)]
struct Extracted {
    items: Vec<Item>,
    rules: Vec<Rule>,
    backgrounds: Vec<Background>,
    skipped_graphics: usize,
}

/// Which page's page header and page footer to keep: the first page that prints page-header text
/// and the last that prints page-footer text. Usually pages 1 and N, but a header suppressed on
/// page 1 (a common "only from page 2" condition) must still reach the sheet once.
#[derive(Debug, Clone, Copy)]
struct KeepPages {
    header: usize,
    footer: usize,
}

impl KeepPages {
    fn find(doc: &PagedDocument) -> KeepPages {
        let band_of = |section: &str| doc.sections.get(section).map(|s| s.band);
        let prints = |page: &rpt_pages::Page, band: AreaSectionKind| {
            page.ops.iter().any(|op| match op {
                DrawOp::Text(run) => {
                    !run.text.trim().is_empty()
                        && run
                            .source
                            .as_ref()
                            .is_some_and(|s| band_of(&s.section) == Some(band))
                }
                _ => false,
            })
        };
        let last = doc.pages.len().saturating_sub(1);
        KeepPages {
            header: doc
                .pages
                .iter()
                .position(|p| prints(p, AreaSectionKind::PageHeader))
                .unwrap_or(0),
            footer: doc
                .pages
                .iter()
                .rposition(|p| prints(p, AreaSectionKind::PageFooter))
                .unwrap_or(last),
        }
    }
}

/// Page headers are kept once and page footers once (see [`KeepPages`]); everything else always —
/// including sections the producer did not classify, which must never be dropped.
fn keep_section(doc: &PagedDocument, section: &str, page: usize, keep: KeepPages) -> bool {
    match doc.sections.get(section).map(|s| s.band) {
        Some(AreaSectionKind::PageHeader) => page == keep.header,
        Some(AreaSectionKind::PageFooter) => page == keep.footer,
        _ => true,
    }
}

fn is_white(c: Color) -> bool {
    c.a == 0 || (c.r == 255 && c.g == 255 && c.b == 255)
}

fn extract(doc: &PagedDocument) -> Extracted {
    let mut out = Extracted::default();
    let keep = KeepPages::find(doc);
    for (p, page) in doc.pages.iter().enumerate() {
        // Per-placement decoration (border / fill) keyed by the placement id the text shares.
        let mut deco: HashMap<u32, (Option<LineStyle>, Option<Color>)> = HashMap::new();
        for op in &page.ops {
            if let DrawOp::Rect(r) = op {
                let Some(src) = &r.source else { continue };
                if !keep_section(doc, &src.section, p, keep) {
                    continue;
                }
                let fill = r
                    .fill
                    .as_ref()
                    .map(rpt_pages::Fill::representative_color)
                    .filter(|c| !is_white(*c));
                match (src.kind, src.instance) {
                    (ObjectKind::Text | ObjectKind::Field, Some(id)) => {
                        let e = deco.entry(id).or_default();
                        if let Some(s) = r.stroke {
                            e.0 = Some(s.style);
                        }
                        if fill.is_some() {
                            e.1 = fill;
                        }
                    }
                    (ObjectKind::Box | ObjectKind::Section, _) => {
                        if let Some(color) = fill {
                            out.backgrounds.push(Background {
                                page: p,
                                top: r.bounds.top.0,
                                left: r.bounds.left.0,
                                right: r.bounds.left.0 + r.bounds.width.0,
                                bottom: r.bounds.top.0 + r.bounds.height.0,
                                color,
                            });
                        }
                        // A box's own outline: its top and bottom edges read as rules.
                        if let (Some(s), ObjectKind::Box) = (r.stroke, src.kind) {
                            let (x1, x2) = (r.bounds.left.0, r.bounds.left.0 + r.bounds.width.0);
                            for y in [r.bounds.top.0, r.bounds.top.0 + r.bounds.height.0] {
                                out.rules.push(Rule {
                                    page: p,
                                    y,
                                    x1,
                                    x2,
                                    style: s.style,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        let mut by_instance: HashMap<u32, usize> = HashMap::new();
        for op in &page.ops {
            match op {
                DrawOp::Text(run) => {
                    let Some(src) = &run.source else {
                        // Charts, EMF pictures and other synthetic producers carry no object ref.
                        out.skipped_graphics += 1;
                        continue;
                    };
                    if matches!(src.kind, ObjectKind::Chart | ObjectKind::Image) {
                        out.skipped_graphics += 1;
                        continue;
                    }
                    if !keep_section(doc, &src.section, p, keep) {
                        continue;
                    }
                    let b = run.bounds;
                    let (top, left) = (b.top.0, b.left.0);
                    let (right, bottom) = (left + b.width.0, top + b.height.0);
                    let existing = src.instance.and_then(|id| by_instance.get(&id).copied());
                    if let Some(i) = existing {
                        let item = &mut out.items[i];
                        item.top = item.top.min(top);
                        item.left = item.left.min(left);
                        item.right = item.right.max(right);
                        item.bottom = item.bottom.max(bottom);
                        item.runs.push((top, left, run.text.clone()));
                        continue;
                    }
                    let (border, fill) = src
                        .instance
                        .and_then(|id| deco.get(&id).copied())
                        .unwrap_or((None, None));
                    if let Some(id) = src.instance {
                        by_instance.insert(id, out.items.len());
                    }
                    out.items.push(Item {
                        page: p,
                        top,
                        left,
                        right,
                        bottom,
                        runs: vec![(top, left, run.text.clone())],
                        font: run.font.clone(),
                        color: run.color,
                        align: run.align,
                        kind: src.kind,
                        object_name: src.object_name.clone(),
                        border,
                        fill,
                        row: 0,
                    });
                }
                DrawOp::Line(l) => {
                    if let Some(src) = &l.source {
                        if !keep_section(doc, &src.section, p, keep)
                            || matches!(src.kind, ObjectKind::Chart)
                        {
                            continue;
                        }
                    }
                    if l.from.y == l.to.y {
                        out.rules.push(Rule {
                            page: p,
                            y: l.from.y.0,
                            x1: l.from.x.0.min(l.to.x.0),
                            x2: l.from.x.0.max(l.to.x.0),
                            style: l.stroke.style,
                        });
                    }
                }
                DrawOp::Image(_) | DrawOp::Polygon(_) | DrawOp::Ellipse(_) => {
                    out.skipped_graphics += 1;
                }
                DrawOp::Rect(_) => {}
            }
        }
    }
    // Wrapped/tabbed objects keep only non-empty items; an object whose every run is blank still
    // gets a cell when it carries a border (it is part of the report's ruled grid).
    out.items
        .retain(|i| i.border.is_some() || i.runs.iter().any(|(_, _, t)| !t.trim().is_empty()));
    out
}

// ---------------------------------------------------------------------------------------------------
// Grid
// ---------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct RowInfo {
    page: usize,
    top: i32,
    bottom: i32,
    /// Tallest object, in twips — the row height.
    height: i32,
}

#[derive(Debug)]
struct Grid {
    /// Column left edges (twips), ascending.
    edges: Vec<i32>,
    /// Right extent of the last column.
    right: i32,
    rows: Vec<RowInfo>,
}

impl Grid {
    /// Derive columns and rows, assigning each item its row.
    fn build(items: &mut [Item]) -> Grid {
        let mut lefts: Vec<i32> = items.iter().map(|i| i.left).collect();
        lefts.sort_unstable();
        let mut edges: Vec<i32> = Vec::new();
        for l in lefts {
            match edges.last() {
                Some(&e) if l - e <= COLUMN_TOLERANCE => {}
                _ => edges.push(l),
            }
        }
        let right = items.iter().map(|i| i.right).max().unwrap_or(0);

        // Reading order: page, then top, then left.
        items.sort_by_key(|i| (i.page, i.top, i.left));
        let mut rows: Vec<RowInfo> = Vec::new();
        // The row's reference object (its first): later objects join when their top is within half
        // the smaller height of it, so a taller label beside a field still shares its line but the
        // next band's line does not.
        let mut reference: Option<(usize, i32, i32)> = None; // (page, top, height)
        for item in items.iter_mut() {
            let joins = match reference {
                Some((page, top, h)) if page == item.page => {
                    item.top - top <= ROW_TOLERANCE.max(h.min(item.height()) / 2)
                }
                _ => false,
            };
            if !joins {
                rows.push(RowInfo {
                    page: item.page,
                    top: item.top,
                    bottom: item.bottom,
                    height: item.height(),
                });
                reference = Some((item.page, item.top, item.height()));
            }
            let r = rows.len() - 1;
            let row = &mut rows[r];
            row.bottom = row.bottom.max(item.bottom);
            row.height = row.height.max(item.height());
            item.row = r;
        }
        Grid { edges, right, rows }
    }

    /// The column whose edge is the last one at or before `x` (within tolerance).
    fn column_of(&self, x: i32) -> usize {
        self.edges
            .partition_point(|&e| e <= x + COLUMN_TOLERANCE)
            .saturating_sub(1)
    }

    /// The last column whose edge starts before `right` — the furthest column an object reaching to
    /// `right` covers.
    fn last_column_before(&self, right: i32) -> usize {
        self.edges
            .partition_point(|&e| e < right - COLUMN_TOLERANCE)
            .saturating_sub(1)
    }

    /// Column `c`'s width in twips.
    fn width(&self, c: usize) -> i32 {
        match self.edges.get(c + 1) {
            Some(next) => next - self.edges[c],
            None => (self.right - self.edges[c]).max(COLUMN_TOLERANCE),
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Cells
// ---------------------------------------------------------------------------------------------------

/// A typed cell value.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Blank,
    Text(String),
    /// A number and the Excel number format that prints it as the report did.
    Number(f64, String),
    /// A date/time as an Excel serial (days since 1899-12-30, time as the fraction) and the Excel
    /// format that prints it as the report did. Excel stores dates exactly this way.
    Date(f64, String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Borders {
    top: Option<LineStyle>,
    bottom: Option<LineStyle>,
    left: Option<LineStyle>,
    right: Option<LineStyle>,
}

#[derive(Debug, Clone)]
struct Cell {
    value: Value,
    /// Last column this cell spans (== its own column when it does not merge).
    last_col: usize,
    font: Option<FontSpec>,
    color: Color,
    align: TextAlign,
    wrap: bool,
    borders: Borders,
    fill: Option<Color>,
}

impl Cell {
    fn blank(col: usize) -> Cell {
        Cell {
            value: Value::Blank,
            last_col: col,
            font: None,
            color: Color::default(),
            align: TextAlign::Left,
            wrap: false,
            borders: Borders::default(),
            fill: None,
        }
    }
}

type Cells = BTreeMap<(usize, usize), Cell>;

fn place_cells(
    items: &[Item],
    grid: &Grid,
    types: &HashMap<String, FieldValueType>,
    locale: &Locale,
) -> Cells {
    let anchors = right_anchors(items, grid);
    let mut cells: Cells = BTreeMap::new();
    for item in items {
        let col = match item.align {
            TextAlign::Right => anchors
                .iter()
                .find(|(right, _)| (item.right - right).abs() <= COLUMN_TOLERANCE)
                .map_or_else(|| grid.column_of(item.left), |(_, c)| *c),
            _ => grid.column_of(item.left),
        };
        let text = item.text();
        let ty = match item.kind {
            ObjectKind::Field => item
                .object_name
                .as_deref()
                .and_then(|n| types.get(n).copied())
                .unwrap_or(FieldValueType::Unknown),
            _ => FieldValueType::String,
        };
        let value = typed_value(&text, ty, locale);
        let key = (item.row, col);
        if let Some(existing) = cells.get_mut(&key) {
            // Two objects in one cell (overlapping placements): keep both as text, never drop one.
            let joined = match (&existing.value, value_text(&value, &text)) {
                (Value::Blank, t) => t,
                (old, t) => format!("{} {t}", value_text(old, "")),
            };
            existing.value = Value::Text(joined.trim().to_string());
            continue;
        }
        cells.insert(
            key,
            Cell {
                value,
                last_col: grid.last_column_before(item.right).max(col),
                font: Some(item.font.clone()),
                color: item.color,
                align: item.align,
                wrap: text.contains('\n'),
                borders: item
                    .border
                    .map(|s| Borders {
                        top: Some(s),
                        bottom: Some(s),
                        left: Some(s),
                        right: Some(s),
                    })
                    .unwrap_or_default(),
                fill: item.fill,
            },
        );
    }
    // A span stops short of the next occupied cell in its row.
    let keys: Vec<(usize, usize)> = cells.keys().copied().collect();
    for (i, &(row, col)) in keys.iter().enumerate() {
        let next_in_row = keys.get(i + 1).filter(|(r, _)| *r == row).map(|(_, c)| *c);
        if let Some(cell) = cells.get_mut(&(row, col)) {
            if let Some(next) = next_in_row {
                cell.last_col = cell.last_col.min(next - 1);
            }
            cell.last_col = cell.last_col.max(col);
        }
    }
    cells
}

/// Right-aligned objects that end at the same x are one column of figures even when their boxes
/// start at different x — a group total is routinely drawn wider than the detail amount above it. Each
/// shared right edge maps to the column most of those objects start in (the detail figures, which
/// repeat), so a one-off wider box — a total, a page number — joins them instead of moving them.
fn right_anchors(items: &[Item], grid: &Grid) -> Vec<(i32, usize)> {
    let mut rights: Vec<(i32, usize)> = items
        .iter()
        .filter(|i| i.align == TextAlign::Right)
        .map(|i| (i.right, grid.column_of(i.left)))
        .collect();
    rights.sort_unstable();
    // Cluster by right edge, counting how many objects start in each column.
    let mut clusters: Vec<(i32, BTreeMap<usize, usize>)> = Vec::new();
    for (right, col) in rights {
        match clusters.last_mut() {
            Some((r, counts)) if right - *r <= COLUMN_TOLERANCE => {
                *counts.entry(col).or_default() += 1;
            }
            _ => clusters.push((right, BTreeMap::from([(col, 1)]))),
        }
    }
    clusters
        .into_iter()
        .filter_map(|(right, counts)| {
            // Most common column; a tie goes to the rightmost (the narrower box).
            let col = counts
                .into_iter()
                .max_by_key(|&(col, n)| (n, col))
                .map(|(col, _)| col)?;
            Some((right, col))
        })
        .collect()
}

/// A value's display text (for the overlap fallback).
fn value_text(v: &Value, printed: &str) -> String {
    match v {
        Value::Blank => String::new(),
        Value::Text(t) => t.clone(),
        Value::Number(..) | Value::Date(..) => printed.to_string(),
    }
}

/// The cell value for printed `text` of declared type `ty`.
fn typed_value(text: &str, ty: FieldValueType, locale: &Locale) -> Value {
    if text.trim().is_empty() {
        return Value::Blank;
    }
    let parsed = match ty {
        FieldValueType::Int8s
        | FieldValueType::Int16s
        | FieldValueType::Int32s
        | FieldValueType::Int32u
        | FieldValueType::Number
        | FieldValueType::Currency => {
            parse_number(text, locale).map(|(n, fmt)| Value::Number(n, fmt))
        }
        FieldValueType::Date | FieldValueType::DateTime | FieldValueType::Time => {
            parse_datetime(text, locale).map(|(d, fmt)| Value::Date(d, fmt))
        }
        _ => None,
    };
    parsed.unwrap_or_else(|| Value::Text(text.to_string()))
}

// ---------------------------------------------------------------------------------------------------
// Number parsing
// ---------------------------------------------------------------------------------------------------

/// Quote a literal for an Excel number format.
fn quote_literal(s: &str) -> String {
    if s.is_empty() {
        String::new()
    } else {
        format!("\"{}\"", s.replace('"', "\"\""))
    }
}

/// Is `c` a grouping separator under `locale`? A space-grouped locale also prints no-break spaces.
fn is_group_sep(c: char, locale: &Locale) -> bool {
    c == locale.thousands_sep
        || (locale.thousands_sep.is_whitespace() && matches!(c, '\u{a0}' | '\u{202f}' | ' '))
}

/// Parse a printed number back into its value plus an Excel format that prints it the same way.
/// `None` when the text is not unambiguously one number.
pub(crate) fn parse_number(text: &str, locale: &Locale) -> Option<(f64, String)> {
    let t = text.trim();
    let (paren, inner) = match t.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        Some(inner) => (true, inner.trim()),
        None => (false, t),
    };
    let first = inner.find(|c: char| c.is_ascii_digit() || c == locale.decimal_sep)?;
    let last = inner.rfind(|c: char| c.is_ascii_digit())?;
    if last < first {
        return None;
    }
    let (prefix, core, suffix) = (&inner[..first], &inner[first..=last], &inner[last + 1..]);

    let mut negative = paren;
    let mut percent = false;
    let mut strip = |part: &str| -> Option<String> {
        let mut kept = String::new();
        for c in part.chars() {
            match c {
                '-' | '\u{2212}' => {
                    if negative {
                        return None; // two signs
                    }
                    negative = true;
                }
                '%' => percent = true,
                c if c.is_ascii_digit() => return None,
                c => kept.push(c),
            }
        }
        Some(kept)
    };
    let prefix = strip(prefix)?;
    let suffix = strip(suffix)?;
    // A currency symbol or code is short; anything longer is prose that happens to hold a number.
    if prefix.trim().chars().count() > 5 || suffix.trim().chars().count() > 5 {
        return None;
    }

    let mut digits = String::new();
    let mut decimals: Option<usize> = None;
    let mut grouped = false;
    for c in core.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            if let Some(d) = decimals.as_mut() {
                *d += 1;
            }
        } else if c == locale.decimal_sep && decimals.is_none() {
            digits.push('.');
            decimals = Some(0);
        } else if is_group_sep(c, locale) && decimals.is_none() {
            grouped = true;
        } else {
            return None;
        }
    }
    let significant = digits.chars().filter(char::is_ascii_digit).count();
    if significant == 0 || significant > MAX_SIGNIFICANT_DIGITS {
        return None;
    }
    let mut value: f64 = digits.parse().ok()?;
    if negative {
        value = -value;
    }
    if percent {
        value /= 100.0;
    }

    let mut body = String::from(if grouped { "#,##0" } else { "0" });
    if let Some(d) = decimals.filter(|d| *d > 0) {
        body.push('.');
        body.push_str(&"0".repeat(d));
    }
    if percent {
        body.push('%');
    }
    let lit = |s: &str| quote_literal(&s.replace('%', ""));
    let positive = format!("{}{body}{}", lit(&prefix), lit(&suffix));
    let format = if paren {
        format!("{positive};({positive})")
    } else {
        positive
    };
    Some((value, format))
}

// ---------------------------------------------------------------------------------------------------
// Date/time parsing
// ---------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tok<'a> {
    /// Value and how many digits were printed.
    Num(u32, usize),
    Word(&'a str),
    Sep(&'a str),
}

fn tokenize(s: &str) -> Option<Vec<Tok<'_>>> {
    let mut out = Vec::new();
    let mut chars = s.char_indices().peekable();
    while let Some(&(start, c)) = chars.peek() {
        let class = |c: char| {
            if c.is_ascii_digit() {
                0
            } else if c.is_alphabetic() {
                1
            } else {
                2
            }
        };
        let k = class(c);
        let mut end = start;
        while let Some(&(i, c2)) = chars.peek() {
            if class(c2) != k {
                break;
            }
            end = i + c2.len_utf8();
            chars.next();
        }
        let piece = &s[start..end];
        out.push(match k {
            0 => {
                if piece.len() > 4 {
                    return None;
                }
                Tok::Num(piece.parse().ok()?, piece.len())
            }
            1 => Tok::Word(piece),
            _ => Tok::Sep(piece),
        });
    }
    Some(out)
}

fn find_name(word: &str, names: &[&str]) -> Option<usize> {
    names.iter().position(|n| n.eq_ignore_ascii_case(word))
}

/// What a token turned out to mean.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Role {
    Day,
    Month,
    MonthName { full: bool },
    Year,
    Weekday { full: bool },
    Hour,
    Minute,
    Second,
    AmPm,
    Sep,
}

/// Parse a printed date, time or date-time into an Excel value plus a format that prints it the
/// same way. `None` when the text is not unambiguously one.
pub(crate) fn parse_datetime(text: &str, locale: &Locale) -> Option<(f64, String)> {
    let toks = tokenize(text.trim())?;
    let mut roles = vec![Role::Sep; toks.len()];

    // Time: `h:mm[:ss]`, anchored on the first `:` separator.
    let mut time: Option<(u32, u32, u32)> = None;
    let mut pm: Option<bool> = None;
    if let Some(colon) = toks
        .iter()
        .position(|t| matches!(t, Tok::Sep(s) if s.trim() == ":"))
    {
        let (Some(Tok::Num(h, _)), Some(Tok::Num(m, _))) =
            (colon.checked_sub(1).map(|i| toks[i]), toks.get(colon + 1))
        else {
            return None;
        };
        roles[colon - 1] = Role::Hour;
        roles[colon + 1] = Role::Minute;
        let mut sec = 0;
        if let (Some(Tok::Sep(s)), Some(Tok::Num(sv, _))) =
            (toks.get(colon + 2), toks.get(colon + 3))
        {
            if s.trim() == ":" {
                roles[colon + 3] = Role::Second;
                sec = *sv;
            }
        }
        time = Some((h, *m, sec));
    }

    let mut nums: Vec<usize> = Vec::new();
    let mut month_name: Option<(usize, u32)> = None;
    for (i, t) in toks.iter().enumerate() {
        match *t {
            Tok::Num(..) if roles[i] == Role::Sep => nums.push(i),
            Tok::Word(w) => {
                if w.eq_ignore_ascii_case(locale.am) || w.eq_ignore_ascii_case("am") {
                    pm = Some(false);
                    roles[i] = Role::AmPm;
                } else if w.eq_ignore_ascii_case(locale.pm) || w.eq_ignore_ascii_case("pm") {
                    pm = Some(true);
                    roles[i] = Role::AmPm;
                } else if let Some(m) = find_name(w, locale.months) {
                    month_name = Some((i, m as u32 + 1));
                    roles[i] = Role::MonthName { full: true };
                } else if let Some(m) = find_name(w, locale.months_abbrev) {
                    month_name = Some((i, m as u32 + 1));
                    roles[i] = Role::MonthName { full: false };
                } else if find_name(w, locale.days).is_some() {
                    roles[i] = Role::Weekday { full: true };
                } else if find_name(w, locale.days_abbrev).is_some() {
                    roles[i] = Role::Weekday { full: false };
                } else {
                    return None; // prose, an ordinal suffix, an unknown language — not a date we can read
                }
            }
            _ => {}
        }
    }

    let num = |i: usize| match toks[i] {
        Tok::Num(v, d) => (v, d),
        _ => (0, 0),
    };
    let date: Option<(u32, u32, u32)> = match (month_name, nums.as_slice()) {
        (None, []) => None,
        (Some((_, m)), [a]) => {
            // "January 2024": a month and a year.
            let (y, d) = num(*a);
            if d != 4 {
                return None;
            }
            roles[*a] = Role::Year;
            Some((y, m, 1))
        }
        (Some((_, m)), [a, b]) => {
            let (va, da) = num(*a);
            let (vb, db) = num(*b);
            let a_is_year = da == 4 || (db != 4 && locale.date_order == DateOrder::YearMonthDay);
            let (yi, di) = if a_is_year { (*a, *b) } else { (*b, *a) };
            let (y, d) = if a_is_year { (va, vb) } else { (vb, va) };
            roles[yi] = Role::Year;
            roles[di] = Role::Day;
            Some((y, m, d))
        }
        (None, [a, b, c]) => {
            let (va, da) = num(*a);
            let (vb, _) = num(*b);
            let (vc, _) = num(*c);
            let order = if da == 4 {
                DateOrder::YearMonthDay
            } else {
                locale.date_order
            };
            let (mut y, mut m, mut d, mut idx) = match order {
                DateOrder::YearMonthDay => (va, vb, vc, [*a, *b, *c]),
                DateOrder::MonthDayYear => (vc, va, vb, [*c, *a, *b]),
                DateOrder::DayMonthYear => (vc, vb, va, [*c, *b, *a]),
            };
            // A month over 12 with a day that could be a month: the field's own format swapped them.
            if m > 12 && d <= 12 && order != DateOrder::YearMonthDay {
                std::mem::swap(&mut m, &mut d);
                idx.swap(1, 2);
            }
            roles[idx[0]] = Role::Year;
            roles[idx[1]] = Role::Month;
            roles[idx[2]] = Role::Day;
            if num(idx[0]).1 == 2 {
                y += if y < 30 { 2000 } else { 1900 };
            } else if num(idx[0]).1 != 4 {
                return None;
            }
            Some((y, m, d))
        }
        _ => return None,
    };
    let date = date.map(|(y, m, d)| {
        // A two-digit year beside a month name.
        let y = if y < 100 {
            y + if y < 30 { 2000 } else { 1900 }
        } else {
            y
        };
        (y, m, d)
    });
    if date.is_none() && time.is_none() {
        return None;
    }

    let (mut h, mi, s) = time.unwrap_or((0, 0, 0));
    match pm {
        Some(true) if h < 12 => h += 12,
        Some(false) if h == 12 => h = 0,
        Some(_) if h > 12 => return None,
        _ => {}
    }
    if h > 23 || mi > 59 || s > 59 {
        return None;
    }
    let value = match date {
        Some((y, m, d)) => {
            let y = u16::try_from(y).ok()?;
            let (m, d) = (u8::try_from(m).ok()?, u8::try_from(d).ok()?);
            let dt = ExcelDateTime::from_ymd(y, m, d).ok()?;
            if time.is_some() {
                dt.and_hms(h as u16, mi as u8, s as u8).ok()?
            } else {
                dt
            }
        }
        None => ExcelDateTime::from_hms(h as u16, mi as u8, s as u8).ok()?,
    };

    // Whether the day/month print zero-padded. A value of 10+ prints two digits either way, so the
    // evidence is a component under 10: `05` says padded, `5` says not. With none (12/31), a
    // year-first date is the ISO shape (padded), otherwise the locale's short-date convention.
    let mut padded: Option<bool> = None;
    for (i, t) in toks.iter().enumerate() {
        if let (Role::Day | Role::Month, Tok::Num(v, d)) = (roles[i], *t) {
            if v < 10 {
                padded = Some(d == 2);
            }
        }
    }
    let year_first = roles
        .iter()
        .position(|r| *r == Role::Year)
        .zip(
            roles
                .iter()
                .position(|r| matches!(r, Role::Day | Role::Month)),
        )
        .is_some_and(|(y, dm)| y < dm);
    let padded = padded.unwrap_or(year_first || locale.short_date_leading_zero);

    // Rebuild the printed shape as an Excel format, token by token.
    let mut fmt = String::new();
    for (i, t) in toks.iter().enumerate() {
        let pad = |v: u32, digits: usize, one: &str, two: &str| {
            let two_digits = if v < 10 {
                digits == 2
            } else {
                padded && one != "h"
            };
            if two_digits {
                two.to_string()
            } else {
                one.to_string()
            }
        };
        match (roles[i], *t) {
            (Role::Day, Tok::Num(v, d)) => fmt.push_str(&pad(v, d, "d", "dd")),
            (Role::Month, Tok::Num(v, d)) => fmt.push_str(&pad(v, d, "m", "mm")),
            (Role::Year, Tok::Num(_, d)) => fmt.push_str(if d == 2 { "yy" } else { "yyyy" }),
            (Role::Hour, Tok::Num(v, d)) => fmt.push_str(&pad(v, d, "h", "hh")),
            (Role::Minute, _) => fmt.push_str("mm"),
            (Role::Second, _) => fmt.push_str("ss"),
            (Role::MonthName { full }, _) => fmt.push_str(if full { "mmmm" } else { "mmm" }),
            (Role::Weekday { full }, _) => fmt.push_str(if full { "dddd" } else { "ddd" }),
            (Role::AmPm, _) => fmt.push_str("AM/PM"),
            (Role::Sep, Tok::Sep(s)) => {
                // `:` and spaces stay bare so Excel reads `h:mm` as minutes; everything else is a
                // quoted literal so no separator is reinterpreted as a format code.
                for c in s.chars() {
                    if c == ':' || c == ' ' {
                        fmt.push(c);
                    } else {
                        fmt.push_str(&quote_literal(&c.to_string()));
                    }
                }
            }
            _ => return None,
        }
    }
    Some((value.to_excel(), fmt))
}

// ---------------------------------------------------------------------------------------------------
// Rules and backgrounds
// ---------------------------------------------------------------------------------------------------

/// Columns whose span overlaps `[x1, x2]`.
fn columns_between(grid: &Grid, x1: i32, x2: i32) -> std::ops::RangeInclusive<usize> {
    let first = grid.column_of(x1.max(grid.edges.first().copied().unwrap_or(0)));
    let last = grid.last_column_before(x2).max(first);
    first..=last
}

/// Turn each horizontal rule into a bottom border on the row it underlines (the nearest row ending
/// above it), or failing that a top border on the row just below it.
fn apply_rules(cells: &mut Cells, grid: &Grid, rules: &[Rule]) {
    if grid.edges.is_empty() {
        return;
    }
    for rule in rules {
        let above = grid
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.page == rule.page
                    && r.bottom <= rule.y + ROW_TOLERANCE
                    && rule.y - r.bottom <= RULE_REACH
            })
            .max_by_key(|(_, r)| r.bottom)
            .map(|(i, _)| (i, true));
        let below = || {
            grid.rows
                .iter()
                .enumerate()
                .filter(|(_, r)| {
                    r.page == rule.page
                        && r.top + ROW_TOLERANCE >= rule.y
                        && r.top - rule.y <= RULE_REACH
                })
                .min_by_key(|(_, r)| r.top)
                .map(|(i, _)| (i, false))
        };
        let Some((row, underline)) = above.or_else(below) else {
            continue;
        };
        for col in columns_between(grid, rule.x1, rule.x2) {
            let cell = cells.entry((row, col)).or_insert_with(|| Cell::blank(col));
            if underline {
                cell.borders.bottom = Some(rule.style);
            } else {
                cell.borders.top = Some(rule.style);
            }
        }
    }
}

/// Fill the cells a filled box or section background sits behind.
fn apply_backgrounds(cells: &mut Cells, grid: &Grid, backgrounds: &[Background]) {
    if grid.edges.is_empty() {
        return;
    }
    for bg in backgrounds {
        for (row, r) in grid.rows.iter().enumerate() {
            if r.page != bg.page
                || r.top + ROW_TOLERANCE < bg.top
                || r.bottom > bg.bottom + ROW_TOLERANCE
            {
                continue;
            }
            for col in columns_between(grid, bg.left, bg.right) {
                let cell = cells.entry((row, col)).or_insert_with(|| Cell::blank(col));
                if cell.fill.is_none() {
                    cell.fill = Some(bg.color);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------------------------------

/// Excel sheet names: at most 31 characters, none of `[]:*?/\`, not blank.
fn sheet_name(requested: Option<&str>) -> String {
    let cleaned: String = requested
        .unwrap_or("Report")
        .chars()
        .filter(|c| !matches!(c, '[' | ']' | ':' | '*' | '?' | '/' | '\\'))
        .take(31)
        .collect();
    let cleaned = cleaned.trim().trim_matches('\'').to_string();
    if cleaned.is_empty() {
        "Report".to_string()
    } else {
        cleaned
    }
}

fn setup_sheet(sheet: &mut Worksheet, doc: &PagedDocument, grid: &Grid) -> Result<(), XlsxError> {
    for c in 0..grid.edges.len() {
        // 15 twips per pixel at 96 dpi.
        let px = (grid.width(c) / 15).max(8) as u32;
        sheet.set_column_width_pixels(col_u16(c), px)?;
    }
    for (r, row) in grid.rows.iter().enumerate() {
        // Twips → points, with a floor so a hairline object does not collapse its row.
        let pt = (f64::from(row.height) / 20.0).max(12.0);
        sheet.set_row_height(row_u32(r), pt)?;
    }
    if let Some(page) = doc.pages.first() {
        if page.size.width.0 > page.size.height.0 {
            sheet.set_landscape();
        }
    }
    // Print like the report: one page wide, as many tall as it needs.
    sheet.set_print_fit_to_pages(1, 0);
    Ok(())
}

fn col_u16(c: usize) -> u16 {
    u16::try_from(c).unwrap_or(u16::MAX)
}

fn row_u32(r: usize) -> u32 {
    u32::try_from(r).unwrap_or(u32::MAX)
}

fn xcolor(c: Color) -> rust_xlsxwriter::Color {
    rust_xlsxwriter::Color::RGB(u32::from(c.r) << 16 | u32::from(c.g) << 8 | u32::from(c.b))
}

fn border(style: LineStyle) -> FormatBorder {
    match style {
        LineStyle::Single => FormatBorder::Thin,
        LineStyle::Double => FormatBorder::Double,
        LineStyle::Dashed => FormatBorder::Dashed,
        LineStyle::Dotted => FormatBorder::Dotted,
    }
}

fn cell_format(cell: &Cell) -> Format {
    let mut f = Format::new().set_align(FormatAlign::Top);
    if let Some(font) = &cell.font {
        f = f
            .set_font_name(font.family.as_str())
            .set_font_size(f64::from(font.size_pt))
            .set_font_color(xcolor(cell.color));
        if font.bold {
            f = f.set_bold();
        }
        if font.italic {
            f = f.set_italic();
        }
        if font.underline {
            f = f.set_underline(FormatUnderline::Single);
        }
        if font.strikethrough {
            f = f.set_font_strikethrough();
        }
    }
    f = f.set_align(match cell.align {
        TextAlign::Left => FormatAlign::Left,
        TextAlign::Center => FormatAlign::Center,
        TextAlign::Right => FormatAlign::Right,
        TextAlign::Justified => FormatAlign::Justify,
    });
    if cell.wrap {
        f = f.set_text_wrap();
    }
    let b = cell.borders;
    if let Some(s) = b.top {
        f = f.set_border_top(border(s));
    }
    if let Some(s) = b.bottom {
        f = f.set_border_bottom(border(s));
    }
    if let Some(s) = b.left {
        f = f.set_border_left(border(s));
    }
    if let Some(s) = b.right {
        f = f.set_border_right(border(s));
    }
    if let Some(fill) = cell.fill {
        f = f.set_background_color(xcolor(fill));
    }
    match &cell.value {
        Value::Number(_, nf) | Value::Date(_, nf) => f.set_num_format(nf),
        Value::Blank | Value::Text(_) => f,
    }
}

fn write_cells(
    sheet: &mut Worksheet,
    cells: &Cells,
    summary: &mut XlsxSummary,
) -> Result<(), XlsxError> {
    for (&(row, col), cell) in cells {
        let format = cell_format(cell);
        let (r, c) = (row_u32(row), col_u16(col));
        if cell.last_col > col {
            // `merge_range` writes a string; a typed value is then written over its first cell with
            // the same format, which is how a merged numeric/date cell is expressed.
            sheet.merge_range(r, c, r, col_u16(cell.last_col), "", &format)?;
        }
        match &cell.value {
            Value::Blank => {
                if cell.last_col == col {
                    sheet.write_blank(r, c, &format)?;
                }
            }
            Value::Text(t) => {
                sheet.write_string_with_format(r, c, t, &format)?;
                summary.texts += 1;
            }
            Value::Number(n, _) => {
                sheet.write_number_with_format(r, c, *n, &format)?;
                summary.numbers += 1;
            }
            Value::Date(d, _) => {
                sheet.write_number_with_format(r, c, *d, &format)?;
                summary.dates += 1;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
