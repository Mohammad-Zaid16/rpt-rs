//! Unit tests: value parsing, grid derivation, and a synthetic document end to end.

use super::*;
use rpt_model::{Rect, Twips};
use rpt_pages::{ObjectRef, Page, PageSize, SectionInfo, TextRun};

fn en() -> Locale {
    Locale::from_tag("en-US")
}

fn de() -> Locale {
    Locale::from_tag("de-DE")
}

// ---- numbers ---------------------------------------------------------------------------------------

#[test]
fn plain_and_grouped_numbers_keep_their_printed_shape() {
    assert_eq!(parse_number("42", &en()), Some((42.0, "0".to_string())));
    assert_eq!(
        parse_number("1,234.50", &en()),
        Some((1234.5, "#,##0.00".to_string()))
    );
    assert_eq!(
        parse_number("-7.125", &en()),
        Some((-7.125, "0.000".to_string()))
    );
}

#[test]
fn currency_parentheses_and_percent_are_values_with_a_matching_format() {
    let (v, f) = parse_number("$1,000.00", &en()).expect("currency");
    assert_eq!(v, 1000.0);
    assert_eq!(f, "\"$\"#,##0.00");

    let (v, f) = parse_number("($12.30)", &en()).expect("parenthesised negative");
    assert_eq!(v, -12.3);
    assert_eq!(f, "\"$\"0.00;(\"$\"0.00)");

    let (v, f) = parse_number("12.5%", &en()).expect("percent");
    assert!((v - 0.125).abs() < 1e-12);
    assert_eq!(f, "0.0%");
}

#[test]
fn the_locale_decides_which_separator_is_the_decimal_point() {
    assert_eq!(
        parse_number("1.234,56", &de()),
        Some((1234.56, "#,##0.00".to_string()))
    );
    // A grouping separator after the decimal point is a different locale's number: leave it as text.
    assert_eq!(parse_number("1,234.56", &de()), None);
}

#[test]
fn text_that_is_not_one_number_stays_text() {
    for t in ["", "n/a", "12-34-56", "Invoice 12345", "1.2.3", "--5"] {
        assert_eq!(parse_number(t, &en()), None, "{t:?}");
    }
    // More digits than Excel keeps would silently lose the tail.
    assert_eq!(parse_number("1234567890123456789", &en()), None);
}

// ---- dates ---------------------------------------------------------------------------------------

fn serial(d: ExcelDateTime) -> f64 {
    d.to_excel()
}

#[test]
fn numeric_dates_follow_the_locale_order() {
    let (d, f) = parse_datetime("3/1/2024", &en()).expect("en-US M/d/yyyy");
    assert_eq!(d, serial(ExcelDateTime::from_ymd(2024, 3, 1).unwrap()));
    assert_eq!(f, "m\"/\"d\"/\"yyyy");

    let (d, f) = parse_datetime("03.01.2024", &de()).expect("de-DE dd.MM.yyyy");
    assert_eq!(d, serial(ExcelDateTime::from_ymd(2024, 1, 3).unwrap()));
    assert_eq!(f, "dd\".\"mm\".\"yyyy");

    let (d, f) = parse_datetime("2024-12-31", &en()).expect("ISO is year-first anywhere");
    assert_eq!(d, serial(ExcelDateTime::from_ymd(2024, 12, 31).unwrap()));
    assert_eq!(f, "yyyy\"-\"mm\"-\"dd");
}

#[test]
fn month_names_weekdays_and_times_are_read() {
    let (d, f) = parse_datetime("Friday, March 1, 2024", &en()).expect("long date");
    assert_eq!(d, serial(ExcelDateTime::from_ymd(2024, 3, 1).unwrap()));
    assert_eq!(f, "dddd\",\" mmmm d\",\" yyyy");

    let (d, f) = parse_datetime("1/31/2024 2:05:09 PM", &en()).expect("date-time");
    let want = ExcelDateTime::from_ymd(2024, 1, 31)
        .unwrap()
        .and_hms(14, 5, 9)
        .unwrap();
    assert_eq!(d, serial(want));
    assert_eq!(f, "m\"/\"d\"/\"yyyy h:mm:ss AM/PM");

    let (d, f) = parse_datetime("23:59", &en()).expect("time only");
    assert_eq!(d, serial(ExcelDateTime::from_hms(23, 59, 0).unwrap()));
    assert_eq!(f, "h:mm");
}

#[test]
fn impossible_or_unreadable_dates_stay_text() {
    for t in [
        "2/30/2024",
        "13/13/2024",
        "Q1 2024",
        "1st March 2024",
        "25:00",
        "12/2024",
    ] {
        assert!(parse_datetime(t, &en()).is_none(), "{t:?}");
    }
}

#[test]
fn typed_value_only_converts_declared_numeric_and_date_fields() {
    // A numeric-looking string field (a zip code, an account id) keeps its leading zeros.
    assert_eq!(
        typed_value("00123", FieldValueType::String, &en()),
        Value::Text("00123".to_string())
    );
    assert!(matches!(
        typed_value("00123", FieldValueType::Number, &en()),
        Value::Number(n, _) if n == 123.0
    ));
    assert_eq!(
        typed_value("  ", FieldValueType::Number, &en()),
        Value::Blank
    );
    assert_eq!(
        typed_value("garbage", FieldValueType::Date, &en()),
        Value::Text("garbage".to_string())
    );
}

// ---- grid + end to end ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn run(
    section: &str,
    name: &str,
    kind: ObjectKind,
    x: i32,
    y: i32,
    w: i32,
    text: &str,
    id: u32,
) -> DrawOp {
    DrawOp::Text(TextRun {
        bounds: Rect {
            left: Twips(x),
            top: Twips(y),
            width: Twips(w),
            height: Twips(220),
        },
        text: text.to_string(),
        font: FontSpec::default(),
        color: Color::default(),
        align: TextAlign::Left,
        rotation: 0.0,
        metrics: None,
        character_spacing: Twips(0),
        source: Some(ObjectRef::new(section, kind).named(name).with_instance(id)),
    })
}

/// Two pages of a two-column list: a page header with column labels on each page, three detail rows,
/// and a report-footer total.
fn two_page_doc() -> PagedDocument {
    let size = PageSize {
        width: Twips(12240),
        height: Twips(15840),
    };
    let mut id = 0;
    let mut next = || {
        id += 1;
        id
    };
    let mut p1 = Page::new(1, size);
    p1.push(run(
        "PH",
        "HName",
        ObjectKind::Text,
        0,
        0,
        2000,
        "Name",
        next(),
    ));
    p1.push(run(
        "PH",
        "HAmount",
        ObjectKind::Text,
        3000,
        0,
        1500,
        "Amount",
        next(),
    ));
    p1.push(run(
        "D",
        "Name",
        ObjectKind::Field,
        0,
        300,
        2000,
        "Alpha",
        next(),
    ));
    p1.push(run(
        "D",
        "Amount",
        ObjectKind::Field,
        3000,
        300,
        1500,
        "1,250.00",
        next(),
    ));
    p1.push(run(
        "D",
        "Name",
        ObjectKind::Field,
        0,
        520,
        2000,
        "Beta",
        next(),
    ));
    p1.push(run(
        "D",
        "Amount",
        ObjectKind::Field,
        3000,
        520,
        1500,
        "(10.00)",
        next(),
    ));
    let mut p2 = Page::new(2, size);
    p2.push(run(
        "PH",
        "HName",
        ObjectKind::Text,
        0,
        0,
        2000,
        "Name",
        next(),
    ));
    p2.push(run(
        "PH",
        "HAmount",
        ObjectKind::Text,
        3000,
        0,
        1500,
        "Amount",
        next(),
    ));
    p2.push(run(
        "D",
        "Name",
        ObjectKind::Field,
        0,
        300,
        2000,
        "Gamma",
        next(),
    ));
    p2.push(run(
        "D",
        "Amount",
        ObjectKind::Field,
        3000,
        300,
        1500,
        "5.00",
        next(),
    ));
    p2.push(run(
        "RF",
        "Total",
        ObjectKind::Field,
        3000,
        600,
        1500,
        "1,245.00",
        next(),
    ));
    let mut sections = BTreeMap::new();
    for (name, band) in [
        ("PH", AreaSectionKind::PageHeader),
        ("D", AreaSectionKind::Detail),
        ("RF", AreaSectionKind::ReportFooter),
    ] {
        sections.insert(
            name.to_string(),
            SectionInfo {
                band,
                group_level: None,
            },
        );
    }
    PagedDocument {
        pages: vec![p1, p2],
        sections,
        ..PagedDocument::default()
    }
}

fn types() -> HashMap<String, FieldValueType> {
    [
        ("Name".to_string(), FieldValueType::String),
        ("Amount".to_string(), FieldValueType::Currency),
        ("Total".to_string(), FieldValueType::Currency),
    ]
    .into_iter()
    .collect()
}

#[test]
fn the_grid_keeps_column_order_and_drops_repeated_page_headers() {
    let doc = two_page_doc();
    let mut ex = extract(&doc);
    let grid = Grid::build(&mut ex.items);
    assert_eq!(
        grid.edges,
        vec![0, 3000],
        "one column per distinct left edge"
    );
    // header (page 1 only) + 3 detail rows + 1 total row
    assert_eq!(grid.rows.len(), 5);

    let cells = place_cells(&ex.items, &grid, &types(), &en());
    let at = |r: usize, c: usize| cells.get(&(r, c)).map(|c| c.value.clone());
    assert_eq!(at(0, 0), Some(Value::Text("Name".into())));
    assert_eq!(at(0, 1), Some(Value::Text("Amount".into())));
    assert_eq!(at(1, 0), Some(Value::Text("Alpha".into())));
    assert!(matches!(at(1, 1), Some(Value::Number(n, _)) if n == 1250.0));
    assert!(matches!(at(2, 1), Some(Value::Number(n, _)) if n == -10.0));
    assert_eq!(
        at(3, 0),
        Some(Value::Text("Gamma".into())),
        "page 2's header is not repeated"
    );
    assert!(matches!(at(4, 1), Some(Value::Number(n, _)) if n == 1245.0));
}

#[test]
fn a_wide_object_spans_the_columns_it_covers_but_not_an_occupied_one() {
    let mut doc = two_page_doc();
    // A title across the whole width above the header.
    doc.pages[0].ops.insert(
        0,
        run(
            "RH",
            "Title",
            ObjectKind::Text,
            0,
            -400,
            4500,
            "Sales Report",
            999,
        ),
    );
    let mut ex = extract(&doc);
    let grid = Grid::build(&mut ex.items);
    let cells = place_cells(&ex.items, &grid, &types(), &en());
    assert_eq!(cells[&(0, 0)].value, Value::Text("Sales Report".into()));
    assert_eq!(
        cells[&(0, 0)].last_col,
        1,
        "the title merges across both columns"
    );
    // The detail name field is narrower than its column: no span.
    assert_eq!(cells[&(2, 0)].last_col, 0);
}

/// A group total drawn in a wider box than the amounts (starting under another column) but right-aligned
/// to the same edge belongs in the amounts' column.
#[test]
fn a_right_aligned_total_lands_under_the_figures_it_sums() {
    let mut doc = two_page_doc();
    // Widen the report-footer total leftwards into the Name column, then right-align the figures.
    for page in &mut doc.pages {
        for op in &mut page.ops {
            if let DrawOp::Text(t) = op {
                let name = t.source.as_ref().and_then(|s| s.object_name.clone());
                if matches!(name.as_deref(), Some("Amount" | "Total")) {
                    t.align = TextAlign::Right;
                }
                if name.as_deref() == Some("Total") {
                    t.bounds.left = Twips(1000);
                    t.bounds.width = Twips(3500); // same right edge (4500) as the amounts
                }
            }
        }
    }
    let mut ex = extract(&doc);
    let grid = Grid::build(&mut ex.items);
    let cells = place_cells(&ex.items, &grid, &types(), &en());
    let total = cells
        .iter()
        .find(|(_, c)| matches!(c.value, Value::Number(n, _) if n == 1245.0))
        .map(|(k, _)| *k)
        .expect("total written");
    let amount_col = grid.column_of(3000);
    assert_eq!(total.1, amount_col, "total in the Amount column");
}

#[test]
fn render_xlsx_writes_a_workbook_with_typed_cells() {
    let doc = two_page_doc();
    let (bytes, summary) =
        render_xlsx(&doc, &Report::default(), &XlsxOptions::default()).expect("workbook");
    assert!(bytes.starts_with(b"PK"), "an xlsx is a zip container");
    assert_eq!(summary.rows, 5);
    assert_eq!(summary.columns, 2);
    // With an empty Report no field is typed, so everything is text — typing comes from the model.
    assert_eq!(summary.numbers, 0);
    assert_eq!(summary.texts, 9);
}

#[test]
fn sheet_names_follow_excel_rules() {
    assert_eq!(sheet_name(None), "Report");
    assert_eq!(sheet_name(Some("Q1/Q2: [draft]?")), "Q1Q2 draft");
    assert_eq!(sheet_name(Some("   ")), "Report");
    assert_eq!(sheet_name(Some(&"x".repeat(40))).len(), 31);
}

#[test]
fn a_page_header_suppressed_on_page_one_is_kept_from_page_two() {
    let mut doc = two_page_doc();
    // "Print on page 2 onwards": drop page 1's header runs.
    doc.pages[0].ops.retain(
        |op| !matches!(op, DrawOp::Text(r) if r.source.as_ref().is_some_and(|s| s.section == "PH")),
    );
    let mut ex = extract(&doc);
    let headers: Vec<_> = ex
        .items
        .iter()
        .filter(|i| i.runs.iter().any(|(_, _, t)| t == "Name" || t == "Amount"))
        .map(|i| i.page)
        .collect();
    assert_eq!(headers, vec![1, 1], "the header appears once, from page 2");
    let grid = Grid::build(&mut ex.items);
    assert_eq!(grid.rows.len(), 5);
}

#[test]
fn a_large_report_converts_every_row_with_one_header() {
    // 300 pages × 40 detail rows = 12,000 rows, each with a repeated page header and footer.
    let size = PageSize {
        width: Twips(12240),
        height: Twips(15840),
    };
    let (pages_n, rows_per_page) = (300usize, 40usize);
    let mut id = 0u32;
    let mut pages = Vec::new();
    let mut expected_sum = 0.0f64;
    for p in 0..pages_n {
        let mut page = Page::new(p as u32 + 1, size);
        for (name, x, label) in [("HName", 0, "Name"), ("HAmount", 3000, "Amount")] {
            id += 1;
            page.push(run("PH", name, ObjectKind::Text, x, 0, 1500, label, id));
        }
        for r in 0..rows_per_page {
            let n = p * rows_per_page + r;
            let y = 300 + r as i32 * 300;
            let cents = (n * 37 % 100_000) as f64 / 100.0;
            expected_sum += cents;
            id += 1;
            page.push(run(
                "D",
                "Name",
                ObjectKind::Field,
                0,
                y,
                2000,
                &format!("Customer {n}"),
                id,
            ));
            id += 1;
            page.push(run(
                "D",
                "Amount",
                ObjectKind::Field,
                3000,
                y,
                1500,
                &format!("{cents:.2}"),
                id,
            ));
        }
        id += 1;
        page.push(run(
            "PF",
            "Page",
            ObjectKind::Field,
            0,
            15000,
            1500,
            &format!("Page {}", p + 1),
            id,
        ));
        pages.push(page);
    }
    let mut sections = BTreeMap::new();
    for (name, band) in [
        ("PH", AreaSectionKind::PageHeader),
        ("D", AreaSectionKind::Detail),
        ("PF", AreaSectionKind::PageFooter),
    ] {
        sections.insert(
            name.to_string(),
            SectionInfo {
                band,
                group_level: None,
            },
        );
    }
    let doc = PagedDocument {
        pages,
        sections,
        ..PagedDocument::default()
    };

    let mut ex = extract(&doc);
    let grid = Grid::build(&mut ex.items);
    let total_rows = pages_n * rows_per_page;
    // one header row + every detail row + one footer row
    assert_eq!(grid.rows.len(), total_rows + 2);
    let cells = place_cells(&ex.items, &grid, &types(), &en());
    let amount_col = grid.column_of(3000);
    let mut sum = 0.0;
    let mut numbers = 0;
    for ((_, c), cell) in &cells {
        if *c == amount_col {
            if let Value::Number(n, _) = cell.value {
                sum += n;
                numbers += 1;
            }
        }
    }
    assert_eq!(numbers, total_rows, "every amount is a number");
    assert!((sum - expected_sum).abs() < 1e-6, "{sum} vs {expected_sum}");
    let headers = cells
        .values()
        .filter(|c| c.value == Value::Text("Amount".into()))
        .count();
    assert_eq!(headers, 1, "the page header is written once");

    let start = std::time::Instant::now();
    let (bytes, summary) =
        render_xlsx(&doc, &Report::default(), &XlsxOptions::default()).expect("workbook");
    assert!(bytes.starts_with(b"PK"));
    assert_eq!(summary.rows, total_rows + 2);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(60),
        "took {:?}",
        start.elapsed()
    );
}
