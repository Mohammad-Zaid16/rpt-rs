//! SQL Command (command table) preparation for the PostgreSQL live-DB path.
//!
//! A Crystal SQL Command is author-written SQL in which report parameters appear as `{?Name}`
//! placeholders. Crystal substitutes them textually before sending the command to the driver; this
//! renderer instead turns each placeholder into a PostgreSQL positional parameter (`$1`, `$2`, …) and
//! carries the value separately ([`BoundParam`]), so a user-supplied value is **never** spliced into
//! the SQL text.
//!
//! Only the [`Dialect::Postgres`](crate::Dialect::Postgres) path uses this module. SQLite / MySQL
//! command text is still emitted verbatim, exactly as before.
//!
//! ## Placeholder rules
//!
//! - `{?Name}` outside any string literal, quoted identifier, comment or dollar-quoted body becomes
//!   `$n`. A name used more than once reuses the same `$n`.
//! - A string literal that is *exactly* one placeholder (`'{?Name}'`, the common Crystal idiom for a
//!   string parameter) becomes `$n` too — the bound value is the whole literal's content, so this is
//!   equivalent and safe.
//! - Anything else cannot be bound safely and is left verbatim and reported in
//!   [`SqlQuery::command_param_errors`](crate::SqlQuery::command_param_errors) (the driver refuses to
//!   run such a query): a placeholder with no supplied value, a multi-value or range value, a
//!   placeholder embedded in a literal with other text (`'%{?Name}%'`), or a command that already
//!   uses its own `$n` positional parameters.
//!
//! ## The `CALL` rule
//!
//! PostgreSQL cannot use `CALL` as a row source: `FROM (CALL f(…)) AS x` is **always** a syntax
//! error, and a set-returning function is queried as `SELECT * FROM f(…)`. When — and only when —
//! the entire command is a single call statement, i.e. it matches
//!
//! ```text
//! [ { ] CALL <name>[.<name>…] ( <args> ) [ } ] [ ; … ]
//! ```
//!
//! (case-insensitive keyword; the optional braces are the ODBC `{call …}` escape; `<name>` parts are
//! bare or double-quoted identifiers; nothing but whitespace/semicolons follows the closing paren),
//! it is rewritten to `SELECT * FROM <name>(<args>)` — the same translation psqlODBC applies to the
//! ODBC `{call …}` escape. Because the original form can never execute in PostgreSQL, the rewrite
//! only ever turns a guaranteed failure into a query; if `<name>` is a *procedure* rather than a
//! set-returning function, PostgreSQL reports that explicitly. Any other command text is untouched.

use crate::Value;
use rpt_data::normalize_param_name;
use std::collections::HashMap;

/// One positional parameter of a generated query: `$i` (1-based) is `SqlQuery::binds[i - 1]`.
#[derive(Debug, Clone, PartialEq)]
pub struct BoundParam {
    /// The report parameter name as written in the placeholder (`pCoID` for `{?pCoID}`).
    pub name: String,
    /// The value to bind. [`Value::Null`] binds SQL `NULL`.
    pub value: Value,
}

/// Accumulates the positional binds across every command table of one query, so numbering is
/// global and deterministic (FROM/JOIN placement order).
#[derive(Debug, Default)]
pub(crate) struct CommandBinder {
    /// Normalized parameter name → value, from the caller's parameter list.
    values: HashMap<String, Value>,
    /// Normalized parameter name → its 1-based placeholder number, once bound.
    index_by_name: HashMap<String, usize>,
    pub(crate) binds: Vec<BoundParam>,
    pub(crate) errors: Vec<String>,
    pub(crate) adaptations: Vec<String>,
}

impl CommandBinder {
    pub(crate) fn new(params: &[(String, Value)]) -> CommandBinder {
        CommandBinder {
            values: params
                .iter()
                .map(|(k, v)| (normalize_param_name(k), v.clone()))
                .collect(),
            ..Default::default()
        }
    }

    /// Prepare one command table's SQL for PostgreSQL: apply the `CALL` rule, then bind its
    /// placeholders. `alias` is only used in the human-readable notes.
    pub(crate) fn prepare(&mut self, alias: &str, command: &str) -> String {
        let sql = match adapt_call_for_postgres(command) {
            Some(rewritten) => {
                self.adaptations.push(format!(
                    "command table {alias:?}: `CALL …` rewritten to `SELECT * FROM …` \
                     (PostgreSQL cannot use CALL as a row source)"
                ));
                rewritten
            }
            None => command.to_string(),
        };
        self.bind_placeholders(alias, &sql)
    }

    /// The `$n` for parameter `name`, binding it on first use. `None` (and an error recorded) when
    /// the name has no value or its value cannot be bound to a single placeholder.
    ///
    /// `bare` is true for a placeholder written outside any string literal. Crystal pastes a value
    /// into the command text, so at a bare placeholder a string value that is itself one complete
    /// SQL string literal — `'%'`, which a report stores precisely so the pasted text is valid SQL —
    /// means that literal's contents, and the contents are what is bound. Inside `'{?Name}'` the
    /// quotes are the command's own, so the value binds as stored.
    fn placeholder(&mut self, alias: &str, name: &str, bare: bool) -> Option<String> {
        let name_key = normalize_param_name(name);
        let value = match self.values.get(&name_key) {
            None => {
                self.errors.push(format!(
                    "command table {alias:?}: {{?{name}}} has no value (the report does not \
                     declare it and none was supplied)"
                ));
                return None;
            }
            // A multi-value parameter collapsed to one element binds that element.
            Some(Value::Array(items)) if items.len() == 1 => items[0].clone(),
            Some(v @ (Value::Array(_) | Value::Range { .. })) => {
                let kind = if matches!(v, Value::Array(_)) {
                    "multi-value"
                } else {
                    "range"
                };
                self.errors.push(format!(
                    "command table {alias:?}: {{?{name}}} is a {kind} parameter, which cannot be \
                     bound to a single SQL Command placeholder"
                ));
                return None;
            }
            Some(v) => v.clone(),
        };
        let (value, key) = match bare.then(|| sql_literal_contents(&value)).flatten() {
            // Its own slot: the same parameter may also sit inside quotes, binding the stored text.
            Some(contents) => (Value::Str(contents), format!("{name_key}\0bare")),
            None => (value, name_key),
        };
        if let Some(i) = self.index_by_name.get(&key) {
            return Some(format!("${i}"));
        }
        self.binds.push(BoundParam {
            name: name.to_string(),
            value,
        });
        let i = self.binds.len();
        self.index_by_name.insert(key, i);
        Some(format!("${i}"))
    }

    /// Replace every bindable `{?Name}` in `sql` with its `$n` (see the module docs for the rules).
    fn bind_placeholders(&mut self, alias: &str, sql: &str) -> String {
        let b = sql.as_bytes();
        let mut out = String::with_capacity(sql.len());
        let mut copied = 0; // bytes of `sql` already flushed to `out`
        let mut i = 0;
        let mut positional_reported = false;
        while i < b.len() {
            // Quoted text / comments: skip as one token, except a literal that is exactly one
            // placeholder, which becomes the placeholder.
            if let Some(end) = skip_token(b, i) {
                if b[i] == b'\'' {
                    let lit = &sql[i..end];
                    if let Some(name) = sole_placeholder_literal(lit) {
                        if let Some(ph) = self.placeholder(alias, name, false) {
                            out.push_str(&sql[copied..i]);
                            out.push_str(&ph);
                            copied = end;
                        }
                    } else if lit.contains("{?") {
                        self.errors.push(format!(
                            "command table {alias:?}: a parameter inside the string literal {lit} \
                             cannot be bound safely; write the literal as exactly '{{?Name}}' or \
                             use the parameter outside the quotes"
                        ));
                    }
                }
                i = end;
                continue;
            }
            match b[i] {
                b'{' if b.get(i + 1) == Some(&b'?') => {
                    if let Some(close) = placeholder_end(b, i) {
                        let name = &sql[i + 2..close];
                        if let Some(ph) = self.placeholder(alias, name, true) {
                            out.push_str(&sql[copied..i]);
                            out.push_str(&ph);
                            copied = close + 1;
                        }
                        i = close + 1;
                        continue;
                    }
                }
                // The command's own `$n` would collide with our numbering.
                b'$' if b.get(i + 1).is_some_and(u8::is_ascii_digit)
                    && !prev_is_ident(b, i)
                    && !positional_reported =>
                {
                    positional_reported = true;
                    self.errors.push(format!(
                        "command table {alias:?}: the command already uses positional \
                         parameters ($1, $2, …), which cannot be combined with {{?Name}} binding"
                    ));
                }
                _ => {}
            }
            i += 1;
        }
        out.push_str(&sql[copied..]);
        out
    }
}

/// The index of the `}` closing a `{?Name}` placeholder starting at `start`, if it is well formed
/// (non-empty name on one line).
fn placeholder_end(b: &[u8], start: usize) -> Option<usize> {
    let mut j = start + 2;
    while j < b.len() {
        match b[j] {
            b'}' => return (j > start + 2).then_some(j),
            b'\n' | b'\r' | b'{' => return None,
            _ => j += 1,
        }
    }
    None
}

/// The text inside a string value that is exactly one standard SQL string literal: `'%'` → `%`,
/// `'O''Brien'` → `O'Brien`. Anything else — no quotes, text outside them, an unescaped quote
/// inside, a non-string value — is `None` and binds unchanged.
fn sql_literal_contents(value: &Value) -> Option<String> {
    let Value::Str(s) = value else {
        return None;
    };
    let inner = s.strip_prefix('\'')?.strip_suffix('\'')?;
    // Every quote inside must be a doubled (escaped) one, or the text is more than one literal.
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\'' && chars.next() != Some('\'') {
            return None;
        }
    }
    Some(inner.replace("''", "'"))
}

/// `'{?Name}'` → `Some("Name")`; any other literal → `None`.
fn sole_placeholder_literal(lit: &str) -> Option<&str> {
    let inner = lit.strip_prefix('\'')?.strip_suffix('\'')?;
    let name = inner.strip_prefix("{?")?.strip_suffix('}')?;
    (!name.is_empty() && !name.contains(['{', '}', '\'', '\n', '\r'])).then_some(name)
}

/// Whether the byte before `i` continues an identifier (so `x$1` is not a positional parameter).
fn prev_is_ident(b: &[u8], i: usize) -> bool {
    i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] >= 0x80)
}

/// If a quoted string, quoted identifier, comment or dollar-quoted body starts at `i`, the index just
/// past its end (or the end of input when unterminated). `None` when `i` starts none of these.
///
/// All delimiters are ASCII, so every returned index is a UTF-8 character boundary.
fn skip_token(b: &[u8], i: usize) -> Option<usize> {
    match b[i] {
        b'\'' => {
            // An `E'…'` string honours backslash escapes; a standard string only doubles `''`.
            let escape_string = i > 0
                && matches!(b[i - 1], b'E' | b'e')
                && !(i > 1 && (b[i - 2].is_ascii_alphanumeric() || b[i - 2] == b'_'));
            let mut j = i + 1;
            while j < b.len() {
                match b[j] {
                    b'\\' if escape_string => j += 2,
                    b'\'' if b.get(j + 1) == Some(&b'\'') => j += 2,
                    b'\'' => return Some(j + 1),
                    _ => j += 1,
                }
            }
            Some(b.len())
        }
        b'"' => {
            let mut j = i + 1;
            while j < b.len() {
                match b[j] {
                    b'"' if b.get(j + 1) == Some(&b'"') => j += 2,
                    b'"' => return Some(j + 1),
                    _ => j += 1,
                }
            }
            Some(b.len())
        }
        b'-' if b.get(i + 1) == Some(&b'-') => {
            let mut j = i + 2;
            while j < b.len() && b[j] != b'\n' {
                j += 1;
            }
            Some(j)
        }
        b'/' if b.get(i + 1) == Some(&b'*') => {
            // PostgreSQL block comments nest.
            let mut depth = 1;
            let mut j = i + 2;
            while j < b.len() && depth > 0 {
                if b[j] == b'/' && b.get(j + 1) == Some(&b'*') {
                    depth += 1;
                    j += 2;
                } else if b[j] == b'*' && b.get(j + 1) == Some(&b'/') {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            Some(j)
        }
        b'$' if !prev_is_ident(b, i) => {
            // `$tag$ … $tag$` (tag empty or an identifier not starting with a digit).
            let mut j = i + 1;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_' || b[j] >= 0x80) {
                j += 1;
            }
            if j >= b.len() || b[j] != b'$' || b.get(i + 1).is_some_and(u8::is_ascii_digit) {
                return None;
            }
            let tag = &b[i..=j];
            let body = j + 1;
            Some(
                b[body..]
                    .windows(tag.len())
                    .position(|w| w == tag)
                    .map_or(b.len(), |p| body + p + tag.len()),
            )
        }
        _ => None,
    }
}

/// Apply the documented `CALL` rule (see the module docs): `Some(SELECT * FROM name(args))` when
/// the whole command is a single `CALL name(args)` statement, else `None` (left untouched).
pub(crate) fn adapt_call_for_postgres(command: &str) -> Option<String> {
    let mut s = command.trim();
    while let Some(rest) = s.strip_suffix(';') {
        s = rest.trim_end();
    }
    // The ODBC `{call …}` escape.
    if let Some(inner) = s.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
        if strip_keyword(inner.trim(), "call").is_some() {
            s = inner.trim();
        }
    }
    let rest = strip_keyword(s, "call")?.trim_start();
    let name_len = routine_name_len(rest)?;
    let (name, after) = rest.split_at(name_len);
    let after = after.trim_start();
    if !after.starts_with('(') {
        return None;
    }
    let close = matching_paren(after.as_bytes())?;
    if !after[close + 1..].trim().is_empty() {
        return None;
    }
    Some(format!("SELECT * FROM {name}{}", &after[..=close]))
}

/// `s` without a leading case-insensitive `kw` that is followed by whitespace.
fn strip_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let head = s.get(..kw.len())?;
    let rest = &s[kw.len()..];
    (head.eq_ignore_ascii_case(kw) && rest.starts_with(|c: char| c.is_whitespace())).then_some(rest)
}

/// Length of a (possibly schema-qualified) routine name at the start of `s`: bare identifiers
/// (`[A-Za-z_][A-Za-z0-9_$]*`) or double-quoted identifiers, joined by `.`.
fn routine_name_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    loop {
        match b.get(i)? {
            b'"' => i = skip_token(b, i).filter(|&e| e <= b.len() && b[e - 1] == b'"')?,
            c if c.is_ascii_alphabetic() || *c == b'_' => {
                i += 1;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$')
                {
                    i += 1;
                }
            }
            _ => return None,
        }
        if b.get(i) == Some(&b'.') {
            i += 1;
        } else {
            return Some(i);
        }
    }
}

/// The index of the `)` matching the `(` at `b[0]`, skipping quoted text and comments.
fn matching_paren(b: &[u8]) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = 0;
    while i < b.len() {
        if let Some(end) = skip_token(b, i) {
            i = end;
            continue;
        }
        match b[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpt_formula::eval::Date;

    fn binder(params: &[(&str, Value)]) -> CommandBinder {
        let owned: Vec<(String, Value)> = params
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect();
        CommandBinder::new(&owned)
    }

    #[test]
    fn call_rule_rewrites_a_whole_call_statement() {
        let cmd = "call sp_rpt_acc_journal({?pCoID}, {?pFromDate})";
        assert_eq!(
            adapt_call_for_postgres(cmd).as_deref(),
            Some("SELECT * FROM sp_rpt_acc_journal({?pCoID}, {?pFromDate})")
        );
        // Case, surrounding whitespace, trailing semicolons, the ODBC escape and qualified/quoted
        // names are all accepted.
        assert_eq!(
            adapt_call_for_postgres("  CALL public.\"My Fn\"( 1 , ')' ) ;; ").as_deref(),
            Some("SELECT * FROM public.\"My Fn\"( 1 , ')' )")
        );
        assert_eq!(
            adapt_call_for_postgres("{call f(1)}").as_deref(),
            Some("SELECT * FROM f(1)")
        );
    }

    #[test]
    fn call_rule_leaves_everything_else_alone() {
        for cmd in [
            "SELECT * FROM f(1)",
            "call f(1); SELECT 2", // more than one statement
            "call f(1) AS x",      // trailing text
            "call f",              // no argument list
            "callf(1)",            // not the keyword
            "SELECT 'call f(1)'",  // only inside a literal
            "call f(1",            // unbalanced
            "{? = call f(1)}",     // ODBC return-value escape
        ] {
            assert_eq!(adapt_call_for_postgres(cmd), None, "{cmd}");
        }
    }

    #[test]
    fn placeholders_become_positional_and_reuse_numbers() {
        let mut b = binder(&[("pA", Value::Number(1.0)), ("pB", Value::Str("x".into()))]);
        let sql = b.prepare(
            "Command",
            "SELECT * FROM t WHERE a = {?pA} AND b = {?pB} OR a2 = {?PA}",
        );
        assert_eq!(sql, "SELECT * FROM t WHERE a = $1 AND b = $2 OR a2 = $1");
        assert_eq!(b.binds.len(), 2);
        assert_eq!(b.binds[0].value, Value::Number(1.0));
        assert!(b.errors.is_empty());
    }

    #[test]
    fn string_values_with_quotes_never_reach_the_sql_text() {
        let evil = "O'Brien'); DROP TABLE x; --";
        let mut b = binder(&[("pName", Value::Str(evil.into()))]);
        let sql = b.prepare(
            "Command",
            "SELECT * FROM t WHERE n = '{?pName}' OR m = {?pName}",
        );
        assert_eq!(sql, "SELECT * FROM t WHERE n = $1 OR m = $1");
        assert!(!sql.contains("Brien"));
        assert_eq!(b.binds[0].value, Value::Str(evil.into()));
    }

    /// A report whose command pastes a parameter bare — `call f({?pStatus})` — stores the value as a
    /// SQL literal (`'%'`) so Crystal's pasted text is valid SQL. Bound as a parameter, the value is
    /// the literal's contents; binding the quotes too matched nothing and emptied the report.
    #[test]
    fn a_stored_sql_literal_at_a_bare_placeholder_binds_its_contents() {
        let mut b = binder(&[
            ("pStatus", Value::Str("'%'".into())),
            ("pName", Value::Str("'O''Brien'".into())),
            ("pEmpty", Value::Str("''".into())),
        ]);
        let sql = b.prepare("Command", "call f({?pStatus}, {?pName}, {?pEmpty})");
        assert_eq!(sql, "SELECT * FROM f($1, $2, $3)");
        assert_eq!(b.binds[0].value, Value::Str("%".into()));
        assert_eq!(b.binds[1].value, Value::Str("O'Brien".into()));
        assert_eq!(b.binds[2].value, Value::Str(String::new()));
        assert!(b.errors.is_empty(), "{:?}", b.errors);
    }

    #[test]
    fn values_that_are_not_one_sql_literal_bind_unchanged() {
        let mut b = binder(&[
            ("plain", Value::Str("%".into())),
            ("two", Value::Str("'a' || 'b'".into())),
            ("unescaped", Value::Str("'it's'".into())),
            ("half", Value::Str("'open".into())),
            ("num", Value::Number(1.0)),
        ]);
        b.prepare(
            "Command",
            "SELECT {?plain}, {?two}, {?unescaped}, {?half}, {?num}",
        );
        let bound: Vec<&Value> = b.binds.iter().map(|p| &p.value).collect();
        assert_eq!(
            bound,
            [
                &Value::Str("%".into()),
                &Value::Str("'a' || 'b'".into()),
                &Value::Str("'it's'".into()),
                &Value::Str("'open".into()),
                &Value::Number(1.0),
            ]
        );
    }

    #[test]
    fn inside_quotes_the_value_binds_as_stored_in_its_own_slot() {
        // `'{?p}'`: the quotes are the command's own, so Crystal would produce `''%''` — the stored
        // text is the value. The bare use of the same parameter gets a separate, unquoted bind.
        let mut b = binder(&[("p", Value::Str("'%'".into()))]);
        let sql = b.prepare(
            "Command",
            "SELECT * FROM t WHERE a = '{?p}' OR b LIKE {?p} OR c = '{?p}'",
        );
        assert_eq!(sql, "SELECT * FROM t WHERE a = $1 OR b LIKE $2 OR c = $1");
        assert_eq!(b.binds[0].value, Value::Str("'%'".into()));
        assert_eq!(b.binds[1].value, Value::Str("%".into()));
    }

    #[test]
    fn a_single_element_multi_value_literal_is_unquoted_too() {
        let mut b = binder(&[("p", Value::Array(vec![Value::Str("'%'".into())]))]);
        b.prepare("Command", "call f({?p})");
        assert_eq!(b.binds[0].value, Value::Str("%".into()));
    }

    #[test]
    fn placeholders_in_comments_identifiers_and_mixed_literals_are_not_bound() {
        let mut b = binder(&[("p", Value::Number(1.0))]);
        let cmd =
            "SELECT \"{?p}\" -- {?p}\n /* {?p} /* nested */ {?p} */ FROM t WHERE $$ {?p} $$ = x";
        assert_eq!(b.prepare("C", cmd), cmd);
        assert!(b.binds.is_empty());
        assert!(b.errors.is_empty());

        // Embedded in a literal with other text: refused, not spliced.
        let mut b = binder(&[("p", Value::Str("a".into()))]);
        let cmd = "SELECT * FROM t WHERE n LIKE '%{?p}%'";
        assert_eq!(b.prepare("C", cmd), cmd);
        assert_eq!(b.errors.len(), 1, "{:?}", b.errors);
    }

    #[test]
    fn missing_and_null_parameters() {
        // A declared parameter with no default binds NULL (the CLI supplies Value::Null)…
        let mut b = binder(&[("pNull", Value::Null)]);
        assert_eq!(b.prepare("C", "SELECT f({?pNull})"), "SELECT f($1)");
        assert_eq!(b.binds[0].value, Value::Null);
        // …while a name with no entry at all is left verbatim and reported.
        let mut b = binder(&[]);
        assert_eq!(
            b.prepare("C", "SELECT f({?pMissing})"),
            "SELECT f({?pMissing})"
        );
        assert_eq!(b.errors.len(), 1);
        assert!(b.errors[0].contains("pMissing"));
    }

    #[test]
    fn multi_value_and_range_parameters_are_refused() {
        let date = Value::Date(Date::new(2026, 1, 1));
        let mut b = binder(&[
            ("one", Value::Array(vec![date.clone()])),
            ("many", Value::Array(vec![date.clone(), date.clone()])),
        ]);
        assert_eq!(
            b.prepare("C", "SELECT f({?one}, {?many})"),
            "SELECT f($1, {?many})"
        );
        assert_eq!(b.binds[0].value, date);
        assert_eq!(b.errors.len(), 1);
    }

    #[test]
    fn existing_positional_parameters_are_reported() {
        let mut b = binder(&[("p", Value::Number(1.0))]);
        b.prepare("C", "SELECT f($1, {?p})");
        assert_eq!(b.errors.len(), 1, "{:?}", b.errors);
        // `x$1` is an identifier, and `'$1'` a literal — neither is a positional parameter.
        let mut b = binder(&[]);
        b.prepare("C", "SELECT x$1, '$1' FROM t");
        assert!(b.errors.is_empty(), "{:?}", b.errors);
    }

    #[test]
    fn escape_strings_honour_backslashes() {
        let mut b = binder(&[("p", Value::Number(1.0))]);
        // The `\'` does not end the E-string, so the placeholder inside it is not bound.
        let cmd = r"SELECT E'it\'s {?p}' , {?p}";
        assert_eq!(b.prepare("C", cmd), r"SELECT E'it\'s {?p}' , $1");
    }
}
