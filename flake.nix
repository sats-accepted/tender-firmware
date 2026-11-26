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

        # Its component manager 2.2.2 crashes solving esp_hosted's Kconfig-gated
        # dependencies; 2.5.2 is the newest ESP-IDF 5.5's constraints allow.
        esp-dev-patched = pkgs.applyPatches {
          name = "nixpkgs-esp-dev";
          src = esp-dev;
          patches = [ ./nix/esp-dev-component-manager.patch ];
        };

        # As esp-dev's flake builds its packages, from the patched overlay.
        esp-pkgs = import esp-dev.inputs.nixpkgs {
          inherit system;
          overlays = [ (import "${esp-dev-patched}/overlay.nix") ];
          # esptool needs ecdsa, which nixpkgs marks insecure.
          config.permittedInsecurePackages = [ "python3.13-ecdsa-0.19.1" ];
        };

        # ESP-IDF v5.5.2 with the RISC-V toolchain; its setup hook exports IDF_PATH and the tools.
        esp-idf = esp-pkgs.esp-idf-riscv;

        # The mutinynet faucet's client, which nixpkgs does not package.
        mutinynet-cli = pkgs.rustPlatform.buildRustPackage rec {
          pname = "mutinynet-cli";
          version = "0.1.3";
          src = pkgs.fetchCrate {
            inherit pname version;
            hash = "sha256-afp92bG4HSzCq0GXYmC9q896KWnSw4Wz06zp47sP2aw=";
          };
          cargoHash = "sha256-8GmfenDXvsoTapCLq3DSGdOKRi0kY/12rpJDTgI8Tzo=";
        };
      in
      {
        devShells.default = pkgs.mkShell {
          packages = [
            toolchain
            esp-idf
            # Funds the node and opens channels to it for the plan's manual checks
            mutinynet-cli
          ]
          ++ (with pkgs; [
            just
            jq
            rust-analyzer
            # esp-idf-sys links through it
            ldproxy
            # Flashes the image and reads the serial console
            espflash
            # setsid, for just dump
            util-linux
            # Supply chain: advisories, sources, bans, licenses
            cargo-deny
            # just rgs-snapshot
            curl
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
            # Only a submodule never initialized: updating one would reset work in the fork.
            if git submodule status | grep -q '^-'; then
              git submodule update --init
            fi

            echo "Development Environment Ready."
            echo "================================================================================"
          '';
        };
      }
    );
}
