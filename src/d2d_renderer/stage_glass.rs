//! Folia uses a child HWND. Leave the browser intact so the glass can sample
//! the actual lyrics background, and keep all controls in the player renderer.
//! Only move the player visual above the child once we have an opaque lower
//! visual and a working, separate native hit-test surface.
use super::stage_input::StageInput;
use super::*;
use crate::liquid_glass_gpu::{resolve_glass_optics, LiquidGlassStyle, FROSTED_BLUR_DIP};
use std::cell::RefCell;
use windows::Win32::Foundation::POINT;

/// Stable inputs to the WebView backdrop. Keep tint, hover, press and other
/// native-only properties out of the STA mailbox's change detection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum StageGlassMaterial {
    Liquid { style: LiquidGlassStyle, strength: f32, blend: f32 },
    Frosted,
    Solid,
}

impl Default for StageGlassMaterial {
    fn default() -> Self {
        Self::Liquid { style: LiquidGlassStyle::Auto, strength: 1.0, blend: 1.0 }
    }
}

#[derive(Clone, Copy, serde::Serialize)]
struct Lens {
    blur: f32,
    refr: f32,
    reach: f32,
    edge: f32,
    saturation: f32,
}

impl StageGlassMaterial {
    /// Resolve only when the worker actually posts a new layout or material.
    /// At unit DPR all distances are DIPs. The WebView must not apply the
    /// button size reduction again when converting the bounds to CSS pixels.
    pub(crate) fn optics(self) -> impl serde::Serialize {
        #[derive(serde::Serialize)]
        struct Optics {
            player: Lens,
            button: Lens,
            solid: bool,
        }
        Optics {
            player: self.lens(false),
            button: self.lens(true),
            solid: self == Self::Solid,
        }
    }

    fn lens(self, button: bool) -> Lens {
        let Self::Liquid { style, strength, blend } = self else {
            // The dedicated FrostedGlass shader uses a Gaussian and no lens.
            return Lens { blur: FROSTED_BLUR_DIP, refr: 0., reach: 0., edge: 0., saturation: 1.8 };
        };
        let (width, height, tint) = if button {
            (Theme::TOP_BAR_H, Theme::TOP_BAR_H, Theme::GLASS_BTN_FILL)
        } else {
            (Theme::MINI_PLAYER_MAX_WIDTH, Theme::MINI_PLAYER_HEIGHT, Theme::GLASS_REGULAR_FILL)
        };
        let opt = resolve_glass_optics(&GlassSurfaceParams {
            rect_px: RectF::new(0., 0., width, height),
            radius_px: height * 0.5,
            dpr: 1.,
            sigma_dip: if button { 14. } else { 20. },
            tint,
            rim_mul: 1.,
            refraction_blend: blend,
            hover_t: 0.,
            press_t: 0.,
            caustic_px: (0., 0.),
            caustic_strength: 0.,
            shadow_close_a: 0.,
            shadow_far_a: 0.,
            shadow_dy_dip: 0.,
            is_button: button,
            is_prominent_light: false,
            solid_bg: None,
            blur_boost: 0.,
            tuning: LiquidGlassTuning { style, refraction_strength: strength, ..Default::default() },
            light_mode: false,
            frosted_only: false,
            menu: false,
        });
        Lens {
            blur: opt.backdrop_blur_px,
            refr: opt.refraction_px * blend,
            reach: opt.edge_reach * blend,
            edge: opt.edge_width,
            saturation: opt.vibrancy_sat,
        }
    }
}

#[derive(Default)]
pub(super) struct StageLayers {
    planes: Option<Planes>,
    tried: bool,
    requested: bool,
    revealed: Cell<bool>,
    input_failed: bool,
    // Control layout belongs to the native renderer. This same list feeds the
    // input region and the blur masks, including while the player is moving.
    lenses: RefCell<Vec<(RectF, f32)>>,
}

struct Planes {
    upper: IDCompositionTarget,
    backing: IDCompositionVisual,
    input: StageInput,
}

impl Planes {
    fn create(
        renderer: &D2DRenderer,
        hwnd: HWND,
        dev: &IDCompositionDevice,
    ) -> windows::core::Result<Self> {
        // DWM retains this tiny opaque tile even when Edge has no current
        // frame (resize, crash or suspension). Avoid a second 4K swap chain.
        unsafe {
            let upper = dev.CreateTargetForHwnd(hwnd, true)?;
            let backing = dev.CreateVisual()?;
            let tile = dev.CreateSurface(
                8,
                8,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?;
            let dc = renderer
                .d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let mut origin = POINT::default();
            let surface: IDXGISurface = tile.BeginDraw(None, &mut origin)?;
            let draw = (|| -> windows::core::Result<()> {
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    colorContext: std::mem::ManuallyDrop::new(None),
                };
                let target = dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
                dc.SetTarget(&target);
                dc.SetDpi(96.0, 96.0);
                dc.BeginDraw();
                // The device may provide a subrectangle in a shared atlas.
                dc.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: origin.x as f32,
                        top: origin.y as f32,
                        right: origin.x as f32 + 8.,
                        bottom: origin.y as f32 + 8.,
                    },
                    D2D1_ANTIALIAS_MODE_ALIASED,
                );
                dc.Clear(Some(&D2D1_COLOR_F {
                    r: 19. / 255.,
                    g: 19. / 255.,
                    b: 22. / 255.,
                    a: 1.,
                }));
                dc.PopAxisAlignedClip();
                let result = dc.EndDraw(None, None);
                dc.SetTarget(None::<&ID2D1Image>);
                result
            })();
            drop(surface);
            tile.EndDraw()?;
            draw?;
            backing.SetContent(&tile)?;
            // Overscan by a texel to avoid interpolation with transparent
            // pixels at the left/top edges. Cover up to DXGI's 16K limit.
            backing.SetTransform2(&Matrix3x2 {
                M11: 3072.,
                M22: 3072.,
                M31: -3072.,
                M32: -3072.,
                ..Matrix3x2::identity()
            })?;
            let input = StageInput::create(hwnd)?;
            Ok(Self {
                upper,
                backing,
                input,
            })
        }
    }

    fn set_order(
        &self,
        dev: &IDCompositionDevice,
        lower: &IDCompositionTarget,
        main: &IDCompositionVisual,
        front: bool,
    ) -> windows::core::Result<()> {
        // A single composition transaction moves the *same* visual (and
        // therefore the same swap chain). No interval with an unbacked window.
        unsafe {
            if front {
                lower.SetRoot(&self.backing)?;
                self.upper.SetRoot(main)?;
            } else {
                self.upper.SetRoot(None::<&IDCompositionVisual>)?;
                lower.SetRoot(main)?;
            }
            dev.Commit()
        }
    }
}

impl D2DRenderer {
    pub(crate) fn begin_stage_frame(&mut self, owner: isize, requested: bool) {
        let stage = &mut self.stage_layers;
        stage.revealed.set(false);
        stage.lenses.get_mut().clear();
        if !requested {
            stage.input_failed = false;
        }
        let requested = requested && !stage.input_failed;
        stage.requested = requested;
        if !requested {
            if let Some(p) = &mut stage.planes {
                p.input.hide();
            }
            stage.tried = false;
            // The old frame may still be transparent. Only lower the player
            // after its first opaque frame has reached Present.
            return;
        }
        if self.composes_above_children || stage.tried || owner == 0 {
            return;
        }
        stage.tried = true;
        let (Some(dev), Some(lower), Some(main)) =
            (&self.dcomp_device, &self.dcomp_target, &self.dcomp_visual)
        else {
            return;
        };
        if self.stage_layers.planes.is_none() {
            match Planes::create(self, HWND(owner as _), dev) {
                Ok(p) => self.stage_layers.planes = Some(p),
                Err(e) => {
                    crate::logger::warn("lyrics-glass", &format!("Using native fallback: {e}"));
                    return;
                }
            }
        }
        if let Some(p) = &self.stage_layers.planes {
            match p.set_order(dev, lower, main, true) {
                Ok(()) => {
                    self.composes_above_children = true;
                    crate::logger::info(
                        "lyrics-glass",
                        "Native controls above live Folia, opaque backing connected",
                    );
                }
                Err(e) => {
                    let _ = p.set_order(dev, lower, main, false);
                    crate::logger::warn("lyrics-glass", &format!("Cannot raise foreground: {e}"));
                }
            }
        }
    }

    pub(super) fn finish_stage_frame(&mut self) {
        if !self.composes_above_children || self.stage_layers.requested {
            return;
        }
        if let (Some(p), Some(dev), Some(lower), Some(main)) = (
            &self.stage_layers.planes,
            &self.dcomp_device,
            &self.dcomp_target,
            &self.dcomp_visual,
        ) {
            if p.set_order(dev, lower, main, false).is_ok() {
                self.composes_above_children = false;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn reveal_live_stage(&self) -> bool {
        self.reveal_stage_in(None)
    }

    /// Let the live child appear through the growing player outline. Drawing
    /// straight into the foreground avoids resizing Edge, sampling its text
    /// into a bitmap or allocating a second full-screen transition texture.
    pub(crate) fn reveal_stage_in(&self, card: Option<(RectF, f32)>) -> bool {
        if !self.composes_above_children
            || !self.stage_layers.requested
            || self.stage_layers.planes.is_none()
            || self.is_in_lyrics_transition_sheet()
        {
            return false;
        }
        // The lower visual is solid. Only the foreground is transparent.
        unsafe {
            if let Some((bounds, radius)) = card {
                if !(bounds.w > 0. && bounds.h > 0.) {
                    return false;
                }
                let previous = self.dc.GetPrimitiveBlend();
                self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
                self.paint_round_rect(bounds, radius, Color::rgba(0, 0, 0, 0.));
                self.dc.SetPrimitiveBlend(previous);
            } else {
                self.dc.Clear(Some(&D2D1_COLOR_F::default()));
            }
        }
        self.stage_layers.revealed.set(true);
        true
    }

    pub(crate) fn live_stage_glass(&self) -> bool {
        self.composes_above_children && self.stage_layers.revealed.get()
    }

    pub(crate) fn stage_glass_material(&self) -> StageGlassMaterial {
        if !self.surface_style.uses_live_backdrop() {
            return StageGlassMaterial::Solid;
        }
        if self.surface_style == UiSurfaceStyle::FrostedGlass {
            return StageGlassMaterial::Frosted;
        }
        StageGlassMaterial::Liquid {
            style: self.glass_tuning.style,
            strength: self.glass_tuning.refraction_strength,
            // Bound the number of displacement maps during a performance fade.
            blend: (self.glass_refraction_blend * 4.).round() * 0.25,
        }
    }

    pub(super) fn is_stage_lens(&self, px: RectF) -> bool {
        if !self.live_stage_glass() {
            return false;
        }
        let s = self.dpi_scale.max(1.);
        self.stage_layers.lenses.borrow().iter().any(|(r, _)| {
            // Floating buttons grow and move slightly with the pointer.
            (r.center_x() - px.center_x() / s).abs() < 2.
                && (r.center_y() - px.center_y() / s).abs() < 2.
                && (r.w - px.w / s).abs() < 6.
                && (r.h - px.h / s).abs() < 6.
        })
    }

    pub(crate) fn stage_owns_cursor(&self) -> bool {
        self.composes_above_children
            && self
                .stage_layers
                .planes
                .as_ref()
                .is_some_and(|p| p.input.owns_cursor())
    }

    pub(crate) fn record_stage_lens(&self, rect: RectF, radius: f32) {
        if self.composes_above_children && self.stage_layers.requested {
            self.stage_layers.lenses.borrow_mut().push((rect, radius));
        }
    }

    pub(crate) fn sync_stage_lenses(&mut self, interactive: bool) -> &[(RectF, f32)] {
        let stage = &mut self.stage_layers;
        if !self.composes_above_children || !stage.requested {
            return &[];
        }
        let Some(p) = &mut stage.planes else {
            return &[];
        };
        let rects = stage.lenses.get_mut();
        if !interactive || rects.is_empty() {
            p.input.hide();
        } else if !p
            .input
            .show(self.width_px, self.height_px, self.dpi_scale, rects)
        {
            // Fall back to the ordinary opaque player and separate regions
            // next frame if native hit testing couldn't be established.
            stage.input_failed = true;
            p.input.hide();
            return &[];
        }
        rects
    }
}
