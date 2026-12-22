import { useEffect, useRef, useState, type DragEvent, type ReactNode } from "react";
import { ArrowUpIcon, MonitorIcon, PlusIcon, StopIcon } from "./icons";

/** What pressing Enter in the composer should do. */
export function sendKeyAction(key: string, shiftKey: boolean): "send" | "newline" | null {
  if (key !== "Enter") return null;
  return shiftKey ? "newline" : "send";
}

/** Send is available only with text and while no reply is streaming. */
export function canSendNow(draft: string, streaming: boolean): boolean {
  return draft.trim().length > 0 && !streaming;
}

interface Props {
  value: string;
  onChange: (text: string) => void;
  onSend: () => void;
  streaming?: boolean;
  onStop?: () => void;
  placeholder: string;
  ariaLabel: string;
  /** Attach button: the caller opens the real picker/import. */
  onAttach: () => void;
  /** A dropped file (browser delivery) or a dropped path (desktop). */
  onDropFile: (file: File) => void;
  onDropPath: (path: string) => void;
  /** Context row shown above the card on the main screen. */
  topRow?: ReactNode;
  /** Increment to move focus into the field (new chat, chip pick). */
  focusNonce?: number;
  autoFocus?: boolean;
  /** Send/Enter is allowed even with an empty field (a question
   *  card option is picked, so the answer is already chosen). */
  allowSendWithoutText?: boolean;
}

function droppedPath(file: File): string | null {
  const path = (file as File & { path?: unknown }).path;
  return typeof path === "string" && path.length > 0 ? path : null;
}

/** A drag only matters here when it carries files (not, say,
 * selected text or a link being dragged within the app). */
export function dragHasFiles(types: readonly string[]): boolean {
  return types.includes("Files");
}

/**
 * The floating composer used on every chat field: + attach on the
 * left, the message field, and the round send button on the
 * right. There is deliberately no model picker here — the chat
 * model is chosen in Settings → Models. While Molly replies,
 * Send becomes Stop reply. Enter sends; Shift+Enter starts a new
 * line. The draft lives in the caller and is never touched by
 * background job events.
 */
export default function Composer(props: Props) {
  const {
    value,
    onChange,
    onSend,
    streaming = false,
    onStop,
    placeholder,
    ariaLabel,
    onAttach,
    onDropFile,
    onDropPath,
    topRow = null,
    focusNonce = 0,
    autoFocus = false,
    allowSendWithoutText = false,
  } = props;
  const canSend = allowSendWithoutText || canSendNow(value, streaming);
  const areaRef = useRef<HTMLTextAreaElement | null>(null);
  const [dragOver, setDragOver] = useState(false);

  // Grow with the text (one to about six lines), then scroll.
  useEffect(() => {
    const area = areaRef.current;
    if (!area) return;
    area.style.height = "auto";
    area.style.height = `${Math.min(area.scrollHeight, 144)}px`;
  }, [value]);

  useEffect(() => {
    if (focusNonce > 0) areaRef.current?.focus();
  }, [focusNonce]);

  const handleDragOver = (event: DragEvent) => {
    if (!dragHasFiles(event.dataTransfer.types)) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "copy";
    if (!dragOver) setDragOver(true);
  };

  const handleDragLeave = (event: DragEvent) => {
    // Moving between children of the shell fires dragleave on the
    // shell too; only leaving the shell itself ends the highlight.
    if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
    setDragOver(false);
  };

  const handleDrop = (event: DragEvent) => {
    event.preventDefault();
    setDragOver(false);
    const file = event.dataTransfer.files?.[0];
    if (!file) return;
    const path = droppedPath(file);
    if (path) onDropPath(path);
    else onDropFile(file);
  };

  return (
    <div
      className="composer-shell"
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      {topRow ? <div className="composer-toprow">{topRow}</div> : null}
      <div
        className={
          (topRow ? "composer-card composer-card-main" : "composer-card") +
          (dragOver ? " composer-drop" : "")
        }
      >
        <label className="sr-only" htmlFor="composer-field">
          {ariaLabel}
        </label>
        <button
          type="button"
          className="icon-btn composer-attach"
          onClick={onAttach}
          aria-label="Attach a reference image"
        >
          <PlusIcon size={24} />
        </button>
        <textarea
          id="composer-field"
          ref={areaRef}
          className="composer-area"
          value={value}
          onChange={(event) => onChange(event.target.value)}
          onKeyDown={(event) => {
            // An Enter that confirms an IME composition must not
            // send (or even preventDefault) — it belongs to the
            // composition. Ordinary Enter sends, Shift+Enter wraps.
            if (event.nativeEvent.isComposing) return;
            if (sendKeyAction(event.key, event.shiftKey) === "send") {
              event.preventDefault();
              if (canSend) onSend();
            }
          }}
          placeholder={placeholder}
          rows={1}
          aria-label={ariaLabel}
          autoFocus={autoFocus}
        />
        <div className="composer-actions">
          <div className="composer-spacer" />
          {streaming && onStop ? (
            <button
              type="button"
              className="icon-btn composer-stop"
              onClick={onStop}
              aria-label="Stop reply"
              title="Stop reply"
            >
              <StopIcon size={16} />
            </button>
          ) : (
            <button
              type="button"
              className="icon-btn composer-send"
              onClick={onSend}
              disabled={!canSend}
              aria-label="Send"
            >
              <ArrowUpIcon size={18} />
            </button>
          )}
        </div>
      </div>
    </div>
  );
}

/** The small context row above the main-screen composer. */
export function ComposerContextRow({ connected }: { connected: boolean }) {
  return (
    <>
      <span className="composer-context-item">
        <MonitorIcon size={16} />
        This computer
      </span>
      <span className="composer-context-item">
        <span className={connected ? "status-dot status-dot-ok" : "status-dot"} aria-hidden="true" />
        {connected ? "Models connected" : "No model connected"}
      </span>
    </>
  );
}
