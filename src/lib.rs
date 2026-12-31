//! Ant Build: Apache Ant integration for OpenIDEA.
//!
//! Mirrors the JetBrains Ant plugin: an Ant tool window with registered build
//! files, targets, filters and meta targets; an Ant Build run configuration
//! form; run-configuration export; and XML editor features backed by a
//! property/import-aware project model.

mod ant;
mod antlib;
mod builtin_meta;
mod jar;
mod model;
mod properties;
mod providers;
mod store;

use ant::parse_project;
use model::{
    config_id, discovery_fallback, normalize_abs, relative_to, resolve_build_file, resolve_document,
    BuildFile,
};
use openidea_plugin::diagnostics::DiagnosticsProvider;
use openidea_plugin::hover::{Hover, HoverProvider};
use openidea_plugin::language_features::{GutterAction, LanguageFeatures};
use openidea_plugin::providers::{
    CodeAction, CompletionItem, Document, PrepareRename, Providers, RenameProvider,
};
use openidea_plugin::views::{Body, Button, TreeItem, View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    host, register_plugin, Diagnostic, Error, Event, FileDialog, FileFilter, Invocation,
    LaunchConfigurations, Location, NotificationAction, NotificationLevel, PickItem, Plugin,
    PluginLaunchConfiguration, PluginRunConfiguration, Position, Project, Range,
    RunConfigurationCompletion, RunConfigurationCompletionItem, TextEdit,
};
use store::{
    target_allowed, ExecutionSettings, MetaTarget, ProjectState, PropertyRow, TargetFilters,
};
use std::collections::{BTreeMap, HashMap, HashSet};

const VIEW_ID: &str = "ant";
const DIALOG_ID: &str = "ant-build-properties";
const PROGRAM: &str = "ant";

#[derive(Default)]
struct LoadedProject {
    root: String,
    files: Vec<BuildFile>,
    state: ProjectState,
}

#[derive(Default)]
pub struct AntPlugin {
    loaded: Option<LoadedProject>,
    selected: Option<String>,
    collapsed: HashSet<String>,
    /// Run configuration id -> build file path, filled by the export.
    config_paths: HashMap<String, String>,
    /// Files we already offered to add to the Ant tool window.
    prompted: HashSet<String>,
    /// Build file (project-relative) whose settings the dialog currently edits.
    dialog_rel: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Key {
    File(String),
    Target { rel: String, target: String },
    Meta { rel: String, index: usize },
}

fn parse_key(key: &str) -> Option<Key> {
    if let Some(rel) = key.strip_prefix("file:") {
        return Some(Key::File(rel.to_owned()));
    }
    if let Some(rest) = key.strip_prefix("target:") {
        if let Some((rel, target)) = rest.split_once("::") {
            return Some(Key::Target { rel: rel.to_owned(), target: target.to_owned() });
        }
    }
    if let Some(rest) = key.strip_prefix("meta:") {
        if let Some((rel, index)) = rest.rsplit_once("::") {
            if let Ok(index) = index.parse::<usize>() {
                return Some(Key::Meta { rel: rel.to_owned(), index });
            }
        }
    }
    None
}

fn file_key(rel: &str) -> String {
    format!("file:{rel}")
}

fn target_key(rel: &str, target: &str) -> String {
    format!("target:{rel}::{target}")
}

fn meta_key(rel: &str, index: usize) -> String {
    format!("meta:{rel}::{index}")
}

fn group_key(name: &str) -> String {
    format!("group:{name}")
}

fn config_name(rel: &str) -> String {
    truncate_config_name(format!("Ant: {rel}"))
}

fn target_config_id(rel: &str, target: &str) -> String {
    config_id(&format!("target:{rel}::{target}"))
}

fn target_config_name(rel: &str, target: &str) -> String {
    truncate_config_name(format!("Ant: {rel} › {target}"))
}

fn truncate_config_name(full: String) -> String {
    if full.len() <= 128 {
        return full;
    }
    let mut end = 128;
    while !full.is_char_boundary(end) {
        end -= 1;
    }
    full[..end].to_owned()
}

fn relevant_change(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".xml") || lower.ends_with(".properties")
}

fn clean_root(root: &str) -> String {
    normalize_abs(root.trim_end_matches(['/', '\\']))
}

fn clean_rel(rel: &str) -> Option<String> {
    let rel = rel.replace('\\', "/");
    let rel = rel.trim_start_matches("./");
    let mut parts = Vec::new();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn clean_registered(rels: &[String]) -> (Vec<String>, bool) {
    let mut seen = HashSet::new();
    let mut cleaned = Vec::new();
    let mut changed = false;
    for raw in rels {
        match clean_rel(raw) {
            Some(rel) if !ant::is_ide_config_path(&rel) => {
                changed |= rel != *raw;
                if seen.insert(rel.clone()) {
                    cleaned.push(rel);
                } else {
                    changed = true;
                }
            }
            _ => changed = true,
        }
    }
    (cleaned, changed)
}

/// Returns the registered files, repairing state written by older versions that
/// mistook `.idea/ant.xml` for an Ant build file.
fn repaired_rels(project: &Project, root: &str, state: &mut ProjectState) -> Vec<String> {
    let Some(current) = state.files.clone() else {
        let rels: Vec<String> = discovery_fallback(project).into_iter().map(|file| file.rel).collect();
        state.files = Some(rels.clone());
        let _ = state.save(root);
        return rels;
    };
    let (mut cleaned, changed) = clean_registered(&current);
    if !changed {
        return cleaned;
    }
    if cleaned.is_empty() && current.iter().any(|rel| ant::is_ide_config_path(rel)) {
        cleaned = discovery_fallback(project).into_iter().map(|file| file.rel).collect();
    }
    state.files = Some(cleaned.clone());
    let _ = state.save(root);
    cleaned
}

fn load_registered(project: &Project, root: &str, rels: &[String]) -> Vec<BuildFile> {
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for rel in rels {
        if files.len() >= model::MAX_BUILD_FILES {
            break;
        }
        let Some(rel) = clean_rel(rel) else {
            continue;
        };
        if !seen.insert(rel.clone()) {
            continue;
        }
        let abs = format!("{root}/{rel}");
        files.push(resolve_build_file(project, &rel, &abs));
    }
    files
}

fn export_files(project_root: &str) -> Vec<BuildFile> {
    let Some(project) = host::project_of(project_root) else {
        return Vec::new();
    };
    let Ok(root) = project.root() else {
        return Vec::new();
    };
    let root = clean_root(&root);
    let mut state = ProjectState::load(&root);
    let rels = repaired_rels(&project, &root, &mut state);
    load_registered(&project, &root, &rels)
        .into_iter()
        .filter(|file| file.error.is_none())
        .collect()
}

fn key_rel(key: &Key) -> &str {
    match key {
        Key::File(rel) | Key::Target { rel, .. } | Key::Meta { rel, .. } => rel,
    }
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn tail_chars(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = chars.len().saturating_sub(limit);
    chars[start..].iter().collect()
}

fn parse_properties_dump_xml(text: &str) -> Result<BTreeMap<String, String>, Error> {
    let mut reader = quick_xml::Reader::from_str(text);
    reader.config_mut().trim_text(true);
    let mut properties = BTreeMap::new();
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Empty(element)) | Ok(quick_xml::events::Event::Start(element)) => {
                let name = element.name().as_ref().to_ascii_lowercase();
                let local = name.rsplit(':').next().unwrap_or("").to_owned();
                if local == "property" {
                    let mut property_name = None;
                    let mut property_value = String::new();
                    let mut attrs = element.attributes();
                    attrs.with_checks(false);
                    for attr in attrs.flatten() {
                        let key = attr.key.as_ref().to_ascii_lowercase();
                        let value = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map(|value| value.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        match key.as_str() {
                            "name" => property_name = Some(value),
                            "value" => property_value = value,
                            _ => {}
                        }
                    }
                    if let Some(property_name) = property_name {
                        properties.insert(property_name, property_value);
                    }
                }
            }
            Ok(quick_xml::events::Event::Eof) => break,
            Err(error) => return Err(Error::Failed(format!("Cannot read the Ant property dump: {error}"))),
            _ => {}
        }
    }
    Ok(properties)
}

fn execution_args(execution: Option<&ExecutionSettings>, properties: &[(String, String)]) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(execution) = execution {
        for entry in execution.classpath_entries() {
            args.push("-lib".into());
            args.push(entry.to_owned());
        }
        args.extend(store::split_args(&execution.ant_args));
    }
    for (name, value) in properties {
        args.push(format!("-D{name}={value}"));
    }
    args
}

/// Formats JVM options for the `ANT_OPTS` environment variable read by the Ant launcher.
fn ant_opts_value(options: &[String]) -> String {
    options
        .iter()
        .map(|option| {
            if option.chars().any(char::is_whitespace) {
                format!("\"{}\"", option.replace('"', "\\\""))
            } else {
                option.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn dialog_payload(state: &ProjectState, rel: &str) -> Result<serde_json::Value, Error> {
    Ok(serde_json::json!({
        "op": "load",
        "buildFile": rel,
        "properties": state.property_rows(rel),
        "filters": state.filters.get(rel).cloned().unwrap_or_default(),
        "execution": state.execution.get(rel).cloned().unwrap_or_default(),
    }))
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct DialogSaveData {
    properties: Vec<PropertyRow>,
    filters: TargetFilters,
    execution: ExecutionSettings,
}

#[derive(serde::Deserialize)]
struct DialogRequest {
    op: String,
    #[serde(default)]
    data: Option<DialogSaveData>,
}

fn dialog_error(message: impl Into<String>) {
    let payload = serde_json::json!({ "op": "error", "message": message.into() });
    let _ = host::post_view_message(DIALOG_ID, &payload.to_string());
}

impl AntPlugin {
    fn ensure_loaded(&mut self, project: &Project) -> Result<(String, Vec<BuildFile>, ProjectState), Error> {
        let root = clean_root(&project.root()?);
        let fresh = matches!(&self.loaded, Some(loaded) if loaded.root == root);
        if !fresh {
            let mut state = ProjectState::load(&root);
            let rels = repaired_rels(project, &root, &mut state);
            let files = load_registered(project, &root, &rels);
            self.loaded = Some(LoadedProject { root: root.clone(), files, state });
        }
        let loaded = self.loaded.as_ref().unwrap();
        Ok((root, loaded.files.clone(), loaded.state.clone()))
    }

    fn persist(&mut self, project: &Project, root: &str, state: ProjectState) -> Result<(), Error> {
        state.save(root)?;
        let files = match &state.files {
            Some(rels) => load_registered(project, root, rels),
            None => discovery_fallback(project),
        };
        self.loaded = Some(LoadedProject { root: root.to_owned(), files, state });
        host::refresh_view(VIEW_ID);
        let _ = host::refresh_run_configurations(Some(project));
        Ok(())
    }

    fn send_dialog_load(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let project = Self::require_project(ctx)?;
        let (_, files, state) = self.ensure_loaded(&project)?;
        let rel = match self.dialog_rel.clone().filter(|rel| files.iter().any(|file| &file.rel == rel)) {
            Some(rel) => rel,
            None => match files.as_slice() {
                [single] => single.rel.clone(),
                _ => return Err(Error::Failed("Select a build file in the Ant tool window first".into())),
            },
        };
        self.dialog_rel = Some(rel.clone());
        let payload = dialog_payload(&state, &rel)?;
        host::post_view_message(DIALOG_ID, &payload.to_string())
    }

    fn apply_dialog_save(&mut self, ctx: &Invocation, data: DialogSaveData) -> Result<(), Error> {
        let project = Self::require_project(ctx)?;
        let (root, files, mut state) = self.ensure_loaded(&project)?;
        let rel = self
            .dialog_rel
            .clone()
            .or_else(|| (files.len() == 1).then(|| files[0].rel.clone()))
            .ok_or_else(|| Error::Failed("No build file is selected for the dialog".into()))?;
        if !files.iter().any(|file| file.rel == rel) {
            return Err(Error::Failed(format!("{rel} is not an Ant build file in this project")));
        }
        if data.properties.len() > 500 {
            return Err(Error::Failed("Too many properties (at most 500 rows)".into()));
        }
        let mut rows = Vec::new();
        for (index, mut row) in data.properties.into_iter().enumerate() {
            row.name = row.name.trim().to_owned();
            row.description = row.description.trim().to_owned();
            if row.name.is_empty() {
                if row.value.trim().is_empty() && row.description.is_empty() {
                    continue;
                }
                return Err(Error::Failed(format!("Property on row {} has no name", index + 1)));
            }
            if row.name.len() > 256
                || row.name.contains(|c: char| c.is_whitespace() || c == '=' || c == '\0')
            {
                return Err(Error::Failed(format!("Invalid property name '{}'", row.name)));
            }
            if row.value.len() > 8192 {
                return Err(Error::Failed(format!(
                    "Value of property '{}' is too long (at most 8192 characters)",
                    row.name
                )));
            }
            if row.description.len() > 1024 {
                return Err(Error::Failed(format!(
                    "Description of property '{}' is too long (at most 1024 characters)",
                    row.name
                )));
            }
            rows.push(row);
        }
        let filters = TargetFilters {
            include: data.filters.include.trim().to_owned(),
            exclude: data.filters.exclude.trim().to_owned(),
        };
        if filters.include.len() > 4096 || filters.exclude.len() > 4096 {
            return Err(Error::Failed("Target filter patterns are too long (at most 4096 characters each)".into()));
        }
        let mut execution = data.execution;
        execution.jvm_args = execution.jvm_args.trim().to_owned();
        execution.classpath = execution.classpath.trim().to_owned();
        execution.ant_args = execution.ant_args.trim().to_owned();
        if execution.jvm_args.len() > 4096 {
            return Err(Error::Failed("JVM options are too long (at most 4096 characters)".into()));
        }
        if execution.classpath.len() > 16384 {
            return Err(Error::Failed("Classpath entries are too long (at most 16384 characters)".into()));
        }
        if execution.ant_args.len() > 4096 {
            return Err(Error::Failed("Ant options are too long (at most 4096 characters)".into()));
        }
        for (label, value) in [
            ("Max heap", execution.max_heap_mb),
            ("Max stack", execution.max_stack_mb),
        ] {
            if let Some(size) = value {
                if size == 0 || size > 1_048_576 {
                    return Err(Error::Failed(format!("{label} must be between 1 and 1048576 MB")));
                }
            }
        }
        state.properties.remove(&rel);
        if rows.is_empty() {
            state.props_dialog.remove(&rel);
        } else {
            state.props_dialog.insert(rel.clone(), rows);
        }
        if filters.include.is_empty() && filters.exclude.is_empty() {
            state.filters.remove(&rel);
        } else {
            state.filters.insert(rel.clone(), filters);
        }
        if execution == ExecutionSettings::default() {
            state.execution.remove(&rel);
        } else {
            state.execution.insert(rel.clone(), execution);
        }
        // Properties/environment may have changed: an old dump is stale.
        state.evaluated_properties.remove(&rel);
        self.persist(&project, &root, state)?;
        // Keep exported dynamic run configurations in sync with these settings.
        let _ = host::refresh_run_configurations(Some(&project));
        Ok(())
    }

    fn dialog_message(&mut self, text: &str, ctx: &Invocation) -> Result<(), Error> {
        let request: DialogRequest = match serde_json::from_str(text) {
            Ok(request) => request,
            Err(error) => {
                dialog_error(format!("Invalid dialog message: {error}"));
                return Ok(());
            }
        };
        match request.op.as_str() {
            "ready" => {
                if let Err(error) = self.send_dialog_load(ctx) {
                    dialog_error(error.to_string());
                }
            }
            "save" => {
                let Some(data) = request.data else {
                    dialog_error("Nothing to save");
                    return Ok(());
                };
                match self.apply_dialog_save(ctx, data) {
                    Ok(()) => {
                        let payload = serde_json::json!({ "op": "saved" });
                        let _ = host::post_view_message(DIALOG_ID, &payload.to_string());
                    }
                    Err(error) => dialog_error(error.to_string()),
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn key_with_fallback(&self, arg: Option<&str>) -> Option<String> {
        arg.map(str::to_owned).or_else(|| self.selected.clone())
    }

    fn require_project(ctx: &Invocation) -> Result<Project, Error> {
        ctx.project().ok_or_else(|| Error::Failed("Open a project first".into()))
    }

    // -------------------------------------------------------------------
    // Adding / removing build files
    // -------------------------------------------------------------------

    fn register_build_file(&mut self, ctx: &Invocation, path: &str) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let root = clean_root(&project.root()?);
        let abs = normalize_abs(path);
        let Some(rel) = relative_to(&root, &abs) else {
            return Err(Error::Failed(format!(
                "The file must be inside the project root ({root}): {path}"
            )));
        };
        if ant::is_ide_config_path(&rel) {
            return Err(Error::Failed(format!(
                "{rel} is an IDE configuration file, not an Ant build file. Choose the build file it points to, for example build.xml or build-idea.xml."
            )));
        }
        let text = project.read_file(&abs)?;
        parse_project(&text).map_err(|error| Error::Failed(format!("Cannot add {rel}: {error}")))?;
        let (_, files, mut state) = self.ensure_loaded(&project)?;
        let mut rels = state.files.take().unwrap_or_else(|| files.iter().map(|file| file.rel.clone()).collect());
        if rels.iter().any(|existing| existing == &rel) {
            return Ok(Some(format!("{rel} is already in the Ant tool window")));
        }
        if rels.len() >= model::MAX_BUILD_FILES {
            return Err(Error::Failed(format!("At most {} Ant build files can be added", model::MAX_BUILD_FILES)));
        }
        rels.push(rel);
        state.files = Some(rels);
        self.persist(&project, &root, state)?;
        Ok(None)
    }

    fn add_build_file(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let root = clean_root(&project.root()?);
        let mut candidates: Vec<String> = project
            .find_files("**/*.xml", 500)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|abs| relative_to(&root, &abs))
            .filter(|rel| {
                !ant::is_ide_config_path(rel)
                    && !rel.eq_ignore_ascii_case("pom.xml")
                    && !rel.to_ascii_lowercase().ends_with("/pom.xml")
            })
            .collect();
        candidates.sort_by(|left, right| {
            (left.matches('/').count(), left.to_ascii_lowercase())
                .cmp(&(right.matches('/').count(), right.to_ascii_lowercase()))
        });
        candidates.dedup();
        if candidates.is_empty() {
            return self.add_build_file_from_disk(ctx);
        }
        let items: Vec<PickItem> = candidates.iter().map(|rel| PickItem::new(rel, rel)).collect();
        let Some(chosen) = host::pick_many("Add Ant Build File", &items)? else {
            return Ok(None);
        };
        let mut added = Vec::new();
        let mut errors = Vec::new();
        for rel in chosen {
            let abs = format!("{root}/{rel}");
            match self.register_build_file(ctx, &abs) {
                Ok(Some(message)) => errors.push(message),
                Ok(None) => added.push(rel),
                Err(error) => errors.push(format!("{rel}: {error}")),
            }
        }
        if !errors.is_empty() {
            return Err(Error::Failed(errors.join("; ")));
        }
        Ok((!added.is_empty()).then(|| format!("Added {}", added.join(", "))))
    }

    fn add_build_file_from_disk(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let dialog = FileDialog {
            save: false,
            name: None,
            filters: vec![
                FileFilter { name: "Ant build files".into(), extensions: vec!["xml".into()] },
                FileFilter { name: "All files".into(), extensions: Vec::new() },
            ],
        };
        let Some(path) = host::pick_file("Select Ant Build File", &dialog)? else {
            return Ok(None);
        };
        self.register_build_file(ctx, &path)
    }

    fn add_current_file(&mut self, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        let path = match arg {
            Some(path) => path.to_owned(),
            None => ctx.editor().map(|editor| editor.path()).ok_or_else(|| Error::Failed("No file is open".into()))?,
        };
        self.register_build_file(ctx, &path)
    }

    fn remove_rel(&mut self, ctx: &Invocation, rel: &str) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let root = clean_root(&project.root()?);
        let (_, files, mut state) = self.ensure_loaded(&project)?;
        let mut rels = state.files.take().unwrap_or_else(|| files.iter().map(|file| file.rel.clone()).collect());
        let before = rels.len();
        rels.retain(|existing| existing != rel);
        if rels.len() == before {
            return Ok(None);
        }
        state.files = Some(rels);
        state.meta.remove(rel);
        state.properties.remove(rel);
        state.props_dialog.remove(rel);
        state.filters.remove(rel);
        state.execution.remove(rel);
        state.evaluated_properties.remove(rel);
        self.persist(&project, &root, state)?;
        if self.selected.as_deref().and_then(parse_key).is_some_and(|key| key_rel(&key) == rel) {
            self.selected = None;
        }
        Ok(Some(format!("Removed {rel} from the Ant tool window")))
    }

    fn remove_for_key(&mut self, ctx: &Invocation, key: Option<&str>) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (_, files, _) = self.ensure_loaded(&project)?;
        let Some(key) = self.key_with_fallback(key) else {
            return Err(Error::Failed("Select a build file in the Ant tool window first".into()));
        };
        let Some(parsed) = parse_key(&key) else {
            return Err(Error::Failed("Select a build file in the Ant tool window first".into()));
        };
        let rel = key_rel(&parsed).to_owned();
        if files.is_empty() {
            return Ok(None);
        }
        self.remove_rel(ctx, &rel)
    }

    // -------------------------------------------------------------------
    // Meta targets and build file properties
    // -------------------------------------------------------------------

    fn create_meta_target(&mut self, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (root, files, mut state) = self.ensure_loaded(&project)?;
        let rel = match self.key_with_fallback(arg).as_deref().and_then(parse_key) {
            Some(key) => key_rel(&key).to_owned(),
            None => match files.as_slice() {
                [single] => single.rel.clone(),
                _ => return Err(Error::Failed("Select a build file or target in the Ant tool window first".into())),
            },
        };
        let Some(file) = files.iter().find(|file| file.rel == rel) else {
            return Err(Error::Failed(format!("{rel} is not an Ant build file in this project")));
        };
        let items: Vec<PickItem> = file
            .targets
            .iter()
            .map(|target| PickItem::new(&target.name, &target.name).description(&target.detail()))
            .collect();
        if items.is_empty() {
            return Err(Error::Failed(format!("{rel} has no targets")));
        }
        let Some(chosen) = host::pick_many("Select targets for the build sequence", &items)? else {
            return Ok(None);
        };
        if chosen.is_empty() {
            return Ok(None);
        }
        let entries = state.meta.entry(rel.clone()).or_default();
        let number = entries.len() + 1;
        let name = format!("Build sequence {number}");
        entries.push(MetaTarget { name: name.clone(), targets: chosen.clone() });
        state.save(&root)?;
        self.persist(&project, &root, state)?;
        Ok(Some(format!("{name} ({}) created", chosen.join(", "))))
    }

    fn remove_meta_target(&mut self, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (root, files, mut state) = self.ensure_loaded(&project)?;
        let Some(key) = self.key_with_fallback(arg) else {
            return Ok(None);
        };
        let Some(Key::Meta { rel, index }) = parse_key(&key) else {
            return Ok(None);
        };
        let Some(entries) = state.meta.get_mut(&rel) else {
            return Ok(None);
        };
        if index >= entries.len() {
            return Ok(None);
        }
        let removed = entries.remove(index);
        if entries.is_empty() {
            state.meta.remove(&rel);
        }
        let _ = files;
        state.save(&root)?;
        self.persist(&project, &root, state)?;
        Ok(Some(format!("Removed {}", removed.name)))
    }

    fn edit_build_properties(&mut self, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (_, files, state) = self.ensure_loaded(&project)?;
        let rel = match self.key_with_fallback(arg).as_deref().and_then(parse_key) {
            Some(key) => key_rel(&key).to_owned(),
            None => match files.as_slice() {
                [single] => single.rel.clone(),
                _ => return Err(Error::Failed("Select a build file in the Ant tool window first".into())),
            },
        };
        if !files.iter().any(|file| file.rel == rel) {
            return Err(Error::Failed(format!("{rel} is not an Ant build file in this project")));
        }
        self.dialog_rel = Some(rel.clone());
        host::reveal_view(DIALOG_ID)?;
        // If the dialog was already open, reveal does nothing; push the new file.
        if let Ok(payload) = dialog_payload(&state, &rel) {
            let _ = host::post_view_message(DIALOG_ID, &payload.to_string());
        }
        Ok(None)
    }

    /// Runs Ant on a wrapper build that imports the selected build file and
    /// dumps the configuration-time properties (including env.*, conditions,
    /// taskdefs and command-line properties) to an XML file in the plugin's
    /// private directory. No project target is executed.
    fn refresh_evaluated_properties(&mut self, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (root, files, state) = self.ensure_loaded(&project)?;
        if files.is_empty() {
            return Err(Error::Failed("No Ant build files added to the Ant tool window".into()));
        }
        let mut rel = self
            .key_with_fallback(arg)
            .as_deref()
            .and_then(parse_key)
            .map(|key| key_rel(&key).to_owned());
        if let Some(candidate) = &rel {
            if !files.iter().any(|file| &file.rel == candidate) {
                return Err(Error::Failed(format!("{candidate} is not an Ant build file in this project")));
            }
        } else if files.len() == 1 {
            rel = Some(files[0].rel.clone());
        } else {
            let items: Vec<PickItem> = files
                .iter()
                .map(|file| {
                    PickItem::new(&file_key(&file.rel), &file.rel)
                        .description(file.default_target.as_deref().unwrap_or(""))
                })
                .collect();
            let Some(key) = host::pick("Evaluate Ant Properties", &items)? else {
                return Ok(None);
            };
            rel = parse_key(&key).map(|key| key_rel(&key).to_owned());
        }
        let Some(rel) = rel else {
            return Ok(None);
        };
        let plugin_dir = host::fs::plugin_dir()?;
        let plugin_dir = plugin_dir.trim_end_matches(['/', '\\']).replace('\\', "/");
        let id = config_id(&format!("{root}#{rel}"));
        let wrapper_path = format!("{plugin_dir}/ant-properties-{id}.xml");
        let dump_path = format!("{plugin_dir}/ant-properties-{id}.dump.xml");
        let build_abs = format!("{root}/{rel}").replace('\\', "/");
        let target = "__openidea_ant_dump_properties";
        let wrapper = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<project name=\"openidea-ant-properties\" default=\"{target}\" basedir=\"{}\">\n  <import file=\"{}\"/>\n  <target name=\"{target}\">\n    <echoproperties destfile=\"{}\" format=\"xml\"/>\n  </target>\n</project>\n",
            xml_escape(&root),
            xml_escape(&build_abs),
            xml_escape(&dump_path)
        );
        host::fs::write_file(&wrapper_path, &wrapper)
            .map_err(|error| Error::Failed(format!("Cannot write the Ant property dump wrapper: {error}")))?;
        let execution = state.execution.get(&rel);
        let properties = state.effective_properties(&rel);
        let mut args = execution_args(execution, &properties);
        args.push("-f".into());
        args.push(wrapper_path);
        args.push(target.into());
        let jvm_options = execution.map(|settings| settings.jvm_options()).unwrap_or_default();
        let mut command = host::Command::new(PROGRAM);
        for arg in &args {
            command = command.arg(arg);
        }
        if !jvm_options.is_empty() {
            command = command.env("ANT_OPTS", &ant_opts_value(&jvm_options));
        }
        let output = host::run_captured(&command, Some(&project), None, None)
            .map_err(|error| Error::Failed(format!("Could not run Ant to evaluate {rel}: {error}")))?;
        if output.status != Some(0) {
            let detail = if output.stderr.trim().is_empty() {
                output.stdout.trim()
            } else {
                output.stderr.trim()
            };
            return Err(Error::Failed(format!(
                "Ant could not evaluate properties for {rel} (exit status {:?}):\n{}",
                output.status,
                tail_chars(detail, 1200)
            )));
        }
        let dump_text = host::fs::read_file(&dump_path)
            .map_err(|error| Error::Failed(format!("Ant finished but its property dump could not be read: {error}")))?;
        let dumped = parse_properties_dump_xml(&dump_text)?;
        if dumped.is_empty() {
            return Err(Error::Failed("Ant produced an empty property dump".into()));
        }
        let count = dumped.len();
        let mut state = state;
        state.evaluated_properties.insert(rel.clone(), dumped);
        self.persist(&project, &root, state)?;
        Ok(Some(format!("Evaluated {count} Ant properties for {rel}")))
    }

    // -------------------------------------------------------------------
    // Running
    // -------------------------------------------------------------------

    fn run_file_targets(
        &mut self,
        ctx: &Invocation,
        rel: Option<&str>,
        file_arg: &str,
        targets: &[String],
    ) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (root, _, state) = self.ensure_loaded(&project)?;
        let execution = rel.and_then(|rel| state.execution.get(rel));
        let properties = rel.map(|rel| state.effective_properties(rel)).unwrap_or_default();
        let options = execution_args(execution, &properties);
        let jvm_options = execution.map(|settings| settings.jvm_options()).unwrap_or_default();

        if let Some(rel) = rel {
            if let [target] = targets {
                if host::start_run(&target_config_id(rel, target), &[], false).is_ok() {
                    return Ok(None);
                }
            }
            if let Ok(_operation) = host::start_run(&config_id(rel), targets, false) {
                return Ok(None);
            }
        }
        // Terminal fallback for projects without root marker files or unregistered files.
        let mut command = host::Command::new(PROGRAM);
        for option in &options {
            command = command.arg(option);
        }
        command = command.arg("-f").arg(file_arg);
        for target in targets {
            command = command.arg(target);
        }
        if !jvm_options.is_empty() {
            command = command.env("ANT_OPTS", &ant_opts_value(&jvm_options));
        }
        let key = format!(
            "ant-{}",
            config_id(&format!("{root}#{file_arg}#{}", targets.join(",")))
        );
        let title = if targets.is_empty() {
            format!("Ant: {file_arg} (default)")
        } else {
            format!("Ant: {file_arg} › {}", targets.join(" "))
        };
        host::open_terminal_session(&key, &title, &command).map_err(|terminal_error| {
            let jvm_hint = if jvm_options.is_empty() {
                ""
            } else {
                " If your environment already defines ANT_OPTS, OpenIDEA cannot override it: remove it or clear the JVM options in the build file properties dialog."
            };
            Error::Failed(format!(
                "Could not run Ant. The Terminal fallback failed: {terminal_error}. Check that the Ant plugin has \
                 the process:ant permission and that Ant is installed (Settings › Plugins › Ant).{jvm_hint}"
            ))
        })?;
        Ok(None)
    }

    fn run_target(&mut self, ctx: &Invocation, rel: &str, target: Option<&str>) -> Result<Option<String>, Error> {
        let targets: Vec<String> = target.map(|target| vec![target.to_owned()]).unwrap_or_default();
        self.run_file_targets(ctx, Some(rel), rel, &targets)
    }

    fn run_meta(&mut self, ctx: &Invocation, rel: &str, index: usize) -> Result<Option<String>, Error> {
        let (_, files, state) = {
            let project = Self::require_project(ctx)?;
            self.ensure_loaded(&project)?
        };
        if !files.iter().any(|file| file.rel == rel) {
            return Err(Error::Failed(format!("{rel} is no longer an Ant build file")));
        }
        let Some(meta) = state.meta.get(rel).and_then(|entries| entries.get(index)) else {
            return Err(Error::Failed("That meta target no longer exists".into()));
        };
        let targets = meta.targets.clone();
        self.run_file_targets(ctx, Some(rel), rel, &targets)
    }

    fn run_selected(&mut self, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (_, files, _) = self.ensure_loaded(&project)?;
        let key = self.key_with_fallback(arg);
        match key.as_deref().and_then(parse_key) {
            Some(Key::Target { rel, target }) => self.run_target(ctx, &rel, Some(&target)),
            Some(Key::Meta { rel, index }) => self.run_meta(ctx, &rel, index),
            Some(Key::File(rel)) => {
                let Some(file) = files.iter().find(|file| file.rel == rel) else {
                    return Err(Error::Failed(format!("{rel} is no longer an Ant build file")));
                };
                if file.default_target.is_some() {
                    self.run_target(ctx, &rel, None)
                } else {
                    self.pick_target_for(ctx, &rel)
                }
            }
            None => self.pick_target(ctx),
        }
    }

    fn pick_target_for(&mut self, ctx: &Invocation, rel: &str) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (_, files, _) = self.ensure_loaded(&project)?;
        let Some(file) = files.iter().find(|file| file.rel == rel) else {
            return Err(Error::Failed(format!("{rel} is no longer an Ant build file")));
        };
        let items: Vec<PickItem> = file
            .targets
            .iter()
            .map(|target| PickItem::new(&target.name, &target.name).description(&target.detail()))
            .collect();
        if items.is_empty() {
            return Err(Error::Failed(format!("{rel} has no targets")));
        }
        let Some(chosen) = host::pick("Run Ant Target", &items)? else {
            return Ok(None);
        };
        self.run_target(ctx, rel, Some(&chosen))
    }

    fn pick_target(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (_, files, state) = self.ensure_loaded(&project)?;
        let mut items = Vec::new();
        'files: for file in &files {
            for target in &file.targets {
                items.push(
                    PickItem::new(&target_key(&file.rel, &target.name), &format!("{} › {}", file.rel, target.name))
                        .description(&target.detail()),
                );
            }
            if let Some(metas) = state.meta.get(&file.rel) {
                for (index, meta) in metas.iter().enumerate() {
                    items.push(
                        PickItem::new(&meta_key(&file.rel, index), &format!("{} › {}", file.rel, meta.name))
                            .description(&meta.targets.join(", ")),
                    );
                }
            }
            if items.len() >= 500 {
                break 'files;
            }
        }
        if items.is_empty() {
            return Err(Error::Failed("No Ant targets found in this project".into()));
        }
        let Some(key) = host::pick("Run Ant Target", &items)? else {
            return Ok(None);
        };
        match parse_key(&key) {
            Some(Key::Target { rel, target }) => self.run_target(ctx, &rel, Some(&target)),
            Some(Key::Meta { rel, index }) => self.run_meta(ctx, &rel, index),
            _ => Ok(None),
        }
    }

    fn run_default_for(&mut self, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (_, files, _) = self.ensure_loaded(&project)?;
        if files.is_empty() {
            return Err(Error::Failed("No Ant build files added to the Ant tool window".into()));
        }
        let rel = match self.key_with_fallback(arg).as_deref().and_then(parse_key) {
            Some(key) => Some(key_rel(&key).to_owned()),
            None => {
                let candidates: Vec<&BuildFile> = files.iter().filter(|file| file.default_entry().is_some()).collect();
                match candidates.as_slice() {
                    [] => None,
                    [single] => Some(single.rel.clone()),
                    many => {
                        let items: Vec<PickItem> = many
                            .iter()
                            .map(|file| {
                                PickItem::new(&file_key(&file.rel), &file.rel)
                                    .description(file.default_target.as_deref().unwrap_or(""))
                            })
                            .collect();
                        host::pick("Run Ant Default Target", &items)?.and_then(|key| match parse_key(&key) {
                            Some(Key::File(rel)) => Some(rel),
                            _ => None,
                        })
                    }
                }
            }
        };
        let Some(rel) = rel else {
            return Err(Error::Failed("None of the Ant build files declares a default target".into()));
        };
        let Some(file) = files.iter().find(|file| file.rel == rel) else {
            return Err(Error::Failed(format!("{rel} is no longer an Ant build file")));
        };
        if file.default_target.is_none() {
            return Err(Error::Failed(format!("{rel} declares no default target")));
        }
        self.run_target(ctx, &rel, None)
    }

    fn run_gutter(&mut self, ctx: &Invocation, arg: &str) -> Result<Option<String>, Error> {
        let value: serde_json::Value =
            serde_json::from_str(arg).map_err(|error| Error::Failed(format!("Invalid gutter argument: {error}")))?;
        let path = value.get("path").and_then(|value| value.as_str()).unwrap_or_default();
        let targets: Vec<String> = value
            .get("targets")
            .and_then(|value| value.as_array())
            .map(|targets| targets.iter().filter_map(|target| target.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        if path.is_empty() || targets.is_empty() {
            return Err(Error::Failed("Invalid gutter action".into()));
        }
        let project = Self::require_project(ctx)?;
        let root = clean_root(&project.root()?);
        let abs = normalize_abs(path);
        let rel = relative_to(&root, &abs);
        match rel {
            Some(rel) => {
                self.run_file_targets(ctx, Some(&rel), &rel, &targets)?;
            }
            None => {
                self.run_file_targets(ctx, None, &abs, &targets)?;
            }
        }
        Ok(None)
    }

    // -------------------------------------------------------------------
    // Opening build files
    // -------------------------------------------------------------------

    fn open_key(&mut self, ctx: &Invocation, key: &str) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (root, files, _) = self.ensure_loaded(&project)?;
        let Some(parsed) = parse_key(key) else {
            return Ok(None);
        };
        let rel = key_rel(&parsed);
        let Some(file) = files.iter().find(|file| file.rel == rel) else {
            return Err(Error::Failed(format!("The Ant build file for '{key}' is no longer available")));
        };
        match parsed {
            Key::Target { target, .. } => {
                let Some(entry) = file.targets.iter().find(|entry| entry.name == target) else {
                    return Ok(None);
                };
                match &entry.origin {
                    Some(origin) => host::open_location(&format!("{root}/{origin}"), entry.line, 0)?,
                    None => host::open_location(&file.abs, entry.line, 0)?,
                }
            }
            _ => host::open_location(&file.abs, 0, 0)?,
        }
        Ok(None)
    }

    fn pick_build_file(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let project = Self::require_project(ctx)?;
        let (_, files, _) = self.ensure_loaded(&project)?;
        if files.is_empty() {
            return Err(Error::Failed("No Ant build files added to the Ant tool window".into()));
        }
        if files.len() == 1 {
            return Ok(Some(file_key(&files[0].rel)));
        }
        let items: Vec<PickItem> = files
            .iter()
            .map(|file| {
                let description = file
                    .error
                    .clone()
                    .or_else(|| file.default_target.as_ref().map(|default| format!("default: {default}")))
                    .unwrap_or_default();
                PickItem::new(&file_key(&file.rel), &file.rel).description(&description)
            })
            .collect();
        host::pick("Open Ant Build File", &items)
    }
}

impl Plugin for AntPlugin {
    fn run_command(&mut self, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        match id {
            "refresh" => {
                self.loaded = None;
                host::refresh_view(VIEW_ID);
                let project = Self::require_project(ctx)?;
                let (_, files, state) = self.ensure_loaded(&project)?;
                let targets: usize = files.iter().map(|file| file.targets.len()).sum();
                let _ = state;
                Ok(Some(format!("Ant: {} build file(s), {} target(s)", files.len(), targets)))
            }
            "show-tool-window" => {
                host::reveal_view(VIEW_ID)?;
                Ok(None)
            }
            "run-target" => self.run_selected(ctx, arg),
            "run-default" => self.run_default_for(ctx, arg),
            "open-build-file" => {
                let key = match self.key_with_fallback(arg) {
                    Some(key) => Some(key),
                    None => self.pick_build_file(ctx)?,
                };
                match key {
                    Some(key) => self.open_key(ctx, &key),
                    None => Ok(None),
                }
            }
            "add-build-file" => self.add_build_file(ctx),
            "add-current-file" => self.add_current_file(ctx, arg),
            "remove-build-file" => self.remove_for_key(ctx, arg),
            "edit-build-properties" => self.edit_build_properties(ctx, arg),
            "refresh-evaluated-properties" => self.refresh_evaluated_properties(ctx, arg),
            "create-meta-target" => self.create_meta_target(ctx, arg),
            "remove-meta-target" => self.remove_meta_target(ctx, arg),
            "toggle-filter" => {
                let project = Self::require_project(ctx)?;
                let (root, _, mut state) = self.ensure_loaded(&project)?;
                state.filter_targets = !state.filter_targets;
                self.persist(&project, &root, state)?;
                Ok(None)
            }
            "gutter-run-target" => {
                let value = arg.ok_or_else(|| Error::Failed("Missing gutter action argument".into()))?;
                self.run_gutter(ctx, value)
            }
            _ => Err(Error::NotFound(format!("unknown command {id}"))),
        }
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        let mut changed = false;
        for event in events {
            match event {
                Event::FilesChanged(batch) => {
                    changed |= batch
                        .created
                        .iter()
                        .chain(batch.modified.iter())
                        .chain(batch.removed.iter())
                        .any(|path| relevant_change(path));
                }
                Event::ProjectClosed(root) => {
                    if self.loaded.as_ref().is_some_and(|loaded| clean_root(root) == loaded.root) {
                        self.loaded = None;
                    }
                }
                Event::FileOpened(path) => {
                    self.offer_add_file(path, ctx);
                }
                _ => {}
            }
        }
        if changed {
            self.loaded = None;
            host::refresh_view(VIEW_ID);
        }
    }
}

impl AntPlugin {
    fn offer_add_file(&mut self, path: &str, ctx: &Invocation) {
        if !path.to_ascii_lowercase().ends_with(".xml") || self.prompted.contains(path) {
            return;
        }
        let Some(project) = ctx.project() else {
            return;
        };
        let Ok(root) = project.root() else {
            return;
        };
        let root = clean_root(&root);
        let Some(rel) = relative_to(&root, path) else {
            return;
        };
        if ant::is_ide_config_path(&rel) {
            return;
        }
        self.prompted.insert(path.to_owned());
        let state = ProjectState::load(&root);
        if state.files.as_ref().is_some_and(|files| files.iter().any(|file| file == &rel)) {
            return;
        }
        // Avoid re-initializing the state here: simply check the conventional
        // fallback when the list was never saved.
        if state.files.is_none() {
            let conventional: Vec<String> = discovery_fallback(&project).into_iter().map(|file| file.rel).collect();
            if conventional.iter().any(|file| file == &rel) {
                return;
            }
        }
        let Ok(text) = project.read_file(path) else {
            return;
        };
        if parse_project(&text).is_err() {
            return;
        }
        let _ = host::notify_with_actions(
            NotificationLevel::Info,
            "Ant build file",
            &format!("Add {rel} to the Ant tool window?"),
            &[NotificationAction::new("Add Ant build file", "add-current-file").argument(path)],
        );
    }
}

// ---------------------------------------------------------------------------
// Run configurations
// ---------------------------------------------------------------------------

impl LaunchConfigurations for AntPlugin {
    fn launch_configurations(&mut self, project_root: &str) -> Vec<PluginLaunchConfiguration> {
        const MAX_TARGET_CONFIGS: usize = 480;
        let files = export_files(project_root);
        let state = ProjectState::load(&clean_root(project_root));
        self.config_paths.clear();
        let mut configurations = Vec::new();
        let mut target_count = 0usize;
        for file in &files {
            let id = config_id(&file.rel);
            self.config_paths.insert(id.clone(), file.rel.clone());
            let execution = state.execution.get(&file.rel);
            let mut base_args = execution_args(execution, &state.effective_properties(&file.rel));
            base_args.push("-f".into());
            base_args.push(file.rel.clone());
            let jvm_options = execution.map(|settings| settings.jvm_options()).unwrap_or_default();
            let env = if jvm_options.is_empty() {
                Vec::new()
            } else {
                vec![("ANT_OPTS".to_owned(), ant_opts_value(&jvm_options))]
            };
            configurations.push(PluginLaunchConfiguration {
                config: PluginRunConfiguration {
                    id,
                    name: config_name(&file.rel),
                    program: PROGRAM.into(),
                    args: base_args.clone(),
                    cwd: None,
                    test: false,
                    framework: None,
                },
                env: env.clone(),
                debugger: None,
            });
            let mut seen = HashSet::new();
            for target in &file.targets {
                if target_count >= MAX_TARGET_CONFIGS {
                    break;
                }
                if !seen.insert(target.name.as_str()) {
                    continue;
                }
                let target_id = target_config_id(&file.rel, &target.name);
                self.config_paths.insert(target_id.clone(), file.rel.clone());
                let mut args = base_args.clone();
                args.push(target.name.clone());
                configurations.push(PluginLaunchConfiguration {
                    config: PluginRunConfiguration {
                        id: target_id,
                        name: target_config_name(&file.rel, &target.name),
                        program: PROGRAM.into(),
                        args,
                        cwd: None,
                        test: false,
                        framework: None,
                    },
                    env: env.clone(),
                    debugger: None,
                });
                target_count += 1;
            }
        }
        configurations
    }
}

impl RunConfigurationCompletion for AntPlugin {
    fn complete(
        &mut self,
        project: &str,
        config: &str,
        field: &str,
        text: &str,
        caret: u32,
    ) -> Vec<RunConfigurationCompletionItem> {
        if field != "arguments" {
            return Vec::new();
        }
        let rel = match self.config_paths.get(config) {
            Some(rel) => rel.clone(),
            None => {
                let files = export_files(project);
                let Some(found) = files.into_iter().find(|file| {
                    config_id(&file.rel) == config
                        || file
                            .targets
                            .iter()
                            .any(|target| target_config_id(&file.rel, &target.name) == config)
                }) else {
                    return Vec::new();
                };
                found.rel
            }
        };
        let Some(handle) = host::project_of(project) else {
            return Vec::new();
        };
        let Ok(root) = handle.root() else {
            return Vec::new();
        };
        let root = clean_root(&root);
        let abs = format!("{root}/{rel}");
        let Ok(text_file) = handle.read_file(&abs) else {
            return Vec::new();
        };
        let Ok(parsed) = parse_project(&text_file) else {
            return Vec::new();
        };
        let resolved = resolve_document(&abs, &text_file, parsed);

        let units: Vec<u16> = text.encode_utf16().collect();
        let caret = (caret as usize).min(units.len());
        let is_separator = |unit: u16| {
            matches!(unit as u8, b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'') && unit <= 0x7f
        };
        let mut start = caret;
        while start > 0 && !is_separator(units[start - 1]) {
            start -= 1;
        }
        let mut end = caret;
        while end < units.len() && !is_separator(units[end]) {
            end += 1;
        }
        let token = String::from_utf16_lossy(&units[start..end]);

        if token.starts_with("-D") {
            return resolved
                .properties
                .iter()
                .filter(|(name, _)| resolved.property_origins.contains_key(*name))
                .map(|(name, value)| RunConfigurationCompletionItem {
                    label: format!("-D{name}="),
                    detail: Some(value.to_owned()),
                    insert: Some(format!("-D{name}={value}")),
                    replace_start: start as u32,
                    replace_end: end as u32,
                })
                .collect();
        }
        if token.starts_with('-') {
            return ["-debug", "-verbose", "-quiet", "-emacs", "-keep-going", "-projecthelp"]
                .iter()
                .map(|option| RunConfigurationCompletionItem {
                    label: (*option).into(),
                    detail: Some("Ant option".into()),
                    insert: Some((*option).into()),
                    replace_start: start as u32,
                    replace_end: end as u32,
                })
                .collect();
        }

        let (start_u, end_u) = (start as u32, end as u32);
        let mut seen = HashSet::new();
        resolved
            .targets
            .iter()
            .filter(|target| seen.insert(target.name.clone()))
            .map(|target| {
                let mut detail = target.detail();
                if resolved.files.first().and_then(|file| file.project.default.as_deref())
                    == Some(target.name.as_str())
                {
                    detail = format!("default target · {detail}");
                }
                RunConfigurationCompletionItem {
                    label: target.name.clone(),
                    detail: Some(detail),
                    insert: Some(target.name.clone()),
                    replace_start: start_u,
                    replace_end: end_u,
                }
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// The Ant tool window
// ---------------------------------------------------------------------------

impl Views for AntPlugin {
    fn render(&mut self, view: &str, _viewport: Option<Viewport>, ctx: &Invocation) -> Result<View, Error> {
        if view == DIALOG_ID {
            return Ok(View::message("Loading Ant build file settings…"));
        }
        if view != VIEW_ID {
            return Err(Error::NotFound(view.to_owned()));
        }
        let Some(project) = ctx.project() else {
            return Ok(View::message("Open a project to see its Ant build files."));
        };
        let (_, files, state) = match self.ensure_loaded(&project) {
            Ok(loaded) => loaded,
            Err(error) => {
                return Ok(View::new(Body::Message(format!("Ant build files are unavailable: {error}"))));
            }
        };
        let refresh = Button::new("refresh", "Refresh").icon("refresh");
        let add = Button::new("add", "Add Ant Build File…").icon("add");
        if files.is_empty() {
            return Ok(View::new(Body::Message(
                "No Ant build files added. Click + to choose an XML file in the project.".into(),
            ))
            .button(add)
            .button(refresh));
        }

        let mut groups: Vec<(String, Vec<&BuildFile>)> = Vec::new();
        for file in &files {
            let group_name = file.name.clone().unwrap_or_else(|| file.rel.clone());
            match groups.iter_mut().find(|(name, _)| name == &group_name) {
                Some((_, members)) => members.push(file),
                None => groups.push((group_name, vec![file])),
            }
        }

        let mut items = Vec::new();
        let mut shown_targets = 0usize;
        let mut total_targets = 0usize;
        for (group_name, members) in &groups {
            let gkey = group_key(group_name);
            let group_expanded = !self.collapsed.contains(&gkey);
            let mut group_item = TreeItem::new(&gkey, group_name);
            if members.len() > 1 {
                group_item = group_item.detail(&format!("{} build files", members.len()));
            }
            items.push(group_item.expandable(group_expanded));
            for file in members {
                let fkey = file_key(&file.rel);
                let file_expanded = !self.collapsed.contains(&fkey);
                let mut detail_parts: Vec<String> = Vec::new();
                if let Some(default) = &file.default_target {
                    detail_parts.push(format!("default: {default}"));
                }
                if !file.imports.is_empty() {
                    detail_parts.push(format!("imports: {}", file.imports.join(", ")));
                }
                let mut detail = detail_parts.join(" · ");
                if let Some(error) = &file.error {
                    detail = error.clone();
                } else if !file.missing.is_empty() {
                    if !detail.is_empty() {
                        detail.push_str(" · ");
                    }
                    detail.push_str(&file.missing.join(" · "));
                }
                let mut file_item = TreeItem::new(&fkey, &file.rel).parent(&gkey).expandable(file_expanded);
                if !detail.is_empty() {
                    file_item = file_item.detail(&detail);
                }
                items.push(file_item);

                for target in &file.targets {
                    total_targets += 1;
                    if state.filter_targets
                        && target.description.as_deref().is_none_or(|description| description.trim().is_empty())
                    {
                        continue;
                    }
                    if !target_allowed(state.filters.get(&file.rel), &target.name) {
                        continue;
                    }
                    shown_targets += 1;
                    let mut target_detail = target.detail();
                    if let Some(origin) = &target.origin {
                        target_detail = format!("{target_detail} · imported from {origin}");
                    }
                    if file.default_target.as_deref() == Some(target.name.as_str()) {
                        target_detail = format!("default · {target_detail}");
                    }
                    items.push(
                        TreeItem::new(&target_key(&file.rel, &target.name), &target.name)
                            .parent(&fkey)
                            .detail(&target_detail),
                    );
                }
                if let Some(metas) = state.meta.get(&file.rel) {
                    for (index, meta) in metas.iter().enumerate() {
                        items.push(
                            TreeItem::new(&meta_key(&file.rel, index), &meta.name)
                                .parent(&fkey)
                                .icon("run")
                                .detail(&meta.targets.join(", ")),
                        );
                    }
                }
            }
        }

        let selected_ok = self.selected.is_some();
        let default_enabled = files.iter().any(|file| file.default_entry().is_some());
        let filtered = shown_targets < total_targets;
        let status = format!(
            "{} build file{} · {} target{}{}",
            files.len(),
            if files.len() == 1 { "" } else { "s" },
            shown_targets,
            if shown_targets == 1 { "" } else { "s" },
            if filtered { " (filtered)" } else { "" }
        );
        let filter_label = if state.filter_targets { "Show All Targets" } else { "Filter Targets" };
        host::log(
            openidea_plugin::LogLevel::Debug,
            &format!(
                "Ant view rendered: {} build file(s), {} target(s), {} group(s)",
                files.len(),
                total_targets,
                groups.len()
            ),
        );
        Ok(View::new(Body::Tree(items))
            .button(add)
            .button(Button::new("remove", "Remove").icon("remove").enabled(selected_ok))
            .button(Button::new("run", "Run").icon("run").enabled(true))
            .button(Button::new("run-default", "Run Default Target").icon("run").enabled(default_enabled))
            .button(refresh)
            .button(Button::new("filter", filter_label))
            .button(Button::new("expand-all", "Expand All"))
            .button(Button::new("collapse-all", "Collapse All"))
            .status(&status))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view == DIALOG_ID {
            if event.closed() {
                self.dialog_rel = None;
                return Ok(());
            }
            if let ViewEvent::Message(text) = event {
                return self.dialog_message(&text, ctx);
            }
            return Ok(());
        }
        if view != VIEW_ID {
            return Err(Error::NotFound(view.to_owned()));
        }
        match event {
            ViewEvent::Select(key) => {
                self.selected = Some(key);
                Ok(())
            }
            ViewEvent::Expand(key) => {
                self.collapsed.remove(&key);
                Ok(())
            }
            ViewEvent::Collapse(key) => {
                self.collapsed.insert(key);
                Ok(())
            }
            ViewEvent::Button(id) if id == "refresh" => {
                self.loaded = None;
                host::refresh_view(VIEW_ID);
                Ok(())
            }
            ViewEvent::Button(id) if id == "add" => {
                self.add_build_file(ctx)?;
                Ok(())
            }
            ViewEvent::Button(id) if id == "remove" => {
                let key = self.selected.clone();
                self.remove_for_key(ctx, key.as_deref())?;
                Ok(())
            }
            ViewEvent::Button(id) if id == "run" => {
                let key = self.selected.clone();
                self.run_selected(ctx, key.as_deref())?;
                Ok(())
            }
            ViewEvent::Button(id) if id == "run-default" => {
                let key = self.selected.clone();
                self.run_default_for(ctx, key.as_deref())?;
                Ok(())
            }
            ViewEvent::Button(id) if id == "filter" => {
                let project = Self::require_project(ctx)?;
                let (root, _, mut state) = self.ensure_loaded(&project)?;
                state.filter_targets = !state.filter_targets;
                self.persist(&project, &root, state)?;
                Ok(())
            }
            ViewEvent::Button(id) if id == "expand-all" => {
                self.collapsed.clear();
                host::refresh_view(VIEW_ID);
                Ok(())
            }
            ViewEvent::Button(id) if id == "collapse-all" => {
                let project = Self::require_project(ctx)?;
                let (_, files, _) = self.ensure_loaded(&project)?;
                let mut keys = HashSet::new();
                for file in &files {
                    let group_name = file.name.clone().unwrap_or_else(|| file.rel.clone());
                    keys.insert(group_key(&group_name));
                    keys.insert(file_key(&file.rel));
                }
                self.collapsed = keys;
                host::refresh_view(VIEW_ID);
                Ok(())
            }
            ViewEvent::Activate(key) => {
                match parse_key(&key) {
                    Some(Key::File(_)) => {
                        self.open_key(ctx, &key)?;
                    }
                    Some(Key::Target { rel, target }) => {
                        self.selected = Some(key);
                        self.run_target(ctx, &rel, Some(&target))?;
                    }
                    Some(Key::Meta { rel, index }) => {
                        self.selected = Some(key);
                        self.run_meta(ctx, &rel, index)?;
                    }
                    None => {}
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// Editor providers
// ---------------------------------------------------------------------------

impl Providers for AntPlugin {
    fn completion(&mut self, doc: &Document, at: Position, _trigger: Option<&str>) -> Vec<CompletionItem> {
        providers::completion(doc, at)
    }

    fn definition(&mut self, doc: &Document, at: Position) -> Vec<Location> {
        providers::definition(doc, at)
    }

    fn code_actions(&mut self, doc: &Document, selection: Range) -> Vec<CodeAction> {
        providers::code_actions(doc, selection)
    }
}

impl DiagnosticsProvider for AntPlugin {
    fn diagnostics(&mut self, doc: &Document) -> Vec<Diagnostic> {
        providers::diagnostics(doc)
    }
}

impl HoverProvider for AntPlugin {
    fn hover(&mut self, doc: &Document, at: Position) -> Option<Hover> {
        providers::hover(doc, at)
    }
}

impl LanguageFeatures for AntPlugin {
    fn gutter_actions(&mut self, doc: &Document) -> Vec<GutterAction> {
        providers::gutter_actions(doc)
    }
}

impl RenameProvider for AntPlugin {
    fn prepare_rename(&mut self, doc: &Document, at: Position) -> Option<PrepareRename> {
        providers::prepare_rename(doc, at)
    }

    fn rename(&mut self, doc: &Document, at: Position, new_name: &str) -> Result<Vec<(String, Vec<TextEdit>)>, Error> {
        providers::rename(doc, at, new_name)
    }
}

register_plugin!(
    AntPlugin,
    launch_configurations,
    run_configuration_completion,
    views,
    providers,
    diagnostics,
    hover,
    language_features,
    rename
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ant_property_dump_xml() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?><properties>
  <property name="env.MODE" value="ci"/>
  <property name="escaped" value="a&amp;b &lt;c&gt;"/>
  <property name="empty" value="" />
</properties>"#;
        let parsed = parse_properties_dump_xml(xml).unwrap();
        assert_eq!(parsed.get("env.MODE").map(String::as_str), Some("ci"));
        assert_eq!(parsed.get("escaped").map(String::as_str), Some("a&b <c>"));
        assert_eq!(parsed.get("empty").map(String::as_str), Some(""));
        assert_eq!(parsed.len(), 3);
        assert!(parse_properties_dump_xml("<properties><property").is_err());
    }

    #[test]
    fn escapes_xml_and_builds_execution_arguments() {
        assert_eq!(xml_escape(r#"a&b<c>"d'"#), "a&amp;b&lt;c&gt;&quot;d&apos;");
        assert_eq!(tail_chars("abcdef", 3), "def");
        let execution = ExecutionSettings {
            jvm_args: "-Xmx64m".into(),
            max_heap_mb: Some(256),
            max_stack_mb: Some(2),
            classpath: "lib/a.jar".into(),
            ant_args: "-verbose".into(),
        };
        let args = execution_args(Some(&execution), &[("mode".into(), "ci".into())]);
        assert_eq!(args, vec!["-lib", "lib/a.jar", "-verbose", "-Dmode=ci"]);
        let jvm_options = execution.jvm_options();
        assert_eq!(jvm_options, vec!["-Xmx64m", "-Xmx256m", "-Xss2m"]);
        assert_eq!(ant_opts_value(&jvm_options), "-Xmx64m -Xmx256m -Xss2m");
        assert_eq!(
            ant_opts_value(&["-Dgreeting=hello world".into(), "-Xmx128m".into()]),
            "\"-Dgreeting=hello world\" -Xmx128m"
        );
    }

    #[test]
    fn registered_files_drop_ide_configuration_and_normalize_paths() {
        let (cleaned, changed) = clean_registered(&[
            ".idea/ant.xml".into(),
            "build.xml".into(),
            "./build.xml".into(),
            r"sub\build.xml".into(),
        ]);
        assert!(changed);
        assert_eq!(cleaned, ["build.xml", "sub/build.xml"]);
        assert_eq!(clean_registered(&["build.xml".into()]), (vec!["build.xml".into()], false));
    }

    #[test]
    fn legacy_registration_is_repaired_from_idea_configuration() {
        let mock = openidea_plugin::mock::MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.add_file(
            ".idea/ant.xml",
            r#"<project version="4"><component name="AntConfiguration"><buildFile url="file://$PROJECT_DIR$/build-idea.xml"/></component></project>"#,
        );
        mock.add_file("build.xml", r#"<project name="old"/>"#);
        mock.add_file("build-idea.xml", r#"<project name="idea"><target name="compile"/></project>"#);
        let project = mock.invocation().project().unwrap();
        let root = clean_root(&project.root().unwrap());
        let old = ProjectState { files: Some(vec![".idea/ant.xml".into()]), ..Default::default() };
        old.save(&root).unwrap();
        let mut state = ProjectState::load(&root);
        let rels = repaired_rels(&project, &root, &mut state);
        assert_eq!(rels, ["build-idea.xml"]);
        assert_eq!(ProjectState::load(&root).files, Some(vec!["build-idea.xml".into()]));
    }

    #[test]
    fn exports_default_and_per_target_launch_configurations() {
        let mock = openidea_plugin::mock::MockHost::install().with_capabilities(&["project.read", "storage"]);
        mock.add_file(
            ".idea/ant.xml",
            r#"<project version="4"><component name="AntConfiguration"><buildFile url="file://$PROJECT_DIR$/build-idea.xml"/></component></project>"#,
        );
        mock.add_file(
            "build-idea.xml",
            r#"<project name="BusinessServicePlugins" default="copy"><target name="init"/><target name="compile"/><target name="clean"/><target name="package"/><target name="copy"/></project>"#,
        );
        let mut plugin = AntPlugin::default();
        let configs = plugin.launch_configurations("/project");
        let names: Vec<&str> = configs.iter().map(|config| config.config.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Ant: build-idea.xml",
                "Ant: build-idea.xml › init",
                "Ant: build-idea.xml › compile",
                "Ant: build-idea.xml › clean",
                "Ant: build-idea.xml › package",
                "Ant: build-idea.xml › copy",
            ]
        );
        let compile = configs
            .iter()
            .find(|config| config.config.name == "Ant: build-idea.xml › compile")
            .unwrap();
        assert_eq!(compile.config.args, ["-f", "build-idea.xml", "compile"]);
        let ids: HashSet<&str> = configs.iter().map(|config| config.config.id.as_str()).collect();
        assert_eq!(ids.len(), configs.len());
    }

    #[test]
    fn manifest_exports_configs_for_build_idea_projects() {
        let manifest = include_str!("../plugin.toml");
        assert!(manifest.contains(
            "files = [\"build.xml\", \"ant.xml\", \"build-ant.xml\", \"build-idea.xml\", \".idea/ant.xml\"]"
        ));
    }

    #[test]
    fn manifest_declares_marketplace_identity_and_attribution() {
        let manifest = include_str!("../plugin.toml");
        assert!(manifest.contains("id = \"xbpro.ant\""));
        assert!(manifest.contains("version = \"0.1.4\""));
        assert!(manifest.contains("homepage = \"https://github.com/fangpeng0011/openidea-ant\""));
        assert!(manifest.contains("inspired by JetBrains IDEA's Ant plugin"));
    }
}
