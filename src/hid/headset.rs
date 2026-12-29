//! MediaTek HID protocol for Razer BlackShark V2 HyperSpeed headsets.
//!
//! Unlike Razer mice (which use 90-byte feature reports), the BlackShark V2
//! HyperSpeed (`0x0565` wireless receiver and `0x056E` wired USB-C) exchanges
//! 64-byte output/input reports with report ID `0x02` on HID usage page
//! `0xFF14`, usage `0x0001` (with `0xFF00` as fallback).

use crate::hid::scanner::DiscoveredDevice;
use crate::model::{BatteryState, DeviceKind, Percent};
use anyhow::{Context, Result, bail};
use hidapi::{HidApi, HidDevice};
use std::ffi::CStr;
use std::thread;
use std::time::{Duration, Instant};
use tracing::{Level, event};

/// HID report ID used by the BlackShark V2 HyperSpeed command channel.
const REPORT_ID: u8 = 0x02;
/// Wire length of an output/input report including the leading report ID byte.
const REPORT_LENGTH: usize = 64;
/// Minimum reply length when the OS strips the leading report ID byte.
const REPORT_BODY_LENGTH: usize = REPORT_LENGTH - 1;
/// Primary vendor control usage page exposed on interface `MI_03`.
const USAGE_PAGE_VENDOR: u16 = 0xFF14;
/// Primary vendor control usage on [`USAGE_PAGE_VENDOR`].
const USAGE_VENDOR: u16 = 0x0001;
/// Fallback vendor usage page.
const USAGE_PAGE_FALLBACK: u16 = 0xFF00;

/// Receiver-local or wired USB-C command domain.
const DOMAIN_LOCAL: u8 = 0x00;
/// Headset command domain over the 2.4 GHz wireless receiver.
const DOMAIN_RF: u8 = 0x80;

/// Receiver-local command: returns `1` when the wireless headset is linked.
const CMD_RF_LINK: u8 = 0x20;
/// Returns battery level directly as `0..=100` percent.
const CMD_BATTERY: u8 = 0x21;
/// Returns non-zero while the headset is charging.
const CMD_CHARGING: u8 = 0x2A;

const STATUS_BUSY: u8 = 0x01;
const STATUS_OK: u8 = 0x02;
const STATUS_TIMEOUT: u8 = 0x04;
const STATUS_UNSUPPORTED: u8 = 0x05;

const MAX_PAYLOAD_LEN: usize = 48;
const MAX_ATTEMPTS: usize = 3;
const REPLY_TIMEOUT: Duration = Duration::from_millis(800);
const RETRY_DELAY: Duration = Duration::from_millis(200);

/// Known Razer MediaTek headset hardware descriptor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct HeadsetSupport {
    pub(crate) pid: u16,
    pub(crate) wired: bool,
    pub(crate) name: &'static str,
}

const KNOWN_HEADSETS: &[HeadsetSupport] = &[
    HeadsetSupport {
        pid: 0x0565,
        wired: false,
        name: "Razer BlackShark V2 HyperSpeed Wireless",
    },
    HeadsetSupport {
        pid: 0x056E,
        wired: true,
        name: "Razer BlackShark V2 HyperSpeed Wired",
    },
];

/// Returns headset metadata when `pid` uses the BlackShark MediaTek protocol.
pub(crate) fn lookup(pid: u16) -> Option<HeadsetSupport> {
    KNOWN_HEADSETS
        .iter()
        .copied()
        .find(|entry| entry.pid == pid)
}

/// Ranks a HID collection for a BlackShark headset.
///
/// Only the vendor control collection is opened; audio, consumer-control and
/// telephony collections are skipped (`None`).
pub(crate) fn collection_rank(usage_page: u16, usage: u16) -> Option<u8> {
    if usage_page == USAGE_PAGE_VENDOR && usage == USAGE_VENDOR {
        Some(0)
    } else if usage_page == USAGE_PAGE_FALLBACK {
        Some(1)
    } else {
        None
    }
}

/// Queries battery level and charging state from one headset HID collection.
pub(crate) fn query_collection(
    api: &HidApi,
    device: &DiscoveredDevice,
    path: &CStr,
    support: HeadsetSupport,
) -> Result<BatteryState> {
    let handle = api
        .open_path(path)
        .with_context(|| format!("failed opening headset path for {:04X}", device.pid))?;

    let mut seq = 0u8;
    let domain = if support.wired {
        DOMAIN_LOCAL
    } else {
        DOMAIN_RF
    };

    if !support.wired {
        let link = exchange(&handle, &mut seq, DOMAIN_LOCAL, CMD_RF_LINK, false)?;
        if link.payload.first().copied() == Some(0) {
            bail!("headset is disconnected or powered off");
        }
    }

    let battery = exchange(&handle, &mut seq, domain, CMD_BATTERY, support.wired)?;
    let raw_percent = battery
        .payload
        .first()
        .copied()
        .context("headset returned empty battery payload")?;
    let percent = Percent::try_from(raw_percent)
        .with_context(|| format!("headset returned invalid battery percent {raw_percent}"))?;

    let charging = match exchange(&handle, &mut seq, domain, CMD_CHARGING, support.wired) {
        Ok(reply) => reply.payload.first().is_some_and(|&v| v > 0),
        Err(err) => {
            event!(
                name: "headset.charging.failure",
                Level::DEBUG,
                device.pid = %format_args!("{:04X}", device.pid),
                exception.message = %format_args!("{err:#}"),
                "no charging status from {{device.pid}}, assuming not charging: {{exception.message}}",
            );
            false
        }
    };

    Ok(BatteryState {
        key: device.key.clone(),
        name: support.name.to_owned(),
        pid: device.pid,
        kind: DeviceKind::Headset,
        percent,
        charging,
    })
}

/// Parsed 64-byte MediaTek reply frame.
#[derive(Clone, Debug, Eq, PartialEq)]
struct HeadsetReply {
    status: u8,
    seq: u8,
    domain: u8,
    cmd: u8,
    ack: bool,
    payload: Vec<u8>,
}

impl HeadsetReply {
    fn answers(&self, seq: u8, domain: u8, cmd: u8, allow_rf_domain: bool) -> bool {
        let same_domain = self.domain == domain || (allow_rf_domain && self.domain == DOMAIN_RF);
        self.seq == seq && self.cmd == cmd && same_domain
    }
}

fn next_seq(seq: &mut u8) -> u8 {
    // Sequence 0 is used by unsolicited headset button events; skip it.
    *seq = (*seq + 1) & 0x1F;
    if *seq == 0 {
        *seq = 1;
    }
    *seq
}

fn xor_checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &byte| acc ^ byte)
}

/// Builds a 64-byte GET request frame with report ID `0x02` and XOR checksum.
fn build_get_frame(seq: u8, domain: u8, cmd: u8) -> [u8; REPORT_LENGTH] {
    let mut frame = [0u8; REPORT_LENGTH];
    frame[0] = REPORT_ID;
    frame[2] = 0x60 | (seq & 0x1F);
    frame[6] = 4;
    frame[9] = domain;
    frame[10] = cmd;
    frame[12] = 0;
    frame[62] = xor_checksum(&frame[..62]);
    frame
}

/// Parses a raw HID input report, with or without the leading report ID byte.
fn parse_reply(raw: &[u8]) -> Option<HeadsetReply> {
    let mut frame = [0u8; REPORT_LENGTH];
    if raw.len() >= REPORT_LENGTH && raw[0] == REPORT_ID {
        frame.copy_from_slice(&raw[..REPORT_LENGTH]);
    } else if raw.len() == REPORT_BODY_LENGTH {
        frame[0] = REPORT_ID;
        frame[1..].copy_from_slice(raw);
    } else {
        return None;
    }

    let body_xor = xor_checksum(&frame[1..62]);
    if frame[62] != body_xor && frame[62] != (body_xor ^ REPORT_ID) {
        return None;
    }

    let count = usize::from(frame[12]);
    if count > MAX_PAYLOAD_LEN || usize::from(frame[6]) != 4 + count {
        return None;
    }

    Some(HeadsetReply {
        status: frame[1],
        seq: frame[2] & 0x1F,
        domain: frame[9],
        cmd: frame[10],
        ack: frame[11] == 0x01,
        payload: frame[13..13 + count].to_vec(),
    })
}

fn exchange(
    handle: &HidDevice,
    seq_state: &mut u8,
    domain: u8,
    cmd: u8,
    allow_rf_domain: bool,
) -> Result<HeadsetReply> {
    let mut attempt = 1;
    loop {
        let seq = next_seq(seq_state);
        let frame = build_get_frame(seq, domain, cmd);
        handle
            .write(&frame)
            .context("writing headset command failed")?;

        let reply = read_matching_reply(handle, seq, domain, cmd, allow_rf_domain)?;
        match reply.status {
            STATUS_OK if reply.ack => return Ok(reply),
            STATUS_OK => bail!("headset reply was not acknowledged"),
            STATUS_BUSY if attempt < MAX_ATTEMPTS => {
                thread::sleep(RETRY_DELAY);
                attempt += 1;
            }
            STATUS_TIMEOUT => bail!("headset did not respond (powered off or out of range)"),
            STATUS_UNSUPPORTED => bail!("headset command 0x{cmd:02X} is not supported"),
            other => bail!("headset answered with status 0x{other:02X}"),
        }
    }
}

fn read_matching_reply(
    handle: &HidDevice,
    seq: u8,
    domain: u8,
    cmd: u8,
    allow_rf_domain: bool,
) -> Result<HeadsetReply> {
    let deadline = Instant::now() + REPLY_TIMEOUT;
    let mut buf = [0u8; REPORT_LENGTH];

    loop {
        let remaining_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        if remaining_ms == 0 {
            bail!("timed out waiting for headset reply");
        }
        let timeout_ms = i32::try_from(remaining_ms).unwrap_or(i32::MAX);
        let count = handle
            .read_timeout(&mut buf, timeout_ms)
            .context("reading headset reply failed")?;
        if count == 0 {
            bail!("timed out waiting for headset reply");
        }

        if let Some(reply) = parse_reply(&buf[..count])
            && reply.answers(seq, domain, cmd, allow_rf_domain)
        {
            return Ok(reply);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CMD_BATTERY, CMD_CHARGING, DOMAIN_LOCAL, DOMAIN_RF, REPORT_ID, REPORT_LENGTH, STATUS_OK,
        USAGE_PAGE_FALLBACK, USAGE_PAGE_VENDOR, USAGE_VENDOR, build_get_frame, collection_rank,
        lookup, next_seq, parse_reply, xor_checksum,
    };

    fn make_reply(seq: u8, domain: u8, cmd: u8, status: u8, data: &[u8]) -> [u8; REPORT_LENGTH] {
        let mut frame = [0u8; REPORT_LENGTH];
        frame[0] = REPORT_ID;
        frame[1] = status;
        frame[2] = 0x60 | (seq & 0x1F);
        frame[6] = 4 + u8::try_from(data.len()).expect("short test payload");
        frame[8] = 0x80;
        frame[9] = domain;
        frame[10] = cmd;
        frame[11] = 0x01;
        frame[12] = u8::try_from(data.len()).expect("short test payload");
        frame[13..13 + data.len()].copy_from_slice(data);
        frame[62] = xor_checksum(&frame[1..62]);
        frame
    }

    #[test]
    fn known_blackshark_pids_are_found() {
        let wireless = lookup(0x0565).expect("wireless BlackShark V2 HS");
        assert!(!wireless.wired);
        let wired = lookup(0x056E).expect("wired BlackShark V2 HS");
        assert!(wired.wired);
        assert_eq!(lookup(0x00BF), None);
    }

    #[test]
    fn only_vendor_control_collections_are_accepted() {
        assert_eq!(collection_rank(USAGE_PAGE_VENDOR, USAGE_VENDOR), Some(0));
        assert_eq!(collection_rank(USAGE_PAGE_FALLBACK, 0x0001), Some(1));
        assert_eq!(collection_rank(0x000B, 0x0005), None);
        assert_eq!(collection_rank(0x000C, 0x0001), None);
        assert_eq!(collection_rank(0xFF13, 0x0001), None);
    }

    #[test]
    fn get_frame_matches_protocol_layout_and_checksum() {
        let frame = build_get_frame(2, DOMAIN_RF, CMD_BATTERY);
        assert_eq!(frame[0], REPORT_ID);
        assert_eq!(frame[2], 0x62);
        assert_eq!(frame[6], 4);
        assert_eq!(frame[9], DOMAIN_RF);
        assert_eq!(frame[10], CMD_BATTERY);
        assert_eq!(frame[12], 0);
        assert_eq!(frame[62], xor_checksum(&frame[..62]));
        assert_eq!(frame[63], 0);
    }

    #[test]
    fn sequence_skips_zero_and_wraps_at_five_bits() {
        let mut seq = 30;
        assert_eq!(next_seq(&mut seq), 31);
        assert_eq!(next_seq(&mut seq), 1);
    }

    #[test]
    fn parses_reply_with_and_without_report_id() {
        let raw = make_reply(2, DOMAIN_RF, CMD_BATTERY, STATUS_OK, &[45]);
        let parsed = parse_reply(&raw).expect("valid reply");
        assert_eq!(parsed.status, STATUS_OK);
        assert_eq!(parsed.payload, vec![45]);
        assert!(parsed.ack);
        assert!(parsed.answers(2, DOMAIN_RF, CMD_BATTERY, false));
        assert!(!parsed.answers(3, DOMAIN_RF, CMD_BATTERY, false));
        assert!(!parsed.answers(2, DOMAIN_RF, CMD_CHARGING, false));
        assert_eq!(parse_reply(&raw[1..]), Some(parsed));
    }

    #[test]
    fn accepts_checksum_with_report_id_folded_in() {
        let mut raw = make_reply(3, DOMAIN_RF, CMD_CHARGING, STATUS_OK, &[1]);
        raw[62] ^= REPORT_ID;
        let parsed = parse_reply(&raw).expect("checksum with report id");
        assert_eq!(parsed.payload, vec![1]);
    }

    #[test]
    fn wired_request_accepts_rf_domain_reply() {
        let raw = make_reply(1, DOMAIN_RF, CMD_BATTERY, STATUS_OK, &[80]);
        let parsed = parse_reply(&raw).expect("valid reply");
        assert!(!parsed.answers(1, DOMAIN_LOCAL, CMD_BATTERY, false));
        assert!(parsed.answers(1, DOMAIN_LOCAL, CMD_BATTERY, true));
    }

    #[test]
    fn rejects_invalid_checksum_and_length() {
        let mut bad_crc = make_reply(1, DOMAIN_RF, CMD_BATTERY, STATUS_OK, &[50]);
        bad_crc[62] ^= 0xFF;
        assert_eq!(parse_reply(&bad_crc), None);

        let mut bad_len = make_reply(1, DOMAIN_RF, CMD_BATTERY, STATUS_OK, &[50]);
        bad_len[6] = 9;
        bad_len[62] = xor_checksum(&bad_len[1..62]);
        assert_eq!(parse_reply(&bad_len), None);

        assert_eq!(parse_reply(&[REPORT_ID, 0x02, 0x61]), None);
    }
}
