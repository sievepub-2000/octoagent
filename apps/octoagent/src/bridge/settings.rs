//! Settings page bridge (ADR-0002 §3): `oa_core::settings::Settings` ⇄ `SettingGroup` view models.
//!
//! Every configurable key of §6.11 / §12.10 is listed once in [`SPECS`] with its group, English
//! label (the translation msgid) and widget kind. Values are read and written generically through
//! the settings' JSON form (`/group/field` pointers), so adding a key means adding one table row.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use oa_core::settings::Settings;
use oa_ui::i18n::Translator;
use oa_ui::{SettingGroup, SettingItem};
use serde_json::Value;
use slint::{ModelRc, SharedString, VecModel};

/// Widget kind of one settings row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Toggle,
    Slider {
        min: f32,
        max: f32,
        step: f32,
        unit: &'static str,
    },
    Number {
        min: f32,
        max: f32,
        unit: &'static str,
    },
    /// Fixed choices: (serialized value, English label).
    Choice(&'static [(&'static str, &'static str)]),
    /// Choices supplied at runtime through [`Extras::choices`] (e.g. model profiles).
    DynamicChoice,
    Text,
    /// `Option<String>`: empty text = `None`.
    OptText,
    /// `Option<u32>` with a "forever" / "none" meaning for `None` (shown as a number, 0 = None).
    OptNumber {
        min: f32,
        max: f32,
        unit: &'static str,
    },
    /// Action button; the label is the button caption.
    Button(&'static str),
    /// List value edited in a dialog; the row shows a summary.
    List,
    Shortcut,
    /// Read-only text supplied through [`Extras::info`].
    Info,
}

/// One settings row.
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub key: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub desc: &'static str,
    pub kind: Kind,
}

/// One settings group (card on the page).
#[derive(Clone, Copy, Debug)]
pub struct GroupSpec {
    pub id: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
}

pub const GROUPS: &[GroupSpec] = &[
    GroupSpec {
        id: "general",
        title: "General",
        icon: "gear",
    },
    GroupSpec {
        id: "appearance",
        title: "Appearance",
        icon: "palette",
    },
    GroupSpec {
        id: "dock",
        title: "Docking",
        icon: "target",
    },
    GroupSpec {
        id: "agent",
        title: "Agent",
        icon: "bot",
    },
    GroupSpec {
        id: "models",
        title: "Models",
        icon: "bolt",
    },
    GroupSpec {
        id: "typing",
        title: "Typing",
        icon: "keyboard",
    },
    GroupSpec {
        id: "office",
        title: "Office",
        icon: "file",
    },
    GroupSpec {
        id: "shortcuts",
        title: "Shortcuts",
        icon: "keyboard",
    },
    GroupSpec {
        id: "privacy",
        title: "Privacy & security",
        icon: "shield",
    },
    GroupSpec {
        id: "data",
        title: "Data & storage",
        icon: "folder",
    },
    GroupSpec {
        id: "update",
        title: "Updates",
        icon: "refresh",
    },
    GroupSpec {
        id: "kb",
        title: "Knowledge base",
        icon: "book",
    },
    GroupSpec {
        id: "guard",
        title: "Resident guard",
        icon: "shield",
    },
    GroupSpec {
        id: "advanced",
        title: "Advanced & diagnostics",
        icon: "info",
    },
];

const ON_OFF_SYSTEM: &[(&str, &str)] = &[("system", "Follow system"), ("on", "On"), ("off", "Off")];

macro_rules! row {
    ($key:literal, $group:literal, $label:literal, $desc:literal, $kind:expr) => {
        Spec {
            key: $key,
            group: $group,
            label: $label,
            desc: $desc,
            kind: $kind,
        }
    };
}

/// Every settings row, in display order.
pub const SPECS: &[Spec] = &[
    // ── general (§6.11.1) ── language list is rendered by the view from SettingsVM.languages
    row!(
        "general.autostart",
        "general",
        "Start with Windows",
        "",
        Kind::Toggle
    ),
    row!(
        "general.start_hidden",
        "general",
        "Start in the tray only",
        "",
        Kind::Toggle
    ),
    row!(
        "general.notifications",
        "general",
        "System notifications",
        "",
        Kind::Choice(&[
            ("all", "All"),
            ("approvals_and_errors", "Only approvals and errors"),
            ("off", "Off")
        ])
    ),
    row!(
        "ui.close_button_action",
        "general",
        "Close button",
        "",
        Kind::Choice(&[("hide", "Hide to tray"), ("quit", "Quit OctoAgent")])
    ),
    row!(
        "ui.max_panels",
        "general",
        "Maximum open panels",
        "",
        Kind::Slider {
            min: 1.0,
            max: 5.0,
            step: 1.0,
            unit: ""
        }
    ),
    row!(
        "ui.panel_width",
        "appearance",
        "Panel width",
        "Also set by dragging the panel edge; the size is remembered between runs",
        Kind::Slider {
            min: 400.0,
            max: 1200.0,
            step: 8.0,
            unit: "px"
        }
    ),
    row!(
        "ui.panel_height",
        "appearance",
        "Panel height",
        "Used when the panel is not docked (docked panels follow the target window)",
        Kind::Slider {
            min: 540.0,
            max: 2000.0,
            step: 8.0,
            unit: "px"
        }
    ),
    row!(
        "ui.floating_topmost",
        "general",
        "Keep undocked panel on top",
        "",
        Kind::Toggle
    ),
    row!(
        "ui.title_show_model_badge",
        "general",
        "Show model badge in the title bar",
        "",
        Kind::Toggle
    ),
    // ── appearance (§6.11.2) ── theme cards are rendered by the view from SettingsVM.themes
    row!(
        "theme.follow_system",
        "appearance",
        "Follow system light / dark",
        "Switches between Glass · Dark and Glass · Light automatically",
        Kind::Toggle
    ),
    row!(
        "theme.backdrop",
        "appearance",
        "Backdrop effect",
        "",
        Kind::Choice(&[
            ("auto", "Automatic"),
            ("acrylic", "Acrylic"),
            ("blur", "Blur"),
            ("mica", "Mica (Windows 11)"),
            ("none", "None")
        ])
    ),
    row!(
        "theme.glass_opacity",
        "appearance",
        "Glass transparency",
        "0% = opaque, 100% = clearest. Applies to every theme, including installed ones",
        Kind::Slider {
            min: 0.0,
            max: 100.0,
            step: 1.0,
            unit: "%"
        }
    ),
    row!(
        "theme.glass_opacity_follow_theme",
        "appearance",
        "Use the theme's own transparency",
        "",
        Kind::Toggle
    ),
    row!(
        "theme.accent",
        "appearance",
        "Accent color",
        "",
        Kind::Choice(&[
            ("amber", "Amber"),
            ("sky", "Sky blue"),
            ("emerald", "Emerald"),
            ("rose", "Rose"),
            ("violet", "Violet")
        ])
    ),
    row!(
        "ui.font_scale",
        "appearance",
        "Text size",
        "",
        Kind::Choice(&[
            ("p90", "90%"),
            ("p100", "100%"),
            ("p110", "110%"),
            ("p125", "125%")
        ])
    ),
    row!(
        "ui.density",
        "appearance",
        "Density",
        "",
        Kind::Choice(&[("comfortable", "Comfortable"), ("compact", "Compact")])
    ),
    row!(
        "ui.reduce_motion",
        "appearance",
        "Reduce motion",
        "",
        Kind::Choice(ON_OFF_SYSTEM)
    ),
    row!(
        "launcher.tiles",
        "appearance",
        "App tiles",
        "Which tiles are shown and in what order",
        Kind::List
    ),
    // ── dock (§6.11.3) ──
    row!(
        "dock.snap_threshold",
        "dock",
        "Snap distance",
        "",
        Kind::Slider {
            min: 8.0,
            max: 64.0,
            step: 1.0,
            unit: "px"
        }
    ),
    row!(
        "dock.undock_threshold",
        "dock",
        "Drag-away distance to undock",
        "",
        Kind::Slider {
            min: 24.0,
            max: 128.0,
            step: 1.0,
            unit: "px"
        }
    ),
    row!(
        "dock.default_side",
        "dock",
        "Default side",
        "",
        Kind::Choice(&[("right", "Right"), ("left", "Left"), ("auto", "Automatic")])
    ),
    row!(
        "dock.maximized_behavior",
        "dock",
        "When the target is maximized",
        "",
        Kind::Choice(&[("overlay", "Float over it"), ("squeeze", "Make room beside it")])
    ),
    row!(
        "dock.auto_attach",
        "dock",
        "Dock automatically",
        "",
        Kind::Choice(&[
            ("off", "Off"),
            ("on_office_open", "When an Office document opens"),
            ("listed_apps_only", "Only listed programs")
        ])
    ),
    row!(
        "dock.hide_in_fullscreen",
        "dock",
        "Hide during full screen or slide show",
        "",
        Kind::Toggle
    ),
    row!(
        "dock.pick_countdown_s",
        "dock",
        "\"Click target\" countdown",
        "",
        Kind::Slider {
            min: 1.0,
            max: 10.0,
            step: 1.0,
            unit: "s"
        }
    ),
    row!(
        "dock.custom_apps",
        "dock",
        "Other dockable programs",
        "Process names and what OctoAgent may do with them",
        Kind::List
    ),
    // ── agent (§6.11.4) ──
    row!(
        "agent.approval_policy",
        "agent",
        "Approval policy",
        "Every step of every task is written to the operation log (logs folder)",
        Kind::Choice(&[
            ("every_step", "Confirm every step"),
            ("dangerous_only", "Confirm dangerous operations only"),
            ("full_auto", "Fully automatic (in-document edits only)"),
            ("full_access", "Full access (nothing is asked)")
        ])
    ),
    row!(
        "agent.plan_mode",
        "agent",
        "Planning",
        "",
        Kind::Choice(&[
            ("auto", "Plan complex tasks first"),
            ("always", "Always plan"),
            ("never", "Never plan")
        ])
    ),
    row!(
        "agent.max_steps",
        "agent",
        "Maximum tool steps per task",
        "",
        Kind::Slider {
            min: 10.0,
            max: 200.0,
            step: 1.0,
            unit: ""
        }
    ),
    row!(
        "agent.context_budget_kb",
        "agent",
        "Context budget",
        "",
        Kind::Slider {
            min: 64.0,
            max: 1024.0,
            step: 32.0,
            unit: "KB"
        }
    ),
    row!(
        "agent.doc_read_limit",
        "agent",
        "Document read limit per call",
        "",
        Kind::Number {
            min: 5000.0,
            max: 200_000.0,
            unit: "chars"
        }
    ),
    row!(
        "agent.max_attachment_mb",
        "agent",
        "Maximum attachment size",
        "",
        Kind::Number {
            min: 1.0,
            max: 500.0,
            unit: "MB"
        }
    ),
    row!(
        "agent.work_mode",
        "agent",
        "Work mode",
        "Foreground works in the window in front of you; background produces files without opening them",
        Kind::Choice(&[
            ("foreground", "Foreground (in the window)"),
            ("background", "Background (produce files)")
        ])
    ),
    row!(
        "agent.output_dir",
        "agent",
        "Background output folder",
        "Empty = Desktop\\OctoAgent 输出\\<date>",
        Kind::Text
    ),
    row!(
        "agent.background_concurrency",
        "agent",
        "Files produced at once",
        "Background mode",
        Kind::Slider {
            min: 1.0,
            max: 8.0,
            step: 1.0,
            unit: ""
        }
    ),
    row!(
        "agent.batch_max_minutes",
        "agent",
        "Batch time limit",
        "Background mode: a batch still running after this stops; 0 = no limit",
        Kind::Number {
            min: 0.0,
            max: 1440.0,
            unit: "min"
        }
    ),
    row!(
        "agent.batch_max_steps",
        "agent",
        "Batch step limit",
        "Tool steps of all the files of one batch together; 0 = no limit",
        Kind::Number {
            min: 0.0,
            max: 10_000.0,
            unit: ""
        }
    ),
    row!(
        "agent.batch_max_tokens_k",
        "agent",
        "Batch token limit",
        "Model tokens one batch may use, in thousands (cost control for paid models); 0 = no limit",
        Kind::Number {
            min: 0.0,
            max: 100_000.0,
            unit: "K"
        }
    ),
    row!(
        "agent.skill_mode",
        "agent",
        "Skills",
        "",
        Kind::Choice(&[("auto", "Load automatically"), ("manual", "Choose manually")])
    ),
    row!(
        "agent.language",
        "agent",
        "Reply language",
        "",
        Kind::Choice(&[
            ("follow_user", "Same as my message"),
            ("follow_ui", "Same as the interface"),
            ("fixed", "Fixed")
        ])
    ),
    row!(
        "agent.system_prompt_extra",
        "agent",
        "Extra instructions",
        "Appended to the system prompt of every task",
        Kind::Text
    ),
    row!(
        "mcp.client_servers",
        "agent",
        "External MCP servers",
        "",
        Kind::List
    ),
    row!(
        "mcp.server_enabled",
        "agent",
        "Offer OctoAgent tools over MCP",
        "Local named pipe, token required",
        Kind::Toggle
    ),
    // ── models (§6.11.5) ──
    row!(
        "llm.profiles",
        "models",
        "Model profiles",
        "Name, provider, base URL, model, API key, limits",
        Kind::List
    ),
    row!(
        "llm.default_profile",
        "models",
        "Default model",
        "",
        Kind::DynamicChoice
    ),
    row!(
        "llm.fallback_profile",
        "models",
        "Fallback model",
        "Used for a task when the default model's service cannot be reached",
        Kind::DynamicChoice
    ),
    row!(
        "llm.timeout_s",
        "models",
        "Request timeout",
        "",
        Kind::Slider {
            min: 10.0,
            max: 600.0,
            step: 10.0,
            unit: "s"
        }
    ),
    row!(
        "llm.retry",
        "models",
        "Retries",
        "",
        Kind::Slider {
            min: 0.0,
            max: 5.0,
            step: 1.0,
            unit: ""
        }
    ),
    row!(
        "llm.proxy",
        "models",
        "Proxy",
        "Empty = follow system",
        Kind::OptText
    ),
    row!(
        "llm.test_connection",
        "models",
        "Test connection",
        "Sends a minimal request and reports latency and tool support",
        Kind::Button("Test")
    ),
    // ── typing (§6.11.6) ──
    row!(
        "typing.mode",
        "typing",
        "Default write mode",
        "",
        Kind::Choice(&[("typed", "Human-like typing"), ("instant", "Instant")])
    ),
    row!(
        "typing.cps",
        "typing",
        "Typing speed",
        "",
        Kind::Slider {
            min: 10.0,
            max: 200.0,
            step: 1.0,
            unit: "chars/s"
        }
    ),
    row!(
        "typing.jitter",
        "typing",
        "Rhythm naturalness",
        "",
        Kind::Slider {
            min: 0.0,
            max: 100.0,
            step: 1.0,
            unit: "%"
        }
    ),
    row!(
        "typing.chunk",
        "typing",
        "Output granularity",
        "",
        // "By word", not "Word": that msgid is the Office application's name (stays "Word").
        Kind::Choice(&[
            ("char", "Character"),
            ("word", "By word"),
            ("sentence", "Sentence")
        ])
    ),
    row!(
        "typing.instant_threshold",
        "typing",
        "Switch to instant above",
        "",
        Kind::Number {
            min: 500.0,
            max: 20_000.0,
            unit: "chars"
        }
    ),
    row!(
        "typing.pause_on_user_input",
        "typing",
        "Pause when I type or click in the document",
        "",
        Kind::Toggle
    ),
    row!(
        "typing.show_status_in_office",
        "typing",
        "Show \"OctoAgent is typing\" in the Office status bar",
        "",
        Kind::Toggle
    ),
    row!(
        "typing.allow_keyboard_channel",
        "typing",
        "Allow simulated keyboard input",
        "Used only when the object model is unavailable; briefly takes focus",
        Kind::Toggle
    ),
    // ── office (§6.11.7) ──
    row!(
        "office.preferred_suite",
        "office",
        "New documents use",
        "",
        Kind::Choice(&[
            ("auto", "Automatic"),
            ("microsoft", "Microsoft Office"),
            ("wps", "WPS Office")
        ])
    ),
    row!(
        "office.track_changes",
        "office",
        "Edit Word documents with track changes",
        "",
        Kind::Choice(&[("off", "Off"), ("on", "On"), ("ask", "Ask every time")])
    ),
    row!(
        "office.undo_grouping",
        "office",
        "Undo granularity",
        "",
        Kind::Choice(&[("per_step", "Per step"), ("per_task", "Per task")])
    ),
    row!(
        "office.excel_snapshot_limit",
        "office",
        "Excel snapshot limit",
        "",
        Kind::Number {
            min: 1000.0,
            max: 1_000_000.0,
            unit: "cells"
        }
    ),
    row!(
        "office.save_policy",
        "office",
        "Saving",
        "",
        Kind::Choice(&[
            ("never", "Never save automatically"),
            ("prompt_after_task", "Ask after each task"),
            ("auto_save", "Save automatically")
        ])
    ),
    row!(
        "office.protected_view",
        "office",
        "Documents in Protected View",
        "",
        Kind::Choice(&[
            ("read_only_analysis", "Analyze read-only"),
            ("prompt_enable_editing", "Ask to enable editing")
        ])
    ),
    row!(
        "office.com_timeout_s",
        "office",
        "Office call timeout",
        "",
        Kind::Slider {
            min: 5.0,
            max: 120.0,
            step: 1.0,
            unit: "s"
        }
    ),
    row!(
        "office.auto_refresh_on_focus",
        "office",
        "Refresh context when returning to the document",
        "",
        Kind::Toggle
    ),
    row!(
        "composer.send_key",
        "office",
        "Send with",
        "",
        Kind::Choice(&[("enter", "Enter"), ("ctrl_enter", "Ctrl+Enter")])
    ),
    // ── shortcuts (§6.11.8) ──
    row!(
        "shortcuts.toggle_panel",
        "shortcuts",
        "Show / hide panel",
        "",
        Kind::Shortcut
    ),
    row!(
        "shortcuts.dock_current_window",
        "shortcuts",
        "Dock to current window",
        "",
        Kind::Shortcut
    ),
    row!(
        "shortcuts.new_panel",
        "shortcuts",
        "New panel",
        "",
        Kind::Shortcut
    ),
    row!(
        "shortcuts.ocr_capture",
        "shortcuts",
        "Capture and recognize text",
        "",
        Kind::Shortcut
    ),
    row!(
        "shortcuts.stop_task",
        "shortcuts",
        "Stop current task",
        "",
        Kind::Shortcut
    ),
    row!(
        "shortcuts.undo_last",
        "shortcuts",
        "Undo last agent change",
        "",
        Kind::Shortcut
    ),
    row!(
        "shortcuts.open_settings",
        "shortcuts",
        "Open settings",
        "",
        Kind::Shortcut
    ),
    row!(
        "shortcuts.global_search",
        "shortcuts",
        "Global search",
        "",
        Kind::Shortcut
    ),
    // ── privacy & security (§6.11.9) ──
    row!(
        "privacy.telemetry",
        "privacy",
        "Anonymous usage statistics",
        "",
        Kind::Toggle
    ),
    row!(
        "privacy.crash_reports",
        "privacy",
        "Crash reports",
        "",
        Kind::Choice(&[
            ("local_only", "Keep on this computer"),
            ("ask", "Ask before sending"),
            ("always", "Send automatically")
        ])
    ),
    row!(
        "privacy.redact_logs",
        "privacy",
        "Redact logs",
        "Document content is always redacted",
        Kind::Toggle
    ),
    row!(
        "security.confirm_save",
        "privacy",
        "Confirm before saving or overwriting",
        "",
        Kind::Toggle
    ),
    row!(
        "security.confirm_file_ops",
        "privacy",
        "Confirm before moving or deleting files",
        "Deleted files always go to the Recycle Bin",
        Kind::Toggle
    ),
    row!(
        "security.allowed_dirs",
        "privacy",
        "Folders the agent may access",
        "",
        Kind::List
    ),
    row!(
        "security.network_allowlist",
        "privacy",
        "Network addresses the agent may access",
        "",
        Kind::List
    ),
    row!(
        "privacy.clear_all",
        "privacy",
        "Clear all local data",
        "History, snapshots, caches and settings",
        Kind::Button("Clear…")
    ),
    // ── data (§6.11.10) ──
    row!(
        "data.history_retention_days",
        "data",
        "Keep history for",
        "0 = forever",
        Kind::OptNumber {
            min: 0.0,
            max: 3650.0,
            unit: "days"
        }
    ),
    row!(
        "data.snapshot_retention_days",
        "data",
        "Keep snapshots for",
        "",
        Kind::Number {
            min: 1.0,
            max: 365.0,
            unit: "days"
        }
    ),
    row!("data.location", "data", "Data folder", "", Kind::Info),
    row!(
        "data.open_folder",
        "data",
        "Open data folder",
        "",
        Kind::Button("Open")
    ),
    row!("data.usage", "data", "Disk usage", "", Kind::Info),
    row!(
        "data.export_sessions",
        "data",
        "Export all conversations",
        "",
        Kind::Button("Export…")
    ),
    // ── update (§6.11.11) ──
    row!(
        "update.auto_check",
        "update",
        "Check for updates automatically",
        "",
        Kind::Toggle
    ),
    row!(
        "update.channel",
        "update",
        "Update channel",
        "",
        Kind::Choice(&[("stable", "Stable"), ("preview", "Preview")])
    ),
    row!(
        "update.auto_install_on_exit",
        "update",
        "Install downloaded updates when quitting",
        "",
        Kind::Toggle
    ),
    row!("update.current", "update", "Current version", "", Kind::Info),
    row!(
        "update.check_now",
        "update",
        "Check now",
        "",
        Kind::Button("Check")
    ),
    // ── knowledge base (§12.10) ──
    row!(
        "kb.enabled",
        "kb",
        "Knowledge base",
        "Let the agent search and maintain local knowledge bases",
        Kind::Toggle
    ),
    row!(
        "kb.default_dir",
        "kb",
        "Default location for new knowledge bases",
        "Empty = Documents\\OctoAgent\\KB",
        Kind::OptText
    ),
    row!(
        "kb.auto_compile",
        "kb",
        "Compile wiki pages after adding sources",
        "",
        Kind::Toggle
    ),
    row!(
        "kb.fetch_images",
        "kb",
        "Download images of web pages",
        "",
        Kind::Toggle
    ),
    row!(
        "kb.max_file_mb",
        "kb",
        "Maximum file size",
        "",
        Kind::Number {
            min: 1.0,
            max: 2048.0,
            unit: "MB"
        }
    ),
    row!(
        "kb.max_page_mb",
        "kb",
        "Maximum web page size",
        "",
        Kind::Number {
            min: 1.0,
            max: 200.0,
            unit: "MB"
        }
    ),
    row!(
        "kb.allow_private_hosts",
        "kb",
        "Intranet hosts allowed for fetching",
        "Local and private addresses are blocked otherwise",
        Kind::List
    ),
    row!(
        "kb.embedding_profile",
        "kb",
        "Embedding model",
        "Empty = full-text search only",
        Kind::DynamicChoice
    ),
    row!(
        "kb.chunk_chars",
        "kb",
        "Chunk size",
        "",
        Kind::Slider {
            min: 200.0,
            max: 4000.0,
            step: 100.0,
            unit: "chars"
        }
    ),
    row!(
        "kb.external_converter",
        "kb",
        "External converter command",
        "For example markitdown",
        Kind::OptText
    ),
    row!(
        "kb.mcp_connectors",
        "kb",
        "External knowledge bases (MCP)",
        "RAGFlow, Dify, SiYuan …",
        Kind::List
    ),
    row!(
        "research.enabled",
        "kb",
        "Scholarly search",
        "Search OpenAlex and Crossref and check citations; queries are sent to these services",
        Kind::Toggle
    ),
    row!(
        "research.email",
        "kb",
        "Contact e-mail for scholarly search",
        "Optional; gives faster service and open-access links",
        Kind::OptText
    ),
    row!(
        "research.openalex_api_key",
        "kb",
        "OpenAlex API key",
        "Optional; without a key OpenAlex allows about a hundred searches a day",
        Kind::OptText
    ),
    // ── Microsoft 365 through Graph: SharePoint and Planner (§11.7) ──
    row!(
        "m365.enabled",
        "kb",
        "Microsoft 365 (SharePoint, Planner)",
        "Let the agent use SharePoint files and lists and Planner tasks with your work or school account",
        Kind::Toggle
    ),
    row!(
        "m365.client_id",
        "kb",
        "Microsoft 365 app client id",
        "Application (client) id of an app registered in your organization's Microsoft Entra ID, with device-code sign-in allowed",
        Kind::OptText
    ),
    row!(
        "m365.tenant",
        "kb",
        "Microsoft 365 organization",
        "Tenant id or domain, e.g. contoso.onmicrosoft.com; empty = any work or school account",
        Kind::OptText
    ),
    // ── the agent's own browser (E1) ──
    row!(
        "browser.enabled",
        "agent",
        "Web browsing",
        "Let the agent open web pages in a browser of its own, separate from yours",
        Kind::Toggle
    ),
    row!(
        "browser.executable",
        "agent",
        "Browser program",
        "Empty finds Microsoft Edge, then Google Chrome",
        Kind::OptText
    ),
    row!(
        "browser.show_window",
        "agent",
        "Show the agent's browser window",
        "For troubleshooting; normally it works without a window",
        Kind::Toggle
    ),
    // ── the resident guard (2026-10-01) ──
    row!(
        "guard.enabled",
        "guard",
        "Resident guard",
        "A small program in the notification area that keeps OctoAgent running: it restarts it after a crash or hang and continues the task, and does upkeep while you are away",
        Kind::Toggle
    ),
    row!(
        "guard.restart",
        "guard",
        "Restart and continue",
        "After a crash, a hang or running out of memory, OctoAgent is started again and continues its task (at most 3 times)",
        Kind::Toggle
    ),
    row!(
        "guard.hang_seconds",
        "guard",
        "Not responding for",
        "The window not responding this long counts as a hang",
        Kind::Number {
            min: 30.0,
            max: 600.0,
            unit: "s"
        }
    ),
    row!(
        "guard.memory_soft_mb",
        "guard",
        "Free memory above",
        "OctoAgent is asked to free memory",
        Kind::Number {
            min: 300.0,
            max: 32_000.0,
            unit: "MB"
        }
    ),
    row!(
        "guard.memory_hard_mb",
        "guard",
        "Restart above",
        "OctoAgent is restarted and its task continues",
        Kind::Number {
            min: 500.0,
            max: 64_000.0,
            unit: "MB"
        }
    ),
    row!(
        "guard.prevent_sleep",
        "guard",
        "Keep the computer awake during tasks",
        "",
        Kind::Toggle
    ),
    row!(
        "guard.notifications",
        "guard",
        "Notifications",
        "A Windows notification when a task ends while the panel is hidden, and about problems found",
        Kind::Toggle
    ),
    row!(
        "guard.backup_keep",
        "guard",
        "Daily backups kept",
        "Copies of the databases (memory, knowledge base, history); 0 = no backups",
        Kind::Number {
            min: 0.0,
            max: 60.0,
            unit: ""
        }
    ),
    row!(
        "guard.health_check_daily",
        "guard",
        "Daily health check",
        "Checks settings, databases, disk space, logs and leftover Office processes once a day and repairs what it can",
        Kind::Toggle
    ),
    // ── operating other programs (F1) ──
    row!(
        "desktop.enabled",
        "agent",
        "Operate other programs",
        "Let the agent read and use the windows of other programs; taking your mouse or keyboard is always asked first",
        Kind::Toggle
    ),
    // ── long-term memory (W1) ──
    row!(
        "memory.enabled",
        "agent",
        "Long-term memory",
        "Remember what you ask it to, and recall it in later conversations",
        Kind::Toggle
    ),
    row!(
        "memory.write_mode",
        "agent",
        "What is remembered",
        "",
        Kind::Choice(&[
            ("explicit_only", "Only what I ask it to remember"),
            ("auto", "Also what it learns from conversations")
        ])
    ),
    row!(
        "memory.confirm_extracted",
        "agent",
        "Confirm learned notes first",
        "Notes it learns on its own wait in the inbox until you confirm them",
        Kind::Toggle
    ),
    row!(
        "memory.learning",
        "agent",
        "Learn from tasks",
        "Sums up your habits and what worked from finished tasks, and uses them next time; see and delete them under Remembered notes",
        Kind::Toggle
    ),
    row!(
        "memory.manage",
        "agent",
        "Remembered notes",
        "See, change or forget what it remembers",
        Kind::Button("Manage…")
    ),
    // ── agent tools that are off until turned on ──
    row!(
        "diagram.enabled",
        "agent",
        "Diagrams and charts",
        "Let the agent draw flowcharts, architecture diagrams and charts as pictures, made on this computer",
        Kind::Toggle
    ),
    row!(
        "image.enabled",
        "agent",
        "Image generation",
        "Let the agent create pictures with an online image service; prompts are sent to that service",
        Kind::Toggle
    ),
    row!(
        "image.service",
        "agent",
        "Image service",
        "",
        Kind::Choice(&[
            ("wanx", "Tongyi Wanx"),
            ("seedream", "Doubao Seedream"),
            ("openai", "OpenAI")
        ])
    ),
    row!(
        "image.model",
        "agent",
        "Image model",
        "Empty = the service's default; Seedream needs its model or endpoint id",
        Kind::OptText
    ),
    row!(
        "image.key_profile",
        "agent",
        "API key for images",
        "Uses the API key saved with this model profile",
        Kind::DynamicChoice
    ),
    row!(
        "hooks.enabled",
        "privacy",
        "Tool rules",
        "Check every tool call against your rules file; rules can block a call or ask first, never skip approval",
        Kind::Toggle
    ),
    row!(
        "hooks.rules_file",
        "privacy",
        "Rules file",
        "Empty = hooks.toml in the data folder",
        Kind::OptText
    ),
    // ── advanced (§6.11.13) ──
    row!(
        "advanced.diagnostic_mode",
        "advanced",
        "Diagnostic mode",
        "Detailed logs for 24 hours",
        Kind::Toggle
    ),
    row!(
        "advanced.show_performance_metrics",
        "advanced",
        "Show performance metrics",
        "",
        Kind::Toggle
    ),
    row!(
        "advanced.renderer",
        "advanced",
        "Renderer",
        "Takes effect after restart",
        Kind::Choice(&[
            ("auto", "Automatic"),
            ("opengl", "OpenGL"),
            ("software", "Software")
        ])
    ),
    row!(
        "advanced.open_logs",
        "advanced",
        "Open log folder",
        "",
        Kind::Button("Open")
    ),
    row!(
        "advanced.export_diagnostics",
        "advanced",
        "Export diagnostic package",
        "Redacted",
        Kind::Button("Export…")
    ),
    row!(
        "advanced.reset_window_positions",
        "advanced",
        "Reset window positions",
        "",
        Kind::Button("Reset")
    ),
    row!(
        "advanced.rebuild_office_cache",
        "advanced",
        "Rebuild Office object-model cache",
        "",
        Kind::Button("Rebuild")
    ),
];

/// [`Kind::DynamicChoice`] rows backed by an `Option<String>`: the empty choice means `None`.
pub const OPTIONAL_CHOICES: &[&str] = &["kb.embedding_profile", "image.key_profile", "llm.fallback_profile"];

/// Runtime-dependent parts of the page.
#[derive(Default)]
pub struct Extras {
    /// Options for [`Kind::DynamicChoice`] rows: (serialized value, display label). An empty value means `None`.
    pub choices: HashMap<&'static str, Vec<(String, String)>>,
    /// Keys shown disabled.
    pub disabled: HashSet<&'static str>,
    /// Inline warnings per key (already translated).
    pub warnings: HashMap<&'static str, String>,
    /// Text for [`Kind::Info`] rows and list summaries (already translated).
    pub info: HashMap<&'static str, String>,
}

/// Look up a spec by key.
pub fn spec(key: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.key == key)
}

fn pointer(key: &str) -> String {
    format!("/{}", key.replace('.', "/"))
}

fn value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.pointer(&pointer(key))
}

fn num(v: Option<&Value>) -> f32 {
    #[allow(clippy::cast_possible_truncation)] // settings numbers are small
    v.and_then(Value::as_f64).map_or(0.0, |n| n as f32)
}

fn list_summary(v: Option<&Value>, t: &dyn Translator) -> String {
    match v {
        Some(Value::Array(a)) if a.is_empty() => t.tr("None"),
        Some(Value::Array(a)) => {
            let names: Vec<String> = a
                .iter()
                .take(3)
                .map(|e| match e {
                    Value::String(s) => s.clone(),
                    Value::Object(o) => o
                        .get("name")
                        .or_else(|| o.get("process"))
                        .and_then(Value::as_str)
                        .unwrap_or("…")
                        .to_owned(),
                    other => other.to_string(),
                })
                .collect();
            let more = a.len().saturating_sub(3);
            if more > 0 {
                format!("{} +{more}", names.join(", "))
            } else {
                names.join(", ")
            }
        }
        _ => String::new(),
    }
}

fn matches(query: &str, spec: &Spec, label: &str, desc: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let q = query.trim().to_lowercase();
    [label, desc, spec.key, spec.label]
        .iter()
        .any(|s| s.to_lowercase().contains(&q))
}

fn strings(v: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::from(Rc::new(VecModel::from(
        v.into_iter().map(SharedString::from).collect::<Vec<_>>(),
    )))
}

/// A unit as shown beside a value: words ("chars/s", "days") are translated, symbols kept.
fn tr_unit(t: &dyn Translator, unit: &str) -> SharedString {
    if unit.is_empty() {
        SharedString::new()
    } else {
        t.tr(unit).into()
    }
}

/// Build one row.
fn item(spec: &Spec, cur: &Value, def: &Value, t: &dyn Translator, extras: &Extras) -> SettingItem {
    let v = value(cur, spec.key);
    let modified = v != value(def, spec.key) && v.is_some();
    let mut it = SettingItem {
        key: spec.key.into(),
        label: t.tr(spec.label).into(),
        description: if spec.desc.is_empty() {
            SharedString::new()
        } else {
            t.tr(spec.desc).into()
        },
        enabled: !extras.disabled.contains(spec.key),
        warning: extras.warnings.get(spec.key).cloned().unwrap_or_default().into(),
        modified,
        ..Default::default()
    };
    match spec.kind {
        Kind::Toggle => {
            it.kind = "toggle".into();
            it.value_bool = v.and_then(Value::as_bool).unwrap_or(false);
        }
        Kind::Slider { min, max, step, unit } => {
            it.kind = "slider".into();
            it.value_num = num(v);
            (it.min, it.max, it.step, it.unit) = (min, max, step, tr_unit(t, unit));
        }
        Kind::Number { min, max, unit } => {
            it.kind = "number".into();
            it.value_num = num(v);
            it.value_text = format_num(it.value_num).into();
            (it.min, it.max, it.step, it.unit) = (min, max, 1.0, tr_unit(t, unit));
        }
        Kind::OptNumber { min, max, unit } => {
            it.kind = "number".into();
            it.value_num = if v.is_some_and(Value::is_null) {
                0.0
            } else {
                num(v)
            };
            it.value_text = format_num(it.value_num).into();
            (it.min, it.max, it.step, it.unit) = (min, max, 1.0, unit.into());
        }
        Kind::Choice(opts) => {
            it.kind = "choice".into();
            let cur_s = v.and_then(Value::as_str).unwrap_or("");
            it.option_index = opts
                .iter()
                .position(|(val, _)| *val == cur_s)
                .map_or(-1, |i| i32::try_from(i).unwrap_or(-1));
            it.options = strings(opts.iter().map(|(_, l)| t.tr(l)).collect());
        }
        Kind::DynamicChoice => {
            it.kind = "choice".into();
            let opts = extras.choices.get(spec.key).cloned().unwrap_or_default();
            let cur_s = v.and_then(Value::as_str).unwrap_or("");
            it.option_index = opts
                .iter()
                .position(|(val, _)| val == cur_s)
                .map_or(-1, |i| i32::try_from(i).unwrap_or(-1));
            it.options = strings(opts.into_iter().map(|(_, l)| l).collect());
        }
        Kind::Text | Kind::OptText => {
            it.kind = "text".into();
            it.value_text = v.and_then(Value::as_str).unwrap_or("").into();
        }
        Kind::Button(caption) => {
            it.kind = "button".into();
            it.value_text = t.tr(caption).into();
        }
        Kind::List => {
            it.kind = "list".into();
            it.value_text = extras
                .info
                .get(spec.key)
                .cloned()
                .unwrap_or_else(|| list_summary(v, t))
                .into();
        }
        Kind::Shortcut => {
            it.kind = "shortcut".into();
            it.value_text = v.and_then(Value::as_str).unwrap_or("").into();
        }
        Kind::Info => {
            it.kind = "info".into();
            it.value_text = extras.info.get(spec.key).cloned().unwrap_or_default().into();
        }
    }
    it
}

fn format_num(n: f32) -> String {
    if n.fract() == 0.0 {
        format!("{n:.0}")
    } else {
        format!("{n}")
    }
}

/// Build all groups for the page, filtered by `query` (matches translated label/description and key).
pub fn build_groups(
    settings: &Settings,
    t: &dyn Translator,
    query: &str,
    extras: &Extras,
) -> Vec<SettingGroup> {
    let cur = serde_json::to_value(settings).unwrap_or(Value::Null);
    let def = serde_json::to_value(Settings::default()).unwrap_or(Value::Null);
    GROUPS
        .iter()
        .filter_map(|g| {
            let items: Vec<SettingItem> = SPECS
                .iter()
                .filter(|s| s.group == g.id)
                .filter_map(|s| {
                    let it = item(s, &cur, &def, t, extras);
                    matches(query, s, &it.label, &it.description).then_some(it)
                })
                .collect();
            // Appearance / general carry view-rendered extras (themes, languages): keep them while searching
            // only when the query matches the group title.
            let title = t.tr(g.title);
            let title_hit =
                !query.trim().is_empty() && title.to_lowercase().contains(&query.trim().to_lowercase());
            (!items.is_empty() || title_hit || query.trim().is_empty()).then(|| SettingGroup {
                id: g.id.into(),
                title: title.into(),
                icon: g.icon.into(),
                items: ModelRc::from(Rc::new(VecModel::from(items))),
            })
        })
        .collect()
}

/// A user edit coming from the settings page.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Bool(bool),
    Num(f32),
    Text(String),
    Choice(i32),
}

/// Result of applying an edit.
#[derive(Clone, Debug, PartialEq)]
pub enum Applied {
    /// New settings value (validated / clamped).
    Changed(Box<Settings>),
    /// The key is an action (button / list editor) – the caller performs it.
    Action(&'static str),
    /// Nothing to do (unknown key or unchanged value).
    Unchanged,
}

/// Apply one edit to a copy of `settings`. `dynamic` supplies the values of [`Kind::DynamicChoice`] rows.
pub fn apply(settings: &Settings, key: &str, edit: Edit, dynamic: &Extras) -> Result<Applied, String> {
    let Some(spec) = spec(key) else {
        return Ok(Applied::Unchanged);
    };
    let new_val = match (spec.kind, edit) {
        (Kind::Button(_) | Kind::List | Kind::Shortcut | Kind::Info, _) => {
            return Ok(Applied::Action(spec.key));
        }
        (Kind::Toggle, Edit::Bool(b)) => Value::Bool(b),
        (Kind::Slider { min, max, step, .. }, Edit::Num(n)) => {
            let stepped = if step > 0.0 { (n / step).round() * step } else { n };
            json_num(stepped.clamp(min, max))
        }
        (Kind::Number { min, max, .. }, Edit::Num(n)) => json_num(n.round().clamp(min, max)),
        (Kind::OptNumber { min, max, .. }, Edit::Num(n)) => {
            let n = n.round().clamp(min, max);
            if n == 0.0 { Value::Null } else { json_num(n) }
        }
        (Kind::Choice(opts), Edit::Choice(i)) => {
            let idx = usize::try_from(i).map_err(|_| format!("{key}: bad choice {i}"))?;
            Value::String(
                opts.get(idx)
                    .ok_or_else(|| format!("{key}: bad choice {i}"))?
                    .0
                    .to_owned(),
            )
        }
        (Kind::DynamicChoice, Edit::Choice(i)) => {
            let opts = dynamic
                .choices
                .get(spec.key)
                .ok_or_else(|| format!("{key}: no choices"))?;
            let idx = usize::try_from(i).map_err(|_| format!("{key}: bad choice {i}"))?;
            let v = &opts.get(idx).ok_or_else(|| format!("{key}: bad choice {i}"))?.0;
            if v.is_empty() && OPTIONAL_CHOICES.contains(&key) {
                Value::Null
            } else {
                Value::String(v.clone())
            }
        }
        (Kind::Text, Edit::Text(s)) => Value::String(s),
        (Kind::OptText, Edit::Text(s)) => {
            if s.trim().is_empty() {
                Value::Null
            } else {
                Value::String(s.trim().to_owned())
            }
        }
        (kind, edit) => return Err(format!("{key}: edit {edit:?} does not fit {kind:?}")),
    };
    let mut json = serde_json::to_value(settings).map_err(|e| e.to_string())?;
    let slot = json
        .pointer_mut(&pointer(key))
        .ok_or_else(|| format!("{key}: not a settings field"))?;
    if *slot == new_val {
        return Ok(Applied::Unchanged);
    }
    *slot = new_val;
    let mut next: Settings = serde_json::from_value(json).map_err(|e| format!("{key}: {e}"))?;
    let _notes = next.validate();
    Ok(Applied::Changed(Box::new(next)))
}

fn json_num(n: f32) -> Value {
    if n.fract() == 0.0 {
        #[allow(clippy::cast_possible_truncation)] // clamped to the spec range above
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(f64::from(n)).map_or(Value::Null, Value::Number)
    }
}

/// Reset every key of one group to its default.
pub fn reset_group(settings: &Settings, group: &str) -> Settings {
    let def = serde_json::to_value(Settings::default()).unwrap_or(Value::Null);
    let mut json = serde_json::to_value(settings).unwrap_or(Value::Null);
    for s in SPECS.iter().filter(|s| s.group == group) {
        if let (Some(d), Some(slot)) = (
            def.pointer(&pointer(s.key)).cloned(),
            json.pointer_mut(&pointer(s.key)),
        ) {
            *slot = d;
        }
    }
    serde_json::from_value(json).unwrap_or_else(|_| settings.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Id;
    impl Translator for Id {
        fn tr(&self, m: &str) -> String {
            m.to_owned()
        }
        fn trc(&self, _: &str, m: &str) -> String {
            m.to_owned()
        }
        fn trn(&self, s: &str, p: &str, n: u64) -> String {
            if n == 1 { s.to_owned() } else { p.to_owned() }
        }
        fn locale(&self) -> String {
            "en-US".into()
        }
        fn revision(&self) -> u32 {
            0
        }
    }

    /// G3: every text a settings row shows in English — group titles, labels, descriptions,
    /// choice labels, button captions, word units — has a zh-CN translation. Texts without Latin
    /// letters and symbol units (px, KB, MB, %) need none.
    #[test]
    fn every_settings_text_has_a_chinese_translation() {
        let mut texts: Vec<&str> = GROUPS.iter().map(|g| g.title).collect();
        for spec in SPECS {
            texts.extend([spec.label, spec.desc]);
            match spec.kind {
                Kind::Choice(options) => texts.extend(options.iter().map(|(_, label)| *label)),
                Kind::Button(caption) => texts.push(caption),
                Kind::Slider { unit, .. } | Kind::Number { unit, .. } | Kind::OptNumber { unit, .. }
                    if !["", "px", "KB", "MB", "%"].contains(&unit) =>
                {
                    texts.push(unit);
                }
                _ => {}
            }
        }
        // Texts without any Latin letter (already Chinese, or symbols) need none; mixed ones do.
        // Every built-in language (Chinese, Japanese, Korean) is checked.
        for (locale, _, _, text) in oa_i18n::BUILTINS {
            let po = oa_i18n::po::parse_po(text).unwrap();
            let lang = oa_i18n::Catalog::from_po(&po);
            let missing: Vec<&str> = texts
                .iter()
                .copied()
                .filter(|s| s.chars().any(|c| c.is_ascii_alphabetic()))
                .filter(|s| lang.get(None, s).is_none_or(str::is_empty))
                .collect();
            assert!(missing.is_empty(), "no {locale} translation for: {missing:#?}");
        }
        let po = oa_i18n::po::parse_po(oa_i18n::BUILTIN_ZH_PO).unwrap();
        let catalog = oa_i18n::Catalog::from_po(&po);
        // A label that shares its msgid with a product name is not translated as a word.
        assert_eq!(catalog.get(None, "By word"), Some("逐词"));
    }

    /// Every non-action key must address a real field, and every enum choice must round-trip through serde.
    #[test]
    fn every_spec_key_exists_and_choices_deserialize() {
        let json = serde_json::to_value(Settings::default()).unwrap();
        for s in SPECS {
            let is_action = matches!(s.kind, Kind::Button(_) | Kind::Info);
            let exists = json.pointer(&pointer(s.key)).is_some();
            assert!(is_action || exists, "{} is not a settings field", s.key);
            if let Kind::Choice(opts) = s.kind {
                for (i, _) in opts.iter().enumerate() {
                    let r = apply(
                        &Settings::default(),
                        s.key,
                        Edit::Choice(i32::try_from(i).unwrap()),
                        &Extras::default(),
                    );
                    assert!(r.is_ok(), "{} option {i}: {r:?}", s.key);
                }
            }
        }
        assert!(GROUPS.iter().all(|g| SPECS.iter().any(|s| s.group == g.id)));
    }

    #[test]
    fn opacity_slider_round_trips_and_clamps() {
        let s = Settings::default();
        let Applied::Changed(n) =
            apply(&s, "theme.glass_opacity", Edit::Num(55.4), &Extras::default()).unwrap()
        else {
            panic!()
        };
        assert_eq!(n.theme.glass_opacity, 55);
        let Applied::Changed(n) =
            apply(&s, "theme.glass_opacity", Edit::Num(250.0), &Extras::default()).unwrap()
        else {
            panic!()
        };
        assert_eq!(n.theme.glass_opacity, 100);
        assert_eq!(
            apply(&s, "theme.glass_opacity", Edit::Num(30.0), &Extras::default()).unwrap(),
            Applied::Unchanged
        );
    }

    #[test]
    fn choice_and_optional_values() {
        let s = Settings::default();
        let Applied::Changed(n) = apply(&s, "typing.mode", Edit::Choice(1), &Extras::default()).unwrap()
        else {
            panic!()
        };
        assert_eq!(serde_json::to_value(n.typing.mode).unwrap(), "instant");
        let Applied::Changed(n) = apply(
            &s,
            "llm.proxy",
            Edit::Text(" http://127.0.0.1:7897 ".into()),
            &Extras::default(),
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(n.llm.proxy.as_deref(), Some("http://127.0.0.1:7897"));
        let Applied::Changed(n) = apply(
            &s,
            "data.history_retention_days",
            Edit::Num(0.0),
            &Extras::default(),
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(n.data.history_retention_days, None);
        assert_eq!(
            apply(&s, "privacy.clear_all", Edit::Bool(true), &Extras::default()).unwrap(),
            Applied::Action("privacy.clear_all")
        );
        assert!(apply(&s, "typing.cps", Edit::Bool(true), &Extras::default()).is_err());
    }

    #[test]
    fn groups_build_filter_and_mark_modified() {
        let mut s = Settings::default();
        s.typing.cps = 80;
        let groups = build_groups(&s, &Id, "", &Extras::default());
        assert_eq!(groups.len(), GROUPS.len());
        let filtered = build_groups(&s, &Id, "typing speed", &Extras::default());
        assert_eq!(filtered.len(), 1);
        use slint::Model;
        let item = filtered[0].items.row_data(0).unwrap();
        assert_eq!(item.key, "typing.cps");
        assert!(item.modified);
        assert!((item.value_num - 80.0).abs() < f32::EPSILON);
    }

    #[test]
    fn reset_group_restores_defaults_only_for_that_group() {
        let mut s = Settings::default();
        s.typing.cps = 99;
        s.dock.snap_threshold = 40;
        let r = reset_group(&s, "typing");
        assert_eq!(r.typing.cps, Settings::default().typing.cps);
        assert_eq!(r.dock.snap_threshold, 40);
    }
}
