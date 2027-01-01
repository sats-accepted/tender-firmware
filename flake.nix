{
  description = "Tender firmware: a Lightning node on an ESP32-P4";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    flake-utils.url = "github:numtide/flake-utils";
    crane.url = "github:ipetkov/crane";
    # Not following nixpkgs: its Python environment is built and tested against its own pin.
    esp-dev = {
      url = "github:mirrexagon/nixpkgs-esp-dev";
      inputs.flake-utils.follows = "flake-utils";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      fenix,
      flake-utils,
      esp-dev,
      crane,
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

        # ESP-IDF with the RISC-V toolchain; its setup hook exports IDF_PATH and the tools.
        esp-idf =
          (esp-pkgs.esp-idf-riscv.override {
            # Not below v5.5.3: older bootloaders read slots through a stale cache (spec 04)
            rev = "v5.5.6";
            sha256 = "sha256-BmwOonYVbRkqqG8LmgxG52xlyAC3NWfBC9fNtbIDcec=";
            # esp-idf-riscv's minus gdb, whose v5.5.6 build links a Python 3.14 patchelf can't find
            toolsToInclude = [
              "esp-rom-elfs"
              "openocd-esp32"
              "riscv32-esp-elf"
            ];
          }).overrideAttrs
            {
              # Declares nothing, yet has the component manager write in the store's IDF_TOOLS_PATH
              postPatch = "rm tools/idf_extra_components.yml";
            };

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

        esp-idf-components = pkgs.callPackage ./nix/esp-idf-components.nix {
          espIdf = esp-idf;
        };

        craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

        firmware = pkgs.callPackage ./nix/firmware.nix {
          inherit craneLib self toolchain;
          espIdf = esp-idf;
          espIdfComponents = esp-idf-components;
        };

        # callPackage's override attributes are not derivations.
        checks =
          removeAttrs
            (pkgs.callPackage ./nix/checks.nix {
              inherit craneLib self;
            })
            [
              "override"
              "overrideDerivation"
            ];
      in
      {
        inherit checks;

        packages = {
          inherit esp-idf-components;
          inherit (firmware) tender-fw-frames tender-fw-node tender-fw-updater;
        };

        lib = {
          inherit (firmware) mkFusedNode mkFusedUpdater mkReleaseBundle;
        };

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
            # just test-web
            nodejs
            rust-analyzer
            # esp-idf-sys links through it
            ldproxy
            # Flashes the image and reads the serial console
            espflash
            # setsid, for just dump
            util-linux
            # Supply chain: advisories, sources, bans, licenses
            cargo-deny
            # Fallback C/C++ compiler cache for ESP-IDF and CMake builds
            ccache
            # just sign-update: SLH-DSA from 3.5 on
            openssl
            # llvm-symbolizer for just size; bintools-unwrapped would shadow GNU ld/ar/nm
            llvmPackages.llvm
            # Nix tooling
            nixfmt
            shellcheck
            statix
            deadnix
          ]);

          # esp-idf-sys builds against the ESP-IDF above instead of downloading one.
          ESP_IDF_TOOLS_INSTALL_DIR = "fromenv";
          # bindgen's libclang for esp-idf-sys
          LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";

          shellHook = ''
            echo "================================================================================"
            echo "Tender Firmware Development Environment"

            echo "Configuring Project..."
            git config core.hooksPath .githooks

            if [ -z "''${CMAKE_C_COMPILER_LAUNCHER:-}" ] && command -v ccache >/dev/null 2>&1; then
              export CMAKE_C_COMPILER_LAUNCHER=ccache
            fi
            if [ -z "''${CMAKE_CXX_COMPILER_LAUNCHER:-}" ] && command -v ccache >/dev/null 2>&1; then
              export CMAKE_CXX_COMPILER_LAUNCHER=ccache
            fi

            echo "Development Environment Ready."
            echo "================================================================================"
          '';
        };
      }
    );
}
