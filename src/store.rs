//! Per-project Ant settings stored in the plugin's own storage.
//!
//! Holds the list of registered build files, extra `-D` properties per build
//! file, meta targets (saved target sequences) and the target filter flag.

use openidea_plugin::{host, Error};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaTarget {
    pub name: String,
    pub targets: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PropertyRow {
    pub name: String,
    pub value: String,
    pub description: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TargetFilters {
    /// Wildcard patterns (one per line or comma separated) of targets to show.
    pub include: String,
    /// Wildcard patterns of targets to hide.
    pub exclude: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExecutionSettings {
    /// Extra JVM options, passed to Ant through the `ANT_OPTS` environment variable.
    pub jvm_args: String,
    pub max_heap_mb: Option<u32>,
    pub max_stack_mb: Option<u32>,
    /// Additional classpath entries, one per line (passed with `-lib`).
    pub classpath: String,
    /// Additional Ant command-line options (before targets).
    pub ant_args: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectState {
    /// `None` means "never initialized": conventional build files are
    /// auto-registered once. Afterwards only files listed here are shown.
    pub files: Option<Vec<String>>,
    pub filter_targets: bool,
    /// Legacy per-file `-Dname=value` pairs (migrated to `props_dialog`).
    pub properties: BTreeMap<String, Vec<(String, String)>>,
    /// Build file -> properties dialog rows.
    pub props_dialog: BTreeMap<String, Vec<PropertyRow>>,
    /// Build file -> target include/exclude filters.
    pub filters: BTreeMap<String, TargetFilters>,
    /// Build file -> execution options.
    pub execution: BTreeMap<String, ExecutionSettings>,
    /// Build file -> properties captured by an explicit Ant property dump.
    pub evaluated_properties: BTreeMap<String, BTreeMap<String, String>>,
    /// Build file -> saved target sequences shown as meta targets.
    pub meta: BTreeMap<String, Vec<MetaTarget>>,
}

impl ProjectState {
    fn key(root: &str) -> String {
        format!("project-{:016x}", fnv1a64(root.replace('\\', "/").to_lowercase().as_bytes()))
    }

    pub fn load(root: &str) -> Self {
        host::storage::get(&Self::key(root))
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, root: &str) -> Result<(), Error> {
        let text = serde_json::to_string(self).map_err(|error| Error::Failed(error.to_string()))?;
        host::storage::set(&Self::key(root), &text)
    }

    pub fn property_rows(&self, rel: &str) -> Vec<PropertyRow> {
        if let Some(rows) = self.props_dialog.get(rel) {
            return rows.clone();
        }
        self.properties
            .get(rel)
            .map(|pairs| {
                pairs
                    .iter()
                    .map(|(name, value)| PropertyRow {
                        name: name.clone(),
                        value: value.clone(),
                        description: String::new(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn effective_properties(&self, rel: &str) -> Vec<(String, String)> {
        self.property_rows(rel)
            .into_iter()
            .filter(|row| !row.name.trim().is_empty())
            .map(|row| (row.name.trim().to_owned(), row.value))
            .collect()
    }
}

impl ExecutionSettings {
    /// Raw JVM arguments for `ANT_OPTS` (heap/stack included; a leading `-J` is stripped).
    pub fn jvm_options(&self) -> Vec<String> {
        let mut options = Vec::new();
        for token in split_args(&self.jvm_args) {
            options.push(token.strip_prefix("-J").unwrap_or(&token).to_owned());
        }
        if let Some(heap) = self.max_heap_mb {
            options.push(format!("-Xmx{heap}m"));
        }
        if let Some(stack) = self.max_stack_mb {
            options.push(format!("-Xss{stack}m"));
        }
        options
    }

    pub fn classpath_entries(&self) -> Vec<&str> {
        self.classpath
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect()
    }
}

/// Splits a command-line fragment on whitespace, honouring single and double quotes.
pub fn split_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in text.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                } else if ch.is_whitespace() {
                    if !current.is_empty() {
                        out.push(std::mem::take(&mut current));
                    }
                } else {
                    current.push(ch);
                }
            }
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Matches `text` against a simple `*` / `?` wildcard pattern.
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if let Some(star_index) = star {
            p = star_index + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

pub fn target_allowed(filters: Option<&TargetFilters>, name: &str) -> bool {
    let Some(filters) = filters else {
        return true;
    };
    let patterns = |text: &str| -> Vec<String> {
        text.split(['\n', ',', ';'])
            .map(str::trim)
            .filter(|pattern| !pattern.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let include = patterns(&filters.include);
    if !include.is_empty() && !include.iter().any(|pattern| wildcard_match(pattern, name)) {
        return false;
    }
    let exclude = patterns(&filters.exclude);
    !exclude.iter().any(|pattern| wildcard_match(pattern, name))
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x00000100000001b3);
    }
    hash
}

/// Parses `name=value` lines (or a pasted `-Dname=value` list) into properties.
#[allow(dead_code)]
pub fn parse_property_lines(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("-D").unwrap_or(line);
        let (name, value) = match line.split_once('=') {
            Some((name, value)) => (name.trim(), value.trim()),
            None => (line.trim(), ""),
        };
        if name.is_empty() || name.contains(|c: char| c.is_whitespace() || c == '\0') {
            continue;
        }
        out.push((name.to_owned(), value.to_owned()));
    }
    out
}

#[allow(dead_code)]
pub fn format_property_lines(properties: &[(String, String)]) -> String {
    properties
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_property_lines() {
        let parsed = parse_property_lines("# comment\nsrc.dir=src\nbuild.dir = dist\n-Dtest.mode=true\nflag\n");
        assert_eq!(
            parsed,
            vec![
                ("src.dir".to_owned(), "src".to_owned()),
                ("build.dir".to_owned(), "dist".to_owned()),
                ("test.mode".to_owned(), "true".to_owned()),
                ("flag".to_owned(), String::new()),
            ]
        );
        assert_eq!(format_property_lines(&parsed[..2]), "src.dir=src\nbuild.dir=dist");
    }

    #[test]
    fn builds_jvm_and_classpath_arguments() {
        let execution = ExecutionSettings {
            jvm_args: "-Dfile.encoding=UTF-8 -J-XX:+UseSerialGC \"-Dgreeting=hello world\"".into(),
            max_heap_mb: Some(512),
            max_stack_mb: Some(2),
            classpath: "lib/a.jar\nlib/with space.jar\n\n".into(),
            ant_args: "-verbose -keep-going".into(),
        };
        assert_eq!(
            execution.jvm_options(),
            vec![
                "-Dfile.encoding=UTF-8",
                "-XX:+UseSerialGC",
                "-Dgreeting=hello world",
                "-Xmx512m",
                "-Xss2m",
            ]
        );
        assert_eq!(execution.classpath_entries(), vec!["lib/a.jar", "lib/with space.jar"]);
        assert_eq!(split_args(&execution.ant_args), vec!["-verbose", "-keep-going"]);
    }

    #[test]
    fn matches_target_wildcards_and_include_exclude() {
        assert!(wildcard_match("dist*", "dist"));
        assert!(wildcard_match("dist*", "dist-jar"));
        assert!(wildcard_match("c?mpile", "compile"));
        assert!(!wildcard_match("c?mpile", "compilee"));
        assert!(wildcard_match("*test*", "integration-test"));
        let filters = TargetFilters { include: "compile, dist*\ntest?".into(), exclude: "dist-old".into() };
        assert!(target_allowed(Some(&filters), "compile"));
        assert!(target_allowed(Some(&filters), "dist"));
        assert!(target_allowed(Some(&filters), "test1"));
        assert!(!target_allowed(Some(&filters), "clean"));
        assert!(!target_allowed(Some(&filters), "dist-old"));
        assert!(target_allowed(None, "anything"));
        let excludes = TargetFilters { include: String::new(), exclude: "*".into() };
        assert!(!target_allowed(Some(&excludes), "compile"));
    }

    #[test]
    fn migrates_legacy_properties_and_reads_rows() {
        let mut state = ProjectState::default();
        state
            .properties
            .insert("build.xml".into(), vec![("one".into(), "1".into()), ("two".into(), "2=2".into())]);
        assert_eq!(
            state.effective_properties("build.xml"),
            vec![("one".into(), "1".into()), ("two".into(), "2=2".into())]
        );
        state.props_dialog.insert(
            "build.xml".into(),
            vec![PropertyRow { name: "three".into(), value: "3".into(), description: "third".into() }],
        );
        assert_eq!(state.property_rows("build.xml").len(), 1);
        assert_eq!(state.effective_properties("build.xml"), vec![("three".into(), "3".into())]);
    }
}
