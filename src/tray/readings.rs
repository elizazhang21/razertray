//! The device list the tray shows, and which device the icon tracks.

use crate::model::{BatteryState, DeviceKey};

/// Empty polls in a row that still count as a short gap. The tray keeps the
/// last reading through them, because a sleeping wireless mouse often misses
/// a single poll.
const MAX_MISSED_POLLS: u32 = 3;

/// The latest readings and which device the tray icon displays.
#[derive(Debug, Default)]
pub(super) struct Readings {
    devices: Vec<BatteryState>,
    selected: Option<DeviceKey>,
    track_lowest: bool,
    missed_polls: u32,
}

/// What [`Readings::apply_poll`] did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PollUpdate {
    /// The poll was empty and counts as a short gap; nothing changed.
    Kept,
    /// The readings changed. `selection_changed` is true when the selected
    /// device changed too, so the config must be saved.
    Replaced { selection_changed: bool },
}

impl Readings {
    pub(super) fn new(selected: Option<DeviceKey>, track_lowest: bool) -> Self {
        Self {
            selected,
            track_lowest,
            ..Self::default()
        }
    }

    pub(super) fn devices(&self) -> &[BatteryState] {
        &self.devices
    }

    pub(super) fn selected_key(&self) -> Option<&DeviceKey> {
        self.selected.as_ref()
    }

    pub(super) const fn track_lowest(&self) -> bool {
        self.track_lowest
    }

    /// The device the tray icon should render right now.
    ///
    /// When `track_lowest` is enabled, picks the connected device with the
    /// lowest battery percentage (preferring non-charging devices on ties).
    pub(super) fn displayed(&self) -> Option<&BatteryState> {
        if self.track_lowest {
            return self
                .devices
                .iter()
                .min_by_key(|d| (d.percent.get(), d.charging));
        }
        let key = self.selected.as_ref()?;
        self.devices
            .iter()
            .find(|d| &d.key == key)
            .or_else(|| self.devices.first())
    }

    pub(super) fn select(&mut self, key: DeviceKey) {
        self.track_lowest = false;
        self.selected = Some(key);
    }

    pub(super) fn set_track_lowest(&mut self, enabled: bool) {
        self.track_lowest = enabled;
    }

    /// Takes the devices of a new poll.
    ///
    /// When the selected device is gone, the first device becomes selected,
    /// or none when the list is empty.
    pub(super) fn apply_poll(&mut self, devices: Vec<BatteryState>) -> PollUpdate {
        if devices.is_empty() && !self.devices.is_empty() {
            self.missed_polls += 1;
            if self.missed_polls < MAX_MISSED_POLLS {
                return PollUpdate::Kept;
            }
        }
        self.missed_polls = 0;
        self.devices = devices;

        let still_present = self
            .selected
            .as_ref()
            .is_some_and(|key| self.devices.iter().any(|d| &d.key == key));
        if still_present {
            return PollUpdate::Replaced {
                selection_changed: false,
            };
        }

        let first = self.devices.first().map(|d| d.key.clone());
        let selection_changed = first != self.selected;
        self.selected = first;
        PollUpdate::Replaced { selection_changed }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_MISSED_POLLS, PollUpdate, Readings};
    use crate::model::{BatteryState, DeviceKey, DeviceKind, Percent};

    fn reading(pid: u16, percent: u8, charging: bool) -> BatteryState {
        BatteryState {
            key: DeviceKey::new(pid, None),
            name: format!("Device {pid}"),
            pid,
            kind: DeviceKind::Mouse,
            percent: Percent::try_from(percent).expect("valid percent"),
            charging,
        }
    }

    #[test]
    fn missing_selection_falls_back_to_first_device() {
        let mut readings = Readings::new(Some(DeviceKey::new(0x0099, None)), false);

        let update = readings.apply_poll(vec![reading(1, 80, false), reading(2, 40, false)]);

        assert_eq!(
            update,
            PollUpdate::Replaced {
                selection_changed: true
            }
        );
        assert_eq!(readings.displayed().map(|d| d.pid), Some(1));
    }

    #[test]
    fn track_lowest_picks_lowest_battery_device() {
        let mut readings = Readings::new(Some(DeviceKey::new(1, None)), true);
        readings.apply_poll(vec![reading(1, 100, false), reading(2, 45, false)]);

        assert_eq!(readings.displayed().map(|d| d.pid), Some(2));

        readings.select(DeviceKey::new(1, None));
        assert!(!readings.track_lowest());
        assert_eq!(readings.displayed().map(|d| d.pid), Some(1));
    }

    #[test]
    fn track_lowest_prefers_non_charging_on_tie() {
        let mut readings = Readings::new(None, true);
        readings.apply_poll(vec![reading(1, 30, true), reading(2, 30, false)]);
        assert_eq!(readings.displayed().map(|d| d.pid), Some(2));
    }

    #[test]
    fn short_gaps_keep_the_last_reading() {
        let mut readings = Readings::new(None, false);
        readings.apply_poll(vec![reading(1, 50, false)]);

        for _ in 1..MAX_MISSED_POLLS {
            assert_eq!(readings.apply_poll(Vec::new()), PollUpdate::Kept);
            assert_eq!(readings.displayed().map(|d| d.pid), Some(1));
        }

        let update = readings.apply_poll(Vec::new());
        assert_eq!(
            update,
            PollUpdate::Replaced {
                selection_changed: true
            }
        );
        assert_eq!(readings.devices(), []);
        assert_eq!(readings.selected_key(), None);
    }

    #[test]
    fn empty_poll_without_readings_is_not_a_gap() {
        let mut readings = Readings::new(None, true);
        let update = readings.apply_poll(Vec::new());
        assert_eq!(
            update,
            PollUpdate::Replaced {
                selection_changed: false
            }
        );
    }
}
