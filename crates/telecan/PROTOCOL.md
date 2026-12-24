# The telecan protocol, version 1

How a client (tuican, pelican) uses CAN interfaces on another machine. The
server is `telecan` on a Raspberry Pi or a PC today; it is kept small enough
for a microcontroller to implement, and
[`embedded/telecan.h`](embedded/telecan.h) sketches a C library for that.

The server does everything that needs timing: it runs the periodic sends,
timestamps what it receives, and flashes boards. The network only carries
requests and reports, so its latency never reaches the bus.

The Rust implementation of both ends is
[`toucanet::remote`](../toucanet/src/remote).

## Layers

```
records       len u16 | type u8 | body          one or more per message
Noise         ChaCha20-Poly1305, fresh keys per connection
framing       len u16 | ciphertext
TCP           port 4226
```

**All integers are little-endian**, both `len` fields included.

## Security

A server has one 32-byte random key, and a client needs it. People carry it in
an address, `telecan://<64 hex digits>@<host>[:<port>]`.

The connection is [Noise](https://noiseprotocol.org/noise.html)
`Noise_NNpsk0_25519_ChaChaPoly_SHA256`, with the key as the PSK and the
prologue `telecan/1` (ASCII, no terminator). The client is the initiator.

| | plaintext | on the wire |
|---|---|---|
| client → server | empty | `30 00`, then 48 bytes |
| server → client | empty | `30 00`, then 48 bytes |

A server that cannot open the first message must close the connection without
answering. It must not act on anything until a transport message decrypts: the
first handshake message can be replayed by someone who recorded it, and only
the holder of the key can get further.

After the handshake each direction is a Noise transport stream: a 2-byte length
and that many bytes of ciphertext, the last 16 of them the tag. Nonces count
from 0 in each direction. A message that does not decrypt ends the connection.

Someone who has the key can also pose as the server. Whoever loses a key makes
a new one (`telecan key --new`).

Everything needed is in mbedTLS as shipped with ESP-IDF: X25519,
ChaCha20-Poly1305, SHA-256 and HMAC.

## Messages

The plaintext of a message is one or more whole records, back to back. A
record is never split over messages. Each side says in its hello how long a
plaintext it accepts, and the other must respect it:

- a server must accept at least **320** bytes;
- a client must accept at least **1024** bytes.

Until the hello from the other side is in, send nothing but your own.

To let either side be newer than the other, a reader **skips record types it
does not know** and **ignores extra bytes at the end of a body**. A body that is
too short is an error and ends the connection.

Strings (`str`) are a length byte and that many bytes of UTF-8.

A **frame** is

| field | type | |
|---|---|---|
| id | u32 | bit 31 set for an extended (29-bit) id, as in a DBC |
| flags | u8 | 1 = CAN FD, 2 = bit rate switched, 4 = transmitted by the server |
| len | u8 | 0 to 64 |
| data | len bytes | |

In frames from the client the flags are usually 0, and the length decides: up to
8 bytes is a classic frame, more is CAN FD with bit rate switching. A `SEND` with
other flags is a frame passed on from another bus, to be sent as just that kind.

## Keeping the connection

Each side sends something at least once a second, a `PING` if it has nothing
else, and gives the other up after 5 seconds of silence.

**When a connection ends, for whatever reason, the server stops all periodic
sends and takes the interface off the bus.** Nothing may drive a bus with
nobody watching. The client remembers what was running, reconnects, opens the
interface again and re-arms the periodic sends.

## Client to server

| type | name | body |
|---|---|---|
| 00 | PING | |
| 01 | HELLO | version u8, max_message u16, name str |
| 02 | SCAN | |
| 03 | OPEN | bitrate u32, data_bitrate u32, interface str |
| 04 | CLOSE | |
| 05 | SEND | frame |
| 06 | CYCLIC_SET | slot u16, period_us u32, frame, name str (optional) |
| 07 | CYCLIC_CLEAR | slot u16, name str (optional) |
| 08 | CYCLIC_CLEAR_ALL | |
| 09 | TRACE | on u8 |
| 0A | FLASH_DATA | address u32, bytes to the end |
| 0B | FLASH | see [Flashing](#flashing) |
| 0C | FLASH_CANCEL | |
| 0D | FLASH_KEY | ok u8, then the key to the end, or str why not |
| 0E | VALUE | value f64, message str, signal str |
| 0F | RULES | bench u64, last u8, channel str, text to the end |

- **HELLO** comes first and alone. If the versions differ, the server still
  sends its own hello, so the client can say what is wrong, and hangs up.
- **OPEN** takes an id from `INTERFACE`. `bitrate` is 0 for an interface that
  has its own, `data_bitrate` is 0 for classic CAN. It closes whatever was open
  and clears the periodic sends.
- **CYCLIC_SET** starts sending at once and then every period. The client picks
  the slot numbers; setting a slot again replaces its frame and period and keeps
  its count. A server may round very short periods up. The name is the message's,
  and only matters to a server that runs rules: it lets a rule stop or replace
  what the client started, and the other way round.
- **TRACE** asks for the frames that `RX` leaves out, so the client can write a
  complete log.
- **VALUE** and **RULES** are for servers with capability bit 1; see
  [Rules](#rules).

## Server to client

| type | name | body |
|---|---|---|
| 80 | PING | |
| 81 | HELLO | version u8, max_message u16, max_cyclic u16, capabilities u32, name str |
| 82 | INTERFACE | flags u8, id str, label str, detail str |
| 83 | SCAN_DONE | |
| 84 | OPENED | resumed u8, description str |
| 85 | OPEN_FAILED | reason str |
| 86 | CLOSED | retrying u8 |
| 87 | RETRYING | attempt u32 |
| 88 | RX | time_us u64, frame |
| 89 | TRACE | time_us u64, frame |
| 8A | ERROR | text str |
| 8B | STATS | tx u64, tx_errors u64, tx_echo u64, rx u64, then (slot u16, count u64) to the end |
| 8C | FLASH_PROGRESS | phase u8, done u64, total u64 |
| 8D | FLASH_DONE | ok u8, then if 0, reason str |
| 8E | FLASH_SEED | resource u8, seed to the end |
| 8F | SENT | time_us u64, frame |
| 90 | VALUE | value f64, message str, signal str |
| 91 | CYCLIC | slot u16, name str, then period_us u32, frame; nothing more if it stopped |
| 92 | FIRED | rule u16, count u64 |

- **HELLO**: `max_cyclic` is how many periodic sends it can hold. Capability
  bit 0 means it can flash boards, bit 1 that it can run rules; the other bits
  are 0.
- **INTERFACE** flags: 1 = needs a bit rate, 2 = may do CAN FD. The id must
  name the same interface after a reboot or a replug. The label and detail are
  for people.
- **CLOSED** with `retrying` 1 means the adapter went away and the server is
  trying to get it back, keeping the periodic sends; **RETRYING** reports each
  failed try and **OPENED** with `resumed` 1 the return.
- Times count microseconds from any fixed moment in the connection. The client
  works out the offset from the least delayed message.
- **TRACE** frames are those the server transmitted (flag 4) and, during a
  flash, those it received. Only sent while the client asked for them.
- **STATS** comes a few times a second. Counts start at 0 when an interface is
  opened. `tx_echo` counts our own frames handed back by the adapter.
- A server whose network cannot keep up drops `RX` frames rather than let them
  pile up, and says so in an `ERROR`.

## Flashing

Only for servers with capability bit 0. The client sends the firmware as
`FLASH_DATA` pieces in rising address order, then `FLASH`:

| field | type | |
|---|---|---|
| total | u32 | bytes sent, so a server can refuse an incomplete image |
| tx_id, rx_id | u32, u32 | request and response ids, bit 31 = extended |
| flags | u8 | 1 = CAN FD, 2 = bit rate switch, 4 = start the firmware after |
| connect_mode | u8 | sent with XCP CONNECT |
| t1, t3, t4, t5, t6 | u32 each | timeouts in ms, as BootCommander's |

Periodic sends pause and `RX` stops until `FLASH_DONE`. Phases are 0 waiting
for the bootloader (`done` counts attempts), 1 unlocking, 2 erasing,
3 programming, 4 finishing. A cancelled flash ends with the reason `cancelled`.

If the bootloader is locked, the server sends `FLASH_SEED` and the client
answers with `FLASH_KEY` within 10 seconds, computed by the library on the
user's machine. The server never sees the algorithm.

## Rules

Only for servers with capability bit 1. A client opens one connection per
interface; rules may act across all of them, so the server has to know which
connections belong together. The client picks a random `bench` number when it
starts and sends it, with the same rules, on each connection. `channel` is what
the rules call the interface open there.

The text is UTF-8 TOML, cut into `RULES` records of any size; the one with `last`
set completes it. It replaces the rules the bench had, and an empty set stops
them. It holds:

- `rev`, a number that grows with every change. The connections race, so a server
  ignores a set with a lower `rev` than the one it runs;
- `ids`, the number of each rule, used in `FIRED`;
- `[[network]]` for each channel, in order: its `name` and the messages the rules
  use, each with `name`, `id` (bit 31 = extended), `len`, `signals` and the
  `values` it is set to;
- `[[rule]]`, exactly as in a
  [rules file](../../examples/demo.rules.toml), with every channel named.

A signal in there has `name`, `start`, `len`, `big_endian`, `signed`, `factor`,
`offset` and the rest of
[`SignalDef`](../toucanet/src/dbc/mod.rs).

After that, the client sends `VALUE` when the user sets a signal of a message the
client sends, so rules send it as last set, and the server says what the rules
did: `SENT` for each frame, `VALUE` when a rule set a signal, `CYCLIC` when one
started, re-timed or stopped a periodic send, and `FIRED` with the count so far,
a few times a second at most and on any of the bench's connections. Slots for
periodic sends a rule starts count from 0x8000, so they do not meet the client's.

Rules end with the last connection of their bench, like everything else a client
started.

## Smallest useful server

A device with one CAN controller needs the handshake, `HELLO`, `PING`, `SCAN`
with one `INTERFACE`, `OPEN`/`CLOSE`, `SEND`, the `CYCLIC_*` records, `RX` and
`STATS`. It leaves capability bit 0 clear, says a small `max_message` and
`max_cyclic`, and answers `TRACE` if it wants logs to show what it sent.

## Examples

Records as they go into the plaintext, in hex. A test in
`toucanet::remote::wire` keeps these true.

| | |
|---|---|
| HELLO, version 1, 4096 bytes, "pc" | `06 00 01 01 00 10 02 70 63` |
| OPEN "can0" at 500 kbit/s | `0d 00 03 20 a1 07 00 00 00 00 00 04 63 61 6e 30` |
| SEND 123#DEAD | `08 00 05 23 01 00 00 00 02 de ad` |
| CYCLIC_SET slot 1, 10 ms, 18FF1234#01 | `0d 00 06 01 00 10 27 00 00 34 12 ff 98 00 01 01` |
| VALUE signal "s" of "M" is 1 | `0c 00 0e 00 00 00 00 00 00 f0 3f 01 4d 01 73` |
| RX at 1 s, 7FF#AA | `0f 00 88 40 42 0f 00 00 00 00 00 ff 07 00 00 00 01 aa` |
