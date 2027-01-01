// Specs 00 and 04: the page's effects over lib/config.mjs and lib/manifest.mjs.
import { FIELD_NAMES, encodeConfig, fieldError, fingerprint16x4, parseEnvEndpoints } from "./lib/config.mjs";
import {
  IMAGES, NODE_ID, buildFlashPlan, checkImage, sha256Hex, validateManifest, verifyImageBytes,
} from "./lib/manifest.mjs";
import {
  SecurityInfoError, UNREADABLE_SECURITY_INFO_MESSAGE, assertUnfusedSecurityInfo,
} from "./lib/security.mjs";
import { ESPLoader, Transport } from "./vendor/esptool-js/bundle.js";

const CHIP_NAME = "ESP32-P4";
const MANIFEST_MAX = 64 * 1024;

const $ = (id) => document.getElementById(id);
const hasSerial = "serial" in navigator;
// `images` holds the verified bytes, which are the bytes flashed.
const state = { images: null, generation: 0, flashing: false };

const describe = (error) =>
  [error.message ?? String(error), ...(error.cause ? [describe(error.cause)] : [])].join(": ");

const log = (text, newline = true) => {
  $("log").textContent += newline ? `${text}\n` : text;
  $("log").scrollTop = $("log").scrollHeight;
};

const endpoints = () => ({
  network: $("network").value,
  ...Object.fromEntries(FIELD_NAMES.map((name) => [name, $(name).value])),
});

function refresh() {
  const errors = FIELD_NAMES.map((name) => {
    const error = fieldError(name, $(name).value);
    // An untouched field is not marked, though it still blocks flashing.
    const shown = error && $(name).value !== "" ? error.message : "";
    $(`${name}-error`).textContent = shown;
    $(name).setAttribute("aria-invalid", String(shown !== ""));
    return error;
  });
  $("flash").disabled = !hasSerial || state.flashing || !state.images || errors.some(Boolean);
}

function reset() {
  state.generation += 1;
  state.images = null;
  $("verification").textContent = "No firmware verified.";
  $("verification").className = "";
  $("fingerprint-box").hidden = true;
  refresh();
}

/** Runs a loader returning { images, summary }, dropping its result if the inputs changed meanwhile. */
async function verify(loader) {
  reset();
  const { generation } = state;
  $("verification").textContent = "Verifying…";
  try {
    const { images, summary } = await loader();
    const fingerprint = fingerprint16x4(await sha256Hex(images[NODE_ID]));
    if (generation !== state.generation) return;
    state.images = images;
    $("verification").textContent = summary;
    $("verification").className = "done";
    $("fingerprint").textContent = fingerprint;
    $("fingerprint-box").hidden = false;
  } catch (error) {
    if (generation !== state.generation) return;
    $("verification").textContent = `Verification failed: ${describe(error)}`;
    $("verification").className = "failed";
  }
  refresh();
}

async function verifyBundle(manifestBytes, imageBytes) {
  const manifest = validateManifest(JSON.parse(new TextDecoder().decode(manifestBytes)));
  const images = {};
  for (const entry of manifest.images) {
    const bytes = await imageBytes(entry.file);
    await verifyImageBytes(bytes, entry);
    images[entry.id] = bytes;
  }
  return { images, summary: `Verified all five images of version ${manifest.version} (${manifest.git_rev}).` };
}

async function download(url) {
  const response = await fetch(url, { cache: "no-store" });
  if (!response.ok) throw new Error(`GET ${url}: HTTP ${response.status}`);
  return new Uint8Array(await response.arrayBuffer());
}

const loadRelease = () =>
  verify(async () => {
    const base = new URL($("base-url").value.replace(/\/?$/, "/"), location.href);
    return verifyBundle(await download(new URL("manifest.json", base)), (file) => download(new URL(file, base)));
  });

async function readFile(file, limit) {
  if (file.size > limit) throw new Error(`${file.name} is ${file.size} bytes, more than ${limit}`);
  return new Uint8Array(await file.arrayBuffer());
}

function loadLocal() {
  const files = new Map(Array.from($("files").files, (file) => [file.name, file]));
  if (files.size === 0) return reset();
  const named = (name, limit) => {
    const file = files.get(name);
    if (!file) throw new Error(`${name} was not picked`);
    return readFile(file, limit);
  };
  return verify(async () => {
    if (files.has("manifest.json")) {
      return verifyBundle(await named("manifest.json", MANIFEST_MAX), (name) =>
        named(name, IMAGES.find(({ id }) => `${id}.bin` === name).limit));
    }
    if (files.size !== 1) throw new Error("pick manifest.json with the images, or tender-fw-node.bin alone");
    const node = await named(`${NODE_ID}.bin`, IMAGES.find(({ id }) => id === NODE_ID).limit);
    checkImage(NODE_ID, node);
    return {
      images: { [NODE_ID]: node },
      summary: "Checked the node image alone: there is no manifest to compare it with.",
    };
  });
}

function progressBars(plan) {
  const bars = plan.map(({ name, address, data }) => {
    const label = document.createElement("label");
    const bar = document.createElement("progress");
    bar.max = 1;
    bar.value = 0;
    label.append(`${name} at 0x${address.toString(16)} (${data.length} B)`, bar);
    return label;
  });
  $("progress").replaceChildren(...bars);
  return (index, written, total) => {
    bars[index].querySelector("progress").value = written / total;
  };
}

// The inputs only: the log stays scrollable.
const lock = (locked) =>
  document.querySelectorAll("#firmware, #endpoints, #erase-nvs").forEach((element) =>
    element.toggleAttribute("inert", locked));

async function flash() {
  const eraseNvs = $("erase-nvs").checked;
  if (eraseNvs && !confirm("Erase NVS? This wipes the seed, Wi-Fi credentials, Owner PIN and version floor.")) return;
  state.flashing = true;
  lock(true);
  refresh();
  $("log").textContent = "";
  $("result").textContent = "Flashing…";
  $("result").className = "";
  let transport;
  try {
    const plan = buildFlashPlan({ images: state.images, configBytes: encodeConfig(endpoints()), eraseNvs });
    transport = new Transport(await navigator.serial.requestPort());
    const loader = new ESPLoader({
      transport,
      baudrate: 921600,
      terminal: { clean: () => {}, write: (text) => log(text, false), writeLine: (text) => log(text) },
    });
    await loader.main();
    if (loader.chip.CHIP_NAME !== CHIP_NAME) {
      throw new Error(`the connected chip is ${loader.chip.CHIP_NAME}, not ${CHIP_NAME}: nothing was written`);
    }
    let securityInfo;
    try {
      securityInfo = await loader.getSecurityInfo();
    } catch (cause) {
      throw new SecurityInfoError(
        "UnreadableSecurityInfo",
        UNREADABLE_SECURITY_INFO_MESSAGE,
        {},
        { cause },
      );
    }
    assertUnfusedSecurityInfo(securityInfo);
    await loader.writeFlash({
      fileArray: plan,
      flashMode: "keep",
      flashFreq: "80m",
      flashSize: "16MB",
      compress: true,
      eraseAll: false,
      reportProgress: progressBars(plan),
    });
    await loader.after("hard_reset");
    $("result").textContent = "Flashed and verified. The board is restarting.";
    $("result").className = "done";
  } catch (error) {
    log(describe(error));
    $("result").textContent = `Flashing failed: ${describe(error)}`;
    $("result").className = "failed";
  } finally {
    await transport?.disconnect().catch((error) => log(`closing the port: ${describe(error)}`));
    state.flashing = false;
    lock(false);
    refresh();
  }
}

$("no-serial").hidden = hasSerial;
$("form").addEventListener("submit", (event) => event.preventDefault());
document.querySelectorAll('input[name="mode"]').forEach((radio) =>
  radio.addEventListener("change", () => {
    $("release").hidden = radio.value !== "release";
    $("local").hidden = radio.value !== "local";
    $("files").value = "";
    reset();
  }));
$("base-url").addEventListener("input", reset);
$("load").addEventListener("click", loadRelease);
$("files").addEventListener("change", loadLocal);
$("env").addEventListener("input", () => {
  Object.entries(parseEnvEndpoints($("env").value)).forEach(([name, value]) => {
    $(name).value = value;
  });
  refresh();
});
FIELD_NAMES.forEach((name) => $(name).addEventListener("input", refresh));
$("flash").addEventListener("click", flash);
addEventListener("beforeunload", (event) => {
  if (state.flashing) event.preventDefault();
});
refresh();
