//! OctoAgent domain layer: types shared by every other crate.
//!
//! This crate has no I/O and no platform code. Anything that crosses a crate
//! boundary (ids, commands, events, error codes, the settings model) lives here
//! so that services and the UI agree on one vocabulary.

pub mod bus;
pub mod error;
pub mod ids;
pub mod settings;

pub use error::{ErrorCode, OaError};
pub use ids::{DocKey, SessionId, StepId, TaskId, WindowId};

/// Office-like application a window or document belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AppKind {
    Word,
    Excel,
    PowerPoint,
    Visio,
    Outlook,
    WpsWriter,
    WpsSheets,
    WpsPresentation,
    PdfViewer,
    Browser,
    TextEditor,
    Other,
}

impl AppKind {
    /// True for applications driven through the Office object model.
    pub fn has_object_model(self) -> bool {
        matches!(
            self,
            Self::Word | Self::Excel | Self::PowerPoint | Self::Visio | Self::WpsWriter | Self::WpsSheets | Self::WpsPresentation
        )
    }

    /// Document family used to pick tools ("word" tools also serve WPS Writer).
    pub fn family(self) -> Option<DocKind> {
        match self {
            Self::Word | Self::WpsWriter => Some(DocKind::Word),
            Self::Excel | Self::WpsSheets => Some(DocKind::Excel),
            Self::PowerPoint | Self::WpsPresentation => Some(DocKind::PowerPoint),
            Self::Visio => Some(DocKind::Visio),
            _ => None,
        }
    }
}

/// Document family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    Word,
    Excel,
    PowerPoint,
    /// Microsoft Visio diagram (`.vsdx`).
    Visio,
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

#[cfg(test)]
mod visio_kind_tests {
    use super::{AppKind, DocKind};

    #[test]
    fn visio_has_an_object_model_and_a_family() {
        assert!(AppKind::Visio.has_object_model());
        assert_eq!(AppKind::Visio.family(), Some(DocKind::Visio));
    }

    #[test]
    fn the_new_variants_serialize_as_snake_case() {
        assert_eq!(serde_json::to_string(&AppKind::Visio).expect("ser"), "\"visio\"");
        assert_eq!(serde_json::to_string(&DocKind::Visio).expect("ser"), "\"visio\"");
        assert_eq!(serde_json::from_str::<AppKind>("\"visio\"").expect("de"), AppKind::Visio);
        assert_eq!(serde_json::from_str::<DocKind>("\"visio\"").expect("de"), DocKind::Visio);
    }

    #[test]
    fn the_other_families_are_untouched() {
        assert_eq!(AppKind::Word.family(), Some(DocKind::Word));
        assert_eq!(AppKind::Excel.family(), Some(DocKind::Excel));
        assert_eq!(AppKind::PowerPoint.family(), Some(DocKind::PowerPoint));
        assert_eq!(AppKind::Browser.family(), None);
        assert!(!AppKind::Browser.has_object_model());
    }
}
