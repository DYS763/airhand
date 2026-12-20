//! DYS 桌面与仅观看会话的批注覆盖层。每个会话一个窗口线程，退出时一起释放。
mod window;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
};
use std::time::{Duration, Instant};

use airhand_proto::session::{
    DEFAULT_ANNOTATION_COLOR, DisplayInfo, MAX_ANNOTATION_POINTS, MAX_ANNOTATIONS_PER_DISPLAY,
    OverlayAnnotation as Annotation,
};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use tokio::sync::watch;
use tracing::warn;

use self::window::{GdiPlus, Overlay, Sticker, Transparency, Window};

const TICK: Duration = Duration::from_millis(24);
const MAX_OVERLAY_PIXELS: u64 = 64 * 1024 * 1024;

enum Message {
    Apply(Option<DisplayInfo>, Annotation),
}

pub(crate) struct Annotations {
    tx: SyncSender<Message>,
    stop: Arc<AtomicBool>,
    availability: watch::Receiver<Option<Status>>,
}

pub(crate) type Status = Result<(), String>;

impl Annotations {
    pub fn start() -> Result<Self> {
        let (availability_tx, availability) = watch::channel(None);
        let (tx, rx) = mpsc::sync_channel(64);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("airhand-annotations".into())
            .spawn(move || {
                if let Err(err) = super::dpi_aware(|| run(&rx, &stopped, &availability_tx)) {
                    let detail = format!("{err:#}");
                    warn!(%detail, "Windows annotation overlay stopped");
                    availability_tx.send_replace(Some(Err(detail)));
                }
            })?;
        Ok(Self {
            tx,
            stop,
            availability,
        })
    }

    pub fn apply(&self, display: Option<DisplayInfo>, op: Annotation) -> bool {
        self.tx.try_send(Message::Apply(display, op)).is_ok()
    }

    pub fn status(&mut self) -> Status {
        self.availability
            .borrow_and_update()
            .clone()
            .unwrap_or(Ok(()))
    }
}

impl Drop for Annotations {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

enum Shape {
    Pen {
        points: Vec<[u16; 2]>,
        color: u32,
    },
    Text([u16; 2], String, u32),
    // 控制通道上的变换可能早于大块通道上的图片。先在有界的标记列表中保留最新位置。
    Image {
        data: Option<Sticker>,
        at: [u16; 2],
        size: [u16; 2],
        rotation: i16,
    },
}

struct Mark {
    id: u32,
    shape: Shape,
}

#[derive(Default)]
struct Marks(Vec<Mark>);

impl Marks {
    fn animate(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for mark in &mut self.0 {
            if let Shape::Image {
                data: Some(image), ..
            } = &mut mark.shape
            {
                changed |= image.advance(now);
            }
        }
        changed
    }

    fn apply(&mut self, op: Annotation) {
        let mark = match op {
            Annotation::Undo { id, .. } => {
                self.0.retain(|m| m.id != id);
                return;
            }
            Annotation::Pen {
                id, points, color, ..
            } => Mark {
                id,
                shape: Shape::Pen {
                    points,
                    color: color.unwrap_or(DEFAULT_ANNOTATION_COLOR),
                },
            },
            Annotation::Text {
                id,
                at,
                text,
                color,
                ..
            } => Mark {
                id,
                shape: Shape::Text(at, text, color.unwrap_or(DEFAULT_ANNOTATION_COLOR)),
            },
            Annotation::Image {
                id,
                data,
                at,
                size,
                rotation,
                ..
            } => {
                let data = if let Some(encoded) = data {
                    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded)
                    else {
                        return;
                    };
                    if bytes.len() > airhand_proto::session::MAX_ANNOTATION_IMAGE_BYTES {
                        return;
                    }
                    let Ok(image) = Sticker::new(&bytes) else {
                        return;
                    };
                    Some(image)
                } else {
                    None
                };
                if let Some(existing) = self.0.iter_mut().find(|m| m.id == id) {
                    if let Shape::Image {
                        data: current,
                        at: old_at,
                        size: old_size,
                        rotation: old_rotation,
                    } = &mut existing.shape
                    {
                        if let Some(image) = data {
                            current.get_or_insert(image);
                        } else {
                            *old_at = at;
                            *old_size = size;
                            *old_rotation = rotation;
                        }
                    }
                    return;
                }
                Mark {
                    id,
                    shape: Shape::Image {
                        data,
                        at,
                        size,
                        rotation,
                    },
                }
            }
            Annotation::Clear { .. } => return,
        };
        if let Some(existing) = self.0.iter_mut().find(|m| m.id == mark.id) {
            if let (Shape::Pen { points, .. }, Shape::Pen { points: new, .. }) =
                (&mut existing.shape, mark.shape)
            {
                points.extend(
                    new.into_iter()
                        .take(MAX_ANNOTATION_POINTS.saturating_sub(points.len())),
                );
            }
            return;
        }
        if self.0.len() == MAX_ANNOTATIONS_PER_DISPLAY {
            self.0.remove(0);
        }
        self.0.push(mark);
    }
}

struct Layer {
    display: DisplayInfo,
    marks: Marks,
    overlay: Overlay,
    dirty: bool,
}

fn run(
    rx: &Receiver<Message>,
    stop: &AtomicBool,
    availability: &watch::Sender<Option<Status>>,
) -> Result<()> {
    use windows_version::OsVersion;
    let version = OsVersion::current();
    ensure!(
        version >= OsVersion::new(10, 0, 0, 19041),
        "Windows build {} is below 19041 (Windows 10 version 2004)",
        version.build,
    );
    let mut graphics = None;
    let mut layers: Vec<Layer> = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        Window::pump_messages();
        // Count drawing time against the frame duration. Keep the regular
        // desktop check interval when no animation is due sooner.
        let now = Instant::now();
        let wait = layers
            .iter()
            .flat_map(|l| &l.marks.0)
            .filter_map(|m| match &m.shape {
                Shape::Image {
                    data: Some(image), ..
                } => image.next,
                _ => None,
            })
            .min()
            .map_or(TICK, |due| due.saturating_duration_since(now).min(TICK));
        let first = match rx.recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
            Ok(message) => Some(message),
        };
        let status = if super::desktop::user_desktop() {
            Ok(())
        } else {
            Err("not on the ordinary user desktop".to_owned())
        };
        let available = status.is_ok();
        if available && graphics.is_none() {
            let gdi = GdiPlus::new().context("GdiplusStartup")?;
            // 确认进入普通桌面后再探测采集排除，避免锁屏时窗口初始化失败。
            graphics = Some((gdi, Overlay::probe_transparency()?));
        }
        availability.send_if_modified(|old| {
            if old.as_ref() == Some(&status) {
                return false;
            }
            if let Err(detail) = &status {
                warn!(%detail, "Windows annotation overlay paused");
            }
            *old = Some(status);
            true
        });
        let messages = first.into_iter().chain(rx.try_iter().take(63));
        let Some((_, transparency)) = graphics.as_ref().filter(|_| available) else {
            layers.clear();
            messages.for_each(drop);
            continue;
        };
        for message in messages {
            apply(&mut layers, message, *transparency)
                .context("preparing the annotation overlay")?;
        }
        layers.retain(|layer| !layer.marks.0.is_empty());
        let now = Instant::now();
        for layer in &mut layers {
            layer.dirty |= layer.marks.animate(now);
            if !layer.dirty {
                continue;
            }
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            layer
                .overlay
                .paint(&layer.display, &layer.marks.0)
                .context("drawing annotations")?;
            layer.dirty = false;
        }
    }
    Ok(())
}

fn pixels(display: &DisplayInfo) -> u64 {
    u64::from(display.width) * u64::from(display.height)
}

fn apply(layers: &mut Vec<Layer>, message: Message, transparency: Transparency) -> Result<()> {
    match message {
        Message::Apply(None, Annotation::Clear { through }) => {
            for layer in layers.iter_mut() {
                layer.marks.0.retain(|m| m.id > through);
                layer.dirty = true;
            }
        }
        Message::Apply(Some(display), op) => {
            let i = if let Some(i) = layers.iter().position(|l| l.display.name == display.name) {
                i
            } else {
                if matches!(op, Annotation::Undo { .. }) {
                    return Ok(());
                }
                let existing: u64 = layers.iter().map(|l| pixels(&l.display)).sum();
                ensure!(
                    (1..=MAX_OVERLAY_PIXELS - existing).contains(&pixels(&display)),
                    "annotation overlay exceeds pixel budget"
                );
                let overlay = Overlay::new(&display, transparency)?;
                layers.push(Layer {
                    display,
                    marks: Marks::default(),
                    overlay,
                    dirty: false,
                });
                layers.len() - 1
            };
            let layer = &mut layers[i];
            layer.marks.apply(op);
            layer.dirty = true;
        }
        Message::Apply(None, _) => {}
    }
    Ok(())
}

#[cfg(test)]
const TEST_GIF: &str = "R0lGODlhEAAQAIEAAP8AAAAAAAAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh+QQADAAAACwAAAAAEAAQAAAIHQABCBxIsKDBgwgTKlzIsKHDhxAjSpxIsaLFgQEBACH5BAEYAAEALAAAAAAQABAAgQAA/wAAAAAAAAAAAAgdAAEIHEiwoMGDCBMqXMiwocOHECNKnEixosWBAQEAOw==";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_and_transforms_can_arrive_on_either_lane_first() {
        let _gdi = GdiPlus::new().unwrap();
        let image = |data, size| Annotation::Image {
            display: "test".into(),
            id: 1,
            data,
            at: [5000, 5000],
            size,
            rotation: 0,
        };
        let create = image(Some(TEST_GIF.into()), [1200, 2200]);
        let change = image(None, [2500, 1700]);
        for ops in [[create.clone(), change.clone()], [change, create]] {
            let mut marks = Marks::default();
            for op in ops {
                marks.apply(op);
            }
            assert_eq!(marks.0.len(), 1);
            assert!(matches!(
                &marks.0[0].shape,
                Shape::Image {
                    data: Some(_),
                    size: [2500, 1700],
                    ..
                }
            ));
        }
    }

    #[test]
    fn batches_append_to_the_same_stroke_and_undo_removes_it() {
        let mut marks = Marks::default();
        let pen = |color| Annotation::Pen {
            display: "DISPLAY2".into(),
            id: 7,
            points: vec![[1, 2]; 64],
            color,
        };
        marks.apply(pen(Some(0x123456)));
        for _ in 0..40 {
            marks.apply(pen(Some(0xabcdef)));
        }
        assert_eq!(marks.0.len(), 1);
        assert!(
            matches!(&marks.0[0].shape, Shape::Pen { points, color: 0x123456 } if points.len() == MAX_ANNOTATION_POINTS)
        );
        marks.apply(Annotation::Undo {
            display: "DISPLAY2".into(),
            id: 7,
        });
        assert!(marks.0.is_empty());
        marks.apply(pen(None));
        assert!(matches!(
            marks.0[0].shape,
            Shape::Pen {
                color: DEFAULT_ANNOTATION_COLOR,
                ..
            }
        ));
    }
}
