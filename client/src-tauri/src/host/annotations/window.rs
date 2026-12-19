use std::ffi::c_void;
use std::io::Cursor;
use std::ptr::null_mut;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use airhand_proto::session::{ANNOTATION_SCALE, DEFAULT_ANNOTATION_COLOR, DisplayInfo};
use anyhow::{Context, Result, ensure};
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::metadata::LoopCount;
use image::{AnimationDecoder, ImageDecoder};
use tracing::info;
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HINSTANCE, HWND, LPARAM,
    LRESULT, POINT, SIZE, SetLastError, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint,
    BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint,
    GdiFlush, HBITMAP, HDC, HGDIOBJ, PAINTSTRUCT, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow,
    SRCCOPY, SelectObject,
};
use windows::Win32::Graphics::GdiPlus::{
    FlushIntentionSync, FontStyleBold, FrameDimensionTime, GdipCreateBitmapFromScan0,
    GdipCreateBitmapFromStream, GdipCreateFont, GdipCreatePen1, GdipCreateSolidFill,
    GdipCreateStringFormat, GdipDeleteBrush, GdipDeleteFont, GdipDeleteFontFamily,
    GdipDeleteGraphics, GdipDeletePen, GdipDeleteStringFormat, GdipDisposeImage, GdipDrawImageRect,
    GdipDrawLines, GdipDrawString, GdipFillEllipse, GdipFlush, GdipGetGenericFontFamilySansSerif,
    GdipGetImageGraphicsContext, GdipGetPropertyItem, GdipGetPropertyItemSize, GdipGraphicsClear,
    GdipImageGetFrameCount, GdipImageSelectActiveFrame, GdipMeasureString, GdipResetWorldTransform,
    GdipRotateWorldTransform, GdipScaleWorldTransform, GdipSetPageUnit, GdipSetPenColor,
    GdipSetPenEndCap, GdipSetPenLineJoin, GdipSetPenStartCap, GdipSetSmoothingMode,
    GdipSetSolidFillColor, GdipSetTextRenderingHint, GdipTranslateWorldTransform, GdiplusShutdown,
    GdiplusStartup, GdiplusStartupInput, GpBitmap, GpFont, GpFontFamily, GpGraphics, GpPen,
    GpSolidFill, GpStringFormat, LineCapRound, LineJoinRound, MatrixOrderPrepend, PointF,
    PropertyItem, PropertyTagFrameDelay, RectF, SmoothingModeAntiAlias, Status,
    StringFormatFlagsNoClip, StringFormatFlagsNoWrap, TextRenderingHintAntiAlias, UnitPixel,
};
use windows::Win32::System::Com::IStream;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use super::{Mark, Shape};

const OPAQUE: u32 = 0xff00_0000;
const TEXT_INK: u32 = OPAQUE | DEFAULT_ANNOTATION_COLOR;
const OUTLINE: u32 = 0xff15_1515;
// GDI COLORREF is BGR, while the bitmap is RGB. Magenta is the same in both.
const COLOR_KEY: u32 = 0x00ff_00ff;
const COLOR_KEY_CLASS: PCWSTR = w!("AirhandAnnotationColorKey");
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

#[derive(Clone, Copy, Debug)]
pub(super) enum Transparency {
    PerPixel,
    ColorKey,
}

pub(super) struct Window(HWND);

impl Window {
    fn new(transparency: Transparency, origin: POINT, size: SIZE) -> Result<Self> {
        let (class, instance) = match transparency {
            Transparency::PerPixel => (w!("STATIC"), None),
            Transparency::ColorKey => (COLOR_KEY_CLASS, Some(register_color_key_class()?)),
        };
        unsafe {
            let window = Self(
                CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_TOPMOST
                        | WS_EX_NOACTIVATE
                        | WS_EX_TOOLWINDOW,
                    class,
                    w!(""),
                    WS_POPUP,
                    origin.x,
                    origin.y,
                    size.cx,
                    size.cy,
                    None,
                    None,
                    instance,
                    None,
                )
                .context("creating annotation window")?,
            );
            if matches!(transparency, Transparency::ColorKey) {
                SetLayeredWindowAttributes(window.0, COLORREF(COLOR_KEY), 0, LWA_COLORKEY)
                    .context("setting annotation window color key")?;
            }
            window.exclude_from_capture()?;
            Ok(window)
        }
    }

    fn exclude_from_capture(&self) -> Result<()> {
        unsafe { SetWindowDisplayAffinity(self.0, WDA_EXCLUDEFROMCAPTURE) }
            .context("excluding annotations from desktop capture")?;
        self.verify_capture_exclusion()
    }

    fn verify_capture_exclusion(&self) -> Result<()> {
        let mut affinity = 0;
        unsafe { GetWindowDisplayAffinity(self.0, &mut affinity) }
            .context("GetWindowDisplayAffinity")?;
        ensure!(
            affinity == WDA_EXCLUDEFROMCAPTURE.0,
            "GetWindowDisplayAffinity returned {affinity:#x}, expected WDA_EXCLUDEFROMCAPTURE"
        );
        Ok(())
    }

    pub fn pump_messages() {
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
    }

    fn update_alpha(&self, origin: POINT, size: SIZE, dc: HDC) -> Result<()> {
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
        }
        .context("presenting per-pixel annotations")
    }

    fn bind_bitmap(&self, dc: HDC) -> Result<()> {
        unsafe {
            SetLastError(ERROR_SUCCESS);
            let previous = SetWindowLongPtrW(self.0, GWLP_USERDATA, dc.0 as isize);
            if previous == 0 && GetLastError() != ERROR_SUCCESS {
                return Err(windows::core::Error::from_thread())
                    .context("binding annotation bitmap to window");
            }
        }
        Ok(())
    }

    fn update_color_key(&self) -> Result<()> {
        unsafe {
            let _ = ShowWindow(self.0, SW_SHOWNOACTIVATE);
            RedrawWindow(Some(self.0), None, None, RDW_INVALIDATE | RDW_UPDATENOW)
                .ok()
                .context("presenting color-keyed annotations")
        }
    }
}

fn register_color_key_class() -> Result<HINSTANCE> {
    static INSTANCE: OnceLock<isize> = OnceLock::new();
    if let Some(instance) = INSTANCE.get() {
        return Ok(HINSTANCE(*instance as *mut c_void));
    }
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(PCWSTR::null())?.0);
        let class = WNDCLASSW {
            lpfnWndProc: Some(color_key_window_proc),
            hInstance: instance,
            lpszClassName: COLOR_KEY_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(windows::core::Error::from_thread())
                .context("registering annotation window");
        }
        let _ = INSTANCE.set(instance.0 as isize);
        Ok(instance)
    }
}

unsafe extern "system" fn color_key_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if message == WM_PAINT {
            let mut paint = PAINTSTRUCT::default();
            let target = BeginPaint(window, &mut paint);
            let source = HDC(GetWindowLongPtrW(window, GWLP_USERDATA) as *mut c_void);
            let rect = paint.rcPaint;
            if !target.is_invalid() && !source.is_invalid() {
                let _ = BitBlt(
                    target,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    Some(source),
                    rect.left,
                    rect.top,
                    SRCCOPY,
                );
                // The annotation thread writes into this DIB again on the next redraw.
                let _ = GdiFlush();
            }
            let _ = EndPaint(window, &paint);
            LRESULT(0)
        } else {
            DefWindowProcW(window, message, wparam, lparam)
        }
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

// GDI+ reports a loop count of 1 both for single playback and one extra repeat.
// Read the application extension before the first frame to distinguish them.
fn gif_repeats(data: &[u8]) -> Option<u16> {
    let packed = data[10];
    let palette = if packed & 0x80 != 0 {
        6 << (packed & 7)
    } else {
        0
    };
    let mut pos = 13 + palette;
    while data.get(pos) == Some(&0x21) {
        let application = data.get(pos + 1) == Some(&0xff);
        pos += 2;
        if application
            && let Some(block) = data.get(pos..pos + 17)
            && block[0] == 11
            && matches!(&block[1..12], b"NETSCAPE2.0" | b"ANIMEXTS1.0")
            && block[12..14] == [3, 1]
        {
            let count = u16::from_le_bytes([block[14], block[15]]);
            return (count != 0).then_some(count);
        }
        // Skip this extension's length-prefixed sub-blocks and terminator.
        while let Some(&len) = data.get(pos) {
            pos += 1 + usize::from(len);
            if len == 0 {
                break;
            }
        }
    }
    Some(0)
}

// Keep just the current composited frame and decoder state, even for long animations.
struct Animation {
    source: Arc<[u8]>,
    frames: image::Frames<'static>,
}

impl Animation {
    fn open(source: Arc<[u8]>) -> Result<(Self, Option<u32>)> {
        let input = Cursor::new(source.clone());
        let (frames, loops) = if source.starts_with(b"RIFF") {
            let decoder = WebPDecoder::new(input)?;
            check_size(decoder.dimensions())?;
            ensure!(decoder.has_animation(), "expected animated WebP");
            let loops = decoder.loop_count();
            (decoder.into_frames(), loops)
        } else {
            let decoder = PngDecoder::new(input)?;
            check_size(decoder.dimensions())?;
            let decoder = decoder.apng()?;
            let loops = decoder.loop_count();
            (decoder.into_frames(), loops)
        };
        let repeats = match loops {
            LoopCount::Infinite => None,
            LoopCount::Finite(n) => Some(n.get() - 1),
        };
        Ok((Self { source, frames }, repeats))
    }
}

fn check_size((w, h): (u32, u32)) -> Result<()> {
    ensure!(
        (1..=8_388_608).contains(&(u64::from(w) * u64::from(h))),
        "invalid sticker size"
    );
    Ok(())
}

// The bitmap must be destroyed before its GDI+ stream or pixel storage.
struct StickerBitmap {
    image: Image,
    _stream: Option<IStream>,
    _pixels: Vec<u8>,
}

impl StickerBitmap {
    fn from_frame(frame: image::Frame) -> Result<Self> {
        let buffer = frame.into_buffer();
        let (w, h) = buffer.dimensions();
        check_size((w, h))?;
        let mut pixels = buffer.into_raw();
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            let alpha = u16::from(pixel[3]);
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
        let image = Image::new(|ptr| unsafe {
            GdipCreateBitmapFromScan0(
                w as i32,
                h as i32,
                (w * 4) as i32,
                PIXEL_FORMAT_32BPP_PARGB,
                Some(pixels.as_mut_ptr()),
                ptr,
            )
        })?;
        Ok(Self {
            image,
            _stream: None,
            _pixels: pixels,
        })
    }
}

pub(super) struct Sticker {
    bitmap: StickerBitmap,
    animation: Option<Animation>,
    delays: Vec<Duration>,
    frame: usize,
    pub(super) next: Option<Instant>,
    repeats: Option<u32>,
}

fn delay(frame: &image::Frame) -> Duration {
    let duration = Duration::from(frame.delay());
    // Match the browser's minimum animation delay.
    if duration <= Duration::from_millis(10) {
        Duration::from_millis(100)
    } else {
        duration
    }
}

impl Sticker {
    pub fn new(data: &[u8]) -> Result<Self> {
        let gif = data.starts_with(b"GIF89a") || data.starts_with(b"GIF87a");
        if gif {
            ensure!(data.len() >= 13, "truncated GIF");
            check_size((
                u16::from_le_bytes([data[6], data[7]]) as u32,
                u16::from_le_bytes([data[8], data[9]]) as u32,
            ))?;
        } else {
            let animated = if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
                true
            } else {
                let reader = png::Decoder::new(Cursor::new(data)).read_info()?;
                check_size((reader.info().width, reader.info().height))?;
                reader.info().animation_control.is_some()
            };
            if animated {
                let (mut animation, repeats) = Animation::open(Arc::from(data))?;
                let first = animation.frames.next().context("missing first frame")??;
                let duration = delay(&first);
                return Ok(Self {
                    bitmap: StickerBitmap::from_frame(first)?,
                    animation: Some(animation),
                    delays: vec![duration],
                    frame: 0,
                    next: Some(Instant::now() + duration),
                    repeats,
                });
            }
        }
        let stream = unsafe { SHCreateMemStream(Some(data)) }.context("creating image stream")?;
        let image = Image::new(|ptr| unsafe { GdipCreateBitmapFromStream(&stream, ptr) })?;
        let mut sticker = Self {
            bitmap: StickerBitmap {
                image,
                _stream: Some(stream),
                _pixels: Vec::new(),
            },
            animation: None,
            delays: Vec::new(),
            frame: 0,
            next: None,
            repeats: None,
        };
        if gif {
            let mut count = 1;
            unsafe {
                check(GdipImageGetFrameCount(
                    sticker.bitmap.image.0.cast(),
                    &FrameDimensionTime,
                    &mut count,
                ))?
            };
            if count > 1 {
                let delays = sticker.frame_delays(count as usize * 4);
                for i in 0..count as usize {
                    let cs = delays
                        .get(i * 4..i * 4 + 4)
                        .map(|v| u32::from_le_bytes(v.try_into().unwrap()))
                        .unwrap_or(10);
                    sticker.delays.push(Duration::from_millis(if cs < 2 {
                        100
                    } else {
                        u64::from(cs) * 10
                    }));
                }
                sticker.repeats = gif_repeats(data).map(u32::from);
                sticker.next = Some(Instant::now() + sticker.delays[0]);
            }
        }
        Ok(sticker)
    }

    fn frame_delays(&self, max: usize) -> Vec<u8> {
        let key = PropertyTagFrameDelay;
        let mut bytes = 0;
        let image = self.bitmap.image.0.cast();
        unsafe {
            if GdipGetPropertyItemSize(image, key, &mut bytes).0 != 0
                || !(size_of::<PropertyItem>()..=size_of::<PropertyItem>() + max)
                    .contains(&(bytes as usize))
            {
                return Vec::new();
            }
            // GDI+ writes the header and its variable-length value into one aligned buffer.
            let mut buf =
                vec![PropertyItem::default(); (bytes as usize).div_ceil(size_of::<PropertyItem>())];
            if GdipGetPropertyItem(image, key, bytes, buf.as_mut_ptr()).0 != 0 {
                return Vec::new();
            }
            let item = buf[0];
            let base = buf.as_ptr() as usize;
            let offset = (item.value as usize).saturating_sub(base);
            if offset < size_of::<PropertyItem>()
                || offset.saturating_add(item.length as usize) > bytes as usize
            {
                return Vec::new();
            }
            std::slice::from_raw_parts(item.value.cast::<u8>(), item.length as usize).to_vec()
        }
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        let Some(mut due) = self.next else {
            return false;
        };
        if now < due {
            return false;
        }
        // Deadlines are relative to the original timeline, never the last repaint.
        // Decode skipped deltas, but upload only the final visible frame.
        let mut pending = None;
        let mut changed = false;
        for _ in 0..16 {
            self.next = None;
            let mut frame = self.animation.as_mut().and_then(|a| a.frames.next());
            let wrap = if self.animation.is_some() {
                frame.is_none()
            } else {
                self.frame + 1 == self.delays.len()
            };
            if wrap {
                // Skip whole cycles after a stalled overlay without decoding them.
                let cycle: Duration = self.delays.iter().sum();
                let elapsed = now.duration_since(due);
                let skipped = (elapsed.as_nanos() / cycle.as_nanos()).min(u32::MAX as u128) as u32;
                if let Some(left) = &mut self.repeats {
                    if *left <= skipped {
                        break;
                    }
                    *left -= skipped + 1;
                }
                due += cycle * skipped;
                if let Some(animation) = &mut self.animation {
                    let Ok((fresh, _)) = Animation::open(animation.source.clone()) else {
                        break;
                    };
                    *animation = fresh;
                    frame = animation.frames.next();
                }
                self.frame = 0;
            } else {
                self.frame += 1;
            }
            if self.animation.is_some() {
                let Some(Ok(frame)) = frame else { break };
                if self.frame == self.delays.len() {
                    self.delays.push(delay(&frame));
                }
                pending = Some(frame);
            }
            changed = true;
            due += self.delays[self.frame];
            self.next = Some(due);
            if due > now {
                break;
            }
            if self.repeats == Some(0)
                && self.animation.is_none()
                && self.frame + 1 == self.delays.len()
            {
                self.next = None;
                break;
            }
        }
        if !changed {
            return false;
        }
        if let Some(frame) = pending {
            let Ok(bitmap) = StickerBitmap::from_frame(frame) else {
                self.next = None;
                return false;
            };
            self.bitmap = bitmap;
        } else if unsafe {
            GdipImageSelectActiveFrame(
                self.bitmap.image.0.cast(),
                &FrameDimensionTime,
                self.frame as u32,
            )
        }
        .0 != 0
        {
            self.next = None;
            return false;
        }
        true
    }
}

pub(super) struct Overlay {
    window: Window,
    transparency: Transparency,
    drawing: Drawing,
    _image: Image,
    bitmap: Bitmap,
}

impl Overlay {
    pub fn probe_transparency() -> Result<Transparency> {
        let display = DisplayInfo {
            index: 0,
            name: String::new(),
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            primary: true,
        };
        let probe = |transparency| {
            let overlay = Self::new(&display, transparency)?;
            overlay.paint(&display, &[])?;
            // Check the exclusion again once Windows has initialized the drawing surface.
            overlay.window.exclude_from_capture()
        };
        match probe(Transparency::PerPixel) {
            Ok(()) => Ok(Transparency::PerPixel),
            Err(err) => {
                // Some Windows builds reject capture exclusion on UpdateLayeredWindow surfaces
                // with ERROR_NOT_ENOUGH_MEMORY. A color-keyed window uses DWM redirection.
                probe(Transparency::ColorKey).with_context(|| {
                    format!("color-keyed fallback after per-pixel exclusion failed: {err:#}")
                })?;
                info!(error = %format!("{err:#}"), "using color-keyed Windows annotations");
                Ok(Transparency::ColorKey)
            }
        }
    }

    pub fn new(display: &DisplayInfo, transparency: Transparency) -> Result<Self> {
        let width = display.width as i32;
        let height = display.height as i32;
        let origin = POINT {
            x: display.x,
            y: display.y,
        };
        let window = Window::new(
            transparency,
            origin,
            SIZE {
                cx: width,
                cy: height,
            },
        )?;
        let bitmap = Bitmap::new(width, height)?;
        if matches!(transparency, Transparency::ColorKey) {
            window.bind_bitmap(bitmap.dc)?;
        }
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
            transparency,
            drawing,
            _image: image,
            bitmap,
        })
    }

    pub fn paint(&self, display: &DisplayInfo, marks: &[Mark]) -> Result<()> {
        self.render(marks)?;
        match self.transparency {
            Transparency::PerPixel => {
                let origin = POINT {
                    x: display.x,
                    y: display.y,
                };
                let size = SIZE {
                    cx: display.width as i32,
                    cy: display.height as i32,
                };
                self.window.update_alpha(origin, size, self.bitmap.dc)?;
                unsafe {
                    let _ = ShowWindow(self.window.0, SW_SHOWNOACTIVATE);
                }
                Ok(())
            }
            Transparency::ColorKey => {
                let len = display.width as usize * display.height as usize;
                let pixels =
                    unsafe { std::slice::from_raw_parts_mut(self.bitmap.bits.cast::<u32>(), len) };
                // Keep the contrasting outline and map nearly transparent edges to the color key.
                for pixel in pixels {
                    if *pixel >> 24 < 128 {
                        *pixel = COLOR_KEY;
                    } else if *pixel & !OPAQUE == COLOR_KEY {
                        // A selected magenta stroke must remain visible through the color key.
                        *pixel ^= 1;
                    }
                }
                self.window.update_color_key()
            }
        }
    }

    fn render(&self, marks: &[Mark]) -> Result<()> {
        let graphics = self.drawing.graphics.0;
        unsafe {
            check(GdipGraphicsClear(graphics, 0))?;
        }
        self.drawing.marks(marks)?;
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
    text_brush: Brush,
    font: Font,
    format: Format,
    width: f32,
    height: f32,
    font_size: f32,
    line_width: f32,
    border_width: f32,
}

impl Drawing {
    fn marks(&self, marks: &[Mark]) -> Result<()> {
        // Keep insertion order within each layer, even when a GIF changes frames.
        for mark in marks {
            if let Shape::Image {
                data: Some(data),
                at,
                size,
                rotation,
            } = &mark.shape
            {
                self.image(data, *at, *size, *rotation)?;
            }
        }
        for mark in marks {
            if let Shape::Text(at, text) = &mark.shape {
                self.text(*at, text)?;
            }
        }
        for mark in marks {
            if let Shape::Pen { points, color } = &mark.shape {
                self.stroke(points, *color)?;
            }
        }
        Ok(())
    }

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
                ink: pen(TEXT_INK, line_width)?,
                border_brush: Brush::new(|ptr| GdipCreateSolidFill(OUTLINE, ptr))?,
                ink_brush: Brush::new(|ptr| GdipCreateSolidFill(TEXT_INK, ptr))?,
                text_brush: Brush::new(|ptr| GdipCreateSolidFill(TEXT_INK, ptr))?,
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

    fn stroke(&self, points: &[[u16; 2]], color: u32) -> Result<()> {
        let points: Vec<_> = points.iter().map(|&p| self.point(p)).collect();
        unsafe {
            if let [p] = points.as_slice() {
                check(GdipSetSolidFillColor(self.ink_brush.0, OPAQUE | color))?;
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
                check(GdipSetPenColor(self.ink.0, OPAQUE | color))?;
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
            draw(0.0, 0.0, &self.text_brush)?;
            check(GdipResetWorldTransform(graphics))?;
        }
        Ok(())
    }

    fn image(&self, sticker: &Sticker, at: [u16; 2], size: [u16; 2], rotation: i16) -> Result<()> {
        let center = self.point(at);
        let width = f32::from(size[0]) * self.width / f32::from(ANNOTATION_SCALE);
        let height = f32::from(size[1]) * self.height / f32::from(ANNOTATION_SCALE);
        unsafe {
            check(GdipTranslateWorldTransform(
                self.graphics.0,
                center.X,
                center.Y,
                MatrixOrderPrepend,
            ))?;
            check(GdipRotateWorldTransform(
                self.graphics.0,
                f32::from(rotation) / 100.0,
                MatrixOrderPrepend,
            ))?;
            let drawn = GdipDrawImageRect(
                self.graphics.0,
                sticker.bitmap.image.0.cast(),
                -width / 2.0,
                -height / 2.0,
                width,
                height,
            );
            check(GdipResetWorldTransform(self.graphics.0))?;
            check(drawn)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn webp_and_apng_use_milliseconds_and_stop_after_two_plays() {
        let _gdi = GdiPlus::new().unwrap();
        for data in [
            "UklGRoQAAABXRUJQVlA4WAoAAAACAAAADwAADwAAQU5JTQYAAAAAAAAAAgBBTk1GKAAAAAAAAAAAAA8AAA8AAHgAAAJWUDhMDwAAAC8PwAMABxD9j/4HIqL/AQBBTk1GKAAAAAAAAAAAAA8AAA8AAPAAAABWUDhMDwAAAC8PwAMABxDR//4HIqL/AQA=",
            "iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAYAAAAf8/9hAAAACGFjVEwAAAACAAAAAh2D8lwAAAAaZmNUTAAAAAAAAAAQAAAAEAAAAAAAAAAAAHgD6AAAL1fmuwAAACVJREFUeJxj/M/A8J+BAsBEieZRAyCAiYFCwDRqAMOoAQyUGwAAWG0CHi7JjB8AAAAaZmNUTAAAAAEAAAAQAAAAEAAAAAAAAAAAAPAD6AAANbL3PAAAAClmZEFUAAAAAnicY2Rg+P+fgQLARInmUQMggImBQsA0agDDqAEMlBsAAFZvAh5DkFGpAAAAAElFTkSuQmCC",
        ] {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap();
            let mut sticker = Sticker::new(&bytes).unwrap();
            let due = sticker.next.unwrap();
            assert_eq!(sticker.delays[0], Duration::from_millis(120));
            assert_eq!(sticker.repeats, Some(1));
            assert_eq!(&sticker.bitmap._pixels[..4], &[0, 0, 255, 255]);
            assert!(sticker.advance(due));
            assert_eq!(&sticker.bitmap._pixels[..4], &[255, 0, 0, 255]);
            assert_eq!(sticker.next, Some(due + Duration::from_millis(240)));
            assert!(sticker.advance(due + Duration::from_millis(365)));
            assert_eq!(sticker.frame, 1);
            assert!(!sticker.advance(due + Duration::from_millis(600)));
            assert!(sticker.next.is_none());
        }
    }

    #[test]
    fn delayed_gif_repaint_keeps_the_original_timeline() {
        let _gdi = GdiPlus::new().unwrap();
        let mut bytes = base64::engine::general_purpose::STANDARD
            .decode(super::super::TEST_GIF)
            .unwrap();
        for i in 0..bytes.len() - 5 {
            if bytes[i..i + 3] == [0x21, 0xf9, 4] {
                bytes[i + 4] = 2;
            }
        }
        let mut gif = Sticker::new(&bytes).unwrap();
        let start = gif.next.unwrap() - Duration::from_millis(20);
        for ms in [24, 86, 111, 60_013, 60_039] {
            gif.advance(start + Duration::from_millis(ms));
            assert_eq!(gif.frame, (ms / 20 % 2) as usize);
            assert_eq!(
                gif.next,
                Some(start + Duration::from_millis((ms / 20 + 1) * 20))
            );
        }
    }

    #[test]
    fn gif_stops_on_final_frame_after_requested_repeats() {
        let _gdi = GdiPlus::new().unwrap();
        let mut bytes = base64::engine::general_purpose::STANDARD
            .decode(super::super::TEST_GIF)
            .unwrap();
        // Set the NETSCAPE2.0 extension to one repeat, then remove it for single playback.
        bytes[41] = 1;
        for repeats in [1, 0] {
            if repeats == 0 {
                bytes.drain(25..44);
            }
            let mut gif = Sticker::new(&bytes).unwrap();
            assert_eq!(gif.repeats, Some(repeats));
            for _ in 0..(2 * repeats + 1) {
                assert!(gif.advance(gif.next.unwrap()));
            }
            assert!(!gif.advance(gif.next.unwrap()));
            assert_eq!(gif.frame, 1);
            assert_eq!(gif.next, None);
        }
    }

    #[test]
    fn gif_keeps_its_timing_and_stays_under_older_pen_strokes() {
        let _gdi = GdiPlus::new().unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(super::super::TEST_GIF)
            .unwrap();
        let gif = Sticker::new(&bytes).unwrap();
        assert_eq!(
            gif.delays,
            [Duration::from_millis(120), Duration::from_millis(240)]
        );
        let first = gif.next.unwrap();
        let mut pixels = vec![0u32; 100 * 100];
        let canvas = Image::new(|ptr| unsafe {
            GdipCreateBitmapFromScan0(
                100,
                100,
                400,
                PIXEL_FORMAT_32BPP_PARGB,
                Some(pixels.as_mut_ptr().cast()),
                ptr,
            )
        })
        .unwrap();
        let drawing = Drawing::new(&canvas, 100, 100).unwrap();
        let mut marks = super::super::Marks(vec![
            Mark {
                id: 1,
                shape: Shape::Pen {
                    points: vec![[1000, 5000], [9000, 5000]],
                    color: 0x00ff00,
                },
            },
            Mark {
                id: 2,
                shape: Shape::Image {
                    data: Some(gif),
                    at: [5000, 5000],
                    size: [8000, 8000],
                    rotation: 0,
                },
            },
        ]);
        for (ms, color, changed) in [
            (-1, 0xff0000, false),
            (0, 0x0000ff, true),
            (239, 0x0000ff, false),
            (240, 0xff0000, true),
        ] {
            let now = first + Duration::from_millis((ms + 1) as u64) - Duration::from_millis(1);
            assert_eq!(marks.animate(now), changed);
            drawing.marks(&marks.0).unwrap();
            unsafe { check(GdipFlush(drawing.graphics.0, FlushIntentionSync)).unwrap() };
            assert_eq!(pixels[3050], OPAQUE | color);
            assert_eq!(pixels[5050], OPAQUE | 0x00ff00);
        }
    }

    #[test]
    fn rotated_image_stays_centered_and_uses_both_display_axes() {
        let _gdi = GdiPlus::new().unwrap();
        let mut pixels = vec![0u32; 320 * 180];
        let image = Image::new(|ptr| unsafe {
            GdipCreateBitmapFromScan0(
                320,
                180,
                320 * 4,
                PIXEL_FORMAT_32BPP_PARGB,
                Some(pixels.as_mut_ptr().cast()),
                ptr,
            )
        })
        .unwrap();
        let drawing = Drawing::new(&image, 320, 180).unwrap();
        let mut data = Vec::new();
        let mut encoder = png::Encoder::new(&mut data, 16, 16);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[255; 16 * 16 * 4])
            .unwrap();
        // 80 x 36 pixels rotated around (160, 90) becomes 36 x 80.
        let sticker = Sticker::new(&data).unwrap();
        assert!(sticker.next.is_none());
        drawing
            .image(&sticker, [5000, 5000], [2500, 2000], 9000)
            .unwrap();
        unsafe { check(GdipFlush(drawing.graphics.0, FlushIntentionSync)).unwrap() };
        assert_ne!(pixels[120 * 320 + 160], 0);
        assert_eq!(pixels[90 * 320 + 190], 0);
        assert_eq!(pixels[140 * 320 + 160], 0);
    }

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
        let overlay = Overlay::new(&display, Overlay::probe_transparency().unwrap()).unwrap();
        overlay
            .render(&[
                Mark {
                    id: 1,
                    shape: Shape::Pen {
                        points: vec![[1000, 3000], [9000, 3000]],
                        color: 0x123456,
                    },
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
        assert_eq!(pixels[54 * 320 + 160], OPAQUE | 0x123456);
        assert!(pixels[108 * 320..].contains(&TEXT_INK));
        // Present a fully transparent bitmap to validate Win32 without painting the desktop.
        overlay.paint(&display, &[]).unwrap();
    }

    #[test]
    #[ignore = "requires a Windows desktop with DXGI output duplication"]
    fn color_key_overlay_is_visible_locally_and_excluded_from_dxgi() {
        use crate::host::capture::{Frame, displays, subscribe};
        use std::time::{Duration, Instant};

        crate::host::dpi_aware(|| {
            let _gdi = GdiPlus::new().unwrap();
            let monitor = displays().into_iter().find(|d| d.primary).unwrap();
            let display = DisplayInfo {
                x: monitor.x + (monitor.width / 4) as i32,
                y: monitor.y + (monitor.height / 4) as i32,
                width: 320,
                height: 180,
                ..monitor
            };
            let overlay = Overlay::new(&display, Transparency::ColorKey).unwrap();
            let top_left = POINT {
                x: display.x,
                y: display.y,
            };
            let on_stroke = POINT {
                x: display.x + 160,
                y: display.y + 90,
            };
            let capture = subscribe(display.index, 60, 0, false);
            let slot = capture.slot();
            let mut sequence = 0;
            let mut next_frame = || {
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    if let Some((next, frame)) = slot.try_newer(sequence, false) {
                        sequence = next;
                        break frame;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "DXGI produced no frame: {:?}",
                        slot.error()
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            };
            let at = |p: POINT| {
                let y = (p.y - monitor.y) as usize;
                let x = (p.x - monitor.x) as usize;
                (y * monitor.width as usize + x) * 4
            };
            let sample = |frame: &Frame, p| {
                let offset = at(p);
                let bytes = &frame.pixels().unwrap()[offset..offset + 3];
                [bytes[0], bytes[1], bytes[2]]
            };
            let ink = [0xfe, 0, 0xff];
            let color_key = [0xff, 0, 0xff];
            let before = next_frame();
            let background = sample(&before, top_left);
            assert_ne!(sample(&before, on_stroke), ink);
            assert_ne!(background, color_key);
            let foreground = unsafe { GetForegroundWindow() };

            // Temporarily allow capture to prove the test can see the actual rendered stroke.
            unsafe { SetWindowDisplayAffinity(overlay.window.0, WDA_NONE) }.unwrap();
            let marks = [Mark {
                id: 1,
                shape: Shape::Pen {
                    points: vec![[1000, 5000], [9000, 5000]],
                    color: COLOR_KEY,
                },
            }];
            overlay.paint(&display, &marks).unwrap();
            let mut await_stroke = |visible| {
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    let frame = next_frame();
                    if (sample(&frame, on_stroke) == ink) == visible {
                        assert_eq!(sample(&frame, top_left), background);
                        return;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "unexpected captured stroke visibility"
                    );
                }
            };
            await_stroke(true);
            assert_ne!(unsafe { WindowFromPoint(on_stroke) }, overlay.window.0);
            assert_eq!(unsafe { GetForegroundWindow() }, foreground);

            overlay.window.exclude_from_capture().unwrap();
            overlay.paint(&display, &marks).unwrap();
            await_stroke(false);
        });
    }
}
