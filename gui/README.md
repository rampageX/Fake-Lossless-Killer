# Fake Lossless Killer (Windows GUI preview)

Native Rust GUI, using the original lossless-checker PCM and DSD detector (no CLI subprocesses).
Extract the ZIP, run fake-lossless-killer.exe, select a music folder and choose Quick or Full analysis.

- Quick: sample N evenly spaced files per direct directory; all sampled files must trigger a selected Fake finding.
- Full: analyze all supported files per directory; Fake / all candidate files must meet the configured threshold. Errors and inconclusive files never become Fake.
- Strong PCM cutoff alerts and DSD suspicious are included by default. Narrowed and upsampled are optional. No finding proves source provenance.
- Scan entirely in background; stopping waits for currently running file analyses. Reparse points / junctions are not followed.
- Expand a result folder to view all candidate tracks, including unsampled tracks. Double click or use Spek to open (configure Spek.exe separately). Right-click the folder to open, recheck fully, or delete.
- Delete moves to Recycle Bin by default. Permanent removal is explicit and requires typing DELETE. Root folders, folders containing subdirectories or links, and folders with changed immediate entries are blocked. Permanent deletion only removes verified direct files, never recursively removes a directory. No automatic fallback from trash.
- Configuration is written beside the executable on normal exit. The app uses an installed Windows CJK font if available.
- Local storage detection uses Windows volume + storage property queries. Unsupported devices use conservative concurrency (two workers); manual override is available.

Build and test on Windows:
```powershell
cargo test --locked
cargo test --manifest-path gui/Cargo.toml
cargo build --release --manifest-path gui/Cargo.toml
```

Preview limitations: Windows GUI interaction, Spek compatibility, local HDD/SSD and network recycle behavior require real-machine validation. Upstream detection remains heuristic; review before deleting.

Licensed GPL-3.0, as is the upstream engine.
