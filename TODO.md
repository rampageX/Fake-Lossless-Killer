# Next GUI update

Implemented on the GUI test branch; Windows CI and user acceptance pending.

- [x] Result-list hierarchy: warm-gold directory names, neutral light-gray track names; existing Fake status colors unchanged.
- [x] HDD automatic workers: default 1, SSD/NVMe/NAS and manual override unchanged.
- [x] Directory verification markers, metadata-only signature, cache bypass, analysis rule and detector invalidation.
- [x] Independent managed history page, automatic dated save, edit name/note, load/merge/delete/clear, cached Fake warning; deletion guards retained.
- [x] Incremental directory cache checkpoints and stop boundary fix; completed folders are saved even when Stop arrives during the last file.
- [ ] User acceptance: unchanged rescan, changed album, save/load/merge, external Spek and loaded-list deletion guard on Windows.
