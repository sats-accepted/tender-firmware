# Spec 02: Wi-Fi setup

## Motivation

The node needs a 2.4 GHz network to reach its peers, VSS and its chain
source (spec 00). If the network's name and password are compiled into the
image, every image is tied to one network, the password sits wherever the
image is built, and a new network costs a rebuild and a two-minute flash. A
person holding the board should be able to choose a network on its
touchscreen, once, and have the board remember it.

The mechanism has four parts: a setup screen that lists the networks a scan
finds, a keyboard for the password (and for the name of a hidden network), the
camera reading a network's QR code into the same password screen, and one NVS
entry that holds what was entered. The boot joins from that entry, and
only the boot joins. Join stores what was entered and restarts the board.
Setup opens when there is no entry, when credentials just entered fail to
associate, and by hand from the menu and halted screens.

**Rejected: a QR code as the only way in.** Phones and router labels show one,
but not every network has one at hand, and the camera can fail. The code fills
the same form as the keyboard, so it adds to the typed path.

**Rejected: joining as soon as a code is read.** The camera takes whatever code
is in front of it. The password screen shows the network's name, and a person
taps Join.

**Rejected: credentials compiled in as a development default.** It makes two
paths to the same state, and no user takes one of them. The typed path would
be tested only by whoever remembers to clear the default.

**Rejected: a provisioning access point or BLE.** Both need a phone and an
app or a captive portal. The C6 would also have to run as an access point or
BLE peripheral through ESP-Hosted, which is unmeasured on this board. The
board has a touchscreen.

**Rejected: choosing setup from the disconnect reason alone.** No reason code
means wrong credentials on its own (External evidence). ESP-IDF lists 15, 201
and 204 as possibly a wrong password, but 204 is also low signal, and 201 is
also an access point that is off or out of range. 202 (`AUTH_FAIL`) ends
about one boot in ten on this board with correct credentials (spec 00,
External evidence). A board whose router reboots, or that draws a 202, would
open setup and wait for a person who is not there. The rule therefore depends
on whether the credentials have ever joined, and the reason is only shown.

**Rejected: joining in the boot that showed setup.** A 202 clears with a
restart, which resets the C6 (spec 00, External evidence). A retry in the same
boot may draw it again and look like a wrong password. A restart after Join
costs a few seconds and leaves one way to join: from NVS at boot.

**Rejected: open networks.** The node reaches VSS over plain HTTP, and
VSS's token can be replayed for a day by anyone who sees one request (spec
00, Boundaries & constraints). On an open network that is anyone in radio
range. WEP and WPA (TKIP) are broken, and the station's threshold refuses
them (External evidence). Enterprise networks need an identity, a CA
certificate and often a client certificate. A keyboard on a 3.5-inch screen
cannot enter any of these well.

## Behaviour

### Credentials

- Credentials are an SSID of 1 to 32 bytes of UTF-8 with no NUL byte, and a
  password of 8 to 63 printable ASCII characters, or exactly 64 hexadecimal
  digits (External evidence). Anything else is refused where it is entered or
  read, never truncated.
- Credentials are either proven (they have joined at least once) or unproven.
- The board stores at most one set, in NVS namespace `tender` under key
  `wifi`, as one value: a format version, whether it is proven, whether a
  person asked for setup, the SSID and the password. A change to any of them
  writes the whole value again in one write and commit, so a reset during the
  write leaves the old value or the new one, never a mix.
- Join on the setup screen, and the halted screen's Wi-Fi button, set the
  boot's restart count to zero, because the count bounds restarts nobody asked
  for. Join then stores the credentials with no setup asked for, and restarts
  the board. It stores them as unproven, except when the stored proven
  credentials are entered unchanged, which stay proven. A reset between the
  two writes leaves the old value with a count of zero.
- A boot marks its credentials proven once the station has an address.
- A stored value is treated as no credentials if it does not parse, has a
  format version the firmware does not know, or has an SSID or password
  outside the bounds above. The console logs why, naming the version and
  lengths and never the contents. The value stays until setup stores a new
  one.
- A boot halts with why if it cannot open the namespace, or cannot read the
  value for any reason but its absence, because setup could not store what it
  entered.
- No log, panic message or `Debug` impl carries the password, and only the
  password screen draws it, while Show is on; a regtest image's shot of that
  screen sends the drawing over the console (spec 05). A password type prints as
  redacted through `Debug`. The console logs the SSID of the network being
  joined or stored, except in an image built for remote control, which names
  none (spec 05). Of a scan, the console logs only how many networks the scan
  found.
- The station is configured with the stored SSID and password and accepts
  WPA2-Personal or stronger. A WPA/WPA2, WPA2/WPA3 or WPA3 access point joins
  under that threshold; an open, WEP or WPA-only one does not. The password's
  bounds are WPA2's on every network, WPA3-only ones included.
- The Wi-Fi driver is initialised with its own NVS storage off, so the driver
  keeps its configuration in RAM and writes no other copy.

### QR code

- Setup reads the `WIFI:` payload (External evidence): `T` the security type,
  `S` the SSID, `P` the password, each ending at `;`, in any order, with a
  backslash taking the next character literally. Other fields are ignored.
- `T` is `WPA`, `WPA2`, `WPA/WPA2` or `SAE`, in any case. A code with no `T`,
  `nopass`, `WEP` or any other type is refused.
- The SSID and password obey the bounds of Credentials above. A repeated `T`,
  `S` or `P`, a missing SSID or password, or a malformed payload is refused.
- Double quotes are part of the value. ZXing's convention of quoting a value
  that looks like hex is not read.
- A refusal says why without repeating any of the payload.

### The joined station

- Right after the station starts, its power save is set to none
  (`WIFI_PS_NONE`), so the radio does not sleep between beacons. If the call
  is refused, the refusal is logged and the boot goes on.
- While the node runs, the station takes minimum modem sleep
  (`WIFI_PS_MIN_MODEM`) only when the screen is asleep, the AXP2101 reports no
  good USB power and the node is not offline. Otherwise it has none: on USB,
  awake, offline, before the AXP2101's first reading, while its reads fail, or
  once the UI has stopped.
- Main makes the change on its next pass, about 100 ms after a wake or after
  the node goes offline, unless a request or a call to the C6 is holding it.
  Reconnected USB power is seen at the UI's next AXP2101 read, within 10 s
  while the screen sleeps.
- A refused or unanswered change is logged and retried after 10 s, then every
  60 s until one succeeds. Until then main takes neither mode as applied.
- While the node is stopping for an update, main changes nothing. A rejoin
  does not set the mode again.
- The running node counts as offline while the LSP is disconnected and the
  last sync, as the status screen ages it, is at least 300 s old. A node that
  has never synced counts the time it has run instead.
- While the node is offline and the station reports itself associated and
  addressed, main asks the C6 for the access point's record on the first link
  check that finds this state, and then at most once every 60 s. Going back
  online starts the probes over. The console logs the channel and RSSI the C6
  answered with, or the call's error, and never the SSID.
- Main leaves the network and joins it again when a probe fails, or at the
  second probe and after while the node stays offline, at most once every
  300 s. Going back online does not shorten that wait. A down ISP or LSP also
  reads as offline, so it costs a rejoin every 300 s. Nothing restarts the
  board, and a node stopping for an update is neither probed nor rejoined.

### When setup opens

- With an owner PIN set (spec 07), a boot that opens setup, the menu's Wi-Fi
  button and the halted screen's one each ask for the PIN first, and nothing
  below scans, shows the stored credentials or marks them until it is entered.
  A lock while setup shows at boot returns to the prompt, and from the menu
  returns to Status.
- A boot with no stored credentials starts the station, scans, and shows the
  setup screen.
- A boot whose stored value asks for setup starts the station, scans, and
  shows the setup screen with the stored network chosen and its password
  filled in and masked.
- Credentials fail to associate when spec 00's connect call fails or the
  station has not associated within its 15 s. The boot then disconnects the
  station before it scans, as ESP-IDF refuses a scan while the station is
  connecting (External evidence).
- If a boot's unproven credentials fail to associate, it shows the setup
  screen as above, with the disconnect reason as its code and in words, as
  ESP-IDF's tables read it, phrased as a question where they allow another
  cause (External evidence). Join stores the credentials again and restarts.
- If a boot's proven credentials fail to associate, that is a failed join
  (spec 00, Failure modes): the board restarts under the count, then halts.
- A station that does not report started, or associates without an address,
  is a failed join whichever credentials it holds, because a restart is what
  clears both faults (spec 00, External evidence). Unproven credentials
  survive the restart in NVS, and the next boot tries them again.
- The menu screen (spec 01) has a Wi-Fi button that opens setup while the
  node runs. Setup opened this way has Back on the networks screen, returning
  to the menu screen with nothing stored. Its Join restarts the board, which
  stops the node as any reset does (spec 00, Failure modes).
- The halted screen has a Wi-Fi button, except on a halt on the config
  partition (spec 00), the seed (spec 03) or the version floor (spec 04). The
  button marks the stored value
  as asking for setup and restarts the board, because a halt has no station to
  scan with (spec 00, Failure modes). A request unanswered for 15 s fails, as
  a scan does, and the halted screen says so.
- The starting screen has no Wi-Fi button: the boot is joining.
- Setup opened by the boot has no Back, because the boot has no network to
  return to. The exception is a shop till's onboarding (spec 03), whose
  networks screen has Back to the welcome screen with nothing stored. Behind
  the PIN prompt it has none.
- A shop till's onboarding joins only until the stored credentials are proven.
  Once they are, it neither starts the station nor opens setup, so a reset
  resumes at the next step.
- The network name, password and camera screens have a Networks button, as
  does a camera failure. However setup was opened, it returns to the networks screen with the scan that screen
  showed, and stores nothing.

### The boot while setup shows

- While the boot waits on the setup screen, or on spec 03's seed screens, it
  is in a phase of its own. The 480 s deadline does not run in this phase.
  Only Join, or spec 03's Acknowledge and Import, changes the restart count.
  The phase ends in their restart, or in a halt if the UI stops. A scan that
  fails in this phase shows its error, and Scan tries again.
- Setup at boot needs the screen and the touch controller. If either did not
  come up, or the UI stops, the boot halts with that reason instead of waiting
  for taps that cannot come.
- A Wi-Fi fault never restarts a running node (spec 00). Only a person's Join
  restarts it.

### Screens

- Every setup screen keeps the header naming the network the node runs on
  (spec 01, Behaviour). A tap is as spec 01 defines it.
- **Networks.** One row per scanned SSID (its strongest access point),
  strongest first, showing SSID, 1 to 4 signal bars and whether it is
  supported. Scan QR, at the right of the title, opens the camera whether the
  scan is running, listed, failed or unanswered. Extra rows page with More; Scan rescans. Open, WEP, WPA-only and
  enterprise networks are muted and ignore taps. "Other network" is the last
  row after every page, and also shows when a scan finds none. Shows a spinner
  while scanning, "No networks found" when empty, and the error on failure.
  Missing font glyphs draw as `?`; long SSIDs truncate with an ellipsis;
  identical-looking rows remain distinct by position. Under the rows, a muted
  line says "2.4 GHz networks only".
- **Network name.** Title "Other network", printable-ASCII field (non-ASCII
  hidden SSIDs cannot be entered), bounds line, keyboard without Show,
  Networks and Next (muted until the field holds a valid SSID; opens the
  password screen).
- **Password.** SSID title, masked field, Show key (plain text until tapped
  again or the screen is left), keyboard, Networks and Join (muted until the
  password is within its bounds, stated below the field).
- **Camera.** Title "Scan Wi-Fi QR", the preview of spec 06 and Networks. A
  Wi-Fi code opens the password screen of its SSID with its password filled in
  and masked, for the person to check and Join; the SSID need not be in the
  scan. A camera failure or a refused code shows "Can't scan" with why,
  Networks and Scan again. Setup's camera has no scan timeout.
- **Keyboard.** Four layers covering printable ASCII (`0x20` to `0x7E`):
  lower case, upper case, digits with common symbols, and other symbols, with
  QWERTY letters across ten columns, shift/symbol-layer key, letter/symbol
  key, space and backspace. Layers stay until changed. A field ignores keys
  once full (32 characters for SSID, 64 for password) and shows its end when
  longer than its line.
- **Restarting.** Shown after Join and after the halted screen's Wi-Fi button
  until the board restarts. On store failure or 15 s timeout, says so and
  offers Networks; from the halted screen, returns to the halted screen with
  the reason appended and offers Wi-Fi again.

## Failure modes

- **No credentials, no screen:** the boot halts with the reason. It cannot
  join without credentials, and nothing can enter them.
- **The camera fails or the code is refused:** setup says why and stores
  nothing. The list and the keyboard still work.
- **The scan fails or finds nothing:** setup says so and offers Scan. A scan
  unanswered for 15 s is given up on, as an address request is (spec 01).
- **Wrong password, first join:** the station fails to associate, and setup
  opens again with the reason. The password is kept for editing.
- **Right password, flaky association (202):** on unproven credentials,
  setup opens and Join restarts the board, which resets the C6. On proven
  ones, the board restarts under the count (spec 00).
- **The router's password changed:** the proven credentials fail to
  associate, and the board restarts three times and halts. The halted screen's
  Wi-Fi button restarts it into setup with the old credentials filled in.
- **The access point is off at boot:** proven credentials restart under the
  count. Unproven ones open setup.
- **A reset during setup:** setup stores nothing before Join, so the next boot
  does what the stored value says. A reset between Join's two writes leaves
  the old value with a count of zero.
- **A stored entry that will not parse:** setup opens, as for no entry.
- **A request the screen gave up on:** main may take a Join or a request for
  setup after the screen's 15 s, because a step held main. The request still
  stores and restarts, as the person asked.
- **Marking credentials proven fails:** the console says so and they stay
  unproven. A later boot whose association fails therefore opens setup instead
  of restarting. The next boot that joins marks them again.
- **A WPA3-only network with a password under 8 characters:** the password
  cannot be entered, and the network cannot be joined.
- **A power-save change fails:** the C6 may hold either mode. The retry's wait
  applies to leaving modem sleep too, so a woken or offline node can stay in it
  for 10 s, or 60 s after repeated failures.
- **The link reports up but carries nothing:** the node runs offline, and main
  rejoins the network. If the C6 or the SDIO link to it has stopped answering,
  the rejoin's calls fail too and only a reset recovers.
- **A halt whose thread is stuck in a step** (spec 00, a halt by the
  deadline): nothing answers the Wi-Fi button's request, and it fails.

Nothing here holds money. A restart from setup is a reset, which the node
must already survive (spec 00).

## Boundaries & constraints

Owns: the credentials, their NVS entry, the QR payload's reading, the scan's
result as shown, the setup screens, and the choice between setup, restart and halt after a join fails.

Does not own: the join's bounds, the restart count and the 480 s deadline
(spec 00), the panel, touch reading and rendering (spec 01), and the camera and
QR decoding (spec 06).

The UI asks the Wi-Fi owner, not the node, for a scan, a join and setup, as
requests across spec 01's boundary. A scan is answered with at most 20 access
points or with why there are none (carrying ESP-IDF's error as text, since the
core cannot name ESP-IDF's error type). A join or setup request is answered by
the restart, or by why the value could not be stored.

NVS writes run on main, which owns Wi-Fi and whose stack is in internal RAM,
never on the node's or the UI's thread; a thread whose stack is in PSRAM must
not write NVS (spec 00, Boundaries & constraints). A halted boot's thread waits
for a setup request, not only for a reset. The Wi-Fi thread takes every request
and forwards an address request to the node's thread over a queue of its own
with the same room; while the node is still answering the last address request,
the next one finds that queue full and fails as a full queue does (spec 01).

Assumes: the C6 scans and joins as ESP-Hosted forwards the calls, and a person
who opens setup can read and type the password. With an owner PIN set, only
someone who knows it gets that far (spec 07).

Exposure: on unfused builds (flash encryption off), the NVS entry is plain text
in the board's flash. Anyone holding the board can read it over USB with
`espflash`, without opening the case (inferred), as they can read the seed
(spec 03, Boundaries & constraints). On fused builds (`--features fused`), the
P4's `nvs` partition is encrypted with XTS-AES-256 keys protected by hardware
Flash Encryption, blocking USB/JTAG readout from the P4. However, the ESP32-C6
radio co-processor has its own flash outside the P4's Flash Encryption boundary:
while the P4 disables driver flash storage (`WIFI_STORAGE_RAM`), fused builds
rely on the factory C6 slave respecting `nvs_enable = false` and do not provide
hardware-encrypted storage on the C6 itself. Setup at boot fills in the stored
password, which Show draws. The C6's own flash may also hold the password from
boots whose Wi-Fi driver stored its configuration (External evidence, inferred;
Open questions).

Constraints:

- ESP-IDF's station takes an SSID of up to 32 bytes and a password of up to
  64 (External evidence).
- NVS keys and namespaces are at most 15 characters (External evidence).
- The UI's thread has a 16 KiB stack in internal RAM (spec 01). The setup
  model, its scan result and the keyboard's field live on the heap, in PSRAM,
  as all Rust allocations do. Drawing them must fit the stack.
- A scan result holds at most 20 access points: the first 20 records the
  driver gives, read onto the heap, not onto the main task's stack. ESP-IDF
  states no order for the records, though they came strongest first on this
  board (External evidence). A strong network can therefore be among those
  dropped, and Other network still reaches it. The console logs how many
  records there were.
- The main task's stack is 16 KiB of internal RAM (External evidence). A scan
  runs on it, and the UI's thread sorts the scan's answer. Neither uses std's
  stable sort, which allocates a 4 KiB stack scratch buffer past 20 elements
  (`driftsort_main`), and `clippy.toml` refuses it in this repo's crates. After
  each scan the console logs the least free stack the main task has had since
  boot.
- Each call to the C6 waits at most 5 s for its answer. A scan therefore fails
  past about 5 s and holds main at most about 15 s, or 20 s while the link is
  down (External evidence, inferred). At boot, setup turns the 480 s deadline
  off before it scans, so this bound is what keeps a C6 that stops answering
  from holding the boot there.
- The offline probe is one such call on main, so it can hold the UI's requests
  for 5 s once a minute, and a rejoin's two calls for 10 s more once every
  300 s. A power-save change is another: unanswered, it holds
  them for 5 s, at most once per retry.

## External evidence

### ESP-IDF v5.5.x

- **Disconnect reason codes:** the wrong-password table lists
  `4WAY_HANDSHAKE_TIMEOUT` (15, replaced with `WIFI_REASON_HANDSHAKE_TIMEOUT`
  in ESP), `NO_AP_FOUND` (201, listed because of a security mismatch — a
  password set for an unencrypted AP, or none for an encrypted one — and also
  returned when the AP is off or out of range), and `HANDSHAKE_TIMEOUT` (204,
  also in the low-RSSI table). `AUTH_FAIL` (202) is authentication rejected by
  the AP (Auth Phase, s2.4); 210, 211 and 212 indicate an AP whose security,
  auth threshold or RSSI does not fit. Checked 2026-12-02: ESP-IDF v5.5.2
  `docs/en/api-guides/wifi.rst`,
  `components/esp_wifi/include/esp_wifi_types_generic.h`
  (`wifi_err_reason_t`).
- **Scan while connecting:** `esp_wifi_scan_start` returns `ESP_ERR_WIFI_STATE`
  while the station is connecting. Checked 2026-12-02: ESP-IDF v5.5.2
  `components/esp_wifi/include/esp_wifi.h:522`.
- **Active scan dwell:** defaults to 120 ms per channel (~1.6 s across 13
  channels, computed; 2.5 to 2.9 s measured on this board through ESP-Hosted).
  Checked 2026-12-02: ESP-IDF v5.5.2 `esp_wifi_types_generic.h`
  (`WIFI_ACTIVE_SCAN_MAX_DEFAULT_TIME`), `docs/en/api-guides/wifi.rst`.
- **Wi-Fi driver flash storage:** defaults to `WIFI_STORAGE_FLASH` unless
  disabled via `esp_wifi_set_storage`. Checked 2026-12-02: ESP-IDF v5.5.2
  `components/esp_wifi/include/esp_wifi.h`.
- **Auth threshold and scan order:** `wifi_scan_threshold_t` is the weakest
  auth mode to accept, defaulting to WPA2 with a password of 8 or more
  characters (rejecting WEP/WPA). Neither `esp_wifi_scan_get_ap_records` nor
  the Wi-Fi guide specifies a sort order for scan records (`sort_method` only
  selects which AP to connect to). Checked 2026-12-02: ESP-IDF v5.5.2
  `esp_wifi_types_generic.h:366`, `components/esp_wifi/include/esp_wifi.h:610`,
  `docs/en/api-guides/wifi.rst`.
- **SSID and password bounds:** `wpa_supplicant` defines a WPA2 key as an
  8..63-character ASCII passphrase or 64-hex-digit 32-octet PSK (checked in
  its DPP parser; the station's own check is in the closed Wi-Fi blob;
  restricting passphrases to printable ASCII is this spec's rule, not the
  standard's). `wifi_sta_config_t.ssid` is 32 bytes with no length field (so
  the driver terminates it at the first NUL, inferred). Checked 2026-12-02:
  ESP-IDF v5.5.2 `components/wpa_supplicant/src/wps/wps.h:434`,
  `components/wpa_supplicant/src/common/dpp.c:3839` and `:3849`,
  `esp_wifi_types_generic.h:526` and `:552`.
- **NVS limits and durability:** keys and namespace names are at most 15
  characters (`NVS_KEY_NAME_MAX_SIZE` 16 with NUL); strings at most 4,000 B. A
  power-off at any point loses at most the new key-value pair if it was being
  written. Without NVS encryption, physical access to flash allows altering,
  erasing or adding pairs. NVS survives `just flash` (`espflash` writes only
  the bootloader, partition table and app). Checked 2026-12-02: ESP-IDF v5.5.2
  `components/nvs_flash/include/nvs.h:61`,
  `docs/en/api-reference/storage/nvs_flash.rst`, and board check.
- **Main task stack overhead:** ESP-IDF adds 512 B (`TASK_EXTRA_STACK_SIZE`)
  to `CONFIG_ESP_MAIN_TASK_STACK_SIZE` (so 16 KiB configures 16,896 B);
  `uxTaskGetStackHighWaterMark` returns bytes. Checked 2026-12-23: ESP-IDF
  v5.5.6 `components/esp_system/include/esp_task.h`,
  `components/freertos/FreeRTOS-Kernel/include/freertos/task.h`.

### esp_hosted 1.4.7 & factory C6 slave

- **Synchronous RPC forwarding and 5 s bound:** `esp_hosted` 1.4.7 forwards
  `esp_wifi_scan_start`, `esp_wifi_scan_get_ap_records`,
  `esp_wifi_set_storage`, `esp_wifi_set_ps`, `esp_wifi_sta_get_ap_info` and
  init `nvs_enable` to the C6 as synchronous RPCs. `RPC_DEFAULT_REQ` sets
  `rsp_timeout_sec` to `DEFAULT_RPC_RSP_TIMEOUT` (5 s), `rpc_wifi_scan_start`
  keeps that default, and `wait_for_sync_response` waits that long on the
  response semaphore. Inferred: a blocking scan taking > ~5 s fails, and a
  three-RPC scan (start, count, read) holds main at most ~15 s (~20 s with a
  preceding disconnect while the link is down). Checked 2026-12-02 and
  2026-12-27: `esp_hosted` 1.4.7 `host/api/src/esp_hosted_api.c:298` and
  `:303`, `host/drivers/rpc/slaveif/rpc_slave_if.h:48`,
  `host/drivers/rpc/wrap/rpc_wrap.c:52`, `:58`, `:1411`, `:1440`, `:1473`,
  `:1537`, `:1555`, `host/drivers/rpc/core/rpc_req.c:176`,
  `host/drivers/rpc/core/rpc_core.c:758` and `:782`,
  `slave/main/slave_control.c:348`.
- **Board-measured scan behaviour:** blocking scans through ESP-Hosted work
  both before connecting (~2.5 s) and while joined (~2.9 s), returning records
  strongest first on this board. `esp_wifi_scan_get_ap_records` through
  ESP-Hosted does not write back the actual record count (leaving the caller's
  buffer size unchanged with trailing empty records, inferred). Checked
  2026-12-02: board measurements.
- **Factory C6 scan-method override:** the board's factory C6 slave overwrites
  `ScanMethod::FastScan` back to `CompleteScan(Signal)`
  (`WIFI_ALL_CHANNEL_SCAN` / `WIFI_CONNECT_AP_BY_SIGNAL`), matching
  `esp_hosted` 1.4.7 `slave/main/slave_control.c:935-936`. Checked 2026-12-17:
  board read-back probe and `esp_hosted` 1.4.7.
- **Association faults on this board:** a 5 GHz-only AP fails with 201, a
  wrong password gave reason 15 and had not associated by 22 s, and about one
  boot in ten fails with 202 on valid credentials, clearing on restart
  (checked 2026-11-14, 2026-11-27 and 2026-12-02: board measurements and spec
  00, External evidence).
- **C6 flash copy:** that the factory C6 slave wrote the station password to
  the C6's own flash on earlier boots that passed `nvs_enable` is inferred, as
  the factory slave's source and version are unknown.

### ZXing

- **`WIFI:` payload:** `WIFI:T:WPA;S:mynetwork;P:mypass;;`. Fields come in any
  order. `T` is `WEP`, `WPA`, `WPA2-EAP` or `nopass`, or is omitted for no
  password. `S` is required. Backslash, `;`, `,`, `"` and `:` are escaped with a
  backslash. A value that could be read as hex is enclosed in double quotes.
  `SAE` and `WPA/WPA2` are not listed there; accepting them is this spec's rule.
  Checked 2026-12-30: ZXing wiki, "Barcode Contents", Wi-Fi network config
  (https://github.com/zxing/zxing/wiki/Barcode-Contents).

### esp-idf-svc 0.53.0 & embedded-svc 0.29.0

- **Wi-Fi wrapper behaviour:** `EspWifi::new` sets `nvs_enable` iff given an
  NVS partition; `src/wifi.rs` wraps no `esp_wifi_set_ps` call.
  `get_scan_result_n` returns up to N APs and the driver's total count,
  dropping non-UTF-8 SSIDs; default `ScanConfig` hides hidden networks.
  `ClientConfiguration` copies a `heapless::String` (UTF-8) SSID into a zeroed
  32-byte field, sets the threshold auth mode from its `auth_method`
  (defaulting to WPA2-Personal) and sets PMF `capable` (deprecated by ESP-IDF;
  always connects in PMF mode if the AP advertises it). Checked 2026-12-02 and
  2026-12-27: `esp-idf-svc` 0.53.0 `src/wifi.rs:168`, `:200`, `:472`, `:546`;
  `embedded-svc` 0.29.0 `src/wifi.rs`; ESP-IDF v5.5.2
  `esp_wifi_types_generic.h` (`wifi_pmf_config_t`).
- **Non-atomic `set_blob`:** `EspNvs::set_blob` and
  `EspKeyValueStorage::set_raw` erase the key before writing the new value (a
  power-off between them loses the key), so firmware calls `nvs_set_blob` and
  `nvs_commit` directly. Checked 2026-12-02: `esp-idf-svc` 0.53.0
  `src/nvs.rs:455` and `:999`.

### Rust std (pinned nightly)

- **Stable sort stack scratch:** `slice::sort_by_key` allocates a 4,096 B
  scratch buffer on the stack in `driftsort_main` (for `len > 20`).
  Checked 2026-12-29: `core/src/slice/sort/stable/mod.rs:119-121`.

## Open questions

- **The C6's copy:** whether the C6's flash holds the development network's
  password, and how to erase it. Settled by the slave firmware's source at its
  version, or by reading the C6's NVS.
- **Rejoining a stalled link:** whether leaving and joining the network clears
  a stall has not been seen on the board. Settled by a stall on hardware.
- **Signal bars:** the RSSI at which each bar is drawn is a choice, not a
  measurement. Settled by scanning near and far from an access point.
- **Forgetting a network:** setup replaces the stored credentials but cannot
  erase them. Settled if a board is ever handed on.
- **Halted screen's Wi-Fi button on hardware:** marking setup requested from a
  halted boot and restarting into setup has not been verified on the board.
  Settled by triggering a halt on hardware and exercising the button.
