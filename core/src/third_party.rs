// SPDX-License-Identifier: MPL-2.0
//! Inspects and removes third-party HMI plugins and companion installs (such as
//! standalone NbtAad or NBTApps) on the head unit.
//!
//! Only fixed paths under iDrive's plugin directories and known companion roots
//! are ever deleted; `PluginsCoded`, `NbtManager`, `.NbtManager.setup`, and
//! `.NbtManager.old` are never touched. Commands use only plain QNX 6.5 tools
//! without single quotes or `printf`/`rmdir`.

pub const RO_PLUGINS: &str = "/opt/hmi/ID5/data/ro/Plugins";
pub const VAR_PLUGINS: &str = "/var/opt/hmi/data/ID5/Plugins";
pub const OPT_AA: &str = "/opt/aa";
pub const VAR_AA: &str = "/var/opt/aa";
pub const VAR_NBTAPP: &str = "/var/opt/nbtapp";

pub const OWN_CONNECTOR_ID: u32 = 220;
pub const OWN_FOCUS_IDS: [u32; 4] = [32755, 32756, 32757, 32758];
pub const AA_CONNECTOR_ID: u32 = 210;
pub const NBTAPP_CONNECTOR_ID: u32 = 211;

pub const INSPECT_MAX: usize = 256 * 1024;
pub const INSPECT_SECONDS: u64 = 30;

/// Read-only remote command enumerating third-party plugin directories (outside
/// `NbtManager`, `.NbtManager.setup`, `.NbtManager.old`) and companion installs.
pub const INSPECT_COMMAND: &str = "for pair in ro:/opt/hmi/ID5/data/ro/Plugins var:/var/opt/hmi/data/ID5/Plugins; do scope=${pair%%:*}; base=${pair#*:}; if test -d \"$base\" && test ! -L \"$base\"; then for d in \"$base\"/*; do test -e \"$d\" || test -L \"$d\" || continue; name=${d##*/}; case \"$name\" in NbtManager|.NbtManager.setup|.NbtManager.old|ActiveSeating|SecurityMenu) continue;; esac; echo \"===PLUGIN $scope $name\"; if test -L \"$d\"; then echo \"===SYMLINK\"; continue; fi; if test ! -d \"$d\"; then echo \"===NOTDIR\"; continue; fi; for f in \"$d\"/*.manifest; do if test -f \"$f\"; then echo \"===MANIFEST\"; cat \"$f\"; echo \"\"; fi; done; for f in \"$d\"/*.xml; do if test -f \"$f\"; then echo \"===XML\"; cat \"$f\"; echo \"\"; fi; done; for f in \"$d\"/*.p12 \"$d\"/*.p7b; do if test -f \"$f\"; then echo \"===SIGNED\"; break; fi; done; done; fi; done; if test -e /opt/aa || test -L /opt/aa; then echo \"===COMPANION opt_aa\"; fi; if test -e /var/opt/aa || test -L /var/opt/aa; then echo \"===COMPANION var_aa\"; fi; if test -e /var/opt/nbtapp || test -L /var/opt/nbtapp; then echo \"===COMPANION var_nbtapp\"; fi; echo \"===END\"";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    Ro,
    Var,
    Data,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Plugin,
    Companion,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub location: Location,
    pub paths: Vec<String>,
    pub connector_ids: Vec<u32>,
    pub focus_ids: Vec<u32>,
    pub id_conflict: bool,
    pub runtime_conflict: bool,
    pub removable: bool,
    pub needs_restart: bool,
    pub needs_remount: bool,
    pub stop_agent: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub known: bool,
    pub items: Vec<Item>,
}

/// Validates an item identifier before issuing any remote inspection or
/// removal command.
pub fn valid_item_id(id: &str) -> bool {
    if matches!(id, "companion:aa" | "companion:nbtapp") {
        return true;
    }
    if let Some(name) = id.strip_prefix("plugin:ro:") {
        return valid_plugin_name(name);
    }
    if let Some(name) = id.strip_prefix("plugin:var:") {
        return valid_plugin_name(name);
    }
    false
}

/// Only plain ASCII single-segment directory names unrelated to NBT Manager are
/// ever placed in shell removal commands.
pub fn valid_plugin_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && !matches!(
            name,
            "NbtManager" | ".NbtManager.setup" | ".NbtManager.old" | "ActiveSeating" | "SecurityMenu"
        )
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn strip_xml_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        if let Some(end) = after.find("-->") {
            rest = &after[end + 3..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn find_tag_blocks(text: &str, tag: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let open = format!("<{}", tag.to_ascii_lowercase());
    let close = format!("</{}", tag.to_ascii_lowercase());
    let mut blocks = Vec::new();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(&open) {
        let start = pos + rel;
        let after_name = start + open.len();
        let Some(&next) = lower.as_bytes().get(after_name) else {
            break;
        };
        if !matches!(next, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
            pos = after_name;
            continue;
        }
        let Some(gt_rel) = lower[after_name..].find('>') else {
            break;
        };
        let content_start = after_name + gt_rel + 1;
        if lower[after_name..after_name + gt_rel]
            .trim_end()
            .ends_with('/')
        {
            pos = content_start;
            continue;
        }
        let Some(close_rel) = lower[content_start..].find(&close) else {
            break;
        };
        let close_start = content_start + close_rel;
        let Some(close_gt) = lower[close_start..].find('>') else {
            break;
        };
        blocks.push(text[content_start..close_start].to_owned());
        pos = close_start + close_gt + 1;
    }
    blocks
}

pub fn parse_manifest_connectors(xml: &str) -> Vec<u32> {
    let clean = strip_xml_comments(xml);
    let mut ids = Vec::new();
    for connector in find_tag_blocks(&clean, "pluginAppConnector") {
        for raw_id in find_tag_blocks(&connector, "id") {
            if let Ok(value) = raw_id.trim().parse::<u32>() {
                ids.push(value);
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

pub fn parse_xml_focus_ids(xml: &str) -> Vec<u32> {
    let clean = strip_xml_comments(xml);
    let lower = clean.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let key = "entrybuttonfocusid";
    let mut ids = Vec::new();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(key) {
        let start = pos + rel;
        let mut cursor = start + key.len();
        let boundary_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'_';
        if !boundary_ok {
            pos = cursor;
            continue;
        }
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if bytes.get(cursor) != Some(&b'=') {
            pos = cursor;
            continue;
        }
        cursor += 1;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        let Some(&quote) = bytes.get(cursor) else {
            break;
        };
        if quote != b'"' && quote != b'\'' {
            pos = cursor;
            continue;
        }
        cursor += 1;
        let digits_start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if cursor > digits_start
            && bytes.get(cursor) == Some(&quote)
            && let Ok(value) = lower[digits_start..cursor].parse::<u32>()
        {
            ids.push(value);
        }
        pos = cursor;
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

#[derive(Default)]
struct RawPlugin {
    scope: String,
    name: String,
    manifests: String,
    xmls: String,
    signed: bool,
}

enum Section {
    Manifest,
    Xml,
}

pub fn parse(stdout: &[u8]) -> Option<Status> {
    let text = String::from_utf8_lossy(stdout);
    let mut raw_plugins = Vec::new();
    let mut current: Option<RawPlugin> = None;
    let mut section: Option<Section> = None;
    let mut opt_aa = false;
    let mut var_aa = false;
    let mut var_nbtapp = false;
    let mut saw_end = false;

    for raw_line in text.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line == "===END" {
            if let Some(plugin) = current.take() {
                raw_plugins.push(plugin);
            }
            saw_end = true;
            break;
        }
        if let Some(rest) = line.strip_prefix("===PLUGIN ") {
            if let Some(plugin) = current.take() {
                raw_plugins.push(plugin);
            }
            section = None;
            let (scope, name) = rest.split_once(' ')?;
            if scope != "ro" && scope != "var" {
                return None;
            }
            current = Some(RawPlugin {
                scope: scope.to_owned(),
                name: name.to_owned(),
                ..RawPlugin::default()
            });
            continue;
        }
        if let Some(tag) = line.strip_prefix("===COMPANION ") {
            if let Some(plugin) = current.take() {
                raw_plugins.push(plugin);
            }
            section = None;
            match tag {
                "opt_aa" => opt_aa = true,
                "var_aa" => var_aa = true,
                "var_nbtapp" => var_nbtapp = true,
                _ => return None,
            }
            continue;
        }
        if line == "===SYMLINK" || line == "===NOTDIR" {
            section = None;
            continue;
        }
        if line == "===SIGNED" {
            if let Some(plugin) = &mut current {
                plugin.signed = true;
            }
            section = None;
            continue;
        }
        if line == "===MANIFEST" {
            section = Some(Section::Manifest);
            continue;
        }
        if line == "===XML" {
            section = Some(Section::Xml);
            continue;
        }
        if let (Some(plugin), Some(sec)) = (&mut current, &section) {
            match sec {
                Section::Manifest => {
                    plugin.manifests.push_str(line);
                    plugin.manifests.push('\n');
                }
                Section::Xml => {
                    plugin.xmls.push_str(line);
                    plugin.xmls.push('\n');
                }
            }
        }
    }

    if !saw_end {
        return None;
    }

    let mut items = Vec::new();
    let mut grouped_aa = false;
    let mut grouped_nbtapp = false;

    for raw in raw_plugins {
        if raw.signed
            || matches!(
                raw.name.as_str(),
                "NbtManager"
                    | ".NbtManager.setup"
                    | ".NbtManager.old"
                    | "ActiveSeating"
                    | "SecurityMenu"
            )
        {
            continue;
        }
        let valid = valid_plugin_name(&raw.name);
        let base = if raw.scope == "var" {
            VAR_PLUGINS
        } else {
            RO_PLUGINS
        };
        let location = if raw.scope == "var" {
            Location::Var
        } else {
            Location::Ro
        };
        let mut paths = if valid {
            vec![format!("{base}/{}", raw.name)]
        } else {
            Vec::new()
        };
        let connector_ids = parse_manifest_connectors(&raw.manifests);
        let focus_ids = parse_xml_focus_ids(&raw.xmls);
        let id_conflict = connector_ids.contains(&OWN_CONNECTOR_ID)
            || focus_ids.iter().any(|id| OWN_FOCUS_IDS.contains(id));
        let is_aa = raw.name == "NbtAad" || connector_ids.contains(&AA_CONNECTOR_ID);
        let is_nbtapp = raw.name == "NbtApp" || connector_ids.contains(&NBTAPP_CONNECTOR_ID);

        if valid && is_aa && !grouped_aa {
            if opt_aa {
                paths.push(OPT_AA.into());
            }
            if var_aa {
                paths.push(VAR_AA.into());
            }
            grouped_aa = true;
        }
        if valid && is_nbtapp && !grouped_nbtapp {
            if var_nbtapp {
                paths.push(VAR_NBTAPP.into());
            }
            grouped_nbtapp = true;
        }

        let needs_restart = paths
            .iter()
            .any(|p| p.starts_with(RO_PLUGINS) || p.starts_with(VAR_PLUGINS));
        let needs_remount = paths.iter().any(|p| p.starts_with("/opt/"));
        let stop_agent = is_nbtapp || paths.iter().any(|p| p == VAR_NBTAPP);
        let runtime_conflict = is_aa
            || is_nbtapp
            || paths
                .iter()
                .any(|p| matches!(p.as_str(), OPT_AA | VAR_AA | VAR_NBTAPP));

        items.push(Item {
            id: format!("plugin:{}:{}", raw.scope, raw.name),
            kind: Kind::Plugin,
            name: raw.name,
            location,
            paths,
            connector_ids,
            focus_ids,
            id_conflict,
            runtime_conflict,
            removable: valid,
            needs_restart,
            needs_remount,
            stop_agent,
        });
    }

    if !grouped_aa && (opt_aa || var_aa) {
        let mut paths = Vec::new();
        if opt_aa {
            paths.push(OPT_AA.into());
        }
        if var_aa {
            paths.push(VAR_AA.into());
        }
        items.push(Item {
            id: "companion:aa".into(),
            kind: Kind::Companion,
            name: "Standalone Android Auto".into(),
            location: if opt_aa { Location::Ro } else { Location::Data },
            paths,
            connector_ids: Vec::new(),
            focus_ids: Vec::new(),
            id_conflict: false,
            runtime_conflict: true,
            removable: true,
            needs_restart: false,
            needs_remount: opt_aa,
            stop_agent: false,
        });
    }

    if !grouped_nbtapp && var_nbtapp {
        items.push(Item {
            id: "companion:nbtapp".into(),
            kind: Kind::Companion,
            name: "NBTApps".into(),
            location: Location::Data,
            paths: vec![VAR_NBTAPP.into()],
            connector_ids: Vec::new(),
            focus_ids: Vec::new(),
            id_conflict: false,
            runtime_conflict: true,
            removable: true,
            needs_restart: false,
            needs_remount: false,
            stop_agent: true,
        });
    }

    Some(Status { known: true, items })
}

fn allowed_path(path: &str) -> bool {
    if matches!(path, OPT_AA | VAR_AA | VAR_NBTAPP) {
        return true;
    }
    if let Some(name) = path
        .strip_prefix(RO_PLUGINS)
        .and_then(|rest| rest.strip_prefix('/'))
    {
        return valid_plugin_name(name);
    }
    if let Some(name) = path
        .strip_prefix(VAR_PLUGINS)
        .and_then(|rest| rest.strip_prefix('/'))
    {
        return valid_plugin_name(name);
    }
    false
}

/// Returns every removable third-party plugin and companion install found on
/// the head unit so installing NBT Manager starts from a clean stock state.
pub fn cleanup_candidates(status: &Status) -> Vec<&Item> {
    if !status.known {
        return Vec::new();
    }
    status.items.iter().filter(|item| item.removable).collect()
}

/// Builds a single QNX shell command to remove all validated `items`. Deletes
/// `/var/opt/nbtapp/agent` before a second `slay nbtagent` when removing NBTApps
/// so `nbtlaunch.sh` cannot respawn `nbtagent` between stop and deletion.
/// Never issues `slay nbt-aad` (which would kill NBT Manager's own Android Auto daemon).
pub fn clean_command(items: &[&Item]) -> Option<String> {
    if items.is_empty()
        || items
            .iter()
            .any(|item| !item.removable || item.paths.is_empty() || !item.paths.iter().all(|p| allowed_path(p)))
    {
        return None;
    }
    let mut unique_paths: Vec<&str> = Vec::new();
    for item in items {
        for path in &item.paths {
            if !unique_paths.contains(&path.as_str()) {
                unique_paths.push(path.as_str());
            }
        }
    }
    if unique_paths.is_empty() {
        return None;
    }
    let stop_agent = items.iter().any(|item| item.stop_agent);
    let has_var_nbtapp = unique_paths.contains(&VAR_NBTAPP);
    let checks = unique_paths
        .iter()
        .map(|p| format!("test ! -e {p} && test ! -L {p}"))
        .collect::<Vec<_>>()
        .join(" && ");
    let rm = format!("rm -rf {}; {checks} && echo REMOVED", unique_paths.join(" "));
    if stop_agent && has_var_nbtapp {
        Some(format!(
            "(slay nbtagent) >/dev/null 2>&1; rm -rf {VAR_NBTAPP}/agent; (slay nbtagent) >/dev/null 2>&1; {rm}"
        ))
    } else if stop_agent {
        Some(format!("(slay nbtagent) >/dev/null 2>&1; {rm}"))
    } else {
        Some(rm)
    }
}

/// Builds the removal command strictly from allowlisted paths. Never issues
/// `slay nbt-aad` (which would kill NBT Manager's own Android Auto daemon).
pub fn remove_command(item: &Item) -> Option<String> {
    clean_command(&[item])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_item_ids_and_plugin_names_strictly() {
        for good in ["companion:aa", "companion:nbtapp", "plugin:ro:NbtAad", "plugin:var:Other"] {
            assert!(valid_item_id(good), "{good}");
        }
        for bad in [
            "",
            "../bad",
            "companion:other",
            "plugin:ro:NbtManager",
            "plugin:data:Foo",
            "plugin:ro:a b",
            "plugin:ro:../x",
        ] {
            assert!(!valid_item_id(bad), "{bad}");
        }
        for good in ["NbtAad", "NbtApp", "my-plugin_1.0"] {
            assert!(valid_plugin_name(good), "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            "NbtManager",
            ".NbtManager.setup",
            ".NbtManager.old",
            "a/b",
            "a b",
            "a'b",
            "../x",
            &"a".repeat(65),
        ] {
            assert!(!valid_plugin_name(bad), "{bad}");
        }
    }

    #[test]
    fn parses_connectors_and_focus_ids_ignoring_comments() {
        let manifest = r#"
        <?xml version="1.0"?>
        <!-- <pluginAppConnector><id>999</id></pluginAppConnector> -->
        <plugin>
          <pluginAppConnector>
            <type>Etch</type>
            <id>210</id>
          </pluginAppConnector>
          <pluginAppConnector>
            <id> 220 </id>
          </pluginAppConnector>
        </plugin>
        "#;
        assert_eq!(parse_manifest_connectors(manifest), vec![210, 220]);

        let xml = r#"
        <!-- entryButtonFocusID="99999" -->
        <pluginApps>
          <pluginApp entryButtonFocusID="32752" insertAfterFocusID="2270"/>
          <pluginApp entrybuttonfocusid='32755'/>
        </pluginApps>
        "#;
        assert_eq!(parse_xml_focus_ids(xml), vec![32752, 32755]);
    }

    #[test]
    fn groups_companions_and_flags_id_and_runtime_conflicts() {
        let out = b"\
===PLUGIN ro NbtAad\n\
===MANIFEST\n<plugin><pluginAppConnector><id>210</id></pluginAppConnector></plugin>\n\
===XML\n<pluginApps><pluginApp entryButtonFocusID=\"32752\"/><pluginApp entryButtonFocusID=\"32753\"/></pluginApps>\n\
===PLUGIN var Custom\n\
===MANIFEST\n<plugin><pluginAppConnector><id>220</id></pluginAppConnector></plugin>\n\
===XML\n<pluginApps><pluginApp entryButtonFocusID=\"32756\"/></pluginApps>\n\
===PLUGIN ro Bad Name\n\
===SYMLINK\n\
===COMPANION opt_aa\n\
===COMPANION var_aa\n\
===COMPANION var_nbtapp\n\
===END\n";

        let status = parse(out).unwrap();
        assert!(status.known);
        assert_eq!(status.items.len(), 4);

        let aad = &status.items[0];
        assert_eq!(aad.id, "plugin:ro:NbtAad");
        assert_eq!(aad.kind, Kind::Plugin);
        assert_eq!(aad.location, Location::Ro);
        assert_eq!(
            aad.paths,
            vec!["/opt/hmi/ID5/data/ro/Plugins/NbtAad", "/opt/aa", "/var/opt/aa"]
        );
        assert_eq!(aad.connector_ids, vec![210]);
        assert_eq!(aad.focus_ids, vec![32752, 32753]);
        assert!(!aad.id_conflict);
        assert!(aad.runtime_conflict);
        assert!(aad.removable);
        assert!(aad.needs_restart);
        assert!(aad.needs_remount);
        assert!(!aad.stop_agent);

        let custom = &status.items[1];
        assert_eq!(custom.id, "plugin:var:Custom");
        assert_eq!(custom.location, Location::Var);
        assert_eq!(custom.paths, vec!["/var/opt/hmi/data/ID5/Plugins/Custom"]);
        assert!(custom.id_conflict);
        assert!(!custom.runtime_conflict);
        assert!(custom.removable);
        assert!(custom.needs_restart);
        assert!(!custom.needs_remount);

        let bad = &status.items[2];
        assert_eq!(bad.name, "Bad Name");
        assert!(!bad.removable);
        assert!(bad.paths.is_empty());
        assert!(remove_command(bad).is_none());

        let nbtapp = &status.items[3];
        assert_eq!(nbtapp.id, "companion:nbtapp");
        assert_eq!(nbtapp.kind, Kind::Companion);
        assert_eq!(nbtapp.location, Location::Data);
        assert_eq!(nbtapp.paths, vec!["/var/opt/nbtapp"]);
        assert!(nbtapp.runtime_conflict);
        assert!(nbtapp.stop_agent);
        assert!(!nbtapp.needs_remount);
        assert!(!nbtapp.needs_restart);

        let nbtapp_cmd = remove_command(nbtapp).unwrap();
        assert_eq!(
            nbtapp_cmd,
            "(slay nbtagent) >/dev/null 2>&1; rm -rf /var/opt/nbtapp/agent; (slay nbtagent) >/dev/null 2>&1; rm -rf /var/opt/nbtapp; test ! -e /var/opt/nbtapp && test ! -L /var/opt/nbtapp && echo REMOVED"
        );
        assert!(!nbtapp_cmd.contains("nbt-aad"));
    }

    #[test]
    fn groups_nbtapp_companion_onto_nbtapp_plugin_and_rejects_bad_paths() {
        let out = b"\
===PLUGIN var NbtApp\n\
===MANIFEST\n<plugin><pluginAppConnector><id>211</id></pluginAppConnector></plugin>\n\
===COMPANION opt_aa\n\
===COMPANION var_nbtapp\n\
===END\n";
        let status = parse(out).unwrap();
        assert_eq!(status.items.len(), 2);
        let nbtapp = &status.items[0];
        assert_eq!(
            nbtapp.paths,
            vec!["/var/opt/hmi/data/ID5/Plugins/NbtApp", "/var/opt/nbtapp"]
        );
        assert!(nbtapp.stop_agent && nbtapp.needs_restart && !nbtapp.needs_remount);
        let aa = &status.items[1];
        assert_eq!(aa.id, "companion:aa");
        assert!(aa.needs_remount && !aa.needs_restart && aa.runtime_conflict);

        for bad_path in [
            "/opt/hmi/ID5/data/ro/Plugins/NbtManager",
            "/opt/hmi/ID5/data/ro/PluginsCoded/Foo",
            "/opt/hmi/ID5/data/ro/Plugins/../x",
            "/opt/hmi/ID5/data/ro/Plugins/a b",
            "/opt/hmi/ID5/data/ro/Plugins/a'b",
            "/var/opt/nbt-manager",
        ] {
            let crafted = Item {
                id: "plugin:ro:Foo".into(),
                kind: Kind::Plugin,
                name: "Foo".into(),
                location: Location::Ro,
                paths: vec![bad_path.into()],
                connector_ids: vec![],
                focus_ids: vec![],
                id_conflict: false,
                runtime_conflict: false,
                removable: true,
                needs_restart: true,
                needs_remount: true,
                stop_agent: false,
            };
            assert!(remove_command(&crafted).is_none(), "{bad_path}");
        }
    }

    #[test]
    fn truncated_inspect_output_is_rejected() {
        assert!(parse(b"===PLUGIN ro NbtAad\n").is_none());
        assert_eq!(parse(b"===END\n"), Some(Status { known: true, items: vec![] }));
    }

    #[test]
    fn cleanup_candidates_and_clean_command_cover_nbtapps_and_conflicts() {
        // Proposes removing every removable non-stock plugin/companion (including non-conflicting
        // leftovers) so the head unit returns to a known clean stock state before installing.
        let no_nbtapps = parse(
            b"\
===PLUGIN ro NbtAad\n\
===MANIFEST\n<plugin><pluginAppConnector><id>210</id></pluginAppConnector></plugin>\n\
===PLUGIN var Unrelated\n\
===MANIFEST\n<plugin><pluginAppConnector><id>299</id></pluginAppConnector></plugin>\n\
===PLUGIN var Conflicting\n\
===MANIFEST\n<plugin><pluginAppConnector><id>220</id></pluginAppConnector></plugin>\n\
===PLUGIN ro Bad Name\n\
===SYMLINK\n\
===COMPANION opt_aa\n\
===END\n",
        )
        .unwrap();
        let ids: Vec<&str> = cleanup_candidates(&no_nbtapps)
            .into_iter()
            .map(|i| i.id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec!["plugin:ro:NbtAad", "plugin:var:Unrelated", "plugin:var:Conflicting"]
        );

        // With NBTApps: every removable plugin and companion is selected because NBTApps
        // packages can install arbitrary plugin names; unremovable entries are excluded.
        let with_nbtapps = parse(
            b"\
===PLUGIN ro MenuTweaks\n\
===MANIFEST\n<plugin><pluginAppConnector><id>299</id></pluginAppConnector></plugin>\n\
===PLUGIN var NbtLauncher\n\
===PLUGIN ro Bad Name\n\
===COMPANION var_nbtapp\n\
===END\n",
        )
        .unwrap();
        let candidates = cleanup_candidates(&with_nbtapps);
        let ids: Vec<&str> = candidates.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["plugin:ro:MenuTweaks", "plugin:var:NbtLauncher", "companion:nbtapp"]
        );

        let cmd = clean_command(&candidates).unwrap();
        assert_eq!(
            cmd,
            "(slay nbtagent) >/dev/null 2>&1; rm -rf /var/opt/nbtapp/agent; (slay nbtagent) >/dev/null 2>&1; \
rm -rf /opt/hmi/ID5/data/ro/Plugins/MenuTweaks /var/opt/hmi/data/ID5/Plugins/NbtLauncher /var/opt/nbtapp; \
test ! -e /opt/hmi/ID5/data/ro/Plugins/MenuTweaks && test ! -L /opt/hmi/ID5/data/ro/Plugins/MenuTweaks && \
test ! -e /var/opt/hmi/data/ID5/Plugins/NbtLauncher && test ! -L /var/opt/hmi/data/ID5/Plugins/NbtLauncher && \
test ! -e /var/opt/nbtapp && test ! -L /var/opt/nbtapp && echo REMOVED"
        );
        assert!(!cmd.contains("nbt-aad"));

        // Stop-agent plugin without /var/opt/nbtapp present omits rm -rf /var/opt/nbtapp/agent.
        let plugin_only = parse(
            b"\
===PLUGIN var NbtApp\n\
===MANIFEST\n<plugin><pluginAppConnector><id>211</id></pluginAppConnector></plugin>\n\
===END\n",
        )
        .unwrap();
        let only_candidates = cleanup_candidates(&plugin_only);
        assert_eq!(
            clean_command(&only_candidates).unwrap(),
            "(slay nbtagent) >/dev/null 2>&1; rm -rf /var/opt/hmi/data/ID5/Plugins/NbtApp; \
test ! -e /var/opt/hmi/data/ID5/Plugins/NbtApp && test ! -L /var/opt/hmi/data/ID5/Plugins/NbtApp && echo REMOVED"
        );

        // Deduplicates repeated paths across items and rejects unremovable or unknown status.
        assert!(cleanup_candidates(&Status::default()).is_empty());
        assert!(clean_command(&[]).is_none());
        let dup_cmd = clean_command(&[candidates[0], candidates[0]]).unwrap();
        assert_eq!(
            dup_cmd.matches("/opt/hmi/ID5/data/ro/Plugins/MenuTweaks").count(),
            3
        );
        let unremovable = with_nbtapps
            .items
            .iter()
            .find(|i| !i.removable)
            .unwrap();
        assert!(clean_command(&[candidates[0], unremovable]).is_none());
    }

    #[test]
    fn skips_and_rejects_signed_or_stock_bmw_plugins() {
        for stock in ["ActiveSeating", "SecurityMenu"] {
            assert!(!valid_plugin_name(stock), "{stock}");
            assert!(!valid_item_id(&format!("plugin:ro:{stock}")), "{stock}");
            let crafted = Item {
                id: format!("plugin:ro:{stock}"),
                kind: Kind::Plugin,
                name: stock.into(),
                location: Location::Ro,
                paths: vec![format!("{RO_PLUGINS}/{stock}")],
                connector_ids: vec![],
                focus_ids: vec![],
                id_conflict: false,
                runtime_conflict: false,
                removable: true,
                needs_restart: true,
                needs_remount: true,
                stop_agent: false,
            };
            assert!(remove_command(&crafted).is_none(), "{stock}");
        }

        let parsed = parse(
            b"\
===PLUGIN ro ActiveSeating\n\
===MANIFEST\n<plugin><pluginAppConnector><id>1</id></pluginAppConnector></plugin>\n\
===PLUGIN ro SignedStock\n\
===MANIFEST\n<plugin><pluginAppConnector><id>2</id></pluginAppConnector></plugin>\n\
===SIGNED\n\
===PLUGIN var ThirdParty\n\
===END\n",
        )
        .unwrap();
        let ids: Vec<&str> = parsed.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["plugin:var:ThirdParty"]);
    }
}
