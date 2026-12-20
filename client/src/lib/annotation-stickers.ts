import type { DisplayInfo, StickerOperation } from "./api";
import { handles, scaleImage, transformImage, type ImageAction } from "./annotation-image.ts";

const MAX_STICKERS = 64;

export type Point = [x: number, y: number];
export type Sticker = { id: number; at: Point; size: Point; rotation: number; data: string };
export type { StickerOperation };

export class SessionStickers {
  private nextId = 0;
  revision = 0;
  private readonly stickers = new Map<string, Sticker[]>();
  private readonly layers = new Map<HTMLCanvasElement, StickerLayer>();

  private readonly send: (op: StickerOperation) => Promise<boolean>;

  constructor(send: (op: StickerOperation) => Promise<boolean>) {
    this.send = send;
  }

  layout(canvas: HTMLCanvasElement, display: DisplayInfo, interactive: boolean) {
    if (!canvas.parentElement || canvas.style.display === "none") {
      this.remove(canvas);
      return;
    }
    let layer = this.layers.get(canvas);
    if (layer?.display !== display.name || layer.parent !== canvas.parentElement) {
      this.remove(canvas);
      layer = new StickerLayer(canvas, display.name, this);
      this.layers.set(canvas, layer);
    }
    layer.layout(interactive);
  }

  remove(canvas: HTMLCanvasElement) {
    this.layers.get(canvas)?.remove();
    this.layers.delete(canvas);
  }

  reset() {
    this.revision++;
    this.nextId = 0;
    this.stickers.clear();
    for (const canvas of this.layers.keys()) this.remove(canvas);
  }

  private allocate() {
    this.nextId = (this.nextId + 1) >>> 0 || 1;
    return this.nextId;
  }

  forDisplay(display: string): readonly Sticker[] {
    return this.stickers.get(display) ?? [];
  }

  async add(display: string, dataUrl: string, size: Point) {
    const revision = this.revision;
    const id = this.allocate();
    const imageData = dataUrl.slice(dataUrl.indexOf(",") + 1);
    const op: StickerOperation = {
      type: "image", display, id, data: imageData, at: [5000, 5000], size, rotation: 0,
    };
    const accepted = await this.send(op);
    if (!accepted || revision !== this.revision) return false;

    this.update({ ...op, data: dataUrl });
    for (const layer of this.layers.values()) layer.select(layer.display === display ? id : null);
    return true;
  }

  removeSticker(display: string, id: number) {
    this.apply({ type: "undo", display, id });
  }

  apply(op: StickerOperation) {
    this.update(op);
    void this.send(op);
  }

  private update(op: StickerOperation) {
    if (op.type === "clear") {
      for (const [display, stickers] of this.stickers) {
        this.stickers.set(display, stickers.filter((sticker) => sticker.id > op.through));
      }
    } else {
      const stickers = this.stickers.get(op.display) ?? [];
      if (op.type === "undo") {
        this.stickers.set(op.display, stickers.filter((sticker) => sticker.id !== op.id));
      } else {
        const current = stickers.find((sticker) => sticker.id === op.id);
        if (!current) {
          if (!op.data) return;
          stickers.push({ ...op, data: op.data });
          if (stickers.length > MAX_STICKERS) stickers.shift();
          this.stickers.set(op.display, stickers);
        } else {
          current.at = op.at;
          current.size = op.size;
          current.rotation = op.rotation;
        }
      }
    }
    for (const layer of this.layers.values()) layer.paintSoon();
  }

  undo() {
    let latest: { type: "undo"; display: string; id: number } | undefined;
    for (const [display, stickers] of this.stickers) {
      for (const { id } of stickers) {
        if (!latest || id > latest.id) latest = { type: "undo", display, id };
      }
    }
    if (latest) this.apply(latest);
  }

  clear() {
    this.revision++;
    if (!this.nextId) return;
    this.apply({ type: "clear", through: this.nextId });
  }
}

class StickerLayer {
  private readonly win: Window;
  private readonly box: HTMLDivElement;
  private interactive = false;
  private frame: number | null = null;
  private selected: number | null = null;
  private readonly elements = new Map<number, HTMLDivElement>();

  private readonly canvas: HTMLCanvasElement;
  readonly display: string;
  private readonly stickers: SessionStickers;

  constructor(canvas: HTMLCanvasElement, display: string, stickers: SessionStickers) {
    this.canvas = canvas;
    this.display = display;
    this.stickers = stickers;
    const doc = canvas.ownerDocument;
    this.win = doc.defaultView!;
    this.box = doc.createElement("div");
    this.box.className = "annotation-sticker-layer";
    canvas.after(this.box);
    doc.addEventListener("keydown", this.keyDown);
    doc.addEventListener("pointerdown", this.outsideSticker, true);
  }

  get parent() {
    return this.box.parentElement;
  }

  layout(interactive: boolean) {
    const { left, top, width, height } = this.canvas.style;
    Object.assign(this.box.style, { left, top, width, height });
    this.interactive = interactive;
    if (!interactive) this.select(null);
    this.paintSoon();
  }

  remove() {
    const doc = this.box.ownerDocument;
    doc.removeEventListener("keydown", this.keyDown);
    doc.removeEventListener("pointerdown", this.outsideSticker, true);
    if (this.frame !== null) this.win.cancelAnimationFrame(this.frame);
    this.box.remove();
  }

  select(id: number | null) {
    if (!this.interactive) id = null;
    if (id === this.selected) return;
    this.selected = id;
    this.paintSoon();
  }

  private outsideSticker = (event: PointerEvent) => {
    if (this.selected === null) return;
    const selected = this.elements.get(this.selected);
    if (!selected || !event.composedPath().includes(selected)) this.select(null);
  };

  private keyDown = (event: KeyboardEvent) => {
    if (this.selected === null || event.defaultPrevented) return;
    const target = event.target as HTMLElement | null;
    if (target?.isContentEditable || target?.closest("input, textarea, select")) return;
    if (event.key === "Escape") {
      this.select(null);
    } else if (event.key === "Delete" || event.key === "Backspace") {
      event.preventDefault();
      this.stickers.removeSticker(this.display, this.selected);
      this.select(null);
    }
  };

  paintSoon() {
    if (this.frame !== null) return;
    this.frame = this.win.requestAnimationFrame(() => {
      this.frame = null;
      this.paint();
    });
  }

  private paint() {
    const liveIds = new Set<number>();
    for (const sticker of this.stickers.forDisplay(this.display)) {
      liveIds.add(sticker.id);
      let object = this.elements.get(sticker.id);
      if (!object) {
        object = this.canvas.ownerDocument.createElement("div");
        object.className = "annotation-sticker";
        object.dataset.stickerId = String(sticker.id);
        const image = this.canvas.ownerDocument.createElement("img");
        image.src = sticker.data;
        image.alt = "";
        image.draggable = false;
        image.addEventListener("pointerdown", (event) => this.imageDown(event, sticker.id, "move"));
        image.addEventListener("wheel", (event) => this.imageWheel(event, sticker.id), { passive: false });
        object.append(image);
        for (const action of handles) {
          const handle = this.canvas.ownerDocument.createElement("span");
          handle.className = `annotation-sticker-handle ${action}`;
          handle.addEventListener("pointerdown", (event) => this.imageDown(event, sticker.id, action));
          object.append(handle);
        }
        this.box.append(object);
        this.elements.set(sticker.id, object);
      }
      object.classList.toggle("selected", this.selected === sticker.id);
      Object.assign(object.style, {
        left: `${sticker.at[0] / 100}%`,
        top: `${sticker.at[1] / 100}%`,
        width: `${sticker.size[0] / 100}%`,
        height: `${sticker.size[1] / 100}%`,
        transform: `translate(-50%, -50%) rotate(${sticker.rotation / 100}deg)`,
        pointerEvents: this.interactive ? "auto" : "none",
      });
      for (const handle of object.querySelectorAll<HTMLElement>(".annotation-sticker-handle")) {
        handle.hidden = !this.interactive || this.selected !== sticker.id;
      }
    }
    for (const [id, object] of this.elements) {
      if (liveIds.has(id)) continue;
      object.remove();
      this.elements.delete(id);
      if (this.selected === id) this.selected = null;
    }
  }

  private imageDown(event: PointerEvent, id: number, action: ImageAction) {
    if (event.button !== 0 || !event.isPrimary || !this.interactive) return;
    event.preventDefault();
    event.stopPropagation();
    this.select(id);
    const target = event.currentTarget as HTMLElement;
    const sticker = this.stickers.forDisplay(this.display).find((item) => item.id === id);
    if (!sticker) return;
    const rect = this.box.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    const start = { at: sticker.at, size: sticker.size, rotation: sticker.rotation };
    const point = (pointer: PointerEvent): Point => [pointer.clientX - rect.left, pointer.clientY - rect.top];
    const origin = point(event);
    const move = (pointer: PointerEvent) => {
      if (pointer.pointerId !== event.pointerId) return;
      const next = transformImage(start, action, rect, origin, point(pointer), pointer.shiftKey);
      this.stickers.apply({ type: "image", display: this.display, id, ...next });
    };
    const finish = (pointer: PointerEvent) => {
      if (pointer.pointerId !== event.pointerId) return;
      target.removeEventListener("pointermove", move);
      target.removeEventListener("pointerup", finish);
      target.removeEventListener("pointercancel", finish);
      target.removeEventListener("lostpointercapture", finish);
    };
    target.setPointerCapture(event.pointerId);
    target.addEventListener("pointermove", move);
    target.addEventListener("pointerup", finish);
    target.addEventListener("pointercancel", finish);
    target.addEventListener("lostpointercapture", finish);
  }

  private imageWheel(event: WheelEvent, id: number) {
    if (!this.interactive) return;
    const sticker = this.stickers.forDisplay(this.display).find((item) => item.id === id);
    if (!sticker) return;
    event.preventDefault();
    event.stopPropagation();
    this.select(id);
    this.stickers.apply({
      type: "image", display: this.display, id, at: sticker.at,
      size: scaleImage(sticker.size, event.deltaY < 0 ? 1.1 : 1 / 1.1), rotation: sticker.rotation,
    });
  }
}
