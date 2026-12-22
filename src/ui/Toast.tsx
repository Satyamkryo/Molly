/**
 * The one visible place for short status and error sentences that
 * are not part of the conversation (export results, a chat that
 * could not open, a folder that would not open). Until now these
 * only reached the screen-reader live region, so a failed click
 * looked like nothing happened. It is also the live region itself:
 * the text is rendered once, so it is announced once. The caller
 * clears it after a few seconds.
 */
export default function Toast({ text }: { text: string | null }) {
  if (!text) return null;
  return (
    <div className="toast" role="status">
      {text}
    </div>
  );
}
