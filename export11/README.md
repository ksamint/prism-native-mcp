# Prism 11.2 export server

This optional Rust MCP server supports macOS Prism **11.2.0 build 110337**. It runs fixed Prism scripts on private copies. The upstream Python server and its 11.1 mutation checks remain unchanged. Both servers use the same native operation lock and refuse an outstanding recovery checkpoint.

## Run locally

Install Rust 1.90 or newer and launch a licensed copy of Prism 11 in English. Finish any activation dialogs first. From this directory run

```sh
cargo build --locked --release
./target/release/prism-export-mcp /absolute/path/to/trusted-projects
```

For an MCP client, set the command to the absolute path of that executable and pass one argument, the directory containing trusted Prism files. Use a dedicated directory under your control. Only use projects whose embedded actions and linked inputs you trust. Never include a download folder or a shared writable directory. Keep the desktop session available for Prism while it works.

## Tools

1. Call `prism11_inspect` with `{"name":"example.prism"}` for an ordered list of graph UUIDs, titles, bindings and the source SHA-256.
2. Pass `name` and the returned `sha256` to `prism11_render` to export the saved graphs. Each run uses a new private temporary directory. The server returns the path and SHA-256 hashes of the verified outputs. Copy the deliverables to permanent storage before temporary files are purged.
3. To populate a template, include a `plot` argument. Use a clean native Column document with one individual-values graph showing every column, automatic axes, no annotations, no analyses and no layouts. Set the desired symbols and summary bars in the template. Empty trailing cells are allowed. Exclusions and internal missing positions are unsupported.

Synthetic example for the optional plot argument

```json
{
  "title": "Calibration",
  "y_axis": "Response",
  "columns": [
    {"label": "Alpha", "values": [1, 2, 3]},
    {"label": "Beta", "values": [2, 3, 4]}
  ]
}
```

The server checks the graph bindings, ordered labels, counts and saved numeric CSV against the requested columns (relative tolerance 1e-12, zeros exact). An export without a plot checks graph identity and bindings. Review units, design, axis limits, labels and visibility separately. This tool neither performs inference nor validates the provenance of laboratory records.

## Recovery and tests

The output directory contains the source copy, script, Prism log, completion marker, editable project, per-graph PDF and PNG and a manifest on success. Native completion requires a fresh marker and the terminal English log message. An uncertain execution leaves the shared checkpoint in place. Stop other native work, preserve the run directory and check Prism's script log and dialogs with the operator. An export11 checkpoint is distinct from an upstream Python recovery record. Never clear a checkpoint just to retry. Automated recovery of uncertain runs is unsupported.

Run `cargo test --locked`, `cargo fmt --check` and `cargo clippy --locked --all-targets -- -D warnings`. The tests use synthetic inputs and do not launch Prism. Live validation requires a supported installation.
