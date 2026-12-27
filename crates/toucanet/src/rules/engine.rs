//! Running rules on one or more channels: which ones fire, and doing what they
//! say through each channel's [`Session`].

use std::time::Instant;

use super::{Act, Do, EVERY, MAX_PASSES, Read, Rule, RuleSet, Source, Value, period};
use crate::bus::command::Command;
use crate::bus::event::Event;
use crate::dbc::{codec, mux};
use crate::session::{Link, Session};
use crate::transport::{Frame, Payload};

/// A channel as the engine sees it. The first one answers to a blank name too.
pub struct Net<'a> {
    pub name: &'a str,
    pub session: &'a mut Session,
}

/// Run every rule against how the channels stand now. `arrived` is the frame
/// that was just recorded, and the channel it came from; without one only the
/// rules waiting for a value are looked at.
///
/// Repeats until nothing new fires, so a rule that reacts to a signal another
/// rule just set runs at once rather than a frame later. Returns what was done,
/// by channel, for whoever shows it.
pub fn run(
    set: &mut RuleSet,
    nets: &mut [Net],
    arrived: Option<(usize, &Frame)>,
) -> Vec<(usize, Event)> {
    let mut out = Vec::new();
    // Nothing may join a bus while a board on it is being flashed.
    if set.is_empty() || nets.iter().any(|n| n.session.flashing()) {
        return out;
    }
    let name = arrived.map(|(n, frame)| {
        let row = nets[n].session.rx.get(crate::canid::key(frame.id));
        (n, row.map(|r| r.name.clone()).unwrap_or_default())
    });

    if let Some((from, message)) = &name {
        for i in 0..set.rules.len() {
            let rule = &mut set.rules[i];
            let starts = rule.enabled
                && rule.on.iter().any(|m| {
                    (m.message == EVERY || m.message == *message)
                        && index(nets, &m.channel) == Some(*from)
                });
            if starts && rule.conditions_hold(&reader(nets)) {
                rule.fire();
                apply(&set.rules[i], nets, arrived, &mut out);
            }
        }
    }

    for n in 0..MAX_PASSES {
        // Only what mentions the frame can have changed because of it.
        let watches = |rule: &Rule| match &name {
            Some((from, message)) if n == 0 => rule.conditions().any(|c| {
                c.source == Source::Tx
                    || (c.message == *message && index(nets, &c.channel) == Some(*from))
            }),
            _ => true,
        };
        let fired = set.pass(&reader(nets), &watches);
        if fired.is_empty() {
            set.looped = false;
            return out;
        }
        for i in fired {
            apply(&set.rules[i], nets, None, &mut out);
        }
    }
    // A cycle in the graph. Say so once rather than spin forever.
    if !set.looped {
        let e = format!("rules did not settle after {MAX_PASSES} passes; check for a loop");
        if let Some(net) = nets.first_mut() {
            net.session.last_error = Some(e.clone());
        }
        out.push((0, Event::BusError(e)));
    }
    set.looped = true;
    out
}

fn index(nets: &[Net], channel: &str) -> Option<usize> {
    if channel.is_empty() {
        return (!nets.is_empty()).then_some(0);
    }
    nets.iter().position(|n| n.name == channel)
}

fn reader<'a>(nets: &'a [Net]) -> Box<Read<'a>> {
    Box::new(|source, channel, message, signal| {
        nets[index(nets, channel)?]
            .session
            .reading(source, message, signal)
    })
}

fn apply(
    rule: &Rule,
    nets: &mut [Net],
    arrived: Option<(usize, &Frame)>,
    out: &mut Vec<(usize, Event)>,
) {
    for act in &rule.then {
        let Some(n) = index(nets, &act.channel) else {
            continue;
        };
        // Worked out before anything changes. A signal whose source has never
        // been received stays as last set.
        let set: Vec<(&str, f64, bool)> = {
            let read = reader(nets);
            act.set
                .iter()
                .filter_map(|(s, v)| Some((&**s, v.now(&read)?, matches!(v, Value::Fixed(_)))))
                .collect()
        };
        let done = match act.what {
            Do::Mirror => arrived.is_some_and(|(from, frame)| {
                let frame = changed(frame, nets[from].session, &set);
                send(nets[n].session, frame, n, out)
            }),
            _ => act_on(nets[n].session, act, &set, n, out),
        };
        if done {
            nets[n].session.status = format!("{}: {}", rule.name, act.describe());
        }
    }
}

fn act_on(
    s: &mut Session,
    act: &Act,
    set: &[(&str, f64, bool)],
    n: usize,
    out: &mut Vec<(usize, Event)>,
) -> bool {
    let name = &act.message;
    let set: Vec<(&str, f64)> = set
        .iter()
        .map(|&(signal, v, typed)| (signal, fit(s, name, signal, v, typed)))
        .collect();
    match act.what {
        Do::Send => {
            let Some(msg) = s.message(name).cloned() else {
                return false;
            };
            let mut values = s.values_of(name);
            values.extend(set.iter().map(|(k, v)| (k.to_string(), *v)));
            match codec::encode(&msg, &values) {
                Ok(data) => send(s, Frame::new(msg.id, Payload::new(&data)), n, out),
                Err(e) => {
                    s.status = format!("cannot encode {name}: {e}");
                    false
                }
            }
        }
        Do::Stop => {
            let stopped = s.stop_cyclic(name);
            if stopped {
                out.push((n, Event::cyclic(name, None)));
            }
            stopped
        }
        Do::Set | Do::Cyclic(_) => {
            for (signal, value) in set {
                if s.values.get(name).and_then(|m| m.get(signal)) == Some(&value) {
                    continue;
                }
                s.set_signal(name, signal, value);
                out.push((
                    n,
                    Event::Value {
                        message: name.clone(),
                        signal: signal.to_string(),
                        value,
                    },
                ));
            }
            let Do::Cyclic(ms) = act.what else {
                return true;
            };
            let Some(every) = period(ms) else {
                return false;
            };
            // Already going at this rate: the new values are in it, and
            // starting it again would send one more each time.
            if s.cyclic.get(name).is_some_and(|c| c.period == every) {
                return true;
            }
            let started = s.start_cyclic(name, every);
            if started {
                out.push((n, Event::cyclic(name, s.cyclic.get(name))));
            }
            started
        }
        Do::Mirror => false,
    }
}

fn send(s: &mut Session, frame: Frame, n: usize, out: &mut Vec<(usize, Event)>) -> bool {
    if s.link != Link::Up {
        s.status = "not connected".into();
        return false;
    }
    s.send(Command::Forward(frame));
    out.push((n, Event::Sent(frame, Instant::now())));
    true
}

/// The frame with some of its signals changed, the rest bit for bit.
fn changed(frame: &Frame, from: &Session, set: &[(&str, f64, bool)]) -> Frame {
    let mut frame = *frame;
    if let Some(msg) = from.db.by_id(frame.id).filter(|_| !set.is_empty()) {
        let mut data = frame.data.to_vec();
        for &(signal, value, typed) in set {
            if let Some(sig) = msg.signals.iter().find(|s| s.name == signal) {
                codec::patch(sig, &mut data, fit(from, &msg.name, signal, value, typed));
            }
        }
        frame.data = Payload::new(&data);
    }
    frame
}

/// Keep a value within what the signal can hold; one worked out from another
/// signal also within what the DBC says it should be.
fn fit(s: &Session, message: &str, signal: &str, value: f64, typed: bool) -> f64 {
    let sig = s
        .message(message)
        .and_then(|m| m.signals.iter().find(|s| s.name == signal));
    let Some(sig) = sig else {
        return value;
    };
    let (lo, hi) = if typed {
        mux::representable_range(sig)
    } else {
        mux::effective_range(sig)
    };
    if value.is_nan() {
        lo
    } else {
        value.clamp(lo, hi)
    }
}
