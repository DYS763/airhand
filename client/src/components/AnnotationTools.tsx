import { useEffect, useRef, useState } from "react";
import { annotationColorHex } from "../lib/annotations";
import { t } from "../lib/i18n";
import type { RemoteSession } from "../lib/session";
import { Popover } from "./Popover";

const PEN_COLORS = [0xffdf40, 0xff595e, 0xff922b, 0x51cf66, 0x4dabf7, 0xb197fc, 0xffffff, 0x000000];

function AnnotationColors({ session }: { session: RemoteSession }) {
  const [open, setOpen] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const color = annotationColorHex(session.annotationColor);
  const picking = session.annotationTool === "pickColor";
  const pickHint = t(session.annotationPickFailed ? "session.annotationPickRetry" : "session.annotationPickHint");
  const closeAndFocus = () => {
    setOpen(false);
    button.current?.focus();
  };
  return (
    <div className="menu-anchor">
      <button ref={button} type="button" className={`tb-btn annotation-color-button ${open || picking ? "on" : ""}`}
        aria-expanded={open} title={picking ? pickHint : color}
        onClick={() => picking ? session.setAnnotationTool("pickColor") : setOpen(!open)}>
        <span className="annotation-swatch" style={{ backgroundColor: color }} aria-hidden="true" />
        {t(picking ? "session.annotationCancelPick" : "session.annotationColor")}
      </button>
      {picking && <span className="annotation-pick-hint" role="status">{pickHint}</span>}
      {open && !picking && (
        <Popover className="annotation-colors" onClose={() => setOpen(false)}>
          <div className="annotation-presets" role="group" aria-label={t("session.annotationPresetColors")}>
            {PEN_COLORS.map((preset) => {
              const hex = annotationColorHex(preset);
              return (
                <button key={preset} type="button" className="annotation-swatch" style={{ backgroundColor: hex }}
                  aria-label={hex} title={hex} aria-pressed={preset === session.annotationColor}
                  onClick={() => { session.setAnnotationColor(preset); closeAndFocus(); }} />
              );
            })}
          </div>
          <label className="annotation-custom-color">
            {t("session.annotationCustomColor")}
            <input type="color" value={color}
              onChange={(e) => session.setAnnotationColor(Number.parseInt(e.currentTarget.value.slice(1), 16))} />
          </label>
          <button type="button" className="tb-btn annotation-pick-button" onClick={() => {
            session.setAnnotationTool("pickColor");
            closeAndFocus();
          }}>{t("session.annotationPickColor")}</button>
        </Popover>
      )}
    </div>
  );
}

export function AnnotationTools({ session }: { session: RemoteSession }) {
  const toolbar = useRef<HTMLDivElement>(null);
  const [imageMessage, setImageMessage] = useState<string | null>(null);
  const canAnnotate = session.canAnnotate;
  useEffect(() => {
    const doc = toolbar.current?.ownerDocument;
    if (!canAnnotate || !doc) return;
    const onKey = (e: KeyboardEvent) => {
      if (!session.canAnnotate || e.defaultPrevented || e.isComposing) return;
      if (e.key === "Escape" && session.annotationTool === "pickColor") {
        e.preventDefault();
        session.setAnnotationTool("pickColor");
        return;
      }
      const target = e.target as HTMLElement | null;
      if (target?.isContentEditable || target?.closest?.("input, textarea, select")) return;
      if (e.key === "Escape") {
        e.preventDefault();
        session.setAnnotating(false);
        return;
      }
      if (!e.ctrlKey
        || e.shiftKey || e.altKey || e.metaKey || e.key.toLowerCase() !== "z") return;
      e.preventDefault();
      if (!e.repeat) session.undoAnnotation();
    };
    doc.addEventListener("keydown", onKey);
    return () => doc.removeEventListener("keydown", onKey);
  }, [canAnnotate, session]);

  if (!canAnnotate) return null;
  return (
    <div ref={toolbar} className="annotation-tools dys-annotation-tools" role="group" aria-label={t("session.annotations")}>
      <button type="button" className={`tb-btn ${session.annotationTool === "pen" ? "on" : ""}`}
        aria-pressed={session.annotationTool === "pen"} onClick={() => session.setAnnotationTool("pen")}>
        {t("session.annotationPen")}
      </button>
      <AnnotationColors session={session} />
      <button type="button" className={`tb-btn ${session.annotationTool === "text" ? "on" : ""}`}
        aria-pressed={session.annotationTool === "text"} onClick={() => session.setAnnotationTool("text")}>
        {t("session.annotationTextTool")}
      </button>
      <button type="button" className="tb-btn" aria-keyshortcuts="Control+Z"
        title={t("session.annotationUndoShortcut")} onClick={() => session.undoAnnotation()}>
        {t("session.annotationUndo")}
      </button>
      <button type="button" className="tb-btn" onClick={() => session.clearAnnotations()}>{t("session.annotationClear")}</button>
      <label className="tb-btn">
        {t("session.imageAdd")}
        <input type="file" accept="image/*,.apng,.webp" hidden onChange={(e) => {
          const file = e.currentTarget.files?.[0];
          e.currentTarget.value = "";
          if (file) void session.addOverlayImage(file).then((result) => {
            setImageMessage(t(result === "preview" ? "session.animationPreview" : result ? "session.imageAdded" : "session.imageFailed"));
          });
        }} />
      </label>
      {session.annotationSendFailed && <span role="alert">{t("session.annotationSendFailed")}</span>}
      {imageMessage && <span role="status">{imageMessage}</span>}
      <button type="button" className="tb-btn" onClick={() => session.setAnnotating(false)}>{t("annotation.exit")}</button>
    </div>
  );
}
