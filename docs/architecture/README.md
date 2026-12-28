# Architecture

The plugin turns TP-Link Kasa devices on the local network into ordinary Reeve devices. Supported devices are in the
[README](../../README.md#supported-devices), configuration and health in [Operations](../operations/README.md).

## Structure

The plugin is a native program written in Rust with the [`reeve-plugin`](https://github.com/reeve-iot/reeve-sdk) crate.
Its artifact holds one executable for `linux-x64` and one for `linux-arm64`, and Reeve runs it in a process of its own.
The Cargo workspace has two packages:

| Package | Role |
|---|---|
| `plugin` | the executable `reeve-kasa` |
| `simulator` | devices for the tests, also a program to try the plugin without hardware |

The crate [`kasa-core`](https://github.com/cmackenzie1/kasa-rs) (MIT) carries the requests: over port 9999 for older devices,
and over the login KLAP for the others. The plugin uses these two transports one by one and never lets the crate choose, so it
speaks no other login. The plugin links the host's library `libreeve.so.1`, which Reeve puts beside the program and which the artifact does not contain.

| Module of `plugin` | Role |
|---|---|
| `main` | the instance: takes turns with the other replicas, passes on commands, resyncs and health |
| `network` | the devices of one instance: searches, signs in to new devices, starts a worker for each |
| `gate` | the only way to a device with a login: passes the requests of the crate on to it, and its answers back within bounds |
| `addresses` | which addresses can be a device |
| `holds` | which devices are left alone after a failed login, in the storage of the host |
| `search` | broadcasts and listed addresses, and what an announcement says |
| `worker` | one device or hub: polls it, carries out its commands one after another, decides when it is offline |
| `session` | one connection to a device, and the requests in its protocol |
| `reading` | what a device reports, read from its answers |
| `commands` | a command of Reeve as a change to a device, and whether a reading shows it |
| `devices` | a reading as a device of Reeve |
| `reporter` | reports to the host, each description only when it changes |
| `memory` | the devices served in the last 30 days, in the storage of the host |
| `store` | reads and writes what `holds` and `memory` keep |
| `trouble` | why a device cannot be used, in words, and how long it is left alone |

## Connection model

Exactly one replica connects to the devices. An instance asks the host for the connection named `devices` every 5 seconds
until it gets it, and gives up its connections when the host says that it lost it. Without it, the instance forwards commands
and resyncs to the holder.

The holder searches when it starts, every 5 minutes, when the first wait after a failed login ends, after a resync and when a device went offline, with at least 30 seconds
between two searches. It asks by broadcast on each network interface and each listed address by itself, on both ports, and
listens for 6 seconds. An answer counts only when it comes from a network of this
machine, or from the listed address that was asked. A device of the Tapo family is left to the other plugin. A listed address without an answer is tried on
port 9999 and then with KLAP. Known addresses are signed in to 4 at a time,
new ones when they have a turn, and one that waits for its turn holds up no other device. **What a device is comes from the device itself after the login, never
from its announcement**: the MAC address in its device information is its identity, and its list of sockets or components tells a plug
from a strip and a hub.

Each device has one worker with one session. A device takes one login at a time, so the search never signs in to an address
that has a worker: it wakes the worker instead. A worker polls, and between two polls it carries out commands in the order in
which they came.

A device that comes back at another address is found by the search, and its worker goes on with the new session. When another device
answers at the address of a worker, it becomes a device of its own.

Over KLAP, the crate `kasa-core` never connects to a device itself. Each session has a gate, a listener on the loopback interface
that passes one request per connection, over at most 8 connections, on to the one device of the session. It ends an answer after 1 MiB, treats a redirect as an
error, and notes when a login has sent its proof. A request that is not complete after 3 seconds is dropped. Over port 9999 the crate bounds the answer itself.

## State and commands

The state in Reeve comes only from what a device reports. A command is checked in full before anything is sent. It is sent
once, except that a device that has ended the session, and so has not taken the command, gets it again after a new login.
Then the plugin reads the state up to 6 times, half a second apart, and the command succeeds when the wanted state shows. A colour
temperature within 50 K and a hue or saturation within 1 count as shown. A change of several sockets, or of the mode and the
temperature of a radiator valve, is sent in parts, and a failure says how many parts were carried out.

A button behind a hub keeps a log of its presses with rising numbers. The first reading only notes the newest entry; later
entries with a higher number become events, whatever their time, as long as the log still holds the last entry seen. When it does
not, an entry has to be dated by the hub after every one seen. So a log that is short or empty once repeats nothing, one that starts
again at 1 loses nothing, and a hub whose clock was set back goes on. The time of Reeve plays no part. A log
counts as empty after three readings. The plugin reads as many as 10 pages of 20 entries, and leaves out an entry it does not know.

## Failure handling

| Event | Behaviour |
|---|---|
| A device does not answer | asked again after 5 seconds; offline after the second time, then asked again after 10, 20, 40 seconds and so on, up to 5 minutes |
| A device ends the session | one new login, then the request is repeated |
| The account is rejected | offline, and left alone for 30 minutes |
| A device refuses the login | offline, and left alone for 15 minutes, or until it offers the login again |
| A device answers the proof with an error, or ends a session at once | offline, and left alone for 15 minutes |
| No answer comes to a proof | offline, and left alone for 15 minutes; a device that signed in before for one minute the first time |
| Five logins to new addresses are running, or have failed within half an hour | the next new address waits until one of them has ended well |
| Five logins fail within half an hour | no new address is signed in to for the rest of it; addresses at which a device signed in within the last 30 days go on, also after a restart |
| The plugin restarts, or another replica takes over | the device is left alone for the rest of the time |
| The storage cannot be read | no device is signed in to until it can |
| The storage cannot be written | no proof is sent to a device, because each one is noted before it goes out |
| What was noted about logins is damaged | no device is signed in to for an hour, and then the notes begin anew |
| A device sends an answer without an end, or a redirect | the answer is cut off, and counts as none |
| A device offers only another login | it is named in the health and never contacted |
| An address that no device can have | refused, typed, found or behind a name |
| A device becomes offline | a line in the log, once for each reason; the plugin searches for it |
| A device behind a hub does not answer the hub | that device is offline, the others are not |
| A device behind a hub is removed | it is offline |
| A meter gives no answer that can be read | the measurements are absent, the rest is reported |
| A command to a device that is offline | it fails at once and is not sent |
| A request of a command never reached the device over the gate | the command fails and says that it was not sent |
| The clock of a hub is set back | a line in the log, once for each time |
| A command gets no answer | it fails and says that it may have been carried out; it is not repeated |
| The caller gives up a command that still waits | it is not sent |
| The instance stops during a command | the command fails and says whether it was sent |
| Reeve does not take a report | a line in the log, once until Reeve takes a report of the device again; the next poll reports again |
| More than 512 answers to one question | the search is cut off and says so |
| A strip names more than 10 sockets, or a hub more than 64 devices | offline with that reason, and asked again after 15 minutes at the latest |
| A name is longer than 64 characters | the rest of it is left out |
| More than 128 devices | the others are named in the health |

## Rules for contributors

- The e-mail and the password live in `Account`, whose debug output hides them. No message and no log line contains them.
- A failed login puts a hold on the address, which outlives the process. Every login goes through `Shared::sign_in` or
  `Worker::renewed`, and keeps to one at a time; devices lock themselves after a number of failed ones.
- Over KLAP nothing connects to a device except the gate. Over port 9999 the crate connects itself. Neither goes to an address that
  `may_be_a_device` refuses.
- Nothing about a device is taken from an announcement except its address, the port of its login and the first guess at its kind.
- Only `LegacyTransport` and `KlapTransport` of `kasa-core` are used, never `connect`, which tries every login it knows.
- An address goes through `may_be_a_device` before anything is sent to it. The name is resolved first, and the plugin connects to
  the address that was checked.
- The simulator shares no code with the plugin. Both use the cipher of port 9999 from `kasa-core`.
- `reeve-plugin.json` carries the `declared` section, written by hand. Its configuration fields and the names that
  `plugin/src/config.rs` reads are the same.
- `pluginTypeId` in the manifest is the name given to `plugin("kasa")`, and `executable` is the name of the package in
  `plugin/`.
- A device's id in Reeve is its MAC address, or its device id behind a hub, and stays the same from release to release.

## Testing

The tests of `plugin` run against simulated devices, over port 9999 and all forms of KLAP. To try the plugin by hand, start
the simulator as a program on another machine of the network, with the address of that machine: `HS110@192.0.2.40` plays an older
plug, and `KP125M@192.0.2.40` a newer one. Without arguments it lists its models.
