# Export and Install the Shipped Plugin Catalog

Use this kit for the exact `openai-bundled` source that ships in the macOS app, before any first-launch selection. `openai-bundled.zip` retains the original marketplace name, hidden manifests, executable modes and native bundles. `source.json` identifies the source app; `SHA256SUMS` covers the archive, this recipe, the source identity and the notices. No profile, downloaded packages, NodeREPL runtime or desktop CLI are included.

## Export

From `codex-rs/` on macOS with Python 3.11+:

```bash
python3 scripts/pack-desktop-marketplace.py
```

For the merged ChatGPT desktop bundle, use `python3 scripts/pack-desktop-marketplace.py --app /Applications/ChatGPT.app`. Builds `30866` and `40556` both have twelve source entries. Their first-launch selections differed. Use the separate `chatgpt-assets-40556` kit for the Computer Use adapter, signed native service and selected runtime dependencies. The examples below register only the original source catalog.

The packer checks the app's signature, identifier and signing team before reading its catalog. It writes a new `desktop-shipped-<build>` directory under `~/Downloads/Codex/`. Use `--app` or `--output-dir` to change the paths. It does not start the app, inspect a CLI profile or replace an existing export.

## Install a Selected Plugin

Run this **once from the delivered kit directory** with the custom `codex` on `PATH`. Set `CODEX_HOME` to an absolute path first if you want a separate profile. The commands verify the kit, extract to a fresh stable directory, register the stock marketplace, then install only LaTeX. The subshell stops before installing if registration fails.

```bash
(
  set -eu
  shasum -a 256 -c SHA256SUMS
  export CODEX_HOME="${CODEX_HOME:-$HOME/.codex}"
  target="$CODEX_HOME/imports/desktop-shipped"
  mkdir -p "$CODEX_HOME/imports"
  mkdir "$target"
  /usr/bin/ditto -x -k openai-bundled.zip "$target"
  codex plugin marketplace add "$target/openai-bundled"
  codex plugin add latex@openai-bundled
  codex plugin list --json
)
```

Keep the extracted directory: marketplace registration stores its path. For later selections use `codex plugin add NAME@openai-bundled` without extracting again. If this profile already registers `openai-bundled` at a different path, the custom CLI refuses to replace it. Do not remove a desktop-managed registration to install this copy.

## What the Archive Establishes

Build `4753` ships six entries: Browser, Chrome, Computer Use, LaTeX, Record & Replay and Sites. Their presence is not activation. Sites declares a connector the custom CLI does not load; the browser packages still need their backends. The separate first-launch kit contains the staged variants and additional downloaded assets.

For Computer Use `1.0.857`, the shipped and first-launch plugin trees contain byte-identical native files. The staged plugin adds a variant field to its manifest. Installing either copy does not change which process calls the native service: the observed direct custom CLI request returned `-10000: Sender process is not authenticated`, not application state.
