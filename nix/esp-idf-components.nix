# The component manager's cache holding every ESP-IDF component in components_esp32p4.lock.
{
  cacert,
  espIdf,
  lib,
  stdenvNoCC,
  writeText,
}:
let
  manifest = ../platforms/esp32p4/Cargo.toml;
  lock = ../components_esp32p4.lock;
  python = "${espIdf}/python-env/bin/python";

  # The lock's manifest_hash covers esp-idf-sys 0.38.1's rendering (build/native/cargo_driver/config.rs).
  renderManifest = writeText "idf-component-yml.py" ''
    import sys, tomllib

    with open(sys.argv[1], "rb") as file:
        metadata = tomllib.load(file)["package"]["metadata"]["esp-idf-sys"]

    print("dependencies:")
    for extra in metadata["extra_components"]:
        component = extra["remote_component"]
        unrendered = component.keys() - {"name", "version"}
        if unrendered:
            sys.exit(f"{sys.argv[1]}: {component['name']}: unrendered keys {sorted(unrendered)}")
        print(f"  {component['name']}:")
        print(f"    version: '{component['version']}'")
  '';
in
stdenvNoCC.mkDerivation {
  # A fixed-output path follows only name and hash: without the digest a new lock reuses the old output.
  name = "esp-idf-components-${builtins.substring 0 12 (builtins.hashFile "sha256" lock)}";

  outputHashMode = "recursive";
  outputHashAlgo = "sha256";
  outputHash = "sha256-esDytubIj1hkzn/NjAqGa5uwLAv+BBvhP2LS3ySX7ig=";

  dontUnpack = true;
  # Fixup would rewrite the shebangs of hash-checked component files.
  dontFixup = true;

  env = {
    IDF_COMPONENT_CHECK_NEW_VERSION = "0";
    IDF_PATH = "${espIdf}";
    IDF_TARGET = "esp32p4";
    IDF_VERSION = lib.removePrefix "v" espIdf.version;
    SSL_CERT_FILE = "${cacert}/etc/ssl/certs/ca-bundle.crt";
  };

  buildPhase = ''
    runHook preBuild

    export HOME="$TMPDIR/home"
    export IDF_COMPONENT_CACHE_PATH="$out"

    # The component manager skips a main component lacking either file.
    mkdir -p "$HOME" project/main
    touch project/main/CMakeLists.txt
    ${python} -I ${renderManifest} ${manifest} > project/main/idf_component.yml
    install -m 644 ${lock} project/dependencies.lock

    ${python} -I -m idf_component_manager.prepare_components \
      --project_dir="$PWD/project" \
      --lock_path=dependencies.lock \
      --interface_version=3 \
      prepare_dependencies \
      --managed_components_list_file="$PWD/project/managed_components.cmake" \
      --build_dir="$PWD/project"

    if ! cmp ${lock} project/dependencies.lock; then
      diff -u ${lock} project/dependencies.lock || true
      echo "the component manager re-solved components_esp32p4.lock" >&2
      exit 1
    fi

    runHook postBuild
  '';
}
