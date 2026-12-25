<p align="center">
  <img src="assets/logo.png" width="112" alt="">
</p>
<h1 align="center">tuican</h1>
<p align="center">A terminal CAN bench: pick an adapter, load a DBC, send and watch traffic.</p>

![tuican showing the message list, signal editor and live receive table](assets/screenshot.svg)

tuican has siblings in this repository, built on the same engine:

| | crate | what it is |
|---|---|---|
| <img src="assets/logo.png" width="32" alt=""> | [`tuican`](crates/tuican) | this terminal bench |
| <img src="assets/pelican.png" width="32" alt=""> | [`pelican`](crates/pelican) | the same bench as a desktop app: several channels at once, plots, and a visual editor for rules |
| <img src="assets/toucanet.png" width="32" alt=""> | [`toucanet`](crates/toucanet) | the engine both use: adapters, DBC, rules, logging, replay, OpenBLT flashing |
| | [`telecan`](crates/telecan) | a server that lends a machine's adapters to tuican and Pelican over the network, encrypted; made for a Raspberry Pi next to the board |

DBCs, rules files and logs work the same in both apps.

## Install

Prebuilt binaries for macOS (Apple silicon and Intel), Linux x86_64 and 64-bit
Raspberry Pi are on the [releases page](https://github.com/Bridiro/tuican/releases).
Unpack, and put `tuican` somewhere on your `PATH`. The Linux ones need nothing
installed beyond libc. On macOS, a binary downloaded through a browser is
quarantined and Gatekeeper will refuse it; fetching with `curl` avoids that, or
clear the flag with `xattr -d com.apple.quarantine tuican`.

With [cargo-binstall](https://github.com/cargo-bins/cargo-binstall) the same
binaries are one command, no compile:

```
cargo binstall tuican
```

Or build it yourself:

```
cargo install tuican
```

Or from a clone:

```
git clone https://github.com/Bridiro/tuican
cd tuican
cargo install --path crates/tuican
```

If libusb-1.0 development files are installed, tuican links them. If not,
libusb is built from source, which needs a C compiler. Nothing else is required
on any platform.

### Raspberry Pi

The whole thing cross-compiles from a desktop with
[cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild), which uses Zig
as the C cross-compiler for libusb:

```
cargo install cargo-zigbuild
rustup target add aarch64-unknown-linux-gnu
cargo zigbuild -p tuican --release --target aarch64-unknown-linux-gnu.2.31 \
    --no-default-features --features vendored-libusb
```

That is a Pi 3, 4 or 5 on a 64-bit OS. Use `armv7-unknown-linux-gnueabihf`
for a 32-bit OS on a Pi 2, 3 or 4, and `arm-unknown-linux-gnueabihf` for a Pi
Zero or Pi 1. The `.2.31` suffix pins the glibc floor to Bullseye, so the binary
runs on any Raspberry Pi OS since.

Dropping the `udev` feature is deliberate. It removes the only dynamic
dependency beyond libc, so the binary needs nothing installed on the board.
SocketCAN and gs_usb are unaffected; only serial-port discovery is reduced.
Copy the binary over and run `tuican`: the interface picker lists every `can*`
interface on the board with its state and bitrate.

## Try it without hardware

The repository ships a small demo database and a set of rules:

```
tuican --dbc examples/demo.dbc --rules examples/demo.rules.toml --interface virtual
```

The virtual interface is a loopback, so anything you send comes back as receive
traffic. Select `MotorStatus`, set `ready` to 1, press `s`, and watch
`MotorCommand` start going out on its own because a rule fired.

## Running

```
tuican
```

No arguments needed. tuican finds the DBC files below the working directory and
the adapters plugged in, and asks which you want. The next launch remembers
both, and `tuican --last` skips straight past the pickers.

The screen is a message list and a signal editor on top, a live receive table
below, and two optional panels for periodic sends and rules. Everything adapts
to the terminal size, including stacking the panes when the window is narrow.

## Keys

| | |
|---|---|
| `tab` / `shift-tab`, `h` `l` | move between panes |
| `j` `k`, `↑ ↓` | move within a pane |
| `5j`, `12k` | repeat a motion |
| `gg` / `G` / `42G` | top, bottom, that row |
| `ctrl-d` / `ctrl-u` | half page down / up |
| `ctrl-f` / `ctrl-b` | page down / up |
| `H` / `M` / `L` | top, middle, bottom of the screen |
| `/` | filter messages by name or hex id; in the receive pane, search it (name, id or decoded text) |
| `enter` | edit the selected signal, or act on the panel row |
| `i` | show the row under the cursor in full, wrapped over as many lines as it needs; on a received message, its cycle time (mean, jitter, min, max, last) |
| `s` | send the selected message once |
| `p` | start or stop sending it periodically |
| `d` | stop the periodic send under the cursor; in the rules panel, delete the rule (press twice) |
| `x` | stop every periodic send |
| `r` | raw send, for example `4E5 11 22 33` |
| `c` | clear the receive table |
| `P` | plot the signal under the cursor, or pick from a message's signals |
| `+` / `-` | plot: shorter / longer time window |
| `a` / `e` | write a new rule / edit the selected one |
| `F2` | mouse capture on/off (off restores terminal text selection) |
| `F3` | load a different DBC, without dropping the link |
| `F4` | connect to a different interface, or one on a telecan server (`d` there forgets a server) |
| `F5` | cyclic panel: everything going out, with periods and counts |
| `F6` | rules panel |
| `F7` | reload the rules file |
| `F8` | start or stop logging every frame to a `.log` file |
| `F9` | show or hide the plot |
| `F` | flash a board's OpenBLT bootloader from an `.srec` file |
| `?` | key help |
| `q` | quit |

`/` starts from an empty filter each time, so re-filtering is typing a new
search rather than cancelling and retyping. `esc` puts the old one back.

Rows are one line each and get cut at the right edge when they are wider than
the pane. `i` opens the row under the cursor in full: every decoded signal on
its own line with its unit and value name, the raw bytes, the observed rate. It
works in every pane, so it also expands a rule into its conditions and actions,
or a periodic send into the frame actually going out. `enter` does the same in
the receive table, where there is nothing to edit. The panel is live: it keeps
following the row it was opened on as new frames arrive, the wheel scrolls it,
and moving the mouse does not close it.

![a received message opened in full, showing every decoded signal](assets/inspect.svg)

The mouse is optional and additive. Click selects, the wheel scrolls the pane
under the pointer without moving keyboard focus. Nothing is mouse-only, and no
click ever sends a frame.

## Rules

A rule watches signals and, when its condition becomes true, changes what you
are sending. It exists so that simulating a board is not a sequence of manual
keystrokes.

```toml
[[rule]]
name = "enable on ready"
all = [
  { message = "MotorStatus", signal = "ready", op = "eq", value = 1 },
]
then = [
  { action = "set", message = "MotorCommand", signal = "enable", value = 1 },
  { action = "cyclic", message = "MotorCommand", period_ms = 10 },
]
```

![the cyclic and rules panels, with three rules having fired from one frame](assets/rules.svg)

Rules fire on the rising edge, so that one fires once when the motor reports
ready, not on every frame while it stays ready.

Rules are independent, so any number of them can react to the same frame. A rule
can also watch a signal you are sending (`source = "tx"`), letting one rule's
action satisfy another rule's condition within the same tick. Together those
give a graph of reactions rather than a chain, and a cycle in that graph is
detected and reported instead of spinning.

Operators are `eq`, `ne`, `lt`, `le`, `gt`, `ge` and `changed`. Actions are
`set`, `send`, `cyclic`, `stop` and `mirror`. Every message and signal name is checked
against the loaded DBC when the file loads, and anything the DBC does not define
is flagged in the rules panel rather than silently never matching.

A rule can also start each time a message arrives, and what it sends can be
taken from what it received, times a scale plus an offset:

```toml
[[rule]]
name = "speed to the dash"
on = [{ message = "MotorStatus" }]
then = [
  { action = "send", message = "DashSpeed", set = { speed = { message = "MotorStatus", signal = "speed", scale = 0.05 } } },
]
```

[Pelican](crates/pelican) opens several channels at once. There, `channel =
"Dash"` beside any `message` says which network it is on, and `mirror` passes a
message on to another one. tuican has one channel, so it flags rules that name
another.

Put the file next to your DBC as `tuican.rules.toml` and tuican finds it, or
pass `--rules FILE`. `F6` shows the panel, `enter` toggles a rule, `F7` reloads
the file without restarting. A commented template is in
[examples/demo.rules.toml](examples/demo.rules.toml).

You do not have to write the file by hand. `a` opens a new rule and `e` the
selected one in an editor: each condition and action is built from pickers
listing the DBC's messages, signals and operators (type to narrow a long list),
so a name can never be misspelt. Saving writes the rules file and reloads it.
The file is rewritten in the style above, so comments in a hand-written file do
not survive; the previous version is kept beside it as `tuican.rules.toml.bak`.
`d` twice deletes the selected rule.

## Plotting

`P` on a signal in the signals pane plots it; `P` on a message, or on a row of
the receive table, opens a list of its signals to tick. `F9` shows the plot
under the receive table. Signals are grouped by unit, one chart per unit,
stacked, so volts and degrees each keep a real y axis while sharing a time
axis. `+` and `-` step the window between 1 s and 2 min; history is kept for the
longest window, so zooming out shows what already happened. Only received
traffic is plotted.

## Logging and replay

`F8` starts writing every frame, received and sent, to `tuican-<unix time>.log`
in the working directory; `F8` again closes it. The header shows `REC` and the
frame count while it runs. The format is the one `candump -l` writes, with the
direction as a last field:

```
(1700000000.123456) can0 101#0118000000000000 R
(1700000000.124001) can0 100#01 T
(1700000000.200000) can0 18FF1234##1AABBCCDDEEFF00112233 R
```

Only raw frames are stored; decoding happens when you look at them. Every
`.log` in the working directory is offered in the interface picker as
`replay <file>`, which plays it back at its recorded pace as if it were a live
bus, so the receive table, the plot and the rules all work on it. Or:
`tuican --interface replay --channel session.log`.

## Flashing (OpenBLT)

Boards running the [OpenBLT](https://www.feaser.com/openblt/) bootloader can be
flashed from tuican, over the adapter it is already using, on classic CAN or
CAN FD. It speaks the same XCP protocol BootCommander does and takes the same
options.

In the TUI, `F` opens a form: the firmware (`.srec` files found under the
working directory, or type a path), the request and response ids (pick a
message from the loaded DBC, or type a hex id: eight digits mean extended),
classic CAN, CAN FD with or without bit rate switching, the connect mode, the
timeouts t1 to t6, an
optional seed/key library, and whether to start the new firmware afterwards.
Choose `flash` and it waits for the bootloader, erases, programs and resets the
board, with a progress bar; `esc` cancels. While it runs, periodic sends and
rules pause, so nothing else talks to the board. An `F8` log taken meanwhile
records every packet. The fields are remembered for next time.

From the command line, with no TUI (exits non-zero on failure):

```
tuican flash app.srec --interface gs_usb --bitrate 500000
tuican flash app.srec --interface socketcan --channel can0 --fd
tuican flash app.srec --interface gs_usb --bitrate 500000 --data-bitrate 2000000 \
    --tid 667 --rid 7e1 --connect-mode 0 --t4 20000 --seed-key ./libseednkey.so
tuican flash app.srec --last     # the adapter of the previous session
```

| BootCommander | tuican flash |
|---|---|
| `-tid` / `-rid` / `-xid` | `--tid` / `--rid` / `--xid` |
| `-b` / `-bd` | `--bitrate` / `--data-bitrate` (or `--fd` on SocketCAN) |
| `-bd` equal to `-b` (FD, no BRS) | `--no-brs`, or a data bitrate equal to the bitrate |
| `-cm` | `--connect-mode` |
| `-t1` .. `-t7` | `--t1` .. `--t7`, same defaults (t7 is ignored by both) |
| `-sk` | `--seed-key` (the same library, `XCP_ComputeKeyFromSeed`) |
| `-ns` / `-sm` | `--no-start` / `--quiet` |

It waits for the bootloader as long as it takes, sending CONNECT every t6
(50 ms), so start it and then reset the board, or let a running application
jump to its bootloader when it sees the CONNECT. A failed flash leaves the
bootloader in place: flash again.

For CAN FD, the frames must match how the bootloader was built. Bit rate
switching is used only when the data bitrate is above the nominal one, as
BootCommander does; a bootloader built with `BOOT_COM_CAN_FD_BRS_BAUDRATE` 0
needs `--no-brs` (or `CAN FD, no bit rate switch` in the form), and one built
with BRS needs the same data bitrate on the adapter. Erasing goes 32 KiB at a
time and writing 256 bytes at a time, each with its own address, as in
BootCommander.

## Adapters

One is live at a time, and `F4` switches without restarting.

| | |
|---|---|
| **gs_usb / candleLight** | Over libusb, so it works on macOS where there is no kernel driver. Pick a bitrate in the picker and tuican asks the device for its clock and solves the bit timing. Each channel of a multi-channel adapter is its own picker row. |
| **SocketCAN** | Linux only. Bring the link up first: `sudo ip link set can0 up type can bitrate 500000`. |
| **slcan** | Lawicel ASCII adapters over a serial port. |
| **virtual** | Loopback. Always offered, so the tool is usable with nothing plugged in. |

On Linux, `tuican --print-udev-rule` prints the rule that fixes the usual
permission error on USB adapters.

### On another machine

Run [telecan](crates/telecan) on the machine that has the adapter and choose
`add a server…` in the interface picker, pasting the address telecan prints. The
server is then listed with your own interfaces, and choosing it lists what it
has. Everything works as with a local adapter, and periodic sends and flashing
are timed over there, so the network does not disturb them. In tuican, rules run
here, so they react a network round trip later; Pelican runs them at the server.
From the command line:

```
tuican --server telecan://KEY@pi.example.org       # the first time
tuican --server pi.example.org --channel can0
tuican flash app.srec --server pi.example.org --channel can0
```

`--channel` is the interface's name, such as `can0` or `virtual`. The keys are
kept in `toucanet/servers.toml` under your platform's config directory, which
Pelican reads too.

### Several channels, several instances

An adapter with more than one CAN channel lists each one (`candleLight ch0`,
`candleLight ch1`), and you can run one tuican per channel at the same time.
Only one program can claim a USB device, so the first instance to open it owns
it and shares the other channels through a Unix socket in the temp directory;
the next instance to pick another channel of the same adapter goes through it.
If the owner quits, the others see their link drop and reconnect on their own,
one of them becoming the new owner. On Linux, an adapter already bound to the
kernel's gs_usb driver is not offered over USB: its channels are SocketCAN
interfaces (`can0`, `can1`), which any number of programs can share.

### CAN FD

After the bitrate, the picker asks for a data bitrate: `classic CAN` or one of
1, 2, 4, 5 or 8 Mbit/s for the FD data phase (`--data-bitrate` on the command
line). Messages longer than 8 bytes then go out as FD frames with bit rate
switching, and raw sends take up to 64 bytes. Received FD frames are decoded
like any other; `i` shows that a frame was FD. Supported on gs_usb adapters
whose firmware reports FD, on SocketCAN interfaces configured with `fd on`, and
on slcan firmwares that implement the FD extension.

If the board is reset while connected, the link drops. tuican notices, reopens
it, and puts the periodic sends back, so a reset costs you nothing. The header
shows `link lost, reconnecting` while it retries. A gs_usb adapter that comes
back at a different USB address is found again by its vendor and product ids.

## Flags

Every one is optional and has a discovery fallback.

```
tuican --dbc board.dbc
tuican --dbc board.dbc --rules car.rules.toml
tuican --dbc board.dbc --interface socketcan --channel can0
tuican --interface gs_usb --bitrate 1000000
tuican --interface gs_usb --channel 1 --bitrate 500000 --data-bitrate 2000000
tuican --interface replay --channel tuican-1700000000.log
tuican --last                    # reconnect to the previous session, no pickers
tuican flash app.srec --interface gs_usb --bitrate 500000   # see Flashing
```

## Notes

- Logs go to a file, never the screen. Run `RUST_LOG=debug tuican`, then read
  `tuican.log` under your platform's state directory.
- Config (last interface, bitrate, DBC, rules file, mouse setting, flash form) lives in
  `tuican/config.toml` under your platform's config directory.

## Status

The gs_usb path is what I use daily, on macOS with a candleLight adapter.
Socketcan has been tested on a Pi and some Linux laptops, and they both work.
Slcan is written to its specifications and compile, but I have
not yet exercised them against hardware. Reports welcome.

## AI assistance

During development, I made use of AI tools significantly on the interface and rules feature,
with help on the rest of the codebase as well. I state this here for transparency.

## License

Apache-2.0. See [LICENSE](LICENSE).
