# Security Policy

## Pre-mainnet status

Tender Firmware is under active development and currently targets **signet (mutinynet)** and **regtest** only. Do **not** load mainnet funds onto this firmware.

Development images do not enable ESP32-P4 secure boot or flash encryption eFuses; anyone with physical USB access can read plaintext NVS flash (including the seed and Wi-Fi credentials). Never burn eFuses on a board unless you own the signing keys and intend to lock it permanently.

## Reporting a vulnerability

Please do **not** open a public GitHub issue for security vulnerabilities.

Report security issues privately via GitHub Security Advisories on [`sats-accepted/tender-firmware`](https://github.com/sats-accepted/tender-firmware/security/advisories/new). Include:

- A clear description of the vulnerability and its impact (funds safety, key/secret exposure, signed-update bypass, or denial of service).
- Steps to reproduce, affected commit SHA, and hardware or host configuration.

We will acknowledge reports promptly and coordinate a fix before public disclosure.
