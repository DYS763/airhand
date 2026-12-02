import { useEffect, useRef } from "react";
import { t } from "../lib/i18n";
import type { RemoteSession } from "../lib/session";

export function AnnotationTools({ session }: { session: RemoteSession }) {
  const toolbar = useRef<HTMLDivElement>(null);
  const canAnnotate = session.canAnnotate;
  useEffect(() => {
    const doc = toolbar.current?.ownerDocument;
    if (!canAnnotate || !doc) return;
    const undo = (e: KeyboardEvent) => {
      if (!session.canAnnotate || e.defaultPrevented || e.isComposing || !e.ctrlKey
        || e.shiftKey || e.altKey || e.metaKey || e.key.toLowerCase() !== "z") return;
      const target = e.target as HTMLElement | null;
      if (target?.isContentEditable || target?.closest?.("input, textarea, select")) return;
      e.preventDefault();
      if (!e.repeat) session.undoAnnotation();
    };
    doc.addEventListener("keydown", undo);
    return () => doc.removeEventListener("keydown", undo);
  }, [canAnnotate, session]);

  if (!canAnnotate) {
    if (!session.viewOnlySupported || !session.viewOnly || session.viewOnlyPending
      || session.state !== "live" || session.annotationAvailable !== false) return null;
    return (
      <span className="tb-btn" role="status" title={session.annotationDetail ?? undefined}>
        {t("session.annotationUnavailable")}
      </span>
    );
  }
  return (
    <div ref={toolbar} className="annotation-tools" role="group" aria-label={t("session.annotations")}>
      <button type="button" className={`tb-btn ${session.annotationTool === "pen" ? "on" : ""}`}
        aria-pressed={session.annotationTool === "pen"} onClick={() => session.setAnnotationTool("pen")}>
        {t("session.annotationPen")}
      </button>
      <button type="button" className={`tb-btn ${session.annotationTool === "text" ? "on" : ""}`}
        aria-pressed={session.annotationTool === "text"} onClick={() => session.setAnnotationTool("text")}>
        {t("session.annotationTextTool")}
      </button>
      <button type="button" className="tb-btn" aria-keyshortcuts="Control+Z"
        title={t("session.annotationUndoShortcut")} onClick={() => session.undoAnnotation()}>
        {t("session.annotationUndo")}
      </button>
      <button type="button" className="tb-btn" onClick={() => session.clearAnnotations()}>{t("session.annotationClear")}</button>
    </div>
  );
}
