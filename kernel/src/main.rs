#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]
#![allow(dead_code, static_mut_refs)]

extern crate alloc;

pub mod audit;
pub mod config;
pub mod input;
pub mod profiler;
pub mod net;
mod arch;
mod drivers;
mod fs;
mod logger;
mod mm;
mod serial;
mod task;
mod writer;

use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use limine::request::{FramebufferRequest, HhdmRequest, MemmapRequest, ModulesRequest, MpRequest, StackSizeRequest};

pub static FORCE_SW_RENDER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
pub const EOS_VERSION: &str = env!("EOS_VERSION");
pub const EOS_GIT_COMMIT: &str = env!("EOS_GIT_COMMIT");
pub const EOS_BUILD_DATE: &str = env!("EOS_BUILD_DATE");

#[used]
#[unsafe(link_section = ".limine_requests")]
static HHDM_REQUEST: HhdmRequest = HhdmRequest::new();
#[used]
#[unsafe(link_section = ".limine_requests")]
static FRAMEBUFFER_REQUEST: FramebufferRequest = FramebufferRequest::new();
#[used]
#[unsafe(link_section = ".limine_requests")]
static MEMORY_MAP_REQUEST: MemmapRequest = MemmapRequest::new();
#[used]
#[unsafe(link_section = ".limine_requests")]
static MODULES_REQUEST: ModulesRequest = ModulesRequest::new();
#[used]
#[unsafe(link_section = ".limine_requests")]
static MP_REQUEST: MpRequest = MpRequest::new(0);
#[used]
#[unsafe(link_section = ".limine_requests")]
static STACK_SIZE_REQUEST: StackSizeRequest = StackSizeRequest::new(128 * 1024);

pub static CORES_ONLINE: AtomicU64 = AtomicU64::new(1);
pub static CORE_READY: [AtomicBool; 8] = [
    AtomicBool::new(true),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
];
pub static CORE_HEARTBEAT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static AP_BOOT_LATCH: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    serial::SERIAL1.init();
    serial::SERIAL2.init();
    crate::log_info!("KERNEL", "SERIAL CONSOLE INITIALIZED");

    arch::x86_64::smp::enable_sse();

    let hhdm_resp = HHDM_REQUEST.response().expect("HHDM failed");
    let hhdm_offset = hhdm_resp.offset;
    let mmap_resp = MEMORY_MAP_REQUEST.response().expect("MemMap failed");

    unsafe {
        mm::frame::BitmapFrameAllocator::init(mmap_resp.entries(), hhdm_offset);
        mm::paging::VirtualMemoryManager::init(hhdm_offset);
    }

    if let Some(fb_resp) = FRAMEBUFFER_REQUEST.response() {
        if let Some(fb) = fb_resp.framebuffers().first() {
            unsafe {
                let mut w = writer::FramebufferWriter::new(
                    fb.address() as *mut u8,
                    fb.width as usize,
                    fb.height as usize,
                    fb.pitch as usize,
                );
                let fb_bytes = (fb.pitch as usize).saturating_mul(fb.height as usize);
                if mm::paging::init_pat_wc_framebuffer(fb.address() as u64, fb_bytes) {
                    audit::emit_raw_json("HW_PAT_WC", "PAT_INIT", "PASS", "HW_PAT_WC:PASS:Framebuffer_Accelerated");
                }
                #[cfg(feature = "baremetal")]
                {
                    writer::init_direct_console(
                        fb.address() as *mut u8,
                        fb.width as usize,
                        fb.height as usize,
                        fb.pitch as usize,
                    );
                    writer::print_linux_status("BOOT", EOS_VERSION, true);
                    writer::print_linux_status("COMMIT", EOS_GIT_COMMIT, true);
                    writer::print_linux_status("FB", "Direct Linear Framebuffer Active", true);
                }
                #[cfg(not(feature = "baremetal"))]
                {
                    w.render_boot_splash(0);
                }
                *core::ptr::addr_of_mut!(writer::WRITER) = Some(w);
            }
            crate::log_info!("FRAMEBUFFER", "Initialized: {}x{} (Pitch: {})", fb.width, fb.height, fb.pitch);
        }
    }

    // Hardware-adaptive Kernel Heap placement (safe on both 4GB QEMU & 3.7GB bare-metal laptops)
    let mut heap_phys: u64 = 0x1000_0000;
    let mut heap_bytes = config::CONFIG.default_heap_size_mb * 1024 * 1024;
    let mut found_region = false;
    for &entry in mmap_resp.entries() {
        let raw_type: u64 = unsafe { core::ptr::read_unaligned(&entry.type_ as *const _ as *const u64) };
        if raw_type == 0 && entry.base >= 0x0100_0000 && entry.length as usize >= heap_bytes + (32 * 1024 * 1024) {
            heap_phys = (entry.base + 0x1F_FFFF) & !0x1F_FFFF;
            found_region = true;
            break;
        }
    }
    if !found_region {
        heap_bytes = 128 * 1024 * 1024;
        for &entry in mmap_resp.entries() {
            let raw_type: u64 = unsafe { core::ptr::read_unaligned(&entry.type_ as *const _ as *const u64) };
            if raw_type == 0 && entry.base >= 0x0100_0000 && entry.length as usize >= heap_bytes {
                heap_phys = (entry.base + 0x1F_FFFF) & !0x1F_FFFF;
                break;
            }
        }
    }
    mm::frame::reserve_physical_range(heap_phys, heap_bytes);
    unsafe {
        mm::heap::HEAP_ALLOCATOR.init(
            (heap_phys + hhdm_offset) as *mut u8,
            heap_bytes
        );
    }

    arch::x86_64::gdt::init_core(0);
    arch::x86_64::interrupts::init();
    arch::x86_64::apic::init_bsp_mmio();
    drivers::mouse::init();
    arch::x86_64::syscall::init();

    // تحديث النقطة الثانية لمؤشر الإقلاع
    unsafe {
        if !writer::is_live_debug_events() {
            if let Some(w) = (*core::ptr::addr_of_mut!(writer::WRITER)).as_mut() {
                w.render_boot_splash(1);
            }
        }
    }

    drivers::pci::init();
    drivers::virtio_gpu::init();
    drivers::hda::init();
    drivers::ac97::init();
    drivers::e1000::init();
    drivers::rtl8111::init();
    drivers::ath9k::init();
    net::init();

    #[cfg(feature = "baremetal")]
    writer::print_linux_status("MEM", "Kernel Heap & Paging Ready", true);

    #[cfg(not(feature = "baremetal"))]
    {
        drivers::ehci::init();
    }

    #[cfg(feature = "baremetal")]
    writer::print_linux_status("NVME", "Probing NVMe...", true);
    drivers::nvme::init();

    #[cfg(feature = "baremetal")]
    writer::print_linux_status("AHCI", "Probing Intel SATA AHCI...", true);
    drivers::ahci::init();

    #[cfg(feature = "baremetal")]
    writer::print_linux_status("ATA", "Probing ATA...", true);
    drivers::ata::init();
    fs::ext2::init(2);

    if let Some(mod_resp) = MODULES_REQUEST.response() {
        for module in mod_resp.modules() {
            unsafe { fs::tar::init(module.data().as_ptr(), module.data().len()); }
            break;
        }
    }

    config::CONFIG.load_from_disk();
    task::init();
    task::register_proc(0, 0, "eos_kernel", 0);
    task::register_proc(1, 0, "virtio_gpu", (2560 * 1440 * 4 * 2) as u64);
    task::register_proc(2, 0, "e1000_net", 256 * 1024);

    // تحديث النقطة الثالثة لمؤشر الإقلاع
    unsafe {
        if !writer::is_live_debug_events() {
            if let Some(w) = (*core::ptr::addr_of_mut!(writer::WRITER)).as_mut() {
                w.render_boot_splash(2);
            }
        }
    }

    if let Some(mp_resp) = MP_REQUEST.response() {
        let cpus = mp_resp.cpus();
        for cpu in cpus {
            if cpu.lapic_id != 0 {
                unsafe {
                    let cpu_ptr = *cpu as *const limine::mp::MpInfo as *mut u8;
                    let goto_addr_ptr = cpu_ptr.add(16) as *mut u64;
                    core::ptr::write_volatile(goto_addr_ptr, ap_startup_entry as *const () as u64);
                }
            }
        }
        AP_BOOT_LATCH.store(true, Ordering::SeqCst);
    }

    for _ in 0..200_000 {
        core::hint::spin_loop();
    }

    unsafe { core::arch::asm!("sti", options(nomem, nostack)); }

    audit::run_kernel_self_audit();

    #[cfg(feature = "baremetal")]
    writer::print_linux_status("SMP", "Waking CPU Cores & Launching Desktop...", true);
    crate::log_info!("DESKTOP", "Delegating Desktop & GUI to Userspace process 'user_app.elf'...");
    match task::request_elf_execution("user_app.elf", "") {
        Ok(core_id) => crate::log_info!("DESKTOP", "ELF task assigned to Core {}", core_id),
        Err(e) => crate::log_error!("DESKTOP", "FATAL: Could not dispatch user_app.elf: {}", e),
    }

    loop {
        net::poll();
        writer::tty_poll();

        while let Some(ev) = input::poll_event() {
            arch::x86_64::syscall::push_user_event(ev);
        }

        if let Some(cmd) = arch::x86_64::interrupts::take_pending_command() {
            arch::x86_64::interrupts::execute_command(&cmd);
            arch::x86_64::interrupts::print_prompt();
        }

        crate::arch::x86_64::pit::sleep_ms(2);
    }
}

extern "C" fn ap_startup_entry(info: &limine::mp::MpInfo) -> ! {
    while !AP_BOOT_LATCH.load(Ordering::Acquire) { core::hint::spin_loop(); }
    let core_id = info.lapic_id as usize;
    if core_id < 8 {
        arch::x86_64::smp::enable_sse();
        arch::x86_64::gdt::init_core(core_id);
        unsafe {
            crate::arch::x86_64::idt::InterruptDescriptorTable::load_raw(
                core::ptr::addr_of_mut!(crate::arch::x86_64::interrupts::IDT)
            );
        }
        arch::x86_64::apic::init_ap_timer();
        unsafe { core::arch::asm!("sti", options(nomem, nostack)); }
        arch::x86_64::syscall::init_core_syscall(core_id);
    }
    CORES_ONLINE.fetch_add(1, Ordering::SeqCst);
    if core_id < 8 {
        CORE_READY[core_id].store(true, Ordering::SeqCst);
    }
    crate::log_info!("SMP", "Core {} online and active.", core_id);

    loop {
        if core_id < 8 { CORE_HEARTBEAT[core_id].fetch_add(1, Ordering::Relaxed); }
        let did_work = task::core_poll_and_execute(core_id);
        if !did_work {
            unsafe { core::arch::asm!("sti; hlt", options(nomem, nostack)); }
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    unsafe { core::arch::asm!("cli", options(nomem, nostack)); }
    crate::serial_println!("\n[EOS_AUDIT] {{\"ts\":0,\"subsys\":\"KERNEL\",\"event\":\"PANIC\",\"status\":\"FATAL\",\"details\":\"Kernel panic triggered\"}}");
    crate::serial_println!("\n\x1b[31;1m[KERNEL PANIC]\x1b[0m {}", info);
    loop { core::hint::spin_loop(); }
}

pub mod splash_data;
