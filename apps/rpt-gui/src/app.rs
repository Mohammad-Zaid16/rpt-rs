//! The window: report → database → parameters → output → export.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use rpt_reader::model::ParameterValueKind as Vk;

use crate::conn::{redact, DbSettings, Encryption};
use crate::job::{self, RenderJob};

const TITLE: &str = "rpt-rs Report Exporter";

/// Open the window and run until it is closed.
pub fn run() -> Result<(), String> {
    let viewport = egui::ViewportBuilder::default()
        .with_title(TITLE)
        .with_inner_size([760.0, 820.0])
        .with_min_inner_size([560.0, 480.0]);
    // On macOS the Dock shows the bundle's AppIcon.icns. Without an (empty) icon here, eframe swaps it
    // for egui's default "e" icon at runtime; an empty IconData tells it to leave the OS icon alone.
    #[cfg(target_os = "macos")]
    let viewport = viewport.with_icon(egui::IconData::default());
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(TITLE, options, Box::new(|_cc| Ok(Box::new(App::new()))))
        .map_err(|e| e.to_string())
}

/// A status line: what the last action did.
#[derive(Debug, Clone, Default)]
enum Status {
    #[default]
    Idle,
    Busy(String),
    Ok(String),
    Err(String),
}

impl Status {
    fn show(&self, ui: &mut egui::Ui) {
        match self {
            Status::Idle => {}
            Status::Busy(msg) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(msg);
                });
            }
            Status::Ok(msg) => {
                ui.colored_label(egui::Color32::from_rgb(0, 130, 60), format!("✔ {msg}"));
            }
            Status::Err(msg) => {
                ui.colored_label(egui::Color32::from_rgb(190, 30, 30), format!("✖ {msg}"));
            }
        }
    }
}

/// One declared report parameter and what the user typed for it.
#[derive(Debug, Clone)]
struct ParamInput {
    name: String,
    prompt: Option<String>,
    kind: Vk,
    multi: bool,
    range: bool,
    optional: bool,
    /// The report's stored value(s), shown as the placeholder: a blank field renders with them.
    default_display: String,
    value: String,
}

impl ParamInput {
    fn type_label(&self) -> &'static str {
        match self.kind {
            Vk::NumberParameter => "Number",
            Vk::CurrencyParameter => "Currency",
            Vk::BooleanParameter => "Yes/No",
            Vk::DateParameter => "Date",
            Vk::TimeParameter => "Time",
            Vk::DateTimeParameter => "Date-time",
            _ => "Text",
        }
    }

    /// The input format the renderer accepts for this type.
    fn format_hint(&self) -> &'static str {
        match self.kind {
            Vk::NumberParameter | Vk::CurrencyParameter => "e.g. 1250.50",
            Vk::BooleanParameter => "true / false",
            Vk::DateParameter => "YYYY-MM-DD",
            Vk::TimeParameter => "HH:MM:SS",
            Vk::DateTimeParameter => "YYYY-MM-DD HH:MM:SS",
            _ => "",
        }
    }

    /// A required parameter left blank with nothing stored to fall back on — it renders as empty,
    /// which typically filters every row out.
    fn needs_value(&self) -> bool {
        !self.optional
            && !self.range
            && self.value.trim().is_empty()
            && self.default_display.trim().is_empty()
    }

    /// The `(name, value)` pairs to pass: none for a blank field (the report's own value applies),
    /// one per line for a multi-value parameter.
    fn pairs(&self) -> Vec<(String, String)> {
        if self.multi {
            self.value
                .lines()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| (self.name.clone(), v.to_string()))
                .collect()
        } else if self.value.trim().is_empty() {
            Vec::new()
        } else {
            vec![(self.name.clone(), self.value.trim().to_string())]
        }
    }
}

/// What the app read from the chosen `.rpt`.
struct LoadedReport {
    path: PathBuf,
    title: String,
    has_saved_data: bool,
    params: Vec<ParamInput>,
    /// The decoder's note when parts of the file were not understood.
    decode_warning: Option<String>,
}

fn load_report(path: &Path) -> Result<LoadedReport, String> {
    let rpt = rpt_reader::Rpt::open(path).map_err(|e| format!("Cannot open the report: {e}"))?;
    let report = rpt.report();
    let params = report
        .data_definition
        .parameter_fields()
        // A parameter owned by a subreport is filled from its link, not by the user.
        .filter(|(_, pf)| pf.report_name.as_deref().is_none_or(str::is_empty))
        .map(|(fd, pf)| {
            let source = if pf.current_values.is_empty() {
                &pf.default_values
            } else {
                &pf.current_values
            };
            ParamInput {
                name: fd.name.clone(),
                prompt: pf.prompt_text.clone().filter(|p| !p.trim().is_empty()),
                kind: pf.value_kind,
                multi: pf.allow_multiple_values,
                range: source.iter().any(|v| v.range.is_some()),
                optional: pf.optional_prompt,
                default_display: source
                    .iter()
                    .map(|v| v.value.clone())
                    .collect::<Vec<_>>()
                    .join(", "),
                value: String::new(),
            }
        })
        .collect();
    Ok(LoadedReport {
        path: path.to_path_buf(),
        title: report.summary_info.title.trim().to_string(),
        has_saved_data: report.has_saved_data,
        params,
        decode_warning: rpt.decode_coverage().warning().map(|w| w.to_string()),
    })
}

/// A message from the export worker.
enum Msg {
    Line(String),
    Done(Result<String, String>),
}

/// How long a connection test may take before the window stops waiting for it.
const CONN_TEST_LIMIT: Duration = Duration::from_secs(30);

/// A running export.
struct Running {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Running {
    /// Closing the window mid-export stops the renderer rather than leaving it running unseen (still
    /// connected to the database and writing files). The worker kills the child within ~100 ms and
    /// removes the partial outputs; wait briefly for that so it happens before the process exits.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(3);
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.rx.recv_timeout(left) {
                Ok(Msg::Done(_)) | Err(_) => break,
                Ok(Msg::Line(_)) => {}
            }
        }
    }
}

struct App {
    report: Option<LoadedReport>,
    report_status: Status,

    db: DbSettings,
    use_saved_data: bool,
    conn_status: Status,
    conn_rx: Option<Receiver<Result<String, String>>>,
    /// When the pending connection test started; abandoned after [`CONN_TEST_LIMIT`].
    conn_started: Option<Instant>,

    out_dir: Option<PathBuf>,
    want_pdf: bool,
    want_xlsx: bool,
    pdf_name: String,
    xlsx_name: String,
    locale: String,

    running: Option<Running>,
    run_status: Status,
    log: Vec<String>,
    last_outputs: Vec<PathBuf>,
}

impl App {
    fn new() -> App {
        App {
            report: None,
            report_status: Status::Idle,
            db: DbSettings::new(),
            use_saved_data: false,
            conn_status: Status::Idle,
            conn_rx: None,
            conn_started: None,
            out_dir: None,
            want_pdf: true,
            want_xlsx: true,
            pdf_name: String::new(),
            xlsx_name: String::new(),
            locale: String::new(),
            running: None,
            run_status: Status::Idle,
            log: Vec::new(),
            last_outputs: Vec::new(),
        }
    }

    fn busy(&self) -> bool {
        self.running.is_some()
    }

    // ---- actions ---------------------------------------------------------------------------------

    fn choose_report(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Choose a Crystal Reports file")
            .add_filter("Crystal Reports", &["rpt", "RPT"])
            .pick_file()
        else {
            return;
        };
        match load_report(&path) {
            Ok(loaded) => {
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "report".into());
                self.pdf_name = format!("{stem}.pdf");
                self.xlsx_name = format!("{stem}.xlsx");
                if self.out_dir.is_none() {
                    self.out_dir = path.parent().map(Path::to_path_buf);
                }
                self.report_status = Status::Ok(format!(
                    "{} parameter(s){}",
                    loaded.params.len(),
                    if loaded.has_saved_data {
                        ", has saved data"
                    } else {
                        ""
                    }
                ));
                self.report = Some(loaded);
                self.run_status = Status::Idle;
            }
            Err(e) => {
                self.report = None;
                self.report_status = Status::Err(e);
            }
        }
    }

    fn test_connection(&mut self, ctx: &egui::Context) {
        if let Err(e) = self.db.validate() {
            self.conn_status = Status::Err(e);
            return;
        }
        let url = self.db.url();
        let password = self.db.password.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<String, String> {
                let mut conn = rpt_db_postgres::PostgresConn::connect(&url)
                    .map_err(|e| connection_error(&e.to_string()))?;
                conn.ping().map_err(|e| e.to_string())?;
                let version = conn.server_version().unwrap_or_else(|| "?".into());
                Ok(format!("Connected — PostgreSQL {version}"))
            })();
            let _ = tx.send(result.map_err(|e| redact(&e, &password)));
            ctx.request_repaint();
        });
        self.conn_rx = Some(rx);
        self.conn_started = Some(Instant::now());
        self.conn_status = Status::Busy("Connecting…".into());
    }

    fn generate(&mut self, ctx: &egui::Context) {
        match self.prepare() {
            Ok(job) => self.start(job, ctx),
            Err(e) => self.run_status = Status::Err(e),
        }
    }

    /// Validate the form and build the export job.
    fn prepare(&self) -> Result<RenderJob, String> {
        let report = self
            .report
            .as_ref()
            .ok_or("Choose a report (.rpt) first.")?;
        let db_url = if self.use_saved_data {
            if !report.has_saved_data {
                return Err("This report has no saved data; connect to a database instead.".into());
            }
            None
        } else {
            self.db.validate()?;
            Some(self.db.url())
        };
        if !self.want_pdf && !self.want_xlsx {
            return Err("Tick PDF, Excel, or both.".into());
        }
        let dir = self.out_dir.as_ref().ok_or("Choose an output folder.")?;
        if !dir.is_dir() {
            return Err(format!(
                "The output folder {} does not exist.",
                dir.display()
            ));
        }
        let pdf = self
            .want_pdf
            .then(|| output_path(dir, &self.pdf_name, "pdf"))
            .transpose()?;
        let xlsx = self
            .want_xlsx
            .then(|| output_path(dir, &self.xlsx_name, "xlsx"))
            .transpose()?;
        if pdf.is_some() && pdf == xlsx {
            return Err("The PDF and Excel files need different names.".into());
        }
        let existing: Vec<String> = [&pdf, &xlsx]
            .into_iter()
            .flatten()
            .filter(|p| p.exists())
            .map(|p| {
                p.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        if !existing.is_empty() {
            let answer = rfd::MessageDialog::new()
                .set_title("Replace existing files?")
                .set_description(format!(
                    "{} already exist(s) in the output folder. Replace?",
                    existing.join(" and ")
                ))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if answer != rfd::MessageDialogResult::Yes {
                return Err("Export cancelled; nothing was overwritten.".into());
            }
        }
        let mut params = Vec::new();
        for p in &report.params {
            if p.range {
                continue; // not enterable here; the report's own range value is used
            }
            params.extend(p.pairs());
        }
        let locale = self.locale.trim();
        Ok(RenderJob {
            report: report.path.clone(),
            db_url,
            params,
            pdf,
            xlsx,
            locale: (!locale.is_empty()).then(|| locale.to_string()),
        })
    }

    fn start(&mut self, job: RenderJob, ctx: &egui::Context) {
        let renderer = match job::renderer_path() {
            Ok(r) => r,
            Err(e) => {
                self.run_status = Status::Err(e);
                return;
            }
        };
        let mut cmd = job::command(&renderer, &job);
        let outputs: Vec<PathBuf> = [job.pdf.clone(), job.xlsx.clone()]
            .into_iter()
            .flatten()
            .collect();
        self.last_outputs = outputs.clone();
        let password = self.db.password.clone();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let ctx = ctx.clone();
        // Drop the job (and the URL in it) here; the child's environment holds the only copy.
        drop(job);

        std::thread::spawn(move || {
            let send = |m: Msg| {
                let _ = tx.send(m);
                ctx.request_repaint();
            };
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    send(Msg::Done(Err(format!("Could not start the renderer: {e}"))));
                    return;
                }
            };
            // Read the renderer's log on its own thread so the wait loop below can react to Cancel.
            let reader = child.stderr.take().map(|stderr| {
                let tx = tx.clone();
                let ctx = ctx.clone();
                let password = password.clone();
                std::thread::spawn(move || {
                    let mut lines = Vec::new();
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        let line = redact(&job::strip_ansi(&line), &password);
                        let _ = tx.send(Msg::Line(line.clone()));
                        ctx.request_repaint();
                        lines.push(line);
                    }
                    lines
                })
            });
            let status = loop {
                if cancel_worker.load(Ordering::Relaxed) {
                    let _ = child.kill();
                }
                match child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                    Err(e) => break Err(e),
                }
            };
            let lines = reader.and_then(|r| r.join().ok()).unwrap_or_default();
            let result = match status {
                Err(e) => Err(format!("Lost track of the renderer: {e}")),
                // A run that completed before Cancel took effect keeps its files.
                Ok(s) if !s.success() && cancel_worker.load(Ordering::Relaxed) => {
                    for p in &outputs {
                        // A killed render may leave a partial file behind.
                        let _ = std::fs::remove_file(p);
                    }
                    Err("Export cancelled.".into())
                }
                Ok(s) if s.success() => {
                    let written: Vec<String> = outputs
                        .iter()
                        .filter_map(|p| {
                            let size = std::fs::metadata(p).ok()?.len();
                            Some(format!(
                                "{} ({})",
                                p.file_name()?.to_string_lossy(),
                                human_size(size)
                            ))
                        })
                        .collect();
                    if written.len() == outputs.len() {
                        Ok(format!("Saved {}", written.join(" and ")))
                    } else {
                        Err("The renderer finished but an output file is missing.".into())
                    }
                }
                Ok(s) => Err(failure_summary(&lines, s.code())),
            };
            send(Msg::Done(result));
        });

        self.log.clear();
        self.running = Some(Running { rx, cancel });
        self.run_status = Status::Busy("Starting…".into());
    }

    /// Drain the background channels.
    fn poll(&mut self) {
        if let Some(rx) = &self.conn_rx {
            match rx.try_recv() {
                Ok(Ok(msg)) => {
                    self.conn_status = Status::Ok(msg);
                    self.conn_rx = None;
                }
                Ok(Err(msg)) => {
                    self.conn_status = Status::Err(msg);
                    self.conn_rx = None;
                }
                Err(TryRecvError::Empty) => {
                    // connect_timeout bounds the connect itself; this bounds everything after it.
                    if self
                        .conn_started
                        .is_some_and(|t| t.elapsed() > CONN_TEST_LIMIT)
                    {
                        self.conn_status = Status::Err(
                            "No answer from the server — check the host, port and firewall.".into(),
                        );
                        self.conn_rx = None;
                    }
                }
                Err(TryRecvError::Disconnected) => self.conn_rx = None,
            }
        }
        let mut finished = false;
        if let Some(run) = &self.running {
            loop {
                match run.rx.try_recv() {
                    Ok(Msg::Line(line)) => {
                        if let Some(progress) = progress_text(&line) {
                            self.run_status = Status::Busy(progress);
                        }
                        self.log.push(line);
                    }
                    Ok(Msg::Done(result)) => {
                        self.run_status = match result {
                            Ok(m) => Status::Ok(m),
                            Err(m) => Status::Err(m),
                        };
                        finished = true;
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished = true;
                        break;
                    }
                }
            }
        }
        if finished {
            self.running = None;
        }
    }

    // ---- layout ----------------------------------------------------------------------------------

    fn report_section(&mut self, ui: &mut egui::Ui) {
        ui.heading("1. Report");
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.busy(), egui::Button::new("Choose .rpt file…"))
                .clicked()
            {
                self.choose_report();
            }
            if let Some(r) = &self.report {
                ui.label(r.path.file_name().unwrap_or_default().to_string_lossy());
            } else {
                ui.weak("No report chosen");
            }
        });
        if let Some(r) = &self.report {
            if !r.title.is_empty() {
                ui.label(format!("Title: {}", r.title));
            }
            if let Some(w) = &r.decode_warning {
                ui.colored_label(egui::Color32::from_rgb(170, 110, 0), format!("⚠ {w}"));
            }
        }
        self.report_status.show(ui);
    }

    fn database_section(&mut self, ui: &mut egui::Ui) {
        ui.heading("2. PostgreSQL connection");
        let has_saved = self.report.as_ref().is_some_and(|r| r.has_saved_data);
        if has_saved {
            ui.checkbox(
                &mut self.use_saved_data,
                "Use the data saved in the report instead of a database",
            );
        } else {
            self.use_saved_data = false;
        }
        ui.add_enabled_ui(!self.use_saved_data && !self.busy(), |ui| {
            egui::Grid::new("db")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Host");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.db.host)
                            .hint_text("localhost or db.example.com")
                            .desired_width(320.0),
                    );
                    ui.end_row();
                    ui.label("Port");
                    ui.add(egui::TextEdit::singleline(&mut self.db.port).desired_width(80.0));
                    ui.end_row();
                    ui.label("Database");
                    ui.add(egui::TextEdit::singleline(&mut self.db.database).desired_width(320.0));
                    ui.end_row();
                    ui.label("Username");
                    ui.add(egui::TextEdit::singleline(&mut self.db.user).desired_width(320.0));
                    ui.end_row();
                    ui.label("Password");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.db.password)
                            .password(true)
                            .desired_width(320.0),
                    );
                    ui.end_row();
                    self.encryption_row(ui);
                });
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(self.conn_rx.is_none(), egui::Button::new("Test connection"))
                    .clicked()
                {
                    let ctx = ui.ctx().clone();
                    self.test_connection(&ctx);
                }
                self.conn_status.show(ui);
            });
            let encrypted = self.db.ssl_mode() != "disable";
            ui.weak(if encrypted {
                "The password is kept in memory only and never saved. The connection is encrypted."
            } else {
                "The password is kept in memory only and never saved. The connection is NOT \
                 encrypted: use it only for this computer or a trusted network."
            });
        });
    }

    /// The encryption menu and, for verified connections, the optional CA certificate file.
    fn encryption_row(&mut self, ui: &mut egui::Ui) {
        ui.label("Encryption");
        ui.vertical(|ui| {
            egui::ComboBox::from_id_salt("encryption")
                .selected_text(self.db.encryption.label())
                .width(320.0)
                .show_ui(ui, |ui| {
                    for choice in Encryption::ALL {
                        ui.selectable_value(&mut self.db.encryption, choice, choice.label());
                    }
                });
            if self.db.ssl_mode() == "verify-full" {
                ui.horizontal(|ui| {
                    let shown = if self.db.ca_file.is_empty() {
                        "this computer's trusted authorities".to_string()
                    } else {
                        self.db.ca_file.clone()
                    };
                    ui.weak(format!("Trusted CA: {shown}"));
                    if ui.small_button("Choose CA file…").clicked() {
                        if let Some(f) = rfd::FileDialog::new()
                            .add_filter("CA certificate (PEM)", &["pem", "crt", "cer"])
                            .pick_file()
                        {
                            self.db.ca_file = f.display().to_string();
                        }
                    }
                    if !self.db.ca_file.is_empty() && ui.small_button("Clear").clicked() {
                        self.db.ca_file.clear();
                    }
                });
            }
        });
        ui.end_row();
    }

    fn parameters_section(&mut self, ui: &mut egui::Ui) {
        ui.heading("3. Parameters");
        let busy = self.busy();
        let Some(report) = self.report.as_mut() else {
            ui.weak("Choose a report to see its parameters.");
            return;
        };
        if report.params.is_empty() {
            ui.weak("This report has no parameters.");
            return;
        }
        ui.weak("Leave a field blank to use the report's own value (shown greyed).");
        ui.add_enabled_ui(!busy, |ui| {
            egui::Grid::new("params")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .striped(true)
                .show(ui, |ui| {
                    for p in &mut report.params {
                        ui.vertical(|ui| {
                            ui.strong(&p.name);
                            let mut note = p.type_label().to_string();
                            if p.multi {
                                note.push_str(", several values");
                            }
                            if p.optional {
                                note.push_str(", optional");
                            }
                            ui.weak(note);
                        });
                        ui.vertical(|ui| {
                            if let Some(prompt) = &p.prompt {
                                ui.label(prompt);
                            }
                            if p.range {
                                ui.weak(format!(
                                    "Range parameter: not editable here; the report's value is \
                                     used ({}).",
                                    p.default_display
                                ));
                            } else {
                                let mut hint = p.default_display.clone();
                                if hint.is_empty() {
                                    hint = p.format_hint().to_string();
                                }
                                let edit = if p.multi {
                                    egui::TextEdit::multiline(&mut p.value).desired_rows(2)
                                } else {
                                    egui::TextEdit::singleline(&mut p.value)
                                };
                                ui.add(edit.hint_text(hint).desired_width(360.0));
                                let mut help = p.format_hint().to_string();
                                if p.multi {
                                    help = format!("one value per line {help}").trim().to_string();
                                }
                                if !help.is_empty() {
                                    ui.weak(help);
                                }
                                if p.needs_value() {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(170, 110, 0),
                                        "No value and no stored default: the report may return \
                                         no rows.",
                                    );
                                }
                            }
                        });
                        ui.end_row();
                    }
                });
        });
    }

    fn output_section(&mut self, ui: &mut egui::Ui) {
        ui.heading("4. Output");
        ui.add_enabled_ui(!self.busy(), |ui| {
            ui.horizontal(|ui| {
                if ui.button("Choose folder…").clicked() {
                    let mut dialog = rfd::FileDialog::new().set_title("Save exports to");
                    if let Some(dir) = &self.out_dir {
                        dialog = dialog.set_directory(dir);
                    }
                    if let Some(dir) = dialog.pick_folder() {
                        self.out_dir = Some(dir);
                    }
                }
                match &self.out_dir {
                    Some(d) => ui.label(d.display().to_string()),
                    None => ui.weak("No folder chosen"),
                };
            });
            egui::Grid::new("out")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.checkbox(&mut self.want_pdf, "PDF");
                    ui.add_enabled(
                        self.want_pdf,
                        egui::TextEdit::singleline(&mut self.pdf_name).desired_width(320.0),
                    );
                    ui.end_row();
                    ui.checkbox(&mut self.want_xlsx, "Excel");
                    ui.add_enabled(
                        self.want_xlsx,
                        egui::TextEdit::singleline(&mut self.xlsx_name).desired_width(320.0),
                    );
                    ui.end_row();
                    ui.label("Locale");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.locale)
                            .hint_text("blank = system (e.g. en-US, en-GB, de-DE)")
                            .desired_width(320.0),
                    );
                    ui.end_row();
                });
        });
    }

    fn run_section(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let can_run = !self.busy() && self.report.is_some();
            if ui
                .add_enabled(
                    can_run,
                    egui::Button::new(egui::RichText::new("Generate").strong())
                        .min_size(egui::vec2(120.0, 30.0)),
                )
                .clicked()
            {
                let ctx = ui.ctx().clone();
                self.generate(&ctx);
            }
            if let Some(run) = &self.running {
                if ui.button("Cancel").clicked() {
                    run.cancel.store(true, Ordering::Relaxed);
                }
            }
            let done_ok = matches!(self.run_status, Status::Ok(_));
            if done_ok && ui.button("Show in folder").clicked() {
                if let Some(dir) = &self.out_dir {
                    reveal(dir, self.last_outputs.first());
                }
            }
        });
        self.run_status.show(ui);
        if !self.log.is_empty() {
            egui::CollapsingHeader::new("Details")
                .default_open(matches!(self.run_status, Status::Err(_)))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(180.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for line in &self.log {
                                ui.monospace(line);
                            }
                        });
                });
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll();
        if self.busy() || self.conn_rx.is_some() {
            // Keep the spinner turning while waiting on a background thread.
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                self.report_section(ui);
                ui.separator();
                self.database_section(ui);
                ui.separator();
                self.parameters_section(ui);
                ui.separator();
                self.output_section(ui);
                ui.separator();
                self.run_section(ui);
                ui.add_space(8.0);
                ui.weak(
                    "rpt-rs is an independent renderer, not SAP Crystal Reports; some report \
                     features may render differently.",
                );
            });
        });
    }
}

// ---- helpers -------------------------------------------------------------------------------------

/// `dir/name`, with `ext` added when the name has a different or no extension.
fn output_path(dir: &Path, name: &str, ext: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(format!(
            "Enter a file name for the {} file.",
            ext.to_uppercase()
        ));
    }
    if name.contains(['/', '\\']) {
        return Err(format!("\"{name}\" must be a file name, not a path."));
    }
    // Characters Windows refuses in file names, and ':' which Finder shows as '/'.
    if name.contains(['<', '>', ':', '"', '|', '?', '*']) || name.chars().any(char::is_control) {
        return Err(format!(
            "\"{name}\" contains a character not allowed in file names (< > : \" | ? *)."
        ));
    }
    let mut path = dir.join(name);
    let has_ext = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext));
    if !has_ext {
        path = dir.join(format!("{name}.{ext}"));
    }
    Ok(path)
}

/// A connection error with a hint for the common causes.
fn connection_error(raw: &str) -> String {
    let lower = raw.to_lowercase();
    let hint = if lower.contains("password") || lower.contains("authentication") {
        " — check the user name and password."
    } else if lower.contains("does not exist") {
        " — check the database name."
    } else if lower.contains("timed out") || lower.contains("timeout") {
        " — the server did not answer; check the host, port and firewall."
    } else if lower.contains("refused") {
        " — nothing is listening there; check the host and port, and that PostgreSQL is running."
    } else if lower.contains("does not support tls") {
        " — this server has encryption switched off. Ask its administrator to enable SSL, or set \
         Encryption to \"Off\" if the network is trusted."
    } else if lower.contains("certificate") || lower.contains("unknownissuer") {
        " — the server's certificate could not be verified. If it uses a private certificate \
         authority, choose its CA file; otherwise use \"Encrypted, certificate not checked\"."
    } else if lower.contains("no encryption") || lower.contains("ssl off") {
        " — the server only accepts encrypted connections; choose an encrypted setting."
    } else {
        ""
    };
    format!("Connection failed: {raw}{hint}")
}

/// A short progress line from a renderer log line, for the status bar.
fn progress_text(line: &str) -> Option<String> {
    let l = line.to_lowercase();
    if l.contains("connecting to postgresql") {
        Some("Connecting to the database…".into())
    } else if l.contains("healthcheck ok") {
        Some("Fetching rows…".into())
    } else if l.contains("rows") && l.contains("fetched") {
        Some("Laying out pages…".into())
    } else if l.contains("wrote") && l.contains("(pdf") {
        Some("PDF saved; writing Excel…".into())
    } else if l.contains("rendering") {
        Some("Rendering…".into())
    } else {
        None
    }
}

/// The message for a failed export: the renderer's error lines, or its exit code.
fn failure_summary(lines: &[String], code: Option<i32>) -> String {
    let errors: Vec<&str> = lines
        .iter()
        .map(String::as_str)
        .filter(|l| l.trim_start().starts_with("ERROR"))
        .map(|l| l.trim_start().trim_start_matches("ERROR").trim())
        .collect();
    if errors.is_empty() {
        format!(
            "The export failed (renderer exit code {}). See Details.",
            code.map_or_else(|| "?".into(), |c| c.to_string())
        )
    } else {
        format!("The export failed: {}", errors.join(" "))
    }
}

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / f64::from(1u32 << 20)),
        b if b >= 1 << 10 => format!("{:.0} KB", b as f64 / 1024.0),
        b => format!("{b} bytes"),
    }
}

/// Open the output folder in Finder / Explorer, selecting the first output where supported.
fn reveal(dir: &Path, file: Option<&PathBuf>) {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        match file.filter(|f| f.exists()) {
            Some(f) => cmd.arg("-R").arg(f),
            None => cmd.arg(dir),
        };
        let _ = cmd.spawn();
    }
    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new("explorer");
        match file.filter(|f| f.exists()) {
            Some(f) => cmd.arg(format!("/select,{}", f.display())),
            None => cmd.arg(dir),
        };
        let _ = cmd.spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_names_get_their_extension_and_stay_in_the_folder() {
        let dir = Path::new("out");
        assert_eq!(output_path(dir, "r", "pdf").unwrap(), dir.join("r.pdf"));
        assert_eq!(output_path(dir, "r.PDF", "pdf").unwrap(), dir.join("r.PDF"));
        assert_eq!(
            output_path(dir, "r.v2", "xlsx").unwrap(),
            dir.join("r.v2.xlsx")
        );
        assert!(output_path(dir, "../x", "pdf").is_err());
        assert!(output_path(dir, " ", "pdf").is_err());
    }

    #[test]
    fn multi_value_parameters_send_one_pair_per_line_and_blanks_send_none() {
        let mut p = ParamInput {
            name: "Region".into(),
            prompt: None,
            kind: Vk::StringParameter,
            multi: true,
            range: false,
            optional: false,
            default_display: String::new(),
            value: "West\n\n East \n".into(),
        };
        assert_eq!(
            p.pairs(),
            vec![
                ("Region".into(), "West".into()),
                ("Region".into(), "East".into())
            ]
        );
        p.multi = false;
        p.value = "  ".into();
        assert!(p.pairs().is_empty(), "blank = the report's own value");
    }

    #[test]
    fn a_failure_shows_the_renderers_error_lines() {
        let lines = vec![
            "INFO   render  rendering".to_string(),
            "ERROR  entry   database error: password authentication failed".to_string(),
        ];
        let msg = failure_summary(&lines, Some(1));
        assert!(msg.contains("password authentication failed"), "{msg}");
        assert!(failure_summary(&[], Some(2)).contains("exit code 2"));
    }

    #[test]
    fn connection_errors_carry_a_hint() {
        assert!(connection_error("password authentication failed for user").contains("password"));
        assert!(connection_error("Connection refused (os error 61)").contains("listening"));
    }

    #[test]
    fn the_committed_fixture_lists_its_parameters() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/reports/benbrahim777/China Orders, Grouped.rpt");
        if !path.is_file() {
            eprintln!("skipping: fixture not present");
            return;
        }
        let loaded = load_report(&path).expect("loads");
        assert!(loaded.has_saved_data, "the saved-data option is offered");
        assert!(loaded.params.iter().all(|p| !p.name.is_empty()));
    }
}
