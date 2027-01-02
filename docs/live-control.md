# Live control

A plugin running in a host can be read and set from outside the host while it plays.
This reaches plugins in hosts that offer no other way in: DaVinci Resolve's scripting
API, for one, has nothing for the Fairlight mixer's plugins.

## How it works

When a host creates an instance of a RUSE plugin, AU or CLAP, the instance:

1. listens on a free port on 127.0.0.1, and
2. writes `~/Library/Application Support/RUSE/instances/<pid>-<port>.json`, readable only
   by you, with the plugin's name, the host process, the port and a random token.

Some hosts run plugins in a sandbox that refuses a listening port. Logic's Audio Unit process
can be one. There the instance listens on a Unix socket in the same folder, `<pid>-s0.sock`, and
its file is `<pid>-s0.card`, with the socket's path under `socket`. The token and the requests
are the same. Ruse 0.3.0's tools don't list these instances. When an instance can't listen at all,
it runs without live control and writes the reason to
`~/Library/Application Support/RUSE/live-control.log`.

When the host removes the instance, the listener stops and the file is deleted. A file
left by a host that crashed is deleted the next time `live_instances` looks.

The instance's id is the file's name without `.json`: the host's process id and the port.
Two instances can't hold one port, so ids stay unique across all the plugins in a host.
Read an id from the list rather than building one. Plugins packaged with RUSE 0.3.0 count
from 0 instead of using the port, and each plugin counts for itself, so two different
plugins in one host can claim the same id and only the later one is listed. Package them
again to fix that.

Writes go through `ParamSet::set_plain_ch`, the same control-side path as the host's
own, and the plugin reads them at its next block. The listener never touches the audio
thread.

After each write the Audio Unit tells the host the parameter changed
(`AUParameterListenerNotify`), as a plugin's own window would. That matters: DaVinci
Resolve 21.1.2 saves the values it was told about, not the plugin's, so without it a
value set from outside played but was gone when the project was reopened.

The CLAP plugin calls the host's `request_flush` after each write, then sends the new
value as a parameter event in its next `process` or `flush`, the two places CLAP takes a
plugin's own changes. This is tested against a host written for the tests, not yet in a
CLAP host such as REAPER or Bitwig.

## Tools

| Tool | What it does |
|---|---|
| `live_instances` | Every running instance: id, plugin, host, process and label |
| `live_get` | One instance's parameters with their values, units and ranges |
| `live_set` | Sets parameters: knobs in their units, choices by name or index, toggles as true or false. `channel` writes one channel of per-channel parameters. Replies with every value read back |
| `live_label` | Names an instance, for example after its track |

An instance is named by its id, its label, or its plugin's name when only one of it
is running. With two of the same plugin running, label each one after its track:

```
live_instances
live_label {"instance": "4211-52144", "label": "Dialogue"}
live_set   {"instance": "Dialogue", "values": {"low_cut_hz": 90, "presence_db": 2.5}}
```

The token stays in the file: replies never include it, so it doesn't end up in an
agent's context or logs.

## The protocol

One JSON object per line over TCP, one reply per line. Every request carries the token
from the instance's file.

```
{"token": "...", "op": "get"}
{"token": "...", "op": "set", "values": {"gain": -3.5, "shape": "shelf"}, "channel": 0}
{"token": "...", "op": "label", "label": "Kick"}
```

Each reply has `ok`, the instance's card, and `state`: the same parameter description
`describe` returns. A refused value is listed under `errors` and the rest are applied.
`ruse_core::remote::instances()` and `find()` do the same from Rust.

A plugin can answer more ops through `Plugin::extension`, which returns an `Extension`:
its `handle` gets any op the instance doesn't know, and its `save` and `load` carry bytes the
host keeps with the project beside the parameter values (`ruse_core::state::save_with`).

## Plugin Host: any Audio Unit

`examples/plugin-host-au` is a RUSE effect, `aufx Phst Symb`, that runs another Audio Unit
inside it. Put it in a host's insert, load an effect into it, and an agent reaches every
parameter of that effect by name, in a host such as Resolve that gives no other way in.

You can choose the effect yourself too. Open Plugin Host's window in the host, search for an
effect by name or maker, and press Return or Load. The effect's own window opens beside it. The
same window opens that window again, bypasses the effect, swaps it or removes it, and shows what
an agent loaded.

| op | request | reply |
|---|---|---|
| `units` | `{"op":"units","match":"eq"}` | installed effects, with their codes |
| `load` | `{"op":"load","unit":"AUNBandEQ"}` | the loaded effect and its parameters |
| `loaded` | `{"op":"loaded"}` | the loaded effect, or null |
| `params` | `{"op":"params"}` | every parameter, with range, unit, choices and value |
| `inner_get` | `{"op":"inner_get","param":"Gain 1"}` | one value |
| `inner_set` | `{"op":"inner_set","param":"Gain 1","value":-3}` | the value read back, and `confirmed` |
| `show` | `{"op":"show"}` | opens the effect's own window, in a window of its own beside the host |
| `hide` | `{"op":"hide"}` | closes it |
| `bypass` | `{"op":"bypass","on":true}` | passes the audio around the effect |
| `chooser` | `{"op":"chooser"}` | the loaded effect and whether it is bypassed, for the window |
| `unload` | `{"op":"unload"}` | |

Plugin Host opens the effect, and answers every request that reaches it, on the host's main
thread, since many effects tie their window to the thread that opened them. When the host keeps
that thread busy for 10 seconds, the request is refused and nothing changes. While an effect
loads, a second request is refused. Try again in a moment.

A parameter is named by its id, its exact name, or the one name that contains the text. A
value is a number, a choice's name, or true and false. The `live_host` tool sends these.

When an effect in a project doesn't open, such as one that isn't installed, Plugin Host keeps its
saved settings and gives them back to the host at the next save. `chooser` then names it under
`waiting`.

When the host saves the project, Plugin Host saves the effect's codes and its whole state (its
class info, as the effect gives it to any host). When the project opens, Plugin Host loads the
effect again and restores that state. After each change made over live control it tells the host
the state changed, so a host that caches the state reads it again.

Resolve 21 reads the state once, when the plugin is inserted, and restores only that copy and the
parameter values. So Plugin Host also keeps the state in a file,
`~/Library/Application Support/RUSE/plugin-host/<slot>.state`, named by its Slot parameter, a
number each instance picks at random. The host saves Slot with the other values; when a project
reopens and Slot comes back, Plugin Host loads the effect from that file. Leave Slot alone. A
duplicated track shares its Slot, and so its file, until one of them is given a new effect.

Each save and load goes to `~/Library/Logs/RUSE/plugin-host.log`.

Build and install it with `zsh examples/plugin-host-au/bundle.sh`. The `live_host` tool needs
RUSE 0.3.0 or later. Plugin Host runs effects of up to
8 channels, and won't load itself. Its own Bypass parameter passes the audio around the effect. It reports the effect's latency and tail to the host as its own, and tells the host when they change.

## Turning it off

Set `RUSE_REMOTE=0` in the host's environment and no instance in it listens.
