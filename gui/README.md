# Fake Lossless Killer — Windows GUI

![FLK logo](assets/flk.png)

[Windows x64 download](https://github.com/rampageX/Fake-Lossless-Killer/releases) · [Changelog](CHANGELOG.md) · [中文项目说明](../README.zh-CN.md)

A portable, native Rust GUI for screening potentially fake lossless and Hi-Res audio collections using the original lossless-checker PCM/DSD detector. No CLI subprocess or external model is needed. Extract the ZIP and run `FakeLosslessKiller.exe`. Configuration, scan cache and managed history are kept beside the executable.

**FLK produces heuristic alerts, not proof of an audio source's authenticity.** Review suspicious tracks in [Spek](https://github.com/rampageX/spek/releases) before marking or deleting them.

## Scan

1. Choose a work directory (工作目录). All ordinary descendant directories are examined independently; links and junctions are not followed.
2. Choose Quick (快速分析) or Full (完整分析).
   - **Quick:** sample N evenly spaced tracks in each directory; all sampled tracks must trigger a selected Fake finding for that directory to enter the results. Set N to 1 for a single-track sample.
   - **Full:** analyze every supported track; the proportion of Fake tracks among all candidates must meet the configured threshold. Errors and inconclusive files are not counted as Fake.
3. Strong PCM cutoff alerts and suspicious DSD results count by default. Narrowed high frequencies and possible upsampling can be included using their own checkboxes.
4. Automatic threads: HDD defaults to 1; SATA SSD up to 8, NVMe up to 16, unknown/network storage up to 2. Manual override is available.
5. Start (开始分析) runs in the background. Stop (停止) waits for running file analyses and saves completed directory cache entries. Errors are viewable from the status row.

## The four pages

| Page (UI label) | Meaning |
|---|---|
| Current results (当前分析结果) | Pending suspicious directories from the current scan or a loaded report; review and decide what to do with each. |
| History (历史分析列表) | Saved result snapshots. These are independent historical reports, not a live view of the music library. |
| Marked (已标记目录) | Directories manually marked as suspicious, with a real skull prefix in their folder names. |
| False Positive (误报目录) | Directories manually confirmed as false alarms; their folder names are unchanged. |

### Current results (当前分析结果)

Click a directory name or arrow to expand its track list. Unsampled tracks are listed too. Double-click a track or click **Spek** to inspect its spectrogram (configure the external Spek executable with **Spek 设置**).

| Button | Effect |
|---|---|
| 全选 (Select all) | Select every displayed directory, including those loaded from history. |
| 标记 (Mark) | After confirmation, add the literal `☠ ` prefix to each eligible directory's real name, remove it from pending results and record it in Marked. The skull appears red in the app; Windows Explorer controls its own text colors. |
| 误报 (False Positive) | After confirmation, record the directory as manually cleared, remove it from pending results and place it in False Positive. Does not rename or delete files. |
| 删除 (Delete) | Delete eligible selected directories after confirmation. The default is Recycle Bin; permanent deletion requires explicitly typing `DELETE`. Protected directories are skipped. |
| 保存分析结果列表 (Save) | Save a dated snapshot of the current pending results to History. |
| 清空列表 (Clear) | Clear the current results only. Does not delete music, history or cache entries. |

Right-click a directory for **打开目录** (Open), **补做完整分析 / 重新完整分析** (Full recheck), **标记此目录**, **误报此目录**, and **删除此目录**. Individual actions target only the right-clicked directory, not other previously selected directories, and use the same safeguards as batch actions.

### History (历史分析列表)

Each entry shows its name, saved time, note and original result count.

- **载入 (Load):** replace current results with that saved report and return to Current results.
- **合并 (Merge):** merge with current results for the same work root; does not duplicate identical paths.
- **改名/注释 (Edit):** change the report's display name and note.
- **删除 (Delete):** move the saved report to the Recycle Bin, not the music.
- **刷新 (Refresh):** reload the managed history catalogue.

Loading or merging excludes directories still manually marked or confirmed false positive. History retains original detection data; successful FLK directory renames update its managed path references so tracks remain accessible. Reports from a different detector version remain reviewable but require rechecking before deletion. Older `.flk.json` reports can be copied into `FLK.history` alongside the executable.

### Marked (已标记目录)

A persistent list of directories marked with the skull prefix. Expand tracks, use Spek, or right-click to open the directory. Select one or more (or use Select all) and click **重置 (Reset)**, or right-click **重置此目录** to reset only that folder.

Reset removes the real skull prefix and updates related path references in FLK. The original destination must not already exist; if it does, the operation fails without overwriting it. Marked directories are excluded from scans, even when bypassing the verification cache, until reset.

### False Positive (误报目录)

A persistent list of manually cleared directories. Expand tracks and inspect in Spek, or right-click the directory to open it. **重置 (Reset)** or **重置此目录** clears the manual confirmation without changing the folder name.

An unchanged, confirmed false positive is excluded from ordinary scans and loaded reports across scan modes and detector updates. Changed audio metadata or an explicit bypass/full recheck invalidates that confirmation.

### Reset behavior (both management pages)

If the audio metadata is unchanged and the original verified detection evidence is still available, reset restores the original suspicious result to the pending list without decoding again. If audio has changed or a legacy record lacks sufficient evidence, reset clears the review status and the directory must be scanned again. Results for other working roots are retained for subsequent scans or report loads.

## Cache and persistence

- `FLK.cache.json`: verification cache and separately tracked manual review/restore records. Verification uses immediate audio filenames, file sizes, and write times; it does not hash audio content. Mode/settings or detector-source changes invalidate applicable automatic verification entries. File modifications with identical metadata are not detected by the signature.
- `FLK.history/`: managed saved result snapshots. FLK's own successful renames update their paths. External backup copies are not rewritten.
- `FakeLosslessKiller.json`: application settings, including work directory, analysis settings, Spek path and window size.

Normal scans reuse verification entries. If a cached suspicious result is missing from the current list, load its saved report or enable **跳过验证缓存 (Bypass verification cache)** and rescan. The first completed directory is checkpointed immediately, then at most every five seconds; normal completion or Stop also saves the cache. Failed/incomplete scans are not cached.

Existing skull and false-positive records from earlier builds migrate automatically where their paths are available in the cache or history. Preserve the data files when replacing the executable.

## Safety

- Only confirmed Mark/Reset operations change folder names; no audio data is modified. Work-root folders and symlink/reparse-point destinations are protected. Conflicting names are never overwritten.
- FLK never automatically deletes music based on a scan. Delete is restricted to verified directories without subdirectories or links whose immediate entries still match the recorded snapshot. Permanent deletion removes verified direct files, not a recursive directory tree.
- Recycle Bin failures are reported and never silently converted to permanent deletion. History deletion also uses the Recycle Bin.
- Managed path references are updated by FLK's own rename operations. Moving folders externally can require a new scan; external history backups will retain their original paths.
- A non-alert result does not establish genuine lossless or native Hi-Res provenance.

## Build and test on Windows

```powershell
cargo test --locked
cargo test --manifest-path gui/Cargo.toml
cargo build --release --manifest-path gui/Cargo.toml
```

The original CLI remains a separate read-only tool. Licensed GPL-3.0, as is the upstream engine.

### Series management and moving directories

- **标记（父目录） / 误报（父目录）:** select one or more result albums to review their immediate parent as a series, never the work directory itself. The confirmation lists the affected albums, including those without current suspicious results. The managed series can be expanded to inspect its member albums. Reset restores valid earlier results; changed or unchecked albums need analysis. A new or changed album is not automatically suppressed by a series false-positive decision.
- **移动到…:** available on the current results, marked and false-positive pages, including their directory context menus. Whole selected directories are moved, including non-audio files. A destination outside the work directory is supported; managed status, pending tracking and saved history paths are updated. Same-name targets are not replaced. Cross-volume transfers verify copied content and timestamps before removing the original; on failure, the error may identify retained staging or backup directories for recovery.
