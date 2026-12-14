# WasteHunter

Cross-platform (Windows, Linux, macOS) desktop tool, written in Rust, that finds wasted disk space, especially the
kind produced by AI coding agents and developer tooling, and lets you clean it safely.

- **Waste finder**: agent transcripts/worktrees, `node_modules`, Python venvs, Rust `target`, build output, package
  and model caches (Hugging Face, Ollama, ...), ML experiment folders, temp files, logs and dumps.
- **Danger score (0-100)** per item with an explanation (hover the score): base risk of the item type, adjusted by
  recent use and location. Levels: Safe, Low, Medium, High, Critical.
- **Untouched files**: large files not used for N days. Access times are unreliable on some systems, so the newest of
  modified/accessed time is used (it can only make a file look more recently used).
- **Cleanup**: move to trash (default) or delete permanently, with a confirmation step and protected paths.
- **Light / dark / system theme.**
- **Built-in updater**: checks GitHub Releases at start-up and can install a new version in place.

## Run

    cargo run --release            # GUI
    cargo run --release -- --cli D:\projects   # headless scan, prints results

Linux needs the usual windowing libraries (`libxkbcommon`, `libwayland`, `libgtk-3` for the folder picker).

## Releasing (what the updater consumes)

Bump `version` in `Cargo.toml`, then push a tag: `git tag v0.2.0 && git push --tags`. The release workflow builds all
platforms and attaches `wastehunter-<tag>-<target-triple>.(zip|tar.gz)`. The updater needs the repository's releases
to be publicly readable.

## Status

Only developed and tested on Windows so far; Linux and macOS are built by CI but untested by hand.
Not implemented yet: duplicate-file detection.
