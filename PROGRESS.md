# Progress ledger

Updated 2026-12-23. Evidence levels are defined in [docs/TESTING.md](docs/TESTING.md).
**Nothing has been tested on a physical device, a failing drive or a real backup.**

| Part | State | Evidence |
|---|---|---|
| Core model, verified export, planner | Built | Tests |
| Drive listing, raw reading, Android file transfer | Built | Simulated ADB server. Raw reading as administrator never run |
| Disk imaging with resume | Built | Synthetic faults |
| Search by content | Built | Synthetic, 15 independent files |
| FAT, exFAT, NTFS recovery | Built | Synthetic, two Microsoft images for existing files |
| iPhone and iPad backups | Built | Synthetic, cross-checked with an unrelated tool |
| SQLite recovery | Built | Independent |
| Desktop application | Built | Release build run on generated data: image scan, encrypted backup, database, export |
| Command line | Built | Tests |
| Windows installer | Built, unsigned | Not installed on a clean computer |
| Independent review | Running | |

## Not built

- Search for lost partitions in the application (the engine has it)
- WhatsApp, Photos library and Android backup parsers
- Creating or restoring iPhone backups, and talking to iPhones directly
- Repair guidance beyond the plans on the start page
- Other languages, macOS and Linux applications, automatic updates, SBOM

## Needed before a stable release

1. Real devices, drives and backups, with results in docs/COMPATIBILITY.md
2. A code-signing certificate
3. Installation on a clean Windows 10 and Windows 11
