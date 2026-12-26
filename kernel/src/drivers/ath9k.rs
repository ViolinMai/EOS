use alloc::vec::Vec;
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use crate::drivers::pci::{PCI_DEVICES, pci_enable_bus_mastering, pci_read_bar};
use crate::mm::frame::allocate_frame_safe;
use crate::mm::paging::{VMM, map_mmio_pages};

const ATHEROS_VENDOR: u16 = 0x168C;
const AR9285_DEVICE: u16 = 0x002B;

// AR9285 MAC / DMA / Host Interface Registers
const AR_CR: usize = 0x0008;
const AR_CR_RXE: u32 = 0x0000_0004;
const AR_CR_RXD: u32 = 0x0000_0020;

const AR_RXDP: usize = 0x000C;
const AR_CFG: usize = 0x0014;
const AR_IER: usize = 0x0024;
const AR_Q0_TXDP: usize = 0x0800;
const AR_Q_TXE: usize = 0x0840;
const AR_Q_TXD: usize = 0x0880;
const AR_D0_QCUMASK: usize = 0x1000;
const AR_D_GBL_IFS_SIFS: usize = 0x1030;
const AR_D_GBL_IFS_SLOT: usize = 0x1070;
const AR_D_GBL_IFS_EIFS: usize = 0x10B0;

// EEPROM & Host Reset Registers
const AR5416_EEPROM_OFFSET: usize = 0x2000;
const AR_RC: usize = 0x4000;
const AR_WA: usize = 0x4004;
const AR_SREV: usize = 0x4020;
const AR_EEPROM_STATUS_DATA: usize = 0x407C;
const AR_EEPROM_STATUS_DATA_VAL: u32 = 0x0000_FFFF;
const AR_EEPROM_STATUS_DATA_BUSY: u32 = 0x0001_0000;

// Real-Time Clock (RTC) Power & Reset Registers
const AR_RTC_RC: usize = 0x7000;
const AR_RTC_PLL_CONTROL: usize = 0x7014;
const AR_RTC_RESET: usize = 0x7040;
const AR_RTC_STATUS: usize = 0x7044;
const AR_RTC_STATUS_M: u32 = 0x0000_0003;
const AR_RTC_STATUS_ON: u32 = 0x0000_0002;
const AR_RTC_FORCE_WAKE: usize = 0x704C;

// PCU & Baseband PHY Registers
const AR_STA_ID0: usize = 0x8000;
const AR_STA_ID1: usize = 0x8004;
const AR_RX_FILTER: usize = 0x803C;
const AR_DIAG_SW: usize = 0x8048;
const AR_DEF_ANTENNA: usize = 0x8058;

const AR_PHY_BASE: usize = 0x9800;
const AR_PHY_MODE: usize = 0x9804;
const AR_PHY_ACTIVE: usize = 0x981C;
const AR_PHY_SYNTH_CONTROL: usize = 0x9874;
const AR_PHY_PLL_CTL: usize = 0x987C;
const AR_PHY_CCK_DETECT: usize = 0xA208;
const AR_PHY_MODE_2GHZ_DYN: u32 = 0x0000_0088;

// AR5416 / AR9285 Descriptor Status Bits
const AR_FRAME_LEN_MASK: u32 = 0x0000_0FFF;
const AR_RX_DONE: u32 = 0x0000_0001;
const AR_CRC_ERR: u32 = 0x0000_0004;
const AR_TX_DONE: u32 = 0x0000_0001;
const AR_TX_NO_ACK: u32 = 0x0001_0000;

const NUM_RX_DESC: usize = 32;
const NUM_TX_DESC: usize = 16;
const BUF_SIZE: usize = 2048;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct WifiHwDebug {
    pub active: u32,
    pub channel: u32,
    pub srev: u32,
    pub cr: u32,
    pub rxdp: u32,
    pub rx_filter: u32,
    pub diag_sw: u32,
    pub phy_active: u32,
    pub synth_ctrl: u32,
    pub rtc_status: u32,
    pub sta_id0: u32,
    pub tx_attempts: u32,
    pub tx_done_ok: u32,
    pub tx_timeouts: u32,
    pub rx_frames_ok: u32,
    pub rx_crc_errs: u32,
}

#[repr(C, align(16))]
#[derive(Copy, Clone, Default)]
pub struct Ar9285Desc {
    pub ds_link: u32,
    pub ds_data: u32,
    pub ds_ctl0: u32,
    pub ds_ctl1: u32,
    pub words: [u32; 20],
}

pub struct Ath9kWifi {
    pub mmio_base: u64,
    pub srev: u32,
    pub mac: [u8; 6],
    pub cur_channel: u8,
    pub rx_descs: *mut Ar9285Desc,
    pub tx_descs: *mut Ar9285Desc,
    pub rx_descs_phys: u64,
    pub tx_descs_phys: u64,
    pub rx_bufs: [*mut u8; NUM_RX_DESC],
    pub tx_bufs: [*mut u8; NUM_TX_DESC],
    pub rx_bufs_phys: [u64; NUM_RX_DESC],
    pub tx_bufs_phys: [u64; NUM_TX_DESC],
    pub rx_idx: usize,
    pub tx_idx: usize,
    pub tx_attempts: u32,
    pub tx_done_ok: u32,
    pub tx_timeouts: u32,
    pub rx_frames_ok: u32,
    pub rx_crc_errs: u32,
}

unsafe impl Send for Ath9kWifi {}
unsafe impl Sync for Ath9kWifi {}

static ATH9K_LOCK: AtomicBool = AtomicBool::new(false);
static CURRENT_CHANNEL: AtomicU8 = AtomicU8::new(1);
static mut ATH9K_DEV: Option<Ath9kWifi> = None;

#[inline]
fn lock_wifi() {
    while ATH9K_LOCK.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        core::hint::spin_loop();
    }
}

#[inline]
fn unlock_wifi() {
    ATH9K_LOCK.store(false, Ordering::Release);
}

unsafe fn mmio_read32(base: u64, off: usize) -> u32 {
    unsafe { read_volatile((base as usize + off) as *const u32) }
}

unsafe fn mmio_write32(base: u64, off: usize, val: u32) {
    unsafe { write_volatile((base as usize + off) as *mut u32, val); }
}

unsafe fn read_eeprom_word(base: u64, word_off: usize) -> Option<u16> {
    unsafe {
        let _ = mmio_read32(base, AR5416_EEPROM_OFFSET + (word_off << 2));
        for _ in 0..50_000 {
            let st = mmio_read32(base, AR_EEPROM_STATUS_DATA);
            if (st & AR_EEPROM_STATUS_DATA_BUSY) == 0 {
                return Some((st & AR_EEPROM_STATUS_DATA_VAL) as u16);
            }
            core::hint::spin_loop();
        }
        None
    }
}

impl Ath9kWifi {
    #[inline]
    unsafe fn read32(&self, off: usize) -> u32 {
        unsafe { mmio_read32(self.mmio_base, off) }
    }

    #[inline]
    unsafe fn write32(&self, off: usize, val: u32) {
        unsafe { mmio_write32(self.mmio_base, off, val); }
    }

    pub fn read_mac(&self) -> [u8; 6] {
        self.mac
    }

    pub fn set_channel(&mut self, ch: u8) -> bool {
        let ch = ch.clamp(1, 13);
        let freq: u32 = 2412 + ((ch as u32 - 1) * 5);
        unsafe {
            self.write32(AR_CR, AR_CR_RXD);
            self.write32(AR_PHY_ACTIVE, 0x0);
            for _ in 0..5_000 { core::hint::spin_loop(); }

            let chan_sel = (freq * 2) / 75;
            let chan_frac = (((freq * 2) % 75) * 0x2_0000) / 75;
            let synth_val = (1u32 << 29) | (1u32 << 28) | ((chan_sel & 0x1FF) << 17) | (chan_frac & 0x1_FFFF);
            self.write32(AR_PHY_SYNTH_CONTROL, synth_val);
            self.write32(AR_PHY_PLL_CTL, 0x0801_1450);

            self.write32(AR_PHY_BASE, 0x2000_0007);
            self.write32(AR_PHY_ACTIVE, 0x1);
            for _ in 0..15_000 { core::hint::spin_loop(); }
            self.write32(AR_CR, AR_CR_RXE);
        }
        self.cur_channel = ch;
        CURRENT_CHANNEL.store(ch, Ordering::Release);
        true
    }

    pub fn send_packet(&mut self, data: &[u8]) {
        if data.len() < 10 || data.len() > BUF_SIZE - 8 {
            return;
        }
        unsafe {
            let idx = self.tx_idx;
            core::ptr::copy_nonoverlapping(data.as_ptr(), self.tx_bufs[idx], data.len());

            let frame_len = (data.len() as u32 + 4) & AR_FRAME_LEN_MASK;
            let is_multicast = (data[4] & 0x01) != 0;

            let desc = &mut *self.tx_descs.add(idx);
            desc.words.fill(0);
            desc.ds_link = 0;
            desc.ds_data = self.tx_bufs_phys[idx] as u32;
            desc.ds_ctl0 = frame_len | (63 << 16);
            desc.ds_ctl1 = (data.len() as u32 & AR_FRAME_LEN_MASK) | if is_multicast { AR_TX_NO_ACK } else { 0 };
            desc.words[0] = 4 << 16;
            desc.words[1] = 0x1B;

            let desc_phys = self.tx_descs_phys + (idx * core::mem::size_of::<Ar9285Desc>()) as u64;
            self.write32(AR_Q_TXD, 0x0);
            self.write32(AR_D0_QCUMASK, 0x1);
            self.write32(AR_Q0_TXDP, desc_phys as u32);
            self.write32(AR_Q_TXE, 1 << 0);

            self.tx_attempts = self.tx_attempts.wrapping_add(1);
            let mut spins = 0u32;
            while (read_volatile(&desc.words[19]) & AR_TX_DONE) == 0 && spins < 80_000 {
                core::hint::spin_loop();
                spins += 1;
            }
            if (read_volatile(&desc.words[19]) & AR_TX_DONE) != 0 {
                self.tx_done_ok = self.tx_done_ok.wrapping_add(1);
            } else {
                self.tx_timeouts = self.tx_timeouts.wrapping_add(1);
            }

            self.tx_idx = (idx + 1) % NUM_TX_DESC;
        }
    }

    pub fn receive_packet(&mut self) -> Option<Vec<u8>> {
        unsafe {
            let idx = self.rx_idx;
            let desc = &mut *self.rx_descs.add(idx);
            let st8 = read_volatile(&desc.words[8]);
            if (st8 & AR_RX_DONE) == 0 {
                return None;
            }

            let st1 = read_volatile(&desc.words[1]);
            let raw_len = (st1 & AR_FRAME_LEN_MASK) as usize;
            let crc_err = (st8 & AR_CRC_ERR) != 0;

            let pkt = if !crc_err && raw_len > 4 && raw_len <= BUF_SIZE {
                self.rx_frames_ok = self.rx_frames_ok.wrapping_add(1);
                let payload_len = raw_len - 4;
                let mut v = alloc::vec![0u8; payload_len];
                core::ptr::copy_nonoverlapping(self.rx_bufs[idx], v.as_mut_ptr(), payload_len);
                Some(v)
            } else {
                if crc_err {
                    self.rx_crc_errs = self.rx_crc_errs.wrapping_add(1);
                }
                None
            };

            desc.words.fill(0);
            desc.ds_ctl0 = 0;
            desc.ds_ctl1 = BUF_SIZE as u32;

            self.rx_idx = (idx + 1) % NUM_RX_DESC;
            self.write32(AR_CR, AR_CR_RXE);
            pkt
        }
    }
}

pub fn get_driver() -> Option<&'static mut Ath9kWifi> {
    unsafe { (*addr_of_mut!(ATH9K_DEV)).as_mut() }
}

pub fn is_active() -> bool {
    unsafe { (*addr_of!(ATH9K_DEV)).is_some() }
}

pub fn current_channel() -> u8 {
    CURRENT_CHANNEL.load(Ordering::Acquire)
}

pub fn set_channel(ch: u8) -> bool {
    lock_wifi();
    let ok = if let Some(drv) = get_driver() {
        drv.set_channel(ch)
    } else {
        false
    };
    unlock_wifi();
    ok
}

pub fn send_80211_frame(data: &[u8]) {
    lock_wifi();
    if let Some(drv) = get_driver() {
        drv.send_packet(data);
    }
    unlock_wifi();
}

pub fn receive_80211_frame() -> Option<Vec<u8>> {
    lock_wifi();
    let pkt = if let Some(drv) = get_driver() {
        drv.receive_packet()
    } else {
        None
    };
    unlock_wifi();
    pkt
}

pub fn get_debug_stats() -> WifiHwDebug {
    lock_wifi();
    let stats = if let Some(drv) = get_driver() {
        unsafe {
            WifiHwDebug {
                active: 1,
                channel: drv.cur_channel as u32,
                srev: drv.read32(AR_SREV),
                cr: drv.read32(AR_CR),
                rxdp: drv.read32(AR_RXDP),
                rx_filter: drv.read32(AR_RX_FILTER),
                diag_sw: drv.read32(AR_DIAG_SW),
                phy_active: drv.read32(AR_PHY_ACTIVE),
                synth_ctrl: drv.read32(AR_PHY_SYNTH_CONTROL),
                rtc_status: drv.read32(AR_RTC_STATUS),
                sta_id0: drv.read32(AR_STA_ID0),
                tx_attempts: drv.tx_attempts,
                tx_done_ok: drv.tx_done_ok,
                tx_timeouts: drv.tx_timeouts,
                rx_frames_ok: drv.rx_frames_ok,
                rx_crc_errs: drv.rx_crc_errs,
            }
        }
    } else {
        WifiHwDebug::default()
    };
    unlock_wifi();
    stats
}

pub fn init() {
    let devices = match unsafe { (*addr_of!(PCI_DEVICES)).as_ref() } {
        Some(d) => d,
        None => return,
    };
    let hhdm = match unsafe { (*addr_of!(VMM)).as_ref() } {
        Some(v) => v.hhdm_offset,
        None => return,
    };

    for dev in devices {
        if dev.vendor_id != ATHEROS_VENDOR || dev.device_id != AR9285_DEVICE {
            continue;
        }
        unsafe {
            pci_enable_bus_mastering(dev.bus, dev.device, dev.function);
            let bar0 = pci_read_bar(dev.bus, dev.device, dev.function, 0);
            if bar0 == 0 { continue; }
            let mmio_base = match map_mmio_pages(bar0, 16) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let wa = mmio_read32(mmio_base, AR_WA);
            mmio_write32(mmio_base, AR_WA, wa | (1 << 14));
            mmio_write32(mmio_base, AR_RTC_FORCE_WAKE, 0x3);
            for _ in 0..50_000 { core::hint::spin_loop(); }

            mmio_write32(mmio_base, AR_RTC_RC, 0x2);
            for _ in 0..25_000 { core::hint::spin_loop(); }
            mmio_write32(mmio_base, AR_RTC_RC, 0x0);
            mmio_write32(mmio_base, AR_RC, 0x3);
            for _ in 0..10_000 { core::hint::spin_loop(); }
            mmio_write32(mmio_base, AR_RC, 0x0);
            for _ in 0..25_000 { core::hint::spin_loop(); }

            mmio_write32(mmio_base, AR_RTC_RESET, 0x0);
            for _ in 0..10_000 { core::hint::spin_loop(); }
            mmio_write32(mmio_base, AR_RTC_RESET, 0x1);
            for _ in 0..200_000 {
                if (mmio_read32(mmio_base, AR_RTC_STATUS) & AR_RTC_STATUS_M) == AR_RTC_STATUS_ON {
                    break;
                }
                core::hint::spin_loop();
            }
            mmio_write32(mmio_base, AR_WA, wa & !(1 << 14));
            mmio_write32(mmio_base, AR_RTC_PLL_CONTROL, 0x0000_142c);
            for _ in 0..50_000 { core::hint::spin_loop(); }

            let rtc_st = mmio_read32(mmio_base, AR_RTC_STATUS);
            let srev = mmio_read32(mmio_base, AR_SREV);

            mmio_write32(mmio_base, AR_IER, 0x0);
            mmio_write32(mmio_base, AR_CR, AR_CR_RXD);
            mmio_write32(mmio_base, AR_CFG, 0x0);

            let mut mac = [0u8; 6];
            if let (Some(w0), Some(w1), Some(w2)) = (
                read_eeprom_word(mmio_base, 0x0F),
                read_eeprom_word(mmio_base, 0x10),
                read_eeprom_word(mmio_base, 0x11),
            ) {
                mac[0] = (w0 & 0xFF) as u8;
                mac[1] = (w0 >> 8) as u8;
                mac[2] = (w1 & 0xFF) as u8;
                mac[3] = (w1 >> 8) as u8;
                mac[4] = (w2 & 0xFF) as u8;
                mac[5] = (w2 >> 8) as u8;
            }
            let invalid_mac = mac == [0; 6] || mac == [0xFF; 6] || mac == [0xEF, 0xBE, 0xAD, 0xDE, 0xEF, 0xBE];
            if invalid_mac {
                let id0 = mmio_read32(mmio_base, AR_STA_ID0);
                let id1 = mmio_read32(mmio_base, AR_STA_ID1);
                mac = [
                    (id0 & 0xFF) as u8,
                    ((id0 >> 8) & 0xFF) as u8,
                    ((id0 >> 16) & 0xFF) as u8,
                    ((id0 >> 24) & 0xFF) as u8,
                    (id1 & 0xFF) as u8,
                    ((id1 >> 8) & 0xFF) as u8,
                ];
            }

            mmio_write32(mmio_base, AR_STA_ID0, u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]));
            let sta1_base = (mmio_read32(mmio_base, AR_STA_ID1) & !0xFFFF) | (u16::from_le_bytes([mac[4], mac[5]]) as u32);
            mmio_write32(mmio_base, AR_STA_ID1, (sta1_base & !(1 << 16)) | (1 << 28));
            mmio_write32(mmio_base, AR_DEF_ANTENNA, 0x1);
            mmio_write32(mmio_base, AR_PHY_MODE, AR_PHY_MODE_2GHZ_DYN);
            let cck = mmio_read32(mmio_base, AR_PHY_CCK_DETECT);
            mmio_write32(mmio_base, AR_PHY_CCK_DETECT, cck | (1 << 31));
            mmio_write32(mmio_base, AR_Q_TXD, 0x0);
            mmio_write32(mmio_base, AR_D0_QCUMASK, 0x1);
            mmio_write32(mmio_base, AR_D_GBL_IFS_SIFS, 640);
            mmio_write32(mmio_base, AR_D_GBL_IFS_SLOT, 360);
            mmio_write32(mmio_base, AR_D_GBL_IFS_EIFS, 3640);
            let diag = mmio_read32(mmio_base, AR_DIAG_SW) & !(0x20 | 0x0200_0000);
            mmio_write32(mmio_base, AR_DIAG_SW, diag);

            let rx_descs_phys = match allocate_frame_safe() { Some(f) => f, None => return };
            let tx_descs_phys = match allocate_frame_safe() { Some(f) => f, None => return };
            let rx_descs = (rx_descs_phys + hhdm) as *mut Ar9285Desc;
            let tx_descs = (tx_descs_phys + hhdm) as *mut Ar9285Desc;
            core::ptr::write_bytes(rx_descs as *mut u8, 0, 4096);
            core::ptr::write_bytes(tx_descs as *mut u8, 0, 4096);

            let mut rx_bufs = [core::ptr::null_mut(); NUM_RX_DESC];
            let mut tx_bufs = [core::ptr::null_mut(); NUM_TX_DESC];
            let mut rx_bufs_phys = [0u64; NUM_RX_DESC];
            let mut tx_bufs_phys = [0u64; NUM_TX_DESC];

            for i in 0..NUM_RX_DESC {
                let f = match allocate_frame_safe() { Some(p) => p, None => return };
                rx_bufs_phys[i] = f;
                rx_bufs[i] = (f + hhdm) as *mut u8;
                let next_idx = (i + 1) % NUM_RX_DESC;
                let next_phys = rx_descs_phys + (next_idx * core::mem::size_of::<Ar9285Desc>()) as u64;
                *rx_descs.add(i) = Ar9285Desc {
                    ds_link: next_phys as u32,
                    ds_data: f as u32,
                    ds_ctl0: 0,
                    ds_ctl1: BUF_SIZE as u32,
                    words: [0; 20],
                };
            }

            for i in 0..NUM_TX_DESC {
                let f = match allocate_frame_safe() { Some(p) => p, None => return };
                tx_bufs_phys[i] = f;
                tx_bufs[i] = (f + hhdm) as *mut u8;
            }

            mmio_write32(mmio_base, AR_RXDP, rx_descs_phys as u32);
            mmio_write32(mmio_base, AR_RX_FILTER, 0x0000_00B7);

            let mut drv = Ath9kWifi {
                mmio_base,
                srev,
                mac,
                cur_channel: 1,
                rx_descs,
                tx_descs,
                rx_descs_phys,
                tx_descs_phys,
                rx_bufs,
                tx_bufs,
                rx_bufs_phys,
                tx_bufs_phys,
                rx_idx: 0,
                tx_idx: 0,
                tx_attempts: 0,
                tx_done_ok: 0,
                tx_timeouts: 0,
                rx_frames_ok: 0,
                rx_crc_errs: 0,
            };
            drv.set_channel(1);

            crate::log_info!(
                "WIFI-ATH9K",
                "AR9285 Awake (RTC:{:#x}, SREV:{:#x}, MAC:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x})",
                rtc_st, srev, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
            );
            *addr_of_mut!(ATH9K_DEV) = Some(drv);
            return;
        }
    }
}

pub fn self_test() -> bool {
    core::mem::size_of::<Ar9285Desc>() == 96
}
