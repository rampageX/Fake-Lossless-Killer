# Next GUI update

User acceptance feedback, 2026-12-28. Record only; implement together after further testing.

- [ ] **Result-list hierarchy:** distinguish directory titles from expanded audio filenames with clearly different text colors in the dark theme. Prefer a brighter warm directory color and a neutral filename color; preserve Fake status colors, existing interactions and readability. Verify rapid directory identification in a long expanded result list.
- [ ] **HDD automatic workers:** change HDD default from 2 to 1; keep existing SSD/NVMe/NAS defaults and manual override. User's HDD measured about 15 MB/s with multiple concurrent reads and 100+ MB/s with one worker (roughly 97% disk active). Do not refactor the analysis engine for this change.
