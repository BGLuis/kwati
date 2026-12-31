<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/header/graph.svg?title=Kwat%C3%AD&subtitle=Dense+keyboard-first+file+explorer+in+Rust+and+GPUI&logo=rust&align=left&mode=dark" /><img alt="Kwatí" src="https://shieldcn.dev/header/graph.svg?title=Kwat%C3%AD&subtitle=Dense+keyboard-first+file+explorer+in+Rust+and+GPUI&logo=rust&align=left&mode=light" /></picture>
</p>

<p align="center"><b>English</b> · <a href="README.pt-BR.md">Português (BR)</a></p>

<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/stars/BGLuis/kwati.svg?variant=secondary&size=sm&mode=dark" /><img alt="GitHub Stars" src="https://shieldcn.dev/github/stars/BGLuis/kwati.svg?variant=secondary&size=sm&mode=light" /></picture>
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/forks/BGLuis/kwati.svg?variant=secondary&size=sm&mode=dark" /><img alt="GitHub Forks" src="https://shieldcn.dev/github/forks/BGLuis/kwati.svg?variant=secondary&size=sm&mode=light" /></picture>
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/watchers/BGLuis/kwati.svg?variant=secondary&size=sm&mode=dark" /><img alt="Watchers" src="https://shieldcn.dev/github/watchers/BGLuis/kwati.svg?variant=secondary&size=sm&mode=light" /></picture>
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/contributors/BGLuis/kwati.svg?theme=emerald&size=sm&mode=dark" /><img alt="Contributors" src="https://shieldcn.dev/github/contributors/BGLuis/kwati.svg?theme=emerald&size=sm&mode=light" /></picture>
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/license/BGLuis/kwati.svg?variant=ghost&size=sm&mode=dark" /><img alt="License" src="https://shieldcn.dev/github/license/BGLuis/kwati.svg?variant=ghost&size=sm&mode=light" /></picture>
</p>

<p align="center">
  <img alt="Rust" src="https://shieldcn.dev/badge/Language-Rust-000000.svg?logo=rust&variant=branded&size=sm" />
  <img alt="GPUI" src="https://shieldcn.dev/badge/Framework-GPUI-084CCF.svg?logo=zedindustries&variant=branded&size=sm" />
  <img alt="Tokio" src="https://shieldcn.dev/badge/Runtime-Tokio-000000.svg?logo=tokio&variant=branded&size=sm" />
  <img alt="just" src="https://shieldcn.dev/badge/Tool-just-000000.svg?logo=just&variant=branded&size=sm" />
  <img alt="GitHub Actions" src="https://shieldcn.dev/badge/Tool-GitHub_Actions-2088FF.svg?logo=githubactions&variant=branded&size=sm" />
</p>

# 📖 About

**Kwatí** is a cross-platform desktop file explorer for Linux, Windows, and macOS built with Rust and [GPUI](https://www.gpui.rs/), designed around a dense, keyboard-first interface with responsive GPU-accelerated rendering.

The workspace is split into two crates:

- **`kwati-core`** — filesystem operations (copy, move, rename, trash, permanent delete, undo stack), local directory watching, fuzzy search (`nucleo-matcher`), drive and volume detection, OS credential keyring storage, remote backends over **SFTP** (`russh` / `russh-sftp`), **SMB** (`smb`), and **FTP/FTPS** (`suppaftp`), and bounded thumbnail generation for images, SVGs (`resvg`), and PDFs (`hayro`).
- **`kwati-gui`** — GPUI desktop interface featuring list, compact, and grid views, a file preview panel, a resizable sidebar for places, bookmarks, drives, and network mounts, drag-and-drop transfers, copy and paste of files with other applications, transfer job progress, system-matched light and dark themes, and spring-based animations.

# 📋 Motivation

It was created as a test and verification of the difficulty of handling files as a file explorer.

# 💻 Getting Started

### Requirements

- [Rust](https://www.rust-lang.org/tools/install) (edition 2021, Cargo)
- [just](https://just.systems/man/en/packages.html) (optional, for running workspace task shortcuts)
- On Linux, system libraries required by GPUI: `libxkbcommon-dev`, `libxkbcommon-x11-dev`, `libfontconfig1-dev`, and `libvulkan-dev`

### Installation

1. Clone the repository:

   ```sh
   git clone https://github.com/BGLuis/kwati.git
   ```

2. Enter the project directory:

   ```sh
   cd kwati
   ```

3. Build and run in release mode:

   ```sh
   cargo run -p kwati-gui --bin kwati --locked --release
   ```

   If you have `just` installed, you can also use the shortcuts in `justfile`:

   ```sh
   just run --release
   just test
   ```

### Nix

On Linux, the repository is also a [Nix](https://nixos.org/) flake:

```sh
nix run github:BGLuis/kwati          # build and run
nix profile add github:BGLuis/kwati
nix develop                          # shell with the Rust toolchain and the GPUI libraries
```

The flake exposes `packages.<system>.kwati` and `overlays.default`. Outside NixOS, if it does not find the Vulkan driver of the host, run it through [nixGL](https://github.com/nix-community/nixGL).

### Logs

Kwatí writes warnings, errors, and crashes only to a file on your computer:

- **Linux:** `~/.local/state/kwati/kwati.log`
- **macOS:** `~/Library/Application Support/kwati/kwati.log`
- **Windows:** `%LOCALAPPDATA%\kwati\kwati.log`

At about 1 MiB the file becomes `kwati.log.old`, replacing the previous one. Set `RUST_LOG` (for example, `RUST_LOG=debug`) to change what is recorded. The log can contain file paths and server names, so review it before attaching it to an issue.

To report a bug, use **Relatar problema** in the settings window: it saves `kwati-report.txt` beside the log, with the version, the system, and the end of the log, and opens the issue form. Your home folder, your user name, and the names of saved servers are hidden in it, and nothing is sent automatically. If no window opens, `kwati --diagnostics` prints the same report.

# 🤝 Contributors

<a href="https://github.com/BGLuis/kwati/graphs/contributors">
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/contributors/BGLuis/kwati.svg?title=false&preset=transparent&border=false&mode=dark" /><img alt="Contributors" src="https://shieldcn.dev/contributors/BGLuis/kwati.svg?title=false&preset=transparent&border=false&mode=light" /></picture>
</a>

# 📄 License

Distributed under the [MIT](LICENSE) license.
