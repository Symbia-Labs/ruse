# Changelog

Each release lists what changed for people building plugins with RUSE. A change that needs work on your side, such as a renamed block argument or a new manifest format, is marked **Breaking** and says what to do.

## Unreleased

### Framework

- Instruments go through the same tools as effects. `create_plugin` with `"type": "instrument"` makes a plugin that plays MIDI and has no audio input. It starts as a playable sine synth in `dsp.rs`, where `State::midi` gets each message with the frame it falls on, and `write_dsp` takes it from there. A graph still has no MIDI input or voices, so an instrument needs its own `dsp.rs`. A plugin's type is fixed once it is made.
- The gates play notes. An instrument passes the same seven gates as an effect, with notes in place of a test signal, and an eighth, `plays_notes`: it is silent until a note, starts it no earlier than its frame, sounds on at least one key, and stops when told to.
- `render` takes `notes` for an instrument, such as `36,38:0.5,60:1:0.25:100` for a key, a start, a length and a velocity. The render program has the same as `--notes`.
- `ruse-web`, a new crate, runs a plugin as a WebAssembly module, such as in a browser's audio worklet. `ruse_web::export_web!(MyPlugin)` is the whole wrapper, the module imports nothing, and it handles effects and instruments of one or two channels. `examples/kit-808-web` builds RUSE 808 with it. `package_plugin` makes no web builds.
- `ruse-synth`, a new crate, holds parts for synthesizer voices that run one sample at a time: a band-limited oscillator, noise and slow drift, resonant diode and transistor ladder filters and a transconductance filter, an envelope, a string-machine ensemble, a 2x decimator, the keys that are down, voice allocation and a queue for MIDI. `examples/bass-303`, a 303-style bass with slides and accents, is made of them, and `examples/bass-303-web` runs it in a browser. `examples/mono-mini` is a second one: three oscillators, noise and feedback into a transistor ladder, with two envelopes, glide and modulation. `examples/mono-mini-web` is its browser build. `examples/poly-six` is the first with chords: six voices for pads, with a string ensemble and a reverb, and `examples/poly-six-web` runs it in a browser. `examples/mono-101` is one voice for sequences: a saw, a pulse, a sub oscillator and noise into the transconductance filter, with one envelope, and `examples/mono-101-web` is its browser build.
- Live control lists every plugin in a host. Two different RUSE plugins in one process could claim the same instance id, and the later one overwrote the earlier one's file, so the earlier one dropped out of `live_instances`. Removing either plugin then deleted the file for both. An id is now the process id and the instance's port, such as `4211-52144`. Plugins packaged with 0.3.0 keep the old ids until you package them again.
- Plugin Host 0.2.0 has a window. Open it from the host to search the installed effects by name or maker, load one, open its own window, bypass it, swap it or remove it. Before, only live control could load an effect. In the search field the up and down arrows move through the list and Return loads. A plugin of your own that runs another effect gets the same window with `window: chooser` in `ruse_au::export_au!`.

- Plugin Host 0.2.1 opens, shows, saves and closes the effect it runs on the host's main thread. Before, an effect loaded over live control, or brought back from its state file, opened on another thread. Effects made with JUCE or Qt take that thread as their window's thread, and the host's main thread could then hang: on a swap of Guitar Rig 6 in Logic Pro 13, and when the window of UAD Pultec EQP-1A Legacy opened in LUNA 3.1. A request that finds the main thread busy for 10 seconds is refused and changes nothing. `ruse_au::main_thread` is the same for a plugin of your own that uses `ruse_au::host`.
- Plugin Host keeps an effect's settings in more cases. A swap could save the old effect's name with the new effect's settings. A project whose effect did not open, such as one that isn't installed, lost that effect's settings when it was saved again.
- Live control works where the host's sandbox refuses a listening port, as the Audio Unit process that Logic uses can. The instance then listens on a Unix socket, and its file ends in `.card`. Only this version's tools list those instances, so build `ruse-mcp` again, and package your plugins again. An instance that can't listen at all says why in `~/Library/Application Support/RUSE/live-control.log`.

### Packaging

- `package_plugin` packages instruments, as CLAP and as an Audio Unit music device (`aumu`), and puts `instrument` among the plugin's features. `ruse-au-verify` and `ruse-clap-verify` play notes to an instrument. `ruse-au-verify` takes the component's type as an optional last argument, and `aufx` is the default.
- The CLAP wrapper takes notes. An instrument has a note port that accepts CLAP notes and MIDI, both reach `Plugin::midi` at the frame they fall on, and it has no audio input port. Note expressions and per-note modulation are left out, a choke of one key arrives as a note off, and the wrapper sends no note-end events.
- An instrument's `manifest.json` is format 2 and has a `type`. An effect's stays format 1, so earlier versions still read it.
- RUSE 808 is now a plugin like the others, with a manifest, and `package_plugin` builds it for both formats. `examples/kit-808-au/bundle.sh` is gone. Its sound, its Audio Unit codes and its parameter ids are the same as before.
- A plugin can use crates of its own. `package_plugin`, `update_plugin` and `set_graph` rewrite the plugin's `Cargo.toml`, and they now keep the entries you added under `[dependencies]`. Before, they dropped them and the plugin stopped building.

### Known limits

- Instruments are tested by the gates, the verifiers and `auval`, not yet in a DAW.

## 0.3.0 (2026-12-27)

An agent can now read and set the parameters of a plugin while it plays inside a host, and Plugin Host extends that to any Audio Unit effect. Package your plugins again with this version: Audio Units packaged with 0.2.0 or earlier and Xcode 27 may not load on macOS 27.

### Framework

- Live control. Each running instance of a RUSE plugin, AU or CLAP, listens on its own port on 127.0.0.1 and lists itself in `~/Library/Application Support/RUSE/instances/`, so an agent can read and set its parameters while it plays, in hosts that give no other way in (DaVinci Resolve's Fairlight page has no API for plugin parameters). Four new tools: `live_instances`, `live_get`, `live_set` and `live_label`. Writes go through the same control-side path as the host's, never the audio thread, and both formats tell the host about each write so its copy matches the plugin's. The file is readable only by you and every request carries its token. `RUSE_REMOTE=0` in the host's environment turns it off. See [docs/live-control.md](docs/live-control.md). Plugins pick it up when they are packaged again.
- Plugin Host (`examples/plugin-host-au`, `aufx Phst Symb`) runs another Audio Unit inside a RUSE plugin, so live control reaches any effect, Apple's and third parties', in a host like Resolve. Load one, then read and set its parameters by name with the new `live_host` tool. The host's project save keeps the effect and its whole state. The hosting code is `ruse_au::host`.
- `Plugin::extension` lets a plugin answer live-control ops of its own and save bytes beside its parameter values. Both wrappers keep those bytes with the project; states saved before still load.

### Packaging

- Packaged plugins load on macOS 27. The Xcode 27 linker can start a library's string pool 4 bytes off an 8-byte boundary, and macOS 27 refuses to load that library, although macOS 26 accepts it. `package_plugin` now pads the library before it signs the bundle, and the scripts that build RUSE 808 and Plugin Host do the same through the new `ruse-mcp align FILE`. Package a plugin again to fix it.
- The repository names its Rust version in `rust-toolchain.toml`, which rustup reads.

### Known limits

- Plugin Host is tested with Apple's AUNBandEQ in DaVinci Resolve 21.1.2. Third-party effects and other hosts are untested. It loads Audio Unit effects of up to 8 channels, not instruments or VST plugins.
- Live control in the CLAP wrapper is tested against a host written for the tests, not yet in a CLAP host such as REAPER or Bitwig.

## 0.2.0 (2026-10-19)

Six new blocks, six new kinds of node with subgraphs among them, sidechain input in both wrappers and six new examples. A graph can now split the signal into bands, oversample a shaper, run a filter inside a feedback loop, follow the level of any point in the graph, and generate tones and noise.

### Framework

- An envelope modulator follows the level of the plugin's input, with its own attack and release, and any argument can read it like an LFO. Auto-wah, level-driven saturation and envelope filters are now graphs, with no code to write: `{"id": "env", "shape": "envelope", "attack_ms": 5, "release_ms": 120}`. With `"source"` it follows the sidechain or a tap instead.
- A feedback node runs any node in a loop, so a filter, a saturator or anything else can sit inside the feedback path: `{"feedback": {"node": ..., "gain": "repeats", "delay_ms": "sync(0.75)"}}`. Dub echoes, filtered and saturated feedback and feedback shimmer are now graphs. A loop can be as short as one sample: one under 32 samples runs its node one sample at a time, so combs, resonators and Karplus-Strong strings are graphs too, with `"delay_ms": "1000 / note(57)"`. The loop gain reaches 0.999, so a string can ring.
- `oscillator`, a tone generator: sine, triangle, and band-limited saw, square and pulse, with a frequency any expression can set, such as `note(57)`. It replaces the signal or adds to it. `stereo_phase` starts each channel further round the cycle, for a ring modulator or tremolo that moves across the stereo field. A generator's tail never ends, and tails now add without overflowing.
- `noise`, white, pink or brown noise at a set RMS level, replacing the signal or added to it, with a width from one noise in every channel to a different noise in each. It is seeded, so two instances match.
- A multiply node gives its nodes the same input and multiplies their outputs. With an oscillator in one, it is a ring modulator, or amplitude modulation with the oscillator's offset at 1: `{"multiply": [{"chain": []}, {"block": "oscillator", "args": {"freq_hz": "carrier"}}]}`.
- Subgraphs: a named piece of graph with its own arguments, used as a node with `{"subgraph": "parametric_eq", "args": {"low_gain_db": "bass"}}`. A graph can declare its own under `"subgraphs"`, and one can use another. RUSE ships `parametric_eq`, a four-band equalizer of filter blocks.
- `reverb`, a feedback delay network reverb with size, decay time, pre-delay, damping, diffusion, modulation and stereo width. `freeze` holds the tail without loss and keeps new input out, for pads and drones. `early` sets the level of a dozen early reflections that spread with size and differ in each channel. It outputs only the reverb, like `delay`, so give the node a mix.
- A split node divides the signal into two to four bands with Linkwitz-Riley crossovers at 24 or 48 dB per octave, runs each band through its own node and adds them back flat. A dynamics block in each band makes a multiband compressor: `{"split": {"freqs": ["low_x", "high_x"], "bands": [node, node, node]}}`. Crossovers can follow parameters and modulators, and bands with different latency are lined up.
- An oversample node runs any node at 2, 4 or 8 times the sample rate through linear-phase half-band filters, so a clipper or saturator inside it stops folding its harmonics back as aliases: `{"oversample": {"factor": 4, "node": {"block": "shaper", "args": {"curve": "hard", "drive_db": "drive"}}}}`. It is flat to 20 kHz at 48 kHz and adds 32, 38 or 40 samples of latency, which the plugin reports.
- `limiter`, a brickwall peak limiter with input gain, ceiling, release and lookahead. It ramps the gain down ahead of each peak so no sample goes over the ceiling, and leaves anything under it untouched. It reports its gain reduction as a meter.
- `bitcrusher`, lower resolution and a slower sample clock on purpose, with optional TPDF dither that stops when the input goes silent. Bits can be fractional, so both settings can follow a parameter or a modulator.
- `pitch_shift`, a shifter of up to two octaves either way in semitones and cents, made of two sweeping taps on a delay line that take turns. With a mix it is a harmonizer, an octaver or a detuned double. Its `formant` argument keeps a voice's formants where they were, so a shifted singer still sounds like the same person: linear prediction measures the envelope of the input and of the shifted sound every 5 ms, and two lattice filters swap one for the other. On a synthetic sung vowel shifted a fifth up or an octave either way, it brings the formants 72 to 81% of the way back.
- A tap node marks a point an envelope can follow, with `"source"` set to the tap's name: `{"tap": {"name": "ess", "node": {"block": "filter", ...}}}`. The signal passes it unchanged, and the envelope hears what the tap's optional node makes of it. A tap in a split band hears only that band, so a de-esser or a band that ducks another is a graph. A tap cannot sit inside an oversample node or a feedback loop.
- Sidechain input. `Plugin::process_with_sidechain` gives a plugin with a second input bus the audio on it. The CLAP wrapper offers that bus as a second input port, and the Audio Unit as a second input element, which auval validates. In a graph, an envelope with `"source": "sidechain"` follows it and the dynamics block's new `key` argument compresses by it, so a kick on the sidechain can duck a bass. A graph that listens to a sidechain gets the bus without asking. Blocks receive the sidechain through `Block::key`.
- A graph plugin reports its real tail to the host. It used to report none, because the graph only read the parameters once audio ran, and a host asks before that, so it could cut off a delay's repeats at the end of a bounce. The tail now follows the parameters as they change. A graph plugin picks this up the next time it is changed or packaged, which regenerates its code.

### Examples

- Six new examples, each a graph that shows one of the new parts at work: Multiband Compressor (`split`), Ducker (the sidechain), Ring Mod (`multiply` and `oscillator`), Clean Clipper (`oversample`), Maximizer (`limiter`) and De-Esser (a tap inside a split band). Each passes the gates and packages as an Audio Unit and a CLAP plugin, and CI validates every Audio Unit with auval.

### Gates

- **Breaking:** `finite_at_extremes` also fails a plugin that some combination of settings makes more than 30 dB louder than its input. It tries every combination of parameter limits and 24 settings in between, with noise and a 55 Hz sine at -18 dBFS. Several delays with feedback in one chain could pass the old gate and still run far past full scale. A plugin that fails now names the settings that did it. Give later feedback stages less feedback, lower the top of a range, or end the chain with a limiter.
- A plugin with a sidechain is run with noise in it, and `finite_at_extremes` tries each case with the sidechain silent and with full-scale noise.

### Tools

- `render` takes `sidechain`, a test signal, or `sidechain_wav`, a file, to play into a plugin's sidechain. The CLAP check in `package_plugin` processes a sidechain when the plugin has one.
- `ruse-mcp setup AGENT` prints the settings that connect an agent to your workspace, with your own paths filled in. It knows Claude Code, Claude Desktop, Codex, Gemini CLI, OpenCode, Cursor and VS Code. `ruse-mcp new` now points to it.
- The server's instructions and the `list_blocks` description name the new blocks and nodes, so an agent knows to reach for them before writing code.

### Docs

- Getting started covers adding `~/.cargo/bin` to your PATH when Rust came from Homebrew.
- Examples describes all ten examples with their measured results. Architecture covers the new nodes and the sidechain in both wrappers.

### Known limits

- Packaging and installing work on macOS only. VST3 and Audio Unit v3 are not built.
- `package_plugin` packages effects only. The oscillator and noise make sound, but with no MIDI input a graph cannot make an instrument yet.
- Parameter changes take effect at the start of each block, so automation is not sample-accurate.
- In a graph, a per-channel parameter reads as its value for channel 0.
- The dynamics block's `key` takes the input or the sidechain, not a tap. An envelope can follow a tap.
- `formant` on the pitch shifter suits voices. A pure tone has no formants apart from its pitch, so on one the setting lowers the level.
- There is no editor window.

## 0.1.0 (2026-10-16)

The first public beta. Plugins build and package on macOS.

### Framework

- The `Plugin` trait: channel layouts from 1 to 64 channels, parameters that apply to every channel or to each channel on its own, saved state, latency and tail.
- A CLAP wrapper, and an Audio Unit v2 wrapper that serves effects and instruments that take MIDI.
- `ruse-blocks`: nine DSP blocks (`gain`, `filter`, `onepole`, `shaper`, `dynamics`, `delay`, `tremolo`, `stereo` and `harmonic_eq`), an expression language that binds block arguments to parameters, low-frequency modulators, and a graph runtime that compensates for latency.
- Seven gates every plugin must pass: channel layout, described parameters, finite output at every parameter extreme, no allocation in `process`, identical output from two instances, output independent of the host's block size, and no subnormal numbers.

### Tools

- `ruse-mcp`, an MCP server with twelve tools to create, build, check, render and package plugins.
- `ruse-mcp new DIR` creates a workspace for your own plugins, apart from the RUSE checkout.
- `ruse-mcp call TOOL ARGS` runs one tool from the shell.
- `package_plugin` builds CLAP and Audio Unit bundles, loads each the way a host does and runs its checks, and installs it and runs Apple's `auval` when asked.

### Examples

- `warm-saturator`, `bus-compressor` and `harmonic-eq`, built from blocks.
- `kit-808`, an 808-style drum machine written by hand, which runs as an Audio Unit instrument and is packaged by a script.

### Manifest format

- `manifest.json` carries `"format": 1`. A manifest without it is read as format 1.

### Known limits

- Packaging and installing work on macOS only. VST3 and Audio Unit v3 are not built.
- `package_plugin` packages effects only. There are no generator blocks yet, so a graph cannot make an instrument.
- The shaper does not oversample, so it aliases at high drive.
- Parameter changes take effect at the start of each block, so automation is not sample-accurate.
- In a graph, a per-channel parameter reads as its value for channel 0.
- There is no editor window.
