import assert from "node:assert/strict";
import { test } from "node:test";
import { animationFormat, initialImageSize, prepareImage, scaleImage, transformImage } from "../src/lib/annotation-image.ts";

test("根据容器识别 WebP 动图与 APNG，保留普通 WebP 和 PNG 的静态处理", async () => {
  const webp = Buffer.from("UklGRoQAAABXRUJQVlA4WAoAAAACAAAADwAADwAAQU5JTQYAAAAAAAAAAgBBTk1GKAAAAAAAAAAAAA8AAA8AAHgAAAJWUDhMDwAAAC8PwAMABxD9j/4HIqL/AQBBTk1GKAAAAAAAAAAAAA8AAA8AAPAAAABWUDhMDwAAAC8PwAMABxDR//4HIqL/AQA=", "base64");
  const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAYAAAAf8/9hAAAACGFjVEwAAAACAAAAAh2D8lwAAAAaZmNUTAAAAAAAAAAQAAAAEAAAAAAAAAAAAHgD6AAAL1fmuwAAACVJREFUeJxj/M/A8J+BAsBEieZRAyCAiYFCwDRqAMOoAQyUGwAAWG0CHi7JjB8AAAAaZmNUTAAAAAEAAAAQAAAAEAAAAAAAAAAAAPAD6AAANbL3PAAAAClmZEFUAAAAAnicY2Rg+P+fgQLARInmUQMggImBQsA0agDDqAEMlBsAAFZvAh5DkFGpAAAAAElFTkSuQmCC", "base64");
  assert.equal(await animationFormat(new Blob([webp])), "webp");
  assert.equal(await animationFormat(new Blob([png])), "apng");
  const metadata = Buffer.alloc(8192);
  metadata.writeUInt32BE(metadata.length - 12);
  metadata.write("tEXt", 4);
  assert.equal(await animationFormat(new Blob([png.subarray(0, 33), metadata, png.subarray(33)])), "apng");
  webp[20] = 0;
  assert.equal(await animationFormat(new Blob([webp])), null);
  assert.equal(await animationFormat(new Blob([png.subarray(0, 33), png.subarray(91)])), null);
  webp[20] = 2;
  webp.fill(255, 24, 30);
  assert.equal(await animationFormat(new Blob([webp])), "invalid");
  png.writeUInt32BE(999999, 16);
  assert.equal(await animationFormat(new Blob([png])), "invalid");
});

test("GIF 在解码前拒绝截断、尺寸超限或超过 8 MiB 的文件", async () => {
  const cases = [
    new File(["GIF89a"], "truncated.gif"),
    new File(["GIF87a", new Uint8Array([0, 16, 1, 8])], "4096x2049.gif"),
    new File(["GIF89a", new Uint8Array([1, 0, 1, 0]), new Uint8Array(8 << 20)], "large.gif"),
  ];
  for (const file of cases) assert.equal(await prepareImage(file), null);
});

test("贴图在横屏和竖屏上均按原图比例放置", () => {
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

test("拖边只改变一轴，拖角可自由拉伸，固定对边或对角", () => {
  const edge = transformImage(start, "w", rect, [400, 250], [350, 190], false);
  assert.deepEqual(edge, { at: [4750, 5000], size: [2500, 2000], rotation: 0 });
  const corner = transformImage(start, "se", rect, [600, 300], [650, 280], false);
  assert.deepEqual(corner, { at: [5250, 4800], size: [2500, 1600], rotation: 0 });
  const rotated = transformImage({ ...start, rotation: 9000 }, "e", rect, [500, 350], [570, 400], false);
  assert.deepEqual(rotated, { at: [5000, 5500], size: [2500, 2000], rotation: 9000 });
});

test("Shift 拖角及滚轮在尺寸上限仍保持比例，旋转跨越半圈后仍在协议范围内", () => {
  const corner = transformImage(start, "se", rect, [600, 300], [650, 300], true);
  assert.deepEqual(corner.size, [2400, 2400]);
  assert.deepEqual(scaleImage([9500, 1900], 1.1), [10000, 2000]);
  assert.deepEqual(scaleImage([1800, 90], 0.9), [1800, 90]);
  const rotated = transformImage({ ...start, rotation: 17000 }, "rotate", rect, [500, 150], [600, 250], false);
  assert.equal(rotated.rotation, -10000);
  assert.deepEqual(rotated.at, start.at);
});
