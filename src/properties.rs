//! Java `.properties` files and Ant `${property}` expansion.
//!
//! Ant uses `java.util.Properties` syntax: `key=value`, `key: value`, comments
//! starting with `#` or `!`, backslash continuation lines and `\\uXXXX` escapes.

use std::collections::BTreeMap;

/// Parses the contents of a `.properties` file into key/value pairs in file order.
#[allow(dead_code)]
pub fn parse_properties(text: &str) -> Vec<(String, String)> {
    parse_properties_lines(text).into_iter().map(|(key, value, _)| (key, value)).collect()
}

/// Like [`parse_properties`], with the 0-based line each entry starts on.
pub fn parse_properties_lines(text: &str) -> Vec<(String, String, u32)> {
    let mut out = Vec::new();
    let mut logical = String::new();
    let mut logical_line = 0u32;
    for (index, raw) in text.lines().enumerate() {
        let line = raw.strip_prefix('\u{feff}').unwrap_or(raw).trim_end_matches('\r');
        let part = line.trim_start_matches([' ', '\t', '\u{000c}']);
        if logical.is_empty() && (part.is_empty() || part.starts_with('#') || part.starts_with('!')) {
            continue;
        }
        if logical.is_empty() {
            logical_line = index as u32;
        }
        let trailing_backslashes = part.chars().rev().take_while(|c| *c == '\\').count();
        if trailing_backslashes % 2 == 1 {
            let without_last = &part[..part.len() - 1];
            logical.push_str(without_last);
            continue;
        }
        logical.push_str(part);
        if let Some((key, value)) = parse_logical_line(&logical) {
            out.push((key, value, logical_line));
        }
        logical.clear();
    }
    if !logical.is_empty() {
        if let Some((key, value)) = parse_logical_line(&logical) {
            out.push((key, value, logical_line));
        }
    }
    out
}

fn parse_logical_line(line: &str) -> Option<(String, String)> {
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0;
    let mut key = String::new();
    let mut escaped = false;
    while index < chars.len() {
        let ch = chars[index];
        if escaped {
            key.push('\\');
            key.push(ch);
            escaped = false;
            index += 1;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            index += 1;
            continue;
        }
        if ch == '=' || ch == ':' || ch.is_whitespace() {
            break;
        }
        key.push(ch);
        index += 1;
    }
    if escaped {
        key.push('\\');
    }
    while index < chars.len() && chars[index].is_whitespace() && chars[index] != '\\' {
        index += 1;
    }
    if index < chars.len() && (chars[index] == '=' || chars[index] == ':') {
        index += 1;
        while index < chars.len() && (chars[index] == ' ' || chars[index] == '\t' || chars[index] == '\u{000c}') {
            index += 1;
        }
    }
    let value: String = chars[index..].iter().collect();
    let key = unescape(&key);
    if key.is_empty() {
        return None;
    }
    Some((key, unescape(&value)))
}

fn unescape(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\\' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= chars.len() {
            break;
        }
        match chars[i] {
            't' => {
                out.push('\t');
                i += 1;
            }
            'n' => {
                out.push('\n');
                i += 1;
            }
            'r' => {
                out.push('\r');
                i += 1;
            }
            'f' => {
                out.push('\u{000c}');
                i += 1;
            }
            'u' => {
                let mut value = 0u32;
                let mut digits = 0;
                let mut j = i + 1;
                while j < chars.len() && digits < 4 {
                    if let Some(d) = chars[j].to_digit(16) {
                        value = value * 16 + d;
                        digits += 1;
                        j += 1;
                    } else {
                        break;
                    }
                }
                if digits == 4 {
                    if let Some(ch) = char::from_u32(value) {
                        out.push(ch);
                    }
                    i = j;
                } else {
                    out.push('u');
                    i += 1;
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    out
}

/// Expands `${name}` references with `lookup`, leaving unknown references in
/// place. `$$` becomes `$`, as in Ant.
pub fn expand_with(input: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < input.len() {
        let ch = input[i..].chars().next().unwrap();
        if ch == '$' {
            let rest = &input[i + 1..];
            if rest.starts_with('$') {
                out.push('$');
                i += 2;
                continue;
            }
            if rest.starts_with('{') {
                if let Some(end) = rest.find('}') {
                    let name = &rest[1..end];
                    if !name.is_empty() && !name.contains("${") {
                        if let Some(value) = lookup(name) {
                            out.push_str(&value);
                            i += 2 + end;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// A mutable property set with Java-properties semantics (first definition wins).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PropertyTable {
    values: BTreeMap<String, String>,
}

impl PropertyTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_if_absent(&mut self, name: &str, value: &str) -> bool {
        if self.values.contains_key(name) {
            return false;
        }
        self.values.insert(name.to_owned(), value.to_owned());
        true
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.values.insert(name.to_owned(), value.to_owned());
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.values.keys().map(String::as_str)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.values.iter().map(|(key, value)| (key.as_str(), value.as_str()))
    }

    /// Recursively expands a value up to eight passes. Unknown properties stay literal.
    pub fn expand(&self, input: &str) -> String {
        fn expand_value(
            value: &str,
            table: &PropertyTable,
            depth: usize,
            stack: &std::cell::RefCell<Vec<String>>,
        ) -> String {
            if depth > 8 {
                return value.to_owned();
            }
            expand_with(value, &|name| {
                if stack.borrow().iter().any(|entry| entry == name) {
                    return None;
                }
                let raw = table.values.get(name)?;
                stack.borrow_mut().push(name.to_owned());
                let expanded = expand_value(raw, table, depth + 1, stack);
                stack.borrow_mut().pop();
                Some(expanded)
            })
        }
        expand_value(input, self, 0, &std::cell::RefCell::new(Vec::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_java_properties_syntax() {
        let text = "# comment\n! another\na=b\nc : d\ne = value with spaces\n\tindented=1\nf\n";
        assert_eq!(
            parse_properties(text),
            vec![
                ("a".to_owned(), "b".to_owned()),
                ("c".to_owned(), "d".to_owned()),
                ("e".to_owned(), "value with spaces".to_owned()),
                ("indented".to_owned(), "1".to_owned()),
                ("f".to_owned(), String::new()),
            ]
        );
    }

    #[test]
    fn handles_escapes_and_continuations() {
        let text = "path=C:\\\\tools\\\\ant\nunicode=\\u4f60\\u597d\nlong=first \\\n    second\nkey\\=with\\:separator=ok\n";
        let parsed = parse_properties(text);
        assert_eq!(parsed[0], ("path".into(), "C:\\tools\\ant".into()));
        assert_eq!(parsed[1], ("unicode".into(), "你好".into()));
        assert_eq!(parsed[2], ("long".into(), "first second".into()));
        assert_eq!(parsed[3], ("key=with:separator".into(), "ok".into()));
    }

    #[test]
    fn expands_known_properties_recursively_and_keeps_unknown() {
        let mut table = PropertyTable::new();
        table.set_if_absent("name", "demo");
        table.set_if_absent("dir", "build/${name}");
        table.set_if_absent("name", "other");
        assert_eq!(table.get("name"), Some("demo"));
        assert_eq!(table.expand("${dir}/classes"), "build/demo/classes");
        assert_eq!(table.expand("${unknown}/x"), "${unknown}/x");
        assert_eq!(table.expand("$${name}"), "${name}");
    }
}
