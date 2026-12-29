//! The tray's right-click context menu.
//!
//! Every connected Razer device is listed directly at the top of the menu
//! without a nested submenu, so a single click shows all battery levels.

use crate::config::{AppConfig, ViewMode};
use crate::model::{BatteryState, DeviceKey, DeviceKind};
use anyhow::Result;
use tray_icon::menu::{CheckMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem};

/// Status text when no device is connected.
pub(super) const NO_DEVICES: &str = "未检测到在线的雷蛇设备";

/// A menu click, resolved to what the user asked for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum MenuAction {
    Refresh,
    ToggleTrackLowest,
    ToggleViewMode,
    ToggleAutostart,
    Exit,
    Select(DeviceKey),
}

pub(super) struct TrayMenu {
    root: Menu,
    device_item_count: usize,
    track_lowest: CheckMenuItem,
    view_mode: CheckMenuItem,
    autostart: CheckMenuItem,
    refresh: MenuItem,
    exit: MenuItem,
    devices: Vec<(CheckMenuItem, DeviceKey)>,
}

impl TrayMenu {
    pub(super) fn new(cfg: &AppConfig) -> Result<Self> {
        let placeholder = MenuItem::new(NO_DEVICES, false, None);
        let track_lowest = CheckMenuItem::new("自动显示最低电量", true, cfg.track_lowest, None);
        let view_mode =
            CheckMenuItem::new("托盘显示数字", true, cfg.view_mode == ViewMode::Text, None);
        let autostart = CheckMenuItem::new("开机自启", true, cfg.autostart, None);
        let refresh = MenuItem::new("立即刷新", true, None);
        let exit = MenuItem::new("退出", true, None);

        let root = Menu::new();
        root.append_items(&[
            &placeholder,
            &PredefinedMenuItem::separator(),
            &track_lowest,
            &view_mode,
            &autostart,
            &refresh,
            &PredefinedMenuItem::separator(),
            &exit,
        ])?;

        Ok(Self {
            root,
            device_item_count: 1,
            track_lowest,
            view_mode,
            autostart,
            refresh,
            exit,
            devices: Vec::new(),
        })
    }

    pub(super) fn root(&self) -> &Menu {
        &self.root
    }

    /// Resolves a clicked menu ID. `None` for IDs that are not actions.
    pub(super) fn action(&self, id: &MenuId) -> Option<MenuAction> {
        if id == self.refresh.id() {
            Some(MenuAction::Refresh)
        } else if id == self.track_lowest.id() {
            Some(MenuAction::ToggleTrackLowest)
        } else if id == self.view_mode.id() {
            Some(MenuAction::ToggleViewMode)
        } else if id == self.autostart.id() {
            Some(MenuAction::ToggleAutostart)
        } else if id == self.exit.id() {
            Some(MenuAction::Exit)
        } else {
            self.devices
                .iter()
                .find(|(item, _)| item.id() == id)
                .map(|(_, key)| MenuAction::Select(key.clone()))
        }
    }

    // The menu library toggles a check item before it reports the click, so
    // these read the state after the click.

    pub(super) fn track_lowest_checked(&self) -> bool {
        self.track_lowest.is_checked()
    }

    pub(super) fn view_mode(&self) -> ViewMode {
        if self.view_mode.is_checked() {
            ViewMode::Text
        } else {
            ViewMode::Icon
        }
    }

    pub(super) fn autostart_checked(&self) -> bool {
        self.autostart.is_checked()
    }

    /// Syncs check marks when settings are changed from the flyout card.
    pub(super) fn sync_checks(&self, cfg: &AppConfig) {
        self.track_lowest.set_checked(cfg.track_lowest);
        self.view_mode.set_checked(cfg.view_mode == ViewMode::Text);
        self.autostart.set_checked(cfg.autostart);
    }

    /// Replaces the top-level device entries directly at the top of the menu.
    pub(super) fn set_devices(
        &mut self,
        devices: &[BatteryState],
        displayed: Option<&DeviceKey>,
    ) -> Result<()> {
        for _ in 0..self.device_item_count {
            let _ = self.root.remove_at(0);
        }
        self.devices.clear();

        if devices.is_empty() {
            let placeholder = MenuItem::new(NO_DEVICES, false, None);
            self.root.insert(&placeholder, 0)?;
            self.device_item_count = 1;
            return Ok(());
        }

        for (idx, device) in devices.iter().enumerate() {
            let checked = Some(&device.key) == displayed;
            let id = format!("device:{}", device.key);
            let item = CheckMenuItem::with_id(id, device_label(device), true, checked, None);
            self.root.insert(&item, idx)?;
            self.devices.push((item, device.key.clone()));
        }
        self.device_item_count = devices.len();
        Ok(())
    }

    /// Updates which device carries the check mark.
    pub(super) fn check_device(&self, displayed: Option<&DeviceKey>) {
        for (item, key) in &self.devices {
            item.set_checked(Some(key) == displayed);
        }
    }
}

fn device_label(device: &BatteryState) -> String {
    let tag = match device.kind {
        DeviceKind::Mouse => "鼠标",
        DeviceKind::Headset => "耳机",
    };
    let charging = if device.charging { " · 充电中" } else { "" };
    format!(
        "[{tag}] {}   {}{charging}",
        device.display_name(),
        device.percent
    )
}

#[cfg(test)]
mod tests {
    use super::device_label;
    use crate::model::{BatteryState, DeviceKey, DeviceKind, Percent};

    #[test]
    fn device_label_shows_kind_name_percent_and_charging() {
        let mut mouse = BatteryState {
            key: DeviceKey::new(0x00BF, None),
            name: "Razer Deathadder V4 Pro Wireless".to_owned(),
            pid: 0x00BF,
            kind: DeviceKind::Mouse,
            percent: Percent::try_from(100).expect("valid percent"),
            charging: false,
        };
        assert_eq!(device_label(&mouse), "[鼠标] DeathAdder V4 Pro   100%");
        mouse.charging = true;
        assert_eq!(
            device_label(&mouse),
            "[鼠标] DeathAdder V4 Pro   100% · 充电中"
        );
    }
}
