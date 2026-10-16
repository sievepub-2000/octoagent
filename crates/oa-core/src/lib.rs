//! OctoAgent domain layer: types shared by every other crate.
//!
//! This crate has no I/O and no platform code. Anything that crosses a crate
//! boundary (ids, commands, events, error codes, the settings model) lives here
//! so that services and the UI agree on one vocabulary.

pub mod bus;
pub mod defaults;
pub mod error;
pub mod ids;
pub mod probe;
pub mod prompts;
pub mod settings;

pub use error::{ErrorCode, OaError};
pub use ids::{DocKey, SessionId, StepId, TaskId, WindowId};

/// Office-like application a window or document belongs to.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AppKind {
    Word,
    Excel,
    PowerPoint,
    Outlook,
    WpsWriter,
    WpsSheets,
    WpsPresentation,
    /// Recognized and dockable; editing arrives with its own plugin (§11.7).
    Visio,
    /// Recognized and dockable; editing arrives with its own plugin (§11.7).
    OneNote,
    /// Recognized and dockable; editing arrives with its own plugin (§11.7).
    Publisher,
    /// Recognized and dockable; editing arrives with its own plugin (§11.7).
    SharePointDesigner,
    /// Microsoft Access: driven by its own app tools (`access.*`), not `document.*`.
    Access,
    /// Microsoft Project: driven by its own app tools (`project.*`), not `document.*`.
    Project,
    PdfViewer,
    Browser,
    TextEditor,
    /// Paint and other picture editors: dockable, shown by `file.show`, edited through `image.edit`.
    ImageEditor,
    Other,
}

impl AppKind {
    /// True for applications driven through the Office object model.
    ///
    /// Visio / OneNote / Publisher / SharePoint Designer are deliberately *not*
    /// included: 1.0 only recognizes and docks them (§11.7).
    pub fn has_object_model(self) -> bool {
        matches!(
            self,
            Self::Word
                | Self::Excel
                | Self::PowerPoint
                | Self::WpsWriter
                | Self::WpsSheets
                | Self::WpsPresentation
        )
    }

    /// Document family used to pick tools ("word" tools also serve WPS Writer).
    ///
    /// The reserved plug-in apps (§11.7) have no family yet: no editing tools serve them.
    /// Windows the panel may dock to by default (§7.6): Office / WPS document windows, the reserved
    /// Office plug-in apps, Outlook, PDF readers and plain-text editors. Browsers, IDEs, chat apps
    /// and everything else are never docked to unless the user lists them (`dock.custom_apps`):
    /// docking means the panel and that window move as one, which must never happen by accident.
    pub fn is_dockable(self) -> bool {
        self.has_object_model()
            || matches!(
                self,
                Self::PdfViewer
                    | Self::TextEditor
                    | Self::ImageEditor
                    | Self::Outlook
                    | Self::Visio
                    | Self::OneNote
                    | Self::Publisher
                    | Self::SharePointDesigner
                    | Self::Access
                    | Self::Project
            )
    }

    pub fn family(self) -> Option<DocKind> {
        match self {
            Self::Word | Self::WpsWriter => Some(DocKind::Word),
            Self::Excel | Self::WpsSheets => Some(DocKind::Excel),
            Self::PowerPoint | Self::WpsPresentation => Some(DocKind::PowerPoint),
            _ => None,
        }
    }
}

/// What a docked window actually is: program name, executable build, Office product,
/// license, update channel and bitness (§11.7 "吸附即识别版本").
///
/// Produced by the platform layer at the moment of docking (fast, < 50 ms); shown in
/// the dock bar and the document-info popover, and handed to the agent so it can
/// degrade gracefully when a version lacks a capability.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AppIdentity {
    pub app: AppKind,
    /// "Microsoft Word" / "WPS 文字" / "Microsoft Visio" …
    pub program: String,
    /// File version of the executable, e.g. "16.0.20326.20158".
    pub build: String,
    /// "Office 专业版 2021" / "Office LTSC 专业增强版 2024" / "Microsoft 365 企业应用版" / "WPS Office 2023" / "" when unknown
    pub product: String,
    /// "零售" / "批量" / "订阅" / ""
    pub license: String,
    /// Click-to-run update channel name when known ("当前通道" / "半年企业通道" …) else "".
    pub channel: String,
    /// 32 or 64.
    pub bitness: u8,
    /// Install technology: "click_to_run" / "msi" / "wps" / "unknown".
    pub install: String,
}

impl AppIdentity {
    /// One-line label for the dock bar; empty fields are skipped.
    ///
    /// Example: `"Word · Office 专业版 2021 · 16.0.20326.20158 · 64 位"`.
    pub fn short_label(&self) -> String {
        let short = match self.app {
            AppKind::Word => "Word",
            AppKind::Excel => "Excel",
            AppKind::PowerPoint => "PowerPoint",
            AppKind::Outlook => "Outlook",
            AppKind::WpsWriter => "WPS 文字",
            AppKind::WpsSheets => "WPS 表格",
            AppKind::WpsPresentation => "WPS 演示",
            AppKind::Visio => "Visio",
            AppKind::OneNote => "OneNote",
            AppKind::Publisher => "Publisher",
            AppKind::SharePointDesigner => "SharePoint Designer",
            AppKind::Access => "Access",
            AppKind::Project => "Project",
            AppKind::PdfViewer => "PDF",
            AppKind::Browser => "浏览器",
            AppKind::TextEditor => "文本编辑器",
            AppKind::ImageEditor => "图片编辑器",
            AppKind::Other => "其他",
        };
        let mut parts: Vec<&str> = vec![short];
        for p in [&self.product, &self.build] {
            if !p.is_empty() {
                parts.push(p.as_str());
            }
        }
        parts.push(if self.bitness == 64 { "64 位" } else { "32 位" });
        parts.join(" · ")
    }
}

/// Document family.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    Word,
    Excel,
    /// Written `power_point`; `powerpoint` (how the tool descriptions spell it) is read too.
    #[serde(alias = "powerpoint")]
    PowerPoint,
}

/// Rectangle in physical pixels (platform layer convention, §5.4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PhysRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl PhysRect {
    /// Right edge (exclusive).
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    /// Bottom edge (exclusive).
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
}

/// Portable description of a top-level window.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WindowRef {
    pub id: WindowId,
    pub pid: u32,
    pub app: AppKind,
    pub title: String,
    pub process: String,
    pub class: String,
}
