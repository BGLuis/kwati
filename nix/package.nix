{
  lib,
  rustPlatform,
  pkg-config,
  copyDesktopItems,
  makeDesktopItem,
  fontconfig,
  freetype,
  libxkbcommon,
  libxcb,
  wayland,
  vulkan-loader,
  aws-lc,
  rev ? null,
}:

let
  manifest = lib.importTOML ../crates/kwati-gui/Cargo.toml;
in
rustPlatform.buildRustPackage {
  pname = "kwati";
  inherit (manifest.package) version;

  # Only what cargo reads, so editing the docs or the flake does not rebuild the package.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
      ../patches
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  cargoBuildFlags = [
    "--package"
    "kwati-gui"
    "--bin"
    "kwati"
  ];

  env = {
    KWATI_DISTRIBUTION = "nix";
  }
  // lib.optionalAttrs (rev != null) { KWATI_COMMIT = rev; };

  # Same profile as the released binaries (fat LTO, one codegen unit).
  buildType = "dist";

  # The ci workflow runs the tests; several need a home directory, a display or a keyring.
  doCheck = false;

  nativeBuildInputs = [
    pkg-config
    copyDesktopItems
  ];

  # nixpkgs makes aws-lc-sys link the system AWS-LC instead of building its own.
  buildInputs = [
    aws-lc
    fontconfig
    freetype
    libxkbcommon
    libxcb
    wayland
  ];

  # gpui opens these with dlopen, so they are not in the binary's DT_NEEDED entries.
  postFixup = ''
    patchelf --add-rpath ${
      lib.makeLibraryPath [
        vulkan-loader
        wayland
        libxkbcommon
        fontconfig
      ]
    } $out/bin/kwati
  '';

  desktopItems = [
    (makeDesktopItem {
      name = "kwati";
      desktopName = "Kwatí";
      genericName = "File Explorer";
      comment = manifest.package.description or "Dense keyboard-first file explorer";
      exec = "kwati %f";
      icon = "system-file-manager";
      categories = [
        "System"
        "FileTools"
        "FileManager"
      ];
      mimeTypes = [ "inode/directory" ];
    })
  ];

  meta = {
    description = "Dense keyboard-first file explorer in Rust and GPUI";
    homepage = "https://github.com/BGLuis/kwati";
    license = lib.licenses.mit;
    mainProgram = "kwati";
    platforms = lib.platforms.linux;
  };
}
