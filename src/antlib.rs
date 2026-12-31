//! Parses Antlib descriptors (`antlib.xml` and `.properties` resources) found
//! in jars referenced by `<taskdef>` / `<typedef>`.

use crate::ant::{AntMacroAttribute, DefinitionKind};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AntlibDefinition {
    pub name: String,
    pub kind: DefinitionKind,
    pub attributes: Vec<AntMacroAttribute>,
    pub description: Option<String>,
}

fn local_name(raw: &str) -> String {
    raw.rsplit(':').next().unwrap_or(raw).to_ascii_lowercase()
}

fn attrs_of(element: &BytesStart<'_>) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let mut parsed = element.attributes();
    parsed.with_checks(false);
    for attr in parsed.flatten() {
        let key = local_name(attr.key.as_ref());
        let value = attr
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map(|value| value.into_owned())
            .unwrap_or_else(|_| attr.value.to_string());
        attrs.push((key, value));
    }
    attrs
}

fn get<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.as_str())
}

/// Parses an Antlib XML resource (root `<antlib>`). Unknown elements are ignored.
pub fn parse_antlib(text: &str) -> Vec<AntlibDefinition> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(true);
    let mut out: Vec<AntlibDefinition> = Vec::new();
    let mut macro_index: Option<usize> = None;
    let mut depth = 0usize;
    loop {
        let event = match reader.read_event() {
            Ok(event) => event,
            Err(_) => break,
        };
        match event {
            Event::Start(element) => {
                let name = local_name(element.name().as_ref());
                let attrs = attrs_of(&element);
                if depth == 1 {
                    handle_definition(&name, &attrs, &mut out, &mut macro_index, true);
                } else if let Some(index) = macro_index {
                    add_macro_child(index, &name, &attrs, depth, &mut out);
                }
                depth += 1;
            }
            Event::Empty(element) => {
                let name = local_name(element.name().as_ref());
                let attrs = attrs_of(&element);
                if depth == 1 {
                    handle_definition(&name, &attrs, &mut out, &mut macro_index, false);
                } else if let Some(index) = macro_index {
                    add_macro_child(index, &name, &attrs, depth, &mut out);
                }
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth <= 1 {
                    macro_index = None;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    out
}

fn add_macro_child(
    index: usize,
    name: &str,
    attrs: &[(String, String)],
    depth: usize,
    out: &mut [AntlibDefinition],
) {
    if depth != 2 || !matches!(name, "attribute" | "element") {
        return;
    }
    let Some(attribute_name) = get(attrs, "name").filter(|name| !name.trim().is_empty()) else {
        return;
    };
    if let Some(definition) = out.get_mut(index) {
        definition.attributes.push(AntMacroAttribute {
            name: attribute_name.trim().to_owned(),
            description: get(attrs, "description")
                .map(str::to_owned)
                .or_else(|| (name == "element").then(|| "Nested element".to_owned())),
        });
    }
}

fn handle_definition(
    name: &str,
    attrs: &[(String, String)],
    out: &mut Vec<AntlibDefinition>,
    macro_index: &mut Option<usize>,
    is_start: bool,
) {
    let kind = match name {
        "taskdef" => DefinitionKind::Taskdef,
        "typedef" | "componentdef" => DefinitionKind::Typedef,
        "macrodef" => DefinitionKind::Macrodef,
        "presetdef" => DefinitionKind::Presetdef,
        "scriptdef" => DefinitionKind::Scriptdef,
        _ => return,
    };
    let Some(defined_name) = get(attrs, "name").filter(|name| !name.trim().is_empty()) else {
        return;
    };
    let description = get(attrs, "description")
        .map(str::trim)
        .filter(|description| !description.is_empty())
        .map(str::to_owned);
    out.push(AntlibDefinition {
        name: defined_name.trim().to_owned(),
        kind,
        attributes: Vec::new(),
        description,
    });
    if is_start && matches!(kind, DefinitionKind::Macrodef | DefinitionKind::Scriptdef | DefinitionKind::Presetdef) {
        *macro_index = Some(out.len() - 1);
    }
}

/// Parses a Java properties style Antlib resource (`task=class` pairs).
pub fn parse_antlib_properties(text: &str) -> Vec<AntlibDefinition> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let Some((name, _class)) = line.split_once('=').or_else(|| line.split_once(':')) else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || name.contains(char::is_whitespace) {
            continue;
        }
        out.push(AntlibDefinition {
            name: name.to_owned(),
            kind: DefinitionKind::Taskdef,
            attributes: Vec::new(),
            description: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_antlib_xml_tasks_types_and_macros() {
        let text = r#"<antlib>
  <taskdef name="greet" classname="example.GreetTask" description="Greets someone"/>
  <typedef name="thing" classname="example.Thing"/>
  <macrodef name="bundle" description="Bundles files">
    <attribute name="dest" description="Output file"/>
    <element name="files"/>
  </macrodef>
</antlib>"#;
        let defs = parse_antlib(text);
        assert_eq!(defs.len(), 3);
        assert_eq!(defs[0].name, "greet");
        assert_eq!(defs[0].kind, DefinitionKind::Taskdef);
        assert_eq!(defs[0].description.as_deref(), Some("Greets someone"));
        assert_eq!(defs[1].kind, DefinitionKind::Typedef);
        assert_eq!(defs[2].name, "bundle");
        assert_eq!(defs[2].kind, DefinitionKind::Macrodef);
        assert_eq!(defs[2].attributes.len(), 2);
        assert_eq!(defs[2].attributes[0].name, "dest");
        assert_eq!(defs[2].attributes[1].name, "files");
    }

    #[test]
    fn parses_properties_antlib() {
        let defs = parse_antlib_properties("# comment\nfoo=com.example.Foo\ntypedef: com.example.Bar\nbad line\n");
        assert_eq!(defs.len(), 2);
        assert_eq!(defs[0].name, "foo");
        assert_eq!(defs[1].name, "typedef");
    }
}
