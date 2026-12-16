import type { ImageMark, Point } from "./annotations";

const SCALE = 10_000;
const MAX_IMAGE_BYTES = 8 * 1024 * 1024;
const MAX_PIXELS = 8_388_608;
const clamp = (v: number, min = 0) => Math.round(Math.max(min, Math.min(SCALE, v)));

// Width and height on the wire are fractions of different display axes.
export function initialImageSize(width: number, height: number, display: { width: number; height: number }): Point {
  const x = width / display.width, y = height / display.height;
  const factor = 2200 / Math.max(x, y);
  return [clamp(x * factor, 1), clamp(y * factor, 1)];
}

function dataURL(blob: Blob) {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}

export async function prepareImage(file: File, allowGif = true) {
  const header = await file.slice(0, 10).arrayBuffer();
  const signature = String.fromCharCode(...new Uint8Array(header).subarray(0, 6));
  const gif = signature === "GIF87a" || signature === "GIF89a";
  if (gif) {
    if (header.byteLength < 10 || file.size > MAX_IMAGE_BYTES) return null;
    const view = new DataView(header);
    const pixels = view.getUint16(6, true) * view.getUint16(8, true);
    if (!pixels || pixels > MAX_PIXELS) return null;
  }
  const image = new Image();
  const url = URL.createObjectURL(file);
  try {
    image.src = url;
    await image.decode();
    const { naturalWidth: width, naturalHeight: height } = image;
    if (!width || !height) return null;
    if (gif && allowGif) {
      const data = await dataURL(file.slice(0, file.size, "image/gif"));
      return { data, width, height, bytes: file.size, format: "gif" };
    }
    const canvas = document.createElement("canvas");
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    // Bound the working canvas even for very large, highly compressed originals.
    let scale = Math.min(1, 4096 / Math.max(width, height), Math.sqrt(MAX_PIXELS / (width * height)));
    for (;;) {
      // Rounding both dimensions up can exceed the host's hard pixel limit.
      canvas.width = Math.max(1, Math.floor(width * scale));
      canvas.height = Math.max(1, Math.floor(height * scale));
      ctx.drawImage(image, 0, 0, canvas.width, canvas.height);
      const png = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
      if (!png) return null;
      if (png.size <= MAX_IMAGE_BYTES) {
        return { data: await dataURL(png), width, height, bytes: png.size, format: gif ? "preview" : "png" };
      }
      scale *= 0.95 * Math.sqrt(MAX_IMAGE_BYTES / png.size);
    }
  } finally {
    URL.revokeObjectURL(url);
  }
}

export const handles = ["nw", "n", "ne", "e", "se", "s", "sw", "w", "rotate"] as const;
export type ImageAction = typeof handles[number] | "move";
type Transform = Pick<ImageMark, "at" | "size" | "rotation">;

export function scaleImage([w, h]: Point, factor: number): Point {
  factor = Math.min(SCALE / Math.max(w, h), Math.max(Math.min(1, 100 / Math.min(w, h)), factor));
  return [clamp(w * factor, 1), clamp(h * factor, 1)];
}

// Pointer coordinates are CSS pixels relative to the display. Always work from
// the initial transform so repeated pointer events don't accumulate rounding.
export function transformImage(
  start: Transform, action: ImageAction, { width, height }: { width: number; height: number },
  [x, y]: Point, [endX, endY]: Point, proportional: boolean,
): Transform {
  const { at, size, rotation } = start;
  const dx = endX - x, dy = endY - y;
  const move = (u: number, v: number): Point =>
    [clamp(at[0] + u * SCALE / width), clamp(at[1] + v * SCALE / height)];
  if (action === "move") return { at: move(dx, dy), size, rotation };
  if (action === "rotate") {
    const cx = at[0] * width / SCALE, cy = at[1] * height / SCALE;
    const delta = Math.atan2(endY - cy, endX - cx) - Math.atan2(y - cy, x - cx);
    const angle = rotation + Math.round(delta * 18000 / Math.PI);
    return { at, size, rotation: (angle + 54000) % 36000 - 18000 };
  }

  const sx = action.includes("w") ? -1 : action.includes("e") ? 1 : 0;
  const sy = action.includes("n") ? -1 : action.includes("s") ? 1 : 0;
  const rad = rotation * Math.PI / 18000;
  const cos = Math.cos(rad), sin = Math.sin(rad);
  const dw = sx * (dx * cos + dy * sin), dh = sy * (dy * cos - dx * sin);
  const w = size[0] * width / SCALE, h = size[1] * height / SCALE;
  const next: Point = proportional && sx && sy
    ? scaleImage(size, 1 + (dw * w + dh * h) / (w * w + h * h))
    : [clamp(size[0] + dw * SCALE / width, Math.min(100, size[0])),
       clamp(size[1] + dh * SCALE / height, Math.min(100, size[1]))];
  // Shift the center by half the change in local axes to pin the opposite handle.
  const u = sx * (next[0] - size[0]) * width / (2 * SCALE);
  const v = sy * (next[1] - size[1]) * height / (2 * SCALE);
  return { at: move(u * cos - v * sin, u * sin + v * cos), size: next, rotation };
}
