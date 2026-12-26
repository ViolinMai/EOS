#![allow(dead_code, unused_imports, static_mut_refs)]

mod syscall;
mod sdk;
mod framework;
pub mod png;
pub mod wifi;
pub mod net_manager;
pub mod shell;
pub mod ssh;
pub mod test_runner;
pub mod ffi_media;
pub mod ffi_python;
pub mod apps;

use std::fs;
use framework::*;
use rusttype::Font;

const SCREEN_W: usize = 2560;
const SCREEN_H: usize = 1440;

pub fn is_valid_truetype_font(data: &[u8]) -> bool {
    Font::try_from_bytes(data).is_some()
}

fn try_read_font(paths: &[&str]) -> Vec<u8> {
    for p in paths {
        if let Ok(data) = fs::read(p) {
            if !data.is_empty() && is_valid_truetype_font(&data) {
                println!("[FONT] Successfully loaded vector font from: {}", p);
                return data;
            }
        }
    }
    Vec::new()
}

fn main() {
    // Fast-path headless helpers (skip GUI font loading & network init)
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--echo-argv") {
        let joined = args[pos + 1..].join(" ");
        println!("{}", joined);
        unsafe {
            core::arch::asm!("syscall", in("rax") 231u64, in("rdi") 0u64, options(noreturn));
        }
    }
    if args.iter().any(|a| a == "--python-verify") {
        test_runner::run_cpython_verification();
        unsafe {
            core::arch::asm!("syscall", in("rax") 231u64, in("rdi") 0u64, options(noreturn));
        }
    }
    if let Some(pos) = args.iter().position(|a| a == "--script") {
        if let Some(script_path) = args.get(pos + 1) {
            if ffi_python::init_runtime() {
                match ffi_python::run_file(script_path) {
                    Ok(out) => {
                        if !out.trim().is_empty() { println!("{}", out.trim_end()); }
                    }
                    Err(e) => println!("[PYTHON WORKER ERR] {}", e),
                }
            }
            unsafe {
                core::arch::asm!("syscall", in("rax") 231u64, in("rdi") 0u64, options(noreturn));
            }
        }
    }

    println!("🚀 Launching EOS Desktop (Ring 3 Userspace)...");

    wifi::init_wifi();
    net_manager::init_net([10, 0, 2, 15], [10, 0, 2, 2]);
    net_manager::init_net_storage();
    ssh::init_sshd();
    shell::init_posix_shell();

    let font_paths = [
        "SFPRODISPLAYREGULAR.OTF",
        "/Initrd/SFPRODISPLAYREGULAR.OTF",
        "/EOS SHARE/fonts/SFPRODISPLAYREGULAR.OTF",
        "segoeui.ttf",
        "/Initrd/segoeui.ttf",
        "fonts/segoeui.ttf",
        "/fonts/segoeui.ttf",
        "/Initrd/fonts/segoeui.ttf",
        "/EOS SHARE/fonts/segoeui.ttf",
        "/EOS SHARE/segoeui.ttf",
    ];

    let mut font_bytes = try_read_font(&font_paths);

    if font_bytes.is_empty() {
        if let Ok(entries) = fs::read_dir(".") {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let lower = name.to_lowercase();
                if lower.ends_with(".ttf") || lower.ends_with(".otf") {
                    if let Ok(data) = fs::read(&name) {
                        if is_valid_truetype_font(&data) {
                            println!("[FONT] Auto-detected font: {}", name);
                            font_bytes = data;
                            break;
                        }
                    }
                }
            }
        }
    }

    if font_bytes.is_empty() {
        println!("[WARN] [FONT] No external font file found. Please ensure font files exist in EOS_SHARE/fonts.");
        sdk::agent::audit_log("FONT_LOAD:WARN:Fallback bitmap metrics active");
    } else {
        sdk::agent::audit_log("FONT_LOAD:PASS:TrueType vector font initialized");
    }
    framework::fonts::init_font_manager(&font_bytes);
    sdk::agent::audit_log("FONT_MGR:PASS:MultiFont_Active");

    // Adaptive UI Layout & 2D Fast-Path for 1366x768 / Software Framebuffer Laptops
    let disp_info = sdk::gpu::query_info();
    if disp_info.width <= 1600 || disp_info.height <= 900 {
        framework::theme::set_theme_scale(1.0);
    }
    if !disp_info.hw_scanout && framework::features::get_features().aero_blur {
        framework::features::toggle_aero_blur();
    }

    // إذا تم التشغيل بوسيط --app <Name> يعمل كعملية تطبيق معزولة مستقلة تماماً عن سطح المكتب
    if let Some(pos) = args.iter().position(|a| a == "--app") {
        if let Some(raw_name) = args.get(pos + 1) {
            let file_arg = args.iter().position(|a| a == "--file").and_then(|i| args.get(i + 1)).cloned();
            let dir_arg = args.iter().position(|a| a == "--dir").and_then(|i| args.get(i + 1)).cloned();
            run_isolated_client_app(&raw_name.replace('_', " "), file_arg.as_deref(), dir_arg.as_deref(), &font_bytes);
            return;
        }
    }

    // Headless automated test mode: activated by `--test-suite <csv>` or `/EOS SHARE/TEST_SUBJECT/test_plan.ini`
    let cli_plan = args.iter().position(|a| a == "--test-suite").and_then(|pos| {
        args.get(pos + 1).map(|csv| test_runner::TestPlan {
            mode: "headless_suite".into(),
            suites: csv.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect(),
            share_port: 8000,
            stream_port: 8001,
        })
    });
    if let Some(plan) = cli_plan.or_else(test_runner::TestPlan::load_from_disk) {
        if plan.mode == "headless_suite" {
            let (_passed, failed) = test_runner::run_plan(&plan, &font_bytes);
            if !plan.has_suite("gui") {
                let code = if failed == 0 { 0u64 } else { 1u64 };
                unsafe {
                    core::arch::asm!("syscall", in("rax") 231u64, in("rdi") code, options(noreturn));
                }
            }
        }
    }

    // عملية سطح المكتب الرئيسية (Compositor فقط — بدون تشغيل أي تطبيق تلقائياً مع الـ boot)
    let gpu_info = sdk::gpu::query_info();
    let fb_w = (gpu_info.width as usize).clamp(640, 2560);
    let fb_h = (gpu_info.height as usize).clamp(480, 1440);
    let mut app = FrameworkApp::new(&font_bytes, fb_w, fb_h);
    app.set_dock_handler(|_idx| {});
    sdk::agent::audit_log("DESKTOP_INIT:PASS:Userspace desktop ready and entering main event loop");

    app.run_loop();
}

fn run_isolated_client_app(app_name: &str, file_arg: Option<&str>, dir_arg: Option<&str>, font_bytes: &[u8]) {
    let _ = framework::theme::sync_theme_from_disk_if_changed();
    let gi = sdk::gpu::query_info();
    if gi.width <= 1600 || gi.height <= 900 {
        framework::theme::set_theme_scale(1.0);
    }
    let theme = get_theme();
    let max_w = (gi.width as i32 - 80).max(320);
    let max_h = (gi.height as i32 - 100).max(240);
    let mut w = theme.pt(680.0).clamp(320, max_w) as usize;
    let mut h = theme.pt(440.0).clamp(240, max_h) as usize;

    let win_id = syscall::sys_win_create(app_name, w as u32, h as u32);
    if win_id == 0 { return; }
    framework::portal::set_isolated_win_id(win_id);

    let mut widget: Box<dyn Widget> = match app_name {
        "Finder" => {
            if let Some(d) = dir_arg {
                Box::new(apps::FinderApp::with_dir(d))
            } else {
                Box::new(apps::FinderApp::new())
            }
        }
        "TextEdit" => {
            if let Some(p) = file_arg {
                Box::new(apps::TextEditApp::open_file(p.trim()))
            } else {
                Box::new(apps::TextEditApp::new())
            }
        }
        "Preview" => {
            let trimmed = file_arg.unwrap_or("").trim().to_string();
            let name = trimmed.rsplit('/').next().unwrap_or("Image").to_string();
            Box::new(apps::PreviewApp::new(name, trimmed))
        }
        "Terminal" => Box::new(apps::TerminalApp::new()),
        "Activity Monitor" => Box::new(apps::ActivityMonitorApp::new()),
        "Browser" => Box::new(apps::BrowserApp::new()),
        "Settings" => Box::new(apps::SettingsApp::new()),
        "Video" => {
            let mut vp = apps::VideoPlayerApp::new();
            if let Some(p) = file_arg {
                if !p.trim().is_empty() { vp.open_media_file(p.trim()); }
            }
            Box::new(vp)
        }
        "Test" => Box::new(apps::TestApp::new()),
        _ => Box::new(apps::FinderApp::new()),
    };
    widget.layout(0, 0, w as i32, h as i32);

    let font = if !font_bytes.is_empty() { Font::try_from_bytes(font_bytes) } else { None };
    let mut font_cache = std::collections::BTreeMap::new();
    let mut pixels = vec![0xFF0F172A; w * h];
    let mut dirty = true;
    let mut last_theme_sync = std::time::Instant::now();

    loop {
        while let Some(ev) = syscall::sys_win_poll_event(win_id) {
            match ev.kind {
                1 => { widget.handle_mouse(ev.a, ev.b, ev.c != 0); dirty = true; }
                2 => { widget.handle_scroll(ev.a, ev.b, ev.c); dirty = true; }
                3 => { widget.handle_key(ev.a as u8, ev.b as u8); dirty = true; }
                4 => { if let Some(ch) = char::from_u32(ev.a as u32) { widget.handle_char(ch); dirty = true; } }
                5 => {
                    let nw = (ev.a.max(160) as usize).min(2560);
                    let nh = (ev.b.max(120) as usize).min(1440);
                    if nw != w || nh != h {
                        w = nw; h = nh;
                        pixels.resize(w * h, 0xFF0F172A);
                        widget.layout(0, 0, w as i32, h as i32);
                        dirty = true;
                    }
                }
                9 => {
                    syscall::sys_win_destroy(win_id);
                    core::mem::forget(widget);
                    unsafe {
                        core::arch::asm!(
                            "syscall",
                            in("rax") 231u64,
                            in("rdi") 0u64,
                            options(noreturn)
                        );
                    }
                }
                _ => {}
            }
        }

        let mut active_media = false;
        if last_theme_sync.elapsed() >= std::time::Duration::from_millis(1500) {
            last_theme_sync = std::time::Instant::now();
            if framework::theme::sync_theme_from_disk_if_changed() {
                dirty = true;
            }
        }
        if let Some(test_app) = widget.as_any_mut().downcast_mut::<apps::TestApp>() {
            if test_app.tick_animation() { dirty = true; }
        } else if let Some(vid) = widget.as_any_mut().downcast_mut::<apps::VideoPlayerApp>() {
            active_media = vid.playing && vid.decoder.is_some();
            if vid.tick_frame() { dirty = true; }
        } else if let Some(term) = widget.as_any_mut().downcast_mut::<apps::TerminalApp>() {
            if term.tick_cursor() { dirty = true; }
        }

        if dirty {
            let mut canvas = Canvas::new(&mut pixels, w, h, font.as_ref(), &mut font_cache);
            widget.paint(&mut canvas);
            syscall::sys_win_commit(win_id, &pixels, w as u32, h as u32);
            dirty = false;
        }

        // Event-driven hardware-HLT blocking wait (zero polling overhead when idle)
        let wait_ms = if active_media {
            16
        } else if app_name == "Test" {
            if widget.as_any().downcast_ref::<apps::TestApp>().map(|t| t.anim_running).unwrap_or(false) { 100 } else { 1000 }
        } else if app_name == "Terminal" {
            500
        } else {
            1000
        };

        if let Some(ev) = syscall::sys_win_wait_event(win_id, wait_ms) {
            match ev.kind {
                1 => { widget.handle_mouse(ev.a, ev.b, ev.c != 0); dirty = true; }
                2 => { widget.handle_scroll(ev.a, ev.b, ev.c); dirty = true; }
                3 => { widget.handle_key(ev.a as u8, ev.b as u8); dirty = true; }
                4 => { if let Some(ch) = char::from_u32(ev.a as u32) { widget.handle_char(ch); dirty = true; } }
                5 => {
                    let nw = (ev.a.max(160) as usize).min(2560);
                    let nh = (ev.b.max(120) as usize).min(1440);
                    if nw != w || nh != h {
                        w = nw; h = nh;
                        pixels.resize(w * h, 0xFF0F172A);
                        widget.layout(0, 0, w as i32, h as i32);
                        dirty = true;
                    }
                }
                9 => {
                    syscall::sys_win_destroy(win_id);
                    core::mem::forget(widget);
                    unsafe {
                        core::arch::asm!("syscall", in("rax") 231u64, in("rdi") 0u64, options(noreturn));
                    }
                }
                _ => {}
            }
        }
    }
}
