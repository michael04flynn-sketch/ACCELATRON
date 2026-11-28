//! Switches set in the config file. The `[settings]` table of `victory.toml`
//! holds `VICTORY_*` variables as a starter script would set them:
//!
//! ```toml
//! [settings]
//! VICTORY_THIN = 1
//! VICTORY_RENDER_SCALE = 0.75
//! VICTORY_CACHE_DIR = '%LOCALAPPDATA%\VIctory\cache-pareto'
//! ```
//!
//! [`apply`] puts them into the environment, where the switches are read,
//! before anything reads one; a variable the environment has already (set
//! by the shell, a starter or `setx`) keeps its value. [`Report::log`] then
//! names every switch in effect and where it came from, and warns of names
//! that are no switch (a typing error does nothing, silently) and of numbers
//! that do not read as the switch wants them (`0,75` for `0.75`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

/// Every `VICTORY_` name the sources read, one a line.
const KNOWN: &str = include_str!("switches.txt");

/// Where a switch's value came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Environment,
    File,
    /// The environment's value, over the file's (given here).
    EnvironmentOverFile(String),
}

#[derive(Debug, Default)]
pub struct Report {
    /// The config file read, if any.
    pub file: Option<PathBuf>,
    /// Every `VICTORY_*` variable in effect, by name: its value and source.
    pub settings: BTreeMap<String, (String, Source)>,
    pub warnings: Vec<String>,
}

/// Puts the config file's `[settings]` into the environment. Call first
/// thing in `main`, while no other thread runs (setting a variable races
/// with reading one elsewhere).
pub fn apply() -> Report {
    let environment: BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?.to_ascii_uppercase(), v.to_string_lossy().into_owned())))
        .filter(|(k, _)| k.starts_with("VICTORY_"))
        .collect();
    let mut warnings = Vec::new();
    let file = match crate::config::config_file() {
        Ok(file) => file,
        Err(e) => {
            warnings.push(format!("{e:#}"));
            None
        }
    };
    let table = match &file {
        Some(path) => match std::fs::read_to_string(path).map_err(anyhow::Error::from).and_then(|t| crate::config::file_settings(&t)) {
            Ok(table) => table,
            Err(e) => {
                warnings.push(format!("{}: not read: {e:#}", path.display()));
                toml::Table::new()
            }
        },
        None => toml::Table::new(),
    };
    let lookup = |name: &str| std::env::var(name).ok();
    let mut report = plan(&environment, &table, lookup);
    report.file = file;
    warnings.append(&mut report.warnings);
    report.warnings = warnings;
    for (name, (value, source)) in &report.settings {
        if *source == Source::File {
            // SAFETY: called while this is the only thread (see above).
            unsafe { std::env::set_var(name, value) };
        }
    }
    // RUST_LOG is the one other name the file may set (`VICTORY_LOG` comes first).
    if let Some(value) = table.get("RUST_LOG").and_then(|v| text(v, &lookup).ok())
        && std::env::var_os("RUST_LOG").is_none()
    {
        // SAFETY: as above.
        unsafe { std::env::set_var("RUST_LOG", value) };
    }
    report
}

/// What [`apply`] does, without doing it: the environment's `VICTORY_*`
/// variables (names upper case), the file's table, and how `%NAME%` reads.
fn plan(environment: &BTreeMap<String, String>, table: &toml::Table, lookup: impl Fn(&str) -> Option<String>) -> Report {
    let mut report = Report::default();
    for (name, value) in environment {
        report.settings.insert(name.clone(), (value.clone(), Source::Environment));
    }
    for (name, value) in table {
        if name == "RUST_LOG" {
            continue;
        }
        if !name.starts_with("VICTORY_") {
            report
                .warnings
                .push(format!("victory.toml: [settings] {name}: only VICTORY_ names (and RUST_LOG) go there; left out"));
            continue;
        }
        let value = match text(value, &lookup) {
            Ok(value) => value,
            Err(why) => {
                report.warnings.push(format!("victory.toml: [settings] {name}: {why}; left out"));
                continue;
            }
        };
        match report.settings.get_mut(&name.to_ascii_uppercase()) {
            Some((_, source)) => *source = Source::EnvironmentOverFile(value),
            None => {
                report.settings.insert(name.clone(), (value, Source::File));
            }
        }
    }
    let known: std::collections::HashSet<&str> = KNOWN.lines().filter(|l| !l.starts_with('#')).collect();
    for (name, (value, source)) in &report.settings {
        let from = match source {
            Source::File => "victory.toml",
            _ => "the environment",
        };
        if !known.contains(name.as_str()) {
            report.warnings.push(format!(
                "{name} (from {from}) is no switch of this build, so it does nothing: a typing error?"
            ));
        } else if let Some(why) = check(name, value) {
            report.warnings.push(format!("{name}={value} (from {from}): {why}"));
        }
    }
    report
}

/// A value of the file as the environment holds it: text as it is, with
/// `%NAME%` replaced by that variable; numbers as written; true and false as
/// 1 and 0.
fn text(value: &toml::Value, lookup: &impl Fn(&str) -> Option<String>) -> Result<String, &'static str> {
    match value {
        toml::Value::String(s) => Ok(expand(s, lookup)),
        toml::Value::Integer(n) => Ok(n.to_string()),
        toml::Value::Float(x) => Ok(x.to_string()),
        toml::Value::Boolean(b) => Ok(if *b { "1" } else { "0" }.to_owned()),
        _ => Err("wants text, a number, or true or false"),
    }
}

/// `%NAME%` replaced by the variable's value; a name with none stays as it
/// is.
fn expand(text: &str, lookup: &impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('%') {
        let Some(close) = rest[open + 1..].find('%').map(|c| open + 1 + c) else {
            break;
        };
        let name = &rest[open + 1..close];
        match lookup(name).filter(|_| !name.is_empty()) {
            Some(value) => {
                out.push_str(&rest[..open]);
                out.push_str(&value);
                rest = &rest[close + 1..];
            }
            None => {
                out.push_str(&rest[..close]);
                rest = &rest[close..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The switches that take a number, and what kind.
const NUMBERS: &[(&str, Number)] = &[
    ("VICTORY_RENDER_SCALE", Number::Decimal),
    ("VICTORY_FRAME_INTERVAL_MS", Number::Decimal),
    ("VICTORY_AMBIENT", Number::Decimal),
    ("VICTORY_AMBIENT_AIR", Number::Decimal),
    ("VICTORY_TEXTURE_ROOM_PERCENT", Number::Whole),
    ("VICTORY_DYNAMIC_SLOTS", Number::Whole),
    ("VICTORY_PIPELINE_WAIT_MS", Number::Whole),
    ("VICTORY_JOIN_PARTS", Number::Whole),
    ("VICTORY_JOIN_LISTS", Number::Whole),
    ("VICTORY_THIN_THREADS", Number::Whole),
    ("VICTORY_ALLOCATOR_RENEW", Number::Whole),
    ("VICTORY_DSTORAGE_RETRIES", Number::Whole),
    ("VICTORY_CARD_BUFFERS_MIN_KB", Number::Whole),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Number {
    Decimal,
    Whole,
}

/// Why `value` is not what switch `name` reads, if it is not.
fn check(name: &str, value: &str) -> Option<String> {
    let &(_, kind) = NUMBERS.iter().find(|(n, _)| *n == name)?;
    // (`VICTORY_AMBIENT=constant:<level>` is the other form it reads.)
    let number = value.trim().strip_prefix("constant:").filter(|_| name == "VICTORY_AMBIENT").unwrap_or(value.trim());
    let reads = |n: &str| match kind {
        Number::Decimal => n.parse::<f64>().is_ok_and(f64::is_finite),
        Number::Whole => n.parse::<u64>().is_ok(),
    };
    if reads(number) {
        return None;
    }
    let wanted = match kind {
        Number::Decimal => "a number",
        Number::Whole => "a whole number",
    };
    let pointed = number.replace(',', ".");
    Some(if number.contains(',') && reads(&pointed) {
        format!("wants {wanted} with a point, {pointed}: with a comma it is not read, and the switch is as if unset")
    } else {
        format!("wants {wanted}; this is not read as one, and the switch is as if unset")
    })
}

impl Report {
    /// Writes the switches in effect into the log file, and the warnings to
    /// the console and the file.
    pub fn log(&self) {
        let mut text = String::new();
        let from_file = self.settings.values().filter(|(_, s)| *s == Source::File).count();
        let _ = write!(
            text,
            "settings in effect: {} ({from_file} from {}, the rest from the environment)",
            self.settings.len(),
            self.file.as_ref().map_or_else(|| "no config file".to_owned(), |p| p.display().to_string())
        );
        for (name, (value, source)) in &self.settings {
            let from = match source {
                Source::Environment => "environment".to_owned(),
                Source::File => "victory.toml".to_owned(),
                Source::EnvironmentOverFile(file) => format!("environment, over victory.toml's {file}"),
            };
            let _ = write!(text, "\n  {name}={value}  ({from})");
        }
        crate::logging::note(&text);
        for warning in &self.warnings {
            crate::logging::warn_line(&format!("VIctory: {warning}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> toml::Table {
        crate::config::file_settings(text).unwrap()
    }

    fn none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn the_environment_wins_over_the_file() {
        let env = BTreeMap::from([("VICTORY_THIN".to_owned(), "0".to_owned())]);
        let file = table("[settings]\nVICTORY_THIN = 1\nVICTORY_RELAY = 2\n");
        let report = plan(&env, &file, none);
        assert_eq!(report.settings["VICTORY_THIN"], ("0".to_owned(), Source::EnvironmentOverFile("1".to_owned())));
        assert_eq!(report.settings["VICTORY_RELAY"], ("2".to_owned(), Source::File));
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    }

    #[test]
    fn values_read_as_a_starter_would_set_them() {
        let file = table(
            "[settings]\nVICTORY_RENDER_SCALE = 0.75\nVICTORY_UPLOAD_AHEAD = true\nVICTORY_NO_WATCHDOG = false\n\
             VICTORY_CACHE_DIR = '%LOCALAPPDATA%\\VIctory\\cache-pareto'\nVICTORY_FRAMES_CSV = '%NOPE%\\x.csv'\n",
        );
        let lookup = |n: &str| (n == "LOCALAPPDATA").then(|| r"C:\Users\me\AppData\Local".to_owned());
        let report = plan(&BTreeMap::new(), &file, lookup);
        let value = |n: &str| report.settings[n].0.clone();
        assert_eq!(value("VICTORY_RENDER_SCALE"), "0.75");
        assert_eq!(value("VICTORY_UPLOAD_AHEAD"), "1");
        assert_eq!(value("VICTORY_NO_WATCHDOG"), "0");
        assert_eq!(value("VICTORY_CACHE_DIR"), r"C:\Users\me\AppData\Local\VIctory\cache-pareto");
        assert_eq!(value("VICTORY_FRAMES_CSV"), r"%NOPE%\x.csv");
    }

    #[test]
    fn unknown_names_and_unread_numbers_are_warned_of() {
        let file = table(
            "[settings]\nVICTORY_RENDR_SCALE = 0.75\nVICTORY_RENDER_SCALE = '0,75'\nVICTORY_DYNAMIC_SLOTS = 'many'\n\
             VICTORY_AMBIENT = 'constant:0.8'\nTHIN = 1\nVICTORY_THIN = [1]\n",
        );
        let report = plan(&BTreeMap::new(), &file, none);
        let all = report.warnings.join("\n");
        assert!(all.contains("VICTORY_RENDR_SCALE (from victory.toml) is no switch"), "{all}");
        assert!(all.contains("VICTORY_RENDER_SCALE=0,75 (from victory.toml): wants a number with a point, 0.75"), "{all}");
        assert!(all.contains("VICTORY_DYNAMIC_SLOTS=many (from victory.toml): wants a whole number"), "{all}");
        assert!(all.contains("[settings] THIN: only VICTORY_ names"), "{all}");
        assert!(all.contains("[settings] VICTORY_THIN: wants text"), "{all}");
        assert!(!all.contains("VICTORY_AMBIENT"), "{all}");
        assert_eq!(report.warnings.len(), 5, "{all}");
    }

    #[test]
    fn a_name_from_the_environment_is_checked_too() {
        let env = BTreeMap::from([("VICTORY_FRAME_INTERVAL_MS".to_owned(), "16,667".to_owned())]);
        let report = plan(&env, &toml::Table::new(), none);
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].contains("(from the environment): wants a number with a point, 16.667"));
    }

    /// Every `"VICTORY_..."` literal in the workspace's sources is in
    /// `switches.txt` and nothing else is (run `cargo test -p victory-core`
    /// after adding a switch; the failure lists what to add or remove).
    #[test]
    fn the_list_of_switches_is_the_sources_own() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut found = std::collections::BTreeSet::new();
        let mut stack: Vec<PathBuf> = ["crates", "apps", "xtask"].iter().map(|d| root.join(d)).collect();
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "target") {
                        stack.push(path);
                    }
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    let mut rest = text.as_str();
                    while let Some(at) = rest.find("\"VICTORY_") {
                        let name: String = rest[at + 1..]
                            .chars()
                            .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
                            .collect();
                        let after = &rest[at + 1 + name.len()..];
                        // (`"VICTORY_"` alone is the prefix, not a switch.)
                        if after.starts_with('"') && name.len() > "VICTORY_".len() {
                            found.insert(name);
                        }
                        rest = &rest[at + 1..];
                    }
                }
            }
        }
        let listed: std::collections::BTreeSet<String> =
            KNOWN.lines().filter(|l| !l.starts_with('#')).map(str::to_owned).collect();
        let missing: Vec<_> = found.difference(&listed).collect();
        let gone: Vec<_> = listed.difference(&found).collect();
        assert!(missing.is_empty() && gone.is_empty(), "switches.txt: add {missing:?}, remove {gone:?}");
    }
}
