# License audit

Engineering analysis, not legal advice.

## Decision: GPL-3.0-or-later

- The product promise is that recovery stays free. Copyleft stops a closed,
  paid derivative of this code.
- It permits linking the most useful existing code: PhotoRec and ddrescue
  (GPL-2.0-or-later), libimobiledevice (LGPL-2.1-or-later), libyal
  (LGPL-3.0-or-later), and Apache-2.0 components such as scrcpy.
- Cost: permissively licensed projects cannot absorb our engines. A future
  relicensing would need every contributor's agreement.

## Direct dependencies

Every direct Rust dependency is MIT, Apache-2.0 or dual-licensed. The full
transitive list is enforced by `deny.toml` in CI. Five transitive crates of the
desktop shell are MPL-2.0, which is compatible with the GPL. The texts of all
shipped licenses are collected by `scripts/notices.py`.

## Evaluated, not included

| Component | License | Position |
|---|---|---|
| TestDisk, PhotoRec, ddrescue | GPL-2.0-or-later | May be linked or consulted |
| libimobiledevice, libusbmuxd, libplist | LGPL-2.1-or-later | May be linked; some tools are GPL, so audit per file |
| libfsntfs, libfsapfs, libbde | LGPL-3.0-or-later | May be linked |
| FFmpeg | LGPL-2.1-or-later, or GPL by build flags | Never with `--enable-nonfree` |
| The Sleuth Kit | Mixed, includes CPL-1.0 and IPL-1.0 | Generally considered GPL-incompatible: do not link |
| scrcpy | Apache-2.0 | May be bundled with notices |
| iLEAPP, ALEAPP | MIT | May be consulted or bundled |
| `crabapple`, `wa-crypt-tools`, pymobiledevice3 | GPL-3.0 family | Usable; check exact terms first |
| bring2lite | CC-BY-NC | Must not be used |
| Google platform-tools binaries | SDK agreement | Must not be bundled |
| Tauri logo | CC-BY-NC-ND | Must not be used in our branding |
