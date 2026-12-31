//! A small, dependency-light model of an Apache Ant build file.
//!
//! It understands the parts an IDE needs for navigation and running targets:
//! the `<project>` attributes, `<target>` declarations, `<property>` names
//! and `<import>` / `<include>` files. Everything else in the file is ignored.

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

/// Names of build files we look for in a project.
pub const BUILD_FILE_NAMES: [&str; 3] = ["build.xml", "ant.xml", "build-ant.xml"];
/// Project configuration written by IntelliJ IDEA's Ant tool window.
pub const IDEA_ANT_CONFIG: &str = ".idea/ant.xml";

/// Whether `path` lives in IDE/VCS metadata rather than in the project's build.
pub fn is_ide_config_path(path: &str) -> bool {
    path.replace('\\', "/")
        .split('/')
        .any(|segment| segment.eq_ignore_ascii_case(".idea") || segment.eq_ignore_ascii_case(".git"))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AntProject {
    pub name: Option<String>,
    pub default: Option<String>,
    pub basedir: Option<String>,
    pub targets: Vec<AntTarget>,
    pub properties: Vec<AntProperty>,
    /// `<property file="...">` and `<loadproperties srcfile="...">` references.
    pub property_files: Vec<AntPropertyFile>,
    pub imports: Vec<AntImport>,
    /// `<macrodef>`, `<taskdef>`, `<typedef>`, `<presetdef>` and `<scriptdef>` declarations.
    pub definitions: Vec<AntDefinition>,
    /// Top-level `<condition property="...">` tasks, for static property evaluation.
    pub conditions: Vec<AntCondition>,
    /// Top-level `<path id="...">` definitions.
    pub paths: Vec<AntPathDef>,
    /// 0-based line of the `<project>` start tag.
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AntPathElement {
    pub location: Option<String>,
    pub path: Option<String>,
    pub refid: Option<String>,
    pub dir: Option<String>,
    pub includes: Option<String>,
    pub excludes: Option<String>,
}

impl AntPathElement {
    fn from_attrs(attrs: &[(String, String)]) -> Self {
        let get = |key: &str| {
            attrs
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, value)| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        Self {
            location: get("location"),
            path: get("path"),
            refid: get("refid"),
            dir: get("dir"),
            includes: get("includes"),
            excludes: get("excludes"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AntPathDef {
    pub id: String,
    pub elements: Vec<AntPathElement>,
    pub line: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AntCondition {
    pub property: Option<String>,
    pub value: Option<String>,
    pub else_value: Option<String>,
    pub children: Vec<ConditionNode>,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConditionNode {
    pub kind: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<ConditionNode>,
}

impl ConditionNode {
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AntTarget {
    pub name: String,
    pub description: Option<String>,
    pub depends: Vec<String>,
    pub if_property: Option<String>,
    pub unless_property: Option<String>,
    /// 0-based line of the `<target>` start tag.
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AntProperty {
    pub name: String,
    pub value: Option<String>,
    /// 0-based line of the `<property>` tag.
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AntImport {
    pub file: String,
    pub optional: bool,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AntPropertyFile {
    pub path: String,
    pub prefix: Option<String>,
    pub line: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefinitionKind {
    Macrodef,
    Taskdef,
    Typedef,
    Presetdef,
    Scriptdef,
}

impl DefinitionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Macrodef => "Ant macro",
            Self::Taskdef => "Ant task definition",
            Self::Typedef => "Ant type definition",
            Self::Presetdef => "Ant preset definition",
            Self::Scriptdef => "Ant scripted task",
        }
    }

    /// Attributes written on a macro invocation are validated for macrodefs,
    /// scriptdefs and presetdefs (taskdef/typedef only name a Java class).
    pub fn accepts_attributes(self) -> bool {
        matches!(self, Self::Macrodef | Self::Presetdef | Self::Scriptdef)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AntMacroAttribute {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AntDefinition {
    pub name: String,
    pub kind: DefinitionKind,
    pub attributes: Vec<AntMacroAttribute>,
    pub description: Option<String>,
    pub line: u32,
    pub classname: Option<String>,
    pub resource: Option<String>,
    pub file: Option<String>,
    pub classpath: Option<String>,
    pub classpathref: Option<String>,
    pub classpath_elements: Vec<AntPathElement>,
}

#[allow(dead_code)]
impl AntProject {
    pub fn target(&self, name: &str) -> Option<&AntTarget> {
        self.targets.iter().find(|target| target.name == name)
    }

    pub fn property(&self, name: &str) -> Option<&AntProperty> {
        self.properties.iter().find(|property| property.name == name)
    }

    pub fn definition(&self, name: &str) -> Option<&AntDefinition> {
        self.definitions.iter().find(|definition| definition.name == name)
    }
}

#[allow(dead_code)]
impl AntTarget {
    /// Short text shown after a target in completion lists and the tool window.
    pub fn detail(&self) -> String {
        match &self.description {
            Some(description) if !description.trim().is_empty() => description.trim().to_owned(),
            _ => "target".to_owned(),
        }
    }
}

/// Reads an Ant build file. Returns an error for XML that is not a build file
/// (a Maven POM, another root element, or malformed XML).
pub fn parse_project(text: &str) -> Result<AntProject, String> {
    parse_impl(text, false)
}

/// Tolerant variant for unsaved documents while typing: unclosed elements are
/// accepted, so targets and properties before the caret are still available.
pub fn parse_project_lenient(text: &str) -> Result<AntProject, String> {
    parse_impl(text, true)
}

#[derive(Default)]
struct ParserState {
    macro_index: Option<usize>,
    definition_index: Option<usize>,
    classpath_owner: Option<usize>,
    path_index: Option<usize>,
}

fn parse_impl(text: &str, lenient: bool) -> Result<AntProject, String> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = !lenient;

    let mut project: Option<AntProject> = None;
    let mut depth: usize = 0;
    let mut state = ParserState::default();

    loop {
        let event_start = reader.buffer_position() as usize;
        let event = reader
            .read_event()
            .map_err(|error| format!("XML parse error: {error}"))?;
        let event_end = reader.buffer_position() as usize;

        match event {
            Event::Start(element) => {
                let line = line_of(text, event_start, event_end);
                on_element(&mut project, &mut state, &element, depth, line, true)?;
                depth += 1;
            }
            Event::Empty(element) => {
                let line = line_of(text, event_start, event_end);
                on_element(&mut project, &mut state, &element, depth, line, false)?;
            }
            Event::End(element) => {
                depth = depth.saturating_sub(1);
                let name = local_name(element.name().as_ref());
                if depth == 1 {
                    match name.as_str() {
                        "macrodef" | "scriptdef" | "presetdef" => state.macro_index = None,
                        "taskdef" | "typedef" => {
                            state.definition_index = None;
                            state.classpath_owner = None;
                        }
                        "path" => state.path_index = None,
                        _ => {}
                    }
                } else if depth == 2 && name == "classpath" {
                    state.classpath_owner = None;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    let mut project = project.ok_or_else(|| "not an Ant build file: no <project> root element".to_owned())?;
    project.conditions = parse_conditions(text, lenient).unwrap_or_default();
    Ok(project)
}

/// Parses a document for editor features at `offset`, where the markup around
/// the caret may be incomplete. Falls back to parsing a copy without the
/// incomplete tag or with unclosed elements allowed.
pub fn parse_for_editor(text: &str, offset: usize) -> Option<AntProject> {
    if let Ok(project) = parse_project(text) {
        return Some(project);
    }
    let offset = offset.min(text.len());
    if let Some(lt) = text[..offset].rfind('<') {
        let next_lt = text[lt + 1..].find('<').map_or(text.len(), |index| lt + 1 + index);
        let repaired = format!("{}{}", &text[..lt], &text[next_lt..]);
        if let Ok(project) = parse_project_lenient(&repaired) {
            return Some(project);
        }
    }
    parse_project_lenient(text).ok()
}

fn on_element(
    project: &mut Option<AntProject>,
    state: &mut ParserState,
    element: &BytesStart<'_>,
    depth: usize,
    line: u32,
    is_start: bool,
) -> Result<(), String> {
    let name = local_name(element.name().as_ref());
    let mut attrs = Vec::new();
    collect_attributes(element, &mut attrs);
    let get = |key: &str| {
        attrs
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.clone())
    };

    if depth == 0 {
        if name != "project" {
            return Err(format!("not an Ant build file: root element is <{name}>"));
        }
        let namespace_is_maven = attrs.iter().any(|(key, value)| {
            key == "xmlns" && value.to_ascii_lowercase().contains("maven")
        });
        if namespace_is_maven {
            return Err("not an Ant build file: this is a Maven POM".to_owned());
        }
        *project = Some(AntProject {
            name: get("name"),
            default: get("default"),
            basedir: get("basedir"),
            line,
            ..AntProject::default()
        });
        return Ok(());
    }

    let Some(project) = project.as_mut() else {
        return Ok(());
    };

    // Inside a macro definition, only its declared attributes/elements matter.
    if let Some(index) = state.macro_index {
        if depth == 2 && (name == "attribute" || name == "element") {
            if let Some(attribute_name) = get("name").filter(|name| !name.trim().is_empty()) {
                if let Some(definition) = project.definitions.get_mut(index) {
                    let fallback = (name == "element").then(|| "Nested element".to_owned());
                    definition.attributes.push(AntMacroAttribute {
                        name: attribute_name.trim().to_owned(),
                        description: get("description").or(fallback),
                    });
                }
            }
        }
        return Ok(());
    }

    // Nested elements of an inline <classpath> inside taskdef/typedef.
    if let Some(owner) = state.classpath_owner {
        if depth == 3 && matches!(name.as_str(), "pathelement" | "path" | "fileset") {
            if let Some(definition) = project.definitions.get_mut(owner) {
                let element = AntPathElement::from_attrs(&attrs);
                if has_path_values(&element) {
                    definition.classpath_elements.push(element);
                }
            }
        }
        return Ok(());
    }

    // Nested elements of a top-level <path id="...">.
    if let Some(index) = state.path_index {
        if depth == 2 && matches!(name.as_str(), "pathelement" | "path" | "fileset") {
            if let Some(path) = project.paths.get_mut(index) {
                let element = AntPathElement::from_attrs(&attrs);
                if has_path_values(&element) {
                    path.elements.push(element);
                }
            }
        }
        return Ok(());
    }

    // Inline <classpath> (and its children) inside taskdef/typedef.
    if let Some(index) = state.definition_index {
        if depth == 2 && name == "classpath" {
            if let Some(definition) = project.definitions.get_mut(index) {
                let element = AntPathElement::from_attrs(&attrs);
                if has_path_values(&element) {
                    definition.classpath_elements.push(element);
                }
            }
            if is_start {
                state.classpath_owner = Some(index);
            }
        }
        return Ok(());
    }

    if depth > 1 {
        // Property tasks are valid inside targets too; record them for completion and hover.
        if name == "property" {
            if let Some(property_name) = get("name").filter(|name| !name.trim().is_empty()) {
                project.properties.push(AntProperty {
                    name: property_name.trim().to_owned(),
                    value: get("value").or_else(|| get("location")),
                    line,
                });
            } else if let Some(file) = get("file").filter(|file| !file.trim().is_empty()) {
                project.property_files.push(AntPropertyFile {
                    path: file.trim().to_owned(),
                    prefix: get("prefix"),
                    line,
                });
            }
        } else if name == "loadproperties" {
            if let Some(file) = get("srcfile").or_else(|| get("file")).filter(|file| !file.trim().is_empty()) {
                project.property_files.push(AntPropertyFile {
                    path: file.trim().to_owned(),
                    prefix: None,
                    line,
                });
            }
        }
        return Ok(());
    }

    match name.as_str() {
        "target" => {
            let Some(target_name) = get("name").filter(|name| !name.trim().is_empty()) else {
                return Ok(());
            };
            let depends = get("depends")
                .map(|depends| {
                    depends
                        .split(',')
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            project.targets.push(AntTarget {
                name: target_name.trim().to_owned(),
                description: get("description"),
                depends,
                if_property: get("if"),
                unless_property: get("unless"),
                line,
            });
        }
        "property" => {
            if let Some(property_name) = get("name").filter(|name| !name.trim().is_empty()) {
                project.properties.push(AntProperty {
                    name: property_name.trim().to_owned(),
                    value: get("value").or_else(|| get("location")),
                    line,
                });
            } else if let Some(file) = get("file").filter(|file| !file.trim().is_empty()) {
                project.property_files.push(AntPropertyFile {
                    path: file.trim().to_owned(),
                    prefix: get("prefix"),
                    line,
                });
            }
        }
        "loadproperties" => {
            if let Some(file) = get("srcfile").or_else(|| get("file")).filter(|file| !file.trim().is_empty()) {
                project.property_files.push(AntPropertyFile {
                    path: file.trim().to_owned(),
                    prefix: None,
                    line,
                });
            }
        }
        "import" | "include" => {
            if let Some(file) = get("file").filter(|file| !file.trim().is_empty()) {
                let optional = get("optional")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes"));
                project.imports.push(AntImport {
                    file: file.trim().to_owned(),
                    optional,
                    line,
                });
            }
        }
        "macrodef" | "scriptdef" | "taskdef" | "typedef" | "presetdef" => {
            let kind = match name.as_str() {
                "macrodef" => DefinitionKind::Macrodef,
                "scriptdef" => DefinitionKind::Scriptdef,
                "taskdef" => DefinitionKind::Taskdef,
                "typedef" => DefinitionKind::Typedef,
                _ => DefinitionKind::Presetdef,
            };
            let defined_name = get("name").filter(|name| !name.trim().is_empty());
            let classname = get("classname").filter(|value| !value.trim().is_empty());
            let resource = get("resource").filter(|value| !value.trim().is_empty());
            let file = get("file").filter(|value| !value.trim().is_empty());
            let classpath = get("classpath").filter(|value| !value.trim().is_empty());
            let classpathref = get("classpathref").filter(|value| !value.trim().is_empty());
            let has_descriptor = classname.is_some()
                || resource.is_some()
                || file.is_some()
                || classpath.is_some()
                || classpathref.is_some();
            if defined_name.is_some() || (matches!(kind, DefinitionKind::Taskdef | DefinitionKind::Typedef) && has_descriptor) {
                project.definitions.push(AntDefinition {
                    name: defined_name.map(|name| name.trim().to_owned()).unwrap_or_default(),
                    kind,
                    attributes: Vec::new(),
                    description: get("description"),
                    line,
                    classname,
                    resource,
                    file,
                    classpath,
                    classpathref,
                    classpath_elements: Vec::new(),
                });
                if is_start {
                    let index = project.definitions.len() - 1;
                    match kind {
                        DefinitionKind::Macrodef | DefinitionKind::Scriptdef | DefinitionKind::Presetdef => {
                            state.macro_index = Some(index);
                        }
                        DefinitionKind::Taskdef | DefinitionKind::Typedef => {
                            state.definition_index = Some(index);
                        }
                    }
                }
            }
        }
        "path" => {
            if let Some(id) = get("id").filter(|id| !id.trim().is_empty()) {
                let mut elements = Vec::new();
                let element = AntPathElement::from_attrs(&attrs);
                if has_path_values(&element) {
                    elements.push(element);
                }
                project.paths.push(AntPathDef { id: id.trim().to_owned(), elements, line });
                if is_start {
                    state.path_index = Some(project.paths.len() - 1);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn has_path_values(element: &AntPathElement) -> bool {
    element.location.is_some()
        || element.path.is_some()
        || element.refid.is_some()
        || element.dir.is_some()
}

fn attrs_of(element: &BytesStart<'_>) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    collect_attributes(element, &mut attrs);
    attrs
}

fn attr_value(attrs: &[(String, String)], key: &str) -> Option<String> {
    attrs
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.clone())
}

struct ConditionCapture {
    start_depth: usize,
    condition: AntCondition,
    stack: Vec<ConditionNode>,
}

fn attach_condition_node(capture: &mut ConditionCapture, node: ConditionNode) {
    match capture.stack.last_mut() {
        Some(parent) => parent.children.push(node),
        None => capture.condition.children.push(node),
    }
}

fn condition_node(kind: String, attrs: &[(String, String)]) -> ConditionNode {
    ConditionNode { kind, attrs: attrs.to_vec(), children: Vec::new() }
}

/// Parses top-level `<condition property="...">` tasks into a small element tree.
fn parse_conditions(text: &str, lenient: bool) -> Result<Vec<AntCondition>, String> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = !lenient;
    let mut depth = 0usize;
    let mut capture: Option<ConditionCapture> = None;
    let mut out = Vec::new();
    loop {
        let event_start = reader.buffer_position() as usize;
        let event = reader
            .read_event()
            .map_err(|error| format!("XML parse error: {error}"))?;
        let event_end = reader.buffer_position() as usize;
        match event {
            Event::Start(element) => {
                let name = local_name(element.name().as_ref());
                let attrs = attrs_of(&element);
                if capture.is_none() && depth == 1 && name == "condition" {
                    capture = Some(ConditionCapture {
                        start_depth: depth,
                        condition: AntCondition {
                            property: attr_value(&attrs, "property").filter(|value| !value.trim().is_empty()),
                            value: attr_value(&attrs, "value"),
                            else_value: attr_value(&attrs, "else"),
                            children: Vec::new(),
                            line: line_of(text, event_start, event_end),
                        },
                        stack: Vec::new(),
                    });
                } else if let Some(cap) = capture.as_mut() {
                    cap.stack.push(condition_node(name, &attrs));
                }
                depth += 1;
            }
            Event::Empty(element) => {
                let name = local_name(element.name().as_ref());
                let attrs = attrs_of(&element);
                if capture.is_none() && depth == 1 && name == "condition" {
                    out.push(AntCondition {
                        property: attr_value(&attrs, "property").filter(|value| !value.trim().is_empty()),
                        value: attr_value(&attrs, "value"),
                        else_value: attr_value(&attrs, "else"),
                        children: Vec::new(),
                        line: line_of(text, event_start, event_end),
                    });
                } else if let Some(cap) = capture.as_mut() {
                    attach_condition_node(cap, condition_node(name, &attrs));
                }
            }
            Event::End(element) => {
                depth = depth.saturating_sub(1);
                if let Some(cap) = capture.as_mut() {
                    let name = local_name(element.name().as_ref());
                    if depth == cap.start_depth && name == "condition" {
                        if let Some(done) = capture.take() {
                            out.push(done.condition);
                        }
                    } else if let Some(node) = cap.stack.pop() {
                        attach_condition_node(cap, node);
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

fn collect_attributes(element: &BytesStart<'_>, out: &mut Vec<(String, String)>) {
    let mut attrs = element.attributes();
    attrs.with_checks(false);
    for attr in attrs.flatten() {
        let key = local_name(attr.key.as_ref());
        let value = attr
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map(|value| value.into_owned())
            .unwrap_or_else(|_| attr.value.to_string());
        out.push((key, value));
    }
}

fn local_name(raw: &str) -> String {
    let local = raw.rsplit(':').next().unwrap_or(raw);
    local.to_ascii_lowercase()
}

/// 0-based line of the first `<` in the just-read event, which for a tag event
/// is the start of the tag itself.
fn line_of(text: &str, event_start: usize, event_end: usize) -> u32 {
    let start = event_start.min(text.len());
    let end = event_end.min(text.len()).max(start);
    let at = text
        .get(start..end)
        .and_then(|slice| slice.find('<'))
        .map_or(start, |offset| start + offset);
    text.as_bytes()[..at].iter().filter(|byte| **byte == b'\n').count() as u32
}

/// Whether `path` is one of the conventional Ant build file names.
pub fn has_build_file_name(path: &str) -> bool {
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    BUILD_FILE_NAMES.iter().any(|name| file_name.eq_ignore_ascii_case(name))
}

/// Whether a document should be treated as an Ant build file by editor
/// features. Conventional names always qualify (a broken `build.xml` still
/// gets diagnostics); other XML only when it parses as an Ant project.
pub fn is_ant_document(path: &str, text: &str) -> bool {
    if is_ide_config_path(path) {
        return false;
    }
    if has_build_file_name(path) {
        return true;
    }
    if !text.contains("<project") {
        return false;
    }
    parse_project(text)
        .map(|project| project.default.is_some() || !project.targets.is_empty())
        .unwrap_or(false)
}

/// Reads the build-file URLs registered in an IntelliJ/OpenIDEA `.idea/ant.xml`.
///
/// Only `<buildFile url="…">` entries inside the `AntConfiguration` component
/// are returned; a plain `.idea/ant.xml` has no Ant targets of its own.
pub fn parse_ant_configuration(text: &str) -> Vec<String> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(true);
    let mut urls = Vec::new();
    let mut depth: usize = 0;
    let mut ant_component: Option<usize> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                let local = local_name(element.name().as_ref());
                if local == "component"
                    && attr_ci(&element, "name").is_some_and(|name| name.eq_ignore_ascii_case("AntConfiguration"))
                {
                    ant_component = Some(depth);
                } else if ant_component.is_some() && local == "buildfile" {
                    if let Some(url) = attr_ci(&element, "url") {
                        urls.push(url);
                    }
                }
                depth += 1;
            }
            Ok(Event::Empty(element)) => {
                let local = local_name(element.name().as_ref());
                if ant_component.is_some() && local == "buildfile" {
                    if let Some(url) = attr_ci(&element, "url") {
                        urls.push(url);
                    }
                }
            }
            Ok(Event::End(_)) => {
                depth = depth.saturating_sub(1);
                if ant_component == Some(depth) {
                    ant_component = None;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    urls
}

fn attr_ci(element: &BytesStart<'_>, key: &str) -> Option<String> {
    let mut attrs = element.attributes();
    attrs.with_checks(false);
    for attr in attrs.flatten() {
        if attr.key.as_ref().eq_ignore_ascii_case(key) {
            return Some(
                attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map(|value| value.into_owned())
                    .unwrap_or_else(|_| attr.value.to_string()),
            );
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILD: &str = r#"<?xml version="1.0"?>
<project name="demo" default="dist" basedir=".">
  <!-- targets -->
  <property name="src.dir" value="src"/>
  <property name="build.dir" location="build"/>
  <property file="local.properties"/>
  <import file="common.xml"/>
  <target name="clean" description="Clean output">
    <delete dir="${build.dir}"/>
  </target>
  <target name="compile" depends="clean" if="compile.enabled">
    <javac srcdir="${src.dir}" destdir="${build.dir}"/>
  </target>
  <target name="dist" depends="compile, clean" description="Build distribution">
    <jar destfile="dist/demo.jar"/>
  </target>
</project>
"#;

    #[test]
    fn parses_project_and_targets() {
        let project = parse_project(BUILD).unwrap();
        assert_eq!(project.name.as_deref(), Some("demo"));
        assert_eq!(project.default.as_deref(), Some("dist"));
        assert_eq!(project.basedir.as_deref(), Some("."));
        let target_names: Vec<&str> = project.targets.iter().map(|target| target.name.as_str()).collect();
        assert_eq!(target_names, ["clean", "compile", "dist"]);
        let dist = project.target("dist").unwrap();
        assert_eq!(dist.depends, ["compile", "clean"]);
        assert_eq!(dist.description.as_deref(), Some("Build distribution"));
        assert_eq!(dist.line, 13);
        assert_eq!(project.target("compile").unwrap().if_property.as_deref(), Some("compile.enabled"));
        assert_eq!(project.property("src.dir").unwrap().value.as_deref(), Some("src"));
        assert_eq!(project.property("build.dir").unwrap().value.as_deref(), Some("build"));
        assert_eq!(project.imports.len(), 1);
        assert_eq!(project.imports[0].file, "common.xml");
        assert!(!project.imports[0].optional);
    }

    #[test]
    fn tracks_lines_of_start_tags() {
        let project = parse_project(BUILD).unwrap();
        assert_eq!(project.line, 1);
        assert_eq!(project.target("clean").unwrap().line, 7);
        assert_eq!(project.target("compile").unwrap().line, 10);
    }

    #[test]
    fn rejects_maven_poms_and_other_roots() {
        let pom = r#"<project xmlns="http://maven.apache.org/POM/4.0.0"><modelVersion>4.0.0</modelVersion></project>"#;
        assert!(parse_project(pom).is_err());
        assert!(!is_ant_document("pom.xml", pom));
        assert!(parse_project("<configuration><a/></configuration>").is_err());
        assert!(parse_project("<project><target name='x'/></project>").is_ok());
    }

    #[test]
    fn recognizes_ant_documents() {
        assert!(is_ant_document("build.xml", ""));
        assert!(!is_ant_document("pom.xml", "<project><modelVersion>4.0.0</modelVersion></project>"));
        assert!(!is_ant_document(".idea/ant.xml", "<project version='4'><component name='AntConfiguration'/></project>"));
        assert!(is_ant_document("custom.xml", "<project default='all'><target name='all'/></project>"));
        assert!(is_ant_document("custom.xml", "<project name='x'><target name='all'/></project>"));
        assert!(!is_ant_document("layout.xml", "<project name='x'><node/></project>"));
    }

    #[test]
    fn empty_elements_are_parsed() {
        let project = parse_project(r#"<project default="all"><target name="all" depends="a,b"/><property name="x" value="1"/></project>"#).unwrap();
        let target = project.target("all").unwrap();
        assert_eq!(target.depends, ["a", "b"]);
        assert_eq!(project.property("x").unwrap().value.as_deref(), Some("1"));
    }

    #[test]
    fn optional_imports_are_flagged() {
        let project = parse_project(r#"<project><import file="missing.xml" optional="true"/></project>"#).unwrap();
        assert!(project.imports[0].optional);
    }

    #[test]
    fn parses_conditions_paths_and_taskdef_classpaths() {
        let text = r#"<project default="all">
  <path id="libs">
    <pathelement location="lib/a.jar"/>
    <fileset dir="lib" includes="*.jar"/>
  </path>
  <condition property="is.ci" value="yes" else="no">
    <and>
      <equals arg1="${mode}" arg2="ci"/>
      <isset property="mode"/>
      <not><isset property="missing"/></not>
    </and>
  </condition>
  <condition property="plain" value="ok"/>
  <taskdef resource="com/example/antlib.xml" classpathref="libs">
    <classpath><pathelement location="extra.jar"/></classpath>
  </taskdef>
  <taskdef resource="antlib.xml">
    <classpath><fileset dir="lib" includes="**/*.jar"/></classpath>
  </taskdef>
  <target name="all"/>
</project>"#;
        let project = parse_project(text).unwrap();
        assert_eq!(project.conditions.len(), 2);
        let condition = &project.conditions[0];
        assert_eq!(condition.property.as_deref(), Some("is.ci"));
        assert_eq!(condition.value.as_deref(), Some("yes"));
        assert_eq!(condition.else_value.as_deref(), Some("no"));
        assert_eq!(condition.children.len(), 1);
        assert_eq!(condition.children[0].kind, "and");
        assert_eq!(condition.children[0].children.len(), 3);
        assert_eq!(condition.children[0].children[2].kind, "not");
        assert_eq!(condition.children[0].children[2].children[0].kind, "isset");
        assert_eq!(project.conditions[1].line, 12);
        assert!(project.conditions[1].children.is_empty());

        assert_eq!(project.paths.len(), 1);
        assert_eq!(project.paths[0].id, "libs");
        assert_eq!(project.paths[0].elements.len(), 2);
        assert_eq!(project.paths[0].elements[0].location.as_deref(), Some("lib/a.jar"));
        assert_eq!(project.paths[0].elements[1].dir.as_deref(), Some("lib"));
        assert_eq!(project.paths[0].elements[1].includes.as_deref(), Some("*.jar"));

        let taskdefs: Vec<&AntDefinition> = project
            .definitions
            .iter()
            .filter(|definition| definition.kind == DefinitionKind::Taskdef)
            .collect();
        assert_eq!(taskdefs.len(), 2);
        assert!(taskdefs[0].name.is_empty());
        assert_eq!(taskdefs[0].resource.as_deref(), Some("com/example/antlib.xml"));
        assert_eq!(taskdefs[0].classpathref.as_deref(), Some("libs"));
        assert!(taskdefs[0]
            .classpath_elements
            .iter()
            .any(|element| element.location.as_deref() == Some("extra.jar")));
        assert!(taskdefs[1]
            .classpath_elements
            .iter()
            .any(|element| element.dir.as_deref() == Some("lib") && element.includes.as_deref() == Some("**/*.jar")));
    }

    #[test]
    fn reads_build_files_from_idea_ant_configuration() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="AntConfiguration">
    <defaultAnt bundledAnt="true" />
    <buildFile url="file://$PROJECT_DIR$/build-idea.xml" />
    <buildFile url="file://$PROJECT_DIR$/sub/build.xml" />
  </component>
  <component name="Other"><buildFile url="file://$PROJECT_DIR$/ignored.xml" /></component>
</project>"#;
        assert_eq!(
            parse_ant_configuration(xml),
            vec!["file://$PROJECT_DIR$/build-idea.xml", "file://$PROJECT_DIR$/sub/build.xml"]
        );
        assert!(parse_ant_configuration("<project version='4'/>").is_empty());
    }
}
