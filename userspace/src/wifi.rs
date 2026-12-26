use std::collections::BTreeMap;
use std::fs;
use std::sync::Mutex;
use crate::syscall::{sys_net_mac, sys_net_rx, sys_net_tx, sys_wifi_debug, sys_wifi_info, sys_wifi_set_channel};

#[derive(Clone, Debug)]
pub struct WifiNetwork {
    pub ssid: String,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub rssi: i8,
    pub wpa2: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiConnState {
    Disabled,
    Disconnected,
    Authenticating,
    Associating,
    Handshaking,
    Connected,
}

pub struct WifiManager {
    pub hw_present: bool,
    pub mac: [u8; 6],
    pub channel: u8,
    pub state: WifiConnState,
    pub target_ssid: String,
    pub passphrase: String,
    pub bssid: [u8; 6],
    pub seq_num: u16,
    pub tx_pn: u64,
    pub pmk: [u8; 32],
    pub anonce: [u8; 32],
    pub snonce: [u8; 32],
    pub ptk: [u8; 64],
    pub gtk: [u8; 32],
    pub scan_results: BTreeMap<String, WifiNetwork>,
    pub last_error: String,
}

pub static WIFI: Mutex<Option<WifiManager>> = Mutex::new(None);

pub fn is_wifi_active() -> bool {
    WIFI.lock().map(|g| g.as_ref().map(|w| w.hw_present).unwrap_or(false)).unwrap_or(false)
}

pub fn is_wifi_connected() -> bool {
    WIFI.lock()
        .map(|g| g.as_ref().map(|w| w.hw_present && w.state == WifiConnState::Connected).unwrap_or(false))
        .unwrap_or(false)
}

pub fn init_wifi() {
    let ch_opt = sys_wifi_info();
    let mut mac = [0u8; 6];
    sys_net_mac(&mut mac);

    let mut mgr = WifiManager {
        hw_present: ch_opt.is_some(),
        mac,
        channel: ch_opt.unwrap_or(1),
        state: if ch_opt.is_some() { WifiConnState::Disconnected } else { WifiConnState::Disabled },
        target_ssid: String::new(),
        passphrase: String::new(),
        bssid: [0; 6],
        seq_num: 1,
        tx_pn: 1,
        pmk: [0; 32],
        anonce: [0; 32],
        snonce: [0xA5; 32],
        ptk: [0; 64],
        gtk: [0; 32],
        scan_results: BTreeMap::new(),
        last_error: String::new(),
    };

    if mgr.hw_present {
        // Seed deterministic SNonce from TSC
        let mut r = crate::framework::perf_log::SmartLogger::read_tsc();
        for b in mgr.snonce.iter_mut() {
            r = r.wrapping_mul(6364136223846793005).wrapping_add(1);
            *b = (r >> 24) as u8;
        }
    }

    *WIFI.lock().unwrap() = Some(mgr);

    // Auto-connect if saved credentials exist in r/wifi.ini
    if ch_opt.is_some() {
        if let Ok(cfg) = fs::read_to_string("r/wifi.ini").or_else(|_| fs::read_to_string("wifi.ini")) {
            let mut saved_ssid = String::new();
            let mut saved_pass = String::new();
            for line in cfg.lines() {
                if let Some(v) = line.strip_prefix("ssid=") { saved_ssid = v.trim().to_string(); }
                if let Some(v) = line.strip_prefix("pass=") { saved_pass = v.trim().to_string(); }
            }
            if !saved_ssid.is_empty() {
                let _ = connect_wifi(&saved_ssid, &saved_pass);
            }
        }
    }
}

impl WifiManager {
    fn next_seq_ctrl(&mut self) -> [u8; 2] {
        let sc = (self.seq_num & 0x0FFF) << 4;
        self.seq_num = self.seq_num.wrapping_add(1) & 0x0FFF;
        sc.to_le_bytes()
    }

    fn send_probe_request(&mut self, ssid: &str) {
        let mut frame = Vec::with_capacity(64);
        // Frame Control: Management (0), Subtype Probe Request (4) -> 0x0040
        frame.extend_from_slice(&[0x40, 0x00, 0x00, 0x00]);
        frame.extend_from_slice(&[0xFF; 6]); // Addr1: Broadcast
        frame.extend_from_slice(&self.mac);   // Addr2: SA
        frame.extend_from_slice(&[0xFF; 6]); // Addr3: BSSID Broadcast
        frame.extend_from_slice(&self.next_seq_ctrl());
        // Tag 0: SSID
        frame.push(0);
        let sb = ssid.as_bytes();
        let slen = sb.len().min(32);
        frame.push(slen as u8);
        frame.extend_from_slice(&sb[..slen]);
        // Tag 1: Supported Rates (1, 2, 5.5, 11 Mbps)
        frame.extend_from_slice(&[1, 4, 0x82, 0x84, 0x8B, 0x96]);
        // Tag 50: Extended Supported Rates (6, 9, 12, 18, 24, 36, 48, 54 Mbps)
        frame.extend_from_slice(&[50, 8, 0x0C, 0x12, 0x18, 0x24, 0x30, 0x48, 0x60, 0x6C]);
        sys_net_tx(&frame);
    }

    fn send_auth_request(&mut self) {
        let mut frame = Vec::with_capacity(32);
        // Frame Control: Management (0), Subtype Auth (11 -> 0xB0)
        frame.extend_from_slice(&[0xB0, 0x00, 0x3A, 0x01]);
        frame.extend_from_slice(&self.bssid);
        frame.extend_from_slice(&self.mac);
        frame.extend_from_slice(&self.bssid);
        frame.extend_from_slice(&self.next_seq_ctrl());
        // Open System (0), Seq 1, Status 0
        frame.extend_from_slice(&[0x00, 0x00, 0x01, 0x00, 0x00, 0x00]);
        sys_net_tx(&frame);
    }

    fn send_assoc_request(&mut self, use_wpa2: bool) {
        let mut frame = Vec::with_capacity(96);
        // Frame Control: Management (0), Subtype Assoc Req (0 -> 0x00)
        frame.extend_from_slice(&[0x00, 0x00, 0x3A, 0x01]);
        frame.extend_from_slice(&self.bssid);
        frame.extend_from_slice(&self.mac);
        frame.extend_from_slice(&self.bssid);
        frame.extend_from_slice(&self.next_seq_ctrl());
        // Capability Info (ESS + Privacy if WPA2) + Listen Interval (10)
        let cap: u16 = if use_wpa2 { 0x0431 } else { 0x0421 };
        frame.extend_from_slice(&cap.to_le_bytes());
        frame.extend_from_slice(&10u16.to_le_bytes());
        // SSID IE
        frame.push(0);
        let sb = self.target_ssid.as_bytes();
        let slen = sb.len().min(32);
        frame.push(slen as u8);
        frame.extend_from_slice(&sb[..slen]);
        // Supported Rates + Extended Rates
        frame.extend_from_slice(&[1, 4, 0x82, 0x84, 0x8B, 0x96]);
        frame.extend_from_slice(&[50, 8, 0x0C, 0x12, 0x18, 0x24, 0x30, 0x48, 0x60, 0x6C]);
        if use_wpa2 {
            // Standard WPA2-PSK RSN IE (Tag 48, Len 20): CCMP group, CCMP pairwise, PSK AKM
            frame.extend_from_slice(&[
                48, 20, 0x01, 0x00,
                0x00, 0x0F, 0xAC, 0x04,
                0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04,
                0x01, 0x00, 0x00, 0x0F, 0xAC, 0x02,
                0x00, 0x00,
            ]);
        }
        sys_net_tx(&frame);
    }

    fn parse_beacon_or_probe(&mut self, frame: &[u8]) {
        if frame.len() < 36 { return; }
        let mut bssid = [0u8; 6];
        bssid.copy_from_slice(&frame[16..22]);
        let mut pos = 36usize; // 24B MAC hdr + 12B fixed params
        let mut ssid = String::new();
        let mut chan = self.channel;
        let mut wpa2 = false;

        while pos + 2 <= frame.len() {
            let tag = frame[pos];
            let len = frame[pos + 1] as usize;
            pos += 2;
            if pos + len > frame.len() { break; }
            let val = &frame[pos..pos + len];
            match tag {
                0 => {
                    ssid = String::from_utf8_lossy(val).trim_matches('\0').to_string();
                }
                3 if len >= 1 => {
                    chan = val[0];
                }
                48 => {
                    wpa2 = true;
                }
                _ => {}
            }
            pos += len;
        }

        if !ssid.is_empty() {
            self.scan_results.insert(
                ssid.clone(),
                WifiNetwork {
                    ssid,
                    bssid,
                    channel: chan,
                    rssi: 0,
                    wpa2,
                },
            );
        }
    }

    fn handle_eapol_frame(&mut self, eapol: &[u8]) {
        // EAPOL Header (4B): Version(1), Type=3 Key(1), BodyLen(2)
        if eapol.len() < 99 || eapol[1] != 3 { return; }
        let key_info = u16::from_be_bytes([eapol[5], eapol[6]]);
        let key_ack = (key_info & (1 << 7)) != 0;
        let key_mic = (key_info & (1 << 8)) != 0;
        let secure = (key_info & (1 << 9)) != 0;

        let mut replay = [0u8; 8];
        replay.copy_from_slice(&eapol[9..17]);

        if key_ack && !key_mic {
            // Message 1 of 4: Extract ANonce (offset 17..49) & derive PTK
            self.anonce.copy_from_slice(&eapol[17..49]);
            self.ptk = derive_ptk(&self.pmk, &self.bssid, &self.mac, &self.anonce, &self.snonce);

            let rsn_ie: [u8; 22] = [
                48, 20, 0x01, 0x00,
                0x00, 0x0F, 0xAC, 0x04,
                0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04,
                0x01, 0x00, 0x00, 0x0F, 0xAC, 0x02,
                0x00, 0x00,
            ];
            let body_len = (95 + rsn_ie.len()) as u16;
            let mut msg2 = vec![0u8; 4 + body_len as usize];
            msg2[0] = 0x01; // 802.1X-2001
            msg2[1] = 0x03; // EAPOL-Key
            msg2[2..4].copy_from_slice(&body_len.to_be_bytes());
            msg2[4] = 0x02; // RSN Key Descriptor
            // Key Info: Version 2 (AES) | Pairwise (1<<3) | MIC (1<<8) = 0x010A
            msg2[5..7].copy_from_slice(&0x010Au16.to_be_bytes());
            msg2[7..9].copy_from_slice(&16u16.to_be_bytes());
            msg2[9..17].copy_from_slice(&replay);
            msg2[17..49].copy_from_slice(&self.snonce);
            msg2[97..99].copy_from_slice(&(rsn_ie.len() as u16).to_be_bytes());
            msg2[99..99 + rsn_ie.len()].copy_from_slice(&rsn_ie);

            let mut kck = [0u8; 16];
            kck.copy_from_slice(&self.ptk[0..16]);
            let mic = hmac_sha1(&kck, &msg2);
            msg2[81..97].copy_from_slice(&mic[0..16]);

            self.send_unencrypted_llc(&msg2);
        } else if key_ack && key_mic && secure {
            // Message 3 of 4: Send Message 4 & mark WPA2 session Connected!
            let mut msg4 = vec![0u8; 99];
            msg4[0] = 0x01;
            msg4[1] = 0x03;
            msg4[2..4].copy_from_slice(&95u16.to_be_bytes());
            msg4[4] = 0x02;
            // Key Info: Version 2 | Pairwise (1<<3) | MIC (1<<8) | Secure (1<<9) = 0x030A
            msg4[5..7].copy_from_slice(&0x030Au16.to_be_bytes());
            msg4[7..9].copy_from_slice(&16u16.to_be_bytes());
            msg4[9..17].copy_from_slice(&replay);

            let mut kck = [0u8; 16];
            kck.copy_from_slice(&self.ptk[0..16]);
            let mic = hmac_sha1(&kck, &msg4);
            msg4[81..97].copy_from_slice(&mic[0..16]);

            self.send_unencrypted_llc(&msg4);
            self.tx_pn = 1;
            self.state = WifiConnState::Connected;
        }
    }

    fn send_unencrypted_llc(&mut self, eapol: &[u8]) {
        let mut frame = Vec::with_capacity(32 + eapol.len());
        // Data Frame (0x08), ToDS (0x01)
        frame.extend_from_slice(&[0x08, 0x01, 0x3A, 0x01]);
        frame.extend_from_slice(&self.bssid); // Addr1: BSSID
        frame.extend_from_slice(&self.mac);   // Addr2: SA
        frame.extend_from_slice(&self.bssid); // Addr3: DA
        frame.extend_from_slice(&self.next_seq_ctrl());
        // LLC/SNAP EAPOL (0x888E)
        frame.extend_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00, 0x88, 0x8E]);
        frame.extend_from_slice(eapol);
        sys_net_tx(&frame);
    }

    pub fn encapsulate_eth_tx(&mut self, eth_frame: &[u8]) {
        if self.state != WifiConnState::Connected || eth_frame.len() < 14 {
            return;
        }
        let dst_mac = &eth_frame[0..6];
        let src_mac = &eth_frame[6..12];
        let ethertype = &eth_frame[12..14];
        let payload = &eth_frame[14..];

        let mut llc_payload = Vec::with_capacity(8 + payload.len());
        llc_payload.extend_from_slice(&[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00]);
        llc_payload.extend_from_slice(ethertype);
        llc_payload.extend_from_slice(payload);

        let use_ccmp = !self.passphrase.is_empty();
        let fc1 = 0x01 | if use_ccmp { 0x40 } else { 0x00 }; // ToDS | Protected
        let mut hdr = [0u8; 24];
        hdr[0] = 0x08;
        hdr[1] = fc1;
        hdr[2..4].copy_from_slice(&0x013Au16.to_le_bytes());
        hdr[4..10].copy_from_slice(&self.bssid); // Addr1: BSSID
        hdr[10..16].copy_from_slice(src_mac);    // Addr2: SA
        hdr[16..22].copy_from_slice(dst_mac);    // Addr3: DA
        let sc = self.next_seq_ctrl();
        hdr[22..24].copy_from_slice(&sc);

        let mut out = Vec::with_capacity(40 + llc_payload.len());
        out.extend_from_slice(&hdr);

        if use_ccmp {
            let mut tk = [0u8; 16];
            tk.copy_from_slice(&self.ptk[32..48]);
            let pn = self.tx_pn;
            self.tx_pn += 1;
            let enc = ccmp_encrypt(&tk, &hdr, pn, &llc_payload);
            out.extend_from_slice(&enc);
        } else {
            out.extend_from_slice(&llc_payload);
        }
        sys_net_tx(&out);
    }

    pub fn process_rx_80211(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        if frame.len() < 24 { return None; }
        let fc0 = frame[0];
        let fc1 = frame[1];
        let ftype = (fc0 >> 2) & 0x03;
        let subtype = (fc0 >> 4) & 0x0F;

        match ftype {
            0 => {
                // Management Frame
                if subtype == 8 || subtype == 5 {
                    self.parse_beacon_or_probe(frame);
                } else if subtype == 11 && self.state == WifiConnState::Authenticating && frame.len() >= 30 {
                    // Authentication Response: check status code == 0
                    let status = u16::from_le_bytes([frame[28], frame[29]]);
                    if status == 0 {
                        self.state = WifiConnState::Associating;
                        let use_wpa2 = !self.passphrase.is_empty();
                        self.send_assoc_request(use_wpa2);
                    } else {
                        self.last_error = format!("Auth rejected (status {})", status);
                        self.state = WifiConnState::Disconnected;
                    }
                } else if subtype == 1 && self.state == WifiConnState::Associating && frame.len() >= 30 {
                    // Association Response: check status code == 0
                    let status = u16::from_le_bytes([frame[26], frame[27]]);
                    if status == 0 {
                        if self.passphrase.is_empty() {
                            self.state = WifiConnState::Connected;
                        } else {
                            self.state = WifiConnState::Handshaking;
                        }
                    } else {
                        self.last_error = format!("Assoc rejected (status {})", status);
                        self.state = WifiConnState::Disconnected;
                    }
                }
                None
            }
            2 => {
                // Data Frame
                let has_qos = (subtype & 0x08) != 0;
                let hdr_len = if has_qos { 26 } else { 24 };
                if frame.len() <= hdr_len + 8 { return None; }

                let protected = (fc1 & 0x40) != 0;
                let from_ds = (fc1 & 0x02) != 0;
                let to_ds = (fc1 & 0x01) != 0;

                let (dst_mac, src_mac) = if from_ds && !to_ds {
                    (&frame[4..10], &frame[16..22])
                } else {
                    (&frame[4..10], &frame[10..16])
                };

                if dst_mac != self.mac && dst_mac != [0xFF; 6] && (dst_mac[0] & 0x01) == 0 {
                    return None;
                }

                let llc_data = if protected {
                    if self.state != WifiConnState::Connected { return None; }
                    let mut tk = [0u8; 16];
                    tk.copy_from_slice(&self.ptk[32..48]);
                    ccmp_decrypt(&tk, &frame[..24], src_mac, &frame[hdr_len..])?
                } else {
                    frame[hdr_len..].to_vec()
                };

                if llc_data.len() < 8 || &llc_data[0..6] != &[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00] {
                    return None;
                }
                let eth_type = [llc_data[6], llc_data[7]];
                let payload = &llc_data[8..];

                if eth_type == [0x88, 0x8E] {
                    // EAPOL-Key frame
                    self.handle_eapol_frame(payload);
                    return None;
                }

                // Reconstruct standard 14-byte Ethernet II header + payload for NetworkManager
                let mut eth = Vec::with_capacity(14 + payload.len());
                eth.extend_from_slice(dst_mac);
                eth.extend_from_slice(src_mac);
                eth.extend_from_slice(&eth_type);
                eth.extend_from_slice(payload);
                Some(eth)
            }
            _ => None,
        }
    }
}

pub fn process_rx_frame(raw: &[u8]) -> Option<Vec<u8>> {
    let mut lock = WIFI.lock().unwrap();
    if let Some(w) = lock.as_mut() {
        if w.hw_present {
            return w.process_rx_80211(raw);
        }
    }
    Some(raw.to_vec())
}

pub fn send_eth_over_wifi(eth_frame: &[u8]) {
    let mut lock = WIFI.lock().unwrap();
    if let Some(w) = lock.as_mut() {
        if w.hw_present {
            w.encapsulate_eth_tx(eth_frame);
            return;
        }
    }
    sys_net_tx(eth_frame);
}

pub fn hw_debug_lines() -> Vec<String> {
    let hw = sys_wifi_debug();
    if hw.active == 0 {
        return vec!["[DBG] HW: ath9k inactive (no AR9285 bound in kernel)".into()];
    }
    vec![
        format!("[DBG] HW: active={} ch={} RTC_STS={:#x} SREV={:#010x} CR={:#010x} PHY_ACT={:#x}",
            hw.active, hw.channel, hw.rtc_status, hw.srev, hw.cr, hw.phy_active),
        format!("[DBG] REG: STA0={:#010x} RXDP={:#010x} RX_FLT={:#010x} DIAG={:#010x} SYNTH={:#010x}",
            hw.sta_id0, hw.rxdp, hw.rx_filter, hw.diag_sw, hw.synth_ctrl),
        format!("[DBG] DMA: tx_att={} tx_ok={} tx_tmo={} | rx_ok={} rx_crc_err={}",
            hw.tx_attempts, hw.tx_done_ok, hw.tx_timeouts, hw.rx_frames_ok, hw.rx_crc_errs),
    ]
}

pub fn scan_networks_debug(debug: bool) -> (Vec<WifiNetwork>, Vec<String>) {
    let mut logs = Vec::new();
    if !is_wifi_active() {
        if debug { logs.push("[DBG] scan aborted: is_wifi_active() == false".into()); }
        return (Vec::new(), logs);
    }

    let before = sys_wifi_debug();
    if debug {
        logs.push(format!("[DBG] PRE-SCAN: SREV={:#x} CR={:#x} PHY={:#x} RXDP={:#x}",
            before.srev, before.cr, before.phy_active, before.rxdp));
    }

    let channels = [1u8, 6, 11, 2, 3, 4, 5, 7, 8, 9, 10, 12, 13];
    let mut total_rx_frames = 0usize;

    for ch in channels {
        let tuned = sys_wifi_set_channel(ch);
        {
            let mut lock = WIFI.lock().unwrap();
            if let Some(w) = lock.as_mut() {
                w.channel = ch;
                w.send_probe_request("");
            }
        }
        let mut ch_rx = 0usize;
        for _ in 0..6 {
            let mut buf = [0u8; 2048];
            loop {
                let n = sys_net_rx(&mut buf);
                if n == 0 { break; }
                ch_rx += 1;
                total_rx_frames += 1;
                let _ = process_rx_frame(&buf[..n]);
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        if debug && (ch == 1 || ch == 6 || ch == 11 || ch_rx > 0) {
            let st = sys_wifi_debug();
            logs.push(format!("[DBG] CH {:>2}: tuned={} SYNTH={:#x} rx_in_dwell={} (hw_rx={} hw_crc={})",
                ch, tuned, st.synth_ctrl, ch_rx, st.rx_frames_ok, st.rx_crc_errs));
        }
    }

    let after = sys_wifi_debug();
    if debug {
        logs.push(format!("[DBG] POST-SCAN: dTX_att={} dTX_ok={} dTX_tmo={} | dRX_ok={} dRX_crc={} | user_rx={}",
            after.tx_attempts.saturating_sub(before.tx_attempts),
            after.tx_done_ok.saturating_sub(before.tx_done_ok),
            after.tx_timeouts.saturating_sub(before.tx_timeouts),
            after.rx_frames_ok.saturating_sub(before.rx_frames_ok),
            after.rx_crc_errs.saturating_sub(before.rx_crc_errs),
            total_rx_frames));
    }

    let lock = WIFI.lock().unwrap();
    let list = lock.as_ref()
        .map(|w| w.scan_results.values().cloned().collect())
        .unwrap_or_default();
    (list, logs)
}

pub fn scan_networks() -> Vec<WifiNetwork> {
    scan_networks_debug(false).0
}

pub fn connect_wifi(ssid: &str, password: &str) -> Result<String, String> {
    if !is_wifi_active() {
        return Err("No Atheros AR9285 Wi-Fi hardware detected.".into());
    }

    let mut target = {
        let lock = WIFI.lock().unwrap();
        lock.as_ref().and_then(|w| w.scan_results.get(ssid).cloned())
    };

    if target.is_none() {
        let _ = scan_networks();
        let lock = WIFI.lock().unwrap();
        target = lock.as_ref().and_then(|w| w.scan_results.get(ssid).cloned());
    }

    let net_info = target.ok_or_else(|| format!("Network '{}' not found in scan results.", ssid))?;
    let _ = sys_wifi_set_channel(net_info.channel);

    let pmk = if password.is_empty() {
        [0u8; 32]
    } else {
        pbkdf2_hmac_sha1(password.as_bytes(), ssid.as_bytes(), 4096)
    };

    {
        let mut lock = WIFI.lock().unwrap();
        if let Some(w) = lock.as_mut() {
            w.channel = net_info.channel;
            w.target_ssid = ssid.to_string();
            w.passphrase = password.to_string();
            w.bssid = net_info.bssid;
            w.pmk = pmk;
            w.last_error.clear();
            w.state = WifiConnState::Authenticating;
            w.send_auth_request();
        }
    }

    for _ in 0..120 {
        let mut buf = [0u8; 2048];
        loop {
            let n = sys_net_rx(&mut buf);
            if n == 0 { break; }
            let _ = process_rx_frame(&buf[..n]);
        }
        let (st, err) = {
            let lock = WIFI.lock().unwrap();
            let w = lock.as_ref().unwrap();
            (w.state, w.last_error.clone())
        };
        if st == WifiConnState::Connected {
            let cfg = format!("ssid={}\npass={}\n", ssid, password);
            let _ = fs::write("r/wifi.ini", cfg.as_bytes());
            let _ = fs::write("wifi.ini", cfg.as_bytes());
            let _ = crate::net_manager::renew_dhcp_sync();
            return Ok(format!(
                "Connected to '{}' (CH {}, BSSID {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x})",
                ssid, net_info.channel,
                net_info.bssid[0], net_info.bssid[1], net_info.bssid[2],
                net_info.bssid[3], net_info.bssid[4], net_info.bssid[5]
            ));
        }
        if !err.is_empty() {
            return Err(err);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    Err(format!("Timed out connecting to '{}' (check password or signal).", ssid))
}

pub fn disconnect_wifi() {
    let mut lock = WIFI.lock().unwrap();
    if let Some(w) = lock.as_mut() {
        if w.hw_present && w.state != WifiConnState::Disconnected {
            let mut deauth = Vec::with_capacity(26);
            deauth.extend_from_slice(&[0xC0, 0x00, 0x00, 0x00]);
            deauth.extend_from_slice(&w.bssid);
            deauth.extend_from_slice(&w.mac);
            deauth.extend_from_slice(&w.bssid);
            deauth.extend_from_slice(&w.next_seq_ctrl());
            deauth.extend_from_slice(&3u16.to_le_bytes()); // Reason 3: Leaving BSS
            sys_net_tx(&deauth);
            w.state = WifiConnState::Disconnected;
            w.target_ssid.clear();
        }
    }
}

pub fn status_lines() -> Vec<String> {
    let lock = WIFI.lock().unwrap();
    if let Some(w) = lock.as_ref() {
        if !w.hw_present {
            return vec!["wifi: No Atheros AR9285 Wi-Fi adapter active (using Ethernet)".into()];
        }
        vec![
            format!("wlan0: Atheros AR9285 (MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x})",
                w.mac[0], w.mac[1], w.mac[2], w.mac[3], w.mac[4], w.mac[5]),
            format!("       State: {:?} | Channel: {} | SSID: {}",
                w.state, w.channel, if w.target_ssid.is_empty() { "<none>" } else { &w.target_ssid }),
        ]
    } else {
        vec!["wifi: uninitialized".into()]
    }
}

// ============================================================================
// Pure Rust WPA2-PSK Cryptography: SHA-1, HMAC-SHA1, PBKDF2, PRF-512, AES-CCMP
// ============================================================================

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for i in 0..5 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let kh = sha1(key);
        k_block[..20].copy_from_slice(&kh);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5Cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Vec::with_capacity(64 + data.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(data);
    let inner_hash = sha1(&inner);

    let mut outer = Vec::with_capacity(84);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner_hash);
    sha1(&outer)
}

fn pbkdf2_hmac_sha1(pass: &[u8], salt: &[u8], iters: usize) -> [u8; 32] {
    let mut pmk = [0u8; 32];
    for block_idx in 1..=2u32 {
        let mut s_in = Vec::with_capacity(salt.len() + 4);
        s_in.extend_from_slice(salt);
        s_in.extend_from_slice(&block_idx.to_be_bytes());
        let mut u = hmac_sha1(pass, &s_in);
        let mut f = u;
        for _ in 1..iters {
            u = hmac_sha1(pass, &u);
            for j in 0..20 {
                f[j] ^= u[j];
            }
        }
        if block_idx == 1 {
            pmk[0..20].copy_from_slice(&f);
        } else {
            pmk[20..32].copy_from_slice(&f[0..12]);
        }
    }
    pmk
}

fn derive_ptk(pmk: &[u8; 32], aa: &[u8; 6], spa: &[u8; 6], anonce: &[u8; 32], snonce: &[u8; 32]) -> [u8; 64] {
    let mut data = Vec::with_capacity(76);
    if aa < spa {
        data.extend_from_slice(aa);
        data.extend_from_slice(spa);
    } else {
        data.extend_from_slice(spa);
        data.extend_from_slice(aa);
    }
    if anonce < snonce {
        data.extend_from_slice(anonce);
        data.extend_from_slice(snonce);
    } else {
        data.extend_from_slice(snonce);
        data.extend_from_slice(anonce);
    }

    let label = b"Pairwise key expansion";
    let mut ptk = [0u8; 64];
    for i in 0..4u8 {
        let mut msg = Vec::with_capacity(label.len() + 1 + data.len() + 1);
        msg.extend_from_slice(label);
        msg.push(0);
        msg.extend_from_slice(&data);
        msg.push(i);
        let h = hmac_sha1(pmk, &msg);
        let off = (i as usize) * 20;
        let copy_len = (64 - off).min(20);
        ptk[off..off + copy_len].copy_from_slice(&h[..copy_len]);
    }
    ptk
}

const AES_SBOX: [u8; 256] = [
    0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76,
    0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0,
    0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15,
    0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75,
    0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84,
    0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf,
    0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8,
    0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2,
    0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73,
    0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb,
    0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79,
    0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08,
    0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a,
    0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e,
    0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf,
    0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16,
];

fn aes128_expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut rk = [[0u8; 16]; 11];
    rk[0].copy_from_slice(key);
    let rcon: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1B, 0x36];
    for r in 1..=10 {
        let prev = rk[r - 1];
        let mut t = [
            AES_SBOX[prev[13] as usize] ^ rcon[r - 1],
            AES_SBOX[prev[14] as usize],
            AES_SBOX[prev[15] as usize],
            AES_SBOX[prev[12] as usize],
        ];
        for i in 0..4 {
            for j in 0..4 {
                rk[r][i * 4 + j] = prev[i * 4 + j] ^ t[j];
            }
            t.copy_from_slice(&rk[r][i * 4..i * 4 + 4]);
        }
    }
    rk
}

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ if (x & 0x80) != 0 { 0x1B } else { 0 }
}

fn aes128_encrypt_block(rk: &[[u8; 16]; 11], input: &[u8; 16]) -> [u8; 16] {
    let mut s = *input;
    for i in 0..16 { s[i] ^= rk[0][i]; }
    for round in 1..=10 {
        for b in s.iter_mut() { *b = AES_SBOX[*b as usize]; }
        let t = s;
        s[1] = t[5]; s[5] = t[9]; s[9] = t[13]; s[13] = t[1];
        s[2] = t[10]; s[6] = t[14]; s[10] = t[2]; s[14] = t[6];
        s[3] = t[15]; s[7] = t[3]; s[11] = t[7]; s[15] = t[11];
        if round < 10 {
            for c in 0..4 {
                let i = c * 4;
                let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
                let tmp = a0 ^ a1 ^ a2 ^ a3;
                s[i] ^= tmp ^ xtime(a0 ^ a1);
                s[i + 1] ^= tmp ^ xtime(a1 ^ a2);
                s[i + 2] ^= tmp ^ xtime(a2 ^ a3);
                s[i + 3] ^= tmp ^ xtime(a3 ^ a0);
            }
        }
        for i in 0..16 { s[i] ^= rk[round][i]; }
    }
    s
}

fn build_ccmp_aad(hdr24: &[u8]) -> [u8; 22] {
    let mut aad = [0u8; 22];
    aad[0] = hdr24[0] & 0x8F;
    aad[1] = (hdr24[1] & 0xC7) | 0x40;
    aad[2..20].copy_from_slice(&hdr24[4..22]);
    aad[20] = hdr24[22] & 0x0F;
    aad[21] = 0;
    aad
}

fn build_ccmp_nonce(a2: &[u8], pn: u64) -> [u8; 13] {
    let mut n = [0u8; 13];
    n[0] = 0;
    n[1..7].copy_from_slice(&a2[0..6]);
    n[7] = ((pn >> 40) & 0xFF) as u8;
    n[8] = ((pn >> 32) & 0xFF) as u8;
    n[9] = ((pn >> 24) & 0xFF) as u8;
    n[10] = ((pn >> 16) & 0xFF) as u8;
    n[11] = ((pn >> 8) & 0xFF) as u8;
    n[12] = (pn & 0xFF) as u8;
    n
}

fn ccmp_cbc_mic(rk: &[[u8; 16]; 11], nonce: &[u8; 13], aad: &[u8; 22], plain: &[u8]) -> [u8; 8] {
    let mut b0 = [0u8; 16];
    b0[0] = 0x59; // Flags: Adata(1<<6) | M'=3(<<3) | L'=1
    b0[1..14].copy_from_slice(nonce);
    b0[14..16].copy_from_slice(&(plain.len() as u16).to_be_bytes());
    let mut x = aes128_encrypt_block(rk, &b0);

    let mut aad_blocks = [0u8; 32];
    aad_blocks[0..2].copy_from_slice(&22u16.to_be_bytes());
    aad_blocks[2..24].copy_from_slice(aad);
    for blk in aad_blocks.chunks(16) {
        for i in 0..16 { x[i] ^= blk[i]; }
        x = aes128_encrypt_block(rk, &x);
    }

    for chunk in plain.chunks(16) {
        for (i, &b) in chunk.iter().enumerate() { x[i] ^= b; }
        x = aes128_encrypt_block(rk, &x);
    }
    let mut mic = [0u8; 8];
    mic.copy_from_slice(&x[0..8]);
    mic
}

fn ccmp_ctr_xor(rk: &[[u8; 16]; 11], nonce: &[u8; 13], ctr_start: u16, buf: &mut [u8]) {
    let mut ctr = ctr_start;
    for chunk in buf.chunks_mut(16) {
        let mut a = [0u8; 16];
        a[0] = 0x01;
        a[1..14].copy_from_slice(nonce);
        a[14..16].copy_from_slice(&ctr.to_be_bytes());
        let ks = aes128_encrypt_block(rk, &a);
        for (b, k) in chunk.iter_mut().zip(ks.iter()) {
            *b ^= *k;
        }
        ctr = ctr.wrapping_add(1);
    }
}

fn ccmp_encrypt(tk: &[u8; 16], hdr24: &[u8], pn: u64, plain: &[u8]) -> Vec<u8> {
    let rk = aes128_expand_key(tk);
    let nonce = build_ccmp_nonce(&hdr24[10..16], pn);
    let aad = build_ccmp_aad(hdr24);
    let mut mic = ccmp_cbc_mic(&rk, &nonce, &aad, plain);

    let mut ccmp_hdr = [0u8; 8];
    ccmp_hdr[0] = (pn & 0xFF) as u8;
    ccmp_hdr[1] = ((pn >> 8) & 0xFF) as u8;
    ccmp_hdr[3] = 0x20; // ExtIV = 1
    ccmp_hdr[4] = ((pn >> 16) & 0xFF) as u8;
    ccmp_hdr[5] = ((pn >> 24) & 0xFF) as u8;
    ccmp_hdr[6] = ((pn >> 32) & 0xFF) as u8;
    ccmp_hdr[7] = ((pn >> 40) & 0xFF) as u8;

    let mut cipher = plain.to_vec();
    ccmp_ctr_xor(&rk, &nonce, 1, &mut cipher);
    ccmp_ctr_xor(&rk, &nonce, 0, &mut mic);

    let mut out = Vec::with_capacity(8 + cipher.len() + 8);
    out.extend_from_slice(&ccmp_hdr);
    out.extend_from_slice(&cipher);
    out.extend_from_slice(&mic);
    out
}

fn ccmp_decrypt(tk: &[u8; 16], hdr24: &[u8], a2: &[u8], body: &[u8]) -> Option<Vec<u8>> {
    if body.len() < 16 { return None; }
    let pn: u64 = (body[0] as u64)
        | ((body[1] as u64) << 8)
        | ((body[4] as u64) << 16)
        | ((body[5] as u64) << 24)
        | ((body[6] as u64) << 32)
        | ((body[7] as u64) << 40);
    let cipher_len = body.len() - 16;
    let mut plain = body[8..8 + cipher_len].to_vec();
    let mut recv_mic = [0u8; 8];
    recv_mic.copy_from_slice(&body[8 + cipher_len..]);

    let rk = aes128_expand_key(tk);
    let nonce = build_ccmp_nonce(a2, pn);
    let aad = build_ccmp_aad(hdr24);
    ccmp_ctr_xor(&rk, &nonce, 1, &mut plain);
    ccmp_ctr_xor(&rk, &nonce, 0, &mut recv_mic);

    let calc_mic = ccmp_cbc_mic(&rk, &nonce, &aad, &plain);
    if calc_mic == recv_mic {
        Some(plain)
    } else {
        None
    }
}
