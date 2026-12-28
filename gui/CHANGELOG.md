# Fake Lossless Killer GUI 1.2.0

- Added parent-directory Mark and False Positive actions to manage an entire series as one expandable record, with confirmation of affected albums and protection of the work root.
- Added Move to… on current results, marked and false-positive pages, including batch selection and context menus.
- Supports destinations outside the original work directory while preserving review state, pending results, and managed history references.
- Cross-volume transfers stage and verify copied file contents and timestamps before removing verified source files; existing destinations are never overwritten.
- New or changed albums in false-positive series are eligible for re-analysis, including series moved outside the work directory. Reset restores valid earlier results.
- Updated bilingual README and GUI guide. Detection engine unchanged.

## Fake Lossless Killer GUI 1.1.0

- Added separate Marked (已标记目录) and False Positive (误报目录) pages alongside current results and history.
- Mark renames a folder with a skull prefix; False Positive records manual confirmation without changing files. Successfully handled directories leave the pending list.
- Added batch and individual Reset, restoring unchanged verified results without decoding; changed or legacy results without sufficient evidence require re-analysis.
- Synchronizes renamed paths in active results, cache, review records and managed history. Migrates existing skull and false-positive records.
- Added single-directory context-menu actions for Mark, False Positive, Delete and Reset; all retain the appropriate confirmations and safety checks.
- Removed duplicate main-panel title; clickable directory names use a pointing-hand cursor.
- Expanded the GUI usage guide and bilingual repository README descriptions.

The detection engine is unchanged.

## Fake Lossless Killer GUI 1.0.0

First stable Windows x64 release.

- Native dark Rust GUI, recursive quick or full album analysis with configurable sample count and Fake percentage.
- Storage-aware automatic workers: HDD defaults to one; SSD/NVMe use higher concurrency. Manual override available.
- Directory-level metadata verification cache, with periodic checkpoints and safe stop handling; bypass setting.
- Managed history page with dated saves, result counts, editable names/notes, load/merge/delete.
- Expand suspected folders and launch Spek for manual review; optional batch deletion with Recycle Bin default, snapshot checks and explicit permanent confirmation.
- RGB/white wave icon and distinct directory/file colors.

The existing CLI detector remains separate; results are heuristic and require human review before deleting audio.
