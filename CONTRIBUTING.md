# Contributing to frecov

Thanks for helping. frecov handles people's only copy of their data, so two rules come
before everything else:

1. **Never write to the source.** Sources are opened read-only (`device.rs`), and
   `safety.rs` refuses output folders on the drive being recovered. Keep it that way.
2. **Never present another file's bytes as recovered data.** Clusters that now belong to
   another file are written as zeros, and damage is reported, not hidden.

## Getting started

```powershell
git clone https://github.com/medtty/fileRecov
cd fileRecov
cargo test
cargo run --release --bin frecov-gui
```

Windows is the main platform (raw disk access, the GUI, elevation). The library and CLI
also build and test on Linux: `cargo test --no-default-features`.

## Before opening a pull request

```powershell
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
```

CI runs the same commands, plus `cargo doc --no-deps` with warnings as errors.

To check a GUI change by eye without clicking through it, debug builds read a few
environment variables (see `src/bin/frecov-gui/app/demo.rs`), for example:

```powershell
$env:FRECOV_DEMO_SCAN = "quick"; $env:FRECOV_DEMO_AFTER = "preview:photo.jpg"
cargo run --bin frecov-gui
```

## Where things live

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). In short: filesystem readers in
`src/fs/`, signatures and carving in `src/carve/`, file checking and repair in
`src/repair.rs`, CLI in `src/main.rs`, GUI in `src/bin/frecov-gui/`.

## Adding a carve signature

1. Add an entry to `SIGS` in `src/carve/sigs.rs` with the header bytes and an
   `end`/size function that parses the format to find the file's real end.
2. Add the type to the fake-disk test in `tests/carve.rs`.
3. If the format can be checked or repaired, add it to `src/repair.rs` with a test that
   builds an intact, a truncated and a corrupted sample.

## Testing on real drives

Use a spare card or stick, or better, an image of one (`frecov image`). Never attach
recovered files or images that contain personal data to issues or pull requests.
