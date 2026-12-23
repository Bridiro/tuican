<p align="center">
  <img src="https://raw.githubusercontent.com/Bridiro/tuican/master/assets/pelican.png" width="112" alt="">
</p>
<h1 align="center">pelican</h1>
<p align="center">A desktop CAN bench: send, watch, plot, flash, and build reaction rules as a graph.</p>

pelican is the windowed sibling of [tuican](https://crates.io/crates/tuican),
on the same engine ([toucanet](https://crates.io/crates/toucanet)), so DBCs,
rules files and candump logs work the same in both. It is built with
[gpui](https://crates.io/crates/gpui) and
[gpui-component](https://crates.io/crates/gpui-component).

- **Traffic**: one row per id, sent and received, with its period, count and
  decoded signals; filter with `/`, pause with space, scroll sideways for long
  rows. The inspector on the right shows a received message's signals with
  sparklines, its cycle-time statistics (mean, jitter, min, max, last gap, the
  DBC's cycle) and raw bytes; for a message you send, its signals as inputs,
  switches, dropdowns and sliders, clamped to their range, with Send once (⌘↩)
  or Repeat every N ms. A raw frame line sends anything (`7E1 02 10 03`).
- **Plot**: pick signals from the list, one chart per unit over 5 to 60 s;
  hover to read every line at that moment, pause to look closer.
- **Rules**: reaction rules as a graph. Conditions wire into a rule's ALL or
  ANY input, the rule wires out to actions. A condition shared by several rules
  is one node. Each condition shows the value it watches and lights up while it
  holds; each rule counts how often it fired. Dashed wires show the chains the
  engine makes by itself, from an action that sets a signal to every `tx:`
  condition on it. Saving writes the usual TOML file.
- **Flash**: OpenBLT over CAN or CAN FD with BootCommander's options; ids typed
  or picked from the DBC, phases and a log beside the form.
- **Record** (⌘L) every frame to a candump `.log`, and **replay** one as if it
  were a bus (the connection menu, then "Replay a log…").
- **⌘K** searches everything: commands, messages to select, send or repeat,
  signals to plot, rules to switch on or off.

Files given on the command line are opened: a `.dbc`, a rules `.toml`, and a
`.log` to replay.

```
pelican bench.dbc bench.rules.toml
```

## Install

Releases carry `pelican.app` for macOS (unsigned: the first time, right-click
it and choose Open) and an x86_64 Linux build with a desktop entry and icon:

```
tar xf pelican-*-x86_64-unknown-linux-gnu.tar.gz
install -Dm755 pelican ~/.local/bin/pelican
install -Dm644 pelican.png ~/.local/share/icons/hicolor/512x512/apps/pelican.png
install -Dm644 pelican.desktop ~/.local/share/applications/pelican.desktop
```

Or build it:

```
cargo install pelican
```

gpui needs a recent stable Rust. On macOS nothing else is required (shaders
are compiled at start-up, so Xcode is not needed). On Linux, install the
Wayland/X11 and font development packages gpui builds against, for example on
Debian/Ubuntu:

```
sudo apt install libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
    libx11-xcb-dev libfontconfig-dev libvulkan-dev
```

pelican runs on macOS and Linux.

## Keys

| key | does |
|---|---|
| ⌘K | search or run a command |
| ⇧⌘K | connection: adapter and bit rate, an adapter on a telecan server, or a log to replay |
| ⌘1 … ⌘4 | traffic, plot, rules, flash |
| ⌘O / ⇧⌘O | open a DBC / a rules file |
| ⌘L | start or stop recording |
| ⌘↩ | send the selected message once |
| / | filter the traffic |
| ↑ ↓ or k j | previous / next row |
| space | pause or resume the table or the plot |
| ⌘S | save the rules graph (rules page) |
| ⌫ | delete the selected node (rules page) |
| ⌘= / ⌘- | shorter / longer plot window (plot page) |
| esc | clear the filter, close a dialog |
| ? or ⌘/ | all shortcuts |

On Linux, ctrl takes the place of ⌘.

Licensed under Apache-2.0.
