/** App-shown connection/failure banner (design-system
 * ConnectionBanner): a tone word plus the plain message, and the
 * next action when there is one. Colour is never the only signal:
 * every banner has a title in words. */

export type BannerTone = "warning" | "danger" | "info";

interface Props {
  tone: BannerTone;
  title: string;
  message?: string;
  actionLabel?: string;
  onAction?: () => void;
}

export default function ConnectionBanner({
  tone,
  title,
  message,
  actionLabel,
  onAction,
}: Props) {
  return (
    <div className="connection-banner" role={tone === "danger" ? "alert" : "status"}>
      <div className="connection-banner-text">
        <span className={`connection-banner-title tone-${tone}`}>{title}</span>
        {message ? <span className="connection-banner-message">{message}</span> : null}
      </div>
      {actionLabel && onAction ? (
        <button
          type="button"
          className={tone === "danger" ? "btn btn-primary" : "btn"}
          onClick={onAction}
        >
          {actionLabel}
        </button>
      ) : null}
    </div>
  );
}
