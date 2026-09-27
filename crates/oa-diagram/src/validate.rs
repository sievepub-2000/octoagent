//! Rules a spec must meet before it is drawn. Every issue says where it is and how to fix it,
//! so the model can repair the spec in one more call.

use std::{collections::HashSet, fmt};

use serde::Serialize;

use crate::spec::{ChartSpec, ChartType, Diagram, GraphSpec, SequenceSpec};

pub const MAX_NODES: usize = 60;
pub const MAX_EDGES: usize = 120;
pub const MAX_GROUPS: usize = 12;
pub const MAX_PARTICIPANTS: usize = 12;
pub const MAX_MESSAGES: usize = 60;
pub const MAX_CATEGORIES: usize = 40;
pub const MAX_SERIES: usize = 8;
pub const MAX_PIE_SLICES: usize = 12;
pub const MAX_TITLE: usize = 80;
pub const MAX_LABEL: usize = 60;
pub const MAX_EDGE_LABEL: usize = 30;

/// One problem in a spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Issue {
    /// Where, e.g. `edges[3].to`.
    pub path: String,
    pub message: String,
    /// What to change.
    pub hint: String,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} (fix: {})", self.path, self.message, self.hint)
    }
}

#[derive(Default)]
struct Issues(Vec<Issue>);

impl Issues {
    fn add(&mut self, path: impl Into<String>, message: impl Into<String>, hint: impl Into<String>) {
        self.0.push(Issue {
            path: path.into(),
            message: message.into(),
            hint: hint.into(),
        });
    }

    fn text(&mut self, path: &str, value: &str, max: usize) {
        let len = value.chars().count();
        if value.trim().is_empty() {
            self.add(path, "is empty", "write a short text");
        } else if len > max {
            self.add(
                path,
                format!("is {len} characters long (max {max})"),
                "shorten it",
            );
        }
    }

    fn count(&mut self, path: &str, len: usize, min: usize, max: usize, what: &str) {
        if len < min {
            self.add(
                path,
                format!("has {len} {what} (min {min})"),
                format!("add {what}"),
            );
        } else if len > max {
            self.add(
                path,
                format!("has {len} {what} (max {max})"),
                "split it into several diagrams or merge minor items",
            );
        }
    }

    /// Checks ids are non-empty and unique; returns the valid set.
    fn ids<'a>(&mut self, list: &str, ids: impl Iterator<Item = &'a str>) -> HashSet<&'a str> {
        let mut seen = HashSet::new();
        for (i, id) in ids.enumerate() {
            if id.trim().is_empty() {
                self.add(format!("{list}[{i}].id"), "is empty", "give it a short unique id");
            } else if !seen.insert(id) {
                self.add(
                    format!("{list}[{i}].id"),
                    format!("duplicate id `{id}`"),
                    "make every id unique",
                );
            }
        }
        seen
    }

    fn reference(&mut self, path: String, id: &str, known: &HashSet<&str>, list: &str) {
        if !known.contains(id) {
            let mut sample: Vec<&str> = known.iter().copied().collect();
            sample.sort_unstable();
            sample.truncate(12);
            self.add(
                path,
                format!("refers to unknown {list} `{id}`"),
                format!("use one of: {}", sample.join(", ")),
            );
        }
    }
}

/// All problems in `diagram`; empty when it can be drawn.
#[must_use]
pub fn validate(diagram: &Diagram) -> Vec<Issue> {
    let mut issues = Issues::default();
    if let Some(title) = diagram.title() {
        issues.text("title", title, MAX_TITLE);
    }
    match diagram {
        Diagram::Graph(g) => graph(g, &mut issues),
        Diagram::Sequence(s) => sequence(s, &mut issues),
        Diagram::Chart(c) => chart(c, &mut issues),
    }
    issues.0
}

fn graph(g: &GraphSpec, issues: &mut Issues) {
    issues.count("nodes", g.nodes.len(), 1, MAX_NODES, "nodes");
    issues.count("edges", g.edges.len(), 0, MAX_EDGES, "edges");
    issues.count("groups", g.groups.len(), 0, MAX_GROUPS, "groups");
    let nodes = issues.ids("nodes", g.nodes.iter().map(|n| n.id.as_str()));
    let groups = issues.ids("groups", g.groups.iter().map(|x| x.id.as_str()));
    for (i, n) in g.nodes.iter().enumerate() {
        issues.text(&format!("nodes[{i}].label"), &n.label, MAX_LABEL);
        if let Some(group) = &n.group {
            issues.reference(format!("nodes[{i}].group"), group, &groups, "group");
        }
    }
    for (i, x) in g.groups.iter().enumerate() {
        issues.text(&format!("groups[{i}].label"), &x.label, MAX_LABEL);
        if !g.nodes.iter().any(|n| n.group.as_deref() == Some(&x.id)) {
            issues.add(
                format!("groups[{i}]"),
                "has no nodes",
                "set `group` on its nodes or remove the group",
            );
        }
    }
    let mut pairs = HashSet::new();
    for (i, e) in g.edges.iter().enumerate() {
        issues.reference(format!("edges[{i}].from"), &e.from, &nodes, "node");
        issues.reference(format!("edges[{i}].to"), &e.to, &nodes, "node");
        if e.from == e.to {
            issues.add(
                format!("edges[{i}]"),
                "connects a node to itself",
                "remove it or describe the loop in the label",
            );
        }
        if !pairs.insert((e.from.as_str(), e.to.as_str())) {
            issues.add(
                format!("edges[{i}]"),
                "repeats an earlier edge",
                "merge the two labels into one edge",
            );
        }
        if let Some(label) = &e.label {
            issues.text(&format!("edges[{i}].label"), label, MAX_EDGE_LABEL);
        }
    }
}

fn sequence(s: &SequenceSpec, issues: &mut Issues) {
    issues.count(
        "participants",
        s.participants.len(),
        2,
        MAX_PARTICIPANTS,
        "participants",
    );
    issues.count("messages", s.messages.len(), 1, MAX_MESSAGES, "messages");
    let known = issues.ids("participants", s.participants.iter().map(|p| p.id.as_str()));
    for (i, p) in s.participants.iter().enumerate() {
        issues.text(&format!("participants[{i}].label"), &p.label, MAX_LABEL);
    }
    for (i, m) in s.messages.iter().enumerate() {
        issues.reference(format!("messages[{i}].from"), &m.from, &known, "participant");
        issues.reference(format!("messages[{i}].to"), &m.to, &known, "participant");
        issues.text(&format!("messages[{i}].label"), &m.label, MAX_LABEL);
    }
}

fn chart(c: &ChartSpec, issues: &mut Issues) {
    let max_categories = if c.chart == ChartType::Pie {
        MAX_PIE_SLICES
    } else {
        MAX_CATEGORIES
    };
    issues.count("categories", c.categories.len(), 1, max_categories, "categories");
    issues.count("series", c.series.len(), 1, MAX_SERIES, "series");
    for (i, name) in c.categories.iter().enumerate() {
        issues.text(&format!("categories[{i}]"), name, MAX_LABEL);
    }
    if let Some(unit) = &c.unit {
        issues.text("unit", unit, 12);
    }
    for (i, s) in c.series.iter().enumerate() {
        issues.text(&format!("series[{i}].name"), &s.name, MAX_LABEL);
        if s.values.len() != c.categories.len() {
            issues.add(
                format!("series[{i}].values"),
                format!(
                    "has {} values but there are {} categories",
                    s.values.len(),
                    c.categories.len()
                ),
                "give exactly one value per category, in category order",
            );
        }
        if let Some(j) = s.values.iter().position(|v| !v.is_finite()) {
            issues.add(
                format!("series[{i}].values[{j}]"),
                "is not a finite number",
                "use a plain number",
            );
        }
    }
    if c.chart == ChartType::Pie {
        if c.series.len() > 1 {
            issues.add(
                "series",
                "a pie chart has more than one series",
                "use one series, or a bar chart",
            );
        }
        if let Some(s) = c.series.first() {
            if let Some(j) = s.values.iter().position(|v| *v < 0.0) {
                issues.add(
                    format!("series[0].values[{j}]"),
                    "is negative",
                    "pie slices must be ≥ 0; use a bar chart",
                );
            }
            if s.values.iter().all(|v| *v <= 0.0) {
                issues.add(
                    "series[0].values",
                    "sum to zero",
                    "give at least one positive value",
                );
            }
        }
    }
}
