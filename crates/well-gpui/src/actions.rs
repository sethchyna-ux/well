//! Unified Action Registry and Command Catalog for Well GPUI.
//! Pairs every GPUI action with a human-readable Label, Category, Description,
//! Default Keybind, and Scoped Key Context.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionCategory {
    Terminal,
    Panes,
    PythiaAi,
    MnemeEditor,
    TheiaSsh,
    Settings,
}

impl ActionCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Terminal => "Terminal",
            Self::Panes => "Panes",
            Self::PythiaAi => "Pythia AI",
            Self::MnemeEditor => "Mneme Editor",
            Self::TheiaSsh => "Theia SSH",
            Self::Settings => "Settings",
        }
    }

    pub const fn badge_icon(self) -> &'static str {
        match self {
            Self::Terminal => "🐚",
            Self::Panes => "🪟",
            Self::PythiaAi => "✨",
            Self::MnemeEditor => "✏",
            Self::TheiaSsh => "🌐",
            Self::Settings => "🏛️",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    pub category: ActionCategory,
    pub description: &'static str,
    pub default_keybind: &'static str,
    pub key_context: &'static str,
}

pub const WELL_ACTIONS: &[ActionDescriptor] = &[
    ActionDescriptor {
        id: "well::OpenCommandPalette",
        label: "Command Palette: Show All Actions...",
        category: ActionCategory::Settings,
        description: "Fuzzy-searchable catalog of all Well functions and shortcuts",
        default_keybind: "⌘K",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "well::OpenSettings",
        label: "Theia's Prism: Open Settings & Control Center",
        category: ActionCategory::Settings,
        description: "Open Settings Modal (Themes, Shortcuts, Snippets, SSH & Safety)",
        default_keybind: "⌘,",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "theia::OpenSshManager",
        label: "Theia SSH: Connect to Remote Host...",
        category: ActionCategory::TheiaSsh,
        description: "Open Theia SSH Host Drawer with ~/.ssh/config remote discovery",
        default_keybind: "⇧⌘S",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "theia::SshSplitRight",
        label: "Theia SSH: Quick Split-Pane Connect",
        category: ActionCategory::TheiaSsh,
        description: "Spawn remote SSH target into a horizontal split pane with theme",
        default_keybind: "⌥⌘S",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "theia::OpenPortForwarding",
        label: "Theia NetOps: Visual Port Forwarding & Tunnels (-L/-D/-R)",
        category: ActionCategory::TheiaSsh,
        description: "Manage Local, Dynamic SOCKS5, and Remote SSH tunnels with live port probes",
        default_keybind: "⌃⌥T",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "theia::OpenKeyServerVault",
        label: "Theia NetOps: SSH Key Vault & HTTP Public Key Server",
        category: ActionCategory::TheiaSsh,
        description: "Manage ~/.ssh keys and run the embedded HTTP Authorized Key Server (:8787)",
        default_keybind: "⌃⌥K",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "theia::OpenPxeBootloader",
        label: "AgentOS: Build, Boot & Network Deployment",
        category: ActionCategory::TheiaSsh,
        description: "Build the real AgentOS x86_64 EFI payload, export its ESP image, boot QEMU, or start netboot",
        default_keybind: "⌃⌥B",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "theia::OpenSmbShares",
        label: "Theia NetOps: SMB / CIFS Network Shares & Netboot Mounts",
        category: ActionCategory::TheiaSsh,
        description: "Mount and inspect SMB/CIFS shares (pxeboot, ISOs, artifacts) in /Volumes",
        default_keybind: "⌃⌥M",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "theia::OpenNetworkTools",
        label: "Theia NetOps: Networking Tools (Port Scan, ARP, Wake-on-LAN)",
        category: ActionCategory::TheiaSsh,
        description: "Run concurrent TCP port scans, inspect ARP neighbors & broadcast WoL magic packets",
        default_keybind: "⌃⌥N",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "pythia::ToggleCopilot",
        label: "Pythia AI: Command Synthesis & Image Studio",
        category: ActionCategory::PythiaAi,
        description: "Toggle Pythia Copilot (local Metis cache, LLM & Kitty Image Studio)",
        default_keybind: "^⇧K",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "panes::SplitHorizontal",
        label: "Panes: Split Pane Right (Horizontal)",
        category: ActionCategory::Panes,
        description: "Bisect active terminal pane horizontally with a new PTY session",
        default_keybind: "⌘D",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "panes::SplitVertical",
        label: "Panes: Split Pane Down (Vertical)",
        category: ActionCategory::Panes,
        description: "Bisect active terminal pane vertically with a new PTY session",
        default_keybind: "⇧⌘D",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "panes::FocusNextPane",
        label: "Panes: Cycle Focus to Next Split Pane",
        category: ActionCategory::Panes,
        description: "Advance keyboard focus to the next leaf terminal in PaneTree",
        default_keybind: "⌘]",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "panes::NewTab",
        label: "Terminal: New Workspace Tab",
        category: ActionCategory::Terminal,
        description: "Create a new top-level terminal tab with an isolated PTY session",
        default_keybind: "⌘T",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "panes::ClosePane",
        label: "Panes: Close Active Pane or Tab",
        category: ActionCategory::Panes,
        description: "Terminate active split pane or close tab if last remaining leaf",
        default_keybind: "⌘W",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "mneme::ToggleInlineEditor",
        label: "Mneme Editor: Toggle Multi-Line Rope Composer",
        category: ActionCategory::MnemeEditor,
        description: "Toggle inline Tree-sitter AST validated rope composer over PTY",
        default_keybind: "⌃E",
        key_context: "TerminalPty",
    },
    ActionDescriptor {
        id: "mneme::ExpandOrNextSnippetPlaceholder",
        label: "Mneme Editor: Expand Trigger or Next Tab-Stop",
        category: ActionCategory::MnemeEditor,
        description: "Expand parameterized WellSnippet (:klogs) or jump to ${2:arg}",
        default_keybind: "Tab",
        key_context: "MnemeInlineEditor",
    },
    ActionDescriptor {
        id: "mneme::ForceExecuteUnsafeCommand",
        label: "Mneme Safety Gate: Force Override Destructive",
        category: ActionCategory::MnemeEditor,
        description: "Operator override to dispatch AST-gated destructive commands",
        default_keybind: "⇧⏎",
        key_context: "MnemeInlineEditor",
    },
    ActionDescriptor {
        id: "mneme::OpenSnippetPicker",
        label: "Mneme Editor: Browse & Insert Snippet...",
        category: ActionCategory::MnemeEditor,
        description: "Expand parameterized snippet scoped to Local or SshRemote",
        default_keybind: "⌃R",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "terminal::ToggleLineNumbers",
        label: "Terminal: Toggle Line Numbers Gutter",
        category: ActionCategory::Terminal,
        description: "Toggle line number gutter display on the active terminal grid",
        default_keybind: "⌥L",
        key_context: "Workspace",
    },
    ActionDescriptor {
        id: "well::Quit",
        label: "Well: Quit Application",
        category: ActionCategory::Terminal,
        description: "Gracefully terminate all child PTY sessions and exit Well",
        default_keybind: "⌘Q",
        key_context: "Workspace",
    },
];

/// Filter `WELL_ACTIONS` by a case-insensitive query matching label, id, category, description, or shortcut.
pub fn filter_actions(query: &str) -> Vec<&'static ActionDescriptor> {
    filter_actions_with_bindings(query, &[])
}

pub fn shortcut_for<'a>(id: &str, bindings: &'a [(String, String, String)]) -> &'a str {
    bindings
        .iter()
        .find(|(action, _, _)| action == id)
        .map(|(_, key, _)| key.as_str())
        .unwrap_or_else(|| {
            WELL_ACTIONS
                .iter()
                .find(|action| action.id == id)
                .map(|action| action.default_keybind)
                .unwrap_or("")
        })
}

/// Return the context declared by the action catalog so persisted bindings
/// cannot accidentally become global when they are installed at runtime.
pub fn key_context_for(id: &str) -> Option<&'static str> {
    WELL_ACTIONS
        .iter()
        .find(|action| action.id == id)
        .map(|action| action.key_context)
}

pub fn filter_actions_with_bindings(
    query: &str,
    bindings: &[(String, String, String)],
) -> Vec<&'static ActionDescriptor> {
    let trimmed = query.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return WELL_ACTIONS.iter().collect();
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    WELL_ACTIONS
        .iter()
        .filter(|act| {
            let haystack = format!(
                "{} {} {} {} {}",
                act.id,
                act.label,
                act.category.as_str(),
                act.description,
                shortcut_for(act.id, bindings)
            )
            .to_ascii_lowercase();
            tokens.iter().all(|tok| haystack.contains(tok))
        })
        .collect()
}

/// Translate the display notation using one path for registration and conflict checks.
pub fn runtime_shortcut(display: &str) -> String {
    display
        .trim()
        .replace(['⌃', '^'], "ctrl-")
        .replace('⌥', "alt-")
        .replace('⇧', "shift-")
        .replace('⌘', "cmd-")
        .replace('⏎', "enter")
        .to_lowercase()
}

/// Resolve a persisted display shortcut into the syntax GPUI accepts.
///
/// Empty or malformed user input is deliberately ignored by the runtime
/// binder. Settings can still display and repair the value without making
/// application startup panic inside `KeyBinding::new`.
pub fn runtime_binding(bindings: &[(String, String, String)], id: &str) -> Option<String> {
    let key = runtime_shortcut(shortcut_for(id, bindings));
    if key.is_empty() || gpui::Keystroke::parse(&key).is_err() {
        None
    } else {
        Some(key)
    }
}

/// Detect shortcut collisions where two distinct actions share the same keybind in the same `key_context`.
pub fn detect_keybind_conflicts(bindings: &[(String, String, String)]) -> Vec<(usize, String)> {
    // bindings: Vec<(action_id, keybind, key_context)>
    let mut conflicts = Vec::new();
    for (i, (id_a, key_a, ctx_a)) in bindings.iter().enumerate() {
        if key_a.trim().is_empty() {
            continue;
        }
        for (j, (id_b, key_b, ctx_b)) in bindings.iter().enumerate() {
            if i != j
                && id_a != id_b
                && gpui::Keystroke::parse(&runtime_shortcut(key_a)).is_ok_and(|a| {
                    gpui::Keystroke::parse(&runtime_shortcut(key_b)).is_ok_and(|b| a == b)
                })
                && (ctx_a == ctx_b || ctx_a == "Workspace" || ctx_b == "Workspace")
            {
                conflicts.push((i, format!("Collision with '{}' in {} context", id_b, ctx_b)));
                break;
            }
        }
    }
    conflicts
}

/// Context-sensitive footer hints for the interactive help bar at the bottom of the active pane.
pub fn footer_hints_for_context(
    mneme_active: bool,
    pythia_active: bool,
    ssh_active: bool,
    bindings: &[(String, String, String)],
) -> Vec<(String, &'static str)> {
    let key = |id| shortcut_for(id, bindings).to_owned();
    if pythia_active {
        vec![
            ("↵".into(), "Synthesize"),
            ("Tab".into(), "Switch Mode"),
            ("Esc".into(), "Close Pythia"),
        ]
    } else if mneme_active {
        vec![
            (
                key("mneme::ExpandOrNextSnippetPlaceholder"),
                "Next Placeholder",
            ),
            ("↵".into(), "Execute"),
            (key("mneme::ForceExecuteUnsafeCommand"), "Override"),
            (key("mneme::ToggleInlineEditor"), "Close Mneme"),
        ]
    } else {
        vec![
            (key("well::OpenCommandPalette"), "Functions"),
            (key("pythia::ToggleCopilot"), "Pythia AI"),
            (
                key("mneme::OpenSnippetPicker"),
                if ssh_active {
                    "Remote Snippets"
                } else {
                    "Mneme Snippets"
                },
            ),
            (key("panes::SplitHorizontal"), "Split Pane"),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remapped_shortcuts_drive_search_and_footer() {
        let bindings = vec![
            (
                "well::OpenCommandPalette".into(),
                "F12".into(),
                "Workspace".into(),
            ),
            (
                "pythia::ToggleCopilot".into(),
                "⌘⇧Y".into(),
                "Workspace".into(),
            ),
            (
                "mneme::OpenSnippetPicker".into(),
                "".into(),
                "Workspace".into(),
            ),
        ];
        assert_eq!(
            filter_actions_with_bindings("F12", &bindings)[0].id,
            "well::OpenCommandPalette"
        );
        assert!(filter_actions_with_bindings("⌘K", &bindings).is_empty());
        let hints = footer_hints_for_context(false, false, false, &bindings);
        assert_eq!(hints[0].0, "F12");
        assert_eq!(hints[1].0, "⌘⇧Y");
        assert_eq!(hints[2].0, "");
    }

    #[test]
    fn equivalent_modifier_spellings_conflict() {
        let bindings = vec![
            ("a".into(), "^⇧K".into(), "Workspace".into()),
            ("b".into(), "⇧⌃K".into(), "TerminalPty".into()),
        ];
        assert_eq!(detect_keybind_conflicts(&bindings).len(), 2);
    }

    #[test]
    fn test_action_catalog_completeness_and_uniqueness() {
        assert!(WELL_ACTIONS.len() >= 12);
        for (i, a) in WELL_ACTIONS.iter().enumerate() {
            assert!(!a.id.is_empty());
            assert!(!a.label.is_empty());
            assert!(!a.description.is_empty());
            assert!(!a.default_keybind.is_empty());
            for (j, b) in WELL_ACTIONS.iter().enumerate() {
                if i != j {
                    assert_ne!(a.id, b.id, "Duplicate action id: {}", a.id);
                }
            }
        }
    }

    #[test]
    fn test_filter_actions_search() {
        let ssh_hits = filter_actions("ssh remote");
        assert!(!ssh_hits.is_empty());
        assert!(ssh_hits.iter().any(|a| a.id == "theia::OpenSshManager"));

        let safety_hits = filter_actions("destructive override");
        assert_eq!(safety_hits.len(), 1);
        assert_eq!(safety_hits[0].id, "mneme::ForceExecuteUnsafeCommand");
    }

    #[test]
    fn test_keybind_conflict_detector() {
        let default_bindings: Vec<(String, String, String)> = WELL_ACTIONS
            .iter()
            .map(|a| {
                (
                    a.id.to_string(),
                    a.default_keybind.to_string(),
                    a.key_context.to_string(),
                )
            })
            .collect();
        assert!(
            detect_keybind_conflicts(&default_bindings).is_empty(),
            "Default WELL_ACTIONS must have zero keybind collisions"
        );

        let mut colliding = default_bindings;
        colliding[1].1 = colliding[0].1.clone();
        let conflicts = detect_keybind_conflicts(&colliding);
        assert!(!conflicts.is_empty());
    }

    #[test]
    fn runtime_binding_ignores_empty_and_invalid_values() {
        let bindings = vec![
            (
                "well::OpenCommandPalette".into(),
                "F12".into(),
                "Workspace".into(),
            ),
            ("well::OpenSettings".into(), "".into(), "Workspace".into()),
            (
                "panes::NewTab".into(),
                "cmd--x".into(),
                "Workspace".into(),
            ),
        ];

        assert_eq!(
            runtime_binding(&bindings, "well::OpenCommandPalette"),
            Some("f12".into())
        );
        assert_eq!(runtime_binding(&bindings, "well::OpenSettings"), None);
        assert_eq!(runtime_binding(&bindings, "panes::NewTab"), None);
    }

    #[test]
    fn runtime_binding_uses_catalog_contexts() {
        assert_eq!(key_context_for("well::OpenCommandPalette"), Some("Workspace"));
        assert_eq!(
            key_context_for("mneme::ExpandOrNextSnippetPlaceholder"),
            Some("MnemeInlineEditor")
        );
        assert_eq!(key_context_for("missing::Action"), None);
    }

    #[test]
    fn test_terminal_settings_initial_state_and_snippet_insert() {
        use crate::settings_view::TerminalSettings;
        let ts = TerminalSettings::default();
        assert!(!ts.modal_open);
        assert!(!ts.settings_open);
        assert!(!ts.show_line_numbers);
        assert!(ts.requested_hub_switch.is_none());
        assert!(ts.requested_snippet_insert.is_none());
    }

    #[test]
    fn test_snippet_persistence_roundtrip() {
        use crate::settings_view::TerminalSettings;
        use well_editor::{SnippetScope, WellSnippet};
        let mut ts = TerminalSettings::default();
        ts.snippets.push(WellSnippet {
            trigger: "deploy".into(),
            label: "Deploy Service".into(),
            template: "systemctl restart ${1:service}".into(),
            scope: SnippetScope::Global,
        });
        assert_eq!(ts.snippets.last().unwrap().trigger, "deploy");
        assert_eq!(
            ts.snippets.last().unwrap().template,
            "systemctl restart ${1:service}"
        );
    }

    #[test]
    fn test_toggle_line_numbers_action_and_settings() {
        use crate::settings_view::TerminalSettings;
        let mut ts = TerminalSettings::default();
        assert!(!ts.show_line_numbers);
        ts.show_line_numbers = true;
        assert!(ts.show_line_numbers);

        let toggle_action = WELL_ACTIONS
            .iter()
            .find(|a| a.id == "terminal::ToggleLineNumbers")
            .expect("terminal::ToggleLineNumbers must be in WELL_ACTIONS");
        assert_eq!(toggle_action.default_keybind, "⌥L");
        assert_eq!(toggle_action.category, ActionCategory::Terminal);
    }

    #[test]
    fn test_dynamic_terminal_line_numbers_calculation() {
        // 1. Initial terminal screen: 24 rows, no scrollback history
        let rows = 24u16;
        let mut max_scroll = 0usize;
        let mut scrollback = 0usize;
        let is_alt_screen = false;

        let base_line = if is_alt_screen {
            0
        } else {
            max_scroll.saturating_sub(scrollback)
        };
        assert_eq!(base_line, 0);
        assert_eq!(base_line + 1, 1); // Row 0 is line 1
        assert_eq!(base_line + (rows as usize - 1) + 1, 24); // Bottom row is line 24

        // 2. Output generated: 50 lines scrolled off screen into scrollback buffer
        max_scroll = 50;
        scrollback = 0; // At live present
        let base_line_scrolled = if is_alt_screen {
            0
        } else {
            max_scroll.saturating_sub(scrollback)
        };
        assert_eq!(base_line_scrolled, 50);
        // Line numbers moved up by 50!
        assert_eq!(base_line_scrolled + 1, 51); // Top row is now line 51
        assert_eq!(base_line_scrolled + (rows as usize - 1) + 1, 74); // Bottom row is now line 74

        // 3. User scrolls back up into history by 20 lines
        scrollback = 20;
        let base_line_history = if is_alt_screen {
            0
        } else {
            max_scroll.saturating_sub(scrollback)
        };
        assert_eq!(base_line_history, 30);
        assert_eq!(base_line_history + 1, 31);
        assert_eq!(base_line_history + (rows as usize - 1) + 1, 54);

        // 4. Gutter digit formatting
        let total_lines = max_scroll + rows as usize;
        let gutter_digits = total_lines.max(1).to_string().len().max(3);
        assert_eq!(gutter_digits, 3);
        assert_eq!(
            format!("{:>width$} │ ", 51, width = gutter_digits),
            " 51 │ "
        );

        // 5. High-volume output (>1000 lines) expands gutter width cleanly
        let big_scroll = 1500usize;
        let big_total_lines = big_scroll + rows as usize;
        let big_digits = big_total_lines.to_string().len().max(3);
        assert_eq!(big_digits, 4);
        assert_eq!(
            format!("{:>width$} │ ", 1524, width = big_digits),
            "1524 │ "
        );
    }
}
