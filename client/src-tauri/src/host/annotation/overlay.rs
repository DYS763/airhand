//! Windows 贴图窗口。每个会话单独管理，显示器或权限变化时一并销毁。
#[path = "overlay/window.rs"]
mod window;

use std::collections::HashSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
};
use std::time::{Duration, Instant};

use airhand_proto::session::{
    DisplayInfo, MAX_ANNOTATIONS_PER_DISPLAY, StickerOperation as Annotation,
};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use tokio::sync::watch;
use tracing::warn;

use self::window::{GdiPlus, Overlay, Sticker, Window};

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
                if let Err(err) = super::super::dpi_aware(|| run(&rx, &stopped, &availability_tx)) {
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

struct Mark {
    id: u32,
    // 变换可能先于图片到达，保留最新位置，等图片到达后再绘制。
    data: Option<Sticker>,
    at: [u16; 2],
    size: [u16; 2],
    rotation: i16,
}

#[derive(Default)]
struct Marks {
    marks: Vec<Mark>,
    removed: HashSet<u32>,
    cleared_through: u32,
}

impl Marks {
    fn animate(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for mark in &mut self.marks {
            if let Some(image) = &mut mark.data {
                changed |= image.advance(now);
            }
        }
        changed
    }

    fn apply(&mut self, op: Annotation) {
        let mark = match op {
            Annotation::Undo { id, .. } => {
                if !self
                    .marks
                    .iter()
                    .any(|mark| mark.id == id && mark.data.is_some())
                    && id > self.cleared_through
                    && self.removed.len() < MAX_ANNOTATIONS_PER_DISPLAY
                {
                    self.removed.insert(id);
                }
                self.marks.retain(|m| m.id != id);
                return;
            }
            Annotation::Clear { through } => {
                self.cleared_through = self.cleared_through.max(through);
                self.removed.retain(|&id| id > through);
                self.marks.retain(|m| m.id > through);
                return;
            }
            Annotation::Image {
                id,
                data,
                at,
                size,
                rotation,
                ..
            } => {
                if id <= self.cleared_through || self.removed.contains(&id) {
                    if data.is_some() {
                        self.removed.remove(&id);
                    }
                    return;
                }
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
                if let Some(existing) = self.marks.iter_mut().find(|m| m.id == id) {
                    if let Some(image) = data {
                        existing.data.get_or_insert(image);
                    } else {
                        existing.at = at;
                        existing.size = size;
                        existing.rotation = rotation;
                    }
                    return;
                }
                Mark {
                    id,
                    data,
                    at,
                    size,
                    rotation,
                }
            }
        };
        if self.marks.len() == MAX_ANNOTATIONS_PER_DISPLAY {
            self.marks.remove(0);
        }
        self.marks.push(mark);
    }
}

struct Layer {
    display: DisplayInfo,
    marks: Marks,
    overlay: Option<Overlay>,
    dirty: bool,
}

fn run(
    rx: &Receiver<Message>,
    stop: &AtomicBool,
    availability: &watch::Sender<Option<Status>>,
) -> Result<()> {
    let mut graphics = None;
    let mut layers = Layers::default();
    while !stop.load(Ordering::Relaxed) {
        Window::pump_messages();
        // Count drawing time against the frame duration. Keep the regular
        // desktop check interval when no animation is due sooner.
        let now = Instant::now();
        let wait = layers
            .items
            .iter()
            .flat_map(|l| &l.marks.marks)
            .filter_map(|m| m.data.as_ref()?.next)
            .min()
            .map_or(TICK, |due| due.saturating_duration_since(now).min(TICK));
        let first = match rx.recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
            Ok(message) => Some(message),
        };
        let status = if super::super::desktop::user_desktop() {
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
            layers = Layers::default();
            messages.for_each(drop);
            continue;
        };
        for message in messages {
            layers.apply(message)?;
        }
        let now = Instant::now();
        for layer in &mut layers.items {
            layer.dirty |= layer.marks.animate(now);
            if !layer.dirty {
                continue;
            }
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            if layer.marks.marks.is_empty() {
                layer.overlay = None;
            } else {
                if layer.overlay.is_none() {
                    layer.overlay = Some(Overlay::new(&layer.display, *transparency)?);
                }
                if let Some(overlay) = &layer.overlay {
                    overlay
                        .paint(&layer.display, &layer.marks.marks)
                        .context("drawing stickers")?;
                }
            }
            layer.dirty = false;
        }
    }
    Ok(())
}

fn pixels(display: &DisplayInfo) -> u64 {
    u64::from(display.width) * u64::from(display.height)
}

// A clear can arrive before the first image, and undo must survive window teardown.
#[derive(Default)]
struct Layers {
    items: Vec<Layer>,
    cleared_through: u32,
}

impl Layers {
    fn apply(&mut self, message: Message) -> Result<()> {
        let Message::Apply(display, op) = message;
        if let Annotation::Clear { through } = op {
            self.cleared_through = self.cleared_through.max(through);
            for layer in &mut self.items {
                layer.marks.apply(Annotation::Clear { through });
                layer.dirty = true;
            }
        } else if let Some(display) = display {
            let layer = if let Some(layer) = self
                .items
                .iter_mut()
                .find(|l| l.display.name == display.name)
            {
                layer
            } else {
                let existing: u64 = self.items.iter().map(|l| pixels(&l.display)).sum();
                ensure!(
                    (1..=MAX_OVERLAY_PIXELS - existing).contains(&pixels(&display)),
                    "sticker overlay exceeds pixel budget"
                );
                self.items.push(Layer {
                    display,
                    marks: Marks {
                        cleared_through: self.cleared_through,
                        ..Marks::default()
                    },
                    overlay: None,
                    dirty: false,
                });
                self.items.last_mut().unwrap()
            };
            layer.marks.apply(op);
            layer.dirty = true;
        }
        Ok(())
    }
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
            assert_eq!(marks.marks.len(), 1);
            assert!(matches!(
                &marks.marks[0],
                Mark {
                    data: Some(_),
                    size: [2500, 1700],
                    ..
                }
            ));
        }
    }

    #[test]
    fn undo_and_clear_remove_only_the_selected_stickers() {
        let mut marks = Marks::default();
        let image = |id| Annotation::Image {
            display: "DISPLAY2".into(),
            id,
            data: None,
            at: [5000, 5000],
            size: [2200, 2200],
            rotation: 0,
        };
        marks.apply(image(1));
        marks.apply(image(2));
        assert_eq!(marks.marks.len(), 2);
        marks.apply(Annotation::Undo {
            display: "DISPLAY2".into(),
            id: 1,
        });
        assert_eq!(
            marks.marks.iter().map(|mark| mark.id).collect::<Vec<_>>(),
            [2]
        );
        marks.apply(Annotation::Clear { through: 1 });
        assert_eq!(
            marks.marks.iter().map(|mark| mark.id).collect::<Vec<_>>(),
            [2]
        );
        marks.apply(Annotation::Clear { through: u32::MAX });
        assert!(marks.marks.is_empty());
    }

    #[test]
    fn clear_and_undo_before_first_window_survive_late_images() {
        let _gdi = GdiPlus::new().unwrap();
        let mut layers = Layers::default();
        let display = DisplayInfo {
            index: 0,
            name: "test".into(),
            x: 0,
            y: 0,
            width: 64,
            height: 64,
            primary: true,
        };
        layers
            .apply(Message::Apply(None, Annotation::Clear { through: 1 }))
            .unwrap();
        layers
            .apply(Message::Apply(
                Some(display.clone()),
                Annotation::Undo {
                    display: display.name.clone(),
                    id: 2,
                },
            ))
            .unwrap();
        for id in 1..=3 {
            layers
                .apply(Message::Apply(
                    Some(display.clone()),
                    Annotation::Image {
                        display: display.name.clone(),
                        id,
                        data: Some(TEST_GIF.into()),
                        at: [5000, 5000],
                        size: [1000, 1000],
                        rotation: 0,
                    },
                ))
                .unwrap();
        }
        let marks = &layers.items[0].marks.marks;
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].id, 3);
    }

    #[test]
    fn late_bulk_images_cannot_resurrect_undone_or_cleared_stickers() {
        let _gdi = GdiPlus::new().unwrap();
        let mut marks = Marks::default();
        let image = |id, data| Annotation::Image {
            display: "DISPLAY2".into(),
            id,
            data,
            at: [5000, 5000],
            size: [2200, 2200],
            rotation: 0,
        };
        marks.apply(Annotation::Undo {
            display: "DISPLAY2".into(),
            id: 1,
        });
        marks.apply(image(1, Some(TEST_GIF.into())));
        assert!(marks.marks.is_empty());

        marks.apply(image(2, None));
        marks.apply(Annotation::Undo {
            display: "DISPLAY2".into(),
            id: 2,
        });
        marks.apply(image(2, Some(TEST_GIF.into())));
        assert!(marks.marks.is_empty());

        marks.apply(Annotation::Clear { through: 3 });
        marks.apply(image(3, Some(TEST_GIF.into())));
        assert!(marks.marks.is_empty());
        marks.apply(image(4, Some(TEST_GIF.into())));
        assert_eq!(
            marks.marks.iter().map(|mark| mark.id).collect::<Vec<_>>(),
            [4]
        );
    }
}
