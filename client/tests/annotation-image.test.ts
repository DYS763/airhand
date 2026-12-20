import assert from "node:assert/strict";
import { test } from "node:test";
import { animationFormat, initialImageSize, prepareImage, scaleImage, transformImage } from "../src/lib/annotation-image.ts";

test("animated image headers reject truncation, excessive dimensions, and payloads over the transport budget", async () => {
  const cases: [File, string][] = [
    [new File(["GIF89a"], "truncated.gif"), "invalid"],
    [new File(["GIF87a", new Uint8Array([0, 16, 1, 8])], "4096x2049.gif"), "invalid"],
    [new File(["GIF89a", new Uint8Array([1, 0, 1, 0]), new Uint8Array(2 * 1024 * 1024)], "large.gif"), "gif"],
  ];
  for (const [file, format] of cases) {
    assert.equal(await animationFormat(file), format);
    assert.equal(await prepareImage(file), null);
  }
});

test("stickers keep their source ratio on portrait and landscape displays", () => {
  for (const display of [{ width: 1920, height: 1080 }, { width: 1080, height: 1920 }]) {
    for (const [width, height] of [[400, 400], [800, 1200], [2048, 512]]) {
      const [x, y] = initialImageSize(width, height, display);
      assert.equal(Math.max(x, y), 2200);
      assert.ok(Math.abs(x * display.width / (y * display.height) - width / height) < 0.005);
    }
  }
});

const rect = { width: 1000, height: 500 };
const start = { at: [5000, 5000], size: [2000, 2000], rotation: 0 };

test("sticker transforms preserve the opposite edge and use both display axes", () => {
  const edge = transformImage(start, "w", rect, [400, 250], [350, 190], false);
  assert.deepEqual(edge, { at: [4750, 5000], size: [2500, 2000], rotation: 0 });
  const corner = transformImage(start, "se", rect, [600, 300], [650, 280], false);
  assert.deepEqual(corner, { at: [5250, 4800], size: [2500, 1600], rotation: 0 });
  const rotated = transformImage({ ...start, rotation: 9000 }, "e", rect, [500, 350], [570, 400], false);
  assert.deepEqual(rotated, { at: [5000, 5500], size: [2500, 2000], rotation: 9000 });
});

test("proportional resize and rotation stay within the protocol ranges", () => {
  const corner = transformImage(start, "se", rect, [600, 300], [650, 300], true);
  assert.deepEqual(corner.size, [2400, 2400]);
  assert.deepEqual(scaleImage([9500, 1900], 1.1), [10000, 2000]);
  assert.deepEqual(scaleImage([1800, 90], 0.9), [1800, 90]);
  const rotated = transformImage({ ...start, rotation: 17000 }, "rotate", rect, [500, 150], [600, 250], false);
  assert.equal(rotated.rotation, -10000);
  assert.deepEqual(rotated.at, start.at);
});
