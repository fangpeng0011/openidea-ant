//! Project-level Ant model: resolve build files, imports, properties,
//! macro definitions and targets. Used by the tool window, run configurations
//! and all editor providers.

use crate::ant::{
    AntCondition, AntDefinition, AntMacroAttribute, AntPathDef, AntPathElement, AntProject, AntProperty,
    AntPropertyFile, ConditionNode, DefinitionKind, BUILD_FILE_NAMES, IDEA_ANT_CONFIG, is_ide_config_path,
    parse_ant_configuration,
};
use crate::antlib::{parse_antlib, parse_antlib_properties, AntlibDefinition};
use crate::properties::{parse_properties_lines, PropertyTable};
use openidea_plugin::Project;
use std::collections::{BTreeMap, BTreeSet};

/// At most this many build files are listed for one project.
pub const MAX_BUILD_FILES: usize = 100;
const MAX_IMPORT_FILES: usize = 48;
const GLOBS: [&str; 6] = [
    "build.xml",
    "**/build.xml",
    "ant.xml",
    "**/ant.xml",
    "build-ant.xml",
    "**/build-ant.xml",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildFile {
    /// Project-relative path with `/` separators.
    pub rel: String,
    /// Absolute path as the host reported it (used to open the file).
    pub abs: String,
    pub name: Option<String>,
    pub default_target: Option<String>,
    pub error: Option<String>,
    /// Resolved targets (own and imported), first declaration per name.
    pub targets: Vec<TargetEntry>,
    pub imports: Vec<String>,
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetEntry {
    pub name: String,
    pub description: Option<String>,
    pub depends: Vec<String>,
    pub line: u32,
    /// `None` for targets of the build file itself, otherwise the imported
    /// file's project-relative path.
    pub origin: Option<String>,
}

impl TargetEntry {
    fn from_resolved(target: &ResolvedTarget, root_rel: &str) -> Self {
        Self {
            name: target.name.clone(),
            description: target.description.clone(),
            depends: target.depends.clone(),
            line: target.line,
            origin: (!target.is_root && target.file_rel != root_rel).then(|| target.file_rel.clone()),
        }
    }

    pub fn detail(&self) -> String {
        if let Some(description) = self.description.as_ref().filter(|text| !text.trim().is_empty()) {
            return description.trim().to_owned();
        }
        match &self.origin {
            Some(origin) => format!("imported from {origin}"),
            None => "target".to_owned(),
        }
    }
}

impl BuildFile {
    pub fn default_entry(&self) -> Option<&TargetEntry> {
        let default = self.default_target.as_deref()?;
        self.targets.iter().find(|target| target.name == default)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub name: String,
    pub description: Option<String>,
    pub depends: Vec<String>,
    pub if_property: Option<String>,
    pub unless_property: Option<String>,
    pub line: u32,
    pub file_abs: String,
    pub file_rel: String,
    pub is_root: bool,
}

impl ResolvedTarget {
    pub fn detail(&self) -> String {
        match &self.description {
            Some(text) if !text.trim().is_empty() => text.trim().to_owned(),
            _ => "target".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedDefinition {
    pub name: String,
    pub kind: DefinitionKind,
    pub attributes: Vec<AntMacroAttribute>,
    pub description: Option<String>,
    pub line: u32,
    pub file_abs: String,
    pub file_rel: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedFile {
    pub rel: String,
    pub abs: String,
    pub text: String,
    pub project: AntProject,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateTarget {
    pub name: String,
    pub file_abs: String,
    pub line: u32,
    pub first_file_abs: String,
    pub first_line: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    Import,
    PropertyFile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingRef {
    pub kind: RefKind,
    pub path: String,
    pub line: u32,
    pub optional: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertyOrigin {
    pub file_abs: String,
    pub line: u32,
    pub from_file: bool,
    /// Key as written in the properties file (without the prefix).
    pub source_key: Option<String>,
    pub prefix: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Resolution {
    pub root_abs: String,
    pub root_rel: String,
    pub files: Vec<ResolvedFile>,
    pub targets: Vec<ResolvedTarget>,
    pub definitions: Vec<ResolvedDefinition>,
    pub properties: PropertyTable,
    pub property_origins: BTreeMap<String, PropertyOrigin>,
    /// Properties declared by a condition whose outcome is not statically known.
    pub conditional_properties: BTreeMap<String, PropertyOrigin>,
    /// Properties set in the per-build-file properties dialog (`-D` style).
    pub configured_properties: BTreeSet<String>,
    /// Property names whose values came from an Ant property dump.
    pub evaluated_properties: BTreeSet<String>,
    pub duplicate_targets: Vec<DuplicateTarget>,
    /// Missing imports / property files referenced by the root file.
    pub missing_refs: Vec<MissingRef>,
    /// True when an import could not be read or parsed, so merged targets may be incomplete.
    pub unresolved_imports: bool,
    pub parse_error: Option<String>,
}

impl Resolution {
    pub fn target(&self, name: &str) -> Option<&ResolvedTarget> {
        self.targets.iter().find(|target| target.name == name)
    }

    pub fn definition(&self, name: &str) -> Option<&ResolvedDefinition> {
        self.definitions.iter().find(|definition| definition.name == name)
    }

    #[allow(dead_code)]
    pub fn target_names(&self) -> Vec<&str> {
        self.targets.iter().map(|target| target.name.as_str()).collect()
    }

    #[allow(dead_code)]
    pub fn property_names(&self) -> Vec<&str> {
        self.properties.names().collect()
    }

    pub fn file(&self, abs: &str) -> Option<&ResolvedFile> {
        self.files.iter().find(|file| file.abs == abs)
    }
}

/// Stable short id for the run configuration of a build file.
pub fn config_id(rel: &str) -> String {
    format!("build-{:016x}", fnv1a64(rel.as_bytes()))
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x00000100000001b3);
    }
    hash
}

pub fn normalize_abs(path: &str) -> String {
    path.replace('\\', "/")
}

/// Project-relative path of `abs` when it is inside `root` (both normalized
/// with `/`). The drive letter and root directory compare ASCII-case-insensitively.
pub fn relative_to(root: &str, abs: &str) -> Option<String> {
    let root = normalize_abs(root);
    let root = root.trim_end_matches('/');
    let abs = normalize_abs(abs);
    let root_bytes = root.as_bytes();
    let abs_bytes = abs.as_bytes();
    if abs_bytes.len() <= root_bytes.len() + 1 {
        return None;
    }
    let same = abs_bytes[..root_bytes.len()].eq_ignore_ascii_case(root_bytes);
    if !same || abs_bytes[root_bytes.len()] != b'/' {
        return None;
    }
    let rel = &abs[root_bytes.len() + 1..];
    let rel = rel.trim_start_matches("./");
    (!rel.is_empty()).then(|| rel.to_owned())
}

/// Resolves an import path without property expansion (kept for tests and
/// callers without a property table).
#[allow(dead_code)]
pub fn resolve_import(root: &str, importer_rel: &str, file: &str) -> Option<String> {
    resolve_against(root, importer_rel, file)
}

/// Resolves `file` against the importing file's directory, keeping it inside
/// the project root. Absolute paths inside the project are accepted.
pub fn resolve_against(root: &str, importer_rel: &str, file: &str) -> Option<String> {
    let file = file.trim().replace('\\', "/");
    if file.is_empty() {
        return None;
    }
    let normalized_root = normalize_abs(root);
    let root = normalized_root.trim_end_matches('/');
    if file.starts_with('/') || file.as_bytes().get(1) == Some(&b':') {
        return relative_to(root, &file).map(|rel| normalize_joined(&rel)).flatten();
    }
    let importer_dir = importer_rel.rsplit_once('/').map_or("", |(dir, _)| dir);
    let joined = if importer_dir.is_empty() { file } else { format!("{importer_dir}/{file}") };
    normalize_joined(&joined)
}

fn normalize_joined(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn file_dir(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn abs_in(root: &str, rel: &str) -> String {
    format!("{root}/{rel}")
}

// ---------------------------------------------------------------------------
// Project discovery
// ---------------------------------------------------------------------------

/// Build files with the conventional names, as (project-relative, absolute).
pub fn discover_conventional(project: &Project) -> Vec<(String, String)> {
    let Ok(root) = project.root() else {
        return Vec::new();
    };
    let root = normalize_abs(&root);
    let root = root.trim_end_matches('/').to_owned();
    // An IDEA/OpenIDEA project records the Ant files its user added in
    // `.idea/ant.xml`. That configuration is authoritative; `.idea/ant.xml`
    // itself is never an Ant build file.
    let configured = discover_idea_config(project, &root);
    if !configured.is_empty() {
        return configured;
    }
    discovery_with_files(project, &root)
}

fn discover_idea_config(project: &Project, root: &str) -> Vec<(String, String)> {
    let config_abs = format!("{root}/{IDEA_ANT_CONFIG}");
    let Ok(text) = project.read_file(&config_abs) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for url in parse_ant_configuration(&text) {
        let Some(rel) = resolve_idea_build_file_url(root, &url) else {
            continue;
        };
        if found.iter().any(|(known, _)| known == &rel) {
            continue;
        }
        found.push((rel.clone(), abs_in(root, &rel)));
    }
    found
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push(((high << 4) | low) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Converts an `.idea/ant.xml` `<buildFile url="…">` value to a project-relative path.
fn resolve_idea_build_file_url(root: &str, url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let path = if url.len() >= 7 && url[..7].eq_ignore_ascii_case("file://") {
        &url[7..]
    } else if url.len() >= 5 && url[..5].eq_ignore_ascii_case("file:") {
        &url[5..]
    } else {
        url
    };
    let path = percent_decode(path).replace('\\', "/");
    let candidate = if let Some(rest) = path.strip_prefix("$PROJECT_DIR$") {
        rest.trim_start_matches('/').to_owned()
    } else if path.starts_with('/') || path.as_bytes().get(1) == Some(&b':') {
        relative_to(root, path.trim_start_matches('/'))?
    } else {
        path
    };
    let rel = normalize_joined(&candidate)?;
    (!is_ide_config_path(&rel)).then_some(rel)
}

fn discovery_with_files(project: &Project, root: &str) -> Vec<(String, String)> {
    let root = normalize_abs(root);
    let root = root.trim_end_matches('/');
    let mut found: Vec<(String, String)> = Vec::new();
    for glob in GLOBS {
        let Ok(paths) = project.find_files(glob, 200) else {
            continue;
        };
        for abs in paths {
            let Some(rel) = relative_to(root, &abs) else {
                continue;
            };
            let file_name = rel.rsplit('/').next().unwrap_or(&rel);
            if !BUILD_FILE_NAMES.iter().any(|name| file_name.eq_ignore_ascii_case(name)) {
                continue;
            }
            if is_ide_config_path(&rel) {
                continue;
            }
            if found.len() >= MAX_BUILD_FILES {
                break;
            }
            if !found.iter().any(|(known, _)| known == &rel) {
                found.push((rel, abs));
            }
        }
    }
    sort_by_depth(&mut found);
    found
}

fn sort_by_depth(found: &mut [(String, String)]) {
    found.sort_by(|a, b| {
        let depth = |rel: &str| rel.matches('/').count();
        (depth(&a.0), a.0.to_lowercase()).cmp(&(depth(&b.0), b.0.to_lowercase()))
    });
}

/// All conventional build files, parsed and resolved.
pub fn discovery_fallback(project: &Project) -> Vec<BuildFile> {
    discover_conventional(project)
        .into_iter()
        .map(|(rel, abs)| resolve_build_file(project, &rel, &abs))
        .collect()
}

#[allow(dead_code)]
/// Conventional discovery for callers that only receive the project root.
pub fn discover_raw(project_root: &str) -> Vec<BuildFile> {
    let Some(project) = openidea_plugin::host::project_of(project_root) else {
        return Vec::new();
    };
    discovery_fallback(&project)
}

/// Reads, parses and resolves one build file of `project`.
pub fn resolve_build_file(project: &Project, rel: &str, abs: &str) -> BuildFile {
    let abs = normalize_abs(abs);
    let mut build = BuildFile {
        rel: rel.to_owned(),
        abs: abs.clone(),
        name: None,
        default_target: None,
        error: None,
        targets: Vec::new(),
        imports: Vec::new(),
        missing: Vec::new(),
    };
    let text = match project.read_file(&abs) {
        Ok(text) => text,
        Err(error) => {
            build.error = Some(format!("cannot read the build file: {error}"));
            return build;
        }
    };
    let parsed = match crate::ant::parse_project(&text) {
        Ok(project) => project,
        Err(error) => {
            build.error = Some(error);
            return build;
        }
    };
    let root = project.root().map(|root| normalize_abs(&root)).unwrap_or_default();
    let root = root.trim_end_matches('/').to_owned();
    let resolution = resolve_parsed(&abs, rel, &text, parsed, Some((project, &root)));
    if let Some(file) = resolution.files.first() {
        build.name = file.project.name.clone();
        build.default_target = file.project.default.clone();
    }
    build.error = resolution.parse_error.clone();
    let mut seen = BTreeSet::new();
    for target in &resolution.targets {
        if seen.insert(target.name.clone()) {
            build.targets.push(TargetEntry::from_resolved(target, rel));
        }
    }
    build.imports = resolution.files.iter().skip(1).map(|file| file.rel.clone()).collect();
    for missing in &resolution.missing_refs {
        let kind = match missing.kind {
            RefKind::Import => "import",
            RefKind::PropertyFile => "properties file",
        };
        build.missing.push(format!("missing {kind} '{}' (line {})", missing.path, missing.line + 1));
    }
    build
}

// ---------------------------------------------------------------------------
// Resolution (properties, imports, definitions)
// ---------------------------------------------------------------------------

/// Resolves a document for editor features. The root project comes from the
/// caller's parsed text (so unsaved edits and lenient parses work); imported
/// files and property files are read through the project when available.
pub fn resolve_document(path: &str, text: &str, root_project: AntProject) -> Resolution {
    let project = project_for_path(path);
    let (root_abs, root_rel, project_root) = if let Some(project) = &project {
        match project.root() {
            Ok(root) => {
                let root = normalize_abs(&root).trim_end_matches('/').to_owned();
                let abs = normalize_abs(path);
                match relative_to(&root, &abs) {
                    Some(rel) => (abs, rel, root),
                    None => standalone_location(path),
                }
            }
            Err(_) => standalone_location(path),
        }
    } else {
        standalone_location(path)
    };
    resolve_parsed(
        &root_abs,
        &root_rel,
        text,
        root_project,
        project.as_ref().map(|project| (project, project_root.as_str())),
    )
}

fn standalone_location(path: &str) -> (String, String, String) {
    let abs = normalize_abs(path);
    let (dir, name) = abs.rsplit_once('/').unwrap_or(("", &abs));
    let (dir, name) = if name.contains(':') && name.len() > 2 {
        // path like C:/build.xml without a slash before the drive: keep robust
        ("", abs.as_str())
    } else {
        (dir, name)
    };
    (abs.clone(), name.to_owned(), dir.to_owned())
}

/// The IDE's project handle in a Wasm component. Native unit tests run without
/// a mock host, so they resolve the root document standalone.
pub(crate) fn project_for_path(path: &str) -> Option<Project> {
    #[cfg(target_arch = "wasm32")]
    {
        openidea_plugin::host::project_of(path)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = path;
        None
    }
}

fn load_state_properties(
    root: &str,
    rel: &str,
    has_project: bool,
) -> (Option<BTreeMap<String, String>>, Vec<(String, String)>) {
    #[cfg(target_arch = "wasm32")]
    {
        if has_project {
            let state = crate::store::ProjectState::load(root);
            return (state.evaluated_properties.get(rel).cloned(), state.effective_properties(rel));
        }
    }
    let _ = (root, rel, has_project);
    (None, Vec::new())
}

fn is_external_property(name: &str) -> bool {
    ["env.", "java.", "os.", "user.", "file.", "path.", "line.", "ant.", "sun.", "jdk.", "awt."]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// The dump wrapper's own project name and file metadata must not leak into
/// the imported project's properties.
fn is_wrapper_property(name: &str) -> bool {
    matches!(
        name,
        "ant.project.name"
            | "ant.project.default-target"
            | "ant.project.invoked-targets"
            | "ant.file"
            | "ant.file.type"
            | "ant.file.openidea-ant-properties"
            | "ant.file.type.openidea-ant-properties"
    )
}

fn resolve_parsed(
    root_abs: &str,
    root_rel: &str,
    root_text: &str,
    root_project: AntProject,
    project: Option<(&Project, &str)>,
) -> Resolution {
    let parent = file_dir(root_abs);
    let project_root = project.map(|(_, root)| root.to_owned()).unwrap_or_else(|| parent.to_owned());
    let (dump, configured) = load_state_properties(&project_root, root_rel, project.is_some());
    let mut resolver = Resolver {
        project: project.map(|(project, _)| project),
        project_root: project_root.clone(),
        table: PropertyTable::new(),
        property_origins: BTreeMap::new(),
        conditional_properties: BTreeMap::new(),
        configured_properties: BTreeSet::new(),
        evaluated_properties: BTreeSet::new(),
        path_defs: BTreeMap::new(),
        files: Vec::new(),
        targets: Vec::new(),
        definitions: Vec::new(),
        visited: BTreeSet::new(),
        missing_refs: Vec::new(),
        duplicate_targets: Vec::new(),
        unresolved_imports: false,
        seen_targets: BTreeMap::new(),
    };
    // Built-in properties.
    let root_dir_rel = file_dir(root_rel);
    let basedir_abs = match root_project.basedir.as_deref() {
        Some(basedir) => resolve_against(&project_root, root_rel, &normalize_abs(basedir))
            .map(|rel| abs_in(&project_root, &rel))
            .unwrap_or_else(|| if root_dir_rel.is_empty() { project_root.clone() } else { abs_in(&project_root, root_dir_rel) }),
        None => {
            if root_dir_rel.is_empty() {
                project_root.clone()
            } else {
                abs_in(&project_root, root_dir_rel)
            }
        }
    };
    resolver.table.set("basedir", &basedir_abs);
    resolver.table.set("ant.file", root_abs);
    resolver.table.set("ant.file.type", "file");
    if let Some(name) = &root_project.name {
        resolver.table.set("ant.project.name", name);
    }
    if let Some(default) = &root_project.default {
        resolver.table.set("ant.project.default-target", default);
    }
    for (name, value) in &configured {
        let name = name.trim();
        if !name.is_empty() && resolver.table.set_if_absent(name, value) {
            resolver.configured_properties.insert(name.to_owned());
        }
    }
    if let Some(dump) = &dump {
        for (name, value) in dump {
            if is_external_property(name) && !is_wrapper_property(name) {
                if resolver.table.set_if_absent(name, value) {
                    resolver.evaluated_properties.insert(name.clone());
                }
            }
        }
    }
    resolver.visited.insert(root_rel.to_owned());
    resolver.process_file(root_rel.to_owned(), root_abs.to_owned(), root_text.to_owned(), root_project, true);
    if let Some(dump) = &dump {
        for (name, value) in dump {
            if is_wrapper_property(name) {
                continue;
            }
            if resolver.table.set_if_absent(name, value) {
                resolver.evaluated_properties.insert(name.clone());
            }
        }
    }
    Resolution {
        root_abs: root_abs.to_owned(),
        root_rel: root_rel.to_owned(),
        files: resolver.files,
        targets: resolver.targets,
        definitions: resolver.definitions,
        properties: resolver.table,
        property_origins: resolver.property_origins,
        conditional_properties: resolver.conditional_properties,
        configured_properties: resolver.configured_properties,
        evaluated_properties: resolver.evaluated_properties,
        duplicate_targets: resolver.duplicate_targets,
        missing_refs: resolver.missing_refs,
        unresolved_imports: resolver.unresolved_imports,
        parse_error: None,
    }
}

struct Resolver<'a> {
    project: Option<&'a Project>,
    project_root: String,
    table: PropertyTable,
    property_origins: BTreeMap<String, PropertyOrigin>,
    conditional_properties: BTreeMap<String, PropertyOrigin>,
    configured_properties: BTreeSet<String>,
    evaluated_properties: BTreeSet<String>,
    path_defs: BTreeMap<String, AntPathDef>,
    files: Vec<ResolvedFile>,
    targets: Vec<ResolvedTarget>,
    definitions: Vec<ResolvedDefinition>,
    visited: BTreeSet<String>,
    missing_refs: Vec<MissingRef>,
    duplicate_targets: Vec<DuplicateTarget>,
    unresolved_imports: bool,
    seen_targets: BTreeMap<String, (String, u32)>,
}

impl Resolver<'_> {
    fn abs_for(&self, rel: &str) -> String {
        abs_in(&self.project_root, rel)
    }

    fn read(&self, rel: &str) -> Option<String> {
        let project = self.project?;
        project.read_file(&self.abs_for(rel)).ok()
    }

    fn resolve_path(&self, current_rel: &str, raw: &str) -> Option<String> {
        resolve_against(&self.project_root, current_rel, raw)
    }

    fn process_file(&mut self, rel: String, abs: String, text: String, parsed: AntProject, is_root: bool) {
        self.files.push(ResolvedFile {
            rel: rel.clone(),
            abs: abs.clone(),
            text: text.clone(),
            project: parsed.clone(),
        });
        for target in &parsed.targets {
            let resolved = ResolvedTarget {
                name: target.name.clone(),
                description: target.description.clone(),
                depends: target.depends.clone(),
                if_property: target.if_property.clone(),
                unless_property: target.unless_property.clone(),
                line: target.line,
                file_abs: abs.clone(),
                file_rel: rel.clone(),
                is_root,
            };
            match self.seen_targets.get(&target.name) {
                Some((first_file, first_line)) => self.duplicate_targets.push(DuplicateTarget {
                    name: target.name.clone(),
                    file_abs: abs.clone(),
                    line: target.line,
                    first_file_abs: first_file.clone(),
                    first_line: *first_line,
                }),
                None => {
                    self.seen_targets.insert(target.name.clone(), (abs.clone(), target.line));
                }
            }
            self.targets.push(resolved);
        }
        for definition in &parsed.definitions {
            if definition.name.is_empty() {
                continue;
            }
            self.definitions.push(ResolvedDefinition {
                name: definition.name.clone(),
                kind: definition.kind,
                attributes: definition.attributes.clone(),
                description: definition.description.clone(),
                line: definition.line,
                file_abs: abs.clone(),
                file_rel: rel.clone(),
            });
        }

        enum Item<'p> {
            Property(&'p AntProperty),
            PropertyFile(&'p AntPropertyFile),
            Import(&'p crate::ant::AntImport),
            Condition(&'p AntCondition),
        }
        let mut items: Vec<(u32, Item)> = Vec::new();
        for property in &parsed.properties {
            items.push((property.line, Item::Property(property)));
        }
        for file in &parsed.property_files {
            items.push((file.line, Item::PropertyFile(file)));
        }
        for import in &parsed.imports {
            items.push((import.line, Item::Import(import)));
        }
        for condition in &parsed.conditions {
            items.push((condition.line, Item::Condition(condition)));
        }
        for path in &parsed.paths {
            self.path_defs.entry(path.id.clone()).or_insert_with(|| path.clone());
        }
        items.sort_by_key(|(line, _)| *line);
        for (_, item) in items {
            match item {
                Item::Property(property) => {
                    let raw = property.value.clone().unwrap_or_default();
                    let value = self.table.expand(&raw);
                    if self.table.set_if_absent(&property.name, &value) {
                        self.property_origins.insert(
                            property.name.clone(),
                            PropertyOrigin {
                                file_abs: abs.clone(),
                                line: property.line,
                                from_file: false,
                                source_key: None,
                                prefix: None,
                            },
                        );
                    }
                }
                Item::PropertyFile(file) => {
                    let expanded = self.table.expand(&file.path);
                    let Some(target_rel) = self.resolve_path(&rel, &expanded) else {
                        if is_root && self.project.is_some() {
                            self.missing_refs.push(MissingRef {
                                kind: RefKind::PropertyFile,
                                path: expanded,
                                line: file.line,
                                optional: false,
                            });
                        }
                        continue;
                    };
                    let Some(text) = self.read(&target_rel) else {
                        if is_root && self.project.is_some() {
                            self.missing_refs.push(MissingRef {
                                kind: RefKind::PropertyFile,
                                path: expanded,
                                line: file.line,
                                optional: false,
                            });
                        }
                        continue;
                    };
                    let target_abs = self.abs_for(&target_rel);
                    let prefix = file.prefix.clone().unwrap_or_default();
                    for (key, value, line) in parse_properties_lines(&text) {
                        let name = format!("{prefix}{key}");
                        if self.table.set_if_absent(&name, &value) {
                            self.property_origins.insert(
                                name,
                                PropertyOrigin {
                                    file_abs: target_abs.clone(),
                                    line,
                                    from_file: true,
                                    source_key: Some(key.clone()),
                                    prefix: file.prefix.clone(),
                                },
                            );
                        }
                    }
                }
                Item::Import(import) => {
                    let expanded = self.table.expand(&import.file);
                    let Some(target_rel) = self.resolve_path(&rel, &expanded) else {
                        if !import.optional {
                            self.unresolved_imports = true;
                            if is_root && self.project.is_some() {
                                self.missing_refs.push(MissingRef {
                                    kind: RefKind::Import,
                                    path: expanded,
                                    line: import.line,
                                    optional: import.optional,
                                });
                            }
                        }
                        continue;
                    };
                    if self.visited.contains(&target_rel) {
                        continue;
                    }
                    if self.files.len() >= MAX_IMPORT_FILES {
                        self.unresolved_imports = true;
                        continue;
                    }
                    let Some(text) = self.read(&target_rel) else {
                        if !import.optional {
                            self.unresolved_imports = true;
                            if is_root && self.project.is_some() {
                                self.missing_refs.push(MissingRef {
                                    kind: RefKind::Import,
                                    path: expanded,
                                    line: import.line,
                                    optional: import.optional,
                                });
                            }
                        }
                        continue;
                    };
                    let parsed = crate::ant::parse_project(&text)
                        .or_else(|_| crate::ant::parse_project_lenient(&text));
                    let Ok(imported) = parsed else {
                        if !import.optional {
                            self.unresolved_imports = true;
                            if is_root && self.project.is_some() {
                                self.missing_refs.push(MissingRef {
                                    kind: RefKind::Import,
                                    path: expanded,
                                    line: import.line,
                                    optional: import.optional,
                                });
                            }
                        }
                        continue;
                    };
                    self.visited.insert(target_rel.clone());
                    let target_abs = self.abs_for(&target_rel);
                    self.process_file(target_rel, target_abs, text, imported, false);
                }
                Item::Condition(condition) => {
                    let Some(raw_property) = condition.property.as_ref() else {
                        continue;
                    };
                    let property = self.table.expand(raw_property.trim());
                    if property.is_empty() || self.table.contains(&property) {
                        continue;
                    }
                    let outcome = self.eval_condition_children(&condition.children);
                    let origin = PropertyOrigin {
                        file_abs: abs.clone(),
                        line: condition.line,
                        from_file: false,
                        source_key: None,
                        prefix: None,
                    };
                    match outcome {
                        Some(true) => {
                            let raw = condition.value.clone().unwrap_or_else(|| "true".to_owned());
                            let value = self.table.expand(&raw);
                            if self.table.set_if_absent(&property, &value) {
                                self.property_origins.insert(property, origin);
                            }
                        }
                        Some(false) => {
                            if let Some(raw) = &condition.else_value {
                                let value = self.table.expand(raw);
                                if self.table.set_if_absent(&property, &value) {
                                    self.property_origins.insert(property, origin);
                                }
                            }
                        }
                        None => {
                            self.conditional_properties.entry(property).or_insert(origin);
                        }
                    }
                }
            }
        }
        for definition in &parsed.definitions {
            if matches!(definition.kind, DefinitionKind::Taskdef | DefinitionKind::Typedef) {
                self.load_antlib_definition(&rel, definition);
            }
        }
    }

    fn eval_condition_children(&self, children: &[ConditionNode]) -> Option<bool> {
        if children.is_empty() {
            return None;
        }
        let mut unknown = false;
        for child in children {
            match self.eval_condition_node(child) {
                Some(false) => return Some(false),
                Some(true) => {}
                None => unknown = true,
            }
        }
        if unknown { None } else { Some(true) }
    }

    fn eval_condition_node(&self, node: &ConditionNode) -> Option<bool> {
        let expand = |text: &str| self.table.expand(text);
        match node.kind.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            "not" => self.eval_condition_children(&node.children).map(|value| !value),
            "and" => self.eval_condition_children(&node.children),
            "or" => {
                if node.children.is_empty() {
                    return None;
                }
                let mut unknown = false;
                for child in &node.children {
                    match self.eval_condition_node(child) {
                        Some(true) => return Some(true),
                        Some(false) => {}
                        None => unknown = true,
                    }
                }
                if unknown { None } else { Some(false) }
            }
            "xor" | "none" | "majority" => {
                if node.children.is_empty() {
                    return None;
                }
                let mut true_count = 0usize;
                for child in &node.children {
                    match self.eval_condition_node(child) {
                        Some(true) => true_count += 1,
                        Some(false) => {}
                        None => return None,
                    }
                }
                Some(match node.kind.as_str() {
                    "xor" => true_count == 1,
                    "none" => true_count == 0,
                    _ => true_count * 2 > node.children.len(),
                })
            }
            "equals" => {
                let Some(arg1) = node.attr("arg1").or_else(|| node.attr("value")) else {
                    return None;
                };
                let Some(arg2) = node.attr("arg2") else {
                    return None;
                };
                let mut left = expand(arg1);
                let mut right = expand(arg2);
                if node.attr("trim").is_some_and(is_true_attr) {
                    left = left.trim().to_owned();
                    right = right.trim().to_owned();
                }
                let sensitive = !node.attr("casesensitive").is_some_and(is_false_attr);
                if sensitive {
                    Some(left == right)
                } else {
                    Some(left.eq_ignore_ascii_case(&right))
                }
            }
            "isset" => {
                let name = node.attr("property").map(&expand).unwrap_or_default();
                if name.trim().is_empty() {
                    None
                } else {
                    Some(self.table.contains(name.trim()))
                }
            }
            "istrue" | "isfalse" => {
                let value = expand(node.attr("value").unwrap_or("")).trim().to_ascii_lowercase();
                const TRUE_VALUES: [&str; 3] = ["true", "yes", "on"];
                const FALSE_VALUES: [&str; 3] = ["false", "no", "off"];
                if TRUE_VALUES.contains(&value.as_str()) {
                    Some(node.kind == "istrue")
                } else if FALSE_VALUES.contains(&value.as_str()) {
                    Some(node.kind == "isfalse")
                } else {
                    None
                }
            }
            "contains" => {
                let Some(string) = node.attr("string") else {
                    return None;
                };
                let Some(substring) = node.attr("substring") else {
                    return None;
                };
                let string = expand(string);
                let substring = expand(substring);
                let sensitive = !node.attr("casesensitive").is_some_and(is_false_attr);
                Some(if sensitive {
                    string.contains(&substring)
                } else {
                    string.to_ascii_lowercase().contains(&substring.to_ascii_lowercase())
                })
            }
            "available" => {
                if let Some(file) = node.attr("file") {
                    let path = expand(file);
                    let want_dir = node.attr("type").is_some_and(|kind| expand(kind).eq_ignore_ascii_case("dir"));
                    return self.resource_exists(&path, want_dir);
                }
                if let Some(dir) = node.attr("dir") {
                    let path = expand(dir);
                    return self.resource_exists(&path, true);
                }
                None
            }
            "os" => {
                if node.attr("name").is_some() || node.attr("arch").is_some() || node.attr("version").is_some() {
                    return None;
                }
                let family = node.attr("family").map(&expand)?;
                let is_windows = project_path_is_windows(&self.project_root);
                match family.to_ascii_lowercase().as_str() {
                    "windows" => Some(is_windows),
                    "unix" => Some(!is_windows),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn resource_exists(&self, path: &str, want_dir: bool) -> Option<bool> {
        let project = self.project?;
        let expanded = self.table.expand(path.trim());
        if expanded.contains(['*', '?']) {
            return None;
        }
        let rel = resolve_against(&self.project_root, "", &expanded)?;
        let abs = self.abs_for(&rel);
        match project.read_file(&abs) {
            Ok(_) => Some(!want_dir),
            Err(_) => {
                if want_dir {
                    let glob = format!("{}/**", rel.trim_end_matches('/'));
                    match project.find_files(&glob, 1) {
                        Ok(files) => Some(!files.is_empty()),
                        Err(_) => None,
                    }
                } else {
                    Some(false)
                }
            }
        }
    }

    fn resolve_path_element(&self, element: &AntPathElement, importer_rel: &str) -> Vec<String> {
        self.resolve_path_element_depth(element, importer_rel, 0)
    }

    fn resolve_path_element_depth(&self, element: &AntPathElement, importer_rel: &str, depth: usize) -> Vec<String> {
        if depth > 8 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for raw in [element.location.as_deref(), element.path.as_deref()].into_iter().flatten() {
            let expanded = self.table.expand(raw.trim());
            for part in split_classpath(&expanded) {
                if let Some(rel) = resolve_against(&self.project_root, "", &part) {
                    if !out.contains(&rel) {
                        out.push(rel);
                    }
                }
            }
        }
        if let Some(refid) = &element.refid {
            let name = self.table.expand(refid.trim());
            if let Some(path) = self.path_defs.get(name.trim()) {
                let elements = path.elements.clone();
                for nested in &elements {
                    for rel in self.resolve_path_element_depth(nested, importer_rel, depth + 1) {
                        if !out.contains(&rel) {
                            out.push(rel);
                        }
                    }
                }
            }
        }
        if let Some(dir) = &element.dir {
            for rel in self.resolve_fileset(
                dir,
                element.includes.as_deref(),
                element.excludes.as_deref(),
                importer_rel,
            ) {
                if !out.contains(&rel) {
                    out.push(rel);
                }
            }
        }
        out
    }

    fn resolve_fileset(
        &self,
        dir: &str,
        includes: Option<&str>,
        excludes: Option<&str>,
        _importer_rel: &str,
    ) -> Vec<String> {
        let Some(project) = self.project else {
            return Vec::new();
        };
        let expanded_dir = self.table.expand(dir.trim());
        let Some(dir_rel) = resolve_against(&self.project_root, "", &expanded_dir) else {
            return Vec::new();
        };
        let split_patterns = |text: &str| -> Vec<String> {
            text.split(|c: char| c == ',' || c.is_whitespace())
                .map(str::trim)
                .filter(|pattern| !pattern.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let patterns: Vec<String> = match includes {
            Some(raw) => split_patterns(&self.table.expand(raw)),
            None => vec!["**/*.jar".to_owned()],
        };
        let exclude_patterns: Vec<String> = excludes
            .map(|raw| split_patterns(&self.table.expand(raw)))
            .unwrap_or_default();
        let mut out = Vec::new();
        for pattern in patterns {
            let pattern = pattern.trim_start_matches('/').replace('\\', "/");
            if pattern.is_empty() {
                continue;
            }
            let glob = format!("{}/{}", dir_rel.trim_end_matches('/'), pattern);
            let Ok(files) = project.find_files(&glob, 100) else {
                continue;
            };
            for abs in files {
                let Some(rel) = relative_to(&self.project_root, &abs) else {
                    continue;
                };
                let within = rel
                    .strip_prefix(&format!("{}/", dir_rel.trim_end_matches('/')))
                    .unwrap_or(&rel)
                    .to_owned();
                if exclude_patterns
                    .iter()
                    .any(|pattern| crate::store::wildcard_match(pattern, &within))
                {
                    continue;
                }
                if !out.contains(&rel) {
                    out.push(rel);
                }
            }
        }
        out
    }

    fn expand_classpath_entries(&self, raw_entries: Vec<String>, _importer_rel: &str) -> Vec<String> {
        let mut jars: Vec<String> = Vec::new();
        for entry in raw_entries {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let Some(rel) = resolve_against(&self.project_root, "", entry) else {
                continue;
            };
            let lower = rel.to_ascii_lowercase();
            if lower.ends_with(".jar") || lower.ends_with(".zip") {
                if !jars.contains(&rel) {
                    jars.push(rel);
                }
                continue;
            }
            if let Some(project) = self.project {
                let base = rel.trim_end_matches('/');
                for glob in [format!("{base}/*.jar"), format!("{base}/**/*.jar")] {
                    if let Ok(files) = project.find_files(&glob, 100) {
                        for abs in files {
                            if let Some(jar) = relative_to(&self.project_root, &abs) {
                                if !jars.contains(&jar) {
                                    jars.push(jar);
                                }
                            }
                        }
                    }
                }
            }
        }
        jars
    }

    fn load_antlib_definition(&mut self, importer_rel: &str, definition: &AntDefinition) {
        if !matches!(definition.kind, DefinitionKind::Taskdef | DefinitionKind::Typedef) {
            return;
        }
        if let Some(file) = &definition.file {
            let expanded = self.table.expand(file.trim());
            if let Some(rel) = resolve_against(&self.project_root, "", &expanded) {
                if let Some(text) = self.read(&rel) {
                    let abs = self.abs_for(&rel);
                    let defs = if rel.to_ascii_lowercase().ends_with(".properties") {
                        parse_antlib_properties(&text)
                    } else {
                        parse_antlib(&text)
                    };
                    for def in defs {
                        self.push_antlib_definition(def, &abs, &rel);
                    }
                }
            }
        }
        let mut raw_entries: Vec<String> = Vec::new();
        if let Some(classpath) = &definition.classpath {
            let expanded = self.table.expand(classpath.trim());
            raw_entries.extend(split_classpath(&expanded));
        }
        if let Some(classpathref) = &definition.classpathref {
            let name = self.table.expand(classpathref.trim());
            if let Some(path) = self.path_defs.get(name.trim()) {
                let elements = path.elements.clone();
                for element in &elements {
                    raw_entries.extend(self.resolve_path_element(element, importer_rel));
                }
            }
        }
        for element in &definition.classpath_elements {
            raw_entries.extend(self.resolve_path_element(element, importer_rel));
        }
        let has_explicit_classpath = definition.classpath.is_some()
            || definition.classpathref.is_some()
            || !definition.classpath_elements.is_empty();
        let mut jars = self.expand_classpath_entries(raw_entries, importer_rel);
        let resource = definition
            .resource
            .as_deref()
            .map(|resource| self.table.expand(resource.trim()))
            .filter(|resource| !resource.is_empty());
        if jars.is_empty() && resource.is_some() && !has_explicit_classpath {
            if let Some(project) = self.project {
                for glob in ["lib/**/*.jar", "**/lib/**/*.jar"] {
                    if let Ok(files) = project.find_files(glob, 80) {
                        for abs in files {
                            if let Some(rel) = relative_to(&self.project_root, &abs) {
                                if !jars.contains(&rel) {
                                    jars.push(rel);
                                }
                            }
                        }
                    }
                }
            }
        }
        if resource.is_none() && jars.is_empty() {
            return;
        }
        jars.truncate(80);
        for jar_rel in jars {
            self.load_antlib_from_jar(&jar_rel, resource.as_deref());
        }
    }

    fn load_antlib_from_jar(&mut self, jar_rel: &str, resource: Option<&str>) {
        let abs = self.abs_for(jar_rel);
        let Some(project) = self.project else {
            return;
        };
        let Ok(bytes) = project.read_bytes(&abs) else {
            return;
        };
        let Ok(entries) = crate::jar::entries(&bytes) else {
            return;
        };
        let default_antlib = |entries: &[crate::jar::ZipEntry]| -> Vec<usize> {
            entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    entry.name.eq_ignore_ascii_case("antlib.xml")
                        || entry.name.eq_ignore_ascii_case("META-INF/antlib.xml")
                        || entry.name.ends_with("/antlib.xml")
                })
                .map(|(index, _)| index)
                .collect()
        };
        let mut matching: Vec<usize> = if let Some(resource) = resource {
            let normalized = resource.trim().trim_start_matches('/').replace('\\', "/");
            let exact: Vec<usize> = entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    entry.name == normalized || entry.name.ends_with(&format!("/{normalized}"))
                })
                .map(|(index, _)| index)
                .collect();
            if exact.is_empty() && normalized.eq_ignore_ascii_case("antlib.xml") {
                default_antlib(&entries)
            } else {
                exact
            }
        } else {
            default_antlib(&entries)
        };
        matching.truncate(4);
        for index in matching {
            let entry = &entries[index];
            let Ok(data) = crate::jar::read_entry(&bytes, entry, 2 * 1024 * 1024) else {
                continue;
            };
            let text = String::from_utf8_lossy(&data);
            let defs = if entry.name.to_ascii_lowercase().ends_with(".properties") {
                parse_antlib_properties(&text)
            } else {
                parse_antlib(&text)
            };
            for def in defs {
                self.push_antlib_definition(def, &abs, jar_rel);
            }
        }
    }

    fn push_antlib_definition(&mut self, definition: AntlibDefinition, jar_abs: &str, jar_rel: &str) {
        if definition.name.is_empty()
            || self.definitions.iter().any(|existing| existing.name == definition.name)
        {
            return;
        }
        let description = definition
            .description
            .or_else(|| Some(format!("Antlib definition from {jar_rel}")));
        self.definitions.push(ResolvedDefinition {
            name: definition.name,
            kind: definition.kind,
            attributes: definition.attributes,
            description,
            line: 0,
            file_abs: jar_abs.to_owned(),
            file_rel: jar_rel.to_owned(),
        });
    }
}

fn is_true_attr(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "yes" | "on")
}

fn is_false_attr(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "false" | "no" | "off")
}

fn project_path_is_windows(root: &str) -> bool {
    let bytes = root.as_bytes();
    (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || root.starts_with("\\\\")
        || root.starts_with("//")
}

/// Splits an Ant path string on `;` or `:` (keeping Windows drive letters intact).
fn split_classpath(text: &str) -> Vec<String> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let parts: Vec<&str> = if text.contains(';') {
        text.split(';').collect()
    } else {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut start = 0usize;
        for index in 0..bytes.len() {
            if bytes[index] == b':' {
                let is_drive_letter = index == start + 1 && bytes[start].is_ascii_alphabetic();
                if !is_drive_letter {
                    out.push(&text[start..index]);
                    start = index + 1;
                }
            }
        }
        out.push(&text[start..]);
        out
    };
    parts
        .into_iter()
        .map(|part| part.trim().trim_matches('"').to_owned())
        .filter(|part| !part.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_stay_inside_the_root() {
        assert_eq!(relative_to(r"D:\work\p", r"D:\work\p\sub\build.xml").as_deref(), Some("sub/build.xml"));
        assert_eq!(relative_to(r"D:\work\p", r"d:/work/p/build.xml").as_deref(), Some("build.xml"));
        assert_eq!(relative_to(r"D:\work\p", r"D:\work\p2\build.xml"), None);
        assert_eq!(relative_to(r"D:\work\p", r"D:\work\p"), None);
    }

    #[test]
    fn idea_ant_configuration_urls_resolve_inside_the_project() {
        let root = r"D:\work\project";
        assert_eq!(
            resolve_idea_build_file_url(root, "file://$PROJECT_DIR$/build-idea.xml").as_deref(),
            Some("build-idea.xml")
        );
        assert_eq!(
            resolve_idea_build_file_url(root, "file://$PROJECT_DIR$/sub/my%20build.xml").as_deref(),
            Some("sub/my build.xml")
        );
        assert_eq!(
            resolve_idea_build_file_url(root, "$PROJECT_DIR$/nested/build.xml").as_deref(),
            Some("nested/build.xml")
        );
        assert_eq!(
            resolve_idea_build_file_url(root, "file:///D:/work/project/sub/build.xml").as_deref(),
            Some("sub/build.xml")
        );
        assert_eq!(resolve_idea_build_file_url(root, "file://$PROJECT_DIR$/../outside.xml"), None);
        assert_eq!(resolve_idea_build_file_url(root, "file://$PROJECT_DIR$/.idea/notes.xml"), None);
        assert_eq!(resolve_idea_build_file_url(root, "file:///E:/work/project/build.xml"), None);
    }

    #[test]
    fn idea_ant_configuration_selects_the_configured_build_files() {
        let mock = openidea_plugin::mock::MockHost::install().with_capabilities(&["project.read"]);
        mock.add_file(
            ".idea/ant.xml",
            r#"<project version="4"><component name="AntConfiguration"><buildFile url="file://$PROJECT_DIR$/build-idea.xml"/></component></project>"#,
        );
        mock.add_file("build.xml", r#"<project name="old"/>"#);
        mock.add_file("build-idea.xml", r#"<project name="idea"><target name="compile"/></project>"#);
        let project = mock.invocation().project().unwrap();
        let found = discovery_fallback(&project);
        assert_eq!(found.iter().map(|file| file.rel.as_str()).collect::<Vec<_>>(), ["build-idea.xml"]);
        assert_eq!(found[0].name.as_deref(), Some("idea"));
        assert_eq!(found[0].targets.len(), 1);
    }

    #[test]
    fn imports_resolve_from_the_importing_file() {
        assert_eq!(resolve_import(r"D:\p", "build.xml", "common.xml").as_deref(), Some("common.xml"));
        assert_eq!(resolve_import(r"D:\p", "sub/build.xml", "../common.xml").as_deref(), Some("common.xml"));
        assert_eq!(resolve_import(r"D:\p", "sub/build.xml", "targets/test.xml").as_deref(), Some("sub/targets/test.xml"));
        assert_eq!(resolve_import(r"D:\p", "build.xml", "../../outside.xml"), None);
    }

    #[test]
    fn config_ids_are_stable_and_valid() {
        let id = config_id("build.xml");
        assert_eq!(id, config_id("build.xml"));
        assert_ne!(id, config_id("sub/build.xml"));
        assert_eq!(id.len(), 22);
        assert!(id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
        assert!(id.starts_with("build-"));
    }

    #[test]
    fn document_resolution_expands_properties_and_imports_standalone() {
        let text = r#"<project name="demo" default="dist" basedir=".">
  <property name="src.dir" value="src"/>
  <property name="build.dir" value="${basedir}/build"/>
  <property name="classes.dir" value="${build.dir}/classes"/>
  <target name="compile" depends="dist"/>
  <target name="dist" depends="compile"/>
</project>"#;
        let parsed = crate::ant::parse_project(text).unwrap();
        let resolved = resolve_document("/project/build.xml", text, parsed);
        assert_eq!(resolved.properties.expand("${classes.dir}"), "/project/build/classes");
        assert_eq!(resolved.target_names(), ["compile", "dist"]);
        assert!(!resolved.unresolved_imports);
    }

    #[test]
    fn evaluates_static_conditions_and_tracks_unknown_ones() {
        let text = r#"<project name="demo" default="all">
  <property name="mode" value="ci"/>
  <property name="flag" value="yes"/>
  <condition property="is.ci"><and><isset property="mode"/><equals arg1="${mode}" arg2="ci"/><not><isset property="missing"/></not></and></condition>
  <condition property="fallback" value="from.then" else="from.else"><isfalse value="${flag}"/></condition>
  <condition property="contains.ok"><contains string="hello world" substring="WORLD" casesensitive="false"/></condition>
  <condition property="unknown.one" else="no"><matches string="${mode}" pattern="c.*"/></condition>
  <condition property="os.like" value="yes"><os family="unix"/></condition>
  <target name="all"/>
</project>"#;
        let parsed = crate::ant::parse_project(text).unwrap();
        let resolved = resolve_document("/project/build.xml", text, parsed);
        assert_eq!(resolved.properties.get("is.ci"), Some("true"));
        assert_eq!(resolved.properties.get("fallback"), Some("from.else"));
        assert_eq!(resolved.properties.get("contains.ok"), Some("true"));
        assert_eq!(resolved.properties.get("os.like"), Some("yes"));
        assert_eq!(resolved.properties.get("unknown.one"), None);
        let origin = resolved.conditional_properties.get("unknown.one").unwrap();
        assert_eq!(origin.line, 6);
        assert!(!resolved.properties.contains("unknown.one"));
    }

    #[test]
    fn splits_ant_path_strings() {
        assert_eq!(
            split_classpath(r"C:\lib\a.jar;D:\lib\b.jar"),
            vec![r"C:\lib\a.jar".to_owned(), r"D:\lib\b.jar".to_owned()]
        );
        assert_eq!(
            split_classpath("lib/a.jar:lib/b.jar"),
            vec!["lib/a.jar".to_owned(), "lib/b.jar".to_owned()]
        );
        assert_eq!(split_classpath(r"C:\lib\a.jar"), vec![r"C:\lib\a.jar".to_owned()]);
    }
}
