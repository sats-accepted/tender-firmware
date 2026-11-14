{
  description = "Emlit: a Lightning node on an ESP32-P4";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    flake-utils.url = "github:numtide/flake-utils";
    # Not following nixpkgs: its Python environment is built and tested against its own pin.
    esp-dev = {
      url = "github:mirrexagon/nixpkgs-esp-dev";
      inputs.flake-utils.follows = "flake-utils";
    };
  };

  outputs =
    {
      nixpkgs,
      fenix,
      flake-utils,
      esp-dev,
      ...
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = nixpkgs.legacyPackages.${system};

        # Newer nightlies cannot build std for ESP-IDF; esp-rs/esp-idf's CI pins this one.
        toolchain =
          (fenix.packages.${system}.toolchainOf {
            channel = "nightly";
            date = "2026-10-19";
            sha256 = "sha256-6jzZ+9IJgtEHLMXOelPmrNYW+AQVdsyO+yJgsSz7BLw=";
          }).withComponents
            [
              "cargo"
              "clippy"
              "rust-src"
              "rustc"
              "rustfmt"
            ];

        # ESP-IDF v5.5.2 with the RISC-V toolchain; its setup hook exports IDF_PATH and the tools.
        esp-idf = esp-dev.packages.${system}.esp-idf-riscv;
      in
      {
        devShells.default = pkgs.mkShell {
          packages = [
            toolchain
            esp-idf
          ]
          ++ (with pkgs; [
            just
            jq
            rust-analyzer
            # esp-idf-sys links through it
            ldproxy
            # Flashes the image and reads the serial console
            espflash
            # Supply chain: advisories, sources, bans, licenses
            cargo-deny
            # Nix tooling
            nixfmt
            statix
            deadnix
          ]);

          # esp-idf-sys builds against the ESP-IDF above instead of downloading one.
          ESP_IDF_TOOLS_INSTALL_DIR = "fromenv";
          # bindgen's libclang for esp-idf-sys
          LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";

          shellHook = ''
            echo "================================================================================"
            echo "Emlit Development Environment"

            echo "Configuring Project..."
            git config core.hooksPath .githooks

            echo "Development Environment Ready."
            echo "================================================================================"
          '';
        };
      }
    );
}
