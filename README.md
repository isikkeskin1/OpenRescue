# OpenRescue

**Recover. Repair. Reclaim.** Free, open-source data recovery for Windows, by OLVZ.

No account, no limits, no advertising and no tracking. Everything happens on
your computer, and the drive or backup you recover from is only ever read.

> **Early version.** The engines are tested with generated data and a few
> third-party files. They have not been tested on physical phones, failing
> drives or real iPhone backups. If the data matters, make a disk image first
> and work on the image.

**About to pay a recovery website?** Read
[Before you pay anyone](docs/BEFORE_YOU_PAY.md) first.

## What it does

| You have | OpenRescue can |
|---|---|
| A drive, memory card or disk image | Find deleted files on FAT, exFAT and NTFS with their names, or search by content when names are lost |
| A disk that suddenly looks empty | Search it for lost partitions and list their files |
| A drive that is failing | Copy it to an image, skip unreadable areas, and resume later |
| An iPhone or iPad backup | Open it, with your password if it is encrypted, and save files, messages, WhatsApp chats, contacts, calls and notes. It can also look for deleted messages |
| An Android phone you can unlock | Copy files both ways over USB |
| A damaged SQLite database | Read what is left and look for deleted rows |

Every result says how it was found and how far it can be trusted.
[Compatibility](docs/COMPATIBILITY.md) lists what was tested, and how.

## What it cannot do

- Bring back files an SSD has erased. Most SSDs erase deleted files within minutes.
- Recover deleted files from the internal storage of a modern phone. An older backup is the way to those.
- Unlock a phone, guess a password or remove an activation lock. It never will.

## Build it

You need Windows 10 or 11, [Rust](https://rustup.rs) with the Visual Studio C++
build tools, and Node.js 24.

```
cd apps/desktop
npm ci
npm run tauri build
```

The installer appears in `target/release/bundle/nsis`. For the command line:

```
cargo run --release -p openrescue-cli -- --help
```

Reading a drive directly needs administrator rights. Disk images and backups do not.

## Learn more

[Architecture](docs/ARCHITECTURE.md) ·
[Testing](docs/TESTING.md) ·
[Threat model](docs/THREAT_MODEL.md) ·
[Progress](PROGRESS.md) ·
[Roadmap](docs/ROADMAP.md) ·
[Contributing](CONTRIBUTING.md) ·
[Security](SECURITY.md)

License: [GPL-3.0-or-later](LICENSE). There is no warranty.
