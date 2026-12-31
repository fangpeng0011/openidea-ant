"""Generate Rust metadata for Apache Ant built-in tasks, types and properties.

Sources (offline, Apache Ant 1.10.15 distribution, Apache-2.0):
  * manual/Tasks/*.html and manual/Types/*.html
  * lib/*.jar antlib.xml + defaults.properties (task/type names)
  * manual/properties.html (built-in properties)
"""

import glob
import os
import html
import re
import sys
import zipfile
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ANT = Path(os.environ.get("ANT_DIST", ROOT / "apache-ant-1.10.15"))
MANUAL = ANT / "manual"
OUT = ROOT / "src" / "builtin_meta.rs"

SKIP_TITLES = {
    "table of contents", "contents", "introduction", "overview", "the tasks",
    "task descriptions", "examples", "tasks",
}

H3_RE = re.compile(r"<h3[^>]*>(.*?)</h3>", re.S | re.I)
H2_RE = re.compile(r"<h2([^>]*)>(.*?)</h2>", re.S | re.I)


def strip_tags(text: str) -> str:
    text = re.sub(r"<br\s*/?>", " ", text, flags=re.I)
    text = re.sub(r"<li[^>]*>", " ", text, flags=re.I)
    text = re.sub(r"</(p|li|tr|div|table|dd|dt)>", " ", text, flags=re.I)
    text = re.sub(r"<[^>]+>", "", text)
    text = html.unescape(text)
    text = text.replace("\xa0", " ")
    return re.sub(r"\s+", " ", text).strip()


def clean_doc(text: str) -> str:
    text = re.sub(r"<!--.*?-->", "", text, flags=re.S)
    text = re.sub(r"<script.*?</script>|<style.*?</style>", "", text, flags=re.S | re.I)
    return text


def truncate(text: str, limit: int) -> str:
    text = text.strip()
    if len(text) <= limit:
        return text
    cut = text[: limit - 1].rsplit(" ", 1)[0].rstrip(" ,;:")
    return cut + "…"


def parse_attr_table(table_html: str) -> list[dict]:
    attrs = []
    for row in re.findall(r"<tr[^>]*>(.*?)</tr>", table_html, re.S | re.I):
        cells = re.findall(r"<td[^>]*>(.*?)</td>", row, re.S | re.I)
        if len(cells) < 2:
            continue
        name = strip_tags(cells[0]).strip().lower()
        name = re.sub(r"\s+", " ", name)
        if not re.match(r"^[a-z][a-z0-9_-]*$", name):
            continue
        desc = strip_tags(cells[1])
        req = strip_tags(cells[2]) if len(cells) > 2 else ""
        if not desc and not req:
            continue
        attrs.append({"name": name, "description": truncate(desc, 500), "required": truncate(req, 140)})
    # De-duplicate by name keeping first.
    seen = set()
    out = []
    for a in attrs:
        if a["name"] in seen:
            continue
        seen.add(a["name"])
        out.append(a)
    return out


def parse_section(content: str, title: str) -> dict:
    headings = list(H3_RE.finditer(content))
    description = ""
    attributes = []
    for idx, match in enumerate(headings):
        label = strip_tags(match.group(1)).strip().lower()
        end = headings[idx + 1].start() if idx + 1 < len(headings) else len(content)
        body = content[match.end():end]
        if label == "description" and not description:
            para = re.search(r"<p[^>]*>(.*?)</p>", body, re.S | re.I)
            description = strip_tags(para.group(1) if para else body)
        elif label == "parameters" and not attributes:
            table = re.search(r"<table[^>]*>(.*?)</table>", body, re.S | re.I)
            if table:
                attributes = parse_attr_table(table.group(1))
    if not description:
        description = title
    return {"description": truncate(description, 520), "attributes": attributes}


def parse_doc_page(path: Path):
    text = clean_doc(path.read_text(encoding="utf-8", errors="replace"))
    headings = list(H2_RE.finditer(text))
    non_skip = [
        m for m in headings
        if strip_tags(m.group(2)).lower() not in SKIP_TITLES
    ]
    sections = []
    for idx, match in enumerate(headings):
        attrs_text = match.group(1)
        id_match = re.search(r'id="([^"]+)"', attrs_text)
        title = strip_tags(match.group(2))
        if not title or title.lower() in SKIP_TITLES:
            continue
        if id_match:
            ident = id_match.group(1).strip().lower()
        elif len(non_skip) == 1:
            ident = path.stem.lower()
        else:
            continue
        if not ident:
            continue
        end = headings[idx + 1].start() if idx + 1 < len(headings) else len(text)
        body = text[match.end():end]
        data = parse_section(body, title)
        aliases = []
        if "/" in title:
            for token in title.split("/"):
                alias = re.sub(r"[^a-z0-9_-]", "", token.strip().lower())
                if alias and alias != ident:
                    aliases.append(alias)
        data.update({"id": ident, "title": title, "aliases": aliases})
        sections.append(data)
    # Redirect pages.
    redirect = None
    m = re.search(r'(?:new home is|moved)\s*<a\s+href="([^"]+)"', text, re.I)
    if m:
        redirect = m.group(1).split("#")[0].strip().lower()
        if not redirect.endswith(".html"):
            redirect += ".html"
    return sections, redirect


def first_paragraph(fragment: str) -> str:
    for para in re.findall(r"<p[^>]*>(.*?)</p>", fragment, re.S | re.I):
        text = strip_tags(para)
        if text and not re.match(r"^(Since|Note|See)\b", text):
            return text
    return ""


def normalize_name(text: str) -> str:
    return re.sub(r"[^a-z0-9]", "", text.lower())


def type_name_candidates(sub_id: str, title: str) -> list[str]:
    candidates = []
    seen = set()

    def add(value: str):
        if value and value not in seen:
            seen.add(value)
            candidates.append(value)

    bases = [normalize_name(sub_id), normalize_name(title)]
    suffixes = ["selector", "select", "mapper", "resource", "filter", "condition", "comparator", "task", "type"]
    for base in bases:
        add(base)
        for suffix in suffixes:
            if base.endswith(suffix) and len(base) > len(suffix):
                add(base[: -len(suffix)])
        if base.endswith("mapper") and len(base) > 6:
            add(base[:-6])
        if base.endswith("select"):
            add(base[:-6])
        if base.endswith("selector"):
            add(base[:-8])
    return candidates


def parse_type_page(path: Path) -> list[dict]:
    text = clean_doc(path.read_text(encoding="utf-8", errors="replace"))
    h2s = list(H2_RE.finditer(text))
    non_skip = [m for m in h2s if strip_tags(m.group(2)).strip().lower() not in SKIP_TITLES]
    sections = []
    for idx, match in enumerate(h2s):
        title = strip_tags(match.group(2))
        if not title or title.lower() in SKIP_TITLES:
            continue
        id_match = re.search(r'id="([^"]+)"', match.group(1))
        if id_match:
            ident = id_match.group(1).strip().lower()
        elif len(non_skip) == 1:
            ident = path.stem.lower()
        else:
            continue
        end = h2s[idx + 1].start() if idx + 1 < len(h2s) else len(text)
        body = text[match.end():end]
        # The type's own attribute table precedes nested-element headings.
        head = body
        nested = re.search(r"<h3[^>]*>.*?</h3>", body, re.S | re.I)
        before_h3 = body[: nested.start()] if nested else body
        desc = first_paragraph(before_h3)
        table = re.search(r'<table[^>]*class="attr"[^>]*>(.*?)</table>', before_h3, re.S | re.I)
        if not table:
            table = re.search(r'<table[^>]*class="attr"[^>]*>(.*?)</table>', body, re.S | re.I)
        attributes = parse_attr_table(table.group(1)) if table else []
        if not desc:
            desc = first_paragraph(body)
        aliases = []
        if "/" in title:
            for token in title.split("/"):
                alias = normalize_name(token)
                if alias and alias != ident:
                    aliases.append(alias)
        subs = []
        h4s = list(re.finditer(r"<h4([^>]*)>(.*?)</h4>", body, re.S | re.I))
        for j, h4 in enumerate(h4s):
            sub_id_match = re.search(r'id="([^"]+)"', h4.group(1))
            sub_title = strip_tags(h4.group(2))
            if not sub_title:
                continue
            sub_end = h4s[j + 1].start() if j + 1 < len(h4s) else len(body)
            sub_body = body[h4.end():sub_end]
            sub_table = re.search(r'<table[^>]*class="attr"[^>]*>(.*?)</table>', sub_body, re.S | re.I)
            sub_attrs = parse_attr_table(sub_table.group(1)) if sub_table else []
            sub_desc = first_paragraph(sub_body)
            sub_id = sub_id_match.group(1).strip().lower() if sub_id_match else ""
            subs.append(
                {
                    "id": sub_id,
                    "title": sub_title,
                    "description": truncate(sub_desc or sub_title, 500),
                    "attributes": sub_attrs,
                    "candidates": type_name_candidates(sub_id, sub_title) if sub_id else [normalize_name(sub_title)],
                }
            )
        sections.append(
            {
                "id": ident,
                "title": title,
                "aliases": aliases,
                "description": truncate(desc or title, 520),
                "attributes": attributes,
                "subs": subs,
            }
        )
    return sections


def parse_types_directory(directory: Path):
    pages = {}
    redirects = {}
    for path in sorted(directory.glob("*.html")):
        sections = parse_type_page(path)
        if sections:
            pages[path.stem.lower()] = sections
        else:
            text = clean_doc(path.read_text(encoding="utf-8", errors="replace"))
            m = re.search(r'(?:new home is|moved)\s*<a\s+href="([^"]+)"', text, re.I)
            if m:
                target = m.group(1).split("#")[0].strip().lower()
                if not target.endswith(".html"):
                    target += ".html"
                redirects[path.name.lower()] = target
    return pages, redirects


def parse_directory(directory: Path):
    pages = {}
    redirects = {}
    for path in sorted(directory.glob("*.html")):
        sections, redirect = parse_doc_page(path)
        if redirect and not sections:
            redirects[path.name.lower()] = redirect
        else:
            pages[path.stem.lower()] = sections
    return pages, redirects


def jar_name_sets():
    tasks = set()
    types = set()
    components = set()
    classes = {}
    for jar in sorted(glob.glob(str(ANT / "lib" / "*.jar"))):
        try:
            z = zipfile.ZipFile(jar)
        except Exception:
            continue
        for entry in z.namelist():
            if entry.endswith("antlib.xml"):
                try:
                    data = re.sub(r"<!--.*?-->", "", z.read(entry).decode("utf-8", "replace"), flags=re.S)
                    root = ET.fromstring(data)
                except Exception:
                    continue
                for child in root:
                    tag = child.tag.split("}")[-1].lower()
                    name = child.attrib.get("name", "").strip().lower()
                    if not name:
                        continue
                    if tag == "taskdef":
                        tasks.add(name)
                        classes[name] = child.attrib.get("classname", "")
                    elif tag == "typedef":
                        types.add(name)
                        classes[name] = child.attrib.get("classname", "")
                    elif tag in ("componentdef", "macrodef"):
                        components.add(name)
            elif entry.endswith("defaults.properties") and (
                "/taskdefs/" in entry or "/types/" in entry
            ):
                data = z.read(entry).decode("utf-8", "replace")
                for line in data.splitlines():
                    line = line.strip()
                    if not line or line.startswith("#") or "=" not in line:
                        continue
                    name, cls = [p.strip().lower() for p in line.split("=", 1)]
                    if not name:
                        continue
                    if "/taskdefs/" in entry:
                        tasks.add(name)
                    else:
                        types.add(name)
                    classes[name] = cls
    return tasks, types, components, classes


def resolve_sections(page_stem, pages, redirects):
    if page_stem in pages:
        return pages[page_stem]
    target = redirects.get(page_stem + ".html")
    if target:
        stem = target[:-5].lower() if target.endswith(".html") else target.lower()
        if stem in pages:
            return pages[stem]
    return []


def parse_properties_doc():
    path = MANUAL / "properties.html"
    text = clean_doc(path.read_text(encoding="utf-8", errors="replace"))
    props = {}
    for m in re.finditer(r"<dt><code>(.*?)</code></dt>\s*<dd>(.*?)</dd>", text, re.S | re.I):
        name = strip_tags(m.group(1)).strip()
        desc = strip_tags(m.group(2)).strip()
        if name:
            props[name] = truncate(desc, 400)
    return props


def rust_str(s: str) -> str:
    out = ['"']
    for ch in s:
        if ch == "\\":
            out.append("\\\\")
        elif ch == '"':
            out.append('\\"')
        elif ch == "\n":
            out.append("\\n")
        elif ch == "\r":
            out.append("\\r")
        elif ch == "\t":
            out.append("\\t")
        elif ord(ch) < 0x20 or ord(ch) == 0x7f:
            out.append(f"\\u{{{ord(ch):x}}}")
        else:
            out.append(ch)
    out.append('"')
    return "".join(out)


def main():
    tasks_jar, types_jar, components, classes = jar_name_sets()
    task_pages, task_redirects = parse_directory(MANUAL / "Tasks")
    type_pages, type_redirects = parse_types_directory(MANUAL / "Types")

    def collect(kind, names, pages, redirects):
        docs = {}
        # Prefer a page whose file name is the declared name (fileset.html must
        # win over classfileset.html, whose section id is also "fileset").
        for page_stem, sections in pages.items():
            if not sections:
                continue
            if len(sections) == 1 and page_stem in names:
                section = sections[0]
                docs.setdefault(page_stem, section)
                for alias in section.get("aliases", []):
                    if alias in names:
                        docs.setdefault(alias, section)
                continue
            for section in sections:
                if section["id"] in names:
                    docs.setdefault(section["id"], section)
                for alias in section.get("aliases", []):
                    if alias in names:
                        docs.setdefault(alias, section)
        # Redirects: assign target doc to filename stem when that stem is a known name.
        for filename, target in redirects.items():
            stem = filename[:-5].lower() if filename.endswith(".html") else filename.lower()
            if stem not in names:
                continue
            target_sections = resolve_sections(stem, pages, redirects)
            if not target_sections and target.endswith(".html"):
                target_sections = pages.get(target[:-5].lower(), [])
            if len(target_sections) == 1:
                docs[stem] = target_sections[0]
            elif target_sections:
                docs.setdefault(stem, target_sections[0])
        # Section ids that are not in jar names (e.g. optional docs) are included too.
        entries = {}
        for name, data in docs.items():
            entries[name] = {
                "name": name,
                "description": data["description"],
                "attributes": data["attributes"],
            }
        for name in names:
            if name in entries:
                continue
            sections = resolve_sections(name, pages, redirects)
            if len(sections) == 1:
                data = sections[0]
            else:
                data = {"description": f"Apache Ant {kind}.", "attributes": []}
            entries[name] = {"name": name, "description": data["description"], "attributes": data["attributes"]}
        return entries

    tasks = collect("task", tasks_jar, task_pages, task_redirects)
    task_fallbacks = {
        "attributenamespacedef": "Declares a namespace prefix for attributes",
        "blgenclient": "Generates a Borland Enterprise Server client",
        "classloader": "Internal task that manages Ant class loaders",
        "commandlauncher": "Internal task that configures the command launcher",
        "copypath": "Copies a path-like structure",
        "cvschangelog": "Generates a changelog from a CVS repository",
        "execon": "Runs an executable on a set of files (deprecated, use apply)",
        "record": "Records the build log to a file or the console",
        "renameext": "Renames file extensions (deprecated)",
        "wljspc": "Compiles JSPs with WebLogic JSP compiler",
        "xslt": "Processes XML with XSLT (alias of style)",
    }
    for name, description in task_fallbacks.items():
        if name in tasks and tasks[name]["description"] == "Apache Ant task.":
            tasks[name]["description"] = description

    # Types: top-level sections plus documented sub-types (selectors, resources,
    # mappers, conditions...) mapped onto the names declared by Ant's jars.
    types = {}
    # Pass 1: top-level type pages take precedence over embedded sub-sections.
    for page_stem, sections in type_pages.items():
        if not sections:
            continue
        if len(sections) == 1 and page_stem in types_jar:
            section = sections[0]
            types.setdefault(
                page_stem,
                {
                    "name": page_stem,
                    "description": section["description"],
                    "attributes": section["attributes"],
                },
            )
            for alias in section["aliases"]:
                if alias in types_jar and alias not in types:
                    types[alias] = {
                        "name": alias,
                        "description": section["description"],
                        "attributes": section["attributes"],
                    }
            continue
        for section in sections:
            if section["id"] in types_jar:
                types.setdefault(
                    section["id"],
                    {
                        "name": section["id"],
                        "description": section["description"],
                        "attributes": section["attributes"],
                    },
                )
            for alias in section["aliases"]:
                if alias in types_jar and alias not in types:
                    types[alias] = {
                        "name": alias,
                        "description": section["description"],
                        "attributes": section["attributes"],
                    }
    # Pass 2: documented sub-types (selectors, resources, mappers...).
    for page_stem, sections in type_pages.items():
        for section in sections:
            for sub in section["subs"]:
                target = next((c for c in sub["candidates"] if c in types_jar), None)
                if target and target not in types:
                    types[target] = {
                        "name": target,
                        "description": sub["description"],
                        "attributes": sub["attributes"],
                    }
    # Conditions share the same <h4 id="..."> documentation layout.
    conditions_page = MANUAL / "Tasks" / "conditions.html"
    if conditions_page.exists():
        for section in parse_type_page(conditions_page):
            for sub in section["subs"]:
                target = next((c for c in sub["candidates"] if c in types_jar), None)
                if target and target not in types:
                    types[target] = {
                        "name": target,
                        "description": sub["description"],
                        "attributes": sub["attributes"],
                    }
    type_fallbacks = {
        "path": "A path-like structure holding a list of path elements (also known as classpath).",
        "description": "Supplies a project or target description.",
        "filterreader": "Base type for custom filter readers used in filter chains.",
        "concatfilter": "Filter that concatenates filtered content.",
        "substitution": "A token and its replacement value used by a filter set.",
        "reverse": "Reverses the order of a resource collection.",
        "first": "Selects the first resources of a collection.",
        "last": "Selects the last resources of a collection.",
        "compare": "Compares two resources for equality or ordering.",
        "content": "Compares resource content.",
        "name": "Compares resource names.",
        "exists": "Selects resources that exist.",
        "hasfreespace": "Checks that a filesystem has free space.",
        "resourcecontains": "Checks whether a resource contains a string.",
        "resourceexists": "Checks whether a resource exists.",
        "resourcesmatch": "Checks whether several resources match.",
        "matches": "Checks a string against a regular expression.",
        "javaversion": "Checks the Java version.",
        "islastmodified": "Checks whether a resource has a modification time.",
        "instanceof": "Checks whether an object is an instance of a class.",
        "scriptcondition": "A condition implemented in a script language.",
        "isfailure": "Checks whether a condition or reference represents a failure.",
        "isfalse": "Checks whether a value is false.",
        "istrue": "Checks whether a value is true.",
        "isreference": "Checks whether a reference exists.",
        "isset": "Checks whether a property is set.",
        "equals": "Checks whether two values are equal.",
        "xor": "Boolean exclusive-or condition.",
        "http": "Checks an HTTP resource for availability.",
        "socket": "Checks whether a TCP socket is reachable.",
        "filesmatch": "Checks whether two files have identical content.",
        "issigned": "Checks whether a JAR file is signed.",
        "isfileselected": "Checks whether a file is selected by a FileSet.",
        "typefound": "Checks whether a data type is defined.",
        "parsersupports": "Checks whether an XML parser feature is supported.",
        "isreachable": "Checks whether a resource is reachable.",
        "os": "Checks the operating system family.",
        "containsregexp": "Checks whether a string contains a regular expression match.",
    }
    for name, description in type_fallbacks.items():
        if name in types_jar and name in types and types[name]["description"] in ("Apache Ant type.", name):
            types[name]["description"] = description
    for name in types_jar:
        if name not in types:
            sections = resolve_sections(name, type_pages, type_redirects)
            if len(sections) == 1:
                section = sections[0]
                types[name] = {
                    "name": name,
                    "description": section["description"],
                    "attributes": section["attributes"],
                }
            else:
                types[name] = {"name": name, "description": "Apache Ant type.", "attributes": []}
    for t in tasks:
        types.pop(t, None)

    # Properties from manual + standard JVM system properties + dynamic families.
    props = parse_properties_doc()
    system_props = {
        "java.home": "Java installation directory (system property)",
        "java.version": "Java runtime version (system property)",
        "java.vendor": "Java runtime vendor (system property)",
        "java.vendor.url": "Java vendor URL (system property)",
        "java.class.path": "Java class path (system property)",
        "java.library.path": "Java native library search path (system property)",
        "java.io.tmpdir": "Default temporary file directory (system property)",
        "java.compiler": "Java compiler to use (system property)",
        "java.specification.version": "Java platform specification version (system property)",
        "java.specification.vendor": "Java platform specification vendor (system property)",
        "java.specification.name": "Java platform specification name (system property)",
        "java.vm.version": "Java VM implementation version (system property)",
        "java.vm.vendor": "Java VM implementation vendor (system property)",
        "java.vm.name": "Java VM implementation name (system property)",
        "java.vm.specification.version": "Java VM specification version (system property)",
        "java.vm.specification.vendor": "Java VM specification vendor (system property)",
        "java.vm.specification.name": "Java VM specification name (system property)",
        "os.name": "Operating system name (system property)",
        "os.arch": "Operating system architecture (system property)",
        "os.version": "Operating system version (system property)",
        "user.name": "User account name (system property)",
        "user.home": "User home directory (system property)",
        "user.dir": "Current working directory (system property)",
        "file.separator": "File separator of the platform (system property)",
        "path.separator": "Path separator of the platform (system property)",
        "line.separator": "Line separator of the platform (system property)",
        "ant.file.type": "Type of the build file: file or url",
        "ant.file.<projectname>": "Absolute path of the build file of a project (also ant.file.type.<projectname>)",
        "ant.project.invoked-targets": "Comma-separated list of targets invoked for this run",
    }
    for name, desc in system_props.items():
        props.setdefault(name, desc)
    # Keep manual order first, then extras alphabetically.
    manual_order = list(parse_properties_doc().keys())
    ordered_props = [(n, props[n]) for n in manual_order if n in props]
    ordered_props += sorted((n, d) for n, d in props.items() if n not in manual_order)

    out = []
    out.append("//! Generated by `tools/gen_ant_metadata.py` from the Apache Ant 1.10.15 distribution")
    out.append("//! (manual HTML + `lib/*.jar` antlib.xml / defaults.properties).")
    out.append("//! Apache Ant is licensed under the Apache License 2.0; see https://ant.apache.org/.")
    out.append("")
    out.append("#[derive(Clone, Copy)]")
    out.append("pub struct MetaAttribute {")
    out.append("    pub name: &'static str,")
    out.append("    pub description: &'static str,")
    out.append("    pub required: &'static str,")
    out.append("}")
    out.append("")
    out.append("#[derive(Clone, Copy)]")
    out.append("pub struct MetaEntry {")
    out.append("    pub name: &'static str,")
    out.append("    pub description: &'static str,")
    out.append("    pub attributes: &'static [MetaAttribute],")
    out.append("}")
    out.append("")
    out.append("const fn a(name: &'static str, description: &'static str, required: &'static str) -> MetaAttribute {")
    out.append("    MetaAttribute { name, description, required }")
    out.append("}")
    out.append("")
    out.append("const fn e(name: &'static str, description: &'static str, attributes: &'static [MetaAttribute]) -> MetaEntry {")
    out.append("    MetaEntry { name, description, attributes }")
    out.append("}")
    out.append("")

    def emit(entries, const_name):
        out.append(f"pub static {const_name}: &[MetaEntry] = &[")
        for name in sorted(entries):
            entry = entries[name]
            out.append(f"    e(")
            out.append(f"        {rust_str(entry['name'])},")
            out.append(f"        {rust_str(entry['description'])},")
            if entry["attributes"]:
                out.append("        &[")
                for attr in entry["attributes"]:
                    out.append(
                        f"            a({rust_str(attr['name'])}, {rust_str(attr['description'])}, {rust_str(attr['required'])}),"
                    )
                out.append("        ],")
            else:
                out.append("        &[],")
            out.append("    ),")
        out.append("];")
        out.append("")

    emit(tasks, "BUILTIN_TASKS")
    emit(types, "BUILTIN_TYPES")
    out.append("pub static BUILTIN_PROPERTIES: &[(&str, &str)] = &[")
    for name, desc in ordered_props:
        out.append(f"    ({rust_str(name)}, {rust_str(desc)}),")
    out.append("];")
    out.append("")
    OUT.write_text("\n".join(out), encoding="utf-8")

    # Report.
    documented = sum(1 for t in tasks.values() if t["attributes"])
    documented_types = sum(1 for t in types.values() if t["attributes"])
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes)")
    print(f"tasks: {len(tasks)} (with attributes: {documented})")
    print(f"types: {len(types)} (with attributes: {documented_types})")
    print(f"properties: {len(ordered_props)}")
    print("tasks without docs:", ", ".join(sorted(n for n, t in tasks.items() if t["description"] == "Apache Ant task.")))
    print("types without docs:", ", ".join(sorted(n for n, t in types.items() if t["description"] == "Apache Ant type.")))
    print("attr total tasks:", sum(len(t["attributes"]) for t in tasks.values()))
    print("attr total types:", sum(len(t["attributes"]) for t in types.values()))
    if "--list" in sys.argv:
        print("TASKS:", ", ".join(sorted(tasks)))
        print("TYPES:", ", ".join(sorted(types)))


if __name__ == "__main__":
    main()

