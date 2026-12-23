<h1 align="center">telecan</h1>
<p align="center">A machine's CAN adapters, for
<a href="https://github.com/Bridiro/tuican">tuican</a> and
<a href="https://github.com/Bridiro/tuican/tree/master/crates/pelican">pelican</a>
somewhere else.</p>

Leave a Raspberry Pi next to the board with the adapter plugged in, run
`telecan` on it, and connect from your desk or from another country. The bus
then behaves as if the adapter were in your own computer: the whole bus side of
the app runs on the Pi, and the network carries only what you ask for and what
it sees. So:

- periodic sends are timed on the Pi, not by the network;
- frames carry the time the Pi received them, so cycle times and plots are right;
- a flash runs on the Pi, with the firmware (and the seed/key answer) from your
  computer;
- logs are written on your computer, sent and received frames alike;
- if the network drops, the app reconnects and picks its periodic sends up again.

DBCs and rules stay in the app. **Rules therefore react one network round trip
later than they would locally**, and stop while the network is down.

## Set up a Pi

Any 64-bit Raspberry Pi OS since Bullseye, or any other Linux or macOS machine.
Put the binary from the
[releases page](https://github.com/Bridiro/tuican/releases) in
`/usr/local/bin`, or build it on your computer:

```
cargo zigbuild -p telecan --release --target aarch64-unknown-linux-gnu.2.31 \
    --no-default-features --features vendored-libusb
```

Try it from a terminal first:

```
telecan
```

It prints an address like `telecan://9f…64 hex digits…c2@192.168.1.20`. Paste
that into the app:

- **pelican**: the connection button at the top, then *Add server*;
- **tuican**: `F4`, then *add a server…*;
- **command line**: `tuican --server telecan://…`, and afterwards just
  `tuican --server 192.168.1.20 --channel can0`. `tuican flash` takes both too.

The app remembers the server and lists its interfaces with your own.

To have it always running, use [telecan.service](telecan.service):

```
sudo cp telecan.service /etc/systemd/system/
sudo systemctl enable --now telecan
sudo telecan key --key-file /var/lib/telecan/key      # its address
```

SocketCAN interfaces (CAN hats) have to be up, as for local use:
`sudo ip link set can0 up type can bitrate 500000`. USB adapters that the kernel
does not drive need the udev rule from `tuican --print-udev-rule`.

## Over the internet

telecan listens on TCP port 4226 (`--port` changes it). Either forward that port
on the Pi's router and use its public name or address after the `@`, or put both
machines on a VPN such as WireGuard and use the Pi's address there, which needs
no open port.

The connection is encrypted, and both ends have to prove they know the key
before anything else happens. **Whoever has the address can drive the bus**, so
treat it like a password. `telecan key --new` makes a new one; restart telecan
and add the server again.

## What to know

- **A lost client stops everything.** Periodic sends stop and the adapter goes
  off the bus as soon as the client disconnects, or after 5 seconds of silence
  if the network just died. A flash that is running is cancelled; the board
  stays in its bootloader and can be flashed again.
- Every connection is a separate session, as if each were a separate app on the
  Pi. Two people can use two adapters, or one SocketCAN interface together.
- If the network is too slow for a busy bus, received frames are dropped, and
  the app says how many. Sending is not affected.
- It logs to standard error; `journalctl -u telecan` under systemd. The key is
  never written there.

## Other servers

The protocol is in [PROTOCOL.md](PROTOCOL.md), small enough for a
microcontroller. [embedded/telecan.h](embedded/telecan.h) is a draft of the C
library an ESP32 could use to be such a server. It is an interface only: nothing
implements it yet.

Licensed under Apache-2.0.
