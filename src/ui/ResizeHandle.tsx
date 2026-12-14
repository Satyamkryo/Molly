import { useEffect, useRef, useState } from "react";

/**
 * Draggable panel sash between the sidebar/main panel and the
 * main panel/podium, in the style of other desktop apps: fully
 * invisible (no separator is drawn); the resize cursor on hover
 * and during the drag is the only feedback. Widths are clamped,
 * persisted locally, reset on double-click, and adjustable with
 * the arrow keys when the sash has focus.
 */

export const PANEL_WIDTHS_STORAGE_KEY = "molly-panel-widths";

export const SIDEBAR_WIDTH_DEFAULT = 320;
export const SIDEBAR_WIDTH_MIN = 220;
export const SIDEBAR_WIDTH_MAX = 480;
export const PODIUM_WIDTH_DEFAULT = 560;
export const PODIUM_WIDTH_MIN = 320;
export const PODIUM_WIDTH_MAX = 960;

/** The chat panel between the sidebar and the podium never gets
 *  narrower than this while a sash is dragged; past it the drag
 *  stops instead of crushing the conversation. Matches the
 *  `.main-panel` min-width in styles.css. */
export const CHAT_PANEL_MIN = 420;

export interface PanelWidths {
  sidebar: number;
  podium: number;
}

export const DEFAULT_PANEL_WIDTHS: PanelWidths = {
  sidebar: SIDEBAR_WIDTH_DEFAULT,
  podium: PODIUM_WIDTH_DEFAULT,
};

export function clampPanelWidth(value: number, min: number, max: number): number {
  if (!Number.isFinite(value)) return min;
  return Math.min(max, Math.max(min, Math.round(value)));
}

/**
 * Limit a requested panel width so the chat panel keeps at least
 * `CHAT_PANEL_MIN`. `current` is the panel's rendered width and
 * `chatWidth` the chat panel's rendered width; shrinking is never
 * limited, growing may use only the chat's spare room.
 */
export function limitToChatRoom(
  requested: number,
  current: number,
  chatWidth: number,
  min: number,
): number {
  if (!Number.isFinite(chatWidth) || requested <= current) return requested;
  const room = Math.max(0, chatWidth - CHAT_PANEL_MIN);
  return Math.max(min, Math.min(requested, Math.round(current + room)));
}

function widthOr(value: unknown, fallback: number, min: number, max: number): number {
  return typeof value === "number" && Number.isFinite(value)
    ? clampPanelWidth(value, min, max)
    : fallback;
}

/** Parse persisted widths; anything missing or invalid falls back
 *  to the defaults, and stored values are clamped to the ranges. */
export function parsePanelWidths(raw: string | null): PanelWidths {
  if (!raw) return { ...DEFAULT_PANEL_WIDTHS };
  try {
    const parsed = JSON.parse(raw) as { sidebar?: unknown; podium?: unknown } | null;
    if (!parsed || typeof parsed !== "object") return { ...DEFAULT_PANEL_WIDTHS };
    return {
      sidebar: widthOr(
        parsed.sidebar,
        SIDEBAR_WIDTH_DEFAULT,
        SIDEBAR_WIDTH_MIN,
        SIDEBAR_WIDTH_MAX,
      ),
      podium: widthOr(
        parsed.podium,
        PODIUM_WIDTH_DEFAULT,
        PODIUM_WIDTH_MIN,
        PODIUM_WIDTH_MAX,
      ),
    };
  } catch {
    return { ...DEFAULT_PANEL_WIDTHS };
  }
}

export function loadPanelWidths(): PanelWidths {
  try {
    return parsePanelWidths(localStorage.getItem(PANEL_WIDTHS_STORAGE_KEY));
  } catch {
    return { ...DEFAULT_PANEL_WIDTHS };
  }
}

export function savePanelWidths(widths: PanelWidths): void {
  try {
    localStorage.setItem(PANEL_WIDTHS_STORAGE_KEY, JSON.stringify(widths));
  } catch {
    // Storage may be unavailable; widths just will not persist.
  }
}

interface ResizeHandleProps {
  /** Spoken name, e.g. "Resize sidebar". */
  label: string;
  /** Current width of the panel this handle sizes. */
  value: number;
  min: number;
  max: number;
  defaultWidth: number;
  /** +1 when dragging right widens the panel (sidebar), -1 when
   *  dragging right narrows it (podium, whose handle is its left
   *  edge). */
  direction: 1 | -1;
  onChange: (width: number) => void;
}

const KEYBOARD_STEP = 16;

export default function ResizeHandle({
  label,
  value,
  min,
  max,
  defaultWidth,
  direction,
  onChange,
}: ResizeHandleProps) {
  const dragRef = useRef<{ pointerId: number; startX: number; startW: number } | null>(
    null,
  );
  const [dragging, setDragging] = useState(false);

  const endDrag = () => {
    dragRef.current = null;
    setDragging(false);
    document.body.classList.remove("panel-resizing");
  };

  // Unmounting mid-drag (e.g. the panel collapses) must not leave
  // the global resize style behind: only the handle that owns
  // the active drag removes it.
  useEffect(() => {
    return () => {
      if (dragRef.current) {
        dragRef.current = null;
        document.body.classList.remove("panel-resizing");
      }
    };
  }, []);

  return (
    <div
      className={dragging ? "panel-resize-handle dragging" : "panel-resize-handle"}
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      aria-valuemin={min}
      aria-valuemax={max}
      aria-valuenow={value}
      tabIndex={0}
      title="Drag to resize. Double-click to reset."
      onPointerDown={(event) => {
        if (event.button !== 0) return;
        dragRef.current = {
          pointerId: event.pointerId,
          startX: event.clientX,
          startW: value,
        };
        setDragging(true);
        document.body.classList.add("panel-resizing");
        try {
          event.currentTarget.setPointerCapture(event.pointerId);
        } catch {
          // Capture is a nicety; window movement still tracks via
          // the captured target in practice.
        }
        event.preventDefault();
      }}
      onPointerMove={(event) => {
        const drag = dragRef.current;
        if (!drag || drag.pointerId !== event.pointerId) return;
        onChange(
          clampPanelWidth(
            drag.startW + direction * (event.clientX - drag.startX),
            min,
            max,
          ),
        );
      }}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onDoubleClick={() => onChange(defaultWidth)}
      onKeyDown={(event) => {
        if (event.key === "ArrowRight" || event.key === "ArrowLeft") {
          const step = event.key === "ArrowRight" ? KEYBOARD_STEP : -KEYBOARD_STEP;
          onChange(clampPanelWidth(value + direction * step, min, max));
          event.preventDefault();
        } else if (event.key === "Home") {
          onChange(min);
          event.preventDefault();
        } else if (event.key === "End") {
          onChange(max);
          event.preventDefault();
        }
      }}
    />
  );
}
