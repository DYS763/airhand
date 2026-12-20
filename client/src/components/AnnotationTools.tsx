import { useEffect, useRef, useState } from "react";
import { t } from "../lib/i18n";
import type { RemoteSession } from "../lib/session";
import { IconImage, IconTrash, IconUndo, IconClose } from "./Icons";

export function AnnotationStickerToggle({ session }: { session: RemoteSession }) {
  if (!session.canUseStickers) return null;
  return (
    <button type="button" className={`tb-btn icon ${session.stickerEditing ? "on" : ""}`}
      aria-pressed={session.stickerEditing} title={t("annotation.stickers")}
      aria-label={t("annotation.stickers")} onClick={() => session.setStickerEditing(!session.stickerEditing)}>
      <IconImage size={17} />
    </button>
  );
}

export function AnnotationTools({ session }: { session: RemoteSession }) {
  const toolbar = useRef<HTMLDivElement>(null);
  const [imageMessage, setImageMessage] = useState<string | null>(null);
  const canUseStickers = session.canUseStickers;

  useEffect(() => {
    const doc = toolbar.current?.ownerDocument;
    if (!canUseStickers || !doc) return;
    const onKey = (event: KeyboardEvent) => {
      if (!session.stickerEditing || event.defaultPrevented || event.isComposing) return;
      const target = event.target as HTMLElement | null;
      if (target?.isContentEditable || target?.closest("input, textarea, select")) return;
      if (event.key === "Escape") {
        event.preventDefault();
        session.setStickerEditing(false);
      } else if ((event.ctrlKey || event.metaKey) && !event.shiftKey && !event.altKey
        && event.key.toLowerCase() === "z") {
        event.preventDefault();
        if (!event.repeat) session.undoSticker();
      }
    };
    doc.addEventListener("keydown", onKey);
    return () => doc.removeEventListener("keydown", onKey);
  }, [canUseStickers, session]);

  if (!canUseStickers || !session.stickerEditing) return null;
  return (
    <div ref={toolbar} className="annotation-tools sticker-tools" role="toolbar" aria-label={t("annotation.stickers")}>
      <label className="tb-btn sticker-add">
        <IconImage size={16} />{t("annotation.addImage")}
        <input type="file" accept="image/*,.apng,.webp" hidden onChange={(event) => {
          const file = event.currentTarget.files?.[0];
          event.currentTarget.value = "";
          if (file) void session.addStickerImage(file).then((result) => {
            setImageMessage(t(result ? "annotation.imageAdded" : "annotation.imageFailed"));
          });
        }} />
      </label>
      <button type="button" className="tb-btn icon" title={t("annotation.undoSticker")}
        aria-label={t("annotation.undoSticker")} aria-keyshortcuts="Control+Z Meta+Z"
        onClick={() => session.undoSticker()}><IconUndo /></button>
      <button type="button" className="tb-btn icon" title={t("annotation.clearStickers")}
        aria-label={t("annotation.clearStickers")} onClick={() => session.clearStickers()}><IconTrash /></button>
      {session.annotationSendFailed && <span role="alert">{t("annotation.imageFailed")}</span>}
      {imageMessage && <span role="status">{imageMessage}</span>}
      <button type="button" className="tb-btn" title={t("annotation.stickerExitHint")}
        onClick={() => session.setStickerEditing(false)}><IconClose size={16} />{t("annotation.exit")}</button>
    </div>
  );
}
