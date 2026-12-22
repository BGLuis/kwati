{
  description = "Kwatí: dense keyboard-first file explorer in Rust and GPUI";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      # Linux only: the macOS build of gpui compiles Metal shaders with Xcode's `metal`
      # compiler, which the Nix sandbox does not provide.
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (pkgs: rec {
        kwati = pkgs.callPackage ./nix/package.nix { };
        default = kwati;
      });

      overlays.default = final: _prev: {
        kwati = final.callPackage ./nix/package.nix { };
      };

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.kwati ];
          packages = with pkgs; [
            clippy
            rustfmt
            just
          ];
          # gpui opens these with dlopen, so a binary from `cargo run` needs them on the path.
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (
            with pkgs;
            [
              vulkan-loader
              wayland
              libxkbcommon
              fontconfig
            ]
          );
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt-tree);
    };
}
