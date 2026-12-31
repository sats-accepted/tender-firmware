# The host checks of `nix flake check`; no firmware image is built here.
{
  bash,
  cargo-deny,
  craneLib,
  deadnix,
  espflash,
  git,
  just,
  lib,
  nixfmt,
  nodejs,
  openssl,
  python3,
  self,
  shellcheck,
  statix,
  util-linux,
}:
let
  inherit ((lib.importTOML ../Cargo.toml).workspace.package) version;

  cargoVendorDir = craneLib.vendorCargoDeps { src = self; };

  # The justfile's `host` flags; a drift only costs the cache.
  host = "--workspace --exclude tender-fw-board --exclude tender-fw-esp32p4 --exclude tender-fw-updater";

  cargoArtifacts = craneLib.buildDepsOnly {
    inherit version cargoVendorDir;
    pname = "tender-fw-host";
    src = self;
    doCheck = false;
    buildPhaseCargoCommand = ''
      cargo clippy --locked ${host} --all-targets
      cargo test --locked ${host} --no-run
    '';
  };

  mkCheck =
    name:
    {
      command,
      cargoArtifacts ? null,
      nativeBuildInputs ? [ ],
    }:
    craneLib.mkCargoDerivation {
      inherit version cargoVendorDir cargoArtifacts;
      pname = "tender-fw-check-${name}";
      src = self;
      nativeBuildInputs = [
        git
        just
      ]
      ++ nativeBuildInputs;

      # The recipes and guard.sh list files through git; done before cargo's own directories exist.
      postUnpack = ''
        git -C "$sourceRoot" init -q
        git -C "$sourceRoot" add -A -f
      '';
      # The build sandbox has no /usr/bin/env.
      postPatch = ''
        patchShebangs scripts .githooks
        sed -i 's|#!/usr/bin/env bash|#!${lib.getExe bash}|' justfile
      '';

      buildPhaseCargoCommand = command;
      doInstallCargoArtifacts = false;
      installPhaseCommand = "touch $out";
    };
in
lib.mapAttrs mkCheck {
  clippy = {
    inherit cargoArtifacts;
    command = "just lint-host";
  };
  deny = {
    command = "just deny-offline";
    nativeBuildInputs = [ cargo-deny ];
  };
  fmt.command = "cargo fmt --check";
  guard.command = "just guard";
  nix = {
    command = "just check-nix";
    nativeBuildInputs = [
      deadnix
      nixfmt
      statix
    ];
  };
  shellcheck = {
    command = "shellcheck --severity=warning scripts/*.sh .githooks/*";
    nativeBuildInputs = [ shellcheck ];
  };
  test = {
    inherit cargoArtifacts;
    command = "just test";
    nativeBuildInputs = [
      # test-release-bundle.py builds partition tables with it
      espflash
      nodejs
      openssl
      python3
      shellcheck
      # flock, for scripts/port-lock.sh under the remote host's tests
      util-linux
    ];
  };
}
