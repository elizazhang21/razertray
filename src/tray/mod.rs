//! The Windows tray app: crisp HiDPI icon, Win11 flyout card, flat menu, and toasts.

mod autostart;
#[cfg(target_os = "windows")]
mod flyout;
#[cfg(target_os = "windows")]
mod gdiplus;
mod icon;
mod menu;
mod notify;
mod readings;
mod worker;

use crate::APP_ID;
use crate::app::load_pid_cache;
use crate::config::{AppConfig, ViewMode};
use crate::model::{BatteryState, DeviceKey, PollResult};
use anyhow::{Context, Result};
#[cfg(target_os = "windows")]
use flyout::{FlyoutAction, FlyoutSnapshot, FlyoutWindow, step_threshold};
use menu::{MenuAction, NO_DEVICES, TrayMenu};
use notify::Notifier;
use readings::{PollUpdate, Readings};
use std::path::{Path, PathBuf};
use tao::event::Event;
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tracing::{Level, event};
use tray_icon::menu::{MenuEvent, MenuId};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use worker::Worker;

/// Events sent to the tray's event loop from other threads or the flyout window.
#[derive(Debug)]
enum UserEvent {
    Menu(MenuId),
    TrayLeftClick,
    #[cfg(target_os = "windows")]
    Flyout(FlyoutAction),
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
            let _ = proxy.send_event(UserEvent::Menu(event.id));
        }
    }));
    TrayIconEvent::set_event_handler(Some({
        let proxy = proxy.clone();
        move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = proxy.send_event(UserEvent::TrayLeftClick);
            }
        }
    }));

    let readings = Readings::new(cfg.selected_device.clone(), cfg.track_lowest);
    #[cfg(target_os = "windows")]
    let flyout = match FlyoutWindow::new(proxy.clone(), make_snapshot(&readings, &cfg)) {
        Ok(window) => Some(window),
        Err(err) => {
            event!(
                name: "flyout.init.failure",
                Level::WARN,
                exception.message = %format_args!("{err:#}"),
                "cannot create flyout window: {{exception.message}}",
            );
            None
        }
    };

    let worker = Worker::spawn(proxy, load_pid_cache(), cfg.poll_interval());
    let menu = TrayMenu::new(&cfg)?;
    let icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu.root().clone()))
        .with_menu_on_left_click(false)
        .with_tooltip(APP_ID)
        .with_icon(icon::render(cfg.view_mode, None)?)
        .build()
        .context("failed creating tray icon")?;

    let mut app = TrayApp {
        notifier: Notifier::new(cfg.low_battery_threshold, cfg.low_battery_cooldown()),
        readings,
        cfg,
        exe_path,
        menu,
        icon,
        #[cfg(target_os = "windows")]
        flyout,
        worker,
    };

    event_loop.run(move |event, _target, control_flow| {
        *control_flow = match event {
            Event::UserEvent(UserEvent::Menu(id)) => app.on_menu(&id),
            Event::UserEvent(UserEvent::TrayLeftClick) => {
                app.on_left_click();
                ControlFlow::Wait
            }
            #[cfg(target_os = "windows")]
            Event::UserEvent(UserEvent::Flyout(action)) => app.on_flyout(action),
            Event::UserEvent(UserEvent::Poll(result)) => {
                app.on_poll(result);
                ControlFlow::Wait
            }
            _ => ControlFlow::Wait,
        };
    })
}

#[cfg(target_os = "windows")]
fn make_snapshot(readings: &Readings, cfg: &AppConfig) -> FlyoutSnapshot {
    FlyoutSnapshot {
        devices: readings.devices().to_vec(),
        displayed_key: readings.displayed().map(|d| d.key.clone()),
        track_lowest: readings.track_lowest(),
        view_mode: cfg.view_mode,
        low_battery_threshold: cfg.low_battery_threshold,
        autostart: cfg.autostart,
    }
}

/// Tray state, owned by the event loop.
struct TrayApp {
    cfg: AppConfig,
    exe_path: PathBuf,
    menu: TrayMenu,
    icon: TrayIcon,
    #[cfg(target_os = "windows")]
    flyout: Option<FlyoutWindow>,
    readings: Readings,
    notifier: Notifier,
    worker: Worker,
}

impl TrayApp {
    fn on_left_click(&self) {
        #[cfg(target_os = "windows")]
        if let Some(flyout) = &self.flyout {
            flyout.toggle();
        }
    }

    #[cfg(target_os = "windows")]
    fn on_flyout(&mut self, action: FlyoutAction) -> ControlFlow {
        match action {
            FlyoutAction::SelectDevice(key) => self.select_device(key),
            FlyoutAction::ToggleTrackLowest => {
                self.set_track_lowest(!self.cfg.track_lowest);
            }
            FlyoutAction::ToggleViewMode => {
                let next = match self.cfg.view_mode {
                    ViewMode::Text => ViewMode::Icon,
                    ViewMode::Icon => ViewMode::Text,
                };
                self.set_view_mode(next);
            }
            FlyoutAction::StepThreshold(delta) => {
                let next = step_threshold(self.cfg.low_battery_threshold, delta);
                self.cfg.low_battery_threshold = next;
                self.notifier.set_threshold(next);
                self.save_config();
                self.sync_ui();
            }
            FlyoutAction::ToggleAutostart => {
                self.set_autostart(!self.cfg.autostart);
            }
            FlyoutAction::Refresh => self.worker.refresh(),
            FlyoutAction::Exit => {
                if let Some(flyout) = &self.flyout {
                    flyout.hide();
                }
                self.worker.stop();
                return ControlFlow::Exit;
            }
        }
        ControlFlow::Wait
    }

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
            MenuAction::ToggleTrackLowest => {
                let enabled = self.menu.track_lowest_checked();
                self.set_track_lowest(enabled);
            }
            MenuAction::ToggleAutostart => {
                let enabled = self.menu.autostart_checked();
                self.set_autostart(enabled);
            }
            MenuAction::ToggleViewMode => {
                let mode = self.menu.view_mode();
                self.set_view_mode(mode);
            }
            MenuAction::Select(key) => self.select_device(key),
        }
        ControlFlow::Wait
    }

    fn select_device(&mut self, key: DeviceKey) {
        self.readings.select(key.clone());
        self.cfg.selected_device = Some(key);
        self.cfg.track_lowest = false;
        self.save_config();
        self.sync_ui();
    }

    fn set_track_lowest(&mut self, enabled: bool) {
        self.readings.set_track_lowest(enabled);
        self.cfg.track_lowest = enabled;
        self.save_config();
        self.sync_ui();
    }

    fn set_view_mode(&mut self, mode: ViewMode) {
        self.cfg.view_mode = mode;
        self.save_config();
        self.sync_ui();
    }

    fn set_autostart(&mut self, enabled: bool) {
        self.cfg.autostart = enabled;
        apply_autostart(&self.exe_path, enabled);
        self.save_config();
        self.sync_ui();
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
                let displayed_key = self.readings.displayed().map(|d| d.key.clone());
                if let Err(err) = self
                    .menu
                    .set_devices(self.readings.devices(), displayed_key.as_ref())
                {
                    event!(
                        name: "menu.update.failure",
                        Level::WARN,
                        exception.message = %format_args!("{err:#}"),
                        "cannot update the device menu: {{exception.message}}",
                    );
                }
                self.sync_ui();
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

    /// Synchronizes tray icon, tooltip, context menu checkmarks, and flyout card.
    fn sync_ui(&mut self) {
        let displayed = self.readings.displayed();
        let displayed_key = displayed.map(|d| &d.key);
        self.menu.sync_checks(&self.cfg);
        self.menu.check_device(displayed_key);

        let tooltip = tooltip_text(self.readings.devices(), displayed);
        let result = icon::render(self.cfg.view_mode, displayed)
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

        #[cfg(target_os = "windows")]
        if let Some(flyout) = &self.flyout {
            flyout.update(make_snapshot(&self.readings, &self.cfg));
        }
    }
}

/// Windows caps tray icon tooltips at 127 UTF-16 code units.
const MAX_TOOLTIP_CHARS: usize = 127;

/// Tooltip showing every connected device when it fits, else the displayed one.
fn tooltip_text(devices: &[BatteryState], displayed: Option<&BatteryState>) -> String {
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
    displayed.map_or_else(|| NO_DEVICES.to_owned(), status_text)
}

/// Concise one-line device status, for example `DeathAdder V4 Pro: 100%`.
fn status_text(device: &BatteryState) -> String {
    let charging = if device.charging { " (充电中)" } else { "" };
    format!("{}: {}{charging}", device.display_name(), device.percent)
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
    use crate::model::{BatteryState, DeviceKey, DeviceKind, Percent};

    fn device(pid: u16, kind: DeviceKind, name: &str, percent: u8, charging: bool) -> BatteryState {
        BatteryState {
            key: DeviceKey::new(pid, None),
            name: name.to_owned(),
            pid,
            kind,
            percent: Percent::try_from(percent).expect("valid percent"),
            charging,
        }
    }

    #[test]
    fn tooltip_lists_all_devices_when_they_fit() {
        let mouse = device(
            0x00BF,
            DeviceKind::Mouse,
            "Razer Deathadder V4 Pro Wireless",
            100,
            false,
        );
        let headset = device(
            0x0565,
            DeviceKind::Headset,
            "Razer BlackShark V2 HyperSpeed Wireless",
            45,
            false,
        );
        let tip = tooltip_text(&[mouse.clone(), headset], Some(&mouse));
        assert_eq!(
            tip,
            "DeathAdder V4 Pro: 100%\nBlackShark V2 HyperSpeed: 45%"
        );
        assert!(tip.chars().count() <= MAX_TOOLTIP_CHARS);
    }

    #[test]
    fn tooltip_falls_back_to_displayed_when_combined_exceeds_limit() {
        let devices: Vec<BatteryState> = (0..5)
            .map(|i| {
                device(
                    i,
                    DeviceKind::Mouse,
                    "Razer Very Long Peripheral Device Name",
                    50,
                    true,
                )
            })
            .collect();
        let tip = tooltip_text(&devices, devices.first());
        assert_eq!(tip, "Very Long Peripheral Device Name: 50% (充电中)");
    }

    #[test]
    fn tooltip_shows_placeholder_when_empty() {
        assert_eq!(tooltip_text(&[], None), NO_DEVICES);
    }
}
