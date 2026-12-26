# EOS Framework & Syscall-First Architecture

## 1. Upstream-First Propagation Rule
All UI primitives, rendering effects, input routing, media/networking clients, and hardware acceleration live exclusively inside:
- `userspace/src/framework/` (`Canvas`, `WindowFrame`, `controls.rs`, `theme.rs`, `features.rs`, `animator.rs`, `portal.rs`)
- `userspace/src/sdk.rs` (`sdk::window`, `sdk::gpu`, `sdk::media`, `sdk::agent`)

**Policy:**
- Applications in `userspace/src/apps/` **must never** re-implement rendering effects, image decoders, HTTP clients, or raw hardware syscalls.
- When a feature is upgraded in `framework/` or `sdk.rs`, **every application** (`Finder`, `Settings`, `Terminal`, `TextEdit`, `Browser`, `ActivityMonitor`, `Preview`, `VideoPlayer`, `Test`) automatically adopts the upgrade with zero per-app edits.

---

## 2. Beta -> Stable Feature Promotion Workflow
All experimental framework features are gated behind `userspace/src/framework/features.rs` (`FrameworkChannel::Beta` vs `FrameworkChannel::Stable`) and validated inside the **`Test`** reference application (`userspace/src/apps/test_app.rs`) and headless tests under `tests/`:

1. **Prototype in Upstream (`Beta`):** Implement the new feature in `framework/` behind a feature flag in `features.rs`.
2. **Verify in `Test` App & Headless Harness:** Open `Test` -> `4. Debug & Beta`, toggle the feature live, and run `python3 tools/eos.py test --suite gui` / relevant domain suite.
3. **Promote to `Stable`:** Once verified with zero regressions or `#GP` faults, enable the flag by default in `FrameworkChannel::Stable`. All apps inherit it immediately.

---

## 3. Unified Kernel Syscall Table (Canonical Source of Truth)
See `kernel/src/arch/x86_64/syscall.rs` (kernel handler) and `userspace/src/syscall.rs` (userspace wrapper). Key custom EOS syscalls:

| Syscall | Name | Purpose |
| :--- | :--- | :--- |
| `500–501` | `sys_spawn_elf` / `sys_wait_elf_output` | Spawn isolated Ring-3 ELF with argv & capture stdout |
| `502–505` | `sys_present`, `sys_poll_event`, `sys_present_rects`, `sys_wait_event` | Frame presentation, damage regions & blocking input wait |
| `506–508` | `sys_gpu_move_cursor`, `sys_gpu_submit_3d`, `sys_gpu_info` | VirtIO-GPU hardware cursor, VirGL 3D & display info |
| `509` | `sys_proc_list` | Live kernel process telemetry snapshot |
| `510` | `sys_media_decode_image` | Centralized kernel image decoder (PNG/JPEG) |
| `512–515` | `sys_net_tx`, `sys_net_rx`, `sys_net_mac`, `sys_wifi_ctrl` | Raw packet bridge & Wi-Fi control |
| `520` | `sys_agent_dispatch` | Audit markers (`cmd 3`), self-audit (`cmd 4`), synthetic input (`cmd 5`), heap query (`cmd 6`), `[EOS_TEST]` JSON emitter (`cmd 7`) |
| `530–538` | `sys_win_*` / `sys_comp_*` | Multi-process compositor surfaces, events & file portal |
| `540–542` | `sys_audio_*` | Intel HDA / AC'97 PCM output & volume control |
| `543` | `sys_tty_state` | Active virtual terminal (`1`=GUI, `2`=RootShell) |
| `545–548` | `sys_clipboard_*`, `sys_poll_crash`, `sys_kill_proc` | Cross-process clipboard, crash reporting, terminate PID |
| `550` | `sys_power` | Clean reboot (`1`) / ACPI shutdown (`2`) |

---

## 4. EOS Portal System (XDG-Style Service Bus)
Implemented in `userspace/src/framework/portal.rs`. Apps never talk directly to each other's internals; they request system capabilities through the Framework Portal Bus:
- **Exclusive Portals (`PortalAccess::Exclusive`):** Assigned to a single authoritative provider (e.g., `FilePicker` -> `Finder`, `Settings` -> `Settings`, `Screenshot` -> `EOS Shell`). Unauthorized provider hijacking is rejected.
- **Unlimited Portals (`PortalAccess::Unlimited`):** Open to any number of consumers/providers (e.g., `AudioOutput`, `Notifications`, `Clipboard`).

## 5. Hardware vs Software Render Toggle
Software rendering is preserved intact and never deleted. To switch modes, edit `kernel/src/config.rs`:
- `hw_accel_3d`: `true` (VirGL 3D) / `false` (2D/Software)
- `hw_cursor`: `true` (VirtIO Hardware Cursor) / `false` (Software Cursor)
