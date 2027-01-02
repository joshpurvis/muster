// The PRs to merge tab's pure part (docs/UI.md "PRs to merge"): what state each card is in, the
// order of the list, the four rules and the words on the page, with no signals, RPC or DOM, so
// tests import it alone. prs.ts re-exports it.

import type { Pr, PrMark, PrSize } from "./types.ts";

/** Seconds between the click on Merge and `pr.merge` (Cancel takes Merge's place meanwhile). */
export const COUNTDOWN_S = 5;
/** Merge ignores clicks this long after its card appears or changes, a Cancel, or a reorder. */
export const CLICK_GUARD_MS = 600;
/** GitHub is read again this often while the tab is shown. */
export const REFRESH_EVERY_MS = 120_000;
/** Merged and closed cards keep the tab in the strip this long. */
export const RECENT_MS = 24 * 3600_000;

/** Where a card stands, as the tab shows it. */
export function resultIssues(p: Pr) {
  return (p.outbox ?? []).filter(n => n.kind !== "stale" &&
    (n.delivery.status === "refused" || n.delivery.status === "undelivered"));
}

export function resultNotDelivered(p: Pr): boolean {
  return resultIssues(p).some(n => n.delivery.retry_at == null);
}

export function prBadgeCount(ps: Iterable<Pr>): number {
  let count = 0;
  for (const p of ps) {
    // One that merges by itself when its checks complete asks nothing of the human.
    if (cardState(p) === "armed") continue;
    if (p.status === "waiting" || p.status === "merging" || p.status === "stale" || resultNotDelivered(p)) count++;
  }
  return count;
}

export type CardState =
  | "ready" // every rule passes: Merge is on
  | "reading" // not read from GitHub yet
  | "running" // a check is still running
  | "armed" // the human clicked "Merge when checks complete": Muster merges it once they pass
  | "blocked" // a rule fails (a failed check, a conflict, a draft)
  | "stale" // new commits since it was posted
  | "refused" // the human's last Merge didn't merge
  | "merging"
  | "merged"
  | "closed" // closed on GitHub, or merged there by something else
  | "gone"; // withdrawn, or changes asked

export function cardState(p: Pr): CardState {
  switch (p.status) {
    case "merged": return "merged";
    case "merging": return "merging";
    case "stale": return "stale";
    case "closed": return "closed";
    case "rejected": case "writing": case "withdrawn": case "changes_asked": return "gone";
  }
  if (p.merge_when_ready) return "armed";
  if (p.refused) return "refused";
  if (!p.verdict) return "reading";
  if (p.verdict.ok) return "ready";
  return p.verdict.state !== "fail" && p.verdict.commit === "pass" && p.verdict.base !== "fail" && p.verdict.checks === "wait"
    ? "running" : "blocked";
}

/** Merge is on: the card waits, its last read passes every rule, and no refusal stands. */
export function canMerge(p: Pr): boolean {
  return cardState(p) === "ready";
}

/** "Merge when checks complete" is on: only its running checks keep the card from merging. */
export function canArmMerge(p: Pr): boolean {
  return cardState(p) === "running";
}

/** How far a card's checks are: "1 of 2 checks passed · 1 running", or "2 of 2 checks passed ·
 * looking once more" before Muster merges it. One that GitHub no longer lists hasn't passed. */
export function checksText(p: Pr): string {
  if (p.read_error) return "Couldn't read GitHub, trying again";
  const c = p.github?.checks;
  if (!c?.total) return "Reading GitHub…";
  if (p.merge_when_ready?.passed?.missing) return "A check is missing · looking once more";
  return `${c.passed} of ${c.total} ${c.total === 1 ? "check" : "checks"} passed${
    c.running ? ` · ${c.running} running` : p.merge_when_ready?.passed ? " · looking once more" : ""}`;
}

export const shortSha = (sha: string | undefined) => (sha ?? "").slice(0, 7);
export const target = (p: Pr) => `${p.repo} #${p.number}`;
export const repoName = (p: Pr) => p.repo.split("/")[1] ?? p.repo;
export const baseName = (p: Pr) => p.github?.base || "the base branch";
/** The card's own title, else GitHub's, else the repo and number until the first read. */
export const titleOf = (p: Pr) => p.title || p.github?.title || target(p);

/** GitHub's title, for Details, when the card's own title stands in its place. */
export const githubTitle = (p: Pr) =>
  p.title && p.github?.title && p.github.title !== p.title ? p.github.title : undefined;

export type Group = "ready" | "cant" | "later";
export const GROUPS: [Group, string][] = [["ready", "Ready to merge"], ["cant", "Can't merge yet"], ["later", "Not now"]];

export function groupOf(p: Pr): Group {
  if (p.later != null) return "later";
  const s = cardState(p);
  return s === "ready" || s === "merging" || s === "merged" ? "ready" : "cant";
}

const GROUP_ORDER: Record<Group, number> = { ready: 0, cant: 1, later: 2 };

/** The cards waiting for the human (waiting, merging, stale): ready first, then can't merge yet,
 * then set aside; oldest first in each. `kept`: cards merged from this window since the tab was
 * shown, which keep their places (marked merged), so nothing shifts under the pointer. */
export function sortWaiting(ps: Iterable<Pr>, kept?: ReadonlySet<number>): Pr[] {
  return [...ps].filter((p) => p.status === "waiting" || p.status === "merging" || p.status === "stale"
    || (p.status !== "merged" && resultIssues(p).length > 0) || (p.status === "merged" && kept?.has(p.id)))
    .sort((a, b) => GROUP_ORDER[groupOf(a)] - GROUP_ORDER[groupOf(b)] || a.created_at - b.created_at || a.id - b.id);
}

/** Merged from here, newest first. */
export function sortMerged(ps: Iterable<Pr>): Pr[] {
  const at = (p: Pr) => p.merge?.done_at ?? p.updated_at;
  return [...ps].filter((p) => p.status === "merged").sort((a, b) => at(b) - at(a) || b.id - a.id);
}

/** The tab belongs in the strip: something waits, or something merged or closed lately. */
export function worthShowing(ps: Iterable<Pr>, now: number): boolean {
  for (const p of ps) {
    if (resultIssues(p).length) return true;
    if (p.status === "waiting" || p.status === "merging" || p.status === "stale") return true;
    if ((p.status === "merged" || p.status === "closed") && now - p.updated_at < RECENT_MS) return true;
  }
  return false;
}

/** The pill's dot: green ready with checks, a ring for no checks or set aside, blue running, amber
 * new commits, red refused or failed. */
export function dotClass(p: Pr): "" | "none" | "run" | "warn" | "bad" {
  const s = cardState(p);
  if (s === "merged") return "";
  if (p.later != null && s !== "stale" && s !== "refused" && s !== "blocked") return "none";
  switch (s) {
    case "ready": return p.github && p.github.checks.total === 0 ? "none" : "";
    case "running": case "armed": case "merging": return "run";
    case "stale": return "warn";
    case "refused": case "blocked": return "bad";
    default: return "none";
  }
}

/** The short tag in the "All" list. */
export function tagText(p: Pr): { text: string; tone: "" | "ok" | "warn" | "bad" } {
  const s = cardState(p);
  switch (s) {
    case "merged": return { text: "merged ✓", tone: "ok" };
    case "ready": return { text: p.github && p.github.checks.total === 0 ? "no checks" : "checks passed", tone: "" };
    case "reading": return { text: "reading GitHub", tone: "" };
    case "running": return { text: "checks running", tone: "" };
    case "armed": return { text: "merges after checks", tone: "" };
    case "merging": return { text: "merging", tone: "" };
    case "stale": return { text: "new commits", tone: "warn" };
    case "closed": return { text: "closed", tone: "" };
    case "gone": return { text: "left the list", tone: "" };
    case "refused": case "blocked": {
      const v = p.verdict;
      const why = v?.state === "fail" ? (p.github?.draft ? "draft" : "closed")
        : v?.base === "fail" ? "conflict" : v?.checks === "fail" ? "check failed" : "not merged";
      return { text: why, tone: "bad" };
    }
  }
}

export interface Rule {
  mark: PrMark;
  text: string;
  /** A commit id in it, shown in monospace after `text`. */
  sha?: string;
}

/** The four rules, always these four, in this order (null before the first read). */
export function rules(p: Pr): Rule[] | null {
  const r = p.github, v = p.verdict;
  if (!r || !v) return null;
  const state: Rule = v.state === "pass" ? { mark: "pass", text: "Open, and not a draft" }
    : {
      mark: "fail",
      text: r.incomplete ? "GitHub's reply lacked something Muster checks" : r.state === "MERGED" ? "Already merged"
        : r.state === "CLOSED" ? "Closed on GitHub" : r.draft ? "Still a draft" : r.auto_merge ? "Auto-merge is on for it on GitHub"
        : `GitHub says ${r.state || "nothing"}`,
    };
  const commit: Rule = v.commit === "pass" ? { mark: "pass", text: `The commit ${p.poster.label} posted,`, sha: shortSha(p.head_sha) }
    : { mark: "warn", text: "New commits since posting, now", sha: shortSha(r.head_sha) || "unknown" };
  const base: Rule = v.base === "pass" ? { mark: "pass", text: `Fits onto ${baseName(p)} without conflicts` }
    : v.base === "fail" ? { mark: "fail", text: `Conflicts with ${baseName(p)}` }
    : { mark: "wait", text: `GitHub is still working out whether it fits onto ${baseName(p)}` };
  const c = r.checks;
  const checks: Rule = v.checks === "none" ? { mark: "none", text: "GitHub runs no checks here" }
    : v.checks === "pass" ? { mark: "pass", text: `Checks: ${c.passed} of ${c.total} passed` }
    : v.checks === "wait" ? { mark: "wait", text: `Checks: ${c.passed} of ${c.total} passed, ${c.running} still running` }
    : { mark: "fail", text: `Checks: ${c.failed} of ${c.total} failed${c.failing?.length ? ` (${c.failing.join(", ")})` : ""}` };
  return [state, commit, base, checks];
}

/** Why Merge is off, after "Merge is off: " (null: it is on, or the card is done). */
export function offReason(p: Pr): string | null {
  switch (cardState(p)) {
    case "ready": case "merged": case "closed": case "gone": return null;
    case "reading": return "Muster hasn't read it from GitHub yet";
    case "armed": return "it merges when its checks complete";
    case "merging": return "it is being merged";
    case "stale": return "new commits since it was posted";
    case "running": return "a check is still running";
    case "refused":
      return p.refused!.unknown
        ? "Muster doesn't know yet whether the last try merged; Check again"
        : `the last try didn't merge (${p.refused!.reason}); Check again once it is fixed`;
    case "blocked": return p.verdict?.reason ?? "a rule fails";
  }
}

export interface Banner {
  tone: "stale" | "refused" | "wait" | "stopped" | "closed";
  head: string;
  body: string;
}

/** Why "Merge when checks complete" stopped, on a card that waits for the human again (null: it
 * didn't, or another state says more). */
export function stoppedText(p: Pr, clock: (at: number) => string): { head: string; when: string } | null {
  const a = p.auto_merge_stopped;
  const s = cardState(p);
  if (!a || (p.status !== "waiting" && p.status !== "stale") || s === "armed" || s === "refused") return null;
  return { head: `Auto-merge stopped: ${a.reason}`, when: clock(a.at) };
}

/** The banner under the title, when the card's state has one. */
export function banner(p: Pr, clock: (at: number) => string): Banner | null {
  const who = p.poster.label;
  const stopped = stoppedText(p, clock);
  if (stopped) {
    const next = {
      stale: `Merge is off until ${who} posts it again.${p.stale_told ? ` Muster told ${who}.` : ""}`,
      ready: "Every rule passes now, so you can merge it.",
      running: "Its checks are running again, so you can set it again below.",
    }[cardState(p) as string] ?? "The rule that fails is marked below.";
    return {
      tone: "stopped", head: stopped.head,
      body: `You clicked “Merge when checks complete” at ${clock(p.auto_merge_stopped!.armed_at)}; it stopped at ${stopped.when}, before merging. ${next}`,
    };
  }
  switch (cardState(p)) {
    case "stale":
      return {
        tone: "stale", head: "Changed since it was posted: new commits",
        body: `${who} pushed commits after posting this card, so the pictures and words below describe an older version. ` +
          `Merge is off. ${p.stale_told ? `Muster told ${who} to post it again with new pictures.` : ""}`.trim(),
      };
    case "refused": {
      const f = p.refused!;
      const said = f.github_said ? ` GitHub said: “${firstLine(f.github_said)}”` : "";
      const told = f.not_told ? `${who} wasn't told (Muster restarted).` : `${toldText(p, "refused")}.`;
      return f.unknown
        ? {
          tone: "refused", head: `Not known yet: ${f.reason}`,
          body: `${clickText(p, clock)}. Muster asked GitHub to merge it but couldn't confirm the ` +
            `result, so it may still merge.${said} Check again shows whether it did. ${told}`,
        }
        : {
          tone: "refused", head: `Not merged: ${f.reason}`,
          body: `${clickText(p, clock)}.${said} Nothing was merged. ${told}`,
        };
    }
    case "running":
      return {
        tone: "wait", head: "Can't merge yet: a check is still running",
        body: "“Merge when checks complete” merges it for you once every check has passed. Muster looks again every 2 minutes while this tab is open.",
      };
    case "armed":
      return {
        tone: "wait", head: "Will merge when its checks complete",
        body: `You clicked at ${clock(p.merge_when_ready!.at)}. You can move on: if a check fails or the pull request changes, Muster stops and brings this card back.`,
      };
    case "blocked":
      return { tone: "refused", head: `Can't merge: ${p.verdict?.reason ?? "a rule fails"}`, body: "The rule that fails is marked below. Nothing was merged." };
    case "closed":
      return { tone: "closed", head: "Closed", body: `This pull request was ${p.closed?.reason ?? "closed on GitHub"}. Nothing was merged from here.` };
    default:
      return null;
  }
}

/** The click behind the card's last merge, and when Muster acted on it if it waited for checks. */
function clickText(p: Pr, clock: (at: number) => string): string {
  const at = clock(p.merge?.at ?? p.refused!.at);
  return p.merge?.armed_at == null ? `You clicked Merge at ${at}`
    : `You clicked “Merge when checks complete” at ${clock(p.merge.armed_at)}, and its checks passed at ${at}`;
}

/** A toast about a card: `show` offers Show, which opens it. */
export interface CardToast { level: "success" | "warn" | "error"; text: string; show: boolean }

/** What came of a card this window saw set to merge when its checks complete, for a toast: undefined
 * while it is still on its way, null when the human ended it (Cancel, Ask for changes, Reject) or it
 * was posted again. `armedAt`, `post`: what was set. With `unsure`, it hasn't ended: GitHub was asked
 * to merge it (the time of that refusal), and a later read still tells whether it did. */
export function autoMergeEnd(p: Pr, armedAt: number, post: number): CardToast & { unsure?: number } | null | undefined {
  if (p.post !== post) return null;
  const mine = p.merge?.armed_at === armedAt;
  const stopped = (reason: string, level: "warn" | "error" = "warn", show = true) =>
    ({ level, text: `Auto-merge stopped on ${target(p)}: ${reason}`, show });
  if (p.status === "merging" && mine) return undefined;
  if (p.status === "merged" && mine) return { level: "success", text: `Merged ${target(p)} after checks passed`, show: false };
  if (p.status === "closed") return stopped(p.closed?.reason ?? "closed on GitHub");
  if (p.status === "withdrawn") return stopped(`${p.poster.label} withdrew it`, "warn", false);
  if (p.status !== "waiting" && p.status !== "stale") return null;
  if (p.merge_when_ready) return undefined;
  // (`sent_at` goes once GitHub is known not to have merged it.)
  if (mine && p.merge!.sent_at != null) {
    return p.refused?.unknown
      ? { level: "warn", text: `Muster asked GitHub to merge ${target(p)} but couldn't confirm it. Check again shows whether it merged`,
        show: true, unsure: p.refused.at }
      : undefined;
  }
  if (p.refused && mine) return stopped(p.refused.reason, "error");
  return p.auto_merge_stopped?.armed_at === armedAt ? stopped(p.auto_merge_stopped.reason) : null;
}

/** A click on "Merge when checks complete" (`set`) or on its Cancel whose answer was lost on the way:
 * the post and commit it was for, and when the auto-merge that had stopped before it was set. */
export interface LostClick { kind: "set" | "cancel"; post: number; sha: string; stopped?: number }

/** What the card says about it until that is settled. */
export function lostClickText(was: LostClick): string {
  return `Muster's answer was lost, so ${was.kind === "set" ? "it may be set to merge" : "its auto-merge may still be on"}. Reconnecting shows which.`;
}

/** What card `p` shows came of that click, for a toast: undefined while it doesn't tell, null when
 * nothing needs saying. `loaded`: a list of the cards came after the click. */
export function lostClickEnd(p: Pr | undefined, was: LostClick, loaded: boolean): CardToast | null | undefined {
  if (!p) return loaded ? null : undefined;
  // Posted again, or no longer for the human: the card itself says more.
  if (p.post !== was.post || p.head_sha !== was.sha) return null;
  const open = p.status === "waiting" || p.status === "stale";
  const say = (level: CardToast["level"], text: string, show = true) => ({ level, text, show });
  const a = p.auto_merge_stopped;
  if (was.kind === "cancel") {
    // (How it ended by itself, `autoMergeEnd` says.)
    if (!open || (a && a.armed_at !== was.stopped)) return null;
    if (!p.merge_when_ready) return say("success", `Auto-merge of ${target(p)} is cancelled`, false);
    return loaded ? say("warn", `${target(p)} is still set to merge: Muster didn't get your Cancel`) : undefined;
  }
  if (open && p.merge_when_ready) return say("success", `${target(p)} is set: it merges when its checks complete`, false);
  if (open && a && a.armed_at !== was.stopped) return say("warn", `Auto-merge stopped on ${target(p)}: ${a.reason}`);
  if (p.merge?.armed_at != null && p.status === "merging") return undefined;
  if (p.merge?.armed_at != null && p.status === "merged") return say("success", `Merged ${target(p)} after checks passed`, false);
  if (!open) return null;
  return loaded ? say("warn", `${target(p)} isn't set to merge: Muster didn't get your click`) : undefined;
}

/** The first line of GitHub's words, without gh's suggestions of other flags. */
export function firstLine(said: string): string {
  return said.split("\n").map((l) => l.trim()).find((l) => l && !l.includes("--admin") && !l.includes("--auto")) ?? "";
}

/** Whether the poster got the card's latest message of `kind`: "builder-2 was told", "… is being
 * told", "Muster couldn't tell builder-2: <why>". */
export function toldText(p: Pr, kind: "merged" | "refused" | "changes_asked" | "stale"): string {
  const who = p.poster.label;
  const n = [...(p.outbox ?? [])].reverse().find((x) => x.kind === kind);
  if (!n) return `${who} was told`;
  switch (n.delivery.status) {
    case "pending": case "delivering": return `${who} is being told`;
    case "refused": case "undelivered":
      return `Muster couldn't tell ${who}${n.delivery.note ? `: ${n.delivery.note.replace(/^not delivered( to [^:]+)?: /, "")}` : ""}`;
    default: return `${who} was told`;
  }
}

/** Hyphens that never break a name ("builder-3") across lines. */
export const nb = (t: string) => t.replaceAll("-", "\u2011");

/** A pill's mark: a glyph and a word, never colour alone. */
export function pillMark(p: Pr): { glyph: string; cls: "" | "none" | "run" | "warn" | "bad"; status: string } {
  const cls = dotClass(p);
  const glyph = { "": "✓", none: "○", run: "…", warn: "!", bad: "✕" }[cls];
  return { glyph, cls, status: p.later != null && cardState(p) !== "merged" ? `not now, ${tagText(p).text}` : tagText(p).text };
}

/** Whether picture `i` is left out for being too tall to read: post_pr marked it (`too_tall`), or
 * `loaded` (what `pr.picture` sent, for a card stored before that rule) says so. */
export type LeftOut = (i: number) => boolean;
export const leftOutOf = (p: Pr, loaded?: LeftOut): LeftOut => (i) => !!p.pictures?.[i]?.too_tall || !!loaded?.(i);

/** The words in a left-out picture's place, under its Before or After label. `told`: post_pr left
 * it out and told the poster; otherwise the card was stored before that rule and nobody was told. */
export function leftOutText(caption: string, size: PrSize | undefined, poster: string, told: boolean): string {
  const px = size ? `${size.width} × ${size.height} px, ` : "";
  return told
    ? `Left out: “${caption}” is ${px}too tall to read here. ${poster} was told to post a crop of one screen instead.`
    : `Not shown: “${caption}” is ${px}too tall to read here. Ask ${poster} for a crop of one screen.`;
}

/** Before and after pictures in pairs, in posting order: the nth before beside the nth after (an
 * index into `p.pictures`, or null where one side has none). */
export function pairs(p: Pr): { before: number | null; after: number | null }[] {
  const list = p.pictures ?? [];
  const before = list.flatMap((x, i) => (x.side === "before" ? [i] : []));
  const after = list.flatMap((x, i) => (x.side === "after" ? [i] : []));
  return Array.from({ length: Math.max(before.length, after.length) }, (_, i) => ({ before: before[i] ?? null, after: after[i] ?? null }));
}

/** The large view's order: before 1, after 1, before 2, after 2… */
export function viewOrder(p: Pr, out: LeftOut = leftOutOf(p)): number[] {
  return pairs(p).flatMap((x) => [x.before, x.after].filter((i): i is number => i !== null && !out(i)));
}

/** The picture the large view steps to from picture `at` (`dir` 1 or -1, wrapping), skipping
 * left-out ones. `at` may be left out itself: an old card's picture that turned out too tall once
 * the large view had stepped onto it. */
export function stepPicture(p: Pr, at: number, dir: 1 | -1, out: LeftOut = leftOutOf(p)): number {
  const all = pairs(p).flatMap((x) => [x.before, x.after].filter((i): i is number => i !== null));
  const i = all.indexOf(at);
  if (i < 0) return at;
  for (let k = 1; k <= all.length; k++) {
    const next = all[(i + dir * k + all.length * k) % all.length];
    if (!out(next)) return next;
  }
  return at;
}

/** The other side of picture `at`'s pair (null: it stands alone, or the other side is left out). */
export function otherSide(p: Pr, at: number, out: LeftOut = leftOutOf(p)): number | null {
  const pair = pairs(p).find((x) => x.before === at || x.after === at);
  if (!pair) return null;
  const other = pair.before === at ? pair.after : pair.before;
  return other === null || out(other) ? null : other;
}

/** "pair 1 of 2". */
export function pairText(p: Pr, at: number): string {
  const all = pairs(p);
  const i = all.findIndex((x) => x.before === at || x.after === at);
  return `pair ${i + 1} of ${all.length}`;
}

/** "4 files · +86 −12" parts, or null before the first read. */
export function sizeOf(p: Pr): { files: string; add: string; del: string } | null {
  const r = p.github;
  if (!r) return null;
  return { files: `${r.files} ${r.files === 1 ? "file" : "files"}`, add: `+${r.additions}`, del: `−${r.deletions}` };
}

/** The next card ready to merge after `p` (for "Next waiting"). */
export function nextReady(list: Pr[], p: Pr): Pr | undefined {
  return list.find((x) => x.id !== p.id && canMerge(x) && x.later == null) ?? list.find((x) => x.id !== p.id && canMerge(x));
}

/** The exact command Muster runs for this card (shown in Details). */
export function mergeCommand(p: Pr): string {
  return `gh pr merge ${p.number} --repo ${p.repo} --merge --match-head-commit ${p.head_sha}`;
}

// ---------- new cards (docs/UI.md "PRs to merge", "A new card") ----------

/** One post of a card: posted again, the same card has a higher `post`. */
export interface PrPost {
  id: number;
  post: number;
}

/** The posts a window has met, so each is new once: a refresh, a Not now or a reload of the list
 * brings the same post again and is not new. */
export class PostBook {
  #known = new Map<number, number>();
  /** Records card `p`'s post; true when this book hadn't met it (a new card, or posted again). */
  note(p: Pr): boolean {
    const was = this.#known.get(p.id);
    if (was !== undefined && was >= p.post) return false;
    this.#known.set(p.id, p.post);
    return true;
  }
}

/** A card still in the Waiting list (waiting, being merged, or with new commits). */
export const stillWaits = (p: Pr) => p.status === "waiting" || p.status === "merging" || p.status === "stale";

/** The new posts the human hasn't looked at yet, as cards: those still waiting at that post (one
 * merged, closed or withdrawn meanwhile, or posted again since, drops out), oldest first. */
export function stillNew(list: readonly PrPost[], cards: ReadonlyMap<number, Pr>): Pr[] {
  return list.flatMap((a) => {
    const p = cards.get(a.id);
    return p && p.post === a.post && stillWaits(p) ? [p] : [];
  });
}

/** A new card takes the stage when the tab shows nothing, or a card that is done with (merged,
 * closed, withdrawn or changes asked); otherwise the bar says it came. */
export function makesWay(shown: Pr | undefined): boolean {
  if (!shown) return true;
  const s = cardState(shown);
  return s === "merged" || s === "closed" || s === "gone";
}

/** The toast's words: "New PR to merge: acme/app #12", or "3 new PRs to merge: acme/app #12 and 2
 * more" (Show opens the first). */
export function arrivalText(ps: readonly Pr[]): string {
  if (ps.length === 1) return `New PR to merge: ${target(ps[0])}`;
  return `${ps.length} new PRs to merge: ${target(ps[0])} and ${ps.length - 1} more`;
}
