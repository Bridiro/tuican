//! Reaction rules as a graph: condition nodes wire into a rule's ALL or ANY
//! input, the rule wires out to action nodes.
//!
//! A condition or action used by several rules is one node with several
//! wires, so shared logic is visible. On top of the wires the user draws,
//! [`Graph::chains`] finds the reactions the engine itself makes: an action
//! that sets a signal we send feeds every `tx:` condition on that signal.
//!
//! The graph is only an editing form. Saving turns it back into a plain list
//! of rules ([`Graph::to_rules`]) and the TOML file stays the source of truth.

use std::collections::HashMap;

use toucanet::rules::{Act, Condition, Rule, Source};

pub type NodeId = u32;

pub const NODE_W: f32 = 240.0;
pub const COND_H: f32 = 66.0;
pub const RULE_H: f32 = 100.0;
pub const ACT_H: f32 = 60.0;
/// Where a rule's ALL and ANY inputs sit, as a share of its height.
pub const ALL_AT: f32 = 0.36;
pub const ANY_AT: f32 = 0.74;
const COLUMN: f32 = NODE_W + 60.0;
const GAP: f32 = 22.0;

#[derive(Clone, Debug)]
pub enum Kind {
    Rule { name: String, enabled: bool },
    Cond(Condition),
    Act(Act),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub id: NodeId,
    pub kind: Kind,
    pub x: f32,
    pub y: f32,
}

impl Node {
    pub fn height(&self) -> f32 {
        match self.kind {
            Kind::Rule { .. } => RULE_H,
            Kind::Cond(_) => COND_H,
            Kind::Act(_) => ACT_H,
        }
    }

    /// Where wires leave this node, if they can.
    pub fn out_port(&self) -> Option<(f32, f32)> {
        match self.kind {
            Kind::Act(_) => None,
            _ => Some((self.x + NODE_W, self.y + self.height() / 2.0)),
        }
    }

    /// Where a wire of this kind enters this node, if it can.
    pub fn in_port(&self, port: Port) -> Option<(f32, f32)> {
        match (&self.kind, port) {
            (Kind::Rule { .. }, Port::All) => Some((self.x, self.y + RULE_H * ALL_AT)),
            (Kind::Rule { .. }, Port::Any) => Some((self.x, self.y + RULE_H * ANY_AT)),
            (Kind::Act(_), Port::Then) => Some((self.x, self.y + ACT_H / 2.0)),
            _ => None,
        }
    }
}

/// Which input a wire lands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Port {
    /// Condition → rule: every one must hold.
    All,
    /// Condition → rule: at least one must hold.
    Any,
    /// Rule → action.
    Then,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub from: NodeId,
    pub to: NodeId,
    pub port: Port,
}

#[derive(Clone, Debug, Default)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    next: NodeId,
}

impl Graph {
    /// Build the graph for a rule set, sharing identical conditions and
    /// actions, and lay it out.
    pub fn from_rules(rules: &[Rule]) -> Self {
        let mut g = Self::default();
        let mut conds: HashMap<String, NodeId> = HashMap::new();
        let mut acts: HashMap<String, NodeId> = HashMap::new();
        for rule in rules {
            let r = g.add(
                Kind::Rule {
                    name: rule.name.clone(),
                    enabled: rule.enabled,
                },
                0.0,
                0.0,
            );
            for (list, port) in [(&rule.all, Port::All), (&rule.any, Port::Any)] {
                for c in list {
                    let id = *conds
                        .entry(cond_key(c))
                        .or_insert_with(|| g.add(Kind::Cond(clean(c)), 0.0, 0.0));
                    g.edges.push(Edge {
                        from: id,
                        to: r,
                        port,
                    });
                }
            }
            for a in &rule.then {
                let id = *acts
                    .entry(a.describe())
                    .or_insert_with(|| g.add(Kind::Act(a.clone()), 0.0, 0.0));
                g.edges.push(Edge {
                    from: r,
                    to: id,
                    port: Port::Then,
                });
            }
        }
        g.layout();
        g
    }

    /// The rules this graph describes, top to bottom. Conditions and actions
    /// keep their on-screen order too, so the file reads like the picture.
    pub fn to_rules(&self) -> Vec<Rule> {
        let mut rules: Vec<&Node> = self
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, Kind::Rule { .. }))
            .collect();
        rules.sort_by(|a, b| a.y.total_cmp(&b.y));
        rules
            .into_iter()
            .map(|node| {
                let Kind::Rule { name, enabled } = &node.kind else {
                    unreachable!("filtered to rules")
                };
                let mut rule = Rule::new(name.clone());
                rule.enabled = *enabled;
                rule.all = self.conditions(node.id, Port::All);
                rule.any = self.conditions(node.id, Port::Any);
                rule.then = self
                    .sorted(
                        self.edges
                            .iter()
                            .filter(|e| e.from == node.id)
                            .map(|e| e.to),
                    )
                    .into_iter()
                    .filter_map(|n| match &n.kind {
                        Kind::Act(a) => Some(a.clone()),
                        _ => None,
                    })
                    .collect();
                rule
            })
            .collect()
    }

    fn conditions(&self, rule: NodeId, port: Port) -> Vec<Condition> {
        self.sorted(
            self.edges
                .iter()
                .filter(|e| e.to == rule && e.port == port)
                .map(|e| e.from),
        )
        .into_iter()
        .filter_map(|n| match &n.kind {
            Kind::Cond(c) => Some(c.clone()),
            _ => None,
        })
        .collect()
    }

    fn sorted(&self, ids: impl Iterator<Item = NodeId>) -> Vec<&Node> {
        let mut nodes: Vec<&Node> = ids.filter_map(|id| self.node(id)).collect();
        nodes.sort_by(|a, b| a.y.total_cmp(&b.y));
        nodes
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    pub fn add(&mut self, kind: Kind, x: f32, y: f32) -> NodeId {
        let id = self.next;
        self.next += 1;
        self.nodes.push(Node { id, kind, x, y });
        id
    }

    pub fn remove(&mut self, id: NodeId) {
        self.nodes.retain(|n| n.id != id);
        self.edges.retain(|e| e.from != id && e.to != id);
    }

    /// Wire `from`'s output into `to`. The port follows from the kinds, except
    /// condition → rule, where the caller says ALL or ANY. Re-wiring a
    /// condition to the other input of the same rule moves the wire.
    pub fn connect(&mut self, from: NodeId, to: NodeId, port: Port) -> Result<(), &'static str> {
        let (Some(a), Some(b)) = (self.node(from), self.node(to)) else {
            return Err("no such node");
        };
        match (&a.kind, &b.kind, port) {
            (Kind::Cond(_), Kind::Rule { .. }, Port::All | Port::Any) => {}
            (Kind::Rule { .. }, Kind::Act(_), Port::Then) => {}
            (Kind::Cond(_), _, _) => return Err("a condition wires into a rule's ALL or ANY"),
            (Kind::Rule { .. }, _, _) => return Err("a rule wires out to an action"),
            (Kind::Act(_), _, _) => return Err("an action is where a wire ends"),
        }
        self.edges.retain(|e| !(e.from == from && e.to == to));
        self.edges.push(Edge { from, to, port });
        Ok(())
    }

    pub fn disconnect(&mut self, edge: Edge) {
        self.edges.retain(|e| *e != edge);
    }

    /// Implicit wires: an action setting `M.s` → every `tx:` condition on
    /// `M.s`. That is how one rule triggers another.
    pub fn chains(&self) -> Vec<(NodeId, NodeId)> {
        let mut out = Vec::new();
        for a in &self.nodes {
            let Kind::Act(Act::Set {
                message, signal, ..
            }) = &a.kind
            else {
                continue;
            };
            for c in &self.nodes {
                if let Kind::Cond(cond) = &c.kind
                    && cond.source == Source::Tx
                    && &cond.message == message
                    && &cond.signal == signal
                {
                    out.push((a.id, c.id));
                }
            }
        }
        out
    }

    /// What would be lost or rejected on save.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut names: HashMap<&str, usize> = HashMap::new();
        for n in &self.nodes {
            let wired = self.edges.iter().any(|e| e.from == n.id || e.to == n.id);
            match &n.kind {
                Kind::Rule { name, .. } => {
                    if name.trim().is_empty() {
                        out.push("a rule has no name".into());
                    }
                    *names.entry(name.as_str()).or_default() += 1;
                    if !self.edges.iter().any(|e| e.to == n.id) {
                        out.push(format!("rule {name} has no condition"));
                    }
                    if !self.edges.iter().any(|e| e.from == n.id) {
                        out.push(format!("rule {name} has no action"));
                    }
                }
                Kind::Cond(c) if !wired => {
                    out.push(format!("condition {} is not wired to a rule", c.describe()))
                }
                Kind::Act(a) if !wired => {
                    out.push(format!("action {} is not wired to a rule", a.describe()))
                }
                _ => {}
            }
        }
        for (name, count) in names {
            if count > 1 {
                out.push(format!("{count} rules are named {name}"));
            }
        }
        out.sort();
        out
    }

    /// Conditions on the left, rules in the middle, actions on the right; each
    /// rule beside its inputs. Nodes nothing is wired to go underneath.
    pub fn layout(&mut self) {
        let mut placed: HashMap<NodeId, (f32, f32)> = HashMap::new();
        let mut y = 0.0f32;
        let rules: Vec<NodeId> = self
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, Kind::Rule { .. }))
            .map(|n| n.id)
            .collect();
        for r in rules {
            let inputs: Vec<NodeId> = self
                .edges
                .iter()
                .filter(|e| e.to == r)
                .map(|e| e.from)
                .collect();
            let outputs: Vec<NodeId> = self
                .edges
                .iter()
                .filter(|e| e.from == r)
                .map(|e| e.to)
                .collect();
            let top = y;
            let mut left = top;
            for id in inputs {
                if let std::collections::hash_map::Entry::Vacant(e) = placed.entry(id) {
                    e.insert((0.0, left));
                    left += COND_H + GAP;
                }
            }
            let mut right = top;
            for id in outputs {
                if let std::collections::hash_map::Entry::Vacant(e) = placed.entry(id) {
                    e.insert((2.0 * COLUMN, right));
                    right += ACT_H + GAP;
                }
            }
            let column = (left - top).max(right - top).max(RULE_H + GAP);
            placed.insert(r, (COLUMN, top + (column - GAP - RULE_H).max(0.0) / 2.0));
            y = top + column + GAP;
        }
        let mut x = 0.0;
        for n in &mut self.nodes {
            let (nx, ny) = placed.get(&n.id).copied().unwrap_or_else(|| {
                let at = (x, y);
                x += COLUMN;
                at
            });
            n.x = nx;
            n.y = ny;
        }
    }

    /// The lowest free spot, for a node the user just added.
    pub fn free_spot(&self, column: usize) -> (f32, f32) {
        let x = column as f32 * COLUMN;
        let y = self
            .nodes
            .iter()
            .filter(|n| (n.x - x).abs() < NODE_W)
            .map(|n| n.y + n.height() + GAP)
            .fold(0.0, f32::max);
        (x, y)
    }
}

/// Conditions are shared by what they test, not by their edge-detection
/// state.
fn cond_key(c: &Condition) -> String {
    c.describe()
}

fn clean(c: &Condition) -> Condition {
    Condition {
        seen: None,
        ..c.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use toucanet::rules::Op;

    fn cond(message: &str, signal: &str, value: f64, source: Source) -> Condition {
        Condition {
            source,
            message: message.into(),
            signal: signal.into(),
            op: Op::Eq,
            value,
            seen: None,
        }
    }

    fn sample() -> Vec<Rule> {
        let shared = cond("Status", "state", 2.0, Source::Rx);
        let mut a = Rule::new("arm");
        a.all = vec![shared.clone(), cond("Status", "ready", 1.0, Source::Rx)];
        a.then = vec![Act::Set {
            message: "Cmd".into(),
            signal: "enable".into(),
            value: 1.0,
        }];
        let mut b = Rule::new("go");
        b.all = vec![cond("Cmd", "enable", 1.0, Source::Tx)];
        b.any = vec![shared];
        b.enabled = false;
        b.then = vec![Act::Cyclic {
            message: "Cmd".into(),
            period_ms: 20.0,
        }];
        vec![a, b]
    }

    fn summaries(rules: &[Rule]) -> Vec<(String, bool, String)> {
        rules
            .iter()
            .map(|r| (r.name.clone(), r.enabled, r.summary()))
            .collect()
    }

    #[test]
    fn rules_survive_a_trip_through_the_graph() {
        let rules = sample();
        let g = Graph::from_rules(&rules);
        assert_eq!(summaries(&g.to_rules()), summaries(&rules));
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    #[test]
    fn a_condition_used_twice_is_one_node() {
        let g = Graph::from_rules(&sample());
        let conds = g
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, Kind::Cond(_)))
            .count();
        assert_eq!(conds, 3);
    }

    #[test]
    fn setting_a_sent_signal_chains_into_tx_conditions() {
        let g = Graph::from_rules(&sample());
        let chains = g.chains();
        assert_eq!(chains.len(), 1);
        let (act, cond) = chains[0];
        assert!(matches!(
            g.node(act).unwrap().kind,
            Kind::Act(Act::Set { .. })
        ));
        assert!(matches!(&g.node(cond).unwrap().kind, Kind::Cond(c) if c.source == Source::Tx));
    }

    #[test]
    fn wires_only_go_where_the_engine_can_follow() {
        let mut g = Graph::default();
        let c = g.add(Kind::Cond(cond("M", "s", 1.0, Source::Rx)), 0.0, 0.0);
        let r = g.add(
            Kind::Rule {
                name: "r".into(),
                enabled: true,
            },
            0.0,
            0.0,
        );
        let a = g.add(
            Kind::Act(Act::Send {
                message: "M".into(),
            }),
            0.0,
            0.0,
        );
        assert!(g.connect(c, a, Port::Then).is_err());
        assert!(g.connect(a, r, Port::All).is_err());
        assert!(g.connect(r, c, Port::Then).is_err());
        g.connect(c, r, Port::All).unwrap();
        // Moving the wire to ANY replaces it rather than adding a second one.
        g.connect(c, r, Port::Any).unwrap();
        g.connect(r, a, Port::Then).unwrap();
        assert_eq!(g.edges.len(), 2);
        let rules = g.to_rules();
        assert!(rules[0].all.is_empty());
        assert_eq!(rules[0].any.len(), 1);
        assert_eq!(rules[0].then.len(), 1);
    }

    #[test]
    fn loose_ends_are_reported_before_saving() {
        let mut g = Graph::from_rules(&sample());
        g.add(
            Kind::Act(Act::Stop {
                message: "Cmd".into(),
            }),
            0.0,
            0.0,
        );
        let problems = g.problems();
        assert_eq!(problems, vec!["action stop Cmd is not wired to a rule"]);
    }

    #[test]
    fn layout_keeps_nodes_apart() {
        let g = Graph::from_rules(&sample());
        for a in &g.nodes {
            for b in &g.nodes {
                if a.id < b.id {
                    let overlap_x = (a.x - b.x).abs() < NODE_W;
                    let overlap_y = a.y < b.y + b.height() && b.y < a.y + a.height();
                    assert!(!(overlap_x && overlap_y), "{a:?} overlaps {b:?}");
                }
            }
        }
    }
}
