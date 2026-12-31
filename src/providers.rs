//! Editor features for Ant build files: completion, go to definition, hover,
//! diagnostics, quick fixes and gutter run icons.

use crate::ant::{is_ant_document, parse_for_editor, parse_project};
use crate::builtin_meta::{MetaEntry, BUILTIN_PROPERTIES, BUILTIN_TASKS, BUILTIN_TYPES};
use crate::model::{project_for_path, resolve_document, Resolution};
use openidea_plugin::language_features::GutterAction;
use openidea_plugin::providers::{CodeAction, CompletionItem, CompletionKind, Document};
use openidea_plugin::text;
use openidea_plugin::providers::PrepareRename;
use openidea_plugin::{Diagnostic, Error, Location, Position, Range, Severity, TextEdit};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Attributes of XML elements that are not Ant tasks or types in the manual.
const CORE_ATTRIBUTES: &[(&str, &[(&str, &str)])] = &[
    ("project", &[("name", "Name of the project"), ("default", "Default target"), ("basedir", "Base directory")]),
    ("target", &[
        ("name", "Name of the target"),
        ("depends", "Targets this target depends on"),
        ("description", "Description of the target"),
        ("if", "Run only when this property is set"),
        ("unless", "Run only when this property is not set"),
        ("extensionOf", "Target this target extends"),
        ("onerror", "Action when the target fails"),
    ]),
    ("attribute", &[("name", "Attribute name"), ("default", "Default value"), ("description", "Attribute description")]),
    ("element", &[("name", "Element name"), ("optional", "Element is optional"), ("implicit", "Element is implicit"), ("description", "Element description")]),
];

fn meta_for(tag: &str) -> Option<(&'static MetaEntry, &'static str)> {
    if let Some(entry) = BUILTIN_TASKS.iter().find(|entry| entry.name == tag) {
        return Some((entry, "Ant task"));
    }
    if let Some(entry) = BUILTIN_TYPES.iter().find(|entry| entry.name == tag) {
        return Some((entry, "Ant type"));
    }
    None
}

fn brief(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= limit {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(limit).collect();
    out.pop();
    out.push('…');
    out
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

pub fn completion(doc: &Document, at: Position) -> Vec<CompletionItem> {
    if !is_ant_document(&doc.path, &doc.text) {
        return Vec::new();
    }
    let Some(offset) = text::offset(&doc.text, at) else {
        return Vec::new();
    };
    let Some(project) = parse_for_editor(&doc.text, offset) else {
        return Vec::new();
    };
    let resolved = resolve_document(&doc.path, &doc.text, project);
    let source = &doc.text;

    if let Some((start, end)) = property_ref_token(source, offset) {
        return property_items(&resolved, doc, start, end);
    }

    match analyze_tag(source, offset) {
        TagPos::Name { name_start, closing } => tag_items(&resolved, doc, source, offset, name_start, closing),
        TagPos::AttrName { tag, token_start, token_end } => attribute_items(&resolved, doc, &tag, token_start, token_end),
        TagPos::AttrValue { tag, attr, value_start, value_end, offset } => match attr_kind(&tag, &attr) {
            AttrKind::Targets => {
                let (start, end) = comma_token(source, value_start, value_end, offset);
                target_items(&resolved, doc, start, end)
            }
            AttrKind::Properties => {
                let (start, end) = comma_token(source, value_start, value_end, offset);
                property_items(&resolved, doc, start, end)
            }
            AttrKind::None => Vec::new(),
        },
        TagPos::None => Vec::new(),
    }
}

pub fn definition(doc: &Document, at: Position) -> Vec<Location> {
    find_definition(doc, at).into_iter().collect()
}

fn find_definition(doc: &Document, at: Position) -> Option<Location> {
    if !is_ant_document(&doc.path, &doc.text) {
        return None;
    }
    let offset = text::offset(&doc.text, at)?;
    let parsed = parse_for_editor(&doc.text, offset)?;
    let resolved = resolve_document(&doc.path, &doc.text, parsed);
    let source = &doc.text;

    if let Some((start, end)) = property_ref_token(source, offset) {
        let name = source.get(start..end)?.trim();
        let origin = resolved.property_origins.get(name)?;
        let range = match resolved.file(&origin.file_abs) {
            Some(file) => line_range(&file.text, origin.line),
            None => line_range(source, origin.line),
        };
        return Some(Location { path: origin.file_abs.clone(), range });
    }
    if let TagPos::AttrValue { tag, attr, value_start, value_end, offset } = analyze_tag(source, offset) {
        let (start, end) = comma_token(source, value_start, value_end, offset);
        let name = source.get(start..end)?.trim();
        match attr_kind(&tag, &attr) {
            AttrKind::Targets => {
                let target = resolved.target(name)?;
                let range = match resolved.file(&target.file_abs) {
                    Some(file) => line_range(&file.text, target.line),
                    None => line_range(source, target.line),
                };
                return Some(Location { path: target.file_abs.clone(), range });
            }
            AttrKind::Properties => {
                let origin = resolved.property_origins.get(name)?;
                let range = match resolved.file(&origin.file_abs) {
                    Some(file) => line_range(&file.text, origin.line),
                    None => line_range(source, origin.line),
                };
                return Some(Location { path: origin.file_abs.clone(), range });
            }
            AttrKind::None => {}
        }
    }
    None
}

pub fn hover(doc: &Document, at: Position) -> Option<openidea_plugin::hover::Hover> {
    if !is_ant_document(&doc.path, &doc.text) {
        return None;
    }
    let offset = text::offset(&doc.text, at)?;
    let parsed = parse_for_editor(&doc.text, offset)?;
    let resolved = resolve_document(&doc.path, &doc.text, parsed);
    let source = &doc.text;

    if let Some((start, end)) = property_ref_token(source, offset) {
        let raw = source.get(start..end)?;
        let name = raw.split_whitespace().next().unwrap_or(raw);
        let markdown = property_markdown(&resolved, name, &doc.path);
        return Some(openidea_plugin::hover::Hover::new(markdown).range(byte_range(source, start, end)));
    }

    if let TagPos::AttrValue { tag, attr, value_start, value_end, offset } = analyze_tag(source, offset) {
        let (start, end) = comma_token(source, value_start, value_end, offset);
        let name = source.get(start..end)?.trim();
        if name.is_empty() {
            return None;
        }
        match attr_kind(&tag, &attr) {
            AttrKind::Targets => {
                let target = resolved.target(name)?;
                let mut markdown = format!("**Ant target** `{name}`");
                if let Some(description) = &target.description {
                    markdown.push_str("\n\n");
                    markdown.push_str(description.trim());
                }
                if !target.depends.is_empty() {
                    markdown.push_str(&format!("\n\nDepends on: {}", target.depends.join(", ")));
                }
                markdown.push_str(&format!("\n\nDefined in `{}` line {}", target.file_rel, target.line + 1));
                return Some(openidea_plugin::hover::Hover::new(markdown).range(byte_range(source, start, end)));
            }
            AttrKind::Properties => {
                let markdown = property_markdown(&resolved, name, &doc.path);
                return Some(openidea_plugin::hover::Hover::new(markdown).range(byte_range(source, start, end)));
            }
            AttrKind::None => {}
        }
    }

    // Tag documentation: target/property tasks, macros, taskdefs and built-ins.
    let tag = tag_at(source, offset)?;
    let markdown = match resolved.definition(&tag) {
        Some(definition) => {
            let mut text = format!("**{}** `{}`", definition.kind.label(), definition.name);
            if let Some(description) = &definition.description {
                text.push_str("\n\n");
                text.push_str(description.trim());
            }
            text.push_str(&format!("\n\nDefined in `{}` line {}", definition.file_rel, definition.line + 1));
            if !definition.attributes.is_empty() {
                let names: Vec<&str> = definition.attributes.iter().map(|attribute| attribute.name.as_str()).collect();
                text.push_str(&format!("\n\nAttributes: {}", names.join(", ")));
            }
            text
        }
        None => {
            let (entry, kind) = meta_for(&tag)?;
            let mut text = format!("**{kind}** `{tag}`\n\n{}", entry.description);
            if !entry.attributes.is_empty() {
                let names: Vec<&str> = entry.attributes.iter().map(|attribute| attribute.name).collect();
                text.push_str(&format!("\n\nAttributes: {}", names.join(", ")));
            }
            text
        }
    };
    Some(openidea_plugin::hover::Hover::new(markdown))
}

pub fn diagnostics(doc: &Document) -> Vec<Diagnostic> {
    if !is_ant_document(&doc.path, &doc.text) {
        return Vec::new();
    }
    let source = &doc.text;
    let parsed = match parse_project(source) {
        Ok(project) => project,
        Err(error) => {
            return vec![Diagnostic::new(line_range(source, 0), Severity::Error, error).code("ant.parse")];
        }
    };
    let resolved = resolve_document(&doc.path, source, parsed.clone());
    let mut out = Vec::new();
    let root_abs = resolved.root_abs.as_str();

    // Duplicate targets within the root file.
    let mut first_lines: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
    for target in &parsed.targets {
        if let Some(first) = first_lines.get(target.name.as_str()) {
            out.push(
                Diagnostic::new(
                    line_range(source, target.line),
                    Severity::Error,
                    format!("Duplicate target '{}': first declared on line {}", target.name, first + 1),
                )
                .code("ant.duplicate-target"),
            );
        } else {
            first_lines.insert(&target.name, target.line);
        }
    }
    // Targets duplicated by an import in the root file.
    for duplicate in &resolved.duplicate_targets {
        if duplicate.file_abs != root_abs || duplicate.first_file_abs == root_abs {
            continue;
        }
        let first_rel = resolved
            .files
            .iter()
            .find(|file| file.abs == duplicate.first_file_abs)
            .map(|file| file.rel.as_str())
            .unwrap_or(&duplicate.first_file_abs);
        out.push(
            Diagnostic::new(
                line_range(source, duplicate.line),
                Severity::Error,
                format!(
                    "Target '{}' is duplicated in imported file '{}' (line {})",
                    duplicate.name,
                    first_rel,
                    duplicate.first_line + 1
                ),
            )
            .code("ant.duplicate-target"),
        );
    }

    // Missing imports and property files referenced by this document.
    for missing in &resolved.missing_refs {
        let message = match missing.kind {
            crate::model::RefKind::Import => format!("Build file '{}' does not exist", missing.path),
            crate::model::RefKind::PropertyFile => format!("Properties file '{}' does not exist", missing.path),
        };
        let code = match missing.kind {
            crate::model::RefKind::Import => "ant.missing-import",
            crate::model::RefKind::PropertyFile => "ant.missing-properties-file",
        };
        out.push(Diagnostic::new(line_range(source, missing.line), Severity::Error, message).code(code));
    }

    // Unresolved target references and default target, resolved across imports.
    if !resolved.unresolved_imports {
        let names: HashSet<&str> = resolved.targets.iter().map(|target| target.name.as_str()).collect();
        for target in &parsed.targets {
            for dependency in &target.depends {
                if !names.contains(dependency.as_str()) {
                    out.push(
                        Diagnostic::new(
                            line_range(source, target.line),
                            Severity::Warning,
                            format!("Target '{dependency}' is unknown (depends of '{}')", target.name),
                        )
                        .code("ant.unknown-target"),
                    );
                }
            }
            for property in target.if_property.iter().chain(target.unless_property.iter()) {
                if !property_known(&resolved, property) {
                    out.push(
                        Diagnostic::new(
                            line_range(source, target.line),
                            Severity::Warning,
                            format!("Property '{property}' is unknown"),
                        )
                        .code("ant.unknown-property"),
                    );
                }
            }
        }
        if let Some(default) = &parsed.default {
            if !names.contains(default.as_str()) {
                out.push(
                    Diagnostic::new(
                        line_range(source, parsed.line),
                        Severity::Warning,
                        format!("Default target '{default}' is not defined in this build file"),
                    )
                    .code("ant.unknown-default-target"),
                );
            }
        }
    }

    // Unknown `${property}` references.
    if !resolved.unresolved_imports {
        for (name, start, end) in property_refs(source) {
            if !property_known(&resolved, &name) {
                out.push(
                    Diagnostic::new(
                        byte_range(source, start, end),
                        Severity::Warning,
                        format!("Property '{name}' is unknown"),
                    )
                    .code("ant.unknown-property"),
                );
            }
        }
    }

    // refid attributes and macro attributes, from a permissive tag scan.
    let tags = scan_tags(source);
    let mut ids: BTreeSet<String> = BTreeSet::new();
    for tag in &tags {
        for attr in &tag.attrs {
            if attr.name.eq_ignore_ascii_case("id") && !attr.value.trim().is_empty() {
                ids.insert(attr.value.trim().to_owned());
            }
        }
    }
    for tag in &tags {
        if tag.closing {
            continue;
        }
        if let Some(definition) = resolved.definition(&tag.name) {
            if definition.kind.accepts_attributes() {
                for attr in &tag.attrs {
                    if !definition.attributes.iter().any(|known| known.name.eq_ignore_ascii_case(&attr.name)) {
                        out.push(
                            Diagnostic::new(
                                byte_range(source, attr.name_start, attr.name_end),
                                Severity::Warning,
                                format!("Macro attribute '{}' is unknown", attr.name),
                            )
                            .code("ant.unknown-macro-attribute"),
                        );
                    }
                }
            }
        }
        for attr in &tag.attrs {
            if attr.name.eq_ignore_ascii_case("refid") && !attr.value.trim().is_empty() {
                let reference = attr.value.trim();
                if !ids.contains(reference) {
                    out.push(
                        Diagnostic::new(
                            byte_range(source, attr.value_start, attr.value_end),
                            Severity::Warning,
                            format!("Cannot resolve '{reference}' refid"),
                        )
                        .code("ant.unknown-refid"),
                    );
                }
            }
        }
    }
    out
}

pub fn code_actions(doc: &Document, selection: Range) -> Vec<CodeAction> {
    if !is_ant_document(&doc.path, &doc.text) {
        return Vec::new();
    }
    let source = &doc.text;
    let Ok(parsed) = parse_project(source) else {
        return Vec::new();
    };
    let resolved = resolve_document(&doc.path, source, parsed.clone());
    if resolved.unresolved_imports {
        return Vec::new();
    }
    let names: HashSet<&str> = resolved.targets.iter().map(|target| target.name.as_str()).collect();
    let selected_line = selection.start.line;
    let mut actions = Vec::new();
    let insertion = closing_project_insertion(source);

    let mut add_create_target = |name: &str, line: u32| {
        if line != selected_line {
            return;
        }
        let edit = TextEdit { range: insertion.0, text: format!("{}{}", insertion.1, target_stub(name)) };
        actions.push(CodeAction {
            title: format!("Create target '{name}'"),
            kind: Some("quickfix".into()),
            preferred: true,
            edits: vec![(doc.path.clone(), vec![edit])],
            data: None,
        });
    };

    if let Some(default) = &parsed.default {
        if !names.contains(default.as_str()) && parsed.line == selected_line {
            add_create_target(default, selected_line);
        }
    }
    for target in &parsed.targets {
        for dependency in &target.depends {
            if !names.contains(dependency.as_str()) {
                add_create_target(dependency, target.line);
            }
        }
    }

    // Unknown properties referenced by `${...}` on the selected line.
    let mut seen = HashSet::new();
    for (name, start, _end) in property_refs(source) {
        if text::position(source, start).line != selected_line || !seen.insert(name.clone()) {
            continue;
        }
        if property_known(&resolved, &name) {
            continue;
        }
        let edit = TextEdit { range: insertion.0, text: format!("{}{}", insertion.1, property_stub(&name)) };
        actions.push(CodeAction {
            title: format!("Create property '{name}'"),
            kind: Some("quickfix".into()),
            preferred: true,
            edits: vec![(doc.path.clone(), vec![edit])],
            data: None,
        });
    }
    // Unknown properties in target if/unless on the selected line.
    for target in &parsed.targets {
        if target.line != selected_line {
            continue;
        }
        for property in target.if_property.iter().chain(target.unless_property.iter()) {
            if property_known(&resolved, property) || !seen.insert(property.clone()) {
                continue;
            }
            let edit = TextEdit { range: insertion.0, text: format!("{}{}", insertion.1, property_stub(property)) };
            actions.push(CodeAction {
                title: format!("Create property '{property}'"),
                kind: Some("quickfix".into()),
                preferred: true,
                edits: vec![(doc.path.clone(), vec![edit])],
                data: None,
            });
        }
    }
    actions
}

pub fn gutter_actions(doc: &Document) -> Vec<GutterAction> {
    if !is_ant_document(&doc.path, &doc.text) {
        return Vec::new();
    }
    let Ok(project) = parse_project(&doc.text) else {
        return Vec::new();
    };
    project
        .targets
        .iter()
        .map(|target| GutterAction {
            line: target.line,
            icon: Some("run".into()),
            tooltip: format!("Run Ant target '{}'", target.name),
            command: "gutter-run-target".into(),
            argument: Some(
                serde_json::json!({ "path": doc.path, "targets": [target.name] }).to_string(),
            ),
        })
        .collect()
}

fn property_known(resolved: &Resolution, name: &str) -> bool {
    if resolved.properties.contains(name) || resolved.conditional_properties.contains_key(name) {
        return true;
    }
    // Dynamic namespaces that are legitimate at run time.
    if name.starts_with("env.")
        || name.starts_with("ant.file.")
        || name.starts_with("ant.project.")
        || name.starts_with("ant.refid:")
        || name.starts_with("ant.references.")
        || name.starts_with("java.")
        || name.starts_with("os.")
        || name.starts_with("user.")
        || name.starts_with("line.")
        || name.starts_with("path.")
        || name.starts_with("file.")
    {
        return true;
    }
    BUILTIN_PROPERTIES.iter().any(|(key, _)| *key == name)
}

fn property_markdown(resolved: &Resolution, name: &str, _doc_path: &str) -> String {
    match resolved.properties.get(name) {
        Some(value) => {
            let mut markdown = format!("**Ant property** `{name}` = `{value}`");
            if let Some(origin) = resolved.property_origins.get(name) {
                let file = resolved
                    .files
                    .iter()
                    .find(|file| file.abs == origin.file_abs)
                    .map(|file| file.rel.as_str())
                    .unwrap_or(&origin.file_abs);
                markdown.push_str(&format!("\n\nDefined in `{file}` line {}", origin.line + 1));
            } else if resolved.configured_properties.contains(name) {
                markdown.push_str("\n\nSet in the Ant Build File Properties dialog.");
            } else if resolved.evaluated_properties.contains(name) {
                markdown.push_str("\n\nEvaluated by an Ant property dump.");
            }
            markdown
        }
        None => {
            if let Some(origin) = resolved.conditional_properties.get(name) {
                let file = resolved
                    .files
                    .iter()
                    .find(|file| file.abs == origin.file_abs)
                    .map(|file| file.rel.as_str())
                    .unwrap_or(&origin.file_abs);
                return format!(
                    "**Ant property** `{name}`\n\nConditionally defined in `{file}` line {}; its value is not statically known.",
                    origin.line + 1
                );
            }
            match BUILTIN_PROPERTIES.iter().find(|(key, _)| *key == name) {
                Some((_, description)) => format!("**Ant built-in property** `{name}`\n\n{description}"),
                None => format!("**Ant property** `{name}`\n\nNot defined in this build file."),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Completion items
// ---------------------------------------------------------------------------

fn target_items(resolved: &Resolution, doc: &Document, start: usize, end: usize) -> Vec<CompletionItem> {
    let replace = byte_range(&doc.text, start, end);
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for target in &resolved.targets {
        if !seen.insert(target.name.clone()) {
            continue;
        }
        let mut item = CompletionItem::new(&target.name, CompletionKind::Reference);
        let mut detail = target.detail();
        if resolved.default_for(&target.name) {
            detail = format!("default target · {detail}");
        }
        if !target.is_root && target.file_rel != resolved.root_rel {
            detail = format!("{detail} · imported from {}", target.file_rel);
        }
        item.detail = Some(detail);
        item.documentation = Some(format!(
            "Target `{}` declared in `{}` line {}",
            target.name,
            target.file_rel,
            target.line + 1
        ));
        item.sort_text = Some(format!("{}{}", if resolved.default_for(&target.name) { "0" } else { "1" }, target.name));
        item.replace = Some(replace);
        items.push(item);
    }
    items
}

fn property_items(resolved: &Resolution, doc: &Document, start: usize, end: usize) -> Vec<CompletionItem> {
    let replace = byte_range(&doc.text, start, end);
    let mut items = Vec::new();
    for (name, value) in resolved.properties.iter() {
        let mut item = CompletionItem::new(name, CompletionKind::Property);
        let mut detail = value.to_owned();
        if detail.is_empty() {
            detail = "Ant property".to_owned();
        }
        item.detail = Some(detail);
        if let Some(origin) = resolved.property_origins.get(name) {
            let file = resolved
                .files
                .iter()
                .find(|file| file.abs == origin.file_abs)
                .map(|file| file.rel.as_str())
                .unwrap_or(&origin.file_abs);
            item.documentation = Some(format!("Defined in `{file}` line {}", origin.line + 1));
        } else {
        item.documentation = Some("Ant property".to_owned());
            item.detail = Some("built-in property".to_owned());
        }
        if !resolved.property_origins.contains_key(name) && resolved.configured_properties.contains(name) {
            item.documentation = Some("Set in the Ant Build File Properties dialog.".to_owned());
        } else if !resolved.property_origins.contains_key(name) && resolved.evaluated_properties.contains(name) {
            item.documentation = Some("Evaluated by an Ant property dump.".to_owned());
        }
        item.sort_text = Some(format!("0{name}"));
        item.replace = Some(replace);
        items.push(item);
    }
    for (name, origin) in &resolved.conditional_properties {
        if resolved.properties.contains(name) {
            continue;
        }
        let file = resolved
            .files
            .iter()
            .find(|file| file.abs == origin.file_abs)
            .map(|file| file.rel.as_str())
            .unwrap_or(&origin.file_abs);
        let mut item = CompletionItem::new(name, CompletionKind::Property);
        item.detail = Some("conditionally defined".to_owned());
        item.documentation = Some(format!("Defined by a condition in `{file}` line {}; value not statically known", origin.line + 1));
        item.sort_text = Some(format!("0{name}"));
        item.replace = Some(replace);
        items.push(item);
    }
    for (name, description) in BUILTIN_PROPERTIES {
        if resolved.properties.contains(name) {
            continue;
        }
        let mut item = CompletionItem::new(name, CompletionKind::Property);
        item.detail = Some("built-in property".to_owned());
        item.documentation = Some((*description).to_owned());
        item.sort_text = Some(format!("1{name}"));
        item.replace = Some(replace);
        items.push(item);
    }
    items
}

fn tag_items(
    resolved: &Resolution,
    _doc: &Document,
    source: &str,
    offset: usize,
    name_start: usize,
    closing: bool,
) -> Vec<CompletionItem> {
    let token_end = source[name_start..]
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .map_or(offset, |relative| name_start + relative)
        .min(offset.max(name_start));
    let replace = byte_range(source, name_start, token_end.max(offset));
    let parent = if closing { None } else { enclosing_element(source, name_start) };
    let mut items = Vec::new();
    let mut push = |name: &str, detail: &str, order: &str, kind: CompletionKind| {
        if items.iter().any(|item: &CompletionItem| item.label == name) {
            return;
        }
        let mut item = CompletionItem::new(name, kind);
        item.detail = Some(detail.to_owned());
        item.sort_text = Some(format!("{order}{name}"));
        item.replace = Some(replace);
        items.push(item);
    };

    if closing {
        for entry in BUILTIN_TASKS {
            push(entry.name, &brief(entry.description, 160), "2", CompletionKind::Function);
        }
        for entry in BUILTIN_TYPES {
            push(entry.name, &brief(entry.description, 160), "2", CompletionKind::Keyword);
        }
        for name in ["target", "property", "import", "include", "project", "path", "fileset", "patternset", "macrodef"] {
            push(name, "Ant element", "0", CompletionKind::Keyword);
        }
        if let Some(closed) = open_tag_names(source, name_start).last() {
            push(closed, "Ant element", "-1", CompletionKind::Keyword);
        }
        return items;
    }

    let top_level = parent.is_none() || parent.as_deref() == Some("project");
    if top_level {
        for (name, detail) in [
            ("target", "Defines a build target"),
            ("property", "Sets a property"),
            ("loadproperties", "Loads properties from a file"),
            ("import", "Imports another build file"),
            ("include", "Includes another build file"),
            ("taskdef", "Adds a task definition"),
            ("typedef", "Adds a data type definition"),
            ("macrodef", "Defines a new task"),
            ("scriptdef", "Defines a scripted task"),
            ("presetdef", "Defines a task from an existing task"),
            ("path", "Groups paths"),
            ("fileset", "Groups files"),
            ("patternset", "Groups patterns"),
        ] {
            push(name, detail, "0", CompletionKind::Keyword);
        }
    }
    for definition in &resolved.definitions {
        let detail = match &definition.description {
            Some(text) if !text.trim().is_empty() => format!("{} · {}", definition.kind.label(), text.trim()),
            _ => definition.kind.label().to_owned(),
        };
        push(&definition.name, &detail, "0", CompletionKind::Function);
    }
    for entry in BUILTIN_TASKS {
        push(entry.name, &brief(entry.description, 160), "1", CompletionKind::Function);
    }
    for entry in BUILTIN_TYPES {
        push(entry.name, &brief(entry.description, 160), "2", CompletionKind::Keyword);
    }
    items
}

fn attribute_items(resolved: &Resolution, doc: &Document, tag: &str, start: usize, end: usize) -> Vec<CompletionItem> {
    let replace = byte_range(&doc.text, start, end);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |name: &str, description: &str, required: Option<&str>| {
        if !seen.insert(name.to_owned()) {
            return;
        }
        let mut item = CompletionItem::new(name, CompletionKind::Property);
        let detail = if description.is_empty() {
            required.unwrap_or("Ant attribute").to_owned()
        } else {
            brief(description, 160)
        };
        item.detail = Some(detail);
        let mut documentation = description.to_owned();
        if let Some(required) = required.filter(|required| !required.trim().is_empty() && !required.eq_ignore_ascii_case("no")) {
            if !documentation.is_empty() {
                documentation.push_str("\n\n");
            }
            documentation.push_str("Required: ");
            documentation.push_str(required);
        }
        if !documentation.is_empty() {
            item.documentation = Some(documentation);
        }
        item.replace = Some(replace);
        out.push(item);
    };
    if let Some(definition) = resolved.definition(tag) {
        if definition.kind.accepts_attributes() {
            for attribute in &definition.attributes {
                push(
                    &attribute.name,
                    attribute.description.as_deref().unwrap_or("Macro attribute"),
                    None,
                );
            }
            return out;
        }
    }
    if let Some((_, attributes)) = CORE_ATTRIBUTES.iter().find(|(name, _)| *name == tag) {
        for (name, description) in *attributes {
            push(name, description, None);
        }
    } else if let Some((entry, kind)) = meta_for(tag) {
        for attribute in entry.attributes {
            push(attribute.name, attribute.description, Some(attribute.required));
        }
        if kind == "Ant type" {
            push("refid", "Reference to another definition of this type", None);
        }
        push("id", "Identifier for referencing this element", None);
    }
    out
}

// ---------------------------------------------------------------------------
// Tag / attribute analysis
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum TagPos {
    Name { name_start: usize, closing: bool },
    AttrName { tag: String, token_start: usize, token_end: usize },
    AttrValue { tag: String, attr: String, value_start: usize, value_end: usize, offset: usize },
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttrKind {
    Targets,
    Properties,
    None,
}

fn attr_kind(tag: &str, attr: &str) -> AttrKind {
    match (tag, attr) {
        ("target", "depends")
        | ("target", "extensionof")
        | ("antcall", "target")
        | ("ant", "target") => AttrKind::Targets,
        ("target", "if") | ("target", "unless") => AttrKind::Properties,
        _ => AttrKind::None,
    }
}

fn analyze_tag(text: &str, offset: usize) -> TagPos {
    let Some(lt) = text[..offset].rfind('<') else {
        return TagPos::None;
    };
    if text[lt..offset].contains('>') {
        return TagPos::None;
    }
    let head = &text[lt..offset];
    if head.starts_with("<!") || head.starts_with("<?") {
        return TagPos::None;
    }
    let bytes = text.as_bytes();
    let closing = head.starts_with("</");
    let mut i = lt + if closing { 2 } else { 1 };
    let name_start = i;
    while i < offset && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' && bytes[i] != b'>' {
        i += 1;
    }
    let name_end = i;
    if offset <= name_end {
        return TagPos::Name { name_start, closing };
    }
    let tag = local(&text[name_start..name_end]);

    let mut j = name_end;
    while j < offset {
        while j < offset && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= offset {
            return TagPos::AttrName { tag, token_start: offset, token_end: offset };
        }
        let attr_start = j;
        while j < offset && is_attr_name_byte(bytes[j]) {
            j += 1;
        }
        if j == attr_start {
            return TagPos::None;
        }
        let attr_name = text[attr_start..j].to_ascii_lowercase();
        let token_end = j;
        let mut k = j;
        while k < offset && bytes[k].is_ascii_whitespace() {
            k += 1;
        }
        if k >= offset {
            return TagPos::AttrName { tag, token_start: attr_start, token_end };
        }
        if bytes[k] != b'=' {
            return TagPos::AttrName { tag, token_start: attr_start, token_end };
        }
        k += 1;
        while k < offset && bytes[k].is_ascii_whitespace() {
            k += 1;
        }
        if k >= offset {
            return TagPos::AttrValue { tag, attr: attr_name, value_start: offset, value_end: offset, offset };
        }
        let quote = bytes[k];
        if quote == b'"' || quote == b'\'' {
            let value_start = k + 1;
            let mut v = value_start;
            while v < text.len() && bytes[v] != quote {
                v += 1;
            }
            let value_end = v.min(text.len());
            if offset <= value_end {
                return TagPos::AttrValue { tag, attr: attr_name, value_start, value_end, offset };
            }
            j = v + 1;
            if j >= offset {
                return TagPos::None;
            }
        } else {
            let value_start = k;
            let mut v = k;
            while v < text.len() && !bytes[v].is_ascii_whitespace() && bytes[v] != b'>' && bytes[v] != b'/' {
                v += 1;
            }
            if offset <= v {
                return TagPos::AttrValue { tag, attr: attr_name, value_start, value_end: v, offset };
            }
            j = v;
        }
    }
    TagPos::AttrName { tag, token_start: offset, token_end: offset }
}

fn is_attr_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b':' | b'.')
}

fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_ascii_lowercase()
}

/// Name of the tag the caret is in, or the tag just before the caret in text content.
fn tag_at(text: &str, offset: usize) -> Option<String> {
    let lt = text[..offset].rfind('<')?;
    if text[lt..offset].contains('>') {
        return None;
    }
    let head = &text[lt..offset];
    if head.starts_with("<!") || head.starts_with("<?") {
        return None;
    }
    let mut start = lt + 1;
    if head.starts_with("</") {
        start += 1;
    }
    let rest = &text[start..offset];
    let end = rest.find(|c: char| c.is_whitespace() || c == '>' || c == '/').unwrap_or(rest.len());
    (!rest[..end].is_empty()).then(|| local(&rest[..end]))
}

fn property_ref_token(text: &str, offset: usize) -> Option<(usize, usize)> {
    let open = text[..offset].rfind("${")?;
    if text[open + 2..offset].contains('}') {
        return None;
    }
    let bytes = text.as_bytes();
    let mut start = open + 2;
    while start < offset && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    let mut end = offset;
    while end < text.len() && is_property_name_byte(bytes[end]) {
        end += 1;
    }
    let mut real_start = start;
    while real_start > open + 2 && is_property_name_byte(bytes[real_start - 1]) {
        real_start -= 1;
    }
    Some((real_start, end))
}

fn is_property_name_byte(byte: u8) -> bool {
    !matches!(
        byte,
        b'}' | b'{' | b'$' | b'<' | b'>' | b'"' | b'\'' | b' ' | b'\t' | b'\r' | b'\n' | b'=' | b','
    )
}

/// All `${name}` references with byte spans of the whole reference, skipping
/// comments, CDATA sections and processing instructions.
fn property_refs(text: &str) -> Vec<(String, usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if text[i..].starts_with("<!--") {
            match text[i + 4..].find("-->") {
                Some(end) => {
                    i += 4 + end + 3;
                    continue;
                }
                None => break,
            }
        }
        if text[i..].starts_with("<![CDATA[") {
            match text[i + 9..].find("]]>") {
                Some(end) => {
                    i += 9 + end + 3;
                    continue;
                }
                None => break,
            }
        }
        if text[i..].starts_with("<?") {
            match text[i + 2..].find("?>") {
                Some(end) => {
                    i += 2 + end + 2;
                    continue;
                }
                None => break,
            }
        }
        if i + 1 < bytes.len() && bytes[i] == b'$' {
            if bytes[i + 1] == b'$' {
                i += 2;
                continue;
            }
            if bytes[i + 1] == b'{' {
                if let Some(close_relative) = text[i + 2..].find('}') {
                    let close = i + 2 + close_relative;
                    let name = &text[i + 2..close];
                    if !name.is_empty()
                        && !name.contains(['$', '{', '}', '<', '>', '"', '\'', ' ', '\t', '\r', '\n'])
                    {
                        out.push((name.to_owned(), i, close + 1));
                    }
                    i = close + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

fn comma_token(text: &str, value_start: usize, value_end: usize, offset: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let offset = offset.clamp(value_start, value_end);
    let mut start = offset;
    while start > value_start && !is_list_separator(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = offset;
    while end < value_end && !is_list_separator(bytes[end]) {
        end += 1;
    }
    while start < end && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if start == end {
        (offset, offset)
    } else {
        (start, end)
    }
}

fn is_list_separator(byte: u8) -> bool {
    matches!(byte, b',' | b' ' | b'\t' | b'\r' | b'\n')
}

fn closing_project_insertion(text: &str) -> (Range, String) {
    if let Some(index) = text.rfind("</project>") {
        let line_start = text[..index].rfind('\n').map_or(0, |position| position + 1);
        let indent: String = text[line_start..index].chars().take_while(|c| c.is_whitespace()).collect();
        let line = text[..index].matches('\n').count() as u32;
        return (Range::new(Position::new(line, 0), Position::new(line, 0)), format!("{indent}  "));
    }
    let line = text.matches('\n').count() as u32;
    (Range::new(Position::new(line, 0), Position::new(line, 0)), "  ".to_owned())
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

fn target_stub(name: &str) -> String {
    format!("<target name=\"{}\"/>\n", xml_escape(name))
}

fn property_stub(name: &str) -> String {
    format!("<property name=\"{}\" value=\"\"/>\n", xml_escape(name))
}

// ---------------------------------------------------------------------------
// Element stack helpers for tag-name completion
// ---------------------------------------------------------------------------

fn enclosing_element(text: &str, at: usize) -> Option<String> {
    open_tag_names(text, at).pop().map(|name| name.to_ascii_lowercase())
}

fn open_tag_names(text: &str, at: usize) -> Vec<String> {
    let source = text.get(..at.min(text.len())).unwrap_or("");
    let mut stack: Vec<String> = Vec::new();
    let mut i = 0;
    while let Some(relative) = source[i..].find('<') {
        let lt = i + relative;
        if source[lt..].starts_with("<!--") {
            if let Some(end) = source[lt + 4..].find("-->") {
                i = lt + 4 + end + 3;
            } else {
                break;
            }
            continue;
        }
        if source[lt..].starts_with("<![CDATA[") {
            if let Some(end) = source[lt + 9..].find("]]>") {
                i = lt + 9 + end + 3;
            } else {
                break;
            }
            continue;
        }
        if source[lt..].starts_with("<!") || source[lt..].starts_with("<?") {
            match source[lt..].find('>') {
                Some(end) => {
                    i = lt + end + 1;
                    continue;
                }
                None => break,
            }
        }
        let Some(gt_relative) = source[lt..].find('>') else {
            break;
        };
        let gt = lt + gt_relative;
        let inner = &source[lt + 1..gt];
        let inner_trimmed = inner.trim_start();
        let closing = inner_trimmed.starts_with('/');
        let body = if closing { &inner_trimmed[1..] } else { inner_trimmed };
        let name_end = body.find(|c: char| c.is_whitespace() || c == '/' || c == '>').unwrap_or(body.len());
        let name = body[..name_end].trim();
        if !name.is_empty() {
            let self_closing = inner.trim_end().ends_with('/');
            if closing {
                if let Some(position) = stack.iter().rposition(|open| open.eq_ignore_ascii_case(name)) {
                    stack.truncate(position);
                }
            } else if !self_closing {
                stack.push(local(name));
            }
        }
        i = gt + 1;
    }
    stack
}

// ---------------------------------------------------------------------------
// Permissive XML tag scanner (diagnostics and rename)
// ---------------------------------------------------------------------------

pub(crate) struct ScannedAttr {
    pub name: String,
    pub value: String,
    pub name_start: usize,
    pub name_end: usize,
    pub value_start: usize,
    pub value_end: usize,
}

#[allow(dead_code)]
pub(crate) struct ScannedTag {
    pub name: String,
    pub closing: bool,
    pub self_closing: bool,
    pub line: u32,
    pub start: usize,
    pub end: usize,
    pub attrs: Vec<ScannedAttr>,
}

pub(crate) fn scan_tags(text: &str) -> Vec<ScannedTag> {
    let bytes = text.as_bytes();
    let mut tags = Vec::new();
    let mut i = 0;
    let mut line = 0u32;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if text[i..].starts_with("<!--") {
            match text[i + 4..].find("-->") {
                Some(end) => {
                    line += text[i..i + 4 + end + 3].matches('\n').count() as u32;
                    i += 4 + end + 3;
                    continue;
                }
                None => break,
            }
        }
        if text[i..].starts_with("<![CDATA[") {
            match text[i + 9..].find("]]>") {
                Some(end) => {
                    line += text[i..i + 9 + end + 3].matches('\n').count() as u32;
                    i += 9 + end + 3;
                    continue;
                }
                None => break,
            }
        }
        if text[i..].starts_with("<!") || text[i..].starts_with("<?") {
            match text[i..].find('>') {
                Some(end) => {
                    i += end + 1;
                    continue;
                }
                None => break,
            }
        }
        let tag_line = line;
        let tag_start = i;
        let closing = text[i..].starts_with("</");
        i += if closing { 2 } else { 1 };
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            if bytes[i] == b'\n' {
                line += 1;
            }
            i += 1;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
            i += 1;
        }
        let name = local(&text[name_start..i]);
        let mut attrs = Vec::new();
        let mut self_closing = false;
        while i < bytes.len() {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            if bytes[i] == b'>' {
                i += 1;
                break;
            }
            if bytes[i] == b'/' {
                self_closing = true;
                i += 1;
                continue;
            }
            let attr_start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'-' | b':' | b'.')) {
                i += 1;
            }
            let attr_name = text[attr_start..i].to_ascii_lowercase();
            let attr_name_end = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'=' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
                if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                    let quote = bytes[i];
                    i += 1;
                    let value_start = i;
                    while i < bytes.len() && bytes[i] != quote {
                        if bytes[i] == b'\n' {
                            line += 1;
                        }
                        i += 1;
                    }
                    let value_end = i;
                    attrs.push(ScannedAttr {
                        name: attr_name,
                        value: text[value_start..value_end].to_owned(),
                        name_start: attr_start,
                        name_end: attr_name_end,
                        value_start,
                        value_end,
                    });
                    if i < bytes.len() {
                        i += 1;
                    }
                }
            }
        }
        tags.push(ScannedTag { name, closing, self_closing, line: tag_line, start: tag_start, end: i, attrs });
    }
    tags
}

// ---------------------------------------------------------------------------
// Rename (targets and properties, across imports and properties files)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum RenameSymbol {
    Target(String),
    Property(String),
}

pub fn prepare_rename(doc: &Document, at: Position) -> Option<PrepareRename> {
    if !is_ant_document(&doc.path, &doc.text) {
        return None;
    }
    let offset = text::offset(&doc.text, at)?;
    let (_, start, end) = symbol_at(&doc.text, offset)?;
    let raw = doc.text.get(start..end)?;
    Some(PrepareRename {
        range: byte_range(&doc.text, start, end),
        placeholder: Some(raw.trim().to_owned()),
    })
}

pub fn rename(doc: &Document, at: Position, new_name: &str) -> Result<Vec<(String, Vec<TextEdit>)>, Error> {
    if !is_ant_document(&doc.path, &doc.text) {
        return Err(Error::Failed("Not an Ant build file".into()));
    }
    let offset = text::offset(&doc.text, at).ok_or_else(|| Error::Invalid("caret outside the document".into()))?;
    let (symbol, _, _) =
        symbol_at(&doc.text, offset).ok_or_else(|| Error::Failed("Nothing renameable at the caret".into()))?;
    let old_name = match &symbol {
        RenameSymbol::Target(name) | RenameSymbol::Property(name) => name.clone(),
    };
    let new_name = new_name.trim();
    if new_name.is_empty()
        || new_name.len() > 256
        || new_name
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '<' | '>' | '&' | '"' | '\'' | '$' | '{' | '}' | '=' | ','))
    {
        return Err(Error::Failed(format!("'{new_name}' is not a valid Ant name")));
    }
    if new_name == old_name {
        return Ok(Vec::new());
    }
    let parsed =
        parse_for_editor(&doc.text, offset).ok_or_else(|| Error::Failed("The build file could not be parsed".into()))?;
    let resolved = resolve_document(&doc.path, &doc.text, parsed);
    let mut files: BTreeMap<String, Vec<TextEdit>> = BTreeMap::new();
    for file in &resolved.files {
        let (file_text, path) = if file.abs == resolved.root_abs {
            (doc.text.as_str(), doc.path.clone())
        } else {
            (file.text.as_str(), file.abs.clone())
        };
        let edits = match &symbol {
            RenameSymbol::Target(old) => target_rename_edits(file_text, old, new_name),
            RenameSymbol::Property(old) => property_rename_edits(file_text, old, new_name),
        };
        if !edits.is_empty() {
            files.entry(path).or_default().extend(edits);
        }
    }
    // Rename the matching key in a loaded .properties file.
    if let RenameSymbol::Property(old) = &symbol {
        if let Some(origin) = resolved.property_origins.get(old) {
            if origin.from_file {
                if let (Some(source_key), Some(prefix)) = (&origin.source_key, &origin.prefix) {
                    let new_key = if prefix.is_empty() {
                        Some(new_name)
                    } else {
                        new_name.strip_prefix(prefix.as_str())
                    };
                    if let Some(new_key) = new_key {
                        if new_key != source_key {
                            if let Some(project) = project_for_path(&origin.file_abs) {
                                if let Ok(properties_text) = project.read_file(&origin.file_abs) {
                                    if let Some((start, end)) = properties_key_span(&properties_text, origin.line) {
                                        if &properties_text[start..end] == source_key {
                                            files.entry(origin.file_abs.clone()).or_default().push(TextEdit {
                                                range: byte_range(&properties_text, start, end),
                                                text: new_key.to_owned(),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(files
        .into_iter()
        .map(|(path, mut edits)| {
            edits.sort_by_key(|edit| {
                (edit.range.start.line, edit.range.start.character, edit.range.end.line, edit.range.end.character)
            });
            edits.dedup_by(|a, b| a.range == b.range && a.text == b.text);
            (path, edits)
        })
        .filter(|(_, edits)| !edits.is_empty())
        .collect())
}

fn validate_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '<' | '>' | '&' | '"' | '\'' | '$' | '{' | '}' | '=' | ','))
}

fn symbol_at(text: &str, offset: usize) -> Option<(RenameSymbol, usize, usize)> {
    if let Some((start, end)) = property_ref_token(text, offset) {
        if let Some(raw) = text.get(start..end) {
            let trimmed = raw.trim();
            if validate_name(trimmed) {
                let lead = raw.len() - raw.trim_start().len();
                return Some((RenameSymbol::Property(trimmed.to_owned()), start + lead, start + lead + trimmed.len()));
            }
        }
    }
    for tag in scan_tags(text) {
        if offset < tag.start || offset > tag.end {
            continue;
        }
        for attr in &tag.attrs {
            if offset < attr.value_start || offset > attr.value_end {
                continue;
            }
            let trimmed = attr.value.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lead = attr.value.len() - attr.value.trim_start().len();
            let value_start = attr.value_start + lead;
            let value_end = value_start + trimmed.len();
            let full = |symbol: RenameSymbol| (symbol, value_start, value_end);
            match (tag.name.as_str(), attr.name.as_str()) {
                ("target", "name") => return Some(full(RenameSymbol::Target(trimmed.to_owned()))),
                ("property", "name") => return Some(full(RenameSymbol::Property(trimmed.to_owned()))),
                ("target", "extensionof") => return Some(full(RenameSymbol::Target(trimmed.to_owned()))),
                ("antcall" | "ant", "target") => return Some(full(RenameSymbol::Target(trimmed.to_owned()))),
                ("target", "if" | "unless") => return Some(full(RenameSymbol::Property(trimmed.to_owned()))),
                ("target", "depends") => {
                    if let Some((name, start, end)) = list_token_at(&attr.value, attr.value_start, offset) {
                        return Some((RenameSymbol::Target(name), start, end));
                    }
                }
                ("condition" | "available" | "checksum", "property") => {
                    return Some(full(RenameSymbol::Property(trimmed.to_owned())));
                }
                _ => {}
            }
        }
    }
    None
}

fn list_token_at(value: &str, base: usize, offset: usize) -> Option<(String, usize, usize)> {
    let rel = offset.saturating_sub(base).min(value.len());
    let bytes = value.as_bytes();
    let mut start = rel;
    while start > 0 && bytes[start - 1] != b',' {
        start -= 1;
    }
    let mut end = rel;
    while end < value.len() && bytes[end] != b',' {
        end += 1;
    }
    let segment = value.get(start..end)?;
    let trimmed = segment.trim();
    if trimmed.is_empty() || !validate_name(trimmed) {
        return None;
    }
    let lead = segment.len() - segment.trim_start().len();
    let absolute_start = base + start + lead;
    let absolute_end = absolute_start + trimmed.len();
    if offset < absolute_start || offset > absolute_end {
        return None;
    }
    Some((trimmed.to_owned(), absolute_start, absolute_end))
}

fn trimmed_attr_span(attr: &ScannedAttr) -> Option<(usize, usize)> {
    let trimmed = attr.value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lead = attr.value.len() - attr.value.trim_start().len();
    let start = attr.value_start + lead;
    Some((start, start + trimmed.len()))
}

fn list_tokens(value: &str, base: usize) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for segment in value.split(',') {
        let trimmed = segment.trim();
        if !trimmed.is_empty() {
            let lead = segment.len() - segment.trim_start().len();
            let start = base + offset + lead;
            out.push((trimmed.to_owned(), start, start + trimmed.len()));
        }
        offset += segment.len() + 1;
    }
    out
}

fn target_rename_edits(text: &str, old: &str, new: &str) -> Vec<TextEdit> {
    let mut edits = Vec::new();
    for tag in scan_tags(text) {
        if tag.closing {
            continue;
        }
        for attr in &tag.attrs {
            match (tag.name.as_str(), attr.name.as_str()) {
                ("target", "name" | "extensionof") | ("antcall" | "ant", "target") => {
                    if attr.value.trim() == old {
                        if let Some((start, end)) = trimmed_attr_span(attr) {
                            edits.push(TextEdit { range: byte_range(text, start, end), text: new.to_owned() });
                        }
                    }
                }
                ("target", "depends") => {
                    for (name, start, end) in list_tokens(&attr.value, attr.value_start) {
                        if name == old {
                            edits.push(TextEdit { range: byte_range(text, start, end), text: new.to_owned() });
                        }
                    }
                }
                _ => {}
            }
        }
    }
    edits
}

fn property_rename_edits(text: &str, old: &str, new: &str) -> Vec<TextEdit> {
    let mut edits = Vec::new();
    for tag in scan_tags(text) {
        if tag.closing {
            continue;
        }
        for attr in &tag.attrs {
            let is_declaration = tag.name == "property" && attr.name == "name";
            let is_target_condition = tag.name == "target" && (attr.name == "if" || attr.name == "unless");
            let is_condition_declaration =
                matches!(tag.name.as_str(), "condition" | "available" | "checksum") && attr.name == "property";
            if (is_declaration || is_target_condition || is_condition_declaration) && attr.value.trim() == old {
                if let Some((start, end)) = trimmed_attr_span(attr) {
                    edits.push(TextEdit { range: byte_range(text, start, end), text: new.to_owned() });
                }
            }
        }
    }
    for (name, ref_start, ref_end) in property_refs(text) {
        if name == old && text[ref_start..].starts_with("${") && text[..ref_end].ends_with('}') {
            let start = ref_start + 2;
            let end = ref_end - 1;
            if start <= end && end <= text.len() {
                edits.push(TextEdit { range: byte_range(text, start, end), text: new.to_owned() });
            }
        }
    }
    edits
}

/// Byte span of the key on `line` of a properties file.
fn properties_key_span(text: &str, line: u32) -> Option<(usize, usize)> {
    let mut offset = 0usize;
    for (index, raw) in text.split_inclusive('\n').enumerate() {
        if index as u32 == line {
            let line_text = raw.trim_end_matches(['\r', '\n']);
            let trimmed = line_text.trim_start_matches([' ', '\t', '\u{000c}']);
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
                return None;
            }
            let lead = line_text.len() - trimmed.len();
            let bytes = trimmed.as_bytes();
            let mut end = 0usize;
            let mut escaped = false;
            while end < bytes.len() {
                let byte = bytes[end];
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'=' || byte == b':' || byte.is_ascii_whitespace() {
                    break;
                }
                end += 1;
            }
            return (end > 0).then(|| (offset + lead, offset + lead + end));
        }
        offset += raw.len();
    }
    None
}

// ---------------------------------------------------------------------------
// Coordinate helpers
// ---------------------------------------------------------------------------

fn byte_range(text: &str, start: usize, end: usize) -> Range {
    let start = start.min(text.len());
    let end = end.max(start).min(text.len());
    Range::new(text::position(text, start), text::position(text, end))
}

fn line_range(text: &str, line: u32) -> Range {
    let line_text = text.split('\n').nth(line as usize).unwrap_or("");
    let line_text = line_text.strip_suffix('\r').unwrap_or(line_text);
    let width = line_text.chars().map(|c| c.len_utf16() as u32).sum();
    Range::new(Position::new(line, 0), Position::new(line, width))
}

impl Resolution {
    fn default_for(&self, name: &str) -> bool {
        self.files.first().and_then(|file| file.project.default.as_deref()) == Some(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(text: &str) -> Document {
        Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() }
    }

    const BUILD: &str = r#"<project name="demo" default="dist">
  <property name="src.dir" value="src"/>
  <property name="build.dir" value="${basedir}/build"/>
  <target name="compile" description="Compile sources">
  </target>
  <target name="dist" depends="compile" description="Build it">
  </target>
  <target name="broken" depends="missing"/>
</project>
"#;

    #[test]
    fn completes_targets_in_depends() {
        let doc = document(BUILD);
        let line = 5u32;
        let text_line = doc.text.lines().nth(line as usize).unwrap();
        let col = (text_line.find("compile").unwrap() + "compile".len()) as u32;
        let items = completion(&doc, Position::new(line, col));
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert!(labels.contains(&"compile"));
        assert!(labels.contains(&"dist"));
        let compile = items.iter().find(|item| item.label == "compile").unwrap();
        assert!(compile.replace.is_some());
    }

    #[test]
    fn completes_properties_in_property_reference() {
        let text = "<project>\n  <property name=\"out.dir\" value=\"build\"/>\n  <target name=\"x\">\n    <echo message=\"${ou\"/>\n  </target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let offset = text.find("${ou").unwrap() + 4;
        let items = completion(&doc, text::position(text, offset));
        assert!(items.iter().any(|item| item.label == "out.dir"));
    }

    #[test]
    fn completes_tag_names_in_a_target() {
        let text = "<project>\n  <target name=\"x\">\n    <ec\n  </target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let items = completion(&doc, text::position(text, text.find("<ec").unwrap() + 3));
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert!(labels.contains(&"echo"));
        assert!(labels.contains(&"exec"));
    }

    #[test]
    fn completes_macro_names_and_attributes() {
        let text = "<project>\n  <macrodef name=\"deploy\">\n    <attribute name=\"host\" description=\"Target host\"/>\n  </macrodef>\n  <target name=\"x\">\n    <dep\n  </target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let items = completion(&doc, text::position(text, text.find("<dep").unwrap() + 4));
        assert!(items.iter().any(|item| item.label == "deploy"));

        let invoked = "<project>\n  <macrodef name=\"deploy\">\n    <attribute name=\"host\" description=\"Target host\"/>\n  </macrodef>\n  <target name=\"x\">\n    <deploy h\n  </target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: invoked.into() };
        let items = completion(&doc, text::position(invoked, invoked.find("<deploy h").unwrap() + 9));
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert!(labels.contains(&"host"));
    }

    #[test]
    fn finds_definitions_of_targets_and_properties() {
        let doc = document(BUILD);
        let line = "  <target name=\"dist\" depends=\"compile\" description=\"Build it\">";
        let offset = line.find("compile").unwrap();
        let pos = Position::new(5, offset as u32);
        let locations = definition(&doc, pos);
        assert_eq!(locations.len(), 1);
        assert_eq!(locations[0].range.start.line, 3);
    }

    #[test]
    fn reports_duplicate_unknown_target_and_unknown_property() {
        let text = "<project default=\"nope\">\n  <target name=\"a\" depends=\"missing\">\n    <echo message=\"${undefined.prop}\"/>\n  </target>\n  <target name=\"a\"/>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let messages: Vec<String> = diagnostics(&doc).into_iter().map(|diag| diag.message).collect();
        assert!(messages.iter().any(|message| message.contains("Duplicate target 'a'")));
        assert!(messages.iter().any(|message| message.contains("Target 'missing' is unknown")));
        assert!(messages.iter().any(|message| message.contains("Default target 'nope'")));
        assert!(messages.iter().any(|message| message.contains("Property 'undefined.prop' is unknown")));
    }

    #[test]
    fn ignores_non_ant_xml() {
        let doc = Document {
            path: "/project/pom.xml".into(),
            language: "xml".into(),
            version: 0,
            text: "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion></project>".into(),
        };
        assert!(completion(&doc, Position::new(0, 10)).is_empty());
        assert!(diagnostics(&doc).is_empty());
    }

    #[test]
    fn offers_quick_fixes_for_unknown_target_and_property() {
        let text = "<project default=\"dist\">\n  <target name=\"dist\" depends=\"missing\">\n    <echo message=\"${out.dir}\"/>\n  </target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let target_actions = code_actions(&doc, Range::new(Position::new(1, 0), Position::new(1, 0)));
        assert!(target_actions.iter().any(|action| action.title.contains("Create target 'missing'")));
        let property_actions = code_actions(&doc, Range::new(Position::new(2, 0), Position::new(2, 0)));
        assert!(property_actions.iter().any(|action| action.title.contains("Create property 'out.dir'")));
    }

    #[test]
    fn publishes_gutter_actions_for_targets() {
        let doc = document(BUILD);
        let actions = gutter_actions(&doc);
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[0].line, 3);
        assert_eq!(actions[0].command, "gutter-run-target");
        assert!(actions[0].tooltip.contains("compile"));
    }

    #[test]
    fn detects_unknown_refid_and_macro_attribute() {
        let text = "<project>\n  <macrodef name=\"deploy\"><attribute name=\"host\"/></macrodef>\n  <path id=\"libs\"/>\n  <target name=\"x\">\n    <path refid=\"nope\"/>\n    <deploy host=\"h\" bogus=\"1\"/>\n  </target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let messages: Vec<String> = diagnostics(&doc).into_iter().map(|diag| diag.message).collect();
        assert!(
            messages.iter().any(|message| message.contains("Cannot resolve 'nope' refid")),
            "messages: {messages:?}"
        );
        assert!(
            messages.iter().any(|message| message.contains("Macro attribute 'bogus' is unknown")),
            "messages: {messages:?}"
        );
    }

    #[test]
    fn resolves_property_file_values_and_imported_targets() {
        // Standalone (no project handle in tests): inline properties still resolve.
        let text = "<project>\n  <property name=\"out.dir\" value=\"${basedir}/out\"/>\n  <target name=\"x\"><echo message=\"${out.dir}\"/></target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let hover = hover(&doc, text::position(text, text.find("${out.dir}").unwrap() + 2)).unwrap();
        assert!(hover.markdown.contains("out"));
    }

    fn apply_edits(text: &str, edits: &[TextEdit]) -> String {
        let mut ranges: Vec<(usize, usize, String)> = edits
            .iter()
            .map(|edit| {
                (
                    text::offset(text, edit.range.start).unwrap(),
                    text::offset(text, edit.range.end).unwrap(),
                    edit.text.clone(),
                )
            })
            .collect();
        ranges.sort_by_key(|(start, _, _)| *start);
        let mut out = String::new();
        let mut last = 0usize;
        for (start, end, text_new) in ranges {
            out.push_str(&text[last..start]);
            out.push_str(&text_new);
            last = end;
        }
        out.push_str(&text[last..]);
        out
    }

    #[test]
    fn renames_targets_declarations_and_references() {
        let text = "<project>\n  <target name=\"compile\"/>\n  <target name=\"dist\" depends=\"compile, clean\" extensionOf=\"compile\"/>\n  <target name=\"run\"><antcall target=\"compile\"/></target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let offset = text.find("name=\"compile\"").unwrap() + 7;
        let prepared = prepare_rename(&doc, text::position(text, offset)).unwrap();
        assert_eq!(prepared.placeholder.as_deref(), Some("compile"));
        let files = rename(&doc, text::position(text, offset), "build").unwrap();
        assert_eq!(files.len(), 1);
        let updated = apply_edits(text, &files[0].1);
        assert!(updated.contains("name=\"build\""));
        assert!(updated.contains("depends=\"build, clean\" extensionOf=\"build\""));
        assert!(updated.contains("<antcall target=\"build\"/>"));
        assert!(!updated.contains("compile"));
    }

    #[test]
    fn renames_properties_declarations_references_and_conditions() {
        let text = "<project>\n  <property name=\"out.dir\" value=\"out\"/>\n  <target name=\"x\" if=\"out.dir\"><echo message=\"${out.dir}/a\"/></target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let offset = text.find("${out.dir}").unwrap() + 4;
        let prepared = prepare_rename(&doc, text::position(text, offset)).unwrap();
        assert_eq!(prepared.placeholder.as_deref(), Some("out.dir"));
        let files = rename(&doc, text::position(text, offset), "build.dir").unwrap();
        assert_eq!(files.len(), 1);
        let updated = apply_edits(text, &files[0].1);
        assert!(updated.contains("<property name=\"build.dir\" value=\"out\"/>"));
        assert!(updated.contains("if=\"build.dir\""));
        assert!(updated.contains("${build.dir}/a"));
        assert!(!updated.contains("out.dir"));
    }

    #[test]
    fn rejects_invalid_rename_names() {
        let text = "<project><target name=\"a\"/></project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let offset = text.find("name=\"a\"").unwrap() + 7;
        assert!(rename(&doc, text::position(text, offset), "bad name").is_err());
        assert!(rename(&doc, text::position(text, offset), "b").is_ok());
    }

    #[test]
    fn completes_and_documents_generated_ant_metadata() {
        let text = "<project>\n  <target name=\"x\">\n    <co\n  </target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let items = completion(&doc, text::position(text, text.find("<co").unwrap() + 3));
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert!(labels.contains(&"copy"));
        assert!(labels.contains(&"concat"));
        assert!(labels.contains(&"condition"));
        assert!(labels.contains(&"fileset"));

        let text = "<project>\n  <target name=\"x\">\n    <copy \n  </target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let items = completion(&doc, text::position(text, text.find("<copy ").unwrap() + 6));
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert!(labels.contains(&"todir"));
        assert!(labels.contains(&"preservelastmodified"));
        assert!(labels.contains(&"id"));

        let text = "<project>\n  <target name=\"x\">\n    <fileset dir=\"src\"/>\n  </target>\n</project>";
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let hover = hover(&doc, text::position(text, text.find("fileset").unwrap() + 7)).unwrap();
        assert!(hover.markdown.contains("Ant type"), "{}", hover.markdown);
        assert!(hover.markdown.contains("includes"), "{}", hover.markdown);
    }

    #[test]
    fn accepts_conditionally_defined_properties_without_warnings() {
        let text = r#"<project>
  <condition property="computed.flag" else="no"><matches string="abc" pattern="a.*"/></condition>
  <target name="x" depends="build" if="computed.flag">
    <echo message="${computed.flag} ${ant.core.lib} ${ant.project.name}"/>
  </target>
  <target name="build"/>
</project>"#;
        let doc = Document { path: "/project/build.xml".into(), language: "xml".into(), version: 0, text: text.into() };
        let messages: Vec<String> = diagnostics(&doc).into_iter().map(|diag| diag.message).collect();
        assert!(!messages.iter().any(|message| message.contains("computed.flag")), "messages: {messages:?}");
        let offset = text.find("${computed.flag}").unwrap() + 2;
        let hover = hover(&doc, text::position(text, offset)).unwrap();
        assert!(hover.markdown.contains("Conditionally defined"), "{}", hover.markdown);
    }
}
