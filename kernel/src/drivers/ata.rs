use core::arch::asm;
use alloc::string::String;
use alloc::vec::Vec;
use crate::log_info;
use core::sync::atomic::{AtomicBool, Ordering};

pub struct AtaSpinlock { locked: AtomicBool }
impl AtaSpinlock {
    pub const fn new() -> Self { Self { locked: AtomicBool::new(false) } }
    pub fn lock(&self) { while self.locked.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { core::hint::spin_loop(); } }
    pub fn unlock(&self) { self.locked.store(false, Ordering::Release); }
}
pub static ATA_LOCK: AtaSpinlock = AtaSpinlock::new();

const ATA_PRIMARY_IO_BASE: u16 = 0x1F0;
const ATA_SECONDARY_IO_BASE: u16 = 0x170;
const ATA_REG_DATA: u16 = 0; const ATA_REG_SECTOR_CNT: u16 = 2; const ATA_REG_LBA_LO: u16 = 3;
const ATA_REG_LBA_MID: u16 = 4; const ATA_REG_LBA_HI: u16 = 5; const ATA_REG_DRIVE: u16 = 6;
const ATA_REG_STATUS: u16 = 7; const ATA_REG_COMMAND: u16 = 7;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MediaType { Video, Image, Executable, Text, Directory, Unknown }

#[derive(Clone, Debug)]
pub struct DiskFileInfo {
    pub name: String,
    pub size: u32,
    pub first_cluster: u32,
    pub dir_entry_lba: u32,
    pub dir_entry_offset: usize,
    pub media_type: MediaType,
    pub is_dir: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum FatType { Fat12, Fat16, Fat32 }

#[derive(Clone)]
pub struct FatLayout {
    pub fat_type: FatType,
    pub spc: u32,
    pub fat_start_lba: u32,
    pub fat_sectors: u32,
    pub data_start_lba: u32,
    pub root_dir_lba: u32,
    pub root_dir_sectors: u32,
    pub root_cluster: u32,
}

#[inline(always)]
pub fn is_fat_eof(fat_type: FatType, cluster: u32) -> bool {
    match fat_type {
        FatType::Fat12 => cluster >= 0x0FF8,
        FatType::Fat16 => cluster >= 0xFFF8,
        FatType::Fat32 => cluster >= 0x0FFF_FFF8,
    }
}

#[inline]
fn get_drive_io_base_and_head(drive: u8) -> (u16, u8) {
    match drive { 
        0 => (ATA_PRIMARY_IO_BASE, 0xE0), 
        1 => (ATA_PRIMARY_IO_BASE, 0xF0),
        2 => (ATA_SECONDARY_IO_BASE, 0xE0), 
        3 => (ATA_SECONDARY_IO_BASE, 0xF0), 
        _ => (ATA_PRIMARY_IO_BASE, 0xE0), 
    }
}

#[inline]
unsafe fn inb(port: u16) -> u8 { let val: u8; unsafe { asm!("in al, dx", in("dx") port, out("al") val, options(nomem, nostack, preserves_flags)); } val }
#[inline]
unsafe fn outb(port: u16, val: u8) { unsafe { asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags)); } }
#[inline]
unsafe fn insw(port: u16, buf: *mut u16, count: usize) { unsafe { asm!("rep insw", in("dx") port, inout("rdi") buf => _, inout("rcx") count => _, options(nomem, nostack)); } }
#[inline]
unsafe fn outsw(port: u16, buf: *const u16, count: usize) { unsafe { asm!("rep outsw", in("dx") port, inout("rsi") buf => _, inout("rcx") count => _, options(nomem, nostack)); } }

#[inline]
unsafe fn ata_io_wait(io_base: u16) {
    unsafe {
        let _ = inb(io_base + ATA_REG_STATUS);
        let _ = inb(io_base + ATA_REG_STATUS);
        let _ = inb(io_base + ATA_REG_STATUS);
        let _ = inb(io_base + ATA_REG_STATUS);
    }
}

fn poll_drive_ready(io_base: u16, expect_drq: bool) -> Result<(), &'static str> {
    for _ in 0..100_000 {
        let status = unsafe { inb(io_base + ATA_REG_STATUS) };
        if status == 0xFF { return Err("ATA Floating Bus"); }
        if (status & 0x80) == 0 {
            if (status & 0x21) != 0 { return Err("ATA Drive Fault"); }
            if expect_drq { if (status & 0x08) != 0 { return Ok(()); } }
            else if (status & 0x40) != 0 { return Ok(()); }
        }
    }
    Err("ATA Timeout")
}

pub fn read_sector_drive(drive: u8, lba: u32, buffer: &mut [u8; 512]) -> Result<(), &'static str> {
    ATA_LOCK.lock();
    let res = (|| -> Result<(), &'static str> {
        let (io_base, drive_head) = get_drive_io_base_and_head(drive);
        unsafe {
            outb(io_base + ATA_REG_DRIVE, drive_head | (((lba >> 24) & 0x0F) as u8));
            ata_io_wait(io_base); poll_drive_ready(io_base, false)?;
            outb(io_base + ATA_REG_SECTOR_CNT, 1);
            outb(io_base + ATA_REG_LBA_LO, (lba & 0xFF) as u8);
            outb(io_base + ATA_REG_LBA_MID, ((lba >> 8) & 0xFF) as u8);
            outb(io_base + ATA_REG_LBA_HI, ((lba >> 16) & 0xFF) as u8);
            outb(io_base + ATA_REG_COMMAND, 0x20);
            ata_io_wait(io_base); poll_drive_ready(io_base, true)?;
            insw(io_base + ATA_REG_DATA, buffer.as_mut_ptr() as *mut u16, 256);
        }
        Ok(())
    })();
    ATA_LOCK.unlock();
    res
}

pub fn write_sector_drive(drive: u8, lba: u32, buffer: &[u8; 512]) -> Result<(), &'static str> {
    ATA_LOCK.lock();
    let res = (|| -> Result<(), &'static str> {
        let (io_base, drive_head) = get_drive_io_base_and_head(drive);
        unsafe {
            outb(io_base + ATA_REG_DRIVE, drive_head | (((lba >> 24) & 0x0F) as u8));
            ata_io_wait(io_base); poll_drive_ready(io_base, false)?;
            outb(io_base + ATA_REG_SECTOR_CNT, 1);
            outb(io_base + ATA_REG_LBA_LO, (lba & 0xFF) as u8);
            outb(io_base + ATA_REG_LBA_MID, ((lba >> 8) & 0xFF) as u8);
            outb(io_base + ATA_REG_LBA_HI, ((lba >> 16) & 0xFF) as u8);
            outb(io_base + ATA_REG_COMMAND, 0x30);
            ata_io_wait(io_base); poll_drive_ready(io_base, true)?;
            let src_ptr = buffer.as_ptr() as *const u16;
            outsw(io_base + ATA_REG_DATA, src_ptr, 256);
            outb(io_base + ATA_REG_COMMAND, 0xE7);
            ata_io_wait(io_base); poll_drive_ready(io_base, false)?;
        }
        Ok(())
    })();
    ATA_LOCK.unlock();
    res
}

pub fn get_fat_layout(drive: u8) -> Result<FatLayout, &'static str> {
    let mut sector = [0u8; 512];
    read_sector_drive(drive, 0, &mut sector)?;
    let mut start_lba = 0u32;

    let is_direct_vbr = (sector[0] == 0xEB || sector[0] == 0xE9) && (
        &sector[54..59] == b"FAT12" || &sector[54..59] == b"FAT16" || &sector[82..87] == b"FAT32"
    );

    if !is_direct_vbr && sector[510] == 0x55 && sector[511] == 0xAA {
        let part_type = sector[446 + 4];
        if part_type != 0 && (sector[446] == 0x80 || sector[446] == 0x00) {
            let p_lba = u32::from_le_bytes([sector[446 + 8], sector[446 + 9], sector[446 + 10], sector[446 + 11]]);
            if p_lba > 0 && p_lba < 0x1000_0000 {
                start_lba = p_lba;
                read_sector_drive(drive, start_lba, &mut sector)?;
            }
        }
    }

    let spc = (sector[13] as u32).max(1);
    let reserved_sectors = u16::from_le_bytes([sector[14], sector[15]]) as u32;
    let num_fats = (sector[16] as u32).max(1);
    let root_entries = u16::from_le_bytes([sector[17], sector[18]]) as u32;
    let mut total_sectors = u16::from_le_bytes([sector[19], sector[20]]) as u32;
    if total_sectors == 0 { total_sectors = u32::from_le_bytes([sector[32], sector[33], sector[34], sector[35]]); }
    let fat_sz16 = u16::from_le_bytes([sector[22], sector[23]]) as u32;
    let fat_sz32 = u32::from_le_bytes([sector[36], sector[37], sector[38], sector[39]]);
    let is_fat32 = fat_sz16 == 0 || &sector[82..87] == b"FAT32";

    if is_fat32 {
        let real_fat_sz = if fat_sz32 != 0 { fat_sz32 } else { fat_sz16 };
        let root_cluster = u32::from_le_bytes([sector[44], sector[45], sector[46], sector[47]]).max(2);
        let fat_start_lba = start_lba + reserved_sectors;
        let data_start_lba = fat_start_lba + (num_fats * real_fat_sz);
        let root_lba = data_start_lba + (root_cluster - 2) * spc;
        Ok(FatLayout {
            fat_type: FatType::Fat32, spc, fat_start_lba, fat_sectors: real_fat_sz,
            data_start_lba, root_dir_lba: root_lba, root_dir_sectors: spc, root_cluster,
        })
    } else {
        let root_sectors = ((root_entries * 32) + 511) / 512;
        let fat_start_lba = start_lba + reserved_sectors;
        let root_lba = fat_start_lba + (num_fats * fat_sz16);
        let data_start_lba = root_lba + root_sectors;
        let data_sectors = total_sectors.saturating_sub(reserved_sectors + (num_fats * fat_sz16) + root_sectors);
        let t_c = data_sectors / spc;
        let f_type = if t_c < 4085 { FatType::Fat12 } else { FatType::Fat16 };
        Ok(FatLayout {
            fat_type: f_type, spc, fat_start_lba, fat_sectors: fat_sz16,
            data_start_lba, root_dir_lba: root_lba, root_dir_sectors: root_sectors, root_cluster: 0,
        })
    }
}

pub fn get_next_cluster(drive: u8, layout: &FatLayout, cluster: u32) -> Result<u32, &'static str> {
    let fat_offset = match layout.fat_type {
        FatType::Fat32 => cluster * 4,
        FatType::Fat16 => cluster * 2,
        FatType::Fat12 => return Err("FAT12 not supported"),
    };
    let fat_sector_lba = layout.fat_start_lba + (fat_offset / 512);
    let mut buf = [0u8; 512];
    read_sector_drive(drive, fat_sector_lba, &mut buf)?;
    let entry_offset = (fat_offset % 512) as usize;
    match layout.fat_type {
        FatType::Fat32 => {
            Ok(u32::from_le_bytes([buf[entry_offset], buf[entry_offset + 1], buf[entry_offset + 2], buf[entry_offset + 3]]) & 0x0FFF_FFFF)
        }
        FatType::Fat16 => {
            Ok(u16::from_le_bytes([buf[entry_offset], buf[entry_offset + 1]]) as u32)
        }
        _ => Err("Unsupported FAT"),
    }
}

pub fn scan_dir_cluster(drive: u8, cluster: u32) -> Result<Vec<DiskFileInfo>, &'static str> {
    let layout = get_fat_layout(drive)?;
    let mut files = Vec::new();
    let mut sector = [0u8; 512];
    let mut lfn_parts: Vec<(u8, String)> = Vec::new();

    let mut read_dir_sector = |start_lba: u32, s: u32| -> Result<bool, &'static str> {
        if read_sector_drive(drive, start_lba + s, &mut sector).is_err() { return Ok(false); }
        for entry_idx in 0..16 {
            let offset = entry_idx * 32;
            let first_byte = sector[offset];
            if first_byte == 0x00 { return Ok(false); }
            if first_byte == 0xE5 { lfn_parts.clear(); continue; }

            let attr = sector[offset + 11];
            if attr == 0x08 { lfn_parts.clear(); continue; }
            if attr == 0x0F {
                let seq = first_byte & 0x1F;
                let mut chars = Vec::new();
                let offsets = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
                for &o in &offsets {
                    let c = u16::from_le_bytes([sector[offset + o], sector[offset + o + 1]]);
                    if c == 0 || c == 0xFFFF { break; }
                    if let Some(ch) = char::from_u32(c as u32) { chars.push(ch); } else { chars.push('?'); }
                }
                let part_str: String = chars.into_iter().collect();
                lfn_parts.push((seq, part_str));
                continue;
            }

            let is_dir = (attr & 0x10) != 0;
            let mut name = String::new();

            if !lfn_parts.is_empty() {
                lfn_parts.sort_by(|a, b| a.0.cmp(&b.0));
                for (_, part) in &lfn_parts { name.push_str(part); }
                lfn_parts.clear();
            } else {
                let nt_res = sector[offset + 12];
                let mut base = String::new();
                for &b in &sector[offset..offset + 8] {
                    if b != b' ' {
                        base.push(if (nt_res & 0x08) != 0 { (b as char).to_ascii_lowercase() } else { b as char });
                    }
                }
                let mut ext = String::new();
                for &b in &sector[offset + 8..offset + 11] {
                    if b != b' ' {
                        ext.push(if (nt_res & 0x10) != 0 { (b as char).to_ascii_lowercase() } else { b as char });
                    }
                }
                name.push_str(&base);
                if !ext.is_empty() { name.push('.'); name.push_str(&ext); }
            }

            if name == "." || name == ".." { continue; }

            let first_cluster = if let FatType::Fat32 = layout.fat_type {
                ((u16::from_le_bytes([sector[offset + 20], sector[offset + 21]]) as u32) << 16)
                    | (u16::from_le_bytes([sector[offset + 26], sector[offset + 27]]) as u32)
            } else {
                u16::from_le_bytes([sector[offset + 26], sector[offset + 27]]) as u32
            };

            let size = u32::from_le_bytes([sector[offset + 28], sector[offset + 29], sector[offset + 30], sector[offset + 31]]);

            let mtype = if is_dir { MediaType::Directory } else {
                let l = name.to_ascii_lowercase();
                if l.ends_with(".elf") { MediaType::Executable }
                else if l.ends_with(".png") || l.ends_with(".jpg") || l.ends_with(".jpeg") { MediaType::Image }
                else if l.ends_with(".mkv") || l.ends_with(".mp4") { MediaType::Video }
                else { MediaType::Text }
            };

            files.push(DiskFileInfo {
                name, size, first_cluster,
                dir_entry_lba: start_lba + s, dir_entry_offset: offset, media_type: mtype, is_dir,
            });
        }
        Ok(true)
    };

    if cluster == 0 {
        let start_lba = layout.root_dir_lba;
        for s in 0..layout.root_dir_sectors {
            if !read_dir_sector(start_lba, s)? { break; }
        }
    } else {
        let mut current_cluster = cluster;
        while current_cluster >= 2 {
            let start_lba = layout.data_start_lba + (current_cluster - 2) * layout.spc;
            for s in 0..layout.spc {
                if !read_dir_sector(start_lba, s)? { return Ok(files); }
            }
            let next = get_next_cluster(drive, &layout, current_cluster)?;
            if is_fat_eof(layout.fat_type, next) {
                break;
            }
            current_cluster = next;
        }
    }
    Ok(files)
}

pub fn scan_shared_disk() -> Result<Vec<DiskFileInfo>, &'static str> {
    let layout = get_fat_layout(1)?;
    let start_cluster = if let FatType::Fat32 = layout.fat_type { layout.root_cluster } else { 0 };
    scan_dir_cluster(1, start_cluster)
}

pub fn read_entire_file(drive: u8, file_info: &DiskFileInfo) -> Result<Vec<u8>, &'static str> {
    if file_info.size as usize > 64 * 1024 * 1024 {
        crate::log_error!("FAT", "Refusing to buffer '{}' ({} bytes > 64MB kernel VFS cap)", file_info.name, file_info.size);
        return Err("File too large for kernel heap");
    }
    let layout = get_fat_layout(drive)?;
    let mut data = Vec::new();
    if data.try_reserve_exact(file_info.size as usize).is_err() {
        crate::log_error!("FAT", "Kernel heap OOM reserving {} bytes for '{}'", file_info.size, file_info.name);
        return Err("Kernel heap OOM");
    }
    let mut current_cluster = file_info.first_cluster;
    let mut remaining = file_info.size as usize;
    let mut sector_buf = [0u8; 512];

    while current_cluster >= 2 && remaining > 0 {
        let cluster_lba = layout.data_start_lba + (current_cluster - 2) * layout.spc;
        for s in 0..layout.spc {
            if remaining == 0 { break; }
            read_sector_drive(drive, cluster_lba + s, &mut sector_buf)?;
            let to_copy = core::cmp::min(remaining, 512);
            data.extend_from_slice(&sector_buf[..to_copy]);
            remaining -= to_copy;
        }
        if remaining == 0 { break; }
        let next = get_next_cluster(drive, &layout, current_cluster)?;
        if is_fat_eof(layout.fat_type, next) {
            break;
        }
        current_cluster = next;
    }

    if data.len() != file_info.size as usize {
        crate::log_error!("FAT", "Short read: expected {} bytes, got {} bytes", file_info.size, data.len());
        return Err("FAT short read");
    }

    Ok(data)
}

fn lfn_checksum(short_name: &[u8; 11]) -> u8 {
    let mut chk: u8 = 0;
    for &b in short_name {
        chk = ((chk & 1) << 7).wrapping_add(chk >> 1).wrapping_add(b);
    }
    chk
}

fn is_valid_sfn_char(b: u8) -> bool {
    matches!(b, b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'$' | b'~' | b'!' | b'#' | b'%' | b'&' | b'(' | b')' | b'@' | b'^' | b'`' | b'{' | b'}')
}

fn build_short_name(name: &str, existing: &[DiskFileInfo]) -> ([u8; 11], u8, bool) {
    // Check if name fits cleanly into a single 8.3 short entry (preserving lowercase via NTRes)
    let dot_count = name.bytes().filter(|&b| b == b'.').count();
    if dot_count <= 1 && !name.starts_with('.') && !name.ends_with('.') {
        let (base, ext) = match name.split_once('.') {
            Some((b, e)) => (b, e),
            None => (name, ""),
        };
        if !base.is_empty() && base.len() <= 8 && ext.len() <= 3 {
            let base_all_lower = base.bytes().all(|b| !b.is_ascii_uppercase());
            let base_all_upper = base.bytes().all(|b| !b.is_ascii_lowercase());
            let ext_all_lower = ext.is_empty() || ext.bytes().all(|b| !b.is_ascii_uppercase());
            let ext_all_upper = ext.is_empty() || ext.bytes().all(|b| !b.is_ascii_lowercase());
            let chars_ok = base.bytes().chain(ext.bytes()).all(|b| b.is_ascii() && is_valid_sfn_char(b.to_ascii_uppercase()));
            if chars_ok && (base_all_lower || base_all_upper) && (ext_all_lower || ext_all_upper) {
                let mut short = [b' '; 11];
                for (i, b) in base.bytes().enumerate() { short[i] = b.to_ascii_uppercase(); }
                for (i, b) in ext.bytes().enumerate() { short[8 + i] = b.to_ascii_uppercase(); }
                let mut nt_res = 0u8;
                if base_all_lower && base.bytes().any(|b| b.is_ascii_lowercase()) { nt_res |= 0x08; }
                if ext_all_lower && ext.bytes().any(|b| b.is_ascii_lowercase()) { nt_res |= 0x10; }
                return (short, nt_res, false);
            }
        }
    }

    // Synthesize unique 8.3 alias with LFN entries
    let (raw_base, raw_ext) = match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, e),
        _ => (name, ""),
    };
    let clean_base: Vec<u8> = raw_base.bytes()
        .map(|b| b.to_ascii_uppercase())
        .filter(|&b| b != b' ' && b != b'.')
        .map(|b| if is_valid_sfn_char(b) { b } else { b'_' })
        .collect();
    let clean_ext: Vec<u8> = raw_ext.bytes()
        .map(|b| b.to_ascii_uppercase())
        .filter(|&b| b != b' ' && b != b'.')
        .map(|b| if is_valid_sfn_char(b) { b } else { b'_' })
        .take(3)
        .collect();

    for n in 1u8..=99 {
        let mut short = [b' '; 11];
        for (i, &b) in clean_ext.iter().enumerate() {
            short[8 + i] = b;
        }
        let digits = if n < 10 { 1 } else { 2 };
        let prefix_max = 8 - 1 - digits;
        let prefix_len = clean_base.len().min(prefix_max);
        short[..prefix_len].copy_from_slice(&clean_base[..prefix_len]);
        short[prefix_len] = b'~';
        if n < 10 {
            short[prefix_len + 1] = b'0' + n;
        } else {
            short[prefix_len + 1] = b'0' + (n / 10);
            short[prefix_len + 2] = b'0' + (n % 10);
        }
        let candidate = {
            let mut s = String::new();
            for &b in &short[..8] { if b != b' ' { s.push(b as char); } }
            let mut e = String::new();
            for &b in &short[8..11] { if b != b' ' { e.push(b as char); } }
            if !e.is_empty() { s.push('.'); s.push_str(&e); }
            s
        };
        if !existing.iter().any(|f| f.name.eq_ignore_ascii_case(&candidate)) {
            return (short, 0, true);
        }
    }

    let mut fallback = [b' '; 11];
    fallback[..8].copy_from_slice(b"EOSFILE1");
    (fallback, 0, true)
}

fn build_dir_entry_records(name: &str, existing: &[DiskFileInfo]) -> Vec<[u8; 32]> {
    let (short, nt_res, needs_lfn) = build_short_name(name, existing);
    let mut records = Vec::new();
    if needs_lfn {
        let chk = lfn_checksum(&short);
        let utf16: Vec<u16> = name.encode_utf16().collect();
        let num_lfn = (utf16.len() + 12) / 13;
        let offsets = [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
        for seq in (1..=num_lfn).rev() {
            let mut ent = [0u8; 32];
            ent[0] = if seq == num_lfn { (seq as u8) | 0x40 } else { seq as u8 };
            ent[11] = 0x0F;
            ent[13] = chk;
            let start = (seq - 1) * 13;
            for (k, &off) in offsets.iter().enumerate() {
                let code = if start + k < utf16.len() {
                    utf16[start + k]
                } else if start + k == utf16.len() {
                    0x0000
                } else {
                    0xFFFF
                };
                ent[off..off + 2].copy_from_slice(&code.to_le_bytes());
            }
            records.push(ent);
        }
    }
    let mut short_ent = [0u8; 32];
    short_ent[0..11].copy_from_slice(&short);
    short_ent[11] = 0x20; // Archive / regular file
    short_ent[12] = nt_res;
    records.push(short_ent);
    records
}

fn create_dir_entry(
    drive: u8,
    layout: &FatLayout,
    parent_cluster: u32,
    name: &str,
    existing: &[DiskFileInfo],
) -> Result<DiskFileInfo, &'static str> {
    let records = build_dir_entry_records(name, existing);
    let needed = records.len();
    let mut sector = [0u8; 512];
    let mut run: Vec<(u32, usize, bool)> = Vec::with_capacity(needed); // (lba, offset, was_end)

    let eof_val = match layout.fat_type {
        FatType::Fat32 => 0x0FFF_FFFF,
        FatType::Fat16 => 0xFFFF,
        FatType::Fat12 => 0x0FFF,
    };

    let mut found = false;
    if parent_cluster == 0 {
        'root_scan: for s in 0..layout.root_dir_sectors {
            let lba = layout.root_dir_lba + s;
            read_sector_drive(drive, lba, &mut sector)?;
            for idx in 0..16 {
                let off = idx * 32;
                let fb = sector[off];
                if fb == 0x00 || fb == 0xE5 {
                    run.push((lba, off, fb == 0x00));
                    if run.len() == needed {
                        found = true;
                        break 'root_scan;
                    }
                } else {
                    run.clear();
                }
            }
        }
    } else {
        let mut curr = parent_cluster;
        let mut last = curr;
        'chain_scan: while curr >= 2 {
            let start_lba = layout.data_start_lba + (curr - 2) * layout.spc;
            for s in 0..layout.spc {
                let lba = start_lba + s;
                read_sector_drive(drive, lba, &mut sector)?;
                for idx in 0..16 {
                    let off = idx * 32;
                    let fb = sector[off];
                    if fb == 0x00 || fb == 0xE5 {
                        run.push((lba, off, fb == 0x00));
                        if run.len() == needed {
                            found = true;
                            break 'chain_scan;
                        }
                    } else {
                        run.clear();
                    }
                }
            }
            last = curr;
            let next = get_next_cluster(drive, layout, curr)?;
            if is_fat_eof(layout.fat_type, next) || next < 2 {
                break;
            }
            curr = next;
        }
        if !found {
            let new_c = allocate_free_cluster(drive, layout).ok_or("No free FAT cluster for directory")?;
            let _ = set_next_cluster(drive, layout, last, new_c);
            let _ = set_next_cluster(drive, layout, new_c, eof_val);
            let zero = [0u8; 512];
            let new_lba = layout.data_start_lba + (new_c - 2) * layout.spc;
            for s in 0..layout.spc {
                write_sector_drive(drive, new_lba + s, &zero)?;
            }
            for s in 0..layout.spc {
                let lba = new_lba + s;
                for idx in 0..16 {
                    run.push((lba, idx * 32, true));
                    if run.len() == needed {
                        found = true;
                        break;
                    }
                }
                if found { break; }
            }
        }
    }

    if !found || run.len() < needed {
        return Err("Directory full");
    }

    for (i, rec) in records.iter().enumerate() {
        let (lba, off, _) = run[i];
        read_sector_drive(drive, lba, &mut sector)?;
        sector[off..off + 32].copy_from_slice(rec);
        write_sector_drive(drive, lba, &sector)?;
    }

    let (short_lba, short_off, _) = run[needed - 1];
    Ok(DiskFileInfo {
        name: String::from(name),
        size: 0,
        first_cluster: 0,
        dir_entry_lba: short_lba,
        dir_entry_offset: short_off,
        media_type: MediaType::Text,
        is_dir: false,
    })
}

pub fn write_file_content(drive: u8, path: &str, content: &[u8]) -> Result<(), &'static str> {
    let clean = path.trim_matches('/');
    let layout = get_fat_layout(drive)?;
    let mut parent_cluster = if let FatType::Fat32 = layout.fat_type { layout.root_cluster } else { 0 };
    let parts: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() { return Err("Invalid path"); }

    for i in 0..parts.len().saturating_sub(1) {
        let entries = scan_dir_cluster(drive, parent_cluster)?;
        if let Some(dir) = entries.iter().find(|x| x.is_dir && x.name.eq_ignore_ascii_case(parts[i])) {
            parent_cluster = dir.first_cluster;
        } else {
            return Err("Parent directory not found");
        }
    }

    let target_name = *parts.last().ok_or("Invalid filename")?;
    let entries = scan_dir_cluster(drive, parent_cluster)?;
    let target = match entries.iter().find(|x| !x.is_dir && x.name.eq_ignore_ascii_case(target_name)).cloned() {
        Some(existing) => existing,
        None => create_dir_entry(drive, &layout, parent_cluster, target_name, &entries)?,
    };

    let mut remaining = content.len();
    let mut content_offset = 0;
    let mut current_cluster = target.first_cluster;
    let mut sector_buf = [0u8; 512];
    let _bytes_per_cluster = (layout.spc as usize) * 512;

    let eof_val = match layout.fat_type {
        FatType::Fat32 => 0x0FFF_FFFF,
        FatType::Fat16 => 0xFFFF,
        FatType::Fat12 => 0x0FFF,
    };

    if current_cluster < 2 {
        if let Some(free_c) = allocate_free_cluster(drive, &layout) {
            current_cluster = free_c;
            let _ = set_next_cluster(drive, &layout, current_cluster, eof_val);
            read_sector_drive(drive, target.dir_entry_lba, &mut sector_buf)?;
            sector_buf[target.dir_entry_offset + 20..target.dir_entry_offset + 22]
                .copy_from_slice(&((current_cluster >> 16) as u16).to_le_bytes());
            sector_buf[target.dir_entry_offset + 26..target.dir_entry_offset + 28]
                .copy_from_slice(&(current_cluster as u16).to_le_bytes());
            write_sector_drive(drive, target.dir_entry_lba, &sector_buf)?;
        }
    }

    while current_cluster >= 2 && !is_fat_eof(layout.fat_type, current_cluster) {
        let cluster_lba = layout.data_start_lba + (current_cluster - 2) * layout.spc;
        for sec in 0..layout.spc {
            sector_buf.fill(0);
            let sec_write = core::cmp::min(remaining, 512);
            if sec_write > 0 {
                sector_buf[..sec_write].copy_from_slice(&content[content_offset..content_offset + sec_write]);
                content_offset += sec_write;
                remaining -= sec_write;
            }
            write_sector_drive(drive, cluster_lba + sec, &sector_buf)?;
        }

        if remaining == 0 {
            let _ = set_next_cluster(drive, &layout, current_cluster, eof_val);
            break;
        }

        let mut next = get_next_cluster(drive, &layout, current_cluster)?;
        if is_fat_eof(layout.fat_type, next) || next < 2 {
            if let Some(new_c) = allocate_free_cluster(drive, &layout) {
                let _ = set_next_cluster(drive, &layout, current_cluster, new_c);
                let _ = set_next_cluster(drive, &layout, new_c, eof_val);
                next = new_c;
            } else {
                break;
            }
        }
        current_cluster = next;
    }

    read_sector_drive(drive, target.dir_entry_lba, &mut sector_buf)?;
    sector_buf[target.dir_entry_offset + 28..target.dir_entry_offset + 32]
        .copy_from_slice(&(content_offset as u32).to_le_bytes());
    write_sector_drive(drive, target.dir_entry_lba, &sector_buf)?;
    Ok(())
}

pub fn delete_file_path(drive: u8, path: &str) -> Result<(), &'static str> {
    let clean = path.trim_matches('/');
    let layout = get_fat_layout(drive)?;
    let mut curr_cluster = if let FatType::Fat32 = layout.fat_type { layout.root_cluster } else { 0 };
    let parts: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() { return Err("Invalid path"); }

    for i in 0..parts.len().saturating_sub(1) {
        let files = scan_dir_cluster(drive, curr_cluster)?;
        if let Some(dir) = files.iter().find(|x| x.is_dir && x.name.eq_ignore_ascii_case(parts[i])) {
            curr_cluster = dir.first_cluster;
        } else {
            return Err("Parent directory not found");
        }
    }

    let target_name = *parts.last().ok_or("Invalid filename")?;
    let files = scan_dir_cluster(drive, curr_cluster)?;
    let target = files.iter().find(|x| x.name.eq_ignore_ascii_case(target_name)).ok_or("File not found")?;

    let mut sector_buf = [0u8; 512];
    read_sector_drive(drive, target.dir_entry_lba, &mut sector_buf)?;
    sector_buf[target.dir_entry_offset] = 0xE5;
    write_sector_drive(drive, target.dir_entry_lba, &sector_buf)?;
    Ok(())
}

fn allocate_free_cluster(drive: u8, layout: &FatLayout) -> Option<u32> {
    let entries_per_sec = match layout.fat_type {
        FatType::Fat32 => 128u32,
        FatType::Fat16 => 256u32,
        FatType::Fat12 => return None,
    };
    let mut buf = [0u8; 512];
    let max_fat_secs = layout.fat_sectors.max(1);
    for sec in 0..max_fat_secs {
        if read_sector_drive(drive, layout.fat_start_lba + sec, &mut buf).is_err() {
            break;
        }
        for idx in 0..entries_per_sec {
            let cluster = sec * entries_per_sec + idx;
            if cluster < 3 { continue; }
            let off = (idx as usize) * match layout.fat_type { FatType::Fat32 => 4, _ => 2 };
            let val = match layout.fat_type {
                FatType::Fat32 => u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]) & 0x0FFF_FFFF,
                _ => u16::from_le_bytes([buf[off], buf[off + 1]]) as u32,
            };
            if val == 0 {
                return Some(cluster);
            }
        }
    }
    None
}

pub const STREAM_CACHE_MAX_BYTES: usize = 50 * 1024 * 1024; // 50 MB sliding read cache
pub const STREAM_CHUNK_SIZE: usize = 256 * 1024;            // 256 KB per cached chunk

pub struct FatStreamReader {
    pub drive: u8,
    pub layout: FatLayout,
    pub file_size: usize,
    pub cluster_chain: Vec<u32>,
    chunks: alloc::collections::BTreeMap<usize, Vec<u8>>,
    lru_order: alloc::collections::VecDeque<usize>,
    cached_bytes: usize,
}

impl FatStreamReader {
    pub fn open(drive: u8, fat_path: &str) -> Result<Self, &'static str> {
        let clean = fat_path.trim_matches('/');
        let layout = get_fat_layout(drive)?;
        let mut curr_cluster = if let FatType::Fat32 = layout.fat_type { layout.root_cluster } else { 0 };
        let parts: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() { return Err("Invalid path"); }

        for i in 0..parts.len().saturating_sub(1) {
            let files = scan_dir_cluster(drive, curr_cluster)?;
            if let Some(dir) = files.iter().find(|x| x.is_dir && x.name.eq_ignore_ascii_case(parts[i])) {
                curr_cluster = dir.first_cluster;
            } else {
                return Err("Path segment not found");
            }
        }

        let target_name = *parts.last().ok_or("Invalid path")?;
        let files = scan_dir_cluster(drive, curr_cluster)?;
        let target = files.iter().find(|x| !x.is_dir && x.name.eq_ignore_ascii_case(target_name)).ok_or("File not found")?;

        let cluster_bytes = (layout.spc as usize) * 512;
        let needed_clusters = ((target.size as usize) + cluster_bytes - 1) / cluster_bytes.max(1);
        let mut chain = Vec::with_capacity(needed_clusters.max(1));

        // Walk FAT cluster chain with single-sector FAT cache for fast open on large videos
        let mut c = target.first_cluster;
        let mut cached_fat_lba = u32::MAX;
        let mut fat_sec = [0u8; 512];

        while c >= 2 && !is_fat_eof(layout.fat_type, c) && chain.len() < needed_clusters + 4 {
            chain.push(c);
            let fat_offset = match layout.fat_type {
                FatType::Fat32 => c * 4,
                FatType::Fat16 => c * 2,
                FatType::Fat12 => break,
            };
            let fat_lba = layout.fat_start_lba + (fat_offset / 512);
            if fat_lba != cached_fat_lba {
                read_sector_drive(drive, fat_lba, &mut fat_sec)?;
                cached_fat_lba = fat_lba;
            }
            let off = (fat_offset % 512) as usize;
            c = match layout.fat_type {
                FatType::Fat32 => u32::from_le_bytes([fat_sec[off], fat_sec[off + 1], fat_sec[off + 2], fat_sec[off + 3]]) & 0x0FFF_FFFF,
                FatType::Fat16 => u16::from_le_bytes([fat_sec[off], fat_sec[off + 1]]) as u32,
                FatType::Fat12 => break,
            };
        }

        log_info!("FAT-STREAM", "Opened '{}' ({} MB, {} clusters) with 50MB streaming cache",
            target.name, target.size / (1024 * 1024), chain.len());

        Ok(Self {
            drive,
            layout,
            file_size: target.size as usize,
            cluster_chain: chain,
            chunks: alloc::collections::BTreeMap::new(),
            lru_order: alloc::collections::VecDeque::new(),
            cached_bytes: 0,
        })
    }

    fn read_disk_range(&self, offset: usize, dst: &mut [u8]) -> Result<usize, &'static str> {
        if offset >= self.file_size || dst.is_empty() { return Ok(0); }
        let cluster_bytes = (self.layout.spc as usize) * 512;
        let to_read = dst.len().min(self.file_size - offset);
        let mut copied = 0usize;
        let mut sec_buf = [0u8; 512];

        while copied < to_read {
            let pos = offset + copied;
            let c_idx = pos / cluster_bytes;
            if c_idx >= self.cluster_chain.len() { break; }
            let cluster = self.cluster_chain[c_idx];
            let in_cluster = pos % cluster_bytes;
            let sec_in_cluster = (in_cluster / 512) as u32;
            let sec_off = in_cluster % 512;
            let lba = self.layout.data_start_lba + (cluster - 2) * self.layout.spc + sec_in_cluster;

            read_sector_drive(self.drive, lba, &mut sec_buf)?;
            let take = (to_read - copied).min(512 - sec_off);
            dst[copied..copied + take].copy_from_slice(&sec_buf[sec_off..sec_off + take]);
            copied += take;
        }
        Ok(copied)
    }

    pub fn read_at(&mut self, offset: usize, out: &mut [u8]) -> Result<usize, &'static str> {
        if offset >= self.file_size || out.is_empty() { return Ok(0); }
        let to_read = out.len().min(self.file_size - offset);
        let mut copied = 0usize;

        while copied < to_read {
            let pos = offset + copied;
            let chunk_idx = pos / STREAM_CHUNK_SIZE;
            let in_chunk_off = pos % STREAM_CHUNK_SIZE;

            if !self.chunks.contains_key(&chunk_idx) {
                while self.cached_bytes + STREAM_CHUNK_SIZE > STREAM_CACHE_MAX_BYTES {
                    if let Some(old_idx) = self.lru_order.pop_front() {
                        if let Some(old_buf) = self.chunks.remove(&old_idx) {
                            self.cached_bytes = self.cached_bytes.saturating_sub(old_buf.len());
                        }
                    } else {
                        break;
                    }
                }
                let chunk_start = chunk_idx * STREAM_CHUNK_SIZE;
                let chunk_len = (self.file_size - chunk_start).min(STREAM_CHUNK_SIZE);
                let mut buf = alloc::vec![0u8; chunk_len];
                let got = self.read_disk_range(chunk_start, &mut buf)?;
                buf.truncate(got);
                self.cached_bytes += buf.len();
                self.chunks.insert(chunk_idx, buf);
                self.lru_order.push_back(chunk_idx);
            }

            if let Some(chunk) = self.chunks.get(&chunk_idx) {
                if in_chunk_off >= chunk.len() { break; }
                let take = (to_read - copied).min(chunk.len() - in_chunk_off);
                out[copied..copied + take].copy_from_slice(&chunk[in_chunk_off..in_chunk_off + take]);
                copied += take;
            } else {
                break;
            }
        }
        Ok(copied)
    }
}

pub struct SharedFatStreamInner {
    lock: AtomicBool,
    reader: core::cell::UnsafeCell<FatStreamReader>,
}

unsafe impl Send for SharedFatStreamInner {}
unsafe impl Sync for SharedFatStreamInner {}

#[derive(Clone)]
pub struct SharedFatStream {
    inner: alloc::sync::Arc<SharedFatStreamInner>,
    pub size: usize,
}

impl core::fmt::Debug for SharedFatStream {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "SharedFatStream(size={})", self.size)
    }
}

impl SharedFatStream {
    pub fn open(drive: u8, fat_path: &str) -> Result<Self, &'static str> {
        let r = FatStreamReader::open(drive, fat_path)?;
        let size = r.file_size;
        Ok(Self {
            inner: alloc::sync::Arc::new(SharedFatStreamInner {
                lock: AtomicBool::new(false),
                reader: core::cell::UnsafeCell::new(r),
            }),
            size,
        })
    }

    pub fn read_at(&self, offset: usize, out: &mut [u8]) -> Result<usize, &'static str> {
        while self.inner.lock.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            core::hint::spin_loop();
        }
        let res = unsafe { (*self.inner.reader.get()).read_at(offset, out) };
        self.inner.lock.store(false, Ordering::Release);
        res
    }
}

pub fn init() { log_info!("ATA", "IDE Channels Initialized with Dynamic Directory Traversal + 50MB Streaming."); }

pub fn set_next_cluster(drive: u8, layout: &FatLayout, cluster: u32, next_val: u32) -> Result<(), &'static str> {
    let fat_offset = match layout.fat_type {
        FatType::Fat32 => cluster * 4,
        FatType::Fat16 => cluster * 2,
        FatType::Fat12 => return Err("FAT12 not supported"),
    };
    let fat_sector_lba = layout.fat_start_lba + (fat_offset / 512);
    let mut buf = [0u8; 512];
    read_sector_drive(drive, fat_sector_lba, &mut buf)?;
    let entry_offset = (fat_offset % 512) as usize;
    match layout.fat_type {
        FatType::Fat32 => {
            let val_bytes = (next_val & 0x0FFF_FFFF).to_le_bytes();
            buf[entry_offset..entry_offset + 4].copy_from_slice(&val_bytes);
            write_sector_drive(drive, fat_sector_lba, &buf)?;
        }
        FatType::Fat16 => {
            let val_bytes = (next_val as u16).to_le_bytes();
            buf[entry_offset..entry_offset + 2].copy_from_slice(&val_bytes);
            write_sector_drive(drive, fat_sector_lba, &buf)?;
        }
        _ => return Err("Unsupported FAT"),
    }
    Ok(())
}
