# Ruse

Ruse is an open source Rust framework for building audio plugins with AI agents. Plugins are assembled from tested signal-processing blocks and must pass seven automated checks before they are packaged.

An AI agent works through ruse-mcp, a Model Context Protocol (MCP) server. From a description of the effect, the agent connects the blocks into a processing graph, builds the plugin, and packages it as a CLAP plugin or an Audio Unit. Custom processing can be written in Rust where the blocks are not sufficient.

Ruse is in public beta at version 0.3.0. Plugins build and package on macOS.

- [Overview](https://www.symbia-labs.com/ruse/)
- [Fourteen finished plugins](https://www.symbia-labs.com/ruse/plugins/examples/), free to download
- [White paper](https://www.symbia-labs.com/ruse/paper/), with test results and known limitations

## Automated checks

A plugin runs inside the host application, where a memory fault can end the session and uncontrolled feedback can reach full output level. These risks increase when code is generated and may never be reviewed.

Generated plugins are restricted to safe Rust, which excludes this class of memory fault at compile time. Each build is then tested at the limits of its parameters. Further checks cover memory allocation during processing, consistency across buffer sizes and repeatability. Plugins that fail are not packaged. [Gates](docs/gates.md) describes all seven.

## Ruse and JUCE

JUCE is the established C++ framework for plugin development, licensed by PACE under the AGPL or a commercial license. It is the appropriate choice for VST3, AUv3, Windows, Linux or custom editor windows, which Ruse does not yet support. Ruse contains no code from JUCE or any other framework, and its MIT license permits closed-source commercial use without fees.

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
- **No outside dependencies.** Ruse has no dependencies outside this repository.
- **Parameters describe themselves.** Each one carries a name, description, unit, range, curve, choices, scope and group, so a knob in a window and a tool call from an agent share one definition.
- **Many channels from the start.** A plugin can run on one channel or on sixty-four.
- **No blocking on the audio thread.** `process` never allocates, locks or blocks.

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

MIT. See [LICENSE](LICENSE). You can build and sell closed-source plugins with Ruse, as long as Ruse's copyright and license notice travel with them.
