# The device images and the release bundle, built offline and reproducibly (spec 04, Images).
{
  craneLib,
  espIdf,
  espIdfComponents,
  espflash,
  jq,
  ldproxy,
  lib,
  llvmPackages,
  python3,
  runCommand,
  self,
  toolchain,
}:
let
  root = ../.;

  # Not cleanCargoSource, which drops the sdkconfig defaults, partition table, headers and scripts.
  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      ../.cargo/config.toml
      ../Cargo.lock
      ../Cargo.toml
      ../components_esp32p4.lock
      ../crates
      ../platforms
      ../scripts
    ];
  };

  inherit ((lib.importTOML ../Cargo.toml).workspace.package) version;

  linkedVendorDir = craneLib.vendorMultipleCargoDeps {
    cargoLockList = [
      ../Cargo.lock
      "${toolchain}/lib/rustlib/src/rust/library/Cargo.lock"
    ];
  };

  # Crane's is a tree of symlinks: rustc's and gcc's working directory resolves them, so debug
  # info would hold each crate's own store path, past the remap of this one.
  cargoVendorDir = runCommand "vendor-cargo-deps-dereferenced" { } ''
    cp -rL ${linkedVendorDir} $out
    chmod u+w $out $out/config.toml
    substituteInPlace $out/config.toml --replace-fail ${linkedVendorDir} $out
  '';

  tender-fw-frames = craneLib.buildPackage {
    inherit src version cargoVendorDir;
    pname = "tender-fw-frames";
    cargoArtifacts = null;
    cargoExtraArgs = "--offline --locked -p tender-fw-frames";
    doCheck = false;
  };

  target = "riscv32imafc-esp-espidf";

  # The justfile's `firmware` flags.
  cargoFlags = package: ''
    --offline --locked --profile firmware -p ${package} --target ${target} \
      -Zbuild-std=std,panic_abort -Zbuild-std-features=backtrace-trace-only -Zpanic-immediate-abort \
      --config 'profile.firmware.panic="immediate-abort"' \
      --message-format=json-render-diagnostics'';

  shellFunctions = ''
    # Status 0: absent; 1: found; 2: grep failed.
    absent() {
      local rc=0
      LC_ALL=C grep -aq "$@" || rc=$?
      case $rc in
        0) return 1 ;;
        1) return 0 ;;
        *) echo "grep $* failed with $rc" >&2; return 2 ;;
      esac
    }

    # No preceding path character: prebuilt toolchain and Cargo paths hold /build/ components.
    no_build_path() {
      absent -P "(?<![A-Za-z0-9_.+-])\Q$NIX_BUILD_TOP\E/" -- "$1"
    }

    check_no_leaks() {
      local file
      for file in "$@"; do
        absent -F -e /nix/store -- "$file" \
          || {
            echo "$file: holds a /nix/store path, or could not be read" >&2
            LC_ALL=C grep -ao '/nix/store/[[:print:]]*' "$file" | sort -u | head -20 >&2
            return 1
          }
        no_build_path "$file" \
          || { echo "$file: holds a path under $NIX_BUILD_TOP, or could not be read" >&2; return 1; }
      done
    }

    check_leak_check() {
      local rc=0
      printf '\0%s/source/x' "$NIX_BUILD_TOP" > "$TMPDIR/planted-leak"
      no_build_path "$TMPDIR/planted-leak" || rc=$?
      [ "$rc" = 1 ] || { echo "the build-path check missed a planted leak: status $rc" >&2; return 1; }
    }

    # ESP-IDF appends the SHA-256 of everything before it to an app image.
    check_digest() {
      local computed appended
      computed=$(head -c -32 "$1" | sha256sum | cut -d ' ' -f 1)
      appended=$(tail -c 32 "$1" | od -An -v -tx1 | tr -d ' \n')
      [ "$computed" = "$appended" ] \
        || { echo "$1: appended SHA-256 $appended, computed $computed" >&2; return 1; }
    }

    check_frames() {
      riscv32-esp-elf-objcopy --dump-section .stack_sizes="$TMPDIR/stack-sizes" "$1" /dev/null
      # objcopy reports a missing section and still exits 0
      [ -e "$TMPDIR/stack-sizes" ] || { echo "$1: no .stack_sizes section" >&2; return 1; }
      riscv32-esp-elf-nm -C --defined-only "$1" \
        | ${tender-fw-frames}/bin/tender-fw-frames "$TMPDIR/stack-sizes"
    }

    # Each burns eFuses on a first boot.
    check_no_efuse() {
      absent -E -e '^CONFIG_(BOOTLOADER_APP_ANTI_ROLLBACK|NVS_ENCRYPTION|SECURE_BOOT|SECURE_BOOT_V2_ENABLED|SECURE_FLASH_ENC_ENABLED)=y' -- "$1" \
        || { echo "$1 enables an option that burns eFuses" >&2; return 1; }
    }

    # Fused Release builds must satisfy every option in sdkconfig.fused and enable no insecure/dev flags.
    check_fused_sdkconfig() {
      scripts/sdkconfig-holds.sh "$1" platforms/esp32p4/sdkconfig.fused
      absent -E -e '^CONFIG_SECURE_(BOOT_INSECURE|BOOT_ALLOW_[A-Z0-9_]+|BOOT_V2_ALLOW_[A-Z0-9_]+|INSECURE_ALLOW_[A-Z0-9_]+|FLASH_ENCRYPTION_MODE_DEVELOPMENT|FLASH_UART_BOOTLOADER_ALLOW_[A-Z0-9_]+)=y' -- "$1" \
        || { echo "$1 enables an insecure or development security option" >&2; return 1; }
    }

    check_fused_size() {
      local file=$1 align=$2 limit=$3 size
      size=$(wc -c < "$file")
      (( size > 0 && size % align == 0 )) \
        || { echo "$file: size $size B is not a positive multiple of $align B" >&2; return 1; }
      (( size + 4096 <= limit )) \
        || { echo "$file: $size B + 4096 B signature exceeds $limit B limit" >&2; return 1; }
    }

    # The sdkconfig of the ESP-IDF build cargo reported in $1.
    built_sdkconfig() {
      local out_dir
      out_dir=$(jq -r 'select(.reason == "build-script-executed" and (.package_id | contains("esp-idf-sys"))) | .out_dir' "$1")
      [ -f "$out_dir/sdkconfig" ] || { echo "no sdkconfig at '$out_dir'" >&2; return 1; }
      echo "$out_dir/sdkconfig"
    }

    save_image() {
      espflash save-image --chip esp32p4 --flash-size 16mb --flash-freq 80mhz \
        --bootloader "$1" "$2" "$3"
    }

    # IDF-equivalent --secure-pad-v2 pads the unsigned app image to the 64 KiB MMU boundary
    # so the trailing 4 KiB Secure Boot v2 signature sector sits right after the last mapped page.
    save_fused_image() {
      local sdkconfig=$1 elf=$2 out_bin=$3 min_rev max_rev
      min_rev=$(sed -nE 's/^CONFIG_ESP_REV_MIN_FULL=([0-9]+)$/\1/p' "$sdkconfig")
      max_rev=$(sed -nE 's/^CONFIG_ESP_REV_MAX_FULL=([0-9]+)$/\1/p' "$sdkconfig")
      [ -n "$min_rev" ] && [ -n "$max_rev" ] \
        || { echo "$sdkconfig lacks CONFIG_ESP_REV_MIN_FULL or CONFIG_ESP_REV_MAX_FULL" >&2; return 1; }
      esptool.py --chip esp32p4 elf2image \
        --flash_mode qio --flash_freq 80m --flash_size 16MB \
        --min-rev-full "$min_rev" --max-rev-full "$max_rev" \
        --elf-sha256-offset 0xb0 --secure-pad-v2 \
        -o "$out_bin" "$elf"
    }

    partition_table() {
      espflash partition-table --to-binary -o "$1" platforms/esp32p4/partitions.csv
    }

    partition_table_secure() {
      python3 "${espIdf}/components/partition_table/gen_esp32part.py" \
        --secure v2 --offset 0x10000 --flash-size 16MB \
        platforms/esp32p4/partitions-secure.csv "$1"
      [ "$(wc -c < "$1")" -eq 3072 ] \
        || { echo "$1: secure partition table is not 3072 B" >&2; return 1; }
    }
  '';

  mkFirmware =
    {
      pname,
      package,
      cargoArgs ? "",
      buildSubdir,
      preFirmware ? "",
      buildFirmware,
      installFirmware,
      extraArgs ? { },
    }:
    craneLib.mkCargoDerivation (
      {
        inherit
          src
          version
          cargoVendorDir
          pname
          ;

        # A full rebuild every time, so --rebuild covers ESP-IDF and the bootloader.
        cargoArtifacts = null;
        doInstallCargoArtifacts = false;
        # Nothing may rewrite the bytes after espflash appends their digest.
        doNotRemoveReferencesToVendorDir = true;
        doNotRemoveReferencesToRustToolchain = true;
        dontStrip = true;
        dontPatchELF = true;
        dontUseCmakeConfigure = true;

        nativeBuildInputs = [
          espIdf
          espflash
          jq
          # esp-idf-sys links through it
          ldproxy
          python3
        ];

        env = {
          CARGO_INCREMENTAL = "0";
          CMAKE_C_COMPILER_LAUNCHER = "";
          CMAKE_CXX_COMPILER_LAUNCHER = "";
          ESP_IDF_TOOLS_INSTALL_DIR = "fromenv";
          IDF_COMPONENT_CHECK_NEW_VERSION = "0";
          LIBCLANG_PATH = "${llvmPackages.libclang.lib}/lib";
          SOURCE_DATE_EPOCH = "1";
        };

        postUnpack = lib.optionalString (buildSubdir != null) ''
          mkdir -p "$(dirname "$NIX_BUILD_TOP"/${lib.escapeShellArg buildSubdir})"
          mv "$sourceRoot" "$NIX_BUILD_TOP"/${lib.escapeShellArg buildSubdir}
          sourceRoot=${lib.escapeShellArg buildSubdir}
        '';

        buildPhaseCargoCommand = ''
          ${shellFunctions}
          check_leak_check

          export HOME="$TMPDIR/home"
          mkdir -p "$HOME"
          export CARGO_WORKSPACE_DIR="$PWD"

          # rustc applies the last matching prefix. Appended to .cargo/config.toml's rustflags;
          # CARGO_ENCODED_RUSTFLAGS or RUSTFLAGS would replace them.
          export CARGO_TARGET_RISCV32IMAFC_ESP_ESPIDF_RUSTFLAGS="--remap-path-prefix=$PWD=/tender-src --remap-path-prefix=${cargoVendorDir}=/cargo-vendor --remap-path-prefix=${toolchain}=/rust-toolchain"
          # cc appends CFLAGS_<target> to these; exporting that one would drop the ISA and ABI.
          # ESP-IDF's own prefix map covers its CMake build, not C built through cc.
          gcc_root=$(readlink -e "$(riscv32-esp-elf-gcc -print-sysroot)/..")
          export TARGET_CFLAGS="-ffile-prefix-map=$PWD=/tender-src -ffile-prefix-map=${cargoVendorDir}=/cargo-vendor -ffile-prefix-map=${toolchain}=/rust-toolchain -ffile-prefix-map=$gcc_root=/TOOLCHAIN"
          echo "ESP GCC at $gcc_root"

          patchShebangs scripts
          ${preFirmware}
          cargo build ${cargoFlags package} ${cargoArgs} > "$TMPDIR/cargo.json"
          ${buildFirmware}
        '';

        installPhaseCommand = ''
          mkdir -p $out
          ${installFirmware}
        '';
      }
      // extraArgs
    );

  tender-fw-node = lib.makeOverridable (
    {
      buildSubdir ? null,
      supportEmail ? null,
    }:
    let
      out = "target/${target}/firmware";
      checkedSupportEmail =
        if supportEmail == null then
          null
        else if builtins.isString supportEmail && supportEmail != "" then
          supportEmail
        else
          throw "tender-fw-node: supportEmail must be a non-empty ASCII email string or null";
    in
    mkFirmware {
      pname = "tender-fw-node";
      package = "tender-fw-esp32p4";
      inherit buildSubdir;
      preFirmware = ''
        # The component manager writes into what it copies from its cache.
        cp -r --no-preserve=mode ${espIdfComponents} "$TMPDIR/idf-cache"
        export IDF_COMPONENT_CACHE_PATH="$TMPDIR/idf-cache"
        ${lib.optionalString (checkedSupportEmail != null) ''
          export TENDER_FW_SUPPORT_EMAIL=${lib.escapeShellArg checkedSupportEmail}
        ''}
      '';
      buildFirmware = ''
        cmp -s components_esp32p4.lock ${../components_esp32p4.lock} \
          || { echo "the build re-solved components_esp32p4.lock" >&2; exit 1; }
        sdkconfig=$(built_sdkconfig "$TMPDIR/cargo.json")
        scripts/sdkconfig-holds.sh "$sdkconfig" platforms/esp32p4/sdkconfig.defaults
        check_no_efuse "$sdkconfig"
        check_frames ${out}/tender-fw-esp32p4

        save_image ${out}/build/bootloader.bin ${out}/tender-fw-esp32p4 tender-fw-node.bin
        scripts/remote-mark.sh absent ${out}/tender-fw-esp32p4
        scripts/remote-mark.sh absent tender-fw-node.bin
        partition_table partition-table.bin
        python3 -I -B -c 'import runpy, sys; sys.stdout.buffer.write(runpy.run_path("scripts/release-bundle.py")["otadata_select_ota0"]())' \
          > otadata-node.bin

        check_no_leaks ${out}/tender-fw-esp32p4 tender-fw-node.bin ${out}/build/bootloader.bin
        check_digest tender-fw-node.bin
      '';
      installFirmware = ''
        cp tender-fw-node.bin partition-table.bin otadata-node.bin $out/
        cp ${out}/build/bootloader.bin ${out}/tender-fw-esp32p4 $out/
      '';
    }
  ) { };

  tender-fw-updater = lib.makeOverridable (
    {
      updateKey ? null,
      buildSubdir ? null,
    }:
    let
      out = "target/updater/${target}/firmware";
    in
    mkFirmware {
      pname = "tender-fw-updater";
      package = "tender-fw-updater";
      cargoArgs = "--target-dir target/updater";
      inherit buildSubdir;
      # A path, never builtins.readFile: Nix strings cannot hold a DER key's NUL bytes.
      extraArgs = lib.optionalAttrs (updateKey != null) { updateKey = "${updateKey}"; };
      preFirmware = ''
        export ESP_IDF_SYS_ROOT_CRATE=tender-fw-updater
        ${lib.optionalString (updateKey != null) ''
          # The updater's build takes an empty file as no key.
          [ -s "$updateKey" ] || { echo "no update key in $updateKey" >&2; exit 1; }
          install -m 644 "$updateKey" update-key.der
          export TENDER_FW_UPDATE_KEY="$PWD/update-key.der"
        ''}
      '';
      buildFirmware = ''
        sdkconfig=$(built_sdkconfig "$TMPDIR/cargo.json")
        scripts/sdkconfig-holds.sh "$sdkconfig" platforms/esp32p4/updater/sdkconfig.defaults
        for option in ESP32P4_SELECTS_REV_LESS_V3 ESP32P4_REV_MIN_1 BOOTLOADER_APP_ROLLBACK_ENABLE APP_REPRODUCIBLE_BUILD; do
          grep -qx "CONFIG_$option=y" "$sdkconfig" \
            || { echo "$sdkconfig lacks CONFIG_$option=y" >&2; exit 1; }
        done
        check_no_efuse "$sdkconfig"

        save_image ${out}/build/bootloader.bin ${out}/tender-fw-updater tender-fw-updater.bin
        partition_table partition-table.bin

        check_no_leaks ${out}/tender-fw-updater tender-fw-updater.bin ${out}/build/bootloader.bin
        check_digest tender-fw-updater.bin
      '';
      installFirmware = ''
        cp tender-fw-updater.bin partition-table.bin $out/
        cp ${out}/build/bootloader.bin ${out}/tender-fw-updater $out/
      '';
    }
  ) { };

  # Unsigned reproducible fused Release node (spec 04, Dual profiles).
  mkFusedNode =
    {
      configKeys,
      supportEmail ? null,
      buildSubdir ? null,
    }:
    let
      out = "target/${target}/firmware";
      checkedSupportEmail =
        if supportEmail == null then
          null
        else if builtins.isString supportEmail && supportEmail != "" then
          supportEmail
        else
          throw "mkFusedNode: supportEmail must be a non-empty ASCII email string or null";
      keyCount =
        if builtins.isList configKeys then
          builtins.length configKeys
        else
          throw "mkFusedNode: configKeys must be a list of 1 to 3 Ed25519 SPKI DER paths";
      checkedKeys =
        if keyCount < 1 || keyCount > 3 then
          throw "mkFusedNode: configKeys must contain 1 to 3 Ed25519 SPKI DER paths (got ${toString keyCount})"
        else
          map (key: "${key}") configKeys;
      copyKeys = lib.concatImapStringsSep "\n" (i: key: ''
        [ -s ${lib.escapeShellArg key} ] || { echo "no config key in ${key}" >&2; exit 1; }
        install -m 644 ${lib.escapeShellArg key} "config-key-${toString i}.der"
      '') checkedKeys;
      keyEnv = lib.concatImapStringsSep "," (i: _: "config-key-${toString i}.der") checkedKeys;
    in
    mkFirmware {
      pname = "tender-fw-node-fused";
      package = "tender-fw-esp32p4";
      cargoArgs = "--features fused";
      inherit buildSubdir;
      preFirmware = ''
        cp -r --no-preserve=mode ${espIdfComponents} "$TMPDIR/idf-cache"
        export IDF_COMPONENT_CACHE_PATH="$TMPDIR/idf-cache"
        export ESP_IDF_SDKCONFIG_DEFAULTS="platforms/esp32p4/sdkconfig.defaults;platforms/esp32p4/sdkconfig.fused"
        ${copyKeys}
        export TENDER_FW_CONFIG_KEYS=${lib.escapeShellArg keyEnv}
        ${lib.optionalString (checkedSupportEmail != null) ''
          export TENDER_FW_SUPPORT_EMAIL=${lib.escapeShellArg checkedSupportEmail}
        ''}
      '';
      buildFirmware = ''
        cmp -s components_esp32p4.lock ${../components_esp32p4.lock} \
          || { echo "the build re-solved components_esp32p4.lock" >&2; exit 1; }
        sdkconfig=$(built_sdkconfig "$TMPDIR/cargo.json")
        scripts/sdkconfig-holds.sh "$sdkconfig" platforms/esp32p4/sdkconfig.defaults
        check_fused_sdkconfig "$sdkconfig"
        check_frames ${out}/tender-fw-esp32p4

        save_fused_image "$sdkconfig" ${out}/tender-fw-esp32p4 tender-fw-node-fused.bin
        scripts/remote-mark.sh absent ${out}/tender-fw-esp32p4
        scripts/remote-mark.sh absent tender-fw-node-fused.bin
        partition_table_secure partition-table.bin

        check_fused_size ${out}/build/bootloader.bin 4096 57344
        check_fused_size tender-fw-node-fused.bin 65536 14548992
        check_no_leaks ${out}/tender-fw-esp32p4 tender-fw-node-fused.bin ${out}/build/bootloader.bin
        check_digest tender-fw-node-fused.bin
      '';
      installFirmware = ''
        cp tender-fw-node-fused.bin partition-table.bin $out/
        cp ${out}/build/bootloader.bin ${out}/tender-fw-esp32p4 $out/
      '';
    };

  # Unsigned reproducible fused Release updater (spec 04, Dual profiles).
  mkFusedUpdater =
    {
      updateKeys,
      buildSubdir ? null,
    }:
    let
      out = "target/updater/${target}/firmware";
      keyCount =
        if builtins.isList updateKeys then
          builtins.length updateKeys
        else
          throw "mkFusedUpdater: updateKeys must be a list of 2 to 3 SLH-DSA DER paths";
      checkedKeys =
        if keyCount < 2 || keyCount > 3 then
          throw "mkFusedUpdater: updateKeys must contain 2 to 3 SLH-DSA DER paths (got ${toString keyCount})"
        else
          map (key: "${key}") updateKeys;
      copyKeys = lib.concatImapStringsSep "\n" (i: key: ''
        [ -s ${lib.escapeShellArg key} ] || { echo "no update key in ${key}" >&2; exit 1; }
        install -m 644 ${lib.escapeShellArg key} "update-key-${toString i}.der"
      '') checkedKeys;
      keyEnv = lib.concatImapStringsSep "," (i: _: "update-key-${toString i}.der") checkedKeys;
    in
    mkFirmware {
      pname = "tender-fw-updater-fused";
      package = "tender-fw-updater";
      cargoArgs = "--target-dir target/updater --features fused";
      inherit buildSubdir;
      preFirmware = ''
        export ESP_IDF_SYS_ROOT_CRATE=tender-fw-updater
        export ESP_IDF_SDKCONFIG_DEFAULTS="platforms/esp32p4/sdkconfig.defaults;platforms/esp32p4/updater/sdkconfig.defaults;platforms/esp32p4/sdkconfig.fused"
        ${copyKeys}
        export TENDER_FW_UPDATE_KEYS=${lib.escapeShellArg keyEnv}
      '';
      buildFirmware = ''
        sdkconfig=$(built_sdkconfig "$TMPDIR/cargo.json")
        scripts/sdkconfig-holds.sh "$sdkconfig" platforms/esp32p4/updater/sdkconfig.defaults
        for option in ESP32P4_SELECTS_REV_LESS_V3 ESP32P4_REV_MIN_1 BOOTLOADER_APP_ROLLBACK_ENABLE APP_REPRODUCIBLE_BUILD; do
          grep -qx "CONFIG_$option=y" "$sdkconfig" \
            || { echo "$sdkconfig lacks CONFIG_$option=y" >&2; exit 1; }
        done
        check_fused_sdkconfig "$sdkconfig"

        save_fused_image "$sdkconfig" ${out}/tender-fw-updater tender-fw-updater-fused.bin
        partition_table_secure partition-table.bin

        check_fused_size ${out}/build/bootloader.bin 4096 57344
        check_fused_size tender-fw-updater-fused.bin 65536 1048576
        check_no_leaks ${out}/tender-fw-updater tender-fw-updater-fused.bin ${out}/build/bootloader.bin
        check_digest tender-fw-updater-fused.bin
      '';
      installFirmware = ''
        cp tender-fw-updater-fused.bin partition-table.bin $out/
        cp ${out}/build/bootloader.bin ${out}/tender-fw-updater $out/
      '';
    };

  # Unsigned: the maintainer signs UPDATE.BIN offline.
  mkReleaseBundle =
    {
      updateKey,
      gitRev ? self.rev or (throw "mkReleaseBundle: a dirty tree has no revision; pass gitRev"),
    }:
    let
      checkedKey =
        if updateKey == null then throw "mkReleaseBundle: updateKey must not be null" else updateKey;
      updater = tender-fw-updater.override { updateKey = checkedKey; };
    in
    runCommand "tender-release-bundle-${version}"
      {
        nativeBuildInputs = [
          espflash
          python3
        ];
      }
      ''
        export HOME="$TMPDIR"
        cp -r --no-preserve=mode ${src} src
        cd src
        chmod +x scripts/*.sh
        patchShebangs scripts
        python3 -B scripts/release-bundle.py assemble --out "$out" \
          --partitions platforms/esp32p4/partitions.csv \
          --bootloader ${tender-fw-node}/bootloader.bin \
          --node-bin ${tender-fw-node}/tender-fw-node.bin \
          --updater-bin ${updater}/tender-fw-updater.bin \
          --git-rev ${lib.escapeShellArg gitRev}
        python3 -B scripts/release-bundle.py verify --dir "$out"
      '';
in
{
  inherit
    mkFusedNode
    mkFusedUpdater
    mkReleaseBundle
    tender-fw-frames
    tender-fw-node
    tender-fw-updater
    ;
}
