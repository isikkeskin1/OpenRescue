# ADR 0001: Rust core with a Tauri desktop application

Status: accepted

The product parses hostile binary formats and holds sensitive data, so memory
safety matters more than anything else in the core. It must also ship to
non-technical users as a small installer.

**Decision.** Rust engines, a Tauri 2 shell, and a TypeScript interface.

**Alternatives.** Electron bundles a browser and adds a Node runtime with full
system access. Qt/C++ gives native widgets but puts parsers in a memory-unsafe
language. .NET with WinUI is strong on Windows but weakens the portable core.

**Consequences.** WebView2 is required on Windows; the installer fetches it if it
is absent. The engines stay usable from a CLI with no UI dependency.
