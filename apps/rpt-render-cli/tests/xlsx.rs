//! `rpt-render --xlsx`, driven through the real binary: one render writes both the PDF and the Excel
//! workbook, the workbook holds the report's own text and typed figures, and the requests that cannot
//! be honoured are refused before anything is written.
//!
//! Fixture-gated like the rest of the suite: it skips when the committed report is absent.
#![allow(missing_docs)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const RPT_RENDER: &str = env!("CARGO_BIN_EXE_rpt-render");

/// A one-page grouped report with saved data: string, currency and date fields, group subtotals and a
/// grand total.
fn report() -> Option<PathBuf> {
    let path =
        rpt_test_support::fixture("tests/fixtures/reports/benbrahim777/China Orders, Grouped.rpt");
    path.is_file().then_some(path)
}

fn scratch(name: &str, ext: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "rpt-render-xlsx-{name}-{}.{ext}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    path
}

fn render(report: &Path, args: &[&str]) -> Output {
    Command::new(RPT_RENDER)
        .arg(report)
        .arg("--saved")
        .args(args)
        .arg("--quiet")
        .output()
        .expect("rpt-render runs")
}

/// One part of the workbook zip, as text.
fn part(xlsx: &Path, name: &str) -> String {
    let file = std::fs::File::open(xlsx).expect("workbook exists");
    let mut zip = zip::ZipArchive::new(file).expect("an xlsx is a zip");
    let mut out = String::new();
    zip.by_name(name)
        .unwrap_or_else(|_| panic!("{name} in the workbook"))
        .read_to_string(&mut out)
        .expect("utf-8 xml");
    out
}

#[test]
fn one_render_writes_the_pdf_and_a_typed_workbook() {
    let Some(report) = report() else {
        eprintln!("skipping: fixture not present");
        return;
    };
    let pdf = scratch("both", "pdf");
    let xlsx = scratch("both", "xlsx");
    let out = render(
        &report,
        &[
            "-o",
            pdf.to_str().unwrap(),
            "--xlsx",
            xlsx.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF"));

    let strings = part(&xlsx, "xl/sharedStrings.xml");
    for text in [
        "China Orders, Grouped by Province or Municipality", // title
        "Customer Name",                                     // column heading
        "Guangdong",                                         // group name
        "Yue Xiu Bicycles",                                  // detail string
        "Grand Total:",                                      // report footer label
    ] {
        assert!(strings.contains(text), "{text:?} missing from the workbook");
    }
    let sheet = part(&xlsx, "xl/worksheets/sheet1.xml");
    // Figures are numeric cells holding the value, not the printed "$2,939.85" string.
    assert!(
        sheet.contains("<v>2939.85</v>"),
        "detail amount as a number"
    );
    assert!(sheet.contains("<v>12526.5</v>"), "grand total as a number");
    assert!(!strings.contains("$2,939.85"), "no figure stored as text");
    // ...printed with the report's currency format.
    let styles = part(&xlsx, "xl/styles.xml");
    assert!(
        styles.contains("&quot;$&quot;#,##0.00"),
        "currency format kept"
    );
    let _ = std::fs::remove_file(pdf);
    let _ = std::fs::remove_file(xlsx);
}

#[test]
fn xlsx_alone_writes_no_pdf_to_stdout() {
    let Some(report) = report() else {
        eprintln!("skipping: fixture not present");
        return;
    };
    let xlsx = scratch("alone", "xlsx");
    let out = render(&report, &["--xlsx", xlsx.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty(), "no PDF bytes on stdout");
    assert!(std::fs::read(&xlsx).unwrap().starts_with(b"PK"));
    let _ = std::fs::remove_file(xlsx);
}

#[test]
fn requests_that_cannot_be_honoured_are_refused_and_write_nothing() {
    let Some(report) = report() else {
        eprintln!("skipping: fixture not present");
        return;
    };
    let xlsx = scratch("refused", "xlsx");
    let x = xlsx.to_str().unwrap();
    let same = scratch("same", "pdf");
    let s = same.to_str().unwrap();
    for (args, needle) in [
        (vec!["-o", x], "--xlsx"),            // PDF bytes into a .xlsx path
        (vec!["--xlsx", "-"], "stdout"),      // a workbook on stdout
        (vec!["-o", s, "--xlsx", s], "both"), // one file for two documents
    ] {
        let out = render(&report, &args);
        assert!(!out.status.success(), "{args:?} must fail");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(needle), "{args:?}: {stderr}");
        assert!(!xlsx.exists() && !same.exists(), "{args:?} wrote a file");
    }
}
