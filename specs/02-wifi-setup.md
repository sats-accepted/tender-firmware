# Spec 02: Wi-Fi setup

## Motivation

The node needs a 2.4 GHz network to reach its peers, VSS and its chain
source (spec 00). If the network's name and password are compiled into the
image, every image is tied to one network, the password is wherever the image
is built, and a new network costs a rebuild and a two-minute flash. A person
holding the board should be able to choose a network on its touchscreen, once,
and have the board remember it.

The mechanism has three parts: a setup screen that lists the networks a scan
finds, a keyboard for the password (and for the name of a hidden network), and
one NVS entry that holds what was entered. The boot joins from that entry, and
only the boot joins. Join stores what was entered and restarts the board.
Setup opens when there is no entry, when credentials just entered fail to
associate, and by hand from the menu and halted screens.

**Rejected as the first path: a QR code read by the camera.** It would fill
the same form as the keyboard, so it adds to the typed path and cannot
replace it.

**Rejected: credentials compiled in as a development default.** It makes two
paths to the same state, and no user takes one of them. The typed path would
be tested only by whoever remembers to clear the default.

**Rejected: a provisioning access point or BLE.** Both need a phone and an
app or a captive portal. The C6 would also have to run as an access point or
BLE peripheral through ESP-Hosted, which is unmeasured on this board. The
board has a touchscreen.

**Rejected: choosing setup from the disconnect reason alone.** No reason code
means wrong credentials on its own (Evidence). ESP-IDF lists 15, 201 and 204
as possibly a wrong password, but 204 is also low signal, and 201 is also an
access point that is off or out of range. 202 (AUTH_FAIL) ends about one boot
in ten on this board with correct credentials (spec 00, Evidence). A board
whose router reboots, or that draws a 202, would open setup and wait for a
person who is not there. The rule therefore depends on whether the
credentials have ever joined, and the reason is only shown.

**Rejected: joining in the boot that showed setup.** A 202 clears with a
restart, which resets the C6 (spec 00, Evidence). A retry in the same boot
may draw it again and look like a wrong password. A restart after Join costs
a few seconds and leaves one way to join: from NVS at boot.

**Rejected: open networks.** The node reaches VSS over plain HTTP, and
VSS's token can be replayed for a day by anyone who sees one request (spec
00, Boundaries). On an open network that is anyone in radio range. WEP and
WPA (TKIP) are broken, and the station's threshold refuses them (Evidence).
Enterprise networks need an identity, a CA certificate and often a client
certificate. A keyboard on a 3.5-inch screen cannot enter any of these well.

## Behavior

### Credentials

- Credentials are an SSID of 1 to 32 bytes of UTF-8 with no NUL byte, and a
  password of 8 to 63 printable ASCII characters, or exactly 64 hexadecimal
  digits (Evidence). Anything else is refused where it is entered or read,
  never truncated.
- Credentials are either proven (they have joined at least once) or unproven.
- The board stores at most one set, in NVS namespace `emlit` under key
  `wifi`, as one value: a format version, whether it is proven, whether a
  person asked for setup, the SSID and the password. A change to any of them
  writes the whole value again, so a reset during the write leaves the old
  value or the new one, never a mix.
- Join on the setup screen, and the halted screen's Wi-Fi button, set the
  boot's restart count to zero, because the count bounds restarts nobody asked
  for. Join then stores the credentials with no setup asked for, and restarts
  the board. It stores them as unproven. The exception is the stored proven
  credentials entered unchanged, which stay proven. A reset between the two
  writes leaves the old value with a count of zero.
- A boot marks its credentials proven once the station has an address.
- A stored value is treated as no credentials if it does not parse, has a
  format version the firmware does not know, or has an SSID or a password
  outside the bounds above. The console logs why, naming the version and
  lengths and never the contents. The value stays until setup stores a new
  one.
- A boot halts with why if it cannot open the namespace, or cannot read the
  value for any reason but its absence, because setup could not store what it
  entered.
- No log, panic message or `Debug` impl carries the password, and only the
  password screen draws it, while Show is on. A password type prints as
  redacted through `Debug`. The console logs the SSID of the network being
  joined or stored, but an image built for remote control names none
  (spec 05). Of a scan, the console logs only how many networks the scan found.
- The station is configured with the stored SSID and password and accepts
  WPA2-Personal or stronger. A WPA/WPA2, WPA2/WPA3 or WPA3 access point
  joins under that threshold. An open, WEP or WPA-only one does not. The
  password's bounds are WPA2's on every network, WPA3-only ones included.
- The Wi-Fi driver is initialised with its own NVS storage off, so the
  driver keeps its configuration in RAM and writes no other copy.

### The joined station

- Right after the station starts, its power save is set to none
  (`WIFI_PS_NONE`), so the radio does not sleep between beacons. If the call
  is refused, the refusal is logged and the boot goes on.
- The running node counts as offline while the LSP is disconnected and the
  last sync, as the status screen ages it, is at least 300 s old. A node
  that has never synced counts the time it has run instead.
- While the node is offline and the station reports itself associated and
  addressed, main asks the C6 for the access point's record. It asks at the
  first link check that finds this state, and then at most once every 60 s.
  Going back online resets the limit. The console logs the channel and RSSI
  the C6 answered with, or the call's error, and never the SSID. The probe
  only observes: it does not reconnect or restart.

### When setup opens

- A boot with no stored credentials starts the station, scans, and shows
  the setup screen.
- A boot whose stored value asks for setup starts the station, scans, and
  shows the setup screen with the stored network chosen and its password
  filled in and masked.
- Credentials fail to associate when spec 00's connect call fails or the
  station has not associated within its 15 s. The boot then disconnects
  the station before it scans, as ESP-IDF refuses a scan while the station
  is connecting (Evidence).
- If a boot's unproven credentials fail to associate, it shows the setup
  screen as above, with the disconnect reason. The reason is shown as its
  code and in words, as ESP-IDF's tables read it, phrased as a question where
  they allow another cause (Evidence). Join stores the credentials again and
  restarts.
- If a boot's proven credentials fail to associate, that is a failed join, as
  spec 00 Failure Modes describes: the board restarts under the count, then
  halts.
- A station that does not report started, or associates without an address,
  is a failed join whichever credentials it holds, because a restart is what
  clears both faults (spec 00, Evidence). Unproven credentials survive the
  restart in NVS, and the next boot tries them again.
- The menu screen (spec 01) has a Wi-Fi button that opens setup while the
  node runs. Setup opened this way has Back on the networks screen, which
  returns to the menu screen with nothing stored. Its Join restarts the
  board, which stops the node as any reset does (spec 00, Failure Modes).
- The halted screen has a Wi-Fi button, except on a halt on the seed
  (spec 03) or the version floor (spec 04). The button marks the stored value
  as asking for setup and restarts the board, because a halt has no station
  to scan with (spec 00, Failure Modes). A request unanswered for 15 s fails,
  as a scan does, and the halted screen says so.
- The starting screen has no Wi-Fi button: the boot is joining.
- Setup opened by the boot has no Back, because the boot has no network to
  return to.
- The network name and password screens have a Networks button. However
  setup was opened, it returns to the networks screen with the scan that
  screen showed, and stores nothing.

### The boot while setup shows

- While the boot waits on the setup screen, or on spec 03's seed screens, it
  is in a phase of its own. The 480 s deadline does not run in this phase.
  Only Join, or spec 03's Acknowledge and Import, changes the restart count.
  The phase ends in their restart, or in a halt if the UI stops (below). A
  scan that fails in this phase shows its error, and Scan tries again.
- Setup at boot needs the screen and the touch controller. If either did not
  come up, or the UI stops, the boot halts with that reason instead of
  waiting for taps that cannot come.
- A Wi-Fi fault never restarts a running node (spec 00). Only a person's Join
  restarts it.

### Screens

- Every setup screen keeps the header naming the network the node runs on
  (spec 01, Screens).
- **Networks.** A scan's result: one row per SSID, showing that SSID's
  strongest access point, with the strongest first. A row shows the SSID, its
  signal as one to four bars, and whether it is supported. Rows that do not
  fit page with a More button. A Scan button scans again. Networks that are
  open, WEP, WPA-only or enterprise are drawn muted and take no taps. The
  last row is "Other network", for a hidden SSID. A scan shows a spinner
  while it runs, "No networks found" when it finds none, and the error when
  it fails.
- An SSID is drawn in the font's glyphs. A character the font lacks is drawn
  as `?`, and an SSID too long for its row is cut with an ellipsis. Two rows
  that look the same are still two networks, chosen by position.
- **Network name.** For Other network: "Other network" as the title, a
  field, a line under it stating its bounds, the keyboard without Show, and
  Networks and Next. Next is muted and takes no taps until the field holds
  an SSID. It opens the password screen for that SSID. The field takes
  printable ASCII only, so a hidden SSID with other bytes cannot be entered.
- The Other network row is the last row of the networks screen, after every
  page of networks. It also shows when a scan finds none.
- **Password.** The SSID as the title, a masked field, a Show key that draws
  the password in plain text until tapped again or the screen is left, the
  keyboard, and Networks and Join. Join is drawn muted and takes no taps
  until the password is within its bounds, and a line under the field states
  them.
- **Keyboard.** Four layers: lower case, upper case, digits with common
  symbols, and the other symbols. Together they are printable ASCII (0x20 to
  0x7E). The keyboard has letters in QWERTY order, ten columns of keys, a
  shift key that also switches between the two symbol layers, a key that
  switches between letters and symbols, space and backspace. A layer stays
  until changed. A field ignores keys once full (32 characters for an SSID,
  64 for a password) and shows its end when it is longer than its line.
- **Restarting.** After Join, and after the halted screen's Wi-Fi button, a
  screen says the board restarts, until it does. If the credentials could not
  be stored, or nothing answers within 15 s, the screen says so instead and
  offers Networks. After the halted screen's Wi-Fi button, the halted screen
  instead comes back with the reason after its error, and offers Wi-Fi again.
- A tap is as spec 01 defines it, on whichever key or button the press
  landed on.

## Boundaries

Owns: the credentials, their NVS entry, the scan's result as shown, the
setup screens, and the choice between setup, restart and halt after a join
fails.

Does not own: the join's bounds, the restart count and the 480 s deadline,
which stay spec 00's, and the panel, touch reading and rendering, which stay
spec 01's.

The UI asks the Wi-Fi's owner, not the node, for a scan, a join and setup, as
requests across spec 01's boundary. A scan is answered with at most 20 access
points (Constraints) or with why there are none. ESP-IDF's error is carried
as its text, because the core cannot name ESP-IDF's error type. A join or
setup request is answered by the restart, or by why the value could not be
stored.

NVS writes run on the thread that owns Wi-Fi, whose stack is in internal RAM
(Evidence), never on the node's or the UI's thread. A halted boot's thread
waits for a setup request, not only for a reset. The Wi-Fi thread takes every
request. It passes an address request on to the node's thread over a queue of
its own with the same room. While the node is still answering the last
address request, the next one therefore finds that queue full, and fails as
a full queue does (spec 01).

Assumes: the C6 scans and joins as ESP-Hosted forwards the calls, and a
person who opens setup can read and type the password.

Exposure: with flash encryption off, the NVS entry is plain text in the
board's flash. Anyone holding the board can read it over USB with espflash,
without opening the case (inferred), as they can read the seed (spec 03,
Boundaries). Setup at boot fills in the stored password, which Show draws.
The C6's own flash may also hold the password from boots whose Wi-Fi driver
stored its configuration (Evidence, inferred; Open Questions).

## Failure Modes

- **No credentials, no screen:** the boot halts with the reason. It cannot
  join without credentials, and nothing can enter them.
- **The scan fails or finds nothing:** setup says so and offers Scan. A scan
  unanswered for 15 s is given up on, as an address request is (spec 01).
- **Wrong password, first join:** the station fails to associate, and setup
  opens again with the reason. The password is kept for editing.
- **Right password, flaky association (202):** on unproven credentials,
  setup opens and Join restarts the board, which resets the C6. On proven
  ones, the board restarts under the count (spec 00).
- **The router's password changed:** the proven credentials fail to
  associate, and the board restarts three times and halts. The halted
  screen's Wi-Fi button restarts it into setup with the old credentials
  filled in.
- **The access point is off at boot:** proven credentials restart under the
  count. Unproven ones open setup.
- **A reset during setup:** setup stores nothing before Join, so the next
  boot does what the stored value says. A reset between Join's two writes
  leaves the old value with a count of zero.
- **A stored entry that will not parse:** setup opens, as for no entry.
- **A request the screen gave up on:** main may take a Join or a request for
  setup after the screen's 15 s, because a step held main. The request still
  stores and restarts, as the person asked.
- **Marking credentials proven fails:** the console says so and they stay
  unproven. A later boot whose association fails therefore opens setup
  instead of restarting. The next boot that joins marks them again.
- **A WPA3-only network with a password under 8 characters:** the password
  cannot be entered, and the network cannot be joined.
- **The link reports up but carries nothing:** the node runs offline and the
  probe logs whether the C6 still answers. Nothing recovers the link by
  itself.
- **A halt whose thread is stuck in a step** (spec 00, a halt by the
  deadline): nothing answers the Wi-Fi button's request, and it fails.

Nothing here holds money. A restart from setup is a reset, which the node
must already survive (spec 00).

## Constraints

- ESP-IDF's station takes an SSID of up to 32 bytes and a password of up to
  64 (Evidence).
- NVS keys and namespaces are at most 15 characters (Evidence).
- The UI's thread has a 16 KiB stack in internal RAM (spec 01). The setup
  model, its scan result and the keyboard's field live on the heap, in PSRAM,
  as all Rust allocations do. Drawing them must fit the stack.
- A scan result holds at most 20 access points: the first 20 records the
  driver gives, read onto the heap, not onto the main task's stack. ESP-IDF
  states no order for the records, though they came strongest first on this
  board (Evidence). A strong network can therefore be among those dropped,
  and Other network still reaches it. The console logs how many records there
  were.
- The main task's stack is 16 KiB of internal RAM (Evidence). A scan runs on
  it, and the UI's thread sorts the scan's answer. Neither uses std's stable
  sort, which takes 4 KiB of stack as the firmware builds std, and
  `clippy.toml` refuses it in this repo's crates. After each scan the console
  logs the least free stack the main task has had since boot.
- A thread whose stack is in PSRAM must not write NVS (spec 00, Constraints).
- Each call to the C6 waits at most 5 s for its answer. A scan therefore
  fails past about 5 s and holds main at most about 15 s, or 20 s while the
  link is down (Evidence, inferred).
- The offline probe is one such call on main, so it can hold the UI's
  requests for 5 s once a minute.

## Evidence

- ESP-IDF's wrong-password table lists `4WAY_HANDSHAKE_TIMEOUT` (15),
  `NO_AP_FOUND` (201) "setting password when STA connecting to an
  unencrypted AP" or not setting one for an encrypted one, and
  `HANDSHAKE_TIMEOUT` (204); its low-RSSI table also lists 204. Its reason
  table: 201 "when the station fails to scan the target AP"; 202 "the
  authentication fails, but not because of a timeout", the code for an AP
  rejecting authentication (Auth Phase, s2.4); 15 "in ESP ... is replaced
  with `WIFI_REASON_HANDSHAKE_TIMEOUT`"; 210, 211 and 212 for an AP found
  whose security, auth threshold or RSSI does not fit. Checked 2026-12-02:
  ESP-IDF v5.5.2 `docs/en/api-guides/wifi.rst` (Wi-Fi Reason Code; Wi-Fi
  Reason code related to wrong password; related to low RSSI; Wi-Fi
  Station Connecting), `components/esp_wifi/include/esp_wifi_types_generic.h`
  (`wifi_err_reason_t`).
- On this board a 5 GHz-only network fails with 201, and about one boot in
  ten fails to associate with 202 with correct credentials, the next boot
  joining. Checked 2026-11-14 and 2026-11-27: spec 00, Evidence.
- `esp_wifi_scan_start` returns `ESP_ERR_WIFI_STATE` "WiFi still
  connecting when invoke esp_wifi_scan_start". Checked 2026-12-02: ESP-IDF
  v5.5.2 `components/esp_wifi/include/esp_wifi.h:522`.
- esp_hosted 1.4.7's host forwards `esp_wifi_scan_start` as a synchronous
  RPC, blocking or not as asked, and `esp_wifi_scan_get_ap_records`; each
  synchronous RPC waits 5 s for its answer (`DEFAULT_RPC_RSP_TIMEOUT`). It
  forwards the init configuration's `nvs_enable` and
  `esp_wifi_set_storage` to the C6. Checked 2026-12-02: esp_hosted 1.4.7
  `host/drivers/rpc/wrap/rpc_wrap.c` (`rpc_wifi_scan_start`,
  `rpc_wifi_scan_get_ap_records`, `rpc_wifi_set_storage`),
  `host/drivers/rpc/core/rpc_req.c:176`,
  `host/drivers/rpc/slaveif/rpc_slave_if.h:48`.
- Each call esp_hosted 1.4.7's host makes to the C6 waits at most 5 s for
  its answer: `RPC_DEFAULT_REQ` sets every request's `rsp_timeout_sec` to
  `DEFAULT_RPC_RSP_TIMEOUT`, 5, `rpc_wifi_scan_start` keeps it, and
  `wait_for_sync_response` waits that long on the answer's semaphore.
  Inferred from that: a blocking scan that takes the C6 more than about 5 s
  fails, where the board's took 2.5 to 2.9 s. The firmware's scan (a start, a
  count and a read, three such calls) holds main at most about 15 s, or 20 s
  with the disconnect before a scan while the link is down. At boot, setup
  turns the 480 s deadline off before it scans, so this bound is what keeps a
  C6 that stops answering from holding the boot there. Checked 2026-12-02:
  esp_hosted 1.4.7
  `host/drivers/rpc/slaveif/rpc_slave_if.h:48`,
  `host/drivers/rpc/wrap/rpc_wrap.c:52` and `:58` (`RPC_DEFAULT_REQ`),
  `:1411` (`rpc_wifi_scan_start`), `:1440` and `:1473`,
  `host/drivers/rpc/core/rpc_core.c:758` and `:782`
  (`wait_for_sync_response`).
- On this board a blocking scan through ESP-Hosted with esp-idf-svc's
  default configuration works, before the station connects and once it
  has an address. Five scans over two boots: 4 or 5 access points each,
  none hidden (the default hides them), returned strongest first every
  time; 2.52 to 2.53 s each before the connect, 2.92 s once joined. The
  first scan of each boot ended 9.50 and 9.72 s after the boot began, by
  the console's clock, and the bootloader loaded the app 2.66 s after each
  reset. The main task's stack never had less than 3,048 B
  of the 8,704 B it then had free through the boot with the scans, whose records
  esp-idf-svc's `scan` keeps on the heap. The first boot's connect, right
  after two scans, failed with 202 and the restart joined; one case, not a
  pattern. Checked 2026-12-02: a
  probe build of the node image, logging each scan's count, duration,
  order and the stack's high-water mark, not committed.
- ESP-IDF's active scan dwells 120 ms per channel by default, about 1.6 s
  over 13 channels (computed; 2.5 s measured on this board, above).
  Checked 2026-12-02: ESP-IDF v5.5.2 `esp_wifi_types_generic.h`
  (`WIFI_ACTIVE_SCAN_MAX_DEFAULT_TIME`), `docs/en/api-guides/wifi.rst`
  (Scan Configuration).
- The Wi-Fi driver stores its configuration in flash unless told otherwise
  (`WIFI_STORAGE_FLASH` by default), and esp-idf-svc 0.53.0 initialises it
  with `nvs_enable` set exactly when `EspWifi::new` is given an NVS
  partition, as the firmware gave it until 2026-12-02. That the C6's slave
  firmware then wrote the station's password to the C6's flash is
  inferred: the slave's source and version are not known. Checked
  2026-12-02: ESP-IDF v5.5.2 `components/esp_wifi/include/esp_wifi.h`
  (`esp_wifi_set_storage`); esp-idf-svc 0.53.0 `src/wifi.rs:472` and
  `:546`.
- esp-idf-svc 0.53.0's `get_scan_result_n` returns up to N access points and
  the count the driver found, and drops any whose SSID is not UTF-8; its
  default scan configuration hides hidden networks. A `ClientConfiguration`
  sets the threshold auth mode from its `auth_method`, WPA2-Personal by
  default, and PMF `capable`, which ESP-IDF deprecates: "Device will always
  connect in PMF mode if other device also advertises PMF capability".
  Checked 2026-12-02: esp-idf-svc 0.53.0 `src/wifi.rs` (`ScanConfig`,
  `get_scan_result_n`, `TryFrom<&ClientConfiguration>`); embedded-svc 0.29.0
  `src/wifi.rs` (`AccessPointInfo`, `AuthMethod`); ESP-IDF v5.5.2
  `esp_wifi_types_generic.h` (`wifi_pmf_config_t`).
- ESP-IDF's scan threshold is "the weakest auth mode to accept", and with
  a password of 8 or more characters and no threshold set it defaults to
  WPA2, so "device won't connect to deprecated WEP/WPA networks". Neither
  `esp_wifi_scan_get_ap_records` nor the Wi-Fi guide states an order for a
  scan's records; the guide's sorting is `sort_method`'s, choosing which
  access point to connect to. Checked 2026-12-02: ESP-IDF v5.5.2
  `esp_wifi_types_generic.h:366` (`wifi_scan_threshold_t`),
  `components/esp_wifi/include/esp_wifi.h:610`, `docs/en/api-guides/wifi.rst`
  (Station Basic Configuration, `sort_method`).
- ESP-IDF's wpa_supplicant describes a WPA2 network key as "either the
  ASCII passphrase (8..63 characters) or the 32-octet PSK (64 hex
  characters)", and its DPP parser refuses others. The station's own check
  runs in the closed Wi-Fi library and is not seen. Printable ASCII is this
  spec's rule, the characters the keyboard has. Checked 2026-12-02: ESP-IDF
  v5.5.2 `components/wpa_supplicant/src/wps/wps.h:434`,
  `components/wpa_supplicant/src/common/dpp.c:3839` and `:3849`.
- The station's `wifi_sta_config_t.ssid` is 32 bytes with no length field,
  where the access point's has `ssid_len`, and esp-idf-svc 0.53.0 copies the
  SSID into a zeroed field with no terminator required; so the driver ends
  the SSID at the first NUL (inferred). esp-idf-svc takes the SSID as a
  `heapless::String`, UTF-8. Checked 2026-12-02: ESP-IDF v5.5.2
  `esp_wifi_types_generic.h:526` and `:552`; esp-idf-svc 0.53.0
  `src/wifi.rs:168` and `:200`.
- esp-idf-svc 0.53.0's `EspNvs::set_blob` erases the key before it writes
  the new value, as does `EspKeyValueStorage::set_raw`, whose own comment
  says a power-off between the two loses the key; the firmware calls
  `nvs_set_blob` and `nvs_commit` itself. Checked 2026-12-02: esp-idf-svc
  0.53.0 `src/nvs.rs:455` and `:999`.
- NVS keys and namespace names are at most 15 characters
  (`NVS_KEY_NAME_MAX_SIZE` 16 with the terminator); strings at most 4,000
  bytes. A power-off at any point loses at most "the new key-value pair if
  it was being written". Without NVS encryption, "anyone with physical
  access to the flash chip" can alter, erase or add pairs. Checked
  2026-12-02: ESP-IDF v5.5.2 `components/nvs_flash/include/nvs.h:61`,
  `docs/en/api-reference/storage/nvs_flash.rst`.
- The main task already writes the restart count to NVS before each restart,
  which the board recorded (spec 00, Evidence); main owns Wi-Fi. Checked
  2026-12-02: `platforms/esp32p4/src/main.rs`.
- `setup::scan`'s frame was 4,192 B while the scan sorted with
  `slice::sort_by_key`, whose 4,096 B scratch buffer std built with
  `optimize_for_size` puts on the stack; sorting by a cached key, the frame is
  176 B. With it, the deepest chain of direct calls from Rust's `main` was
  9,248 B; without it, 5,712 B, the chain through marking an updated image
  valid. `main_task`, `app_main` and C's `main` add 384 B. Calls through
  `dyn` or a function pointer, a log line's among them, and interrupts'
  register frames are not counted. ESP-IDF adds 512 B
  (`TASK_EXTRA_STACK_SIZE`) to `CONFIG_ESP_MAIN_TASK_STACK_SIZE`, so the main
  task had 8,704 B until 2026-12-23 and has 16,896 B since, about 10 KiB over
  that chain, for 8 KiB more of internal RAM, whose lowest free was
  181,636 B (spec 00, Evidence). The UI's thread sorted a scan's answer with
  the same stable sort, a 4,160 B frame in `Networks::from` on its 16 KiB
  stack; by a cached key, it is 112 B. Checked 2026-12-23: `objdump -d` of
  the node image before and after; `justfile`
  (`build_std`); std of the pinned nightly,
  `core/src/slice/sort/stable/mod.rs` and `alloc/src/slice.rs`
  (`sort_by_cached_key`); ESP-IDF v5.5.6
  `components/esp_system/include/esp_task.h`,
  `components/freertos/FreeRTOS-Kernel/include/freertos/task.h`
  (`uxTaskGetStackHighWaterMark`, in bytes).
- On the board, Wi-Fi opened twice from the running status screen scanned 7
  and then 3 access points with no reset, and the main task's stack had at
  least 9,140 B of its 16,896 B free since boot. Before the fix above, the
  same tap overflowed the stack in 2 tries of 2. Checked 2026-12-23: the
  board's console, with an image built on 7065b75.
- `just flash` writes the bootloader, the partition table and the app, the
  app at 0x10000; NVS sits at 0x9000, 0x6000 long, and the recipe passes no
  erase flag. Checked 2026-12-02: `justfile` (`espflash_flash`),
  `platforms/esp32p4/partitions.csv`.
- Setup on the board, from a board with nothing stored: the networks
  screen at 9.7 s; setup waited 13 minutes with no deadline; Join stored
  and restarted. A wrong password failed with 15 at 12.8 s, did not
  associate by 22 s, and setup opened with reason 15 and no restart. The
  right one joined at 12.2 s, and so did the boots after a reset and after
  `just flash`, each without setup: NVS survives `just flash`. Each scan
  reported 6 access points found but left the count passed to
  `esp_wifi_scan_get_ap_records` at 20, the records past the sixth empty,
  so through ESP-Hosted that call does not write back how many it gave
  (inferred). Checked 2026-12-02 with the node image at 755d034.
- Setup opened by hand on the board, with the node running and one peer
  connected: each Wi-Fi tap's scan took 2.9 s on the joined station and
  found 6, then 3, access points; Back returned to the status screen, and
  the node's next report, 60 s later, still had it running with its peer.
  Join on the same network stored, restarted, and the boot joined at
  12.0 s without setup. Checked 2026-12-02 with the node image at dd398b3;
  the halted screen's Wi-Fi button was not tried on the board.
- The board's factory C6 slave overwrites `ScanMethod::FastScan` back to
  `CompleteScan(Signal)` (`WIFI_ALL_CHANNEL_SCAN` /
  `WIFI_CONNECT_AP_BY_SIGNAL`), so setting `FastScan` on the P4 has no effect
  on the factory C6 firmware. Checked 2026-12-17: a temporary board probe on
  fd46f3f (not committed) setting `ScanMethod::FastScan` and reading back
  `wifi.get_configuration()` logged `scan_method=CompleteScan(Signal)`,
  matching `esp_hosted` 1.4.7 `slave/main/slave_control.c:935-936`.
- esp_hosted 1.4.7 forwards `esp_wifi_set_ps` and
  `esp_wifi_sta_get_ap_info` to the C6 as synchronous RPCs, so each crosses
  the SDIO link and waits at most 5 s for its answer (above). Checked
  2026-12-27: esp_hosted 1.4.7 `host/api/src/esp_hosted_api.c:298` and
  `:303`, `host/drivers/rpc/wrap/rpc_wrap.c:1537` and `:1555`,
  `slave/main/slave_control.c:348`. esp-idf-svc 0.53.0 wraps no power-save
  call in `src/wifi.rs`.

## Open Questions

- **The C6's copy:** whether the C6's flash holds the development network's
  password, and how to erase it. Settled by the slave firmware's source at
  its version, or by reading the C6's NVS.
- **Signal bars:** the RSSI at which each bar is drawn is a choice, not a
  measurement. Settled by scanning near and far from an access point.
- **Forgetting a network:** setup replaces the stored credentials but
  cannot erase them. Settled if a board is ever handed on.
