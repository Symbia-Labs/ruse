# RUSE documentation

| Page | Covers |
|---|---|
| [Getting started](getting-started.md) | Installing RUSE, making a workspace, connecting an agent and building a first plugin |
| [Tools](tools.md) | The MCP tools, the `ruse-mcp` commands, and the files a plugin is made of |
| [Graph format](graph-format.md) | Describing a plugin as a graph: nodes, arguments, expressions, modulators and meters |
| [Blocks](blocks.md) | Every block with its arguments, ranges and defaults |
| [Gates](gates.md) | The seven checks every plugin must pass, and what they do not cover |
| [Packaging](packaging.md) | Building CLAP and Audio Unit bundles, installing them, and sharing a plugin |
| [Live control](live-control.md) | Reading and setting a plugin's parameters while it runs in a host, from an agent |
| [Examples](examples.md) | The plugins RUSE ships, and things to ask an agent about each |
| [Architecture](architecture.md) | The crates, the plugin contract, the graph runtime and the format wrappers |

[Graph format](graph-format.md) and [Blocks](blocks.md) are generated from the code by `ruse-mcp docs`, and are the same text an agent reads through `list_blocks`.
