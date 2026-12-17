//! Parameterized Snippet Engine for Mneme Inline Editor and Metis History.
//! Supports interactive tab-stop placeholders (`${1:namespace}`, `${2:pod_name}`),
//! scope filtering (`Local`, `SshRemote`, `Global`), and atomic TOML persistence.

use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SnippetScope {
    Local,
    SshRemote,
    #[default]
    Global,
}

impl SnippetScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::SshRemote => "SSH Remote",
            Self::Global => "Global",
        }
    }

    pub fn matches_context(self, is_ssh: bool) -> bool {
        match self {
            Self::Global => true,
            Self::Local => !is_ssh,
            Self::SshRemote => is_ssh,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WellSnippet {
    pub trigger: String,
    pub label: String,
    pub template: String,
    #[serde(default)]
    pub scope: SnippetScope,
}

/// A parsed placeholder stop after expanding a template into plain text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpandedTabStop {
    pub index: u32,
    pub default_value: String,
    /// Character range (`start_char..end_char`) inside the expanded text.
    pub char_range: Range<usize>,
}

/// Result of expanding a `WellSnippet::template` into concrete editor text and tab-stop ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpandedSnippet {
    pub text: String,
    /// Sorted by `index` ascending (`1`, `2`, `3`, ...).
    pub tab_stops: Vec<ExpandedTabStop>,
}

impl WellSnippet {
    /// Default built-in catalog of operator snippets across Local, SshRemote, and Global scopes.
    pub fn builtin_catalog() -> Vec<Self> {
        vec![
            Self {
                trigger: ":klogs".into(),
                label: "Tail Kubernetes Pod Logs".into(),
                template: "kubectl logs -f -n ${1:default} ${2:pod-name}".into(),
                scope: SnippetScope::Global,
            },
            Self {
                trigger: ":kexec".into(),
                label: "Exec Interactive Shell in Pod".into(),
                template: "kubectl exec -it -n ${1:default} ${2:pod-name} -- ${3:/bin/sh}".into(),
                scope: SnippetScope::Global,
            },
            Self {
                trigger: ":tfplan".into(),
                label: "Terraform Plan with Var File".into(),
                template: "terraform plan -var-file=${1:vars/env.tfvars} -out=${2:tfplan}".into(),
                scope: SnippetScope::Local,
            },
            Self {
                trigger: ":killport".into(),
                label: "Kill Process Listening on TCP Port".into(),
                template: "lsof -ti :${1:8080} | xargs kill -9".into(),
                scope: SnippetScope::Local,
            },
            Self {
                trigger: ":jctl".into(),
                label: "Follow Remote Systemd Unit Journal".into(),
                template: "sudo journalctl -u ${1:nginx.service} -f -n ${2:100}".into(),
                scope: SnippetScope::SshRemote,
            },
            Self {
                trigger: ":dockersh".into(),
                label: "Attach to Running Remote Container".into(),
                template: "docker exec -it ${1:container_name} ${2:/bin/bash}".into(),
                scope: SnippetScope::SshRemote,
            },
            Self {
                trigger: ":gwork".into(),
                label: "Create Git Worktree Branch".into(),
                template: "git worktree add ../${1:worktree-dir} -b ${2:feat/branch-name}".into(),
                scope: SnippetScope::Local,
            },
        ]
    }

    /// Expand `${N:default}` or `${N}` placeholders into plain text and character offset ranges.
    pub fn expand(&self) -> ExpandedSnippet {
        expand_snippet_template(&self.template)
    }
}

/// Parse a template string containing `${1:default}` or `${1}` markers and return
/// the rendered plain text along with sorted `ExpandedTabStop` character ranges.
pub fn expand_snippet_template(template: &str) -> ExpandedSnippet {
    let mut output = String::with_capacity(template.len());
    let mut stops = Vec::new();
    let mut current_char_len = 0usize;

    let bytes = template.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            // Find closing '}'
            if let Some(rel_close) = template[i + 2..].find('}') {
                let inner = &template[i + 2..i + 2 + rel_close];
                let (idx_str, default_val) = match inner.split_once(':') {
                    Some((num, def)) => (num.trim(), def),
                    None => (inner.trim(), ""),
                };
                if let Ok(index) = idx_str.parse::<u32>() {
                    let val_chars = default_val.chars().count();
                    let start_char = current_char_len;
                    let end_char = start_char + val_chars;
                    output.push_str(default_val);
                    current_char_len = end_char;
                    stops.push(ExpandedTabStop {
                        index,
                        default_value: default_val.to_string(),
                        char_range: start_char..end_char,
                    });
                    i = i + 2 + rel_close + 1;
                    continue;
                }
            }
        }
        // Normal UTF-8 char
        if let Some(ch) = template[i..].chars().next() {
            output.push(ch);
            current_char_len += 1;
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    stops.sort_by_key(|s| s.index);
    ExpandedSnippet {
        text: output,
        tab_stops: stops,
    }
}

/// Default on-disk location for user-defined snippets: `~/.well/snippets.toml`.
pub fn default_snippet_path() -> Result<PathBuf, String> {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let dir = Path::new(&home).join(".well");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Unable to create snippets directory {}: {e}", dir.display()))?;
    Ok(dir.join("snippets.toml"))
}

/// Save a snippet catalog to disk as TOML, using an atomic temp-file + rename.
pub fn save_catalog(catalog: &[WellSnippet], path: &Path) -> Result<(), String> {
    #[derive(serde::Serialize)]
    struct CatalogWrapper {
        snippets: Vec<WellSnippet>,
    }
    let wrapper = CatalogWrapper {
        snippets: catalog.to_vec(),
    };
    let toml_str = toml::to_string(&wrapper).map_err(|e| e.to_string())?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Invalid snippet path {}", path.display()))?;
    let temporary = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));

    std::fs::write(&temporary, &toml_str).map_err(|e| {
        format!(
            "Unable to write temporary snippet catalog {}: {e}",
            temporary.display()
        )
    })?;
    std::fs::rename(&temporary, path)
        .map_err(|e| format!("Unable to finalize snippet catalog {}: {e}", path.display()))
}

/// Load a snippet catalog from disk. Returns an empty catalog if the file does
/// not exist; any other read/parse error is propagated.
pub fn load_catalog(path: &Path) -> Result<Vec<WellSnippet>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let data = std::fs::read_to_string(path)
        .map_err(|e| format!("Unable to read snippet catalog {}: {e}", path.display()))?;
    #[derive(serde::Deserialize)]
    struct CatalogWrapper {
        snippets: Vec<WellSnippet>,
    }
    let wrapper: CatalogWrapper = toml::from_str(&data)
        .map_err(|e| format!("Unable to parse snippet catalog {}: {e}", path.display()))?;
    Ok(wrapper.snippets)
}

/// Merge a user catalog over the built-in catalog. User entries with the same
/// trigger as a built-in entry replace it; otherwise both are included.
pub fn merge_catalogs(builtin: &[WellSnippet], user: &[WellSnippet]) -> Vec<WellSnippet> {
    let mut merged: Vec<WellSnippet> = builtin.to_vec();
    for user_snippet in user {
        if let Some(pos) = merged
            .iter()
            .position(|s| s.trigger == user_snippet.trigger)
        {
            merged[pos] = user_snippet.clone();
        } else {
            merged.push(user_snippet.clone());
        }
    }
    merged
}

/// Add a snippet to a catalog in-place, replacing any existing snippet with the
/// same trigger.
pub fn add_snippet(catalog: &mut Vec<WellSnippet>, snippet: WellSnippet) {
    if let Some(pos) = catalog.iter().position(|s| s.trigger == snippet.trigger) {
        catalog[pos] = snippet;
    } else {
        catalog.push(snippet);
    }
}

/// Remove a snippet by trigger from a catalog in-place. Returns true if removed.
pub fn remove_snippet(catalog: &mut Vec<WellSnippet>, trigger: &str) -> bool {
    if let Some(pos) = catalog.iter().position(|s| s.trigger == trigger) {
        catalog.remove(pos);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_expand_snippet_template_with_multiple_stops() {
        let snippet = WellSnippet {
            trigger: ":klogs".into(),
            label: "Tail Kubernetes Pod Logs".into(),
            template: "kubectl logs -f -n ${1:default} ${2:pod-name}".into(),
            scope: SnippetScope::Global,
        };
        let expanded = snippet.expand();
        assert_eq!(expanded.text, "kubectl logs -f -n default pod-name");
        assert_eq!(expanded.tab_stops.len(), 2);

        let first = &expanded.tab_stops[0];
        assert_eq!(first.index, 1);
        assert_eq!(first.default_value, "default");
        assert_eq!(&expanded.text[first.char_range.clone()], "default");

        let second = &expanded.tab_stops[1];
        assert_eq!(second.index, 2);
        assert_eq!(second.default_value, "pod-name");
        assert_eq!(&expanded.text[second.char_range.clone()], "pod-name");
    }

    #[test]
    fn test_scope_matching() {
        assert!(SnippetScope::Global.matches_context(false));
        assert!(SnippetScope::Global.matches_context(true));
        assert!(SnippetScope::Local.matches_context(false));
        assert!(!SnippetScope::Local.matches_context(true));
        assert!(!SnippetScope::SshRemote.matches_context(false));
        assert!(SnippetScope::SshRemote.matches_context(true));
    }

    #[test]
    fn test_save_and_load_catalog_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snippets.toml");

        let catalog = vec![WellSnippet {
            trigger: ":mycmd".into(),
            label: "My Command".into(),
            template: "echo ${1:hello}".into(),
            scope: SnippetScope::Local,
        }];

        match save_catalog(&catalog, &path) {
            Ok(()) => {}
            Err(e) => panic!("save_catalog failed: {e}"),
        }

        let loaded = load_catalog(&path).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].trigger, ":mycmd");
        assert_eq!(loaded[0].template, "echo ${1:hello}");
        assert_eq!(loaded[0].scope, SnippetScope::Local);
    }

    #[test]
    fn test_load_catalog_missing_file_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nonexistent.toml");
        let loaded = load_catalog(&path).unwrap();
        assert!(loaded.is_empty());
    }

    #[test]
    fn test_merge_catalogs_user_overrides_builtin() {
        let builtin = vec![WellSnippet {
            trigger: ":klogs".into(),
            label: "Built-in".into(),
            template: "kubectl logs".into(),
            scope: SnippetScope::Global,
        }];
        let user = vec![WellSnippet {
            trigger: ":klogs".into(),
            label: "User override".into(),
            template: "kubectl logs -f".into(),
            scope: SnippetScope::Local,
        }];

        let merged = merge_catalogs(&builtin, &user);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].label, "User override");
        assert_eq!(merged[0].scope, SnippetScope::Local);
    }

    #[test]
    fn test_merge_catalogs_user_adds_new() {
        let builtin = vec![WellSnippet {
            trigger: ":klogs".into(),
            label: "Built-in".into(),
            template: "kubectl logs".into(),
            scope: SnippetScope::Global,
        }];
        let user = vec![WellSnippet {
            trigger: ":mycmd".into(),
            label: "User".into(),
            template: "echo hi".into(),
            scope: SnippetScope::Local,
        }];

        let merged = merge_catalogs(&builtin, &user);
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn test_add_and_remove_snippet() {
        let mut catalog = vec![WellSnippet {
            trigger: ":existing".into(),
            label: "Existing".into(),
            template: "echo x".into(),
            scope: SnippetScope::Global,
        }];

        add_snippet(
            &mut catalog,
            WellSnippet {
                trigger: ":new".into(),
                label: "New".into(),
                template: "echo n".into(),
                scope: SnippetScope::Local,
            },
        );
        assert_eq!(catalog.len(), 2);

        // Replace existing
        add_snippet(
            &mut catalog,
            WellSnippet {
                trigger: ":existing".into(),
                label: "Replaced".into(),
                template: "echo r".into(),
                scope: SnippetScope::Global,
            },
        );
        assert_eq!(catalog.len(), 2);
        assert_eq!(
            catalog
                .iter()
                .find(|s| s.trigger == ":existing")
                .unwrap()
                .label,
            "Replaced"
        );

        assert!(remove_snippet(&mut catalog, ":new"));
        assert_eq!(catalog.len(), 1);
        assert!(!remove_snippet(&mut catalog, ":nonexistent"));
    }
}
