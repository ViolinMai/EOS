# EOS Automated Headless Test System

Every EOS feature and milestone MUST be verified by a real, automated, headless test — no manual clicking required and no unconditional fake `PASS:` prints.

## Quick Commands

```bash
# List all suites and test cases
python3 tools/eos.py test --list

# Fast host tier (~2s): cargo check (kernel + userspace) + fixtures + host servers + repo hygiene
make test-fast

# Individual QEMU headless suites (use --skip-build to reuse existing images)
make test-core
make test-media
make test-python
make test-gui

# Full suite (host + core + media + python + gui)
make test

# Machine-readable JSON output for agents
python3 tools/eos.py test --suite core,media,python --skip-build --json
```

## Architecture

| Path | Purpose |
| :--- | :--- |
| `tests/runner.py` | Master CLI runner (`--fast`, `--suite`, `--case`, `--skip-build`, `--json`, `--list`) |
| `tests/fixtures.py` | Deterministic golden assets (`color_bars_16x16.png`, `test_pangram.txt`, `tone_440hz.wav`, `test_clip.mp4`, `stream_sample.bin`, `01_math_matrix.py`, `expected_manifest.json`) |
| `tests/qmp.py` | Minimal stdlib QMP client + PPM image entropy & pixel-diff verifier |
| `tests/suites/host_unit.py` | Tier 1 host contract tests (no QEMU) |
| `tests/suites/qemu_runner.py` | Tier 2/3 isolated QEMU lifecycle with ephemeral ports & temp FAT32 share disk |
| `userspace/src/test_runner.rs` | In-guest test executor triggered by `test_plan.ini` or `--test-suite` |
| `tests/artifacts/` | Gitignored run output (`report.json`, `serial.log`, `gui_before.ppm`, `gui_after.ppm`) |

## Adding a Test for a New Milestone

1. For host/protocol logic: add a test case function inside `tests/suites/host_unit.py`.
2. For in-guest OS/media/Python behavior: add a real `run_case(...)` inside `userspace/src/test_runner.rs` asserting actual return values, byte/CRC32 integrity, or decoded output.
3. For compositor/UI interaction: add a QMP input + pixel-diff check in `tests/suites/qemu_runner.py`.
4. Register the case name in `SUITE_CATALOG` inside `tests/runner.py`.
