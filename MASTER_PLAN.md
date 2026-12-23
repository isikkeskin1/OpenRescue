# Master plan

A milestone closes when its acceptance criteria pass, not when its files exist.
Current state: [PROGRESS.md](PROGRESS.md).

| Phase | Scope | Closes when |
|---|---|---|
| 0 | Research, licensing, threat model, architecture | Documents exist and agree with each other |
| 1 | Desktop app, jobs, result model, iOS backup extraction, Android detection and transfer, export, installer | Works on a real iOS backup and a real Android phone; installer tested on a clean PC |
| 2 | Disk images, partitions, undelete, carving, SQLite recovery, imaging, benchmarks | Precision and recall published against third-party images |
| 3 | Backup and restore, transfer, file manager, mirroring, apps, contacts, battery | Round trips verified on physical devices |
| 4 | iOS, Android and Windows repair, firmware, access guidance | Each workflow tested on hardware; destructive steps confirmed |
| 5 | WhatsApp, media reconstruction, location, duplicates, erase, macOS and Linux | As above, per module |
| 6 | Security audit, performance, packaging, signing | Independent review findings closed |

## Order of work

Phase 2 engines are built alongside Phase 1 because they can be verified without
a phone. Device-facing work that cannot be tested here is not started until
hardware is available, except the ADB client, which is tested against a
simulated server and labelled that way.

## Needed from the maintainers

- Test devices: at least one iPhone and two Android phones from different makers.
- Real iOS backups, encrypted and unencrypted, containing no private data.
- A code-signing certificate for Windows (costs money).
