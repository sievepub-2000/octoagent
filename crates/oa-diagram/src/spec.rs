//! The diagram spec the model writes. Field docs become the JSON Schema descriptions it sees.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One diagram. `kind` picks the layout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Diagram {
    /// Boxes and arrows: flowcharts, architecture, data flow. Laid out automatically in layers.
    Graph(GraphSpec),
    /// Participants and the messages between them, top to bottom.
    Sequence(SequenceSpec),
    /// Bar, line or pie chart of numbers.
    Chart(ChartSpec),
}

impl Diagram {
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        match self {
            Self::Graph(g) => g.title.as_deref(),
            Self::Sequence(s) => s.title.as_deref(),
            Self::Chart(c) => c.title.as_deref(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Layers from top to bottom (default).
    #[default]
    Down,
    /// Layers from left to right.
    Right,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphSpec {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub direction: Direction,
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub edges: Vec<Edge>,
    /// Optional boxes drawn around related nodes (e.g. "backend", "database layer").
    #[serde(default)]
    pub groups: Vec<Group>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    /// Process, service, component (default).
    #[default]
    Box,
    /// Start / end, user-facing step.
    Round,
    /// Decision.
    Diamond,
    /// Database, storage.
    Cylinder,
    /// External actor or system.
    Ellipse,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Node {
    /// Short unique id used by edges, e.g. "api".
    pub id: String,
    /// Text shown in the node (at most 60 characters; wraps automatically).
    pub label: String,
    #[serde(default)]
    pub shape: Shape,
    /// Id of the group this node belongs to.
    #[serde(default)]
    pub group: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LineStyle {
    #[default]
    Solid,
    /// Optional, asynchronous or weak relation.
    Dashed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub from: String,
    pub to: String,
    /// Short text on the arrow (at most 30 characters).
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub style: LineStyle,
    /// Arrowheads at both ends.
    #[serde(default)]
    pub both_ways: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SequenceSpec {
    #[serde(default)]
    pub title: Option<String>,
    /// Left to right.
    pub participants: Vec<Participant>,
    /// Top to bottom.
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Participant {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageStyle {
    /// Request (solid line, filled arrow). Default.
    #[default]
    Call,
    /// Response (dashed line).
    Reply,
    /// Fire-and-forget (solid line, open arrow).
    Async,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub from: String,
    /// May equal `from` for a self-call.
    pub to: String,
    /// At most 60 characters.
    pub label: String,
    #[serde(default)]
    pub style: MessageStyle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChartType {
    Bar,
    Line,
    /// Exactly one series of non-negative values.
    Pie,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChartSpec {
    #[serde(default)]
    pub title: Option<String>,
    pub chart: ChartType,
    /// X-axis categories (bar / line) or slice names (pie).
    pub categories: Vec<String>,
    /// Each series has one value per category.
    pub series: Vec<Series>,
    /// Unit shown on the value axis, e.g. "万元" or "%".
    #[serde(default)]
    pub unit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Series {
    pub name: String,
    pub values: Vec<f64>,
}
