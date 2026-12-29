//! The Windows tray app: icon, menu, low-battery toasts and the poll thread.

mod autostart;
mod icon;
mod menu;
mod notify;
mod readings;
mod worker;

use crate::APP_ID;
use crate::app::load_pid_cache;
use crate::config::AppConfig;
use crate::model::{BatteryState, PollResult};
use anyhow::{Context, Result};
use menu::{MenuAction, NO_DEVICES, TrayMenu};
use notify::Notifier;
use readings::{PollUpdate, Readings};
use std::path::{Path, PathBuf};
use tao::event::Event;
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tracing::{Level, event};
use tray_icon::menu::{MenuEvent, MenuId};
use tray_icon::{TrayIcon, TrayIconBuilder};
use worker::Worker;

/// Events sent to the tray's event loop from other threads.
#[derive(Debug)]
enum UserEvent {
    Menu(MenuId),
    Poll(PollResult),
}

/// Runs the tray app until the user picks "Exit".
pub(crate) fn run(mut cfg: AppConfig) -> Result<()> {
    let exe_path = std::env::current_exe().context("failed resolving executable path")?;
    apply_autostart(&exe_path, cfg.autostart);
    // Show the real state in the menu, in case applying the setting failed.
    match autostart::is_enabled() {
        Ok(enabled) => cfg.autostart = enabled,
        Err(err) => {
            event!(
                name: "autostart.read.failure",
                Level::WARN,
                exception.message = %format_args!("{err:#}"),
                "cannot read the autostart state: {{exception.message}}",
            );
        }
    }

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some({
        let proxy = proxy.clone();
        move |event: MenuEvent| {
            // Fails only when the event loop is gone.
            let _ = proxy.send_event(UserEvent::Menu(event.id));
        }
    }));

    let worker = Worker::spawn(proxy, load_pid_cache(), cfg.poll_interval());
    let menu = TrayMenu::new(&cfg)?;
    let icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu.root().clone()))
        .with_tooltip(APP_ID)
        .with_icon(icon::render(cfg.view_mode, None)?)
        .build()
        .context("failed creating tray icon")?;

    let mut app = TrayApp {
        readings: Readings::new(cfg.selected_device.clone()),
        notifier: Notifier::new(cfg.low_battery_threshold, cfg.low_battery_cooldown()),
        cfg,
        exe_path,
        menu,
        icon,
        worker,
    };

    event_loop.run(move |event, _target, control_flow| {
        *control_flow = match event {
            Event::UserEvent(UserEvent::Menu(id)) => app.on_menu(&id),
            Event::UserEvent(UserEvent::Poll(result)) => {
                app.on_poll(result);
                ControlFlow::Wait
            }
            _ => ControlFlow::Wait,
        };
    })
}

/// Tray state, owned by the event loop.
struct TrayApp {
    cfg: AppConfig,
    exe_path: PathBuf,
    menu: TrayMenu,
    icon: TrayIcon,
    readings: Readings,
    notifier: Notifier,
    worker: Worker,
}

impl TrayApp {
    fn on_menu(&mut self, id: &MenuId) -> ControlFlow {
        let Some(action) = self.menu.action(id) else {
            return ControlFlow::Wait;
        };

        match action {
            MenuAction::Refresh => self.worker.refresh(),
            MenuAction::Exit => {
                self.worker.stop();
                return ControlFlow::Exit;
            }
            MenuAction::ToggleAutostart => {
                self.cfg.autostart = self.menu.autostart_checked();
                apply_autostart(&self.exe_path, self.cfg.autostart);
                self.save_config();
            }
            MenuAction::ToggleViewMode => {
                self.cfg.view_mode = self.menu.view_mode();
                self.save_config();
                self.refresh_icon();
            }
            MenuAction::Select(key) => {
                self.menu.check_device(&key);
                self.readings.select(key.clone());
                self.cfg.selected_device = Some(key);
                self.save_config();
                self.refresh_icon();
            }
        }
        ControlFlow::Wait
    }

    fn on_poll(&mut self, result: PollResult) {
        for failure in &result.failures {
            event!(
                name: "poll.device.failure",
                Level::WARN,
                device.name = %failure.name,
                device.pid = %format_args!("{:04X}", failure.pid),
                exception.message = %format_args!("{:#}", failure.error),
                "no reading from {{device.name}}: {{exception.message}}",
            );
        }

        match self.readings.apply_poll(result.devices) {
            PollUpdate::Kept => {
                event!(
                    name: "poll.gap.kept",
                    Level::DEBUG,
                    "empty poll counted as a short gap, keeping the last reading",
                );
            }
            PollUpdate::Replaced { selection_changed } => {
                if selection_changed {
                    self.cfg.selected_device = self.readings.selected_key().cloned();
                    self.save_config();
                }
                if let Err(err) = self
                    .menu
                    .set_devices(self.readings.devices(), self.readings.selected_key())
                {
                    event!(
                        name: "menu.update.failure",
                        Level::WARN,
                        exception.message = %format_args!("{err:#}"),
                        "cannot update the device menu: {{exception.message}}",
                    );
                }
                self.refresh_icon();
                for device in self.readings.devices() {
                    self.notifier.notify_if_low(device);
                }
            }
        }
    }

    fn save_config(&self) {
        if let Err(err) = self.cfg.save() {
            event!(
                name: "config.save.failure",
                Level::WARN,
                exception.message = %format_args!("{err:#}"),
                "cannot save the config: {{exception.message}}",
            );
        }
    }

    /// Updates the icon, tooltip and status line for the selected device.
    fn refresh_icon(&mut self) {
        let selected = self.readings.selected();
        let status = selected.map_or_else(|| NO_DEVICES.to_owned(), status_text);
        let tooltip = tooltip_text(self.readings.devices(), selected);
        self.menu.set_status(&status);

        let result = icon::render(self.cfg.view_mode, selected)
            .and_then(|icon| Ok(self.icon.set_icon(Some(icon))?))
            .and_then(|()| Ok(self.icon.set_tooltip(Some(&tooltip))?));
        if let Err(err) = result {
            event!(
                name: "tray.icon.failure",
                Level::WARN,
                exception.message = %format_args!("{err:#}"),
                "cannot update the tray icon: {{exception.message}}",
            );
        }
    }
}

/// Windows caps tray icon tooltips at 127 UTF-16 code units.
const MAX_TOOLTIP_CHARS: usize = 127;

/// Tooltip showing every connected device when it fits, else the selected one.
fn tooltip_text(devices: &[BatteryState], selected: Option<&BatteryState>) -> String {
    if devices.len() > 1 {
        let joined = devices
            .iter()
            .map(status_text)
            .collect::<Vec<_>>()
            .join("\n");
        if joined.chars().count() <= MAX_TOOLTIP_CHARS {
            return joined;
        }
    }
    selected.map_or_else(|| NO_DEVICES.to_owned(), status_text)
}

/// Tooltip and status line, for example `Razer Viper: 76% (charging)`.
fn status_text(device: &BatteryState) -> String {
    let charging = if device.charging { " (charging)" } else { "" };
    format!("{}: {}{charging}", device.name, device.percent)
}

fn apply_autostart(exe_path: &Path, enabled: bool) {
    let result = if enabled {
        autostart::enable(exe_path)
    } else {
        autostart::disable()
    };
    if let Err(err) = result {
        event!(
            name: "autostart.apply.failure",
            Level::WARN,
            exception.message = %format_args!("{err:#}"),
            "cannot apply the autostart setting: {{exception.message}}",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_TOOLTIP_CHARS, NO_DEVICES, tooltip_text};
    use crate::model::{BatteryState, DeviceKey, Percent};

    fn device(pid: u16, name: &str, percent: u8, charging: bool) -> BatteryState {
        BatteryState {
            key: DeviceKey::new(pid, None),
            name: name.to_owned(),
            pid,
            percent: Percent::try_from(percent).expect("valid percent"),
            charging,
        }
    }

    #[test]
    fn tooltip_lists_all_devices_when_they_fit() {
        let mouse = device(0x00BF, "Razer Deathadder V4 Pro Wireless", 100, false);
        let headset = device(0x0565, "Razer BlackShark V2 HyperSpeed Wireless", 45, false);
        let tip = tooltip_text(&[mouse.clone(), headset], Some(&mouse));
        assert_eq!(
            tip,
            "Razer Deathadder V4 Pro Wireless: 100%\nRazer BlackShark V2 HyperSpeed Wireless: 45%"
        );
        assert!(tip.chars().count() <= MAX_TOOLTIP_CHARS);
    }

    #[test]
    fn tooltip_falls_back_to_selected_when_combined_exceeds_limit() {
        let devices: Vec<BatteryState> = (0..5)
            .map(|i| device(i, "Razer Very Long Peripheral Device Name", 50, true))
            .collect();
        let tip = tooltip_text(&devices, devices.first());
        assert_eq!(
            tip,
            "Razer Very Long Peripheral Device Name: 50% (charging)"
        );
    }

    #[test]
    fn tooltip_shows_placeholder_when_empty() {
        assert_eq!(tooltip_text(&[], None), NO_DEVICES);
    }
}
