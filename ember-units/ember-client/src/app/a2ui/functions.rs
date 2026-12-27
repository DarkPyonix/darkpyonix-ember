//! The client functions of the A2UI v1.0 basic catalog, run on arguments that are already
//! resolved: `required`, `regex`, `length`, `numeric`, `email`, `formatString`,
//! `formatNumber`, `formatCurrency`, `formatDate`, `pluralize`, `openUrl`, `and`, `or`, `not`,
//! and the system function `@index`.
//!
//! The validation functions return a validation result, `{"valid": true}` or
//! `{"valid": false}`. Wherever a boolean is wanted, [`coerce_bool`] turns any value into one
//! by the protocol's coercion table.

use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use regex_syntax::hir::{Class, ClassUnicode, ClassUnicodeRange, Hir, HirKind};
use serde_json::{Map, Value, json};

use super::{A2uiError, pointer};

/// The longest `regex` pattern, in code points.
pub const MAX_PATTERN_CHARS: usize = 256;
/// The longest value `regex` tests, in code points. A longer one is invalid, not an error.
pub const MAX_REGEX_VALUE_CHARS: usize = 4096;

/// Where a function runs: the surface's data model, and the item path when a template is
/// being drawn.
#[derive(Clone, Copy, Debug)]
pub struct Scope<'a> {
    pub data: &'a Value,
    pub base: Option<&'a str>,
}

impl Scope<'_> {
    fn lookup(&self, path: &str) -> Value {
        pointer::get(self.data, &pointer::join(self.base, path)).cloned().unwrap_or(Value::Null)
    }
}

/// Run a function with no data model and no template item.
pub fn call(name: &str, args: &Value) -> Result<Value, A2uiError> {
    call_in(name, args, Scope { data: &Value::Null, base: None })
}

/// Run a function in `scope`. `openUrl` is refused here: it runs only from a press, through
/// [`open_url_target`].
pub fn call_in(name: &str, args: &Value, scope: Scope<'_>) -> Result<Value, A2uiError> {
    let value = args.get("value").unwrap_or(&Value::Null);
    match name {
        "required" => Ok(valid(required(value))),
        "regex" => regex_check(value, args).map(valid),
        "length" => length(value, args).map(valid),
        "numeric" => numeric(value, args).map(valid),
        "email" => Ok(valid(value.as_str().is_some_and(is_email))),
        "formatString" => format_string(&text_of(value), scope).map(Value::String),
        "formatNumber" => format_number(value, args).map(Value::String),
        "formatCurrency" => format_currency(value, args).map(Value::String),
        "formatDate" => format_date(value, args).map(Value::String),
        "pluralize" => pluralize(value, args),
        "openUrl" => Err(A2uiError::new(
            "openUrl runs only when the person presses something, not while a surface is drawn",
        )),
        "and" => bools(args, "and").map(|list| Value::Bool(list.iter().all(|b| *b))),
        "or" => bools(args, "or").map(|list| Value::Bool(list.iter().any(|b| *b))),
        "not" => Ok(Value::Bool(!coerce_bool(value))),
        "@index" => index(args, scope),
        other => Err(A2uiError::new(format!("unknown client function \"{other}\""))),
    }
}

/// The URL an `openUrl` call opens, from its resolved arguments. Only absolute `http` and
/// `https` URLs are opened, so a surface cannot run script or reach local files.
pub fn open_url_target(args: &Value) -> Result<String, A2uiError> {
    let url = args
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| A2uiError::new("openUrl needs a string \"url\""))?;
    let scheme = url.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    match scheme.as_deref() {
        Some("http" | "https") => Ok(url.to_string()),
        _ => Err(A2uiError::new(format!("openUrl opens only http and https URLs, not \"{url}\""))),
    }
}

/// A value as a boolean: a validation result gives its `valid`, `"true"` and `"false"` in any
/// letter case give themselves, a number is true unless it is zero, and every other string,
/// `null`, list and object is false.
pub fn coerce_bool(value: &Value) -> bool {
    match value {
        Value::Bool(b) => *b,
        Value::Object(obj) => obj.get("valid").and_then(Value::as_bool).unwrap_or(false),
        Value::String(s) => s.eq_ignore_ascii_case("true"),
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::Null | Value::Array(_) => false,
    }
}

/// A value as text: a string as it is, `null` as nothing, anything else as JSON.
pub fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn valid(ok: bool) -> Value {
    json!({ "valid": ok })
}

fn required(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(list) => !list.is_empty(),
        _ => true,
    }
}

/// `^[^\s@]+@[^\s@]+\.[^\s@]+$`, the pattern the catalog names.
fn is_email(s: &str) -> bool {
    if s.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.contains('@')
        && domain.char_indices().any(|(i, c)| c == '.' && i > 0 && i + 1 < domain.len())
}

fn bound(args: &Value, key: &str) -> Result<Option<f64>, A2uiError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .map(Some)
            .ok_or_else(|| A2uiError::new(format!("\"{key}\" is not a number"))),
    }
}

fn bounds(args: &Value, name: &str) -> Result<(Option<f64>, Option<f64>), A2uiError> {
    let (min, max) = (bound(args, "min")?, bound(args, "max")?);
    if min.is_none() && max.is_none() {
        return Err(A2uiError::new(format!("{name} needs \"min\" or \"max\"")));
    }
    Ok((min, max))
}

fn within(n: f64, min: Option<f64>, max: Option<f64>) -> bool {
    min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m)
}

fn length(value: &Value, args: &Value) -> Result<bool, A2uiError> {
    let (min, max) = bounds(args, "length")?;
    Ok(within(text_of(value).chars().count() as f64, min, max))
}

fn numeric(value: &Value, args: &Value) -> Result<bool, A2uiError> {
    let (min, max) = bounds(args, "numeric")?;
    Ok(number_of(value).is_some_and(|n| within(n, min, max)))
}

fn number_of(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn bools(args: &Value, name: &str) -> Result<Vec<bool>, A2uiError> {
    match args.get("values").and_then(Value::as_array) {
        Some(list) if list.len() >= 2 => Ok(list.iter().map(coerce_bool).collect()),
        _ => Err(A2uiError::new(format!("{name} needs \"values\", a list of two or more"))),
    }
}

fn index(args: &Value, scope: Scope<'_>) -> Result<Value, A2uiError> {
    let index = scope
        .base
        .and_then(|base| base.rsplit('/').next())
        .and_then(|last| last.parse::<i64>().ok())
        .ok_or_else(|| A2uiError::new("@index runs only inside a list template"))?;
    let offset = args.get("offset").and_then(Value::as_i64).unwrap_or(0);
    Ok(Value::from(index + offset))
}

// regex: the A2UI dialect, a portable subset of ECMAScript patterns.

fn regex_check(value: &Value, args: &Value) -> Result<bool, A2uiError> {
    let pattern = args
        .get("pattern")
        .and_then(Value::as_str)
        .ok_or_else(|| A2uiError::new("regex needs a string \"pattern\""))?;
    if value.is_null() {
        return Ok(false);
    }
    let text = text_of(value);
    if text.chars().count() > MAX_REGEX_VALUE_CHARS {
        return Ok(false);
    }
    Ok(compile_dialect(pattern)?.is_match(&text))
}

fn dialect_error(pattern: &str, why: &str) -> A2uiError {
    A2uiError::new(format!("regex pattern \"{pattern}\": {why}"))
}

/// Compile an A2UI dialect pattern: check its length and the constructs the dialect leaves
/// out, give `\d`, `\w`, `\b` and `.` their ECMAScript meaning, and refuse a pattern that
/// could backtrack catastrophically in an engine that backtracks.
pub fn compile_dialect(pattern: &str) -> Result<regex::Regex, A2uiError> {
    if pattern.chars().count() > MAX_PATTERN_CHARS {
        return Err(dialect_error(pattern, "longer than 256 characters"));
    }
    let translated = translate(pattern)?;
    let hir = regex_syntax::parse(&translated).map_err(|e| dialect_error(pattern, &e.to_string()))?;
    check_backtracking(&hir).map_err(|why| dialect_error(pattern, why))?;
    regex::Regex::new(&translated).map_err(|e| dialect_error(pattern, &e.to_string()))
}

const DOT: &str = "[^\\n\\r\\x{2028}\\x{2029}]";

fn translate(pattern: &str) -> Result<String, A2uiError> {
    let fail = |why: &str| Err(dialect_error(pattern, why));
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut in_class = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '\\' => {
                let Some(&next) = chars.get(i) else {
                    return fail("ends with a lone backslash");
                };
                i += 1;
                match next {
                    '1'..='9' | 'k' => return fail("backreferences are not allowed"),
                    'p' | 'P' => return fail("Unicode property escapes are not allowed"),
                    'c' => return fail("\\c escapes are not allowed"),
                    '0' if chars.get(i).is_some_and(char::is_ascii_digit) => {
                        return fail("octal escapes are not allowed");
                    }
                    '0' => out.push_str("\\x00"),
                    'd' if in_class => out.push_str("0-9"),
                    'd' => out.push_str("[0-9]"),
                    'D' => out.push_str("[^0-9]"),
                    'w' if in_class => out.push_str("0-9A-Za-z_"),
                    'w' => out.push_str("[0-9A-Za-z_]"),
                    'W' => out.push_str("[^0-9A-Za-z_]"),
                    'b' if in_class => out.push_str("\\x08"),
                    'b' => out.push_str("(?-u:\\b)"),
                    'B' => out.push_str("(?-u:\\B)"),
                    '/' => out.push('/'),
                    'f' | 'n' | 'r' | 't' | 'v' | 's' | 'S' | 'x' | 'u' => {
                        out.push('\\');
                        out.push(next);
                    }
                    other if "^$\\.*+?()[]{}|-".contains(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    other => return fail(&format!("\\{other} is not an escape the dialect knows")),
                }
            }
            '[' if in_class => out.push_str("\\["),
            '[' => {
                in_class = true;
                out.push('[');
                if chars.get(i) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
                if chars.get(i) == Some(&']') {
                    return fail("empty character classes are not allowed");
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            '&' | '~' if in_class => {
                out.push('\\');
                out.push(c);
            }
            '.' if !in_class => out.push_str(DOT),
            '(' if !in_class && chars.get(i) == Some(&'?') => match chars.get(i + 1) {
                Some(':') => {
                    out.push_str("(?:");
                    i += 2;
                }
                Some('=' | '!') => return fail("lookahead is not supported by this client"),
                Some('<') => return fail("lookbehind and named groups are not allowed"),
                _ => return fail("inline flags are not allowed"),
            },
            other => out.push(other),
        }
    }
    if in_class {
        return fail("a character class is not closed");
    }
    Ok(out)
}

/// The safety rules of the dialect: no unbounded repetition inside a repetition that can run
/// more than once, no unbounded repetition of an alternation whose branches can start with
/// the same character, and no two adjacent unbounded repetitions that can match the same
/// character.
fn check_backtracking(hir: &Hir) -> Result<(), &'static str> {
    match hir.kind() {
        HirKind::Repetition(rep) => {
            if rep.max.is_none_or(|max| max > 1) && contains_unbounded(&rep.sub) {
                return Err("a repeated part holds an unbounded repetition");
            }
            if rep.max.is_none()
                && let HirKind::Alternation(branches) = unwrap_captures(&rep.sub).kind()
            {
                let firsts: Vec<ClassUnicode> = branches.iter().map(first_chars).collect();
                for (i, a) in firsts.iter().enumerate() {
                    if firsts[i + 1..].iter().any(|b| overlap(a, b)) {
                        return Err("a repeated alternation has branches that start alike");
                    }
                }
            }
        }
        HirKind::Concat(items) => {
            for (i, item) in items.iter().enumerate() {
                let Some(atom) = unbounded_atom(item) else { continue };
                for next in &items[i + 1..] {
                    if let Some(other) = unbounded_atom(next) {
                        if overlap(&all_chars(atom), &all_chars(other)) {
                            return Err("two adjacent unbounded repetitions match the same text");
                        }
                        break;
                    }
                    if next.properties().minimum_len() != Some(0) {
                        break;
                    }
                }
            }
        }
        _ => {}
    }
    hir.kind().subs().iter().try_for_each(check_backtracking)
}

fn unwrap_captures(hir: &Hir) -> &Hir {
    match hir.kind() {
        HirKind::Capture(capture) => unwrap_captures(&capture.sub),
        _ => hir,
    }
}

fn contains_unbounded(hir: &Hir) -> bool {
    match hir.kind() {
        HirKind::Repetition(rep) if rep.max.is_none() => true,
        kind => kind.subs().iter().any(contains_unbounded),
    }
}

fn unbounded_atom(hir: &Hir) -> Option<&Hir> {
    match unwrap_captures(hir).kind() {
        HirKind::Repetition(rep) if rep.max.is_none() => Some(&rep.sub),
        _ => None,
    }
}

fn overlap(a: &ClassUnicode, b: &ClassUnicode) -> bool {
    let mut both = a.clone();
    both.intersect(b);
    !both.ranges().is_empty()
}

fn class_chars(class: &Class) -> ClassUnicode {
    match class {
        Class::Unicode(set) => set.clone(),
        Class::Bytes(set) => ClassUnicode::new(
            set.ranges()
                .iter()
                .map(|r| ClassUnicodeRange::new(char::from(r.start()), char::from(r.end()))),
        ),
    }
}

fn literal_chars(bytes: &[u8], first_only: bool) -> ClassUnicode {
    let text = String::from_utf8_lossy(bytes);
    let take = if first_only { 1 } else { usize::MAX };
    ClassUnicode::new(text.chars().take(take).map(|c| ClassUnicodeRange::new(c, c)))
}

/// Every character `hir` can match.
fn all_chars(hir: &Hir) -> ClassUnicode {
    match hir.kind() {
        HirKind::Literal(lit) => literal_chars(&lit.0, false),
        HirKind::Class(class) => class_chars(class),
        kind => {
            let mut set = ClassUnicode::empty();
            for sub in kind.subs() {
                set.union(&all_chars(sub));
            }
            set
        }
    }
}

/// The characters a match of `hir` can start with.
fn first_chars(hir: &Hir) -> ClassUnicode {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => ClassUnicode::empty(),
        HirKind::Literal(lit) => literal_chars(&lit.0, true),
        HirKind::Class(class) => class_chars(class),
        HirKind::Repetition(rep) => first_chars(&rep.sub),
        HirKind::Capture(capture) => first_chars(&capture.sub),
        HirKind::Concat(items) => {
            let mut set = ClassUnicode::empty();
            for item in items {
                set.union(&first_chars(item));
                if item.properties().minimum_len() != Some(0) {
                    break;
                }
            }
            set
        }
        HirKind::Alternation(branches) => {
            let mut set = ClassUnicode::empty();
            for branch in branches {
                set.union(&first_chars(branch));
            }
            set
        }
    }
}

// formatString: `${expression}` interpolation.

/// Interpolate `${...}` blocks in `template`. A block holds a data path (`/abs` or
/// `relative`), a quoted string, a number, `true`, `false`, `null`, or a function call with
/// named arguments (`formatDate(value: ${/when}, format: 'MM-dd')`). `\${` is a literal `${`.
pub fn format_string(template: &str, scope: Scope<'_>) -> Result<String, A2uiError> {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && chars.get(i + 1) == Some(&'$') && chars.get(i + 2) == Some(&'{') {
            out.push_str("${");
            i += 3;
            continue;
        }
        if chars[i] == '$' && chars.get(i + 1) == Some(&'{') {
            let mut parser = Expr { chars: &chars, at: i + 2, scope };
            let value = parser.expression()?;
            parser.expect('}')?;
            out.push_str(&text_of(&value));
            i = parser.at;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    Ok(out)
}

struct Expr<'a> {
    chars: &'a [char],
    at: usize,
    scope: Scope<'a>,
}

impl Expr<'_> {
    fn peek(&mut self) -> Option<char> {
        while self.chars.get(self.at).is_some_and(|c| c.is_whitespace()) {
            self.at += 1;
        }
        self.chars.get(self.at).copied()
    }

    fn expect(&mut self, want: char) -> Result<(), A2uiError> {
        if self.peek() == Some(want) {
            self.at += 1;
            Ok(())
        } else {
            Err(A2uiError::new(format!("formatString expected '{want}' at character {}", self.at)))
        }
    }

    fn expression(&mut self) -> Result<Value, A2uiError> {
        match self.peek() {
            None => Err(A2uiError::new("formatString has an unclosed ${")),
            Some('$') if self.chars.get(self.at + 1) == Some(&'{') => {
                self.at += 2;
                let value = self.expression()?;
                self.expect('}')?;
                Ok(value)
            }
            Some(quote @ ('\'' | '"')) => {
                self.at += 1;
                let mut text = String::new();
                loop {
                    let Some(&c) = self.chars.get(self.at) else {
                        return Err(A2uiError::new("formatString has an unclosed string"));
                    };
                    self.at += 1;
                    match c {
                        '\\' => {
                            if let Some(&escaped) = self.chars.get(self.at) {
                                text.push(escaped);
                                self.at += 1;
                            }
                        }
                        c if c == quote => break,
                        c => text.push(c),
                    }
                }
                Ok(Value::String(text))
            }
            Some(_) => {
                let start = self.at;
                while self
                    .chars
                    .get(self.at)
                    .is_some_and(|c| !c.is_whitespace() && !"{}(),:'\"".contains(*c))
                {
                    self.at += 1;
                }
                let word: String = self.chars[start..self.at].iter().collect();
                if word.is_empty() {
                    return Err(A2uiError::new(format!(
                        "formatString has an empty expression at character {start}"
                    )));
                }
                if self.peek() == Some('(') {
                    self.at += 1;
                    return self.call(&word);
                }
                Ok(match word.as_str() {
                    "true" => Value::Bool(true),
                    "false" => Value::Bool(false),
                    "null" => Value::Null,
                    _ => match word.parse::<f64>() {
                        Ok(_) if word.starts_with(|c: char| c == '-' || c.is_ascii_digit()) => {
                            serde_json::from_str(&word).unwrap_or(Value::Null)
                        }
                        _ => self.scope.lookup(&word),
                    },
                })
            }
        }
    }

    fn call(&mut self, name: &str) -> Result<Value, A2uiError> {
        let mut args = Map::new();
        if self.peek() == Some(')') {
            self.at += 1;
        } else {
            loop {
                self.peek();
                let start = self.at;
                while self.chars.get(self.at).is_some_and(|c| c.is_alphanumeric() || *c == '_') {
                    self.at += 1;
                }
                let key: String = self.chars[start..self.at].iter().collect();
                if key.is_empty() {
                    return Err(A2uiError::new(format!(
                        "formatString: the arguments of {name} must be named"
                    )));
                }
                self.expect(':')?;
                let value = self.expression()?;
                args.insert(key, value);
                match self.peek() {
                    Some(',') => self.at += 1,
                    Some(')') => {
                        self.at += 1;
                        break;
                    }
                    _ => return Err(A2uiError::new(format!("formatString: {name}( is not closed"))),
                }
            }
        }
        call_in(name, &Value::Object(args), self.scope)
    }
}

// Number, currency, date and plural formatting.

fn digits_arg(args: &Value) -> Option<usize> {
    args.get("decimals").and_then(Value::as_f64).map(|d| d.clamp(0.0, 20.0) as usize)
}

fn grouping_arg(args: &Value) -> bool {
    args.get("grouping").is_none_or(|g| g.is_null() || coerce_bool(g))
}

/// `n` with `decimals` fraction digits (up to three, trailing zeros dropped, when `None`) and
/// thousands separators when `grouping`.
fn decimal_text(n: f64, decimals: Option<usize>, grouping: bool) -> String {
    let mut text = match decimals {
        Some(d) => format!("{:.*}", d, n.abs()),
        None => {
            let t = format!("{:.3}", n.abs());
            t.trim_end_matches('0').trim_end_matches('.').to_string()
        }
    };
    if grouping {
        let (int, frac) = match text.split_once('.') {
            Some((int, frac)) => (int.to_string(), format!(".{frac}")),
            None => (text.clone(), String::new()),
        };
        let mut grouped = String::new();
        for (i, c) in int.chars().enumerate() {
            if i > 0 && (int.len() - i).is_multiple_of(3) {
                grouped.push(',');
            }
            grouped.push(c);
        }
        text = grouped + &frac;
    }
    let zero = text.chars().all(|c| matches!(c, '0' | '.' | ','));
    if n.is_sign_negative() && !zero { format!("-{text}") } else { text }
}

fn number_arg(value: &Value, name: &str) -> Result<f64, A2uiError> {
    number_of(value).ok_or_else(|| A2uiError::new(format!("{name} needs a number \"value\"")))
}

fn format_number(value: &Value, args: &Value) -> Result<String, A2uiError> {
    let n = number_arg(value, "formatNumber")?;
    Ok(decimal_text(n, digits_arg(args), grouping_arg(args)))
}

/// The symbol and minor-unit digits of an ISO 4217 code, as English formatting shows them.
fn currency_style(code: &str) -> (Option<&'static str>, usize) {
    match code {
        "USD" => (Some("$"), 2),
        "EUR" => (Some("€"), 2),
        "GBP" => (Some("£"), 2),
        "JPY" => (Some("¥"), 0),
        "KRW" => (Some("₩"), 0),
        "CNY" => (Some("CN¥"), 2),
        "INR" => (Some("₹"), 2),
        "CAD" => (Some("CA$"), 2),
        "AUD" => (Some("A$"), 2),
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => (None, 3),
        "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "KMF" | "PYG" | "RWF" | "UGX" | "UYI" | "VND"
        | "VUV" | "XAF" | "XOF" | "XPF" => (None, 0),
        _ => (None, 2),
    }
}

fn format_currency(value: &Value, args: &Value) -> Result<String, A2uiError> {
    let n = number_arg(value, "formatCurrency")?;
    let code = args
        .get("currency")
        .and_then(Value::as_str)
        .filter(|c| c.len() == 3 && c.chars().all(|c| c.is_ascii_alphabetic()))
        .ok_or_else(|| A2uiError::new("formatCurrency needs a three-letter \"currency\" code"))?
        .to_ascii_uppercase();
    let (symbol, minor) = currency_style(&code);
    let amount = decimal_text(n.abs(), Some(digits_arg(args).unwrap_or(minor)), grouping_arg(args));
    let sign = if n < 0.0 && amount.chars().any(|c| matches!(c, '1'..='9')) { "-" } else { "" };
    Ok(match symbol {
        Some(symbol) => format!("{sign}{symbol}{amount}"),
        None => format!("{sign}{code}\u{a0}{amount}"),
    })
}

/// The date `value` names: an RFC 3339 instant or epoch milliseconds, shown in the device's
/// zone, or a date or date-time without a zone, shown as written.
fn date_of(value: &Value) -> Option<NaiveDateTime> {
    match value {
        Value::Number(n) => {
            let ms = n.as_i64().or_else(|| n.as_f64().map(|f| f as i64))?;
            let utc = chrono::DateTime::from_timestamp_millis(ms)?;
            Some(utc.with_timezone(&chrono::Local).naive_local())
        }
        Value::String(s) => {
            let s = s.trim();
            if let Ok(instant) = chrono::DateTime::parse_from_rfc3339(s) {
                return Some(instant.with_timezone(&chrono::Local).naive_local());
            }
            ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M"]
                .iter()
                .find_map(|f| NaiveDateTime::parse_from_str(s, f).ok())
                .or_else(|| {
                    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0))
                })
        }
        _ => None,
    }
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] =
    ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

fn padded(n: u32, width: usize) -> String {
    format!("{n:0width$}")
}

fn format_date(value: &Value, args: &Value) -> Result<String, A2uiError> {
    let when = date_of(value)
        .ok_or_else(|| A2uiError::new(format!("formatDate cannot read {value} as a date")))?;
    let pattern = args
        .get("format")
        .and_then(Value::as_str)
        .ok_or_else(|| A2uiError::new("formatDate needs a string \"format\""))?;
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                out.push('\'');
                i += 2;
                continue;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        out.push('\'');
                        i += 2;
                        continue;
                    }
                    break;
                }
                out.push(chars[i]);
                i += 1;
            }
            i += 1;
            continue;
        }
        if !c.is_ascii_alphabetic() {
            out.push(c);
            i += 1;
            continue;
        }
        let run = chars[i..].iter().take_while(|&&x| x == c).count();
        i += run;
        let hour12 = match when.hour() % 12 {
            0 => 12,
            h => h,
        };
        let month = when.month0() as usize;
        let weekday = when.weekday().num_days_from_monday() as usize;
        let piece = match (c, run) {
            ('y', 2) => padded(when.year().rem_euclid(100) as u32, 2),
            ('y', n) => format!("{:0n$}", when.year()),
            ('M', 1) => when.month().to_string(),
            ('M', 2) => padded(when.month(), 2),
            ('M', 3) => MONTHS[month][..3].to_string(),
            ('M', _) => MONTHS[month].to_string(),
            ('d', 1) => when.day().to_string(),
            ('d', _) => padded(when.day(), 2),
            ('E', 1..=3) => WEEKDAYS[weekday][..3].to_string(),
            ('E', _) => WEEKDAYS[weekday].to_string(),
            ('h', 1) => hour12.to_string(),
            ('h', _) => padded(hour12, 2),
            ('H', 1) => when.hour().to_string(),
            ('H', _) => padded(when.hour(), 2),
            ('m', 1) => when.minute().to_string(),
            ('m', _) => padded(when.minute(), 2),
            ('s', 1) => when.second().to_string(),
            ('s', _) => padded(when.second(), 2),
            ('S', n) => {
                let nanos = format!("{:09}", when.nanosecond() % 1_000_000_000);
                nanos[..n.min(9)].to_string()
            }
            ('a', _) => (if when.hour() < 12 { "AM" } else { "PM" }).to_string(),
            (other, _) => {
                return Err(A2uiError::new(format!(
                    "formatDate does not know the pattern letter '{other}'"
                )));
            }
        };
        out.push_str(&piece);
    }
    Ok(out)
}

/// English plural rules: `one` for exactly 1, `other` for everything else. A category the
/// arguments leave out falls back to `other`.
fn pluralize(value: &Value, args: &Value) -> Result<Value, A2uiError> {
    let n = number_arg(value, "pluralize")?;
    let category = if n == 1.0 { "one" } else { "other" };
    args.get(category)
        .filter(|v| !v.is_null())
        .or_else(|| args.get("other").filter(|v| !v.is_null()))
        .map(|v| Value::String(text_of(v)))
        .ok_or_else(|| A2uiError::new("pluralize needs an \"other\" string"))
}
