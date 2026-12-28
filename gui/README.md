# Fake Lossless Killer (Windows GUI preview)

Native Rust GUI, using the original lossless-checker PCM and DSD detector (no CLI subprocesses).
Extract the ZIP, run fake-lossless-killer.exe, select a music folder and choose Quick or Full analysis.

- Quick: sample N evenly spaced files per direct directory; all sampled files must trigger a selected Fake finding.
- Full: analyze all supported files per directory; Fake / all candidate files must meet the configured threshold. Errors and inconclusive files never become Fake.
- Strong PCM cutoff alerts and DSD suspicious are included by default. Narrowed and upsampled are optional. No finding proves source provenance.
- Directory verification cache: `FLK.cache.json` beside the executable. One entry per scanned direct directory stores a metadata signature (audio filename, length, write time), analysis rule, and whether it matched. Audio content is not hashed; unchanged directories are skipped, descendants remain independent. Changing analysis mode/settings or detector source invalidates the relevant marker, as do changed filenames, sizes or timestamps. Byte changes with identical metadata cannot be detected by this cache; enable bypass to force a rescan. Failed/incomplete scans are not cached. Single-directory full rechecks always bypass.
- Result lists: Save, Load, Merge (same working root, deduplicate by directory), Delete list file (Recycle Bin only), Clear current list. Lists are independent `.flk.json` files containing results and review data. Save your Fake list before closing; restore it to recover historical Fake entries skipped by the cache. The UI warns when cached suspicious directories have no matching loaded result. Old detector-version results remain reviewable but require a fresh check before deletion.
- Scan entirely in background; stopping waits for currently running file analyses. Reparse points / junctions are not followed.
- Expand a result folder to view all candidate tracks, including unsampled tracks. Double click or use Spek to open (configure Spek.exe separately). Right-click the folder to open, recheck fully, or delete.
- Delete moves to Recycle Bin by default. Permanent removal is explicit and requires typing DELETE. Root folders, folders containing subdirectories or links, and folders with changed immediate entries are blocked. Permanent deletion only removes verified direct files, never recursively removes a directory. No automatic fallback from trash.
- Configuration is written beside the executable on normal exit. The app uses an installed Windows CJK font if available.
- Local storage detection uses Windows volume + storage property queries. HDD defaults to one worker; SATA SSD up to eight and NVMe up to sixteen, unknown/network devices up to two; manual override is available.

Build and test on Windows:
```powershell
cargo test --locked
cargo test --manifest-path gui/Cargo.toml
cargo build --release --manifest-path gui/Cargo.toml
```

Preview limitations: Windows GUI interaction, Spek compatibility, local HDD/SSD and network recycle behavior require real-machine validation. Upstream detection remains heuristic; review before deleting.

Licensed GPL-3.0, as is the upstream engine.
