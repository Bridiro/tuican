<p align="center">
  <img src="https://raw.githubusercontent.com/Bridiro/tuican/master/assets/toucanet.png" width="112" alt="">
</p>
<h1 align="center">toucanet</h1>
<p align="center">The CAN engine behind <a href="https://crates.io/crates/tuican">tuican</a> and <a href="https://crates.io/crates/pelican">Pelican</a>.</p>

A library that does everything those two apps do, without drawing anything:

- **Adapters**: gs_usb (candleLight and friends, multi-channel, shared between
  processes), slcan, SocketCAN on Linux, a loopback, and replay of candump logs.
  Classic CAN and CAN FD.
- **A bus thread** that owns the adapter, runs periodic sends, logs every frame
  in candump format and reconnects on its own. You talk to it through
  `bus::command::Command` and `bus::event::Event`.
- **Remote adapters**: `remote` reaches the adapters of a
  [telecan](https://crates.io/crates/telecan) server through the same commands
  and events, encrypted.
- **DBC** decoding and encoding, multiplexed signals included.
- **Reaction rules** ("when this signal does that, set or send this"), loaded
  from and saved to a small TOML format.
- **OpenBLT flashing** over CAN and CAN FD, as BootCommander does it.
- **`session::Session`**: the state a front end shows (received rows with
  cycle-time statistics, values being sent, periodic sends, rules, plotted
  series, a running flash), fed by the bus thread's events. A front end keeps
  one and adds its own cursors and panels around it.

```rust
let (commands, bus_commands) = crossbeam_channel::unbounded();
let (bus_events, events) = crossbeam_channel::unbounded();
toucanet::bus::spawn(bus_commands, bus_events);

let mut session = toucanet::session::Session::new(commands);
session.load_dbc("bench.dbc".as_ref());
session.connect(toucanet::transport::TransportSpec::Virtual);
for event in events.iter() {
    session.on_event(event);
    session.run_rules();
}
```

libusb is linked from the system when its development files are installed,
otherwise built from source. The `vendored-libusb` feature always builds it in.

Licensed under Apache-2.0.
