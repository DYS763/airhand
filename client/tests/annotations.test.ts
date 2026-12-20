import assert from "node:assert/strict";
import { test } from "node:test";
import fs from "node:fs";
import vm from "node:vm";
import { stripTypeScriptTypes } from "node:module";

function harness(send: (op: any) => Promise<boolean> = async () => true) {
  const source = fs.readFileSync(new URL("../src/lib/annotations.ts", import.meta.url), "utf8")
    .replace(/^import[\s\S]*?from "[^"]+";\r?\n/gm, "");
  const sandbox: any = {};
  vm.runInNewContext(stripTypeScriptTypes(source, { mode: "transform" }).replace(/\bexport\s+/g, "")
    + "\nglobalThis.SessionAnnotations = SessionAnnotations;", sandbox);
  return new sandbox.SessionAnnotations(send, () => {});
}

test("连续画笔保留首段颜色，撤销删除整笔，清空携带最大标记编号", () => {
  const sent: any[] = [];
  const marks = harness(async op => { sent.push(op); return true; });
  const id = marks.allocate();
  marks.apply({ type: "pen", id, display: "left", points: [[1, 2]], color: 0x123456 });
  marks.apply({ type: "pen", id, display: "left", points: [[3, 4]], color: 0xffffff });
  assert.equal(marks.forDisplay("left")[0].points.length, 2);
  assert.equal(marks.forDisplay("left")[0].color, 0x123456);
  marks.undo();
  assert.equal(marks.forDisplay("left").length, 0);
  marks.clear();
  assert.equal(sent.at(-1).through, id);
});

test("上传期间清空或重置不会在本地重新显示迟到的图片", async () => {
  for (const operation of ["clear", "reset"]) {
    let finish: (ok: boolean) => void = () => {};
    const marks = harness(() => new Promise(resolve => { finish = resolve; }));
    const adding = marks.addImage("left", "data:image/png;base64,AAAA", [0, 0], [1000, 1000]);
    // Clear has its own send, so retain the upload completion before invoking it.
    const completeUpload = finish;
    marks[operation]();
    completeUpload(true);
    assert.equal(await adding, false);
    assert.equal(marks.forDisplay("left").length, 0);
  }
});

test("发送失败的图片不会加入本地历史", async () => {
  const marks = harness(async () => false);
  assert.equal(await marks.addImage("left", "data:image/png;base64,AAAA", [0, 0], [1000, 1000]), false);
  assert.equal(marks.forDisplay("left").length, 0);
});


test("画笔和文字只绘制颜色本身，不添加描边", () => {
  const source = fs.readFileSync(new URL("../src/lib/annotations.ts", import.meta.url), "utf8")
    .replace(/^import[\s\S]*?from "[^"]+";\r?\n/gm, "");
  const sandbox: any = {};
  vm.runInNewContext(stripTypeScriptTypes(source, { mode: "transform" }).replace(/\bexport\s+/g, "")
    + "\nglobalThis.AnnotationLayer = AnnotationLayer;", sandbox);
  const drawn: any[] = [];
  const ctx: any = {
    clearRect() {}, beginPath() {}, lineTo() {},
    stroke() { drawn.push(["stroke", this.strokeStyle]); },
    strokeText() { assert.fail("文字不应绘制描边"); },
    fillText(_text: string, x: number, y: number) { drawn.push(["text", this.fillStyle, x, y, this.textAlign, this.textBaseline]); },
  };
  const layer = Object.create(sandbox.AnnotationLayer.prototype);
  Object.assign(layer, {
    box: { getBoundingClientRect: () => ({ width: 800, height: 600 }), querySelectorAll: () => [] },
    canvas: { getContext: () => ctx }, win: { devicePixelRatio: 1 },
    marks: { forDisplay: () => [
      { id: 1, points: [[0, 0], [5000, 5000]], color: 0x123456 },
      { id: 2, at: [1000, 1000], text: "hello", color: 0xabcdef },
    ] },
  });
  layer.paint();
  assert.deepEqual(drawn, [["text", "#abcdef", 80, 60, "center", "middle"], ["stroke", "#123456"]]);
});


test("文字保留创建时的颜色，旧文字默认黄色", () => {
  const sent: any[] = [];
  const marks = harness(async op => { sent.push(op); return true; });
  marks.apply({ type: "text", id: 1, display: "main", at: [1000, 2000], text: "colored", color: 0x123456 });
  marks.color = 0xffffff;
  marks.apply({ type: "text", id: 2, display: "main", at: [1000, 3000], text: "old" });
  assert.equal(marks.forDisplay("main")[0].color, 0x123456);
  assert.equal(marks.forDisplay("main")[1].color, 0xffdf40);
  assert.equal(sent[0].color, 0x123456);
});
