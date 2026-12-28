# Fake Lossless Killer (Windows GUI)

![FLK logo](assets/flk.png)

[Download](https://github.com/rampageX/Fake-Lossless-Killer/releases) · [Changelog](CHANGELOG.md)

Native Rust GUI, using the original lossless-checker PCM and DSD detector (no CLI subprocesses).
Extract the ZIP, run FakeLosslessKiller.exe, select a music folder and choose Quick or Full analysis.

- Quick: sample N evenly spaced files per direct directory; all sampled files must trigger a selected Fake finding.
- Full: analyze all supported files per directory; Fake / all candidate files must meet the configured threshold. Errors and inconclusive files never become Fake.
- Strong PCM cutoff alerts and DSD suspicious are included by default. Narrowed and upsampled are optional. No finding proves source provenance.
- Directory verification cache: `FLK.cache.json` beside the executable. One entry per scanned direct directory stores a metadata signature (audio filename, length, write time), analysis rule, and whether it matched. Audio content is not hashed; unchanged directories are skipped, descendants remain independent. Changing analysis mode/settings or detector source invalidates the relevant marker, as do changed filenames, sizes or timestamps. Byte changes with identical metadata cannot be detected by this cache; enable bypass to force a rescan. Failed/incomplete scans are not cached. Completed directories are marked even if Stop arrives during the last file. The first completed directory is checkpointed immediately, then at most every five seconds as further directories finish; a normal stop or completion always saves the cache. Single-directory full rechecks always bypass.
- History page: the current result page saves an independent snapshot automatically into `FLK.history` beside the executable with a local date/time name. The peer History page shows saved time, editable name/note, Fake directory count, and Load, Merge (same root), Edit and Delete (Recycle Bin only). Loading returns to current results; Clear affects only current results. No manual file-selection dialogs are needed. Previously saved `.flk.json` lists can be copied into `FLK.history` and appear on Refresh; old detector-version results remain reviewable but require a fresh check before deletion.
- Scan entirely in background; stopping waits for currently running file analyses. Reparse points / junctions are not followed.
- Expand a result folder to view all candidate tracks, including unsampled tracks. Double click or use Spek to open (configure Spek.exe separately). Right-click the folder to open, recheck fully, or delete.
- Select all selects every result, including loaded history. Mark adds a `☠ ` prefix to the actual folder name, displayed in red in FLK; Windows Explorer controls its own text colors. Already marked folders are skipped. Marking never overwrites an existing destination, renames the work root, or follows links. Successful renames update current results, cache keys and managed history paths.
- Review management: Marked and False Positive have separate persistent pages with selection, track expansion, Spek and batch Reset. Successful review removes the album from pending results. Reset removes the skull prefix (never overwrites a conflicting directory) or clears false-positive confirmation. Unchanged, verified results return to pending without decoding; changed or legacy records without evidence require scanning. Restored results for other working roots are retained for subsequent scans or report loads. Marked directories are excluded even when bypassing automatic scan cache.
- False Positive confirms the selected current or loaded directories manually without changing files. The confirmation suppresses matching unchanged audio metadata across analysis modes and detector updates, including when loading historical results. A changed directory or bypass/full recheck invalidates the confirmation. Original saved history stays intact.
- Delete acts only on selected deletion-eligible results and moves to Recycle Bin by default. Permanent removal is explicit and requires typing DELETE. Root folders, folders containing subdirectories or links, and folders with changed immediate entries are blocked. Permanent deletion only removes verified direct files, never recursively removes a directory. No automatic fallback from trash.
- Configuration is written beside the executable on normal exit. The app uses an installed Windows CJK font if available.
- Local storage detection uses Windows volume + storage property queries. HDD defaults to one worker; SATA SSD up to eight and NVMe up to sixteen, unknown/network devices up to two; manual override is available.

Build and test on Windows:
```powershell
cargo test --locked
cargo test --manifest-path gui/Cargo.toml
cargo build --release --manifest-path gui/Cargo.toml
```

Notes: Windows GUI interaction, Spek compatibility, local HDD/SSD and network recycle behavior require real-machine validation. Upstream detection remains heuristic; review before deleting.

Licensed GPL-3.0, as is the upstream engine.
