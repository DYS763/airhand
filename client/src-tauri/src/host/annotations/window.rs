use std::ffi::c_void;
use std::ptr::null_mut;

use airhand_proto::session::{ANNOTATION_SCALE, DisplayInfo};
use anyhow::{Context, Result, ensure};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, SIZE};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC,
    HGDIOBJ, SelectObject,
};
use windows::Win32::Graphics::GdiPlus::{
    FlushIntentionSync, FontStyleBold, GdipCreateBitmapFromScan0, GdipCreateFont, GdipCreatePen1,
    GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush, GdipDeleteFont,
    GdipDeleteFontFamily, GdipDeleteGraphics, GdipDeletePen, GdipDeleteStringFormat,
    GdipDisposeImage, GdipDrawLines, GdipDrawString, GdipFillEllipse, GdipFlush,
    GdipGetGenericFontFamilySansSerif, GdipGetImageGraphicsContext, GdipGraphicsClear,
    GdipMeasureString, GdipResetWorldTransform, GdipScaleWorldTransform, GdipSetPageUnit,
    GdipSetPenEndCap, GdipSetPenLineJoin, GdipSetPenStartCap, GdipSetSmoothingMode,
    GdipSetTextRenderingHint, GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GpBitmap,
    GpFont, GpFontFamily, GpGraphics, GpPen, GpSolidFill, GpStringFormat, LineCapRound,
    LineJoinRound, MatrixOrderPrepend, PointF, RectF, SmoothingModeAntiAlias, Status,
    StringFormatFlagsNoClip, StringFormatFlagsNoWrap, TextRenderingHintAntiAlias, UnitPixel,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use super::{Mark, Shape};

const INK: u32 = 0xffff_df40;
const OUTLINE: u32 = 0xff15_1515;
// gdipluspixelformats.h: 32-bit premultiplied ARGB, matching UpdateLayeredWindow.
const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000e_200b;

fn check(status: Status) -> Result<()> {
    ensure!(status.0 == 0, "GDI+ status {}", status.0);
    Ok(())
}

pub(super) struct GdiPlus(usize);

impl GdiPlus {
    pub fn new() -> Result<Self> {
        let mut token = 0;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        unsafe { check(GdiplusStartup(&mut token, &input, null_mut()))? };
        Ok(Self(token))
    }
}

impl Drop for GdiPlus {
    fn drop(&mut self) {
        unsafe { GdiplusShutdown(self.0) }
    }
}

pub(super) struct Window(HWND);

impl Window {
    pub fn new() -> Result<Self> {
        unsafe {
            let window = Self(
                CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_TOPMOST
                        | WS_EX_NOACTIVATE
                        | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    None,
                    None,
                )
                .context("creating annotation window")?,
            );
            SetWindowDisplayAffinity(window.0, WDA_EXCLUDEFROMCAPTURE)
                .context("excluding annotations from desktop capture")?;
            let mut affinity = 0;
            GetWindowDisplayAffinity(window.0, &mut affinity)
                .context("GetWindowDisplayAffinity")?;
            ensure!(
                affinity == WDA_EXCLUDEFROMCAPTURE.0,
                "GetWindowDisplayAffinity returned {affinity:#x}, expected WDA_EXCLUDEFROMCAPTURE"
            );
            Ok(window)
        }
    }

    pub fn pump_messages() {
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
    }

    fn update(&self, display: &DisplayInfo, dc: HDC) -> Result<()> {
        let origin = POINT {
            x: display.x,
            y: display.y,
        };
        let size = SIZE {
            cx: display.width as i32,
            cy: display.height as i32,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        unsafe {
            UpdateLayeredWindow(
                self.0,
                None,
                Some(&origin),
                Some(&size),
                Some(dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .context("presenting annotations")?;
            let _ = ShowWindow(self.0, SW_SHOWNOACTIVATE);
        }
        Ok(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

struct Bitmap {
    dc: HDC,
    dib: HBITMAP,
    bits: *mut c_void,
}

impl Bitmap {
    fn new(width: i32, height: i32) -> Result<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let mut image = Self {
                dc: CreateCompatibleDC(None),
                dib: HBITMAP::default(),
                bits: null_mut(),
            };
            ensure!(!image.dc.is_invalid(), "creating annotation device context");
            image.dib = CreateDIBSection(
                Some(image.dc),
                &info,
                DIB_RGB_COLORS,
                &mut image.bits,
                None,
                0,
            )?;
            let previous = SelectObject(image.dc, HGDIOBJ(image.dib.0));
            ensure!(!previous.is_invalid(), "selecting annotation bitmap");
            Ok(image)
        }
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
            if !self.dib.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.dib.0));
            }
        }
    }
}

// Own the GDI+ handles alongside the DIB they reference; fields drop in declaration order.
macro_rules! handle {
    ($name:ident, $native:ty, $destroy:ident) => {
        struct $name(*mut $native);
        impl $name {
            fn new(create: impl FnOnce(*mut *mut $native) -> Status) -> Result<Self> {
                let mut ptr = null_mut();
                check(create(&mut ptr))?;
                Ok(Self(ptr))
            }
        }
        impl Drop for $name {
            fn drop(&mut self) {
                unsafe {
                    let _ = $destroy(self.0.cast());
                }
            }
        }
    };
}

handle!(Image, GpBitmap, GdipDisposeImage);
handle!(Graphics, GpGraphics, GdipDeleteGraphics);
handle!(Pen, GpPen, GdipDeletePen);
handle!(Brush, GpSolidFill, GdipDeleteBrush);
handle!(FontFamily, GpFontFamily, GdipDeleteFontFamily);
handle!(Font, GpFont, GdipDeleteFont);
handle!(Format, GpStringFormat, GdipDeleteStringFormat);

pub(super) struct Overlay {
    window: Window,
    drawing: Drawing,
    _image: Image,
    bitmap: Bitmap,
}

impl Overlay {
    pub fn new(display: &DisplayInfo) -> Result<Self> {
        let window = Window::new()?;
        let width = display.width as i32;
        let height = display.height as i32;
        let bitmap = Bitmap::new(width, height)?;
        let image = Image::new(|ptr| unsafe {
            GdipCreateBitmapFromScan0(
                width,
                height,
                width * 4,
                PIXEL_FORMAT_32BPP_PARGB,
                Some(bitmap.bits.cast()),
                ptr,
            )
        })?;
        let drawing = Drawing::new(&image, width, height)?;
        Ok(Self {
            window,
            drawing,
            _image: image,
            bitmap,
        })
    }

    pub fn paint(&self, display: &DisplayInfo, marks: &[Mark]) -> Result<()> {
        self.render(marks)?;
        self.window.update(display, self.bitmap.dc)
    }

    fn render(&self, marks: &[Mark]) -> Result<()> {
        let graphics = self.drawing.graphics.0;
        unsafe {
            check(GdipGraphicsClear(graphics, 0))?;
        }
        for mark in marks {
            match &mark.shape {
                Shape::Pen(points) => self.drawing.stroke(points)?,
                Shape::Text(at, text) => self.drawing.text(*at, text)?,
            }
        }
        unsafe {
            check(GdipFlush(graphics, FlushIntentionSync))?;
        }
        Ok(())
    }
}

struct Drawing {
    graphics: Graphics,
    border: Pen,
    ink: Pen,
    border_brush: Brush,
    ink_brush: Brush,
    font: Font,
    format: Format,
    width: f32,
    height: f32,
    font_size: f32,
    line_width: f32,
    border_width: f32,
}

impl Drawing {
    fn new(image: &Image, width: i32, height: i32) -> Result<Self> {
        let width = width as f32;
        let height = height as f32;
        let unit = width.min(height) / 1000.0;
        let line_width = (5.0 * unit).max(2.0);
        let border_width = (8.0 * unit).max(3.0);
        let font_size = (32.0 * unit).max(12.0);
        let pen = |color, size| unsafe {
            let pen = Pen::new(|ptr| GdipCreatePen1(color, size, UnitPixel, ptr))?;
            check(GdipSetPenStartCap(pen.0, LineCapRound))?;
            check(GdipSetPenEndCap(pen.0, LineCapRound))?;
            check(GdipSetPenLineJoin(pen.0, LineJoinRound))?;
            Ok::<_, anyhow::Error>(pen)
        };

        unsafe {
            let graphics = Graphics::new(|ptr| GdipGetImageGraphicsContext(image.0.cast(), ptr))?;
            check(GdipSetPageUnit(graphics.0, UnitPixel))?;
            check(GdipSetSmoothingMode(graphics.0, SmoothingModeAntiAlias))?;
            check(GdipSetTextRenderingHint(
                graphics.0,
                TextRenderingHintAntiAlias,
            ))?;
            let family = FontFamily::new(|ptr| GdipGetGenericFontFamilySansSerif(ptr))?;
            Ok(Self {
                graphics,
                border: pen(OUTLINE, border_width)?,
                ink: pen(INK, line_width)?,
                border_brush: Brush::new(|ptr| GdipCreateSolidFill(OUTLINE, ptr))?,
                ink_brush: Brush::new(|ptr| GdipCreateSolidFill(INK, ptr))?,
                font: Font::new(|ptr| {
                    GdipCreateFont(family.0, font_size, FontStyleBold.0, UnitPixel, ptr)
                })?,
                format: Format::new(|ptr| {
                    GdipCreateStringFormat(
                        StringFormatFlagsNoWrap.0 | StringFormatFlagsNoClip.0,
                        0,
                        ptr,
                    )
                })?,
                width,
                height,
                font_size,
                line_width,
                border_width,
            })
        }
    }

    fn point(&self, [x, y]: [u16; 2]) -> PointF {
        PointF {
            X: f32::from(x) * self.width / f32::from(ANNOTATION_SCALE),
            Y: f32::from(y) * self.height / f32::from(ANNOTATION_SCALE),
        }
    }

    fn stroke(&self, points: &[[u16; 2]]) -> Result<()> {
        let points: Vec<_> = points.iter().map(|&p| self.point(p)).collect();
        unsafe {
            if let [p] = points.as_slice() {
                for (brush, width) in [
                    (&self.border_brush, self.border_width),
                    (&self.ink_brush, self.line_width),
                ] {
                    check(GdipFillEllipse(
                        self.graphics.0,
                        brush.0.cast(),
                        p.X - width / 2.0,
                        p.Y - width / 2.0,
                        width,
                        width,
                    ))?;
                }
            } else {
                for pen in [&self.border, &self.ink] {
                    check(GdipDrawLines(
                        self.graphics.0,
                        pen.0,
                        points.as_ptr(),
                        points.len() as i32,
                    ))?;
                }
            }
        }
        Ok(())
    }

    fn text(&self, at: [u16; 2], text: &str) -> Result<()> {
        let utf16: Vec<_> = text.encode_utf16().collect();
        let point = self.point(at);
        let right = at[0] > ANNOTATION_SCALE / 2;
        let available = if right { point.X } else { self.width - point.X };
        let graphics = self.graphics.0;
        let format = self.format.0;
        let text = PCWSTR(utf16.as_ptr());
        let len = utf16.len() as i32;
        let unconstrained = RectF {
            Width: 32768.0,
            Height: 1024.0,
            ..Default::default()
        };
        let mut measured = RectF::default();
        unsafe {
            check(GdipMeasureString(
                graphics,
                text,
                len,
                self.font.0,
                &unconstrained,
                format,
                &mut measured,
                null_mut(),
                null_mut(),
            ))?;
            let scale = (available / measured.Width.max(1.0)).min(1.0);
            check(GdipScaleWorldTransform(
                graphics,
                scale,
                1.0,
                MatrixOrderPrepend,
            ))?;
            let inset = (self.font_size / 18.0).max(1.0);
            let x = if right {
                point.X / scale - measured.Width
            } else {
                point.X / scale
            };
            let y = point.Y.min((self.height - measured.Height).max(0.0));
            let draw = |dx, dy, brush: &Brush| {
                let rect = RectF {
                    X: x + dx,
                    Y: y + dy,
                    ..unconstrained
                };
                check(GdipDrawString(
                    graphics,
                    text,
                    len,
                    self.font.0,
                    &rect,
                    format,
                    brush.0.cast(),
                ))
            };
            for (dx, dy) in [(0.0, -inset), (-inset, 0.0), (inset, 0.0), (0.0, inset)] {
                draw(dx, dy, &self.border_brush)?;
            }
            draw(0.0, 0.0, &self.ink_brush)?;
            check(GdipResetWorldTransform(graphics))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a Windows desktop with DWM"]
    fn renders_ink_and_unicode_into_the_transparent_overlay() {
        let _gdi = GdiPlus::new().unwrap();
        let display = DisplayInfo {
            index: 0,
            name: "test".into(),
            x: 0,
            y: 0,
            width: 320,
            height: 180,
            primary: true,
        };
        let overlay = Overlay::new(&display).unwrap();
        overlay
            .render(&[
                Mark {
                    id: 1,
                    shape: Shape::Pen(vec![[1000, 3000], [9000, 3000]]),
                },
                Mark {
                    id: 2,
                    shape: Shape::Text([1000, 6000], "批注 annotation".into()),
                },
            ])
            .unwrap();
        let pixels =
            unsafe { std::slice::from_raw_parts(overlay.bitmap.bits.cast::<u32>(), 320 * 180) };
        assert_eq!(pixels[0], 0);
        assert_eq!(pixels[54 * 320 + 160], INK);
        assert!(pixels[108 * 320..].contains(&INK));
        // Present a fully transparent bitmap to validate Win32 without painting the desktop.
        overlay.paint(&display, &[]).unwrap();
    }
}
