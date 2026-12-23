// Another page took over this one's window: a standby screen until the human picks a window. Its
// terminals run on in the daemon and stream to that page, not here.
import { useEffect, useRef, useState } from "preact/hooks";
import * as A from "../actions.ts";
import { windowLabel } from "../model.ts";
import { connStatus } from "../rpc.ts";
import { displaced, windowById } from "../state.ts";

export function Displaced() {
  const ref = useRef<HTMLDivElement>(null);
  const [busy, setBusy] = useState(false);
  // The terminal that had focus is gone; the dialog takes it, never a button, so a key typed for
  // that terminal can't take the window back.
  useEffect(() => ref.current?.focus(), []);
  const lost = displaced.value!;
  const now = windowById.value.get(lost.id);
  const label = windowLabel(now ?? lost);
  const offline = connStatus.value === "reconnecting";
  const pick = (go: () => Promise<void>) => {
    setBusy(true);
    go().finally(() => setBusy(false));
  };
  return (
    <div class="splash">
      <div
        ref={ref}
        class="welcome-card displaced"
        role="alertdialog"
        aria-labelledby="displaced-title"
        aria-describedby="displaced-text"
        tabIndex={-1}
      >
        <h1 id="displaced-title">{now?.open ? `${label} is open elsewhere` : `${label} was closed elsewhere`}</h1>
        <p id="displaced-text">
          {now?.open
            ? "You switched to it in another Muster window. Its terminals and agents keep running."
            : "The other Muster window let it go. Terminals and agents keep running."}
        </p>
        <p class="muted" role="status">{offline && "Can't reach Muster. Retrying…"}</p>
        <div class="splash-actions">
          <button type="button" class="btn" disabled={busy || offline} onClick={() => pick(A.openAnotherWindow)}>
            Open another window
          </button>
          <button type="button" class="btn btn-primary" disabled={busy || offline} onClick={() => pick(A.takeBackWindow)}>
            Take back {label}
          </button>
        </div>
      </div>
    </div>
  );
}
