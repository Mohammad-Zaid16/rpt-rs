//! PostgreSQL connection settings → the connection URL `rpt-render --db` reads from `RPT_DB_URL`.
//!
//! The URL exists only in memory and in the renderer's environment: it is never written to disk, put
//! on a command line, or shown. [`redact`] scrubs the password out of any text the app does display.

/// How long a connect attempt may take before it fails, in seconds. Without it an unreachable host
/// blocks until the OS gives up, which in a GUI looks like a hang.
pub const CONNECT_TIMEOUT_SECS: u32 = 10;

/// What the user typed into the connection form.
#[derive(Debug, Clone, Default)]
pub struct DbSettings {
    pub host: String,
    pub port: String,
    pub database: String,
    pub user: String,
    pub password: String,
    /// Whether and how the connection is encrypted.
    pub encryption: Encryption,
    /// Optional PEM file of the certificate authority that signed the server's certificate (a
    /// private CA); empty means the public roots built into the app.
    pub ca_file: String,
}

impl DbSettings {
    /// The form's defaults: a local server on the standard port.
    pub fn new() -> DbSettings {
        DbSettings {
            host: "localhost".to_string(),
            port: "5432".to_string(),
            ..DbSettings::default()
        }
    }

    /// Check the form, naming the first problem in words a user can act on.
    pub fn validate(&self) -> Result<(), String> {
        let host = self.host.trim();
        if host.is_empty() {
            return Err(
                "Enter the database host (for example localhost or db.example.com).".into(),
            );
        }
        if host.contains(char::is_whitespace) || host.contains('/') || host.contains('@') {
            return Err(format!("\"{host}\" is not a valid host name."));
        }
        match self.port.trim().parse::<u16>() {
            Ok(p) if p > 0 => {}
            _ => {
                return Err(
                    "The port must be a number from 1 to 65535 (PostgreSQL uses 5432).".into(),
                )
            }
        }
        if self.database.trim().is_empty() {
            return Err("Enter the database name.".into());
        }
        if self.user.trim().is_empty() {
            return Err("Enter the user name.".into());
        }
        Ok(())
    }

    /// The `postgres://` URL for these settings. Every component is percent-encoded, so a password
    /// containing `@`, `:` or `/` cannot change where the URL points.
    pub fn url(&self) -> String {
        let host = self.host.trim();
        // A bare IPv6 literal needs brackets to be told apart from the port.
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        let auth = if self.password.is_empty() {
            pct(self.user.trim())
        } else {
            format!("{}:{}", pct(self.user.trim()), pct(&self.password))
        };
        format!(
            "postgres://{auth}@{host}:{}/{}?connect_timeout={CONNECT_TIMEOUT_SECS}",
            self.port.trim(),
            pct(self.database.trim()),
        ) + &self.tls_query()
    }

    /// Whether the host is this machine, where an unencrypted connection never leaves it.
    pub fn is_local(&self) -> bool {
        let host = self
            .host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']');
        matches!(
            host.to_ascii_lowercase().as_str(),
            "localhost" | "127.0.0.1" | "::1"
        )
    }

    /// The `sslmode` this form asks for, with [`Encryption::Auto`] resolved for the host.
    pub fn ssl_mode(&self) -> &'static str {
        match self.encryption {
            Encryption::Auto if self.is_local() => "disable",
            Encryption::Auto | Encryption::Verified => "verify-full",
            Encryption::Off => "disable",
            Encryption::Required => "require",
        }
    }

    fn tls_query(&self) -> String {
        let mode = self.ssl_mode();
        let mut q = format!("&sslmode={mode}");
        let ca = self.ca_file.trim();
        if mode == "verify-full" && !ca.is_empty() {
            q.push_str(&format!("&sslrootcert={}", pct(ca)));
        }
        q
    }
}

/// The encryption choice on the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Encryption {
    /// Off for a server on this machine, verified TLS for any other.
    #[default]
    Auto,
    /// No encryption.
    Off,
    /// Encrypted, server certificate not checked.
    Required,
    /// Encrypted, and the server's certificate must be valid for the host.
    Verified,
}

impl Encryption {
    /// Every choice, in menu order.
    pub const ALL: [Encryption; 4] = [
        Encryption::Auto,
        Encryption::Verified,
        Encryption::Required,
        Encryption::Off,
    ];

    /// The menu label.
    pub fn label(self) -> &'static str {
        match self {
            Encryption::Auto => "Automatic (off for this computer, verified otherwise)",
            Encryption::Off => "Off (trusted network only)",
            Encryption::Required => "Encrypted, certificate not checked",
            Encryption::Verified => "Encrypted and verified",
        }
    }
}

/// Percent-encode everything but RFC 3986 unreserved characters.
fn pct(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `text` with every occurrence of the password — raw and percent-encoded — replaced by `****`.
/// Applied to every message shown, so a driver or renderer error that echoes a connection string
/// cannot put the password on screen.
pub fn redact(text: &str, password: &str) -> String {
    if password.is_empty() {
        return text.to_string();
    }
    let mut out = text.replace(password, "****");
    let encoded = pct(password);
    if encoded != password {
        out = out.replace(&encoded, "****");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> DbSettings {
        DbSettings {
            host: "db.example.com".into(),
            port: "5433".into(),
            database: "sales".into(),
            user: "report".into(),
            password: "s3cret".into(),
            ..DbSettings::default()
        }
    }

    #[test]
    fn the_url_carries_every_field_and_a_connect_timeout() {
        assert_eq!(
            form().url(),
            "postgres://report:s3cret@db.example.com:5433/sales?connect_timeout=10&sslmode=verify-full"
        );
    }

    #[test]
    fn special_characters_cannot_change_where_the_url_points() {
        let mut f = form();
        f.password = "p@ss:w/rd?#%".into();
        f.user = "me@corp".into();
        let url = f.url();
        assert_eq!(
            url,
            "postgres://me%40corp:p%40ss%3Aw%2Frd%3F%23%25@db.example.com:5433/sales?connect_timeout=10&sslmode=verify-full"
        );
        assert_eq!(url.matches('@').count(), 1, "only the separator @ survives");
    }

    #[test]
    fn an_empty_password_and_an_ipv6_host_are_written_correctly() {
        let mut f = form();
        f.password.clear();
        f.host = "::1".into();
        assert_eq!(
            f.url(),
            "postgres://report@[::1]:5433/sales?connect_timeout=10&sslmode=disable"
        );
    }

    #[test]
    fn validation_names_the_missing_field() {
        let mut f = form();
        assert!(f.validate().is_ok());
        f.port = "99999".into();
        assert!(f.validate().unwrap_err().contains("port"));
        f = form();
        f.database = " ".into();
        assert!(f.validate().unwrap_err().contains("database"));
        f = form();
        f.host = "bad host".into();
        assert!(f.validate().is_err());
    }

    #[test]
    fn redaction_removes_the_raw_and_encoded_password() {
        let msg = "failed: postgres://u:p%40ss@h/db and also p@ss";
        let out = redact(msg, "p@ss");
        assert!(!out.contains("p@ss") && !out.contains("p%40ss"), "{out}");
        assert_eq!(redact("nothing secret", ""), "nothing secret");
    }

    #[test]
    fn encryption_defaults_to_off_locally_and_verified_elsewhere() {
        let mut f = form();
        assert_eq!(f.ssl_mode(), "verify-full");
        for host in ["localhost", "127.0.0.1", "::1", "[::1]", "LOCALHOST"] {
            f.host = host.into();
            assert_eq!(f.ssl_mode(), "disable", "{host}");
        }
        f.encryption = Encryption::Required;
        assert_eq!(f.ssl_mode(), "require");
        f.host = "db.example.com".into();
        f.encryption = Encryption::Off;
        assert_eq!(f.ssl_mode(), "disable");
    }

    #[test]
    fn a_ca_file_is_passed_only_when_certificates_are_verified() {
        let mut f = form();
        f.ca_file = "/Users/me/My CA.pem".into();
        assert!(
            f.url()
                .ends_with("&sslmode=verify-full&sslrootcert=%2FUsers%2Fme%2FMy%20CA.pem"),
            "{}",
            f.url()
        );
        f.encryption = Encryption::Required;
        assert!(!f.url().contains("sslrootcert"));
    }
}
