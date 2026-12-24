//! Rules next to the bus threads: every frame is answered as it arrives,
//! without waiting for a front end to draw. The app keeps one for the channels
//! it has, and a telecan server one for each app whose channels it serves.
//!
//! A host mirrors each channel in a [`Session`] of its own, so it knows what
//! was received and what is being sent, and tells the front end what its rules
//! did with the same [`Event`]s a bus uses.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};

use super::engine::{self, Net};
use super::{Rule, RuleSet, TxValues};
use crate::bus::command::Command;
use crate::bus::event::Event;
use crate::dbc::Database;
use crate::session::{FlashRun, Session};
use crate::transport::{Frame, TransportSpec};

/// How often a rule that keeps firing is reported.
const TELL_EVERY: Duration = Duration::from_millis(50);
/// How long a loopback may take to hand a frame back, and how many can be out.
const ECHO_TIME: Duration = Duration::from_millis(500);
const MAX_ECHOES: usize = 1024;

struct Channel {
    id: u32,
    name: String,
    session: Session,
    events: Sender<Event>,
    /// What rules sent on a loopback, which comes straight back: without this
    /// two loopbacks mirrored onto each other would never stop.
    echoes: VecDeque<(Instant, Frame)>,
}

#[derive(Default)]
pub struct Host {
    channels: Vec<Channel>,
    set: RuleSet,
    /// What the front end calls each rule, and the last count it was told.
    told: Vec<(u16, u64, Option<Instant>)>,
    /// The newest set taken from a server's clients; an older one that was
    /// overtaken on the way is ignored.
    rev: u32,
}

/// A host the bus threads share.
#[derive(Clone, Default)]
pub struct Shared(Arc<Mutex<Host>>);

impl Shared {
    pub fn lock(&self) -> MutexGuard<'_, Host> {
        lock(&self.0)
    }

    pub fn downgrade(&self) -> Weak<Mutex<Host>> {
        Arc::downgrade(&self.0)
    }

    pub fn upgrade(host: &Weak<Mutex<Host>>) -> Option<Self> {
        host.upgrade().map(Self)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One channel's place in a host. The channel can move to another host, and
/// everyone holding the seat follows it there.
#[derive(Clone)]
pub struct Seat {
    id: u32,
    host: Arc<Mutex<Shared>>,
}

/// A bus thread and the rules answering it.
pub struct Hosted {
    pub seat: Seat,
    /// To the bus thread. Pass each command to [`Seat::on_command`] first.
    pub commands: Sender<Command>,
    pub events: Receiver<Event>,
    pub bus: JoinHandle<()>,
}

impl Seat {
    /// Start a bus thread whose frames the rules of `host` answer.
    pub fn spawn(host: &Shared, id: u32) -> Hosted {
        let (commands, bus_commands) = unbounded();
        let (bus_events, seen) = unbounded::<Event>();
        let (tell, events) = unbounded();
        let bus = crate::bus::spawn(bus_commands, bus_events);
        host.lock().join(id, commands.clone(), tell.clone());
        let seat = Self {
            id,
            host: Arc::new(Mutex::new(host.clone())),
        };
        let here = seat.clone();
        std::thread::Builder::new()
            .name("can-rules".into())
            .spawn(move || {
                for event in seen {
                    if tell.send(event.clone()).is_err() {
                        return;
                    }
                    here.with(|h, id| h.on_event(id, event));
                }
            })
            .expect("spawn rules thread");
        Hosted {
            seat,
            commands,
            events,
            bus,
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Host, u32) -> T) -> T {
        // Held throughout, so nothing gets lost to a move half way.
        let host = lock(&self.host);
        let mut host = host.lock();
        f(&mut host, self.id)
    }

    /// The front end is about to send this: keep up with what goes out.
    pub fn on_command(&self, cmd: &Command) {
        self.with(|h, id| h.on_command(id, cmd));
    }

    pub fn leave(&self) {
        self.with(|h, id| h.channels.retain(|c| c.id != id));
    }

    /// Take the channel to another host, with everything known about it.
    pub fn move_to(&self, to: &Shared) {
        let mut host = lock(&self.host);
        if Arc::ptr_eq(&host.0, &to.0) {
            return;
        }
        let channel = {
            let mut from = host.lock();
            let at = from.channels.iter().position(|c| c.id == self.id);
            at.map(|i| from.channels.remove(i))
        };
        to.lock().channels.extend(channel);
        *host = to.clone();
    }

    pub fn rename(&self, name: &str) {
        self.with(|h, id| {
            if let Some(c) = h.channels.iter_mut().find(|c| c.id == id) {
                c.name = name.to_string();
            }
        });
    }
}

impl Host {
    /// `commands` reaches the channel's bus thread, `events` the front end.
    fn join(&mut self, id: u32, commands: Sender<Command>, events: Sender<Event>) {
        self.channels.push(Channel {
            id,
            name: String::new(),
            session: Session::new(commands),
            events,
            echoes: VecDeque::new(),
        });
    }

    /// What a channel is called and how its frames read. `values` are the
    /// signals we send, as they stand.
    pub fn describe(&mut self, id: u32, name: &str, db: &Arc<Database>, values: &TxValues) {
        let Some(c) = self.channels.iter_mut().find(|c| c.id == id) else {
            return;
        };
        c.name = name.to_string();
        let s = &mut c.session;
        if !Arc::ptr_eq(&s.db, db) {
            s.values.clear();
            s.set_db(db.clone());
        }
        // What is already known came in one by one and is newer.
        for (message, v) in values {
            s.values.entry(message.clone()).or_insert_with(|| v.clone());
        }
    }

    /// The channels in the order rules see them; the first is the default one.
    pub fn arrange(&mut self, ids: &[u32]) {
        self.channels
            .sort_by_key(|c| ids.iter().position(|i| *i == c.id).unwrap_or(usize::MAX));
    }

    /// Run these rules from now on, each with the number its events carry.
    pub fn set_rules(&mut self, rules: Vec<(u16, Rule)>) {
        let (ids, rules): (Vec<u16>, Vec<Rule>) = rules.into_iter().unzip();
        let old = std::mem::replace(&mut self.set.rules, rules);
        self.set.keep_state(&old);
        self.told = ids
            .into_iter()
            .zip(&self.set.rules)
            .map(|(id, r)| (id, r.fired, None))
            .collect();
        self.react(None);
    }

    /// Take a set that crossed a network, unless a newer one is already here.
    pub fn take(&mut self, doc: super::ship::Doc) {
        if doc.rev < self.rev {
            return;
        }
        self.rev = doc.rev;
        // Connections join in any order; the rules' own order is the sender's.
        let place = |c: &Channel| doc.networks.iter().position(|(n, ..)| *n == c.name);
        self.channels
            .sort_by_key(|c| place(c).unwrap_or(usize::MAX));
        for (name, db, values) in &doc.networks {
            if let Some(id) = self.channels.iter().find(|c| c.name == *name).map(|c| c.id) {
                self.describe(id, name, db, values);
            }
        }
        self.set_rules(doc.rules);
    }

    fn on_command(&mut self, id: u32, cmd: &Command) {
        let Some(c) = self.channels.iter_mut().find(|c| c.id == id) else {
            return;
        };
        match cmd {
            Command::Value {
                message,
                signal,
                value,
            } => {
                if c.session.message(message).is_none() {
                    return; // no rule here uses it
                }
                c.session.values_for(message).insert(signal.clone(), *value);
                self.react(None);
            }
            Command::SetCyclic {
                key,
                id,
                data,
                period,
            } => {
                let armed = Some((*id, *data, *period));
                c.session.on_event(Event::Cyclic {
                    message: key.clone(),
                    armed,
                });
            }
            Command::ClearCyclic(key) => {
                c.session.cyclic.remove(key);
            }
            Command::ClearAllCyclic => c.session.cyclic.clear(),
            // Only so the rules pause until it is done.
            Command::Flash { .. } => {
                c.session.flash = Some(FlashRun::new(String::new(), 0));
            }
            _ => {}
        }
    }

    fn on_event(&mut self, id: u32, event: Event) {
        let Some(at) = self.channels.iter().position(|c| c.id == id) else {
            return;
        };
        let c = &mut self.channels[at];
        let arrived = match &event {
            Event::Rx(frame, _) => Some(*frame),
            Event::Stats(_) => return self.tell(true),
            Event::Connected { .. }
            | Event::Disconnected { .. }
            | Event::ConnectFailed(_)
            | Event::FlashDone(_)
            | Event::Cyclic { .. }
            | Event::Value { .. } => None,
            _ => return,
        };
        c.session.on_event(event);
        let ours = arrived.is_some_and(|f| c.is_echo(&f));
        self.react(arrived.filter(|_| !ours).map(|f| (at, f)));
    }

    fn react(&mut self, arrived: Option<(usize, Frame)>) {
        if self.set.is_empty() {
            return;
        }
        let mut nets: Vec<Net> = self
            .channels
            .iter_mut()
            .map(|c| Net {
                name: &c.name,
                session: &mut c.session,
            })
            .collect();
        let arrived = arrived.as_ref().map(|(n, f)| (*n, f));
        for (n, event) in engine::run(&mut self.set, &mut nets, arrived) {
            let c = &mut self.channels[n];
            if let Event::Sent(frame, _) = &event
                && c.session
                    .spec
                    .as_ref()
                    .is_some_and(TransportSpec::loops_back)
            {
                if c.echoes.len() == MAX_ECHOES {
                    c.echoes.pop_front();
                }
                c.echoes.push_back((Instant::now(), *frame));
            }
            let _ = c.events.send(event);
        }
        self.tell(false);
    }

    /// Report the rules that fired since last time, not more often than anyone
    /// can see; `all` catches up on what that left out.
    fn tell(&mut self, all: bool) {
        let Some(first) = self.channels.first() else {
            return;
        };
        let now = Instant::now();
        for ((id, count, at), rule) in self.told.iter_mut().zip(&self.set.rules) {
            if rule.fired != *count && (all || at.is_none_or(|t| now - t >= TELL_EVERY)) {
                (*count, *at) = (rule.fired, Some(now));
                let _ = first.events.send(Event::Fired {
                    rule: *id,
                    count: rule.fired,
                });
            }
        }
    }
}

impl Channel {
    fn is_echo(&mut self, frame: &Frame) -> bool {
        while self
            .echoes
            .front()
            .is_some_and(|(t, _)| t.elapsed() > ECHO_TIME)
        {
            self.echoes.pop_front();
        }
        let at = self
            .echoes
            .iter()
            .position(|(_, f)| f.id == frame.id && f.data == frame.data);
        at.is_some_and(|i| self.echoes.remove(i).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Act, Condition, Do, EVERY, MessageRef, Value, ship};
    use crate::session::Session;
    use crate::transport::Payload;

    struct Bench {
        host: Shared,
        nets: Vec<(Session, Receiver<Event>)>,
    }

    /// Loopback channels named A and B, both with the example DBC.
    fn bench() -> Bench {
        let host = Shared::default();
        let demo = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/demo.dbc");
        let nets = ["A", "B"]
            .iter()
            .enumerate()
            .map(|(id, name)| {
                let (mut s, events) = Session::hosted(&host, id as u32);
                assert!(s.load_dbc(demo.as_ref()));
                host.lock().describe(id as u32, name, &s.db, &s.values);
                s.connect(TransportSpec::Virtual);
                (s, events)
            })
            .collect();
        let mut b = Bench { host, nets };
        b.wait("both links", |b| {
            b.nets
                .iter()
                .all(|(s, _)| s.link == crate::session::Link::Up)
        });
        b
    }

    impl Bench {
        fn pump(&mut self) {
            for (s, events) in &mut self.nets {
                for e in events.try_iter() {
                    s.on_event(e);
                }
            }
        }

        fn wait(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
            let start = Instant::now();
            while !done(self) {
                assert!(start.elapsed() < Duration::from_secs(5), "never saw {what}");
                std::thread::sleep(Duration::from_millis(1));
                self.pump();
            }
        }

        fn count(&self, net: usize, message: &str) -> u64 {
            let rows = self.nets[net].0.rx.matching("");
            rows.iter()
                .find(|r| r.name == message)
                .map_or(0, |r| r.count)
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            self.nets.iter().for_each(|(s, _)| s.shutdown());
        }
    }

    fn on(channel: &str, message: &str) -> Vec<MessageRef> {
        vec![MessageRef {
            channel: channel.into(),
            message: message.into(),
        }]
    }

    fn from(channel: &str, message: &str, signal: &str, scale: f64, offset: f64) -> Value {
        Value::From {
            channel: channel.into(),
            message: message.into(),
            signal: signal.into(),
            scale,
            offset,
        }
    }

    fn mirror(from: &str, to: &str) -> Rule {
        Rule {
            on: on(from, EVERY),
            then: vec![Act::new(Do::Mirror, to, "")],
            ..Rule::new(format!("{from} to {to}"))
        }
    }

    #[test]
    fn mirroring_both_ways_carries_every_frame_once() {
        let mut b = bench();
        b.host
            .lock()
            .set_rules(vec![(0, mirror("A", "B")), (1, mirror("B", "A"))]);
        for n in 0..50u8 {
            // Unknown to the DBC, and each different.
            let id = crate::canid::make(0x7A0, false).unwrap();
            b.nets[0].0.send_raw(id, Payload::new(&[n]));
        }
        b.wait("the frames on B", |b| b.count(1, "0x7A0") >= 50);
        std::thread::sleep(Duration::from_millis(50));
        b.pump();
        assert_eq!(b.count(0, "0x7A0"), 50, "came back to A");
        assert_eq!(b.count(1, "0x7A0"), 50);
        assert_eq!(b.nets[1].0.by_rules.matching("")[0].count, 50);
    }

    #[test]
    fn a_value_crosses_over_with_its_scale_and_the_rest_as_last_set() {
        let mut b = bench();
        let rule = Rule {
            on: on("A", "MotorStatus"),
            all: vec![Condition {
                channel: "A".into(),
                message: "MotorStatus".into(),
                signal: "ready".into(),
                value: 1.0,
                ..Default::default()
            }],
            then: vec![Act {
                set: vec![(
                    "speedLimit".into(),
                    from("A", "MotorStatus", "temperature", 10.0, 5.0),
                )],
                ..Act::new(Do::Send, "B", "MotorCommand")
            }],
            ..Rule::new("follow")
        };
        assert_eq!(
            rule.problems(&[("A", &b.nets[0].0.db), ("B", &b.nets[1].0.db)]),
            [""; 0]
        );
        b.host.lock().set_rules(vec![(7, rule)]);
        b.nets[1].0.set_signal("MotorCommand", "enable", 1.0);
        b.nets[0].0.set_signal("MotorStatus", "temperature", 42.0);
        // Not ready: arrives, but nothing follows.
        assert!(b.nets[0].0.send_named("MotorStatus"));
        b.nets[0].0.set_signal("MotorStatus", "ready", 1.0);
        for _ in 0..2 {
            assert!(b.nets[0].0.send_named("MotorStatus"));
        }
        b.wait("two commands on B", |b| b.count(1, "MotorCommand") == 2);
        let read = |s| b.nets[1].0.rx.signal("MotorCommand", s);
        assert_eq!(read("speedLimit"), Some(425.0));
        assert_eq!(read("enable"), Some(1.0));
        assert_eq!(b.count(0, "MotorStatus"), 3);
        // What went out once is not what the message is set to from now on.
        assert_eq!(b.nets[1].0.values["MotorCommand"]["speedLimit"], 0.0);
    }

    /// A periodic send fed by a rule keeps its own rate, however often the
    /// value comes in, and the front end learns that it runs.
    #[test]
    fn a_periodic_send_follows_a_value_at_its_own_pace() {
        let mut b = bench();
        let rule = Rule {
            on: on("A", "MotorStatus"),
            then: vec![Act {
                set: vec![(
                    "speedLimit".into(),
                    from("A", "MotorStatus", "temperature", 1.0, 0.0),
                )],
                ..Act::new(Do::Cyclic(100.0), "B", "MotorCommand")
            }],
            ..Rule::new("follow")
        };
        b.host.lock().set_rules(vec![(0, rule)]);
        for t in 1..=60 {
            b.nets[0]
                .0
                .set_signal("MotorStatus", "temperature", t as f64);
            b.nets[0].0.send_named("MotorStatus");
            std::thread::sleep(Duration::from_millis(5));
        }
        b.wait("the last value on B", |b| {
            b.nets[1].0.rx.signal("MotorCommand", "speedLimit") == Some(60.0)
        });
        let n = b.count(1, "MotorCommand");
        assert!(n <= 10, "sent {n} times instead of every 100 ms");
        assert!(b.nets[1].0.cyclic.contains_key("MotorCommand"));
        assert_eq!(b.nets[1].0.values["MotorCommand"]["speedLimit"], 60.0);
    }

    #[test]
    fn a_mirror_can_change_a_signal_and_nothing_else() {
        let mut b = bench();
        let mut rule = mirror("A", "B");
        rule.on = on("A", "MotorStatus");
        rule.then[0].set = vec![("temperature".into(), Value::Fixed(80.0))];
        b.host.lock().set_rules(vec![(0, rule)]);
        let msg = b.nets[0].0.message("MotorStatus").unwrap().clone();
        let sent = vec![0xFF; msg.len];
        b.nets[0].0.send_raw(msg.id, Payload::new(&sent));
        b.wait("it on B", |b| b.count(1, "MotorStatus") == 1);
        let row = b.nets[1].0.rx.get(crate::canid::key(msg.id)).unwrap();
        let mut want = sent;
        let sig = msg.signals.iter().find(|s| s.name == "temperature");
        crate::dbc::codec::patch(sig.unwrap(), &mut want, 80.0);
        assert_eq!(&*row.data, &*want);
    }

    /// What a server gets says the same as what the app has, names filled in,
    /// and no more of the DBC than the rules use.
    #[test]
    fn rules_survive_the_trip_to_a_server() {
        let mut s = Session::new(unbounded().0);
        let demo = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/demo.dbc");
        assert!(s.load_dbc(demo.as_ref()));
        s.set_signal("MotorCommand", "speedLimit", 1234.0);
        let rule = Rule {
            on: on("", "MotorStatus"),
            then: vec![Act {
                set: vec![("enable".into(), from("", "MotorStatus", "ready", 1.0, 0.0))],
                ..Act::new(Do::Send, "", "MotorCommand")
            }],
            ..Rule::new("r")
        };
        let text = ship::write(3, &[("Main", &s.db, &s.values)], &[(9, &rule)]);
        let doc = ship::read(&text).unwrap();
        assert_eq!(doc.rev, 3);
        assert_eq!(doc.rules[0].0, 9);
        assert_eq!(
            doc.rules[0].1.summary(),
            "on Main/MotorStatus then send Main/MotorCommand with \
             enable = Main/MotorStatus.ready"
        );
        let (name, db, values) = &doc.networks[0];
        assert_eq!((name.as_str(), db.messages.len()), ("Main", 2));
        assert_eq!(values["MotorCommand"]["speedLimit"], 1234.0);
        let theirs = db.messages.iter().find(|m| m.name == "MotorCommand");
        let ours = s.message("MotorCommand").unwrap();
        let encode = |m| crate::dbc::codec::encode(m, &s.values_of("MotorCommand")).unwrap();
        assert_eq!(encode(theirs.unwrap()), encode(ours));
        assert!(ship::read(&text.replace("len = 8", "len = 900")).is_err());
    }
}
