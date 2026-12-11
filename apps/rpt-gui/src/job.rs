//! One export run: the `rpt-render` invocation the GUI hands the work to.
//!
//! The GUI does not render anything itself. It runs the same `rpt-render` binary the command line
//! uses, bundled next to it, with `--db` (or `--saved`), `-o <pdf>`, `--xlsx <xlsx>` and one `-p` per
//! parameter. The connection URL travels only in the child's environment (`RPT_DB_URL`), never in its
//! arguments, so it is not visible in a process listing.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The renderer's file name on this platform.
pub const RENDERER_NAME: &str = if cfg!(windows) {
    "rpt-render.exe"
} else {
    "rpt-render"
};

/// Everything one export needs.
#[derive(Debug, Clone, Default)]
pub struct RenderJob {
    pub report: PathBuf,
    /// The live-database URL; `None` renders the report's saved data instead.
    pub db_url: Option<String>,
    /// `(name, value)` pairs; a multi-value parameter appears once per value.
    pub params: Vec<(String, String)>,
    pub pdf: Option<PathBuf>,
    pub xlsx: Option<PathBuf>,
    /// A locale tag such as `en-US`; `None` lets the renderer use the system's.
    pub locale: Option<String>,
}

/// Where the bundled renderer is: beside this executable (inside a macOS `.app` that is
/// `Contents/MacOS/`).
pub fn renderer_path() -> Result<PathBuf, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot locate this application: {e}"))?;
    let dir = exe
        .parent()
        .ok_or("cannot locate this application's folder")?;
    let path = dir.join(RENDERER_NAME);
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!(
            "The report renderer ({RENDERER_NAME}) is missing from {}. Reinstall the application.",
            dir.display()
        ))
    }
}

/// The command for `job`. Inherited database variables are removed so a stray `DATABASE_URL` or
/// `RPT_DB_URL_<SERVER>` in the launching environment cannot redirect the export.
pub fn command(renderer: &Path, job: &RenderJob) -> Command {
    let mut cmd = Command::new(renderer);
    cmd.arg(&job.report);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k == "DATABASE_URL" || k.starts_with("RPT_DB_URL") {
            cmd.env_remove(&key);
        }
    }
    match &job.db_url {
        Some(url) => {
            cmd.arg("--db").env("RPT_DB_URL", url);
        }
        None => {
            cmd.arg("--saved");
        }
    }
    if let Some(pdf) = &job.pdf {
        cmd.arg("-o").arg(pdf);
    }
    if let Some(xlsx) = &job.xlsx {
        cmd.arg("--xlsx").arg(xlsx);
    }
    for (name, value) in &job.params {
        cmd.arg("-p").arg(format!("{name}={value}"));
    }
    if let Some(locale) = &job.locale {
        cmd.arg("--locale").arg(locale);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        // No console window flashing up behind the app for the child process.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Strip terminal colour codes from a renderer log line.
pub fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // ESC [ ... final-byte
            for c2 in chars.by_ref() {
                if c2.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> RenderJob {
        RenderJob {
            report: PathBuf::from("/reports/r.rpt"),
            db_url: Some("postgres://u:topsecret@h:5432/d".into()),
            params: vec![
                ("Region".into(), "West".into()),
                ("Region".into(), "East".into()),
                ("AsOf".into(), "2026-01-31".into()),
            ],
            pdf: Some(PathBuf::from("/out/r.pdf")),
            xlsx: Some(PathBuf::from("/out/r.xlsx")),
            locale: None,
        }
    }

    fn args(cmd: &Command) -> Vec<String> {
        cmd.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_password_is_in_the_environment_and_never_in_the_arguments() {
        let cmd = command(Path::new("rpt-render"), &job());
        assert!(args(&cmd).iter().all(|a| !a.contains("topsecret")));
        let url = cmd
            .get_envs()
            .find(|(k, _)| *k == "RPT_DB_URL")
            .and_then(|(_, v)| v)
            .expect("RPT_DB_URL set for the child");
        assert!(url.to_string_lossy().contains("topsecret"));
    }

    #[test]
    fn both_outputs_and_every_parameter_value_are_passed() {
        let a = args(&command(Path::new("rpt-render"), &job()));
        let joined = a.join(" ");
        assert!(joined.contains("--db"));
        assert!(joined.contains("-o /out/r.pdf") || joined.contains("-o \\out\\r.pdf"));
        assert!(joined.contains("--xlsx"));
        assert_eq!(a.iter().filter(|x| *x == "-p").count(), 3);
        assert!(a.contains(&"Region=West".to_string()) && a.contains(&"Region=East".to_string()));
    }

    #[test]
    fn saved_data_mode_sets_no_url() {
        let mut j = job();
        j.db_url = None;
        let cmd = command(Path::new("rpt-render"), &j);
        assert!(args(&cmd).contains(&"--saved".to_string()));
        assert!(cmd
            .get_envs()
            .all(|(k, v)| k != "RPT_DB_URL" || v.is_none()));
    }

    #[test]
    fn colour_codes_are_stripped() {
        assert_eq!(strip_ansi("\u{1b}[31mERROR\u{1b}[0m boom"), "ERROR boom");
    }

    /// The command the Generate button builds, run against the real `rpt-render`: one invocation
    /// writes a PDF and an Excel workbook. Skips when the renderer has not been built into the same
    /// target folder (`cargo test --workspace` builds it) or the fixture is absent.
    #[test]
    fn the_generated_command_drives_the_real_renderer_to_both_outputs() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let report = root.join("tests/fixtures/reports/benbrahim777/China Orders, Grouped.rpt");
        // The test binary sits somewhere under target/<profile>/ (how deep depends on the cargo
        // version); the renderer is directly in target/<profile>/.
        let exe = std::env::current_exe().expect("test binary path");
        let renderer = exe
            .ancestors()
            .map(|dir| dir.join(RENDERER_NAME))
            .find(|candidate| candidate.is_file());
        let (Some(renderer), true) = (renderer, report.is_file()) else {
            eprintln!("skipping: rpt-render (not built) or the fixture is not available");
            return;
        };
        let dir = std::env::temp_dir().join(format!("rpt-gui-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let job = RenderJob {
            report,
            db_url: None, // saved data: no database needed in CI
            params: Vec::new(),
            pdf: Some(dir.join("out.pdf")),
            xlsx: Some(dir.join("out.xlsx")),
            locale: Some("en-US".into()),
        };
        let out = command(&renderer, &job).output().expect("renderer runs");
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{log}");
        assert!(std::fs::read(dir.join("out.pdf"))
            .unwrap()
            .starts_with(b"%PDF"));
        assert!(std::fs::read(dir.join("out.xlsx"))
            .unwrap()
            .starts_with(b"PK"));
        assert!(
            log.contains("(Excel,"),
            "the log reports the workbook: {log}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
