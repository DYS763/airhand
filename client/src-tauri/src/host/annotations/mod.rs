//! 仅观看会话的本地覆盖层。每个会话一个窗口线程，退出时一起释放。
mod window;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
};
use std::time::Duration;

use airhand_proto::session::{
    Annotation, DisplayInfo, MAX_ANNOTATION_POINTS, MAX_ANNOTATIONS_PER_DISPLAY,
};
use anyhow::{Context, Result, ensure};
use tokio::sync::{oneshot, watch};
use tracing::warn;

use self::window::{GdiPlus, Overlay, Window};

const TICK: Duration = Duration::from_millis(24);
const MAX_OVERLAY_PIXELS: u64 = 64 * 1024 * 1024;

enum Message {
    Apply(Option<DisplayInfo>, Annotation),
    Displays(Vec<DisplayInfo>),
}

pub(super) struct Annotations {
    tx: SyncSender<Message>,
    stop: Arc<AtomicBool>,
    availability: watch::Receiver<bool>,
}

impl Annotations {
    pub async fn start() -> Result<Self> {
        let (ready_tx, ready) = oneshot::channel();
        let (availability_tx, availability) = watch::channel(false);
        let (tx, rx) = mpsc::sync_channel(64);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("airhand-annotations".into())
            .spawn(move || {
                if let Err(err) = super::dpi_aware(|| run(&rx, &stopped, ready_tx, availability_tx))
                {
                    warn!(%err, "Windows annotation overlay stopped");
                }
            })?;
        ready.await.context("starting the annotation overlay")?;
        Ok(Self {
            tx,
            stop,
            availability,
        })
    }

    pub fn apply(&self, display: Option<DisplayInfo>, op: Annotation) -> bool {
        self.tx.try_send(Message::Apply(display, op)).is_ok()
    }

    pub fn reconcile(&self, displays: Vec<DisplayInfo>) -> bool {
        self.tx.try_send(Message::Displays(displays)).is_ok()
    }

    pub fn available(&mut self) -> bool {
        *self.availability.borrow_and_update()
    }

    pub async fn changed(&mut self) -> Option<bool> {
        self.availability.changed().await.ok()?;
        Some(self.available())
    }
}

impl Drop for Annotations {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub(super) fn bounds(display: &DisplayInfo) -> [i32; 4] {
    [
        display.x,
        display.y,
        display.width as i32,
        display.height as i32,
    ]
}

enum Shape {
    Pen(Vec<[u16; 2]>),
    Text([u16; 2], String),
}

struct Mark {
    id: u32,
    shape: Shape,
}

#[derive(Default)]
struct Marks(Vec<Mark>);

impl Marks {
    fn apply(&mut self, op: Annotation) {
        let mark = match op {
            Annotation::Undo { id, .. } => {
                self.0.retain(|m| m.id != id);
                return;
            }
            Annotation::Pen { id, points, .. } => Mark {
                id,
                shape: Shape::Pen(points),
            },
            Annotation::Text { id, at, text, .. } => Mark {
                id,
                shape: Shape::Text(at, text),
            },
            Annotation::Clear => return,
        };
        if let Some(existing) = self.0.iter_mut().find(|m| m.id == mark.id) {
            if let (Shape::Pen(old), Shape::Pen(new)) = (&mut existing.shape, mark.shape) {
                old.extend(
                    new.into_iter()
                        .take(MAX_ANNOTATION_POINTS.saturating_sub(old.len())),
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
    ready: oneshot::Sender<()>,
    availability: watch::Sender<bool>,
) -> Result<()> {
    use windows_version::OsVersion;
    ensure!(
        OsVersion::current() >= OsVersion::new(10, 0, 0, 19041),
        "Windows 10 version 2004 is required for desktop capture exclusion"
    );
    let _graphics = GdiPlus::new()?;
    // 窗口能被排除在采集之外才公布支持。旧系统可能只支持用黑块替代窗口。
    drop(Window::new()?);
    availability.send_replace(super::desktop::annotations_can_paint());
    if ready.send(()).is_err() {
        return Ok(());
    }
    let mut layers: Vec<Layer> = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        Window::pump_messages();
        let first = match rx.recv_timeout(TICK) {
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
            Ok(message) => Some(message),
        };
        let available = super::desktop::annotations_can_paint();
        availability.send_if_modified(|old| {
            let changed = *old != available;
            *old = available;
            changed
        });
        let messages = first.into_iter().chain(rx.try_iter().take(63));
        if !available {
            layers.clear();
            messages.for_each(drop);
            continue;
        }
        for message in messages {
            apply(&mut layers, message)?;
        }
        layers.retain(|layer| !layer.marks.0.is_empty());
        for layer in layers.iter_mut().filter(|l| l.dirty) {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            layer.overlay.paint(&layer.display, &layer.marks.0)?;
            layer.dirty = false;
        }
    }
    Ok(())
}

fn pixels(display: &DisplayInfo) -> u64 {
    u64::from(display.width) * u64::from(display.height)
}

fn apply(layers: &mut Vec<Layer>, message: Message) -> Result<()> {
    match message {
        Message::Displays(displays) => layers.retain(|layer| {
            displays
                .iter()
                .any(|d| d.name == layer.display.name && bounds(d) == bounds(&layer.display))
        }),
        Message::Apply(None, Annotation::Clear) => layers.clear(),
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
                let overlay = Overlay::new(&display)?;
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
mod tests {
    use super::*;

    #[test]
    fn batches_append_to_the_same_stroke_and_undo_removes_it() {
        let mut marks = Marks::default();
        let pen = |points| Annotation::Pen {
            display: "DISPLAY2".into(),
            id: 7,
            points,
        };
        for _ in 0..40 {
            marks.apply(pen(vec![[1, 2]; 64]));
        }
        assert_eq!(marks.0.len(), 1);
        assert!(
            matches!(&marks.0[0].shape, Shape::Pen(points) if points.len() == MAX_ANNOTATION_POINTS)
        );
        marks.apply(Annotation::Undo {
            display: "DISPLAY2".into(),
            id: 7,
        });
        assert!(marks.0.is_empty());
    }
}
