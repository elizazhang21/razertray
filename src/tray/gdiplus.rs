//! Minimal GDI+ wrapper for anti-aliased tray icons and the Win11 flyout card.

use anyhow::{Result, bail};
use std::ptr;
use std::sync::OnceLock;
use windows_sys::Win32::Graphics::Gdi::HDC;
use windows_sys::Win32::Graphics::GdiPlus::{
    FillModeAlternate, FlushIntentionSync, FontStyleBold, FontStyleRegular, GdipAddPathArc,
    GdipAddPathLine, GdipClosePathFigure, GdipCreateBitmapFromScan0, GdipCreateFont,
    GdipCreateFontFamilyFromName, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1,
    GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush, GdipDeleteFont,
    GdipDeleteFontFamily, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDeleteStringFormat, GdipDisposeImage, GdipDrawLine, GdipDrawPath, GdipDrawString,
    GdipFillEllipse, GdipFillPath, GdipFillRectangle, GdipFlush, GdipGetImageGraphicsContext,
    GdipGraphicsClear, GdipSetSmoothingMode, GdipSetStringFormatAlign, GdipSetStringFormatFlags,
    GdipSetStringFormatLineAlign, GdipSetStringFormatTrimming, GdipSetTextRenderingHint,
    GdiplusStartup, GdiplusStartupInput, GpBitmap, GpBrush, GpFont, GpFontFamily, GpGraphics,
    GpImage, GpPath, GpPen, GpSolidFill, GpStringFormat, Ok as GdipOk, RectF,
    SmoothingModeAntiAlias, StringAlignment, StringAlignmentCenter, StringAlignmentFar,
    StringAlignmentNear, StringFormatFlagsNoWrap, StringTrimmingEllipsisCharacter,
    StringTrimmingNone, TextRenderingHintAntiAliasGridFit, TextRenderingHintClearTypeGridFit,
    UnitPixel,
};

/// `PixelFormat32bppARGB` from Windows `gdipluspixelformats.h`.
const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200A;

static GDIP_TOKEN: OnceLock<Result<usize, i32>> = OnceLock::new();

/// Initializes GDI+ once per process.
pub(super) fn ensure_init() -> Result<()> {
    let result = GDIP_TOKEN.get_or_init(|| {
        let mut token = 0usize;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        // SAFETY: `token` and `input` are valid stack values; `output` is optional.
        let status = unsafe { GdiplusStartup(&raw mut token, &raw const input, ptr::null_mut()) };
        if status == GdipOk {
            Ok(token)
        } else {
            Err(status)
        }
    });
    match result {
        Ok(_) => Ok(()),
        Err(status) => bail!("GdiplusStartup failed with status {status}"),
    }
}

/// Horizontal text alignment.
#[derive(Clone, Copy, Debug)]
pub(super) enum HAlign {
    Left,
    Center,
    Right,
}

/// Vertical text alignment.
#[derive(Clone, Copy, Debug)]
pub(super) enum VAlign {
    Center,
}

impl HAlign {
    const fn to_gdip(self) -> StringAlignment {
        match self {
            Self::Left => StringAlignmentNear,
            Self::Center => StringAlignmentCenter,
            Self::Right => StringAlignmentFar,
        }
    }
}

impl VAlign {
    const fn to_gdip(self) -> StringAlignment {
        match self {
            Self::Center => StringAlignmentCenter,
        }
    }
}

/// Packs `(r, g, b, a)` into GDI+ `ARGB` (`0xAARRGGBB`).
pub(super) const fn argb(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

/// RAII handle over a GDI+ `GpGraphics` context.
pub(super) struct Graphics {
    raw: *mut GpGraphics,
}

impl Graphics {
    /// Creates an anti-aliased GDI+ graphics context targeting an opaque `hdc`
    /// with `ClearType` text rendering for sharp, weighty CJK and Latin glyphs.
    pub(super) fn from_hdc(hdc: HDC) -> Result<Self> {
        ensure_init()?;
        let mut raw: *mut GpGraphics = ptr::null_mut();
        // SAFETY: `hdc` is a valid Win32 device context owned by the caller.
        let status = unsafe { GdipCreateFromHDC(hdc, &raw mut raw) };
        if status != GdipOk || raw.is_null() {
            bail!("GdipCreateFromHDC failed with status {status}");
        }
        let gfx = Self { raw };
        gfx.enable_antialias(true);
        Ok(gfx)
    }

    fn from_bitmap(bitmap: *mut GpBitmap) -> Result<Self> {
        let mut raw: *mut GpGraphics = ptr::null_mut();
        // SAFETY: `GpBitmap` inherits from `GpImage` in GDI+; `bitmap` is valid.
        let status = unsafe { GdipGetImageGraphicsContext(bitmap.cast::<GpImage>(), &raw mut raw) };
        if status != GdipOk || raw.is_null() {
            bail!("GdipGetImageGraphicsContext failed with status {status}");
        }
        let gfx = Self { raw };
        gfx.enable_antialias(false);
        Ok(gfx)
    }

    fn enable_antialias(&self, cleartype: bool) {
        let hint = if cleartype {
            TextRenderingHintClearTypeGridFit
        } else {
            TextRenderingHintAntiAliasGridFit
        };
        // SAFETY: `self.raw` is a live `GpGraphics` handle.
        unsafe {
            GdipSetSmoothingMode(self.raw, SmoothingModeAntiAlias);
            GdipSetTextRenderingHint(self.raw, hint);
        }
    }

    pub(super) fn clear(&self, color: u32) {
        // SAFETY: `self.raw` is a live `GpGraphics` handle.
        unsafe {
            GdipGraphicsClear(self.raw, color);
        }
    }

    pub(super) fn fill_rect(&self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        let Some(brush) = SolidBrush::new(color) else {
            return;
        };
        // SAFETY: `self.raw` and `brush.raw` are live GDI+ handles.
        unsafe {
            GdipFillRectangle(self.raw, brush.as_brush(), x, y, w, h);
        }
    }

    pub(super) fn fill_round_rect(&self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: u32) {
        let Some(brush) = SolidBrush::new(color) else {
            return;
        };
        let Some(path) = rounded_rect_path(x, y, w, h, radius) else {
            return;
        };
        // SAFETY: `self.raw`, `brush`, and `path` are live GDI+ handles.
        unsafe {
            GdipFillPath(self.raw, brush.as_brush(), path.raw);
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "rounded rectangle stroke takes geometry, width and color"
    )]
    pub(super) fn stroke_round_rect(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke_width: f32,
        color: u32,
    ) {
        let Some(pen) = Pen::new(color, stroke_width) else {
            return;
        };
        let Some(path) = rounded_rect_path(x, y, w, h, radius) else {
            return;
        };
        // SAFETY: `self.raw`, `pen`, and `path` are live GDI+ handles.
        unsafe {
            GdipDrawPath(self.raw, pen.raw, path.raw);
        }
    }

    pub(super) fn fill_ellipse(&self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        let Some(brush) = SolidBrush::new(color) else {
            return;
        };
        // SAFETY: `self.raw` and `brush` are live GDI+ handles.
        unsafe {
            GdipFillEllipse(self.raw, brush.as_brush(), x, y, w, h);
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "arc stroke takes bounds, angles, width and color"
    )]
    pub(super) fn stroke_arc(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        start_deg: f32,
        sweep_deg: f32,
        stroke_width: f32,
        color: u32,
    ) {
        let Some(pen) = Pen::new(color, stroke_width) else {
            return;
        };
        let Some(path) = Path::new() else {
            return;
        };
        // SAFETY: `self.raw`, `pen`, and `path` are live GDI+ handles.
        unsafe {
            GdipAddPathArc(path.raw, x, y, w, h, start_deg, sweep_deg);
            GdipDrawPath(self.raw, pen.raw, path.raw);
        }
    }

    pub(super) fn draw_line(
        &self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        stroke_width: f32,
        color: u32,
    ) {
        let Some(pen) = Pen::new(color, stroke_width) else {
            return;
        };
        // SAFETY: `self.raw` and `pen` are live GDI+ handles.
        unsafe {
            GdipDrawLine(self.raw, pen.raw, x1, y1, x2, y2);
        }
    }

    pub(super) fn fill_polygon(&self, points: &[(f32, f32)], color: u32) {
        if points.len() < 3 {
            return;
        }
        let Some(brush) = SolidBrush::new(color) else {
            return;
        };
        let Some(path) = Path::new() else {
            return;
        };
        // SAFETY: `self.raw`, `brush`, and `path` are live GDI+ handles.
        unsafe {
            for window in points.windows(2) {
                GdipAddPathLine(path.raw, window[0].0, window[0].1, window[1].0, window[1].1);
            }
            GdipClosePathFigure(path.raw);
            GdipFillPath(self.raw, brush.as_brush(), path.raw);
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "text drawing requires layout, font and style parameters"
    )]
    pub(super) fn draw_text(
        &self,
        text: &str,
        font_family: &str,
        size_px: f32,
        bold: bool,
        rect: RectF,
        h_align: HAlign,
        v_align: VAlign,
        color: u32,
    ) {
        let Some(brush) = SolidBrush::new(color) else {
            return;
        };
        let Some(font) = Font::new(font_family, size_px, bold) else {
            return;
        };
        let Some(format) = StringFormat::new(h_align, v_align, true) else {
            return;
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        let Ok(len) = i32::try_from(wide.len()) else {
            return;
        };
        // SAFETY: `wide` lives through the call and has `len` UTF-16 code units;
        // all GDI+ handles are valid.
        unsafe {
            GdipDrawString(
                self.raw,
                wide.as_ptr(),
                len,
                font.raw,
                &raw const rect,
                format.raw,
                brush.as_brush().cast_const(),
            );
        }
    }

    /// Draws centered text without ellipsis trimming (for compact tray badges).
    pub(super) fn draw_badge_text(
        &self,
        text: &str,
        font_family: &str,
        size_px: f32,
        bold: bool,
        rect: RectF,
        color: u32,
    ) {
        let Some(brush) = SolidBrush::new(color) else {
            return;
        };
        let Some(font) = Font::new(font_family, size_px, bold) else {
            return;
        };
        let Some(format) = StringFormat::new(HAlign::Center, VAlign::Center, false) else {
            return;
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        let Ok(len) = i32::try_from(wide.len()) else {
            return;
        };
        // SAFETY: `wide` lives through the call and has `len` UTF-16 code units;
        // all GDI+ handles are valid.
        unsafe {
            GdipDrawString(
                self.raw,
                wide.as_ptr(),
                len,
                font.raw,
                &raw const rect,
                format.raw,
                brush.as_brush().cast_const(),
            );
        }
    }

    /// Draws a clean vector wireless mouse icon centered at `(cx, cy)`.
    pub(super) fn draw_mouse_icon(&self, cx: f32, cy: f32, scale: f32, color: u32) {
        let w = 13.0 * scale;
        let h = 19.0 * scale;
        let x = cx - w / 2.0;
        let y = cy - h / 2.0;
        let stroke = (1.6 * scale).max(1.2);
        self.stroke_round_rect(x, y, w, h, w / 2.0, stroke, color);
        // Scroll wheel pill.
        let wheel_w = 2.4 * scale;
        let wheel_h = 4.6 * scale;
        self.fill_round_rect(
            cx - wheel_w / 2.0,
            y + 3.6 * scale,
            wheel_w,
            wheel_h,
            wheel_w / 2.0,
            color,
        );
    }

    /// Draws a clean vector headset icon centered at `(cx, cy)`.
    pub(super) fn draw_headset_icon(&self, cx: f32, cy: f32, scale: f32, color: u32) {
        let r = 8.0 * scale;
        let stroke = (1.7 * scale).max(1.2);
        // Headband arc across the top half.
        self.stroke_arc(
            cx - r,
            cy - r - 0.5 * scale,
            r * 2.0,
            r * 2.0,
            180.0,
            180.0,
            stroke,
            color,
        );
        // Left and right earcups.
        let cup_w = 3.8 * scale;
        let cup_h = 7.4 * scale;
        let cup_y = cy - 0.5 * scale;
        self.fill_round_rect(
            cx - r - cup_w * 0.45,
            cup_y,
            cup_w,
            cup_h,
            1.8 * scale,
            color,
        );
        self.fill_round_rect(
            cx + r - cup_w * 0.55,
            cup_y,
            cup_w,
            cup_h,
            1.8 * scale,
            color,
        );
    }

    /// Draws a crisp lightning bolt centered at `(cx, cy)`.
    pub(super) fn draw_lightning_icon(&self, cx: f32, cy: f32, scale: f32, color: u32) {
        let pts = [
            (cx + 1.2 * scale, cy - 6.0 * scale),
            (cx - 3.6 * scale, cy + 0.6 * scale),
            (cx - 0.2 * scale, cy + 0.6 * scale),
            (cx - 1.4 * scale, cy + 6.0 * scale),
            (cx + 3.6 * scale, cy - 0.8 * scale),
            (cx + 0.2 * scale, cy - 0.8 * scale),
        ];
        self.fill_polygon(&pts, color);
    }

    pub(super) fn flush(&self) {
        // SAFETY: `self.raw` is a live `GpGraphics` handle.
        unsafe {
            GdipFlush(self.raw, FlushIntentionSync);
        }
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by GDI+ and is owned exclusively by `self`.
        unsafe {
            GdipDeleteGraphics(self.raw);
        }
    }
}

/// Offscreen BGRA pixel buffer rendered with GDI+ and convertible to RGBA for `tray_icon::Icon`.
pub(super) struct OffscreenRgba {
    size: u32,
    pixels: Vec<u8>,
}

impl OffscreenRgba {
    pub(super) fn render(size: u32, draw: impl FnOnce(&Graphics)) -> Result<Self> {
        ensure_init()?;
        let dim = i32::try_from(size)?;
        let stride = dim * 4;
        let mut pixels = vec![0u8; usize::try_from(dim * stride)?];
        let mut bitmap: *mut GpBitmap = ptr::null_mut();

        // SAFETY: `pixels` has `dim * stride` bytes and stays pinned in place until
        // `bitmap` and `gfx` are dropped before `pixels` is modified or returned.
        let status = unsafe {
            GdipCreateBitmapFromScan0(
                dim,
                dim,
                stride,
                PIXEL_FORMAT_32BPP_ARGB,
                pixels.as_ptr(),
                &raw mut bitmap,
            )
        };
        if status != GdipOk || bitmap.is_null() {
            bail!("GdipCreateBitmapFromScan0 failed with status {status}");
        }

        let draw_result = Graphics::from_bitmap(bitmap).map(|gfx| {
            gfx.clear(0);
            draw(&gfx);
            gfx.flush();
        });

        // SAFETY: `bitmap` is no longer referenced by `Graphics` (dropped above).
        unsafe { GdipDisposeImage(bitmap.cast::<GpImage>()) };
        draw_result?;

        // Convert BGRA (GDI+ scan0) -> RGBA (tray_icon::Icon).
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        Ok(Self { size, pixels })
    }

    pub(super) fn into_parts(self) -> (Vec<u8>, u32) {
        (self.pixels, self.size)
    }
}

struct SolidBrush {
    raw: *mut GpSolidFill,
}

impl SolidBrush {
    fn new(color: u32) -> Option<Self> {
        let mut raw: *mut GpSolidFill = ptr::null_mut();
        // SAFETY: `raw` is a valid out pointer.
        let status = unsafe { GdipCreateSolidFill(color, &raw mut raw) };
        (status == GdipOk && !raw.is_null()).then_some(Self { raw })
    }

    fn as_brush(&self) -> *mut GpBrush {
        self.raw.cast::<GpBrush>()
    }
}

impl Drop for SolidBrush {
    fn drop(&mut self) {
        // SAFETY: `GpSolidFill` inherits from `GpBrush` and is owned by `self`.
        unsafe {
            GdipDeleteBrush(self.raw.cast::<GpBrush>());
        }
    }
}

struct Pen {
    raw: *mut GpPen,
}

impl Pen {
    fn new(color: u32, width: f32) -> Option<Self> {
        let mut raw: *mut GpPen = ptr::null_mut();
        // SAFETY: `raw` is a valid out pointer.
        let status = unsafe { GdipCreatePen1(color, width, UnitPixel, &raw mut raw) };
        (status == GdipOk && !raw.is_null()).then_some(Self { raw })
    }
}

impl Drop for Pen {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is owned exclusively by `self`.
        unsafe {
            GdipDeletePen(self.raw);
        }
    }
}

struct Path {
    raw: *mut GpPath,
}

impl Path {
    fn new() -> Option<Self> {
        let mut raw: *mut GpPath = ptr::null_mut();
        // SAFETY: `raw` is a valid out pointer.
        let status = unsafe { GdipCreatePath(FillModeAlternate, &raw mut raw) };
        (status == GdipOk && !raw.is_null()).then_some(Self { raw })
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is owned exclusively by `self`.
        unsafe {
            GdipDeletePath(self.raw);
        }
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    let path = Path::new()?;
    let rad = radius.clamp(0.0, (w / 2.0).min(h / 2.0));
    let diam = rad * 2.0;
    if diam <= 0.01 {
        // SAFETY: `path.raw` is a live `GpPath` handle.
        unsafe {
            GdipAddPathLine(path.raw, x, y, x + w, y);
            GdipAddPathLine(path.raw, x + w, y, x + w, y + h);
            GdipAddPathLine(path.raw, x + w, y + h, x, y + h);
            GdipClosePathFigure(path.raw)
        };
        return Some(path);
    }
    // SAFETY: `path.raw` is a live `GpPath` handle.
    unsafe {
        GdipAddPathArc(path.raw, x, y, diam, diam, 180.0, 90.0);
        GdipAddPathArc(path.raw, x + w - diam, y, diam, diam, 270.0, 90.0);
        GdipAddPathArc(path.raw, x + w - diam, y + h - diam, diam, diam, 0.0, 90.0);
        GdipAddPathArc(path.raw, x, y + h - diam, diam, diam, 90.0, 90.0);
        GdipClosePathFigure(path.raw)
    };
    Some(path)
}

struct Font {
    family: *mut GpFontFamily,
    raw: *mut GpFont,
}

impl Font {
    fn new(name: &str, size_px: f32, bold: bool) -> Option<Self> {
        let mut wide: Vec<u16> = name.encode_utf16().collect();
        wide.push(0);
        let mut family: *mut GpFontFamily = ptr::null_mut();
        // SAFETY: `wide` is null-terminated UTF-16.
        let status = unsafe {
            GdipCreateFontFamilyFromName(wide.as_ptr(), ptr::null_mut(), &raw mut family)
        };
        if status != GdipOk || family.is_null() {
            return None;
        }
        let style = if bold {
            FontStyleBold
        } else {
            FontStyleRegular
        };
        let mut raw: *mut GpFont = ptr::null_mut();
        // SAFETY: `family` is a valid `GpFontFamily`.
        let status = unsafe { GdipCreateFont(family, size_px, style, UnitPixel, &raw mut raw) };
        if status != GdipOk || raw.is_null() {
            // SAFETY: `family` was created above and must be freed on error.
            unsafe { GdipDeleteFontFamily(family) };
            return None;
        }
        Some(Self { family, raw })
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        // SAFETY: `raw` and `family` are owned exclusively by `self`.
        unsafe {
            GdipDeleteFont(self.raw);
            GdipDeleteFontFamily(self.family);
        }
    }
}

struct StringFormat {
    raw: *mut GpStringFormat,
}

impl StringFormat {
    fn new(h_align: HAlign, v_align: VAlign, ellipsis: bool) -> Option<Self> {
        let mut raw: *mut GpStringFormat = ptr::null_mut();
        // SAFETY: `raw` is a valid out pointer.
        let status = unsafe { GdipCreateStringFormat(0, 0, &raw mut raw) };
        if status != GdipOk || raw.is_null() {
            return None;
        }
        let trimming = if ellipsis {
            StringTrimmingEllipsisCharacter
        } else {
            StringTrimmingNone
        };
        // SAFETY: `raw` is a live `GpStringFormat`.
        unsafe {
            GdipSetStringFormatFlags(raw, StringFormatFlagsNoWrap);
            GdipSetStringFormatTrimming(raw, trimming);
            GdipSetStringFormatAlign(raw, h_align.to_gdip());
            GdipSetStringFormatLineAlign(raw, v_align.to_gdip())
        };
        Some(Self { raw })
    }
}

impl Drop for StringFormat {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is owned exclusively by `self`.
        unsafe {
            GdipDeleteStringFormat(self.raw);
        }
    }
}
