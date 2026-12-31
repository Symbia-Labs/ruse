# RUSE

RUSE is a Rust framework for audio plugins. Imagine the plugin you want, and collaborate with an agent to build it, refine it, and package it in CLAP or AU through RUSE's MCP tools. You never have to deal with the code if you don't want to.

- **Musicians.** Describe the effect you hear in your head, and an agent turns it into a plugin you can load in Logic or any other Audio Unit or CLAP host, with no code to write.
- **Sound designers.** Build the exact processor a sound needs from tested DSP blocks, on anything from mono to 64 channels for surround and immersive work.
- **Commercial plugin developers.** Ship closed-source CLAP and Audio Unit plugins in memory-safe Rust with no licence fees, and have every build validated automatically, including Apple's auval.

All of RUSE is new code, with nothing forked or ported from JUCE or any other framework. The aim is to replace JUCE.

JUCE has been the standard way to build audio plugins for twenty years. It is written in C++, owned by PACE since 2020, and licensed under the AGPL or a paid commercial licence. It was designed for a person writing C++ by hand.

RUSE is designed for human and AI collaboration. Every plugin begins as a manifest, a single file that lists its controls and its signal path. You and your agent edit the manifest together, and RUSE generates the code. Before any plugin can be packaged, it has to pass the same automated checks for faults such as dropouts and runaway output levels, so it is safe to load even when nobody has read its code. It is written in Rust. Before a Rust program runs, its compiler checks how every part of it uses memory and shares data between threads, and code that passes those checks, which Rust calls safe code, is guaranteed to use memory correctly and to keep shared data intact. That matters for plugins. A plugin runs inside the host, so a memory fault in one plugin takes down the whole session, and a plugin's audio and its controls run on separate threads that share data constantly. RUSE plugins use only safe Rust, so the compiler proves this for every plugin, whether a person or an agent wrote the code. It is MIT licensed, so a commercial plugin built on RUSE pays no licence fee.

RUSE is in public beta at version 0.3.0. Plugins build and package on macOS, as CLAP plugins and Audio Units.

## Quick start

```
git clone https://github.com/Symbia-Labs/ruse
cd ruse
cargo install --path crates/mcp
ruse-mcp new ~/my-plugins
cd ~/my-plugins
ruse-mcp setup claude-desktop
```

If your shell reports `command not found: ruse-mcp`, add `~/.cargo/bin` to your PATH as the [install notes](docs/getting-started.md#install) describe.

The last command prints what connects Claude Desktop to your workspace, with your own paths filled in. For another agent, give `setup` its name from this table:

| Agent | Name | Setup |
|---|---|---|
| Claude Code | `claude-code` | [One command](docs/getting-started.md#claude-code) |
| Claude Desktop | `claude-desktop` | [Config file](docs/getting-started.md#claude-desktop) |
| ChatGPT, through Codex | `codex` | [Codex config file](docs/getting-started.md#chatgpt-and-codex) |
| Gemini CLI | `gemini` | [One command](docs/getting-started.md#gemini-cli) |
| OpenCode | `opencode` | [Config file](docs/getting-started.md#opencode) |
| Cursor | `cursor` | [Config file](docs/getting-started.md#cursor) |
| VS Code with GitHub Copilot | `vscode` | [Config file](docs/getting-started.md#vs-code-with-github-copilot) |
| Any other MCP client | | [Command and environment](docs/getting-started.md#other-clients) |

Ask it for a plugin, such as a tilt equalizer with one knob. [Getting started](docs/getting-started.md) has the full walkthrough.

## What is in it

- **Seventeen MCP tools** to create, build, check, render and package plugins, and to set a running plugin's parameters from outside its host, including plugins it runs inside Plugin Host. Every tool also runs from the shell.
- **Fifteen DSP blocks** and a graph format, so most plugins need no code: filters, a parametric and a harmonic equalizer, a compressor, gate and expander, a brickwall limiter, saturation, a bitcrusher, delay with chorus and flanger, reverb with freeze and early reflections, a pitch shifter with formant control, tremolo, mid/side, and tone and noise generators. See [blocks](docs/blocks.md).
- **Nodes that arrange the blocks**: chains, parallel and multiplied branches, bands split by Linkwitz-Riley crossovers, oversampling for clean saturation, feedback loops down to one sample for filtered echoes and plucked strings, and taps an envelope can follow. LFOs and envelope followers drive any argument. See [graph format](docs/graph-format.md).
- **Sidechain input** in both formats, so a kick can duck a bass or a voice can duck music.
- **Instruments** that play MIDI, made and packaged with the same tools as effects.
- **Seven gates** every plugin must pass before it can be packaged, and an eighth for instruments, covering allocation on the audio thread, output at every parameter limit, repeatability, block-size independence and more. See [gates](docs/gates.md).
- **CLAP and Audio Unit packaging** that loads each bundle the way a host does and checks it, then installs it and runs Apple's `auval`. See [packaging](docs/packaging.md).
- **Plugins from 1 to 64 channels**, with parameters that apply to every channel or to each one on its own.
- **Ten examples**: a saturator, a bus compressor, a harmonic equalizer, a multiband compressor, a sidechain ducker, a ring modulator, an oversampled clipper, a maximizer, a de-esser and an 808-style drum machine. See [examples](docs/examples.md).

## Goals

- **MCP is how plugins get made.** The agent and the framework's tools carry the whole job of designing and building a plugin. MCP hooks inside a finished plugin come second.
- **All new code.** RUSE has no dependencies outside this repository.
- **Parameters describe themselves.** Each one carries a name, description, unit, range, curve, choices, scope and group, so a knob in a window and a tool call from an agent share one definition.
- **Many channels from the start.** A plugin can run on one channel or on sixty-four.
- **A quiet audio thread.** `process` never allocates, locks or blocks.

## Not built yet

- VST3, Audio Unit v3 and packaging on Windows and Linux.
- MIDI input and voices in a graph. An instrument's sound is written in `dsp.rs`, as RUSE 808's is.
- Convolution, spectral processing, pitch detection, and loudness and spectrum meters.
- Sample-accurate automation, and per-channel parameters inside a graph.
- An editor window.
- Linked instances, where many one-channel inserts attach to one shared plugin, for hosts without wide channel support.

[CHANGELOG.md](CHANGELOG.md) has the full list of what each release holds and its known limits.

## Documentation

[docs/](docs/README.md) covers the tools, the graph format, every block, the gates, packaging, the examples and the architecture.

## Contributing

Bug reports, block requests, examples, new blocks and fixes are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) explains how. Report security problems privately, as [SECURITY.md](SECURITY.md) describes.

## License

MIT. See [LICENSE](LICENSE). You can build and sell closed-source plugins with RUSE, as long as RUSE's copyright and license notice travel with them.
