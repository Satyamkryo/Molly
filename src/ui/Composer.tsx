import { useEffect, useRef, useState, type DragEvent, type ReactNode } from "react";
import { ArrowUpIcon, ChevronUpIcon, MonitorIcon, PlusIcon, StopIcon } from "./icons";

/** What pressing Enter in the composer should do. */
export function sendKeyAction(key: string, shiftKey: boolean): "send" | "newline" | null {
  if (key !== "Enter") return null;
  return shiftKey ? "newline" : "send";
}

/** Send is available only with text and while no reply is streaming. */
export function canSendNow(draft: string, streaming: boolean): boolean {
  return draft.trim().length > 0 && !streaming;
}

export interface ModelMenuModel {
  modelId: string;
  note: string;
}

export interface ModelMenuGroup {
  profileId: string;
  heading: string;
  models: ModelMenuModel[];
}

export interface ModelMenu {
  currentModelId: string | null;
  groups: ModelMenuGroup[];
  onPick: (profileId: string, modelId: string) => void;
  onOpenSettings: () => void;
  /** Called when the menu is opened, so the caller can load the
   * real catalogs before listing them. */
  onRequestOpen?: () => void;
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
  /** Main-screen two-tier composer: dropdown model menu. */
  modelMenu?: ModelMenu | null;
  /** Context row shown above the card on the main screen. */
  topRow?: ReactNode;
  /** Increment to move focus into the field (new chat, chip pick). */
  focusNonce?: number;
  autoFocus?: boolean;
}

function droppedPath(file: File): string | null {
  const path = (file as File & { path?: unknown }).path;
  return typeof path === "string" && path.length > 0 ? path : null;
}

/**
 * The floating composer used on every chat field: + attach on the
 * left, the message field, and (on the main screen) the model
 * dropdown plus the round send button on the right. While Molly
 * replies, Send becomes Stop reply. Enter sends; Shift+Enter
 * starts a new line. The draft lives in the caller and is never
 * touched by background job events.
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
    modelMenu = null,
    topRow = null,
    focusNonce = 0,
    autoFocus = false,
  } = props;
  const [menuOpen, setMenuOpen] = useState(false);
  const areaRef = useRef<HTMLTextAreaElement | null>(null);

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

  const handleDrop = (event: DragEvent) => {
    event.preventDefault();
    const file = event.dataTransfer.files?.[0];
    if (!file) return;
    const path = droppedPath(file);
    if (path) onDropPath(path);
    else onDropFile(file);
  };

  const toggleMenu = () => {
    const next = !menuOpen;
    setMenuOpen(next);
    if (next) modelMenu?.onRequestOpen?.();
  };

  const pickModel = (profileId: string, modelId: string) => {
    setMenuOpen(false);
    modelMenu?.onPick(profileId, modelId);
  };

  return (
    <div className="composer-shell" onDragOver={(e) => e.preventDefault()} onDrop={handleDrop}>
      {topRow ? <div className="composer-toprow">{topRow}</div> : null}
      <div className={topRow ? "composer-card composer-card-main" : "composer-card"}>
        {menuOpen && modelMenu ? (
          <div className="model-menu" role="listbox" aria-label="Choose a model">
            {modelMenu.groups.length === 0 ||
            modelMenu.groups.every((g) => g.models.length === 0) ? (
              <>
                <div className="model-menu-heading">No model connected yet</div>
                <div className="model-menu-note">
                  Connect a vision-capable language model in Settings to see models here.
                </div>
                <button
                  type="button"
                  className="btn btn-primary model-menu-settings"
                  onClick={() => {
                    setMenuOpen(false);
                    modelMenu.onOpenSettings();
                  }}
                >
                  Open Settings → Models
                </button>
              </>
            ) : (
              <>
                {modelMenu.groups
                  .filter((g) => g.models.length > 0)
                  .map((group) => (
                    <div key={group.profileId} className="model-menu-group">
                      <div className="model-menu-heading">{group.heading}</div>
                      {group.models.map((model) => {
                        const selected = model.modelId === modelMenu.currentModelId;
                        return (
                          <button
                            key={`${group.profileId}:${model.modelId}`}
                            type="button"
                            role="option"
                            aria-selected={selected}
                            className={selected ? "model-menu-item selected" : "model-menu-item"}
                            onClick={() => pickModel(group.profileId, model.modelId)}
                          >
                            <span className="model-menu-name">{model.modelId}</span>
                            <span className="model-menu-note-inline">{model.note}</span>
                          </button>
                        );
                      })}
                    </div>
                  ))}
                <div className="model-menu-foot">
                  Only models that accept image input are listed. Add an API key in Settings to
                  see more services.
                </div>
              </>
            )}
          </div>
        ) : null}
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
            if (sendKeyAction(event.key, event.shiftKey) === "send") {
              event.preventDefault();
              if (canSendNow(value, streaming)) onSend();
            }
          }}
          placeholder={placeholder}
          rows={1}
          aria-label={ariaLabel}
          autoFocus={autoFocus}
        />
        <div className="composer-actions">
          <div className="composer-spacer" />
          {modelMenu ? (
            <button
              type="button"
              className="model-btn"
              aria-haspopup="listbox"
              aria-expanded={menuOpen}
              aria-label="Choose a model"
              onClick={toggleMenu}
            >
              <span className="model-btn-name">{modelMenu.currentModelId ?? "Choose a model"}</span>
              <ChevronUpIcon size={14} />
            </button>
          ) : null}
          {streaming && onStop ? (
            <button
              type="button"
              className="icon-btn composer-stop"
              onClick={onStop}
              aria-label="Stop reply"
            >
              <StopIcon size={16} />
              <span className="composer-stop-label">Stop reply</span>
            </button>
          ) : (
            <button
              type="button"
              className="icon-btn composer-send"
              onClick={onSend}
              disabled={!canSendNow(value, streaming)}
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
