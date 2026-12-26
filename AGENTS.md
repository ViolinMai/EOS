# AGENTS.md — EOS Operating System Architecture & Engineering Guide

> This document is the durable, long-lived entry point for every engineer and AI agent working on **EOS**. Keep it focused on architecture, invariants, routing, and workflows — **do not** store transient task progress or volatile line numbers here (track roadmap state in [MILESTONES.md](MILESTONES.md)).

---

## 1. Mission & Non-Negotiable Rules

EOS is a **custom x86_64 monolithic Rust operating system** designed as a **Media-First System** — NOT a Windows or Linux clone. Every architectural decision optimizes for:
- Local & LAN media playback, HTTP Range streaming, chunked caching, and network file sharing.
- Fast, reliable **Python** (embedded CPython 3.12 + native `eos` bindings) and **Rust** scripting/automation.
- Rock-solid OS fundamentals (SMP, virtual memory, real storage/filesystems, clean IPC, headless observability).

**Non-negotiable engineering invariants:**
1. **Single-User Root Sovereignty:** The owner is always `root` (`uid=0`, `gid=0`). Never add `sudo`/`hero` permission walls.
2. **Upstream-First Framework Mandate:** Applications in `userspace/src/apps/` must stay thin. Any reusable UI widget, effect, rendering primitive, image/audio/video decoder wrapper, HTTP/Range/cache client, VFS helper, or portal belongs in `userspace/src/framework/` or `userspace/src/sdk.rs` so every app inherits upgrades automatically.
3. **Real Headless Verification Mandate:** Every new feature, bugfix, or milestone MUST be accompanied by a real automated test in `tests/` and/or `userspace/src/test_runner.rs` that asserts actual behavior (bytes, CRC32, decoded frames, IPC round-trips, QMP pixel diffs). **Unconditional or fake `PASS:` prints are strictly forbidden.**
4. **Clean Root & Boundary Discipline:** Keep root uncluttered. Put kernel code in `kernel/`, Ring-3 code in `userspace/`, host servers in `host/`, build/run tooling in `tools/`, automated tests in `tests/`, boot config in `boot/`, and architecture docs in `docs/`.
5. **Preserve Software Fallbacks:** Never delete the 2D software framebuffer fallback when iterating on VirtIO-GPU/VirGL acceleration.

---

## 2. Repository Map & Crate Boundaries

| Path | Role | Target / Runtime |
| :--- | :--- | :--- |
| `kernel/` | Self-contained Ring-0 monolithic kernel crate (`EOS`) | `x86_64-unknown-none`, `no_std`, Limine v10, `target-dir = "../target"` |
| `kernel/src/arch/x86_64/` | GDT, IDT, APIC, SMP, interrupts, keyboard, PIT, power, syscall ABI | Ring 0 |
| `kernel/src/mm/` | Physical frame allocator (`frame.rs`), paging & PAT/WC (`paging.rs`), kernel heap (`heap.rs`) | Ring 0 |
| `kernel/src/task/` | Cooperative/SMP per-core ELF runner, FDs, pipes, telemetry, external windows, crash reports | Ring 0 |
| `kernel/src/fs/` | VFS dispatcher (`mod.rs`), TarFS (`tar.rs`), EXT2 (`ext2.rs`), EXT4 extents (`ext4.rs`), ELF/dynamic loader (`elf.rs`), persistent settings (`settings_store.rs`) | Ring 0 |
| `kernel/src/drivers/` | PCI, VirtIO-GPU (2D/VirGL/cursor), E1000, RTL8111, ATH9K, ATA, AHCI, NVMe, AC'97, Intel HDA, EHCI, mouse, RTC, gamepad | Ring 0 |
| `kernel/src/net.rs` | Raw Ethernet RX/TX queue bridge between NIC drivers and userspace | Ring 0 |
| `kernel/src/audit.rs` | Kernel boot self-audit & real stress checks emitted as `[EOS_AUDIT]` / `[EOS_STRESS_JSON]` on COM1 | Ring 0 |
| `userspace/` | Self-contained Ring-3 crate (`user_app`) linking static FFmpeg & CPython 3.12 via `build.rs` | `x86_64-unknown-linux-musl` |
| `userspace/src/framework/` | Upstream GUI toolkit, compositor (`app.rs`), `Canvas`, Arabic RTL/BiDi shaping, multi-font manager, `Animator`, `Theme`, `Portal` bus, SVG/vector/icons | Ring 3 |
| `userspace/src/apps/` | Thin desktop apps (`finder`, `video_player`, `terminal`, `textedit`, `browser`, `settings`, `preview`, `activity_monitor`, `test_app`) | Ring 3 |
| `userspace/src/sdk.rs` | High-level syscall/service SDK (`window`, `gfx`, `agent`, `gpu`, `media`, `sys`, `audio`, `media_session`) | Ring 3 |
| `userspace/src/syscall.rs` | Low-level raw syscall wrappers matching `kernel/src/arch/x86_64/syscall.rs` | Ring 3 |
| `userspace/src/net_manager.rs` | Userspace TCP/IP, DHCP, ARP, DNS, HTTP/1.1 Range client, `/net/<host>` mount registry | Ring 3 |
| `userspace/src/ffi_media.*` | Static FFmpeg C bridge (`libavformat`/`libavcodec`/`libswscale`/`libswresample`) | Ring 3 |
| `userspace/src/ffi_python.*` | Static CPython 3.12 embedding + built-in `eos` C-extension module | Ring 3 |
| `userspace/src/test_runner.rs` | In-guest headless test executor activated by `test_plan.ini` or `--test-suite` | Ring 3 |
| `userspace/vendor/` | Cross-compiled external sources & static libs (`ffmpeg/`, `python/`, `zlib_musl/`) — **do not edit casually** | Host build inputs |
| `host/` | Host companion servers: `eos_stream_server.py` (HTTP Range 206), `net_share_server.py` (HTTP file share), `gamepad_bridge.py` | Python 3 (stdlib) |
| `tools/` | `eos.py` unified CLI, `run_qemu.py`, `build_iso.py`, `build_laptop.py`, `tools/vendor/*.sh` | Python 3 / Bash |
| `tests/` | Multi-tier headless automated test framework (`runner.py`, `fixtures.py`, `qmp.py`, `suites/`) | Python 3 (stdlib) |
| `boot/` | Limine bootloader configuration (`limine.conf`) | Bootloader |
| `docs/` | Long-lived architecture specs (e.g. `docs/architecture/FRAMEWORK_ARCHITECTURE.md`) | Docs |

`kernel/` and `userspace/` are **independent Cargo crates** (not a Cargo workspace) because they compile for different targets (`x86_64-unknown-none` vs `x86_64-unknown-linux-musl`).

---

## 3. Core Architecture (Stable Contracts)

### Boot & SMP Execution Model
- **Bootloader:** Limine v10 UEFI/Hybrid BIOS loads `EOS` kernel + `INITRD.TAR` module.
- **BSP (Core 0):** Initializes serial (COM1/COM2), SSE, PMM, paging + PAT Write-Combining framebuffer, kernel heap, GDT/IDT/APIC, PCI + drivers, VFS (ATA/EXT2/TarFS), runs `kernel/src/audit.rs`, wakes AP cores, spawns `user_app.elf`, then loops polling `net::poll()`, TTY, input, and kernel console commands.
- **AP Cores:** Execute isolated Ring-3 ELF tasks dispatched via `task::request_elf_execution()` (one desktop compositor process plus child app/worker processes).

### Single Binary, Multi-Process Dispatch
`user_app.elf` serves as both the desktop compositor and every isolated app/worker via `argv` dispatch in `userspace/src/main.rs`:
- *(no mode flags)*: Desktop Compositor (`FrameworkApp`), unless `/EOS SHARE/TEST_SUBJECT/test_plan.ini` sets `mode=headless_suite`.
- `--app <Name> [--file <p>] [--dir <d>]`: Isolated app window connected to the compositor via kernel surface syscalls `530..538`.
- `--script <path>` / `--python-verify`: Isolated headless CPython worker.
- `--echo-argv <args...>`: Minimal argv/stdout IPC helper.
- `--test-suite <csv>`: Run named in-guest test suites and emit `[EOS_TEST]` JSON records.

### Syscall ABI Contract
- **Canonical source of truth:** `kernel/src/arch/x86_64/syscall.rs` (kernel dispatch) and `userspace/src/syscall.rs` (userspace wrappers).
- **Linux-compatible POSIX range:** file I/O (`0..8`, `16`, `17`, `20..22`, `32`, `33`, `79`, `87`, `89`, `217`, `257`, `262`, `269`, `271`, `293`), memory (`9`, `11`, `12`, `25`), process/time/random (`24`, `35`, `60`, `61`, `63`, `96`, `102..110`, `158`, `186`, `202`, `204`, `218`, `228..231`, `318`).
- **Custom EOS `5xx` range:**
  - `500–501`: Isolated ELF spawn & stdout capture
  - `502–505`: Framebuffer present / damage rects / input poll & HLT wait
  - `506–508`: VirtIO-GPU hardware cursor, VirGL 3D submit, GPU info query
  - `509`: Process telemetry snapshot
  - `510`: Centralized kernel image decoder (PNG/JPEG)
  - `512–515`: Raw NIC TX/RX/MAC & Wi-Fi control
  - `520`: Agent dispatch (`cmd 3` `[EOS_AUDIT]`, `cmd 4` kernel self-audit, `cmd 5` synthetic input, `cmd 6` heap bytes, `cmd 7` raw `[EOS_TEST]` JSON)
  - `530–538`: Multi-process compositor window surfaces, events & file portal
  - `540–542`: Audio PCM write, volume & active query (Intel HDA / AC'97)
  - `543`: Active TTY state (`1`=GUI, `2`=RootShell)
  - `545–548`: Kernel clipboard, crash report pop, terminate PID
  - `550`: Clean reboot (`1`) / ACPI shutdown (`2`)

### VFS & Storage Mounts
Implemented in `kernel/src/fs/mod.rs`:
- `/Initrd` (TarFS from Limine module, holds `user_app.elf` & boot assets)
- `/EOS SHARE` (FAT32 disk `disk1`, shared data, fonts, Python stdlib, `TEST_SUBJECT`)
- `/r` / root FHS paths (EXT2/EXT4 `disk2`, persistent system root)
- `/tmp` (in-memory RAMFS)
- `/net/<mount>` (userspace HTTP-FS registry in `userspace/src/net_manager.rs`)
- `settings.img` (`disk3`, CRC-protected persistent settings store)

### Graphics, Media, Networking & Scripting
- **Graphics & Portal Bus:** `userspace/src/framework/` owns all widgets, RTL/Arabic shaping, damage tracking, themes, and the XDG-style `Portal` bus (`portal.rs`). See [docs/architecture/FRAMEWORK_ARCHITECTURE.md](docs/architecture/FRAMEWORK_ARCHITECTURE.md).
- **Media:** `ffi_media.rs` + `ffi_ffmpeg.c` wrap static FFmpeg; `sdk::audio` outputs 16-bit PCM to kernel AC'97/HDA.
- **Networking:** Kernel (`kernel/src/net.rs`) is a raw packet bridge; TCP/IP, DHCP, ARP, DNS, HTTP/1.1 Range, and SSH2 live in userspace (`net_manager.rs`, `ssh.rs`, `wifi.rs`).
- **Host Media Services:** `host/net_share_server.py` serves directory listings (`?eos_list=1`) and files with strict traversal containment; `host/eos_stream_server.py` serves read-only HTTP Range (`206`) media catalogs (`/api/info`, `/api/catalog`, `/stream/<id>`).
- **Scripting:** `ffi_python.rs` + `ffi_python.c` embed static CPython 3.12 with built-in module `eos`.

### Headless Telemetry Protocol
COM1 serial carries three machine-readable single-line JSON prefixes:
- `[EOS_AUDIT] {...}` — kernel boot & runtime checkpoints (`kernel/src/audit.rs`, syscall `520 cmd 3`).
- `[EOS_STRESS_JSON] {...}` — hardware-scaled kernel stress metrics.
- `[EOS_TEST] {...}` — real pass/fail test case records from `userspace/src/test_runner.rs` (syscall `520 cmd 7`).

---

## 4. Task Routing Matrix ("Where To Go For Any Request")

| Task / Domain | Start Here | Related Files / Checks |
| :--- | :--- | :--- |
| Add or modify a syscall | `kernel/src/arch/x86_64/syscall.rs` | Mirror wrapper in `userspace/src/syscall.rs` (+ `sdk.rs`); add `core` test |
| Scheduling, ELF loading, `fork`/`exec`/pipes | `kernel/src/task/mod.rs`, `kernel/src/fs/elf.rs` | `kernel/src/mm/paging.rs`, `make test-core` |
| Memory, paging, PAT/WC, heap | `kernel/src/mm/` | `kernel/src/audit.rs`, `make test-core` |
| Filesystem, VFS, EXT2/EXT4, FAT32 | `kernel/src/fs/`, `kernel/src/drivers/ata.rs` | `ahci.rs`, `nvme.rs`, `make test-core` |
| Hardware drivers (NIC, Audio, GPU, Input) | `kernel/src/drivers/` | `kernel/src/net.rs`, `kernel/src/config.rs` |
| Userspace TCP/IP, HTTP Range, DNS, `/net/` | `userspace/src/net_manager.rs` | `host/net_share_server.py`, `host/eos_stream_server.py`, `make test-media` |
| Media decode, A/V sync, subtitles, caching | `userspace/src/ffi_media.rs`, `ffi_ffmpeg.c`, `sdk.rs` | `userspace/src/apps/video_player.rs`, `make test-media` |
| UI widgets, themes, fonts, Arabic RTL, portals | `userspace/src/framework/` | Promote via `features.rs`; test in `apps/test_app.rs` & `make test-gui` |
| Desktop compositor, taskbar, shortcuts | `userspace/src/framework/app.rs`, `menu.rs` | `make test-gui` |
| Desktop app changes | `userspace/src/apps/<app>.rs` | Lift reusable logic up to `framework/` or `sdk.rs` |
| Embedded CPython / `eos` module | `userspace/src/ffi_python.c`, `ffi_python.rs` | `tools/vendor/build_cpython_musl.sh`, `make test-python` |
| Host streaming or share server | `host/eos_stream_server.py`, `host/net_share_server.py` | `make test-host` |
| QEMU / ISO / Bare-metal laptop packaging | `tools/run_qemu.py`, `tools/build_iso.py`, `tools/build_laptop.py` | `boot/limine.conf`, `tools/eos.py` |
| Automated tests & fixtures | `tests/runner.py`, `tests/suites/`, `userspace/src/test_runner.rs` | `tests/README.md` |

---

## 5. Standard Agent CLI Workflow

```bash
# Build both crates and package QEMU disk images
make build                        # or: python3 tools/eos.py build

# Fast feedback (~2s): cargo check (both crates) + host contracts + repo hygiene
make test-fast

# Targeted headless QEMU suites (add --skip-build to reuse current images)
python3 tools/eos.py test --suite core --skip-build --json
python3 tools/eos.py test --suite media --skip-build --json
python3 tools/eos.py test --suite python --skip-build --json
python3 tools/eos.py test --suite gui --skip-build --json

# Full end-to-end verification gate
make test
```

### Definition of Done for Any Agent Change
1. Changes live in the proper layer (upstream `framework/`/`sdk.rs` rather than app-local duplication).
2. `make build` succeeds cleanly.
3. Relevant headless test suite(s) pass with **real assertions** (plus `make test-fast` for hygiene & host checks).
4. If a milestone was completed or a new gap discovered, update [MILESTONES.md](MILESTONES.md).
5. No temporary dumps, `.bak` files, or leftover debug files left in the workspace.

---

## 6. Maintenance Policy
- **Update `AGENTS.md`** only when directory layout, crate boundaries, syscall ABI categories, boot/dispatch architecture, or mandatory workflows change.
- **Update `MILESTONES.md`** whenever milestones advance, priorities shift, or new real bugs/gaps are discovered.
- **Update `tests/` + `userspace/src/test_runner.rs`** on every feature, driver, protocol, or bugfix.
