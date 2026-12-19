import type { DisplayInfo } from "./api";
import { t } from "./i18n";
import { handles, scaleImage, transformImage, type ImageAction } from "./annotation-image";

const SCALE = 10_000;
const MAX_MARKS = 64;
const MAX_POINTS = 2048;
const MAX_TEXT = 200;
const DEFAULT_COLOR = 0xffdf40;

export type AnnotationTool = "pen" | "text" | "pickColor";
export type Point = [x: number, y: number];
type Mark = { id: number; points: Point[]; color: number } | { id: number; at: Point; text: string } | ImageMark;
export type ImageMark = { id: number; at: Point; size: Point; rotation: number; data: string };
export type Annotation =
  | { type: "pen"; display: string; id: number; points: Point[]; color?: number }
  | { type: "text"; display: string; id: number; at: Point; text: string }
  | { type: "image"; display: string; id: number; data?: string; at: Point; size: Point; rotation: number }
  | { type: "undo"; display: string; id: number }
  | { type: "clear"; through: number };

export function annotationColorHex(color: number): string {
  return `#${color.toString(16).padStart(6, "0")}`;
}

export function annotationPoint(rect: Pick<DOMRect, "left" | "top" | "width" | "height">, x: number, y: number): Point {
  const coordinate = (delta: number, size: number) => Math.round(SCALE * Math.max(0, Math.min(1, delta / Math.max(1, size))));
  return [coordinate(x - rect.left, rect.width), coordinate(y - rect.top, rect.height)];
}

export class SessionAnnotations {
  tool: AnnotationTool | null = null;
  color = DEFAULT_COLOR;
  pickFailed = false;
  private nextId = 0;
  private revision = 0;
  private readonly marks = new Map<string, Mark[]>();
  private readonly layers = new Map<HTMLCanvasElement, AnnotationLayer>();

  constructor(
    private readonly send: (op: Annotation) => Promise<boolean>,
    readonly pickColor: (video: HTMLCanvasElement, display: string, x: number, y: number) => void,
  ) {}

  setTool(tool: AnnotationTool | null) {
    this.tool = tool;
    this.pickFailed = false;
    for (const layer of this.layers.values()) layer.setTool(tool);
  }

  layout(video: HTMLCanvasElement, display: DisplayInfo, interactive: boolean) {
    if (!video.parentElement || video.style.display === "none") {
      this.remove(video);
      return;
    }
    let layer = this.layers.get(video);
    if (layer?.display !== display.name || layer.parent !== video.parentElement) {
      this.remove(video);
      layer = new AnnotationLayer(video, display.name, this);
      this.layers.set(video, layer);
    }
    layer.layout(interactive && this.tool);
  }

  remove(video: HTMLCanvasElement) {
    this.layers.get(video)?.remove();
    this.layers.delete(video);
  }

  reset() {
    this.revision++;
    this.tool = null;
    this.pickFailed = false;
    this.marks.clear();
    for (const video of this.layers.keys()) this.remove(video);
  }

  reconcile(before: DisplayInfo[], after: DisplayInfo[]) {
    for (const d of before) {
      if (after.some((a) => a.name === d.name && a.width === d.width && a.height === d.height && a.x === d.x && a.y === d.y)) continue;
      this.marks.delete(d.name);
      for (const [video, layer] of this.layers) if (layer.display === d.name) this.remove(video);
    }
  }

  allocate() { return ++this.nextId; }
  forDisplay(display: string): readonly Mark[] { return this.marks.get(display) ?? []; }

  async addImage(display: string, data: string, at: Point, size: Point) {
    const revision = this.revision;
    const id = this.allocate();
    const op = { type: "image" as const, display, id, data, at, size, rotation: 0 };
    const accepted = await this.send({ ...op, data: data.slice(data.indexOf(",") + 1) });
    if (accepted && revision === this.revision) {
      this.setTool(null);
      this.update(op);
      for (const layer of this.layers.values()) layer.selectImage(layer.display === display ? id : null);
    }
    return accepted && revision === this.revision;
  }

  removeImage(display: string, id: number) {
    this.apply({ type: "undo", display, id });
  }

  apply(op: Annotation) {
    this.update(op);
    void this.send(op);
  }

  private update(op: Annotation) {
    if (op.type === "clear") {
      this.revision++;
      this.marks.clear();
    } else {
      const marks = this.marks.get(op.display) ?? [];
      if (op.type === "undo") {
        this.marks.set(op.display, marks.filter((m) => m.id !== op.id));
      } else {
        const existing = marks.find((m) => m.id === op.id);
        if (!existing) {
          if (op.type === "image" && !op.data) return;
          const mark = op.type === "pen"
            ? { id: op.id, points: [...op.points], color: op.color ?? DEFAULT_COLOR }
            : op.type === "text" ? { id: op.id, at: op.at, text: op.text }
            : { id: op.id, at: op.at, size: op.size, rotation: op.rotation,
              data: op.data! };
          marks.push(mark);
          if (marks.length > MAX_MARKS) marks.shift();
          this.marks.set(op.display, marks);
        } else if (op.type === "pen" && "points" in existing) {
          existing.points.push(...op.points.slice(0, MAX_POINTS - existing.points.length));
        } else if (op.type === "image" && "size" in existing) {
          existing.at = op.at;
          existing.size = op.size;
          existing.rotation = op.rotation;
        }
      }
    }
    for (const layer of this.layers.values()) layer.paintSoon();
  }

  undo() {
    for (const layer of this.layers.values()) layer.finish();
    let latest: { type: "undo"; display: string; id: number } | undefined;
    for (const [display, marks] of this.marks) {
      for (const { id } of marks) if (!latest || id > latest.id) latest = { type: "undo", display, id };
    }
    if (latest) this.apply(latest);
  }

  clear() {
    for (const layer of this.layers.values()) layer.finish();
    this.apply({ type: "clear", through: this.nextId });
  }
}

class AnnotationLayer {
  private readonly canvas: HTMLCanvasElement;
  private readonly win: Window;
  private readonly box: HTMLDivElement;
  private usable = false;
  private tool: AnnotationTool | null = null;
  private editor: HTMLFormElement | null = null;
  private frame: number | null = null;
  private stroke: { pointer: number; id: number; color: number; count: number; points: Point[]; timer: number | null } | null = null;
  private selectedImage: number | null = null;

  constructor(
    private readonly video: HTMLCanvasElement,
    readonly display: string,
    private readonly marks: SessionAnnotations,
  ) {
    const doc = video.ownerDocument;
    this.win = doc.defaultView!;
    this.box = doc.createElement("div");
    this.box.className = "annotation-layer";
    this.canvas = doc.createElement("canvas");
    this.canvas.setAttribute("aria-hidden", "true");
    this.box.append(this.canvas);
    video.after(this.box);
    this.canvas.addEventListener("pointerdown", (e) => this.down(e));
    this.box.ownerDocument.addEventListener("keydown", this.keyDown);
    doc.addEventListener("pointerdown", this.outsideImage, true);
    this.canvas.addEventListener("pointermove", (e) => this.move(e));
    this.canvas.addEventListener("pointerup", (e) => {
      if (e.pointerId !== this.stroke?.pointer) return;
      this.move(e);
      this.finish();
    });
    for (const event of ["pointercancel", "lostpointercapture"]) {
      this.canvas.addEventListener(event, () => this.finish());
    }
  }

  get parent() { return this.box.parentElement; }

  layout(tool: AnnotationTool | false | null) {
    const { left, top, width, height } = this.video.style;
    Object.assign(this.box.style, { left, top, width, height });
    this.usable = tool !== false;
    if (!this.usable) this.selectImage(null);
    this.setTool(tool || null);
    this.paintSoon();
  }

  setTool(tool: AnnotationTool | null) {
    tool = this.usable ? tool : null;
    if (tool === this.tool) return;
    this.finish();
    this.closeEditor();
    this.tool = tool;
    if (tool) this.selectImage(null);
    this.canvas.dataset.tool = tool ?? "";
  }

  remove() {
    this.box.ownerDocument.removeEventListener("keydown", this.keyDown);
    this.box.ownerDocument.removeEventListener("pointerdown", this.outsideImage, true);
    if (this.stroke?.timer != null) this.win.clearTimeout(this.stroke.timer);
    this.stroke = null;
    if (this.frame !== null) this.win.cancelAnimationFrame(this.frame);
    this.box.remove();
  }

  selectImage(id: number | null) {
    if (id !== null && (this.tool || !this.usable)) return;
    if (id === this.selectedImage) return;
    this.selectedImage = id;
    this.paintSoon();
  }

  private outsideImage = (e: PointerEvent) => {
    if (this.selectedImage === null) return;
    const selected = this.box.querySelector(`[data-image-id="${this.selectedImage}"]`);
    if (!selected || !e.composedPath().includes(selected)) this.selectImage(null);
  };

  private keyDown = (e: KeyboardEvent) => {
    if (this.selectedImage === null || e.defaultPrevented) return;
    if (e.key === "Escape") this.selectImage(null);
    if (e.key === "Delete" || e.key === "Backspace") {
      e.preventDefault();
      this.marks.removeImage(this.display, this.selectedImage);
      this.selectImage(null);
    }
  };

  private point(e: PointerEvent) {
    return annotationPoint(this.canvas.getBoundingClientRect(), e.clientX, e.clientY);
  }

  private down(e: PointerEvent) {
    if (e.button !== 0 || !e.isPrimary || !this.tool) return;
    e.preventDefault();
    if (this.tool === "pickColor") {
      const { left, top, width, height } = this.canvas.getBoundingClientRect();
      if (width && height) {
        this.marks.pickColor(this.video, this.display, (e.clientX - left) / width, (e.clientY - top) / height);
      }
      return;
    }
    const at = this.point(e);
    if (this.tool === "text") {
      this.edit(at);
      return;
    }
    this.finish();
    this.canvas.setPointerCapture(e.pointerId);
    const id = this.marks.allocate();
    const color = this.marks.color;
    this.stroke = { pointer: e.pointerId, id, color, count: 1, points: [], timer: null };
    this.marks.apply({ type: "pen", display: this.display, id, color, points: [at] });
  }

  private move(e: PointerEvent) {
    const stroke = this.stroke;
    if (!stroke || stroke.pointer !== e.pointerId || stroke.count >= MAX_POINTS) return;
    stroke.points.push(this.point(e));
    stroke.count++;
    this.paintSoon();
    if (stroke.points.length >= 64) this.flush();
    else stroke.timer ??= this.win.setTimeout(() => this.flush(), 40);
  }

  private flush() {
    const stroke = this.stroke;
    if (!stroke) return;
    if (stroke.timer !== null) this.win.clearTimeout(stroke.timer);
    stroke.timer = null;
    const points = stroke.points.splice(0);
    if (points.length) this.marks.apply({ type: "pen", display: this.display, id: stroke.id, color: stroke.color, points });
  }

  finish() {
    if (!this.stroke) return;
    const pointer = this.stroke.pointer;
    this.flush();
    this.stroke = null;
    if (this.canvas.hasPointerCapture(pointer)) this.canvas.releasePointerCapture(pointer);
  }

  private edit(at: Point) {
    this.closeEditor();
    const doc = this.canvas.ownerDocument;
    const form = doc.createElement("form");
    form.className = "annotation-editor";
    form.style.left = `${at[0] / 100}%`;
    form.style.top = `${at[1] / 100}%`;
    form.style.translate = `${at[0] > SCALE / 2 ? "-100%" : "0"} ${at[1] > SCALE / 2 ? "-100%" : "0"}`;
    const input = doc.createElement("input");
    input.type = "text";
    input.maxLength = MAX_TEXT;
    input.placeholder = t("session.annotationText");
    input.setAttribute("aria-label", input.placeholder);
    const submit = doc.createElement("button");
    submit.type = "submit";
    submit.textContent = t("session.annotationAdd");
    const cancel = doc.createElement("button");
    cancel.type = "button";
    cancel.textContent = t("session.annotationCancel");
    cancel.onclick = () => this.closeEditor();
    form.onkeydown = (e) => {
      if (e.key === "Escape" && !e.isComposing) this.closeEditor();
    };
    form.onsubmit = (e) => {
      e.preventDefault();
      const text = input.value.trim();
      if (text) this.marks.apply({ type: "text", display: this.display, id: this.marks.allocate(), at, text });
      this.closeEditor();
    };
    form.append(input, submit, cancel);
    this.box.append(form);
    this.editor = form;
    input.focus({ preventScroll: true });
  }

  private closeEditor() {
    this.editor?.remove();
    this.editor = null;
  }

  paintSoon() {
    this.frame ??= this.win.requestAnimationFrame(() => {
      this.frame = null;
      this.paint();
    });
  }

  private paint() {
    const { width, height } = this.box.getBoundingClientRect();
    if (!width || !height) return;
    const dpr = Math.min(this.win.devicePixelRatio || 1, 4096 / Math.max(width, height));
    const w = Math.round(width * dpr);
    const h = Math.round(height * dpr);
    if (this.canvas.width !== w) this.canvas.width = w;
    if (this.canvas.height !== h) this.canvas.height = h;
    const ctx = this.canvas.getContext("2d");
    if (!ctx) return;
    ctx.clearRect(0, 0, w, h);
    const unit = Math.min(w, h) / 1000;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.font = `bold ${Math.max(12 * dpr, 32 * unit)}px sans-serif`;
    ctx.textBaseline = "top";
    const marks = this.marks.forDisplay(this.display);
    // Keep pen strokes above text without changing the undo order.
    for (const mark of [...marks].sort((a, b) => Number("points" in a) - Number("points" in b))) {
      if ("points" in mark) {
        const points = mark.id === this.stroke?.id ? [...mark.points, ...this.stroke.points] : mark.points;
        ctx.beginPath();
        for (const [x, y] of points) ctx.lineTo(x * w / SCALE, y * h / SCALE);
        const [x, y] = points.at(-1)!;
        if (points.length === 1) ctx.lineTo(x * w / SCALE + 0.01, y * h / SCALE);
        ctx.strokeStyle = "#151515";
        ctx.lineWidth = Math.max(3, 8 * unit);
        ctx.stroke();
        ctx.strokeStyle = annotationColorHex(mark.color);
        ctx.lineWidth = Math.max(2, 5 * unit);
        ctx.stroke();
      } else if ("text" in mark) {
        const x = mark.at[0] * w / SCALE;
        const y = Math.min(mark.at[1] * h / SCALE, h - Math.max(12 * dpr, 32 * unit));
        ctx.textAlign = mark.at[0] > SCALE / 2 ? "right" : "left";
        const max = Math.max(1, ctx.textAlign === "right" ? x : w - x);
        ctx.strokeStyle = "#151515";
        ctx.lineWidth = Math.max(2, 4 * unit);
        ctx.strokeText(mark.text, x, y, max);
        ctx.fillStyle = "#ffdf40";
        ctx.fillText(mark.text, x, y, max);
      } else {
        // Images are rendered as DOM elements so they remain interactive while
        // the canvas continues to handle pen/text input.
        let object = this.box.querySelector<HTMLDivElement>(`div[data-image-id="${mark.id}"]`);
        let image = object?.querySelector<HTMLImageElement>("img");
        if (!object || !image) {
          object = this.canvas.ownerDocument.createElement("div");
          object.dataset.imageId = String(mark.id);
          object.className = "annotation-image-object";
          image = this.canvas.ownerDocument.createElement("img");
          image.draggable = false;
          image.src = mark.data;
          image.addEventListener("pointerdown", (e) => this.imageDown(e, mark, "move"));
          image.addEventListener("wheel", (e) => this.imageWheel(e, mark), { passive: false });
          object.append(image);
          for (const action of handles) {
            const handle = this.canvas.ownerDocument.createElement("span");
            handle.className = `annotation-image-handle ${action}`;
            handle.addEventListener("pointerdown", (e) => this.imageDown(e, mark, action));
            object.append(handle);
          }
          this.box.append(object);
        }
        object.classList.toggle("selected", this.selectedImage === mark.id);
        Object.assign(object.style, {
          position: "absolute", left: `${mark.at[0] / 100}%`, top: `${mark.at[1] / 100}%`,
          width: `${mark.size[0] / 100}%`, height: `${mark.size[1] / 100}%`,
          transform: `translate(-50%, -50%) rotate(${mark.rotation / 100}deg)`,
          transformOrigin: "center", pointerEvents: this.usable ? "auto" : "none",
        });
        Object.assign(image.style, { width: "100%", height: "100%", display: "block" });
      }
    }
    for (const object of [...this.box.querySelectorAll<HTMLDivElement>("div[data-image-id]")]) {
      if (!this.marks.forDisplay(this.display).some((m) => "data" in m && String(m.id) === object.dataset.imageId)) {
        if (String(this.selectedImage) === object.dataset.imageId) this.selectedImage = null;
        object.remove();
      }
    }
  }

  private imageDown(e: PointerEvent, mark: ImageMark, action: ImageAction) {
    if (e.button !== 0 || !e.isPrimary) return;
    e.preventDefault();
    e.stopPropagation();
    this.marks.setTool(null);
    this.selectImage(mark.id);
    const target = e.currentTarget as HTMLElement;
    const rect = this.box.getBoundingClientRect();
    const start = { at: mark.at, size: mark.size, rotation: mark.rotation };
    const point = (p: PointerEvent): Point => [p.clientX - rect.left, p.clientY - rect.top];
    const origin = point(e);
    const move = (m: PointerEvent) => {
      if (m.pointerId !== e.pointerId) return;
      const next = transformImage(start, action, rect, origin, point(m), m.shiftKey);
      this.marks.apply({ type: "image", display: this.display, id: mark.id, ...next });
    };
    const finish = (m: PointerEvent) => {
      if (m.pointerId !== e.pointerId) return;
      target.removeEventListener("pointermove", move);
      target.removeEventListener("lostpointercapture", finish);
    };
    target.setPointerCapture(e.pointerId);
    target.addEventListener("pointermove", move);
    target.addEventListener("lostpointercapture", finish);
  }

  private imageWheel(e: WheelEvent, mark: ImageMark) {
    e.preventDefault();
    e.stopPropagation();
    this.marks.setTool(null);
    this.selectImage(mark.id);
    this.marks.apply({ type: "image", display: this.display, id: mark.id, at: mark.at,
      size: scaleImage(mark.size, e.deltaY < 0 ? 1.1 : 1 / 1.1), rotation: mark.rotation });
  }
}
