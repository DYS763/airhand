import { t } from "../lib/i18n";
import type { RemoteSession } from "../lib/session";

export function AnnotationTools({ session }: { session: RemoteSession }) {
  if (!session.canAnnotate) {
    if (!session.viewOnlySupported || !session.viewOnly || session.viewOnlyPending
      || session.state !== "live" || session.annotationAvailable !== false) return null;
    return (
      <span className="tb-btn" role="status" title={session.annotationDetail ?? undefined}>
        {t("session.annotationUnavailable")}
      </span>
    );
  }
  return (
    <div className="annotation-tools" role="group" aria-label={t("session.annotations")}>
      <button type="button" className={`tb-btn ${session.annotationTool === "pen" ? "on" : ""}`}
        aria-pressed={session.annotationTool === "pen"} onClick={() => session.setAnnotationTool("pen")}>
        {t("session.annotationPen")}
      </button>
      <button type="button" className={`tb-btn ${session.annotationTool === "text" ? "on" : ""}`}
        aria-pressed={session.annotationTool === "text"} onClick={() => session.setAnnotationTool("text")}>
        {t("session.annotationTextTool")}
      </button>
      <button type="button" className="tb-btn" onClick={() => session.undoAnnotation()}>{t("session.annotationUndo")}</button>
      <button type="button" className="tb-btn" onClick={() => session.clearAnnotations()}>{t("session.annotationClear")}</button>
    </div>
  );
}
