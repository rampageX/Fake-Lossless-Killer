# Fake Lossless Killer GUI 1.0.0

First stable Windows x64 release.

- Native dark Rust GUI, recursive quick or full album analysis with configurable sample count and Fake percentage.
- Storage-aware automatic workers: HDD defaults to one; SSD/NVMe use higher concurrency. Manual override available.
- Directory-level metadata verification cache, with periodic checkpoints and safe stop handling; bypass setting.
- Managed history page with dated saves, result counts, editable names/notes, load/merge/delete.
- Expand suspected folders and launch Spek for manual review; optional batch deletion with Recycle Bin default, snapshot checks and explicit permanent confirmation.
- RGB/white wave icon and distinct directory/file colors.

The existing CLI detector remains separate; results are heuristic and require human review before deleting audio.
