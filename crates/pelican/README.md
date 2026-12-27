<p align="center">
  <img src="https://raw.githubusercontent.com/Bridiro/tuican/master/assets/pelican.png" width="112" alt="">
</p>
<h1 align="center">Pelican</h1>
<p align="center">A desktop CAN bench: send, watch, plot, flash, and wire up rules across several networks.</p>

Pelican is the windowed sibling of [tuican](https://crates.io/crates/tuican),
on the same engine ([toucanet](https://crates.io/crates/toucanet)), so DBCs,
rules files and candump logs work the same in both. It is built with
[gpui](https://crates.io/crates/gpui) and
[gpui-component](https://crates.io/crates/gpui-component).

- **Channels**: open as many as you like at once, each with a name, a colour,
  an adapter and its own DBC files (several are read as one; the newest wins
  where two define the same id). They sit in the top bar.
- **Traffic**: one row per id, sent and received, with its channel, period,
  count and decoded signals. Show one network or several (shift-click), only
  what rules sent, or group by network; filter with `/`, pause with space,
  scroll sideways for long rows. The inspector on the right shows a received message's signals with
  sparklines, its cycle-time statistics (mean, jitter, min, max, last gap, the
  DBC's cycle) and raw bytes; for a message you send, its signals as inputs,
  switches, dropdowns and sliders, clamped to their range, with Send once (⌘↩)
  or Repeat every N ms. A raw frame line sends anything (`7E1 02 10 03`).
- **Plot**: pick signals from the list, one chart per unit over 5 to 60 s;
  hover to read every line at that moment, pause to look closer. Signals with
  named values and no unit are strips of labelled boxes, one per state. Drag the
  timeline underneath to go back to when a signal was first plotted; for a
  replay it covers the whole recording, so also what has not played yet. A
  channel's plot keeps up to four million points (about 64 MB): steady values
  take none, and past that the oldest are thinned to their extremes.
- **Rules**: see [below](#rules).
- **Flash**: OpenBLT over CAN or CAN FD with BootCommander's options; ids typed
  or picked from the DBC, phases and a log beside the form.
- **Record** (⌘L) every frame to a candump `.log`, and **replay** one as if it
  were a bus (a channel's menu, then "Replay a log…").
- **⌘K** searches everything: commands, messages to select, send or repeat,
  signals to plot, rules to switch on or off.

Files given on the command line are opened: a `.dbc`, a rules `.toml`, and a
`.log` to replay.

```
pelican bench.dbc bench.rules.toml
```

## Rules

A rule says *when* something happens on one network, *send* something on
another. Pick one of three starting points under **New**, or use the buttons on a
received message in Traffic:

- **Mirror messages**: pass a message, or everything, on to another network, changing
  signals on the way if you want.
- **Copy values**: send a message whose signals come from the ones you received.
- **React to a value**: do something when a value becomes true.

The signals you receive are on the left, what you send is on the right, and you
drag a wire from one to the other. Drop it on empty space to pick a target from
a list. Click a signal on the right to scale it, type a fixed value, or leave it
as last set. Everything shows its live value while you work. A message can be sent
once, each time, or every N ms. **Map** shows all the rules at once, between the
networks they join.

New rules start switched off, so nothing half-built reaches a real bus. Changes
to a rule that is on apply at once; ⌘S writes the file, keeping the previous one
as `.bak`. The format is tuican's, described
[here](https://github.com/Bridiro/tuican#rules); **File** shows it.

When all the networks of a rule are on one [telecan](https://crates.io/crates/telecan)
server, the rule runs there, so the network adds no delay. Otherwise it runs on
this computer; the top of the editor says which. Either way it stops when Pelican
does.

If two adapters are plugged into the same physical bus, do not mirror both ways
between them: each would send the other's frames back forever.

## Install

Releases carry `Pelican.app` for macOS and an x86_64 Linux build. The app is not
notarized by Apple, so macOS stops it the first time: open it once, then choose
Open Anyway in System Settings > Privacy & Security. Or clear the download flag:

```
xattr -dr com.apple.quarantine /Applications/Pelican.app
```

On Linux, the archive has a desktop entry and icon too:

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

Pelican runs on macOS and Linux.

## Keys

| key | does |
|---|---|
| ⌘K | search or run a command |
| ⇧⌘K | channel: adapter (here or on a telecan server), bit rate, DBC files, or a log to replay |
| ⌘1 … ⌘4 | traffic, plot, rules, flash |
| ⌘O / ⇧⌘O | add a DBC to the channel / open a rules file |
| ⌘L | start or stop recording |
| ⌘↩ | send the selected message once |
| / | filter the traffic |
| ↑ ↓ or k j | previous / next row |
| space | pause or resume the table or the plot |
| ⌘S | save the rules (rules page) |
| ⌫ | delete the selected rule (rules page) |
| ⇧ click | several networks in a network filter |
| ⌘= / ⌘- | shorter / longer plot window (plot page) |
| ← / → | back / forward in time (plot page) |
| esc | clear the filter, close a dialog |
| ? or ⌘/ | all shortcuts |

On Linux, ctrl takes the place of ⌘.

Licensed under Apache-2.0.
