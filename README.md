<div align="center">
  <img src="docs/assets/rpt-rs.png" alt="rpt-rs logo" width="180" />
  <p>
    <a href="LICENSE"><img alt="License: MPL-2.0" src="https://img.shields.io/badge/license-MPL--2.0-blue.svg"></a>
    <img alt="Rust 1.92+" src="https://img.shields.io/badge/rust-1.92%2B-orange.svg">
  </p>
</div>

# rpt-rs

> ⚠️ This project is still experimental and its API is unstable. Expect major refactorings and breaking changes. If you
> need stability, pin a commit or fork the repository.

**rpt-rs** reads and renders **Crystal Reports `.rpt`** files in pure Rust — no Crystal Reports runtime, no Windows, no
.NET. Point it at a `.rpt` file and it can:

- **Inspect** the report: its data sources, parameters, formulas, groups, sections, and objects.
- **Export** the full report definition as JSON or KDL — handy for search, review, and diffing reports in version
  control.
- **Render** the report to paginated **PDF**, using the data saved inside the file or rows fetched
  live from a database.
- **Evaluate and check Crystal formulas** — both formula dialects, usable as a standalone library.
- **Run anywhere**: Linux, macOS, Windows, and (for the render core) WebAssembly.

`.rpt` is the native, proprietary file format of SAP Crystal Reports, a trademark of SAP SE. rpt-rs is an independent
implementation, reverse-engineered from the file format; it is not associated with, endorsed by, or sponsored by SAP SE,
and requires no SAP software to run.

## Example

A report carrying its own saved data renders to a print-ready PDF in one command, with no database anywhere:

```sh
rpt-render tests/fixtures/reports/worrall/SportsTeams.rpt -o out.pdf
```

Below is the first page of the repository's own [Meridian](tests/meridian/) product catalog — a report stored *without*
usable saved data, so it takes `--db` and reads its rows from the committed synthetic seed database instead:

<div align="center">
  <img src="docs/assets/example-render.png" alt="A report page rendered by rpt-rs" width="560" />
</div>

Everything on the page comes out of the `.rpt`: the embedded logo, the group hierarchy, the banded rows, per-row image
fields, the multi-currency prices, the conditional hazard flag, and the `Page 1 of 37` footer that only resolves once
pagination is done.

## Installation

The crates are not on crates.io yet — build from source with a Rust toolchain:

```sh
cargo build --release
```

The two binaries you want land in `target/release/`: `rpt` (inspect/export) and `rpt-render` (render). Or skip Rust
entirely and build the [Docker image](docs/project/building.md#docker), which contains nothing but those two binaries,
statically linked.

## Usage

A taste of what the two binaries do; `--help` on either lists the rest.

```sh
rpt inspect report.rpt              # version, summary info, streams
rpt json-dump report.rpt out.json   # the whole decoded definition as JSON (or `rpt kdl`)
rpt sql report.rpt                  # every SQL it can run — generated and stored — with provenance
rpt formulas report.rpt             # check every formula; exit 1 if any is broken

rpt-render report.rpt -o out.pdf                    # render the saved data
rpt-render report.rpt -p Region=West > out.pdf      # pass a parameter, write to stdout
rpt-render report.rpt --pdfa 2b -o archive.pdf      # archival PDF/A — the claim is checked
```

To read rows from a live database instead, pass `--db`; the URL comes from the environment rather than a flag, and
`--list-sources` tells you which variable to set:

```sh
RPT_DB_URL='postgres://user:pass@host:5432/db' rpt-render report.rpt --db -o out.pdf
```

### Python wrapper (Windows PowerShell)

`render_report.py` (repository root, standard library only) runs the built renderer with `--db` (on Windows
`target\release\rpt-render.exe`; on macOS `target/release/rpt-render`, see [below](#macos-apple-silicon))
against the PostgreSQL database in `RPT_DB_URL`. It checks that the report, the renderer and `RPT_DB_URL` exist before
running, never prints the connection URL, and exits with the renderer's own exit code (`2` for its own input errors).

On Windows, run Python with `py`, the launcher that the python.org installer adds. Plain `python` often opens a
Microsoft Store placeholder instead of your installed Python.

```powershell
py --version                                   # check Python is installed (3.8 or newer)
cargo build --release -p rpt-render-cli        # once, to build target\release\rpt-render.exe
$env:RPT_DB_URL = 'postgres://<user>:<password>@localhost:5432/rpt_demo'

# Render all vouchers (9 rows) to account_journal.pdf, passing all 8 report parameters:
py render_report.py rpt_acc_journal.rpt -o account_journal.pdf `
    -p pCoID=1 -p pFromDate=2026-07-01 -p pToDate=2027-06-30 -p pFromNo=1 -p pToNo=999999 `
    -p pJobL4Code=% -p pVoucherType=% -p pStatus=%
```

To avoid retyping, keep the 7 shared parameters in a variable and add only the voucher type:

```powershell
$P = @('-p','pCoID=1', '-p','pFromDate=2026-07-01', '-p','pToDate=2027-06-30', '-p','pFromNo=1',
       '-p','pToNo=999999', '-p','pJobL4Code=%', '-p','pStatus=%')

py render_report.py rpt_acc_journal.rpt -o cpv_test.pdf $P -p pVoucherType=CPV     # 5 CPV rows
py render_report.py rpt_acc_journal.rpt -o clv_test.pdf $P -p pVoucherType=CLV     # 4 CLV rows
py render_report.py rpt_acc_journal.rpt -o account_journal.pdf $P -p pVoucherType=% -v   # -v shows the SQL
py render_report.py rpt_acc_journal.rpt $P -p pVoucherType=% --dry-run   # check inputs, print the command only
py render_report.py --help
```

Always pass all 8 parameters: the report's stored defaults leave the dates empty, so a render without them succeeds
but produces a PDF with no rows. A good run prints `fetched 9 row(s)` (or 5 / 4). `rpt inputs <file.rpt>` lists a
report's parameters with their types.

### macOS (Apple Silicon)

The same wrapper runs on macOS. It detects the OS and uses `target/release/rpt-render` (no `.exe`). These steps have
been written for Apple Silicon (M1 or later) but **have not yet been tested on a Mac**; please report anything that
differs.

**Required software:** Xcode Command Line Tools, Rust 1.92 or newer, Python 3.8 or newer, PostgreSQL. The steps below
use [Homebrew](https://brew.sh) for Python and PostgreSQL.

1. **Command line tools** (C compiler and git, needed by the Rust build):

   ```sh
   xcode-select --install
   ```

2. **Rust** (installs `cargo`; accept the defaults, then open a new Terminal window):

   ```sh
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   rustc --version          # must print 1.92 or newer; otherwise run: rustup update
   ```

3. **Python** (macOS may already have `python3`; check with `python3 --version`):

   ```sh
   brew install python
   ```

4. **PostgreSQL** (installs the server plus `psql`, and starts it in the background):

   ```sh
   brew install postgresql@17
   brew services start postgresql@17
   echo 'export PATH="$(brew --prefix postgresql@17)/bin:$PATH"' >> ~/.zshrc && source ~/.zshrc
   ```

   Homebrew's server lets your macOS user connect without a password and has no `postgres` user; use your macOS
   user name (`whoami`) wherever a database user is asked for.

5. **Demo database** (from the repository root; `demo_database.sql` creates the `journal_entries` table, its sample
   rows and the `sp_rpt_acc_journal` function the report calls):

   ```sh
   createdb rpt_demo
   psql -d rpt_demo -v ON_ERROR_STOP=1 -f demo_database.sql
   ```

6. **Build the renderer** natively for Apple Silicon (writes `target/release/rpt-render`):

   ```sh
   cargo build --release -p rpt-render-cli
   ```

7. **Render the report:**

   ```sh
   export RPT_DB_URL="postgres://$(whoami)@localhost:5432/rpt_demo"
   P=(-p pCoID=1 -p pFromDate=2026-07-01 -p pToDate=2027-06-30 -p pFromNo=1 -p pToNo=999999 -p pJobL4Code=% -p pStatus=%)

   python3 render_report.py rpt_acc_journal.rpt --dry-run                                   # check everything first
   python3 render_report.py rpt_acc_journal.rpt -o account_journal.pdf "${P[@]}" -p pVoucherType=%  # all 9 rows
   python3 render_report.py rpt_acc_journal.rpt -o cpv_test.pdf "${P[@]}" -p pVoucherType=CPV       # 5 CPV rows
   python3 render_report.py rpt_acc_journal.rpt -o clv_test.pdf "${P[@]}" -p pVoucherType=CLV       # 4 CLV rows
   ```

   Pass the parameters as shown: the report's stored defaults leave the dates empty, which returns no rows. The
   wrapper's output should say `fetched 9 row(s)` (or 5 / 4). If your database user has a password, put it in the URL
   (`postgres://<user>:<password>@localhost:5432/rpt_demo`). The wrapper never prints the URL.

8. **Open the PDF:**

   ```sh
   open account_journal.pdf
   ```

### Excel export (`--xlsx`)

`rpt-render` also writes an Excel workbook, from the same render as the PDF (one database fetch, the same rows,
groups and totals):

```sh
rpt-render rpt_acc_journal.rpt --db -o account_journal.pdf --xlsx account_journal.xlsx -p pCoID=1 ...
rpt-render rpt_acc_journal.rpt --db --xlsx account_journal.xlsx ...      # the workbook only
```

The workbook holds editable cells, not a picture of the page:
- Columns follow the report's own object positions, and each column is as wide as it is in the report.
- Page headers appear once at the top and page footers once at the end.
- Numeric and date fields become real numbers and dates, formatted the way the report prints them (currency symbol,
  decimals, thousands separators, date order).
- Fonts, alignment, borders and shading carry over.
- Pictures and charts are not exported to the workbook; the log says how many were left out.
- Text that cannot be read back as a value without guessing stays text. For example, a date printed in an unusual
  format, or a number with more than 15 digits.

### Encrypted PostgreSQL connections (`sslmode`)

Add `sslmode` to `RPT_DB_URL` to encrypt the connection:

| `sslmode`     | Encrypted | Server certificate checked                          |
|---------------|-----------|-----------------------------------------------------|
| *(none)*      | no        | — (unchanged behaviour, fine for `localhost`)       |
| `disable`     | no        | —                                                   |
| `require`     | yes       | no                                                  |
| `verify-ca`   | yes       | signed by a trusted CA (host name not compared)     |
| `verify-full` | yes       | signed by a trusted CA **and** issued for that host |

```sh
RPT_DB_URL='postgres://user:pass@db.example.com:5432/sales?sslmode=verify-full' rpt-render report.rpt --db -o out.pdf
# A private certificate authority (most managed cloud databases):
RPT_DB_URL='postgres://user:pass@db.example.com/sales?sslmode=verify-full&sslrootcert=/path/to/ca.pem' ...
```

Trusted CAs are the computer's own (macOS Keychain, Windows certificate store), or only those in `sslrootcert`.
`prefer` and `allow` are refused: they quietly fall back to an unencrypted connection when encryption fails. An
encrypted mode never falls back. When the connection is not encrypted and the server is not on this computer, the log
shows a warning.

### Desktop app (macOS, Apple Silicon)

`apps/rpt-gui` is a small window around `rpt-render`. It has no Python dependency:

1. Choose a `.rpt` file.
2. Enter the PostgreSQL host, port, database, user and password, then **Test connection**.
3. Fill in the report's parameters.
4. Choose an output folder and file names, then **Generate** a PDF, an Excel workbook, or both.

The password stays in memory and goes to the renderer only through its environment. It is never saved, logged, or
put on a command line.

Build the app on a Mac (needs Xcode Command Line Tools and rustup; the *finished* app needs neither):

```sh
packaging/macos/build-app.sh        # → dist/rpt-rs Report Exporter.app and a .zip of it
```

Without a Mac, push a `release/...` branch to GitHub (or run **macos-app** from the Actions tab). The workflow builds the
app on an Apple Silicon runner, exports a PDF and a workbook with the bundled renderer, checks the GUI starts, and
uploads the zip as the `rpt-rs-Report-Exporter-macos-arm64` artifact.

**Signing.** Unsigned, the app is ad-hoc signed. It runs on the Mac that built it, but macOS blocks a downloaded copy
until the user allows it in System Settings → Privacy & Security. To distribute it, you need an Apple Developer ID:
set `CODESIGN_IDENTITY` and `NOTARY_PROFILE`, and the script signs, notarizes and staples the app.

**Connection security and limitations.**
- **Encryption** defaults to off for `localhost` and to encrypted-and-verified for any other host. For a server with a
  self-signed certificate, choose *Encrypted, certificate not checked*, or pick its CA file.
- Range parameters use the report's stored value.
- A report that reads from more than one database server is not supported in the app.
- Always enter the date parameters: when they are left blank, reports such as `rpt_acc_journal.rpt` return no rows.

## Library

The same two capabilities as crates — read the typed model, or render one:

```rust
let rpt = rpt_reader::Rpt::open("report.rpt")?;
println!("{}", rpt.report().summary_info.title);

let doc = rpt_render::ReportDocument::load("report.rpt")?;
doc.export_pdf_to_disk("out.pdf")?;    // …or `doc.to_pdf()` for bytes; the render itself never fails
```

More recipes — a live database, your own rows, WASM — are in the [render examples](docs/rendering/10-examples.md).

## Project state

**Reading is the mature half.** The decode pipeline — container, decryption, decompression, record tree, subreports — is
lossless on every file in the test corpus, and on top of it sit the report model and its JSON/KDL exports, the formula
engine, and the render pipeline: layout and pagination, charts, cross-tabs, live PostgreSQL/SQLite sources, and tagged
PDF with checked PDF/A and PDF/UA conformance.

**Writing is byte-level only.** Records round-trip and a decoded record's field bytes can be patched, but there is no
model→records lowering: you cannot yet mutate the semantic model and serialize it back. A few record families — maps,
OLAP grids, alerts, Flash widgets, XML/XSLT export definitions — are recognized but not decoded, for want of a report
that uses one.

The [support matrix](docs/reader/02-support-matrix.md) is the feature-by-feature account.

## Documentation

Everything lives in [`docs/`](docs/) — start at the [documentation index](docs/README.md). Five sets, one per domain,
each with its own index and reading order:

- **[What is in the file](docs/format/README.md)** — the `.rpt` binary format: container, cipher, record tree, saved
  data, block catalog. Language-agnostic.
- **[Inspecting and exporting reports](docs/reader/README.md)** — the typed report model, what the decoder supports, the
  `rpt` CLI, and the library API.
- **[Rendering reports](docs/rendering/README.md)** — the pipeline from data to Page IR to PDF, the render API,
  pagination and typography, the `rpt-render` CLI, and how the renderer is tested.
- **[Writing and checking formulas](docs/formula-engine/README.md)** — the Crystal/Basic formula language, its VM, its
  builtins, and its validator.
- **[Working on rpt-rs](docs/project/README.md)** — the crate map and its boundaries, and how to build, test and release
  the workspace.

## Acknowledgments

This project would not have been possible without **[RptToXml](https://github.com/ajryan/RptToXml)** by ajryan, an
early reference for reading the format.

This project was developed with the assistance of AI (Claude Opus 4.8/5.0).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for how to build, test, and structure changes.

## License

MPL-2.0, with two exceptions inside the workspace:

- [`metafile`](crates/metafile) is **MIT OR Apache-2.0**, so it is reusable outside this project.
- The fonts bundled in `rpt-text` keep their own licences — the Liberation family under the SIL Open Font License 1.1,
  DejaVu under the Bitstream Vera licence. Both texts ship in [`crates/rpt-text/fonts/`](crates/rpt-text/fonts/).

The binaries are statically linked, so a release archive carries its whole dependency tree and both font families with
it. [`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md) reproduces their licences and ships in every archive and in the
Docker image.

SAP and SAP Crystal Reports, as well as their respective logos, are trademarks or registered trademarks of SAP SE (or an
SAP affiliate company) in Germany and other countries. All other product and service names mentioned are the trademarks
of their respective companies.
