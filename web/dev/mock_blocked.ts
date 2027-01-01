// Dev-only: the mock daemon's ledger of blocked work (docs/PROTOCOL.md "Blocked work"), in memory, with
// samples of every kind and state the Blocked log shows. `mock.blocked_add` records one more
// ({kind?, tool?, target?, reason?, ...}) and `mock.blocked_settle` marks row `id` as got through, both
// as the daemon would. `mock.blocked_before_hello` records one ({...} as above) during the next `hello`,
// after the count for its reply was read: its event comes first, as the daemon sends events. Every agent, folder, repo and reason is invented: this repo is public.
import type { BlockedEvent, BlockedKind } from "../src/types.ts";

export interface BlockedDeps {
  now: () => number;
  broadcast: (event: string, data: unknown) => void;
}

const MIN = 60_000, HOUR = 60 * MIN, DAY = 24 * HOUR;
type Sample = Partial<Omit<BlockedEvent, "details">> & { details?: Partial<BlockedEvent["details"]> };

/** Oldest first, with how long before the mock's start each one was stopped. */
const SAMPLES: [ago: number, row: Sample][] = [
  [3 * DAY, {
    kind: "card_bounced", agent_name: "relay", tool: "post_card", target: "A12", source: "card-writer",
    reason: "MISSING: Which account should the reader open?", resolved_at: 3 * DAY - 9 * MIN,
  }],
  [26 * HOUR, {
    kind: "guard_denied", agent_name: "scout", tool: "Bash", source: "claude-guard",
    reason: "Deploy scripts run from the release channel only.", dismissed_at: 25 * HOUR,
  }],
  [21 * HOUR, {
    kind: "mcp_refused", agent_name: "scout", tool: "send_message", target: "session 14", source: "muster",
    reason: "Session 14 already has enough messages waiting. Try again once it has read them.", resolved_at: 20 * HOUR,
  }],
  [5 * HOUR, {
    kind: "guard_denied", agent_name: null, session_id: null, tool: "post_question", source: "card-guard-jsonl",
    reason: "Give one concrete example of what changes for the reader.",
    details: { dir: "/srv/projects/demo-shop", card: "Which greeting goes into the welcome mail?" },
  }],
  [3 * HOUR, {
    kind: "card_bounced", agent_name: "relay", tool: "post_question", target: "Q7", source: "card-writer",
    reason: "MISSING: How many people see the old page each day?\nMISSING: What happens if nobody answers?",
  }],
  [100 * MIN, {
    kind: "guard_denied", agent_id: null, agent_name: "session 14", session_id: 14, tool: "Bash", source: "codex-guard", repeats: 3,
    reason: "Refused: this command writes outside the worktree. " +
      "/srv/projects/demo/build/artifacts/2026-02-11/report-with-a-long-generated-name-3f9c2a71d0b84e55a6c1.json",
  }],
  [42 * MIN, {
    kind: "card_bounced", agent_name: "scout", tool: "post_pr", target: "acme/demo#128", source: "card-writer",
    reason: "MISSING: Who notices this change, and where?", details: { label: "P4" },
  }],
  [18 * MIN, {
    kind: "mcp_refused", agent_name: "relay", tool: "tell_agent", target: "scout", source: "muster",
    reason: "Not sent: agent message chain too deep: this would be hop 25 and the maximum is 24 for origin=human.",
    details: { hop: { origin: "human", hop: 25 } },
  }],
  [4 * MIN, {
    kind: "guard_denied", agent_name: "scout", tool: "post_pr", target: "acme/demo#131", source: "mcp-card-guard",
    reason: "Say what changed for the people who use the page, before how it was built.",
  }],
];
const AGENTS: Record<string, { agent_id: number; session_id: number }> = {
  scout: { agent_id: 901, session_id: 11 },
  relay: { agent_id: 902, session_id: 12 },
};

export function blockedMock({ now, broadcast }: BlockedDeps) {
  const rows: BlockedEvent[] = [];
  const open = (e: BlockedEvent) => e.resolved_at === null && e.dismissed_at === null;
  const openCount = () => rows.filter(open).length;
  const changed = () => broadcast("blocked_changed", { open_count: openCount() });
  const add = (at: number, { details, ...row }: Sample) => {
    const name = row.agent_name === undefined ? "scout" : row.agent_name;
    const e: BlockedEvent = {
      id: rows.length + 1, created_at: at, kind: "guard_denied", agent_name: name,
      ...(AGENTS[name ?? ""] ?? { agent_id: null, session_id: null }),
      tool: "Bash", target: null, reason: "Refused.", source: "mock", repeats: 0, resolved_at: null, dismissed_at: null, ...row,
      details: { dir: null, card: null, label: null, hop: null, ...details },
    };
    rows.push(e);
    return e;
  };
  let beforeHello: Sample | null = null;
  /** The count for a `hello`. */
  const helloCount = () => {
    const count = openCount(), late = beforeHello;
    beforeHello = null;
    if (late) {
      add(now(), late);
      changed();
    }
    return count;
  };
  const start = now();
  for (const [ago, row] of SAMPLES) {
    const at = (before: number | null | undefined) => before == null ? null : start - before;
    add(start - ago, { ...row, resolved_at: at(row.resolved_at), dismissed_at: at(row.dismissed_at) });
  }

  // deno-lint-ignore no-explicit-any
  const handle = (method: string, p: any) => {
    switch (method) {
      case "blocked.list": {
        const kinds: BlockedKind[] = ["guard_denied", "card_bounced", "mcp_refused"];
        if (p.kind != null && !kinds.includes(p.kind)) throw new Error("invalid params: unknown kind");
        const events = rows.filter((e) => (p.kind == null || e.kind === p.kind) && (!p.open_only || open(e)));
        return {
          events: events.sort((a, b) => b.created_at - a.created_at || b.id - a.id).slice(0, Math.max(1, Math.min(500, p.limit ?? 200))),
          open_count: openCount(),
        };
      }
      case "blocked.dismiss": {
        if ((p.id === undefined) === (p.ids === undefined)) throw new Error("blocked.dismiss takes either id or ids");
        const ids: number[] = p.ids ?? [p.id];
        if (ids.length < 1 || ids.length > 500) throw new Error("name 1 to 500 items to dismiss");
        const gone = rows.filter((e) => ids.includes(e.id) && open(e));
        for (const e of gone) e.dismissed_at = now();
        if (gone.length) changed();
        return { dismissed: gone.length, open_count: openCount() };
      }
      case "mock.blocked_add": {
        const e = add(now(), p);
        changed();
        return e;
      }
      case "mock.blocked_before_hello":
        beforeHello = p;
        return {};
      case "mock.blocked_settle": {
        const e = rows.find((e) => e.id === p.id);
        if (!e || !open(e)) return { settled: 0 };
        e.resolved_at = now();
        changed();
        return { settled: 1 };
      }
      default:
        throw new Error(`unknown method ${method}`);
    }
  };
  return { handle, helloCount };
}
