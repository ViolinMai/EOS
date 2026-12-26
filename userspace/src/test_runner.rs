use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use rusttype::Font;

use crate::framework::canvas::Canvas;
use crate::framework::perf_log::SmartLogger;
use crate::framework::theme::get_theme;
use crate::ffi_media::FfmpegDecoder;

#[derive(Clone, Debug)]
pub struct TestPlan {
    pub mode: String,
    pub suites: Vec<String>,
    pub share_port: u16,
    pub stream_port: u16,
}

impl TestPlan {
    pub fn has_suite(&self, name: &str) -> bool {
        self.suites.iter().any(|s| s == "all" || s == name)
    }

    pub fn load_from_disk() -> Option<Self> {
        let candidates = [
            "/EOS SHARE/TEST_SUBJECT/test_plan.ini",
            "EOS SHARE/TEST_SUBJECT/test_plan.ini",
        ];
        for p in &candidates {
            if let Ok(content) = fs::read_to_string(p) {
                let mut mode = String::new();
                let mut suites = Vec::new();
                let mut share_port: u16 = 8000;
                let mut stream_port: u16 = 8001;
                for raw in content.lines() {
                    let line = raw.trim();
                    if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                        continue;
                    }
                    if let Some((k, v)) = line.split_once('=') {
                        let key = k.trim().to_ascii_lowercase();
                        let val = v.trim();
                        match key.as_str() {
                            "mode" => mode = val.to_ascii_lowercase(),
                            "suites" => {
                                for s in val.split(',') {
                                    let clean = s.trim().to_ascii_lowercase();
                                    if !clean.is_empty() {
                                        suites.push(clean);
                                    }
                                }
                            }
                            "share_port" => {
                                if let Ok(n) = val.parse::<u16>() { share_port = n; }
                            }
                            "stream_port" => {
                                if let Ok(n) = val.parse::<u16>() { stream_port = n; }
                            }
                            _ => {}
                        }
                    }
                }
                if !mode.is_empty() {
                    if suites.is_empty() {
                        suites.push("core".into());
                    }
                    return Some(Self { mode, suites, share_port, stream_port });
                }
            }
        }
        None
    }
}

#[derive(Clone, Debug)]
struct TestResult {
    suite: &'static str,
    case: &'static str,
    passed: bool,
    duration_us: u64,
    detail: String,
    error: String,
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Standard IEEE 802.3 CRC32 matching Python's `zlib.crc32`.
pub fn compute_crc32_hex(data: &[u8]) -> String {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    format!("{:08x}", !crc)
}

fn read_test_subject_file(name: &str) -> Result<Vec<u8>, String> {
    let paths = [
        format!("/EOS SHARE/TEST_SUBJECT/{}", name),
        format!("EOS SHARE/TEST_SUBJECT/{}", name),
    ];
    for p in &paths {
        if let Ok(bytes) = fs::read(p) {
            return Ok(bytes);
        }
    }
    Err(format!("missing fixture: {}", name))
}

fn extract_json_string_value(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\"", key);
    let pos = json.find(&needle)?;
    let rest = &json[pos + needle.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    if !after.starts_with('"') {
        return None;
    }
    let val_rest = &after[1..];
    let end = val_rest.find('"')?;
    Some(val_rest[..end].to_string())
}

fn emit_result(res: &TestResult) {
    let status = if res.passed { "PASS" } else { "FAIL" };
    let json = format!(
        "{{\"suite\":\"{}\",\"case\":\"{}\",\"status\":\"{}\",\"duration_us\":{},\"detail\":\"{}\",\"error\":\"{}\"}}",
        json_escape(res.suite),
        json_escape(res.case),
        status,
        res.duration_us,
        json_escape(&res.detail),
        json_escape(&res.error),
    );
    crate::sdk::agent::emit_test_json(&json);
}

fn run_case<F>(suite: &'static str, case: &'static str, results: &mut Vec<TestResult>, f: F)
where
    F: FnOnce() -> Result<String, String>,
{
    let t0 = SmartLogger::read_tsc();
    let outcome = f();
    let elapsed_us = SmartLogger::cycles_to_us(SmartLogger::read_tsc().saturating_sub(t0));
    let res = match outcome {
        Ok(detail) => TestResult {
            suite,
            case,
            passed: true,
            duration_us: elapsed_us,
            detail,
            error: String::new(),
        },
        Err(error) => TestResult {
            suite,
            case,
            passed: false,
            duration_us: elapsed_us,
            detail: String::new(),
            error,
        },
    };
    emit_result(&res);
    results.push(res);
}

// ============================================================================
// Suite: core
// ============================================================================

fn run_core_suite(results: &mut Vec<TestResult>) {
    run_case("core", "vfs_test_subject_scan", results, || {
        let required = [
            "color_bars_16x16.png",
            "test_pangram.txt",
            "01_math_matrix.py",
            "expected_manifest.json",
        ];
        let mut found = 0usize;
        let mut total_bytes = 0usize;
        for name in &required {
            let bytes = read_test_subject_file(name)?;
            if bytes.is_empty() {
                return Err(format!("fixture '{}' is empty", name));
            }
            let _crc = compute_crc32_hex(&bytes);
            total_bytes += bytes.len();
            found += 1;
        }
        Ok(format!("verified {} required fixtures ({} bytes)", found, total_bytes))
    });

    run_case("core", "vfs_fat32_crud_roundtrip", results, || {
        let path = "/EOS SHARE/TEST_SUBJECT/_eos_crud_test.bin";
        let _ = fs::remove_file(path);

        let mut payload1 = Vec::with_capacity(4096);
        for i in 0..4096usize {
            payload1.push(((i * 37 + 13) & 0xFF) as u8);
        }
        let crc1 = compute_crc32_hex(&payload1);
        fs::write(path, &payload1).map_err(|e| format!("write1 failed: {}", e))?;

        let read1 = fs::read(path).map_err(|e| format!("read1 failed: {}", e))?;
        if read1.len() != payload1.len() {
            return Err(format!("read1 len mismatch: got {}, expected {}", read1.len(), payload1.len()));
        }
        let got_crc1 = compute_crc32_hex(&read1);
        if got_crc1 != crc1 {
            return Err(format!("read1 crc mismatch: got {}, expected {}", got_crc1, crc1));
        }

        let mut payload2 = Vec::with_capacity(2048);
        for i in 0..2048usize {
            payload2.push(((i * 91 + 7) & 0xFF) as u8);
        }
        let crc2 = compute_crc32_hex(&payload2);
        fs::write(path, &payload2).map_err(|e| format!("overwrite failed: {}", e))?;

        let read2 = fs::read(path).map_err(|e| format!("read2 failed: {}", e))?;
        if read2.len() != payload2.len() || compute_crc32_hex(&read2) != crc2 {
            return Err(format!("read2 mismatch: len={}", read2.len()));
        }

        fs::remove_file(path).map_err(|e| format!("unlink failed: {}", e))?;
        if fs::read(path).is_ok() {
            return Err("file still readable after remove_file".into());
        }
        Ok(format!("write/read/overwrite/unlink OK (crc1={}, crc2={})", crc1, crc2))
    });

    run_case("core", "vfs_tmp_ramfs_roundtrip", results, || {
        let path = "/tmp/_eos_ram_test.txt";
        let _ = fs::remove_file(path);
        let msg = b"EOS RAMFS Roundtrip 2026";
        fs::write(path, msg).map_err(|e| format!("tmp write failed: {}", e))?;
        let got = fs::read(path).map_err(|e| format!("tmp read failed: {}", e))?;
        if got.as_slice() != msg {
            return Err(format!("tmp content mismatch: {:?}", got));
        }
        fs::remove_file(path).map_err(|e| format!("tmp unlink failed: {}", e))?;
        if fs::read(path).is_ok() {
            return Err("tmp file still exists after unlink".into());
        }
        Ok("ramfs write/read/unlink verified".into())
    });

    run_case("core", "ipc_clipboard_utf8_arabic", results, || {
        let sample = "EOS Media السلام عليكم 2026";
        let written = crate::syscall::sys_clipboard_set(sample);
        if written != sample.len() {
            return Err(format!("clipboard set len mismatch: wrote {}, expected {}", written, sample.len()));
        }
        let got = crate::syscall::sys_clipboard_get();
        let _ = crate::syscall::sys_clipboard_set("");
        if got != sample {
            return Err(format!("clipboard mismatch: got '{}', expected '{}'", got, sample));
        }
        Ok(format!("UTF-8/Arabic clipboard round-trip OK ({} bytes)", sample.len()))
    });

    run_case("core", "ipc_spawn_argv_stdout", results, || {
        let cid = crate::syscall::sys_spawn_elf("user_app.elf", "eos_echo.elf --echo-argv alpha beta 42");
        if cid < 1 {
            return Err(format!("sys_spawn_elf failed with code {}", cid));
        }
        let out = crate::syscall::sys_wait_elf_output(cid as usize);
        if !out.contains("alpha beta 42") {
            return Err(format!("child stdout missing 'alpha beta 42' (got '{}')", out.trim()));
        }
        Ok(format!("child on core {} echoed expected argv", cid))
    });

    run_case("core", "proc_telemetry_list", results, || {
        let procs = crate::sdk::sys::query_processes();
        if procs.len() < 2 {
            return Err(format!("expected >= 2 processes, got {}", procs.len()));
        }
        if !procs.iter().any(|p| p.name.contains("eos_kernel")) {
            let names: Vec<String> = procs.iter().map(|p| p.name.clone()).collect();
            return Err(format!("eos_kernel not found in process list: {:?}", names));
        }
        Ok(format!("{} processes reported by Syscall 509", procs.len()))
    });
}

// ============================================================================
// Suite: media
// ============================================================================

fn run_media_suite(plan: &TestPlan, font_bytes: &[u8], results: &mut Vec<TestResult>) {
    run_case("media", "png_golden_matrix", results, || {
        let bytes = read_test_subject_file("color_bars_16x16.png")?;
        let (pixels, w, h) = crate::png::decode_png(&bytes)
            .map_err(|e| format!("decode_png failed: {}", e))?;
        if w != 16 || h != 16 || pixels.len() != 256 {
            return Err(format!("unexpected dimensions {}x{} ({} px)", w, h, pixels.len()));
        }
        let tl = pixels[0];
        let center = pixels[(h / 2) * w + (w / 2)];
        let br = pixels[w * h - 1];
        if tl != 0xFFFF_0000 || center != 0xFF00_FFFF || br != 0xFF1E_293B {
            return Err(format!(
                "pixel mismatch: tl=0x{:08X} center=0x{:08X} br=0x{:08X}",
                tl, center, br
            ));
        }
        Ok("16x16 ARGB golden bars exact match".into())
    });

    run_case("media", "font_metrics_and_arabic_rtl", results, || {
        let font = if !font_bytes.is_empty() {
            Font::try_from_bytes(font_bytes)
        } else {
            None
        };
        if font.is_none() {
            return Err("no valid TrueType font loaded".into());
        }
        let theme = get_theme();
        let mut scratch = vec![0u32; 640 * 120];
        let mut glyph_cache = BTreeMap::new();
        let (w_en, h_en, w_ar, h_ar, ink_pixels) = {
            let mut canvas = Canvas::new(&mut scratch, 640, 120, font.as_ref(), &mut glyph_cache);
            let en = "The quick brown fox jumps over the lazy dog.";
            let ar = "نظام إي أو إس للميديا";
            let (w_en, h_en) = canvas.measure_text(en, theme.font_body());
            let (w_ar, h_ar) = canvas.measure_text(ar, theme.font_body());
            canvas.draw_text(8, 8, en, 0xFFFF_FFFF, theme.font_body());
            canvas.draw_text(8, 48, ar, 0xFFFF_FFFF, theme.font_body());
            let ink = canvas.buffer.iter().filter(|&&p| p != 0).count();
            (w_en, h_en, w_ar, h_ar, ink)
        };
        if w_en == 0 || h_en == 0 || w_ar == 0 || h_ar == 0 {
            return Err(format!("zero text metrics: en={}x{} ar={}x{}", w_en, h_en, w_ar, h_ar));
        }
        if ink_pixels == 0 {
            return Err("no ink pixels rendered into scratch buffer".into());
        }
        Ok(format!("en={}x{} ar={}x{} ink_px={}", w_en, h_en, w_ar, h_ar, ink_pixels))
    });

    run_case("media", "audio_device_pcm_write", results, || {
        let active = crate::syscall::sys_audio_is_active();
        let silence = vec![0u8; 1024];
        let written = crate::syscall::sys_audio_write(&silence);
        Ok(format!("audio_active={} bytes_written={}", active, written))
    });

    run_case("media", "ffmpeg_decode_media", results, || {
        if !cfg!(eos_ffmpeg) {
            return Err("FFmpeg static library not linked (eos_ffmpeg cfg false)".into());
        }
        let mp4_path = "/EOS SHARE/TEST_SUBJECT/test_clip.mp4";
        let wav_path = "/EOS SHARE/TEST_SUBJECT/tone_440hz.wav";
        if Path::new(mp4_path).exists() || fs::metadata(mp4_path).is_ok() {
            let mut dec = FfmpegDecoder::open(mp4_path)
                .map_err(|e| format!("FfmpegDecoder::open(test_clip.mp4) failed: {}", e))?;
            if dec.meta.duration_ms <= 0 {
                return Err(format!("invalid duration_ms: {}", dec.meta.duration_ms));
            }
            if dec.meta.width != 64 || dec.meta.height != 64 {
                return Err(format!("expected 64x64 video, got {}x{}", dec.meta.width, dec.meta.height));
            }
            let mut frame = vec![0u32; 64 * 64];
            let pts = dec.next_frame(&mut frame, 64, 64)
                .map_err(|e| format!("next_frame failed: {}", e))?;
            if pts.is_none() {
                return Err("EOF before first video frame".into());
            }
            let first = frame[0];
            let has_variance = frame.iter().any(|&p| p != first);
            if !has_variance {
                return Err("decoded video frame is completely uniform".into());
            }
            Ok(format!("mp4 {}x{} codec={} dur={}ms first_pts={:?}", dec.meta.width, dec.meta.height, dec.meta.codec, dec.meta.duration_ms, pts))
        } else {
            let mut dec = FfmpegDecoder::open(wav_path)
                .map_err(|e| format!("FfmpegDecoder::open(tone_440hz.wav) failed: {}", e))?;
            let mut pcm = vec![0i16; 2048];
            let mut frame_dummy = vec![0u32; 16 * 16];
            let _ = dec.next_frame(&mut frame_dummy, 16, 16);
            let n = dec.pop_audio(&mut pcm);
            if n == 0 {
                return Err("wav decoded 0 PCM samples".into());
            }
            Ok(format!("wav fallback codec={} pcm_samples={}", dec.meta.codec, n))
        }
    });

    run_case("media", "net_share_live_fetch", results, || {
        let _ = crate::net_manager::mount_net_share("test_host", [10, 0, 2, 2], plan.share_port);
        let entries = crate::net_manager::list_net_share_entries("test_host", "TEST_SUBJECT")
            .map_err(|e| format!("list_net_share_entries failed: {}", e))?;
        if !entries.iter().any(|(name, is_dir, _)| !*is_dir && name == "test_pangram.txt") {
            return Err(format!("test_pangram.txt missing from share listing ({} entries)", entries.len()));
        }
        let remote = crate::net_manager::fetch_net_share_bytes("test_host", "TEST_SUBJECT/test_pangram.txt")
            .map_err(|e| format!("fetch_net_share_bytes failed: {}", e))?;
        let local = read_test_subject_file("test_pangram.txt")?;
        let rcrc = compute_crc32_hex(&remote);
        let lcrc = compute_crc32_hex(&local);
        if remote.len() != local.len() || rcrc != lcrc {
            return Err(format!("CRC/size mismatch: remote={}B/{} local={}B/{}", remote.len(), rcrc, local.len(), lcrc));
        }
        Ok(format!("net_share port {} matched CRC32 {} ({} bytes)", plan.share_port, rcrc, remote.len()))
    });

    run_case("media", "net_stream_range_206", results, || {
        let info = crate::net_manager::fetch_net_server_info_from([10, 0, 2, 2], plan.stream_port)
            .map_err(|e| format!("fetch_net_server_info_from failed: {}", e))?;
        if !info.contains("EOS-Stream/1.0") {
            return Err(format!("unexpected /api/info response: {}", info));
        }
        let catalog = crate::net_manager::fetch_net_catalog_lines_from([10, 0, 2, 2], plan.stream_port)
            .map_err(|e| format!("fetch_net_catalog_lines_from failed: {}", e))?;
        if catalog.is_empty() {
            return Err("stream catalog is empty".into());
        }
        let sample_id = catalog
            .iter()
            .find(|(_, _, _, name)| name == "stream_sample.bin")
            .map(|(id, _, _, _)| *id)
            .unwrap_or(catalog[0].0);

        let range_bytes = crate::net_manager::http_get_range(
            [10, 0, 2, 2],
            plan.stream_port,
            "10.0.2.2",
            &format!("/stream/{}", sample_id),
            Some((64, 191)),
        )
        .map_err(|e| format!("http_get_range failed: {}", e))?;
        if range_bytes.len() != 128 {
            return Err(format!("expected 128 range bytes, got {}", range_bytes.len()));
        }
        let got_crc = compute_crc32_hex(&range_bytes);

        let manifest_bytes = read_test_subject_file("expected_manifest.json")?;
        let manifest_txt = String::from_utf8_lossy(&manifest_bytes);
        let expected_crc = extract_json_string_value(&manifest_txt, "stream_sample_range_64_191_crc32")
            .ok_or_else(|| "missing stream_sample_range_64_191_crc32 in expected_manifest.json".to_string())?;
        if got_crc.to_ascii_lowercase() != expected_crc.to_ascii_lowercase() {
            return Err(format!("range CRC mismatch: got {}, expected {}", got_crc, expected_crc));
        }
        Ok(format!("range 64..191 on /stream/{} matched CRC32 {} (128 bytes)", sample_id, got_crc))
    });
}

// ============================================================================
// Suite: python
// ============================================================================

fn run_python_suite(results: &mut Vec<TestResult>) {
    let mut py_ready = false;

    run_case("python", "cpython_runtime_init", results, || {
        if !crate::ffi_python::is_available() {
            return Err("CPython static library not linked (eos_cpython cfg false)".into());
        }
        if !crate::ffi_python::init_runtime() {
            return Err("ffi_python::init_runtime() returned false".into());
        }
        py_ready = true;
        Ok("embedded CPython 3.12 initialized".into())
    });

    if !py_ready {
        for case in [
            "cpython_stdlib_exec",
            "cpython_eos_module_ipc",
            "cpython_golden_script",
            "cpython_error_isolation",
        ] {
            let res = TestResult {
                suite: "python",
                case,
                passed: false,
                duration_us: 0,
                detail: String::new(),
                error: "skipped because cpython_runtime_init failed".into(),
            };
            emit_result(&res);
            results.push(res);
        }
        return;
    }

    run_case("python", "cpython_stdlib_exec", results, || {
        let code = "import json, re, collections, itertools; nums = list(itertools.accumulate([1,2,3,4])); m = re.findall(r'\\d+', 'eos2026v2'); c = dict(collections.Counter('eos-media')); print(json.dumps({'nums': nums, 'digits': m, 'e': c['e']}, sort_keys=True))";
        let out = crate::ffi_python::run_code(code)?;
        let expected = "{\"digits\": [\"2026\", \"2\"], \"e\": 2, \"nums\": [1, 3, 6, 10]}";
        if out.trim() != expected {
            return Err(format!("unexpected output: '{}' (expected '{}')", out.trim(), expected));
        }
        Ok("json/re/collections/itertools stdlib verified".into())
    });

    run_case("python", "cpython_eos_module_ipc", results, || {
        let code = "import eos; eos.clipboard_set(\"py_bridge_ok\"); print(eos.clipboard_get())";
        let out = crate::ffi_python::run_code(code)?;
        let _ = crate::syscall::sys_clipboard_set("");
        if out.trim() != "py_bridge_ok" {
            return Err(format!("eos clipboard IPC mismatch: got '{}'", out.trim()));
        }
        Ok("eos.clipboard_set/get verified".into())
    });

    run_case("python", "cpython_golden_script", results, || {
        let paths = [
            "/EOS SHARE/TEST_SUBJECT/01_math_matrix.py",
            "EOS SHARE/TEST_SUBJECT/01_math_matrix.py",
        ];
        let mut last_err = String::from("01_math_matrix.py not found");
        for p in &paths {
            match crate::ffi_python::run_file(p) {
                Ok(out) => {
                    if out.contains("TRACE_10=285") {
                        return Ok("01_math_matrix.py produced TRACE_10=285".into());
                    }
                    return Err(format!("wrong output from {}: '{}'", p, out.trim()));
                }
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    });

    run_case("python", "cpython_error_isolation", results, || {
        match crate::ffi_python::run_code("def broken(:") {
            Ok(out) => return Err(format!("expected syntax error, got Ok('{}')", out.trim())),
            Err(_) => {}
        }
        let recovery = crate::ffi_python::run_code("print(1+1)")?;
        if recovery.trim() != "2" {
            return Err(format!("interpreter failed to recover: got '{}'", recovery.trim()));
        }
        Ok("syntax error caught and runtime recovered cleanly".into())
    });
}

fn export_results_json(results: &[TestResult], passed: usize, failed: usize) {
    let mut json = String::with_capacity(2048);
    json.push_str("{\n");
    json.push_str(&format!("  \"status\": \"{}\",\n", if failed == 0 { "PASS" } else { "FAIL" }));
    json.push_str(&format!("  \"passed\": {},\n", passed));
    json.push_str(&format!("  \"failed\": {},\n", failed));
    json.push_str("  \"cases\": [\n");
    for (i, r) in results.iter().enumerate() {
        let comma = if i + 1 < results.len() { "," } else { "" };
        json.push_str(&format!(
            "    {{\"suite\":\"{}\",\"case\":\"{}\",\"status\":\"{}\",\"duration_us\":{},\"detail\":\"{}\",\"error\":\"{}\"}}{}\n",
            json_escape(r.suite),
            json_escape(r.case),
            if r.passed { "PASS" } else { "FAIL" },
            r.duration_us,
            json_escape(&r.detail),
            json_escape(&r.error),
            comma
        ));
    }
    json.push_str("  ]\n}\n");

    let out_paths = [
        "/EOS SHARE/TEST_SUBJECT/eos_test_results.json",
        "EOS SHARE/TEST_SUBJECT/eos_test_results.json",
    ];
    for p in &out_paths {
        if fs::write(p, json.as_bytes()).is_ok() {
            break;
        }
    }
}

/// Runs all suites selected in `plan` and returns `(passed, failed)`.
pub fn run_plan(plan: &TestPlan, font_bytes: &[u8]) -> (usize, usize) {
    let mut results = Vec::new();
    if plan.has_suite("core") {
        run_core_suite(&mut results);
    }
    if plan.has_suite("media") {
        run_media_suite(plan, font_bytes, &mut results);
    }
    if plan.has_suite("python") {
        run_python_suite(&mut results);
    }

    let passed = results.iter().filter(|r| r.passed).count();
    let failed = results.iter().filter(|r| !r.passed).count();
    export_results_json(&results, passed, failed);

    let summary = format!(
        "{{\"suite\":\"all\",\"case\":\"__SUMMARY__\",\"status\":\"{}\",\"passed\":{},\"failed\":{}}}",
        if failed == 0 { "PASS" } else { "FAIL" },
        passed,
        failed
    );
    crate::sdk::agent::emit_test_json(&summary);
    (passed, failed)
}

/// Backwards-compatible fast helper for `--python-verify` CLI mode.
pub fn run_cpython_verification() {
    let mut results = Vec::new();
    run_python_suite(&mut results);
    let passed = results.iter().filter(|r| r.passed).count();
    let failed = results.iter().filter(|r| !r.passed).count();
    let summary = format!(
        "{{\"suite\":\"python\",\"case\":\"__SUMMARY__\",\"status\":\"{}\",\"passed\":{},\"failed\":{}}}",
        if failed == 0 { "PASS" } else { "FAIL" },
        passed,
        failed
    );
    crate::sdk::agent::emit_test_json(&summary);
}
