//! The exclusive picker reuses the settings output popover's glass, clipping,
//! scroll and dismissal. Its model and actions never touch the normal device.
use super::*;
use crate::am_exclusive::{drivers, ExclusiveRuntimePhase};

#[derive(Default)]
pub(super) struct ExclusivePicker {
    pub exclusive: bool,
    pub drivers: Vec<drivers::Driver>,
    pub focus: Option<usize>,
    loaded: bool,
    reveal_focus: bool,
}

impl ExclusivePicker {
    pub fn ensure_drivers(&mut self) {
        if !self.loaded {
            self.refresh();
        }
    }

    fn refresh(&mut self) {
        if !crate::am_exclusive::ASIO_AVAILABLE {
            self.drivers.clear();
            self.loaded = true;
            return;
        }
        // UI tests supply registration fixtures. Never consult the machine in a test.
        #[cfg(not(test))]
        {
            self.drivers = drivers::enumerate();
        }
        self.loaded = true;
    }

    fn open(&mut self, endpoint: &str) {
        self.refresh();
        self.exclusive = true;
        self.focus = Some(self.drivers.iter().position(|d| d.endpoint == endpoint)
            .map_or(0, |i| i + 1));
        self.reveal_focus = true;
    }

    pub fn reveal(&mut self, list_h: f32, first: f32, gap: f32, stride: f32, scroll: f32) -> f32 {
        if !std::mem::take(&mut self.reveal_focus) {
            return scroll;
        }
        let Some(i) = self.focus else { return scroll };
        if i == 0 {
            return 0.0;
        }
        let y = first + gap + (i - 1) as f32 * stride;
        scroll.min(y).max(y + stride - list_h)
    }

    pub fn pointer_moved(&mut self) {
        self.focus = None;
        self.reveal_focus = false;
    }
}

impl AppUi {
    pub(super) const EXCLUSIVE_VOLUME_NOTE: &'static str =
        "请先调低 DAC 音量，软件音量和系统静音可能无效";
    pub(super) const EXCLUSIVE_VOLUME_SHORT: &'static str = "请用 DAC 调节音量";

    pub(super) fn exclusive_release_failed(&self) -> bool {
        let st = &self.am_exclusive_status;
        st.phase == ExclusiveRuntimePhase::FailedOff
            && st.last_error_code == crate::am_exclusive::WIRE_ERR_ENDPOINT_RELEASE_FAILED
    }

    pub(super) fn exclusive_volume_caution(&self) -> bool {
        let st = &self.am_exclusive_status;
        self.effective_playing_backend() == PlaybackBackend::AppleMusicNative
            && !st.external_broker
            && (matches!(st.phase, ExclusiveRuntimePhase::Active | ExclusiveRuntimePhase::DisablePending)
                || self.exclusive_release_failed()
                || (self.settings.am_exclusive_enabled && st.phase != ExclusiveRuntimePhase::FailedOff))
    }

    pub(super) fn exclusive_picker_open(&self) -> bool {
        self.show_output_device_popover && self.exclusive_picker.exclusive
    }

    pub(super) fn can_select_exclusive_device(&self) -> bool {
        self.settings.playback_backend == PlaybackBackend::AppleMusicNative
            && !self.settings.am_exclusive_enabled
            && !self.am_exclusive_status.desired_enabled
            && !self.am_exclusive_status.external_broker
            && !self.exclusive_release_failed()
            && matches!(self.am_exclusive_status.phase,
                ExclusiveRuntimePhase::Off | ExclusiveRuntimePhase::FailedOff)
    }

    pub(super) fn exclusive_title(&self) -> &'static str {
        if self.settings.am_exclusive_endpoint.is_empty() {
            "WASAPI 独占输出"
        } else if !crate::am_exclusive::ASIO_AVAILABLE {
            "独占输出"
        } else {
            "ASIO 独占输出"
        }
    }

    pub(super) fn exclusive_device_label(&self) -> String {
        let endpoint = &self.settings.am_exclusive_endpoint;
        if endpoint.is_empty() {
            return "WASAPI · 系统默认".into();
        }
        if !crate::am_exclusive::ASIO_AVAILABLE {
            return "此版本不支持 ASIO，请改用 WASAPI".into();
        }
        match self.exclusive_picker.drivers.iter().find(|d| &d.endpoint == endpoint) {
            Some(d) => format!("ASIO · {}", d.name),
            None => "ASIO · 驱动不可用".into(),
        }
    }

    // Keep failures and pending release legible. The off state already has
    // the full pre-flight notice, and the running switch keeps its format.
    pub(super) fn exclusive_switch_summary(&self) -> (String, Color) {
        let (status, color) = self.am_exclusive_status_summary();
        let st = &self.am_exclusive_status;
        if self.settings.am_exclusive_enabled && !st.external_broker
            && st.last_error_text.trim().is_empty()
            && !matches!(st.phase, ExclusiveRuntimePhase::FailedOff | ExclusiveRuntimePhase::DisablePending)
        {
            return (format!("{} · {}", i18n::ui_label(&status),
                i18n::ui_label(Self::EXCLUSIVE_VOLUME_SHORT)), color);
        }
        (status, color)
    }

    // The player menu also lists the normal output. Name the selected ASIO
    // driver by its own switch, keeping the full status for errors and release.
    pub(super) fn exclusive_menu_summary(&self) -> (String, Color) {
        let (status, color) = self.exclusive_switch_summary();
        let st = &self.am_exclusive_status;
        if self.settings.am_exclusive_endpoint.is_empty() || st.external_broker
            || !matches!(st.phase, ExclusiveRuntimePhase::Active | ExclusiveRuntimePhase::Off)
        {
            return (status, color);
        }
        let Some(driver) = self.exclusive_picker.drivers.iter()
            .find(|d| d.endpoint == self.settings.am_exclusive_endpoint)
        else {
            return (status, color);
        };
        let mut name: String = driver.name.chars().take(20).collect();
        if name.len() < driver.name.len() {
            name.push('…');
        }
        name.push('\n');
        name.push_str(&i18n::ui_label(&status));
        (name, color)
    }

    pub(super) fn toggle_device_picker(&mut self, exclusive: bool) {
        if self.show_output_device_popover && exclusive == self.exclusive_picker.exclusive {
            self.show_output_device_popover = false;
            return;
        }
        if exclusive {
            if !self.can_select_exclusive_device() {
                return;
            }
            self.exclusive_picker.open(&self.settings.am_exclusive_endpoint);
        } else {
            self.exclusive_picker.exclusive = false;
            self.refresh_output_devices_if_stale();
        }
        self.show_output_device_popover = true;
        self.show_queue_popover = false;
        self.show_more_popover = false;
        self.show_sidebar_footer_popover = false;
        self.context_menu = None;
        self.output_device_scroll_y = 0.0;
        self.output_device_scroll_target_y = 0.0;
        self.output_device_scroll_vel_y = 0.0;
        Self::trigger_open_spring(
            &mut self.output_device_popover_open_spring,
            self.settings.reduce_motion,
        );
    }

    pub(super) fn select_exclusive_device(&mut self, endpoint: String) {
        if !self.exclusive_picker_open() {
            return;
        }
        self.show_output_device_popover = false;
        if !self.can_select_exclusive_device() || self.settings.am_exclusive_endpoint == endpoint {
            return;
        }
        if !endpoint.is_empty() {
            if !crate::am_exclusive::ASIO_AVAILABLE {
                return;
            }
            // A driver may have disappeared after the popover was drawn.
            self.exclusive_picker.refresh();
            if !self.exclusive_picker.drivers.iter().any(|d| d.endpoint == endpoint) {
                self.set_banner("未找到该 ASIO 驱动，请重新选择设备".into(), true);
                return;
            }
        }
        self.settings.am_exclusive_endpoint = endpoint;
        self.sync_am_exclusive_config();
        if self.wake_hwnd != 0 {
            self.save_settings();
        }
    }

    pub(super) fn exclusive_device_key(&mut self, vk: u16, shift: bool) -> bool {
        if !self.exclusive_picker_open() {
            return false;
        }
        let picker = &mut self.exclusive_picker;
        let last = picker.drivers.len();
        let at = picker.focus.unwrap_or_else(|| {
            picker.drivers.iter().position(|d| d.endpoint == self.settings.am_exclusive_endpoint)
                .map_or(0, |i| i + 1)
        });
        let next = match vk {
            0x09 if shift => if at == 0 { last } else { at - 1 },
            0x09 => (at + 1) % (last + 1),
            0x25 | 0x26 => at.saturating_sub(1),
            0x27 | 0x28 => (at + 1).min(last),
            0x21 => at.saturating_sub(5),
            0x22 => (at + 5).min(last),
            0x24 => 0,
            0x23 => last,
            _ => return false,
        };
        picker.focus = Some(next);
        picker.reveal_focus = true;
        true
    }

    pub(super) fn exclusive_device_char(&mut self, ch: char) -> bool {
        if !self.exclusive_picker_open() {
            return false;
        }
        if matches!(ch, '\r' | ' ') {
            let endpoint = match self.exclusive_picker.focus {
                Some(0) => Some(String::new()),
                Some(i) => self.exclusive_picker.drivers.get(i - 1).map(|d| d.endpoint.clone()),
                None => None,
            };
            if let Some(endpoint) = endpoint {
                self.execute_action(UiAction::SelectAmExclusiveEndpoint(endpoint));
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MOCK: &str = "asio:{12345678-CAFE-4321-ABCD-0123456789AB}";

    #[test]
    fn exclusive_endpoint_failed_release_blocks_reenable_and_stale_selection() {
        let _sandbox = crate::paths::ScopedTestDataDir::temp_unique("exclusive_release_failed");
        let mut ui = AppUi::new(0);
        ui.settings.playback_backend = PlaybackBackend::AppleMusicNative;
        ui.settings.am_exclusive_enabled = false;
        ui.settings.am_exclusive_endpoint = MOCK.into();
        ui.am_exclusive_status = Default::default();
        ui.execute_action(UiAction::ToggleAmExclusiveEndpointPopover);
        assert!(ui.exclusive_picker_open());
        let before = serde_json::to_value(&ui.settings).unwrap();
        ui.am_exclusive_status.phase = ExclusiveRuntimePhase::FailedOff;
        ui.am_exclusive_status.last_error_code = crate::am_exclusive::WIRE_ERR_ENDPOINT_RELEASE_FAILED;
        assert!(!ui.can_select_exclusive_device());
        assert_eq!(ui.am_exclusive_status_summary().0,
            crate::am_exclusive::localize_error_category(ui.am_exclusive_status.last_error_code, 0));
        ui.am_exclusive_status.last_error_text = "release test".into();
        ui.am_exclusive_status.external_broker = true;
        assert_eq!(ui.exclusive_menu_summary().0, "release test");
        ui.am_exclusive_status.external_broker = false;
        ui.execute_action(UiAction::SelectAmExclusiveEndpoint(String::new()));
        ui.execute_action(UiAction::ToggleAmExclusiveEndpointPopover);
        assert!(!ui.exclusive_picker_open());
        ui.execute_action(UiAction::ToggleAmExclusiveMode);
        assert!(ui.banner_text.as_ref().is_some_and(|(msg, err, _)| *err && msg == "release test"));
        assert_eq!(serde_json::to_value(&ui.settings).unwrap(), before);

        // Other startup failures do not leave an endpoint held.
        ui.am_exclusive_status.last_error_code = crate::am_exclusive::WIRE_ERR_DEVICE_IN_USE;
        assert!(ui.can_select_exclusive_device());
    }

    #[test]
    fn exclusive_endpoint_volume_notice_respects_the_current_source_and_release() {
        let _sandbox = crate::paths::ScopedTestDataDir::temp_unique("exclusive_volume_notice");
        let mut ui = AppUi::new(0);
        ui.settings.playback_backend = PlaybackBackend::AppleMusicNative;
        ui.settings.am_exclusive_enabled = false;
        ui.settings.am_exclusive_endpoint.clear();
        ui.am_exclusive_status = Default::default();
        assert_eq!(ui.exclusive_menu_summary().0, AppUi::EXCLUSIVE_VOLUME_NOTE);
        assert!(!ui.exclusive_volume_caution());
        ui.settings.am_exclusive_enabled = true;
        ui.am_exclusive_status.phase = ExclusiveRuntimePhase::WaitingForStream;
        assert!(ui.exclusive_volume_caution());
        ui.am_exclusive_status.phase = ExclusiveRuntimePhase::Active;
        ui.am_exclusive_status.format_text = "WASAPI / 24-bit / 96 kHz".into();
        let text = ui.exclusive_switch_summary().0;
        assert!(text.contains("96 kHz") && text.contains("DAC"));
        ui.playing_backend = Some(PlaybackBackend::Local);
        assert!(!ui.exclusive_volume_caution());
        ui.playing_backend = Some(PlaybackBackend::AppleMusicNative);
        ui.am_exclusive_status.external_broker = true;
        assert!(!ui.exclusive_volume_caution());
        ui.am_exclusive_status.external_broker = false;
        ui.settings.am_exclusive_enabled = false;
        ui.am_exclusive_status.phase = ExclusiveRuntimePhase::DisablePending;
        assert!(ui.exclusive_volume_caution());
        ui.am_exclusive_status.phase = ExclusiveRuntimePhase::FailedOff;
        assert!(!ui.exclusive_volume_caution());
        ui.am_exclusive_status.last_error_code = crate::am_exclusive::WIRE_ERR_ENDPOINT_RELEASE_FAILED;
        assert!(ui.exclusive_volume_caution());
    }

    #[test]
    fn exclusive_endpoint_settings_roundtrip_and_reject_stale_actions() {
        let _sandbox = crate::paths::ScopedTestDataDir::temp_unique("exclusive_endpoint");
        let mut ui = AppUi::new(0);
        ui.settings = serde_json::from_str(r#"{"am_exclusive_hardware_buffer_ms":30}"#).unwrap();
        assert!(ui.settings.am_exclusive_endpoint.is_empty());
        ui.settings.playback_backend = PlaybackBackend::AppleMusicNative;
        ui.am_exclusive_status = Default::default();
        let driver = drivers::Driver { name: "Test ASIO".into(), endpoint: MOCK.into() };
        ui.exclusive_picker.drivers.push(driver.clone());
        if !crate::am_exclusive::ASIO_AVAILABLE {
            ui.execute_action(UiAction::ToggleAmExclusiveEndpointPopover);
            assert!(ui.exclusive_picker.drivers.is_empty());
            ui.execute_action(UiAction::SelectAmExclusiveEndpoint(MOCK.into()));
            assert!(ui.settings.am_exclusive_endpoint.is_empty());
            return;
        }

        // An old click, an unregistered ID and a driver removed while open all fail closed.
        let choose = |ui: &mut AppUi| ui.execute_action(UiAction::SelectAmExclusiveEndpoint(MOCK.into()));
        choose(&mut ui);
        assert!(ui.settings.am_exclusive_endpoint.is_empty());
        ui.execute_action(UiAction::ToggleAmExclusiveEndpointPopover);
        ui.execute_action(UiAction::SelectAmExclusiveEndpoint(MOCK.to_ascii_lowercase()));
        assert!(ui.settings.am_exclusive_endpoint.is_empty());
        ui.execute_action(UiAction::ToggleAmExclusiveEndpointPopover);
        ui.exclusive_picker.drivers.clear();
        choose(&mut ui);
        assert!(ui.settings.am_exclusive_endpoint.is_empty());
        ui.exclusive_picker.drivers.push(driver);
        ui.execute_action(UiAction::ToggleAmExclusiveEndpointPopover);
        ui.am_exclusive_status.phase = ExclusiveRuntimePhase::DisablePending;
        choose(&mut ui);
        assert!(ui.settings.am_exclusive_endpoint.is_empty());
        ui.execute_action(UiAction::ToggleAmExclusiveEndpointPopover);
        assert!(!ui.show_output_device_popover);
        ui.execute_action(UiAction::ToggleAmExclusiveMode);
        assert!(!ui.settings.am_exclusive_enabled);

        ui.am_exclusive_status = Default::default();
        ui.execute_action(UiAction::ToggleAmExclusiveEndpointPopover);
        assert!(ui.exclusive_device_key(0x09, true)); // Shift+Tab wraps to the last entry.
        assert!(ui.exclusive_device_char(' '));
        ui.execute_action(UiAction::SetAmExclusiveHardwareBufferMs(50));
        let saved = serde_json::to_string(&ui.settings).unwrap();
        let loaded: AppSettings = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded.am_exclusive_endpoint, MOCK);
        assert_eq!(loaded.am_exclusive_hardware_buffer_ms, 30);
        assert!(!loaded.am_exclusive_enabled);
        assert!(!saved.contains("Test ASIO"), "the driver name stays local to the list");
    }

    #[test]
    fn exclusive_endpoint_status_requires_active_ownership_and_reports_conversion() {
        let mut ui = AppUi::new(0);
        ui.settings.playback_backend = PlaybackBackend::AppleMusicNative;
        ui.settings.am_exclusive_enabled = true;
        ui.settings.am_exclusive_endpoint = MOCK.to_string();
        ui.exclusive_picker.drivers.push(drivers::Driver {
            name: format!("Mock {}", "X".repeat(100)),
            endpoint: MOCK.into(),
        });
        ui.am_exclusive_status = Default::default();
        ui.am_exclusive_status.phase = ExclusiveRuntimePhase::Active;
        ui.am_exclusive_status.format_text = "ASIO / 24-bit / 96 kHz".into();
        for mode in ["native", "compatible", "converted", "resampled", "requantized", "resampled-requantized"] {
            ui.am_exclusive_status.mode_detail = mode.into();
            let status = ui.am_exclusive_status_summary().0;
            assert!(status.contains("ASIO / 24-bit / 96 kHz"));
            assert_eq!(status.contains("已转换"), mode != "native");
        }
        let menu = ui.exclusive_menu_summary().0;
        assert!(menu.starts_with("Mock ") && menu.contains('…') && menu.contains("96 kHz"));
        ui.am_exclusive_status.external_broker = true;
        let conflict = ui.exclusive_menu_summary().0;
        assert!(conflict.contains("其他程序"));
        assert!(!conflict.contains("Mock") && !conflict.contains("96 kHz"));
        ui.settings.am_exclusive_enabled = false;
        ui.am_exclusive_status.phase = ExclusiveRuntimePhase::Off;
        assert!(!ui.can_select_exclusive_device());
        ui.am_exclusive_status.external_broker = false;
        assert!(ui.can_select_exclusive_device());
        assert!(!ui.exclusive_menu_summary().0.contains("96 kHz"));
    }

    #[test]
    fn exclusive_endpoint_keyboard_and_escape_keep_shared_picker_independent() {
        let mut ui = AppUi::new(0);
        ui.settings.playback_backend = PlaybackBackend::AppleMusicNative;
        ui.am_exclusive_status = Default::default();
        ui.route = PageRoute::Settings;
        ui.execute_action(UiAction::ToggleAmExclusiveEndpointPopover);
        assert!(ui.on_focus_key(0x28, false, false, false, false));
        assert_eq!(ui.exclusive_picker.focus, Some(0));
        assert!(ui.handle_escape_key());
        assert!(!ui.show_output_device_popover);
        ui.execute_action(UiAction::ToggleOutputDevicePopover);
        assert!(ui.show_output_device_popover && !ui.exclusive_picker_open());
        assert!(!ui.exclusive_device_key(0x28, false));
        ui.execute_action(UiAction::SelectAmExclusiveEndpoint(MOCK.into()));
        assert!(ui.show_output_device_popover);
        ui.execute_action(UiAction::CloseOutputDevicePopover);
        ui.settings.playback_backend = PlaybackBackend::Local;
        ui.execute_action(UiAction::ToggleAmExclusiveEndpointPopover);
        assert!(!ui.show_output_device_popover);
        assert!(ui.settings.am_exclusive_endpoint.is_empty());

    }
}
