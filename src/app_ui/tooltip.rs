//! Labels for icon-only buttons, shown when the pointer rests on one.
//!
//! A button needs no extra call: the label comes from the action of the hit region under the
//! pointer (`tip_for_action`), and only regions the size of an icon button get one. A row whose
//! text does not fit calls `tip_cut_text` while it is drawn to offer the whole text.
use super::*;
use std::borrow::Cow;
use std::time::Duration;

const DWELL: Duration = Duration::from_millis(600);
/// After a label was shown, the next button answers at once for this long.
const WARM: Duration = Duration::from_millis(450);
const FADE_IN_SEC: f32 = 0.12;
const FADE_OUT_SEC: f32 = 0.09;
const MAX_BUTTON: f32 = 52.0;
const TEXT_SIZE: f32 = 12.0;
const KEYS_SIZE: f32 = 11.5;
const PAD_X: f32 = 10.0;
const KEYS_GAP: f32 = 10.0;
const GAP: f32 = 7.0;
const EDGE: f32 = 8.0;
/// Room for the arrow of the pointer, which would cover a label right below it.
const POINTER_H: f32 = 20.0;

/// Label of a button and its shortcut, empty when it has none.
type Tip = (&'static str, &'static str);

#[derive(Clone, Debug, PartialEq)]
struct Spot {
    rect: RectF,
    label: Cow<'static, str>,
    keys: &'static str,
    /// Text of a row that was cut off: shown as it is, at the place of the row.
    cut: bool,
}

impl Spot {
    fn same_place(&self, other: &Spot) -> bool {
        self.cut == other.cut
            && (!self.cut || self.label == other.label)
            && (self.rect.center_x() - other.rect.center_x()).abs() < 6.0
            && (self.rect.center_y() - other.rect.center_y()).abs() < 6.0
    }
}

pub(in crate::app_ui) struct Tooltip {
    spot: Option<Spot>,
    since: Instant,
    /// Pressed or scrolled: silent until the pointer moves to something else.
    quiet: bool,
    warm_until: Option<Instant>,
    /// What is drawn and the pointer's height when it appeared; kept while it fades out.
    shown: Option<(Spot, f32)>,
    wanted: bool,
    alpha: f32,
    cut: Option<(RectF, String)>,
}

impl Default for Tooltip {
    fn default() -> Self {
        Self {
            spot: None,
            since: Instant::now(),
            quiet: false,
            warm_until: None,
            shown: None,
            wanted: false,
            alpha: 0.0,
            cut: None,
        }
    }
}

impl Tooltip {
    /// A press, a key or the wheel ends it.
    pub fn silence(&mut self) {
        self.quiet = true;
        self.wanted = false;
        self.warm_until = None;
        self.cut = None;
    }

    pub fn is_visible(&self) -> bool {
        self.shown.is_some()
    }

    fn waits(&self) -> bool {
        self.spot.is_some() && !self.quiet && !self.wanted
    }

    /// Fading, or due and waiting for the frame that shows it.
    pub fn needs_frame(&self) -> bool {
        if self.wanted {
            self.alpha < 1.0
        } else {
            self.shown.is_some() || (self.waits() && self.since.elapsed() >= DWELL)
        }
    }

    /// Milliseconds until the label is due, while the pointer rests on a button.
    pub fn wake_ms(&self) -> Option<u32> {
        self.waits()
            .then(|| DWELL.saturating_sub(self.since.elapsed()).as_millis() as u32 + 1)
    }

    fn step(&mut self, spot: Option<Spot>, pointer_y: f32, now: Instant, dt: f32, instant: bool) {
        let same = match (&self.spot, &spot) {
            (Some(a), Some(b)) => a.same_place(b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            if self.wanted {
                self.warm_until = Some(now + WARM);
            }
            self.wanted = false;
            self.quiet = false;
            self.since = now;
        }
        self.spot = spot;
        if self.waits() {
            let warm = self.warm_until.is_some_and(|t| now < t);
            if warm || now.saturating_duration_since(self.since) >= DWELL {
                self.wanted = true;
                self.shown = self.spot.clone().map(|s| (s, pointer_y));
                self.alpha = if warm || instant { 1.0 } else { 0.0 };
                return;
            }
        }
        if self.wanted {
            if let (Some(s), Some((shown, _))) = (&self.spot, &mut self.shown) {
                // The same button after a shortcut changed its state.
                if shown != s {
                    *shown = s.clone();
                }
            }
            self.alpha = if instant { 1.0 } else { (self.alpha + dt / FADE_IN_SEC).min(1.0) };
        } else if self.shown.is_some() {
            self.alpha = if instant { 0.0 } else { (self.alpha - dt / FADE_OUT_SEC).max(0.0) };
            if self.alpha <= 0.0 {
                self.shown = None;
            }
        }
    }
}

/// Below the button in the upper half of the window, above it in the lower half, never past an
/// edge and never under the pointer.
fn place(anchor: RectF, cut: bool, pointer_y: f32, size: (f32, f32), win: RectF) -> RectF {
    let (w, h) = size;
    let wanted_x = if cut { anchor.x - PAD_X } else { anchor.center_x() - w * 0.5 };
    let min_x = win.x + EDGE;
    let x = wanted_x.clamp(min_x, (win.right() - EDGE - w).max(min_x));
    let below = (anchor.bottom() + GAP).max(pointer_y + POINTER_H);
    let above = anchor.y - GAP - h;
    let min_y = win.y + EDGE;
    let max_y = (win.bottom() - EDGE - h).max(min_y);
    let y = if anchor.center_y() < win.center_y() {
        if below <= max_y { below } else { above }
    } else if above >= min_y {
        above
    } else {
        below
    };
    RectF::new(x.round(), y.clamp(min_y, max_y).round(), w, h)
}

/// The windowed WebView is a child HWND above the player's backbuffer. Keep
/// the entire label in native space, including when the DPI rounds a border.
/// Use the drawn buttons because compact bars can omit transport controls.
fn lyrics_tip_band(
    win: RectF,
    dpi: f32,
    client: (u32, u32),
    zones: &[crate::lyrics_view::LyricsHitZone],
    anchor: RectF,
    label_width: f32,
) -> RectF {
    let stage = super::render_loop::webview_stage_bounds(win, dpi, client, false);
    let pixel = 1.0 / dpi.max(1.0);
    let top = stage.y as f32 * pixel;
    let bottom = (stage.y + stage.height) as f32 * pixel;
    let left = win.x + EDGE;
    let right = win.right() - EDGE;
    let (mut header_l, mut header_r) = (left, right);
    let (mut transport_r, mut utilities_l) = (left, right);
    for zone in zones {
        let b = zone.rect;
        if b.center_y() < top {
            if b.center_x() < win.center_x() {
                header_l = header_l.max(b.right() + GAP);
            } else {
                header_r = header_r.min(b.x - GAP);
            }
        } else if b.center_y() >= bottom && (b == anchor || (b.w <= 38.0 && b.h <= 38.0)) {
            // The 42-DIP cover is also a close button. Only its own label
            // may use the narrow strip directly over the artwork.
            if b.center_x() < win.center_x() {
                transport_r = transport_r.max(b.right());
            } else {
                utilities_l = utilities_l.min(b.x);
            }
        }
    }
    if anchor.y >= bottom {
        // Stay above the whole hit target even when the pointer rests on its
        // top edge. Leave the cover, title and progress in the middle clear.
        let (l, r) = if anchor.center_x() < win.center_x() {
            (left, transport_r)
        } else {
            (utilities_l, right)
        };
        let y = bottom + pixel;
        let h = (anchor.y - 0.5 * pixel - y).min(22.0);
        if h >= 16.0 && r - l >= label_width && label_width <= 340.0 + PAD_X * 2.0 {
            return RectF::new(l, y, r - l, h);
        }
    }
    // The gap between the two top clusters also fits wrapped translations
    // when a compact bar has too little space on the hovered side.
    RectF::new(header_l, win.y + 2.0, (header_r - header_l).max(0.0), (top - win.y - 4.0).max(0.0))
}

fn place_in_band(anchor: RectF, size: (f32, f32), band: RectF) -> RectF {
    let (w, h) = (size.0.min(band.w), size.1.min(band.h));
    let x = (anchor.center_x() - w * 0.5).round().clamp(band.x, (band.right() - w).max(band.x));
    let y = band.center_y() - h * 0.5;
    RectF::new(x, y, w, h)
}

impl AppUi {
    /// Offers the whole `text` when it is wider than `rect`. For the row under the pointer only,
    /// so other rows cost nothing.
    pub(in crate::app_ui) fn tip_cut_text(
        &mut self,
        r: &mut D2DRenderer,
        rect: RectF,
        text: &str,
        size: f32,
        weight: u16,
    ) {
        if self.tooltip.quiet || !rect.contains(self.mouse_pos.0, self.mouse_pos.1) {
            return;
        }
        if self.tooltip.cut.as_ref().is_some_and(|(at, t)| *at == rect && t == text) {
            return;
        }
        if r.measure_single_line_text_width(text, size, weight) > rect.w + 0.5 {
            self.tooltip.cut = Some((rect, text.to_string()));
        }
    }

    pub(in crate::app_ui) fn step_tooltip(&mut self, dt: f32) {
        let (x, y) = self.mouse_pos;
        if self.route_trans < 0.998
            || self.tooltip.cut.as_ref().is_some_and(|(at, _)| !at.contains(x, y))
        {
            self.tooltip.cut = None;
        }
        let spot = self.tooltip_spot();
        self.tooltip.step(spot, y, Instant::now(), dt, self.settings.reduce_motion);
    }

    fn tooltip_spot(&self) -> Option<Spot> {
        let (x, y) = self.mouse_pos;
        if x < 0.0
            || y < 0.0
            || !self.is_window_focused
            || self.mouse_down
            || self.active_drag.is_some()
            || self.show_settings_overlay
            || self.context_menu.is_some()
            || self.show_more_popover
            || self.show_output_device_popover
            || self.show_sidebar_footer_popover
            || (self.bili_video_stage.open && self.bili_video_stage.active_popover.is_some())
            || self.local_more_menu_open
            || self.local_batch.playlist_menu_open
            || (self.show_queue_popover && !self.queue_popover_rect.contains(x, y))
        {
            return None;
        }
        let small = |r: RectF| r.w <= MAX_BUTTON && r.h <= MAX_BUTTON;
        let button = |rect: RectF, (label, keys): Tip| Spot {
            rect,
            label: Cow::Borrowed(label),
            keys,
            cut: false,
        };
        let caution = !self.bili_video_stage.open && self.exclusive_volume_caution();
        let volume_tip = (Self::EXCLUSIVE_VOLUME_NOTE, "");
        if self.show_volume_popover {
            // Anchor above the open slider so the note never covers its thumb.
            return (caution && self.volume_popover_rect.w > 0.0
                && (self.volume_popover_rect.contains(x, y) || self.volume_popover_anchor.contains(x, y)))
                .then(|| button(self.volume_popover_rect, volume_tip));
        }
        if self.show_lyrics_overlay && !self.bili_video_stage.open {
            if !self.lyrics_open_spring.is_settled_norm() || self.has_blocking_modal_above_lyrics() {
                return None;
            }
            let zones = &self.lyrics_view.hit_zones;
            let zone = zones.iter().rev().find(|z| z.rect.contains(x, y))?;
            if caution && matches!(zone.action, LyricsHitAction::ScrubVolumeBar(_)) {
                return Some(button(zone.rect, volume_tip));
            }
            return self
                .tip_for_lyrics(&zone.action)
                .filter(|_| small(zone.rect))
                .map(|tip| button(zone.rect, tip));
        }
        if self.lyrics_open_spring.value > 0.02 && !self.bili_video_stage.open {
            return None;
        }
        let hit = self.hit_regions.iter().rev().find(|h| h.rect.contains(x, y))?;
        if caution {
            match &hit.action {
                UiAction::ScrubPopoverVolume(_) => return Some(button(hit.rect, volume_tip)),
                UiAction::ToggleBiliMute => {
                    return Some(button(hit.rect, (Self::EXCLUSIVE_VOLUME_NOTE, self.tip_mute().0)));
                }
                _ => {}
            }
        }
        if small(hit.rect) {
            if let Some(tip) = self.tip_for_action(&hit.action) {
                return Some(button(hit.rect, tip));
            }
        }
        let (rect, text) = self.tooltip.cut.as_ref()?;
        let on_row = rect.x >= hit.rect.x - 1.0 && rect.right() <= hit.rect.right() + 1.0;
        on_row.then(|| Spot {
            rect: *rect,
            label: Cow::Owned(text.clone()),
            keys: "",
            cut: true,
        })
    }

    fn tip_play_pause(&self) -> Tip {
        if self.smtc.status == "Playing" {
            ("暂停", "空格键")
        } else {
            ("播放", "空格键")
        }
    }

    fn tip_shuffle(&self) -> Tip {
        if self.shuffle_on {
            ("关闭随机播放", "")
        } else {
            ("随机播放", "")
        }
    }

    /// Names what a click does next.
    fn tip_repeat(&self) -> Tip {
        match self.repeat_mode {
            RepeatMode::Off if self.repeat_on => ("关闭循环播放", ""),
            RepeatMode::Off => ("循环播放", ""),
            RepeatMode::All => ("单曲循环", ""),
            RepeatMode::One => ("关闭循环播放", ""),
        }
    }

    fn tip_fullscreen(&self) -> Tip {
        if self.is_window_fullscreen {
            ("退出全屏", "F11")
        } else {
            ("进入全屏", "F11")
        }
    }

    fn tip_mute(&self) -> Tip {
        if self.smtc.volume.unwrap_or(self.settings.playback_volume) <= 0.005 {
            ("解除静音", "")
        } else {
            ("设为静音", "")
        }
    }

    fn tip_for_lyrics(&self, action: &LyricsHitAction) -> Option<Tip> {
        Some(match action {
            LyricsHitAction::CloseLyrics => ("关闭歌词", "Esc"),
            LyricsHitAction::ToggleFullscreen => self.tip_fullscreen(),
            LyricsHitAction::TogglePlayPause => self.tip_play_pause(),
            LyricsHitAction::PrevTrack => ("上一首", "Ctrl+←"),
            LyricsHitAction::NextTrack => ("下一首", "Ctrl+→"),
            LyricsHitAction::ToggleShuffle => self.tip_shuffle(),
            LyricsHitAction::ToggleRepeat => self.tip_repeat(),
            LyricsHitAction::CycleLyricsSource => ("切换歌词来源", ""),
            LyricsHitAction::ImportLocalLyrics => ("导入歌词…", ""),
            LyricsHitAction::ToggleTranslation | LyricsHitAction::OpenTranslationMenu(_) => {
                ("翻译与发音", "")
            }
            LyricsHitAction::ToggleImmersiveMode => ("沉浸模式", ""),
            LyricsHitAction::OpenMoreMenu(_) => ("更多", ""),
            LyricsHitAction::OpenListenTogether => ("一起听", ""),
            LyricsHitAction::ToggleLyricsVisible if self.lyrics_view.show_lyrics => {
                ("隐藏歌词", "")
            }
            LyricsHitAction::ToggleLyricsVisible => ("显示歌词", ""),
            LyricsHitAction::ToggleLyricsQueue => ("待播清单", ""),
            LyricsHitAction::OpenComments => ("评论", ""),
            _ => return None,
        })
    }

    fn tip_for_action(&self, action: &UiAction) -> Option<Tip> {
        Some(match action {
            // Player bar
            UiAction::TogglePlayPause => self.tip_play_pause(),
            UiAction::PrevTrack => ("上一首", "Ctrl+←"),
            UiAction::NextTrack => ("下一首", "Ctrl+→"),
            UiAction::ToggleShuffleMode => self.tip_shuffle(),
            UiAction::ToggleRepeatMode => self.tip_repeat(),
            UiAction::ToggleLyricsOverlay => ("歌词", "L"),
            UiAction::ExitMinimalModeAndOpenLyrics => ("打开歌词", ""),
            UiAction::ToggleQueuePopover => ("待播清单", ""),
            UiAction::RemoveQueueIndex(_) => ("从待播清单中移除", ""),
            UiAction::ToggleMorePopover
            | UiAction::OpenTrackContextMenu { .. }
            | UiAction::OpenDetailContextMenu { .. }
            | UiAction::OpenPlaylistCardContextMenu { .. }
            | UiAction::OpenLocalVisibleTrackContextMenu { .. }
            | UiAction::ToggleLocalMoreMenu => ("更多", ""),
            UiAction::ToggleDesktopLyrics => ("桌面悬浮歌词", ""),
            UiAction::ToggleBiliMute => {
                let keys = if self.bili_video_stage.open { "M" } else { "" };
                (self.tip_mute().0, keys)
            }
            UiAction::ToggleBiliVideoStage => ("打开视频", ""),
            UiAction::OpenCommentsModal => ("评论", ""),
            // Video page
            UiAction::CloseBiliVideoStage => ("关闭视频", "Esc"),
            UiAction::SwitchBiliVideoToLyrics => ("歌词", ""),
            UiAction::ToggleBiliDanmaku if self.bili_video_stage.danmaku_enabled => {
                ("隐藏弹幕", "D")
            }
            UiAction::ToggleBiliDanmaku => ("显示弹幕", "D"),
            UiAction::ToggleBiliVideoPopover(BiliVideoPopover::DanmakuSettings) => {
                ("弹幕设置", "")
            }
            UiAction::ToggleBiliVideoPopover(BiliVideoPopover::PlayerSettings) => ("播放设置", ""),
            UiAction::SubmitBiliDanmaku => ("发送", ""),
            UiAction::BiliPortraitStepVideo(step) if *step < 0 => ("上一个视频", ""),
            UiAction::BiliPortraitStepVideo(_) => ("下一个视频", ""),
            UiAction::ToggleBiliVideoLike => ("点赞", ""),
            UiAction::ToggleBiliVideoDislike => ("不喜欢", ""),
            UiAction::CoinBiliVideo => ("投币", ""),
            UiAction::ToggleBiliVideoFavorite => ("收藏", ""),
            UiAction::ShareBiliVideo => ("分享", ""),
            UiAction::OpenListenTogetherModal => ("一起听", ""),
            UiAction::StartNetEaseHeartbeatMode { .. } => ("心动模式", ""),
            // Top bar and sidebar
            UiAction::NavigateBack => ("返回", "Alt+←"),
            UiAction::MinimalNavigateBack => ("返回", ""),
            UiAction::ToggleSidebar if self.settings.sidebar_collapsed => ("显示侧栏", ""),
            UiAction::ToggleSidebar => ("隐藏侧栏", ""),
            UiAction::ToggleSidebarEdit if self.sidebar_edit_mode => ("完成", ""),
            UiAction::ToggleSidebarEdit => ("编辑侧栏", ""),
            UiAction::RefreshPlaylistsManual => ("刷新播放列表", ""),
            UiAction::ReopenPlaylistTransferModal => ("查看复制进度", ""),
            UiAction::ClearSearch | UiAction::ClearLocalFilter => ("清除", ""),
            UiAction::ToggleMinimalMode if self.minimal_mode => ("退出极简模式", "Ctrl+M"),
            UiAction::ToggleMinimalMode => ("极简模式", "Ctrl+M"),
            UiAction::ToggleFullscreen => self.tip_fullscreen(),
            UiAction::SetThemeMode(AppThemeMode::Light) => ("切换到浅色外观", ""),
            UiAction::SetThemeMode(AppThemeMode::Dark) => ("切换到深色外观", ""),
            UiAction::SetThemeMode(AppThemeMode::System) => ("跟随系统外观", ""),
            // Pages
            UiAction::RefreshCurrentDetail | UiAction::RefreshCurrentView => ("刷新", "F5"),
            UiAction::RescanLocalMedia => ("重新扫描", ""),
            UiAction::AddContainerToLibrary { .. } => ("添加到资料库", ""),
            UiAction::DownloadTrack(_) => ("下载歌曲", ""),
            UiAction::CancelDownloadTask(_) => ("取消下载", ""),
            UiAction::RetryDownloadTask(_) => ("重试", ""),
            UiAction::RevealDownload(_) | UiAction::RevealDownloadedFile(_) => {
                ("在资源管理器中显示", "")
            }
            UiAction::DeleteDownload(_) => ("删除下载", ""),
            UiAction::ToggleAlbumsCoverFlow => ("封面浏览", ""),
            _ => return None,
        })
    }

    pub(in crate::app_ui) fn draw_tooltip(&mut self, r: &mut D2DRenderer, win: RectF) {
        let avoid_webview = self.show_lyrics_overlay && self.lyrics_webview_host.is_mounted()
            && !self.is_window_fullscreen && !r.composes_above_children;
        let folia = self.webview_last_plugin_id == crate::plugins::lyrics_webview::FOLIA_WEBVIEW_PLUGIN_ID;
        if let Some(bubble) = self.draw_tooltip_surface(r, win, avoid_webview && !folia) {
            self.record_folia_surface(r, crate::plugins::lyrics_webview::StageSurface::Tooltip, bubble, 8.0);
        }
    }

    fn draw_tooltip_surface(&self, r: &mut D2DRenderer, win: RectF, avoid_webview: bool) -> Option<RectF> {
        let (spot, pointer_y) = self.tooltip.shown.as_ref()?;
        let a = smoothstep(0.0, 1.0, self.tooltip.alpha);
        if a <= 0.004 {
            return None;
        }
        let label = if spot.cut {
            Cow::Borrowed(spot.label.as_ref())
        } else {
            i18n::ui_label(&spot.label)
        };
        let keys = i18n::ui_label(spot.keys);
        let keys_w = if keys.is_empty() {
            0.0
        } else {
            r.measure_single_line_text_width(&keys, KEYS_SIZE, 500).ceil() + KEYS_GAP
        };
        let line_w = r.measure_single_line_text_width(&label, TEXT_SIZE, 500).ceil() + 1.0;
        let band = avoid_webview.then(|| lyrics_tip_band(
            win, r.dpi_scale, (r.width_px, r.height_px), &self.lyrics_view.hit_zones,
            spot.rect, line_w + keys_w + PAD_X * 2.0,
        ));
        let available = band.map_or(win.w - EDGE * 2.0, |b| b.w);
        let max_w = (available - PAD_X * 2.0).clamp(80.0, 340.0);
        let text_w = line_w.min((max_w - keys_w).max(40.0));
        let text_h = if line_w > text_w {
            r.measure_wrapped_text_height_raw(&label, text_w, TEXT_SIZE, 500)
                .clamp(16.0, 52.0)
                .ceil()
        } else {
            16.0
        };
        let size = (text_w + keys_w + PAD_X * 2.0, text_h + 10.0);
        let bubble = match band {
            Some(b) => place_in_band(spot.rect, size, b),
            None => place(spot.rect, spot.cut, *pointer_y, size, win),
        };
        let radius = 8.0;
        let light = Theme::is_light();
        r.draw_ambient_shadow(
            bubble,
            radius,
            Color::rgb(0, 0, 0),
            if light { 0.10 } else { 0.26 } * a,
            2.0,
            5.0,
        );
        let surface = Theme::popover_surface().with_alpha(1.0);
        let surface = if light { surface } else { surface.lerp(Theme::text_primary(), 0.09) };
        r.fill_rounded_rect(bubble, radius, surface.with_alpha(0.97 * a));
        r.stroke_rounded_rect_inset(bubble, radius, Theme::ink(0.13 * a), 1.0);
        let text_r = RectF::new(bubble.x + PAD_X, bubble.center_y() - text_h * 0.5, text_w, text_h);
        r.draw_text_raw(
            &label,
            text_r,
            TEXT_SIZE,
            500,
            Theme::text_primary().with_alpha(0.94 * a),
            TextAlign::Left,
            true,
            line_w > text_w,
        );
        if keys_w > 0.0 {
            r.draw_text_raw(
                &keys,
                RectF::new(text_r.right(), text_r.y, keys_w, text_h),
                KEYS_SIZE,
                500,
                Theme::text_secondary().with_alpha(Theme::text_secondary().a * a),
                TextAlign::Right,
                true,
                false,
            );
        }
        Some(bubble)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot(x: f32, label: &'static str) -> Option<Spot> {
        Some(Spot {
            rect: RectF::new(x, 10.0, 32.0, 32.0),
            label: Cow::Borrowed(label),
            keys: "",
            cut: false,
        })
    }

    #[test]
    fn a_label_waits_then_neighbours_answer_at_once() {
        let mut tip = Tooltip::default();
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        tip.step(spot(0.0, "a"), 20.0, t0, 0.016, false);
        assert!(!tip.is_visible() && !tip.needs_frame(), "nothing to repaint while it waits");
        assert!(tip.wake_ms().is_some_and(|w| (1..=601).contains(&w)));
        tip.step(spot(0.0, "a"), 20.0, ms(599), 0.016, false);
        assert!(!tip.is_visible());
        tip.step(spot(0.0, "a"), 20.0, ms(601), 0.016, false);
        assert!(tip.is_visible() && tip.needs_frame() && tip.wake_ms().is_none());
        for i in 0..20 {
            tip.step(spot(0.0, "a"), 20.0, ms(620 + i * 16), 0.016, false);
        }
        assert_eq!(tip.alpha, 1.0);
        assert!(!tip.needs_frame(), "at rest once it is fully shown");

        tip.step(None, 20.0, ms(1000), 0.016, false);
        assert!(tip.needs_frame() && tip.is_visible());
        tip.step(spot(40.0, "b"), 20.0, ms(1100), 0.016, false);
        assert_eq!(tip.alpha, 1.0);
        assert_eq!(tip.shown.as_ref().unwrap().0.label, "b");

        tip.step(None, 20.0, ms(1200), 0.016, false);
        for i in 0..10 {
            tip.step(None, 20.0, ms(1216 + i * 16), 0.016, false);
        }
        assert!(!tip.is_visible() && !tip.needs_frame() && tip.wake_ms().is_none());
        tip.step(spot(0.0, "a"), 20.0, ms(3000), 0.016, false);
        assert!(!tip.is_visible(), "cold again");
    }

    #[test]
    fn a_press_silences_the_button_until_the_pointer_leaves_it() {
        let mut tip = Tooltip::default();
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        tip.step(spot(0.0, "play"), 20.0, t0, 0.016, true);
        tip.step(spot(0.0, "play"), 20.0, ms(700), 0.016, true);
        assert_eq!(tip.alpha, 1.0, "no fade with reduced motion");
        tip.silence();
        // The label changes with the state; it is still the same button.
        tip.step(spot(0.0, "pause"), 20.0, ms(716), 0.016, true);
        assert!(!tip.is_visible() && !tip.needs_frame());
        tip.step(spot(0.0, "pause"), 20.0, ms(5000), 0.016, true);
        assert!(!tip.is_visible() && tip.wake_ms().is_none());
        tip.step(spot(40.0, "next"), 20.0, ms(5016), 0.016, true);
        tip.step(spot(40.0, "next"), 20.0, ms(5700), 0.016, true);
        assert!(tip.is_visible());
    }

    #[test]
    fn labels_stay_inside_the_window_and_off_the_pointer() {
        let win = RectF::new(0.0, 0.0, 400.0, 300.0);
        for (ax, ay) in [(0.0, 0.0), (368.0, 4.0), (0.0, 264.0), (368.0, 264.0), (180.0, 130.0)] {
            for size in [(60.0, 26.0), (340.0, 60.0)] {
                let anchor = RectF::new(ax, ay, 32.0, 32.0);
                let pointer_y = ay + 30.0;
                let b = place(anchor, false, pointer_y, size, win);
                assert!(b.x >= EDGE && b.right() <= 400.0 - EDGE, "{b:?}");
                assert!(b.y >= EDGE && b.bottom() <= 300.0 - EDGE, "{b:?}");
                assert!(b.bottom() <= anchor.y || b.y >= pointer_y + POINTER_H, "{b:?} {anchor:?}");
            }
        }
    }

    fn assert_legacy_label(
        win: RectF,
        dpi: f32,
        zones: &[crate::lyrics_view::LyricsHitZone],
        anchor: RectF,
        bubble: RectF,
    ) {
        let client = ((win.w * dpi).round() as u32, (win.h * dpi).round() as u32);
        let stage = crate::app_ui::render_loop::webview_stage_bounds(win, dpi, client, false);
        assert!(bubble.x >= win.x && bubble.right() <= win.right() + 0.001);
        assert!(bubble.y >= win.y && bubble.bottom() <= win.bottom());
        assert!(
            bubble.bottom() * dpi <= stage.y as f32 - 0.5
                || bubble.y * dpi >= (stage.y + stage.height) as f32 + 0.5,
            "stage crossed at {dpi}: {bubble:?}"
        );
        assert_folia_label(win, dpi, zones, anchor, bubble);
    }

    fn assert_folia_label(
        win: RectF,
        dpi: f32,
        zones: &[crate::lyrics_view::LyricsHitZone],
        anchor: RectF,
        bubble: RectF,
    ) {
        assert!(bubble.x >= win.x && bubble.right() <= win.right() + 0.001);
        assert!(bubble.y >= win.y && bubble.bottom() <= win.bottom() + 0.001);
        for x in [anchor.x, anchor.center_x(), anchor.right()] {
            for y in [anchor.y, anchor.center_y(), anchor.bottom()] {
                assert!(!bubble.contains(x, y), "pointer at {x},{y} under {bubble:?}");
            }
        }
        for zone in zones.iter().filter(|z| z.rect.w <= MAX_BUTTON && z.rect.h <= MAX_BUTTON) {
            // Even the largest icon has more than four DIPs of inset.
            let b = zone.rect.inset(4.0, 4.0);
            assert!(
                bubble.right() <= b.x || bubble.x >= b.right() || bubble.bottom() <= b.y || bubble.y >= b.bottom(),
                "label {bubble:?} covers {:?} at {dpi}", zone.rect
            );
        }
    }

    #[test]
    fn folia_tooltip_all_buttons_fractional_dpi_and_long_labels() {
        use crate::lyrics_view::LyricsHitZone;
        for dpi in [1.0_f32, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 3.0] {
            for width in [420.0_f32, 609.0, 610.0, 960.0, 1380.0] {
                let client = ((width * dpi).round() as u32, (806.0 * dpi).round() as u32);
                let win = RectF::new(0.0, 0.0, client.0 as f32 / dpi, client.1 as f32 / dpi);
                let bar = crate::lyrics_view::custom_bottom_bar_rect(win);
                let zone = |rect| LyricsHitZone { rect, action: LyricsHitAction::Swallow, line_idx: None };
                let mut zones = vec![
                    zone(RectF::new(20.0, 10.0, 34.0, 34.0)),
                    zone(RectF::new(win.w - 184.0, 18.0, 34.0, 34.0)),
                ];
                let mut x = bar.x + 12.0;
                for w in [28.0, 32.0, 38.0, 32.0, 28.0] {
                    if bar.w < 562.0 && w == 28.0 {
                        continue;
                    }
                    zones.push(zone(RectF::new(x, bar.center_y() - w * 0.5, w, w)));
                    x += w + 4.0;
                }
                zones.push(zone(RectF::new(x + 4.0, bar.center_y() - 21.0, 42.0, 42.0)));
                for i in 0..4 {
                    let x = bar.right() - 158.0 + i as f32 * 36.0;
                    zones.push(zone(RectF::new(x, bar.center_y() - 16.0, 32.0, 32.0)));
                }
                for z in &zones {
                    for width in [48.0_f32, 96.0, 202.0, 350.0, 395.0] {
                        let band = lyrics_tip_band(win, dpi, client, &zones, z.rect, width);
                        let w = width.min(band.w).min(340.0 + 2.0 * PAD_X);
                        let lines = ((width - 2.0 * PAD_X) / (w - 2.0 * PAD_X)).ceil();
                        let text_h = lines * 16.0;
                        let b = place_in_band(z.rect, (w, text_h + 10.0), band);
                        assert!(b.h >= text_h && b.w >= w);
                        assert_legacy_label(win, dpi, &zones, z.rect, b);
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "requires AM_LIGHT_TEST_SANDBOX=1 and AM_LIGHT_TEST_FOLIA_BAR_DIR"]
    fn folia_tooltip_offscreen_samples() {
        use crate::app_ui::tests::{create_offscreen_test_renderer, destroy_offscreen_test_window};
        assert_eq!(std::env::var("AM_LIGHT_TEST_SANDBOX").as_deref(), Ok("1"));
        let dir = std::path::PathBuf::from(std::env::var_os("AM_LIGHT_TEST_FOLIA_BAR_DIR").unwrap());
        std::fs::create_dir_all(&dir).unwrap();
        let _sandbox = crate::paths::ScopedTestDataDir::temp_unique("folia_tooltip");
        let (hwnd, com, mut r) = create_offscreen_test_renderer(windows::core::w!("FoliaTooltip"));
        let previous = i18n::active_language();
        let _dark = ScopedDarkTheme::enter();
        let mut ui = AppUi::new(0);
        ui.is_window_focused = true;
        ui.show_settings_overlay = false;
        ui.show_lyrics_overlay = true;
        ui.lyrics_open_spring.snap(1.0);
        ui.lyrics_view.immersive_corner_alphas = [1.0; 4];
        ui.smtc.title = "First Light".into();
        ui.smtc.artist = "North Shore".into();
        ui.smtc.status = "Paused".into();
        ui.smtc.duration_sec = 244.0;
        ui.smtc.position_sec = 123.0;
        for (w, h, dpi, lang, instant) in [
            (3105, 1814, 2.25, AppLanguage::ZhCn, false),
            (420, 600, 1.0, AppLanguage::En, true),
            (960, 900, 1.5, AppLanguage::Ja, false),
        ] {
            i18n::set_active_language(lang);
            r.resize(w, h, dpi);
            let win = RectF::new(0.0, 0.0, r.logical_width(), r.logical_height());
            let draw_chrome = |ui: &mut AppUi, r: &mut D2DRenderer| {
                r.begin_draw(Color::rgb(54, 48, 67));
                ui.lyrics_view.clear_custom_stage_chrome_hits();
                ui.lyrics_view.draw_custom_stage_chrome(
                    r, win, &ui.smtc, None, false, 0.0, false, false, ui.mouse_pos,
                    false, false, instant, false, 1.0, false, true,
                );
            };
            ui.mouse_pos = (-1.0, -1.0);
            draw_chrome(&mut ui, &mut r);
            r.end_draw_and_present(false);
            let zones = ui.lyrics_view.hit_zones.clone();
            let mut count = 0;
            for z in &zones {
                if ui.tip_for_lyrics(&z.action).is_none() {
                    continue;
                }
                let y = if z.rect.center_y() < win.center_y() { z.rect.bottom() - 0.1 } else { z.rect.y + 0.1 };
                ui.mouse_pos = (z.rect.center_x(), y);
                ui.tooltip = Tooltip::default();
                let at = ui.tooltip_spot().expect("real lyrics button");
                assert_eq!(at.rect, z.rect);
                let t = Instant::now();
                for i in 0..3 {
                    ui.tooltip.step(Some(at.clone()), y, t + DWELL * i, FADE_IN_SEC, instant);
                }
                assert_eq!(ui.tooltip.alpha, 1.0);
                draw_chrome(&mut ui, &mut r);
                let b = ui.draw_tooltip_surface(&mut r, win, false).unwrap();
                assert_folia_label(win, dpi, &zones, z.rect, b);
                r.end_draw_and_present(false);
                assert_eq!(r.total_d2d_end_draw_errors(), 0);
                let name = match z.action {
                    LyricsHitAction::CloseLyrics if z.rect.center_y() < win.center_y() => "collapse",
                    LyricsHitAction::CloseLyrics if z.rect.w >= 40.0 => "cover",
                    LyricsHitAction::OpenTranslationMenu(_) => "translation",
                    LyricsHitAction::TogglePlayPause => "play",
                    _ => "",
                };
                if !name.is_empty() {
                    r.save_backbuffer_to_png(&dir.join(format!("tooltip-{w}-{name}.png"))).unwrap();
                }
                count += 1;
            }
            assert!(count >= 9);
            assert!(!ui.lyrics_webview_host.is_mounted());
        }
        drop(ui);
        i18n::set_active_language(previous);
        drop(r);
        destroy_offscreen_test_window(hwnd, com);
    }

    #[test]
    fn exclusive_volume_tip_follows_slider_and_never_changes_the_volume() {
        let _sandbox = crate::paths::ScopedTestDataDir::temp_unique("exclusive_volume_tip");
        let mut ui = AppUi::new(0);
        ui.route_trans = 1.0;
        ui.is_window_focused = true;
        ui.show_settings_overlay = false;
        ui.settings.playback_backend = PlaybackBackend::AppleMusicNative;
        ui.settings.am_exclusive_enabled = false;
        ui.am_exclusive_status = Default::default();
        let before = ui.settings.playback_volume;
        let slider = RectF::new(100.0, 240.0, 112.0, 32.0);
        ui.hit_regions = vec![HitRegion { rect: slider, action: UiAction::ScrubPopoverVolume(slider) }];
        ui.mouse_pos = (110.0, 250.0);
        assert!(ui.tooltip_spot().is_none());
        ui.settings.am_exclusive_enabled = true;
        assert_eq!(ui.tooltip_spot().unwrap().label.as_ref(), AppUi::EXCLUSIVE_VOLUME_NOTE);

        ui.show_volume_popover = true;
        ui.volume_popover_rect = RectF::new(96.0, 100.0, 38.0, 132.0);
        ui.mouse_pos = (110.0, 150.0);
        assert_eq!(ui.tooltip_spot().unwrap().rect, ui.volume_popover_rect);
        ui.mouse_pos = (240.0, 150.0);
        assert!(ui.tooltip_spot().is_none());
        ui.show_volume_popover = false;
        ui.playing_backend = Some(PlaybackBackend::Local);
        ui.mouse_pos = (110.0, 250.0);
        assert!(ui.tooltip_spot().is_none());
        assert_eq!(ui.settings.playback_volume, before);
    }

    #[test]
    fn only_icon_sized_buttons_get_a_label_and_menus_hide_it() {
        let _sandbox = crate::paths::ScopedTestDataDir::temp_unique("tooltip_spot");
        let mut ui = AppUi::new(0);
        ui.route_trans = 1.0;
        ui.is_window_focused = true;
        ui.show_settings_overlay = false;
        let bar = RectF::new(0.0, 0.0, 400.0, 60.0);
        let next = RectF::new(100.0, 14.0, 32.0, 32.0);
        ui.hit_regions = vec![
            HitRegion { rect: bar, action: UiAction::ToggleLyricsOverlay },
            HitRegion { rect: next, action: UiAction::NextTrack },
        ];
        ui.mouse_pos = (110.0, 30.0);
        let s = ui.tooltip_spot().expect("icon button");
        assert_eq!((s.label.as_ref(), s.keys), ("下一首", "Ctrl+→"));
        ui.mouse_pos = (300.0, 30.0);
        assert!(ui.tooltip_spot().is_none(), "the bar itself is no icon");
        ui.mouse_pos = (110.0, 30.0);
        ui.show_more_popover = true;
        assert!(ui.tooltip_spot().is_none());
        ui.show_more_popover = false;
        ui.mouse_down = true;
        assert!(ui.tooltip_spot().is_none());
    }
}
