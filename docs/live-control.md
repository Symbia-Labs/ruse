# Live control

A plugin running in a host can be read and set from outside the host while it plays.
This reaches plugins in hosts that offer no other way in: DaVinci Resolve's scripting
API, for one, has nothing for the Fairlight mixer's plugins.

## How it works

When a host creates an instance of a RUSE plugin, AU or CLAP, the instance:

1. listens on a free port on 127.0.0.1, and
2. writes `~/Library/Application Support/RUSE/instances/<pid>-<n>.json`, readable only
   by you, with the plugin's name, the host process, the port and a random token.

When the host removes the instance, the listener stops and the file is deleted. A file
left by a host that crashed is deleted the next time `live_instances` looks.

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
live_label {"instance": "4211-0", "label": "Dialogue"}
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

## Turning it off

Set `RUSE_REMOTE=0` in the host's environment and no instance in it listens.
