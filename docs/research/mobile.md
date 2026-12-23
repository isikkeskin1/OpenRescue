# Mobile device, backup and repair research

Research date: 2026-12-23

**Method caveat:** most pages were read through a summarizing fetcher or search snippets; source code and crate metadata were read by curl. Nothing was tested on a device. Re-check load-bearing claims before publishing them.

## 1. iOS backup format

**Layout**
- iOS 10+ indexes files in `Manifest.db` (SQLite); older backups use `Manifest.mbdb`. Table `Files(fileID, domain, relativePath, flags, file)`. `fileID` = SHA-1 of `domain-relativePath`; `file` is a binary plist with per-file metadata, including the key when encrypted. https://docs.rs/crate/crabapple/0.4.7/source/src/backup/models/file.rs , https://github.com/jsharkey13/iphone_backup_decrypt
- `flags=1` is a regular file (used in that parser's query). Meanings of other values, and the on-disk `xx/fileID` sharding: could not verify in this pass.
- `Manifest.plist`: `IsEncrypted`, `BackupKeyBag`, `ManifestKey`, `WasPasscodeSet`, `Lockdown` (device info), `Applications`. `Status.plist`: `SnapshotState` (e.g. `finished`), `BackupState`, `IsFullBackup`. https://theiphonewiki.com/wiki/ITunes_Backup (search snippets only; the direct fetch failed, the wiki is unmaintained, theapplewiki.com returned 403), https://raw.githubusercontent.com/libimobiledevice/libimobiledevice/master/tools/idevicebackup2.c
- A restore folder needs `Info.plist` and `Manifest.plist` per the idevicebackup2 source.

**Encryption**
- The backup keybag is stored on the host, protected by the password with 10M PBKDF2 iterations, and is not device-bound, so offline guessing is theoretically parallelisable. https://support.apple.com/guide/security/sec6483d5760/web
- Keybag is TLV (4-byte tag, 4-byte big-endian length). Derivation: `PBKDF2-SHA256(password, DPSL, DPIC)`, then `PBKDF2-SHA1(that, SALT, ITER)`, 32 bytes. Class keys with `WRAP & 2` are unwrapped with RFC 3394 AES key wrap. https://raw.githubusercontent.com/jsharkey13/iphone_backup_decrypt/master/src/iphone_backup_decrypt/utils.py (and `google_iphone_dataprotection.py`)
- `ManifestKey` = 4-byte little-endian protection class + wrapped key; unwrap it with that class key to decrypt `Manifest.db`. https://raw.githubusercontent.com/jsharkey13/iphone_backup_decrypt/master/src/iphone_backup_decrypt/iphone_backup.py
- File content is AES-256-CBC with per-file keys and a zero IV (third-party sources).
- Only encrypted backups include saved passwords, Wi-Fi settings, website history, Health and call history. A lost password cannot be recovered; resetting it does not open old backups. https://support.apple.com/en-us/108353

**Windows locations** (https://support.apple.com/108809 , read via search snippet)
- Apple Devices app or Store iTunes: `%USERPROFILE%\Apple\MobileSync\Backup`
- Classic iTunes installer: `%APPDATA%\Apple Computer\MobileSync\Backup`

**Libraries**
- `plist`, `rusqlite` (MIT), RustCrypto `pbkdf2`, `aes-kw` (MIT OR Apache-2.0), per https://crates.io
- `crabapple`, a Rust backup decryptor, is **GPL-3.0-or-later**, so not permissive. https://crates.io/crates/crabapple
- `iphone_backup_decrypt` (Python, MIT) is a good reference. https://github.com/jsharkey13/iphone_backup_decrypt

## 2. Deleted iOS data

**Realistic**
- "Recently Deleted" items: photos 30 days (https://support.apple.com/124460). Messages: community answers say up to 30 days; a longer 40-day window could not be verified.
- Files or rows present in an older backup (local or iCloud).
- Residue in SQLite inside a backup. Freed pages go to a freelist and are not scrubbed unless `secure_delete` is on; `VACUUM`/auto-vacuum reduce what survives. https://www.sqlite.org/pragma.html#pragma_secure_delete , https://www.sqlite.org/fileformat2.html
  - Elcomsoft (forensic vendor) says text fragments can survive in Messages/Notes until vacuumed (https://blog.elcomsoft.com/2026/07/how-to-recover-deleted-data-from-your-iphone/), but an older post says SQLite record recovery is very unlikely on iOS 12+ and that WAL is merged at backup time (https://blog.elcomsoft.com/2020/07/the-iphone-data-recovery-myth-what-you-can-and-cannot-recover/). Treat carving as **experimental, best-effort**.
  - Apple's actual `secure_delete` settings: could not verify.

**Not feasible**
- File-level undelete on a live modern iPhone. Every data-volume file gets its own 256-bit key (https://support.apple.com/guide/security/data-protection-overview-secf6276da8a/web). Elcomsoft states the key is destroyed on deletion, and erase-all destroys effaceable storage (links above). The Apple page fetched does not itself cover deletion or effaceable storage.
- A normal unjailbroken device gives the host no raw flash access (architectural inference, no single source fetched).
- Elcomsoft's view: consumer recovery tools mostly make a standard local backup and parse it (2026 link).

## 3. Android

**Unprivileged ADB**
- Needs USB debugging and on-device RSA authorization. https://developer.android.com/tools/adb
- `run-as` rejects non-debuggable packages, so other apps' `/data/data` is closed without root. https://android.googlesource.com/platform/system/core/+/refs/heads/main/run-as/run-as.cpp
- Scoped storage limits *apps*; Android 11+ blocks apps from others' `Android/data` and `Android/obb`. https://developer.android.com/about/versions/11/privacy/storage . The ADB shell's exact reach into shared storage varies: could not verify, test per device.
- `adb backup`: on Android 12+, data of apps targeting API 31+ is excluded unless the app is debuggable. https://developer.android.com/about/versions/12/behavior-changes-12 . Apps with `allowBackup=false` are skipped (https://github.com/nelenkov/android-backup-extractor). Calling it formally "deprecated": could not verify from a primary source. Not a viable full-backup route.

**Encryption and deletion**
- File-based encryption covers contents and names; metadata encryption is mandatory for devices launching with Android 11+. https://source.android.com/docs/security/features/encryption/file-based , https://source.android.com/docs/security/features/encryption/metadata
- TRIM behaviour and deleted-file recovery: no primary source found (could not verify). Engineering judgement: do not promise internal-storage undelete without root; removable SD cards in a card reader are a different, feasible case.

**MTP**
- Object-level file transfer of exposed storage, not block access, so no carving. Exact visibility rules and the AOSP MTP page: could not verify.

**`.ab` format** (https://raw.githubusercontent.com/aosp-mirror/platform_frameworks_base/master/services/backup/java/com/android/server/backup/fullbackup/PerformAdbBackupTask.java)
- Text header: `ANDROID BACKUP`, version `5`, compression `0/1`, encryption `none` or `AES-256`; if encrypted, then user salt, checksum salt, PBKDF2 rounds, user-key IV, wrapped master-key blob (hex).
- Payload is a tar, deflated and then AES-256-CBC/PKCS5 encrypted.
- 10,000 PBKDF2 rounds, 512-bit salt: https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/services/backup/java/com/android/server/backup/utils/PasswordUtils.java
- Reference tool: android-backup-extractor (Apache-2.0).

## 4. WhatsApp

- E2E backups are protected by passkey, password or 64-digit key; WhatsApp cannot reset or recover them. https://faq.whatsapp.com/490592613091019/
- `wa-crypt-tools` handles crypt12/14/15. It needs the key file (`key` for crypt14, `encrypted_backup.key` for crypt15) or the 64-character key. **GPL-3.0**: a reference or an optional external tool, not something to copy into permissive code. https://github.com/ElDavoo/wa-crypt-tools
- Key files live in `/data/data/com.whatsapp/files/`, so extracting them needs root (same link plus the run-as source).
- **Feasible:** decrypt a user-supplied crypt15 file with the user-supplied 64-digit key, then view or export it. A password- or passkey-protected backup where the user never held the 64-digit key: do not claim support (no offline derivation path verified). crypt12/14 need the root-only key file.
- Official migration: Android→iPhone via Move to iOS (https://faq.whatsapp.com/686469079565350/); iPhone→Android in-app transfer over cable during setup (https://faq.whatsapp.com/1295296267926284/); same-platform QR transfer or platform backup (https://faq.whatsapp.com/209942271778103/). Recommend these; do not reimplement migration.

## 5. Repair, location, battery, mirroring

**iOS restore**
- idevicerestore does update restore (keeps data) by default, erase with `--erase`, and falls back to erase if the IPSW lacks an upgrade-install variant. It needs Apple to still be signing the firmware (TSS/SHSH). Windows builds go through MSYS2. It warns of irreversible data loss. Custom firmware and pwned DFU need bootrom exploits, which are out of scope. https://github.com/libimobiledevice/idevicerestore
- Apple: choosing Update rather than Restore in recovery keeps data. https://support.apple.com/en-us/102561
- USB vendor `0x05AC`; recovery PIDs `0x1280–0x1283`, DFU `0x1227`, WTF `0x1222`, port DFU `0xF014`. https://github.com/libimobiledevice/libirecovery (`include/libirecovery.h`, `src/libirecovery.c`)
- On Windows, normal-mode usbmux relies on a local usbmuxd-compatible service (libusbmuxd connects to 127.0.0.1); in practice Apple's iTunes or Apple Devices install provides it (that last point not verified from a primary source). https://github.com/libimobiledevice/libusbmuxd

**Android fastboot**
- Unlocking needs "OEM unlocking" enabled and factory-resets the device; relocking also resets; locked devices reject partition flashing. https://source.android.com/docs/core/architecture/bootloader/locking_unlocking . Vendor policies vary (not researched).

**Location simulation**
- Up to iOS 16: `com.apple.dt.simulatelocation` with a mounted Developer Disk Image. https://raw.githubusercontent.com/libimobiledevice/libimobiledevice/master/tools/idevicesetlocation.c
- iOS 17+: needs a RemoteXPC/RSD tunnel. On 17.4+ pymobiledevice3 works on Windows with no driver or admin; 17.0–17.3 needs an admin `tunneld` plus a third-party driver. https://doronz88.github.io/pymobiledevice3/latest/guides/ios17-tunnels/
- Developer Mode is required (iOS 16+): could not verify (from model knowledge; Apple's page did not render). https://developer.apple.com/documentation/xcode/enabling-developer-mode-on-a-device
- The Rust `idevice` crate advertises `location_simulation`, `core_device_proxy`, `diagnostics_relay`, `mobilebackup2`. https://github.com/jkcoxson/idevice . End-to-end behaviour on current iOS is unverified.

**Battery**
- Android: `adb shell dumpsys battery` gives level, scale, status, health, temperature. https://source.android.com/reference/tradefed/com/android/tradefed/monitoring/collector/DeviceBatteryResourceMetricCollector . Cycle count and capacity vary by vendor/version: could not verify.
- iOS: diagnostics relay / IORegistry (`idevicediagnostics ioregistry`) exposes power entries. https://manpages.opensuse.org/Leap-15.6/imobiledevice-tools/idevicediagnostics.1.en.html . Exact keys (`CycleCount`, `DesignCapacity`) on current iPhones: could not verify; test on hardware.

**scrcpy**
- USB/TCP mirroring and control, no root, Android 5.0+ (audio 11+, camera 12+), needs USB debugging; some vendors need an extra input-debugging toggle. https://github.com/Genymobile/scrcpy . Android only.

## 6. Competitors (all vendor statements are claims)

- **Dr.Fone:** claims recovery without backup for 35+ types, while saying it is impossible if no accessible copy remains and that dead phones can't be scanned; gives no success rate. https://drfone.wondershare.com/iphone-data-recovery.html
- **UltData:** claims recovery of permanently deleted data without backup if not overwritten, and a "98% success rate" with no methodology. Saving recovered data is paid. https://www.tenorshare.com/products/iphone-data-recovery.html
- **ReiBoot:** claims 150+ issues fixed. Its own FAQ says Deep Repair erases all data; downgrades only to signed versions; iOS repair is paid. https://www.tenorshare.com/products/reiboot.html
- **PhoneRescue:** claims up to 31 file types; the landing page says nothing about backup requirements. https://www.imobie.com/phonerescue/
- **MobiSaver:** claims a "Recover from iOS Device" mode; free tier is tightly capped. https://www.easeus.com/ios-data-recovery-software/ (snippet)
- **iMyFone D-Back:** claims no-backup recovery and 99% success. https://imyfone.com/data-recovery-software (snippet)
- **AppGeeker:** claims recovery from device, iTunes/Finder backup or iCloud, up to 18 types on iPhone 11–16. https://www.appgeeker.com/ios-data-recovery/how-to-recover-deleted-data-on-iphone.html (snippet)
- **Plausibility:** parsing backups, iCloud and Recently Deleted is plausible; SQLite residue is partial; physical undelete of files on modern iPhones is not (section 2).
- **Independent testing:** no reproducible neutral benchmark, regulator ruling or lab test of these consumer tools was found; "not found" is from limited searching. NIST CFTT tests forensic-lab tools only. https://www.nist.gov/itl/ssd/software-quality-group/computer-forensics-tool-testing-program-cftt/cftt-technical/mobile

## 7. Licenses

| Component | SPDX | Source / note |
|---|---|---|
| libimobiledevice (library, most tools) | LGPL-2.1-or-later (sampled headers) | https://github.com/libimobiledevice/libimobiledevice . **`idevicesetlocation.c` is GPL-2.0-or-later**; audit per file |
| libusbmuxd | LGPL-2.1-or-later; `iproxy`/`inetcat` GPL-2.0-or-later | https://github.com/libimobiledevice/libusbmuxd |
| usbmuxd daemon | GPL-2.0-only OR GPL-3.0-only | https://github.com/libimobiledevice/usbmuxd |
| libplist | LGPL-2.1-or-later | https://github.com/libimobiledevice/libplist |
| libirecovery | LGPL-2.1 (COPYING; "or later" not checked) | https://github.com/libimobiledevice/libirecovery |
| idevicerestore | README/COPYING: LGPL-3.0; **but `src/idevicerestore.c` header says LGPL-2.1-or-later** | https://github.com/libimobiledevice/idevicerestore |
| adb (AOSP source) | Apache-2.0 | https://android.googlesource.com/platform/packages/modules/adb/+/refs/heads/main/NOTICE |
| Google platform-tools binaries | SDK License Agreement (not an SPDX license) | https://developer.android.com/studio/terms |
| scrcpy | Apache-2.0 | https://github.com/Genymobile/scrcpy (its bundled deps not audited) |
| iLEAPP / ALEAPP | MIT | https://github.com/abrignoni/iLEAPP , https://github.com/abrignoni/ALEAPP (Python deps not audited) |
| `idevice` 0.1.68 | MIT | https://crates.io/crates/idevice |
| `adb_client` 4.0.1 | MIT | https://crates.io/crates/adb_client |
| `plist` 1.11.0 | MIT | https://crates.io/crates/plist |
| `rusqlite` 0.44.0 | MIT (bundled SQLite is separate; its public-domain status not checked here) | https://crates.io/crates/rusqlite |
| pymobiledevice3 | GPL-3.0 | https://github.com/doronz88/pymobiledevice3 |

**Redistribution:** SDK terms §3.4 bars redistributing the SDK except as open-source component licenses require; §3.5 says open-source components follow their own licenses. Conservative path: do not ship Google's zip. Detect a user-installed platform-tools, build adb from AOSP, or use `adb_client` (it can talk USB directly). Get a legal read before bundling binaries.

## Suggested capability matrix
- **Supportable:** parsing and extracting iOS backups (encrypted with the user's password); MTP/ADB shared-storage copy; `.ab` unpack; WhatsApp crypt15 with the user's 64-digit key; scrcpy; Android battery basics.
- **With prerequisites:** iOS restore/recovery exit; location simulation; iOS diagnostics; fastboot.
- **Experimental:** SQLite residue carving.
- **Infeasible / don't claim:** undelete of files from modern iPhone or unrooted Android internal storage; other apps' private Android data without root; decrypting backups without the secret.

Pure-Rust `idevice` + `adb_client` + `plist` + `rusqlite` looks like the cleanest permissive stack, pending hardware testing.
