//! The map: every rule between the messages it listens to and the ones it
//! sends, in one picture. Read only; a click leads to the rule or the traffic.

use std::rc::Rc;

use gpui::{AnyElement, App, FontWeight, Hsla, SharedString, Window, canvas, div, prelude::*, px};
use toucanet::rules::{Do, EVERY, MessageRef, Rule, Value};

use crate::bench::{Bench, Channel};
use crate::rules::{curve, glows, unique};
use crate::theme::pal;
use crate::ui;

const NODE_W: f32 = 220.;
const NODE_H: f32 = 34.;
/// From one rule, or message, to the next.
const RULE_STEP: f32 = 58.;
const MESSAGE_STEP: f32 = 44.;
const TOP: f32 = 24.;
/// Where the three columns start: heard, rules, sent.
const COLUMNS: [f32; 3] = [20., 330., 640.];

struct Node {
    message: MessageRef,
    /// A mirror's far end stands for whatever comes through.
    mirrored: bool,
    y: f32,
    /// The rules it hangs on, to sit level with them.
    rules: Vec<usize>,
}

struct Edge {
    rule: usize,
    node: usize,
    stops: bool,
}

#[derive(Default)]
struct Layout {
    heard: Vec<Node>,
    sent: Vec<Node>,
    into: Vec<Edge>,
    out: Vec<Edge>,
}

fn rule_y(i: usize) -> f32 {
    TOP + i as f32 * RULE_STEP
}

/// Everything a rule listens to or reads.
fn inputs(rule: &Rule) -> Vec<MessageRef> {
    let conditions = rule.conditions().map(|c| MessageRef {
        channel: c.channel.clone(),
        message: c.message.clone(),
    });
    let values = rule.then.iter().flat_map(|a| &a.set);
    let values = values.filter_map(|(_, v)| match v {
        Value::From {
            channel, message, ..
        } => Some(MessageRef {
            channel: channel.clone(),
            message: message.clone(),
        }),
        Value::Fixed(_) => None,
    });
    let all = rule.on.iter().cloned().chain(conditions).chain(values);
    unique(all.filter(|m| !m.message.is_empty()))
}

fn layout(rules: &[&Rule]) -> Layout {
    fn node(nodes: &mut Vec<Node>, message: MessageRef, mirrored: bool, rule: usize) -> usize {
        let at = nodes
            .iter()
            .position(|n| !mirrored && !n.mirrored && n.message == message);
        let at = at.unwrap_or_else(|| {
            nodes.push(Node {
                message,
                mirrored,
                y: 0.,
                rules: Vec::new(),
            });
            nodes.len() - 1
        });
        nodes[at].rules.push(rule);
        at
    }
    let mut l = Layout::default();
    for (i, rule) in rules.iter().enumerate() {
        for message in inputs(rule) {
            let node = node(&mut l.heard, message, false, i);
            l.into.push(Edge {
                rule: i,
                node,
                stops: false,
            });
        }
        for act in &rule.then {
            let mirrored = act.what == Do::Mirror;
            if act.message.is_empty() && !mirrored {
                continue;
            }
            let message = MessageRef {
                channel: act.channel.clone(),
                message: act.message.clone(),
            };
            let node = node(&mut l.sent, message, mirrored, i);
            l.out.push(Edge {
                rule: i,
                node,
                stops: act.what == Do::Stop,
            });
        }
    }
    for nodes in [&mut l.heard, &mut l.sent] {
        let level =
            |n: &Node| n.rules.iter().map(|r| rule_y(*r)).sum::<f32>() / n.rules.len() as f32;
        let mut order: Vec<usize> = (0..nodes.len()).collect();
        order.sort_by(|a, b| level(&nodes[*a]).total_cmp(&level(&nodes[*b])));
        let mut free = TOP;
        for i in order {
            nodes[i].y = level(&nodes[i]).max(free);
            free = nodes[i].y + MESSAGE_STEP;
        }
    }
    l
}

type OnRule = Rc<dyn Fn(u16, &mut Window, &mut App)>;
type OnMessage = Rc<dyn Fn(u32, &str, &mut Window, &mut App)>;

pub fn view(bench: &Bench, on_rule: OnRule, on_message: OnMessage, cx: &App) -> AnyElement {
    let p = pal(cx);
    let listed: Vec<_> = bench
        .rules
        .iter()
        .filter(|r| bench.shows_rule(&r.rule))
        .collect();
    let rules: Vec<&Rule> = listed.iter().map(|r| &r.rule).collect();
    let l = layout(&rules);
    let color = |m: &MessageRef| bench.named(&m.channel).map_or(p.red, Channel::color);
    let wire = |nodes: &[Node], e: &Edge, incoming: bool| {
        let y = (nodes[e.node].y + NODE_H / 2., rule_y(e.rule) + NODE_H / 2.);
        let faint = if rules[e.rule].enabled { 0.8 } else { 0.25 };
        let color = color(&nodes[e.node].message).opacity(faint);
        let ends = if incoming {
            ((COLUMNS[0] + NODE_W, y.0), (COLUMNS[1], y.1))
        } else {
            ((COLUMNS[1] + NODE_W, y.1), (COLUMNS[2], y.0))
        };
        (ends, color, e.stops)
    };
    let wires: Vec<_> = l
        .into
        .iter()
        .map(|e| wire(&l.heard, e, true))
        .chain(l.out.iter().map(|e| wire(&l.sent, e, false)))
        .collect();
    let bottom = l.heard.iter().chain(&l.sent).map(|n| n.y);
    let height = bottom.fold(rule_y(rules.len()), f32::max) + MESSAGE_STEP + TOP;

    let boxed = |id: SharedString, x: f32, y: f32| {
        div()
            .id(id)
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(NODE_W))
            .h(px(NODE_H))
            .px_2p5()
            .flex()
            .items_center()
            .gap_2()
            .rounded(px(8.))
            .border_1()
            .border_color(p.line2)
            .bg(p.p2)
            .cursor_pointer()
            .hover(|d| d.bg(p.p3))
    };
    let several = bench.several();
    let message = |side: usize, i: usize, n: &Node| {
        let name = match &*n.message.message {
            _ if n.mirrored => "mirrored messages",
            EVERY => "every message",
            m => m,
        };
        let channel = bench.named(&n.message.channel);
        let (id, open) = (channel.map(|c| c.id), on_message.clone());
        let show = if n.mirrored || n.message.message == EVERY {
            String::new()
        } else {
            n.message.message.clone()
        };
        let label = div().flex_1().min_w_0().flex().gap_1p5();
        let label = label.when(several, |d| {
            let name = channel.map_or("removed", |c| &c.cfg.name);
            d.child(
                div()
                    .flex_none()
                    .max_w(px(80.))
                    .truncate()
                    .text_color(p.muted)
                    .child(name.to_string()),
            )
        });
        boxed(format!("map-{side}-{i}").into(), COLUMNS[side], n.y)
            .child(ui::dot(color(&n.message)).size(px(7.)))
            .child(label.child(div().min_w_0().truncate().child(name.to_string())))
            .on_click(move |_, window, cx| {
                if let Some(id) = id {
                    open(id, &show, window, cx);
                }
            })
    };
    let heard = l.heard.iter().enumerate().map(|(i, n)| message(0, i, n));
    let sent = l.sent.iter().enumerate().map(|(i, n)| message(2, i, n));
    let middle = listed.iter().enumerate().map(|(i, r)| {
        let (id, open) = (r.id, on_rule.clone());
        boxed(format!("map-rule-{id}").into(), COLUMNS[1], rule_y(i))
            .when(!r.rule.enabled, |d| d.opacity(0.5))
            .child(light(glows(&r.rule), p.green, p.p3))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(r.rule.name.clone()),
            )
            .on_click(move |_, window, cx| open(id, window, cx))
    });
    div()
        .relative()
        .w(px(COLUMNS[2] + NODE_W + COLUMNS[0]))
        .h(px(height))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, (), window, _| {
                    let at = |(x, y): (f32, f32)| bounds.origin + gpui::point(px(x), px(y));
                    for ((from, to), color, stops) in &wires {
                        curve(at(*from), at(*to), *color, *stops, window);
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .children(heard)
        .children(middle)
        .children(sent)
        .into_any_element()
}

/// A small light, on or off.
pub fn light(on: bool, color: Hsla, off: Hsla) -> gpui::Div {
    ui::dot(if on { color } else { off }).size(px(7.))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_share_a_box_and_never_overlap() {
        let text = r#"
            [[rule]]
            name = "a"
            on = [{ channel = "A", message = "M" }]
            then = [{ action = "send", channel = "B", message = "X" }]

            [[rule]]
            name = "b"
            on = [{ channel = "A", message = "M" }, { channel = "A", message = "N" }]
            then = [
              { action = "stop", channel = "B", message = "X" },
              { action = "mirror", channel = "B" },
              { action = "mirror", channel = "C" },
            ]
        "#;
        let rules = toucanet::rules::load::parse(text).unwrap();
        let l = layout(&rules.iter().collect::<Vec<_>>());
        assert_eq!(l.heard.len(), 2);
        assert_eq!(l.sent.len(), 3);
        assert_eq!((l.into.len(), l.out.len()), (3, 4));
        assert!(l.out[1].stops && l.out[1].node == l.out[0].node);
        for nodes in [&l.heard, &l.sent] {
            let mut ys: Vec<f32> = nodes.iter().map(|n| n.y).collect();
            ys.sort_by(f32::total_cmp);
            assert!(ys.windows(2).all(|w| w[1] - w[0] >= MESSAGE_STEP));
        }
    }
}
