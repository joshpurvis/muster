import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { SessionInfo } from "../types.ts";
import { load, save } from "../util.ts";
import { rpc } from "../rpc.ts";
import { act, canInteract, errorText, notify, ready } from "./store.ts";
import { asleepNote, sessionAsleep } from "./logic.ts";
import { Approval, Icon } from "./ui.tsx";

const KEYS = [
  ["Esc", "\x1b"],
  ["Shift Tab", "\x1b[Z"],
  ["Tab", "\t"],
  ["↑", "\x1b[A"],
  ["↓", "\x1b[B"],
  ["←", "\x1b[D"],
  ["→", "\x1b[C"],
  ["Enter", "\r"],
  ["Ctrl C", "\x03"],
  ["1", "1"],
  ["2", "2"],
  ["3", "3"],
  ["⌫", "\x7f"],
];

export function Composer(
  { session: s, onHeight }: { session: SessionInfo; onHeight: (height: number) => void },
) {
  const [draft, setDraft] = useState(() => load<string>(`m.draft.${s.id}`, ""));
  const [collapsed, setCollapsed] = useState(false);
  const [options, setOptions] = useState(false);
  const [sending, setSending] = useState(false);
  const [queue, setQueue] = useState<{ queued: string[]; uncertain: string | null; paused: boolean } | null>(
    null,
  );
  const card = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const timer = useRef(0);
  const held = useRef(false);
  // Typing paused after an input interruption, until the user has checked the terminal.
  const paused = !!s.input_interrupted && s.state !== "exited";
  // An asleep agent (src/sleep.rs): a message wakes it, so only sending stays on; its keys and
  // Stop have no run to reach.
  const asleep = sessionAsleep(s);
  const reason = !ready.value
    ? "Disconnected — reconnecting…"
    : s.state === "exited" && !asleep
    ? "Session exited"
    : !canInteract.value
    ? "This device has view access only"
    : paused
    ? "Typing is paused until you continue"
    : "";
  const disabled = !!reason;
  const keysOff = disabled || asleep;
  useLayoutEffect(() => {
    const ro = new ResizeObserver(() => onHeight(card.current?.getBoundingClientRect().height ?? 0));
    if (card.current) ro.observe(card.current);
    return () => ro.disconnect();
  }, [onHeight]);
  useLayoutEffect(() => {
    const el = input.current;
    if (!el) return;
    const grow = () => {
      el.style.height = "auto";
      el.style.height = `${el.scrollHeight + 2}px`;
    };
    grow();
    // Reflow an existing draft after rotating with the keyboard open.
    addEventListener("resize", grow);
    return () => removeEventListener("resize", grow);
  }, [draft, collapsed]);
  useEffect(() => () => clearTimeout(timer.current), []);
  const send = async (mode?: "interrupt") => {
    if (disabled || sending || !draft.trim()) return;
    const text = draft;
    setSending(true);
    setOptions(false);
    try {
      const result = await act<{ delivered: boolean; queued: number }>(s, "session.send", { text, mode });
      setDraft((current) => {
        const next = current === text ? "" : current;
        save(`m.draft.${s.id}`, next);
        return next;
      });
      notify(result.delivered ? "Sent" : `Queued (${result.queued})`);
    } catch (e) {
      notify(errorText(e));
    } finally {
      setSending(false);
    }
  };
  const key = (data: string) =>
    act(s, "session.input", { data, keys: true }).catch((e) => notify(errorText(e)));
  return (
    <div class={`composer-wrap ${collapsed ? "collapsed" : ""}`} ref={card}>
      {collapsed
        ? (
          <button
            type="button"
            class="compose-expand primary"
            aria-label="Expand composer"
            onClick={() => {
              setCollapsed(false);
              requestAnimationFrame(() => input.current?.focus());
            }}
          >
            <Icon name="compose" />
          </button>
        )
        : (
          <section class="composer" aria-label="Message composer">
            {s.queued > 0 && !queue && (
              <button
                type="button"
                disabled={!ready.value}
                onClick={async () => {
                  try {
                    setQueue(await rpc.call("session.queue", { id: s.id }));
                  } catch (error) {
                    notify(errorText(error));
                  }
                }}
                class="review-queue"
              >
                Review queue ({s.queued})
              </button>
            )}
            {queue && (
              <div class="approval-prompt queue-review">
                {queue.queued.map((text, i) => (
                  <p key={i}>{i + 1}. {text.slice(0, 300)}{text.length > 300 && "…"}</p>
                ))}
                {queue.uncertain && (
                  <p>Interrupted, may have been typed only partly: {queue.uncertain.slice(0, 300)}</p>
                )}
                {queue.uncertain && (
                  <p class="queue-guidance queue-check">
                    Check the terminal before sending this prompt again.
                  </p>
                )}
                <p class="queue-guidance">
                  {queue.queued.length} {queue.queued.length === 1 ? "prompt" : "prompts"} waiting.{" "}
                  {queue.paused && "Resume sends them and forgets only the interrupted one. "}
                  Clear queue discards every queue record. Typed text and commands already run stay either
                  way.
                </p>
                <div class="approval-actions">
                  {queue.paused && (
                    <button
                      type="button"
                      disabled={disabled}
                      onClick={async () => {
                        try {
                          await rpc.call("session.resume_queue", { id: s.id });
                          setQueue(null);
                          notify("Queue resumed");
                        } catch (error) {
                          notify(errorText(error));
                        }
                      }}
                    >
                      Resume queue
                    </button>
                  )}
                  <button
                    type="button"
                    disabled={disabled}
                    onClick={async () => {
                      try {
                        await rpc.call("session.clear_queue", { id: s.id });
                        setQueue(null);
                        notify("Queue cleared");
                      } catch (error) {
                        notify(errorText(error));
                      }
                    }}
                  >
                    Clear queue
                  </button>
                  <button type="button" onClick={() => setQueue(null)}>Close</button>
                </div>
              </div>
            )}
            {paused && (
              <div class="approval-prompt queue-review" role="alert">
                <p class="queue-guidance queue-check">
                  Typing is paused: some input may not have reached this terminal. Check the screen before you
                  continue.
                </p>
                <div class="approval-actions">
                  <button
                    type="button"
                    disabled={!ready.value || !canInteract.value}
                    onClick={async () => {
                      try {
                        await rpc.call("session.continue_input", { id: s.id });
                        notify("Typing resumed");
                      } catch (error) {
                        notify(errorText(error));
                      }
                    }}
                  >
                    Continue typing
                  </button>
                </div>
              </div>
            )}
            {(s.state === "needs_approval" || s.state === "asking_question") && (
              <div class="approval-prompt">
                <p>{s.state_detail || "The agent is waiting for you."}</p>
                {s.state === "needs_approval"
                  ? <Approval session={s} />
                  : <small>Open Keys, choose 1, 2 or 3, then Enter.</small>}
              </div>
            )}
            {options && (
              <div class="terminal-tools" id="terminal-tools">
                {!asleep && (
                  <div class="key-chips" role="group" aria-label="Terminal keys">
                    {KEYS.map(([label, data]) => (
                      <button
                        type="button"
                        key={label}
                        disabled={keysOff}
                        onPointerDown={(e) => e.preventDefault()}
                        onClick={() => key(data)}
                      >
                        {label}
                      </button>
                    ))}
                    <button
                      type="button"
                      class="stop"
                      disabled={keysOff}
                      onPointerDown={(e) => e.preventDefault()}
                      onClick={() => act(s, "session.interrupt").catch((e) => notify(errorText(e)))}
                    >
                      Stop
                    </button>
                  </div>
                )}
                <div class="tool-actions">
                  <button
                    type="button"
                    onClick={() => {
                      input.current?.blur();
                      setOptions(false);
                      setCollapsed(true);
                    }}
                  >
                    Hide composer
                  </button>
                  {!asleep && (
                    <button
                      type="button"
                      class="interrupt-send"
                      disabled={keysOff || sending || !draft.trim()}
                      onPointerDown={(e) => e.preventDefault()}
                      onClick={() => send("interrupt")}
                    >
                      Interrupt &amp; send
                    </button>
                  )}
                </div>
              </div>
            )}
            <div class="input-row">
              <button
                type="button"
                class="tools-toggle"
                aria-label="Terminal keys"
                aria-expanded={options}
                aria-controls={options ? "terminal-tools" : undefined}
                onPointerDown={(e) => e.preventDefault()}
                onClick={() => setOptions(!options)}
              >
                {options ? "Done" : asleep ? "Tools" : "Keys"}
              </button>
              <textarea
                ref={input}
                value={draft}
                rows={1}
                placeholder={s.kind === "shell" ? "Command…" : `Message ${s.name}…`}
                aria-label={s.kind === "shell" ? "Command" : `Message ${s.name}`}
                readOnly={s.state === "exited" && !asleep}
                autoCapitalize={s.kind === "shell" ? "off" : "sentences"}
                autoCorrect={s.kind === "shell" ? "off" : "on"}
                spellcheck={s.kind !== "shell"}
                onInput={(e) => {
                  setDraft(e.currentTarget.value);
                  save(`m.draft.${s.id}`, e.currentTarget.value);
                }}
              />
              <button
                type="button"
                class="send-button primary"
                aria-label="Send message"
                disabled={disabled || sending || !draft.trim()}
                onPointerDown={(e) => {
                  e.preventDefault();
                  held.current = false;
                  timer.current = setTimeout(() => {
                    held.current = true;
                    setOptions(true);
                  }, 500);
                }}
                onPointerUp={() => clearTimeout(timer.current)}
                onPointerCancel={() => clearTimeout(timer.current)}
                onPointerLeave={() => clearTimeout(timer.current)}
                onClick={() => {
                  if (!held.current) send();
                }}
              >
                <Icon name="send" />
              </button>
            </div>
            {reason
              ? <p class="composer-disabled">{reason}</p>
              : asleep && <p class="composer-asleep" role="note">{asleepNote(s, Date.now())}</p>}
          </section>
        )}
    </div>
  );
}
