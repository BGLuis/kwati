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

# 🎨 Colour themes

A theme is one file in the `themes` folder beside `settings.toml` (on Linux, `~/.config/kwati/themes/`). The file name is its id, so a theme is shared by copying the file. Kwatí only reads this folder.

```toml
# themes/blunt-block.toml
version = 1
name = "Blunt block"

[dark]
bg = "#0C0C0D"
surface = "#111113"
text = "#E6E3DC"
accent = "#FF5A1F"
on-accent = "#0C0C0D"
```

- A file has a `[light]` table, a `[dark]` table, or both. With only one, it is used in both modes.
- The keys are the colour tokens of [DESIGN.md](DESIGN.md#colour), and each colour is `#RRGGBB`.
- A token that is left out keeps the built-in value of that mode. A small file therefore mixes its colours with the built-in menus, borders, and selection, which may look unfinished or fall short of the 4.5:1 text contrast. Kwatí loads such a theme and warns.
- `name` is optional. `system`, `light`, `dark`, and `kwati` cannot be file names, and a file is at most 64 KiB. Only the first 100 files are listed.

Choose a theme in the settings screen (`Tema de cores`), or in `settings.toml`:

```toml
[theme]
name = "blunt-block"   # default: "kwati", the built-in theme
mode = "system"        # "system" (default), "light", or "dark"
```

A string is a shorthand: `theme = "dark"` is the built-in theme in dark mode, and `theme = "blunt-block"` is that theme following the system. Files added or edited while Kwatí runs are read again when the settings screen opens.

A theme can choose the icons too, so that colours and icons change together:

```toml
# at the top level, or inside [light] and [dark] for icon themes with two versions
icons = { theme = "Papirus" }
```

- `icons` takes `{ theme = "..." }`, `"theme:..."`, `"built-in"`, or `{ set = "..." }`, the folder name of one of your [icon sets](#-your-own-icons). The theme is the name of an installed icon theme or an absolute path to a folder with `index.theme`; relative paths and `~` are not expanded. An icon theme that is not installed leaves the built-in icons, with a warning.
- `icons` in `[light]` or `[dark]` wins over the top-level one. A file with only a top-level `icons` is a valid theme with the built-in colours.
- Your choices in `icons.toml` win over the theme: per extension, then per type, then per group, then `base`. An icon theme of the colour theme shows only while there is no `base`, which is the `Do tema` option of the settings screen. A set fills whatever your choices and your selected set leave open.
- **If your `icons.toml` already has `base = "built-in"`**, which Kwatí used to write on its own, it keeps the built-in icons. Choose `Do tema` once, or delete the line.

# 🖼 Your own icons

In **Configurações → Ícones** you can add PNG and SVG files to **Meus ícones** and use them for a group, a type, or a file extension, such as `.blend` or `.tar.gz`. Kwatí keeps a copy in `<config dir>/kwati/icons/library/`, so the original can be moved or deleted. A file of at most 4 MiB is accepted and stored as a PNG of at most 256 px; a `*-symbolic.svg` stays an SVG and takes the colour of the interface.

The choices are written to `icons.toml`:

```toml
# set = "work"          # the icon set in use
[extensions]
".tar.gz" = { image = "/path/to/archive.png" }

[types]
file-pdf = { image = "/path/to/pdf.png" }
```

- The longest extension wins, ignoring case: `backup.tar.gz` takes `tar.gz` if there is one, else `gz`. A file such as `.env` has no extension.

## Icon sets

A set is a folder `<config dir>/kwati/icons/<name>/` with a `set.toml` and, optionally, its images. `set.toml` has a `name` and the same keys as `icons.toml`: `base`, `[extensions]`, `[types]`, `[groups]`, and their colours. Image paths are relative to the folder and cannot leave it; images are at most 512 px. Copy the folder to share the set.

`Salvar como conjunto` writes your choices as a new set, and `Carregar` copies a set back into your choices. `Usar` keeps your choices and draws the set below them.

An icon is looked up in your choices, then in the set in use, then in what the colour theme gives, then among the built-in icons. Each of these answers in full (extension, type, group, base) before the next one, so your `base` hides a specific icon of a set.

Presets saved by an earlier version become sets the first time Kwatí starts. The old file is kept as `icons.toml.bak`, and earlier versions no longer see the presets.

# 🤝 Contributors

<a href="https://github.com/BGLuis/kwati/graphs/contributors">
  <picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/contributors/BGLuis/kwati.svg?title=false&preset=transparent&border=false&mode=dark" /><img alt="Contributors" src="https://shieldcn.dev/contributors/BGLuis/kwati.svg?title=false&preset=transparent&border=false&mode=light" /></picture>
</a>

# 📄 License

Distributed under the [MIT](LICENSE) license.
